# CALM recall for vector cues: M1 and held-out LoCoMo, main vs this branch (2026-12-13)

Raw numbers: `retrieval_calm_2026-12-13.json`. Raw per-run output: `retrieval_calm_2026-12-13_raw/`. Both are
in this directory.

- `m1/` and `m1_legacy/` hold the harness files byte for byte.
- `heldout/{single,multi,default}/` keep each cue's best gold rank in the top 5 and drop the harness rows,
  which take 156 KB per single-evidence run.

## What changed

When `activate()` gets a cue vector, the brain scores the engrams with

`s = z(dense) + 2 · min(1, bm_max / 8) · bm / bm_max + 0.5 · [cue names the engram's speaker] + 0.3 · max(s_prev, s_next)`

- `dense`: cosine (default) or inner product (`embedding_metric = "dot"`) of the cue and engram vectors. `z` is
  the z-score over the scored engrams (population standard deviation). An engram without a comparable vector
  gets the lowest dense score.
- `bm`: BM25 (k1 1.2, b 0.75) of the cue terms (lower-case, `[a-z0-9]+` runs of 2+ characters, stopwords
  removed, suffix stemming). `bm_max` is the best BM25 score among the scored engrams. The lane is skipped when
  no engram matches a cue term.
- speaker: the `Name:` an engram's text starts with, when the cue contains that name as a word.
- `s_prev`, `s_next`: the scores (all lanes except this one) of the previous and next engram in the same
  stream, that is the same agent, tenant and context. A missing neighbour counts as the lowest score.
- Scored engrams: all of them up to `FLUCTLIGHT_SIGN_SHORTLIST_MIN` (16,384). Above that: the dense top
  `max(candidate cap, top_k)`, the BM25 top as many, and their neighbours. Ties keep write order.
- After the ranking nothing changed: cortex and field boosts, CA3, neuromodulators and PFC. CALM does not
  query the FTS5 sidecar and does not spread through the graph.
- These recalls keep the previous ranking: text-only recalls, `recall_mode = "legacy"`, and IR mode
  (`FLUCTLIGHT_VECTOR_FAST`, which `connect_index()` and `connect_chorus()` set).

The weights (2, 8, 0.5, 0.3) come from the run that designed CALM, which chose them on the held-out
dev split described below. Nothing was tuned on `cues_v1.json` or on the test split, and nothing was re-tuned
for this branch.

## Setup

- Hardware: 8 vCPU Intel(R) Xeon(R) Processor (1 thread/core), 15 GiB RAM, Linux 6.12.115+. The VM is shared;
  every run records its load average (`uptime_before` in the JSON).
- Python 3.13.5, numpy 2.5.5, rustc 1.100.1 stable, maturin 1.16.0. Each side is built with
  `maturin develop --release` into its own venv.
- Before: `b621d75b` (main). After: `615cae29` (`feat/retrieval-breakthrough`), the sources of the measured
  wheel. Later commits only add benchmark tooling, docs and these results.
- Harness: `benchmarks/paraphrase/h2h_mem0.py`, unchanged. One store per LoCoMo conversation (10 stores, 369 to
  689 turns each, 5,882 writes per run). Flow per store: `connect_embedded()`, then
  `experience(text, salience=0.5, semantic_vector=v)` per turn, `sleep()`, `activate(cue, limit=5,
  semantic_vector=q)` per cue. `fl_default` writes and recalls without vectors.
- Sides:
  - **main**;
  - **CALM cos**: this branch with default settings (`recall_mode` calm, `embedding_metric` cosine);
  - **CALM dot**: this branch with `FLUCTLIGHT_EMBEDDING_METRIC=dot` (label `fl_vectors_calm_dot`),
    fl_vectors only.
- Cue sets:
  - **M1**: `cues_v1.json`, 50 paraphrased cues and the 50 original LoCoMo questions, with the MPNet vector
    cache (`multi-qa-mpnet-base-dot-v1`).
  - **Held-out**: every LoCoMo question of category 1 to 4 that is not a `cues_v1.json` question and whose
    evidence turns exist in the conversation: 1,480 questions. `benchmarks/paraphrase/heldout_cues.py build`
    writes them. Each question goes to dev or test by sha256 of conversation id, question index and text, and
    to the single-evidence set (1,071: 529 dev, 542 test) or the multi-evidence set (409: 208 dev, 201 test).
    For a multi-evidence question a hit is any gold turn in the top 5 (`heldout_cues.py score`). The
    question vectors come from the same embedder, encoded by the run that chose the weights. fl_vectors only.
- Commands (`R` = raw output directory):
  - M1: `M1_THREADS=4 python h2h_mem0.py --locomo locomo10.json --vec-cache emb_mpnet.npz --raw-dir R --system {fl_vectors|fl_default} --rep {1,2,3} [--original]`
  - Held-out: `M1_THREADS=4 python h2h_mem0.py --locomo locomo10.json --cues heldout_cues.json --vec-cache heldout_vec.npz --raw-dir R --system fl_vectors --rep {1,2,3}`, and the same with `heldout_multi_cues.json` / `heldout_multi_vec.npz`.
  - CALM dot: the same commands with `FLUCTLIGHT_EMBEDDING_METRIC=dot`.
  - Input sha256: in the JSON (`setup.data_sha256`).
- 3 reps. Runs were serial and interleaved: for each (rep, system, cue set) all sides ran back to back, main
  first in reps 1 and 3 and last in rep 2. M1 first, then the held-out sets. 48 runs between 15:35 and 15:48.
  The 1-minute load average at run start (`uptime_before`) was 1.89 to 8.12 (median 2.605). The last two runs (held-out
  multi-evidence, rep 3, CALM cos and CALM dot) started at 6.49 and 8.12. Their recall p50 (0.247 and 0.245 ms) is within the range of the other reps of
  the same side.
- write = one `experience()` per turn (5,882 samples). recall = `activate(limit=5)` after `sleep()` (50 samples
  per M1 run, 1,071 or 409 per held-out run). hit@5 is out of 50 for M1. sleep = one `sleep()` per store (10
  samples); sleep p50/p95 are over the 10 stores of a run. disk = bytes of every file of each store after
  `sleep()`, the recalls and `del b`, summed over the 10 stores.

## Summary (M1, median of 3 reps, main → CALM cos (CALM dot))

| system | cues | hit@5 | recall p50 ms | recall p95 ms | write p50 ms | sleep p50 ms | disk 10 stores (bytes) | conv-26 (bytes) |
|---|---|---|---|---|---|---|---|---|
| fl_vectors | para | 24 → 22 (23) | 3.193 → 0.268 (0.262) | 5.109 → 0.562 (0.535) | 2.590 → 2.600 (2.630) | 21.094 → 22.471 (20.996) | 8,824,587 → 8,819,965 (8,827,435) | 670,180 → 672,378 (670,905) |
| fl_vectors | orig | 23 → 36 (38) | 4.191 → 0.285 (0.291) | 5.840 → 0.588 (0.585) | 2.561 → 2.562 (2.596) | 21.991 → 21.676 (21.896) | 8,819,473 → 8,823,517 (8,823,175) | 671,652 → 671,618 (671,105) |
| fl_default | para | 0 → 0 | 1.399 → 1.402 | 2.871 → 3.176 | 1.982 → 1.970 | 16.527 → 15.892 | 3,844,421 → 3,846,627 | 315,024 → 316,354 |
| fl_default | orig | 14 → 14 | 2.409 → 2.436 | 3.454 → 3.786 | 1.969 → 1.963 | 15.735 → 16.621 | 3,839,171 → 3,842,890 | 315,552 → 316,011 |

- **hit@5, original questions:** 23 → 36 with cosine, 38 with dot. Every rep gave the same count on this branch
  (36 / 36 / 36 and 38 / 38 / 38); main gave 25 / 22 / 23.
- **hit@5, paraphrased cues: a loss.** 24 → 22 with cosine (reps 22 / 22 / 22 vs main 24 / 23 / 24), 23 with dot.
  These cues were written to share no content word with their gold turn (`build_cues.py`), so the BM25 lane
  can only lift other turns. In the offline lane ablation below, cosine alone hits 26, cosine + BM25 21, and
  all four lanes 22.
- **fl_default** (no vectors) does not use CALM. Its hit@5 (0 and 14) is the same as main's, and its top-5
  lists differ between any two runs of the same build (see run-to-run variation below).
- **Recall p50** with vectors is 0.262 to 0.291 ms instead of 3.193 to 4.191 ms (fl_vectors): CALM scores
  each store's 369 to 689 engrams exactly and skips the sidecar query and the graph spread. Larger stores
  were not measured here.
- **Write, sleep, disk:** within the run-to-run spread. Details below, together with a re-measurement of
  text-only recall latency over 1,071 samples per run.

## Held-out LoCoMo (fl_vectors, hit@5)

| set | n | main reps 1 / 2 / 3 | CALM cos reps | CALM dot reps |
|---|---:|---|---|---|
| single-evidence, ho_dev | 529 | 285 / 284 / 285 | 375 / 375 / 375 | 391 / 391 / 392 |
| single-evidence, **ho_test** | 542 | 297 / 300 / 298 | 379 / 379 / 378 | 397 / 396 / 396 |
| single-evidence, dev + test | 1,071 | 582 / 584 / 583 | 754 / 754 / 753 | 788 / 787 / 788 |
| multi-evidence, ho_dev | 208 | 101 / 100 / 100 | 131 / 131 / 131 | 137 / 138 / 138 |
| multi-evidence, **ho_test** | 201 | 92 / 91 / 89 | 111 / 111 / 111 | 124 / 124 / 124 |
| multi-evidence, dev + test | 409 | 193 / 191 / 189 | 242 / 242 / 242 | 261 / 262 / 262 |

- The test split was not used to choose anything: 298 → 379 (cosine) and 396 (dot) of 542 single-evidence
  questions, medians; 91 → 111 and 124 of 201 multi-evidence questions.
- The weights were chosen on ho_dev, so the dev rows are not a held-out result for CALM.

Single-evidence test split by LoCoMo `category` (rep 1; this split has no category 1 question):

| category | n | main | CALM cos | CALM dot |
|---|---:|---:|---:|---:|
| 2 (temporal) | 151 | 88 | 103 | 106 |
| 3 (open-domain) | 16 | 4 | 5 | 5 |
| 4 (single-hop) | 375 | 205 | 271 | 286 |

Latency of the single-evidence runs (5,882 writes and 1,071 recalls per run, median of 3):

| side | recall p50 ms | recall p95 ms | write p50 ms | sleep p50 ms | disk 10 stores (bytes) |
|---|---:|---:|---:|---:|---:|
| main | 4.085 | 5.707 | 2.612 | 22.771 | 8,829,375 |
| CALM cos | 0.246 | 0.313 | 2.582 | 22.472 | 8,829,433 |
| CALM dot | 0.246 | 0.315 | 2.574 | 22.720 | 8,823,733 |

## Checks

### The engine ranks like the reference formula

The same formula was evaluated in numpy over the cached vectors and the reference BM25 and speaker scores,
with neighbours along the whole conversation (see the caveats). Cue by cue, the engine's hits match it:

- **M1:** identical hit sets in all 12 runs (CALM cos 22 and 36, CALM dot 23 and 38, 3 reps each).
- **Held-out:** 30 of 36 (run, split) pairs are identical. The other 6 differ by one or two cues each. Every
  such cue sits at rank 4 or 5 in some reps and just outside the top 5 in others. With cosine, one test cue
  (`h0722`) was at rank 5 in reps 1 and 2 and out of the top 5 in rep 3. With dot, there were 4
  single-evidence cues and 1 multi-evidence cue. `per_cue_agreement_live_vs_offline` in the JSON lists every
  one.

### Where the remaining differences come from: the vector code

A new store keeps each vector as an 8-bit code under a rotation seeded from its random life id, and it
recalls with the decoded vector. Each run therefore scores slightly different vectors, and none of them are
the exact f32 vectors the offline reference uses. To check this, the held-out sets were run on this branch
with `FLUCTLIGHT_VECTOR_CODE=off`, which keeps vectors as exact f32. There were 2 runs per metric and set
after the runs above (`diagnostic_exact_vectors` in the JSON; ranking only, because a build was running at
the same time):

- In all 16 (run, split) comparisons the engine's hits equal the offline reference cue for cue:
  - single-evidence: ho_dev 375 and ho_test 379 (cosine), 392 and 397 (dot);
  - multi-evidence: 131 and 111 (cosine), 138 and 124 (dot).
- Run 1 and run 2 gave identical top-5 lists for all 1,071 single-evidence and all 409 multi-evidence cues,
  with both metrics.

So the rank-boundary differences above come from the per-store vector code, not from the CALM lanes or the
steps after the ranking. With exact vectors the 10 stores took 21,007,742 to 21,025,892 bytes, against
8,823,733 to 8,829,433 with the code (medians per side of the single-evidence runs).

### Lane ablation (offline)

The same numpy evaluation with lanes left out (hit@5; neighbours along the whole conversation; weights as in
CALM). These are not engine runs. The full rows match the engine runs above.

| lanes | metric | M1 para /50 | M1 orig /50 | ho_dev /529 | ho_test /542 | multi dev /208 | multi test /201 |
|---|---|---:|---:|---:|---:|---:|---:|
| dense | cos | 26 | 20 | 207 | 225 | 84 | 69 |
| dense + bm25 | cos | 21 | 29 | 338 | 340 | 119 | 106 |
| dense + speaker | cos | 26 | 22 | 217 | 231 | 86 | 73 |
| dense + neighbour | cos | 25 | 21 | 248 | 261 | 95 | 77 |
| dense + bm25 + speaker | cos | 21 | 29 | 342 | 346 | 120 | 110 |
| all four (CALM) | cos | 22 | 36 | 375 | 379 | 131 | 111 |
| dense | dot | 25 | 23 | 266 | 274 | 108 | 101 |
| dense + bm25 | dot | 20 | 33 | 365 | 373 | 127 | 122 |
| dense + speaker | dot | 25 | 24 | 279 | 280 | 115 | 103 |
| dense + neighbour | dot | 28 | 24 | 291 | 288 | 120 | 98 |
| dense + bm25 + speaker | dot | 20 | 33 | 363 | 374 | 129 | 123 |
| all four (CALM) | dot | 23 | 38 | 392 | 397 | 138 | 124 |

### Run-to-run variation

Number of cues whose top-5 list was identical in all three reps:

| config | main | CALM cos | CALM dot |
|---|---:|---:|---:|
| fl_vectors para | 25 / 50 | 46 / 50 | 45 / 50 |
| fl_vectors orig | 30 / 50 | 48 / 50 | 47 / 50 |
| fl_default para | 1 / 50 | 0 / 50 | – |
| fl_default orig | 2 / 50 | 1 / 50 | – |

On the held-out sets the best gold rank changed between reps for 52 of 1,071 single-evidence cues on main
(11 flipped between hit and miss), 8 with CALM cos (1 flip) and 8 with CALM dot (4 flips). Multi-evidence:
18 (5 flips), 1 (0) and 5 (1) of 409. For CALM, the exact-vector diagnostic above removes all of this
variation. The source of main's variation was not isolated. fl_default is on the pre-CALM path on both builds
and stores no vectors, yet its lists differ almost entirely between runs. main's fl_default orig gave
17 / 13 / 14 for that reason.

### Write, sleep and disk

Each fl_vectors run writes the same 5,882 turns and sleeps the same 10 stores, whatever the cue set, so the
12 fl_vectors runs per side (M1 paraphrased and original, held-out single and multi) can be pooled:

| side | runs | write p50 ms, median (min to max) | sleep p50 ms, median (min to max) |
|---|---:|---|---|
| main | 12 | 2.5925 (2.533 to 3.019) | 22.2245 (20.636 to 27.939) |
| CALM cos | 12 | 2.5995 (2.554 to 3.02) | 22.411 (20.975 to 23.671) |
| CALM dot | 12 | 2.616 (2.527 to 2.879) | 22.3795 (20.172 to 23.735) |
| fl_default main | 6 | 1.9775 (1.937 to 2.008) | 16.2155 (15.643 to 16.852) |
| fl_default this branch | 6 | 1.9665 (1.947 to 1.99) | 16.185 (15.223 to 17.302) |

- The per-config sleep medians in the summary move in both directions (fl_vectors para +1.377 ms, orig
  −0.315 ms; fl_default para −0.635 ms, orig +0.886 ms). Pooled, CALM cos is +0.1865 ms and CALM dot +0.155 ms over main; fl_default is −0.0305 ms.
- Disk is within the spread of main's own reps; main's 10 fl_vectors para stores varied by 17,939 bytes
  (8,809,514 to 8,827,453).

### conv-26 store by file

Built twice per build and system with the harness flow (one `experience()` per turn, `sleep()`, close):

| file | fl_vectors main r1 / r2 | fl_vectors this branch r1 / r2 | fl_default main r1 / r2 | fl_default this branch r1 / r2 |
|---|---|---|---|---|
| `generations/gen-…1/brain.flp` | 421,782 / 418,560 | 421,670 / 420,824 | 64,439 / 65,447 | 65,123 / 65,317 |
| `recall_index.sqlite` | 249,856 / 249,856 | 249,856 / 249,856 | 249,856 / 249,856 | 249,856 / 249,856 |
| `generations/gen-…1/manifest.json` | 687 / 687 | 687 / 687 | 686 / 686 | 686 / 686 |
| `CURRENT` | 25 / 25 | 25 / 25 | 25 / 25 | 25 / 25 |
| total | 672,350 / 669,128 | 672,238 / 671,392 | 315,006 / 316,014 | 315,690 / 315,884 |

- The pack gains one section, `hip.speaker`, for the 419 turns: 59 bytes deflated (439 raw), plus its
  directory entry.
- Every other section that differs between the two builds also differs between two runs of the same build.
  These are the graph sections and a few semantic and cortex ones; `graph.ends` alone varied by 3,041 bytes
  between main's two fl_vectors runs.
- The manifest has the same size because the settings are only written once set.

### Text-only recall and `legacy` mode

These 18 runs came after the runs above, serial and interleaved (main first in reps 1 and 3, last in rep 2),
between 15:52 and 15:57. The 1-minute load average at run start was 2.07 to 5.94 (median 3.02). The JSON has
them under `extra_checks`, and the raw output is in the same directory.

**Text-only recall** (`fl_default`, no vectors, so both builds take the pre-CALM path) on the 1,071
single-evidence held-out cues, for 1,071 recall samples per run instead of 50:

| side | hit@5 /1,071 reps | ho_dev /529 | ho_test /542 | recall p50 ms reps | recall p95 ms reps | write p50 ms | sleep p50 ms |
|---|---|---|---|---|---|---|---|
| main | 524 / 520 / 523 | 256 / 255 / 258 | 268 / 265 / 265 | 2.511 / 2.458 / 2.484 | 3.765 / 3.722 / 3.654 | 1.982 | 16.335 |
| this branch (text-only recall: pre-CALM path) | 510 / 519 / 526 | 252 / 257 / 259 | 258 / 262 / 267 | 2.463 / 2.545 / 2.502 | 3.707 / 3.829 / 3.793 | 1.995 | 15.822 |

- Recall p50 medians are 2.484 ms (main) and 2.502 ms; p95 medians are 3.722 and 3.793 ms. The per-rep ranges
  overlap. The M1 fl_default p95 in the summary (2.871 → 3.176 and 3.454 → 3.786 ms) is the third-slowest of
  50 recalls.
- hit@5 differs between runs of either build (main 520 to 524), as fl_default does on M1.

**`recall_mode = "legacy"`** (`FLUCTLIGHT_RECALL_MODE=legacy`) on this branch against main, M1 fl_vectors:

| cues | side | hit@5 reps | recall p50 ms reps | recall p95 ms reps | write p50 ms | sleep p50 ms |
|---|---|---|---|---|---|---|
| para | main | 23 / 23 / 24 | 3.057 / 3.151 / 3.218 | 4.514 / 4.805 / 5.223 | 2.580 | 22.716 |
| para | this branch, FLUCTLIGHT_RECALL_MODE=legacy | 23 / 23 / 24 | 3.038 / 3.065 / 3.108 | 4.453 / 4.679 / 4.767 | 2.576 | 21.973 |
| orig | main | 22 / 22 / 22 | 4.198 / 4.220 / 4.256 | 7.301 / 5.809 / 5.931 | 2.575 | 21.531 |
| orig | this branch, FLUCTLIGHT_RECALL_MODE=legacy | 23 / 22 / 22 | 3.977 / 4.145 / 4.181 | 5.545 / 6.002 / 6.243 | 2.569 | 21.292 |

- hit@5 is the same as main's on the paraphrased cues in every rep (23 / 23 / 24), and within one cue on the
  original questions (23 / 22 / 22 vs 22 / 22 / 22).
- Recall p50 is at or below main's in every rep. p95 is lower in 4 of the 6 rep pairs.

## Caveats

- **Paraphrased cues lost two hits** with the default cosine metric (24 → 22); dot (23, not the default) is also
  below main. The BM25 lane causes it (lane ablation above).
- **Dev versus test.** The run that designed CALM chose the weights on the held-out dev split only: its
  questions as asked, and a variant with every word that shares a content stem with the gold turn deleted.
  ho_test and `cues_v1.json` were not used to choose anything.
- **Neighbours in the harness span the whole conversation.** The harness writes every turn of a store with
  the default context, so each store is one stream and a session's last turn neighbours the next session's
  first. The offline reference with neighbours limited to LoCoMo sessions gives ho_test 381 (cosine) and 403
  (dot) instead of 379 and 397. That is a numpy evaluation, not an engine run; the JSON has its rows. An
  application that writes each session under its own `context` gets session-bounded neighbours.
- **No other system was run here.** The 2026-12-12 head-to-head of the 0.5.24 release against Mem0 OSS on the
  same harness and cues is in `m1_h2h_mem0_2026-12-12.md`. Mem0 was not re-run against this branch.
- **Store size.** Recall latency was measured on stores of 369 to 689 engrams. Above 16,384 engrams CALM scores
  a candidate set instead of every engram; that regime was not measured.
- The CALM index (BM25 postings, speaker names, neighbour links) lives in memory. It is built on the first CALM
  recall or the first vector write while CALM is enabled. Its memory use was not measured.
