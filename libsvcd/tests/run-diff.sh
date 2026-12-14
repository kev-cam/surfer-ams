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

for v in base edge jump drift drift2 short extra kind off; do
    rm -rf "${W:?}/$v" "${W:?}/$v.1"
    "$gen" "$W/$v" "$v" >/dev/null && "$gen" "$W/$v.1" "$v" --seal-steps 1 >/dev/null ||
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
                 "open: surfer base -C 'variable_add top.v; cursor_set 300.001ns'")" ]; then
    ok "--all"
else
    bad "--all: $out"
fi

# Surfer is told where to look
out=$(cd "$W" && "$svcd" diff base edge 2>&1 | tail -n 1)
[ "$out" = "open: surfer base -C 'variable_add top.clk; cursor_set 500ns'" ] && ok "the Surfer command" ||
    bad "the Surfer command: $out"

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
