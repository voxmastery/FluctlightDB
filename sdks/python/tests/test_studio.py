"""``fluctlightdb studio`` argument handling and launch."""

from __future__ import annotations

import io
import os
import shlex
import socket
import stat
import subprocess
import sys
import tempfile
import time
import unittest
import urllib.request
from contextlib import redirect_stderr, redirect_stdout
from pathlib import Path
from unittest import mock

from fluctlightdb import studio

_SDK_ROOT = Path(__file__).resolve().parents[1]


def _run(argv: list[str]) -> tuple[int, str, str]:
    out, err = io.StringIO(), io.StringIO()
    with redirect_stdout(out), redirect_stderr(err):
        try:
            code = studio.main(argv)
        except SystemExit as exc:  # argparse errors
            code = int(exc.code or 0)
    return code, out.getvalue(), err.getvalue()


class TestStudioArgs(unittest.TestCase):
    def setUp(self) -> None:
        self._tmp = tempfile.TemporaryDirectory()
        self.root = Path(self._tmp.name)
        self.brain = self.root / "brain"
        self.brain.mkdir()
        self.fake_bin = self.root / "fluctlight"
        log = self.root / "argv.txt"
        self.fake_bin.write_text(
            f'#!/bin/sh\nprintf "%s\\n" "$FLUCTLIGHT_SERVER_MODE" "$@" > {shlex.quote(str(log))}\nexit 7\n'
        )
        self.fake_bin.chmod(self.fake_bin.stat().st_mode | stat.S_IXUSR)
        self.argv_log = log
        patcher = mock.patch.dict(os.environ, {}, clear=False)
        patcher.start()
        self.addCleanup(patcher.stop)
        os.environ.pop("FLUCTLIGHT_BRAIN_PATH", None)
        os.environ.pop("FLUCTLIGHT_BIN", None)
        os.environ.pop("FLUCTLIGHT_SERVER_MODE", None)

    def tearDown(self) -> None:
        self._tmp.cleanup()

    def test_missing_brain_path_is_a_clear_error(self) -> None:
        code, out, err = _run(["--brain", str(self.root / "nope"), "--bin", str(self.fake_bin)])
        self.assertEqual(code, 2)
        self.assertIn("brain path does not exist", err)
        self.assertEqual(out, "")

    def test_no_brain_given(self) -> None:
        code, _, err = _run(["--bin", str(self.fake_bin)])
        self.assertEqual(code, 2)
        self.assertIn("--brain", err)

    def test_brain_is_a_file(self) -> None:
        f = self.root / "file"
        f.write_text("x")
        code, _, err = _run(["--brain", str(f), "--bin", str(self.fake_bin)])
        self.assertEqual(code, 2)
        self.assertIn("not a directory", err)

    def test_bad_ports_rejected(self) -> None:
        for bad in ("0", "65536", "http"):
            code, _, err = _run(["--brain", str(self.brain), "--port", bad, "--bin", str(self.fake_bin)])
            self.assertEqual(code, 2, bad)
            self.assertIn("port", err)

    def test_missing_binary(self) -> None:
        code, _, err = _run(["--brain", str(self.brain), "--bin", str(self.root / "no-bin")])
        self.assertEqual(code, 2)
        self.assertIn("not an executable", err)

    def test_dry_run_defaults(self) -> None:
        code, out, _ = _run(["--brain", str(self.brain), "--bin", str(self.fake_bin), "--dry-run"])
        self.assertEqual(code, 0)
        self.assertEqual(
            shlex.split(out),
            ["FLUCTLIGHT_SERVER_MODE=development", str(self.fake_bin), "serve", "--path", str(self.brain.resolve()), "--addr", "127.0.0.1:8792"],
        )

    def test_dry_run_host_port_read_only_and_env(self) -> None:
        os.environ["FLUCTLIGHT_BIN"] = str(self.fake_bin)
        os.environ["FLUCTLIGHT_BRAIN_PATH"] = str(self.brain)
        code, out, _ = _run(["--host", "::1", "--port", "9001", "--read-only", "--dry-run"])
        self.assertEqual(code, 0)
        self.assertEqual(shlex.split(out)[-3:], ["--addr", "[::1]:9001", "--read-only"])
        self.assertEqual(shlex.split(out)[1], str(self.fake_bin))

    def test_server_mode_env(self) -> None:
        self.assertEqual(studio.build_env_overrides("127.0.0.1", {}), {"FLUCTLIGHT_SERVER_MODE": "development"})
        self.assertEqual(studio.build_env_overrides("::1", {}), {"FLUCTLIGHT_SERVER_MODE": "development"})
        # Explicit choice wins; public binds keep serve's production auth checks.
        self.assertEqual(studio.build_env_overrides("127.0.0.1", {"FLUCTLIGHT_SERVER_MODE": "production"}), {})
        self.assertEqual(studio.build_env_overrides("0.0.0.0", {}), {})

    @unittest.skipIf(os.name == "nt", "the fake binary is a POSIX shell script")
    def test_launch_passes_args_and_exit_code(self) -> None:
        code, _, err = _run(["--brain", str(self.brain), "--bin", str(self.fake_bin), "--port", "8800"])
        self.assertEqual(code, 7)
        self.assertIn("http://127.0.0.1:8800/", err)
        self.assertEqual(
            self.argv_log.read_text().split(),
            ["development", "serve", "--path", str(self.brain.resolve()), "--addr", "127.0.0.1:8800"],
        )

    def test_relative_binary_is_made_absolute(self) -> None:
        cwd = os.getcwd()
        os.chdir(self.root)
        try:
            resolved = studio.resolve_binary(os.path.join(".", "fluctlight"))
        finally:
            os.chdir(cwd)
        self.assertTrue(os.path.isabs(resolved))
        self.assertTrue(os.path.samefile(resolved, self.fake_bin))

    def test_studio_url(self) -> None:
        self.assertEqual(studio.studio_url("0.0.0.0", 1), "http://127.0.0.1:1/")
        self.assertEqual(studio.studio_url("::1", 2), "http://[::1]:2/")

    def test_cli_dispatch(self) -> None:
        env = dict(os.environ, PYTHONPATH=str(_SDK_ROOT))
        r = subprocess.run(
            [sys.executable, "-m", "fluctlightdb", "studio", "--brain", str(self.root / "missing")],
            env=env,
            capture_output=True,
            text=True,
        )
        self.assertEqual(r.returncode, 2)
        self.assertIn("brain path does not exist", r.stderr)


def _free_port() -> int:
    with socket.socket() as s:
        s.bind(("127.0.0.1", 0))
        return s.getsockname()[1]


@unittest.skipUnless(os.environ.get("FLUCTLIGHT_BIN"), "set FLUCTLIGHT_BIN to a built fluctlight binary")
class TestStudioRealServe(unittest.TestCase):
    def test_serves_viewer_for_brain(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            brain = Path(tmp) / "brain"
            brain.mkdir()
            port = _free_port()
            env = dict(os.environ, PYTHONPATH=str(_SDK_ROOT))
            proc = subprocess.Popen(
                [sys.executable, "-m", "fluctlightdb", "studio", "--brain", str(brain), "--port", str(port)],
                env=env,
                stdout=subprocess.DEVNULL,
                stderr=subprocess.PIPE,
            )
            try:
                body = ""
                deadline = time.time() + 60
                while time.time() < deadline:
                    try:
                        with urllib.request.urlopen(f"http://127.0.0.1:{port}/", timeout=2) as resp:
                            body = resp.read().decode("utf-8", "replace")
                        break
                    except OSError:
                        if proc.poll() is not None:
                            self.fail(f"studio exited early: {proc.stderr.read().decode()}")
                        time.sleep(0.5)
                self.assertIn("Living Brain", body)
            finally:
                proc.terminate()
                proc.wait(timeout=30)
                proc.stderr.close()


if __name__ == "__main__":
    unittest.main()
