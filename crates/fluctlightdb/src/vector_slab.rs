//! Contiguous storage for per-engram dense vectors, plus the dot-product kernel that scans it.
//!
//! [`crate::semantic::SemanticField::engram_vectors`] used to be a `HashMap<Uuid, Vec<f32>>`:
//! one heap allocation per engram, scattered across the heap, and every exact cosine scan
//! chased a pointer per row and recomputed the row's norm. [`VectorSlab`] keeps every vector of
//! the field's dimension in one flat `Vec<f32>` (row `slot` is
//! `data[slot * dim..(slot + 1) * dim]`), its L2 norm in `norms[slot]`, its id in `ids[slot]`,
//! and `slots` maps id -> slot. Removal swap-removes, so the slab stays dense.
//!
//! The serde representation is exactly that of the old map (a map of `Uuid` -> sequence of
//! `f32`), so existing `semantic.seg` segments and v3 snapshots read and write unchanged.
//!
//! A vector whose length differs from the slab dimension (or is empty) is kept verbatim in a
//! small side map. Callers' length-mismatch semantics are preserved because they still see
//! every stored vector, at its original length, through [`VectorSlab::get`] and
//! [`VectorSlab::iter`].

use std::collections::HashMap;

use serde::de::{MapAccess, Visitor};
use serde::{Deserialize, Deserializer, Serialize, Serializer};
use uuid::Uuid;

/// Accumulator lanes of [`dot`]. 16 independent partial sums let LLVM keep four 4-wide (SSE2)
/// or two 8-wide (AVX) registers busy without a loop-carried dependency on one register.
const LANES: usize = 16;

/// Dot product over the common prefix of `a` and `b`, with 16 lane accumulators.
///
/// Stable Rust, no `unsafe`, no target features: the fixed-width inner loop over
/// `as_chunks` is what the auto-vectorizer turns into packed multiply/adds. The summation
/// order is fixed by this code (lane sums, then a fixed pairwise reduction, then the tail), so
/// the result is deterministic across runs and platforms; it differs from a strictly
/// sequential sum only by float rounding.
#[inline]
pub fn dot(a: &[f32], b: &[f32]) -> f32 {
    let n = a.len().min(b.len());
    let (a, b) = (&a[..n], &b[..n]);
    let mut acc = [0.0f32; LANES];
    let (ca, ra) = a.as_chunks::<LANES>();
    let (cb, rb) = b.as_chunks::<LANES>();
    for (x, y) in ca.iter().zip(cb) {
        for i in 0..LANES {
            acc[i] += x[i] * y[i];
        }
    }
    let mut width = LANES / 2;
    while width > 0 {
        for i in 0..width {
            acc[i] += acc[i + width];
        }
        width /= 2;
    }
    let mut tail = 0.0f32;
    for (x, y) in ra.iter().zip(rb) {
        tail += x * y;
    }
    acc[0] + tail
}

/// L2 norm with the same kernel as [`dot`].
#[inline]
pub fn norm(a: &[f32]) -> f32 {
    dot(a, a).sqrt()
}

/// Similarity metric of the dense lane of a vector-cue recall (a per-store setting).
///
/// * `Cosine` (default, what every store used before the setting existed): the cue and each
///   stored vector are compared after L2 normalisation.
/// * `Dot`: raw inner product. Needs no norm at all, and keeps the vector length as signal;
///   for embedders whose vectors are not unit length (multi-qa-mpnet-base-dot-v1, the M1
///   harness embedder, gives vectors of norm 5 to 7, for example) that ranks differently
///   from cosine.
///
/// The metric applies to CALM recall (see [`crate::calm`]). The legacy blend is calibrated on
/// cosine thresholds and always uses cosine.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum EmbeddingMetric {
    #[default]
    Cosine,
    Dot,
}

impl EmbeddingMetric {
    /// Canonical lower-case name (`"cosine"` or `"dot"`), as persisted and as the SDK spells it.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Cosine => "cosine",
            Self::Dot => "dot",
        }
    }

    /// Case-insensitive; accepts `cosine`/`cos` and `dot`/`dot_product`/`ip`/`inner_product`.
    pub fn parse(s: &str) -> Option<Self> {
        match s.trim().to_ascii_lowercase().as_str() {
            "cosine" | "cos" => Some(Self::Cosine),
            "dot" | "dot_product" | "ip" | "inner_product" => Some(Self::Dot),
            _ => None,
        }
    }
}

impl std::fmt::Display for EmbeddingMetric {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_str())
    }
}

impl std::str::FromStr for EmbeddingMetric {
    type Err = String;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        Self::parse(s).ok_or_else(|| format!("unknown embedding metric {s:?} (cosine | dot)"))
    }
}

/// Similarity of a cue to a stored row under `metric`.
///
/// `Dot` ignores both norms (they are not computed for it). `Cosine` takes the precomputed
/// norms and returns 0 for a zero vector; callers pass `cue_norm > 0`. Rows of a different
/// length than the cue are not comparable: `None`, as is a non-finite result (a malformed
/// stored vector must never reach a ranking).
#[inline]
pub fn similarity(
    metric: EmbeddingMetric,
    cue: &[f32],
    cue_norm: f32,
    row: &[f32],
    row_norm: f32,
) -> Option<f32> {
    if row.len() != cue.len() || cue.is_empty() {
        return None;
    }
    let sim = match metric {
        EmbeddingMetric::Dot => dot(cue, row),
        EmbeddingMetric::Cosine => {
            if row_norm > 0.0 && cue_norm > 0.0 {
                dot(cue, row) / (cue_norm * row_norm)
            } else {
                0.0
            }
        }
    };
    sim.is_finite().then_some(sim)
}

#[derive(Clone, Default)]
pub struct VectorSlab {
    /// Row width; 0 until the first non-empty vector arrives.
    dim: usize,
    data: Vec<f32>,
    norms: Vec<f32>,
    ids: Vec<Uuid>,
    slots: HashMap<Uuid, u32>,
    /// Vectors whose length is not `dim` (including empty ones). Never expected from the
    /// write path, which embeds with one model; kept so nothing is ever silently dropped.
    odd: HashMap<Uuid, Vec<f32>>,
    /// Optional 1-bit sign sketch of every slab row under the store's FLCT5 rotation
    /// (`sketch_words` u64 words per row, parallel to `ids`): the popcount shortlist lane of
    /// [`crate::index::semantic::semantic_top_k`]. Derived from the rows, never serialised,
    /// and only switched on for stores large enough to benefit.
    sketch_seed: Option<u64>,
    sketch_words: usize,
    sketches: Vec<u64>,
}

impl VectorSlab {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn len(&self) -> usize {
        self.ids.len() + self.odd.len()
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// Row width of the slab (0 while empty).
    pub fn dim(&self) -> usize {
        self.dim
    }

    pub fn contains_key(&self, id: &Uuid) -> bool {
        self.slots.contains_key(id) || self.odd.contains_key(id)
    }

    pub fn get(&self, id: &Uuid) -> Option<&[f32]> {
        if let Some(&slot) = self.slots.get(id) {
            return Some(self.row(slot as usize));
        }
        self.odd.get(id).map(Vec::as_slice)
    }

    /// The stored vector and its precomputed L2 norm (see [`norm`]).
    pub fn get_with_norm(&self, id: &Uuid) -> Option<(&[f32], f32)> {
        if let Some(&slot) = self.slots.get(id) {
            let slot = slot as usize;
            return Some((self.row(slot), self.norms[slot]));
        }
        self.odd.get(id).map(|v| (v.as_slice(), norm(v)))
    }

    #[inline]
    fn row(&self, slot: usize) -> &[f32] {
        &self.data[slot * self.dim..(slot + 1) * self.dim]
    }

    /// Insert or replace the vector for `id`.
    pub fn insert(&mut self, id: Uuid, vector: Vec<f32>) {
        if self.dim == 0 && !vector.is_empty() && self.ids.is_empty() {
            self.dim = vector.len();
        }
        if vector.len() != self.dim || vector.is_empty() {
            self.remove_slot(&id);
            self.odd.insert(id, vector);
            return;
        }
        self.odd.remove(&id);
        let n = norm(&vector);
        let sketch = self
            .sketch_seed
            .map(|seed| crate::flp::vq::sign_words(&vector, seed));
        if let Some(&slot) = self.slots.get(&id) {
            let slot = slot as usize;
            self.data[slot * self.dim..(slot + 1) * self.dim].copy_from_slice(&vector);
            self.norms[slot] = n;
            if let Some(words) = sketch {
                let w = self.sketch_words;
                self.sketches[slot * w..(slot + 1) * w].copy_from_slice(&words);
            }
            return;
        }
        let slot = self.ids.len();
        self.data.extend_from_slice(&vector);
        self.norms.push(n);
        self.ids.push(id);
        self.slots.insert(id, slot as u32);
        if let Some(words) = sketch {
            self.sketch_words = words.len();
            self.sketches.extend_from_slice(&words);
        }
    }

    /// Keep a sign sketch of every slab row under `seed` from now on (computes the missing
    /// ones). A different seed recomputes them all.
    pub fn enable_sketches(&mut self, seed: u64) {
        if self.sketch_seed == Some(seed) {
            return;
        }
        self.sketch_seed = Some(seed);
        self.sketches.clear();
        self.sketch_words = crate::flp::vq::padded_dim(self.dim.max(1)) / 64;
        for slot in 0..self.ids.len() {
            let words = crate::flp::vq::sign_words(self.row(slot), seed);
            self.sketches.extend_from_slice(&words);
        }
    }

    /// The sketch seed and the row-major sketch words, when sketches are on.
    pub fn sketches(&self) -> Option<(u64, usize, &[u64])> {
        let seed = self.sketch_seed?;
        (self.sketches.len() == self.ids.len() * self.sketch_words).then_some((
            seed,
            self.sketch_words,
            self.sketches.as_slice(),
        ))
    }

    /// Row `slot` as `(id, row, norm)`.
    pub fn row_at(&self, slot: usize) -> (&Uuid, &[f32], f32) {
        (&self.ids[slot], self.row(slot), self.norms[slot])
    }

    pub fn remove(&mut self, id: &Uuid) -> Option<Vec<f32>> {
        if let Some(v) = self.remove_slot(id) {
            return Some(v);
        }
        self.odd.remove(id)
    }

    /// Swap-remove `id`'s row: the last row moves into the hole, so the slab stays dense.
    fn remove_slot(&mut self, id: &Uuid) -> Option<Vec<f32>> {
        let slot = self.slots.remove(id)? as usize;
        let dim = self.dim;
        let removed = self.row(slot).to_vec();
        let last = self.ids.len() - 1;
        let w = self.sketch_words;
        let sketched = self.sketch_seed.is_some() && self.sketches.len() == self.ids.len() * w;
        if slot != last {
            self.data
                .copy_within(last * dim..(last + 1) * dim, slot * dim);
            self.norms[slot] = self.norms[last];
            let moved = self.ids[last];
            self.ids[slot] = moved;
            self.slots.insert(moved, slot as u32);
            if sketched {
                self.sketches
                    .copy_within(last * w..(last + 1) * w, slot * w);
            }
        }
        self.data.truncate(last * dim);
        self.norms.truncate(last);
        self.ids.truncate(last);
        if sketched {
            self.sketches.truncate(last * w);
        }
        if self.ids.is_empty() && self.odd.is_empty() {
            // Let an emptied field adopt a new dimension, as the old map effectively did.
            self.dim = 0;
        }
        Some(removed)
    }

    /// Every stored vector: slab rows in slot order, then the odd-length side map.
    pub fn iter(&self) -> impl Iterator<Item = (&Uuid, &[f32])> + '_ {
        self.ids
            .iter()
            .enumerate()
            .map(move |(slot, id)| (id, self.row(slot)))
            .chain(self.odd.iter().map(|(id, v)| (id, v.as_slice())))
    }

    /// Slab rows as `(id, row, norm)`, in slot order — the fast lane for exact scans.
    pub fn rows(&self) -> impl Iterator<Item = (&Uuid, &[f32], f32)> + '_ {
        self.ids
            .iter()
            .enumerate()
            .map(move |(slot, id)| (id, self.row(slot), self.norms[slot]))
    }

    /// Vectors outside the slab (length != [`Self::dim`]).
    pub fn odd_rows(&self) -> impl Iterator<Item = (&Uuid, &[f32])> + '_ {
        self.odd.iter().map(|(id, v)| (id, v.as_slice()))
    }

    /// Keep only the entries for which `keep` returns true.
    pub fn retain(&mut self, mut keep: impl FnMut(&Uuid, &[f32]) -> bool) {
        let doomed: Vec<Uuid> = self
            .iter()
            .filter(|(id, v)| !keep(id, v))
            .map(|(id, _)| *id)
            .collect();
        for id in doomed {
            self.remove(&id);
        }
    }

    pub fn clear(&mut self) {
        *self = Self::default();
    }
}

impl std::fmt::Debug for VectorSlab {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_map().entries(self.iter()).finish()
    }
}

/// Map semantics, like the `HashMap` it replaces: same ids with equal vectors.
impl PartialEq for VectorSlab {
    fn eq(&self, other: &Self) -> bool {
        self.len() == other.len() && self.iter().all(|(id, v)| other.get(id) == Some(v))
    }
}

impl FromIterator<(Uuid, Vec<f32>)> for VectorSlab {
    fn from_iter<I: IntoIterator<Item = (Uuid, Vec<f32>)>>(iter: I) -> Self {
        let mut slab = Self::new();
        for (id, v) in iter {
            slab.insert(id, v);
        }
        slab
    }
}

impl Serialize for VectorSlab {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.collect_map(self.iter())
    }
}

impl<'de> Deserialize<'de> for VectorSlab {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct SlabVisitor;
        impl<'de> Visitor<'de> for SlabVisitor {
            type Value = VectorSlab;
            fn expecting(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
                f.write_str("a map of engram id to vector")
            }
            fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<VectorSlab, A::Error> {
                let mut slab = VectorSlab::new();
                if let Some(n) = map.size_hint() {
                    slab.ids.reserve(n);
                    slab.norms.reserve(n);
                    slab.slots.reserve(n);
                }
                while let Some((id, v)) = map.next_entry::<Uuid, Vec<f32>>()? {
                    if slab.dim == 0 && !v.is_empty() && slab.ids.is_empty() {
                        slab.data.reserve(v.len() * slab.ids.capacity());
                    }
                    slab.insert(id, v);
                }
                Ok(slab)
            }
        }
        deserializer.deserialize_map(SlabVisitor)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn seq_dot(a: &[f32], b: &[f32]) -> f32 {
        a.iter().zip(b).map(|(x, y)| x * y).sum()
    }

    #[test]
    fn dot_matches_sequential_within_rounding() {
        for n in [0usize, 1, 3, 15, 16, 17, 31, 64, 384, 768, 1000] {
            let a: Vec<f32> = (0..n)
                .map(|i| ((i * 37 % 101) as f32 - 50.0) / 50.0)
                .collect();
            let b: Vec<f32> = (0..n)
                .map(|i| ((i * 53 % 97) as f32 - 48.0) / 48.0)
                .collect();
            let (x, y) = (dot(&a, &b), seq_dot(&a, &b));
            assert!((x - y).abs() <= 1e-4 * (1.0 + y.abs()), "n={n}: {x} vs {y}");
        }
        assert_eq!(
            dot(&[1.0, 2.0, 3.0], &[4.0, 5.0]),
            14.0,
            "common prefix only"
        );
    }

    /// `miri_` prefix: runs in the CI Miri job (pure Rust, no FFI).
    #[test]
    fn miri_slab_swap_remove_keeps_every_other_row_addressable() {
        let mut slab = VectorSlab::new();
        let ids: Vec<Uuid> = (1..=5u128).map(Uuid::from_u128).collect();
        for (i, id) in ids.iter().enumerate() {
            slab.insert(*id, vec![i as f32, 1.0, 2.0]);
        }
        assert_eq!(slab.remove(&ids[1]), Some(vec![1.0, 1.0, 2.0]));
        assert_eq!(slab.remove(&ids[1]), None);
        assert_eq!(slab.len(), 4);
        for (i, id) in ids.iter().enumerate() {
            if i == 1 {
                assert!(!slab.contains_key(id));
                continue;
            }
            assert_eq!(slab.get(id), Some(&[i as f32, 1.0, 2.0][..]));
            let (_, n) = slab.get_with_norm(id).unwrap();
            assert!((n - norm(&[i as f32, 1.0, 2.0])).abs() < 1e-6);
        }
        slab.insert(ids[0], vec![9.0, 9.0, 9.0]);
        assert_eq!(slab.get(&ids[0]), Some(&[9.0, 9.0, 9.0][..]));
        assert_eq!(slab.len(), 4);
    }

    #[test]
    fn miri_slab_odd_lengths_are_kept_verbatim() {
        let mut slab = VectorSlab::new();
        slab.insert(Uuid::from_u128(1), vec![1.0, 0.0]);
        slab.insert(Uuid::from_u128(2), vec![1.0, 0.0, 0.0]);
        slab.insert(Uuid::from_u128(3), vec![]);
        assert_eq!(slab.dim(), 2);
        assert_eq!(slab.len(), 3);
        assert_eq!(slab.get(&Uuid::from_u128(2)), Some(&[1.0, 0.0, 0.0][..]));
        assert_eq!(slab.get(&Uuid::from_u128(3)), Some(&[][..]));
        // Moving an id between the slab and the side map never duplicates it.
        slab.insert(Uuid::from_u128(1), vec![1.0]);
        slab.insert(Uuid::from_u128(2), vec![0.0, 1.0]);
        assert_eq!(slab.len(), 3);
        assert_eq!(slab.get(&Uuid::from_u128(1)), Some(&[1.0][..]));
        assert_eq!(slab.get(&Uuid::from_u128(2)), Some(&[0.0, 1.0][..]));
    }

    /// Sign sketches move with their rows when a removal swaps the last row into the hole.
    #[test]
    fn miri_slab_sketches_follow_swap_remove() {
        let seed = 0x5EED;
        let row =
            |i: u128| -> Vec<f32> { (0..64).map(|j| ((i * 31 + j) % 7) as f32 - 3.0).collect() };
        let mut slab = VectorSlab::new();
        slab.insert(Uuid::from_u128(1), row(1));
        slab.enable_sketches(seed);
        for i in 2..=5u128 {
            slab.insert(Uuid::from_u128(i), row(i));
        }
        slab.remove(&Uuid::from_u128(2));
        let (s, words, sketches) = slab.sketches().unwrap();
        assert_eq!((s, words, sketches.len()), (seed, 1, 4));
        for slot in 0..slab.len() {
            let (id, r, _) = slab.row_at(slot);
            assert_eq!(r, row(id.as_u128()).as_slice());
            assert_eq!(
                &sketches[slot..slot + 1],
                crate::flp::vq::sign_words(r, seed).as_slice()
            );
        }
    }

    /// The slab must stay byte-compatible with the `HashMap<Uuid, Vec<f32>>` it replaced,
    /// in both directions, or every existing `semantic.seg` and v3 snapshot stops loading.
    #[test]
    fn bincode_layout_is_the_old_hashmap_layout() {
        let mut map: HashMap<Uuid, Vec<f32>> = HashMap::new();
        for i in 0..20u128 {
            map.insert(Uuid::from_u128(i * 7919), vec![i as f32, -1.5, 0.25, 3.0]);
        }
        map.insert(Uuid::from_u128(999), vec![1.0]);
        let old_bytes = bincode::serialize(&map).unwrap();
        let slab: VectorSlab = bincode::deserialize(&old_bytes).unwrap();
        assert_eq!(slab.len(), map.len());
        for (id, v) in &map {
            assert_eq!(slab.get(id), Some(v.as_slice()));
        }
        let back: HashMap<Uuid, Vec<f32>> =
            bincode::deserialize(&bincode::serialize(&slab).unwrap()).unwrap();
        assert_eq!(back, map);
    }
}
