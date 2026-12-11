#!/usr/bin/env python3
"""Pre-publish checks for the MCP Registry listing (server.json).

Checks, in order:
  1. server.json validates against the JSON schema named in its "$schema"
     (or --schema PATH). Needs the `jsonschema` package.
  2. server.json version == PyPI package version == sdks/python/pyproject.toml
     version == Cargo workspace version, and the `--with` pin uses the same version.
  3. sdks/python/README.md (the PyPI description) carries `mcp-name: <name>`
     followed by a boundary, the same rule the registry applies.
  4. With --pypi: the released PyPI description for that exact version carries
     the marker too. This is what `mcp-publisher publish` will check.

Exit code 0 when every requested check passes. Does not publish anything.
"""

from __future__ import annotations

import argparse
import json
import re
import sys
import urllib.request
from pathlib import Path

REPO = Path(__file__).resolve().parents[1]


def _fail(msg: str) -> None:
    print(f"FAIL  {msg}")


def _ok(msg: str) -> None:
    print(f"ok    {msg}")


def _marker_re(name: str) -> re.Pattern[str]:
    # Registry rule: token must be followed by whitespace, an HTML tag, or "-->".
    return re.compile(re.escape(f"mcp-name: {name}") + r"(?=\s|<|-->|$)")


def _load_schema(server: dict, schema_path: str | None) -> dict:
    if schema_path:
        return json.loads(Path(schema_path).read_text(encoding="utf-8"))
    with urllib.request.urlopen(server["$schema"], timeout=30) as resp:  # noqa: S310
        return json.loads(resp.read().decode("utf-8"))


def main() -> int:
    ap = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    ap.add_argument("--server-json", default=str(REPO / "server.json"))
    ap.add_argument("--schema", help="local schema file (default: fetch $schema URL)")
    ap.add_argument("--skip-schema", action="store_true")
    ap.add_argument("--pypi", action="store_true", help="also check the released PyPI description")
    args = ap.parse_args()

    server = json.loads(Path(args.server_json).read_text(encoding="utf-8"))
    name, version = server["name"], server["version"]
    failures = 0

    if not args.skip_schema:
        try:
            import jsonschema
        except ImportError:
            _fail("schema: `pip install jsonschema` to validate")
            failures += 1
        else:
            schema = _load_schema(server, args.schema)
            validator = jsonschema.Draft7Validator(schema, format_checker=jsonschema.FormatChecker())
            errors = sorted(validator.iter_errors(server), key=lambda e: list(e.path))
            for err in errors:
                _fail(f"schema: {'/'.join(map(str, err.path)) or '<root>'}: {err.message}")
            failures += len(errors)
            if not errors:
                _ok(f"schema: valid against {schema.get('$id', args.schema)}")

    pyproject = (REPO / "sdks/python/pyproject.toml").read_text(encoding="utf-8")
    cargo = (REPO / "Cargo.toml").read_text(encoding="utf-8")
    versions = {
        "server.json version": version,
        "pyproject version": re.search(r'^version = "([^"]+)"', pyproject, re.M).group(1),
        "Cargo workspace version": re.search(r'^version = "([^"]+)"', cargo, re.M).group(1),
    }
    pypi_pkgs = [p for p in server.get("packages", []) if p.get("registryType") == "pypi"]
    for pkg in pypi_pkgs:
        versions[f"packages[{pkg['identifier']}].version"] = pkg.get("version")
        for arg in pkg.get("runtimeArguments", []):
            m = re.search(r"==(\S+)$", arg.get("value", ""))
            if arg.get("name") == "--with" and m:
                versions["--with pin"] = m.group(1)
    if len(set(versions.values())) == 1:
        _ok(f"versions: all {version}")
    else:
        _fail("versions differ: " + ", ".join(f"{k}={v}" for k, v in versions.items()))
        failures += 1

    readme = (REPO / "sdks/python/README.md").read_text(encoding="utf-8")
    if _marker_re(name).search(readme):
        _ok(f"README: carries mcp-name: {name}")
    else:
        _fail(f"README: missing `mcp-name: {name}` (PyPI ownership check will fail)")
        failures += 1

    if args.pypi:
        for pkg in pypi_pkgs:
            url = f"https://pypi.org/pypi/{pkg['identifier']}/{pkg['version']}/json"
            try:
                with urllib.request.urlopen(url, timeout=30) as resp:  # noqa: S310
                    desc = json.loads(resp.read().decode("utf-8"))["info"].get("description") or ""
            except Exception as exc:  # noqa: BLE001
                _fail(f"PyPI: {url}: {exc}")
                failures += 1
                continue
            if _marker_re(name).search(desc):
                _ok(f"PyPI: {pkg['identifier']}=={pkg['version']} description carries the marker")
            else:
                _fail(
                    f"PyPI: {pkg['identifier']}=={pkg['version']} description lacks `mcp-name: {name}`;"
                    " release a version built from this README first"
                )
                failures += 1

    print(f"\n{failures} failure(s)")
    return 1 if failures else 0


if __name__ == "__main__":
    sys.exit(main())
