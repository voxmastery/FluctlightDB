# Maintainer & project health

FluctlightDB is **early-stage open source**. This page states facts reviewers and adopters ask about — without overselling maturity.

## Bus factor

| Fact | Status |
|------|--------|
| Active maintainers | **1** (solo) |
| Git contributors (all time) | **Voxmastery** (~116 commits) + **Ganesh** (1 commit) — same person, two Git identities before identity normalization |
| Copyright holder | Ganesh S (`voxmastery@gmail.com`) |
| Public GitHub org | [voxmastery](https://github.com/voxmastery) |

**Risk:** If the sole maintainer is unavailable, releases, security fixes, and review throughput stop until a co-maintainer is onboarded.

**Mitigation in place:**

- MIT license — fork and continue without permission
- Open harnesses + frozen benchmark JSON — numbers are contestable without maintainer involvement
- CI on every `main` push (`cargo test`, Python SDK, native wheel smoke)
- Documented release process ([docs/PUBLISHING.md](docs/PUBLISHING.md))

**Not in place yet:**

- Co-maintainer or steering committee
- Corporate backing or paid support SLA
- Foundation governance (CNCF, Apache, etc.)
- Named informal reviewers for auth/storage PRs — **[Issue #1](https://github.com/voxmastery/FluctlightDB/issues/1)** · [docs/SEEKING_AUTH_REVIEWER.md](docs/SEEKING_AUTH_REVIEWER.md)

## Independent reproduction

**Public credit** in [docs/REPRODUCIBILITY.md](docs/REPRODUCIBILITY.md) for the first verified external reproduction of each major benchmark (no cash bounty). Issue template: [reproduction.yml](https://github.com/voxmastery/FluctlightDB/issues/new?template=reproduction.yml).

## Supply chain & crash recovery (CI)

| Check | Status |
|-------|--------|
| `cargo audit` + `cargo-deny` | CI job on every `main` push ([`deny.toml`](../deny.toml)) |
| Known advisories | **bincode**, **memmap2** warnings — see [SECURITY.md](SECURITY.md); **pyo3 0.29** ✅ |
| Miri (WAL/store) | CI job (best-effort) |
| WAL fault injection | Unit test: truncated tail + corrupt line recovery (`wal.rs`) |
| Full Jepsen / kill -9 harness | **Done (embedded model)** — `scripts/jepsen-chaos.sh`, `tests/chaos_jepsen.rs`, CI job `chaos-jepsen` |
| Distributed multi-node Raft Jepsen | **N/A** — embedded brain + optional primary→replica WAL sync, not a consensus cluster |

## Becoming a co-maintainer

We want additional maintainers. Practical path:

1. Open issues or PRs in an area you care about (Rust core, Python SDK, benchmarks, docs).
2. Reproduce a frozen benchmark locally and post results (see [docs/REPRODUCIBILITY.md](docs/REPRODUCIBILITY.md)).
3. After several merged PRs and sustained interest, ask in a GitHub Discussion or issue for triage/release access.

Co-maintainers get: triage, merge rights, PyPI trusted publishing (by invitation), release tagging.

## Benchmark & security claims

| Claim type | Verified by maintainer only? | Independent third party? |
|------------|------------------------------|---------------------------|
| LoCoMo 96.8% @150 (MiniLM) / 97.0% (mpnet) evidence recall, honest raw no expansion (@5=72.6%/75.1% tight-k); old 99.0% (retracted) was ±3-expansion inflation, withdrawn | Yes (frozen cert JSON) | **No published independent reproduction yet** |
| LongMemEval-S session recall@8: **93.4%** (467 of 500), published harness config, re-run on v0.5.22 on 7 Dec 2026. The metric is any gold session in the top 8. With the preference/temporal bridges off: **96.0%** (480 of 500), same re-run. **97.6%** (488/500) is the July 2026 frozen run that did not reproduce on v0.5.22 | Yes | **No published independent reproduction yet** |
| LongMemEval **97.4%** (487/500): not a headline and not memory accuracy. July 2026 run; the reader was given the gold sessions (not retrieved context), gpt-5 read 374 questions and gpt-4o-2024-08-06 read 126, with a gpt-4o-2024-08-06 judge and up to two retries; not an end-to-end retrieval QA score; a retrieval-realistic QA re-run is pending | Yes (July 2026 run) | **No** |
| BEIR SciFact nDCG@10 | Yes | **No published independent reproduction yet** |
| Security audit | N/A | **None** — see [SECURITY.md](SECURITY.md) |

See [docs/REPRODUCIBILITY.md](docs/REPRODUCIBILITY.md) for how to reproduce or dispute numbers.

## Release history

Human-readable notes: [CHANGELOG.md](CHANGELOG.md)  
GitHub Release assets: [releases](https://github.com/voxmastery/FluctlightDB/releases)  
PyPI: [fluctlightdb](https://pypi.org/project/fluctlightdb/) · [fluctlightdb-native](https://pypi.org/project/fluctlightdb-native/)

## Contact

- Bugs & features: [GitHub Issues](https://github.com/voxmastery/FluctlightDB/issues)
- Security: [SECURITY.md](SECURITY.md) (private advisory — do not file public issues for vulns)
- General: repository owner via GitHub
