# Super-VCD (libsvcd)

A fragmented waveform store for parallel and federated simulation.  Each
simulator (or each slice of one) appends raw change records to a buffer in
memory; when the buffer passes the segment size (default 128 MiB) the
process forks and the child compresses it (zstd) into a numbered segment
file, so compression and disk I/O stay off the simulation's threads.  The
files are the truth: `schema`, `NNNNNN.seg` (header, keyframe, log,
footer, hashes) and an append-only `manifest`.  The plan this belongs to is
`../WAVE-STORE-PLAN.md` (index, live viewing, images, nvc, Surfer).

A store's segments are 0, 1, ... as far as their files are all there:
every call that takes a segment index takes the segment's number
(`svcd_store_seg(s, i)->seq == i`).  The savers of a running writer can
finish out of order, so `000004.seg` can be on disk before `000003.seg`:
it is not a segment until `000003.seg` is (`svcd_store_rescan`), and
`svcd_store_gap()` says how many files wait behind which missing number.
In a store nobody is writing that is a lost segment: `svcd check` fails
with `segment N missing`, `svcd info` has a `gap` line, and the exports
and `svcd eval` stop before it and say so (exit 1).

Licence: GPL-3.0-or-later (`COPYING`).  The Verilator drop-in in
`verilator/include` is modified from Verilator's own files (LGPL-3.0-only
OR Artistic-2.0) and compiles libsvcd in, so a runtime built from it is GPL.

## Build

    smak            # build/libsvcd.a, build/libsvcd.so, build/svcd
    build/svcd info|check|export-vcd STORE

No link dependencies: zstd is loaded with dlopen (raw segments if absent).

## Format 2

`svcd version` says what a build writes and reads: `svcd (Super-VCD) format
2 (reads 1-2; nvc records r1-r2)`.  Two numbers are kept apart:

- the **store format** (1 or 2) is the layout of `schema`, `NNNNNN.seg`
  and the cache files, and belongs to this library.  This library writes
  format 2 always and reads both; `svcd info` shows `format    2`.
- the **records** are the layout of a dialect's log and keyframe, and
  belong to the dialect (the nvc dialect declares them in its schema,
  `SVCD_NVC_S_FORMAT`; absent means r1).  A format 2 store may hold r1
  records: that is what nvc, `tests/ctl_writer.c` and the Verilator
  runtime write when built against this library, with their own record
  encoders unchanged.  r2 records (below) need a format 2 store.

What format 2 adds to a store:

| | Format 1 | Format 2 |
|---|---|---|
| `schema` magic | `SVCDSCH1` | `SVCDSCH2` (kept by later formats: from 2 on the version is compared) |
| `schema` head | 32 bytes | 48: also `head_len` (the dialect name starts there), and the **store unit** `unit_mul` x 10^`unit_exp` s (`svcd_writer_set_unit`; multiplier 0: not declared) |
| segment head, bytes 40..63 | reserved | the segment's **time base**, a 128-bit count `base_hi:base_lo` of 10^`time_exp` s (`time_exp` -21..0, or `SVCD_EXP_NONE`: no segment time), and flags (0) |
| cache file head, bytes 88..111 | unused | the same base, for the open segment as soon as its writer sets it |

The store unit is the unit of every 64-bit time outside a log: a
segment's `t_first`/`t_last`, `svcd_writer_commit`, the manifest, the
index, the control channel.  It is fixed for a run.  A segment's time base
(`svcd_writer_seg_time`, once per segment) is for dialects whose logs hold
offsets from it in a unit of the segment's own, down to 1 zs: time needs a
high dynamic range over a run, but one segment spans little of it.  The
64-bit numbers are then an index (the floor in store units); the base plus
the offsets are the truth.  r1 nvc records and Verilator records carry
absolute times themselves and set no base.

`svcd_time` (`svcd.h`) is an exact time, a 128-bit count x 10^exp s, with
helpers to compare, rescale, convert to and from store units, parse
(`"1.5us"`, `"250as"`) and print.  `svcd_analog_eval()` is the value of a
real signal's event (a level, or a level and a slope per second) at a
time: `level + slope * dt`, with `dt` and the three operations defined so
that every reader gets the same bits (`tests/golden/eval-vectors*.txt`).

Old and new on one host:

- A format 1 program (an `svcd` built before, nvc's vendored copy) refuses
  a format 2 store with `schema missing or not a schema`: it never
  compared the version, so the magic had to change.
- This library refuses a later format with `... is a format N store; this
  svcd reads formats 1 to 2 (update svcd)`, and `svcd check` names a
  segment whose head does not fit the schema (`000002.seg has format 1,
  the schema says 2`).
- The cache files and the control page keep their magic and layout: a
  format 1 process never evicts a running format 2 writer's open segment,
  and `svcd pause|step|run|seal|stop` of either format drive a writer of
  the other.

### Real signals as events (records r2)

Whatever the simulator, a real-valued signal is a sequence of events, each
a **level** or a **level and a slope**: from the time `t_event` the event
began, `value(t) = level + slope * (t - t_event)`, slope per second.  A
level is the slope-0 case and has no beginning.  Both are native kinds of
the nvc dialect's records 2 (`include/svcd_nvc.h`); integers, bit vectors,
enums and the rest are recorded as before.  Nothing about how a signal is
drawn is stored; its physical unit (`V`, `A`) is data and can be.

| | r1 | r2 |
|---|---|---|
| time records | `TIME` u64 + delta, `END` u64: absolute | `TIME2` uvarint dt + delta, `END2` uvarint dt: ticks of the segment's unit since the segment's base (less than 2^64 of them: a writer seals to move the base) |
| a real | `F_REAL`: the double, a level per record | `F_ANALOG`: a form byte, the level, and if it has one the slope; `F_REAL` stays valid |
| keyframe | u64 time, state, off-bitmap | exact time (24 bytes), state, off-bitmap; the time is the time reached at the seal, which can be later than the log's last step |
| end of the run after a seal | a `TIME`, then `END` | `END2` alone in its segment: the events do not depend on where the run was cut |

**Exact by default.**  The writer is given doubles.  A level or a slope is
stored as binary32 when the double survives the round trip through `float`
bit for bit (`svcd_fits32`: `0.5`, `-0.0`, an infinity; not `0.1`, not a
NaN), else as binary64 -- each on its own, so an event takes 5 to 17 bytes
after its tag.  A variable the producer declares low-precision
(`SVCD_NVC_AF_LOWPREC` in its schema entry) is always stored as binary32,
and what is stored is then its value for every reader.  A slope that
would be stored as `+0.0` is not stored: the event is a level.  Anything
else (`-0.0`, NaN payloads) comes back as it was given.

**Nothing is re-based.**  The state of an analog variable (40 bytes,
`svcd_nvc_astate`: in keyframes, and what a record leaves) is the event as
it was recorded: level, slope and the exact time it began, with that
time's own exponent; for a level the level alone.  A reader that starts
at a keyframe evaluates the same event as one that read the run from its
start, so it gets the same bits (`svcd_analog_eval`), and `svcd check`
stays a comparison of bytes.  A variable selected back on is recorded
with its event as it stands (form bit `PAST` and the original `t_event`
if it has a slope).  "Not recorded" is the `M_OFF` state, never a value:
readers of events get a flag, the token API says `rnan`, and forms with
neither use the NaN `SVCD_NVC_NAN_UNRECORDED`.

Reading (`include/svcd_nvc.h`):

- `svcd_nvc_xreplay`, `_xreplay_segments`, `_xreplay_tail` are the
  replays with exact times (`svcd_time`, in the unit of their segment)
  and, for real variables, events (`svcd_nvc_event`: level, slope,
  `t_event`, flags) instead of text.  Per time step a variable gives at
  most one event, its state at the end of the step; a level given again is
  dropped as a repeat, a slope given again at a later step is an event
  (the line starts again there).  They read r1 stores too: times with the
  header's `$timescale`, `F_REAL` values as levels with the record's exact
  double (the tokens' `%.16g` does not round-trip one).
- `svcd_nvc_reals_at` gives the event in force at a time for each real
  variable, from the keyframe before the segment holding the time.  In a
  store that is being written what is not saved yet counts -- the
  segments still being saved and the bytes committed in the open one
  (below) -- and a time after the time reached is an error (`reals_at: T
  is after the time the run has reached (R): not known yet`); in a
  finished store a time after its end gives the last events.
- `svcd_nvc_reached` gives the time reached, exact: the last saved
  keyframe's time, or with unsaved segments the latest of that, the last
  step in each of their logs and their 64-bit times (store units: where
  a step that recorded nothing moved the time reached, the floor of it
  in store units -- never later than the run is).  `svcd_nvc_count_live`
  is `svcd_nvc_count` with the unsaved segments' bytes, and
  `svcd_nvc_xreplay_live` is `svcd_nvc_xreplay` with them, and says how
  far its look went.
- `svcd_store_unsaved` is one look at what a writer on this host has not
  saved yet: the segments after the saved ones, in order -- those that
  are sealed and on their way to a file, each with its whole log, and
  last the open one as far as it is committed.  A seal hands the segment
  to a forked saver and the writer goes on in the next one at once, so
  for as long as a save takes the segment after the saved ones is not
  the open one (`svcd_store_map_open()` and `svcd_store_tail()` give the
  one being saved; the open one is behind it).  The functions above take
  such a look, so the time reached is the run's and not its last seal's;
  `svcd_nvc_reached_at` and `svcd_nvc_count_at` take a look the caller
  has, for several answers about one moment.  The keyframe of a segment
  being saved is not to be had: a replay into the segments behind it
  starts from the last saved keyframe.
- The token functions (`svcd_nvc_replay*`) are unchanged for r1.  For r2
  their times are store units and a real is `r%.16g` of its level, so a
  change of slope alone is not seen there; they refuse a store with a
  segment finer than its unit (`replay: this store has steps finer than
  its unit (use svcd_nvc_xreplay)`).

Writing: a simulator encodes its own records with the header-only
encoders of `svcd_nvc.h` (`svcd_nvc_put_time2`, `svcd_nvc_put_analog`,
`svcd_nvc_put_analog_past`, `svcd_nvc_put_end2`; no allocation, no library
call).  For tests, importers and other producers `include/svcd_nvcw.h` is
a writer that does everything by itself -- schema, time records, each
variable's state, keyframes, seals, `M_OFF` -- from calls like
`svcd_nvcw_time(w, &t)`, `svcd_nvcw_slope(w, v, level, slope)`,
`svcd_nvcw_end_step(w)`.  A segment takes the unit of the time its first
step was given with; a step given with another exponent starts a new
segment.

The tool:

- `svcd export-events STORE [-o FILE] [--reals] [--parts]` writes the
  store as lossless text, one fact per line, times canonical (a count and
  a power of ten), so the text depends neither on how the run was cut
  into segments nor on the units the segments used.  Two runs of a design
  are equal exactly when their texts are (`cmp`).  Everything after ` # `
  is a comment for people.

      svcd-events 1
      unit 1e-9                               the store unit ("unit -": none)
      var 1 real 0 V top.v                    handle, real|other, analog flags, unit|-, path
      T 4000001 -9 S                          a time step: count, exponent, F(irst) S(tep) E(nd)
      L 1 3fe0000000000000 # 0.5              a level: the bits of the double
      S 1 4000000000000000 426d1a94a2000000 4000001 -9 # 2 1000000000000
                                              level, slope, and when the event began
      U 1                                     not recorded from this step
      V 2 b0101                               a handle that is not real: its token

  `--reals` leaves out the `V` lines and the other variables; `--parts`
  replays segment by segment, each from the keyframe before it, as a
  viewer does (the text is the same).  Both take in the committed bytes of
  a segment a running writer still has open.
- `svcd import-raw RAW [-o STORE] [--plot N|all] [--scope NAME] [--list]`
  makes a store of another simulator's raw file, as Xyce and VACASK write
  their runs themselves (`include/svcd_spice.h`, `svcd_spice_import`):
  SPICE3 raw files, binary or text (ngspice, Xyce, VACASK, `svcd
  export-raw`; several plots in one file -- ngspice's, Xyce's `.STEP`
  steps: `--list` them, `--plot N` one, `--plot all` each to
  `STORE.SCOPE.svcd`), and LTspice's (UTF-16 header; float32 values with
  the time a double, `Flags: double`, `fastaccess`; complex).  The store
  is `RAW` with `.svcd` for `.raw`; its variables are in a scope named as
  ngspice names plots, by analysis and number (`tran1`, `ac1`, `noise2`,
  `op1`; VACASK's too: `sp1`, `hb1`, `pac1`) unless `--scope` names it
  (`--scope tran`: as Xyce's own stores, for `svcd diff` with one).  Its
  unit is the one Xyce's and VACASK's own stores have (1 fs; 1 uHz for an
  AC run), so `svcd diff` with one of those lines up.  A plot with no time
  or frequency (a DC sweep, an operating point) has the point's number as
  its time, 1 fs a point, and its sweep as a variable.  A run cut short
  (binary or text, its count of points given or not) is imported as far
  as its last whole point.  The header is kept, so `svcd export-raw` of
  the store gives back a SPICE3 binary raw file: the same bytes for one
  that was one.

      $ svcd import-raw rc.raw
      rc.svcd: plot 1 of 1 of rc.raw (Transient Analysis, SPICE3 text): 4 variables, 664 points, scope tran1
- `svcd eval STORE TIME [GLOB...] [--from-start]` prints the value of each
  real variable at TIME (`15ns`, `1.5us`, `250as`): `path bits value L`,
  `path bits value S count exp` (when its event began), or `path
  7ff8000000000002 nan U`.  It starts from the keyframe before the segment
  holding TIME; `--from-start` replays the whole store instead and prints
  the same lines.  Nothing is printed for a time before the first step.
  TIME needs a unit (`455ns`, not `455` or `1e-7`; `0` alone is a time).
  The message says which it is: a unit missing (`'15' is not a time: it
  needs a unit (...), e.g. 15ns`, where the text with a unit is a time),
  an exponent, with or without a unit behind it (`1e-7`, `100e-9s`), or
  neither.
  A GLOB that gives no line -- it matches no variable, or none that is
  real -- is said on stderr and the exit is 1 (the lines of the other
  GLOBs are printed).

  How far a value is defined depends on the store:

  | Store | TIME after ... | Result |
  |---|---|---|
  | finished (no open segment, run state `done` or no `ident`) | its end | the last events, a slope carried on: as if the run had gone on unchanged |
  | being written, its unsaved segments readable (same host and user; a writer that died leaves its open segment, and this answer) | the time reached | exit 1: `svcd: eval: T is after the time the run has reached (R): not known yet` |
  | being written, nothing committed yet | any | exit 1: `svcd: eval: nothing is recorded yet (the run is at its start)` |
  | not finished (run state `running`), open segment out of reach (another host or user, no cache) | the end of the last saved segment | exit 1: `... is after the end of the last saved segment (R); the run is not finished and its open segment cannot be read from here` |
  | a segment missing before one that is there | the end of the segment before it | exit 1: `... is after the end of segment N (R), and segment M is missing (...)` |

  Up to the time reached the bytes committed in the open segment are read
  as a saved segment's are -- and so is a segment that is sealed and
  still being saved, with the open one behind it -- so a running store
  gives the value the finished one will.  Both ways of `svcd eval` read
  one look at the store (`--from-start`: the replay and the time reached
  are of the same one).  The time reached is exact where the last step
  recorded something; a step that recorded nothing moves it in store
  units only (its floor), so a TIME within the last store-unit tick of
  such a step can be refused although the run is there.
  Stores with r1 records are refused (`svcd export-events STORE --reals`
  lists their real values at each step).
- `svcd diff A B [GLOB...] [options]` prints where two runs first differ
  (`include/svcd_diff.h`), for nvc-dialect stores: nvc runs, and the
  SPICE runs of Xyce and VACASK.  Signals are paired by path; GLOBs pick
  the ones compared (as `svcd eval`'s).  The runs are compared at every
  change of either, and for reals at the end of each straight line too, so
  a difference that grows along a slope is caught where it crosses the
  tolerance (the time is then marked `~`, rounded up to A's store unit):

      ~305ns  top.v  A=0.5  B=0.505
      open: surfer A -C 'diff_with B'

  The `open:` line shows both runs in Surfer (its `diff_with B [GLOB...]
  [options]`, with the options given here but `-q`, `--all` and
  `--record`): one waveform, B's scopes under the scope `B`, every
  difference in a pane under the waves, the cursor at the first, A's row
  of the signal with B's after it (an analog row draws the other run's line
  too, faintly); `diff_next`, `diff_previous`, `diff_go N`, `diff_close`.
  Stores with r1 records cannot be shown together.

  `--abstol X --reltol X`: reals differ by more than `abstol + reltol *
  max(|a|, |b|)` (default: exactly).  `--ttol TIME`: a value the other run
  has within TIME either way is no difference -- an edge or a ramp moved by
  up to TIME (for a real: the other run's range there, widened by the
  tolerance).  `--start TIME`, `--end TIME`: the times compared.  Runs that
  end more than ttol apart differ at the earlier end (`900ns  (end)  A ends
  at 1us, B at 900ns`), unless something differed before.  A path in one
  store only (`only in B: top.x`) or real in one and not in the other
  (`kind: ...`) is a difference unless `--common`.  `--map A_PREFIX=B_PREFIX`
  pairs A's paths under A_PREFIX with B's under B_PREFIX (runs of two
  tops; with no path in both stores the message says which `--map`).
  `--all`: the first divergence of every signal, in time order.
  `--min-span TIME`: a divergence counts once it lasts TIME (or to the
  end), so a single-point spike of a solver step is not one; the line
  says where it began.  `--floor-dbc DB` for spectra (paths
  `NAME[k].re`/`.im`, `.i`/`.q` or `.real`/`.imag`): a line more than -DB dB
  under the spectrum's peak in both runs is noise and not compared there
  (`--floor-dbc -80`).  `-q`: no
  output.  `--record RUN`: `diverge_time` and `diverge_signal` of RUN in
  the index.  Exit 0: no difference, 1: differ, 2: trouble (as diff(1)).
  The stores are replayed side by side a segment at a time, so a diff
  holds no more than a segment's events and the time tolerance; only saved
  segments are read (a store still being written is compared as far as it
  is saved, and the tool says so).  A Verilator store is refused.
- A store whose times are not time -- a SPICE AC, noise or HB run, whose
  axis is frequency -- says so in its schema (`SVCD_NVC_S_AXIS`: the axis
  name and unit; for SPICE stores written before it, the raw header's
  first variable).  `svcd info`, `eval` and `diff` print and read its
  times in that unit with the SI prefixes (`include/svcd.h`
  `svcd_axis_format`/`svcd_axis_parse`, the same exact rule as times):

      axis      frequency (Hz)
      unit      1 uHz
      frequency 1000000000 .. 10000000000000  (1kHz .. 10MHz)

      $ svcd diff a/ac.svcd b/ac.svcd --end 1MHz
      1kHz  ac.im(OUT)  A=-0.006282937267  B=-0.006911173699
      open: surfer a/ac.svcd -C 'spectrum_table_add a/ac.svcd; spectrum_column_add a/ac.svcd OUT'

  Surfer's cursor is a time, so the hint opens the sweep's curves in the
  spectrum pane instead.  A frequency sweep and a transient are not
  compared (exit 2).  Readers older than the section skip it and print the
  frequencies as seconds (1 s = 1 Hz).
- `svcd info` adds, where they apply, the exact extent of the run next to
  the store units, the segments' units when they are not all the store's,
  and what is stored how:

      time      0 .. 6000000  (0s .. 6ms)
      units     1 ns x 1 segment, 1 as x 4, 1 ns x 1
      reals     2 variables (0 low-precision): 2008 events, 2001 with a slope; narrow: 2008 levels, 1 slopes

  Of a store that is being written it shows the open segment after the
  saved ones (`segments` counts those), and what is committed in it is in
  the time reached and in the counts of an nvc store, which say so:

      segments  2
      open      segment 2, 132 bytes committed through t 17000000 (open)
      time      0 .. 17000000  (0s .. 17us)
      units     1 us x 3 segments (the last is the open one)
      changes   54 of 3 variables in 18 time steps, 18 delta cycles (with the open segment)

  While a segment is being saved it is not one of the saved ones yet,
  and the open one is behind it.  Both are shown and counted:

      segments  1
      sealed    segment 1, 308 bytes through t 14500000 (being saved)
      open      segment 2, 132 bytes committed through t 17000000 (open)
      time      0 .. 17000000  (0s .. 17us)

  (`(saved)` on a sealed line: its file is there, before that of an
  earlier segment.)  Every line is of one look at the store, and the two
  ends of the `time` line are one time: the end in store units is the
  exact end's.  The open and sealed lines are there for every dialect;
  `raw` and `on disk` are the saved segments'.  With segment files after
  a missing number that the look does not have: `gap       no segment 2:
  3 segment files after it are not read (svcd check)`.

- `svcd check` also checks, per segment: the base is the segment's start
  and not before the end of the segment before; the keyframe's time is
  not before the log's last time; every `PAST` time is a time some segment
  so far can hold; a low-precision variable has only binary32 forms; and,
  as before, that replay reaches the keyframe's state.
- `svcd export-vcd` cannot keep a slope: a real is one `r%.16g` line per
  event whose level differs from the last one written, the level at the
  event's time, and nothing between events.  When the store has events
  with a slope the file starts with `$comment svcd: N events with a slope
  written as levels; svcd export-events has them $end` and the sentence
  goes to stderr.  Times are store units, the header's `$timescale`, never
  rescaled: a store with a segment finer than its unit, or with a unit
  below 1 fs, is refused (use `export-events`).  Stores without slopes
  export what they did.
- Every message of the tool starts with `svcd: `, the library's own too
  (`svcd: export-vcd: this store has steps finer than its unit (use svcd
  export-events)`, `svcd: log: bad analog form`); the library's error
  strings are as they were.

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

nvc writes r1 records (its vendored copy of this library is format 1
until it is vendored again; then format 2 with r1 records, unless its
`wave.c` is changed to write r2: see "Real signals as events").  Every
store it has written stays readable, and `svcd export-events` and the
exact replays give its reals as the doubles they are.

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

For day-to-day use, `tools/svcd-index` runs one server per machine on a
unix socket (default `/tmp/svcd-index/valkey.sock`), keeping its data in
`~/.local/state/svcd-index` (append-only file) so the index survives a
restart:

    svcd-index start -g users     # the group's users may write runs into it
    svcd-index ensure -g users    # start it unless it answers (cron: @reboot, */10)
    svcd-index status             # address, keys, runs
    eval "$(svcd-index env)"      # SVCD_INDEX for this shell, when it is up
    svcd-index stop

The server keeps Valkey's defaults that stop a client from writing files
or loading code as the server's user (protected configs such as `dir`, no
`DEBUG`, no `MODULE`), passed explicitly.  A shell profile can set
`SVCD_INDEX` only when the socket is there, so that writers on a machine
without the server stay quiet:

    [ -S /tmp/svcd-index/valkey.sock ] && export SVCD_INDEX=unix:/tmp/svcd-index/valkey.sock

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

A Verilator store (dialect `verilator`) opens the same way.  Its schema
has the header Verilator printed; the crate gives wellen that header
with each identifier renumbered (each trace code, in the order the header
first declares it, becomes handle 1, 2, ... with identifier `!`, `"`,
...: the layout of an nvc store's FST handles), and nothing else in it
changes.  A trace code is a word of Verilator's value store, so a value
wider than 32 bits takes several and the codes a header declares have
gaps; signals Verilator traces under one code share one signal, as in
its VCD.  `svcd_vlt_replay_segments()` formats each record as the VCD
line would have it, without the identifier.  The records are what
Verilator would have printed (changes, and every value at a full dump),
so a segment needs no keyframe: segments are replayed in parallel, each
on its own.  A dump's time is passed once a value follows it, or when a
flush, the next file or the close comes first, which is where the stock
writer keeps a timestamp (it overwrites one nothing was written after).
The time table, the values and their repeats are those of the VCD the
stock runtime writes (`rust/tests/verilator.rs`, fixtures from
`tests/make-vlt-fixture.sh`: in-process, `--threads 2` with parallel
trace buffers, and deferred tracing).  Times are the header's
`$timescale`.  Dumps that deferred tracing lost (a GAP marker) leave the
values as they were until the full dump after the gap.  The drop-in
records every traced signal (it has no SELECT), so no row of a Verilator
store can be switched off from Surfer.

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
  own, and so does one whose writer's cache directory is gone (a reboot,
  a clean-up of `/dev/shm`): it is made again, with the writer's nonce.
  Readers that cannot write the cache (another user's) read into
  memory.  The first reader of a big store pays for the filling: a
  process looks over the whole cache for eviction at most once a second
  (sooner when what it has made since nears the limit), so filling costs
  the writes to tmpfs, not a look at every file per segment.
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

## After the run: repack and images

`svcd repack [--level N] STORE...` rewrites a store's saved segments with
zstd at level N (default 19) and a long window (`svcd_store_repack`): the
same blocks, checked against their hashes, in smaller files.  Each segment
is written beside the old one and renamed over it, so a reader sees one
or the other; the manifest gets the new sizes, and with `SVCD_INDEX` set
the store is reindexed.  A store whose writer is still running is refused
(one whose writer died is not: its saved segments are whole).  On a 9 MB
BLE store written at zstd 1 it gives 1.18x.

Stores can be packed into a disk image that moves as one file, and
mounted again without root (`tools/svcd-image`, run by `svcd`; it drives
`mke2fs`, `mksquashfs`, `qemu-img`, `qemu-storage-daemon`, `fuse2fs` and
`squashfuse`):

    svcd pack -o runs.qcow2 a.svcd b.svcd       # ext4, for live use
    svcd pack --archive -o runs.qcow2 a.svcd     # squashfs, repacked, read-only
    svcd mount runs.qcow2 /mnt/runs              # read-only; --rw: writable (ext4)
    svcd mounts
    svcd umount /mnt/runs
    svcd unpack runs.qcow2 -o DIR

- **Live images** are ext4 (size: the stores + 25% + 32M, or `--size`;
  the file is sparse and a `.qcow2` one keeps its clusters zstd
  compressed).  `svcd mount --rw` makes one writable: a simulator writes
  its stores straight into it, and they are there when it is mounted
  again.
- **Archives** (`--archive`) are squashfs (zstd), their stores repacked
  first (`--level N`; `--no-repack`: as they are).  The sources are not
  touched: the image's tree is made of hard links (copies across file
  systems), and repack renames new files over its links.
- The image is a `.qcow2` file when its name ends so (ext4 in compressed
  clusters, squashfs as it is), else the bare file system (`.img`,
  `.sqfs`), which mounts without `qemu-storage-daemon`.
- **Another host's image**: `svcd mount ssh://[USER@]HOST/PATH DIR` reads
  it through qemu's ssh driver (key or agent authentication, the host in
  `known_hosts`; read-only), with no server at all.  Or `svcd serve
  IMAGE...` exports images read-only over NBD (default 127.0.0.1:10809,
  `--listen ADDR:PORT`, `--socket PATH`) and prints the URL to mount
  (`nbd://HOST:PORT/NAME`, `nbd+unix:///NAME?socket=PATH`).  NBD has no
  authentication: an address other hosts reach lets anyone there read
  the images.
- **The index**: `pack` puts the run fields the index has for the
  stores' runs (what `svcd set` and `svcd diff --record` put there, which
  no file of a store holds) into the image as `svcd-runs.tsv`
  (`svcd index-export`).  `mount` reindexes the stores where they now are,
  notes the image (`image HOST:/path` in the slice; the store's
  `written_at` is where it was written), and imports the run fields
  where the index has none (`svcd index-import`).  `svcd find RUN` names
  the image of a store that is not mounted.  `--no-index`: none of this.
- The mounts' state (the processes, the disk export) is under
  `$XDG_RUNTIME_DIR/svcd-image-UID/` (else `/tmp`); `svcd umount` takes
  down the file system, then the disk, and also clears a mount whose
  processes died.

`tests/run-image.sh` checks repack and all of the above (the image parts
are skipped where the tools are missing).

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
as Surfer does) to the same as whole, and several segments in one call
(from every segment: two, and up to 64) to the same as one by one.
`tests/make-select-fixture.sh` remakes `rust/tests/data/select.svcd`, the
store the Rust tests read unknown spans from.

`tests/run-vlt-ctl.sh` builds a small model with its own main loop against
the drop-in and drives it with the CLI: starting paused, step (the dump
held is committed: `svcd cache` shows its time), run until (between dumps
and on one), pause while running, a seal while paused, stop while paused
and while running (the loop ends at `gotFinish()`), a close from another
thread while paused, and deferred tracing (no channel).  The exports of
controlled runs must equal an uncontrolled run's and the plain VCD.

`tests/run-diff.sh` is `svcd diff`.  `tests/diff_gen.c` writes a small
run and variants of it with known differences (a clock edge moved by 2 ns,
a jump of 1 mV, a slope 1% steeper, an earlier end, a signal more, a signal
of another kind, a span not recorded, another top, a 10 ns spike, and with
`--spectrum` a line at -120 dBc or -60 dBc that moves); each pair is compared
whole and with a segment per step both ways round, with the tolerances
that hide each difference and those that do not (`--min-span`,
`--floor-dbc` too), plus `--all`, globs,
`--start`/`--end`, `--map`, the Surfer line and the refusals.

`tests/run-ams.sh` is format 2 and the analog records.  It checks exact
time, the evaluation rule and the record encoders against the hand-kept
vectors (`tests/eval_vectors.c`, `tests/golden/*-vectors.txt`; once more
with the library's 128-bit arithmetic in its portable form) and the
format 2 store layer through the plain writer and reader
(`tests/store2.c`).  Then the seven stores of `tests/ams_gen.c`, written
with `svcd_nvcw` from numbers made without libm (`ramp`, `tri`, `widths`,
`integ`, `burst`, `far`, `select`: slopes and jumps, every narrow and wide
form, a slow integrator, a burst of 250 as steps inside a run of ns steps,
times past 2^64 zs, variables selected out and back): each must pass
`svcd check` and export the committed golden (`tests/golden/ams-*.events`)
whole and by parts, and so must the same case cut into other segments (a
256-byte segment size, a seal every 3 steps and every step, no
compression, the end alone in a segment); `svcd eval` from a keyframe,
`svcd eval --from-start` and the golden `.eval` must agree at each of
those; values worked out by hand are in the script.  Further: a reader
following a writer (the open segment, a step whose bytes are not
committed yet), `svcd eval` and `svcd info` of a store that is being
written (the open segment read, a time after the time reached refused),
the same while a segment is being saved (`ams_gen --hold-save` holds a
saver: the open segment behind it is read, also behind one saved ahead;
`store2 unsaved` for the look itself), `svcd info` polled through a run
(every `time` line has one end, and it never goes back),
a segment saved before an earlier one (`store2 gap`, and stores with a
segment file taken away: index i stays segment i), logs cut at every
length (`nvc_parts --truncate`),
replays of several segments that start in the rest of a time step
(`nvc_parts --range`), the VCD export of slopes, the refusals (a later format, records r3, stores
written wrong by hand: `ams_gen bad-*`), and that the format 1 fixtures
export the VCD the v1 `svcd` exported (`tests/golden/v1-*.vcd`).
`tests/make-ams-fixtures.sh` remakes the fixtures the Rust and Surfer
tests read (`rust/tests/data/ams-*.svcd`, `../examples/svcd/ams-*.svcd`)
and the goldens (also copied to `rust/tests/data/golden`).

`tests/run-compat.sh` builds the last format 1 tree from git (commit
39c22d3c: library, `svcd`, `ctl_writer`) and runs it beside this one: v1
stores read by v2 (sealed, and live while v2 steps the v1 writer), v2
stores (r1 records from `ctl_writer`, r2 from `ams_gen`) refused by v1,
each side's cache files used by the other, an eviction by either side
that leaves the other's open segment, and the v1 CLI driving a v2
writer.  Skipped without the git history.

`tests/run-index.sh` starts a private Valkey (or Redis) on a unix socket
and checks registration, segments announced by the savers, `find`,
`set` and `--failed`, that `reindex --clear` gives back what the writers
announced, a writer that died (`dead` after reindex), a moved store, a
writer with no index (one warning, store whole) and nvc scopes; skipped
when no server is installed.

`tests/run-image.sh` checks `svcd repack` (the same events, not larger,
the manifest's sizes, a running store refused) and images: ext4 in
qcow2 and bare, mount read-only and writable (a run written into the
image is there after a remount), `mounts`, `umount` (also of a mount
whose processes were killed), `unpack`, an archive (squashfs, repacked,
the sources untouched), `serve` over NBD, and with a private Valkey the
stores found in the mounted image and its run fields brought back.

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

Opening the traces in Surfer (2026-12-20): Vortex sane, saxpy, 4 threads,
in upstream Surfer (55124fa8) and surfer-ams (a7114921), release builds on
Xvfb.  Time from start until Surfer applies the command file's last line
(batch commands wait for the loads before them), best of 2 (the full VCD:
1 run); memory is the peak anonymous RSS (wellen maps the VCD, so the
total RSS also holds up to the file's size in page cache, which the
kernel can drop).  "+ clk" adds `tb.clk`, "+ scope" a scope of 212
variables (`scope_add`):

| trace | size | upstream open | surfer-ams open | + clk | + scope | memory |
|---|---|---|---|---|---|---|
| FST, whole run | 437 MB | 0.45 s | 0.45 s | 0.55 / 0.55 s | 0.50 / 0.50 s | 0.33-0.38 GB |
| VCD, 50,000 cycles | 3.7 GB | 4.9 s | 4.0 s | 5.7 / 4.1 s | 4.8 / 4.0 s | 1.03 GB |
| VCD, whole run | 15.0 GB | 27.2 s (cold) | 16.3 s | 18.3 / 16.9 s | 17.9 / 15.6 s | 2.85 GB |
| Verilator svcd store, whole run, no cache | 937 MB (5.35 GB raw) | - | 1.7 s | - / 2.7 s | - / 2.7 s | 0.75-0.96 GB |
| ... cache in `/dev/shm` filled (2026-12-21) | + 5.1 GB tmpfs | - | 1.2-1.3 s | - / 1.8-1.9 s | - / 1.8 s | 0.75-0.97 GB |

The two read FST alike; surfer-ams reads VCD 10-25% faster with the
same memory.  Upstream Surfer does not read stores.  surfer-ams reads a
Verilator store directly since its Verilator reader (Surfer, above; after
85a90428): the whole run opens in 1.7 s and a row is shown 1.0 s later
(every segment is decompressed and replayed for it).  These first runs
had no cache in `/dev/shm`: the writer's cache directory had been
removed, and readers did not make it again until 2026-12-21.  Now the
first open fills it (4.5-5.9 s, against 1.9 s without a cache on the
same day) and the runs after it open in 1.2-1.3 s and show a row 0.6 s
later.  Either way against 16.3 s for the VCD and an `svcd export-vcd`
of 21.6 s before it.  Its time table and
`tb.clk` are those of the exported VCD (333,003 steps, 0 .. 1,665,010;
333,003 changes).  End to end for this run, tracing and opening: FST
242 s + 0.5 s, VCD 104 s + 16 s, deferred svcd tracing 40 s + 1.7 s.
Harness: `measure.py` and `runall.sh` in `~/build/svcd-bench/vortex/view`
(not in the repository).
