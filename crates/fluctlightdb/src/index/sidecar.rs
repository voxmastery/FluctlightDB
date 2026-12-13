//! Persistent recall sidecar: SQLite FTS5 for the lexical lane, nothing else.
//!
//! The sidecar is derived state. Every engram's text and vector live in the brain snapshot
//! (the FLCT5 pack, or a v4 snapshot), so the sidecar can be deleted at any time and is
//! rebuilt from the brain on the next open. It holds no vectors: the semantic lane is
//! served from the brain's in-memory vector slab (exact scan, or the sign-sketch shortlist
//! for large slabs). Older sidecars kept a second full-precision copy of every vector in an
//! `engram_vec` table and rebuilt an HNSW graph from it; that table is dropped on open.

use std::collections::HashSet;
use std::fs;
use std::path::Path;
use std::sync::Mutex;

use rusqlite::{params, Connection};
use uuid::Uuid;

use crate::brain::FluctlightBrain;
use crate::error::{Error, Result};

/// Sidecar layout version, kept in `meta` under [`LAYOUT_KEY`]. 2 = FTS5 rows + rowid
/// mirror only (no `engram_vec`).
pub(crate) const LAYOUT_VERSION: &str = "2";
const LAYOUT_KEY: &str = "layout";

const SCHEMA: &str = r#"
PRAGMA journal_mode=WAL;
CREATE TABLE IF NOT EXISTS meta (key TEXT PRIMARY KEY, value TEXT NOT NULL);
CREATE VIRTUAL TABLE IF NOT EXISTS engram_fts USING fts5(content, engram_id UNINDEXED, tokenize='unicode61');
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
}

impl SidecarIndex {
    pub fn open(db_path: &Path) -> Result<Self> {
        if let Some(parent) = db_path.parent() {
            fs::create_dir_all(parent).map_err(Error::Io)?;
        }
        let conn = Connection::open(db_path)?;
        conn.execute_batch(SCHEMA)?;
        drop_legacy_vectors(&conn)?;
        sync_fts_rows(&conn)?;
        Ok(Self {
            conn: Mutex::new(conn),
        })
    }

    pub fn upsert(&self, engram_id: Uuid, content: &str) -> Result<()> {
        let mut lap = crate::stage_timer::start();
        let id_str = engram_id.to_string();
        let mut conn = self.conn.lock().map_err(lock_err)?;
        // One transaction for the FTS delete + insert and its mirror rows: one commit per
        // write, and the row and mirror can never disagree after a crash.
        let tx = conn.transaction()?;
        delete_fts_rows(&tx, &id_str)?;
        insert_fts_row(&tx, &id_str, content)?;
        tx.commit()?;
        lap.lap("idx.fts");
        Ok(())
    }

    pub fn remove(&self, engram_id: Uuid) -> Result<()> {
        let id_str = engram_id.to_string();
        let mut conn = self.conn.lock().map_err(lock_err)?;
        let tx = conn.transaction()?;
        delete_fts_rows(&tx, &id_str)?;
        tx.commit()?;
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

    /// Does the sidecar index exactly the engrams in `expected` (one FTS row each)?
    ///
    /// Checked on open against the brain snapshot: a sidecar that is missing, was written
    /// by a store that later lost or gained engrams (restore from backup, a copy of only the
    /// snapshot, a crash between snapshot and sidecar commit), or has duplicate rows is
    /// rebuilt from the brain instead of silently answering from the wrong row set.
    pub fn indexes_exactly(&self, expected: &HashSet<Uuid>) -> Result<bool> {
        let conn = self.conn.lock().map_err(lock_err)?;
        let rows: i64 = conn.query_row("SELECT count(*) FROM engram_fts_rows", [], |r| r.get(0))?;
        if rows as usize != expected.len() {
            return Ok(false);
        }
        let mut stmt = conn.prepare("SELECT engram_id FROM engram_fts_rows")?;
        let mut seen: HashSet<Uuid> = HashSet::with_capacity(expected.len());
        let mut q = stmt.query([])?;
        while let Some(row) = q.next()? {
            let id: String = row.get(0)?;
            match Uuid::parse_str(&id) {
                Ok(id) if expected.contains(&id) && seen.insert(id) => {}
                _ => return Ok(false),
            }
        }
        Ok(seen.len() == expected.len())
    }

    pub fn rebuild_from_brain(&self, brain: &FluctlightBrain) -> Result<()> {
        let mut conn = self.conn.lock().map_err(lock_err)?;
        // One transaction: a rebuild of a few thousand rows is one commit, not one each.
        let tx = conn.transaction()?;
        tx.execute_batch("DELETE FROM engram_fts; DELETE FROM engram_fts_rows;")?;
        for e in brain.hippocampus.engrams_for_life(brain.life.life_id) {
            insert_fts_row(&tx, &e.id.to_string(), &e.episode.content)?;
        }
        tx.execute(
            "INSERT INTO meta(key, value) VALUES (?1, ?2)
             ON CONFLICT(key) DO UPDATE SET value=excluded.value",
            params![LAYOUT_KEY, LAYOUT_VERSION],
        )?;
        tx.commit()?;
        Ok(())
    }
}

fn insert_fts_row(conn: &Connection, id_str: &str, content: &str) -> Result<()> {
    conn.prepare_cached("INSERT INTO engram_fts(content, engram_id) VALUES (?1, ?2)")?
        .execute(params![content, id_str])?;
    conn.prepare_cached("INSERT INTO engram_fts_rows(fts_rowid, engram_id) VALUES (?1, ?2)")?
        .execute(params![conn.last_insert_rowid(), id_str])?;
    Ok(())
}

/// Drop the `engram_vec` table an older sidecar kept (a full-precision copy of every vector,
/// used only to rebuild an HNSW graph) and give its pages back to the filesystem.
fn drop_legacy_vectors(conn: &Connection) -> Result<()> {
    let has_vec: bool = conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='table' AND name='engram_vec')",
        [],
        |r| r.get(0),
    )?;
    if has_vec {
        conn.execute_batch("DROP TABLE engram_vec;")?;
        // VACUUM cannot run inside a transaction; it rewrites the file without the freed
        // pages. The truncating checkpoint then empties the `-wal` companion.
        conn.execute_batch("VACUUM; PRAGMA wal_checkpoint(TRUNCATE);")?;
    }
    Ok(())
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
            idx.upsert(a, "alpha apple").unwrap();
            idx.upsert(b, "bravo banana").unwrap();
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
        idx.upsert(c, "charlie cherry").unwrap();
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
                idx.upsert(id, &content).unwrap();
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
        idx.upsert(a, "alpha three").unwrap();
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
        )
        .unwrap();
        idx.upsert(Uuid::new_v4(), "Melanie painted a sunrise over the lake")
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
        idx.upsert(Uuid::new_v4(), "support group").unwrap();
        // The pre-fix query shape for "support group?" — an FTS5 syntax error.
        assert!(idx.fts_match("support OR group?", 10).is_err());
    }
}
