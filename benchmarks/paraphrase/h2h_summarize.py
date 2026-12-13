"""Merge h2h_mem0.py raw runs into one compact results JSON (exact measured values, no derived claims
beyond min/max/median across repeats)."""
import argparse, hashlib, json, statistics
from pathlib import Path

HERE = Path(__file__).resolve().parent


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--raw-dir", required=True)
    ap.add_argument("--out", required=True)
    ap.add_argument("--meta", help="JSON file with run metadata (hardware, vector cache sha256, date)")
    a = ap.parse_args()
    runs = [json.loads(f.read_text()) for f in sorted(Path(a.raw_dir).glob("*.json"))]
    groups = {}
    for r in runs:
        groups.setdefault(f"{r['system']}|{r['cues']}|{r['embed']}", []).append(r)
    table, per_cue = {}, {}
    for k, rs in sorted(groups.items()):
        rs.sort(key=lambda r: r["rep"])
        hits = [r["hit_at_5"] for r in rs]
        table[k] = {
            "runs": len(rs), "n": rs[0]["n"], "hit_at_5_per_run": hits,
            "hit_at_5_median": statistics.median(hits), "hit_at_5_min": min(hits), "hit_at_5_max": max(hits),
            "recall_p50_ms_per_run": [r["recall"]["p50_ms"] for r in rs],
            "recall_p95_ms_per_run": [r["recall"]["p95_ms"] for r in rs],
            "write_p50_ms_per_run": [r["write"]["p50_ms"] for r in rs],
            "write_p95_ms_per_run": [r["write"]["p95_ms"] for r in rs],
            "write_calls_per_run": rs[0]["write"]["n"], "recall_calls_per_run": rs[0]["recall"]["n"],
            "disk_bytes_total_per_run": [r["disk_bytes_total"] for r in rs],
            "extra_run1": rs[0]["extra"], "versions": rs[0]["versions"],
            "uptime_before_per_run": [r["uptime_before"] for r in rs],
        }
        for row in rs[0]["rows"]:
            per_cue.setdefault(row["id"], {})[k] = row["rank"]
    meta = json.loads(Path(a.meta).read_text()) if a.meta else {}
    out = {"benchmark": "M1 head-to-head: FluctlightDB vs Mem0 OSS on paraphrase cues_v1 (hit@5)",
           "cues_sha256": hashlib.sha256((HERE / "cues_v1.json").read_bytes()).hexdigest(), **meta,
           "results": table, "gold_rank_per_cue_run1": dict(sorted(per_cue.items()))}
    head = {k: v for k, v in out.items() if k != "gold_rank_per_cue_run1"}
    txt = json.dumps(head, indent=1)[:-2] + ',\n "gold_rank_per_cue_run1": {\n'
    txt += ",\n".join(f"  {json.dumps(k)}: {json.dumps(v)}" for k, v in out["gold_rank_per_cue_run1"].items())
    txt += "\n }\n}\n"
    json.loads(txt)
    Path(a.out).write_text(txt)
    for k, v in table.items():
        print(k, v["hit_at_5_per_run"], v["recall_p50_ms_per_run"], v["recall_p95_ms_per_run"],
              v["write_p50_ms_per_run"], v["write_p95_ms_per_run"], v["disk_bytes_total_per_run"])


if __name__ == "__main__":
    main()
