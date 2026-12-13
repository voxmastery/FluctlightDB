"""Held-out LoCoMo cue sets for h2h_mem0.py, and per-split scoring of its raw output.

The held-out questions are every LoCoMo QA of category 1-4 whose evidence turns exist in the
conversation and that is not a cues_v1.json question (1,480 questions). Each is assigned to
"dev" or "test" by sha256("{conversation_id}|{qa index}|{question}") mod 2. Weights of the
CALM recall were chosen on the dev split only; test was not used for any choice.

  build:  python heldout_cues.py build --locomo locomo10.json --out DIR
          writes DIR/heldout_cues.json (single-evidence questions: 529 dev + 542 test, ids h0000..)
          and DIR/heldout_multi_cues.json (2+ evidence turns: 208 dev + 201 test, ids m0000..,
          gold_dia_id = first evidence turn, gold_dia_ids = all of them).
          Vectors: python embed_cache.py --locomo locomo10.json --cues DIR/heldout_cues.json --out V.npz
  score:  python heldout_cues.py score --cues DIR/heldout_multi_cues.json RAW.json [RAW.json ...]
          hit@5 per split from h2h_mem0.py raw output (its per-cue top 5); a cue is a hit when
          any of its gold turns is in the top 5 (for single-evidence cues: the gold turn).

No embedder, no network: the standard library only.
"""
import argparse
import hashlib
import json
import sys
from pathlib import Path

HERE = Path(__file__).resolve().parent
sys.path.insert(0, str(HERE))
from build_cues import conv_turns  # noqa: E402


def held_out(locomo, cues_path):
    data = {s["sample_id"]: s for s in json.loads(Path(locomo).read_text())}
    m1 = {(c["conversation_id"], c["original_question"]) for c in json.loads(Path(cues_path).read_text())["cues"]}
    held = []
    for cid, s in data.items():
        dias = set(conv_turns(s))
        for i, q in enumerate(s["qa"]):
            if q.get("category") not in (1, 2, 3, 4):
                continue
            ev = [e for e in (q.get("evidence") or []) if e in dias]
            if not ev or (cid, q["question"]) in m1:
                continue
            h = int(hashlib.sha256(f"{cid}|{i}|{q['question']}".encode()).hexdigest(), 16)
            held.append(dict(id=f"{cid}#{i}", conv=cid, q=q["question"], ev=ev, cat=q["category"],
                             split="dev" if h % 2 == 0 else "test"))
    return held


def cue(j, prefix, h, multi):
    c = dict(id=f"{prefix}{j:04d}", conversation_id=h["conv"], gold_dia_id=h["ev"][0], original_question=h["q"],
             cue=h["q"], split=h["split"], cat=h["cat"], src=h["id"])
    if multi:
        c["gold_dia_ids"] = h["ev"]
    return c


def build(a):
    held = held_out(a.locomo, a.cues)
    single = [h for h in held if len(h["ev"]) == 1]
    multi = [h for h in held if len(h["ev"]) > 1]
    out = Path(a.out)
    out.mkdir(parents=True, exist_ok=True)
    for name, rows, prefix, is_multi in [("heldout_cues.json", single, "h", False),
                                         ("heldout_multi_cues.json", multi, "m", True)]:
        doc = {"version": "heldout_multi" if is_multi else "heldout",
               "cues": [cue(j, prefix, h, is_multi) for j, h in enumerate(rows)]}
        (out / name).write_text(json.dumps(doc))
        n = {s: sum(1 for h in rows if h["split"] == s) for s in ("dev", "test")}
        print(name, len(rows), n)


def score(a):
    cues = {c["id"]: c for c in json.loads(Path(a.cues).read_text())["cues"]}
    for raw in a.raw:
        d = json.loads(Path(raw).read_text())
        rows = {r["id"]: r for r in d["rows"]}
        hits, n = {}, {}
        for cid, c in cues.items():
            top5 = rows[cid]["top5"]
            hit = any(g in top5 for g in c.get("gold_dia_ids", [c["gold_dia_id"]]))
            for key in (c["split"], "all"):
                n[key] = n.get(key, 0) + 1
                hits[key] = hits.get(key, 0) + hit
        print(raw, " ".join(f"{k} {hits[k]}/{n[k]}" for k in ("dev", "test", "all")))


def main():
    ap = argparse.ArgumentParser()
    sub = ap.add_subparsers(dest="cmd", required=True)
    b = sub.add_parser("build")
    b.add_argument("--locomo", required=True)
    b.add_argument("--cues", default=str(HERE / "cues_v1.json"), help="M1 cue set to exclude")
    b.add_argument("--out", required=True)
    s = sub.add_parser("score")
    s.add_argument("--cues", required=True)
    s.add_argument("raw", nargs="+")
    a = ap.parse_args()
    build(a) if a.cmd == "build" else score(a)


if __name__ == "__main__":
    main()
