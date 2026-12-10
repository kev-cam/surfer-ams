// SPDX-License-Identifier: GPL-3.0-or-later
// SPDX-FileCopyrightText: 2026 D. Kevin Cameron
//
//! The control channel (libsvcd README, "Control channel"): pause, step,
//! run until, seal and stop a run that is writing a store on this host.
//!
//! [`control`] looks at `STORE/ctl` once, at load, and gives a [`Reach`]:
//! a [`Control`] for a run of this host, or why there is none.  A
//! `Control` is a handle on the run's page (the C controller,
//! `svcd_ctl_*`), shared by every clone and by every [`control`] of the
//! same run in this process: a reload of the store gets the same handle,
//! so a lease it holds is not dropped.  When the last clone goes, the
//! handle is closed, which lets the run go on (RUN) if the command in
//! force is this process's leased one.
//!
//! Every time on the channel is in the writer's units, `unit.0 x
//! 10^unit.1` s ([`Status::unit`]); [`Control::to_units`] and
//! [`Control::to_ticks`] convert from and to a viewer's ticks.
//!
//! A writer that can change what it records ([`Status::can_select`];
//! nvc) has [`Status::units`] variables to choose from: [`Control::select`]
//! turns them on and off, [`Control::recorded`] says what the writer
//! records now.  A variable is a store variable (see
//! [`crate::Snapshot::var_of`] for a viewer's signals): every alias of a
//! signal changes with it.  Readers show what was not recorded as the VCD
//! unknown.

use std::collections::HashMap;
use std::ffi::{CStr, CString, c_char, c_int};
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, LazyLock, Mutex, Weak};
use std::time::{Duration, Instant};

use num_bigint::BigUint;

use crate::{Error, Result, err_string};

/// The writer's time when it does not know it (`SVCD_T_UNKNOWN`)
pub const T_UNKNOWN: u64 = u64::MAX;

// Constants of include/svcd.h (the C API's own names)
/// Commands
pub const SVCD_CTL_RUN: u32 = 1;
pub const SVCD_CTL_PAUSE: u32 = 2;
pub const SVCD_CTL_STEP: u32 = 3;
pub const SVCD_CTL_UNTIL: u32 = 4;
pub const SVCD_CTL_STOP: u32 = 5;
/// Command flags
pub const SVCD_CTL_F_LEASE: u32 = 1;
pub const SVCD_CTL_F_SEAL: u32 = 2;
/// What a writer honours
pub const SVCD_CTL_CAP_PAUSE: u32 = 1;
pub const SVCD_CTL_CAP_STEP: u32 = 2;
pub const SVCD_CTL_CAP_UNTIL: u32 = 4;
pub const SVCD_CTL_CAP_SELECT: u32 = 8;
pub const SVCD_CTL_CAP_SEAL: u32 = 16;
pub const SVCD_CTL_CAP_STOP: u32 = 32;
pub const SVCD_CTL_CAP_TNEXT: u32 = 64;
/// States
pub const SVCD_CTL_RUNNING: u32 = 1;
pub const SVCD_CTL_PAUSED: u32 = 2;
pub const SVCD_CTL_CLOSED: u32 = 3;
/// Causes
pub const SVCD_CTL_C_PAUSE: u32 = 1;
pub const SVCD_CTL_C_STEPS: u32 = 2;
pub const SVCD_CTL_C_UNTIL: u32 = 3;
pub const SVCD_CTL_C_START: u32 = 4;
pub const SVCD_CTL_C_FINISHED: u32 = 5;
pub const SVCD_CTL_C_STOPPED: u32 = 6;
pub const SVCD_CTL_C_INTERRUPTED: u32 = 7;
pub const SVCD_CTL_C_FAILED: u32 = 8;
/// Status flags
pub const SVCD_CTL_SF_LOST: u32 = 1;
pub const SVCD_CTL_SF_STOPPING: u32 = 2;
/// Page flags
pub const SVCD_CTL_PF_SEAL_ON_PAUSE: u32 = 1;

// svcd_ctl_open() *why
const SVCD_CTL_OK: c_int = 0;
const SVCD_CTL_NONE: c_int = 1;
const SVCD_CTL_REMOTE: c_int = 2;
const SVCD_CTL_GONE: c_int = 3;
// svcd_ctl_wait() what
const SVCD_CTL_W_ACK: c_int = 1;
const SVCD_CTL_W_PAUSED: c_int = 2;
const SVCD_CTL_W_CLOSED: c_int = 3;
const SVCD_CTL_W_SELECTED: c_int = 4;
const SVCD_CTL_W_SEALED: c_int = 5;

// Offsets in the page (src/svcd_internal.h, svcd_ctl_page)
pub(crate) const PAGE_HEAD: usize = 4096;
pub(crate) const OFF_MAGIC: usize = 0;
pub(crate) const OFF_NONCE: usize = 16;
pub(crate) const OFF_CMD_SEQ: usize = 196;
pub(crate) const OFF_CMD: usize = 200;
pub(crate) const OFF_ST_GEN: usize = 320;
pub(crate) const MAGIC: &[u8; 8] = b"SVCDCTL1";

#[repr(C)]
struct RawCtl {
    _private: [u8; 0],
}

/// svcd_ctl_where
#[repr(C)]
struct RawWhere {
    host: [c_char; 64],
    pid: i32,
    uid: u32,
    nonce: u64,
    page: [c_char; 4096],
}

/// svcd_ctl_status
#[repr(C)]
struct RawStatus {
    state: u32,
    cause: u32,
    caps: u32,
    st_flags: u32,
    pflags: u32,
    generation: u32,
    read_only: u32,
    pending: u32,
    time_mul: u32,
    time_exp: i32,
    nunits: u32,
    sel_applied: u32,
    sel_gen: u32,
    cmd_seq: u32,
    cmd_acked: u32,
    seal_gen: u32,
    seal_acked: u32,
    t: u64,
    t_hold: u64,
    t_next: u64,
    steps_left: u64,
    until: u64,
    seq: u64,
    changed_ns: i64,
    pid: i32,
    by_pid: i32,
    by_flags: u32,
    host: [c_char; 64],
    dialect: [c_char; 16],
    sel_t: u64,
}

// The C layouts (include/svcd.h)
const _: () = assert!(std::mem::size_of::<RawWhere>() == 4176);
const _: () = assert!(std::mem::size_of::<RawStatus>() == 232);
const _: () = assert!(std::mem::offset_of!(RawStatus, t) == 72);
const _: () = assert!(std::mem::offset_of!(RawStatus, host) == 140);
const _: () = assert!(std::mem::offset_of!(RawStatus, sel_t) == 224);

unsafe extern "C" {
    fn svcd_ctl_where_of(store: *const c_char, w: *mut RawWhere) -> c_int;
    fn svcd_ctl_open(
        store: *const c_char,
        why: *mut c_int,
        err: *mut c_char,
        errlen: usize,
    ) -> *mut RawCtl;
    fn svcd_ctl_close(c: *mut RawCtl);
    fn svcd_ctl_status_get(c: *const RawCtl, st: *mut RawStatus);
    fn svcd_ctl_gen(c: *const RawCtl) -> u32;
    fn svcd_ctl_alive(c: *mut RawCtl) -> c_int;
    fn svcd_ctl_send(c: *mut RawCtl, cmd: u32, arg: u64, flags: u32, seq: *mut u32) -> c_int;
    fn svcd_ctl_seal(c: *mut RawCtl, generation: *mut u32) -> c_int;
    fn svcd_ctl_select(
        c: *mut RawCtl,
        units: *const u32,
        n: usize,
        on: c_int,
        generation: *mut u32,
    ) -> c_int;
    fn svcd_ctl_select_all(c: *mut RawCtl, on: c_int, generation: *mut u32) -> c_int;
    fn svcd_ctl_wanted(c: *const RawCtl, unit: u32) -> c_int;
    fn svcd_ctl_recorded(c: *const RawCtl, unit: u32) -> c_int;
    fn svcd_ctl_recorded_count(c: *const RawCtl) -> u32;
    fn svcd_ctl_wait(c: *mut RawCtl, what: c_int, seq: u32, timeout_ms: c_int) -> c_int;
    // shared helpers of src/svcd_ctl.c (svcd_internal.h)
    fn svcd_futex_wait(addr: *mut u32, val: u32, ms: c_int);
    #[cfg(any(test, feature = "testing"))]
    fn svcd_futex_wake(addr: *mut u32);
    #[cfg(any(test, feature = "testing"))]
    fn svcd_proc_start(pid: i32) -> u64;
    #[cfg(any(test, feature = "testing"))]
    fn svcd_ctl_page_size(nunits: u32) -> usize;
}

fn cstr_of(chars: &[c_char]) -> &[u8] {
    let bytes = unsafe { std::slice::from_raw_parts(chars.as_ptr().cast::<u8>(), chars.len()) };
    let n = bytes.iter().position(|&b| b == 0).unwrap_or(bytes.len());
    &bytes[..n]
}

fn c_path(p: &Path) -> Result<CString> {
    CString::new(p.as_os_str().as_bytes()).map_err(|_| Error("path contains a NUL byte".into()))
}

/// Where `STORE/ctl` says the run is
struct Where {
    host: String,
    pid: i32,
    nonce: u64,
    page: PathBuf,
}

fn where_of(store: &CStr) -> Option<Where> {
    let mut w: Box<RawWhere> = Box::new(unsafe { std::mem::zeroed() });
    if unsafe { svcd_ctl_where_of(store.as_ptr(), &mut *w) } != 0 {
        return None;
    }
    Some(Where {
        host: String::from_utf8_lossy(cstr_of(&w.host)).into_owned(),
        pid: w.pid,
        nonce: w.nonce,
        page: PathBuf::from(std::ffi::OsStr::from_bytes(cstr_of(&w.page))),
    })
}

/// A shared mapping of a page (its head: the futex words and the command
/// block; then the selection bitmaps), read without the C handle
pub(crate) struct PageMap {
    ptr: *mut u8,
    len: usize,
}

unsafe impl Send for PageMap {}
unsafe impl Sync for PageMap {}

impl PageMap {
    /// The page at `path` if it is one of run `nonce`
    pub(crate) fn open(path: &Path, nonce: u64, write: bool) -> Option<Self> {
        use std::os::unix::fs::OpenOptionsExt;
        use std::os::unix::io::AsRawFd;
        let f = std::fs::OpenOptions::new()
            .read(true)
            .write(write)
            .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC)
            .open(path)
            .ok()?;
        let m = f.metadata().ok()?;
        let len = usize::try_from(m.len()).ok()?;
        if !m.is_file() || len < PAGE_HEAD {
            return None;
        }
        let prot = libc::PROT_READ | if write { libc::PROT_WRITE } else { 0 };
        let p = unsafe {
            libc::mmap(
                std::ptr::null_mut(),
                len,
                prot,
                libc::MAP_SHARED,
                f.as_raw_fd(),
                0,
            )
        };
        if p == libc::MAP_FAILED {
            return None;
        }
        let map = PageMap { ptr: p.cast(), len };
        let magic = unsafe { std::slice::from_raw_parts(map.ptr.add(OFF_MAGIC), 8) };
        if magic != MAGIC || map.u64_at(OFF_NONCE).load(Ordering::Relaxed) != nonce {
            return None;
        }
        Some(map)
    }

    pub(crate) fn u32_at(&self, off: usize) -> &AtomicU32 {
        assert!(off.is_multiple_of(4) && off + 4 <= PAGE_HEAD);
        unsafe { &*self.ptr.add(off).cast::<AtomicU32>() }
    }

    pub(crate) fn u64_at(&self, off: usize) -> &AtomicU64 {
        assert!(off.is_multiple_of(8) && off + 8 <= PAGE_HEAD);
        unsafe { &*self.ptr.add(off).cast::<AtomicU64>() }
    }

    #[cfg(any(test, feature = "testing"))]
    pub(crate) fn bytes_mut(&self, off: usize, len: usize) -> *mut u8 {
        assert!(off + len <= self.len);
        unsafe { self.ptr.add(off) }
    }

    /// A byte of the page (the selection bitmaps)
    #[cfg(any(test, feature = "testing"))]
    pub(crate) fn u8_at(&self, off: usize) -> &std::sync::atomic::AtomicU8 {
        assert!(off < self.len);
        unsafe { &*self.ptr.add(off).cast::<std::sync::atomic::AtomicU8>() }
    }

    pub(crate) fn word_ptr(&self, off: usize) -> *mut u32 {
        self.u32_at(off).as_ptr()
    }
}

impl Drop for PageMap {
    fn drop(&mut self) {
        unsafe { libc::munmap(self.ptr.cast(), self.len) };
    }
}

/// What [`control`] found for a store.
#[derive(Clone, Debug)]
pub enum Reach {
    /// A run on this host that this process can reach (read-only if it
    /// is another user's: [`Status::read_only`])
    Local(Control),
    /// A run on another host: control it there (`ssh HOST svcd ...`)
    Remote { host: String, pid: i32 },
    /// The writer ended without closing the store
    Gone { pid: i32 },
    /// No control channel (finished, `SVCD_CTL=0`, deferred tracing, a
    /// writer without control, or a page that does not check out)
    None,
}

impl Reach {
    pub fn local(&self) -> Option<&Control> {
        match self {
            Reach::Local(c) => Some(c),
            _ => None,
        }
    }
}

/// The state of a run as its page says.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RunState {
    Running,
    /// Running, with a pause asked for and not taken in yet
    Pausing,
    Paused,
    /// The writer closed the store ([`Status::cause`] says how)
    Closed,
    /// The writer is gone without closing (only from [`Control::alive`])
    Gone,
}

/// Why a run is paused ([`Cause::Pause`] .. [`Cause::Start`]) or ended.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Cause {
    Pause,
    Steps,
    Until,
    Start,
    Finished,
    Stopped,
    Interrupted,
    Failed,
}

impl Cause {
    /// The cause of a page value (SVCD_CTL_C_*)
    pub fn of(c: u32) -> Option<Self> {
        Some(match c {
            SVCD_CTL_C_PAUSE => Cause::Pause,
            SVCD_CTL_C_STEPS => Cause::Steps,
            SVCD_CTL_C_UNTIL => Cause::Until,
            SVCD_CTL_C_START => Cause::Start,
            SVCD_CTL_C_FINISHED => Cause::Finished,
            SVCD_CTL_C_STOPPED => Cause::Stopped,
            SVCD_CTL_C_INTERRUPTED => Cause::Interrupted,
            SVCD_CTL_C_FAILED => Cause::Failed,
            _ => return None,
        })
    }

    /// The page value (SVCD_CTL_C_*)
    pub fn raw(self) -> u32 {
        match self {
            Cause::Pause => SVCD_CTL_C_PAUSE,
            Cause::Steps => SVCD_CTL_C_STEPS,
            Cause::Until => SVCD_CTL_C_UNTIL,
            Cause::Start => SVCD_CTL_C_START,
            Cause::Finished => SVCD_CTL_C_FINISHED,
            Cause::Stopped => SVCD_CTL_C_STOPPED,
            Cause::Interrupted => SVCD_CTL_C_INTERRUPTED,
            Cause::Failed => SVCD_CTL_C_FAILED,
        }
    }
}

/// A run's status: a copy of its page, taken without a system call.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Status {
    pub state: RunState,
    pub cause: Option<Cause>,
    /// The last completed step
    pub t: u64,
    /// The time the run is held at (`until` when the pause came from a
    /// run-until and nothing happens before `t_next`; `t` otherwise)
    pub t_hold: u64,
    /// The next event time, when the writer knows it
    pub t_next: Option<u64>,
    /// Steps still to go of a step command
    pub steps_left: Option<u64>,
    /// The target of a run-until in force
    pub until: Option<u64>,
    /// Who sent the command in force, and whether it is leased
    pub by: Option<(i32, bool)>,
    /// Resumed (or not paused) because the lease holder is gone
    pub lost: bool,
    /// A stop was taken in; the run is ending
    pub stopping: bool,
    /// Another user's run: status only
    pub read_only: bool,
    pub can_pause: bool,
    pub can_step: bool,
    pub can_until: bool,
    pub can_select: bool,
    pub can_seal: bool,
    pub can_stop: bool,
    /// The variables the writer can switch on and off (0: none); see
    /// [`Control::select`]
    pub units: u32,
    /// The step the recorded set was last changed at, if it was
    pub selected_at: Option<u64>,
    /// The selection generation in force (sel_applied): the sel_gen the
    /// writer last took in.  It moves by one per [`Control::select`] taken
    /// in on its own, by more when several are taken in at one step.
    pub selected_gen: u32,
    /// The writer's time unit: `unit.0 x 10^unit.1` s
    pub unit: (u32, i32),
    pub host: String,
    pub pid: i32,
    pub dialect: String,
    /// The status generation (st_gen): it moves at every publish
    pub generation: u32,
}

/// What [`Control::wait`] waits for
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Wait {
    /// The command `seq` was taken in
    Ack,
    /// ... and the run is paused
    Paused,
    /// The writer closed the store (`seq` unused)
    Closed,
    /// The seal `seq` was done
    Sealed,
    /// The selection `seq` (from [`Control::select`]) is in force
    Selected,
}

/// How [`Control::wait`] ended
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Waited {
    Done,
    Timeout,
    /// The run closed or the writer is gone first
    Ended,
    /// (Paused) a newer command was taken in and the run is not paused
    Superseded,
}

struct Inner {
    raw: *mut RawCtl,
    key: (PathBuf, u64),
    store: PathBuf,
    /// Our own mapping of the page (futex waits, the pending command);
    /// None if it could not be made (then waits poll)
    map: Option<PageMap>,
    alive: AtomicBool,
    unit: (u32, i32),
    /// The last command this handle sent: seq << 32 | cmd
    last_sent: AtomicU64,
}

// The C controller is thread-safe (a spin lock per handle and flock).
unsafe impl Send for Inner {}
unsafe impl Sync for Inner {}

type Registry = HashMap<(PathBuf, u64), Weak<Inner>>;
static REGISTRY: LazyLock<Mutex<Registry>> = LazyLock::new(|| Mutex::new(HashMap::new()));

fn registry() -> std::sync::MutexGuard<'static, Registry> {
    REGISTRY.lock().unwrap_or_else(|e| e.into_inner())
}

impl Drop for Inner {
    fn drop(&mut self) {
        // Close, then let go of the entry, under the registry lock: probe()
        // waits while the entry is this dead one, so a new handle on the
        // same run is only made after this close (whose RUN for our lease
        // would otherwise override a command sent through the new handle)
        let mut reg = registry();
        unsafe { svcd_ctl_close(self.raw) };
        if reg
            .get(&self.key)
            .is_some_and(|w| std::ptr::eq(w.as_ptr(), self))
        {
            reg.remove(&self.key);
        }
    }
}

/// A handle on a run's control page.  Clones share it; see the module
/// documentation for leases.
#[derive(Clone)]
pub struct Control(Arc<Inner>);

const _: fn() = || {
    fn send_sync<T: Send + Sync>() {}
    send_sync::<Control>();
};

impl std::fmt::Debug for Control {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Control")
            .field("store", &self.0.store)
            .field("page", &self.0.key.0)
            .field("nonce", &format_args!("{:016x}", self.0.key.1))
            .finish()
    }
}

/// The control channel of the run writing `store`, if any.  Looks at the
/// store's pointer and the page it names (a few system calls): call it
/// once at load, not per frame.
pub fn control(store: &Path) -> Reach {
    probe(store).0
}

/// [`control`], with the reason when there is no local control.
pub fn probe(store: &Path) -> (Reach, String) {
    let Ok(cstore) = c_path(store) else {
        return (Reach::None, "path contains a NUL byte".into());
    };
    let mut why_text = String::new();
    let mut tries = 0;
    while tries < 3 {
        let Some(w) = where_of(&cstore) else {
            return (
                Reach::None,
                "no control channel (finished, SVCD_CTL=0, SVCD_DEFER=1, or a writer without \
                 control)"
                    .into(),
            );
        };
        let key = (w.page.clone(), w.nonce);
        let mut reg = registry();
        match reg.get(&key).map(Weak::upgrade) {
            // A dead entry: the last handle is being dropped (its drop
            // removes the entry after its close).  Wait for that.
            Some(None) => {
                drop(reg);
                std::thread::yield_now();
                continue;
            }
            Some(Some(inner)) => {
                drop(reg);
                let c = Control(inner);
                return if c.alive() || c.status().state == RunState::Closed {
                    (Reach::Local(c), String::new())
                } else {
                    (Reach::Gone { pid: w.pid }, "the writer is gone".into())
                };
            }
            None => {}
        }
        let mut why: c_int = SVCD_CTL_OK;
        let mut err = [0u8; 9000];
        let raw = unsafe {
            svcd_ctl_open(
                cstore.as_ptr(),
                &mut why,
                err.as_mut_ptr().cast(),
                err.len(),
            )
        };
        if raw.is_null() {
            let msg = err_string(&err);
            return match why {
                SVCD_CTL_NONE => (Reach::None, msg),
                SVCD_CTL_REMOTE => (
                    Reach::Remote {
                        host: w.host,
                        pid: w.pid,
                    },
                    msg,
                ),
                SVCD_CTL_GONE => (Reach::Gone { pid: w.pid }, msg),
                _ => (Reach::None, msg),
            };
        }
        // The handle must be of the run the pointer named (a new run can
        // have replaced it meanwhile)
        let again = where_of(&cstore);
        if again.as_ref().map(|a| (&a.page, a.nonce)) != Some((&key.0, key.1)) {
            unsafe { svcd_ctl_close(raw) };
            why_text = "the run was replaced while it was being opened".into();
            tries += 1;
            continue;
        }
        let map = PageMap::open(&key.0, key.1, false);
        let mut st: RawStatus = unsafe { std::mem::zeroed() };
        unsafe { svcd_ctl_status_get(raw, &mut st) };
        if st.time_exp.unsigned_abs() > MAX_TIME_EXP {
            unsafe { svcd_ctl_close(raw) };
            return (
                Reach::None,
                format!("bad control page: time unit 10^{} s", st.time_exp),
            );
        }
        let inner = Arc::new(Inner {
            raw,
            key: key.clone(),
            store: store.to_path_buf(),
            map,
            alive: AtomicBool::new(true),
            unit: (st.time_mul.max(1), st.time_exp),
            last_sent: AtomicU64::new(0),
        });
        reg.insert(key, Arc::downgrade(&inner));
        drop(reg);
        return (Reach::Local(Control(inner)), String::new());
    }
    (Reach::None, why_text)
}

fn os_err(what: &str) -> Error {
    let e = std::io::Error::last_os_error();
    let why = match e.raw_os_error() {
        Some(libc::EROFS) => "the run is another user's (read-only)".to_string(),
        Some(libc::ENOTSUP) => "the writer does not support it".to_string(),
        Some(libc::EINVAL) => "bad argument".to_string(),
        _ => e.to_string(),
    };
    Error(format!("{what}: {why}"))
}

impl Control {
    /// True if `a` and `b` are handles on one page (the same `Arc`)
    pub fn ptr_eq(a: &Control, b: &Control) -> bool {
        Arc::ptr_eq(&a.0, &b.0)
    }

    /// The store this handle was opened for
    pub fn store(&self) -> &Path {
        &self.0.store
    }

    /// The run's nonce: its identity (a new run over the same store has
    /// another one)
    pub fn nonce(&self) -> u64 {
        self.0.key.1
    }

    /// The run's status.  No system call: the writer is reported
    /// [`RunState::Gone`] only once [`Control::alive`] has found it so.
    pub fn status(&self) -> Status {
        let mut st: RawStatus = unsafe { std::mem::zeroed() };
        unsafe { svcd_ctl_status_get(self.0.raw, &mut st) };
        let pending = st.cmd_seq != st.cmd_acked;
        let pausing = pending && self.pending_cmd(st.cmd_seq) == Some(SVCD_CTL_PAUSE);
        let state = match st.state {
            SVCD_CTL_CLOSED => RunState::Closed,
            _ if !self.0.alive.load(Ordering::Relaxed) => RunState::Gone,
            SVCD_CTL_PAUSED => RunState::Paused,
            _ if pausing => RunState::Pausing,
            _ => RunState::Running,
        };
        let ro = st.read_only != 0;
        let can = |cap: u32| !ro && st.caps & cap == cap;
        Status {
            state,
            cause: Cause::of(st.cause),
            t: st.t,
            t_hold: st.t_hold,
            t_next: (st.t_next != T_UNKNOWN).then_some(st.t_next),
            steps_left: (st.steps_left != 0).then_some(st.steps_left),
            until: (st.until != T_UNKNOWN).then_some(st.until),
            by: (st.by_pid != 0).then_some((st.by_pid, st.by_flags & SVCD_CTL_F_LEASE != 0)),
            lost: st.st_flags & SVCD_CTL_SF_LOST != 0,
            stopping: st.st_flags & SVCD_CTL_SF_STOPPING != 0,
            read_only: ro,
            can_pause: can(SVCD_CTL_CAP_PAUSE),
            can_step: can(SVCD_CTL_CAP_STEP),
            can_until: can(SVCD_CTL_CAP_UNTIL),
            can_select: can(SVCD_CTL_CAP_SELECT) && st.nunits > 0,
            can_seal: can(SVCD_CTL_CAP_SEAL),
            can_stop: can(SVCD_CTL_CAP_STOP),
            units: if st.caps & SVCD_CTL_CAP_SELECT != 0 {
                st.nunits
            } else {
                0
            },
            selected_at: (st.sel_t != T_UNKNOWN && st.nunits > 0).then_some(st.sel_t),
            selected_gen: st.sel_applied,
            unit: (st.time_mul, st.time_exp),
            host: String::from_utf8_lossy(cstr_of(&st.host)).into_owned(),
            pid: st.pid,
            dialect: String::from_utf8_lossy(cstr_of(&st.dialect)).into_owned(),
            generation: st.generation,
        }
    }

    /// The command waiting to be taken in (number `seq`), if known
    fn pending_cmd(&self, seq: u32) -> Option<u32> {
        if let Some(m) = &self.0.map {
            // (a racy read: good enough to label a pending command)
            let cmd = m.u32_at(OFF_CMD).load(Ordering::Relaxed);
            if m.u32_at(OFF_CMD_SEQ).load(Ordering::Acquire) == seq {
                return Some(cmd);
            }
        }
        let last = self.0.last_sent.load(Ordering::Relaxed);
        ((last >> 32) as u32 == seq).then_some(last as u32)
    }

    /// The status generation: it moves at every status publish.
    pub fn generation(&self) -> u32 {
        unsafe { svcd_ctl_gen(self.0.raw) }
    }

    /// Whether the writer is still there (one `kill` and a /proc read:
    /// rate-limit the calls).  Once it is found gone it stays gone, and
    /// [`Control::status`] says [`RunState::Gone`].
    pub fn alive(&self) -> bool {
        if !self.0.alive.load(Ordering::Relaxed) {
            return false;
        }
        let a = unsafe { svcd_ctl_alive(self.0.raw) } != 0;
        if !a {
            self.0.alive.store(false, Ordering::Relaxed);
        }
        a
    }

    fn send(&self, cmd: u32, arg: u64, flags: u32, what: &str) -> Result<u32> {
        let mut seq = 0u32;
        if unsafe { svcd_ctl_send(self.0.raw, cmd, arg, flags, &mut seq) } != 0 {
            return Err(os_err(what));
        }
        self.0
            .last_sent
            .store(u64::from(seq) << 32 | u64::from(cmd), Ordering::Relaxed);
        Ok(seq)
    }

    /// Pause at the end of the step under way.  With `lease`, the run
    /// goes on by itself when this process exits; without, it stays
    /// paused until someone resumes it (a hold).  Gives the command's
    /// number (for [`Control::wait`]).
    pub fn pause(&self, lease: bool) -> Result<u32> {
        let flags = if lease { SVCD_CTL_F_LEASE } else { 0 };
        self.send(SVCD_CTL_PAUSE, 0, flags, "pause")
    }

    /// Run on (leased).
    pub fn run(&self) -> Result<u32> {
        self.send(SVCD_CTL_RUN, 0, SVCD_CTL_F_LEASE, "run")
    }

    /// Run `n` >= 1 time steps from now, then pause (leased).
    pub fn step(&self, n: u64) -> Result<u32> {
        if n == 0 {
            return Err(Error("step: the number of steps must be at least 1".into()));
        }
        self.send(SVCD_CTL_STEP, n, SVCD_CTL_F_LEASE, "step")
    }

    /// Run until time `t` (writer units), then pause (leased).
    pub fn run_until(&self, t: u64) -> Result<u32> {
        self.send(SVCD_CTL_UNTIL, t, SVCD_CTL_F_LEASE, "run until")
    }

    /// Seal the open segment (so that readers elsewhere see it).  Gives
    /// the seal's number (for [`Wait::Sealed`]).
    pub fn seal(&self) -> Result<u32> {
        let mut g = 0u32;
        if unsafe { svcd_ctl_seal(self.0.raw, &mut g) } != 0 {
            return Err(os_err("seal"));
        }
        Ok(g)
    }

    /// End the run gracefully, as the simulator's own end would.
    pub fn stop(&self) -> Result<u32> {
        self.send(SVCD_CTL_STOP, 0, 0, "stop")
    }

    /// Record the variables `vars` (store variables, < [`Status::units`])
    /// from now on, or stop recording them (`on` false).  The writer
    /// applies it at the end of the step under way, or at once while
    /// paused.  Gives the selection's number (for [`Wait::Selected`]).
    pub fn select(&self, vars: &[u32], on: bool) -> Result<u32> {
        let mut g = 0u32;
        let rc = unsafe {
            svcd_ctl_select(
                self.0.raw,
                vars.as_ptr(),
                vars.len(),
                c_int::from(on),
                &mut g,
            )
        };
        if rc != 0 {
            return Err(os_err("select"));
        }
        Ok(g)
    }

    /// [`Control::select`] for every variable.
    pub fn select_all(&self, on: bool) -> Result<u32> {
        let mut g = 0u32;
        if unsafe { svcd_ctl_select_all(self.0.raw, c_int::from(on), &mut g) } != 0 {
            return Err(os_err("select"));
        }
        Ok(g)
    }

    /// Whether the writer records variable `var` now (None: no such
    /// variable, or a writer that cannot select).
    pub fn recorded(&self, var: u32) -> Option<bool> {
        match unsafe { svcd_ctl_recorded(self.0.raw, var) } {
            r if r < 0 => None,
            r => Some(r != 0),
        }
    }

    /// Whether controllers asked for variable `var` to be recorded (it
    /// differs from [`Control::recorded`] until the writer applies it).
    pub fn wanted(&self, var: u32) -> Option<bool> {
        match unsafe { svcd_ctl_wanted(self.0.raw, var) } {
            r if r < 0 => None,
            r => Some(r != 0),
        }
    }

    /// How many variables the writer records now (of [`Status::units`]).
    pub fn recorded_count(&self) -> u32 {
        unsafe { svcd_ctl_recorded_count(self.0.raw) }
    }

    /// Wait until the status generation differs from `generation` (true), or
    /// `timeout` (false).  A futex wait on the page: no polling.
    pub fn wait_gen(&self, generation: u32, timeout: Duration) -> bool {
        let end = Instant::now() + timeout;
        loop {
            if self.generation() != generation {
                return true;
            }
            let left = end.saturating_duration_since(Instant::now());
            if left.is_zero() {
                return false;
            }
            let ms = left.as_millis().clamp(1, 1000) as c_int;
            match &self.0.map {
                Some(m) => unsafe { svcd_futex_wait(m.word_ptr(OFF_ST_GEN), generation, ms) },
                None => std::thread::sleep(Duration::from_millis(10).min(left)),
            }
        }
    }

    /// Wait for `what` of command (or seal) `seq`, at most `timeout`
    /// (None: for ever).
    pub fn wait(&self, what: Wait, seq: u32, timeout: Option<Duration>) -> Waited {
        let w = match what {
            Wait::Ack => SVCD_CTL_W_ACK,
            Wait::Paused => SVCD_CTL_W_PAUSED,
            Wait::Closed => SVCD_CTL_W_CLOSED,
            Wait::Sealed => SVCD_CTL_W_SEALED,
            Wait::Selected => SVCD_CTL_W_SELECTED,
        };
        let ms = timeout.map_or(-1, |t| t.as_millis().min(c_int::MAX as u128) as c_int);
        match unsafe { svcd_ctl_wait(self.0.raw, w, seq, ms) } {
            0 => Waited::Done,
            1 => Waited::Timeout,
            2 => Waited::Superseded,
            _ => {
                self.alive(); // (the cached flag, for status())
                Waited::Ended
            }
        }
    }

    /// The writer's time unit, `unit.0 x 10^unit.1` s
    pub fn unit(&self) -> (u32, i32) {
        self.0.unit
    }

    /// `ticks` of `10^ts_exp` s in writer units, rounded down (None if
    /// that does not fit in 64 bits).
    pub fn to_units(&self, ticks: &BigUint, ts_exp: i32) -> Option<u64> {
        to_units(ticks, ts_exp, self.0.unit)
    }

    /// `t` writer units in ticks of `10^ts_exp` s, rounded down.
    pub fn to_ticks(&self, t: u64, ts_exp: i32) -> BigUint {
        to_ticks(t, ts_exp, self.0.unit)
    }
}

fn pow10(k: u32) -> BigUint {
    BigUint::from(10u32).pow(k)
}

/// The largest time unit exponent a page may have (|time_exp|): pages
/// beyond it are refused, so that conversions stay small
pub const MAX_TIME_EXP: u32 = 30;

/// Exponent gaps in [`to_ticks`] beyond this are clamped to it (no real
/// pair of units is so far apart; 10^k is never computed for a k from a
/// bad page or argument)
const MAX_GAP: u64 = 1000;

/// `ticks` of `10^ts_exp` s in units of `unit.0 x 10^unit.1` s, rounded
/// down; None if that does not fit in 64 bits.
pub fn to_units(ticks: &BigUint, ts_exp: i32, unit: (u32, i32)) -> Option<u64> {
    let mul = BigUint::from(unit.0.max(1));
    let k = i64::from(ts_exp) - i64::from(unit.1);
    let k_abs = k.unsigned_abs();
    let v = if k >= 0 {
        if ticks.bits() == 0 {
            return Some(0);
        }
        // ticks >= 1 and mul < 2^32: 10^29 / 2^32 is already >= 2^64
        if k_abs > 40 {
            return None;
        }
        ticks * pow10(k_abs as u32) / mul
    } else {
        // ticks < 2^bits <= 10^bits
        if k_abs > ticks.bits() {
            return Some(0);
        }
        ticks / (mul * pow10(k_abs as u32))
    };
    u64::try_from(v).ok()
}

/// `t` units of `unit.0 x 10^unit.1` s in ticks of `10^ts_exp` s, rounded
/// down.  (A gap between the exponents above 1000 is clamped to 1000.)
pub fn to_ticks(t: u64, ts_exp: i32, unit: (u32, i32)) -> BigUint {
    let v = BigUint::from(t) * BigUint::from(unit.0.max(1));
    let k = i64::from(unit.1) - i64::from(ts_exp);
    let k_abs = k.unsigned_abs();
    if k >= 0 {
        v * pow10(k_abs.min(MAX_GAP) as u32)
    } else if k_abs > v.bits() {
        // v < 2^bits <= 10^bits
        BigUint::default()
    } else {
        v / pow10(k_abs as u32)
    }
}

/// Fake control pages, for tests of controllers (Surfer's included):
/// a page of this process with a given status, named by `DIR/ctl`.
#[cfg(any(test, feature = "testing"))]
pub mod testing {
    use super::*;

    /// A page's status.  `state`: Running, Pausing (running with a
    /// PAUSE not taken in), Paused, Closed, or Gone (the pointer names a
    /// pid that does not exist).
    #[derive(Clone, Debug)]
    pub struct FakeStatus {
        pub state: RunState,
        pub cause: Option<Cause>,
        pub t: u64,
        pub t_hold: u64,
        pub t_next: Option<u64>,
        pub steps_left: Option<u64>,
        pub until: Option<u64>,
        pub by: Option<(i32, bool)>,
        pub lost: bool,
        pub stopping: bool,
        /// SVCD_CTL_CAP_*
        pub caps: u32,
        pub unit: (u32, i32),
        /// Some: a run on that host (Remote)
        pub host: Option<String>,
        /// The page names another user: a read-only handle
        pub read_only: bool,
        pub dialect: String,
        /// Variables the writer can select (adds SVCD_CTL_CAP_SELECT to
        /// the caps when > 0)
        pub units: u32,
        /// Of those, the ones not wanted and not recorded at the start
        pub unrecorded: Vec<u32>,
    }

    impl Default for FakeStatus {
        fn default() -> Self {
            Self {
                state: RunState::Running,
                cause: None,
                t: 0,
                t_hold: 0,
                t_next: None,
                steps_left: None,
                until: None,
                by: None,
                lost: false,
                stopping: false,
                caps: SVCD_CTL_CAP_PAUSE
                    | SVCD_CTL_CAP_STEP
                    | SVCD_CTL_CAP_UNTIL
                    | SVCD_CTL_CAP_SEAL
                    | SVCD_CTL_CAP_STOP
                    | SVCD_CTL_CAP_TNEXT,
                unit: (1, -15),
                host: None,
                read_only: false,
                dialect: "nvc".into(),
                units: 0,
                unrecorded: Vec::new(),
            }
        }
    }

    /// The command block of a page
    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    pub struct FakeCommand {
        /// SVCD_CTL_RUN ..
        pub cmd: u32,
        /// SVCD_CTL_F_*
        pub flags: u32,
        pub arg: u64,
        /// The sender
        pub pid: i32,
        /// cmd_seq: +1 per command
        pub seq: u32,
        pub seal_gen: u32,
    }

    /// No process has this pid (above Linux's largest pid_max, 2^22)
    pub const DEAD_PID: i32 = 0x3fff_fff0;

    const OFF_VERSION: usize = 8;
    const OFF_CAPS: usize = 12;
    const OFF_PID: usize = 24;
    const OFF_UID: usize = 28;
    const OFF_TIME_MUL: usize = 32;
    const OFF_TIME_EXP: usize = 36;
    const OFF_NUNITS: usize = 40;
    const OFF_SEL_OFF: usize = 44;
    const OFF_SEL_BYTES: usize = 48;
    const OFF_PID_START: usize = 56;
    const OFF_CREATED: usize = 64;
    const OFF_DIALECT: usize = 72;
    const OFF_HOST: usize = 128;
    const OFF_CMD_GEN: usize = 192;
    const OFF_CMD_FLAGS: usize = 204;
    const OFF_ARG: usize = 208;
    const OFF_CTL_PID: usize = 216;
    const OFF_SEL_GEN: usize = 220;
    const OFF_SEAL_GEN: usize = 232;
    const OFF_ST_SEQ: usize = 324;
    const OFF_STATE: usize = 328;
    const OFF_CAUSE: usize = 332;
    const OFF_CMD_ACKED: usize = 336;
    const OFF_SEL_APPLIED: usize = 340;
    const OFF_ST_FLAGS: usize = 348;
    const OFF_T: usize = 352;
    const OFF_T_HOLD: usize = 360;
    const OFF_T_NEXT: usize = 368;
    const OFF_STEPS_LEFT: usize = 376;
    const OFF_UNTIL: usize = 384;
    const OFF_CHANGED: usize = 400;
    const OFF_BY_PID: usize = 408;
    const OFF_BY_FLAGS: usize = 412;
    const OFF_SEL_T: usize = 416;

    /// Bytes of each selection bitmap for `units` variables
    fn sel_bytes(units: u32) -> usize {
        (units as usize).div_ceil(64) * 8
    }

    /// This host's name as the C side reads it
    pub fn hostname() -> String {
        let mut buf = [0u8; 64];
        unsafe { libc::gethostname(buf.as_mut_ptr().cast(), buf.len() - 1) };
        let n = buf.iter().position(|&b| b == 0).unwrap_or(buf.len());
        String::from_utf8_lossy(&buf[..n]).into_owned()
    }

    /// The status block of `st`: (offset, value, width in bytes)
    fn status_fields(st: &FakeStatus) -> Vec<(usize, u64, usize)> {
        let state = match st.state {
            RunState::Running | RunState::Pausing | RunState::Gone => SVCD_CTL_RUNNING,
            RunState::Paused => SVCD_CTL_PAUSED,
            RunState::Closed => SVCD_CTL_CLOSED,
        };
        let mut flags = 0;
        if st.lost {
            flags |= SVCD_CTL_SF_LOST;
        }
        if st.stopping {
            flags |= SVCD_CTL_SF_STOPPING;
        }
        let (by_pid, by_flags) = match st.by {
            Some((p, lease)) => (p, if lease { SVCD_CTL_F_LEASE } else { 0 }),
            None => (0, 0),
        };
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.as_nanos() as u64);
        vec![
            (OFF_STATE, u64::from(state), 4),
            (OFF_CAUSE, u64::from(st.cause.map_or(0, Cause::raw)), 4),
            (OFF_ST_FLAGS, u64::from(flags), 4),
            (OFF_T, st.t, 8),
            (OFF_T_HOLD, st.t_hold, 8),
            (OFF_T_NEXT, st.t_next.unwrap_or(T_UNKNOWN), 8),
            (OFF_STEPS_LEFT, st.steps_left.unwrap_or(0), 8),
            (OFF_UNTIL, st.until.unwrap_or(T_UNKNOWN), 8),
            (OFF_CHANGED, now, 8),
            (OFF_BY_PID, by_pid as u32 as u64, 4),
            (OFF_BY_FLAGS, u64::from(by_flags), 4),
        ]
    }

    /// Writes a page with status `st` as `DIR/control.fake` and the
    /// pointer `DIR/ctl` naming it (DIR: usually a copy of a store), as
    /// a writer of this process would.  Gives the page's path (for
    /// [`FakePage::open`]).
    pub fn fake_control(dir: &Path, st: &FakeStatus) -> PathBuf {
        use std::os::unix::fs::PermissionsExt;
        let dir = std::fs::canonicalize(dir).expect("fake_control: DIR");
        let page = dir.join("control.fake");
        let me = unsafe { libc::getpid() };
        let uid = unsafe { libc::geteuid() };
        let pid = if st.state == RunState::Gone {
            DEAD_PID
        } else {
            me
        };
        let host = st.host.clone().unwrap_or_else(hostname);
        let nonce = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(1, |d| d.as_nanos() as u64)
            ^ (u64::from(me as u32) << 32)
            | 1;

        let mut b = vec![0u8; unsafe { svcd_ctl_page_size(st.units) }];
        let put = |b: &mut Vec<u8>, off: usize, v: u64, w: usize| {
            b[off..off + w].copy_from_slice(&v.to_le_bytes()[..w]);
        };
        b[OFF_MAGIC..OFF_MAGIC + 8].copy_from_slice(MAGIC);
        put(&mut b, OFF_VERSION, 1, 4);
        let caps = if st.units > 0 {
            st.caps | SVCD_CTL_CAP_SELECT
        } else {
            st.caps
        };
        put(&mut b, OFF_CAPS, u64::from(caps), 4);
        let sb = sel_bytes(st.units);
        put(&mut b, OFF_NUNITS, u64::from(st.units), 4);
        put(&mut b, OFF_SEL_BYTES, sb as u64, 4);
        put(&mut b, OFF_SEL_T, T_UNKNOWN, 8);
        for u in 0..st.units {
            if !st.unrecorded.contains(&u) {
                let (i, bit) = (u as usize / 8, 1u8 << (u % 8));
                b[PAGE_HEAD + i] |= bit; // want
                b[PAGE_HEAD + sb + i] |= bit; // recorded
            }
        }
        put(&mut b, OFF_NONCE, nonce, 8);
        put(&mut b, OFF_PID, pid as u32 as u64, 4);
        put(
            &mut b,
            OFF_UID,
            u64::from(if st.read_only {
                uid.wrapping_add(1)
            } else {
                uid
            }),
            4,
        );
        put(&mut b, OFF_TIME_MUL, u64::from(st.unit.0), 4);
        put(&mut b, OFF_TIME_EXP, st.unit.1 as u32 as u64, 4);
        put(&mut b, OFF_SEL_OFF, PAGE_HEAD as u64, 4);
        let start = if pid == me {
            unsafe { svcd_proc_start(me) }
        } else {
            0
        };
        put(&mut b, OFF_PID_START, start, 8);
        put(&mut b, OFF_CREATED, 0, 8);
        let d = st.dialect.as_bytes();
        let n = d.len().min(15);
        b[OFF_DIALECT..OFF_DIALECT + n].copy_from_slice(&d[..n]);
        let h = host.as_bytes();
        let n = h.len().min(63);
        b[OFF_HOST..OFF_HOST + n].copy_from_slice(&h[..n]);
        put(&mut b, OFF_ST_GEN, 1, 4);
        for (off, v, w) in status_fields(st) {
            put(&mut b, off, v, w);
        }
        if st.state == RunState::Pausing {
            // a PAUSE (of someone else) not taken in yet
            put(&mut b, OFF_CMD_GEN, 2, 4);
            put(&mut b, OFF_CMD_SEQ, 1, 4);
            put(&mut b, OFF_CMD, u64::from(SVCD_CTL_PAUSE), 4);
            put(&mut b, OFF_CTL_PID, 1, 4);
        }

        let tmp = dir.join("control.fake.tmp");
        std::fs::write(&tmp, &b).expect("fake_control: write the page");
        std::fs::set_permissions(&tmp, std::fs::Permissions::from_mode(0o644)).unwrap();
        std::fs::rename(&tmp, &page).unwrap();
        let line = format!(
            "svcdctl1 {nonce:016x} {host} {pid} {uid} {}\n",
            page.to_str().expect("fake_control: a UTF-8 path")
        );
        let tmp = dir.join("ctl.tmp");
        std::fs::write(&tmp, line).expect("fake_control: write the pointer");
        std::fs::set_permissions(&tmp, std::fs::Permissions::from_mode(0o644)).unwrap();
        std::fs::rename(&tmp, dir.join("ctl")).unwrap();
        page
    }

    /// A fake page, mapped to play the writer: read commands, publish
    /// status.
    pub struct FakePage {
        map: PageMap,
    }

    impl FakePage {
        pub fn open(page: &Path) -> FakePage {
            let b = std::fs::read(page).expect("FakePage: read the page");
            let nonce = u64::from_le_bytes(b[OFF_NONCE..OFF_NONCE + 8].try_into().unwrap());
            FakePage {
                map: PageMap::open(page, nonce, true).expect("FakePage: map the page"),
            }
        }

        /// The command block, read as the writer reads it (seqlock)
        pub fn command(&self) -> FakeCommand {
            let m = &self.map;
            loop {
                let s1 = m.u32_at(OFF_CMD_GEN).load(Ordering::Acquire);
                let c = FakeCommand {
                    cmd: m.u32_at(OFF_CMD).load(Ordering::Relaxed),
                    flags: m.u32_at(OFF_CMD_FLAGS).load(Ordering::Relaxed),
                    arg: m.u64_at(OFF_ARG).load(Ordering::Relaxed),
                    pid: m.u32_at(OFF_CTL_PID).load(Ordering::Relaxed) as i32,
                    seq: m.u32_at(OFF_CMD_SEQ).load(Ordering::Relaxed),
                    seal_gen: m.u32_at(OFF_SEAL_GEN).load(Ordering::Relaxed),
                };
                std::sync::atomic::fence(Ordering::Acquire);
                if s1 & 1 == 0 && m.u32_at(OFF_CMD_GEN).load(Ordering::Relaxed) == s1 {
                    return c;
                }
                std::thread::yield_now();
            }
        }

        /// The status generation
        pub fn generation(&self) -> u32 {
            self.map.u32_at(OFF_ST_GEN).load(Ordering::Acquire)
        }

        /// Publish `st` as the writer does (seqlock, then st_gen and a
        /// wake).  `ack`: take in the pending command too.
        pub fn publish(&self, st: &FakeStatus, ack: bool) {
            let m = &self.map;
            let seq = m.u32_at(OFF_ST_SEQ);
            seq.fetch_add(1, Ordering::AcqRel);
            for (off, v, w) in status_fields(st) {
                if w == 4 {
                    m.u32_at(off).store(v as u32, Ordering::Relaxed);
                } else {
                    m.u64_at(off).store(v, Ordering::Relaxed);
                }
            }
            if ack {
                let s = m.u32_at(OFF_CMD_SEQ).load(Ordering::Relaxed);
                m.u32_at(OFF_CMD_ACKED).store(s, Ordering::Relaxed);
            }
            seq.fetch_add(1, Ordering::Release);
            self.bump_gen();
        }

        /// Move st_gen and wake its waiters, publishing nothing else
        pub fn bump_gen(&self) {
            self.map.u32_at(OFF_ST_GEN).fetch_add(1, Ordering::Release);
            unsafe { svcd_futex_wake(self.map.word_ptr(OFF_ST_GEN)) };
        }

        /// The selection generation (sel_gen: +1 per change of want[])
        pub fn sel_gen(&self) -> u32 {
            self.map.u32_at(OFF_SEL_GEN).load(Ordering::Acquire)
        }

        /// Whether controllers want variable `var` recorded
        pub fn wanted(&self, var: u32) -> bool {
            let (i, bit) = (PAGE_HEAD + var as usize / 8, var % 8);
            self.map.u8_at(i).load(Ordering::Relaxed) >> bit & 1 != 0
        }

        /// Apply the selection as a writer does at the end of step `t`:
        /// want[] becomes the recorded set, sel_applied the current
        /// sel_gen (and `t` sel_t if the set changed), published with a
        /// wake.
        pub fn apply_selection(&self, t: u64) {
            let m = &self.map;
            let units = m.u32_at(OFF_NUNITS).load(Ordering::Relaxed);
            let sb = m.u32_at(OFF_SEL_BYTES).load(Ordering::Relaxed) as usize;
            let (g, changed) = loop {
                let s1 = m.u32_at(OFF_CMD_GEN).load(Ordering::Acquire);
                let g = m.u32_at(OFF_SEL_GEN).load(Ordering::Relaxed);
                let want: Vec<u8> = (0..sb)
                    .map(|i| m.u8_at(PAGE_HEAD + i).load(Ordering::Relaxed))
                    .collect();
                std::sync::atomic::fence(Ordering::Acquire);
                if s1 & 1 == 0 && m.u32_at(OFF_CMD_GEN).load(Ordering::Relaxed) == s1 {
                    let mut changed = false;
                    for (i, w) in want
                        .into_iter()
                        .enumerate()
                        .take((units as usize).div_ceil(8))
                    {
                        let r = m.u8_at(PAGE_HEAD + sb + i);
                        changed |= r.swap(w, Ordering::Relaxed) != w;
                    }
                    break (g, changed);
                }
                std::thread::yield_now();
            };
            let seq = m.u32_at(OFF_ST_SEQ);
            seq.fetch_add(1, Ordering::AcqRel);
            m.u32_at(OFF_SEL_APPLIED).store(g, Ordering::Relaxed);
            // (as the writer: the time of the last change)
            if changed {
                m.u64_at(OFF_SEL_T).store(t, Ordering::Relaxed);
            }
            seq.fetch_add(1, Ordering::Release);
            self.bump_gen();
        }

        /// Write raw bytes into the page head (for odd cases)
        pub fn poke(&self, off: usize, bytes: &[u8]) {
            let p = self.map.bytes_mut(off, bytes.len());
            unsafe { std::ptr::copy_nonoverlapping(bytes.as_ptr(), p, bytes.len()) };
        }
    }
}
