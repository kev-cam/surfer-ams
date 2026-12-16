#!/bin/sh
# SPDX-License-Identifier: GPL-3.0-or-later
# The index against a private Valkey (or Redis) on a unix socket:
# registration, segments announced by the savers, find, set, --failed,
# reindex giving back what the writers announced, a writer that died,
# a writer with no index, and nvc scopes.
# tests/run-index.sh [WORK]   (server: $VALKEY_SERVER, valkey-server or
# redis-server on PATH, or ~/.local/valkey-*/usr/bin)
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
svcd=$B/svcd
srv=${VALKEY_SERVER:-}
for c in valkey-server redis-server $HOME/.local/valkey-*/usr/bin/valkey-server; do
    [ -n "$srv" ] && break
    command -v "$c" >/dev/null 2>&1 && srv=$(command -v "$c")
done
[ -n "$srv" ] || { echo "run-index: no valkey-server or redis-server; skipped"; exit 0; }
cli=$(dirname "$srv")/valkey-cli; [ -x "$cli" ] || cli=$(dirname "$srv")/redis-cli

cc ${SVCD_CFLAGS:-} -O1 -g -Wall -Wextra -I"$here/include" -o "$W/index_writer" "$here/tests/index_writer.c" \
   "$B/libsvcd.a" || exit 1
sock=$W/index.sock
rm -f "$sock"
"$srv" --port 0 --unixsocket "$sock" --save '' --appendonly no --dir "$W" \
       --logfile "$W/server.log" &
spid=$!
trap 'st=$?; kill $spid 2>/dev/null; wait $spid 2>/dev/null; tidy $st' EXIT
n=0; while [ ! -S "$sock" ] && [ $n -lt 100 ]; do n=$((n+1)); "$cli" -s "$sock" ping >/dev/null 2>&1 || :; done
"$cli" -s "$sock" ping >/dev/null || { echo "run-index: server did not start"; exit 1; }
export SVCD_INDEX=unix:$sock
q() { "$cli" -s "$sock" "$@"; }

pass=0; fail=0
ok() { pass=$((pass+1)); }
bad() { fail=$((fail+1)); echo "FAIL: $*"; }
check() { # name expected actual
    if [ "$2" = "$3" ]; then ok; else bad "$1: expected '$2', got '$3'"; fi
}

# One slice, five segments
SVCD_RUN=t/one "$W/index_writer" "$W/one.svcd" 5 || bad "writer one"
check "one: segments" 5 "$(q zcard wdb:seg:t/one:0)"
check "one: state" done "$(q hget wdb:slice:t/one:0 state)"
check "one: path" "$W/one.svcd" "$(q hget wdb:slice:t/one:0 path)"
check "one: dialect" test "$(q hget wdb:slice:t/one:0 dialect)"
check "one: events" 7 "$(q xlen wdb:events:t/one)"
check "one: ident" "run       t/one, slice 0 (done, pid $(sed -n 's/^pid //p' "$W/one.svcd/ident") on $(hostname))" \
      "$("$svcd" info "$W/one.svcd" | grep '^run ')"
check "one: at 250" "slice 0: $W/one.svcd/000002.seg  (segment 2, 200 .. 299)" "$("$svcd" find t/one 250)"
check "one: at 0" "slice 0: $W/one.svcd/000000.seg  (segment 0, 0 .. 99)" "$("$svcd" find t/one 0)"
"$svcd" find t/one 9999 >/dev/null && bad "one: past the end found something" || ok

# Two slices of one run, and a run named from SVCD_RUN_PREFIX
SVCD_RUN=t/two SVCD_SLICE=a "$W/index_writer" "$W/two-a.svcd" 3 || bad "writer two a"
SVCD_RUN=t/two SVCD_SLICE=b "$W/index_writer" "$W/two-b.svcd" 4 || bad "writer two b"
check "two: slices" "a b" "$(q smembers wdb:run:t/two:slices | sort | tr '\n' ' ' | sed 's/ $//')"
SVCD_RUN_PREFIX=t/pre "$W/index_writer" "$W/three.svcd" 1 || bad "writer prefix"
check "prefix: run" 1 "$(q exists wdb:run:t/pre/three)"
# reached: the least of the slices' ends
check "two: reached" "299" "$("$svcd" find | awk '$1=="t/two" {print $6}')"

# A writer that dies: running in its ident, dead after reindex
SVCD_RUN=t/crash "$W/index_writer" "$W/crash.svcd" 5 crash
check "crash: state while writing" running "$(q hget wdb:slice:t/crash:0 state)"
check "crash: segments" 2 "$(q zcard wdb:seg:t/crash:0)"

# Results: set, then --failed shows how to open the waves at the failure
"$svcd" set t/one result=fail fail_time=250ns 'message=assertion failed: boom' || bad "set"
"$svcd" set t/nowaves result=error message=crashed || bad "set no waves"
"$svcd" set t/two result=pass || bad "set pass"
"$svcd" find --failed t/ > "$W/failed.txt"
grep -q "^    surfer '$W/one.svcd' -C 'cursor_set 250ns'\$" "$W/failed.txt" && ok || bad "failed: surfer hint for t/one"
grep -q '^t/nowaves  error  (no waves)$' "$W/failed.txt" && ok || bad "failed: t/nowaves"
grep -q '^t/two' "$W/failed.txt" && bad "failed: lists a pass" || ok

# Reindex gives back what the writers announced (heartbeats aside; the
# results set above live only in the index, so they are set again)
view() { "$svcd" find | tr -s ' '; for r in t/one t/two t/pre/three t/crash; do "$svcd" find $r | grep -v heartbeat; done; }
q hdel wdb:run:t/one result fail_time message >/dev/null; q hdel wdb:run:t/two result >/dev/null
q del wdb:run:t/nowaves >/dev/null; q zrem wdb:runs t/nowaves >/dev/null
view | sed 's/^\(slice t\/crash.*\|.*\)$/\1/' | grep -v '^command\|^cwd\|^host' > "$W/before.txt"
"$svcd" reindex --clear "$W" > "$W/reindex.txt" || bad "reindex"
check "reindex: count" "reindexed 5 stores" "$(cat "$W/reindex.txt")"
check "crash: state after reindex" dead "$(q hget wdb:slice:t/crash:0 state)"
view | grep -v '^command\|^cwd\|^host' | sed 's/^\(.*\)dead\(.*\)$/\1running\2/' > "$W/after.txt"
diff "$W/before.txt" "$W/after.txt" > "$W/reindex.diff" && ok || { bad "reindex differs:"; cat "$W/reindex.diff"; }
check "reindex: events dropped" 0 "$(q exists wdb:events:t/one)"

# A store moved: reindex points at its new place
mv "$W/three.svcd" "$W/moved.svcd"
"$svcd" reindex "$W/moved.svcd" >/dev/null
check "moved: path" "$W/moved.svcd" "$(q hget wdb:slice:t/pre/three:0 path)"

# No index: the writer warns once and the store is whole
SVCD_INDEX=unix:$W/nothing.sock SVCD_RUN=t/noix "$W/index_writer" "$W/noix.svcd" 4 2> "$W/noix.err" \
    || bad "writer without index"
check "noix: warnings" 1 "$(grep -c 'going on without the index' "$W/noix.err")"
"$svcd" check "$W/noix.svcd" >/dev/null && ok || bad "noix: check"
check "noix: not indexed" 0 "$(q exists wdb:run:t/noix)"

# nvc scopes, from the store's VCD header
"$svcd" reindex "$here/rust/tests/data/types.svcd" >/dev/null
check "nvc: scope" "t1" "$(q hkeys wdb:scope:types)"
check "nvc: scope slice" "0" "$(q hget wdb:scope:types t1)"

# svcd diff --record: where two runs part, on a run of the index
if [ -x "$B/diff_gen" ]; then
    rm -rf "${W:?}/dbase" "${W:?}/djump"
    "$B/diff_gen" "$W/dbase" base >/dev/null && "$B/diff_gen" "$W/djump" jump >/dev/null
    "$svcd" diff "$W/dbase" "$W/djump" -q --record t/diff; check "diff --record: exit" 1 "$?"
    check "diff --record: time" 700ns "$(q hget wdb:run:t/diff diverge_time)"
    check "diff --record: signal" top.v "$(q hget wdb:run:t/diff diverge_signal)"
    "$svcd" diff "$W/dbase" "$W/dbase" -q --record t/diff; check "diff --record, no difference: exit" 0 "$?"
    check "diff --record, no difference" none "$(q hget wdb:run:t/diff diverge_time)"
fi

echo "run-index: $pass passed, $fail failed"
[ $fail -eq 0 ]
