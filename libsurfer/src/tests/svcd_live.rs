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
fn spectrum_mark_commands_parse() {
    use crate::spectrum::SpectrumMark;
    let _rt = runtime();
    let f = fixture(&paused(0, 0, Cause::Start));
    let state = load(&f.store);
    match parse(&state, "spectrum_mark A 2.402GHz") {
        Some(Message::SpectrumSetMark(0, Some(SpectrumMark { hz, series: None }))) => {
            assert_eq!(hz, 2.402e9);
        }
        m => panic!("{m:?}"),
    }
    match parse(&state, "spectrum_mark B 1MHz OUT (rc_ac.raw)") {
        Some(Message::SpectrumSetMark(
            1,
            Some(SpectrumMark {
                hz,
                series: Some(s),
            }),
        )) => {
            assert_eq!((hz, s.as_str()), (1e6, "OUT (rc_ac.raw)"));
        }
        m => panic!("{m:?}"),
    }
    assert!(matches!(
        parse(&state, "spectrum_mark b off"),
        Some(Message::SpectrumSetMark(1, None))
    ));
    assert!(parse(&state, "spectrum_mark C 1MHz").is_none());
    assert!(parse(&state, "spectrum_mark A fast").is_none());
}

#[test]
fn spectrum_bode_commands_parse() {
    let _rt = runtime();
    let f = fixture(&paused(0, 0, Cause::Start));
    let state = load(&f.store);
    match parse(&state, "spectrum_ratio_add loop1.raw -o f") {
        Some(Message::SpectrumRatioAdd {
            table,
            num,
            den,
            negate: true,
            plot: None,
        }) => assert_eq!(
            (table.as_str(), num.as_str(), den.as_str()),
            ("loop1.raw", "o", "f")
        ),
        m => panic!("{m:?}"),
    }
    match parse(&state, "spectrum_ratio_remove pac1.raw out[0] vc[0] 2") {
        Some(Message::SpectrumRatioRemove {
            num,
            den,
            negate: false,
            plot: Some(1),
            ..
        }) => assert_eq!((num.as_str(), den.as_str()), ("out[0]", "vc[0]")),
        m => panic!("{m:?}"),
    }
    assert!(parse(&state, "spectrum_ratio_add loop1.raw - f").is_none());
    assert!(parse(&state, "spectrum_ratio_add loop1.raw o").is_none());
    assert!(parse(&state, "spectrum_ratio_add loop1.raw o f 0").is_none());
    assert!(matches!(
        parse(&state, "spectrum_margins on"),
        Some(Message::SpectrumSetMargins(true))
    ));
    assert!(matches!(
        parse(&state, "spectrum_y bode"),
        Some(Message::SpectrumSetY(crate::spectrum::YAxis::Bode))
    ));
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
    // (the page and store stay for the drawing, and go with it)
    let kept = std::cell::RefCell::new(Vec::new());
    let kept = &kept;
    render_and_compare(&Utf8PathBuf::from(name), move || {
        let f = fixture(&st);
        let mut state = load(&f.store);
        kept.borrow_mut().push(f);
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
    // (the page and store stay for the drawing, and go with it)
    let kept = std::cell::RefCell::new(Vec::new());
    let kept = &kept;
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
        kept.borrow_mut().push(f);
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

// ---------------------------------------------------------------------
// Stores with real signals made of levels and level + slope events
// (libsvcd's `ams_gen` fixtures, examples/svcd/ams-*.svcd), and their view
// unit: the unit of a store's time table, which is not the unit its header
// declares and can get finer while the run is followed.

use crate::displayed_item::{AnalogRenderStyle, DisplayedFieldRef};
use crate::tests::analog_slope::program::{
    Drawn, add_analog, entry_of, frame, frame_and_bounds, last_sample, settle, text_of,
};
use crate::time::{TimeScale, TimeUnit};

/// A run that has got as far as the first `segments` segments of an example
/// store: a copy of those, with a manifest that names no more
struct Growing {
    _dir: tempfile::TempDir,
    store: PathBuf,
    example: PathBuf,
}

impl Growing {
    fn new(example: &str, segments: usize) -> Self {
        let example = get_project_root().unwrap().join(example);
        let dir = tempfile::tempdir().unwrap();
        let store = dir.path().join("live.svcd");
        std::fs::create_dir(&store).unwrap();
        std::fs::copy(example.join("schema"), store.join("schema")).unwrap();
        for seg in 0..segments {
            let name = format!("{seg:06}.seg");
            std::fs::copy(example.join(&name), store.join(&name)).unwrap();
        }
        let manifest = std::fs::read_to_string(example.join("manifest")).unwrap();
        let so_far: Vec<&str> = manifest.lines().take(segments).collect();
        assert_eq!(so_far.len(), segments);
        std::fs::write(store.join("manifest"), so_far.join("\n") + "\n").unwrap();
        Self {
            _dir: dir,
            store,
            example,
        }
    }

    /// The run arrives as far as its first `segments` segments
    fn to(&self, segments: usize) {
        let manifest = std::fs::read_to_string(self.example.join("manifest")).unwrap();
        let so_far: Vec<&str> = manifest.lines().take(segments).collect();
        for seg in 0..so_far.len() {
            let name = format!("{seg:06}.seg");
            if !self.store.join(&name).exists() {
                std::fs::copy(self.example.join(&name), self.store.join(&name)).unwrap();
            }
        }
        std::fs::write(self.store.join("manifest"), so_far.join("\n") + "\n").unwrap();
    }

    /// The rest of the run arrives
    fn rest(&self) {
        let mut names: Vec<_> = std::fs::read_dir(&self.example)
            .unwrap()
            .map(|e| e.unwrap().file_name())
            .filter(|name| name != "schema" && name != "manifest")
            .collect();
        names.sort();
        for name in names {
            if !self.store.join(&name).exists() {
                std::fs::copy(self.example.join(&name), self.store.join(&name)).unwrap();
            }
        }
        std::fs::copy(self.example.join("manifest"), self.store.join("manifest")).unwrap();
    }
}

/// Nothing but the waveform area on screen
fn waves_only(state: &mut SystemState) {
    for msg in [
        Message::SetMenuVisible(false),
        Message::SetSidePanelVisible(false),
        Message::SetToolbarVisible(false),
        Message::SetOverviewVisible(false),
        Message::CloseOpenSiblingStateFileDialog {
            load_state: false,
            do_not_show_again: true,
        },
    ] {
        state.update(msg);
    }
    state.user.show_statusbar = Some(false);
}

fn example(path: &str) -> PathBuf {
    get_project_root().unwrap().join(path)
}

/// The unit of the time axis
fn timescale(state: &SystemState) -> TimeScale {
    state
        .user
        .waves
        .as_ref()
        .unwrap()
        .inner
        .metadata()
        .timescale
}

fn unit_is(state: &SystemState, unit: TimeUnit) -> bool {
    let ts = timescale(state);
    ts.unit == unit && ts.multiplier.unwrap_or(1) == 1
}

fn cursor(state: &SystemState) -> Option<BigInt> {
    state.user.waves.as_ref().unwrap().cursor.clone()
}

fn marker(state: &SystemState, id: u8) -> Option<BigInt> {
    state.user.waves.as_ref().unwrap().markers.get(&id).cloned()
}

fn max_time(state: &SystemState) -> Option<BigInt> {
    state.user.waves.as_ref().unwrap().max_timestamp()
}

/// What the value column says of `top.<name>` (a displayed variable) with
/// the cursor where it is
fn value_text(state: &SystemState, name: &str) -> Option<String> {
    let waves = state.user.waves.as_ref().unwrap();
    let want = var(&format!("top.{name}"));
    let item = waves
        .displayed_items
        .iter()
        .find_map(|(id, item)| match item {
            crate::displayed_item::DisplayedItem::Variable(v) if v.variable_ref == want => {
                Some(*id)
            }
            _ => None,
        })?;
    let field: DisplayedFieldRef = item.into();
    let at = waves.cursor.as_ref()?.to_biguint()?;
    state.get_variable_value(waves, &field, Some(&at))
}

/// Follows the store on screen until the whole run (as far as `end`, in
/// ticks of the time table) and its signals are in
fn follow_to(state: &mut SystemState, end: u64) {
    let start = Instant::now();
    loop {
        // (a follow under way reads again when it is asked once more)
        assert!(state.svcd_follow(), "the store on screen is followed");
        state.handle_async_messages();
        state.handle_batch_commands();
        if state.waves_fully_loaded() && max_time(state) == Some(BigInt::from(end)) {
            break;
        }
        assert!(
            start.elapsed() < Duration::from_secs(20),
            "follow timed out at {:?}",
            max_time(state)
        );
        std::thread::sleep(Duration::from_millis(1));
    }
    wait_loaded(state);
}

const PS_US: u64 = 1_000_000; // ps in a microsecond
const NS_MS: u64 = 1_000_000; // ns in a millisecond
const AS_MS: u64 = 1_000_000_000_000_000; // as in a millisecond

/// 8.5 on a store with slopes: an analog row of a run that is followed in
/// place has the samples that arrive, is drawn in every frame on the way,
/// and nothing else is thrown away for it.
#[test]
fn analog_row_follows_a_growing_store() {
    let _rt = runtime();
    // the triangle (unit 1 ps) as far as its third segment: steps to 22 us
    let run = Growing::new("examples/svcd/ams-tri.svcd", 3);
    let mut state = load(&run.store);
    waves_only(&mut state);
    assert!(unit_is(&state, TimeUnit::PicoSeconds));
    assert_eq!(max_time(&state), Some(BigInt::from(22 * PS_US)));
    let item = add_analog(&mut state, "tri", AnalogRenderStyle::Step);
    settle(&mut state);
    let first = entry_of(&state, item).unwrap();
    assert_eq!(last_sample(&first), 22 * PS_US);
    let before = frame_and_bounds(&mut state).1.unwrap();
    let (cache_generation, view_exp) = {
        let waves = state.user.waves.as_ref().unwrap();
        (waves.cache_generation, waves.view_exp)
    };
    assert_eq!(view_exp, Some(-12));

    // the rest of the run arrives (to step 40, ended at 50 us)
    run.rest();
    assert!(state.svcd_follow(), "the store on screen is followed");
    let start = Instant::now();
    let mut frames = 0;
    let mut drawn_for = Vec::new();
    loop {
        let (seen, bounds) = frame_and_bounds(&mut state);
        frames += 1;
        // no frame on the way says "Building"
        assert_eq!(seen, Some(Drawn::Ready), "frame {frames}");
        drawn_for.push(bounds.unwrap());
        let waves = state.user.waves.as_ref().unwrap();
        if waves.signal_generation > 0 && state.waves_fully_loaded() && state.analog_caches_ready()
        {
            break;
        }
        assert!(
            start.elapsed() < Duration::from_secs(20),
            "follow timed out"
        );
        std::thread::sleep(Duration::from_millis(1));
    }

    // the row has the samples of the whole run
    let second = entry_of(&state, item).unwrap();
    assert!(!std::sync::Arc::ptr_eq(&first, &second));
    assert_eq!(last_sample(&second), 40 * PS_US);
    let waves = state.user.waves.as_ref().unwrap();
    assert_eq!(second.signal_generation, waves.signal_generation);
    assert!(waves.inflight_caches.is_empty());
    // the run ended at 50 us: its last step, which no value changed in
    assert_eq!(waves.max_timestamp(), Some(BigInt::from(50 * PS_US)));
    // followed in place, in the unit it had: nothing was rescaled, and the
    // list of all variables (keyed by this) was not rebuilt
    assert_eq!(waves.cache_generation, cache_generation);
    assert_eq!(waves.view_exp, Some(-12));
    // no frame on the way was scaled for more than the signal ever is: the
    // old cache's last ramp is not run on over what arrived
    let whole = second.get().unwrap();
    let at_end = whole.value_at(50 * PS_US).unwrap();
    let (low, high) = (whole.global_min.min(at_end), whole.global_max.max(at_end));
    assert!(before.within(low, high), "{before:?} in {low} .. {high}");
    for (frame, bounds) in drawn_for.iter().enumerate() {
        assert!(bounds.within(low, high), "frame {frame}: {bounds:?}");
    }
    // and a frame later nothing more is asked for
    assert_eq!(frame(&mut state), Some(Drawn::Ready));
    assert!(std::sync::Arc::ptr_eq(
        &second,
        &entry_of(&state, item).unwrap()
    ));
    assert!(state.analog_caches_ready());
}

/// 8.6: a run that gets a segment in a finer unit.  The burst fixture is
/// written in ns, then has four segments in as, then ns again; a store has
/// one unit for its whole time table, the finest, so a run followed past
/// 4 ms goes from ns ticks to as ticks.  Every tick Surfer keeps follows.
#[test]
fn view_unit_change_rescales_the_cursor() {
    let _rt = runtime();
    // phase A only: levels at 0, 1, 2, 3, 4 ms, in ns
    let run = Growing::new("examples/svcd/ams-burst.svcd", 1);
    let running = |t: u64| FakeStatus {
        unit: (1, -9),
        t,
        ..Default::default()
    };
    let page = FakePage::open(&fake_control(&run.store, &running(4 * NS_MS)));
    let mut state = load(&run.store);
    waves_only(&mut state);
    assert!(unit_is(&state, TimeUnit::NanoSeconds));
    assert_eq!(max_time(&state), Some(BigInt::from(4 * NS_MS)));
    assert_eq!(
        info(&state).unwrap().at,
        Some(BigUint::from(4 * NS_MS)),
        "the toolbar's time"
    );

    let item = add_analog(&mut state, "v", AnalogRenderStyle::Step);
    settle(&mut state);
    state.update(Message::CursorSet(BigInt::from(2 * NS_MS)));
    state.update(Message::SetMarker {
        id: 1,
        time: BigInt::from(2 * NS_MS),
    });
    state.update(Message::SetMarker {
        id: 2,
        time: BigInt::from(3 * NS_MS + 1),
    });
    // (the undo steps so far: the last has marker 1 where it is and no
    // marker 2 ...
    let steps = state.undo_stack.len();
    assert!(steps >= 2, "{steps}");
    // ... and a redo step: marker 1 moved and moved back)
    state.update(Message::SetMarker {
        id: 1,
        time: BigInt::from(NS_MS),
    });
    state.update(Message::Undo(1));
    assert_eq!((state.undo_stack.len(), state.redo_stack.len()), (steps, 1));
    assert_eq!(cursor(&state), Some(BigInt::from(2 * NS_MS)));
    assert_eq!(marker(&state, 1), Some(BigInt::from(2 * NS_MS)));
    assert_eq!(value_text(&state, "v").as_deref(), Some("1"));
    // (a view of a part of the run: one that shows most of a run is put on
    // the whole of it when the run grows, whatever the unit)
    state.update(Message::ZoomToRange {
        start: BigInt::from(NS_MS + NS_MS / 2),
        end: BigInt::from(2 * NS_MS + NS_MS / 2),
        viewport_idx: 0,
    });
    let view_before = settled_edges(&mut state);
    assert_eq!(view_before, (1.5e6, 2.5e6));
    let cache_generation = state.user.waves.as_ref().unwrap().cache_generation;

    // the burst and the rest arrive: 2000 steps 250 as apart, then ns again
    run.rest();
    page.publish(&running(6 * NS_MS), true);
    follow_to(&mut state, 6 * AS_MS);

    // the time axis is in as, and the run ends at 6 ms of them
    assert!(unit_is(&state, TimeUnit::AttoSeconds));
    assert_eq!(state.user.waves.as_ref().unwrap().view_exp, Some(-18));
    assert_eq!(max_time(&state), Some(BigInt::from(6 * AS_MS)));
    assert_eq!(
        info(&state).unwrap().at,
        Some(BigUint::from(6 * AS_MS)),
        "the toolbar's time"
    );
    // the cursor and the markers are where they were, to the tick
    assert_eq!(cursor(&state), Some(BigInt::from(2 * AS_MS)));
    assert_eq!(marker(&state, 1), Some(BigInt::from(2 * AS_MS)));
    assert_eq!(
        marker(&state, 2),
        Some(BigInt::from(3 * AS_MS) + BigInt::from(1_000_000_000))
    );
    // and so is the value there, read from the signals loaded again
    assert_eq!(value_text(&state, "v").as_deref(), Some("1"));
    // the view shows the same stretch of time as before
    let view_after = settled_edges(&mut state);
    let as_per_ns = 1e9;
    assert!(
        (view_after.0 - view_before.0 * as_per_ns).abs() <= 1e-6 * view_after.1.abs()
            && (view_after.1 - view_before.1 * as_per_ns).abs() <= 1e-6 * view_after.1.abs(),
        "{view_before:?} ns, {view_after:?} as"
    );

    // the analog row: built again from the signals in the new ticks, never
    // drawn from the cache of the old ones
    let waves = state.user.waves.as_ref().unwrap();
    assert!(waves.cache_generation > cache_generation);
    settle(&mut state);
    let entry = entry_of(&state, item).unwrap();
    assert_eq!(last_sample(&entry), 6 * AS_MS);
    assert_eq!(
        entry.get().unwrap().query_at_time(2 * AS_MS).current,
        Some((2 * AS_MS, 1.0))
    );

    // a redo and two undos walk through steps saved in ns ticks
    state.update(Message::Redo(1));
    assert_eq!(marker(&state, 1), Some(BigInt::from(AS_MS)));
    state.update(Message::Undo(1));
    assert_eq!(marker(&state, 1), Some(BigInt::from(2 * AS_MS)));
    state.update(Message::Undo(1));
    assert_eq!(marker(&state, 1), Some(BigInt::from(2 * AS_MS)));
    assert_eq!(marker(&state, 2), None);
    assert_eq!(cursor(&state), Some(BigInt::from(2 * AS_MS)));

    // the run's own times (ns) come in as as ticks, and a time given to
    // it goes out in its units
    page.publish(
        &FakeStatus {
            unit: (1, -9),
            ..paused(6 * NS_MS, 7 * NS_MS, Cause::Until)
        },
        true,
    );
    state.update(Message::SimulationChanged);
    assert_eq!(
        info(&state).unwrap().at,
        Some(BigUint::from(7 * AS_MS)),
        "paused at"
    );
    assert_eq!(max_time(&state), Some(BigInt::from(7 * AS_MS)));
    state.update(Message::CursorSet(BigInt::from(8 * AS_MS + 999_999_999)));
    state.update(Message::RunSimulationToCursor);
    let c = page.command();
    assert_eq!((c.cmd, c.arg), (SVCD_CTL_UNTIL, 8 * NS_MS));
}

/// The same change of unit by a reload instead of a follow (autoreload, or
/// the store opened again): the cursor and markers of the waves shown
/// before are carried over in the ticks they were set in.
#[test]
fn a_reload_into_a_finer_unit_rescales_the_cursor() {
    let _rt = runtime();
    let run = Growing::new("examples/svcd/ams-burst.svcd", 1);
    let mut state = load(&run.store);
    waves_only(&mut state);
    state.update(Message::AddVariables(vec![var("top.v")]));
    wait_loaded(&mut state);
    state.update(Message::CursorSet(BigInt::from(2 * NS_MS)));
    state.update(Message::SetMarker {
        id: 1,
        time: BigInt::from(3 * NS_MS),
    });
    state.update(Message::ZoomToRange {
        start: BigInt::from(NS_MS),
        end: BigInt::from(3 * NS_MS),
        viewport_idx: 0,
    });
    let view_before = settled_edges(&mut state);
    assert_eq!(view_before, ((NS_MS) as f64, (3 * NS_MS) as f64));

    run.rest();
    state.update(Message::ReloadWaveform(true));
    let start = Instant::now();
    while !(state.waves_fully_loaded() && max_time(&state) == Some(BigInt::from(6 * AS_MS))) {
        state.handle_async_messages();
        state.handle_batch_commands();
        assert!(
            start.elapsed() < Duration::from_secs(20),
            "reload timed out"
        );
        std::thread::sleep(Duration::from_millis(1));
    }
    assert!(unit_is(&state, TimeUnit::AttoSeconds));
    assert_eq!(cursor(&state), Some(BigInt::from(2 * AS_MS)));
    assert_eq!(marker(&state, 1), Some(BigInt::from(3 * AS_MS)));
    assert_eq!(value_text(&state, "v").as_deref(), Some("1"));
    // the view is on the same two milliseconds
    let on_the_same = |state: &mut SystemState| {
        let view = settled_edges(state);
        assert!(
            (view.0 - AS_MS as f64).abs() < 1e-6 * AS_MS as f64
                && (view.1 - 3.0 * AS_MS as f64).abs() < 1e-6 * AS_MS as f64,
            "{view:?}"
        );
    };
    on_the_same(&mut state);

    // a reload of the store as it is changes nothing: what is carried over
    // is in as, though the header of the store says ns
    state.update(Message::ReloadWaveform(true));
    let start = Instant::now();
    while state.waves_fully_loaded() {
        state.handle_async_messages();
        state.handle_batch_commands();
        assert!(start.elapsed() < Duration::from_secs(20), "no reload");
        std::thread::sleep(Duration::from_millis(1));
    }
    wait_loaded(&mut state);
    assert!(unit_is(&state, TimeUnit::AttoSeconds));
    assert_eq!(state.user.waves.as_ref().unwrap().view_exp, Some(-18));
    assert_eq!(max_time(&state), Some(BigInt::from(6 * AS_MS)));
    assert_eq!(cursor(&state), Some(BigInt::from(2 * AS_MS)));
    assert_eq!(marker(&state, 1), Some(BigInt::from(3 * AS_MS)));
    on_the_same(&mut state);
}

/// A state file from before stores had view units, given at startup: its
/// ticks count the timescale of the store's header (ns here), and are
/// brought to the store's view unit when its body has come.
#[test]
fn a_state_without_a_unit_given_at_startup_counts_the_headers_timescale() {
    let _rt = runtime();
    // such a state: made on the run while it ticked in ns
    let run = Growing::new("examples/svcd/ams-burst.svcd", 1);
    let mut state = load(&run.store);
    state.update(Message::AddVariables(vec![var("top.v")]));
    wait_loaded(&mut state);
    state.update(Message::CursorSet(BigInt::from(3 * NS_MS)));
    state.update(Message::SetMarker {
        id: 1,
        time: BigInt::from(NS_MS),
    });
    let saved = state.encode_state().unwrap();
    let old = saved.replace("view_exp: Some(-9)", "view_exp: None");
    assert_ne!(old, saved);

    // Surfer started with that state on the complete store (as `main` does:
    // the state's waves are there before the file is loaded)
    for (text, what) in [(&old, "no unit"), (&saved, "ns")] {
        let restored: crate::state::UserState = ron::from_str(text).unwrap();
        let mut state = SystemState::new_default_config().unwrap();
        state.user.waves = restored.waves;
        let mut state = state.with_params(StartupParams {
            waves: Some(WaveSource::File(
                Utf8PathBuf::from_path_buf(example("examples/svcd/ams-burst.svcd")).unwrap(),
            )),
            ..Default::default()
        });
        wait_loaded(&mut state);
        assert!(unit_is(&state, TimeUnit::AttoSeconds), "{what}");
        assert_eq!(state.user.waves.as_ref().unwrap().view_exp, Some(-18));
        assert_eq!(cursor(&state), Some(BigInt::from(3 * AS_MS)), "{what}");
        assert_eq!(marker(&state, 1), Some(BigInt::from(AS_MS)), "{what}");
        assert_eq!(value_text(&state, "v").as_deref(), Some("1.5"), "{what}");
    }
}

/// A state saved while the run ticked in ns, applied to the store when it
/// is complete and ticks in as: `WaveData::view_exp` says what the saved
/// ticks are.
#[test]
fn a_state_saved_in_another_unit_is_rescaled_when_it_is_loaded() {
    let _rt = runtime();
    let run = Growing::new("examples/svcd/ams-burst.svcd", 1);
    let mut state = load(&run.store);
    waves_only(&mut state);
    state.update(Message::AddVariables(vec![var("top.v")]));
    wait_loaded(&mut state);
    state.update(Message::CursorSet(BigInt::from(2 * NS_MS)));
    state.update(Message::SetMarker {
        id: 1,
        time: BigInt::from(3 * NS_MS),
    });
    let saved = state.encode_state().unwrap();
    assert!(saved.contains("view_exp: Some(-9)"), "{saved}");
    let in_ns = saved.clone();

    // the whole run, in another Surfer: the state is taken in as a state
    // file is
    let mut state = load(&example("examples/svcd/ams-burst.svcd"));
    waves_only(&mut state);
    assert!(unit_is(&state, TimeUnit::AttoSeconds));
    let restored: crate::state::UserState = ron::from_str(&saved).unwrap();
    state.update(Message::LoadState(Box::new(restored), None));
    wait_loaded(&mut state);
    assert_eq!(state.user.waves.as_ref().unwrap().view_exp, Some(-18));
    assert_eq!(cursor(&state), Some(BigInt::from(2 * AS_MS)));
    assert_eq!(marker(&state, 1), Some(BigInt::from(3 * AS_MS)));
    assert_eq!(value_text(&state, "v").as_deref(), Some("1"));

    // and the other way (as ticks onto the run when it was in ns): rounded
    // down to the tick
    state.update(Message::CursorSet(
        BigInt::from(2 * AS_MS) + BigInt::from(1_999_999_999u64),
    ));
    let saved = state.encode_state().unwrap();
    assert!(saved.contains("view_exp: Some(-18)"), "{saved}");
    let mut state = load(&Growing::new("examples/svcd/ams-burst.svcd", 1).store);
    let restored: crate::state::UserState = ron::from_str(&saved).unwrap();
    state.update(Message::LoadState(Box::new(restored), None));
    wait_loaded(&mut state);
    assert!(unit_is(&state, TimeUnit::NanoSeconds));
    assert_eq!(cursor(&state), Some(BigInt::from(2 * NS_MS + 1)));
    assert_eq!(marker(&state, 1), Some(BigInt::from(3 * NS_MS)));

    // a state taken in while the store is still being read (its header is
    // in, its body is not: what unit it ticks in is not known yet) keeps its
    // own ticks until the body says
    let mut state = SystemState::new_default_config()
        .unwrap()
        .with_params(StartupParams {
            waves: Some(WaveSource::File(
                Utf8PathBuf::from_path_buf(example("examples/svcd/ams-burst.svcd")).unwrap(),
            )),
            ..Default::default()
        });
    let start = Instant::now();
    while state.user.waves.is_none() {
        state.handle_async_messages();
        state.handle_batch_commands();
        assert!(start.elapsed() < Duration::from_secs(10), "load timed out");
        std::thread::sleep(Duration::from_millis(1));
    }
    assert!(!state.user.waves.as_ref().unwrap().inner.body_loaded());
    let restored: crate::state::UserState = ron::from_str(&in_ns).unwrap();
    state.update(Message::LoadState(Box::new(restored), None));
    assert_eq!(state.user.waves.as_ref().unwrap().view_exp, Some(-9));
    assert_eq!(cursor(&state), Some(BigInt::from(2 * NS_MS)));
    wait_loaded(&mut state);
    assert!(unit_is(&state, TimeUnit::AttoSeconds));
    assert_eq!(state.user.waves.as_ref().unwrap().view_exp, Some(-18));
    assert_eq!(cursor(&state), Some(BigInt::from(2 * AS_MS)));
    assert_eq!(marker(&state, 1), Some(BigInt::from(3 * AS_MS)));
    assert_eq!(value_text(&state, "v").as_deref(), Some("1"));

    // a state from before there were view units (no `view_exp`) counts the
    // file's own timescale, which this store's header has as 1 ns
    let old = saved.replace("view_exp: Some(-18)", "view_exp: None");
    assert_ne!(old, saved);
    let mut state = load(&example("examples/svcd/ams-burst.svcd"));
    let restored: crate::state::UserState = ron::from_str(&old).unwrap();
    state.update(Message::LoadState(Box::new(restored), None));
    wait_loaded(&mut state);
    assert_eq!(
        marker(&state, 1),
        Some(BigInt::from(3 * AS_MS) * BigInt::from(1_000_000_000u64)),
        "3e15 taken as ns"
    );
}

/// What Surfer writes is in the unit of what it shows: the FST made of a
/// store has the store's view unit, not the unit of its header.
#[test]
fn fst_export_uses_the_view_unit() {
    let _rt = runtime();
    let mut state = load(&example("examples/svcd/ams-burst.svcd"));
    state.update(Message::AddVariables(vec![var("top.v"), var("top.clk")]));
    wait_loaded(&mut state);
    let waves = state.user.waves.as_ref().unwrap();
    // (the header says ns; the time table is in as)
    let container = waves.inner.as_waves().unwrap();
    assert_eq!(container.file_tick_exp(), Some(-9));
    assert_eq!(container.view_exp(), Some(-18));

    let dir = tempfile::tempdir().unwrap();
    let path = Utf8PathBuf::from_path_buf(dir.path().join("burst.fst")).unwrap();
    container
        .prepare_fst_export(&[var("top.v"), var("top.clk")])
        .unwrap()
        .write_to_file(&path)
        .unwrap();

    let mut back =
        wellen::simple::read_with_options(path.as_std_path(), &wellen::LoadOptions::default())
            .unwrap();
    let ts = back.hierarchy().timescale().unwrap();
    let exp = i32::from(ts.unit.to_exponent().unwrap()) + ts.factor.ilog10() as i32;
    assert_eq!(10u32.pow(ts.factor.ilog10()), ts.factor);
    // The exporter folds the power of ten every time has into the unit: the
    // burst's steps are 250 as apart, so one digit goes.  That is the view
    // unit (as) times ten, and nothing like the header's ns.
    assert_eq!(exp, -17, "{ts:?}");
    let ticks = 10u64.pow((exp + 18) as u32);
    let table = back.time_table().to_vec();
    assert_eq!(*table.last().unwrap() * ticks, 6 * AS_MS);
    // the burst's steps are all there, 250 as apart from 4 ms + 1 ns on
    let burst: Vec<u64> = table
        .iter()
        .map(|t| t * ticks)
        .filter(|t| *t > 4 * AS_MS && *t < 5 * AS_MS)
        .collect();
    assert_eq!(burst.len(), 2000);
    assert_eq!(burst[0], 4 * AS_MS + 1_000_000_000);
    assert!(burst.windows(2).all(|w| w[1] - w[0] == 250));
    // and the levels (FST has no slopes): the second event of the burst,
    // 250 as after its first, begins at 2.0625
    let h = back.hierarchy();
    let v = h.lookup_var(&["top"], "v").unwrap();
    let v = h[v].signal_ref();
    back.load_signals(&[v]);
    let signal = back.get_signal(v).unwrap();
    let second = signal
        .iter_changes()
        .find(|(idx, _)| table[*idx as usize] * ticks == 4 * AS_MS + 1_000_000_250);
    match second {
        Some((_, wellen::SignalValueRef::Real(level))) => assert_eq!(level, 2.0625),
        other => panic!("{other:?}"),
    }
}

/// The reals `variables` of the store `path` as an FST made of it has them:
/// per variable the (time in ticks of the FST, value) of every change, and
/// the FST's unit as a power of ten
fn exported(path: &str, variables: &[&str]) -> (i32, Vec<Vec<(u64, f64)>>) {
    let mut state = load(&example(path));
    let vars: Vec<_> = variables.iter().map(|v| var(v)).collect();
    state.update(Message::AddVariables(vars.clone()));
    wait_loaded(&mut state);
    let container = state.user.waves.as_ref().unwrap().inner.as_waves().unwrap();
    let dir = tempfile::tempdir().unwrap();
    let file = Utf8PathBuf::from_path_buf(dir.path().join("out.fst")).unwrap();
    container
        .prepare_fst_export(&vars)
        .unwrap()
        .write_to_file(&file)
        .unwrap();

    let mut back =
        wellen::simple::read_with_options(file.as_std_path(), &wellen::LoadOptions::default())
            .unwrap();
    let ts = back.hierarchy().timescale().unwrap();
    assert_eq!(10u32.pow(ts.factor.ilog10()), ts.factor);
    let exp = i32::from(ts.unit.to_exponent().unwrap()) + ts.factor.ilog10() as i32;
    let table = back.time_table().to_vec();
    let refs: Vec<_> = variables
        .iter()
        .map(|v| {
            let (scope, name) = v.rsplit_once('.').unwrap();
            let h = back.hierarchy();
            let scope: Vec<&str> = scope.split('.').collect();
            h[h.lookup_var(&scope, name).unwrap()].signal_ref()
        })
        .collect();
    back.load_signals(&refs);
    let changes = refs
        .iter()
        .map(|r| {
            back.get_signal(*r)
                .unwrap()
                .iter_changes()
                .map(|(idx, value)| match value {
                    wellen::SignalValueRef::Real(value) => (table[idx as usize], value),
                    other => panic!("a real: {other:?}"),
                })
                .collect()
        })
        .collect();
    (exp, changes)
}

/// FST has no slopes: of a level + slope event the export writes the value
/// at the time it writes it at.  That is the event's level, except where a
/// signal is taken up again in the middle of a ramp (recorded again after a
/// gap, the start of a segment): the change is then later than the event
/// began, and its value is what the ramp has come to by then -- what the
/// value column and `svcd eval` say there, not the level it began at.
#[test]
fn fst_export_has_the_value_at_the_time_of_each_change() {
    let _rt = runtime();
    let (exp, changes) = exported("examples/svcd/ams-select.svcd", &["top.a", "top.c"]);
    // (every step is a multiple of 10 ns, and the exporter folds that in)
    assert_eq!(exp, -8);
    let (a, c) = (&changes[0], &changes[1]);
    let at = |signal: &[(u64, f64)], t: u64| {
        let found: Vec<f64> = signal
            .iter()
            .filter(|(time, _)| *time == t)
            .map(|c| c.1)
            .collect();
        assert_eq!(found.len(), 1, "one change at {t}: {signal:?}");
        found[0]
    };
    // a: 1e8 V/s from 0, an event every 20 ns at the value reached
    assert_eq!(at(a, 0), 0.0);
    assert_eq!(at(a, 2), 2.0);
    assert_eq!(at(a, 6), 6.0);
    // not recorded from 70 ns
    assert_eq!(
        at(a, 7).to_bits(),
        surfer_translation_types::NAN_UNRECORDED.to_bits()
    );
    // recorded again at 130 ns, in the middle of the event that began at
    // 120 ns with 12 V: 13 V by then, as Surfer shows it there
    let expected = wellen::analog::eval(12.0, Some(1e8), 1, -8);
    assert_eq!(expected, 13.0);
    assert_eq!(at(a, 13), expected, "{a:?}");
    assert_eq!(at(a, 14), 14.0);
    // c has levels only: as they are
    assert_eq!(at(c, 0), 2.5);
    assert_eq!(at(c, 13), 2.5);

    // and the same number in Surfer's own readout
    let mut state = load(&example("examples/svcd/ams-select.svcd"));
    state.update(Message::AddVariables(vec![var("top.a")]));
    wait_loaded(&mut state);
    state.update(Message::CursorSet(BigInt::from(130)));
    assert_eq!(value_text(&state, "a").as_deref(), Some("13"));
}

/// An FST whose time table is as long compressed as raw (here 14 bytes
/// either way) can be read back: fst-writer 0.3.1 wrote such a table
/// compressed, and readers, which take equal lengths for raw, could not
/// open the file (fixed in 0.3.2)
#[test]
fn fst_export_of_a_time_table_as_long_compressed_as_raw_reads_back() {
    let _rt = runtime();
    for vars in [&["top.b"][..], &["top.a", "top.b"]] {
        let (_, changes) = exported("examples/svcd/ams-select.svcd", vars);
        assert!(
            changes.iter().all(|c| !c.is_empty()),
            "{vars:?}: {changes:?}"
        );
    }
}

/// 8.4 on a store: the value column has the value of the event in force at
/// the cursor, by the exact rule, and the tooltip has the event and the
/// unit the store gives the signal.
#[test]
fn value_column_shows_the_interpolated_value() {
    let _rt = runtime();
    let mut state = load(&example("examples/svcd/ams-tri.svcd"));
    waves_only(&mut state);
    add_analog(&mut state, "tri", AnalogRenderStyle::Step);
    state.update(Message::AddVariables(vec![var("top.saw"), var("top.gate")]));
    wait_loaded(&mut state);
    let at = |state: &mut SystemState, ps: u64, name: &str| {
        state.update(Message::CursorSet(BigInt::from(ps)));
        value_text(state, name).unwrap()
    };

    // 500 ns into the first piece (0 V, 1 V/us)
    let expected = wellen::analog::eval(0.0, Some(1e6), 500_000, -12);
    assert_eq!(expected, 0.5);
    assert_eq!(at(&mut state, 500_000, "tri"), text_of(expected));
    assert_eq!(at(&mut state, 500_000, "tri"), "0.5");
    // a time that is no round number of anything
    let expected = wellen::analog::eval(0.0, Some(1e6), 123_457, -12);
    assert_eq!(at(&mut state, 123_457, "tri"), text_of(expected));
    assert_eq!(at(&mut state, 123_457, "tri"), "0.123457");
    // on the way down from the first top
    let expected = wellen::analog::eval(1.0, Some(-1e6), 250_000, -12);
    assert_eq!(at(&mut state, PS_US + 250_000, "tri"), text_of(expected));
    // at the first jump (step 5): the level it jumps to
    assert_eq!(at(&mut state, 5 * PS_US, "tri"), "1.125");
    // after the last event (0.625 V at 40 us, upwards) the piece goes on
    let expected = wellen::analog::eval(0.625, Some(1e6), u128::from(7 * PS_US), -12);
    assert_eq!(at(&mut state, 47 * PS_US, "tri"), text_of(expected));
    // the saw starts again at 0 in every step; the gate is a bit
    let expected = wellen::analog::eval(0.0, Some(1e6), 250_000, -12);
    assert_eq!(
        at(&mut state, 3 * PS_US + 250_000, "saw"),
        text_of(expected)
    );
    assert_eq!(at(&mut state, 3 * PS_US + 250_000, "gate"), "1");

    // the tooltip: the store says `tri` is in volts and says nothing of
    // `saw`; with the cursor on a ramp, the event it comes from
    state.update(Message::CursorSet(BigInt::from(PS_US + 250_000)));
    let tip = |state: &SystemState, name: &str| {
        let field = crate::wave_container::FieldRef {
            root: var(&format!("top.{name}")),
            field: vec![],
        };
        state.variable_label_tooltip(&field, None)
    };
    let tri = tip(&state, "tri");
    assert!(tri.contains("\nType: real [V]\n"), "{tri}");
    // (a slope of volts is in volts per second)
    assert!(
        tri.ends_with("\nAt cursor: 0.75  (level 1 at 1000000 ps, slope -1e6 V/s)"),
        "{tri}"
    );
    let saw = tip(&state, "saw");
    assert!(saw.contains("\nType: real\n"), "{saw}");
    // (no unit is known of `saw`: its slope is per second of whatever it is)
    assert!(
        saw.ends_with("\nAt cursor: 0.25  (level 0 at 1000000 ps, slope 1e6 /s)"),
        "{saw}"
    );
    let gate = tip(&state, "gate");
    assert!(!gate.contains('['), "{gate}");
}

/// `rescale_time` on everything it has to reach, both ways
#[test]
fn rescale_time_reaches_every_tick_kept() {
    use crate::graphics::{Anchor, Direction, GrPoint, Graphic, GraphicId, GraphicsY};
    use crate::wave_data::rescale_tick;

    // the arithmetic: finer multiplies, coarser rounds down (also below 0)
    let scaled = |t: i64, old: i32, new: i32| {
        let mut t = BigInt::from(t);
        rescale_tick(&mut t, old, new);
        t
    };
    assert_eq!(scaled(7, -9, -12), BigInt::from(7000));
    assert_eq!(scaled(7999, -12, -9), BigInt::from(7));
    assert_eq!(scaled(-1, -12, -9), BigInt::from(-1));
    assert_eq!(scaled(-1000, -12, -9), BigInt::from(-1));
    assert_eq!(scaled(-1001, -12, -9), BigInt::from(-2));
    assert_eq!(scaled(5, -9, -9), BigInt::from(5));
    assert_eq!(
        scaled(3, 0, -21),
        BigInt::from(3) * BigInt::from(10).pow(21u32)
    );

    let _rt = runtime();
    let mut state = load(&example("examples/svcd/ams-select.svcd"));
    waves_only(&mut state);
    state.update(Message::AddVariables(vec![var("top.a")]));
    wait_loaded(&mut state);
    let item = state
        .user
        .waves
        .as_ref()
        .unwrap()
        .items_tree
        .iter_visible()
        .next()
        .unwrap()
        .item_ref;
    state.update(Message::CursorSet(BigInt::from(50)));
    state.update(Message::SetMarker {
        id: 1,
        time: BigInt::from(20),
    });
    state.update(Message::SetMarker {
        id: 1,
        time: BigInt::from(30),
    });
    state.update(Message::Undo(1));
    assert_eq!((state.undo_stack.len(), state.redo_stack.len()), (2, 1));
    let point = |x: i64| GrPoint {
        x: BigInt::from(x),
        y: GraphicsY {
            item,
            anchor: Anchor::Center,
        },
    };
    state.update(Message::AddGraphic(
        GraphicId(1),
        Graphic::TextArrow {
            from: (point(10), Direction::East),
            to: (point(20), Direction::West),
            text: "x".into(),
        },
    ));
    state.update(Message::AddGraphic(
        GraphicId(2),
        Graphic::Text {
            pos: (point(30), Direction::East),
            text: "y".into(),
        },
    ));
    state.update(Message::AddGraphic(
        GraphicId(3),
        Graphic::Rectangle {
            from: point(40),
            to: point(50),
        },
    ));
    state.update(Message::RectangleAdded {
        time_at_start: BigInt::from(60),
        time_at_end: BigInt::from(70),
        wave_from: None,
        wave_to: None,
        rect: egui::Rect::from_min_max(egui::pos2(0.0, 0.0), egui::pos2(10.0, 10.0)),
    });
    let end = |time: i64| crate::arrow::WavePoint {
        time: BigInt::from(time),
        attached_item: None,
        screen_pos: egui::pos2(0.0, 0.0),
    };
    state.update(Message::ArrowAdded {
        wave_point_from: end(100),
        wave_point_to: end(110),
        head_mode: crate::arrow::ArrowHeadMode::End,
    });
    {
        let waves = state.user.waves.as_mut().unwrap();
        assert_eq!(waves.annotations.len(), 2, "the annotations are there");
        waves.annotation_menu_time = Some(BigInt::from(80));
        waves.old_max_timestamp = Some(BigInt::from(190));
    }
    state.gesture_start_time = Some(BigInt::from(90));
    let generation = state.user.waves.as_ref().unwrap().cache_generation;

    // ns to ps
    state.rescale_time(-9, -12);
    let ticks = |state: &SystemState| {
        let waves = state.user.waves.as_ref().unwrap();
        let mut all = vec![
            waves.cursor.clone().unwrap(),
            waves.markers[&1].clone(),
            waves.annotation_menu_time.clone().unwrap(),
            waves.old_max_timestamp.clone().unwrap(),
            state.gesture_start_time.clone().unwrap(),
        ];
        for id in 1..=3 {
            match &waves.graphics[&GraphicId(id)] {
                Graphic::TextArrow { from, to, .. } => {
                    all.extend([from.0.x.clone(), to.0.x.clone()]);
                }
                Graphic::Text { pos, .. } => all.push(pos.0.x.clone()),
                Graphic::Rectangle { from, to } => all.extend([from.x.clone(), to.x.clone()]),
            }
        }
        use crate::annotation::Annotatable as _;
        for a in &waves.annotations {
            all.extend([a.get_start_time(), a.get_end_time()]);
        }
        for step in state.undo_stack.iter().chain(&state.redo_stack) {
            all.extend(step.markers.values().cloned());
            for a in &step.annotations {
                all.extend([a.get_start_time(), a.get_end_time()]);
            }
        }
        all.into_iter()
            .map(|t| num::ToPrimitive::to_i64(&t).unwrap())
            .collect::<Vec<_>>()
    };
    let in_ps = ticks(&state);
    assert!(in_ps.len() >= 14, "{in_ps:?}");
    assert!(
        in_ps.iter().all(|t| t % 1000 == 0 && *t >= 10_000),
        "{in_ps:?}"
    );
    for want in [10, 20, 30, 40, 50, 60, 70, 80, 90, 100, 110, 190] {
        assert!(in_ps.contains(&(want * 1000)), "{want}: {in_ps:?}");
    }
    assert!(state.user.waves.as_ref().unwrap().cache_generation > generation);

    // and back to ns: the same numbers as before
    state.rescale_time(-12, -9);
    let in_ns = ticks(&state);
    assert_eq!(in_ns, in_ps.iter().map(|t| t / 1000).collect::<Vec<_>>());
    // the same unit: nothing happens
    let generation = state.user.waves.as_ref().unwrap().cache_generation;
    state.rescale_time(-9, -9);
    assert_eq!(ticks(&state), in_ns);
    assert_eq!(
        state.user.waves.as_ref().unwrap().cache_generation,
        generation
    );
}

/// The other fixtures, which Surfer's examples do not have: a store whose
/// unit (fs) is finer than its steps (ns), and one whose steps are finer
/// than any unit its run fits in 63 bits (10^21 zs and ten steps a zs
/// apart: the view is in as, and the ten share one tick).
#[test]
fn stores_finer_and_coarser_than_their_steps_have_their_view_unit() {
    let _rt = runtime();
    let data = |case: &str| example(&format!("libsvcd/rust/tests/data/ams-{case}.svcd"));

    // ramp: 0.25 k V at 10 k ns, rising 2.5e7 V/s, to a level of 25 V at 1 us
    let mut state = load(&data("ramp"));
    assert!(unit_is(&state, TimeUnit::FemtoSeconds));
    assert_eq!(max_time(&state), Some(BigInt::from(1_000_000_000u64)));
    state.update(Message::AddVariables(vec![var("top.ramp")]));
    wait_loaded(&mut state);
    state.update(Message::CursorSet(BigInt::from(15_000_001u64)));
    let expected = wellen::analog::eval(0.25, Some(2.5e7), 5_000_001, -15);
    assert_eq!(value_text(&state, "ramp"), Some(text_of(expected)));
    state.update(Message::CursorSet(BigInt::from(1_000_000_000u64)));
    assert_eq!(value_text(&state, "ramp").as_deref(), Some("25"));

    // far: one second in, ten events of 1 V rising 1e15 V/s, a zs apart
    let mut state = load(&data("far"));
    assert!(unit_is(&state, TimeUnit::AttoSeconds));
    let second = 1_000_000_000_000_000_000u64; // as
    assert_eq!(max_time(&state), Some(BigInt::from(second)));
    {
        let waves = state.user.waves.as_ref().unwrap();
        assert_eq!(waves.view_exp, Some(-18));
        // (the header says ns, the store's unit)
        assert_eq!(waves.inner.as_waves().unwrap().file_tick_exp(), Some(-9));
    }
    state.update(Message::AddVariables(vec![var("top.v")]));
    wait_loaded(&mut state);
    state.update(Message::CursorSet(BigInt::from(second)));
    assert_eq!(value_text(&state, "v").as_deref(), Some("1"));
    // (an as later the last of them, begun in that tick, has risen 1 mV)
    state.update(Message::CursorSet(BigInt::from(second + 1)));
    assert_eq!(value_text(&state, "v").as_deref(), Some("1.001"));
}

/// 8.6, between the new time table and the signals: when a follow changes
/// the unit, what was loaded and what was built from it is in ticks that
/// mean something else now.  None of it is shown against the new time
/// table: the signals are dropped until they are loaded again, and the
/// analog row says "Building" instead of drawing the cache of the old
/// ticks (which it would draw on if the unit were the same).
#[test]
fn a_unit_change_shows_nothing_of_the_old_ticks() {
    let _rt = runtime();
    let run = Growing::new("examples/svcd/ams-burst.svcd", 1);
    let mut state = load(&run.store);
    waves_only(&mut state);
    let item = add_analog(&mut state, "v", AnalogRenderStyle::Step);
    settle(&mut state);
    state.update(Message::CursorSet(BigInt::from(3 * NS_MS)));
    assert_eq!(value_text(&state, "v").as_deref(), Some("1.5"));
    let old = entry_of(&state, item).unwrap();
    assert_eq!(last_sample(&old), 4 * NS_MS);
    let (cache_generation, signal_generation) = {
        let waves = state.user.waves.as_ref().unwrap();
        (waves.cache_generation, waves.signal_generation)
    };

    // the rest arrives; the follow's result is taken in by hand, so that
    // the load of the signals it starts has not come in yet
    run.rest();
    let snap = state.svcd_snapshot.lock().unwrap().clone().unwrap();
    assert_eq!(snap.view_exp(), Some(-9));
    let svcd::Update::Grew(grown) = snap.update().unwrap() else {
        panic!("the store has grown")
    };
    assert_eq!(grown.view_exp(), Some(-18));
    state.update(Message::SvcdUpdated(Some(grown)));

    // the time table and every tick kept are in as at once
    assert!(unit_is(&state, TimeUnit::AttoSeconds));
    assert_eq!(max_time(&state), Some(BigInt::from(6 * AS_MS)));
    assert_eq!(cursor(&state), Some(BigInt::from(3 * AS_MS)));
    {
        let waves = state.user.waves.as_ref().unwrap();
        assert_eq!(waves.view_exp, Some(-18));
        assert!(waves.cache_generation > cache_generation);
        assert!(waves.signal_generation > signal_generation);
        assert!(waves.inflight_caches.is_empty());
        let container = waves.inner.as_waves().unwrap();
        assert!(!container.is_fully_loaded(), "the signals are on their way");
        // the signal of the old ticks is gone: no value, rather than the
        // value 3e15 ns into the run
        let query = container
            .query_variable(&var("top.v"), &BigUint::from(3 * AS_MS))
            .unwrap();
        assert!(query.is_none(), "{query:?}");
    }
    assert_eq!(value_text(&state, "v"), None);

    // No frame draws the old cache: the row is empty or says "Building"
    // until a cache of the new ticks is built from the signals that come.
    let start = Instant::now();
    let mut building = 0;
    loop {
        let before = state.waves_fully_loaded();
        let seen = frame(&mut state);
        let entry = entry_of(&state, item);
        if seen == Some(Drawn::Ready) {
            let entry = entry.unwrap();
            assert!(!std::sync::Arc::ptr_eq(&entry, &old));
            assert_eq!(last_sample(&entry), 6 * AS_MS);
            break;
        }
        // (no row at all while its signal is away, then "Building")
        assert!(matches!(seen, None | Some(Drawn::Loading)), "{seen:?}");
        if !before {
            building += 1;
        }
        assert!(start.elapsed() < Duration::from_secs(20), "timed out");
        std::thread::sleep(Duration::from_millis(1));
    }
    assert!(building >= 1, "a frame was drawn before the signals came");
    wait_loaded(&mut state);
    settle(&mut state);
    assert_eq!(value_text(&state, "v").as_deref(), Some("1.5"));
    // the old build's entry, should it still be delivered, is not installed
    state.user.waves.as_mut().unwrap().analog_cache_built(&old);
    assert!(!std::sync::Arc::ptr_eq(
        &entry_of(&state, item).unwrap(),
        &old
    ));
}

/// The draw commands of the (one) analog row, as the draw just done made
/// them
fn analog_commands(state: &SystemState) -> Vec<String> {
    use crate::analog_renderer::AnalogDrawingCommand as Cmd;
    use crate::drawing_canvas::{AnalogDrawingCommands, DrawingCommands};
    let draw_data = state.draw_data.borrow();
    let Some(Some(crate::CachedDrawData::WaveDrawData(data))) = draw_data.first() else {
        panic!("nothing drawn")
    };
    let values = data
        .draw_commands
        .values()
        .find_map(|c| match c {
            DrawingCommands::Analog(AnalogDrawingCommands::Ready { values, .. }) => Some(values),
            _ => None,
        })
        .expect("an analog row that is ready");
    values
        .iter()
        .map(|c| match c {
            Cmd::Flat {
                start_px,
                start_val,
                end_px,
                ..
            } => format!("flat {start_val} {start_px}..{end_px}"),
            Cmd::Range {
                px,
                min_val,
                max_val,
            } => format!("range {min_val}..{max_val} {px}"),
            Cmd::Ramp {
                start_px,
                start_val,
                end_px,
                end_val,
            } => format!("ramp {start_val}..{end_val} {start_px}..{end_px}"),
        })
        .collect()
}

/// What the picture `analog_slope_burst_whole` cannot show.  9.5 lists it
/// as "the burst as one bar, the idle levels as steps", but the fixture's
/// last burst event has a slope of -1e12 V/s and holds for a millisecond:
/// the row is scaled for a ramp to -1e9 V, and at that scale the steps of
/// half a volt and the bar of one volt are all one line at the top.  They
/// are drawn, though, and this is where it is checked: the whole run of
/// `ams-burst` is the idle levels as flat pieces, the burst (500 fs of
/// 6 ms) as one bar from its lowest to its highest level in the one pixel
/// it is in, and the ramp its last event leaves behind.
#[test]
fn the_whole_burst_run_is_steps_one_bar_and_the_ramp_left_behind() {
    let _rt = runtime();
    let mut state = load(&example("examples/svcd/ams-burst.svcd"));
    waves_only(&mut state);
    add_analog(&mut state, "v", AnalogRenderStyle::Step);
    settle(&mut state);
    assert_eq!(frame(&mut state), Some(Drawn::Ready));
    let commands = analog_commands(&state);
    let of = |kind: &str| -> Vec<&String> {
        commands
            .iter()
            .filter(|c| c.starts_with(kind))
            .collect::<Vec<_>>()
    };

    // the pixel of the burst (4 ms + 1 ns into 6 ms)
    let burst = {
        let canvas = state.last_canvas_rect.borrow().expect("a canvas was drawn");
        let waves = state.user.waves.as_ref().unwrap();
        waves.viewports[0]
            .pixel_from_time(
                &BigInt::from(4 * AS_MS + 1_000_000_000),
                canvas.width(),
                waves.time_range(),
            )
            .floor()
    };
    // The last event of the burst: 2.9375 V falling 1e12 V/s for the
    // millisecond until the next level.  One line, to where it has got to.
    let ramps = of("ramp");
    assert_eq!(ramps.len(), 1, "{commands:#?}");
    // (it began 1 ns + 1999 x 250 as after 4 ms)
    let since = AS_MS - 1_000_000_000 - 1999 * 250;
    let end = wellen::analog::eval(2.9375, Some(-1e12), u128::from(since), -18);
    assert!(end < -9.9e8);
    let values: Vec<f64> = ramps[0]
        .split(' ')
        .nth(1)
        .unwrap()
        .split("..")
        .map(|v| v.parse().unwrap())
        .collect();
    // (the line is for drawing: its ends are not held to the last bit)
    assert!(
        (values[1] - end).abs() <= 1e-12 * end.abs(),
        "{commands:#?}"
    );
    // One bar, in the pixel of the burst, up to the highest level of the
    // burst (2 + 15/16 V).  Downwards it has the lowest (2 V), or, as the
    // pixel is some microseconds wide, what the ramp falls to within it:
    // the line of the ramp goes on from there.
    let bars = of("range");
    assert_eq!(bars.len(), 1, "{commands:#?}");
    let bar: Vec<&str> = bars[0].split(' ').collect();
    assert_eq!(bar[2], format!("{burst}"), "{commands:#?}");
    let (low, high) = bar[1].split_once("..").unwrap();
    assert_eq!(high, "2.9375", "{commands:#?}");
    let low: f64 = low.parse().unwrap();
    assert!(
        low == 2.0 || (low < 2.0 && (low - values[0]).abs() <= 1e-6 * low.abs()),
        "{commands:#?}"
    );
    // The idle levels, each a flat piece: 0, 0.5, 1 and 1.5 V a millisecond
    // apart (2 V, a nanosecond before the burst, is in the bar unless it
    // has pixels of its own), and after the ramp 0 V and 1 V.
    let levels: Vec<&str> = of("flat")
        .iter()
        .map(|c| c.split(' ').nth(1).unwrap())
        .filter(|level| *level != "2")
        .collect();
    assert_eq!(levels, ["0", "0.5", "1", "1.5", "0", "1"], "{commands:#?}");
    // in this order: steps, bar, ramp, steps
    let kinds: Vec<&str> = commands
        .iter()
        .map(|c| c.split(' ').next().unwrap())
        .collect();
    let bar_at = kinds.iter().position(|k| *k == "range").unwrap();
    assert!(bar_at >= 4, "{commands:#?}");
    assert_eq!(
        kinds[bar_at + 1..],
        ["ramp", "flat", "flat"],
        "{commands:#?}"
    );
}

/// What the picture `analog_slope_burst` has on its axis: the times of a
/// store are labelled in the unit its header declares (ns for `ams-burst`),
/// with as many digits as its view unit needs (as: 250 as is 0.00025 ns);
/// the view unit is what a tick is, not what the labels count.  The unit of
/// the labels is the user's choice as for any file, and as is one of them.
#[test]
fn the_time_labels_of_a_store_are_in_its_headers_unit() {
    let _rt = runtime();
    let state = load(&example("examples/svcd/ams-burst.svcd"));
    assert!(unit_is(&state, TimeUnit::AttoSeconds));
    assert_eq!(state.user.wanted_timeunit, TimeUnit::NanoSeconds);
    let label = |state: &SystemState, tick: u64| {
        crate::time::time_string(
            &BigInt::from(tick),
            &timescale(state),
            &state.user.wanted_timeunit,
            &state.get_time_format(),
        )
    };
    // the second event of the burst, 250 as after 4 ms + 1 ns
    let tick = 4 * AS_MS + 1_000_000_250;
    assert_eq!(label(&state, tick), "4000001.00000025 ns");
    assert_eq!(label(&state, 6 * AS_MS), "6000000 ns");

    let mut state = state;
    state.update(Message::SetTimeUnit(TimeUnit::AttoSeconds));
    assert_eq!(label(&state, tick), "4000001000000250 as");
}

/// Every piece of text the program puts on screen as it is (two frames
/// without a renderer: what egui is given to paint)
fn texts_on_screen(state: &mut SystemState) -> Vec<String> {
    fn collect(shape: &epaint::Shape, texts: &mut Vec<String>) {
        match shape {
            epaint::Shape::Text(text) => texts.push(text.galley.text().to_string()),
            epaint::Shape::Vec(shapes) => shapes.iter().for_each(|s| collect(s, texts)),
            _ => {}
        }
    }
    let size = crate::tests::analog_slope::program::SIZE;
    let ui = egui::Ui::new(
        egui::Context::default(),
        egui::Id::unique("texts_on_screen"),
        egui::UiBuilder::default(),
    );
    let input = egui::RawInput {
        screen_rect: Some([emath::Pos2::ZERO, size.to_pos2()].into()),
        ..Default::default()
    };
    let mut shapes = Vec::new();
    for _ in 0..2 {
        let mut output = ui.run_ui(input.clone(), |ui| {
            ui.set_visuals(state.get_visuals());
            crate::setup_custom_font(ui);
            state.draw(ui, Some(size));
        });
        // (nothing is painted: the textures made for it are not needed)
        output.textures_delta.clear();
        shapes = output.shapes;
    }
    let mut texts = Vec::new();
    for clipped in &shapes {
        collect(&clipped.shape, &mut texts);
    }
    texts
}

/// Spec 11.4 / 6.3: a view that is not exact is marked.  `ams-far` has ten
/// events a zs apart one second into its run, which no 63 bits of zs can
/// count: its times are shown rounded down to 1 as, the ten events are one
/// on screen, and the value an as later is that of the last of them from
/// the rounded tick on (1.001) -- not what `svcd eval` says for the exact
/// time (1.000991).  Surfer says that the times are rounded, in the status
/// bar and in the tooltip of every variable; of an exact view it says
/// nothing.
#[test]
fn a_view_that_is_not_exact_is_marked() {
    let _rt = runtime();
    let tip = |state: &SystemState, name: &str| {
        let field = crate::wave_container::FieldRef {
            root: var(name),
            field: vec![],
        };
        state.variable_label_tooltip(&field, None)
    };
    const NOTE: &str = "Times rounded to 1 as";

    let second = 1_000_000_000_000_000_000u64; // as
    let mut state = load(&example("libsvcd/rust/tests/data/ams-far.svcd"));
    state.update(Message::AddVariables(vec![var("top.v")]));
    wait_loaded(&mut state);
    {
        let waves = state.user.waves.as_ref().unwrap();
        let container = waves.inner.as_waves().unwrap();
        assert_eq!(container.view_exp(), Some(-18));
        assert!(!container.view_exact());
        assert_eq!(waves.times_rounded_note().as_deref(), Some(NOTE));
    }
    // what the note is about: the readout an as after the events
    state.update(Message::CursorSet(BigInt::from(second + 1)));
    assert_eq!(value_text(&state, "v").as_deref(), Some("1.001"));
    let exact = wellen::analog::eval(1.0, Some(1e15), 991, -21);
    assert_eq!(text_of(exact), "1.000991");
    // the tooltip has it under the value
    let v = tip(&state, "top.v");
    assert!(
        v.contains("\nAt cursor: 1.001  (") && v.ends_with(&format!("\n{NOTE}")),
        "{v}"
    );
    // with no cursor on a ramp it is there all the same
    state.update(Message::CursorSet(BigInt::from(0)));
    let v = tip(&state, "top.v");
    assert!(v.ends_with(&format!("\n{NOTE}")), "{v}");
    // the status bar has it, next to the name of the store
    assert!(state.show_statusbar());
    let texts = texts_on_screen(&mut state);
    assert!(
        texts.iter().any(|t| t.ends_with("ams-far.svcd")),
        "{texts:?}"
    );
    assert_eq!(texts.iter().filter(|t| *t == NOTE).count(), 1, "{texts:?}");

    // exact views say nothing: a store in as whose run fits, one with plain
    // records, a VCD
    for (path, name) in [
        ("examples/svcd/ams-burst.svcd", "top.v"),
        ("examples/svcd/ams-tri.svcd", "top.tri"),
        ("examples/svcd/select.svcd", "top.v0"),
        ("examples/counter.vcd", "tb.clk"),
    ] {
        let mut state = load(&example(path));
        state.update(Message::AddVariables(vec![var(name)]));
        wait_loaded(&mut state);
        let waves = state.user.waves.as_ref().unwrap();
        assert!(waves.inner.as_waves().unwrap().view_exact(), "{path}");
        assert_eq!(waves.times_rounded_note(), None, "{path}");
        let text = tip(&state, name);
        assert!(!text.contains("rounded"), "{path}: {text}");
        assert!(
            text.starts_with(name) && text.contains("\nType: "),
            "{path}: {text}"
        );
        let texts = texts_on_screen(&mut state);
        assert!(
            texts
                .iter()
                .any(|t| t.ends_with(path.rsplit('/').next().unwrap())),
            "{path}: {texts:?}"
        );
        assert!(
            !texts.iter().any(|t| t.contains("rounded")),
            "{path}: {texts:?}"
        );
    }

    // waves loaded over the store do not keep its mark
    load_over(&mut state, &example("examples/svcd/ams-tri.svcd"));
    let waves = state.user.waves.as_ref().unwrap();
    assert_eq!(waves.times_rounded_note(), None);
    let texts = texts_on_screen(&mut state);
    assert!(!texts.iter().any(|t| t.contains("rounded")), "{texts:?}");
}

/// Waves that arrive whole, body and all (a CXXRTL connection that keeps
/// the variables on screen; `Message::WavesLoaded`), over a store: the ticks
/// carried over are no longer in the store's view unit, and are not said to
/// be -- in the state saved afterwards least of all, where a wrong unit
/// would rescale them by the wrong power of ten when it is loaded again.
#[test]
fn waves_given_whole_over_a_store_do_not_keep_its_view_unit() {
    use crate::tests::analog_slope::{Ev, real_waves};
    use wellen::{Timescale, TimescaleUnit};
    let _rt = runtime();
    let events = [(0, Ev::Level(0.0)), (1_000_000_000, Ev::Level(1.0))];
    for (timescale, cursor_after) in [
        // a container without a unit (as a CXXRTL one has none): the ticks
        // are left as they are, as before stores had view units
        (
            Timescale::new(1, TimescaleUnit::Unknown),
            BigInt::from(2 * AS_MS),
        ),
        // a container with one: the ticks are brought to it, as when a
        // file's body comes in (2 ms in as -> 2 ms in fs)
        (
            Timescale::new(1, TimescaleUnit::FemtoSeconds),
            BigInt::from(2 * AS_MS / 1000),
        ),
    ] {
        let mut state = load(&example("examples/svcd/ams-burst.svcd"));
        state.update(Message::AddVariables(vec![var("top.v")]));
        wait_loaded(&mut state);
        state.update(Message::CursorSet(BigInt::from(2 * AS_MS)));
        state.update(Message::SetMarker {
            id: 1,
            time: BigInt::from(AS_MS),
        });
        assert_eq!(state.user.waves.as_ref().unwrap().view_exp, Some(-18));
        assert!(
            state
                .encode_state()
                .unwrap()
                .contains("view_exp: Some(-18)")
        );

        let whole = real_waves(timescale, &[("v", &events)], Some(3_000_000_000_000));
        assert!(whole.body_loaded());
        assert_eq!(whole.view_exp(), None);
        state.update(Message::WavesLoaded(
            WaveSource::Data,
            crate::WaveFormat::Vcd,
            Box::new(whole),
            crate::wave_source::LoadOptions::KeepAvailable,
        ));
        wait_loaded(&mut state);

        let waves = state.user.waves.as_ref().unwrap();
        assert_eq!(waves.inner.as_waves().unwrap().view_exp(), None);
        assert_eq!(
            waves.view_exp, None,
            "{timescale:?}: the ticks kept are the container's"
        );
        assert_eq!(cursor(&state), Some(cursor_after.clone()), "{timescale:?}");
        assert_eq!(max_time(&state), Some(BigInt::from(3_000_000_000_000u64)));
        let saved = state.encode_state().unwrap();
        assert!(saved.contains("view_exp: None"), "{timescale:?}");
        assert!(!saved.contains("view_exp: Some"), "{timescale:?}");
    }
}

/// The two edges of the (one) view, as kept (relative to the time range)
fn view_edges(state: &SystemState) -> (f64, f64) {
    let view = &state.user.waves.as_ref().unwrap().viewports[0];
    (view.curr_left.0, view.curr_right.0)
}

/// A view unit puts more ticks on screen than an f64 has bits (`ams-far`:
/// 10^18 as), and a view is two f64 relative to the run.  Zoomed to a
/// stretch narrower than those can tell apart, the view has a width all the
/// same (the narrowest they can hold) and the analog row is drawn in it:
/// the events of this store are at its very end, and zooming to them by
/// range is how one looks at them.
#[test]
fn a_view_narrower_than_an_f64_resolves_is_drawn() {
    let _rt = runtime();
    let second = 1_000_000_000_000_000_000u64; // as
    let mut state = load(&example("libsvcd/rust/tests/data/ams-far.svcd"));
    waves_only(&mut state);
    add_analog(&mut state, "v", AnalogRenderStyle::Step);
    settle(&mut state);
    assert_eq!(max_time(&state), Some(BigInt::from(second)));

    // by range, as a command, WCP or a session's view gives it
    state.update(Message::ZoomToRange {
        start: BigInt::from(second - 50),
        end: BigInt::from(second),
        viewport_idx: 0,
    });
    let (left, right) = view_edges(&state);
    assert!(left < right, "a view has a width: {left:e} .. {right:e}");
    // (the events are in it, and it is some thousands of as wide, not more)
    assert!(left < 1.0 && right > 1.0, "{left:e} .. {right:e}");
    assert!((right - left) * 1e18 < 1e4, "{left:e} .. {right:e}");
    assert_eq!(frame(&mut state), Some(Drawn::Ready));
    settle(&mut state);

    // with the mouse: a drag from 3/8 to 5/8 of the width around the events,
    // again and again, each drawn; the view gets no narrower than that
    state.update(Message::ZoomToFit { viewport_idx: 0 });
    state.update(Message::ZoomToRange {
        start: BigInt::from(second / 2),
        end: BigInt::from(second) + BigInt::from(second / 2),
        viewport_idx: 0,
    });
    for drag in 0..40 {
        let (start, end) = {
            let waves = state.user.waves.as_ref().unwrap();
            let range = waves.time_range();
            let view = &waves.viewports[0];
            (
                view.as_time_bigint(375.0, 1000.0, range),
                view.as_time_bigint(625.0, 1000.0, range),
            )
        };
        state.update(Message::ZoomToRange {
            start,
            end,
            viewport_idx: 0,
        });
        let (left, right) = view_edges(&state);
        assert!(left < right, "drag {drag}: {left:e} .. {right:e}");
        assert_eq!(frame(&mut state), Some(Drawn::Ready), "drag {drag}");
    }
    let (left, right) = view_edges(&state);
    assert!((right - left) * 1e18 < 1e4, "{left:e} .. {right:e}");
    // the wheel and the keys go no further in either
    for _ in 0..10 {
        state.update(Message::CanvasZoom {
            mouse_ptr: Some(BigInt::from(second)),
            delta: 2.0,
            viewport_idx: 0,
        });
        let (left, right) = view_edges(&state);
        assert!(left < right, "{left:e} .. {right:e}");
        assert_eq!(frame(&mut state), Some(Drawn::Ready));
    }
    state.update(Message::GoToTime(Some(BigInt::from(second - 7)), 0));
    let (left, right) = view_edges(&state);
    assert!(left < right, "{left:e} .. {right:e}");
    assert_eq!(frame(&mut state), Some(Drawn::Ready));
}

// defaults: how a row is drawn when nobody has said.  A real signal that
// has level + slope events moves between its events, which a row of texts
// cannot show: such a signal comes up as an analog row.

use crate::displayed_item::{AnalogSettings, AnalogYAxisScale, DisplayedItem, DisplayedVariable};
use crate::displayed_item_tree::VisibleItemIndex;
use crate::message::MessageTarget;

/// What a signal with slopes is drawn as when it is added
const ANALOG_DEFAULT: AnalogSettings = AnalogSettings {
    render_style: AnalogRenderStyle::Step,
    y_axis_scale: AnalogYAxisScale::Viewport,
    view: crate::displayed_item::AnalogView::Voltage,
    logic_thresholds: None,
    show_points: false,
};

/// The rows of `top.<name>`, from the top of the screen
fn rows<'a>(state: &'a SystemState, name: &str) -> Vec<&'a DisplayedVariable> {
    let waves = state.user.waves.as_ref().unwrap();
    let want = var(&format!("top.{name}"));
    waves
        .items_tree
        .iter_visible()
        .filter_map(|node| match waves.displayed_items.get(&node.item_ref) {
            Some(DisplayedItem::Variable(v)) if v.variable_ref == want => Some(v),
            _ => None,
        })
        .collect()
}

/// The one row of `top.<name>`
fn row<'a>(state: &'a SystemState, name: &str) -> &'a DisplayedVariable {
    let rows = rows(state, name);
    assert_eq!(rows.len(), 1, "rows of {name}");
    rows[0]
}

/// (the analog settings of the row, its height, whether it is still to be
/// decided)
fn shown(state: &SystemState, name: &str) -> (Option<AnalogSettings>, Option<f32>, bool) {
    let row = row(state, name);
    (
        row.analog.as_ref().map(|analog| analog.settings),
        row.height_scaling_factor,
        row.analog_default_pending,
    )
}

fn names(names: &[&str]) -> Vec<crate::wave_container::VariableRef> {
    names.iter().map(|n| var(&format!("top.{n}"))).collect()
}

/// `ams-select` has `a` (ramps), `b` and `c` (reals of levels only) and `d`
/// (a bit vector).  Added without a word about how to draw them, `a` is an
/// analog row of the usual height once its values are in -- they are loaded
/// after the variable is added, and nothing is known before -- and the
/// others are what they always were.  (`b` and `c` are reals of a store:
/// rows of texts that would become analog ones if slopes came, see
/// `a_signal_whose_slopes_come_later_becomes_an_analog_row`; `d` never
/// can, and is decided.)
#[test]
fn a_signal_with_slopes_comes_up_as_an_analog_row() {
    let _rt = runtime();
    let mut state = load(&example("examples/svcd/ams-select.svcd"));
    waves_only(&mut state);
    let height = state.user.config.layout.analog_waveform_multiplier;
    assert!(height > 1.0);

    state.update(Message::AddVariables(names(&["a", "b", "c", "d"])));
    // the values are on their way: nothing is decided
    assert!(!state.waves_fully_loaded());
    for name in ["a", "b", "c", "d"] {
        assert_eq!(shown(&state, name), (None, None, true), "{name}");
    }
    {
        let waves = state.user.waves.as_ref().unwrap().inner.as_waves().unwrap();
        assert_eq!(waves.has_slopes(&var("top.a")), None);
    }

    wait_loaded(&mut state);
    assert_eq!(
        shown(&state, "a"),
        (Some(ANALOG_DEFAULT), Some(height), false)
    );
    for name in ["b", "c"] {
        assert_eq!(shown(&state, name), (None, None, true), "{name}");
    }
    assert_eq!(shown(&state, "d"), (None, None, false));
    {
        let waves = state.user.waves.as_ref().unwrap().inner.as_waves().unwrap();
        assert_eq!(waves.has_slopes(&var("top.a")), Some(true));
        assert_eq!(waves.has_slopes(&var("top.b")), Some(false));
        assert_eq!(waves.has_slopes(&var("top.d")), Some(false));
        assert_eq!(waves.has_slopes(&var("top.nope")), None);
        // a real of a store can still get slopes, nothing else can
        assert!(waves.may_get_slopes(&var("top.b")));
        assert!(!waves.may_get_slopes(&var("top.d")));
        assert!(!waves.may_get_slopes(&var("top.nope")));
    }
    // the row is drawn as one: a trace with its scale, not texts
    settle(&mut state);
    let texts = texts_on_screen(&mut state);
    assert!(
        texts.iter().any(|t| t == "19.00") && texts.iter().any(|t| t == "0.00"),
        "{texts:?}"
    );
    // (`b` is a row of texts as before)
    assert!(texts.iter().any(|t| t == "0.5"), "{texts:?}");

    // A variable whose signal is already here is decided when it is added:
    // no values are to come that could bring it.
    state.update(Message::AddVariables(names(&["a", "b"])));
    assert!(state.waves_fully_loaded());
    for row in rows(&state, "a") {
        assert_eq!(
            row.analog.as_ref().map(|analog| analog.settings),
            Some(ANALOG_DEFAULT)
        );
        assert_eq!(row.height_scaling_factor, Some(height));
        assert!(!row.analog_default_pending);
    }
    for row in rows(&state, "b") {
        assert!(row.analog.is_none() && row.analog_default_pending);
    }
    assert_eq!((rows(&state, "a").len(), rows(&state, "b").len()), (2, 2));

    // It is one step with the adding: undone, the rows are gone.
    state.update(Message::Undo(1));
    assert_eq!((rows(&state, "a").len(), rows(&state, "b").len()), (1, 1));
    state.update(Message::Undo(1));
    assert!(rows(&state, "a").is_empty() && rows(&state, "d").is_empty());
    // and done again, they are what they were
    state.update(Message::Redo(1));
    assert_eq!(
        shown(&state, "a"),
        (Some(ANALOG_DEFAULT), Some(height), false)
    );
    assert_eq!(shown(&state, "b"), (None, None, true));
}

/// What the user has chosen for a row is not touched: a choice made before
/// the values are in stays, whatever it is; a row switched off stays off
/// while the run is followed and when it is reloaded; an undo back to before
/// the values were in does not lose the default.
#[test]
fn the_analog_default_does_not_override_a_choice() {
    let _rt = runtime();
    let first = MessageTarget::Explicit(VisibleItemIndex(0));
    let second = MessageTarget::Explicit(VisibleItemIndex(1));

    // chosen before the values are in: off, and another style and height
    let mut state = load(&example("examples/svcd/ams-tri.svcd"));
    waves_only(&mut state);
    let height = state.user.config.layout.analog_waveform_multiplier;
    state.update(Message::AddVariables(names(&["tri", "saw"])));
    let other = AnalogSettings {
        render_style: AnalogRenderStyle::Interpolated,
        y_axis_scale: AnalogYAxisScale::Global,
        ..Default::default()
    };
    state.update(Message::SetAnalogSettings(first, None));
    state.update(Message::SetAnalogSettings(second, Some(other)));
    state.update(Message::ItemHeightScalingFactorChange(second, 8.0));
    assert!(!state.waves_fully_loaded());
    assert_eq!(shown(&state, "tri"), (None, None, false));
    assert_eq!(shown(&state, "saw"), (Some(other), Some(8.0), false));
    wait_loaded(&mut state);
    assert_eq!(shown(&state, "tri"), (None, None, false));
    assert_eq!(shown(&state, "saw"), (Some(other), Some(8.0), false));

    // a height given before the values are in is kept by the default
    let mut state = load(&example("examples/svcd/ams-tri.svcd"));
    waves_only(&mut state);
    state.update(Message::AddVariables(names(&["tri"])));
    state.update(Message::ItemHeightScalingFactorChange(first, 2.0));
    wait_loaded(&mut state);
    assert_eq!(
        shown(&state, "tri"),
        (Some(ANALOG_DEFAULT), Some(2.0), false)
    );

    // A run followed in place (the triangle as far as its third segment):
    // the row comes up analog, is switched off, and stays off when the rest
    // of the run arrives and its signal is loaded again, and when the store
    // is reloaded.
    let run = Growing::new("examples/svcd/ams-tri.svcd", 3);
    let mut state = load(&run.store);
    waves_only(&mut state);
    state.update(Message::AddVariables(names(&["tri", "saw"])));
    wait_loaded(&mut state);
    assert_eq!(
        shown(&state, "tri"),
        (Some(ANALOG_DEFAULT), Some(height), false)
    );
    state.update(Message::SetAnalogSettings(first, None));
    state.update(Message::SetAnalogSettings(second, Some(other)));
    let chosen = (None, Some(height), false);
    assert_eq!(shown(&state, "tri"), chosen);
    run.rest();
    follow_to(&mut state, 50 * PS_US);
    assert!(state.user.waves.as_ref().unwrap().signal_generation > 0);
    assert_eq!(shown(&state, "tri"), chosen);
    assert_eq!(shown(&state, "saw"), (Some(other), Some(height), false));
    state.update(Message::ReloadWaveform(true));
    let start = Instant::now();
    while state.waves_fully_loaded() {
        state.handle_async_messages();
        state.handle_batch_commands();
        assert!(start.elapsed() < Duration::from_secs(20), "no reload");
        std::thread::sleep(Duration::from_millis(1));
    }
    wait_loaded(&mut state);
    assert_eq!(shown(&state, "tri"), chosen);
    assert_eq!(shown(&state, "saw"), (Some(other), Some(height), false));
    // (and the choice undone, the row is what it was before it)
    state.update(Message::Undo(2));
    assert_eq!(
        shown(&state, "tri"),
        (Some(ANALOG_DEFAULT), Some(height), false)
    );

    // An undo back to before the values were in: `tri` was added, `gate`
    // right after it, and only then did the values arrive.  The rows as
    // they were before `gate` have `tri` not decided yet; its values are
    // here now, and it is decided at once.
    let mut state = load(&example("examples/svcd/ams-tri.svcd"));
    waves_only(&mut state);
    state.update(Message::AddVariables(names(&["tri"])));
    state.update(Message::AddVariables(names(&["gate"])));
    wait_loaded(&mut state);
    assert_eq!(
        shown(&state, "tri"),
        (Some(ANALOG_DEFAULT), Some(height), false)
    );
    assert_eq!(shown(&state, "gate"), (None, None, false));
    state.update(Message::Undo(1));
    assert!(rows(&state, "gate").is_empty());
    assert_eq!(
        shown(&state, "tri"),
        (Some(ANALOG_DEFAULT), Some(height), false)
    );
}

/// A saved state keeps what it says: a row that was switched off is off when
/// the state is loaded, on waves that are on screen and at startup, and so
/// is a row saved before its values had come (nothing was decided: the
/// state says it is not analog).
#[test]
fn a_saved_state_keeps_its_rows_as_they_were_saved() {
    let _rt = runtime();
    let path = example("examples/svcd/ams-tri.svcd");
    let mut state = load(&path);
    waves_only(&mut state);
    let height = state.user.config.layout.analog_waveform_multiplier;
    state.update(Message::AddVariables(names(&["tri", "saw", "gate"])));
    // (saved here, the values are not in: no row is analog)
    let early = state.encode_state().unwrap();
    assert!(!early.contains("analog_default_pending"), "{early}");
    wait_loaded(&mut state);
    state.update(Message::SetAnalogSettings(
        MessageTarget::Explicit(VisibleItemIndex(0)),
        None,
    ));
    assert_eq!(shown(&state, "tri"), (None, Some(height), false));
    assert_eq!(
        shown(&state, "saw"),
        (Some(ANALOG_DEFAULT), Some(height), false)
    );
    let late = state.encode_state().unwrap();

    for (saved, saw, what) in [
        (&late, (Some(ANALOG_DEFAULT), Some(height), false), "late"),
        (&early, (None, None, false), "early"),
    ] {
        let tri = if what == "late" {
            (None, Some(height), false)
        } else {
            (None, None, false)
        };
        // taken in as a state file is, over the store on screen
        let mut state = load(&path);
        waves_only(&mut state);
        let restored: crate::state::UserState = ron::from_str(saved).unwrap();
        state.update(Message::LoadState(Box::new(restored), None));
        wait_loaded(&mut state);
        assert_eq!(shown(&state, "tri"), tri, "{what}");
        assert_eq!(shown(&state, "saw"), saw, "{what}");
        assert_eq!(shown(&state, "gate"), (None, None, false), "{what}");

        // given at startup (as `main` does: the state's waves are there
        // before the file is loaded)
        let restored: crate::state::UserState = ron::from_str(saved).unwrap();
        let mut state = SystemState::new_default_config().unwrap();
        state.user.waves = restored.waves;
        let mut state = state.with_params(StartupParams {
            waves: Some(WaveSource::File(
                Utf8PathBuf::from_path_buf(path.clone()).unwrap(),
            )),
            ..Default::default()
        });
        wait_loaded(&mut state);
        assert_eq!(shown(&state, "tri"), tri, "{what} at startup");
        assert_eq!(shown(&state, "saw"), saw, "{what} at startup");
        assert_eq!(shown(&state, "gate"), (None, None, false), "{what}");
    }
}

/// A signal that has only levels when it is added can get its slopes
/// later.  `v` of the burst fixture is levels for its first 4 ms and has its
/// slopes in the burst after that: added while a followed run has only the
/// levels (a run followed from its start), it is a row of texts that is
/// still to be decided, and it becomes an analog row when the burst arrives
/// -- with the height it was given meanwhile, and not at all if the user
/// has chosen for the row.  `clk` is a bit: decided at once.
#[test]
fn a_signal_whose_slopes_come_later_becomes_an_analog_row() {
    let _rt = runtime();
    let second = MessageTarget::Explicit(VisibleItemIndex(1));
    let third = MessageTarget::Explicit(VisibleItemIndex(2));
    let of = |row: &DisplayedVariable| {
        (
            row.analog.as_ref().map(|analog| analog.settings),
            row.height_scaling_factor,
            row.analog_default_pending,
        )
    };
    let run = Growing::new("examples/svcd/ams-burst.svcd", 1);
    let mut state = load(&run.store);
    waves_only(&mut state);
    let height = state.user.config.layout.analog_waveform_multiplier;
    // three rows of `v`, and `clk`
    for _ in 0..3 {
        state.update(Message::AddVariables(names(&["v"])));
    }
    state.update(Message::AddVariables(names(&["clk"])));
    wait_loaded(&mut state);
    for row in rows(&state, "v") {
        assert_eq!(of(row), (None, None, true));
    }
    assert_eq!(shown(&state, "clk"), (None, None, false));
    {
        let waves = state.user.waves.as_ref().unwrap().inner.as_waves().unwrap();
        assert_eq!(waves.has_slopes(&var("top.v")), Some(false));
        assert!(waves.may_get_slopes(&var("top.v")));
        assert!(!waves.may_get_slopes(&var("top.clk")));
    }
    // the second row is switched off, the third is given a height
    state.update(Message::SetAnalogSettings(second, None));
    state.update(Message::ItemHeightScalingFactorChange(third, 2.0));
    let before: Vec<_> = rows(&state, "v").into_iter().map(of).collect();
    assert_eq!(
        before,
        [
            (None, None, true),
            (None, None, false),
            (None, Some(2.0), true)
        ]
    );

    // the burst arrives
    run.rest();
    follow_to(&mut state, 6 * AS_MS);
    {
        let waves = state.user.waves.as_ref().unwrap().inner.as_waves().unwrap();
        assert_eq!(waves.has_slopes(&var("top.v")), Some(true));
    }
    let after: Vec<_> = rows(&state, "v").into_iter().map(of).collect();
    assert_eq!(
        after,
        [
            (Some(ANALOG_DEFAULT), Some(height), false),
            (None, None, false),
            (Some(ANALOG_DEFAULT), Some(2.0), false)
        ]
    );
    assert_eq!(shown(&state, "clk"), (None, None, false));
    // (added now, it is an analog row at once)
    state.update(Message::AddVariables(names(&["v"])));
    let rows = rows(&state, "v");
    assert_eq!(rows.len(), 4);
    assert_eq!(of(rows[3]), (Some(ANALOG_DEFAULT), Some(height), false));
    // and the row is drawn as one: a trace with its scale
    settle(&mut state);
    let texts = texts_on_screen(&mut state);
    assert!(texts.iter().any(|t| t.ends_with(" V")), "{texts:?}");
}

/// The same when the store is read again instead of followed: the row
/// added while `v` had only levels is still to be decided after the reload,
/// and its signal has slopes then.
#[test]
fn a_signal_whose_slopes_come_with_a_reload_becomes_an_analog_row() {
    let _rt = runtime();
    let run = Growing::new("examples/svcd/ams-burst.svcd", 1);
    let mut state = load(&run.store);
    waves_only(&mut state);
    let height = state.user.config.layout.analog_waveform_multiplier;
    state.update(Message::AddVariables(names(&["v", "clk"])));
    wait_loaded(&mut state);
    assert_eq!(shown(&state, "v"), (None, None, true));
    assert_eq!(shown(&state, "clk"), (None, None, false));
    run.rest();
    state.update(Message::ReloadWaveform(true));
    let start = Instant::now();
    while state.waves_fully_loaded() {
        state.handle_async_messages();
        state.handle_batch_commands();
        assert!(start.elapsed() < Duration::from_secs(20), "no reload");
        std::thread::sleep(Duration::from_millis(1));
    }
    wait_loaded(&mut state);
    assert_eq!(max_time(&state), Some(BigInt::from(6 * AS_MS)));
    assert_eq!(
        shown(&state, "v"),
        (Some(ANALOG_DEFAULT), Some(height), false)
    );
    assert_eq!(shown(&state, "clk"), (None, None, false));
}

/// What is on screen at the two ends of the scale of an analog row: the
/// digits the range shown needs, each bound rounded as a decimal number,
/// and the unit the store has for the signal.
#[test]
fn the_scale_of_an_analog_row_has_its_digits_and_its_unit() {
    let _rt = runtime();
    let labels_of = |store: &str, name: &str, height: Option<f32>| {
        let mut state = load(&example(store));
        waves_only(&mut state);
        add_analog(&mut state, name, AnalogRenderStyle::Step);
        if let Some(height) = height {
            state.update(Message::ItemHeightScalingFactorChange(
                MessageTarget::Explicit(VisibleItemIndex(0)),
                height,
            ));
        }
        settle(&mut state);
        texts_on_screen(&mut state)
    };
    let has = |texts: &[String], label: &str| {
        assert!(texts.iter().any(|t| t == label), "{label} in {texts:?}");
    };
    let has_not = |texts: &[String], label: &str| {
        assert!(!texts.iter().any(|t| t == label), "{label} in {texts:?}");
    };

    // A row as high as an analog row is when added has a scale: ticks at
    // multiples of 1, 2 or 5 times a power of ten, written alike, with one
    // prefix of the unit.  `tri` is in volts and runs from 0 to 10.625 V.
    let tri = labels_of("examples/svcd/ams-tri.svcd", "tri", None);
    for label in ["0 V", "5 V", "10 V"] {
        has(&tri, label);
    }
    has_not(&tri, "10.62 V");
    // `saw` has no unit: the numbers alone
    let saw = labels_of("examples/svcd/ams-tri.svcd", "saw", None);
    for label in ["0", "5", "10"] {
        has(&saw, label);
    }
    // the integrator goes from 1 to 1.0000174975: the ticks have the
    // digits that tell them apart
    let integ = labels_of("examples/svcd/ams-integ.svcd", "x", None);
    for label in ["1.000000", "1.000005", "1.000010", "1.000015"] {
        has(&integ, label);
    }
    // the whole burst run: a ramp left behind runs to -1e9 V, which with a
    // unit is a prefix and not an exponent
    let burst = labels_of("examples/svcd/ams-burst.svcd", "v", None);
    has(&burst, "-500 MV");
    has(&burst, "0 V");

    // In a row too low for a scale: the two ends in one label, the unit
    // once, with the digits the range needs, each bound rounded as a
    // decimal number.  `tri`'s last ramp ends at 10.625 V: 10.63, not the
    // 10.62 of the binary number rounded to even.
    let tri = labels_of("examples/svcd/ams-tri.svcd", "tri", Some(1.0));
    has(&tri, "[0.00, 10.63] V");
    // (`saw`'s last tooth runs on to 10, which two decimals say exactly)
    let saw = labels_of("examples/svcd/ams-tri.svcd", "saw", Some(1.0));
    has(&saw, "[0.00, 10.00]");
    // (two decimals of the integrator are "1.00" twice)
    let integ = labels_of("examples/svcd/ams-integ.svcd", "x", Some(1.0));
    has(&integ, "[1.000000, 1.000017]");
    // (the burst's top is 2.9375 V; its two ends are in two prefixes)
    let burst = labels_of("examples/svcd/ams-burst.svcd", "v", Some(1.0));
    has(&burst, "[-1.00 GV, 2.94 V]");
}

/// Handles messages until `done` holds (or fails the test after 10 s)
fn pump_until(state: &mut SystemState, what: &str, done: impl Fn(&SystemState) -> bool) {
    let start = Instant::now();
    while !done(state) {
        state.handle_async_messages();
        state.handle_batch_commands();
        assert!(
            start.elapsed() < Duration::from_secs(10),
            "{what}: timed out"
        );
        std::thread::sleep(Duration::from_millis(1));
    }
}

/// Handles messages for a while, for checking that nothing happens
fn pump_for(state: &mut SystemState, how_long: Duration) {
    let start = Instant::now();
    while start.elapsed() < how_long {
        state.handle_async_messages();
        state.handle_batch_commands();
        std::thread::sleep(Duration::from_millis(1));
    }
}

/// A store whose run seals a segment, or ends, is followed in place by
/// default: no dialog, though files are reloaded only when the user says
/// so; the new part is added to what was shown, which is not loaded again
#[test]
fn a_store_whose_run_seals_more_is_followed_without_asking() {
    let _rt = runtime();
    let run = Growing::new("examples/svcd/ams-tri.svcd", 3);
    let mut state = load(&run.store);
    assert_eq!(state.autoreload_files(), crate::config::AutoLoad::Ask);
    assert!(state.follow_live_stores());
    assert_eq!(max_time(&state), Some(BigInt::from(22 * PS_US)));
    let cache_generation = state.user.waves.as_ref().unwrap().cache_generation;

    run.rest();
    state.update(Message::SvcdSealed);
    assert!(state.user.show_reload_suggestion.is_none(), "no dialog");
    pump_until(&mut state, "follow", |s| {
        s.waves_fully_loaded() && max_time(s) == Some(BigInt::from(50 * PS_US))
    });
    assert!(state.user.show_reload_suggestion.is_none(), "no dialog");
    // followed, not reloaded: the list of variables was not rebuilt
    assert_eq!(
        state.user.waves.as_ref().unwrap().cache_generation,
        cache_generation
    );
}

/// The segment a run is still writing grew: followed in place by default
#[test]
fn a_store_whose_open_segment_grows_is_followed_without_asking() {
    let _rt = runtime();
    let run = Growing::new("examples/svcd/ams-tri.svcd", 3);
    let mut state = load(&run.store);
    run.rest();
    state.update(Message::SvcdTailGrew);
    pump_until(&mut state, "follow", |s| {
        s.waves_fully_loaded() && max_time(s) == Some(BigInt::from(50 * PS_US))
    });
    assert!(state.user.show_reload_suggestion.is_none(), "no dialog");
}

/// With `follow_live_stores = false` a growing store is a changed file
/// again: the open segment's growth is not followed, and a sealed segment
/// asks (`autoreload_files = "Ask"`, the default)
#[test]
fn without_following_a_growing_store_is_a_changed_file() {
    let _rt = runtime();
    let run = Growing::new("examples/svcd/ams-tri.svcd", 3);
    let mut state = load(&run.store);
    state.user.config.follow_live_stores = false;
    assert!(!state.follow_live_stores());
    run.rest();

    state.update(Message::SvcdTailGrew);
    pump_for(&mut state, Duration::from_millis(300));
    assert_eq!(max_time(&state), Some(BigInt::from(22 * PS_US)));
    assert!(state.user.show_reload_suggestion.is_none());

    state.update(Message::SvcdSealed);
    assert!(state.user.show_reload_suggestion.is_some(), "asks");
    pump_for(&mut state, Duration::from_millis(300));
    assert_eq!(max_time(&state), Some(BigInt::from(22 * PS_US)));
}

/// A plain file that changes still asks by default (the setting is about
/// stores only)
#[test]
fn a_changed_file_still_asks() {
    let _rt = runtime();
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("counter.vcd");
    std::fs::copy(example("examples/counter.vcd"), &path).unwrap();
    let mut state = load(&path);
    assert!(state.follow_live_stores());
    state.update(Message::SuggestReloadWaveform);
    assert!(state.user.show_reload_suggestion.is_some(), "asks");
}

/// A seal while Surfer is still loading the store (as when it is started
/// on a run that seals at once) is followed after the load, not asked about
#[test]
fn a_seal_during_the_load_is_followed_after_it() {
    let _rt = runtime();
    let run = Growing::new("examples/svcd/ams-tri.svcd", 3);
    let mut state = SystemState::new_default_config()
        .unwrap()
        .with_params(StartupParams {
            waves: Some(WaveSource::File(
                Utf8PathBuf::from_path_buf(run.store.clone()).unwrap(),
            )),
            ..Default::default()
        });
    // (the store is not on screen yet)
    assert!(
        state
            .user
            .waves
            .as_ref()
            .is_none_or(|w| !w.inner.body_loaded())
    );
    run.rest();
    state.update(Message::SvcdSealed);
    assert!(state.user.show_reload_suggestion.is_none(), "no dialog");
    pump_until(&mut state, "load and follow", |s| {
        s.user.waves.is_some()
            && s.waves_fully_loaded()
            && max_time(s) == Some(BigInt::from(50 * PS_US))
    });
    assert!(state.user.show_reload_suggestion.is_none(), "no dialog");
}

/// A store followed in place has only what it gained read: the signals
/// shown are brought up to it by appending that, and are then what a load
/// of the whole store gives (also where a step went on in the segment that
/// arrived, ams-select).  A store of records r1 (select.svcd, before
/// stores had exact times) is loaded again each time, as before.
#[test]
fn a_followed_store_has_what_it_gained_appended() {
    let _rt = runtime();
    for (example, appending) in [
        ("examples/svcd/ams-tri.svcd", true),
        ("examples/svcd/ams-select.svcd", true),
        ("examples/svcd/ams-integ.svcd", true),
        ("examples/svcd/select.svcd", false),
    ] {
        let total =
            std::fs::read_to_string(get_project_root().unwrap().join(example).join("manifest"))
                .unwrap()
                .lines()
                .count();
        let run = Growing::new(example, 1);
        let mut state = load(&run.store);
        waves_only(&mut state);
        let top = {
            let waves = state.user.waves.as_ref().unwrap();
            waves.inner.as_waves().unwrap().root_scopes()[0].clone()
        };
        state.update(Message::AddScope(top, true));
        wait_loaded(&mut state);
        for n in 2..=total {
            run.to(n);
            // (a store unit change loads everything again: none of these has one
            // after its first segments, burst has)
            let waited = Instant::now();
            loop {
                assert!(state.svcd_follow(), "the store on screen is followed");
                state.handle_async_messages();
                state.handle_batch_commands();
                let snap = svcd::Snapshot::open(&run.store, held_hierarchy(&state)).unwrap();
                if state.waves_fully_loaded() && held_table(&state) == snap.time_table() {
                    break;
                }
                assert!(waited.elapsed() < Duration::from_secs(20), "{example}: {n}");
                std::thread::sleep(Duration::from_millis(1));
            }
            // what is held is what a load of the store as it is gives
            let snap = svcd::Snapshot::open(&run.store, held_hierarchy(&state)).unwrap();
            let held = held_signals(&state);
            let ids: Vec<_> = held.iter().map(|s| s.signal_ref()).collect();
            let whole = snap.load_signals(&ids).unwrap();
            for (h, w) in held.iter().zip(&whole) {
                assert_eq!(
                    signal_bits(h),
                    signal_bits(w),
                    "{example}, {n} segments: {:?}",
                    h.signal_ref()
                );
            }
        }
        let appends = with_container(&state, |c| c.svcd_appends);
        if appending {
            assert!(
                appends >= total - 2,
                "{example}: {appends} appends of {} growths",
                total - 1
            );
        } else {
            assert_eq!(appends, 0, "{example}");
        }
    }
}

fn with_container<T>(
    state: &SystemState,
    f: impl FnOnce(&crate::wellen::WellenContainer) -> T,
) -> T {
    let waves = state.user.waves.as_ref().unwrap();
    let crate::wave_container::WaveContainer::Wellen(c) = waves.inner.as_waves().unwrap() else {
        panic!("not a wellen container");
    };
    f(c)
}

fn held_hierarchy(state: &SystemState) -> std::sync::Arc<wellen::Hierarchy> {
    with_container(state, |c| c.hierarchy.clone())
}

fn held_table(state: &SystemState) -> Vec<u64> {
    with_container(state, |c| c.time_table.as_ref().clone())
}

fn held_signals(state: &SystemState) -> Vec<wellen::Signal> {
    with_container(state, |c| {
        let mut v: Vec<_> = c.signals.values().map(|s| (**s).clone()).collect();
        v.sort_by_key(|s| s.signal_ref());
        v
    })
}

/// A signal's changes, reals by their bits (a NaN is not equal to itself)
fn signal_bits(s: &wellen::Signal) -> Vec<(u32, String)> {
    s.iter_changes()
        .map(|(i, v)| {
            let v = match v {
                wellen::SignalValueRef::Real(r) => format!("{:x}", r.to_bits()),
                wellen::SignalValueRef::RealSlope(r) => {
                    format!("{:x} {:x} {}", r.level.to_bits(), r.slope.to_bits(), r.age)
                }
                other => format!("{other:?}"),
            };
            (i, v)
        })
        .collect()
}

/// The dots of the data points of the (one) analog row, as the draw just
/// done made them
fn analog_points(state: &SystemState) -> Vec<(f32, f64)> {
    use crate::drawing_canvas::{AnalogDrawingCommands, DrawingCommands};
    let draw_data = state.draw_data.borrow();
    let Some(Some(crate::CachedDrawData::WaveDrawData(data))) = draw_data.first() else {
        panic!("nothing drawn")
    };
    data.draw_commands
        .values()
        .find_map(|c| match c {
            DrawingCommands::Analog(AnalogDrawingCommands::Ready { points, .. }) => {
                Some(points.clone())
            }
            _ => None,
        })
        .expect("an analog row that is ready")
}

/// Data points: a dot at each sample of an analog row in view, asked for
/// from the row's menu or with `item_set_analog_points`; none by default,
/// and none when switched off again
#[test]
fn data_points_are_the_samples_in_view() {
    let _rt = runtime();
    let mut state = load(&example("examples/svcd/ams-tri.svcd"));
    waves_only(&mut state);
    let item = add_analog(&mut state, "tri", AnalogRenderStyle::Step);
    settle(&mut state);
    assert!(analog_points(&state).is_empty(), "no dots by default");

    assert!(matches!(
        parse(&state, "item_set_analog_points on"),
        Some(Message::SetAnalogPoints(
            MessageTarget::CurrentSelection,
            true
        ))
    ));
    assert!(matches!(
        parse(&state, "item_set_analog_points off"),
        Some(Message::SetAnalogPoints(
            MessageTarget::CurrentSelection,
            false
        ))
    ));

    let row = MessageTarget::Explicit(crate::displayed_item_tree::VisibleItemIndex(0));
    state.update(Message::SetAnalogPoints(row, true));
    settle(&mut state);
    let points = analog_points(&state);
    let entry = entry_of(&state, item).unwrap();
    let cache = entry.get().unwrap();
    let end = num::ToPrimitive::to_u64(&max_time(&state).unwrap()).unwrap();
    let samples = cache.samples_in(0, end, usize::MAX).unwrap();
    assert!(!samples.is_empty());
    assert_eq!(points.len(), samples.len(), "{points:?}");
    for (&(_, v), (_, sv)) in points.iter().zip(&samples) {
        assert_eq!(v.to_bits(), sv.to_bits());
    }
    assert!(points.windows(2).all(|w| w[0].0 <= w[1].0), "in time order");
    // (its other settings kept)
    let waves = state.user.waves.as_ref().unwrap();
    let crate::displayed_item::DisplayedItem::Variable(var) = &waves.displayed_items[&item] else {
        panic!("a variable")
    };
    let settings = var.analog.as_ref().unwrap().settings;
    assert!(settings.show_points);
    assert_eq!(settings.render_style, AnalogRenderStyle::Step);

    state.update(Message::SetAnalogPoints(row, false));
    settle(&mut state);
    assert!(analog_points(&state).is_empty(), "switched off");
}

/// Hovering over an analog row's value reads the row at the cursor against
/// each marker: the value at each, the difference and the slope
#[test]
fn an_analog_value_reads_against_the_markers() {
    let _rt = runtime();
    let mut state = load(&example("examples/svcd/ams-tri.svcd"));
    waves_only(&mut state);
    let item = add_analog(&mut state, "tri", AnalogRenderStyle::Step);
    settle(&mut state);
    let field = crate::displayed_item::DisplayedFieldRef {
        item,
        field: vec![],
    };
    let cursor = BigUint::from(3 * PS_US);
    state.update(Message::CursorSet(BigInt::from(3 * PS_US)));
    let deltas = |state: &SystemState| {
        state.analog_marker_deltas(state.user.waves.as_ref().unwrap(), &field, &cursor)
    };
    assert_eq!(deltas(&state), None, "no marker, nothing to read against");

    state.update(Message::AddMarker {
        time: BigInt::from(PS_US),
        name: Some("start".to_string()),
        move_focus: false,
    });
    let text = deltas(&state).expect("a marker");
    let entry = entry_of(&state, item).unwrap();
    let cache = entry.get().unwrap();
    let at_cursor = cache.shown_value_at(3 * PS_US, false).unwrap();
    let at_marker = cache.shown_value_at(PS_US, false).unwrap();
    let lines: Vec<&str> = text.lines().collect();
    assert_eq!(lines.len(), 3, "{text}");
    assert!(lines[0].starts_with("Cursor ("), "{text}");
    assert!(
        lines[0].ends_with(&crate::analog_renderer::format_quantity(
            at_cursor,
            Some("V")
        )),
        "{text}"
    );
    assert!(lines[1].starts_with("0: start ("), "{text}");
    let dy = at_cursor - at_marker;
    assert!(
        lines[2].contains(&crate::analog_renderer::format_quantity(dy, Some("V"))),
        "{text}"
    );
    // (over 2 us)
    assert!(
        lines[2].contains(&format!(
            "slope {}/s",
            crate::analog_renderer::format_quantity(dy / 2e-6, Some("V"))
        )),
        "{text}"
    );
}

/// The spectrum pane's FFT of `top.<name>` as it is now (taken again where
/// what it is of has changed)
fn fft_of(
    state: &mut SystemState,
    name: &str,
) -> Result<std::sync::Arc<crate::freq_table::Table>, String> {
    use crate::wave_container::{VariableRef, VariableRefExt};
    let var = VariableRef::from_hierarchy_string(&format!("top.{name}"));
    let waves = state.user.waves.as_ref();
    state.spectrum_view.update_ffts(&state.user.spectrum, waves);
    state.spectrum_view.table(&crate::fft::fft_key(&var))
}

/// The FFT of an analog row: two whole periods of `tri` (0 to 1 V and back
/// every 2 us) between two markers read the triangle's Fourier series, a
/// cosine of 8·0.5/π² V at 500 kHz starting at its minimum (180°) and
/// the odd harmonics at 1/k² of it, with its mean at 0 Hz
#[test]
fn the_fft_of_a_row_between_two_markers() {
    use crate::fft::{FftSpan, FftWindow};
    use crate::wave_container::{VariableRef, VariableRefExt};
    let _rt = runtime();
    let mut state = load(&example("examples/svcd/ams-tri.svcd"));
    waves_only(&mut state);
    add_analog(&mut state, "tri", AnalogRenderStyle::Step);
    settle(&mut state);
    let tri = VariableRef::from_hierarchy_string("top.tri");

    let Some(Message::SpectrumFftAdd(var)) = parse(&state, "spectrum_fft_add top.tri") else {
        panic!("spectrum_fft_add parses")
    };
    assert_eq!(var, tri);
    state.update(Message::SpectrumFftAdd(var));
    assert!(state.user.spectrum.open);
    assert_eq!(state.user.spectrum.ffts, std::slice::from_ref(&tri));
    assert_eq!(state.user.spectrum.columns.len(), 1);
    assert_eq!(state.user.spectrum.columns[0].label(1), "top.tri (FFT)");
    for (cmd, msg) in [
        (
            "spectrum_fft_window rectangular",
            Message::SpectrumFftWindow(FftWindow::Rectangular),
        ),
        (
            "spectrum_fft_span markers",
            Message::SpectrumFftSpan(FftSpan::Markers),
        ),
        (
            "spectrum_fft_points 16384",
            Message::SpectrumFftPoints(16384),
        ),
    ] {
        let parsed = parse(&state, cmd).unwrap_or_else(|| panic!("{cmd} parses"));
        assert_eq!(format!("{parsed:?}"), format!("{msg:?}"));
        state.update(parsed);
    }
    assert!(
        parse(&state, "spectrum_fft_points 1000").is_none(),
        "a power of two"
    );
    assert!(parse(&state, "spectrum_fft_window kaiser").is_none());

    let err = fft_of(&mut state, "tri").unwrap_err();
    assert!(err.contains("two markers"), "{err}");
    for (t, name) in [(0, "a"), (4 * PS_US, "b")] {
        state.update(Message::AddMarker {
            time: BigInt::from(t),
            name: Some(name.to_string()),
            move_focus: false,
        });
    }
    let table = fft_of(&mut state, "tri").expect("an FFT");
    let plot = &table.plots[0];
    assert_eq!(plot.kind, crate::freq_table::TableKind::Fft);
    assert!(plot.title.contains("16384 points"), "{}", plot.title);
    assert_eq!(plot.freq.len(), 16384 / 2 + 1);
    // (bins 1/4 us apart)
    assert!((plot.freq[1] - 250e3).abs() < 1e-6, "{}", plot.freq[1]);
    let col = &plot.columns[0];
    assert_eq!(col.name, "top.tri");
    let amp = |k: usize| col.power(k).sqrt();
    let fundamental = 8.0 * 0.5 / (std::f64::consts::PI * std::f64::consts::PI);
    assert!((amp(0) - 0.5).abs() < 1e-6, "mean {}", amp(0));
    assert!((amp(2) - fundamental).abs() < 1e-6, "{}", amp(2));
    assert!((col.phase_deg(2).unwrap().abs() - 180.0).abs() < 1e-3);
    assert!((amp(6) - fundamental / 9.0).abs() < 1e-6, "{}", amp(6));
    assert!((amp(10) - fundamental / 25.0).abs() < 1e-6, "{}", amp(10));
    for k in [1, 3, 4, 5, 8] {
        assert!(amp(k) < 1e-6, "bin {k}: {}", amp(k));
    }

    // taken again when what it is of changes: the window
    state.update(Message::SpectrumFftWindow(FftWindow::Hann));
    let hann = fft_of(&mut state, "tri").unwrap();
    assert!(!std::sync::Arc::ptr_eq(&hann, &table));
    // (and not when nothing has)
    assert!(std::sync::Arc::ptr_eq(
        &hann,
        &fft_of(&mut state, "tri").unwrap()
    ));

    // the view: what there is of the signal in it
    state.update(Message::SpectrumFftSpan(FftSpan::View));
    let view = fft_of(&mut state, "tri").unwrap();
    assert!(view.plots[0].freq[1] < 250e3);

    // removed with its column, or by command
    let Some(Message::SpectrumFftRemove(var)) = parse(&state, "spectrum_fft_remove top.tri") else {
        panic!("spectrum_fft_remove parses")
    };
    state.update(Message::SpectrumFftRemove(var));
    assert!(state.user.spectrum.ffts.is_empty());
    assert!(state.user.spectrum.columns.is_empty());
}

/// An FFT of a row that is not an analog one, or not shown, says what to do
#[test]
fn the_fft_of_a_row_that_cannot_be_taken_says_why() {
    use crate::wave_container::{VariableRef, VariableRefExt};
    let _rt = runtime();
    let mut state = load(&example("examples/svcd/ams-tri.svcd"));
    waves_only(&mut state);
    state.update(Message::SpectrumFftAdd(VariableRef::from_hierarchy_string(
        "top.tri",
    )));
    let err = fft_of(&mut state, "tri").unwrap_err();
    assert!(err.contains("not shown"), "{err}");
    state.update(Message::AddVariables(vec![
        VariableRef::from_hierarchy_string("top.gate"),
    ]));
    state.update(Message::SpectrumFftAdd(VariableRef::from_hierarchy_string(
        "top.gate",
    )));
    crate::tests::analog_slope::program::wait_for(
        &mut state,
        "gate",
        SystemState::waves_fully_loaded,
    );
    let err = fft_of(&mut state, "gate").unwrap_err();
    assert!(err.contains("not an analog row"), "{err}");
    // the column of a table removed: the FFT goes with it
    let column = state.user.spectrum.columns[0].clone();
    state.user.spectrum.columns.retain(|c| *c != column);
    state.user.spectrum.retain_ffts();
    assert_eq!(state.user.spectrum.ffts.len(), 1);
}

/// A store the Verilator drop-in wrote opens as the VCD the stock runtime
/// wrote for the same run (libsvcd/tests/make-vlt-fixture.sh): the same
/// rows, and at every dump the same value and time of the last change
#[test]
fn a_verilator_store_shows_what_its_vcd_shows() {
    let _rt = runtime();
    let data = get_project_root().unwrap().join("libsvcd/rust/tests/data");
    let rows = [
        "TOP.vlt_types.bitv",
        "TOP.vlt_types.cnt",
        "TOP.vlt_types.s5",
        "TOP.vlt_types.q33",
        "TOP.vlt_types.q64",
        "TOP.vlt_types.w100",
        "TOP.vlt_types.r",
        "TOP.vlt_types.ev",
        "TOP.vlt_types.quiet",
        "TOP.vlt_types.u2.y",
    ];
    let open = |name: &str| {
        let mut state = load(&data.join(name));
        state.update(Message::AddVariables(rows.iter().map(|r| var(r)).collect()));
        wait_loaded(&mut state);
        state
    };
    let values = |state: &SystemState| -> Vec<String> {
        let waves = state.user.waves.as_ref().unwrap();
        let c = waves.inner.as_waves().unwrap();
        assert!(c.is_fully_loaded());
        let mut out = Vec::new();
        // tb.cpp dumps every 250 ticks of 10 ps to 150 750
        for t in (0..=151_000u64).step_by(250) {
            for r in rows {
                let q = c.query_variable(&var(r), &BigUint::from(t)).unwrap();
                out.push(format!("{r} at {t}: {:?}", q.and_then(|q| q.current)));
            }
        }
        out
    };
    let vcd = values(&open("vlt-types.vcd"));
    for r in rows {
        assert!(
            vcd.iter()
                .any(|v| v.starts_with(&format!("{r} at")) && !v.ends_with("None")),
            "{r} has values"
        );
    }
    for store in [
        "vlt-types.svcd",
        "vlt-types-mt.svcd",
        "vlt-types-defer.svcd",
    ] {
        let state = open(store);
        assert_eq!(
            state.user.waves.as_ref().unwrap().displayed_items.len(),
            rows.len(),
            "{store}: every row is there"
        );
        assert_eq!(values(&state), vcd, "{store}");
    }
}
