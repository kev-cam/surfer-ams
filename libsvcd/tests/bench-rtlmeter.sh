#!/bin/bash
# SPDX-License-Identifier: GPL-3.0-or-later
# SPDX-FileCopyrightText: 2026 D. Kevin Cameron
#
# bench-rtlmeter.sh NAME COMPILE_DIR TEST_DIR [THREADS...]
#
# Wall time of an RTLMeter design under Verilator, for each --threads count
# (default 1 4):
#   none     no tracing (+trace not given), stock runtime
#   vcd      Verilator's own VCD writer (--trace-vcd, stock runtime)
#   fst      Verilator's own FST writer (--trace-fst, stock runtime)
#   svcd     Super-VCD drop-in runtime: segments saved by forked children
#   svcd0    the same with SVCD_CTL=0 (no control channel; not in the
#            default modes: MODES="svcd svcd0" measures what the channel costs)
#   defer    drop-in, deferred tracing (SVCD_DEFER=1): the simulation thread
#            only copies the model state; replay workers on the other cores
#            run the trace callbacks (no change detection on sim threads)
#   pre      the stock VCD binary with $PRELOAD in LD_PRELOAD (a preload
#            that records stock binaries, such as ldx's
#            simulators/verilator/svcd-preload)
#   predef   the same, deferred
# COMPILE_DIR is an RTLMeter compile directory (WORK/DESIGN/CONFIG/compile-0,
# from `rtlmeter run --cases ... --compileArgs=--trace-vcd`; only its
# sources and _verilate/cmd are used); TEST_DIR holds the files the test
# reads.  The model is verilated once for VCD and once for FST; the VCD
# one is compiled against the stock runtime and against the drop-in.
# Every store is exported and compared byte for byte with the stock VCD.
#
# Environment: ARGS (simulator arguments), PASS (regexp the output must
# match), VERILATOR_ARGS (instead of the command in _verilate/cmd, without
# the trace options), SRC_FIXUP (shell command run in the copied sources),
# VLT_STOCK (default /usr/local/src/verilator), BENCH_WORK (default
# ~/build/svcd-bench; this design in BENCH_WORK/NAME), MAX_CYCLES (default
# 0 = whole test), REPEAT (default 3; the minimum is reported), CPUS
# (taskset list, default: the first THREADS+1 performance cores, one per
# physical core), WORKER_CPUS (replay workers; default: every core the run
# doesn't use), WORKERS (default: one per worker CPU, at most 10), PRELOAD
# (the .so for pre and predef), MODES (default: all; pre and predef only
# when PRELOAD is set).
set -euo pipefail
# The drop-in honours these (control channel): a shell's SVCD_PAUSE would stop
# every model at its first dump with no controller, SVCD_CTL=0 every mode
# (svcd0 sets SVCD_CTL=0 itself)
unset SVCD_CTL SVCD_PAUSE SVCD_RECORD
export PATH="$HOME/.local/bin:$PATH"
here=$(cd "$(dirname "$0")" && pwd)
lib=$(cd "$here/.." && pwd)
[ $# -ge 3 ] || { sed -n '5,40p' "$0" >&2; exit 2; }
name=$1 cdir=$(cd "$2" && pwd) tests=$(cd "$3" && pwd); shift 3
stock=${VLT_STOCK:-/usr/local/src/verilator}
work=${BENCH_WORK:-$HOME/build/svcd-bench}/$name
repeat=${REPEAT:-3}
maxc=${MAX_CYCLES:-0}
threads=("${@:-1 4}")
threads=(${threads[@]})
args=(${ARGS:-})
pass=${PASS:-.}
if [ -n "${VERILATOR_ARGS:-}" ]; then
    vargs=($VERILATOR_ARGS)
else
    # RTLMeter's command, less "verilator", the trace options and "$@"
    vargs=($(grep -m1 '^verilator ' "$cdir/_verilate/cmd" | sed 's/^verilator //; s/"\$@"//' \
        | tr ' ' '\n' | grep -vE '^(--trace|--trace-vcd|--trace-fst|\+define\+__RTLMETER_TRACE_(VCD|FST))$'))
fi
[ ${#vargs[@]} -gt 0 ] || { echo "bench: no verilator command (VERILATOR_ARGS or $cdir/_verilate/cmd)" >&2; exit 2; }

"$lib/verilator/mkroot.sh" "$stock" "$work/root-svcd" svcd >/dev/null
"$lib/verilator/mkroot.sh" "$stock" "$work/root-stock" stock >/dev/null
if [ ! -d "$work/src" ]; then
    mkdir -p "$work/src"
    for f in filelist verilogSourceFiles verilogIncludeFiles cppSourceFiles; do
        [ -e "$cdir/$f" ] && cp -rL "$cdir/$f" "$work/src/"
    done
    if [ -n "${SRC_FIXUP:-}" ]; then ( cd "$work/src" && eval "$SRC_FIXUP" ); fi
fi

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

verilate() { # T kind(vcd|fst) objdir
    local t=$1 k=$2 o=$3
    [ -f "$o/Vsim.mk" ] && return
    mkdir -p "$o"
    local K=${k^^}
    ( cd "$work/src" && VERILATOR_ROOT="$stock" "$stock/bin/verilator" "${vargs[@]}" \
        --trace-$k +define+__RTLMETER_TRACE_$K --threads "$t" -Mdir "$o" ) > "$o.verilate.log" 2>&1 \
        || { echo "bench: verilator failed, see $o.verilate.log" >&2; exit 1; }
}

build() { # T build(stock|svcd|fst)
    local t=$1 r=$2 d="$work/T$1"
    local src=$d/obj root=$work/root-$r
    if [ "$r" = fst ]; then src=$d/obj-fst; root=$work/root-stock; verilate "$t" fst "$src"
    else verilate "$t" vcd "$src"; fi
    if [ ! -x "$d/Vsim-$r" ]; then
        rm -rf "$d/build-$r"
        cp -r "$src" "$d/build-$r"
        # VERILATOR_ROOT on the command line: Vsim.mk sets it to the root
        # that verilated, which overrides the environment
        make -s -j "$(nproc)" -C "$d/build-$r" -f Vsim.mk VM_PARALLEL_BUILDS=1 \
            VERILATOR_ROOT="$root" > "$d/build-$r.log" 2>&1 \
            || { echo "bench: build failed, see $d/build-$r.log (FST needs lz4.h: CPATH, LIBRARY_PATH)" >&2; exit 1; }
        # (grep -c, not -q: with pipefail, nm's SIGPIPE would fail the test)
        local n; n=$(nm "$d/build-$r/Vsim" | grep -c svStart || true)
        if [ "$r" = svcd ] && [ "$n" = 0 ]; then echo "bench: $r build lacks the drop-in" >&2; exit 1; fi
        if [ "$r" != svcd ] && [ "$n" != 0 ]; then echo "bench: $r build has the drop-in" >&2; exit 1; fi
        cp "$d/build-$r/Vsim" "$d/Vsim-$r"
    fi
}

run() { # T binary mode -> seconds
    local t=$1 bin=$2 mode=$3 rd="$work/T$1/run"
    rm -rf "$rd" && mkdir -p "$rd" && cp -r "$tests"/. "$rd/"
    local sargs=(+verilator+quiet "${args[@]}")
    [ "$maxc" != 0 ] && sargs+=(+max_cycles="$maxc")
    [ "$mode" != none ] && sargs+=(+trace)
    local envs=(SVCD=1)
    case $mode in pre|predef) envs+=(LD_PRELOAD="$PRELOAD") ;; svcd0) envs+=(SVCD_CTL=0) ;; esac
    local cpus=${CPUS:-$(pcpus $((t + 1)))}
    if [ "$mode" = defer ] || [ "$mode" = predef ]; then
        local wc=${WORKER_CPUS:-$(others "$cpus")} nw
        nw=$(echo "$wc" | tr , '\n' | awk -F- '{ n += NF == 2 ? $2 - $1 + 1 : 1 } END { print (n > 10 ? 10 : n) }')
        envs+=(SVCD_DEFER=1 SVCD_WORKERS="${WORKERS:-$nw}" SVCD_WORKER_CPUS="$wc")
    fi
    local t0 t1
    t0=$(date +%s.%N)
    ( cd "$rd" && env "${envs[@]}" taskset -c "$cpus" "$bin" "${sargs[@]}" > stdout.log 2>&1 ) \
        || { echo "FAILED (exit status): $bin $mode" >&2; tail "$rd/stdout.log" >&2; exit 1; }
    t1=$(date +%s.%N)
    grep -qE "$pass" "$rd/stdout.log" || { echo "FAILED: $bin $mode" >&2; tail "$rd/stdout.log" >&2; exit 1; }
    if grep -q "svcd preload:" "$rd/stdout.log"; then echo "bench: preload refused: $(grep "svcd preload:" "$rd/stdout.log")" >&2; exit 1; fi
    echo "$t1 - $t0" | bc
}

if [ -n "${PRELOAD:-}" ]; then
    [ -f "$PRELOAD" ] || { echo "bench: no preload $PRELOAD" >&2; exit 1; }
    PRELOAD=$(cd "$(dirname "$PRELOAD")" && pwd)/$(basename "$PRELOAD")
    modes=(${MODES:-none vcd fst svcd defer pre predef})
else
    modes=(${MODES:-none vcd fst svcd defer})
    case " ${modes[*]} " in *" pre "*|*" predef "*) echo "bench: pre and predef need PRELOAD" >&2; exit 1 ;; esac
fi
printf "%-8s" threads; for m in "${modes[@]}"; do printf " %8s" "$m"; done
printf " %9s %8s %8s  %s\n" "vcd MB" "fst MB" "svcd MB" "exports"
for t in "${threads[@]}"; do
    build "$t" stock
    build "$t" svcd
    build "$t" fst
    d=$work/T$t
    best() { local b=$1 m=$2; for _ in $(seq "$repeat"); do run "$t" "$b" "$m"; done | sort -g | head -1; }
    # Order within a time step is not significant (it changes in parallel
    # runs): byte-identical is best, equivalent is required.
    # The export goes through a pipe: a full-length VCD can be tens of GB.
    check() {
        if "$lib/build/svcd" export-vcd "$d/run/trace.svcd" -o /dev/stdout | cmp -s - "$d/ref.vcd"; then
            echo identical
            return
        fi
        "$lib/build/svcd" export-vcd "$d/run/trace.svcd" -o "$d/exp.vcd"
        if wavediff "$d/ref.vcd" "$d/exp.vcd" >/dev/null 2>&1; then echo equivalent; else echo DIFFERS; fi
        rm -f "$d/exp.vcd"
    }
    declare -A secs=()
    vmb=- fmb=- smb=- ex=""
    # The reference VCD first: the exports are compared with it
    ordered=(vcd); for m in "${modes[@]}"; do [ "$m" != vcd ] && ordered+=("$m"); done
    for m in "${ordered[@]}"; do
        case $m in
        none|vcd|pre|predef) bin=$d/Vsim-stock ;;
        fst) bin=$d/Vsim-fst ;;
        svcd|svcd0|defer) bin=$d/Vsim-svcd ;;
        esac
        if [ "$m" = vcd ] && [[ ! " ${modes[*]} " =~ " vcd " ]]; then
            run "$t" "$bin" vcd > /dev/null
        else
            secs[$m]=$(best "$bin" "$m")
        fi
        case $m in
        vcd) mv "$d/run/trace.vcd" "$d/ref.vcd"; vmb=$(( $(stat -c %s "$d/ref.vcd") / 1048576 )) ;;
        fst) fmb=$(( $(stat -c %s "$d/run/trace.fst") / 1048576 )) ;;
        svcd|svcd0|defer|pre|predef)
            [ "$m" = svcd ] && smb=$(( $(du -sb "$d/run/trace.svcd" | cut -f1) / 1048576 ))
            ex="$ex $m:$(check)" ;;
        esac
    done
    printf "%-8s" "$t"; for m in "${modes[@]}"; do printf " %8.2f" "${secs[$m]}"; done
    printf " %9s %8s %8s %s\n" "$vmb" "$fmb" "$smb" "$ex"
    rm -rf "$d/ref.vcd" "$d/run"
    unset secs
done
