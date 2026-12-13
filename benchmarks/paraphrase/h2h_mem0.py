"""M1 head-to-head: FluctlightDB vs Mem0 OSS on the frozen paraphrase cue set (cues_v1.json).

Same data, same vectors, same top-5 for every system. Per run it records hit@5 (gold LoCoMo turn in
the top 5), per-call write latency, per-call recall latency, and the on-disk size of each store.

Systems (one per invocation):
  fl_default   FluctlightDB embedded, experience()/sleep()/activate(limit=5), no vectors
  fl_vectors   same, plus semantic_vector= on write and recall
  mem0_dense   Mem0 OSS Memory, local embedded Qdrant (on-disk), add(infer=False), search(top_k=5,
               threshold=0.0), BM25 keyword lane switched off -> dense vector retrieval only
  mem0_hybrid  same, Mem0's default v3 search: dense + BM25 (fastembed Qdrant/bm25 sparse vectors,
               spaCy lemmas) + entity boost (entity links are only written by infer=True, so with
               infer=False the boost has nothing to match; the run records how many boosts fired)
  mem0_veconly mem0_dense plus query entity extraction switched off: Mem0's dense lane alone (its search
               otherwise embeds each spaCy-extracted query entity to probe the entity store)

--embed cache (default): every system gets the exact float32 vectors from embed_cache.py's .npz.
  Mem0's embedder is replaced by a lookup into that cache (unknown text falls back to the real model
  and is counted), so latency excludes embedding for both engines.
--embed live: each system embeds in-process with the same sentence-transformers model
  (FluctlightDB: harness-side encode; Mem0: its own huggingface embedder); latency includes it.

One store per LoCoMo conversation (all turns, "{speaker}: {text}"). No paid APIs, no LLM calls.
Mem0 builds an OpenAI client at init even with infer=False; a placeholder key is set so any LLM call
would fail loudly instead of spending.
"""
import argparse, json, os, platform, shutil, subprocess, sys, tempfile, time
from pathlib import Path

HERE = Path(__file__).resolve().parent
sys.path.insert(0, str(HERE))
from run_paraphrase import EMB_MODEL, VecCache, load, pct, score, uptime  # noqa: E402


def du(path):
    tot = 0
    for p in Path(path).rglob("*"):
        if p.is_file() and not p.is_symlink():
            tot += p.stat().st_size
    return tot


def lat(xs):
    return {"n": len(xs), "p50_ms": round(pct(xs, 0.5), 3), "p95_ms": round(pct(xs, 0.95), 3),
            "mean_ms": round(sum(xs) / len(xs), 3)}


def st_model():
    import torch
    torch.set_num_threads(int(os.environ.get("M1_THREADS", "4")))
    from sentence_transformers import SentenceTransformer
    return SentenceTransformer(EMB_MODEL, device="cpu")


def run_fl(doc, turns, use_vectors, vc, cue_kind, live):
    from fluctlightdb import connect_embedded
    model = st_model() if use_vectors and live else None
    ranked, w_ms, q_ms, sleep_ms, disk = {}, [], [], [], {}
    tmp = Path(tempfile.mkdtemp(prefix="m1h2h_fl_"))
    try:
        for cid, tl in turns.items():
            by_text = {}
            for dia, t in tl:
                by_text.setdefault(t, []).append(dia)
            b = connect_embedded(str(tmp / cid))
            for i, (dia, t) in enumerate(tl):
                t0 = time.perf_counter()
                if not use_vectors:
                    b.experience(t, salience=0.5)
                else:
                    v = model.encode([t], convert_to_numpy=True)[0].tolist() if live else vc.turns[cid][i].tolist()
                    b.experience(t, salience=0.5, semantic_vector=v)
                w_ms.append(1000 * (time.perf_counter() - t0))
            t0 = time.perf_counter(); b.sleep(); sleep_ms.append(1000 * (time.perf_counter() - t0))
            for c in [c for c in doc["cues"] if c["conversation_id"] == cid]:
                t0 = time.perf_counter()
                if use_vectors:
                    qv = model.encode([c["cue"]], convert_to_numpy=True)[0].tolist() if live else vc.cue[cue_kind][c["id"]].tolist()
                    r = b.activate(c["cue"], limit=5, semantic_vector=qv)
                else:
                    r = b.activate(c["cue"], limit=5)
                q_ms.append(1000 * (time.perf_counter() - t0))
                out = []
                for x in r.get("recalls", [])[:5]:
                    out.extend(by_text.get(x["episode"]["content"], ["?"]))
                ranked[c["id"]] = out[:5]
            del b
            disk[cid] = du(tmp / cid)
    finally:
        shutil.rmtree(tmp, ignore_errors=True)
    from importlib.metadata import version
    ver = {"fluctlightdb": version("fluctlightdb"), "fluctlightdb-native": version("fluctlightdb-native")}
    extra = {"sleep_ms_per_store": lat(sleep_ms)}
    return ranked, ver, w_ms, q_ms, disk, extra


class CacheEmbedder:
    """Mem0 embedder stand-in: returns the cached vector for a known text, else the real model's."""

    def __init__(self, table, config):
        self.table, self.config, self.misses, self._m = table, config, 0, None

    def embed(self, text, memory_action=None):
        v = self.table.get(text)
        if v is not None:
            return v
        self.misses += 1
        if self._m is None:
            self._m = st_model()
        return self._m.encode([text], convert_to_numpy=True)[0].tolist()

    def embed_batch(self, texts, memory_action="add"):
        return [self.embed(t, memory_action) for t in texts]


def run_mem0(doc, turns, vc, cue_kind, live, hybrid, entities=True):
    os.environ.setdefault("MEM0_TELEMETRY", "False")
    os.environ.setdefault("OPENAI_API_KEY", "placeholder-not-used")
    from mem0 import Memory
    from mem0.vector_stores.qdrant import Qdrant
    from importlib.metadata import version
    if not hybrid:
        Qdrant.keyword_search = lambda self, query, top_k=5, filters=None: None
        Qdrant._get_bm25_encoder = lambda self: None
    if not entities:
        import mem0.memory.main as mm
        mm.extract_entities = lambda text: []
    boosts_fired = {"n": 0}
    orig_boost = Memory._compute_entity_boosts

    def counted(self, ents, filters):
        r = orig_boost(self, ents, filters)
        boosts_fired["n"] += len(r)
        return r
    Memory._compute_entity_boosts = counted
    ranked, w_ms, q_ms, disk, misses = {}, [], [], {}, 0
    tmp = Path(tempfile.mkdtemp(prefix="m1h2h_mem0_"))
    try:
        for cid, tl in turns.items():
            d = tmp / cid
            cfg = {"embedder": {"provider": "huggingface", "config": {"model": EMB_MODEL, "embedding_dims": 768}},
                   "vector_store": {"provider": "qdrant", "config": {"collection_name": "m1", "path": str(d / "qdrant"),
                                                                   "embedding_model_dims": 768, "on_disk": True}},
                   "history_db_path": str(d / "history.db")}
            m = Memory.from_config(cfg)
            if not live:
                table = {t: vc.turns[cid][i].tolist() for i, (_, t) in enumerate(tl)}
                for c in doc["cues"]:
                    if c["conversation_id"] == cid:
                        table[c["cue"]] = vc.cue[cue_kind][c["id"]].tolist()
                m.embedding_model = CacheEmbedder(table, m.embedding_model.config)
            id2dia = {}
            for dia, t in tl:
                t0 = time.perf_counter()
                res = m.add([{"role": "user", "content": t}], user_id=cid, infer=False, metadata={"dia_id": dia})
                w_ms.append(1000 * (time.perf_counter() - t0))
                for r in (res.get("results", []) if isinstance(res, dict) else res):
                    id2dia[r["id"]] = dia
            for c in [c for c in doc["cues"] if c["conversation_id"] == cid]:
                t0 = time.perf_counter()
                r = m.search(c["cue"], top_k=5, filters={"user_id": cid}, threshold=0.0)
                q_ms.append(1000 * (time.perf_counter() - t0))
                ranked[c["id"]] = [(x.get("metadata") or {}).get("dia_id") or id2dia.get(x["id"], "?")
                                   for x in r.get("results", [])[:5]]
            if not live:
                misses += m.embedding_model.misses
            try:
                m.vector_store.client.close()
            except Exception:
                pass
            del m
            disk[cid] = du(d)
    finally:
        shutil.rmtree(tmp, ignore_errors=True)
    ver = {k: version(k) for k in ("mem0ai", "qdrant-client", "fastembed", "spacy")}
    extra = {"embed_cache_misses": misses if not live else None, "entity_boosts_fired": boosts_fired["n"],
             "bm25_lane": hybrid, "query_entity_extraction": entities, "threshold": 0.0, "infer": False}
    return ranked, ver, w_ms, q_ms, disk, extra


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--locomo", default=os.environ.get("LOCOMO_DATA", "/tmp/locomo/locomo10.json"))
    ap.add_argument("--cues", default=str(HERE / "cues_v1.json"))
    ap.add_argument("--system", required=True, choices=["fl_default", "fl_vectors", "mem0_dense", "mem0_hybrid", "mem0_veconly"])
    ap.add_argument("--embed", default="cache", choices=["cache", "live"])
    ap.add_argument("--vec-cache")
    ap.add_argument("--original", action="store_true", help="query with the original LoCoMo question")
    ap.add_argument("--rep", type=int, default=1)
    ap.add_argument("--raw-dir", required=True)
    a = ap.parse_args()
    doc, turns = load(a.locomo, a.cues)
    live = a.embed == "live"
    vc = None if live else VecCache(a.vec_cache, doc, turns)
    cue_kind = "orig" if a.original else "para"
    if a.original:
        for c in doc["cues"]:
            c["cue"] = c["original_question"]
    tag = f"{a.system}__{cue_kind}__{a.embed}__r{a.rep}"
    up0, t0 = uptime(), time.perf_counter()
    if a.system.startswith("fl_"):
        ranked, ver, w, q, disk, extra = run_fl(doc, turns, a.system == "fl_vectors", vc, cue_kind, live)
    else:
        ranked, ver, w, q, disk, extra = run_mem0(doc, turns, vc, cue_kind, live, a.system == "mem0_hybrid",
                                                    entities=a.system != "mem0_veconly")
    wall = time.perf_counter() - t0
    hits, rows = score(doc["cues"], ranked)
    out = {"system": a.system, "cues": cue_kind, "embed": a.embed, "rep": a.rep, "hit_at_5": hits, "n": len(rows),
           "write": lat(w), "recall": lat(q), "disk_bytes_total": sum(disk.values()), "disk_bytes_per_store": disk,
           "extra": extra, "versions": ver, "wall_s": round(wall, 1), "uptime_before": up0, "uptime_after": uptime(),
           "python": platform.python_version(), "rows": rows}
    Path(a.raw_dir).mkdir(parents=True, exist_ok=True)
    (Path(a.raw_dir) / f"{tag}.json").write_text(json.dumps(out, indent=1) + "\n")
    print(f"{tag}: hit@5 {hits}/{len(rows)} write p50 {out['write']['p50_ms']} recall p50 {out['recall']['p50_ms']} "
          f"p95 {out['recall']['p95_ms']} disk {out['disk_bytes_total']} wall {wall:.1f}s extra {extra}")


if __name__ == "__main__":
    main()
