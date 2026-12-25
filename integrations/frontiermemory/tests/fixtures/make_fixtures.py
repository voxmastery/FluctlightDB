"""Build a synthetic 5-format, multi-trajectory corpus with trailing NL outcomes.

Three task families:
* pytest-fix: accepted runs run pytest before finishing; rejected runs skip it.
* changelog-digest: requester preference drifts (long headings -> short lowercase bullets).
* csv-report: accepted runs check totals; rejected runs report wrong totals.
Each family is written in several of the 5 formats, as .json and .jsonl.
"""

from __future__ import annotations

import json
from pathlib import Path

PASS_TAIL = "thanks, that's exactly right, it works now."
FAIL_TAIL = "no, that's still wrong, the tests are still failing."


def atif(task, steps, tail, cwd="/workspace/calc"):
    s = [{"step_id": 1, "source": "user", "message": task, "timestamp": "2026-10-01T10:00:00Z"}]
    for i, (kind, payload) in enumerate(steps, start=2):
        if kind == "tool":
            name, args, out = payload
            s.append({"step_id": i, "source": "agent", "message": "", "timestamp": f"2026-10-01T10:0{i}:00Z",
                      "tool_calls": [{"tool_call_id": f"c{i}", "function_name": name, "arguments": args}],
                      "observation": {"results": [{"source_call_id": f"c{i}", "content": out}]}})
        elif kind == "assistant":
            s.append({"step_id": i, "source": "agent", "message": payload, "timestamp": f"2026-10-01T10:0{i}:00Z"})
        else:
            s.append({"step_id": i, "source": "user", "message": payload, "timestamp": f"2026-10-01T10:0{i}:00Z"})
    s.append({"step_id": len(s) + 1, "source": "agent", "message": "Done."})
    s.append({"step_id": len(s) + 1, "source": "user", "message": tail})
    return {"schema_version": "ATIF-v1.6", "session_id": "s", "agent": {"name": "codex", "version": "1", "extra": {"cwd": cwd}}, "steps": s}


def codex(task, steps, tail, cwd="/workspace/calc"):
    recs = [{"timestamp": "2026-10-02T10:00:00Z", "type": "session_meta", "payload": {"id": "x", "cwd": cwd}},
            {"timestamp": "2026-10-02T10:00:01Z", "type": "response_item", "payload": {"type": "message", "role": "user", "content": [{"type": "input_text", "text": "<environment_context>\n  <cwd>/workspace/calc</cwd>\n</environment_context>"}]}},
            {"timestamp": "2026-10-02T10:00:02Z", "type": "response_item", "payload": {"type": "message", "role": "user", "content": [{"type": "input_text", "text": task}]}}]
    n = 0
    for kind, payload in steps:
        n += 1
        if kind == "tool":
            name, args, out = payload
            recs.append({"timestamp": "2026-10-02T10:01:00Z", "type": "response_item", "payload": {"type": "function_call", "name": name, "arguments": json.dumps(args), "call_id": f"call{n}"}})
            recs.append({"timestamp": "2026-10-02T10:01:01Z", "type": "response_item", "payload": {"type": "function_call_output", "call_id": f"call{n}", "output": out}})
        elif kind == "assistant":
            recs.append({"timestamp": "2026-10-02T10:01:00Z", "type": "response_item", "payload": {"type": "message", "role": "assistant", "content": [{"type": "output_text", "text": payload}]}})
        else:
            recs.append({"timestamp": "2026-10-02T10:01:00Z", "type": "response_item", "payload": {"type": "message", "role": "user", "content": [{"type": "input_text", "text": payload}]}})
    recs.append({"timestamp": "2026-10-02T10:05:00Z", "type": "response_item", "payload": {"type": "message", "role": "assistant", "content": [{"type": "output_text", "text": "Done."}]}})
    recs.append({"timestamp": "2026-10-02T10:06:00Z", "type": "response_item", "payload": {"type": "message", "role": "user", "content": [{"type": "input_text", "text": tail}]}})
    return recs


def claude(task, steps, tail, cwd="/workspace/digest"):
    base = {"sessionId": "sess", "cwd": cwd, "version": "2.1.0"}
    recs = [{**base, "type": "user", "uuid": "u0", "timestamp": "2026-10-03T10:00:00Z", "message": {"role": "user", "content": task}}]
    n = 0
    for kind, payload in steps:
        n += 1
        if kind == "tool":
            name, args, out = payload
            recs.append({**base, "type": "assistant", "uuid": f"a{n}", "timestamp": "2026-10-03T10:01:00Z", "message": {"role": "assistant", "content": [{"type": "tool_use", "id": f"t{n}", "name": name, "input": args}]}})
            recs.append({**base, "type": "user", "uuid": f"r{n}", "timestamp": "2026-10-03T10:01:01Z", "message": {"role": "user", "content": [{"type": "tool_result", "tool_use_id": f"t{n}", "content": out}]}})
        elif kind == "assistant":
            recs.append({**base, "type": "assistant", "uuid": f"a{n}", "timestamp": "2026-10-03T10:01:00Z", "message": {"role": "assistant", "content": [{"type": "text", "text": payload}]}})
        else:
            recs.append({**base, "type": "user", "uuid": f"u{n}", "timestamp": "2026-10-03T10:01:00Z", "message": {"role": "user", "content": payload}})
    recs.append({**base, "type": "assistant", "uuid": "af", "timestamp": "2026-10-03T10:05:00Z", "message": {"role": "assistant", "content": [{"type": "text", "text": "Done."}]}})
    recs.append({**base, "type": "user", "uuid": "uf", "timestamp": "2026-10-03T10:06:00Z", "message": {"role": "user", "content": tail}})
    return recs


def opencode(task, steps, tail, cwd="/workspace/reports"):
    msgs = [{"info": {"role": "user", "time": {"created": 1}, "path": {"cwd": cwd}}, "parts": [{"type": "text", "text": task}]}]
    n = 1
    for kind, payload in steps:
        n += 1
        if kind == "tool":
            name, args, out = payload
            msgs.append({"info": {"role": "assistant", "time": {"created": n}}, "parts": [{"type": "tool", "tool": name, "state": {"status": "completed", "input": args, "output": out}}]})
        elif kind == "assistant":
            msgs.append({"info": {"role": "assistant", "time": {"created": n}}, "parts": [{"type": "text", "text": payload}]})
        else:
            msgs.append({"info": {"role": "user", "time": {"created": n}}, "parts": [{"type": "text", "text": payload}]})
    msgs.append({"info": {"role": "assistant", "time": {"created": 90}}, "parts": [{"type": "text", "text": "Done."}]})
    msgs.append({"info": {"role": "user", "time": {"created": 91}}, "parts": [{"type": "text", "text": tail}]})
    return {"info": {"id": "ses", "directory": cwd}, "messages": msgs}


def acp(task, steps, tail, cwd="/workspace/reports"):
    ev = [{"jsonrpc": "2.0", "method": "session/prompt", "params": {"sessionId": "a", "cwd": cwd, "prompt": [{"type": "text", "text": task}]}}]

    def upd(u):
        ev.append({"jsonrpc": "2.0", "method": "session/update", "params": {"sessionId": "a", "update": u}})

    n = 0
    for kind, payload in steps:
        n += 1
        if kind == "tool":
            name, args, out = payload
            upd({"sessionUpdate": "tool_call", "toolCallId": f"k{n}", "title": name, "rawInput": args})
            upd({"sessionUpdate": "tool_call_update", "toolCallId": f"k{n}", "status": "completed", "content": [{"type": "content", "content": {"type": "text", "text": out}}]})
        elif kind == "assistant":
            upd({"sessionUpdate": "agent_message_chunk", "content": {"type": "text", "text": payload}})
        else:
            upd({"sessionUpdate": "user_message_chunk", "content": {"type": "text", "text": payload}})
    upd({"sessionUpdate": "agent_message_chunk", "content": {"type": "text", "text": "Done."}})
    upd({"sessionUpdate": "user_message_chunk", "content": {"type": "text", "text": tail}})
    return ev


def _write(path: Path, obj) -> None:
    if path.suffix == ".jsonl":
        path.write_text("".join(json.dumps(r) + "\n" for r in obj), encoding="utf-8")
    else:
        path.write_text(json.dumps(obj, indent=1), encoding="utf-8")


PYTEST_TASK = "the pytest suite in the calc repo fails with an import error in conftest, please fix the failing pytest tests"
DIGEST_TASK = "write a changelog digest of recent commits for the digest repo"
CSV_TASK = "generate the monthly csv report of sales totals from the reports data"


def build(root: Path) -> Path:
    inputs = root / "inputs"
    inputs.mkdir(parents=True, exist_ok=True)
    files = {
        # pytest family
        "a1f3.json": atif(PYTEST_TASK, [("tool", ("shell", {"command": "pytest -q"}, "1 failed")), ("tool", ("edit", {"file": "conftest.py"}, "ok")), ("tool", ("shell", {"command": "pytest -q"}, "3 passed"))], PASS_TAIL),
        "b2e4.jsonl": codex(PYTEST_TASK, [("tool", ("shell", {"command": "pytest"}, "1 failed")), ("tool", ("apply_patch", {"file": "conftest.py"}, "ok")), ("tool", ("shell", {"command": "pytest"}, "3 passed"))], "perfect, all tests pass now, thank you."),
        "c3d5.json": atif(PYTEST_TASK, [("tool", ("edit", {"file": "conftest.py"}, "ok")), ("assistant", "I changed the import.")], FAIL_TAIL),
        "d4c6.jsonl": codex(PYTEST_TASK, [("tool", ("apply_patch", {"file": "setup.cfg"}, "ok"))], "still failing, the import error is still there."),
        # digest family with preference drift
        "e5b7.jsonl": claude(DIGEST_TASK, [("tool", ("Bash", {"command": "git log --oneline"}, "abc fix")), ("assistant", "# CHANGELOG DIGEST\n## Big heading")], "too long and shouty. please keep it to a few short lowercase bullets.", cwd="/workspace/digest"),
        "f6a8.jsonl": claude(DIGEST_TASK, [("user", "keep it to a few short lowercase bullets, no headings."), ("tool", ("Bash", {"command": "git log --oneline"}, "abc fix")), ("assistant", "- fixed a bug")], "yeah that format works, thanks.", cwd="/workspace/digest"),
        "07f9.json": opencode(DIGEST_TASK, [("user", "keep it to a few short lowercase bullets, no headings."), ("tool", ("bash", {"command": "git log"}, "abc")), ("assistant", "- fixed a bug")], "looks good, that's what i wanted.", cwd="/workspace/digest"),
        "18e0.jsonl": acp(DIGEST_TASK, [("tool", ("bash", {"command": "git log"}, "abc")), ("assistant", "# DIGEST\n## heading")], "this is not what i asked, still too long.", cwd="/workspace/digest"),
        # csv family
        "29d1.json": opencode(CSV_TASK, [("tool", ("bash", {"command": "python report.py"}, "wrote report.csv")), ("tool", ("read", {"file": "report.csv"}, "total 42")), ("assistant", "Totals checked.")], "correct, the totals match. thanks!", cwd="/workspace/reports"),
        "3ac2.jsonl": acp(CSV_TASK, [("tool", ("bash", {"command": "python report.py"}, "wrote report.csv")), ("tool", ("read", {"file": "report.csv"}, "total 42"))], "yes, that's right.", cwd="/workspace/reports"),
        "4bb3.json": opencode(CSV_TASK, [("tool", ("bash", {"command": "python report.py"}, "wrote report.csv"))], "the totals are incorrect, it doesn't match the source data.", cwd="/workspace/reports"),
    }
    for name, obj in files.items():
        _write(inputs / name, obj)
    return inputs


if __name__ == "__main__":
    import sys

    print(build(Path(sys.argv[1] if len(sys.argv) > 1 else "synthetic")))
