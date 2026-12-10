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
//! A variable that was not recorded for a while (selected out of a live
//! run, see [`ctl`]) reads as the VCD unknown over that span: `x` bits,
//! NaN for a real, an empty string for a string.

use std::ffi::{CStr, CString, c_char, c_int, c_void};
use std::path::{Path, PathBuf};
use std::sync::Arc;

pub mod ctl;
#[cfg(any(test, feature = "testing"))]
pub use ctl::testing;
pub use ctl::{Cause, Control, Reach, RunState, Status, control};

use wellen::{
    Encoder, Hierarchy, LoadOptions, Signal, SignalRef, SignalSource, TimeTable, WellenError,
};

#[repr(C)]
struct RawStore {
    _private: [u8; 0],
}

/// svcd_seg_info
#[repr(C)]
struct SegInfo {
    seq: u64,
    t_first: u64,
    t_last: u64,
    log_raw: u64,
    log_stored: u64,
    kf_raw: u64,
    kf_stored: u64,
    file_bytes: u64,
}
const _: () = assert!(std::mem::size_of::<SegInfo>() == 64);

type TimeFn = extern "C" fn(*mut c_void, u64, c_int);
type ValueFn = extern "C" fn(*mut c_void, u32, *const c_char, usize);
type NameFn = extern "C" fn(*mut c_void, *const c_char, u32, u32);

unsafe extern "C" {
    fn svcd_store_open(dir: *const c_char, err: *mut c_char, errlen: usize) -> *mut RawStore;
    fn svcd_store_close(s: *mut RawStore);
    fn svcd_store_dialect(s: *const RawStore) -> *const c_char;
    fn svcd_store_nsegs(s: *const RawStore) -> usize;
    fn svcd_store_tail(s: *mut RawStore, seq: *mut u64, committed: *mut u64) -> c_int;
    fn svcd_store_tail_at(
        s: *mut RawStore,
        seq: *mut u64,
        committed: *mut u64,
        t_last: *mut u64,
    ) -> c_int;
    fn svcd_store_seg(s: *const RawStore, i: usize) -> *const SegInfo;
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

/// An open store.
pub struct Store {
    raw: *mut RawStore,
    path: PathBuf,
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
        Ok(Self { raw, path })
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    pub fn dialect(&self) -> String {
        unsafe { CStr::from_ptr(svcd_store_dialect(self.raw)) }
            .to_string_lossy()
            .into_owned()
    }

    pub fn segments(&self) -> usize {
        unsafe { svcd_store_nsegs(self.raw) }
    }

    /// The VCD header of an nvc store and the largest FST handle in it.
    pub fn vcd_header(&self) -> Result<(Vec<u8>, u32)> {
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
        let bytes = unsafe { std::slice::from_raw_parts(text.cast::<u8>(), len) }.to_vec();
        Ok((bytes, maxh))
    }

    /// The store variable of each FST handle up to `max_handle` (index =
    /// handle): the unit a live writer records or not
    /// ([`Control::select`]); None for handles not in the store.
    pub fn var_of_handles(&self, max_handle: u32) -> Result<Vec<Option<u32>>> {
        self.need_nvc()?;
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
        self.need_nvc()?;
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
    /// (`want[handle]`, all if `None`).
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

    /// The time span of saved segment `i`: (first, last step)
    pub fn segment_times(&self, i: usize) -> Option<(u64, u64)> {
        if i >= self.segments() {
            return None;
        }
        let si = unsafe { svcd_store_seg(self.raw, i) };
        if si.is_null() {
            return None;
        }
        let si = unsafe { &*si };
        Some((si.t_first, si.t_last))
    }

    fn replay_job(
        &self,
        job: Job,
        want: Option<&[bool]>,
        mut time: impl FnMut(u64),
        mut value: impl FnMut(u32, &[u8]),
    ) -> Result<()> {
        self.need_nvc()?;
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

    fn need_nvc(&self) -> Result<()> {
        let d = self.dialect();
        if d == DIALECT_NVC {
            Ok(())
        } else {
            Err(Error(format!(
                "{}: dialect '{d}' cannot be read yet (only '{DIALECT_NVC}')",
                self.path.display()
            )))
        }
    }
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
pub fn read_header(dir: impl AsRef<Path>, options: &LoadOptions) -> Result<Header> {
    let store = Store::open(&dir)?;
    let (mut text, _) = store.vcd_header()?;
    if !text.ends_with(b"\n") {
        text.push(b'\n');
    }
    let header = wellen::viewers::read_header(std::io::Cursor::new(text), options)
        .map_err(|e: WellenError| Error(format!("schema header: {e}")))?;
    Ok(Header {
        hierarchy: header.hierarchy,
        path: store.path().to_path_buf(),
    })
}

/// What a segment's replay passed: time steps and values, in order.
#[derive(Default)]
struct Events {
    bytes: Vec<u8>,
}

const EV_TIME: u32 = u32::MAX;

impl Events {
    fn time(&mut self, t: u64) {
        self.bytes.extend_from_slice(&EV_TIME.to_le_bytes());
        self.bytes.extend_from_slice(&t.to_le_bytes());
    }

    fn value(&mut self, h: u32, tok: &[u8]) {
        self.bytes.extend_from_slice(&h.to_le_bytes());
        self.bytes
            .extend_from_slice(&(tok.len() as u32).to_le_bytes());
        self.bytes.extend_from_slice(tok);
    }

    fn feed(&self, mut time: impl FnMut(u64), mut value: impl FnMut(u32, &[u8])) {
        let b = &self.bytes;
        let mut i = 0;
        let u32_at = |i: usize| u32::from_le_bytes(b[i..i + 4].try_into().unwrap());
        while i < b.len() {
            let tag = u32_at(i);
            i += 4;
            if tag == EV_TIME {
                time(u64::from_le_bytes(b[i..i + 8].try_into().unwrap()));
                i += 8;
            } else {
                let n = u32_at(i) as usize;
                i += 4;
                value(tag, &b[i..i + n]);
                i += n;
            }
        }
    }
}

/// Replays `jobs` on worker threads, each from the keyframe before it,
/// at most a window of jobs ahead of `sink`, which gets each job's events
/// in order on this thread.  `want` as in [`Store::replay`].
fn replay_parallel(
    dir: &Path,
    jobs: &[Job],
    want: Option<&[bool]>,
    mut sink: impl FnMut(usize, Events) -> Result<()>,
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
    struct Shared {
        next: usize,                        // next job to take
        fed: usize,                         // jobs passed to the sink so far
        ready: Vec<Option<Result<Events>>>, // by job
        stop: bool,
    }
    let shared = std::sync::Mutex::new(Shared {
        next: 0,
        fed: 0,
        ready: (0..n).map(|_| None).collect(),
        stop: false,
    });
    let cv = std::sync::Condvar::new();

    std::thread::scope(|scope| {
        for _ in 0..threads.min(n) {
            scope.spawn(|| {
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
                    let res = (|| -> Result<Events> {
                        let st = Store::open(dir)?;
                        let ev = std::cell::RefCell::new(Events::default());
                        st.replay_job(
                            jobs[k],
                            want,
                            |t| ev.borrow_mut().time(t),
                            |h, tok| ev.borrow_mut().value(h, tok),
                        )?;
                        Ok(ev.into_inner())
                    })();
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
/// The whole store is replayed into wellen's encoder, as wellen's VCD
/// reader does with a VCD body: segments in parallel, each from the
/// keyframe before it, fed to the encoder in order.  `progress` counts
/// segments.  [`Snapshot`] loads signals on demand instead.
pub fn read_body(
    dir: impl AsRef<Path>,
    hierarchy: &Hierarchy,
    progress: Option<Arc<std::sync::atomic::AtomicU64>>,
) -> Result<(SignalSource, TimeTable)> {
    let dir = dir.as_ref();
    let store = Store::open(dir)?;
    let (_, max_handle) = store.vcd_header()?;
    let map = HandleMap::new(hierarchy, max_handle);
    let mut enc = Encoder::new(hierarchy);
    let mut bad = 0u64;
    let jobs: Vec<Job> = (0..store.segments()).map(|i| Job::Sealed(i, 1)).collect();
    replay_parallel(dir, &jobs, None, |k, ev| {
        let e = std::cell::RefCell::new(&mut enc);
        ev.feed(
            |t| e.borrow_mut().time_change(t),
            |h, tok| match map.signal(h) {
                Some(s) if hierarchy.get_signal_tpe(s).is_some() => {
                    e.borrow_mut().vcd_value_change(s, tok)
                }
                _ => bad += 1,
            },
        );
        if let Some(p) = &progress {
            p.store(k as u64 + 1, std::sync::atomic::Ordering::Relaxed);
        }
        Ok(())
    })?;
    if bad > 0 {
        return Err(Error(format!(
            "{}: {bad} values for handles that are not in the hierarchy",
            store.path().display()
        )));
    }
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

struct Lazy {
    path: PathBuf,
    hierarchy: Arc<Hierarchy>,
    map: HandleMap,
    ident: Ident,
    /// The store variable of each handle
    var_of: Vec<Option<u32>>,
}

/// The times of what one snapshot covers.
struct Covered {
    /// The time steps of each saved segment
    segs: Vec<Arc<Vec<u64>>>,
    /// The segment still being written: index, bytes, time steps
    tail: Option<(usize, usize, Arc<Vec<u64>>)>,
    /// The time the writer had reached (writer units)
    reached: Option<u64>,
}

/// A store as far as it had got when it was looked at: its time table
/// and, on demand, its signals.  Signals are read from the segments
/// (mapped from the cache of decompressed segments) for the handles
/// asked for only.  [`Snapshot::update`] takes in what a running
/// simulation has added since, reading only that, including the segment
/// it is still writing (if the writer is on this host).
#[derive(Clone)]
pub struct Snapshot {
    lazy: Arc<Lazy>,
    covered: Arc<Covered>,
}

impl std::fmt::Debug for Snapshot {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let (segs, tail) = self.extent();
        f.debug_struct("Snapshot")
            .field("path", &self.lazy.path)
            .field("segments", &segs)
            .field("open_bytes", &tail)
            .field("reached", &self.covered.reached)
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
    /// table, and a later [`Snapshot::reached`].
    Grew(Snapshot),
    /// A new run has started over the store: open it again
    Replaced,
}

impl Snapshot {
    /// Opens a store for `hierarchy` (from [`read_header`]) and reads its
    /// time steps: every segment saved and the open one, values skipped.
    pub fn open(dir: impl AsRef<Path>, hierarchy: Arc<Hierarchy>) -> Result<Self> {
        let path = dir.as_ref().to_path_buf();
        let ident = Ident::of(&path)?;
        let store = Store::open(&path)?;
        let (_, max_handle) = store.vcd_header()?;
        let map = HandleMap::new(&hierarchy, max_handle);
        let var_of = store.var_of_handles(max_handle)?;
        drop(store);
        let empty = Snapshot {
            lazy: Arc::new(Lazy {
                path,
                hierarchy,
                map,
                ident,
                var_of,
            }),
            covered: Arc::new(Covered {
                segs: Vec::new(),
                tail: None,
                reached: None,
            }),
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
        &self.lazy.path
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
    /// writer units: the last step committed to the segment it is
    /// writing (which moves on steps that add no bytes), else the end of
    /// the last saved segment.  None for an empty store.
    pub fn reached(&self) -> Option<u64> {
        self.covered.reached
    }

    /// The store variable of FST handle `handle`: what a live writer
    /// records or not ([`Control::select`], [`Control::recorded`]).
    pub fn var_of(&self, handle: u32) -> Option<u32> {
        self.lazy.var_of.get(handle as usize).copied().flatten()
    }

    /// The store variable of a signal of [`Snapshot::hierarchy`].
    pub fn var_of_signal(&self, signal: SignalRef) -> Option<u32> {
        self.var_of(self.lazy.map.handle(signal)?)
    }

    /// Takes in what the store has gained since this snapshot.
    pub fn update(&self) -> Result<Update> {
        let lazy = &self.lazy;
        if Ident::of(&lazy.path)? != lazy.ident {
            return Ok(Update::Replaced);
        }
        let store = Store::open(&lazy.path)?;
        let have = self.covered.segs.len();
        let nsegs = store.segments();
        if nsegs < have {
            return Ok(Update::Replaced);
        }
        // The open segment counts if it follows the last saved one (a
        // writer can have saved more since the store was opened: those
        // come with the next update)
        let tail_at = store.tail_at().filter(|&(seg, _, _)| seg == nsegs);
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
        if nsegs == have && tail == self.covered.tail.as_ref().map(|t| (t.0, t.1)) {
            let reached = reached.max(self.last_time()).max(self.covered.reached);
            if reached == self.covered.reached {
                return Ok(Update::Same);
            }
            // Only the time moved: the same segments and bytes, no replay
            let c = &self.covered;
            return Ok(Update::Grew(Snapshot {
                lazy: lazy.clone(),
                covered: Arc::new(Covered {
                    segs: c.segs.clone(),
                    tail: c.tail.clone(),
                    reached,
                }),
            }));
        }
        let mut jobs: Vec<Job> = (have..nsegs).map(|i| Job::Sealed(i, 1)).collect();
        if let Some((seg, len)) = tail {
            jobs.push(Job::Tail(seg, len));
        }
        let mut times: Vec<Arc<Vec<u64>>> = Vec::with_capacity(jobs.len());
        replay_parallel(&lazy.path, &jobs, Some(&[]), |_, ev| {
            let mut t = Vec::new();
            ev.feed(|x| t.push(x), |_, _| {});
            times.push(Arc::new(t));
            Ok(())
        })?;
        if Ident::of(&lazy.path)? != lazy.ident {
            return Ok(Update::Replaced);
        }
        let tail_times = tail.map(|_| times.pop().unwrap());
        let mut segs = self.covered.segs.clone();
        segs.extend(times);
        let mut grown = Snapshot {
            lazy: lazy.clone(),
            covered: Arc::new(Covered {
                segs,
                tail: tail.map(|(seg, len)| (seg, len, tail_times.unwrap())),
                reached: None,
            }),
        };
        // (never backwards: while a seal is in flight the new open segment
        // can be seen before the saved one, and the tail drops out)
        let reached = reached.max(grown.last_time()).max(self.covered.reached);
        Arc::get_mut(&mut grown.covered).unwrap().reached = reached;
        Ok(Update::Grew(grown))
    }

    /// The last time step covered
    fn last_time(&self) -> Option<u64> {
        let c = &self.covered;
        c.tail
            .iter()
            .map(|t| &t.2)
            .chain(c.segs.iter().rev())
            .find_map(|t| t.last().copied())
    }

    fn jobs(&self) -> Vec<Job> {
        let c = &self.covered;
        let mut jobs: Vec<Job> = (0..c.segs.len()).map(|i| Job::Sealed(i, 1)).collect();
        if let Some((seg, len, _)) = &c.tail {
            jobs.push(Job::Tail(*seg, *len));
        }
        jobs
    }

    fn job_times(&self, k: usize) -> &[u64] {
        let c = &self.covered;
        match c.segs.get(k) {
            Some(t) => t,
            None => &c.tail.as_ref().unwrap().2,
        }
    }

    /// The time table, as wellen's encoder makes it from these time steps
    pub fn time_table(&self) -> TimeTable {
        let mut table: TimeTable = Vec::new();
        for k in 0..self.jobs().len() {
            for &t in self.job_times(k) {
                if table.last().is_none_or(|&l| t > l) {
                    table.push(t);
                }
            }
        }
        table
    }

    /// The signals `ids`, over this snapshot's time table.
    pub fn load_signals(&self, ids: &[SignalRef]) -> Result<Vec<Signal>> {
        if ids.is_empty() {
            return Ok(Vec::new());
        }
        let lazy = &self.lazy;
        let h = &*lazy.hierarchy;
        let mut want = vec![false; lazy.map.max_handle as usize + 1];
        for id in ids {
            if let Some(hd) = lazy.map.handle(*id) {
                want[hd as usize] = true;
            }
        }
        let jobs = self.jobs();
        let mut enc = Encoder::new(h);
        replay_parallel(&lazy.path, &jobs, Some(&want), |k, ev| {
            let expect = self.job_times(k);
            let mut i = 0usize;
            let mut same = true;
            let e = std::cell::RefCell::new(&mut enc);
            ev.feed(
                |t| {
                    same &= expect.get(i) == Some(&t);
                    i += 1;
                    e.borrow_mut().time_change(t)
                },
                |hd, tok| {
                    if let Some(s) = lazy.map.signal(hd)
                        && h.get_signal_tpe(s).is_some()
                    {
                        e.borrow_mut().vcd_value_change(s, tok)
                    }
                },
            );
            if !same || i != expect.len() {
                return Err(Error(format!(
                    "{}: {:?} has changed since it was read",
                    lazy.path.display(),
                    jobs[k]
                )));
            }
            Ok(())
        })?;
        let (mut source, _) = enc.finish();
        Ok(source.load_signals(ids, h, true))
    }
}
