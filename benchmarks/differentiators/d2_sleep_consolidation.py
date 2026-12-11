#!/usr/bin/env python3
"""D2 — local sleep() consolidation on a store built from N real LoCoMo turns.

Reports only values returned by the API (no model, no network):
  * write-time flags from ``experience()``: ``deduplicated`` and ``gate_rejected`` counts
  * ``status()`` before/after sleep (engrams, semantic_centroids, semantic_engrams,
    core_memories, synapses, sleep_cycles, stage)
  * the raw ``sleep()`` report (replays, consolidated, synapse-removal count, stage change)
  * wall time of sleep()
  * recall@5 on the LoCoMo questions whose evidence lies inside the ingested slice,
    measured twice before sleep (to expose run-to-run variance) and twice after.

Note: the 0.5.22 SleepReport has no field named "concepts formed" or "duplicates
rejected"; the closest API values are reported under their real names.

Usage:
  python benchmarks/differentiators/d2_sleep_consolidation.py --n 1000 --out result.json
"""
from __future__ import annotations

import argparse
import json
import os
import shutil
import sys
import tempfile
import time
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent))
from _common import ctx_key, flatten_turns, load_locomo, loadavg, questions_for  # noqa: E402

STATUS_KEYS = ["engrams", "experiences", "semantic_centroids", "semantic_engrams",
               "core_memories", "synapses", "sleep_cycles", "stage"]


def recall_at_k(brain, qs: list[dict], k: int) -> dict:
    hits = 0
    t0 = time.perf_counter()
    load0 = loadavg()
    for q in qs:
        r = brain.recall(q["question"], limit=k)
        ctxs = {h.get("context", "") for h in r.get("hits", [])[:k]}
        if any(f"{q['sample_id']}|{e}" in ctxs for e in q["evidence"]):
            hits += 1
    dt = time.perf_counter() - t0
    return {"recall_at_k": round(hits / max(1, len(qs)), 4), "hits": hits, "k": k,
            "n_questions": len(qs), "total_s": round(dt, 3), "load_before": load0,
            "load_after": loadavg()}


def main() -> None:
    ap = argparse.ArgumentParser()
    ap.add_argument("--n", type=int, default=1000)
    ap.add_argument("--k", type=int, default=5)
    ap.add_argument("--max-questions", type=int, default=200)
    ap.add_argument("--out", default="")
    ap.add_argument("--keep-cache", action="store_true",
                    help="leave the activation cache on (default: off, see note below)")
    args = ap.parse_args()
    # The activation cache is not invalidated by sleep() in 0.5.22, so with it on the
    # after-sleep recall would replay cached pre-sleep results. Disable before import.
    if not args.keep_cache:
        os.environ["FLUCTLIGHT_ACTIVATE_CACHE"] = "0"

    import importlib.metadata as md

    import fluctlightdb

    data = load_locomo()
    turns = flatten_turns(data, args.n)
    qs = questions_for(data, turns)[: args.max_questions]
    tmp = tempfile.mkdtemp(prefix="d2_sleep_")
    rep: dict = {
        "benchmark": "d2_sleep_consolidation",
        "fluctlightdb_version": md.version("fluctlightdb"),
        "fluctlightdb_native_version": md.version("fluctlightdb-native"),
        "n_turns": len(turns),
        "n_questions": len(qs),
        "entry_point": "FluctlightBrain.connect_agent(path)",
        "activate_cache": os.environ.get("FLUCTLIGHT_ACTIVATE_CACHE", "default(on)"),
    }
    try:
        brain = fluctlightdb.FluctlightBrain.connect_agent(os.path.join(tmp, "d2.flct"))
        dedup = rejected = 0
        t0 = time.perf_counter()
        for t in turns:
            r = brain.experience(t["text"], context=ctx_key(t))
            dedup += bool(r.get("deduplicated"))
            rejected += bool(r.get("gate_rejected"))
        rep["write_total_s"] = round(time.perf_counter() - t0, 3)
        rep["write_flags"] = {"deduplicated": dedup, "gate_rejected": rejected}

        st = brain.status()
        rep["status_before"] = {k: st.get(k) for k in STATUS_KEYS}
        rep["recall_before"] = [recall_at_k(brain, qs, args.k), recall_at_k(brain, qs, args.k)]

        load0 = loadavg()
        t1 = time.perf_counter()
        sleep_report = brain.sleep()
        rep["sleep_s"] = round(time.perf_counter() - t1, 4)
        rep["sleep_load_before"] = load0
        rep["sleep_load_after"] = loadavg()
        sr = dict(sleep_report)
        # API field renamed in this summary for wording consistency; value unchanged.
        sr["synapses_removed"] = sr.pop("pruned_synapses", None)
        rep["sleep_report"] = sr

        st2 = brain.status()
        rep["status_after"] = {k: st2.get(k) for k in STATUS_KEYS}
        rep["recall_after"] = [recall_at_k(brain, qs, args.k), recall_at_k(brain, qs, args.k)]
    finally:
        shutil.rmtree(tmp, ignore_errors=True)

    txt = json.dumps(rep, indent=2)
    if args.out:
        Path(args.out).write_text(txt + "\n")
    print(txt)


if __name__ == "__main__":
    main()
