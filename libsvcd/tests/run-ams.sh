#!/bin/sh
# SPDX-License-Identifier: GPL-3.0-or-later
# Format 2 and the analog (level, level + slope) records: exact time and
# the evaluation rule, the store layer, the r2 records of the nvc dialect
# written by svcd_nvcw (tests/ams_gen.c), `svcd export-events`, `svcd
# eval`, `svcd info`, `svcd check`, `svcd export-vcd`, and that format 1
# stores read as before.  The numbers are those of AMS-CORE-SPEC 9.2;
# "store" is not in that list: the store layer on its own, before any
# dialect.
#
# The goldens (tests/golden/ams-*) are made by tests/make-ams-fixtures.sh.
# Every case is made again here -- also cut into other segments, which
# must not change a line -- and compared with them.
#
# tests/run-ams.sh [WORK]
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
gen=$B/ams_gen
G=$here/tests/golden
for t in eval_vectors eval_vectors_2limb store2 ams_gen nvc_parts; do
    [ -x "$B/$t" ] || { echo "run-ams: build first (smak build/ams_gen build/nvc_parts build/eval_vectors build/eval_vectors_2limb build/store2)" >&2; exit 2; }
done
unset SVCD_INDEX SVCD_SEGMENT SVCD_INTERVAL SVCD_CACHE SVCD_CTL SVCD_PAUSE SVCD_RECORD SVCD_DEFER SVCD_ZSTD SVCD_NOFORK SVCD_SAVERS SVCD_SYNC
export SVCD_CACHE_DIR=$W/shm
rm -rf "${W:?}/shm" "${W:?}/shm2" "${W:?}"/*.svcd "${W:?}"/*.out "${W:?}"/*.err "${W:?}"/*.vcd "${W:?}"/*.ev "${W:?}"/*.steps \
    "${W:?}"/*.evp "${W:?}"/*.eval "${W:?}"/*.info "${W:?}"/*.go
pids=""
trap 'st=$?; for p in $pids; do kill -9 $p 2>/dev/null; done; tidy $st' EXIT
trap 'exit 130' INT; trap 'exit 143' TERM; trap 'exit 129' HUP
pass=0; fail=0
check() { # name condition-result
    if [ "$2" = 0 ]; then pass=$((pass+1)); echo "pass: $1"; else fail=$((fail+1)); echo "fail: $1"; fi
}
eq() { [ "$1" = "$2" ]; echo $?; }
# Write the bytes given as octal escapes at offset OFF of FILE
poke() { printf "$3" | dd of="$1" bs=1 seek="$2" conv=notrunc 2>/dev/null; }
copy() { rm -rf "${2:?}"; cp -r "$1" "$2"; }
cases="ramp tri widths integ burst far select"
# `svcd eval` at the times of a golden .eval ("@ TIME" lines), in its form
evals() { # STORE GOLDEN [--from-start]
    ev_s=$1; ev_g=$2; shift 2
    grep '^@ ' "$ev_g" | while read -r ev_at ev_t; do
        echo "$ev_at $ev_t"
        "$svcd" eval "$ev_s" "$ev_t" "$@"
    done
}
# The lines of `svcd info` the goldens keep
infos() { "$svcd" info "$1" 2>&1 | grep -E '^(format|unit|segments|time|units|reals) '; }
# The lines of a time step of an export: from "T COUNT EXP" to the next T
at() { # FILE "COUNT EXP"
    awk -v t="$2" '/^T /{on = ($2 " " $3 == t)} on' "$1"
}
# The manifest in segment order (savers append to it as they finish)
mani() { sort -n -k2,2 "$1/manifest"; }
wait_w() { # PID [tries of 20 ms, 1500 (30 s) if not given]
    k=0; while kill -0 "$1" 2>/dev/null && [ $k -lt "${2:-1500}" ]; do k=$((k+1)); sleep 0.02; done
    kill -9 "$1" 2>/dev/null
    wait "$1"
}

# 1. Every vector of the evaluation rule and of exact time, with the
# library as built and with its 128-bit arithmetic in the portable form
for t in eval_vectors eval_vectors_2limb; do
    "$B/$t" "$G/eval-vectors.txt" "$G/time-vectors.txt" "$G/eval-vectors-extra.txt" > "$W/$t.out" 2>&1; rc=$?
    grep '^FAIL' "$W/$t.out"
    check "1: $t: $(tail -1 "$W/$t.out")" $rc
done
check "1: the hand-kept vector files are whole (11 eval, 20 time)" \
    $(eq "$(grep -c . "$G/eval-vectors.txt") $(grep -c . "$G/time-vectors.txt")" "11 20")

# store. The store layer: unit, segment base, the bytes on disk and in the
# cache; read back through each of the reader's three ways to a segment
S=$W/store.svcd
"$B/store2" write "$S" > "$W/store.write.out" 2>&1; rc=$?
grep '^FAIL' "$W/store.write.out"
check "store: write: $(tail -1 "$W/store.write.out")" $rc
"$B/store2" read "$S" > "$W/store.read1.out" 2>&1; rc=$?
grep '^FAIL' "$W/store.read1.out"
check "store: read, the writer's cache files: $(tail -1 "$W/store.read1.out")" \
    $([ $rc = 0 ] && grep -q '^mapped: 4 from the cache, 2 decompressed into it, 0 read into memory$' "$W/store.read1.out"; echo $?)
d=$(sed 's/ [0-9a-f]*$//' "$S/cache")
for f in "$d"/*.raw; do rm -f "$f"; done
"$B/store2" read "$S" > "$W/store.read2.out" 2>&1; rc=$?
grep '^FAIL' "$W/store.read2.out"
check "store: read, decompressed into the cache: $(tail -1 "$W/store.read2.out")" \
    $([ $rc = 0 ] && grep -q '^mapped: 0 from the cache, 6 decompressed into it, 0 read into memory$' "$W/store.read2.out" \
      && grep -q '^cache files looked at: 6$' "$W/store.read2.out"; echo $?)
"$B/store2" read "$S" > "$W/store.read3.out" 2>&1; rc=$?
check "store: read, a reader's cache files: $(tail -1 "$W/store.read3.out")" \
    $([ $rc = 0 ] && grep -q '^mapped: 6 from the cache, 0 decompressed into it, 0 read into memory$' "$W/store.read3.out"; echo $?)
SVCD_CACHE=0 "$B/store2" read "$S" > "$W/store.read4.out" 2>&1; rc=$?
grep '^FAIL' "$W/store.read4.out"
check "store: read, into memory: $(tail -1 "$W/store.read4.out")" \
    $([ $rc = 0 ] && grep -q '^mapped: 0 from the cache, 0 decompressed into it, 6 read into memory$' "$W/store.read4.out"; echo $?)
# The writer without a cache (reused buffers: nothing but the seal resets
# the base), without fork, without zstd
SVCD_CACHE=0 "$B/store2" write "$W/store-nc.svcd" > "$W/store.nc.out" 2>&1 \
    && SVCD_CACHE=0 "$B/store2" read "$W/store-nc.svcd" >> "$W/store.nc.out" 2>&1; rc=$?
grep '^FAIL' "$W/store.nc.out"
check "store: written without a cache: $(tail -1 "$W/store.nc.out")" $rc
SVCD_NOFORK=1 SVCD_ZSTD=0 "$B/store2" write "$W/store-nf.svcd" > "$W/store.nf.out" 2>&1 \
    && "$B/store2" read "$W/store-nf.svcd" >> "$W/store.nf.out" 2>&1; rc=$?
grep '^FAIL' "$W/store.nf.out"
check "store: written without fork and zstd: $(tail -1 "$W/store.nf.out")" $rc
"$B/store2" live "$W/store-live.svcd" > "$W/store.live.out" 2>&1; rc=$?
grep '^FAIL' "$W/store.live.out"
check "store: the open segment's base, from the writer's header: $(tail -1 "$W/store.live.out")" \
    $([ $rc = 0 ] && grep -q '^store2 live: 2[0-9] passed, 0 failed$' "$W/store.live.out"; echo $?)
"$svcd" info "$S" > "$W/store.info" 2>&1
check "store: svcd info: format 2 (no records line for another dialect), unit 10 ns" \
    $(grep -qx 'format    2' "$W/store.info" && grep -qx 'unit      10 ns' "$W/store.info"; echo $?)
check "store: svcd check" $("$svcd" check "$S" > /dev/null 2>&1; echo $?)
# Savers finish out of order: a segment saved before an earlier one is no
# segment until that one is there (index i is segment i)
"$B/store2" gap "$W/store-gap.svcd" > "$W/store.gap.out" 2>&1; rc=$?
grep '^FAIL' "$W/store.gap.out"
check "store: segment 3 saved before segment 2: $(tail -1 "$W/store.gap.out")" \
    $([ $rc = 0 ] && grep -qx 'store2 gap: 40 passed, 0 failed' "$W/store.gap.out"; echo $?)
SVCD_CACHE=0 "$B/store2" gap "$W/store-gap-nc.svcd" > "$W/store.gapnc.out" 2>&1; rc=$?
grep '^FAIL' "$W/store.gapnc.out"
check "store: ... and without a cache: $(tail -1 "$W/store.gapnc.out")" \
    $([ $rc = 0 ] && grep -qx 'store2 gap: 37 passed, 0 failed' "$W/store.gapnc.out"; echo $?)
# One look at what a writer has not saved yet: behind a segment that is
# being saved (its saver held) the open one, a segment saved ahead of it,
# and nothing from the cache for a segment whose file is gone
"$B/store2" unsaved "$W/store-unsaved.svcd" > "$W/store.unsaved.out" 2>&1; rc=$?
grep '^FAIL' "$W/store.unsaved.out"
check "store: the segments not saved yet, in one look: $(tail -1 "$W/store.unsaved.out")" \
    $([ $rc = 0 ] && grep -qx 'store2 unsaved: 24 passed, 0 failed' "$W/store.unsaved.out"; echo $?)
SVCD_CACHE=0 "$B/store2" unsaved "$W/store-unsaved-nc.svcd" > "$W/store.unsavednc.out" 2>&1; rc=$?
grep '^FAIL' "$W/store.unsavednc.out"
check "store: ... and without a cache there is none: $(tail -1 "$W/store.unsavednc.out")" \
    $([ $rc = 0 ] && grep -qx 'store2 unsaved: 4 passed, 0 failed' "$W/store.unsavednc.out"; echo $?)

# 2. Every case: the store checks, and what it holds is the golden,
# replayed whole and segment by segment
for c in $cases; do
    S=$W/$c.svcd
    "$gen" "$S" $c > "$S.out" 2> "$S.err"; rc=$?
    "$svcd" check "$S" > "$W/$c.check" 2>&1; rc2=$?
    check "2: $c: ams_gen (exit $rc), svcd check ($(cat "$W/$c.check"))" $([ "$rc $rc2" = "0 0" ]; echo $?)
    "$svcd" export-events "$S" -o "$W/$c.ev" 2> "$W/$c.ev.err"; rc=$?
    check "2: $c: export-events equals the golden (exit $rc, $(grep -c . "$W/$c.ev") lines)" \
        $([ $rc = 0 ] && cmp -s "$W/$c.ev" "$G/ams-$c.events"; echo $?)
    "$svcd" export-events "$S" --parts -o "$W/$c.evp" 2>> "$W/$c.ev.err"; rc=$?
    check "2: $c: export-events --parts too (exit $rc)" $([ $rc = 0 ] && cmp -s "$W/$c.evp" "$G/ams-$c.events"; echo $?)
    "$svcd" export-events "$S" --reals > "$W/$c.evr" 2>> "$W/$c.ev.err"; rc=$?
    grep -Ev '^(V|var [0-9]+ other) ' "$G/ams-$c.events" > "$W/$c.evr.want"
    check "2: $c: export-events --reals is the golden without V lines and other variables" \
        $([ $rc = 0 ] && cmp -s "$W/$c.evr" "$W/$c.evr.want"; echo $?)
    infos "$S" > "$W/$c.info"
    check "2: $c: the info lines equal the golden ($(grep '^reals' "$W/$c.info"))" $(cmp -s "$W/$c.info" "$G/ams-$c.info"; echo $?)
    "$B/nvc_parts" --events "$S" > "$W/$c.parts" 2>&1; rc=$?
    check "2: $c: nvc_parts --events: segment-wise is whole, and ranges of segments are their segments, every callback (exit $rc)" $(eq $rc 0)
    # The committed fixture is this store
    F=$here/rust/tests/data/ams-$c.svcd
    "$svcd" export-events "$F" -o "$W/$c.fx.ev" 2> /dev/null; rc=$?
    check "2: $c: the fixture rust/tests/data/ams-$c.svcd checks and exports the golden" \
        $([ $rc = 0 ] && cmp -s "$W/$c.fx.ev" "$G/ams-$c.events" && "$svcd" check "$F" > /dev/null 2>&1; echo $?)
done
for c in tri widths integ burst select; do
    check "2: $c: the copy in examples/svcd is the fixture" \
        $(diff -r "$here/rust/tests/data/ams-$c.svcd" "$here/../examples/svcd/ams-$c.svcd" > /dev/null 2>&1; echo $?)
done
check "2: rust/tests/data/golden is a copy of tests/golden" $(diff -r "$G" "$here/rust/tests/data/golden" > /dev/null 2>&1; echo $?)

# 3. Cut differently, same data: a tiny segment size, a seal every 3
# steps, no compression; and tri sealed at the last step ended, so that
# the end is alone in a segment.  Keyframes and continuations then fall
# at every possible place; no line of the export may change.
cuts=""
variant() { # NAME CASE [ams_gen options]   (environment from the caller)
    ct_n=$1; ct_c=$2; shift 2
    S=$W/$ct_n.svcd
    "$gen" "$S" "$ct_c" "$@" > "$S.out" 2> "$S.err"; rc=$?
    "$svcd" check "$S" > "$W/$ct_n.check" 2>&1; rc2=$?
    "$svcd" export-events "$S" -o "$W/$ct_n.ev" 2> "$W/$ct_n.ev.err"; rc3=$?
    "$svcd" export-events "$S" --parts -o "$W/$ct_n.evp" 2>> "$W/$ct_n.ev.err"; rc4=$?
    "$B/nvc_parts" --events "$S" > "$W/$ct_n.parts" 2>&1; rc5=$?
    check "3: $ct_n: $(cat "$W/$ct_n.check"), export-events whole and by parts equal the golden (exits $rc $rc2 $rc3 $rc4 $rc5)" \
        $([ "$rc $rc2 $rc3 $rc4 $rc5" = "0 0 0 0 0" ] && cmp -s "$W/$ct_n.ev" "$G/ams-$ct_c.events" \
          && cmp -s "$W/$ct_n.evp" "$G/ams-$ct_c.events"; echo $?)
    cuts="$cuts $ct_n:$ct_c"
}
for c in $cases; do
    SVCD_SEGMENT=256 variant $c-seg256 $c
    variant $c-seal3 $c --seal-steps 3
    SVCD_ZSTD=0 variant $c-zstd0 $c
    SVCD_NOFORK=1 SVCD_CACHE=0 variant $c-seal1 $c --seal-steps 1
done
variant tri-seal42 tri --seal-steps 42
check "3: tri sealed at its last step: the end is alone in the last segment ($(mani "$W/tri-seal42.svcd" | tail -1))" \
    $(eq "$(mani "$W/tri-seal42.svcd" | tail -1 | cut -d' ' -f1-5)" "000001.seg 1 50000000 50000000 5")
check "3: the cuts differ from the fixtures (segments: $(for n in ramp-seal3 integ-seg256 burst-seal3 select-seal1; do grep -c . "$W/$n.svcd/manifest"; done | tr '\n' ' '))" \
    $([ "$(grep -c . "$W/ramp-seal3.svcd/manifest")" = 34 ] && [ "$(grep -c . "$W/integ-seg256.svcd/manifest")" -gt 100 ] \
      && [ "$(grep -c . "$W/select-seal1.svcd/manifest")" -ge 20 ]; echo $?)

# 4. A start from a keyframe is bit-exact: `svcd eval` at the golden's
# times (from the keyframe before the segment holding the time) equals
# `svcd eval --from-start` (a replay of the whole store) and the golden,
# in the stores of 2 and of 3, whose keyframes are elsewhere
for nc in $(for c in $cases; do echo "$c:$c"; done) $cuts; do
    n=${nc%%:*}; c=${nc##*:}
    evals "$W/$n.svcd" "$G/ams-$c.eval" > "$W/$n.eval" 2>&1
    evals "$W/$n.svcd" "$G/ams-$c.eval" --from-start > "$W/$n.evalfs" 2>&1
    check "4: $n: eval from the keyframe, eval --from-start and the golden agree ($(grep -c '^@' "$G/ams-$c.eval") times)" \
        $(cmp -s "$W/$n.eval" "$G/ams-$c.eval" && cmp -s "$W/$n.evalfs" "$G/ams-$c.eval"; echo $?)
done
check "4: the goldens ask at more than one time per segment, and have slopes ($(cat "$G"/ams-*.eval | grep -c ' S ') S lines)" \
    $([ "$(grep -c '^@' "$G/ams-integ.eval")" -ge 15 ] && [ "$(cat "$G"/ams-*.eval | grep -c ' S ')" -gt 50 ]; echo $?)

# 5. The goldens are not the only witness: values worked out by hand
#   ramp, 15 ns: event k = 1 (10 ns) is slope(0.25, 2.5e7): 0.25 + 2.5e7 x 5e-9 = 0.375
#   tri, 500 ns: event 0 is slope(0, 1e6): 0.5
#   select, 135 ns: a's event of 120 ns, slope(12, 1e8), restated when a
#     was selected back at 130 ns: 12 + 1e8 x 15e-9 = 13.5
#   burst, 6 ms: hold's only event, slope(1.0, 0.5) at 0, carried by five
#     keyframes through two changes of unit: 1 + 0.5 x 0.006 = 1.003
r=$("$svcd" eval "$W/ramp.svcd" 15ns)
check "5: ramp at 15ns: $r" $(eq "$r" "top.ramp 3fd8000000000000 0.375 S 1 -8")
r=$("$svcd" eval "$W/tri.svcd" 500ns top.tri)
check "5: tri at 500ns: $r" $(eq "$r" "top.tri 3fe0000000000000 0.5 S 0 0")
r=$("$svcd" eval "$W/select.svcd" 135ns top.a)
check "5: select at 135ns: $r" $(eq "$r" "top.a 402b000000000000 13.5 S 12 -8")
r=$("$svcd" eval "$W/burst.svcd" 6ms hold)
check "5: burst at 6ms: $r" $(eq "$r" "top.hold 3ff00c49ba5e353f 1.0029999999999999 S 0 0")
r=$("$svcd" eval "$W/burst-seal1.svcd" 6ms hold --from-start)
check "5: ... the same through 2007 keyframes and from the start" $(eq "$r" "top.hold 3ff00c49ba5e353f 1.0029999999999999 S 0 0")
# integ: x_5 after five events, each one evaluated at the next step (1 ps):
# x_{k+1} = x_k + (1000 + k) x (1 / 1e12) in binary64, worked out apart from
# this library: 1 + 5010e-12 up to rounding, bits 3ff00000015848da
r=$("$svcd" eval "$W/integ.svcd" 5ps)
check "5: integ at 5ps: $r" $(eq "$r" "top.x 3ff00000015848da 1.00000000501 S 5 -12")
check "5: eval before the first step prints nothing; after the end the last events" \
    $([ -z "$("$svcd" eval "$W/far.svcd" 999ms)" ] && [ -z "$("$svcd" eval "$W/far.svcd" 999ms --from-start)" ] \
      && [ "$("$svcd" eval "$W/ramp.svcd" 7s)" = "top.ramp 4039000000000000 25 L" ]; echo $?)
# GLOBs choose the variables (only their handles are asked for), in both ways
r=$("$svcd" eval "$W/widths.svcd" 7500ps 'top.l*' f32 | tr '\n' ' ')
check "5: eval with globs: $r" \
    $([ "$r" = "top.f32 400c000000000000 3.5 L top.lp 3fe6666660000000 0.69999998807907104 L top.lps 4020000000006df3 8.0000000000499991 S 7 -9 " ] \
      && [ "$("$svcd" eval "$W/widths.svcd" 7500ps 'top.l*' f32 --from-start | tr '\n' ' ')" = "$r" ] \
      && [ -z "$("$svcd" eval "$W/widths.svcd" 7500ps nosuch 2> /dev/null)" ] \
      && [ "$("$svcd" eval "$W/select.svcd" 100ns a b c d 2> /dev/null | tr '\n' ' ')" = "top.a 7ff8000000000002 nan U top.b 7ff8000000000002 nan U top.c 7ff8000000000002 nan U " ]; echo $?)
# A GLOB that gives no line is said, and the exit is 1: one that matches
# no variable, one that matches only variables that are not real (d is 8
# bits); the lines of the others are printed all the same
for fs in "" --from-start; do
    "$svcd" eval "$W/widths.svcd" 7500ps nosuch $fs > "$W/eval-glob.out" 2> "$W/eval-glob.err"; rc=$?
    check "5: eval $fs with a GLOB that matches nothing: exit $rc, $(cat "$W/eval-glob.err")" \
        $([ $rc = 1 ] && [ ! -s "$W/eval-glob.out" ] && [ "$(cat "$W/eval-glob.err")" = "svcd: eval: no variable matches 'nosuch'" ]; echo $?)
    "$svcd" eval "$W/select.svcd" 100ns a 'no*' d $fs > "$W/eval-glob.out" 2> "$W/eval-glob.err"; rc=$?
    check "5: eval $fs with GLOBs of which one matches a real variable: its line, exit $rc, $(tr '\n' ';' < "$W/eval-glob.err")" \
        $([ $rc = 1 ] && [ "$(cat "$W/eval-glob.out")" = "top.a 7ff8000000000002 nan U" ] \
          && [ "$(sed -n 1p "$W/eval-glob.err")" = "svcd: eval: no variable matches 'no*'" ] \
          && [ "$(sed -n 2p "$W/eval-glob.err")" = "svcd: eval: 'd' matches no real variable (1 that is not real)" ] \
          && [ "$(grep -c . "$W/eval-glob.err")" = 2 ]; echo $?)
done
"$svcd" eval "$W/widths.svcd" 7500ps 'top.l*' f32 > /dev/null 2> "$W/eval-glob.err"; rc=$?
check "5: ... and GLOBs that all match: exit $rc, nothing on stderr" $([ $rc = 0 ] && [ ! -s "$W/eval-glob.err" ]; echo $?)
"$svcd" eval "$W/ramp.svcd" 15 > "$W/eval-bad.out" 2> "$W/eval-bad.err"; rc=$?
check "5: eval with a time without a unit is refused (exit $rc)" $([ $rc = 1 ] && grep -q 'is not a time' "$W/eval-bad.err"; echo $?)
check "5: ... and says that a unit is needed, with the time as it could be ($(cat "$W/eval-bad.err"))" \
    $([ ! -s "$W/eval-bad.out" ] \
      && [ "$(cat "$W/eval-bad.err")" = "svcd: eval: '15' is not a time: it needs a unit (s ms us ns ps fs as zs), e.g. 15ns" ]; echo $?)
"$svcd" eval "$W/ramp.svcd" 1e-7 > "$W/eval-bad.out" 2> "$W/eval-bad.err"; rc=$?
check "5: eval with a time like 1e-7 (exit $rc): $(cat "$W/eval-bad.err")" \
    $([ $rc = 1 ] && [ ! -s "$W/eval-bad.out" ] \
      && [ "$(cat "$W/eval-bad.err")" = "svcd: eval: '1e-7' is not a time: a time is a decimal number with a unit (s ms us ns ps fs as zs) and no exponent, e.g. 100ns, 1.5us, 250as" ]; echo $?)
"$svcd" eval "$W/ramp.svcd" 15xs > /dev/null 2> "$W/eval-bad.err"; rc=$?
check "5: eval with a unit that is none (exit $rc): $(cat "$W/eval-bad.err")" \
    $([ $rc = 1 ] && grep -q "^svcd: eval: '15xs' is not a time: a decimal number with a unit (s ms us ns ps fs as zs), e.g. 102ns" "$W/eval-bad.err"; echo $?)
# The message says what is wrong with the text: a unit is missing only
# where adding one makes a time; an exponent is one with a unit behind it
# too; and what strtod would take ("inf", "0x10") is no exponent
bad_time() { "$svcd" eval "$W/ramp.svcd" "$1" 2>&1 > /dev/null | sed "s/^svcd: eval: '$1' is not a time: //"; }
m_unit='it needs a unit (s ms us ns ps fs as zs), e.g.'
m_exp='a time is a decimal number with a unit (s ms us ns ps fs as zs) and no exponent, e.g. 100ns, 1.5us, 250as'
m_any='a decimal number with a unit (s ms us ns ps fs as zs), e.g. 102ns, 1.5us, 250as; 0 needs none'
bad=0
for t in 1. .5 007; do
    [ "$(bad_time $t)" = "$m_unit ${t}ns" ] && "$svcd" eval "$W/ramp.svcd" ${t}ns > /dev/null 2>&1 || { bad=$((bad+1)); echo "'$t': $(bad_time $t)"; }
done
check "5: a number without a unit: the time it could be is one ($bad of 3 wrong): $(bad_time 1.)" $(eq $bad 0)
bad=0
for t in . .. 1.2.3; do
    [ "$(bad_time $t)" = "$m_any" ] && ! "$svcd" eval "$W/ramp.svcd" ${t}ns > /dev/null 2>&1 || { bad=$((bad+1)); echo "'$t': $(bad_time $t)"; }
done
check "5: points that are no number: no unit is suggested ($bad of 3 wrong): $(bad_time .)" $(eq $bad 0)
bad=0
for t in 1e-7 5e3 1e-7s 100e-9s 1E3ns 1.5E+3us 2e3xyz; do
    [ "$(bad_time $t)" = "$m_exp" ] || { bad=$((bad+1)); echo "'$t': $(bad_time $t)"; }
done
check "5: an exponent, with a unit or without: said ($bad of 7 wrong): $(bad_time 100e-9s)" $(eq $bad 0)
bad=0
for t in inf nan 0x10 1e .e5 e5 1es -5ns; do
    [ "$(bad_time $t)" = "$m_any" ] || { bad=$((bad+1)); echo "'$t': $(bad_time $t)"; }
done
check "5: inf, nan, 0x10 and others that have no exponent: not said ($bad of 8 wrong): $(bad_time inf)" $(eq $bad 0)
check "5: ... while 0 needs no unit, and 455ns is one" \
    $([ "$("$svcd" eval "$W/ramp.svcd" 0)" = "top.ramp 0000000000000000 0 S 0 0" ] && "$svcd" eval "$W/ramp.svcd" 455ns | grep -q '^top.ramp .* S 45 -8$'; echo $?)
"$svcd" eval "$here/rust/tests/data/types.svcd" 15ns > "$W/eval-r1.out" 2> "$W/eval-r1.err"; rc=$?
check "5: eval of a store with r1 records says what to use instead ($(cat "$W/eval-r1.err"))" \
    $([ $rc = 1 ] && [ ! -s "$W/eval-r1.out" ] \
      && grep -qx "svcd: eval: this store has r1 records: its reals are values at the time steps, with nothing to work out between them; svcd export-events $here/rust/tests/data/types.svcd --reals lists them" "$W/eval-r1.err"; echo $?)
check "5: ... and that command does list them ($("$svcd" export-events "$here/rust/tests/data/types.svcd" --reals 2> /dev/null | grep -c '^L ') L lines)" \
    $("$svcd" export-events "$here/rust/tests/data/types.svcd" --reals 2> /dev/null | grep -q '^L '; echo $?)

# ... and a model of the cases and of the rule that shares no code with
# the library gives the goldens, events and evaluations
if command -v python3 > /dev/null 2>&1; then
    python3 "$here/tests/ams-model.py" "$G" > "$W/model.out" 2>&1; rc=$?
    check "5: tests/ams-model.py reproduces the goldens ($(grep -c ' same .* same ' "$W/model.out") of 7 cases)" \
        $([ $rc = 0 ] && [ "$(grep -c ' same .* same ' "$W/model.out")" = 7 ]; echo $?)
else
    echo "skip: 5: tests/ams-model.py (no python3)"
fi

# 6. widths: what is stored narrow.  By hand: 98 records (16 steps x 6
# variables, 2 more in step 8); a slope on mix (17), special (2: -0.0 and a
# NaN) and lps from step 1 (15); binary32 levels: f32 17, f64 4 (0, 0.5, 1,
# 1.5), mix 11, lp 16, special 14 (not the NaN, not the denormal), lps 16;
# binary32 slopes: mix 2.0 and 3.0 (9), special -0.0 (1), lps (15)
E=$W/widths.ev
check "6: widths: info counts the narrow forms" \
    $(grep -qx 'reals     6 variables (2 low-precision): 98 events, 34 with a slope; narrow: 78 levels, 25 slopes' "$W/widths.info"; echo $?)
check "6: lp reads back as (double)(float)(0.1 k): 0.1f, 0.3f, 0.7f" \
    $(at "$E" "1 -9" | grep -qx 'L 4 3fb99999a0000000 # 0.10000000149011612' && at "$E" "3 -9" | grep -q '^L 4 3fd3333340000000 ' \
      && at "$E" "7 -9" | grep -q '^L 4 3fe6666660000000 '; echo $?)
check "6: f64 keeps 0.1 k (0.1, 0.30000000000000004)" \
    $(at "$E" "1 -9" | grep -q '^L 2 3fb999999999999a ' && at "$E" "3 -9" | grep -q '^L 2 3fd3333333333334 '; echo $?)
check "6: the NaN payloads, the infinity, -0.0 and the denormal come back" \
    $(at "$E" "0 0" | grep -qx 'L 5 7ff8000000abcdef # nan' && at "$E" "1 -9" | grep -qx 'L 5 7ff0000000000000 # inf' \
      && at "$E" "2 -9" | grep -qx 'L 5 8000000000000000 # -0' \
      && at "$E" "3 -9" | grep -qx 'S 5 3ff0000000000000 8000000000000000 3 -9 # 1 -0' \
      && at "$E" "4 -9" | grep -qx 'S 5 3ff0000000000000 7ff80000deadbeef 4 -9 # 1 nan' \
      && at "$E" "5 -9" | grep -q '^L 5 0000000000000001 # 4.94'; echo $?)
check "6: lps at 0 is a level (its slope 1e-50 narrows to +0.0), then a slope of 0.1f" \
    $(at "$E" "0 0" | grep -qx 'L 6 3ff0000000000000 # 1' \
      && at "$E" "1 -9" | grep -qx 'S 6 4000000000000000 3fb99999a0000000 1 -9 # 2 0.10000000149011612'; echo $?)
check "6: at 8 ns f32 is 4.0 and mix slope(4.0, 0.1): the last record of the step ($(at "$E" "8 -9" | grep -c '^[LS] [13] ') lines)" \
    $(at "$E" "8 -9" | grep -qx 'L 1 4010000000000000 # 4' \
      && at "$E" "8 -9" | grep -qx 'S 3 4010000000000000 3fb999999999999a 8 -9 # 4 0.10000000000000001' \
      && [ "$(at "$E" "8 -9" | grep -c '^[LS] [13] ')" = 2 ]; echo $?)
check "6: the var lines: flags of the low-precision ones" \
    $(grep -qx 'var 4 real 1 - top.lp' "$E" && grep -qx 'var 6 real 1 - top.lps' "$E" && grep -qx 'var 1 real 0 - top.f32' "$E"; echo $?)
"$gen" "$W/bad-lowprec.svcd" bad-lowprec > /dev/null 2>&1
"$svcd" check "$W/bad-lowprec.svcd" > /dev/null 2> "$W/bad-lowprec.err"; rc=$?
check "6: bad-lowprec: svcd check fails ($(cat "$W/bad-lowprec.err"))" \
    $([ $rc = 1 ] && grep -qx 'svcd: segment 0: a low-precision variable is stored wide (variable 3)' "$W/bad-lowprec.err"; echo $?)
check "6: ... while its events read (the wide record is what it says)" \
    $("$svcd" export-events "$W/bad-lowprec.svcd" 2>/dev/null | grep -qx 'L 4 3fc999999999999a # 0.20000000000000001'; echo $?)

# 7. tri: a slope given again is an event again; a seal at a step that
# recorded nothing; the end later than the last step
E=$W/tri.ev
check "7: tri: 41 S lines for saw, all slope(0.0, 1e6) ($(grep -c '^S 3 ' "$E"))" \
    $([ "$(grep -c '^S 3 ' "$E")" = 41 ] && [ "$(grep -c '^S 3 0000000000000000 412e848000000000 ' "$E")" = 41 ]; echo $?)
check "7: tri: the jump at k = 5: 1.125 where the line reached 1.0" \
    $(at "$E" "5 -6" | grep -q '^S 1 3ff2000000000000 c12e848000000000 5 -6 '; echo $?)
check "7: tri: the second segment's keyframe time (14.5 us) is after its log's last time (14 us): $(mani "$W/tri.svcd" | sed -n 2p)" \
    $([ "$(mani "$W/tri.svcd" | sed -n 2p | cut -d' ' -f1-4)" = "000001.seg 1 8000000 14500000" ] \
      && ! grep -q '^T 145 -7' "$E" && grep -qx 'ok: 6 segments' "$W/tri.check"; echo $?)
check "7: tri: the last line is the end: $(tail -1 "$E")" $(eq "$(tail -1 "$E")" "T 5 -5 E")
check "7: ramp: its end is its last step: no E line" $(grep -q ' E$' "$W/ramp.ev"; [ $? = 1 ]; echo $?)

# 8. select: not recorded is a state, not a value
E=$W/select.ev
check "8: select: U lines for a, b and c at 70 ns" $(eq "$(at "$E" "7 -8" | grep '^U' | tr '\n' ' ')" "U 1 U 2 U 4 ")
check "8: select: none for c at 40 ns (its M_OFF was dropped; the level written again is a repeat)" \
    $(at "$E" "4 -8" | grep -q '^[LSU] 4 '; [ $? = 1 ]; echo $?)
check "8: select: a's S line at 130 ns has t_event 120 ns" \
    $(at "$E" "13 -8" | grep -qx 'S 1 4028000000000000 4197d78400000000 12 -8 # 12 100000000'; echo $?)
check "8: select: b's and c's L lines at 130 ns" \
    $(at "$E" "13 -8" | grep -qx 'L 2 401a000000000000 # 6.5' && at "$E" "13 -8" | grep -qx 'L 4 4004000000000000 # 2.5'; echo $?)
"$gen" "$W/select-nosel.svcd" select --no-select > /dev/null 2>&1
r1=$("$svcd" eval "$W/select.svcd" 135ns top.a); r2=$("$svcd" eval "$W/select-nosel.svcd" 135ns top.a)
check "8: select: eval of a at 135ns equals that of a run that never deselected ($r2)" $([ -n "$r1" ] && [ "$r1" = "$r2" ]; echo $?)
check "8: select: while off the evals differ: U against the value" \
    $(eq "$("$svcd" eval "$W/select.svcd" 100ns top.a) / $("$svcd" eval "$W/select-nosel.svcd" 100ns top.a)" \
         "top.a 7ff8000000000002 nan U / top.a 4024000000000000 10 S 1 -7"; echo $?)
check "8: select: one T line for 170 ns, with b back (the continuation segment)" \
    $([ "$(grep -c '^T 17 -8 ' "$E")" = 1 ] && at "$E" "17 -8" | grep -qx 'L 2 4021000000000000 # 8.5' \
      && at "$E" "16 -8" | grep -qx 'U 2'; echo $?)
check "8: select: a continuation segment is there: one ends at 170, the next starts there ($(mani "$W/select.svcd" | sed -n '5,6p' | cut -d' ' -f1-4 | tr '\n' ' '))" \
    $(eq "$(mani "$W/select.svcd" | sed -n '5,6p' | cut -d' ' -f1-4 | tr '\n' ' ')" "000004.seg 4 160 170 000005.seg 5 170 190 ")
check "8: select: U is never an L with the reserved NaN" $(cat "$W"/*.ev | grep -q '^[LS] .*7ff8000000000002'; [ $? = 1 ]; echo $?)
check "8: select: info counts the spans and the PAST record" \
    $("$svcd" info "$W/select.svcd" | grep -q '^not recorded: 4 spans' ; echo $?)
check "8: the run without the script has no U line and no PAST" \
    $("$svcd" export-events "$W/select-nosel.svcd" | grep -q '^U'; [ $? = 1 ]; echo $?)

# 9. burst: segments in a unit finer than the store's
E=$W/burst.ev
check "9: burst: the units line" $(grep -qx 'units     1 ns x 1 segment, 1 as x 4, 1 ns x 1' "$W/burst.info"; echo $?)
check "9: burst: the four B segments have t_first == t_last in store units ($(mani "$W/burst.svcd" | sed -n '2,5p' | cut -d' ' -f3,4 | tr '\n' ' '))" \
    $(eq "$(mani "$W/burst.svcd" | sed -n '2,5p' | cut -d' ' -f3,4 | sort -u)" "4000001 4000001")
check "9: ... yet replay as 2000 distinct steps ($(grep -c '^T .* -1[5-8] ' "$E") T lines finer than 1 ns, $(grep '^T ' "$E" | sort -u | wc -l) distinct of $(grep -c '^T ' "$E"))" \
    $([ "$(grep '^T ' "$E" | sort -u | wc -l)" = 2007 ] && [ "$(grep -c '^T ' "$E")" = 2007 ]; echo $?)
"$B/nvc_parts" "$W/burst.svcd" > /dev/null 2> "$W/burst.parts.err"; rc=$?
check "9: nvc_parts (the token API) refuses it: exit $rc, $(cat "$W/burst.parts.err")" \
    $([ $rc = 2 ] && grep -q 'replay: this store has steps finer than its unit (use svcd_nvc_xreplay)$' "$W/burst.parts.err"; echo $?)
# (any segment: also a replay of the first one alone, whose unit is the store's)
"$B/nvc_parts" --tokens-of "$W/burst.svcd" 0 > /dev/null 2> "$W/burst.tok0.err"; rc=$?
check "9: ... also for its first segment alone (exit $rc), while tri's second gives its $("$B/nvc_parts" --tokens-of "$W/tri.svcd" 1 2>&1) steps" \
    $([ $rc = 2 ] && grep -q 'steps finer than its unit' "$W/burst.tok0.err" && [ "$("$B/nvc_parts" --tokens-of "$W/tri.svcd" 1 2>&1)" = 7 ]; echo $?)
"$svcd" export-vcd "$W/burst.svcd" -o "$W/burst.vcd" 2> "$W/burst.vcd.err"; rc=$?
check "9: export-vcd refuses it and writes no file: exit $rc, $(cat "$W/burst.vcd.err")" \
    $([ $rc = 1 ] && [ ! -e "$W/burst.vcd" ] \
      && grep -qx 'svcd: export-vcd: this store has steps finer than its unit (use svcd export-events)' "$W/burst.vcd.err"; echo $?)
"$gen" "$W/ramp-as.svcd" ramp --unit-exp -18 > /dev/null 2>&1
"$svcd" export-vcd "$W/ramp-as.svcd" -o "$W/ramp-as.vcd" 2> "$W/ramp-as.vcd.err"; rc=$?
check "9: export-vcd of ramp with a store unit of 1 as: exit $rc, $(cat "$W/ramp-as.vcd.err")" \
    $([ $rc = 1 ] && [ ! -e "$W/ramp-as.vcd" ] \
      && grep -qx 'svcd: export-vcd: the store unit is below 1 fs, the finest VCD has (use svcd export-events)' "$W/ramp-as.vcd.err"; echo $?)
"$svcd" export-events "$W/ramp-as.svcd" | sed 's/^unit 1e-18$/unit 1e-15/' > "$W/ramp-as.ev"
check "9: ... its events are the golden but for the unit line" \
    $("$svcd" export-events "$W/ramp-as.svcd" | grep -qx 'unit 1e-18' && cmp -s "$W/ramp-as.ev" "$G/ams-ramp.events"; echo $?)

# 10. far: counts above 2^64
E=$W/far.ev
check "10: far: the times print whole and in order ($(grep -c '^T ' "$E") steps, last $(grep '^T ' "$E" | tail -1))" \
    $([ "$(grep '^T ' "$E" | head -1)" = "T 1 0 F" ] && [ "$(grep '^T ' "$E" | sed -n 2p)" = "T 1000000000000000000001 -21 S" ] \
      && [ "$(grep '^T ' "$E" | tail -1)" = "T 1000000000000000000009 -21 S" ] \
      && grep '^T 1000' "$E" | sort -c -k2,2 2>/dev/null; echo $?)
check "10: far: 2 s is 10^21 - 9 zs after the last event: $("$svcd" eval "$W/far.svcd" 2s)" \
    $(eq "$("$svcd" eval "$W/far.svcd" 2s)" "top.v 430c6bf526340008 1000000000000001 S 1000000000000000000009 -21")
check "10: far: between two steps 1 zs apart the earlier event holds" \
    $(eq "$("$svcd" eval "$W/far.svcd" 1000000000000000000.004as)" "top.v 3ff0000000000000 1 S 1000000000000000000004 -21")

# 11. export-vcd: levels at event times, and it says so
"$svcd" export-vcd "$W/tri.svcd" -o "$W/tri.vcd" 2> "$W/tri.vcd.err"; rc=$?
c='svcd: 82 events with a slope written as levels; svcd export-events has them'
check "11: export-vcd of tri: exit $rc, the first line is the comment" $([ $rc = 0 ] && [ "$(head -1 "$W/tri.vcd")" = "\$comment $c \$end" ]; echo $?)
check "11: ... the sentence is on stderr" $(grep -qx "$c" "$W/tri.vcd.err"; echo $?)
check "11: ... the header follows as it is, in store units" $(eq "$(sed -n '2,4p' "$W/tri.vcd" | tr '\n\t' '  ')" '$timescale  1ps $end ')
# r%.16g of the level at each event's time: tri's levels, and saw's 0 once
# (the same token again is not written)
check "11: ... reals are the levels at event times (#5000000: $(awk '/^#/{on = ($0 == "#5000000")} on && /^r/' "$W/tri.vcd" | tr '\n' ' '))" \
    $([ "$(awk '/^#/{on = ($0 == "#5000000")} on && /^r/' "$W/tri.vcd")" = "r1.125 !" ] \
      && [ "$(grep -c '^r.* !$' "$W/tri.vcd")" = 41 ] && [ "$(grep -c '^r.* #$' "$W/tri.vcd")" = 1 ] \
      && [ "$(tail -1 "$W/tri.vcd")" = "#50000000" ]; echo $?)
"$gen" "$W/tri-flat.svcd" tri --flat > /dev/null 2>&1
"$svcd" export-vcd "$W/tri-flat.svcd" -o "$W/tri-flat.vcd" 2> "$W/tri-flat.vcd.err"; rc=$?
check "11: export-vcd of tri --flat: no comment, nothing on stderr, the same lines" \
    $([ $rc = 0 ] && [ ! -s "$W/tri-flat.vcd.err" ] && [ "$(head -1 "$W/tri-flat.vcd")" = '$timescale' ] \
      && tail -n +2 "$W/tri.vcd" | cmp -s - "$W/tri-flat.vcd"; echo $?)
check "11: tri --flat is a store of levels: no S line, the same levels" \
    $("$svcd" export-events "$W/tri-flat.svcd" > "$W/tri-flat.ev" && ! grep -q '^S' "$W/tri-flat.ev" \
      && [ "$(grep -c '^L 1 ' "$W/tri-flat.ev")" = 41 ] && [ "$(grep -c '^L 3 ' "$W/tri-flat.ev")" = 1 ] \
      && "$svcd" info "$W/tri-flat.svcd" | grep -q ': 82 events, 0 with a slope'; echo $?)
# A store unit of 10 fs and of 100 ps: the header's $timescale says it
# and the times are in it
"$gen" "$W/ramp-10fs.svcd" ramp --unit-exp -14 > /dev/null 2>&1
"$svcd" export-vcd "$W/ramp-10fs.svcd" -o "$W/ramp-10fs.vcd" 2> /dev/null; rc=$?
"$gen" "$W/ramp-100ps.svcd" ramp --unit-exp -10 > /dev/null 2>&1
"$svcd" export-vcd "$W/ramp-100ps.svcd" -o "$W/ramp-100ps.vcd" 2> /dev/null; rc2=$?
check "11: export-vcd with a store unit of 10 fs and of 100 ps (exits $rc $rc2): \$timescale and times ($(sed -n 3p "$W/ramp-10fs.vcd" | tr -d '\t'), $(sed -n 3p "$W/ramp-100ps.vcd" | tr -d '\t'))" \
    $([ "$rc $rc2" = "0 0" ] && [ "$(sed -n 3p "$W/ramp-10fs.vcd")" = "$(printf '\t10fs')" ] && grep -qx '#100000000' "$W/ramp-10fs.vcd" \
      && [ "$(sed -n 3p "$W/ramp-100ps.vcd")" = "$(printf '\t100ps')" ] && grep -qx '#10000' "$W/ramp-100ps.vcd" \
      && "$svcd" info "$W/ramp-10fs.svcd" | grep -qx 'unit      10 fs' && "$svcd" info "$W/ramp-100ps.svcd" | grep -qx 'unit      100 ps'; echo $?)
check "11: ... their events are the golden's but for the unit line" \
    $("$svcd" export-events "$W/ramp-10fs.svcd" | sed 's/^unit 1e-14$/unit 1e-15/' | cmp -s - "$G/ams-ramp.events" \
      && "$svcd" export-events "$W/ramp-100ps.svcd" | sed 's/^unit 1e-10$/unit 1e-15/' | cmp -s - "$G/ams-ramp.events"; echo $?)
"$svcd" export-vcd "$W/select.svcd" -o "$W/select.vcd" 2> /dev/null
check "11: export-vcd of select: not recorded is rnan ($(grep -c '^rnan' "$W/select.vcd"))" $(eq "$(grep -c '^rnan' "$W/select.vcd")" 4)
# The token API on r2 stores: segment-wise is whole where no segment is
# finer than the store unit; far (zs steps in a store of ns) is refused
# as burst is
r=$(for c in $cases; do "$B/nvc_parts" "$W/$c.svcd" > /dev/null 2>&1; printf '%s=%s ' $c $?; done)
check "11: the token API on the r2 stores (nvc_parts exits: $r)" \
    $(eq "$r" "ramp=0 tri=0 widths=0 integ=0 burst=2 far=2 select=0 ")
r=$(for c in ramp-seal1 tri-seal3 integ-seg256 select-seal1 select-seal3; do "$B/nvc_parts" "$W/$c.svcd" > /dev/null 2>&1; printf '%s=%s ' $c $?; done)
check "11: ... and on other cuts ($r)" $(eq "$r" "ramp-seal1=0 tri-seal3=0 integ-seg256=0 select-seal1=0 select-seal3=0 ")
"$B/nvc_parts" "$W/integ.svcd" -v | grep '^T' | sed -n '2p;$p' | tr '\n' ' ' > "$W/integ.tok"
check "11: ... its times are store units (integ, fs: $(cat "$W/integ.tok"))" $(eq "$(cat "$W/integ.tok")" "T 1000 T 4999000 ")

# 12. Live: a reader follows the open segment while the writer runs
L=$W/live.svcd
SVCD_INTERVAL=100ms "$gen" "$L" ramp --live 5 > "$L.out" 2> "$L.err" &
wp=$!; pids="$pids $wp"
k=0; while [ ! -f "$L/cache" ] && [ $k -lt 250 ]; do k=$((k+1)); sleep 0.02; done
sleep 0.12
"$svcd" export-events "$L" --parts > "$W/live1.ev" 2> "$W/live1.err"; rc1=$?
"$svcd" cache "$L" > "$W/live.cache" 2>&1
sleep 0.15
"$svcd" export-events "$L" --parts > "$W/live2.ev" 2> "$W/live2.err"; rc2=$?
"$svcd" export-events "$L" > "$W/live3.ev" 2> "$W/live3.err"; rc3=$?
alive=$(kill -0 $wp 2>/dev/null; echo $?)
wait_w $wp; rc=$?
# (what an export has before its last T line: its complete steps)
steps_of() { awk '/^T /{n = NR} {l[NR] = $0} END {for (i = 1; i < n; ++i) print l[i]}' "$1"; }
n1=$(grep -c '^T ' "$W/live1.ev"); n2=$(grep -c '^T ' "$W/live2.ev"); n3=$(grep -c '^T ' "$W/live3.ev")
check "12: live: two exports while the writer runs (exits $rc1 $rc2, $n1 then $n2 steps of 101)" \
    $([ "$rc1 $rc2 $alive" = "0 0 0" ] && [ "$n1" -ge 2 ] && [ "$n2" -gt "$n1" ] && [ "$n2" -lt 101 ]; echo $?)
steps_of "$W/live1.ev" > "$W/live1.steps"
check "12: live: the earlier is a prefix of the later up to its last complete step" \
    $([ -s "$W/live1.steps" ] && head -c "$(wc -c < "$W/live1.steps")" "$W/live2.ev" | cmp -s - "$W/live1.steps"; echo $?)
steps_of "$W/live2.ev" > "$W/live2.steps"
check "12: live: the whole replay takes in the open segment too (exit $rc3, $n3 steps)" \
    $([ $rc3 = 0 ] && [ "$n3" -ge "$n2" ] && head -c "$(wc -c < "$W/live2.steps")" "$W/live3.ev" | cmp -s - "$W/live2.steps"; echo $?)
check "12: live: svcd cache shows the open segment ($(grep '^open' "$W/live.cache"))" \
    $(grep -q '^open      segment [0-9]*, [0-9]* bytes committed through t [0-9]* (open)$' "$W/live.cache"; echo $?)
check "12: live: the writer ends (exit $rc, $(cat "$L.out")), sealed by the interval" \
    $([ $rc = 0 ] && grep -q '^steps=101 seals=[0-9]*$' "$L.out" && [ "$(sed 's/.*seals=//' "$L.out")" -ge 3 ]; echo $?)
"$svcd" export-events "$L" -o "$W/live.ev" 2> /dev/null
check "12: live: afterwards the export equals the ramp golden, and the store checks" \
    $(cmp -s "$W/live.ev" "$G/ams-ramp.events" && "$svcd" check "$L" > /dev/null 2>&1; echo $?)

# A reader racing the seals: exports while a writer takes a step every
# ms and seals every 10 ms (about 2 s, 200 seals).  Each must succeed (a
# segment sealed between a reader's two looks at the store is read as
# saved, or left out) and be a prefix of the last one up to its last
# complete step
L=$W/race.svcd
SVCD_INTERVAL=10ms "$gen" "$L" burst --live 1 > "$L.out" 2> "$L.err" &
wp=$!; pids="$pids $wp"
k=0; while [ ! -f "$L/cache" ] && [ $k -lt 250 ]; do k=$((k+1)); sleep 0.02; done
bad=0; n=0
while kill -0 $wp 2>/dev/null && [ $n -lt 150 ]; do
    n=$((n+1))
    "$svcd" export-events "$L" --parts > "$W/race.$n.ev" 2> "$W/race.$n.err" || { bad=$((bad+1)); cat "$W/race.$n.err"; }
    "$svcd" export-events "$L" > "$W/race.w$n.ev" 2> "$W/race.w$n.err" || { bad=$((bad+1)); cat "$W/race.w$n.err"; }
done
# (The writer gets 2 minutes: at every seal it looks at each file of the
# cache directory, which by now holds some 11000 of the stores above --
# about 7 ms a seal here.  On a busy machine that passes the 10 ms of the
# interval, every step then seals, and the 2007 steps take over 30 s
# instead of 5.)
wait_w $wp 6000; rc=$?
"$svcd" export-events "$L" -o "$W/race.ev" 2> /dev/null
notpre=0
for f in "$W"/race.[0-9]*.ev "$W"/race.w[0-9]*.ev; do
    steps_of "$f" > "$W/race.steps"
    head -c "$(wc -c < "$W/race.steps")" "$W/race.ev" | cmp -s - "$W/race.steps" || notpre=$((notpre+1))
done
check "12: live: $n pairs of exports racing a seal every 10 ms: $bad failed, $notpre not a prefix of the end (writer exit $rc, $(cat "$L.out"))" \
    $([ "$bad $notpre $rc" = "0 0 0" ] && [ $n -ge 20 ] && cmp -s "$W/race.ev" "$G/ams-burst.events"; echo $?)

# 13. Bytes that are not committed are not read: the writer stops inside
# step 50 (500 ns), its values in the log
H=$W/held.svcd
"$gen" "$H" ramp --hold-at 50 > "$H.out" 2> "$H.err" &
wp=$!; pids="$pids $wp"
k=0; while ! grep -q '^held$' "$H.out" 2>/dev/null && [ $k -lt 250 ]; do k=$((k+1)); sleep 0.02; done
"$svcd" export-events "$H" --parts > "$W/held1.ev" 2> "$W/held1.err"; rc1=$?
check "13: held: the export ends with the step at 490 ns (exit $rc1, $(grep '^T ' "$W/held1.ev" | tail -1), $(grep -c '^T ' "$W/held1.ev") steps)" \
    $([ $rc1 = 0 ] && [ "$(grep '^T ' "$W/held1.ev" | tail -1)" = "T 49 -8 S" ] && [ "$(grep -c '^T ' "$W/held1.ev")" = 50 ] \
      && head -c "$(wc -c < "$W/held1.ev")" "$G/ams-ramp.events" | cmp -s - "$W/held1.ev"; echo $?)
check "13: held: the open segment has a base, no segment is saved ($("$B/store2" open "$H"))" \
    $("$B/store2" open "$H" | grep -q '^open 0 committed [1-9][0-9]* base 0:0 -9$' && [ ! -s "$H/manifest" ]; echo $?)
check "13: held: nvc_parts --events on the live store (exit $("$B/nvc_parts" --events "$H" > /dev/null 2>&1; echo $?))" \
    $("$B/nvc_parts" --events "$H" > /dev/null 2>&1; echo $?)
: > "$H.go"
wait_w $wp; rc=$?
"$svcd" export-events "$H" -o "$W/held.ev" 2> /dev/null
check "13: held: after it goes on (exit $rc) the export equals the ramp golden" $([ $rc = 0 ] && cmp -s "$W/held.ev" "$G/ams-ramp.events"; echo $?)

# A step that records nothing still moves the time reached, also when the
# open segment is empty: tri sealed at every step, stopped inside the
# step after the one without values (14.5 us)
# (the writer saves its segments itself, at the seal: forked savers can
# still be writing when it says it is held, and segment 14 has to be there)
H=$W/held2.svcd
SVCD_NOFORK=1 "$gen" "$H" tri --seal-steps 1 --hold-at 16 > "$H.out" 2> "$H.err" &
wp=$!; pids="$pids $wp"
k=0; while ! grep -q '^held$' "$H.out" 2>/dev/null && [ $k -lt 250 ]; do k=$((k+1)); sleep 0.02; done
"$svcd" cache "$H" > "$W/held2.cache" 2>&1
"$svcd" export-events "$H" --parts > "$W/held2.ev" 2> /dev/null; rc1=$?
check "13: held after a step without values: the open segment is empty, the time reached is that step's ($(grep '^open' "$W/held2.cache"))" \
    $(grep -qx 'open      segment 15, 0 bytes committed through t 14500000 (open)' "$W/held2.cache"; echo $?)
check "13: ... and the export ends with the step before it (exit $rc1, $(grep '^T ' "$W/held2.ev" | tail -1))" \
    $([ $rc1 = 0 ] && [ "$(grep '^T ' "$W/held2.ev" | tail -1)" = "T 14 -6 S" ] \
      && head -c "$(wc -c < "$W/held2.ev")" "$G/ams-tri.events" | cmp -s - "$W/held2.ev"; echo $?)
: > "$H.go"
wait_w $wp; rc=$?
check "13: ... it goes on (exit $rc) to the tri golden" $([ $rc = 0 ] && "$svcd" export-events "$H" | cmp -s - "$G/ams-tri.events"; echo $?)

# 14. Cut records: every length of a log either replays (to a prefix of
# the whole replay) or is "truncated", nothing else
for c in widths select burst; do
    "$B/nvc_parts" --truncate "$W/$c.svcd" > "$W/$c.trunc" 2>&1; rc=$?
    check "14: $c: $(tail -1 "$W/$c.trunc")" $([ $rc = 0 ] && grep -q '^truncate: [0-9]* lengths, [0-9]* replayed, [0-9]* truncated$' "$W/$c.trunc"; echo $?)
done
"$B/nvc_parts" --truncate "$here/rust/tests/data/select.svcd" > "$W/v1.trunc" 2>&1; rc=$?
check "14: the format 1 fixture select.svcd (r1 records): $(tail -1 "$W/v1.trunc")" $(eq $rc 0)

# 17. (not in the spec's list) Corners of the writer helper, each with
# the text it must give
S=$W/late.svcd
"$gen" "$S" late > "$S.out" 2>&1; rc=$?
"$svcd" export-events "$S" > "$W/late.ev" 2>&1
cat > "$W/late.want" <<'EOF'
svcd-events 1
unit 1e-9
var 1 real 0 - top.a
var 2 real 0 A top.b
var 3 real 0 - top.c
var 4 other 0 - top.n
T 0 0 F
S 1 0000000000000000 408f400000000000 0 0 # 0 1000
U 2
U 3
V 4 bxxxx
T 1 -6 S
S 1 3ff0000000000000 408f400000000000 1 -6 # 1 1000
T 2 -6 S
S 1 4000000000000000 408f400000000000 2 -6 # 2 1000
V 4 b0010
T 3 -6 S
S 1 4008000000000000 408f400000000000 3 -6 # 3 1000
V 4 b0011
L 2 3ff8000000000000 # 1.5
T 4 -6 S
S 1 4010000000000000 408f400000000000 4 -6 # 4 1000
V 4 b0100
S 2 4000000000000000 bff0000000000000 4 -6 # 2 -1
T 5 -6 S
S 1 4014000000000000 408f400000000000 5 -6 # 5 1000
V 4 bxxxx
T 55 -7 E
EOF
check "17: late: not recorded until its first value, nothing made up; a step visited twice is one step; an M_OFF waits for a later time (exit $rc)" \
    $([ $rc = 0 ] && cmp -s "$W/late.ev" "$W/late.want" && "$svcd" check "$S" > /dev/null 2>&1; echo $?)
check "17: late: by parts too, and with a seal at every step" \
    $("$svcd" export-events "$S" --parts | cmp -s - "$W/late.want" && SVCD_NOFORK=1 "$gen" "$W/late1.svcd" late --seal-steps 1 > /dev/null 2>&1 \
      && "$svcd" check "$W/late1.svcd" > /dev/null 2>&1 && "$svcd" export-events "$W/late1.svcd" --parts | cmp -s - "$W/late.want" \
      && "$svcd" export-events "$W/late1.svcd" | cmp -s - "$W/late.want"; echo $?)
check "17: late: the end the us segment cannot hold is alone in a segment of ns ($(mani "$S" | tail -1))" \
    $([ "$(mani "$S" | tail -1 | cut -d' ' -f1-5)" = "000001.seg 1 5500 5500 5" ] \
      && "$svcd" info "$S" | grep -qx 'units     1 us x 1 segment, 1 ns x 1'; echo $?)
check "17: late: eval of the variable that never had a value: $("$svcd" eval "$S" 4500ns c)" \
    $(eq "$("$svcd" eval "$S" 4500ns c) / $("$svcd" eval "$S" 4500ns b)" \
         "top.c 7ff8000000000002 nan U / top.b 3fffffff79c842fa 1.9999994999999999 S 4 -6"; echo $?)
S=$W/span.svcd
"$gen" "$S" span > "$S.out" 2>&1; rc=$?
"$svcd" export-events "$S" > "$W/span.ev" 2>&1
cat > "$W/span.want" <<'EOF'
svcd-events 1
unit 1e-9
var 1 real 0 - top.v
T 7 -21 F
L 1 3ff0000000000000 # 1
T 18446744073709551623 -21 S
S 1 4008000000000000 3ff0000000000000 18446744073709551623 -21 # 3 1
T 36893488147419103238 -21 S
L 1 4000000000000000 # 2
T 55340232221128654862 -21 S
L 1 4010000000000000 # 4
EOF
# (7; 2^64 + 7; 2 x 2^64 + 6; 3 x 2^64 + 14: the middle two share a segment)
check "17: span: a step 2^64 ticks after the base starts a segment, one 2^64 - 1 after it stays (exit $rc, $(grep -c . "$S/manifest") segments: $(mani "$S" | cut -d' ' -f5 | tr '\n' ' '))" \
    $([ $rc = 0 ] && cmp -s "$W/span.ev" "$W/span.want" && "$svcd" check "$S" > /dev/null 2>&1 && [ "$(grep -c . "$S/manifest")" = 3 ] \
      && "$svcd" export-events "$S" --parts | cmp -s - "$W/span.want"; echo $?)
"$gen" "$W/errors.svcd" errors > "$W/errors.out" 2>&1; rc=$?
grep '^FAIL' "$W/errors.out"
check "17: errors: every call that must be refused is ($(tail -1 "$W/errors.out"))" \
    $([ $rc = 0 ] && grep -q '^errors: 4[0-9] passed, 0 failed (nvcw: the end is before the time reached' "$W/errors.out"; echo $?)
"$svcd" export-events "$W/errors.svcd" > "$W/errors.ev" 2>&1
cat > "$W/errors.want" <<'EOF'
svcd-events 1
unit 1e-9
var 1 real 0 - top.u.r
var 2 other 0 - top.n
T 1 -8 F
L 1 4008000000000000 # 3
V 2 b1111111111111111111111111111111111111111111111111111111111111111
T 2 -8 S
V 2 b0000000000000000000000000000000000000000000000000000000000000101
EOF
check "17: errors: the store is valid up to the last step ended, also after a close that was refused" \
    $(cmp -s "$W/errors.ev" "$W/errors.want" && "$svcd" check "$W/errors.svcd" > /dev/null 2>&1; echo $?)

# A variable selected out is off from the end of that step, not of the
# visit: when the same time is given again (after a seal, in another
# unit) its values are the step's and are recorded, so the log holds the
# state the step ends with.  v, s and n go off at 20 ns and get values in
# two more visits of 20 ns; q is selected back in the second.
S=$W/revisit.svcd
"$gen" "$S" revisit > "$S.out" 2>&1; rc=$?
"$svcd" export-events "$S" > "$W/revisit.ev" 2>&1
cat > "$W/revisit.want" <<'EOF'
svcd-events 1
unit 1e-9
var 1 real 0 - top.v
var 2 real 0 - top.s
var 3 other 0 - top.n
var 4 real 0 - top.q
T 1 -8 F
L 1 3ff0000000000000 # 1
S 2 3ff0000000000000 412e848000000000 1 -8 # 1 1000000
V 3 b00000001
L 4 3fd0000000000000 # 0.25
T 2 -8 S
L 1 400c000000000000 # 3.5
S 2 4008000000000000 413e848000000000 2 -8 # 3 2000000
V 3 b00000011
T 3 -8 S
L 4 3fe0000000000000 # 0.5
U 1
U 2
V 3 bxxxxxxxx
T 4 -8 S
L 1 4010000000000000 # 4
S 2 4008000000000000 413e848000000000 2 -8 # 3 2000000
V 3 b00000100
EOF
"$svcd" check "$S" > "$W/revisit.check" 2>&1; rcc=$?
check "17: revisit: selected out, a seal, the same time again with values: they are the step's (exit $rc; check: $(cat "$W/revisit.check"))" \
    $([ "$rc $rcc" = "0 0" ] && cmp -s "$W/revisit.ev" "$W/revisit.want" && [ "$(grep -c . "$S/manifest")" = 4 ]; echo $?)
check "17: revisit: by parts the same, and the exact and the token replays agree with themselves by parts" \
    $("$svcd" export-events "$S" --parts | cmp -s - "$W/revisit.want" && "$B/nvc_parts" --events "$S" > /dev/null 2>&1 \
      && "$B/nvc_parts" "$S" > /dev/null 2>&1; echo $?)
r=""
for cut in no-seal seal-steps=1 seal-steps=2; do
    C=$W/revisit-$cut.svcd
    SVCD_NOFORK=1 "$gen" "$C" revisit --$(echo $cut | tr = ' ') > /dev/null 2>&1; rc=$?
    r="$r$cut=$([ $rc = 0 ] && "$svcd" check "$C" > /dev/null 2>&1 && "$svcd" export-events "$C" | cmp -s - "$W/revisit.want" \
        && "$svcd" export-events "$C" --parts | cmp -s - "$W/revisit.want" && "$B/nvc_parts" --events "$C" > /dev/null 2>&1; echo $?)/$(grep -c . "$C/manifest") "
done
check "17: revisit: without the seals, sealed at every step, at every second (result/segments: $r)" \
    $(eq "$r" "no-seal=0/3 seal-steps=1=0/7 seal-steps=2=0/5 ")
# Several segments in one replay.  Segments 1 and 2 are each only more of
# the step at 20 ns, which the replay of segment 0 passes whole: a replay
# that starts at 1 passes nothing for either (not 3.5 for v with no time
# before it), and with segment 3 just that one's steps.  nvc_parts
# compares ranges from every segment with the segments alone, events and
# tokens, in each cut.
cat > "$W/revisit.r3.want" <<'EOF'
T 0:30 -9 1
E 4 0 3fe0000000000000 0000000000000000 0:0 0
E 1 2 7ff8000000000002 0000000000000000 0:0 0
E 2 2 7ff8000000000002 0000000000000000 0:0 0
V 3 bxxxxxxxx
T 0:40 -9 1
E 1 0 4010000000000000 0000000000000000 0:0 0
E 2 1 4008000000000000 413e848000000000 0:20 -9
V 3 b00000100
EOF
r="1+1=[$("$B/nvc_parts" --range "$S" 1 1 2>&1 | tr '\n' ';')] 2+1=[$("$B/nvc_parts" --range "$S" 2 1 2>&1 | tr '\n' ';')] 1+2=[$("$B/nvc_parts" --range "$S" 1 2 2>&1 | tr '\n' ';')]"
check "17: revisit: a replay of segments 1 and 2 at once passes what they pass alone, nothing ($r)" \
    $(eq "$r" "1+1=[] 2+1=[] 1+2=[]")
"$B/nvc_parts" --range "$S" 1 3 > "$W/revisit.r3" 2>&1; rc=$?
"$B/nvc_parts" --range "$S" 3 1 > "$W/revisit.r1" 2>&1; rc1=$?
check "17: revisit: ... and of segments 1 to 3 the steps of segment 3 (exits $rc $rc1)" \
    $([ "$rc $rc1" = "0 0" ] && cmp -s "$W/revisit.r3" "$W/revisit.r3.want" && cmp -s "$W/revisit.r1" "$W/revisit.r3.want"; echo $?)
r=""
for cut in "" -no-seal -seal-steps=1 -seal-steps=2; do
    "$B/nvc_parts" --events "$W/revisit$cut.svcd" > "$W/revisit$cut.xparts" 2>&1; rc=$?
    "$B/nvc_parts" "$W/revisit$cut.svcd" > "$W/revisit$cut.tparts" 2>&1; rc1=$?
    r="$r${cut:--default}=$rc/$rc1/$(cat "$W/revisit$cut.xparts" "$W/revisit$cut.tparts" | grep -c '^== range') "
done
check "17: revisit: ranges of segments are their segments in every cut (events/tokens/ranges that differ: $r)" \
    $(eq "$r" "-default=0/0/0 -no-seal=0/0/0 -seal-steps=1=0/0/0 -seal-steps=2=0/0/0 ")
# (25 ns: 3.0 + 2e6 x 5e-9 by section 4; 35 ns: off since the step at 30 ns)
r="$("$svcd" eval "$S" 20ns v) / $("$svcd" eval "$S" 25ns s) / $("$svcd" eval "$S" 35ns v q | tr '\n' ';')"
check "17: revisit: eval at the step, after it, and once off: $r" \
    $([ "$r" = "top.v 400c000000000000 3.5 L / top.s 4008147ae147ae14 3.0099999999999998 S 2 -8 / top.v 7ff8000000000002 nan U;top.q 3fe0000000000000 0.5 L;" ] \
      && [ "$("$svcd" eval "$S" 25ns --from-start)" = "$("$svcd" eval "$S" 25ns)" ]; echo $?)
# (v 1.0, 2.0, 3.0, 3.5 and 4.0 when selected back; s three slopes and the
# PAST one; q 0.25, once more when selected back with its M_OFF only due,
# 0.5; n 1, 2, 3 and 4 when selected back.  v's 4.0 and n's 4 at 30 ns are
# not records.)
# No keyframe has a variable off: v, s and n get their M_OFF at the end of
# the step at 30 ns and are selected back at 40 ns, with no seal between.
# Sealed at every step, the keyframe at 30 ns has the three.
r=$("$svcd" info "$S" | grep -E '^(changes|not recorded|reals)' | tr '\n' ';')
check "17: revisit: what the log holds: $r" \
    $(eq "$r" "changes   16 of 4 variables in 4 time steps, 6 delta cycles;not recorded: 3 spans (0 keyframes with an off-bitmap);reals     3 variables (0 low-precision): 12 events, 4 with a slope; narrow: 12 levels, 4 slopes;")
r=$("$svcd" info "$W/revisit-seal-steps=1.svcd" | grep -E '^(segments|changes|not recorded|reals)' | tr '\n' ';')
check "17: revisit: ... the same sealed at every step, where one keyframe has variables off: $r" \
    $(eq "$r" "segments  7;changes   16 of 4 variables in 4 time steps, 6 delta cycles;not recorded: 3 spans (1 keyframe with an off-bitmap);reals     3 variables (0 low-precision): 12 events, 4 with a slope; narrow: 12 levels, 4 slopes;")
"$svcd" export-vcd "$S" -o "$W/revisit.vcd" 2> /dev/null
r=$(awk '/^#/{on = ($1 == "#20")} on' "$W/revisit.vcd" | tr '\n' ' ')
check "17: revisit: the VCD has the step's last values at 20 ns ($r)" $(eq "$r" '#20 r3.5 ! r3 " b00000011 # ')

# The 64 bits of the store unit.  A time of 2^64 - 1 store units or more
# has no 64-bit number (t_first, t_last, the commits, tokens, a VCD):
# svcd_nvcw refuses to write one; the last time that fits is read as it is.
S=$W/limit.svcd
"$gen" "$S" limit > "$S.out" 2>&1; rc=$?
grep '^FAIL' "$S.out"
check "17: limit: the writer refuses a time of 2^64 - 1 store units or more, and such an end ($(tail -1 "$S.out"))" \
    $([ $rc = 0 ] && grep -qx 'limit: 9 passed, 0 failed (nvcw: the end is beyond 64 bits of the store unit)' "$S.out"; echo $?)
"$svcd" export-vcd "$S" -o "$W/limit.vcd" 2> "$W/limit.vcd.err"; rc=$?
r="$("$svcd" export-events "$S" | grep '^T' | tr '\n' ';') $(grep '^#' "$W/limit.vcd" | tr '\n' ';') $("$B/nvc_parts" "$S" -v | sed -n '/^== segment-wise/q;p' | grep '^T' | tr '\n' ';')"
check "17: limit: the store is valid without an end; 2^64 - 2 units is a time like any other for tokens and a VCD (exit $rc: $r)" \
    $([ $rc = 0 ] && "$svcd" check "$S" > /dev/null 2>&1 && "$B/nvc_parts" "$S" > /dev/null 2>&1 \
      && [ "$r" = "T 1 0 F;T 18446744073709551614 -15 S; #1000000000000000;#18446744073709551614; T 1000000000000000;T 18446744073709551614;" ]; echo $?)
# A store that has such times all the same (written by hand: 1 ns, steps
# at 1 s, 2 x 10^10 s, 3 x 10^10 s, the end at 4 x 10^10 s): the exact
# readers read it, the 64-bit ones say why they do not
S=$W/beyond.svcd
"$gen" "$S" beyond > "$S.out" 2>&1; rc=$?
"$svcd" export-events "$S" > "$W/beyond.ev" 2>&1
r=$(grep '^T' "$W/beyond.ev" | tr '\n' ';')
check "17: beyond: times past 2^64 store units: export-events is exact, whole and by parts, and the store checks (exit $rc: $r)" \
    $([ $rc = 0 ] && [ "$r" = "T 1 0 F;T 20000000000 0 S;T 30000000000 0 S;T 40000000000 0 E;" ] && "$svcd" check "$S" > /dev/null 2>&1 \
      && "$svcd" export-events "$S" --parts | cmp -s - "$W/beyond.ev" && "$B/nvc_parts" --events "$S" > /dev/null 2>&1 \
      && [ "$("$svcd" eval "$S" 25000000000s)" = "top.v 4000000000000000 2 L" ]; echo $?)
"$B/nvc_parts" "$S" > /dev/null 2> "$W/beyond.tok.err"; rc=$?
"$B/nvc_parts" --tokens-of "$S" 0 > /dev/null 2> "$W/beyond.tok0.err"; rc0=$?
check "17: beyond: the token API refuses it, whole and by segment (exits $rc $rc0): $(cat "$W/beyond.tok0.err")" \
    $([ "$rc $rc0" = "2 2" ] \
      && grep -qx 'nvc_parts: whole: replay: this store has times beyond 64 bits of its unit (use svcd_nvc_xreplay)' "$W/beyond.tok.err" \
      && grep -qx 'nvc_parts: replay: this store has times beyond 64 bits of its unit (use svcd_nvc_xreplay)' "$W/beyond.tok0.err"; echo $?)
"$svcd" export-vcd "$S" -o "$W/beyond.vcd" 2> "$W/beyond.vcd.err"; rc=$?
check "17: beyond: export-vcd refuses it and writes no file (exit $rc): $(cat "$W/beyond.vcd.err")" \
    $([ $rc = 1 ] && [ ! -e "$W/beyond.vcd" ] \
      && grep -qx 'svcd: export-vcd: this store has times beyond 64 bits of its unit (use svcd export-events)' "$W/beyond.vcd.err"; echo $?)
# ... and in the open segment of a running writer, where only the replay
# itself can find it: a step beyond, or the end alone
for c in beyond-open beyond-end-open; do
    O=$W/$c.svcd
    "$gen" "$O" $c > "$O.out" 2> "$O.err" &
    wp=$!; pids="$pids $wp"
    k=0; while ! grep -q '^held$' "$O.out" 2>/dev/null && [ $k -lt 250 ]; do k=$((k+1)); sleep 0.02; done
    r=$("$svcd" export-events "$O" --parts 2>&1 | grep '^T' | tr '\n' ';')
    r2=$("$svcd" export-events "$O" 2>&1 | grep '^T' | tr '\n' ';')
    "$B/nvc_parts" "$O" > /dev/null 2> "$W/$c.tok.err"; rc=$?
    [ $c = beyond-open ] && mid='T 20000000000 0 S;T 30000000000 0 S;' || mid='T 2 0 S;T 3 0 S;'
    check "17: $c: export-events reads the open segment ($r), the token API stops (exit $rc): $(cat "$W/$c.tok.err")" \
        $([ $rc = 2 ] && [ "$r" = "T 1 0 F;${mid}T 40000000000 0 E;" ] && [ "$r2" = "$r" ] \
          && "$B/nvc_parts" --events "$O" > /dev/null 2>&1 \
          && grep -qx 'nvc_parts: open segment: replay: this store has times beyond 64 bits of its unit (use svcd_nvc_xreplay)' "$W/$c.tok.err"; echo $?)
    : > "$O.go"
    wait_w $wp
done

# No reading entry point needs an error buffer: each one called with err
# NULL on a store that reads, and on one the replay refuses
want_ok="names 0;schema_info 0;vcd_header 0;var_of_handles 0;count 0;verify 0;replay 0;replay_segments 0;xreplay 0;xreplay_segments 0;xreplay_segments_past -1;xreplay_tail_past -1;seg_end -1;reals_at 0;export_vcd 0;export_events 0;export_events_parts 0;short 0 0 terminated;"
want_bad="names 0;schema_info 0;vcd_header 0;var_of_handles 0;count -1;verify -1;replay -1;replay_segments -1;xreplay -1;xreplay_segments -1;xreplay_segments_past -1;xreplay_tail_past -1;seg_end -1;reals_at -1;export_vcd -1;export_events -1;export_events_parts -1;short -1 -1 terminated;"
r=$("$B/nvc_parts" --null-err "$W/select.svcd" 2> /dev/null | tr '\n' ';')
check "17: no error buffer: every reading entry point on select returns what it does with one" $(eq "$r" "$want_ok")
"$gen" "$W/nullerr-bad.svcd" bad-form > /dev/null 2>&1
r=$("$B/nvc_parts" --null-err "$W/nullerr-bad.svcd" 2> /dev/null | tr '\n' ';')
check "17: no error buffer: on a store whose log is refused $(echo "$r" | tr ';' '\n' | grep -c -- ' -1') calls fail, none crashes" $(eq "$r" "$want_bad")

# F_REAL stays valid under r2 with its r1 meaning: a raw double per record,
# a level; the same value again is a repeat
"$gen" "$W/freal.svcd" freal > /dev/null 2>&1; rc=$?
"$svcd" export-events "$W/freal.svcd" --reals > "$W/freal.ev" 2>&1
cat > "$W/freal.want" <<'EOF'
svcd-events 1
unit 1e-9
var 1 real 0 - top.a
var 2 real 0 - top.r
T 0 0 F
L 1 0000000000000000 # 0
L 2 0000000000000000 # 0
T 1 -9 S
L 1 3fe0000000000000 # 0.5
T 2 -9 S
L 1 3ff0000000000000 # 1
L 2 3fc999999999999a # 0.20000000000000001
T 3 -9 S
L 1 3ff8000000000000 # 1.5
L 2 3fd3333333333334 # 0.30000000000000004
EOF
"$svcd" export-vcd "$W/freal.svcd" -o "$W/freal.vcd" 2> "$W/freal.vcd.err"
check "17: freal: an F_REAL variable in an r2 store: exact levels, repeats dropped; check, eval, VCD tokens (exit $rc)" \
    $([ $rc = 0 ] && cmp -s "$W/freal.ev" "$W/freal.want" && "$svcd" check "$W/freal.svcd" > /dev/null 2>&1 \
      && [ "$("$svcd" eval "$W/freal.svcd" 3ns r)" = "top.r 3fd3333333333334 0.30000000000000004 L" ] \
      && [ "$(grep -c '^r0.3 "$' "$W/freal.vcd")" = 1 ] && [ ! -s "$W/freal.vcd.err" ] \
      && "$B/nvc_parts" --events "$W/freal.svcd" > /dev/null 2>&1; echo $?)
# A writer that commits bytes of an r2 log before it has set the segment's
# time base: a reader says so, and reads nothing of it
O=$W/bad-open-base.svcd
"$gen" "$O" bad-open-base > "$O.out" 2> "$O.err" &
wp=$!; pids="$pids $wp"
k=0; while ! grep -q '^held$' "$O.out" 2>/dev/null && [ $k -lt 250 ]; do k=$((k+1)); sleep 0.02; done
"$svcd" export-events "$O" --parts > "$W/bad-open-base.ev" 2> "$W/bad-open-base.ev.err"; rc=$?
check "17: bad-open-base: bytes committed without a time base (exit $rc, $(cat "$W/bad-open-base.ev.err"); $("$B/store2" open "$O"))" \
    $([ $rc = 1 ] && grep -qx 'svcd: replay: the open segment has no time base' "$W/bad-open-base.ev.err" \
      && ! grep -q '^T ' "$W/bad-open-base.ev" && "$B/store2" open "$O" | grep -q '^open 0 committed [1-9][0-9]* base none$'; echo $?)
# ... also when the caller gives no error buffer, or one of 8 bytes (the
# export looks at how the tail replay failed, not at its text)
"$B/nvc_parts" --null-err "$O" > "$W/bad-open-base.null" 2> /dev/null; rc=$?
r=$(grep -E '^(replay_tail|xreplay_tail|export_events|short)' "$W/bad-open-base.null" | tr '\n' ';')
check "17: bad-open-base: export-events without an error buffer returns -1 (exit $rc: $r)" \
    $([ $rc = 0 ] && [ "$r" = "replay_tail -1;xreplay_tail -1;xreplay_tail_past -1;export_events -1;export_events_parts -1;short -1 -1 terminated;" ]; echo $?)
: > "$O.go"
wait_w $wp

# 15. Format 1 stores stay readable (the fixtures of the Rust crate, made
# by nvc and the v1 tests): the VCD exported equals the one the v1 svcd of
# 39c22d3c exported (tests/golden/v1-*.vcd)
for f in types select; do
    F=$here/rust/tests/data/$f.svcd
    "$svcd" info "$F" > "$W/v1-$f.info" 2>&1
    check "15: $f.svcd: info says format 1, records r1, and no unit" \
        $(grep -qx 'format    1, records r1' "$W/v1-$f.info" && ! grep -q '^units* ' "$W/v1-$f.info" \
          && ! grep -q '^reals' "$W/v1-$f.info" && ! grep -q '^time .*(' "$W/v1-$f.info"; echo $?)
    check "15: $f.svcd: svcd check" $("$svcd" check "$F" > /dev/null 2>&1; echo $?)
    "$svcd" export-vcd "$F" -o "$W/v1-$f.vcd" 2> "$W/v1-$f.err"; rc=$?
    check "15: $f.svcd: export-vcd is byte-identical to the v1 export (exit $rc)" \
        $([ $rc = 0 ] && cmp -s "$W/v1-$f.vcd" "$G/v1-$f.vcd"; echo $?)
    "$svcd" export-events "$F" -o "$W/v1-$f.ev" 2> "$W/v1-$f.ev.err"; rc=$?
    "$svcd" export-events "$F" --parts -o "$W/v1-$f.evp" 2>> "$W/v1-$f.ev.err"; rc2=$?
    check "15: $f.svcd: export-events, whole and by parts (exits $rc $rc2, $(grep -c . "$W/v1-$f.ev") lines)" \
        $([ "$rc $rc2" = "0 0" ] && cmp -s "$W/v1-$f.ev" "$W/v1-$f.evp" && [ "$(sed -n 2p "$W/v1-$f.ev")" = "unit -" ]; echo $?)
    check "15: $f.svcd: nvc_parts and nvc_parts --events" \
        $("$B/nvc_parts" "$F" > /dev/null 2>&1 && "$B/nvc_parts" --events "$F" > /dev/null 2>&1; echo $?)
done
# types.svcd has a real (t1.r, 0.5 per 5 ns step): exact doubles, no text
# in between; times with the header's unit (1 fs)
E=$W/v1-types.ev
check "15: types.svcd: export-events lists exact doubles ($(grep -c '^L 4 ' "$E") L lines of t1.r, times $(grep '^T ' "$E" | sed -n 2p))" \
    $(grep -qx 'var 4 real 0 - t1.r' "$E" && grep -qx 'L 4 3fe0000000000000 # 0.5' "$E" && grep -qx 'L 4 4004000000000000 # 2.5' "$E" \
      && [ "$(grep '^T ' "$E" | sed -n 2p)" = "T 5 -9 S" ] && ! grep -q '^V 4 ' "$E"; echo $?)
check "15: select.svcd: not recorded shows as it did (x tokens; it has no reals)" \
    $(grep -q '^V [0-9]* bxxxxxxxx$' "$W/v1-select.ev" && ! grep -q '^[LSU] ' "$W/v1-select.ev"; echo $?)

# 16. Refusals.  A later format; a head that does not fit its magic; a
# damaged head; segments that do not fit the schema.
S=$W/store.svcd
R=$W/ref.svcd
copy "$S" "$R"; poke "$R/schema" 8 '\003'
"$svcd" info "$R" > "$W/ref3.out" 2> "$W/ref3.err"; rc=$?
check "16: schema version 3: svcd info exits 1 ($(cat "$W/ref3.err"))" \
    $([ $rc = 1 ] && [ ! -s "$W/ref3.out" ] \
      && grep -qx "svcd: $R is a format 3 store; this svcd reads formats 1 to 2 (update svcd)" "$W/ref3.err"; echo $?)
"$svcd" check "$R" > /dev/null 2> "$W/ref3c.err"; rc=$?
check "16: ... and svcd check (exit $rc)" $([ $rc = 1 ] && grep -q 'is a format 3 store' "$W/ref3c.err"; echo $?)
copy "$S" "$R"; poke "$R/schema" 8 '\001'
"$svcd" info "$R" > /dev/null 2> "$W/ref1.err"; rc=$?
check "16: format 2 magic with version 1 ($(cat "$W/ref1.err"))" \
    $([ $rc = 1 ] && grep -qx "svcd: $R/schema: format 2 magic with version 1 (damaged)" "$W/ref1.err"; echo $?)
copy "$here/rust/tests/data/types.svcd" "$R"; poke "$R/schema" 8 '\002'
"$svcd" info "$R" > /dev/null 2> "$W/ref12.err"; rc=$?
check "16: format 1 magic with version 2 ($(cat "$W/ref12.err"))" \
    $([ $rc = 1 ] && grep -qx "svcd: $R/schema: format 1 magic with version 2 (damaged)" "$W/ref12.err"; echo $?)
copy "$S" "$R"; poke "$R/schema" 32 '\050'
"$svcd" info "$R" > /dev/null 2> "$W/refh.err"; rc=$?
check "16: a head shorter than 48 ($(cat "$W/refh.err"))" \
    $([ $rc = 1 ] && grep -qx "svcd: $R/schema is damaged" "$W/refh.err"; echo $?)
copy "$S" "$R"; poke "$R/schema" 40 '\003\000\000\000'
"$svcd" info "$R" > /dev/null 2> "$W/refu.err"; rc=$?
check "16: a store unit of 10^3 s ($(cat "$W/refu.err"))" \
    $([ $rc = 1 ] && grep -qx "svcd: $R/schema is damaged" "$W/refu.err"; echo $?)
copy "$S" "$R"; poke "$R/schema" 36 '\000\000\000\000'; poke "$R/schema" 40 '\003\000\000\000'
check "16: ... which means nothing when no unit is declared (multiplier 0): opens, info has no unit line" \
    $("$svcd" info "$R" > "$W/refu0.out" 2>&1 && ! grep -q '^unit ' "$W/refu0.out"; echo $?)
# A head longer than 48 (what a later format 2.x may write): its length is
# taken from the file
copy "$S" "$R"
{ head -c 48 "$S/schema"; printf '\252\252\252\252\252\252\252\252'; tail -c +49 "$S/schema"; } > "$R/schema"
poke "$R/schema" 32 '\070'
check "16: a head of 56 bytes: the dialect and the blob are found after it" \
    $("$svcd" info "$R" > "$W/refl.out" 2>&1 && grep -qx 'dialect   test' "$W/refl.out" \
      && grep -qx 'unit      10 ns' "$W/refl.out" && "$B/store2" read "$R" 2>&1 | grep -q 'FAIL: the schema file.s bytes' \
      && [ "$("$B/store2" read "$R" 2>&1 | grep -c '^FAIL')" = 1 ]; echo $?)
copy "$S" "$R"; poke "$R/schema" 0 'SVCDSCH9'
"$svcd" info "$R" > /dev/null 2> "$W/refm.err"; rc=$?
check "16: another magic ($(cat "$W/refm.err"))" \
    $([ $rc = 1 ] && grep -qx "svcd: $R/schema missing or not a schema" "$W/refm.err"; echo $?)
copy "$S" "$R"; : > "$R/schema.new"; head -c 20 "$R/schema" > "$R/schema.new"; mv "$R/schema.new" "$R/schema"
"$svcd" info "$R" > /dev/null 2> "$W/reft.err"; rc=$?
check "16: a schema cut inside its head ($(cat "$W/reft.err"))" \
    $([ $rc = 1 ] && grep -qx "svcd: $R/schema is damaged" "$W/reft.err"; echo $?)
copy "$S" "$R"; head -c 52 "$S/schema" > "$R/schema"
"$svcd" info "$R" > /dev/null 2> "$W/reft2.err"; rc=$?
check "16: a schema cut inside its blob ($(cat "$W/reft2.err"))" \
    $([ $rc = 1 ] && grep -qx "svcd: $R/schema is damaged" "$W/reft2.err"; echo $?)
# A segment of another format than the schema's: left out, and check says which
copy "$S" "$R"; poke "$R/000002.seg" 8 '\001'
"$svcd" check "$R" > "$W/refs.out" 2> "$W/refs.err"; rc=$?
check "16: a segment head with version 1: svcd check names it ($(cat "$W/refs.err"))" \
    $([ $rc = 1 ] && grep -qx "svcd: $R: 000002.seg has format 1, the schema says 2" "$W/refs.err"; echo $?)
# (the segments are 0, 1, ... as far as they are there: index i is segment
# i, so the three after the one left out are not read as segments 2 to 4)
"$svcd" info "$R" > "$W/refs.info" 2> /dev/null; rc=$?
check "16: ... info opens the store without it (exit $rc): the segments before it, and it says what is after ($(grep '^gap' "$W/refs.info"))" \
    $([ $rc = 0 ] && grep -qx 'segments  2' "$W/refs.info" \
      && grep -qx 'gap       no segment 2: 3 segment files after it are not read (svcd check)' "$W/refs.info"; echo $?)
copy "$S" "$R"; poke "$R/000005.seg" 8 '\003'; poke "$R/000000.seg" 8 '\007'
"$svcd" check "$R" > /dev/null 2> "$W/refs2.err"; rc=$?
check "16: two such segments: the first is named ($(cat "$W/refs2.err"))" \
    $([ $rc = 1 ] && grep -qx "svcd: $R: 000000.seg has format 7, the schema says 2" "$W/refs2.err"; echo $?)
copy "$S" "$R"; poke "$R/000003.seg" 56 '\001\000\000\000'
"$svcd" check "$R" > /dev/null 2> "$W/refs3.err"; rc=$?
check "16: a segment time unit of 10 s ($(cat "$W/refs3.err"))" \
    $([ $rc = 1 ] && grep -qx "svcd: $R: 000003.seg is damaged (no such segment time unit)" "$W/refs3.err"; echo $?)
copy "$here/rust/tests/data/types-seg.svcd" "$R"; poke "$R/000001.seg" 8 '\002'
"$svcd" check "$R" > /dev/null 2> "$W/refs4.err"; rc=$?
check "16: a format 2 segment in a format 1 store ($(cat "$W/refs4.err"))" \
    $([ $rc = 1 ] && grep -qx "svcd: $R: 000001.seg has format 2, the schema says 1" "$W/refs4.err"; echo $?)
# What a format 1 head has in its reserved words is not a base
copy "$here/rust/tests/data/types-seg.svcd" "$R"; poke "$R/000001.seg" 40 '\377\377\377\377\377\377\377\377\001\002\003\004\005\006\007\010\011\000\000\000\001\000\000\000'
"$svcd" check "$R" > "$W/refs5.out" 2>&1; rc=$?
"$svcd" export-vcd "$R" -o "$W/refs5.vcd" 2>/dev/null
"$svcd" export-vcd "$here/rust/tests/data/types-seg.svcd" -o "$W/types-seg.vcd" 2>/dev/null
check "16: a format 1 segment with bytes in its reserved words reads as before ($(cat "$W/refs5.out"))" \
    $([ $rc = 0 ] && [ -s "$W/refs5.vcd" ] && cmp -s "$W/refs5.vcd" "$W/types-seg.vcd"; echo $?)

# The same on an r2 store, and records this svcd does not read
copy "$W/ramp.svcd" "$R"; poke "$R/schema" 8 '\003'
"$svcd" info "$R" > "$W/refr3.out" 2> "$W/refr3.err"; rc=$?
check "16: ramp with schema version 3: svcd info exits 1 ($(cat "$W/refr3.err"))" \
    $([ $rc = 1 ] && [ ! -s "$W/refr3.out" ] \
      && grep -qx "svcd: $R is a format 3 store; this svcd reads formats 1 to 2 (update svcd)" "$W/refr3.err"; echo $?)
copy "$W/tri.svcd" "$R"; poke "$R/000003.seg" 8 '\001'
"$svcd" check "$R" > /dev/null 2> "$W/refr1.err"; rc=$?
check "16: tri with a segment head of version 1: svcd check names it ($(cat "$W/refr1.err"))" \
    $([ $rc = 1 ] && grep -qx "svcd: $R: 000003.seg has format 1, the schema says 2" "$W/refr1.err"; echo $?)
"$gen" "$W/bad-records.svcd" bad-records > /dev/null 2>&1
"$svcd" info "$W/bad-records.svcd" > "$W/badrec.out" 2> "$W/badrec.err"; rc=$?
check "16: bad-records: svcd info says so ($(cat "$W/badrec.err"))" \
    $(grep -qx 'svcd: schema: nvc records r3; this svcd reads r1 and r2 (update svcd)' "$W/badrec.err" && grep -qx 'format    2' "$W/badrec.out"; echo $?)
for cmd in check export-events eval; do
    # (eval takes a time)
    "$svcd" $cmd "$W/bad-records.svcd" $([ $cmd = eval ] && echo 1ns) > "$W/badrec2.out" 2> "$W/badrec2.err"; rc=$?
    check "16: bad-records: svcd $cmd refuses it (exit $rc)" \
        $([ $rc = 1 ] && grep -q 'nvc records r3; this svcd reads r1 and r2' "$W/badrec2.err" && [ ! -s "$W/badrec2.out" ]; echo $?)
done
# r2 records need a format 2 store with a unit of 1 x 10^n s; an analog
# variable needs r2 records
copy "$W/ramp.svcd" "$R"; poke "$R/schema" 36 '\012'
"$svcd" check "$R" > /dev/null 2> "$W/refmul.err"; rc=$?
check "16: r2 records with a store unit of 10 fs ($(cat "$W/refmul.err"))" \
    $([ $rc = 1 ] && grep -qx 'svcd: schema: r2 records need a store unit of 1 x 10^n s' "$W/refmul.err"; echo $?)
copy "$W/ramp.svcd" "$R"; poke "$R/schema" 36 '\000'
"$svcd" check "$R" > /dev/null 2> "$W/refnou.err"; rc=$?
check "16: r2 records without a store unit ($(cat "$W/refnou.err"))" \
    $([ $rc = 1 ] && grep -qx 'svcd: schema: r2 records need a store unit of 1 x 10^n s' "$W/refnou.err"; echo $?)
# What svcd check finds in an r2 store, each in a store written by hand
# (tests/ams_gen.c); the ones the replay itself refuses are refused by
# every reader.  (MESSAGE is the library's; the tool puts its "svcd: "
# before it, as before every message it prints)
bad() { # CASE MESSAGE [replay]
    "$gen" "$W/$1.svcd" $1 > /dev/null 2>&1; rcg=$?
    "$svcd" check "$W/$1.svcd" > /dev/null 2> "$W/$1.err"; rc=$?
    check "16: $1: svcd check fails (exits $rcg $rc): $(cat "$W/$1.err")" $([ "$rcg $rc" = "0 1" ] && grep -qx "svcd: $2" "$W/$1.err"; echo $?)
    "$svcd" export-events "$W/$1.svcd" > /dev/null 2> "$W/$1.ev.err"; rc=$?
    if [ "${3:-}" = replay ]; then
        check "16: $1: ... and export-events (exit $rc)" $([ $rc = 1 ] && grep -qx "svcd: $2" "$W/$1.ev.err"; echo $?)
    else
        check "16: $1: ... while export-events reads it (exit $rc)" $(eq $rc 0)
    fi
}
bad bad-analog-r1 'schema: bad variable description' replay
bad bad-past-late 'segment 0: a PAST time is not a recorded time (variable 0)'
bad bad-past-unit 'segment 0: a PAST time is not a recorded time (variable 0)'
bad bad-kf-time "segment 0: keyframe time is not the segment's end"
bad bad-kf-state 'segment 0 (variable 0): replay does not reach the keyframe'
bad bad-kf-event 'segment 0 (variable 0): replay does not reach the keyframe'
bad bad-base 'segment 1: the base is before the end of the segment before'
bad bad-form 'log: bad analog form' replay
bad bad-zero-slope 'log: bad analog form' replay
bad bad-r1-time 'log: r1 time record in an r2 log' replay
bad bad-span "log: time beyond the segment's span" replay
bad bad-varint 'log: bad varint' replay
bad bad-delta 'log: bad varint' replay
# Damage inside an r2 log is found by svcd check (stored raw, so the byte
# poked is a byte of the log: the block hash says so)
SVCD_ZSTD=0 "$gen" "$W/ramp-raw.svcd" ramp > /dev/null 2>&1
copy "$W/ramp-raw.svcd" "$R"; poke "$R/000000.seg" 300 '\377'
"$svcd" check "$R" > /dev/null 2> "$W/refdmg.err"; rc=$?
check "16: a byte changed in a segment's log: svcd check fails ($(cat "$W/refdmg.err"))" $(eq $rc 1)

# 18. (not in the spec's list) A store that is being written: `svcd eval`
# and `svcd info` take in what is committed in the open segment, and eval
# refuses a time the run has not reached instead of carrying the last
# saved event on.  tri held inside the step at 18 us: two segments saved
# (to 7 us, to 14.5 us), the steps at 15, 16 and 17 us in the open one.
# The writer saves its segments itself, at the seal: forked savers can
# still be writing when it says it is held (a segment that is being saved
# is not one of the store's yet: section 20 has that, with held_f)
held() { h_nofork=1; held_start "$@"; }
held_f() { h_nofork=0; held_start "$@"; }
held_start() { # STORE CASE ARGS...: start the writer, wait until it holds
    h_s=$1; shift
    SVCD_NOFORK=$h_nofork "$gen" "$h_s" "$@" > "$h_s.out" 2> "$h_s.err" &
    wp=$!; pids="$pids $wp"
    k=0; while ! grep -q '^held$' "$h_s.out" 2>/dev/null && [ $k -lt 250 ]; do k=$((k+1)); sleep 0.02; done
}
# eval both ways: "LINES|exit|stderr" of each must be the same
both() { # STORE TIME
    b1=$("$svcd" eval "$1" "$2" 2> "$W/both.err"); b1="$b1|$?|$(cat "$W/both.err")"
    b2=$("$svcd" eval "$1" "$2" --from-start 2> "$W/both.err"); b2="$b2|$?|$(cat "$W/both.err")"
    [ "$b1" = "$b2" ] && echo "$b1" || echo "DIFFER: $b1 / $b2"
}
H=$W/run-tri.svcd
held "$H" tri --hold-at 19
r=$(both "$H" 16500ns | tr '\n' ' ')
check "18: running: eval at 16.5 us reads the open segment: $r" \
    $(eq "$r" "top.tri 3fe8000000000000 0.75 S 16 -6 top.saw 3fe0000000000000 0.5 S 16 -6|0| ")
bad=0
for t in 0 3us 7500ns 14us 14500ns 14700ns 15us 16500ns 16999999ps 17us; do
    [ "$(both "$H" $t)" = "$("$svcd" eval "$W/tri.svcd" $t)|0|" ] || { bad=$((bad+1)); echo "at $t: $(both "$H" $t)"; }
done
check "18: running: at ten times up to the time reached (17 us), in each segment and the open one: what the finished store gives ($bad differ)" $(eq $bad 0)
r=$(both "$H" 17001ns)
check "18: running: a time after the time reached is refused: $r" \
    $(eq "$r" "|1|svcd: eval: 17.001us is after the time the run has reached (17us): not known yet")
r=$(both "$H" 18us)
check "18: running: ... also the time of the step being written (not committed)" \
    $(eq "$r" "|1|svcd: eval: 18us is after the time the run has reached (17us): not known yet")
"$svcd" info "$H" > "$W/run-tri.info" 2>&1
check "18: running: info: the open segment, the time reached, the counts with it ($(grep '^open' "$W/run-tri.info"); $(grep '^time' "$W/run-tri.info"))" \
    $(grep -qx 'segments  2' "$W/run-tri.info" \
      && grep -qx 'open      segment 2, [1-9][0-9]* bytes committed through t 17000000 (open)' "$W/run-tri.info" \
      && grep -qx 'time      0 .. 17000000  (0s .. 17us)' "$W/run-tri.info" \
      && grep -qx 'units     1 us x 3 segments (the last is the open one)' "$W/run-tri.info" \
      && grep -qx 'changes   54 of 3 variables in 18 time steps, 18 delta cycles (with the open segment)' "$W/run-tri.info" \
      && grep -qx 'reals     2 variables (0 low-precision): 36 events, 36 with a slope; narrow: 36 levels, 36 slopes' "$W/run-tri.info" \
      && grep -q '^run .*(running, ' "$W/run-tri.info"; echo $?)
# The same run read where its open segment cannot be (no cache: as from
# another host): the saved segments end at 14.5 us, and the run is not
# finished
r=$(SVCD_CACHE=0 "$svcd" eval "$H" 16500ns 2>&1); rc=$?
check "18: running, the open segment out of reach: refused after the last seal (exit $rc): $r" \
    $([ $rc = 1 ] && [ "$r" = "svcd: eval: 16.5us is after the end of the last saved segment (14.5us); the run is not finished and its open segment cannot be read from here" ]; echo $?)
check "18: ... while 14.5 us and before are read" \
    $([ "$(SVCD_CACHE=0 "$svcd" eval "$H" 14500ns 2>&1)" = "$("$svcd" eval "$W/tri.svcd" 14500ns)" ] \
      && [ "$(SVCD_CACHE=0 "$svcd" eval "$H" 3us --from-start 2>&1)" = "$("$svcd" eval "$W/tri.svcd" 3us)" ]; echo $?)
: > "$H.go"
wait_w $wp; rc=$?
infos "$H" > "$W/run-tri.info2"
check "18: finished (exit $rc): info is the golden's, eval after the end gives the last events as before" \
    $([ $rc = 0 ] && cmp -s "$W/run-tri.info2" "$G/ams-tri.info" && ! "$svcd" info "$H" | grep -q '^open\|open segment\|^gap' \
      && [ "$(both "$H" 17001ns)" = "$("$svcd" eval "$W/tri.svcd" 17001ns)|0|" ] \
      && [ "$(both "$H" 7s)" = "$("$svcd" eval "$W/tri.svcd" 7s)|0|" ] && [ -n "$("$svcd" eval "$W/tri.svcd" 7s)" ]; echo $?)

# No segment saved yet: ramp held inside step 50 (500 ns), 50 steps
# committed
H=$W/run-ramp.svcd
held "$H" ramp --hold-at 50
r=$(both "$H" 15ns)
check "18: running, nothing saved: eval at 15 ns: $r" $(eq "$r" "top.ramp 3fd8000000000000 0.375 S 1 -8|0|")
check "18: running, nothing saved: at the time reached (490 ns) what the finished store gives" \
    $(eq "$(both "$H" 490ns)" "$("$svcd" eval "$W/ramp.svcd" 490ns)|0|")
r=$(both "$H" 495ns)
check "18: running, nothing saved: after it: $r" \
    $(eq "$r" "|1|svcd: eval: 495ns is after the time the run has reached (490ns): not known yet")
"$svcd" info "$H" > "$W/run-ramp.info" 2>&1
check "18: running, nothing saved: info ($(grep '^changes' "$W/run-ramp.info"))" \
    $(grep -qx 'segments  0' "$W/run-ramp.info" \
      && grep -qx 'open      segment 0, [1-9][0-9]* bytes committed through t 490000000 (open)' "$W/run-ramp.info" \
      && grep -qx 'time      0 .. 490000000  (0s .. 490ns)' "$W/run-ramp.info" \
      && grep -qx 'units     1 ns x 1 segment (the last is the open one)' "$W/run-ramp.info" \
      && grep -qx 'changes   50 of 1 variables in 50 time steps, 50 delta cycles (with the open segment)' "$W/run-ramp.info" \
      && grep -qx 'reals     1 variable (0 low-precision): 50 events, 50 with a slope; narrow: 50 levels, 50 slopes' "$W/run-ramp.info"; echo $?)
: > "$H.go"
wait_w $wp; rc=$?
check "18: ... finished (exit $rc): the golden's info" $([ $rc = 0 ] && infos "$H" | cmp -s - "$G/ams-ramp.info"; echo $?)

# A step that recorded nothing moves the time reached: tri sealed at every
# step, held inside the step after the one without values (14.5 us).  The
# open segment is empty; its time says how far the run is
H=$W/run-tri1.svcd
held "$H" tri --seal-steps 1 --hold-at 16
check "18: running, an empty open segment: 14.5 us is reached ($(both "$H" 14500ns | tr '\n' ' '))" \
    $(eq "$(both "$H" 14500ns)" "$("$svcd" eval "$W/tri.svcd" 14500ns)|0|")
r=$(both "$H" 14501ns)
check "18: running, an empty open segment: 14.501 us is not: $r" \
    $(eq "$r" "|1|svcd: eval: 14.501us is after the time the run has reached (14.5us): not known yet")
"$svcd" info "$H" > "$W/run-tri1.info" 2>&1
check "18: running, an empty open segment: info ($(grep '^time' "$W/run-tri1.info"))" \
    $(grep -qx 'segments  15' "$W/run-tri1.info" \
      && grep -qx 'open      segment 15, 0 bytes committed through t 14500000 (open)' "$W/run-tri1.info" \
      && grep -qx 'time      0 .. 14500000  (0s .. 14.5us)' "$W/run-tri1.info" \
      && grep -qx 'units     1 us x 15 segments' "$W/run-tri1.info" \
      && grep -qx 'changes   45 of 3 variables in 15 time steps, 15 delta cycles (with the open segment)' "$W/run-tri1.info"; echo $?)
: > "$H.go"
wait_w $wp

# Nothing committed at all: held inside the first step
H=$W/run-start.svcd
held "$H" ramp --hold-at 0
r=$(both "$H" 0)
check "18: running, at its start: eval says so: $r" \
    $(eq "$r" "|1|svcd: eval: nothing is recorded yet (the run is at its start)")
"$svcd" info "$H" > "$W/run-start.info" 2>&1
check "18: running, at its start: info has the open segment and no time ($(grep '^open' "$W/run-start.info"))" \
    $(grep -qx 'segments  0' "$W/run-start.info" \
      && grep -qx 'open      segment 0, 0 bytes committed through t 0 (open)' "$W/run-start.info" \
      && ! grep -q '^time' "$W/run-start.info" \
      && grep -qx 'changes   0 of 1 variables in 0 time steps, 0 delta cycles (with the open segment)' "$W/run-start.info"; echo $?)
: > "$H.go"
wait_w $wp

# 19. (not in the spec's list) A segment file after a number that has
# none: the segments are 0, 1, ... as far as they are there.  The savers
# of a running writer finish out of order, so readers see this for a
# moment; here it stays.  tri without its third segment: what is read is
# what the store cut after its second segment holds, not segment 3 taken
# for segment 2
P=$W/gap.svcd; Q=$W/gap-cut.svcd
copy "$W/tri.svcd" "$P"; rm -f "$P/000002.seg"
copy "$W/tri.svcd" "$Q"; rm -f "$Q"/00000[2-5].seg
"$svcd" export-events "$Q" > "$W/gap-cut.ev" 2> /dev/null
"$svcd" export-events "$P" > "$W/gap.ev" 2> "$W/gap.ev.err"; rc=$?
"$svcd" export-events "$P" --parts > "$W/gap.evp" 2> /dev/null; rcp=$?
check "19: a gap: export-events ends before it, whole and by parts ($(grep -c '^T ' "$W/gap.ev") steps), and says so (exits $rc $rcp): $(cat "$W/gap.ev.err")" \
    $([ "$rc $rcp" = "1 1" ] && [ "$(grep -c '^T ' "$W/gap.ev")" = 15 ] && cmp -s "$W/gap.ev" "$W/gap-cut.ev" && cmp -s "$W/gap.evp" "$W/gap-cut.ev" \
      && [ "$(cat "$W/gap.ev.err")" = "svcd: export-events: segment 2 is missing: the export ends before it (3 later segment files are not read)" ]; echo $?)
"$B/nvc_parts" "$P" -v > "$W/gap.parts" 2>&1; rc=$?
"$B/nvc_parts" "$Q" -v > "$W/gap-cut.parts" 2>&1
check "19: a gap: the token replays, whole and by segment, agree and are the cut store's (exit $rc, $(grep -c '^T' "$W/gap.parts") steps: 15 each, 2 segments)" \
    $([ $rc = 0 ] && [ "$(grep -c '^T' "$W/gap.parts")" = 30 ] && grep -qx '== segment-wise (2)' "$W/gap.parts" \
      && cmp -s "$W/gap.parts" "$W/gap-cut.parts"; echo $?)
"$svcd" check "$P" > /dev/null 2> "$W/gap.check.err"; rc=$?
check "19: a gap: svcd check (exit $rc): $(cat "$W/gap.check.err")" \
    $([ $rc = 1 ] && [ "$(cat "$W/gap.check.err")" = "svcd: $P: segment 2 missing" ]; echo $?)
"$svcd" info "$P" > "$W/gap.info" 2>&1
check "19: a gap: info: $(grep '^gap' "$W/gap.info")" \
    $(grep -qx 'segments  2' "$W/gap.info" && grep -qx 'time      0 .. 14500000  (0s .. 14.5us)' "$W/gap.info" \
      && grep -qx 'gap       no segment 2: 3 segment files after it are not read (svcd check)' "$W/gap.info" \
      && grep -qx 'changes   45 of 3 variables in 15 time steps, 15 delta cycles' "$W/gap.info"; echo $?)
r=$(both "$P" 20us)
check "19: a gap: eval after the segments that are there is refused: $r" \
    $(eq "$r" "|1|svcd: eval: 20us is after the end of segment 1 (14.5us), and segment 2 is missing (3 later segment files are there)")
check "19: a gap: eval within them is the store's" $(eq "$(both "$P" 14500ns)" "$("$svcd" eval "$W/tri.svcd" 14500ns)|0|")
"$svcd" export-vcd "$P" -o "$W/gap.vcd" 2> "$W/gap.vcd.err"; rc=$?
"$svcd" export-vcd "$Q" -o "$W/gap-cut.vcd" 2> /dev/null
check "19: a gap: export-vcd (exit $rc) writes the cut store's file and says so" \
    $([ $rc = 1 ] && cmp -s "$W/gap.vcd" "$W/gap-cut.vcd" \
      && grep -qx 'svcd: export-vcd: segment 2 is missing: the export ends before it (3 later segment files are not read)' "$W/gap.vcd.err"; echo $?)
# A segment that goes on with the step the one before the gap ended in is
# not taken for the next one: revisit's segments 1 and 2 both continue the
# step at 20 ns that segment 0 ends with; without segment 1 the replay of
# segment 0 must not fold segment 2 into it
P=$W/gap-rev.svcd; Q=$W/gap-rev-cut.svcd
copy "$W/revisit.svcd" "$P"; rm -f "$P/000001.seg"
copy "$W/revisit.svcd" "$Q"; rm -f "$Q"/00000[1-9].seg
"$svcd" export-events "$Q" > "$W/gap-rev-cut.ev" 2> /dev/null
"$svcd" export-events "$P" > "$W/gap-rev.ev" 2> /dev/null; rc=$?
check "19: a gap before a continuation segment: the step is not continued from it (exit $rc, $(at "$W/gap-rev.ev" "2 -8" | sed -n 2p))" \
    $([ $rc = 1 ] && cmp -s "$W/gap-rev.ev" "$W/gap-rev-cut.ev" && at "$W/gap-rev.ev" "2 -8" | grep -qx 'L 1 4000000000000000 # 2' \
      && "$svcd" export-events "$W/revisit.svcd" | grep -qx 'L 1 400c000000000000 # 3.5'; echo $?)
# ... and with the segment back the store is whole
cp "$W/tri.svcd/000002.seg" "$W/gap.svcd/"
check "19: the gap filled: the golden, and svcd check" \
    $("$svcd" export-events "$W/gap.svcd" 2> /dev/null | cmp -s - "$G/ams-tri.events" && "$svcd" check "$W/gap.svcd" > /dev/null 2>&1 \
      && ! "$svcd" info "$W/gap.svcd" | grep -q '^gap'; echo $?)

# 20. (not in the spec's list) A segment that is sealed and still being
# saved: its file is not there yet, and the open segment is the one
# behind it.  One look has both, so `svcd eval` and `svcd info` go as far
# as the run has got, not as far as its last seal.  tri held inside the
# step at 18 us, the saver of segment 1 held before it writes: segment 0
# saved (to 7 us), segment 1 sealed (to 14.5 us), the steps at 15, 16 and
# 17 us committed in segment 2
saved() { # STORE N: wait until N segment files are there
    k=0; while [ "$(ls "$1" 2>/dev/null | grep -c '\.seg$')" != "$2" ] && [ $k -lt 500 ]; do k=$((k+1)); sleep 0.02; done
}
H=$W/save-tri.svcd
held_f "$H" tri --hold-at 19 --hold-save 1
saved "$H" 1
bad=0
for t in 0 3us 7500ns 8us 14us 14500ns 14700ns 15us 16500ns 16999999ps 17us; do
    [ "$(both "$H" $t)" = "$("$svcd" eval "$W/tri.svcd" $t)|0|" ] || { bad=$((bad+1)); echo "at $t: $(both "$H" $t)"; }
done
check "20: a segment being saved: at eleven times up to the time reached (17 us), in the saved segment, the one being saved and the open one: what the finished store gives ($bad differ)" $(eq $bad 0)
r=$(both "$H" 17001ns)
check "20: being saved: the time reached is the open segment's, not the seal's: $r" \
    $(eq "$r" "|1|svcd: eval: 17.001us is after the time the run has reached (17us): not known yet")
"$svcd" info "$H" > "$W/save-tri.info" 2>&1
check "20: being saved: info: the sealed segment, the open one behind it, the time reached and the counts with both ($(grep '^sealed' "$W/save-tri.info"); $(grep '^time' "$W/save-tri.info"))" \
    $(grep -qx 'segments  1' "$W/save-tri.info" \
      && grep -qx 'sealed    segment 1, [1-9][0-9]* bytes through t 14500000 (being saved)' "$W/save-tri.info" \
      && grep -qx 'open      segment 2, [1-9][0-9]* bytes committed through t 17000000 (open)' "$W/save-tri.info" \
      && grep -qx 'time      0 .. 17000000  (0s .. 17us)' "$W/save-tri.info" \
      && grep -qx 'units     1 us x 3 segments (the last is the open one)' "$W/save-tri.info" \
      && grep -qx 'changes   54 of 3 variables in 18 time steps, 18 delta cycles (with the open segment)' "$W/save-tri.info" \
      && grep -qx 'reals     2 variables (0 low-precision): 36 events, 36 with a slope; narrow: 36 levels, 36 slopes' "$W/save-tri.info" \
      && ! grep -q '^gap' "$W/save-tri.info" && [ "$(grep -c '^sealed\|^open' "$W/save-tri.info")" = 2 ]; echo $?)
r=$(SVCD_CACHE=0 "$svcd" eval "$H" 16500ns 2>&1); rc=$?
check "20: being saved, read without the cache: the saved segment only (exit $rc): $r" \
    $([ $rc = 1 ] && [ "$r" = "svcd: eval: 16.5us is after the end of the last saved segment (7us); the run is not finished and its open segment cannot be read from here" ]; echo $?)
"$svcd" export-events "$H" > "$W/save-tri.ev" 2> /dev/null; rc=$?
# (the exports read the segment being saved and stop there: at least its
# 15 steps)
check "20: being saved: export-events is the start of the golden (exit $rc, $(grep -c '^T ' "$W/save-tri.ev") steps)" \
    $([ $rc = 0 ] && [ "$(grep -c '^T ' "$W/save-tri.ev")" -ge 15 ] \
      && head -c "$(wc -c < "$W/save-tri.ev")" "$G/ams-tri.events" | cmp -s - "$W/save-tri.ev"; echo $?)
# The saver goes on: segment 1 is a segment, nothing else has changed
: > "$H.save"
saved "$H" 2
"$svcd" info "$H" > "$W/save-tri.info2" 2>&1
check "20: saved: info has two segments and the same open one ($(grep '^open' "$W/save-tri.info2"))" \
    $(grep -qx 'segments  2' "$W/save-tri.info2" && ! grep -q '^sealed\|^gap' "$W/save-tri.info2" \
      && [ "$(grep -E '^(open|time|units|changes|reals) ' "$W/save-tri.info2")" = "$(grep -E '^(open|time|units|changes|reals) ' "$W/save-tri.info")" ] \
      && [ "$(both "$H" 16500ns)" = "$("$svcd" eval "$W/tri.svcd" 16500ns)|0|" ] \
      && [ "$(both "$H" 17001ns)" = "|1|svcd: eval: 17.001us is after the time the run has reached (17us): not known yet" ]; echo $?)
: > "$H.go"
wait_w $wp; rc=$?
check "20: finished (exit $rc): the golden's info and events" \
    $([ $rc = 0 ] && infos "$H" | cmp -s - "$G/ams-tri.info" && "$svcd" export-events "$H" 2> /dev/null | cmp -s - "$G/ams-tri.events"; echo $?)

# A segment saved ahead of the one being saved: held inside the step at
# 25 us, segment 2 (to 22 us) is saved while the saver of segment 1 is
# held, segment 3 is open with the steps at 23 and 24 us
H=$W/save-tri2.svcd
held_f "$H" tri --hold-at 26 --hold-save 1
saved "$H" 2
k=0; while ! "$svcd" info "$H" 2> /dev/null | grep -q '^sealed    segment 2, .* (saved)$' && [ $k -lt 250 ]; do k=$((k+1)); sleep 0.02; done
"$svcd" info "$H" > "$W/save-tri2.info" 2>&1
check "20: saved ahead: info: $(grep '^sealed\|^open' "$W/save-tri2.info" | tr '\n' ';')" \
    $(grep -qx 'segments  1' "$W/save-tri2.info" && [ -f "$H/000002.seg" ] && [ ! -f "$H/000001.seg" ] \
      && grep -qx 'sealed    segment 1, [1-9][0-9]* bytes through t 14500000 (being saved)' "$W/save-tri2.info" \
      && grep -qx 'sealed    segment 2, [1-9][0-9]* bytes through t 22000000 (saved)' "$W/save-tri2.info" \
      && grep -qx 'open      segment 3, [1-9][0-9]* bytes committed through t 24000000 (open)' "$W/save-tri2.info" \
      && grep -qx 'time      0 .. 24000000  (0s .. 24us)' "$W/save-tri2.info" \
      && grep -qx 'units     1 us x 4 segments (the last is the open one)' "$W/save-tri2.info" \
      && grep -qx 'changes   75 of 3 variables in 25 time steps, 25 delta cycles (with the open segment)' "$W/save-tri2.info" \
      && ! grep -q '^gap' "$W/save-tri2.info"; echo $?)
bad=0
for t in 7us 14700ns 15us 22us 22500ns 23us 24us; do
    [ "$(both "$H" $t)" = "$("$svcd" eval "$W/tri.svcd" $t)|0|" ] || { bad=$((bad+1)); echo "at $t: $(both "$H" $t)"; }
done
check "20: saved ahead: at seven times in the four segments: what the finished store gives ($bad differ)" $(eq $bad 0)
r=$(both "$H" 24001ns)
check "20: saved ahead: after the time reached: $r" \
    $(eq "$r" "|1|svcd: eval: 24.001us is after the time the run has reached (24us): not known yet")
: > "$H.save"; : > "$H.go"
wait_w $wp; rc=$?
check "20: ... finished (exit $rc): the golden's events" $([ $rc = 0 ] && "$svcd" export-events "$H" 2> /dev/null | cmp -s - "$G/ams-tri.events"; echo $?)

# An empty open segment behind the one being saved: tri sealed at every
# step, the saver of segment 14 (the step at 14 us) held, the writer held
# inside the step after the one without values (14.5 us)
H=$W/save-tri1.svcd
held_f "$H" tri --seal-steps 1 --hold-at 16 --hold-save 14
saved "$H" 14
"$svcd" info "$H" > "$W/save-tri1.info" 2>&1
check "20: an empty open segment behind one being saved: info ($(grep '^time' "$W/save-tri1.info"))" \
    $(grep -qx 'segments  14' "$W/save-tri1.info" \
      && grep -qx 'sealed    segment 14, [1-9][0-9]* bytes through t 14000000 (being saved)' "$W/save-tri1.info" \
      && grep -qx 'open      segment 15, 0 bytes committed through t 14500000 (open)' "$W/save-tri1.info" \
      && grep -qx 'time      0 .. 14500000  (0s .. 14.5us)' "$W/save-tri1.info" \
      && grep -qx 'changes   45 of 3 variables in 15 time steps, 15 delta cycles (with the open segment)' "$W/save-tri1.info"; echo $?)
check "20: ... 14 us (in the segment being saved) and 14.5 us are read, 14.501 us is not yet: $(both "$H" 14501ns)" \
    $([ "$(both "$H" 14us)" = "$("$svcd" eval "$W/tri.svcd" 14us)|0|" ] \
      && [ "$(both "$H" 14500ns)" = "$("$svcd" eval "$W/tri.svcd" 14500ns)|0|" ] \
      && [ "$(both "$H" 14501ns)" = "|1|svcd: eval: 14.501us is after the time the run has reached (14.5us): not known yet" ]; echo $?)
: > "$H.save"; : > "$H.go"
wait_w $wp; rc=$?
check "20: ... finished (exit $rc): the golden's events" $([ $rc = 0 ] && "$svcd" export-events "$H" 2> /dev/null | cmp -s - "$G/ams-tri.events"; echo $?)

# 21. (not in the spec's list) `svcd info` of a run that is going on is
# of one look: on its `time` line the end in store units is the exact
# end's (two looks, a step apart, gave "0 .. 14000000  (0s .. 14.5us)"),
# and the end never goes back from one info to the next -- also not
# while a segment is being saved.  integ, a step (1 ps = 1000 fs) every
# ms, sealed every 1000 steps, polled until it ends
H=$W/poll-integ.svcd
"$gen" "$H" integ --live 1 > "$H.out" 2> "$H.err" &
wp=$!; pids="$pids $wp"
: > "$W/poll.times"
while kill -0 $wp 2>/dev/null; do "$svcd" info "$H" 2> /dev/null | grep '^time ' >> "$W/poll.times"; done
wait $wp; rc=$?
# "time      0 .. 1234000  (0s .. 1.234ns)": $4 the end in fs, $7 the exact end
awk '{ x = $7; sub(/\)$/, "", x); u = x; sub(/^[0-9.]+/, "", u); v = x + 0
       f = u == "s" ? 1e15 : u == "ms" ? 1e12 : u == "us" ? 1e9 : u == "ns" ? 1e6 : u == "ps" ? 1e3 : u == "fs" ? 1 : -1
       if (f < 0 || sprintf("%.0f", v * f) != $4) { two++; if (two < 4) print "two ends: " $0 }
       if ($4 + 0 < last) { back++; if (back < 4) print "back: " $0 " after " last }
       last = $4 + 0; if ($4 != prev) moved++; prev = $4 }
     END { printf "%d %d %d %d\n", NR, two, back, moved }' "$W/poll.times" > "$W/poll.out"
grep -v '^[0-9 ]*$' "$W/poll.out"
set -- $(tail -1 "$W/poll.out")
check "21: a run going on: $1 infos, $4 different ends: $2 with two ends on the time line, $3 going back (writer exit $rc, $(cat "$H.out"))" \
    $([ "$2 $3 $rc" = "0 0 0" ] && [ "$1" -ge 200 ] && [ "$4" -ge 100 ] \
      && "$svcd" info "$H" | grep -qx 'time      0 .. 4999000  (0s .. 4.999ns)'; echo $?)

echo "run-ams: $pass passed, $fail failed"
[ $fail = 0 ]
