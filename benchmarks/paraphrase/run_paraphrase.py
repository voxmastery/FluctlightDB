"""M1 paraphrase head-to-head: hit@5 on the frozen cue set (cues_v1.json).

For each cue, the system holds only that cue's LoCoMo conversation (every turn,
ingested as "{speaker}: {text}"), and we check whether the gold turn is in the
top 5 results. One system per invocation; raw per-cue output goes to --raw-dir
(untracked), and --summarize merges raw files into a compact result JSON.

Systems:
  fl_default  FluctlightDB embedded, experience()+sleep()+activate(limit=5), no vectors
  fl_vectors  same, plus semantic_vector= on write and recall (local sentence-transformers)
  mem0        Mem0 OSS Memory, local Qdrant (on-disk), HF embedder, add(infer=False), search(top_k=5)
  cosine      no memory system: brute-force cosine of the cue vector against every turn vector
              of the conversation (same vectors as fl_vectors); needs --vec-cache
No paid APIs are called. CPU only.

--vec-cache NPZ: use precomputed vectors (turns__<conv>, dia__<conv>, cue_ids, cue_para,
cue_orig; written by embed_cache.py) instead of embedding in-process, so every system and
every build is fed the exact same float32 vectors and the embedder runs once.
"""
import argparse, json, os, platform, shutil, subprocess, sys, tempfile, time
from pathlib import Path

HERE = Path(__file__).resolve().parent
EMB_MODEL = "sentence-transformers/multi-qa-mpnet-base-dot-v1"


def uptime():
    return subprocess.run(["uptime"], capture_output=True, text=True).stdout.strip()


def load(locomo, cues_path):
    sys.path.insert(0, str(HERE))
    from build_cues import conv_turns
    doc = json.loads(Path(cues_path).read_text())
    data = {s["sample_id"]: s for s in json.loads(Path(locomo).read_text())}
    convs = sorted({c["conversation_id"] for c in doc["cues"]})
    # ordered (dia_id, text) per conversation
    turns = {cid: list(conv_turns(data[cid]).items()) for cid in convs}
    return doc, turns


def embedder():
    import torch
    torch.set_num_threads(int(os.environ.get("M1_THREADS", "4")))
    from sentence_transformers import SentenceTransformer
    return SentenceTransformer(EMB_MODEL, device="cpu")


class VecCache:
    """Precomputed float32 vectors; alignment with the cue set and turn order is asserted."""

    def __init__(self, path, doc, turns):
        import numpy as np
        z = np.load(path)
        self.turns = {}
        for cid, tl in turns.items():
            assert list(z["dia__" + cid]) == [d for d, _ in tl], f"turn order mismatch for {cid}"
            self.turns[cid] = z["turns__" + cid]
        ids = list(z["cue_ids"])
        assert ids == [c["id"] for c in doc["cues"]], "cue order mismatch"
        self.cue = {"para": dict(zip(ids, z["cue_para"])), "orig": dict(zip(ids, z["cue_orig"]))}


def pct(xs, q):
    xs = sorted(xs)
    if not xs:
        return None
    i = min(len(xs) - 1, max(0, int(round(q * (len(xs) - 1)))))
    return xs[i]


def score(cues, ranked):
    rows, hits = [], 0
    for c in cues:
        got = ranked[c["id"]]
        rank = got.index(c["gold_dia_id"]) + 1 if c["gold_dia_id"] in got else None
        hits += rank is not None
        rows.append({"id": c["id"], "gold": c["gold_dia_id"], "rank": rank, "top5": got})
    return hits, rows


def run_fl(doc, turns, use_vectors, vc=None, cue_kind="para"):
    import fluctlightdb
    from fluctlightdb import connect_embedded
    model = embedder() if use_vectors and vc is None else None
    t_embed = 0.0
    ranked, t_ingest, t_query, n_q = {}, 0.0, 0.0, 0
    q_ms = []
    tmp = Path(tempfile.mkdtemp(prefix="m1fl_"))
    try:
        for cid, tl in turns.items():
            texts = [t for _, t in tl]
            by_text = {}
            for dia, t in tl:
                by_text.setdefault(t, []).append(dia)
            vecs = None
            if use_vectors and vc is not None:
                vecs = vc.turns[cid].tolist()
            elif model is not None:
                t0 = time.perf_counter()
                vecs = model.encode(texts, batch_size=32, convert_to_numpy=True).tolist()
                t_embed += time.perf_counter() - t0
            b = connect_embedded(str(tmp / cid))
            t0 = time.perf_counter()
            for i, t in enumerate(texts):
                if vecs is None:
                    b.experience(t, salience=0.5)
                else:
                    b.experience(t, salience=0.5, semantic_vector=vecs[i])
            b.sleep()
            t_ingest += time.perf_counter() - t0
            for c in [c for c in doc["cues"] if c["conversation_id"] == cid]:
                qv = None
                if use_vectors and vc is not None:
                    qv = vc.cue[cue_kind][c["id"]].tolist()
                elif model is not None:
                    t0 = time.perf_counter()
                    qv = model.encode([c["cue"]], convert_to_numpy=True)[0].tolist()
                    t_embed += time.perf_counter() - t0
                t0 = time.perf_counter()
                r = b.activate(c["cue"], limit=5, semantic_vector=qv) if qv else b.activate(c["cue"], limit=5)
                dt = time.perf_counter() - t0
                t_query += dt
                q_ms.append(1000 * dt)
                n_q += 1
                out = []
                for x in r.get("recalls", [])[:5]:
                    content = x["episode"]["content"]
                    out.extend(by_text.get(content, [f"?{content[:40]}"]))
                ranked[c["id"]] = out[:5]
            del b
    finally:
        shutil.rmtree(tmp, ignore_errors=True)
    try:
        from importlib.metadata import version
        ver = {"fluctlightdb": version("fluctlightdb"), "fluctlightdb-native": version("fluctlightdb-native")}
    except Exception as e:  # pragma: no cover
        ver = {"error": repr(e)}
    timing = {"ingest_s_total": round(t_ingest, 2), "query_ms_mean": round(1000 * t_query / max(n_q, 1), 2),
              "query_ms_median": round(pct(q_ms, 0.5), 3), "query_ms_p95": round(pct(q_ms, 0.95), 3),
              "embed_s_total": round(t_embed, 2) if model is not None else None,
              "vectors": ("cache" if vc is not None else "in-process") if use_vectors else None}
    return ranked, ver, timing


def run_cosine(doc, turns, vc, cue_kind="para"):
    """Brute-force cosine over each conversation's turn vectors (no memory system)."""
    import numpy as np
    ranked, q_ms = {}, []
    for cid, tl in turns.items():
        E = vc.turns[cid].astype(np.float32)
        En = E / np.linalg.norm(E, axis=1, keepdims=True)
        for c in [c for c in doc["cues"] if c["conversation_id"] == cid]:
            q = vc.cue[cue_kind][c["id"]].astype(np.float32)
            t0 = time.perf_counter()
            s = En @ (q / np.linalg.norm(q))
            top = np.argsort(-s, kind="stable")[:5]
            q_ms.append(1000 * (time.perf_counter() - t0))
            ranked[c["id"]] = [tl[i][0] for i in top]
    timing = {"query_ms_median": round(pct(q_ms, 0.5), 3), "query_ms_p95": round(pct(q_ms, 0.95), 3),
              "note": "numpy matmul over one conversation (369-689 turns); no ingest", "vectors": "cache"}
    return ranked, {"numpy": np.__version__}, timing


def run_mem0(doc, turns):
    os.environ.setdefault("MEM0_TELEMETRY", "False")
    # mem0 builds its default LLM client at Memory() init even when infer=False is used.
    # A placeholder value lets the client object be constructed; with infer=False no LLM call is made
    # (any call would fail auth, which would surface as an error, not a silent spend).
    os.environ.setdefault("OPENAI_API_KEY", "placeholder-not-used")
    from mem0 import Memory
    from importlib.metadata import version
    tmp = Path(tempfile.mkdtemp(prefix="m1mem0_"))
    cfg = {
        "embedder": {"provider": "huggingface", "config": {"model": EMB_MODEL}},
        "vector_store": {"provider": "qdrant", "config": {"collection_name": "m1", "path": str(tmp / "qdrant"),
                                                            "embedding_model_dims": 768, "on_disk": True}},
        "history_db_path": str(tmp / "history.db"),
    }
    m = Memory.from_config(cfg)
    ranked, t_ingest, t_query, n_q = {}, 0.0, 0.0, 0
    try:
        for cid, tl in turns.items():
            id2dia = {}
            t0 = time.perf_counter()
            for dia, t in tl:
                res = m.add([{"role": "user", "content": t}], user_id=cid, infer=False, metadata={"dia_id": dia})
                for r in res.get("results", []):
                    id2dia[r["id"]] = dia
            t_ingest += time.perf_counter() - t0
            for c in [c for c in doc["cues"] if c["conversation_id"] == cid]:
                t0 = time.perf_counter()
                r = m.search(c["cue"], top_k=5, filters={"user_id": cid}, threshold=0.0)
                t_query += time.perf_counter() - t0
                n_q += 1
                out = []
                for x in r.get("results", [])[:5]:
                    out.append((x.get("metadata") or {}).get("dia_id") or id2dia.get(x["id"], "?"))
                ranked[c["id"]] = out
    finally:
        shutil.rmtree(tmp, ignore_errors=True)
    timing = {"ingest_s_total_incl_embedding": round(t_ingest, 2),
              "query_ms_mean_incl_embedding": round(1000 * t_query / max(n_q, 1), 2)}
    return ranked, {"mem0ai": version("mem0ai"), "qdrant-client": version("qdrant-client")}, timing


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--locomo", default=os.environ.get("LOCOMO_DATA", "/tmp/locomo/locomo10.json"))
    ap.add_argument("--cues", default=str(HERE / "cues_v1.json"))
    ap.add_argument("--system", choices=["fl_default", "fl_vectors", "mem0", "cosine"])
    ap.add_argument("--vec-cache", help="precomputed vectors .npz (see module docstring)")
    ap.add_argument("--tag-suffix", default="", help="appended to the raw file / system name, e.g. __before")
    ap.add_argument("--raw-dir", required=True)
    ap.add_argument("--control-original", action="store_true",
                    help="harness control: query with the ORIGINAL LoCoMo question instead of the paraphrase")
    ap.add_argument("--summarize", metavar="OUT_JSON")
    a = ap.parse_args()
    raw_dir = Path(a.raw_dir); raw_dir.mkdir(parents=True, exist_ok=True)
    if a.summarize:
        return summarize(a, raw_dir)
    doc, turns = load(a.locomo, a.cues)
    tag = a.system
    vc = VecCache(a.vec_cache, doc, turns) if a.vec_cache else None
    if a.system == "cosine" and vc is None:
        ap.error("--system cosine needs --vec-cache")
    cue_kind = "para"
    if a.control_original:
        for c in doc["cues"]:
            c["cue"] = c["original_question"]
        tag = a.system + "__control_original"
        cue_kind = "orig"
    tag += a.tag_suffix
    up_before = uptime()
    t0 = time.perf_counter()
    if a.system == "mem0":
        ranked, ver, timing = run_mem0(doc, turns)
    elif a.system == "cosine":
        ranked, ver, timing = run_cosine(doc, turns, vc, cue_kind)
    else:
        ranked, ver, timing = run_fl(doc, turns, a.system == "fl_vectors", vc, cue_kind)
    wall = time.perf_counter() - t0
    hits, rows = score(doc["cues"], ranked)
    out = {"system": tag, "hit_at_5": hits, "n": len(rows), "hit_at_5_rate": round(hits / len(rows), 4),
           "versions": ver, "timing": timing, "wall_s": round(wall, 1),
           "uptime_before": up_before, "uptime_after": uptime(),
           "python": platform.python_version(), "venv": sys.prefix, "rows": rows}
    (raw_dir / f"{tag}.json").write_text(json.dumps(out, indent=1) + "\n")
    print(f"{tag}: hit@5 {hits}/{len(rows)}  wall {wall:.1f}s")


def summarize(a, raw_dir):
    import hashlib
    cues_sha = hashlib.sha256(Path(a.cues).read_bytes()).hexdigest()
    systems = {}
    per_cue, diags = {}, []
    for f in sorted(raw_dir.glob("*.json")):
        r = json.loads(f.read_text())
        if "diagnostic" in r:
            diags.append(r)
            continue
        if "system" not in r:
            continue
        systems[r["system"]] = {k: r[k] for k in ("hit_at_5", "n", "hit_at_5_rate", "versions", "timing",
                                                    "wall_s", "uptime_before", "uptime_after", "venv") if k in r}
        for row in r["rows"]:
            per_cue.setdefault(row["id"], {})[r["system"]] = row["rank"]
    out = {"benchmark": "M1 paraphrase hit@5 (cues_v1)", "date": "2026-12-11", "cues_sha256": cues_sha,
           "embedder": EMB_MODEL, "device": "cpu", "systems": systems,
           "gold_rank_per_cue": dict(sorted(per_cue.items())), "diagnostics": diags}
    # compact: one line per cue / diagnostic row so the committed file stays small
    head = {k: v for k, v in out.items() if k not in ("gold_rank_per_cue", "diagnostics")}
    txt = json.dumps(head, indent=1)[:-2] + ',\n "gold_rank_per_cue": {\n'
    txt += ",\n".join(f"  {json.dumps(k)}: {json.dumps(v)}" for k, v in out["gold_rank_per_cue"].items())
    txt += "\n },\n \"diagnostics\": [\n" + ",\n".join("  " + json.dumps(d) for d in diags) + "\n ]\n}\n"
    json.loads(txt)
    Path(a.summarize).write_text(txt)
    print(json.dumps({k: (v["hit_at_5"], v["n"]) for k, v in systems.items()}))


if __name__ == "__main__":
    main()
