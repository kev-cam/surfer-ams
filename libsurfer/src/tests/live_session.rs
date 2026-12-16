//! Restoring a live session on a relaunch: session records of a live run
//! under control (svcd::testing fake pages next to a copy of
//! examples/svcd/types.svcd, unit 1 fs, 0 .. 200 ns), offered to a later
//! Surfer.  Each test keeps its records in a directory of its own.
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use camino::Utf8PathBuf;
use num::BigInt;
use project_root::get_project_root;
use svcd::ctl::testing::{DEAD_PID, FakePage, FakeStatus, fake_control, hostname};
use svcd::ctl::{Cause, RunState, SVCD_CTL_F_LEASE, SVCD_CTL_PAUSE, SVCD_CTL_RUN, SVCD_CTL_UNTIL};
use test_log::test;

use crate::config::AutoLoad;
use crate::dialog::LiveSessionDialog;
use crate::fzcmd::parse_command;
use crate::live_session::{LiveIntent, SessionRecord, read_record, record_path, write_record};
use crate::wave_container::{ScopeRef, ScopeRefExt};
use crate::{Message, StartupParams, SystemState, WaveSource, command_parser::get_parser};

const NS: u64 = 1_000_000; // fs

struct Fixture {
    _dir: tempfile::TempDir,
    store: PathBuf,
    page: PathBuf,
    /// The records
    sessions: PathBuf,
}

impl Fixture {
    fn canonical(&self) -> PathBuf {
        std::fs::canonicalize(&self.store).unwrap()
    }

    fn record(&self) -> Option<SessionRecord> {
        read_record(&self.sessions, &self.canonical())
    }

    /// Changes the record as `f` says (e.g. the Surfer that wrote it is
    /// gone)
    fn edit_record(&self, f: impl FnOnce(&mut SessionRecord)) {
        let mut r = self.record().expect("a record");
        f(&mut r);
        write_record(&self.sessions, &r).unwrap();
    }

    fn page(&self) -> FakePage {
        FakePage::open(&self.page)
    }
}

fn fixture(st: &FakeStatus) -> Fixture {
    let dir = tempfile::tempdir().unwrap();
    let store = dir.path().join("live.svcd");
    std::fs::create_dir(&store).unwrap();
    let example = get_project_root().unwrap().join("examples/svcd/types.svcd");
    for e in std::fs::read_dir(example).unwrap() {
        let e = e.unwrap();
        std::fs::copy(e.path(), store.join(e.file_name())).unwrap();
    }
    let page = fake_control(&store, st);
    let sessions = dir.path().join("state/surfer/live-sessions");
    Fixture {
        _dir: dir,
        store,
        page,
        sessions,
    }
}

fn paused(t: u64, cause: Cause, by: Option<(i32, bool)>) -> FakeStatus {
    FakeStatus {
        state: RunState::Paused,
        cause: Some(cause),
        t,
        t_hold: t,
        by,
        ..Default::default()
    }
}

fn me() -> i32 {
    std::process::id() as i32
}

/// The run after the Surfer that paused it died: running on, at `t`
fn resumed(t: u64) -> FakeStatus {
    FakeStatus {
        state: RunState::Running,
        t,
        by: Some((DEAD_PID, true)),
        lost: true,
        ..Default::default()
    }
}

fn runtime() -> tokio::runtime::EnterGuard<'static> {
    let runtime = Box::leak(Box::new(
        tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap(),
    ));
    let handle: &'static tokio::runtime::Runtime = runtime;
    std::thread::spawn(move || {
        handle.block_on(async {
            loop {
                tokio::time::sleep(tokio::time::Duration::from_secs(3600)).await;
            }
        });
    });
    handle.enter()
}

fn wait_loaded(state: &mut SystemState) {
    let start = Instant::now();
    while !(state.waves_fully_loaded() && state.batch_commands_completed()) {
        state.handle_async_messages();
        state.handle_batch_commands();
        assert!(start.elapsed() < Duration::from_secs(10), "load timed out");
        std::thread::sleep(Duration::from_millis(1));
    }
}

/// A Surfer keeping its records in `sessions`, with `setting` for
/// live_session_restore, started on `file` (None: no file)
fn surfer(sessions: &Path, setting: Option<AutoLoad>, file: Option<&Path>) -> SystemState {
    let mut state = SystemState::new_default_config()
        .unwrap()
        .with_live_session_dir(Some(sessions.to_path_buf()));
    state.user.live_session_restore = setting;
    let mut state = state.with_params(StartupParams {
        waves: file.map(|f| WaveSource::File(Utf8PathBuf::from_path_buf(f.to_path_buf()).unwrap())),
        ..Default::default()
    });
    if file.is_some() {
        wait_loaded(&mut state);
    }
    state
}

/// The signals of scope t1 on screen, the cursor at 120 ns, zoomed to
/// 40 .. 160 ns
fn some_view(state: &mut SystemState) {
    state.update(Message::CloseOpenSiblingStateFileDialog {
        load_state: false,
        do_not_show_again: true,
    });
    state.update(Message::AddScope(ScopeRef::from_strs(&["t1"]), true));
    state.update(Message::CursorSet(BigInt::from(120 * NS)));
    wait_loaded(state);
    state.update(Message::ZoomToRange {
        start: BigInt::from(40 * NS),
        end: BigInt::from(160 * NS),
        viewport_idx: 0,
    });
}

/// What is on screen: the number of items, the cursor, and the primary
/// viewport's edges (in ns)
type Shown = (usize, Option<BigInt>, (i64, i64));

fn shown(state: &SystemState) -> Shown {
    let w = state.user.waves.as_ref().unwrap();
    let range = w.time_range();
    let vp = w.viewports[0];
    let ns = |t: BigInt| {
        use num::ToPrimitive;
        (t.to_f64().unwrap() / NS as f64).round() as i64
    };
    (
        w.displayed_items.len(),
        w.cursor.clone(),
        (ns(vp.left_edge_time(range)), ns(vp.right_edge_time(range))),
    )
}

/// An earlier Surfer had the run under control (paused it at 120 ns,
/// with a view) and died; the run went on to 150 ns.  Gives what it had
/// on screen.
fn earlier_surfer_paused(f: &Fixture) -> Shown {
    let mut a = surfer(&f.sessions, None, Some(&f.store));
    some_view(&mut a);
    a.update(Message::PauseSimulation);
    f.page()
        .publish(&paused(120 * NS, Cause::Pause, Some((me(), true))), true);
    a.update(Message::SimulationChanged);
    let view = shown(&a);
    f.page().publish(&resumed(150 * NS), false);
    let page = f.page();
    let before = page.command().seq;
    drop(a);
    // (the close of its handle sends a RUN for its lease, maybe a moment
    // later from the control watcher's clone: wait for it, so it is not
    // taken for a command of the next Surfer)
    let c = wait_command(&page, 2000, |c| c.seq > before);
    assert_eq!(c.cmd, SVCD_CTL_RUN, "{c:?}");
    f.edit_record(|r| {
        r.pid = DEAD_PID as u32;
        r.pid_start = 0;
    });
    view
}

fn dialog(state: &SystemState) -> LiveSessionDialog {
    state
        .live_session_dialog
        .clone()
        .expect("the live session dialog")
}

/// Waits (at most `ms`) for the page's command to satisfy `f`
fn wait_command(
    page: &FakePage,
    ms: u64,
    f: impl Fn(&svcd::ctl::testing::FakeCommand) -> bool,
) -> svcd::ctl::testing::FakeCommand {
    let start = Instant::now();
    loop {
        let c = page.command();
        if f(&c) || start.elapsed() > Duration::from_millis(ms) {
            return c;
        }
        std::thread::sleep(Duration::from_millis(5));
    }
}

#[test]
fn a_record_is_written_on_pause_and_kept_up_to_date() {
    let _rt = runtime();
    let f = fixture(&FakeStatus::default());
    let mut a = surfer(&f.sessions, None, Some(&f.store));
    // (nothing until there is something to keep)
    assert!(f.record().is_none());

    a.update(Message::PauseSimulation);
    let r = f.record().expect("a record on pause");
    assert_eq!(r.intent, LiveIntent::Paused { t: None });
    assert_eq!(r.pid, std::process::id());
    assert_eq!(r.pid_start, crate::live_session::proc_start(r.pid).unwrap());
    assert_eq!(r.store, f.canonical());
    assert_eq!((r.writer_pid, r.host.clone()), (me(), hostname()));
    let nonce = svcd::ctl::control(&f.store).local().unwrap().nonce();
    assert_eq!(r.nonce, nonce);
    assert_eq!(r.unit, (1, -15));
    assert!(r.view_default && !r.clean_exit);
    assert!(r.view.contains("show_about"), "the view is a state file");
    assert_eq!(
        record_path(&f.sessions, &f.canonical()).parent(),
        Some(f.sessions.as_path())
    );

    // the run takes the pause in: paused at 120 ns
    f.page()
        .publish(&paused(120 * NS, Cause::Pause, Some((me(), true))), true);
    a.update(Message::SimulationChanged);
    assert_eq!(
        f.record().unwrap().intent,
        LiveIntent::Paused { t: Some(120 * NS) }
    );

    // steps, then someone else's command: none of ours is in force
    a.update(Message::StepSimulation(3));
    assert_eq!(f.record().unwrap().intent, LiveIntent::Steps { n: 3 });
    f.page()
        .publish(&paused(130 * NS, Cause::Pause, Some((1, false))), true);
    a.update(Message::SimulationChanged);
    assert_eq!(f.record().unwrap().intent, LiveIntent::None);

    // a hold is noted as one; a clean exit says so
    a.update(Message::HoldSimulation);
    assert_eq!(f.record().unwrap().intent, LiveIntent::Held { t: None });
    a.live_session_on_exit();
    assert!(f.record().unwrap().clean_exit);
}

#[test]
fn the_view_is_written_when_it_changes_at_most_every_two_seconds() {
    let _rt = runtime();
    let f = fixture(&FakeStatus::default());
    let mut a = surfer(&f.sessions, None, Some(&f.store));
    a.live_session_tick(None);
    let r = f.record().expect("the view goes in");
    assert_eq!(r.intent, LiveIntent::None);
    assert!(r.view_default);

    some_view(&mut a);
    a.live_session_tick(None);
    assert!(f.record().unwrap().view_default, "not within 2 s");
    a.live_session_debounce_over();
    a.live_session_tick(None);
    let r = f.record().unwrap();
    assert!(!r.view_default);
    assert!(r.view.contains("cursor"));
}

#[test]
fn a_record_of_a_dead_surfer_is_offered_and_restored() {
    let _rt = runtime();
    let f = fixture(&paused(0, Cause::Start, None));
    let view = earlier_surfer_paused(&f);
    assert_eq!(view.2, (40, 160));

    let mut b = surfer(&f.sessions, None, Some(&f.store));
    let d = dialog(&b);
    assert!(d.can_control && d.can_view, "{d:?}");
    assert!(
        d.text
            .starts_with("Surfer was controlling this run when it closed: paused at 120 ns ("),
        "{}",
        d.text
    );
    assert!(
        d.text
            .contains(" ago). The run went on and is now at 200 ns.\n"),
        "{}",
        d.text
    );
    assert!(d.text.contains("pauses it again now"), "{}", d.text);
    // (no record is written while the choice is open)
    assert_eq!(f.record().unwrap().pid, DEAD_PID as u32);

    let page = f.page();
    let seq = page.command().seq;
    b.update(Message::CloseLiveSessionDialog {
        control: true,
        view: true,
        do_not_ask_again: false,
    });
    wait_loaded(&mut b);
    assert!(b.live_session_dialog.is_none());
    let c = page.command();
    assert_eq!((c.cmd, c.seq), (SVCD_CTL_PAUSE, seq + 1));
    assert_ne!(c.flags & SVCD_CTL_F_LEASE, 0, "a leased pause");
    assert_eq!(c.pid, me());
    assert_eq!(shown(&b), view, "the signals and the cursor are back");
    // a new record starts
    let r = f.record().unwrap();
    assert_eq!(r.pid, std::process::id());
    assert_eq!(r.intent, LiveIntent::Paused { t: None });
    assert!(!r.view_default);
}

#[test]
fn the_zoom_comes_back_in_time_not_relative_to_the_grown_range() {
    let _rt = runtime();
    let f = fixture(&paused(0, Cause::Start, None));
    let view = earlier_surfer_paused(&f);
    // someone paused the run since, at 400 ns: the range is twice as long,
    // and there is no control state to restore (it is paused)
    f.page()
        .publish(&paused(400 * NS, Cause::Pause, Some((1, false))), true);
    let mut b = surfer(&f.sessions, None, Some(&f.store));
    let d = dialog(&b);
    assert!(!d.can_control && d.can_view, "{d:?}");
    assert!(
        d.text.contains("The run is now paused at 400 ns."),
        "{}",
        d.text
    );
    b.update(Message::CloseLiveSessionDialog {
        control: false,
        view: true,
        do_not_ask_again: false,
    });
    wait_loaded(&mut b);
    assert_eq!(shown(&b), view);
}

#[test]
fn the_offer_says_what_the_run_records_and_leaves_it() {
    let _rt = runtime();
    let f = fixture(&FakeStatus {
        units: 12,
        unrecorded: vec![2, 3],
        ..paused(0, Cause::Start, None)
    });
    earlier_surfer_paused(&f);
    let page = f.page();
    let g0 = page.sel_gen();
    let mut b = surfer(&f.sessions, None, Some(&f.store));
    let d = dialog(&b);
    assert!(
        d.text
            .contains("It records 10 of 12 variables; restoring leaves that as it is."),
        "{}",
        d.text
    );
    b.update(Message::CloseLiveSessionDialog {
        control: true,
        view: true,
        do_not_ask_again: false,
    });
    wait_loaded(&mut b);
    // (the selection is the run's: restoring sends none)
    assert_eq!(page.sel_gen(), g0);
    assert!(!page.wanted(2) && !page.wanted(3) && page.wanted(4));
}

#[test]
fn a_record_of_a_surfer_still_running_is_not_offered() {
    let _rt = runtime();
    let f = fixture(&paused(0, Cause::Start, None));
    earlier_surfer_paused(&f);
    // pid 1 is running (with its start time)
    f.edit_record(|r| {
        r.pid = 1;
        r.pid_start = crate::live_session::proc_start(1).unwrap_or(0);
    });
    let b = surfer(&f.sessions, None, Some(&f.store));
    assert!(b.live_session_dialog.is_none());
    // ... but a pid of another process now is
    f.edit_record(|r| r.pid_start += 1);
    let b = surfer(&f.sessions, None, Some(&f.store));
    assert!(b.live_session_dialog.is_some());
}

#[test]
fn run_until_is_offered_again_only_if_still_ahead() {
    let _rt = runtime();
    let f = fixture(&paused(100 * NS, Cause::Steps, None));
    let mut a = surfer(&f.sessions, None, Some(&f.store));
    some_view(&mut a);
    a.update(Message::RunSimulationUntil((300 * NS).into()));
    assert_eq!(
        f.record().unwrap().intent,
        LiveIntent::RunUntil { t: 300 * NS }
    );
    f.page().publish(&resumed(150 * NS), false);
    let before = f.page().command().seq;
    drop(a);
    f.edit_record(|r| r.pid = DEAD_PID as u32);
    // (the RUN its handle's close sends, as in earlier_surfer_paused)
    wait_command(&f.page(), 2000, |c| c.seq > before);

    // 300 ns is ahead of the run (at 200 ns)
    let mut b = surfer(&f.sessions, None, Some(&f.store));
    let d = dialog(&b);
    assert!(d.can_control, "{d:?}");
    assert!(d.text.contains("running until 300 ns"), "{}", d.text);
    assert!(d.text.contains("runs it until 300 ns again"), "{}", d.text);
    b.update(Message::CloseLiveSessionDialog {
        control: true,
        view: false,
        do_not_ask_again: false,
    });
    let c = f.page().command();
    assert_eq!((c.cmd, c.arg), (SVCD_CTL_UNTIL, 300 * NS));
    assert_ne!(c.flags & SVCD_CTL_F_LEASE, 0);
    assert_eq!(
        f.record().unwrap().intent,
        LiveIntent::RunUntil { t: 300 * NS }
    );
    drop(b);

    // 150 ns is behind it: the view only
    f.edit_record(|r| {
        r.pid = DEAD_PID as u32;
        r.intent = LiveIntent::RunUntil { t: 150 * NS };
        r.view_default = false;
    });
    f.page().publish(&resumed(150 * NS), true);
    let b = surfer(&f.sessions, None, Some(&f.store));
    let d = dialog(&b);
    assert!(!d.can_control && d.can_view, "{d:?}");
    assert!(d.text.contains("It is past 150 ns"), "{}", d.text);
}

#[test]
fn a_finished_run_offers_the_view_only() {
    let _rt = runtime();
    let f = fixture(&paused(0, Cause::Start, None));
    earlier_surfer_paused(&f);
    f.page().publish(
        &FakeStatus {
            state: RunState::Closed,
            cause: Some(Cause::Finished),
            t: 200 * NS,
            t_hold: 200 * NS,
            ..Default::default()
        },
        false,
    );
    let mut b = surfer(&f.sessions, None, Some(&f.store));
    let d = dialog(&b);
    assert!(!d.can_control && d.can_view, "{d:?}");
    assert!(
        d.text.contains("The run has finished since, at 200 ns."),
        "{}",
        d.text
    );
    let seq = f.page().command().seq;
    b.update(Message::CloseLiveSessionDialog {
        control: true,
        view: true,
        do_not_ask_again: false,
    });
    wait_loaded(&mut b);
    assert_eq!(f.page().command().seq, seq, "no command to a finished run");
    assert!(shown(&b).0 > 0, "the view is restored");
}

#[test]
fn the_offer_on_screen_follows_the_run_finishing() {
    let _rt = runtime();
    let f = fixture(&paused(0, Cause::Start, None));
    earlier_surfer_paused(&f);
    let mut b = surfer(&f.sessions, None, Some(&f.store));
    let d = dialog(&b);
    assert!(d.can_control && d.can_view, "{d:?}");
    // the run finishes while the dialog is open
    f.page().publish(
        &FakeStatus {
            state: RunState::Closed,
            cause: Some(Cause::Finished),
            t: 200 * NS,
            t_hold: 200 * NS,
            ..Default::default()
        },
        false,
    );
    b.update(Message::SimulationChanged);
    let d = dialog(&b);
    assert!(!d.can_control && d.can_view, "{d:?}");
    assert!(
        d.text.contains("The run has finished since, at 200 ns."),
        "{}",
        d.text
    );
    assert!(!d.text.contains("pauses it again now"), "{}", d.text);
}

#[test]
fn another_run_of_the_store_offers_the_view_only() {
    let _rt = runtime();
    let f = fixture(&paused(0, Cause::Start, None));
    earlier_surfer_paused(&f);
    f.edit_record(|r| r.nonce ^= 2);
    let b = surfer(&f.sessions, None, Some(&f.store));
    let d = dialog(&b);
    assert!(!d.can_control && d.can_view, "{d:?}");
    assert!(
        d.text
            .contains("A different run of this store is live now."),
        "{}",
        d.text
    );
}

#[test]
fn nothing_is_asked_with_no_command_of_ours_and_the_default_view() {
    let _rt = runtime();
    let f = fixture(&FakeStatus::default());
    let mut a = surfer(&f.sessions, None, Some(&f.store));
    a.live_session_tick(None);
    drop(a);
    f.edit_record(|r| r.pid = DEAD_PID as u32);
    let b = surfer(&f.sessions, None, Some(&f.store));
    assert!(b.live_session_dialog.is_none());
    assert!(b.live_session.offer.is_none());

    // with a view: the view is offered
    f.edit_record(|r| r.view_default = false);
    let b = surfer(&f.sessions, None, Some(&f.store));
    let d = dialog(&b);
    assert!(!d.can_control && d.can_view);
    assert!(
        d.text
            .starts_with("Surfer had this run on screen when it closed"),
        "{}",
        d.text
    );
}

#[test]
fn never_keeps_quiet_and_restore_live_session_restores_on_demand() {
    let _rt = runtime();
    let f = fixture(&paused(0, Cause::Start, None));
    let view = earlier_surfer_paused(&f);
    let page = f.page();
    let seq = page.command().seq;

    let mut b = surfer(&f.sessions, Some(AutoLoad::Never), Some(&f.store));
    assert!(b.live_session_dialog.is_none());
    assert_eq!(page.command().seq, seq);
    assert!(b.live_session.offer.is_some());

    let restore = parse_command("restore_live_session", get_parser(&b)).ok();
    assert!(matches!(restore, Some(Message::RestoreLiveSession)));
    b.update(Message::RestoreLiveSession);
    wait_loaded(&mut b);
    let c = page.command();
    assert_eq!((c.cmd, c.seq), (SVCD_CTL_PAUSE, seq + 1));
    assert_eq!(shown(&b), view);
}

#[test]
fn always_restores_without_asking() {
    let _rt = runtime();
    let f = fixture(&paused(0, Cause::Start, None));
    let view = earlier_surfer_paused(&f);
    let page = f.page();
    let seq = page.command().seq;
    let mut b = surfer(&f.sessions, Some(AutoLoad::Always), Some(&f.store));
    wait_loaded(&mut b);
    assert!(b.live_session_dialog.is_none());
    let c = page.command();
    assert_eq!((c.cmd, c.seq), (SVCD_CTL_PAUSE, seq + 1));
    assert_ne!(c.flags & SVCD_CTL_F_LEASE, 0);
    assert_eq!(shown(&b), view);
}

#[test]
fn neither_and_forget_drop_the_record_and_dont_ask_again_sticks() {
    let _rt = runtime();
    let f = fixture(&paused(0, Cause::Start, None));
    earlier_surfer_paused(&f);
    let mut b = surfer(&f.sessions, None, Some(&f.store));
    assert!(b.live_session_dialog.is_some());
    b.update(Message::CloseLiveSessionDialog {
        control: false,
        view: false,
        do_not_ask_again: true,
    });
    assert!(f.record().is_none(), "neither: the record goes");
    assert_eq!(b.live_session_restore(), AutoLoad::Never);
    drop(b);

    earlier_surfer_paused(&f);
    let mut b = surfer(&f.sessions, Some(AutoLoad::Never), Some(&f.store));
    let forget = parse_command("forget_live_session", get_parser(&b)).ok();
    assert!(matches!(forget, Some(Message::ForgetLiveSession)));
    b.update(Message::ForgetLiveSession);
    assert!(f.record().is_none());
    assert!(b.live_session.offer.is_none());
    // (and none is written until our next command)
    b.live_session_tick(None);
    assert!(f.record().is_none());
    b.update(Message::PauseSimulation);
    assert_eq!(f.record().unwrap().pid, std::process::id());
}

#[test]
fn starting_with_no_file_offers_a_recent_live_run() {
    let _rt = runtime();
    let f = fixture(&paused(0, Cause::Start, None));
    let view = earlier_surfer_paused(&f);

    let mut b = surfer(&f.sessions, None, None);
    let d = dialog(&b);
    assert!(d.can_control && d.can_view, "{d:?}");
    let store = f.canonical();
    assert!(
        d.text.starts_with(&format!(
            "Surfer was controlling a run of {} when it closed: paused at 120 ns",
            store.display()
        )),
        "{}",
        d.text
    );
    let page = f.page();
    let seq = page.command().seq;
    b.update(Message::CloseLiveSessionDialog {
        control: true,
        view: true,
        do_not_ask_again: false,
    });
    wait_loaded(&mut b);
    assert_eq!(
        b.user.waves.as_ref().unwrap().source,
        WaveSource::File(Utf8PathBuf::from_path_buf(store).unwrap())
    );
    let c = wait_command(&page, 2000, |c| c.seq != seq);
    assert_eq!((c.cmd, c.seq), (SVCD_CTL_PAUSE, seq + 1));
    assert_ne!(c.flags & SVCD_CTL_F_LEASE, 0);
    assert_eq!(shown(&b), view);
    assert_eq!(f.record().unwrap().pid, std::process::id());
}

#[test]
fn starting_with_no_file_skips_old_and_finished_runs() {
    let _rt = runtime();
    let f = fixture(&paused(0, Cause::Start, None));
    earlier_surfer_paused(&f);
    let wall = f.record().unwrap().wall;
    f.edit_record(|r| r.wall = wall - 25 * 3600);
    assert!(
        surfer(&f.sessions, None, None)
            .live_session_dialog
            .is_none()
    );

    f.edit_record(|r| r.wall = wall);
    assert!(
        surfer(&f.sessions, None, None)
            .live_session_dialog
            .is_some()
    );
    f.page().publish(
        &FakeStatus {
            state: RunState::Closed,
            cause: Some(Cause::Finished),
            t: 200 * NS,
            ..Default::default()
        },
        false,
    );
    assert!(
        surfer(&f.sessions, None, None)
            .live_session_dialog
            .is_none()
    );

    // records whose store is gone, or older than 30 days, go at startup
    f.edit_record(|r| r.wall = wall - 31 * 86400);
    surfer(&f.sessions, None, None);
    assert!(f.record().is_none());
}

#[test]
fn live_session_dialog() {
    use crate::tests::snapshot::render_and_compare;
    // (the page and store stay for the drawing, and go with it)
    let kept = std::cell::RefCell::new(Vec::new());
    let kept = &kept;
    render_and_compare(&Utf8PathBuf::from("live_session_dialog"), || {
        let f = fixture(&paused(0, Cause::Start, None));
        earlier_surfer_paused(&f);
        f.edit_record(|r| {
            r.since -= 12 * 60 + 5;
            r.wall = r.since;
        });
        let mut b = surfer(&f.sessions, None, Some(&f.store));
        kept.borrow_mut().push(f);
        b.update(Message::SetSidePanelVisible(false));
        b.update(Message::SetOverviewVisible(false));
        b.update(Message::CloseOpenSiblingStateFileDialog {
            load_state: false,
            do_not_show_again: true,
        });
        assert!(
            dialog(&b).text.contains("(12 min ago)"),
            "{}",
            dialog(&b).text
        );
        b
    });
}

#[test]
fn another_controllers_command_since_is_left_in_force() {
    let _rt = runtime();
    let f = fixture(&paused(100 * NS, Cause::Steps, None));
    let mut a = surfer(&f.sessions, None, Some(&f.store));
    some_view(&mut a);
    a.update(Message::RunSimulationUntil((300 * NS).into()));
    // (taken in, then resumed before the handle goes: no RUN for our
    // lease on its drop)
    f.page().publish(
        &FakeStatus {
            state: RunState::Running,
            t: 100 * NS,
            until: Some(300 * NS),
            by: Some((me(), true)),
            ..Default::default()
        },
        true,
    );
    f.page().publish(&resumed(150 * NS), false);
    let page = f.page();
    let before = page.command().seq;
    drop(a);
    f.edit_record(|r| r.pid = DEAD_PID as u32);
    // (the RUN its handle's close sends, as in earlier_surfer_paused)
    let seq = wait_command(&page, 2000, |c| c.seq > before).seq;

    // someone held the run since, at 150 ns (300 ns is still ahead): a
    // run-until again would resume it against their hold
    f.page()
        .publish(&paused(150 * NS, Cause::Pause, Some((1, false))), true);
    let mut b = surfer(&f.sessions, None, Some(&f.store));
    let d = dialog(&b);
    assert!(!d.can_control && d.can_view, "{d:?}");
    assert!(
        d.text
            .contains("Another controller (pid 1) has given the run a command since"),
        "{}",
        d.text
    );
    b.update(Message::CloseLiveSessionDialog {
        control: true,
        view: true,
        do_not_ask_again: false,
    });
    wait_loaded(&mut b);
    let c = page.command();
    assert_eq!(c.seq, seq, "no command over their hold: {c:?}");
    drop(b);

    // another live controller's leased run-until is in force: a pause of
    // ours is not restored over it either (nor with Always)
    earlier_surfer_paused(&f);
    f.page().publish(
        &FakeStatus {
            state: RunState::Running,
            t: 150 * NS,
            until: Some(400 * NS),
            by: Some((1, true)),
            ..Default::default()
        },
        true,
    );
    let seq = page.command().seq;
    let b = surfer(&f.sessions, None, Some(&f.store));
    let d = dialog(&b);
    assert!(!d.can_control && d.can_view, "{d:?}");
    drop(b);
    let mut b = surfer(&f.sessions, Some(AutoLoad::Always), Some(&f.store));
    wait_loaded(&mut b);
    let c = page.command();
    assert_eq!(c.seq, seq, "{c:?}");
}

#[test]
fn dont_ask_again_with_a_part_of_the_restore_is_not_remembered() {
    let _rt = runtime();
    let f = fixture(&paused(0, Cause::Start, None));
    earlier_surfer_paused(&f);
    let page = f.page();
    let seq = page.command().seq;
    let mut b = surfer(&f.sessions, None, Some(&f.store));
    assert!(dialog(&b).can_control);
    b.update(Message::CloseLiveSessionDialog {
        control: false,
        view: true,
        do_not_ask_again: true,
    });
    wait_loaded(&mut b);
    assert_eq!(page.command().seq, seq, "view only: no pause");
    assert_eq!(b.live_session_restore(), AutoLoad::Ask);
    drop(b);

    // Restore both is remembered as Always
    earlier_surfer_paused(&f);
    let mut b = surfer(&f.sessions, None, Some(&f.store));
    b.update(Message::CloseLiveSessionDialog {
        control: true,
        view: true,
        do_not_ask_again: true,
    });
    assert_eq!(b.live_session_restore(), AutoLoad::Always);
}

#[test]
fn starting_with_commands_or_a_state_file_offers_nothing() {
    let _rt = runtime();
    let f = fixture(&paused(0, Cause::Start, None));
    earlier_surfer_paused(&f);
    let start = |commands: Vec<String>, state_file: bool| {
        let mut state = SystemState::new_default_config()
            .unwrap()
            .with_live_session_dir(Some(f.sessions.clone()));
        if state_file {
            state.user.state_file =
                Some(Utf8PathBuf::from_path_buf(f.store.with_extension("ron")).unwrap());
        }
        state.with_params(StartupParams {
            startup_commands: commands,
            ..Default::default()
        })
    };
    assert!(
        start(vec!["show_about".into()], false)
            .live_session_dialog
            .is_none()
    );
    assert!(start(vec![], true).live_session_dialog.is_none());
    assert!(start(vec![], false).live_session_dialog.is_some());
}

#[test]
fn a_running_surfers_record_is_not_overwritten_by_a_watcher() {
    let _rt = runtime();
    let f = fixture(&paused(0, Cause::Start, None));
    earlier_surfer_paused(&f);
    // pid 1 (running) has the run under control
    f.edit_record(|r| {
        r.pid = 1;
        r.pid_start = crate::live_session::proc_start(1).unwrap_or(0);
    });
    let mut b = surfer(&f.sessions, None, Some(&f.store));
    assert!(b.live_session_dialog.is_none());
    some_view(&mut b);
    b.live_session_debounce_over();
    b.live_session_tick(None);
    b.update(Message::SimulationChanged);
    b.live_session_on_exit();
    let r = f.record().unwrap();
    assert_eq!(r.pid, 1, "watching does not replace it");
    assert_eq!(r.intent, LiveIntent::Paused { t: Some(120 * NS) });
    // a command of ours is the one in force: our record then
    b.update(Message::PauseSimulation);
    assert_eq!(f.record().unwrap().pid, std::process::id());
}

#[test]
fn a_record_of_a_surfer_on_another_host_is_left_alone() {
    let _rt = runtime();
    let f = fixture(&paused(0, Cause::Start, None));
    earlier_surfer_paused(&f);
    // (a shared home: its pid means nothing here)
    f.edit_record(|r| r.surfer_host = "another-host".into());
    let b = surfer(&f.sessions, None, Some(&f.store));
    assert!(b.live_session_dialog.is_none());
    drop(b);
    assert!(
        surfer(&f.sessions, None, None)
            .live_session_dialog
            .is_none()
    );
    assert_eq!(f.record().unwrap().surfer_host, "another-host");
    // ... and its store, maybe on that host's disk, is not checked here
    let gone = f.canonical().join("gone");
    f.edit_record(|r| r.store = gone.clone());
    surfer(&f.sessions, None, None);
    assert!(read_record(&f.sessions, &gone).is_some());
}

/// A session written while the run ticked in ns, restored when the store
/// has a segment in as and ticks in those: the cursor and what the view
/// showed come back at the same times (`SessionRecord::view_exp`,
/// `WaveData::view_exp`).
#[test]
fn a_view_saved_in_another_unit_comes_back_in_time() {
    use crate::wave_container::{VariableRef, VariableRefExt};
    const NS_MS: u64 = 1_000_000;
    const AS_MS: u64 = 1_000_000_000_000_000;
    let _rt = runtime();
    // the burst fixture (store unit 1 ns) as far as its first segment
    let example = get_project_root()
        .unwrap()
        .join("examples/svcd/ams-burst.svcd");
    let dir = tempfile::tempdir().unwrap();
    let store = dir.path().join("live.svcd");
    std::fs::create_dir(&store).unwrap();
    for name in ["schema", "000000.seg"] {
        std::fs::copy(example.join(name), store.join(name)).unwrap();
    }
    let manifest = std::fs::read_to_string(example.join("manifest")).unwrap();
    let first = manifest.lines().next().unwrap();
    std::fs::write(store.join("manifest"), format!("{first}\n")).unwrap();
    let ns = |st: FakeStatus| FakeStatus {
        unit: (1, -9),
        ..st
    };
    let page = FakePage::open(&fake_control(&store, &ns(paused(0, Cause::Start, None))));
    let sessions = dir.path().join("state/surfer/live-sessions");
    let canonical = std::fs::canonicalize(&store).unwrap();

    // an earlier Surfer: a view of 1.5 .. 2.5 ms with the cursor at 2 ms,
    // the run paused by it at 4 ms; then it died and the run went on
    let mut a = surfer(&sessions, None, Some(&store));
    a.update(Message::CloseOpenSiblingStateFileDialog {
        load_state: false,
        do_not_show_again: true,
    });
    a.update(Message::AddVariables(vec![
        VariableRef::from_hierarchy_string("top.v"),
    ]));
    a.update(Message::CursorSet(BigInt::from(2 * NS_MS)));
    wait_loaded(&mut a);
    a.update(Message::ZoomToRange {
        start: BigInt::from(NS_MS + NS_MS / 2),
        end: BigInt::from(2 * NS_MS + NS_MS / 2),
        viewport_idx: 0,
    });
    a.update(Message::PauseSimulation);
    page.publish(
        &ns(paused(4 * NS_MS, Cause::Pause, Some((me(), true)))),
        true,
    );
    a.update(Message::SimulationChanged);
    let r = read_record(&sessions, &canonical).expect("a record");
    assert_eq!(r.view_exp, Some(-9));
    assert_eq!(
        r.visible,
        vec![(
            BigInt::from(NS_MS + NS_MS / 2),
            BigInt::from(2 * NS_MS + NS_MS / 2)
        )]
    );
    assert!(r.view.contains("view_exp: Some(-9)"), "{}", r.view);
    page.publish(&ns(resumed(6 * NS_MS)), false);
    let before = page.command().seq;
    drop(a);
    let c = wait_command(&page, 2000, |c| c.seq > before);
    assert_eq!(c.cmd, SVCD_CTL_RUN, "{c:?}");
    let mut r = read_record(&sessions, &canonical).expect("a record");
    r.pid = DEAD_PID as u32;
    r.pid_start = 0;
    write_record(&sessions, &r).unwrap();

    // the rest of the run: the burst, 250 as a step
    for e in std::fs::read_dir(&example).unwrap() {
        let e = e.unwrap();
        std::fs::copy(e.path(), store.join(e.file_name())).unwrap();
    }

    // a later Surfer has the store in as, and takes the view back
    let mut b = surfer(&sessions, None, Some(&store));
    assert_eq!(b.user.waves.as_ref().unwrap().view_exp, Some(-18));
    let d = dialog(&b);
    assert!(d.can_view, "{d:?}");
    b.update(Message::CloseLiveSessionDialog {
        control: false,
        view: true,
        do_not_ask_again: false,
    });
    wait_loaded(&mut b);
    let w = b.user.waves.as_ref().unwrap();
    assert_eq!(w.displayed_items.len(), 1, "the signal is back");
    assert_eq!(w.view_exp, Some(-18));
    assert_eq!(w.cursor, Some(BigInt::from(2 * AS_MS)));
    let range = w.time_range();
    let vp = w.viewports[0];
    let ms = |t: BigInt| {
        use num::ToPrimitive;
        t.to_f64().unwrap() / AS_MS as f64
    };
    let (left, right) = (ms(vp.left_edge_time(range)), ms(vp.right_edge_time(range)));
    assert!(
        (left - 1.5).abs() < 1e-6 && (right - 2.5).abs() < 1e-6,
        "{left} .. {right} ms"
    );
    // and the record it keeps from here on says as
    let r = read_record(&sessions, &canonical).expect("a new record");
    assert_eq!(r.pid, std::process::id());
    assert_eq!(r.view_exp, Some(-18));
}

/// The same the other way, and with a unit that is neither the store's
/// header's nor its view's: what a record's viewports showed is in the
/// unit the record names.
#[test]
fn a_records_view_is_in_the_unit_the_record_names() {
    use crate::wave_container::{VariableRef, VariableRefExt};
    const NS_MS: u64 = 1_000_000;
    let _rt = runtime();
    let example = get_project_root()
        .unwrap()
        .join("examples/svcd/ams-burst.svcd");
    let dir = tempfile::tempdir().unwrap();
    let store = dir.path().join("live.svcd");
    std::fs::create_dir(&store).unwrap();
    for name in ["schema", "000000.seg"] {
        std::fs::copy(example.join(name), store.join(name)).unwrap();
    }
    let manifest = std::fs::read_to_string(example.join("manifest")).unwrap();
    let first = manifest.lines().next().unwrap();
    std::fs::write(store.join("manifest"), format!("{first}\n")).unwrap();
    let ns = |st: FakeStatus| FakeStatus {
        unit: (1, -9),
        ..st
    };
    let page = FakePage::open(&fake_control(&store, &ns(paused(0, Cause::Start, None))));
    let sessions = dir.path().join("state/surfer/live-sessions");
    let canonical = std::fs::canonicalize(&store).unwrap();

    let mut a = surfer(&sessions, None, Some(&store));
    a.update(Message::CloseOpenSiblingStateFileDialog {
        load_state: false,
        do_not_show_again: true,
    });
    a.update(Message::AddVariables(vec![
        VariableRef::from_hierarchy_string("top.v"),
    ]));
    a.update(Message::CursorSet(BigInt::from(2 * NS_MS)));
    wait_loaded(&mut a);
    a.update(Message::ZoomToRange {
        start: BigInt::from(NS_MS + NS_MS / 2),
        end: BigInt::from(2 * NS_MS + NS_MS / 2),
        viewport_idx: 0,
    });
    a.update(Message::PauseSimulation);
    page.publish(
        &ns(paused(4 * NS_MS, Cause::Pause, Some((me(), true)))),
        true,
    );
    a.update(Message::SimulationChanged);
    page.publish(&ns(resumed(4 * NS_MS)), false);
    let before = page.command().seq;
    drop(a);
    let c = wait_command(&page, 2000, |c| c.seq > before);
    assert_eq!(c.cmd, SVCD_CTL_RUN, "{c:?}");
    // the record as a Surfer would have written it that saw the run in ps
    let mut r = read_record(&sessions, &canonical).expect("a record");
    assert_eq!(r.view_exp, Some(-9));
    r.pid = DEAD_PID as u32;
    r.pid_start = 0;
    r.view_exp = Some(-12);
    for (left, right) in &mut r.visible {
        *left *= 1000;
        *right *= 1000;
    }
    let mut view: crate::state::UserState = ron::from_str(&r.view).unwrap();
    {
        let waves = view.waves.as_mut().unwrap();
        assert_eq!(waves.view_exp, Some(-9));
        assert_eq!(waves.cursor, Some(BigInt::from(2 * NS_MS)));
        waves.view_exp = Some(-12);
        waves.cursor = Some(BigInt::from(2000 * NS_MS + 999));
    }
    r.view = ron::Options::default()
        .to_string_pretty(&view, ron::ser::PrettyConfig::default())
        .unwrap();
    write_record(&sessions, &r).unwrap();

    let mut b = surfer(&sessions, None, Some(&store));
    assert_eq!(b.user.waves.as_ref().unwrap().view_exp, Some(-9));
    assert!(dialog(&b).can_view);
    b.update(Message::CloseLiveSessionDialog {
        control: false,
        view: true,
        do_not_ask_again: false,
    });
    wait_loaded(&mut b);
    let w = b.user.waves.as_ref().unwrap();
    assert_eq!(w.view_exp, Some(-9));
    // (rounded down to the ns)
    assert_eq!(w.cursor, Some(BigInt::from(2 * NS_MS)));
    let range = w.time_range();
    let vp = w.viewports[0];
    let ms = |t: BigInt| {
        use num::ToPrimitive;
        t.to_f64().unwrap() / NS_MS as f64
    };
    let (left, right) = (ms(vp.left_edge_time(range)), ms(vp.right_edge_time(range)));
    assert!(
        (left - 1.5).abs() < 1e-6 && (right - 2.5).abs() < 1e-6,
        "{left} .. {right} ms"
    );
}
