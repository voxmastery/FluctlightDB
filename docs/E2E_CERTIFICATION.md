# LongMemEval E2E certification

Harness: **retrieve → reader LLM → official judge**. The July 2026 question-answering file is not that measurement; see the note under Retrieval-only.

## Prerequisites

```bash
pip install "fluctlightdb[native]"
export GEMINI_API_KEY=...   # or OPENAI_API_KEY
```

## Run certification

```bash
chmod +x benchmarks/e2e_certify.sh
E2E_PROFILE=brain E2E_LIMIT=50 benchmarks/e2e_certify.sh
```

Profiles (see `benchmarks/longmemeval_e2e.py`):

| Profile | Description |
|---------|-------------|
| `standard` | `gpt-4o-2024-08-06` reader, top-8 |
| `max` | gpt-5 + CoT, top-50 |
| `brain` | `connect_brain()` + CLS sleep + completion, top-200 |

## Output

Frozen JSON: `benchmarks/results/e2e-cert-YYYY-MM-DD.json`

Do not add a QA accuracy line to the README from the July 2026 file. A retrieval-realistic QA re-run is pending.

## Retrieval-only

Session recall@8 (any gold session in the top 8) is **93.4%** (467 of 500) on the published harness config, re-run on v0.5.22 on 7 Dec 2026. With the preference/temporal bridges off: **96.0%** (480 of 500), same re-run. **97.6%** (488/500) is the July 2026 frozen run that did not reproduce on v0.5.22 (`benchmarks/results/longmemeval-colab-v2-full-2026-07-04.json`).

**97.4%** (487/500) is not a headline and not memory accuracy. July 2026 run; the reader was given the gold sessions (not retrieved context), gpt-5 read 374 questions and gpt-4o-2024-08-06 read 126, with a gpt-4o-2024-08-06 judge and up to two retries; not an end-to-end retrieval QA score; a retrieval-realistic QA re-run is pending (`benchmarks/results/e2e-cert-paper-v2-2026-07-07.json`).

A retrieval-realistic QA re-run is pending. Older targets in the TiMem range (**76–90%**) depend on reader profile and API budget and are not a published score.
