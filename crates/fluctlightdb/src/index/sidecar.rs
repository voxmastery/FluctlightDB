//! Persistent recall sidecar — SQLite FTS5 + in-memory HNSW for semantic seeds.

use std::fs;
use std::path::Path;
use std::sync::Mutex;

use fast_hnsw::distance::Cosine;
use fast_hnsw::labeled::LabeledIndex;
use fast_hnsw::Builder;
use rusqlite::{params, Connection};
use uuid::Uuid;

use crate::brain::FluctlightBrain;
use crate::error::{Error, Result};

const SCHEMA: &str = r#"
PRAGMA journal_mode=WAL;
CREATE TABLE IF NOT EXISTS meta (key TEXT PRIMARY KEY, value TEXT NOT NULL);
CREATE VIRTUAL TABLE IF NOT EXISTS engram_fts USING fts5(content, engram_id UNINDEXED, tokenize='unicode61');
CREATE TABLE IF NOT EXISTS engram_vec (
    engram_id TEXT PRIMARY KEY,
    dim INTEGER NOT NULL,
    vec BLOB NOT NULL
);
CREATE TABLE IF NOT EXISTS engram_fts_rows (
    fts_rowid INTEGER PRIMARY KEY,
    engram_id TEXT NOT NULL
);
CREATE INDEX IF NOT EXISTS engram_fts_rows_by_id ON engram_fts_rows(engram_id);
"#;

// `engram_fts_rows` mirrors (rowid, engram_id) of every `engram_fts` row. `engram_id` is an
// UNINDEXED FTS5 column, so `DELETE FROM engram_fts WHERE engram_id = ?` is a scan of the
// whole FTS table; it ran on every write (upsert deletes first) and made each write
// O(store size). The mirror lets upsert/remove find the same rows through a B-tree index
// and delete them by rowid. The FTS table itself sees exactly the same deletes and inserts
// as before, so its contents (and rowids, and therefore MATCH/rank results) are unchanged.

pub struct SidecarIndex {
    conn: Mutex<Connection>,
    /// Built lazily, on the first [`Self::semantic_search`]. Recall only consults HNSW for
    /// stores above `EXACT_VECTOR_SCAN_MAX` vectors (an exact slab scan answers below that),
    /// yet every vector write paid an HNSW insert (`m = 16`, `ef_construction = 200`: ~0.9 ms
    /// for a 768-d vector, about half of `index_engram`) and every open rebuilt the whole
    /// graph from SQLite. `None` means "not built"; once built it is kept current
    /// incrementally exactly as before. Graph build order (rowid order of `engram_vec`) is
    /// the same order a reopen always rebuilt from, so search results equal those of a
    /// freshly reopened store.
    hnsw: Mutex<Option<LabeledIndex<Cosine, String>>>,
}

impl SidecarIndex {
    pub fn open(db_path: &Path) -> Result<Self> {
        if let Some(parent) = db_path.parent() {
            fs::create_dir_all(parent).map_err(Error::Io)?;
        }
        let conn = Connection::open(db_path)?;
        conn.execute_batch(SCHEMA)?;
        sync_fts_rows(&conn)?;
        Ok(Self {
            conn: Mutex::new(conn),
            hnsw: Mutex::new(None),
        })
    }

    pub fn upsert(&self, engram_id: Uuid, content: &str, vector: Option<&[f32]>) -> Result<()> {
        let mut lap = crate::stage_timer::start();
        let id_str = engram_id.to_string();
        let vector = vector.filter(|v| !v.is_empty());
        // Held for the whole upsert: a concurrent lazy build (which takes `conn`, releases
        // it, then takes `hnsw`) must not read the table before this row commits and then
        // miss its vector. Only a built HNSW needs to know whether the vector replaced an
        // older one.
        let mut hnsw = self.hnsw.lock().map_err(lock_err)?;
        let hnsw_built = hnsw.is_some();
        let mut conn = self.conn.lock().map_err(lock_err)?;
        // One transaction for the FTS delete + insert, its mirror rows and the vector: one
        // commit per write instead of two, and the row, mirror and vector can never disagree
        // after a crash.
        let tx = conn.transaction()?;
        delete_fts_rows(&tx, &id_str)?;
        tx.execute(
            "INSERT INTO engram_fts(content, engram_id) VALUES (?1, ?2)",
            params![content, id_str],
        )?;
        tx.execute(
            "INSERT INTO engram_fts_rows(fts_rowid, engram_id) VALUES (?1, ?2)",
            params![tx.last_insert_rowid(), id_str],
        )?;
        lap.lap("idx.fts");
        let mut vector_changed = false;
        let mut had_vector = false;
        if let Some(vec) = vector {
            let blob = vector_to_blob(vec);
            if hnsw_built {
                let prev: Option<Vec<u8>> = tx
                    .prepare_cached("SELECT vec FROM engram_vec WHERE engram_id = ?1")?
                    .query_row(params![id_str], |row| row.get(0))
                    .ok();
                had_vector = prev.is_some();
                vector_changed = prev.as_ref() != Some(&blob);
            }
            tx.prepare_cached(
                "INSERT INTO engram_vec(engram_id, dim, vec) VALUES (?1, ?2, ?3)
                 ON CONFLICT(engram_id) DO UPDATE SET dim=excluded.dim, vec=excluded.vec",
            )?
            .execute(params![id_str, vec.len() as i64, blob])?;
        }
        tx.commit()?;
        drop(conn);
        lap.lap("idx.vec_commit");
        if vector_changed {
            if had_vector {
                // HNSW has no delete — rare update path drops it; the next search rebuilds.
                *hnsw = None;
            } else if let (Some(vec), Some(h)) = (vector, hnsw.as_mut()) {
                h.insert(vec.to_vec(), id_str);
            }
        }
        lap.lap("idx.hnsw");
        Ok(())
    }

    pub fn remove(&self, engram_id: Uuid) -> Result<()> {
        let id_str = engram_id.to_string();
        let mut conn = self.conn.lock().map_err(lock_err)?;
        let tx = conn.transaction()?;
        delete_fts_rows(&tx, &id_str)?;
        tx.execute(
            "DELETE FROM engram_vec WHERE engram_id = ?1",
            params![id_str],
        )?;
        tx.commit()?;
        drop(conn);
        *self.hnsw.lock().map_err(lock_err)? = None;
        Ok(())
    }

    pub fn fts_search(&self, cue: &str, limit: usize) -> Result<Vec<Uuid>> {
        let query = fts5_match_query(cue);
        if query.is_empty() {
            return Ok(Vec::new());
        }
        self.fts_match(&query, limit)
    }

    /// Test hook: drop the FTS5 table so every lexical query fails with a real SQLite error.
    #[cfg(test)]
    pub(crate) fn drop_fts_for_test(&self) {
        self.conn
            .lock()
            .unwrap()
            .execute_batch("DROP TABLE engram_fts;")
            .unwrap();
    }

    /// Run a raw FTS5 `MATCH` expression. Errors (including MATCH syntax errors) are
    /// returned, never swallowed.
    fn fts_match(&self, query: &str, limit: usize) -> Result<Vec<Uuid>> {
        let conn = self.conn.lock().map_err(lock_err)?;
        let sql =
            "SELECT engram_id FROM engram_fts WHERE engram_fts MATCH ?1 ORDER BY rank LIMIT ?2";
        let mut stmt = conn.prepare(sql)?;
        let rows = stmt.query_map(params![query, limit as i64], |row| {
            let id: String = row.get(0)?;
            Ok(id)
        })?;
        let mut out = Vec::new();
        // FTS5 reports MATCH syntax errors while stepping, not at prepare time, so a row
        // error must propagate. This loop used to be `rows.flatten()`, which dropped the
        // error and returned an empty candidate list for any cue containing `?`, `'`, `,`
        // and the like; the caller then scored every engram in the store.
        for row in rows {
            let id_str = row?;
            if let Ok(id) = Uuid::parse_str(&id_str) {
                out.push(id);
            }
        }
        Ok(out)
    }

    pub fn semantic_search(&self, cue_vector: &[f32], limit: usize) -> Result<Vec<Uuid>> {
        if cue_vector.is_empty() || limit == 0 {
            return Ok(Vec::new());
        }
        if self.hnsw.lock().map_err(lock_err)?.is_none() {
            self.rebuild_hnsw_from_db()?;
        }
        let guard = self.hnsw.lock().map_err(lock_err)?;
        let Some(h) = guard.as_ref() else {
            return Ok(Vec::new());
        };
        if h.is_empty() {
            return Ok(Vec::new());
        }
        let ef = limit.clamp(50, 256);
        let results = h.search(cue_vector, limit, ef);
        let mut out = Vec::new();
        for r in results {
            if let Ok(id) = Uuid::parse_str(r.payload) {
                out.push(id);
            }
        }
        Ok(out)
    }

    pub fn rebuild_from_brain(&self, brain: &FluctlightBrain) -> Result<()> {
        {
            let conn = self.conn.lock().map_err(lock_err)?;
            conn.execute_batch(
                "DELETE FROM engram_fts; DELETE FROM engram_fts_rows; DELETE FROM engram_vec; \
                 DELETE FROM meta;",
            )?;
            for e in brain.hippocampus.engrams_for_life(brain.life.life_id) {
                let id_str = e.id.to_string();
                conn.execute(
                    "INSERT INTO engram_fts(content, engram_id) VALUES (?1, ?2)",
                    params![e.episode.content, id_str],
                )?;
                conn.execute(
                    "INSERT INTO engram_fts_rows(fts_rowid, engram_id) VALUES (?1, ?2)",
                    params![conn.last_insert_rowid(), id_str],
                )?;
                if let Some(vec) = brain.semantic.engram_vectors.get(&e.id) {
                    if !vec.is_empty() {
                        conn.execute(
                            "INSERT INTO engram_vec(engram_id, dim, vec) VALUES (?1, ?2, ?3)",
                            params![id_str, vec.len() as i64, vector_to_blob(vec)],
                        )?;
                    }
                }
            }
        }
        *self.hnsw.lock().map_err(lock_err)? = None;
        Ok(())
    }

    fn rebuild_hnsw_from_db(&self) -> Result<()> {
        let conn = self.conn.lock().map_err(lock_err)?;
        let mut stmt = conn.prepare("SELECT engram_id, dim, vec FROM engram_vec")?;
        let rows: Vec<(String, i64, Vec<u8>)> = stmt
            .query_map([], |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, i64>(1)?,
                    row.get::<_, Vec<u8>>(2)?,
                ))
            })?
            .filter_map(|r| r.ok())
            .collect();
        drop(stmt);
        drop(conn);

        let mut h = new_hnsw();
        for (id_str, dim, blob) in rows {
            let vec = blob_to_vector(&blob, dim as usize);
            if vec.is_empty() {
                continue;
            }
            h.insert(vec, id_str);
        }
        *self.hnsw.lock().map_err(lock_err)? = Some(h);
        Ok(())
    }
}

/// Delete every FTS row of `id_str` (and its mirror rows) by rowid.
fn delete_fts_rows(conn: &Connection, id_str: &str) -> Result<()> {
    let rowids: Vec<i64> = {
        let mut stmt =
            conn.prepare_cached("SELECT fts_rowid FROM engram_fts_rows WHERE engram_id = ?1")?;
        let rows = stmt.query_map(params![id_str], |row| row.get(0))?;
        rows.collect::<std::result::Result<_, _>>()?
    };
    for rowid in rowids {
        conn.execute("DELETE FROM engram_fts WHERE rowid = ?1", params![rowid])?;
        conn.execute(
            "DELETE FROM engram_fts_rows WHERE fts_rowid = ?1",
            params![rowid],
        )?;
    }
    Ok(())
}

/// Make `engram_fts_rows` an exact mirror of `engram_fts` (rowid, engram_id) on open.
///
/// A sidecar written before the mirror existed, or touched by an older binary that does
/// not maintain it, is detected by comparing row count, rowid sum and max rowid of both
/// tables, then (when those agree) the exact (rowid, engram_id) pairs.
/// On mismatch the mirror is rebuilt from the FTS table (one scan, at open only).
fn sync_fts_rows(conn: &Connection) -> Result<()> {
    let fingerprint = |sql: &str| -> Result<(i64, i64, i64)> {
        Ok(conn.query_row(sql, [], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?)
    };
    let fts = fingerprint(
        "SELECT count(*), coalesce(sum(rowid), 0), coalesce(max(rowid), 0) FROM engram_fts",
    )?;
    let rows = fingerprint(
        "SELECT count(*), coalesce(sum(fts_rowid), 0), coalesce(max(fts_rowid), 0) FROM engram_fts_rows",
    )?;
    // Equal count/sum/max can still hide a stale pair: an older binary that deletes the
    // highest FTS row and inserts another reuses that rowid. With equal counts, every
    // FTS (rowid, engram_id) pair being present in the mirror proves the two are equal.
    let pairs_differ = fts == rows
        && conn.query_row(
            "SELECT EXISTS(SELECT 1 FROM (SELECT rowid, engram_id FROM engram_fts              EXCEPT SELECT fts_rowid, engram_id FROM engram_fts_rows))",
            [],
            |r| r.get::<_, bool>(0),
        )?;
    if fts != rows || pairs_differ {
        conn.execute_batch(
            "BEGIN; DELETE FROM engram_fts_rows; \
             INSERT INTO engram_fts_rows(fts_rowid, engram_id) SELECT rowid, engram_id FROM engram_fts; \
             COMMIT;",
        )?;
    }
    Ok(())
}

fn new_hnsw() -> LabeledIndex<Cosine, String> {
    Builder::new()
        .m(16)
        .ef_construction(200)
        .capacity(16_384)
        .seed(42)
        .build_labeled(Cosine)
}

fn vector_to_blob(vec: &[f32]) -> Vec<u8> {
    vec.iter().flat_map(|f| f.to_le_bytes()).collect()
}

fn blob_to_vector(blob: &[u8], dim: usize) -> Vec<f32> {
    if dim == 0 || blob.len() < dim * 4 {
        return Vec::new();
    }
    blob.as_chunks::<4>()
        .0
        .iter()
        .take(dim)
        .map(|c| f32::from_le_bytes(*c))
        .collect()
}

fn lock_err<T: std::fmt::Display>(e: T) -> Error {
    Error::Store(format!("sidecar lock poisoned: {e}"))
}

/// Build an FTS5 `MATCH` expression from free text.
///
/// Each whitespace token is split on every non-alphanumeric character (the same
/// boundaries the `unicode61` tokenizer uses), terms of two bytes or fewer are dropped
/// as before, duplicates are removed, and every term is emitted as a double-quoted FTS5
/// string joined with `OR`. Quoting means no cue text can be read as FTS5 syntax:
/// punctuation (`? ' , " * : ( ) - ^ +`) never reaches the parser and bare words such
/// as `AND`, `OR`, `NOT` or `NEAR` are matched as words, not operators.
pub(crate) fn fts5_match_query(cue: &str) -> String {
    let mut seen = std::collections::HashSet::new();
    let mut terms: Vec<String> = Vec::new();
    for piece in cue.split(|c: char| !c.is_alphanumeric()) {
        if piece.len() <= 2 {
            continue;
        }
        if seen.insert(piece.to_lowercase()) {
            // Pieces are alphanumeric only, so there is no `"` to escape; double any
            // anyway so the quoting stays correct if the split rule ever changes.
            terms.push(format!("\"{}\"", piece.replace('"', "\"\"")));
        }
    }
    terms.join(" OR ")
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::tempdir;
    use uuid::Uuid;

    fn fts_dump(conn: &Connection) -> Vec<(i64, String, String)> {
        let mut stmt = conn
            .prepare("SELECT rowid, content, engram_id FROM engram_fts ORDER BY rowid")
            .unwrap();
        let rows = stmt
            .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))
            .unwrap();
        rows.map(|r| r.unwrap()).collect()
    }

    fn mirror_dump(conn: &Connection) -> Vec<(i64, String)> {
        let mut stmt = conn
            .prepare("SELECT fts_rowid, engram_id FROM engram_fts_rows ORDER BY fts_rowid")
            .unwrap();
        let rows = stmt.query_map([], |r| Ok((r.get(0)?, r.get(1)?))).unwrap();
        rows.map(|r| r.unwrap()).collect()
    }

    /// The FTS statements as they were before the rowid mirror: delete by scanning the
    /// UNINDEXED `engram_id` column, then insert.
    fn reference_upsert(conn: &Connection, id: &str, content: &str) {
        conn.execute("DELETE FROM engram_fts WHERE engram_id = ?1", params![id])
            .unwrap();
        conn.execute(
            "INSERT INTO engram_fts(content, engram_id) VALUES (?1, ?2)",
            params![content, id],
        )
        .unwrap();
    }

    fn reference_remove(conn: &Connection, id: &str) {
        conn.execute("DELETE FROM engram_fts WHERE engram_id = ?1", params![id])
            .unwrap();
    }

    #[test]
    fn stale_mirror_with_reused_rowid_is_rebuilt_on_open() {
        let dir = tempdir().unwrap();
        let path = dir.path().join("stale.sqlite");
        let (a, b, c) = (Uuid::from_u128(1), Uuid::from_u128(2), Uuid::from_u128(3));
        {
            let idx = SidecarIndex::open(&path).unwrap();
            idx.upsert(a, "alpha apple", None).unwrap();
            idx.upsert(b, "bravo banana", None).unwrap();
        }
        {
            // An older binary: delete the highest FTS row and insert another one, which
            // reuses that rowid; it does not maintain the mirror.
            let conn = Connection::open(&path).unwrap();
            conn.execute(
                "DELETE FROM engram_fts WHERE engram_id = ?1",
                params![b.to_string()],
            )
            .unwrap();
            conn.execute(
                "INSERT INTO engram_fts(content, engram_id) VALUES ('charlie cherry', ?1)",
                params![c.to_string()],
            )
            .unwrap();
        }
        let idx = SidecarIndex::open(&path).unwrap();
        let conn = idx.conn.lock().unwrap();
        let want: Vec<(i64, String)> = fts_dump(&conn)
            .iter()
            .map(|(r, _, id)| (*r, id.clone()))
            .collect();
        assert_eq!(mirror_dump(&conn), want, "mirror must be rebuilt");
        drop(conn);
        idx.upsert(c, "charlie cherry", None).unwrap();
        let conn = idx.conn.lock().unwrap();
        assert_eq!(
            fts_dump(&conn)
                .iter()
                .filter(|(_, _, id)| *id == c.to_string())
                .count(),
            1,
            "re-upserting C must not duplicate its FTS row"
        );
        drop(conn);
        idx.remove(b).unwrap();
        assert_eq!(idx.fts_search("charlie cherry", 5).unwrap(), vec![c]);
    }

    #[test]
    fn rowid_mirror_matches_scan_delete_reference() {
        let dir = tempdir().unwrap();
        let idx = SidecarIndex::open(&dir.path().join("new.sqlite")).unwrap();
        let reference = Connection::open(dir.path().join("ref.sqlite")).unwrap();
        reference.execute_batch(SCHEMA).unwrap();

        let words = [
            "support", "group", "paris", "museum", "dog", "lake", "pizza", "trip",
        ];
        let mut state = 0x9e37_79b9_7f4a_7c15u64;
        let mut next = move |n: u64| {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            state % n
        };
        let mut ids: Vec<Uuid> = Vec::new();
        for step in 0..600 {
            let op = next(10);
            if op < 6 || ids.is_empty() {
                // fresh write (the experience() path)
                let id = Uuid::from_u128(u128::from(next(u64::MAX)) << 64 | step as u128);
                ids.push(id);
            }
            let id = if op < 6 {
                *ids.last().unwrap()
            } else {
                ids[next(ids.len() as u64) as usize]
            };
            let content: Vec<&str> = (0..1 + next(6))
                .map(|_| words[next(words.len() as u64) as usize])
                .collect();
            let content = format!("{} {step}", content.join(" "));
            if op == 9 {
                idx.remove(id).unwrap();
                reference_remove(&reference, &id.to_string());
            } else {
                // op 6..=8 re-upserts an existing id (reconsolidate / re-key path)
                idx.upsert(id, &content, None).unwrap();
                reference_upsert(&reference, &id.to_string(), &content);
            }
        }
        let conn = idx.conn.lock().unwrap();
        let got = fts_dump(&conn);
        assert_eq!(
            got,
            fts_dump(&reference),
            "FTS rows (incl. rowids) must be identical"
        );
        let mirror: Vec<(i64, String)> = got.iter().map(|(r, _, id)| (*r, id.clone())).collect();
        assert_eq!(
            mirror_dump(&conn),
            mirror,
            "mirror must equal (rowid, engram_id)"
        );
        drop(conn);
        for cue in ["support group", "paris museum?", "dog, lake", "pizza trip"] {
            let q = fts5_match_query(cue);
            let mut stmt = reference
                .prepare(
                    "SELECT engram_id FROM engram_fts WHERE engram_fts MATCH ?1 ORDER BY rank LIMIT 50",
                )
                .unwrap();
            let want: Vec<Uuid> = stmt
                .query_map(params![q], |r| r.get::<_, String>(0))
                .unwrap()
                .map(|r| Uuid::parse_str(&r.unwrap()).unwrap())
                .collect();
            assert_eq!(idx.fts_search(cue, 50).unwrap(), want, "cue {cue:?}");
        }
    }

    #[test]
    fn rowid_mirror_is_rebuilt_for_sidecars_it_did_not_write() {
        let dir = tempdir().unwrap();
        let db = dir.path().join("recall_index.sqlite");
        let a = Uuid::from_u128(1);
        let b = Uuid::from_u128(2);
        {
            // A sidecar from before the mirror existed: FTS rows only.
            let conn = Connection::open(&db).unwrap();
            conn.execute_batch(
                "CREATE VIRTUAL TABLE engram_fts USING fts5(content, engram_id UNINDEXED, tokenize='unicode61');",
            )
            .unwrap();
            reference_upsert(&conn, &a.to_string(), "alpha one");
            reference_upsert(&conn, &b.to_string(), "beta two");
        }
        let idx = SidecarIndex::open(&db).unwrap();
        idx.upsert(a, "alpha three", None).unwrap();
        {
            let conn = idx.conn.lock().unwrap();
            let rows = fts_dump(&conn);
            assert_eq!(
                rows.len(),
                2,
                "re-upsert must replace, not duplicate: {rows:?}"
            );
            assert!(rows
                .iter()
                .any(|(_, c, id)| c == "alpha three" && *id == a.to_string()));
            // An older binary writing to the same file does not maintain the mirror.
            reference_upsert(&conn, &b.to_string(), "beta four");
        }
        drop(idx);
        let idx = SidecarIndex::open(&db).unwrap();
        idx.remove(b).unwrap();
        let conn = idx.conn.lock().unwrap();
        let rows = fts_dump(&conn);
        assert_eq!(rows.len(), 1, "{rows:?}");
        assert_eq!(rows[0].2, a.to_string());
        assert_eq!(mirror_dump(&conn), vec![(rows[0].0, a.to_string())]);
    }

    fn unit_vec(i: usize, dim: usize) -> Vec<f32> {
        let mut v = vec![0.0f32; dim];
        v[i % dim] = 1.0;
        v
    }

    #[test]
    fn incremental_hnsw_inserts_without_rebuild() {
        let dir = tempdir().unwrap();
        let db = dir.path().join("recall_index.sqlite");
        let idx = SidecarIndex::open(&db).unwrap();

        for i in 0..256 {
            let id = Uuid::new_v4();
            let vec = unit_vec(i, 8);
            idx.upsert(id, &format!("doc {i} pool exhausted"), Some(&vec))
                .unwrap();
        }

        // Nothing is built until a search needs it.
        assert!(idx.hnsw.lock().unwrap().is_none());
        let hits = idx.semantic_search(&unit_vec(42, 8), 5).unwrap();
        assert!(!hits.is_empty());
        assert_eq!(idx.hnsw.lock().unwrap().as_ref().unwrap().len(), 256);

        // Once built, further vector writes extend it in place.
        for i in 256..260 {
            idx.upsert(Uuid::new_v4(), &format!("doc {i}"), Some(&unit_vec(i, 8)))
                .unwrap();
        }
        assert_eq!(idx.hnsw.lock().unwrap().as_ref().unwrap().len(), 260);
    }

    #[test]
    fn content_only_upsert_skips_hnsw_rebuild() {
        let dir = tempdir().unwrap();
        let db = dir.path().join("recall_index.sqlite");
        let idx = SidecarIndex::open(&db).unwrap();
        let id = Uuid::new_v4();
        let vec = unit_vec(3, 8);
        idx.upsert(id, "alpha beta gamma", Some(&vec)).unwrap();
        idx.semantic_search(&vec, 1).unwrap(); // build it
        let before = idx.hnsw.lock().unwrap().as_ref().unwrap().len();
        idx.upsert(id, "alpha beta gamma delta", Some(&vec))
            .unwrap();
        let guard = idx.hnsw.lock().unwrap();
        let h = guard
            .as_ref()
            .expect("same vector must not drop the built graph");
        assert_eq!(h.len(), before);
    }

    #[test]
    fn fts5_match_query_quotes_every_term() {
        assert_eq!(
            fts5_match_query("Caroline support group?"),
            r#""Caroline" OR "support" OR "group""#
        );
        assert_eq!(
            fts5_match_query("What's Melanie's plan"),
            r#""What" OR "Melanie" OR "plan""#
        );
        assert_eq!(
            fts5_match_query("trip (Paris) - \"museum\": art*, NOT boring"),
            r#""trip" OR "Paris" OR "museum" OR "art" OR "NOT" OR "boring""#
        );
        assert_eq!(fts5_match_query("a? b, c' ...!"), "");
        assert_eq!(fts5_match_query("group GROUP group?"), r#""group""#);
        assert_eq!(
            fts5_match_query("café über straße"),
            r#""café" OR "über" OR "straße""#
        );
    }

    #[test]
    fn fts_search_handles_fts5_special_characters() {
        let dir = tempdir().unwrap();
        let idx = SidecarIndex::open(&dir.path().join("recall_index.sqlite")).unwrap();
        let target = Uuid::new_v4();
        idx.upsert(
            target,
            "Caroline went to the LGBTQ support group on Tuesday",
            None,
        )
        .unwrap();
        idx.upsert(
            Uuid::new_v4(),
            "Melanie painted a sunrise over the lake",
            None,
        )
        .unwrap();

        let cues = [
            "When did Caroline go to the support group?",
            "Caroline's support group",
            "Caroline, support, group",
            "\"Caroline\" \"support group\"",
            "support* group*",
            "Caroline: support group",
            "(Caroline) (support group)",
            "Caroline - support - group",
            "-Caroline support",
            "support AND group NOT",
            "NEAR(support group)",
            "^Caroline +support",
            "\"unbalanced quote Caroline",
        ];
        for cue in cues {
            let hits = idx
                .fts_search(cue, 10)
                .unwrap_or_else(|e| panic!("cue {cue:?} errored: {e}"));
            assert_eq!(
                hits.first(),
                Some(&target),
                "cue {cue:?} missed the target: {hits:?}"
            );
        }
        // Nothing indexable: empty, not an error.
        assert!(idx.fts_search("? ' , \" * : ( ) -", 10).unwrap().is_empty());
    }

    #[test]
    fn fts_match_syntax_errors_are_returned_not_swallowed() {
        let dir = tempdir().unwrap();
        let idx = SidecarIndex::open(&dir.path().join("recall_index.sqlite")).unwrap();
        idx.upsert(Uuid::new_v4(), "support group", None).unwrap();
        // The pre-fix query shape for "support group?" — an FTS5 syntax error.
        assert!(idx.fts_match("support OR group?", 10).is_err());
    }
}
