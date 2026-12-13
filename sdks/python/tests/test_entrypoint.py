"""`fluctlightdb` console entry point and MCP Registry ownership marker."""

from __future__ import annotations

import io
import json
import re
import unittest
from contextlib import redirect_stderr, redirect_stdout
from pathlib import Path
from unittest import mock

from fluctlightdb.__main__ import main

_PKG = Path(__file__).resolve().parents[1]
_REPO = _PKG.parents[1]
SERVER_NAME = "io.github.voxmastery/fluctlightdb"


class TestEntryPoint(unittest.TestCase):
    def test_no_args_prints_usage(self) -> None:
        out = io.StringIO()
        with redirect_stdout(out):
            self.assertEqual(main([]), 0)
        self.assertIn("usage: fluctlightdb <command>", out.getvalue())
        self.assertIn("  mcp ", out.getvalue())

    def test_unknown_command_exits_2(self) -> None:
        err = io.StringIO()
        with redirect_stderr(err):
            self.assertEqual(main(["nope"]), 2)
        self.assertIn("unknown command", err.getvalue())

    def test_mcp_runs_stdio_server(self) -> None:
        with mock.patch("fluctlightdb.mcp_server.run") as run:
            self.assertEqual(main(["mcp"]), 0)
        run.assert_called_once_with()

    def test_mcp_rejects_extra_args(self) -> None:
        err = io.StringIO()
        with redirect_stderr(err), mock.patch("fluctlightdb.mcp_server.run") as run:
            self.assertEqual(main(["mcp", "--port", "1"]), 2)
        run.assert_not_called()

    def test_mcp_brain_flag_sets_brain_path(self) -> None:
        with mock.patch.dict("os.environ", {}, clear=False), mock.patch("fluctlightdb.mcp_server.run") as run:
            self.assertEqual(main(["mcp", "--brain", "/tmp/some-brain"]), 0)
            import os

            self.assertEqual(os.environ["FLUCTLIGHT_BRAIN_PATH"], os.path.abspath("/tmp/some-brain"))
        run.assert_called_once_with()

    def test_usage_lists_new_commands(self) -> None:
        out = io.StringIO()
        with redirect_stdout(out):
            main(["--help"])
        for cmd in ("  studio ", "  pack ", "  unpack "):
            self.assertIn(cmd, out.getvalue())

    def test_console_script_declared(self) -> None:
        text = (_PKG / "pyproject.toml").read_text(encoding="utf-8")
        self.assertIn('fluctlightdb = "fluctlightdb.__main__:main"', text)
        self.assertIn('fluctlight-git = "fluctlightdb.fluct_git:main"', text)


class TestMcpRegistryOwnership(unittest.TestCase):
    """The registry looks for `mcp-name: <name>` followed by a boundary in the PyPI description."""

    def test_readme_carries_mcp_name(self) -> None:
        readme = (_PKG / "README.md").read_text(encoding="utf-8")
        self.assertRegex(readme, re.escape(f"mcp-name: {SERVER_NAME}") + r"(\s|-->|<)")

    def test_server_json_matches_package(self) -> None:
        server = json.loads((_REPO / "server.json").read_text(encoding="utf-8"))
        self.assertEqual(server["name"], SERVER_NAME)
        version = re.search(
            r'^version = "([^"]+)"', (_PKG / "pyproject.toml").read_text(encoding="utf-8"), re.M
        ).group(1)
        self.assertEqual(server["version"], version)
        pypi = [p for p in server["packages"] if p["registryType"] == "pypi"]
        self.assertEqual(len(pypi), 1)
        self.assertEqual(pypi[0]["identifier"], "fluctlightdb")
        self.assertEqual(pypi[0]["version"], version)
        self.assertEqual(pypi[0]["transport"], {"type": "stdio"})
        self.assertEqual([a.get("value") for a in pypi[0]["packageArguments"]], ["mcp"])


if __name__ == "__main__":
    unittest.main()
