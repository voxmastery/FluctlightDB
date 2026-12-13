//! Format version 5 (FLCT5 pack): native round trip, upgrades from both v4 layouts, crash
//! recovery through the WAL, and loud failure on damaged packs.

use std::path::{Path, PathBuf};

use fluctlightdb::brain::FluctlightBrain;
use fluctlightdb::types::Episode;
use uuid::Uuid;

fn vector(topic: u64, i: u64) -> Vec<f32> {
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

fn episode(i: u64) -> Episode {
    let names = ["Caroline", "Melanie", "Jon", "Gina"];
    let things = [
        "pottery class",
        "camping trip",
        "adoption agency",
        "dance studio",
    ];
    let mut ep = Episode::new(
        format!(
            "{}: we talked about the {} on day {i}",
            names[(i % 4) as usize],
            things[((i / 3) % 4) as usize]
        ),
        "chat",
        0.5,
    );
    if i % 6 != 5 {
        ep.semantic_vector = Some(vector(i % 5, i));
    }
    ep
}

const CUES: &[(&str, Option<(u64, u64)>)] = &[
    ("pottery class", Some((2, 1000))),
    ("Melanie camping", None),
    ("adoption agency Gina", Some((4, 1001))),
    ("dance", Some((0, 1002))),
];

type Recall = Vec<Vec<(Uuid, f32)>>;

fn recall(brain: &FluctlightBrain) -> Recall {
    CUES.iter()
        .map(|(cue, v)| {
            let v = v.map(|(a, b)| vector(a, b));
            brain
                .activate_scoped(cue, v.as_deref(), None, 5)
                .recalls
                .iter()
                .map(|r| (r.engram_id, r.activation))
                .collect()
        })
        .collect()
}

/// Same engrams, same activations. Spreading activation sums over hash maps, so a reopened
/// brain can differ from the live one in the last bit of a score (main does the same); a
/// format bug shows up as different engrams or a visibly different score.
fn assert_same_recall(a: &Recall, b: &Recall) {
    assert_eq!(a.len(), b.len());
    for (x, y) in a.iter().zip(b) {
        let mut ix: Vec<Uuid> = x.iter().map(|r| r.0).collect();
        let mut iy: Vec<Uuid> = y.iter().map(|r| r.0).collect();
        ix.sort();
        iy.sort();
        assert_eq!(ix, iy, "recalled engrams differ");
        for (id, s) in x {
            let t = y.iter().find(|r| r.0 == *id).unwrap().1;
            assert!((s - t).abs() <= 1e-5 * s.abs().max(1.0), "{id}: {s} vs {t}");
        }
    }
}

fn manifest(store: &Path) -> serde_json::Value {
    let g = fluctlightdb::manifest::active_generation_dir(store).unwrap();
    serde_json::from_str(&std::fs::read_to_string(g.join("manifest.json")).unwrap()).unwrap()
}

fn generation_files(store: &Path) -> Vec<String> {
    let g = fluctlightdb::manifest::active_generation_dir(store).unwrap();
    let mut v: Vec<String> = std::fs::read_dir(g)
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    v.sort();
    v
}

fn vectors(brain: &FluctlightBrain) -> Vec<(Uuid, Option<Vec<f32>>)> {
    brain
        .hippocampus
        .engrams
        .iter()
        .map(|e| (e.id, e.episode.semantic_vector.clone()))
        .collect()
}

fn store(dir: &tempfile::TempDir, name: &str) -> PathBuf {
    dir.path().join(name)
}

#[test]
fn new_store_is_a_single_pack_and_reopens_identically() {
    let dir = tempfile::tempdir().unwrap();
    let path = store(&dir, "brain");
    let mut brain = FluctlightBrain::open(&path).unwrap();
    for i in 0..48 {
        brain.experience(episode(i)).unwrap();
    }
    brain.sleep().unwrap();
    brain.checkpoint().unwrap();
    let before = recall(&brain);
    let engrams = brain.hippocampus.engrams.clone();
    let synapses = brain.graph.synapses.clone();
    let semantic = brain.semantic.clone();
    let cortex = serde_json::to_value(&brain.cortex).unwrap();
    drop(brain);

    let m = manifest(&path);
    assert_eq!(m["format_version"], 5);
    assert_eq!(m["pack"]["file"], "brain.flp");
    assert_eq!(generation_files(&path), vec!["brain.flp", "manifest.json"]);
    // Everything the store writes lives inside its directory.
    let siblings: Vec<String> = std::fs::read_dir(dir.path())
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .filter(|n| n != "brain" && !n.ends_with(".lock"))
        .collect();
    assert!(siblings.is_empty(), "files beside the store: {siblings:?}");

    let brain = FluctlightBrain::open(&path).unwrap();
    assert_eq!(brain.hippocampus.engrams, engrams);
    assert_eq!(brain.graph.synapses, synapses);
    assert_eq!(brain.semantic, semantic);
    let reread = serde_json::to_value(&brain.cortex).unwrap();
    for (k, v) in cortex.as_object().unwrap() {
        assert_eq!(&reread[k], v, "cortex.{k}");
    }
    assert_same_recall(&recall(&brain), &before);
}

/// The vector the brain recalls with right after a write is the one it reads back: the
/// write path stores the decoded code, so a checkpoint round trip changes no bit.
#[test]
fn coded_vectors_are_bit_identical_across_checkpoint_and_wal_replay() {
    let dir = tempfile::tempdir().unwrap();
    let path = store(&dir, "brain");
    let mut brain = FluctlightBrain::open(&path).unwrap();
    for i in 0..10 {
        brain.experience(episode(i)).unwrap();
    }
    brain.checkpoint().unwrap();
    // Uncheckpointed tail: only the WAL has these when the process "crashes".
    for i in 10..20 {
        brain.experience(episode(i)).unwrap();
    }
    let live_vectors = vectors(&brain);
    let live_recall = recall(&brain);
    let raw = vector(10 % 5, 10);
    let stored = live_vectors[10].1.as_ref().unwrap();
    assert_ne!(
        stored, &raw,
        "768-d vectors are stored as their decoded code"
    );
    let cos = fluctlightdb::semantic::cosine_similarity(stored, &raw);
    assert!(cos > 0.999, "8-bit code cosine {cos}");
    drop(brain); // no checkpoint: the tail is WAL-only

    let brain = FluctlightBrain::open(&path).unwrap();
    assert_eq!(
        vectors(&brain),
        live_vectors,
        "WAL replay re-encodes identically"
    );
    assert_same_recall(&recall(&brain), &live_recall);
    brain.checkpoint().unwrap();
    drop(brain);
    let brain = FluctlightBrain::open(&path).unwrap();
    assert_eq!(vectors(&brain), live_vectors);
    assert_same_recall(&recall(&brain), &live_recall);
}

/// A store in the Step-1 v4 layout (pair index dropped, vectors once) opens, recalls as it
/// did, and its next checkpoint is a v5 pack with the same contents.
#[test]
fn step1_v4_store_upgrades_to_v5() {
    let dir = tempfile::tempdir().unwrap();
    let path = store(&dir, "brain");
    {
        let mut brain = FluctlightBrain::new();
        for i in 0..40 {
            brain.experience(episode(i)).unwrap();
        }
        brain.sleep().unwrap();
        fluctlightdb::manifest::save_dir_as(&brain, &path, 4).unwrap();
    }
    let m = manifest(&path);
    assert_eq!(m["format_version"], 4);
    assert_eq!(m["semantic_vectors_in_hippocampus"], true);
    let v4_bytes: u64 = {
        let g = fluctlightdb::manifest::active_generation_dir(&path).unwrap();
        std::fs::read_dir(g)
            .unwrap()
            .map(|e| e.unwrap().metadata().unwrap().len())
            .sum()
    };

    let brain = FluctlightBrain::open(&path).unwrap();
    let before = recall(&brain);
    let engrams = brain.hippocampus.engrams.clone();
    let semantic = brain.semantic.clone();
    let synapses = brain.graph.synapses.clone();
    brain.checkpoint().unwrap();
    drop(brain);

    assert_eq!(manifest(&path)["format_version"], 5);
    let v5_bytes = std::fs::metadata(
        fluctlightdb::manifest::active_generation_dir(&path)
            .unwrap()
            .join("brain.flp"),
    )
    .unwrap()
    .len();
    assert!(v5_bytes < v4_bytes, "v5 {v5_bytes} >= v4 {v4_bytes}");
    let brain = FluctlightBrain::open(&path).unwrap();
    assert_eq!(brain.hippocampus.engrams, engrams);
    assert_eq!(brain.semantic, semantic);
    assert_eq!(brain.graph.synapses, synapses);
    assert_same_recall(&recall(&brain), &before);
}

/// `FLUCTLIGHT_WRITE_FORMAT=4` keeps the v4 layout for a rollback; a v5 store written
/// back as v4 reopens with the same contents.
#[test]
fn v5_store_can_be_written_back_as_v4() {
    let dir = tempfile::tempdir().unwrap();
    let path = store(&dir, "brain");
    let mut brain = FluctlightBrain::open(&path).unwrap();
    for i in 0..30 {
        brain.experience(episode(i)).unwrap();
    }
    brain.checkpoint().unwrap();
    let engrams = brain.hippocampus.engrams.clone();
    let before = recall(&brain);
    fluctlightdb::manifest::save_dir_as(&brain, &path, 4).unwrap();
    drop(brain);
    assert_eq!(manifest(&path)["format_version"], 4);
    let brain = FluctlightBrain::open(&path).unwrap();
    assert_eq!(brain.hippocampus.engrams, engrams);
    assert_same_recall(&recall(&brain), &before);
}

fn pack_path(store: &Path) -> PathBuf {
    fluctlightdb::manifest::active_generation_dir(store)
        .unwrap()
        .join("brain.flp")
}

fn written_store(dir: &tempfile::TempDir) -> PathBuf {
    let path = store(dir, "brain");
    let mut brain = FluctlightBrain::open(&path).unwrap();
    for i in 0..24 {
        brain.experience(episode(i)).unwrap();
    }
    brain.checkpoint().unwrap();
    drop(brain);
    // Drop the WAL so only the pack could supply the engrams.
    let _ = std::fs::remove_dir_all(path.join("wal"));
    path
}

#[test]
fn flipped_bit_in_pack_fails_open_loudly() {
    let dir = tempfile::tempdir().unwrap();
    let path = written_store(&dir);
    let pack = pack_path(&path);
    let mut bytes = std::fs::read(&pack).unwrap();
    let mid = bytes.len() / 2;
    bytes[mid] ^= 0x40;
    std::fs::write(&pack, &bytes).unwrap();
    let err = FluctlightBrain::open(&path).unwrap_err().to_string();
    assert!(
        err.contains("corrupt") || err.contains("CRC"),
        "unexpected error: {err}"
    );
}

#[test]
fn truncated_pack_fails_open_loudly() {
    let dir = tempfile::tempdir().unwrap();
    let path = written_store(&dir);
    let pack = pack_path(&path);
    let bytes = std::fs::read(&pack).unwrap();
    std::fs::write(&pack, &bytes[..bytes.len() - 7]).unwrap();
    let err = FluctlightBrain::open(&path).unwrap_err().to_string();
    assert!(err.contains("truncated"), "unexpected error: {err}");
}

#[test]
fn pack_from_a_future_format_is_refused() {
    let dir = tempfile::tempdir().unwrap();
    let path = written_store(&dir);
    let g = fluctlightdb::manifest::active_generation_dir(&path).unwrap();
    let raw = std::fs::read_to_string(g.join("manifest.json")).unwrap();
    std::fs::write(
        g.join("manifest.json"),
        raw.replace("\"format_version\": 5", "\"format_version\": 6"),
    )
    .unwrap();
    let err = FluctlightBrain::open(&path).unwrap_err().to_string();
    assert!(err.contains("unsupported brain format version 6"), "{err}");
}

/// Stores written before the directory was created at open kept their pre-checkpoint WAL
/// beside the directory. Without a checkpoint those records are the only copy: they are
/// adopted and replayed. With one they are covered and removed.
#[test]
fn sibling_wal_from_older_builds_is_adopted_or_removed() {
    let dir = tempfile::tempdir().unwrap();
    let path = store(&dir, "brain");
    {
        let mut brain = FluctlightBrain::open(&path).unwrap();
        brain.experience(episode(1)).unwrap();
        brain.experience(episode(2)).unwrap();
    }
    // Recreate the old layout: WAL beside an empty directory.
    let inside = fluctlightdb::wal::list_segments(&path);
    assert_eq!(inside.len(), 1);
    let sibling = dir.path().join("brain.flct.wal.001");
    std::fs::rename(&inside[0], &sibling).unwrap();
    std::fs::remove_dir_all(&path).unwrap();
    std::fs::create_dir_all(&path).unwrap();

    let brain = FluctlightBrain::open(&path).unwrap();
    assert_eq!(brain.hippocampus.engrams.len(), 2, "sibling WAL replayed");
    assert!(!sibling.exists());
    brain.checkpoint().unwrap();
    drop(brain);

    // A stale sibling next to a checkpointed store is dropped, not replayed.
    std::fs::write(&sibling, b"stale").unwrap();
    let brain = FluctlightBrain::open(&path).unwrap();
    assert_eq!(brain.hippocampus.engrams.len(), 2);
    assert!(!sibling.exists());
}
