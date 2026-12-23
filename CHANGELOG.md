# Changelog

All notable changes to this project are documented here.

Format based on [Keep a Changelog](https://keepachangelog.com/en/1.1.0/).  
Versioning follows [Semantic Versioning](https://semver.org/) where practical.

**Also see:** [GitHub Releases](https://github.com/voxmastery/FluctlightDB/releases) (binaries, Docker, release notes).

---

## [Unreleased]

---

## [0.5.25] - 2026-12-23

Ships the unreleased engine work below, plus the packaging and supply-chain
changes needed for the next PyPI upload. `fluctlightdb` and `fluctlightdb-native`
are 0.5.25. `crewai-fluctlightdb` is 0.1.2.

### Packaging

- **`fluctlightdb-native` 0.5.25** publishes author (`Ganesh S`) and project URLs
  (Homepage, Documentation, Repository, Source, Issues). Published 0.5.24 had
  neither.
- **`fluctlightdb` 0.5.25** `[native]` extra requires `fluctlightdb-native>=0.5.25`,
  so `pip install "fluctlightdb[native]"` pulls the native wheel that carries
  that metadata.
- **`crewai-fluctlightdb` 0.1.2** requires `crewai>=1.15.0,<2` and
  `fluctlightdb[native]>=0.5.25`. Published 0.1.1 still requires
  `crewai>=1.15.51`.
- PyPI publish workflows use GitHub OIDC Trusted Publishing and
  `attestations: true`. They run in the GitHub environment `pypi`. See
  `docs/PUBLISHING.md`.
- **`Publish to PyPI` uploads `fluctlightdb-native` before `fluctlightdb`**, so
  the SDK `[native]` extra is installable as soon as the SDK appears on PyPI.

### Added

- **CALM ranking for recalls with a cue vector (new default).** `activate(cue, semantic_vector=q)` scores each engram as z-scored vector similarity + a gated BM25 lane (k1 1.2, b 0.75) + a speaker boost (the engram starts with `Name:` and the cue names that speaker) + 0.3 × the better score of the previous and next engram in the same stream (agent, tenant, context). Text-only recalls, `recall_mode="legacy"` and IR mode (`connect_index()`, `connect_chorus()`) keep the previous ranking. Before/after on the M1 harness and on 1,480 held-out LoCoMo questions (3 interleaved reps, medians, main → this build) is in `benchmarks/results/retrieval_calm_2026-12-13.{json,md}`:
  - fl_vectors hit@5 on the original questions: 23 → 36 (38 with `dot`). On the paraphrased cues it is a loss: 24 → 22 (23 with `dot`). Those cues share no content word with their gold turn, and the BM25 lane lifts other turns.
  - Held-out test split, which was not used to choose the weights: 298 → 379 of 542 single-evidence questions (396 with `dot`), and 91 → 111 of 201 multi-evidence questions (124 with `dot`).
  - Recall p50 with vectors: 3.193 → 0.268 ms (paraphrased), 4.191 → 0.285 ms (original) and 4.085 → 0.246 ms (held-out), on stores of 369 to 689 engrams. Write p50, sleep p50 and disk stay within the run-to-run spread.
- **`embedding_metric`** (`cosine` default, `dot`) and **`recall_mode`** (`calm` default, `legacy`) store settings. Set them with `FluctlightBrain.set_embedding_metric()` / `set_recall_mode()`, the `embedding_metric=` / `recall_mode=` arguments of every `connect_*`, or the `FLUCTLIGHT_EMBEDDING_METRIC` / `FLUCTLIGHT_RECALL_MODE` environment defaults. Once set, a store keeps them in `manifest.json` and they win over the environment.
- FLCT5 packs carry an optional `hip.speaker` section with each engram's parsed speaker (59 bytes for conv-26's 419 turns). Older builds open these packs, and their next checkpoint drops the section and the settings (`docs/STORAGE_FORMAT.md`).
- `benchmarks/paraphrase/heldout_cues.py` builds the held-out cue sets and scores multi-evidence runs.

### Performance

- **FLCT5 single-file pack and text-only recall sidecar (step 2).** Before/after on the M1 harness (3 interleaved reps, median) is in `benchmarks/results/step2_flp_v5_2026-12-13.{json,md}`. In the latest interleaved run the 10 fl_vectors stores went from 116,608,456 to 8,830,151 bytes and conv-26 from 8,630,004 to 672,191 bytes (paraphrase cues). hit@5 medians, this build vs main: 24 vs 24 (fl_vectors paraphrase), 22 vs 23 (fl_vectors original), 0 vs 0 and 13 vs 14 (fl_default); the same build varies by one to three cues between runs. Recall p95 is higher on three of the four configs, and the results file reports every miss.
  - New checkpoints are format version 5, one CRC-framed `brain.flp` pack per generation (`docs/STORAGE_FORMAT.md`). v4 stores open unchanged and are written as v5 at their next checkpoint. `FLUCTLIGHT_WRITE_FORMAT=4` writes v4 for a rollback.
  - `recall_index.sqlite` holds FTS5 rows only. Its `engram_vec` table (a second f32 copy of every vector) and the HNSW graph built from it are removed. The semantic lane ranks the in-memory vector slab, using the sign-sketch shortlist for large slabs. An older sidecar's `engram_vec` is dropped on open. A missing, stale or duplicated sidecar is rebuilt from the brain on open; before, a missing sidecar was reopened empty. `FLUCTLIGHT_EXACT_VECTOR_SCAN_MAX` no longer exists.
  - `sleep()` writes the pack in about main's time. Median per-store p50 against main in the same interleaved run: 23.134 vs 24.419 ms (fl_vectors paraphrase), 25.393 vs 25.238 ms (fl_vectors original), 15.383 vs 16.438 ms and 16.270 vs 16.759 ms (fl_default). The first version of the pack took 86.248 ms (fl_vectors) and 55.967 ms (fl_default). The checkpoint checks each engram once, on up to 4 threads (`FLUCTLIGHT_PACK_THREADS`), deflates sections in parallel at level 4 instead of 6, and uses a table-driven CRC-32. Packs are about 0.5% larger (conv-26 fl_vectors 672,191 vs 668,898 bytes); existing packs open unchanged.

- **Storage + write/recall speed (step 1).** Measured before/after on the M1 head-to-head harness in `benchmarks/results/step1_storage_speed_2026-12-12.{json,md}`. The v4 segment format is kept, and v4 stores written by earlier builds load unchanged. `tests/legacy_v4_fixture.rs` checks a store written by 08c15b7f.
  - Each engram vector is stored once on disk. `semantic.seg` no longer repeats the vectors that `hippocampus.seg` already holds; they are rebuilt from the hippocampus on load. `graph.seg` no longer stores the derived `(from, to)` synapse pair index, which is rebuilt on open. New manifest flags (`semantic_vectors_in_hippocampus`, `graph_omits_pair_index`) pick the layout, so older checkpoints are read through their original shapes. Earlier builds reject a store checkpointed by this build (`unexpected end of file`); there is no downgrade path.
  - New neuron codec **FLCT2** for new brains. Its EC semantic projection uses allocation-free splitmix64 hashing instead of 12,288 String-hashing calls per vector write and recall. All other neuron ids are identical to FLCT1. Existing FLCT1 brains keep FLCT1 bit for bit and are not re-keyed.
  - Vector recall no longer projects the cue vector with a fresh random seed. Those neurons could never match a stored one. In an ablation on the M1 harness (fl_vectors, 50 paraphrase + 50 original cues), all 100 recalls returned identical ids and scores with and without the projection.
  - WAL Experience records encode the vector as `"vec1:f32le:" + base64`, which is bit-exact, instead of a JSON decimal array. Replay still reads the old array form, and an unknown tag is rejected.
  - Exact vector scan: engram vectors live in one contiguous slab with precomputed norms and a 16-lane dot kernel on stable Rust with no `unsafe`.
  - Sidecar index: the HNSW graph is built on first semantic search, not maintained on every write. The FTS, mirror and vector rows are written in one transaction.

### Changed

- Public LoCoMo copy reports 96.8% mean per-question evidence recall at k=150 (72.6% at k=5), maintainer-reported. `benchmarks/results/paper-2026-07-10.json` is superseded by `paper-2026-07-09.json`. Citations link to https://arxiv.org/abs/2608.12365v2. Pooled span recall is 2627/2823 = 93.1%, separate from that mean. CI rejects a 99.0%, 0.99, or 98.1% LoCoMo headline unless the line or JSON object is marked withdrawn, retracted, or superseded.

### Removed

- Root README no longer mentions the Codex Community Hackathon. The writeup remains in `HACKATHON.md`.

### Security

- **`rustls` 0.23.46 and `rustls-webpki` 0.103.16.** Clears RUSTSEC-2026-0346, RUSTSEC-2026-0347, RUSTSEC-2026-0348, RUSTSEC-2026-0349, and RUSTSEC-2026-0382.
- **`tokio` 1.53.3.** Clears RUSTSEC-2026-0386 (`AsyncFd` I/O safety).

---

## [0.5.24] - 2026-12-11

Carries every change listed under 0.5.23: the 0.5.23 tag was pushed, but its release build failed and it was never published to PyPI.

### Fixed

- Docker builder image bumped to Rust 1.89 (rust:1.89-bookworm); rusqlite 0.41.1 requires rustc 1.89.0, so the 0.5.23 Docker image build failed on 1.88.

---

## [0.5.23] - 2026-12-11

### Added

- MCP registry listing (server.json, mcp-name marker in the PyPI README, fluctlightdb mcp console command, MCP Docker image, publish runbook) and a CrewAI storage backend (integrations/crewai-fluctlightdb).
- D1/D2 differentiator checks: offline operation with no network calls and no model loaded, and sleep()/provenance audit tests (benchmarks only).

### Changed

- Recall latency on the activate() path: LoCoMo 5.5k median 51.1 ms to 3.43 ms, LongMemEval-S 5k 199.4 ms to 11.19 ms; accuracy within run-to-run drift (benchmarks/results).
- Write throughput is flat with store size: LoCoMo 5,882 turns 15.25 ms to 3.23 ms median per write; LongMemEval-S 10k now completes (the hot-path O(n^2) compaction merge that stalled near 9.6k writes is replaced by an exact candidate index). Stored content and ordered recall verified identical before and after.
- With a cue vector, activate() uses an exact cosine candidate lane (up to 50k vectors) and a cosine-dominant blend, and the activation cache is keyed on the cue vector. Frozen 50-cue paraphrase set, hit@5 with the same mpnet vectors: 0/50 to 24/50 (benchmarks/results/m1_paraphrase_fix_2026-12-11.md). The default path without vectors is unchanged (0/50 on paraphrases).

### Fixed

- FTS rowid mirror is rebuilt on open when (rowid, engram_id) pairs differ, not only when count/sum/max differ.
- CI: py3.9 wheel-smoke pinned to ubuntu-24.04; dependency audit cleared (rusqlite/libsqlite3-sys, serde_json).

---

## [0.5.22] - 2026-09-30

### Added

- **FlyWire connectome import.** `fluctlight import-connectome` ingests the FlyWire FAFB v783
  whole-brain connectome (139k neurons, 2.7M connections) as the substrate graph. Metadata lives
  in a new additive `connectome` segment — no `format_version` change; brains without it are
  unaffected. GABA/glutamate edges are imported with negative weights, honoured by a sign-aware
  spread, and frozen from plasticity. Cue tokens project onto Kenyon cells (fanout 7), so text
  recall runs through fly circuitry. `POST /api/v1/connectome` reports the summary.
  Brains carrying a connectome bypass the activation cache in v1.
  Spec: `docs/superpowers/specs/2026-09-17-flywire-connectome-import-design.md`.
- **Weight-preserving codec migration.** `fluctlight-rekey <brain-path>` (serve stopped) derives
  the old→new neuron id map from the seed families those ids are functions of and rewrites ids
  in place across the hippocampus, graph, cortex, and recent-separation window, so learned
  synapse weights stay put. Unmappable remnants are counted and left in place. A drifted brain
  falls back to the drain path.
- **`fluctlight-dumpgraph`.** Reads `graph.seg` and `hippocampus.seg` through the segment reader
  without opening the brain, so it takes no store lock. Synapses are a flat
  `[u64 from | u64 to | f32 weight]` buffer; engrams are JSONL.
- **Attention schema, predictive loop, global workspace, and worldview.** Persisted as additive
  segments (`attention_schema`, `predictive_loop`, `worldview`, `global_workspace`). Existing
  brains open with those segments defaulted, and `activate` is unchanged. The predictive loop
  runs only on explicit `POST /api/v1/tick`, and only when `predictive_loop.enabled`.

### Changed

- **V3 default brain filename is now `brain.flct`** (renamed from a
  deployment-specific name).
  Only affects the legacy V3 path (`FLUCTLIGHT_STORAGE=v3|file|flct`) and the
  `migrate-v4 --from` default. Existing V3 files are not renamed — pass
  `--path` / `--from`, or set `FLUCTLIGHT_BRAIN_PATH`, to point at a legacy file.
- Ops scripts and docs no longer assume a deployment-specific tenant or host
  paths. `scripts/resolve-brain.sh` now resolves `FLUCTLIGHT_BRAIN_PATH` →
  `FLUCTLIGHT_PRIMARY_BRAIN` → the `default` tenant.
- `scripts/longmemeval-notify.sh` reads `TELEGRAM_BOT_TOKEN` / `TELEGRAM_CHAT_ID`
  from the environment instead of importing an external agent module.
- **README no longer leads with the Codex hackathon.** The demo thumbnail, Remotion source,
  voiceover, and `scripts/demo_codex_swarm.py` live in `HACKATHON.md`. The README keeps a
  one-line pointer under the badges.
- **Docker Rust 1.88 pin is documented.** The image stays on `rust:1.88-bookworm`, the lockfile
  minimum (`time` 0.3.55, `home` 0.5.12). `docs/DOCKER.md` now says an older official `rust`
  image fails to compile. CI still builds with current stable.
- Paper site (`papers/public`) and the Hugging Face dataset `hub/dataset/results.json` publish
  the honest **96.8%** raw evidence recall and no longer show the retracted **99.0%** LoCoMo
  figure. `CITATION.cff` and `papers/arxiv-v1/ARXIV_REPLACE.md` record arXiv:2608.12365; the
  live arXiv abstract is still v1 and a replacement is documented, not submitted.

### Removed

- **Cursor integration and Cursor-API benchmark backend.** This repository no longer
  ships `.cursor/` (MCP config, hooks, rules) or a `cursor` agent spoke, its handoff
  log starts empty, and the LongMemEval e2e runner drops `--llm-backend cursor`
  (`benchmarks/cursor_api.py`, `scripts/run-longmemeval-e2e-cursor.sh`); the Colab
  notebook's e2e path now uses the runner's default Gemini backend. The `fluctlightdb`
  Python SDK's Cursor scaffolding is unchanged.
- `.githooks/prepare-commit-msg` also strips `Co-Authored-By:` and `Claude-Session:`
  trailers; enable with `scripts/setup-git-hooks.sh`.
- `scripts/ground-wallet-truth.py` — agent-wallet integration specific to one
  deployment, unreferenced by the rest of the repo.

### Fixed

- **LlamaIndex memory constructs on current `llama-index-core`.** `FluctlightLlamaMemory`
  implements `BaseMemory.from_defaults` and still accepts the positional `brain` constructor.
  Stored turns include a `session:{id}` token so episodic recall can find them, and chat
  history returns that session's messages.
- **LangChain extra stays on the `BaseMemory` API.** `fluctlightdb[langchain]` pins
  `langchain-core>=0.2.0,<1.0.0`. When `langchain_core.memory` is absent, the adapter imports
  `BaseMemory` from `langchain_classic.base_memory`. Chat history stores the session cue in
  the recalled text and returns that session's messages.
- **MCP `memory_remember` checkpoints.** After `turn_end(flush=True)` it calls `checkpoint()`,
  so `memory_recall` on a later connection sees the stored item.
- **MCP extra stays on FastMCP.** `fluctlightdb[mcp]` pins `mcp>=1.0,<2`. mcp 2.x dropped
  `mcp.server.fastmcp.FastMCP`, so `python -m fluctlightdb.mcp_server` exited on import.
  The 1.x pin keeps that import and registers the eleven memory tools.
- **`rustls` 0.23.45.** The lockfile moves off 0.23.43, which is affected by
  RUSTSEC-2026-0285 (TLS 1.3 handshake messages accepted across encryption-level boundaries).

### Security

- **RUSTSEC-2026-0235 (`rkyv` 0.7)** is recorded as an accepted transitive risk in
  `.cargo/audit.toml` and `deny.toml`. It arrives only through the off-by-default
  `distributed` feature (`openraft` → `byte-unit` → `rust_decimal`).

---

## [0.5.21] - 2026-09-03

Also carries the codex swarm memory merge (durable swarm transactions in the WAL, swarm
coordinator HTTP API under `/api/v1/swarm/*`, swarm error mapping) — merged after the 0.5.20
artifacts were cut.

### Fixed

- **Codec migration could permanently strand recall (release-blocking for legacy brains).**
  `derive::drain` flipped `life.neuron_codec` to FLCT1 after *any* successful re-key batch
  instead of after the queue emptied. Cues are derived under the recorded codec, so a partial
  drain plus a checkpoint (a graceful shutdown checkpoints) persisted "current codec, no
  drift" — the next load rebuilt no queue and every engram still keyed under the legacy codec
  became silently unreachable. Reproduced on a 12,917-engram production copy under the 0.5.20
  release binary: one write drained 4, restart, recall dropped from 5/5 hits to 0 (active
  neurons 2800 → 22). The flip now waits for an empty queue, and an engram written while
  migration is in flight is queued for re-key so the flip cannot strand it either.
  **Do not migrate a pre-FLCT1 brain onto 0.5.20; use a build with this fix.** Regression
  tests: `partial_drain_must_not_flip_codec_and_reload_requeues`,
  `engram_written_mid_migration_is_not_stranded`.

---

## [0.5.20] - 2026-09-03

> **Version note.** 0.5.11–0.5.19 were never published to PyPI or tagged. 0.5.14–0.5.18 were
> local serve builds; 0.5.19 (and a staged 0.5.20 binary) were production deploy builds cut from
> an out-of-tree lineage during the July serve outage, carrying fixes main did not have. This
> release merges that lineage back into main and supersedes all of them.

### Production serve fixes (July outage, ported from the 0.5.19 deploy lineage)

- **CAB tenant self-lock.** An authed request could resolve its tenant to the same brain
  directory the server already holds the exclusive flock on; `get_brain` re-opened it and
  busy-spun against our own lock for up to 120s — while holding the pool write lock, wedging
  every tenant. `get_brain` now reuses the already-open brain for the same path.
- **`refresh_if_stale` no longer re-opens on mtime drift.** Serve holds the exclusive store
  lock, so in-memory state is authoritative; the re-open self-deadlocked the pool the same way.
- **Legacy Cortex segment reader** (`legacy_cortex`). Brains checkpointed before the
  schemas/eligibility fields hit a bincode EOF and refused to load; the fallback mirrors
  `legacy_hippocampus`: current layout first, then pre-schemas, then facts-only.
- **Hot-path compaction is rate-limited** (default 1 per 600s; `FLUCTLIGHT_HOTPATH_COMPACT=0`
  disables). `experience()` previously ran a full compact whenever synapse pressure ≥ 0.7,
  which on a degraded graph held the write lock for minutes per write.

### Graph scalability (from the production 64.8M-synapse post-mortem)

- **Local plasticity.** `co_activate` and `stdp_sequential` walk indexed adjacency —
  O(active edges) instead of sweeping every synapse.
- **Synaptic competition.** Per-neuron out-degree cap (`FLUCTLIGHT_MAX_OUT_DEGREE`, default
  256) with weakest-sibling eviction; total synapses are bounded at neurons × cap by
  construction, so the production graph explosion cannot recur.
- **Sleep homeostatic downscaling** (SHY). Each sleep multiplies every synapse not replayed
  tonight by `FLUCTLIGHT_SLEEP_DOWNSCALE` (default 0.98), so never-reinforced edges decay
  through the prune threshold instead of saturating at the 1.0 clamp.

### Serve: async rewrite (adopted from the deploy lineage)

- The HTTP server is now axum/tower end to end: absolute request timeouts
  (`FLUCTLIGHT_REQUEST_TIMEOUT_MS`, default 30s), load-shedding dispatch gate
  (`FLUCTLIGHT_MAX_CONNECTIONS` permits, instant 503 instead of queueing), request ids on
  every response, hyper's strict HTTP parsing (duplicate/conflicting framing headers are
  rejected), byte-accurate body framing, `/live` + `/ready` endpoints, and graceful
  shutdown that drains in-flight requests. The old hand-rolled blocking TCP loop is gone.
- `FLUCTLIGHT_TENANT_ROOT` overrides the default tenant root (`$HOME/.fluctlight`) —
  needed for test isolation and useful for ops.
- **WAL torn-tail hardening.** A kill -9 mid-append leaves the active segment without a
  trailing newline; the next `wal::append` used to write onto that line, merging the torn
  bytes into the new record — a tolerated torn tail became unrecoverable interior
  corruption on the following replay. Appends now write a separator first, and replay
  truncates an unparseable torn tail from disk once it has been skipped. Found by the
  jepsen chaos suite (`chaos_property_rounds_checkpoint_wal_tear_and_reopen`).

### Added

- **Distributed control plane** behind the `distributed` Cargo feature: openraft-based
  control service, placement, quorum replication, linearizability checker; three-node
  cluster, placement-routing and tenant-replication test suites. Experimental — see
  `docs/STABILITY.md`.
- **cortex-sim** deterministic simulation runtime (clock/fs/net/rng) behind the
  `cortex-sim` feature, plus checkpoint fault-injection and async-serve-boundary tests.
- **CLS lookup-ceiling proofs** (held-out slot composition, adversarial audit) with frozen
  benchmark JSONs; BM25 and LongMemEval preference baselines.
- Maintenance binaries: `graphprune` (histogram / prune-below / top-N), `segprobe`,
  `stageprobe`.
- `docs/THREAT_MODEL.md`, phase-5 production runbook, release/load gates, rerank-server
  sidecar.

### Fixed

- **`semantic_top_k` returned the k *worst* candidates.** `BinaryHeap` is a max-heap, so `peek()` yields the largest element; the eviction branch bound it as `min` and popped it, discarding the best candidate on every improvement. Survivors were then sorted by `id.to_string()`, throwing away the ranking. `hybrid_candidates` compounded it by truncating a `HashSet` in hash order — and with seed limits reaching 512 against a cap of 128, that overflow is the normal case. Candidate selection is now rank-ordered end to end. Affects the in-memory index backend (path-less brains); the SQLite sidecar path uses HNSW and was unaffected.
- **HTTP intake corrupted non-ASCII bodies.** `read_http_request` called `String::from_utf8_lossy` on each socket chunk independently, so a multi-byte character spanning a read boundary became replacement characters — silent corruption on the primary ingest path. Framing is now done on bytes and the body decoded once. **Invalid UTF-8 now returns 400** instead of being stored as characters the client never sent.
- **HTTP header names are matched case-insensitively** per RFC 9110 (HTTP/2 requires lowercase). A lowercase `authorization:` was previously dropped — silently downgrading the caller to the default tenant — and a lowercase `content-length:` truncated the body.
- **`agent` and `governance` were dropped on every restart.** `save_v4_dir` wrote 14 segments while `FluctlightBrain` has 17 persistable fields, so unflushed working memory and the compliance audit log silently reset at each open while `audit_log()` kept returning 200 with an empty list. Same bug class as the muon/tau lanes. A new test asserts every segment the manifest declares is actually written.
- **`compact_brain` was under-merging.** `should_merge` scored raw `dg_neurons`, which carry up to six per-engram-unique separator neurons the dentate gyrus fabricates on encode. They can never match, so near-duplicates were capped below the 0.85 threshold. Measured on 120 near-identical engrams: **1 merge before, 7 after.**
- **The separation gate credited fabricated distinctness.** It scored candidates with `peer.separation_index.max(1.0 - jaccard)`; `separation_index` records how well the DG orthogonalised that peer *at its own encode time*, so a peer written while novel carried ~1.0 and donated it to any later near-duplicate. Both consumers now score the clean content code via `derive::content_dg`.

### Added

- **Frozen neuron codec (`FLCT1`).** `NeuronId` used `DefaultHasher`, whose algorithm std explicitly declines to guarantee across releases — yet those ids are written to disk *and* recomputed from token text at query time, so a Rust upgrade would have silently emptied recall on every stored brain. FLCT1 (FNV-1a-64 + fmix64) is pinned by golden vectors and recorded **per brain**, because `serve.rs` pools many brains across threads. The same latent bug is frozen in `semantic::hash_mix` and `shard::shard_for`.
- **Codec drift detection and repair.** Loading a brain re-checks eight known-answer probes. A mismatch means the identity function moved underneath stored data; every engram is queued for re-key, oldest first, and reported on `BrainStatus { neuron_codec, rekey_pending }`. The queue drains during ingest and sleep, or all at once via `rekey_now()`. Drain order is a correctness requirement — `separate_episode` reads a live peer window, so engram *N*'s code depends on 0..*N*-1 as they stood at encode time.
- `SeparationGateResult::best_peer` — a rejection now names the engram it collided with, so a client can repair it via `/api/v1/reconsolidate` instead of receiving an opaque 200 with a nil id.

### Changed

- **Ingest is stricter.** Near-duplicates that previously slipped the gate by inheriting a peer's prior novelty are now rejected (`gate_rejected: true`). Set `FLUCTLIGHT_SEPARATION_GATE=0` to restore the old admission behaviour.
- **`FLUCTLIGHT_CORTEX_WEIGHT` is resolved once per brain at open**, not re-parsed from the environment on every recall. Two brains opened under different settings now keep their own. The mode flags (`FLUCTLIGHT_VECTOR_FAST`, `FLUCTLIGHT_FAST_INGEST`, `FLUCTLIGHT_AGENT_FAST`) deliberately still read the environment on demand, because the SDK sets them at runtime and expects the next call to observe the change.
- `.reproduce-venv/` (11,817 files) and three prebuilt release binaries are no longer tracked; `scripts/reproduce-locomo.sh` recreates the venv from `benchmarks/requirements-reproduce.txt`. Tracked files: 12,272 → 456. Note this does **not** shrink `.git`, which keeps the blobs in history.
- `tests/generated_matrix.rs`: 250 tests that reduced to 17 distinct bodies replaced by 6 parameterized ones covering every `DevStage` and `Region`, plus budget-monotonicity and synapse-downgrade properties the originals never checked.

### Known / unchanged

- Two recall stages are **unreachable at the default neuromodulator posture** and are now pinned by tests rather than left to be discovered: the DA/NE scoring block (guarded by `da > 0.5 || ne > 0.3` against defaults of exactly 0.5 and 0.3) and CA3 Hopfield completion (guarded by `!is_encoding()` against a default ACh of 0.7 ≥ 0.6). Whether to delete, re-gate or re-tune them is an open design decision.
- Configuration is still largely process-global: ~56 `FLUCTLIGHT_*` variables remain ambient and the Python SDK still configures the engine by mutating `os.environ`.

### Migration

- **No on-disk format change.** `format_version` stays 4. A brain written before this release loads unchanged and keeps recalling correctly: it is adopted at `CODEC_LEGACY_STD`, which is the codec it was actually written with, and re-keying is queued rather than forced.
- `life.seg` gained two fields. Because **bincode is not self-describing**, `#[serde(default)]` does *not* backfill a missing trailing field — an explicit legacy reader (`life::read_life_segment`) handles the old four-field shape. Any future segment-shape change needs the same treatment.
- **One-way door:** a brain re-keyed to FLCT1 and then opened by an *older* binary will recall poorly, because that binary computes `DefaultHasher` cues against FLCT1 neurons. Nothing is corrupted, and re-upgrading re-keys it.

### Benchmarks

- **LoCoMo headline corrected to honest raw evidence recall (no expansion):** **96.8% @150 (MiniLM) / 97.0% (mpnet)**, tight-k @5=72.6%/75.1%, @10=80.0%/82.6%, @20=85.6%/87.2%, @50=91.8%/92.4% — native Rust CHORUS first-principles invented stack (salience-gated MaxSim + conjunctive surprisal + evidence-integration fusion). Bench `benchmarks/locomo_engine_maxsim.py`; frozen `benchmarks/results/locomo-invented-stack-engine-2026-07-13.json` (MiniLM), `locomo-mpnet-engine-2026-07-15.json` (mpnet). The prior **99.0%** headline (retracted) was ±3 neighbor-expansion scoring inflation (`expand_session_neighbors`), not the engine — **withdrawn**. Evidence recall ≠ QA accuracy (E2E ≈85% @k=15, retrieval-bound).

---

## [0.5.10] - 2026-07-11

### Fixed
- CI `test` flake: process-wide `test_env::EnvGuard` for all `FLUCTLIGHT_*` mutations (auth, fabric, agent, serve integration).
- Windows `pypi-wheel-smoke`: invoke `python -m pip` (Windows blocks upgrading via `pip.exe`); pip upgrade is best-effort.

---

## [0.5.9] - 2026-07-09

### Added
- **`connect_embedded()`** — production embedded entry: clears serve/auth env pollution, optional `0700` brain dir on Unix.
- **`docs/EMBEDDED.md`** — embedded-first production guide.
- WM lexical fallback in `recall_unified` when episodic lanes are empty (recall before `turn_end(flush=True)`).
- `tests/test_embedded.py` guards.

### Fixed
- Miri CI: split `wal_` and `persistence_roundtrip` test filters (invalid combined filter).

---

## [0.5.8] - 2026-07-09

### Fixed
- **`connect_agent()` quickstart broken**: fast ingest + vector-fast skipped graph/synapse wiring when `semantic_vector` was omitted — recall returned empty hits with no error. Fast vector path now requires an explicit vector; `connect_agent()` no longer sets `FLUCTLIGHT_VECTOR_FAST` by default.
- README 30-second example uses lexical cue `dark mode` (offline path) and recalls after `turn_end(flush=True)` so WM is committed.
- Doc snippets in `hub/paper/README.md`, `sdks/python/README.md`, `docs/EMBEDDINGS.md`, `docs/ONBOARDING.md` aligned to the same rules (lexical overlap + flush-before-recall for WM).
- `cargo-deny` 0.19 config + documented `bincode`/`memmap2` ignores; supply-chain CI.
- HTTP serve test shutdown/env races; soak script path argument.

### Added
- CI: `tests.test_quickstart` guards README quickstart on native wheel build.
- CI: expanded doc-snippet regression tests (paper card, SDK README, EMBEDDINGS, ONBOARDING).
- `docs/PRODUCTION.md`, `scripts/soak_brain.sh`, `docs/SOAK_RESULTS.md`.
- Adversarial auth/tenant tests; auth-reviewer GitHub issue template.

---

## [0.5.7] - 2026-07-09

### Added
- Jepsen-style chaos harness: `tests/chaos_jepsen.rs`, `scripts/jepsen-chaos.sh`, CI `chaos-jepsen`
- [docs/LEADERBOARD.md](docs/LEADERBOARD.md) — public results policy (no neutral agent-memory registry)

- Crash recovery integration tests (`tests/crash_recovery.rs`) — WAL corrupt/truncate/kill simulation
- GitHub label sync workflow (`.github/workflows/sync-labels.yml`)

### Changed
- `cargo audit` passes (warnings only: bincode, memmap2)
- Supply-chain CI no longer `continue-on-error`

---

## [0.5.6] - 2026-07-09

### Added
- Linux **arm64** (`manylinux_2_34_aarch64`) and Windows **arm64** (`win_arm64`) native abi3 wheels on PyPI

### Changed
- CI `pypi-wheel-smoke` covers `ubuntu-24.04-arm` and `windows-11-arm`

---

## [0.5.5] - 2026-07-09

### Fixed
- Multi-platform native wheel publish: correct `dist/` path under `crates/fluctlight-py`

### Added
- PyPI native wheels: Linux x86_64, macOS universal2, Windows x64 (abi3, Python 3.9–3.13)

---

## [0.5.4] - 2026-07-09

### Fixed
- Publish workflow: single `publish-native` job after matrix build (was failing per-platform upload)

---

## [0.5.3] - 2026-07-09

### Added
- macOS universal2 and Windows x64 native wheel build jobs (publish pipeline fixes followed in 0.5.4–0.5.5)

---

## [0.5.2] - 2026-07-09

### Fixed
- PyPI `fluctlightdb-native` abi3 wheel (`cp39-abi3`) — prior 0.5.0 wheel was cp39-only manylinux x86_64
- Removed `PyBuffer` usage incompatible with stable ABI

### Added
- `scripts/reproduce-locomo.sh` + `make reproduce-locomo`
- `scripts/verify-pypi-wheel.sh` + `make test-native-wheel`
- `docs/STABILITY.md`, `docs/EMBEDDINGS.md`
- README restructure (install / API / benchmarks first)
- Paper freeze `benchmarks/results/paper-2026-07-09.json`; LoCoMo cert **99.0%** *(later found to be ±3 neighbor-expansion inflation; superseded by honest 96.8% @150 no-expansion — see [0.5.20] and `locomo-invented-stack-engine-2026-07-13.json`)*

---

## [0.5.1] - 2026-06-25

### Added
- Team sync (`fluctlight-project init --team-sync`), handoff UI, onboarding, VPS + desktop hub

---

## [0.5.0] - 2026-06-25

### Added
- Multi-agent project brains: cross-platform locks, handoff inbox, `fluctlight-project doctor`
- Cursor / Claude / Codex MCP templates and hooks

---

## [0.4.5] - 2026-06-25

### Changed
- Native package version bump for PyPI release alignment

---

## [0.4.3] - 2026-06-21

### Fixed
- Release artifact download and `rustfmt` CI

---

## [0.4.2] - 2026-06-21

### Fixed
- GitHub Release artifact collection before upload

---

## [0.4.1] - 2026-06-20

### Fixed
- CI and PyPI publish workflow

---

## [0.4.0] - 2026-06-20

### Added
- Python SDK published on PyPI (`fluctlightdb`)
- Docs lead with `pip install`

---

## Earlier history

Commits before `v0.4.0` cover Rust core, CHORUS/PRISM benchmarks, arxiv preprint, and initial agent memory API. See `git log` for detail.

**Benchmark milestones (not tied 1:1 to semver tags):**

- LoCoMo evidence recall (honest raw, no expansion): **96.8% @150 (MiniLM) / 97.0% (mpnet)**, @5=72.6%/75.1% tight-k — native Rust CHORUS invented stack, July 2026. (The earlier **99.0%** (retracted) was ±3 neighbor-expansion inflation, withdrawn. Evidence recall ≠ QA accuracy; E2E ≈85% @k=15.)
- LongMemEval session@8 **97.6%**, E2E **97.4%** — July 2026 paper freeze
- BEIR SciFact nDCG@10 **0.645** — July 2026

[0.5.6]: https://github.com/voxmastery/FluctlightDB/compare/v0.5.5...v0.5.6
[0.5.5]: https://github.com/voxmastery/FluctlightDB/compare/v0.5.4...v0.5.5
[0.5.4]: https://github.com/voxmastery/FluctlightDB/compare/v0.5.3...v0.5.4
[0.5.3]: https://github.com/voxmastery/FluctlightDB/compare/v0.5.2...v0.5.3
[0.5.2]: https://github.com/voxmastery/FluctlightDB/compare/v0.5.1...v0.5.2
[0.5.1]: https://github.com/voxmastery/FluctlightDB/compare/v0.5.0...v0.5.1
[0.5.0]: https://github.com/voxmastery/FluctlightDB/compare/v0.4.5...v0.5.0
[0.4.5]: https://github.com/voxmastery/FluctlightDB/compare/v0.4.3...v0.4.5
[0.4.3]: https://github.com/voxmastery/FluctlightDB/compare/v0.4.2...v0.4.3
[0.4.2]: https://github.com/voxmastery/FluctlightDB/compare/v0.4.1...v0.4.2
[0.4.1]: https://github.com/voxmastery/FluctlightDB/compare/v0.4.0...v0.4.1
[0.4.0]: https://github.com/voxmastery/FluctlightDB/releases/tag/v0.4.0
