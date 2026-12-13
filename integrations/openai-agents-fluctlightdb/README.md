# openai-agents-fluctlightdb

[FluctlightDB](https://github.com/voxmastery/FluctlightDB) memory for the
[OpenAI Agents SDK](https://openai.github.io/openai-agents-python/):

- `FluctlightSession` implements the SDK's `Session` protocol (`get_items`, `add_items`,
  `pop_item`, `clear_session`, `session_settings`), so `Runner.run(..., session=...)`
  keeps conversation history in a FluctlightDB-backed store.
- `FluctlightAgentMemory.tools()` returns two `FunctionTool`s, `remember_memory(text)` and
  `recall_memory(query)`, that let the agent store and look up durable facts.
- `FluctlightAgentMemory.recall(query)` searches facts **and** past conversation messages,
  across sessions or within one, using FluctlightDB activation.

```python
from agents import Agent, Runner
from openai_agents_fluctlightdb import FluctlightAgentMemory

memory = FluctlightAgentMemory("./.agent-memory")
agent = Agent(name="assistant", instructions="...", tools=memory.tools(scope="user-42"))

result = await Runner.run(agent, "I'm allergic to cashews.", session=memory.session("chat-1"))
memory.recall("allergies", scope="user-42")
```

Status: **alpha**, not on PyPI. Install from a checkout:

```bash
pip install ./integrations/openai-agents-fluctlightdb
```

Tested with openai-agents 0.27.0, fluctlightdb 0.5.24 and fluctlightdb-native 0.5.24 on
Python 3.13 (2026-12-13). The tests drive the real `Runner` with a scripted `Model`
subclass instead of a hosted LLM; the example's LLM path was not run in CI-like
conditions (no API key was available), its offline path was.

## What it stores where

Under `path`:

| File | Contents |
|---|---|
| `brain/` | A normal FluctlightDB brain. User and assistant message text, and facts, as episodes. Contexts: `openai-agents:session:<session_id>:<role>` and `openai-agents:fact:<scope>`. |
| `openai_agents_memory.sqlite3` | Every session item as JSON, in order (the SDK replays these verbatim), plus fact rows and the item/fact → episode links. |

- `get_items(limit)` returns the latest `limit` items in chronological order; `limit=None`
  falls back to `session_settings.limit`, and `0` or a negative limit returns `[]`, as the
  SDK specifies.
- Tool calls, tool outputs and reasoning items are stored and replayed, but not written
  to the brain (they have no message text). `index_roles=` chooses which message roles are.
- `pop_item()` and `clear_session()` also forget the episodes of the removed messages.

## Behaviour to know about

- **Recall is FluctlightDB activation, not embeddings.** A fact or message that shares no
  words (or learned associations) with the query is not found. `score` is the activation
  value: higher is more relevant, with no fixed range.
- **Near-duplicates.** FluctlightDB's separation gate refuses an episode that overlaps too
  much with an existing one (e.g. the same fact stored twice). The item or fact is still
  saved in the sidecar (`stored_in_brain: False` from `remember`), and recall finds the
  earlier copy. `memory.gate_rejections` counts refusals in this process.
- **One memory per brain per process.** A FluctlightDB brain holds a file lock while
  open. Create one `FluctlightAgentMemory` and get sessions from it with
  `memory.session(id)`; `FluctlightSession(id, path)` opens its own memory and is only
  right when that session is the brain's only user. Do not point it at a brain a running
  `fluctlight serve` owns. `close()` checkpoints and releases the lock.
- **Shared brains.** Pass `brain=` and `sidecar_path=` to reuse an open `FluctlightBrain`;
  only engrams this object created are ever forgotten, and episodes written by other
  tools are not returned by `recall`.
- **Concurrency.** One lock around brain and sidecar; the async session methods run the
  sync code in a worker thread. Several processes writing one `path` was not tested.

## Example

```bash
python integrations/openai-agents-fluctlightdb/examples/chat_with_memory.py
```

With `OPENAI_API_KEY` set it runs a real agent (model from `OPENAI_MODEL`, else the SDK
default) that stores a fact in one session and recalls it in another. Without a key it
runs the memory side offline.

## Tests

```bash
pip install -e "./integrations/openai-agents-fluctlightdb[test]"
pytest integrations/openai-agents-fluctlightdb/tests
```
