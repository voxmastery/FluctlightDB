#!/usr/bin/env python3
"""LoCoMo evidence recall through the hybrid ``activate()`` path (the path that uses the
FTS5 sidecar candidate fetch).

The frozen public LoCoMo numbers (72.6% @5 / 96.8% @150) come from the CHORUS MaxSim
lane (benchmarks/locomo_engine_maxsim.py), which does not call the FTS5 sidecar. This
script measures the lane the FTS5 cue fix actually changes, so before/after can be
compared on identical inputs.

Protocol (honest raw, no neighbour expansion): one fresh on-disk brain per conversation
(``FluctlightBrain.connect_brain``), one memory per turn with ``context=dia_id``, no
embeddings. Each question is a cue for ``activate(question, limit=50)``; a gold dia_id
counts only if that exact turn is in the top-k. Reports mean per-question recall and
pooled span recall at k = 5, 10, 20, 50, plus recall latency.

Usage:
  python trial/logs/locomo_activate_recall.py --locomo /path/locomo10.json --out trial/logs/x.json
"""

from __future__ import annotations

import argparse
import json
import os
import shutil
import statistics
import subprocess
import sys
import tempfile
import time
from pathlib import Path

ROOT = Path(__file__).resolve().parents[2]
KS = (5, 10, 20, 50)


def norm_evidence(ev) -> list[str]:
    out = []
    for e in ev or []:
        for part in str(e).replace(",", ";").split(";"):
            part = part.strip()
            if part:
                out.append(part)
    return out


def main() -> int:
    ap = argparse.ArgumentParser()
    ap.add_argument("--locomo", required=True)
    ap.add_argument("--out", required=True)
    args = ap.parse_args()
    sys.path.insert(0, str(ROOT / "sdks" / "python"))
    from fluctlightdb.brain import FluctlightBrain  # noqa: WPS433

    data = json.loads(Path(args.locomo).read_text())
    per_q: dict[int, list[float]] = {k: [] for k in KS}
    pooled_hit = {k: 0 for k in KS}
    pooled_total = 0
    lat: list[float] = []
    n_questions = 0
    t_start = time.time()
    for ci, conv in enumerate(data):
        c = conv["conversation"]
        tmp = Path(tempfile.mkdtemp(prefix=f"fl_locomo_{ci}_"))
        try:
            brain = FluctlightBrain.connect_brain(str(tmp / "c.brain"))
            n = 1
            while f"session_{n}" in c:
                date = c.get(f"session_{n}_date_time", "")
                for t in c[f"session_{n}"]:
                    text = (t.get("text") or "").strip()
                    if text:
                        brain.experience(f"[{date}] {t.get('speaker', '')}: {text}",
                                         context=str(t.get("dia_id", "")), salience=0.6)
                n += 1
            for qa in conv.get("qa", []):
                q = (qa.get("question") or "").strip()
                gold = set(norm_evidence(qa.get("evidence")))
                if not q or not gold:
                    continue
                n_questions += 1
                t0 = time.perf_counter()
                out = brain.activate(q, limit=max(KS))
                lat.append((time.perf_counter() - t0) * 1000.0)
                got = [((r.get("episode") or {}).get("context") or "") for r in out.get("recalls", [])]
                pooled_total += len(gold)
                for k in KS:
                    top = set(got[:k])
                    hit = len(gold & top)
                    per_q[k].append(hit / len(gold))
                    pooled_hit[k] += hit
        finally:
            shutil.rmtree(tmp, ignore_errors=True)
        print(f"conv {ci}: cumulative @5 {statistics.fmean(per_q[5]):.4f}", flush=True)

    git = subprocess.run(["git", "-C", str(ROOT), "rev-parse", "HEAD"], capture_output=True, text=True).stdout.strip()
    res = {
        "benchmark": "locomo_activate_evidence_recall",
        "protocol": "honest-raw-no-expansion; activate(question, limit=50); no embeddings; one brain per conversation",
        "git_head": git,
        "conversations": len(data),
        "questions": n_questions,
        "gold_spans": pooled_total,
        "recall_at_k_mean_per_question": {str(k): statistics.fmean(per_q[k]) for k in KS},
        "recall_at_k_pooled_spans": {str(k): pooled_hit[k] / pooled_total for k in KS},
        "latency_ms": {"median": statistics.median(lat), "p95": sorted(lat)[int(0.95 * (len(lat) - 1))]},
        "wall_s": time.time() - t_start,
        "env": {k: os.environ.get(k) for k in sorted(os.environ) if k.startswith("FLUCTLIGHT_")},
    }
    Path(args.out).write_text(json.dumps(res, indent=2))
    print(json.dumps({k: res[k] for k in ("questions", "recall_at_k_mean_per_question", "latency_ms")}, indent=1))
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
