#!/bin/sh
# SPDX-License-Identifier: GPL-3.0-or-later
# The cache of decompressed segments: the writer's buffers stay as cache
# files, readers map them, fill the cache when a segment is missing, keep
# their own for stores written without one, follow the open segment, and
# the cache stays under its limit without losing anything not yet saved.
# tests/run-cache.sh [WORK]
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
B=${SVCD_BUILD:-$here/build}
svcd=$B/svcd
for t in index_writer live_writer map_threads; do
    cc ${SVCD_CFLAGS:-} -O1 -g -Wall -Wextra -pthread -I"$here/include" -o "$W/$t" "$here/tests/$t.c" \
       "$B/libsvcd.a" || exit 1
done
unset SVCD_INDEX SVCD_SEGMENT SVCD_INTERVAL SVCD_CACHE
export SVCD_CACHE_DIR=$W/shm
rm -rf "$W/shm" "$W"/*.svcd
pass=0; fail=0
check() { # name expected actual
    if [ "$2" = "$3" ]; then pass=$((pass+1)); else fail=$((fail+1)); echo "FAIL: $1: expected '$2', got '$3'"; fi
}
stats() { "$svcd" cache "$1" | sed -n 's/^segments *[0-9]*, [0-9]* bytes: \([0-9]*\) from the cache, \([0-9]*\) decompressed into it, \([0-9]*\) read into memory$/\1 \2 \3/p'; }
nraw() { find "$1" -name '*.raw' 2>/dev/null | wc -l; }
cdir() { cut -d' ' -f1 "$1/cache"; }

# The writer's buffers are the cache
"$W/index_writer" "$W/a.svcd" 5 || exit 1
check "store names its cache" yes "$([ -s "$W/a.svcd/cache" ] && echo yes)"
check "one cache file per segment" 5 "$(nraw "$(cdir "$W/a.svcd")")"
check "all mapped from the cache" "5 0 0" "$(stats "$W/a.svcd")"
check "svcd check still reads the store" 0 "$("$svcd" check "$W/a.svcd" >/dev/null 2>&1; echo $?)"

# A missing segment is decompressed into the cache, then mapped from it
rm -f "$(cdir "$W/a.svcd")/000001.raw" "$(cdir "$W/a.svcd")/000003.raw"
check "missing ones decompressed" "3 2 0" "$(stats "$W/a.svcd")"
check "then all from the cache" "5 0 0" "$(stats "$W/a.svcd")"

# A run of the same store again: the old files go, and are not taken
# for the new run's even if left behind
old=$(cdir "$W/a.svcd")
cp "$old/000004.raw" "$W/stale.raw"
"$W/index_writer" "$W/a.svcd" 3 || exit 1
check "rerun: only the new run's files" 3 "$(nraw "$(cdir "$W/a.svcd")")"
cp "$W/stale.raw" "$(cdir "$W/a.svcd")/000002.raw"
check "rerun: a stale file is decompressed over" "2 1 0" "$(stats "$W/a.svcd")"

# The writer's cache directory gone (a reboot, a clean-up of /dev/shm):
# readers make it again and keep the cache in it
rm -rf "$(cdir "$W/a.svcd")"
check "cache dir gone: decompressed into a new one" "0 3 0" "$(stats "$W/a.svcd")"
check "cache dir gone: then all from it" "3 0 0" "$(stats "$W/a.svcd")"
check "cache dir gone: it names the store" "$W/a.svcd" "$(cat "$(cdir "$W/a.svcd")/store" 2>/dev/null)"
check "cache dir gone: a rerun's files are its own" 2 "$("$W/index_writer" "$W/a.svcd" 2 && nraw "$(cdir "$W/a.svcd")")"

# Without a cache the store has none; readers keep their own
SVCD_CACHE=0 "$W/index_writer" "$W/b.svcd" 4 || exit 1
check "SVCD_CACHE=0: no cache file" no "$([ -e "$W/b.svcd/cache" ] && echo yes || echo no)"
check "SVCD_CACHE=0 reader: into memory" "0 0 4" "$(SVCD_CACHE=0 stats "$W/b.svcd")"
check "reader's own cache: filled" "0 4 0" "$(stats "$W/b.svcd")"
check "reader's own cache: used" "4 0 0" "$(stats "$W/b.svcd")"

# Threads of one reader filling the cache at once (Surfer's parallel
# replay): each segment is wanted by several threads together
SVCD_CACHE=0 "$W/index_writer" "$W/t.svcd" 12 || exit 1
mem=0
for r in 1 2 3 4 5; do
    rm -rf "$W/shm"
    "$W/map_threads" "$W/t.svcd" 16 > "$W/mt.out" 2>&1; rc=$?
    [ $rc = 0 ] || break
    [ "$(tail -1 "$W/mt.out" | cut -d' ' -f3)" = 0 ] || mem=$((mem+1))
done
check "threads filling the cache: same data, no crash" 0 "$rc"
[ $rc = 0 ] || cat "$W/mt.out"
check "threads filling the cache: none fell back to memory" 0 "$mem"
check "threads: then all from the cache" "192 0 0" "$("$W/map_threads" "$W/t.svcd" 16)"

# Following the open segment of a running writer
SVCD_INTERVAL=400ms "$W/live_writer" "$W/l.svcd" 1500 > /dev/null &
wp=$!
k=0; c1=""
while [ $k -lt 100 ] && [ -z "$c1" ]; do
    c1=$("$svcd" cache "$W/l.svcd" 2>/dev/null | sed -n 's/^open *segment [0-9]*, \([0-9]*\) bytes committed.*/\1/p')
    [ "${c1:-0}" -gt 0 ] 2>/dev/null || c1=""
    k=$((k+1)); sleep 0.02
done
sleep 0.1
c2=$("$svcd" cache "$W/l.svcd" 2>/dev/null | sed -n 's/^open *segment [0-9]*, \([0-9]*\) bytes committed.*/\1/p')
wait $wp
check "open segment seen while running" yes "$([ -n "$c1" ] && echo yes)"
check "open segment grows (or moved on)" yes "$([ -z "$c2" ] || [ "$c2" -gt 0 ] && echo yes)"
check "after close no open segment" "" "$("$svcd" cache "$W/l.svcd" | grep '^open')"
check "after close: no open buffer left" "$(wc -l < "$W/l.svcd/manifest")" "$(nraw "$(cdir "$W/l.svcd")")"

# The limit: 40k holds two or three of these segments; the cache stays
# near it, and a dead writer's open buffer goes too
rm -rf "$W/shm"
SVCD_CACHE=40k "$W/index_writer" "$W/c.svcd" 10 || exit 1
n=$(nraw "$W/shm")
check "limit: cache trimmed (got $n files)" yes "$([ "$n" -ge 1 ] && [ "$n" -le 4 ] && echo yes)"
check "limit: newest kept" yes "$([ -e "$(cdir "$W/c.svcd")/000009.raw" ] && echo yes)"
check "limit: the store is whole" 0 "$("$svcd" check "$W/c.svcd" >/dev/null 2>&1; echo $?)"
"$W/index_writer" "$W/d.svcd" 4 crash
dead=$(cdir "$W/d.svcd")/000002.raw
check "crash: open buffer left" yes "$([ -e "$dead" ] && echo yes)"
SVCD_CACHE=1k stats "$W/c.svcd" > /dev/null
check "crash: dead writer's buffer evicted" no "$([ -e "$dead" ] && echo yes || echo no)"

# A store that is gone takes its cache with it, at the next pass of
# anyone filling the cache; the cache of a store still there stays
rm -rf "$W/shm" "$W/g.svcd" "$W/h.svcd" "$W/j.svcd" "$W/k.svcd"
"$W/index_writer" "$W/g.svcd" 3 || exit 1
"$W/index_writer" "$W/h.svcd" 3 || exit 1
SVCD_CACHE=0 "$W/index_writer" "$W/j.svcd" 3 || exit 1
stats "$W/j.svcd" > /dev/null
gdir=$(cdir "$W/g.svcd"); hdir=$(cdir "$W/h.svcd")
jdir=$(dirname "$(grep -lx "$W/j.svcd" "$W"/shm/*/store)")
check "its cache names the store" "$W/g.svcd" "$(cat "$gdir/store")"
check "a reader's own cache names the store" yes "$([ -n "$jdir" ] && [ "$(nraw "$jdir")" -gt 0 ] && echo yes)"
rm -rf "$W/g.svcd" "$W/j.svcd"
"$W/index_writer" "$W/k.svcd" 2 || exit 1
check "store gone: its cache gone" no "$([ -e "$gdir" ] && echo yes || echo no)"
check "store gone: a reader's own cache gone" no "$([ -e "$jdir" ] && echo yes || echo no)"
check "store there: its cache kept" "$(wc -l < "$W/h.svcd/manifest")" "$(nraw "$hdir")"
check "store there: still all from the cache" "3 0 0" "$(stats "$W/h.svcd")"

echo "run-cache: $pass passed, $fail failed"
[ $fail = 0 ]
