"""OpenAI Agents SDK session + memory tools backed by a FluctlightDB brain.

Layout under ``path``::

    brain/                          FluctlightDB store (message and fact episodes)
    openai_agents_memory.sqlite3    exact session items, in order, plus fact rows

``FluctlightSession`` implements the Agents SDK ``Session`` protocol. The SDK
replays session items to the model verbatim, so the ordered items live in the
SQLite sidecar. The text of user and assistant messages is also written to the
brain as episodes, which makes past conversations searchable with
:meth:`FluctlightAgentMemory.recall`, across sessions if you want.

:meth:`FluctlightAgentMemory.tools` returns two ``FunctionTool`` objects,
``remember_memory`` and ``recall_memory``, that an agent can call to store and
look up durable facts.
"""

from __future__ import annotations

import asyncio
import json
import os
import sqlite3
import threading
from collections.abc import Iterable
from pathlib import Path
from typing import Any

from agents.memory import SessionSettings, coerce_session_settings, resolve_session_limit

SIDECAR_FILE = "openai_agents_memory.sqlite3"
BRAIN_DIR = "brain"
_NIL_UUID = "00000000-0000-0000-0000-000000000000"


def item_text(item: Any) -> tuple[str | None, str]:
    """``(role, text)`` of a Responses input item, or ``(None, "")`` if it has no message text.

    Handles ``{"role": ..., "content": "..."}`` and content-part lists with
    ``input_text`` / ``output_text`` / ``text`` parts. Tool calls, tool outputs and
    reasoning items return no text: they are stored but not indexed.
    """
    if not isinstance(item, dict):
        return None, ""
    role = item.get("role")
    if role is None or item.get("type") not in (None, "message"):
        return None, ""
    content = item.get("content")
    if isinstance(content, str):
        return str(role), content
    parts: list[str] = []
    if isinstance(content, list):
        for part in content:
            if isinstance(part, dict) and part.get("type") in ("input_text", "output_text", "text"):
                text = part.get("text")
                if isinstance(text, str):
                    parts.append(text)
    return str(role), "\n".join(parts)


_MAX_POOL = 4096

class FluctlightAgentMemory:
    """One FluctlightDB brain + sidecar shared by any number of sessions and tools.

    Args:
        path: Directory for ``brain/`` and the sidecar. Required unless both
            ``brain`` and ``sidecar_path`` are given.
        brain: An already-open ``fluctlightdb.FluctlightBrain`` to share. Only
            engrams created by this object are ever forgotten.
        sidecar_path: Override the sidecar database location.
        index_roles: Message roles whose text is written to the brain.
        context_prefix: Prefix of the episode ``context``.
        checkpoint_on_write: Checkpoint the brain after each write call.
    """

    def __init__(
        self,
        path: str | os.PathLike[str] | None = None,
        *,
        brain: Any | None = None,
        sidecar_path: str | os.PathLike[str] | None = None,
        index_roles: Iterable[str] = ("user", "assistant"),
        context_prefix: str = "openai-agents",
        checkpoint_on_write: bool = True,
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
        self.index_roles = frozenset(index_roles)
        self.context_prefix = context_prefix
        self.checkpoint_on_write = checkpoint_on_write
        self.gate_rejections = 0
        self._init_schema()

    # ------------------------------------------------------------------ setup

    @property
    def brain(self) -> Any:
        return self._brain

    def _conn(self) -> sqlite3.Connection:
        if self._db is None:
            raise RuntimeError("FluctlightAgentMemory is closed")
        return self._db

    def _init_schema(self) -> None:
        db = self._conn()
        db.execute("PRAGMA journal_mode=WAL")
        db.execute(
            "CREATE TABLE IF NOT EXISTS session_items ("
            " id INTEGER PRIMARY KEY AUTOINCREMENT, session_id TEXT NOT NULL,"
            " item TEXT NOT NULL, role TEXT, engram_id TEXT)"
        )
        db.execute("CREATE INDEX IF NOT EXISTS session_items_sid ON session_items(session_id, id)")
        db.execute("CREATE INDEX IF NOT EXISTS session_items_engram ON session_items(engram_id)")
        db.execute(
            "CREATE TABLE IF NOT EXISTS facts ("
            " id INTEGER PRIMARY KEY AUTOINCREMENT, scope TEXT NOT NULL, text TEXT NOT NULL,"
            " engram_id TEXT)"
        )
        db.execute("CREATE INDEX IF NOT EXISTS facts_engram ON facts(engram_id)")
        db.execute("CREATE TABLE IF NOT EXISTS owned_engrams (engram_id TEXT PRIMARY KEY)")

    def close(self) -> None:
        """Checkpoint the brain, close the sidecar and release the brain lock. Safe to call twice."""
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

    def __enter__(self) -> "FluctlightAgentMemory":
        return self

    def __exit__(self, *exc: Any) -> None:
        self.close()

    # ------------------------------------------------------------------ episodes

    def _write_episode(self, text: str, context: str, salience: float) -> str | None:
        report = self._brain.experience(text, context=context, salience=salience)
        eid = str(report.get("engram_id") or "")
        if not eid or eid == _NIL_UUID or report.get("gate_rejected"):
            self.gate_rejections += 1
            return None
        self._conn().execute("INSERT OR IGNORE INTO owned_engrams(engram_id) VALUES (?)", (eid,))
        return eid

    def _forget_unreferenced(self, engram_ids: Iterable[str | None]) -> None:
        db = self._conn()
        for eid in {e for e in engram_ids if e}:
            if db.execute("SELECT 1 FROM session_items WHERE engram_id = ? LIMIT 1", (eid,)).fetchone():
                continue
            if db.execute("SELECT 1 FROM facts WHERE engram_id = ? LIMIT 1", (eid,)).fetchone():
                continue
            if not db.execute("SELECT 1 FROM owned_engrams WHERE engram_id = ?", (eid,)).fetchone():
                continue
            self._brain.query({"op": "forget", "engram_id": eid})
            db.execute("DELETE FROM owned_engrams WHERE engram_id = ?", (eid,))

    def _maybe_checkpoint(self) -> None:
        if self.checkpoint_on_write:
            self._brain.checkpoint()

    # ------------------------------------------------------------------ sessions (sync core)

    def session(
        self, session_id: str, session_settings: SessionSettings | dict[str, Any] | None = None
    ) -> "FluctlightSession":
        """A ``Session`` for ``Runner.run(..., session=...)`` stored in this memory."""
        return FluctlightSession(session_id, self, session_settings=session_settings)

    def _get_items(self, session_id: str, limit: int | None) -> list[dict[str, Any]]:
        with self._lock:
            db = self._conn()
            if limit is None:
                rows = db.execute(
                    "SELECT item FROM session_items WHERE session_id = ? ORDER BY id", (session_id,)
                ).fetchall()
            elif limit <= 0:
                return []
            else:
                rows = db.execute(
                    "SELECT item FROM (SELECT id, item FROM session_items WHERE session_id = ?"
                    " ORDER BY id DESC LIMIT ?) ORDER BY id",
                    (session_id, int(limit)),
                ).fetchall()
            return [json.loads(r[0]) for r in rows]

    def _add_items(self, session_id: str, items: list[Any]) -> None:
        if not items:
            return
        with self._lock:
            db = self._conn()
            for item in items:
                payload = json.dumps(item, ensure_ascii=False, default=str)
                role, text = item_text(item)
                eid = None
                if role in self.index_roles and text.strip():
                    eid = self._write_episode(
                        text, f"{self.context_prefix}:session:{session_id}:{role}", 0.55
                    )
                db.execute(
                    "INSERT INTO session_items(session_id, item, role, engram_id) VALUES (?, ?, ?, ?)",
                    (session_id, payload, role, eid),
                )
            self._maybe_checkpoint()

    def _pop_item(self, session_id: str) -> dict[str, Any] | None:
        with self._lock:
            db = self._conn()
            row = db.execute(
                "SELECT id, item, engram_id FROM session_items WHERE session_id = ?"
                " ORDER BY id DESC LIMIT 1",
                (session_id,),
            ).fetchone()
            if row is None:
                return None
            db.execute("DELETE FROM session_items WHERE id = ?", (row[0],))
            self._forget_unreferenced([row[2]])
            self._maybe_checkpoint()
            return json.loads(row[1])

    def _clear_session(self, session_id: str) -> None:
        with self._lock:
            db = self._conn()
            eids = [r[0] for r in db.execute(
                "SELECT engram_id FROM session_items WHERE session_id = ?", (session_id,)
            )]
            db.execute("DELETE FROM session_items WHERE session_id = ?", (session_id,))
            self._forget_unreferenced(eids)
            self._maybe_checkpoint()

    # ------------------------------------------------------------------ facts + recall

    def remember(self, text: str, *, scope: str = "default", salience: float = 0.7) -> dict[str, Any]:
        """Store a durable fact. Returns ``{"id", "engram_id", "stored_in_brain"}``.

        A fact the separation gate refuses (a near-copy of an existing episode)
        is kept in the sidecar but has no episode of its own; ``recall`` still
        finds the existing near-copy.
        """
        text = text.strip()
        if not text:
            raise ValueError("cannot remember empty text")
        with self._lock:
            eid = self._write_episode(text, f"{self.context_prefix}:fact:{scope}", salience)
            cur = self._conn().execute(
                "INSERT INTO facts(scope, text, engram_id) VALUES (?, ?, ?)", (scope, text, eid)
            )
            self._maybe_checkpoint()
            return {"id": int(cur.lastrowid or 0), "engram_id": eid, "stored_in_brain": eid is not None}

    def forget_fact(self, fact_id: int) -> bool:
        with self._lock:
            db = self._conn()
            row = db.execute("SELECT engram_id FROM facts WHERE id = ?", (fact_id,)).fetchone()
            if row is None:
                return False
            db.execute("DELETE FROM facts WHERE id = ?", (fact_id,))
            self._forget_unreferenced([row[0]])
            self._maybe_checkpoint()
            return True

    def facts(self, scope: str | None = None) -> list[dict[str, Any]]:
        with self._lock:
            sql, args = "SELECT id, scope, text FROM facts", ()
            if scope is not None:
                sql, args = sql + " WHERE scope = ?", (scope,)
            return [
                {"id": r[0], "scope": r[1], "text": r[2]}
                for r in self._conn().execute(sql + " ORDER BY id", args)
            ]

    def recall(
        self,
        query: str,
        *,
        limit: int = 5,
        scope: str | None = None,
        session_id: str | None = None,
        include_messages: bool = True,
        include_facts: bool = True,
    ) -> list[dict[str, Any]]:
        """Rank stored facts and session messages by FluctlightDB activation of ``query``.

        Each hit is ``{"kind": "fact"|"message", "text", "score", ...}`` with
        ``scope``/``id`` for facts and ``session_id``/``role`` for messages.
        ``scope`` filters facts, ``session_id`` filters messages. Episodes this
        object did not write are ignored.
        """
        if limit <= 0 or not query.strip():
            return []
        with self._lock:
            db = self._conn()
            # Filters apply after ranking, so widen the pool until enough hits
            # pass them or the brain has no more to give.
            pool = max(limit * 4, 16)
            while True:
                hits = self._brain.activate(query, limit=pool).get("recalls", [])
                out = self._collect(db, hits, limit, scope, session_id, include_facts, include_messages)
                if len(out) >= limit or len(hits) < pool or pool >= _MAX_POOL:
                    return out[:limit]
                pool = min(pool * 4, _MAX_POOL)

    def _collect(
        self,
        db: Any,
        hits: list[dict[str, Any]],
        limit: int,
        scope: str | None,
        session_id: str | None,
        include_facts: bool,
        include_messages: bool,
    ) -> list[dict[str, Any]]:
        out: list[dict[str, Any]] = []
        for hit in hits:
            eid = str(hit.get("engram_id") or "")
            score = float(hit.get("activation", 0.0))
            if include_facts:
                for fid, fscope, text in db.execute(
                    "SELECT id, scope, text FROM facts WHERE engram_id = ? ORDER BY id", (eid,)
                ):
                    if scope is None or fscope == scope:
                        out.append({"kind": "fact", "id": fid, "scope": fscope, "text": text, "score": score})
            if include_messages:
                for sid, role, item in db.execute(
                    "SELECT session_id, role, item FROM session_items WHERE engram_id = ?", (eid,)
                ):
                    if session_id is None or sid == session_id:
                        out.append({
                            "kind": "message", "session_id": sid, "role": role,
                            "text": item_text(json.loads(item))[1], "score": score,
                        })
            if len(out) >= limit:
                break
        return out

    def tools(
        self, *, scope: str = "default", recall_limit: int = 5, session_id: str | None = None
    ) -> list[Any]:
        """``remember_memory`` and ``recall_memory`` as Agents SDK ``FunctionTool`` objects.

        ``recall_memory`` returns facts in ``scope``. Conversation snippets are
        included only from ``session_id`` when one is given: sessions are not
        tied to scopes, so a scoped tool never searches other sessions.
        """
        from agents import function_tool

        mem = self

        async def remember_memory(text: str) -> str:
            """Store a durable fact about the user or task in long-term memory.

            Args:
                text: One self-contained fact, written so it makes sense without the conversation.
            """
            res = await asyncio.to_thread(mem.remember, text, scope=scope)
            return f"stored fact {res['id']}"

        async def recall_memory(query: str) -> str:
            """Look up facts and past conversation snippets relevant to a query.

            Args:
                query: What to look for, in natural language.
            """
            hits = await asyncio.to_thread(
                mem.recall,
                query,
                limit=recall_limit,
                scope=scope,
                session_id=session_id,
                include_messages=session_id is not None,
            )
            if not hits:
                return "no relevant memories"
            return "\n".join(f"- {h['text']}" for h in hits)

        return [function_tool(remember_memory), function_tool(recall_memory)]


class FluctlightSession:
    """Agents SDK ``Session`` stored in a :class:`FluctlightAgentMemory`.

    ``FluctlightSession("chat-1", "./mem")`` opens (and owns) its own memory;
    ``memory.session("chat-1")`` shares one memory between sessions, which is
    what you want when several sessions use the same brain in one process.
    """

    session_settings: SessionSettings | None = None

    def __init__(
        self,
        session_id: str,
        memory: FluctlightAgentMemory | str | os.PathLike[str],
        *,
        session_settings: SessionSettings | dict[str, Any] | None = None,
    ) -> None:
        self.session_id = session_id
        self._owns_memory = not isinstance(memory, FluctlightAgentMemory)
        self.memory = memory if isinstance(memory, FluctlightAgentMemory) else FluctlightAgentMemory(memory)
        self.session_settings = (
            coerce_session_settings(session_settings) if session_settings is not None else SessionSettings()
        )

    async def get_items(self, limit: int | None = None) -> list[Any]:
        resolved = resolve_session_limit(limit, self.session_settings)
        return await asyncio.to_thread(self.memory._get_items, self.session_id, resolved)

    async def add_items(self, items: list[Any]) -> None:
        await asyncio.to_thread(self.memory._add_items, self.session_id, list(items))

    async def pop_item(self) -> Any | None:
        return await asyncio.to_thread(self.memory._pop_item, self.session_id)

    async def clear_session(self) -> None:
        await asyncio.to_thread(self.memory._clear_session, self.session_id)

    async def recall(self, query: str, *, limit: int = 5) -> list[dict[str, Any]]:
        """Messages of this session relevant to ``query`` (FluctlightDB activation)."""
        return await asyncio.to_thread(
            self.memory.recall, query, limit=limit, session_id=self.session_id, include_facts=False
        )

    def close(self) -> None:
        """Close the memory if this session opened it."""
        if self._owns_memory:
            self.memory.close()
