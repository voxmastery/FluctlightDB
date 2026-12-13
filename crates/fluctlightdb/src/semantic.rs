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
        self.maintain_sketches(life_id);
        ec
    }

    /// Switch on the sign-sketch shortlist lane once the slab is large enough for it.
    pub fn maintain_sketches(&mut self, life_id: Uuid) {
        let min = crate::flp::vq::shortlist_min();
        if min > 0 && self.engram_vectors.len() >= min && self.engram_vectors.sketches().is_none() {
            self.engram_vectors
                .enable_sketches(crate::flp::vq::seed_for_life(life_id));
        }
    }

    /// Project a cue vector onto EC neurons under `cue_id`'s hyperplanes.
    ///
    /// Recall no longer calls this (see `activation::activate_from_hybrid`): projections are
    /// seeded per id, so a cue projection only matches stored ones when `cue_id` is the
    /// engram id itself. Kept for API compatibility.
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
    if codec == crate::id::CODEC_FLCT2 {
        return project_flct2(vector, life_id, seed_id);
    }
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

/// splitmix64 (Steele, Lea & Flood 2014): the standard 64-bit finalizer of the SplitMix
/// generator. Integer-only, allocation-free, full avalanche.
#[inline]
fn splitmix64(mut z: u64) -> u64 {
    z = z.wrapping_add(0x9E37_79B9_7F4A_7C15);
    z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
    z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
    z ^ (z >> 31)
}

/// Domain tags so FLCT2 sign streams and surface ids never coincide with each other.
const FLCT2_SIGN_DOMAIN: u64 = 0x464c_4354_3245_4353; // "FLCT2ECS"
const FLCT2_SURFACE_DOMAIN: u64 = 0x464c_4354_3245_4e49; // "FLCT2ENI"

/// Signed sum of one FLCT2 band: dimension `i` is negated when bit `i % 64` of
/// `splitmix64(band_key ^ (i / 64))` is set, accumulated in lane `i % 8` in increasing `i`,
/// and the lanes are reduced in a fixed order. Whole groups of 8 dimensions are one 8-lane
/// step, which the compiler vectorizes; the per-lane order is that of the scalar loop it
/// replaced (`tests::flct2_band_sum_reference`), so the sums are bit-identical.
fn flct2_band_sum(vector: &[f32], band_key: u64) -> f32 {
    let mut lanes = [0.0_f32; 8];
    for (w, chunk) in vector.chunks(64).enumerate() {
        let bits = splitmix64(band_key ^ w as u64);
        let (groups, tail) = chunk.as_chunks::<8>();
        for (g, group) in groups.iter().enumerate() {
            let byte = (bits >> (8 * g)) as u32;
            for (lane, (acc, &v)) in lanes.iter_mut().zip(group).enumerate() {
                // Flip the IEEE sign bit when the hash bit is set: v * (+-1), no branch.
                let flip = ((byte >> lane) & 1) << 31;
                *acc += f32::from_bits(v.to_bits() ^ flip);
            }
        }
        for (k, &v) in tail.iter().enumerate() {
            let j = 8 * groups.len() + k;
            let flip = (((bits >> j) & 1) as u32) << 31;
            lanes[j % 8] += f32::from_bits(v.to_bits() ^ flip);
        }
    }
    ((lanes[0] + lanes[4]) + (lanes[2] + lanes[6]))
        + ((lanes[1] + lanes[5]) + (lanes[3] + lanes[7]))
}

/// FLCT2 EC projection. Frozen: pinned by `tests::flct2_projection_golden`.
///
/// * key  = splitmix64 chain over `life` (hi, lo) and `seed` (hi, lo) as u64 halves;
/// * band b, dimension i: sign bit `i % 64` of `splitmix64(band_key ^ (i / 64))`, where
///   `band_key = splitmix64(key ^ b)`; bit set means -1. One hash covers 64 dimensions:
///   12 hashes per band for a 768-d vector, 192 per call (FLCT1 does 12,288, each formatting
///   five strings);
/// * acc  = signed sum, accumulated in 8 lanes (lane `i % 8`) then reduced in a fixed order;
/// * id   = `splitmix64(splitmix64(SURFACE ^ b) ^ q)` with `q = round(acc * 1e4)` as i64 —
///   the same 4-decimal quantisation as FLCT1's `"ec:sem:{band}:{acc:.4}"` surface, without
///   the string.
fn project_flct2(vector: &[f32], life_id: Uuid, seed_id: Uuid) -> Vec<NeuronId> {
    let (lh, ll) = life_id.as_u64_pair();
    let (sh, sl) = seed_id.as_u64_pair();
    let mut key = splitmix64(FLCT2_SIGN_DOMAIN);
    for w in [lh, ll, sh, sl] {
        key = splitmix64(key ^ w);
    }
    let mut neurons = Vec::with_capacity(EC_PROJECTION_BANDS);
    for band in 0..EC_PROJECTION_BANDS as u64 {
        let acc = flct2_band_sum(vector, splitmix64(key ^ band));
        // `as` saturates and maps NaN to 0, so a malformed vector still yields a stable id.
        let q = (acc * 10_000.0).round() as i64;
        let surface = splitmix64(FLCT2_SURFACE_DOMAIN ^ band);
        neurons.push(NeuronId(splitmix64(surface ^ q as u64)));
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

    fn golden_input() -> (Vec<f32>, Uuid, Uuid) {
        let v: Vec<f32> = (0..768)
            .map(|i| ((i as f32 * 0.731).sin() + (i as f32 * 0.113).cos()) / 40.0)
            .collect();
        (
            v,
            Uuid::from_u128(0x0f1c_7119_0000_4000_8000_0000_0000_0001),
            Uuid::from_u128(0x0e00_0000_0000_4000_8000_0000_0000_002a),
        )
    }

    /// FLCT1's projection is what every FLCT1 brain's stored `ec_semantic_neurons` (and the
    /// graph edges wired to them) were derived with. It must never move.
    #[test]
    fn flct1_projection_golden() {
        let (v, life, seed) = golden_input();
        let got: Vec<u64> = project_to_ec_neurons(&v, life, seed, crate::id::CODEC_FLCT1)
            .iter()
            .map(|n| n.0)
            .collect();
        assert_eq!(
            got,
            [
                0xf01bf13d1a3c9cc0,
                0xa83edd6282e6b36d,
                0x4ae8a36a0fb2c206,
                0xa107c273cfe1a6b8,
                0x333e3db7a6226808,
                0xfba5240fcdc7e97c,
                0x8b13bc531538869e,
                0xa534996e7d590f6a,
                0xbe46ebc26b4632dd,
                0x9476012cc9917849,
                0x2a5776f154fc2e3b,
                0xfcf820946cd05db2,
                0xb7670744c8ee8412,
                0x3263c12239b6fb78,
                0xb8aaa287b164d00d,
                0xe178178479b48703,
            ],
            "FLCT1 EC projection changed: FLCT1 brains would stop matching their stored \
             semantic neurons. Add a new codec instead."
        );
    }

    /// The scalar band loop [`flct2_band_sum`] replaced.
    fn flct2_band_sum_reference(vector: &[f32], band_key: u64) -> f32 {
        let mut lanes = [0.0_f32; 8];
        for (w, chunk) in vector.chunks(64).enumerate() {
            let bits = splitmix64(band_key ^ w as u64);
            for (j, &v) in chunk.iter().enumerate() {
                let flip = (((bits >> j) & 1) as u32) << 31;
                lanes[j % 8] += f32::from_bits(v.to_bits() ^ flip);
            }
        }
        ((lanes[0] + lanes[4]) + (lanes[2] + lanes[6]))
            + ((lanes[1] + lanes[5]) + (lanes[3] + lanes[7]))
    }

    /// `miri_` prefix: runs in the CI Miri job (pure Rust, no FFI).
    #[test]
    fn miri_flct2_band_sum_is_bit_identical_to_scalar_loop() {
        let mut state = 0x0123_4567_89ab_cdefu64;
        for dim in [0usize, 1, 7, 8, 9, 63, 64, 65, 100, 130, 384] {
            let v: Vec<f32> = (0..dim)
                .map(|_| {
                    state = splitmix64(state);
                    (state >> 40) as f32 / (1u64 << 20) as f32 - 8.0
                })
                .collect();
            for band_key in [0u64, 1, 0xdead_beef_f00d_cafe] {
                assert_eq!(
                    flct2_band_sum(&v, band_key).to_bits(),
                    flct2_band_sum_reference(&v, band_key).to_bits(),
                    "dim {dim} key {band_key:#x}"
                );
            }
        }
    }

    /// FLCT2's projection, frozen the same way.
    #[test]
    fn flct2_projection_golden() {
        let (v, life, seed) = golden_input();
        let got: Vec<u64> = project_to_ec_neurons(&v, life, seed, crate::id::CODEC_FLCT2)
            .iter()
            .map(|n| n.0)
            .collect();
        assert_eq!(
            got,
            [
                0x460a0953f1ddbe87,
                0x86a25bf274578cc4,
                0xb0b4b5337d433bd2,
                0x62bc314fdae4f486,
                0xdf4ebf68e18ef139,
                0xf94faea837f5896a,
                0xe5a58acde024421a,
                0xb88c87b64d535bb4,
                0xd20e2cf9e0cab486,
                0x77b79284db890e15,
                0x4c843006e682f160,
                0xd021fd036014f75c,
                0xd10493ee1c6d0932,
                0x4615fad5c541e3a6,
                0xfc192fa4e084ff5c,
                0x228ac33bf687cd87,
            ],
            "FLCT2 EC projection changed: FLCT2 brains would stop matching their stored \
             semantic neurons. Add a new codec instead."
        );
    }

    /// FLCT2 is a random-sign projection like FLCT1: same band count, seeded by life and
    /// seed, deterministic, and its sums match a plain per-dimension reference.
    #[test]
    fn flct2_projection_matches_reference_definition() {
        let (v, life, seed) = golden_input();
        let a = project_to_ec_neurons(&v, life, seed, crate::id::CODEC_FLCT2);
        assert_eq!(a.len(), EC_PROJECTION_BANDS);
        assert_eq!(
            a,
            project_to_ec_neurons(&v, life, seed, crate::id::CODEC_FLCT2)
        );
        assert_ne!(a, project_to_ec_neurons(&v, life, Uuid::from_u128(7), 2));
        assert_ne!(a, project_to_ec_neurons(&v, Uuid::from_u128(7), seed, 2));
        // Reference: one sign per dimension, plain f64 sum. Rounding to 4 decimals makes the
        // lane order irrelevant except at exact .5e-4 boundaries, absent from this input.
        let (lh, ll) = life.as_u64_pair();
        let (sh, sl) = seed.as_u64_pair();
        let mut key = splitmix64(FLCT2_SIGN_DOMAIN);
        for w in [lh, ll, sh, sl] {
            key = splitmix64(key ^ w);
        }
        for (band, got) in a.iter().enumerate() {
            let band_key = splitmix64(key ^ band as u64);
            let acc: f64 = v
                .iter()
                .enumerate()
                .map(|(i, &x)| {
                    let bit = (splitmix64(band_key ^ (i / 64) as u64) >> (i % 64)) & 1;
                    if bit == 1 {
                        -(x as f64)
                    } else {
                        x as f64
                    }
                })
                .sum();
            let q = (acc * 10_000.0).round() as i64;
            let want = splitmix64(splitmix64(FLCT2_SURFACE_DOMAIN ^ band as u64) ^ q as u64);
            assert_eq!(got.0, want, "band {band}");
        }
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
