#[cfg(test)]
use std::collections::HashSet;

use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::engram::Engram;
use crate::id::NeuronId;
use crate::tokenize::{tokenize_rich, RichToken};
use crate::types::Episode;

/// Granule cells per EC token — sparse expansion (~2–4% of pool in biology).
pub(crate) const GRANULES_PER_TOKEN: u32 = 2;
const OVERLAP_THRESHOLD: f32 = 0.28;
/// Upper bound on artificial separator neurons the DG will append to push a new
/// engram's code away from an existing one. `derive::content_dg` recomputes exactly this
/// many candidate seeds to subtract them back out.
pub const MAX_SEPARATOR_ATTEMPTS: u32 = 6;

/// Result of dentate gyrus pattern separation (Marr DG → CA3).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct SeparationResult {
    pub ec_neurons: Vec<NeuronId>,
    pub dg_neurons: Vec<NeuronId>,
    pub ca3_neurons: Vec<NeuronId>,
    /// 1.0 = fully orthogonal to nearest neighbor engram.
    pub separation_index: f32,
    pub max_overlap_before: f32,
    pub max_overlap_after: f32,
    pub separators_added: u32,
    pub token_count: usize,
}

pub fn separate_episode(
    episode: &Episode,
    life_id: Uuid,
    engram_id: Uuid,
    tick: u64,
    existing: &[&Engram],
    codec: u8,
) -> SeparationResult {
    let rich = tokenize_rich(
        &episode.content,
        &episode.context,
        episode.outcome.as_deref(),
    );

    let ec_neurons = ec_neurons(&rich, codec);

    let mut dg_neurons = expand_granules(&rich, life_id, codec);

    // `overlap` is always the max Jaccard of the *current* `dg_neurons` against the window;
    // it is recomputed exactly when `dg_neurons` changes (one pass per state, instead of
    // separate passes for "before", every loop test and "after" over the same state).
    let mut overlap = max_jaccard_single(&dg_neurons, existing);
    let max_overlap_before = overlap;

    let mut separators_added = 0u32;
    let mut attempt = 0u32;
    while overlap > OVERLAP_THRESHOLD && attempt < MAX_SEPARATOR_ATTEMPTS {
        let sep = NeuronId::from_seeds_with(
            codec,
            &[
                "sep",
                &engram_id.to_string(),
                &attempt.to_string(),
                &tick.to_string(),
            ],
        );
        dg_neurons.push(sep);
        separators_added += 1;
        attempt += 1;
        overlap = max_jaccard_single(&dg_neurons, existing);
    }

    let max_overlap_after = overlap;
    let separation_index = (1.0 - max_overlap_after).clamp(0.0, 1.0);

    let mut ca3_neurons = dg_neurons.clone();
    // CA3 recurrent binding — pairwise within sparse code
    for i in 0..dg_neurons.len().saturating_sub(1) {
        ca3_neurons.push(NeuronId::from_pair_with(
            codec,
            dg_neurons[i],
            dg_neurons[i + 1],
        ));
    }
    if ec_neurons.len() >= 2 {
        ca3_neurons.push(NeuronId::from_pair_with(
            codec,
            ec_neurons[0],
            ec_neurons[1],
        ));
    }

    ca3_neurons.sort_unstable();
    ca3_neurons.dedup();

    SeparationResult {
        ec_neurons,
        dg_neurons,
        ca3_neurons,
        separation_index,
        max_overlap_before,
        max_overlap_after,
        separators_added,
        token_count: rich.len(),
    }
}

/// Cue neurons using same DG expansion as encoding (for ACTIVATE).
pub fn cue_to_dg_neurons(cue: &str, life_id: Uuid, codec: u8) -> Vec<NeuronId> {
    let rich = tokenize_rich(cue, "", None);
    expand_granules(&rich, life_id, codec)
}

pub(crate) fn expand_granules(tokens: &[RichToken], life_id: Uuid, codec: u8) -> Vec<NeuronId> {
    // Granule seed: ["dg", life, token, granule]. The first two parts are hashed once.
    let life = life_id.to_string();
    let prefix = crate::id::SeedPrefix::new(codec, &["dg", &life]);
    let granules: Vec<String> = (0..GRANULES_PER_TOKEN).map(|g| g.to_string()).collect();
    let mut out = Vec::with_capacity(tokens.len() * granules.len());
    for t in tokens {
        let token = prefix.then(&t.surface);
        for g in &granules {
            out.push(token.id(g));
        }
    }
    out.sort_unstable();
    out.dedup();
    out
}

/// EC neuron of every token: the seed ["ec", token].
pub(crate) fn ec_neurons(tokens: &[RichToken], codec: u8) -> Vec<NeuronId> {
    let prefix = crate::id::SeedPrefix::new(codec, &["ec"]);
    tokens.iter().map(|t| prefix.id(&t.surface)).collect()
}

/// Max set-Jaccard of `dg` against every engram in the window (same values, same fold order
/// as the former per-pair `HashSet` version; `dg` is sorted once, not once per peer).
fn max_jaccard_single(dg: &[NeuronId], existing: &[&Engram]) -> f32 {
    let probe = crate::derive::as_sorted_set(dg);
    existing
        .iter()
        .map(|e| {
            crate::derive::sorted_set_jaccard(&probe, &crate::derive::as_sorted_set(engram_dg(e)))
        })
        .fold(0.0_f32, f32::max)
}

fn engram_dg(e: &Engram) -> &[NeuronId] {
    if !e.dg_neurons.is_empty() {
        &e.dg_neurons
    } else {
        &e.neurons
    }
}

/// The former `HashSet` Jaccard, kept as the reference the tests compare against.
#[cfg(test)]
fn jaccard(a: &[NeuronId], b: &[NeuronId]) -> f32 {
    if a.is_empty() || b.is_empty() {
        return 0.0;
    }
    let sa: HashSet<_> = a.iter().copied().collect();
    let sb: HashSet<_> = b.iter().copied().collect();
    let inter = sa.intersection(&sb).count() as f32;
    let union = sa.union(&sb).count() as f32;
    if union == 0.0 {
        0.0
    } else {
        inter / union
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::types::Episode;

    #[test]
    fn similar_episodes_get_separated() {
        let life = Uuid::new_v4();
        let e1 = Episode {
            content: "task failed timeout".into(),
            context: "production".into(),
            outcome: None,
            salience_hint: 0.5,
            semantic_vector: None,
            agent_id: None,
            tenant_id: None,
            rag: None,
            provenance: None,
        };
        let id1 = Uuid::new_v4();
        let r1 = separate_episode(&e1, life, id1, 1, &[], crate::id::CURRENT_CODEC);
        let mut engram1 = Engram::from_separation(life, e1.clone(), 0.5, 1, 1, &r1);
        engram1.id = id1;

        let e2 = Episode {
            content: "task failed latency".into(),
            context: "production".into(),
            outcome: None,
            salience_hint: 0.5,
            semantic_vector: None,
            agent_id: None,
            tenant_id: None,
            rag: None,
            provenance: None,
        };
        let r2 = separate_episode(
            &e2,
            life,
            Uuid::new_v4(),
            2,
            &[&engram1],
            crate::id::CURRENT_CODEC,
        );

        assert!(r2.max_overlap_before > 0.15);
        assert!(r2.separators_added > 0 || r2.max_overlap_after < r2.max_overlap_before);
    }

    /// Deterministic xorshift so the equivalence tests need no `rand` dependency.
    struct XorShift(u64);
    impl XorShift {
        fn next(&mut self) -> u64 {
            let mut x = self.0;
            x ^= x << 13;
            x ^= x >> 7;
            x ^= x << 17;
            self.0 = x;
            x
        }
        fn below(&mut self, n: u64) -> u64 {
            self.next() % n
        }
    }

    /// The pre-optimisation `separate_episode`, verbatim except for name: `HashSet`
    /// Jaccard per pair, and separate passes for "before", every loop test and "after".
    fn separate_episode_reference(
        episode: &Episode,
        life_id: Uuid,
        engram_id: Uuid,
        tick: u64,
        existing: &[&Engram],
        codec: u8,
    ) -> SeparationResult {
        let max_ref = |dg: &[NeuronId]| -> f32 {
            existing
                .iter()
                .map(|e| jaccard(dg, engram_dg(e)))
                .fold(0.0_f32, f32::max)
        };
        let rich = tokenize_rich(
            &episode.content,
            &episode.context,
            episode.outcome.as_deref(),
        );
        let ec_neurons: Vec<NeuronId> = rich
            .iter()
            .map(|t| NeuronId::from_seeds_with(codec, &["ec", &t.surface]))
            .collect();
        let mut dg_neurons = expand_granules(&rich, life_id, codec);
        let max_overlap_before = max_ref(&dg_neurons);
        let mut separators_added = 0u32;
        let mut attempt = 0u32;
        while max_ref(&dg_neurons) > OVERLAP_THRESHOLD && attempt < MAX_SEPARATOR_ATTEMPTS {
            let sep = NeuronId::from_seeds_with(
                codec,
                &[
                    "sep",
                    &engram_id.to_string(),
                    &attempt.to_string(),
                    &tick.to_string(),
                ],
            );
            dg_neurons.push(sep);
            separators_added += 1;
            attempt += 1;
        }
        let max_overlap_after = max_ref(&dg_neurons);
        let separation_index = (1.0 - max_overlap_after).clamp(0.0, 1.0);
        let mut ca3_neurons = dg_neurons.clone();
        for i in 0..dg_neurons.len().saturating_sub(1) {
            ca3_neurons.push(NeuronId::from_pair_with(
                codec,
                dg_neurons[i],
                dg_neurons[i + 1],
            ));
        }
        if ec_neurons.len() >= 2 {
            ca3_neurons.push(NeuronId::from_pair_with(
                codec,
                ec_neurons[0],
                ec_neurons[1],
            ));
        }
        ca3_neurons.sort_unstable();
        ca3_neurons.dedup();
        SeparationResult {
            ec_neurons,
            dg_neurons,
            ca3_neurons,
            separation_index,
            max_overlap_before,
            max_overlap_after,
            separators_added,
            token_count: rich.len(),
        }
    }

    #[test]
    fn sorted_merge_jaccard_is_bit_identical_to_hashset_jaccard() {
        let mut rng = XorShift(0x9e37_79b9_7f4a_7c15);
        for case in 0..20_000 {
            // Small value ranges force overlaps and duplicates; unsorted on purpose.
            let range = 1 + rng.below(if case % 2 == 0 { 16 } else { 400 });
            let la = rng.below(48) as usize;
            let lb = rng.below(48) as usize;
            let a: Vec<NeuronId> = (0..la).map(|_| NeuronId(rng.below(range))).collect();
            let b: Vec<NeuronId> = (0..lb).map(|_| NeuronId(rng.below(range))).collect();
            let want = jaccard(&a, &b);
            let got = crate::derive::neuron_jaccard(&a, &b);
            assert_eq!(got.to_bits(), want.to_bits(), "case {case}: {a:?} vs {b:?}");
            let merged = crate::derive::sorted_set_jaccard(
                &crate::derive::as_sorted_set(&a),
                &crate::derive::as_sorted_set(&b),
            );
            assert_eq!(merged.to_bits(), want.to_bits(), "case {case}");
        }
    }

    #[test]
    fn separate_episode_matches_reference_on_random_windows() {
        // A tiny vocabulary makes near-duplicates common, so the separator loop runs
        // (including to MAX_SEPARATOR_ATTEMPTS) and peers carry unsorted separator tails.
        let vocab = [
            "alice",
            "bob",
            "park",
            "dog",
            "went",
            "the",
            "to",
            "with",
            "yesterday",
            "pizza",
            "cat",
            "run",
            "home",
            "late",
            "meeting",
            "Paris",
            "trip",
            "book",
        ];
        let mut rng = XorShift(0x2545_f491_4f6c_dd1d);
        let life = Uuid::from_u128(0x1234_5678_9abc_def0_1122_3344_5566_7788);
        let codec = crate::id::CURRENT_CODEC;
        let mut store: Vec<Engram> = Vec::new();
        let mut separated = 0u32;
        for tick in 0..400u64 {
            let words = 1 + rng.below(8) as usize;
            let content: Vec<&str> = (0..words)
                .map(|_| vocab[rng.below(vocab.len() as u64) as usize])
                .collect();
            let episode = Episode::new(content.join(" "), "api", 0.5);
            let id = Uuid::from_u128(u128::from(rng.next()) << 64 | u128::from(rng.next()));
            let start = store.len().saturating_sub(64);
            let window: Vec<&Engram> = store[start..].iter().collect();
            let got = separate_episode(&episode, life, id, tick, &window, codec);
            let want = separate_episode_reference(&episode, life, id, tick, &window, codec);
            assert_eq!(got, want, "tick {tick}: {:?}", episode.content);
            assert_eq!(
                got.max_overlap_before.to_bits(),
                want.max_overlap_before.to_bits()
            );
            assert_eq!(
                got.max_overlap_after.to_bits(),
                want.max_overlap_after.to_bits()
            );
            separated += got.separators_added;
            let mut engram = Engram::from_separation(life, episode, 0.5, tick, 1, &got);
            engram.id = id;
            store.push(engram);
        }
        assert!(
            separated > 0,
            "precondition: the separator loop must have run"
        );
    }
}
