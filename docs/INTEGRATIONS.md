# Framework integrations

## Canonical entry: `connect_agent()`

```python
from fluctlightdb import connect_agent

brain = connect_agent("/data/my-agent.brain", retain_days=30)
brain.turn_begin()
brain.wm_push("Use pytest for tests", context="project", salience=0.7)
hits = brain.recall("pytest", mode="auto")  # lexical overlap — not "testing framework"
fact = brain.resolve("pytest")
brain.turn_end(flush=True)
```

## LangChain

```bash
pip install "fluctlightdb[langchain]"
```

```python
from fluctlightdb import connect_agent
from fluctlightdb.integrations.langchain import FluctlightMemory, FluctlightChatMessageHistory

brain = connect_agent()
memory = FluctlightMemory(brain=brain)
history = FluctlightChatMessageHistory(brain=brain, session_id="chat-1")
```

## OpenAI Agents SDK

```python
from fluctlightdb import connect_agent
from fluctlightdb.integrations.openai_agents import FluctlightAgentsMemory

mem = FluctlightAgentsMemory(connect_agent())
handlers = mem.handlers()  # remember_memory, search_memory
```

## LlamaIndex

```bash
pip install "fluctlightdb[llamaindex]"
```

```python
from fluctlightdb.integrations.llamaindex import FluctlightLlamaMemory
memory = FluctlightLlamaMemory(connect_agent())
```

## TypeScript / Node

```bash
# HTTP path (fluctlight-serve)
import { connectAgent } from "@fluctlightdb/agent/agent";
const brain = connectAgent({ baseUrl: "http://127.0.0.1:8792" });
await brain.remember("dark mode preference");
```

## MCP (Cursor / Claude / Codex)

```bash
pip install "fluctlightdb[native,mcp]"
```

Standard tools: `memory_remember`, `memory_recall`, `memory_resolve`, `memory_consolidate`, `memory_observe_tool`.

Brain tools (act on the brain given by `--brain` or `FLUCTLIGHT_BRAIN_PATH`):

| Tool | Arguments | Result |
|------|-----------|--------|
| `remember` | `content`, `context="mcp"`, `salience=0.6` | stores and checkpoints the memory |
| `recall` | `cue`, `limit=8`, `mode="auto"` | `{"hits": [...], "lanes_used": [...], "mode": ...}` |
| `status` | none | brain path, file count, bytes, engine status |
| `pack` | `output`, `overwrite=false` | writes a `.fluct` Brain Pack ([BRAIN_PACKS.md](BRAIN_PACKS.md)) |
| `unpack` | `pack`, `dest` | verifies every sha256 and extracts into an empty `dest` |

The server speaks MCP (JSON-RPC 2.0) over stdio: `initialize`, `tools/list`,
`tools/call`. Most MCP clients take a server entry of this shape in their
JSON config (the top-level key name varies by client):

```json
{
  "mcpServers": {
    "fluctlightdb": {
      "command": "fluctlightdb",
      "args": ["mcp", "--brain", "/absolute/path/to/brain"]
    }
  }
}
```

Without `--brain`, the server falls back to `FLUCTLIGHT_BRAIN_PATH`, then to
`.fluctlight/agents/$FLUCTLIGHT_AGENT` in the current project.

## Reflex auto-ingest

```python
from fluctlightdb import connect_agent
from fluctlightdb.reflex import reflex_ingest_turn

brain = connect_agent()
reflex_ingest_turn(
    brain,
    user_text="We decided to use PostgreSQL 16",
    assistant_text="I'll remember that for migrations.",
    tools=[{"name": "grep", "result": "found postgres in docker-compose.yml"}],
)
```

Cursor hook template: `sdks/python/fluctlightdb/templates/cursor/reflex_hook.py`
