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
The preload (`verilator/preload`) compiles in ldx's `ldx_hook_x86.c`
(`LDX_X86`, default `/usr/local/src/ldx/examples/x86-runtime`), which is
under ldx's dual licence (PolyForm Noncommercial or commercial), not GPL.

## Build

    smak            # build/libsvcd.a, build/libsvcd.so, build/svcd
    smak preload    # build/libsvcd-vlt-preload.so (VERILATOR_ROOT, LDX_X86)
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

### Stock binaries: the preload

`build/libsvcd-vlt-preload.so` (`make preload`) records a model that was
built against Verilator's own runtime, without rebuilding it:

    LD_PRELOAD=libsvcd-vlt-preload.so ./Vmodel +trace

The result is the same store the drop-in writes, and the environment
variables are the same, deferred tracing included.  At load time the
library does the following:

1. It reads the executable's symbol table. A PIE executable's own
   functions are not in the dynamic table, and calls inside it bypass
   LD_PRELOAD.
2. It finds the runtime's functions and patches 16 entry points with ldx's
   x86-64 entry patching (`ldx/examples/x86-runtime`):
   - `VerilatedVcd::open`, `openNextImp`, `closePrev`, `closeErr`, `flush`
     and `declare`;
   - the nine per-change `full*` functions;
   - `VerilatedTrace::dump`. The VCD hooks that dump calls are inlined into
     it in a normal `-Os` runtime build, so it is re-implemented whole.
3. A `VerilatedVcd` that is not recording calls the originals through
   their trampolines.

The library reads and writes the runtime's objects directly. It is built
against the headers of the same Verilator version as the model
(`VERILATOR_ROOT`, compiled with `-fno-access-control`). At start-up it
checks the version string and every symbol, and after `open()` it checks
the object layout. If anything is missing or different, it warns and the
model writes plain VCD.

| Variable | Effect |
|---|---|
| `SVCD_PRELOAD_VERBOSE=1` | report what was patched and recorded |
| `SVCD_PRELOAD_FORCE=1` | patch even if the model's Verilator version differs |

Limits:
- Linux x86-64 only.
- The binary must not be stripped.
- Up to 16 stores can be open at once; further files are written as plain
  VCD.
- A model built with `-fsanitize=address` needs
  `ASAN_OPTIONS=verify_asan_link_order=0`.
- Deferred tracing falls back to in-process tracing for force/release only
  when the model's symbol table shows a `VlForce` function. The drop-in
  knows this from its header instead.
- Programs started by the model inherit `LD_PRELOAD`. A program without
  `VerilatedVcd` is left alone, at a cost of about 1.5 ms at start-up.

## nvc

`nvc --wave=x.svcd --format=svcd` (nvc master, `src/rt/wave.c`, with
this library's writer vendored in `thirdparty/svcd`) writes a store in
the `nvc` dialect (`include/svcd_nvc.h`).  Each dumped signal has a net
tap on it, an in-line receiver called at the event in every delta cycle,
which appends the signal's raw bytes to the log: no formatting, no
postponed callbacks.  The declarations are nvc's FST ones; the schema
keeps the VCD header FST gives them and, per variable, how nvc formats
its values.  At the end of a time step past the segment size the log is
sealed, with the signals' values as the keyframe.

`svcd export-vcd x.svcd -o x.vcd` writes a VCD equal (wavediff) to what
`nvc --format=vcd` writes for the same run: values formatted as nvc's
FST writer formats them, a handle written when its value is not the one
written last (FST drops repeats), delta cycles folded into their time
step.  `svcd check` replays each segment from the previous keyframe.

## Index

Where runs, slices and segments are, kept in Valkey or Redis (any RESP2
server; plan, step 4).  The files stay the truth: each store has an
`ident` file (run, slice, host, pid, state, command), and
`svcd reindex PATH...` rebuilds every key from the stores under the paths.

A writer joins in when `SVCD_INDEX` is set (`unix:/path`, `host:port`):
it registers its slice when it opens the store, each saver child
announces its segment after writing it (sockets and poll only, so it is
safe in a child forked from a threaded simulator), and the slice is marked
done at close.  Nothing is added to the simulator's hot path.  An index
that cannot be reached costs one warning and is left alone for the rest
of the run.  The run and slice come from `SVCD_RUN` (or
`SVCD_RUN_PREFIX/<store name>`, or `<store name>@<host>:<pid>`) and
`SVCD_SLICE` (default `0`).  Keys: `include/svcd_index.h`.

    svcd find                    runs, newest first: slices, state, time reached, result
    svcd find RUN                its slices (host, pid, path, heartbeat) and segments
    svcd find RUN TIME           the segment of each slice that holds TIME
    svcd set RUN result=fail fail_time=12ns message=...
    svcd find --failed [PREFIX]  failed runs, with `surfer STORE -C 'cursor_set 12ns'`
    svcd reindex [--clear] PATH...

`regress` (sv2ghdl) records into the index when `SVCD_INDEX` is set: each
block runs with `SVCD_RUN_PREFIX=regress/<run dir>/<block>`, and each
result goes to `regress/<run dir>/<block>/<test>` with its status,
message, log and, from nvc or GHDL report lines, the failure time; so a
failing test whose store is named after it opens at its failure.
`results.db` stays the history; the index is the live layer.

No server is needed to build or use libsvcd.  For the tests,
`valkey-server` from Debian's package runs as any user (unpacked with
`dpkg-deb -x` under `~/.local`).

## Surfer

Surfer opens a store like a file: `surfer x.svcd` (any directory with a
`schema` and a `manifest`; native builds other than Windows).  The Rust
crate `svcd` (`rust/`, built into Surfer) compiles the reading half of
this library and gives wellen what it needs:

- the hierarchy: the schema's VCD header, parsed by wellen's own VCD
  reader, so a store shows the same scopes, names and VHDL types as a
  VCD of the same run;
- the signals: `svcd_nvc_replay()` passes every time step and each
  changed handle's VCD value token, which go into wellen's encoder.

The whole store is replayed when it is opened, as wellen reads a whole
VCD body: segments in parallel, each from the keyframe before it
(`svcd_nvc_replay_segments()`), fed to the encoder in order.  Loading
only the signals on screen needs a signal source of our own, and wellen
0.25 exports neither `SignalSourceImplementation` nor the encoder's
`append` (which its VCD reader parallelises with); that comes with
Surfer's own container for stores (plan, step 5).

Opening the 256-cell nvc run above (185 MB store, 32 M changes, 1794
variables), as Surfer does, then loading every signal
(`cargo run --release -p svcd --example load_time`):

| file | open | load all | total |
|---|---|---|---|
| store | 2.6 s | 0.14 s | 2.7 s |
| FST (63 MB) | 0.15 s | 2.5 s | 2.6 s |
| VCD (616 MB) | 0.6 s | 0.1 s | 0.7 s |

Of the store's 2.6 s, decompressing and walking the log is about 1 s of
CPU and formatting 543 MB of value tokens 1.7 s (both in parallel); the
rest is wellen's encoder, on one thread.

`cargo test -p svcd` compares, for every variable, the changes wellen
reads from a store with those it reads from nvc's VCD of the same run
(one segment and many); Surfer's snapshot tests `svcd_store_from_nvc`
and `svcd_store_from_nvc_as_vcd` render the two and must be the same
picture.

## Tests

`tests/run-verilator.sh` runs Verilator's own tests that write VCD
(scenarios vlt and vltmt) on the stock runtime and on the drop-in with
4 KiB segments, then requires every VCD to match the one exported from the
store, every store to pass `svcd check` (hashes plus keyframe replay), and
no test to fail only with the drop-in.  `-d` does the same with deferred
tracing (3 dumps per block, so most blocks start from a primed snapshot).
`-p` runs the same checks with the stock runtime and the preload instead of
the drop-in, and combines with `-d`.  Needs `wavediff` (Verilator's VCD
comparison tool, hudson-trading/wavetools).

`tests/run-nvc.sh NVC_SRC NVC_BUILD` runs nvc's own waveform tests
(`test/regress`, option `wave`) with `--format=vcd` and with
`--format=svcd` (256-byte segments), then requires every store to pass
`svcd check` and its export to equal nvc's VCD (wavediff).

`tests/run-index.sh` starts a private Valkey (or Redis) on a unix socket
and checks registration, segments announced by the savers, `find`,
`set` and `--failed`, that `reindex --clear` gives back what the writers
announced, a writer that died (`dead` after reindex), a moved store, a
writer with no index (one warning, store whole) and nvc scopes; skipped
when no server is installed.

`tests/bench-vortex.sh [THREADS...]` times RTLMeter's Vortex (2 clusters x
4 cores, saxpy) with no trace, Verilator's VCD and FST writers, the drop-in
(in-process and deferred) and the preload on the stock binary (in-process
and deferred), simulation pinned to P-cores, workers on the rest.  Every
store's export is compared with the stock VCD.

## Results (i9-12900H, Verilator 5.051 devel)

nvc waveform tests: 28 of 28 equal (wavediff), every store passes
`svcd check` (up to 22 segments each).

nvc, 256 cells (LFSR vector, counter, integer, enum, real each), 20,000
cycles, 32 M value changes over 40,001 time steps, export equal to
`--format=vcd`:

| dump | time | size |
|---|---|---|
| none | 1.2 s | - |
| svcd (zstd 1, default) | 2.1 s | 185 MB |
| svcd zstd 3 | 2.2 s | 170 MB |
| FST | 5.9 s | 63 MB |
| VCD | 8.1 s | 616 MB |

Tracing costs the simulation 0.9 s with svcd against 4.6 s with FST.  The
store is raw values (a `std_logic_vector(31 downto 0)` is 32 bytes) under
fast compression; at zstd 6 and above the two saver processes fall
behind and the simulation waits.  Recompressing sealed segments elsewhere
is left for later.

Verilator suite: 143 VCD files from 104 tests, all byte-identical, in-process
and deferred; 135 stores pass `svcd check` (57 traced in parallel
in-process; deferred: 118 by replay workers, 17 fell back: 16 use
force/release, 1 has two models); the same 9 tests fail on both runtimes
(debug and coverage binaries missing from the Verilator tree).

Verilator suite through the preload (stock runtime, `-p`), in-process and
deferred: the same 143 VCD files byte-identical, 133 stores pass `svcd
check`, the same 9 failures as stock.  Two runs are refused: the test
built with `--runtime-debug` (`_GLIBCXX_DEBUG` containers, a different
layout), which writes plain VCD as it should.

Benchmarks (2026-12-07, `tests/bench-vortex.sh 1 4` and
`tests/bench-rtlmeter.sh`, best of 2, simulation pinned to P-cores,
deferred workers (10) on the other cores, every export byte-identical to
the stock VCD).  "stock" is Verilator's own runtime; "pre" is the same
stock binary run with the preload.

Vortex sane, saxpy run to completion (~20,000 cycles, 40,000 dumps of a
628 KB / 994 KB model state):

| threads | no trace | VCD | FST | drop-in | drop-in deferred | pre | pre deferred | VCD | FST | store |
|---|---|---|---|---|---|---|---|---|---|---|
| 1 | 63.4 s | 227.1 s | 233.6 s | 220.5 s | 92.7 s | 224.1 s | 97.4 s | 14,981 MB | 436 MB | 584 MB |
| 4 | 21.1 s | 104.2 s | 242.0 s | 95.9 s | 40.1 s | 93.9 s | 41.6 s | 15,012 MB | 436 MB | 613 MB |

VeeR-EH1 default, cmark, first 500,000 cycles (1,000,000 dumps of a
1.2 MB model state), 1 thread:

| no trace | VCD | FST | drop-in | drop-in deferred | pre | pre deferred | VCD | FST | store |
|---|---|---|---|---|---|---|---|---|---|
| 2.0 s | 25.5 s | 27.2 s | 24.7 s | 42.0 s | 22.0 s | 42.1 s | 5,881 MB | 134 MB | 397 MB |

In-process, most of a traced run is Verilator's per-dump change detection
in the generated model (`trace_chg_*`, 65% on Vortex); the output format
is under 1%, so the in-process store is only a little faster than VCD.
Deferred tracing moves the change detection to the workers.  What is left
on the simulation threads is the state copy (about 1 s at 4 threads on
Vortex, ~35-40 GB/s) and memory-bandwidth contention with the workers.

Deferred tracing pays when copying the state costs less than the change
detection it replaces.  On Vortex (3 ms of simulation per cycle) it is
2.4 times faster than VCD at 1 thread and 2.6 times at 4.  On EH1 the
state is 1.2 MB, mostly memories the trace never reads, and a dump comes
every 2 us of simulation.  Copying it (35 us per dump) costs more than
change detection does, so deferred is slower there.  Next step: copy only
the byte ranges the trace callbacks read.

FST has one writer thread, so at 4 threads it is slower than VCD.

The 2026-12-06 numbers for "stock VCD" (234.8 s and 105.7 s) were in fact
the drop-in's SVCD=0 path.  The old bench passed VERILATOR_ROOT in the
environment, and the generated Vsim.mk overrides that, so both builds got
the drop-in.  The bench now passes it on the make command line and checks
each binary for the drop-in.  The true stock numbers are close to the old
ones (227.1 s and 104.2 s).
