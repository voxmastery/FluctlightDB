"""Verify cues_v1.json: every cue shares zero content stems with its gold turn
(re-read from the LoCoMo file, not trusted from the cue file), the dia_id is the
question's single evidence, and print the file's sha256.
Usage: python check_cues.py --locomo /path/to/locomo10.json [--cues cues_v1.json]
Exit code 0 only if all checks pass."""
import argparse, hashlib, json, sys
from pathlib import Path
sys.path.insert(0, str(Path(__file__).resolve().parent))
from lexnorm import content_stems  # noqa: E402
from build_cues import conv_turns  # noqa: E402


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--locomo", required=True)
    ap.add_argument("--cues", default=str(Path(__file__).with_name("cues_v1.json")))
    a = ap.parse_args()
    raw = Path(a.cues).read_bytes()
    doc = json.loads(raw)
    data = {s["sample_id"]: s for s in json.loads(Path(a.locomo).read_bytes())}
    bad = 0
    for c in doc["cues"]:
        s = data[c["conversation_id"]]
        gold = conv_turns(s).get(c["gold_dia_id"])
        qs = [q for q in s["qa"] if q["question"] == c["original_question"]]
        if gold is None or not any((q.get("evidence") or []) == [c["gold_dia_id"]] for q in qs):
            print(f"FAIL {c['id']}: gold dia_id/question mismatch"); bad += 1; continue
        if gold != c["gold_turn"]:
            print(f"FAIL {c['id']}: gold_turn text differs from LoCoMo"); bad += 1
        ov = content_stems(c["cue"]) & content_stems(gold)
        if ov:
            print(f"FAIL {c['id']}: overlap {sorted(ov)}"); bad += 1
    print(f"cues={len(doc['cues'])} failures={bad} sha256={hashlib.sha256(raw).hexdigest()}")
    sys.exit(1 if bad else 0)


if __name__ == "__main__":
    main()
