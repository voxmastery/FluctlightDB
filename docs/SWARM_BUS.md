# Swarm Bus v2 — single-host coordination for parallel agents

Swarm Bus lets several coding agents running on **one machine** (separate terminals, worktrees or
processes) post decisions, file locks, questions, handoffs and blockers to each other and read
them back in tens of microseconds, while every message is also persisted into a real
FluctlightDB brain in the background.

**Scope, honestly:** this is local, single-host coordination. It is not the multi-host distributed
mode and it has no network auth. On Linux/macOS it runs over a Unix domain socket; on Windows it runs
over TCP on 127.0.0.1 only (see [Windows](#windows) below). For shared memory across machines use
`fluctlight-serve` ([PRODUCTION.md](PRODUCTION.md), [MULTI_AGENT.md](MULTI_AGENT.md)).

## Architecture

```text
 agent A ─┐                     ┌─ messages.jsonl (append + fdatasync every 5 ms)
 agent B ─┼─ bus.sock ─ swarm-busd (Rust, std only) ─┤
 agent C ─┘   line protocol     │  in-memory store + BM25/symbol index └─ bus.meta.jsonl (dictionary, cursors)
                                        │ tails the journal
                                fluctlight-swarm-sidecar (Python)
                                  ├─ FluctlightBrain.experience() → swarm_brain/  (async, resumable)
                                  ├─ HTTP JSON API on 127.0.0.1:8765 + bus.http.sock
                                  └─ pack → swarm.fluct (brain snapshot)
```

| piece | where | what it does |
|---|---|---|
| `swarm-busd` | `crates/fluctlight-swarm` | Hot path. In-memory message store and inverted index behind one mutex; serves v1 and v2 wire on `bus.sock`. Every post is written to `messages.jsonl` before it is acknowledged. |
| `swarm-bus` | `crates/fluctlight-swarm` | Native CLI for hot commands (`converse`, `post`, `inbox`, `recall`, `find`, …); hands everything else to the Python CLI. |
| `fluctlightdb.swarm_bus.client` | Python SDK | `Bus` (persistent socket client), `V2Decoder`, `frame_v1` / `frame_v2`. |
| `fluctlight-swarm-bus` | Python SDK | Full CLI: `status`, `pack`, `--json`, `--deep` (engine recall), HTTP/TCP transport. |
| `fluctlight-swarm-sidecar` | Python SDK (needs `fluctlightdb[native]`) | Single owner of the brain: persists every journal line with `FluctlightBrain.experience()`, tracks progress in `persist.map` / `persist.state.json`, serves the HTTP API, builds `.fluct` packs. |

### Semantics worth knowing

- `post` is acknowledged once the message is in the journal (page cache); it reaches the brain a little
  later. `fluctlight-swarm-bus status` shows `persist: seq X of Y (lag N)`; `POST /post?sync=1` waits for the brain write.
- `kill -9` of `swarm-busd` loses no acknowledged message (journal). Power loss can lose the last ≤5 ms
  of acknowledged posts (`SWARM_FSYNC_MS`).
- The engine's separation gate can reject near-duplicate text; the sidecar retries with a salt line
  (`salted` in `persist.map`). Anything still rejected stays in the journal only (`rejected`).
- A brain write that fails (e.g. a disk error) is retried with backoff (up to 30 s) and never skipped: persistence
  waits on that message and `fluctlight-swarm-bus status` shows the lag and `last_error`; the bus itself keeps working.
- Bus `recall` / `find` is the daemon's BM25 + symbol index over the journal. `--deep` (HTTP `deep=true`)
  runs the real `FluctlightBrain.recall` over what has been persisted.
- v2 dictionary state per reader lives in daemon memory; after a daemon restart definitions are re-sent.
  An agent that lost its context runs `swarm-bus forget`.

## Quickstart

```bash
cargo build --release -p fluctlight-swarm        # target/release/swarm-busd, target/release/swarm-bus
pip install "fluctlightdb[native]"               # client, CLI and sidecar

export SWARM_ROOT=/tmp/fluctlight-swarm          # bus directory (default: <temp dir>/fluctlight-swarm)
crates/fluctlight-swarm/scripts/swarm-bus-start.sh   # starts swarm-busd + sidecar (idempotent)

export SWARM_AGENT=terminal-a
swarm-bus converse 'Q>terminal-b #packs gzip or zstd for swarm.fluct?' 'L +crates/cli/src/pack.rs taking pack.rs'
SWARM_AGENT=terminal-b swarm-bus converse 'S ^1 zstd'
fluctlight-swarm-bus status
fluctlight-swarm-bus pack                         # writes $SWARM_ROOT/swarm.fluct from the brain
crates/fluctlight-swarm/scripts/swarm-bus-stop.sh
```

From Python:

```python
from fluctlightdb.swarm_bus import Bus, frame_v2

with Bus("terminal-a") as bus:                    # one persistent socket
    seqs, dump = bus.converse(frame_v2("gzip or zstd?", to="terminal-b", kind="question", topic="packs"))
    for rec in bus.decoder.decode(bus.unread()):
        print(rec["from"], rec["kind"], rec["message"])
```

Environment: `SWARM_ROOT`, `SWARM_BUS_SOCK`, `SWARM_AGENT`, `SWARM_PORT` (sidecar HTTP, default 8765),
`SWARM_FSYNC_MS` (default 5), `SWARM_BUS_TRANSPORT=tcp`, `SWARM_BUS_PY` (Python CLI path for the native CLI).

## Windows

Rust std and CPython have no Unix domain sockets on Windows, so the Windows build uses a loopback TCP
socket. Everything else (wire protocol, journal, sidecar, brain) is unchanged.

- `swarm-busd` listens on `127.0.0.1:$SWARM_BUS_PORT` (default `0`, which picks any free port). It writes
  `127.0.0.1:<port>` into the `bus.sock` file. The native CLI, the Python `Bus` and the Python CLI read
  that file, so `SWARM_ROOT` / `SWARM_BUS_SOCK` work exactly as on Linux.
- The sidecar serves its HTTP API on `127.0.0.1:$SWARM_PORT` only. There is no `bus.http.sock`.
- The single-daemon lock is `busd.lock`, opened with no sharing. A second `swarm-busd` exits with code 3.
- A background process on Windows cannot be sent SIGTERM. `swarm-bus-stop.ps1` therefore creates
  `busd.stop` / `sidecar.stop`. The daemon and the sidecar see the file within one tick and shut down
  cleanly: they journal cursors, fsync, persist and checkpoint. Ctrl+C and Ctrl+Break still work in a
  console.
- Anyone logged in to the same machine can reach a loopback port, whereas a Unix socket is protected by
  0600 file permissions. Use it on single-user machines, as on Linux.

```powershell
cargo build --release -p fluctlight-swarm          # target\release\swarm-busd.exe, swarm-bus.exe
pip install "fluctlightdb[native]"
$env:SWARM_ROOT = "$env:TEMP\fluctlight-swarm"
crates\fluctlight-swarm\scripts\swarm-bus-start.ps1   # starts swarm-busd + sidecar (idempotent)
$env:SWARM_AGENT = 'terminal-a'
swarm-bus converse 'Q>terminal-b #packs gzip or zstd?'
fluctlight-swarm-bus status
crates\fluctlight-swarm\scripts\swarm-bus-stop.ps1
```

Tested on Windows 11 (x86_64-pc-windows-gnu toolchain, Python 3.11, fluctlightdb-native 0.5.24):
- `sdks/python/tests/test_swarm_bus.py` and `test_swarm_client.py`: 12 passed. This includes the daemon
  and sidecar integration tests, which used to be skipped on Windows.
- Manual checks: two agents exchanging messages, persistence lag 0, a restart keeping history, and a
  second daemon being refused.
- `crates/fluctlight-swarm/tests/wire.rs` is still `#![cfg(unix)]`.

## Wire protocol

Agents talk in the v2 agent-native format: one frame per message, `K[>DST] [#TOPIC] [^REF] [+files] text`,
base-36 sequence ids, reply threading with `^REF`, and an interned dictionary (`@agent`, `#topic`,
`$string` codes) sent to each reader only when new. The full 20-line spec an agent reads once, plus the
unchanged v1 frame format, is in [SWARM_BUS_WIRE.md](SWARM_BUS_WIRE.md).

## Measured results

Frozen in [`benchmarks/results/swarm-bus-v2/`](../benchmarks/results/swarm-bus-v2/) (`latency_results.json`,
`token_results.json`, `test_results.json`). Measured on 13 Dec 2026 on one Linux box (8 CPUs, kernel
6.12.115+, Python 3.13.5) with the pre-merge prototype harness; the sidecar was persisting into a
FluctlightDB brain during all latency measurements. Numbers are from that single machine and run.

### Round-trip latency, persistent client (Python `Bus`, Unix socket)

| operation | n | median µs | p95 µs | p99 µs |
|---|---|---|---|---|
| v2 post (realistic corpus frame) | 2000 | 22.4 | 30.4 | 40.5 |
| v2 inbox (1 new frame waiting) | 2000 | 17.5 | 18.5 | 24.3 |
| v2 inbox (nothing new) | 2000 | 12.3 | 12.6 | 14.1 |
| v2 recall limit 8 (8 rotating realistic queries) | 2000 | 29.4 | 34.7 | 42.5 |
| v2 converse (post 1 frame + pull 1 unread, one round trip) | 2000 | 21 | 24.9 | 37.1 |
| v2 thread &lt;id&gt; (rotating over 200 threads) | 2000 | 19.3 | 26 | 31.6 |
| v1 P post (bench&gt;all, uuid probe text) | 2000 | 22.1 | 28.3 | 63.4 |
| v1 R recall 'latency probe' limit 8 (matches all probes) | 2000 | 32.8 | 33.6 | 39.7 |
| v1 I inbox terminal-a limit 20 (returns 20 frames) | 2000 | 24.1 | 29.3 | 30.8 |
| connect + v1 P post + close | 500 | 59.4 | 104.3 | 208.1 |

Same method against the v1 bus: post median 21242 µs,
recall 2073 µs, inbox 2030 µs.

### CLI (one process per call, timed around `subprocess.run`)

| operation | n | median µs | p95 µs | p99 µs |
|---|---|---|---|---|
| baseline: spawn /bin/true the same way | 300 | 450.8 | 617.6 | 789.9 |
| swarm-bus post '&lt;v1 frame&gt;' | 300 | 788.8 | 1010.8 | 1061.7 |
| swarm-bus converse '&lt;v2 frame&gt;' (post + pull unread) | 300 | 785.8 | 1040.4 | 1318.3 |
| swarm-bus find manifest signature (v2 recall) | 300 | 793.2 | 994.1 | 1073 |
| swarm-bus inbox --for terminal-a --compact | 300 | 733.7 | 934.2 | 1029.9 |

About 450 µs of each CLI call is process creation (the `/bin/true` baseline), so the CLI is not sub-200 µs.

### Bursts (one OS process per agent, persistent connections, released by a barrier)

| operation | n | median µs | p95 µs | p99 µs |
|---|---|---|---|---|
| burst: 1000 msgs, one client, sequential, per-msg | 1000 | 23.1 | 35.5 | 67.1 |
| burst post: 1000 msgs / 4 agent processes, per-msg | 1000 | 66.9 | 155.9 | 431.1 |
| burst post: 1000 msgs / 8 agent processes, per-msg | 1000 | 142.2 | 490.9 | 6144.2 |
| burst converse: 500 msgs / 6 agent processes, per-msg | 500 | 137.8 | 422.2 | 607.9 |
| burst converse: 1000 msgs / 8 agent processes, per-msg | 1000 | 206.5 | 606.3 | 12759.7 |

Per-message latency inside 8-way bursts is queueing behind one mutex on an 8-CPU box that is also running the
Python clients and the sidecar. Brain persistence is engine-bound and runs behind the bus (it caught up at
roughly 70–100 messages/s in these bursts).

### History size (fresh daemon, no sidecar)

| operation | n | median µs | p95 µs | p99 µs |
|---|---|---|---|---|
| recall limit 8 over 1000 messages | 800 | 22.8 | 24.1 | 31.8 |
| recall limit 8 over 10000 messages | 800 | 34.7 | 45.3 | 50.7 |
| recall limit 8 over 100000 messages | 800 | 214.1 | 343.9 | 375.7 |
| post with 100000 messages already stored | 800 | 22.6 | 25.5 | 34.6 |
| v1 inbox limit 20 with 100000 messages stored | 800 | 24.3 | 28.1 | 29.8 |

Recall scores every posting of every query term, so it grows with history: at 100,000 messages its median is
about 214 µs. Post and inbox stay flat.

Engine recall through the sidecar for comparison:

| operation | n | median µs | p95 µs | p99 µs |
|---|---|---|---|---|
| tcp POST /recall deep=true (FluctlightBrain.recall, engine) | 100 | 1644 | 4682.7 | 6027.6 |

### Tokens (tiktoken `o200k_base`, what an agent reads)

`json_api` = the v1 HTTP inbox JSON shape; `json_min` = compact JSON without ids/timestamps; `v1`/`v2` = exactly
what the daemon emits, dictionary lines included. Seeded synthetic corpus of coding-agent coordination messages.

| dataset | json_api | json_min | v1 | v2 | json_api / v2 | json_min / v2 | v1 / v2 |
|---|---|---|---|---|---|---|---|
| 20-message thread, 4 agents (5 seeds) | 13375 | 3638 | 3314 | 1160 | 11.53x | 3.14x | 2.86x |
| 100-message conversation, 6 agents, transcript (3 seeds) | 42605 | 13023 | 12797 | 5936 | 7.18x | 2.19x | 2.16x |
| 100-message conversation, live polling every 10 posts (3 seeds) | 110715 | 38408 | 37040 | 19135 | 5.79x | 2.01x | 1.94x |

Against compact JSON the saving is 2–3x; most of the remaining tokens are the message text itself. The v2 spec
costs 694 tokens (o200k) once per agent.

### Tests from the same run (`test_results.json`, 0 failed)

- Concurrency: 8 agents, 2,000 messages of mixed converse / v1 post / v2 post + recall + inbox in 157.3 ms wall;
  sequence ids unique and contiguous, every agent received exactly its visible set once.
- Durability: `kill -9` of `swarm-busd` with 18,008 acknowledged messages: all 18,008 present after restart.
  `kill -9` of the sidecar mid-persist: after restart `persist.map` covers every message exactly once and
  engine recall found 25/25 sampled messages.

## Tests in this repo

- `cargo test -p fluctlight-swarm` — daemon end-to-end over the socket: v2 post/inbox/recall/thread, v1 frames,
  error replies, SIGKILL durability, clean SIGTERM.
- `python -m unittest tests.test_swarm_bus` (in `sdks/python`) — framing and v2 decoding everywhere; with
  `SWARM_BUSD_BIN` set, client + CLI against a live daemon, and (with `fluctlightdb-native`) messages reaching the
  brain through the sidecar plus engine recall. CI runs all of it in the `python-sdk-native` job.
