#!/bin/sh
# Stop Swarm Bus v2: the sidecar first (so it checkpoints the brain), then the hot-path daemon.
ROOT=${SWARM_ROOT:-${TMPDIR:-/tmp}/fluctlight-swarm}
cd "${ROOT%/}" || exit 1
for f in sidecar.pid daemon.pid; do
  if [ -f "$f" ] && kill -0 "$(cat "$f")" 2>/dev/null; then
    pid=$(cat "$f"); kill "$pid"; i=0
    while kill -0 "$pid" 2>/dev/null && [ $i -lt 100 ]; do sleep 0.1; i=$((i+1)); done
    echo "stopped $f pid $pid"
  fi
  rm -f "$f"
done
