"""Render the compact result JSON as a markdown side-by-side table (stdout)."""
import json, sys

r = json.load(open(sys.argv[1]))
src = sys.argv[1]
LABEL = {"fl_default": "FluctlightDB default path (no vectors)",
         "fl_vectors": "FluctlightDB + semantic_vector (multi-qa-mpnet-base-dot-v1)",
         "mem0": "Mem0 OSS local (Qdrant on disk, HF multi-qa-mpnet-base-dot-v1, infer=False)"}
print("| System | Cues | hit@5 | Versions | Query mean (ms) | load avg before / after |")
print("|---|---|---|---|---|---|")
for k, v in r["systems"].items():
    t = v["timing"]
    q = t.get("query_ms_mean", t.get("query_ms_mean_incl_embedding"))
    la = lambda s: s.split("load average:")[-1].strip()
    name = LABEL.get(k.split("__")[0], k) + (" — CONTROL: original questions" if "__control" in k else "")
    print(f"| {name} | {v['n']} | {v['hit_at_5']}/{v['n']} ({100*v['hit_at_5_rate']:.0f}%) | "
          f"{', '.join(f'{a} {b}' for a, b in v['versions'].items())} | {q} | {la(v['uptime_before'])} / {la(v['uptime_after'])} |")
print(f"\nSource: `{src}`")
