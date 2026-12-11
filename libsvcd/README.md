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
| `SVCD_CACHE` | size limit of the cache of decompressed segments over all of a user's stores (default a quarter of RAM); `0` = no cache |
| `SVCD_CACHE_DIR` | where the cache is (default `/dev/shm/svcd-UID`) |
| `SVCD_INTERVAL` | also save a segment when this long has passed since the last, e.g. `2` (seconds) or `500ms`; for following a run live |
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
hooks in `dump()` (this one, and the control channel's gate).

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

### Stock binaries

A model built against Verilator's own runtime can be recorded without a
rebuild by an LD_PRELOAD that patches the runtime's entry points.  That is
not part of libsvcd: one lives in ldx (`simulators/verilator/svcd-preload`)
and links this library.  The test runner (`-p SO`) and the bench
(`PRELOAD=SO`) take such a preload when given one.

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
`schema` and a `manifest` or `cache` file; native builds other than
Windows).  The Rust crate `svcd` (`rust/`, built into Surfer) compiles
the reading half of this library and gives Surfer what it needs:

- the hierarchy: the schema's VCD header, parsed by wellen's own VCD
  reader, so a store shows the same scopes, names and VHDL types as a
  VCD of the same run;
- the time table: every segment's time steps, read without formatting
  any value (`svcd::Snapshot::open`);
- the signals, when they are shown: the segments are replayed in
  parallel, each from the keyframe before it, passing only the handles
  asked for (`svcd_nvc_replay_segments()` with a `want` list), and their
  VCD value tokens go into a wellen encoder that builds just those
  signals (`Snapshot::load_signals`).

The segments are mapped from the cache of decompressed segments (below),
so a replay walks memory that is already there.  wellen 0.25 does not
export `SignalSourceImplementation`, so Surfer's wellen container takes
its signals either from wellen or from a snapshot (`Source` in
`libsurfer/src/wellen.rs`).  `svcd::read_body` still replays a whole
store into one encoder, for tools that want everything.

### The cache of decompressed segments

Segments are stored compressed.  Beside the store, on tmpfs
(`/dev/shm/svcd-UID/KEY/`, named in the store's `cache` file), each
segment can also be a file `SEQ.raw`: a page of header, the raw log, the
keyframe, each page aligned, so a reader maps it and uses it in place
(`svcd_store_map()`, released with `svcd_view_release()`).

- A writer's log buffers are these files: the simulator appends into the
  mapping, the forked saver compresses it into the store, marks it saved,
  and the file stays as the segment's cached copy.  Nothing is copied.
- A reader that finds a segment missing decompresses it into a new cache
  file and maps that.  A store written without a cache gets a reader's
  own.  Readers that cannot write the cache (another user's) read into
  memory.
- The newest segments are the ones a running simulation has just
  written; they stay until the cache is full.  Then the least recently
  mapped saved segments are unlinked (`SVCD_CACHE`, default a quarter of
  RAM, over all of a user's stores); a reader with one mapped keeps it
  until it lets go.  A segment that failed to save is the only copy and
  is never evicted; the buffers of a writer that died are.
- The segment still being written is visible too
  (`svcd_store_map_open()`): writers publish how much of it is complete
  with `svcd_writer_commit()` at the end of every time step (nvc at the
  end of each settled step, the Verilator runtime at the end of each
  dump), so a reader on the same host follows the run up to the step
  just finished, without waiting for a seal.
- Each run of a writer has a new nonce in `cache`, so files an earlier run
  of the same store left are never taken for the new run's.

`svcd cache STORE` maps every segment and says how many came from the
cache, were decompressed into it, or were read into memory, and shows the
open segment.  Deferred Verilator tracing (`SVCD_DEFER=1`) saves segments
from its workers without buffers, so its segments enter the cache when a
reader first maps them.  `tests/run-cache.sh` checks all of this.

### Following a running simulation

A snapshot is the store as far as it had got, including the part of the
segment still being written that the writer has committed
(`svcd_store_tail()`, `svcd_nvc_replay_tail()`; same host only).
`Snapshot::update` reads only what has been added since: new segments,
and the open one again.  An older snapshot's time table is the start of
a newer one's.

Surfer follows a store it has open, with `autoreload_files = "Always"` in
`.surfer/config.toml` (otherwise it asks, and reloads the store):

- a writer's `manifest` gets a line for every segment saved, and Surfer
  watches that file;
- every second it also checks how much of the open segment is committed;
- either way it takes a new snapshot and updates the view in place: the
  new time table, and the signals on screen loaded again, the old ones
  shown until they are;
- if a new run has started over the store, it loads it again.

With `SVCD_INTERVAL` set, a writer also seals its log when that much
wall-clock time has passed since the last segment (`svcd_writer_due()`;
nvc and the Verilator runtime both ask it at the end of a time step), so
a slow run puts a segment on disk at least that often, for readers on
other hosts.  Writers create an empty `manifest` with the schema, so a
store is one before its first segment is saved.

    SVCD_INTERVAL=1 nvc -r --stop-time=3ms --wave=live.svcd --format=svcd top &
    surfer live.svcd

Deferred Verilator tracing (`SVCD_DEFER=1`) seals by block and ignores
the interval.  `tests/run-live.sh` checks the interval;
`cargo run --release -p svcd --example follow STORE SECONDS` follows a
store while a simulation writes it and checks every snapshot it took
against the finished store.

Opening the 256-cell nvc run above (185 MB store, 32 M changes, 1794
variables, 40001 time steps), then loading signals
(`cargo run --release -p svcd --example load_time`; the store's segments
in the cache):

| file | open | one signal | all signals |
|---|---|---|---|
| store, as Surfer reads it | 0.08 s | 0.08 s | 1.4 s |
| store, whole replay (`read_body`) | 1.4 s | - | 0.1 s |
| FST (63 MB) | 0.15 s | - | 2.5 s |
| VCD (616 MB) | 0.6 s | - | 0.1 s |

Loading all signals from the store at once costs what a whole replay
does: formatting 543 MB of value tokens and wellen's encoder (on one
thread) are most of it.  Following a run held in its open segment,
Surfer takes a new snapshot in about 10 ms.

`cargo test -p svcd` compares, for every variable, the changes wellen
reads from a store with those it reads from nvc's VCD of the same run
(one segment and many); Surfer's snapshot tests `svcd_store_from_nvc`
and `svcd_store_from_nvc_as_vcd` render the two and must be the same
picture.

## Control channel

A running simulation can be paused, stepped, run to a time, sealed and
stopped from other processes on the same host, with `svcd` or Surfer:

    SVCD_PAUSE=start build/ctl_writer run.svcd 1000 --every 10 &   # a test writer
    svcd step run.svcd 3          # three time steps
    svcd run run.svcd --until 1us # to 1 us exactly (if the writer knows its next event)
    svcd status run.svcd
    svcd pause run.svcd --seal    # paused, and the open segment saved
    svcd run run.svcd             # on to the end
    svcd stop run.svcd            # or: end it now, store closed and whole

A writer opts in with `svcd_writer_ctl_open()` after its schema and calls
`svcd_writer_ctl_hold()` at the end of a time step when
`svcd_ctl_pending()` says so (one relaxed load per step; nothing at all
with `SVCD_CTL=0`).  `tests/ctl_writer.c` shows the whole protocol.
nvc (`--format=svcd`) and the Verilator runtime (below) are wired up to
it.

**Files.**  The writer makes a 4 KiB page `control` in the store's key dir
of the cache (`/dev/shm/svcd-UID/KEY`, or under `$SVCD_CACHE_DIR`; made for
the page alone with `SVCD_CACHE=0`), mode 0644, and names it in
`STORE/ctl`: `svcdctl1 NONCE HOST PID UID PAGE`.  Both go when the writer
closes; a viewer that still has the page mapped reads `closed`.  The cache
root and key dir must be directories of the writer's own (group and other
write are cleared on them); otherwise the run goes on without a channel,
after one warning.  A writer that died leaves its page, which is shown as
`gone`, replaced by the next run of the store and removed by the cache's
eviction like the rest of its files.

**Paused at T** means: the thread that advances time is blocked at the end
of step T; every record with time up to T is visible to readers (committed
in the open segment, or saved); nothing after T has been computed.  A step
is one settled nvc time step, or one Verilator dump that advances time.
`svcd status` shows the time held (`t_hold`: the `--until` time itself when
the writer knows nothing happens before its next event), the last step and
the next event.  Times on the channel are in the writer's units (the page
carries them); the CLI takes `102ns`, `1.5us` or raw units.

A same-host viewer sees a pause without a seal (the commit has published
T).  `--seal` on pause, step or run, or `svcd seal`, saves the open
segment at once; with `SVCD_INTERVAL` set, or no live tail
(`SVCD_CACHE=0`), every pause seals once by itself after 0.5 s, for
readers that see only saved segments (other hosts).

**Commands.**  Any process of the same user may send them (flock between
controllers; the simulator never waits on one); the last one wins.  A
pause while paused is acknowledged and changes nothing (the cause, the
time held and the until time stay).
Another user's run is shown read-only.  CLI commands never hold a lease,
so a pause from the CLI stays until someone runs the simulation on.  A
viewer's commands are leased: when the viewer dies, a pause it made is
released within 100 ms, and a step or run-until it set no longer pauses
(`svcd status --raw` shows `lost=1`).  A STOP ends the run gracefully (cause
`stopped`); Ctrl-C while paused ends it within 100 ms, as without control
(cause `interrupted`), for writers that pass their stop test to
`svcd_writer_ctl_hold()`.  A writer that ends for its own reasons tells
the channel with `svcd_writer_ctl_end_cause()` before closing (nvc: Ctrl-C
while running is `interrupted` too); otherwise the end is `finished`.

    svcd status STORE [--raw]
    svcd pause  STORE [--seal] [--timeout S] [--no-wait]   (default 10 s)
    svcd step   STORE [N] [--seal] [--no-wait]
    svcd run    STORE [--until T | --for D] [--seal] [--no-wait]  (or continue)
    svcd seal   STORE
    svcd stop   STORE [--no-wait]
    svcd wait   STORE (--paused | --closed) [--timeout S]
    svcd select STORE [+GLOB | -GLOB | +all | -all | --all | --none]... [--list] [--no-wait]

Exit status: 0 done, 1 error (also read-only, a command the writer
cannot do, or a pause, step or run --until that another controller's
command replaced before the run paused for it: "superseded by"), 2 usage, 3 not controllable (no channel, another host, writer
gone), 4 the run finished first, 5 timeout.  A run on another host is not
reached over the network; the CLI prints the `ssh HOST svcd ...` to use
(the same command and arguments, with --seal for pause, step and run).
`run --for D` counts from where the run is: the pause point, or while
running the time the store has reached.  `status --raw` prints one line
of `key=value` fields; `t` is the time on the control page (a running
writer publishes it on transitions only) and `reached` the time shown by
`svcd status` (while running, the open segment's last step, or the last
saved segment's end, when that is later).

**Environment.**  `SVCD_CTL=0`: no channel.  `SVCD_PAUSE=start`: pause
after the first step; `SVCD_PAUSE=TIME`: run until TIME, then pause.
`SVCD_RECORD=none`: start with nothing recorded (see below; `all`, the
default, is accepted too; anything else, or `none` for a writer that
cannot select or without a channel, e.g. with `SVCD_CTL=0`, is a warning
and ignored: every variable is recorded).

**Selecting what is recorded.**  A writer that can change what it
records (nvc; not the Verilator runtime) lets controllers switch each
variable it declared at the start on and off while the run is live:

    svcd select run.svcd -'top.cpu.*' +top.cpu.pc   # in order: the last one wins
    svcd select run.svcd -cnt                       # a name without a dot: the last name
    svcd select run.svcd --all --list               # everything again; + recorded, - not
    svcd status run.svcd                            # "recording 118 of 3400 variables (since 96 ns)"

Globs are `fnmatch` patterns on the dotted paths of the store's header
(`*` crosses dots); a path's trailing bit range is optional (`*.cnt`
matches `t1.u.cnt[7:0]`).  An alias (one signal in several scopes) is one
variable: selecting it changes every alias.  The change applies at the
end of the step under way, or at once while paused; `select` waits for it
(5 s) and prints what is recorded.  `status --raw` has
`recorded=N/M`.  What is not recorded reads as the VCD unknown, from the
step after it was selected out until it is selected back (then its value
at that step is recorded): `x`, `bxx..x` for vectors, `rnan` for reals, an
empty string for strings, in `svcd export-vcd` and in Surfer alike.  A
real X looks the same.  `svcd info` counts the spans (`not recorded: N
spans`); stores that never select anything out are byte for byte what
they were.  `SVCD_RECORD=none` records every variable's value at the
first step only (so "declare broadly, record narrowly" costs keyframes
that cover every declared variable, but nothing per step).

For writers: open the channel with `SVCD_CTL_CAP_SELECT` and `nunits`
(the number of variables) in `svcd_ctl_opts`.  `svcd_writer_ctl_hold()`
then returns `SVCD_HOLD_SELECT` when the selection changes (and, with
`SVCD_RECORD=none`, at the first step): read the wanted bitmap with
`svcd_writer_ctl_want()`, stop recording the variables turned off (their
`SVCD_NVC_M_OFF` record is written at the end of the next step, after a
TIME record: they are exact through the step they were turned off at;
turned back on before that, nothing is written), record the current value
of those turned on, commit through the step, call
`svcd_writer_ctl_selected()` and hold again.  A keyframe made while a
variable's M_OFF is in force carries the off-bitmap.  `svcd.h` and
`svcd_nvc.h` have the details; `tests/ctl_writer.c --select` is the
reference (nvc's `wave.c` does the same with its taps).  Controllers:
`svcd_ctl_select()`, `svcd_ctl_select_all()`, `svcd_ctl_select_masks()`,
`svcd_ctl_wanted()`, `svcd_ctl_recorded()`, and
`svcd_ctl_wait(SVCD_CTL_W_SELECTED)`; from Rust, `Control::select`,
`Control::recorded` and `Snapshot::var_of_signal` (a viewer's signal to
the store variable).  Only variables declared at the start can be
selected (`--include`/`--exclude`/`--dump-scope` in nvc).

**Verilator.**  The drop-in runtime opens the channel when it starts a
store (in-process tracing), with the trace resolution as its unit.  A
step is one dump that advances time; the gate runs at the end of
`dump()`, after the dump is committed and with the trace lock released,
so `close()`, `flush()` and exit handlers on other threads never wait on
a paused run.  The pause blocks the thread that called `dump()`: a model
that dumps from its own `$dumpvars` also holds its dumper mutex there.
`run --until T` pauses at the first dump at or after T (the runtime does
not know the next event, so `t_hold` is the dump's own time).  `stop`
sets `gotFinish()`, so a main loop that tests it (as Verilator's examples
do) ends and closes the store; Ctrl-C kills the process as without
control.  `tests/run-vlt-ctl.sh` checks this on a small model.

**nvc.**  A step is one settled time step; the run pauses in
`svcd_end_step` after the commit (unit fs).  nvc knows its next event,
so `run --until T` holds at T exactly when nothing happens before.
`stop` ends the run through `model_stop`; Ctrl-C while paused ends it
(cause `interrupted`).  nvc's `test/regress/svcd2.sh` checks it.

**Surfer.**  Opening a store of a live run on this host finds its channel;
the toolbar group "Simulation" (the one CXXRTL uses) then has Run/Pause,
Step, Run to cursor and the run's state ("Paused at 15 ns (step)",
"Running (2.6 us)", "Finished at 3 ms"; click it to put the cursor
there), and a dashed line marks the time held or reached.  The command
prompt has `pause_simulation`, `unpause_simulation`,
`step_simulation [N]`, `run_simulation_until TIME`,
`run_simulation_to_cursor`, `hold_simulation` and `stop_simulation`.
Surfer's pause, run, step and run-until are leased, so a Surfer that
exits or dies lets the run go on; `hold_simulation` is a pause that
stays (like the CLI's).  A run Surfer set going is followed as it grows
whatever `autoreload_files` says; after a pause the view shows the pause
time at once, scrolled into view.  A run on another host or of another
user shows its state with the reason it cannot be controlled (the
`ssh HOST svcd ...` to use).

With a writer that can select (nvc), the variable and scope menus have
Stop recording and Record from now (a scope's also recursive), each shown
only where it changes something and only for a live local run of this
user; the prompt has `record_variable VAR`, `stop_recording_variable VAR`,
`record_scope SCOPE`, `stop_recording_scope SCOPE` and their
`_recursive` forms (listed only then).  The selection applies at the end
of the step under way, or at once while paused, to every alias.  A
variable the run does not record (or is asked to stop recording) is
dimmed and marked with a record-circle icon in the item list and the
variable list; its tooltip says since when ("Not recorded since 40 ns"),
when this Surfer saw it stop at one step.  The toolbar label adds
"· recording N of M" while not all are recorded (the hover says it
always).  Another user's run shows the marks and count but offers
nothing.

On a relaunch, Surfer offers to restore what it had: while it has a run
under control it keeps a session record per store (in
`$XDG_STATE_HOME/surfer/live-sessions/`, else
`~/.local/state/surfer/live-sessions/`: the run, its own pid, the command
in force from it and its view), and when it loads the store again after
that Surfer exited or died, or starts with no file while such a run of
the last 24 h is still live, it says what happened ("paused at 2.48 ms
(12 min ago). The run went on and is now at 4.10 ms.") and offers to
pause again (or run until T again, if T is still ahead), to restore the
view, both, or neither.  A finished run, a gone writer or a new run over
the store gets the view only, and so does a run another controller gave a
command since (a pause, hold, step or run-until: restoring ours would
override it).  "Don't ask again" remembers Restore both (Always) or
Neither (Never).  A Surfer that only watches a run does not overwrite the
record of the Surfer controlling it, and records of a Surfer on another
host (a shared home) are left alone.  `live_session_restore = "Ask"` (default),
`"Always"` or `"Never"` in Surfer's config; the commands
`restore_live_session` and `forget_live_session` act on demand.  The
selection of what is recorded is not part of a session: a restore leaves
it as the run has it (when that is not all, the offer says "It records
N of M variables").

**Not controllable:** deferred Verilator tracing (`SVCD_DEFER=1`: dumps sit
in worker blocks, so "paused at T" cannot be honoured; run with
`SVCD_DEFER=0` for control; a run that falls back to in-process tracing
opens the channel then, but without `SVCD_PAUSE`: it was started as not
controllable, so it does not stop to wait for a controller) and the ldx preload for stock binaries.

`tests/run-ctl.sh` checks all of this.

## Tests

`tests/run-verilator.sh` runs Verilator's own tests that write VCD
(scenarios vlt and vltmt) on the stock runtime and on the drop-in with
4 KiB segments, then requires every VCD to match the one exported from the
store, every store to pass `svcd check` (hashes plus keyframe replay), and
no test to fail only with the drop-in.  `-d` does the same with deferred
tracing (3 dumps per block, so most blocks start from a primed snapshot).
`-p SO` runs the same checks with the stock runtime and SO in LD_PRELOAD
instead of the drop-in (see Stock binaries), and combines with `-d`.  Needs `wavediff` (Verilator's VCD
comparison tool, hudson-trading/wavetools).

`tests/run-nvc.sh NVC_SRC NVC_BUILD` runs nvc's own waveform tests
(`test/regress`, option `wave`) with `--format=vcd` and with
`--format=svcd` (256-byte segments), then requires every store to pass
`svcd check` and its export to equal nvc's VCD (wavediff).

`tests/run-ctl.sh` drives `tests/ctl_writer.c` (a controllable nvc-dialect
writer) with the CLI: starting paused, step, run until (exact and in the
past), a quiet step, pause and run, stop, leases, Ctrl-C, seals (asked
for, and lazy with `SVCD_INTERVAL` or `SVCD_CACHE=0`), dead and stale
writers, permissions, another host, eviction of a dead writer's page, a
close while another thread is paused (`ctl_close_race.c`) and forked
children; and selecting what is recorded (`--select`): variables selected
out and back while paused, across seals (long keyframes), a continuation
segment after a seal while paused (also of the step that turned the
variable off, several in a row, and still in the open segment), and
`SVCD_RECORD=none`, each export compared with one made from an
uncontrolled run, and replayed segment by segment (`tests/nvc_parts.c`,
as Surfer does) to the same as whole.
`tests/make-select-fixture.sh` remakes `rust/tests/data/select.svcd`, the
store the Rust tests read unknown spans from.

`tests/run-vlt-ctl.sh` builds a small model with its own main loop against
the drop-in and drives it with the CLI: starting paused, step (the dump
held is committed: `svcd cache` shows its time), run until (between dumps
and on one), pause while running, a seal while paused, stop while paused
and while running (the loop ends at `gotFinish()`), a close from another
thread while paused, and deferred tracing (no channel).  The exports of
controlled runs must equal an uncontrolled run's and the plain VCD.

`tests/run-index.sh` starts a private Valkey (or Redis) on a unix socket
and checks registration, segments announced by the savers, `find`,
`set` and `--failed`, that `reindex --clear` gives back what the writers
announced, a writer that died (`dead` after reindex), a moved store, a
writer with no index (one warning, store whole) and nvc scopes; skipped
when no server is installed.

`tests/bench-vortex.sh [THREADS...]` times RTLMeter's Vortex (2 clusters x
4 cores, saxpy) with no trace, Verilator's VCD and FST writers, the drop-in
(in-process and deferred) and, with `PRELOAD=SO`, the stock binary with a
preload (in-process and deferred), simulation pinned to P-cores, workers
on the rest.  Every
store's export is compared with the stock VCD.  `MODES="svcd svcd0"`
times the drop-in with and without (`SVCD_CTL=0`) the control channel.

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

Benchmarks (2026-12-07, `tests/bench-vortex.sh 1 4` and
`tests/bench-rtlmeter.sh`, best of 2, simulation pinned to P-cores,
deferred workers (10) on the other cores, every export byte-identical to
the stock VCD).  "stock" is Verilator's own runtime; "pre" is the same
stock binary run with ldx's svcd-preload (`PRELOAD=`).

Vortex sane, saxpy run to completion (~20,000 cycles, 40,000 dumps of a
628 KB / 994 KB model state):

| threads | no trace | VCD | FST | drop-in | drop-in deferred | pre | pre deferred | VCD | FST | store |
|---|---|---|---|---|---|---|---|---|---|---|
| 1 | 63.4 s | 227.1 s | 233.6 s | 220.5 s | 92.7 s | 224.1 s | 97.4 s | 14,981 MB | 436 MB | 584 MB |
| 4 | 21.1 s | 104.2 s | 242.0 s | 95.9 s | 40.1 s | 93.9 s | 41.6 s | 15,012 MB | 436 MB | 613 MB |

Again on 2026-12-10 (surfer-ams 81fb5d1e, control channel on, `REPEAT=2
tests/bench-vortex.sh 4 8`, no preload), with 8 threads pinned two ways.
This CPU has 6 P-cores (12 logical CPUs) and 8 E-cores.  The default
pinning puts 8 threads on the 6 P-cores and 3 E-cores (one thread per
physical core) and leaves the replay workers only the 5 other E-cores.
"P only" (`CPUS=4,6,0,2,8,10,5,7,1`) keeps the simulation on the P-cores,
3 of them with both hyperthreads, and gives the workers the 3 spare
hyperthreads and all 8 E-cores (10 workers):

| threads | pinning | no trace | VCD | FST | drop-in | drop-in deferred | VCD | FST | store |
|---|---|---|---|---|---|---|---|---|---|
| 4 | default | 21.0 s | 110.3 s | 238.1 s | 95.5 s | 43.0 s | 15,012 MB | 436 MB | 613 MB |
| 8 | default | 16.4 s | 101.9 s | 277.2 s | 70.0 s | 61.7 s | 15,023 MB | 436 MB | 612 MB |
| 8 | P only | 17.2 s | 82.1 s | - | 74.6 s | 46.4 s | 15,023 MB | - | 612 MB |

On this machine 8 threads gain little: the untraced run goes from 21 s to
17 s.  Deferred tracing is still 1.8 times faster than VCD at 8 threads,
but only when the workers get enough CPUs: with the default pinning they
fall behind and the simulation waits for them (61.7 s).  The fastest
traced run is 4 threads, deferred (43.0 s).  With more physical cores
than simulation threads, 8 threads should do better; that is not
measured here.  FST's single writer thread gets slower as the thread count
rises.  The FST build needs lz4's headers and library (`CPATH`,
`LIBRARY_PATH`).

The same bench on a Threadripper PRO 5955WX (16 Zen 3 cores, 32 logical
CPUs, one L3 domain), in WSL2 Ubuntu (46 GB) under Windows, Verilator
built from the same commit, default pinning (one simulation thread per
physical core, 10 workers on the rest), 2026-12-10:

| threads | no trace | VCD | FST | drop-in | drop-in deferred | VCD | FST | store |
|---|---|---|---|---|---|---|---|---|
| 4 | 20.5 s | 78.6 s | 215.5 s | 70.4 s | 34.2 s | 15,012 MB | 436 MB | 613 MB |
| 8 | 12.1 s | 58.8 s | 227.6 s | 52.2 s | 33.6 s | 15,023 MB | 436 MB | 612 MB |
| 12 | 14.7 s | 70.5 s | 263.5 s | 54.8 s | 50.4 s | 15,015 MB | 436 MB | 610 MB |

With enough cores, 8 threads is the best untraced run (Vortex has 8
cores; 12 threads is slower).  Deferred tracing is 2.3 times faster than
VCD at 4 threads and 1.75 times at 8, but it does not get faster from 4
to 8: it adds 14 s at 4 threads and 21 s at 8.  More workers do not
help (8 threads: 35.9 s with 16, 36.6 s with 22), so the limit is
elsewhere, probably the state copy on the simulation threads or memory
bandwidth; not yet profiled.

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
