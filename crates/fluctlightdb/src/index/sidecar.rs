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
"#;

pub struct SidecarIndex {
    conn: Mutex<Connection>,
    hnsw: Mutex<LabeledIndex<Cosine, String>>,
}

impl SidecarIndex {
    pub fn open(db_path: &Path) -> Result<Self> {
        if let Some(parent) = db_path.parent() {
            fs::create_dir_all(parent).map_err(Error::Io)?;
        }
        let conn = Connection::open(db_path)?;
        conn.execute_batch(SCHEMA)?;
        let sidecar = Self {
            conn: Mutex::new(conn),
            hnsw: Mutex::new(new_hnsw()),
        };
        sidecar.rebuild_hnsw_from_db()?;
        Ok(sidecar)
    }

    pub fn upsert(&self, engram_id: Uuid, content: &str, vector: Option<&[f32]>) -> Result<()> {
        let id_str = engram_id.to_string();
        let conn = self.conn.lock().map_err(lock_err)?;
        conn.execute(
            "DELETE FROM engram_fts WHERE engram_id = ?1",
            params![id_str],
        )?;
        conn.execute(
            "INSERT INTO engram_fts(content, engram_id) VALUES (?1, ?2)",
            params![content, id_str],
        )?;
        let mut vector_changed = false;
        let mut had_vector = false;
        if let Some(vec) = vector {
            if !vec.is_empty() {
                let prev: Option<Vec<u8>> = conn
                    .query_row(
                        "SELECT vec FROM engram_vec WHERE engram_id = ?1",
                        params![id_str],
                        |row| row.get(0),
                    )
                    .ok();
                had_vector = prev.is_some();
                let blob = vector_to_blob(vec);
                vector_changed = prev.as_ref() != Some(&blob);
                conn.execute(
                    "INSERT INTO engram_vec(engram_id, dim, vec) VALUES (?1, ?2, ?3)
                     ON CONFLICT(engram_id) DO UPDATE SET dim=excluded.dim, vec=excluded.vec",
                    params![id_str, vec.len() as i64, blob],
                )?;
            }
        }
        drop(conn);
        if vector_changed {
            if had_vector {
                // HNSW has no delete — rare update path rebuilds from SQLite.
                self.rebuild_hnsw_from_db()?;
            } else if let Some(vec) = vector {
                self.hnsw_insert(vec, &id_str)?;
            }
        }
        Ok(())
    }

    fn hnsw_insert(&self, vector: &[f32], id_str: &str) -> Result<()> {
        let mut h = self.hnsw.lock().map_err(lock_err)?;
        h.insert(vector.to_vec(), id_str.to_string());
        Ok(())
    }

    pub fn remove(&self, engram_id: Uuid) -> Result<()> {
        let id_str = engram_id.to_string();
        let conn = self.conn.lock().map_err(lock_err)?;
        conn.execute(
            "DELETE FROM engram_fts WHERE engram_id = ?1",
            params![id_str],
        )?;
        conn.execute(
            "DELETE FROM engram_vec WHERE engram_id = ?1",
            params![id_str],
        )?;
        drop(conn);
        self.rebuild_hnsw_from_db()?;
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
        let h = self.hnsw.lock().map_err(lock_err)?;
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
                "DELETE FROM engram_fts; DELETE FROM engram_vec; DELETE FROM meta;",
            )?;
            for e in brain.hippocampus.engrams_for_life(brain.life.life_id) {
                let id_str = e.id.to_string();
                conn.execute(
                    "INSERT INTO engram_fts(content, engram_id) VALUES (?1, ?2)",
                    params![e.episode.content, id_str],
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
        self.rebuild_hnsw_from_db()?;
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
        *self.hnsw.lock().map_err(lock_err)? = h;
        Ok(())
    }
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
    blob.chunks_exact(4)
        .take(dim)
        .map(|c| f32::from_le_bytes([c[0], c[1], c[2], c[3]]))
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

        let h = idx.hnsw.lock().unwrap();
        assert_eq!(h.len(), 256);
        drop(h);

        let hits = idx.semantic_search(&unit_vec(42, 8), 5).unwrap();
        assert!(!hits.is_empty());
    }

    #[test]
    fn content_only_upsert_skips_hnsw_rebuild() {
        let dir = tempdir().unwrap();
        let db = dir.path().join("recall_index.sqlite");
        let idx = SidecarIndex::open(&db).unwrap();
        let id = Uuid::new_v4();
        let vec = unit_vec(3, 8);
        idx.upsert(id, "alpha beta gamma", Some(&vec)).unwrap();
        let before = idx.hnsw.lock().unwrap().len();
        idx.upsert(id, "alpha beta gamma delta", Some(&vec))
            .unwrap();
        assert_eq!(idx.hnsw.lock().unwrap().len(), before);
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
