# Listing FluctlightDB in the official MCP Registry

Status: **published.** `io.github.voxmastery/fluctlightdb` `0.5.24` is listed in the official registry
(checked 2026-12-12 via `https://registry.modelcontextprotocol.io/v0.1/servers?search=fluctlight`).
The text below is the runbook that was used. It was written against 0.5.22, so version numbers
in it are historical. Re-publishing a new version needs the same steps, run by Ganesh (GitHub login).

- Server name: `io.github.voxmastery/fluctlightdb`. With GitHub auth, the name
  must start with `io.github.<github-username>/`, and the repo owner is the user `voxmastery`.
- File: [`server.json`](../../server.json), schema
  `https://static.modelcontextprotocol.io/schemas/2025-12-11/server.schema.json`.
  That was the newest dated schema on 2026-12-11. The registry repo also has an unreleased `draft` schema.
- Package: PyPI `fluctlightdb`, stdio transport, launched as
  `uvx --with 'fluctlightdb[native,mcp]==V' fluctlightdb==V mcp`.
- Env vars declared: `FLUCTLIGHT_BRAIN_PATH` (brain directory) and `FLUCTLIGHT_AGENT`.
  Both are optional in the schema. Outside a `fluctlight-project init` repo, the `memory_*` tools
  need `FLUCTLIGHT_BRAIN_PATH`.

## Why a release must happen first

The registry checks ownership against **the exact package version** in `server.json`.
It fetches `https://pypi.org/pypi/fluctlightdb/<version>/json`, then looks for
`mcp-name: io.github.voxmastery/fluctlightdb` in that version's description, which is
`sdks/python/README.md`.

The released 0.5.22 cannot be listed, for two reasons:

1. Its PyPI description has no `mcp-name:` line. `python scripts/check-server-json.py --pypi`
   reports this on 0.5.22.
2. It has no `fluctlightdb` executable, so the registry launch command fails. uvx said this on 2026-12-11:
   `An executable named 'fluctlightdb' is not provided by package 'fluctlightdb'`.

This branch fixes both:
- The `<!-- mcp-name: … -->` line is in `sdks/python/README.md`.
- A new `fluctlightdb` console script is added; `fluctlightdb mcp` starts the stdio server.

When this runbook was written, `server.json` said **0.5.22**, then the released version. The first release
with both fixes was 0.5.24, and `server.json` now says 0.5.24. For every future release, set the same
three places in `server.json` before publishing:
- `version`
- `packages[0].version`
- the `==V` pin in the `--with` runtime argument

`scripts/check-server-json.py` fails if any of them disagree with `pyproject.toml` or `Cargo.toml`.

## Steps (Ganesh)

1. **Cut the release** (it was v0.5.24) the usual way.
   - Bump `Cargo.toml` and `sdks/python/pyproject.toml`, and the three `server.json` fields above.
   - Then run `release.yml` / `publish-pypi.yml`.
   - Only `fluctlightdb==V` must exist on PyPI. The `[native]` extra needs `fluctlightdb-native>=0.5.10`.
2. **Check the release from a clean shell:**
   ```bash
   pip install jsonschema mcp
   python scripts/check-server-json.py --pypi          # schema, versions, README + PyPI marker
   python scripts/smoke-mcp-stdio.py -- \
     uvx --with 'fluctlightdb[native,mcp]==V' fluctlightdb==V mcp   # initialize, tools, remember/recall
   ```
   Both must exit 0. Allow a few minutes after upload for PyPI's JSON API to show the new version.
3. **Install the publisher.** The latest release on 2026-12-11 was v1.8.24:
   ```bash
   curl -L "https://github.com/modelcontextprotocol/registry/releases/download/v1.8.24/mcp-publisher_$(uname -s | tr '[:upper:]' '[:lower:]')_$(uname -m | sed 's/x86_64/amd64/;s/aarch64/arm64/').tar.gz" \
     | tar xz mcp-publisher
   ./mcp-publisher --help
   ./mcp-publisher validate      # optional, offline schema check of ./server.json
   ```
4. **Log in with GitHub** (device flow: open https://github.com/login/device and enter the code as `voxmastery`):
   ```bash
   ./mcp-publisher login github
   ```
5. **Publish from the repo root** (reads `./server.json`):
   ```bash
   ./mcp-publisher publish
   ```
   Expected: `✓ Successfully published` / `✓ Server io.github.voxmastery/fluctlightdb version V`.
6. **Verify the listing.** M5a is done when this returns the server:
   ```bash
   curl "https://registry.modelcontextprotocol.io/v0.1/servers?search=fluctlight"
   curl "https://registry.modelcontextprotocol.io/v0.1/servers/io.github.voxmastery%2Ffluctlightdb/versions/latest"
   ```
   On 2026-12-11, before publishing, the search returned `{"servers":[],"metadata":{"count":0}}`. On 2026-12-12 it returns the server at version 0.5.24.

Common errors are listed in the registry quickstart:
- "Registry validation failed for package": the marker is not in that version's PyPI description.
- "You do not have permission to publish this server": the name doesn't match the GitHub login.
- "Invalid or expired Registry JWT token": run `login github` again.

## Optional: also list a Docker image

**Do not** list `ghcr.io/voxmastery/fluctlightdb`. That image (root `Dockerfile`) runs the
Rust HTTP server `fluctlight serve`, which is not an MCP server. MCP clients would start a REST server on stdio.

`docker/mcp/Dockerfile` is a separate stdio MCP image. It installs `fluctlightdb[native,mcp]` from
PyPI and carries `LABEL io.modelcontextprotocol.server.name="io.github.voxmastery/fluctlightdb"`.
The registry checks that label for OCI ownership.

It was **not built or run here**, because this environment has no Docker daemon. To add it:

```bash
docker build -f docker/mcp/Dockerfile --build-arg FLUCTLIGHTDB_VERSION=V \
  -t ghcr.io/voxmastery/fluctlightdb-mcp:V .
echo '{}' | docker run -i --rm ghcr.io/voxmastery/fluctlightdb-mcp:V   # should start, then exit on EOF
docker push ghcr.io/voxmastery/fluctlightdb-mcp:V                        # needs ghcr login + public package
```

Then add a second entry to `packages` and publish under a **new** `server.json` version:

```json
{
  "registryType": "oci",
  "identifier": "ghcr.io/voxmastery/fluctlightdb-mcp:V",
  "transport": { "type": "stdio" },
  "runtimeHint": "docker",
  "environmentVariables": [
    { "name": "FLUCTLIGHT_BRAIN_PATH", "description": "Brain directory inside the container (default /data/brain; mount a volume at /data to keep it).", "format": "filepath", "isRequired": false }
  ]
}
```

## Sources (fetched 2026-12-11)

- https://github.com/modelcontextprotocol/registry: `docs/modelcontextprotocol-io/quickstart.mdx`,
  `package-types.mdx` (PyPI and OCI ownership), `docs/reference/server-json/official-registry-requirements.md`,
  `internal/validators/registries/pypi.go` (the version-specific PyPI fetch).
- https://static.modelcontextprotocol.io/schemas/2025-12-11/server.schema.json (validated against with
  `scripts/check-server-json.py`).
