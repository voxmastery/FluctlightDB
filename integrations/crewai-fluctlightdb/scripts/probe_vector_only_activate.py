#!/usr/bin/env python3
"""Why search() does not use FluctlightDB activate(): a small synthetic check.

CrewAI's StorageBackend.search() receives only a query vector. This stores N
random unit vectors as episodes (distinct text, semantic_vector set), then
queries activate("", semantic_vector=noisy copy of vector i) and counts how
often episode i comes back first. It compares that with exact cosine
(what FluctlightDBStorage.search() does) on the same data.
Synthetic data only; this is not a retrieval-quality benchmark.

Usage: python probe_vector_only_activate.py [--n 60] [--dim 64] [--noise 0.1] [--seed 7]
Prints one JSON object.
"""

from __future__ import annotations

import argparse
import json
import math
import os
import random
import tempfile


def _norm(v: list[float]) -> list[float]:
    n = math.sqrt(sum(x * x for x in v))
    return [x / n for x in v]


def main() -> None:
    ap = argparse.ArgumentParser()
    ap.add_argument("--n", type=int, default=60)
    ap.add_argument("--dim", type=int, default=64)
    ap.add_argument("--noise", type=float, default=0.1)
    ap.add_argument("--seed", type=int, default=7)
    a = ap.parse_args()

    from importlib.metadata import version

    from fluctlightdb import FluctlightBrain

    rng = random.Random(a.seed)
    vecs = [_norm([rng.gauss(0, 1) for _ in range(a.dim)]) for _ in range(a.n)]
    queries = [_norm([x + a.noise * rng.gauss(0, 1) for x in v]) for v in vecs]
    with tempfile.TemporaryDirectory() as tmp:
        brain = FluctlightBrain.connect(os.path.join(tmp, "b"))
        ids = [
            brain.experience(f"record number {i} topic{i}", context="probe", semantic_vector=v)["engram_id"]
            for i, v in enumerate(vecs)
        ]
        act_top1 = 0
        for i, q in enumerate(queries):
            rec = brain.activate("", semantic_vector=q, limit=5)["recalls"]
            act_top1 += bool(rec) and rec[0]["engram_id"] == ids[i]
    cos_top1 = sum(
        max(range(a.n), key=lambda j: sum(x * y for x, y in zip(q, vecs[j]))) == i
        for i, q in enumerate(queries)
    )
    print(json.dumps({
        "fluctlightdb_version": version("fluctlightdb"),
        "fluctlightdb_native_version": version("fluctlightdb-native"),
        "n": a.n, "dim": a.dim, "noise": a.noise, "seed": a.seed,
        "activate_vector_only_top1": act_top1,
        "exact_cosine_top1": cos_top1,
    }))


if __name__ == "__main__":
    main()
