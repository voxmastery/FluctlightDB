""".fluct Brain Packs: round trip, manifest, tamper and path-traversal refusal."""

from __future__ import annotations

import hashlib
import importlib.util
import io
import json
import os
import subprocess
import sys
import tarfile
import tempfile
import unittest
from unittest import mock
from pathlib import Path

from fluctlightdb.packs import (
    PACK_FORMAT,
    PACK_FORMAT_VERSION,
    PackError,
    pack_brain,
    read_manifest,
    safe_relpath,
    unpack_pack,
    verify_pack,
)

_HAS_NATIVE = importlib.util.find_spec("fluctlightdb_native") is not None
_SDK_ROOT = Path(__file__).resolve().parents[1]


def _make_brain(root: Path) -> Path:
    brain = root / "brain"
    (brain / "generations" / "gen-1").mkdir(parents=True)
    (brain / "CURRENT").write_text("gen-1\n")
    (brain / "generations" / "gen-1" / "hippocampus.seg").write_bytes(os.urandom(70_000))
    (brain / "generations" / "gen-1" / "manifest.json").write_text('{"ok": true}')
    (brain / ".brain.lock").write_text("")
    return brain


def _sha(data: bytes) -> str:
    return hashlib.sha256(data).hexdigest()


def _write_pack(path: Path, manifest: dict, members: list[tuple[str, bytes]], *, kinds: dict | None = None) -> None:
    """Hand-build a pack so tests can forge hostile archives."""
    kinds = kinds or {}
    with tarfile.open(path, "w:gz", format=tarfile.PAX_FORMAT) as tar:
        data = json.dumps(manifest).encode()
        info = tarfile.TarInfo("manifest.json")
        info.size = len(data)
        tar.addfile(info, io.BytesIO(data))
        for name, body in members:
            info = tarfile.TarInfo(name)
            kind = kinds.get(name)
            if kind == "symlink":
                info.type = tarfile.SYMTYPE
                info.linkname = "/etc/passwd"
                tar.addfile(info)
                continue
            info.size = len(body)
            tar.addfile(info, io.BytesIO(body))


def _manifest_for(files: list[tuple[str, bytes]]) -> dict:
    entries = [{"path": p, "size": len(b), "sha256": _sha(b)} for p, b in files]
    return {
        "format": PACK_FORMAT,
        "format_version": PACK_FORMAT_VERSION,
        "created_at": "2026-01-01T00:00:00Z",
        "engine": {"name": "fluctlightdb", "version": "test", "native_version": None},
        "brain_name": "forged",
        "file_count": len(entries),
        "total_size": sum(e["size"] for e in entries),
        "files": entries,
    }


class TestPackRoundTrip(unittest.TestCase):
    def setUp(self) -> None:
        self._tmp = tempfile.TemporaryDirectory()
        self.root = Path(self._tmp.name)
        self.brain = _make_brain(self.root)

    def tearDown(self) -> None:
        self._tmp.cleanup()

    def test_pack_manifest_and_round_trip(self) -> None:
        out = self.root / "b.fluct"
        manifest = pack_brain(self.brain, out)
        self.assertEqual(manifest["format"], "fluct-pack")
        self.assertEqual(manifest["format_version"], 1)
        self.assertRegex(manifest["created_at"], r"^\d{4}-\d\d-\d\dT\d\d:\d\d:\d\dZ$")
        self.assertEqual(manifest["engine"]["name"], "fluctlightdb")
        self.assertIn("version", manifest["engine"])
        paths = [f["path"] for f in manifest["files"]]
        self.assertEqual(paths, sorted(paths))
        self.assertEqual(
            paths, ["CURRENT", "generations/gen-1/hippocampus.seg", "generations/gen-1/manifest.json"]
        )
        self.assertNotIn(".brain.lock", paths)
        for entry in manifest["files"]:
            data = (self.brain / entry["path"]).read_bytes()
            self.assertEqual(entry["size"], len(data))
            self.assertEqual(entry["sha256"], _sha(data))
        self.assertEqual(manifest["total_size"], sum(f["size"] for f in manifest["files"]))
        self.assertEqual(read_manifest(out), manifest)
        self.assertEqual(verify_pack(out), manifest)

        dest = self.root / "restored"
        unpack_pack(out, dest)
        for entry in manifest["files"]:
            self.assertEqual((dest / entry["path"]).read_bytes(), (self.brain / entry["path"]).read_bytes())
        self.assertFalse((dest / ".brain.lock").exists())
        leftovers = [p.name for p in self.root.iterdir() if p.name.startswith(".fluct-")]
        self.assertEqual(leftovers, [])

    def test_pack_fails_when_files_appear_mid_pack(self) -> None:
        from fluctlightdb import packs

        real = packs.iter_brain_files
        calls = {"n": 0}

        def walk(root):
            calls["n"] += 1
            if calls["n"] == 2:
                (Path(root) / "gen-new.seg").write_bytes(b"new generation")
            return real(root)

        out = self.root / "race.fluct"
        with mock.patch.object(packs, "iter_brain_files", walk):
            with self.assertRaises(packs.PackError):
                packs.pack_brain(self.brain, out)
        self.assertFalse(out.exists())

    def test_pack_refuses_existing_output_unless_overwrite(self) -> None:
        out = self.root / "b.fluct"
        pack_brain(self.brain, out)
        with self.assertRaises(PackError):
            pack_brain(self.brain, out)
        pack_brain(self.brain, out, overwrite=True)

    def test_pack_refuses_missing_brain_and_output_inside_brain(self) -> None:
        with self.assertRaisesRegex(PackError, "does not exist"):
            pack_brain(self.root / "nope", self.root / "x.fluct")
        with self.assertRaisesRegex(PackError, "inside the brain"):
            pack_brain(self.brain, self.brain / "self.fluct")

    def test_pack_refuses_symlink_in_brain(self) -> None:
        os.symlink("/etc/hostname", self.brain / "link")
        with self.assertRaisesRegex(PackError, "non-regular"):
            pack_brain(self.brain, self.root / "b.fluct")

    def test_unpack_refuses_non_empty_destination(self) -> None:
        out = self.root / "b.fluct"
        pack_brain(self.brain, out)
        dest = self.root / "dest"
        dest.mkdir()
        (dest / "keep.txt").write_text("mine")
        with self.assertRaisesRegex(PackError, "not empty"):
            unpack_pack(out, dest)
        self.assertEqual((dest / "keep.txt").read_text(), "mine")
        empty = self.root / "empty"
        empty.mkdir()
        unpack_pack(out, empty)
        self.assertTrue((empty / "CURRENT").is_file())


class TestPackTamper(unittest.TestCase):
    def setUp(self) -> None:
        self._tmp = tempfile.TemporaryDirectory()
        self.root = Path(self._tmp.name)
        self.files = [("CURRENT", b"gen-1\n"), ("generations/gen-1/a.seg", b"A" * 4096)]

    def tearDown(self) -> None:
        self._tmp.cleanup()

    def _assert_refused(self, pack: Path, pattern: str) -> None:
        dest = self.root / "dest"
        with self.assertRaisesRegex(PackError, pattern):
            unpack_pack(pack, dest)
        self.assertFalse(dest.exists(), "nothing may be left at the destination")
        self.assertEqual([p.name for p in self.root.iterdir() if p.name.startswith(".fluct-")], [])
        with self.assertRaises(PackError):
            verify_pack(pack)

    def test_forged_valid_pack_unpacks(self) -> None:
        pack = self.root / "ok.fluct"
        _write_pack(pack, _manifest_for(self.files), [("brain/" + p, b) for p, b in self.files])
        unpack_pack(pack, self.root / "dest")
        self.assertEqual((self.root / "dest" / "generations/gen-1/a.seg").read_bytes(), b"A" * 4096)

    def test_content_tamper_same_size_is_refused(self) -> None:
        pack = self.root / "t.fluct"
        members = [("brain/CURRENT", b"gen-1\n"), ("brain/generations/gen-1/a.seg", b"B" + b"A" * 4095)]
        _write_pack(pack, _manifest_for(self.files), members)
        self._assert_refused(pack, "sha256 mismatch")

    def test_byte_flip_in_real_pack_is_refused(self) -> None:
        brain = _make_brain(self.root / "src")
        good = self.root / "good.fluct"
        pack_brain(brain, good)
        # Rebuild the archive with one flipped byte in the segment but the original manifest.
        with tarfile.open(good, "r:gz") as tar:
            manifest = json.loads(tar.extractfile("manifest.json").read())
            members = []
            for m in tar.getmembers()[1:]:
                body = bytearray(tar.extractfile(m).read())
                if m.name.endswith("hippocampus.seg"):
                    body[1234] ^= 0xFF
                members.append((m.name, bytes(body)))
        bad = self.root / "bad.fluct"
        _write_pack(bad, manifest, members)
        self._assert_refused(bad, "sha256 mismatch for generations/gen-1/hippocampus.seg")

    def test_manifest_sha_edit_is_refused(self) -> None:
        manifest = _manifest_for(self.files)
        manifest["files"][0]["sha256"] = "0" * 64
        pack = self.root / "m.fluct"
        _write_pack(pack, manifest, [("brain/" + p, b) for p, b in self.files])
        self._assert_refused(pack, "sha256 mismatch for CURRENT")

    def test_size_mismatch_is_refused(self) -> None:
        manifest = _manifest_for(self.files)
        pack = self.root / "s.fluct"
        _write_pack(pack, manifest, [("brain/CURRENT", b"gen-1\n"), ("brain/generations/gen-1/a.seg", b"A" * 10)])
        self._assert_refused(pack, "size mismatch")

    def test_missing_member_is_refused(self) -> None:
        pack = self.root / "missing.fluct"
        _write_pack(pack, _manifest_for(self.files), [("brain/CURRENT", b"gen-1\n")])
        self._assert_refused(pack, "missing 1 file")

    def test_extra_member_is_refused(self) -> None:
        pack = self.root / "extra.fluct"
        members = [("brain/" + p, b) for p, b in self.files] + [("brain/evil.sh", b"#!/bin/sh\n")]
        _write_pack(pack, _manifest_for(self.files), members)
        self._assert_refused(pack, "not listed in manifest")

    def test_member_outside_brain_prefix_is_refused(self) -> None:
        pack = self.root / "outside.fluct"
        members = [("brain/" + p, b) for p, b in self.files] + [("evil.txt", b"x")]
        _write_pack(pack, _manifest_for(self.files), members)
        self._assert_refused(pack, "unexpected member")

    def test_dotdot_member_is_refused(self) -> None:
        files = [("../escape.txt", b"pwned")]
        manifest = _manifest_for(self.files)
        pack = self.root / "dotdot.fluct"
        _write_pack(pack, manifest, [("brain/" + files[0][0], files[0][1])])
        self._assert_refused(pack, "path traversal")
        self.assertFalse((self.root / "escape.txt").exists())

    def test_dotdot_in_manifest_is_refused(self) -> None:
        files = [("a/../../escape.txt", b"pwned")]
        pack = self.root / "dotdot2.fluct"
        _write_pack(pack, _manifest_for(files), [("brain/a/../../escape.txt", b"pwned")])
        self._assert_refused(pack, "path traversal")
        self.assertFalse((self.root / "escape.txt").exists())

    def test_absolute_path_is_refused(self) -> None:
        files = [("/tmp/abs.txt", b"x")]
        pack = self.root / "abs.fluct"
        _write_pack(pack, _manifest_for(files), [("brain//tmp/abs.txt", b"x")])
        self._assert_refused(pack, "absolute path")

    def test_symlink_member_is_refused(self) -> None:
        files = [("link", b"")]
        pack = self.root / "sym.fluct"
        _write_pack(pack, _manifest_for(files), [("brain/link", b"")], kinds={"brain/link": "symlink"})
        self._assert_refused(pack, "non-regular")

    def test_wrong_format_and_version_are_refused(self) -> None:
        manifest = _manifest_for(self.files)
        manifest["format_version"] = 99
        pack = self.root / "v.fluct"
        _write_pack(pack, manifest, [("brain/" + p, b) for p, b in self.files])
        self._assert_refused(pack, "unsupported pack format_version")
        manifest["format_version"] = 1
        manifest["format"] = "zip"
        _write_pack(pack, manifest, [("brain/" + p, b) for p, b in self.files])
        self._assert_refused(pack, "not a fluct pack")

    def test_not_a_tarball_is_refused(self) -> None:
        pack = self.root / "junk.fluct"
        pack.write_bytes(b"definitely not gzip")
        self._assert_refused(pack, "pack")

    def test_truncated_pack_is_refused(self) -> None:
        brain = _make_brain(self.root / "src")
        good = self.root / "good.fluct"
        pack_brain(brain, good)
        data = good.read_bytes()
        cut = self.root / "cut.fluct"
        cut.write_bytes(data[: len(data) // 2])
        self._assert_refused(cut, "corrupt pack|missing|mismatch")

    def test_safe_relpath(self) -> None:
        self.assertEqual(safe_relpath("a/b.seg"), "a/b.seg")
        for bad in ["", "/etc/passwd", "a/../b", "..", "./a", "a//b", "a\\b", "C:/x", "a\x00b", None, 3]:
            with self.assertRaises(PackError, msg=repr(bad)):
                safe_relpath(bad)


class TestPackCli(unittest.TestCase):
    def _run(self, *args: str, cwd: Path) -> subprocess.CompletedProcess:
        env = dict(os.environ, PYTHONPATH=str(_SDK_ROOT))
        env.pop("FLUCTLIGHT_BRAIN_PATH", None)
        return subprocess.run(
            [sys.executable, "-m", "fluctlightdb", *args], cwd=cwd, env=env, capture_output=True, text=True
        )

    def test_cli_pack_unpack_and_exit_codes(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            brain = _make_brain(root)
            r = self._run("pack", "--brain", str(brain), "-o", "b.fluct", "--json", cwd=root)
            self.assertEqual(r.returncode, 0, r.stderr)
            self.assertEqual(json.loads(r.stdout)["file_count"], 3)
            r = self._run("unpack", "b.fluct", "--verify-only", cwd=root)
            self.assertEqual(r.returncode, 0, r.stderr)
            self.assertIn("verified", r.stdout)
            r = self._run("unpack", "b.fluct", "--dest", "out", cwd=root)
            self.assertEqual(r.returncode, 0, r.stderr)
            self.assertTrue((root / "out" / "CURRENT").is_file())
            r = self._run("unpack", "b.fluct", "--dest", "out", cwd=root)
            self.assertEqual(r.returncode, 1)
            self.assertIn("not empty", r.stderr)
            r = self._run("unpack", "b.fluct", cwd=root)
            self.assertEqual(r.returncode, 2)
            r = self._run("pack", cwd=root)
            self.assertEqual(r.returncode, 2)
            r = self._run("pack", "--brain", "missing", cwd=root)
            self.assertEqual(r.returncode, 1)
            self.assertIn("does not exist", r.stderr)
            r = self._run("unpack", "b.fluct", "--manifest", cwd=root)
            self.assertEqual(json.loads(r.stdout)["format"], "fluct-pack")


@unittest.skipUnless(_HAS_NATIVE, "fluctlightdb-native not installed")
class TestPackNativeBrain(unittest.TestCase):
    def test_unpacked_brain_recalls_memory(self) -> None:
        from fluctlightdb.brain import FluctlightBrain

        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            src = root / "src"
            brain = FluctlightBrain.connect_agent(str(src), retain_days=None)
            brain.turn_begin()
            brain.wm_push("The staging database password rotates every Tuesday", context="ops", salience=0.7)
            brain.turn_end(flush=True)
            brain.checkpoint()
            del brain
            pack_brain(src, root / "b.fluct")
            unpack_pack(root / "b.fluct", root / "copy")
            copy = FluctlightBrain.connect_agent(str(root / "copy"), readonly=True, retain_days=None)
            hits = copy.recall("staging database password", limit=4)["hits"]
            self.assertTrue(any("rotates every Tuesday" in h["content"] for h in hits), hits)


if __name__ == "__main__":
    unittest.main()
