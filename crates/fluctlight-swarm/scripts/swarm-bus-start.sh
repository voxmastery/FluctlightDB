#!/bin/sh
# (Re)start Swarm Bus v2: the Rust hot-path daemon (bus.sock) + the Python persistence sidecar
# (FluctlightDB brain + HTTP compatibility API). Idempotent: starts whichever half is down.
#
#   SWARM_ROOT     bus directory (default: ${TMPDIR:-/tmp}/fluctlight-swarm)
#   SWARM_BUSD     swarm-busd binary (default: swarm-busd on PATH, then the workspace target/release)
#   SWARM_PYTHON   Python with fluctlightdb[native] installed (default: python3)
#   SWARM_NO_SIDECAR=1  start only the daemon
HERE=$(cd "$(dirname "$0")" && pwd)
ROOT=${SWARM_ROOT:-${TMPDIR:-/tmp}/fluctlight-swarm}
ROOT=${ROOT%/}
PY=${SWARM_PYTHON:-python3}
BUSD=${SWARM_BUSD:-$(command -v swarm-busd 2>/dev/null)}
if [ -z "$BUSD" ] && [ -x "$HERE/../../../target/release/swarm-busd" ]; then BUSD="$HERE/../../../target/release/swarm-busd"; fi
if [ -z "$BUSD" ]; then echo "swarm-busd not found: cargo build --release -p fluctlight-swarm, or set SWARM_BUSD" >&2; exit 1; fi
export SWARM_ROOT="$ROOT"
mkdir -p "$ROOT" && cd "$ROOT" || exit 1
alive() { [ -f "$1" ] && kill -0 "$(cat "$1")" 2>/dev/null; }
if alive daemon.pid; then echo "swarm-busd already running pid $(cat daemon.pid)"; else
  nohup "$BUSD" >> "$ROOT/daemon.log" 2>&1 &
  echo $! > daemon.pid
  i=0; while [ ! -S bus.sock ] && [ $i -lt 100 ]; do sleep 0.05; i=$((i+1)); done
  echo "started swarm-busd pid $(cat daemon.pid)"
fi
if [ "${SWARM_NO_SIDECAR:-0}" = "1" ]; then exit 0; fi
if alive sidecar.pid; then echo "sidecar already running pid $(cat sidecar.pid)"; else
  nohup "$PY" -m fluctlightdb.swarm_bus.sidecar >> "$ROOT/sidecar.log" 2>&1 &
  echo $! > sidecar.pid
  i=0; while [ ! -S bus.http.sock ] && [ $i -lt 100 ]; do sleep 0.1; i=$((i+1)); done
  echo "started sidecar pid $(cat sidecar.pid)"
fi
