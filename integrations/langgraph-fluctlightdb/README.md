# langgraph-fluctlightdb

A [FluctlightDB](https://github.com/voxmastery/FluctlightDB) long-term memory store for
[LangGraph](https://langchain-ai.github.io/langgraph/). `FluctlightStore` implements
LangGraph's `BaseStore` (`get` / `put` / `delete` / `search` / `list_namespaces`, sync and
async), so you can pass it anywhere LangGraph takes a store:

```python
from langgraph.graph import StateGraph
from langgraph_fluctlightdb import FluctlightStore

store = FluctlightStore("./.agent-memory")
app = graph.compile(store=store)          # nodes receive it as `store: BaseStore`

store.put(("facts", "alice"), "allergy", {"text": "Alice is allergic to peanuts"})
store.search(("facts", "alice"), query="what is Alice allergic to?", limit=3)
```

Status: **alpha**, not on PyPI. Install from a checkout:

```bash
pip install ./integrations/langgraph-fluctlightdb
```

Tested with langgraph 1.3.3, langgraph-checkpoint 4.3.2, fluctlightdb 0.5.24 and
fluctlightdb-native 0.5.24 on Python 3.13 (2026-12-13).

## What it stores where

Under `path`:

| File | Contents |
|---|---|
| `brain/` | A normal FluctlightDB brain. One episode per indexed item; episode `context` is `langgraph:<namespace joined by ".">/<key>`. |
| `langgraph_store.sqlite3` | The exact item rows: namespace, key, JSON value, `created_at`, `updated_at`, and the link to the item's episode. |

- `get`, `put`, `delete`, `list_namespaces` and `search` **without** `query` are answered
  from the sidecar, with the exact semantics LangGraph's other stores have.
- `search(query=...)` runs FluctlightDB activation (`brain.activate(query)`) and maps the
  hits back to items. `SearchItem.score` is the FluctlightDB activation, not a cosine
  similarity; higher is more relevant, but there is no fixed range.
- Indexed text: by default every string in the value, joined by newlines. Pass
  `index_fields=["text", "meta.title"]` to the store, or `index=[...]` / `index=False` to
  one `put`, with the same path syntax as LangGraph's `IndexConfig.fields`.
- Filters (`{"k": v}`, nested dicts, `$eq $ne $gt $gte $lt $lte`) follow the same rules as
  LangGraph's `InMemoryStore`.

## Behaviour that differs from the built-in stores

- **No embeddings.** Query search is FluctlightDB's cue-driven recall. An item whose text
  shares no words (or learned associations) with the query is not returned, even if the
  namespace holds fewer than `limit` items. `InMemoryStore` without an embedder returns
  every item for any query; this store does not.
- **Near-duplicate texts share an episode.** FluctlightDB's separation gate refuses an
  episode that overlaps too much with an existing one. The item is still stored; it is
  linked to the episode it collided with (if this store created that episode), and query
  search then returns both items. `store.stats()` reports `with_episode`, `aliased` and
  `unindexed` counts, and `store.gate_rejections` counts refusals in this process.
- **Updates.** A `put` whose indexed text is unchanged only rewrites the value. A changed
  text forgets the old episode (unless another item is aliased to it) and writes a new one.
- **TTL is not supported** (`supports_ttl = False`); a `put` with a `ttl` raises
  `NotImplementedError`.
- **Shared brains.** Pass `brain=` and `sidecar_path=` to share an open `FluctlightBrain`
  with other tools. The store only forgets engrams it created, and episodes written by
  other tools are never returned as items.
- **Concurrency.** Thread-safe in one process (one lock around brain and sidecar); async
  methods run the sync code in a worker thread. Several processes writing the same
  `path` was not tested. The brain holds a file lock while open, so do not point the store
  at a brain a running `fluctlight serve` owns; `close()` (or `with FluctlightStore(...)`)
  checkpoints and releases it.

## Why there is no checkpointer

LangGraph checkpointers must store and return serialized checkpoints, blobs and pending
writes byte-for-byte. FluctlightDB episodes are lossy by design (separation gate,
consolidation, forgetting), so a checkpointer on top of them would either be wrong or be
a plain SQLite checkpointer with FluctlightDB doing nothing. Use LangGraph's own
`SqliteSaver` / `PostgresSaver` for short-term thread state and `FluctlightStore` for
long-term memory.

## Example

```bash
python integrations/langgraph-fluctlightdb/examples/long_term_memory.py
```

It runs a one-node graph (no LLM) that stores "remember: ..." messages and answers other
messages with the most relevant stored facts.

## Tests

```bash
pip install -e "./integrations/langgraph-fluctlightdb[test]"
pytest integrations/langgraph-fluctlightdb/tests
```

The tests use a real FluctlightDB brain (fluctlightdb-native) and a real compiled
LangGraph `StateGraph`; nothing is mocked.
