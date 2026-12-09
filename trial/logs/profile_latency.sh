#!/usr/bin/env bash
# CPU-profile the recall loop only (not ingest) for one dataset:size.
# Usage: trial/logs/profile_latency.sh <dataset> <size> <out_dir> [extra bench args...]
# Needs: perf, the native extension built --release (debuginfo helps symbol names),
#        FLUCTLIGHT_STAGE_TIMERS unset (so timers add no overhead).
set -euo pipefail
DS="$1"; N="$2"; OUT="$3"; shift 3
PERF="${PERF:-perf}"
PY="${PY:-python3}"
HERE="$(cd "$(dirname "$0")" && pwd)"
mkdir -p "$OUT"
FLAG="$(mktemp -u /tmp/fl_prof_ready.XXXXXX)"
unset FLUCTLIGHT_STAGE_TIMERS
BENCH_WAIT_FOR_PROFILER="$FLAG" BENCH_REPEAT_ROUNDS="${BENCH_REPEAT_ROUNDS:-3}" \
  "$PY" -I "$HERE/bench_latency.py" --one "$DS:$N" --out "$OUT/bench_${DS}_${N}.json" "$@" &
BENCH=$!
# Wait for the recall loop to be ready, but stop if the bench exits first (e.g. the size
# is larger than the dataset, so run_one returns "unavailable") or after a timeout.
WAIT_S="${PROFILE_READY_TIMEOUT_S:-3600}"
waited=0
while [ ! -s "$FLAG" ]; do
  if ! kill -0 "$BENCH" 2>/dev/null; then
    rc=0; wait "$BENCH" || rc=$?
    echo "bench exited before the recall loop (rc=$rc); see $OUT/bench_${DS}_${N}.json" >&2
    exit "${rc/#0/1}"
  fi
  if [ "$waited" -ge $((WAIT_S * 2)) ]; then
    echo "timed out after ${WAIT_S}s waiting for the recall loop" >&2
    kill "$BENCH" 2>/dev/null || true
    rm -f "$FLAG"
    exit 1
  fi
  sleep 0.5; waited=$((waited + 1))
done
PID="$(cat "$FLAG")"
"$PERF" record -F 1999 -p "$PID" -o "$OUT/perf_${DS}_${N}.data" &
PERFPID=$!
sleep 1
rm -f "$FLAG"          # release the recall loop
wait "$BENCH"
kill -INT "$PERFPID" 2>/dev/null || true
wait "$PERFPID" || true
"$PERF" report -i "$OUT/perf_${DS}_${N}.data" --no-children --sort symbol --stdio 2>/dev/null \
  | grep -v '^#' | grep -v '^$' | head -40 > "$OUT/perf_${DS}_${N}_top.txt"
cat "$OUT/perf_${DS}_${N}_top.txt" | head -15
