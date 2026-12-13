"""fluctlight-git: content-addressed snapshots, log, diff, restore."""

from __future__ import annotations

import importlib.util
import io
import json
import os
import subprocess
import sys
import tempfile
import unittest
from contextlib import redirect_stderr, redirect_stdout
from pathlib import Path

from fluctlightdb.fluct_git import GitError, Store, diff_states, load_state, main
from fluctlightdb.packs import pack_brain

_HAS_NATIVE = importlib.util.find_spec("fluctlightdb_native") is not None
_SDK_ROOT = Path(__file__).resolve().parents[1]


def _cli(*argv: str) -> tuple[int, str, str]:
    out, err = io.StringIO(), io.StringIO()
    with redirect_stdout(out), redirect_stderr(err):
        try:
            code = main(list(argv))
        except SystemExit as exc:
            code = int(exc.code or 0)
    return code, out.getvalue(), err.getvalue()


class TestFluctGitFiles(unittest.TestCase):
    """File-level behaviour on plain directories (no engine needed)."""

    def setUp(self) -> None:
        self._tmp = tempfile.TemporaryDirectory()
        self.root = Path(self._tmp.name)
        self.brain = self.root / "brain"
        (self.brain / "gen").mkdir(parents=True)
        (self.brain / "a.seg").write_bytes(b"alpha")
        (self.brain / "gen" / "b.seg").write_bytes(b"beta")
        (self.brain / ".brain.lock").write_text("")
        self.store = Store(self.root / "store")

    def tearDown(self) -> None:
        self._tmp.cleanup()

    def test_snapshot_is_content_addressed_and_deduplicated(self) -> None:
        sid, record, created = self.store.snapshot(self.brain, "one")
        self.assertTrue(created)
        self.assertEqual(len(sid), 64)
        self.assertEqual(record["parent"], None)
        self.assertEqual([f["path"] for f in record["files"]], ["a.seg", "gen/b.seg"])
        self.assertIsNone(record["memories"], "plain dirs have no engine memories")
        objects = sorted(p for p in (self.root / "store" / "objects").rglob("*") if p.is_file())
        self.assertEqual(len(objects), 2)

        again, _, created = self.store.snapshot(self.brain, "same")
        self.assertFalse(created)
        self.assertEqual(again, sid)

        (self.brain / "c.seg").write_bytes(b"alpha")  # same bytes as a.seg -> no new object
        sid2, rec2, created = self.store.snapshot(self.brain, "two")
        self.assertTrue(created)
        self.assertEqual(rec2["parent"], sid)
        objects = sorted(p for p in (self.root / "store" / "objects").rglob("*") if p.is_file())
        self.assertEqual(len(objects), 2)
        self.assertEqual(self.store.head(), sid2)

    def test_store_inside_brain_is_not_snapshotted(self) -> None:
        inner = Store(self.brain / ".fluct-git")
        first, record, _ = inner.snapshot(self.brain, "one")
        self.assertEqual([f["path"] for f in record["files"]], ["a.seg", "gen/b.seg"])
        again, _, created = inner.snapshot(self.brain, "two")
        self.assertFalse(created, "the store's own files must not change the brain")
        self.assertEqual(again, first)

    def test_concurrent_snapshots_keep_a_linear_history(self) -> None:
        import threading

        brains = []
        for i in range(6):
            b = self.root / f"brain{i}"
            b.mkdir()
            (b / "x.seg").write_bytes(f"v{i}".encode())
            brains.append(b)
        errors: list[BaseException] = []

        def run(b: Path) -> None:
            try:
                Store(self.root / "shared").snapshot(b, b.name)
            except BaseException as exc:  # pragma: no cover - surfaced below
                errors.append(exc)

        threads = [threading.Thread(target=run, args=(b,)) for b in brains]
        for t in threads:
            t.start()
        for t in threads:
            t.join()
        self.assertEqual(errors, [])
        shared = Store(self.root / "shared")
        self.assertEqual(len(shared.log()), len(brains))
        self.assertEqual(len(shared.all_ids()), len(brains))

    def test_log_refs_and_diff(self) -> None:
        s1, _, _ = self.store.snapshot(self.brain, "one")
        (self.brain / "a.seg").write_bytes(b"alpha-2")
        (self.brain / "gen" / "b.seg").unlink()
        (self.brain / "new.seg").write_bytes(b"new")
        s2, _, _ = self.store.snapshot(self.brain, "two")

        self.assertEqual([i for i, _ in self.store.log()], [s2, s1])
        self.assertEqual(self.store.resolve("HEAD"), s2)
        self.assertEqual(self.store.resolve("HEAD~1"), s1)
        self.assertEqual(self.store.resolve(s1[:8]), s1)
        with self.assertRaises(GitError):
            self.store.resolve("HEAD~2")
        with self.assertRaises(GitError):
            self.store.resolve("ffff0000")
        with self.assertRaises(GitError):
            self.store.resolve("../x")

        d = diff_states(self.store.state(s1), self.store.state(s2))
        self.assertEqual([x["path"] for x in d["files"]["added"]], ["new.seg"])
        self.assertEqual([x["path"] for x in d["files"]["removed"]], ["gen/b.seg"])
        self.assertEqual(d["files"]["changed"], [{"path": "a.seg", "size_before": 5, "size_after": 7}])
        self.assertIsNone(d["memories"])

    def test_diff_against_pack_and_live_dir(self) -> None:
        sid, _, _ = self.store.snapshot(self.brain)
        pack = self.root / "b.fluct"
        pack_brain(self.brain, pack)
        same = diff_states(load_state(self.store, str(pack)), load_state(self.store, sid[:10]))
        self.assertEqual(same["files"], {"added": [], "removed": [], "changed": []})
        (self.brain / "a.seg").write_bytes(b"changed")
        live = diff_states(load_state(self.store, str(pack)), load_state(self.store, str(self.brain)))
        self.assertEqual([x["path"] for x in live["files"]["changed"]], ["a.seg"])

    def test_restore_round_trip_and_refuses_non_empty(self) -> None:
        sid, _, _ = self.store.snapshot(self.brain)
        dest = self.root / "restored"
        self.store.restore(sid, dest)
        self.assertEqual((dest / "a.seg").read_bytes(), b"alpha")
        self.assertEqual((dest / "gen" / "b.seg").read_bytes(), b"beta")
        self.assertFalse((dest / ".brain.lock").exists())
        with self.assertRaises(GitError):
            self.store.restore(sid, dest)

    def test_corrupted_object_and_record_are_detected(self) -> None:
        sid, record, _ = self.store.snapshot(self.brain)
        digest = record["files"][0]["sha256"]
        obj = self.root / "store" / "objects" / digest[:2] / digest[2:]
        obj.write_bytes(b"tampered")
        with self.assertRaisesRegex(GitError, "corrupted"):
            self.store.restore(sid, self.root / "r")
        self.assertFalse((self.root / "r").exists())

        snap = self.root / "store" / "snapshots" / f"{sid}.json"
        data = json.loads(snap.read_text())
        data["message"] = "rewritten history"
        snap.write_text(json.dumps(data))
        with self.assertRaisesRegex(GitError, "record corrupted"):
            self.store.load(sid)

    def test_cli_snapshot_log_diff_restore(self) -> None:
        store = str(self.root / "cli-store")
        code, out, _ = _cli("--store", store, "snapshot", "--brain", str(self.brain), "-m", "first")
        self.assertEqual(code, 0)
        self.assertIn("snapshot ", out)
        code, out, _ = _cli("--store", store, "snapshot", "--brain", str(self.brain))
        self.assertIn("unchanged", out)
        (self.brain / "z.seg").write_bytes(b"z")
        _cli("--store", store, "snapshot", "--brain", str(self.brain), "-m", "second")
        code, out, _ = _cli("--store", store, "log")
        lines = out.strip().splitlines()
        self.assertEqual(len(lines), 2)
        self.assertTrue(lines[0].endswith("second"))
        code, out, _ = _cli("--store", store, "log", "--json")
        self.assertEqual([e["message"] for e in json.loads(out)], ["second", "first"])
        code, out, _ = _cli("--store", store, "diff", "HEAD~1", "HEAD")
        self.assertEqual(code, 0)
        self.assertIn("+ z.seg (1 B)", out)
        code, out, _ = _cli("--store", store, "diff", "HEAD~1", "--json")
        self.assertEqual([x["path"] for x in json.loads(out)["files"]["added"]], ["z.seg"])
        code, _, err = _cli("--store", store, "diff", "deadbeef")
        self.assertEqual(code, 1)
        self.assertIn("unknown snapshot", err)
        code, out, _ = _cli("--store", store, "restore", "HEAD~1", "--dest", str(self.root / "old"))
        self.assertEqual(code, 0)
        self.assertFalse((self.root / "old" / "z.seg").exists())
        code, _, err = _cli("--store", str(self.root / "empty"), "log")
        self.assertEqual(code, 1)
        code, _, _ = _cli("--store", store, "snapshot")
        self.assertEqual(code, 2)

    def test_console_entry_point(self) -> None:
        env = dict(os.environ, PYTHONPATH=str(_SDK_ROOT))
        r = subprocess.run(
            [sys.executable, "-m", "fluctlightdb.fluct_git", "--store", str(self.root / "s"), "snapshot", "--brain", str(self.brain)],
            env=env,
            capture_output=True,
            text=True,
        )
        self.assertEqual(r.returncode, 0, r.stderr)
        self.assertIn("2 files", r.stdout)


@unittest.skipUnless(_HAS_NATIVE, "fluctlightdb-native not installed")
class TestFluctGitMemories(unittest.TestCase):
    def _remember(self, path: Path, text: str) -> None:
        from fluctlightdb.brain import FluctlightBrain

        brain = FluctlightBrain.connect_agent(str(path), retain_days=None)
        brain.turn_begin()
        brain.wm_push(text, context="test", salience=0.6)
        brain.turn_end(flush=True)
        brain.checkpoint()
        del brain

    def test_memory_diff_between_snapshots_and_pack(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            brain = root / "brain"
            store = Store(root / "store")
            self._remember(brain, "Payments run on the blue cluster")
            s1, rec1, _ = store.snapshot(brain, "one")
            self.assertEqual(rec1["memory_count"], 1)
            pack_brain(brain, root / "one.fluct")

            self._remember(brain, "Search runs on the green cluster")
            s2, rec2, _ = store.snapshot(brain, "two")
            self.assertEqual(rec2["memory_count"], 2)

            d = diff_states(store.state(s1), store.state(s2))
            self.assertEqual([m["content"] for m in d["memories"]["added"]], ["Search runs on the green cluster"])
            self.assertEqual(d["memories"]["removed"], [])
            self.assertEqual(d["memories"]["changed"], [])
            self.assertTrue(d["files"]["added"] or d["files"]["changed"])

            # Same result when the old side is a .fluct pack and the new side is the live brain.
            d2 = diff_states(load_state(store, str(root / "one.fluct")), load_state(store, str(brain)))
            self.assertEqual([m["content"] for m in d2["memories"]["added"]], ["Search runs on the green cluster"])

            # Reading memories (snapshot, live diff) must not write into the brain itself.
            def tree() -> dict:
                return {p.relative_to(brain).as_posix(): p.read_bytes() for p in brain.rglob("*") if p.is_file()}

            before = tree()
            store.snapshot(brain, "three")
            load_state(store, str(brain))
            self.assertEqual(tree(), before)


if __name__ == "__main__":
    unittest.main()
