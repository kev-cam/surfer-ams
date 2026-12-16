#!/bin/sh
# SPDX-License-Identifier: GPL-3.0-or-later
# Sealing on a wall-clock interval (SVCD_INTERVAL), so a viewer following a
# store sees a slow run grow: segments appear while the writer is running,
# and none are sealed early without the interval.
# tests/run-live.sh [WORK]
set -u
here=$(cd "$(dirname "$0")/.." && pwd)
if [ $# -ge 1 ]; then W=$1; own=; else W=$(mktemp -d); own=1; fi
# (a work directory of its own goes at the end when all passed, and is
# kept to look into when not)
tidy() {
    [ -n "$own" ] || return 0
    if [ "$1" = 0 ]; then rm -rf "${W:?}"; else echo "${0##*/}: work kept in $W" >&2; fi
}
trap 'tidy $?' EXIT
mkdir -p "$W"; W=$(cd "$W" && pwd)
export SVCD_CACHE_DIR=$W/shm
B=${SVCD_BUILD:-$here/build}
cc ${SVCD_CFLAGS:-} -O1 -g -Wall -Wextra -I"$here/include" -o "$W/live_writer" "$here/tests/live_writer.c" \
   "$B/libsvcd.a" || exit 1
unset SVCD_INDEX SVCD_SEGMENT SVCD_INTERVAL
pass=0; fail=0
check() { # name condition-result
    if [ "$2" = 0 ]; then pass=$((pass+1)); else fail=$((fail+1)); echo "FAIL: $1"; fi
}

# No interval: a 1 s run of tiny records is sealed once, at the end.  The
# store has an empty manifest from the start (viewers know it for one).
"$W/live_writer" "$W/none.svcd" 1000 > "$W/none.out" &
wp=$!
k=0; while [ ! -f "$W/none.svcd/schema" ] && [ $k -lt 50 ]; do k=$((k+1)); sleep 0.01; done
sleep 0.05  # (the manifest follows the schema)
early=$([ -f "$W/none.svcd/manifest" ] && [ ! -s "$W/none.svcd/manifest" ]; echo $?)
wait $wp
n=$(cat "$W/none.out")
check "no interval: an empty manifest while the first segment is open" $early
check "no interval: no seal during the run (got $n)" $([ "$n" = 0 ]; echo $?)
check "no interval: one segment" $([ "$(wc -l < "$W/none.svcd/manifest")" = 1 ]; echo $?)

# 200 ms: about five seals in a 1.2 s run, and segments on disk mid-run.
SVCD_INTERVAL=200ms "$W/live_writer" "$W/int.svcd" 1200 > "$W/int.out" &
wp=$!
mid=0; k=0
while [ $k -lt 80 ]; do   # up to 0.8 s for the first segment to land
    # (the manifest is there, empty, from the start)
    [ -s "$W/int.svcd/manifest" ] && { mid=$(wc -l < "$W/int.svcd/manifest"); break; }
    k=$((k+1)); sleep 0.01
done
wait $wp; rc=$?
check "interval: writer exit $rc" $rc
n=$(cat "$W/int.out")
check "interval: 4..6 seals during the run (got $n)" $([ "$n" -ge 4 ] && [ "$n" -le 6 ]; echo $?)
check "interval: a segment on disk while running (got $mid)" $([ "$mid" -ge 1 ]; echo $?)
lines=$(wc -l < "$W/int.svcd/manifest")
# (seals + 1, or seals if the last step happened to seal: nothing is left)
check "interval: manifest has seals + 1 lines (got $lines for $n seals)" $([ "$lines" = $((n+1)) ] || [ "$lines" = "$n" ]; echo $?)
check "interval: store reads back" $("$B/svcd" info "$W/int.svcd" >/dev/null 2>&1; echo $?)

# Seconds without a suffix
n=$(SVCD_INTERVAL=0.25 "$W/live_writer" "$W/sec.svcd" 1000)
check "SVCD_INTERVAL=0.25: 3..4 seals (got $n)" $([ "$n" -ge 3 ] && [ "$n" -le 4 ]; echo $?)

echo "run-live: $pass passed, $fail failed"
[ $fail = 0 ]
