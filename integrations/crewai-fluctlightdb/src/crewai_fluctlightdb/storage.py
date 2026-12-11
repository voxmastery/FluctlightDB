"""CrewAI unified-memory ``StorageBackend`` on top of a FluctlightDB brain.

Layout under ``path``::

    brain/                     FluctlightDB store: one episode per CrewAI record
    crewai_records.sqlite3     CrewAI fields an episode has no slot for

How a ``MemoryRecord`` maps onto FluctlightDB:

=================  ==========================================================
MemoryRecord       FluctlightDB
=================  ==========================================================
content            episode ``content``
scope              episode ``context`` = ``"<context_prefix>:<scope>"``
importance         episode ``salience``
embedding          episode ``semantic_vector`` (if ``store_vectors_in_brain``)
id                 sidecar only, linked to the episode's ``engram_id``
categories         sidecar only (episodes have no tag list)
metadata           sidecar only (episodes have no free-form metadata)
created_at,        sidecar only (FluctlightDB orders episodes by internal
last_accessed      ticks, not caller-supplied timestamps)
source, private    sidecar only (privacy filtering is done by CrewAI)
=================  ==========================================================

``search()`` scores by exact cosine similarity over the stored embeddings,
which is what the StorageBackend contract expects (a query vector in,
similarity scores out). It does not use FluctlightDB's cue-driven recall: that
recall takes a text cue, and CrewAI hands the backend only a vector. In a local
check, ``activate("", semantic_vector=q)`` did not behave like a
nearest-neighbour search (see the package README). FluctlightDB's own recall is
available through :meth:`FluctlightDBStorage.recall_text`. That method is an
extra and not part of the protocol.

FluctlightDB's separation gate rejects an episode whose words overlap too
much with an existing one (``gate_rejected`` in the write report, nil engram
id). The CrewAI record is still saved in the sidecar, so every protocol method
behaves the same. The record just has no episode of its own in the brain
(``engram_id`` NULL, see :meth:`FluctlightDBStorage.episode_stats`). The
backend forgets only engrams it created itself, so a brain shared with other
tools keeps the rest.
"""

from __future__ import annotations

import asyncio
import json
import math
import os
import sqlite3
import threading
from datetime import datetime, timezone
from pathlib import Path
from typing import Any, Iterable

from crewai.memory.storage.backend import EmbeddingDimensionMismatchError
from crewai.memory.types import MemoryRecord, ScopeInfo

SIDECAR_FILE = "crewai_records.sqlite3"
BRAIN_DIR = "brain"
_SCHEMA_VERSION = "1"
_NIL_UUID = "00000000-0000-0000-0000-000000000000"

_COLUMNS = (
    "id, engram_id, content, scope, categories, metadata, importance, "
    "created_at, created_ts, last_accessed, source, private, embedding"
)


def _default_path() -> Path:
    storage_dir = os.environ.get("CREWAI_STORAGE_DIR")
    if storage_dir:
        return Path(storage_dir) / "fluctlightdb"
    from crewai_core.paths import db_storage_path

    return Path(db_storage_path()) / "fluctlightdb"


def _norm_scope(scope: str | None) -> str:
    s = (scope or "/").strip()
    if not s.startswith("/"):
        s = "/" + s
    s = s.rstrip("/")
    return s or "/"


def _ts(dt: datetime) -> float:
    """Sort key; naive datetimes (CrewAI uses ``utcnow()``) are read as UTC."""
    if dt.tzinfo is None:
        dt = dt.replace(tzinfo=timezone.utc)
    return dt.timestamp()


def _has_vector(embedding: list[float] | None) -> bool:
    return bool(embedding)


def _cosine(a: list[float], b: list[float]) -> float:
    dot = sum(x * y for x, y in zip(a, b))
    na = math.sqrt(sum(x * x for x in a))
    nb = math.sqrt(sum(y * y for y in b))
    if na == 0.0 or nb == 0.0:
        return 0.0
    return dot / (na * nb)


class FluctlightDBStorage:
    """CrewAI ``StorageBackend`` that stores memories as FluctlightDB episodes.

    Args:
        path: Directory for the brain and the sidecar. Defaults to
            ``$CREWAI_STORAGE_DIR/fluctlightdb`` or CrewAI's data dir.
        vector_dim: Expected embedding size. ``None`` infers it from the
            store, or from the first saved embedding.
        brain: An already-open ``fluctlightdb.FluctlightBrain``. If you pass one,
            you keep ownership of it, and ``close()`` only checkpoints it.
            Only engrams created by this backend are ever forgotten.
        store_vectors_in_brain: Also pass each embedding to the episode as
            ``semantic_vector``. Turn this off to keep the brain lexical-only and smaller.
        checkpoint_on_write: Checkpoint the brain after each write call, so
            another process opening the same brain sees the episodes.
        context_prefix: Prefix of the episode ``context`` (``prefix:scope``).
    """

    def __init__(
        self,
        path: str | os.PathLike[str] | None = None,
        vector_dim: int | None = None,
        *,
        brain: Any | None = None,
        store_vectors_in_brain: bool = True,
        checkpoint_on_write: bool = True,
        context_prefix: str = "crewai",
    ) -> None:
        self._path = Path(path) if path is not None else _default_path()
        self._path.mkdir(parents=True, exist_ok=True)
        self._lock = threading.RLock()
        self._store_vectors = store_vectors_in_brain
        self._checkpoint_on_write = checkpoint_on_write
        self._context_prefix = context_prefix
        self._owns_brain = brain is None
        self.gate_rejections = 0  # episodes FluctlightDB's separation gate refused (this session)
        if brain is None:
            from fluctlightdb import FluctlightBrain

            brain = FluctlightBrain.connect(str(self._path / BRAIN_DIR))
        self._brain = brain
        self._db: sqlite3.Connection | None = sqlite3.connect(
            str(self._path / SIDECAR_FILE), check_same_thread=False, isolation_level=None
        )
        self._init_schema()
        stored = self._meta_get("vector_dim")
        if stored and vector_dim and int(stored) != vector_dim and self._count_vectors():
            raise EmbeddingDimensionMismatchError(int(stored), vector_dim)
        self._vector_dim = int(stored) if stored else (vector_dim or 0)
        if vector_dim and not stored:
            # An explicit size is saved right away so a later reopen (with or without
            # the argument) checks embeddings against it.
            self._meta_set("vector_dim", str(vector_dim))

    # ------------------------------------------------------------------ setup

    @property
    def path(self) -> Path:
        return self._path

    @property
    def brain(self) -> Any:
        """The underlying ``FluctlightBrain`` (for FluctlightDB-native calls)."""
        return self._brain

    def _conn(self) -> sqlite3.Connection:
        if self._db is None:
            raise RuntimeError("FluctlightDBStorage is closed")
        return self._db

    def _init_schema(self) -> None:
        db = self._conn()
        db.execute("PRAGMA journal_mode=WAL")
        db.execute(
            "CREATE TABLE IF NOT EXISTS records ("
            " id TEXT PRIMARY KEY, engram_id TEXT, content TEXT NOT NULL,"
            " scope TEXT NOT NULL, categories TEXT NOT NULL, metadata TEXT NOT NULL,"
            " importance REAL NOT NULL, created_at TEXT NOT NULL, created_ts REAL NOT NULL,"
            " last_accessed TEXT NOT NULL, source TEXT, private INTEGER NOT NULL,"
            " embedding TEXT)"
        )
        db.execute("CREATE INDEX IF NOT EXISTS records_scope ON records(scope)")
        db.execute("CREATE INDEX IF NOT EXISTS records_created ON records(created_ts)")
        db.execute("CREATE INDEX IF NOT EXISTS records_engram ON records(engram_id)")
        db.execute("CREATE TABLE IF NOT EXISTS meta (key TEXT PRIMARY KEY, value TEXT)")
        db.execute("CREATE TABLE IF NOT EXISTS owned_engrams (engram_id TEXT PRIMARY KEY)")
        db.execute(
            "INSERT OR IGNORE INTO meta(key, value) VALUES ('schema_version', ?)",
            (_SCHEMA_VERSION,),
        )

    def _meta_get(self, key: str) -> str | None:
        row = self._conn().execute("SELECT value FROM meta WHERE key = ?", (key,)).fetchone()
        return row[0] if row else None

    def _meta_set(self, key: str, value: str) -> None:
        self._conn().execute(
            "INSERT INTO meta(key, value) VALUES (?, ?) "
            "ON CONFLICT(key) DO UPDATE SET value = excluded.value",
            (key, value),
        )

    def _count_vectors(self) -> int:
        row = self._conn().execute(
            "SELECT COUNT(*) FROM records WHERE embedding IS NOT NULL"
        ).fetchone()
        return int(row[0])

    # ---------------------------------------------------------------- helpers

    @staticmethod
    def _scope_clause(scope_prefix: str | None) -> tuple[str, list[Any]]:
        """Path-prefix match: ``/a`` matches ``/a`` and ``/a/b``, not ``/ab``."""
        if scope_prefix is None:
            return "1=1", []
        prefix = _norm_scope(scope_prefix)
        if prefix == "/":
            return "1=1", []
        # substr() = ? is a BINARY (case-sensitive) comparison, like scope equality;
        # LIKE would also match /Team/x for the prefix /team.
        child = prefix + "/"
        return "(scope = ? OR substr(scope, 1, ?) = ?)", [prefix, len(child), child]

    @staticmethod
    def _row_to_record(row: tuple[Any, ...]) -> MemoryRecord:
        (rid, _engram, content, scope, cats, meta, importance, created_at, _cts,
         last_accessed, source, private, embedding) = row
        return MemoryRecord(
            id=rid,
            content=content,
            scope=scope,
            categories=json.loads(cats),
            metadata=json.loads(meta),
            importance=importance,
            created_at=datetime.fromisoformat(created_at),
            last_accessed=datetime.fromisoformat(last_accessed),
            embedding=json.loads(embedding) if embedding else None,
            source=source,
            private=bool(private),
        )

    def _rows(self, where: str, params: Iterable[Any], tail: str = "") -> list[tuple[Any, ...]]:
        sql = f"SELECT {_COLUMNS} FROM records WHERE {where} {tail}"
        return self._conn().execute(sql, list(params)).fetchall()

    def _check_batch_dims(self, records: list[MemoryRecord]) -> int:
        """Return the batch's embedding size (0 if none); raise on any mismatch."""
        batch_dim = 0
        for r in records:
            if not _has_vector(r.embedding):
                continue
            n = len(r.embedding or [])
            if batch_dim == 0:
                batch_dim = n
            elif n != batch_dim:
                raise EmbeddingDimensionMismatchError(batch_dim, n)
        if batch_dim and self._vector_dim and batch_dim != self._vector_dim:
            raise EmbeddingDimensionMismatchError(self._vector_dim, batch_dim)
        return batch_dim

    def _experience(self, record: MemoryRecord) -> tuple[str | None, bool]:
        """Write the episode. Returns ``(engram_id, created_by_us)``."""
        kwargs: dict[str, Any] = {
            "context": f"{self._context_prefix}:{_norm_scope(record.scope)}",
            "salience": float(record.importance),
        }
        if self._store_vectors and _has_vector(record.embedding):
            kwargs["semantic_vector"] = [float(x) for x in record.embedding or []]
        report = self._brain.experience(record.content, **kwargs)
        if not isinstance(report, dict):
            return None, False
        engram = report.get("engram_id")
        if not engram or str(engram) == _NIL_UUID or report.get("gate_rejected"):
            self.gate_rejections += 1
            return None, False
        # A deduplicated write points at an engram that existed before; it may
        # belong to another tool sharing this brain, so it is linked, not owned.
        owned = not report.get("deduplicated")
        if owned:
            self._conn().execute(
                "INSERT OR IGNORE INTO owned_engrams(engram_id) VALUES (?)", (str(engram),)
            )
        return str(engram), owned

    def _forget_unreferenced(self, engram_ids: Iterable[str | None]) -> list[str]:
        """Forget engrams that this backend created and no record points at any more.

        Two records can share one engram (a deduplicated write), so an engram
        stays until both are gone. Engrams this backend did not create are never forgotten.
        """
        db = self._conn()
        forgotten: list[str] = []
        for eid in {e for e in engram_ids if e}:
            if db.execute("SELECT 1 FROM records WHERE engram_id = ? LIMIT 1", (eid,)).fetchone():
                continue
            if not db.execute("SELECT 1 FROM owned_engrams WHERE engram_id = ?", (eid,)).fetchone():
                continue
            self._brain.query({"op": "forget", "engram_id": eid})
            db.execute("DELETE FROM owned_engrams WHERE engram_id = ?", (eid,))
            forgotten.append(eid)
        return forgotten

    def _release_episode(self, record_id: str) -> list[str]:
        """Unlink a record from its episode before rewriting it.

        The separation gate would otherwise reject the rewritten episode as a
        near-copy of the record's own old one.
        """
        db = self._conn()
        row = db.execute("SELECT engram_id FROM records WHERE id = ?", (record_id,)).fetchone()
        if row is None or row[0] is None:
            return []
        db.execute("UPDATE records SET engram_id = NULL WHERE id = ?", (record_id,))
        return self._forget_unreferenced([row[0]])

    def _restore_episodes(self, snapshot: list[tuple[Any, ...]], forgotten: list[str]) -> None:
        # Best effort: re-write the episodes a failed save() had already forgotten.
        # snapshot holds the sidecar rows as they were before the save. The sidecar
        # rollback brought back their links to the forgotten engrams, so each one is
        # pointed at a freshly written episode.
        db = self._conn()
        gone = set(forgotten)
        for eid in gone:
            db.execute("DELETE FROM owned_engrams WHERE engram_id = ?", (eid,))
        for row in snapshot:
            if row[1] not in gone:
                continue
            engram, _owned = self._experience(self._row_to_record(row))
            db.execute("UPDATE records SET engram_id = ? WHERE id = ?", (engram, row[0]))

    def _after_write(self) -> None:
        if self._checkpoint_on_write:
            self._brain.checkpoint()

    def _upsert_row(self, record: MemoryRecord, engram_id: str | None) -> None:
        embedding = (
            json.dumps([float(x) for x in record.embedding or []])
            if _has_vector(record.embedding)
            else None
        )
        self._conn().execute(
            f"INSERT OR REPLACE INTO records ({_COLUMNS}) VALUES (?,?,?,?,?,?,?,?,?,?,?,?,?)",
            (
                record.id,
                engram_id,
                record.content,
                _norm_scope(record.scope),
                json.dumps(list(record.categories)),
                json.dumps(record.metadata, sort_keys=True, default=str),
                float(record.importance),
                record.created_at.isoformat(),
                _ts(record.created_at),
                record.last_accessed.isoformat(),
                record.source,
                1 if record.private else 0,
                embedding,
            ),
        )

    # --------------------------------------------------------------- protocol

    def save(self, records: list[MemoryRecord]) -> None:
        if not records:
            return
        with self._lock:
            batch_dim = self._check_batch_dims(records)
            db = self._conn()
            # The same id twice in one batch is one record (the last one wins), so it
            # gets one episode, not an orphaned first one.
            last: dict[str, MemoryRecord] = {}
            for r in reversed(records):
                last.setdefault(r.id, r)
            records = list(reversed(last.values()))
            snapshot = [row for r in records for row in self._rows("id = ?", [r.id])]
            created: list[str] = []
            forgotten: list[str] = []
            db.execute("BEGIN")
            try:
                for record in records:  # re-saving an existing id replaces it
                    forgotten += self._release_episode(record.id)
                for record in records:
                    engram, owned = self._experience(record)
                    if engram and owned:
                        created.append(engram)
                    self._upsert_row(record, engram)
                if batch_dim and not self._vector_dim:
                    self._vector_dim = batch_dim
                    self._meta_set("vector_dim", str(batch_dim))
                db.execute("COMMIT")
            except BaseException:
                db.execute("ROLLBACK")
                for eid in created:  # rolled back rows and ownership: undo the episodes
                    self._brain.query({"op": "forget", "engram_id": eid})
                try:  # the old episodes were forgotten before the failure: write them again
                    self._restore_episodes(snapshot, forgotten)
                except Exception:  # keep the original error
                    pass
                raise
            self._after_write()

    def search(
        self,
        query_embedding: list[float],
        scope_prefix: str | None = None,
        categories: list[str] | None = None,
        metadata_filter: dict[str, Any] | None = None,
        limit: int = 10,
        min_score: float = 0.0,
    ) -> list[tuple[MemoryRecord, float]]:
        with self._lock:
            if self._vector_dim and len(query_embedding) != self._vector_dim:
                raise EmbeddingDimensionMismatchError(self._vector_dim, len(query_embedding))
            if limit <= 0 or not query_embedding:
                return []
            where, params = self._scope_clause(scope_prefix)
            rows = self._rows(f"{where} AND embedding IS NOT NULL", params)
        query = [float(x) for x in query_embedding]
        scored: list[tuple[float, float, MemoryRecord]] = []
        for row in rows:
            record = self._row_to_record(row)
            if categories and not any(c in record.categories for c in categories):
                continue
            if metadata_filter and not all(
                record.metadata.get(k) == v for k, v in metadata_filter.items()
            ):
                continue
            score = _cosine(query, record.embedding or [])
            if score >= min_score:
                scored.append((score, row[8], record))
        scored.sort(key=lambda t: (t[0], t[1]), reverse=True)
        return [(record, score) for score, _, record in scored[:limit]]

    def delete(
        self,
        scope_prefix: str | None = None,
        categories: list[str] | None = None,
        record_ids: list[str] | None = None,
        older_than: datetime | None = None,
        metadata_filter: dict[str, Any] | None = None,
    ) -> int:
        """Delete records matching **all** given criteria (no criteria: everything)."""
        with self._lock:
            where, params = self._scope_clause(scope_prefix)
            if record_ids is not None:
                if not record_ids:
                    return 0
                where += f" AND id IN ({','.join('?' * len(record_ids))})"
                params += [str(r) for r in record_ids]
            if older_than is not None:
                where += " AND created_ts < ?"
                params.append(_ts(older_than))
            rows = self._rows(where, params)
            doomed: list[tuple[str, str | None]] = []
            for row in rows:
                record = self._row_to_record(row)
                if categories and not any(c in record.categories for c in categories):
                    continue
                if metadata_filter and not all(
                    record.metadata.get(k) == v for k, v in metadata_filter.items()
                ):
                    continue
                doomed.append((record.id, row[1]))
            if not doomed:
                return 0
            db = self._conn()
            db.execute("BEGIN")
            try:
                db.executemany("DELETE FROM records WHERE id = ?", [(rid,) for rid, _ in doomed])
                db.execute("COMMIT")
            except BaseException:
                db.execute("ROLLBACK")
                raise
            self._forget_unreferenced(eid for _, eid in doomed)
            self._after_write()
            return len(doomed)

    def update(self, record: MemoryRecord) -> None:
        """Replace the record with the same ID (inserts it if missing).

        The episode is re-written only when content, scope, importance or
        embedding changed. A ``last_accessed``-only touch updates the sidecar alone.
        """
        with self._lock:
            batch_dim = self._check_batch_dims([record])
            rows = self._rows("id = ?", [record.id])
            if not rows:
                self.save([record])
                return
            old = self._row_to_record(rows[0])
            episode_changed = (
                old.content != record.content
                or _norm_scope(old.scope) != _norm_scope(record.scope)
                or float(old.importance) != float(record.importance)
                or (old.embedding or []) != [float(x) for x in record.embedding or []]
            )
            if not episode_changed:
                self._upsert_row(record, rows[0][1])
                return
            self._release_episode(record.id)
            self._upsert_row(record, None)  # record updated even if the write below fails
            if batch_dim and not self._vector_dim:
                self._vector_dim = batch_dim
                self._meta_set("vector_dim", str(batch_dim))
            engram, _owned = self._experience(record)
            if engram:
                self._conn().execute(
                    "UPDATE records SET engram_id = ? WHERE id = ?", (engram, record.id)
                )
            self._after_write()

    def get_record(self, record_id: str) -> MemoryRecord | None:
        with self._lock:
            rows = self._rows("id = ?", [record_id])
        return self._row_to_record(rows[0]) if rows else None

    def list_records(
        self, scope_prefix: str | None = None, limit: int = 200, offset: int = 0
    ) -> list[MemoryRecord]:
        if limit <= 0 or offset < 0:
            return []
        where, params = self._scope_clause(scope_prefix)
        with self._lock:
            rows = self._rows(
                where, [*params, limit, offset],
                "ORDER BY created_ts DESC, rowid DESC LIMIT ? OFFSET ?",
            )
        return [self._row_to_record(r) for r in rows]

    def _child_scopes(self, parent: str) -> list[str]:
        parent = _norm_scope(parent)
        prefix = "/" if parent == "/" else parent + "/"
        where, params = self._scope_clause(parent)
        scopes = self._conn().execute(
            f"SELECT DISTINCT scope FROM records WHERE {where}", params
        ).fetchall()
        children: set[str] = set()
        for (sc,) in scopes:
            if sc.startswith(prefix) and sc != parent:
                first = sc[len(prefix):].split("/", 1)[0]
                if first:
                    children.add(prefix + first)
        return sorted(children)

    def get_scope_info(self, scope: str) -> ScopeInfo:
        path = _norm_scope(scope)
        where, params = self._scope_clause(path)
        with self._lock:
            db = self._conn()
            count = int(db.execute(f"SELECT COUNT(*) FROM records WHERE {where}", params).fetchone()[0])
            if count == 0:
                return ScopeInfo(path=path)
            cats: set[str] = set()
            for (c,) in db.execute(f"SELECT categories FROM records WHERE {where}", params):
                cats.update(json.loads(c))
            oldest = db.execute(
                f"SELECT created_at FROM records WHERE {where} ORDER BY created_ts ASC LIMIT 1", params
            ).fetchone()[0]
            newest = db.execute(
                f"SELECT created_at FROM records WHERE {where} ORDER BY created_ts DESC LIMIT 1", params
            ).fetchone()[0]
            children = self._child_scopes(path)
        return ScopeInfo(
            path=path,
            record_count=count,
            categories=sorted(cats),
            oldest_record=datetime.fromisoformat(oldest),
            newest_record=datetime.fromisoformat(newest),
            child_scopes=children,
        )

    def list_scopes(self, parent: str = "/") -> list[str]:
        with self._lock:
            return self._child_scopes(parent)

    def list_categories(self, scope_prefix: str | None = None) -> dict[str, int]:
        where, params = self._scope_clause(scope_prefix)
        counts: dict[str, int] = {}
        with self._lock:
            for (c,) in self._conn().execute(f"SELECT categories FROM records WHERE {where}", params):
                for cat in json.loads(c):
                    counts[cat] = counts.get(cat, 0) + 1
        return counts

    def count(self, scope_prefix: str | None = None) -> int:
        where, params = self._scope_clause(scope_prefix)
        with self._lock:
            row = self._conn().execute(f"SELECT COUNT(*) FROM records WHERE {where}", params).fetchone()
        return int(row[0])

    def reset(self, scope_prefix: str | None = None) -> None:
        self.delete(scope_prefix=scope_prefix)

    async def asave(self, records: list[MemoryRecord]) -> None:
        await asyncio.to_thread(self.save, records)

    async def asearch(
        self,
        query_embedding: list[float],
        scope_prefix: str | None = None,
        categories: list[str] | None = None,
        metadata_filter: dict[str, Any] | None = None,
        limit: int = 10,
        min_score: float = 0.0,
    ) -> list[tuple[MemoryRecord, float]]:
        return await asyncio.to_thread(
            self.search, query_embedding, scope_prefix, categories, metadata_filter, limit, min_score
        )

    async def adelete(
        self,
        scope_prefix: str | None = None,
        categories: list[str] | None = None,
        record_ids: list[str] | None = None,
        older_than: datetime | None = None,
        metadata_filter: dict[str, Any] | None = None,
    ) -> int:
        return await asyncio.to_thread(
            self.delete, scope_prefix, categories, record_ids, older_than, metadata_filter
        )

    # ----------------------------------------------------------------- extras

    def recall_text(
        self,
        query: str,
        *,
        limit: int = 10,
        scope_prefix: str | None = None,
        semantic_vector: list[float] | None = None,
    ) -> list[tuple[MemoryRecord, float]]:
        """FluctlightDB's own cue-driven recall, mapped back to CrewAI records.

        This is not part of the StorageBackend protocol, and CrewAI never calls it.
        Scores are FluctlightDB recall scores, not cosine similarities, so
        do not compare them with :meth:`search` scores. Hits on engrams not
        written by this backend (e.g. a shared brain) are skipped.
        """
        with self._lock:
            raw = self._brain.recall(
                query, limit=max(limit * 3, limit), semantic_vector=semantic_vector
            )
            where, params = self._scope_clause(scope_prefix)
            out: list[tuple[MemoryRecord, float]] = []
            seen: set[str] = set()
            for hit in raw.get("hits", []):
                eid = hit.get("engram_id") or hit.get("memory_id")
                if not eid:
                    continue
                for row in self._rows(f"engram_id = ? AND {where}", [eid, *params]):
                    if row[0] in seen:
                        continue
                    seen.add(row[0])
                    out.append((self._row_to_record(row), float(hit.get("score", 0.0))))
                if len(out) >= limit:
                    break
        return out[:limit]

    def episode_stats(self) -> dict[str, int]:
        """How many records have their own FluctlightDB episode."""
        with self._lock:
            total, linked = self._conn().execute(
                "SELECT COUNT(*), COUNT(engram_id) FROM records"
            ).fetchone()
        return {
            "records": int(total),
            "with_episode": int(linked),
            "without_episode": int(total) - int(linked),
            "gate_rejections_this_session": self.gate_rejections,
        }

    def close(self) -> None:
        """Checkpoint the brain and close the sidecar. Safe to call twice."""
        with self._lock:
            if self._db is None:
                return
            try:
                self._brain.checkpoint()
            finally:
                self._db.close()
                self._db = None
                if self._owns_brain:
                    self._brain = None
