"""pytest: normalizer behaviour + checker catches overlap (no LoCoMo file needed)."""
import sys
from pathlib import Path
sys.path.insert(0, str(Path(__file__).resolve().parent))
from lexnorm import content_stems  # noqa: E402


def test_stopwords_and_stemming():
    assert content_stems("The player is playing") == {"play"}
    assert content_stems("what is it") == set()


def test_overlap_detected():
    assert content_stems("Which games?") & content_stems("video games")
    assert not (content_stems("Which raptor captivates?") & content_stems("Eagles mesmerized me"))


def test_frozen_file_has_no_overlap():
    import json
    doc = json.loads(Path(__file__).with_name("cues_v1.json").read_text())
    assert len(doc["cues"]) == 50
    for c in doc["cues"]:
        assert not (content_stems(c["cue"]) & content_stems(c["gold_turn"])), c["id"]
