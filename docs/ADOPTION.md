# FluctlightDB adoption roadmap — default brain for AI agents

This document tracks the **adoption layer** (integrations, DX, proof) on top of the memory engine.

## Frozen benchmark badges

| Benchmark | Metric | Result | Artifact |
|-----------|--------|--------|----------|
| LoCoMo | Evidence recall (honest raw, no expansion) | **96.8% @150 (MiniLM) / 97.0% (mpnet)**, @5=72.6%/75.1% tight-k | `benchmarks/results/locomo-invented-stack-engine-2026-07-13.json` (MiniLM), `locomo-mpnet-engine-2026-07-15.json` (mpnet) |
| LongMemEval-S | session_recall@8 (any gold session in the top 8) | **93.4%** (467 of 500), published harness config, re-run on v0.5.22 on 7 Dec 2026 | v0.5.22 re-run, 7 Dec 2026, published harness config |
| LongMemEval-S (preference/temporal bridges off) | session_recall@8 (any gold session in the top 8) | **96.0%** (480 of 500), same re-run | v0.5.22 re-run, 7 Dec 2026 |
| BEIR SciFact | nDCG@10 | **0.645** (CHORUS/PRISM parity) | `benchmarks/results/beir-prism-prod-2026-07-08.json` |
| FAMB | Macro accuracy | **97–98%** | `benchmarks/results/famb-*-2026-07-06.json` |
| LongMemEval E2E | QA accuracy | Run `benchmarks/e2e_certify.sh` | Requires API key |

> LoCoMo note: the historical **99.0%** headline (retracted) was ±3 neighbor-expansion inflation (`expand_session_neighbors`), not the engine — withdrawn, not the number. The honest figures above are native Rust CHORUS invented-stack, evidence recall with no expansion. Evidence recall ≠ QA accuracy (E2E ≈85% @k=15, retrieval-bound).

**97.6%** (488/500) is the July 2026 frozen run that did not reproduce on v0.5.22 (`benchmarks/results/longmemeval-colab-v2-full-2026-07-04.json`).

**97.4%** (487/500) is not a headline and not memory accuracy. July 2026 run; the reader was given the gold sessions (not retrieved context), gpt-5 read 374 questions and gpt-4o-2024-08-06 read 126, with a gpt-4o-2024-08-06 judge and up to two retries; not an end-to-end retrieval QA score; a retrieval-realistic QA re-run is pending (`benchmarks/results/e2e-cert-paper-v2-2026-07-07.json`).

## Tier 1 — Framework drop-in (shipped)

```bash
pip install "fluctlightdb[langchain,native]"
pip install "fluctlightdb[llamaindex,native]"
```

```python
from fluctlightdb import connect_agent
from fluctlightdb.integrations import get_langchain_memory

brain = connect_agent("/data/agent.brain")
memory = get_langchain_memory(brain)
```

See [INTEGRATIONS.md](INTEGRATIONS.md).

## Tier 2 — Agent ergonomics (shipped)

- `connect_agent()` — unified recall, WM-Ring, auto-consolidate
- **Reflex** auto-ingest: `fluctlightdb.reflex.reflex_ingest_turn()`
- **Chronos** temporal gate on `recall()` (`tick_from` / `tick_to` + NL cues)
- **MCP memory tools**: `memory_remember`, `memory_recall`, `memory_resolve`, `memory_consolidate`
- **Brain inspect UI**: `fluctlight-project inspect --brain PATH`

## Tier 3 — Ops & governance (shipped)

- **Brain Snapshot** interchange: `brain.export_snapshot()` / `import_snapshot()`
- **Governance**: `scrub_pii()`, `delete_by_subject()`, `audit_log()`
- **Replica sync**: `fluctlight-project replicate PRIMARY REPLICA`
- **Git team sync**: `fluctlight-project sync pull|push`

## Leaderboard submission checklist

1. Freeze JSON under `benchmarks/results/`
2. Run E2E: `OPENAI_API_KEY=... benchmarks/e2e_certify.sh`
3. Cite DOI [10.5281/zenodo.20949890](https://doi.org/10.5281/zenodo.20949890)
4. Link this file + [BENCHMARKS.md](BENCHMARKS.md)
