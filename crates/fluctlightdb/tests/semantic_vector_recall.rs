//! Recall with a caller-supplied `semantic_vector` when the cue shares no words with the
//! memory it should find (the M1 paraphrase case).
//!
//! That recall without a vector is unchanged is pinned at unit level, where it is
//! deterministic: `activation::tests` (default blend bit for bit against the previous
//! implementation, including a cue vector with no similar candidate) and `index::tests`
//! (no cue vector: the candidate list does not depend on stored vectors). Across separate
//! brains, plain recall scores are not reproducible run to run (fresh life/engram ids feed
//! neuron hashing), so a cross-build golden list would be flaky.
//!
//! The store mimics a LoCoMo conversation: a few hundred turns that all share words with
//! the cue (names, topic words), each with an unrelated vector, and one target turn with
//! zero word overlap whose vector is the cue's nearest neighbour.

use fluctlightdb::{Episode, FluctlightBrain};

const DIM: usize = 64;
const N_DISTRACTORS: usize = 300;
const CUE: &str = "Where did Jolene buy her bracelet?";
const TARGET: &str = "Picked it up in Paris twelve months back, at a tiny market stall.";

/// Deterministic xorshift vectors so every run sees identical floats.
struct Rng(u64);
impl Rng {
    fn next_f32(&mut self) -> f32 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        ((self.0 >> 40) as f32 / (1u64 << 24) as f32) * 2.0 - 1.0
    }
    fn vector(&mut self) -> Vec<f32> {
        (0..DIM).map(|_| self.next_f32()).collect()
    }
}

fn episode(content: String, vector: Option<Vec<f32>>) -> Episode {
    let mut ep = Episode::new(content, "conv", 0.5);
    ep.semantic_vector = vector;
    ep
}

fn distractor(i: usize) -> String {
    // Every distractor shares cue words ("Jolene", "bracelet", "buy") but says something else.
    let topics = [
        "yoga",
        "snakes",
        "exams",
        "gardening",
        "video games",
        "surfing",
        "tea",
    ];
    format!(
        "Jolene: I want to buy a new bracelet for my {} class number {i}, the one with the {} theme.",
        topics[i % topics.len()],
        topics[(i * 3 + 1) % topics.len()]
    )
}

/// Returns (brain, cue vector, target engram id). `store` attaches a directory so the
/// recall index is the persistent sidecar (FTS5 + HNSW); otherwise it is in memory.
fn build(
    store: Option<&std::path::Path>,
    with_vectors: bool,
) -> (FluctlightBrain, Vec<f32>, uuid::Uuid) {
    let mut rng = Rng(0x9E37_79B9_7F4A_7C15);
    let cue_vec = rng.vector();
    let mut brain = FluctlightBrain::new();
    if let Some(p) = store {
        std::fs::create_dir_all(p).unwrap();
        brain.attach_store_path(p.to_path_buf());
    }
    let mut target = None;
    for i in 0..N_DISTRACTORS {
        let v = rng.vector();
        brain
            .experience(episode(distractor(i), with_vectors.then_some(v)))
            .unwrap();
        if i == N_DISTRACTORS / 2 {
            // Near the cue: cosine about 0.95 against the cue, about 0 against distractors.
            let near: Vec<f32> = cue_vec.iter().map(|x| x + 0.3 * rng.next_f32()).collect();
            let r = brain
                .experience(episode(TARGET.to_string(), with_vectors.then_some(near)))
                .unwrap();
            assert!(!r.gate_rejected, "target must be stored");
            target = Some(r.engram_id);
        }
    }
    if store.is_some() {
        assert!(brain.has_sidecar_index());
    }
    (brain, cue_vec, target.unwrap())
}

fn rank_of(
    brain: &FluctlightBrain,
    cue_vec: Option<&[f32]>,
    target: uuid::Uuid,
    k: usize,
) -> Option<usize> {
    brain
        .activate_scoped(CUE, cue_vec, None, k)
        .recalls
        .iter()
        .position(|r| r.engram_id == target)
        .map(|p| p + 1)
}

#[test]
fn zero_overlap_target_recalled_with_vector_sidecar_store() {
    let dir = tempfile::tempdir().unwrap();
    let (brain, cue_vec, target) = build(Some(&dir.path().join("b.brain")), true);
    let rank = rank_of(&brain, Some(&cue_vec), target, 5);
    assert!(
        rank.is_some(),
        "zero-overlap target with the nearest vector must be in the top 5 (sidecar index)"
    );
}

#[test]
fn zero_overlap_target_recalled_with_vector_in_memory() {
    let (brain, cue_vec, target) = build(None, true);
    let rank = rank_of(&brain, Some(&cue_vec), target, 5);
    assert!(
        rank.is_some(),
        "zero-overlap target with the nearest vector must be in the top 5 (in-memory index)"
    );
}

/// Without a cue vector the cue has no word in common with the target, so lexical and
/// spreading-activation recall must not surface it; the vector path is opt-in.
#[test]
fn zero_overlap_target_not_recalled_without_vector() {
    let dir = tempfile::tempdir().unwrap();
    let (brain, _cue_vec, target) = build(Some(&dir.path().join("b.brain")), true);
    assert_eq!(rank_of(&brain, None, target, 5), None);
}

/// The activation cache used to key on (cue, agent, top_k) only: a vector recall made
/// within the TTL of a plain recall of the same text got the plain result back.
#[test]
fn cached_plain_recall_does_not_shadow_vector_recall() {
    let dir = tempfile::tempdir().unwrap();
    let (brain, cue_vec, target) = build(Some(&dir.path().join("b.brain")), true);
    assert_eq!(
        rank_of(&brain, None, target, 5),
        None,
        "plain recall first (fills the cache)"
    );
    assert!(
        rank_of(&brain, Some(&cue_vec), target, 5).is_some(),
        "the same cue with a vector must not be served the cached plain result"
    );
    // And the reverse order: a cached vector result must not answer a plain recall.
    assert_eq!(rank_of(&brain, None, target, 5), None);
}
