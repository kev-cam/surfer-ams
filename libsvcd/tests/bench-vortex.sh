#!/bin/bash
# SPDX-License-Identifier: GPL-3.0-or-later
# SPDX-FileCopyrightText: 2026 D. Kevin Cameron
#
# bench-vortex.sh [THREADS...]
#
# Wall time of RTLMeter's Vortex (configuration "sane": 2 clusters x 4
# cores) running saxpy under Verilator, for each --threads count:
#   none   no tracing (+trace not given)
#   vcd    stock VerilatedVcd text output              (SVCD=0)
#   svcd   Super-VCD store, segments saved by forked children
#   defer  Super-VCD deferred tracing (SVCD_DEFER=1): the simulation thread
#          only copies the model state; replay workers on the other cores
#          run the trace callbacks (no change detection on sim threads)
# Each model is verilated once and compiled against both runtimes; "stock"
# is Verilator's own verilated_vcd_c.cpp, so the drop-in's SVCD=0 path can
# be checked against it too.  The VCD exported from the store is compared
# byte for byte with the stock one.
#
# Environment: RTLMETER (default /usr/local/src/rtlmeter), VLT_STOCK,
# BENCH_WORK (default ~/build/svcd-bench), MAX_CYCLES (default 0 = whole
# test), REPEAT (default 3; the minimum is reported), CPUS (taskset list,
# default: the first THREADS+1 performance cores, one per physical core),
# WORKER_CPUS (replay workers; default: every core the run doesn't use),
# WORKERS (default: one per worker CPU, at most 10).
set -euo pipefail
export PATH="$HOME/.local/bin:$PATH"
here=$(cd "$(dirname "$0")" && pwd)
lib=$(cd "$here/.." && pwd)
rtlm=${RTLMETER:-/usr/local/src/rtlmeter}
stock=${VLT_STOCK:-/usr/local/src/verilator}
work=${BENCH_WORK:-$HOME/build/svcd-bench}
repeat=${REPEAT:-3}
maxc=${MAX_CYCLES:-0}
threads=("${@:-1 4}")
threads=(${threads[@]})
src=$rtlm/work_qal_vortex_tr/Vortex/mini/compile-0
tests=$rtlm/designs/Vortex/tests/saxpy

"$lib/verilator/mkroot.sh" "$stock" "$work/root-svcd" svcd >/dev/null
"$lib/verilator/mkroot.sh" "$stock" "$work/root-stock" stock >/dev/null
mkdir -p "$work/src"
cp -rL "$src/filelist" "$src/verilogSourceFiles" "$src/verilogIncludeFiles" "$src/cppSourceFiles" "$work/src/" 2>/dev/null || true
# RTLMeter's Vortex memory model does not write its DPI output (rdatap)
# on write requests, so Verilator copies an uninitialized temporary (stack
# garbage: host pointers) into tb.mem_rsp[0].data_d.  Unused by the design
# (valid is low), but it is in the waveform and differs between any two
# runs.  Zero it in this private copy.
sed -i 's|^  const uint64_t addr = block_addr \* MEM_BLOCK_SIZE;  // Byte address$|&\n  std::memset(rdatap, 0, MEM_BLOCK_SIZE);  // svcd bench: no stack garbage in the trace|' "$work/src/cppSourceFiles/memory.cpp"
grep -q "svcd bench: no stack garbage" "$work/src/cppSourceFiles/memory.cpp" || { echo "bench: memory.cpp patch failed" >&2; exit 1; }
grep -q "<cstring>" "$work/src/cppSourceFiles/memory.cpp" || sed -i '1i #include <cstring>' "$work/src/cppSourceFiles/memory.cpp"

# Physical performance cores, one logical CPU each (lscpu: highest MAXMHZ)
pcpus() {
    lscpu -p=CPU,CORE,MAXMHZ | grep -v '^#' | sort -t, -k3,3nr -k2,2n -k1,1n \
        | awk -F, '!seen[$2]++ {print $1}' | head -n "$1" | paste -sd,
}

others() { # cpu-list -> CPUs on physical cores the list doesn't touch
    lscpu -p=CPU,CORE | grep -v '^#' | awk -F, -v used="$1" '
        BEGIN { n = split(used, u, ","); for (i = 1; i <= n; i++) busy[u[i]] = 1 }
        { cpu[NR] = $1; core[NR] = $2; if ($1 in busy) bcore[$2] = 1 }
        END { for (i = 1; i <= NR; i++) if (!(core[i] in bcore)) print cpu[i] }' | paste -sd,
}

build() { # T root
    local t=$1 r=$2 d="$work/T$1"
    if [ ! -f "$d/obj/Vsim.mk" ]; then
        mkdir -p "$d"
        ( cd "$work/src" && VERILATOR_ROOT="$work/root-svcd" "$work/root-svcd/bin/verilator" \
            --cc --main --exe --timing --quiet-stats -Wno-fatal --prefix Vsim --top-module tb \
            +incdir+verilogIncludeFiles +define+FPU_FPNEW=1 +define+NDEBUG=1 \
            +define+NUM_CLUSTERS=2 +define+NUM_CORES=4 +define+NUM_THREADS=8 +define+NUM_WARPS=4 \
            +define+SIMULATION=1 +define+XLEN_32=1 +define+__RTLMETER_MAIN_CLOCK=tb.clk \
            -f filelist --trace-vcd --trace-max-width 2048 +define+__RTLMETER_TRACE_VCD \
            --threads "$t" -Mdir "$d/obj" ) > "$d/verilate.log" 2>&1
    fi
    if [ ! -x "$d/Vsim-$r" ]; then
        rm -rf "$d/build-$r"
        cp -r "$d/obj" "$d/build-$r"
        VERILATOR_ROOT="$work/root-$r" make -s -j "$(nproc)" -C "$d/build-$r" -f Vsim.mk \
            VM_PARALLEL_BUILDS=1 > "$d/build-$r.log" 2>&1
        cp "$d/build-$r/Vsim" "$d/Vsim-$r"
    fi
}

run() { # T binary mode -> seconds
    local t=$1 bin=$2 mode=$3 rd="$work/T$1/run"
    rm -rf "$rd" && mkdir -p "$rd" && cp "$tests"/*.bin "$rd/"
    local args=(+verilator+quiet)
    [ "$maxc" != 0 ] && args+=(+max_cycles="$maxc")
    [ "$mode" != none ] && args+=(+trace)
    local envs=(SVCD=1)
    [ "$mode" = vcd ] && envs=(SVCD=0)
    local cpus=${CPUS:-$(pcpus $((t + 1)))}
    if [ "$mode" = defer ]; then
        local wc=${WORKER_CPUS:-$(others "$cpus")} nw
        nw=$(echo "$wc" | tr , '\n' | awk -F- '{ n += NF == 2 ? $2 - $1 + 1 : 1 } END { print (n > 10 ? 10 : n) }')
        envs=(SVCD=1 SVCD_DEFER=1 SVCD_WORKERS="${WORKERS:-$nw}" SVCD_WORKER_CPUS="$wc")
    fi
    local t0 t1
    t0=$(date +%s.%N)
    ( cd "$rd" && env "${envs[@]}" taskset -c "$cpus" "$bin" "${args[@]}" +iterations=1 > stdout.log 2>&1 )
    t1=$(date +%s.%N)
    grep -qE "TEST PASSED|max_cycles reached" "$rd/stdout.log" || { echo "FAILED: $bin $mode" >&2; tail "$rd/stdout.log" >&2; exit 1; }
    echo "$t1 - $t0" | bc
}

printf "%-8s %-6s %9s %9s %9s %9s %10s %10s  %s\n" threads build none vcd svcd defer "vcd MB" "svcd MB" "export"
for t in "${threads[@]}"; do
    build "$t" svcd
    build "$t" stock
    for r in stock svcd; do
        bin="$work/T$t/Vsim-$r"
        best() { local m=$1; for _ in $(seq "$repeat"); do run "$t" "$bin" "$m"; done | sort -g | head -1; }
        none=$(best none)
        vcd=$(best vcd); cp "$work/T$t/run/trace.vcd" "$work/T$t/ref.vcd"
        vmb=$(( $(stat -c %s "$work/T$t/ref.vcd") / 1048576 ))
        if [ "$r" = svcd ]; then
            # Order within a time step is not significant (it changes in
            # parallel runs): byte-identical is best, equivalent is required.
            check() {
                "$lib/build/svcd" export-vcd "$work/T$t/run/trace.svcd" -o "$work/T$t/exp.vcd"
                if cmp -s "$work/T$t/ref.vcd" "$work/T$t/exp.vcd"; then echo identical
                elif wavediff "$work/T$t/ref.vcd" "$work/T$t/exp.vcd" >/dev/null 2>&1; then echo equivalent
                else echo DIFFERS; fi
                rm -f "$work/T$t/exp.vcd"
            }
            sv=$(best svcd)
            smb=$(( $(du -sb "$work/T$t/run/trace.svcd" | cut -f1) / 1048576 ))
            ex=$(check)
            df=$(best defer)
            ex="$ex/$(check)"
        else
            sv=-; df=-; smb=-; ex=-
        fi
        f2() { case $1 in -) echo -;; *) printf "%.2f" "$1";; esac; }
        printf "%-8s %-6s %9.2f %9.2f %9s %9s %10s %10s  %s\n" "$t" "$r" "$none" "$vcd" "$(f2 "$sv")" "$(f2 "$df")" "$vmb" "$smb" "$ex"
    done
done
