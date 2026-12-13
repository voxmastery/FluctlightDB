//! # fluctlight-embed
//!
//! Built-in, pure-Rust embedders for FluctlightDB. No Python, no PyTorch, no ONNX
//! runtime, no C/C++ libraries: the only dependency is `serde_json` for reading
//! `config.json`, `tokenizer.json` and safetensors headers.
//!
//! Two tiers share one [`Embedder`] trait:
//!
//! * **Tier 1 — [`StaticNeuralEmbedder`]** loads a Model2Vec-style static embedding
//!   table (for example `minishlab/potion-base-8M`), tokenizes with WordPiece, mean-pools
//!   token vectors and L2-normalizes. Optionally it appends a deterministic
//!   *Cognitive Resonance Projection* subspace ([`resonance`]) so exact identifiers
//!   (`invoice #4821`, `FLU-45`, file paths) and paraphrases both score in one vector.
//! * **Tier 2 — [`TransformerEmbedder`]** is a from-scratch BERT encoder forward pass
//!   (token/position/segment embeddings, LayerNorm, multi-head self-attention, GELU FFN,
//!   mean pooling, L2 norm) that loads standard Hugging Face `model.safetensors` weights
//!   such as `sentence-transformers/all-MiniLM-L6-v2`.
//!
//! Model weights are never bundled: [`models`] fetches pinned revisions into a local
//! cache on first use and verifies every file by SHA-256.

// MSRV is rustc 1.85: keep chunks_exact / % instead of as_chunks / is_multiple_of.
#![allow(unknown_lints)]
#![allow(clippy::chunks_exact_to_as_chunks, clippy::manual_is_multiple_of)]

pub mod models;
pub mod resonance;
pub mod safetensors;
pub mod sha256;
pub mod static_model;
pub mod tokenizer;
pub mod transformer;

pub use models::{ModelKind, ModelSpec};
pub use resonance::ResonanceConfig;
pub use static_model::StaticNeuralEmbedder;
pub use tokenizer::WordPiece;
pub use transformer::TransformerEmbedder;

use std::fmt;

/// Error type for every fallible operation in this crate.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EmbedError(pub String);

impl fmt::Display for EmbedError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for EmbedError {}

impl From<std::io::Error> for EmbedError {
    fn from(e: std::io::Error) -> Self {
        EmbedError(format!("io: {e}"))
    }
}

impl From<serde_json::Error> for EmbedError {
    fn from(e: serde_json::Error) -> Self {
        EmbedError(format!("json: {e}"))
    }
}

pub type Result<T> = std::result::Result<T, EmbedError>;

pub(crate) fn err<T>(msg: impl Into<String>) -> Result<T> {
    Err(EmbedError(msg.into()))
}

/// A text embedder that produces fixed-size, L2-normalized vectors.
pub trait Embedder: Send + Sync {
    /// Output dimensionality.
    fn dim(&self) -> usize;
    /// Short human-readable identifier (model + tier).
    fn name(&self) -> &str;
    /// Embed one text. Empty or fully-unknown input yields a zero vector.
    fn embed(&self, text: &str) -> Vec<f32>;
    /// Embed many texts.
    fn embed_batch(&self, texts: &[&str]) -> Vec<Vec<f32>> {
        texts.iter().map(|t| self.embed(t)).collect()
    }
}

/// Cosine similarity. Returns 0.0 when either vector is all zeros.
pub fn cosine(a: &[f32], b: &[f32]) -> f32 {
    let n = a.len().min(b.len());
    let (mut dot, mut na, mut nb) = (0f32, 0f32, 0f32);
    for i in 0..n {
        dot += a[i] * b[i];
        na += a[i] * a[i];
        nb += b[i] * b[i];
    }
    if na <= 0.0 || nb <= 0.0 {
        return 0.0;
    }
    dot / (na.sqrt() * nb.sqrt())
}

/// In-place L2 normalization (no-op on a zero vector).
pub fn l2_normalize(v: &mut [f32]) {
    let n: f32 = v.iter().map(|x| x * x).sum::<f32>().sqrt();
    if n > 0.0 {
        for x in v.iter_mut() {
            *x /= n;
        }
    }
}

/// Which built-in tier to load.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Tier {
    /// Static neural projection only.
    Static,
    /// Static neural projection + Cognitive Resonance Projection subspace (default for Tier 1).
    Resonance,
    /// Resonance subspace only (no weights needed; lexical/identifier matching, not semantic).
    Lexical,
    /// Pure-Rust transformer encoder (Tier 2).
    Neural,
}

impl Tier {
    pub fn parse(s: &str) -> Result<Tier> {
        match s.to_ascii_lowercase().as_str() {
            "static" => Ok(Tier::Static),
            "resonance" | "hybrid" => Ok(Tier::Resonance),
            "lexical" | "hash" => Ok(Tier::Lexical),
            "neural" | "transformer" => Ok(Tier::Neural),
            other => err(format!(
                "unknown tier {other:?} (static | resonance | lexical | neural)"
            )),
        }
    }
}

/// Load a built-in embedder for `tier` from a model directory.
///
/// `dir` must contain `tokenizer.json` (or `vocab.txt`), `config.json` and
/// `model.safetensors`. It is ignored for [`Tier::Lexical`].
pub fn load(tier: Tier, dir: Option<&std::path::Path>) -> Result<Box<dyn Embedder>> {
    if tier == Tier::Lexical {
        return Ok(Box::new(resonance::LexicalEmbedder::new(
            ResonanceConfig::default(),
        )));
    }
    let Some(dir) = dir else {
        return err("this tier needs a model directory");
    };
    match tier {
        Tier::Static => Ok(Box::new(StaticNeuralEmbedder::load_dir(dir)?)),
        Tier::Resonance => Ok(Box::new(
            StaticNeuralEmbedder::load_dir(dir)?.with_resonance(ResonanceConfig::default()),
        )),
        Tier::Neural => Ok(Box::new(TransformerEmbedder::load_dir(dir)?)),
        Tier::Lexical => unreachable!(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cosine_basics() {
        assert!((cosine(&[1.0, 0.0], &[1.0, 0.0]) - 1.0).abs() < 1e-6);
        assert!(cosine(&[1.0, 0.0], &[0.0, 1.0]).abs() < 1e-6);
        assert_eq!(cosine(&[0.0, 0.0], &[1.0, 0.0]), 0.0);
        let mut v = vec![3.0, 4.0];
        l2_normalize(&mut v);
        assert!((v[0] - 0.6).abs() < 1e-6 && (v[1] - 0.8).abs() < 1e-6);
    }

    #[test]
    fn tier_parse() {
        assert_eq!(Tier::parse("neural").unwrap(), Tier::Neural);
        assert_eq!(Tier::parse("Resonance").unwrap(), Tier::Resonance);
        assert!(Tier::parse("nope").is_err());
    }
}
