// SPDX-License-Identifier: GPL-3.0-or-later
// SPDX-FileCopyrightText: 2026 D. Kevin Cameron
//
// Where two runs first differ: libsvcd's `svcd_diff` (src/svcd_diff.c,
// include/svcd_diff.h), what `svcd diff A B` prints, for a viewer.

use std::ffi::{CStr, CString, c_char, c_int, c_void};
use std::path::Path;

use crate::{Error, RawStore, RawTime, Result, Store, Time, err_string};

/// svcd_diff_opts
#[repr(C)]
struct RawOpts {
    abstol: f64,
    reltol: f64,
    ttol: RawTime,
    start: RawTime,
    end: RawTime,
    has_start: c_int,
    has_end: c_int,
    want: Option<extern "C" fn(*mut c_void, *const c_char) -> c_int>,
    want_user: *mut c_void,
    map_a: *const c_char,
    map_b: *const c_char,
    all: c_int,
    common: c_int,
    min_span: RawTime,
    floor_dbc: f64,
    has_floor: c_int,
}

/// svcd_diff_hit
#[repr(C)]
struct RawHit {
    what: c_int,
    path: *const c_char,
    t: RawTime,
    estimated: c_int,
    a: [c_char; 96],
    b: [c_char; 96],
}

/// svcd_diff_stats
#[repr(C)]
struct RawStats {
    compared: u64,
    candidates: u64,
    through: RawTime,
    names_a: u64,
    names_b: u64,
    first_a: [c_char; 256],
    first_b: [c_char; 256],
}

type HitFn = extern "C" fn(*mut c_void, *const RawHit);

unsafe extern "C" {
    fn svcd_diff(
        a: *mut RawStore,
        b: *mut RawStore,
        o: *const RawOpts,
        hit: HitFn,
        user: *mut c_void,
        stats: *mut RawStats,
        err: *mut c_char,
        errlen: usize,
    ) -> c_int;
    fn svcd_axis_parse(s: *const c_char, unit: *const c_char, out: *mut RawTime) -> c_int;
    fn svcd_axis_format(t: *const RawTime, unit: *const c_char, buf: *mut c_char, n: usize);
    fn svcd_nvc_axis(s: *mut RawStore, name: *mut *const c_char, unit: *mut *const c_char)
    -> c_int;
    fn fnmatch(pattern: *const c_char, string: *const c_char, flags: c_int) -> c_int;
}

/// What is compared, and how: `svcd diff`'s options.  Times are on the
/// axis of the runs (seconds, or Hz for a sweep): [`parse_axis`].
#[derive(Clone, Debug, Default, PartialEq)]
pub struct DiffOptions {
    /// Reals differ by more than `abstol + reltol * max(|a|, |b|)`; both
    /// 0: exactly
    pub abstol: f64,
    pub reltol: f64,
    /// An edge or a ramp moved by up to this is no difference
    pub ttol: Option<Time>,
    pub start: Option<Time>,
    pub end: Option<Time>,
    /// A's paths under the first are B's under the second (runs of two
    /// tops)
    pub map: Option<(String, String)>,
    /// The first divergence of every signal, not only the first one
    pub all: bool,
    /// A path in one store only is no difference
    pub common: bool,
    /// A divergence counts once it lasts this long
    pub min_span: Option<Time>,
    /// In spectra: a line this many dB (negative) under the peak in both
    /// runs is noise
    pub floor_dbc: Option<f64>,
    /// The signals compared (`svcd diff`'s GLOBs); empty: all
    pub globs: Vec<String>,
}

/// What a [`DiffHit`] is
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DiffWhat {
    /// The signal diverges at the time: its values there
    Value,
    /// The runs end apart: the time is the earlier end, the values the ends
    End,
    /// The path is in A only
    OnlyA,
    /// The path is in B only
    OnlyB,
    /// Real in one store, not in the other ("real", "other")
    Kind,
}

/// A difference of the two runs
#[derive(Clone, Debug, PartialEq)]
pub struct DiffHit {
    pub what: DiffWhat,
    /// A's dotted path (None for [`DiffWhat::End`])
    pub path: Option<String>,
    /// Canonical; zero for paths in one store only and kinds
    pub t: Time,
    /// The time is where two straight lines' difference crossed the
    /// tolerance (floored to A's store unit)
    pub estimated: bool,
    /// The values, as `svcd diff` prints them
    pub a: String,
    pub b: String,
}

/// The differences of two runs, in time order (paths in one store and
/// kinds first)
#[derive(Clone, Debug)]
pub struct Diff {
    pub hits: Vec<DiffHit>,
    /// Signals compared
    pub compared: u64,
    /// Compared up to here
    pub through: Time,
    /// The unit of the runs' axis: "s", or "Hz" for a sweep
    pub axis_unit: String,
}

extern "C" fn on_hit(user: *mut c_void, h: *const RawHit) {
    let v = unsafe { &mut *user.cast::<Vec<DiffHit>>() };
    let h = unsafe { &*h };
    let text = |b: &[c_char]| {
        unsafe { CStr::from_ptr(b.as_ptr()) }
            .to_string_lossy()
            .into_owned()
    };
    v.push(DiffHit {
        what: match h.what {
            2 => DiffWhat::End,
            3 => DiffWhat::OnlyA,
            4 => DiffWhat::OnlyB,
            5 => DiffWhat::Kind,
            _ => DiffWhat::Value,
        },
        path: (!h.path.is_null()).then(|| {
            unsafe { CStr::from_ptr(h.path) }
                .to_string_lossy()
                .into_owned()
        }),
        t: h.t.time(),
        estimated: h.estimated != 0,
        a: text(&h.a),
        b: text(&h.b),
    });
}

/// `GLOB` against `path` as `svcd diff` matches it (fnmatch: `*` crosses
/// dots): the path, or the path without a trailing `[range]`; a glob
/// without a dot also against the last name of the path
pub fn glob_matches(glob: &str, path: &str) -> bool {
    fn one(glob: &CStr, path: &str) -> bool {
        let m = |p: &str| {
            CString::new(p).is_ok_and(|p| unsafe { fnmatch(glob.as_ptr(), p.as_ptr(), 0) } == 0)
        };
        if m(path) {
            return true;
        }
        match (path.strip_suffix(']'), path.rfind('[')) {
            (Some(_), Some(b)) if b > 0 && path.rfind('.').is_none_or(|d| d < b) => m(&path[..b]),
            _ => false,
        }
    }
    let Ok(g) = CString::new(glob) else {
        return false;
    };
    if one(&g, path) {
        return true;
    }
    if glob.contains('.') {
        return false;
    }
    // the last name: after the last dot outside a [range]
    let (mut depth, mut leaf) = (0usize, 0usize);
    for (i, c) in path.char_indices() {
        match c {
            '[' => depth += 1,
            ']' if depth > 0 => depth -= 1,
            '.' if depth == 0 => leaf = i + 1,
            _ => {}
        }
    }
    leaf > 0 && one(&g, &path[leaf..])
}

extern "C" fn on_want(user: *mut c_void, path: *const c_char) -> c_int {
    let globs = unsafe { &*user.cast::<Vec<String>>() };
    let path = unsafe { CStr::from_ptr(path) }.to_string_lossy();
    c_int::from(globs.iter().any(|g| glob_matches(g, &path)))
}

fn raw_time(t: Option<Time>, what: &str) -> Result<RawTime> {
    match t {
        None => Ok(RawTime {
            lo: 0,
            hi: 0,
            exp: 0,
            zero: 0,
        }),
        Some(t) => RawTime::of(t).ok_or_else(|| Error(format!("diff: {what} is out of range"))),
    }
}

/// The unit of a store's axis: "s", or the unit of a sweep's ("Hz")
fn axis_unit(s: &Store) -> String {
    let (mut n, mut u): (*const c_char, *const c_char) = (std::ptr::null(), std::ptr::null());
    if s.dialect() == "nvc" && unsafe { svcd_nvc_axis(s.raw, &mut n, &mut u) } == 0 && !u.is_null()
    {
        return unsafe { CStr::from_ptr(u) }.to_string_lossy().into_owned();
    }
    "s".into()
}

/// The unit of the axis of the store at `dir`: "s", or "Hz" for a sweep
pub fn store_axis_unit(dir: impl AsRef<Path>) -> Result<String> {
    Ok(axis_unit(&Store::open(dir)?))
}

/// A number and a unit on an axis of `unit` ("10ns", "1.5us" for "s";
/// "2.5MHz", "1k" for "Hz"; "0"), as `svcd diff` reads its options
pub fn parse_axis(s: &str, unit: &str) -> Option<Time> {
    let c = CString::new(s.trim()).ok()?;
    let u = CString::new(unit).ok()?;
    let mut t = RawTime {
        lo: 0,
        hi: 0,
        exp: 0,
        zero: 0,
    };
    (unsafe { svcd_axis_parse(c.as_ptr(), u.as_ptr(), &mut t) } == 0).then(|| t.time())
}

/// A time on an axis of `unit`, as `svcd diff` prints it ("12.5ns", "1kHz")
pub fn format_axis(t: Time, unit: &str) -> String {
    let (Some(r), Ok(u)) = (RawTime::of(t), CString::new(unit)) else {
        return format!("{}e{}", t.count, t.exp);
    };
    let mut buf = [0 as c_char; 64];
    unsafe { svcd_axis_format(&r, u.as_ptr(), buf.as_mut_ptr(), buf.len()) };
    unsafe { CStr::from_ptr(buf.as_ptr()) }
        .to_string_lossy()
        .into_owned()
}

/// Where the runs in stores `a` and `b` differ (`svcd diff A B`): every
/// difference, in time order.  An error if they cannot be compared (a
/// sweep against a transient, a store that cannot be read).
pub fn diff(a: impl AsRef<Path>, b: impl AsRef<Path>, o: &DiffOptions) -> Result<Diff> {
    let sa = Store::open(a)?;
    let sb = Store::open(b)?;
    let cstr = |s: &str| CString::new(s).map_err(|_| Error("diff: a NUL byte in --map".into()));
    let map = match &o.map {
        Some((ma, mb)) => Some((cstr(ma)?, cstr(mb)?)),
        None => None,
    };
    let mut globs = o.globs.clone();
    let raw = RawOpts {
        abstol: o.abstol,
        reltol: o.reltol,
        ttol: raw_time(o.ttol, "the time tolerance")?,
        start: raw_time(o.start, "the start")?,
        end: raw_time(o.end, "the end")?,
        has_start: c_int::from(o.start.is_some()),
        has_end: c_int::from(o.end.is_some()),
        want: (!globs.is_empty()).then_some(on_want as extern "C" fn(_, _) -> _),
        want_user: (&raw mut globs).cast(),
        map_a: map.as_ref().map_or(std::ptr::null(), |m| m.0.as_ptr()),
        map_b: map.as_ref().map_or(std::ptr::null(), |m| m.1.as_ptr()),
        all: c_int::from(o.all),
        common: c_int::from(o.common),
        min_span: raw_time(o.min_span, "--min-span")?,
        floor_dbc: o.floor_dbc.unwrap_or(0.0),
        has_floor: c_int::from(o.floor_dbc.is_some()),
    };
    let mut hits: Vec<DiffHit> = Vec::new();
    let mut stats: RawStats = unsafe { std::mem::zeroed() };
    let mut err = [0u8; 512];
    let n = unsafe {
        svcd_diff(
            sa.raw,
            sb.raw,
            &raw,
            on_hit,
            (&raw mut hits).cast(),
            &mut stats,
            err.as_mut_ptr().cast(),
            err.len(),
        )
    };
    if n < 0 {
        return Err(Error(err_string(&err)));
    }
    Ok(Diff {
        hits,
        compared: stats.compared,
        through: stats.through.time(),
        axis_unit: axis_unit(&sa),
    })
}
