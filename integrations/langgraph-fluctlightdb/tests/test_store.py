"""FluctlightStore against a real FluctlightDB brain (fluctlightdb-native) and real LangGraph."""

from __future__ import annotations

import asyncio
import operator
from typing import Annotated, TypedDict

import pytest
from langgraph.graph import END, START, StateGraph
from langgraph.store.base import BaseStore, InvalidNamespaceError

from langgraph_fluctlightdb import FluctlightStore, extract_text


@pytest.fixture
def store(tmp_path):
    s = FluctlightStore(tmp_path / "mem")
    yield s
    s.close()


def test_put_get_roundtrip_preserves_value_and_created_at(store):
    store.put(("users", "u1"), "prefs", {"theme": "dark", "langs": ["rust", "python"]})
    item = store.get(("users", "u1"), "prefs")
    assert item is not None
    assert item.value == {"theme": "dark", "langs": ["rust", "python"]}
    assert item.namespace == ("users", "u1")
    created = item.created_at

    store.put(("users", "u1"), "prefs", {"theme": "light", "langs": ["rust"]})
    item2 = store.get(("users", "u1"), "prefs")
    assert item2.value["theme"] == "light"
    assert item2.created_at == created
    assert item2.updated_at >= created
    assert store.get(("users", "u1"), "missing") is None


def test_delete_removes_item_and_its_episode(store):
    store.put(("notes",), "n1", {"text": "Kubernetes cluster upgrades run on the first Monday"})
    eid = store._conn().execute("SELECT engram_id FROM items").fetchone()[0]
    assert eid
    assert any(h["engram_id"] == eid for h in store.brain.activate("Kubernetes upgrades", limit=5)["recalls"])
    store.delete(("notes",), "n1")
    assert store.get(("notes",), "n1") is None
    assert all(h["engram_id"] != eid for h in store.brain.activate("Kubernetes upgrades", limit=5)["recalls"])


def test_query_search_ranks_by_fluctlight_activation(store):
    ns = ("memories", "alice")
    store.put(ns, "a", {"text": "Alice is allergic to peanuts and shellfish"})
    store.put(ns, "b", {"text": "Alice's favourite programming language is Rust"})
    store.put(ns, "c", {"text": "The quarterly offsite is in Lisbon this spring"})
    store.put(("memories", "bob"), "d", {"text": "Bob is allergic to peanuts as well"})

    hits = store.search(("memories", "alice"), query="which food allergies does Alice have peanuts", limit=3)
    assert hits, "expected at least one recalled item"
    assert hits[0].key == "a"
    assert all(h.namespace == ns for h in hits)
    assert all(isinstance(h.score, float) for h in hits)
    scores = [h.score for h in hits]
    assert scores == sorted(scores, reverse=True)

    # The wider prefix finds Bob's item as well.
    keys = {h.key for h in store.search(("memories",), query="allergic to peanuts", limit=10)}
    assert {"a", "d"} <= keys


def test_search_without_query_filters_and_paginates(store):
    for i in range(5):
        store.put(("docs",), f"k{i}", {"n": i, "kind": "even" if i % 2 == 0 else "odd", "meta": {"lang": "en"}})
    store.put(("other",), "x", {"n": 99, "kind": "even"})

    evens = store.search(("docs",), filter={"kind": "even"}, limit=10)
    assert sorted(i.key for i in evens) == ["k0", "k2", "k4"]
    assert all(i.score is None for i in evens)
    assert sorted(i.key for i in store.search(("docs",), filter={"n": {"$gte": 3}})) == ["k3", "k4"]
    assert sorted(i.key for i in store.search(("docs",), filter={"n": {"$ne": 0}, "meta": {"lang": "en"}})) == [
        "k1", "k2", "k3", "k4",
    ]
    page1 = store.search(("docs",), limit=2, offset=0)
    page2 = store.search(("docs",), limit=2, offset=2)
    page3 = store.search(("docs",), limit=2, offset=4)
    keys = [i.key for i in page1 + page2 + page3]
    assert sorted(keys) == ["k0", "k1", "k2", "k3", "k4"]
    # Most recently updated first.
    assert keys[0] == "k4"


def test_query_search_respects_filter(store):
    store.put(("kb",), "1", {"text": "Postgres vacuum runs nightly on the analytics replica", "team": "data"})
    store.put(("kb",), "2", {"text": "Postgres connection pool size is 40 on the api replica", "team": "api"})
    hits = store.search(("kb",), query="Postgres replica", filter={"team": "api"})
    assert [h.key for h in hits] == ["2"]


def test_namespace_prefix_is_label_aware(store):
    store.put(("a", "b"), "k", {"text": "inside a.b"})
    store.put(("ab",), "k", {"text": "inside ab"})
    assert [i.namespace for i in store.search(("a",))] == [("a", "b")]


def test_list_namespaces_conditions_depth_and_paging(store):
    for ns in [("users", "1", "prefs"), ("users", "2", "prefs"), ("users", "2", "notes"), ("docs", "x")]:
        store.put(ns, "k", {"v": 1})
    assert store.list_namespaces() == sorted(
        [("users", "1", "prefs"), ("users", "2", "prefs"), ("users", "2", "notes"), ("docs", "x")]
    )
    assert store.list_namespaces(prefix=("users",), suffix=("prefs",)) == [
        ("users", "1", "prefs"), ("users", "2", "prefs"),
    ]
    assert store.list_namespaces(prefix=("users", "*")) == [
        ("users", "1", "prefs"), ("users", "2", "notes"), ("users", "2", "prefs"),
    ]
    assert store.list_namespaces(max_depth=1) == [("docs",), ("users",)]
    assert store.list_namespaces(limit=1, offset=1) == [("users", "1", "prefs")]


def test_index_false_and_index_fields(store):
    store.put(("cfg",), "secret", {"text": "Rotating the signing keys happens quarterly"}, index=False)
    assert store.search(("cfg",), query="signing keys rotation") == []
    assert store.get(("cfg",), "secret") is not None

    store.put(("cfg",), "title-only", {"title": "Incident runbook for paging", "body": "zebra giraffe"}, index=["title"])
    assert [h.key for h in store.search(("cfg",), query="incident runbook paging")] == ["title-only"]
    assert store.search(("cfg",), query="zebra giraffe") == []


def test_extract_text_paths():
    v = {"a": "one", "b": {"c": "two"}, "tags": ["x", "y"], "n": 3}
    assert extract_text(v, None) == "one\ntwo\nx\ny"
    assert extract_text(v, ["b.c", "tags[*]"]) == "two\nx\ny"


def test_near_duplicate_items_share_an_episode(store):
    text = "The staging database password rotates every thirty days"
    store.put(("ops",), "p1", {"text": text})
    store.put(("ops",), "p2", {"text": text})
    stats = store.stats()
    assert stats["items"] == 2
    assert stats["with_episode"] == 1
    assert stats["aliased"] == 1
    assert store.gate_rejections == 1
    assert {h.key for h in store.search(("ops",), query="staging database password")} == {"p1", "p2"}
    # Deleting the item that owns the episode keeps it alive for the alias.
    store.delete(("ops",), "p1")
    assert [h.key for h in store.search(("ops",), query="staging database password")] == ["p2"]
    store.delete(("ops",), "p2")
    assert store.search(("ops",), query="staging database password") == []


def test_updating_text_replaces_the_episode(store):
    store.put(("n",), "k", {"text": "The office moved to Berlin Kreuzberg"})
    old = store._conn().execute("SELECT engram_id FROM items").fetchone()[0]
    store.put(("n",), "k", {"text": "The office moved to Munich Schwabing"})
    new = store._conn().execute("SELECT engram_id FROM items").fetchone()[0]
    assert old and new and old != new
    assert [h.key for h in store.search(("n",), query="Munich Schwabing office")] == ["k"]
    assert all(h["engram_id"] != old for h in store.brain.activate("Berlin Kreuzberg", limit=10)["recalls"])


def test_value_only_update_keeps_episode(store):
    store.put(("n",), "k", {"text": "Weekly sync is on Thursdays", "count": 1}, index=["text"])
    old = store._conn().execute("SELECT engram_id FROM items").fetchone()[0]
    store.put(("n",), "k", {"text": "Weekly sync is on Thursdays", "count": 2}, index=["text"])
    assert store._conn().execute("SELECT engram_id FROM items").fetchone()[0] == old
    assert store.get(("n",), "k").value["count"] == 2


def test_invalid_namespace_and_ttl(store):
    with pytest.raises(InvalidNamespaceError):
        store.put(("bad.label",), "k", {"v": 1})
    with pytest.raises(InvalidNamespaceError):
        store.put(("langgraph",), "k", {"v": 1})
    with pytest.raises(NotImplementedError):
        store.put(("ok",), "k", {"v": 1}, ttl=5)


def test_persists_across_reopen(tmp_path):
    path = tmp_path / "persist"
    s = FluctlightStore(path)
    s.put(("p",), "k", {"text": "Ferris the crab is the Rust mascot"})
    s.close()
    s2 = FluctlightStore(path)
    try:
        assert s2.get(("p",), "k").value["text"].startswith("Ferris")
        assert [h.key for h in s2.search(("p",), query="Rust mascot crab")] == ["k"]
    finally:
        s2.close()


def test_shared_brain_episodes_of_other_tools_are_untouched(tmp_path):
    from fluctlightdb import FluctlightBrain

    brain = FluctlightBrain.connect(str(tmp_path / "shared"))
    foreign = brain.experience("A note written by another tool about solar panels", context="other")["engram_id"]
    s = FluctlightStore(brain=brain, sidecar_path=tmp_path / "side.sqlite3")
    s.put(("x",), "k", {"text": "Wind turbines need gearbox maintenance"})
    # A foreign hit is never returned as a store item.
    assert s.search(("x",), query="solar panels note") == []
    s.delete(("x",), "k")
    assert any(h["engram_id"] == foreign for h in brain.activate("solar panels", limit=5)["recalls"])
    s.close()


def test_async_api(store):
    async def run():
        await store.aput(("as",), "k", {"text": "Async writes land in the same brain"})
        item = await store.aget(("as",), "k")
        hits = await store.asearch(("as",), query="async writes brain")
        nss = await store.alist_namespaces()
        await store.adelete(("as",), "k")
        return item, hits, nss, await store.aget(("as",), "k")

    item, hits, nss, gone = asyncio.run(run())
    assert item.value["text"].startswith("Async")
    assert [h.key for h in hits] == ["k"]
    assert nss == [("as",)]
    assert gone is None


class _State(TypedDict):
    user_id: str
    message: str
    recalled: Annotated[list[str], operator.add]


def test_langgraph_graph_uses_store_for_long_term_memory(store):
    """A compiled StateGraph gets the store injected and remembers across threads."""

    def remember(state: _State, *, store: BaseStore) -> dict:
        if state["message"].startswith("remember:"):
            fact = state["message"].removeprefix("remember:").strip()
            key = f"f{len(store.search(('facts', state['user_id']), limit=100))}"
            store.put(("facts", state["user_id"]), key, {"text": fact})
        return {}

    def recall(state: _State, *, store: BaseStore) -> dict:
        hits = store.search(("facts", state["user_id"]), query=state["message"], limit=2)
        return {"recalled": [h.value["text"] for h in hits]}

    g = StateGraph(_State)
    g.add_node("remember", remember)
    g.add_node("recall", recall)
    g.add_edge(START, "remember")
    g.add_edge("remember", "recall")
    g.add_edge("recall", END)
    app = g.compile(store=store)

    app.invoke({"user_id": "u7", "message": "remember: my dog is called Biscuit", "recalled": []})
    app.invoke({"user_id": "u7", "message": "remember: I live in Porto near the river", "recalled": []})
    out = app.invoke({"user_id": "u7", "message": "what is my dog called", "recalled": []})
    assert out["recalled"][0] == "my dog is called Biscuit"
    other = app.invoke({"user_id": "someone-else", "message": "what is my dog called", "recalled": []})
    assert other["recalled"] == []
