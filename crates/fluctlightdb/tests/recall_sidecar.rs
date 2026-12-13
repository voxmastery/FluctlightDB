//! The recall sidecar (`recall_index.sqlite`) is derived state: FTS5 rows only, no vectors.
//! It is checked against the brain on open and rebuilt when it is missing, stale, or from an
//! older layout that kept a second copy of every vector.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

use fluctlightdb::brain::FluctlightBrain;
use fluctlightdb::index::RecallIndex;
use fluctlightdb::types::Episode;
use rusqlite::{params, Connection};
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
    ("day 37", None),
    ("ferry Osaka", None),
];

/// Recalled engram ids per cue (sorted: spreading activation sums over hash maps, so the
/// last bit of a score may differ between a live and a reopened brain).
fn recall(brain: &FluctlightBrain) -> Vec<BTreeSet<Uuid>> {
    CUES.iter()
        .map(|(cue, v)| {
            let v = v.map(|(a, b)| vector(a, b));
            brain
                .activate_scoped(cue, v.as_deref(), None, 5)
                .recalls
                .iter()
                .map(|r| r.engram_id)
                .collect()
        })
        .collect()
}

fn sidecar(store: &Path) -> PathBuf {
    RecallIndex::sidecar_path(store)
}

fn tables(db: &Path) -> Vec<String> {
    let conn = Connection::open(db).unwrap();
    let mut stmt = conn
        .prepare("SELECT name FROM sqlite_master WHERE type='table' ORDER BY name")
        .unwrap();
    let rows = stmt.query_map([], |r| r.get::<_, String>(0)).unwrap();
    rows.map(|r| r.unwrap()).collect()
}

fn indexed_ids(db: &Path) -> BTreeSet<Uuid> {
    let conn = Connection::open(db).unwrap();
    let mut stmt = conn.prepare("SELECT engram_id FROM engram_fts").unwrap();
    let rows = stmt.query_map([], |r| r.get::<_, String>(0)).unwrap();
    rows.map(|r| Uuid::parse_str(&r.unwrap()).unwrap())
        .collect()
}

fn fts_rows(db: &Path) -> i64 {
    let conn = Connection::open(db).unwrap();
    conn.query_row("SELECT count(*) FROM engram_fts", [], |r| r.get(0))
        .unwrap()
}

fn brain_ids(brain: &FluctlightBrain) -> BTreeSet<Uuid> {
    brain.hippocampus.engrams.iter().map(|e| e.id).collect()
}

fn remove_sidecar(store: &Path) {
    let db = sidecar(store);
    for suffix in ["", "-wal", "-shm"] {
        let mut p = db.clone().into_os_string();
        p.push(suffix);
        let _ = std::fs::remove_file(PathBuf::from(p));
    }
}

/// A store with `n` engrams (most with a 768-d vector), checkpointed and closed. Returns the
/// live recall taken before closing.
fn build(path: &Path, n: u64, format: Option<u32>) -> (Vec<BTreeSet<Uuid>>, BTreeSet<Uuid>) {
    let mut brain = FluctlightBrain::open(path).unwrap();
    for i in 0..n {
        brain.experience(episode(i)).unwrap();
    }
    match format {
        Some(v) => fluctlightdb::manifest::save_dir_as(&brain, path, v).unwrap(),
        None => brain.checkpoint().unwrap(),
    }
    (recall(&brain), brain_ids(&brain))
}

fn no_tables_with_vectors(db: &Path) {
    let t = tables(db);
    assert!(
        !t.iter().any(|n| n == "engram_vec"),
        "sidecar must not hold vectors: {t:?}"
    );
    assert!(t.iter().any(|n| n == "engram_fts"), "{t:?}");
}

/// A v5 store's sidecar has FTS rows only; recall after reopen equals the live recall,
/// including the vector cues (served from the slab decoded out of the pack).
#[test]
fn v5_sidecar_holds_text_rows_only_and_recall_survives_reopen() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("brain");
    let (live, ids) = build(&path, 48, None);
    let db = sidecar(&path);
    no_tables_with_vectors(&db);
    assert_eq!(indexed_ids(&db), ids);
    let brain = FluctlightBrain::open(&path).unwrap();
    assert_eq!(recall(&brain), live);
}

/// A store written in the v4 layout opens and recalls through the same text-only sidecar.
#[test]
fn v4_store_opens_and_recalls_with_text_only_sidecar() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("brain");
    let (live, ids) = build(&path, 40, Some(4));
    let brain = FluctlightBrain::open(&path).unwrap();
    assert_eq!(recall(&brain), live);
    drop(brain);
    let db = sidecar(&path);
    no_tables_with_vectors(&db);
    assert_eq!(indexed_ids(&db), ids);
}

/// A sidecar from before this layout carried an `engram_vec` table (every vector again, as
/// f32 blobs). It is dropped on open, the file shrinks, and recall is unchanged.
#[test]
fn legacy_vector_sidecar_is_stripped_on_open() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("brain");
    let (live, ids) = build(&path, 48, None);
    let db = sidecar(&path);
    let mut blobs = 0usize;
    {
        let brain = FluctlightBrain::open_readonly(&path).unwrap();
        let conn = Connection::open(&db).unwrap();
        conn.execute_batch(
            "CREATE TABLE engram_vec (engram_id TEXT PRIMARY KEY, dim INTEGER NOT NULL, vec BLOB NOT NULL);",
        )
        .unwrap();
        for e in &brain.hippocampus.engrams {
            if let Some(v) = brain.semantic.engram_vectors.get(&e.id) {
                blobs += 1;
                let blob: Vec<u8> = v.iter().flat_map(|f| f.to_le_bytes()).collect();
                conn.execute(
                    "INSERT INTO engram_vec(engram_id, dim, vec) VALUES (?1, ?2, ?3)",
                    params![e.id.to_string(), v.len() as i64, blob],
                )
                .unwrap();
            }
        }
        conn.execute_batch("PRAGMA wal_checkpoint(TRUNCATE);")
            .unwrap();
    }
    let with_vectors = std::fs::metadata(&db).unwrap().len();
    // Every stored vector is 768-d: at least 3 KiB of blob each.
    assert!(blobs >= 8, "{blobs}");
    assert!(with_vectors > blobs as u64 * 3072, "{with_vectors}");

    let brain = FluctlightBrain::open(&path).unwrap();
    assert_eq!(recall(&brain), live);
    drop(brain);
    no_tables_with_vectors(&db);
    assert_eq!(indexed_ids(&db), ids);
    let stripped = std::fs::metadata(&db).unwrap().len();
    assert!(
        stripped + blobs as u64 * 3072 <= with_vectors,
        "stripped {stripped} vs legacy {with_vectors} ({blobs} vectors)"
    );
}

/// Deleting the sidecar loses nothing: the next open rebuilds it from the brain, and the
/// lexical lane (cues without a vector) finds the same engrams.
#[test]
fn missing_sidecar_is_rebuilt_on_open() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("brain");
    let (live, ids) = build(&path, 48, None);
    remove_sidecar(&path);
    assert!(!sidecar(&path).exists());
    let brain = FluctlightBrain::open(&path).unwrap();
    assert!(brain.has_sidecar_index());
    assert_eq!(recall(&brain), live);
    drop(brain);
    assert_eq!(indexed_ids(&sidecar(&path)), ids);
    assert_eq!(fts_rows(&sidecar(&path)), ids.len() as i64);
}

/// A sidecar that belongs to another state of the store (here: an older copy restored next
/// to a newer snapshot, so it lacks the later engrams) is detected and rebuilt.
#[test]
fn stale_sidecar_is_rebuilt_on_open() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("brain");
    let (_, first_ids) = build(&path, 24, None);
    let db = sidecar(&path);
    let old = dir.path().join("old.sqlite");
    {
        // Fold the sidecar's WAL into the main file so a plain copy is complete.
        let conn = Connection::open(&db).unwrap();
        conn.execute_batch("PRAGMA wal_checkpoint(TRUNCATE);")
            .unwrap();
    }
    std::fs::copy(&db, &old).unwrap();
    let old_ids = indexed_ids(&old);
    assert_eq!(old_ids, first_ids);

    let (live, ids) = {
        let mut brain = FluctlightBrain::open(&path).unwrap();
        let places = ["Lisbon", "Osaka", "Nairobi", "Quito", "Tromso", "Hobart"];
        for (i, place) in places.iter().enumerate() {
            let ep = Episode::new(
                format!("Jon booked a ferry to {place} for week {i}"),
                "chat",
                0.6,
            );
            brain.experience(ep).unwrap();
        }
        brain.checkpoint().unwrap();
        (recall(&brain), brain_ids(&brain))
    };
    assert!(ids.len() > first_ids.len());
    remove_sidecar(&path);
    std::fs::copy(&old, &db).unwrap();
    assert_eq!(indexed_ids(&db), old_ids);

    let brain = FluctlightBrain::open(&path).unwrap();
    assert_eq!(recall(&brain), live);
    drop(brain);
    assert_eq!(indexed_ids(&db), ids);
    assert_eq!(fts_rows(&db), ids.len() as i64);
}

/// A sidecar with a row for an engram the brain does not have (and a duplicate row) is
/// rebuilt too, so a deleted engram can never come back as a lexical candidate.
#[test]
fn sidecar_with_unknown_or_duplicate_rows_is_rebuilt() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("brain");
    let (live, ids) = build(&path, 30, None);
    let db = sidecar(&path);
    let ghost = Uuid::from_u128(0xdead_beef);
    let dup = *ids.iter().next().unwrap();
    {
        let conn = Connection::open(&db).unwrap();
        for (id, text) in [
            (ghost, "Melanie camping ghost"),
            (dup, "Melanie camping dup"),
        ] {
            conn.execute(
                "INSERT INTO engram_fts(content, engram_id) VALUES (?1, ?2)",
                params![text, id.to_string()],
            )
            .unwrap();
            conn.execute(
                "INSERT INTO engram_fts_rows(fts_rowid, engram_id) VALUES (?1, ?2)",
                params![conn.last_insert_rowid(), id.to_string()],
            )
            .unwrap();
        }
    }
    let brain = FluctlightBrain::open(&path).unwrap();
    assert_eq!(recall(&brain), live);
    drop(brain);
    assert_eq!(indexed_ids(&db), ids);
    assert_eq!(fts_rows(&db), ids.len() as i64);
}
