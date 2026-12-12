# Step 1 storage + speed: before/after (2026-12-12)

Raw numbers: `step1_storage_speed_2026-12-12.json` (same directory).

## Setup

- Hardware: 8 vCPU Intel(R) Xeon(R) Processor (1 thread/core), 15 GiB RAM, Linux 6.12.115+; shared VM with an unrelated process using ~70% of one core (load avg ~2.1-2.5) during all runs.
- Python 3.13.5, rustc 1.100.1 stable. Each side is built with `maturin develop --release` into its own venv.
- Before: `08c15b7f` (main). After: `c56b2ecf` (perf/step1-storage-speed).
- M1 head-to-head harness: `h2h_mem0.py` from the M1 worktree, `cues_v1.json`, MPNet vector cache, LoCoMo-10. There are 10 stores and 5,882 writes per run, with 50 cues per cue set.
  `M1_THREADS=4 python h2h_mem0.py --locomo locomo10.json --vec-cache emb_mpnet.npz --raw-dir R --system {fl_default|fl_vectors} --rep {1,2,3} [--original]`
- Runs were serial and interleaved: before then after, for each (rep, system, cue set).
- write = one `experience()` per turn. recall = `activate(limit=5)` after `sleep()`. disk = bytes of the store directories after `sleep()` and close (`del b`), summed over the 10 stores. hit@5 is out of 50.
- `fl_default` hit@5 varies from run to run on both builds, because each store gets a random life_id. The frozen 0.5.24 reference reports 13/13/13 (orig) and 0/0/1 (para).

## M1 results (mean of 3 reps; per-rep values in rep order)

| system | cues | metric | before mean | before reps | after mean | after reps |
|---|---|---|---:|---|---:|---|
| fl_default | para | write_p50 | 2.042 | 2.088 / 1.993 / 2.046 | 2.077 | 2.073 / 2.057 / 2.100 |
| fl_default | para | write_p95 | 3.617 | 3.726 / 3.525 / 3.600 | 3.673 | 3.692 / 3.602 / 3.724 |
| fl_default | para | recall_p50 | 1.424 | 1.374 / 1.455 / 1.443 | 1.497 | 1.561 / 1.483 / 1.446 |
| fl_default | para | recall_p95 | 2.971 | 2.807 / 2.795 / 3.310 | 2.927 | 3.341 / 2.633 / 2.808 |
| fl_default | para | disk_bytes | 37,135,664 | 37,185,709 / 37,113,377 / 37,107,905 | 34,852,691 | 34,897,191 / 34,829,039 / 34,831,843 |
| fl_default | para | hit_at_5 | 0 | 0 / 0 / 0 | 0 | 0 / 0 / 0 |
| fl_default | orig | write_p50 | 2.047 | 2.044 / 2.047 / 2.050 | 2.082 | 2.050 / 2.106 / 2.090 |
| fl_default | orig | write_p95 | 3.608 | 3.602 / 3.616 / 3.607 | 3.670 | 3.657 / 3.695 / 3.658 |
| fl_default | orig | recall_p50 | 2.531 | 2.446 / 2.662 / 2.484 | 2.430 | 2.374 / 2.476 / 2.439 |
| fl_default | orig | recall_p95 | 3.801 | 3.892 / 4.174 / 3.338 | 3.742 | 3.423 / 4.150 / 3.654 |
| fl_default | orig | disk_bytes | 37,060,106 | 36,997,537 / 36,966,901 / 37,215,881 | 34,859,124 | 34,800,191 / 34,939,971 / 34,837,211 |
| fl_default | orig | hit_at_5 | 13.333 | 13 / 15 / 12 | 15.333 | 15 / 14 / 17 |
| fl_vectors | para | write_p50 | 6.693 | 6.653 / 6.718 / 6.708 | 2.699 | 2.733 / 2.690 / 2.675 |
| fl_vectors | para | write_p95 | 8.645 | 8.639 / 8.600 / 8.695 | 4.360 | 4.391 / 4.349 / 4.340 |
| fl_vectors | para | recall_p50 | 6.939 | 6.942 / 6.787 / 7.089 | 3.236 | 3.207 / 3.423 / 3.077 |
| fl_vectors | para | recall_p95 | 8.397 | 8.546 / 7.939 / 8.705 | 4.862 | 4.804 / 4.918 / 4.864 |
| fl_vectors | para | disk_bytes | 83,655,394 | 83,326,853 / 83,553,297 / 84,086,033 | 60,139,704 | 60,103,775 / 60,071,359 / 60,243,979 |
| fl_vectors | para | hit_at_5 | 23.667 | 24 / 24 / 23 | 24 | 24 / 24 / 24 |
| fl_vectors | orig | write_p50 | 6.661 | 6.644 / 6.683 / 6.656 | 2.667 | 2.636 / 2.656 / 2.710 |
| fl_vectors | orig | write_p95 | 8.704 | 8.682 / 8.721 / 8.709 | 4.343 | 4.295 / 4.393 / 4.341 |
| fl_vectors | orig | recall_p50 | 7.859 | 7.794 / 7.953 / 7.830 | 4.261 | 4.214 / 4.259 / 4.310 |
| fl_vectors | orig | recall_p95 | 9.929 | 9.987 / 9.792 / 10.009 | 6.227 | 5.959 / 6.700 / 6.021 |
| fl_vectors | orig | disk_bytes | 83,257,525 | 83,130,421 / 83,236,977 / 83,405,177 | 60,152,138 | 60,044,415 / 60,171,363 / 60,240,635 |
| fl_vectors | orig | hit_at_5 | 22 | 22 / 22 / 22 | 23 | 22 / 24 / 23 |

## Text-only benchmarks (no vectors)

`write_throughput_bench.py --dataset locomo --max-writes 5882`: per-write ms over 5 runs per side, interleaved.

| side | median (runs 1-5) | p95 (runs 1-5) |
|---|---|---|
| before | 3.189 / 3.262 / 3.209 / 3.187 / 3.181 | 4.505 / 4.801 / 4.571 / 4.522 / 4.593 |
| after | 3.341 / 3.432 / 3.239 / 3.260 / 3.267 | 4.974 / 5.241 / 4.707 / 4.732 / 4.858 |

`recall_latency_bench.py --dataset locomo` (before / after, ms):

| store size | write median | recall median | recall p95 |
|---|---|---|---|
| 1000 | 3.278 / 3.371 | 2.629 / 2.597 | 3.782 / 4.106 |
| 5500 | 3.55 / 3.598 | 4.176 / 4.272 | 6.211 / 6.243 |
| 10000 | 3.184 / 3.148 | 5.682 / 5.707 | 9.196 / 8.98 |

On text-only writes the branch is 0.03 to 0.17 ms slower at the median in the Python harness. The Rust stage profile of the same text-only path (3,000 writes, agent-unified env) shows no slower stage: 1.852 ms total before and 1.832 ms after. The cause of the Python-level gap is not identified.

## Determinism check

`brain_write_fingerprint` (fixed life_id, 5,882 LoCoMo turns, no vectors) gives identical engram, synapse and recall SHA-256 on both builds: engrams 5877, synapses 87846, recall `4e4a33ba1bde4d42…`. The text-only hashes in `write_throughput_bench.py` differ from run to run even on the same build (random life_id, time-based compaction), so they are not comparable across builds.

## Ablation for C (cue EC projection)

fl_vectors, 10 stores, 50 paraphrase + 50 original cues, with the injection on and off in the same store: 100/100 recalls returned identical ranked ids and scores. hit@5 was para 24 → 24 and orig 23 → 23.
