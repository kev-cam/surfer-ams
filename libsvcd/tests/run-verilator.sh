#!/bin/sh
# SPDX-License-Identifier: GPL-3.0-or-later
# SPDX-FileCopyrightText: 2026 D. Kevin Cameron
#
# run-verilator.sh [-j N] [-k] [-d] [-p] [TEST.py ...]
#
# Runs Verilator's own regression tests that write VCD twice: once on the
# stock runtime, once on the Super-VCD drop-in (tiny segments, so every
# test crosses many segment boundaries and forks many savers; VCD exported
# from the store at close).  Then:
#   - every VCD from the stock run must match the one exported from the
#     store: byte-identical where Verilator's own order is deterministic,
#     at least equivalent (wavediff: order within a time step is not
#     significant; it changes in parallel runs),
#   - every store must pass `svcd check` (hashes and keyframe replay),
#   - a test may fail on the Super-VCD side only if it fails on stock too.
# -d runs the Super-VCD side with deferred tracing (SVCD_DEFER=1: replay
# workers run the trace callbacks on snapshots; 3 dumps per block, so most
# blocks start from a primed snapshot) and reports how many tests fell back
# to in-process tracing.
# -p SO runs the Super-VCD side on the stock runtime with SO in LD_PRELOAD
# (a preload that records stock binaries, such as ldx's
# simulators/verilator/svcd-preload): the same checks, for models that
# were not rebuilt.  -p and -d combine.
#
# Environment: VLT_STOCK (built Verilator tree, default
# /usr/local/src/verilator), SVCD_TEST_WORK (default ~/build/svcd-vlt),
# WAVEDIFF (default: wavediff on PATH or ~/.local/bin).
set -eu
# The drop-in honours these (control channel): a shell's SVCD_PAUSE would stop
# every model at its first dump with no controller, SVCD_CTL=0 every mode
unset SVCD_CTL SVCD_PAUSE SVCD_RECORD
here=$(cd "$(dirname "$0")" && pwd)
lib=$(cd "$here/.." && pwd)
jobs=$(nproc)
keep=0
defer=0
preload=0
while [ $# -gt 0 ]; do
    case $1 in
    -j) jobs=$2; shift 2 ;;
    -k) keep=1; shift ;;
    -d) defer=1; shift ;;
    -p) preload=1; so=$2; shift 2 ;;
    *) break ;;
    esac
done
stock=${VLT_STOCK:-/usr/local/src/verilator}
work=${SVCD_TEST_WORK:-$HOME/build/svcd-vlt}
export PATH="$HOME/.local/bin:$PATH"
command -v wavediff >/dev/null || { echo "run-verilator: wavediff not found (Verilator's golden VCD check needs it)" >&2; exit 2; }
svcd=$lib/build/svcd
[ -x "$svcd" ] || { echo "run-verilator: build libsvcd first" >&2; exit 2; }
# The Super-VCD side: the drop-in runtime, or the stock one with the preload
side=svcd
preenv=
if [ "$preload" = 1 ]; then
    side=preload
    [ -f "$so" ] || { echo "run-verilator: no preload $so" >&2; exit 2; }
    so=$(cd "$(dirname "$so")" && pwd)/$(basename "$so")
    # A model built with -fsanitize=address wants libasan first; it runs
    # fine with the preload ahead of it once told not to check
    preenv="LD_PRELOAD=$so ASAN_OPTIONS=verify_asan_link_order=0"
fi

if [ "$keep" = 0 ]; then
    rm -rf "$work/stock/test_regress/obj_"* "$work/$side/test_regress/obj_"*
fi
"$lib/verilator/mkroot.sh" "$stock" "$work/stock" stock >/dev/null
if [ "$side" = preload ]; then
    "$lib/verilator/mkroot.sh" "$stock" "$work/preload" stock >/dev/null
else
    "$lib/verilator/mkroot.sh" "$stock" "$work/svcd" svcd >/dev/null
fi

if [ $# -gt 0 ]; then
    tests="$*"
else
    tests=$(cd "$stock/test_regress" && grep -lE "trace-vcd|'--trace'|\"--trace\"|--trace |\.vcd|VerilatedVcdC" t/*.py | grep -v "_sc" | sort)
fi
ntests=$(echo $tests | wc -w)
echo "run-verilator: $ntests tests, $jobs jobs, work $work"

run_side() { # side env...
    s=$1; shift
    ( cd "$work/$s/test_regress" && env VERILATOR_ROOT="$work/$s" "$@" \
        python3 ./driver.py --vlt --vltmt --jobs "$jobs" $tests > "$work/$s.log" 2>&1 ) || true
    grep -E "^==TESTS DONE" "$work/$s.log" | tail -1 | sed "s/^/  $s: /"
}
run_side stock SVCD=0
if [ "$defer" = 1 ]; then
    run_side $side $preenv SVCD_VCD=1 SVCD_SEGMENT=4096 SVCD_DEFER=1 SVCD_WORKERS=2 SVCD_BLOCK=3
else
    run_side $side $preenv SVCD_VCD=1 SVCD_SEGMENT=4096
fi

# Per-test outcome: the driver's final list names failures as "#scenario/test: ..."
failed() { grep -E "^#?[a-z]+/t_[A-Za-z0-9_]+: %Error" "$work/$1.log" | sed -E 's/^#?([a-z]+\/t_[A-Za-z0-9_]+):.*/\1/' | sort -u; }
failed stock > "$work/stock.failed"
failed $side > "$work/$side.failed"
newfail=$(comm -13 "$work/stock.failed" "$work/$side.failed")

same=0; equiv=0; differ=0; missing=0; stores=0; badstore=0; parallel=0
: > "$work/differ.txt"
# profile_exec.vcd is verilator_gantt's rendering of wall-clock profiling,
# not trace output; it differs between any two runs.
for f in $(cd "$work/stock/test_regress" && find obj_* -name "*.vcd" ! -name profile_exec.vcd | sort); do
    b="$work/$side/test_regress/$f"
    if [ ! -f "$b" ]; then
        missing=$((missing + 1)); echo "missing $f" >> "$work/differ.txt"
    elif cmp -s "$work/stock/test_regress/$f" "$b"; then
        same=$((same + 1))
    elif wavediff --epsilon 0.0000001 "$work/stock/test_regress/$f" "$b" > /dev/null 2>&1; then
        equiv=$((equiv + 1)); echo "equiv   $f" >> "$work/differ.txt"
    else
        differ=$((differ + 1)); echo "differ  $f" >> "$work/differ.txt"
    fi
done
for d in $(cd "$work/$side/test_regress" && find obj_* -type d -name "*.svcd" | sort); do
    stores=$((stores + 1))
    if ! "$svcd" check "$work/$side/test_regress/$d" > /dev/null 2>> "$work/badstore.txt"; then
        badstore=$((badstore + 1)); echo "  bad store $d" >> "$work/differ.txt"
    fi
    if "$svcd" info "$work/$side/test_regress/$d" 2>/dev/null | grep -q "^parallel"; then
        parallel=$((parallel + 1))
    fi
done
echo "  VCD files: $same identical, $equiv equivalent, $differ differ, $missing missing (list: $work/differ.txt)"
echo "  stores: $stores ($parallel traced in parallel), $badstore failed svcd check"
if [ "$defer" = 1 ]; then
    fellback=$(cd "$work/$side/test_regress" && grep -l "svcd: deferred tracing off" obj_*/*/*.log 2>/dev/null | sort -u)
    echo "  deferred: fell back to in-process tracing in $(echo "$fellback" | grep -c . || true) runs"
    echo "$fellback" | grep . | while read -r l; do echo "    $l: $(grep -ho "deferred tracing off ([^)]*)" "$work/$side/test_regress/$l" | head -1)"; done
    grep -l "svcd: \(a replay worker\|replay\) failed\|cannot fork replay" "$work/$side/test_regress"/obj_*/*/*.log 2>/dev/null | sed 's/^/  replay failure: /' || true
fi
echo "  failing on stock: $(wc -l < "$work/stock.failed"), on $side: $(wc -l < "$work/$side.failed")"
if [ -n "$newfail" ]; then
    echo "  failing only with $side:"; echo "$newfail" | sed 's/^/    /'
fi
if [ "$side" = preload ]; then
    # Every traced model must have been recorded through the preload: a
    # missing store would show as a missing VCD above, a refusal is logged
    refused=$(cd "$work/preload/test_regress" && grep -l "svcd preload:" obj_*/*/*.log 2>/dev/null | sort -u)
    echo "  preload refused or warned in $(echo "$refused" | grep -c . || true) runs"
    echo "$refused" | grep . | while read -r l; do echo "    $l: $(grep -h "svcd preload:" "$work/preload/test_regress/$l" | head -1)"; done
fi
[ "$differ" = 0 ] && [ "$missing" = 0 ] && [ "$badstore" = 0 ] && [ -z "$newfail" ] && [ "$same" -gt 0 ]
