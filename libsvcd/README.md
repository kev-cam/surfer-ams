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
| `SVCD_DEFER=1` | deferred tracing (below) |
| `SVCD_WORKERS` | deferred: replay workers (default half the CPUs) |
| `SVCD_WORKER_CPUS` | deferred: CPU list for the workers, e.g. `12-19` |
| `SVCD_BLOCK` | deferred: dumps per block/segment (default from `SVCD_RING_MB`, 512) |
| `SVCD_STREAM=0` | deferred: plain memcpy for snapshots |
| `SVCD_COPY_THREADS` | deferred: threads sharing each copy (default: the model's pool + main) |
| `SVCD_STATS=1` | deferred: report copy time and time spent waiting for workers |

A user-supplied `VerilatedVcdFile` or `rolloverSize()` keeps the stock path.

### Deferred tracing

With `SVCD_DEFER=1` the simulation threads do no change detection.  At
each dump the main thread copies the model's state (the generated `Syms`
object, which holds the root module) into a shared-memory ring with
non-temporal stores, split over the model's own threads (idle during
`dump()`), and returns.  Replay workers, forked at the first dump, take
blocks of consecutive dumps: a worker primes Verilator's old-value store
with a const and full trace of the snapshot before its block (output
dropped), then runs the model's own generated `trace_chg`/`trace_full` code
on each snapshot in place in the ring (pointers inside it rebased) and
writes the block as one segment.  Flush and `openNext` calls between dumps
ride in the next snapshot's header.  The store is the one in-process
tracing makes, except that workers trace sequentially, so the
parallel-buffer markers are absent and a model traced in parallel can
export with a different layout (not content) than stock parallel output.
`verilator/include/svcd_trace_imp.h` is `verilated_trace_imp.h` with the
hook in `dump()`.

Falls back to in-process tracing (with a warning) when there is not exactly
one model, the callbacks' state is not inside one allocation, or the model
uses force/release (`VlForceVec` keeps forced values on the heap, outside
the snapshot; the shadow root's `verilated_force.h` flags it).  If a worker
dies mid-run the simulation goes on: the first block without a segment
becomes a `GAP` marker, later worker segments are removed, and tracing
continues in-process from a full dump (`SVCD_TEST_WORKER_FAIL=N` kills
block N's worker, to test this).  Other state the trace code might read
through heap pointers would not be snapshotted; the test runner's `-d`
mode checks the Verilator suite for it.  The workers could run on other
machines: they need the snapshots and the model's trace code, nothing else.

`verilator/mkroot.sh STOCK_ROOT DEST` makes a shadow `VERILATOR_ROOT`
(links to a built Verilator, with the drop-in swapped in).

## Tests

`tests/run-verilator.sh` runs Verilator's own tests that write VCD
(scenarios vlt and vltmt) on the stock runtime and on the drop-in with
4 KiB segments, then requires every VCD to match the one exported from the
store, every store to pass `svcd check` (hashes plus keyframe replay), and
no test to fail only with the drop-in.  `-d` does the same with deferred
tracing (3 dumps per block, so most blocks start from a primed snapshot).  Needs `wavediff` (Verilator's VCD
comparison tool, hudson-trading/wavetools).

`tests/bench-vortex.sh [THREADS...]` times RTLMeter's Vortex (2 clusters x
4 cores, saxpy) with no trace, stock VCD, Super-VCD and deferred Super-VCD
(simulation pinned to P-cores, workers on the rest).

## Results (2026-12-06, i9-12900H, Verilator 5.051 devel)

Verilator suite: 143 VCD files from 104 tests, all byte-identical, in-process
and deferred; 135 stores pass `svcd check` (57 traced in parallel
in-process; deferred: 118 by replay workers, 17 fell back: 16 use
force/release, 1 has two models); the same 9 tests fail on both runtimes
(debug and coverage binaries missing from the Verilator tree).

Vortex sane, saxpy run to completion (~20,000 cycles, 40,000 dumps of a
628 KB / 994 KB model state), best of 2, every export byte-identical to the
stock VCD.  Simulation pinned to P-cores; deferred workers (10) on the
other cores:

| threads | no trace | stock VCD | Super-VCD | deferred | VCD | store |
|---|---|---|---|---|---|---|
| 1 | 64.3 s | 234.8 s | 225.0 s | 92.9 s | 14,981 MB | 584 MB |
| 4 | 18.9 s | 105.7 s | 90.3 s | 38.7 s | 15,012 MB | 613 MB |

In-process, 65% of a traced run is Verilator's per-dump change detection in
the generated model (`trace_chg_*`); the output format is under 1%.
Deferred tracing moves that work to the workers: what is left on the
simulation threads is the state copy (about 1 s at 4 threads, ~40 GB/s)
and memory-bandwidth contention with the workers.
