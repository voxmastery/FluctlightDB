"""``.fluct`` Brain Packs: a portable single-file archive of a brain directory.

Layout (format_version 1): a gzip-compressed tar whose first member is
``manifest.json`` and whose remaining members are ``brain/<relpath>``, one per
file listed in the manifest::

    {
      "format": "fluct-pack",
      "format_version": 1,
      "created_at": "2026-12-13T18:46:00Z",
      "engine": {"name": "fluctlightdb", "version": "0.5.24", "native_version": "0.5.24"},
      "brain_name": "my-brain",
      "file_count": 2,
      "total_size": 1234,
      "files": [{"path": "CURRENT", "size": 25, "sha256": "<64 hex>"}, ...]
    }

``unpack_pack`` checks every member against the manifest (size and sha256),
rejects missing or extra members, absolute or ``..`` paths, links and device
entries, and only moves the result into place once everything verified.
"""

from __future__ import annotations

import datetime as _dt
import hashlib
import io
import json
import os
import shutil
import tarfile
import tempfile
import zlib
from pathlib import Path, PurePosixPath
from typing import Any, BinaryIO, Iterator, Optional, Union

PACK_FORMAT = "fluct-pack"
PACK_FORMAT_VERSION = 1
PACK_SUFFIX = ".fluct"
MANIFEST_NAME = "manifest.json"
BRAIN_PREFIX = "brain/"
# A manifest for millions of files stays well below this; anything bigger is hostile.
MAX_MANIFEST_BYTES = 64 * 1024 * 1024
_CHUNK = 1024 * 1024

PathLike = Union[str, "os.PathLike[str]"]


class PackError(Exception):
    """The pack is malformed, tampered with, unsafe, or the brain cannot be packed."""


def _engine_info() -> dict[str, Any]:
    from importlib.metadata import PackageNotFoundError, version

    def _ver(name: str) -> Optional[str]:
        try:
            return version(name)
        except PackageNotFoundError:
            return None

    return {
        "name": "fluctlightdb",
        "version": _ver("fluctlightdb") or "unknown",
        "native_version": _ver("fluctlightdb-native"),
    }


def _utc_now() -> str:
    now = _dt.datetime.now(_dt.timezone.utc).replace(microsecond=0)
    return now.strftime("%Y-%m-%dT%H:%M:%SZ")


def _is_excluded(rel: str) -> bool:
    """Lock files are host-local runtime state, never part of a portable brain."""
    name = rel.rsplit("/", 1)[-1]
    return name == ".brain.lock" or name.endswith(".lock")


def safe_relpath(path: Any) -> str:
    """Return ``path`` if it is a safe relative POSIX path, else raise ``PackError``."""
    if not isinstance(path, str) or not path:
        raise PackError(f"unsafe path in pack: {path!r}")
    if "\x00" in path or "\\" in path:
        raise PackError(f"unsafe path in pack: {path!r}")
    if path.startswith("/") or (len(path) >= 2 and path[1] == ":"):
        raise PackError(f"absolute path in pack: {path!r}")
    parts = path.split("/")
    if any(part in ("", ".", "..") for part in parts):
        raise PackError(f"path traversal in pack: {path!r}")
    return str(PurePosixPath(path))


def sha256_file(path: PathLike) -> tuple[str, int]:
    h = hashlib.sha256()
    size = 0
    with open(path, "rb") as fh:
        while True:
            chunk = fh.read(_CHUNK)
            if not chunk:
                break
            h.update(chunk)
            size += len(chunk)
    return h.hexdigest(), size


def iter_brain_files(brain_dir: PathLike) -> Iterator[tuple[str, Path]]:
    """Yield ``(posix_relpath, abs_path)`` for every packable file, sorted by path.

    Symlinks and special files are refused: a pack must be self-contained.
    """
    root = Path(brain_dir)
    found: list[tuple[str, Path]] = []
    for dirpath, dirnames, filenames in os.walk(root, followlinks=False):
        dirnames.sort()
        for name in list(dirnames):
            full = Path(dirpath) / name
            if full.is_symlink():
                raise PackError(f"refusing to pack symlinked directory: {full}")
        for name in filenames:
            full = Path(dirpath) / name
            rel = full.relative_to(root).as_posix()
            if _is_excluded(rel):
                continue
            if full.is_symlink() or not full.is_file():
                raise PackError(f"refusing to pack non-regular file: {full}")
            found.append((safe_relpath(rel), full))
    found.sort(key=lambda item: item[0])
    return iter(found)


def build_file_manifest(brain_dir: PathLike) -> list[dict[str, Any]]:
    files = []
    for rel, full in iter_brain_files(brain_dir):
        digest, size = sha256_file(full)
        files.append({"path": rel, "size": size, "sha256": digest})
    return files


def _is_within(path: Path, root: Path) -> bool:
    try:
        path.relative_to(root)
        return True
    except ValueError:
        return False


def _require_brain_dir(brain_dir: PathLike) -> Path:
    root = Path(brain_dir)
    if not root.exists():
        raise PackError(f"brain path does not exist: {root}")
    if not root.is_dir():
        raise PackError(f"brain path is not a directory: {root}")
    return root


class _HashingReader(io.RawIOBase):
    """Read exactly ``size`` bytes from ``fh`` while hashing them."""

    def __init__(self, fh: BinaryIO, size: int) -> None:
        self._fh = fh
        self._left = size
        self.hash = hashlib.sha256()

    def readable(self) -> bool:
        return True

    def read(self, n: int = -1) -> bytes:
        if self._left <= 0:
            return b""
        if n is None or n < 0 or n > self._left:
            n = self._left
        data = self._fh.read(n)
        self._left -= len(data)
        self.hash.update(data)
        return data


def pack_brain(brain_dir: PathLike, out_path: PathLike, *, overwrite: bool = False) -> dict[str, Any]:
    """Write ``brain_dir`` to a single ``.fluct`` file and return its manifest.

    No brain lock is taken (a live server may hold it). Instead every file is
    hashed twice, once for the manifest and once while it is archived; if the
    brain changed in between, packing fails instead of producing a torn pack.
    """
    root = _require_brain_dir(brain_dir)
    out = Path(out_path)
    if out.exists() and not overwrite:
        raise PackError(f"output already exists: {out}")
    if _is_within(out.resolve(), root.resolve()):
        raise PackError(f"output pack must not be inside the brain directory: {out}")

    files = build_file_manifest(root)
    manifest = {
        "format": PACK_FORMAT,
        "format_version": PACK_FORMAT_VERSION,
        "created_at": _utc_now(),
        "engine": _engine_info(),
        "brain_name": root.resolve().name,
        "file_count": len(files),
        "total_size": sum(f["size"] for f in files),
        "files": files,
    }
    manifest_bytes = json.dumps(manifest, indent=2, sort_keys=True).encode("utf-8")

    out.parent.mkdir(parents=True, exist_ok=True)
    fd, tmp_name = tempfile.mkstemp(prefix=".fluct-pack-", suffix=".tmp", dir=str(out.parent))
    try:
        with os.fdopen(fd, "wb") as raw, tarfile.open(fileobj=raw, mode="w:gz", format=tarfile.PAX_FORMAT) as tar:
            tar.addfile(_tarinfo(MANIFEST_NAME, len(manifest_bytes)), io.BytesIO(manifest_bytes))
            for entry in files:
                full = root / entry["path"]
                with open(full, "rb") as fh:
                    reader = _HashingReader(fh, entry["size"])
                    tar.addfile(_tarinfo(BRAIN_PREFIX + entry["path"], entry["size"]), reader)
                    if fh.read(1):
                        raise PackError(f"brain changed during pack (file grew): {entry['path']}")
                if reader.hash.hexdigest() != entry["sha256"]:
                    raise PackError(f"brain changed during pack: {entry['path']}")
            # A checkpoint published after the first walk adds files the manifest
            # does not list while CURRENT may already name them; walk again so such
            # a pack fails here instead of restoring a brain that cannot open.
            if [rel for rel, _ in iter_brain_files(root)] != [f["path"] for f in files]:
                raise PackError("brain changed during pack (files added or removed)")
        os.replace(tmp_name, out)
    except tarfile.TarError as exc:
        _unlink_quiet(tmp_name)
        raise PackError(f"failed to write pack: {exc}") from exc
    except OSError as exc:
        _unlink_quiet(tmp_name)
        if "unexpected end of data" in str(exc):
            raise PackError("brain changed during pack (file shrank)") from exc
        raise
    except BaseException:
        _unlink_quiet(tmp_name)
        raise
    return manifest


def _tarinfo(name: str, size: int) -> tarfile.TarInfo:
    info = tarfile.TarInfo(name)
    info.size = size
    info.mode = 0o600
    info.mtime = 0
    info.uid = info.gid = 0
    info.uname = info.gname = ""
    info.type = tarfile.REGTYPE
    return info


def _unlink_quiet(path: PathLike) -> None:
    try:
        os.unlink(path)
    except OSError:
        pass


def _validate_manifest(manifest: Any) -> dict[str, Any]:
    if not isinstance(manifest, dict):
        raise PackError("manifest is not a JSON object")
    if manifest.get("format") != PACK_FORMAT:
        raise PackError(f"not a fluct pack (format={manifest.get('format')!r})")
    version = manifest.get("format_version")
    if version != PACK_FORMAT_VERSION:
        raise PackError(f"unsupported pack format_version {version!r} (this build reads {PACK_FORMAT_VERSION})")
    files = manifest.get("files")
    if not isinstance(files, list):
        raise PackError("manifest.files must be a list")
    seen: set[str] = set()
    total = 0
    for entry in files:
        if not isinstance(entry, dict):
            raise PackError("manifest file entry is not an object")
        path = safe_relpath(entry.get("path"))
        if path in seen:
            raise PackError(f"duplicate path in manifest: {path}")
        seen.add(path)
        size = entry.get("size")
        if not isinstance(size, int) or isinstance(size, bool) or size < 0:
            raise PackError(f"bad size for {path}: {size!r}")
        digest = entry.get("sha256")
        if not isinstance(digest, str) or len(digest) != 64 or any(c not in "0123456789abcdef" for c in digest):
            raise PackError(f"bad sha256 for {path}: {digest!r}")
        total += size
    # A path that is both a file and a directory prefix cannot be laid out on disk.
    for path in seen:
        parent = path
        while "/" in parent:
            parent = parent.rsplit("/", 1)[0]
            if parent in seen:
                raise PackError(f"manifest path {path} lies under file {parent}")
    if manifest.get("file_count") != len(files):
        raise PackError("manifest file_count does not match files")
    if manifest.get("total_size") != total:
        raise PackError("manifest total_size does not match files")
    return manifest


def _open_tar(pack_path: PathLike) -> tarfile.TarFile:
    path = Path(pack_path)
    if not path.is_file():
        raise PackError(f"pack not found: {path}")
    try:
        # Streaming mode: members are read strictly in order, no seeking back.
        return tarfile.open(str(path), mode="r|gz")
    except (tarfile.TarError, OSError) as exc:
        raise PackError(f"not a readable .fluct pack: {exc}") from exc


def _read_manifest_member(tar: tarfile.TarFile) -> dict[str, Any]:
    first = tar.next()
    if first is None or first.name != MANIFEST_NAME or not first.isreg():
        raise PackError("pack does not start with manifest.json")
    if first.size > MAX_MANIFEST_BYTES:
        raise PackError("manifest.json too large")
    fh = tar.extractfile(first)
    if fh is None:
        raise PackError("manifest.json unreadable")
    try:
        manifest = json.loads(fh.read().decode("utf-8"))
    except (UnicodeDecodeError, json.JSONDecodeError) as exc:
        raise PackError(f"manifest.json is not valid JSON: {exc}") from exc
    return _validate_manifest(manifest)


def read_manifest(pack_path: PathLike) -> dict[str, Any]:
    """Return the validated manifest without checking file contents."""
    tar = _open_tar(pack_path)
    try:
        return _read_manifest_member(tar)
    except (tarfile.TarError, OSError, EOFError) as exc:
        raise PackError(f"corrupt pack: {exc}") from exc
    finally:
        tar.close()


def _walk_members(pack_path: PathLike, sink: Optional[Path]) -> dict[str, Any]:
    """Verify every member; when ``sink`` is set, write files below it."""
    tar = _open_tar(pack_path)
    try:
        manifest = _read_manifest_member(tar)
        expected = {f["path"]: f for f in manifest["files"]}
        done: set[str] = set()
        while True:
            member = tar.next()
            if member is None:
                break
            name = member.name
            if not name.startswith(BRAIN_PREFIX):
                raise PackError(f"unexpected member in pack: {name!r}")
            rel = safe_relpath(name[len(BRAIN_PREFIX) :])
            if not member.isreg():
                raise PackError(f"non-regular member in pack (link/device/dir): {name!r}")
            entry = expected.get(rel)
            if entry is None:
                raise PackError(f"member not listed in manifest: {rel}")
            if rel in done:
                raise PackError(f"duplicate member in pack: {rel}")
            if member.size != entry["size"]:
                raise PackError(f"size mismatch for {rel}: manifest {entry['size']}, archive {member.size}")
            src = tar.extractfile(member)
            if src is None:
                raise PackError(f"unreadable member: {rel}")
            digest = hashlib.sha256()
            out_fh = None
            if sink is not None:
                target = sink.joinpath(*rel.split("/"))
                if os.path.commonpath([str(sink), str(target)]) != str(sink):
                    raise PackError(f"path escapes destination: {rel}")
                target.parent.mkdir(parents=True, exist_ok=True)
                out_fh = open(target, "xb")
            try:
                while True:
                    chunk = src.read(_CHUNK)
                    if not chunk:
                        break
                    digest.update(chunk)
                    if out_fh is not None:
                        out_fh.write(chunk)
            finally:
                if out_fh is not None:
                    out_fh.close()
            if digest.hexdigest() != entry["sha256"]:
                raise PackError(f"sha256 mismatch for {rel}: pack has been modified")
            done.add(rel)
        missing = sorted(set(expected) - done)
        if missing:
            raise PackError(f"pack is missing {len(missing)} file(s), e.g. {missing[0]}")
        return manifest
    except (tarfile.TarError, EOFError, zlib.error) as exc:
        raise PackError(f"corrupt pack: {exc}") from exc
    except OSError as exc:
        if isinstance(exc, (FileExistsError, PermissionError)):
            raise
        raise PackError(f"corrupt pack: {exc}") from exc
    finally:
        tar.close()


def verify_pack(pack_path: PathLike) -> dict[str, Any]:
    """Check every file's size and sha256 without extracting. Returns the manifest."""
    return _walk_members(pack_path, None)


def unpack_pack(pack_path: PathLike, dest_dir: PathLike) -> dict[str, Any]:
    """Verify and extract ``pack_path`` into ``dest_dir`` (must be absent or empty)."""
    dest = Path(dest_dir)
    if dest.exists():
        if not dest.is_dir() or any(dest.iterdir()):
            raise PackError(f"destination exists and is not empty: {dest}")
    dest.parent.mkdir(parents=True, exist_ok=True)
    staging = Path(tempfile.mkdtemp(prefix=".fluct-unpack-", dir=str(dest.parent))).resolve()
    try:
        os.chmod(staging, 0o700)
        manifest = _walk_members(pack_path, staging)
        if dest.exists():
            dest.rmdir()
        os.replace(staging, dest)
    except BaseException:
        shutil.rmtree(staging, ignore_errors=True)
        raise
    return manifest


__all__ = [
    "MANIFEST_NAME",
    "PACK_FORMAT",
    "PACK_FORMAT_VERSION",
    "PACK_SUFFIX",
    "PackError",
    "build_file_manifest",
    "iter_brain_files",
    "pack_brain",
    "read_manifest",
    "safe_relpath",
    "sha256_file",
    "unpack_pack",
    "verify_pack",
]
