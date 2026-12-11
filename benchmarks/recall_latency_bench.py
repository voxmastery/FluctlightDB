"""Recall latency at scale on real conversation turns (milestone M2 harness).

Builds an embedded store (``connect_embedded``) from real LoCoMo or LongMemEval-S
turns, then times ``activate(cue, limit=8)`` over distinct natural-language
questions from the same dataset. Every timed cue contains punctuation
(``? ' , " * : ( ) -``), because question-style cues are what real agents send and
what used to break the FTS5 candidate query.

Protocol (kept identical to the 2026-12-08 trial baseline so numbers compare):
  1. ``experience(turn)`` for the first N turns (fill; wall time recorded).
  2. 200 further ``experience(turn)`` calls, each timed (write latency).
  3. 200 ``activate(cue, limit=8)`` calls on 200 *distinct* cues, each timed.
     Distinct cues matter: the activation cache answers a repeated cue in ~0.04 ms.
  ``os.getloadavg()`` is recorded before the fill, before and after the recall loop.

Data (no download; pass paths or rely on the defaults below):
  LoCoMo        locomo10.json (snap-research/locomo). Turn text = "Speaker: text",
                sessions in order. Cues = QA questions. 5,882 turns in total, so
                10k is reached by cycling the real turns (recorded in the output).
  LongMemEval-S longmemeval_s_cleaned.json. Turn text = "role: content" from every
                haystack session (each session id once, file order). Cues = questions.

Usage:
  python benchmarks/recall_latency_bench.py --dataset locomo --sizes 1000,5500,10000 \
      --json-out /tmp/locomo_latency.json
  python benchmarks/recall_latency_bench.py --dataset lme --sizes 1000,5000,10000 ...

Set FLUCTLIGHT_STAGE_TIMERS=1 to also collect per-stage recall timings (native build
with ``take_stage_timings``); they add a little overhead, so do not mix timed and
staged runs in one comparison.
"""
from __future__ import annotations

import argparse
import hashlib
import json
import os
import platform
import re
import shutil
import statistics
import subprocess
import sys
import time
from importlib import metadata
from pathlib import Path

PUNCT = set("?',\"*:()-")
DEFAULT_DATA = {
    "locomo": [
        os.environ.get("LOCOMO_DATA", ""),
        "/tmp/locomo/locomo10.json",
        "/workspace/fl-evals/data/locomo10.json",
        "/workspace/verify-v0522/data/locomo10.json",
    ],
    "lme": [
        os.environ.get("LONGMEMEVAL_DATA", ""),
        "/workspace/fl-evals/data/lme/longmemeval_s_cleaned.json",
    ],
}


def find_data(ds: str, explicit: str | None) -> Path:
    for cand in ([explicit] if explicit else []) + DEFAULT_DATA[ds]:
        if cand and Path(cand).is_file():
            return Path(cand)
    raise SystemExit(f"{ds} data not found; pass --data (tried {DEFAULT_DATA[ds]})")


def sha256(path: Path) -> str:
    h = hashlib.sha256()
    with path.open("rb") as f:
        for chunk in iter(lambda: f.read(1 << 20), b""):
            h.update(chunk)
    return h.hexdigest()


def locomo_turns_and_cues(path: Path) -> tuple[list[str], list[str]]:
    data = json.loads(path.read_text())
    if isinstance(data, dict):
        data = list(data.values())
    turns: list[str] = []
    cues: list[str] = []
    for item in data:
        conv = item.get("conversation") or {}
        sess = sorted(
            (k for k in conv if re.fullmatch(r"session_\d+", k) and isinstance(conv[k], list)),
            key=lambda k: int(k.split("_")[1]),
        )
        for k in sess:
            for t in conv[k]:
                text = (t.get("text") or "").strip() if isinstance(t, dict) else ""
                if text:
                    turns.append(f"{t.get('speaker') or 'user'}: {text}")
        for qa in item.get("qa") or []:
            q = (qa.get("question") or "").strip() if isinstance(qa, dict) else ""
            if q:
                cues.append(q)
    return turns, cues


def lme_turns_and_cues(path: Path) -> tuple[list[str], list[str]]:
    data = json.loads(path.read_text())
    turns: list[str] = []
    cues: list[str] = []
    seen_sessions: set[str] = set()
    for q in data:
        cues.append((q.get("question") or "").strip())
        for sid, sess in zip(q.get("haystack_session_ids") or [], q.get("haystack_sessions") or []):
            if sid in seen_sessions:
                continue
            seen_sessions.add(sid)
            for t in sess:
                text = (t.get("content") or "").strip()
                if text:
                    turns.append(f"{t.get('role') or 'user'}: {text}")
    return turns, cues


def distinct_punctuated(cues: list[str], n: int) -> list[str]:
    out, seen = [], set()
    for c in cues:
        if c and c not in seen and any(ch in PUNCT for ch in c):
            seen.add(c)
            out.append(c)
        if len(out) == n:
            break
    if len(out) < n:
        raise SystemExit(f"only {len(out)} distinct punctuated cues available, need {n}")
    return out


def pct(xs: list[float], p: float) -> float:
    xs = sorted(xs)
    k = (len(xs) - 1) * p
    f = int(k)
    c = min(f + 1, len(xs) - 1)
    return xs[f] + (xs[c] - xs[f]) * (k - f)


def summary(xs: list[float]) -> dict:
    return {
        "median": round(statistics.median(xs), 3),
        "p95": round(pct(xs, 0.95), 3),
        "mean": round(statistics.fmean(xs), 3),
        "min": round(min(xs), 3),
        "max": round(max(xs), 3),
    }


def loadavg() -> list[float]:
    return [round(x, 2) for x in os.getloadavg()]


def git_rev() -> str | None:
    try:
        return subprocess.check_output(
            ["git", "rev-parse", "HEAD"], cwd=Path(__file__).resolve().parent, text=True
        ).strip()
    except Exception:
        return None


def remove_store(store: Path) -> None:
    """A store path is a file prefix (``<path>.flct.*``, ``<path>.lock``), not a dir."""
    shutil.rmtree(store, ignore_errors=True)
    for f in store.parent.glob(store.name + ".*"):
        f.unlink(missing_ok=True)


def run_size(ds: str, turns: list[str], cues: list[str], n: int, args) -> dict:
    from fluctlightdb import connect_embedded

    need = n + args.writes
    note = None
    pool = turns
    if len(pool) < need:
        reps = need // len(pool) + 1
        pool = pool * reps
        note = f"cycled real turns x{reps} to reach {n}+{args.writes}"
    store = Path(args.store_root) / f"{ds}_{n}_{os.getpid()}"
    remove_store(store)
    store.parent.mkdir(parents=True, exist_ok=True)
    b = connect_embedded(str(store))
    native = getattr(b, "_brain", None)
    take_stages = getattr(native, "take_stage_timings", None)
    staged = os.environ.get("FLUCTLIGHT_STAGE_TIMERS") == "1" and take_stages is not None

    res: dict = {"store_target": n, "note": note, "load_before_fill": loadavg()}
    t0 = time.perf_counter()
    for i in range(n):
        b.experience(pool[i])
        if (i + 1) % 1000 == 0:
            print(f"[{ds} {n}] fill {i + 1} {time.perf_counter() - t0:.1f}s", flush=True)
        if args.fill_timeout_s and time.perf_counter() - t0 > args.fill_timeout_s:
            # Writes are not what this harness measures; do not time recall on a
            # store that did not reach its target size.
            res["fill_completed"] = False
            res["fill_stopped_at"] = i + 1
            res["fill_s"] = round(time.perf_counter() - t0, 1)
            res["_per_cue"] = []
            del b
            if not args.keep_store:
                remove_store(store)
            return res
    res["fill_s"] = round(time.perf_counter() - t0, 1)
    res["fill_completed"] = True

    w = []
    for i in range(n, n + args.writes):
        t = time.perf_counter()
        b.experience(pool[i])
        w.append((time.perf_counter() - t) * 1000)
    res["write_ms"] = summary(w)

    if take_stages:
        take_stages()  # drop anything recorded during writes
    res["load_before_recall"] = loadavg()
    r: list[float] = []
    per_cue = []
    stages: dict[str, list[int]] = {}
    for cue in cues:
        t = time.perf_counter()
        out = b.activate(cue, limit=args.limit)
        r.append((time.perf_counter() - t) * 1000)
        recalls = out.get("recalls") or []
        per_cue.append(
            {
                "cue": cue,
                "ms": round(r[-1], 3),
                # engram ids are random per store, so identify results by content
                # (comparable across builds/runs) plus the activation score.
                "top": [
                    [hashlib.sha1(((x.get("episode") or {}).get("content") or "").encode()).hexdigest()[:12],
                     round(float(x.get("activation") or 0.0), 6)]
                    for x in recalls
                ],
            }
        )
        if staged:
            for k, v in take_stages().items():
                stages.setdefault(k, []).append(int(v))
    res["load_after_recall"] = loadavg()
    res["recall_ms"] = summary(r)
    res["recall_calls"] = len(r)
    res["distinct_cues"] = len(set(cues))
    if staged:
        res["stage_median"] = {
            k: (round(statistics.median(v) / 1e6, 3) if not k.startswith(("n_", "hyb.n_", "has_")) else statistics.median(v))
            for k, v in stages.items()
        }
        res["stage_counts"] = {k: len(v) for k, v in stages.items()}
    try:
        st = b.status()
        res["status"] = {k: st[k] for k in ("engrams", "synapses") if k in st}
    except Exception as e:  # status is informational only
        res["status_error"] = str(e)
    res["_per_cue"] = per_cue
    del b
    if not args.keep_store:
        remove_store(store)
    return res


def main() -> int:
    ap = argparse.ArgumentParser(description=__doc__.split("\n\n")[0])
    ap.add_argument("--dataset", choices=["locomo", "lme"], required=True)
    ap.add_argument("--data", default=None, help="path to locomo10.json / longmemeval_s_cleaned.json")
    ap.add_argument("--sizes", default="1000,5500,10000")
    ap.add_argument("--cues", type=int, default=200)
    ap.add_argument("--writes", type=int, default=200)
    ap.add_argument("--limit", type=int, default=8)
    ap.add_argument("--label", default="")
    ap.add_argument("--store-root", default="/tmp/fl-recall-latency")
    ap.add_argument("--keep-store", action="store_true")
    ap.add_argument("--fill-timeout-s", type=float, default=0,
                    help="stop filling after this many seconds and skip recall timing (0 = no limit)")
    ap.add_argument("--json-out", type=Path, required=True)
    ap.add_argument("--per-cue-out", type=Path, default=None, help="optional raw per-cue timings/top ids")
    args = ap.parse_args()

    path = find_data(args.dataset, args.data)
    turns, all_cues = (locomo_turns_and_cues if args.dataset == "locomo" else lme_turns_and_cues)(path)
    cues = distinct_punctuated(all_cues, args.cues)

    out = {
        "harness": "benchmarks/recall_latency_bench.py",
        "label": args.label,
        "dataset": args.dataset,
        "data_path": str(path),
        "data_sha256": sha256(path),
        "turns_available": len(turns),
        "cues": {"n": len(cues), "distinct": len(set(cues)), "all_punctuated": True,
                 "sha256": hashlib.sha256("\n".join(cues).encode()).hexdigest()},
        "limit": args.limit,
        "git_head": git_rev(),
        "versions": {p: metadata.version(p) for p in ("fluctlightdb", "fluctlightdb-native")},
        "native_module": __import__("fluctlightdb_native").__file__,
        "env": {k: v for k, v in os.environ.items() if k.startswith("FLUCTLIGHT_")},
        "python": platform.python_version(),
        "cpu_count": os.cpu_count(),
        "started_at": time.strftime("%Y-%m-%dT%H:%M:%S%z"),
        "runs": [],
    }
    per_cue = {}
    for n in [int(s) for s in args.sizes.split(",") if s]:
        res = run_size(args.dataset, turns, cues, n, args)
        per_cue[str(n)] = res.pop("_per_cue")
        out["runs"].append(res)
        print(json.dumps({"dataset": args.dataset, "n": n, "recall_ms": res.get("recall_ms"),
                          "fill_completed": res["fill_completed"],
                          "load": res.get("load_before_recall")}), flush=True)
        args.json_out.write_text(json.dumps(out, indent=2))
    out["env_after_connect"] = {k: v for k, v in os.environ.items() if k.startswith("FLUCTLIGHT_")}
    out["finished_at"] = time.strftime("%Y-%m-%dT%H:%M:%S%z")
    args.json_out.write_text(json.dumps(out, indent=2))
    if args.per_cue_out:
        args.per_cue_out.write_text(json.dumps(per_cue))
    return 0


if __name__ == "__main__":
    sys.exit(main())
