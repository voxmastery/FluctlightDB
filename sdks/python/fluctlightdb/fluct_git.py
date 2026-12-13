"""``fluctlight-git``: snapshot / log / diff / restore for brains and ``.fluct`` packs.

Store layout (default ``./.fluct-git``, or ``--store`` / ``FLUCTLIGHT_GIT_DIR``)::

    objects/<sha256[:2]>/<sha256[2:]>   file contents and memory lists, by sha256
    snapshots/<id>.json                  one record per snapshot; id = sha256 of the record
    HEAD                                 id of the latest snapshot

A snapshot record lists every brain file (path, size, sha256) and, when the
native engine is installed, points at a memory list (engram id, content,
context, salience, is_core) exported from the brain at snapshot time.
``diff`` compares any two of: snapshot refs, ``.fluct`` packs, brain directories.
"""

from __future__ import annotations

import argparse
import hashlib
import json
import os
import shutil
import sys
import tempfile
import time
from contextlib import contextmanager
from dataclasses import dataclass, field
from pathlib import Path
from typing import Any, Iterator, Optional, Sequence

from .packs import (
    PackError,
    _engine_info,
    _utc_now,
    iter_brain_files,
    safe_relpath,
    unpack_pack,
    verify_pack,
)

STORE_ENV = "FLUCTLIGHT_GIT_DIR"
DEFAULT_STORE = ".fluct-git"
SNAPSHOT_FORMAT = "fluct-snapshot"
SNAPSHOT_VERSION = 1
_CHUNK = 1024 * 1024


class GitError(Exception):
    """User-facing fluctlight-git failure (exit code 1)."""


# --------------------------------------------------------------------------- memories


def _native_available() -> bool:
    try:
        import fluctlightdb_native  # type: ignore  # noqa: F401
    except ImportError:
        return False
    return True


def export_memories(brain_dir: str | os.PathLike[str]) -> Optional[list[dict[str, Any]]]:
    """Memories of the brain at ``brain_dir``, sorted by id.

    Returns ``None`` when the native engine is not installed or the directory
    is not an engine brain (no ``CURRENT``). Opening a brain, even read-only,
    can write sidecar files, so callers pass a private copy (see ``_isolated``).
    """
    if not _native_available() or not (Path(brain_dir) / "CURRENT").is_file():
        return None
    import fluctlightdb_native as native  # type: ignore

    brain = native.Brain.open_readonly(str(brain_dir))
    try:
        snap = json.loads(brain.export_snapshot_json())
    finally:
        del brain
    out = []
    for engram in snap.get("engrams", []):
        episode = engram.get("episode") or {}
        out.append(
            {
                "id": engram.get("id"),
                "content": episode.get("content", ""),
                "context": episode.get("context"),
                "salience": engram.get("salience"),
                "is_core": bool(engram.get("is_core", False)),
            }
        )
    out.sort(key=lambda m: str(m["id"]))
    return out


def _memories_of_copy(write_files: Any) -> Optional[list[dict[str, Any]]]:
    """Run ``write_files(tmp_dir)`` then export memories from that private copy."""
    if not _native_available():
        return None
    with tempfile.TemporaryDirectory(prefix="fluct-git-") as tmp:
        brain = Path(tmp) / "brain"
        write_files(brain)
        return export_memories(brain)


# --------------------------------------------------------------------------- store


def _canonical(obj: Any) -> bytes:
    return json.dumps(obj, sort_keys=True, separators=(",", ":"), ensure_ascii=False).encode("utf-8")


@dataclass
class State:
    """Files (path -> {size, sha256}) plus optional memories for one side of a diff."""

    label: str
    files: dict[str, dict[str, Any]]
    memories: Optional[list[dict[str, Any]]]
    meta: dict[str, Any] = field(default_factory=dict)


def _inside(path: Path, root: Path) -> bool:
    try:
        path.relative_to(root)
        return True
    except ValueError:
        return False


class Store:
    def __init__(self, root: str | os.PathLike[str]) -> None:
        self.root = Path(root)

    # -- layout
    @property
    def objects(self) -> Path:
        return self.root / "objects"

    @property
    def snapshots(self) -> Path:
        return self.root / "snapshots"

    def _object_path(self, digest: str) -> Path:
        return self.objects / digest[:2] / digest[2:]

    def ensure(self) -> None:
        self.objects.mkdir(parents=True, exist_ok=True)
        self.snapshots.mkdir(parents=True, exist_ok=True)

    def exists(self) -> bool:
        return self.snapshots.is_dir()

    # -- objects
    def put_file(self, src: Path) -> tuple[str, int]:
        """Copy ``src`` into the store while hashing it; returns (sha256, size)."""
        self.ensure()
        fd, tmp = tempfile.mkstemp(prefix=".obj-", dir=str(self.objects))
        h = hashlib.sha256()
        size = 0
        try:
            with os.fdopen(fd, "wb") as out, open(src, "rb") as fh:
                while True:
                    chunk = fh.read(_CHUNK)
                    if not chunk:
                        break
                    h.update(chunk)
                    size += len(chunk)
                    out.write(chunk)
            digest = h.hexdigest()
            dest = self._object_path(digest)
            if dest.exists():
                os.unlink(tmp)
            else:
                dest.parent.mkdir(parents=True, exist_ok=True)
                os.replace(tmp, dest)
            return digest, size
        except BaseException:
            if os.path.exists(tmp):
                os.unlink(tmp)
            raise

    def put_bytes(self, data: bytes) -> str:
        digest = hashlib.sha256(data).hexdigest()
        dest = self._object_path(digest)
        if not dest.exists():
            self.ensure()
            dest.parent.mkdir(parents=True, exist_ok=True)
            fd, tmp = tempfile.mkstemp(prefix=".obj-", dir=str(self.objects))
            with os.fdopen(fd, "wb") as out:
                out.write(data)
            os.replace(tmp, dest)
        return digest

    def get_bytes(self, digest: str) -> bytes:
        path = self._object_path(digest)
        if not path.is_file():
            raise GitError(f"object missing from store: {digest}")
        data = path.read_bytes()
        if hashlib.sha256(data).hexdigest() != digest:
            raise GitError(f"object corrupted in store: {digest}")
        return data

    # -- snapshots
    def head(self) -> Optional[str]:
        path = self.root / "HEAD"
        if not path.is_file():
            return None
        value = path.read_text(encoding="utf-8").strip()
        return value or None

    def _write_atomic(self, dest: Path, data: bytes) -> None:
        fd, tmp = tempfile.mkstemp(prefix="." + dest.name + "-", suffix=".tmp", dir=str(dest.parent))
        try:
            with os.fdopen(fd, "wb") as out:
                out.write(data)
            os.replace(tmp, dest)
        except BaseException:
            if os.path.exists(tmp):
                os.unlink(tmp)
            raise

    def _set_head(self, snap_id: str) -> None:
        self._write_atomic(self.root / "HEAD", (snap_id + "\n").encode("utf-8"))

    @contextmanager
    def _locked(self) -> Iterator[None]:
        """Hold the store-wide lock (one writer moves HEAD at a time)."""
        self.ensure()
        fh = open(self.root / "LOCK", "a+b")
        try:
            if os.name == "nt":
                import msvcrt

                while True:
                    try:
                        fh.seek(0)
                        msvcrt.locking(fh.fileno(), msvcrt.LK_LOCK, 1)
                        break
                    except OSError:
                        time.sleep(0.05)
                try:
                    yield
                finally:
                    fh.seek(0)
                    msvcrt.locking(fh.fileno(), msvcrt.LK_UNLCK, 1)
            else:
                import fcntl

                fcntl.flock(fh.fileno(), fcntl.LOCK_EX)
                try:
                    yield
                finally:
                    fcntl.flock(fh.fileno(), fcntl.LOCK_UN)
        finally:
            fh.close()

    def load(self, snap_id: str) -> dict[str, Any]:
        path = self.snapshots / f"{snap_id}.json"
        if not path.is_file():
            raise GitError(f"unknown snapshot: {snap_id}")
        data = path.read_bytes()
        record = json.loads(data)
        if hashlib.sha256(_canonical(record)).hexdigest() != snap_id:
            raise GitError(f"snapshot record corrupted: {snap_id}")
        return record

    def all_ids(self) -> list[str]:
        if not self.snapshots.is_dir():
            return []
        return sorted(p.stem for p in self.snapshots.glob("*.json"))

    def resolve(self, ref: str) -> str:
        """``HEAD``, ``HEAD~N``, a full id, or a unique id prefix (>= 4 hex chars)."""
        if ref == "HEAD" or ref.startswith("HEAD~"):
            current = self.head()
            if current is None:
                raise GitError("store has no snapshots yet")
            steps = 0
            if ref != "HEAD":
                try:
                    steps = int(ref[5:])
                except ValueError:
                    raise GitError(f"bad ref: {ref}") from None
            for _ in range(steps):
                parent = self.load(current).get("parent")
                if parent is None:
                    raise GitError(f"{ref} goes past the first snapshot")
                current = parent
            return current
        if len(ref) < 4 or any(c not in "0123456789abcdef" for c in ref):
            raise GitError(f"bad snapshot ref: {ref!r}")
        matches = [i for i in self.all_ids() if i.startswith(ref)]
        if not matches:
            raise GitError(f"unknown snapshot: {ref}")
        if len(matches) > 1:
            raise GitError(f"ambiguous snapshot prefix {ref}: {len(matches)} matches")
        return matches[0]

    def snapshot(self, brain_dir: str | os.PathLike[str], message: str = "") -> tuple[str, dict[str, Any], bool]:
        """Record ``brain_dir``. Returns (id, record, created); unchanged brains are not re-recorded."""
        root = Path(brain_dir)
        if not root.is_dir():
            raise GitError(f"brain path is not a directory: {root}")
        store_root = self.root.resolve()
        files = []
        for rel, full in iter_brain_files(root):
            # A store kept inside the brain (e.g. the default ./.fluct-git with
            # --brain .) must not snapshot its own objects and records.
            if _inside(full.resolve(), store_root):
                continue
            digest, size = self.put_file(full)
            files.append({"path": rel, "size": size, "sha256": digest})
        memories = _memories_of_copy(lambda dest: self._materialize(files, dest))
        memories_obj = self.put_bytes(_canonical(memories)) if memories is not None else None
        with self._locked():
            parent = self.head()
            if parent is not None:
                prev = self.load(parent)
                if prev["files"] == files and prev.get("memories") == memories_obj:
                    return parent, prev, False
            record = {
                "format": SNAPSHOT_FORMAT,
                "format_version": SNAPSHOT_VERSION,
                "parent": parent,
                "created_at": _utc_now(),
                "message": message,
                "source": str(root.resolve()),
                "engine": _engine_info(),
                "file_count": len(files),
                "total_size": sum(f["size"] for f in files),
                "memory_count": None if memories is None else len(memories),
                "memories": memories_obj,
                "files": files,
            }
            snap_id = hashlib.sha256(_canonical(record)).hexdigest()
            self._write_atomic(self.snapshots / f"{snap_id}.json", _canonical(record))
            self._set_head(snap_id)
        return snap_id, record, True

    def log(self, start: Optional[str] = None) -> list[tuple[str, dict[str, Any]]]:
        out = []
        current = start or self.head()
        while current is not None:
            record = self.load(current)
            out.append((current, record))
            current = record.get("parent")
        return out

    def state(self, snap_id: str) -> State:
        record = self.load(snap_id)
        files = {f["path"]: {"size": f["size"], "sha256": f["sha256"]} for f in record["files"]}
        memories = None
        if record.get("memories"):
            memories = json.loads(self.get_bytes(record["memories"]))
        return State(snap_id[:12], files, memories, {"created_at": record["created_at"], "message": record["message"]})

    def _materialize(self, files: list[dict[str, Any]], dest: Path) -> None:
        for entry in files:
            rel = safe_relpath(entry["path"])
            out = dest.joinpath(*rel.split("/"))
            out.parent.mkdir(parents=True, exist_ok=True)
            out.write_bytes(self.get_bytes(entry["sha256"]))

    def restore(self, snap_id: str, dest: str | os.PathLike[str]) -> dict[str, Any]:
        """Rebuild the brain directory of a snapshot into an empty ``dest`` (hashes re-checked)."""
        record = self.load(snap_id)
        target = Path(dest)
        if target.exists() and (not target.is_dir() or any(target.iterdir())):
            raise GitError(f"destination exists and is not empty: {target}")
        target.parent.mkdir(parents=True, exist_ok=True)
        staging = Path(tempfile.mkdtemp(prefix=".fluct-restore-", dir=str(target.parent))).resolve()
        try:
            self._materialize(record["files"], staging)
            if target.exists():
                target.rmdir()
            os.replace(staging, target)
        except BaseException:
            shutil.rmtree(staging, ignore_errors=True)
            raise
        return record


# --------------------------------------------------------------------------- diff


def state_from_brain(path: Path) -> State:
    """Hash a live brain directory; memories come from a private copy of the same bytes."""
    with tempfile.TemporaryDirectory(prefix="fluct-git-") as tmp:
        copy = Path(tmp) / "brain"
        files = {}
        for rel, full in iter_brain_files(path):
            out = copy.joinpath(*rel.split("/"))
            out.parent.mkdir(parents=True, exist_ok=True)
            h = hashlib.sha256()
            size = 0
            with open(full, "rb") as fh, open(out, "wb") as dst:
                for chunk in iter(lambda: fh.read(_CHUNK), b""):
                    h.update(chunk)
                    size += len(chunk)
                    dst.write(chunk)
            files[rel] = {"size": size, "sha256": h.hexdigest()}
        return State(str(path), files, export_memories(copy))


def state_from_pack(path: Path) -> State:
    manifest = verify_pack(path)
    files = {f["path"]: {"size": f["size"], "sha256": f["sha256"]} for f in manifest["files"]}
    memories = _memories_of_copy(lambda dest: unpack_pack(path, dest))
    return State(str(path), files, memories, {"created_at": manifest["created_at"]})


def load_state(store: Store, ref: str) -> State:
    path = Path(ref)
    if path.is_dir():
        return state_from_brain(path)
    if path.is_file():
        return state_from_pack(path)
    return store.state(store.resolve(ref))


def diff_states(a: State, b: State) -> dict[str, Any]:
    fa, fb = a.files, b.files
    files = {
        "added": [{"path": p, **fb[p]} for p in sorted(set(fb) - set(fa))],
        "removed": [{"path": p, **fa[p]} for p in sorted(set(fa) - set(fb))],
        "changed": [
            {"path": p, "size_before": fa[p]["size"], "size_after": fb[p]["size"]}
            for p in sorted(set(fa) & set(fb))
            if fa[p]["sha256"] != fb[p]["sha256"]
        ],
    }
    result: dict[str, Any] = {"a": a.label, "b": b.label, "files": files, "memories": None}
    if a.memories is not None and b.memories is not None:
        ma = {m["id"]: m for m in a.memories}
        mb = {m["id"]: m for m in b.memories}
        changed = []
        for mid in sorted(set(ma) & set(mb)):
            fields = [k for k in ("content", "context", "salience", "is_core") if ma[mid].get(k) != mb[mid].get(k)]
            if fields:
                changed.append({"id": mid, "fields": fields, "before": ma[mid], "after": mb[mid]})
        result["memories"] = {
            "added": [mb[i] for i in sorted(set(mb) - set(ma))],
            "removed": [ma[i] for i in sorted(set(ma) - set(mb))],
            "changed": changed,
        }
    return result


def _short(text: Any, width: int = 72) -> str:
    s = " ".join(str(text).split())
    return s if len(s) <= width else s[: width - 1] + "…"


def format_diff(d: dict[str, Any]) -> str:
    lines = [f"diff {d['a']} -> {d['b']}"]
    mem = d["memories"]
    if mem is None:
        lines.append("memories: not compared (one side is not an engine brain, or fluctlightdb-native is not installed)")
    else:
        lines.append(f"memories: +{len(mem['added'])} -{len(mem['removed'])} ~{len(mem['changed'])}")
        for m in mem["added"]:
            lines.append(f"  + {m['id']}  {_short(m['content'])}")
        for m in mem["removed"]:
            lines.append(f"  - {m['id']}  {_short(m['content'])}")
        for c in mem["changed"]:
            lines.append(f"  ~ {c['id']}  [{', '.join(c['fields'])}]  {_short(c['after']['content'])}")
    f = d["files"]
    lines.append(f"files: +{len(f['added'])} -{len(f['removed'])} ~{len(f['changed'])}")
    for x in f["added"]:
        lines.append(f"  + {x['path']} ({x['size']} B)")
    for x in f["removed"]:
        lines.append(f"  - {x['path']} ({x['size']} B)")
    for x in f["changed"]:
        lines.append(f"  ~ {x['path']} ({x['size_before']} -> {x['size_after']} B)")
    return "\n".join(lines) + "\n"


# --------------------------------------------------------------------------- CLI


def build_parser() -> argparse.ArgumentParser:
    p = argparse.ArgumentParser(prog="fluctlight-git", description="Snapshot, log, diff and restore brain states.")
    p.add_argument(
        "--store",
        default=os.environ.get(STORE_ENV, DEFAULT_STORE),
        help=f"snapshot store directory (default ${STORE_ENV} or {DEFAULT_STORE})",
    )
    sub = p.add_subparsers(dest="cmd", required=True)
    s = sub.add_parser("snapshot", help="record the current state of a brain")
    s.add_argument("--brain", default=os.environ.get("FLUCTLIGHT_BRAIN_PATH"), help="brain directory")
    s.add_argument("-m", "--message", default="", help="snapshot message")
    s.add_argument("--json", action="store_true")
    lg = sub.add_parser("log", help="list snapshots, newest first")
    lg.add_argument("-n", "--max-count", type=int, default=None)
    lg.add_argument("--json", action="store_true")
    d = sub.add_parser("diff", help="compare two snapshots, .fluct packs or brain directories")
    d.add_argument("a", help="snapshot ref (HEAD, HEAD~N, id prefix), .fluct file or brain dir")
    d.add_argument("b", nargs="?", default=None, help="second operand (default: HEAD)")
    d.add_argument("--json", action="store_true")
    r = sub.add_parser("restore", help="rebuild a snapshot into an empty directory")
    r.add_argument("ref")
    r.add_argument("--dest", required=True)
    return p


def main(argv: Optional[Sequence[str]] = None) -> int:
    args = build_parser().parse_args(list(argv) if argv is not None else None)
    store = Store(args.store)
    try:
        if args.cmd == "snapshot":
            if not args.brain:
                sys.stderr.write("fluctlight-git snapshot: pass --brain DIR or set FLUCTLIGHT_BRAIN_PATH\n")
                return 2
            snap_id, record, created = store.snapshot(args.brain, args.message)
            if args.json:
                print(json.dumps({"id": snap_id, "created": created, **record}, indent=2))
            elif created:
                mem = record["memory_count"]
                print(
                    f"snapshot {snap_id[:12]}: {record['file_count']} files, "
                    f"{'?' if mem is None else mem} memories"
                )
            else:
                print(f"unchanged since {snap_id[:12]}; no new snapshot")
            return 0
        if args.cmd == "log":
            if not store.exists():
                raise GitError(f"no snapshot store at {store.root}")
            entries = store.log()
            if args.max_count is not None:
                entries = entries[: args.max_count]
            if args.json:
                print(json.dumps([{"id": i, **{k: v for k, v in r.items() if k != "files"}} for i, r in entries], indent=2))
            else:
                for snap_id, r in entries:
                    mem = r.get("memory_count")
                    msg = f"  {r['message']}" if r.get("message") else ""
                    print(
                        f"{snap_id[:12]}  {r['created_at']}  files={r['file_count']} "
                        f"memories={'?' if mem is None else mem}{msg}"
                    )
            return 0
        if args.cmd == "diff":
            b_ref = args.b or "HEAD"
            result = diff_states(load_state(store, args.a), load_state(store, b_ref))
            sys.stdout.write(json.dumps(result, indent=2) + "\n" if args.json else format_diff(result))
            return 0
        if args.cmd == "restore":
            snap_id = store.resolve(args.ref)
            record = store.restore(snap_id, args.dest)
            print(f"restored {snap_id[:12]} into {args.dest}: {record['file_count']} files")
            return 0
    except (GitError, PackError) as exc:
        sys.stderr.write(f"fluctlight-git: {exc}\n")
        return 1
    return 2


if __name__ == "__main__":
    raise SystemExit(main())
