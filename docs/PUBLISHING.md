# Publishing to PyPI (maintainers)

FluctlightDB ships three Python packages:

| PyPI name | Source | Audience |
|-----------|--------|----------|
| **`fluctlightdb`** | `sdks/python/` | All agent developers (HTTP client, stdlib only) |
| **`fluctlightdb-native`** | `crates/fluctlight-py/` | Optional in-process recall (prebuilt wheels) |
| **`crewai-fluctlightdb`** | `integrations/crewai-fluctlightdb/` | CrewAI unified-memory storage backend |

Publishing uses **OIDC Trusted Publishing**. The workflows do not read a PyPI API token. Do not add `password:` / `PYPI_API_TOKEN` to the publish jobs.

This document prepares a release. Creating tags, a GitHub Release, or uploading to PyPI is a later step, after Trusted Publishing is confirmed on each PyPI project.

## One-time PyPI setup

1. Create a [pypi.org](https://pypi.org) account. The three project names already exist: `fluctlightdb`, `fluctlightdb-native`, `crewai-fluctlightdb`.
2. Confirm the GitHub environment named **`pypi`** exists on `voxmastery/FluctlightDB` (Settings → Environments). Both publish workflows set `environment: pypi`. The environment currently has no protection rules and no branch/tag restriction, so a workflow run that names it can use it.
3. On **each** PyPI project, add a GitHub Actions Trusted Publisher (Manage → Publishing). Use these exact values:

| PyPI project | Owner | Repository | Workflow filename | Environment |
|--------------|-------|------------|-------------------|-------------|
| `fluctlightdb` | `voxmastery` | `FluctlightDB` | `publish-pypi.yml` | `pypi` |
| `fluctlightdb-native` | `voxmastery` | `FluctlightDB` | `publish-pypi.yml` | `pypi` |
| `crewai-fluctlightdb` | `voxmastery` | `FluctlightDB` | `publish-crewai.yml` | `pypi` |

Workflow name is the **filename only** (`publish-pypi.yml`), not the path and not the workflow `name:` field.

4. Confirm each publisher is listed before the first OIDC upload. A mismatch of owner, repository, workflow filename, or environment fails with `invalid-publisher`.

GitHub Release workflows cannot trigger other workflows via `release: published` when the release is created by Actions (same `GITHUB_TOKEN`). This repo chains **Publish to PyPI** via `workflow_run` after the **Release** workflow succeeds. You can also run **Publish to PyPI** with `workflow_dispatch`.

## Workflows

| Workflow | File | Trigger | Packages |
|----------|------|---------|----------|
| Publish to PyPI | `.github/workflows/publish-pypi.yml` | published GitHub Release, `workflow_dispatch`, or successful **Release** workflow | `fluctlightdb`, `fluctlightdb-native` |
| Publish crewai-fluctlightdb to PyPI | `.github/workflows/publish-crewai.yml` | tag `crewai-v*`, or `workflow_dispatch` | `crewai-fluctlightdb` |

Both workflows:

- request `id-token: write`
- run publish jobs in environment `pypi`
- call `pypa/gh-action-pypi-publish@release/v1` with `attestations: true` and `skip-existing: true`
- omit username and password so the action uses Trusted Publishing

`publish-pypi.yml` uploads `fluctlightdb-native` first. `publish-sdk` waits for that upload, because `fluctlightdb` `[native]` requires the matching native version.

`publish-crewai.yml` checks that a `crewai-v*` tag equals `crewai-v` plus the version in `integrations/crewai-fluctlightdb/pyproject.toml`.

Publish `fluctlightdb` and `fluctlightdb-native` **before** `crewai-fluctlightdb`. The crewai package depends on `fluctlightdb[native]` at the matching core version.

## Release process

1. Bump versions (keep the core packages in sync):
   - `Cargo.toml` workspace `version`
   - `sdks/python/pyproject.toml` → `version`
   - `crates/fluctlight-py/pyproject.toml` → `version`
   - `sdks/python/pyproject.toml` `[native]` extra (`fluctlightdb-native>=` the new native version)
   - `Cargo.lock` workspace crate versions
   - `server.json` (`version`, `packages[0].version`, and the `==` pin in `--with`)
   - `README.md` install pins
   - `docker/mcp/Dockerfile` `FLUCTLIGHTDB_VERSION`
   - `CHANGELOG.md`

   For a crewai package release, also bump:
   - `integrations/crewai-fluctlightdb/pyproject.toml` → `version`
   - `integrations/crewai-fluctlightdb/src/crewai_fluctlightdb/__init__.py` → `__version__`
   - the `fluctlightdb[native]>=` floor so it matches the core version being published

   Native wheels use **stable ABI (abi3, cp39 tag)** — one wheel per OS family for Python **3.9–3.13**:

| OS | CI build job | Wheel |
|----|--------------|-------|
| Linux x86_64 | `build-native (linux-x86_64)` | manylinux abi3 + sdist |
| Linux arm64 | `build-native (linux-aarch64)` | manylinux aarch64 abi3 |
| macOS (Intel + Apple Silicon) | `build-native (macos-universal2)` | universal2 abi3 |
| Windows x64 | `build-native (windows-x64)` | win_amd64 abi3 |
| Windows arm64 | `build-native (windows-arm64)` | win_arm64 abi3 |

All wheels upload in a single `publish-native` job. **sdist** (from linux-x86_64) covers unsupported arches.

2. Verify locally:

   ```bash
   bash scripts/verify-pypi-wheel.sh
   ```

   Also build the crewai package and check metadata:

   ```bash
   cd integrations/crewai-fluctlightdb
   python -m build
   python -m twine check dist/*
   ```

3. After this preparation PR is merged, and after Trusted Publishing is confirmed on all three PyPI projects, cut the core release:

   ```bash
   git tag v0.5.25
   git push origin v0.5.25
   ```

4. Create a **GitHub Release** from the tag. The `Publish to PyPI` workflow runs via `workflow_run` after **Release**, or trigger **Publish to PyPI** manually.

5. After `fluctlightdb` 0.5.25 and `fluctlightdb-native` 0.5.25 are on PyPI, publish the crewai package:

   ```bash
   git tag crewai-v0.1.2
   git push origin crewai-v0.1.2
   ```

   Or run **Publish crewai-fluctlightdb to PyPI** with `workflow_dispatch`.

CI job **`pypi-wheel-smoke`** mirrors release: build wheels, install on Python 3.9–3.13, `import fluctlightdb_native` — no source tree.

MCP Registry listing (`server.json`) is a separate manual step after the matching `fluctlightdb` version is on PyPI. See `docs/distribution/mcp-registry.md`.

## Local test build (before release)

```bash
cd sdks/python
python -m pip install build
python -m build
python -m pip install dist/fluctlightdb-*.whl
python -c "from fluctlightdb import FluctlightClient; print(FluctlightClient)"

# Native abi3 wheel (matches CI / PyPI)
cd ../../crates/fluctlight-py
maturin build --release --sdist
bash ../../scripts/verify-pypi-wheel.sh
```

Inspect built metadata for author and project URLs:

```bash
python - <<'PY'
import tarfile, zipfile
from pathlib import Path

def fields(text):
    for line in text.splitlines():
        if line.startswith(("Name:", "Version:", "Author:", "Author-email:", "Project-URL:")):
            print(line)
        if line == "":
            break

for wheel in Path("sdks/python/dist").glob("*.whl"):
    print(f"== {wheel} ==")
    with zipfile.ZipFile(wheel) as z:
        fields(z.read(next(n for n in z.namelist() if n.endswith("METADATA"))).decode())

for sdist in Path("crates/fluctlight-py/dist").glob("*.tar.gz"):
    print(f"== {sdist} ==")
    with tarfile.open(sdist) as t:
        member = next(m for m in t.getmembers() if m.name.endswith("PKG-INFO"))
        fields(t.extractfile(member).read().decode())

for wheel in Path("crates/fluctlight-py/dist").glob("*.whl"):
    print(f"== {wheel} ==")
    with zipfile.ZipFile(wheel) as z:
        fields(z.read(next(n for n in z.namelist() if n.endswith("METADATA"))).decode())
PY
```

Expect `Author-email: Ganesh S <voxmastery@gmail.com>` and `Project-URL` lines on both `fluctlightdb` and `fluctlightdb-native`.

## User-facing install (after publish)

```bash
pip install fluctlightdb
pip install "fluctlightdb[native]"   # optional speed; pulls fluctlightdb-native 0.5.25+
pip install crewai-fluctlightdb      # pulls crewai>=1.15.0 and fluctlightdb[native]>=0.5.25
```
