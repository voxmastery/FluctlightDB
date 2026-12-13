//! Semantic top-k index — cosine similarity seeds without full brain scan.

use uuid::Uuid;

use crate::semantic::SemanticField;
use crate::vector_slab::{dot, norm, similarity, EmbeddingMetric};

/// Similarity floor — below this a candidate is not worth seeding into recall.
const MIN_SIM: f32 = 0.05;

/// Cosine of `a` (norm `a_norm > 0`, precomputed) against `b` (norm `b_norm`, precomputed);
/// 0 on a length mismatch or a zero `b` — the contract the scalar version had.
#[inline]
fn cosine_with_norms(a: &[f32], a_norm: f32, b: &[f32], b_norm: f32) -> f32 {
    if b.len() != a.len() {
        return 0.0;
    }
    if b_norm > 0.0 {
        dot(a, b) / (a_norm * b_norm)
    } else {
        0.0
    }
}

/// Top-k engram ids by cosine similarity to `cue_vector`, **returned in rank order**
/// (most similar first).
///
/// History: this used a `BinaryHeap` as if it were a min-heap. `BinaryHeap::peek()`
/// returns the *greatest* element, so the eviction branch popped the best candidate
/// on every improvement and the function returned the k *worst* matches above the
/// floor. It then sorted the survivors by `id.to_string()`, discarding the ranking
/// it had just computed — so even a correct heap would have handed `hybrid_candidates`
/// an arbitrarily ordered set. Both are fixed here; rank order is now part of the
/// contract, because callers truncate to a cap and must drop the *weakest* candidates.
pub fn semantic_top_k(semantic: &SemanticField, cue_vector: &[f32], k: usize) -> Vec<Uuid> {
    let slab = &semantic.engram_vectors;
    let min = crate::flp::vq::shortlist_min();
    let shortlist = (min > 0 && slab.len() >= min && k > 0)
        .then(|| (k * crate::flp::vq::SHORTLIST_FACTOR).max(crate::flp::vq::SHORTLIST_FLOOR));
    semantic_top_k_with(semantic, cue_vector, k, shortlist)
}

/// [`semantic_top_k`] with an explicit lane: `None` scans every row exactly; `Some(s)` (when
/// the slab keeps sign sketches) ranks rows by Hamming distance between their 1-bit sketch
/// and the cue's, then rescores the `s` nearest with the exact cosine. Same contract either
/// way: rank order, ties on id, the `MIN_SIM` floor, odd-length rows scanned exactly.
pub fn semantic_top_k_with(
    semantic: &SemanticField,
    cue_vector: &[f32],
    k: usize,
    shortlist: Option<usize>,
) -> Vec<Uuid> {
    if cue_vector.is_empty() || k == 0 {
        return Vec::new();
    }
    let slab = &semantic.engram_vectors;
    if let (Some(s), Some((seed, words, sketches))) = (shortlist, slab.sketches()) {
        if slab.dim() == cue_vector.len() && words > 0 && s < sketches.len() / words {
            return shortlist_top_k(semantic, cue_vector, k, s, seed, words, sketches);
        }
    }
    exact_top_k(semantic, cue_vector, k)
}

fn shortlist_top_k(
    semantic: &SemanticField,
    cue_vector: &[f32],
    k: usize,
    s: usize,
    seed: u64,
    words: usize,
    sketches: &[u64],
) -> Vec<Uuid> {
    let cue_norm = norm(cue_vector);
    if cue_norm <= 0.0 {
        return Vec::new();
    }
    let slab = &semantic.engram_vectors;
    let cue_sketch = crate::flp::vq::sign_words(cue_vector, seed);
    let rows = sketches.len() / words;
    let mut dist: Vec<(u32, u32)> = Vec::with_capacity(rows);
    for (slot, row) in sketches.chunks_exact(words).enumerate() {
        let mut d = 0u32;
        for (a, b) in row.iter().zip(&cue_sketch) {
            d += (a ^ b).count_ones();
        }
        dist.push((d, slot as u32));
    }
    if dist.len() > s {
        dist.select_nth_unstable(s - 1);
        dist.truncate(s);
    }
    let mut scored: Vec<(f32, Uuid)> = Vec::with_capacity(dist.len());
    for &(_, slot) in &dist {
        let (id, row, row_norm) = slab.row_at(slot as usize);
        let sim = cosine_with_norms(cue_vector, cue_norm, row, row_norm);
        if sim >= MIN_SIM {
            scored.push((sim, *id));
        }
    }
    for (id, row) in slab.odd_rows() {
        let sim = cosine_with_norms(cue_vector, cue_norm, row, norm(row));
        if sim >= MIN_SIM {
            scored.push((sim, *id));
        }
    }
    rank(scored, k)
}

fn rank(mut scored: Vec<(f32, Uuid)>, k: usize) -> Vec<Uuid> {
    let by_rank =
        |a: &(f32, Uuid), b: &(f32, Uuid)| b.0.total_cmp(&a.0).then_with(|| a.1.cmp(&b.1));
    if scored.len() > k {
        scored.select_nth_unstable_by(k - 1, by_rank);
        scored.truncate(k);
    }
    scored.sort_by(by_rank);
    scored.into_iter().map(|(_, id)| id).collect()
}

fn exact_top_k(semantic: &SemanticField, cue_vector: &[f32], k: usize) -> Vec<Uuid> {
    // This is the exact semantic candidate lane for slabs below the sketch-shortlist size,
    // so it runs once per vector recall: the cue norm is computed once, and each stored
    // vector is read in a single pass (dot and norm together).
    //
    // The vectors live in one contiguous slab with their norms precomputed at insert, so a
    // scan is one streaming pass of the 16-lane dot kernel over `n * dim` floats — no
    // per-row pointer chase into a separate heap allocation, no per-row norm.
    let cue_norm = norm(cue_vector);
    if cue_norm <= 0.0 {
        return Vec::new();
    }
    let slab = &semantic.engram_vectors;
    let mut scored: Vec<(f32, Uuid)> = Vec::new();
    if slab.dim() == cue_vector.len() {
        for (id, row, row_norm) in slab.rows() {
            let sim = cosine_with_norms(cue_vector, cue_norm, row, row_norm);
            if sim >= MIN_SIM {
                scored.push((sim, *id));
            }
        }
    }
    for (id, row) in slab.odd_rows() {
        let sim = cosine_with_norms(cue_vector, cue_norm, row, norm(row));
        if sim >= MIN_SIM {
            scored.push((sim, *id));
        }
    }
    // `total_cmp` rather than `partial_cmp(..).unwrap_or(Equal)`: a NaN similarity from a
    // malformed stored vector previously made the ordering non-transitive, which can panic
    // `sort_by` on a strict-weak-ordering violation. Ties break on id for determinism.
    let by_rank =
        |a: &(f32, Uuid), b: &(f32, Uuid)| b.0.total_cmp(&a.0).then_with(|| a.1.cmp(&b.1));
    if scored.len() > k {
        // Partition so the k best come first, then order only those.
        scored.select_nth_unstable_by(k - 1, by_rank);
        scored.truncate(k);
    }
    scored.sort_by(by_rank);
    scored.into_iter().map(|(_, id)| id).collect()
}

/// Top-`k` engrams as `(id, similarity)` under `metric`, best first (ties on id), with no
/// similarity floor. This is the dense lane of CALM recall on stores above the exact-scan
/// size ([`crate::flp::vq::shortlist_min`]): the same lanes as [`semantic_top_k`] (sign-sketch
/// shortlist when the slab keeps sketches, exact scan otherwise) but rescored with `metric`.
/// The sketch shortlist is angular, so under [`EmbeddingMetric::Dot`] it is an approximation
/// of the exact dot-product top-k (rows are rescored exactly; only the shortlist is angular).
pub fn semantic_top_k_scored(
    semantic: &SemanticField,
    cue_vector: &[f32],
    k: usize,
    metric: EmbeddingMetric,
) -> Vec<(Uuid, f32)> {
    if cue_vector.is_empty() || k == 0 {
        return Vec::new();
    }
    let cue_norm = match metric {
        EmbeddingMetric::Cosine => norm(cue_vector),
        EmbeddingMetric::Dot => 0.0,
    };
    let slab = &semantic.engram_vectors;
    let mut scored: Vec<(f32, Uuid)> = Vec::new();
    let min = crate::flp::vq::shortlist_min();
    let shortlist = (min > 0 && slab.len() >= min)
        .then(|| (k * crate::flp::vq::SHORTLIST_FACTOR).max(crate::flp::vq::SHORTLIST_FLOOR));
    let mut done = false;
    if let (Some(s), Some((seed, words, sketches))) = (shortlist, slab.sketches()) {
        if slab.dim() == cue_vector.len() && words > 0 && s < sketches.len() / words {
            let cue_sketch = crate::flp::vq::sign_words(cue_vector, seed);
            let mut dist: Vec<(u32, u32)> = sketches
                .chunks_exact(words)
                .enumerate()
                .map(|(slot, row)| {
                    let d: u32 = row
                        .iter()
                        .zip(&cue_sketch)
                        .map(|(a, b)| (a ^ b).count_ones())
                        .sum();
                    (d, slot as u32)
                })
                .collect();
            dist.select_nth_unstable(s - 1);
            dist.truncate(s);
            for &(_, slot) in &dist {
                let (id, row, row_norm) = slab.row_at(slot as usize);
                if let Some(sim) = similarity(metric, cue_vector, cue_norm, row, row_norm) {
                    scored.push((sim, *id));
                }
            }
            done = true;
        }
    }
    if !done {
        for (id, row, row_norm) in slab.rows() {
            if let Some(sim) = similarity(metric, cue_vector, cue_norm, row, row_norm) {
                scored.push((sim, *id));
            }
        }
    }
    for (id, row) in slab.odd_rows() {
        if let Some(sim) = similarity(metric, cue_vector, cue_norm, row, norm(row)) {
            scored.push((sim, *id));
        }
    }
    let by_rank =
        |a: &(f32, Uuid), b: &(f32, Uuid)| b.0.total_cmp(&a.0).then_with(|| a.1.cmp(&b.1));
    if scored.len() > k {
        scored.select_nth_unstable_by(k - 1, by_rank);
        scored.truncate(k);
    }
    scored.sort_by(by_rank);
    scored.into_iter().map(|(s, id)| (id, s)).collect()
}

pub fn semantic_similarities_for(
    semantic: &SemanticField,
    cue_vector: &[f32],
    ids: &[Uuid],
) -> std::collections::HashMap<Uuid, f32> {
    let mut out = std::collections::HashMap::new();
    if cue_vector.is_empty() {
        return out;
    }
    let cue_norm = norm(cue_vector);
    if cue_norm <= 0.0 {
        return out;
    }
    for id in ids {
        if let Some((stored, stored_norm)) = semantic.engram_vectors.get_with_norm(id) {
            let sim = cosine_with_norms(cue_vector, cue_norm, stored, stored_norm);
            if sim > 0.05 {
                out.insert(*id, sim);
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::semantic::SemanticField;

    /// Ten unit vectors whose cosine against the cue rises with `i`, so the true top-3
    /// is unambiguously [9, 8, 7].
    fn ascending_field() -> (SemanticField, Vec<Uuid>) {
        let mut sf = SemanticField::default();
        let mut ids = Vec::new();
        for i in 0..10u32 {
            let c = 0.10 + 0.08 * i as f32;
            let id = Uuid::from_u128(i as u128 + 1);
            sf.engram_vectors.insert(id, vec![c, (1.0 - c * c).sqrt()]);
            ids.push(id);
        }
        (sf, ids)
    }

    /// Before the fix this returned the two WORST candidates plus one good one:
    /// the heap filled with ids 0,1,2; `peek()` yielded id2 (the best of the three);
    /// id3 beat it, so the *best* was evicted — and so on, leaving {id0, id1, id9}.
    /// The signature is unchanged, so this fails behaviourally, not by failing to compile.
    #[test]
    fn top_k_returns_highest_cosine_in_rank_order() {
        let (sf, ids) = ascending_field();
        let got = semantic_top_k(&sf, &[1.0, 0.0], 3);
        assert_eq!(
            got,
            vec![ids[9], ids[8], ids[7]],
            "semantic_top_k must return the three most similar engrams, best first"
        );
    }

    #[test]
    fn top_k_is_rank_ordered_not_id_ordered() {
        let (sf, ids) = ascending_field();
        let got = semantic_top_k(&sf, &[1.0, 0.0], 10);
        let mut by_rank = got.clone();
        by_rank.sort_by_key(|id| std::cmp::Reverse(ids.iter().position(|x| x == id).unwrap()));
        assert_eq!(got, by_rank, "results must come back strongest-first");
    }

    /// A malformed stored vector must not make the comparator non-transitive.
    #[test]
    fn nan_similarity_does_not_panic_the_sort() {
        let (mut sf, _) = ascending_field();
        sf.engram_vectors
            .insert(Uuid::from_u128(999), vec![f32::NAN, f32::NAN]);
        let _ = semantic_top_k(&sf, &[1.0, 0.0], 5);
    }

    #[test]
    fn below_floor_candidates_are_dropped() {
        let mut sf = SemanticField::default();
        sf.engram_vectors.insert(Uuid::from_u128(1), vec![0.0, 1.0]); // orthogonal -> sim 0
        assert!(semantic_top_k(&sf, &[1.0, 0.0], 4).is_empty());
    }
}
