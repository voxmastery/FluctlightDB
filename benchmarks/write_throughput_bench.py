"""Write throughput vs store size on real conversation turns.

Fills an embedded store (``connect_embedded``, no embeddings model, no network) with real
LoCoMo or LongMemEval-S turns and times every ``experience()`` call. Reports per-write
median / p95 / mean in windows of the write index (writes 0-1k, 1k-2k, ...), total time,
gate rejections, the number of stored engrams, a hash of the stored engrams and, after the
fill, the ordered ``activate(cue, limit=8)`` results for a fixed set of cues so two builds
can be compared for identical stored content and identical recall results.

Turn construction is the one in ``benchmarks/recall_latency_bench.py`` (LoCoMo
"speaker: text" in session order, cycled when more than 5,882 writes are requested;
LongMemEval-S "role: content" over each haystack session once, file order).

Hashes (engram ids are random per store, so nothing below uses them):
  content_sha256    ordered (content, context, salience, separation_index, encoded_at_tick,
                    encoded_at_stage) of every stored engram, store order.
  structure_sha256  ordered neuron / ec_neuron / dg_neuron id lists of every stored engram.
  recall_sha256     ordered (sha1(content)[:12], activation rounded to 6 dp) of every
                    result of every cue.

``--timeout-s`` bounds the fill: the run stops at the first write that finishes past the
budget and records where it stopped (recall is still measured on what was stored so far,
marked partial). A single native ``experience()`` call cannot be interrupted from Python,
so a write that itself hangs is bounded by running the harness under ``timeout(1)``; for
that case every completed window is also appended to ``<json-out>.progress.jsonl`` (window
stats + per-write ms), so a killed run still leaves its data and the last completed write.

Usage:
  python benchmarks/write_throughput_bench.py --dataset locomo --max-writes 5882 \
      --timeout-s 1500 --json-out /tmp/w.json
Set FLUCTLIGHT_STAGE_TIMERS=1 with a build that records write stages ("w.*" keys from
``take_stage_timings``) to also get per-stage medians per window.
"""
from __future__ import annotations

import argparse
import hashlib
import json
import os
import platform
import statistics
import subprocess
import sys
import time
from importlib import metadata
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent))
from recall_latency_bench import (  # noqa: E402  (shared turn construction)
    distinct_punctuated,
    find_data,
    git_rev,
    lme_turns_and_cues,
    locomo_turns_and_cues,
    loadavg,
    pct,
    remove_store,
    sha256,
)


def stats(xs: list[float]) -> dict:
    if not xs:
        return {}
    return {
        "n": len(xs),
        "median": round(statistics.median(xs), 3),
        "p95": round(pct(xs, 0.95), 3),
        "mean": round(statistics.fmean(xs), 3),
        "max": round(max(xs), 3),
        "sum_s": round(sum(xs) / 1000, 3),
    }


def uptime() -> str:
    try:
        return subprocess.check_output(["uptime"], text=True).strip()
    except Exception:
        return ""


def store_hashes(b) -> dict:
    snap = json.loads(b.export_snapshot())
    engrams = snap.get("engrams") or []
    hc = hashlib.sha256()
    hs = hashlib.sha256()
    for e in engrams:
        ep = e.get("episode") or {}
        hc.update(json.dumps([ep.get("content"), ep.get("context"), e.get("salience"),
                              e.get("separation_index"), e.get("encoded_at_tick"),
                              e.get("encoded_at_stage")]).encode())
        hc.update(b"\n")
        hs.update(json.dumps([e.get("neurons"), e.get("ec_neurons"), e.get("dg_neurons")]).encode())
        hs.update(b"\n")
    return {"engrams": len(engrams), "content_sha256": hc.hexdigest(),
            "structure_sha256": hs.hexdigest()}


def main() -> int:
    ap = argparse.ArgumentParser(description=__doc__.split("\n\n")[0])
    ap.add_argument("--dataset", choices=["locomo", "lme"], required=True)
    ap.add_argument("--data", default=None)
    ap.add_argument("--max-writes", type=int, default=5882)
    ap.add_argument("--window", type=int, default=1000)
    ap.add_argument("--timeout-s", type=float, default=1500)
    ap.add_argument("--cues", type=int, default=100)
    ap.add_argument("--limit", type=int, default=8)
    ap.add_argument("--no-recall", action="store_true")
    ap.add_argument("--label", default="")
    ap.add_argument("--store-root", default="/tmp/fl-write-throughput")
    ap.add_argument("--keep-store", action="store_true")
    ap.add_argument("--json-out", type=Path, required=True)
    ap.add_argument("--raw-out", type=Path, default=None,
                    help="optional raw per-write ms list + per-cue results")
    args = ap.parse_args()

    path = find_data(args.dataset, args.data)
    turns, all_cues = (locomo_turns_and_cues if args.dataset == "locomo" else lme_turns_and_cues)(path)
    cues = distinct_punctuated(all_cues, args.cues)
    pool, note = turns, None
    if len(pool) < args.max_writes:
        reps = args.max_writes // len(pool) + 1
        pool = pool * reps
        note = f"cycled {len(turns)} real turns x{reps} to reach {args.max_writes}"

    from fluctlightdb import connect_embedded

    out: dict = {
        "harness": "benchmarks/write_throughput_bench.py",
        "label": args.label,
        "dataset": args.dataset,
        "data_path": str(path),
        "data_sha256": sha256(path),
        "turns_available": len(turns),
        "note": note,
        "max_writes": args.max_writes,
        "timeout_s": args.timeout_s,
        "cues": {"n": len(cues), "sha256": hashlib.sha256("\n".join(cues).encode()).hexdigest()},
        "git_head": git_rev(),
        "versions": {p: metadata.version(p) for p in ("fluctlightdb", "fluctlightdb-native")},
        "native_module": __import__("fluctlightdb_native").__file__,
        "python": platform.python_version(),
        "cpu_count": os.cpu_count(),
        "started_at": time.strftime("%Y-%m-%dT%H:%M:%S%z"),
        "uptime_before": uptime(),
        "load_before": loadavg(),
    }
    store = Path(args.store_root) / f"{args.dataset}_{args.max_writes}_{os.getpid()}"
    remove_store(store)
    store.parent.mkdir(parents=True, exist_ok=True)
    b = connect_embedded(str(store))
    out["env_after_connect"] = {k: v for k, v in os.environ.items() if k.startswith("FLUCTLIGHT_")}
    native = getattr(b, "_brain", None)
    take = getattr(native, "take_stage_timings", None)
    staged = os.environ.get("FLUCTLIGHT_STAGE_TIMERS") == "1" and take is not None
    if take:
        take()

    per_write: list[float] = []
    rejected: list[int] = []
    stages: list[dict] = []
    window_loads: list = []
    window_status: list = []
    slow_writes: list = []
    progress = args.json_out.with_name(args.json_out.name + ".progress.jsonl")
    progress.write_text("")
    t0 = time.perf_counter()
    stopped = None
    for i in range(args.max_writes):
        t = time.perf_counter()
        r = b.experience(pool[i])
        per_write.append((time.perf_counter() - t) * 1000)
        if r.get("gate_rejected"):
            rejected.append(i)
        if staged:
            stages.append({k: int(v) for k, v in take().items() if k.startswith("w.")})
            if per_write[-1] > 200:
                slow_writes.append({"write": i, "ms": round(per_write[-1], 3),
                                    "stages_ms": {k: round(v / 1e6, 3) for k, v in stages[-1].items()}})
        if (i + 1) % args.window == 0:
            window_loads.append(loadavg())
            try:
                st = b.status()
                window_status.append({k: st.get(k) for k in ("engrams", "synapses", "stage")})
            except Exception as e:  # informational only
                window_status.append({"error": str(e)})
            with progress.open("a") as pf:
                seg = per_write[-args.window:]
                pf.write(json.dumps({"writes_done": i + 1, "elapsed_s": round(time.perf_counter() - t0, 3),
                                     "at": time.strftime("%Y-%m-%dT%H:%M:%S%z"), "load": window_loads[-1],
                                     **stats(seg), "per_write_ms": [round(x, 3) for x in seg]}) + "\n")
            print(f"[{args.dataset}] {i + 1} writes {time.perf_counter() - t0:.1f}s "
                  f"last-window median {statistics.median(per_write[-args.window:]):.2f} ms "
                  f"load {window_loads[-1]}", flush=True)
        if args.timeout_s and time.perf_counter() - t0 > args.timeout_s:
            stopped = i + 1
            break
    total_s = time.perf_counter() - t0
    out["fill"] = {
        "completed": stopped is None,
        "writes_done": len(per_write),
        "stopped_at_write": stopped,
        "total_s": round(total_s, 3),
        "gate_rejected": len(rejected),
        "all": stats(per_write),
    }
    windows = []
    for w0 in range(0, len(per_write), args.window):
        seg = per_write[w0:w0 + args.window]
        row = {"writes": f"{w0}-{w0 + len(seg)}", **stats(seg),
               "gate_rejected": sum(1 for x in rejected if w0 <= x < w0 + len(seg)),
               "load_at_end": window_loads[w0 // args.window] if w0 // args.window < len(window_loads) else loadavg(),
               "status_at_end": window_status[w0 // args.window] if w0 // args.window < len(window_status) else None}
        if staged:
            keys = sorted({k for s in stages[w0:w0 + len(seg)] for k in s})
            row["stage_median_ms"] = {
                k: round(statistics.median([s.get(k, 0) for s in stages[w0:w0 + len(seg)]]) / 1e6, 4)
                for k in keys}
            row["stage_mean_ms"] = {
                k: round(statistics.fmean([s.get(k, 0) for s in stages[w0:w0 + len(seg)]]) / 1e6, 4)
                for k in keys}
        windows.append(row)
    out["windows"] = windows
    if staged:
        out["slow_writes_over_200ms"] = slow_writes
    out["uptime_after_fill"] = uptime()

    t = time.perf_counter()
    out["store"] = store_hashes(b)
    out["store"]["hash_s"] = round(time.perf_counter() - t, 2)
    try:
        st = b.status()
        out["store"]["status"] = {k: st[k] for k in ("engrams", "synapses") if k in st}
    except Exception as e:
        out["store"]["status_error"] = str(e)

    per_cue = []
    if not args.no_recall:
        hr = hashlib.sha256()
        rms = []
        for cue in cues:
            t = time.perf_counter()
            res = b.activate(cue, limit=args.limit)
            rms.append((time.perf_counter() - t) * 1000)
            top = [[hashlib.sha1(((x.get("episode") or {}).get("content") or "").encode()).hexdigest()[:12],
                    round(float(x.get("activation") or 0.0), 6)]
                   for x in (res.get("recalls") or [])]
            hr.update(json.dumps(top).encode())
            per_cue.append({"cue": cue, "top": top})
        out["recall"] = {"partial_store": stopped is not None, "cues": len(cues),
                         "recall_sha256": hr.hexdigest(), "ms": stats(rms),
                         "load_after": loadavg()}
    out["uptime_after"] = uptime()
    out["finished_at"] = time.strftime("%Y-%m-%dT%H:%M:%S%z")
    del b
    if not args.keep_store:
        remove_store(store)
    args.json_out.write_text(json.dumps(out, indent=2))
    if args.raw_out:
        args.raw_out.write_text(json.dumps({"per_write_ms": [round(x, 4) for x in per_write],
                                            "gate_rejected_idx": rejected, "per_cue": per_cue}))
    print(json.dumps({"fill": out["fill"], "store": out["store"],
                      "recall": out.get("recall", {}).get("recall_sha256")}), flush=True)
    return 0


if __name__ == "__main__":
    sys.exit(main())
