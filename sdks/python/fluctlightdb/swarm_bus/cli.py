"""swarm-bus (full Python CLI) for the FluctlightDB Swarm Bus v2.

Installed as ``fluctlight-swarm-bus``. The native ``swarm-bus`` binary (crates/fluctlight-swarm)
answers the hot commands itself and hands everything else to this CLI. Both accept the same arguments.

v1 (unchanged):
  swarm-bus health
  swarm-bus post --from A --to B|all --topic T --kind decision|contract|lock|handoff|question|blocker|status --msg "..." [--compact]
  swarm-bus post 'A>B|C|topic|m=...'                     # raw v1 frame
  swarm-bus inbox --for A [--limit 20] [--since N|iso] [--include-self] [--topic T] [--compact|--json]
  swarm-bus recall --query "..." [--limit 8] [--compact|--json] [--deep]   # --deep = FluctlightBrain.recall
  swarm-bus status [--json]
  swarm-bus pack
v2 (agent-native, see docs/SWARM_BUS_WIRE.md; identity from --as or $SWARM_AGENT):
  swarm-bus converse ['K[>DST] [#TOPIC] [^REF] [+files] text' ...]   # post 0..n frames + pull unread, one round trip
  swarm-bus say 'frame' | unread | thread <id> | since <id> | show <id>... | find <query...> | dict | forget
  swarm-bus inbox --v2 | recall --v2 --query Q | post --v2 'frame'       (or export SWARM_WIRE=2)

Transport: Unix socket bus.sock (dense wire). SWARM_BUS_TRANSPORT=tcp uses HTTP JSON on 127.0.0.1:8765.
"""
from __future__ import annotations

import argparse
from http import client as httpclient
import json
import os
import socket
import tempfile
import sys
import urllib.parse

from .client import KIND_CODE, Bus, BusError, frame_v1

ROOT = os.environ.get("SWARM_ROOT", os.path.join(tempfile.gettempdir(), "fluctlight-swarm"))
SOCK = os.environ.get("SWARM_BUS_SOCK", os.path.join(ROOT, "bus.sock"))
SOCK_HTTP = os.path.join(ROOT, "bus.http.sock")
TCP_HOST, TCP_PORT = "127.0.0.1", int(os.environ.get("SWARM_PORT", "8765"))


def use_unix():
    t = os.environ.get("SWARM_BUS_TRANSPORT")
    if t == "tcp":
        return False
    if t == "unix":
        return True
    return os.path.exists(SOCK)


def http_call(method, path, payload=None, timeout=120):
    """HTTP JSON to the sidecar: TCP when forced, else the Unix HTTP socket if present."""
    if os.environ.get("SWARM_BUS_TRANSPORT") != "tcp" and os.path.exists(SOCK_HTTP):
        c = httpclient.HTTPConnection("localhost", timeout=timeout)
        c.sock = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
        c.sock.settimeout(timeout)
        c.sock.connect(SOCK_HTTP)
    else:
        c = httpclient.HTTPConnection(TCP_HOST, TCP_PORT, timeout=timeout)
    body = json.dumps(payload).encode() if payload is not None else None
    c.request(method, path, body=body, headers={"Content-Type": "application/json"})
    r = c.getresponse()
    data = r.read().decode("utf-8")
    c.close()
    if "json" in (r.getheader("Content-Type") or ""):
        return r.status, json.loads(data)
    return r.status, data


def die(msg, code=1):
    print(msg, file=sys.stderr)
    sys.exit(code)


def print_lines(resp):
    if resp and resp != "-":
        print(resp)


def main(argv):
    p = argparse.ArgumentParser(prog="swarm-bus", description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    sub = p.add_subparsers(dest="cmd", required=True)
    sub.add_parser("health")
    pp = sub.add_parser("post")
    pp.add_argument("frame", nargs="?", help="raw frame (v1 SRC>DST|K|TOPIC|k=v, or v2 with --v2)")
    pp.add_argument("--from", dest="sender")
    pp.add_argument("--to", default="all")
    pp.add_argument("--topic", default="")
    pp.add_argument("--kind", default="status", choices=sorted(KIND_CODE))
    pp.add_argument("--msg", "--message", dest="msg")
    pp.add_argument("--file", dest="files", action="append", default=[])
    pp.add_argument("--compact", action="store_true")
    pp.add_argument("--v2", action="store_true")
    pp.add_argument("--as", dest="me")
    pi = sub.add_parser("inbox")
    pi.add_argument("--for", dest="agent")
    pi.add_argument("--limit", type=int)
    pi.add_argument("--since", help="seq number or ISO timestamp")
    pi.add_argument("--topic")
    pi.add_argument("--include-self", action="store_true")
    pi.add_argument("--compact", action="store_true")
    pi.add_argument("--json", action="store_true")
    pi.add_argument("--v2", action="store_true")
    pi.add_argument("--as", dest="me")
    pr = sub.add_parser("recall")
    pr.add_argument("--query", required=True)
    pr.add_argument("--limit", type=int, default=8)
    pr.add_argument("--compact", action="store_true")
    pr.add_argument("--json", action="store_true")
    pr.add_argument("--deep", action="store_true", help="FluctlightBrain.recall over the persisted brain (ms)")
    pr.add_argument("--v2", action="store_true")
    pr.add_argument("--as", dest="me")
    ps = sub.add_parser("status")
    ps.add_argument("--json", action="store_true")
    sub.add_parser("pack")
    for name in ("converse", "c"):
        pc = sub.add_parser(name)
        pc.add_argument("frames", nargs="*", help="v2 frames; '-' reads one frame per stdin line")
        pc.add_argument("--as", dest="me")
        pc.add_argument("--cap", type=int, default=200)
    for name in ("say", "find"):
        px = sub.add_parser(name)
        px.add_argument("words", nargs="+")
        px.add_argument("--as", dest="me")
        px.add_argument("--limit", type=int, default=8)
    for name in ("thread", "since"):
        px = sub.add_parser(name)
        px.add_argument("id")
        px.add_argument("--as", dest="me")
        px.add_argument("--cap", type=int, default=200)
    px = sub.add_parser("show")
    px.add_argument("ids", nargs="+")
    px.add_argument("--as", dest="me")
    for name in ("unread", "dict", "forget"):
        px = sub.add_parser(name)
        px.add_argument("--as", dest="me")
        px.add_argument("--limit", type=int, default=200)
    a = p.parse_args(argv)
    unix = use_unix()
    v2_env = os.environ.get("SWARM_WIRE") == "2"
    me = getattr(a, "me", None) or os.environ.get("SWARM_AGENT")

    def need_me():
        if not me:
            die("swarm-bus: who are you? pass --as <agent> or export SWARM_AGENT", 2)
        return me

    def wire(line):
        """One request over bus.sock, or POST /f when forced onto TCP."""
        if unix:
            with Bus(sock=SOCK, load_dict=False) as b:
                return b.raw(line)
        return _wire_http(line)

    def _wire_http(line):
        c = httpclient.HTTPConnection(TCP_HOST, TCP_PORT, timeout=30)
        c.request("POST", "/f", body=line.encode("utf-8"), headers={"Content-Type": "text/plain"})
        data = c.getresponse().read().decode("utf-8")
        c.close()
        return data.rstrip("\n")

    def check(resp):
        if resp.startswith("!"):
            die(resp)
        return resp

    try:
        if a.cmd == "health":
            if unix:
                print(check(wire("H")))
            else:
                print(json.dumps(http_call("GET", "/health")[1], indent=1))
            return 0

        # ------------------------------------------------------------ v2 verbs
        if a.cmd in ("converse", "c"):
            frames = []
            for f in a.frames:
                if f == "-":
                    frames += [l for l in sys.stdin.read().split("\n") if l.strip()]
                else:
                    frames.append(f.replace("\n", "\\n"))
            print_lines(check(wire("\n".join(["converse %s %d %d" % (need_me(), len(frames), a.cap)] + frames))))
            return 0
        if a.cmd == "say":
            print(check(wire("post %s %s" % (need_me(), " ".join(a.words).replace("\n", "\\n")))))
            return 0
        if a.cmd == "find":
            print_lines(check(wire("recall %s %d %s" % (me or "-", a.limit, " ".join(a.words).replace("\n", " ")))))
            return 0
        if a.cmd == "unread":
            print_lines(check(wire("inbox %s %d" % (need_me(), a.limit))))
            return 0
        if a.cmd == "thread":
            print_lines(check(wire("thread %s %s" % (me or "-", a.id.lstrip("^")))))
            return 0
        if a.cmd == "since":
            print_lines(check(wire("since %s %s %d" % (me or "-", a.id.lstrip("^"), a.cap))))
            return 0
        if a.cmd == "show":
            print_lines(check(wire("show %s %s" % (me or "-", " ".join(a.ids)))))
            return 0
        if a.cmd == "dict":
            print_lines(check(wire("dict %s" % (me or "-"))))
            return 0
        if a.cmd == "forget":
            print_lines(check(wire("forget %s" % need_me())))
            return 0

        if a.cmd == "post":
            if (a.v2 or (v2_env and not a.sender)) and a.frame and not a.msg:
                print(check(wire("post %s %s" % (need_me(), a.frame.replace("\n", "\\n")))))
                return 0
            if a.frame:
                frame = a.frame
            elif (a.sender or (a.v2 and me)) and a.msg:
                frame = frame_v1(a.sender or me, a.msg, a.to, a.kind, a.topic, a.files)
            else:
                die("post needs a raw frame or --from and --msg", 2)
            if unix:
                print(check(wire("P " + frame)))
                return 0
            code, out = http_call("POST", "/post?compact=1" if (a.compact or a.frame) else "/post", {"frame": frame})
            if isinstance(out, str):
                print(out.rstrip("\n"))
                return 0 if out.startswith("ok") else 1
            print(json.dumps(out, indent=1) if not (a.compact or a.frame) else "ok %s %s %s" % (out.get("seq"), out.get("id"), out.get("engram_id")))
            return 0 if out.get("ok") else 1

        if a.cmd == "inbox":
            if a.v2 or (v2_env and not a.agent):
                print_lines(check(wire("inbox %s %d" % (a.agent or need_me(), a.limit or 200))))
                return 0
            if not a.agent:
                die("swarm-bus inbox: error: the following arguments are required: --for", 2)
            limit = a.limit or 20
            if unix and not a.json and not a.topic:
                resp = check(wire("I %s %d %s%s" % (a.agent, limit, a.since or "-", " self" if a.include_self else "")))
                if a.compact:
                    print_lines(resp)
                else:
                    lines = [] if resp in ("-", "") else resp.split("\n")
                    print("inbox for %s: %d" % (a.agent, len(lines)))
                    for l in lines:
                        print(l)
                return 0
            qs = {"for": a.agent, "limit": limit}
            if a.since:
                qs["since"] = a.since
            if a.topic:
                qs["topic"] = a.topic
            if a.include_self:
                qs["include_self"] = "1"
            if a.compact:
                qs["compact"] = "1"
            code, out = http_call("GET", "/inbox?" + urllib.parse.urlencode(qs))
            if isinstance(out, str):
                print_lines(out.rstrip("\n"))
                return 0
            if a.json or not out.get("ok"):
                print(json.dumps(out, indent=1, ensure_ascii=False))
            else:
                print("inbox for %s: %d message(s)" % (a.agent, out["count"]))
                for m in out["messages"]:
                    print("#%s %s [%s] %s -> %s | %s\n    %s" % (m["seq"], m["ts"], m["kind"], m["from"], m["to"], m["topic"], m["message"]))
            return 0 if out.get("ok") else 1

        if a.cmd == "recall":
            if a.v2 or (v2_env and not a.json and not a.deep):
                print_lines(check(wire("recall %s %d %s" % (me or "-", a.limit, a.query.replace("\n", " ")))))
                return 0
            if unix and not a.json and not a.deep:
                resp = check(wire("R %d %s" % (a.limit, a.query.replace("\n", " "))))
                if a.compact:
                    print_lines(resp)
                else:
                    lines = [] if resp in ("-", "") else resp.split("\n")
                    print("recall %r: %d hit(s)" % (a.query, len(lines)))
                    for l in lines:
                        print(l)
                return 0
            payload = {"query": a.query, "limit": a.limit}
            if a.compact:
                payload["compact"] = True
            if a.deep:
                payload["deep"] = True
            code, out = http_call("POST", "/recall", payload)
            if isinstance(out, str):
                print_lines(out.rstrip("\n"))
                return 0
            print(json.dumps(out, indent=1, ensure_ascii=False))
            return 0 if out.get("ok") else 1

        if a.cmd == "status":
            code, out = http_call("GET", "/status")
            if a.json or not out.get("ok"):
                print(json.dumps(out, indent=1, ensure_ascii=False))
                return 0 if out.get("ok") else 1
            print("agents: " + (", ".join("%s (sent %d, last %s)" % (x["agent"], x["sent"], x["last_seen"]) for x in out["agents"]) or "none"))
            print("total_messages: %d  total_memories: %d  by_kind: %s" % (out["total_messages"], out["total_memories"], json.dumps(out["messages_by_kind"])))
            ps_ = out.get("persist") or {}
            print("persist: seq %s of %s (lag %s) %s" % (ps_.get("persisted_seq"), ps_.get("journal_seq"), ps_.get("lag"), json.dumps(ps_.get("counts"))))
            for m in out["recent_events"]:
                print("#%s %s [%s] %s -> %s | %s :: %s" % (m["seq"], m["ts"], m["kind"], m["from"], m["to"], m["topic"], m["message"]))
            return 0

        if a.cmd == "pack":
            code, out = http_call("POST", "/pack", {})
            print(json.dumps(out, indent=1))
            return 0 if isinstance(out, dict) and out.get("ok") else 1
    except BusError as e:
        die(str(e))
    except (ConnectionRefusedError, FileNotFoundError, socket.error) as e:
        die("swarm-bus: daemon unreachable (%s)" % e, 2)
    return 0


def run() -> None:
    """Console-script entry point (fluctlight-swarm-bus)."""
    sys.exit(main(sys.argv[1:]))


if __name__ == "__main__":
    run()
