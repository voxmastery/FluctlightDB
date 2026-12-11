"""Vector-path recall latency on one store holding every LoCoMo turn (5,882 turns, 10 conversations).

The hit@5 protocol (run_paraphrase.py) builds one store per conversation (369-689 turns). This
script times activate() at full-LoCoMo size instead: all turns of all 10 conversations go into a
single embedded store, each with its precomputed vector (--vec-cache, see run_paraphrase.py), and
the 50 frozen paraphrase cues are queried with and without their vectors (limit=5).

It also records how many of the 50 gold turns land in the top 5 of this shared store. That is a
harder task than the per-conversation protocol (10x the distractors, other conversations included)
and is reported under its own name; it is not the M1 hit@5.
"""
import argparse, json, os, platform, shutil, subprocess, sys, tempfile, time
from pathlib import Path

HERE = Path(__file__).resolve().parent
sys.path.insert(0, str(HERE))
from run_paraphrase import VecCache, load, pct, uptime  # noqa: E402


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--locomo", default=os.environ.get("LOCOMO_DATA", "/tmp/locomo/locomo10.json"))
    ap.add_argument("--cues", default=str(HERE / "cues_v1.json"))
    ap.add_argument("--vec-cache", required=True)
    ap.add_argument("--label", default="")
    ap.add_argument("--repeats", type=int, default=3, help="passes over the 50 cues per mode")
    ap.add_argument("--json-out", required=True)
    a = ap.parse_args()
    from fluctlightdb import connect_embedded
    doc, turns = load(a.locomo, a.cues)
    vc = VecCache(a.vec_cache, doc, turns)
    tmp = Path(tempfile.mkdtemp(prefix="m1vlat_"))
    try:
        b = connect_embedded(str(tmp / "all"))
        by_text, n = {}, 0
        up0 = uptime()
        t0 = time.perf_counter()
        for cid, tl in turns.items():
            vecs = vc.turns[cid].tolist()
            for i, (dia, text) in enumerate(tl):
                b.experience(text, salience=0.5, semantic_vector=vecs[i])
                by_text.setdefault(text, []).append((cid, dia))
                n += 1
        b.sleep()
        ingest_s = time.perf_counter() - t0
        out = {"label": a.label, "store_turns": n, "ingest_s": round(ingest_s, 2), "uptime_after_ingest": uptime(),
               "uptime_before_ingest": up0, "modes": {}}
        for mode in ("vector", "no_vector"):
            q_ms, hits = [], 0
            up_b = uptime()
            for rep in range(a.repeats):
                for c in doc["cues"]:
                    qv = vc.cue["para"][c["id"]].tolist() if mode == "vector" else None
                    # Distinct cue text per repeat and per mode, so the activation cache never
                    # answers (the pre-fix cache keyed on text only, so a no-vector query right
                    # after the vector query of the same text was served from the cache).
                    pad = rep + (a.repeats if mode == "no_vector" else 0)
                    cue = c["cue"] + (" " * pad)
                    t = time.perf_counter()
                    r = b.activate(cue, limit=5, semantic_vector=qv) if qv else b.activate(cue, limit=5)
                    q_ms.append(1000 * (time.perf_counter() - t))
                    if rep == 0:
                        got = [p for x in r.get("recalls", [])[:5] for p in by_text.get(x["episode"]["content"], [])]
                        hits += (c["conversation_id"], c["gold_dia_id"]) in got
            out["modes"][mode] = {"queries": len(q_ms), "query_ms_median": round(pct(q_ms, 0.5), 3),
                                  "query_ms_p95": round(pct(q_ms, 0.95), 3),
                                  "shared_store_gold_in_top5": hits, "n_cues": len(doc["cues"]),
                                  "uptime_before": up_b, "uptime_after": uptime()}
        from importlib.metadata import version
        out["versions"] = {"fluctlightdb": version("fluctlightdb"), "fluctlightdb-native": version("fluctlightdb-native")}
        out["venv"] = sys.prefix
        out["python"] = platform.python_version()
        del b
    finally:
        shutil.rmtree(tmp, ignore_errors=True)
    Path(a.json_out).write_text(json.dumps(out, indent=1) + "\n")
    print(json.dumps({m: (v["query_ms_median"], v["query_ms_p95"], v["shared_store_gold_in_top5"]) for m, v in out["modes"].items()}))


if __name__ == "__main__":
    main()
