from pathlib import Path

import pytest

from fluctlightdb_frontiermemory.normalize import normalize_dir, parse_file

EXPECTED = {
    "a1f3.json": "atif", "c3d5.json": "atif",
    "b2e4.jsonl": "codex", "d4c6.jsonl": "codex",
    "e5b7.jsonl": "claude-code", "f6a8.jsonl": "claude-code",
    "07f9.json": "opencode", "29d1.json": "opencode", "4bb3.json": "opencode",
    "18e0.jsonl": "acp", "3ac2.jsonl": "acp",
}


def test_all_five_formats_detected(synthetic_inputs):
    trajs = {t.doc_id: t for t in normalize_dir(synthetic_inputs)}
    assert set(trajs) == set(EXPECTED)
    for doc, fmt in EXPECTED.items():
        assert trajs[doc].fmt == fmt, doc
        assert not trajs[doc].warnings, (doc, trajs[doc].warnings)
    assert {t.fmt for t in trajs.values()} == {"atif", "codex", "claude-code", "opencode", "acp"}


@pytest.mark.parametrize("doc", sorted(EXPECTED))
def test_task_and_trailing_outcome_extracted(synthetic_inputs, doc):
    t = parse_file(synthetic_inputs / doc)
    assert t.task, doc
    assert t.trailing_user, doc
    assert t.trailing_user != t.task
    assert "environment_context" not in t.task


def test_tool_calls_and_results(synthetic_inputs):
    for doc in ("a1f3.json", "b2e4.jsonl", "e5b7.jsonl", "29d1.json", "3ac2.jsonl"):
        t = parse_file(synthetic_inputs / doc)
        assert t.tool_calls(), doc
        assert t.tool_results(), doc


def test_claude_tool_results_are_not_user_turns(synthetic_inputs):
    t = parse_file(synthetic_inputs / "f6a8.jsonl")
    users = [u.text for u in t.user_turns()]
    assert len(users) == 3  # task, preference, outcome
    assert t.corrections() == ["keep it to a few short lowercase bullets, no headings."]


def test_smoke_corpus_claude_code():
    from conftest import SMOKE_CORPUS

    f = SMOKE_CORPUS / "inputs" / "claude-code-intro.jsonl"
    if not f.is_file():
        pytest.skip("smoke corpus not present")
    t = parse_file(f)
    assert t.fmt == "claude-code"
    assert t.task.startswith("hey, my name is letta")
    assert t.trailing_user.startswith("yeah that format works")
    assert len(t.corrections()) == 5


def test_bad_file_does_not_crash(tmp_path):
    p = tmp_path / "broken.json"
    p.write_text("{not json")
    t = parse_file(p)
    assert t.warnings
