//! FLCT5: the format-version-5 checkpoint pack (`brain.flp`).
//!
//! A v4 checkpoint is twenty bincode segments. On the M1 benchmark stores most of their bytes
//! are neuron ids the brain can re-grow (engram ensembles, synapse endpoints, the region map)
//! and f32 vectors, written row by row next to UUIDs and floats (byte breakdown in
//! `benchmarks/results/step2_flp_v5_2026-12-13.md`). FLCT5 stores the same brain as columns
//! in one CRC-framed file (see [`container`]):
//!
//! * **Engram genomes** ([`genome`]): an engram's EC / DG / CA3 ensembles are not stored when
//!   re-growing them from its text, ids, tick and vector reproduces them bit for bit (checked
//!   at every checkpoint); only the dentate separator count (0..=6) is kept. A digest of every
//!   re-grown list is recorded and re-checked on open.
//! * **Canonical neuron table**: neurons are numbered in first-seen order over the engrams'
//!   ensembles, so synapse endpoints, the region map, cortex token strengths and the recent
//!   separation window become small ordinals instead of 8-byte hashes.
//! * **Progressive bit-plane vectors** ([`vq`]): each vector once, as its norm plus a
//!   rotated `b`-bit code laid out plane-major across the store (plane 0 = sign sketch), in
//!   64-byte aligned slabs. Vectors that were not ingested through the code stay exact f32.
//! * **Columns**: ids raw, counts and ticks as (delta) varints, floats byte-shuffled, text as
//!   length-prefixed strings, each column deflated when that helps.
//! * **No derived state**: synapse pair index, adjacency, sign sketches and neuron ensembles
//!   are all rebuilt on open; the recall sidecar holds text rows only and is rebuilt from the
//!   brain when it is missing or stale.

pub(crate) mod bytes;
pub mod container;
pub(crate) mod genome;
mod par;
pub mod vq;

use std::collections::HashMap;

use serde::de::DeserializeOwned;
use serde::Serialize;
use uuid::Uuid;

use self::bytes::{ColReader, ColWriter};
use self::container::{PackReader, PackWriter, SectionStat, Store};
use self::genome::{Digest, Genome};
use crate::brain::FluctlightBrain;
use crate::dentate::SeparationResult;
use crate::engram::Engram;
use crate::error::{Error, Result};
use crate::graph::BrainGraph;
use crate::hippocampus::Hippocampus;
use crate::id::NeuronId;
use crate::plasticity::Synapse;
use crate::semantic::{SemanticCentroid, SemanticField};
use crate::types::{Episode, Region};

pub use self::container::SectionStat as PackSection;

/// Segments written as deflated bincode, in v4 segment order. Their names match the v4
/// `*.seg` files so tools can map between the two layouts.
const GENERIC: &[&str] = &[
    "life",
    "development",
    "neuromodulators",
    "prefrontal",
    "attention_schema",
    "predictive_loop",
    "worldview",
    "global_workspace",
    "connectome",
    "core_memories",
    "autonomic",
    "muon",
    "tau",
    "swarm",
];

/// Logical segments held in a pack (recorded in the v5 manifest's `segments`).
pub fn logical_segments() -> Vec<String> {
    let mut out: Vec<String> = GENERIC.iter().map(|s| s.to_string()).collect();
    for s in [
        "amygdala",
        "hippocampus",
        "semantic",
        "graph",
        "cortex",
        "recent_separations",
    ] {
        out.push(s.to_string());
    }
    out
}

fn bincode_of<T: Serialize + ?Sized>(v: &T) -> Result<Vec<u8>> {
    bincode::serialize(v).map_err(|e| Error::Store(e.to_string()))
}

fn from_bincode<T: DeserializeOwned>(b: &[u8], what: &str) -> Result<T> {
    bincode::deserialize(b).map_err(|e| Error::Serde(format!("FLCT5 section '{what}': {e}")))
}

/// f32 column, byte-shuffled (all low bytes, then the next byte of each, ...): floats that
/// share exponents and high mantissa bits become long runs the deflater can use.
fn shuffled_f32(vals: &[f32]) -> Vec<u8> {
    let n = vals.len();
    let mut out = vec![0u8; n * 4];
    for (i, v) in vals.iter().enumerate() {
        let b = v.to_bits().to_le_bytes();
        for (k, byte) in b.iter().enumerate() {
            out[k * n + i] = *byte;
        }
    }
    out
}

fn unshuffled_f32(bytes: &[u8], n: usize, what: &str) -> Result<Vec<f32>> {
    if bytes.len() != n * 4 {
        return Err(Error::Store(format!(
            "FLCT5 column '{what}' holds {} bytes for {n} floats",
            bytes.len()
        )));
    }
    Ok((0..n)
        .map(|i| {
            f32::from_bits(u32::from_le_bytes([
                bytes[i],
                bytes[n + i],
                bytes[2 * n + i],
                bytes[3 * n + i],
            ]))
        })
        .collect())
}

/// f32 values as indices into a table of distinct bit patterns when there are few of them
/// (synapse weights take a few hundred values), shuffled raw floats otherwise.
fn dict_f32(w: &mut ColWriter, vals: &[f32]) {
    let mut table: Vec<u32> = Vec::new();
    // Only lookups: the table order is first-seen order, whatever the hasher.
    let mut index: HashMap<u32, u32, std::hash::BuildHasherDefault<crate::id::NeuronIdHasher>> =
        HashMap::default();
    for v in vals {
        let bits = v.to_bits();
        if let std::collections::hash_map::Entry::Vacant(slot) = index.entry(bits) {
            if table.len() >= 4096 {
                break;
            }
            slot.insert(table.len() as u32);
            table.push(bits);
        }
    }
    if index.len() < 4096 || vals.iter().all(|v| index.contains_key(&v.to_bits())) {
        w.u8(1);
        w.varint(table.len() as u64);
        for t in &table {
            w.u32(*t);
        }
        for v in vals {
            w.varint(u64::from(index[&v.to_bits()]));
        }
    } else {
        w.u8(0);
        w.raw(&shuffled_f32(vals));
    }
}

fn read_dict_f32(r: &mut ColReader<'_>, n: usize, what: &str) -> Result<Vec<f32>> {
    match r.u8()? {
        1 => {
            let t = r.len()?;
            let mut table = Vec::with_capacity(t);
            for _ in 0..t {
                table.push(f32::from_bits(r.u32()?));
            }
            let mut out = Vec::with_capacity(n);
            for _ in 0..n {
                let i = r.len()?;
                out.push(*table.get(i).ok_or_else(|| {
                    Error::Store(format!("FLCT5 column '{what}' indexes past its table"))
                })?);
            }
            Ok(out)
        }
        0 => {
            let b = r.take(n * 4)?;
            unshuffled_f32(b, n, what)
        }
        other => Err(Error::Store(format!(
            "FLCT5 column '{what}' has unknown float coding {other}"
        ))),
    }
}

fn region_code(r: Region) -> u8 {
    match r {
        Region::Prefrontal => 1,
        Region::HippocampusDg => 2,
        Region::HippocampusCa3 => 3,
        Region::HippocampusCa1 => 4,
        Region::Amygdala => 5,
        Region::Cortex => 6,
        Region::Brainstem => 7,
    }
}

fn region_from(code: u8) -> Result<Region> {
    Ok(match code {
        1 => Region::Prefrontal,
        2 => Region::HippocampusDg,
        3 => Region::HippocampusCa3,
        4 => Region::HippocampusCa1,
        5 => Region::Amygdala,
        6 => Region::Cortex,
        7 => Region::Brainstem,
        other => {
            return Err(Error::Store(format!(
                "FLCT5 region code {other} is not a region"
            )))
        }
    })
}

/// Canonical neuron numbering: first-seen order over every engram's (ec, dg, ca3) lists,
/// then any other neuron the pack mentions, in first-mention order (stored explicitly).
struct NeuronTable {
    ids: Vec<NeuronId>,
    ord: crate::id::NeuronMap<u32>,
    derived_len: usize,
}

impl NeuronTable {
    fn from_engrams(engrams: &[Engram]) -> Self {
        // Every list entry is an upper bound on the distinct neurons: size once, no rehash.
        let mentions: usize = engrams
            .iter()
            .map(|e| e.ec_neurons.len() + e.dg_neurons.len() + e.neurons.len())
            .sum();
        let mut t = NeuronTable {
            ids: Vec::with_capacity(mentions),
            ord: crate::id::NeuronMap::with_capacity_and_hasher(mentions, Default::default()),
            derived_len: 0,
        };
        for e in engrams {
            for list in [&e.ec_neurons, &e.dg_neurons, &e.neurons] {
                for &n in list.iter() {
                    t.intern(n);
                }
            }
        }
        t.derived_len = t.ids.len();
        t
    }

    fn intern(&mut self, n: NeuronId) -> u32 {
        if let Some(&o) = self.ord.get(&n) {
            return o;
        }
        let o = self.ids.len() as u32;
        self.ids.push(n);
        self.ord.insert(n, o);
        o
    }

    fn get(&self, o: u64, what: &str) -> Result<NeuronId> {
        self.ids.get(o as usize).copied().ok_or_else(|| {
            Error::Store(format!(
                "FLCT5 column '{what}' references neuron {o} of {}",
                self.ids.len()
            ))
        })
    }
}

/// Statistics of one pack write (for benchmarks and `segprobe`-style tooling).
#[derive(Debug, Clone, Default)]
pub struct PackStats {
    pub bytes: u64,
    pub sections: Vec<SectionStat>,
    pub engrams: usize,
    pub explicit_genomes: usize,
    pub coded_vectors: usize,
    pub exact_vectors: usize,
}

/// Engrams from which the pack's sections are deflated on more than one thread (below it,
/// the sections are a few KiB and a thread costs more than it saves).
const DEFLATE_PARALLEL_MIN_ENGRAMS: usize = 128;

fn deflate_threads(brain: &FluctlightBrain) -> usize {
    if brain.hippocampus.engrams.len() < DEFLATE_PARALLEL_MIN_ENGRAMS {
        1
    } else {
        par::thread_cap()
    }
}

/// `hip.speaker`: the speaker parsed from each engram's text when it was indexed (see
/// [`crate::calm::parse_speaker`]), in hippocampus order: a dictionary of names, then one
/// varint per engram (0 = no speaker, `k` = name `k - 1`). Optional: packs written before it
/// existed open unchanged and re-parse the speakers from the text; readers that predate it
/// skip it (sections are looked up by name).
fn write_speakers(pack: &mut PackWriter, speakers: &[Option<std::sync::Arc<str>>]) {
    let mut names: Vec<&str> = Vec::new();
    let mut index: HashMap<&str, u64> = HashMap::new();
    let mut w = ColWriter::new();
    let mut col = ColWriter::new();
    col.varint(speakers.len() as u64);
    for sp in speakers {
        let code = match sp.as_deref() {
            None => 0,
            Some(name) => *index.entry(name).or_insert_with(|| {
                names.push(name);
                names.len() as u64
            }),
        };
        col.varint(code);
    }
    w.varint(names.len() as u64);
    for name in &names {
        w.bytes(name.as_bytes());
    }
    w.raw(&col.finish());
    pack.section("hip.speaker", w.finish(), Store::Compress);
}

/// Read `hip.speaker` (when present) as engram id -> speaker, for the CALM index.
fn read_speakers(
    pack: &PackReader<'_>,
    engrams: &[Engram],
) -> Result<Option<HashMap<Uuid, Option<std::sync::Arc<str>>>>> {
    let Some(raw) = pack.get_optional("hip.speaker")? else {
        return Ok(None);
    };
    let mut r = ColReader::new(&raw, "hip.speaker");
    let n_names = r.len()?;
    let mut names: Vec<std::sync::Arc<str>> = Vec::with_capacity(n_names.min(1 << 16));
    for _ in 0..n_names {
        names.push(std::sync::Arc::from(r.string()?));
    }
    let n = r.len()?;
    if n != engrams.len() {
        return Err(Error::Store(format!(
            "FLCT5 hip.speaker covers {n} engrams, the pack holds {}",
            engrams.len()
        )));
    }
    let mut out = HashMap::with_capacity(n);
    for e in engrams {
        let code = r.varint()? as usize;
        let speaker = match code {
            0 => None,
            k => Some(names.get(k - 1).cloned().ok_or_else(|| {
                Error::Store("FLCT5 hip.speaker names an unknown speaker".into())
            })?),
        };
        out.insert(e.id, speaker);
    }
    r.expect_end()?;
    Ok(Some(out))
}

/// Encode a brain as an FLCT5 pack.
pub fn write_pack(brain: &FluctlightBrain) -> Result<(Vec<u8>, PackStats)> {
    let mut pack = PackWriter::with_threads(deflate_threads(brain));
    let mut stats = PackStats::default();
    for name in GENERIC {
        let raw = match *name {
            "life" => bincode_of(&brain.life)?,
            "development" => bincode_of(&brain.development)?,
            "neuromodulators" => bincode_of(&brain.neuromodulators)?,
            "prefrontal" => bincode_of(&brain.prefrontal)?,
            "attention_schema" => bincode_of(&brain.attention_schema)?,
            "predictive_loop" => bincode_of(&brain.predictive_loop)?,
            "worldview" => bincode_of(&brain.worldview)?,
            "global_workspace" => bincode_of(&brain.global_workspace)?,
            "connectome" => bincode_of(&brain.connectome)?,
            "core_memories" => bincode_of(&brain.core_memories)?,
            "autonomic" => bincode_of(&brain.autonomic)?,
            "muon" => bincode_of(&brain.muon)?,
            "tau" => bincode_of(&brain.tau)?,
            "swarm" => bincode_of(&brain.swarm)?,
            other => unreachable!("generic segment {other}"),
        };
        pack.section(name, raw, Store::Compress);
    }
    let codec = brain.life.neuron_codec;
    let seed = brain
        .vector_codes
        .seed
        .unwrap_or_else(|| vq::seed_for_life(brain.life.life_id));
    let threads = check_threads(brain.hippocampus.engrams.len());
    let (checks, mut table) = engram_checks(brain, codec, seed, threads);
    write_hippocampus(&mut pack, &mut stats, brain, codec, seed, &checks)?;
    write_speakers(&mut pack, &brain.calm_speakers());
    write_semantic(&mut pack, brain, &checks)?;
    write_graph(&mut pack, &brain.graph, &mut table)?;
    let ords = EngramOrdinals::new(&brain.hippocampus.engrams);
    write_cortex(&mut pack, &brain.cortex, &mut table, &ords)?;
    write_amygdala(&mut pack, &brain.amygdala, &ords)?;
    write_recent_separations(
        &mut pack,
        &brain.recent_separations,
        &brain.hippocampus,
        &mut table,
    )?;
    // Neurons the engrams do not mention, in first-mention order.
    let mut w = ColWriter::new();
    w.varint((table.ids.len() - table.derived_len) as u64);
    for n in &table.ids[table.derived_len..] {
        w.u64(n.0);
    }
    pack.section("neurons.extra", w.finish(), Store::Compress);
    let (bytes, sections) = pack.finish();
    stats.bytes = bytes.len() as u64;
    stats.sections = sections;
    stats.engrams = brain.hippocampus.engrams.len();
    Ok((bytes, stats))
}

/// What the pack has to establish about one engram before it can elide anything: the genome
/// that re-grows its ensembles, whether its kept vector code still decodes to its vector, and
/// its semantic-field link flags (bit 0: the field's vector is the episode vector; bit 1: the
/// field's EC neurons are the projection of that vector).
///
/// This is most of the CPU of a checkpoint (re-tokenizing, re-hashing, decoding and projecting
/// every engram), it reads nothing but the engram and the brain's maps, and each engram is
/// independent, so [`engram_checks`] spreads it over a few threads ([`par`]).
#[derive(Debug, PartialEq)]
struct EngramCheck {
    genome: Genome,
    coded: bool,
    sem_flags: u8,
}

fn check_engram(
    e: &Engram,
    codec: u8,
    seed: u64,
    codes: &vq::VectorCodes,
    field: &SemanticField,
) -> EngramCheck {
    let (genome, text_ec) = genome::classify(e, codec);
    let vector = e.episode.semantic_vector.as_deref();
    let coded = vector.is_some_and(|v| {
        codes
            .by_engram
            .get(&e.id)
            .is_some_and(|c| c.dim as usize == v.len() && c.decode(seed) == v)
    });
    let mut sem_flags = 0u8;
    if let Some(v) = vector {
        if !v.is_empty() && field.engram_vectors.get(&e.id) == Some(v) {
            sem_flags |= 1;
            // A genome with `sem` has just verified that the tail of `ec_neurons` is this
            // projection; reuse it instead of projecting the vector a second time.
            let projected;
            let projection: &[NeuronId] = if genome.has_sem() {
                &e.ec_neurons[text_ec..]
            } else {
                projected = crate::semantic::project_to_ec_neurons(v, e.life_id, e.id, codec);
                &projected
            };
            if field.ec_semantic_neurons.get(&e.id).map(Vec::as_slice) == Some(projection) {
                sem_flags |= 2;
            }
        }
    }
    EngramCheck {
        genome,
        coded,
        sem_flags,
    }
}

/// Engrams per thread below which the checks use fewer threads.
const CHECKS_PER_THREAD_MIN: usize = 64;
/// Engrams per work item handed to a thread.
const CHECKS_PER_ITEM: usize = 32;

/// Threads for [`engram_checks`]: the pack thread cap, and at least
/// [`CHECKS_PER_THREAD_MIN`] engrams per thread.
fn check_threads(engrams: usize) -> usize {
    par::thread_cap()
        .min(engrams / CHECKS_PER_THREAD_MIN)
        .max(1)
}

/// One work item of [`engram_checks`].
enum Checked {
    Table(NeuronTable),
    Engrams(Vec<EngramCheck>),
}

/// [`check_engram`] for every engram, in engram order, and the canonical neuron table, on up
/// to `threads` threads. The table reads only the engrams' lists, so it is built as one more
/// work item next to the blocks of checks (item 0, claimed first, as it is the largest).
/// The result does not depend on the thread count.
fn engram_checks(
    brain: &FluctlightBrain,
    codec: u8,
    seed: u64,
    threads: usize,
) -> (Vec<EngramCheck>, NeuronTable) {
    let engrams = &brain.hippocampus.engrams;
    let (codes, field) = (&brain.vector_codes, &brain.semantic);
    let blocks = engrams.len().div_ceil(CHECKS_PER_ITEM);
    let done = par::map_indexed(1 + blocks, threads, |item| match item {
        0 => Checked::Table(NeuronTable::from_engrams(engrams)),
        block => {
            let start = (block - 1) * CHECKS_PER_ITEM;
            let end = (start + CHECKS_PER_ITEM).min(engrams.len());
            Checked::Engrams(
                engrams[start..end]
                    .iter()
                    .map(|e| check_engram(e, codec, seed, codes, field))
                    .collect(),
            )
        }
    });
    let mut table = None;
    let mut checks = Vec::with_capacity(engrams.len());
    for item in done {
        match item {
            Checked::Table(t) => table = Some(t),
            Checked::Engrams(block) => checks.extend(block),
        }
    }
    let table = table.unwrap_or_else(|| NeuronTable::from_engrams(engrams));
    (checks, table)
}

fn write_hippocampus(
    pack: &mut PackWriter,
    stats: &mut PackStats,
    brain: &FluctlightBrain,
    codec: u8,
    seed: u64,
    checks: &[EngramCheck],
) -> Result<()> {
    let engrams = &brain.hippocampus.engrams;
    let n = engrams.len();
    let codes = &brain.vector_codes;

    let mut meta = ColWriter::new();
    meta.varint(n as u64);
    meta.u8(genome::GENOME_VERSION);
    meta.u8(codec);
    meta.u64(seed);

    let mut lives: Vec<Uuid> = Vec::new();
    let mut life_col = ColWriter::new();
    let mut ids = ColWriter::new();
    let mut genomes = ColWriter::new();
    let mut explicit = ColWriter::new();
    let mut ticks = ColWriter::new();
    let mut small = ColWriter::new();
    let mut content = ColWriter::new();
    let mut context = ColWriter::new();
    let mut optional = ColWriter::new();
    let mut vkind = ColWriter::new();
    let mut vexact = ColWriter::new();
    let mut sep_index = Vec::with_capacity(n);
    let mut salience = Vec::with_capacity(n);
    let mut hint = Vec::with_capacity(n);
    let mut coded: Vec<&vq::VectorCode> = Vec::new();
    let mut digest = Digest::default();
    let mut prev_tick = 0u64;

    for (e, check) in engrams.iter().zip(checks) {
        let li = match lives.iter().position(|l| *l == e.life_id) {
            Some(i) => i,
            None => {
                lives.push(e.life_id);
                lives.len() - 1
            }
        };
        life_col.varint(li as u64);
        ids.raw(e.id.as_bytes());
        let g = check.genome;
        genomes.u8(g.to_byte());
        if g == Genome::Explicit {
            stats.explicit_genomes += 1;
            for list in [&e.ec_neurons, &e.dg_neurons, &e.neurons] {
                explicit.varint(list.len() as u64);
                for nid in list.iter() {
                    explicit.u64(nid.0);
                }
            }
        } else {
            digest.add(&e.id, [&e.ec_neurons, &e.dg_neurons, &e.neurons]);
        }
        ticks.zigzag(e.encoded_at_tick.wrapping_sub(prev_tick) as i64);
        prev_tick = e.encoded_at_tick;
        small.u8(e.encoded_at_stage);
        small.varint(u64::from(e.replay_count));
        small.u8(u8::from(e.is_core));
        sep_index.push(e.separation_index);
        salience.push(e.salience);
        hint.push(e.episode.salience_hint);
        content.bytes(e.episode.content.as_bytes());
        context.bytes(e.episode.context.as_bytes());

        let ep = &e.episode;
        let mask = u8::from(ep.outcome.is_some())
            | (u8::from(ep.agent_id.is_some()) << 1)
            | (u8::from(ep.tenant_id.is_some()) << 2)
            | (u8::from(ep.rag.is_some()) << 3)
            | (u8::from(ep.provenance.is_some()) << 4);
        optional.u8(mask);
        if let Some(s) = &ep.outcome {
            optional.bytes(s.as_bytes());
        }
        if let Some(s) = &ep.agent_id {
            optional.bytes(s.as_bytes());
        }
        if let Some(s) = &ep.tenant_id {
            optional.bytes(s.as_bytes());
        }
        if let Some(r) = &ep.rag {
            optional.bytes(&bincode_of(r)?);
        }
        if let Some(p) = &ep.provenance {
            optional.bytes(&bincode_of(p)?);
        }

        match ep.semantic_vector.as_deref() {
            None => vkind.u8(0),
            Some(v) => {
                let code = codes.by_engram.get(&e.id).filter(|_| check.coded);
                match code {
                    Some(c) => {
                        vkind.u8(1);
                        coded.push(c);
                        stats.coded_vectors += 1;
                    }
                    None => {
                        vkind.u8(2);
                        vexact.varint(v.len() as u64);
                        for x in v {
                            vexact.f32(*x);
                        }
                        stats.exact_vectors += 1;
                    }
                }
            }
        }
    }
    meta.varint(lives.len() as u64);
    for l in &lives {
        meta.raw(l.as_bytes());
    }
    meta.u64(digest.value());
    pack.section(
        "hip.rag",
        bincode_of(&brain.hippocampus.rag_index)?,
        Store::Compress,
    );

    pack.section("hip.meta", meta.finish(), Store::Compress);
    pack.section("hip.life", life_col.finish(), Store::Compress);
    pack.section("hip.id", ids.finish(), Store::Compress);
    pack.section("hip.genome", genomes.finish(), Store::Compress);
    pack.section("hip.explicit", explicit.finish(), Store::Compress);
    pack.section("hip.tick", ticks.finish(), Store::Compress);
    pack.section("hip.small", small.finish(), Store::Compress);
    pack.section("hip.sep_index", shuffled_f32(&sep_index), Store::Compress);
    pack.section("hip.salience", shuffled_f32(&salience), Store::Compress);
    pack.section("hip.hint", shuffled_f32(&hint), Store::Compress);
    pack.section("hip.content", content.finish(), Store::Compress);
    pack.section("hip.context", context.finish(), Store::Compress);
    pack.section("hip.optional", optional.finish(), Store::Compress);
    pack.section("hip.vkind", vkind.finish(), Store::Compress);
    pack.section("hip.vexact", vexact.finish(), Store::Compress);
    write_codes(pack, &coded)
}

/// Vector codes: per-code header column, then plane `j` of every code with more than `j`
/// planes, contiguous and 64-byte aligned (`vq.plane0` is the store's sign-sketch slab).
fn write_codes(pack: &mut PackWriter, coded: &[&vq::VectorCode]) -> Result<()> {
    let mut head = ColWriter::new();
    head.varint(coded.len() as u64);
    let mut norms = Vec::with_capacity(coded.len());
    let mut fid = Vec::with_capacity(coded.len());
    let mut max_bits = 0u8;
    for c in coded {
        head.varint(u64::from(c.dim));
        head.u8(c.bits);
        norms.push(c.norm);
        fid.push(c.fidelity);
        max_bits = max_bits.max(c.bits);
    }
    head.raw(&shuffled_f32(&norms));
    head.raw(&shuffled_f32(&fid));
    pack.section("vq.head", head.finish(), Store::Compress);
    for plane in 0..max_bits as usize {
        let mut slab = Vec::new();
        for c in coded {
            if (c.bits as usize) > plane {
                let pb = c.plane_bytes();
                slab.extend_from_slice(&c.planes[plane * pb..(plane + 1) * pb]);
            }
        }
        pack.section(&format!("vq.plane{plane}"), slab, Store::Slab);
    }
    Ok(())
}

fn read_codes(pack: &PackReader<'_>) -> Result<Vec<vq::VectorCode>> {
    let head = pack.get("vq.head")?;
    let mut r = ColReader::new(&head, "vq.head");
    let n = r.len()?;
    let mut shapes = Vec::with_capacity(n);
    for _ in 0..n {
        let dim = r.varint()?;
        let bits = r.u8()?;
        if !(1..=8).contains(&bits) || dim == 0 || dim > u64::from(u32::MAX) {
            return Err(Error::Store(
                "FLCT5 vq.head has an invalid code shape".into(),
            ));
        }
        shapes.push((dim as u32, bits));
    }
    let norms = unshuffled_f32(r.take(n * 4)?, n, "vq.head")?;
    let fid = unshuffled_f32(r.take(n * 4)?, n, "vq.head")?;
    r.expect_end()?;
    let mut codes: Vec<vq::VectorCode> = shapes
        .iter()
        .enumerate()
        .map(|(i, &(dim, bits))| vq::VectorCode {
            dim,
            bits,
            norm: norms[i],
            fidelity: fid[i],
            planes: Vec::with_capacity(bits as usize * vq::padded_dim(dim as usize) / 8),
        })
        .collect();
    let max_bits = shapes.iter().map(|s| s.1).max().unwrap_or(0);
    for plane in 0..max_bits as usize {
        let slab = pack.get(&format!("vq.plane{plane}"))?;
        let mut off = 0usize;
        for c in codes.iter_mut() {
            if (c.bits as usize) > plane {
                let pb = c.plane_bytes();
                let chunk = slab
                    .get(off..off + pb)
                    .ok_or_else(|| Error::Store(format!("FLCT5 vq.plane{plane} is too short")))?;
                c.planes.extend_from_slice(chunk);
                off += pb;
            }
        }
        if off != slab.len() {
            return Err(Error::Store(format!(
                "FLCT5 vq.plane{plane} has trailing bytes"
            )));
        }
    }
    Ok(codes)
}

/// Semantic field: a slab vector equal to its engram's episode vector and an EC projection
/// equal to the one re-derived from that vector are flags, not bytes.
fn write_semantic(
    pack: &mut PackWriter,
    brain: &FluctlightBrain,
    checks: &[EngramCheck],
) -> Result<()> {
    let field = &brain.semantic;
    let engrams = &brain.hippocampus.engrams;
    let mut links = ColWriter::new();
    let mut linked_vec: HashMap<Uuid, ()> = HashMap::new();
    let mut linked_ec: HashMap<Uuid, ()> = HashMap::new();
    let mut seen: HashMap<Uuid, ()> = HashMap::new();
    for (e, check) in engrams.iter().zip(checks) {
        // Only an id's first engram links to the field (the field holds one entry per id).
        let fresh = seen.insert(e.id, ()).is_none();
        let flags = if fresh { check.sem_flags } else { 0 };
        if flags & 1 != 0 {
            linked_vec.insert(e.id, ());
        }
        if flags & 2 != 0 {
            linked_ec.insert(e.id, ());
        }
        links.u8(flags);
    }
    let mut w = ColWriter::new();
    w.u32(u32::from(field.dimension));
    let vec_ex: Vec<(&Uuid, &[f32])> = field
        .engram_vectors
        .iter()
        .filter(|(id, _)| !linked_vec.contains_key(id))
        .collect();
    w.varint(vec_ex.len() as u64);
    for (id, v) in vec_ex {
        w.raw(id.as_bytes());
        w.varint(v.len() as u64);
        for x in v {
            w.f32(*x);
        }
    }
    let ec_ex: Vec<(&Uuid, &Vec<NeuronId>)> = field
        .ec_semantic_neurons
        .iter()
        .filter(|(id, _)| !linked_ec.contains_key(id))
        .collect();
    w.varint(ec_ex.len() as u64);
    for (id, list) in ec_ex {
        w.raw(id.as_bytes());
        w.varint(list.len() as u64);
        for nid in list {
            w.u64(nid.0);
        }
    }
    pack.section("sem.links", links.finish(), Store::Compress);
    pack.section("sem.exceptions", w.finish(), Store::Compress);
    write_centroids(pack, &field.centroids, engrams)
}

fn write_centroids(
    pack: &mut PackWriter,
    centroids: &[SemanticCentroid],
    engrams: &[Engram],
) -> Result<()> {
    let ord: HashMap<Uuid, usize> = engrams
        .iter()
        .enumerate()
        .rev()
        .map(|(i, e)| (e.id, i))
        .collect();
    let mut w = ColWriter::new();
    let mut floats = Vec::new();
    w.varint(centroids.len() as u64);
    for c in centroids {
        w.raw(c.id.as_bytes());
        w.varint(c.vector.len() as u64);
        floats.extend_from_slice(&c.vector);
        floats.push(c.strength);
        w.varint(c.label_tokens.len() as u64);
        for t in &c.label_tokens {
            w.bytes(t.as_bytes());
        }
        w.varint(c.engram_ids.len() as u64);
        for id in &c.engram_ids {
            // ordinal + 1; 0 = id not in the hippocampus (stored inline).
            match ord.get(id) {
                Some(&i) => w.varint(i as u64 + 1),
                None => {
                    w.varint(0);
                    w.raw(id.as_bytes());
                }
            }
        }
    }
    pack.section("sem.centroids", w.finish(), Store::Compress);
    pack.section("sem.centroid_f32", shuffled_f32(&floats), Store::Compress);
    Ok(())
}

/// Engram id -> ordinal (first occurrence), for columns keyed by engram id.
struct EngramOrdinals(HashMap<Uuid, u32>);

impl EngramOrdinals {
    fn new(engrams: &[Engram]) -> Self {
        let mut m = HashMap::with_capacity(engrams.len());
        for (i, e) in engrams.iter().enumerate() {
            m.entry(e.id).or_insert(i as u32);
        }
        Self(m)
    }

    /// One id: ordinal + 1, or 0 followed by the raw id.
    fn write_id(&self, w: &mut ColWriter, id: &Uuid) {
        match self.0.get(id) {
            Some(&o) => w.varint(u64::from(o) + 1),
            None => {
                w.varint(0);
                w.raw(id.as_bytes());
            }
        }
    }

    /// An unordered id set: known ids as sorted ordinal deltas, the rest raw.
    fn write_set<'a>(&self, w: &mut ColWriter, ids: impl Iterator<Item = &'a Uuid>) {
        let mut known: Vec<u32> = Vec::new();
        let mut other: Vec<&Uuid> = Vec::new();
        for id in ids {
            match self.0.get(id) {
                Some(&o) => known.push(o),
                None => other.push(id),
            }
        }
        known.sort_unstable();
        other.sort_unstable();
        w.varint(known.len() as u64);
        let mut prev = 0u32;
        for o in known {
            w.varint(u64::from(o - prev));
            prev = o;
        }
        w.varint(other.len() as u64);
        for id in other {
            w.raw(id.as_bytes());
        }
    }
}

fn read_id(r: &mut ColReader<'_>, engrams: &[Engram]) -> Result<Uuid> {
    match r.varint()? {
        0 => read_uuid(r),
        o => engrams
            .get(o as usize - 1)
            .map(|e| e.id)
            .ok_or_else(|| Error::Store("FLCT5 column references a missing engram".into())),
    }
}

fn read_id_set(r: &mut ColReader<'_>, engrams: &[Engram]) -> Result<Vec<Uuid>> {
    let n = r.len()?;
    let mut out = Vec::with_capacity(n);
    let mut prev = 0u64;
    for _ in 0..n {
        prev += r.varint()?;
        out.push(
            engrams
                .get(prev as usize)
                .map(|e| e.id)
                .ok_or_else(|| Error::Store("FLCT5 id set references a missing engram".into()))?,
        );
    }
    let m = r.len()?;
    for _ in 0..m {
        out.push(read_uuid(r)?);
    }
    Ok(out)
}

/// Amygdala salience tags: engram ordinals, weights and decay rates as value-table columns.
fn write_amygdala(
    pack: &mut PackWriter,
    amygdala: &crate::amygdala::Amygdala,
    ords: &EngramOrdinals,
) -> Result<()> {
    let mut w = ColWriter::new();
    w.varint(amygdala.tags.len() as u64);
    for t in &amygdala.tags {
        ords.write_id(&mut w, &t.engram_id);
    }
    let weights: Vec<f32> = amygdala.tags.iter().map(|t| t.weight).collect();
    let decay: Vec<f32> = amygdala.tags.iter().map(|t| t.decay_rate).collect();
    dict_f32(&mut w, &weights);
    dict_f32(&mut w, &decay);
    pack.section("amygdala", w.finish(), Store::Compress);
    Ok(())
}

fn read_amygdala(pack: &PackReader<'_>, engrams: &[Engram]) -> Result<crate::amygdala::Amygdala> {
    let raw = pack.get("amygdala")?;
    let mut r = ColReader::new(&raw, "amygdala");
    let n = r.len()?;
    let mut ids = Vec::with_capacity(n);
    for _ in 0..n {
        ids.push(read_id(&mut r, engrams)?);
    }
    let weights = read_dict_f32(&mut r, n, "amygdala")?;
    let decay = read_dict_f32(&mut r, n, "amygdala")?;
    r.expect_end()?;
    Ok(crate::amygdala::Amygdala {
        tags: ids
            .into_iter()
            .zip(weights.into_iter().zip(decay))
            .map(
                |(engram_id, (weight, decay_rate))| crate::amygdala::SalienceTag {
                    engram_id,
                    weight,
                    decay_rate,
                },
            )
            .collect(),
    })
}

fn read_uuid(r: &mut ColReader<'_>) -> Result<Uuid> {
    let b = r.take(16)?;
    let mut a = [0u8; 16];
    a.copy_from_slice(b);
    Ok(Uuid::from_bytes(a))
}

fn read_centroids(pack: &PackReader<'_>, engrams: &[Engram]) -> Result<Vec<SemanticCentroid>> {
    let raw = pack.get("sem.centroids")?;
    let mut r = ColReader::new(&raw, "sem.centroids");
    let fraw = pack.get("sem.centroid_f32")?;
    let n = r.len()?;
    let mut shapes = Vec::with_capacity(n);
    let mut total = 0usize;
    for _ in 0..n {
        let id = read_uuid(&mut r)?;
        let dim = r.len()?;
        total += dim + 1;
        let nl = r.len()?;
        let mut labels = Vec::with_capacity(nl);
        for _ in 0..nl {
            labels.push(r.string()?);
        }
        let ne = r.len()?;
        let mut ids = Vec::with_capacity(ne);
        for _ in 0..ne {
            let o = r.varint()?;
            if o == 0 {
                ids.push(read_uuid(&mut r)?);
            } else {
                let e = engrams.get(o as usize - 1).ok_or_else(|| {
                    Error::Store("FLCT5 sem.centroids references a missing engram".into())
                })?;
                ids.push(e.id);
            }
        }
        shapes.push((id, dim, labels, ids));
    }
    r.expect_end()?;
    let floats = unshuffled_f32(&fraw, total, "sem.centroid_f32")?;
    let mut off = 0usize;
    let mut out = Vec::with_capacity(n);
    for (id, dim, label_tokens, engram_ids) in shapes {
        let vector = floats[off..off + dim].to_vec();
        let strength = floats[off + dim];
        off += dim + 1;
        out.push(SemanticCentroid {
            id,
            vector,
            label_tokens,
            strength,
            engram_ids,
        });
    }
    Ok(out)
}

/// Synapses as columns of neuron ordinals (from: delta to the previous synapse; to: delta to
/// `from`), weight and readiness through a value table, region bytes and co-activation
/// counts. The region map is one byte per table neuron (0 = no region recorded).
fn write_graph(pack: &mut PackWriter, graph: &BrainGraph, table: &mut NeuronTable) -> Result<()> {
    let syn = &graph.synapses;
    let mut ends = ColWriter::new();
    let mut regions = ColWriter::new();
    let mut coact = ColWriter::new();
    let mut weights = Vec::with_capacity(syn.len());
    let mut ready = Vec::with_capacity(syn.len());
    ends.varint(syn.len() as u64);
    let mut prev_from = 0i64;
    for s in syn {
        let f = i64::from(table.intern(s.from));
        let t = i64::from(table.intern(s.to));
        ends.zigzag(f - prev_from);
        ends.zigzag(t - f);
        prev_from = f;
        regions.u8(region_code(s.region));
        coact.varint(u64::from(s.co_activations));
        weights.push(s.weight);
        ready.push(s.plasticity_ready);
    }
    let mut wv = ColWriter::new();
    dict_f32(&mut wv, &weights);
    dict_f32(&mut wv, &ready);
    // Region map: one byte per table neuron. Neurons absent from the table so far are
    // interned in sorted order, so the byte column covers every key. One lookup per key.
    let mut map = vec![0u8; table.ids.len()];
    let mut missing: Vec<(NeuronId, u8)> = Vec::new();
    for (n, r) in &graph.neuron_regions {
        match table.ord.get(n) {
            Some(&o) => map[o as usize] = region_code(*r),
            None => missing.push((*n, region_code(*r))),
        }
    }
    missing.sort_unstable_by_key(|m| m.0);
    for (n, code) in missing {
        let o = table.intern(n);
        debug_assert_eq!(o as usize, map.len());
        map.push(code);
    }
    let mut mapw = ColWriter::new();
    mapw.varint(map.len() as u64);
    mapw.raw(&map);
    pack.section("graph.ends", ends.finish(), Store::Compress);
    pack.section("graph.region", regions.finish(), Store::Compress);
    pack.section("graph.coact", coact.finish(), Store::Compress);
    pack.section("graph.values", wv.finish(), Store::Compress);
    pack.section("graph.neuron_regions", mapw.finish(), Store::Compress);
    Ok(())
}

fn read_graph(pack: &PackReader<'_>, table: &NeuronTable) -> Result<BrainGraph> {
    let ends = pack.get("graph.ends")?;
    let mut er = ColReader::new(&ends, "graph.ends");
    let n = er.len()?;
    let regions = pack.get("graph.region")?;
    let coact = pack.get("graph.coact")?;
    let values = pack.get("graph.values")?;
    let mut cr = ColReader::new(&coact, "graph.coact");
    let mut vr = ColReader::new(&values, "graph.values");
    if regions.len() != n {
        return Err(Error::Store("FLCT5 graph.region length mismatch".into()));
    }
    let weights = read_dict_f32(&mut vr, n, "graph.values")?;
    let ready = read_dict_f32(&mut vr, n, "graph.values")?;
    vr.expect_end()?;
    let mut synapses = Vec::with_capacity(n);
    let mut prev_from = 0i64;
    for i in 0..n {
        let f = prev_from + er.zigzag()?;
        let t = f + er.zigzag()?;
        prev_from = f;
        if f < 0 || t < 0 {
            return Err(Error::Store(
                "FLCT5 graph.ends has a negative ordinal".into(),
            ));
        }
        synapses.push(Synapse {
            from: table.get(f as u64, "graph.ends")?,
            to: table.get(t as u64, "graph.ends")?,
            weight: weights[i],
            region: region_from(regions[i])?,
            plasticity_ready: ready[i],
            co_activations: u32::try_from(cr.varint()?)
                .map_err(|_| Error::Store("FLCT5 graph.coact overflows".into()))?,
        });
    }
    er.expect_end()?;
    cr.expect_end()?;
    let map = pack.get("graph.neuron_regions")?;
    let mut mr = ColReader::new(&map, "graph.neuron_regions");
    let len = mr.len()?;
    let bytes = mr.take(len)?;
    mr.expect_end()?;
    if len > table.ids.len() {
        return Err(Error::Store(
            "FLCT5 graph.neuron_regions is longer than the table".into(),
        ));
    }
    let mut neuron_regions = HashMap::new();
    for (i, &b) in bytes.iter().enumerate() {
        if b != 0 {
            neuron_regions.insert(table.ids[i], region_from(b)?);
        }
    }
    Ok(BrainGraph::from_parts(synapses, neuron_regions))
}

/// Cortex: token strengths keyed by table ordinal; the rest as bincode.
fn write_cortex(
    pack: &mut PackWriter,
    cortex: &crate::cortex::Cortex,
    table: &mut NeuronTable,
    ords: &EngramOrdinals,
) -> Result<()> {
    let mut entries: Vec<(u32, f32)> = cortex
        .token_strength
        .iter()
        .map(|(n, v)| (table.intern(*n), *v))
        .collect();
    entries.sort_unstable_by_key(|e| e.0);
    let mut w = ColWriter::new();
    w.varint(entries.len() as u64);
    let mut prev = 0u32;
    let mut vals = Vec::with_capacity(entries.len());
    for (o, v) in &entries {
        w.varint(u64::from(o - prev));
        prev = *o;
        vals.push(*v);
    }
    dict_f32(&mut w, &vals);
    let mut elig = ColWriter::new();
    ords.write_set(&mut elig, cortex.eligibility.tags.iter());
    let rest = crate::cortex::Cortex {
        token_strength: HashMap::new(),
        eligibility: Default::default(),
        ..cortex.clone()
    };
    pack.section("cortex.eligibility", elig.finish(), Store::Compress);
    pack.section("cortex.tokens", w.finish(), Store::Compress);
    pack.section("cortex", bincode_of(&rest)?, Store::Compress);
    Ok(())
}

fn read_cortex(
    pack: &PackReader<'_>,
    table: &NeuronTable,
    engrams: &[Engram],
) -> Result<crate::cortex::Cortex> {
    let mut cortex: crate::cortex::Cortex = from_bincode(&pack.get("cortex")?, "cortex")?;
    let raw = pack.get("cortex.eligibility")?;
    let mut er = ColReader::new(&raw, "cortex.eligibility");
    cortex.eligibility.tags = read_id_set(&mut er, engrams)?.into_iter().collect();
    er.expect_end()?;
    let raw = pack.get("cortex.tokens")?;
    let mut r = ColReader::new(&raw, "cortex.tokens");
    let n = r.len()?;
    let mut ords = Vec::with_capacity(n);
    let mut prev = 0u64;
    for _ in 0..n {
        prev += r.varint()?;
        ords.push(prev);
    }
    let vals = read_dict_f32(&mut r, n, "cortex.tokens")?;
    r.expect_end()?;
    cortex.token_strength = HashMap::with_capacity(n);
    for (o, v) in ords.into_iter().zip(vals) {
        cortex
            .token_strength
            .insert(table.get(o, "cortex.tokens")?, v);
    }
    Ok(cortex)
}

/// The dentate window of recent separations. An entry whose lists are an engram's own
/// (text EC prefix, DG, CA3) is stored as that engram's ordinal.
fn write_recent_separations(
    pack: &mut PackWriter,
    recent: &[SeparationResult],
    hippocampus: &Hippocampus,
    table: &mut NeuronTable,
) -> Result<()> {
    let engrams = &hippocampus.engrams;
    let mut w = ColWriter::new();
    w.varint(recent.len() as u64);
    for s in recent {
        let found = engrams.iter().rposition(|e| {
            e.dg_neurons == s.dg_neurons
                && e.neurons == s.ca3_neurons
                && e.ec_neurons.len() >= s.ec_neurons.len()
                && e.ec_neurons[..s.ec_neurons.len()] == s.ec_neurons[..]
        });
        match found {
            Some(i) => {
                w.varint(i as u64 + 1);
                w.varint(s.ec_neurons.len() as u64);
            }
            None => {
                w.varint(0);
                for list in [&s.ec_neurons, &s.dg_neurons, &s.ca3_neurons] {
                    w.varint(list.len() as u64);
                    for n in list {
                        w.varint(u64::from(table.intern(*n)));
                    }
                }
            }
        }
        w.f32(s.separation_index);
        w.f32(s.max_overlap_before);
        w.f32(s.max_overlap_after);
        w.varint(u64::from(s.separators_added));
        w.varint(s.token_count as u64);
    }
    pack.section("recent_separations", w.finish(), Store::Compress);
    Ok(())
}

fn read_recent_separations(
    pack: &PackReader<'_>,
    engrams: &[Engram],
    table: &NeuronTable,
) -> Result<Vec<SeparationResult>> {
    let raw = pack.get("recent_separations")?;
    let mut r = ColReader::new(&raw, "recent_separations");
    let n = r.len()?;
    let mut out = Vec::with_capacity(n);
    for _ in 0..n {
        let o = r.varint()?;
        let (ec, dg, ca3) = if o == 0 {
            let mut lists: [Vec<NeuronId>; 3] = Default::default();
            for list in lists.iter_mut() {
                let len = r.len()?;
                for _ in 0..len {
                    list.push(table.get(r.varint()?, "recent_separations")?);
                }
            }
            let [a, b, c] = lists;
            (a, b, c)
        } else {
            let e = engrams.get(o as usize - 1).ok_or_else(|| {
                Error::Store("FLCT5 recent_separations references a missing engram".into())
            })?;
            let k = r.len()?;
            if k > e.ec_neurons.len() {
                return Err(Error::Store(
                    "FLCT5 recent_separations EC prefix too long".into(),
                ));
            }
            (
                e.ec_neurons[..k].to_vec(),
                e.dg_neurons.clone(),
                e.neurons.clone(),
            )
        };
        out.push(SeparationResult {
            ec_neurons: ec,
            dg_neurons: dg,
            ca3_neurons: ca3,
            separation_index: r.f32()?,
            max_overlap_before: r.f32()?,
            max_overlap_after: r.f32()?,
            separators_added: u32::try_from(r.varint()?)
                .map_err(|_| Error::Store("FLCT5 recent_separations overflow".into()))?,
            token_count: r.len()?,
        });
    }
    r.expect_end()?;
    Ok(out)
}

fn read_hippocampus(
    pack: &PackReader<'_>,
) -> Result<(Hippocampus, HashMap<Uuid, vq::VectorCode>, u64, u8)> {
    let meta = pack.get("hip.meta")?;
    let mut m = ColReader::new(&meta, "hip.meta");
    let n = m.len()?;
    let gv = m.u8()?;
    if gv != genome::GENOME_VERSION {
        return Err(Error::Store(format!(
            "FLCT5 engram genome version {gv} is not supported by this build"
        )));
    }
    let codec = m.u8()?;
    let seed = m.u64()?;
    let nl = m.len()?;
    let mut lives = Vec::with_capacity(nl);
    for _ in 0..nl {
        lives.push(read_uuid(&mut m)?);
    }
    let expect_digest = m.u64()?;
    m.expect_end()?;
    let rag_index: HashMap<String, Uuid> = from_bincode(&pack.get("hip.rag")?, "hip.rag")?;

    let life_col = pack.get("hip.life")?;
    let id_col = pack.get("hip.id")?;
    let genome_col = pack.get("hip.genome")?;
    let explicit_col = pack.get("hip.explicit")?;
    let tick_col = pack.get("hip.tick")?;
    let small_col = pack.get("hip.small")?;
    let content_col = pack.get("hip.content")?;
    let context_col = pack.get("hip.context")?;
    let opt_col = pack.get("hip.optional")?;
    let vkind_col = pack.get("hip.vkind")?;
    let vexact_col = pack.get("hip.vexact")?;
    let sep_index = unshuffled_f32(&pack.get("hip.sep_index")?, n, "hip.sep_index")?;
    let salience = unshuffled_f32(&pack.get("hip.salience")?, n, "hip.salience")?;
    let hint = unshuffled_f32(&pack.get("hip.hint")?, n, "hip.hint")?;
    if id_col.len() != n * 16 || genome_col.len() != n || vkind_col.len() != n {
        return Err(Error::Store(
            "FLCT5 engram columns disagree on the count".into(),
        ));
    }
    let mut codes = read_codes(pack)?.into_iter();
    let mut lr = ColReader::new(&life_col, "hip.life");
    let mut xr = ColReader::new(&explicit_col, "hip.explicit");
    let mut tr = ColReader::new(&tick_col, "hip.tick");
    let mut sr = ColReader::new(&small_col, "hip.small");
    let mut cr = ColReader::new(&content_col, "hip.content");
    let mut kr = ColReader::new(&context_col, "hip.context");
    let mut orr = ColReader::new(&opt_col, "hip.optional");
    let mut ver = ColReader::new(&vexact_col, "hip.vexact");
    let mut ir = ColReader::new(&id_col, "hip.id");

    let mut engrams = Vec::with_capacity(n);
    let mut by_engram = HashMap::new();
    let mut digest = Digest::default();
    let mut tick = 0u64;
    for i in 0..n {
        let id = read_uuid(&mut ir)?;
        let life_id = *lives
            .get(lr.len()?)
            .ok_or_else(|| Error::Store("FLCT5 hip.life index out of range".into()))?;
        let g = Genome::from_byte(genome_col[i])
            .ok_or_else(|| Error::Store("FLCT5 hip.genome has an unknown genome".into()))?;
        tick = tick.wrapping_add(tr.zigzag()? as u64);
        let stage = sr.u8()?;
        let replay = u32::try_from(sr.varint()?)
            .map_err(|_| Error::Store("FLCT5 hip.small overflow".into()))?;
        let is_core = sr.u8()? != 0;
        let content = cr.string()?;
        let context = kr.string()?;
        let mask = orr.u8()?;
        let outcome = if mask & 1 != 0 {
            Some(orr.string()?)
        } else {
            None
        };
        let agent_id = if mask & 2 != 0 {
            Some(orr.string()?)
        } else {
            None
        };
        let tenant_id = if mask & 4 != 0 {
            Some(orr.string()?)
        } else {
            None
        };
        let rag = if mask & 8 != 0 {
            Some(from_bincode(orr.bytes()?, "hip.optional")?)
        } else {
            None
        };
        let provenance = if mask & 16 != 0 {
            Some(from_bincode(orr.bytes()?, "hip.optional")?)
        } else {
            None
        };
        let semantic_vector = match vkind_col[i] {
            0 => None,
            1 => {
                let code = codes.next().ok_or_else(|| {
                    Error::Store("FLCT5 has fewer vector codes than engrams use".into())
                })?;
                let v = code.decode(seed);
                by_engram.insert(id, code);
                Some(v)
            }
            2 => {
                let d = ver.len()?;
                let mut v = Vec::with_capacity(d);
                for _ in 0..d {
                    v.push(ver.f32()?);
                }
                Some(v)
            }
            other => {
                return Err(Error::Store(format!(
                    "FLCT5 hip.vkind has unknown vector kind {other}"
                )))
            }
        };
        let mut engram = Engram {
            id,
            life_id,
            neurons: Vec::new(),
            ec_neurons: Vec::new(),
            dg_neurons: Vec::new(),
            separation_index: sep_index[i],
            episode: Episode {
                content,
                context,
                outcome,
                salience_hint: hint[i],
                semantic_vector,
                agent_id,
                tenant_id,
                rag,
                provenance,
            },
            salience: salience[i],
            encoded_at_tick: tick,
            encoded_at_stage: stage,
            replay_count: replay,
            is_core,
        };
        if g == Genome::Explicit {
            let mut lists: [Vec<NeuronId>; 3] = Default::default();
            for list in lists.iter_mut() {
                let len = xr.len()?;
                list.reserve(len);
                for _ in 0..len {
                    list.push(NeuronId(xr.u64()?));
                }
            }
            let [ec, dg, ca3] = lists;
            engram.ec_neurons = ec;
            engram.dg_neurons = dg;
            engram.neurons = ca3;
        } else {
            let text = genome::text_code(&engram, codec);
            let d = genome::derive(&engram, codec, g, &text);
            engram.ec_neurons = d.ec;
            engram.dg_neurons = d.dg;
            engram.neurons = d.ca3;
            digest.add(
                &engram.id,
                [&engram.ec_neurons, &engram.dg_neurons, &engram.neurons],
            );
        }
        engrams.push(engram);
    }
    for r in [&lr, &xr, &tr, &sr, &cr, &kr, &orr, &ver] {
        r.expect_end()?;
    }
    if codes.next().is_some() {
        return Err(Error::Store(
            "FLCT5 has more vector codes than engrams use".into(),
        ));
    }
    if digest.value() != expect_digest {
        return Err(Error::Store(
            "FLCT5 engram genomes re-grew different neuron ids than the writer verified \
             (neuron derivation changed between builds); refusing to load"
                .into(),
        ));
    }
    Ok((Hippocampus { engrams, rag_index }, by_engram, seed, codec))
}

fn read_semantic(pack: &PackReader<'_>, engrams: &[Engram], codec: u8) -> Result<SemanticField> {
    let links = pack.get("sem.links")?;
    if links.len() != engrams.len() {
        return Err(Error::Store("FLCT5 sem.links length mismatch".into()));
    }
    let raw = pack.get("sem.exceptions")?;
    let mut r = ColReader::new(&raw, "sem.exceptions");
    let dimension = u16::try_from(r.u32()?)
        .map_err(|_| Error::Store("FLCT5 semantic dimension overflows".into()))?;
    let mut field = SemanticField {
        dimension,
        ..SemanticField::default()
    };
    for (e, &flags) in engrams.iter().zip(links.iter()) {
        if flags & 1 != 0 {
            let v = e.episode.semantic_vector.clone().ok_or_else(|| {
                Error::Store("FLCT5 sem.links points at an engram without a vector".into())
            })?;
            if flags & 2 != 0 {
                field.ec_semantic_neurons.insert(
                    e.id,
                    crate::semantic::project_to_ec_neurons(&v, e.life_id, e.id, codec),
                );
            }
            field.engram_vectors.insert(e.id, v);
        }
    }
    let nv = r.len()?;
    for _ in 0..nv {
        let id = read_uuid(&mut r)?;
        let d = r.len()?;
        let mut v = Vec::with_capacity(d);
        for _ in 0..d {
            v.push(r.f32()?);
        }
        field.engram_vectors.insert(id, v);
    }
    let ne = r.len()?;
    for _ in 0..ne {
        let id = read_uuid(&mut r)?;
        let d = r.len()?;
        let mut list = Vec::with_capacity(d);
        for _ in 0..d {
            list.push(NeuronId(r.u64()?));
        }
        field.ec_semantic_neurons.insert(id, list);
    }
    r.expect_end()?;
    field.centroids = read_centroids(pack, engrams)?;
    Ok(field)
}

/// Decode an FLCT5 pack into a brain (WAL sequence and fencing identity come from the
/// manifest and are applied by the caller).
pub fn read_pack(bytes: &[u8], wal_seq: u64) -> Result<FluctlightBrain> {
    let pack = PackReader::open(bytes)?;
    let generic = |name: &str| -> Result<std::borrow::Cow<'_, [u8]>> { pack.get(name) };
    let (hippocampus, codes, seed, codec) = read_hippocampus(&pack)?;
    let speakers = read_speakers(&pack, &hippocampus.engrams)?;
    let mut table = NeuronTable::from_engrams(&hippocampus.engrams);
    let extra = pack.get("neurons.extra")?;
    let mut xr = ColReader::new(&extra, "neurons.extra");
    let nx = xr.len()?;
    for _ in 0..nx {
        let n = NeuronId(xr.u64()?);
        if table.ord.contains_key(&n) {
            return Err(Error::Store(
                "FLCT5 neurons.extra repeats a table neuron".into(),
            ));
        }
        table.intern(n);
    }
    xr.expect_end()?;
    let semantic = read_semantic(&pack, &hippocampus.engrams, codec)?;
    let graph = read_graph(&pack, &table)?;
    let cortex = read_cortex(&pack, &table, &hippocampus.engrams)?;
    let amygdala = read_amygdala(&pack, &hippocampus.engrams)?;
    let recent = read_recent_separations(&pack, &hippocampus.engrams, &table)?;
    let life: crate::life::LifeState = from_bincode(&generic("life")?, "life")?;
    let mut brain = FluctlightBrain::from_snapshot(
        wal_seq,
        life,
        from_bincode(&generic("development")?, "development")?,
        from_bincode(&generic("neuromodulators")?, "neuromodulators")?,
        graph,
        hippocampus,
        cortex,
        amygdala,
        from_bincode(&generic("prefrontal")?, "prefrontal")?,
        from_bincode(&generic("core_memories")?, "core_memories")?,
        from_bincode(&generic("autonomic")?, "autonomic")?,
        recent,
        semantic,
    );
    brain.attention_schema = from_bincode(&generic("attention_schema")?, "attention_schema")?;
    brain.predictive_loop = from_bincode(&generic("predictive_loop")?, "predictive_loop")?;
    brain.worldview = from_bincode(&generic("worldview")?, "worldview")?;
    brain.global_workspace = from_bincode(&generic("global_workspace")?, "global_workspace")?;
    brain.connectome = from_bincode(&generic("connectome")?, "connectome")?;
    brain.muon = from_bincode(&generic("muon")?, "muon")?;
    brain.tau = from_bincode(&generic("tau")?, "tau")?;
    brain.swarm = from_bincode(&generic("swarm")?, "swarm")?;
    brain.vector_codes.seed = Some(seed);
    brain.vector_codes.by_engram = codes;
    if let Some(speakers) = speakers {
        brain
            .calm
            .get_mut()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .seed_speakers(speakers);
    }
    Ok(brain)
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    /// Deterministic 768-d vector with topic structure (shared direction per topic).
    pub(crate) fn topic_vector(topic: u64, i: u64) -> Vec<f32> {
        let mut s = topic.wrapping_mul(0x9E37_79B9_7F4A_7C15) ^ 0xA5A5;
        let mut t = i.wrapping_mul(0xBF58_476D_1CE4_E5B9) ^ 0x5A5A;
        (0..768)
            .map(|_| {
                s = s
                    .wrapping_mul(6364136223846793005)
                    .wrapping_add(1442695040888963407);
                t = t
                    .wrapping_mul(6364136223846793005)
                    .wrapping_add(1442695040888963407);
                ((s >> 40) as f32 / (1u64 << 24) as f32 - 0.5)
                    + 0.3 * ((t >> 40) as f32 / (1u64 << 24) as f32 - 0.5)
            })
            .collect()
    }

    pub(crate) fn sample_brain(n: u64) -> FluctlightBrain {
        let mut brain = FluctlightBrain::new();
        let names = ["Caroline", "Melanie", "Jon", "Gina"];
        let things = [
            "pottery class",
            "camping trip",
            "adoption agency",
            "dance studio",
        ];
        for i in 0..n {
            let mut ep = Episode::new(
                format!(
                    "{}: I went to the {} again, turn {i}",
                    names[(i % 4) as usize],
                    things[((i / 3) % 4) as usize]
                ),
                "session",
                0.5,
            );
            if i % 5 != 4 {
                ep.semantic_vector = Some(topic_vector(i % 7, i));
            }
            if i % 11 == 3 {
                ep.outcome = Some("good".into());
                ep.agent_id = Some("agent-a".into());
            }
            brain.experience(ep).unwrap();
        }
        brain.sleep().unwrap();
        brain
    }

    #[test]
    fn engram_checks_do_not_depend_on_thread_count() {
        let mut brain = FluctlightBrain::new();
        let words = [
            "river", "violin", "garden", "ledger", "harbor", "canvas", "orbit",
        ];
        for i in 0..260u64 {
            let mut ep = Episode::new(
                format!(
                    "entry {i} mentions {} beside {} code {}",
                    words[(i % 7) as usize],
                    words[((i / 7) % 7) as usize],
                    i * 7919
                ),
                "session",
                0.5,
            );
            if i % 9 != 4 {
                ep.semantic_vector = Some(topic_vector(i % 7, i));
            }
            brain.experience(ep).unwrap();
        }
        assert_eq!(brain.hippocampus.engrams.len(), 260);
        // Make the checks disagree from engram to engram: hand-edited ensembles (explicit
        // genome), a vector changed after it was coded, and a field vector that differs.
        brain.hippocampus.engrams[7].neurons.reverse();
        brain.hippocampus.engrams[130].ec_neurons.pop();
        if let Some(v) = brain.hippocampus.engrams[201]
            .episode
            .semantic_vector
            .as_mut()
        {
            v[0] += 1.0;
        }
        let id = brain.hippocampus.engrams[90].id;
        let mut v = brain.semantic.engram_vectors.get(&id).unwrap().to_vec();
        v[1] += 1.0;
        brain.semantic.engram_vectors.insert(id, v);
        let codec = brain.life.neuron_codec;
        let seed = brain.vector_codes.seed.unwrap();
        let (one, table) = engram_checks(&brain, codec, seed, 1);
        assert_eq!(
            table.ids,
            NeuronTable::from_engrams(&brain.hippocampus.engrams).ids
        );
        assert_eq!(one.len(), 260);
        assert_eq!(one[7].genome, Genome::Explicit);
        assert_eq!(one[130].genome, Genome::Explicit);
        assert!(!one[201].coded);
        assert_eq!(one[90].sem_flags, 0);
        assert!(one.iter().filter(|c| c.coded).count() > 150);
        assert!(one.iter().filter(|c| c.sem_flags == 3).count() > 150);
        for threads in [2, 3, 4, 7] {
            let (checks, t) = engram_checks(&brain, codec, seed, threads);
            assert_eq!(checks, one, "{threads}");
            assert_eq!(t.ids, table.ids, "{threads}");
            assert_eq!(t.derived_len, table.derived_len);
        }
    }

    fn assert_same(a: &FluctlightBrain, b: &FluctlightBrain) {
        assert_eq!(a.hippocampus.engrams, b.hippocampus.engrams);
        assert_eq!(a.hippocampus.rag_index, b.hippocampus.rag_index);
        assert_eq!(a.graph.synapses, b.graph.synapses);
        assert_eq!(a.graph.neuron_regions, b.graph.neuron_regions);
        assert_eq!(a.semantic, b.semantic);
        assert_eq!(a.recent_separations, b.recent_separations);
        assert_eq!(a.cortex.token_strength, b.cortex.token_strength);
        assert_eq!(a.cortex.eligibility.tags, b.cortex.eligibility.tags);
        assert_eq!(a.cortex.facts, b.cortex.facts);
        assert_eq!(a.amygdala.tags, b.amygdala.tags);
        assert_eq!(a.life.life_id, b.life.life_id);
        assert_eq!(
            bincode::serialize(&a.development).unwrap(),
            bincode::serialize(&b.development).unwrap()
        );
    }

    #[test]
    fn pack_roundtrip_is_lossless_and_elides_every_standard_genome() {
        let brain = sample_brain(60);
        let (bytes, stats) = write_pack(&brain).unwrap();
        assert_eq!(stats.engrams, brain.hippocampus.engrams.len());
        assert_eq!(
            stats.explicit_genomes, 0,
            "standard writes must re-grow exactly"
        );
        assert!(stats.coded_vectors > 0);
        assert_eq!(stats.exact_vectors, 0);
        let back = read_pack(&bytes, brain.wal_seq).unwrap();
        assert_same(&brain, &back);
        // A pack written from the decoded brain is byte-identical (codes are carried over,
        // never re-encoded).
        let (again, _) = write_pack(&back).unwrap();
        let back2 = read_pack(&again, brain.wal_seq).unwrap();
        assert_same(&back, &back2);
    }

    #[test]
    fn edited_ensembles_are_written_explicitly() {
        let mut brain = sample_brain(20);
        let extra = NeuronId(0xDEAD_BEEF);
        brain.hippocampus.engrams[3].neurons.push(extra);
        brain.hippocampus.engrams[5].dg_neurons.clear();
        brain.hippocampus.engrams[7].ec_neurons.reverse();
        let (bytes, stats) = write_pack(&brain).unwrap();
        assert_eq!(stats.explicit_genomes, 3);
        let back = read_pack(&bytes, 0).unwrap();
        assert_same(&brain, &back);
    }

    #[test]
    fn vectors_not_ingested_through_the_code_stay_exact() {
        let mut brain = sample_brain(10);
        let edited = brain.hippocampus.engrams[1].id;
        brain.hippocampus.engrams[1].episode.semantic_vector = Some(vec![0.25; 768]);
        brain
            .vector_codes
            .by_engram
            .remove(&brain.hippocampus.engrams[2].id);
        let (bytes, stats) = write_pack(&brain).unwrap();
        assert_eq!(stats.exact_vectors, 2);
        let back = read_pack(&bytes, 0).unwrap();
        assert_same(&brain, &back);
        let e = back
            .hippocampus
            .engrams
            .iter()
            .find(|e| e.id == edited)
            .unwrap();
        assert_eq!(
            e.episode.semantic_vector.as_deref(),
            Some(&[0.25f32; 768][..])
        );
    }

    /// The same brain opened from a v4 checkpoint and from a v5 one recalls identically
    /// (ids and activation bits), with and without cue vectors.
    #[test]
    fn recall_after_pack_roundtrip_matches_v4_roundtrip() {
        const MAX_SCORE_ULPS: i64 = 16;
        let brain = sample_brain(40);
        let dir = tempfile::tempdir().unwrap();
        let (v4, v5) = (dir.path().join("v4"), dir.path().join("v5"));
        crate::manifest::save_dir_as(&brain, &v4, 4).unwrap();
        crate::manifest::save_dir_as(&brain, &v5, 5).unwrap();
        let mut brain = crate::manifest::load_v4_dir(&v4).unwrap();
        let mut back = crate::manifest::load_v4_dir(&v5).unwrap();
        brain.warm_fabric_runtime();
        back.warm_fabric_runtime();
        for (q, v) in [
            ("pottery class", Some(topic_vector(2, 99))),
            ("Melanie camping", None),
            ("adoption", Some(topic_vector(5, 7))),
        ] {
            let a = brain.activate_scoped(q, v.as_deref(), None, 5);
            let b = back.activate_scoped(q, v.as_deref(), None, 5);
            let ids = |r: &crate::types::ActivationResult| {
                r.recalls.iter().map(|x| x.engram_id).collect::<Vec<_>>()
            };
            assert_eq!(ids(&a), ids(&b), "recall differs for {q:?}");
            // Same engrams in the same order; scores may differ in the last bits. The two
            // loads rebuild their maps in different insertion orders, and the activation wave
            // sums floats in map order: over 600 queries on 200 random brains, 31 scores
            // differed, by at most 4 ulps, and the ranking never did.
            for (x, y) in a.recalls.iter().zip(&b.recalls) {
                let ulps = (i64::from(x.activation.to_bits() as i32)
                    - i64::from(y.activation.to_bits() as i32))
                .abs();
                assert!(
                    ulps <= MAX_SCORE_ULPS,
                    "score of {} differs by {ulps} ulps for {q:?}",
                    x.engram_id
                );
            }
        }
    }

    #[test]
    fn speaker_section_roundtrips_and_seeds_the_index() {
        let mut brain = sample_brain(40);
        // One engram whose text has no speaker.
        brain
            .experience(Episode::new("the room was quiet", "session", 0.5))
            .unwrap();
        let speakers = brain.calm_speakers();
        assert_eq!(speakers.len(), brain.hippocampus.engrams.len());
        assert!(speakers.iter().any(Option::is_none));
        assert!(speakers.iter().any(|s| s.as_deref() == Some("Melanie")));
        let (bytes, _) = write_pack(&brain).unwrap();
        let pack = PackReader::open(&bytes).unwrap();
        let map = read_speakers(&pack, &brain.hippocampus.engrams)
            .unwrap()
            .expect("hip.speaker written");
        for (e, sp) in brain.hippocampus.engrams.iter().zip(&speakers) {
            assert_eq!(map.get(&e.id), Some(sp), "{}", e.episode.content);
        }
        // The reopened brain's index starts from the stored speakers.
        let back = read_pack(&bytes, brain.wal_seq).unwrap();
        let life = back.life.life_id;
        {
            let mut index = back.calm.write().unwrap();
            index.sync(&back.hippocampus.engrams, life);
            index.assert_matches_fresh_build(&back.hippocampus.engrams, life);
            for (e, sp) in back.hippocampus.engrams.iter().zip(&speakers) {
                assert_eq!(index.speaker_of(&e.id), sp.as_deref());
            }
        }
        assert_eq!(back.calm_speakers(), speakers);
    }

    #[test]
    fn speaker_section_is_optional_and_checked() {
        let mut brain = FluctlightBrain::new();
        for t in ["Caroline: one", "Melanie: two", "three"] {
            brain.experience(Episode::new(t, "s", 0.5)).unwrap();
        }
        let engrams = &brain.hippocampus.engrams;
        let pack_with = |speakers: Option<Vec<u8>>| -> Vec<u8> {
            let mut w = PackWriter::new();
            w.section("other", vec![1, 2, 3], Store::Compress);
            if let Some(raw) = speakers {
                w.section("hip.speaker", raw, Store::Compress);
            }
            w.finish().0
        };
        // Absent: nothing to seed (the index parses the text).
        let bytes = pack_with(None);
        let pack = PackReader::open(&bytes).unwrap();
        assert!(read_speakers(&pack, engrams).unwrap().is_none());

        let mut w = PackWriter::new();
        write_speakers(&mut w, &brain.calm_speakers());
        let (good, _) = w.finish();
        let good = PackReader::open(&good).unwrap();
        assert_eq!(read_speakers(&good, engrams).unwrap().unwrap().len(), 3);
        // Wrong engram count, unknown name, trailing bytes: rejected.
        assert!(read_speakers(&good, &engrams[..2]).is_err());
        let encode = |names: &[&str], codes: &[u64], extra: bool| -> Vec<u8> {
            let mut w = ColWriter::new();
            w.varint(names.len() as u64);
            for n in names {
                w.bytes(n.as_bytes());
            }
            w.varint(codes.len() as u64);
            for &c in codes {
                w.varint(c);
            }
            if extra {
                w.varint(7);
            }
            w.finish()
        };
        for (raw, ok) in [
            (encode(&["Caroline", "Melanie"], &[1, 2, 0], false), true),
            (encode(&["Caroline"], &[1, 2, 0], false), false),
            (encode(&["Caroline", "Melanie"], &[1, 2, 0], true), false),
        ] {
            let bytes = pack_with(Some(raw));
            let pack = PackReader::open(&bytes).unwrap();
            assert_eq!(read_speakers(&pack, engrams).is_ok(), ok);
        }
    }

    #[test]
    fn damaged_pack_never_loads() {
        let brain = sample_brain(12);
        let (bytes, _) = write_pack(&brain).unwrap();
        for i in (0..bytes.len()).step_by(97) {
            let mut bad = bytes.clone();
            bad[i] ^= 0x01;
            // Either rejected, or (alignment padding only) decoded to the same brain.
            if let Ok(b) = read_pack(&bad, 0) {
                assert_same(&brain, &b);
            }
        }
        for cut in [1usize, 24, 100, bytes.len() / 2] {
            assert!(read_pack(&bytes[..bytes.len() - cut], 0).is_err());
        }
    }

    #[test]
    fn pack_is_much_smaller_than_v4_segments() {
        let brain = sample_brain(60);
        let dir = tempfile::tempdir().unwrap();
        let (v4, v5) = (dir.path().join("v4"), dir.path().join("v5"));
        crate::manifest::save_dir_as(&brain, &v4, 4).unwrap();
        crate::manifest::save_dir_as(&brain, &v5, 5).unwrap();
        let size = |p: &std::path::Path| -> u64 {
            let g = crate::manifest::active_generation_dir(p).unwrap();
            std::fs::read_dir(g)
                .unwrap()
                .map(|e| e.unwrap().metadata().unwrap().len())
                .sum()
        };
        let (a, b) = (size(&v4), size(&v5));
        assert!(b * 3 < a, "v5 {b} bytes vs v4 {a}");
    }
}
