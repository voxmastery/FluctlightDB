#!/usr/bin/env python3
"""Check the pure-Rust embedders against reference implementations.

Tier 2: compares `fluctlight-embed --tier neural` with the official ONNX export of
all-MiniLM-L6-v2 run through onnxruntime (mean pooling + L2 norm).
Tier 1: compares `--tier static` with the model2vec Python package.

Needs (outside the SDK, benchmark-only): onnxruntime, tokenizers, numpy, model2vec.
Usage: verify_against_reference.py BIN MODELS_DIR PAIRS_JSON [OUT_JSON]
"""
import json
import subprocess
import sys

import numpy as np


def rust_vec(binary, tier, model_dir, text):
    out = subprocess.run([binary, "encode", "--tier", tier, "--dir", model_dir, text],
                         check=True, capture_output=True, text=True).stdout
    return np.asarray(json.loads(out), dtype=np.float32)


def main():
    binary, models, pairs_path = sys.argv[1:4]
    pairs = json.load(open(pairs_path))
    texts = [p[k] for s in ("paraphrase", "identifier") for p in pairs[s] for k in ("memory", "query")]
    texts += ["Café crème, naïve résumé!", "A" * 3 + " " + "token " * 300]

    import onnxruntime as ort
    from tokenizers import Tokenizer

    mdir = f"{models}/all-MiniLM-L6-v2"
    tok = Tokenizer.from_file(f"{mdir}/tokenizer.json")
    tok.enable_truncation(256)
    tok.no_padding()
    sess = ort.InferenceSession(f"{mdir}/onnx/model.onnx", providers=["CPUExecutionProvider"])
    neural = []
    for t in texts:
        enc = tok.encode(t)
        ids = np.asarray([enc.ids], dtype=np.int64)
        feeds = {"input_ids": ids, "attention_mask": np.ones_like(ids), "token_type_ids": np.zeros_like(ids)}
        feeds = {k: v for k, v in feeds.items() if k in {i.name for i in sess.get_inputs()}}
        hs = sess.run(None, feeds)[0][0]
        ref = hs.mean(axis=0)
        ref /= np.linalg.norm(ref)
        got = rust_vec(binary, "neural", mdir, t)
        neural.append(float(np.dot(ref, got) / np.linalg.norm(got)))

    from model2vec import StaticModel

    sdir = f"{models}/potion-base-8M"
    m2v = StaticModel.from_pretrained(sdir)
    static = []
    for t in texts:
        ref = m2v.encode([t])[0]
        got = rust_vec(binary, "static", sdir, t)
        static.append(float(np.dot(ref, got) / (np.linalg.norm(ref) * np.linalg.norm(got))))

    res = {
        "texts": len(texts),
        "neural_vs_onnxruntime_min_cosine": round(min(neural), 6),
        "neural_vs_onnxruntime_mean_cosine": round(sum(neural) / len(neural), 6),
        "static_vs_model2vec_min_cosine": round(min(static), 6),
        "static_vs_model2vec_mean_cosine": round(sum(static) / len(static), 6),
    }
    print(json.dumps(res, indent=2))
    if len(sys.argv) > 4:
        json.dump(res, open(sys.argv[4], "w"), indent=2)
    ok = min(neural) > 1 - 1e-4 and min(static) > 1 - 1e-4
    sys.exit(0 if ok else 1)


if __name__ == "__main__":
    main()
