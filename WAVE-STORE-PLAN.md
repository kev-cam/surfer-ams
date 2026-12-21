# Wave store: plan

Status: written 2026-12-06 from the architecture notes of that day. Named
Super-VCD (`libsvcd`, tool `svcd`, store `<name>.svcd/`), GPL, in this
repository under `libsvcd/` (format, tools and results: `libsvcd/README.md`).
Updated 2026-12-20: phases 1 to 7 are built, phase 8 is under way (see
`AMS-RF-PLAN.md`), and the decisions below were all settled by what was
built. What is left is in "Still open".

## Where it stands (2026-12-20)

| # | Phase | State |
|---|---|---|
| 0 | Spec and spike | Done (fork-per-segment and saver-process both kept) |
| 1 | Library core | Done: writer, reader, `svcd` tool, deferred tracing (59206155, 419e6e08) |
| 2 | nvc writer | Done: `nvc --format=svcd` (nvc f7e18fa02), on the in-line taps (nvc 23458f4c2) |
| 3 | Surfer reader | Done: Surfer opens stores (f22e5473) |
| 4 | Index | Done: Valkey or Redis (3fbc391c); `svcd-index` runs the machine's server (eb6934a8); sv2ghdl `regress` records runs and results when `SVCD_INDEX` is set |
| 5 | Live | Done: following a store (c1b2294f, 70b914e2), mmappable cache (7f9a46c7), control channel with pause, step, run-until and select-what-is-recorded (through 81fb5d1e) |
| 6 | Verilator | Done: drop-in runtime in libsvcd; preload for stock binaries in ldx (`simulators/verilator/svcd-preload`, ldx 2c502ce, d3aa5b3); benchmarks in `libsvcd/README.md` |
| 7 | Images | Done 2026-12-15 (c6f61584): see the phase table |
| 8 | AMS / RF | Under way: PWL, Xyce and VACASK stores (tran, AC, noise, HB), spectra, `svcd diff`, Bode view, FFT |

Later writers: Xyce and VACASK write stores (2026-12-15). iverilog does not.

### Still open

- Per-signal hashes in the segment directories, so the first divergence of
  two runs is found without decompressing equal data (`svcd diff` replays
  the segments today).
- The regression queue in the index (tests of a gate pulled by several
  hosts): not built.
- Surfer recording a live link that writes no store (CXXRTL) as its own
  slice: not built.
- A reader for the web build: not built (stores are native-only).
- Verilator: deferred tracing on VeeR-EH1 is slower than VCD because it
  copies the whole 1.2 MB state per dump (next: copy only the byte ranges
  the trace reads); on Vortex it does not get faster from 4 to 8 threads
  (not profiled).
- A slice that rewinds time (optimistic federation): not supported in
  version 1, by design.

## What this is

A shared library that simulators write waveform data through and that viewers
read it through, built for parallel and federated runs:

- each slice of a simulation writes its own data; nothing is merged on the
  write side;
- the data is cut into segments below 1 GB;
- a segment is built in memory and saved by a forked child, so compression and
  disk I/O happen outside the simulator;
- an index in Redis or Valkey locates data among the segments and doubles as
  the live layer for regression runs;
- a store can live in, or be packed into, a qcow2 image so it moves as one file.

This replaces the earlier next step for live attach (a history store inside an
nvc CXXRTL server). The store is the history; live attach becomes "Surfer
follows the store", with a small separate channel for pause, step and
selecting what is recorded.

## Terms

| Term | Meaning |
|---|---|
| Run | One simulation. All its slices share one run id. |
| Slice | One writer's share of a run: a federation node (nvc, Verilator, Xyce, ...), an nvc partition thread (`NVC_PARTITIONS`), a Verilator thread, or Surfer when it records a live link. |
| Segment | One piece, below 1 GB, of one slice's data, covering a time range. "Chunk" is avoided because `make_federated.py` uses it for a piece of the design. |
| Store | A directory tree holding runs. May be a plain directory, a mounted image, or a disk of a qemu guest. |

## Shape

```
 slice A (nvc)         slice B (Verilator)      slice C (Surfer recording a live link)
   append log             append log               append log
      | fork                 | fork                   | fork
   saver child            saver child              saver child
      v                      v                        v
 store/run/A/*.seg     store/run/B/*.seg       store/run/C/*.seg     <- the truth
      \______________________|________________________/
                             | announce (rebuildable from the files)
                     Redis / Valkey index  <---- regress: runs, queue, results
                             |
              Surfer, the svcd tool, run-to-run diff
```

Two rules hold everything together:

1. **The simulator only appends.** Everything expensive (per-signal
   transposition, compression, indexing, disk, talking to the index) happens in
   the child.
2. **The files are the truth.** Every segment is self-describing and every
   slice has an append-only manifest. The index can be lost, or the store
   moved, and `svcd reindex` rebuilds it.

## Write path

Hot path, in the simulator:

- `wdb_time(t)` when time advances, `wdb_put(sig, value)` on a change. Both are
  inline: a bump-pointer copy of a signal id and the raw value bytes into the
  open segment's buffer. The size of a value is fixed by its declaration, so no
  length is stored. No formatting, no compression, no locks (one buffer per
  writing thread).
- Signals are declared once with a type, a width and, where the simulator has
  one, a pointer to the live value.

Rollover, when the buffer reaches the segment size (default 256 MB raw, hard
limit below 1 GB), when a wall-clock interval passes (so a live viewer is never
far behind), or on request:

1. The parent forks, switches to a fresh buffer and carries on.
2. The child takes the **keyframe**: the value of every declared signal at the
   boundary, read through the live pointers from its copy-on-write image of the
   simulator. This costs the parent nothing and makes each segment readable on
   its own.
3. The child turns the log into per-signal columns, compresses them in
   independently decodable frames, writes a temporary file, syncs and renames
   it, appends a line to the slice's manifest, announces the segment to the
   index, and exits.
4. The parent reaps children at the next rollover. At most two children are
   alive at once; past that the parent waits (policy option: wait, or keep
   only summaries).

Measured on this machine (i9-12900H, Linux 6.12), 1 GB and 4 GB heaps, with and
without transparent huge pages:

- `fork` takes about 9 ms per GB of heap;
- afterwards the parent pays copy-on-write faults on the pages it writes while
  the child is alive: about 0.3 s per GB if it rewrites its whole heap.

So a 4 GB simulator that rolls over once a minute loses at most about 2%, and
normally much less because only its hot pages are written. The segment buffers
themselves are shared mappings (`memfd`), so they are never copied.

Because the buffers are shared mappings, a second mode costs little to add: a
**saver process** started once at initialisation and handed finished buffers by
file descriptor. Its cost does not depend on heap size and it does not fork a
threaded process; it keeps its own table of last values for keyframes. Fork per
segment is the default; phase 0 measures both on nvc and Verilator and sets the
rule for switching.

Threads: `fork` copies only the calling thread, so the child runs only library
code that takes no lock another thread could hold (own workspace for zstd, raw
`write`, no stdio), and rollover happens at a quiescent point (end of a time
step) so every thread's buffer is consistent.

Without live pointers (Surfer recording a link, or a tap-only writer) the
library keeps the last-value table itself.

## Segment and store format

```
<store>/<run>/<slice>/schema-<epoch>   hierarchy and signal table
<store>/<run>/<slice>/<seq>.seg            segments
<store>/<run>/<slice>/manifest              one line per segment, append-only
<store>/<run>/<slice>/open                  the open segment (shared mapping)
```

Paths inside a store are always relative.

A segment holds, in order: a header (format version, run, slice, sequence
number, time range, time unit, schema epoch); the keyframe; a directory with,
per signal, its frame, offset, change count, first and last change time, a hash
of its data and, for analog signals, minimum and maximum; the compressed
frames; a footer with a checksum. A file without a valid footer is ignored.
Blocks are typed and length-prefixed so a reader skips kinds it does not know.

Value kinds, in the format from version 1 even where a writer comes later:

- bit vectors with 2, 4 or 9 states; integers; reals; enumerations and strings;
  events; record fields as separate signals;
- net views: a signal can be marked as the `'driver`, `'other` or `'receiver`
  view of a net, or as a net-solver end with strength, and nets that cross
  slices carry the federation net index so a viewer can show one net with its
  ends in different slices;
- **piecewise-linear points**: value plus slope, or value plus an interpolation
  flag (to-do item 2, PWL);
- **tables**: one shared axis and many columns, for analog solver output, with
  the axis not limited to time (frequency, harmonic index, sweep parameter) for
  RF and spectral data.

The schema is a separate file with append-only epochs, so signals can be added
during a run (taps attached from a viewer).

The open segment has a committed-length word that the writer advances after
each complete record. A reader on the same host maps it and follows the run
with no protocol. Sealed segments are announced on an index stream. Remote
readers use `svcd serve` (range reads), added with multi-host support.

## Index (Redis or Valkey)

```
wdb:runs                     sorted set   start time -> run id
wdb:run:<run>                hash         design, command, host, repo SHAs, state, time reached, result
wdb:run:<run>:slices         set
wdb:slice:<run>:<slice>      hash         host, pid, store id, path, schema epoch, heartbeat, time reached
wdb:seg:<run>:<slice>        sorted set   start time -> sequence, end time, bytes, file
wdb:scope:<run>              hash         scope path -> slice (signals resolve in that slice's schema file)
wdb:net:<run>                hash         federation net index -> the slice:signal ends
wdb:act:<run>:<slice>:<seq>  bitmap       one bit per signal with changes in the segment (optional)
wdb:events:<run>             stream       segment sealed, schema epoch, slice finished
wdb:store:<id>               hash         host and path, or image file
```

A viewer asking for signals over a time window does one hash lookup per scope
and one range query per slice, then reads only the frames it needs.

Regression duty:

- run registry with heartbeats and time reached, so running tests and
  federation progress are visible live;
- a queue so tests of a gate can be pulled by several hosts;
- result to run to segments: a failing test opens in Surfer at its failure
  time;
- first divergence between two runs (last pass against first fail) from the
  per-signal hashes in the segment directories, without decompressing equal
  data.

`sv2ghdl/regress/results.db` (SQLite) stays the durable history; the index is
the live layer and the locator. The index never holds anything that cannot be
rebuilt from the files and `results.db`.

Neither Redis nor Valkey is installed here. Debian 13 packages both (Redis
8.0.2, Valkey 8.1.1); they speak the same protocol. The library talks the
protocol directly from the saver child (no client library in the simulator).

## Images (qemu)

- `svcd pack <run or store> -o run.qcow2`, `svcd mount`, `svcd unpack`.
  An image carries the manifests and a dump of its index entries, so on another
  machine `svcd reindex` restores lookups. `wdb:store:<id>` is the only thing
  that changes when a store moves.
- Access without root: `qemu-storage-daemon` exports the image through FUSE
  (checked here: a zstd qcow2 was exported, written and read as user `claude`),
  then a userspace filesystem driver opens it (`fuse2fs` for ext4, `squashfuse`
  for squashfs; neither is installed yet). With root: `qemu-nbd` and `mount`.
  In a qemu guest: attach as a virtio disk; a slice running in a guest writes
  straight to its own disk and the image is collected afterwards.
- Compression at four levels, used one at a time per stage:

| Level | When | How |
|---|---|---|
| Segment frames | while simulating | none, or zstd 1 to 3, in the saver child |
| Repack | after the run | `svcd repack`: frames rewritten at zstd 19 with a long window |
| Filesystem | live or archive image | btrfs with zstd (guest or root), squashfs or erofs for read-only archives |
| Image | transport | qcow2 compressed clusters (`qemu-img convert -c`, zstd) |

  When a compressing filesystem or image sits underneath, frames are written
  uncompressed so the simulator host spends no CPU on it at all.
- qcow2 also gives backing files (a reference run as the base, new runs as
  overlays) and snapshots.

## Integrations

### nvc

- `--format=svcd` beside `fst` and `vcd` in `src/rt/wave.c`, reusing its
  hierarchy walk and include/exclude selection. Events come through the in-line
  taps (commit 779c42a6e, branch `surfer-tap`) instead of queued watches: the
  tap function is the append.
- Records what FST cannot: `'driver` / `'other` / `'receiver` views,
  net-solver ends with strength, real record fields, spectral events.
- Slices: a federation node is one slice, named from the bridge; the
  `fed_names` net index links the ends of a net across slices. With
  `NVC_PARTITIONS` each runner thread has its own buffer.
- Check: for a subset of `test/regress`, dump FST and svcd in the same run,
  export both to VCD and compare.

### Surfer

1. Reader through wellen: a `svcd` Rust crate (bindings to the C library on
   native targets) and a new `WaveSource`. The hierarchy of all slices is built
   with `wellen::HierarchyBuilder` and signals are loaded through
   `wellen::SignalSourceImplementation` (both public in wellen 0.25.7), so the
   existing container, translators and analog rendering work unchanged. Reals
   arrive as reals; the CXXRTL bit-vector limit does not apply. New segments
   are picked up by reload.
2. Native container (`WaveContainer::Svcd`): loads only the visible time
   window, uses per-segment minimum and maximum when zoomed out, follows the
   open segment live, shows simulation status.
3. Recording: when Surfer is connected to a simulator that is not writing a
   store (CXXRTL or any other live link), it writes what it receives through
   the same library as its own slice.
4. The web build has no `fork` or `mmap`; it gets a reader only, later.

### Verilator

Two routes that share the same handlers:

- **Drop-in runtime** (recompile the model, do not re-verilate): a
  `verilated_vcd_c.h` / `.cpp` replacement with the same class names, backed by
  the library.
- **ldx on a stock binary** (no rebuild): a preload library patches the entry
  of the trace runtime functions in an already built model. In Verilator 5.051
  the per-change calls are the nine out-of-line
  `VerilatedTraceBuffer<VerilatedVcdBuffer>::full*` functions (the `chg*`
  compare stays inline in the model); declarations all pass through
  `VerilatedVcd::declare`, scopes through `pushPrefix` / `popPrefix`, time
  through `emitTimeChange`, plus `open` and `close`. A signal's code is
  `oldp - m_sigs_oldvalp`, and that old-value array is the live-pointer table
  for keyframes.
  - Prerequisite: ldx's main library replaces only dynamically resolved calls
    (GOT/PLT), and Verilator's runtime is linked statically into the model.
    Function-entry patching exists in ldx only for AArch64
    (`examples/arm-runtime`, which already has a Verilator demo); it needs an
    x86-64 port.
  - Not yet checked: that the `full*` functions survive as symbols in a
    normally built model (no traced model binary was found on this machine).
    The preload checks every symbol at start-up and leaves the model alone if
    one is missing.
- Measure against `--trace-vcd` and `--trace-fst` on the Hazard3, EH1 and
  Vortex benches: wall time and bytes on disk.

### Later writers

iverilog (`vvp` dump module beside `sys_fst`), Xyce and VACASK (table blocks
from `.PRINT` output), so a mixed-signal federation writes one store.

## Phases

| # | Phase | Delivers | Needs |
|---|---|---|---|
| 0 | Spec and spike | Format spec; prototype of append, fork and save; fork-per-segment against saver-process on nvc and a Verilator model | - |
| 1 | Library core | Writer, reader, `svcd` tool (info, dump, verify, export VCD, import VCD/FST, reindex); round-trip, crash and fuzz tests | 0 |
| 2 | nvc writer | `--format=svcd` on the in-line taps; one slice per federation node and per partition; FST comparison check | 1, tap commit on nvc master |
| 3 | Surfer reader | Rust crate; open a store through wellen; several slices in one hierarchy | 1 |
| 4 | Index | Key schema, announce on seal, `reindex`, `find`; regress hooks (run registry, result to wave) | 1 |
| 5 | Live | Following the open segment; native Surfer container; control channel (pause, step, select); Surfer recording a live link | 2, 3, 4 |
| 6 | Verilator | Drop-in runtime; x86-64 entry patching in ldx; preload for stock binaries; benchmarks | 1 |
| 7 | Images | pack / mount / repack; compression levels; stores on several hosts, `serve` (done 2026-12-15, c6f61584: `svcd repack`, `svcd pack/mount/umount/mounts/unpack/serve`; ext4 live and squashfs archive images, qcow2 or bare; no root: fuse2fs, squashfuse, qemu-storage-daemon FUSE/NBD exports, qemu's ssh driver) | 1, 4 |
| 8 | AMS / RF | PWL and table data from nvc 2040, Xyce, VACASK; Surfer rendering of slopes and spectra; run-to-run first divergence | 3 |

Phases 2, 3, 4, 6 and 7 do not depend on each other once phase 1 has fixed the
format, so they can run in parallel. Phases 0 to 3 give the first end-to-end
result: nvc writes, Surfer reads.

Exit checks: every phase ends with tests in the owning repo's gate. Phase 1:
round trip against imported VCD/FST; kill the child and the parent at random
points and reopen; fuzz the reader. Phase 2: nvc with a svcd dump must be
faster than with an FST dump on the benchmark designs, and the comparison check
must be clean. Phase 6: faster than both `--trace-vcd` and `--trace-fst`.

## Risks

| Risk | Answer |
|---|---|
| Copy-on-write cost on a large, write-heavy heap | Saver-process mode, same format; rule from phase 0 measurements |
| `fork` in a threaded simulator | Child restricted to lock-free library code; rollover at a quiescent point |
| Disk slower than the simulator | Bounded children, then wait or keep summaries (policy option) |
| Format churn | Version field, typed blocks, spec document, golden files in the tests |
| Reader fed a damaged or hostile file | Checksums; fuzzing from phase 1 |
| ldx patching breaks with a Verilator version, inlining or LTO | Symbol check at start-up; refuse and fall back to the model's own tracing |
| Index down or lost | Never the truth; writers continue without it; `reindex` |
| A slice that rewinds time (optimistic federation) | Not supported in version 1; would need a per-segment epoch |

## Decisions (settled by what was built)

1. Name and home: `libsvcd` in this repository (surfer-ams), not a
   repository of its own.
2. Licence: GPL-3.0-or-later. The Verilator preload for stock binaries lives
   in ldx, outside the library.
3. Valkey (Debian's 8.1.1 package unpacked under `~/.local`, no root);
   Redis works too (RESP2). `svcd-index` starts and checks the server.
4. `results.db` stays the history and the index the live layer.
5. Images: ext4 for live images, squashfs for archives, opened without root
   through `fuse2fs`, `squashfuse` and `qemu-storage-daemon`.
