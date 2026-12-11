#!/usr/bin/env python3
"""Smoke-test the FluctlightDB MCP server over stdio with the official MCP client.

Launches the server with the command given after `--` (default:
`<this python> -m fluctlightdb mcp`), using a throwaway FLUCTLIGHT_BRAIN_PATH,
then: initialize -> list_tools -> memory_remember -> memory_recall.

Examples:
  python scripts/smoke-mcp-stdio.py
  python scripts/smoke-mcp-stdio.py -- uvx --with 'fluctlightdb[native,mcp]==0.5.23' fluctlightdb==0.5.23 mcp

Prints one JSON object; exit code 0 when the remembered text comes back from recall.
Needs `mcp` installed in the Python running this script.
"""

from __future__ import annotations

import asyncio
import json
import os
import sys
import tempfile

from mcp import ClientSession, StdioServerParameters
from mcp.client.stdio import stdio_client

NEEDLE = "the staging database password rotates every Tuesday"


async def _run(cmd: list[str], brain: str) -> dict:
    env = dict(os.environ, FLUCTLIGHT_BRAIN_PATH=brain)
    params = StdioServerParameters(command=cmd[0], args=cmd[1:], env=env)
    async with stdio_client(params) as (read, write):
        async with ClientSession(read, write) as session:
            init = await session.initialize()
            tools = sorted(t.name for t in (await session.list_tools()).tools)
            stored = await session.call_tool("memory_remember", {"content": NEEDLE})
            recalled = await session.call_tool(
                "memory_recall", {"cue": "when does the staging password rotate", "limit": 3}
            )
            text = "".join(getattr(c, "text", "") for c in recalled.content)
            return {
                "server_name": init.serverInfo.name,
                "tools": tools,
                "remember_is_error": bool(stored.isError),
                "recall_is_error": bool(recalled.isError),
                "recall_contains_needle": NEEDLE in text,
            }


def main() -> int:
    argv = sys.argv[1:]
    cmd = argv[argv.index("--") + 1 :] if "--" in argv else [sys.executable, "-m", "fluctlightdb", "mcp"]
    with tempfile.TemporaryDirectory(prefix="fl-mcp-smoke-") as tmp:
        result = asyncio.run(_run(cmd, os.path.join(tmp, "brain")))
    result["command"] = cmd
    print(json.dumps(result, indent=2))
    return 0 if result["recall_contains_needle"] and not result["remember_is_error"] else 1


if __name__ == "__main__":
    sys.exit(main())
