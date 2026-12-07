#!/bin/bash
# SPDX-License-Identifier: GPL-3.0-or-later
# SPDX-FileCopyrightText: 2026 D. Kevin Cameron
#
# bench-vortex.sh [THREADS...]
#
# bench-rtlmeter.sh on RTLMeter's Vortex in configuration "sane" (2
# clusters x 4 cores), running saxpy to the end.  Sources come from an
# RTLMeter compile of Vortex:mini (RTLMETER, default /usr/local/src/rtlmeter,
# work directory work_qal_vortex_tr); the defines make it "sane".
set -euo pipefail
here=$(cd "$(dirname "$0")" && pwd)
rtlm=${RTLMETER:-/usr/local/src/rtlmeter}
export VERILATOR_ARGS="--cc --main --exe --timing --quiet-stats -Wno-fatal --prefix Vsim --top-module tb \
 +incdir+verilogIncludeFiles +define+FPU_FPNEW=1 +define+NDEBUG=1 \
 +define+NUM_CLUSTERS=2 +define+NUM_CORES=4 +define+NUM_THREADS=8 +define+NUM_WARPS=4 \
 +define+SIMULATION=1 +define+XLEN_32=1 +define+__RTLMETER_MAIN_CLOCK=tb.clk \
 -f filelist --trace-max-width 2048"
export ARGS="+iterations=1"
export PASS="TEST PASSED|max_cycles reached"
# RTLMeter's Vortex memory model does not write its DPI output (rdatap)
# on write requests, so Verilator copies an uninitialized temporary (stack
# garbage: host pointers) into tb.mem_rsp[0].data_d.  Unused by the design
# (valid is low), but it is in the waveform and differs between any two
# runs.  Zero it in the bench's private copy.
export SRC_FIXUP='sed -i "s|^  const uint64_t addr = block_addr \* MEM_BLOCK_SIZE;  // Byte address\$|&\n  std::memset(rdatap, 0, MEM_BLOCK_SIZE);  // svcd bench: no stack garbage in the trace|" cppSourceFiles/memory.cpp
grep -q "svcd bench: no stack garbage" cppSourceFiles/memory.cpp || { echo "bench: memory.cpp patch failed" >&2; exit 1; }
grep -q "<cstring>" cppSourceFiles/memory.cpp || sed -i "1i #include <cstring>" cppSourceFiles/memory.cpp'
exec "$here/bench-rtlmeter.sh" vortex "$rtlm/work_qal_vortex_tr/Vortex/mini/compile-0" \
    "$rtlm/designs/Vortex/tests/saxpy" "$@"
