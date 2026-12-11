//! Separation-gated ingest — DG confusion risk blocks near-duplicate chat claims.

use std::borrow::Cow;
use std::collections::HashSet;

use crate::hippocampus::Hippocampus;
use crate::types::Episode;

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize, PartialEq)]
pub struct SeparationGateResult {
    pub allowed: bool,
    pub confusion_risk: f32,
    pub separation_index: f32,
    pub max_overlap: f32,
    pub reason: Option<String>,
    /// The engram this candidate collided with, when the gate rejects it.
    ///
    /// The argmax is already computed to make the decision; surfacing it turns a rejection
    /// from a dead end (HTTP 200 with a nil engram id) into something actionable — the
    /// caller can `POST /api/v1/reconsolidate` against this id to correct the existing
    /// memory instead of silently losing the write.
    #[serde(default)]
    pub best_peer: Option<uuid::Uuid>,
}

pub fn gate_enabled() -> bool {
    std::env::var("FLUCTLIGHT_SEPARATION_GATE")
        .map(|v| v != "0" && v.to_lowercase() != "false")
        .unwrap_or(true)
}

pub fn min_separation_threshold() -> f32 {
    std::env::var("FLUCTLIGHT_MIN_SEPARATION")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(0.35)
}

pub fn overlap_window() -> usize {
    std::env::var("FLUCTLIGHT_SEPARATION_OVERLAP_WINDOW")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(512)
}

/// `word.to_lowercase()`, borrowed when lowercasing would not change it.
///
/// Borrowing requires every char to lowercase to exactly itself, which is what
/// `str::to_lowercase` then produces (its one context-sensitive rule, final sigma, only
/// applies to 'Σ', which does not map to itself and so always takes the owned path).
fn lowercase_word(word: &str) -> Cow<'_, str> {
    let unchanged = word.chars().all(|c| {
        let mut l = c.to_lowercase();
        l.next() == Some(c) && l.next().is_none()
    });
    if unchanged {
        Cow::Borrowed(word)
    } else {
        Cow::Owned(word.to_lowercase())
    }
}

/// (|probe ∩ words|, |probe ∪ words|) where `words` is the set of lowercased
/// whitespace-separated words of `content`; `None` when `content` has no words.
///
/// The same counts as building `HashSet<String>` of `content` and calling
/// `intersection`/`union`, without allocating a String for words that are already
/// lowercase (see `lowercase_word`). The gate runs this for up to 512 peers per write.
fn word_overlap(probe: &HashSet<String>, content: &str) -> Option<(usize, usize)> {
    let words: HashSet<Cow<'_, str>> = content.split_whitespace().map(lowercase_word).collect();
    if words.is_empty() {
        return None;
    }
    let inter = words.iter().filter(|w| probe.contains(w.as_ref())).count();
    Some((inter, probe.len() + words.len() - inter))
}

pub fn assess(
    hippocampus: &Hippocampus,
    episode: &Episode,
    life_id: uuid::Uuid,
    codec: u8,
) -> SeparationGateResult {
    let probe: HashSet<String> = episode
        .content
        .split_whitespace()
        .map(|s| s.to_lowercase())
        .collect();
    if probe.is_empty() {
        return SeparationGateResult {
            allowed: true,
            confusion_risk: 0.0,
            separation_index: 1.0,
            max_overlap: 0.0,
            reason: None,
            best_peer: None,
        };
    }
    let window = overlap_window();
    let peers = hippocampus.tail_for_life(life_id, window);

    // The candidate's own content code, derived the same way the dentate gyrus will derive
    // it if this write is admitted.
    let probe_granules = crate::dentate::expand_granules(
        &crate::tokenize::tokenize_rich(
            &episode.content,
            &episode.context,
            episode.outcome.as_deref(),
        ),
        life_id,
        codec,
    );

    let mut best_overlap = 0.0f32;
    let mut best_sep = 1.0f32;
    let mut best_peer = None;
    for e in peers {
        let Some((inter_n, union_n)) = word_overlap(&probe, &e.episode.content) else {
            continue;
        };
        let inter = inter_n as f32;
        let union = union_n as f32;
        let jaccard = if union > 0.0 { inter / union } else { 0.0 };
        if jaccard > best_overlap {
            best_overlap = jaccard;
            best_peer = Some(e.id);
            // Separation is measured against the peer's CLEAN content code.
            //
            // This used to be `e.separation_index.max(1.0 - jaccard)`. `separation_index` is
            // `1.0 - max_overlap_after`, which is high precisely *because* the dentate gyrus
            // fabricated separator neurons for that peer when it was itself admitted. Reading
            // it here let a candidate inherit its neighbour's manufactured distinctness: a
            // near-duplicate of a heavily-separated engram cleared the threshold and was
            // admitted. The gate must measure how far apart the two *contents* are, not how
            // hard the engine previously worked to file the peer away from something else.
            best_sep = 1.0
                - crate::derive::neuron_jaccard(
                    &probe_granules,
                    &crate::derive::content_dg(e, codec),
                );
        }
    }
    let threshold = min_separation_threshold();
    let allowed = if best_overlap >= 0.85 {
        false
    } else {
        best_overlap < 0.72 || best_sep >= threshold
    };
    SeparationGateResult {
        allowed,
        confusion_risk: best_overlap,
        separation_index: best_sep,
        max_overlap: best_overlap,
        reason: if allowed {
            None
        } else {
            Some(format!(
                "separation gate: overlap={best_overlap:.2} sep={best_sep:.2} < {threshold:.2}"
            ))
        },
        best_peer,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The former per-peer computation: `HashSet<String>` + `intersection` / `union`.
    fn word_overlap_reference(probe: &HashSet<String>, content: &str) -> Option<(usize, usize)> {
        let existing: HashSet<String> = content
            .split_whitespace()
            .map(|s| s.to_lowercase())
            .collect();
        if existing.is_empty() {
            return None;
        }
        Some((
            probe.intersection(&existing).count(),
            probe.union(&existing).count(),
        ))
    }

    /// `assess` before this branch (9505b2cf: a HashSet<String> per peer, probe code derived
    /// eagerly), verbatim except for its name.
    fn assess_reference(
        hippocampus: &Hippocampus,
        episode: &Episode,
        life_id: uuid::Uuid,
        codec: u8,
    ) -> SeparationGateResult {
        let probe: HashSet<String> = episode
            .content
            .split_whitespace()
            .map(|s| s.to_lowercase())
            .collect();
        if probe.is_empty() {
            return SeparationGateResult {
                allowed: true,
                confusion_risk: 0.0,
                separation_index: 1.0,
                max_overlap: 0.0,
                reason: None,
                best_peer: None,
            };
        }
        let window = overlap_window();
        let peers = hippocampus.tail_for_life(life_id, window);

        // The candidate's own content code, derived the same way the dentate gyrus will derive
        // it if this write is admitted.
        let probe_granules = crate::dentate::expand_granules(
            &crate::tokenize::tokenize_rich(
                &episode.content,
                &episode.context,
                episode.outcome.as_deref(),
            ),
            life_id,
            codec,
        );

        let mut best_overlap = 0.0f32;
        let mut best_sep = 1.0f32;
        let mut best_peer = None;
        for e in peers {
            let existing: HashSet<String> = e
                .episode
                .content
                .split_whitespace()
                .map(|s| s.to_lowercase())
                .collect();
            if existing.is_empty() {
                continue;
            }
            let inter = probe.intersection(&existing).count() as f32;
            let union = probe.union(&existing).count() as f32;
            let jaccard = if union > 0.0 { inter / union } else { 0.0 };
            if jaccard > best_overlap {
                best_overlap = jaccard;
                best_peer = Some(e.id);
                // Separation is measured against the peer's CLEAN content code.
                //
                // This used to be `e.separation_index.max(1.0 - jaccard)`. `separation_index` is
                // `1.0 - max_overlap_after`, which is high precisely *because* the dentate gyrus
                // fabricated separator neurons for that peer when it was itself admitted. Reading
                // it here let a candidate inherit its neighbour's manufactured distinctness: a
                // near-duplicate of a heavily-separated engram cleared the threshold and was
                // admitted. The gate must measure how far apart the two *contents* are, not how
                // hard the engine previously worked to file the peer away from something else.
                best_sep = 1.0
                    - crate::derive::neuron_jaccard(
                        &probe_granules,
                        &crate::derive::content_dg(e, codec),
                    );
            }
        }
        let threshold = min_separation_threshold();
        let allowed = if best_overlap >= 0.85 {
            false
        } else {
            best_overlap < 0.72 || best_sep >= threshold
        };
        SeparationGateResult {
            allowed,
            confusion_risk: best_overlap,
            separation_index: best_sep,
            max_overlap: best_overlap,
            reason: if allowed {
                None
            } else {
                Some(format!(
                    "separation gate: overlap={best_overlap:.2} sep={best_sep:.2} < {threshold:.2}"
                ))
            },
            best_peer,
        }
    }

    #[test]
    fn assess_matches_reference_on_random_windows() {
        let vocab = [
            "Alice", "alice", "ALICE", "bob", "Bob:", "park", "Park.", "the", "went", "to", "dog",
            "Paris", "trip", "book", "lake", "ΟΔΟΣ", "οδος", "café", "CAFÉ", "late",
        ];
        let mut state = 0x5851_f42d_4c95_7f2du64;
        let mut next = move |n: u64| {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            state % n
        };
        let life = uuid::Uuid::from_u128(7);
        let codec = crate::id::CURRENT_CODEC;
        let mut hippocampus = Hippocampus::default();
        let mut checked = 0;
        let mut rejected = 0;
        let mut texts: Vec<String> = Vec::new();
        for k in 0..600u64 {
            let content = if !texts.is_empty() && next(3) == 0 {
                let base = texts[next(texts.len() as u64) as usize].clone();
                if next(2) == 0 {
                    base.to_uppercase()
                } else {
                    format!("{base} {}", vocab[next(vocab.len() as u64) as usize])
                }
            } else {
                (0..next(12))
                    .map(|_| vocab[next(vocab.len() as u64) as usize])
                    .collect::<Vec<_>>()
                    .join(" ")
            };
            texts.push(content.clone());
            let episode = Episode::new(content, "api", 0.5);
            let got = assess(&hippocampus, &episode, life, codec);
            let want = assess_reference(&hippocampus, &episode, life, codec);
            assert_eq!(got, want, "write {k}: {:?}", episode.content);
            checked += 1;
            rejected += (!got.allowed) as u32;
            let id = uuid::Uuid::from_u128(1000 + k as u128);
            let window = hippocampus.tail_for_life(life, 64);
            let sep = crate::dentate::separate_episode(&episode, life, id, k, &window, codec);
            let mut engram = crate::engram::Engram::from_separation(life, episode, 0.5, k, 1, &sep);
            engram.id = id;
            hippocampus.encode(engram);
        }
        assert_eq!(checked, 600);
        assert!(rejected > 0, "precondition: some writes must be rejected");
    }

    #[test]
    fn lowercase_word_equals_to_lowercase() {
        for w in [
            "",
            "a",
            "A",
            "alice",
            "Alice",
            "ALICE",
            "Alice:",
            "don't",
            "Straße",
            "STRASSE",
            "ΟΔΟΣ",
            "Σ",
            "σ",
            "ς",
            "ǅ",
            "ǆ",
            "İstanbul",
            "i̇",
            "ﬃ",
            "Ω",
            "ω",
            "K",
            "123",
            "😀",
            "café",
            "CAFÉ",
            "Ǳ",
            "ẞ",
        ] {
            assert_eq!(lowercase_word(w), w.to_lowercase(), "{w:?}");
        }
    }

    #[test]
    fn word_overlap_matches_hashset_reference() {
        let vocab = [
            "Alice", "alice", "ALICE", "bob", "Bob:", "park", "Park.", "the", "The", "ΟΔΟΣ",
            "οδος", "Straße", "straße", "İ", "i̇", "dog", "café", "CAFÉ", "😀", "a",
        ];
        let mut state = 0x2545_f491_4f6c_dd1du64;
        let mut next = move |n: u64| {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            state % n
        };
        for case in 0..5_000 {
            let mut sentence = |max: u64| -> String {
                (0..next(max))
                    .map(|_| vocab[next(vocab.len() as u64) as usize])
                    .collect::<Vec<_>>()
                    .join(if case % 3 == 0 { "  \t" } else { " " })
            };
            let probe_text = sentence(10);
            let content = sentence(12);
            let probe: HashSet<String> = probe_text
                .split_whitespace()
                .map(|s| s.to_lowercase())
                .collect();
            assert_eq!(
                word_overlap(&probe, &content),
                word_overlap_reference(&probe, &content),
                "case {case}: {probe_text:?} / {content:?}"
            );
        }
    }
}
