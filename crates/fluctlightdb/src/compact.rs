//! Offline compaction — merge redundant engrams, dedupe synapses, prune weak edges.

use std::collections::HashSet;

use serde::Serialize;
use uuid::Uuid;

use crate::brain::FluctlightBrain;
use crate::engram::Engram;
use crate::graph::BrainGraph;
use crate::hippocampus::Hippocampus;
use crate::id::NeuronId;
use crate::plasticity::Synapse;
use crate::semantic::cosine_similarity;

#[derive(Debug, Clone, Serialize, Default, PartialEq)]
pub struct CompactReport {
    pub merged_engrams: u32,
    pub removed_engrams: u32,
    pub deduped_synapses: u32,
    pub pruned_synapses: u32,
    pub semantic_centroids: usize,
}

pub(crate) fn compact_brain(brain: &mut FluctlightBrain) -> CompactReport {
    let life_id = brain.life.life_id;
    let threshold = brain.development.stage.prune_threshold();

    let codec = brain.life.neuron_codec;
    let merge_result = merge_similar_engrams(
        &mut brain.hippocampus,
        &mut brain.graph,
        &mut brain.semantic,
        life_id,
        codec,
    );
    let deduped = dedupe_synapses(&mut brain.graph);
    let pruned = brain.graph.prune_below(threshold);

    // Drop orphaned semantic vectors.
    let live: HashSet<Uuid> = brain.hippocampus.engrams.iter().map(|e| e.id).collect();
    brain
        .semantic
        .engram_vectors
        .retain(|id, _| live.contains(id));
    brain
        .semantic
        .ec_semantic_neurons
        .retain(|id, _| live.contains(id));
    for c in &mut brain.semantic.centroids {
        c.engram_ids.retain(|id| live.contains(id));
    }
    brain
        .semantic
        .centroids
        .retain(|c| !c.engram_ids.is_empty());

    CompactReport {
        merged_engrams: merge_result.merged,
        removed_engrams: merge_result.removed,
        deduped_synapses: deduped,
        pruned_synapses: pruned,
        semantic_centroids: brain.semantic.centroids.len(),
    }
}

struct MergeResult {
    merged: u32,
    removed: u32,
}

/// Greedy pairwise merge: for each engram `i` in store order, absorb every later engram
/// `j` (in store order) for which [`should_merge`] holds against the keeper as it stands.
///
/// This used to test every pair, O(n²) `should_merge` calls each re-deriving two clean
/// content codes. It runs on the write hot path (`compact_internal` once synapse pressure
/// reaches 0.7; a brain that never sleeps stays at stage Infant, so that is ~140k
/// synapses, ~9.6k LongMemEval-S engrams), where the write that triggered it did not
/// return within 21.5 min. Now `should_merge` is only called for pairs that *can* return true;
/// every skipped pair provably returns false, so the merges, their order and every side
/// effect are the same as the all-pairs loop (`merge_similar_engrams_reference` in the
/// tests). `should_merge` is true only if
///   (a) content and context are equal — found through an exact (content, context) map, or
///   (b) Jaccard of the clean codes > 0.85, or > 0.35 when both have semantic vectors.
/// For (b) a standard prefix filter is exact: order every neuron by a fixed global key
/// (document frequency, then id); if |A ∩ B| ≥ α then the first |A|-α+1 neurons of A and
/// the first |B|-α+1 neurons of B share a neuron. Each engram's α is taken below its
/// threshold (0.83·|A| or 0.33·|A|, at least 1), which also absorbs f32 rounding of the
/// Jaccard, so a prefix is never shorter than the lemma requires.
fn merge_similar_engrams(
    hippocampus: &mut Hippocampus,
    graph: &mut BrainGraph,
    semantic: &mut crate::semantic::SemanticField,
    life_id: Uuid,
    codec: u8,
) -> MergeResult {
    use std::collections::HashMap;

    let engrams = &mut hippocampus.engrams;
    let n = engrams.len();
    let eligible: Vec<bool> = engrams
        .iter()
        .map(|e| e.life_id == life_id && !e.is_core)
        .collect();
    let codes: Vec<Vec<NeuronId>> = engrams
        .iter()
        .map(|e| crate::derive::as_sorted_set(&crate::derive::content_dg(e, codec)).into_owned())
        .collect();
    let mut df: HashMap<NeuronId, u32> = HashMap::new();
    for (k, code) in codes.iter().enumerate() {
        if eligible[k] {
            for &nid in code {
                *df.entry(nid).or_insert(0) += 1;
            }
        }
    }
    // Any fixed total order works for the lemma; rare-first keeps posting lists short.
    let key = |nid: &NeuronId| (df.get(nid).copied().unwrap_or(0), nid.0);
    let prefix = |code: &[NeuronId], has_vector: bool| -> Vec<NeuronId> {
        if code.is_empty() {
            return Vec::new();
        }
        let t = if has_vector { 0.33 } else { 0.83 };
        let alpha = ((t * code.len() as f64).floor() as usize).max(1);
        let mut ordered = code.to_vec();
        ordered.sort_unstable_by_key(key);
        ordered.truncate(code.len() - alpha + 1);
        ordered
    };
    let mut postings: HashMap<NeuronId, Vec<usize>> = HashMap::new();
    let mut by_text: HashMap<(&str, &str), Vec<usize>> = HashMap::new();
    for k in 0..n {
        if !eligible[k] {
            continue;
        }
        let has_vector = semantic.engram_vectors.contains_key(&engrams[k].id);
        for nid in prefix(&codes[k], has_vector) {
            postings.entry(nid).or_default().push(k);
        }
    }
    // Owned copies of the texts: `engrams` is mutated (keepers absorb) while the map lives.
    let texts: Vec<(String, String)> = engrams
        .iter()
        .map(|e| (e.episode.content.clone(), e.episode.context.clone()))
        .collect();
    for k in 0..n {
        if eligible[k] {
            by_text
                .entry((texts[k].0.as_str(), texts[k].1.as_str()))
                .or_default()
                .push(k);
        }
    }

    let mut removed = vec![false; n];
    let mut merged = 0u32;
    let mut removed_count = 0u32;
    for i in 0..n {
        if !eligible[i] || removed[i] {
            continue;
        }
        // Candidates after `after`, for the keeper as it stands now.
        // The keeper's vector cannot change during its own turn (only absorbed ids lose theirs).
        let keeper_has_vector = semantic.engram_vectors.contains_key(&engrams[i].id);
        let candidates = |keeper: &Engram, after: usize, removed: &[bool]| -> Vec<usize> {
            let code = crate::derive::as_sorted_set(&crate::derive::content_dg(keeper, codec))
                .into_owned();
            let has_vector = keeper_has_vector;
            let mut out: Vec<usize> = Vec::new();
            for nid in prefix(&code, has_vector) {
                if let Some(list) = postings.get(&nid) {
                    out.extend(list.iter().copied().filter(|&j| j > after));
                }
            }
            if let Some(list) = by_text.get(&(texts[i].0.as_str(), texts[i].1.as_str())) {
                out.extend(list.iter().copied().filter(|&j| j > after));
            }
            out.retain(|&j| !removed[j]);
            out.sort_unstable();
            out.dedup();
            out
        };
        let mut queue = candidates(&engrams[i], i, &removed);
        let mut q = 0usize;
        while q < queue.len() {
            let j = queue[q];
            q += 1;
            if should_merge(&engrams[i], &engrams[j], semantic, codec) {
                let absorbed = engrams[j].clone();
                let absorbed_id = absorbed.id;
                absorb_engram(graph, &mut engrams[i], absorbed);
                removed[j] = true;
                semantic.engram_vectors.remove(&absorbed_id);
                semantic.ec_semantic_neurons.remove(&absorbed_id);
                merged += 1;
                removed_count += 1;
                // The keeper's code grew: re-derive its candidates beyond `j`.
                queue = candidates(&engrams[i], j, &removed);
                q = 0;
            }
        }
    }
    if removed_count > 0 {
        let mut k = 0usize;
        engrams.retain(|_| {
            let keep = !removed[k];
            k += 1;
            keep
        });
    }
    MergeResult {
        merged,
        removed: removed_count,
    }
}

fn should_merge(
    a: &Engram,
    b: &Engram,
    semantic: &crate::semantic::SemanticField,
    codec: u8,
) -> bool {
    if a.episode.content == b.episode.content && a.episode.context == b.episode.context {
        return true;
    }
    // Compare the *clean* content codes. `dg_neurons` carries up to MAX_SEPARATOR_ATTEMPTS
    // artificial neurons that the dentate gyrus appended precisely because this engram
    // resembled an existing one — and they are unique per engram by construction, so they
    // can never match. Scoring the raw sets therefore caps similarity below the 0.85
    // threshold exactly for the near-duplicates compaction exists to merge: a corpus of 250
    // near-identical engrams yielded a single merge.
    let dg_overlap = crate::derive::neuron_jaccard(
        &crate::derive::content_dg(a, codec),
        &crate::derive::content_dg(b, codec),
    );
    if dg_overlap > 0.85 {
        return true;
    }
    if let (Some(va), Some(vb)) = (
        semantic.engram_vectors.get(&a.id),
        semantic.engram_vectors.get(&b.id),
    ) {
        if cosine_similarity(va, vb) > 0.94 && dg_overlap > 0.35 {
            return true;
        }
    }
    false
}

fn absorb_engram(graph: &mut BrainGraph, keeper: &mut Engram, absorbed: Engram) {
    keeper.salience = keeper.salience.max(absorbed.salience);
    keeper.replay_count += absorbed.replay_count;
    merge_neurons(&mut keeper.dg_neurons, &absorbed.dg_neurons);
    merge_neurons(&mut keeper.neurons, &absorbed.neurons);
    merge_neurons(&mut keeper.ec_neurons, &absorbed.ec_neurons);

    // Bridge absorbed ensemble into keeper via associative synapses (Hebbian-ready).
    for &from in &absorbed.neurons {
        for &to in &keeper.neurons {
            if from != to {
                graph.add_synapse(Synapse::new(
                    from,
                    to,
                    crate::types::Region::HippocampusCa3,
                    0.25,
                ));
            }
        }
    }
}

fn merge_neurons(dst: &mut Vec<NeuronId>, src: &[NeuronId]) {
    for &n in src {
        if !dst.contains(&n) {
            dst.push(n);
        }
    }
}

fn dedupe_synapses(graph: &mut BrainGraph) -> u32 {
    let mut seen: HashSet<(u64, u64)> = HashSet::new();
    let mut deduped = 0u32;
    graph.synapses.retain(|s| {
        let key = (s.from.0, s.to.0);
        if seen.contains(&key) {
            deduped += 1;
            false
        } else {
            seen.insert(key);
            true
        }
    });
    // retain() shifts every position after the first removal, so both the (from,to) map and the
    // adjacency lists point at the wrong synapses until they are rebuilt. This was already stale
    // for synapse_index before adjacency existed.
    graph.rebuild_index();
    deduped
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::types::Episode;

    /// The former all-pairs merge loop, verbatim except for its name.
    fn merge_similar_engrams_reference(
        hippocampus: &mut Hippocampus,
        graph: &mut BrainGraph,
        semantic: &mut crate::semantic::SemanticField,
        life_id: Uuid,
        codec: u8,
    ) -> MergeResult {
        let mut merged = 0u32;
        let mut removed = 0u32;
        let mut i = 0usize;
        while i < hippocampus.engrams.len() {
            if hippocampus.engrams[i].life_id != life_id || hippocampus.engrams[i].is_core {
                i += 1;
                continue;
            }
            let mut j = i + 1;
            while j < hippocampus.engrams.len() {
                if hippocampus.engrams[j].life_id != life_id || hippocampus.engrams[j].is_core {
                    j += 1;
                    continue;
                }
                if should_merge(
                    &hippocampus.engrams[i],
                    &hippocampus.engrams[j],
                    semantic,
                    codec,
                ) {
                    let absorbed = hippocampus.engrams[j].clone();
                    let absorbed_id = absorbed.id;
                    absorb_engram(graph, &mut hippocampus.engrams[i], absorbed);
                    hippocampus.engrams.remove(j);
                    semantic.engram_vectors.remove(&absorbed_id);
                    semantic.ec_semantic_neurons.remove(&absorbed_id);
                    merged += 1;
                    removed += 1;
                } else {
                    j += 1;
                }
            }
            i += 1;
        }
        MergeResult { merged, removed }
    }

    /// A random hippocampus with exact duplicates, near-duplicates (same words, other
    /// order or one word changed), core engrams, a foreign life, and semantic vectors on
    /// some engrams (near-parallel for some pairs, so the cosine branch is exercised).
    fn random_store(seed: u64, n: usize) -> (Hippocampus, crate::semantic::SemanticField, Uuid) {
        let mut state = seed;
        let mut next = move |m: u64| {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            state % m
        };
        let vocab = [
            "alice", "bob", "park", "dog", "went", "to", "with", "pizza", "cat", "home", "meeting",
            "paris", "trip", "book", "lake", "sunrise", "painted", "support",
        ];
        let life = Uuid::from_u128(0xfeed_0000_0000_0000_0000_0000_0000_0001);
        let other_life = Uuid::from_u128(0xfeed_0000_0000_0000_0000_0000_0000_0002);
        let codec = crate::id::CURRENT_CODEC;
        let mut hippocampus = Hippocampus::default();
        let mut semantic = crate::semantic::SemanticField::default();
        let mut texts: Vec<Vec<&str>> = Vec::new();
        for k in 0..n {
            let mut words: Vec<&str> = if !texts.is_empty() && next(3) == 0 {
                // near-duplicate of an earlier text
                let mut w = texts[next(texts.len() as u64) as usize].clone();
                match next(3) {
                    0 => w.reverse(),
                    1 => {
                        let at = next(w.len() as u64) as usize;
                        w[at] = vocab[next(vocab.len() as u64) as usize];
                    }
                    _ => {}
                }
                w
            } else {
                (0..2 + next(9))
                    .map(|_| vocab[next(vocab.len() as u64) as usize])
                    .collect()
            };
            if words.is_empty() {
                words.push("alice");
            }
            texts.push(words.clone());
            let context = if next(5) == 0 { "other" } else { "api" };
            let episode = Episode::new(words.join(" "), context, 0.5);
            let engram_life = if next(20) == 0 { other_life } else { life };
            let id = Uuid::from_u128(u128::from(next(u64::MAX)) << 64 | k as u128);
            let tick = k as u64;
            let window: Vec<&Engram> = hippocampus
                .engrams
                .iter()
                .rev()
                .take(32)
                .collect::<Vec<_>>()
                .into_iter()
                .rev()
                .collect();
            let sep =
                crate::dentate::separate_episode(&episode, engram_life, id, tick, &window, codec);
            let mut engram = Engram::from_separation(engram_life, episode, 0.5, tick, 1, &sep);
            engram.id = id;
            engram.is_core = next(25) == 0;
            if next(4) == 0 {
                let base = (next(4) as usize) % 4;
                let mut v = vec![0.0f32; 8];
                v[base] = 1.0;
                v[(base + 1) % 8] = (next(100) as f32) / 400.0;
                semantic.engram_vectors.insert(id, v);
            }
            hippocampus.engrams.push(engram);
        }
        (hippocampus, semantic, life)
    }

    #[test]
    fn indexed_merge_matches_all_pairs_reference() {
        let codec = crate::id::CURRENT_CODEC;
        let mut total_merged = 0u32;
        for seed in 1..=12u64 {
            let (h, sem, life) = random_store(seed.wrapping_mul(0x9e37_79b9_7f4a_7c15), 300);
            let (mut h1, mut g1, mut s1) = (h.clone(), BrainGraph::default(), sem.clone());
            let (mut h2, mut g2, mut s2) = (h, BrainGraph::default(), sem);
            let got = merge_similar_engrams(&mut h1, &mut g1, &mut s1, life, codec);
            let want = merge_similar_engrams_reference(&mut h2, &mut g2, &mut s2, life, codec);
            assert_eq!(
                (got.merged, got.removed),
                (want.merged, want.removed),
                "seed {seed}"
            );
            assert_eq!(h1.engrams, h2.engrams, "seed {seed}: engrams differ");
            assert_eq!(g1.synapses, g2.synapses, "seed {seed}: synapses differ");
            assert_eq!(s1, s2, "seed {seed}: semantic field differs");
            total_merged += got.merged;
        }
        assert!(total_merged > 0, "precondition: merges must have happened");
    }

    #[test]
    fn dedupes_identical_synapses() {
        let mut graph = BrainGraph::default();
        let a = crate::id::NeuronId::from_token("a");
        let b = crate::id::NeuronId::from_token("b");
        graph.add_synapse(Synapse::new(
            a,
            b,
            crate::types::Region::HippocampusCa3,
            0.5,
        ));
        graph.add_synapse(Synapse::new(
            a,
            b,
            crate::types::Region::HippocampusCa3,
            0.6,
        ));
        let n = dedupe_synapses(&mut graph);
        assert_eq!(n, 0);
        assert_eq!(graph.synapse_count(), 1);
        assert!((graph.synapses[0].weight - 0.6).abs() < 1e-5);
    }

    #[test]
    fn compact_merges_duplicate_content() {
        let mut brain = FluctlightBrain::new();
        let ep = Episode {
            content: "same memory".into(),
            context: "ctx".into(),
            outcome: None,
            salience_hint: 0.5,
            semantic_vector: None,
            agent_id: None,
            tenant_id: None,
            rag: None,
            provenance: None,
        };
        brain.experience(ep.clone()).unwrap();
        let second = brain.experience(ep).unwrap();
        if second.gate_rejected {
            assert_eq!(brain.hippocampus.engrams.len(), 1);
            return;
        }
        let before = brain.hippocampus.engrams.len();
        let report = compact_brain(&mut brain);
        assert!(report.merged_engrams >= 1 || brain.hippocampus.engrams.len() < before);
    }
}
