"""Run CrewAI's own StorageBackend contract tests against FluctlightDBStorage.

The upstream files (lib/crewai/tests/memory/test_storage_backend_contract.py
and test_storage_backend_async_parity.py) are used unmodified. Their fixtures
build ``LanceDBStorage(path=..., vector_dim=...)`` for the ``lancedb`` param.
This conftest loads before those modules are imported and points that name at
FluctlightDBStorage, so every ``[lancedb]`` test id below exercises FluctlightDB.
The ``qdrant_edge`` params stay upstream's own skip when qdrant-edge-py is absent.
"""

from __future__ import annotations

import crewai.memory.storage.lancedb_storage as _lancedb_module

from crewai_fluctlightdb import FluctlightDBStorage

INSTANCES: list[str] = []


class ContractFluctlightDBStorage(FluctlightDBStorage):
    def __init__(self, path=None, vector_dim=None, **kwargs):  # noqa: ANN001
        super().__init__(path, vector_dim, **kwargs)
        INSTANCES.append(str(path))


_lancedb_module.LanceDBStorage = ContractFluctlightDBStorage  # type: ignore[misc]


def pytest_report_header(config):  # noqa: ANN001, ARG001
    return [
        "crewai_fluctlightdb contract run: LanceDBStorage -> FluctlightDBStorage",
        "test ids marked [lancedb] run against FluctlightDB, not LanceDB",
    ]


def pytest_sessionfinish(session, exitstatus):  # noqa: ANN001, ARG001
    # Guard against a silent no-op: if the swap did not take effect, the
    # suite would have tested LanceDB and passed for the wrong reason.
    if session.testscollected and not INSTANCES:
        print("\nERROR: no FluctlightDBStorage instance was created; swap failed")
        session.exitstatus = 1
    else:
        print(f"\nFluctlightDBStorage instances created: {len(INSTANCES)}")
