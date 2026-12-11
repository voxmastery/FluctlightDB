# M2: accuracy of the timed `activate()` path, before vs after (2026-12-11)

Summary JSON: `benchmarks/results/m2_activate_accuracy_2026-12-11.json`. Harness:
`benchmarks/activate_accuracy_bench.py`. Raw per-run and per-question files:
`/workspace/fluctlight-milestones/artifacts/perf-m2-recall-latency/accuracy/` (untracked).

## Why this exists

The M2 latency numbers time `activate(cue, limit=8)` on stores built with plain `experience(turn)`
(no embeddings, default embedded config). The earlier LoCoMo guard (`locomo_engine_maxsim.py`,
72.58% @5 / 96.8% @150 for both builds) runs `chorus_recall_maxsim` over MiniLM token vectors, a
different code path, so it does not show whether the M2 changes kept the accuracy of the timed path.
This measures that path directly, with the same store construction as the latency harness.

Builds: before = `f8ef9d60` (main wheel), after = `9f3901f0` (branch recall code; `crates/`
unchanged up to the branch head). Runs were back to back on the same box, same data, same question
order: LoCoMo before r1, after r1, before r2, after r2; LME before r1, after r1, before r2, after r2.
1-min load averages were 1.70-2.10 at the start of every run (per-run values in the JSON).

## LoCoMo (locomo10, 1,982 questions with evidence)

One store per conversation (as `locomo_engine_maxsim.py` / `locomo_honest.py`), fresh store per pass.
recall@k = mean fraction of gold dia_ids in the top-k results, raw (no neighbour expansion): the same
scoring convention as the frozen numbers, but **not the same retrieval path**. The frozen 72.6% @5 /
96.8% @150 come from the MaxSim path above, not from `activate()`.

| run | @5 (limit=8 call) | @8 (limit=8 call) | @5 (limit=150 call) | @150 (limit=150 call) |
|---|---|---|---|---|
| before r1 | 39.35 | 43.19 | 39.47 | 76.34 |
| before r2 | 40.06 | 43.79 | 40.20 | 77.18 |
| after r1 | 39.79 | 43.67 | 39.28 | 77.16 |
| after r2 | 39.70 | 43.06 | 40.48 | 77.65 |

- Paired after minus before (r1, r2), in points: @5 (limit=8) +0.44, -0.36; @8 +0.48, -0.73;
  @5 (limit=150) -0.19, +0.28; @150 +0.82, +0.47. Same build run twice (|r1 - r2|, before / after):
  @5 (limit=8) 0.71 / 0.09; @8 0.60 / 0.61; @5 (limit=150) 0.73 / 1.20; @150 0.84 / 0.49.
  @5 and @8 move in both directions. @150 is higher for after in both pairs, but by no more than the
  same-build repeat spread. On this data the after build is neither measurably better nor measurably
  worse than the before build.
- `activate()` can return 150 results: max returned = 150 for every run. Some cues get fewer:
  3 questions in each before run (minimum 34 results), 6 questions in each after run (minimum 14).
- Top-1 differs before vs after on 474 (r1) / 432 (r2) of 1,982 questions (limit=8 call); the
  same build run twice differs on 463 (before) / 426 (after). Top-8 sets differ on 1,657-1,706 questions
  between builds and 1,647-1,694 within one build (both passes). Run-to-run variation in the default `activate()`
  ranking is as large as the before/after change.
- No result was unmapped; a few results had content shared by several turns and count for all of them
  (limit=150: 3 / 3 before, 23 / 4 after).

## LongMemEval-S (subset: first 60 questions in file order)

**Subset, not the full 500.** The first 60 questions are all `single-session-user` (the file is
grouped by type), so this does not cover multi-session, temporal, knowledge-update or preference
questions. One store per question with its haystack sessions (~500 turns, ~18 s of writes each).
Abstention questions skipped (none in this subset). recall_any@8 = any answer_session_id among
the source sessions of the top-8 `activate(question, limit=8)` results.

| run | recall_any@8 | hits |
|---|---|---|
| before r1 | 90.00% | 54/60 |
| before r2 | 86.67% | 52/60 |
| after r1 | 88.33% | 53/60 |
| after r2 | 88.33% | 53/60 |

- After r1 is one question lower than before r1 (1 hit lost, 0 gained); after r2 is one question
  higher than before r2 (0 lost, 1 gained). The before build itself moved by 2 questions between
  repeats. The build difference is within run-to-run variation on this subset.
- Top-1 differs before vs after on 11 (r1) / 6 (r2) of 60 questions; within one build 7 (before) / 5 (after).
- The frozen LongMemEval-S recall@8 93.4% comes from a different pipeline and is not comparable.

## Not measured

- Full 500-question LongMemEval-S through `activate()`: not measured (one ~500-turn store per
  question at ~20 s each is ~2.8 h per build).
- LoCoMo through `activate()` on one whole 5,500-turn store (the latency harness's store): not
  measured; the per-conversation store follows the existing LoCoMo evals.
- Accuracy with embeddings (`semantic_vector`) on the `activate()` path: not measured.
