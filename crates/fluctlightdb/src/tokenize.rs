use std::collections::HashSet;

/// Rich lexical + structural tokens (entorhinal cortex input).
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct RichToken {
    pub surface: String,
    pub kind: TokenKind,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum TokenKind {
    Content,
    Context,
    Outcome,
    Bigram,
    Trigram,
    Structural,
}

const STOP: &[&str] = &[
    "the", "a", "an", "and", "or", "to", "of", "in", "on", "at", "is", "was", "it", "for", "with",
];

/// FNV-1a, for the per-call dedup set of [`tokenize_rich`]: surfaces are short, the set
/// lives for one call, and only membership is used (never iteration order).
#[derive(Default)]
struct SurfaceHasher(u64);

impl std::hash::Hasher for SurfaceHasher {
    fn write(&mut self, bytes: &[u8]) {
        let mut h = if self.0 == 0 {
            0xcbf2_9ce4_8422_2325
        } else {
            self.0
        };
        for &b in bytes {
            h = (h ^ u64::from(b)).wrapping_mul(0x0000_0100_0000_01b3);
        }
        self.0 = h;
    }

    fn finish(&self) -> u64 {
        self.0
    }
}

/// Words of already-lowercased text: alphanumeric runs of at least 2 bytes.
fn lowercase_words(lc: &str) -> impl Iterator<Item = &str> {
    lc.split(|c: char| !c.is_alphanumeric())
        .filter(|t| t.len() >= 2)
}

/// Multi-layer tokenization: unigrams + n-grams + role prefixes (EC layer input).
///
/// Order: content, context and outcome unigrams, content bigrams, content trigrams, then
/// the context and content-head structural tokens; each surface is kept at its first
/// occurrence. Every lowercased text is split once and surfaces are built without
/// `format!`; tokens are identical to the `format!`/`HashSet<String>` version this replaced.
pub fn tokenize_rich(content: &str, context: &str, outcome: Option<&str>) -> Vec<RichToken> {
    let content_lc = content.to_lowercase();
    let content_words: Vec<&str> = lowercase_words(&content_lc).collect();
    let context_lc = context.to_lowercase();
    let mut out: Vec<RichToken> = Vec::with_capacity(3 * content_words.len() + 8);
    let mut push = |parts: &[&str], kind: TokenKind| {
        let mut surface = String::with_capacity(parts.iter().map(|p| p.len()).sum());
        for p in parts {
            surface.push_str(p);
        }
        if surface.len() < 2 || STOP.contains(&surface.as_str()) {
            return;
        }
        out.push(RichToken { surface, kind });
    };

    for w in &content_words {
        push(&["c:", w], TokenKind::Content);
    }
    for w in lowercase_words(&context_lc) {
        push(&["x:", w], TokenKind::Context);
    }
    if let Some(o) = outcome {
        let outcome_lc = o.to_lowercase();
        for w in lowercase_words(&outcome_lc) {
            push(&["o:", w], TokenKind::Outcome);
        }
    }
    for pair in content_words.windows(2) {
        push(&["bg:c:", pair[0], "_", pair[1]], TokenKind::Bigram);
    }
    for tri in content_words.windows(3) {
        push(
            &["tg:c:", tri[0], "_", tri[1], "_", tri[2]],
            TokenKind::Trigram,
        );
    }
    push(
        &["ctx@", &slug_lowercase(&context_lc)],
        TokenKind::Structural,
    );
    let head: String = content.chars().take(48).collect();
    push(
        &["sum@", &slug_lowercase(&head.to_lowercase())],
        TokenKind::Structural,
    );

    // Keep each surface's first occurrence.
    let keep: Vec<bool> = {
        let mut seen: HashSet<&str, std::hash::BuildHasherDefault<SurfaceHasher>> =
            HashSet::with_capacity_and_hasher(out.len(), Default::default());
        out.iter()
            .map(|t| seen.insert(t.surface.as_str()))
            .collect()
    };
    let mut keep = keep.into_iter();
    out.retain(|_| keep.next().unwrap_or(false));
    out
}

pub fn tokenize(text: &str) -> Vec<String> {
    words(text)
}

/// First six words of already-lowercased text, joined by `_`.
fn slug_lowercase(lc: &str) -> String {
    lowercase_words(lc).take(6).collect::<Vec<_>>().join("_")
}

fn words(text: &str) -> Vec<String> {
    text.to_lowercase()
        .split(|c: char| !c.is_alphanumeric())
        .filter(|t| t.len() >= 2)
        .map(|s| s.to_string())
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The `format!` / `HashSet<String>` tokenizer [`tokenize_rich`] replaced: the reference
    /// it must match token for token.
    fn tokenize_rich_reference(
        content: &str,
        context: &str,
        outcome: Option<&str>,
    ) -> Vec<RichToken> {
        fn slug(s: &str) -> String {
            words(s).into_iter().take(6).collect::<Vec<_>>().join("_")
        }
        let mut out = Vec::new();
        let mut seen = HashSet::new();
        let mut push = |surface: String, kind: TokenKind| {
            if surface.len() < 2 || STOP.contains(&surface.as_str()) {
                return;
            }
            if seen.insert(surface.clone()) {
                out.push(RichToken { surface, kind });
            }
        };
        for w in words(content) {
            push(format!("c:{w}"), TokenKind::Content);
        }
        for w in words(context) {
            push(format!("x:{w}"), TokenKind::Context);
        }
        if let Some(o) = outcome {
            for w in words(o) {
                push(format!("o:{w}"), TokenKind::Outcome);
            }
        }
        let content_words = words(content);
        for pair in content_words.windows(2) {
            push(format!("bg:c:{}_{}", pair[0], pair[1]), TokenKind::Bigram);
        }
        for tri in content_words.windows(3) {
            push(
                format!("tg:c:{}_{}_{}", tri[0], tri[1], tri[2]),
                TokenKind::Trigram,
            );
        }
        push(format!("ctx@{}", slug(context)), TokenKind::Structural);
        push(
            format!(
                "sum@{}",
                slug(&content.chars().take(48).collect::<String>())
            ),
            TokenKind::Structural,
        );
        out
    }

    /// `miri_` prefix: runs in the CI Miri job (pure Rust, no FFI).
    #[test]
    fn miri_tokenize_rich_matches_reference() {
        let texts = [
            "",
            "x",
            "a b c",
            "the the the cat the cat",
            "Caroline: I went to the LGBTQ support group yesterday and it was so powerful.",
            "Hello, WORLD! hello world 123 4 hello-world",
            "\u{c4}\u{d6}\u{dc} stra\u{df}e \u{130}stanbul \u{1c5} TEST \u{3a3}\u{3a3}",
            "repeat repeat repeat repeat repeat repeat repeat repeat repeat",
            "a very long content line that keeps going past the forty eight character head",
        ];
        for content in texts {
            for context in ["", "session", "Session 2 / May 8", content] {
                for outcome in [None, Some("good"), Some(content)] {
                    assert_eq!(
                        tokenize_rich(content, context, outcome),
                        tokenize_rich_reference(content, context, outcome),
                        "{content:?} {context:?} {outcome:?}"
                    );
                }
            }
        }
    }

    #[test]
    fn rich_tokens_include_roles_and_ngrams() {
        let t = tokenize_rich(
            "agent completed task successfully",
            "workspace",
            Some("saved"),
        );
        assert!(t.iter().any(|x| x.surface.starts_with("c:agent")));
        assert!(t.iter().any(|x| x.surface.starts_with("x:workspace")));
        assert!(t.iter().any(|x| x.surface.starts_with("o:saved")));
        assert!(t.iter().any(|x| x.kind == TokenKind::Bigram));
    }
}
