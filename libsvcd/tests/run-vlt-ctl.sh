#!/bin/sh
# SPDX-License-Identifier: GPL-3.0-or-later
# SPDX-FileCopyrightText: 2026 D. Kevin Cameron
#
# The control channel on the Verilator drop-in runtime: a small model with
# a user main loop (dump after eval, loop on gotFinish()) built against
# the drop-in, driven with the svcd CLI:
#   - SVCD_PAUSE=start pauses after the first dump; step 2 holds the dump
#     two dumps on, committed (svcd cache: t_last = t);
#   - run --until T pauses at the first dump at or after T;
#   - a pause while running holds still; stop ends a loop on gotFinish()
#     and the store checks;
#   - the exports of controlled runs equal an uncontrolled run's and the
#     plain VCD (SVCD=0) byte for byte, and SVCD_CTL=0 changes nothing;
#   - a close from another thread while paused does not wait on the pause;
#   - deferred tracing (SVCD_DEFER=1) has no channel, until it falls back
#     to in-process tracing (and then SVCD_PAUSE does not stop it).
# tests/run-vlt-ctl.sh [WORK]
# Environment: VLT_STOCK (built Verilator tree, default /usr/local/src/verilator)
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
[ -x "$svcd" ] || { echo "run-vlt-ctl: build libsvcd first" >&2; exit 2; }
stock=${VLT_STOCK:-/usr/local/src/verilator}
[ -x "$stock/bin/verilator_bin" ] || { echo "run-vlt-ctl: no built Verilator at $stock (VLT_STOCK)" >&2; exit 2; }
unset SVCD SVCD_INDEX SVCD_SEGMENT SVCD_INTERVAL SVCD_CACHE SVCD_CTL SVCD_PAUSE SVCD_RECORD SVCD_DEFER \
      SVCD_VCD SVCD_DIR
export SVCD_CACHE_DIR=$W/shm

# The model: dumps at 10k+5 ps (timescale 1ns/1ps, so raw units are ps);
# ./Vtop FILE.vcd STEPS [US_PER_DUMP [CLOSE_MS]]
"$here/verilator/mkroot.sh" "$stock" "$W/root" svcd > /dev/null || exit 1
mkdir -p "$W/src"
cat > "$W/src/top.v.new" <<'EOF'
`timescale 1ns/1ps
module top(input clk);
   reg [7:0] cnt = 0;
   reg [31:0] acc = 32'h1;
   reg odd = 0;
   always @(posedge clk) begin
      cnt <= cnt + 1;
      acc <= acc * 3 + {24'b0, cnt};
      odd <= ~odd;
   end
endmodule
EOF
cat > "$W/src/main.cpp.new" <<'EOF'
#include "Vtop.h"
#include "verilated.h"
#include "verilated_vcd_c.h"
#include <cstdint>
#include <cstdio>
#include <cstdlib>
#include <chrono>
#include <thread>
#include <unistd.h>
int main(int argc, char** argv) {
    if (argc < 3) return 2;
    VerilatedContext* const ctx = new VerilatedContext;
    ctx->traceEverOn(true);
    Vtop* const top = new Vtop{ctx};
    VerilatedVcdC* const tfp = new VerilatedVcdC;
    top->trace(tfp, 99);
    tfp->open(argv[1]);
    const unsigned long long n = std::strtoull(argv[2], nullptr, 10);
    const long us = argc > 3 ? std::atol(argv[3]) : 0;
    // CLOSE_MS: another thread closes the trace after that long (it must
    // not wait on a dump paused in the control channel)
    const long closeMs = argc > 4 ? std::atol(argv[4]) : 0;
    std::thread closer;
    if (closeMs) {
        closer = std::thread{[=]() {
            std::this_thread::sleep_for(std::chrono::milliseconds(closeMs));
            const auto t0 = std::chrono::steady_clock::now();
            tfp->close();
            const auto d = std::chrono::steady_clock::now() - t0;
            std::printf("closed in %lld ms\n", static_cast<long long>(
                std::chrono::duration_cast<std::chrono::milliseconds>(d).count()));
            std::fflush(stdout);
        }};
    }
    unsigned long long k = 0;
    for (; k < n && !ctx->gotFinish(); ++k) {
        top->clk = k & 1;
        top->eval();
        tfp->dump(static_cast<uint64_t>(10 * k + 5));
        if (us) usleep(us);
    }
    if (closer.joinable()) closer.join();
    std::printf("steps=%llu%s\n", k, ctx->gotFinish() ? " stopped" : "");
    tfp->close();
    top->final();
    delete tfp;
    delete top;
    delete ctx;
    return 0;
}
EOF
for f in top.v main.cpp; do
    if cmp -s "$W/src/$f.new" "$W/src/$f"; then rm "$W/src/$f.new"; else mv "$W/src/$f.new" "$W/src/$f"; fi
done
if [ ! -x "$W/obj/Vtop" ] || [ "$W/src/top.v" -nt "$W/obj/Vtop" ] || [ "$W/src/main.cpp" -nt "$W/obj/Vtop" ] || [ "$here/verilator/include/verilated_vcd_c.cpp" -nt "$W/obj/Vtop" ] \
   || [ "$here/verilator/include/svcd_trace_imp.h" -nt "$W/obj/Vtop" ] \
   || [ "$here/verilator/include/verilated_vcd_c.h" -nt "$W/obj/Vtop" ] \
   || [ -n "$(find "$here/src" "$here/include" -newer "$W/obj/Vtop" -name '*.[ch]' 2>/dev/null)" ]; then
    rm -rf "$W/obj"
    ( cd "$W/src" && VERILATOR_ROOT="$W/root" "$W/root/bin/verilator" --cc --exe --build -j 8 \
        --trace-vcd -Wno-fatal -Mdir "$W/obj" top.v main.cpp ) \
        > "$W/build.log" 2>&1 || { echo "run-vlt-ctl: model build failed, see $W/build.log" >&2; tail "$W/build.log" >&2; exit 1; }
fi
M=$W/obj/Vtop
nm "$M" | grep -q svGate || { echo "run-vlt-ctl: $M lacks the drop-in" >&2; exit 1; }

rm -rf "$W/shm" "$W"/*.svcd "$W"/*.vcd "$W"/*.out "$W"/*.err
pids=""
trap 'st=$?; for p in $pids; do kill -9 $p 2>/dev/null; done; tidy $st' EXIT
trap 'exit 130' INT; trap 'exit 143' TERM; trap 'exit 129' HUP
pass=0; fail=0
check() { # name condition-result
    if [ "$2" = 0 ]; then pass=$((pass+1)); echo "pass: $1"; else fail=$((fail+1)); echo "fail: $1"; fi
}
eq() { [ "$1" = "$2" ]; echo $?; }
raw() { "$svcd" status "$1" --raw 2>/dev/null | tr ' ' '\n' | sed -n "s/^$2=//p"; }
wait_ctl() {
    k=0; while [ ! -f "$1/ctl" ] && [ $k -lt 250 ]; do k=$((k+1)); sleep 0.02; done
    [ -f "$1/ctl" ]
}
tail_of() {
    "$svcd" cache "$1" 2>/dev/null \
        | sed -n 's/^open *segment [0-9]*, \([0-9]*\) bytes committed through t \([0-9]*\).*/\1 \2/p'
}
wait_w() {
    k=0; while kill -0 "$1" 2>/dev/null && [ $k -lt 1500 ]; do k=$((k+1)); sleep 0.02; done
    kill -9 "$1" 2>/dev/null
    wait "$1"
}
sv() { timeout 30 "$svcd" "$@"; }
start() { # NAME STEPS [US] (env from the caller): store W/NAME.svcd, output W/NAME.out
    n=$1; shift
    "$M" "$W/$n.vcd" "$@" > "$W/$n.out" 2> "$W/$n.err" &
    wp=$!; pids="$pids $wp"
    S=$W/$n.svcd
}
export_of() { "$svcd" export-vcd "$1" -o "$2" > /dev/null 2>&1; }
# The k-th dump time (from 0)
dt() { echo $((10 * $1 + 5)); }

N=400
# Reference: the plain VCD (SVCD=0) and an uncontrolled store
SVCD=0 "$M" "$W/plain.vcd" $N > /dev/null 2>&1
"$M" "$W/ref.vcd" $N > "$W/ref.out" 2>&1
export_of "$W/ref.svcd" "$W/ref.exp.vcd"
check "0: uncontrolled store exports the plain VCD" "$(cmp -s "$W/plain.vcd" "$W/ref.exp.vcd"; echo $?)"
check "0: no ctl left after the run" "$([ ! -e "$W/ref.svcd/ctl" ]; echo $?)"
SVCD_CTL=0 "$M" "$W/noctl.vcd" $N > /dev/null 2>&1
export_of "$W/noctl.svcd" "$W/noctl.exp.vcd"
check "0: SVCD_CTL=0 export identical" "$(cmp -s "$W/plain.vcd" "$W/noctl.exp.vcd"; echo $?)"

# 1. SVCD_PAUSE=start: paused at the first dump; step 2 holds the dump two
# on, committed; run --until between dumps and on a dump; run to the end.
SVCD_PAUSE=start start c1 $N
wait_ctl "$S"; sv wait "$S" --paused --timeout 10 > /dev/null 2>&1
check "1: paused at the start (t=$(raw "$S" t), cause $(raw "$S" cause))" \
    "$([ "$(raw "$S" state)" = paused ] && [ "$(raw "$S" t)" = "$(dt 0)" ] && [ "$(raw "$S" cause)" = start ]; echo $?)"
check "1: units 1e-12 ($(raw "$S" unit))" "$(raw "$S" unit | grep -q -- '-12'; echo $?)"
sv step "$S" 2 > /dev/null 2>&1; r=$?
t=$(raw "$S" t)
check "1: step 2 -> t=$t (dump 2 at $(dt 2)), exit $r" "$([ $r = 0 ] && [ "$t" = "$(dt 2)" ]; echo $?)"
tl=$(tail_of "$S" | cut -d' ' -f2)
check "1: svcd cache t_last ($tl) = t ($t): the dump is committed" "$(eq "$tl" "$t")"
sv run "$S" --until $(($(dt 7) - 3)) > /dev/null 2>&1; r=$?
t=$(raw "$S" t)
check "1: run --until $(($(dt 7) - 3)) -> t=$t (first dump after: $(dt 7)), exit $r" \
    "$([ $r = 0 ] && [ "$t" = "$(dt 7)" ] && [ "$(raw "$S" cause)" = until ] && [ "$(raw "$S" t_hold)" = "$t" ]; echo $?)"
sv run "$S" --until "$(dt 12)" > /dev/null 2>&1; r=$?
t=$(raw "$S" t)
check "1: run --until $(dt 12) (a dump time) -> t=$t, exit $r" "$([ $r = 0 ] && [ "$t" = "$(dt 12)" ]; echo $?)"
tl=$(tail_of "$S" | cut -d' ' -f2)
check "1: t_last ($tl) = t" "$(eq "$tl" "$t")"
sv run "$S" > /dev/null 2>&1
wait_w $wp; r=$?
check "1: ran to the end (exit $r, $(cat "$W/c1.out"))" "$([ $r = 0 ] && grep -q "^steps=$N\$" "$W/c1.out"; echo $?)"
export_of "$S" "$W/c1.exp.vcd"
check "1: controlled export identical to the uncontrolled one" "$(cmp -s "$W/ref.exp.vcd" "$W/c1.exp.vcd"; echo $?)"
check "1: svcd check" "$("$svcd" check "$S" > /dev/null 2>&1; echo $?)"
check "1: no ctl after the run" "$([ ! -e "$S/ctl" ]; echo $?)"

# 2. Pause while running: the store holds still; then on to the end, the
# same export.
start c2 $N 2000
wait_ctl "$S"
sleep 0.2
sv pause "$S" > /dev/null 2>&1; r=$?
t=$(raw "$S" t)
a=$(tail_of "$S"); sleep 0.3; b=$(tail_of "$S")
check "2: pause while running (exit $r, t=$t)" "$([ $r = 0 ] && [ "$(raw "$S" state)" = paused ]; echo $?)"
check "2: the store holds still ($a / $b)" "$([ -n "$a" ] && [ "$a" = "$b" ]; echo $?)"
check "2: t_last = t" "$(eq "$(echo "$a" | cut -d' ' -f2)" "$t")"
m0=$(wc -l < "$S/manifest")
sv pause "$S" --seal > /dev/null 2>&1
k=0; while [ "$(wc -l < "$S/manifest")" = "$m0" ] && [ $k -lt 100 ]; do k=$((k+1)); sleep 0.02; done
m1=$(wc -l < "$S/manifest")
check "2: pause --seal while paused saves the open segment (manifest $m0 -> $m1 lines)" \
    "$([ "$m1" -gt "$m0" ] && [ "$(raw "$S" state)" = paused ] && [ "$(raw "$S" t)" = "$t" ]; echo $?)"
sv run "$S" > /dev/null 2>&1
wait_w $wp; r=$?
export_of "$S" "$W/c2.exp.vcd"
check "2: ran to the end (exit $r)" "$([ $r = 0 ] && grep -q "^steps=$N\$" "$W/c2.out"; echo $?)"
check "2: export identical (with a seal at a pause)" "$(cmp -s "$W/ref.exp.vcd" "$W/c2.exp.vcd"; echo $?)"
check "2: svcd check" "$("$svcd" check "$S" > /dev/null 2>&1; echo $?)"

# 3. Stop: a loop on gotFinish() ends; the store is closed and whole.
SVCD_PAUSE=start start c3 100000000
wait_ctl "$S"; sv wait "$S" --paused --timeout 10 > /dev/null 2>&1
sv step "$S" 3 > /dev/null 2>&1
sv stop "$S" > /dev/null 2>&1; r=$?
wait_w $wp; rw=$?
check "3: stop (exit $r): the loop ended at gotFinish() (exit $rw, $(cat "$W/c3.out"))" \
    "$([ $r = 0 ] && [ $rw = 0 ] && grep -q '^steps=4 stopped$' "$W/c3.out"; echo $?)"
check "3: svcd check" "$("$svcd" check "$S" > /dev/null 2>&1; echo $?)"
check "3: no ctl after the run" "$([ ! -e "$S/ctl" ]; echo $?)"
export_of "$S" "$W/c3.exp.vcd"
SVCD=0 "$M" "$W/plain4.vcd" 4 > /dev/null 2>&1
check "3: export = the plain VCD of 4 dumps" "$(cmp -s "$W/plain4.vcd" "$W/c3.exp.vcd"; echo $?)"

# 4. Stop while running.
start c4 100000000 1000
wait_ctl "$S"
sleep 0.1
sv stop "$S" > /dev/null 2>&1; r=$?
wait_w $wp; rw=$?
check "4: stop while running (exit $r; $(cat "$W/c4.out"))" \
    "$([ $r = 0 ] && [ $rw = 0 ] && grep -q 'stopped$' "$W/c4.out"; echo $?)"
check "4: svcd check" "$("$svcd" check "$S" > /dev/null 2>&1; echo $?)"

# 5. Another thread closes the trace while the run is paused: close does
# not wait on the paused dump (the gate runs outside the trace lock), the
# paused thread is released and the store is whole.
SVCD_PAUSE=start start c6 50 0 300
wait_ctl "$S"; sv wait "$S" --paused --timeout 10 > /dev/null 2>&1
wait_w $wp; rw=$?
cms=$(sed -n 's/^closed in \([0-9]*\) ms$/\1/p' "$W/c6.out")
check "5: close from another thread while paused (exit $rw, closed in ${cms:-?} ms, $(tail -1 "$W/c6.out"))" \
    "$([ $rw = 0 ] && [ -n "$cms" ] && [ "$cms" -lt 1000 ] && grep -q '^steps=50$' "$W/c6.out"; echo $?)"
check "5: svcd check" "$("$svcd" check "$S" > /dev/null 2>&1; echo $?)"
check "5: no ctl after the close" "$([ ! -e "$S/ctl" ]; echo $?)"
export_of "$S" "$W/c6.exp.vcd"
SVCD=0 "$M" "$W/plain1.vcd" 1 > /dev/null 2>&1
check "5: export = the plain VCD of the one dump made" "$(cmp -s "$W/plain1.vcd" "$W/c6.exp.vcd"; echo $?)"

# 6. Deferred tracing has no channel; its export is the same too.
SVCD_DEFER=1 SVCD_WORKERS=2 start c5 $N 2000
k=0; while [ ! -f "$S/schema" ] && [ $k -lt 250 ]; do k=$((k+1)); sleep 0.02; done
sleep 0.2
alive=$(kill -0 $wp 2>/dev/null; echo $?)
noctl=$([ ! -e "$S/ctl" ]; echo $?)
"$svcd" status "$S" > /dev/null 2>&1; st=$?
check "6: SVCD_DEFER=1: no ctl while running (running: $alive), status exit $st" \
    "$([ $alive = 0 ] && [ $noctl = 0 ] && [ $st = 3 ]; echo $?)"
wait_w $wp
export_of "$S" "$W/c5.exp.vcd"
check "6: deferred export identical" "$(cmp -s "$W/ref.exp.vcd" "$W/c5.exp.vcd"; echo $?)"

# 7. Deferred tracing that falls back to in-process (a replay worker dies:
# test hook) opens the channel then.
SVCD_DEFER=1 SVCD_WORKERS=2 SVCD_BLOCK=3 SVCD_TEST_WORKER_FAIL=1 start c7 $N 2000
wait_ctl "$S"
sv pause "$S" > /dev/null 2>&1; r=$?
check "7: after the fallback: ctl, pause (exit $r)" \
    "$([ $r = 0 ] && [ "$(raw "$S" state)" = paused ]; echo $?)"
sv run "$S" > /dev/null 2>&1
wait_w $wp; rw=$?
# (the warning is in stdout, flushed at exit)
check "7: it fell back; ran to the end (exit $rw); svcd check" \
    "$([ $rw = 0 ] && grep -q 'tracing in-process from here' "$W/c7.out" && grep -q "^steps=$N\$" "$W/c7.out" \
       && "$svcd" check "$S" > /dev/null 2>&1; echo $?)"

# 7b. The run was started as not controllable: SVCD_PAUSE (start, or a time
# before the fallback) must not stop it when the channel opens mid-run.
for p in start 5; do
    SVCD_PAUSE=$p SVCD_DEFER=1 SVCD_WORKERS=2 SVCD_BLOCK=3 SVCD_TEST_WORKER_FAIL=1 start c7b$p $N 2000
    wait_w $wp; rw=$?
    check "7b: SVCD_PAUSE=$p, fell back: ran to the end with no controller (exit $rw), not paused; svcd check" \
        "$([ $rw = 0 ] && grep -q 'tracing in-process from here' "$W/c7b$p.out" && grep -q "^steps=$N\$" "$W/c7b$p.out" \
           && ! grep -q paused "$W/c7b$p.err" && "$svcd" check "$S" > /dev/null 2>&1; echo $?)"
done

echo "run-vlt-ctl: $pass passed, $fail failed"
[ "$fail" = 0 ]
