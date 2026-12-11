#!/usr/bin/env python3
"""Collect the 2026-12-09 latency diagnosis JSONs into one summary (no hand-entered numbers)."""
import json
from pathlib import Path

H = Path(__file__).resolve().parent
runs = {
    "before_fix_raw_cues": "bench_latency_2026-12-09_raw_cues.json",
    "before_fix_stripped_cues_control": "bench_latency_2026-12-09_stripped_cues.json",
    "after_fix_raw_cues": "bench_latency_2026-12-09_after_fix_raw_cues.json",
}
out = {"latency": {}, "recall": {}, "profile_top3": {}}
for label, f in runs.items():
    for r in json.loads((H / f).read_text())["results"]:
        if not r.get("available"):
            continue
        st = r["stage_timers"]
        out["latency"].setdefault(f'{r["dataset"]}_{r["size"]}', {})[label] = {
            "median_ms": round(r["median_ms"], 2),
            "p95_ms": round(r["p95_ms"], 2),
            "engrams_scored_median": st["hyb.n_engram_refs"]["median"],
            "fts_candidates_median": st.get("n_candidates_raw", {}).get("median"),
            "score_candidates_ms_median": round(st["hyb.score_candidates"]["median"], 2),
            "fts_candidate_fetch_ms_median": round(st["fts_candidate_fetch"]["median"], 2),
            "graph_spread_ms_median": round(st["hyb.graph_spread"]["median"], 2),
            "engram_filter_scan_ms_median": round(st["hyb.engram_filter_scan"]["median"], 2),
            "source": f,
        }
for label, f in {"activate_before_fix": "locomo_activate_recall_2026-12-09_before_fix.json",
                 "activate_after_fix": "locomo_activate_recall_2026-12-09_after_fix.json"}.items():
    d = json.loads((H / f).read_text())
    out["recall"][label] = {"mean_per_question_pct": {k: round(v * 100, 2) for k, v in d["recall_at_k_mean_per_question"].items()},
                            "pooled_spans_pct": {k: round(v * 100, 2) for k, v in d["recall_at_k_pooled_spans"].items()},
                            "questions": d["questions"], "source": f}
d = json.loads((H / "locomo_engine_maxsim_2026-12-09_after_fix.json").read_text())
out["recall"]["chorus_maxsim_after_fix"] = {"recall_at_k": d.get("recall_at_k"), "source": "locomo_engine_maxsim_2026-12-09_after_fix.json"}
for p in sorted((H / "profile_2026-12-09").glob("perf_top10_*.json")):
    d = json.loads(p.read_text())
    out["profile_top3"][f'{d["dataset"]}_{d["size"]}'] = [
        {"self_pct": t["self_pct"], "self_ms_per_recall": round(t["self_ms_per_recall"], 2), "symbol": t["symbol"][:120]} for t in d["top"][:3]]
(H / "latency_diagnosis_2026-12-09_summary.json").write_text(json.dumps(out, indent=2))
for k, v in out["latency"].items():
    print(k, {lab: (x["median_ms"], x["p95_ms"], x["engrams_scored_median"]) for lab, x in v.items()})
