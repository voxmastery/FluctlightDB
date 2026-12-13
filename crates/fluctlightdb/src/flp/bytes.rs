//! Little-endian column primitives for the FLCT5 pack: LEB128 varints, zigzag deltas and
//! length-prefixed byte strings. Every read is bounds-checked and fails with
//! [`Error::Store`] instead of panicking, because pack bytes come from disk.

use crate::error::{Error, Result};

#[derive(Default)]
pub(crate) struct ColWriter {
    pub(crate) buf: Vec<u8>,
}

impl ColWriter {
    pub(crate) fn new() -> Self {
        Self::default()
    }

    pub(crate) fn u8(&mut self, v: u8) {
        self.buf.push(v);
    }

    pub(crate) fn u32(&mut self, v: u32) {
        self.buf.extend_from_slice(&v.to_le_bytes());
    }

    pub(crate) fn u64(&mut self, v: u64) {
        self.buf.extend_from_slice(&v.to_le_bytes());
    }

    pub(crate) fn f32(&mut self, v: f32) {
        self.u32(v.to_bits());
    }

    pub(crate) fn varint(&mut self, mut v: u64) {
        loop {
            let byte = (v & 0x7f) as u8;
            v >>= 7;
            if v == 0 {
                self.buf.push(byte);
                return;
            }
            self.buf.push(byte | 0x80);
        }
    }

    pub(crate) fn zigzag(&mut self, v: i64) {
        self.varint(((v << 1) ^ (v >> 63)) as u64);
    }

    pub(crate) fn bytes(&mut self, b: &[u8]) {
        self.varint(b.len() as u64);
        self.buf.extend_from_slice(b);
    }

    pub(crate) fn raw(&mut self, b: &[u8]) {
        self.buf.extend_from_slice(b);
    }

    pub(crate) fn finish(self) -> Vec<u8> {
        self.buf
    }
}

pub(crate) struct ColReader<'a> {
    buf: &'a [u8],
    pos: usize,
    what: &'static str,
}

impl<'a> ColReader<'a> {
    pub(crate) fn new(buf: &'a [u8], what: &'static str) -> Self {
        Self { buf, pos: 0, what }
    }

    fn short(&self) -> Error {
        Error::Store(format!(
            "FLCT5 column '{}' ends early at byte {}",
            self.what, self.pos
        ))
    }

    pub(crate) fn take(&mut self, n: usize) -> Result<&'a [u8]> {
        let end = self.pos.checked_add(n).ok_or_else(|| self.short())?;
        if end > self.buf.len() {
            return Err(self.short());
        }
        let out = &self.buf[self.pos..end];
        self.pos = end;
        Ok(out)
    }

    pub(crate) fn u8(&mut self) -> Result<u8> {
        Ok(self.take(1)?[0])
    }

    pub(crate) fn u32(&mut self) -> Result<u32> {
        let b = self.take(4)?;
        Ok(u32::from_le_bytes([b[0], b[1], b[2], b[3]]))
    }

    pub(crate) fn u64(&mut self) -> Result<u64> {
        let b = self.take(8)?;
        let mut a = [0u8; 8];
        a.copy_from_slice(b);
        Ok(u64::from_le_bytes(a))
    }

    pub(crate) fn f32(&mut self) -> Result<f32> {
        Ok(f32::from_bits(self.u32()?))
    }

    pub(crate) fn varint(&mut self) -> Result<u64> {
        let mut out = 0u64;
        let mut shift = 0u32;
        loop {
            let byte = self.u8()?;
            if shift == 63 && byte > 1 {
                return Err(Error::Store(format!(
                    "FLCT5 column '{}' has an overlong varint",
                    self.what
                )));
            }
            out |= u64::from(byte & 0x7f) << shift;
            if byte & 0x80 == 0 {
                return Ok(out);
            }
            shift += 7;
            if shift > 63 {
                return Err(Error::Store(format!(
                    "FLCT5 column '{}' has an overlong varint",
                    self.what
                )));
            }
        }
    }

    /// A varint that is used as a count or index; rejects values that cannot be one.
    pub(crate) fn len(&mut self) -> Result<usize> {
        let v = self.varint()?;
        usize::try_from(v)
            .ok()
            .filter(|&n| n <= self.buf.len().saturating_mul(8).max(1 << 20))
            .ok_or_else(|| {
                Error::Store(format!(
                    "FLCT5 column '{}' declares an impossible length {v}",
                    self.what
                ))
            })
    }

    pub(crate) fn zigzag(&mut self) -> Result<i64> {
        let v = self.varint()?;
        Ok(((v >> 1) as i64) ^ -((v & 1) as i64))
    }

    pub(crate) fn bytes(&mut self) -> Result<&'a [u8]> {
        let n = self.len()?;
        self.take(n)
    }

    pub(crate) fn string(&mut self) -> Result<String> {
        let b = self.bytes()?;
        String::from_utf8(b.to_vec())
            .map_err(|_| Error::Store(format!("FLCT5 column '{}' holds invalid UTF-8", self.what)))
    }

    pub(crate) fn expect_end(&self) -> Result<()> {
        if self.pos == self.buf.len() {
            Ok(())
        } else {
            Err(Error::Store(format!(
                "FLCT5 column '{}' has {} trailing bytes",
                self.what,
                self.buf.len() - self.pos
            )))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn miri_varint_and_zigzag_roundtrip_extremes() {
        let mut w = ColWriter::new();
        let us = [0u64, 1, 127, 128, 300, u32::MAX as u64, u64::MAX];
        let zs = [0i64, -1, 1, i64::MIN, i64::MAX, -300];
        for &u in &us {
            w.varint(u);
        }
        for &z in &zs {
            w.zigzag(z);
        }
        let buf = w.finish();
        let mut r = ColReader::new(&buf, "t");
        for &u in &us {
            assert_eq!(r.varint().unwrap(), u);
        }
        for &z in &zs {
            assert_eq!(r.zigzag().unwrap(), z);
        }
        r.expect_end().unwrap();
    }

    #[test]
    fn miri_truncated_column_is_an_error_not_a_panic() {
        let mut w = ColWriter::new();
        w.bytes(b"hello world");
        let buf = w.finish();
        let mut r = ColReader::new(&buf[..5], "t");
        assert!(r.bytes().is_err());
        let mut r = ColReader::new(&[0x80, 0x80], "t");
        assert!(r.varint().is_err());
    }
}
