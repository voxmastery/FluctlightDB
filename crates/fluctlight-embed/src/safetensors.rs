//! Minimal, validating reader/writer for the safetensors format
//! (8-byte little-endian header length, JSON header, raw little-endian tensor bytes).

use crate::{err, EmbedError, Result};
use std::collections::HashMap;
use std::path::Path;

/// Metadata for one tensor inside a safetensors file.
#[derive(Debug, Clone)]
pub struct TensorInfo {
    pub dtype: String,
    pub shape: Vec<usize>,
    start: usize,
    end: usize,
}

/// A fully-loaded safetensors file.
pub struct SafeTensors {
    data: Vec<u8>,
    base: usize,
    tensors: HashMap<String, TensorInfo>,
}

fn dtype_size(dtype: &str) -> Option<usize> {
    match dtype {
        "F64" | "I64" => Some(8),
        "F32" | "I32" => Some(4),
        "F16" | "BF16" | "I16" => Some(2),
        "I8" | "U8" => Some(1),
        _ => None,
    }
}

fn f16_to_f32(h: u16) -> f32 {
    let sign = ((h >> 15) as u32) << 31;
    let exp = ((h >> 10) & 0x1f) as u32;
    let frac = (h & 0x3ff) as u32;
    let bits = if exp == 0 {
        if frac == 0 {
            sign
        } else {
            // subnormal: renormalize
            let mut e: i32 = -1;
            let mut f = frac;
            while f & 0x400 == 0 {
                f <<= 1;
                e -= 1;
            }
            let f = f & 0x3ff;
            sign | (((127 - 15 + 2 + e) as u32) << 23) | (f << 13)
        }
    } else if exp == 31 {
        sign | 0x7f80_0000 | (frac << 13)
    } else {
        sign | ((exp + 127 - 15) << 23) | (frac << 13)
    };
    f32::from_bits(bits)
}

impl SafeTensors {
    pub fn load(path: &Path) -> Result<Self> {
        let data =
            std::fs::read(path).map_err(|e| EmbedError(format!("read {}: {e}", path.display())))?;
        Self::from_bytes(data)
    }

    pub fn from_bytes(data: Vec<u8>) -> Result<Self> {
        if data.len() < 8 {
            return err("safetensors: file shorter than header length");
        }
        let n = u64::from_le_bytes(data[..8].try_into().unwrap()) as usize;
        if n > data.len() - 8 || n > 100 << 20 {
            return err("safetensors: header length out of bounds");
        }
        let header: serde_json::Value = serde_json::from_slice(&data[8..8 + n])?;
        let obj = header
            .as_object()
            .ok_or_else(|| EmbedError("safetensors: header is not an object".into()))?;
        let base = 8 + n;
        let payload = data.len() - base;
        let mut tensors = HashMap::new();
        for (name, v) in obj {
            if name == "__metadata__" {
                continue;
            }
            let dtype = v["dtype"]
                .as_str()
                .ok_or_else(|| EmbedError(format!("safetensors: {name}: missing dtype")))?
                .to_string();
            let shape: Vec<usize> = v["shape"]
                .as_array()
                .ok_or_else(|| EmbedError(format!("safetensors: {name}: missing shape")))?
                .iter()
                .map(|x| x.as_u64().map(|u| u as usize))
                .collect::<Option<_>>()
                .ok_or_else(|| EmbedError(format!("safetensors: {name}: bad shape")))?;
            let offs = v["data_offsets"]
                .as_array()
                .filter(|a| a.len() == 2)
                .ok_or_else(|| EmbedError(format!("safetensors: {name}: bad offsets")))?;
            let start = offs[0].as_u64().unwrap_or(u64::MAX) as usize;
            let end = offs[1].as_u64().unwrap_or(u64::MAX) as usize;
            if start > end || end > payload {
                return err(format!("safetensors: {name}: offsets out of bounds"));
            }
            if let Some(sz) = dtype_size(&dtype) {
                let numel = shape.iter().try_fold(1usize, |a, &b| a.checked_mul(b));
                if numel.and_then(|n| n.checked_mul(sz)) != Some(end - start) {
                    return err(format!("safetensors: {name}: size does not match shape"));
                }
            }
            tensors.insert(
                name.clone(),
                TensorInfo {
                    dtype,
                    shape,
                    start,
                    end,
                },
            );
        }
        Ok(SafeTensors {
            data,
            base,
            tensors,
        })
    }

    pub fn names(&self) -> impl Iterator<Item = &String> {
        self.tensors.keys()
    }

    pub fn info(&self, name: &str) -> Option<&TensorInfo> {
        self.tensors.get(name)
    }

    /// Read a floating-point tensor (F32/F16/BF16/F64) as `f32` values plus its shape.
    pub fn f32(&self, name: &str) -> Result<(Vec<f32>, Vec<usize>)> {
        let t = self
            .tensors
            .get(name)
            .ok_or_else(|| EmbedError(format!("safetensors: missing tensor {name}")))?;
        let b = &self.data[self.base + t.start..self.base + t.end];
        let v: Vec<f32> = match t.dtype.as_str() {
            "F32" => b
                .chunks_exact(4)
                .map(|c| f32::from_le_bytes([c[0], c[1], c[2], c[3]]))
                .collect(),
            "F16" => b
                .chunks_exact(2)
                .map(|c| f16_to_f32(u16::from_le_bytes([c[0], c[1]])))
                .collect(),
            "BF16" => b
                .chunks_exact(2)
                .map(|c| f32::from_bits((u16::from_le_bytes([c[0], c[1]]) as u32) << 16))
                .collect(),
            "F64" => b
                .chunks_exact(8)
                .map(|c| f64::from_le_bytes(c.try_into().unwrap()) as f32)
                .collect(),
            other => return err(format!("safetensors: {name}: unsupported dtype {other}")),
        };
        Ok((v, t.shape.clone()))
    }
}

/// Write F32 tensors to a safetensors file (used for tests and tiny fixture models).
pub fn write_f32(path: &Path, tensors: &[(&str, Vec<usize>, &[f32])]) -> Result<()> {
    let mut header = serde_json::Map::new();
    let mut off = 0usize;
    for (name, shape, data) in tensors {
        let numel: usize = shape.iter().product();
        if numel != data.len() {
            return err(format!("write_f32: {name}: shape/data mismatch"));
        }
        let end = off + data.len() * 4;
        header.insert(
            name.to_string(),
            serde_json::json!({"dtype": "F32", "shape": shape, "data_offsets": [off, end]}),
        );
        off = end;
    }
    let mut h = serde_json::to_vec(&serde_json::Value::Object(header))?;
    while h.len() % 8 != 0 {
        h.push(b' ');
    }
    let mut out = Vec::with_capacity(8 + h.len() + off);
    out.extend_from_slice(&(h.len() as u64).to_le_bytes());
    out.extend_from_slice(&h);
    for (_, _, data) in tensors {
        for x in data.iter() {
            out.extend_from_slice(&x.to_le_bytes());
        }
    }
    std::fs::write(path, out)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn roundtrip_and_f16() {
        let dir = std::env::temp_dir().join(format!("fl-embed-st-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let p = dir.join("t.safetensors");
        write_f32(&p, &[("a", vec![2, 2], &[1.0, 2.0, 3.0, 4.0])]).unwrap();
        let st = SafeTensors::load(&p).unwrap();
        let (v, s) = st.f32("a").unwrap();
        assert_eq!(s, vec![2, 2]);
        assert_eq!(v, vec![1.0, 2.0, 3.0, 4.0]);
        assert!(st.f32("missing").is_err());
        assert_eq!(f16_to_f32(0x3c00), 1.0);
        assert_eq!(f16_to_f32(0xc000), -2.0);
        assert!((f16_to_f32(0x0001) - 5.96e-8).abs() < 1e-9);
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn rejects_corrupt() {
        assert!(SafeTensors::from_bytes(vec![1, 2, 3]).is_err());
        let mut bad = (1000u64).to_le_bytes().to_vec();
        bad.extend_from_slice(b"{}");
        assert!(SafeTensors::from_bytes(bad).is_err());
        let h = br#"{"x":{"dtype":"F32","shape":[4],"data_offsets":[0,8]}}"#;
        let mut b = (h.len() as u64).to_le_bytes().to_vec();
        b.extend_from_slice(h);
        b.extend_from_slice(&[0u8; 8]);
        assert!(
            SafeTensors::from_bytes(b).is_err(),
            "size/shape mismatch must fail"
        );
    }
}
