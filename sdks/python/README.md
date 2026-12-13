# FluctlightDB

<!-- mcp-name: io.github.voxmastery/fluctlightdb -->

**The memory engine for AI agents** — not a vector database with an agent SDK bolted on.

[![PyPI](https://pypi.org/project/fluctlightdb/)](https://pypi.org/project/fluctlightdb/) · [GitHub](https://github.com/voxmastery/FluctlightDB)

## Mission

**Goal:** become the default **database for agent memory** — the way SQLite became the default embedded DB for apps.

Long-term agent memory is a **third data model** (alongside relational facts and vector similarity). FluctlightDB defines engine-level `experience()` / `activate()` semantics — episodes, cue-driven recall, provenance, consolidation — not app glue on top of Chroma or Mem0.

**Who it's for** — agents that **learn and retain** across sessions (from chat, tools, files, and APIs), recall under paraphrase, prefer **verified evidence** over casual conversation at recall time, and — in monorepos — **share a project brain** across Cursor, Claude Code, and Codex (`fluctlight-project init`). No hosted SaaS required.

**What “learning” means** — not fine-tuning. The agent **writes** episodes (`experience()`), **recalls** under new cues (`activate()`), and **consolidates** over time (`sleep()` / `checkpoint()`). See the [full README](https://github.com/voxmastery/FluctlightDB#what-we-mean-by-learning) and [Manifesto](https://github.com/voxmastery/FluctlightDB/blob/main/docs/Manifesto.md).

Typical fits: coding agents, ops bots, research assistants, NPCs.

## Install

```bash
pip install "fluctlightdb[native]"
```

```python
from fluctlightdb import connect

brain = connect("/tmp/my-agent-brain")
brain.experience("User prefers dark mode", context="settings", salience=0.8)
print(brain.activate("dark mode"))  # offline lexical cue (paraphrase needs semantic_vector)
brain.checkpoint()
```

HTTP-only (no Rust extension): `pip install fluctlightdb`

## Benchmarks (June 2026)

| Benchmark | Metric | Result |
|-----------|--------|--------|
| **LoCoMo** (10 conv, 1,982 q) | Mean evidence recall @ k=150 | **96.8%** MiniLM / **97.0%** mpnet (no expansion; @5=72.6%/75.1%) |
| **BEIR SciFact** | nDCG@10 (index mode) | **0.645** (ties Chroma + MiniLM) |
| **FAMB** | Macro (index / agent) | **98%** / **97%** |

Frozen JSON: [benchmarks/results/paper-2026-07-09.json](https://github.com/voxmastery/FluctlightDB/blob/main/benchmarks/results/paper-2026-07-09.json)

> LoCoMo **evidence recall** ≠ Mem0 **LLM-as-judge QA** — different metrics; compare only when labeled. (The old 99.0% headline was ±3 neighbor-expansion inflation, now retracted.)

## Docs

- [Getting started](https://github.com/voxmastery/FluctlightDB/blob/main/docs/GETTING_STARTED.md)
- [Multi-agent monorepos](https://github.com/voxmastery/FluctlightDB/blob/main/docs/MULTI_AGENT.md) — `fluctlight-project init`, MCP, hooks, handoffs
- [MCP server](https://github.com/voxmastery/FluctlightDB/blob/main/docs/INTEGRATIONS.md) — `fluctlightdb mcp --brain DIR`
- [Brain Packs](https://github.com/voxmastery/FluctlightDB/blob/main/docs/BRAIN_PACKS.md) — `fluctlightdb pack` / `unpack`, single-file `.fluct` brains
- [Snapshots and diffs](https://github.com/voxmastery/FluctlightDB/blob/main/docs/FLUCT_GIT.md) — `fluctlight-git snapshot` / `log` / `diff` / `restore`
- [Studio](https://github.com/voxmastery/FluctlightDB/blob/main/docs/STUDIO.md) — `fluctlightdb studio --brain DIR`
- [Platform compatibility](https://github.com/voxmastery/FluctlightDB/blob/main/docs/PLATFORM_COMPAT.md) — Windows, macOS, Linux
- [Full README & reproduction](https://github.com/voxmastery/FluctlightDB)
- [Paper (LaTeX)](https://github.com/voxmastery/FluctlightDB/tree/main/papers/arxiv-v1)
