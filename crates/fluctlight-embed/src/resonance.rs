//! **Cognitive Resonance Projection** — a deterministic, weight-free sparse-to-dense
//! subspace that preserves exact identifiers and morphology.
//!
//! Dense static embeddings blur `invoice #4821` and `invoice #4822` together and
//! often under-weight rare identifiers (`FLU-45`, `src/main.rs`). The resonance
//! subspace hashes three feature families into a fixed number of signed buckets:
//!
//! 1. **identifier atoms** — whole tokens that contain digits or structural symbols
//!    (`#`, `-`, `_`, `/`, `.`, `@`, `:`), kept verbatim with a high weight;
//! 2. **stemmed content words** — lowercase, light suffix stripping, stopwords removed;
//! 3. **character trigrams** of each stemmed word (morphology / typo tolerance).
//!
//! The result is L2-normalized. When concatenated with a normalized semantic vector as
//! `[sqrt(a)·semantic, sqrt(1-a)·resonance]`, the cosine of two unified vectors is exactly
//! `a·cos_semantic + (1-a)·cos_resonance`: one vector, one dot product, both signals.

use crate::{l2_normalize, Embedder};

/// Configuration of the resonance subspace.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ResonanceConfig {
    /// Number of hashed buckets.
    pub dim: usize,
    /// Weight of identifier atoms.
    pub id_weight: f32,
    /// Weight of stemmed content words.
    pub word_weight: f32,
    /// Total weight spread over a word's character trigrams.
    pub ngram_weight: f32,
    /// Share of the semantic subspace in the unified vector (`a` above), 0..=1.
    pub semantic_share: f32,
}

impl Default for ResonanceConfig {
    fn default() -> Self {
        ResonanceConfig {
            dim: 256,
            id_weight: 2.5,
            word_weight: 1.0,
            ngram_weight: 0.6,
            semantic_share: 0.8,
        }
    }
}

const STOPWORDS: &[&str] = &[
    "a", "an", "the", "and", "or", "but", "of", "to", "in", "on", "at", "for", "with", "by",
    "from", "is", "are", "was", "were", "be", "been", "am", "i", "me", "my", "we", "our", "you",
    "your", "he", "she", "it", "its", "they", "them", "their", "this", "that", "these", "those",
    "do", "does", "did", "has", "have", "had", "what", "which", "who", "whom", "where", "when",
    "how", "why", "as", "so", "if", "than", "then", "there", "here", "about", "into", "s",
];

const SUFFIXES: &[(&str, &str)] = &[
    ("ational", "ate"),
    ("ations", ""),
    ("ation", ""),
    ("ences", ""),
    ("ence", ""),
    ("ances", ""),
    ("ance", ""),
    ("ments", ""),
    ("ment", ""),
    ("ities", ""),
    ("ity", ""),
    ("ings", ""),
    ("ing", ""),
    ("ies", "y"),
    ("ied", "y"),
    ("edly", ""),
    ("ed", ""),
    ("ly", ""),
    ("es", ""),
    ("s", ""),
];

/// Light, deterministic suffix stripping (keeps at least 3 characters of stem).
pub fn stem(word: &str) -> String {
    for (suf, rep) in SUFFIXES {
        if let Some(base) = word.strip_suffix(suf) {
            if base.chars().count() >= 3 {
                return format!("{base}{rep}");
            }
        }
    }
    word.to_string()
}

fn fnv1a(ns: u8, s: &str) -> u64 {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325 ^ (ns as u64);
    h = h.wrapping_mul(0x0000_0100_0000_01b3);
    for b in s.as_bytes() {
        h ^= *b as u64;
        h = h.wrapping_mul(0x0000_0100_0000_01b3);
    }
    // final avalanche (splitmix64)
    h ^= h >> 30;
    h = h.wrapping_mul(0xbf58_476d_1ce4_e5b9);
    h ^= h >> 27;
    h = h.wrapping_mul(0x94d0_49bb_1331_11eb);
    h ^ (h >> 31)
}

fn add(v: &mut [f32], ns: u8, feat: &str, w: f32) {
    let h = fnv1a(ns, feat);
    let idx = (h % v.len() as u64) as usize;
    let sign = if h >> 63 == 0 { 1.0 } else { -1.0 };
    v[idx] += sign * w;
}

fn is_identifier(tok: &str) -> bool {
    let has_alnum = tok.chars().any(|c| c.is_alphanumeric());
    has_alnum
        && (tok.chars().any(|c| c.is_ascii_digit())
            || tok.contains(['#', '_', '/', '\\', '@', ':'])
            || tok
                .trim_matches(|c: char| !c.is_alphanumeric())
                .contains(['-', '.']))
}

/// Compute the L2-normalized resonance vector of `text`.
pub fn resonance_vector(text: &str, cfg: &ResonanceConfig) -> Vec<f32> {
    let mut v = vec![0f32; cfg.dim.max(1)];
    let lower = text.to_lowercase();
    for raw in lower.split_whitespace() {
        let tok = raw.trim_matches(|c: char| {
            matches!(
                c,
                ',' | ';' | '!' | '?' | '"' | '\'' | '(' | ')' | '[' | ']' | '{' | '}' | '<' | '>'
            )
        });
        let tok = tok.trim_end_matches(['.', ':']);
        if tok.is_empty() {
            continue;
        }
        if is_identifier(tok) {
            add(&mut v, 1, tok, cfg.id_weight);
        }
        for word in tok.split(|c: char| !c.is_alphanumeric()) {
            if word.is_empty() || STOPWORDS.contains(&word) {
                continue;
            }
            let st = stem(word);
            add(&mut v, 2, &st, cfg.word_weight);
            if word.chars().all(|c| c.is_ascii_digit()) {
                continue;
            }
            let padded: Vec<char> = format!("<{st}>").chars().collect();
            if padded.len() >= 3 {
                let grams = padded.len() - 2;
                let w = cfg.ngram_weight / (grams as f32).sqrt();
                for i in 0..grams {
                    let g: String = padded[i..i + 3].iter().collect();
                    add(&mut v, 3, &g, w);
                }
            }
        }
    }
    l2_normalize(&mut v);
    v
}

/// Resonance-only embedder: needs no weights; useful as an offline floor and for tests.
/// It matches shared words, stems, identifiers and morphology — not true paraphrases.
pub struct LexicalEmbedder {
    cfg: ResonanceConfig,
}

impl LexicalEmbedder {
    pub fn new(cfg: ResonanceConfig) -> Self {
        LexicalEmbedder { cfg }
    }
}

impl Embedder for LexicalEmbedder {
    fn dim(&self) -> usize {
        self.cfg.dim
    }
    fn name(&self) -> &str {
        "resonance-lexical"
    }
    fn embed(&self, text: &str) -> Vec<f32> {
        resonance_vector(text, &self.cfg)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cosine;

    #[test]
    fn deterministic_and_normalized() {
        let c = ResonanceConfig::default();
        let a = resonance_vector("Invoice #4821 for ACME", &c);
        let b = resonance_vector("Invoice #4821 for ACME", &c);
        assert_eq!(a, b);
        let n: f32 = a.iter().map(|x| x * x).sum();
        assert!((n - 1.0).abs() < 1e-5);
        assert!(resonance_vector("", &c).iter().all(|x| *x == 0.0));
    }

    #[test]
    fn identifiers_discriminate() {
        let c = ResonanceConfig::default();
        let q = resonance_vector("what was invoice #4821?", &c);
        let hit = resonance_vector("Paid invoice #4821 on Monday", &c);
        let miss = resonance_vector("Paid invoice #4822 on Monday", &c);
        assert!(cosine(&q, &hit) > cosine(&q, &miss) + 0.1);
        let f = resonance_vector("status of FLU-45", &c);
        assert!(
            cosine(&f, &resonance_vector("FLU-45 merged", &c))
                > cosine(&f, &resonance_vector("FLU-44 merged", &c))
        );
    }

    #[test]
    fn stems_bridge_morphology() {
        assert_eq!(stem("prefers"), "prefer");
        assert_eq!(stem("preference"), "prefer");
        let c = ResonanceConfig::default();
        let a = resonance_vector("user prefers dark mode", &c);
        let b = resonance_vector("theme preference", &c);
        assert!(cosine(&a, &b) > 0.1);
    }
}
