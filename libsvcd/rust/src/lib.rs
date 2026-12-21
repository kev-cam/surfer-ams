// SPDX-License-Identifier: GPL-3.0-or-later
// SPDX-FileCopyrightText: 2026 D. Kevin Cameron
//
//! Super-VCD stores (libsvcd) for wellen-based viewers.
//!
//! A store is a directory (`schema`, `manifest`, `NNNNNN.seg`).  The
//! "nvc" dialect (`nvc --format=svcd`) keeps, in its schema, the VCD
//! header nvc's FST writer gives the design: [`read_header`] parses it
//! with wellen's own VCD reader, so the hierarchy is the one a VCD of the
//! same run would give.  [`read_body`] replays the store into wellen's
//! encoder: the time table and a [`wellen::SignalSource`].
//!
//! A real signal is a sequence of events, each a level or a level and a
//! slope (per second) from the time the event began ([`RealEvent`]).
//! They reach wellen as they are stored: a level as the exact double, a
//! level and a slope as a [`wellen::RealSlope`], never as text.
//!
//! Time is exact ([`Time`]).  A store written with records r2 can give
//! each segment a time unit of its own; wellen has one table of 64-bit
//! times, so a [`Snapshot`] of such a store has one *view unit*
//! ([`Snapshot::view_timescale`]): the finest unit in what it covers,
//! which can change as a run that is followed goes on.  A store with
//! records r1 (everything written before format 2) is shown in the unit
//! of its header's `$timescale`, as before.
//!
//! A variable that was not recorded for a while (selected out of a live
//! run, see [`ctl`]) reads as the VCD unknown over that span: `x` bits,
//! an empty string for a string, and for a real a NaN with the bits
//! [`NAN_UNRECORDED`].

use std::collections::HashMap;
use std::ffi::{CStr, CString, c_char, c_int, c_void};
use std::path::{Path, PathBuf};
use std::sync::Arc;

pub mod ctl;
mod diff;
mod pair;
mod time;
mod vlt;
#[cfg(any(test, feature = "testing"))]
pub use ctl::testing;
pub use ctl::{Cause, Control, Reach, RunState, Status, control};
pub use diff::{
    Diff, DiffHit, DiffOptions, DiffWhat, diff, format_axis, glob_matches, parse_axis,
    store_axis_unit,
};
pub use pair::{Pair, PairHeader, PairSides};
pub use time::Time;

use wellen::{
    Encoder, Hierarchy, LoadOptions, Signal, SignalRef, SignalSource, TimeTable, Timescale,
    TimescaleUnit,
};

#[repr(C)]
struct RawStore {
    _private: [u8; 0],
}

/// svcd_seg_info
#[repr(C)]
#[derive(Clone, Copy)]
struct SegInfo {
    seq: u64,
    t_first: u64,
    t_last: u64,
    log_raw: u64,
    log_stored: u64,
    kf_raw: u64,
    kf_stored: u64,
    file_bytes: u64,
    base_lo: u64,
    base_hi: u64,
    time_exp: i32,
    version: u32,
}
const _: () = assert!(std::mem::size_of::<SegInfo>() == 88);

/// SVCD_EXP_NONE: a segment without a time base
const EXP_NONE: i32 = i32::MIN;
/// SVCD_EXP_MIN..SVCD_EXP_MAX: the exponents an svcd_time may have
const EXP_MIN: i32 = -21;
const EXP_MAX: i32 = 0;

/// svcd_time
#[repr(C)]
#[derive(Clone, Copy)]
struct RawTime {
    lo: u64,
    hi: u64,
    exp: i32,
    zero: u32,
}
const _: () = assert!(std::mem::size_of::<RawTime>() == 24);

impl RawTime {
    fn time(&self) -> Time {
        Time {
            count: (u128::from(self.hi) << 64) | u128::from(self.lo),
            exp: self.exp,
        }
    }

    /// `t` as libsvcd takes it: an exponent of -21..0 and a count within
    /// the range of a store (less than 2^127 zs)
    fn of(t: Time) -> Option<RawTime> {
        let exp = t.exp.clamp(EXP_MIN, EXP_MAX);
        let (count, exact) = t.in_exp(exp)?;
        // (in zs: the range, and nothing below a zs is cut off)
        let (zs, _) = Time { count, exp }.in_exp(EXP_MIN)?;
        (exact && zs < 1u128 << 127).then_some(RawTime {
            lo: count as u64,
            hi: (count >> 64) as u64,
            exp,
            zero: 0,
        })
    }
}

/// svcd_nvc_event
#[repr(C)]
struct RawEvent {
    handle: u32,
    var: u32,
    flags: u32,
    zero: u32,
    level: f64,
    slope: f64,
    t_event: RawTime,
}
const _: () = assert!(std::mem::size_of::<RawEvent>() == 56);

/// SVCD_NVC_EV_*
const EV_SLOPE: u32 = 1;
const EV_UNRECORDED: u32 = 2;
/// SVCD_NVC_FIRST / STEP / END
const KIND_FIRST: c_int = 0;
const KIND_END: c_int = 2;
/// SVCD_NVC_F_ANALOG
const F_ANALOG: u32 = 8;

type TimeFn = extern "C" fn(*mut c_void, u64, c_int);
type VltTimeFn = extern "C" fn(*mut c_void, u64);
type ValueFn = extern "C" fn(*mut c_void, u32, *const c_char, usize);
type NameFn = extern "C" fn(*mut c_void, *const c_char, u32, u32);
type XTimeFn = extern "C" fn(*mut c_void, *const RawTime, c_int);
type EventFn = extern "C" fn(*mut c_void, *const RawEvent);
type VarFn = extern "C" fn(*mut c_void, u32, u32, u32, *const c_char, usize);

/// svcd_nvc_sink
#[repr(C)]
struct RawSink {
    time: Option<XTimeFn>,
    value: Option<ValueFn>,
    event: Option<EventFn>,
    user: *mut c_void,
}

unsafe extern "C" {
    fn svcd_spice_raw_mem(
        dir: *const c_char,
        buf: *mut *mut c_char,
        len: *mut usize,
        live: *mut c_int,
        err: *mut c_char,
        errlen: usize,
    ) -> c_int;
    fn svcd_spice_is_run(dir: *const c_char) -> c_int;
    fn svcd_store_open(dir: *const c_char, err: *mut c_char, errlen: usize) -> *mut RawStore;
    fn svcd_store_close(s: *mut RawStore);
    fn svcd_store_format(s: *const RawStore) -> c_int;
    fn svcd_store_unit(s: *const RawStore, mul: *mut u32, exp: *mut i32) -> c_int;
    fn svcd_store_dialect(s: *const RawStore) -> *const c_char;
    fn svcd_store_schema(s: *const RawStore, len: *mut usize) -> *const c_void;
    fn svcd_store_nsegs(s: *const RawStore) -> usize;
    fn svcd_store_gap(s: *const RawStore, missing: *mut u64) -> usize;
    fn svcd_store_tail(s: *mut RawStore, seq: *mut u64, committed: *mut u64) -> c_int;
    fn svcd_store_tail_at(
        s: *mut RawStore,
        seq: *mut u64,
        committed: *mut u64,
        t_last: *mut u64,
    ) -> c_int;
    fn svcd_store_seg(s: *const RawStore, i: usize) -> *const SegInfo;
    fn svcd_store_rescan(s: *mut RawStore) -> c_int;
    fn svcd_nvc_replay_tail(
        s: *mut RawStore,
        seg: usize,
        len: usize,
        want: *const u8,
        nwant: usize,
        time: TimeFn,
        value: ValueFn,
        user: *mut c_void,
        err: *mut c_char,
        errlen: usize,
    ) -> c_int;
    fn svcd_nvc_vcd_header(
        s: *mut RawStore,
        text: *mut *const c_char,
        len: *mut usize,
        max_handle: *mut u32,
        err: *mut c_char,
        errlen: usize,
    ) -> c_int;
    fn svcd_nvc_var_of_handles(
        s: *mut RawStore,
        out: *mut u32,
        n: usize,
        err: *mut c_char,
        errlen: usize,
    ) -> c_int;
    fn svcd_nvc_names(
        s: *mut RawStore,
        f: NameFn,
        user: *mut c_void,
        err: *mut c_char,
        errlen: usize,
    ) -> c_int;
    fn svcd_nvc_replay_segments(
        s: *mut RawStore,
        first: usize,
        count: usize,
        want: *const u8,
        nwant: usize,
        time: TimeFn,
        value: ValueFn,
        user: *mut c_void,
        err: *mut c_char,
        errlen: usize,
    ) -> c_int;
    fn svcd_nvc_xreplay_segments(
        s: *mut RawStore,
        first: usize,
        count: usize,
        want: *const u8,
        nwant: usize,
        k: *const RawSink,
        err: *mut c_char,
        errlen: usize,
    ) -> c_int;
    fn svcd_nvc_xreplay_tail(
        s: *mut RawStore,
        seg: usize,
        len: usize,
        want: *const u8,
        nwant: usize,
        k: *const RawSink,
        err: *mut c_char,
        errlen: usize,
    ) -> c_int;
    fn svcd_nvc_reals_at(
        s: *mut RawStore,
        t: *const RawTime,
        want: *const u8,
        nwant: usize,
        event: EventFn,
        user: *mut c_void,
        err: *mut c_char,
        errlen: usize,
    ) -> c_int;
    fn svcd_vlt_replay_segments(
        s: *mut RawStore,
        first: usize,
        count: usize,
        want: *const u8,
        nwant: usize,
        time: VltTimeFn,
        value: ValueFn,
        user: *mut c_void,
        err: *mut c_char,
        errlen: usize,
    ) -> c_int;
    fn svcd_vlt_replay_tail(
        s: *mut RawStore,
        seg: usize,
        len: usize,
        want: *const u8,
        nwant: usize,
        time: VltTimeFn,
        value: ValueFn,
        user: *mut c_void,
        err: *mut c_char,
        errlen: usize,
    ) -> c_int;
    fn svcd_nvc_schema_info(
        s: *mut RawStore,
        records: *mut u32,
        var: Option<VarFn>,
        user: *mut c_void,
        err: *mut c_char,
        errlen: usize,
    ) -> c_int;
}

const DIALECT_NVC: &str = "nvc";

/// What one replay covers: saved segments (first, count), or the first
/// bytes of the segment still being written (index, length).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Job {
    Sealed(usize, usize),
    Tail(usize, usize),
}

#[derive(Debug)]
pub struct Error(pub String);

impl std::fmt::Display for Error {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "svcd: {}", self.0)
    }
}

impl std::error::Error for Error {}

pub type Result<T> = std::result::Result<T, Error>;

fn err_string(buf: &[u8]) -> String {
    CStr::from_bytes_until_nul(buf)
        .map(|c| c.to_string_lossy().into_owned())
        .unwrap_or_else(|_| "unknown error".to_string())
}

/// What a real signal shows while it is not recorded, where there is no
/// flag to say so (wellen, Surfer): a NaN with these bits
/// (`SVCD_NVC_NAN_UNRECORDED`, next to Surfer's `NAN_UNDEF` ..0 and
/// `NAN_HIGHIMP` ..1).  In a store "not recorded" is never a value, and a
/// simulator's own NaN with exactly these bits is recorded as such
/// ([`RealEvent::recorded`]).
pub const NAN_UNRECORDED: u64 = 0x7ff8_0000_0000_0002;

/// What a real signal is made of: from a time step on its value is a
/// level, or a level and a slope (per second) from the time the event
/// began.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct RealEvent {
    /// FST handle (the variable's first)
    pub handle: u32,
    /// Store variable
    pub var: u32,
    /// None: a level
    pub slope: Option<f64>,
    /// The level, bit for bit as it was recorded (a NaN keeps its
    /// payload); the bits [`NAN_UNRECORDED`] when not `recorded`
    pub level: f64,
    /// False: the signal is not recorded from this step on
    pub recorded: bool,
    /// When the event began, canonical: the step's time, or earlier (a
    /// variable selected back on in the middle of a ramp, a replay that
    /// starts from a keyframe).  [`Time::ZERO`] unless `slope` is Some: a
    /// level does not depend on when it began.
    pub t_event: Time,
}

impl RealEvent {
    fn from_raw(ev: &RawEvent) -> RealEvent {
        let recorded = ev.flags & EV_UNRECORDED == 0;
        let slope = (recorded && ev.flags & EV_SLOPE != 0).then_some(ev.slope);
        RealEvent {
            handle: ev.handle,
            var: ev.var,
            slope,
            level: if recorded {
                ev.level
            } else {
                f64::from_bits(NAN_UNRECORDED)
            },
            recorded,
            t_event: if slope.is_some() {
                ev.t_event.time().canonical()
            } else {
                Time::ZERO
            },
        }
    }

    /// The value at `t`, bit for bit what every reader of the store
    /// computes (libsvcd's `svcd_analog_eval`, [`wellen::analog::eval`]):
    /// the level for a level and at the time the event began (and before
    /// it, which nothing asks for), else `level + slope * dt` with `dt`
    /// the seconds since then, from the exact tick count.
    pub fn value_at(&self, t: Time) -> f64 {
        let Some(slope) = self.slope else {
            return self.level;
        };
        // both in the finer of the two units: exact, and it fits 128 bits
        // for any two times of a store.  (Times that do not fit: their
        // canonical forms may.)
        let ticks = |a: Time, b: Time| -> Option<(u128, u128, i32)> {
            let e = a.exp.min(b.exp);
            Some((a.in_exp(e)?.0, b.in_exp(e)?.0, e))
        };
        let Some((now, began, e)) =
            ticks(t, self.t_event).or_else(|| ticks(t.canonical(), self.t_event.canonical()))
        else {
            // more than 2^128 ticks apart in one unit: no store has it.
            // Later than the event: the nearest thing to say is dt in
            // floating point; not later: the level.
            return match t.cmp_exact(&self.t_event) {
                std::cmp::Ordering::Greater => {
                    let s = |x: Time| wellen::analog::dt_seconds(x.count, x.exp);
                    self.level + slope * (s(t.canonical()) - s(self.t_event.canonical()))
                }
                _ => self.level,
            };
        };
        if now <= began {
            return self.level;
        }
        wellen::analog::eval(self.level, Some(slope), now - began, e)
    }
}

/// Which time step a [`Record::Time`] is
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StepKind {
    /// The first step of a whole replay: every wanted handle follows
    First,
    Step,
    /// The end of the simulation, when it is later than the last step
    End,
}

/// What an exact replay passes ([`Store::replay_records`]), in order: a
/// time step, then what changed in it.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Record<'a> {
    /// A time step; `t` in the unit of its segment (not canonical).  For
    /// a store with records r1: the record's time with the exponent of
    /// the header's `$timescale`.
    Time { t: Time, kind: StepKind },
    /// A handle that is not real: its VCD token ("1", "b0101", "sabc"; a
    /// string's bytes are raw)
    Value { handle: u32, token: &'a [u8] },
    /// A real variable: at most one per step, its event at the end of the
    /// step
    Real(RealEvent),
}

/// An open store.
pub struct Store {
    raw: *mut RawStore,
    path: PathBuf,
    /// A Verilator store's header and handles, when first needed
    vlt: std::cell::OnceCell<vlt::View>,
}

// The C store is only read, and each Store is used by one thread at a time.
unsafe impl Send for Store {}

impl Drop for Store {
    fn drop(&mut self) {
        unsafe { svcd_store_close(self.raw) }
    }
}

impl Store {
    pub fn open(dir: impl AsRef<Path>) -> Result<Self> {
        let path = dir.as_ref().to_path_buf();
        let c = CString::new(path.as_os_str().as_encoded_bytes())
            .map_err(|_| Error("path contains a NUL byte".into()))?;
        let mut err = [0u8; 512];
        let raw = unsafe { svcd_store_open(c.as_ptr(), err.as_mut_ptr().cast(), err.len()) };
        if raw.is_null() {
            return Err(Error(err_string(&err)));
        }
        Ok(Self {
            raw,
            path,
            vlt: std::cell::OnceCell::new(),
        })
    }

    /// The segment files the library lists now, and how many of them are
    /// segments 0, 1, ... without a gap.  Savers of a running writer can
    /// finish out of order, so a later segment can be there before an
    /// earlier one: only those up to the first gap are segments 0, 1, ...
    /// (the library's calls take an index, and its own list of segments
    /// stops at the first gap too: `svcd_store_nsegs`; the files after
    /// it are counted by `svcd_store_gap`).
    ///
    /// Counted from the library's list each time, never kept: the
    /// library lists the segments again by itself inside a replay (when
    /// it looks, after the last segment it was given, for one that goes
    /// on with the same step), so its list can be longer after a replay
    /// than it was before.
    fn listed(&self) -> (usize, usize) {
        let raw = self.raw;
        let dense = unsafe { svcd_store_nsegs(raw) };
        let after = unsafe { svcd_store_gap(raw, std::ptr::null_mut()) };
        (dense + after, dense)
    }

    /// Lists the segments again; true if some have been saved since the
    /// library last listed them
    fn rescan(&mut self) -> Result<bool> {
        let new = unsafe { svcd_store_rescan(self.raw) };
        if new < 0 {
            return Err(Error(format!("cannot list {}", self.path.display())));
        }
        Ok(new > 0)
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    pub fn dialect(&self) -> String {
        unsafe { CStr::from_ptr(svcd_store_dialect(self.raw)) }
            .to_string_lossy()
            .into_owned()
    }

    /// The saved segments: 0, 1, ... as far as they are all there.  (While
    /// a run is being written a later segment can be saved before an
    /// earlier one; it counts once the earlier one is there.)
    ///
    /// The segments are those that were there when the store was opened,
    /// and those a replay has found since: a replay looks for the segment
    /// after its last one (it may go on with the same step), and with it
    /// finds what a running writer has saved meanwhile.  So the number can
    /// be larger after a replay than it was before.
    pub fn segments(&self) -> usize {
        self.listed().1
    }

    /// Is a segment after the first gap saved already?  Then the segment
    /// in the gap is on its way, and the open one is not the next.
    fn has_gap(&self) -> bool {
        let (listed, dense) = self.listed();
        dense != listed
    }

    /// The library takes a segment index; with a gap in the files that is
    /// not the segment's number from the gap on
    fn check_job(&self, job: Job) -> Result<()> {
        let end = match job {
            Job::Sealed(first, count) => first.saturating_add(count),
            // (saved meanwhile: read as saved; else it is the open one)
            Job::Tail(seg, _) => seg,
        };
        // Some(n): segment n is missing before one that is there, and
        // the job needs it
        let missing = |(listed, dense): (usize, usize)| {
            (dense != listed && (end > dense || matches!(job, Job::Tail(..)))).then_some(dense)
        };
        if missing(self.listed()).is_none() {
            return Ok(());
        }
        // It may have been saved since the library listed the segments:
        // one more look before the job is refused.  (If they cannot be
        // listed now the list stays as it was.)
        unsafe { svcd_store_rescan(self.raw) };
        match missing(self.listed()) {
            None => Ok(()),
            Some(n) => Err(Error(format!(
                "replay: segment {n} is not saved yet (a later one is)"
            ))),
        }
    }

    /// The VCD header of an nvc store and the largest FST handle in it.
    ///
    /// A schema with a handle it has no room to declare is refused
    /// (`schema: bad variable description (handle N, M bytes of
    /// schema)`): FST's handles are 1, 2, ... in the order of declaration
    /// and each one a variable has takes four bytes of the schema, so the
    /// largest is at most a quarter of the schema's bytes.  The tables
    /// this crate and libsvcd keep by handle are as large as the largest
    /// handle; with this they are no larger than the schema.
    pub fn vcd_header(&self) -> Result<(Vec<u8>, u32)> {
        let (text, maxh) = self.header()?;
        Ok((text.to_vec(), maxh))
    }

    /// [`Store::vcd_header`] without a copy of the text (which is the
    /// store's own, there while the store is open)
    fn header(&self) -> Result<(&[u8], u32)> {
        if let Some(v) = self.vlt_view()? {
            return Ok((&v.header, v.max_handle()));
        }
        self.need_nvc()?;
        let mut text: *const c_char = std::ptr::null();
        let mut len = 0usize;
        let mut maxh = 0u32;
        let mut err = [0u8; 512];
        let rc = unsafe {
            svcd_nvc_vcd_header(
                self.raw,
                &mut text,
                &mut len,
                &mut maxh,
                err.as_mut_ptr().cast(),
                err.len(),
            )
        };
        if rc != 0 {
            return Err(Error(err_string(&err)));
        }
        let mut schema_len = 0usize;
        unsafe { svcd_store_schema(self.raw, &mut schema_len) };
        if u64::from(maxh) > Self::handle_limit(schema_len) {
            return Err(Error(format!(
                "schema: bad variable description (handle {maxh}, {schema_len} bytes of schema)"
            )));
        }
        let bytes = if len == 0 {
            &[][..]
        } else {
            unsafe { std::slice::from_raw_parts(text.cast::<u8>(), len) }
        };
        Ok((bytes, maxh))
    }

    /// The largest handle a schema of `schema_len` bytes can declare: one
    /// handle takes four bytes of it
    fn handle_limit(schema_len: usize) -> u64 {
        schema_len as u64 / 4
    }

    /// The store variable of each FST handle up to `max_handle` (index =
    /// handle): the unit a live writer records or not
    /// ([`Control::select`]); None for handles not in the store.
    /// `max_handle` is the caller's: the largest handle of the store is
    /// [`Store::vcd_header`]'s.
    pub fn var_of_handles(&self, max_handle: u32) -> Result<Vec<Option<u32>>> {
        // (a Verilator run has no selecting of variables)
        if self.vlt_view()?.is_some() {
            return Ok(vec![None; max_handle as usize + 1]);
        }
        // (the schema's own handles are checked there)
        self.header()?;
        let n = max_handle as usize + 1;
        let mut out = vec![u32::MAX; n];
        let mut err = [0u8; 512];
        let rc = unsafe {
            svcd_nvc_var_of_handles(
                self.raw,
                out.as_mut_ptr(),
                n,
                err.as_mut_ptr().cast(),
                err.len(),
            )
        };
        if rc != 0 {
            return Err(Error(err_string(&err)));
        }
        Ok(out
            .into_iter()
            .map(|v| (v != u32::MAX).then_some(v))
            .collect())
    }

    /// Every variable path of the schema's header ("t1.u.cnt[7:0]"), with
    /// its store variable and handle; aliases once per path.
    pub fn names(&self) -> Result<Vec<(String, u32, u32)>> {
        // (libsvcd makes a table by handle for this: the schema's
        // handles are checked first)
        self.header()?;
        extern "C" fn on_name(user: *mut c_void, path: *const c_char, var: u32, handle: u32) {
            let v = unsafe { &mut *user.cast::<Vec<(String, u32, u32)>>() };
            let p = unsafe { CStr::from_ptr(path) }
                .to_string_lossy()
                .into_owned();
            v.push((p, var, handle));
        }
        let mut v: Vec<(String, u32, u32)> = Vec::new();
        let mut err = [0u8; 512];
        let rc = unsafe {
            svcd_nvc_names(
                self.raw,
                on_name,
                (&mut v as *mut Vec<(String, u32, u32)>).cast(),
                err.as_mut_ptr().cast(),
                err.len(),
            )
        };
        if rc != 0 {
            return Err(Error(err_string(&err)));
        }
        Ok(v)
    }

    /// Replay with values as VCD tokens: `time(t)` for every time step,
    /// `value(handle, token)` for the changed handles that are wanted
    /// (`want[handle]`, all if `None`).  Times are the records' for
    /// records r1 and store units for r2; a real is `r%.16g` of its
    /// level, so its slope is not seen here, and a store with a segment
    /// finer than its unit is refused.  [`Store::replay_records`] has
    /// exact times and the events of real variables.
    pub fn replay(
        &self,
        want: Option<&[bool]>,
        time: impl FnMut(u64),
        value: impl FnMut(u32, &[u8]),
    ) -> Result<()> {
        self.replay_segments(0, self.segments(), want, time, value)
    }

    /// [`Store::replay`] for `count` segments from `first`, starting from
    /// the keyframe before them: what a whole replay passes for them.
    pub fn replay_segments(
        &self,
        first: usize,
        count: usize,
        want: Option<&[bool]>,
        time: impl FnMut(u64),
        value: impl FnMut(u32, &[u8]),
    ) -> Result<()> {
        self.replay_job(Job::Sealed(first, count), want, time, value)
    }

    /// The segment a writer on this host is still filling, after the last
    /// one saved: its index and the bytes committed in it so far.
    pub fn tail(&self) -> Option<(usize, usize)> {
        let (mut seq, mut committed) = (0u64, 0u64);
        if unsafe { svcd_store_tail(self.raw, &mut seq, &mut committed) } != 0 {
            return None;
        }
        Some((seq as usize, committed as usize))
    }

    /// [`Store::tail`], plus the time of the last step committed in the
    /// open segment, which moves on steps that add no bytes (with nothing
    /// committed yet: the end of the segment saved before it).
    pub fn tail_at(&self) -> Option<(usize, usize, u64)> {
        let (mut seq, mut committed, mut t_last) = (0u64, 0u64, 0u64);
        if unsafe { svcd_store_tail_at(self.raw, &mut seq, &mut committed, &mut t_last) } != 0 {
            return None;
        }
        Some((seq as usize, committed as usize, t_last))
    }

    /// The time span of saved segment `i` in store units, rounded down:
    /// (its first time, the time reached when it was sealed)
    pub fn segment_times(&self, i: usize) -> Option<(u64, u64)> {
        let si = self.seg_info(i)?;
        Some((si.t_first, si.t_last))
    }

    /// The store format: 1 or 2
    pub fn format(&self) -> u32 {
        unsafe { svcd_store_format(self.raw) as u32 }
    }

    /// The records of an nvc store's logs and keyframes: 1 (times as
    /// 64-bit counts of the header's `$timescale`, reals as doubles) or 2
    /// (exact time, real signals as events).  Not the store format: a
    /// format 2 store can hold records 1.
    pub fn records(&self) -> Result<u32> {
        // (a Verilator store's dumps are 64-bit times of its $timescale)
        if self.vlt_view()?.is_some() {
            return Ok(1);
        }
        self.need_nvc()?;
        let mut records = 0u32;
        let mut err = [0u8; 512];
        let rc = unsafe {
            svcd_nvc_schema_info(
                self.raw,
                &mut records,
                None,
                std::ptr::null_mut(),
                err.as_mut_ptr().cast(),
                err.len(),
            )
        };
        if rc != 0 {
            return Err(Error(err_string(&err)));
        }
        Ok(records)
    }

    /// The store unit, `(mul, exp)` for `mul x 10^exp` s, if the schema
    /// declares one (no format 1 store does): what every 64-bit time
    /// outside a log counts ([`Store::segment_times`], [`Store::tail_at`],
    /// the control channel).
    pub fn unit(&self) -> Option<(u32, i32)> {
        let (mut mul, mut exp) = (0u32, 0i32);
        (unsafe { svcd_store_unit(self.raw, &mut mul, &mut exp) } == 0).then_some((mul, exp))
    }

    fn seg_info(&self, i: usize) -> Option<SegInfo> {
        if i >= self.segments() {
            return None;
        }
        let si = unsafe { svcd_store_seg(self.raw, i) };
        // (a copy: the library's list is valid until it lists the
        // segments again, which a replay can do)
        (!si.is_null()).then(|| unsafe { *si })
    }

    /// The time base of saved segment `i`, in the segment's unit (not
    /// canonical): the times of its log are offsets from it.  None for a
    /// segment without one (records r1).
    pub fn segment_base(&self, i: usize) -> Option<Time> {
        let si = self.seg_info(i)?;
        (si.time_exp != EXP_NONE).then(|| Time {
            count: (u128::from(si.base_hi) << 64) | u128::from(si.base_lo),
            exp: si.time_exp,
        })
    }

    /// Replay `count` saved segments from `first` with exact times and
    /// real variables as events, starting from the keyframe before them:
    /// what a whole replay passes for those segments, so the records of
    /// segment-wise replays, one after the other, are those of a whole
    /// one.  `want` as in [`Store::replay`] (`Some(&[])`: time steps
    /// only).  Per step a real variable gives at most one event, its
    /// state at the end of the step; a level given again is not passed, a
    /// slope given again at a later step is (the line starts again).
    pub fn replay_records(
        &self,
        first: usize,
        count: usize,
        want: Option<&[bool]>,
        f: impl FnMut(Record<'_>),
    ) -> Result<()> {
        self.replay_job_records(Job::Sealed(first, count), want, f)
    }

    /// [`Store::replay_records`] for segment `seg`, the one after the
    /// last saved ([`Store::tail`]): its first `len` committed bytes.  If
    /// the writer has saved it meanwhile, its saved log is used, to the
    /// same length.  It can fail when the writer seals the segment
    /// between [`Store::tail`] and this call: nothing has been passed
    /// then, and a store opened again has the segment saved.
    pub fn replay_tail_records(
        &self,
        seg: usize,
        len: usize,
        want: Option<&[bool]>,
        f: impl FnMut(Record<'_>),
    ) -> Result<()> {
        self.replay_job_records(Job::Tail(seg, len), want, f)
    }

    fn replay_job_records(
        &self,
        job: Job,
        want: Option<&[bool]>,
        mut f: impl FnMut(Record<'_>),
    ) -> Result<()> {
        if let Some(v) = self.vlt_view()? {
            self.check_job(job)?;
            let (mul, exp) = v.tick;
            let mut kind = if matches!(job, Job::Sealed(0, _)) {
                StepKind::First
            } else {
                StepKind::Step
            };
            let f = std::cell::RefCell::new(&mut f);
            return self.vlt_replay(
                v,
                job,
                want,
                &mut |t| {
                    let t = Time {
                        count: u128::from(t) * u128::from(mul),
                        exp,
                    };
                    (f.borrow_mut())(Record::Time { t, kind });
                    kind = StepKind::Step;
                },
                &mut |handle, token| (f.borrow_mut())(Record::Value { handle, token }),
            );
        }
        self.need_nvc()?;
        self.check_job(job)?;
        struct Ctx<'a> {
            f: &'a mut dyn FnMut(Record<'_>),
            // a panic in `f` must not unwind through the C frames: it is
            // kept here (nothing more is passed on) and goes on from Rust
            panic: Option<Box<dyn std::any::Any + Send>>,
        }
        fn pass(user: *mut c_void, rec: Record<'_>) {
            let ctx = unsafe { &mut *user.cast::<Ctx>() };
            if ctx.panic.is_some() {
                return;
            }
            let f = &mut ctx.f;
            if let Err(p) = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| f(rec))) {
                ctx.panic = Some(p);
            }
        }
        extern "C" fn on_time(user: *mut c_void, t: *const RawTime, kind: c_int) {
            let t = unsafe { &*t }.time();
            let kind = match kind {
                KIND_FIRST => StepKind::First,
                KIND_END => StepKind::End,
                _ => StepKind::Step,
            };
            pass(user, Record::Time { t, kind });
        }
        extern "C" fn on_value(user: *mut c_void, handle: u32, tok: *const c_char, len: usize) {
            let token = if len == 0 {
                &[][..]
            } else {
                unsafe { std::slice::from_raw_parts(tok.cast::<u8>(), len) }
            };
            pass(user, Record::Value { handle, token });
        }
        extern "C" fn on_event(user: *mut c_void, ev: *const RawEvent) {
            pass(user, Record::Real(RealEvent::from_raw(unsafe { &*ev })));
        }
        let want_bytes: Option<Vec<u8>> = want.map(|w| w.iter().map(|&b| u8::from(b)).collect());
        let mut ctx = Ctx {
            f: &mut f,
            panic: None,
        };
        let sink = RawSink {
            time: Some(on_time),
            value: Some(on_value),
            event: Some(on_event),
            user: (&mut ctx as *mut Ctx).cast(),
        };
        let mut err = [0u8; 512];
        // (an empty want list is a valid pointer with no handles: times only)
        let (wp, wn) = match &want_bytes {
            Some(v) => (v.as_ptr(), v.len()),
            None => (std::ptr::null(), 0),
        };
        let (ep, el) = (err.as_mut_ptr().cast(), err.len());
        let rc = unsafe {
            match job {
                Job::Sealed(first, count) => {
                    svcd_nvc_xreplay_segments(self.raw, first, count, wp, wn, &sink, ep, el)
                }
                Job::Tail(seg, len) => {
                    svcd_nvc_xreplay_tail(self.raw, seg, len, wp, wn, &sink, ep, el)
                }
            }
        };
        if let Some(p) = ctx.panic.take() {
            std::panic::resume_unwind(p);
        }
        if rc != 0 {
            return Err(Error(err_string(&err)));
        }
        Ok(())
    }

    /// The event in force at `t` for each wanted real handle (all if
    /// `None`), in handle order: read from the keyframe before the
    /// segment that holds `t` and that segment's log up to `t`, no
    /// earlier segment.  An event that began before that segment comes
    /// with the time it began, so [`RealEvent::value_at`] gives the bits
    /// a replay from the start gives.  `t` before the first step: none.
    /// Stores with records r2 only.
    ///
    /// A store that is being written (the writer's unsaved segments can
    /// be read): the bytes committed in the open segment count as a saved
    /// segment's do -- also while the segment before it is still being
    /// saved, when [`Store::tail`] gives that one and not the open one
    /// -- and a `t` after the time the run has reached is an error
    /// (`reals_at: T is after the time the run has reached (R): not known
    /// yet`): nothing is carried on past what the run has done.  A
    /// finished store: `t` beyond its end gives the last events.
    pub fn reals_at(&self, t: Time, want: Option<&[bool]>) -> Result<Vec<RealEvent>> {
        self.need_nvc()?;
        let raw = RawTime::of(t).ok_or_else(|| {
            Error(format!(
                "reals_at: {} x 10^{} s is not a time a store can hold",
                t.count, t.exp
            ))
        })?;
        struct Ctx {
            out: Vec<RealEvent>,
        }
        extern "C" fn on_event(user: *mut c_void, ev: *const RawEvent) {
            let ctx = unsafe { &mut *user.cast::<Ctx>() };
            ctx.out.push(RealEvent::from_raw(unsafe { &*ev }));
        }
        let want_bytes: Option<Vec<u8>> = want.map(|w| w.iter().map(|&b| u8::from(b)).collect());
        let (wp, wn) = match &want_bytes {
            Some(v) => (v.as_ptr(), v.len()),
            None => (std::ptr::null(), 0),
        };
        let mut ctx = Ctx { out: Vec::new() };
        let mut err = [0u8; 512];
        let rc = unsafe {
            svcd_nvc_reals_at(
                self.raw,
                &raw,
                wp,
                wn,
                on_event,
                (&mut ctx as *mut Ctx).cast(),
                err.as_mut_ptr().cast(),
                err.len(),
            )
        };
        if rc != 0 {
            return Err(Error(err_string(&err)));
        }
        Ok(ctx.out)
    }

    /// The variables whose signal is made of events (`F_ANALOG`; none in
    /// a store with records r1): (store variable, analog flags, physical
    /// unit).  Flag bit 0: declared low-precision, every level and slope
    /// is stored as binary32.  The unit ("V", "A", ...) is data, free
    /// text; empty if the store has none.
    pub fn analog_vars(&self) -> Result<Vec<(u32, u32, String)>> {
        if self.vlt_view()?.is_some() {
            return Ok(Vec::new());
        }
        self.need_nvc()?;
        extern "C" fn on_var(
            user: *mut c_void,
            var: u32,
            fmt: u32,
            aflags: u32,
            unit: *const c_char,
            unit_len: usize,
        ) {
            if fmt != F_ANALOG {
                return;
            }
            let v = unsafe { &mut *user.cast::<Vec<(u32, u32, String)>>() };
            let unit = if unit.is_null() || unit_len == 0 {
                String::new()
            } else {
                let b = unsafe { std::slice::from_raw_parts(unit.cast::<u8>(), unit_len) };
                String::from_utf8_lossy(b).into_owned()
            };
            v.push((var, aflags, unit));
        }
        let mut v: Vec<(u32, u32, String)> = Vec::new();
        let mut records = 0u32;
        let mut err = [0u8; 512];
        let rc = unsafe {
            svcd_nvc_schema_info(
                self.raw,
                &mut records,
                Some(on_var),
                (&mut v as *mut Vec<(u32, u32, String)>).cast(),
                err.as_mut_ptr().cast(),
                err.len(),
            )
        };
        if rc != 0 {
            return Err(Error(err_string(&err)));
        }
        Ok(v)
    }

    fn replay_job(
        &self,
        job: Job,
        want: Option<&[bool]>,
        mut time: impl FnMut(u64),
        mut value: impl FnMut(u32, &[u8]),
    ) -> Result<()> {
        if let Some(v) = self.vlt_view()? {
            self.check_job(job)?;
            return self.vlt_replay(v, job, want, &mut time, &mut value);
        }
        self.need_nvc()?;
        self.check_job(job)?;
        struct Ctx<'a> {
            time: &'a mut dyn FnMut(u64),
            value: &'a mut dyn FnMut(u32, &[u8]),
        }
        extern "C" fn on_time(user: *mut c_void, t: u64, _kind: c_int) {
            let ctx = unsafe { &mut *user.cast::<Ctx>() };
            (ctx.time)(t);
        }
        extern "C" fn on_value(user: *mut c_void, h: u32, tok: *const c_char, len: usize) {
            let ctx = unsafe { &mut *user.cast::<Ctx>() };
            let tok = unsafe { std::slice::from_raw_parts(tok.cast::<u8>(), len) };
            (ctx.value)(h, tok);
        }
        let want_bytes: Option<Vec<u8>> = want.map(|w| w.iter().map(|&b| u8::from(b)).collect());
        let mut ctx = Ctx {
            time: &mut time,
            value: &mut value,
        };
        let mut err = [0u8; 512];
        // (an empty want list is a valid pointer with no handles: times only)
        let (wp, wn) = match &want_bytes {
            Some(v) => (v.as_ptr(), v.len()),
            None => (std::ptr::null(), 0),
        };
        let user = (&mut ctx as *mut Ctx).cast();
        let (ep, el) = (err.as_mut_ptr().cast(), err.len());
        let rc = unsafe {
            match job {
                Job::Sealed(first, count) => svcd_nvc_replay_segments(
                    self.raw, first, count, wp, wn, on_time, on_value, user, ep, el,
                ),
                Job::Tail(seg, len) => svcd_nvc_replay_tail(
                    self.raw, seg, len, wp, wn, on_time, on_value, user, ep, el,
                ),
            }
        };
        if rc != 0 {
            return Err(Error(err_string(&err)));
        }
        Ok(())
    }

    /// The header and handles of a Verilator store (the dialect
    /// "verilator"), made the first time they are asked for; None for a
    /// store of another dialect
    fn vlt_view(&self) -> Result<Option<&vlt::View>> {
        if let Some(v) = self.vlt.get() {
            return Ok(Some(v));
        }
        if self.dialect() != vlt::DIALECT {
            return Ok(None);
        }
        let v = vlt::View::of(self.raw)?;
        Ok(Some(self.vlt.get_or_init(|| v)))
    }

    /// A Verilator store's replay ([`vlt`]): `time(t)` for each dump, in
    /// the header's `$timescale`, then `value(handle, token)` for each of
    /// its values that is wanted (`want` by handle)
    fn vlt_replay(
        &self,
        v: &vlt::View,
        job: Job,
        want: Option<&[bool]>,
        time: &mut dyn FnMut(u64),
        value: &mut dyn FnMut(u32, &[u8]),
    ) -> Result<()> {
        struct Ctx<'a> {
            v: &'a vlt::View,
            time: &'a mut dyn FnMut(u64),
            value: &'a mut dyn FnMut(u32, &[u8]),
            // a panic must not unwind through the C frames (as in
            // replay_job_records)
            panic: Option<Box<dyn std::any::Any + Send>>,
        }
        extern "C" fn on_time(user: *mut c_void, t: u64) {
            let ctx = unsafe { &mut *user.cast::<Ctx>() };
            if ctx.panic.is_some() {
                return;
            }
            let f = &mut ctx.time;
            if let Err(p) = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| f(t))) {
                ctx.panic = Some(p);
            }
        }
        extern "C" fn on_value(user: *mut c_void, code: u32, tok: *const c_char, len: usize) {
            let ctx = unsafe { &mut *user.cast::<Ctx>() };
            // (a code no $var declares is not in the VCD either)
            let Some(handle) = ctx.v.handle(code) else {
                return;
            };
            if ctx.panic.is_some() {
                return;
            }
            let token = if len == 0 {
                &[][..]
            } else {
                unsafe { std::slice::from_raw_parts(tok.cast::<u8>(), len) }
            };
            let f = &mut ctx.value;
            if let Err(p) =
                std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| f(handle, token)))
            {
                ctx.panic = Some(p);
            }
        }
        let want_codes = want.map(|w| v.want_codes(w));
        // (an empty want list is a valid pointer with no codes: times only)
        let (wp, wn) = match &want_codes {
            Some(w) => (w.as_ptr(), w.len()),
            None => (std::ptr::null(), 0),
        };
        let mut ctx = Ctx {
            v,
            time,
            value,
            panic: None,
        };
        let user = (&mut ctx as *mut Ctx).cast();
        let mut err = [0u8; 512];
        let (ep, el) = (err.as_mut_ptr().cast(), err.len());
        let rc = unsafe {
            match job {
                Job::Sealed(first, count) => svcd_vlt_replay_segments(
                    self.raw, first, count, wp, wn, on_time, on_value, user, ep, el,
                ),
                Job::Tail(seg, len) => svcd_vlt_replay_tail(
                    self.raw, seg, len, wp, wn, on_time, on_value, user, ep, el,
                ),
            }
        };
        if let Some(p) = ctx.panic.take() {
            std::panic::resume_unwind(p);
        }
        if rc != 0 {
            return Err(Error(err_string(&err)));
        }
        Ok(())
    }

    fn need_nvc(&self) -> Result<()> {
        let d = self.dialect();
        if d == DIALECT_NVC {
            Ok(())
        } else {
            Err(Error(format!(
                "{}: dialect '{d}': this cannot be read from it (only from '{DIALECT_NVC}')",
                self.path.display()
            )))
        }
    }
}

fn c_path(path: &Path) -> Result<CString> {
    CString::new(path.as_os_str().as_encoded_bytes())
        .map_err(|_| Error("path contains a NUL byte".into()))
}

/// True if the store at `path` is a SPICE run's (a raw file kept as a
/// store by Xyce, VACASK or `svcd import-raw`): [`spice_raw`] gives its
/// raw file
pub fn is_spice_run(path: impl AsRef<Path>) -> bool {
    let p = path.as_ref();
    is_store(p) && c_path(p).is_ok_and(|c| unsafe { svcd_spice_is_run(c.as_ptr()) } == 1)
}

/// The SPICE3 raw file of a SPICE run's store, byte for byte the one the
/// simulator would have written (the points saved; on the writer's host
/// also those of a run going on).  An error for any other store.
pub fn spice_raw(path: impl AsRef<Path>) -> Result<Vec<u8>> {
    let c = c_path(path.as_ref())?;
    let mut buf: *mut c_char = std::ptr::null_mut();
    let mut len = 0usize;
    let mut err = [0u8; 512];
    let rc = unsafe {
        svcd_spice_raw_mem(
            c.as_ptr(),
            &raw mut buf,
            &raw mut len,
            std::ptr::null_mut(),
            err.as_mut_ptr().cast(),
            err.len(),
        )
    };
    if rc != 0 {
        if !buf.is_null() {
            unsafe { libc::free(buf.cast()) };
        }
        return Err(Error(err_string(&err)));
    }
    let bytes = if buf.is_null() {
        Vec::new()
    } else {
        let v = unsafe { std::slice::from_raw_parts(buf.cast::<u8>(), len) }.to_vec();
        unsafe { libc::free(buf.cast()) };
        v
    };
    Ok(bytes)
}

/// True if `path` looks like a store: a directory with a schema and a
/// manifest (or, from writers that only write the manifest with the first
/// segment, a cache file).
pub fn is_store(path: impl AsRef<Path>) -> bool {
    let p = path.as_ref();
    p.is_dir()
        && p.join("schema").is_file()
        && (p.join("manifest").is_file() || p.join("cache").is_file())
}

/// The store's FST handle of each wellen signal, from wellen's VCD
/// identifier rule: FST's identifiers are contiguous from handle 1 ('!'),
/// which wellen numbers either from 0 (id_to_int) or, when it keeps an id
/// map, from 1 in order of first appearance -- the order FST declares.
#[derive(Clone)]
struct HandleMap {
    offset: usize, // handle = signal index + offset
    max_handle: u32,
}

impl HandleMap {
    fn new(h: &Hierarchy, max_handle: u32) -> Self {
        let min = h
            .all_vars()
            .map(|v| h[v].signal_ref().index())
            .min()
            .unwrap_or(0);
        Self {
            offset: if min == 0 { 1 } else { 0 },
            max_handle,
        }
    }

    fn handle(&self, s: SignalRef) -> Option<u32> {
        let h = u32::try_from(s.index() + self.offset).ok()?;
        (h != 0 && h <= self.max_handle).then_some(h)
    }

    fn signal(&self, handle: u32) -> Option<SignalRef> {
        if handle == 0 || handle > self.max_handle {
            return None;
        }
        SignalRef::from_index((handle as usize).checked_sub(self.offset)?)
    }
}

pub struct Header {
    pub hierarchy: Hierarchy,
    pub path: PathBuf,
}

/// The hierarchy of a store.
///
/// A header wellen's VCD reader cannot read is an error (`schema header:
/// ...`), whatever is wrong with it.
pub fn read_header(dir: impl AsRef<Path>, options: &LoadOptions) -> Result<Header> {
    let store = Store::open(&dir)?;
    let (mut text, _) = store.vcd_header()?;
    if !text.ends_with(b"\n") {
        text.push(b'\n');
    }
    Ok(Header {
        hierarchy: parse_header(text, options)?,
        path: store.path().to_path_buf(),
    })
}

/// The hierarchy of a VCD header, read by wellen's VCD reader.
///
/// The text is a schema's, which can be anything (a store's hash only
/// says the schema is the one that was written): wellen is given it only
/// if it starts as a VCD does -- what does not, it would take for one of
/// its other formats (a first byte of 0 for an FST file) -- and a panic of
/// its reader (it has `unwrap`s on what a header says, such as on a
/// `$var` size that is not UTF-8) is an error here.  No more is checked
/// before: wellen reads names that are not UTF-8 (Latin-1, from VHDL) as
/// well as it can, and so they stay readable.
fn parse_header(text: Vec<u8>, options: &LoadOptions) -> Result<Hierarchy> {
    let mut input = std::io::Cursor::new(text);
    if wellen::viewers::detect_file_format(&mut input) != wellen::FileFormat::Vcd {
        return Err(Error("schema header: not a VCD header".into()));
    }
    let read = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        wellen::viewers::read_header(input, options).map(|h| h.hierarchy)
    }));
    match read {
        Ok(Ok(hierarchy)) => Ok(hierarchy),
        Ok(Err(e)) => Err(Error(format!("schema header: {e}"))),
        Err(panic) => {
            let why = panic
                .downcast_ref::<String>()
                .map(|s| s.as_str())
                .or_else(|| panic.downcast_ref::<&str>().copied())
                .unwrap_or("it panicked");
            Err(Error(format!(
                "schema header: wellen's VCD reader cannot read it ({why})"
            )))
        }
    }
}

/// What a segment's replay passed: time steps, values and the events of
/// real variables, in order.
#[derive(Default)]
struct Events {
    bytes: Vec<u8>,
}

const EV_TIME: u32 = u32::MAX;
const EV_REAL: u32 = u32::MAX - 1;

impl Events {
    fn push(&mut self, rec: Record<'_>) {
        let b = &mut self.bytes;
        match rec {
            Record::Time { t, kind } => {
                b.extend_from_slice(&EV_TIME.to_le_bytes());
                b.extend_from_slice(&t.count.to_le_bytes());
                b.extend_from_slice(&t.exp.to_le_bytes());
                b.push(match kind {
                    StepKind::First => 0,
                    StepKind::Step => 1,
                    StepKind::End => 2,
                });
            }
            Record::Value { handle, token } => {
                b.extend_from_slice(&handle.to_le_bytes());
                b.extend_from_slice(&(token.len() as u32).to_le_bytes());
                b.extend_from_slice(token);
            }
            Record::Real(ev) => {
                b.extend_from_slice(&EV_REAL.to_le_bytes());
                b.extend_from_slice(&ev.handle.to_le_bytes());
                b.extend_from_slice(&ev.var.to_le_bytes());
                let flags = u32::from(ev.slope.is_some()) | (u32::from(!ev.recorded) << 1);
                b.extend_from_slice(&flags.to_le_bytes());
                b.extend_from_slice(&ev.level.to_bits().to_le_bytes());
                b.extend_from_slice(&ev.slope.unwrap_or(0.0).to_bits().to_le_bytes());
                b.extend_from_slice(&ev.t_event.count.to_le_bytes());
                b.extend_from_slice(&ev.t_event.exp.to_le_bytes());
            }
        }
    }

    fn feed(&self, mut f: impl FnMut(Record<'_>)) {
        let b = &self.bytes;
        let mut i = 0;
        fn take<const N: usize>(b: &[u8], i: &mut usize) -> [u8; N] {
            let v: [u8; N] = b[*i..*i + N].try_into().unwrap();
            *i += N;
            v
        }
        while i < b.len() {
            let tag = u32::from_le_bytes(take(b, &mut i));
            if tag == EV_TIME {
                let count = u128::from_le_bytes(take(b, &mut i));
                let exp = i32::from_le_bytes(take(b, &mut i));
                let kind = match take::<1>(b, &mut i)[0] {
                    0 => StepKind::First,
                    1 => StepKind::Step,
                    _ => StepKind::End,
                };
                f(Record::Time {
                    t: Time { count, exp },
                    kind,
                });
            } else if tag == EV_REAL {
                let handle = u32::from_le_bytes(take(b, &mut i));
                let var = u32::from_le_bytes(take(b, &mut i));
                let flags = u32::from_le_bytes(take(b, &mut i));
                let level = f64::from_bits(u64::from_le_bytes(take(b, &mut i)));
                let slope = f64::from_bits(u64::from_le_bytes(take(b, &mut i)));
                let count = u128::from_le_bytes(take(b, &mut i));
                let exp = i32::from_le_bytes(take(b, &mut i));
                f(Record::Real(RealEvent {
                    handle,
                    var,
                    slope: (flags & 1 != 0).then_some(slope),
                    level,
                    recorded: flags & 2 == 0,
                    t_event: Time { count, exp },
                }));
            } else {
                let n = u32::from_le_bytes(take(b, &mut i)) as usize;
                f(Record::Value {
                    handle: tag,
                    token: &b[i..i + n],
                });
                i += n;
            }
        }
    }
}

/// Runs `work` for each of `jobs` on worker threads, each with a store
/// handle of its own, at most a window of jobs ahead of `sink`, which
/// gets each job's result in order on this thread.
///
/// A job on the open segment is tried a second time on a store opened
/// again if it fails: the writer can seal that segment between the look
/// at its extent and the replay (nothing was passed then), and a new
/// handle finds it saved.
fn replay_parallel<T: Send>(
    dir: &Path,
    jobs: &[Job],
    work: impl Fn(&Store, Job) -> Result<T> + Sync,
    mut sink: impl FnMut(usize, T) -> Result<()>,
) -> Result<()> {
    let n = jobs.len();
    if n == 0 {
        return Ok(());
    }
    let threads = std::thread::available_parallelism()
        .map(|n| n.get())
        .unwrap_or(1)
        .clamp(1, 8);
    let window = threads * 2;
    struct Shared<T> {
        next: usize,                   // next job to take
        fed: usize,                    // jobs passed to the sink so far
        ready: Vec<Option<Result<T>>>, // by job
        stop: bool,
    }
    let shared = std::sync::Mutex::new(Shared {
        next: 0,
        fed: 0,
        ready: (0..n).map(|_| None).collect(),
        stop: false,
    });
    let cv = std::sync::Condvar::new();
    let work = &work;

    std::thread::scope(|scope| {
        for _ in 0..threads.min(n) {
            scope.spawn(|| {
                // (one handle for all of a thread's jobs: opening a
                // store reads the head of every segment)
                let mut store: Option<Store> = None;
                loop {
                    let k = {
                        let mut g = shared.lock().unwrap();
                        while !g.stop && g.next < n && g.next >= g.fed + window {
                            g = cv.wait(g).unwrap();
                        }
                        if g.stop || g.next >= n {
                            return;
                        }
                        g.next += 1;
                        g.next - 1
                    };
                    let mut run = |fresh: bool| -> Result<T> {
                        if fresh || store.is_none() {
                            store = Some(Store::open(dir)?);
                        }
                        work(store.as_ref().unwrap(), jobs[k])
                    };
                    let mut res = run(false);
                    if res.is_err() && matches!(jobs[k], Job::Tail(..)) {
                        res = run(true);
                    }
                    shared.lock().unwrap().ready[k] = Some(res);
                    cv.notify_all();
                }
            });
        }

        let result = (|| -> Result<()> {
            for k in 0..n {
                let ev = {
                    let mut g = shared.lock().unwrap();
                    while g.ready[k].is_none() {
                        g = cv.wait(g).unwrap();
                    }
                    g.ready[k].take().unwrap()?
                };
                sink(k, ev)?;
                shared.lock().unwrap().fed = k + 1;
                cv.notify_all();
            }
            Ok(())
        })();
        shared.lock().unwrap().stop = true;
        cv.notify_all();
        result
    })
}

/// The time table of a store and its signals.
///
/// The whole store (its saved segments) is replayed into wellen's
/// encoder, as wellen's VCD reader does with a VCD body: segments in
/// parallel, each from the keyframe before it, fed to the encoder in
/// order.  `progress` counts segments.  The time table and the signals
/// are what a [`Snapshot`] of the same segments gives, in its view unit
/// ([`Snapshot::view_timescale`]); a [`Snapshot`] loads signals on demand
/// instead.
pub fn read_body(
    dir: impl AsRef<Path>,
    hierarchy: &Hierarchy,
    progress: Option<Arc<std::sync::atomic::AtomicU64>>,
) -> Result<(SignalSource, TimeTable)> {
    let core = Core::open(dir.as_ref(), hierarchy)?;
    let empty = core.nothing();
    let covered = match core.grow(&empty, false)? {
        Grown::Same => empty,
        Grown::Grew(c) => c,
        Grown::Replaced => {
            return Err(Error(format!(
                "{}: replaced while it was being read",
                core.path.display()
            )));
        }
    };
    let enc = core.encode(hierarchy, &covered, None, progress.as_deref())?;
    Ok(enc.finish())
}

/// What identifies one run's store: a writer that starts again in the
/// same directory writes a new schema.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Ident {
    dev: u64,
    ino: u64,
    mtime: i64,
    mtime_ns: i64,
    size: u64,
}

impl Ident {
    fn of(dir: &Path) -> Result<Self> {
        use std::os::unix::fs::MetadataExt;
        let m = std::fs::metadata(dir.join("schema"))
            .map_err(|e| Error(format!("{}: {e}", dir.display())))?;
        Ok(Self {
            dev: m.dev(),
            ino: m.ino(),
            mtime: m.mtime(),
            mtime_ns: m.mtime_nsec(),
            size: m.size(),
        })
    }
}

/// What is known of a store once, when it is opened.
struct Core {
    path: PathBuf,
    map: HandleMap,
    ident: Ident,
    /// The store variable of each handle
    var_of: Vec<Option<u32>>,
    /// 2: exact time (a view unit), real signals as events.  1: times
    /// are counts of `tick1`.
    records: u32,
    /// The store unit's exponent (records 2: its multiplier is 1)
    unit_exp: i32,
    /// Records 1: what a record's time counts, the header's `$timescale`
    /// as libsvcd reads it (1, 10 or 100 of s .. fs; else 1 fs)
    tick1: (u32, i32),
    /// The physical unit of each analog variable that has one
    phys: HashMap<u32, String>,
}

/// What the 64-bit time of an r1 record counts, `(mul, exp)` for `mul x
/// 10^exp` s: the header's `$timescale`, read as libsvcd reads it
/// (`nvc_header_unit`) when it gives such a time an exponent -- 1, 10 or
/// 100 of s .. fs, in one word or two; none, or anything else: 1 fs.
fn header_tick(header: &[u8]) -> (u32, i32) {
    const DEFAULT: (u32, i32) = (1, -15);
    const UNITS: [(&[u8], i32); 6] = [
        (b"s", 0),
        (b"ms", -3),
        (b"us", -6),
        (b"ns", -9),
        (b"ps", -12),
        (b"fs", -15),
    ];
    let mut words = header
        .split(|c| matches!(c, b' ' | b'\t' | b'\n' | b'\r'))
        .filter(|w| !w.is_empty());
    while let Some(w) = words.next() {
        if w == b"$enddefinitions" {
            break;
        }
        if w != b"$timescale" {
            continue;
        }
        let mut text: Vec<u8> = Vec::new();
        for w in words.by_ref() {
            if w == b"$end" {
                break;
            }
            if text.len() + w.len() >= 16 {
                return DEFAULT;
            }
            text.extend_from_slice(w);
        }
        let mut mul = 0u32;
        let mut d = 0;
        while d < text.len() && text[d].is_ascii_digit() && mul <= 100 {
            mul = mul * 10 + u32::from(text[d] - b'0');
            d += 1;
        }
        if !matches!(mul, 1 | 10 | 100) {
            return DEFAULT;
        }
        return UNITS
            .iter()
            .find(|u| u.0 == &text[d..])
            .map_or(DEFAULT, |u| (mul, u.1));
    }
    DEFAULT
}

/// The time steps one replay job passed, exactly: step i is at
/// `(base + offs[i]) x 10^exp` s.  (64-bit offsets: a segment spans less
/// than 2^64 of its ticks.)  With records 1 the ticks are `Core::tick1`
/// and `exp` is not used.
#[derive(Default)]
struct SegTimes {
    exp: i32,
    base: u128,
    offs: Vec<u64>,
}

impl SegTimes {
    fn step(&self, i: usize) -> Time {
        Time {
            count: self.base + u128::from(self.offs[i]),
            exp: self.exp,
        }
    }

    fn last(&self) -> Option<Time> {
        self.offs.len().checked_sub(1).map(|i| self.step(i))
    }
}

/// The times of what one snapshot covers.
#[derive(Default)]
struct Covered {
    /// The time steps of each saved segment
    segs: Vec<Arc<SegTimes>>,
    /// The segment still being written: index, bytes, time steps
    tail: Option<(usize, usize, Arc<SegTimes>)>,
    /// The time the writer had reached (store units)
    reached: Option<u64>,
    /// Records 2: the view unit's exponent, and whether it is as fine as
    /// everything covered
    view: Option<(i32, bool)>,
}

enum Grown {
    Same,
    Grew(Covered),
    Replaced,
}

/// 2^63: wellen's times are u64, viewers also hold them signed
const VIEW_LIMIT: u128 = 1 << 63;

impl Core {
    fn open(path: &Path, hierarchy: &Hierarchy) -> Result<Core> {
        let ident = Ident::of(path)?;
        let store = Store::open(path)?;
        let (header, max_handle) = store.vcd_header()?;
        let records = store.records()?;
        let tick1 = header_tick(&header);
        let phys = if records >= 2 {
            store
                .analog_vars()?
                .into_iter()
                .filter(|v| !v.2.is_empty())
                .map(|(var, _, unit)| (var, unit))
                .collect()
        } else {
            HashMap::new()
        };
        Ok(Core {
            path: path.to_path_buf(),
            map: HandleMap::new(hierarchy, max_handle),
            ident,
            var_of: store.var_of_handles(max_handle)?,
            records,
            // (libsvcd refuses r2 records without a unit of 1 x 10^n s)
            unit_exp: store.unit().map_or(tick1.1, |u| u.1),
            tick1,
            phys,
        })
    }

    fn exact(&self) -> bool {
        self.records >= 2
    }

    /// The time steps of `job`, values skipped
    fn job_times(&self, st: &Store, job: Job) -> Result<SegTimes> {
        let mut times: Vec<Time> = Vec::new();
        st.replay_job_records(job, Some(&[]), |rec| {
            if let Record::Time { t, .. } = rec {
                times.push(t);
            }
        })?;
        let bad = |what: &str| Error(format!("{}: {job:?}: {what}", self.path.display()));
        if !self.exact() {
            // the records' own 64-bit counts
            let mut offs = Vec::with_capacity(times.len());
            for t in &times {
                let (u, exact) = t.to_units(self.tick1.0, self.tick1.1);
                if !exact {
                    return Err(bad("a time is not a count of the header's timescale"));
                }
                offs.push(u);
            }
            return Ok(SegTimes {
                exp: 0,
                base: 0,
                offs,
            });
        }
        // The segment's unit: a saved segment's own; the open one's is
        // that of the steps it has (a replay passes a step in the unit of
        // the segment it starts in)
        let exp = match job {
            Job::Sealed(i, _) => st.segment_base(i).map(|b| b.exp),
            Job::Tail(..) => None,
        }
        .or(times.first().map(|t| t.exp))
        .unwrap_or(0);
        let mut ticks = Vec::with_capacity(times.len());
        for t in &times {
            match t.in_exp(exp) {
                Some((n, true)) => ticks.push(n),
                _ => return Err(bad("a step is not in the segment's unit")),
            }
        }
        let base = ticks.first().copied().unwrap_or(0);
        let mut offs = Vec::with_capacity(ticks.len());
        for n in ticks {
            let off = n.checked_sub(base).and_then(|d| u64::try_from(d).ok());
            offs.push(off.ok_or_else(|| bad("a step is beyond the segment's span"))?);
        }
        Ok(SegTimes { exp, base, offs })
    }

    /// `t` in view ticks (records 1: in the header's timescale), rounded
    /// down
    fn ticks(&self, view: Option<(i32, bool)>, t: Time) -> u64 {
        match view {
            Some((exp, _)) => t
                .in_exp(exp)
                .and_then(|(n, _)| u64::try_from(n).ok())
                .unwrap_or(u64::MAX),
            None => t.to_units(self.tick1.0, self.tick1.1).0,
        }
    }

    /// Step `i` of a job in view ticks
    fn step_ticks(&self, view: Option<(i32, bool)>, seg: &SegTimes, i: usize) -> u64 {
        if self.exact() {
            self.ticks(view, seg.step(i))
        } else {
            seg.offs[i]
        }
    }

    /// A step in store units, rounded down: what `reached` counts
    fn step_units(&self, seg: &SegTimes, i: usize) -> u64 {
        if self.exact() {
            seg.step(i).to_units(1, self.unit_exp).0
        } else {
            seg.offs[i]
        }
    }

    /// The view unit of what is covered: the finest of the store unit and
    /// the segments' units, or the finest unit in which the run still
    /// fits 63 bits
    fn view_of(
        &self,
        segs: &[Arc<SegTimes>],
        tail: Option<&SegTimes>,
        reached: Option<u64>,
    ) -> Option<(i32, bool)> {
        if !self.exact() {
            return None;
        }
        // (an open segment that has passed no step has no unit to add)
        let tail = tail.filter(|t| !t.offs.is_empty());
        let finest = segs
            .iter()
            .map(|s| s.exp)
            .chain(tail.map(|t| t.exp))
            .fold(self.unit_exp, i32::min);
        // The last step covered, and the time reached: a viewer shows
        // both in view ticks
        let last = tail
            .into_iter()
            .chain(segs.iter().rev().map(|s| &**s))
            .find_map(|s| s.last());
        let reached = reached.map(|r| Time {
            count: u128::from(r),
            exp: self.unit_exp,
        });
        let fits = |exp: i32| {
            last.iter()
                .chain(reached.iter())
                .all(|t| t.in_exp(exp).is_some_and(|(n, _)| n < VIEW_LIMIT))
        };
        // (nothing a store holds is beyond 2^63 s; a store unit can be
        // 10 s or 100 s, and 64 bits of that are)
        let coarsest = self.unit_exp.max(EXP_MAX);
        let mut exp = finest;
        while exp < coarsest && !fits(exp) {
            exp += 1;
        }
        Some((exp, exp == finest))
    }

    /// A store with nothing in it yet: no segment, no step, no time
    /// reached -- and, with records 2, the store unit as its view unit
    /// (it is known from the schema, before the first segment is).  What
    /// a snapshot starts from, so that one of an empty store with records
    /// 2 is not taken for one of a store with records 1 (no view unit),
    /// and counts in the store unit, not in the header's `$timescale`.
    fn nothing(&self) -> Covered {
        Covered {
            view: self.view_of(&[], None, None),
            ..Covered::default()
        }
    }

    /// What the store has gained over `old`: the time steps of its new
    /// segments and, if `with_tail`, of the open one.
    fn grow(&self, old: &Covered, with_tail: bool) -> Result<Grown> {
        if Ident::of(&self.path)? != self.ident {
            return Ok(Grown::Replaced);
        }
        let have = old.segs.len();
        // The open segment counts if it follows the last saved one.  The
        // saved ones are listed first, so the two looks do not go
        // together if the writer saved a segment between them (the open
        // one seen is then a later one than the list says, or is not
        // found at all): both are taken again until no segment has
        // appeared in between.
        let mut store = Store::open(&self.path)?;
        let mut looks = 0;
        let (nsegs, tail_at, settled) = loop {
            let nsegs = store.segments();
            let tail_at = if with_tail { store.tail_at() } else { None };
            looks += 1;
            let settled = !(with_tail && store.rescan()?);
            if settled || looks == 4 {
                break (nsegs, tail_at, settled);
            }
        };
        if nsegs < have {
            return Ok(Grown::Replaced);
        }
        // The segment after the last saved one is being saved when the
        // open one is a later one (a segment after it can even be saved
        // before it).  What `old` has of it stays what is known until it
        // is there: nothing is taken away meanwhile.
        let in_flight = with_tail
            && (!settled || store.has_gap() || tail_at.is_some_and(|(seg, _, _)| seg > nsegs));
        if in_flight && nsegs == have && old.tail.is_some() {
            return Ok(Grown::Same);
        }
        let tail_at = tail_at.filter(|&(seg, _, _)| seg == nsegs);
        let tail = tail_at
            .filter(|&(_, len, _)| len > 0)
            .map(|(seg, len, _)| (seg, len));
        // (the open segment's t_last covers the saved ones before it)
        let reached = match tail_at {
            Some((_, _, t)) => Some(t),
            None => nsegs
                .checked_sub(1)
                .and_then(|i| store.segment_times(i))
                .map(|t| t.1),
        };
        drop(store);
        if nsegs == have && tail == old.tail.as_ref().map(|t| (t.0, t.1)) {
            let reached = reached.max(self.last_units(old)).max(old.reached);
            if reached == old.reached {
                return Ok(Grown::Same);
            }
            // Only the time moved: the same segments and bytes, no replay
            return Ok(Grown::Grew(Covered {
                segs: old.segs.clone(),
                tail: old.tail.clone(),
                reached,
                view: self.view_of(&old.segs, old.tail.as_ref().map(|t| &*t.2), reached),
            }));
        }
        let mut jobs: Vec<Job> = (have..nsegs).map(|i| Job::Sealed(i, 1)).collect();
        if let Some((seg, len)) = tail {
            jobs.push(Job::Tail(seg, len));
        }
        let mut times: Vec<Arc<SegTimes>> = Vec::with_capacity(jobs.len());
        replay_parallel(
            &self.path,
            &jobs,
            |st, job| self.job_times(st, job),
            |_, t| {
                times.push(Arc::new(t));
                Ok(())
            },
        )?;
        if Ident::of(&self.path)? != self.ident {
            return Ok(Grown::Replaced);
        }
        let tail_times = tail.map(|_| times.pop().unwrap());
        let mut segs = old.segs.clone();
        segs.extend(times);
        let mut grown = Covered {
            segs,
            tail: tail.map(|(seg, len)| (seg, len, tail_times.unwrap())),
            reached: None,
            view: None,
        };
        // (never backwards: while a seal is in flight the new open segment
        // can be seen before the saved one, and the tail drops out)
        grown.reached = reached.max(self.last_units(&grown)).max(old.reached);
        grown.view = self.view_of(
            &grown.segs,
            grown.tail.as_ref().map(|t| &*t.2),
            grown.reached,
        );
        Ok(Grown::Grew(grown))
    }

    /// The last time step covered, in store units (rounded down)
    fn last_units(&self, c: &Covered) -> Option<u64> {
        c.tail
            .iter()
            .map(|t| &t.2)
            .chain(c.segs.iter().rev())
            .find_map(|s| s.offs.len().checked_sub(1).map(|i| self.step_units(s, i)))
    }

    /// The time table, as wellen's encoder makes it from these time steps
    fn time_table(&self, c: &Covered) -> TimeTable {
        let mut table: TimeTable = Vec::new();
        for k in 0..c.jobs().len() {
            let seg = c.job_times(k);
            for i in 0..seg.offs.len() {
                let t = self.step_ticks(c.view, seg, i);
                if table.last().is_none_or(|&l| t > l) {
                    table.push(t);
                }
            }
        }
        table
    }

    /// Replays what `c` covers into a wellen encoder over `c`'s time
    /// table: the handles of `want`, or with `None` everything (then a
    /// value for a handle that the hierarchy does not have is an error).
    fn encode(
        &self,
        h: &Hierarchy,
        c: &Covered,
        want: Option<&[bool]>,
        progress: Option<&std::sync::atomic::AtomicU64>,
    ) -> Result<Encoder> {
        self.encode_jobs(h, &c.jobs(), &|k| c.job_times(k), c.view, want, progress)
    }

    /// [`Core::encode`] of some of the jobs of what is covered: `times(k)`
    /// are the time steps of `jobs[k]`
    fn encode_jobs<'c>(
        &self,
        h: &Hierarchy,
        jobs: &[Job],
        times: &dyn Fn(usize) -> &'c SegTimes,
        view: Option<(i32, bool)>,
        want: Option<&[bool]>,
        progress: Option<&std::sync::atomic::AtomicU64>,
    ) -> Result<Encoder> {
        let mut enc = Encoder::new(h);
        let mut bad = 0u64;
        replay_parallel(
            &self.path,
            jobs,
            |st, job| {
                let mut ev = Events::default();
                st.replay_job_records(job, want, |rec| ev.push(rec))?;
                Ok(ev)
            },
            |k, ev| {
                let expect = times(k);
                let mut i = 0usize;
                let mut same = true;
                // the view tick of the step being fed
                let mut now = 0u64;
                let mut failed: Option<wellen::EncodeError> = None;
                let signal = |hd: u32| {
                    self.map
                        .signal(hd)
                        .filter(|s| h.get_signal_tpe(*s).is_some())
                };
                ev.feed(|rec| {
                    if failed.is_some() {
                        return;
                    }
                    let fed = match rec {
                        Record::Time { t, .. } => {
                            same &= i < expect.offs.len() && self.is_step(expect, i, t);
                            i += 1;
                            now = self.ticks(view, t);
                            enc.time_change(now);
                            Ok(())
                        }
                        Record::Value { handle, token } => match signal(handle) {
                            Some(s) => enc.try_vcd_value_change(s, token),
                            None => {
                                bad += 1;
                                Ok(())
                            }
                        },
                        Record::Real(ev) => match signal(ev.handle) {
                            Some(s) => match ev.slope {
                                _ if !ev.recorded => {
                                    enc.real_change(s, f64::from_bits(NAN_UNRECORDED))
                                }
                                None => enc.real_change(s, ev.level),
                                // The event as it is, with how long it has
                                // run: never a level re-based to this step
                                Some(slope) => enc.real_slope_change_aged(
                                    s,
                                    ev.level,
                                    slope,
                                    now.saturating_sub(self.ticks(view, ev.t_event)),
                                ),
                            },
                            None => {
                                bad += 1;
                                Ok(())
                            }
                        },
                    };
                    failed = fed.err();
                });
                if let Some(e) = failed {
                    return Err(Error(format!(
                        "{}: {:?}: {e}",
                        self.path.display(),
                        jobs[k]
                    )));
                }
                if !same || i != expect.offs.len() {
                    return Err(Error(format!(
                        "{}: {:?} has changed since it was read",
                        self.path.display(),
                        jobs[k]
                    )));
                }
                if let Some(p) = progress {
                    p.store(k as u64 + 1, std::sync::atomic::Ordering::Relaxed);
                }
                Ok(())
            },
        )?;
        if want.is_none() && bad > 0 {
            return Err(Error(format!(
                "{}: {bad} values for handles that are not in the hierarchy",
                self.path.display()
            )));
        }
        Ok(enc)
    }

    /// Is `t` the time of step `i` of a job, exactly?
    fn is_step(&self, seg: &SegTimes, i: usize, t: Time) -> bool {
        if self.exact() {
            // (a replay passes a segment's steps in the segment's unit)
            if t.exp == seg.exp {
                t.count == seg.base + u128::from(seg.offs[i])
            } else {
                seg.step(i).cmp_exact(&t) == std::cmp::Ordering::Equal
            }
        } else {
            t.to_units(self.tick1.0, self.tick1.1) == (seg.offs[i], true)
        }
    }
}

impl Covered {
    fn jobs(&self) -> Vec<Job> {
        let mut jobs: Vec<Job> = (0..self.segs.len()).map(|i| Job::Sealed(i, 1)).collect();
        if let Some((seg, len, _)) = &self.tail {
            jobs.push(Job::Tail(*seg, *len));
        }
        jobs
    }

    fn job_times(&self, k: usize) -> &SegTimes {
        match self.segs.get(k) {
            Some(t) => t,
            None => &self.tail.as_ref().unwrap().2,
        }
    }
}

/// `10^exp` s as a timescale: 1, 10 or 100 of the s .. zs unit below it
fn timescale_of(exp: i32) -> Timescale {
    let unit = match exp.div_euclid(3) * 3 {
        -3 => TimescaleUnit::MilliSeconds,
        -6 => TimescaleUnit::MicroSeconds,
        -9 => TimescaleUnit::NanoSeconds,
        -12 => TimescaleUnit::PicoSeconds,
        -15 => TimescaleUnit::FemtoSeconds,
        -18 => TimescaleUnit::AttoSeconds,
        -21 => TimescaleUnit::ZeptoSeconds,
        // (0; a view is never finer than 1 zs, and above a second only
        // 10 s or 100 s, a store unit)
        _ => TimescaleUnit::Seconds,
    };
    let factor = if exp > 0 {
        10u32.saturating_pow(exp.unsigned_abs())
    } else {
        10u32.pow(exp.rem_euclid(3) as u32)
    };
    Timescale::new(factor, unit)
}

struct Lazy {
    core: Core,
    hierarchy: Arc<Hierarchy>,
}

/// A store as far as it had got when it was looked at: its time table
/// and, on demand, its signals.  Signals are read from the segments
/// (mapped from the cache of decompressed segments) for the handles
/// asked for only.  [`Snapshot::update`] takes in what a running
/// simulation has added since, reading only that, including the segment
/// it is still writing (if the writer is on this host).
///
/// Times are in the snapshot's view unit ([`Snapshot::view_timescale`]):
/// one unit for the time table and every signal loaded from it.
#[derive(Clone)]
pub struct Snapshot {
    lazy: Arc<Lazy>,
    covered: Arc<Covered>,
}

impl std::fmt::Debug for Snapshot {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let (segs, tail) = self.extent();
        f.debug_struct("Snapshot")
            .field("path", &self.lazy.core.path)
            .field("segments", &segs)
            .field("open_bytes", &tail)
            .field("reached", &self.covered.reached)
            .field("view", &self.covered.view)
            .finish()
    }
}

/// What [`Snapshot::update`] found.
pub enum Update {
    /// Nothing new
    Same,
    /// The store has grown: a snapshot with the new part.  Also when
    /// only the time the writer has reached moved (steps that added no
    /// bytes): then the snapshot has the same segments, bytes and time
    /// steps, and a later [`Snapshot::reached`].  The new snapshot can
    /// have another view unit ([`Snapshot::view_exp`]) than the one it
    /// grew from: its time table and signals are in its own.
    Grew(Snapshot),
    /// A new run has started over the store: open it again
    Replaced,
}

impl Snapshot {
    /// Opens a store for `hierarchy` (from [`read_header`]) and reads its
    /// time steps: every segment saved and the open one, values skipped.
    pub fn open(dir: impl AsRef<Path>, hierarchy: Arc<Hierarchy>) -> Result<Self> {
        let core = Core::open(dir.as_ref(), &hierarchy)?;
        // (with nothing saved and no open segment yet this is the
        // snapshot: it has the store's unit already)
        let covered = Arc::new(core.nothing());
        let empty = Snapshot {
            lazy: Arc::new(Lazy { core, hierarchy }),
            covered,
        };
        match empty.update()? {
            Update::Same => Ok(empty),
            Update::Grew(s) => Ok(s),
            Update::Replaced => Err(Error(format!(
                "{}: replaced while it was being opened",
                empty.path().display()
            ))),
        }
    }

    pub fn path(&self) -> &Path {
        &self.lazy.core.path
    }

    pub fn hierarchy(&self) -> &Arc<Hierarchy> {
        &self.lazy.hierarchy
    }

    /// Saved segments covered, and whether part of an open one is
    pub fn extent(&self) -> (usize, Option<usize>) {
        (
            self.covered.segs.len(),
            self.covered.tail.as_ref().map(|t| t.1),
        )
    }

    /// The time the writer had reached when this snapshot was taken, in
    /// store units (the writer's, the control channel's: what status
    /// times are compared with; not view ticks, see
    /// [`Snapshot::reached_view`]): the last step committed to the
    /// segment it is writing (which moves on steps that add no bytes),
    /// else the end of the last saved segment.  None for an empty store.
    pub fn reached(&self) -> Option<u64> {
        self.covered.reached
    }

    /// [`Snapshot::reached`] in view ticks, the unit of
    /// [`Snapshot::time_table`] (rounded down if the view unit is the
    /// coarser one).  A store with records r1: as it is.
    pub fn reached_view(&self) -> Option<u64> {
        let c = &self.covered;
        let core = &self.lazy.core;
        c.reached.map(|r| match c.view {
            Some(_) => core.ticks(
                c.view,
                Time {
                    count: u128::from(r),
                    exp: core.unit_exp,
                },
            ),
            None => r,
        })
    }

    /// The exponent of the view unit, `10^exp` s: the unit of
    /// [`Snapshot::time_table`] and of every signal loaded from this
    /// snapshot.  It is the finest of the store unit and the units of
    /// the segments covered, so every step and every event's beginning
    /// is a whole tick -- unless the run does not fit 63 bits of that:
    /// then it is the finest unit in which it does
    /// ([`Snapshot::view_exact`] is false).  A snapshot a run has grown
    /// into can have a finer or a coarser one than its parent.
    /// A snapshot of a store that has nothing yet has the store unit.
    /// None: a store with records r1, whose times are counts of its
    /// hierarchy's `$timescale`, as they always were.
    pub fn view_exp(&self) -> Option<i32> {
        self.covered.view.map(|v| v.0)
    }

    /// [`Snapshot::view_exp`] as a timescale: 1, 10 or 100 of s .. zs.
    /// None: the hierarchy's own timescale holds.
    pub fn view_timescale(&self) -> Option<Timescale> {
        self.view_exp().map(timescale_of)
    }

    /// False when the view unit is coarser than the unit of some segment
    /// covered: times were rounded down to view ticks, so steps less
    /// than a tick apart share one (the last event given there holds
    /// from it on), and a slope is drawn from the tick its event began
    /// in.  Levels and slopes are never changed.
    pub fn view_exact(&self) -> bool {
        self.covered.view.is_none_or(|v| v.1)
    }

    /// `t` in view ticks, rounded down (records r1: in counts of the
    /// hierarchy's timescale); `u64::MAX` if it does not fit
    pub fn to_view(&self, t: Time) -> u64 {
        self.lazy.core.ticks(self.covered.view, t)
    }

    /// The physical unit of a real signal ("V", "A", ...), if the store
    /// has one for it.  It is data, as the producer gave it.
    pub fn unit_of_signal(&self, id: SignalRef) -> Option<String> {
        let var = self.var_of_signal(id)?;
        self.lazy.core.phys.get(&var).cloned()
    }

    /// The store variable of FST handle `handle`: what a live writer
    /// records or not ([`Control::select`], [`Control::recorded`]).
    pub fn var_of(&self, handle: u32) -> Option<u32> {
        self.lazy
            .core
            .var_of
            .get(handle as usize)
            .copied()
            .flatten()
    }

    /// The store variable of a signal of [`Snapshot::hierarchy`].
    pub fn var_of_signal(&self, signal: SignalRef) -> Option<u32> {
        self.var_of(self.lazy.core.map.handle(signal)?)
    }

    /// Takes in what the store has gained since this snapshot.
    pub fn update(&self) -> Result<Update> {
        Ok(match self.lazy.core.grow(&self.covered, true)? {
            Grown::Same => Update::Same,
            Grown::Grew(c) => Update::Grew(Snapshot {
                lazy: self.lazy.clone(),
                covered: Arc::new(c),
            }),
            Grown::Replaced => Update::Replaced,
        })
    }

    /// The time table, as wellen's encoder makes it from this snapshot's
    /// time steps: view ticks, strictly increasing (steps that share a
    /// tick in a view that is not exact are one entry)
    pub fn time_table(&self) -> TimeTable {
        self.lazy.core.time_table(&self.covered)
    }

    /// The signals `ids`, over this snapshot's time table.
    ///
    /// A real signal has its events as they are stored: a level is the
    /// exact double (a NaN with its payload; [`NAN_UNRECORDED`] where the
    /// signal was not recorded), a level and a slope is a
    /// [`wellen::RealSlope`] whose `age` is how many view ticks the event
    /// had already run at the step that carries it (not 0 after a
    /// variable was selected back on in the middle of a ramp).
    pub fn load_signals(&self, ids: &[SignalRef]) -> Result<Vec<Signal>> {
        if ids.is_empty() {
            return Ok(Vec::new());
        }
        let core = &self.lazy.core;
        let h = &*self.lazy.hierarchy;
        let mut want = vec![false; core.map.max_handle as usize + 1];
        for id in ids {
            if let Some(hd) = core.map.handle(*id) {
                want[hd as usize] = true;
            }
        }
        let enc = core.encode(h, &self.covered, Some(&want), None)?;
        let (mut source, _) = enc.finish();
        Ok(source.load_signals(ids, h, true))
    }

    /// What this snapshot has gained over `base`, an earlier snapshot of
    /// the same run that it grew from, so that only that is read: the new
    /// time table entries, and [`Snapshot::load_since`] for the signals.
    /// `base_table` is the time table of `base` as it is held (only its
    /// length and its last entry are looked at).
    ///
    /// The last step of `base` is read again: a step can go on after it
    /// was seen (in the next segment, after a seal, or further on in the
    /// open one, after a select while paused), so what the signals had
    /// there is replaced ([`Since::redo`]).
    ///
    /// None when that cannot be done and everything is to be loaded again:
    /// the snapshots are not of one run, the view unit has changed or is
    /// not exact (times rounded to view ticks can share one), the store has
    /// records r1, `base` has no step, or this snapshot does not cover all
    /// that `base` does.
    pub fn since(&self, base: &Snapshot, base_table: &[u64]) -> Option<Since> {
        let (old, new) = (&*base.covered, &*self.covered);
        if !Arc::ptr_eq(&self.lazy, &base.lazy)
            || new.view != old.view
            || !new.view.is_some_and(|v| v.1)
            || !self.lazy.core.exact()
        {
            return None;
        }
        // The segment of the last step of `base`, and how many steps of it
        // `base` has (a segment can have none: the rest of a step only)
        let old_jobs: Vec<(usize, &SegTimes)> = old
            .segs
            .iter()
            .enumerate()
            .map(|(i, t)| (i, &**t))
            .chain(old.tail.as_ref().map(|(seg, _, t)| (*seg, &**t)))
            .collect();
        let &(first, last_seg) = old_jobs.iter().rev().find(|(_, t)| !t.offs.is_empty())?;
        let have = last_seg.offs.len();
        if !old
            .segs
            .iter()
            .zip(&new.segs)
            .all(|(a, b)| Arc::ptr_eq(a, b))
        {
            return None;
        }
        // This snapshot's jobs from that segment on, with their times
        let mut jobs: Vec<Job> = (first..new.segs.len()).map(|i| Job::Sealed(i, 1)).collect();
        let mut times: Vec<Arc<SegTimes>> = new.segs.get(first..).unwrap_or(&[]).to_vec();
        if let Some((seg, len, t)) = &new.tail {
            if *seg < first {
                return None;
            }
            jobs.push(Job::Tail(*seg, *len));
            times.push(t.clone());
        }
        // all of what `base` has of the segment, at the same times
        let t = times.first()?;
        if t.offs.len() < have
            || t.base != last_seg.base
            || t.exp != last_seg.exp
            || t.offs[..have] != last_seg.offs[..]
        {
            return None;
        }
        // the time table entries after those of `base`, as
        // `Core::time_table` makes them
        let core = &self.lazy.core;
        let redo_time = *base_table.last()?;
        if core.step_ticks(new.view, t, have - 1) != redo_time {
            return None;
        }
        let mut last = redo_time;
        let mut table = Vec::new();
        let mut steps = 0usize;
        for (k, seg) in times.iter().enumerate() {
            for i in 0..seg.offs.len() {
                steps += 1;
                if k == 0 && i < have {
                    continue;
                }
                let t = core.step_ticks(new.view, seg, i);
                if t <= last {
                    // (never in an exact view)
                    return None;
                }
                table.push(t);
                last = t;
            }
        }
        let redo = u32::try_from(base_table.len() - 1).ok()?;
        Some(Since {
            table,
            redo,
            back: (have - 1) as u32,
            redo_time,
            steps,
            jobs,
            times,
        })
    }

    /// The signals `ids` over what `since` (from [`Snapshot::since`] of
    /// this snapshot) has: a replay of the segments from the one the
    /// earlier snapshot's last step is in, so the time table index of a
    /// change is counted from that segment's first step; that last step is
    /// index `since.back`.  `signal.append(&piece, since.back, since.redo)`
    /// makes a signal loaded from the earlier snapshot the one a load of
    /// this one gives.
    pub fn load_since(&self, since: &Since, ids: &[SignalRef]) -> Result<Vec<Signal>> {
        if ids.is_empty() || since.jobs.is_empty() {
            return Ok(Vec::new());
        }
        let core = &self.lazy.core;
        let h = &*self.lazy.hierarchy;
        let mut want = vec![false; core.map.max_handle as usize + 1];
        for id in ids {
            if let Some(hd) = core.map.handle(*id) {
                want[hd as usize] = true;
            }
        }
        let enc = core.encode_jobs(
            h,
            &since.jobs,
            &|k| &since.times[k],
            self.covered.view,
            Some(&want),
            None,
        )?;
        let (mut source, table) = enc.finish();
        // the replay's time table is the steps it passed, the new entries
        // after the first `back`
        let back = since.back as usize;
        if table.len() != since.steps
            || table.get(back) != Some(&since.redo_time)
            || table[back + 1..] != since.table[..]
        {
            return Err(Error(format!(
                "{}: the new part does not have the time steps it was found with",
                self.path().display()
            )));
        }
        Ok(source.load_signals(ids, h, true))
    }
}

/// What a snapshot has gained over an earlier one ([`Snapshot::since`]).
pub struct Since {
    /// The time table entries after those of the earlier snapshot
    pub table: Vec<u64>,
    /// The index of the earlier snapshot's last time table entry: what
    /// signals have there and after is replaced (the step may have gone on)
    pub redo: u32,
    /// The index of that step in a signal of [`Snapshot::load_since`]
    pub back: u32,
    /// Its time
    redo_time: u64,
    /// The steps the replay passes (`back` + 1 + the new entries)
    steps: usize,
    jobs: Vec<Job>,
    times: Vec<Arc<SegTimes>>,
}

impl std::fmt::Debug for Since {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Since")
            .field("new", &self.table.len())
            .field("redo", &self.redo)
            .field("back", &self.back)
            .field("jobs", &self.jobs)
            .finish()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn r1_tick_is_the_header_timescale_as_libsvcd_reads_it() {
        let t = |s: &str| header_tick(s.as_bytes());
        assert_eq!(t("$timescale\n\t1fs\n$end\n"), (1, -15));
        assert_eq!(t("$date x $end $timescale 1ns $end"), (1, -9));
        assert_eq!(t("$timescale 10 ps $end"), (10, -12));
        assert_eq!(t("$timescale\r\n100us\r\n$end"), (100, -6));
        assert_eq!(t("$timescale 1 s $end"), (1, 0));
        assert_eq!(t("$timescale 100s $end"), (100, 0));
        assert_eq!(t("$timescale 010ms $end"), (10, -3));
        // what libsvcd does not read is 1 fs there, so here too
        assert_eq!(t(""), (1, -15));
        assert_eq!(t("$scope module top $end"), (1, -15));
        assert_eq!(t("$timescale 2ns $end"), (1, -15));
        assert_eq!(t("$timescale 1000ns $end"), (1, -15));
        assert_eq!(t("$timescale ns $end"), (1, -15));
        assert_eq!(t("$timescale 1as $end"), (1, -15));
        assert_eq!(t("$timescale 1 n s $end"), (1, -9));
        assert_eq!(t("$timescale 1nsx $end"), (1, -15));
        assert_eq!(t("$timescale 1 nanoseconds-are-long $end"), (1, -15));
        // only the first one, and only before the definitions end
        assert_eq!(t("$timescale 1ns $end $timescale 1ps $end"), (1, -9));
        assert_eq!(t("$enddefinitions $end $timescale 1ns $end"), (1, -15));
        assert_eq!(t("$timescale 1ns"), (1, -9));
    }

    #[test]
    fn view_unit_as_a_timescale() {
        use TimescaleUnit::*;
        for (exp, factor, unit) in [
            (0, 1, Seconds),
            (-1, 100, MilliSeconds),
            (-2, 10, MilliSeconds),
            (-3, 1, MilliSeconds),
            (-7, 100, NanoSeconds),
            (-8, 10, NanoSeconds),
            (-9, 1, NanoSeconds),
            (-10, 100, PicoSeconds),
            (-12, 1, PicoSeconds),
            (-15, 1, FemtoSeconds),
            (-17, 10, AttoSeconds),
            (-18, 1, AttoSeconds),
            (-20, 10, ZeptoSeconds),
            (-21, 1, ZeptoSeconds),
            (-6, 1, MicroSeconds),
            (1, 10, Seconds),
            (2, 100, Seconds),
        ] {
            let ts = timescale_of(exp);
            assert_eq!((ts.factor, ts.unit), (factor, unit), "10^{exp} s");
            // it is that many seconds
            let e = i32::from(unit.to_exponent().unwrap()) + factor.ilog10() as i32;
            assert_eq!(e, exp);
        }
    }

    /// A core without a store behind it
    fn core(records: u32, unit_exp: i32) -> Core {
        Core {
            path: PathBuf::new(),
            map: HandleMap {
                offset: 0,
                max_handle: 0,
            },
            ident: Ident {
                dev: 0,
                ino: 0,
                mtime: 0,
                mtime_ns: 0,
                size: 0,
            },
            var_of: Vec::new(),
            records,
            unit_exp,
            tick1: (1, -9),
            phys: HashMap::new(),
        }
    }

    fn seg(exp: i32, base: u128, offs: &[u64]) -> Arc<SegTimes> {
        Arc::new(SegTimes {
            exp,
            base,
            offs: offs.to_vec(),
        })
    }

    #[test]
    fn view_unit_of_what_is_covered() {
        let c = core(2, -9);
        // nothing yet: the store unit
        assert_eq!(c.view_of(&[], None, None), Some((-9, true)));
        // the finest of the store unit and the segments
        let ns = seg(-9, 0, &[0, 10]);
        let ps = seg(-12, 20_000, &[0, 5]);
        assert_eq!(
            c.view_of(std::slice::from_ref(&ns), None, Some(10)),
            Some((-9, true))
        );
        assert_eq!(
            c.view_of(&[ns.clone(), ps.clone()], None, Some(20)),
            Some((-12, true))
        );
        // a coarser segment does not make it coarser than the store unit
        let us = seg(-6, 0, &[1]);
        assert_eq!(
            c.view_of(std::slice::from_ref(&us), None, Some(1000)),
            Some((-9, true))
        );
        // the open segment counts once it has a step
        let zs = seg(-21, 30, &[0]);
        let none = seg(-21, 0, &[]);
        assert_eq!(
            c.view_of(std::slice::from_ref(&ns), Some(&zs), Some(10)),
            Some((-21, true))
        );
        assert_eq!(
            c.view_of(std::slice::from_ref(&ns), Some(&none), Some(10)),
            Some((-9, true))
        );
        // a saved segment's unit counts whether or not it has a step
        assert_eq!(
            c.view_of(&[ns.clone(), none.clone()], None, Some(10)),
            Some((-21, true))
        );

        // 63 bits: the last step decides ...
        let last = (1u128 << 63) - 1;
        let fits = seg(-21, last, &[0]);
        assert_eq!(c.view_of(&[fits], None, Some(9)), Some((-21, true)));
        let over = seg(-21, last, &[0, 1]);
        assert_eq!(
            c.view_of(std::slice::from_ref(&over), None, Some(9)),
            Some((-20, false))
        );
        // (the last step covered: the open segment's if it has one)
        let early = seg(-21, 5, &[0]);
        assert_eq!(
            c.view_of(std::slice::from_ref(&over), Some(&early), Some(9)),
            Some((-21, true))
        );
        assert_eq!(
            c.view_of(std::slice::from_ref(&early), Some(&over), Some(9)),
            Some((-20, false))
        );
        // ... and so does the time reached, which a viewer shows too: a
        // run that went on for 10 ms (10^7 ns) without a step
        assert_eq!(
            c.view_of(std::slice::from_ref(&early), None, Some(10_000_000)),
            Some((-20, false))
        );
        assert_eq!(
            c.view_of(std::slice::from_ref(&early), None, Some(9_000_000)),
            Some((-21, true))
        );
        // as coarse as it takes, to a second (and the store unit's 10 s
        // or 100 s beyond that)
        assert_eq!(
            c.view_of(std::slice::from_ref(&early), None, Some(u64::MAX)),
            Some((-8, false))
        );
        assert_eq!(
            c.view_of(std::slice::from_ref(&early), None, Some((1 << 63) - 1)),
            Some((-9, false))
        );
        let s100 = core(2, 2);
        assert_eq!(s100.view_of(&[], None, Some(7)), Some((2, true)));
        assert_eq!(
            s100.view_of(std::slice::from_ref(&early), None, None),
            Some((-21, true))
        );
        // (700 s is 7 x 10^18 of 10^-16 s)
        assert_eq!(
            s100.view_of(std::slice::from_ref(&early), None, Some(7)),
            Some((-16, false))
        );
        assert_eq!(
            s100.view_of(std::slice::from_ref(&early), None, Some(u64::MAX)),
            Some((2, false))
        );
        // records 1 have no view unit
        assert_eq!(
            core(1, -9).view_of(std::slice::from_ref(&ns), None, Some(10)),
            None
        );
    }

    #[test]
    fn ticks_of_a_view() {
        let t = |count: u128, exp: i32| Time { count, exp };
        let c = core(2, -9);
        let view = Some((-12, true));
        assert_eq!(c.ticks(view, t(5, -9)), 5000);
        assert_eq!(c.ticks(view, t(5, -12)), 5);
        assert_eq!(c.ticks(view, t(5999, -15)), 5); // rounded down
        assert_eq!(c.ticks(view, t(u128::MAX, 0)), u64::MAX);
        assert_eq!(c.ticks(view, t(u128::from(u64::MAX) + 1, -12)), u64::MAX);
        // records 1: counts of the header's timescale (here 1 ns)
        let c = core(1, -9);
        assert_eq!(c.ticks(None, t(5, -9)), 5);
        assert_eq!(c.ticks(None, t(5, -6)), 5000);
        let s = seg(-9, 100, &[0, 7]);
        assert_eq!(c.step_ticks(None, &s, 1), 7);
        assert_eq!(c.step_units(&s, 1), 7);
        assert!(c.is_step(&s, 1, t(7, -9)));
        assert!(c.is_step(&s, 1, t(7000, -12)));
        assert!(!c.is_step(&s, 1, t(7001, -12)));
        assert!(!c.is_step(&s, 0, t(7, -9)));
        // records 2: base + offset in the segment's unit, any form of it
        let c = core(2, -9);
        assert_eq!(c.step_ticks(view, &s, 1), 107_000);
        assert_eq!(c.step_units(&s, 1), 107);
        assert!(c.is_step(&s, 1, t(107, -9)));
        assert!(c.is_step(&s, 1, t(107_000, -12)));
        assert!(!c.is_step(&s, 1, t(107_001, -12)));
        assert!(!c.is_step(&s, 1, t(7, -9)));
        let fine = seg(-12, 1500, &[0, 700]);
        assert_eq!(c.step_units(&fine, 1), 2); // 2.2 ns, rounded down
    }

    #[test]
    fn times_given_to_libsvcd() {
        let raw = |count: u128, exp: i32| {
            RawTime::of(Time { count, exp }).map(|r| (r.time().count, r.exp, r.zero))
        };
        assert_eq!(raw(102, -9), Some((102, -9, 0)));
        assert_eq!(raw(0, 0), Some((0, 0, 0)));
        assert_eq!(raw(0, 99), Some((0, 0, 0)));
        // 128 bits of count, as given (not canonical)
        let big = 1_000_000_000_000_000_000_009u128;
        assert_eq!(raw(big, -21), Some((big, -21, 0)));
        let r = RawTime::of(Time {
            count: big,
            exp: -21,
        })
        .unwrap();
        assert_eq!((r.lo, r.hi), (big as u64, (big >> 64) as u64));
        // above a second: whole seconds
        assert_eq!(raw(5, 2), Some((500, 0, 0)));
        // below a zs: only what is whole zs
        assert_eq!(raw(50, -22), Some((5, -21, 0)));
        assert_eq!(raw(5, -22), None);
        // the range of a store: less than 2^127 zs
        let end = (1u128 << 127) - 1;
        assert_eq!(raw(end, -21), Some((end, -21, 0)));
        assert_eq!(raw(end + 1, -21), None);
        assert_eq!(
            raw(170_141_183_460_469_231, 0),
            Some((170_141_183_460_469_231, 0, 0))
        );
        assert_eq!(raw(170_141_183_460_469_232, 0), None);
        assert_eq!(raw(u128::MAX, 0), None);
        assert_eq!(raw(1, 40), None);
    }

    #[test]
    fn events_keep_every_record() {
        let nan = f64::from_bits(0x7ff8_0000_00ab_cdef);
        let recs = [
            Record::Time {
                t: Time {
                    count: 1_000_000_000_000_000_000_009,
                    exp: -21,
                },
                kind: StepKind::First,
            },
            Record::Value {
                handle: 3,
                token: b"b0101",
            },
            Record::Value {
                handle: 4,
                token: b"",
            },
            Record::Real(RealEvent {
                handle: 1,
                var: 0,
                slope: Some(-0.0),
                level: nan,
                recorded: true,
                t_event: Time { count: 7, exp: -18 },
            }),
            Record::Time {
                t: Time { count: 2, exp: 0 },
                kind: StepKind::Step,
            },
            Record::Real(RealEvent {
                handle: 2,
                var: 1,
                slope: None,
                level: f64::from_bits(NAN_UNRECORDED),
                recorded: false,
                t_event: Time::ZERO,
            }),
            Record::Real(RealEvent {
                handle: 0xffff_fe00,
                var: 9,
                slope: None,
                level: 0.1,
                recorded: true,
                t_event: Time::ZERO,
            }),
            Record::Time {
                t: Time { count: 3, exp: 0 },
                kind: StepKind::End,
            },
        ];
        let mut ev = Events::default();
        for r in recs {
            ev.push(r);
        }
        let mut out = Vec::new();
        ev.feed(|r| out.push(format!("{r:?}")));
        let want: Vec<String> = recs.iter().map(|r| format!("{r:?}")).collect();
        assert_eq!(out, want);
        // (bits, not ==: a NaN level and a -0.0 slope)
        let mut bits = Vec::new();
        ev.feed(|r| {
            if let Record::Real(e) = r {
                bits.push((e.level.to_bits(), e.slope.map(f64::to_bits)));
            }
        });
        assert_eq!(
            bits[0],
            (0x7ff8_0000_00ab_cdef, Some(0x8000_0000_0000_0000))
        );
        assert_eq!(bits[1], (NAN_UNRECORDED, None));
    }

    #[test]
    fn value_of_an_event() {
        let ev = |slope: Option<f64>, t_event: Time| RealEvent {
            handle: 1,
            var: 0,
            slope,
            level: 1.0,
            recorded: true,
            t_event,
        };
        let t = |count: u128, exp: i32| Time { count, exp };
        // 1 + 1e6 /s for 250 fs
        let e = ev(Some(1e6), t(5, -9));
        assert_eq!(e.value_at(t(5_000_250, -15)).to_bits(), 0x3ff00000431bde83);
        assert_eq!(e.value_at(t(5, -9)), 1.0);
        assert_eq!(e.value_at(t(4, -9)), 1.0);
        assert_eq!(e.value_at(t(0, 0)), 1.0);
        // a level, whatever the time; -0.0 stays -0.0
        assert_eq!(ev(None, Time::ZERO).value_at(t(9, 0)), 1.0);
        let mut z = ev(Some(0.0), Time::ZERO);
        z.level = -0.0;
        assert_eq!(z.value_at(Time::ZERO).to_bits(), (-0.0f64).to_bits());
        assert_eq!(z.value_at(t(1, 0)).to_bits(), 0.0f64.to_bits());
        // not recorded: the bits that say so
        let off = RealEvent {
            handle: 1,
            var: 0,
            slope: None,
            level: f64::from_bits(NAN_UNRECORDED),
            recorded: false,
            t_event: Time::ZERO,
        };
        assert_eq!(off.value_at(t(3, -9)).to_bits(), NAN_UNRECORDED);
        // forms that only fit 128 bits when canonical
        let far = ev(Some(2.0), t(10u128.pow(38), -38));
        assert_eq!(far.value_at(t(4, 0)), 7.0);
        // times no store holds, more than 2^128 ticks apart: about right
        let e = ev(Some(2.0), t(1, -30));
        assert_eq!(e.value_at(t(u128::MAX, 0)), 1.0 + 2.0 * (u128::MAX as f64));
        let e = ev(Some(2.0), t(u128::MAX, 0));
        assert_eq!(e.value_at(t(1, -30)), 1.0);
    }
}
