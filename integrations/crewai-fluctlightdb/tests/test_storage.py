"""Behaviour specific to the FluctlightDB backend.

CrewAI's own StorageBackend contract tests run separately (see
scripts/run_crewai_contract_tests.sh); these cover the FluctlightDB mapping.
"""

from __future__ import annotations

import hashlib
import re
from datetime import datetime, timedelta
from pathlib import Path

import pytest
from crewai.memory.storage.backend import EmbeddingDimensionMismatchError, StorageBackend
from crewai.memory.types import MemoryRecord

from crewai_fluctlightdb import FluctlightDBStorage, register_storage_factory
from crewai_fluctlightdb.storage import BRAIN_DIR, SIDECAR_FILE

T0 = datetime(2026, 1, 1, 12, 0, 0)


def _rec(i: int, **kw) -> MemoryRecord:
    fields = {
        "content": f"note {i} about topic{i}",
        "scope": "/",
        "embedding": [float(i + 1), 0.0, 0.0, 1.0],
        "created_at": T0 + timedelta(minutes=i),
        "last_accessed": T0 + timedelta(minutes=i),
    }
    fields.update(kw)
    return MemoryRecord(**fields)


def _engrams(storage: FluctlightDBStorage) -> dict[str, dict]:
    out = storage.brain.query({"op": "list_engrams", "page_size": 1000})
    return {item["engram_id"]: item for item in out.get("items", [])}


def _engram_of(storage: FluctlightDBStorage, record_id: str) -> str | None:
    row = storage._conn().execute("SELECT engram_id FROM records WHERE id = ?", (record_id,)).fetchone()
    return row[0] if row else None


@pytest.fixture
def storage(tmp_path: Path):
    s = FluctlightDBStorage(tmp_path / "mem")
    yield s
    s.close()


def test_satisfies_runtime_protocol(storage: FluctlightDBStorage) -> None:
    assert isinstance(storage, StorageBackend)


def test_layout_on_disk(storage: FluctlightDBStorage) -> None:
    storage.save([_rec(0)])
    assert (storage.path / SIDECAR_FILE).is_file()
    assert (storage.path / BRAIN_DIR).is_dir()


def test_each_record_becomes_an_episode(storage: FluctlightDBStorage) -> None:
    r = _rec(0, scope="/team/alpha", importance=0.8)
    storage.save([r])
    engram = _engram_of(storage, r.id)
    assert engram is not None
    item = _engrams(storage)[engram]
    assert item["content"] == r.content
    assert item["context"] == "crewai:/team/alpha"
    assert item["salience"] == pytest.approx(0.8, abs=1e-6)


def test_scope_prefix_is_path_aware(storage: FluctlightDBStorage) -> None:
    storage.save([_rec(0, scope="/a"), _rec(1, scope="/a/b"), _rec(2, scope="/ab")])
    assert storage.count("/a") == 2
    assert storage.count("/ab") == 1
    assert storage.list_scopes("/") == ["/a", "/ab"]
    assert storage.list_scopes("/a") == ["/a/b"]
    assert storage.delete(scope_prefix="/a") == 2
    assert [r.scope for r in storage.list_records()] == ["/ab"]


def test_delete_forgets_the_engram(storage: FluctlightDBStorage) -> None:
    r0, r1 = _rec(0), _rec(1)
    storage.save([r0, r1])
    e0, e1 = _engram_of(storage, r0.id), _engram_of(storage, r1.id)
    assert storage.delete(record_ids=[r0.id]) == 1
    engrams = _engrams(storage)
    assert e0 not in engrams
    assert e1 in engrams


def test_gate_rejected_duplicate_is_still_a_full_crewai_record(storage: FluctlightDBStorage) -> None:
    # FluctlightDB's separation gate refuses a second episode with the same words.
    a = _rec(0, content="the deploy key lives in vault path secret/deploy")
    b = _rec(1, content="the deploy key lives in vault path secret/deploy", scope="/other")
    storage.save([a])
    storage.save([b])
    ea, eb = _engram_of(storage, a.id), _engram_of(storage, b.id)
    assert ea in _engrams(storage)
    assert eb is None  # no episode of its own
    assert storage.episode_stats()["without_episode"] == 1
    assert storage.gate_rejections == 1
    assert storage.get_record(b.id).scope == "/other"
    assert [r.id for r, _ in storage.search(b.embedding, scope_prefix="/other")] == [b.id]
    assert storage.delete(record_ids=[a.id]) == 1
    assert ea not in _engrams(storage)
    assert storage.get_record(b.id) is not None


def test_importance_only_update_rewrites_episode_without_gate_rejection(
    storage: FluctlightDBStorage,
) -> None:
    r = _rec(0, importance=0.2)
    storage.save([r])
    before = _engram_of(storage, r.id)
    storage.update(r.model_copy(update={"importance": 0.9}))
    after = _engram_of(storage, r.id)
    assert after is not None and after != before
    engrams = _engrams(storage)
    assert before not in engrams
    assert engrams[after]["salience"] == pytest.approx(0.9, abs=1e-6)
    assert storage.gate_rejections == 0


def test_touch_update_keeps_the_episode(storage: FluctlightDBStorage) -> None:
    r = _rec(0)
    storage.save([r])
    before = _engram_of(storage, r.id)
    storage.update(r.model_copy(update={"last_accessed": T0 + timedelta(days=3)}))
    assert _engram_of(storage, r.id) == before
    assert storage.get_record(r.id).last_accessed == T0 + timedelta(days=3)


def test_content_update_replaces_the_episode(storage: FluctlightDBStorage) -> None:
    r = _rec(0)
    storage.save([r])
    before = _engram_of(storage, r.id)
    storage.update(r.model_copy(update={"content": "completely different words here"}))
    after = _engram_of(storage, r.id)
    assert after != before
    engrams = _engrams(storage)
    assert before not in engrams
    assert engrams[after]["content"] == "completely different words here"


def test_get_record_returns_embedding(storage: FluctlightDBStorage) -> None:
    # Memory.update() copies the embedding from get_record(); dropping it here
    # would silently erase the vector on every metadata edit.
    r = _rec(2)
    storage.save([r])
    assert storage.get_record(r.id).embedding == r.embedding


def test_search_is_cosine_ranked_with_filters(storage: FluctlightDBStorage) -> None:
    storage.save([
        _rec(0, categories=["x"], metadata={"env": "prod"}),
        _rec(1, categories=["y"], metadata={"env": "dev"}),
        _rec(2, categories=["x"]),
    ])
    q = [1.0, 0.0, 0.0, 1.0]
    res = storage.search(q)
    assert [r.content for r, _ in res] == ["note 0 about topic0", "note 1 about topic1", "note 2 about topic2"]
    assert res[0][1] == pytest.approx(1.0)
    assert res[1][1] == pytest.approx(3 / (5 ** 0.5 * 2 ** 0.5))
    assert [r.content for r, _ in storage.search(q, categories=["x"])] == [
        "note 0 about topic0", "note 2 about topic2"]
    assert [r.content for r, _ in storage.search(q, metadata_filter={"env": "dev"})] == [
        "note 1 about topic1"]
    assert len(storage.search(q, min_score=0.9)) == 2
    with pytest.raises(EmbeddingDimensionMismatchError):
        storage.search([1.0, 0.0])


def test_records_without_embedding_are_stored_but_not_searched(storage: FluctlightDBStorage) -> None:
    r = _rec(0, embedding=None)
    storage.save([r])
    assert storage.get_record(r.id) is not None
    assert storage.search([1.0, 0.0, 0.0, 1.0]) == []


def test_reset_on_a_shared_brain_only_forgets_own_engrams(tmp_path: Path) -> None:
    from fluctlightdb import FluctlightBrain

    brain = FluctlightBrain.connect(str(tmp_path / "shared-brain"))
    other = brain.experience("handoff: release notes drafted", context="project")["engram_id"]
    s = FluctlightDBStorage(tmp_path / "side", brain=brain)
    s.save([_rec(0), _rec(1)])
    s.reset()
    assert s.count() == 0
    remaining = _engrams(s)
    assert list(remaining) == [other]
    s.close()
    assert brain.query({"op": "list_engrams"})["total"] == 1  # caller still owns the brain


def test_recall_text_uses_fluctlight_recall(storage: FluctlightDBStorage) -> None:
    target = _rec(0, content="postgres replica lag alert fires above 30 seconds", scope="/ops")
    storage.save([target, _rec(1, content="the cafeteria closes at 3pm", scope="/misc")])
    hits = storage.recall_text("replica lag alert", limit=3)
    assert hits and hits[0][0].id == target.id
    assert storage.recall_text("replica lag alert", scope_prefix="/misc") == []


def test_reopen_keeps_vector_dim(tmp_path: Path) -> None:
    s = FluctlightDBStorage(tmp_path / "m")
    s.save([_rec(0)])
    s.close()
    s2 = FluctlightDBStorage(tmp_path / "m")
    with pytest.raises(EmbeddingDimensionMismatchError):
        s2.save([_rec(1, embedding=[1.0, 2.0])])
    assert s2.count() == 1
    s2.close()


# --------------------------------------------------------------- Memory e2e


def _hash_embedder(texts: list[str]) -> list[list[float]]:
    """Deterministic bag-of-words embedder (no network, no API key)."""
    out = []
    for text in texts:
        v = [0.0] * 64
        for tok in re.findall(r"[a-z0-9]+", text.lower()):
            v[int(hashlib.sha1(tok.encode()).hexdigest(), 16) % 64] += 1.0
        out.append(v)
    return out


class _NeverCalledLLM:
    """Memory builds its analysis flow eagerly; with all fields passed to
    remember() and depth="shallow" it must never actually call the LLM."""

    def __getattr__(self, name: str):
        raise AssertionError(f"LLM.{name} used; the test must not reach an LLM")


def test_memory_end_to_end_via_factory(tmp_path: Path) -> None:
    from crewai import Memory
    from crewai.memory.storage.factory import set_memory_storage_factory

    register_storage_factory()
    try:
        memory = Memory(
            storage=f"fluctlightdb:{tmp_path / 'crew'}",
            embedder=_hash_embedder,
            llm=_NeverCalledLLM(),
        )
        assert isinstance(memory._storage, FluctlightDBStorage)
        rec = memory.remember(
            "the billing service retries failed charges three times",
            scope="/billing", categories=["ops"], importance=0.7,
        )
        memory.remember(
            "design review moved to thursday afternoon",
            scope="/calendar", categories=["meetings"], importance=0.4,
        )
        matches = memory.recall("how many times are failed charges retried", depth="shallow", limit=2)
        assert matches and matches[0].record.id == rec.id
        updated = memory.update(rec.id, categories=["ops", "billing"])
        assert updated.categories == ["ops", "billing"]
        stored = memory._storage.get_record(rec.id)
        assert stored.embedding  # kept through Memory.update
        assert memory._storage.count() == 2
        memory.close()
    finally:
        set_memory_storage_factory(None)

def test_explicit_vector_dim_is_persisted(tmp_path: Path) -> None:
    s = FluctlightDBStorage(tmp_path / "mem", vector_dim=4)
    s.close()
    s = FluctlightDBStorage(tmp_path / "mem")  # reopened without the argument
    try:
        with pytest.raises(EmbeddingDimensionMismatchError):
            s.save([_rec(0, embedding=[1.0, 2.0, 3.0])])
        s.save([_rec(1)])
    finally:
        s.close()


def test_scope_delete_is_case_sensitive(storage: FluctlightDBStorage) -> None:
    storage.save([_rec(0, scope="/team/a"), _rec(1, scope="/Team/private"), _rec(2, scope="/Team")])
    assert storage.count("/team") == 1
    assert storage.delete(scope_prefix="/team") == 1
    assert sorted(r.scope for r in storage.list_records()) == ["/Team", "/Team/private"]


class _FailingBrain:
    """Delegates to a real brain, but experience() raises on its Nth call."""

    def __init__(self, brain, fail_on: int) -> None:
        self._brain, self._fail_on, self._calls = brain, fail_on, 0

    def experience(self, *args, **kwargs):
        self._calls += 1
        if self._calls == self._fail_on:
            raise OSError("simulated WAL write failure")
        return self._brain.experience(*args, **kwargs)

    def __getattr__(self, name):
        return getattr(self._brain, name)


def test_failed_save_keeps_old_episodes(storage: FluctlightDBStorage) -> None:
    old = _rec(0)
    storage.save([old])
    assert _engram_of(storage, old.id) is not None
    real = storage._brain
    storage._brain = _FailingBrain(real, fail_on=2)
    resaved = _rec(0, id=old.id, content="rewritten note 0 about other things", created_at=old.created_at)
    with pytest.raises(OSError):
        storage.save([resaved, _rec(5)])
    storage._brain = real
    assert storage.count() == 1
    assert storage.get_record(old.id).content == old.content
    engram = _engram_of(storage, old.id)
    assert engram is not None
    assert _engrams(storage)[engram]["content"] == old.content
    assert len(_engrams(storage)) == 1
    assert storage.delete(record_ids=[old.id]) == 1
    assert _engrams(storage) == {}


def test_duplicate_ids_in_one_batch_leave_no_orphan_episode(storage: FluctlightDBStorage) -> None:
    first = _rec(0, content="first draft about alpha")
    second = _rec(1, id=first.id, content="second version about zebra")
    storage.save([first, second])
    assert storage.count() == 1
    assert storage.get_record(first.id).content == second.content
    assert len(_engrams(storage)) == 1
    storage.delete(record_ids=[first.id])
    assert _engrams(storage) == {}

