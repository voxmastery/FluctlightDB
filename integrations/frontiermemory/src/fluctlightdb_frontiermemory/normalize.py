"""Normalize ATIF, Codex, Claude Code, OpenCode and ACP logs into one turn model.

Input files are ``.json`` or ``.jsonl``. Detection is structural, not by file
name, because corpus file names are opaque.
"""

from __future__ import annotations

import json
import re
from dataclasses import dataclass, field
from pathlib import Path
from typing import Any, Iterable

FORMATS = ("atif", "codex", "claude-code", "opencode", "acp")


@dataclass
class Turn:
    role: str  # user | assistant | tool | system
    text: str = ""
    tool_name: str | None = None
    tool_args: str | None = None
    timestamp: str | None = None
    is_tool_result: bool = False


@dataclass
class Trajectory:
    doc_id: str
    fmt: str
    turns: list[Turn] = field(default_factory=list)
    cwd: str | None = None
    agent: str | None = None
    warnings: list[str] = field(default_factory=list)

    def user_turns(self) -> list[Turn]:
        return [t for t in self.turns if t.role == "user" and not t.is_tool_result]

    @property
    def task(self) -> str:
        users = self.user_turns()
        return users[0].text if users else ""

    @property
    def trailing_user(self) -> str:
        """Final natural-language user message (the outcome), when the file has one after the task."""
        users = self.user_turns()
        if len(users) < 2:
            return ""
        return users[-1].text

    def tool_calls(self) -> list[Turn]:
        return [t for t in self.turns if t.tool_name and not t.is_tool_result]

    def tool_results(self) -> list[Turn]:
        return [t for t in self.turns if t.is_tool_result]

    def assistant_texts(self) -> list[str]:
        return [t.text for t in self.turns if t.role == "assistant" and t.text.strip()]

    @property
    def final_answer(self) -> str:
        texts = self.assistant_texts()
        return texts[-1] if texts else ""

    def first_timestamp(self) -> str | None:
        for t in self.turns:
            if t.timestamp:
                return t.timestamp
        return None

    def corrections(self) -> list[str]:
        """Middle user turns (after the task, before the outcome): feedback and preference statements."""
        users = self.user_turns()
        return [u.text for u in users[1:-1]] if len(users) >= 3 else []


def _looks_jsonl(raw: str) -> bool:
    lines = [l for l in raw.splitlines() if l.strip()]
    if len(lines) < 2:
        return False
    try:
        json.loads(raw)
        return False
    except json.JSONDecodeError:
        return True


def load_records(path: Path) -> tuple[Any, list[dict]]:
    """Return (top-level JSON value or None for JSONL, list of dict records)."""
    raw = path.read_text(encoding="utf-8", errors="replace")
    if path.suffix.lower() == ".jsonl" or _looks_jsonl(raw):
        records = []
        for line in raw.splitlines():
            line = line.strip()
            if not line:
                continue
            try:
                obj = json.loads(line)
            except json.JSONDecodeError:
                continue
            if isinstance(obj, dict):
                records.append(obj)
        if records:
            return None, records
    obj = json.loads(raw)
    if isinstance(obj, list):
        return obj, [o for o in obj if isinstance(o, dict)]
    if isinstance(obj, dict):
        return obj, [obj]
    return obj, []


def text_of(content: Any) -> str:
    """Flatten message content (string, list of parts, dict) to text."""
    if content is None:
        return ""
    if isinstance(content, str):
        return content
    if isinstance(content, dict):
        for key in ("text", "content", "message", "output"):
            if key in content:
                return text_of(content[key])
        return ""
    if isinstance(content, list):
        parts = []
        for part in content:
            if isinstance(part, str):
                parts.append(part)
            elif isinstance(part, dict):
                ptype = part.get("type")
                if ptype in (None, "text", "input_text", "output_text", "summary_text"):
                    parts.append(text_of(part.get("text", part.get("content"))))
        return "\n".join(p for p in parts if p)
    return str(content)


def _dump(obj: Any, limit: int = 2000) -> str:
    if obj is None:
        return ""
    if isinstance(obj, str):
        return obj[:limit]
    try:
        return json.dumps(obj, ensure_ascii=False)[:limit]
    except (TypeError, ValueError):
        return str(obj)[:limit]


def _is_acp(r: dict) -> bool:
    method = r.get("method")
    if isinstance(method, str) and method.startswith(("session/", "fs/", "terminal/")):
        return True
    params = r.get("params")
    if isinstance(params, dict) and isinstance(params.get("update"), dict):
        return True
    if isinstance(r.get("update"), dict) and "sessionUpdate" in r["update"]:
        return True
    return "sessionUpdate" in r


def detect_format(top: Any, records: list[dict]) -> str:
    if isinstance(top, dict):
        steps = top.get("steps")
        if isinstance(steps, list) and (
            str(top.get("schema_version", "")).upper().startswith("ATIF")
            or "agent" in top
            or any(isinstance(s, dict) and "source" in s for s in steps)
        ):
            return "atif"
        if isinstance(top.get("messages"), list) and (
            "info" in top or any(isinstance(m, dict) and "parts" in m for m in top["messages"])
        ):
            return "opencode"
        for key in ("events", "updates", "log"):
            if isinstance(top.get(key), list) and any(isinstance(e, dict) and _is_acp(e) for e in top[key]):
                return "acp"
        if _is_acp(top):
            return "acp"
    if not records:
        return "unknown"
    acp = sum(1 for r in records if _is_acp(r))
    if acp and acp >= len(records) / 2:
        return "acp"
    codex = sum(
        1
        for r in records
        if r.get("type") in ("session_meta", "response_item", "event_msg", "turn_context", "compacted")
        and "payload" in r
    )
    if codex:
        return "codex"
    claude = sum(
        1
        for r in records
        if r.get("type") in ("user", "assistant", "system", "summary", "result", "user_message")
        and ("message" in r or "sessionId" in r or "uuid" in r)
    )
    if claude:
        return "claude-code"
    if any("parts" in r and ("info" in r or "role" in r) for r in records):
        return "opencode"
    if isinstance(top, dict) and isinstance(top.get("steps"), list):
        return "atif"
    if any(r.get("role") in ("user", "assistant") for r in records):
        return "atif"
    return "unknown"


def _role_of(source: Any) -> str:
    s = str(source or "").lower()
    return {"agent": "assistant", "assistant": "assistant", "user": "user", "system": "system"}.get(s, s or "assistant")


def _parse_atif(top: Any, records: list[dict], traj: Trajectory) -> None:
    steps: list[dict] = []
    if isinstance(top, dict) and isinstance(top.get("steps"), list):
        steps = [s for s in top["steps"] if isinstance(s, dict)]
        agent = top.get("agent")
        if isinstance(agent, dict):
            traj.agent = agent.get("name")
            extra = agent.get("extra")
            if isinstance(extra, dict) and extra.get("cwd"):
                traj.cwd = str(extra["cwd"])
    elif isinstance(top, list):
        if records and all("role" in r for r in records):
            steps = [{"source": r.get("role"), "message": r.get("content"), "tool_calls": r.get("tool_calls")} for r in records]
        else:
            steps = records
    for s in steps:
        role = _role_of(s.get("source") or s.get("role"))
        ts = s.get("timestamp")
        text = text_of(s.get("message"))
        if role == "system":
            m = re.search(r"(?:cwd|working directory)[:=]\s*(\S+)", text)
            if m and not traj.cwd:
                traj.cwd = m.group(1)
        if text.strip():
            traj.turns.append(Turn(role=role, text=text, timestamp=ts))
        call_names: dict[str, str] = {}
        for c in s.get("tool_calls") or []:
            if not isinstance(c, dict):
                continue
            name = str(c.get("function_name") or c.get("name") or "tool")
            if c.get("tool_call_id"):
                call_names[str(c["tool_call_id"])] = name
            traj.turns.append(Turn(role="assistant", tool_name=name, tool_args=_dump(c.get("arguments", c.get("input"))), timestamp=ts))
        obs = s.get("observation")
        results = obs.get("results") if isinstance(obs, dict) else None
        for res in results or []:
            if not isinstance(res, dict):
                continue
            cid = res.get("source_call_id")
            traj.turns.append(Turn(role="tool", text=text_of(res.get("content")), tool_name=call_names.get(str(cid)) if cid else None, is_tool_result=True, timestamp=ts))


def _is_codex_context_block(text: str) -> bool:
    head = text.lstrip()[:200]
    return head.startswith(("<environment_context>", "<user_instructions>", "<permissions", "<ENVIRONMENT_CONTEXT>"))


def _parse_codex(records: list[dict], traj: Trajectory) -> None:
    call_names: dict[str, str] = {}
    traj.agent = "codex"
    for r in records:
        rtype = r.get("type")
        payload = r.get("payload") if isinstance(r.get("payload"), dict) else {}
        ts = r.get("timestamp")
        if rtype == "session_meta":
            traj.cwd = payload.get("cwd") or traj.cwd
            continue
        if rtype == "turn_context":
            traj.cwd = traj.cwd or payload.get("cwd")
            continue
        if rtype != "response_item":
            # event_msg duplicates response_item user/agent messages; skip.
            continue
        ptype = payload.get("type")
        if ptype == "message":
            role = str(payload.get("role") or "assistant")
            text = text_of(payload.get("content"))
            if role in ("user", "developer") and _is_codex_context_block(text):
                m = re.search(r"<cwd>(.*?)</cwd>", text, re.S)
                if m and not traj.cwd:
                    traj.cwd = m.group(1).strip()
                continue
            if role == "developer":
                role = "system"
            traj.turns.append(Turn(role=role if role in ("user", "assistant", "system") else "assistant", text=text, timestamp=ts))
        elif ptype in ("function_call", "custom_tool_call", "local_shell_call"):
            name = str(payload.get("name") or ("shell" if ptype == "local_shell_call" else "tool"))
            args = payload.get("arguments", payload.get("input", payload.get("action")))
            if payload.get("call_id"):
                call_names[str(payload["call_id"])] = name
            traj.turns.append(Turn(role="assistant", tool_name=name, tool_args=_dump(args), timestamp=ts))
        elif ptype in ("function_call_output", "custom_tool_call_output"):
            cid = payload.get("call_id")
            out = payload.get("output")
            if isinstance(out, dict):
                out = out.get("content", out.get("output", ""))
            traj.turns.append(Turn(role="tool", text=out if isinstance(out, str) else text_of(out), tool_name=call_names.get(str(cid)) if cid else None, is_tool_result=True, timestamp=ts))


def _parse_claude(records: list[dict], traj: Trajectory) -> None:
    call_names: dict[str, str] = {}
    traj.agent = "claude-code"
    for r in records:
        rtype = r.get("type")
        ts = r.get("timestamp")
        if r.get("cwd") and not traj.cwd:
            traj.cwd = str(r.get("cwd"))
        if rtype not in ("user", "assistant", "user_message") or r.get("isMeta"):
            continue
        msg = r.get("message")
        if rtype == "user_message" and not isinstance(msg, dict):
            traj.turns.append(Turn(role="user", text=text_of(msg if msg is not None else r.get("content")), timestamp=ts))
            continue
        if isinstance(msg, str):
            traj.turns.append(Turn(role="user" if rtype != "assistant" else "assistant", text=msg, timestamp=ts))
            continue
        if not isinstance(msg, dict):
            continue
        role = "assistant" if rtype == "assistant" else "user"
        content = msg.get("content")
        if isinstance(content, str):
            if content.strip():
                traj.turns.append(Turn(role=role, text=content, timestamp=ts))
            continue
        if not isinstance(content, list):
            continue
        texts: list[str] = []
        calls: list[Turn] = []
        results: list[Turn] = []
        for part in content:
            if isinstance(part, str):
                texts.append(part)
                continue
            if not isinstance(part, dict):
                continue
            ptype = part.get("type")
            if ptype == "text":
                texts.append(str(part.get("text") or ""))
            elif ptype == "tool_use":
                name = str(part.get("name") or "tool")
                if part.get("id"):
                    call_names[str(part["id"])] = name
                calls.append(Turn(role="assistant", tool_name=name, tool_args=_dump(part.get("input")), timestamp=ts))
            elif ptype == "tool_result":
                cid = part.get("tool_use_id")
                c = part.get("content")
                results.append(Turn(role="tool", text=c if isinstance(c, str) else text_of(c), tool_name=call_names.get(str(cid)) if cid else None, is_tool_result=True, timestamp=ts))
        text = "\n".join(t for t in texts if t.strip())
        if text.strip():
            traj.turns.append(Turn(role=role, text=text, timestamp=ts))
        traj.turns.extend(calls)
        traj.turns.extend(results)


def _parse_opencode(top: Any, records: list[dict], traj: Trajectory) -> None:
    traj.agent = "opencode"
    if isinstance(top, dict) and isinstance(top.get("messages"), list):
        messages = [m for m in top["messages"] if isinstance(m, dict)]
        info = top.get("info")
        if isinstance(info, dict):
            traj.cwd = info.get("directory") or traj.cwd
    else:
        messages = records
    for m in messages:
        info = m.get("info") if isinstance(m.get("info"), dict) else m
        role = str(info.get("role") or "assistant")
        ts = None
        tinfo = info.get("time")
        if isinstance(tinfo, dict) and tinfo.get("created") is not None:
            ts = str(tinfo.get("created"))
        if not traj.cwd and isinstance(info.get("path"), dict):
            traj.cwd = info["path"].get("cwd")
        parts = m.get("parts") if isinstance(m.get("parts"), list) else []
        if not parts and "content" in m:
            traj.turns.append(Turn(role=role, text=text_of(m.get("content")), timestamp=ts))
            continue
        texts: list[str] = []
        calls: list[Turn] = []
        results: list[Turn] = []
        for p in parts:
            if not isinstance(p, dict):
                continue
            ptype = p.get("type")
            if ptype == "text" and not p.get("synthetic") and not p.get("ignored"):
                texts.append(str(p.get("text") or ""))
            elif ptype == "tool":
                name = str(p.get("tool") or "tool")
                state = p.get("state") if isinstance(p.get("state"), dict) else {}
                calls.append(Turn(role="assistant", tool_name=name, tool_args=_dump(state.get("input")), timestamp=ts))
                out = state.get("output", state.get("error"))
                if out is not None:
                    results.append(Turn(role="tool", text=out if isinstance(out, str) else text_of(out), tool_name=name, is_tool_result=True, timestamp=ts))
        text = "\n".join(t for t in texts if t.strip())
        if text.strip():
            traj.turns.append(Turn(role="user" if role == "user" else "assistant", text=text, timestamp=ts))
        traj.turns.extend(calls)
        traj.turns.extend(results)


def _parse_acp(top: Any, records: list[dict], traj: Trajectory) -> None:
    traj.agent = "acp"
    events = records
    if isinstance(top, dict):
        for key in ("events", "updates", "log"):
            if isinstance(top.get(key), list):
                events = [e for e in top[key] if isinstance(e, dict)]
                break
    chunks: dict[str, list[str]] = {"user": [], "assistant": []}
    calls: dict[str, Turn] = {}

    def flush(role: str) -> None:
        if chunks[role]:
            text = "".join(chunks[role])
            chunks[role] = []
            if text.strip():
                traj.turns.append(Turn(role=role, text=text))

    for e in events:
        method = e.get("method")
        params = e.get("params") if isinstance(e.get("params"), dict) else {}
        ts = e.get("timestamp")
        if method == "session/prompt":
            flush("assistant")
            flush("user")
            text = text_of(params.get("prompt"))
            if text.strip():
                traj.turns.append(Turn(role="user", text=text, timestamp=ts))
            cwd = params.get("cwd")
            if cwd and not traj.cwd:
                traj.cwd = str(cwd)
            continue
        upd = params.get("update") if isinstance(params.get("update"), dict) else e.get("update") if isinstance(e.get("update"), dict) else e
        if not isinstance(upd, dict):
            continue
        kind = upd.get("sessionUpdate")
        if kind == "user_message_chunk":
            flush("assistant")
            chunks["user"].append(text_of(upd.get("content")))
        elif kind == "agent_message_chunk":
            flush("user")
            chunks["assistant"].append(text_of(upd.get("content")))
        elif kind == "tool_call":
            flush("user")
            flush("assistant")
            name = str(upd.get("title") or upd.get("kind") or "tool")
            t = Turn(role="assistant", tool_name=name, tool_args=_dump(upd.get("rawInput")), timestamp=ts)
            if upd.get("toolCallId"):
                calls[str(upd["toolCallId"])] = t
            traj.turns.append(t)
        elif kind == "tool_call_update":
            content = upd.get("content")
            text = ""
            if isinstance(content, list):
                text = "\n".join(text_of(c.get("content", c)) for c in content if isinstance(c, dict))
            if not text and upd.get("rawOutput") is not None:
                text = _dump(upd.get("rawOutput"))
            if upd.get("status") in ("completed", "failed") or text:
                flush("user")
                flush("assistant")
                parent = calls.get(str(upd.get("toolCallId")))
                traj.turns.append(Turn(role="tool", text=text, tool_name=parent.tool_name if parent else None, is_tool_result=True, timestamp=ts))
    flush("user")
    flush("assistant")


def parse_file(path: Path) -> Trajectory:
    try:
        top, records = load_records(path)
    except Exception as exc:
        return Trajectory(doc_id=path.name, fmt="unknown", warnings=[f"load error: {exc!r}"])
    fmt = detect_format(top, records)
    traj = Trajectory(doc_id=path.name, fmt=fmt)
    try:
        if fmt == "atif":
            _parse_atif(top, records, traj)
        elif fmt == "codex":
            _parse_codex(records, traj)
        elif fmt == "claude-code":
            _parse_claude(records, traj)
        elif fmt == "opencode":
            _parse_opencode(top, records, traj)
        elif fmt == "acp":
            _parse_acp(top, records, traj)
        else:
            traj.warnings.append("unknown format")
    except Exception as exc:  # one bad file must not kill the dream
        traj.warnings.append(f"parse error: {exc!r}")
    return traj


def iter_input_files(inputs: Path) -> Iterable[Path]:
    for p in sorted(inputs.rglob("*")):
        if p.is_file() and not p.is_symlink() and p.suffix.lower() in (".json", ".jsonl"):
            yield p


def normalize_dir(inputs: Path) -> list[Trajectory]:
    return [parse_file(p) for p in iter_input_files(inputs)]
