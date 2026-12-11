"""Build cues_v1.json: 50 LoCoMo questions, each rewritten by hand so it shares
no content word (see lexnorm.py) with its single gold evidence turn.

Selection rule (deterministic): for each of the 10 LoCoMo conversations in file
order, take the first 5 QA items (file order) with category == 4, exactly one
evidence dia_id, that dia_id present in the conversation turns, and a dia_id not
already selected for that conversation.

The rewrites in REWRITES were written by hand (no LLM/API), in selection order.
Usage: python build_cues.py --locomo /path/to/locomo10.json --out cues_v1.json
"""
import argparse, hashlib, json, sys
from pathlib import Path
sys.path.insert(0, str(Path(__file__).resolve().parent))
from lexnorm import content_stems  # noqa: E402

REWRITES = [
    # conv-26
    "Which cause was that fundraising run meant to highlight?",
    "What lesson did the mother learn following that sponsored jog?",
    "Which pastimes does she use to unwind?",
    "What is she looking into over the summer to start raising children?",
    "Which community does the agency she picked serve?",
    # conv-30
    "Which kind of choreography does the shop owner love best?",
    "Which movement genre does the studio founder prefer?",
    "What is her proudest recollection from performing as a teenager?",
    "Which routine earned her group the championship?",
    "What do the performers pictured stand for?",
    # conv-41
    "Which civic issues is he campaigning on?",
    "Why does the candidate care about classrooms and roads?",
    "What did the extra money change at that campus?",
    "Which exercise session did she recently take up?",
    "What vehicle did she give away to the charity for unhoused people?",
    # conv-42
    "Which three-film saga does the gamer adore?",
    "What is the novel saga he recommends about?",
    "How is his video game den lit?",
    "Which film categories does he prefer watching?",
    "What writing did she complete at the end of the week?",
    # conv-43
    "Which club did the hoops athlete sign on with in spring?",
    "What role does he have on his new squad?",
    "What difficulty did the athlete face in the training camp before games began?",
    "Which topics from the boy-wizard books will the joint project talk about?",
    "Which online community did he sign up for lately?",
    # conv-44
    "Which raptor does he find captivating?",
    "What outdoor activity with the household pup does he long for?",
    "Which baked goods did the couple eat at the coffee shop?",
    "Which blossoms are inked on her skin?",
    "What does she do with her pups at the green space?",
    # conv-47
    "Which coding languages is he familiar with?",
    "What sort of mobile software is he planning with his friend?",
    "What will distinguish his canine-sitting application from others?",
    "What has his treasure-hunting gadget turned up so far?",
    "What did he volunteer to do regarding adopting an animal for his buddy?",
    # conv-48
    "How long has the couple been dating?",
    "For what duration has she practiced mindfulness and stretching?",
    "At what age did she receive her first console from mom and dad?",
    "What assignment did she wrap up recently?",
    "When did she acquire her reptile?",
    # conv-49
    "Which vehicle replaced his broken hybrid?",
    "How did he start with watercolors?",
    "Which hobby did he pick up to relax?",
    "What tip did he share about discovering what you love?",
    "Where did they drive to on vacation?",
    # conv-50
    "How long is his stay overseas in Asia?",
    "Which group did the mechanic enjoy most at the concert event?",
    "In which city was the festival he attended?",
    "What guidance did the record executive offer him?",
    "What new enterprise did he launch?",
]


def turn_text(t):
    """Exact string ingested per turn by run_paraphrase.py."""
    return f"{t['speaker']}: {t['text']}"


def conv_turns(sample):
    c = sample["conversation"]
    out = {}
    for k, v in c.items():
        if k.startswith("session_") and isinstance(v, list):
            for t in v:
                out[t["dia_id"]] = turn_text(t)
    return out


def select(data, per_conv=5):
    sel = []
    for s in data:
        turns = conv_turns(s)
        seen = set()
        for q in s["qa"]:
            ev = q.get("evidence") or []
            if q.get("category") == 4 and len(ev) == 1 and ev[0] in turns and ev[0] not in seen:
                seen.add(ev[0])
                sel.append((s["sample_id"], ev[0], q["question"], turns[ev[0]]))
                if len(seen) == per_conv:
                    break
    return sel


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--locomo", required=True)
    ap.add_argument("--out", default=str(Path(__file__).with_name("cues_v1.json")))
    a = ap.parse_args()
    raw = Path(a.locomo).read_bytes()
    sel = select(json.loads(raw))
    assert len(sel) == len(REWRITES) == 50, (len(sel), len(REWRITES))
    cues = []
    for i, ((sid, dia, q, gold), cue) in enumerate(zip(sel, REWRITES)):
        ov = content_stems(cue) & content_stems(gold)
        if ov:
            raise SystemExit(f"cue {i} overlaps gold turn: {sorted(ov)} | {cue} | {gold}")
        cues.append({"id": f"p{i:02d}", "conversation_id": sid, "gold_dia_id": dia,
                     "original_question": q, "cue": cue, "gold_turn": gold})
    doc = {"version": "v1", "source": "LoCoMo locomo10.json",
           "source_sha256": hashlib.sha256(raw).hexdigest(),
           "normalizer": "benchmarks/paraphrase/lexnorm.py", "cues": cues}
    Path(a.out).write_text(json.dumps(doc, indent=1, ensure_ascii=False) + "\n")
    print(f"wrote {len(cues)} cues -> {a.out}")


if __name__ == "__main__":
    main()
