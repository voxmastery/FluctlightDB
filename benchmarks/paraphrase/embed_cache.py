"""Embed every turn of the cue conversations and every cue (paraphrase and original question)
once, with the M1 embedder, and save them to one .npz for run_paraphrase.py --vec-cache.

Keys: turns__<conv> (float32, turn order of build_cues.conv_turns), dia__<conv>, cue_ids,
cue_para, cue_orig. CPU only; local sentence-transformers, no API calls.

Usage: python benchmarks/paraphrase/embed_cache.py --locomo locomo10.json --out emb.npz
"""
import argparse, json, os, sys, time
from pathlib import Path

HERE = Path(__file__).resolve().parent
sys.path.insert(0, str(HERE))
from build_cues import conv_turns  # noqa: E402
from run_paraphrase import EMB_MODEL  # noqa: E402


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--locomo", default=os.environ.get("LOCOMO_DATA", "/tmp/locomo/locomo10.json"))
    ap.add_argument("--cues", default=str(HERE / "cues_v1.json"))
    ap.add_argument("--out", required=True)
    a = ap.parse_args()
    import numpy as np, torch
    torch.set_num_threads(int(os.environ.get("M1_THREADS", "4")))
    from sentence_transformers import SentenceTransformer
    doc = json.loads(Path(a.cues).read_text())
    data = {s["sample_id"]: s for s in json.loads(Path(a.locomo).read_text())}
    m = SentenceTransformer(EMB_MODEL, device="cpu")
    arrs, t0 = {}, time.perf_counter()
    for cid in sorted({c["conversation_id"] for c in doc["cues"]}):
        tl = list(conv_turns(data[cid]).items())
        arrs["turns__" + cid] = m.encode([t for _, t in tl], batch_size=32, convert_to_numpy=True).astype(np.float32)
        arrs["dia__" + cid] = np.array([d for d, _ in tl])
    arrs["cue_ids"] = np.array([c["id"] for c in doc["cues"]])
    arrs["cue_para"] = m.encode([c["cue"] for c in doc["cues"]], convert_to_numpy=True).astype(np.float32)
    arrs["cue_orig"] = m.encode([c["original_question"] for c in doc["cues"]], convert_to_numpy=True).astype(np.float32)
    np.savez(a.out, **arrs)
    print("embed_s", round(time.perf_counter() - t0, 1))


if __name__ == "__main__":
    main()
