# Super-VCD (libsvcd)

A fragmented waveform store for parallel and federated simulation.  Each
simulator (or each slice of one) appends raw change records to a buffer in
memory; when the buffer passes the segment size (default 128 MiB) the
process forks and the child compresses it (zstd) into a numbered segment
file, so compression and disk I/O stay off the simulation's threads.  The
files are the truth: `schema`, `NNNNNN.seg` (header, keyframe, log,
footer, hashes) and an append-only `manifest`.  The plan this belongs to is
`../WAVE-STORE-PLAN.md` (index, live viewing, images, nvc, Surfer).

Licence: GPL-3.0-or-later (`COPYING`).  The Verilator drop-in in
`verilator/include` is modified from Verilator's own files (LGPL-3.0-only
OR Artistic-2.0) and compiles libsvcd in, so a runtime built from it is GPL.

## Build

    smak            # build/libsvcd.a, build/libsvcd.so, build/svcd
    build/svcd info|check|export-vcd STORE

No link dependencies: zstd is loaded with dlopen (raw segments if absent).

## Verilator

`verilator/include/verilated_vcd_c.{h,cpp}` replace Verilator's VCD writer
with the same classes.  A model built against them records
`open("x.vcd")` into the store `x.svcd/` and
`svcd export-vcd x.svcd` writes the VCD the stock writer would have written,
byte for byte (the exporter replays Verilator's output buffering, including
its parallel trace buffers).  Environment:

| Variable | Effect |
|---|---|
| `SVCD=0` | stock VCD text output (same binary) |
| `SVCD_VCD=1` | also export the VCD at close() |
| `SVCD_SEGMENT` | segment size, e.g. `64M` |
| `SVCD_ZSTD` | zstd level, 0 = raw |
| `SVCD_SAVERS` | saver children alive at once (default 2) |
| `SVCD_DIR` | store directory instead of `x.svcd` |

A user-supplied `VerilatedVcdFile` or `rolloverSize()` keeps the stock path.

`verilator/mkroot.sh STOCK_ROOT DEST` makes a shadow `VERILATOR_ROOT`
(links to a built Verilator, with the drop-in swapped in).

## Tests

`tests/run-verilator.sh` runs Verilator's own tests that write VCD
(scenarios vlt and vltmt) on the stock runtime and on the drop-in with
4 KiB segments, then requires every VCD to match the one exported from the
store, every store to pass `svcd check` (hashes plus keyframe replay), and
no test to fail only with the drop-in.  Needs `wavediff` (Verilator's VCD
comparison tool, hudson-trading/wavetools).

`tests/bench-vortex.sh [THREADS...]` times RTLMeter's Vortex (2 clusters x
4 cores, saxpy) with no trace, stock VCD and Super-VCD.

## Results (2026-12-06, i9-12900H, Verilator 5.051 devel)

Verilator suite: 143 VCD files from 104 tests, all byte-identical; 135
stores (57 traced in parallel) pass `svcd check`; the same 9 tests fail on
both runtimes (debug and coverage binaries missing from the Verilator tree).

Vortex sane, saxpy, 20,000 cycles, best of 2, traces byte-identical:

| threads | no trace | stock VCD | Super-VCD | VCD | store |
|---|---|---|---|---|---|
| 1 | 7.8 s | 27.4 s | 27.1 s | 721 MB | 33 MB |
| 4 | 2.6 s | 12.0 s | 11.2 s | 722 MB | 34 MB |

On this design 65% of a traced run is Verilator's per-dump change detection
in the generated model (`trace_chg_*`); the output format is under 1%.
