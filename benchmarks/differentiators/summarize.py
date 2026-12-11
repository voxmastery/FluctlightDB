#!/usr/bin/env python3
"""Fold raw D1/D2 outputs into one compact result JSON + Markdown table.

Usage:
  python summarize.py --artifacts DIR --pytest-log FILE --out-json X.json --out-md X.md \
      --d1 d1_n1000.json [d1_n5000.json ...] --d2 d2_n1000_nocache.json
"""
from __future__ import annotations

import argparse
import json
from pathlib import Path

D1_KEYS = ["n_turns", "n_questions", "write_total_s", "write_s_per_1k", "recall_ms_p50",
           "recall_ms_p95", "recall_ms_mean", "recall_at_5_any_evidence", "error_count", "pass",
           "python_net_call_total", "model_modules_loaded", "load_before_write",
           "load_before_recall"]


def main() -> None:
    ap = argparse.ArgumentParser()
    ap.add_argument("--artifacts", required=True)
    ap.add_argument("--d1", nargs="+", required=True)
    ap.add_argument("--d2", required=True)
    ap.add_argument("--pytest-log", required=True)
    ap.add_argument("--out-json", required=True)
    ap.add_argument("--out-md", required=True)
    args = ap.parse_args()
    art = Path(args.artifacts)

    d1_runs = []
    for f in args.d1:
        raw = json.loads((art / f).read_text())
        run = {"source": f, "n_requested": raw["n_requested"]}
        for mode in ("instrumented", "network_namespace"):
            m = raw.get(mode, {})
            run[mode] = {k: m[k] for k in D1_KEYS if k in m} or m
            if "isolation" in m:
                run[mode]["isolation"] = m["isolation"]
        d1_runs.append(run)
        competitors = raw["competitors"]
        versions = {k: raw[k] for k in ("fluctlightdb_version", "fluctlightdb_native_version", "python")}

    d2 = json.loads((art / args.d2).read_text())
    d2_compact = {k: d2[k] for k in ("n_turns", "n_questions", "entry_point", "activate_cache",
                                     "write_total_s", "write_flags", "status_before", "status_after",
                                     "sleep_s", "sleep_load_before", "sleep_load_after", "sleep_report")}
    d2_compact["recall_at_5_before"] = [r["recall_at_k"] for r in d2["recall_before"]]
    d2_compact["recall_at_5_after"] = [r["recall_at_k"] for r in d2["recall_after"]]
    d2_compact["recall_pass_s_before"] = [r["total_s"] for r in d2["recall_before"]]
    d2_compact["recall_pass_s_after"] = [r["total_s"] for r in d2["recall_after"]]
    d2_compact["recall_load_before_after"] = [d2["recall_before"][0]["load_before"],
                                              d2["recall_after"][-1]["load_after"]]
    d2_compact["source"] = args.d2

    tests = [ln.strip() for ln in Path(args.pytest_log).read_text().splitlines() if ln.strip()]

    out = {
        "date": "2026-12-11",
        "package": "fluctlightdb[native]==0.5.22 from PyPI (version equals branch Cargo/pyproject version)",
        "versions": versions,
        "dataset": "LoCoMo locomo10.json, first N turns in conversation/session order",
        "protocol_note": ("recall@5 here = share of LoCoMo questions (evidence fully inside the "
                          "ingested slice, max 200) where any evidence turn is in the top-5 of "
                          "FluctlightBrain.recall(); lexical/graph only, no embeddings. Not the "
                          "frozen full-LoCoMo protocol (72.6% @k=5) and not comparable to it."),
        "d1_zero_dependency": {"runs": d1_runs, "competitors": competitors},
        "d2_sleep_consolidation": d2_compact,
        "d2_tests": {"file": "sdks/python/tests/test_trust_audit.py", "pytest_runs": tests},
    }
    Path(args.out_json).write_text(json.dumps(out, indent=2) + "\n")

    md = ["# D1/D2 differentiator results (2026-12-11)", "",
          f"Package: {out['package']}. Python {versions['python']}.", "",
          f"> {out['protocol_note']}", "", "## D1 zero-dependency write + recall", "",
          "| N | mode | write s / 1k | recall p50 ms | recall p95 ms | recall@5 | errors | Python net calls | model modules | load (write start) |",
          "|---|---|---|---|---|---|---|---|---|---|"]
    for r in d1_runs:
        for mode in ("instrumented", "network_namespace"):
            m = r[mode]
            if "write_s_per_1k" not in m:
                md.append(f"| {r['n_requested']} | {mode} | not run: {m.get('reason', m)} |||||||")
                continue
            md.append(f"| {m['n_turns']} | {mode} | {m['write_s_per_1k']} | {m.get('recall_ms_p50')} | "
                      f"{m.get('recall_ms_p95')} | {m.get('recall_at_5_any_evidence')} | {m['error_count']} | "
                      f"{m['python_net_call_total']} | {m['model_modules_loaded'] or 'none'} | "
                      f"{m['load_before_write']} |")
    capped = [r["n_requested"] for r in d1_runs
              if r["instrumented"].get("n_turns", r["n_requested"]) < r["n_requested"]]
    if capped:
        md += ["", f"N requested {capped} exceeded the dataset: LoCoMo-10 has "
               f"{d1_runs[-1]['instrumented'].get('n_turns')} turns in total, so that row is the full dataset."]
    md += ["", "Competitors:", ""]
    for k, v in competitors.items():
        md.append(f"- {k}: {v['status']} ({v['reason']})")
    s = d2_compact
    md += ["", "## D2 sleep() consolidation", "",
           f"- store: {s['n_turns']} turns, {s['n_questions']} questions, cache={s['activate_cache']}",
           f"- write flags: {s['write_flags']}",
           f"- sleep(): {s['sleep_s']} s, report {s['sleep_report']}",
           f"- status before: {s['status_before']}",
           f"- status after: {s['status_after']}",
           f"- recall@5 before (2 passes): {s['recall_at_5_before']}; after: {s['recall_at_5_after']}",
           f"- load around recall passes: {s['recall_load_before_after']}",
           "", "## D2 tests", "", f"`{out['d2_tests']['file']}`:", ""]
    md += [f"- {t}" for t in tests]
    r5 = sorted({m[mode]["recall_at_5_any_evidence"] for m in d1_runs
                 for mode in ("instrumented", "network_namespace")
                 if "recall_at_5_any_evidence" in m[mode] and m[mode]["n_turns"] == s["n_turns"]}
                | set(s["recall_at_5_before"]))
    md += ["", "## Observations (from the numbers above)", "",
           f"- Same {s['n_turns']}-turn slice, separate processes, gave recall@5 values {r5}: "
           "results are not bit-identical across processes, so treat single-run differences of a "
           "few points as noise.",
           f"- One sleep() replayed {s['sleep_report']['replays']} of {s['status_before']['engrams']} "
           "engrams (replay limit 16 in sleep.rs) and left recall@5 unchanged; "
           f"semantic_centroids/core_memories stayed {s['status_after']['semantic_centroids']}/"
           f"{s['status_after']['core_memories']} (no caller vectors were supplied).",
           "- Code reading: sleep() does not call invalidate_activation_cache() in 0.5.22 "
           "(brain.rs / sleep.rs), so D2 runs with "
           "FLUCTLIGHT_ACTIVATE_CACHE=0 so the after-sleep pass is a real recall.",
           "- Recall trace: hits expose scores, lane, verified flag, provenance and trust_note; "
           "per-hit matched terms and graph path / concept id are not exposed (2 expectedFailure tests).",
           ]
    md.append("")
    md.append("Frozen reference numbers (different protocol, not re-measured here): "
              "LoCoMo recall 72.6% @k=5 and 96.8% @k=150; LongMemEval-S recall@8 93.4%.")
    md.append("")
    Path(args.out_md).write_text("\n".join(md))


if __name__ == "__main__":
    main()
