//! Restoring a live session on a relaunch.
//!
//! Surfer's pauses, steps and run-untils on a live Super-VCD run are
//! leased ([`crate::svcd_live`]): when Surfer exits or dies, the run goes
//! on.  So that the user can pick up where they were, Surfer keeps a small
//! session record per store while it has a live run under control:
//!
//! - where: `$XDG_STATE_HOME/surfer/live-sessions/` (else
//!   `~/.local/state/surfer/live-sessions/`), one file per store, named by
//!   a hash of the store's canonical path;
//! - what: the store, the run (its control page nonce, writer pid and
//!   host), this Surfer (pid and /proc start time), the wall time, the
//!   control command in force from this Surfer ([`LiveIntent`]) and the
//!   view as Surfer's own state-file content;
//! - when: on every control command Surfer sends, on a status change
//!   while the command in force is Surfer's, with the view (at most once
//!   every 2 s while it changes) and on a clean exit.  Written to a
//!   temporary file and renamed, so a crash leaves the old or the new one
//!   (no fsync: a rename is enough for Surfer dying, and an fsync on the
//!   UI thread can stall frames on a network home).  A record of another
//!   Surfer still running (one controlling the run, while this one only
//!   watches it) is not overwritten by one with no command in force.
//!
//! When a store is loaded and its record is of a Surfer that is no longer
//! running, or when Surfer starts with no file and a run of the last 24 h
//! is still live on this host, Surfer offers to restore the control state
//! (pause again, or run until T again if T is still ahead), the view, both
//! or neither, as `live_session_restore` says (Ask, Always, Never).  The
//! control state is not restored over another controller's command that
//! is in force since.  Records of a Surfer on another host (a home shared
//! between hosts) are neither offered nor removed here.
use std::io::Write as _;
use std::os::unix::ffi::OsStrExt as _;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use camino::Utf8PathBuf;
use num::BigInt;
use serde::{Deserialize, Serialize};
use svcd::ctl::{Cause, Reach, RunState, Status};
use tracing::{info, warn};

use crate::SystemState;
use crate::config::AutoLoad;
use crate::dialog::LiveSessionDialog;
use crate::message::Message;
use crate::state::UserState;
use crate::svcd_live::{SvcdLive, log_command};
use crate::wave_source::LoadOptions;

/// The view is written at most this often while it changes
pub const VIEW_DEBOUNCE: Duration = Duration::from_secs(2);
/// With no file on the command line, runs written to this recently are
/// offered
const STARTUP_MAX_AGE: u64 = 24 * 3600;
/// Records older than this are removed at startup
const RECORD_MAX_AGE: u64 = 30 * 24 * 3600;
const RECORD_VERSION: u32 = 1;
const RECORD_EXT: &str = "ron";

/// The control command in force from this Surfer, as the session record
/// keeps it.  Times are in the writer's units ([`SessionRecord::unit`]).
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum LiveIntent {
    /// No command of ours is in force
    #[default]
    None,
    /// Paused by us (at `t` once the run took the pause in)
    Paused { t: Option<u64> },
    /// Running until `t` (then pausing)
    RunUntil { t: u64 },
    /// Running `n` more steps (then pausing)
    Steps { n: u64 },
    /// Running on (our Run)
    Running,
    /// Held: a pause with no lease, which outlives Surfer anyway
    Held { t: Option<u64> },
}

/// A session record (one file per store)
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct SessionRecord {
    pub version: u32,
    /// The store, canonical
    pub store: PathBuf,
    /// The run: its control page nonce, writer pid and host
    pub nonce: u64,
    pub writer_pid: i32,
    pub host: String,
    /// The Surfer that wrote it, and its /proc start time (0: unknown)
    pub pid: u32,
    pub pid_start: u64,
    /// The host that Surfer ran on (empty: this one)
    #[serde(default)]
    pub surfer_host: String,
    /// Unix time of the write, and since when `intent` has been in force
    pub wall: u64,
    pub since: u64,
    /// The writer's time unit, `unit.0 x 10^unit.1` s
    pub unit: (u32, i32),
    pub intent: LiveIntent,
    /// The run's time when written (writer units)
    pub run_t: u64,
    /// Written at a clean exit
    pub clean_exit: bool,
    /// Nothing displayed beyond the defaults (no signals, cursor or
    /// markers)
    pub view_default: bool,
    /// The view: Surfer's state-file content (RON)
    pub view: String,
    /// What each viewport showed, (left, right) in ticks: the state file
    /// has the zoom relative to the time range, which a live run extends
    #[serde(default)]
    pub visible: Vec<(BigInt, BigInt)>,
    /// The unit of `visible`: ticks of `10^view_exp` s, the view unit the
    /// store had when this was written (None: of the store's own
    /// timescale).  The view unit of a run gets finer when a segment in a
    /// finer unit arrives, so the store can have another one by the time
    /// the session is restored.
    #[serde(default)]
    pub view_exp: Option<i32>,
}

impl SessionRecord {
    /// Identifies one record (to offer it once)
    fn key(&self) -> (u32, u64, u64) {
        (self.pid, self.wall, self.nonce)
    }
}

/// What restoring the control state does
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ControlRestore {
    /// Pause again now (leased)
    Pause,
    /// Run until this time again (writer units; leased)
    RunUntil(u64),
}

/// An earlier session found, to offer
#[derive(Clone, Debug)]
pub struct Offer {
    pub record: SessionRecord,
    /// The store is not on screen yet (offered at startup)
    pub startup: bool,
    pub control: Option<ControlRestore>,
    pub view: bool,
    pub text: String,
}

/// A restore chosen before its store is on screen
#[derive(Clone, Debug)]
struct Pending {
    record: SessionRecord,
    control: bool,
    view: bool,
}

/// The view of a record, to be restored: the state-file content, what its
/// viewports showed, and the unit that is in ([`SessionRecord::view_exp`])
#[derive(Clone, Debug)]
struct PendingView {
    view: String,
    visible: Vec<(BigInt, BigInt)>,
    view_exp: Option<i32>,
}

/// The session-record bookkeeping of a [`SystemState`]
#[derive(Debug, Default)]
pub struct LiveSessionState {
    /// Where records go (None: none are kept, e.g. in tests unless set)
    pub(crate) dir: Option<PathBuf>,
    /// The config file "don't ask again" is written to (None: the
    /// choice holds for this session only)
    pub(crate) config_file: Option<PathBuf>,
    /// The command in force from us, and since when (unix time)
    pub(crate) intent: LiveIntent,
    since: u64,
    /// The status generation when we last sent a command: while it has
    /// not moved, the command is not taken in yet
    sent_gen: Option<u32>,
    /// The last look at the view, and the view last written
    last_check: Option<Instant>,
    last_view: Option<String>,
    /// An earlier session, offered (or kept for `restore_live_session`)
    pub(crate) offer: Option<Offer>,
    /// A restore chosen at startup, for when its store is loaded
    pending: Option<Pending>,
    /// A view to restore once the store's body is in
    pending_view: Option<PendingView>,
    /// The record last offered (not offered again)
    handled: Option<(u32, u64, u64)>,
    /// `forget_live_session`: nothing written until our next command
    quiet: bool,
    /// The view was restored with the control state: the pause that
    /// brings does not scroll it
    pub(crate) keep_view_on_pause: bool,
    /// The store on screen and its run (nonce), as last loaded: a reload
    /// of the same run keeps the record going
    on_screen: Option<(PathBuf, u64)>,
    /// A failed write was logged
    warned: bool,
}

impl LiveSessionState {
    /// With records in `dir` (and no config file written)
    #[must_use]
    pub fn in_dir(dir: Option<PathBuf>) -> Self {
        Self {
            dir,
            ..Default::default()
        }
    }

    /// Records in the user's state directory, "don't ask again" in the
    /// user's config file
    #[must_use]
    pub fn for_user() -> Self {
        Self {
            dir: default_dir(),
            config_file: crate::config::user_config_file(),
            ..Default::default()
        }
    }
}

/// `$XDG_STATE_HOME/surfer/live-sessions`, else
/// `~/.local/state/surfer/live-sessions`
#[must_use]
pub fn default_dir() -> Option<PathBuf> {
    let abs = |v: std::ffi::OsString| Some(PathBuf::from(v)).filter(|p| p.is_absolute());
    let base = std::env::var_os("XDG_STATE_HOME")
        .and_then(abs)
        .or_else(|| {
            std::env::var_os("HOME")
                .and_then(abs)
                .map(|h| h.join(".local/state"))
        })?;
    Some(base.join("surfer").join("live-sessions"))
}

fn now_wall() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}

/// FNV-1a: a hash that stays the same across builds
fn fnv1a(bytes: &[u8]) -> u64 {
    bytes.iter().fold(0xcbf2_9ce4_8422_2325, |h, &b| {
        (h ^ u64::from(b)).wrapping_mul(0x0100_0000_01b3)
    })
}

fn canonical(store: &Path) -> PathBuf {
    std::fs::canonicalize(store).unwrap_or_else(|_| store.to_path_buf())
}

/// The record file of `store` (canonical) in `dir`
#[must_use]
pub fn record_path(dir: &Path, store: &Path) -> PathBuf {
    dir.join(format!(
        "{:016x}.{RECORD_EXT}",
        fnv1a(store.as_os_str().as_bytes())
    ))
}

/// The record of `store` (canonical) in `dir`, if there is one of it
#[must_use]
pub fn read_record(dir: &Path, store: &Path) -> Option<SessionRecord> {
    read_record_file(&record_path(dir, store)).filter(|r| r.store == store)
}

fn read_record_file(path: &Path) -> Option<SessionRecord> {
    let text = std::fs::read_to_string(path).ok()?;
    ron::from_str::<SessionRecord>(&text)
        .ok()
        .filter(|r| r.version == RECORD_VERSION)
}

/// Writes `rec` to `dir` (crash-safe: a temporary file, renamed)
pub fn write_record(dir: &Path, rec: &SessionRecord) -> std::io::Result<()> {
    use std::os::unix::fs::{DirBuilderExt as _, OpenOptionsExt as _};
    std::fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(dir)?;
    let text = ron::ser::to_string_pretty(rec, ron::ser::PrettyConfig::default())
        .map_err(std::io::Error::other)?;
    let path = record_path(dir, &rec.store);
    let tmp = path.with_extension(format!("{RECORD_EXT}.tmp.{}", std::process::id()));
    let mut f = std::fs::OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .mode(0o600)
        .open(&tmp)?;
    f.write_all(text.as_bytes())?;
    drop(f);
    std::fs::rename(&tmp, &path).inspect_err(|_| {
        std::fs::remove_file(&tmp).ok();
    })
}

/// Removes the record of `store` (canonical) from `dir`
pub fn remove_record(dir: &Path, store: &Path) {
    let path = record_path(dir, store);
    if read_record_file(&path).is_none_or(|r| r.store == store) {
        std::fs::remove_file(path).ok();
    }
}

/// Every record in `dir`
#[must_use]
pub fn list_records(dir: &Path) -> Vec<SessionRecord> {
    let Ok(rd) = std::fs::read_dir(dir) else {
        return vec![];
    };
    rd.flatten()
        .filter(|e| e.path().extension().is_some_and(|x| x == RECORD_EXT))
        .filter_map(|e| read_record_file(&e.path()))
        .collect()
}

/// Removes records whose store is gone or that are older than 30 days,
/// and temporary files left by a crash during a write
pub fn sweep(dir: &Path, now: u64) {
    let Ok(rd) = std::fs::read_dir(dir) else {
        return;
    };
    for e in rd.flatten() {
        let path = e.path();
        let name = e.file_name();
        let name = name.to_string_lossy();
        if name.contains(&format!(".{RECORD_EXT}.tmp.")) {
            let old = e
                .metadata()
                .and_then(|m| m.modified())
                .ok()
                .and_then(|m| m.elapsed().ok())
                .is_some_and(|age| age > Duration::from_secs(3600));
            if old {
                std::fs::remove_file(&path).ok();
            }
            continue;
        }
        if path.extension().is_none_or(|x| x != RECORD_EXT) {
            continue;
        }
        // (a store on another host's disk may not be seen from here)
        if let Some(r) = read_record_file(&path)
            && ((is_local(&r) && !r.store.exists()) || now.saturating_sub(r.wall) > RECORD_MAX_AGE)
        {
            info!(
                "Live sessions: removing the record of {}",
                r.store.display()
            );
            std::fs::remove_file(&path).ok();
        }
    }
}

/// The start time of process `pid` (clock ticks after boot, from
/// /proc/PID/stat), if it can be read
#[must_use]
pub fn proc_start(pid: u32) -> Option<u64> {
    let s = std::fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
    let rest = &s[s.rfind(')')? + 1..];
    rest.split_whitespace().nth(19)?.parse().ok()
}

/// Whether the process that wrote a record (`pid`, started at `start`,
/// 0 if unknown) is still running: the pid exists and, where /proc says,
/// has that start time (pids are reused)
#[must_use]
pub fn process_running(pid: u32, start: u64) -> bool {
    let Ok(p) = i32::try_from(pid) else {
        return false;
    };
    if p <= 0 {
        return false;
    }
    let r = unsafe { libc::kill(p, 0) };
    let exists = r == 0 || std::io::Error::last_os_error().raw_os_error() == Some(libc::EPERM);
    if !exists {
        return false;
    }
    match (start, proc_start(pid)) {
        (0, _) | (_, None) => true,
        (s, Some(now)) => s == now,
    }
}

/// This host's name
#[must_use]
pub fn local_host() -> &'static str {
    static HOST: std::sync::OnceLock<String> = std::sync::OnceLock::new();
    HOST.get_or_init(|| {
        let mut buf = [0u8; 256];
        let r = unsafe { libc::gethostname(buf.as_mut_ptr().cast(), buf.len() - 1) };
        if r != 0 {
            return String::new();
        }
        let n = buf.iter().position(|&b| b == 0).unwrap_or(buf.len());
        String::from_utf8_lossy(&buf[..n]).into_owned()
    })
}

/// Whether the Surfer of `rec` ran on this host (its pid means something
/// here)
fn is_local(rec: &SessionRecord) -> bool {
    rec.surfer_host.is_empty() || rec.surfer_host == local_host()
}

/// Whether `rec` was written by this process
fn written_by_us(rec: &SessionRecord) -> bool {
    is_local(rec)
        && rec.pid == std::process::id()
        && (rec.pid_start == 0 || Some(rec.pid_start) == proc_start(rec.pid))
}

/// Whether the Surfer that wrote `rec` is gone: on this host, not this
/// process, and no longer running.  (One on another host is taken as
/// running: its pid cannot be checked from here.)
fn surfer_gone(rec: &SessionRecord) -> bool {
    is_local(rec) && !written_by_us(rec) && !process_running(rec.pid, rec.pid_start)
}

/// `t` writer units of `unit.0 x 10^unit.1` s as text in the largest unit
/// in which it is at least 1: "2.48 ms", "4.10 ms", "102 ns"
#[must_use]
pub fn format_time(t: u64, unit: (u32, i32)) -> String {
    // (in fs, or in the writer unit when that is finer)
    let v = u128::from(t) * u128::from(unit.0.max(1));
    let base = unit.1.min(-15);
    let up = (unit.1 - base).clamp(0, 30) as u32;
    let Some(v) = 10u128.checked_pow(up).and_then(|p| v.checked_mul(p)) else {
        return format!("{t} units");
    };
    if v == 0 {
        return "0 s".into();
    }
    const UNITS: [(&str, i32); 6] = [
        ("s", 0),
        ("ms", -3),
        ("µs", -6),
        ("ns", -9),
        ("ps", -12),
        ("fs", -15),
    ];
    for (name, e) in UNITS {
        if e < base {
            break;
        }
        let scale = 10u128.pow((e - base) as u32);
        if v >= scale || e == base {
            let whole = v / scale;
            let frac = v % scale;
            return if frac == 0 {
                format!("{whole} {name}")
            } else {
                format!("{:.2} {name}", v as f64 / scale as f64)
            };
        }
    }
    format!("{v} x 1e{base} s")
}

fn format_age(secs: u64) -> String {
    match secs {
        0..60 => format!("{secs} s"),
        60..3600 => format!("{} min", secs / 60),
        3600..172_800 => format!("{} h", secs / 3600),
        _ => format!("{} days", secs / 86400),
    }
}

/// The time the run has reached: the paused-at time when paused, else the
/// latest of its status (not published at every step) and what the store
/// has (the open segment's last step, else the last saved one's)
fn run_time(s: &Status, store: &Path) -> u64 {
    match s.state {
        RunState::Paused => s.t_hold,
        RunState::Closed => s.t,
        _ => {
            let stored = svcd::Store::open(store).ok().map_or(0, |st| {
                st.tail_at().map(|t| t.2).unwrap_or_else(|| {
                    st.segments()
                        .checked_sub(1)
                        .and_then(|i| st.segment_times(i))
                        .map_or(0, |t| t.1)
                })
            });
            s.t.max(stored)
        }
    }
}

/// The command in force from us, as the status says (`me`: our pid;
/// `prev`: what we knew)
fn intent_of(s: &Status, me: i32, prev: &LiveIntent) -> LiveIntent {
    match s.by {
        Some((pid, lease)) if pid == me => {
            if s.stopping {
                return LiveIntent::None;
            }
            let held_at = (s.state == RunState::Paused).then_some(s.t_hold);
            if !lease {
                return LiveIntent::Held { t: held_at };
            }
            match s.state {
                RunState::Paused => LiveIntent::Paused { t: held_at },
                RunState::Running | RunState::Pausing => {
                    if let Some(n) = s.steps_left {
                        LiveIntent::Steps { n }
                    } else if let Some(t) = s.until {
                        LiveIntent::RunUntil { t }
                    } else {
                        LiveIntent::Running
                    }
                }
                RunState::Closed | RunState::Gone => prev.clone(),
            }
        }
        // someone else's command is in force
        Some(_) => LiveIntent::None,
        None => prev.clone(),
    }
}

/// Whose command, other than ours (`me`) or the earlier Surfer's of
/// `rec`, is in force now: `Some(Some(pid))` another controller's (one
/// still there: its command did not lapse), `Some(None)` the writer's own
/// pause (at start), None nobody else's
fn others_in_force(rec: &SessionRecord, s: &Status, me: i32) -> Option<Option<i32>> {
    let earlier = i32::try_from(rec.pid).ok().filter(|_| is_local(rec));
    match s.by {
        Some((p, _)) if p == me || Some(p) == earlier => None,
        Some((p, _)) => (!s.lost).then_some(Some(p)),
        None => (s.state == RunState::Paused).then_some(None),
    }
}

/// What restoring the control state of `rec` would do now (None:
/// nothing; `me`: our pid).  A command someone else gave since (a pause,
/// hold, step, run or run-until) is left in force: commands replace one
/// another, so restoring ours would override theirs.  A pause of the
/// earlier Surfer still in place (its lease not yet seen to lapse) is
/// taken over.
fn control_restore(rec: &SessionRecord, s: &Status, now_t: u64, me: i32) -> Option<ControlRestore> {
    let live = matches!(
        s.state,
        RunState::Running | RunState::Pausing | RunState::Paused
    );
    if !live || s.read_only || s.stopping || others_in_force(rec, s, me).is_some() {
        return None;
    }
    match rec.intent {
        LiveIntent::Paused { .. } | LiveIntent::Steps { .. } => {
            s.can_pause.then_some(ControlRestore::Pause)
        }
        LiveIntent::RunUntil { t } => (s.can_until && s.state != RunState::Paused && t > now_t)
            .then_some(ControlRestore::RunUntil(t)),
        LiveIntent::Running | LiveIntent::Held { .. } | LiveIntent::None => None,
    }
}

/// The run of `rec` now, as `reach` finds it: what restoring the control
/// would do, and a sentence on it
fn assess(rec: &SessionRecord, reach: &Reach) -> (Option<ControlRestore>, String) {
    let fmt = |t| format_time(t, rec.unit);
    match reach {
        Reach::Local(c) => {
            let closed = c.status().state == RunState::Closed;
            let alive = closed || c.alive();
            let s = c.status();
            let fmt_now = |t| format_time(t, s.unit);
            if c.nonce() != rec.nonce {
                let text = if closed || !alive {
                    "The store has been written by another run since."
                } else {
                    "A different run of this store is live now."
                };
                return (None, text.into());
            }
            if !alive {
                return (
                    None,
                    format!(
                        "Its writer (pid {}) has gone since, without closing the store.",
                        s.pid
                    ),
                );
            }
            let now_t = run_time(&s, c.store());
            let me = std::process::id() as i32;
            let control = control_restore(rec, &s, now_t, me);
            let ours_left = matches!(
                rec.intent,
                LiveIntent::Paused { .. } | LiveIntent::Steps { .. } | LiveIntent::RunUntil { .. }
            );
            let text = match s.state {
                RunState::Closed => {
                    let how = match s.cause {
                        Some(Cause::Stopped) => "was stopped",
                        Some(Cause::Interrupted) => "was interrupted",
                        Some(Cause::Failed) => "failed",
                        _ => "has finished",
                    };
                    format!("The run {how} since, at {}.", fmt_now(s.t))
                }
                RunState::Paused if matches!(rec.intent, LiveIntent::Held { .. }) => {
                    format!("It is still held, at {}.", fmt_now(now_t))
                }
                RunState::Paused => format!("The run is now paused at {}.", fmt_now(now_t)),
                _ if ours_left || matches!(rec.intent, LiveIntent::Held { .. }) => {
                    format!("The run went on and is now at {}.", fmt_now(now_t))
                }
                _ => format!("The run is now at {}.", fmt_now(now_t)),
            };
            let past = match (rec.intent.clone(), control) {
                (LiveIntent::RunUntil { t }, None) if t <= now_t && s.state != RunState::Closed => {
                    format!(" It is past {}.", fmt(t))
                }
                (_, None) if ours_left && s.state != RunState::Closed => {
                    match others_in_force(rec, &s, me) {
                        Some(Some(p)) => format!(
                            " Another controller (pid {p}) has given the run a command since; \
                             it stays in force."
                        ),
                        _ => String::new(),
                    }
                }
                _ => String::new(),
            };
            // (what the run records stays with it: not part of the record)
            let n = c.recorded_count();
            let kept = if s.can_select && n < s.units && s.state != RunState::Closed {
                format!(
                    " It records {n} of {} variables; restoring leaves that as it is.",
                    s.units
                )
            } else {
                String::new()
            };
            (control, format!("{text}{past}{kept}"))
        }
        Reach::Remote { host, pid } => (
            None,
            format!("A run of this store is now on host {host} (pid {pid})."),
        ),
        Reach::Gone { pid } => (
            None,
            format!("Its writer (pid {pid}) has gone since, without closing the store."),
        ),
        Reach::None => (None, "The run is no longer live.".into()),
    }
}

/// The offer for `rec` (None if there is nothing to restore)
fn make_offer(rec: SessionRecord, reach: &Reach, startup: bool, now: u64) -> Option<Offer> {
    let (control, run_text) = assess(&rec, reach);
    let view = !rec.view_default && !rec.view.is_empty();
    if control.is_none() && !view {
        return None;
    }
    let fmt = |t| format_time(t, rec.unit);
    // (the last write: the last change before it closed)
    let age = format_age(now.saturating_sub(rec.wall));
    let this_run = if startup {
        format!("a run of {}", rec.store.display())
    } else {
        "this run".to_string()
    };
    let what = match &rec.intent {
        LiveIntent::Paused { t: Some(t) } => Some(format!("paused at {}", fmt(*t))),
        LiveIntent::Paused { t: None } => Some("pausing".into()),
        LiveIntent::RunUntil { t } => Some(format!("running until {}", fmt(*t))),
        LiveIntent::Steps { n } => Some(format!(
            "stepping ({n} step{} to go)",
            if *n == 1 { "" } else { "s" }
        )),
        LiveIntent::Running => Some("running".into()),
        LiveIntent::Held { t: Some(t) } => Some(format!("held at {}", fmt(*t))),
        LiveIntent::Held { t: None } => Some("held".into()),
        LiveIntent::None => None,
    };
    let first = match what {
        Some(w) => format!("Surfer was controlling {this_run} when it closed: {w} ({age} ago)."),
        None => format!("Surfer had {this_run} on screen when it closed ({age} ago)."),
    };
    let third = match control {
        Some(ControlRestore::Pause) => "Restoring the control pauses it again now.".to_string(),
        Some(ControlRestore::RunUntil(t)) => {
            format!("Restoring the control runs it until {} again.", fmt(t))
        }
        None => "Only the view (signals, cursor, zoom) can be restored.".to_string(),
    };
    let third = if view || control.is_none() {
        third
    } else {
        format!("{third} The view was the default one: nothing to restore there.")
    };
    Some(Offer {
        text: format!("{first} {run_text}\n{third}"),
        record: rec,
        startup,
        control,
        view,
    })
}

/// Sets `key = "value"` at the top level of the TOML config file `path`
/// (made if missing): a line already there is replaced, else one is put
/// before the first table
pub fn persist_config_value(path: &Path, key: &str, value: &str) -> std::io::Result<()> {
    // (through a link to the file it names)
    let path = &std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
    let old = match std::fs::read_to_string(path) {
        Ok(s) => s,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => String::new(),
        Err(e) => return Err(e),
    };
    let line = format!("{key} = \"{value}\"");
    let mut lines: Vec<String> = old.lines().map(str::to_string).collect();
    let first_table = lines
        .iter()
        .position(|l| l.trim_start().starts_with('['))
        .unwrap_or(lines.len());
    let is_key = |l: &str| {
        let l = l.trim_start();
        l.strip_prefix(key)
            .is_some_and(|rest| rest.trim_start().starts_with('='))
    };
    match lines[..first_table].iter().position(|l| is_key(l)) {
        Some(i) => lines[i] = line,
        None => lines.insert(first_table, line),
    }
    let mut text = lines.join("\n");
    text.push('\n');
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    let tmp = path.with_extension(format!("toml.tmp.{}", std::process::id()));
    std::fs::write(&tmp, text)?;
    std::fs::rename(&tmp, path)
}

impl SystemState {
    /// Records live sessions in `dir` (tests: a temporary directory)
    #[must_use]
    pub fn with_live_session_dir(mut self, dir: Option<PathBuf>) -> Self {
        self.live_session.dir = dir;
        self
    }

    /// The effective `live_session_restore` setting
    #[must_use]
    pub fn live_session_restore(&self) -> AutoLoad {
        self.user
            .live_session_restore
            .unwrap_or_else(|| self.user.config.live_session_restore())
    }

    /// No record is written while a choice about an earlier one is open
    /// or a restore is under way, nor after `forget_live_session`
    fn live_session_may_write(&self) -> bool {
        let ls = &self.live_session;
        ls.dir.is_some()
            && !ls.quiet
            && ls.pending.is_none()
            && ls.pending_view.is_none()
            && self.live_session_dialog.is_none()
    }

    /// Writes the session record of the live run on screen now (`view`:
    /// the encoded view if at hand).  Nothing without a run under control.
    pub(crate) fn live_session_write(&mut self, view: Option<String>, clean_exit: bool) {
        if !self.live_session_may_write() {
            return;
        }
        let Some(dir) = self.live_session.dir.clone() else {
            return;
        };
        let Some(live) = self.svcd_live.clone() else {
            return;
        };
        let Some(ctl) = live.control() else {
            return;
        };
        let s = live.status().unwrap_or_else(|| ctl.status());
        if s.read_only || matches!(s.state, RunState::Closed | RunState::Gone) {
            return;
        }
        let Some(view) = view.or_else(|| self.encode_state()) else {
            return;
        };
        let view_default = self.user.waves.as_ref().is_none_or(|w| {
            w.displayed_items.is_empty() && w.markers.is_empty() && w.cursor.is_none()
        });
        let visible = self.user.waves.as_ref().map_or_else(Vec::new, |w| {
            let range = w.time_range();
            w.viewports
                .iter()
                .map(|vp| (vp.left_edge_time(range), vp.right_edge_time(range)))
                .collect()
        });
        let view_exp = self.user.waves.as_ref().and_then(|w| w.view_exp);
        let store = canonical(live.store());
        // (a record of another Surfer still running stays, unless a
        // command of ours is in force: ours is the one in force then)
        if self.live_session.intent == LiveIntent::None
            && read_record(&dir, &store).is_some_and(|r| !written_by_us(&r) && !surfer_gone(&r))
        {
            return;
        }
        let me = std::process::id();
        let now = now_wall();
        if self.live_session.since == 0 {
            self.live_session.since = now;
        }
        let rec = SessionRecord {
            version: RECORD_VERSION,
            store,
            nonce: ctl.nonce(),
            writer_pid: s.pid,
            host: s.host.clone(),
            pid: me,
            pid_start: proc_start(me).unwrap_or(0),
            surfer_host: local_host().to_string(),
            wall: now,
            since: self.live_session.since,
            unit: s.unit,
            intent: self.live_session.intent.clone(),
            run_t: if s.state == RunState::Paused {
                s.t_hold
            } else {
                s.t
            },
            clean_exit,
            view_default,
            view: view.clone(),
            visible,
            view_exp,
        };
        match write_record(&dir, &rec) {
            Ok(()) => {
                self.live_session.last_view = Some(view);
                self.live_session.warned = false;
            }
            Err(e) if !self.live_session.warned => {
                self.live_session.warned = true;
                warn!(
                    "Cannot write the live session record in {}: {e}",
                    dir.display()
                );
            }
            Err(_) => {}
        }
    }

    /// Notes a control command we just sent: the record says so at once
    /// (the run takes it in a moment later)
    pub(crate) fn live_session_sent(&mut self, intent: LiveIntent) {
        let Some(ctl) = self.svcd_live.as_ref().and_then(|l| l.control()) else {
            return;
        };
        self.live_session.sent_gen = Some(ctl.generation());
        self.live_session.quiet = false;
        self.live_session.keep_view_on_pause = false;
        if intent != self.live_session.intent {
            self.live_session.intent = intent;
            self.live_session.since = now_wall();
        }
    }

    /// The run's status changed (or we acted): keep the record up to date
    /// while the command in force is ours
    pub(crate) fn live_session_on_status(&mut self, s: &Status) {
        let me = std::process::id() as i32;
        let ours = s.by.is_some_and(|(pid, _)| pid == me);
        let pending = self.live_session.sent_gen == Some(s.generation);
        let intent = if pending {
            self.live_session.intent.clone()
        } else {
            self.live_session.sent_gen = None;
            intent_of(s, me, &self.live_session.intent)
        };
        let changed = intent != self.live_session.intent;
        if changed {
            self.live_session.intent = intent;
            self.live_session.since = now_wall();
        }
        if ours || changed || pending {
            self.live_session_write(None, false);
        }
    }

    /// Once a frame: the view goes into the record when it has changed,
    /// at most every [`VIEW_DEBOUNCE`] (a repaint is asked for then, so
    /// the last change of a burst is written too)
    pub(crate) fn live_session_tick(&mut self, ctx: Option<&egui::Context>) {
        if !self.live_session_may_write()
            || self
                .svcd_live
                .as_ref()
                .is_none_or(|l| l.status().is_none_or(|s| s.state == RunState::Closed))
        {
            return;
        }
        let now = Instant::now();
        if let Some(last) = self.live_session.last_check {
            let since = now.duration_since(last);
            if since < VIEW_DEBOUNCE {
                if let Some(ctx) = ctx {
                    ctx.request_repaint_after(VIEW_DEBOUNCE - since);
                }
                return;
            }
        }
        self.live_session.last_check = Some(now);
        let Some(view) = self.encode_state() else {
            return;
        };
        if self.live_session.last_view.as_ref() != Some(&view) {
            self.live_session_write(Some(view), false);
        }
    }

    /// For tests: the debounce has run out
    #[cfg(test)]
    pub(crate) fn live_session_debounce_over(&mut self) {
        self.live_session.last_check = None;
    }

    /// Surfer exits cleanly: the record as of now
    pub(crate) fn live_session_on_exit(&mut self) {
        self.live_session_write(None, true);
    }

    /// At startup: old records go; with no file to load, a run of the
    /// last 24 h that is still live on this host is offered
    pub(crate) fn live_session_startup(&mut self, no_file: bool) {
        let Some(dir) = self.live_session.dir.clone() else {
            return;
        };
        let now = now_wall();
        sweep(&dir, now);
        if !no_file {
            return;
        }
        if let Some((rec, reach)) = Self::live_session_recent(&dir, now)
            && let Some(offer) = make_offer(rec, &reach, true, now)
        {
            self.live_session_offer(offer);
        }
    }

    /// The latest record of a Surfer no longer running whose run is still
    /// live on this host (written in the last 24 h), with its run
    fn live_session_recent(dir: &Path, now: u64) -> Option<(SessionRecord, Reach)> {
        let mut best: Option<(SessionRecord, Reach)> = None;
        for rec in list_records(dir) {
            if now.saturating_sub(rec.wall) > STARTUP_MAX_AGE
                || !surfer_gone(&rec)
                || !rec.store.exists()
                || best.as_ref().is_some_and(|(b, _)| b.wall >= rec.wall)
            {
                continue;
            }
            let reach = svcd::ctl::probe(&rec.store).0;
            let live = match &reach {
                Reach::Local(c) => {
                    let s = c.status();
                    c.nonce() == rec.nonce
                        && !s.read_only
                        && s.state != RunState::Closed
                        && c.alive()
                }
                _ => false,
            };
            if live {
                best = Some((rec, reach));
            }
        }
        best
    }

    /// A store is on screen with its live run `live` (loaded or loaded
    /// again): a restore chosen at startup is carried out, else an earlier
    /// session of the store is offered
    pub(crate) fn live_session_on_load(&mut self, live: &Arc<SvcdLive>) {
        let Some(dir) = self.live_session.dir.clone() else {
            return;
        };
        let store = canonical(live.store());
        let run = (store.clone(), live.control().map_or(0, |c| c.nonce()));
        if let Some(p) = self.live_session.pending.take() {
            if live.is_store(&p.record.store) {
                self.live_session_off_screen();
                self.live_session.on_screen = Some(run);
                self.live_session.offer = None;
                self.live_session_dialog = None;
                self.live_session_apply_now(&p.record, p.control, p.view);
                return;
            }
            info!(
                "Live session: another store was loaded; not restoring {}",
                p.record.store.display()
            );
        }
        if self.live_session.on_screen.as_ref() == Some(&run)
            || self
                .live_session
                .offer
                .as_ref()
                .is_some_and(|o| o.record.store == store)
        {
            return;
        }
        // (another store or run on screen: its own record, from scratch)
        self.live_session.on_screen = Some(run);
        self.live_session.quiet = false;
        self.live_session.offer = None;
        self.live_session_dialog = None;
        self.live_session.intent = LiveIntent::None;
        self.live_session.since = 0;
        self.live_session.last_view = None;
        let Some(rec) = read_record(&dir, &store) else {
            return;
        };
        if self.live_session.handled == Some(rec.key()) || !surfer_gone(&rec) {
            return;
        }
        if let Some(offer) = make_offer(rec, &live.reach(), false, now_wall()) {
            self.live_session_offer(offer);
        }
    }

    /// The store on screen is let go (another file is loaded)
    pub(crate) fn live_session_off_screen(&mut self) {
        self.live_session.on_screen = None;
        self.live_session.intent = LiveIntent::None;
        self.live_session.since = 0;
        self.live_session.last_view = None;
    }

    /// The run changed while its offer is on screen (it finished, or
    /// another controller acted): the dialog says what restoring does now
    pub(crate) fn live_session_refresh_offer(&mut self) {
        let (Some(dialog), Some(offer), Some(live)) = (
            self.live_session_dialog.as_ref(),
            self.live_session.offer.as_ref(),
            self.svcd_live.clone(),
        ) else {
            return;
        };
        if offer.startup || !live.is_store(&offer.record.store) {
            return;
        }
        let do_not_ask_again = dialog.do_not_ask_again;
        match make_offer(offer.record.clone(), &live.reach(), false, now_wall()) {
            Some(new) => {
                self.live_session_dialog = Some(LiveSessionDialog {
                    text: new.text.clone(),
                    can_control: new.control.is_some(),
                    can_view: new.view,
                    do_not_ask_again,
                });
                self.live_session.offer = Some(new);
            }
            None => {
                self.live_session_dialog = None;
                self.live_session.offer = None;
            }
        }
    }

    /// Offers `offer` as the setting says
    fn live_session_offer(&mut self, offer: Offer) {
        match self.live_session_restore() {
            AutoLoad::Never => {
                info!(
                    "Live session of {} not restored (live_session_restore = Never; \
                     restore_live_session restores it)",
                    offer.record.store.display()
                );
                self.live_session.offer = Some(offer);
            }
            AutoLoad::Always => {
                let (control, view) = (offer.control.is_some(), offer.view);
                self.live_session_apply(offer, control, view);
            }
            AutoLoad::Ask => {
                self.live_session_dialog = Some(LiveSessionDialog {
                    text: offer.text.clone(),
                    can_control: offer.control.is_some(),
                    can_view: offer.view,
                    do_not_ask_again: false,
                });
                self.live_session.offer = Some(offer);
            }
        }
    }

    /// The user's answer to the dialog
    /// "Don't ask again" is taken for "Restore both" (or the one restore
    /// offered) as Always, and for "Neither" as Never: Always restores all
    /// that applies, so a part of it ("Control only", "View only") is not
    /// remembered.
    pub(crate) fn live_session_answer(
        &mut self,
        control: bool,
        view: bool,
        do_not_ask_again: bool,
    ) {
        self.live_session_dialog = None;
        let offer = self.live_session.offer.take();
        if do_not_ask_again {
            let all = offer
                .as_ref()
                .is_none_or(|o| control == o.control.is_some() && view == o.view);
            if control || view {
                if all {
                    self.live_session_remember(AutoLoad::Always);
                } else {
                    info!(
                        "Live session: \"don't ask again\" is not taken with a part of the \
                         restore (Always restores all that applies)"
                    );
                }
            } else {
                self.live_session_remember(AutoLoad::Never);
            }
        }
        let Some(offer) = offer else {
            return;
        };
        if !control && !view {
            self.live_session.handled = Some(offer.record.key());
            if let Some(dir) = &self.live_session.dir {
                remove_record(dir, &offer.record.store);
            }
            return;
        }
        self.live_session_apply(offer, control, view);
    }

    /// `live_session_restore` is `setting` from now on (this session, and
    /// in the config file)
    fn live_session_remember(&mut self, setting: AutoLoad) {
        self.user.live_session_restore = Some(setting);
        if let Some(path) = self.live_session.config_file.clone() {
            match persist_config_value(&path, "live_session_restore", &setting.to_string()) {
                Ok(()) => info!("live_session_restore = \"{setting}\" in {}", path.display()),
                Err(e) => warn!("Cannot set live_session_restore in {}: {e}", path.display()),
            }
        }
    }

    /// Restores what was chosen of `offer`: at once if its store is on
    /// screen, else once it is loaded
    fn live_session_apply(&mut self, offer: Offer, control: bool, view: bool) {
        let control = control && offer.control.is_some();
        let view = view && offer.view;
        self.live_session.handled = Some(offer.record.key());
        if !offer.startup {
            self.live_session_apply_now(&offer.record, control, view);
            return;
        }
        let Ok(path) = Utf8PathBuf::from_path_buf(offer.record.store.clone()) else {
            warn!(
                "Live session: {} is not a UTF-8 path",
                offer.record.store.display()
            );
            return;
        };
        info!("Live session: loading {path} to restore it");
        self.live_session.pending = Some(Pending {
            record: offer.record,
            control,
            view,
        });
        self.add_batch_message(Message::LoadFile(path, LoadOptions::Clear));
    }

    /// Restores the control state and/or the view of `rec` for the store
    /// on screen; then a new record starts
    fn live_session_apply_now(&mut self, rec: &SessionRecord, control: bool, view: bool) {
        self.live_session.offer = None;
        self.live_session.intent = LiveIntent::None;
        self.live_session.since = 0;
        if let Some(dir) = &self.live_session.dir {
            remove_record(dir, &rec.store);
        }
        if view {
            self.live_session.pending_view = Some(PendingView {
                view: rec.view.clone(),
                visible: rec.visible.clone(),
                view_exp: rec.view_exp,
            });
        }
        if control {
            let sent = self.live_session_restore_control(rec);
            self.live_session.keep_view_on_pause = sent && view;
        }
        if view {
            self.live_session_body_loaded();
        } else {
            self.live_session_write(None, false);
        }
    }

    /// Pauses the run again, or runs it until T again, if that still
    /// applies to the run on screen
    fn live_session_restore_control(&mut self, rec: &SessionRecord) -> bool {
        let Some(live) = self.svcd_live.clone() else {
            return false;
        };
        let Some(ctl) = live.control() else {
            return false;
        };
        live.refresh();
        let s = ctl.status();
        if ctl.nonce() != rec.nonce {
            info!("Live session: a different run; the control state is not restored");
            return false;
        }
        let now_t = run_time(&s, live.store());
        match control_restore(rec, &s, now_t, std::process::id() as i32) {
            Some(ControlRestore::Pause) => {
                info!("Live session: pausing the run again");
                self.live_session_sent(LiveIntent::Paused { t: None });
                log_command("pause", ctl.pause(true));
            }
            Some(ControlRestore::RunUntil(t)) => {
                info!(
                    "Live session: running until {} again",
                    format_time(t, s.unit)
                );
                self.live_session_sent(LiveIntent::RunUntil { t });
                log_command("run until", ctl.run_until(t));
            }
            None => {
                info!("Live session: no control state to restore now");
                return false;
            }
        }
        self.svcd_after_command();
        true
    }

    /// The store's body is in: a view waiting to be restored is now
    pub(crate) fn live_session_body_loaded(&mut self) {
        let loaded = self
            .user
            .waves
            .as_ref()
            .is_some_and(|w| w.inner.body_loaded());
        if !loaded {
            return;
        }
        let Some(pending) = self.live_session.pending_view.take() else {
            return;
        };
        self.live_session_restore_view(&pending.view, &pending.visible, pending.view_exp);
        self.live_session.last_check = None;
        self.live_session_write(None, false);
    }

    /// Takes in `view` (state-file content) as a state file is, keeping
    /// this Surfer's config, its setting for these offers and its state
    /// file.  `visible` is in ticks of `view_exp` (see
    /// [`SessionRecord::view_exp`]), which need not be the store's now.
    fn live_session_restore_view(
        &mut self,
        view: &str,
        visible: &[(BigInt, BigInt)],
        view_exp: Option<i32>,
    ) {
        match ron::from_str::<UserState>(view) {
            Ok(mut restored) => {
                info!("Live session: restoring the view");
                std::mem::swap(&mut restored.config, &mut self.user.config);
                restored.live_session_restore = self.user.live_session_restore;
                let state_file = self.user.state_file.clone();
                self.load_state(Box::new(restored), state_file);
                let viewports = self.user.waves.as_ref().map_or(0, |w| w.viewports.len());
                let rescale = self.rescale_from(view_exp);
                for (viewport_idx, (start, end)) in visible.iter().enumerate().take(viewports) {
                    let (mut start, mut end) = (start.clone(), end.clone());
                    if let Some((from, to)) = rescale {
                        crate::wave_data::rescale_tick(&mut start, from, to);
                        crate::wave_data::rescale_tick(&mut end, from, to);
                    }
                    if start < end {
                        self.update(Message::ZoomToRange {
                            start,
                            end,
                            viewport_idx,
                        });
                    }
                }
            }
            Err(e) => warn!("Live session: the view in the record does not read: {e}"),
        }
    }

    /// `restore_live_session`: the earlier session of the store on screen
    /// (or, with none on screen, the latest live one) is restored, all
    /// that applies of it
    pub(crate) fn live_session_restore_on_demand(&mut self) {
        let offer = self.live_session.offer.take().or_else(|| {
            let dir = self.live_session.dir.clone()?;
            let now = now_wall();
            match self.svcd_live.clone() {
                Some(live) => {
                    let rec = read_record(&dir, &canonical(live.store())).filter(surfer_gone)?;
                    make_offer(rec, &live.reach(), false, now)
                }
                None if self.user.waves.is_none() => {
                    let (rec, reach) = Self::live_session_recent(&dir, now)?;
                    make_offer(rec, &reach, true, now)
                }
                None => None,
            }
        });
        self.live_session_dialog = None;
        match offer {
            Some(offer) => {
                let (control, view) = (offer.control.is_some(), offer.view);
                self.live_session_apply(offer, control, view);
            }
            None => info!("restore_live_session: no earlier live session to restore"),
        }
    }

    /// `forget_live_session`: the record of the store on screen (or of the
    /// session offered) goes, and none is written until the next control
    /// command
    pub(crate) fn live_session_forget(&mut self) {
        let offered = self.live_session.offer.take().map(|o| o.record);
        self.live_session_dialog = None;
        self.live_session.pending = None;
        self.live_session.pending_view = None;
        let Some(dir) = self.live_session.dir.clone() else {
            return;
        };
        let store = self
            .svcd_live
            .as_ref()
            .map(|l| canonical(l.store()))
            .or_else(|| offered.as_ref().map(|r| r.store.clone()));
        if let Some(rec) = &offered {
            self.live_session.handled = Some(rec.key());
        }
        if let Some(store) = store {
            info!("forget_live_session: {}", store.display());
            remove_record(&dir, &store);
            self.live_session.quiet = true;
            self.live_session.last_view = None;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn times_use_the_largest_unit_that_fits() {
        assert_eq!(format_time(2_480_000_000_000, (1, -15)), "2.48 ms");
        assert_eq!(format_time(4_100_000_000_000, (1, -15)), "4.10 ms");
        assert_eq!(format_time(102, (1, -9)), "102 ns");
        assert_eq!(format_time(1500, (1, -9)), "1.50 µs");
        assert_eq!(format_time(0, (1, -9)), "0 s");
        assert_eq!(format_time(3, (10, -12)), "30 ps");
        assert_eq!(format_time(7, (1, -18)), "7 x 1e-18 s");
    }

    #[test]
    fn ages_read_naturally() {
        assert_eq!(format_age(5), "5 s");
        assert_eq!(format_age(12 * 60 + 5), "12 min");
        assert_eq!(format_age(3 * 3600), "3 h");
        assert_eq!(format_age(5 * 86400), "5 days");
    }

    #[test]
    fn config_values_go_to_the_top_level() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("sub/config.toml");
        persist_config_value(&path, "live_session_restore", "Never").unwrap();
        assert_eq!(
            std::fs::read_to_string(&path).unwrap(),
            "live_session_restore = \"Never\"\n"
        );
        std::fs::write(
            &path,
            "theme = \"dark\"\n# live_session_restore = \"Ask\"\n[layout]\nlive_session_restore_x = 1\n",
        )
        .unwrap();
        persist_config_value(&path, "live_session_restore", "Always").unwrap();
        assert_eq!(
            std::fs::read_to_string(&path).unwrap(),
            "theme = \"dark\"\n# live_session_restore = \"Ask\"\nlive_session_restore = \"Always\"\n\
             [layout]\nlive_session_restore_x = 1\n"
        );
        persist_config_value(&path, "live_session_restore", "Never").unwrap();
        assert!(
            std::fs::read_to_string(&path)
                .unwrap()
                .contains("\nlive_session_restore = \"Never\"\n[layout]")
        );
    }

    #[test]
    fn our_own_process_is_running_and_a_dead_pid_is_not() {
        let me = std::process::id();
        let start = proc_start(me).unwrap();
        assert!(process_running(me, start));
        assert!(process_running(me, 0));
        assert!(!process_running(me, start + 1));
        assert!(!process_running(svcd::ctl::testing::DEAD_PID as u32, 0));
        assert!(!process_running(0, 0));
    }

    #[test]
    fn record_files_are_per_store_and_swept() {
        let dir = tempfile::tempdir().unwrap();
        let store = tempfile::tempdir().unwrap();
        let store = canonical(store.path());
        let mut rec = SessionRecord {
            version: RECORD_VERSION,
            store: store.clone(),
            nonce: 3,
            writer_pid: 1,
            host: "h".into(),
            pid: 1,
            pid_start: 0,
            surfer_host: String::new(),
            wall: now_wall(),
            since: now_wall(),
            unit: (1, -15),
            intent: LiveIntent::Paused { t: Some(5) },
            run_t: 5,
            clean_exit: false,
            view_default: true,
            view: String::new(),
            visible: vec![],
            view_exp: None,
        };
        write_record(dir.path(), &rec).unwrap();
        assert_eq!(read_record(dir.path(), &store).unwrap().nonce, 3);
        assert_eq!(list_records(dir.path()).len(), 1);
        // (only the record file: no temporary left)
        assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 1);
        sweep(dir.path(), now_wall());
        assert!(read_record(dir.path(), &store).is_some());
        // older than 30 days
        rec.wall = now_wall() - RECORD_MAX_AGE - 10;
        write_record(dir.path(), &rec).unwrap();
        sweep(dir.path(), now_wall());
        assert!(read_record(dir.path(), &store).is_none());
        // its store is gone
        rec.wall = now_wall();
        rec.store = store.join("gone");
        write_record(dir.path(), &rec).unwrap();
        assert_eq!(list_records(dir.path()).len(), 1);
        sweep(dir.path(), now_wall());
        assert!(list_records(dir.path()).is_empty());
    }
}
