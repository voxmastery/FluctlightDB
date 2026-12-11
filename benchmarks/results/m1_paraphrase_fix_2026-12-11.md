# M1 fix: `semantic_vector` recall on zero-overlap paraphrases (2026-12-11)

Summary JSON: `benchmarks/results/m1_paraphrase_fix_2026-12-11.json` (every number below is in it).
Cue set: frozen `benchmarks/paraphrase/cues_v1.json` (50 zero-overlap LoCoMo paraphrases, sha256 `d1f00b2f…8932`, unchanged).
Harness: `benchmarks/paraphrase/run_paraphrase.py --vec-cache` (one store per conversation, every turn, hit = gold turn in the top 5).
Vectors: `multi-qa-mpnet-base-dot-v1` (CPU), computed once (`benchmarks/paraphrase/embed_cache.py`) and fed to every system and both builds.
Before = wheel built from `perf/write-throughput` 48384f9a. After = this branch (a wheel rebuilt from the fix commit has a byte-identical native module). Raw per-run files are under
`/workspace/fluctlight-milestones/artifacts/fix-m1-paraphrase-vector-recall/` (untracked).

## Cause (measured, not inferred)

A temporary in-crate Rust probe built each conversation store exactly as the harness does, then recorded per cue:
whether the gold turn was in the candidate pool, where the HNSW lane ranked it, its brute-force cosine rank, and the score parts.

1. **Scoring drowned the vector.** With a cue vector, `score_candidates` used
   `overlap*0.45 + graph_boost*0.35 + cosine*0.20` (`crates/fluctlightdb/src/activation.rs:283` at 48384f9a).
   `graph_boost` is a *sum* of spread activation over every neuron of the engram (`activation.rs:273`), not a value in [0, 1].
   Probe, before: top-1 `graph_boost` median 8.13 (min 2.0, max 16.0) and top-1 lexical overlap median 0.154,
   against a gold cosine median of 0.505. The vector term (at most 0.20 × cosine) was small next to top-1 final scores of 0.84–6.94 (median 3.59).
   The gold turn was in the candidate pool for 47/50 cues, but its final rank had a median of 156, and **0/50** were in the top 5.
2. **The HNSW lane never returned some engrams.** The sidecar's semantic lane
   (`index/mod.rs:218` → `index/sidecar.rs:181`, fast-hnsw 1.0.1, M=16, ef_construction 200)
   never returns the gold turn for 3/50 cues (p04, p33, p39, gold cosine ranks 2, 2, 9). Where it does return it, the lane rank equals the
   brute-force cosine rank for 45 of 47 cues; in the other 2 (p34, p37) it is 1–2 places better only because higher-cosine turns are missing from the lane.
   Querying HNSW with the gold engram's *own* stored vector did not return it in the top 5 either, so those engrams are unreachable in the graph.
   They are stored: the separation gate rejected 4 turns across the 10 stores, none of them gold.
3. **The activation cache ignored the vector** (`cache.rs:85`, called at `brain.rs:920`). The key was (cue text, agent, top_k),
   so a vector recall within 60 s of a plain recall of the same text got the plain result back (and the reverse). This did not
   cause the 0/50 (each cue is asked once per store), but it silently drops the vector in other use. On the pre-fix engine,
   `cached_plain_recall_does_not_shadow_vector_recall` (new test) fails.

Not a cause: the harness. It passes the 768-d vectors to `experience()` and `activate()`. They are stored unnormalised in
`SemanticField.engram_vectors` and in the sidecar `engram_vec` table, and cosine is computed on them.
The M2 zero-hit fallback and candidate caps were not the problem either: the SDK's `connect_embedded` sets `FLUCTLIGHT_CANDIDATE_CAP=512`, and the pool held 369–512 of each store's engrams.
Observed, not changed: the cue's EC "semantic neurons" are hashed with a fresh random seed per query
(`activation.rs:181`, `semantic.rs:182`), so they never coincide with any engram's EC neurons and carry no similarity signal.

## Fix

- `index/mod.rs`, `index/semantic.rs`: with a cue vector, the semantic candidate lane is an **exact cosine top-k** over the
  in-memory vectors while the store holds at most 50,000 of them (`EXACT_VECTOR_SCAN_MAX`, env `FLUCTLIGHT_EXACT_VECTOR_SCAN_MAX`).
  HNSW is still used above that. The scan computes the cue norm once and partitions before sorting.
- `activation.rs`: when a cue vector is given and at least one candidate has a stored vector above the 0.05 floor,
  candidates are scored `cosine*0.82 + overlap*0.12 + graph_norm*0.06`, where `graph_norm` = graph sum / largest graph sum among the candidates.
  These are the weights the engine already uses for its `vector_fast` index mode; only the graph term is normalised.
  Without a cue vector, scoring is the unchanged default blend.
- `cache.rs`, `brain.rs`: the cue vector (its exact bits) is part of the activation-cache key.
- Not changed: the write path, the no-vector candidate path, the PyO3 and Python SDK signatures. `ActivationCache::get/put` (a public Rust
  type) now take the cue vector; nothing else in the workspace calls them.

## Results on the 50 frozen cues (hit@5, before vs after, same vectors)

| System | Before | After | Runs (before / after) | Query median ms, run 1 (before / after) |
|---|---|---|---|---|
| FluctlightDB + `semantic_vector`, paraphrase cues | 0/50 | **24/50** | 0,0,0 / 24,24,24 | 7.73 / 6.76 |
| FluctlightDB + `semantic_vector`, original questions (control) | 15/50 | 23/50 | 15,11,12 / 23,22,21 | 8.66 / 8.15 |
| FluctlightDB default path (no vectors), paraphrase cues | 0/50 | 0/50 | 0,0,0 / 0,0,0 | 1.35 / 1.50 |
| FluctlightDB default path (no vectors), original questions (control) | 13/50 | 15/50 | 13,12,13,15,15,14,12,12 / 15,15,13,14,12,13,14,15 | 2.43 / 2.34 |
| Brute-force cosine, same vectors (no memory system), paraphrase cues | 26/50 | — | 1 run | 0.05 (numpy over one conversation) |
| Brute-force cosine, same vectors, original questions | 20/50 | — | 1 run | 0.06 |
| Mem0 OSS (local) | not measured | not measured | | |

Side by side on the paraphrase cues: brute-force cosine 26/50, FluctlightDB + vector after the fix 24/50 (2 fewer).
Every cue FluctlightDB gets, cosine also gets. The two that cosine puts in the top 5 and FluctlightDB does not are p16 and p40.
Both have gold cosine rank 5; FluctlightDB ranks them 9 and 7, because the lexical-overlap and graph terms move other turns ahead. On the original questions,
FluctlightDB + vector scores 21–23/50 against brute-force cosine's 20/50 and the default lexical path's 12–15/50.

- 1-min load averages at the start of these runs were 1.1–3.2 (per-run values in the JSON). Each before/after pair ran back to back.
- **Default-path drift:** the default path's original-question control varies 12–15/50 between runs of the *same* build (8 runs each:
  before mean 13.25, after mean 13.9, same range). FluctlightDB plain recall is not reproducible run to run, because fresh life and engram ids
  feed neuron hashing. The no-vector code path is unchanged (see tests), so this difference is drift.
  The M1 baseline's 11/50 was measured on the PyPI 0.5.22 wheel, which predates the M2 and write-throughput engine changes.
- Before the fix, the vector path's top 5 differed from the default path's (baseline note), but the gold turn never reached it.

## Vector-path latency at full LoCoMo size

One store with all 5,882 LoCoMo turns and their vectors (`benchmarks/paraphrase/vector_latency_store.py`), 50 cues × 3 passes per mode, limit 5:

| Build | vector median / p95 ms | no-vector median / p95 ms | shared-store gold in top 5 (vector) |
|---|---|---|---|
| before r1 / r2 / r3 | 17.11 / 23.95, 18.03 / 23.68, 18.29 / 23.51 | 5.09 / 7.60, 5.24 / 7.61, 5.25 / 7.45 | 0, 0, 0 |
| after r1 / r2 / r3 | 17.14 / 25.06, 16.85 / 24.20, 16.34 / 21.24 | 5.40 / 8.49, 4.95 / 6.87, 5.00 / 7.10 | 14, 14, 13 |

1-min load averages were 3.5–6.3 at the start of these runs (another process was busy; per-run values in the JSON).
The vector path costs about 12 ms more than the no-vector path on this store in **both** builds. That cost was already there before the fix;
the exact scan does not add measurable time (medians overlap). "Shared-store gold in top 5" is a harder task than the M1 protocol
(10× the distractors, all conversations in one store) and is not the M1 hit@5.

## No-regression checks (no-vector default path, before vs after, back to back)

| Check | Before | After | Target / note |
|---|---|---|---|
| `recall_latency_bench.py` LoCoMo 5.5k, recall median ms (p95) | 4.25 (6.91), 4.65 (7.85) | 4.69 (7.23), 4.71 (7.96) | M2 target < 10 ms |
| `recall_latency_bench.py` LongMemEval-S 5k, recall median ms (p95) | 14.39 (22.56) | 14.22 (22.35) | M2 target < 25 ms |
| `activate_accuracy_bench.py` LoCoMo recall@5 (limit 8), r1 / r2 | 39.80 / 39.27 | 40.59 / 39.72 | same-build r1-r2 spread 0.53 / 0.87 pt |
| `activate_accuracy_bench.py` LoCoMo recall@150 (limit 150), r1 / r2 | 76.88 / 76.87 | 76.90 / 77.12 | |
| `write_throughput_bench.py` LoCoMo 5,882 writes, total s (median ms) | 20.74 (3.24), 28.51 (3.87), 20.33 (3.27) | 26.58 (3.53), 24.79 (3.55), 20.96 (3.30) | write path not changed; ranges overlap |

Load averages for each run are in the JSON (1-min 1.7–4.3 at the start of each run). The write and latency repeats alternated order (after first in r2/r3).

## Tests

- `cargo test -p fluctlightdb` (debug, rustc 1.100.1): 53 test binaries, **495 passed, 0 failed, 10 ignored** (lib unit tests 337 passed, 1 ignored).
  It ran on sources identical to the committed engine. The two intermediate fix commits each pass `cargo check --tests`.
- New: `tests/semantic_vector_recall.rs` (zero-overlap target with the nearest vector is in the top 5 on the sidecar and in-memory backends;
  it is not recalled without a vector; a cached plain recall does not answer a vector recall). Run against the pre-fix engine (48384f9a),
  the three vector tests fail and the no-vector test passes. Unit tests: `cache::tests::cue_vector_is_part_of_the_key`,
  `activation::tests::vector_cue_cosine_outweighs_raw_graph_sum`, and `brain::tests::{no_cue_vector_candidates_ignore_stored_vectors,
  cue_vector_semantic_lane_is_exact_cosine_rank, cue_vector_recalls_zero_overlap_engram}`. The existing bit-for-bit scoring reference test now also
  checks that a cue vector with no similar candidate falls back to the default blend.
- Python SDK `unittest` (sdks/python/tests, with the SDK's `mcp<2` extra): 35 run, OK, 5 skipped.

## Not measured, and why

- **Mem0 OSS:** not measured. In the M1 baseline, the local run (one `add(infer=False)` per turn, on-disk Qdrant) was still on the first of
  10 conversations when its time budget ran out, so it cannot finish within the 10-minute limit set for this task. It was not retried.
- **CHORUS LoCoMo guard** (frozen 72.6% @5 / 96.8% @150, `benchmarks/locomo_engine_maxsim.py`): not measured. It needs the chroma
  ONNX `all-MiniLM-L6-v2` model and its token cache (`/tmp/locomo/cache/tok16.pkl`), and neither is on this machine. The path it runs
  (`chorus_recall_maxsim` → `ChorusField::recall_maxsim`) is not touched by this change (no `chorus*.rs` file in the diff).
- **LongMemEval-S accuracy** for the vector path: not measured (no LME paraphrase set; the M1 scope is the LoCoMo cue set).
- The weights were not tuned on the 50 cues: the cosine-dominant weights are the engine's existing `vector_fast` constants, set before
  this measurement, and only one configuration was measured on the frozen set.
