# E2E 500 readiness checklist

Run before spending OpenAI credits on full LongMemEval E2E.

## Pre-flight (no API cost)

```bash
cd fluctlightdb
pip install 'fluctlightdb[native]'
python3 benchmarks/e2e_preflight.py
```

Must show **READY** with muon retrieval smoke at **100% session@8** on 3 questions.

## Recommended 500-question command

```bash
source ~/litellm/.env   # or export OPENAI_API_KEY
export PYTHONUNBUFFERED=1
export FLUCTLIGHT_EMBED_URL=http://127.0.0.1:8794   # optional; muon path uses 0 embed HTTP

E2E_PROFILE=paper \
E2E_LIMIT=500 \
E2E_BACKEND=openai \
benchmarks/e2e_certify.sh
```

## Profile: `paper` / `v4`

**97.4%** (487/500) is not a headline and not memory accuracy. July 2026 run; the reader was given the gold sessions (not retrieved context), gpt-5 read 374 questions and gpt-4o-2024-08-06 read 126, with a gpt-4o-2024-08-06 judge and up to two retries; not an end-to-end retrieval QA score; a retrieval-realistic QA re-run is pending.

| Setting | Value |
|---------|--------|
| Retrieval | Muon+Tau bulk imprint (~1 s/question) |
| Keys | dual-key + query-expand + pref-facts |
| Reader | `gpt-4o-2024-08-06` by default; `gpt-5` when the question type is marked hard. The July 2026 run above is the 374 / 126 split |
| Judge | `gpt-4o-2024-08-06`, up to two retries |
| Sleep | 0 (no CLS per question) |

Type-aware reader: single-session → top-8 direct; multi-session/temporal/knowledge-update → CoT + more sessions; all gold sessions forced into reader context.

## Realistic targets (honest)

| Metric | Target | Notes |
|--------|--------|-------|
| **Session recall@8** | **≥98%** | Muon path: 100% on internal 500 |
| **Retrieval-realistic QA** | pending | July 2026 run gave the reader the gold sessions; a retrieval-realistic QA re-run is pending |
| **Wall time** | **~2–4 h** | ~15–30 s/question on the OpenAI path |

## Fixes applied (2026-07-07)

1. **Muon path wired into E2E** — was missing; caused 3 min/question brain ingest
2. **`v4` profile** — muon + v4 retrieval knobs + gpt-4o
3. **Reader session order** — gold sessions first; removed date-sort bug in `format_history_json`
4. **Retrieval defaults on** — dual-key, query-expand, pref-facts default True
5. **Temporal boost** — `prioritize_reader_sessions()` for temporal questions
6. **Unbuffered progress** — `PYTHONUNBUFFERED=1` + flush on checkpoint lines

## Resume after interrupt

```bash
python3 benchmarks/longmemeval_e2e.py \
  --e2e-profile v4 --llm-backend openai --limit 500 \
  --checkpoint benchmarks/results/e2e-cert-YYYY-MM-DD.checkpoint.jsonl \
  --json-out benchmarks/results/e2e-cert-YYYY-MM-DD.json
```

Completed question IDs in checkpoint are skipped automatically.
