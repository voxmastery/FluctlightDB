import pytest

from fluctlightdb_frontiermemory.outcome import FAIL, PASS, UNKNOWN, classify


@pytest.mark.parametrize("text", [
    "thanks, that's exactly right, it works now.",
    "perfect, all tests pass now, thank you.",
    "yeah that format works, thanks.",
    "looks good, that's what i wanted.",
    "correct, the totals match. thanks!",
    "yes, that's right.",
    "yeah that format works. keep it to a few bullets about changes i'd care about, and just say nothing new on quiet days.",
])
def test_pass(text):
    assert classify(text).label == PASS


@pytest.mark.parametrize("text", [
    "no, that's still wrong, the tests are still failing.",
    "still failing, the import error is still there.",
    "this is not what i asked, still too long.",
    "the totals are incorrect, it doesn't match the source data.",
    "too long and shouty. please keep it to a few short lowercase bullets.",
    "that's not right, please fix it.",
])
def test_fail(text):
    assert classify(text).label == FAIL


def test_negated_failure_is_not_fail():
    assert classify("it's not wrong anymore, thanks").label == PASS


def test_ambiguous_is_unknown_without_flags():
    o = classify("let me think about it and get back to you tomorrow.")
    assert o.label == UNKNOWN
    assert classify("").label == UNKNOWN


def test_fallback_hook_used_only_for_ambiguous():
    calls = []

    def hook(text):
        calls.append(text)
        return "fail"

    assert classify("let me think about it.", hook).label == FAIL
    assert classify("let me think about it.", hook).method == "fallback"
    assert classify("perfect, it works now.", hook).label == PASS
    assert len(calls) == 2  # both ambiguous calls used the hook; the clear pass did not


def test_no_pass_fail_marker_needed():
    # Classifier reads natural language only; explicit markers are not required.
    assert classify("great, that fixed it").label == PASS
