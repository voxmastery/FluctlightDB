# FluctlightDB harness for Letta FrontierMemory

Milestone 0 ($0, offline). A Harbor `BaseInstalledAgent` that turns the
FrontierMemory trajectory corpus under `/evidence/inputs/` into a
`check-memory`-clean memory folder under `/memory/`.

Pipeline: normalize 5 log formats (ATIF, Codex, Claude Code, OpenCode, ACP;
`.json` and `.jsonl`) -> rule-based outcome label from the trailing user message
(optional cheap-LLM fallback for ambiguous tails) -> ingest into a real
FluctlightDB 0.5.25 brain (`experience`, tool observations, `sleep`,
`consolidate`, hybrid `recall`, `cortex_facts`, conflict-lattice `resolve`) with
local pure-Rust potion-base-8M embeddings -> task-family clustering (embedding
cosine + BM25, average-linkage) -> pass-vs-fail contrast -> rule-card synthesis
-> MemFS export.

Synthesizers:
- `OfflineSynthesizer` (default for Milestone 0, `--offline` or no API key):
  deterministic imperative `SKILL.md` cards, no network.
- `OpenRouterSynthesizer` (Milestone 1): OpenAI-compatible client using
  `OPENROUTER_API_KEY` (or `OPENAI_API_KEY`), token/cost ledger at
  `cost-ledger.jsonl` / `cost-summary.json`, falls back to the offline card on error.

## Run locally

```bash
PYTHONPATH=src python -m fluctlightdb_frontiermemory.pipeline \
  --inputs /path/to/corpus --memory ./out/memory --work ./out/work --logs ./out/logs --offline
frontier-memory check-memory ./out/memory
```

## Harbor

```bash
PYTHONPATH=integrations/frontiermemory/src frontier-memory generate-memory \
  --corpus data/corpus/frontier-memory \
  --harness fluctlightdb_frontiermemory.agent:FluctlightDream \
  -m deepseek/deepseek-v4.1-flash-1214 -e modal --allow-host openrouter.ai
```

Set `FLUCTLIGHT_FM_OFFLINE=1` to force the offline synthesizer.

## Tests

```bash
pytest -q
```
