//! A live run writing a Super-VCD store, under control from Surfer: fake
//! control pages (svcd::testing) next to a copy of examples/svcd/types.svcd
//! (an nvc store, unit 1 fs, 0 .. 200 ns).
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use camino::Utf8PathBuf;
use num::{BigInt, BigUint};
use project_root::get_project_root;
use svcd::ctl::testing::{DEAD_PID, FakePage, FakeStatus, fake_control};
use svcd::ctl::{
    Cause, RunState, SVCD_CTL_CAP_PAUSE, SVCD_CTL_CAP_STOP, SVCD_CTL_F_LEASE, SVCD_CTL_PAUSE,
    SVCD_CTL_RUN, SVCD_CTL_STEP, SVCD_CTL_STOP, SVCD_CTL_UNTIL,
};
use test_log::test;

use crate::fzcmd::parse_command;
use crate::wave_container::{SimulationAction, SimulationPhase, SimulationStatus};
use crate::{Message, StartupParams, SystemState, WaveSource, command_parser::get_parser};

const NS: u64 = 1_000_000; // fs

/// A copy of the example store with a fake page of status `st`
struct Fixture {
    _dir: tempfile::TempDir,
    store: PathBuf,
    page: PathBuf,
}

fn fixture(st: &FakeStatus) -> Fixture {
    fixture_of("examples/svcd/types.svcd", st)
}

/// [`fixture`] of another example store
fn fixture_of(example: &str, st: &FakeStatus) -> Fixture {
    let dir = tempfile::tempdir().unwrap();
    let store = dir.path().join("live.svcd");
    std::fs::create_dir(&store).unwrap();
    let example = get_project_root().unwrap().join(example);
    for e in std::fs::read_dir(example).unwrap() {
        let e = e.unwrap();
        std::fs::copy(e.path(), store.join(e.file_name())).unwrap();
    }
    let page = fake_control(&store, st);
    Fixture {
        _dir: dir,
        store,
        page,
    }
}

fn paused(t: u64, t_hold: u64, cause: Cause) -> FakeStatus {
    FakeStatus {
        state: RunState::Paused,
        cause: Some(cause),
        t,
        t_hold,
        ..Default::default()
    }
}

/// The async runtime Surfer's background work runs on (as the snapshot
/// tests have it)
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

/// Loads `path` over what is on screen and waits until it is shown
fn load_over(state: &mut SystemState, path: &Path) {
    let path = Utf8PathBuf::from_path_buf(path.to_path_buf()).unwrap();
    state.update(Message::LoadFile(
        path.clone(),
        crate::wave_source::LoadOptions::Clear,
    ));
    let start = Instant::now();
    while !state
        .user
        .waves
        .as_ref()
        .is_some_and(|w| w.source == WaveSource::File(path.clone()))
    {
        state.handle_async_messages();
        assert!(start.elapsed() < Duration::from_secs(10), "load timed out");
        std::thread::sleep(Duration::from_millis(1));
    }
    wait_loaded(state);
}

fn load(path: &Path) -> SystemState {
    let mut state = SystemState::new_default_config()
        .unwrap()
        .with_params(StartupParams {
            waves: Some(WaveSource::File(
                Utf8PathBuf::from_path_buf(path.to_path_buf()).unwrap(),
            )),
            ..Default::default()
        });
    wait_loaded(&mut state);
    state
}

fn info(state: &SystemState) -> Option<crate::wave_container::SimulationInfo> {
    state.user.waves.as_ref()?.inner.simulation_info()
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
fn paused_run_shows_and_extends_the_time_range() {
    let _rt = runtime();
    let f = fixture(&paused(250 * NS, 300 * NS, Cause::Until));
    let state = load(&f.store);
    let i = info(&state).expect("a live run");
    assert_eq!(i.phase, SimulationPhase::Paused("until reached".into()));
    assert_eq!(i.at, Some(BigUint::from(300 * NS)));
    assert!(i.can_run && i.can_step && i.can_run_until && !i.can_pause);
    assert_eq!(
        state.user.waves.as_ref().unwrap().inner.simulation_status(),
        Some(SimulationStatus::Paused)
    );
    // the store ends at 200 ns: the cursor can go up to the paused-at time
    assert_eq!(
        state.user.waves.as_ref().unwrap().max_timestamp(),
        Some(BigInt::from(300 * NS))
    );
}

#[test]
fn step_is_sent_leased_from_this_process() {
    let _rt = runtime();
    let f = fixture(&paused(0, 0, Cause::Start));
    let mut state = load(&f.store);
    let page = FakePage::open(&f.page);
    state.update(Message::StepSimulation(3));
    let c = page.command();
    assert_eq!((c.cmd, c.arg), (SVCD_CTL_STEP, 3));
    assert_ne!(c.flags & SVCD_CTL_F_LEASE, 0);
    assert_eq!(c.pid, std::process::id() as i32);
}

#[test]
fn run_to_cursor_runs_until_the_cursor_in_writer_units() {
    let _rt = runtime();
    let f = fixture(&paused(100 * NS, 100 * NS, Cause::Steps));
    let mut state = load(&f.store);
    let page = FakePage::open(&f.page);
    let seq = page.command().seq;

    // not after the paused-at time: nothing
    state.update(Message::CursorSet(BigInt::from(50 * NS)));
    state.update(Message::RunSimulationToCursor);
    assert_eq!(page.command().seq, seq);

    state.update(Message::CursorSet(BigInt::from(150 * NS)));
    state.update(Message::RunSimulationToCursor);
    let c = page.command();
    assert_eq!((c.cmd, c.arg, c.seq), (SVCD_CTL_UNTIL, 150 * NS, seq + 1));
    assert_ne!(c.flags & SVCD_CTL_F_LEASE, 0);

    state.update(Message::RunSimulationUntil(BigUint::from(180 * NS)));
    assert_eq!(
        (page.command().cmd, page.command().arg),
        (SVCD_CTL_UNTIL, 180 * NS)
    );
}

#[test]
fn pause_and_run_are_leased_hold_and_stop_are_not() {
    let _rt = runtime();
    let f = fixture(&FakeStatus::default());
    let mut state = load(&f.store);
    let i = info(&state).unwrap();
    assert_eq!(i.phase, SimulationPhase::Running);
    assert!(i.can_pause && !i.can_run && !i.can_step);
    let page = FakePage::open(&f.page);

    state.update(Message::PauseSimulation);
    let c = page.command();
    assert_eq!(c.cmd, SVCD_CTL_PAUSE);
    assert_ne!(c.flags & SVCD_CTL_F_LEASE, 0);
    // a pause not taken in yet shows at once
    assert_eq!(info(&state).unwrap().phase, SimulationPhase::Pausing);

    state.update(Message::UnpauseSimulation);
    let c = page.command();
    assert_eq!(c.cmd, SVCD_CTL_RUN);
    assert_ne!(c.flags & SVCD_CTL_F_LEASE, 0);

    state.update(Message::HoldSimulation);
    let c = page.command();
    assert_eq!((c.cmd, c.flags & SVCD_CTL_F_LEASE), (SVCD_CTL_PAUSE, 0));

    state.update(Message::StopSimulation);
    let c = page.command();
    assert_eq!((c.cmd, c.flags & SVCD_CTL_F_LEASE), (SVCD_CTL_STOP, 0));
}

#[test]
fn dropping_the_waves_resumes_only_our_leased_command() {
    let _rt = runtime();
    let other = get_project_root().unwrap().join("examples/counter.vcd");

    // our leased step in force: loading another file lets the run go on
    let f = fixture(&paused(0, 0, Cause::Start));
    let mut state = load(&f.store);
    let page = FakePage::open(&f.page);
    state.update(Message::StepSimulation(1));
    let seq = page.command().seq;
    load_over(&mut state, &other);
    assert!(state.svcd_live.is_none());
    let c = wait_command(&page, 2000, |c| c.seq != seq);
    assert_eq!(
        (c.cmd, c.seq),
        (SVCD_CTL_RUN, seq + 1),
        "our lease ends with us"
    );

    // a hold (no lease) stays
    let f = fixture(&paused(0, 0, Cause::Start));
    let mut state = load(&f.store);
    let page = FakePage::open(&f.page);
    state.update(Message::HoldSimulation);
    let seq = page.command().seq;
    load_over(&mut state, &other);
    let c = wait_command(&page, 600, |c| c.seq != seq);
    assert_eq!(
        (c.cmd, c.seq),
        (SVCD_CTL_PAUSE, seq),
        "a hold outlives Surfer"
    );
}

#[test]
fn reload_keeps_the_handle_and_its_lease() {
    let _rt = runtime();
    let f = fixture(&paused(0, 0, Cause::Start));
    let mut state = load(&f.store);
    let page = FakePage::open(&f.page);
    state.update(Message::StepSimulation(2));
    let seq = page.command().seq;
    let before = state.svcd_live.as_ref().unwrap().control().unwrap();
    state.update(Message::ReloadWaveform(true));
    wait_loaded(&mut state);
    let after = state.svcd_live.as_ref().unwrap().control().unwrap();
    assert!(svcd::Control::ptr_eq(&before, &after));
    drop((before, after));
    let c = wait_command(&page, 600, |c| c.seq != seq);
    assert_eq!((c.cmd, c.seq), (SVCD_CTL_STEP, seq), "no RUN on a reload");
    assert!(info(&state).is_some());
}

#[test]
fn watcher_reports_a_status_change_without_ui_input() {
    let _rt = runtime();
    let f = fixture(&FakeStatus::default());
    let mut state = load(&f.store);
    // (nothing else is waiting on the channel now)
    while state.channels.msg_receiver.try_recv().is_ok() {}
    let page = FakePage::open(&f.page);
    page.publish(&paused(120 * NS, 120 * NS, Cause::Pause), true);
    let start = Instant::now();
    let mut got = false;
    while start.elapsed() < Duration::from_millis(200) {
        if let Ok(msg) = state.channels.msg_receiver.try_recv() {
            if matches!(msg, Message::SimulationChanged) {
                got = true;
                state.update(msg);
                break;
            }
        } else {
            std::thread::sleep(Duration::from_millis(1));
        }
    }
    assert!(got, "SimulationChanged within 200 ms");
    let i = info(&state).unwrap();
    assert_eq!(i.phase, SimulationPhase::Paused("pause".into()));
    assert_eq!(i.at, Some(BigUint::from(120 * NS)));
}

#[test]
fn runs_that_cannot_be_controlled_say_why() {
    let _rt = runtime();
    let f = fixture(&FakeStatus {
        host: Some("elsewhere".into()),
        ..Default::default()
    });
    let state = load(&f.store);
    let i = info(&state).unwrap();
    assert!(matches!(i.phase, SimulationPhase::Remote { ref host, .. } if host == "elsewhere"));
    assert!(!(i.can_run || i.can_pause || i.can_step || i.can_run_until));
    assert_eq!(
        i.label(|t| t.to_string()),
        format!(
            "Live on elsewhere (pid {}) \u{b7} control with svcd",
            std::process::id()
        )
    );
    assert!(
        i.why_not
            .unwrap()
            .contains("ssh elsewhere svcd pause --seal")
    );
    assert_eq!(
        state.user.waves.as_ref().unwrap().inner.simulation_status(),
        None
    );

    let f = fixture(&FakeStatus {
        state: RunState::Gone,
        ..Default::default()
    });
    let state = load(&f.store);
    let i = info(&state).unwrap();
    assert_eq!(i.phase, SimulationPhase::Gone { pid: DEAD_PID });
    assert_eq!(
        i.label(|t| t.to_string()),
        format!("Ended without closing (pid {DEAD_PID} gone)")
    );
    assert!(i.why_not.unwrap().contains("never closed"));

    let f = fixture(&FakeStatus {
        read_only: true,
        ..Default::default()
    });
    let state = load(&f.store);
    let i = info(&state).unwrap();
    assert_eq!(i.phase, SimulationPhase::ReadOnly);
    assert!(!(i.can_run || i.can_pause || i.can_step));
    assert_eq!(
        i.label(|t| t.to_string()),
        "Live run of another user (read-only)"
    );

    let f = fixture(&FakeStatus {
        state: RunState::Closed,
        cause: Some(Cause::Stopped),
        t: 200 * NS,
        t_hold: 200 * NS,
        ..Default::default()
    });
    let state = load(&f.store);
    let i = info(&state).unwrap();
    assert_eq!(i.phase, SimulationPhase::Finished("Stopped".into()));
    assert_eq!(i.at, Some(BigUint::from(200 * NS)));
    assert!(!(i.can_run || i.can_pause || i.can_step));

    // a writer that honours pause and stop only: no step, no run-until
    let f = fixture(&FakeStatus {
        caps: SVCD_CTL_CAP_PAUSE | SVCD_CTL_CAP_STOP,
        ..paused(10 * NS, 10 * NS, Cause::Pause)
    });
    let state = load(&f.store);
    let i = info(&state).unwrap();
    assert!(i.can_run && !i.can_step && !i.can_run_until);
    assert_eq!(
        i.reason(SimulationAction::Step),
        Some("This writer (nvc) cannot step")
    );
    assert_eq!(
        i.reason(SimulationAction::RunUntil),
        Some("This writer (nvc) cannot run until a time")
    );
    assert_eq!(i.reason(SimulationAction::Run), None);

    // a run that is stopping: nothing to do, and why
    let f = fixture(&FakeStatus {
        stopping: true,
        ..Default::default()
    });
    let state = load(&f.store);
    let i = info(&state).unwrap();
    assert!(!i.can_pause);
    assert_eq!(
        i.reason(SimulationAction::Pause),
        Some("The run is stopping")
    );

    // no control channel at all: no simulation shown
    let state = load(&get_project_root().unwrap().join("examples/svcd/types.svcd"));
    assert!(info(&state).is_none());
}

fn parse(state: &SystemState, cmd: &str) -> Option<Message> {
    parse_command(cmd, get_parser(state)).ok()
}

#[test]
fn simulation_commands_parse() {
    let _rt = runtime();
    let f = fixture(&paused(0, 0, Cause::Start));
    let state = load(&f.store);
    assert!(matches!(
        parse(&state, "step_simulation 3"),
        Some(Message::StepSimulation(3))
    ));
    assert!(matches!(
        parse(&state, "step_simulation"),
        Some(Message::StepSimulation(1))
    ));
    assert!(parse(&state, "step_simulation 0").is_none());
    match parse(&state, "run_simulation_until 100ns") {
        Some(Message::RunSimulationUntil(t)) => assert_eq!(t, BigUint::from(100 * NS)),
        _ => panic!("run_simulation_until 100ns"),
    }
    match parse(&state, "run_simulation_until 1500") {
        Some(Message::RunSimulationUntil(t)) => assert_eq!(t, BigUint::from(1500u32)),
        _ => panic!("run_simulation_until 1500"),
    }
    assert!(matches!(
        parse(&state, "run_simulation_to_cursor"),
        Some(Message::RunSimulationToCursor)
    ));
    assert!(matches!(
        parse(&state, "hold_simulation"),
        Some(Message::HoldSimulation)
    ));
    assert!(matches!(
        parse(&state, "stop_simulation"),
        Some(Message::StopSimulation)
    ));
    assert!(matches!(
        parse(&state, "pause_simulation"),
        Some(Message::PauseSimulation)
    ));
    assert!(matches!(
        parse(&state, "unpause_simulation"),
        Some(Message::UnpauseSimulation)
    ));

    // listed only with a simulation on screen
    let listed = |state: &SystemState| match get_parser(state) {
        crate::fzcmd::Command::NonTerminal(_, words, _) => {
            words.iter().any(|w| w == "step_simulation")
        }
        crate::fzcmd::Command::Terminal(_) => false,
    };
    assert!(listed(&state));
    let state = load(&get_project_root().unwrap().join("examples/counter.vcd"));
    assert!(!listed(&state));
}

/// The toolbar's Simulation group (and the simulation-time line) for a
/// live run in state `st`, over the store's signals
fn snapshot_live(name: &str, st: FakeStatus) {
    snapshot_live_zoomed(name, st, None);
}

/// [`snapshot_live`], zoomed to `range` (fs)
fn snapshot_live_zoomed(name: &str, st: FakeStatus, range: Option<(u64, u64)>) {
    use crate::tests::snapshot::render_and_compare;
    use crate::wave_container::{ScopeRef, ScopeRefExt};
    render_and_compare(&Utf8PathBuf::from(name), move || {
        let f = fixture(&st);
        let mut state = load(&f.store);
        // (the page and store stay for the drawing)
        std::mem::forget(f);
        state.update(Message::SetSidePanelVisible(false));
        state.update(Message::SetOverviewVisible(false));
        state.update(Message::CloseOpenSiblingStateFileDialog {
            load_state: false,
            do_not_show_again: true,
        });
        state.update(Message::AddScope(ScopeRef::from_strs(&["t1"]), true));
        wait_loaded(&mut state);
        if let Some((start, end)) = range {
            state.update(Message::ZoomToRange {
                start: BigInt::from(start),
                end: BigInt::from(end),
                viewport_idx: 0,
            });
        }
        state
    });
}

#[test]
fn svcd_live_paused() {
    // (zoomed out a little: the signals end at 200 ns and are drawn on
    // to the paused-at time, 300 ns, where the dashed line is)
    snapshot_live_zoomed(
        "svcd_live_paused",
        paused(250 * NS, 300 * NS, Cause::Until),
        Some((0, 340 * NS)),
    );
}

#[test]
fn svcd_live_readonly() {
    snapshot_live(
        "svcd_live_readonly",
        FakeStatus {
            read_only: true,
            ..Default::default()
        },
    );
}

#[test]
fn svcd_live_running() {
    snapshot_live("svcd_live_running", FakeStatus::default());
}

#[test]
fn svcd_live_finished() {
    snapshot_live(
        "svcd_live_finished",
        FakeStatus {
            state: RunState::Closed,
            cause: Some(Cause::Stopped),
            t: 200 * NS,
            t_hold: 200 * NS,
            ..Default::default()
        },
    );
}

#[test]
fn svcd_live_gone() {
    snapshot_live(
        "svcd_live_gone",
        FakeStatus {
            state: RunState::Gone,
            ..Default::default()
        },
    );
}

#[test]
fn writer_units_are_converted_to_and_from_ticks() {
    // a ps writer over the fs store
    let _rt = runtime();
    let ps = |t: u64| t * 1000; // ps per ns
    let f = fixture(&FakeStatus {
        unit: (1, -12),
        ..paused(ps(100), ps(100), Cause::Steps)
    });
    let mut state = load(&f.store);
    let i = info(&state).unwrap();
    assert_eq!(
        i.at,
        Some(BigUint::from(100 * NS)),
        "100000 ps = 100 ns in fs ticks"
    );
    let page = FakePage::open(&f.page);
    state.update(Message::CursorSet(BigInt::from(150 * NS)));
    state.update(Message::RunSimulationToCursor);
    let c = page.command();
    assert_eq!((c.cmd, c.arg), (SVCD_CTL_UNTIL, ps(150)));

    // paused beyond the store: the time range goes to the paused-at time
    page.publish(
        &FakeStatus {
            unit: (1, -12),
            ..paused(ps(250), ps(260), Cause::Until)
        },
        true,
    );
    state.update(Message::SimulationChanged);
    assert_eq!(
        state.user.waves.as_ref().unwrap().max_timestamp(),
        Some(BigInt::from(260 * NS))
    );
}

#[test]
fn status_label_times_use_the_largest_unit_that_fits() {
    use crate::time::{TimeFormat, TimeScale, TimeUnit, magnitude_unit, time_string};
    let fs = TimeScale {
        unit: TimeUnit::FemtoSeconds,
        multiplier: None,
    };
    let show = |t: u64| {
        let t = BigInt::from(t);
        time_string(&t, &fs, &magnitude_unit(&t, &fs), &TimeFormat::default())
    };
    assert_eq!(show(57_767_273), "57.767273 ns");
    assert_eq!(show(102 * NS), "102 ns");
    assert_eq!(show(1_204 * NS), "1.204 μs");
    assert_eq!(show(2 * 1000 * 1000 * NS), "2 ms");
    assert_eq!(show(999), "999 fs");
    assert_eq!(show(0), "0 s");
}

/// Settles the primary view (animations done)
fn settled_edges(state: &mut SystemState) -> (f64, f64) {
    use num::ToPrimitive;
    let waves = state.user.waves.as_mut().unwrap();
    let range = waves.time_range().clone();
    let vp = waves.viewports.first_mut().unwrap();
    // (only while moving: an instant viewport keeps no target)
    if vp.is_moving() {
        vp.move_viewport(10.0);
    }
    (
        vp.left_edge_time(&range).to_f64().unwrap(),
        vp.right_edge_time(&range).to_f64().unwrap(),
    )
}

#[test]
fn a_pause_beyond_the_view_scrolls_it_there_keeping_the_zoom() {
    let _rt = runtime();
    let f = fixture(&FakeStatus::default());
    let mut state = load(&f.store);
    state.update(Message::ZoomToRange {
        start: BigInt::from(0),
        end: BigInt::from(50 * NS),
        viewport_idx: 0,
    });
    let (left, right) = settled_edges(&mut state);
    let width = right - left;
    assert!(right < 160.0 * NS as f64);

    let page = FakePage::open(&f.page);
    page.publish(&paused(150 * NS, 160 * NS, Cause::Until), true);
    state.update(Message::SimulationChanged);
    let (left, right) = settled_edges(&mut state);
    assert!(
        ((right - left) - width).abs() < 0.01 * width,
        "the zoom is kept"
    );
    let at = (160.0 * NS as f64 - left) / (right - left);
    assert!(
        (at - 0.9).abs() < 0.01,
        "the paused-at time sits at 90% (at {at})"
    );

    // a pause inside the view does not move it
    page.publish(&paused(165 * NS, 165 * NS, Cause::Steps), true);
    state.update(Message::SimulationChanged);
    assert_eq!(settled_edges(&mut state), (left, right));
}

#[test]
fn a_status_change_during_a_load_is_followed_after_it() {
    let _rt = runtime();
    let f = fixture(&paused(0, 0, Cause::Start));
    let mut state = load(&f.store);
    state.update(Message::ReloadWaveform(true));
    let start = Instant::now();
    loop {
        assert!(
            start.elapsed() < Duration::from_secs(10),
            "reload timed out"
        );
        let Ok(msg) = state.channels.msg_receiver.try_recv() else {
            std::thread::sleep(Duration::from_millis(1));
            continue;
        };
        if matches!(msg, Message::WaveBodyLoaded(..)) {
            // the run paused again while the body was being read: a follow
            // now would be dropped, so it waits for the body
            assert!(!state.user.waves.as_ref().unwrap().inner.body_loaded());
            state.update(Message::SimulationChanged);
            assert!(state.svcd_follow_pending);
            let requests = state
                .svcd_follow_requests
                .load(std::sync::atomic::Ordering::SeqCst);
            state.update(msg);
            assert!(!state.svcd_follow_pending);
            assert_eq!(
                state
                    .svcd_follow_requests
                    .load(std::sync::atomic::Ordering::SeqCst),
                requests + 1,
                "followed once the body is in"
            );
            break;
        }
        state.update(msg);
    }
}

#[test]
fn loading_transactions_lets_the_run_go_too() {
    let _rt = runtime();
    let f = fixture(&paused(0, 0, Cause::Start));
    let mut state = load(&f.store);
    let page = FakePage::open(&f.page);
    state.update(Message::StepSimulation(1));
    let seq = page.command().seq;
    let ftr = get_project_root().unwrap().join("examples/my_db.ftr");
    load_over(&mut state, &ftr);
    assert!(state.svcd_live.is_none());
    let c = wait_command(&page, 2000, |c| c.seq != seq);
    assert_eq!(
        (c.cmd, c.seq),
        (SVCD_CTL_RUN, seq + 1),
        "our lease ends with us"
    );
}

// --- what the run records (a writer that can select) ---

/// The store variable of `path` ("t1.q[7:0]") in the example store
fn unit_of(path: &str) -> u32 {
    let store =
        svcd::Store::open(get_project_root().unwrap().join("examples/svcd/types.svcd")).unwrap();
    let names = store.names().unwrap();
    names
        .iter()
        .find(|(p, _, _)| p == path)
        .unwrap_or_else(|| panic!("{path} not in {names:?}"))
        .1
}

/// The number of store variables of the example store
fn units() -> u32 {
    let store =
        svcd::Store::open(get_project_root().unwrap().join("examples/svcd/types.svcd")).unwrap();
    store.names().unwrap().iter().map(|n| n.1).max().unwrap() + 1
}

/// `st` with a writer that can select, `unrecorded` not recorded
fn selecting(st: FakeStatus, unrecorded: &[&str]) -> FakeStatus {
    FakeStatus {
        units: units(),
        unrecorded: unrecorded.iter().map(|p| unit_of(p)).collect(),
        ..st
    }
}

fn var(path: &str) -> crate::wave_container::VariableRef {
    use crate::wave_container::VariableRefExt;
    crate::wave_container::VariableRef::from_hierarchy_string(path)
}

fn scope(path: &str) -> crate::wave_container::ScopeRef {
    use crate::wave_container::ScopeRefExt;
    crate::wave_container::ScopeRef::from_hierarchy_string(path)
}

fn mark(state: &SystemState, path: &str) -> Option<crate::wave_container::RecordMark> {
    state
        .user
        .waves
        .as_ref()?
        .inner
        .as_waves()?
        .recording_mark(&var(path))
}

/// The variables wanted on `page`, as a bit per store variable
fn wanted(page: &FakePage) -> Vec<bool> {
    (0..units()).map(|u| page.wanted(u)).collect()
}

fn all_but(paths: &[&str]) -> Vec<bool> {
    let off: Vec<u32> = paths.iter().map(|p| unit_of(p)).collect();
    (0..units()).map(|u| !off.contains(&u)).collect()
}

#[test]
fn set_recording_sends_the_store_variables_and_marks_follow() {
    let _rt = runtime();
    let f = fixture(&selecting(paused(40 * NS, 40 * NS, Cause::Pause), &[]));
    let mut state = load(&f.store);
    let page = FakePage::open(&f.page);
    let i = info(&state).unwrap();
    assert!(i.can_record);
    assert_eq!(i.recording, Some((units(), units())));
    // (all recorded: the label stays short; the hover says it)
    assert_eq!(
        i.label(|t| t.to_string()),
        format!("Paused at {} (pause)", 40 * NS)
    );
    assert!(
        i.recording_text()
            .unwrap()
            .starts_with(&format!("Recording {0} of {0} variables", units()))
    );
    assert_eq!(
        mark(&state, "t1.q"),
        Some(crate::wave_container::RecordMark {
            recorded: true,
            wanted: true,
            since: None
        })
    );

    let g0 = page.sel_gen();
    state.update(Message::SetRecording {
        variables: vec![var("t1.q"), var("t1.r")],
        recorded: false,
    });
    assert_eq!(page.sel_gen(), g0 + 1);
    assert_eq!(wanted(&page), all_but(&["t1.q[7:0]", "t1.r"]));
    // asked for, not taken in yet: marked, not dimmed for nothing
    let m = mark(&state, "t1.q").unwrap();
    assert!(m.recorded && !m.wanted && m.is_off());
    assert!(m.text(|t| t.to_string()).unwrap().contains("asked for"));

    // the writer takes it in at 40 ns
    page.apply_selection(40 * NS);
    state.update(Message::SimulationChanged);
    let m = mark(&state, "t1.q").unwrap();
    assert_eq!(
        m,
        crate::wave_container::RecordMark {
            recorded: false,
            wanted: false,
            since: Some(BigUint::from(40 * NS))
        }
    );
    assert_eq!(
        m.text(|t| format!("{t} fs")).unwrap(),
        format!(
            "Not recorded since {} fs: {}",
            40 * NS,
            crate::wave_container::UNRECORDED_SHOWN
        )
    );
    assert!(mark(&state, "t1.i").is_some_and(|m| !m.is_off()));
    let i = info(&state).unwrap();
    let n = units();
    assert_eq!(i.recording, Some((n - 2, n)));
    assert!(
        i.label(|t| t.to_string())
            .ends_with(&format!(" \u{b7} recording {} of {n}", n - 2))
    );

    // an alias is the same store variable: t1.u.clk is t1.clk
    state.update(Message::SetScopeRecording {
        scope: scope("t1.u"),
        recursive: false,
        recorded: false,
    });
    assert_eq!(
        wanted(&page),
        all_but(&[
            "t1.q[7:0]",
            "t1.r",
            "t1.clk",
            "t1.u.q[7:0]",
            "t1.u.cnt[7:0]"
        ])
    );
    page.apply_selection(60 * NS);
    state.update(Message::SimulationChanged);
    assert!(mark(&state, "t1.clk").is_some_and(|m| !m.recorded));
    // (seen to stop at 60 ns; t1.q still since 40 ns)
    assert_eq!(
        mark(&state, "t1.u.cnt").unwrap().since,
        Some(BigUint::from(60 * NS))
    );
    assert_eq!(
        mark(&state, "t1.q").unwrap().since,
        Some(BigUint::from(40 * NS))
    );

    // recursive from the top: everything again
    state.update(Message::SetScopeRecording {
        scope: scope("t1"),
        recursive: true,
        recorded: true,
    });
    assert_eq!(wanted(&page), vec![true; units() as usize]);
    page.apply_selection(80 * NS);
    state.update(Message::SimulationChanged);
    assert!(mark(&state, "t1.q").is_some_and(|m| m.recorded && m.since.is_none()));
    assert_eq!(info(&state).unwrap().recording, Some((n, n)));

    // a scope without recursion leaves the scopes under it
    state.update(Message::SetScopeRecording {
        scope: scope("t1"),
        recursive: false,
        recorded: false,
    });
    let w = wanted(&page);
    assert!(!w[unit_of("t1.i") as usize] && !w[unit_of("t1.clk") as usize]);
    assert!(w[unit_of("t1.u.cnt[7:0]") as usize]);
}

#[test]
fn recording_commands_parse_and_are_listed_only_where_they_apply() {
    let _rt = runtime();
    let f = fixture(&selecting(paused(0, 0, Cause::Start), &[]));
    let state = load(&f.store);
    match parse(&state, "record_variable t1.q") {
        Some(Message::SetRecording {
            variables,
            recorded: true,
        }) => assert_eq!(variables, vec![var("t1.q")]),
        m => panic!("record_variable: {m:?}"),
    }
    match parse(&state, "stop_recording_variable t1.u.cnt") {
        Some(Message::SetRecording {
            variables,
            recorded: false,
        }) => assert_eq!(variables, vec![var("t1.u.cnt")]),
        m => panic!("stop_recording_variable: {m:?}"),
    }
    for (cmd, rec, recursive) in [
        ("record_scope", true, false),
        ("record_scope_recursive", true, true),
        ("stop_recording_scope", false, false),
        ("stop_recording_scope_recursive", false, true),
    ] {
        match parse(&state, &format!("{cmd} t1.u")) {
            Some(Message::SetScopeRecording {
                scope: s,
                recursive: r,
                recorded,
            }) => {
                assert_eq!((s, r, recorded), (scope("t1.u"), recursive, rec), "{cmd}");
            }
            m => panic!("{cmd}: {m:?}"),
        }
    }

    let listed = |state: &SystemState| match get_parser(state) {
        crate::fzcmd::Command::NonTerminal(_, words, _) => [
            "record_variable",
            "stop_recording_variable",
            "record_scope",
            "record_scope_recursive",
            "stop_recording_scope",
            "stop_recording_scope_recursive",
        ]
        .iter()
        .map(|c| words.iter().any(|w| w == c))
        .collect::<Vec<_>>(),
        crate::fzcmd::Command::Terminal(_) => vec![],
    };
    assert_eq!(listed(&state), vec![true; 6]);
    // running too
    let f = fixture(&selecting(FakeStatus::default(), &[]));
    assert_eq!(listed(&load(&f.store)), vec![true; 6]);
    // not: a writer that cannot select, another user's run, another
    // host's, an ended one
    for st in [
        paused(0, 0, Cause::Start),
        selecting(
            FakeStatus {
                read_only: true,
                ..Default::default()
            },
            &[],
        ),
        selecting(
            FakeStatus {
                host: Some("elsewhere".into()),
                ..Default::default()
            },
            &[],
        ),
        selecting(
            FakeStatus {
                state: RunState::Closed,
                cause: Some(Cause::Finished),
                t: 200 * NS,
                t_hold: 200 * NS,
                ..Default::default()
            },
            &[],
        ),
        selecting(
            FakeStatus {
                stopping: true,
                ..Default::default()
            },
            &[],
        ),
    ] {
        let f = fixture(&st);
        let state = load(&f.store);
        assert_eq!(listed(&state), vec![false; 6], "{st:?}");
    }
}

#[test]
fn recording_is_not_offered_without_select_read_only_or_remote() {
    let _rt = runtime();
    for (st, why) in [
        (
            paused(0, 0, Cause::Start),
            Some("This writer (nvc) cannot select what it records"),
        ),
        (
            selecting(
                FakeStatus {
                    read_only: true,
                    ..Default::default()
                },
                &["t1.q[7:0]"],
            ),
            Some("The run is another user's: status only"),
        ),
        (
            selecting(
                FakeStatus {
                    host: Some("elsewhere".into()),
                    ..Default::default()
                },
                &[],
            ),
            None,
        ),
    ] {
        let f = fixture(&st);
        let mut state = load(&f.store);
        state.update(Message::AddVariables(vec![var("t1.q")]));
        wait_loaded(&mut state);
        let i = info(&state).unwrap();
        assert!(!i.can_record, "{st:?}");
        if let Some(why) = why {
            assert_eq!(i.why_not_record.as_deref(), Some(why));
        }
        assert!(!state.can_record());
        assert_eq!(
            state.recording_menu(crate::displayed_item_tree::VisibleItemIndex(0)),
            None
        );
        // a message anyway (WCP, a command file): nothing sent
        let page = FakePage::open(&f.page);
        let g0 = page.sel_gen();
        state.update(Message::SetRecording {
            variables: vec![var("t1.q")],
            recorded: false,
        });
        assert_eq!(page.sel_gen(), g0, "{st:?}");
    }
    // An ended run and a stopping one: libsvcd would take the selection
    // (it checks the handle, not the run's state), so here only Surfer's
    // guard keeps want[] as it is
    for st in [
        selecting(
            FakeStatus {
                state: RunState::Closed,
                cause: Some(Cause::Finished),
                t: 200 * NS,
                t_hold: 200 * NS,
                ..Default::default()
            },
            &[],
        ),
        selecting(
            FakeStatus {
                stopping: true,
                ..Default::default()
            },
            &[],
        ),
    ] {
        let f = fixture(&st);
        let mut state = load(&f.store);
        assert!(!state.can_record(), "{st:?}");
        let page = FakePage::open(&f.page);
        let g0 = page.sel_gen();
        state.update(Message::SetRecording {
            variables: vec![var("t1.q")],
            recorded: false,
        });
        state.update(Message::SetScopeRecording {
            scope: scope("t1"),
            recursive: true,
            recorded: false,
        });
        assert_eq!(page.sel_gen(), g0, "{st:?}");
        assert_eq!(wanted(&page), vec![true; units() as usize], "{st:?}");
    }

    // another user's run: what it records is still shown
    let f = fixture(&selecting(
        FakeStatus {
            read_only: true,
            ..Default::default()
        },
        &["t1.q[7:0]"],
    ));
    let state = load(&f.store);
    assert_eq!(
        info(&state).unwrap().recording,
        Some((units() - 1, units()))
    );
    assert!(mark(&state, "t1.q").is_some_and(|m| !m.recorded));
}

#[test]
fn the_item_menu_acts_on_the_selection_with_what_applies() {
    use crate::displayed_item_tree::VisibleItemIndex;
    use crate::svcd_live::RecordingMenu;
    let _rt = runtime();
    let f = fixture(&selecting(
        paused(40 * NS, 40 * NS, Cause::Pause),
        &["t1.r"],
    ));
    let mut state = load(&f.store);
    state.update(Message::AddVariables(vec![
        var("t1.q"),
        var("t1.r"),
        var("t1.i"),
    ]));
    state.update(Message::AddDivider(Some("d".into()), None));
    wait_loaded(&mut state);
    let page = FakePage::open(&f.page);

    // one variable, not in the selection: it alone
    assert_eq!(
        state.recording_menu(VisibleItemIndex(0)),
        Some(RecordingMenu {
            variables: vec![var("t1.q")],
            offer_stop: true,
            offer_record: false,
        })
    );
    assert_eq!(
        state.recording_menu(VisibleItemIndex(1)),
        Some(RecordingMenu {
            variables: vec![var("t1.r")],
            offer_stop: false,
            offer_record: true,
        })
    );
    // not a variable
    assert_eq!(state.recording_menu(VisibleItemIndex(3)), None);

    // the clicked one is in the selection: the selected variables
    state.update(Message::SetItemSelected(VisibleItemIndex(0), true));
    state.update(Message::SetItemSelected(VisibleItemIndex(1), true));
    state.update(Message::SetItemSelected(VisibleItemIndex(3), true));
    let menu = state.recording_menu(VisibleItemIndex(1)).unwrap();
    assert_eq!(menu.variables, vec![var("t1.q"), var("t1.r")]);
    assert!(menu.offer_stop && menu.offer_record);
    // ... and not in it: the clicked one
    let menu = state.recording_menu(VisibleItemIndex(2)).unwrap();
    assert_eq!(menu.variables, vec![var("t1.i")]);

    // Stop recording on the selection: both off (t1.r was already)
    state.update(Message::SetRecording {
        variables: state.recording_menu(VisibleItemIndex(0)).unwrap().variables,
        recorded: false,
    });
    assert_eq!(wanted(&page), all_but(&["t1.q[7:0]", "t1.r"]));
    // Record on t1.r alone
    state.update(Message::SetRecording {
        variables: vec![var("t1.r")],
        recorded: true,
    });
    assert_eq!(wanted(&page), all_but(&["t1.q[7:0]"]));
}

// A run that selected v3 and v5 out at 40 ns and v3 back at 100 ns
// (libsvcd's select fixture), paused at its end: v5, not recorded, is
// dimmed and marked in both lists, and drawn undefined from 50 ns on.
#[test]
fn svcd_live_unrecorded() {
    use crate::tests::snapshot::render_and_compare;
    use crate::wave_container::{ScopeRef, ScopeRefExt};
    const EXAMPLE: &str = "examples/svcd/select.svcd";
    let store = svcd::Store::open(get_project_root().unwrap().join(EXAMPLE)).unwrap();
    let names = store.names().unwrap();
    let units = names.iter().map(|n| n.1).max().unwrap() + 1;
    let v5 = names.iter().find(|n| n.0 == "top.v5").unwrap().1;
    render_and_compare(&Utf8PathBuf::from("svcd_live_unrecorded"), move || {
        let f = fixture_of(
            EXAMPLE,
            &FakeStatus {
                unit: (1, -9),
                units,
                unrecorded: vec![v5],
                ..paused(290, 290, Cause::Pause)
            },
        );
        let mut state = load(&f.store);
        std::mem::forget(f);
        state.update(Message::SetOverviewVisible(false));
        state.update(Message::CloseOpenSiblingStateFileDialog {
            load_state: false,
            do_not_show_again: true,
        });
        state.update(Message::SetActiveScope(Some(
            crate::wave_data::ScopeType::WaveScope(ScopeRef::from_strs(&["top"])),
        )));
        state.update(Message::AddScope(ScopeRef::from_strs(&["top"]), false));
        wait_loaded(&mut state);
        assert!(mark(&state, "top.v5").is_some_and(|m| m.is_off()));
        assert!(mark(&state, "top.v3").is_some_and(|m| !m.is_off()));
        state
    });
}

#[test]
fn not_recorded_since_is_left_unknown_after_several_selections_at_once() {
    let _rt = runtime();
    let f = fixture(&selecting(paused(40 * NS, 40 * NS, Cause::Pause), &[]));
    let mut state = load(&f.store);
    let page = FakePage::open(&f.page);
    // two selections of another controller (the CLI), taken in at two
    // steps before Surfer looks again
    let other = svcd::ctl::control(&f.store).local().unwrap().clone();
    other.select(&[unit_of("t1.q[7:0]")], false).unwrap();
    page.apply_selection(40 * NS);
    other.select(&[unit_of("t1.r")], false).unwrap();
    page.apply_selection(60 * NS);
    state.update(Message::SimulationChanged);
    // (t1.q stopped at 40 ns, not 60 ns: not known here)
    for v in ["t1.q", "t1.r"] {
        let m = mark(&state, v).unwrap();
        assert!(!m.recorded && m.since.is_none(), "{v}: {m:?}");
        assert_eq!(
            m.text(|t| t.to_string()).unwrap(),
            format!("Not recorded: {}", crate::wave_container::UNRECORDED_SHOWN)
        );
    }
    // one taken in alone: known
    state.update(Message::SetRecording {
        variables: vec![var("t1.i")],
        recorded: false,
    });
    page.apply_selection(80 * NS);
    state.update(Message::SimulationChanged);
    assert_eq!(
        mark(&state, "t1.i").unwrap().since,
        Some(BigUint::from(80 * NS))
    );
    // several taken in at one step (paused): that step
    state.update(Message::SetRecording {
        variables: vec![var("t1.clk")],
        recorded: false,
    });
    state.update(Message::SetRecording {
        variables: vec![var("t1.u.cnt")],
        recorded: false,
    });
    page.apply_selection(80 * NS);
    state.update(Message::SimulationChanged);
    assert_eq!(
        mark(&state, "t1.clk").unwrap().since,
        Some(BigUint::from(80 * NS))
    );
    assert_eq!(
        mark(&state, "t1.u.cnt").unwrap().since,
        Some(BigUint::from(80 * NS))
    );
    assert_eq!(mark(&state, "t1.q").unwrap().since, None);
}

#[test]
fn a_new_run_over_the_store_does_not_inherit_not_recorded_times() {
    let _rt = runtime();
    let f = fixture(&selecting(paused(40 * NS, 40 * NS, Cause::Pause), &[]));
    let mut state = load(&f.store);
    let page = FakePage::open(&f.page);
    state.update(Message::SetRecording {
        variables: vec![var("t1.q")],
        recorded: false,
    });
    page.apply_selection(40 * NS);
    state.update(Message::SimulationChanged);
    assert_eq!(
        mark(&state, "t1.q").unwrap().since,
        Some(BigUint::from(40 * NS))
    );
    // the same run looked at again keeps it
    state.update(Message::ReloadWaveform(true));
    wait_loaded(&mut state);
    assert_eq!(
        mark(&state, "t1.q").unwrap().since,
        Some(BigUint::from(40 * NS))
    );

    // a new run over the store that never recorded t1.q (SVCD_RECORD
    // narrow): not recorded, since when not known
    drop(page);
    let before = state.svcd_live.as_ref().unwrap().control().unwrap();
    fake_control(
        &f.store,
        &selecting(paused(10 * NS, 10 * NS, Cause::Start), &["t1.q[7:0]"]),
    );
    state.update(Message::ReloadWaveform(true));
    // (the reload's header, then its body)
    let start = Instant::now();
    while state
        .svcd_live
        .as_ref()
        .unwrap()
        .control()
        .is_some_and(|c| svcd::Control::ptr_eq(&c, &before))
    {
        state.handle_async_messages();
        assert!(start.elapsed() < Duration::from_secs(10), "no reprobe");
        std::thread::sleep(Duration::from_millis(1));
    }
    wait_loaded(&mut state);
    drop(before);
    let m = mark(&state, "t1.q").unwrap();
    assert!(!m.recorded && m.since.is_none(), "{m:?}");
}

#[test]
fn the_scope_menu_offers_what_applies() {
    use crate::svcd_live::ScopeRecordingMenu;
    let _rt = runtime();
    let f = fixture(&selecting(paused(40 * NS, 40 * NS, Cause::Pause), &[]));
    let mut state = load(&f.store);
    let page = FakePage::open(&f.page);
    // all recorded: Stop recording only; t1 has t1.u under it, t1.u
    // nothing (no recursive entry)
    assert_eq!(
        state.scope_recording_menu(&scope("t1")),
        Some(ScopeRecordingMenu {
            entries: vec![(false, true, false), (true, true, false)]
        })
    );
    assert_eq!(
        state.scope_recording_menu(&scope("t1.u")),
        Some(ScopeRecordingMenu {
            entries: vec![(false, true, false)]
        })
    );
    // t1.u off (asked for is enough): t1 offers both recursively, Stop
    // only for its own variables except t1.clk (an alias of t1.u.clk)
    state.update(Message::SetScopeRecording {
        scope: scope("t1.u"),
        recursive: false,
        recorded: false,
    });
    assert_eq!(
        state.scope_recording_menu(&scope("t1.u")),
        Some(ScopeRecordingMenu {
            entries: vec![(false, false, true)]
        })
    );
    assert_eq!(
        state.scope_recording_menu(&scope("t1")),
        Some(ScopeRecordingMenu {
            entries: vec![(false, true, true), (true, true, true)]
        })
    );
    page.apply_selection(40 * NS);
    state.update(Message::SimulationChanged);
    assert_eq!(
        state.scope_recording_menu(&scope("t1.u")),
        Some(ScopeRecordingMenu {
            entries: vec![(false, false, true)]
        })
    );
    // nothing offered where recording cannot be changed
    let f = fixture(&paused(0, 0, Cause::Start));
    assert_eq!(load(&f.store).scope_recording_menu(&scope("t1")), None);
}
