---
license: mit
task_categories:
  - text-retrieval
  - question-answering
language:
  - en
tags:
  - agent-memory
  - locomo
  - longmemeval
  - beir
  - benchmarks
pretty_name: FluctlightDB Benchmark Results
size_categories:
  - n<1K
---

# FluctlightDB — Frozen Benchmark Results

Frozen metrics for the FluctlightDB research paper, plus the LongMemEval-S session-recall re-run on v0.5.22 on 7 Dec 2026. LoCoMo stays the July 2026 freeze.

## Files

| File | Description |
|------|-------------|
| `results.json` | Merged paper metrics — LoCoMo, BEIR, FAMB, LongMemEval-S |

## Key numbers

| Benchmark | Metric | Score |
|-----------|--------|------:|
| LoCoMo | Evidence recall @150 | **96.8%** MiniLM-384 / **97.0%** mpnet-768 (native Rust, no expansion; @5=72.6%/75.1%) |
| LongMemEval-S | session_recall@8 (any gold session in the top 8) | **93.4%** (467 of 500), published harness config, re-run on v0.5.22 on 7 Dec 2026 |
| LongMemEval-S (preference/temporal bridges off) | session_recall@8 | **96.0%** (480 of 500), same re-run |
| BEIR SciFact | nDCG@10 / R@10 | **0.646 / 0.792** (CHORUS/PRISM + Fabric) |
| FAMB | Macro | **98%** index / **97%** agent |

**97.6%** (488/500) is the July 2026 frozen run that did not reproduce on v0.5.22. The type breakdown below is that July run.

### LongMemEval-S by type (session@8, July 2026 frozen run)

| Type | Score |
|------|------:|
| knowledge-update | 100% |
| multi-session | 98.5% |
| single-session-user | 98.6% |
| single-session-assistant | 98.2% |
| temporal-reasoning | 96.2% |
| single-session-preference | 96.7% |

## Reproduce

```bash
git clone https://github.com/voxmastery/FluctlightDB.git
cd FluctlightDB
# LoCoMo / BEIR / FAMB: benchmarks/README.md
# LongMemEval full 500: benchmarks/longmemeval_colab.ipynb (GPU)
```

## Paper

- DOI: https://doi.org/10.5281/zenodo.20949890
- LaTeX: https://github.com/voxmastery/FluctlightDB/tree/main/papers/arxiv-v1
- arXiv checklist: `papers/arxiv-v1/ARXIV_SUBMISSION.md`
- Card: https://huggingface.co/Voxiesz/fluctlightdb-paper

## Citation

Use [CITATION.cff](https://github.com/voxmastery/FluctlightDB/blob/main/CITATION.cff) from the main repository.
