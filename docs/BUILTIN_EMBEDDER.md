# Built-in embedder (pure Rust)

FluctlightDB can now compute embeddings itself, in-process, with no OpenAI key, no PyTorch, no ONNX runtime and no embed server. The code is the `fluctlight-embed` crate (`crates/fluctlight-embed`); its only dependency is `serde_json`.

```python
from fluctlightdb import connect_embedded

brain = connect_embedded("/data/agent", embedder="builtin")   # Tier 1 (default)
brain.experience("User prefers dark mode", context="settings", salience=0.8)
brain.activate("theme preference")    # semantic_vector is computed for you

brain = connect_embedded("/data/agent2", embedder="neural")   # Tier 2 transformer
```

`embedder=None` (the default) keeps the old lexical + graph behaviour exactly as before.

## Two tiers

| Tier | Class | What it is | Weights (fetched on first use) |
|------|-------|------------|-------------------------------|
| 1 — static | `StaticNeuralEmbedder` | Model2Vec-compatible static neural projection: WordPiece → token rows → mean pool → L2 norm | `minishlab/potion-base-8M` (30 MB f32, MIT) |
| 1 — resonance (default) | `StaticNeuralEmbedder::with_resonance` | Static projection **+ Cognitive Resonance Projection** subspace (below) | same |
| 1 — lexical | `LexicalEmbedder` | Resonance subspace only: identifiers, stems, char trigrams. Not semantic. | none |
| 2 — neural | `TransformerEmbedder` | From-scratch BERT encoder: token/position/segment embeddings → LayerNorm → N × (multi-head self-attention → Add&LayerNorm → GELU FFN → Add&LayerNorm) → mean pool → L2 norm. Loads standard `model.safetensors` + `tokenizer.json` + `config.json`. | `sentence-transformers/all-MiniLM-L6-v2` (91 MB f32, Apache-2.0) |

Everything is plain Rust: safetensors parser, WordPiece tokenizer, SHA-256, and the transformer forward pass (multi-threaded matmul via `std::thread::scope`).

### Cognitive Resonance Projection

Dense vectors blur `invoice #4821` and `invoice #4822` together. The resonance subspace hashes three feature families into 256 signed buckets: whole identifier atoms (tokens with digits or `# - _ / . @ :`, high weight), light-stemmed content words (stopwords removed), and character trigrams. Both halves are L2-normalized and concatenated as `[sqrt(a)·semantic, sqrt(1-a)·resonance]`, so the cosine of two unified vectors is exactly `a·cos_semantic + (1-a)·cos_resonance`: one vector, one dot product, both signals. Default `a = 0.8` (set before benchmarking, not tuned on the test set).

## Weights are never in git

Weights are downloaded from a pinned Hugging Face revision, every file is SHA-256 verified, and the files are cached:

| Setting | Effect |
|---------|--------|
| `FLUCTLIGHT_MODEL_DIR` | cache root (default `~/.cache/fluctlightdb/models`, or under `XDG_CACHE_HOME` / `LOCALAPPDATA`) |
| `FLUCTLIGHT_OFFLINE=1` | never download; fail if files are missing |
| `BuiltinEmbedder(model_dir=...)` | use a local directory directly (air-gapped installs) |

The Rust CLI downloads with the system `curl`; the Python helper uses the standard library. Pins live in `crates/fluctlight-embed/src/models.rs` and `sdks/python/fluctlightdb/embed.py`.

## CLI

```bash
cargo build --release -p fluctlight-embed
fluctlight-embed models                       # pins + cache status
fluctlight-embed fetch potion-base-8M         # download + verify
fluctlight-embed sim "User prefers dark mode" "theme preference"
fluctlight-embed encode --tier neural "hello world"
fluctlight-embed bench --pairs benchmarks/embed/paraphrase_pairs.json --static-dir DIR --neural-dir DIR --out result.json
```

## Python

```python
from fluctlightdb import BuiltinEmbedder

emb = BuiltinEmbedder()                         # potion-base-8M, resonance tier
emb = BuiltinEmbedder("all-MiniLM-L6-v2")       # pure-Rust transformer
emb = BuiltinEmbedder(tier="lexical")           # no weights at all
vec = emb.encode("theme preference")            # list[float]
```

Requires the native extension (`pip install "fluctlightdb[native]"`) from a release that includes `BuiltinEmbedder`. `connect_embedded(..., embedder=...)` also accepts any object with `.encode(text)` or a plain callable. Keep one embedder per store: vectors of different sizes don't mix.

## Measured results (13 Dec 2026)

Frozen output: [`benchmarks/results/builtin-embedder-2026-12-13.json`](../benchmarks/results/builtin-embedder-2026-12-13.json). Reproduce: `benchmarks/embed/run_builtin_embedder_bench.sh`.

**Parity with reference implementations** (74 texts incl. accents and a >256-token input): pure-Rust transformer vs onnxruntime running the official ONNX export: min cosine **1.000000** (rounded to 6 places); pure-Rust static tier vs the `model2vec` package: min cosine **1.000000**.

**Recall**: each query must rank its own memory first among all memories in its set (hand-written sets in `benchmarks/embed/paraphrase_pairs.json`; small, so treat as a sanity check, not a leaderboard number):

| Lane | Paraphrase R@1 (n=24) | Paraphrase R@3 | Identifier R@1 (n=12) | Latency p50 / p95 per text |
|------|----------------------|----------------|----------------------|----------------------------|
| lexical (resonance only) | 3/24 | 4/24 | 12/12 | 1.9 / 3.0 µs |
| static (potion-base-8M) | 13/24 | 20/24 | 10/12 | 1.9 / 3.1 µs |
| static + resonance (default) | 12/24 | 20/24 | 12/12 | 4.5 / 6.9 µs |
| neural (all-MiniLM-L6-v2, pure Rust) | 19/24 | 23/24 | 10/12 | 10.3 / 15.6 ms |

Shared 8-vCPU Xeon dev box, release build, single text per call, other workloads running.

Honest reading: resonance fixes identifiers (10 → 12 of 12) and costs one paraphrase hit at R@1 (13 → 12; R@3 unchanged). The transformer is the most accurate on paraphrases and roughly 2,000× slower than Tier 1. Pick Tier 1 for hot-path agent memory, Tier 2 when paraphrase quality matters more than microseconds.

## Limits

- WordPiece (BERT-family) tokenizers only; BPE/SentencePiece models are not supported yet.
- Accent stripping covers Latin-1 / Latin Extended-A and combining marks (matches the reference on the tested inputs); other scripts are lowercased only.
- Tier 2 runs on CPU in f32 with no SIMD intrinsics beyond what the compiler auto-vectorizes.
- Vocabulary-mapped (quantized-vocab) Model2Vec files are rejected with a clear error.
