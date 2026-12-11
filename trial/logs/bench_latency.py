#!/usr/bin/env python3
"""Recall latency vs store size (diagnosis harness).

Builds a fresh on-disk brain per (dataset, size), ingests N conversation turns as
one memory each, then times ``activate(cue, limit=8)`` over 200 DISTINCT cues
(dataset questions; never repeated, because the activation cache turns a repeat
into a ~0.04 ms lookup). Reports median and p95 per size, plus per-stage medians
when the native extension was built with stage timers and
``FLUCTLIGHT_STAGE_TIMERS=1`` is set.

Each size runs in its own subprocess so the activation cache and allocator state
start cold, and so a profiler can attach to one size at a time.

Usage:
  FLUCTLIGHT_STAGE_TIMERS=1 python trial/logs/bench_latency.py \
      --locomo /path/locomo10.json --longmemeval /path/longmemeval_s_cleaned.json \
      --sizes 500,1000,2000,5000,10000 --out trial/logs/bench_latency_<date>.json

  # single size (used by the profiler wrapper):
  python trial/logs/bench_latency.py --one longmemeval:5000 --longmemeval ... --out x.json

Notes:
  * No embeddings: cues and memories carry no semantic vector (lexical + graph path),
    matching ``activate(cue, limit=8)`` without ``semantic_vector``.
  * Mode: ``FluctlightBrain.connect_brain(path)`` (FLUCTLIGHT_CANDIDATE_CAP=512 unless set).
  * LongMemEval-S turns come from the per-question haystacks, de-duplicated by session id,
    in file order. LoCoMo turns come from the 10 conversations in file order (5,882 total,
    so sizes above that are reported as unavailable).
"""

from __future__ import annotations

import argparse
import json
import os
import platform
import shutil
import statistics
import subprocess
import sys
import tempfile
import time
from pathlib import Path

ROOT = Path(__file__).resolve().parents[2]
N_CUES = 200
LIMIT = 8


def load_locomo(path: Path) -> tuple[list[tuple[str, str]], list[str]]:
    data = json.loads(path.read_text())
    turns: list[tuple[str, str]] = []
    cues: list[str] = []
    for conv in data:
        c = conv["conversation"]
        n = 1
        while f"session_{n}" in c:
            date = c.get(f"session_{n}_date_time", "")
            for t in c[f"session_{n}"]:
                text = (t.get("text") or "").strip()
                if text:
                    turns.append((f"[{date}] {t.get('speaker', '')}: {text}", f"locomo:{t.get('dia_id', '')}"))
            n += 1
        for qa in conv.get("qa", []):
            q = (qa.get("question") or "").strip()
            if q:
                cues.append(q)
    return turns, cues


def load_longmemeval(path: Path) -> tuple[list[tuple[str, str]], list[str]]:
    data = json.loads(path.read_text())
    turns: list[tuple[str, str]] = []
    cues: list[str] = []
    seen: set[str] = set()
    for item in data:
        cues.append(item["question"].strip())
        for sid, date, sess in zip(
            item["haystack_session_ids"], item["haystack_dates"], item["haystack_sessions"]
        ):
            if sid in seen:
                continue
            seen.add(sid)
            for msg in sess:
                content = (msg.get("content") or "").strip()
                if content:
                    turns.append((f"[{date}] {msg.get('role', 'user')}: {content}", f"longmemeval:{sid}"))
    return turns, cues


def distinct(xs: list[str], n: int) -> list[str]:
    out = list(dict.fromkeys(xs))
    if len(out) < n:
        raise SystemExit(f"only {len(out)} distinct cues, need {n}")
    return out[:n]


def pct(xs: list[float], p: float) -> float:
    s = sorted(xs)
    k = (len(s) - 1) * p
    lo, hi = int(k), min(int(k) + 1, len(s) - 1)
    return s[lo] + (s[hi] - s[lo]) * (k - lo)


def run_one(dataset: str, size: int, args: argparse.Namespace) -> dict:
    sys.path.insert(0, str(ROOT / "sdks" / "python"))
    from fluctlightdb.brain import FluctlightBrain  # noqa: WPS433

    if dataset == "locomo":
        turns, cues = load_locomo(Path(args.locomo))
    else:
        turns, cues = load_longmemeval(Path(args.longmemeval))
    if size > len(turns):
        return {"dataset": dataset, "size": size, "available": False, "turns_in_dataset": len(turns)}
    cues = distinct(cues, N_CUES)
    strip = os.environ.get("BENCH_CUE_STRIP_PUNCT") == "1"
    if strip:
        # Diagnostic control only: drop non-alphanumeric chars so FTS5 MATCH parses the cue.
        import re  # noqa: WPS433

        cues = [re.sub(r"[^0-9A-Za-z ]+", " ", c) for c in cues]
        if len(set(cues)) != len(cues):
            raise SystemExit("stripped cues collided; pick another cue set")
    tmp = Path(tempfile.mkdtemp(prefix=f"fl_lat_{dataset}_{size}_"))
    try:
        brain = FluctlightBrain.connect_brain(str(tmp / "bench.brain"))
        t0 = time.perf_counter()
        for content, ctx in turns[:size]:
            brain.experience(content, context=ctx, salience=0.6)
        ingest_s = time.perf_counter() - t0
        status = brain.status()
        native = brain._brain
        has_timers = hasattr(native, "take_stage_timings")
        if has_timers:
            native.take_stage_timings()  # drain anything recorded during ingest

        if os.environ.get("BENCH_WAIT_FOR_PROFILER"):
            # Signal readiness then wait so a profiler can attach only to the recall loop.
            Path(os.environ["BENCH_WAIT_FOR_PROFILER"]).write_text(str(os.getpid()))
            while Path(os.environ["BENCH_WAIT_FOR_PROFILER"]).exists():
                time.sleep(0.05)

        lat_ms: list[float] = []
        stages: dict[str, list[float]] = {}
        n_recalls: list[int] = []
        reps = int(os.environ.get("BENCH_REPEAT_ROUNDS", "1"))
        for r in range(reps):
            for cue in cues:
                # Distinct per round too: suffix keeps the cache cold without changing tokens much.
                q = cue if r == 0 else f"{cue} ({r})"
                t = time.perf_counter()
                out = brain.activate(q, limit=LIMIT)
                dt = (time.perf_counter() - t) * 1000.0
                lat_ms.append(dt)
                n_recalls.append(len(out.get("recalls", [])))
                if has_timers:
                    st = native.take_stage_timings()
                    for k, v in st.items():
                        val = float(v) if k.startswith(("n_", "hyb.n_", "has_")) else v / 1e6
                        stages.setdefault(k, []).append(val)
                    if "rust_total" in st:
                        stages.setdefault("python_boundary", []).append(dt - st["rust_total"] / 1e6)

        stage_summary = {
            k: {
                "median": statistics.median(v),
                "p95": pct(v, 0.95),
                "mean": statistics.fmean(v),
                "n": len(v),
                "unit": "count" if k.startswith(("n_", "hyb.n_", "has_")) else "ms",
            }
            for k, v in stages.items()
        }
        return {
            "dataset": dataset,
            "size": size,
            "available": True,
            "n_cues": len(lat_ms),
            "distinct_cues": len(set(cues)),
            "cue_strip_punct": strip,
            "limit": LIMIT,
            "median_ms": statistics.median(lat_ms),
            "p95_ms": pct(lat_ms, 0.95),
            "mean_ms": statistics.fmean(lat_ms),
            "min_ms": min(lat_ms),
            "max_ms": max(lat_ms),
            "median_recalls_returned": statistics.median(n_recalls),
            "ingest_s": ingest_s,
            "stage_timers": stage_summary if has_timers and stages else "not measured",
            "status": {k: status.get(k) for k in ("engrams", "engram_count", "neurons", "synapses", "stage") if k in status},
            "env": {k: os.environ.get(k) for k in sorted(os.environ) if k.startswith("FLUCTLIGHT_")},
        }
    finally:
        shutil.rmtree(tmp, ignore_errors=True)


def main() -> int:
    ap = argparse.ArgumentParser()
    ap.add_argument("--locomo")
    ap.add_argument("--longmemeval")
    ap.add_argument("--sizes", default="500,1000,2000,5000,10000")
    ap.add_argument("--datasets", default="locomo,longmemeval")
    ap.add_argument("--one", help="dataset:size, run in-process")
    ap.add_argument("--out", required=True)
    args = ap.parse_args()

    if args.one:
        ds, n = args.one.split(":")
        res = run_one(ds, int(n), args)
        Path(args.out).write_text(json.dumps(res, indent=2))
        return 0

    results = []
    for ds in args.datasets.split(","):
        for n in [int(x) for x in args.sizes.split(",")]:
            part = Path(args.out).with_suffix(f".{ds}_{n}.part.json")
            cmd = [sys.executable, __file__, "--one", f"{ds}:{n}", "--out", str(part)]
            if args.locomo:
                cmd += ["--locomo", args.locomo]
            if args.longmemeval:
                cmd += ["--longmemeval", args.longmemeval]
            subprocess.run(cmd, check=True)
            r = json.loads(part.read_text())
            part.unlink()
            results.append(r)
            if r.get("available"):
                print(f"{ds:12s} {n:6d}  median {r['median_ms']:8.2f} ms  p95 {r['p95_ms']:8.2f} ms  ingest {r['ingest_s']:.1f}s", flush=True)
            else:
                print(f"{ds:12s} {n:6d}  unavailable ({r['turns_in_dataset']} turns in dataset)", flush=True)

    git = subprocess.run(["git", "-C", str(ROOT), "rev-parse", "HEAD"], capture_output=True, text=True).stdout.strip()
    Path(args.out).write_text(
        json.dumps(
            {
                "benchmark": "recall_latency_vs_store_size",
                "call": f"activate(cue, limit={LIMIT})",
                "cue_strip_punct": os.environ.get("BENCH_CUE_STRIP_PUNCT") == "1",
                "cues_per_size": N_CUES,
                "git_head": git,
                "host": {"platform": platform.platform(), "cpus": os.cpu_count(), "python": platform.python_version()},
                "time": time.strftime("%Y-%m-%dT%H:%M:%SZ", time.gmtime()),
                "results": results,
            },
            indent=2,
        )
    )
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
