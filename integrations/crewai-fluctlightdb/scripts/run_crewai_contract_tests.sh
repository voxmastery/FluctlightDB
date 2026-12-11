#!/usr/bin/env bash
# Run CrewAI's upstream StorageBackend contract tests against crewai-fluctlightdb.
#
# Usage: scripts/run_crewai_contract_tests.sh [crewai-git-ref] [workdir]
#   crewai-git-ref  tag/commit of crewAIInc/crewAI to fetch tests from
#                   (default: the installed crewai version)
#   workdir         scratch dir for the fetched files (default: mktemp)
# Extra pytest args can go in PYTEST_ADDOPTS (e.g. "--junitxml=out.xml").
# Needs: crewai, crewai-fluctlightdb, fluctlightdb[native], pytest, pytest-asyncio.
set -euo pipefail

HERE="$(cd "$(dirname "$0")/.." && pwd)"
PY="${PYTHON:-python}"
REF="${1:-$("$PY" -c 'import importlib.metadata as m; print(m.version("crewai"))')}"
WORK="${2:-$(mktemp -d -t crewai-contract-XXXXXX)}"
BASE="https://raw.githubusercontent.com/crewAIInc/crewAI/${REF}/lib/crewai/tests/memory"

mkdir -p "$WORK/tests/memory"
: > "$WORK/tests/__init__.py"
: > "$WORK/tests/memory/__init__.py"
for f in test_storage_backend_contract.py test_storage_backend_async_parity.py; do
  curl -fsSL -m 60 -o "$WORK/tests/memory/$f" "$BASE/$f"
done
cp "$HERE/contract/conftest.py" "$WORK/conftest.py"
printf '[pytest]\nasyncio_mode = strict\nasyncio_default_fixture_loop_scope = function\n' > "$WORK/pytest.ini"

echo "crewAI ref: $REF  workdir: $WORK"
sha256sum "$WORK"/tests/memory/test_*.py
cd "$WORK"
exec "$PY" -m pytest -p no:cacheprovider -rs tests/memory
