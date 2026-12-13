use std::collections::{HashMap, HashSet};

use uuid::Uuid;

use crate::dentate::cue_to_dg_neurons;
use crate::engram::Engram;
use crate::graph::BrainGraph;
use crate::hippocampus::Hippocampus;
use crate::id::NeuronId;
use crate::semantic::SemanticField;
use crate::types::{ActivationResult, RecallResult};

fn env_truthy(key: &str) -> bool {
    std::env::var(key)
        .map(|v| matches!(v.to_lowercase().as_str(), "1" | "true" | "yes" | "on"))
        .unwrap_or(false)
}

/// Index / vector-only recall: skip graph spreading (Chroma-class latency).
///
/// Still read from the environment on demand: the Python SDK's `connect_*()` helpers set
/// these flags at runtime and expect the very next `experience()` to observe them, so
/// memoizing them process-wide would silently break documented mode switching.
pub fn vector_fast_mode() -> bool {
    env_truthy("FLUCTLIGHT_VECTOR_FAST")
}

/// Bulk IR ingest: skip dentate/graph wiring; index + semantic vector only.
pub fn fast_ingest_mode() -> bool {
    env_truthy("FLUCTLIGHT_FAST_INGEST")
}

/// Agent hot path: shallow spread + capped hybrid candidates (SYNAPSE-style selective subgraph).
pub fn agent_fast_mode() -> bool {
    env_truthy("FLUCTLIGHT_AGENT_FAST")
}

pub fn activation_max_hops() -> u32 {
    if vector_fast_mode() {
        0
    } else if agent_fast_mode() {
        1
    } else {
        4
    }
}

/// Spreading activation recall — graph propagation, optionally seeded by entorhinal semantic vectors.
// Argument count grew when the neuron codec became per-brain state. The codec must be
// threaded explicitly rather than read from a global: `serve.rs` pools many brains and
// serves them from a thread per connection, so a process-wide codec would let a
// legacy-pinned tenant and a migrated one derive each other's neuron ids mid-request.
#[allow(clippy::too_many_arguments)]
pub fn activate_from(
    cue: &str,
    graph: &BrainGraph,
    hippocampus: &Hippocampus,
    life_id: Uuid,
    max_hops: u32,
    myelination: f32,
    top_k: usize,
    codec: u8,
) -> ActivationResult {
    activate_from_hybrid(
        cue,
        None,
        graph,
        hippocampus,
        &SemanticField::default(),
        life_id,
        max_hops,
        myelination,
        top_k,
        None,
        codec,
        &[],
    )
}

/// Spreading activation over the synapse graph. Additive per hop; a node's incoming deltas
/// are summed before being applied so that inhibitory (negative-weight) edges subtract
/// deterministically regardless of `HashMap` iteration order. Graphs with no negative weight
/// run the original loop verbatim, so they stay bit-identical to the pre-connectome engine.
pub fn spread(
    activation: &mut HashMap<NeuronId, f32>,
    graph: &BrainGraph,
    max_hops: u32,
    spread_factor: f32,
) {
    if !graph.has_inhibitory {
        // No negative weights anywhere: run the exact pre-connectome loop so ordinary brains
        // are bit-identical to before (float re-association in the summed path below drifts
        // up to ~6e-6 on 60-node graphs; measured in the final review).
        for _hop in 0..max_hops {
            let current: Vec<(NeuronId, f32)> = activation.iter().map(|(k, v)| (*k, *v)).collect();
            for (node, act) in current {
                for (synapse, to) in graph.neighbors(node) {
                    let delta = act * synapse.weight * spread_factor;
                    if delta > 0.001 {
                        *activation.entry(to).or_insert(0.0) += delta;
                    }
                }
            }
            activation.retain(|_, v| *v > 0.01);
        }
        return;
    }
    for _hop in 0..max_hops {
        let current: Vec<(NeuronId, f32)> = activation.iter().map(|(k, v)| (*k, *v)).collect();
        let mut incoming: HashMap<NeuronId, f32> = HashMap::new();
        for (node, act) in current {
            for (synapse, to) in graph.neighbors(node) {
                let delta = act * synapse.weight * spread_factor;
                if delta.abs() > 0.001 {
                    *incoming.entry(to).or_insert(0.0) += delta;
                }
            }
        }
        for (to, sum) in incoming {
            let e = activation.entry(to).or_insert(0.0);
            *e = (*e + sum).max(0.0);
        }
        activation.retain(|_, v| *v > 0.01);
    }
}

// Argument count grew when the neuron codec became per-brain state. The codec must be
// threaded explicitly rather than read from a global: `serve.rs` pools many brains and
// serves them from a thread per connection, so a process-wide codec would let a
// legacy-pinned tenant and a migrated one derive each other's neuron ids mid-request.
#[allow(clippy::too_many_arguments)]
pub fn activate_from_hybrid(
    cue: &str,
    cue_vector: Option<&[f32]>,
    graph: &BrainGraph,
    hippocampus: &Hippocampus,
    semantic: &SemanticField,
    life_id: Uuid,
    max_hops: u32,
    myelination: f32,
    top_k: usize,
    candidate_ids: Option<&HashSet<Uuid>>,
    codec: u8,
    extra_seeds: &[NeuronId],
) -> ActivationResult {
    let mut lap = crate::stage_timer::start();
    let cue_neurons = cue_to_dg_neurons(cue, life_id, codec);
    lap.lap("hyb.tokenize_dg");

    let engram_refs: Vec<&Engram> = if let Some(ids) = candidate_ids {
        hippocampus
            .engrams_for_life(life_id)
            .filter(|e| ids.contains(&e.id))
            .collect()
    } else {
        hippocampus.engrams_for_life(life_id).collect()
    };
    lap.lap("hyb.engram_filter_scan");

    let semantic_sims = if let Some(vec) = cue_vector {
        if let Some(ids) = candidate_ids {
            let id_list: Vec<Uuid> = ids.iter().copied().collect();
            crate::index::RecallIndex::semantic_sims_for_candidates(semantic, Some(vec), &id_list)
        } else {
            semantic.engram_similarities(vec, engram_refs.iter().map(|e| &e.id))
        }
    } else {
        HashMap::new()
    };

    let mut activation: HashMap<NeuronId, f32> = HashMap::new();
    for n in &cue_neurons {
        activation.insert(*n, 1.0);
    }

    // The cue vector reaches the graph through the EC projections of the engrams it is
    // similar to. It used to also be projected itself, seeded with a fresh `Uuid::new_v4()`
    // per recall: stored projections are seeded with their engram id, so those 16 cue
    // neurons could never coincide with a stored neuron and only cost a projection
    // (12,288 hashes under FLCT1) per recall. Ablation on the M1 harness (same store, same
    // cue, with/without) gave identical ranked results and scores; see CHANGELOG.
    if cue_vector.is_some() {
        for (engram_id, sim) in &semantic_sims {
            if *sim < 0.35 {
                continue;
            }
            if let Some(ec) = semantic.ec_semantic_neurons.get(engram_id) {
                for n in ec {
                    *activation.entry(*n).or_insert(0.0) =
                        activation.get(n).copied().unwrap_or(0.0).max(*sim * 0.9);
                }
            }
        }
    }

    for n in extra_seeds {
        let e = activation.entry(*n).or_insert(0.0);
        *e = e.max(1.0);
    }
    let connectome_seeds = if extra_seeds.is_empty() {
        None
    } else {
        Some(extra_seeds.len())
    };

    lap.lap("hyb.semantic_and_seed");
    let spread_factor = 0.6 * myelination.max(0.1);
    spread(&mut activation, graph, max_hops, spread_factor);
    lap.lap("hyb.graph_spread");

    let recalls = score_candidates(
        &engram_refs,
        &cue_neurons,
        &activation,
        &semantic_sims,
        top_k,
        vector_fast_mode(),
        cue_vector.is_some(),
    );
    lap.lap("hyb.score_sort_truncate");
    crate::stage_timer::record("hyb.n_engram_refs", engram_refs.len() as u64);
    crate::stage_timer::record("hyb.n_active_neurons", activation.len() as u64);
    if crate::stage_timer::is_enabled() {
        let scanned: usize = engram_refs
            .iter()
            .map(|e| e.neurons.len() * 2 + e.dg_neurons.len())
            .sum();
        crate::stage_timer::record("hyb.n_neuron_lookups", scanned as u64);
    }

    ActivationResult {
        recalls,
        active_neurons: activation.len(),
        hops: max_hops,
        myelinated: myelination > 0.5,
        connectome_seeds,
        attention: None,
    }
}

/// Cap candidate set size when the index returns too many IDs.
///
/// `ids` arrives in rank order from [`crate::index::RecallIndex::hybrid_candidates`], so
/// truncation drops the weakest candidates. The `HashSet` is built *after* truncation and
/// is only used for membership testing in `activate_from_hybrid` — building it first would
/// re-randomize the order and put us back where we started.
/// Weights of the cosine-dominant blend: (semantic, lexical overlap, graph spread).
/// Used by the IR `vector_fast` mode and by any recall that carries a cue vector.
pub(crate) const COSINE_DOMINANT_WEIGHTS: (f32, f32, f32) = (0.82, 0.12, 0.06);

/// Score candidate engrams against the spread activation, keep those above 0.05, and
/// return the `top_k` best (stable sort, so ties keep candidate order).
///
/// Three blends:
/// - no cue vector (default path): `overlap*0.45 + graph*0.35 + semantic*0.20`, unchanged.
/// - `vector_fast` (IR index mode): [`COSINE_DOMINANT_WEIGHTS`] on the raw graph sum, unchanged.
/// - `vector_cue` (the caller passed a `semantic_vector` and at least one candidate has a
///   stored vector above the similarity floor): [`COSINE_DOMINANT_WEIGHTS`], with the graph
///   sum divided by the largest graph sum among the candidates so it lies in [0, 1] like
///   the other two terms. `graph_boost` is a sum of spread activation over every neuron of
///   the engram (2 to 16 for the top LoCoMo hit), so in the default blend it outweighed the
///   at-most-0.20 cosine term by an order of magnitude and a zero-lexical-overlap
///   paraphrase could never rank its gold turn into the top 5, however close its vector.
///
/// Scores every candidate first and clones episodes only for the `top_k` survivors; the
/// overlap uses a cue prepared once ([`crate::engram::CueNeuronCounts`]) and lookups use
/// [`crate::id::NeuronMap`]. Same scores, same order, same truncation as building a full
/// `RecallResult` (episode clone included) for every candidate, which is what this
/// replaced; `score_candidates_reference` in the tests pins that bit for bit.
pub(crate) fn score_candidates(
    engram_refs: &[&Engram],
    cue_neurons: &[NeuronId],
    activation: &HashMap<NeuronId, f32>,
    semantic_sims: &HashMap<Uuid, f32>,
    top_k: usize,
    vector_fast: bool,
    vector_cue: bool,
) -> Vec<RecallResult> {
    if vector_cue && !vector_fast && !semantic_sims.is_empty() {
        return score_candidates_vector_cue(
            engram_refs,
            cue_neurons,
            activation,
            semantic_sims,
            top_k,
        );
    }
    let cue_counts = crate::engram::CueNeuronCounts::new(cue_neurons);
    // Read-only copy with a cheap hasher: one lookup per neuron of every candidate
    // (thousands per long turn). Summation order (engram.neurons) is unchanged.
    let activation_lookup: crate::id::NeuronMap<f32> =
        activation.iter().map(|(n, a)| (*n, *a)).collect();
    let mut scored: Vec<(usize, f32, f32)> = engram_refs
        .iter()
        .enumerate()
        .map(|(i, engram)| {
            let overlap = engram.cue_overlap_counts(&cue_counts);
            let graph_boost: f32 = engram
                .neurons
                .iter()
                .filter_map(|n| activation_lookup.get(n))
                .sum();
            let semantic_boost = semantic_sims.get(&engram.id).copied().unwrap_or(0.0);
            let completion = if vector_fast {
                // Index / IR path: cosine-dominant ranking (Chroma-class) with lexical tie-break.
                semantic_boost * 0.82 + overlap * 0.12 + graph_boost * 0.06
            } else {
                overlap * 0.45 + graph_boost * 0.35 + semantic_boost * 0.20
            };
            (i, completion, overlap)
        })
        .filter(|(_, completion, _)| *completion > 0.05)
        .collect();
    crate::stage_timer::record("hyb.n_scored", scored.len() as u64);
    scored.sort_by(|a, b| b.1.partial_cmp(&a.1).unwrap());
    scored.truncate(top_k);
    scored
        .into_iter()
        .map(|(i, completion, overlap)| recall_result(engram_refs[i], completion, overlap))
        .collect()
}

/// Cosine-dominant scoring for a recall that carries a cue vector; see [`score_candidates`].
fn score_candidates_vector_cue(
    engram_refs: &[&Engram],
    cue_neurons: &[NeuronId],
    activation: &HashMap<NeuronId, f32>,
    semantic_sims: &HashMap<Uuid, f32>,
    top_k: usize,
) -> Vec<RecallResult> {
    let cue_counts = crate::engram::CueNeuronCounts::new(cue_neurons);
    let activation_lookup: crate::id::NeuronMap<f32> =
        activation.iter().map(|(n, a)| (*n, *a)).collect();
    let parts: Vec<(f32, f32, f32)> = engram_refs
        .iter()
        .map(|engram| {
            let overlap = engram.cue_overlap_counts(&cue_counts);
            let graph_boost: f32 = engram
                .neurons
                .iter()
                .filter_map(|n| activation_lookup.get(n))
                .sum();
            let semantic = semantic_sims.get(&engram.id).copied().unwrap_or(0.0);
            (overlap, graph_boost, semantic)
        })
        .collect();
    let graph_max = parts.iter().map(|p| p.1).fold(0.0f32, f32::max);
    let (w_sem, w_overlap, w_graph) = COSINE_DOMINANT_WEIGHTS;
    let mut scored: Vec<(usize, f32, f32)> = parts
        .iter()
        .enumerate()
        .map(|(i, &(overlap, graph_boost, semantic))| {
            let graph_norm = if graph_max > 0.0 {
                graph_boost / graph_max
            } else {
                0.0
            };
            let completion = semantic * w_sem + overlap * w_overlap + graph_norm * w_graph;
            // A candidate with no vector similarity (no stored vector, or below the floor)
            // keeps the text-only cutoff of the default blend, so a mixed store does not
            // lose its lexical matches. It still ranks by 'completion', i.e. after every
            // candidate the cosine-dominant blend already kept, so the top results of a
            // vector recall are unchanged and these only fill free slots.
            let text_only = semantic == 0.0 && overlap * 0.45 + graph_norm * 0.35 > 0.05;
            (i, completion, overlap, text_only)
        })
        .filter(|(_, completion, _, text_only)| *completion > 0.05 || *text_only)
        .map(|(i, completion, overlap, _)| (i, completion, overlap))
        .collect();
    crate::stage_timer::record("hyb.n_scored", scored.len() as u64);
    // `total_cmp`: a NaN from a malformed stored vector must not panic the sort.
    scored.sort_by(|a, b| b.1.total_cmp(&a.1));
    scored.truncate(top_k);
    scored
        .into_iter()
        .map(|(i, completion, overlap)| recall_result(engram_refs[i], completion, overlap))
        .collect()
}

/// Per-engram inputs of [`score_candidates_calm`]: slices of one length, in write order.
pub(crate) struct CalmInputs<'a> {
    /// Dense-lane similarity (cosine or dot); `None` when the engram has no comparable vector.
    pub dense: &'a [Option<f32>],
    /// BM25 score; 0 when no cue term occurs in the engram.
    pub lexical: &'a [f64],
    /// Does the cue name the engram's speaker?
    pub speaker_named: &'a [bool],
    /// Index (into these slices) of the previous / next engram of the same stream.
    pub prev: &'a [Option<usize>],
    pub next: &'a [Option<usize>],
}

/// CALM scores of a recall that carries a cue vector; `None` when no engram has a dense
/// score. The rule (see [`crate::calm`] for the lanes):
///
/// ```text
/// s_i  = z(dense_i) + WL * min(1, bm_max / TAU) * bm_i / bm_max + SPK * named_i
/// s'_i = s_i + A * max(s_prev(i), s_next(i), min(s))
/// ```
///
/// `z` is the population z-score over the engrams with a dense score (deviation <= 1e-9 is
/// treated as 1); an engram without one gets the lowest of those z. The lexical lane is
/// skipped when no engram matches (`bm_max == 0`), the gate when TAU is 0. Every neighbour
/// term reads the scores before propagation; `min(s)` (over those same scores) is what an
/// engram with no neighbour adds, as in the reference implementation.
pub(crate) fn score_candidates_calm(
    inputs: &CalmInputs<'_>,
    w: &crate::calm::CalmWeights,
) -> Option<Vec<f64>> {
    let n = inputs.dense.len();
    debug_assert!(
        inputs.lexical.len() == n
            && inputs.speaker_named.len() == n
            && inputs.prev.len() == n
            && inputs.next.len() == n
    );
    let present: Vec<f64> = inputs
        .dense
        .iter()
        .flatten()
        .map(|&d| f64::from(d))
        .collect();
    if present.is_empty() {
        return None;
    }
    let count = present.len() as f64;
    let mean = present.iter().sum::<f64>() / count;
    let var = present.iter().map(|d| (d - mean) * (d - mean)).sum::<f64>() / count;
    let sd = var.sqrt();
    let div = if sd > 1e-9 { sd } else { 1.0 };
    let z_floor = present
        .iter()
        .map(|d| (d - mean) / div)
        .fold(f64::INFINITY, f64::min);
    let mut s: Vec<f64> = inputs
        .dense
        .iter()
        .map(|d| match d {
            Some(d) => (f64::from(*d) - mean) / div,
            None => z_floor,
        })
        .collect();

    let bm_max = inputs.lexical.iter().copied().fold(0.0f64, f64::max);
    if w.lexical != 0.0 && bm_max > 0.0 {
        let gate = if w.tau != 0.0 {
            (bm_max / w.tau).min(1.0)
        } else {
            1.0
        };
        for (si, &bm) in s.iter_mut().zip(inputs.lexical) {
            *si += w.lexical * gate * bm / bm_max;
        }
    }
    if w.speaker != 0.0 {
        for (si, &named) in s.iter_mut().zip(inputs.speaker_named) {
            if named {
                *si += w.speaker;
            }
        }
    }
    if w.neighbour != 0.0 {
        let pre = s.clone();
        let floor = pre.iter().copied().fold(f64::INFINITY, f64::min);
        for (i, si) in s.iter_mut().enumerate() {
            let best = [inputs.prev[i], inputs.next[i]]
                .into_iter()
                .flatten()
                .map(|j| pre[j])
                .fold(floor, f64::max);
            *si = pre[i] + w.neighbour * best;
        }
    }
    Some(s)
}

/// Indices of the `top_k` highest `scores`, best first; ties keep index (write) order,
/// like a stable descending sort.
pub(crate) fn rank_calm(scores: &[f64], top_k: usize) -> Vec<usize> {
    let by_rank = |a: &usize, b: &usize| scores[*b].total_cmp(&scores[*a]).then(a.cmp(b));
    let mut idx: Vec<usize> = (0..scores.len()).collect();
    if top_k == 0 {
        return Vec::new();
    }
    if idx.len() > top_k {
        idx.select_nth_unstable_by(top_k - 1, by_rank);
        idx.truncate(top_k);
    }
    idx.sort_by(by_rank);
    idx
}

/// [`RecallResult`] of a CALM hit: `activation` is the CALM score, `completion_strength` the
/// cue overlap (as for every other recall).
pub(crate) fn calm_recall_result(
    engram: &Engram,
    score: f32,
    cue_counts: &crate::engram::CueNeuronCounts,
) -> RecallResult {
    recall_result(engram, score, engram.cue_overlap_counts(cue_counts))
}

fn recall_result(engram: &Engram, completion: f32, overlap: f32) -> RecallResult {
    RecallResult {
        engram_id: engram.id,
        activation: completion,
        episode: engram.episode.clone(),
        completion_strength: overlap,
        separation_index: engram.separation_index,
        verified: engram
            .episode
            .provenance
            .as_ref()
            .map(|p| p.verified)
            .unwrap_or(false),
        trust_note: None,
    }
}

pub fn cap_candidates(mut ids: Vec<Uuid>, cap: usize) -> HashSet<Uuid> {
    if ids.len() > cap {
        ids.truncate(cap);
    }
    ids.into_iter().collect()
}

pub fn default_candidate_cap() -> usize {
    std::env::var("FLUCTLIGHT_CANDIDATE_CAP")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(crate::index::DEFAULT_CANDIDATE_CAP)
}

/// Pattern completion — retrieve full engram from partial cue (CA3 analog).
pub fn complete(
    cue: &str,
    hippocampus: &Hippocampus,
    life_id: uuid::Uuid,
    codec: u8,
) -> Option<Engram> {
    let cue_neurons = cue_to_dg_neurons(cue, life_id, codec);
    hippocampus
        .engrams_for_life(life_id)
        .max_by(|a, b| {
            a.cue_overlap(&cue_neurons)
                .partial_cmp(&b.cue_overlap(&cue_neurons))
                .unwrap()
        })
        .filter(|e| e.cue_overlap(&cue_neurons) > 0.2)
        .cloned()
}

/// Wire engram neurons into graph (CA3 recurrent + feedforward).
pub fn wire_engram(graph: &mut BrainGraph, engram: &Engram, region: crate::types::Region) {
    use crate::plasticity::Synapse;
    use crate::types::Region;

    for &n in &engram.neurons {
        graph.register_neuron(n, Region::HippocampusDg);
    }
    for i in 0..engram.neurons.len() {
        for j in (i + 1)..engram.neurons.len().min(i + 4) {
            graph.add_synapse(Synapse::new(
                engram.neurons[i],
                engram.neurons[j],
                region,
                0.3,
            ));
        }
    }
}

pub fn active_set_from_engram(engram: &Engram) -> HashSet<NeuronId> {
    let mut s: HashSet<NeuronId> = engram.neurons.iter().copied().collect();
    s.extend(engram.dg_neurons.iter().copied());
    s.extend(engram.ec_neurons.iter().copied());
    s
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    /// The scoring loop as it was before `score_candidates`: a `RecallResult` (episode
    /// clone included) per candidate, `Engram::cue_overlap`, std-hashed lookups.
    fn score_candidates_reference(
        engram_refs: &[&Engram],
        cue_neurons: &[NeuronId],
        activation: &HashMap<NeuronId, f32>,
        semantic_sims: &HashMap<Uuid, f32>,
        top_k: usize,
        vector_fast: bool,
    ) -> Vec<RecallResult> {
        let mut recalls: Vec<RecallResult> = engram_refs
            .iter()
            .map(|engram| {
                let overlap = engram.cue_overlap(cue_neurons);
                let graph_boost: f32 = engram
                    .neurons
                    .iter()
                    .filter_map(|n| activation.get(n))
                    .sum();
                let semantic_boost = semantic_sims.get(&engram.id).copied().unwrap_or(0.0);
                let completion = if vector_fast {
                    semantic_boost * 0.82 + overlap * 0.12 + graph_boost * 0.06
                } else {
                    overlap * 0.45 + graph_boost * 0.35 + semantic_boost * 0.20
                };
                recall_result(engram, completion, overlap)
            })
            .filter(|r| r.activation > 0.05)
            .collect();
        recalls.sort_by(|a, b| b.activation.partial_cmp(&a.activation).unwrap());
        recalls.truncate(top_k);
        recalls
    }

    pub(crate) fn assert_scoring_matches_reference(
        engram_refs: &[&Engram],
        cue_neurons: &[NeuronId],
        activation: &HashMap<NeuronId, f32>,
        semantic_sims: &HashMap<Uuid, f32>,
    ) -> usize {
        let mut nonempty = 0;
        for vector_fast in [false, true] {
            for top_k in [1usize, 8, 50, 5000] {
                let got = score_candidates(
                    engram_refs,
                    cue_neurons,
                    activation,
                    semantic_sims,
                    top_k,
                    vector_fast,
                    false,
                );
                let want = score_candidates_reference(
                    engram_refs,
                    cue_neurons,
                    activation,
                    semantic_sims,
                    top_k,
                    vector_fast,
                );
                let key = |v: &[RecallResult]| -> Vec<(Uuid, u32, u32, String)> {
                    v.iter()
                        .map(|r| {
                            (
                                r.engram_id,
                                r.activation.to_bits(),
                                r.completion_strength.to_bits(),
                                r.episode.content.clone(),
                            )
                        })
                        .collect()
                };
                assert_eq!(
                    key(&got),
                    key(&want),
                    "top_k {top_k} vector_fast {vector_fast}"
                );
                nonempty += usize::from(!got.is_empty());
                // A cue vector with no candidate above the similarity floor falls back
                // to the default blend, bit for bit.
                if semantic_sims.is_empty() {
                    let with_cue_vector = score_candidates(
                        engram_refs,
                        cue_neurons,
                        activation,
                        semantic_sims,
                        top_k,
                        vector_fast,
                        true,
                    );
                    assert_eq!(key(&with_cue_vector), key(&want), "vector_cue fallback");
                }
            }
        }
        nonempty
    }

    /// With a cue vector, a candidate with zero lexical overlap and the highest cosine must
    /// outrank candidates that only have large raw graph sums. Before, the raw sum (2 to 16
    /// on LoCoMo) times 0.35 dwarfed the at-most-0.20 cosine term.
    #[test]
    fn vector_cue_cosine_outweighs_raw_graph_sum() {
        let life = Uuid::new_v4();
        let mk = |content: &str, neurons: Vec<NeuronId>| Engram {
            id: Uuid::new_v4(),
            life_id: life,
            neurons,
            ec_neurons: vec![],
            dg_neurons: vec![],
            separation_index: 0.5,
            episode: crate::types::Episode::new(content, "t", 0.5),
            salience: 0.5,
            encoded_at_tick: 0,
            encoded_at_stage: 0,
            replay_count: 0,
            is_core: false,
        };
        let hub: Vec<NeuronId> = (0..12u64)
            .map(|i| NeuronId::from_seeds_with(0, &["hub", &i.to_string()]))
            .collect();
        let lexical = mk("graph-heavy distractor", hub.clone());
        let target = mk(
            "paraphrase target",
            vec![NeuronId::from_seeds_with(0, &["solo", "x"])],
        );
        let activation: HashMap<NeuronId, f32> = hub.iter().map(|n| (*n, 1.0)).collect();
        let sims: HashMap<Uuid, f32> = [(lexical.id, 0.20), (target.id, 0.65)]
            .into_iter()
            .collect();
        let refs = [&lexical, &target];
        let legacy = score_candidates(&refs, &[], &activation, &sims, 2, false, false);
        assert_eq!(
            legacy[0].engram_id, lexical.id,
            "default blend: raw graph sum wins"
        );
        let with_vec = score_candidates(&refs, &[], &activation, &sims, 2, false, true);
        assert_eq!(
            with_vec[0].engram_id, target.id,
            "cue-vector blend: cosine wins"
        );
    }
    /// Mixed store: text-only candidates (no vector similarity) that the default blend
    /// would keep must not vanish when another candidate switches the recall to the
    /// cosine-dominant blend, and must rank below every vector hit.
    #[test]
    fn vector_cue_keeps_text_only_matches_in_mixed_store() {
        let life = Uuid::new_v4();
        let mk = |content: &str, neurons: Vec<NeuronId>| Engram {
            id: Uuid::new_v4(),
            life_id: life,
            neurons,
            ec_neurons: vec![],
            dg_neurons: vec![],
            separation_index: 0.5,
            episode: crate::types::Episode::new(content, "t", 0.5),
            salience: 0.5,
            encoded_at_tick: 0,
            encoded_at_stage: 0,
            replay_count: 0,
            is_core: false,
        };
        let cue: Vec<NeuronId> = (0..4u64)
            .map(|i| NeuronId::from_seeds_with(0, &["cue", &i.to_string()]))
            .collect();
        let text_only = mk("text only match", vec![cue[0]]); // overlap 0.25
        let vec_hit = mk(
            "vector match",
            vec![NeuronId::from_seeds_with(0, &["solo", "y"])],
        );
        let activation: HashMap<NeuronId, f32> = HashMap::new();
        let sims: HashMap<Uuid, f32> = [(vec_hit.id, 0.6)].into_iter().collect();
        let refs = [&text_only, &vec_hit];
        let default = score_candidates(&refs, &cue, &activation, &HashMap::new(), 5, false, false);
        assert_eq!(default.len(), 1, "default blend keeps the text-only match");
        let out = score_candidates(&refs, &cue, &activation, &sims, 5, false, true);
        assert_eq!(
            out.len(),
            2,
            "text-only match must survive the vector blend"
        );
        assert_eq!(out[0].engram_id, vec_hit.id, "vector hit ranks first");
        assert_eq!(out[1].engram_id, text_only.id);
    }

    use crate::semantic::SemanticField;
    use crate::types::Episode;

    #[test]
    fn hybrid_activation_uses_semantic_similarity() {
        let mut hippocampus = Hippocampus::default();
        let life = Uuid::new_v4();
        let id = Uuid::new_v4();
        let v = vec![1.0, 0.0, 0.0];
        let engram = Engram {
            id,
            life_id: life,
            neurons: crate::engram::cue_neurons("alpha", "ctx"),
            ec_neurons: vec![],
            dg_neurons: crate::engram::cue_neurons("alpha", "ctx"),
            separation_index: 1.0,
            episode: Episode {
                content: "alpha event".into(),
                context: "ctx".into(),
                outcome: None,
                salience_hint: 0.7,
                semantic_vector: Some(v.clone()),
                agent_id: None,
                tenant_id: None,
                rag: None,
                provenance: None,
            },
            salience: 0.7,
            encoded_at_tick: 0,
            encoded_at_stage: 1,
            replay_count: 0,
            is_core: false,
        };
        hippocampus.encode(engram);

        let mut semantic = SemanticField::default();
        semantic.register_engram(id, life, v, crate::id::CURRENT_CODEC);

        let cue = vec![0.95, 0.05, 0.0];
        let mut candidates = HashSet::new();
        candidates.insert(id);
        let result = activate_from_hybrid(
            "unrelated words",
            Some(&cue),
            &BrainGraph::default(),
            &hippocampus,
            &semantic,
            life,
            3,
            0.5,
            4,
            Some(&candidates),
            crate::id::CURRENT_CODEC,
            &[],
        );
        assert!(!result.recalls.is_empty());
        assert!(result.recalls[0].activation > 0.1);
    }

    /// Reference implementation of the pre-plan loop (activation.rs:145-153 before this task).
    fn legacy_spread(
        activation: &mut HashMap<NeuronId, f32>,
        graph: &BrainGraph,
        max_hops: u32,
        spread_factor: f32,
    ) {
        for _hop in 0..max_hops {
            let current: Vec<(NeuronId, f32)> = activation.iter().map(|(k, v)| (*k, *v)).collect();
            for (node, act) in current {
                for (synapse, to) in graph.neighbors(node) {
                    let delta = act * synapse.weight * spread_factor;
                    if delta > 0.001 {
                        *activation.entry(to).or_insert(0.0) += delta;
                    }
                }
            }
            activation.retain(|_, v| *v > 0.01);
        }
    }

    #[test]
    fn spread_is_identical_to_legacy_when_all_weights_positive() {
        use crate::plasticity::Synapse;
        use crate::types::Region;
        // Deterministic pseudo-random graph: 60 nodes, 300 edges, weights in (0,1].
        let mut g = BrainGraph::default();
        g.rebuild_index();
        let mut x: u64 = 0x9E37_79B9_7F4A_7C15;
        let mut next = || {
            x ^= x << 13;
            x ^= x >> 7;
            x ^= x << 17;
            x
        };
        for _ in 0..300 {
            let from = NeuronId(next() % 60);
            let to = NeuronId(next() % 60);
            let w = ((next() % 1000) as f32 + 1.0) / 1000.0;
            g.add_synapse_uncapped(Synapse::new(from, to, Region::Cortex, w));
        }
        let seeds: HashMap<NeuronId, f32> = (0..5u64).map(|i| (NeuronId(i), 1.0)).collect();
        let mut a = seeds.clone();
        let mut b = seeds;
        legacy_spread(&mut a, &g, 4, 0.6);
        spread(&mut b, &g, 4, 0.6);
        assert!(
            !g.has_inhibitory,
            "an all-positive graph must take the legacy fast path"
        );
        assert_eq!(a.len(), b.len());
        for (k, v) in &a {
            let bv = b.get(k).copied().unwrap_or(f32::NAN);
            assert_eq!(*v, bv, "{k:?}: legacy {v} vs new {bv}");
        }
        assert_eq!(
            a, b,
            "the no-inhibition path must be bit-identical to the legacy loop"
        );
    }

    /// The moment a single negative edge exists the graph must switch to the summed,
    /// sign-aware path - and inhibition must still behave exactly as specified.
    #[test]
    fn spread_uses_summed_path_when_graph_has_inhibitory() {
        use crate::plasticity::Synapse;
        use crate::types::Region;
        // Same deterministic 60-node / 300-edge graph as the bit-identity test.
        let mut g = BrainGraph::default();
        g.rebuild_index();
        let mut x: u64 = 0x9E37_79B9_7F4A_7C15;
        let mut next = || {
            x ^= x << 13;
            x ^= x >> 7;
            x ^= x << 17;
            x
        };
        for _ in 0..300 {
            let from = NeuronId(next() % 60);
            let to = NeuronId(next() % 60);
            let w = ((next() % 1000) as f32 + 1.0) / 1000.0;
            g.add_synapse_uncapped(Synapse::new(from, to, Region::Cortex, w));
        }
        assert!(!g.has_inhibitory);

        // Add the inhibition triple on ids the random graph cannot reach (a -> b excitatory,
        // i -> b inhibitory), so the a/i/b behaviour is exactly the inhibition test's.
        let (a, i, b) = (NeuronId(101), NeuronId(102), NeuronId(103));
        g.add_synapse_uncapped(Synapse::new(a, b, Region::Cortex, 1.0));
        g.add_synapse_uncapped(Synapse::new(i, b, Region::Cortex, -1.0));
        assert!(
            g.has_inhibitory,
            "one negative edge must flip the graph onto the summed path"
        );

        // Excitatory only: b lights up.
        let mut act: HashMap<NeuronId, f32> = [(a, 1.0)].into_iter().collect();
        spread(&mut act, &g, 1, 0.6);
        assert!((act[&b] - 0.6).abs() < 1e-6);
        // Equally active inhibitory seed: net zero, b drops out, regardless of map order.
        for _ in 0..20 {
            let mut act: HashMap<NeuronId, f32> = [(a, 1.0), (i, 1.0)].into_iter().collect();
            spread(&mut act, &g, 1, 0.6);
            assert!(!act.contains_key(&b), "b must be fully suppressed");
        }
        // Partial inhibition: 1.0 - 0.5 => b = 0.3
        let mut act: HashMap<NeuronId, f32> = [(a, 1.0), (i, 0.5)].into_iter().collect();
        spread(&mut act, &g, 1, 0.6);
        assert!((act[&b] - 0.3).abs() < 1e-6);
    }

    #[test]
    fn spread_inhibition_suppresses_and_is_order_independent() {
        use crate::plasticity::Synapse;
        use crate::types::Region;
        let (a, i, b) = (NeuronId(1), NeuronId(2), NeuronId(3));
        let mut g = BrainGraph::default();
        g.rebuild_index();
        g.add_synapse_uncapped(Synapse::new(a, b, Region::Cortex, 1.0));
        g.add_synapse_uncapped(Synapse::new(i, b, Region::Cortex, -1.0));
        // Excitatory only: b lights up.
        let mut act: HashMap<NeuronId, f32> = [(a, 1.0)].into_iter().collect();
        spread(&mut act, &g, 1, 0.6);
        assert!((act[&b] - 0.6).abs() < 1e-6);
        // With the inhibitory seed equally active: net zero, b drops out — regardless of map order.
        for _ in 0..20 {
            let mut act: HashMap<NeuronId, f32> = [(a, 1.0), (i, 1.0)].into_iter().collect();
            spread(&mut act, &g, 1, 0.6);
            assert!(!act.contains_key(&b), "b must be fully suppressed");
        }
        // Partial inhibition: 1.0 - 0.5 => b = 0.3
        let mut act: HashMap<NeuronId, f32> = [(a, 1.0), (i, 0.5)].into_iter().collect();
        spread(&mut act, &g, 1, 0.6);
        assert!((act[&b] - 0.3).abs() < 1e-6);
    }

    #[test]
    fn extra_seeds_enter_activation_at_full_strength() {
        use crate::hippocampus::Hippocampus;
        use crate::semantic::SemanticField;
        let g = BrainGraph::default();
        let h = Hippocampus::default();
        let seeds = [NeuronId(777), NeuronId(778)];
        let r = activate_from_hybrid(
            "zz",
            None,
            &g,
            &h,
            &SemanticField::default(),
            Uuid::nil(),
            0,
            1.0,
            8,
            None,
            crate::id::CURRENT_CODEC,
            &seeds,
        );
        assert_eq!(r.connectome_seeds, Some(2));
        let r0 = activate_from_hybrid(
            "zz",
            None,
            &g,
            &h,
            &SemanticField::default(),
            Uuid::nil(),
            0,
            1.0,
            8,
            None,
            crate::id::CURRENT_CODEC,
            &[],
        );
        assert_eq!(r0.connectome_seeds, None);
        assert_eq!(r.active_neurons, r0.active_neurons + 2);
    }
}
