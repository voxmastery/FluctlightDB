# pydantic-ai-fluctlightdb

[FluctlightDB](https://github.com/voxmastery/FluctlightDB) long-term memory for
[PydanticAI](https://ai.pydantic.dev/). `memory_toolset()` returns a regular
`FunctionToolset` with:

- `remember_memory(fact)`: store a lasting fact,
- `recall_memory(query)`: look up stored facts,
- optional **auto-recall** instructions: before each model request, the facts most
  relevant to the run's prompt are added to the instructions, so the model sees them
  without having to call a tool.

```python
from pydantic_ai import Agent
from pydantic_ai_fluctlightdb import FluctlightDeps, FluctlightMemory, memory_toolset

memory = FluctlightMemory("./.agent-memory")

# One memory and scope for the whole agent ...
agent = Agent("<provider:model>", toolsets=[memory_toolset(memory, scope="user-42")])

# ... or per run, from deps (one agent serving many users):
agent = Agent("<provider:model>", deps_type=FluctlightDeps, toolsets=[memory_toolset()])
agent.run_sync("Plan my week", deps=FluctlightDeps(memory=memory, scope="user-42"))
```

Any deps object with `memory` and `scope` attributes works, not only `FluctlightDeps`.

Status: **alpha**, not on PyPI. Install from a checkout:

```bash
pip install ./integrations/pydantic-ai-fluctlightdb
```

Tested with pydantic-ai-slim 2.81.0, fluctlightdb 0.5.24 and fluctlightdb-native 0.5.24
on Python 3.13 (2026-12-13). The tests run real `Agent`s with PydanticAI's
`FunctionModel` standing in for the LLM; no hosted model was called.

## What it stores where

Under `path`:

| File | Contents |
|---|---|
| `brain/` | A normal FluctlightDB brain, one episode per fact, `context` = `pydantic-ai:<scope>`. |
| `pydantic_ai_memory.sqlite3` | Fact rows (`id`, `scope`, `text`) and their episode links. |

`FluctlightMemory` also has `remember`, `recall`, `facts`, `forget(fact_id)` and
`clear(scope)` for use outside an agent run.

## Behaviour to know about

- **Recall is FluctlightDB activation, not embeddings.** Facts are found through shared
  words and associations FluctlightDB has learned. In the example, "Plan a dinner for me"
  does not surface "Omar is vegan and allergic to soy", while "Plan a vegan dinner for me"
  does. The model can always call `recall_memory` with a better query. `score` is the
  activation value: higher is more relevant, no fixed range.
- **Auto-recall only reads string prompts.** Non-text prompt parts (images, files) are
  ignored when building the recall query. Turn it off with `auto_recall=False`.
- **Near-duplicates.** FluctlightDB's separation gate refuses an episode that overlaps too
  much with an existing one. The fact is still saved in the sidecar
  (`stored_in_brain: False`), and recall finds the copy already in the brain.
- **One memory per brain per process.** The brain holds a file lock while open; share one
  `FluctlightMemory` and don't point it at a brain a running `fluctlight serve` owns.
  `close()` (or `with FluctlightMemory(...)`) checkpoints and releases the lock. Pass
  `brain=` and `sidecar_path=` to share an already-open `FluctlightBrain`; only engrams
  this object created are ever forgotten, and other tools' episodes are not returned.
- **Concurrency.** One lock around brain and sidecar; tools run the sync calls in a worker
  thread. Several processes writing one `path` was not tested.

## Example

```bash
python integrations/pydantic-ai-fluctlightdb/examples/assistant_with_memory.py
```

With `PYDANTIC_AI_MODEL` set (and that provider's API key) it calls the real model;
without it, it runs offline and prints the memory instructions each user's run would get.

## Tests

```bash
pip install -e "./integrations/pydantic-ai-fluctlightdb[test]"
pytest integrations/pydantic-ai-fluctlightdb/tests
```
