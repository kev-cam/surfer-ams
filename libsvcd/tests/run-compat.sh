#!/bin/sh
# SPDX-License-Identifier: GPL-3.0-or-later
# Formats 1 and 2 side by side.  Stores written so far (format 1) must stay
# readable, a format 1 program must refuse a format 2 store cleanly, and
# the two must not harm each other on one host: a format 1 process leaves a
# running format 2 writer's open segment in the cache, and drives it
# through the control channel (whose page did not change).
#
# Format 2 stores are written here with r1 records (tests/ctl_writer.c)
# and with r2 records (tests/ams_gen.c).
#
# The format 1 side is the library, `svcd` and tests/ctl_writer.c of commit
# $SVCD_V1_COMMIT (default 39c22d3c, the last format 1 tree), built here
# from git into the work dir.  Without it: "run-compat: skipped (no v1
# source)", exit 0.
# tests/run-compat.sh [WORK]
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
v1commit=${SVCD_V1_COMMIT:-39c22d3c}
unset SVCD_INDEX SVCD_SEGMENT SVCD_INTERVAL SVCD_CACHE SVCD_CTL SVCD_PAUSE SVCD_RECORD SVCD_DEFER SVCD_ZSTD
export SVCD_CACHE_DIR=$W/shm
rm -rf "${W:?}/shm" "${W:?}/v1" "${W:?}"/*.svcd "${W:?}"/*.out "${W:?}"/*.err "${W:?}"/*.vcd

# The format 1 tree
mkdir -p "$W/v1"
git -C "$here/.." archive "$v1commit" libsvcd 2>/dev/null | tar -x -C "$W/v1" 2>/dev/null
V=$W/v1/libsvcd
if [ ! -f "$V/src/svcd_writer.c" ] || [ ! -f "$V/tests/ctl_writer.c" ]; then
    echo "run-compat: skipped (no v1 source)"
    exit 0
fi
if grep -q 'define SVCD_FORMAT_VERSION 1$' "$V/include/svcd.h"; then :; else
    echo "run-compat: $v1commit is not a format 1 tree" >&2; exit 1
fi
v1src=$(ls "$V"/src/svcd_*.c | grep -v svcd_all.c)
( cd "$V" && mkdir -p build && for f in $v1src; do
      cc -O1 -g -fPIC -Iinclude -Isrc -c -o "build/$(basename "$f" .c).o" "$f" || exit 1
  done && ar rcs build/libsvcd.a build/*.o \
  && cc -O1 -g -Iinclude -Isrc -o build/svcd tools/svcd.c build/libsvcd.a \
  && cc -O1 -g -pthread -Iinclude -o build/ctl_writer tests/ctl_writer.c build/libsvcd.a ) \
    || { echo "run-compat: cannot build the v1 tree" >&2; exit 1; }
svcd1=$V/build/svcd
cw1=$V/build/ctl_writer
# The format 2 side: this tree's library and helpers
cc ${SVCD_CFLAGS:-} -O1 -g -Wall -Wextra -pthread -I"$here/include" -o "$W/ctl_writer" "$here/tests/ctl_writer.c" \
   "$B/libsvcd.a" || exit 1
cc ${SVCD_CFLAGS:-} -O1 -g -Wall -Wextra -I"$here/include" -o "$W/nvc_parts" "$here/tests/nvc_parts.c" \
   "$B/libsvcd.a" || exit 1
cc ${SVCD_CFLAGS:-} -O1 -g -Wall -Wextra -I"$here/include" -o "$W/store2" "$here/tests/store2.c" \
   "$B/libsvcd.a" || exit 1
cc ${SVCD_CFLAGS:-} -O1 -g -Wall -Wextra -ffp-contract=off -I"$here/include" -o "$W/ams_gen" "$here/tests/ams_gen.c" \
   "$B/libsvcd.a" || exit 1
cw2=$W/ctl_writer
gen2=$W/ams_gen

pids=""
trap 'st=$?; for p in $pids; do kill -9 $p 2>/dev/null; done; tidy $st' EXIT
trap 'exit 130' INT; trap 'exit 143' TERM; trap 'exit 129' HUP
pass=0; fail=0
check() { # name condition-result
    if [ "$2" = 0 ]; then pass=$((pass+1)); echo "pass: $1"; else fail=$((fail+1)); echo "fail: $1"; fi
}
eq() { [ "$1" = "$2" ]; echo $?; }
wait_ctl() {
    k=0; while [ ! -f "$1/ctl" ] && [ $k -lt 250 ]; do k=$((k+1)); sleep 0.02; done
    [ -f "$1/ctl" ]
}
wait_w() {
    k=0; while kill -0 "$1" 2>/dev/null && [ $k -lt 1500 ]; do k=$((k+1)); sleep 0.02; done
    kill -9 "$1" 2>/dev/null
    wait "$1"
}
sv() { timeout 30 "$svcd" "$@"; }
sv1() { timeout 30 "$svcd1" "$@"; }
raw() { "$svcd" status "$1" --raw 2>/dev/null | tr ' ' '\n' | sed -n "s/^$2=//p"; }
raw1() { "$svcd1" status "$1" --raw 2>/dev/null | tr ' ' '\n' | sed -n "s/^$2=//p"; }
# The cache directory a store names (its writer kept one), the cache files
# (SEQ.raw) in it, and: forget them, so that the next reader decompresses
# the segments again
rawdir() { sed 's/ [0-9a-f]*$//' "$1/cache" 2>/dev/null; }
raws() { ls "$(rawdir "$1")" 2>/dev/null | grep -c '\.raw$'; }
drop_raws() { d=$(rawdir "$1"); [ -n "$d" ] && for f in "$d"/*.raw; do rm -f "$f"; done; }
# The byte at offset OFF of FILE, in decimal
byte() { od -An -tu1 -j "$2" -N 1 "$1" | tr -d ' '; }
# What `svcd cache` says of where the segments came from
from() { sed -n 's/^segments .*: \(.*\)$/\1/p'; }

check "0: the two programs: $("$svcd1" version) / $("$svcd" version)" \
    $([ "$("$svcd1" version)" = "svcd (Super-VCD) format 1" ] \
      && [ "$("$svcd" version)" = "svcd (Super-VCD) format 2 (reads 1-2; nvc records r1-r2)" ]; echo $?)

# 1. A sealed format 1 store, read by format 2
A=$W/v1a.svcd
SVCD_CTL=0 "$cw1" "$A" 60 --seal-every 7 > "$A.out" 2> "$A.err"; rc=$?
check "1: the v1 writer (exit $rc, $(tail -1 "$A.out"))" $(eq "$rc" 0)
check "1: it wrote format 1 (schema magic SVCDSCH1, version 1; segment version 1)" \
    $(eq "$(head -c 8 "$A/schema") $(byte "$A/schema" 8) $(byte "$A/000000.seg" 8)" "SVCDSCH1 1 1")
nseg=$(ls "$A" | grep -c '\.seg$')
"$svcd1" export-vcd "$A" -o "$W/v1a.v1.vcd" 2> "$W/v1a.v1.err"; rc1=$?
sv check "$A" > "$W/v1a.check" 2>&1; rc=$?
check "1: v2 svcd check ($(cat "$W/v1a.check"))" $(eq "$rc" 0)
sv export-vcd "$A" -o "$W/v1a.v2.vcd" 2> "$W/v1a.v2.err"; rc=$?
check "1: v2 export-vcd equals v1's (exits $rc1 $rc, $(wc -l < "$W/v1a.v1.vcd") lines)" \
    $([ "$rc1 $rc" = "0 0" ] && [ -s "$W/v1a.v1.vcd" ] && cmp -s "$W/v1a.v1.vcd" "$W/v1a.v2.vcd"; echo $?)
sv info "$A" > "$W/v1a.info" 2>&1
check "1: v2 info says format 1, records r1" $(grep -qx 'format    1, records r1' "$W/v1a.info"; echo $?)
check "1: ... and no store unit (format 1 has none)" $(grep -q '^unit' "$W/v1a.info"; [ $? = 1 ]; echo $?)
check "1: ... and the same segments, times and changes as v1's info" \
    $(eq "$("$svcd1" info "$A" | grep -E '^(segments|time|raw|changes)')" "$(grep -E '^(segments|time|raw|changes)' "$W/v1a.info")")
"$W/nvc_parts" "$A" > "$W/v1a.parts" 2>&1; rc=$?
check "1: v2 segment-wise replay is the same as whole (exit $rc)" $(eq "$rc" 0)
# The cache both keep: v2 decompresses into it, v1 then maps v2's files;
# and the other way round
drop_raws "$A"
c2=$(sv cache "$A" | from)
c1=$(sv1 cache "$A" | from)
check "1: v2 fills the cache, v1 maps those files ($c2 / $c1)" \
    $(echo "$c2" | grep -q "^0 from the cache, $nseg decompressed" && echo "$c1" | grep -q "^$nseg from the cache, 0 decompressed"; echo $?)
"$svcd1" export-vcd "$A" -o "$W/v1a.v1b.vcd" 2>/dev/null
check "1: ... and v1 exports the same from them" $(cmp -s "$W/v1a.v1.vcd" "$W/v1a.v1b.vcd"; echo $?)
# (a format 1 segment's reserved words are zero, which as a time base would
# read as 1 s ticks: the file v2 makes says "none", INT32_MIN at 88)
check "1: v2's cache file of a format 1 segment says it has no time base" \
    $(eq "$(od -An -tx1 -j 88 -N 4 "$(rawdir "$A")/000000.raw" | tr -d ' ')" "00000080")
drop_raws "$A"
c1=$(sv1 cache "$A" | from)
c2=$(sv cache "$A" | from)
sv export-vcd "$A" -o "$W/v1a.v2b.vcd" 2>/dev/null
check "1: v1 fills the cache, v2 maps those files and exports the same ($c1 / $c2)" \
    $(echo "$c1" | grep -q "^0 from the cache, $nseg decompressed" && echo "$c2" | grep -q "^$nseg from the cache, 0 decompressed" \
      && cmp -s "$W/v1a.v1.vcd" "$W/v1a.v2b.vcd"; echo $?)

# 2. The committed format 1 fixtures (written by nvc and by the v1 tests)
for f in types types-seg select; do
    F=$here/rust/tests/data/$f.svcd
    [ -d "$F" ] || { check "2: fixture $f.svcd is there" 1; continue; }
    "$svcd1" export-vcd "$F" -o "$W/fx-$f.v1.vcd" 2>/dev/null; rc1=$?
    sv export-vcd "$F" -o "$W/fx-$f.v2.vcd" 2>/dev/null; rc=$?
    check "2: $f.svcd: v2 export-vcd equals v1's (exits $rc1 $rc)" \
        $([ "$rc1 $rc" = "0 0" ] && [ -s "$W/fx-$f.v1.vcd" ] && cmp -s "$W/fx-$f.v1.vcd" "$W/fx-$f.v2.vcd"; echo $?)
    check "2: $f.svcd: v2 check, and info says format 1, records r1" \
        $(sv check "$F" > /dev/null 2>&1 && sv info "$F" 2>/dev/null | grep -qx 'format    1, records r1'; echo $?)
done

# 3. A running format 1 writer, followed and driven by format 2
L=$W/v1live.svcd
SVCD_PAUSE=start "$cw1" "$L" 60 --seal-every 7 > "$L.out" 2> "$L.err" &
wp=$!; pids="$pids $wp"
wait_ctl "$L"
sv wait "$L" --paused --timeout 5 > /dev/null
sv step "$L" 10 > "$W/v1live.step" 2>&1; rc=$?
check "3: v2 svcd step 10 on the v1 writer: paused at t=100 (exit $rc)" \
    $(eq "$rc $(raw "$L" state) $(raw "$L" t)" "0 paused 100")
sv status "$L" > "$W/v1live.status" 2>&1; rc=$?
check "3: v2 svcd status (exit $rc: $(head -1 "$W/v1live.status"))" \
    $([ $rc = 0 ] && grep -q '^paused at 100 ns' "$W/v1live.status"; echo $?)
sv cache "$L" > "$W/v1live.cache" 2>&1
check "3: v2 svcd cache shows the v1 writer's open segment ($(grep '^open' "$W/v1live.cache"))" \
    $(grep -q '^open      segment 1, [1-9][0-9]* bytes committed through t 100 (open)$' "$W/v1live.cache"; echo $?)
check "3: the v1 writer's open cache file is version 1, and v2 gives its segment no time base ($("$W/store2" open "$L"))" \
    $(eq "$(byte "$(rawdir "$L")/000001.raw" 8) $("$W/store2" open "$L")" "1 open 1 committed 120 base none")
sv info "$L" > "$W/v1live.info" 2>&1
check "3: v2 info of the live store: format 1, records r1, 1 segment" \
    $(grep -qx 'format    1, records r1' "$W/v1live.info" && grep -qx 'segments  1' "$W/v1live.info"; echo $?)
"$W/nvc_parts" "$L" -v > "$W/v1live.parts" 2>&1; rc=$?
check "3: v2 nvc_parts on the live store: exit $rc, the open segment's steps are in it (through $(grep '^T' "$W/v1live.parts" | tail -1))" \
    $([ $rc = 0 ] && [ "$(grep '^T' "$W/v1live.parts" | tail -1)" = "T 100" ]; echo $?)
# A v2 reader made to evict (a 1-byte limit, and another store's segments
# to decompress) takes the saved segment's cache file and leaves the v1
# writer's open one
n0=$(raws "$L")
drop_raws "$A"
SVCD_CACHE=1 "$svcd" cache "$A" > "$W/v1live.evict" 2>&1
d=$(rawdir "$L")
left=$(ls "$d" | grep '\.raw$' | tr '\n' ' ')
check "3: a v2 eviction leaves the v1 writer's open segment ($n0 cache files, then: $left; the writer alive)" \
    $([ "$n0" = 2 ] && [ "$left" = "000001.raw " ] && kill -0 $wp 2>/dev/null \
      && sv cache "$L" | grep -q '^open      segment 1,.*(open)$'; echo $?)
sv run "$L" > /dev/null 2>&1
wait_w $wp; rc=$?
check "3: the v1 writer finishes after v2 svcd run (exit $rc, $(tail -1 "$L.out"))" $(eq "$rc" 0)
sv export-vcd "$L" -o "$W/v1live.vcd" 2>/dev/null
check "3: its export equals the sealed store's" $(cmp -s "$W/v1a.v1.vcd" "$W/v1live.vcd"; echo $?)
check "3: v2 svcd check" $(sv check "$L" > /dev/null 2>&1; echo $?)

# 4. A format 2 store (r1 records), and the format 1 program
T=$W/v2a.svcd
SVCD_CTL=0 "$cw2" "$T" 60 --seal-every 7 > "$T.out" 2> "$T.err"; rc=$?
check "4: the v2 writer (exit $rc, $(tail -1 "$T.out"))" $(eq "$rc" 0)
check "4: it wrote format 2 (schema magic SVCDSCH2, version 2, head 48; segment version 2)" \
    $(eq "$(head -c 8 "$T/schema") $(byte "$T/schema" 8) $(byte "$T/schema" 32) $(byte "$T/000000.seg" 8)" "SVCDSCH2 2 48 2")
sv info "$T" > "$W/v2a.info" 2>&1
check "4: v2 info says format 2, records r1" $(grep -qx 'format    2, records r1' "$W/v2a.info"; echo $?)
check "4: ... and the store unit" $(grep -qx 'unit      1 ns' "$W/v2a.info"; echo $?)
check "4: v2 svcd check" $(sv check "$T" > /dev/null 2>&1; echo $?)
sv export-vcd "$T" -o "$W/v2a.vcd" 2>/dev/null
check "4: the same run in format 2 exports the same VCD as in format 1" $(cmp -s "$W/v1a.v1.vcd" "$W/v2a.vcd"; echo $?)
"$W/nvc_parts" "$T" > /dev/null 2>&1; rc=$?
check "4: segment-wise replay is the same as whole (exit $rc)" $(eq "$rc" 0)
for c in info check cache; do
    sv1 $c "$T" > "$W/v2a.v1$c.out" 2> "$W/v2a.v1$c.err"; rc=$?
    check "4: v1 svcd $c refuses it: exit $rc, '$(cat "$W/v2a.v1$c.err")'" \
        $([ $rc = 1 ] && grep -q 'schema missing or not a schema$' "$W/v2a.v1$c.err" && [ ! -s "$W/v2a.v1$c.out" ]; echo $?)
done
sv1 export-vcd "$T" -o "$W/v2a.v1.vcd" > /dev/null 2> "$W/v2a.v1x.err"; rc=$?
check "4: v1 svcd export-vcd refuses it and writes nothing (exit $rc)" \
    $([ $rc = 1 ] && grep -q 'not a schema' "$W/v2a.v1x.err" && [ ! -s "$W/v2a.v1.vcd" ]; echo $?)

# 5. A running format 2 writer, and format 1 programs on the same host
R=$W/v2live.svcd
SVCD_PAUSE=start "$cw2" "$R" 60 --seal-every 7 > "$R.out" 2> "$R.err" &
wp=$!; pids="$pids $wp"
wait_ctl "$R"
sv wait "$R" --paused --timeout 5 > /dev/null
sv step "$R" 10 > /dev/null 2>&1
sv1 info "$R" > /dev/null 2> "$W/v2live.v1info.err"; rc=$?
check "5: v1 svcd info refuses the live v2 store (exit $rc)" \
    $([ $rc = 1 ] && grep -q 'schema missing or not a schema$' "$W/v2live.v1info.err"; echo $?)
# A v1 reader made to evict, as in 3: it knows the cache file's magic (the
# one thing of a cache file that must never change), so it takes the saved
# segment's file and leaves the v2 writer's open one
n0=$(raws "$R")
drop_raws "$A"
SVCD_CACHE=1 "$svcd1" cache "$A" > "$W/v2live.evict" 2>&1; rc=$?
d=$(rawdir "$R")
left=$(ls "$d" | grep '\.raw$' | tr '\n' ' ')
# (svcd cache maps every segment, which puts segment 0 back: after the look)
open=$(sv cache "$R" | grep '^open')
check "5: a v1 eviction (exit $rc) leaves the v2 writer's open segment ($n0 cache files, then: $left; $open)" \
    $([ "$n0" = 2 ] && [ "$left" = "000001.raw " ] && kill -0 $wp 2>/dev/null \
      && echo "$open" | grep -q '^open      segment 1, [1-9][0-9]* bytes committed through t 100 (open)$'; echo $?)
check "5: the v2 writer's open cache file is version 2, without a time base (r1 records set none) ($("$W/store2" open "$R"))" \
    $(eq "$(byte "$(rawdir "$R")/000001.raw" 8) $("$W/store2" open "$R")" "2 open 1 committed 120 base none")
"$W/nvc_parts" "$R" -v > "$W/v2live.parts" 2>&1; rc=$?
check "5: v2 nvc_parts still reads the open segment (exit $rc, through $(grep '^T' "$W/v2live.parts" | tail -1))" \
    $([ $rc = 0 ] && [ "$(grep '^T' "$W/v2live.parts" | tail -1)" = "T 100" ]; echo $?)
# The control page did not change: the v1 CLI drives the v2 writer
check "5: v1 svcd status reads the v2 writer's page: paused, t=100" \
    $(eq "$(raw1 "$R" state) $(raw1 "$R" t)" "paused 100")
sv1 step "$R" 5 > "$W/v2live.v1step" 2>&1; rc=$?
check "5: v1 svcd step 5: t=150 (exit $rc)" $(eq "$rc $(raw "$R" state) $(raw "$R" t)" "0 paused 150")
sv1 seal "$R" > /dev/null 2>&1; rc=$?
check "5: v1 svcd seal (exit $rc)" $(eq "$rc" 0)
sv1 run "$R" > /dev/null 2>&1
wait_w $wp; rc=$?
check "5: the v2 writer finishes after v1 svcd run (exit $rc, $(tail -1 "$R.out"))" $(eq "$rc" 0)
check "5: the v2 store checks afterwards" $(sv check "$R" > /dev/null 2>&1; echo $?)
sv export-vcd "$R" -o "$W/v2live.vcd" 2>/dev/null
check "5: ... and exports the same VCD" $(cmp -s "$W/v1a.v1.vcd" "$W/v2live.vcd"; echo $?)

# 6. A format 2 store with r2 records (tests/ams_gen.c: real signals as
# events), and the format 1 program
Q=$W/v2r2.svcd
"$gen2" "$Q" ramp > "$Q.out" 2> "$Q.err"; rc=$?
check "6: ams_gen ramp (exit $rc): format 2, records r2" \
    $([ $rc = 0 ] && sv info "$Q" 2>/dev/null | grep -qx 'format    2, records r2' && sv check "$Q" > /dev/null 2>&1; echo $?)
for c in info check cache; do
    sv1 $c "$Q" > "$W/v2r2.v1$c.out" 2> "$W/v2r2.v1$c.err"; rc=$?
    check "6: v1 svcd $c refuses it: exit $rc, '$(cat "$W/v2r2.v1$c.err")'" \
        $([ $rc = 1 ] && grep -q 'schema missing or not a schema$' "$W/v2r2.v1$c.err" && [ ! -s "$W/v2r2.v1$c.out" ]; echo $?)
done
sv export-events "$Q" -o "$W/v2r2.ev" 2>/dev/null
# The same while it is being written (10 ms a step, one open segment)
Q=$W/v2r2live.svcd
"$gen2" "$Q" ramp --live 10 > "$Q.out" 2> "$Q.err" &
wp=$!; pids="$pids $wp"
k=0; while [ ! -f "$Q/cache" ] && [ $k -lt 250 ]; do k=$((k+1)); sleep 0.02; done
sleep 0.2
sv1 info "$Q" > /dev/null 2> "$W/v2r2live.v1info.err"; rc=$?
check "6: v1 svcd info refuses the live r2 store (exit $rc)" \
    $([ $rc = 1 ] && grep -q 'schema missing or not a schema$' "$W/v2r2live.v1info.err"; echo $?)
n0=$(raws "$Q")
drop_raws "$A"
SVCD_CACHE=1 "$svcd1" cache "$A" > "$W/v2r2live.evict" 2>&1; rc=$?
left=$(ls "$(rawdir "$Q")" | grep '\.raw$' | tr '\n' ' ')
open=$("$W/store2" open "$Q")
check "6: a v1 eviction (exit $rc) leaves the r2 writer's open segment, which has a time base ($n0 cache file, then: $left; $open)" \
    $([ "$n0" = 1 ] && [ "$left" = "000000.raw " ] && kill -0 $wp 2>/dev/null \
      && echo "$open" | grep -q '^open 0 committed [1-9][0-9]* base 0:0 -9$'; echo $?)
sv export-events "$Q" --parts > "$W/v2r2live.mid.ev" 2>/dev/null; rc=$?
nmid=$(grep -c '^T ' "$W/v2r2live.mid.ev")
check "6: v2 reads the open segment's events meanwhile (exit $rc, $nmid steps of 101)" \
    $([ $rc = 0 ] && [ "$nmid" -ge 5 ] && [ "$nmid" -lt 101 ]; echo $?)
wait_w $wp; rc=$?
check "6: the r2 writer finishes (exit $rc, $(tail -1 "$Q.out"))" $([ $rc = 0 ] && grep -qx 'steps=101 seals=1' "$Q.out"; echo $?)
sv export-events "$Q" -o "$W/v2r2live.ev" 2>/dev/null
check "6: the store checks afterwards and holds the events of the run that was left alone" \
    $(sv check "$Q" > /dev/null 2>&1 && [ -s "$W/v2r2.ev" ] && cmp -s "$W/v2r2.ev" "$W/v2r2live.ev" \
      && cmp -s "$W/v2r2.ev" "$here/tests/golden/ams-ramp.events"; echo $?)

echo "run-compat: $pass passed, $fail failed"
[ $fail = 0 ]
