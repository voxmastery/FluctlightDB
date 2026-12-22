# crewai-fluctlightdb

A [FluctlightDB](https://github.com/voxmastery/FluctlightDB) storage backend for
[CrewAI unified memory](https://docs.crewai.com/concepts/memory). It implements CrewAI's
pluggable `StorageBackend` protocol (`crewai.memory.storage.backend`), so it can stand
in for the built-in LanceDB / Qdrant Edge stores:

```python
from crewai import Memory
from crewai_fluctlightdb import FluctlightDBStorage

memory = Memory(storage=FluctlightDBStorage("./.crewai-memory"))
```

Or register it once and pick it with a storage spec string:

```python
from crewai_fluctlightdb import register_storage_factory

register_storage_factory()                      # process-wide, call at startup
memory = Memory(storage="fluctlightdb:./.crewai-memory")   # or just "fluctlightdb"
```

Status: **alpha**, [on PyPI](https://pypi.org/project/crewai-fluctlightdb/) as 0.1.1 (0.1.0 was the first upload; its PyPI description predates this note).

```bash
pip install crewai-fluctlightdb
```

This pulls in `crewai>=1.15.0,<2` and `fluctlightdb[native]>=0.5.24`. To install from a checkout instead:

```bash
pip install ./integrations/crewai-fluctlightdb
```

Tested with crewai 1.15.52, 1.15.51 and 1.15.0, fluctlightdb 0.5.24, fluctlightdb-native 0.5.24, Python 3.13 (2026-12-12).

## What it stores where

Each CrewAI `MemoryRecord` becomes one FluctlightDB episode in `<path>/brain/`. A small
SQLite sidecar, `<path>/crewai_records.sqlite3`, keeps the record fields an episode has
no slot for.

| `MemoryRecord` field | FluctlightDB | Sidecar |
|---|---|---|
| `content` | episode `content` | copy |
| `scope` | episode `context` = `crewai:<scope>` | yes |
| `importance` | episode `salience` | yes |
| `embedding` | episode `semantic_vector` (turn off with `store_vectors_in_brain=False`) | yes |
| `id` | linked to the episode's `engram_id` | yes |
| `categories`, `metadata` | not stored (episodes have no tags or free-form metadata) | yes |
| `created_at`, `last_accessed` | not stored (FluctlightDB orders by internal ticks) | yes |
| `source`, `private` | not stored (CrewAI does privacy filtering itself) | yes |

The brain is a normal FluctlightDB store. Other FluctlightDB tools (the MCP server,
`fluctlight` CLI, the Python SDK) can read the same episodes. `backend.brain` gives you
the `FluctlightBrain`. You can also pass `brain=` to share one, and the backend will
then only ever forget engrams it created itself.

## Behaviour that differs from LanceDB / Qdrant, or isn't supported

- **`search()` is exact cosine over the stored embeddings, not FluctlightDB recall.**
  - CrewAI passes the backend a query *vector* and expects similarity scores, while
    FluctlightDB's recall takes a *text cue*.
  - A synthetic check (60 random 64-d vectors, queries were noisy copies, seed 7;
    `scripts/probe_vector_only_activate.py`): `activate("", semantic_vector=q)` put the right
    episode first in 1 of 60 queries on FluctlightDB 0.5.22, and in 60 of 60 on 0.5.24.
    Exact cosine did 60 of 60 on both. This is a design check, not a retrieval benchmark.
  - `search()` stays on exact cosine anyway: CrewAI needs similarity scores it can threshold
    with `min_score`, and FluctlightDB activation scores are not cosine.
  - Scores are raw cosine, as in the Qdrant Edge backend, and `min_score` applies to them.
- **`search()` is a linear scan, with no ANN index.** Latency at large record counts was
  not measured.
- **FluctlightDB-native recall is an extra.**
  - `backend.recall_text("query", limit=..., scope_prefix=...)` runs FluctlightDB's
    cue-driven recall and maps hits back to `MemoryRecord`s.
  - CrewAI never calls it.
  - Its scores are FluctlightDB recall scores, not comparable to `search()` scores.
- **Near-duplicate content gets no episode of its own.**
  - FluctlightDB's separation gate refuses an episode whose words overlap too much with
    an existing one. It even refused a copy in a different scope.
  - The CrewAI record is still saved and works through every protocol method. Its
    `engram_id` is just empty.
  - `backend.episode_stats()` reports how many records lack an episode.
  - The gate is controlled by FluctlightDB's own env vars (`FLUCTLIGHT_SEPARATION_GATE`,
    `FLUCTLIGHT_MIN_SEPARATION`). These are process-wide; this package does not change them.
- **Updates.**
  - A metadata-only or `last_accessed`-only update touches the sidecar alone.
  - Changing content, scope, importance or the embedding replaces the episode:
    the old one is forgotten and a new one is written.
- **Scope prefixes are path-aware.** `/a` matches `/a` and `/a/b` but not `/ab`.
  The built-in LanceDB store uses a plain string `LIKE '/a%'`.
- **`delete()` ANDs every criterion it is given.** The built-in LanceDB store ignores
  `scope_prefix`/`older_than` when `record_ids` is passed alone.
- **Embeddings are stored twice** (sidecar and brain) unless `store_vectors_in_brain=False`.
- **Concurrency.**
  - Thread-safe within one process (one lock around the brain and the sidecar).
  - Several processes writing the same `path` at once was not tested. Give each
    process its own path.
  - Don't point it at a brain a running `fluctlight serve` holds open.
- **Retention.** The backend opens the brain with `FluctlightBrain.connect()` and does
  not enable retention or auto-consolidation, so CrewAI decides when records are deleted.

## Tests

```bash
pip install -e ".[test]"
pytest                                          # this package's tests (20)
scripts/run_crewai_contract_tests.sh 1.15.51    # CrewAI's own backend contract tests
```

`run_crewai_contract_tests.sh` fetches CrewAI's upstream files at the given tag:
`lib/crewai/tests/memory/test_storage_backend_contract.py` and
`test_storage_backend_async_parity.py`. It runs them **unmodified**. `contract/conftest.py`
points the `LanceDBStorage` name those tests construct at `FluctlightDBStorage`, so every
`[lancedb]` test id runs against FluctlightDB. The `[qdrant_edge]` ids are skipped
upstream when `qdrant-edge-py` isn't installed.

The run fails if no `FluctlightDBStorage` was created, so a failed swap can't pass silently.

## License

MIT OR Apache-2.0, same as FluctlightDB.
