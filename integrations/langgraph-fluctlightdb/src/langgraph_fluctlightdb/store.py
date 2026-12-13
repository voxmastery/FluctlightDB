"""LangGraph ``BaseStore`` backed by a FluctlightDB brain.

Layout under ``path``::

    brain/                       FluctlightDB store: one episode per indexed item
    langgraph_store.sqlite3      exact item rows (namespace, key, value, timestamps)

The sidecar is the source of truth for ``get``/``put``/``delete``/
``list_namespaces`` and for filtered listing, because LangGraph expects a
key-value store with exact semantics. FluctlightDB holds the searchable text of
each item as an episode, and ``search(query=...)`` ranks items by FluctlightDB
activation of that query instead of by embedding similarity.

Near-duplicate texts: FluctlightDB's separation gate refuses an episode whose
words overlap too much with an existing one. Such an item is still stored and
returned by ``get``/filtered ``search``. For query search it is linked to the
episode it collided with (when this store owns that episode), so a query that
recalls the episode returns both items.
"""

from __future__ import annotations

import asyncio
import json
import os
import sqlite3
import threading
from collections.abc import Iterable
from datetime import datetime, timezone
from pathlib import Path
from typing import Any

from langgraph.store.base import (
    BaseStore,
    GetOp,
    Item,
    ListNamespacesOp,
    MatchCondition,
    Op,
    PutOp,
    Result,
    SearchItem,
    SearchOp,
    validate_op_namespace,
)
from langgraph.store.base.embed import get_text_at_path, tokenize_path

SIDECAR_FILE = "langgraph_store.sqlite3"
BRAIN_DIR = "brain"
_NIL_UUID = "00000000-0000-0000-0000-000000000000"
_SEP = "."  # namespace labels may not contain "." (LangGraph validates this)


def _ns_to_str(namespace: tuple[str, ...]) -> str:
    return _SEP.join(namespace)


def _str_to_ns(value: str) -> tuple[str, ...]:
    return tuple(value.split(_SEP)) if value else ()


def _now() -> datetime:
    return datetime.now(timezone.utc)


def _does_match(condition: MatchCondition, namespace: tuple[str, ...]) -> bool:
    path = condition.path
    if len(namespace) < len(path):
        return False
    if condition.match_type == "prefix":
        pairs = zip(namespace, path)
    elif condition.match_type == "suffix":
        pairs = zip(reversed(namespace), reversed(path))
    else:
        raise ValueError(f"Unsupported match type: {condition.match_type}")
    return all(p == "*" or k == p for k, p in pairs)


def _apply_operator(value: Any, operator: str, op_value: Any) -> bool:
    if operator == "$eq":
        return value == op_value
    if operator == "$ne":
        return value != op_value
    if value is None:
        return False
    if operator == "$gt":
        return float(value) > float(op_value)
    if operator == "$gte":
        return float(value) >= float(op_value)
    if operator == "$lt":
        return float(value) < float(op_value)
    if operator == "$lte":
        return float(value) <= float(op_value)
    raise ValueError(f"Unsupported operator: {operator}")


def _compare_values(item_value: Any, filter_value: Any) -> bool:
    """JSONB-style comparison, same rules as LangGraph's ``InMemoryStore``."""
    if isinstance(filter_value, dict):
        if any(k.startswith("$") for k in filter_value):
            return all(_apply_operator(item_value, k, v) for k, v in filter_value.items())
        if not isinstance(item_value, dict):
            return False
        return all(_compare_values(item_value.get(k), v) for k, v in filter_value.items())
    if isinstance(filter_value, (list, tuple)):
        return (
            isinstance(item_value, (list, tuple))
            and len(item_value) == len(filter_value)
            and all(_compare_values(a, b) for a, b in zip(item_value, filter_value))
        )
    return item_value == filter_value


def _matches_filter(value: dict[str, Any], flt: dict[str, Any] | None) -> bool:
    if not flt:
        return True
    return all(_compare_values(value.get(k), v) for k, v in flt.items())


def _string_leaves(obj: Any) -> list[str]:
    if isinstance(obj, str):
        return [obj]
    if isinstance(obj, dict):
        return [s for v in obj.values() for s in _string_leaves(v)]
    if isinstance(obj, (list, tuple)):
        return [s for v in obj for s in _string_leaves(v)]
    return []


def extract_text(value: dict[str, Any], fields: list[str] | None) -> str:
    """Text FluctlightDB indexes for ``value``.

    ``fields=None`` or ``["$"]`` joins every string leaf of the value (natural
    text reads better to lexical recall than a JSON dump). Otherwise each field
    is a LangGraph JSON path such as ``"text"``, ``"meta.title"`` or ``"tags[*]"``.
    """
    if not fields or fields == ["$"]:
        return "\n".join(s for s in _string_leaves(value) if s.strip())
    texts: list[str] = []
    for field in fields:
        if field == "$":
            texts.extend(_string_leaves(value))
        else:
            texts.extend(get_text_at_path(value, tokenize_path(field)))
    return "\n".join(t for t in texts if t and t.strip())


_MAX_POOL = 4096

class FluctlightStore(BaseStore):
    """LangGraph long-term memory store on top of FluctlightDB.

    Args:
        path: Directory holding ``brain/`` and the sidecar database. Required
            unless both ``brain`` and ``sidecar_path`` are given.
        brain: An already-open ``fluctlightdb.FluctlightBrain`` to share. The
            store only ever forgets engrams it created itself.
        sidecar_path: Override the sidecar database location.
        index_fields: Default fields to index (LangGraph ``IndexConfig.fields``
            semantics). ``None`` indexes every string in the value. A ``put``
            can override with ``index=[...]`` or skip indexing with ``index=False``.
        context_prefix: Episode ``context`` is ``"<prefix>:<namespace>/<key>"``.
        checkpoint_on_write: Checkpoint the brain after each batch with writes,
            so another process that opens the brain later sees the episodes.
        recall_pool: How many activation hits to pull per query, as a multiple
            of ``offset + limit`` (more hits survive namespace/filter pruning).
    """

    supports_ttl = False

    def __init__(
        self,
        path: str | os.PathLike[str] | None = None,
        *,
        brain: Any | None = None,
        sidecar_path: str | os.PathLike[str] | None = None,
        index_fields: list[str] | None = None,
        context_prefix: str = "langgraph",
        checkpoint_on_write: bool = True,
        recall_pool: int = 4,
    ) -> None:
        if path is None and (brain is None or sidecar_path is None):
            raise ValueError("pass path=, or both brain= and sidecar_path=")
        root = Path(path) if path is not None else None
        if root is not None:
            root.mkdir(parents=True, exist_ok=True)
        self._lock = threading.RLock()
        self._owns_brain = brain is None
        if brain is None:
            from fluctlightdb import FluctlightBrain

            brain = FluctlightBrain.connect(str(root / BRAIN_DIR))  # type: ignore[operator]
        self._brain = brain
        db_path = Path(sidecar_path) if sidecar_path is not None else root / SIDECAR_FILE  # type: ignore[operator]
        self._db: sqlite3.Connection | None = sqlite3.connect(
            str(db_path), check_same_thread=False, isolation_level=None
        )
        self.index_fields = index_fields
        self.context_prefix = context_prefix
        self.checkpoint_on_write = checkpoint_on_write
        self.recall_pool = max(1, int(recall_pool))
        self.gate_rejections = 0
        self._init_schema()

    # ------------------------------------------------------------------ setup

    @property
    def brain(self) -> Any:
        """The underlying ``FluctlightBrain``."""
        return self._brain

    def _conn(self) -> sqlite3.Connection:
        if self._db is None:
            raise RuntimeError("FluctlightStore is closed")
        return self._db

    def _init_schema(self) -> None:
        db = self._conn()
        db.execute("PRAGMA journal_mode=WAL")
        db.execute(
            "CREATE TABLE IF NOT EXISTS items ("
            " ns TEXT NOT NULL, key TEXT NOT NULL, value TEXT NOT NULL,"
            " created_at TEXT NOT NULL, updated_at TEXT NOT NULL,"
            " text TEXT, engram_id TEXT, alias_engram_id TEXT,"
            " PRIMARY KEY (ns, key))"
        )
        db.execute("CREATE INDEX IF NOT EXISTS items_engram ON items(engram_id)")
        db.execute("CREATE INDEX IF NOT EXISTS items_alias ON items(alias_engram_id)")
        db.execute("CREATE INDEX IF NOT EXISTS items_updated ON items(updated_at)")
        db.execute("CREATE TABLE IF NOT EXISTS owned_engrams (engram_id TEXT PRIMARY KEY)")

    def close(self) -> None:
        """Checkpoint the brain and close the sidecar."""
        with self._lock:
            if self._db is None:
                return
            try:
                self._brain.checkpoint()
            finally:
                self._db.close()
                self._db = None
                if self._owns_brain:
                    # Dropping the last reference releases the brain's file lock.
                    self._brain = None

    def __enter__(self) -> "FluctlightStore":
        return self

    def __exit__(self, *exc: Any) -> None:
        self.close()

    # ------------------------------------------------------------------ batch

    def batch(self, ops: Iterable[Op]) -> list[Result]:
        ops = list(ops)
        for op in ops:
            validate_op_namespace(op)
        results: list[Result] = []
        wrote = False
        with self._lock:
            for op in ops:
                if isinstance(op, GetOp):
                    results.append(self._get(op.namespace, op.key))
                elif isinstance(op, SearchOp):
                    results.append(self._search(op))
                elif isinstance(op, ListNamespacesOp):
                    results.append(self._list_namespaces(op))
                elif isinstance(op, PutOp):
                    if op.value is None:
                        self._delete(op.namespace, op.key)
                    else:
                        self._put(op)
                    wrote = True
                    results.append(None)
                else:
                    raise ValueError(f"Unknown operation type: {type(op)}")
            if wrote and self.checkpoint_on_write:
                self._brain.checkpoint()
        return results

    async def abatch(self, ops: Iterable[Op]) -> list[Result]:
        return await asyncio.to_thread(self.batch, list(ops))

    # ------------------------------------------------------------------ rows

    @staticmethod
    def _row_to_item(row: tuple[Any, ...], score: float | None = None, *, search: bool = False) -> Item:
        ns, key, value, created, updated = row[:5]
        kwargs = dict(
            namespace=_str_to_ns(ns),
            key=key,
            value=json.loads(value),
            created_at=datetime.fromisoformat(created),
            updated_at=datetime.fromisoformat(updated),
        )
        if search:
            return SearchItem(score=score, **kwargs)
        return Item(**kwargs)

    def _get(self, namespace: tuple[str, ...], key: str) -> Item | None:
        row = self._conn().execute(
            "SELECT ns, key, value, created_at, updated_at FROM items WHERE ns = ? AND key = ?",
            (_ns_to_str(namespace), key),
        ).fetchone()
        return self._row_to_item(row) if row else None

    def _put(self, op: PutOp) -> None:
        if op.ttl is not None:
            raise NotImplementedError("FluctlightStore does not support ttl; pass ttl=None")
        db = self._conn()
        ns = _ns_to_str(op.namespace)
        value = dict(op.value or {})
        payload = json.dumps(value, ensure_ascii=False, sort_keys=True, default=str)
        prev = db.execute(
            "SELECT created_at, text, engram_id, alias_engram_id FROM items WHERE ns = ? AND key = ?",
            (ns, op.key),
        ).fetchone()
        now = _now().isoformat()
        created = prev[0] if prev else now
        text = "" if op.index is False else extract_text(
            value, self.index_fields if op.index is None else list(op.index)
        )
        if prev and prev[1] == text and (prev[2] or prev[3] or not text):
            # Same indexed text: keep the episode, update the value only.
            db.execute(
                "UPDATE items SET value = ?, updated_at = ? WHERE ns = ? AND key = ?",
                (payload, now, ns, op.key),
            )
            return
        if prev:
            # Unlink first so the separation gate does not compare the new text
            # with this item's own old episode.
            db.execute(
                "UPDATE items SET engram_id = NULL, alias_engram_id = NULL WHERE ns = ? AND key = ?",
                (ns, op.key),
            )
            self._forget_unreferenced([prev[2], prev[3]])
        try:
            engram, alias = self._write_episode(op.namespace, op.key, text) if text else (None, None)
        except BaseException:
            if prev:
                self._restore_links(op.namespace, op.key, prev[1])
            raise
        db.execute(
            "INSERT INTO items(ns, key, value, created_at, updated_at, text, engram_id, alias_engram_id)"
            " VALUES (?, ?, ?, ?, ?, ?, ?, ?)"
            " ON CONFLICT(ns, key) DO UPDATE SET value = excluded.value,"
            " updated_at = excluded.updated_at, text = excluded.text,"
            " engram_id = excluded.engram_id, alias_engram_id = excluded.alias_engram_id",
            (ns, op.key, payload, created, now, text or None, engram, alias),
        )

    def _restore_links(self, namespace: tuple[str, ...], key: str, old_text: str | None) -> None:
        """Put the old value's search links back after a failed replacement."""
        if not old_text:
            return
        try:
            engram, alias = self._write_episode(namespace, key, old_text)
        except Exception:
            return  # the brain is failing; the original error is re-raised
        self._conn().execute(
            "UPDATE items SET engram_id = ?, alias_engram_id = ? WHERE ns = ? AND key = ?",
            (engram, alias, _ns_to_str(namespace), key),
        )

    def _write_episode(
        self, namespace: tuple[str, ...], key: str, text: str
    ) -> tuple[str | None, str | None]:
        ctx = f"{self.context_prefix}:{_ns_to_str(namespace)}/{key}"
        report = self._brain.experience(text, context=ctx, salience=0.6)
        engram = str(report.get("engram_id") or "")
        if engram and engram != _NIL_UUID and not report.get("gate_rejected"):
            self._conn().execute(
                "INSERT OR IGNORE INTO owned_engrams(engram_id) VALUES (?)", (engram,)
            )
            return engram, None
        self.gate_rejections += 1
        return None, self._find_alias(text)

    def _find_alias(self, text: str) -> str | None:
        """The owned episode a gate-rejected text most likely collided with."""
        hits = self._brain.activate(text, limit=5).get("recalls", [])
        db = self._conn()
        for hit in hits:
            eid = str(hit.get("engram_id") or "")
            if eid and db.execute(
                "SELECT 1 FROM owned_engrams WHERE engram_id = ?", (eid,)
            ).fetchone():
                return eid
        return None

    def _forget_unreferenced(self, engram_ids: Iterable[str | None]) -> None:
        db = self._conn()
        for eid in {e for e in engram_ids if e}:
            if db.execute(
                "SELECT 1 FROM items WHERE engram_id = ? OR alias_engram_id = ? LIMIT 1",
                (eid, eid),
            ).fetchone():
                continue
            if not db.execute("SELECT 1 FROM owned_engrams WHERE engram_id = ?", (eid,)).fetchone():
                continue
            self._brain.query({"op": "forget", "engram_id": eid})
            db.execute("DELETE FROM owned_engrams WHERE engram_id = ?", (eid,))

    def _delete(self, namespace: tuple[str, ...], key: str) -> None:
        db = self._conn()
        ns = _ns_to_str(namespace)
        row = db.execute(
            "SELECT engram_id, alias_engram_id FROM items WHERE ns = ? AND key = ?", (ns, key)
        ).fetchone()
        if row is None:
            return
        db.execute("DELETE FROM items WHERE ns = ? AND key = ?", (ns, key))
        self._forget_unreferenced(row)

    # ------------------------------------------------------------------ queries

    def _rows_under(self, prefix: tuple[str, ...]) -> list[tuple[Any, ...]]:
        cols = "ns, key, value, created_at, updated_at, engram_id, alias_engram_id"
        db = self._conn()
        if not prefix:
            return db.execute(f"SELECT {cols} FROM items ORDER BY updated_at DESC, ns, key").fetchall()
        p = _ns_to_str(prefix)
        # substr comparison avoids LIKE wildcards in user-supplied labels.
        return db.execute(
            f"SELECT {cols} FROM items WHERE ns = ? OR substr(ns, 1, ?) = ?"
            " ORDER BY updated_at DESC, ns, key",
            (p, len(p) + 1, p + _SEP),
        ).fetchall()

    def _search(self, op: SearchOp) -> list[SearchItem]:
        offset, limit = max(0, op.offset), max(0, op.limit)
        rows = [
            r for r in self._rows_under(op.namespace_prefix)
            if _matches_filter(json.loads(r[2]), op.filter)
        ]
        if not op.query:
            return [self._row_to_item(r, search=True) for r in rows[offset : offset + limit]]  # type: ignore[misc]
        by_engram: dict[str, list[tuple[Any, ...]]] = {}
        for r in rows:
            for eid in (r[5], r[6]):
                if eid:
                    by_engram.setdefault(eid, []).append(r)
        if not by_engram:
            return []
        want = offset + limit
        # Namespace and filter checks apply after ranking, so widen the pool
        # until the page is full or the brain has no more hits.
        pool = max(want * self.recall_pool, 16)
        while True:
            hits = self._brain.activate(op.query, limit=pool).get("recalls", [])
            out: list[SearchItem] = []
            seen: set[tuple[str, str]] = set()
            for hit in hits:
                for r in by_engram.get(str(hit.get("engram_id") or ""), []):
                    if (r[0], r[1]) in seen:
                        continue
                    seen.add((r[0], r[1]))
                    out.append(self._row_to_item(r, float(hit.get("activation", 0.0)), search=True))  # type: ignore[arg-type]
                if len(out) >= want:
                    break
            if len(out) >= want or len(hits) < pool or pool >= _MAX_POOL:
                return out[offset : offset + limit]
            pool = min(pool * 4, _MAX_POOL)

    def _list_namespaces(self, op: ListNamespacesOp) -> list[tuple[str, ...]]:
        rows = self._conn().execute("SELECT DISTINCT ns FROM items").fetchall()
        namespaces = [_str_to_ns(r[0]) for r in rows]
        if op.match_conditions:
            namespaces = [
                ns for ns in namespaces if all(_does_match(c, ns) for c in op.match_conditions)
            ]
        if op.max_depth is not None:
            namespaces = sorted({ns[: op.max_depth] for ns in namespaces})
        else:
            namespaces = sorted(namespaces)
        return namespaces[op.offset : op.offset + op.limit]

    # ------------------------------------------------------------------ extras

    def stats(self) -> dict[str, int]:
        """Item counts: total, indexed with their own episode, aliased, unindexed."""
        with self._lock:
            db = self._conn()
            total, own, alias, none_ = db.execute(
                "SELECT COUNT(*),"
                " SUM(engram_id IS NOT NULL),"
                " SUM(engram_id IS NULL AND alias_engram_id IS NOT NULL),"
                " SUM(engram_id IS NULL AND alias_engram_id IS NULL)"
                " FROM items"
            ).fetchone()
            return {
                "items": int(total or 0),
                "with_episode": int(own or 0),
                "aliased": int(alias or 0),
                "unindexed": int(none_ or 0),
            }
