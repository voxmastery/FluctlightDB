//! Tier 2 — a from-scratch BERT encoder forward pass in pure Rust.
//!
//! `Embeddings(token + position + segment) → LayerNorm → N × [MHA → Add&LayerNorm →
//! GELU FFN → Add&LayerNorm] → masked mean pool → L2 norm`
//!
//! Loads standard Hugging Face `config.json` + `tokenizer.json` + `model.safetensors`
//! (BERT-family checkpoints such as `sentence-transformers/all-MiniLM-L6-v2` or
//! `BAAI/bge-small-en-v1.5`; tensor names with or without a `bert.` prefix).

use crate::safetensors::SafeTensors;
use crate::tokenizer::WordPiece;
use crate::{err, l2_normalize, EmbedError, Embedder, Result};
use std::path::Path;

/// Pooling strategy for the sentence vector.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Pooling {
    Mean,
    Cls,
}

#[derive(Debug, Clone)]
pub struct BertConfig {
    pub hidden: usize,
    pub layers: usize,
    pub heads: usize,
    pub intermediate: usize,
    pub eps: f32,
    pub max_positions: usize,
}

struct Linear {
    w: Vec<f32>,
    b: Vec<f32>,
    out: usize,
    inp: usize,
}

#[inline]
fn dot(a: &[f32], b: &[f32]) -> f32 {
    let mut acc = [0f32; 8];
    let ca = a.chunks_exact(8);
    let cb = b.chunks_exact(8);
    let (ra, rb) = (ca.remainder(), cb.remainder());
    for (x, y) in ca.zip(cb) {
        for i in 0..8 {
            acc[i] += x[i] * y[i];
        }
    }
    let mut s = (acc[0] + acc[4]) + (acc[1] + acc[5]) + (acc[2] + acc[6]) + (acc[3] + acc[7]);
    for (x, y) in ra.iter().zip(rb) {
        s += x * y;
    }
    s
}

impl Linear {
    fn forward(&self, x: &[f32], rows: usize) -> Vec<f32> {
        let mut y = vec![0f32; rows * self.out];
        let work = rows * self.out * self.inp;
        let threads = if work >= 1 << 20 {
            std::thread::available_parallelism()
                .map(|n| n.get())
                .unwrap_or(1)
                .min(8)
        } else {
            1
        };
        let run = |o0: usize, o1: usize, out: &mut [f32]| {
            // out holds columns o0..o1 for every row, laid out [rows, o1-o0]
            let width = o1 - o0;
            for r in 0..rows {
                let xr = &x[r * self.inp..(r + 1) * self.inp];
                for o in o0..o1 {
                    out[r * width + (o - o0)] =
                        self.b[o] + dot(xr, &self.w[o * self.inp..(o + 1) * self.inp]);
                }
            }
        };
        if threads <= 1 {
            run(0, self.out, &mut y);
            return y;
        }
        let chunk = self.out.div_ceil(threads);
        let parts: Vec<(usize, Vec<f32>)> = std::thread::scope(|s| {
            let handles: Vec<_> = (0..threads)
                .map(|t| {
                    let o0 = (t * chunk).min(self.out);
                    let o1 = ((t + 1) * chunk).min(self.out);
                    let run = &run;
                    s.spawn(move || {
                        let mut buf = vec![0f32; rows * (o1 - o0)];
                        run(o0, o1, &mut buf);
                        (o0, buf)
                    })
                })
                .collect();
            handles.into_iter().map(|h| h.join().unwrap()).collect()
        });
        for (o0, buf) in parts {
            if buf.is_empty() {
                continue;
            }
            let width = buf.len() / rows;
            for r in 0..rows {
                y[r * self.out + o0..r * self.out + o0 + width]
                    .copy_from_slice(&buf[r * width..(r + 1) * width]);
            }
        }
        y
    }
}

struct LayerNorm {
    g: Vec<f32>,
    b: Vec<f32>,
    eps: f32,
}

impl LayerNorm {
    fn apply(&self, x: &mut [f32]) {
        let d = self.g.len();
        for row in x.chunks_exact_mut(d) {
            let mean = row.iter().sum::<f32>() / d as f32;
            let var = row.iter().map(|v| (v - mean) * (v - mean)).sum::<f32>() / d as f32;
            let inv = 1.0 / (var + self.eps).sqrt();
            for (i, v) in row.iter_mut().enumerate() {
                *v = (*v - mean) * inv * self.g[i] + self.b[i];
            }
        }
    }
}

struct Layer {
    q: Linear,
    k: Linear,
    v: Linear,
    attn_out: Linear,
    ln1: LayerNorm,
    inter: Linear,
    out: Linear,
    ln2: LayerNorm,
}

/// Error function (Abramowitz & Stegun 7.1.26 refined; |error| < 1.5e-7).
fn erf(x: f32) -> f32 {
    let x64 = x as f64;
    let s = x64.signum();
    let a = x64.abs();
    let t = 1.0 / (1.0 + 0.327_591_1 * a);
    let y = 1.0
        - (((((1.061_405_429 * t - 1.453_152_027) * t) + 1.421_413_741) * t - 0.284_496_736) * t
            + 0.254_829_592)
            * t
            * (-a * a).exp();
    (s * y) as f32
}

fn gelu(x: f32) -> f32 {
    0.5 * x * (1.0 + erf(x * std::f32::consts::FRAC_1_SQRT_2))
}

/// Pure-Rust BERT sentence encoder.
pub struct TransformerEmbedder {
    name: String,
    tokenizer: WordPiece,
    cfg: BertConfig,
    word: Vec<f32>,
    pos: Vec<f32>,
    typ: Vec<f32>,
    emb_ln: LayerNorm,
    layers: Vec<Layer>,
    max_len: usize,
    pooling: Pooling,
}

impl TransformerEmbedder {
    pub fn load_dir(dir: &Path) -> Result<Self> {
        let tokenizer = WordPiece::from_dir(dir)?;
        let c: serde_json::Value = serde_json::from_slice(
            &std::fs::read(dir.join("config.json"))
                .map_err(|e| EmbedError(format!("config.json: {e}")))?,
        )?;
        let get = |k: &str| -> Result<usize> {
            c[k].as_u64()
                .map(|v| v as usize)
                .ok_or_else(|| EmbedError(format!("config.json: missing {k}")))
        };
        let cfg = BertConfig {
            hidden: get("hidden_size")?,
            layers: get("num_hidden_layers")?,
            heads: get("num_attention_heads")?,
            intermediate: get("intermediate_size")?,
            eps: c["layer_norm_eps"].as_f64().unwrap_or(1e-12) as f32,
            max_positions: get("max_position_embeddings")?,
        };
        if let Some(act) = c["hidden_act"].as_str() {
            if act != "gelu" {
                return err(format!("transformer: unsupported activation {act}"));
            }
        }
        if cfg.heads == 0 || cfg.hidden % cfg.heads != 0 {
            return err("transformer: hidden_size must be divisible by num_attention_heads");
        }
        let st = SafeTensors::load(&dir.join("model.safetensors"))?;
        let prefix = if st.info("embeddings.word_embeddings.weight").is_some() {
            ""
        } else if st.info("bert.embeddings.word_embeddings.weight").is_some() {
            "bert."
        } else {
            return err("transformer: no BERT embeddings found in model.safetensors");
        };
        let h = cfg.hidden;
        let tensor = |name: &str, expect: &[usize]| -> Result<Vec<f32>> {
            let (v, shape) = st.f32(&format!("{prefix}{name}"))?;
            if shape != expect {
                return err(format!(
                    "transformer: {name} has shape {shape:?}, expected {expect:?}"
                ));
            }
            Ok(v)
        };
        let linear = |name: &str, out: usize, inp: usize| -> Result<Linear> {
            Ok(Linear {
                w: tensor(&format!("{name}.weight"), &[out, inp])?,
                b: tensor(&format!("{name}.bias"), &[out])?,
                out,
                inp,
            })
        };
        let ln = |name: &str| -> Result<LayerNorm> {
            Ok(LayerNorm {
                g: tensor(&format!("{name}.weight"), &[h])?,
                b: tensor(&format!("{name}.bias"), &[h])?,
                eps: cfg.eps,
            })
        };
        let (word, wshape) = st.f32(&format!("{prefix}embeddings.word_embeddings.weight"))?;
        if wshape.len() != 2 || wshape[1] != h || wshape[0] < tokenizer.vocab_size() {
            return err("transformer: word embedding shape does not match config/vocab");
        }
        let (typ, tshape) = st.f32(&format!("{prefix}embeddings.token_type_embeddings.weight"))?;
        if tshape.len() != 2 || tshape[1] != h {
            return err("transformer: bad token_type_embeddings");
        }
        let pos = tensor(
            "embeddings.position_embeddings.weight",
            &[cfg.max_positions, h],
        )?;
        let emb_ln = ln("embeddings.LayerNorm")?;
        let mut layers = Vec::with_capacity(cfg.layers);
        for l in 0..cfg.layers {
            let p = format!("encoder.layer.{l}");
            layers.push(Layer {
                q: linear(&format!("{p}.attention.self.query"), h, h)?,
                k: linear(&format!("{p}.attention.self.key"), h, h)?,
                v: linear(&format!("{p}.attention.self.value"), h, h)?,
                attn_out: linear(&format!("{p}.attention.output.dense"), h, h)?,
                ln1: ln(&format!("{p}.attention.output.LayerNorm"))?,
                inter: linear(&format!("{p}.intermediate.dense"), cfg.intermediate, h)?,
                out: linear(&format!("{p}.output.dense"), h, cfg.intermediate)?,
                ln2: ln(&format!("{p}.output.LayerNorm"))?,
            });
        }
        // sentence-transformers max_seq_length if present, else model limit
        let max_len = std::fs::read(dir.join("sentence_bert_config.json"))
            .ok()
            .and_then(|b| serde_json::from_slice::<serde_json::Value>(&b).ok())
            .and_then(|v| v["max_seq_length"].as_u64())
            .map(|v| v as usize)
            .unwrap_or(256)
            .min(cfg.max_positions);
        let pooling = match std::fs::read(dir.join("1_Pooling/config.json"))
            .ok()
            .and_then(|b| serde_json::from_slice::<serde_json::Value>(&b).ok())
        {
            Some(p) if p["pooling_mode_cls_token"].as_bool() == Some(true) => Pooling::Cls,
            _ => Pooling::Mean,
        };
        let name = dir
            .file_name()
            .map(|s| s.to_string_lossy().to_string())
            .unwrap_or_else(|| "transformer".into());
        Ok(TransformerEmbedder {
            name,
            tokenizer,
            cfg,
            word,
            pos,
            typ,
            emb_ln,
            layers,
            max_len,
            pooling,
        })
    }

    /// Override the pooling strategy (BGE models use CLS pooling).
    pub fn with_pooling(mut self, pooling: Pooling) -> Self {
        self.pooling = pooling;
        self
    }

    pub fn config(&self) -> &BertConfig {
        &self.cfg
    }

    /// Token ids for `text` (with `[CLS]`/`[SEP]`, truncated to the max sequence length).
    pub fn token_ids(&self, text: &str) -> Vec<u32> {
        let mut ids = self.tokenizer.encode(text, true);
        if ids.len() > self.max_len {
            let sep = *ids.last().unwrap();
            ids.truncate(self.max_len - 1);
            ids.push(sep);
        }
        ids
    }

    /// Final hidden states `[n, hidden]` for a token sequence.
    pub fn hidden_states(&self, ids: &[u32]) -> Vec<f32> {
        let h = self.cfg.hidden;
        let n = ids.len();
        let mut x = vec![0f32; n * h];
        for (i, &id) in ids.iter().enumerate() {
            let w = &self.word[id as usize * h..(id as usize + 1) * h];
            let p = &self.pos[i * h..(i + 1) * h];
            let t = &self.typ[..h];
            for j in 0..h {
                x[i * h + j] = w[j] + p[j] + t[j];
            }
        }
        self.emb_ln.apply(&mut x);
        let heads = self.cfg.heads;
        let hd = h / heads;
        let scale = 1.0 / (hd as f32).sqrt();
        let mut scores = vec![0f32; n];
        for layer in &self.layers {
            let q = layer.q.forward(&x, n);
            let k = layer.k.forward(&x, n);
            let v = layer.v.forward(&x, n);
            let mut ctx = vec![0f32; n * h];
            for hh in 0..heads {
                let off = hh * hd;
                for i in 0..n {
                    let qi = &q[i * h + off..i * h + off + hd];
                    let mut mx = f32::NEG_INFINITY;
                    for j in 0..n {
                        let s = dot(qi, &k[j * h + off..j * h + off + hd]) * scale;
                        scores[j] = s;
                        mx = mx.max(s);
                    }
                    let mut sum = 0f32;
                    for s in scores.iter_mut().take(n) {
                        *s = (*s - mx).exp();
                        sum += *s;
                    }
                    let out = &mut ctx[i * h + off..i * h + off + hd];
                    for j in 0..n {
                        let p = scores[j] / sum;
                        let vj = &v[j * h + off..j * h + off + hd];
                        for d in 0..hd {
                            out[d] += p * vj[d];
                        }
                    }
                }
            }
            let mut a = layer.attn_out.forward(&ctx, n);
            for (ai, xi) in a.iter_mut().zip(&x) {
                *ai += xi;
            }
            layer.ln1.apply(&mut a);
            let mut f = layer.inter.forward(&a, n);
            for v in f.iter_mut() {
                *v = gelu(*v);
            }
            let mut o = layer.out.forward(&f, n);
            for (oi, ai) in o.iter_mut().zip(&a) {
                *oi += ai;
            }
            layer.ln2.apply(&mut o);
            x = o;
        }
        x
    }
}

impl Embedder for TransformerEmbedder {
    fn dim(&self) -> usize {
        self.cfg.hidden
    }

    fn name(&self) -> &str {
        &self.name
    }

    fn embed(&self, text: &str) -> Vec<f32> {
        let ids = self.token_ids(text);
        let h = self.cfg.hidden;
        let hs = self.hidden_states(&ids);
        let n = ids.len();
        let mut out = vec![0f32; h];
        match self.pooling {
            Pooling::Cls => out.copy_from_slice(&hs[..h]),
            Pooling::Mean => {
                for i in 0..n {
                    for j in 0..h {
                        out[j] += hs[i * h + j];
                    }
                }
                for v in out.iter_mut() {
                    *v /= n as f32;
                }
            }
        }
        l2_normalize(&mut out);
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::safetensors::write_f32;

    #[test]
    fn erf_and_gelu() {
        assert!(erf(0.0).abs() < 1e-7);
        assert!((erf(1.0) - 0.842_700_8).abs() < 1e-6);
        assert!((erf(-2.0) + 0.995_322_3).abs() < 1e-6);
        assert!((gelu(1.0) - 0.841_344_7).abs() < 1e-6);
    }

    #[test]
    fn linear_threaded_matches_serial() {
        let (out, inp, rows) = (300, 64, 64);
        let w: Vec<f32> = (0..out * inp)
            .map(|i| ((i * 7919) % 97) as f32 / 97.0 - 0.5)
            .collect();
        let b: Vec<f32> = (0..out).map(|i| i as f32 * 0.01).collect();
        let x: Vec<f32> = (0..rows * inp)
            .map(|i| ((i * 31) % 53) as f32 / 53.0)
            .collect();
        let l = Linear {
            w: w.clone(),
            b: b.clone(),
            out,
            inp,
        };
        let y = l.forward(&x, rows);
        for r in 0..rows {
            for o in 0..out {
                let mut s = b[o];
                for k in 0..inp {
                    s += x[r * inp + k] * w[o * inp + k];
                }
                assert!((y[r * out + o] - s).abs() < 1e-3);
            }
        }
    }

    /// Build a tiny random 2-layer BERT on disk and check shapes, determinism and norm.
    #[test]
    fn tiny_bert_end_to_end() {
        let dir = std::env::temp_dir().join(format!("fl-embed-bert-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let toks = [
            "[PAD]", "[UNK]", "[CLS]", "[SEP]", "dark", "mode", "theme", "pref",
        ];
        let vocab: serde_json::Map<String, serde_json::Value> = toks
            .iter()
            .enumerate()
            .map(|(i, t)| (t.to_string(), serde_json::json!(i)))
            .collect();
        let tj = serde_json::json!({"normalizer": {"lowercase": true},
            "model": {"type": "WordPiece", "unk_token": "[UNK]", "vocab": vocab}});
        std::fs::write(dir.join("tokenizer.json"), tj.to_string()).unwrap();
        let (h, inter, layers, maxp) = (8usize, 16usize, 2usize, 16usize);
        std::fs::write(
            dir.join("config.json"),
            serde_json::json!({
            "hidden_size": h, "num_hidden_layers": layers, "num_attention_heads": 2,
            "intermediate_size": inter, "max_position_embeddings": maxp,
            "layer_norm_eps": 1e-12, "hidden_act": "gelu"})
            .to_string(),
        )
        .unwrap();
        let mut seed = 12345u64;
        let mut rnd = |n: usize| -> Vec<f32> {
            (0..n)
                .map(|_| {
                    seed = seed
                        .wrapping_mul(6364136223846793005)
                        .wrapping_add(1442695040888963407);
                    ((seed >> 40) as f32 / (1u64 << 24) as f32) - 0.5
                })
                .collect()
        };
        let mut owned: Vec<(String, Vec<usize>, Vec<f32>)> = vec![
            (
                "embeddings.word_embeddings.weight".into(),
                vec![toks.len(), h],
                rnd(toks.len() * h),
            ),
            (
                "embeddings.position_embeddings.weight".into(),
                vec![maxp, h],
                rnd(maxp * h),
            ),
            (
                "embeddings.token_type_embeddings.weight".into(),
                vec![2, h],
                rnd(2 * h),
            ),
            ("embeddings.LayerNorm.weight".into(), vec![h], vec![1.0; h]),
            ("embeddings.LayerNorm.bias".into(), vec![h], vec![0.0; h]),
        ];
        for l in 0..layers {
            let p = format!("encoder.layer.{l}");
            for (n, o, i) in [
                ("attention.self.query", h, h),
                ("attention.self.key", h, h),
                ("attention.self.value", h, h),
                ("attention.output.dense", h, h),
                ("intermediate.dense", inter, h),
                ("output.dense", h, inter),
            ] {
                owned.push((format!("{p}.{n}.weight"), vec![o, i], rnd(o * i)));
                owned.push((format!("{p}.{n}.bias"), vec![o], rnd(o)));
            }
            for n in ["attention.output.LayerNorm", "output.LayerNorm"] {
                owned.push((format!("{p}.{n}.weight"), vec![h], vec![1.0; h]));
                owned.push((format!("{p}.{n}.bias"), vec![h], vec![0.0; h]));
            }
        }
        let refs: Vec<(&str, Vec<usize>, &[f32])> = owned
            .iter()
            .map(|(n, s, d)| (n.as_str(), s.clone(), d.as_slice()))
            .collect();
        write_f32(&dir.join("model.safetensors"), &refs).unwrap();
        let m = TransformerEmbedder::load_dir(&dir).unwrap();
        assert_eq!(m.dim(), h);
        let a = m.embed("dark mode");
        assert_eq!(a, m.embed("dark mode"));
        assert!((a.iter().map(|x| x * x).sum::<f32>() - 1.0).abs() < 1e-5);
        assert!(a.iter().all(|x| x.is_finite()));
        let long = "dark ".repeat(100);
        assert_eq!(m.token_ids(&long).len(), maxp, "truncates to max positions");
        assert!(m.embed(&long).iter().all(|x| x.is_finite()));
        std::fs::remove_dir_all(&dir).ok();
    }
}
