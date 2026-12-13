#!/usr/bin/env bash
# Reproduce benchmarks/results/builtin-embedder-2026-12-13.json
#   1. fetch pinned weights (never committed to git) into $MODELS
#   2. paraphrase + identifier recall and per-text latency for every tier
#   3. parity against onnxruntime (MiniLM ONNX export) and the model2vec package
# Step 3 needs: pip install onnxruntime tokenizers numpy model2vec
set -euo pipefail
ROOT="$(cd "$(dirname "$0")/../.." && pwd)"
MODELS="${MODELS:-/tmp/fl-embed-models}"
OUT="${OUT:-$ROOT/benchmarks/results/builtin-embedder-2026-12-13.json}"
WORK="$(mktemp -d)"
trap 'rm -rf "$WORK"' EXIT
cargo build --release -p fluctlight-embed
BIN="${CARGO_TARGET_DIR:-$ROOT/target}/release/fluctlight-embed"
export FLUCTLIGHT_MODEL_DIR="$MODELS"
"$BIN" fetch potion-base-8M
"$BIN" fetch all-MiniLM-L6-v2
REV=1110a243fdf4706b3f48f1d95db1a4f5529b4d41
[ -f "$MODELS/all-MiniLM-L6-v2/onnx/model.onnx" ] || curl -fsSL --create-dirs \
  -o "$MODELS/all-MiniLM-L6-v2/onnx/model.onnx" \
  "https://huggingface.co/sentence-transformers/all-MiniLM-L6-v2/resolve/$REV/onnx/model.onnx"
"$BIN" bench --pairs "$ROOT/benchmarks/embed/paraphrase_pairs.json" \
  --static-dir "$MODELS/potion-base-8M" --neural-dir "$MODELS/all-MiniLM-L6-v2" \
  --iters 10 --out "$WORK/bench.json"
python3 "$ROOT/benchmarks/embed/verify_against_reference.py" "$BIN" "$MODELS" \
  "$ROOT/benchmarks/embed/paraphrase_pairs.json" "$WORK/verify.json"
python3 - "$OUT" "$WORK/bench.json" "$WORK/verify.json" <<'PY'
import json, platform, sys
b = json.load(open(sys.argv[2]))
v = json.load(open(sys.argv[3]))
b["pairs_file"] = "benchmarks/embed/paraphrase_pairs.json"
json.dump({"benchmark": "fluctlight-embed built-in embedders", "machine": platform.processor() or platform.machine(),
           "recall_and_latency": b, "reference_parity": v}, open(sys.argv[1], "w"), indent=2)
PY
echo "wrote $OUT"
