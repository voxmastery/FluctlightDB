#!/usr/bin/env python3
"""Summarise `perf report` self time into JSON: top-N symbols with % and ms per recall.

Usage: perf_top10.py <perf> <perf.data> <bench_json> <out_json> [N]
bench_json is the --one output of bench_latency.py for the same run (gives n_cues).
"""
import json, re, subprocess, sys

perf, data, bench, out = sys.argv[1:5]
top_n = int(sys.argv[5]) if len(sys.argv) > 5 else 10
rep = subprocess.run([perf, "report", "-i", data, "--no-children", "--sort", "symbol", "--stdio",
                      "-F", "overhead,sample,sym"], capture_output=True, text=True).stdout
hdr = subprocess.run([perf, "report", "-i", data, "--header-only"], capture_output=True, text=True).stdout
rows = []
for line in rep.splitlines():
    m = re.match(r"\s*([\d.]+)%\s+(\d+)\s+\[(.)\]\s+(.*?)\s*$", line)
    if m:
        rows.append((float(m.group(1)), int(m.group(2)), m.group(3), m.group(4)))
rows.sort(key=lambda r: -r[1])
names = subprocess.run(["rustfilt"], input="\n".join(r[3] for r in rows), capture_output=True, text=True).stdout.splitlines()
b = json.load(open(bench))
freq = 1999.0
total_samples = sum(r[1] for r in rows)
recalls = b["n_cues"]
res = {
    "perf_data": data, "dataset": b["dataset"], "size": b["size"], "recalls_profiled": recalls,
    "sample_hz": freq, "total_samples": total_samples,
    "profiled_wall_ms_per_recall_est": total_samples / freq * 1000 / recalls,
    "bench_median_ms": b["median_ms"], "bench_p95_ms": b["p95_ms"],
    "note": "perf attached only during the recall loop (after ingest); stage timers off; self time (--no-children)",
    "top": [
        {"rank": i + 1, "self_pct": r[0], "samples": r[1], "space": "kernel" if r[2] == "k" else "user",
         "self_ms_per_recall": r[1] / freq * 1000 / recalls, "symbol": names[i] if i < len(names) else r[3]}
        for i, r in enumerate(rows[:top_n])
    ],
}
json.dump(res, open(out, "w"), indent=2)
for t in res["top"]:
    print(f'{t["rank"]:2d} {t["self_pct"]:6.2f}% {t["self_ms_per_recall"]:8.3f} ms  {t["symbol"][:150]}')
print("est ms/recall", round(res["profiled_wall_ms_per_recall_est"], 2), "bench median", round(b["median_ms"], 2))
