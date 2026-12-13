"""Drive ``fluctlightdb mcp --brain DIR`` over stdio with raw JSON-RPC 2.0 frames."""

from __future__ import annotations

import importlib.util
import json
import os
import subprocess
import sys
import tempfile
import threading
import unittest
from pathlib import Path
from typing import Any, Optional

_HAS_MCP = importlib.util.find_spec("mcp") is not None
_HAS_NATIVE = importlib.util.find_spec("fluctlightdb_native") is not None
_SDK_ROOT = Path(__file__).resolve().parents[1]
_TIMEOUT_S = 60


class StdioClient:
    """Minimal MCP client: newline-delimited JSON-RPC on the child's stdin/stdout."""

    def __init__(self, brain: Path, cwd: Path) -> None:
        env = dict(os.environ, PYTHONPATH=str(_SDK_ROOT))
        env.pop("FLUCTLIGHT_BRAIN_PATH", None)
        self.proc = subprocess.Popen(
            [sys.executable, "-m", "fluctlightdb", "mcp", "--brain", str(brain)],
            cwd=cwd,
            env=env,
            stdin=subprocess.PIPE,
            stdout=subprocess.PIPE,
            stderr=subprocess.PIPE,
            text=True,
            bufsize=1,
        )
        self._next_id = 0

    def _read_message(self) -> dict[str, Any]:
        result: list[Optional[str]] = [None]

        def _read() -> None:
            result[0] = self.proc.stdout.readline()

        t = threading.Thread(target=_read, daemon=True)
        t.start()
        t.join(_TIMEOUT_S)
        line = result[0]
        if not line:
            err = self.proc.stderr.read() if self.proc.poll() is not None else "(timeout)"
            raise AssertionError(f"MCP server produced no response: {err}")
        return json.loads(line)

    def notify(self, method: str, params: Optional[dict] = None) -> None:
        msg: dict[str, Any] = {"jsonrpc": "2.0", "method": method}
        if params is not None:
            msg["params"] = params
        self.proc.stdin.write(json.dumps(msg) + "\n")
        self.proc.stdin.flush()

    def request(self, method: str, params: Optional[dict] = None) -> dict[str, Any]:
        self._next_id += 1
        rid = self._next_id
        msg: dict[str, Any] = {"jsonrpc": "2.0", "id": rid, "method": method}
        if params is not None:
            msg["params"] = params
        self.proc.stdin.write(json.dumps(msg) + "\n")
        self.proc.stdin.flush()
        while True:
            reply = self._read_message()
            if reply.get("id") == rid:
                return reply

    def initialize(self) -> dict[str, Any]:
        reply = self.request(
            "initialize",
            {
                "protocolVersion": "2024-11-05",
                "capabilities": {},
                "clientInfo": {"name": "fluctlight-test", "version": "0"},
            },
        )
        self.notify("notifications/initialized")
        return reply

    def call(self, name: str, arguments: dict[str, Any]) -> dict[str, Any]:
        reply = self.request("tools/call", {"name": name, "arguments": arguments})
        if "error" in reply:
            raise AssertionError(f"tools/call {name} failed: {reply['error']}")
        return reply["result"]

    def call_json(self, name: str, arguments: dict[str, Any]) -> Any:
        result = self.call(name, arguments)
        if result.get("isError"):
            raise AssertionError(f"tool {name} returned error: {result}")
        return json.loads(result["content"][0]["text"])

    def close(self) -> None:
        if self.proc.poll() is None:
            self.proc.stdin.close()
            try:
                self.proc.wait(timeout=10)
            except subprocess.TimeoutExpired:
                self.proc.kill()
                self.proc.wait()
        self.proc.stdout.close()
        self.proc.stderr.close()


@unittest.skipUnless(_HAS_MCP and _HAS_NATIVE, "needs fluctlightdb[mcp,native]")
class TestMcpStdio(unittest.TestCase):
    def setUp(self) -> None:
        self._tmp = tempfile.TemporaryDirectory()
        self.root = Path(self._tmp.name)
        self.brain = self.root / "brain"
        self.client = StdioClient(self.brain, self.root)

    def tearDown(self) -> None:
        self.client.close()
        self._tmp.cleanup()

    def test_initialize_and_list_tools(self) -> None:
        reply = self.client.initialize()
        self.assertEqual(reply["jsonrpc"], "2.0")
        result = reply["result"]
        self.assertIn("tools", result["capabilities"])
        self.assertEqual(result["serverInfo"]["name"], "fluctlight-memory")

        tools = self.client.request("tools/list")["result"]["tools"]
        by_name = {t["name"]: t for t in tools}
        for name in ("remember", "recall", "status", "pack", "unpack"):
            self.assertIn(name, by_name)
        self.assertEqual(by_name["remember"]["inputSchema"]["required"], ["content"])
        self.assertEqual(by_name["recall"]["inputSchema"]["required"], ["cue"])
        self.assertEqual(by_name["pack"]["inputSchema"]["required"], ["output"])
        self.assertEqual(sorted(by_name["unpack"]["inputSchema"]["required"]), ["dest", "pack"])

    def test_remember_recall_status_pack_unpack(self) -> None:
        self.client.initialize()
        stored = self.client.call_json("remember", {"content": "The release train leaves on Thursdays", "context": "ops"})
        self.assertTrue(stored["stored"])
        recalled = self.client.call_json("recall", {"cue": "when does the release train leave", "limit": 4})
        self.assertTrue(any("Thursdays" in h["content"] for h in recalled["hits"]), recalled)

        status = self.client.call_json("status", {})
        self.assertEqual(status["brain_path"], str(self.brain.resolve()))
        self.assertTrue(status["exists"])
        self.assertGreaterEqual(status["engine"]["engrams"], 1)

        pack_path = self.root / "brain.fluct"
        packed = self.client.call_json("pack", {"output": str(pack_path)})
        self.assertTrue(pack_path.is_file())
        self.assertEqual(packed["format_version"], 1)
        self.assertGreater(packed["file_count"], 0)

        dest = self.root / "copy"
        unpacked = self.client.call_json("unpack", {"pack": str(pack_path), "dest": str(dest)})
        self.assertEqual(unpacked["file_count"], packed["file_count"])

        # Unpacking into a non-empty directory is reported as a tool error, not a crash.
        again = self.client.call("unpack", {"pack": str(pack_path), "dest": str(dest)})
        self.assertTrue(again.get("isError"))
        self.assertIn("not empty", again["content"][0]["text"])

        # A second server on the unpacked brain recalls the same memory.
        other = StdioClient(dest, self.root)
        try:
            other.initialize()
            hits = other.call_json("recall", {"cue": "release train", "limit": 4})["hits"]
            self.assertTrue(any("Thursdays" in h["content"] for h in hits), hits)
        finally:
            other.close()

    def test_unknown_tool_is_an_error(self) -> None:
        self.client.initialize()
        reply = self.client.request("tools/call", {"name": "no_such_tool", "arguments": {}})
        if "error" not in reply:
            self.assertTrue(reply["result"].get("isError"))


class TestMcpCliArgs(unittest.TestCase):
    def test_rejects_unknown_flag(self) -> None:
        env = dict(os.environ, PYTHONPATH=str(_SDK_ROOT))
        r = subprocess.run(
            [sys.executable, "-m", "fluctlightdb", "mcp", "--bogus"], env=env, capture_output=True, text=True
        )
        self.assertEqual(r.returncode, 2)
        self.assertIn("--bogus", r.stderr)


if __name__ == "__main__":
    unittest.main()
