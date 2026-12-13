"""``fluctlightdb pack`` / ``fluctlightdb unpack`` command-line front end."""

from __future__ import annotations

import argparse
import json
import os
import sys
from typing import Any, Optional, Sequence

from .packs import PACK_SUFFIX, PackError, pack_brain, read_manifest, unpack_pack, verify_pack


def _pack_parser() -> argparse.ArgumentParser:
    p = argparse.ArgumentParser(prog="fluctlightdb pack", description="Write a brain directory to a .fluct Brain Pack.")
    p.add_argument("--brain", default=os.environ.get("FLUCTLIGHT_BRAIN_PATH"), help="brain directory")
    p.add_argument("-o", "--output", help=f"output file (default: <brain name>{PACK_SUFFIX})")
    p.add_argument("--force", action="store_true", help="overwrite an existing output file")
    p.add_argument("--json", action="store_true", help="print the manifest as JSON")
    return p


def _unpack_parser() -> argparse.ArgumentParser:
    p = argparse.ArgumentParser(
        prog="fluctlightdb unpack", description="Verify and extract a .fluct Brain Pack into an empty directory."
    )
    p.add_argument("pack", help="path to the .fluct file")
    p.add_argument("--dest", help="destination directory (must be absent or empty)")
    p.add_argument("--verify-only", action="store_true", help="check every sha256 without extracting")
    p.add_argument("--manifest", action="store_true", help="print the manifest without verifying contents")
    p.add_argument("--json", action="store_true", help="print the manifest as JSON")
    return p


def _summary(verb: str, path: str, manifest: dict[str, Any]) -> str:
    return (
        f"{verb} {path}: {manifest['file_count']} files, {manifest['total_size']} bytes, "
        f"format v{manifest['format_version']}, engine {manifest['engine'].get('version')}, "
        f"created {manifest['created_at']}\n"
    )


def main(cmd: str, argv: Optional[Sequence[str]] = None) -> int:
    rest = list(argv or [])
    try:
        if cmd == "pack":
            ns = _pack_parser().parse_args(rest)
            if not ns.brain:
                sys.stderr.write("fluctlightdb pack: pass --brain DIR or set FLUCTLIGHT_BRAIN_PATH\n")
                return 2
            out = ns.output or (os.path.basename(os.path.normpath(ns.brain)) + PACK_SUFFIX)
            manifest = pack_brain(ns.brain, out, overwrite=ns.force)
            _emit(ns.json, manifest, _summary("packed", out, manifest))
            return 0
        ns = _unpack_parser().parse_args(rest)
        if ns.manifest:
            manifest = read_manifest(ns.pack)
            _emit(True, manifest, "")
            return 0
        if ns.verify_only:
            manifest = verify_pack(ns.pack)
            _emit(ns.json, manifest, _summary("verified", ns.pack, manifest))
            return 0
        if not ns.dest:
            sys.stderr.write("fluctlightdb unpack: pass --dest DIR (or --verify-only)\n")
            return 2
        manifest = unpack_pack(ns.pack, ns.dest)
        _emit(ns.json, manifest, _summary("unpacked", ns.dest, manifest))
        return 0
    except PackError as exc:
        sys.stderr.write(f"fluctlightdb {cmd}: {exc}\n")
        return 1


def _emit(as_json: bool, manifest: dict[str, Any], text: str) -> None:
    if as_json:
        sys.stdout.write(json.dumps(manifest, indent=2, sort_keys=True) + "\n")
    else:
        sys.stdout.write(text)
