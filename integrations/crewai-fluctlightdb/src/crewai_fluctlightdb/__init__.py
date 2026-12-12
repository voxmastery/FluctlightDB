"""FluctlightDB storage backend for CrewAI unified memory.

    from crewai import Memory
    from crewai_fluctlightdb import FluctlightDBStorage

    memory = Memory(storage=FluctlightDBStorage("./.crewai-memory"))

or register a factory once and use a storage spec string:

    from crewai_fluctlightdb import register_storage_factory
    register_storage_factory()
    memory = Memory(storage="fluctlightdb:./.crewai-memory")
"""

from __future__ import annotations

from typing import Any

from .storage import FluctlightDBStorage

__all__ = ["FluctlightDBStorage", "register_storage_factory", "__version__"]
__version__ = "0.1.1"

SPEC = "fluctlightdb"


def register_storage_factory(**storage_kwargs: Any) -> None:
    """Route ``Memory(storage="fluctlightdb")`` / ``"fluctlightdb:<path>"`` here.

    Uses ``crewai.memory.storage.factory.set_memory_storage_factory``, a
    process-wide setter. Other spec strings return ``None``, so CrewAI's
    built-in LanceDB/Qdrant selection still handles them. ``storage_kwargs``
    are passed to :class:`FluctlightDBStorage`.
    """
    from crewai.memory.storage.factory import set_memory_storage_factory

    def _factory(spec: str) -> FluctlightDBStorage | None:
        if spec == SPEC:
            return FluctlightDBStorage(**storage_kwargs)
        if spec.startswith(SPEC + ":"):
            return FluctlightDBStorage(spec[len(SPEC) + 1 :], **storage_kwargs)
        return None

    set_memory_storage_factory(_factory)
