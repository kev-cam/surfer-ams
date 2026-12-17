#!/bin/sh
# SPDX-License-Identifier: GPL-3.0-or-later
# svcd diff: the first divergence of two runs (svcd_diff.h).  tests/diff_gen.c
# writes a small run and variants of it, each with a known difference: a
# clock edge moved by 2 ns, a jump of 1 mV, a slope 1% steeper (the lines
# part between two events: the time is where they crossed the tolerance),
# an earlier end, a signal more, a signal of another kind, a span not
# recorded.  Each pair is compared whole and with a segment per step (the
# result must not depend on how the runs were cut up), with the tolerances
# that hide each difference and those that do not.
#
# tests/run-diff.sh [WORK]   (without WORK: a directory of its own, removed)
set -u
here=$(cd "$(dirname "$0")/.." && pwd)
if [ $# -ge 1 ]; then W=$1; own=; else W=$(mktemp -d); own=1; fi
mkdir -p "$W"; W=$(cd "$W" && pwd)
B=${SVCD_BUILD:-$here/build}
svcd=$B/svcd
gen=$B/diff_gen
[ -x "$gen" ] && [ -x "$svcd" ] || { echo "run-diff: build first (smak build/svcd build/diff_gen)" >&2; exit 2; }
unset SVCD_INDEX SVCD_SEGMENT SVCD_INTERVAL SVCD_CACHE SVCD_CTL SVCD_PAUSE SVCD_RECORD SVCD_DEFER SVCD_ZSTD SVCD_NOFORK SVCD_SAVERS SVCD_SYNC SVCD_RAW
export SVCD_CACHE_DIR=$W/shm
fails=0
ok() { echo "ok   $1"; }
bad() { echo "FAIL $1"; fails=$((fails + 1)); }
done_() { [ -n "$own" ] && rm -rf "${W:?}"; }
trap done_ EXIT

for v in base edge jump drift drift2 short extra kind off spike spikejump s:base s:noise s:tone; do
    case $v in s:*) v=s${v#s:} sp=--spectrum ;; *) sp= ;; esac
    rm -rf "${W:?}/$v" "${W:?}/$v.1"
    "$gen" "$W/$v" "${v#${sp:+s}}" $sp >/dev/null && "$gen" "$W/$v.1" "${v#${sp:+s}}" $sp --seal-steps 1 >/dev/null ||
        { echo "run-diff: diff_gen $v failed" >&2; exit 1; }
done

# expect NAME RC FIRST-LINE -- A B [OPTIONS]: svcd diff A B OPTIONS exits RC
# and prints FIRST-LINE first; A and B are taken whole and with a segment
# per step (B.1), both ways round
expect() {
    name=$1 rc=$2 line=$3
    shift 4
    a=$1 b=$2
    shift 2
    for pa in "$a" "$a.1"; do
        for pb in "$b" "$b.1"; do
            out=$(cd "$W" && "$svcd" diff "$pa" "$pb" "$@" 2>&1)
            got=$?
            first=$(printf '%s\n' "$out" | head -n 1)
            if [ "$got" != "$rc" ] || [ "$first" != "$line" ]; then
                bad "$name ($pa $pb $*): exit $got, '$first'; wanted exit $rc, '$line'"
                return
            fi
        done
    done
    ok "$name"
}

expect "a run against itself" 0 "no difference: 4 signals compared to 1us" -- base base
expect "an edge moved by 2 ns" 1 "500ns  top.clk  A=0  B=1" -- base edge
expect "  ... B's view" 1 "500ns  top.clk  A=1  B=0" -- edge base
expect "  ... within --ttol 2ns" 0 "no difference: 4 signals compared to 1us" -- base edge --ttol 2ns
expect "  ... not within --ttol 1ns" 1 "500ns  top.clk  A=0  B=1" -- base edge --ttol 1ns
expect "a jump of 1 mV" 1 "700ns  top.v  A=0  B=0.001" -- base jump
expect "  ... within --abstol 0.01" 0 "no difference: 4 signals compared to 1us" -- base jump --abstol 0.01
expect "  ... not within --reltol 0.0001 (at 0 V)" 1 "700ns  top.v  A=0  B=0.001" -- base jump --reltol 0.0001
expect "a steeper slope: where the lines part (1 ps)" 1 "~300.001ns  top.v  A=0.0001  B=0.000101" -- base drift
expect "  ... where they part by 5 mV" 1 "~305ns  top.v  A=0.5  B=0.505" -- base drift --abstol 0.005
expect "  ... before a later change of another signal" 1 "~305ns  top.v  A=0.5  B=0.505" -- base drift2 --abstol 0.005
expect "  ... within --reltol 0.02 (1% steeper)" 0 "no difference: 4 signals compared to 310ns" -- base drift --reltol 0.02 --end 310ns
expect "  ... not within --reltol 0.005" 1 "~300.001ns  top.v  A=0.0001  B=0.000101" -- base drift --reltol 0.005 --end 310ns
expect "  ... with --ttol: B peaks higher than A ever is" 1 "310ns  top.v  A=1  B=1.01" -- base drift --abstol 0.005 --ttol 1ns
expect "the runs end apart" 1 "900ns  (end)  A ends at 1us, B at 900ns" -- base short
expect "  ... not when --end is before" 0 "no difference: 4 signals compared to 800ns" -- base short --end 800ns
expect "a signal in one run only" 1 "only in B: top.x" -- base extra
expect "  ... --common" 0 "no difference: 4 signals compared to 1us" -- base extra --common
expect "a signal of another kind" 1 "kind: top.w is real in A, other in B" -- base kind
expect "a span not recorded" 1 "610ns  top.w  A=0.61  B=(not recorded)" -- base off
expect "a 10 ns spike" 1 "400ns  top.w  A=0.4  B=0.5" -- base spike
expect "  ... no difference with --min-span 20ns" 0 "no difference: 4 signals compared to 1us" -- base spike --min-span 20ns
expect "  ... one with --min-span 10ns (it lasts 10 ns)" 1 "400ns  top.w  A=0.4  B=0.5" -- base spike --min-span 10ns
expect "  ... a later jump that lasts is the first" 1 "700ns  top.v  A=0  B=0.001" -- base spikejump --min-span 20ns
expect "  ... said where it began, longer spans too" 1 "700ns  top.v  A=0  B=0.001" -- base jump --min-span 250ns
expect "  ... it lasts to the end: longer than the run" 1 "700ns  top.v  A=0  B=0.001" -- base jump --min-span 1ms
expect "a spectrum line at -120 dBc moves" 1 "500ns  top.spec.sp[3].re  A=1e-06  B=3e-06" -- sbase snoise
expect "  ... under --floor-dbc -80: noise" 0 "no difference: 12 signals compared to 1us" -- sbase snoise --floor-dbc -80
expect "  ... not under --floor-dbc -130" 1 "500ns  top.spec.sp[3].re  A=1e-06  B=3e-06" -- sbase snoise --floor-dbc -130
expect "  ... a line at -60 dBc is above -80" 1 "500ns  top.spec.sp[2].re  A=0.001  B=0.002" -- sbase stone --floor-dbc -80
expect "globs: the signals compared" 0 "no difference: 2 signals compared to 1us" -- base jump top.clk 'cn*'
expect "  ... the last name alone" 1 "700ns  top.v  A=0  B=0.001" -- base jump v
expect "--start after a difference" 1 "710ns  top.v  A=1  B=1.001" -- base jump --start 710ns
expect "--end before a difference" 0 "no difference: 4 signals compared to 699ns" -- base jump --end 699ns
expect "-q" 1 "" -- base jump -q

# Runs of two tops: --map
rm -rf "${W:?}/dut"
"$gen" "$W/dut" jump --top dut >/dev/null || { echo "run-diff: diff_gen --top failed" >&2; exit 1; }
out=$(cd "$W" && "$svcd" diff base dut 2>&1); got=$?
[ $got = 1 ] && printf '%s\n' "$out" | grep -q -- '--map top=dut compares' && ok "two tops: says --map" ||
    bad "two tops: exit $got, $out"
out=$(cd "$W" && "$svcd" diff base dut --map top=dut 2>&1 | head -n 1)
[ "$out" = "700ns  top.v  A=0  B=0.001" ] && ok "  ... --map top=dut" || bad "--map top=dut: $out"

# --all: the first divergence of every signal, in time order
out=$(cd "$W" && "$svcd" diff base drift2 --all 2>&1)
if [ "$out" = "$(printf '%s\n' '~300.001ns  top.v  A=0.0001  B=0.000101' '307ns  top.cnt  A=b00001111  B=b01100011' \
                 "open: surfer base -C 'diff_with drift2'")" ]; then
    ok "--all"
else
    bad "--all: $out"
fi

# --all with --min-span: the spike is not one of them
out=$(cd "$W" && "$svcd" diff base.1 spikejump.1 --all --min-span 20ns 2>&1 | grep -v '^open:')
[ "$out" = "700ns  top.v  A=0  B=0.001" ] && ok "--all --min-span: the jump alone" || bad "--all --min-span: $out"
(cd "$W" && "$svcd" diff sbase snoise --floor-dbc 3 >/dev/null 2>&1); [ $? = 2 ] && ok "--floor-dbc above 0: exit 2" ||
    bad "--floor-dbc 3"

# Surfer is told where to look
out=$(cd "$W" && "$svcd" diff base edge 2>&1 | tail -n 1)
[ "$out" = "open: surfer base -C 'diff_with edge'" ] && ok "the Surfer command" ||
    bad "the Surfer command: $out"
# ... with the options (but -q, --all, --record), --map as given
out=$(cd "$W" && "$svcd" diff base dut --all --map top=dut 'v*' --ttol 1ps --record "$W/rec" 2>&1 | tail -n 1)
[ "$out" = "open: surfer base -C 'diff_with dut --map top=dut v* --ttol 1ps'" ] &&
    ok "  ... with the options" || bad "the Surfer command with options: $out"
# ... and the old one where diff_with cannot be given what was
out=$(cd "$W" && "$svcd" diff base edge 'top.c lk' top.clk 2>&1 | tail -n 1)
[ "$out" = "open: surfer base -C 'variable_add top.clk; cursor_set 500ns'" ] &&
    ok "  ... a word with a space: variable_add" || bad "the Surfer command, a space: $out"

# Trouble: exit 2
(cd "$W" && "$svcd" diff base nowhere >/dev/null 2>&1); [ $? = 2 ] && ok "a store that is not there: exit 2" || bad "a missing store"
(cd "$W" && "$svcd" diff base edge --ttol 5 >/dev/null 2>&1); [ $? = 2 ] && ok "a time with no unit: exit 2" || bad "--ttol 5"
(cd "$W" && "$svcd" diff base edge --bogus >/dev/null 2>&1); [ $? = 2 ] && ok "an unknown option: exit 2" || bad "--bogus"
vlt=$here/../examples/svcd/select.svcd
if [ -d "$vlt" ] && "$svcd" info "$vlt" 2>/dev/null | grep -q '^dialect   verilator'; then
    out=$("$svcd" diff "$vlt" "$vlt" 2>&1); got=$?
    [ $got = 2 ] && printf '%s' "$out" | grep -q 'compares nvc-dialect stores' && ok "a Verilator store: said, exit 2" ||
        bad "a Verilator store: exit $got, $out"
fi

[ "$fails" = 0 ] && echo "run-diff: all passed" || echo "run-diff: $fails failed"
[ "$fails" = 0 ]
