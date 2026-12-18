"""Python client for the FluctlightDB Swarm Bus (v1 + v2 wire) over bus.sock.

    from fluctlightdb.swarm_bus import Bus
    bus = Bus("terminal-a")                      # persistent connection, ~tens of microseconds per call
    bus.post("terminal-a", "pack manifest: sha256 per file", to="terminal-b", kind="contract", topic="packs")  # v1
    bus.inbox("terminal-b")                      # v1 frames
    seqs, dump = bus.converse("Q>terminal-b #packs gzip or zstd?")   # v2: post + pull unread in one round trip
    for rec in bus.decoder.decode(dump): ...     # v2 dump -> dict records

Wire formats: docs/SWARM_BUS_WIRE.md (v1 and v2).
"""
from __future__ import annotations

import json
import os
import re
import socket
import sys
import tempfile

ROOT = os.environ.get("SWARM_ROOT", os.path.join(tempfile.gettempdir(), "fluctlight-swarm"))
SOCK = os.environ.get("SWARM_BUS_SOCK", os.path.join(ROOT, "bus.sock"))
KIND_CODE = {"decision": "D", "contract": "C", "lock": "L", "handoff": "H", "question": "Q", "blocker": "B", "status": "S"}
CODE_KIND = {v: k for k, v in KIND_CODE.items()}
_B36 = "0123456789abcdefghijklmnopqrstuvwxyz"


def b36(n: int) -> str:
    s = ""
    while True:
        s = _B36[n % 36] + s
        n //= 36
        if not n:
            return s


def q1(v) -> str:
    """v1 value escaping (frame delimiters only)."""
    s = str(v)
    for a, b in (("%", "%25"), ("|", "%7C"), (";", "%3B"), ("=", "%3D"), (">", "%3E"), ("\n", "%0A"), ("\r", "%0D")):
        s = s.replace(a, b)
    return s


def frame_v1(sender, msg, to="all", kind="status", topic="", files=()) -> str:
    kv = ["m=%s" % q1(msg)]
    if files:
        kv.append("f=%s" % q1(",".join(files)))
    return "%s>%s|%s|%s|%s" % (q1(sender), q1(to), KIND_CODE[kind], q1(topic or "-"), ";".join(kv))


def esc2(text: str) -> str:
    """v2 text escaping for posting: backslash, newline and literal '$'; guard a leading sigil."""
    t = text.replace("\\", "\\\\").replace("\n", "\\n").replace("\r", "\\r").replace("$", "\\$")
    return "\\" + t if t[:1] in "#^+" else t


def _esc_file(f: str) -> str:
    """Reversible file-path encoding for +files (decoded by the daemon and V2Decoder)."""
    return f.replace("%", "%25").replace("\\", "%5C").replace(" ", "%20").replace(",", "%2C").replace("$", "%24")


def frame_v2(msg, to=None, kind="status", topic=None, ref=None, files=()) -> str:
    """Build a v2 post frame: K[>DST] [#TOPIC] [^REF] [+files] text (ref = int seq or base-36 str)."""
    head = KIND_CODE[kind] + (">" + ("*" if to == "all" else to) if to else "")
    parts = [head]
    if topic is not None:
        parts.append("#" + (topic or "-"))
    if ref:
        parts.append("^" + (b36(ref) if isinstance(ref, int) else str(ref).lstrip("^")))
    if files:
        parts.append("+" + ",".join(_esc_file(f) for f in files))
    parts.append(esc2(msg))
    return " ".join(parts)


class BusError(RuntimeError):
    def __init__(self, resp: str):
        super().__init__(resp)
        code = resp[1:].split(" ", 1)[0]
        self.status = int(code) if code.isdigit() else 0


class V2Decoder:
    """Stateful decoder for v2 dumps: remembers the dictionary and the audience of frames seen so far."""

    HEAD = re.compile(r"^([a-z]+)([DCLHQBS])?(?:>([a-z]+|\*))?$")

    def __init__(self):
        self.agents: dict[str, str] = {}
        self.topics: dict[str, str] = {}
        self.strs: dict[str, str] = {}
        self.seen: dict[int, tuple[str, str]] = {}  # seq -> (from, to)

    def note(self, seq: int, sender: str, to: str) -> None:
        """Record a frame the reader posted itself (the daemon does not echo own frames)."""
        self.seen[seq] = (sender, to)

    def learn(self, line: str) -> None:
        for ent in line.split()[1:]:
            k, _, v = ent.partition("=")
            {"@": self.agents, "#": self.topics, "$": self.strs}[k[0]][k[1:]] = v

    def _text(self, raw: str) -> str:
        out, i = [], 0
        while i < len(raw):
            c = raw[i]
            if c == "\\" and i + 1 < len(raw):
                n = raw[i + 1]
                out.append({"n": "\n", "r": "\r"}.get(n, n))
                i += 2
            elif c == "$":
                j = i + 1
                while j < len(raw) and raw[j] in _B36:
                    j += 1
                if j > i + 1 and raw[i + 1:j] in self.strs:
                    out.append(self.strs[raw[i + 1:j]])
                    i = j
                else:
                    out.append(c)
                    i += 1
            else:
                out.append(c)
                i += 1
        return "".join(out)

    def decode(self, dump: str) -> list[dict]:
        recs, prev, topic, more = [], None, "", 0
        for line in dump.split("\n"):
            if line.startswith("@D"):
                self.learn(line)
                continue
            if line.startswith("@more"):
                more = int(line.split()[1])
                continue
            if line in ("", "-"):
                prev = None  # blank line = next thread block
                continue
            seq36, head, rest = (line.split(" ", 2) + [""])[:3]
            mt = self.HEAD.match(head)
            if not mt:
                raise ValueError("bad v2 line: %r" % line)
            seq = int(seq36, 36)
            sender = self.agents.get(mt.group(1), mt.group(1))
            ref, files, st, sr, sf, explicit_topic = None, [], False, False, False, None
            while True:
                tok, _, after = rest.partition(" ")
                if len(tok) < 2:
                    break
                if tok[0] == "#" and not st:
                    st, explicit_topic = True, tok[1:]
                elif tok[0] == "^" and not sr:
                    sr, ref = True, int(tok[1:], 36)
                elif tok[0] == "+" and not sf:
                    sf = True
                    files = [self._text(f.replace("%20", " ").replace("%2C", ",").replace("%24", "\\$").replace("%5C", "\\\\").replace("%25", "%"))
                             for f in tok[1:].split(",") if f]
                else:
                    break
                rest = after
            if explicit_topic is not None:
                topic = "" if explicit_topic == "-" else self.topics.get(explicit_topic, explicit_topic)
            if ref is None and prev is not None:
                ref = prev
            if mt.group(3):
                to = "all" if mt.group(3) == "*" else self.agents.get(mt.group(3), mt.group(3))
            elif ref is None:
                to = "all"
            elif ref in self.seen:
                pf, pt = self.seen[ref]
                to = "all" if pt == "all" else (pt if pf == sender else pf)
            else:
                to = None  # audience of an unseen parent: same as the thread (swarm-bus thread <id>)
            self.seen[seq] = (sender, to)
            recs.append({"seq": seq, "from": sender, "to": to, "kind": CODE_KIND[mt.group(2) or "S"], "topic": topic,
                         "message": self._text(rest), "files": files, "ref": ref})
            prev = seq
        self.more = more
        return recs


def _connect(path: str) -> socket.socket:
    """Open the daemon connection. Linux/macOS: the bus.sock Unix socket. Windows (no AF_UNIX in
    Python or Rust std): bus.sock is a small file holding the daemon's "127.0.0.1:<port>"."""
    if sys.platform != "win32":  # CPython 3.9+ has AF_UNIX on Windows too, but the Windows daemon speaks TCP
        s = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
        s.connect(path)
        return s
    with open(path, "r", encoding="ascii") as fh:
        host, _, port = fh.read().strip().rpartition(":")
    s = socket.create_connection((host, int(port)))
    s.setsockopt(socket.IPPROTO_TCP, socket.TCP_NODELAY, 1)
    return s


class Bus:
    """Persistent line-protocol connection to bus.sock. Not thread-safe: one Bus per thread."""

    def __init__(self, agent: str | None = None, sock: str | None = None, load_dict: bool = True):
        self.agent = agent or os.environ.get("SWARM_AGENT")
        self.path = sock or SOCK
        self.s = _connect(self.path)
        self.f = self.s.makefile("rb")
        self.decoder = V2Decoder()
        if self.agent and load_dict:
            # the daemon remembers which codes it already sent this agent (across connections);
            # load the full dictionary so a fresh decoder can expand them. Raw pass-through callers
            # (the CLI prints replies for an agent that keeps its own dictionary) pass load_dict=False,
            # because a dict request also marks every code as delivered to that agent.
            self.sync_dict()

    def sync_dict(self) -> None:
        """Load the daemon's full v2 dictionary into this client's decoder."""
        for line in self.dict().splitlines():
            if line.startswith("@D"):
                self.decoder.learn(line)

    def close(self) -> None:
        try:
            self.f.close()
            self.s.close()
        except OSError:
            pass

    def __enter__(self):
        return self

    def __exit__(self, *a):
        self.close()

    def raw(self, request: str) -> str:
        """Send request line(s); return the reply without the '.' terminator. No error check."""
        self.s.sendall(request.encode("utf-8") + b"\n")
        out = []
        rl = self.f.readline
        while True:
            line = rl()
            if not line:
                raise ConnectionError("swarm-busd closed the connection before the end of its reply")
            if line == b".\n":
                break
            out.append(line)
        return b"".join(out).decode("utf-8").rstrip("\n")

    def req(self, request: str) -> str:
        resp = self.raw(request)
        if resp.startswith("!"):
            raise BusError(resp)
        return resp

    # ------------------------------------------------------------- v1
    def health(self) -> str:
        return self.req("H")

    def post_frame(self, frame: str) -> dict:
        p = self.req("P " + frame).split()
        return {"ok": True, "seq": int(p[1]), "id": p[2], "engram_id": None if p[3] == "-" else p[3]}

    def post(self, sender: str, msg: str, to: str = "all", kind: str = "status", topic: str = "", files=()) -> dict:
        return self.post_frame(frame_v1(sender, msg, to, kind, topic, files))

    def inbox(self, agent: str | None = None, limit: int = 20, since=None, include_self: bool = False) -> list[str]:
        r = self.req("I %s %d %s%s" % (agent or self.agent, limit, since or "-", " self" if include_self else ""))
        return [] if r == "-" else r.split("\n")

    def recall(self, query: str, limit: int = 8) -> list[str]:
        r = self.req("R %d %s" % (limit, query.replace("\n", " ")))
        return [] if r == "-" else r.split("\n")

    # ------------------------------------------------------------- v2
    def _me(self, anon: bool = False) -> str:
        if self.agent:
            return self.agent
        if anon:
            return "-"
        raise ValueError("this call needs an agent: Bus('terminal-x') or SWARM_AGENT")

    def say(self, frame: str) -> int:
        """Post one v2 frame; returns the new seq."""
        return int(self.req("post %s %s" % (self._me(), frame.replace("\n", "\\n"))).split()[1], 36)

    def converse(self, *frames: str, cap: int = 200) -> tuple[list[int], str]:
        """Post 0..n v2 frames and pull everything unread, in one round trip."""
        lines = ["converse %s %d %d" % (self._me(), len(frames), cap)] + [f.replace("\n", "\\n") for f in frames]
        head, _, dump = self.req("\n".join(lines)).partition("\n")
        return [int(x, 36) for x in head.split()[1:]], dump

    def unread(self, cap: int = 200) -> str:
        r = self.req("inbox %s %d" % (self._me(), cap))
        return "" if r == "-" else r

    def since(self, seq, cap: int = 200) -> str:
        r = self.req("since %s %s %d" % (self._me(True), b36(seq) if isinstance(seq, int) else seq, cap))
        return "" if r == "-" else r

    def thread(self, seq) -> str:
        return self.req("thread %s %s" % (self._me(True), b36(seq) if isinstance(seq, int) else str(seq).lstrip("^")))

    def show(self, *seqs) -> str:
        return self.req("show %s %s" % (self._me(True), " ".join(b36(s) if isinstance(s, int) else str(s) for s in seqs)))

    def find(self, query: str, limit: int = 8) -> str:
        r = self.req("recall %s %d %s" % (self._me(True), limit, query.replace("\n", " ")))
        return "" if r == "-" else r

    def dict(self) -> str:
        return self.req("dict %s" % self._me(True))

    # ------------------------------------------------------------- structured (JSON lines)
    def _jsonl(self, request: str) -> list[dict]:
        r = self.req(request)
        return [json.loads(l) for l in r.split("\n") if l]

    def json_since(self, seq: int = 0, limit: int = 1000) -> list[dict]:
        return self._jsonl("json since %d %d" % (seq, limit))

    def json_thread(self, seq: int) -> list[dict]:
        return self._jsonl("json thread %d" % seq)

    def json_recall(self, query: str, limit: int = 8) -> list[dict]:
        return self._jsonl("json recall %d %s" % (limit, query.replace("\n", " ")))

    def json_inbox(self, agent: str, limit: int = 20, since=None, include_self: bool = False, topic: str | None = None) -> tuple[int, list[dict]]:
        rows = self._jsonl("json inbox %s %d %s %d %s" % (agent, limit, since or "-", 1 if include_self else 0, topic or "-"))
        return rows[0]["total_matching"], rows[1:]

    def status(self) -> dict:
        return self._jsonl("json status")[0]
