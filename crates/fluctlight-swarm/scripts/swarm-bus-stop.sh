#!/bin/sh
# Stop Swarm Bus v2: the sidecar first (so it checkpoints the brain), then the hot-path daemon.
ROOT=${SWARM_ROOT:-${TMPDIR:-/tmp}/fluctlight-swarm}
ROOT=${ROOT%/}
[ -d "$ROOT" ] || exit 0
umask 077
if [ -L "$ROOT" ]; then echo "refusing to use $ROOT: it is a symlink" >&2; exit 1; fi
mkdir -p "$ROOT" || exit 1
if [ ! -O "$ROOT" ]; then echo "refusing to use $ROOT: not owned by $(id -un)" >&2; exit 1; fi
chmod 700 "$ROOT" && cd "$ROOT" || exit 1
# a pid file only counts if it names a live process of ours running the expected program
ours() { [ -f "$1" ] && [ ! -L "$1" ] && pid=$(cat "$1") && kill -0 "$pid" 2>/dev/null && ps -o args= -p "$pid" 2>/dev/null | grep -q -- "$2"; }
for spec in "sidecar.pid fluctlightdb.swarm_bus.sidecar" "daemon.pid swarm-busd"; do
  set -- $spec
  if ours "$1" "$2"; then
    kill "$pid"; i=0
    while kill -0 "$pid" 2>/dev/null && [ $i -lt 100 ]; do sleep 0.1; i=$((i+1)); done
    echo "stopped $1 pid $pid"
  fi
  rm -f "$1"
done
