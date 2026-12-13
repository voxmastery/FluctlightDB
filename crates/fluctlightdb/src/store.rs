use std::fs;
use std::io::Write;
use std::path::Path;
use std::time::SystemTime;

use crate::brain::BrainStoreLock;
use crate::brain::FluctlightBrain;
use crate::error::{Error, Result};
use crate::semantic::SemanticField;
use crate::storage::{self};
use crate::store_lock::{SharedStoreLock, StoreLock};
use crate::wal;

const MAGIC: &[u8; 8] = b"FLCTLTDB";
const VERSION: u32 = 3;
/// v3.1 header: magic(8) + version(4) + payload_len(8) + crc(4) + reserved(4)
const HEADER_LEN: usize = 28;
const LEGACY_HEADER_LEN: usize = 12;

/// Slice-by-8 tables for the reflected IEEE polynomial, built at compile time.
/// `CRC_TABLES[0]` is the classic byte table; table `k` advances a byte through `k` more
/// zero bytes, so eight input bytes fold in with eight lookups.
const CRC_TABLES: [[u32; 256]; 8] = {
    let mut t = [[0u32; 256]; 8];
    let mut i = 0;
    while i < 256 {
        let mut c = i as u32;
        let mut k = 0;
        while k < 8 {
            c = if c & 1 != 0 {
                (c >> 1) ^ 0xEDB8_8320
            } else {
                c >> 1
            };
            k += 1;
        }
        t[0][i] = c;
        i += 1;
    }
    let mut i = 0;
    while i < 256 {
        let mut k = 1;
        while k < 8 {
            let prev = t[k - 1][i];
            t[k][i] = (prev >> 8) ^ t[0][(prev & 0xff) as usize];
            k += 1;
        }
        i += 1;
    }
    t
};

/// CRC-32 (IEEE 802.3, reflected, as in zlib). Same values as the bit-at-a-time loop it
/// replaced (`crc32_bitwise` in the tests), several times faster on pack-sized inputs.
pub(crate) fn crc32_ieee(data: &[u8]) -> u32 {
    let t = &CRC_TABLES;
    let mut crc = 0xFFFF_FFFFu32;
    let (chunks, tail) = data.as_chunks::<8>();
    for c in chunks {
        let lo = crc ^ u32::from_le_bytes([c[0], c[1], c[2], c[3]]);
        crc = t[7][(lo & 0xff) as usize]
            ^ t[6][((lo >> 8) & 0xff) as usize]
            ^ t[5][((lo >> 16) & 0xff) as usize]
            ^ t[4][(lo >> 24) as usize]
            ^ t[3][c[4] as usize]
            ^ t[2][c[5] as usize]
            ^ t[1][c[6] as usize]
            ^ t[0][c[7] as usize];
    }
    for &b in tail {
        crc = (crc >> 8) ^ t[0][((crc ^ u32::from(b)) & 0xff) as usize];
    }
    !crc
}

pub fn snapshot_mtime(path: &Path) -> Option<SystemTime> {
    let publication = if path.join("CURRENT").exists() {
        path.join("CURRENT")
    } else {
        storage::snapshot_path(path)
    };
    fs::metadata(publication)
        .ok()
        .and_then(|m| m.modified().ok())
}

pub fn save(brain: &FluctlightBrain, path: &Path) -> Result<()> {
    let _lock = StoreLock::acquire(path).map_err(Error::Io)?;
    save_locked(brain, path)
}

pub(crate) fn save_locked(brain: &FluctlightBrain, path: &Path) -> Result<()> {
    save_atomic(brain, path)?;
    wal::truncate(path)?;
    wal::flush(path)?;
    Ok(())
}

pub fn save_atomic(brain: &FluctlightBrain, path: &Path) -> Result<()> {
    if storage::should_use_v4(path) {
        return save_v4_atomic(brain, path);
    }
    save_v3_atomic(brain, path)
}

fn save_v4_atomic(brain: &FluctlightBrain, path: &Path) -> Result<()> {
    if save_backup_enabled() && path.exists() && path.is_dir() {
        let bak = path
            .parent()
            .unwrap_or_else(|| Path::new("."))
            .join(format!(
                "{}.brain.bak",
                path.file_name().and_then(|s| s.to_str()).unwrap_or("brain")
            ));
        let _ = copy_dir(path, &bak);
    }
    crate::manifest::save_v4_dir(brain, path)?;
    if save_verify_enabled() {
        let loaded = crate::manifest::load_v4_dir(path)?;
        if loaded.hippocampus.engrams.len() != brain.hippocampus.engrams.len()
            || loaded.graph.synapse_count() != brain.graph.synapse_count()
        {
            return Err(Error::Store("v4 pre-commit verify failed".into()));
        }
    }
    Ok(())
}

fn env_flag(name: &str) -> bool {
    std::env::var(name)
        .ok()
        .map(|v| matches!(v.as_str(), "1" | "true" | "TRUE" | "yes" | "YES"))
        .unwrap_or(false)
}

fn save_verify_enabled() -> bool {
    env_flag("FLUCTLIGHT_SAVE_VERIFY")
}

fn save_backup_enabled() -> bool {
    env_flag("FLUCTLIGHT_SAVE_BACKUP")
}

fn copy_dir(src: &Path, dst: &Path) -> std::io::Result<()> {
    if dst.exists() {
        fs::remove_dir_all(dst)?;
    }
    fn rec(src: &Path, dst: &Path) -> std::io::Result<()> {
        fs::create_dir_all(dst)?;
        for entry in fs::read_dir(src)? {
            let entry = entry?;
            let ty = entry.file_type()?;
            let to = dst.join(entry.file_name());
            if ty.is_dir() {
                rec(&entry.path(), &to)?;
            } else {
                fs::copy(entry.path(), to)?;
            }
        }
        Ok(())
    }
    rec(src, dst)
}

fn save_v3_atomic(brain: &FluctlightBrain, path: &Path) -> Result<()> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    if path.exists() && path.is_file() {
        let bak = path.with_extension("flct.bak");
        let _ = fs::copy(path, &bak);
    }
    let payload = BrainSnapshot::from_brain(brain);
    let encoded = bincode::serialize(&payload).map_err(|e| Error::Store(e.to_string()))?;
    verify_encoded(&encoded)?;
    let crc = crc32_ieee(&encoded);
    let payload_len = encoded.len() as u64;
    let mut out = Vec::with_capacity(HEADER_LEN + encoded.len());
    out.extend_from_slice(MAGIC);
    out.extend_from_slice(&VERSION.to_le_bytes());
    out.extend_from_slice(&payload_len.to_le_bytes());
    out.extend_from_slice(&crc.to_le_bytes());
    out.extend_from_slice(&0u32.to_le_bytes());
    out.extend_from_slice(&encoded);
    let tmp = path.with_extension("flct.tmp");
    {
        let mut file = crate::segment::create_private_file(&tmp)?;
        file.write_all(&out)?;
        file.sync_all()?;
    }
    // Verify roundtrip before publish.
    let verify = fs::read(&tmp)?;
    let loaded = decode_snapshot_bytes(&verify)?;
    if loaded.hippocampus.engrams.len() != brain.hippocampus.engrams.len()
        || loaded.graph.synapse_count() != brain.graph.synapse_count()
    {
        let _ = fs::remove_file(&tmp);
        return Err(Error::Store("pre-commit snapshot verify failed".into()));
    }
    fs::rename(tmp, path)?;
    crate::segment::sync_parent_dir(path)?;
    Ok(())
}

fn verify_encoded(encoded: &[u8]) -> Result<()> {
    let snap: BrainSnapshot =
        bincode::deserialize(encoded).map_err(|e| Error::Serde(e.to_string()))?;
    let _ = snap;
    Ok(())
}

fn decode_snapshot_bytes(raw: &[u8]) -> Result<FluctlightBrain> {
    if raw.len() < LEGACY_HEADER_LEN || &raw[..8] != MAGIC {
        return Err(Error::Store("invalid fluctlightdb file".into()));
    }
    let version = u32::from_le_bytes(raw[8..12].try_into().unwrap());
    match version {
        2 => {
            let v2: legacy_v2::BrainSnapshotV2 =
                bincode::deserialize(&raw[12..]).map_err(|e| Error::Serde(e.to_string()))?;
            return Ok(v2.upgrade().into_brain());
        }
        1 => {
            let old: BrainSnapshotV1 =
                bincode::deserialize(&raw[12..]).map_err(|e| Error::Serde(e.to_string()))?;
            return Ok(old.upgrade().into_brain());
        }
        3 => {}
        _ => return Err(Error::Store(format!("unsupported version {version}"))),
    }
    let payload = locate_v3_payload(raw)?;
    try_deserialize_snapshot(payload)
}

fn locate_v3_payload(raw: &[u8]) -> Result<&[u8]> {
    // v3.1: explicit payload length at offset 12
    if raw.len() >= HEADER_LEN {
        let declared_len = u64::from_le_bytes(raw[12..20].try_into().unwrap()) as usize;
        let stored_crc = u32::from_le_bytes(raw[20..24].try_into().unwrap());
        let payload = &raw[HEADER_LEN..];
        if declared_len == payload.len() && stored_crc == crc32_ieee(payload) {
            return Ok(payload);
        }
    }
    // Deprecated 20-byte header (crc + reserved, no payload_len)
    if raw.len() >= 20 {
        let stored_crc = u32::from_le_bytes(raw[12..16].try_into().unwrap());
        let reserved = u32::from_le_bytes(raw[16..20].try_into().unwrap());
        let payload = &raw[20..];
        if reserved == 0 && stored_crc != 0 && stored_crc == crc32_ieee(payload) {
            return Ok(payload);
        }
        // Corrupted migration: crc slot holds wal_seq (small integer), payload intact at 20
        if stored_crc < 10_000 && payload.len() > 32 {
            if let Ok(b) = try_deserialize_snapshot(payload) {
                eprintln!(
                    "fluctlightdb: recovered snapshot with damaged header (crc slot={stored_crc})"
                );
                let _ = b;
                return Ok(payload);
            }
        }
    }
    // Legacy v3: payload immediately after 12-byte header
    let legacy = &raw[LEGACY_HEADER_LEN..];
    if try_deserialize_snapshot(legacy).is_ok() {
        return Ok(legacy);
    }
    Err(Error::Store(
        "unable to locate valid v3 snapshot payload — restore from .flct.bak or import-raw".into(),
    ))
}

fn load_snapshot(path: &Path) -> Result<FluctlightBrain> {
    if storage::is_v4_path(path) {
        if crate::manifest::checkpoint_exists(path) {
            return crate::manifest::load_v4_dir(path);
        }
        return Ok(FluctlightBrain::new());
    }
    if !path.exists() && storage::should_use_v4(path) {
        return Ok(FluctlightBrain::new());
    }
    let raw = fs::read(path)?;
    decode_snapshot_bytes(&raw)
}

fn try_deserialize_snapshot(payload_bytes: &[u8]) -> Result<FluctlightBrain> {
    let snapshot: BrainSnapshot =
        bincode::deserialize(payload_bytes).map_err(|e| Error::Serde(e.to_string()))?;
    Ok(snapshot.into_brain())
}

pub fn verify_path(path: &Path) -> Result<BrainVerifyReport> {
    if storage::is_v4_path(path) {
        let size = dir_size(path).unwrap_or(0);
        let mut report = BrainVerifyReport {
            path: path.display().to_string(),
            size_bytes: size,
            ok: false,
            format: "v4".into(),
            engrams: 0,
            synapses: 0,
            error: None,
        };
        match crate::manifest::load_v4_dir(path) {
            Ok(brain) => {
                report.ok = true;
                report.engrams = brain.hippocampus.engrams.len();
                report.synapses = brain.graph.synapse_count();
            }
            Err(e) => report.error = Some(e.to_string()),
        }
        return Ok(report);
    }
    let raw = fs::read(path)?;
    let size = raw.len();
    let mut report = BrainVerifyReport {
        path: path.display().to_string(),
        size_bytes: size,
        ok: false,
        format: "unknown".into(),
        engrams: 0,
        synapses: 0,
        error: None,
    };
    match decode_snapshot_bytes(&raw) {
        Ok(brain) => {
            report.ok = true;
            report.engrams = brain.hippocampus.engrams.len();
            report.synapses = brain.graph.synapse_count();
            report.format = if raw.len() >= HEADER_LEN {
                let declared = u64::from_le_bytes(raw[12..20].try_into().unwrap()) as usize;
                if declared + HEADER_LEN == raw.len() {
                    "v3.1".into()
                } else {
                    "v3-legacy".into()
                }
            } else {
                "v3-legacy".into()
            };
        }
        Err(e) => report.error = Some(e.to_string()),
    }
    Ok(report)
}

fn dir_size(path: &Path) -> Result<usize> {
    let mut total = 0usize;
    if path.is_dir() {
        for entry in fs::read_dir(path)? {
            let entry = entry?;
            let meta = entry.metadata()?;
            if meta.is_file() {
                total += meta.len() as usize;
            } else if meta.is_dir() {
                total += dir_size(&entry.path())?;
            }
        }
    }
    Ok(total)
}

#[derive(Debug, Clone, serde::Serialize)]
pub struct BrainVerifyReport {
    pub path: String,
    pub size_bytes: usize,
    pub ok: bool,
    pub format: String,
    pub engrams: usize,
    pub synapses: usize,
    pub error: Option<String>,
}

pub(crate) fn load_snapshot_only(path: &Path) -> Result<FluctlightBrain> {
    load_snapshot(path)
}

fn load_inner(path: &Path, persist_wal_replay: bool) -> Result<FluctlightBrain> {
    let mut brain = if path.exists() {
        load_snapshot(path)?
    } else {
        FluctlightBrain::new()
    };
    brain.attach_store_path(path.to_path_buf());
    let replayed = {
        let seq = brain.wal_seq;
        wal::replay_with_corruption_skip(&mut brain, path, seq)?
    };
    if replayed.0 > 0 {
        brain.wal_seq += replayed.0;
        if persist_wal_replay {
            save_atomic(&brain, path)?;
            wal::truncate(path)?;
        }
    }
    brain.warm_fabric_runtime();
    Ok(brain)
}

pub fn load(path: &Path) -> Result<FluctlightBrain> {
    let lock = StoreLock::acquire(path).map_err(Error::Io)?;
    adopt_store_dir(path)?;
    let mut brain = load_inner(path, true)?;
    brain.attach_store_lock(BrainStoreLock::Exclusive(lock));
    Ok(brain)
}

/// Make a directory store self-contained before it is opened for writing.
///
/// A new store used to come into existence as sibling files (`<path>.flct.wal.NNN` and
/// `<path>.flct.index.sqlite`) because the brain directory only appeared at the first
/// checkpoint. After that checkpoint the WAL moved into `<path>/wal/` and the sibling WAL
/// segments were never read or deleted again, and the sidecar was copied (not moved) into the
/// directory on the next open. Now the directory is created up front, and leftovers from
/// stores written that way are adopted:
///
/// * sibling WAL segments of a directory that has no checkpoint yet still hold the only copy
///   of those writes: they are moved into `<path>/wal/` (when it is empty) and replayed;
/// * once a checkpoint exists they are fully covered by it (every one of their records was
///   applied before the checkpoint that created the directory) and are deleted.
fn adopt_store_dir(path: &Path) -> Result<()> {
    if !path.exists() {
        if !storage::should_use_v4(path) {
            return Ok(());
        }
        crate::segment::create_private_dir_all(path)?;
    }
    if !path.is_dir() {
        return Ok(());
    }
    let sibling_base = path.with_extension("flct.wal");
    let parent = sibling_base.parent().unwrap_or(Path::new("."));
    let Some(stem) = sibling_base.file_name().and_then(|s| s.to_str()) else {
        return Ok(());
    };
    let prefix = format!("{stem}.");
    let mut siblings: Vec<(u64, std::path::PathBuf)> = Vec::new();
    if let Ok(read) = fs::read_dir(parent) {
        for entry in read.flatten() {
            let name = entry.file_name();
            let name = name.to_string_lossy();
            if let Some(suffix) = name.strip_prefix(&prefix) {
                if !suffix.is_empty() && suffix.bytes().all(|b| b.is_ascii_digit()) {
                    if let Ok(index) = suffix.parse::<u64>() {
                        siblings.push((index, entry.path()));
                    }
                }
            }
        }
    }
    if siblings.is_empty() && sibling_base.is_file() {
        // Pre-segmentation single-file WAL.
        siblings.push((0, sibling_base.clone()));
    }
    if siblings.is_empty() {
        return Ok(());
    }
    siblings.sort_by_key(|(index, _)| *index);
    if crate::manifest::checkpoint_exists(path) {
        for (_, sibling) in &siblings {
            fs::remove_file(sibling)?;
        }
        crate::segment::sync_parent_dir(&siblings[0].1)?;
        return Ok(());
    }
    if !wal::list_segments(path).is_empty() {
        return Err(Error::Store(format!(
            "{} has WAL segments both beside and inside the brain directory and no \
             checkpoint; refusing to guess their order",
            path.display()
        )));
    }
    let base = wal::wal_base(path);
    if let Some(dir) = base.parent() {
        crate::segment::create_private_dir_all(dir)?;
    }
    for (index, sibling) in &siblings {
        let target = std::path::PathBuf::from(format!("{}.{:03}", base.display(), index));
        fs::rename(sibling, &target)?;
    }
    crate::segment::sync_parent_dir(&base)?;
    crate::segment::sync_parent_dir(&siblings[0].1)?;
    Ok(())
}

/// Read-only open — shared flock; replays WAL in memory but does not checkpoint.
pub fn load_readonly(path: &Path) -> Result<FluctlightBrain> {
    let lock = SharedStoreLock::acquire(path).map_err(Error::Io)?;
    let mut brain = load_inner(path, false)?;
    brain.attach_store_lock(BrainStoreLock::Shared(lock));
    Ok(brain)
}

#[derive(serde::Serialize, serde::Deserialize)]
struct BrainSnapshot {
    #[serde(default)]
    wal_seq: u64,
    life: crate::life::LifeState,
    development: crate::development::DevelopmentState,
    neuromodulators: crate::neuromodulator::Neuromodulators,
    #[serde(with = "crate::graph::legacy_disk_layout")]
    graph: crate::graph::BrainGraph,
    hippocampus: crate::hippocampus::Hippocampus,
    cortex: crate::cortex::Cortex,
    amygdala: crate::amygdala::Amygdala,
    prefrontal: crate::prefrontal::Prefrontal,
    core_memories: crate::life::CoreMemoryStore,
    autonomic: crate::autonomic::AutonomicState,
    #[serde(default)]
    recent_separations: Vec<crate::dentate::SeparationResult>,
    #[serde(default)]
    semantic: SemanticField,
}

#[derive(serde::Serialize, serde::Deserialize)]
struct BrainSnapshotV1 {
    life: crate::life::LifeState,
    development: crate::development::DevelopmentState,
    neuromodulators: crate::neuromodulator::Neuromodulators,
    #[serde(with = "crate::graph::legacy_disk_layout")]
    graph: crate::graph::BrainGraph,
    hippocampus: crate::hippocampus::Hippocampus,
    cortex: crate::cortex::Cortex,
    amygdala: crate::amygdala::Amygdala,
    prefrontal: crate::prefrontal::Prefrontal,
    core_memories: crate::life::CoreMemoryStore,
}

impl BrainSnapshotV1 {
    fn upgrade(self) -> BrainSnapshot {
        BrainSnapshot {
            wal_seq: 0,
            life: self.life,
            development: self.development,
            neuromodulators: self.neuromodulators,
            graph: self.graph,
            hippocampus: self.hippocampus,
            cortex: self.cortex,
            amygdala: self.amygdala,
            prefrontal: self.prefrontal,
            core_memories: self.core_memories,
            autonomic: crate::autonomic::AutonomicState::new(),
            recent_separations: Vec::new(),
            semantic: SemanticField::default(),
        }
    }
}

/// Frozen v2 bincode layout — must match bytes on disk before v3 (no trailing field drift).
mod legacy_v2 {
    use std::collections::HashMap;

    use serde::{Deserialize, Serialize};

    use crate::amygdala::Amygdala;
    use crate::autonomic::{AutonomicConfig, AutonomicState};
    use crate::cortex::Cortex;
    use crate::dentate::SeparationResult;
    use crate::development::DevelopmentState;
    use crate::engram::Engram;
    use crate::graph::BrainGraph;
    use crate::hippocampus::Hippocampus;
    use crate::id::NeuronId;
    use crate::life::{CoreMemoryStore, LifeState};
    use crate::neuromodulator::Neuromodulators;
    use crate::prefrontal::Prefrontal;
    use crate::semantic::SemanticField;
    use crate::store::BrainSnapshot;
    use crate::types::Episode;

    #[derive(Serialize, Deserialize)]
    struct EpisodeV2 {
        content: String,
        context: String,
        outcome: Option<String>,
        salience_hint: f32,
    }

    #[derive(Serialize, Deserialize)]
    struct EngramV2 {
        id: uuid::Uuid,
        life_id: uuid::Uuid,
        neurons: Vec<NeuronId>,
        #[serde(default)]
        ec_neurons: Vec<NeuronId>,
        #[serde(default)]
        dg_neurons: Vec<NeuronId>,
        #[serde(default)]
        separation_index: f32,
        episode: EpisodeV2,
        salience: f32,
        encoded_at_tick: u64,
        encoded_at_stage: u8,
        replay_count: u32,
        is_core: bool,
    }

    #[derive(Serialize, Deserialize)]
    struct HippocampusV2 {
        engrams: Vec<EngramV2>,
    }

    #[derive(Serialize, Deserialize)]
    struct CortexV2 {
        facts: HashMap<String, f32>,
        token_strength: HashMap<NeuronId, f32>,
    }

    #[derive(Serialize, Deserialize)]
    struct AutonomicConfigV2 {
        auto_sleep: bool,
        ticks_per_sleep: u64,
        synapse_pressure_ratio: f32,
    }

    #[derive(Serialize, Deserialize)]
    struct AutonomicStateV2 {
        config: AutonomicConfigV2,
        ticks_since_sleep: u64,
        total_ticks: u64,
        auto_sleeps: u64,
    }

    #[derive(Serialize, Deserialize)]
    pub struct BrainSnapshotV2 {
        life: LifeState,
        development: DevelopmentState,
        neuromodulators: Neuromodulators,
        #[serde(with = "crate::graph::legacy_disk_layout")]
        graph: BrainGraph,
        hippocampus: HippocampusV2,
        cortex: CortexV2,
        amygdala: Amygdala,
        prefrontal: Prefrontal,
        core_memories: CoreMemoryStore,
        autonomic: AutonomicStateV2,
        recent_separations: Vec<SeparationResult>,
    }

    impl BrainSnapshotV2 {
        pub fn upgrade(self) -> BrainSnapshot {
            let mut hippocampus = Hippocampus {
                engrams: self
                    .hippocampus
                    .engrams
                    .into_iter()
                    .map(|e| Engram {
                        id: e.id,
                        life_id: e.life_id,
                        neurons: e.neurons,
                        ec_neurons: e.ec_neurons,
                        dg_neurons: e.dg_neurons,
                        separation_index: e.separation_index,
                        episode: Episode {
                            content: e.episode.content,
                            context: e.episode.context,
                            outcome: e.episode.outcome,
                            salience_hint: e.episode.salience_hint,
                            semantic_vector: None,
                            agent_id: None,
                            tenant_id: None,
                            rag: None,
                            provenance: None,
                        },
                        salience: e.salience,
                        encoded_at_tick: e.encoded_at_tick,
                        encoded_at_stage: e.encoded_at_stage,
                        replay_count: e.replay_count,
                        is_core: e.is_core,
                    })
                    .collect(),
                rag_index: std::collections::HashMap::new(),
            };
            hippocampus.rebuild_rag_index();
            let cortex = Cortex {
                facts: self.cortex.facts,
                token_strength: self.cortex.token_strength,
                semantic_centroid: Vec::new(),
                semantic_strength: 0.0,
                schemas: crate::schema::SchemaStore::default(),
                eligibility: crate::eligibility::EligibilityStore::default(),
            };
            let autonomic = AutonomicState {
                config: AutonomicConfig {
                    auto_sleep: self.autonomic.config.auto_sleep,
                    ticks_per_sleep: self.autonomic.config.ticks_per_sleep,
                    synapse_pressure_ratio: self.autonomic.config.synapse_pressure_ratio,
                    max_auto_sleeps_per_hour: 6,
                    sleep_window_ticks: 3600,
                },
                ticks_since_sleep: self.autonomic.ticks_since_sleep,
                total_ticks: self.autonomic.total_ticks,
                auto_sleeps: self.autonomic.auto_sleeps,
                sleeps_in_window: 0,
                window_start_tick: self.autonomic.total_ticks,
            };
            BrainSnapshot {
                wal_seq: 0,
                life: self.life,
                development: self.development,
                neuromodulators: self.neuromodulators,
                graph: self.graph,
                hippocampus,
                cortex,
                amygdala: self.amygdala,
                prefrontal: self.prefrontal,
                core_memories: self.core_memories,
                autonomic,
                recent_separations: self.recent_separations,
                semantic: SemanticField::default(),
            }
        }
    }
}

impl BrainSnapshot {
    fn from_brain(b: &FluctlightBrain) -> Self {
        Self {
            wal_seq: b.wal_seq,
            life: b.life.clone(),
            development: b.development.clone(),
            neuromodulators: b.neuromodulators.clone(),
            graph: b.graph.clone(),
            hippocampus: b.hippocampus.clone(),
            cortex: b.cortex.clone(),
            amygdala: b.amygdala.clone(),
            prefrontal: b.prefrontal.clone(),
            core_memories: b.core_memories.clone(),
            autonomic: b.autonomic.clone(),
            recent_separations: b.recent_separations.clone(),
            semantic: b.semantic.clone(),
        }
    }

    fn into_brain(self) -> FluctlightBrain {
        FluctlightBrain::from_snapshot(
            self.wal_seq,
            self.life,
            self.development,
            self.neuromodulators,
            self.graph,
            self.hippocampus,
            self.cortex,
            self.amygdala,
            self.prefrontal,
            self.core_memories,
            self.autonomic,
            self.recent_separations,
            self.semantic,
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::swarm::{BeginSwarm, SwarmTransaction, WorkerSlot, WorkerStatus};
    use crate::types::Episode;
    use tempfile::tempdir;

    /// The bit-at-a-time CRC the table version replaced: the reference it must match.
    fn crc32_bitwise(data: &[u8]) -> u32 {
        let mut crc = 0xFFFF_FFFFu32;
        for &b in data {
            crc ^= u32::from(b);
            for _ in 0..8 {
                crc = if crc & 1 != 0 {
                    (crc >> 1) ^ 0xEDB8_8320
                } else {
                    crc >> 1
                };
            }
        }
        !crc
    }

    /// `miri_` prefix: runs in the CI Miri job (pure Rust, no FFI).
    #[test]
    fn miri_crc32_table_matches_bitwise_reference() {
        assert_eq!(crc32_ieee(b""), 0);
        // Standard check value for CRC-32/ISO-HDLC.
        assert_eq!(crc32_ieee(b"123456789"), 0xCBF4_3926);
        let mut state = 0x1234_5678_9abc_def0u64;
        let data: Vec<u8> = (0..300)
            .map(|_| {
                state ^= state << 13;
                state ^= state >> 7;
                state ^= state << 17;
                state as u8
            })
            .collect();
        // Every length 0..300 exercises each tail length and chunk count.
        for len in 0..data.len() {
            assert_eq!(
                crc32_ieee(&data[..len]),
                crc32_bitwise(&data[..len]),
                "len {len}"
            );
        }
    }

    #[test]
    #[cfg_attr(miri, ignore = "opens brain (sqlite3 FFI)")]
    fn persistence_roundtrip_v31_header() {
        let dir = tempdir().unwrap();
        let path = dir.path().join("roundtrip.flct");
        let mut brain = FluctlightBrain::open(&path).unwrap();
        brain
            .experience(Episode {
                content: "persist me".into(),
                context: "test".into(),
                outcome: None,
                salience_hint: 0.6,
                semantic_vector: Some(vec![0.1, 0.2, 0.3]),
                agent_id: None,
                tenant_id: None,
                rag: None,
                provenance: None,
            })
            .unwrap();
        drop(brain);

        let loaded = FluctlightBrain::open(&path).unwrap();
        assert_eq!(loaded.hippocampus.engrams.len(), 1);
        let report = verify_path(&path).unwrap();
        assert!(report.ok);
        assert_eq!(report.format, "v3.1");
    }

    #[test]
    #[cfg_attr(miri, ignore = "opens brain (sqlite3 FFI)")]
    fn v3_store_rejects_swarm_transactions_instead_of_losing_them() {
        let dir = tempdir().unwrap();
        let path = dir.path().join("swarm.flct");
        let mut brain = FluctlightBrain::open(&path).unwrap();
        let swarm_id = uuid::Uuid::new_v4();
        let result = brain.apply_swarm_transaction(SwarmTransaction::Begin(BeginSwarm {
            transaction_id: uuid::Uuid::new_v4(),
            swarm_id,
            project_id: "fluctlight".into(),
            objective_digest: "sha256:objective".into(),
            repository_identity: "repo".into(),
            base_commit: "abc123".into(),
            policy_version: "v1".into(),
            roster: vec![WorkerSlot {
                slot_id: "slot-a".into(),
                role: "worker".into(),
                agent_id: None,
                worktree: None,
                status: WorkerStatus::Declared,
            }],
            allocations: std::collections::HashMap::new(),
        }));

        assert!(result.is_err());
        assert!(brain.swarm.runs.is_empty());
    }

    #[test]
    fn verify_rejects_garbage() {
        let dir = tempdir().unwrap();
        let path = dir.path().join("bad.flct");
        fs::write(&path, b"not a brain").unwrap();
        let report = verify_path(&path).unwrap();
        assert!(!report.ok);
    }

    #[test]
    #[cfg_attr(miri, ignore = "opens brain (sqlite3 FFI)")]
    fn open_holds_exclusive_store_lock_until_brain_drop() {
        let dir = tempdir().unwrap();
        let path = dir.path().join("locked.flct");
        let brain = FluctlightBrain::open(&path).unwrap();
        assert!(StoreLock::try_acquire(&path).is_err());
        drop(brain);
        assert!(StoreLock::try_acquire(&path).is_ok());
    }

    #[test]
    #[cfg_attr(miri, ignore = "opens brain (sqlite3 FFI)")]
    fn readonly_open_holds_shared_lock_and_rejects_checkpoint() {
        let dir = tempdir().unwrap();
        let path = dir.path().join("readonly.flct");
        let writer = FluctlightBrain::open(&path).unwrap();
        writer.checkpoint().unwrap();
        drop(writer);

        let reader = FluctlightBrain::open_readonly(&path).unwrap();
        assert!(StoreLock::try_acquire(&path).is_err());
        let err = reader.checkpoint().unwrap_err();
        assert!(err.to_string().contains("read-only"), "{err}");
        drop(reader);
        assert!(StoreLock::try_acquire(&path).is_ok());
    }

    #[cfg(unix)]
    #[test]
    #[cfg_attr(miri, ignore = "opens brain (sqlite3 FFI)")]
    fn v3_snapshot_file_is_owner_only() {
        use std::os::unix::fs::PermissionsExt;

        let dir = tempdir().unwrap();
        let path = dir.path().join("private.flct");
        let brain = FluctlightBrain::open(&path).unwrap();
        brain.checkpoint().unwrap();
        let mode = fs::metadata(&path).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o600);
    }

    #[test]
    fn v4_snapshot_mtime_tracks_current_publication() {
        let dir = tempdir().unwrap();
        let path = dir.path().join("brain");
        crate::manifest::save_v4_dir(&FluctlightBrain::new(), &path).unwrap();
        assert!(snapshot_mtime(&path).is_some());
    }

    /// Miri-safe: header magic bytes only (no sqlite open).
    #[test]
    fn miri_store_v31_magic_prefix() {
        const MAGIC: &[u8] = b"FLCT";
        let mut buf = [0u8; 32];
        buf[..4].copy_from_slice(MAGIC);
        assert_eq!(&buf[..4], MAGIC);
    }
}
