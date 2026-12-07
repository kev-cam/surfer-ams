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

use std::ffi::{CStr, CString, c_char, c_int, c_void};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use wellen::{Encoder, Hierarchy, LoadOptions, SignalRef, SignalSource, TimeTable, WellenError};

#[repr(C)]
struct RawStore {
    _private: [u8; 0],
}

type TimeFn = extern "C" fn(*mut c_void, u64, c_int);
type ValueFn = extern "C" fn(*mut c_void, u32, *const c_char, usize);

unsafe extern "C" {
    fn svcd_store_open(dir: *const c_char, err: *mut c_char, errlen: usize) -> *mut RawStore;
    fn svcd_store_close(s: *mut RawStore);
    fn svcd_store_dialect(s: *const RawStore) -> *const c_char;
    fn svcd_store_nsegs(s: *const RawStore) -> usize;
    fn svcd_nvc_vcd_header(
        s: *mut RawStore,
        text: *mut *const c_char,
        len: *mut usize,
        max_handle: *mut u32,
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
        let (wp, wn) = match &want_bytes {
            Some(v) => (v.as_ptr(), v.len()),
            None => (std::ptr::null(), 0),
        };
        let rc = unsafe {
            svcd_nvc_replay_segments(
                self.raw,
                first,
                count,
                wp,
                wn,
                on_time,
                on_value,
                (&mut ctx as *mut Ctx).cast(),
                err.as_mut_ptr().cast(),
                err.len(),
            )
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
/// manifest.
pub fn is_store(path: impl AsRef<Path>) -> bool {
    let p = path.as_ref();
    p.is_dir() && p.join("schema").is_file() && p.join("manifest").is_file()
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
        self.bytes.extend_from_slice(&(tok.len() as u32).to_le_bytes());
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

/// The time table of a store and its signals.
///
/// The whole store is replayed into wellen's encoder, as wellen's VCD
/// reader does with a VCD body.  (wellen 0.25 does not export
/// `SignalSourceImplementation`, so a source cannot load signals on
/// demand from outside the crate.)  Segments are replayed in parallel,
/// each from the keyframe before it, and fed to the encoder in order.
/// `progress` counts segments.
pub fn read_body(
    dir: impl AsRef<Path>,
    hierarchy: &Hierarchy,
    progress: Option<Arc<std::sync::atomic::AtomicU64>>,
) -> Result<(SignalSource, TimeTable)> {
    let dir = dir.as_ref();
    let store = Store::open(dir)?;
    let (_, max_handle) = store.vcd_header()?;
    let nsegs = store.segments();
    let map = HandleMap::new(hierarchy, max_handle);
    let mut enc = Encoder::new(hierarchy);
    let mut bad = 0u64;

    // Workers replay segments in order, each from the keyframe before it,
    // at most `window` segments ahead of the encoder; this thread feeds
    // each to the encoder as soon as it is there
    let threads = std::thread::available_parallelism()
        .map(|n| n.get())
        .unwrap_or(1)
        .clamp(1, 8);
    let window = threads * 2;
    struct Shared {
        next: usize,                            // next segment to take
        fed: usize,                             // segments fed so far
        ready: Vec<Option<Result<Events>>>,     // by segment
        stop: bool,
    }
    let shared = std::sync::Mutex::new(Shared {
        next: 0,
        fed: 0,
        ready: (0..nsegs).map(|_| None).collect(),
        stop: false,
    });
    let cv = std::sync::Condvar::new();

    let fed: Result<()> = std::thread::scope(|scope| {
        for _ in 0..threads.min(nsegs) {
            scope.spawn(|| {
                loop {
                    let seg = {
                        let mut g = shared.lock().unwrap();
                        while !g.stop && g.next < nsegs && g.next >= g.fed + window {
                            g = cv.wait(g).unwrap();
                        }
                        if g.stop || g.next >= nsegs {
                            return;
                        }
                        g.next += 1;
                        g.next - 1
                    };
                    let res = (|| -> Result<Events> {
                        let st = Store::open(dir)?;
                        let ev = std::cell::RefCell::new(Events::default());
                        st.replay_segments(
                            seg,
                            1,
                            None,
                            |t| ev.borrow_mut().time(t),
                            |h, tok| ev.borrow_mut().value(h, tok),
                        )?;
                        Ok(ev.into_inner())
                    })();
                    shared.lock().unwrap().ready[seg] = Some(res);
                    cv.notify_all();
                }
            });
        }

        let result = (|| -> Result<()> {
            for seg in 0..nsegs {
                let ev = {
                    let mut g = shared.lock().unwrap();
                    while g.ready[seg].is_none() {
                        g = cv.wait(g).unwrap();
                    }
                    g.ready[seg].take().unwrap()?
                };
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
                shared.lock().unwrap().fed = seg + 1;
                cv.notify_all();
                if let Some(p) = &progress {
                    p.store(seg as u64 + 1, std::sync::atomic::Ordering::Relaxed);
                }
            }
            Ok(())
        })();
        shared.lock().unwrap().stop = true;
        cv.notify_all();
        result
    });
    fed?;
    if bad > 0 {
        return Err(Error(format!(
            "{}: {bad} values for handles that are not in the hierarchy",
            store.path().display()
        )));
    }
    Ok(enc.finish())
}
