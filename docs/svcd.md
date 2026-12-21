# Super-VCD stores (svcd)

A Super-VCD store is a simulation's waveforms kept as a directory, `run.svcd/`, instead of one
file. The simulator appends raw values to a log and a forked child compresses each finished
segment, so dumping costs the simulation far less than writing VCD or FST. Surfer opens a
store directly, can follow one while the simulation is still writing it, and loads only the
signals you show. The `svcd` tool checks stores, converts them to VCD or SPICE raw files and
compares two runs.

This page shows how to get a store out of each simulator that writes one, open it in Surfer and
use the `svcd` tool. Stores are Linux only.

| Simulator | How it writes a store |
|---|---|
| Verilator | rebuild with the Super-VCD runtime, or preload into an existing binary |
| nvc | `--format=svcd` |
| Xyce | its raw output (`FORMAT=RAW`, `-r`) is a store |
| VACASK | its output (`rawfile="svcd"`, the default) is a store |
| ngspice, LTspice, any SPICE3 raw file | `svcd import-raw` after the run |

## Opening a store

Open a store as you would open a file:

```bash
surfer run.svcd
```

or, with Surfer running, `load_file run.svcd` in the command prompt (Space). Scopes and
signals show as they would for a VCD of the same run. A SPICE run's signals are drawn as analog
rows.

![An Xyce transient run opened from its store](images/svcd-xyce-rc.png)

Only the signals on screen are read from the store, and segments are read in parallel. A
simulation of the Vortex GPU with 5.35 GB of values (937 MB on disk) opens in 1.2-1.9 s, against
16 s for the 15 GB VCD of the same run and 0.5 s for its FST (which took 242 s to write,
against 40 s for the store).

The first time a store is read, its segments are decompressed into a cache in
`/dev/shm/svcd-UID` (shared memory), and later reads map them from there. The cache uses up to
a quarter of the RAM over all of a user's stores, then drops the least recently used segments.
Set `SVCD_CACHE=2G` to give it another size, or `SVCD_CACHE=0` to turn it off.

### Following a running simulation

Surfer can show a store while the simulation is still writing it and update the view as the
run goes on. Set `autoreload_files = "Always"` in `.surfer/config.toml`; without it Surfer
asks before it reloads. On the same host Surfer catches up with the simulation every second,
including the segment still being written. A store read from another host only grows when the
simulator saves a segment. Set `SVCD_INTERVAL=1` in the simulator's environment to save one at
least once a second:

```bash
nvc -a top.vhd -e top
SVCD_INTERVAL=1 nvc -r --stop-time=100ms --format=svcd --wave=live.svcd top &
surfer live.svcd
```

## Writing stores

### Verilator: rebuilding with the Super-VCD runtime

libsvcd has a replacement for Verilator's VCD writer. `mkroot.sh` makes a shadow
`VERILATOR_ROOT` (links to your built Verilator, with the writer swapped in). Build against it
as usual:

```bash
libsvcd/verilator/mkroot.sh /path/to/verilator ~/verilator-svcd
VERILATOR_ROOT=~/verilator-svcd ~/verilator-svcd/bin/verilator --binary --trace counter.sv
./obj_dir/Vcounter
```

A model that opens `counter.vcd` (`$dumpfile("counter.vcd")`, or `tfp->open("counter.vcd")`
in a C++ testbench) now writes the store `counter.svcd/`. The same binary writes the plain VCD
with `SVCD=0`, and `svcd export-vcd counter.svcd` writes the VCD the stock runtime would have
written, byte for byte.

With `SVCD_DEFER=1` the simulation only copies the model's state at each dump into shared
memory, and forked workers run the trace code on it. On a 4-thread Vortex run this took the
traced run from 104 s (VCD) to 40 s (19 s untraced), with the same waveforms. A model with
force/release falls back to normal tracing, with a warning.

### Verilator: existing binaries

A model already built against Verilator's own runtime can write a store without a rebuild,
through a preload library from ldx:

```bash
LD_PRELOAD=/path/to/libsvcd-vlt-preload.so ./obj_dir/Vcounter
```

It writes the same store, and takes the same environment variables. See its
[README](https://github.com/kev-cam/ldx/blob/main/simulators/verilator/svcd-preload/README.md)
for how to build it.

### nvc

```bash
nvc -a top.vhd -e top -r --format=svcd --wave=top.svcd
```

Delta cycles are kept, and real signals are stored as exact doubles.
`svcd export-vcd top.svcd -o top.vcd` gives the VCD `nvc --format=vcd` would have written.

### Xyce

Where Xyce is built with libsvcd (CMake on Linux), the raw output of a transient, AC or noise
run is a store:

```spice
.PRINT TRAN FORMAT=RAW V(in) V(out)
```

`Xyce rc.cir` then writes `rc.cir.svcd/` (or `NAME.svcd` with `-r NAME.raw`). The raw file is
still there for other tools: `rc.cir.raw` is a link into svcdfs, a FUSE file system that builds
the raw file from the store when it is read. It holds the same bytes Xyce would have written.
svcdfs is mounted the first time it is needed. Set `SVCD_RAW=file` to have the raw file
written as a plain file instead, or `SVCD_RAW=none` to skip it. Stepped runs (`.STEP`) and DC
sweeps are written as plain raw files. See
[Xyce's notes](https://github.com/kev-cam/xyce/blob/master/src/IOInterfacePKG/svcd/README.md).

### VACASK

VACASK built with libsvcd writes a store for each analysis against time or frequency:
transient, AC, noise, harmonic balance, PAC and so on. Analysis `tran1` writes `tran1.svcd/`,
and `tran1.raw` is a link into svcdfs, as with Xyce. Operating points and DC sweeps are
written as plain raw files. `options rawfile="binary"` turns stores off. See
[VACASK's output options](https://github.com/kev-cam/VACASK/blob/main/docs/cmd-options-output.md).

AC, noise and harmonic balance results open in the spectrum pane, for example
`spectrum_table_add ac1.svcd`. See [Bode plots and loop gain](bode.md).

### Other simulators

`svcd import-raw` makes a store of any SPICE3 raw file, binary or text (ngspice, Xyce,
VACASK, LTspice):

```bash
svcd import-raw rc.raw            # writes rc.svcd
svcd import-raw sweep.raw --list  # the plots in a file with several (.STEP)
```

## The svcd tool

| Command | What it does |
|---|---|
| `svcd info run.svcd` | the store's simulator, time range, size and compression |
| `svcd check run.svcd` | checks every segment and its checksums |
| `svcd export-vcd run.svcd -o run.vcd` | the VCD of the run |
| `svcd export-raw run.svcd -o run.raw` | the SPICE3 raw file of a SPICE run |
| `svcd import-raw run.raw` | a store from a SPICE3 raw file |
| `svcd eval run.svcd 150ns` | the value of every real signal at a time |
| `svcd diff a.svcd b.svcd` | where two runs first differ |
| `svcd repack run.svcd` | recompresses a finished store smaller |
| `svcd pack -o runs.qcow2 a.svcd b.svcd`, `svcd mount runs.qcow2 DIR` | many stores as one disk image, mounted without root |

Run `svcd` with no arguments for the full list.

## Comparing two runs

`svcd diff` prints the first point where two runs differ. It works for nvc, Xyce and VACASK
stores, and for imported raw files. Signals are paired by path. Glob patterns limit which
signals are compared, and tolerances ignore small differences:

```text
$ svcd diff rc.cir.svcd rc2.cir.svcd --abstol 0.01
~22204.143ps  tran.V(OUT)  A=0.110399546  B=0.1003995459
open: surfer rc.cir.svcd -C 'diff_with rc2.cir.svcd --abstol 0.01'
```

The exit status is 1 when the runs differ, so a regression script can use it. The `open:` line
shows both runs in one Surfer window. B's signals are under the scope `B`, each signal from A
is followed by its partner from B, and the differences are listed in a pane under the waves.
Click one to move the cursor there, or use **Previous** and **Next**.

![Two Xyce runs compared in Surfer](images/svcd-diff.png)

Other options: `--reltol`, `--ttol TIME` (an edge moved by up to TIME is no difference),
`--start`/`--end`, `--all` (the first difference of every signal) and `--map` (runs of two
differently named tops). `svcd diff` with no arguments explains them.

## Environment variables

These apply to every simulator that writes stores.

| Variable | Effect |
|---|---|
| `SVCD_SEGMENT` | segment size, e.g. `64M` (default 128M) |
| `SVCD_ZSTD` | compression level, 0 = none (default 1; `svcd repack` recompresses afterwards) |
| `SVCD_INTERVAL` | also save a segment when this long has passed, e.g. `1` (seconds) or `500ms` |
| `SVCD_CACHE` | size of the cache in `/dev/shm`; `0` = no cache |
| `SVCD_CACHE_DIR` | where the cache is (default `/dev/shm/svcd-UID`) |
| `SVCD_RAW` | SPICE runs: `file` writes the raw file as a file, `none` writes none |
| `SVCD=0` | Verilator: write the plain VCD instead |
| `SVCD_DEFER=1` | Verilator: deferred tracing |

## More

The format, the library, the control channel (pausing and stepping a running simulation
from Surfer), the index of runs and the benchmark results are described in
[libsvcd's README](https://github.com/kev-cam/surfer-ams/blob/main/libsvcd/README.md).
