"""FluctlightDB Swarm Bus v2 sidecar: async brain persistence + HTTP compatibility.

The hot path lives in the Rust daemon `swarm-busd` (bus.sock). This process is the single
owner of the real FluctlightDB brain at swarm_brain/ and does two things:

1. Persister thread: tails messages.jsonl (the bus journal) and writes every message into the
   brain with FluctlightBrain.experience(), checkpointing in batches. Progress is recorded in
   persist.map (seq, id, engram_id, status) and persist.state.json, so a crash of either
   process resumes exactly where it stopped. The engine's separation gate can reject
   near-duplicate text; those writes are retried with a salt line and, failing that, recorded
   as `rejected` (the message is still durable in the journal).
2. HTTP JSON API on 127.0.0.1:8765 and bus.http.sock with the v1 routes
   (/health /post /inbox /recall /status /f /pack), implemented on top of bus.sock.
"""
from __future__ import annotations

import hashlib
import io
import json
import os
import shutil
import signal
import socket
import socketserver
import sys
import tarfile
import tempfile
import threading
import time
import uuid
from datetime import datetime, timezone
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from importlib import metadata
from typing import Any
from urllib.parse import parse_qs, urlparse

from .client import KIND_CODE, Bus, BusError, frame_v1, q1

ROOT = os.environ.get("SWARM_ROOT", os.path.join(tempfile.gettempdir(), "fluctlight-swarm"))
BRAIN_DIR = os.path.join(ROOT, "swarm_brain")
JSONL = os.path.join(ROOT, "messages.jsonl")
META = os.path.join(ROOT, "bus.meta.jsonl")
MAP = os.path.join(ROOT, "persist.map")
STATE = os.path.join(ROOT, "persist.state.json")
PACK = os.path.join(ROOT, "swarm.fluct")
SOCK_HTTP = os.path.join(ROOT, "bus.http.sock")
HOST = "127.0.0.1"
PORT = int(os.environ.get("SWARM_PORT", "8765"))
KINDS = set(KIND_CODE)
MAX_BODY = 1 << 20
BATCH = int(os.environ.get("SWARM_PERSIST_BATCH", "64"))
IDLE_S = float(os.environ.get("SWARM_PERSIST_IDLE_MS", "20")) / 1000.0
CKPT_S = float(os.environ.get("SWARM_CHECKPOINT_S", "2"))

# The engine (fluctlightdb + fluctlightdb-native) is imported in main(), so this module can be
# imported (and its helpers tested) without the native extension installed.

LOCK = threading.RLock()  # guards BRAIN
STARTED = time.time()
BRAIN = None
STOP = threading.Event()
TL = threading.local()


def now_iso() -> str:
    return datetime.now(timezone.utc).astimezone().isoformat(timespec="milliseconds")


def log(msg: str) -> None:
    print("%s %s" % (now_iso(), msg), flush=True)


def _native_module_path() -> str | None:
    try:
        import fluctlightdb_native  # noqa: PLC0415
    except ImportError:
        return None
    return getattr(fluctlightdb_native, "__file__", None)


def engine_info() -> dict[str, Any]:
    def ver(p: str):
        try:
            return metadata.version(p)
        except metadata.PackageNotFoundError:
            return None

    return {
        "fluctlightdb": ver("fluctlightdb"),
        "fluctlightdb_native": ver("fluctlightdb-native"),
        "python_pkg": os.path.dirname(os.path.dirname(os.path.abspath(__file__))),
        "native_module": _native_module_path(),
    }


MEM = {"count": 0, "inflight": 0}


def memory_count(fresh: bool = False) -> int:
    """Engram count of the brain; cached by the persister so HTTP posts never wait on the engine."""
    if fresh:
        with LOCK:
            MEM["count"] = int(BRAIN.status().get("engrams", 0) or 0)
    return MEM["count"]


def bus() -> Bus:
    b = getattr(TL, "bus", None)
    if b is None:
        b = TL.bus = Bus(load_dict=False)
    return b


def bus_call(fn):
    """Run fn(bus) with one reconnect if the Rust daemon was restarted."""
    try:
        return fn(bus())
    except (OSError, ConnectionError):
        TL.bus = None
        return fn(bus())


class ApiError(Exception):
    def __init__(self, status: int, message: str):
        super().__init__(message)
        self.status = status
        self.message = message


# ---------------------------------------------------------------- persister
class Persister(threading.Thread):
    """Journal -> brain. At-least-once delivery made idempotent by the per-message id."""

    def __init__(self):
        super().__init__(daemon=True, name="persist")
        self.offset = 0            # byte offset into messages.jsonl of the next unread line
        self.seq = 0               # last journal seq handled
        self.dict_lines = 0        # dictionary entries from bus.meta.jsonl already stored in the brain
        self.engram: dict[int, str] = {}   # seq -> engram_id (persisted ones)
        self.counts = {"persisted": 0, "salted": 0, "rejected": 0, "legacy": 0, "replay_dedup": 0}
        self.unverified = 0        # records after the saved state that may already be in the brain WAL
        self.last_error = None
        self.write_failures: dict[int, int] = {}   # seq -> consecutive failed brain writes
        self.journal_seq = 0
        self.idle = threading.Event()
        self.mapfh = None
        self.last_ckpt = time.monotonic()
        self.checkpoints = 0

    def load(self) -> None:
        if os.path.exists(MAP):
            with open(MAP, "r", encoding="utf-8") as fh:
                for line in fh:
                    p = line.rstrip("\n").split("\t")
                    if len(p) < 4 or not p[0].isdigit():
                        continue
                    seq = int(p[0])
                    if p[3] in ("ok", "salted", "legacy", "dedup"):
                        self.engram[seq] = p[2]
                    key = {"ok": "persisted", "salted": "salted", "legacy": "legacy", "dedup": "replay_dedup", "rejected": "rejected"}.get(p[3])
                    if key:
                        self.counts[key] += 1
                    self.seq = max(self.seq, seq)
        if os.path.exists(STATE):
            try:
                st = json.load(open(STATE))
                self.dict_lines = int(st.get("dict_lines", 0))
            except (ValueError, OSError):
                pass
        # the map is appended (and fsynced) after the brain write, so at most the records of the
        # last in-flight batch can be in the brain WAL without a map line: verify those by id
        self.unverified = BATCH + 1
        self.mapfh = open(MAP, "a", encoding="utf-8")

    def content_of(self, m: dict[str, Any]) -> tuple[str, str]:
        header = "[swarm %s] %s -> %s" % (m["kind"], m["from"], m["to"])
        if m.get("topic"):
            header += " | topic: %s" % m["topic"]
        header += " | id: %s | seq: %s" % (m["id"], m["seq"])
        if m.get("ref"):
            header += " | re: %s" % m["ref"]
        content = "%s\n%s" % (header, m["message"])
        if m.get("files"):
            content += "\nfiles: " + ", ".join(m["files"])
        context = "swarm:%s from:%s to:%s" % (m["kind"], m["from"], m["to"])
        if m.get("topic"):
            context += " topic:%s" % m["topic"]
        return content, context

    def in_brain(self, msg_id: str) -> str | None:
        try:
            raw = BRAIN.recall(msg_id, limit=5)
        except Exception:  # noqa: BLE001
            return None
        for h in (raw or {}).get("hits", []) or []:
            if ("id: %s" % msg_id) in (h.get("content") or ""):
                return h.get("engram_id") or h.get("memory_id")
        return None

    def write(self, m: dict[str, Any]) -> tuple[str, str]:
        """Returns (engram_id, status)."""
        if m.get("engram_id"):
            return m["engram_id"], "legacy"  # written synchronously by the v1 daemon
        content, context = self.content_of(m)
        kind, topic = m["kind"], m.get("topic") or ""
        kw = dict(context=context, salience=0.7 if kind in ("decision", "contract", "blocker") else 0.55,
                  agent_id=m["from"], speaker=m["from"],
                  tags=["swarm", "kind:%s" % kind, "to:%s" % m["to"]] + (["topic:%s" % topic] if topic else []),
                  topic=topic or None)
        with LOCK:
            if self.unverified > 0:
                self.unverified -= 1
                eid = self.in_brain(m["id"])
                if eid:
                    return eid, "dedup"
            res = BRAIN.experience(content, **kw) or {}
            status = "ok"
            tries = 0
            while res.get("gate_rejected") and tries < 4:
                tries += 1
                status = "salted"
                salt = " ".join(uuid.uuid4().hex[:8] for _ in range(4 * tries))
                res = BRAIN.experience(content + "\n~ " + salt, **kw) or {}
        if res.get("gate_rejected"):
            return "-", "rejected"
        return str(res.get("engram_id")), status

    def flush(self, pending: list[str], checkpoint: bool = True) -> None:
        """Record progress. experience() is already durable in the engine WAL, so the (O(brain size))
        checkpoint only runs when idle or every CKPT_S seconds; the map is fsynced every batch."""
        if checkpoint or time.monotonic() - self.last_ckpt > CKPT_S:
            with LOCK:
                BRAIN.checkpoint()
            self.last_ckpt = time.monotonic()
            self.checkpoints += 1
        memory_count(fresh=True)
        if pending:
            self.mapfh.write("".join(pending))
            self.mapfh.flush()
            os.fsync(self.mapfh.fileno())
        tmp = STATE + ".tmp"
        with open(tmp, "w") as fh:
            json.dump({"seq": self.seq, "dict_lines": self.dict_lines, "counts": self.counts, "ts": now_iso()}, fh)
        os.replace(tmp, STATE)

    def persist_dict(self) -> None:
        """Store newly learned dictionary entries (bus.meta.jsonl) in the brain."""
        try:
            lines = [l for l in open(META, "r", encoding="utf-8") if l.startswith('{"d"')]
        except OSError:
            return
        if len(lines) <= self.dict_lines:
            return
        new = []
        for l in lines[self.dict_lines:]:
            try:
                ns, code, val = json.loads(l)["d"]
                new.append("%s%s=%s" % (ns, code, val))
            except (ValueError, KeyError):
                continue
        if new:
            content = "[swarm dict] entries %d-%d of the v2 wire dictionary\n@D %s" % (self.dict_lines + 1, len(lines), " ".join(new))
            with LOCK:
                res = BRAIN.experience(content, context="swarm:dict", salience=0.6, agent_id="swarm-bus", tags=["swarm", "dict"]) or {}
                if res.get("gate_rejected"):
                    BRAIN.experience(content + "\n~ " + " ".join(uuid.uuid4().hex[:8] for _ in range(8)), context="swarm:dict",
                                     salience=0.6, agent_id="swarm-bus", tags=["swarm", "dict"])
        self.dict_lines = len(lines)

    def run(self) -> None:
        buf = b""
        fh = None
        pending: list[str] = []
        last_flush = time.monotonic()
        while not STOP.is_set():
            try:
                if fh is None:
                    if not os.path.exists(JSONL):
                        time.sleep(0.05)
                        continue
                    fh = open(JSONL, "rb")
                chunk = fh.read(1 << 16)
                if not chunk and b"\n" not in buf:   # a complete line still pending (failed write) is retried below
                    if fh.tell() > os.path.getsize(JSONL):   # journal was truncated (torn tail dropped)
                        fh.close()
                        fh, buf = None, b""
                        continue
                    if pending or time.monotonic() - last_flush > 1.0:
                        before = self.dict_lines
                        self.persist_dict()
                        if pending or self.dict_lines != before:
                            self.flush(pending)
                        pending = []
                        last_flush = time.monotonic()
                    self.idle.set()
                    time.sleep(IDLE_S)
                    continue
                buf += chunk
                while True:
                    nl = buf.find(b"\n")
                    if nl < 0:
                        break
                    line = buf[:nl]
                    try:
                        m = json.loads(line)
                        seq = int(m["seq"])
                    except (ValueError, KeyError, TypeError):
                        buf = buf[nl + 1:]
                        continue
                    self.journal_seq = max(self.journal_seq, seq)
                    if seq <= self.seq:
                        buf = buf[nl + 1:]
                        continue
                    self.idle.clear()
                    # the line stays in buf until the brain write succeeds: an engine error is retried
                    # (after the backoff below) instead of skipping this seq and saving later progress
                    try:
                        eid, status = self.write(m)
                    except Exception:
                        # never advance past a failed record: retry with backoff (status shows last_error)
                        n = self.write_failures.get(seq, 0) + 1
                        self.write_failures[seq] = n
                        STOP.wait(min(30.0, 0.5 * (2 ** min(n, 6))))
                        raise
                    self.write_failures.pop(seq, None)
                    buf = buf[nl + 1:]
                    key = {"ok": "persisted", "salted": "salted", "legacy": "legacy", "dedup": "replay_dedup", "rejected": "rejected"}[status]
                    self.counts[key] += 1
                    if status != "rejected":
                        self.engram[seq] = eid
                    self.seq = seq
                    pending.append("%d\t%s\t%s\t%s\n" % (seq, m.get("id"), eid, status))
                    if len(pending) >= BATCH:
                        self.flush(pending, checkpoint=False)
                        pending = []
                        last_flush = time.monotonic()
                    if MEM["inflight"]:
                        time.sleep(0.001)   # the engine call holds the GIL: let waiting HTTP handlers run
            except Exception as exc:  # noqa: BLE001
                self.last_error = "%s: %s" % (type(exc).__name__, exc)
                log("persist error: %s" % self.last_error)
                time.sleep(0.5)
        try:
            self.flush(pending)
        except Exception as exc:  # noqa: BLE001
            log("final flush failed: %s" % exc)

    def stats(self) -> dict[str, Any]:
        return {"persisted_seq": self.seq, "journal_seq": self.journal_seq, "lag": max(0, self.journal_seq - self.seq),
                "counts": dict(self.counts), "checkpoints": self.checkpoints, "last_error": self.last_error}

    def drain(self, timeout: float = 30.0) -> bool:
        """Wait until every journaled message has been handled."""
        end = time.monotonic() + timeout
        target = None
        while time.monotonic() < end:
            try:
                target = int(bus_call(lambda b: b.health()).split()[1].split("=")[1])
            except Exception:  # noqa: BLE001
                target = self.journal_seq
            if self.seq >= target and self.idle.is_set():
                return True
            time.sleep(0.01)
        return False


PERSIST: Persister | None = None


# ---------------------------------------------------------------- API (on top of bus.sock)
def with_engram(m: dict[str, Any]) -> dict[str, Any]:
    if "engram_id" not in m:
        m["engram_id"] = PERSIST.engram.get(m["seq"])
    m.setdefault("deduplicated", False)
    return m


def frame_of(m: dict[str, Any]) -> str:
    kv = ["m=%s" % q1(m.get("message", ""))]
    if m.get("files"):
        kv.append("f=%s" % q1(",".join(m["files"])))
    kv.append("id=%s" % m.get("id"))
    kv.append("n=%s" % m["seq"])
    return "%s>%s|%s|%s|%s" % (q1(m.get("from", "")), q1(m.get("to", "all")), KIND_CODE.get(m.get("kind"), "S"),
                             q1(m.get("topic") or "-"), ";".join(kv))


def api(fn):
    try:
        return bus_call(fn)
    except BusError as exc:
        raise ApiError(exc.status or 400, str(exc)[1:].split(" ", 1)[-1])
    except (OSError, ConnectionError) as exc:
        raise ApiError(503, "bus daemon unreachable: %s" % exc)


def do_post(body: dict[str, Any], sync: bool = False) -> dict[str, Any]:
    if "frame" in body and "message" not in body:
        frame = str(body["frame"])
    else:
        sender = str(body.get("from") or "").strip()
        message = str(body.get("message") or "").strip()
        kind = str(body.get("kind") or "status").strip().lower()
        files = body.get("files") or []
        if not sender:
            raise ApiError(400, "'from' is required")
        if not message:
            raise ApiError(400, "'message' is required")
        if kind not in KINDS:
            raise ApiError(400, "'kind' must be one of %s" % sorted(KINDS))
        if isinstance(files, str):
            files = [files]
        if not isinstance(files, list):
            raise ApiError(400, "'files' must be a list")
        frame = frame_v1(sender, message, str(body.get("to") or "all").strip() or "all", kind,
                         str(body.get("topic") or "").strip(), [str(f) for f in files])
    res = api(lambda b: b.post_frame(frame))
    rec = api(lambda b: b.json_since(res["seq"] - 1, 1))[0]
    engram = None
    if sync:  # optional v1-style behaviour: wait for the brain write
        end = time.monotonic() + 10
        while time.monotonic() < end and PERSIST.seq < res["seq"]:
            time.sleep(0.002)
        engram = PERSIST.engram.get(res["seq"])
    return {"ok": True, "id": res["id"], "engram_id": engram, "persist": "done" if engram else "async",
            "ts": rec["ts"], "seq": res["seq"], "memory_count": memory_count()}


def do_inbox(q: dict[str, list[str]]) -> dict[str, Any]:
    agent = (q.get("for") or [""])[0].strip()
    if not agent:
        raise ApiError(400, "'for' query parameter is required")
    since = (q.get("since") or [""])[0].strip()
    try:
        limit = int((q.get("limit") or ["20"])[0])
    except ValueError:
        raise ApiError(400, "'limit' must be an integer")
    limit = max(1, min(limit, 1000))
    include_self = (q.get("include_self") or ["0"])[0] in ("1", "true", "yes")
    topic = (q.get("topic") or [""])[0].strip()
    total, msgs = api(lambda b: b.json_inbox(agent, limit, since.replace(" ", "+") or None, include_self, topic or None))
    msgs = [with_engram(m) for m in msgs]
    return {"ok": True, "for": agent, "count": len(msgs), "total_matching": total, "messages": msgs}


def do_recall(body: dict[str, Any]) -> dict[str, Any]:
    query = str(body.get("query") or "").strip()
    if not query:
        raise ApiError(400, "'query' is required")
    try:
        limit = int(body.get("limit") or 8)
    except (TypeError, ValueError):
        raise ApiError(400, "'limit' must be an integer")
    limit = max(1, min(limit, 100))
    if body.get("deep"):
        # real engine recall over what has been persisted so far (v1 behaviour, milliseconds)
        with LOCK:
            raw = BRAIN.recall(query, limit=limit)
        by_engram = {e: s for s, e in PERSIST.engram.items()}
        hits = []
        for h in (raw or {}).get("hits", []) or []:
            eid = h.get("engram_id") or h.get("memory_id")
            seq = by_engram.get(eid)
            src = api(lambda b: b.json_since(seq - 1, 1))[0] if seq else None
            hits.append({"engram_id": eid, "score": h.get("score"), "lane": h.get("lane"), "content": h.get("content"),
                         "context": h.get("context"), "verified": h.get("verified"),
                         "message_id": src.get("id") if src else None, "seq": seq, "ts": src.get("ts") if src else None,
                         "from": src.get("from") if src else None, "to": src.get("to") if src else None,
                         "kind": src.get("kind") if src else None, "topic": src.get("topic") if src else None})
        return {"ok": True, "engine": "fluctlightdb FluctlightBrain.recall (recall_unified, real native engine)", "query": query,
                "mode": (raw or {}).get("mode"), "lanes_used": (raw or {}).get("lanes_used"), "count": len(hits), "hits": hits}
    rows = api(lambda b: b.json_recall(query, limit))
    hits = [{"engram_id": PERSIST.engram.get(m["seq"]) or m.get("engram_id"), "score": m.get("score"), "lane": "bus-bm25",
             "content": m["message"], "context": "swarm:%s from:%s to:%s" % (m["kind"], m["from"], m["to"]), "verified": None,
             "message_id": m["id"], "seq": m["seq"], "ts": m["ts"], "from": m["from"], "to": m["to"], "kind": m["kind"],
             "topic": m["topic"]} for m in rows]
    return {"ok": True, "engine": "swarm-busd in-memory BM25 + symbol index (pass deep=true for FluctlightBrain.recall)",
            "query": query, "mode": "bus", "lanes_used": ["bus-bm25"], "count": len(hits), "hits": hits}


def recall_frame(h: dict[str, Any]) -> str:
    kv = ["s=%.3f" % float(h.get("score") or 0.0)]
    if h.get("message_id"):
        kv.append("id=%s" % h["message_id"])
    text = h.get("content") or ""
    lines = text.split("\n")
    if lines and lines[0].startswith("[swarm ") and len(lines) > 1:
        text = " ".join(lines[1:])
    kv.append("m=%s" % q1(text.replace("\n", " ")))
    return "%s>%s|%s|%s|%s" % (q1(h.get("from") or "?"), q1(h.get("to") or "?"), KIND_CODE.get(h.get("kind") or "", "R"),
                             q1(h.get("topic") or "-"), ";".join(kv))


def do_health() -> dict[str, Any]:
    try:
        bus_health = bus_call(lambda b: b.health())
    except Exception as exc:  # noqa: BLE001
        bus_health = "unreachable: %s" % exc
    return {"ok": True, "version": 2, "brain_dir": BRAIN_DIR, "memory_count": memory_count(fresh=PERSIST.idle.is_set()),
            "uptime_s": round(time.time() - STARTED, 3), "pid": os.getpid(), "ppid": os.getppid(), "engine": engine_info(),
            "bus": bus_health, "persist": PERSIST.stats()}


def do_status() -> dict[str, Any]:
    st = api(lambda b: b.status())
    with LOCK:
        bs = BRAIN.status()
    st["recent_events"] = [with_engram(m) for m in st.get("recent_events", [])]
    st.update({"ok": True, "brain_dir": BRAIN_DIR, "total_memories": int(bs.get("engrams", 0) or 0),
               "synapses": bs.get("synapses"), "persist": PERSIST.stats(), "bus_pid": st.pop("pid", None),
               "bus_uptime_s": st.pop("uptime_s", None), "uptime_s": round(time.time() - STARTED, 3),
               "pack": PACK if os.path.exists(PACK) else None})
    return st


def handle_wire_text(raw: str) -> str:
    """POST /f: forward dense wire lines (v1 or v2) to bus.sock."""
    lines = [l for l in raw.splitlines() if l.strip()]
    out, i = [], 0
    while i < len(lines):
        l = lines[i]
        n = 0
        if l.startswith("converse "):
            p = l.split()
            n = int(p[2]) if len(p) > 2 and p[2].isdigit() else 0
        req = "\n".join(lines[i:i + 1 + n])
        i += 1 + n
        try:
            out.append(bus_call(lambda b: b.raw(req)))
        except (OSError, ConnectionError) as exc:
            out.append("!503 bus daemon unreachable: %s" % exc)
    return "\n".join(out) or "!empty"


def _sha256(path: str) -> str:
    d = hashlib.sha256()
    with open(path, "rb") as fh:
        for chunk in iter(lambda: fh.read(1 << 16), b""):
            d.update(chunk)
    return d.hexdigest()


def _files_under(root: str):
    out = []
    for dirpath, _dirs, files in os.walk(root):
        for name in sorted(files):
            full = os.path.join(dirpath, name)
            if os.path.isfile(full) and not os.path.islink(full):
                out.append((os.path.relpath(full, root).replace(os.sep, "/"), full))
    out.sort()
    return out


def do_pack() -> dict[str, Any]:
    """Write swarm.fluct: gzipped tar of the checkpointed brain dir (Studio .fluct pack layout)."""
    drained = PERSIST.drain(60.0)
    with LOCK:
        BRAIN.checkpoint()
        scratch = tempfile.mkdtemp(prefix="pack-", dir=ROOT)
        copy = os.path.join(scratch, "brain")
        shutil.copytree(BRAIN_DIR, copy, symlinks=False)
        count = int(BRAIN.status().get("engrams", 0) or 0)
        pst = PERSIST.stats()
    try:
        files = [{"path": "brain/%s" % rel, "bytes": os.path.getsize(full), "sha256": _sha256(full)}
                 for rel, full in _files_under(copy)]
        manifest = {
            "format": "fluct-pack",
            "pack_version": 1,
            "note": "Gzipped tar of a checkpointed FluctlightDB brain directory (swarm bus v2, async-persisted).",
            "created_at": time.time(),
            "engine": engine_info(),
            "brain": {"engrams": count},
            "bus": {"persisted_seq": pst["persisted_seq"], "journal_seq": pst["journal_seq"], "counts": pst["counts"], "drained": drained},
            "files": files,
        }
        tmp_pack = os.path.join(scratch, "swarm.fluct")
        with tarfile.open(tmp_pack, "w:gz", format=tarfile.PAX_FORMAT) as tar:
            data = json.dumps(manifest, indent=1).encode("utf-8")
            info = tarfile.TarInfo("manifest.json")
            info.size = len(data)
            info.mtime = int(time.time())
            info.mode = 0o600
            tar.addfile(info, io.BytesIO(data))
            for rel, full in _files_under(copy):
                tar.add(full, arcname="brain/%s" % rel, recursive=False)
        os.replace(tmp_pack, PACK)
    finally:
        shutil.rmtree(scratch, ignore_errors=True)
    return {"ok": True, "pack": PACK, "bytes": os.path.getsize(PACK), "files": len(files), "memory_count": count,
            "persisted_seq": pst["persisted_seq"], "journal_seq": pst["journal_seq"], "drained": drained}


class UnixHTTPServer(ThreadingHTTPServer):
    address_family = getattr(socket, "AF_UNIX", socket.AF_INET)  # Unix only; see main()

    def server_bind(self) -> None:
        socketserver.TCPServer.server_bind(self)
        self.server_name = "localhost"
        self.server_port = 0


class Handler(BaseHTTPRequestHandler):
    server_version = "FluctlightSwarmBus/2.0"
    protocol_version = "HTTP/1.0"

    def address_string(self) -> str:
        return "unix" if not isinstance(self.client_address, tuple) or not self.client_address else str(self.client_address[0])

    def log_message(self, fmt: str, *args: Any) -> None:
        if os.environ.get("SWARM_HTTP_LOG", "1") == "1":
            sys.stderr.write("%s %s\n" % (now_iso(), fmt % args))

    def _send(self, status: int, payload: dict[str, Any]) -> None:
        data = json.dumps(payload, ensure_ascii=False, indent=1).encode("utf-8")
        self.send_response(status)
        self.send_header("Content-Type", "application/json; charset=utf-8")
        self.send_header("Content-Length", str(len(data)))
        self.end_headers()
        self.wfile.write(data)

    def _send_text(self, status: int, text: str) -> None:
        data = (text + "\n").encode("utf-8")
        self.send_response(status)
        self.send_header("Content-Type", "text/plain; charset=utf-8")
        self.send_header("Content-Length", str(len(data)))
        self.end_headers()
        self.wfile.write(data)

    def _body(self) -> dict[str, Any]:
        n = int(self.headers.get("Content-Length") or 0)
        if n > MAX_BODY:
            raise ApiError(413, "body too large")
        if n == 0:
            return {}
        try:
            data = json.loads(self.rfile.read(n).decode("utf-8"))
        except (json.JSONDecodeError, UnicodeDecodeError):
            raise ApiError(400, "body must be JSON")
        if not isinstance(data, dict):
            raise ApiError(400, "body must be a JSON object")
        return data

    def _route(self, method: str) -> None:
        MEM["inflight"] += 1
        try:
            self._route2(method)
        finally:
            MEM["inflight"] -= 1

    def _route2(self, method: str) -> None:
        url = urlparse(self.path)
        q = parse_qs(url.query)
        flag = lambda k: (q.get(k) or ["0"])[0] in ("1", "true", "yes")  # noqa: E731
        try:
            if method == "GET" and url.path == "/health":
                return self._send(200, do_health())
            if method == "GET" and url.path == "/status":
                return self._send(200, do_status())
            if method == "GET" and url.path == "/inbox":
                res = do_inbox(q)
                if flag("compact"):
                    return self._send_text(200, "\n".join(frame_of(m) for m in res["messages"]) or "-")
                return self._send(200, res)
            if method == "POST" and url.path == "/post":
                res = do_post(self._body(), sync=flag("sync"))
                if flag("compact"):
                    return self._send_text(200, "ok %s %s %s" % (res["seq"], res["id"], res["engram_id"] or "-"))
                return self._send(200, res)
            if method == "POST" and url.path == "/f":
                n = int(self.headers.get("Content-Length") or 0)
                raw = self.rfile.read(min(n, MAX_BODY)).decode("utf-8", "replace")
                return self._send_text(200, handle_wire_text(raw))
            if method == "POST" and url.path == "/recall":
                body = self._body()
                if flag("deep"):
                    body["deep"] = True
                res = do_recall(body)
                if body.get("compact") or flag("compact"):
                    return self._send_text(200, "\n".join(recall_frame(h) for h in res["hits"]) or "-")
                return self._send(200, res)
            if method == "POST" and url.path == "/pack":
                return self._send(200, do_pack())
            raise ApiError(404, "no route %s %s" % (method, url.path))
        except ApiError as exc:
            self._send(exc.status, {"ok": False, "error": exc.message})
        except Exception as exc:  # noqa: BLE001
            self._send(500, {"ok": False, "error": "%s: %s" % (type(exc).__name__, exc)})

    def do_GET(self) -> None:  # noqa: N802
        self._route("GET")

    def do_POST(self) -> None:  # noqa: N802
        self._route("POST")


def main() -> None:
    global BRAIN, PERSIST
    # Windows: HTTP on 127.0.0.1 only, no bus.http.sock. Keyed on the platform, not on AF_UNIX:
    # CPython 3.9+ defines AF_UNIX on Windows too, while the Windows daemon speaks 127.0.0.1 TCP.
    unix = sys.platform != "win32"
    try:
        from fluctlightdb import connect_embedded  # real Python + Rust engine
    except ImportError as e:  # pragma: no cover - depends on the install
        sys.exit("fluctlight-swarm-sidecar: needs fluctlightdb[native] (%s)" % e)
    os.makedirs(ROOT, exist_ok=True)
    BRAIN = connect_embedded(BRAIN_DIR)
    memory_count(fresh=True)
    PERSIST = Persister()
    PERSIST.load()
    PERSIST.start()
    servers = [ThreadingHTTPServer((HOST, PORT), Handler)]
    if unix:
        try:
            os.unlink(SOCK_HTTP)
        except FileNotFoundError:
            pass
        servers.append(UnixHTTPServer(SOCK_HTTP, Handler))
    for srv in servers:
        srv.daemon_threads = True
    if unix:
        os.chmod(SOCK_HTTP, 0o600)

    def stop(signum, _frame):
        STOP.set()
        for srv in servers:
            threading.Thread(target=srv.shutdown, daemon=True).start()

    signal.signal(signal.SIGTERM, stop)
    signal.signal(signal.SIGINT, stop)
    if unix:
        threading.Thread(target=servers[1].serve_forever, daemon=True).start()
    # Windows cannot send SIGTERM to a background process: swarm-bus-stop.ps1 creates
    # <root>/sidecar.stop and this watcher shuts down cleanly (persist, checkpoint). Honored on
    # every platform (SIGTERM stays primary on Linux/macOS) so Linux CI tests the same stop path.
    stop_file = os.path.join(ROOT, "sidecar.stop")
    try:
        os.unlink(stop_file)
    except FileNotFoundError:
        pass

    def watch_stop() -> None:
        while not STOP.is_set():
            if os.path.exists(stop_file):
                try:
                    os.unlink(stop_file)
                except FileNotFoundError:
                    pass
                stop(signal.SIGTERM, None)
                return
            time.sleep(0.2)

    threading.Thread(target=watch_stop, daemon=True).start()
    log("swarm sidecar v2 pid=%d: persisting %s -> %s (resume after seq %d), http://%s:%d%s engine=%s" % (
        os.getpid(), JSONL, BRAIN_DIR, PERSIST.seq, HOST, PORT, (" + unix:" + SOCK_HTTP) if unix else "", engine_info()))
    try:
        servers[0].serve_forever()
    finally:
        STOP.set()
        for srv in servers[1:]:
            srv.shutdown()
        PERSIST.join(timeout=20)
        with LOCK:
            try:
                BRAIN.checkpoint()
            except Exception:  # noqa: BLE001
                pass
        for srv in servers:
            srv.server_close()
        try:
            os.unlink(SOCK_HTTP)
        except FileNotFoundError:
            pass


if __name__ == "__main__":
    main()
