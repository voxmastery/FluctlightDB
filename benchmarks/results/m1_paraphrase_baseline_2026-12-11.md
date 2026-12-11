# M1 paraphrase baseline: hit@5 on 50 zero-overlap LoCoMo cues (2026-12-11)

Cue set: `benchmarks/paraphrase/cues_v1.json` (sha256 `d1f00b2f…8932`, method in `benchmarks/paraphrase/METHOD.md`).
Each system holds only that cue's conversation (every turn, `"{speaker}: {text}"`). A hit means the gold turn is in the top 5.
CPU only, no paid APIs. Another agent's benchmarks were running on the same 8-core box, so the load average is shown next to every timing.
Raw per-cue output is kept outside the repo.

## Results

| System | Cues | hit@5 | Versions | Query mean (ms) | load avg before / after |
|---|---|---|---|---|---|
| FluctlightDB default path (no vectors) | 50 | 0/50 (0%) | fluctlightdb 0.5.22, fluctlightdb-native 0.5.22 | 9.68 | 10.44, 9.31, 12.04 / 12.72, 10.33, 12.20 |
| FluctlightDB default path (no vectors) — CONTROL: original questions | 50 | 11/50 (22%) | fluctlightdb 0.5.22, fluctlightdb-native 0.5.22 | 8.91 | 12.62, 10.38, 12.20 / 15.37, 11.90, 12.59 |
| FluctlightDB + semantic_vector (multi-qa-mpnet-base-dot-v1) | 50 | 0/50 (0%) | fluctlightdb 0.5.22, fluctlightdb-native 0.5.22 | 16.47 | 12.62, 10.38, 12.20 / 15.38, 15.94, 14.84 |

Source: `benchmarks/results/m1_paraphrase_baseline_2026-12-11.json`

All numbers come from that file. Ingest time and embedding time are in its `timing` blocks.

## Notes
- **Supermemory local: not run.** The only installable package (PyPI `supermemory` 5.0.1) is a client for the hosted
  Supermemory API and needs `SUPERMEMORY_API_KEY` (an account). We found no local server that installs without an account.
- **Mem0 OSS: not measured.** The run started (mem0ai 2.2.1, local on-disk Qdrant, HF `multi-qa-mpnet-base-dot-v1`,
  one `add(infer=False)` per turn) but was still on the first of 10 conversations when this session's time budget ran out,
  so it was stopped. No Mem0 hit@5 is reported. Next step: batch the adds or run it overnight with `--system mem0`. In that run, Mem0 2.2.1 search is hybrid when its extras are installed. Here `spacy` and `fastembed` were **not** installed, so Mem0
  logged "BM25 keyword search disabled", and its search was vector-only plus its default scoring.
  Mem0 builds its default LLM client at init, so a placeholder `OPENAI_API_KEY` value was set. With `infer=False`, no LLM call is made.
- **Control row:** the same FluctlightDB default path queried with the *original* LoCoMo questions gets 11/50. This checks the
  harness wiring. It is not comparable to the frozen LoCoMo recall figures (72.6% @k=5, 96.8% @k=150), which use the
  `locomo_eval.py` protocol over all questions.
- **Diagnostic (conv-26 only, 5 cues):** we ranked every turn by brute-force cosine with the same embedder, with no memory system.
  The gold turn ranks 1, 3, 5, 20, 2, so 4/5 are in the top 5. FluctlightDB with those same vectors passed via `semantic_vector=`
  got 0/5 on these cues, and its top 5 differed from the default path for every cue. So the vectors reach the engine, but in
  0.5.22 they do not lift the gold turn into the top 5 on a 400-turn store. This contrasts with the 10-memory probe in
  `trial/logs/semantic_probe.json`.
- **Engine build:** building `crates/fluctlight-py` with maturin failed on this box (rustc 1.85.1; a dependency uses the
  unstable `unsigned_is_multiple_of`). The measured engine is the PyPI wheel `fluctlightdb-native==0.5.22` with the
  branch's `sdks/python` (0.5.22). This branch has no engine changes relative to that release.
