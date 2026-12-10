//! A live run writing the Super-VCD store on screen, through its control
//! channel (libsvcd README, "Control channel"): its status for the toolbar,
//! pause, run, step, run until and stop, and (a writer that can select)
//! which variables it records.
//!
//! The handle is opened when a store is loaded and kept by [`SystemState`]
//! across reloads of the same store (the svcd crate gives a reload of the
//! same run the same [`Control`], so a lease Surfer holds is not dropped).
//! Loading another file drops it; when the last handle on a run goes, the
//! run goes on by itself if the command in force is Surfer's own leased
//! one.  Surfer's pauses, steps and run-untils are leased: a Surfer that
//! dies lets the run continue.
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, RwLock};
use std::time::{Duration, Instant};

use num::{BigInt, BigUint, ToPrimitive};
use svcd::ctl::{Cause, Control, Reach, RunState, Status};
use tracing::{info, warn};

use crate::SystemState;
use crate::message::Message;
use crate::wave_container::{ScopeRef, SimulationInfo, SimulationPhase, VariableRef};

/// How often discovery is tried again for a store whose run could not be
/// reached (a new run over the store, or a writer that had not made its
/// page yet)
const REPROBE_EVERY: Duration = Duration::from_secs(1);

/// The control channel of a store's run, if any, and its status as the UI
/// last took it in.
pub struct SvcdLive {
    store: PathBuf,
    canonical: Option<PathBuf>,
    state: RwLock<LiveState>,
    /// A watcher thread follows the control page
    pub(crate) watching: AtomicBool,
    last_probe: Mutex<Instant>,
}

struct LiveState {
    reach: Reach,
    /// Why there is no local control (from svcd::ctl::probe)
    why: String,
    /// The status as the UI last took it in ([`SvcdLive::refresh`]); per
    /// frame, only this is read
    status: Option<Status>,
    /// What the writer records, taken in with the status
    recording: Recording,
}

/// What a writer that can select records, as the UI last took it in
/// (empty: a writer that cannot, or no local control)
#[derive(Clone, Debug, Default)]
struct Recording {
    /// Per store variable: recorded now, and wanted by controllers (they
    /// differ until the writer takes a selection in)
    recorded: Vec<bool>,
    wanted: Vec<bool>,
    /// How many are recorded
    count: u32,
    /// Since when (writer units) a variable is not recorded, where this
    /// Surfer saw it change
    since: HashMap<u32, u64>,
    /// The selection generation in force and the step of the last change
    /// of the recorded set, as taken in (to tell whether the changes seen
    /// since the last take were taken in at one step)
    applied: Option<(u32, Option<u64>)>,
}

impl Recording {
    /// Takes in the recorded and wanted sets of `ctl` (whose status is
    /// `s`), after `old`
    fn take(old: &Recording, ctl: Option<&Control>, s: Option<&Status>) -> Recording {
        let (Some(ctl), Some(s)) = (ctl, s) else {
            return Recording::default();
        };
        // (another user's run: shown, not changed)
        if s.units == 0 {
            return Recording::default();
        }
        let n = s.units as usize;
        let mut rec = Recording {
            recorded: Vec::with_capacity(n),
            wanted: Vec::with_capacity(n),
            count: 0,
            since: HashMap::new(),
            applied: Some((s.selected_gen, s.selected_at)),
        };
        for u in 0..s.units {
            rec.recorded.push(ctl.recorded(u).unwrap_or(true));
            rec.wanted
                .push(ctl.wanted(u).unwrap_or(rec.recorded[u as usize]));
        }
        // A variable seen to stop stopped at the step the set last changed
        // at only if every change since the last take was taken in at that
        // step: one selection taken in, or the step of the last change is
        // the one taken in before.  The bits are read after the status, so
        // the status must not have moved meanwhile either.  Otherwise the
        // time is not known.
        let one_step = old.applied.is_some_and(|(gen0, at0)| {
            s.selected_gen.wrapping_sub(gen0) == 1 || (at0.is_some() && at0 == s.selected_at)
        }) && ctl.status().selected_gen == s.selected_gen;
        for u in 0..s.units {
            if rec.recorded[u as usize] {
                rec.count += 1;
            } else if old.recorded.get(u as usize) == Some(&true) {
                if let Some(t) = s.selected_at.filter(|_| one_step) {
                    rec.since.insert(u, t);
                }
            } else if let Some(t) = old.since.get(&u) {
                rec.since.insert(u, *t);
            }
        }
        rec
    }
}

/// Whether a store variable is recorded by the live run
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct UnitMark {
    /// Recorded now
    pub recorded: bool,
    /// Asked for by controllers (taken in at the end of the step under
    /// way, at once while paused)
    pub wanted: bool,
    /// Not recorded since this time (writer units), when known
    pub since: Option<u64>,
}

impl std::fmt::Debug for SvcdLive {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let st = self.state.read().unwrap();
        f.debug_struct("SvcdLive")
            .field("store", &self.store)
            .field("reach", &st.reach)
            .field("state", &st.status.as_ref().map(|s| s.state))
            .finish()
    }
}

impl SvcdLive {
    /// Looks for the control channel of the run writing `store` (a few
    /// system calls: at load, not per frame).
    #[must_use]
    pub fn open(store: &Path) -> Arc<Self> {
        let live = Arc::new(SvcdLive {
            store: store.to_path_buf(),
            canonical: std::fs::canonicalize(store).ok(),
            state: RwLock::new(LiveState {
                reach: Reach::None,
                why: String::new(),
                status: None,
                recording: Recording::default(),
            }),
            watching: AtomicBool::new(false),
            last_probe: Mutex::new(Instant::now()),
        });
        live.reprobe();
        live
    }

    #[must_use]
    pub fn store(&self) -> &Path {
        &self.store
    }

    /// True if `path` names this handle's store
    #[must_use]
    pub fn is_store(&self, path: &Path) -> bool {
        path == self.store
            || (self.canonical.is_some() && std::fs::canonicalize(path).ok() == self.canonical)
    }

    /// Looks again for the run writing the store.  The handle held so far
    /// is dropped only after the new one is made, so a reload of the same
    /// run keeps the same handle (and lease).
    pub fn reprobe(&self) {
        let (reach, why) = svcd::ctl::probe(&self.store);
        let status = reach.local().map(Control::status);
        let same = {
            let st = self.state.read().unwrap();
            match (&st.reach, &reach) {
                (Reach::Local(a), Reach::Local(b)) => Control::ptr_eq(a, b),
                (Reach::Remote { host: h0, pid: p0 }, Reach::Remote { host: h1, pid: p1 }) => {
                    h0 == h1 && p0 == p1
                }
                (Reach::Gone { pid: a }, Reach::Gone { pid: b }) => a == b,
                (Reach::None, Reach::None) => true,
                _ => false,
            }
        };
        // (logged when what is found changes)
        match &reach {
            _ if same => {}
            Reach::Local(c) => info!(
                "Super-VCD store {}: live run under control ({:?}, {c:?})",
                self.store.display(),
                status
                    .as_ref()
                    .map(|s| s.state)
                    .unwrap_or(RunState::Running)
            ),
            Reach::Remote { host, pid } => {
                info!(
                    "Super-VCD store {}: live run on {host} (pid {pid})",
                    self.store.display()
                );
            }
            Reach::Gone { pid } => {
                info!(
                    "Super-VCD store {}: the writer (pid {pid}) is gone",
                    self.store.display()
                );
            }
            Reach::None => {}
        }
        *self.last_probe.lock().unwrap() = Instant::now();
        let old = {
            let mut st = self.state.write().unwrap();
            // (a new run: unit numbers and times of the one before mean
            // nothing to it)
            let old = if same {
                &st.recording
            } else {
                &Recording::default()
            };
            let recording = Recording::take(old, reach.local(), status.as_ref());
            let old = std::mem::replace(&mut st.reach, reach);
            st.why = why;
            st.status = status;
            st.recording = recording;
            old
        };
        drop(old);
    }

    /// [`SvcdLive::reprobe`] if no run was found or its writer is gone (a
    /// new run may have started over the store) and the last look was long
    /// enough ago.  A run under control, or one on another host (its store
    /// is on a shared file system: no file I/O on the UI thread for it), is
    /// not looked for again.  True if it is under control now (and was
    /// not).
    pub fn reprobe_if_due(&self) -> bool {
        let retry = matches!(
            self.state.read().unwrap().reach,
            Reach::None | Reach::Gone { .. }
        );
        if !retry || self.last_probe.lock().unwrap().elapsed() < REPROBE_EVERY {
            return false;
        }
        self.reprobe();
        self.control().is_some()
    }

    /// What discovery found for the store (a clone)
    #[must_use]
    pub fn reach(&self) -> Reach {
        self.state.read().unwrap().reach.clone()
    }

    /// The control handle, if the run is one of this host
    #[must_use]
    pub fn control(&self) -> Option<Control> {
        self.state.read().unwrap().reach.local().cloned()
    }

    /// The status as last taken in
    #[must_use]
    pub fn status(&self) -> Option<Status> {
        self.state.read().unwrap().status.clone()
    }

    /// Takes in the run's status now (no system call): (before, now)
    pub fn refresh(&self) -> (Option<Status>, Option<Status>) {
        let mut st = self.state.write().unwrap();
        let now = st.reach.local().map(Control::status);
        st.recording = Recording::take(&st.recording, st.reach.local(), now.as_ref());
        let before = std::mem::replace(&mut st.status, now.clone());
        (before, now)
    }

    /// (recorded, of) variables, as last taken in, if the writer can
    /// select
    #[must_use]
    pub fn recording(&self) -> Option<(u32, u32)> {
        let st = self.state.read().unwrap();
        let r = &st.recording;
        (!r.recorded.is_empty()).then_some((r.count, r.recorded.len() as u32))
    }

    /// Whether store variable `unit` is recorded, as last taken in (None:
    /// the writer cannot select, or no such variable)
    #[must_use]
    pub fn mark(&self, unit: u32) -> Option<UnitMark> {
        let st = self.state.read().unwrap();
        let r = &st.recording;
        let i = unit as usize;
        Some(UnitMark {
            recorded: *r.recorded.get(i)?,
            wanted: *r.wanted.get(i)?,
            since: r.since.get(&unit).copied(),
        })
    }

    /// The simulation as the toolbar shows it.  `to_ticks` converts writer
    /// units to ticks of the waveform's timescale; `reached` is the time the
    /// store on screen has reached, in ticks.  None when there is no live
    /// run to show.
    #[must_use]
    pub fn info(
        &self,
        to_ticks: impl Fn(u64) -> BigUint,
        reached: Option<BigUint>,
    ) -> Option<SimulationInfo> {
        // (copied out: `to_ticks` reads the status again, and the lock is
        // not taken twice on one thread)
        let (reach, why, status, recording) = {
            let st = self.state.read().unwrap();
            let reach = match &st.reach {
                Reach::None => return None,
                Reach::Local(_) => Reach::None,
                Reach::Remote { host, pid } => Reach::Remote {
                    host: host.clone(),
                    pid: *pid,
                },
                Reach::Gone { pid } => Reach::Gone { pid: *pid },
            };
            let r = &st.recording;
            let recording = (!r.recorded.is_empty()).then_some((r.count, r.recorded.len() as u32));
            (reach, st.why.clone(), st.status.clone(), recording)
        };
        let store = self.store.display();
        let none = |phase, at, why_not: String, detail: String| SimulationInfo {
            phase,
            at,
            can_run: false,
            can_pause: false,
            can_step: false,
            can_run_until: false,
            why_not: Some(why_not.clone()),
            why_not_pause: None,
            why_not_step: None,
            why_not_until: None,
            detail,
            live: true,
            recording: None,
            can_record: false,
            why_not_record: Some(why_not.clone()),
        };
        match &reach {
            Reach::Remote { host, pid } => Some(none(
                SimulationPhase::Remote {
                    host: host.clone(),
                    pid: *pid,
                },
                reached,
                format!(
                    "The run is on host {host} (pid {pid}); control it there, e.g.\n\
                     ssh {host} svcd pause --seal {store}"
                ),
                format!("Live run on {host} (pid {pid}); {why}"),
            )),
            Reach::Gone { pid } => Some(none(
                SimulationPhase::Gone { pid: *pid },
                reached,
                format!("The writer (pid {pid}) is gone; the store was never closed"),
                why,
            )),
            // (Local: see above)
            _ => {
                let s = status.as_ref()?;
                Some(local_info(
                    s,
                    &to_ticks,
                    reached,
                    &store.to_string(),
                    recording,
                ))
            }
        }
    }
}

fn cause_text(c: Option<Cause>) -> &'static str {
    match c {
        Some(Cause::Pause) => "pause",
        Some(Cause::Steps) => "step",
        Some(Cause::Until) => "until reached",
        Some(Cause::Start) => "start",
        Some(Cause::Finished) => "finished",
        Some(Cause::Stopped) => "stopped",
        Some(Cause::Interrupted) => "interrupted",
        Some(Cause::Failed) => "failed",
        None => "",
    }
}

fn local_info(
    s: &Status,
    to_ticks: &impl Fn(u64) -> BigUint,
    reached: Option<BigUint>,
    store: &str,
    recording: Option<(u32, u32)>,
) -> SimulationInfo {
    let mut detail = format!("{} pid {} on {}", s.dialect, s.pid, s.host);
    if let Some((pid, lease)) = s.by {
        let me = std::process::id() as i32;
        let who = if pid == me {
            "this Surfer".to_string()
        } else {
            format!("pid {pid}")
        };
        detail.push_str(&format!(
            "; last command by {who}{}",
            if lease { " (resumes if it exits)" } else { "" }
        ));
    }
    if s.lost {
        detail.push_str("; the controller that paused it is gone");
    }
    let mut info = SimulationInfo {
        phase: SimulationPhase::Running,
        at: None,
        can_run: false,
        can_pause: false,
        can_step: false,
        can_run_until: false,
        why_not: None,
        why_not_pause: None,
        why_not_step: None,
        why_not_until: None,
        detail,
        live: true,
        recording,
        can_record: false,
        why_not_record: None,
    };
    let cannot = |what: &str| Some(format!("This writer ({}) cannot {what}", s.dialect));
    if recording.is_none() {
        info.why_not_record = cannot("select what it records");
    }
    if !s.can_pause {
        info.why_not_pause = cannot("pause");
    }
    if !s.can_step {
        info.why_not_step = cannot("step");
    }
    if !s.can_until {
        info.why_not_until = cannot("run until a time");
    }
    if s.read_only {
        info.phase = SimulationPhase::ReadOnly;
        info.at = reached;
        info.why_not = Some("The run is another user's: status only".into());
        info.why_not_record = info.why_not.clone();
        return info;
    }
    match s.state {
        RunState::Running => {
            info.phase = SimulationPhase::Running;
            info.at = reached;
            info.can_pause = s.can_pause && !s.stopping;
            if s.stopping {
                info.why_not = Some("The run is stopping".into());
            }
        }
        RunState::Pausing => {
            info.phase = SimulationPhase::Pausing;
            info.at = reached;
            info.why_not = Some("A pause is asked for; the run has not taken it in yet".into());
        }
        RunState::Paused => {
            info.phase = SimulationPhase::Paused(cause_text(s.cause).into());
            info.at = Some(to_ticks(s.t_hold));
            let ok = !s.stopping;
            if s.stopping {
                info.why_not = Some("The run is stopping".into());
            }
            info.can_run = ok;
            info.can_step = ok && s.can_step;
            info.can_run_until = ok && s.can_until;
            info.detail
                .push_str(&format!("; last step at {} (writer units)", s.t));
            if let Some(n) = s.t_next {
                info.detail.push_str(&format!(", next event at {n}"));
            }
        }
        RunState::Closed => {
            let how = match s.cause {
                Some(Cause::Stopped) => "Stopped",
                Some(Cause::Interrupted) => "Interrupted",
                Some(Cause::Failed) => "Failed",
                _ => "Finished",
            };
            info.phase = SimulationPhase::Finished(how.into());
            info.at = Some(to_ticks(s.t));
            info.why_not = Some("The run has ended".into());
        }
        RunState::Gone => {
            info.phase = SimulationPhase::Gone { pid: s.pid };
            info.at = reached;
            info.why_not = Some(format!(
                "The writer (pid {}) is gone; the store {store} was never closed",
                s.pid
            ));
        }
    }
    if info.recording.is_some() && info.why_not_record.is_none() {
        let live = matches!(
            info.phase,
            SimulationPhase::Running | SimulationPhase::Pausing | SimulationPhase::Paused(_)
        );
        if live && !s.stopping {
            info.can_record = true;
        } else {
            info.why_not_record = info.why_not.clone();
        }
    }
    info
}

impl SystemState {
    /// The live run of the store being loaded from `path`: the handle held
    /// so far if it is of the same store (looked at again), else a new one.
    /// Starts the watcher when the run is under control.
    pub(crate) fn svcd_live_for(&mut self, path: &Path) -> Arc<SvcdLive> {
        let live = match &self.svcd_live {
            Some(l) if l.is_store(path) => {
                l.reprobe();
                l.clone()
            }
            _ => SvcdLive::open(path),
        };
        self.svcd_live = Some(live.clone());
        self.svcd_watch(&live);
        live
    }

    /// Starts the thread that follows the control page of `live`, unless
    /// one is running or there is no control
    pub(crate) fn svcd_watch(&self, live: &Arc<SvcdLive>) {
        let ended = live.status().is_none_or(|s| s.state == RunState::Closed);
        if !ended && !live.watching.swap(true, Ordering::SeqCst) {
            crate::file_watcher::watch_svcd_control(
                Arc::downgrade(live),
                self.channels.msg_sender.clone(),
            );
        }
    }

    /// Discovery again (at most once a second) while the store on screen
    /// has no control: a run may have started over it since
    pub(crate) fn svcd_live_retry(&mut self) {
        let Some(live) = self.svcd_live.clone() else {
            return;
        };
        if live.reprobe_if_due() {
            self.svcd_watch(&live);
            self.update(Message::SimulationChanged);
        }
    }

    /// Drops the control handle (another file is loaded)
    pub(crate) fn svcd_live_drop(&mut self) {
        if self.svcd_live.take().is_some() {
            info!("Super-VCD live run: no longer on screen");
        }
        self.live_session_off_screen();
    }

    /// A run this Surfer set going (its Run, Step or Run-to-cursor is the
    /// command in force): followed as it grows whatever the autoreload
    /// setting, since the user asked for it
    pub(crate) fn svcd_we_run(&self) -> bool {
        let me = std::process::id() as i32;
        self.svcd_live
            .as_ref()
            .and_then(|l| l.status())
            .is_some_and(|s| {
                matches!(s.state, svcd::ctl::RunState::Running)
                    && s.by.is_some_and(|(pid, _)| pid == me)
            })
    }

    /// After a control command: the new status shows at once (e.g.
    /// Pausing), and the store is read again
    pub(crate) fn svcd_after_command(&mut self) {
        if self.svcd_live.is_some() {
            self.on_simulation_changed();
        }
    }

    /// The run's status changed (or Surfer acted): take in the status, read
    /// what the store has gained (whatever the autoreload setting: the
    /// user acted), extend the time range to the paused-at time, and when
    /// newly paused beyond the right edge of the primary view, scroll so
    /// that time sits at 90% of the width.
    pub(crate) fn on_simulation_changed(&mut self) {
        let Some(live) = self.svcd_live.clone() else {
            return;
        };
        let enable_time_offset = self.enable_time_offset();
        let old_max = self.user.waves.as_ref().and_then(|w| w.max_timestamp());
        let (before, now) = live.refresh();
        // (an offer on screen says what restoring does now)
        self.live_session_refresh_offer();
        let keep_view = self.live_session.keep_view_on_pause;
        let Some(status) = now.as_ref() else {
            return;
        };
        // (the session record, while the command in force is ours)
        self.live_session_on_status(status);
        self.svcd_follow_or_later();
        let Some(waves) = self.user.waves.as_mut() else {
            return;
        };
        waves.old_max_timestamp = old_max;
        waves.refresh_time_range(enable_time_offset);
        waves.update_viewports();

        let newly_paused = now.as_ref().is_some_and(|n| {
            n.state == RunState::Paused
                && before
                    .as_ref()
                    .is_none_or(|b| b.state != RunState::Paused || b.t_hold != n.t_hold)
        });
        if newly_paused && keep_view {
            // (the pause of a restored session: its view stays)
            self.live_session.keep_view_on_pause = false;
        } else if newly_paused {
            let at = waves
                .inner
                .as_waves()
                .and_then(|w| w.simulation_info())
                .and_then(|i| i.paused_at().cloned())
                .map(BigInt::from);
            if let Some(at) = at {
                let range = waves.time_range().clone();
                if let Some(vp) = waves.viewports.first_mut() {
                    let left = vp.left_edge_time(&range);
                    let right = vp.right_edge_time(&range);
                    if at > right {
                        let width = (&right - &left).to_f64().unwrap_or(0.0);
                        let center = &at - BigInt::from((width * 0.4) as i64);
                        vp.go_to_time(&center, &range);
                    }
                }
            }
        }
        self.invalidate_draw_commands();
    }

    /// Reads what the store has gained now, or, while the store on screen
    /// is still being loaded (its body is not in yet: the update would be
    /// dropped, and the body may predate the change), once it is
    /// ([`SystemState::svcd_follow_pending`])
    pub(crate) fn svcd_follow_or_later(&mut self) {
        let loading = self
            .user
            .waves
            .as_ref()
            .is_none_or(|w| !w.inner.body_loaded());
        if loading {
            self.svcd_follow_pending = true;
        } else {
            self.svcd_follow();
        }
    }

    /// The store on screen has its body (a load is done): the follow put
    /// off meanwhile, if any
    pub(crate) fn svcd_follow_if_pending(&mut self) {
        if std::mem::take(&mut self.svcd_follow_pending) {
            self.svcd_follow();
        }
    }

    /// Run until the cursor (if it is after the paused-at time)
    pub(crate) fn run_simulation_to_cursor(&mut self) {
        let Some(waves) = self.user.waves.as_ref() else {
            return;
        };
        let Some(info) = waves.inner.as_waves().and_then(|w| w.simulation_info()) else {
            return;
        };
        let cursor = waves.cursor.as_ref().and_then(BigInt::to_biguint);
        match (cursor, info.paused_at()) {
            (Some(c), Some(at)) if &c > at => {
                let mut until = None;
                if let Some(w) = waves.inner.as_waves() {
                    w.run_simulation_until(&c);
                    until = w.svcd_units_of(&c);
                }
                if let Some(t) = until {
                    self.live_session_sent(crate::live_session::LiveIntent::RunUntil { t });
                }
                self.svcd_after_command();
            }
            (None, _) => info!("Run to cursor: set the cursor first"),
            (Some(_), None) => info!("Run to cursor: the simulation is not paused"),
            (Some(c), Some(at)) => {
                info!("Run to cursor: the cursor ({c}) is not after the paused-at time ({at})");
            }
        }
    }
}

/// What the item list's menu offers to a variable's recording: for the
/// variables it acts on (the selection, if the clicked one is in it),
/// Stop recording if any of them is recorded (or asked to be), Record if
/// any is not.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RecordingMenu {
    pub variables: Vec<VariableRef>,
    pub offer_stop: bool,
    pub offer_record: bool,
}

/// What a scope's menu offers for recording: per entry (non-recursive,
/// then recursive if the scope has scopes under it), Stop recording if
/// any of its variables is recorded (or asked to be), Record if any is
/// not.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ScopeRecordingMenu {
    /// (recursive, offer_stop, offer_record)
    pub entries: Vec<(bool, bool, bool)>,
}

impl SystemState {
    /// Records the variables `vars` from now on, or stops recording them
    /// (`on` false): a selection sent to the live run (the store variables
    /// behind them, aliases too).  The writer takes it in at the end of
    /// the step under way, or at once while paused; the view follows.
    pub(crate) fn set_recording(&mut self, vars: &[VariableRef], on: bool) {
        let what = if on { "record" } else { "stop recording" };
        let Some(w) = self.user.waves.as_ref().and_then(|w| w.inner.as_waves()) else {
            return;
        };
        match w.simulation_info() {
            Some(i) if i.can_record => {}
            Some(i) => {
                let why = i.why_not_record.unwrap_or_default();
                warn!("Simulation {what}: {why}");
                return;
            }
            None => {
                warn!("Simulation {what}: no live run under control");
                return;
            }
        }
        let units = w.svcd_units_of_vars(vars);
        if units.is_empty() {
            warn!(
                "Simulation {what}: the run does not record any of these variables \
                 (only those declared when it started can be selected)"
            );
            return;
        }
        w.svcd_select(&units, on);
        self.svcd_after_command();
    }

    /// The variables of `scope` (and of the scopes under it if
    /// `recursive`)
    pub(crate) fn variables_of_scope(&self, scope: &ScopeRef, recursive: bool) -> Vec<VariableRef> {
        let Some(w) = self.user.waves.as_ref().and_then(|w| w.inner.as_waves()) else {
            return vec![];
        };
        let mut vars = vec![];
        let mut todo = vec![scope.clone()];
        while let Some(s) = todo.pop() {
            vars.extend(w.variables_in_scope(&s));
            if recursive {
                todo.extend(w.child_scopes(&s).unwrap_or_default());
            }
        }
        vars
    }

    /// What the menu of `scope` offers for recording (None: nothing; no
    /// run that can select, or no variable of the scope it can)
    #[must_use]
    pub(crate) fn scope_recording_menu(&self, scope: &ScopeRef) -> Option<ScopeRecordingMenu> {
        if !self.can_record() {
            return None;
        }
        let w = self.user.waves.as_ref()?.inner.as_waves()?;
        let has_under = w.child_scopes(scope).is_ok_and(|c| !c.is_empty());
        let entries: Vec<_> = [false, true]
            .into_iter()
            .filter(|&recursive| !recursive || has_under)
            .filter_map(|recursive| {
                let marks: Vec<_> = self
                    .variables_of_scope(scope, recursive)
                    .iter()
                    .filter_map(|v| w.recording_mark(v))
                    .collect();
                (!marks.is_empty()).then(|| {
                    (
                        recursive,
                        marks.iter().any(|m| m.wanted),
                        marks.iter().any(|m| !m.wanted),
                    )
                })
            })
            .collect();
        (!entries.is_empty()).then_some(ScopeRecordingMenu { entries })
    }

    /// Whether the variables of a live run can be recorded or not from
    /// here (a local run of this user whose writer can select)
    #[must_use]
    pub(crate) fn can_record(&self) -> bool {
        self.user
            .waves
            .as_ref()
            .and_then(|w| w.inner.simulation_info())
            .is_some_and(|i| i.can_record)
    }

    /// What the item list's menu of the item at `vidx` offers for
    /// recording (None: nothing; not a variable, or no run that can
    /// select)
    #[must_use]
    pub(crate) fn recording_menu(
        &self,
        vidx: crate::displayed_item_tree::VisibleItemIndex,
    ) -> Option<RecordingMenu> {
        if !self.can_record() {
            return None;
        }
        let waves = self.user.waves.as_ref()?;
        let w = waves.inner.as_waves()?;
        let clicked = waves.items_tree.get_visible(vidx)?.item_ref;
        let var_of = |r: &crate::displayed_item::DisplayedItemRef| match waves
            .displayed_items
            .get(r)
        {
            Some(crate::displayed_item::DisplayedItem::Variable(v)) => Some(v.variable_ref.clone()),
            _ => None,
        };
        var_of(&clicked)?;
        let selected: Vec<_> = waves
            .items_tree
            .iter_visible_selected()
            .map(|n| n.item_ref)
            .collect();
        let variables: Vec<VariableRef> = if selected.contains(&clicked) {
            selected.iter().filter_map(var_of).collect()
        } else {
            var_of(&clicked).into_iter().collect()
        };
        let marks: Vec<_> = variables
            .iter()
            .filter_map(|v| w.recording_mark(v))
            .collect();
        if marks.is_empty() {
            return None;
        }
        Some(RecordingMenu {
            offer_stop: marks.iter().any(|m| m.wanted),
            offer_record: marks.iter().any(|m| !m.wanted),
            variables,
        })
    }
}

/// Logs (and swallows) the error of a control command
pub(crate) fn log_command(what: &str, r: svcd::Result<u32>) {
    if let Err(e) = r {
        warn!("Simulation {what}: {e}");
    }
}
