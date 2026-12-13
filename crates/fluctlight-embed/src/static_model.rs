//! Tier 1 — static neural projection (Model2Vec-compatible) with optional
//! Cognitive Resonance Projection.

use crate::resonance::{resonance_vector, ResonanceConfig};
use crate::safetensors::SafeTensors;
use crate::tokenizer::WordPiece;
use crate::{err, l2_normalize, Embedder, Result};
use std::path::Path;

/// Static token-embedding model: tokenize → look up rows → (weighted) mean → L2 norm.
pub struct StaticNeuralEmbedder {
    name: String,
    tokenizer: WordPiece,
    table: Vec<f32>,
    rows: usize,
    dim: usize,
    token_weights: Option<Vec<f32>>,
    normalize: bool,
    max_tokens: usize,
    resonance: Option<ResonanceConfig>,
}

impl StaticNeuralEmbedder {
    /// Build from parts (`table` is row-major `[rows, dim]`).
    pub fn from_parts(
        name: &str,
        tokenizer: WordPiece,
        table: Vec<f32>,
        dim: usize,
        normalize: bool,
    ) -> Result<Self> {
        if dim == 0 || table.len() % dim != 0 {
            return err("static model: table size is not a multiple of dim");
        }
        let rows = table.len() / dim;
        Ok(StaticNeuralEmbedder {
            name: name.to_string(),
            tokenizer,
            table,
            rows,
            dim,
            token_weights: None,
            normalize,
            max_tokens: 512,
            resonance: None,
        })
    }

    /// Load a Model2Vec-format directory (`config.json`, `tokenizer.json`, `model.safetensors`).
    pub fn load_dir(dir: &Path) -> Result<Self> {
        let tokenizer = WordPiece::from_dir(dir)?;
        let cfg: serde_json::Value = match std::fs::read(dir.join("config.json")) {
            Ok(b) => serde_json::from_slice(&b)?,
            Err(_) => serde_json::Value::Null,
        };
        let normalize = cfg["normalize"].as_bool().unwrap_or(true);
        let st = SafeTensors::load(&dir.join("model.safetensors"))?;
        if st.info("mapping").is_some() {
            return err(
                "static model: vocabulary-mapped (quantized-vocab) models are not supported yet",
            );
        }
        let key = if st.info("embeddings").is_some() {
            "embeddings"
        } else {
            "embedding"
        };
        let (table, shape) = st.f32(key)?;
        if shape.len() != 2 {
            return err("static model: embeddings tensor must be 2-D");
        }
        let name = dir
            .file_name()
            .map(|s| s.to_string_lossy().to_string())
            .unwrap_or_else(|| "static".into());
        let mut m = Self::from_parts(&name, tokenizer, table, shape[1], normalize)?;
        if m.rows < m.tokenizer.vocab_size() {
            return err("static model: fewer embedding rows than vocabulary entries");
        }
        if st.info("weights").is_some() {
            let (w, _) = st.f32("weights")?;
            if w.len() == m.rows {
                m.token_weights = Some(w);
            }
        }
        Ok(m)
    }

    /// Append the Cognitive Resonance Projection subspace.
    pub fn with_resonance(mut self, cfg: ResonanceConfig) -> Self {
        self.resonance = Some(cfg);
        self
    }

    pub fn semantic_dim(&self) -> usize {
        self.dim
    }

    /// Semantic (static projection) part only.
    pub fn semantic(&self, text: &str) -> Vec<f32> {
        let unk = self.tokenizer.unk_id();
        let mut acc = vec![0f32; self.dim];
        let mut total = 0f32;
        for id in self
            .tokenizer
            .encode(text, false)
            .into_iter()
            .filter(|&id| id != unk)
            .take(self.max_tokens)
        {
            let r = id as usize;
            if r >= self.rows {
                continue;
            }
            let w = self.token_weights.as_ref().map(|w| w[r]).unwrap_or(1.0);
            let row = &self.table[r * self.dim..(r + 1) * self.dim];
            for (a, x) in acc.iter_mut().zip(row) {
                *a += w * x;
            }
            total += w;
        }
        if total > 0.0 {
            for a in acc.iter_mut() {
                *a /= total;
            }
        }
        if self.normalize {
            l2_normalize(&mut acc);
        }
        acc
    }
}

impl Embedder for StaticNeuralEmbedder {
    fn dim(&self) -> usize {
        self.dim + self.resonance.map(|c| c.dim).unwrap_or(0)
    }

    fn name(&self) -> &str {
        &self.name
    }

    fn embed(&self, text: &str) -> Vec<f32> {
        let mut sem = self.semantic(text);
        let Some(cfg) = self.resonance else {
            return sem;
        };
        l2_normalize(&mut sem);
        let a = cfg.semantic_share.clamp(0.0, 1.0);
        let (sa, sb) = (a.sqrt(), (1.0 - a).sqrt());
        let res = resonance_vector(text, &cfg);
        let mut out = Vec::with_capacity(sem.len() + res.len());
        out.extend(sem.iter().map(|x| x * sa));
        out.extend(res.iter().map(|x| x * sb));
        l2_normalize(&mut out);
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cosine;

    pub(crate) fn tiny_model() -> StaticNeuralEmbedder {
        let toks: Vec<String> = [
            "[PAD]",
            "[UNK]",
            "[CLS]",
            "[SEP]",
            "dark",
            "mode",
            "theme",
            "preference",
            "user",
            "prefers",
            "peanut",
            "##s",
            "allergy",
        ]
        .iter()
        .map(|s| s.to_string())
        .collect();
        let tok = WordPiece::from_tokens(&toks, true).unwrap();
        // 4-d toy table: dims = [ui, food, person, other]
        #[rustfmt::skip]
        let table = vec![
            0.0, 0.0, 0.0, 0.0, // PAD
            0.0, 0.0, 0.0, 1.0, // UNK
            0.0, 0.0, 0.0, 0.0, // CLS
            0.0, 0.0, 0.0, 0.0, // SEP
            1.0, 0.0, 0.0, 0.2, // dark
            1.0, 0.0, 0.0, 0.1, // mode
            0.9, 0.0, 0.1, 0.0, // theme
            0.6, 0.1, 0.4, 0.0, // preference
            0.0, 0.0, 1.0, 0.0, // user
            0.5, 0.1, 0.6, 0.0, // prefers
            0.0, 1.0, 0.0, 0.0, // peanut
            0.0, 0.1, 0.0, 0.1, // ##s
            0.0, 0.9, 0.2, 0.0, // allergy
        ];
        StaticNeuralEmbedder::from_parts("tiny", tok, table, 4, true).unwrap()
    }

    #[test]
    fn mean_pool_and_unknowns() {
        let m = tiny_model();
        let v = m.semantic("dark mode");
        assert_eq!(v.len(), 4);
        assert!((v.iter().map(|x| x * x).sum::<f32>() - 1.0).abs() < 1e-5);
        assert!(
            m.semantic("qqq zzz").iter().all(|x| *x == 0.0),
            "unk tokens are dropped"
        );
        let q = m.embed("theme preference");
        assert!(
            cosine(&q, &m.embed("user prefers dark mode"))
                > cosine(&q, &m.embed("peanuts allergy"))
        );
    }

    #[test]
    fn resonance_unifies_both_signals() {
        let m = tiny_model().with_resonance(ResonanceConfig::default());
        assert_eq!(m.dim(), 4 + 256);
        let v = m.embed("dark mode #4821");
        assert!((v.iter().map(|x| x * x).sum::<f32>() - 1.0).abs() < 1e-5);
        let q = m.embed("dark mode #4821");
        assert!(cosine(&q, &m.embed("dark mode #4821")) > cosine(&q, &m.embed("dark mode #4822")));
    }

    #[test]
    fn load_dir_roundtrip() {
        let dir = std::env::temp_dir().join(format!("fl-embed-static-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let toks = ["[PAD]", "[UNK]", "[CLS]", "[SEP]", "dark", "mode"];
        let vocab: serde_json::Map<String, serde_json::Value> = toks
            .iter()
            .enumerate()
            .map(|(i, t)| (t.to_string(), serde_json::json!(i)))
            .collect();
        let tj = serde_json::json!({"normalizer": {"lowercase": true},
            "model": {"type": "WordPiece", "unk_token": "[UNK]", "vocab": vocab}});
        std::fs::write(dir.join("tokenizer.json"), tj.to_string()).unwrap();
        std::fs::write(dir.join("config.json"), r#"{"normalize": true}"#).unwrap();
        let table: Vec<f32> = (0..12).map(|i| i as f32).collect();
        crate::safetensors::write_f32(
            &dir.join("model.safetensors"),
            &[("embeddings", vec![6, 2], &table)],
        )
        .unwrap();
        let m = StaticNeuralEmbedder::load_dir(&dir).unwrap();
        let v = m.embed("Dark");
        let n = (8f32 * 8.0 + 9.0 * 9.0).sqrt();
        assert!((v[0] - 8.0 / n).abs() < 1e-6 && (v[1] - 9.0 / n).abs() < 1e-6);
        std::fs::remove_dir_all(&dir).ok();
    }
}
