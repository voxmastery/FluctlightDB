//! Progressive bit-plane engram vector code (the FLCT5 vector lane).
//!
//! A vector `x` is stored as its exact L2 norm plus a `b`-bit code of its direction:
//!
//! 1. **Rotate.** `x / |x|` is zero-padded to `p = ceil(d / 64) * 64` and pushed through a
//!    per-store seeded rotation: `ROUNDS` times (random sign flip, block-wise normalised fast
//!    Walsh-Hadamard transform, random permutation). It is orthonormal, costs
//!    `O(p log p)`, needs no trained codebook, and spreads every input coordinate over all
//!    outputs so each rotated coordinate is close to `N(0, 1/p)`.
//! 2. **Quantise.** One symmetric uniform `b`-bit scalar quantiser per vector (`2^b` levels
//!    at `(k - (2^b - 1) / 2) * step`); the step is picked per vector to maximise the cosine
//!    between the rotated direction and its reconstruction. Only the integer levels are kept:
//!    the step cancels when the reconstruction is renormalised, so it is not stored.
//! 3. **Bit-planes.** The `b` bits of every level are stored as `b` planes of `p` bits, most
//!    significant first. Plane 0 is the sign of the rotated coordinate, so the first `p / 8`
//!    bytes of a code are a 1-bit sketch (XOR + popcount Hamming shortlist), and any prefix
//!    of `m` planes decodes as an `m`-bit quantiser of the same vector. Precision can be
//!    trimmed later by dropping trailing planes, without re-encoding.
//!
//! `fidelity` is the cosine between the rotated direction and its `b`-bit reconstruction
//! (a RaBitQ-style correction scalar: an inner product read off the code, divided by
//! `fidelity`, is an unbiased estimate of the true one).
//!
//! The codec is deterministic: the same input and seed give the same bytes on every platform
//! (fixed-order f32 arithmetic, no FMA contraction), and decoding is a pure function of the
//! code. A brain stores the *decoded* vector at ingest, so what it recalls with before a
//! checkpoint is bit-identical to what it recalls with after reopening.

use std::collections::HashMap;
use std::sync::{Arc, Mutex, OnceLock};

use uuid::Uuid;

/// Rotation rounds. Two rounds of (sign flip, block FWHT, permutation) mix 768-d inputs
/// across all three 256-wide blocks.
const ROUNDS: usize = 2;
/// Vectors shorter than this keep exact f32 (toy dimensions gain nothing and lose meaning).
pub const MIN_CODED_DIM: usize = 64;
/// Default bits per rotated coordinate for new vectors (see the Step 2 ablation).
pub const DEFAULT_BITS: u8 = 8;
const SEED_DOMAIN: u64 = 0x464C_4354_3556_5131; // "FLCT5VQ1"
/// Step search for the scalar quantizer: `COARSE_GRID` gains over [GAIN_MIN, GAIN_MAX] x
/// sigma (steps are gain x `sigma / (2^b / 4)`), then `FINE_GRID` gains inside one coarse
/// interval either side of the best.
const COARSE_GRID: usize = 12;
const FINE_GRID: usize = 8;
const GAIN_MIN: f32 = 0.15;
const GAIN_MAX: f32 = 2.5;

#[inline]
fn splitmix64(mut z: u64) -> u64 {
    z = z.wrapping_add(0x9E37_79B9_7F4A_7C15);
    z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
    z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
    z ^ (z >> 31)
}

/// The per-store rotation seed: a pure function of the brain's life id.
pub fn seed_for_life(life_id: Uuid) -> u64 {
    let (hi, lo) = life_id.as_u64_pair();
    splitmix64(splitmix64(SEED_DOMAIN ^ hi) ^ lo)
}

/// Padded width for an input dimension.
pub fn padded_dim(d: usize) -> usize {
    d.div_ceil(64) * 64
}

const SIGN_BIT: u32 = 0x8000_0000;

pub struct Rotation {
    p: usize,
    block: usize,
    /// Per round, `0x8000_0000` where the coordinate is negated, else 0 (XOR on the bits
    /// is exactly `-v`).
    signs: Vec<Vec<u32>>,
    perms: Vec<Vec<u32>>,
}

impl Rotation {
    fn new(seed: u64, p: usize) -> Self {
        debug_assert!(p > 0 && p.is_multiple_of(64));
        let block = 1usize << p.trailing_zeros();
        let mut state = seed;
        let mut next = || {
            state = splitmix64(state);
            state
        };
        let mut signs = Vec::with_capacity(ROUNDS);
        let mut perms = Vec::with_capacity(ROUNDS);
        for _ in 0..ROUNDS {
            let mut s = Vec::with_capacity(p);
            while s.len() < p {
                let bits = next();
                for j in 0..64 {
                    if s.len() < p {
                        s.push(((bits >> j) & 1) as u32 * SIGN_BIT);
                    }
                }
            }
            let mut perm: Vec<u32> = (0..p as u32).collect();
            for i in (1..p).rev() {
                let j = (next() % (i as u64 + 1)) as usize;
                perm.swap(i, j);
            }
            signs.push(s);
            perms.push(perm);
        }
        Self {
            p,
            block,
            signs,
            perms,
        }
    }

    /// Shared, cached rotation for `(seed, p)`.
    pub fn get(seed: u64, p: usize) -> Arc<Rotation> {
        type Cache = Mutex<HashMap<(u64, usize), Arc<Rotation>>>;
        static CACHE: OnceLock<Cache> = OnceLock::new();
        let cache = CACHE.get_or_init(|| Mutex::new(HashMap::new()));
        let mut guard = cache.lock().unwrap_or_else(|e| e.into_inner());
        if guard.len() > 64 {
            guard.clear();
        }
        guard
            .entry((seed, p))
            .or_insert_with(|| Arc::new(Rotation::new(seed, p)))
            .clone()
    }

    /// Unnormalised Walsh-Hadamard butterflies on each `block`, then the `1/sqrt(block)`
    /// scale. Each stage pairs the two halves of every `2h` run, so the inner loop is a
    /// straight zip the compiler vectorises.
    fn fwht_blocks(&self, y: &mut [f32]) {
        let scale = 1.0 / (self.block as f32).sqrt();
        for blk in y.chunks_exact_mut(self.block) {
            let mut h = 1;
            while h < blk.len() {
                for run in blk.chunks_exact_mut(h * 2) {
                    let (lo, hi) = run.split_at_mut(h);
                    for (x, y) in lo.iter_mut().zip(hi.iter_mut()) {
                        let (a, b) = (*x, *y);
                        *x = a + b;
                        *y = a - b;
                    }
                }
                h *= 2;
            }
            for v in blk.iter_mut() {
                *v *= scale;
            }
        }
    }

    fn flip_signs(&self, y: &mut [f32], r: usize) {
        for (v, &m) in y.iter_mut().zip(&self.signs[r]) {
            *v = f32::from_bits(v.to_bits() ^ m);
        }
    }

    /// Rotate `x` (length `<= p`, zero-padded) into the code domain.
    pub fn forward(&self, x: &[f32]) -> Vec<f32> {
        let mut y = vec![0.0f32; self.p];
        y[..x.len()].copy_from_slice(x);
        let mut tmp = vec![0.0f32; self.p];
        for r in 0..ROUNDS {
            self.flip_signs(&mut y, r);
            self.fwht_blocks(&mut y);
            for (i, &src) in self.perms[r].iter().enumerate() {
                tmp[i] = y[src as usize];
            }
            std::mem::swap(&mut y, &mut tmp);
        }
        y
    }

    /// Inverse of [`Self::forward`], truncated to the first `d` coordinates.
    pub fn inverse(&self, y: &[f32], d: usize) -> Vec<f32> {
        let mut x = y.to_vec();
        let mut tmp = vec![0.0f32; self.p];
        for r in (0..ROUNDS).rev() {
            for (i, &src) in self.perms[r].iter().enumerate() {
                tmp[src as usize] = x[i];
            }
            std::mem::swap(&mut x, &mut tmp);
            self.fwht_blocks(&mut x);
            self.flip_signs(&mut x, r);
        }
        x.truncate(d);
        x
    }
}

/// One coded vector. `planes` holds `bits` planes of `padded_dim(dim)` bits each, most
/// significant plane first, bit `i` of a plane at `byte i / 8, bit i % 8`.
#[derive(Debug, Clone, PartialEq)]
pub struct VectorCode {
    pub dim: u32,
    pub bits: u8,
    pub norm: f32,
    pub fidelity: f32,
    pub planes: Vec<u8>,
}

impl VectorCode {
    pub fn plane_bytes(&self) -> usize {
        padded_dim(self.dim as usize) / 8
    }

    /// The 1-bit sign sketch (plane 0).
    pub fn sign_plane(&self) -> &[u8] {
        &self.planes[..self.plane_bytes()]
    }

    /// Integer level of every rotated coordinate using the first `m` planes (plane 0 is the
    /// most significant bit). Unpacks a byte of each plane per 8 coordinates.
    fn levels(&self, m: u8) -> Vec<u32> {
        let pb = self.plane_bytes();
        let mut k = vec![0u32; pb * 8];
        for plane in self.planes.chunks_exact(pb).take(m as usize) {
            for (ks, &byte) in k.as_chunks_mut::<8>().0.iter_mut().zip(plane) {
                for (bit, ki) in ks.iter_mut().enumerate() {
                    *ki = (*ki << 1) | u32::from((byte >> bit) & 1);
                }
            }
        }
        k
    }

    /// Decode with all planes.
    pub fn decode(&self, seed: u64) -> Vec<f32> {
        self.decode_planes(seed, self.bits)
    }

    /// Decode with only the first `m` planes (an `m`-bit view of the same vector).
    pub fn decode_planes(&self, seed: u64, m: u8) -> Vec<f32> {
        let d = self.dim as usize;
        let p = padded_dim(d);
        let m = m.clamp(1, self.bits);
        let centre = ((1u32 << m) - 1) as f32 / 2.0;
        debug_assert_eq!(p, self.plane_bytes() * 8);
        let mut v: Vec<f32> = self
            .levels(m)
            .into_iter()
            .map(|k| k as f32 - centre)
            .collect();
        let n = crate::vector_slab::norm(&v);
        if n > 0.0 {
            for x in &mut v {
                *x /= n;
            }
        }
        let rot = Rotation::get(seed, p);
        let mut out = rot.inverse(&v, d);
        for x in &mut out {
            *x *= self.norm;
        }
        out
    }

    /// Drop trailing planes, keeping `m` bits per coordinate (consolidation-tiered precision).
    pub fn truncated(&self, m: u8) -> VectorCode {
        let m = m.clamp(1, self.bits);
        let mut out = self.clone();
        out.bits = m;
        out.planes.truncate(m as usize * self.plane_bytes());
        out
    }
}

/// `floor(ri / step + half)` clamped to `[0, top]`. Clamping first makes the value
/// non-negative, where truncation is floor: same result as floor-then-clamp for an integer
/// `top`, but it compiles to a vector convert instead of a libm call per coordinate.
#[inline]
fn level_of(ri: f32, inv: f32, half: f32, top: f32) -> f32 {
    ((ri * inv + half).clamp(0.0, top) as i32) as f32
}

/// Cosine between `r` and its quantization at `step` (levels centred on zero). Eight
/// independent accumulators so the loop vectorizes.
fn quantized_cosine(r: &[f32], step: f32, levels: u32) -> f32 {
    if step.is_nan() || step <= 0.0 {
        return -2.0;
    }
    let inv = 1.0 / step;
    let half = levels as f32 / 2.0;
    let top = (levels - 1) as f32;
    let centre = top / 2.0;
    let mut dot = [0.0f32; 8];
    let mut vv = [0.0f32; 8];
    let (chunks, tail) = r.as_chunks::<8>();
    for c in chunks {
        for j in 0..8 {
            let v = level_of(c[j], inv, half, top) - centre;
            dot[j] += c[j] * v;
            vv[j] += v * v;
        }
    }
    for &ri in tail {
        let v = level_of(ri, inv, half, top) - centre;
        dot[0] += ri * v;
        vv[0] += v * v;
    }
    let (d, n): (f32, f32) = (dot.iter().sum(), vv.iter().sum());
    if n > 0.0 {
        d / n.sqrt()
    } else {
        -1.0
    }
}

/// Encode `x` with `bits` bits per rotated coordinate. `None` for vectors the codec does not
/// take (too short, zero, or non-finite); those stay exact.
pub fn encode(x: &[f32], seed: u64, bits: u8) -> Option<VectorCode> {
    let d = x.len();
    if !(1..=8).contains(&bits) || d < MIN_CODED_DIM || d > u32::MAX as usize {
        return None;
    }
    if x.iter().any(|v| !v.is_finite()) {
        return None;
    }
    let norm = crate::vector_slab::norm(x);
    if !(norm > 0.0 && norm.is_finite()) {
        return None;
    }
    let p = padded_dim(d);
    let unit: Vec<f32> = x.iter().map(|v| v / norm).collect();
    let r = Rotation::get(seed, p).forward(&unit);
    let levels = 1u32 << bits;
    let mut k = vec![0u32; p];
    let fidelity = if bits == 1 {
        for (ki, &ri) in k.iter_mut().zip(&r) {
            *ki = u32::from(ri >= 0.0);
        }
        let dotv: f32 = r.iter().map(|v| v.abs()).sum::<f32>() * 0.5;
        dotv / (0.5 * (p as f32).sqrt())
    } else {
        let sigma = (crate::vector_slab::dot(&r, &r) / p as f32).sqrt();
        // Fit the step: cosine between the rotated unit vector and its quantization, over
        // gains in [GAIN_MIN, GAIN_MAX] x sigma. A coarse grid finds the basin, a finer grid
        // around the best coarse point refines it.
        let gain_step = (GAIN_MAX - GAIN_MIN) / (COARSE_GRID - 1) as f32;
        let mut best = (-2.0f32, f32::NAN);
        for g in 0..COARSE_GRID {
            let gain = GAIN_MIN + gain_step * g as f32;
            let step = sigma * gain / (levels as f32 / 4.0);
            let cos = quantized_cosine(&r, step, levels);
            if cos > best.0 {
                best = (cos, step);
            }
        }
        if best.1.is_finite() {
            let centre_step = best.1;
            let span = sigma * gain_step / (levels as f32 / 4.0);
            for f in 0..FINE_GRID {
                let step =
                    centre_step - span + 2.0 * span * (f + 1) as f32 / (FINE_GRID + 1) as f32;
                let cos = quantized_cosine(&r, step, levels);
                if cos > best.0 {
                    best = (cos, step);
                }
            }
            let inv = 1.0 / best.1;
            let top = (levels - 1) as f32;
            for (ki, &ri) in k.iter_mut().zip(&r) {
                *ki = level_of(ri, inv, levels as f32 / 2.0, top) as u32;
            }
        }
        best.0
    };
    let pb = p / 8;
    let mut planes = vec![0u8; bits as usize * pb];
    for (plane, out) in planes.chunks_exact_mut(pb).enumerate() {
        let shift = bits as usize - 1 - plane;
        for (byte, ks) in out.iter_mut().zip(k.as_chunks::<8>().0) {
            let mut b = 0u8;
            for (bit, &ki) in ks.iter().enumerate() {
                b |= (((ki >> shift) & 1) as u8) << bit;
            }
            *byte = b;
        }
    }
    Some(VectorCode {
        dim: d as u32,
        bits,
        norm,
        fidelity: fidelity.clamp(0.0, 1.0),
        planes,
    })
}

/// Bits per coordinate for new vectors: `FLUCTLIGHT_VECTOR_BITS` (1..=8), or `0` when the
/// vector code is switched off (`FLUCTLIGHT_VECTOR_CODE=off`), which keeps exact f32.
pub fn bits_from_env() -> u8 {
    if let Ok(v) = std::env::var("FLUCTLIGHT_VECTOR_CODE") {
        if matches!(
            v.to_ascii_lowercase().as_str(),
            "off" | "0" | "f32" | "exact"
        ) {
            return 0;
        }
    }
    std::env::var("FLUCTLIGHT_VECTOR_BITS")
        .ok()
        .and_then(|v| v.parse::<u8>().ok())
        .filter(|b| (1..=8).contains(b))
        .unwrap_or(DEFAULT_BITS)
}

/// Codes of the vectors a brain ingested through the vector code, by engram id.
///
/// Runtime state next to the decoded vectors the brain recalls with: the pack writes these
/// bytes instead of re-encoding (re-encoding a decoded vector is not bit-stable), and only
/// when the decoded code still equals the engram's vector.
#[derive(Default, Clone)]
pub struct VectorCodes {
    pub seed: Option<u64>,
    pub bits: u8,
    pub by_engram: HashMap<Uuid, VectorCode>,
}

impl VectorCodes {
    pub fn for_life(life_id: Uuid) -> Self {
        Self {
            seed: Some(seed_for_life(life_id)),
            bits: bits_from_env(),
            by_engram: HashMap::new(),
        }
    }

    /// Replace `vector` by its decoded code; returns the code to keep for the engram.
    pub fn quantize(&self, vector: &mut Vec<f32>) -> Option<VectorCode> {
        let seed = self.seed?;
        if self.bits == 0 {
            return None;
        }
        let code = encode(vector, seed, self.bits)?;
        *vector = code.decode(seed);
        Some(code)
    }
}

/// Hamming distance between two equal-length sign planes.
#[inline]
pub fn hamming(a: &[u8], b: &[u8]) -> u32 {
    let mut d = 0u32;
    let (ca, ra) = a.as_chunks::<8>();
    let (cb, rb) = b.as_chunks::<8>();
    for (x, y) in ca.iter().zip(cb) {
        d += (u64::from_le_bytes(*x) ^ u64::from_le_bytes(*y)).count_ones();
    }
    for (x, y) in ra.iter().zip(rb) {
        d += (x ^ y).count_ones();
    }
    d
}

/// Sign plane of an arbitrary (cue) vector under the same rotation.
pub fn sign_sketch(x: &[f32], seed: u64) -> Vec<u8> {
    let p = padded_dim(x.len());
    let r = Rotation::get(seed, p).forward(x);
    let mut out = vec![0u8; p / 8];
    for (i, &v) in r.iter().enumerate() {
        if v >= 0.0 {
            out[i / 8] |= 1 << (i % 8);
        }
    }
    out
}

/// Sign sketch of `x` as little-endian u64 words (`padded_dim / 64` of them).
pub fn sign_words(x: &[f32], seed: u64) -> Vec<u64> {
    let p = padded_dim(x.len().max(1));
    let r = Rotation::get(seed, p).forward(x);
    let mut out = vec![0u64; p / 64];
    for (i, &v) in r.iter().enumerate() {
        if v >= 0.0 {
            out[i / 64] |= 1 << (i % 64);
        }
    }
    out
}

/// Minimum slab size for the sign-sketch shortlist (`FLUCTLIGHT_SIGN_SHORTLIST_MIN`, 0 = off).
pub fn shortlist_min() -> usize {
    static MIN: OnceLock<usize> = OnceLock::new();
    *MIN.get_or_init(|| {
        std::env::var("FLUCTLIGHT_SIGN_SHORTLIST_MIN")
            .ok()
            .and_then(|v| v.parse().ok())
            .unwrap_or(DEFAULT_SHORTLIST_MIN)
    })
}

/// Slab size from which the exact scan is replaced by sketch shortlist + exact rescore.
pub const DEFAULT_SHORTLIST_MIN: usize = 16_384;
/// Rescored candidates per requested result (and at least [`SHORTLIST_FLOOR`]).
pub const SHORTLIST_FACTOR: usize = 8;
pub const SHORTLIST_FLOOR: usize = 1024;

#[cfg(test)]
mod tests {
    use super::*;

    fn vector(seed: u64, d: usize) -> Vec<f32> {
        let mut s = seed;
        (0..d)
            .map(|_| {
                s = splitmix64(s);
                (s >> 40) as f32 / (1u64 << 24) as f32 - 0.5
            })
            .collect()
    }

    fn cos(a: &[f32], b: &[f32]) -> f32 {
        crate::semantic::cosine_similarity(a, b)
    }

    /// `miri_` prefix: runs in the CI Miri job (pure Rust, no FFI). One small vector through
    /// rotation, quantizer, bit planes and back.
    #[test]
    fn miri_small_code_roundtrip() {
        let x = vector(3, 64);
        let code = encode(&x, 11, 8).unwrap();
        assert_eq!(code.planes.len(), 8 * 64 / 8);
        assert_eq!(code, encode(&x, 11, 8).unwrap());
        let y = code.decode(11);
        assert!(cos(&x, &y) > 0.99, "{}", cos(&x, &y));
        let sign = sign_words(&x, 11);
        assert_eq!(code.sign_plane(), sign[0].to_le_bytes().as_slice());
    }

    /// The per-coordinate bit walk `levels` replaced: the reference it must match.
    fn level_reference(c: &VectorCode, i: usize, m: u8) -> u32 {
        let pb = c.plane_bytes();
        let mut k = 0u32;
        for plane in 0..m as usize {
            let bit = (c.planes[plane * pb + i / 8] >> (i % 8)) & 1;
            k = (k << 1) | u32::from(bit);
        }
        k
    }

    /// `miri_` prefix: runs in the CI Miri job (pure Rust, no FFI).
    #[test]
    fn miri_plane_unpack_matches_bit_walk() {
        for (d, bits) in [(64usize, 8u8), (100, 3), (130, 1)] {
            let code = encode(&vector(d as u64, d), 5, bits).unwrap();
            for m in 1..=bits {
                let k = code.levels(m);
                assert_eq!(k.len(), padded_dim(d));
                for (i, &ki) in k.iter().enumerate() {
                    assert_eq!(ki, level_reference(&code, i, m), "d={d} m={m} i={i}");
                }
            }
        }
    }

    /// The scalar butterfly walk and branchy sign flip `fwht_blocks`/`flip_signs` replaced.
    fn fwht_reference(rot: &Rotation, y: &mut [f32]) {
        let scale = 1.0 / (rot.block as f32).sqrt();
        for blk in y.chunks_exact_mut(rot.block) {
            let mut h = 1;
            while h < blk.len() {
                for i in (0..blk.len()).step_by(h * 2) {
                    for j in i..i + h {
                        let a = blk[j];
                        let b = blk[j + h];
                        blk[j] = a + b;
                        blk[j + h] = a - b;
                    }
                }
                h *= 2;
            }
            for v in blk.iter_mut() {
                *v *= scale;
            }
        }
    }

    fn flip_reference(rot: &Rotation, y: &mut [f32], r: usize) {
        for (v, &m) in y.iter_mut().zip(&rot.signs[r]) {
            if m != 0 {
                *v = -*v;
            }
        }
    }

    fn forward_reference(rot: &Rotation, x: &[f32]) -> Vec<f32> {
        let mut y = vec![0.0f32; rot.p];
        y[..x.len()].copy_from_slice(x);
        for r in 0..ROUNDS {
            flip_reference(rot, &mut y, r);
            fwht_reference(rot, &mut y);
            y = rot.perms[r].iter().map(|&src| y[src as usize]).collect();
        }
        y
    }

    fn inverse_reference(rot: &Rotation, y: &[f32], d: usize) -> Vec<f32> {
        let mut x = vec![0.0f32; rot.p];
        let mut cur = y.to_vec();
        for r in (0..ROUNDS).rev() {
            for (i, &src) in rot.perms[r].iter().enumerate() {
                x[src as usize] = cur[i];
            }
            std::mem::swap(&mut x, &mut cur);
            fwht_reference(rot, &mut cur);
            flip_reference(rot, &mut cur, r);
        }
        cur.truncate(d);
        cur
    }

    fn bits(v: &[f32]) -> Vec<u32> {
        v.iter().map(|f| f.to_bits()).collect()
    }

    /// `miri_` prefix: runs in the CI Miri job (pure Rust, no FFI). Codes written before the
    /// butterfly rewrite must decode to the same bits, and new codes must match old ones.
    #[test]
    fn miri_rotation_is_bit_identical_to_scalar_reference() {
        let dims: &[usize] = if cfg!(miri) {
            &[64, 100]
        } else {
            &[64, 100, 384, 768]
        };
        for &d in dims {
            let rot = Rotation::new(0x5eed ^ d as u64, padded_dim(d));
            let mut x = vector(d as u64 + 1, d);
            x[0] = -0.0;
            let y = rot.forward(&x);
            assert_eq!(
                bits(&y),
                bits(&forward_reference(&rot, &x)),
                "forward d={d}"
            );
            let back = rot.inverse(&y, d);
            assert_eq!(
                bits(&back),
                bits(&inverse_reference(&rot, &y, d)),
                "inverse d={d}"
            );
        }
    }

    #[test]
    fn rotation_is_orthonormal_and_invertible() {
        for d in [64usize, 100, 384, 768, 1536] {
            let x = vector(d as u64, d);
            let rot = Rotation::get(9, padded_dim(d));
            let y = rot.forward(&x);
            let back = rot.inverse(&y, d);
            let n0 = crate::vector_slab::norm(&x);
            let n1 = crate::vector_slab::norm(&y);
            assert!((n0 - n1).abs() < 1e-4 * n0, "norm changed for d={d}");
            for (a, b) in x.iter().zip(&back) {
                assert!((a - b).abs() < 1e-5, "d={d}");
            }
        }
    }

    #[test]
    fn code_is_deterministic_and_decodes_close() {
        let x = vector(1, 768);
        let a = encode(&x, 42, 8).unwrap();
        let b = encode(&x, 42, 8).unwrap();
        assert_eq!(a, b);
        assert_eq!(a.planes.len(), 8 * 96);
        let y = a.decode(42);
        assert_eq!(y, b.decode(42));
        assert!(cos(&x, &y) > 0.999, "{}", cos(&x, &y));
        assert!((crate::vector_slab::norm(&y) - a.norm).abs() < 1e-3 * a.norm);
        // Fewer planes: still the same direction, coarser.
        let c4 = cos(&x, &a.decode_planes(42, 4));
        let c1 = cos(&x, &a.decode_planes(42, 1));
        assert!(c4 > 0.97 && c1 > 0.7 && c4 > c1, "{c4} {c1}");
        assert_eq!(a.truncated(4).decode(42), a.decode_planes(42, 4));
    }

    #[test]
    fn sign_plane_matches_cue_sketch() {
        let x = vector(3, 768);
        let code = encode(&x, 7, 6).unwrap();
        let sketch = sign_sketch(&x, 7);
        // Ties at exactly zero aside, plane 0 is the sign of the rotated coordinate.
        assert!(hamming(code.sign_plane(), &sketch) <= 2);
        assert_eq!(hamming(&sketch, &sketch), 0);
    }

    #[test]
    fn small_zero_and_non_finite_vectors_stay_exact() {
        assert!(encode(&[1.0, 0.0, 0.0], 1, 8).is_none());
        assert!(encode(&vec![0.0; 128], 1, 8).is_none());
        let mut v = vector(5, 128);
        v[3] = f32::NAN;
        assert!(encode(&v, 1, 8).is_none());
    }

    #[test]
    fn seeds_differ_per_life() {
        assert_ne!(
            seed_for_life(Uuid::from_u128(1)),
            seed_for_life(Uuid::from_u128(2))
        );
    }
}
