"""``fluctlightdb`` command: entry point for package runners such as ``uvx``.

``uvx fluctlightdb==<version> mcp`` runs the executable named after the package,
so the MCP Registry listing (``server.json``) launches the stdio MCP server
through this module. ``python -m fluctlightdb mcp`` does the same.
"""

from __future__ import annotations

import sys
from typing import Optional, Sequence

USAGE = """usage: fluctlightdb <command>

commands:
  mcp [--brain DIR]                  run the FluctlightDB MCP server over stdio
  studio --brain DIR [--host H] [--port P]
                                     serve the local Studio (Living Brain viewer)
  pack --brain DIR -o OUT.fluct      write a brain to a portable .fluct Brain Pack
  unpack PACK.fluct --dest DIR       verify every sha256 and extract a Brain Pack
  version                            print the installed fluctlightdb version

The MCP server needs the native engine and the MCP SDK:
  pip install 'fluctlightdb[native,mcp]'
Brain location: set FLUCTLIGHT_BRAIN_PATH, or run inside a repo set up with
`fluctlight-project init` (FLUCTLIGHT_AGENT picks the agent spoke).
"""


def _version() -> str:
    try:
        from importlib.metadata import version

        return version("fluctlightdb")
    except Exception:  # pragma: no cover - metadata missing in odd installs
        return "unknown"


def _mcp(rest: list[str]) -> int:
    import argparse
    import os

    parser = argparse.ArgumentParser(prog="fluctlightdb mcp", description="FluctlightDB MCP server (stdio).")
    parser.add_argument("--brain", help="brain directory the tools act on (sets FLUCTLIGHT_BRAIN_PATH)")
    ns = parser.parse_args(rest)  # argparse exits 2 on bad flags; main() turns that into a return code
    if ns.brain:
        os.environ["FLUCTLIGHT_BRAIN_PATH"] = os.path.abspath(os.path.expanduser(ns.brain))
    from .mcp_server import run

    run()
    return 0


def main(argv: Optional[Sequence[str]] = None) -> int:
    args = list(sys.argv[1:] if argv is None else argv)
    if not args or args[0] in ("-h", "--help", "help"):
        sys.stdout.write(USAGE)
        return 0
    cmd = args[0]
    try:
        return _dispatch(cmd, args)
    except SystemExit as exc:  # argparse usage errors inside subcommands
        return exc.code if isinstance(exc.code, int) else 2


def _dispatch(cmd: str, args: list[str]) -> int:
    if cmd == "mcp":
        return _mcp(args[1:])
    if cmd == "studio":
        from .studio import main as studio_main

        return studio_main(args[1:])
    if cmd in ("pack", "unpack"):
        from .pack_cli import main as pack_main

        return pack_main(cmd, args[1:])
    if cmd in ("version", "--version", "-V"):
        sys.stdout.write(_version() + "\n")
        return 0
    sys.stderr.write(f"fluctlightdb: unknown command {cmd!r}\n\n{USAGE}")
    return 2


if __name__ == "__main__":
    raise SystemExit(main())
