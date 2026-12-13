//! The FLCT5 container: one file per checkpoint generation (`brain.flp`).
//!
//! ```text
//! offset 0   header   (32 B)  "FLCT5PK\0" | version u32 = 5 | flags u32 | reserved u64 |
//!                             reserved u32 | crc32(header[0..28]) u32
//!            sections         payloads, back to back; slab sections start 64-byte aligned
//!            directory        count varint, then per section: name, codec u8, offset,
//!                             stored_len, raw_len (varints), crc32(stored bytes) u32
//! end - 24   footer   (24 B)  directory offset u64 | directory length u32 |
//!                             crc32(directory) u32 | "FLCT5END"
//! ```
//!
//! Every section is checked against its CRC before it is inflated, and the inflated length
//! must equal the recorded raw length, so a flipped bit or a truncated file is a load error
//! naming the damaged section, never a silently different brain.

use std::collections::BTreeMap;

use super::bytes::{ColReader, ColWriter};
use crate::error::{Error, Result};
use crate::store::crc32_ieee;

pub(crate) const MAGIC: &[u8; 8] = b"FLCT5PK\0";
pub(crate) const END_MAGIC: &[u8; 8] = b"FLCT5END";
pub(crate) const VERSION: u32 = 5;
const HEADER_LEN: usize = 32;
const FOOTER_LEN: usize = 24;
const SLAB_ALIGN: usize = 64;
/// Deflate level for compressible columns. The level is not recorded (inflate reads any),
/// so it can change without a format change. On the 10 M1 stores (pack bytes, pack encoding
/// ms with 4 threads): level 6 gives 5,814,012 B / 16.7 ms (fl_vectors) and 825,634 B /
/// 12.9 ms (fl_default); level 4 gives +0.4% / 14.3 ms and +2.4% / 9.0 ms. The largest
/// section, the turn text, bounds the parallel deflate, and at level 6 it alone took ~4 ms.
/// Level 3 was no faster than 4.
const DEFLATE_LEVEL: u8 = 4;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Codec {
    Raw = 0,
    Deflate = 1,
}

/// How a section should be stored.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Store {
    /// Deflate when that is smaller, raw otherwise.
    Compress,
    /// Raw, 64-byte aligned (bit-plane slabs: scanned in place, incompressible).
    Slab,
}

#[derive(Debug, Clone)]
pub struct SectionStat {
    pub name: String,
    pub raw_len: u64,
    pub stored_len: u64,
    pub deflated: bool,
}

/// One section as handed to the writer, before it is encoded.
struct Pending {
    name: String,
    raw: Vec<u8>,
    store: Store,
}

/// Builds a pack. Sections are queued by [`PackWriter::section`] and encoded by
/// [`PackWriter::finish`]: deflate of the `Compress` sections runs on up to `threads`
/// threads, then the sections are laid out in the order they were queued. The bytes do not
/// depend on the thread count.
pub(crate) struct PackWriter {
    pending: Vec<Pending>,
    threads: usize,
}

/// `raw` deflated, when that makes it smaller.
fn deflated(raw: &[u8]) -> Option<Vec<u8>> {
    if raw.len() < 64 {
        return None;
    }
    let packed = miniz_oxide::deflate::compress_to_vec(raw, DEFLATE_LEVEL);
    (packed.len() < raw.len()).then_some(packed)
}

impl PackWriter {
    #[cfg(test)]
    pub(crate) fn new() -> Self {
        Self::with_threads(1)
    }

    pub(crate) fn with_threads(threads: usize) -> Self {
        Self {
            pending: Vec::new(),
            threads: threads.max(1),
        }
    }

    pub(crate) fn section(&mut self, name: &str, raw: Vec<u8>, store: Store) {
        debug_assert!(
            !self.pending.iter().any(|p| p.name == name),
            "duplicate {name}"
        );
        self.pending.push(Pending {
            name: name.to_string(),
            raw,
            store,
        });
    }

    pub(crate) fn finish(self) -> (Vec<u8>, Vec<SectionStat>) {
        let pending = self.pending;
        // Deflate the compressible sections, largest first so the threads finish together.
        let mut order: Vec<usize> = (0..pending.len())
            .filter(|&i| pending[i].store == Store::Compress)
            .collect();
        order.sort_by_key(|&i| std::cmp::Reverse(pending[i].raw.len()));
        let packed = super::par::map_indexed(order.len(), self.threads, |j| {
            deflated(&pending[order[j]].raw)
        });
        let mut deflate: Vec<Option<Vec<u8>>> = (0..pending.len()).map(|_| None).collect();
        for (&i, d) in order.iter().zip(packed) {
            deflate[i] = d;
        }

        let body: usize = pending
            .iter()
            .zip(&deflate)
            .map(|(p, d)| d.as_ref().map_or(p.raw.len() + SLAB_ALIGN, Vec::len))
            .sum();
        let mut out = Vec::with_capacity(HEADER_LEN + body + FOOTER_LEN + 64 * pending.len());
        out.extend_from_slice(MAGIC);
        out.extend_from_slice(&VERSION.to_le_bytes());
        out.extend_from_slice(&0u32.to_le_bytes()); // flags
        out.extend_from_slice(&0u64.to_le_bytes()); // reserved
        out.extend_from_slice(&0u32.to_le_bytes()); // reserved
        let crc = crc32_ieee(&out[..28]);
        out.extend_from_slice(&crc.to_le_bytes());
        debug_assert_eq!(out.len(), HEADER_LEN);

        let mut dir = ColWriter::new();
        dir.varint(pending.len() as u64);
        let mut stats = Vec::with_capacity(pending.len());
        for (p, d) in pending.iter().zip(&deflate) {
            let (codec, stored): (Codec, &[u8]) = match (p.store, d) {
                (Store::Slab, _) => {
                    let pad = (SLAB_ALIGN - out.len() % SLAB_ALIGN) % SLAB_ALIGN;
                    out.resize(out.len() + pad, 0);
                    (Codec::Raw, &p.raw)
                }
                (Store::Compress, Some(packed)) => (Codec::Deflate, packed),
                (Store::Compress, None) => (Codec::Raw, &p.raw),
            };
            let offset = out.len() as u64;
            out.extend_from_slice(stored);
            dir.bytes(p.name.as_bytes());
            dir.u8(codec as u8);
            dir.varint(offset);
            dir.varint(stored.len() as u64);
            dir.varint(p.raw.len() as u64);
            dir.u32(crc32_ieee(stored));
            stats.push(SectionStat {
                name: p.name.clone(),
                raw_len: p.raw.len() as u64,
                stored_len: stored.len() as u64,
                deflated: codec == Codec::Deflate,
            });
        }
        let dir = dir.finish();
        let dir_offset = out.len() as u64;
        out.extend_from_slice(&dir);
        out.extend_from_slice(&dir_offset.to_le_bytes());
        out.extend_from_slice(&(dir.len() as u32).to_le_bytes());
        out.extend_from_slice(&crc32_ieee(&dir).to_le_bytes());
        out.extend_from_slice(END_MAGIC);
        (out, stats)
    }
}

struct Entry {
    codec: u8,
    offset: usize,
    stored: usize,
    raw: usize,
    crc: u32,
}

pub(crate) struct PackReader<'a> {
    bytes: &'a [u8],
    entries: BTreeMap<String, Entry>,
}

fn corrupt(msg: impl Into<String>) -> Error {
    Error::Store(format!("FLCT5 pack is corrupt: {}", msg.into()))
}

impl<'a> PackReader<'a> {
    pub(crate) fn open(bytes: &'a [u8]) -> Result<Self> {
        if bytes.len() < HEADER_LEN + FOOTER_LEN {
            return Err(corrupt(format!("file is {} bytes, too short", bytes.len())));
        }
        if &bytes[..8] != MAGIC {
            return Err(corrupt("bad magic (not an FLCT5 pack)"));
        }
        let version = u32::from_le_bytes([bytes[8], bytes[9], bytes[10], bytes[11]]);
        let header_crc = u32::from_le_bytes([bytes[28], bytes[29], bytes[30], bytes[31]]);
        if header_crc != crc32_ieee(&bytes[..28]) {
            return Err(corrupt("header CRC mismatch"));
        }
        if version != VERSION {
            return Err(Error::Store(format!(
                "unsupported FLCT pack version {version} (this build reads {VERSION})"
            )));
        }
        let foot = &bytes[bytes.len() - FOOTER_LEN..];
        if &foot[16..24] != END_MAGIC {
            return Err(corrupt("footer missing (file truncated?)"));
        }
        let mut fr = ColReader::new(&foot[..16], "footer");
        let dir_offset = fr.u64()? as usize;
        let dir_len = fr.u32()? as usize;
        let dir_crc = fr.u32()?;
        let dir_end = dir_offset
            .checked_add(dir_len)
            .filter(|&e| e == bytes.len() - FOOTER_LEN && dir_offset >= HEADER_LEN)
            .ok_or_else(|| corrupt("directory bounds"))?;
        let dir = &bytes[dir_offset..dir_end];
        if crc32_ieee(dir) != dir_crc {
            return Err(corrupt("directory CRC mismatch"));
        }
        let mut r = ColReader::new(dir, "directory");
        let n = r.len()?;
        let mut entries = BTreeMap::new();
        for _ in 0..n {
            let name = r.string()?;
            let codec = r.u8()?;
            let offset = r.varint()? as usize;
            let stored = r.varint()? as usize;
            let raw = r.varint()? as usize;
            let crc = r.u32()?;
            let end = offset
                .checked_add(stored)
                .filter(|&e| offset >= HEADER_LEN && e <= dir_offset)
                .ok_or_else(|| corrupt(format!("section '{name}' bounds")))?;
            let _ = end;
            if codec > 1 {
                return Err(corrupt(format!(
                    "section '{name}' has unknown codec {codec}"
                )));
            }
            entries.insert(
                name,
                Entry {
                    codec,
                    offset,
                    stored,
                    raw,
                    crc,
                },
            );
        }
        r.expect_end()?;
        Ok(Self { bytes, entries })
    }

    /// [`Self::get`] for a section that packs written by older builds do not have.
    pub(crate) fn get_optional(&self, name: &str) -> Result<Option<std::borrow::Cow<'a, [u8]>>> {
        if self.entries.contains_key(name) {
            self.get(name).map(Some)
        } else {
            Ok(None)
        }
    }

    /// The section's raw bytes, CRC-checked and inflated.
    pub(crate) fn get(&self, name: &str) -> Result<std::borrow::Cow<'a, [u8]>> {
        let e = self
            .entries
            .get(name)
            .ok_or_else(|| corrupt(format!("missing section '{name}'")))?;
        let stored = &self.bytes[e.offset..e.offset + e.stored];
        if crc32_ieee(stored) != e.crc {
            return Err(corrupt(format!("section '{name}' CRC mismatch")));
        }
        if e.codec == Codec::Raw as u8 {
            if stored.len() != e.raw {
                return Err(corrupt(format!("section '{name}' length mismatch")));
            }
            return Ok(stored.into());
        }
        let raw = miniz_oxide::inflate::decompress_to_vec_with_limit(stored, e.raw)
            .map_err(|err| corrupt(format!("section '{name}' does not inflate: {err:?}")))?;
        if raw.len() != e.raw {
            return Err(corrupt(format!(
                "section '{name}' inflates to the wrong length"
            )));
        }
        Ok(raw.into())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample() -> Vec<u8> {
        let mut w = PackWriter::new();
        w.section(
            "text",
            "the quick brown fox ".repeat(40).into_bytes(),
            Store::Compress,
        );
        w.section("tiny", b"ab".to_vec(), Store::Compress);
        w.section("slab", vec![7u8; 200], Store::Slab);
        w.finish().0
    }

    /// `miri_` prefix: runs in the CI Miri job (pure Rust, no FFI).
    #[test]
    fn miri_pack_parses_and_rejects_damage() {
        let mut w = PackWriter::new();
        w.section("a", b"abcabcabcabcabcabc".to_vec(), Store::Compress);
        w.section("b", vec![1u8; 70], Store::Slab);
        let bytes = w.finish().0;
        let r = PackReader::open(&bytes).unwrap();
        assert_eq!(&*r.get("a").unwrap(), b"abcabcabcabcabcabc");
        assert_eq!(&*r.get("b").unwrap(), &[1u8; 70][..]);
        assert!(PackReader::open(&bytes[..bytes.len() - 1]).is_err());
        let mut bad = bytes.clone();
        bad[9] ^= 1;
        assert!(PackReader::open(&bad).is_err());
    }

    #[test]
    fn bytes_do_not_depend_on_deflate_threads() {
        let build = |threads: usize| {
            let mut w = PackWriter::with_threads(threads);
            for i in 0..12usize {
                let text = format!("section {i} says hello ").repeat(10 + 30 * i);
                w.section(&format!("t{i}"), text.into_bytes(), Store::Compress);
                w.section(&format!("s{i}"), vec![i as u8; 65 + i], Store::Slab);
            }
            w.section("noise", (0..=255u8).collect(), Store::Compress);
            w.finish()
        };
        let (one, stats) = build(1);
        assert!(stats.iter().any(|s| s.deflated));
        assert!(stats.iter().any(|s| s.name == "noise" && !s.deflated));
        for threads in [2, 4, 9] {
            assert_eq!(build(threads).0, one, "{threads} threads");
        }
        let r = PackReader::open(&one).unwrap();
        assert_eq!(
            r.get("t3").unwrap().len(),
            "section 3 says hello ".len() * 100
        );
        assert_eq!(r.entries["s5"].offset % SLAB_ALIGN, 0);
    }

    #[test]
    fn roundtrip_and_alignment() {
        let bytes = sample();
        let r = PackReader::open(&bytes).unwrap();
        assert_eq!(&*r.get("tiny").unwrap(), b"ab");
        assert_eq!(r.get("text").unwrap().len(), 800);
        assert_eq!(r.entries["slab"].offset % SLAB_ALIGN, 0);
        assert_eq!(&*r.get("slab").unwrap(), &[7u8; 200][..]);
        assert!(r.get("nope").is_err());
    }

    #[test]
    fn every_single_byte_flip_is_detected() {
        let bytes = sample();
        for i in 0..bytes.len() {
            let mut bad = bytes.clone();
            bad[i] ^= 0x10;
            let outcome = PackReader::open(&bad).and_then(|r| {
                for name in ["text", "tiny", "slab"] {
                    r.get(name)?;
                }
                Ok(())
            });
            // Alignment padding is not covered by any checksum and carries no data.
            let in_padding = {
                let r = PackReader::open(&bytes).unwrap();
                let covered = r
                    .entries
                    .values()
                    .any(|e| i >= e.offset && i < e.offset + e.stored);
                !covered
                    && i >= HEADER_LEN
                    && i < r
                        .entries
                        .values()
                        .map(|e| e.offset + e.stored)
                        .max()
                        .unwrap()
            };
            if !in_padding {
                assert!(outcome.is_err(), "flip at byte {i} went unnoticed");
            }
        }
    }

    #[test]
    fn every_truncation_is_detected() {
        let bytes = sample();
        for len in 0..bytes.len() {
            assert!(
                PackReader::open(&bytes[..len]).is_err(),
                "truncated to {len}"
            );
        }
    }
}
