// SPDX-License-Identifier: GPL-3.0-or-later
//
// The control channel from Rust: fake pages (svcd::testing) for the
// status, the commands, the registry and leases, the waits and the time
// conversions; then a real writer (libsvcd's tests/ctl_writer), started
// paused, stepped and run to the end.
//
// The real-writer test runs when SVCD_CTL_WRITER names ctl_writer, or,
// without it, when ../build/ctl_writer exists (a libsvcd build: `smak` in
// libsvcd); SVCD_CTL_WRITER=0 (or empty) skips it.

use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::Arc;
use std::time::{Duration, Instant};

use num_bigint::BigUint;
use svcd::ctl::{self, Wait, Waited};
use svcd::testing::{DEAD_PID, FakePage, FakeStatus, fake_control, hostname};
use svcd::{Cause, Control, Reach, RunState, Snapshot, Update};

fn me() -> i32 {
    std::process::id() as i32
}

fn local(store: &Path) -> Control {
    match svcd::control(store) {
        Reach::Local(c) => c,
        other => panic!("{}: not a local control: {other:?}", store.display()),
    }
}

#[test]
fn fake_status_round_trips() {
    let d = tempfile::tempdir().unwrap();
    let st = FakeStatus {
        state: RunState::Paused,
        cause: Some(Cause::Until),
        t: 120,
        t_hold: 125,
        t_next: Some(130),
        until: Some(125),
        by: Some((4242, true)),
        lost: true,
        unit: (1, -9),
        ..FakeStatus::default()
    };
    let page = fake_control(d.path(), &st);
    let c = local(d.path());
    let s = c.status();
    assert_eq!(s.state, RunState::Paused);
    assert_eq!(s.cause, Some(Cause::Until));
    assert_eq!(
        (s.t, s.t_hold, s.t_next, s.until),
        (120, 125, Some(130), Some(125))
    );
    assert_eq!(s.steps_left, None);
    assert_eq!(s.by, Some((4242, true)));
    assert!(s.lost && !s.stopping && !s.read_only);
    assert!(s.can_pause && s.can_step && s.can_until && s.can_seal && s.can_stop);
    assert!(!s.can_select);
    assert_eq!(s.unit, (1, -9));
    assert_eq!(c.unit(), (1, -9));
    assert_eq!(
        (s.host.as_str(), s.pid, s.dialect.as_str()),
        (hostname().as_str(), me(), "nvc")
    );

    // the writer publishes: the next status has it, with a new generation
    let fp = FakePage::open(&page);
    let g = s.generation;
    fp.publish(
        &FakeStatus {
            state: RunState::Running,
            t: 130,
            t_hold: 130,
            steps_left: Some(3),
            ..st.clone()
        },
        false,
    );
    let s = c.status();
    assert_eq!(
        (s.state, s.t, s.steps_left),
        (RunState::Running, 130, Some(3))
    );
    assert_ne!(s.generation, g);
    assert_eq!(s.generation, c.generation());
    assert!(c.alive());
}

#[test]
fn fake_reach_and_states() {
    let base = tempfile::tempdir().unwrap();
    let dir = |name: &str| {
        let p = base.path().join(name);
        std::fs::create_dir(&p).unwrap();
        p
    };

    let none = dir("none");
    assert!(matches!(svcd::control(&none), Reach::None));

    let remote = dir("remote");
    fake_control(
        &remote,
        &FakeStatus {
            host: Some("elsewhere".into()),
            ..FakeStatus::default()
        },
    );
    match svcd::control(&remote) {
        Reach::Remote { host, pid } => assert_eq!((host.as_str(), pid), ("elsewhere", me())),
        other => panic!("remote: {other:?}"),
    }

    let gone = dir("gone");
    fake_control(
        &gone,
        &FakeStatus {
            state: RunState::Gone,
            ..FakeStatus::default()
        },
    );
    match svcd::control(&gone) {
        Reach::Gone { pid } => assert_eq!(pid, DEAD_PID),
        other => panic!("gone: {other:?}"),
    }

    let pausing = dir("pausing");
    fake_control(
        &pausing,
        &FakeStatus {
            state: RunState::Pausing,
            ..FakeStatus::default()
        },
    );
    assert_eq!(local(&pausing).status().state, RunState::Pausing);

    let closed = dir("closed");
    fake_control(
        &closed,
        &FakeStatus {
            state: RunState::Closed,
            cause: Some(Cause::Finished),
            t: 2_000_000,
            ..FakeStatus::default()
        },
    );
    let s = local(&closed).status();
    assert_eq!(
        (s.state, s.cause, s.t),
        (RunState::Closed, Some(Cause::Finished), 2_000_000)
    );

    let ro = dir("ro");
    fake_control(
        &ro,
        &FakeStatus {
            state: RunState::Paused,
            read_only: true,
            ..FakeStatus::default()
        },
    );
    let c = local(&ro);
    let s = c.status();
    assert!(s.read_only && !s.can_pause && !s.can_step && !s.can_until && !s.can_seal);
    assert_eq!(s.state, RunState::Paused);
    let e = c.step(1).unwrap_err();
    assert!(e.0.contains("read-only"), "{e}");
    assert!(c.run().is_err() && c.seal().is_err());
}

#[test]
fn commands_set_the_fields() {
    let d = tempfile::tempdir().unwrap();
    let st = FakeStatus {
        state: RunState::Running,
        t: 50,
        t_hold: 50,
        ..FakeStatus::default()
    };
    let page = fake_control(d.path(), &st);
    let fp = FakePage::open(&page);
    let c = local(d.path());

    assert_eq!(c.step(3).unwrap(), 1);
    let k = fp.command();
    assert_eq!(
        (k.cmd, k.arg, k.flags, k.pid, k.seq),
        (ctl::SVCD_CTL_STEP, 3, ctl::SVCD_CTL_F_LEASE, me(), 1)
    );
    // a step is not a pause in waiting
    assert_eq!(c.status().state, RunState::Running);

    assert_eq!(c.pause(false).unwrap(), 2);
    let k = fp.command();
    assert_eq!(
        (k.cmd, k.arg, k.flags, k.pid, k.seq),
        (ctl::SVCD_CTL_PAUSE, 0, 0, me(), 2)
    );
    assert_eq!(c.status().state, RunState::Pausing);
    // taken in: paused
    fp.publish(
        &FakeStatus {
            state: RunState::Paused,
            cause: Some(Cause::Pause),
            by: Some((me(), false)),
            ..st.clone()
        },
        true,
    );
    let s = c.status();
    assert_eq!(
        (s.state, s.cause, s.by),
        (RunState::Paused, Some(Cause::Pause), Some((me(), false)))
    );
    assert_eq!(
        c.wait(Wait::Paused, 2, Some(Duration::from_secs(1))),
        Waited::Done
    );

    c.pause(true).unwrap();
    assert_eq!(fp.command().flags, ctl::SVCD_CTL_F_LEASE);

    c.run_until(150_000_000).unwrap();
    let k = fp.command();
    assert_eq!(
        (k.cmd, k.arg, k.flags, k.seq),
        (ctl::SVCD_CTL_UNTIL, 150_000_000, ctl::SVCD_CTL_F_LEASE, 4)
    );

    c.run().unwrap();
    let k = fp.command();
    assert_eq!(
        (k.cmd, k.arg, k.flags),
        (ctl::SVCD_CTL_RUN, 0, ctl::SVCD_CTL_F_LEASE)
    );

    assert_eq!(c.seal().unwrap(), 1);
    assert_eq!(fp.command().seal_gen, 1);
    assert_eq!(fp.command().seq, 5, "a seal is not a command");

    c.stop().unwrap();
    let k = fp.command();
    assert_eq!((k.cmd, k.flags, k.seq), (ctl::SVCD_CTL_STOP, 0, 6));

    assert!(c.step(0).is_err());
    assert_eq!(fp.command().seq, 6);

    // a writer without the caps
    let d2 = tempfile::tempdir().unwrap();
    fake_control(
        d2.path(),
        &FakeStatus {
            caps: ctl::SVCD_CTL_CAP_PAUSE,
            ..FakeStatus::default()
        },
    );
    let c2 = local(d2.path());
    let s = c2.status();
    assert!(s.can_pause && !s.can_step && !s.can_until && !s.can_seal && !s.can_stop);
    let e = c2.step(1).unwrap_err();
    assert!(e.0.contains("does not support"), "{e}");
    assert!(c2.run_until(5).is_err() && c2.seal().is_err() && c2.stop().is_err());
    assert!(c2.pause(true).is_ok() && c2.run().is_ok());
}

#[test]
fn wait_gen_wakes() {
    let d = tempfile::tempdir().unwrap();
    let page = fake_control(d.path(), &FakeStatus::default());
    let c = local(d.path());
    let g = c.generation();
    assert!(!c.wait_gen(g, Duration::from_millis(100)), "nothing moved");
    let t0 = Instant::now();
    let bumper = std::thread::spawn(move || {
        std::thread::sleep(Duration::from_millis(150));
        FakePage::open(&page).bump_gen();
    });
    assert!(c.wait_gen(g, Duration::from_secs(10)));
    let el = t0.elapsed();
    bumper.join().unwrap();
    assert!(
        el >= Duration::from_millis(140) && el < Duration::from_secs(2),
        "{el:?}"
    );
    assert_ne!(c.generation(), g);
    // a stale generation returns at once
    let t0 = Instant::now();
    assert!(c.wait_gen(g, Duration::from_secs(10)));
    assert!(t0.elapsed() < Duration::from_millis(50));
}

#[test]
fn time_conversions() {
    let d = tempfile::tempdir().unwrap();
    fake_control(d.path(), &FakeStatus::default()); // 1 fs
    let c = local(d.path());
    let ns = -9;
    assert_eq!(c.to_units(&BigUint::from(15u32), ns), Some(15_000_000));
    assert_eq!(c.to_ticks(15_000_000, ns), BigUint::from(15u32));
    assert_eq!(c.to_ticks(15_999_999, ns), BigUint::from(15u32), "floor");
    assert_eq!(c.to_ticks(15, -15), BigUint::from(15u32));
    assert_eq!(c.to_units(&BigUint::from(7u32), -18), Some(0), "floor (as)");
    assert_eq!(
        c.to_units(&(BigUint::from(u64::MAX) * 1000u32), -12),
        None,
        "too big"
    );

    // free functions, units of 10 ps
    let u = (10, -12);
    assert_eq!(ctl::to_units(&BigUint::from(15u32), ns, u), Some(1500));
    assert_eq!(
        ctl::to_units(&BigUint::from(15u32), -12, u),
        Some(1),
        "floor"
    );
    assert_eq!(ctl::to_ticks(1501, ns, u), BigUint::from(15u32));
    assert_eq!(ctl::to_ticks(3, -15, u), BigUint::from(30_000u32));

    // far-apart exponents answer at once (no 10^k for a huge k)
    let t0 = Instant::now();
    let one = BigUint::from(1u32);
    let zero = BigUint::default();
    assert_eq!(ctl::to_units(&one, i32::MAX, (1, i32::MIN)), None);
    assert_eq!(ctl::to_units(&zero, i32::MAX, (1, i32::MIN)), Some(0));
    assert_eq!(ctl::to_units(&one, 41, (1, 0)), None);
    assert_eq!(
        ctl::to_units(&BigUint::from(u64::MAX), i32::MIN, (u32::MAX, i32::MAX)),
        Some(0)
    );
    assert_eq!(
        ctl::to_units(&(BigUint::from(10u32).pow(50)), -50, (1, 0)),
        Some(1)
    );
    assert_eq!(
        ctl::to_units(&(BigUint::from(10u32).pow(50)), -51, (1, 0)),
        Some(0)
    );
    assert_eq!(
        ctl::to_ticks(u64::MAX, i32::MAX, (u32::MAX, i32::MIN)),
        zero
    );
    assert_eq!(ctl::to_ticks(5, 0, (1, -97)), zero);
    assert_eq!(
        ctl::to_ticks(5, 0, (1, 40)),
        BigUint::from(5u32) * BigUint::from(10u32).pow(40)
    );
    assert_eq!(
        ctl::to_ticks(1, i32::MIN, (1, i32::MAX)),
        BigUint::from(10u32).pow(1000),
        "clamped"
    );
    assert!(t0.elapsed() < Duration::from_secs(1));

    // a page with an absurd unit is refused
    let d = tempfile::tempdir().unwrap();
    fake_control(
        d.path(),
        &FakeStatus {
            unit: (1, i32::MIN),
            ..FakeStatus::default()
        },
    );
    let (r, why) = ctl::probe(d.path());
    assert!(matches!(r, Reach::None), "{r:?}");
    assert!(why.contains("time unit"), "{why}");
}

#[test]
fn registry_shares_and_lease_ends_with_the_last_handle() {
    let d = tempfile::tempdir().unwrap();
    let st = FakeStatus {
        state: RunState::Paused,
        cause: Some(Cause::Start),
        ..FakeStatus::default()
    };
    let page = fake_control(d.path(), &st);
    let fp = FakePage::open(&page);

    let a = local(d.path());
    let b = local(d.path()); // a reload
    assert!(Control::ptr_eq(&a, &b));
    let a2 = a.clone();
    a.step(1).unwrap();
    a.pause(true).unwrap();
    assert_eq!(fp.command().seq, 2);
    drop(a);
    drop(a2);
    let k = fp.command();
    assert_eq!(
        (k.cmd, k.seq),
        (ctl::SVCD_CTL_PAUSE, 2),
        "b still holds the lease"
    );
    drop(b);
    let k = fp.command();
    assert_eq!(
        (k.cmd, k.flags, k.seq, k.pid),
        (ctl::SVCD_CTL_RUN, 0, 3, me()),
        "the last drop resumes our leased pause"
    );

    // a hold (no lease) stays
    let c = local(d.path());
    c.pause(false).unwrap();
    drop(c);
    assert_eq!(fp.command().cmd, ctl::SVCD_CTL_PAUSE);
    assert_eq!(fp.command().seq, 4);

    // another process's command stays
    let d2 = tempfile::tempdir().unwrap();
    let page2 = fake_control(
        d2.path(),
        &FakeStatus {
            state: RunState::Pausing,
            ..FakeStatus::default()
        },
    );
    drop(local(d2.path()));
    let k = FakePage::open(&page2).command();
    assert_eq!((k.cmd, k.seq, k.pid), (ctl::SVCD_CTL_PAUSE, 1, 1));

    // a closed run gets nothing
    let d3 = tempfile::tempdir().unwrap();
    let page3 = fake_control(d3.path(), &FakeStatus::default());
    let c = local(d3.path());
    c.pause(true).unwrap();
    let fp3 = FakePage::open(&page3);
    fp3.publish(
        &FakeStatus {
            state: RunState::Closed,
            cause: Some(Cause::Stopped),
            ..FakeStatus::default()
        },
        true,
    );
    drop(c);
    assert_eq!(fp3.command().seq, 1);
}

/// A reload racing the last drop of a leased pause: the new handle's
/// command must never be overridden by the old handle's RUN.
#[test]
fn reload_racing_the_last_drop() {
    let d = tempfile::tempdir().unwrap();
    let st = FakeStatus {
        state: RunState::Paused,
        cause: Some(Cause::Start),
        ..FakeStatus::default()
    };
    let page = fake_control(d.path(), &st);
    let fp = FakePage::open(&page);
    let dir = d.path().to_path_buf();
    for _ in 0..5000 {
        let a = local(&dir);
        a.pause(true).unwrap();
        let barrier = Arc::new(std::sync::Barrier::new(2));
        let b2 = barrier.clone();
        let dropper = std::thread::spawn(move || {
            b2.wait();
            drop(a);
        });
        barrier.wait();
        let b = local(&dir);
        let seq = b.step(1).unwrap();
        dropper.join().unwrap();
        let k = fp.command();
        assert_eq!(
            (k.cmd, k.seq),
            (ctl::SVCD_CTL_STEP, seq),
            "the reload's step stays in force"
        );
        drop(b);
    }
}

#[test]
fn reached_of_a_finished_store() {
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/data/types.svcd");
    let h = Arc::new(
        svcd::read_header(&path, &wellen::LoadOptions::default())
            .unwrap()
            .hierarchy,
    );
    let snap = Snapshot::open(&path, h).unwrap();
    let store = svcd::Store::open(&path).unwrap();
    let last = store.segment_times(store.segments() - 1).unwrap().1;
    assert_eq!(snap.reached(), Some(last));
    assert!(*snap.time_table().last().unwrap() <= last);
    assert!(matches!(snap.update().unwrap(), Update::Same));
}

/// The ctl_writer to run, if any
fn ctl_writer() -> Option<PathBuf> {
    match std::env::var_os("SVCD_CTL_WRITER") {
        Some(v) if v.is_empty() || v == "0" => None,
        Some(v) => Some(PathBuf::from(v)),
        None => {
            let p = Path::new(env!("CARGO_MANIFEST_DIR")).join("../build/ctl_writer");
            p.is_file().then_some(p)
        }
    }
}

struct Kill(Child);
impl Drop for Kill {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

#[test]
fn real_writer_start_paused_step_run() {
    let Some(writer) = ctl_writer() else {
        eprintln!("skipped: no ctl_writer (build libsvcd, or set SVCD_CTL_WRITER)");
        return;
    };
    let d = tempfile::tempdir().unwrap();
    let store = d.path().join("s.svcd");
    let child = Command::new(&writer)
        .arg(&store)
        .arg("100")
        .env("SVCD_PAUSE", "start")
        .env("SVCD_CACHE_DIR", d.path().join("shm"))
        .env_remove("SVCD_CTL")
        .env_remove("SVCD_CACHE")
        .env_remove("SVCD_INTERVAL")
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap_or_else(|e| panic!("{}: {e}", writer.display()));
    let mut child = Kill(child);

    // paused at the start
    let t0 = Instant::now();
    let c = loop {
        if let Reach::Local(c) = svcd::control(&store)
            && c.status().state == RunState::Paused
        {
            break c;
        }
        assert!(
            t0.elapsed() < Duration::from_secs(10),
            "the writer did not pause at the start"
        );
        std::thread::sleep(Duration::from_millis(20));
    };
    let s = c.status();
    assert_eq!((s.cause, s.t, s.unit), (Some(Cause::Start), 0, (1, -9)));
    assert_eq!(s.pid, child.0.id() as i32);
    assert!(s.can_step && s.can_until && s.can_seal && s.can_stop && !s.read_only);

    let h = Arc::new(
        svcd::read_header(&store, &wellen::LoadOptions::default())
            .unwrap()
            .hierarchy,
    );
    let snap = Snapshot::open(&store, h).unwrap();
    assert_eq!(snap.reached(), Some(0));

    // step 2: paused at t 20 (steps at 10k)
    let g = c.generation();
    let seq = c.step(2).unwrap();
    assert!(c.wait_gen(g, Duration::from_secs(10)));
    assert_eq!(
        c.wait(Wait::Paused, seq, Some(Duration::from_secs(10))),
        Waited::Done
    );
    let s = c.status();
    assert_eq!(
        (s.state, s.cause, s.t, s.t_hold),
        (RunState::Paused, Some(Cause::Steps), 20, 20)
    );
    assert_eq!(s.t_next, Some(30));
    assert_eq!(s.by, Some((me(), true)));
    assert_eq!(c.to_ticks(s.t, -15), BigUint::from(20_000_000u32));
    let snap = match snap.update().unwrap() {
        Update::Grew(s) => s,
        _ => panic!("no growth after two steps"),
    };
    assert_eq!(snap.reached(), Some(20));
    assert_eq!(snap.time_table().last(), Some(&20));

    // step 1 to t 30 (values change), then to the quiet step at t 40
    let seq = c.step(1).unwrap();
    assert_eq!(
        c.wait(Wait::Paused, seq, Some(Duration::from_secs(10))),
        Waited::Done
    );
    assert_eq!(c.status().t, 30);
    let snap = match snap.update().unwrap() {
        Update::Grew(s) => s,
        _ => panic!("no growth at t 30"),
    };
    assert_eq!(snap.reached(), Some(30));
    let seq = c.step(1).unwrap();
    assert_eq!(
        c.wait(Wait::Paused, seq, Some(Duration::from_secs(10))),
        Waited::Done
    );
    assert_eq!(c.status().t, 40);
    let quiet = match snap.update().unwrap() {
        Update::Grew(s) => s,
        _ => panic!("a quiet step must still move reached"),
    };
    assert_eq!(quiet.reached(), Some(40));
    assert_eq!(quiet.extent(), snap.extent(), "no new bytes");
    assert_eq!(quiet.time_table(), snap.time_table());
    assert!(matches!(quiet.update().unwrap(), Update::Same));

    // run: to the end
    let seq = c.run().unwrap();
    assert_eq!(
        c.wait(Wait::Ack, seq, Some(Duration::from_secs(10))),
        Waited::Done
    );
    assert_eq!(
        c.wait(Wait::Closed, 0, Some(Duration::from_secs(20))),
        Waited::Done
    );
    let s = c.status();
    assert_eq!(
        (s.state, s.cause, s.t),
        (RunState::Closed, Some(Cause::Finished), 990)
    );
    let out = std::mem::replace(&mut child.0, Command::new("true").spawn().unwrap())
        .wait_with_output()
        .unwrap();
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(
        out.status.success(),
        "{stdout}\n{}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(stdout.contains("steps=100 "), "{stdout}");
    assert!(matches!(svcd::control(&store), Reach::None));
    drop(c);
}

#[test]
fn fake_select_round_trips() {
    let d = tempfile::tempdir().unwrap();
    let st = FakeStatus {
        state: RunState::Paused,
        cause: Some(Cause::Pause),
        units: 10,
        unrecorded: vec![5],
        ..FakeStatus::default()
    };
    let page = fake_control(d.path(), &st);
    let fp = FakePage::open(&page);
    let c = local(d.path());
    let s = c.status();
    assert!(s.can_select);
    assert_eq!((s.units, s.selected_at), (10, None));
    assert_eq!(c.recorded_count(), 9);
    assert_eq!((c.recorded(5), c.wanted(5)), (Some(false), Some(false)));
    assert_eq!((c.recorded(3), c.wanted(3)), (Some(true), Some(true)));
    assert_eq!((c.recorded(10), c.wanted(10)), (None, None), "out of range");

    // off: wanted at once, recorded once the writer applies it
    let g = c.select(&[3, 9], false).unwrap();
    assert_eq!(g, 1);
    assert_eq!(fp.sel_gen(), 1);
    assert!(!fp.wanted(3) && !fp.wanted(9) && fp.wanted(4) && !fp.wanted(5));
    assert_eq!((c.wanted(3), c.recorded(3)), (Some(false), Some(true)));
    assert_eq!(
        c.wait(Wait::Selected, g, Some(Duration::from_millis(100))),
        Waited::Timeout
    );
    let fp_page = page.clone();
    let applier = std::thread::spawn(move || {
        std::thread::sleep(Duration::from_millis(100));
        FakePage::open(&fp_page).apply_selection(40);
    });
    assert_eq!(
        c.wait(Wait::Selected, g, Some(Duration::from_secs(10))),
        Waited::Done
    );
    applier.join().unwrap();
    assert_eq!(
        (c.recorded(3), c.recorded(9), c.recorded(4)),
        (Some(false), Some(false), Some(true))
    );
    assert_eq!(c.recorded_count(), 7);
    assert_eq!(c.status().selected_at, Some(40));
    assert_eq!(c.status().selected_gen, g);
    // applied again with nothing changed: still the time of the change
    fp.apply_selection(45);
    assert_eq!(c.status().selected_at, Some(40));

    // on again, and all
    let g = c.select(&[3], true).unwrap();
    assert_eq!(g, 2);
    assert!(fp.wanted(3));
    assert_eq!(c.select_all(true).unwrap(), 3);
    assert!((0..10).all(|u| fp.wanted(u)));
    fp.apply_selection(50);
    assert_eq!(c.recorded_count(), 10);
    assert_eq!(c.select_all(false).unwrap(), 4);
    assert!((0..10).all(|u| !fp.wanted(u)));

    // a variable out of range changes nothing
    let e = c.select(&[1, 10], true).unwrap_err();
    assert!(e.0.contains("bad argument"), "{e}");
    assert_eq!(fp.sel_gen(), 4);
    assert!(!fp.wanted(1));
    // a selection is not a command
    assert_eq!(fp.command().seq, 0);

    // a writer without SELECT, and a read-only handle
    let d2 = tempfile::tempdir().unwrap();
    fake_control(d2.path(), &FakeStatus::default());
    let c2 = local(d2.path());
    assert!(!c2.status().can_select && c2.status().units == 0);
    let e = c2.select(&[0], false).unwrap_err();
    assert!(e.0.contains("does not support"), "{e}");
    assert_eq!(c2.recorded(0), None);
    let d3 = tempfile::tempdir().unwrap();
    fake_control(
        d3.path(),
        &FakeStatus {
            units: 4,
            read_only: true,
            ..FakeStatus::default()
        },
    );
    let c3 = local(d3.path());
    assert!(!c3.status().can_select);
    assert_eq!(c3.recorded(0), Some(true));
    assert!(c3.select(&[0], false).unwrap_err().0.contains("read-only"));
}

#[test]
fn real_writer_select() {
    let Some(writer) = ctl_writer() else {
        eprintln!("skipped: no ctl_writer (build libsvcd, or set SVCD_CTL_WRITER)");
        return;
    };
    let d = tempfile::tempdir().unwrap();
    let store = d.path().join("s.svcd");
    let child = Command::new(&writer)
        .arg(&store)
        .arg("30")
        .arg("--select")
        .env("SVCD_PAUSE", "start")
        .env("SVCD_CACHE_DIR", d.path().join("shm"))
        .env_remove("SVCD_CTL")
        .env_remove("SVCD_CACHE")
        .env_remove("SVCD_INTERVAL")
        .env_remove("SVCD_RECORD")
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap_or_else(|e| panic!("{}: {e}", writer.display()));
    let mut child = Kill(child);
    let t0 = Instant::now();
    let c = loop {
        if let Reach::Local(c) = svcd::control(&store)
            && c.status().state == RunState::Paused
        {
            break c;
        }
        assert!(
            t0.elapsed() < Duration::from_secs(10),
            "the writer did not pause at the start"
        );
        std::thread::sleep(Duration::from_millis(20));
    };
    let s = c.status();
    assert!(s.can_select);
    assert_eq!((s.units, c.recorded_count()), (8, 8));

    // v3 out while paused at 40: applied at once
    let seq = c.run_until(40).unwrap();
    assert_eq!(
        c.wait(Wait::Paused, seq, Some(Duration::from_secs(10))),
        Waited::Done
    );
    let h = Arc::new(
        svcd::read_header(&store, &wellen::LoadOptions::default())
            .unwrap()
            .hierarchy,
    );
    let snap = Snapshot::open(&store, h.clone()).unwrap();
    let v3 = h
        .all_vars()
        .find(|&r| h[r].full_name(&h) == "top.v3")
        .map(|r| h[r].signal_ref())
        .unwrap();
    let var = snap.var_of_signal(v3).unwrap();
    assert_eq!(var, 3);
    let g = c.select(&[var], false).unwrap();
    assert_eq!(
        c.wait(Wait::Selected, g, Some(Duration::from_secs(10))),
        Waited::Done
    );
    assert_eq!(c.recorded(3), Some(false));
    assert_eq!(c.status().selected_at, Some(40));

    // on to 90: unknown from 50 in the open segment already
    let seq = c.run_until(90).unwrap();
    assert_eq!(
        c.wait(Wait::Paused, seq, Some(Duration::from_secs(10))),
        Waited::Done
    );
    let snap = match snap.update().unwrap() {
        Update::Grew(s) => s,
        _ => panic!("no growth to 90"),
    };
    let table = snap.time_table();
    let sig = snap.load_signals(&[v3]).unwrap().pop().unwrap();
    let vals: Vec<(u64, String)> = sig
        .iter_changes()
        .map(|(i, v)| (table[i as usize], v.to_bit_string().unwrap()))
        .collect();
    assert_eq!(vals.last(), Some(&(50, "xxxxxxxx".to_string())), "{vals:?}");

    // back on at 90, run to the end
    let g = c.select(&[var], true).unwrap();
    assert_eq!(
        c.wait(Wait::Selected, g, Some(Duration::from_secs(10))),
        Waited::Done
    );
    assert_eq!(c.recorded_count(), 8);
    let seq = c.run().unwrap();
    assert_eq!(
        c.wait(Wait::Ack, seq, Some(Duration::from_secs(10))),
        Waited::Done
    );
    assert_eq!(
        c.wait(Wait::Closed, 0, Some(Duration::from_secs(20))),
        Waited::Done
    );
    let out = std::mem::replace(&mut child.0, Command::new("true").spawn().unwrap())
        .wait_with_output()
        .unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    drop(c);

    let snap = Snapshot::open(&store, h).unwrap();
    let table = snap.time_table();
    let sig = snap.load_signals(&[v3]).unwrap().pop().unwrap();
    let vals: Vec<(u64, String)> = sig
        .iter_changes()
        .map(|(i, v)| (table[i as usize], v.to_bit_string().unwrap()))
        .collect();
    let i = vals.iter().position(|v| v.0 == 50).unwrap();
    assert_eq!(vals[i].1, "xxxxxxxx");
    assert_eq!(vals[i + 1], (90, "00111011".to_string()), "{vals:?}");
}
