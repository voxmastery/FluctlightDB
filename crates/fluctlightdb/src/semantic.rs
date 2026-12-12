//! Entorhinal semantic gateway — bridges distributional embeddings into the hippocampal circuit.
//!
//! Biology: EC receives high-level conceptual features from perirhinal/anterior temporal cortex;
//! grid-like codes route into DG/CA3. Sleep consolidates semantic structure into neocortex (CLS).
//! Vectors assist encoding and recall; activation through synapses remains the mind.

use std::collections::HashMap;

use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::hippocampus::Hippocampus;
use crate::id::NeuronId;
pub use crate::vector_slab::VectorSlab;

/// Default embedding dimension when callers use hash-projection fallback (MiniLM-compatible).
pub const DEFAULT_SEMANTIC_DIM: usize = 384;

/// Number of random hyperplane bands per vector → sparse EC semantic neurons.
const EC_PROJECTION_BANDS: usize = 16;

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Default)]
pub struct SemanticField {
    pub dimension: u16,
    /// One dense vector per engram, in a contiguous slab (see [`VectorSlab`]). Serialises
    /// exactly like the `HashMap<Uuid, Vec<f32>>` it replaced.
    pub engram_vectors: VectorSlab,
    pub ec_semantic_neurons: HashMap<Uuid, Vec<NeuronId>>,
    pub centroids: Vec<SemanticCentroid>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct SemanticCentroid {
    pub id: Uuid,
    pub vector: Vec<f32>,
    pub label_tokens: Vec<String>,
    pub strength: f32,
    pub engram_ids: Vec<Uuid>,
}

impl SemanticField {
    pub fn register_engram(
        &mut self,
        engram_id: Uuid,
        life_id: Uuid,
        vector: Vec<f32>,
        codec: u8,
    ) -> Vec<NeuronId> {
        if vector.is_empty() {
            return Vec::new();
        }
        if self.dimension == 0 {
            self.dimension = vector.len().min(u16::MAX as usize) as u16;
        }
        let ec = project_to_ec_neurons(&vector, life_id, engram_id, codec);
        self.engram_vectors.insert(engram_id, vector);
        self.ec_semantic_neurons.insert(engram_id, ec.clone());
        ec
    }

    pub fn cue_ec_neurons(
        &self,
        cue_vector: &[f32],
        life_id: Uuid,
        cue_id: Uuid,
        codec: u8,
    ) -> Vec<NeuronId> {
        if cue_vector.is_empty() {
            return Vec::new();
        }
        project_to_ec_neurons(cue_vector, life_id, cue_id, codec)
    }

    /// Cosine similarity recall boost per engram (hippocampal index lookup).
    ///
    /// Takes ids rather than engrams: the caller used to clone every candidate engram (its
    /// episode text and its own copy of the vector) just to read `id` here.
    pub fn engram_similarities<'a>(
        &self,
        cue_vector: &[f32],
        engram_ids: impl IntoIterator<Item = &'a Uuid>,
    ) -> HashMap<Uuid, f32> {
        let mut out = HashMap::new();
        if cue_vector.is_empty() {
            return out;
        }
        for id in engram_ids {
            if let Some(stored) = self.engram_vectors.get(id) {
                let sim = cosine_similarity(cue_vector, stored);
                if sim > 0.05 {
                    out.insert(*id, sim);
                }
            }
        }
        out
    }

    /// Consolidate semantic centroids during sleep (neocortical slow learning).
    pub fn consolidate_from_engrams(
        &mut self,
        hippocampus: &Hippocampus,
        life_id: Uuid,
        replay_ids: &[Uuid],
    ) -> u32 {
        let mut merged = 0u32;
        for engram_id in replay_ids {
            let Some(vector) = self.engram_vectors.get(engram_id).map(<[f32]>::to_vec) else {
                continue;
            };
            let Some(engram) = hippocampus.engrams.iter().find(|e| e.id == *engram_id) else {
                continue;
            };
            let tokens: Vec<String> = engram
                .episode
                .content
                .split_whitespace()
                .take(8)
                .map(|w| w.to_lowercase())
                .collect();

            let mut best_idx: Option<usize> = None;
            let mut best_sim = 0.72_f32;
            for (i, c) in self.centroids.iter().enumerate() {
                let sim = cosine_similarity(&vector, &c.vector);
                if sim > best_sim {
                    best_sim = sim;
                    best_idx = Some(i);
                }
            }

            if let Some(i) = best_idx {
                let c = &mut self.centroids[i];
                blend_vector_inplace(&mut c.vector, &vector, 0.15);
                c.strength = (c.strength + engram.salience * 0.1).min(10.0);
                if !c.engram_ids.contains(engram_id) {
                    c.engram_ids.push(*engram_id);
                }
                for t in tokens {
                    if !c.label_tokens.contains(&t) {
                        c.label_tokens.push(t);
                    }
                }
                merged += 1;
            } else {
                self.centroids.push(SemanticCentroid {
                    id: Uuid::new_v4(),
                    vector,
                    label_tokens: tokens,
                    strength: engram.salience,
                    engram_ids: vec![*engram_id],
                });
                merged += 1;
            }
        }
        let _ = life_id;
        merged
    }

    pub fn centroid_boost(&self, cue_vector: &[f32]) -> f32 {
        if cue_vector.is_empty() || self.centroids.is_empty() {
            return 0.0;
        }
        self.centroids
            .iter()
            .map(|c| cosine_similarity(cue_vector, &c.vector) * c.strength.sqrt())
            .fold(0.0_f32, f32::max)
            .min(1.0)
    }
}

/// Which `engram_vectors` entries a checkpoint must still write, when the rest are re-derived
/// on load from `Episode::semantic_vector` in the hippocampus segment (see
/// [`SemanticField::rehydrate_from_hippocampus`]). `None` means the field cannot round-trip
/// that way and must be written whole.
///
/// The write path registers an engram's vector and its EC projection together
/// ([`SemanticField::register_engram`]) and every removal drops both, so for a normal brain
/// the vector of each id in `ec_semantic_neurons` is exactly its episode's vector and the
/// exception list is empty: the 768 floats per engram are stored once, in `hippocampus.seg`.
pub fn hippocampus_backed_exceptions<'a>(
    field: &'a SemanticField,
    hippocampus: &Hippocampus,
) -> Option<Vec<(&'a Uuid, &'a [f32])>> {
    let episode_vectors = episode_vector_map(hippocampus);
    let mut exceptions = Vec::new();
    for (id, v) in field.engram_vectors.iter() {
        let reproducible = field.ec_semantic_neurons.contains_key(id)
            && episode_vectors.get(id).is_some_and(|ev| *ev == v);
        if !reproducible {
            exceptions.push((id, v));
        }
    }
    // An id with an EC projection but no stored vector would be resurrected by the
    // rehydration rule if its episode carries a vector: not representable, write whole.
    for id in field.ec_semantic_neurons.keys() {
        if !field.engram_vectors.contains_key(id) && episode_vectors.contains_key(id) {
            return None;
        }
    }
    Some(exceptions)
}

/// id -> non-empty episode vector; the first engram wins on a (never expected) duplicate id,
/// identically on the write and the load side.
fn episode_vector_map(hippocampus: &Hippocampus) -> HashMap<Uuid, &[f32]> {
    let mut map = HashMap::with_capacity(hippocampus.engrams.len());
    for e in &hippocampus.engrams {
        if let Some(v) = e.episode.semantic_vector.as_deref() {
            if !v.is_empty() {
                map.entry(e.id).or_insert(v);
            }
        }
    }
    map
}

impl SemanticField {
    /// Inverse of [`hippocampus_backed_exceptions`]: every id with an EC projection and no
    /// vector loaded from the segment gets its episode's vector back.
    pub fn rehydrate_from_hippocampus(&mut self, hippocampus: &Hippocampus) {
        let episode_vectors = episode_vector_map(hippocampus);
        for e in &hippocampus.engrams {
            if self.engram_vectors.contains_key(&e.id)
                || !self.ec_semantic_neurons.contains_key(&e.id)
            {
                continue;
            }
            if let Some(v) = episode_vectors.get(&e.id) {
                self.engram_vectors.insert(e.id, v.to_vec());
            }
        }
    }
}

/// Random hyperplane projection → sparse EC neuron IDs (entorhinal gateway).
/// Project a dense vector onto sparse EC semantic neurons via signed random bands.
///
/// Persisted in `semantic.seg` (`ec_semantic_neurons`) **and** recomputed at query time by
/// [`SemanticField::cue_ec_neurons`] — the same store-and-re-derive shape as `NeuronId`, so
/// it carries the same drift hazard and is pinned by the same codec.
pub fn project_to_ec_neurons(
    vector: &[f32],
    life_id: Uuid,
    seed_id: Uuid,
    codec: u8,
) -> Vec<NeuronId> {
    let mut neurons = Vec::with_capacity(EC_PROJECTION_BANDS);
    for band in 0..EC_PROJECTION_BANDS {
        let mut acc = 0.0_f32;
        for (i, &v) in vector.iter().enumerate() {
            let h = hash_mix(life_id, seed_id, band as u32, i as u32, codec);
            let sign = if h & 1 == 0 { 1.0 } else { -1.0 };
            acc += v * sign;
        }
        let surface = format!("ec:sem:{band}:{acc:.4}");
        neurons.push(NeuronId::from_seeds_with(codec, &["semantic", &surface]));
    }
    neurons
}

pub fn cosine_similarity(a: &[f32], b: &[f32]) -> f32 {
    let n = a.len().min(b.len());
    if n == 0 {
        return 0.0;
    }
    let (a, b) = (&a[..n], &b[..n]);
    let dot = crate::vector_slab::dot(a, b);
    let na = crate::vector_slab::dot(a, a);
    let nb = crate::vector_slab::dot(b, b);
    if na <= 1e-8 || nb <= 1e-8 {
        return 0.0;
    }
    (dot / na.sqrt() / nb.sqrt()).clamp(-1.0, 1.0)
}

fn blend_vector_inplace(dst: &mut [f32], src: &[f32], alpha: f32) {
    let n = dst.len().min(src.len());
    for i in 0..n {
        dst[i] = dst[i] * (1.0 - alpha) + src[i] * alpha;
    }
}

/// Band sign source for [`project_to_ec_neurons`].
///
/// Under [`crate::id::CODEC_FLCT1`] this routes through the frozen codec. The legacy arm
/// keeps `DefaultHasher` verbatim so brains written before the freeze keep projecting cue
/// vectors onto the same neurons their stored engrams occupy.
fn hash_mix(life: Uuid, seed: Uuid, band: u32, idx: u32, codec: u8) -> u64 {
    if codec == crate::id::CODEC_FLCT1 {
        return crate::id::NeuronId::from_seeds_with(
            codec,
            &[
                "ecband",
                &life.to_string(),
                &seed.to_string(),
                &band.to_string(),
                &idx.to_string(),
            ],
        )
        .0;
    }
    use std::hash::{Hash, Hasher};
    let mut h = std::collections::hash_map::DefaultHasher::new();
    life.hash(&mut h);
    seed.hash(&mut h);
    band.hash(&mut h);
    idx.hash(&mut h);
    h.finish()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cosine_identical_is_one() {
        let v = vec![1.0, 0.0, 0.0];
        assert!((cosine_similarity(&v, &v) - 1.0).abs() < 1e-5);
    }

    #[test]
    fn ec_projection_is_stable() {
        let life = Uuid::new_v4();
        let seed = Uuid::new_v4();
        let v = vec![0.1, 0.2, 0.3, 0.4];
        let a = project_to_ec_neurons(&v, life, seed, crate::id::CURRENT_CODEC);
        let b = project_to_ec_neurons(&v, life, seed, crate::id::CURRENT_CODEC);
        assert_eq!(a, b);
        assert_eq!(a.len(), EC_PROJECTION_BANDS);
    }

    #[test]
    fn semantic_field_registers_and_matches() {
        let mut field = SemanticField::default();
        let life = Uuid::new_v4();
        let id = Uuid::new_v4();
        let v = vec![0.5, 0.5, 0.0];
        field.register_engram(id, life, v.clone(), crate::id::CURRENT_CODEC);
        let cue = vec![0.48, 0.52, 0.01];
        let engram = crate::engram::Engram {
            id,
            life_id: life,
            neurons: vec![],
            ec_neurons: vec![],
            dg_neurons: vec![],
            separation_index: 1.0,
            episode: crate::types::Episode {
                content: "test".into(),
                context: "ctx".into(),
                outcome: None,
                salience_hint: 0.5,
                semantic_vector: Some(v),
                agent_id: None,
                tenant_id: None,
                rag: None,
                provenance: None,
            },
            salience: 0.5,
            encoded_at_tick: 0,
            encoded_at_stage: 1,
            replay_count: 0,
            is_core: false,
        };
        let sims = field.engram_similarities(&cue, [&engram.id]);
        assert!(sims.get(&id).copied().unwrap_or(0.0) > 0.9);
    }
}
