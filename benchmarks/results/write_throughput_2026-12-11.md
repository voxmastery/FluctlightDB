# Write throughput: experience() cost vs store size (2026-12-11)

Branch `perf/write-throughput` (from `perf/m2-recall-latency` 9505b2cf). Summary JSON:
`benchmarks/results/write_throughput_2026-12-11.json`, built by
`artifacts/perf-write-throughput/make_summary.py` from the untracked raw files under
`/workspace/fluctlight-milestones/artifacts/perf-write-throughput/`.

## Cause

Stage timers on the write path (`FLUCTLIGHT_STAGE_TIMERS=1`, commit abffdeb7) on the baseline,
LoCoMo 5,882 writes, mean ms per write in the first and last 1,000-write windows
(`probe/locomo_staged.json`):

| stage | writes 0-1k | writes 5k-5.9k | grows with size |
|---|---|---|---|
| `separate_and_encode` (DG Jaccard vs 512-peer window) | 9.536 | 13.124 | no (window-bounded), but the largest cost |
| `separation_gate` (word Jaccard vs 512 peers) | 1.636 | 2.135 | no (window-bounded) |
| `index_engram` (SQLite FTS sidecar) | 0.490 | 1.246 | yes |
| `wal_append` | 0.251 | 0.975 | yes |
| whole write (median) | 12.405 | 16.912 | |

Four separate causes:

1. **The collapse at ~9.6k LongMemEval-S turns is hot-path compaction.** `experience()` calls
   `compact_internal()` once synapse pressure (synapses / stage `max_synapses`) reaches 0.7
   (rate-limited to once per 600 s of wall time). A brain that never sleeps stays at stage
   Infant (200k synapses), so the trigger is ~140k synapses, which LME-S reaches at roughly
   9.6k writes (fixed build: write 9,618 at 131,242 synapses in the previous window;
   `probe/lme_staged_after_10k.json`, `status_at_end` per window). `merge_similar_engrams()`
   tested every pair of engrams (O(n²)). Measured per-compaction time on the baseline
   (deterministic fingerprint run, LME-S): **20.2 s at 1k, 75.8 s at 2k, 172.5 s at 3k
   engrams** (`fingerprint/before_lme_3000.json`). On the baseline the first hot-path
   compaction at ~9.6k engrams did not return: the LME-S fill stalled at write 9,526 (one
   `experience()` call ran for more than 21.5 min before the process was killed;
   `probe/lme_staged_STALL_NOTE.json`) and at write 9,635 in the matrix run (killed by the outer
   timeout; `matrix/lme_10000_before_STALL_NOTE.json`). The exact write where it fires varies
   run to run because synapse counts vary (random `life_id`, see below).
2. **WAL**: `repair_torn_tail()` ran before every append and read the whole active WAL segment
   (up to 64 MiB) to check its last byte. Under Somnus nothing truncates the WAL during plain
   writes, so each write re-read everything written so far.
3. **FTS sidecar**: `DELETE FROM engram_fts WHERE engram_id = ?` ran on every upsert, and
   `engram_id` is an `UNINDEXED` FTS5 column, so each delete scanned the whole FTS table.
4. **DG separation** built two `HashSet`s per peer for up to 512 peers. It did this in separate
   passes for "before", every separator-loop test and "after" (about 3 × 512 set pairs per write).

## Fixes (stored content and recall unchanged)

| commit | change |
|---|---|
| cf6d3922 | WAL: decide "healthy segment" from the last byte; only a torn segment takes the old full read |
| 6eafa760 | FTS: `(rowid, engram_id)` mirror table with an index; delete by rowid. The FTS table receives the same deletes and inserts in the same order. One transaction per upsert. The mirror is checked and rebuilt on open (old sidecars, older binaries) |
| 0e301d0c | DG: sorted-merge Jaccard (same integer counts, so f32 results are bit-identical); one window pass per DG state |
| 94292772 | gate: word-set overlap without a `String` per already-lowercase word |
| 91eba731 | compaction: `should_merge` is called only for pairs that can return true. Exact (content, context) map plus a prefix filter over clean DG codes; same merges, same order, same side effects |

Fsync policy (`FLUCTLIGHT_WAL_FSYNC`, default always) and checkpoint cadence are unchanged.

## Before / after (back to back, one run at a time; `matrix/`, 14:43-15:27 IST)

Per-write wall time in ms (whole fill). Load = 1-min load average at the start of the run
(`uptime`). Same content hash = SHA-256 of the stored engrams' content, context, salience,
separation index, tick and stage, in store order.

| data / writes | before median / p95 / mean ms | after median / p95 / mean ms | fill s before → after | load before / after | stored engrams | same content hash |
|---|---|---|---|---|---|---|
| LoCoMo 5,882 | 15.245 / 24.417 / 15.820 | **3.230** / 4.643 / 3.368 | 93.1 → 19.8 | 2.34 / 1.67 | 5,878 | yes |
| LoCoMo 10,000 (real turns cycled x2) | 16.020 / 24.864 / 16.526 | **3.314** / 4.668 / 3.436 | 165.3 → 34.4 | 1.83 / 1.37 | 9,993 | yes |
| LME-S 5,000 | 55.897 / 122.374 / 66.708 | **14.492** / 21.955 / 15.399 | 333.6 → 77.0 | 1.67 / 1.92 | 4,947 | yes |
| LME-S 10,000 | did not finish: stalled at write 9,635 | **14.889** / 22.952 / 16.380 | killed at 1,650 s → 163.8 | 1.66 / 2.08 | - / 9,895 | not comparable |

Cost vs store size (median ms per 1,000-write window):

| window | LoCoMo before | LoCoMo after | LME-S before | LME-S after |
|---|---|---|---|---|
| 0-1k | 12.307 | 3.037 | 41.006 | 11.764 |
| 1k-2k | 14.976 | 3.333 | 55.691 | 14.577 |
| 2k-3k | 15.585 | 3.231 | 57.018 | 14.703 |
| 3k-4k | 15.396 | 3.290 | 61.353 | 15.334 |
| 4k-5k | 14.366 | 2.942 | 64.488 | 15.908 |
| 5k-6k | 17.333 | 3.536 | 63.376 | 15.379 |
| 6k-7k | 17.253 | 3.524 | 63.117 | 14.986 |
| 7k-8k | 16.693 | 3.402 | 69.069 | 15.693 |
| 8k-9k | 16.952 | 3.340 | 70.527 | 15.350 |
| 9k-10k | 17.217 | 3.404 | stalled at 9,635 | 15.647 |

(LoCoMo columns from the 10,000-write runs, LME-S columns from the 10,000-write runs; the
before LME-S windows come from its progress file because the process never finished.)

Slow writes on the fixed build:
- Matrix LME-S 10,000: one 3,550 ms write at write 2,524 (`matrix/lme_10000_after_raw.json`).
  **Cause unexplained.** It is not hot-path compaction: that run ended at 135,297 synapses,
  below the ~140k trigger, so compaction never fired in it. No stage timers ran in that run.
- Staged LME-S 10,000 run (`probe/lme_staged_after_10k.json`, total 175.8 s, median 15.144 ms):
  the hot-path compaction fired at write 9,618 and took 13,524 ms (`w.i.pressure_compact`;
  whole write 13,539.6 ms). It merged engrams and synapses went from 131,242 to 2,266,300,
  because merges add bridge synapses. Also one 221 ms write at 8,472 (`separate_and_encode`
  208.7 ms; cause not investigated).

The figures Ganesh reported (~15 ms per write at 1k and ~30-33 ms by 5,882 LoCoMo turns) were
not reproduced in this session. Here the baseline LoCoMo median was 12.3-17.6 ms per window at
a 1-min load of about 1.4-2.4.

## Recall and stored content unchanged: proof

The Python-level comparison cannot prove identity. A normal fill is not reproducible run to run:
`life_id` is a random UUID and seeds every DG neuron id, engram ids are random, and hot-path
compaction is gated by wall time. The **same baseline build run twice** (LoCoMo 1,000) gave the
same content hash, but 16,581 vs 15,049 synapses and 0/100 identical recall lists
(`smoke/det1*.json`, `smoke/det2*.json`). Before vs after recall lists differ in the same way
(e.g. LoCoMo 5,882: 0/100 identical, top-1 differs on 28/100), which is the same order of
difference as the same-build repeat.

So the proof is a deterministic fingerprint test, `src/brain_write_fingerprint.rs` (ac9e57a4,
`#[ignore]`). It fixes exactly those three sources: constant `life_id`, engram ids from the write
index, hot-path compaction off with an explicit compaction every 1,000 writes. It runs the
production `experience()` sequence on an on-disk store (WAL + FTS sidecar) with the
`connect_embedded()` env, and hashes the stored engrams (ids, content, neuron sets, score
bits), the synapse list (endpoints, weight bits, region) and the ordered
`activate_scoped(cue, 8)` ids + activation bits for 100 distinct punctuated questions. The
same file was run on a checkout of 9505b2cf and on this branch:

| case | engrams / synapses | merges per compaction | engrams, synapses, recall hashes | fill s before → after |
|---|---|---|---|---|
| LoCoMo 2,000 | 1,999 / 30,413 | 0, 0 | identical | 55.0 → 6.3 |
| LoCoMo 5,882 | 5,877 / 87,846 | 0, 0, 0, 0, 1 | identical | 378.5 → 20.0 |
| LME-S 3,000 | 2,972 / 46,125 | 0, 0, 1 | identical (also identical to an earlier run of the same pair) | 460.0 → 46.5 |

The after build run twice gives identical hashes (`fingerprint/after_2000_r1.json`, `_r2.json`).
Each change also has a unit test against the former implementation, kept verbatim in the
test:
- `repair_torn_tail_matches_full_read_reference`
- `rowid_mirror_matches_scan_delete_reference` (identical FTS rows, including rowids, and
  identical `fts_search` results)
- `rowid_mirror_is_rebuilt_for_sidecars_it_did_not_write`
- `sorted_merge_jaccard_is_bit_identical_to_hashset_jaccard`
- `separate_episode_matches_reference_on_random_windows`
- `word_overlap_matches_hashset_reference`, `lowercase_word_equals_to_lowercase`,
  `assess_matches_reference_on_random_windows`
- `indexed_merge_matches_all_pairs_reference`

## Targets

- **Per-write cost roughly flat with store size: met** for both datasets (tables above). The
  LME-S collapse is gone at 10,000 writes, except
  that the first hot-path compaction (~9.6k) is still a single 13.5 s write.
- **< 5 ms per write at 5k stored memories: met on LoCoMo** (3.230 ms median at 5,882; 3.314 ms
  at 10,000). **Not met on LME-S** (14.492 ms median at 5,000). LME-S turns are much longer, and
  the window-bounded gate and DG work scale with turn length.

## Remaining bottleneck and next step

Fixed build, LME-S 5,000, mean ms per write in the last window (`probe/lme_staged_after.json`):
separation gate 10.833, `separate_and_encode` 4.313, FTS index 0.484, WAL 0.223. The gate
lowercases and hashes every word of up to 512 peers on every write. One exact variant was tried
and **rejected**: it screened peers with an intersection/|probe| upper bound before building
the peer's word set, and it made the gate slower (13.520 ms; `probe/lme_staged_after2.json`), so it
was reverted. Next step: keep a per-engram set of word ids, kept up to date incrementally over
the sliding 512-peer window, so each write tokenizes only its own text. This needs careful
invalidation on reconsolidate, delete and compaction. Hot-path compaction still costs 0.56 /
1.17 / 1.94 s at 1k / 2k / 3k LME-S engrams (`fingerprint/after_lme_3000.json`) and 13.5 s at
~9.6k (`probe/lme_staged_after_10k.json`), as a single slow write. After that compaction the
store has 2.27M synapses (pressure saturated), so later writes stay eligible for another
compaction every 600 s. Writes after it in that run were not slower (window 9k-10k median 15.747
ms), but a longer run past the next 600 s gap was not measured. Next steps: the merge bridge
wiring and hot-path compaction under sustained pressure.

## Tests (branch head)

- `cargo test -p fluctlightdb` (rustc 1.100.1): **486 passed, 0 failed, 10 ignored**, 52 test
  binaries (`cargo_test_fluctlightdb_after.log`). The M2 head record was 477 / 0 / 9; the
  difference is the 9 new tests plus the ignored fingerprint test.
- Python SDK (`sdks/python/tests`, unittest, after wheel + `sdks/python[mcp]`): **35 run, 30
  passed, 0 failed, 5 skipped** (`sdk_python_tests_after.log`).
- rustfmt: not run (not installed for either toolchain on this machine).

## Not measured

- LME-S 10,000 on the baseline: it never completes (stalls at ~9.6k); no completed number exists.
- The cause of the 3,550 ms write at LME-S write 2,524 (fixed build, matrix run).
- Fixed-build behaviour past the second 600 s compaction window (runs were shorter than that).
- Recall *latency* is not a target here. The 100-cue `activate()` timings in the JSON are
  incidental. Recall *results* are covered by the fingerprints above.
- Compaction time for the baseline at ~9.6k engrams was not measured directly. Only the 1k/2k/3k
  points and the observed > 21.5 min stall exist.
