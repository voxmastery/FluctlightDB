#!/bin/sh
# (Re)start Swarm Bus v2: the Rust hot-path daemon (bus.sock) + the Python persistence sidecar
# (FluctlightDB brain + HTTP compatibility API). Idempotent: starts whichever half is down.
#
#   SWARM_ROOT     bus directory (default: ${TMPDIR:-/tmp}/fluctlight-swarm); must be owned by you,
#                  and is made private (0700)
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
umask 077
if [ -L "$ROOT" ]; then echo "refusing to use $ROOT: it is a symlink" >&2; exit 1; fi
mkdir -p "$ROOT" || exit 1
if [ ! -O "$ROOT" ]; then echo "refusing to use $ROOT: not owned by $(id -un)" >&2; exit 1; fi
chmod 700 "$ROOT" && cd "$ROOT" || exit 1
# a pid file only counts if it names a live process of ours running the expected program
ours() { [ -f "$1" ] && [ ! -L "$1" ] && pid=$(cat "$1") && kill -0 "$pid" 2>/dev/null && ps -o args= -p "$pid" 2>/dev/null | grep -q -- "$2"; }
if ours daemon.pid swarm-busd; then echo "swarm-busd already running pid $(cat daemon.pid)"; else
  rm -f daemon.pid
  nohup "$BUSD" >> "$ROOT/daemon.log" 2>&1 &
  pid=$!; echo "$pid" > daemon.pid
  i=0; while [ ! -S bus.sock ] && kill -0 "$pid" 2>/dev/null && [ $i -lt 100 ]; do sleep 0.05; i=$((i+1)); done
  if ! kill -0 "$pid" 2>/dev/null || [ ! -S bus.sock ]; then
    rm -f daemon.pid; echo "swarm-busd failed to start; see $ROOT/daemon.log" >&2; exit 1
  fi
  echo "started swarm-busd pid $pid"
fi
if [ "${SWARM_NO_SIDECAR:-0}" = "1" ]; then exit 0; fi
if ours sidecar.pid fluctlightdb.swarm_bus.sidecar; then echo "sidecar already running pid $(cat sidecar.pid)"; else
  rm -f sidecar.pid
  nohup "$PY" -m fluctlightdb.swarm_bus.sidecar >> "$ROOT/sidecar.log" 2>&1 &
  pid=$!; echo "$pid" > sidecar.pid
  i=0; while [ ! -S bus.http.sock ] && kill -0 "$pid" 2>/dev/null && [ $i -lt 300 ]; do sleep 0.1; i=$((i+1)); done
  if ! kill -0 "$pid" 2>/dev/null || [ ! -S bus.http.sock ]; then
    rm -f sidecar.pid; echo "sidecar failed to start; see $ROOT/sidecar.log" >&2; exit 1
  fi
  echo "started sidecar pid $pid"
fi
