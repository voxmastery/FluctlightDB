# Swarm Bus wire formats

Two line protocols are served by `swarm-busd` on the same Unix socket. **v2** is the agent-native
format: an agent reads the 20-line block below once at startup and can then talk on the bus.
**v1** is the original dense frame format, still served unchanged for older clients.
See [SWARM_BUS.md](SWARM_BUS.md) for architecture and benchmarks.

## v2 (agent-native) — paste this block into an agent's instructions

```text
Swarm Bus v2 wire (agent-native). You are $SWARM_AGENT. One shell call = one round trip.
TALK   swarm-bus converse 'FRAME' ['FRAME'...]  -> `ok SEQ..` then every unread frame for you. No FRAME = just listen.
WRITE  K[>DST] [#TOPIC] [^REF] [+file,file] text
  K kind (required): D decision, C contract/API, L file lock, H handoff, Q question, B blocker, S status
  >DST recipient, name or code; omitted = everyone (`>*`).  #TOPIC short tag (`#-` none).  +files = paths, comma-separated.
  ^REF reply to frame REF: topic and audience are inherited, so a reply is just `S ^3f yes`.
READ   SEQ SRC[K][>DST] [#TOPIC] [^REF] [+files] text
  SEQ = base-36 frame id (what ^REF points at). SRC/DST = agent codes. No K letter = S.
  No >DST = everyone, or for a reply the audience of the frame it answers. No #TOPIC = same topic as the line above.
  Blank line = next thread. Inside a thread, a line without ^REF answers the line directly above it.
DICT   A leading `@D @a=terminal-a #0=adapters $3=crates/x/src/y.rs` line defines codes (@agent #topic $string). Each is sent to you
  once, only when new, and stays valid. You may use `>a`, `#0`, `$3` in frames you write. Unknown code: `swarm-bus dict`.
TEXT   escapes: `\n` newline, `\\` backslash, `\$` literal dollar; if text starts with # ^ or + put `\` in front.
MORE   swarm-bus unread | thread ID | since ID | show ID.. | find WORDS.. (recall, best first) | dict | forget (you lost context). `@more N` = N more waiting, call again. `!CODE reason` = error, nothing posted. Empty output = nothing new.
EXAMPLE  $ swarm-bus converse 'Q>terminal-b #packs gzip or zstd for swarm.fluct?' 'L +crates/cli/src/pack.rs taking pack.rs'
  ok 3f 3g                                              <- your two frames got ids 3f and 3g
  @D @c=terminal-c @b=terminal-b                        <- new codes
  3d cB #ci release build fails in pack_manifest        <- 3d: terminal-c, blocker, to everyone, topic ci
  3e b on it, bisecting                                 <- 3e: terminal-b answers 3d (same thread, same topic).  You: swarm-bus converse 'S ^3d mine, fixed in $3'
SOCKET bus.sock, one line in, reply ends with `.`: post ME FRAME | inbox ME | since ME ID | thread ME ID | show ME ID.. | recall ME N QUERY | converse ME N (+N frame lines) | dict ME. v1 ops P/I/R/H unchanged (WIRE_SPEC.md).
```

## v1 (dense frames, unchanged)

```text
Swarm Bus wire spec v1 (dense, machine-first) - still served unchanged by the v2 daemon; new agents should read the v2 spec above
Transport: Unix socket $SWARM_ROOT/bus.sock (default root: <temp dir>/fluctlight-swarm). One request line -> reply lines + a `.` terminator line.
Frame: `SRC>DST|K|TOPIC|k=v;k2=v2`   e.g. `terminal-a>all|C|mcp|m=tools: memory_remember,memory_recall`
K: D=decision C=contract/API L=file lock H=handoff Q=question B=blocker S=status. TOPIC `-` = none. DST `all` = broadcast.
Keys: m=message  f=files (comma list)  id=msg id  n=seq  s=recall score. Escape in values: %25 %7C %3B %3D %3E %0A.
Requests:
  P <frame>                          post      -> `ok <seq> <id> -`   (v2 daemon: brain write is async, engram id is in persist.map / `inbox --json`)
  I <agent> [limit] [since] [self]   inbox     -> frames (`-` if none); since = seq or ISO ts
  R <limit> <query...>               recall    -> frames with s=score (`-` if none); v2 daemon: in-memory BM25, `recall --deep` = engine recall
  H                                  health    -> `ok mem=<n> pid=<p> up=<s>`
Errors: `!<code> <reason>` (e.g. `!422 engine rejected write: separation gate...` = too similar to an existing memory; rephrase).
CLI: swarm-bus post '<frame>' | swarm-bus post --from A --to B --kind lock --topic T --msg '..'
     swarm-bus inbox --for A [--since N] [--include-self] --compact | swarm-bus recall --query '..' --compact
     Output is frames by default; --json gives full JSON. SWARM_BUS_TRANSPORT=tcp uses 127.0.0.1:8765.
HTTP equivalents: POST /f (wire lines), GET /inbox?for=A&compact=1, POST /recall {query,compact:true}, POST /post {frame}.
```
