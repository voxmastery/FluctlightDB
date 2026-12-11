# M2: recall latency at scale (2026-12-11)

Branch `perf/m2-recall-latency`. Summary JSON: `benchmarks/results/m2_recall_latency_2026-12-11.json`
(built by `artifacts/perf-m2-recall-latency/make_summary.py` from the raw, untracked run files under
`/workspace/fluctlight-milestones/artifacts/perf-m2-recall-latency/`).

## What changed

- `5f7d6d4e` fix(recall): quote FTS5 cue terms; the "512 most recent" fallback fires only on a real
  FTS index error (logged), and `FLUCTLIGHT_CANDIDATE_CAP` holds on that path. Before this, cues with
  `? ' , " * : ( ) -` broke the FTS5 `MATCH`, the error was swallowed, the candidate cap was skipped
  and every memory was scored.
- `9f3901f0` perf(recall): score hybrid candidates without per-candidate hash sets or clones.
- `4ab73682`, `d1779710` bench: `benchmarks/recall_latency_bench.py`.

## Protocol

`benchmarks/recall_latency_bench.py`: fill N real turns with `experience()`, 200 timed writes, then
`activate(cue, limit=8)` on 200 distinct dataset questions, all containing punctuation. Median / p95
over the 200 recall calls. 1/5/15-min load average recorded before and after the recall loop. Each
pair ran back to back on the same 8-core box, which other agents share. Builds:
before = `f8ef9d60` (main), fix-only = `5f7d6d4e`, after = `9f3901f0` (`crates/` unchanged up to the
branch head).

## Before vs after (matrix/, 08:30-09:05 IST)

| data / memories | before median / p95 ms | after median / p95 ms | load (1-min) before / after run | target | met |
|---|---|---|---|---|---|
| LoCoMo 1,000 | 11.073 / 13.277 | 2.128 / 3.243 | 2.35 / 2.25 | - | - |
| LoCoMo 5,500 | 51.100 / 62.791 | 3.434 / 5.302 | 2.74 / 2.44 | < 10 ms | yes |
| LoCoMo 10,000 (real turns cycled x2) | 94.059 / 108.552 | 4.844 / 7.779 | 2.75 / 3.49 | - | - |
| LME-S 1,000 | 46.364 / 54.168 | 6.970 / 12.852 | 3.08 / 3.03 | - | - |
| LME-S 5,000 | 199.376 / 239.542 | 11.190 / 17.919 | 1.95 / 3.03 | < 25 ms | yes |
| LME-S 10,000 | not measured | not measured | - | - | - |

Load averages are the 1-min `load_before_recall` values in the raw files. For the after LME-S 5,000
run the 5-min / 15-min values before the recall loop were 19.02 / 14.47 (a burst from another process
during the fill; the 1-min value had dropped back to 3.03), recorded as is.

## Fix-only vs after: where the gain comes from (matrix2/)

| data / memories | fix-only median / p95 ms | after median / p95 ms | load (1-min) fix-only / after |
|---|---|---|---|
| LoCoMo 1,000 | 5.792 / 6.904 | 2.125 / 2.830 | 1.76 / 1.67 |
| LoCoMo 5,500 | 6.807 / 9.330 | 3.353 / 5.135 | 1.27 / 1.14 |
| LoCoMo 10,000 | 7.738 / 11.050 | 4.578 / 7.461 | 1.21 / 1.35 |
| LME-S 1,000 | 25.242 / 30.050 | 6.920 / 12.974 | 1.21 / 1.22 |
| LME-S 5,000 (re-run after restore) | 41.730 / 59.922 | 14.137 / 25.474 | 4.10 / 2.85 |

- The FTS5 fix alone meets the LoCoMo 5,500 target (6.807 ms) but **misses the LME-S 5,000 target**:
  41.730 ms in the committed re-run. The pre-restore fix-only run left only a log line
  (`matrix2/run.log`: 29.591 ms median at load 2.06; its JSON was lost) - also above 25 ms.
  The candidate-scoring change (`9f3901f0`) is what brings LME-S 5,000 under 25 ms.
- The LME-S 5,000 pair was lost in a machine restore and re-run back to back after it, at a higher
  load (another tenant's process was using more than one core), so its absolute numbers are higher
  than the matrix/ after run (11.190 ms). A human noted "after = 10.734 ms / 18.155 p95" in the
  pre-restore log; that line was lost and it is not reported as a result.
- Stage timers (after, LME-S 5,000, timers on: 10.674 ms median): FTS candidate fetch 4.189 ms,
  score/sort/truncate 6.188 ms, 512 candidates. No valid fix-only stage file exists.

## Targets

- LoCoMo 5,500 < 10 ms median: **met** by the after build (3.434 ms; 3.353 ms in matrix2).
- LME-S 5,000 < 25 ms median: **met** by the after build (11.190 ms; 14.137 ms in the higher-load
  re-run, whose p95 is 25.474 ms). **Not met by the fix alone** (41.730 ms).

## Not measured / caveats

- **LME-S 10,000: not measured.** The before build's 10k fill crawled (writes slowed sharply past
  ~9.7k turns, about one turn per 15-20 min at the end); the matrix was stopped and every 10k LME
  cell skipped. 10k LME is not an M2 target.
- The first matrix's fix-only column was **invalid** (the "fix-only" wheel was a cached after build);
  it is excluded and was replaced by the genuine fix-only build in matrix2.
- **Accuracy of the timed `activate()` path is not covered here.** The earlier LoCoMo guard
  (`benchmarks/locomo_engine_maxsim.py`, `chorus_recall_maxsim` over MiniLM token vectors: 72.58% @5,
  96.8% @150 for both builds) runs a different code path. See
  `m2_activate_accuracy_2026-12-11.md` for the activate-path measurement.
- Result sets: the top-1 result differs before vs after on 49/200 LoCoMo 5,500 cues and 52/200
  LME-S 5,000 cues (per-cue files, content hashes). Running **the same after build twice** gives
  45/200 and 53/200 top-1 differences, so on this measure the build change is no larger than
  run-to-run variation of the default `activate()` path. Counts per cell are in the JSON
  (`result_set_differences`).

## Tests (branch head, 2026-12-11)

- `cargo test -p fluctlightdb` (rustc 1.100.1 stable; the system rustc 1.85.1 cannot build the locked
  `time` 0.3.55, which needs 1.88): **477 passed, 0 failed, 9 ignored** across 52 test binaries,
  including the FTS5 special-character, error-not-swallowed and fallback-condition tests
  (`index/sidecar.rs`, `brain.rs`). Log: `artifacts/perf-m2-recall-latency/cargo_test_fluctlightdb.log`.
- Python SDK (`sdks/python/tests`, unittest, after wheel + SDK with the `mcp` extra):
  **35 run, 30 passed, 0 failed, 5 skipped** (langchain-core / llama-index not installed).
  Without the `mcp` extra, `test_mcp_server.py` fails at import (`find_spec("mcp.server.fastmcp")`
  raises when `mcp` is absent); that file is unchanged from main.
  Logs: `artifacts/perf-m2-recall-latency/sdk_python_tests_after{,_mcp}.log`.
