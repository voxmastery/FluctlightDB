---
title: FluctlightDB
emoji: 🧠
colorFrom: blue
colorTo: purple
sdk: docker
pinned: false
license: mit
---

# FluctlightDB

**Embedded memory engine for AI agents** — a third data model (`experience()` / `activate()`), not SQL, not a vector DB, not a Mem0-style layer.

## Mission

Become **SQLite for agent memory**: one durable store per agent, cue-driven recall, provenance (verified sources beat chat), public benchmarks.

## Install

```bash
pip install "fluctlightdb[native]==0.5.9"
```

## Results

LoCoMo rows are frozen July 2026 and maintainer-reported. LongMemEval-S session recall@8 was re-run on v0.5.22 on 7 Dec 2026. The metric is any gold session in the top 8.

| Benchmark | Result |
|-----------|--------|
| LoCoMo evidence recall @150 | **96.8%** MiniLM-384 / **97.0%** mpnet-768 (native Rust engine, no expansion; tight-k @5=72.6%/75.1%) |
| LongMemEval-S session@8 | **93.4%** (467 of 500), published harness config, re-run on v0.5.22 on 7 Dec 2026. Any gold session in the top 8 |
| LongMemEval-S session@8, preference/temporal bridges off | **96.0%** (480 of 500), same re-run |
| BEIR SciFact nDCG@10 / R@10 | **0.646 / 0.792** (Fabric on) |
| FAMB macro | **100%** (internal regression) |

**97.6%** (488/500) is the July 2026 frozen run that did not reproduce on v0.5.22.

**97.4%** (487/500) is not a headline and not memory accuracy. July 2026 run; the reader was given the gold sessions (not retrieved context), gpt-5 read 374 questions and gpt-4o-2024-08-06 read 126, with a gpt-4o-2024-08-06 judge and up to two retries; not an end-to-end retrieval QA score; a retrieval-realistic QA re-run is pending.

## Links

- [Release v0.5.9](https://github.com/voxmastery/FluctlightDB/releases/tag/v0.5.9)
- [Embedded production guide](https://github.com/voxmastery/FluctlightDB/blob/main/docs/EMBEDDED.md)
- [PyPI](https://pypi.org/project/fluctlightdb/)
- [Paper card (HF)](https://huggingface.co/Voxiesz/fluctlightdb-paper)
- [Benchmarks dataset](https://huggingface.co/datasets/Voxiesz/fluctlightdb-benchmarks)
- [Paper viewer Space](https://huggingface.co/spaces/Voxiesz/fluctlightdb-paper-viewer)
- [Paper source (LaTeX)](https://github.com/voxmastery/FluctlightDB/tree/main/papers/arxiv-v1)
- [Zenodo DOI](https://doi.org/10.5281/zenodo.20949890)
