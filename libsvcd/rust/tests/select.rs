// SPDX-License-Identifier: GPL-3.0-or-later
//
// Selecting what is recorded, read back: tests/data/select.svcd
// (libsvcd tests/make-select-fixture.sh) has v3 and v5 selected out at
// 40 ns, so unknown from 50, v3 selected back at 100 after a seal there
// (a continuation segment), v5 out to the end; sealed every 3 steps.  v3
// was selected out again at 140 and back at 150, after a seal at 150 (the
// step its M_OFF is in): a continuation that leaves it never unknown.  A
// whole replay and a segment-wise one (each segment from the keyframe
// before it, as Snapshot and read_body replay) must agree, and wellen
// must see the unknown spans.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use wellen::{Hierarchy, LoadOptions, Signal, SignalValueRef, Time, VarRef};

fn fixture() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/data/select.svcd")
}

#[derive(Debug, PartialEq, Eq)]
enum Ev {
    Time(u64),
    Value(u32, Vec<u8>),
}

fn events(f: impl FnOnce(&mut dyn FnMut(u64), &mut dyn FnMut(u32, &[u8]))) -> Vec<Ev> {
    let ev = std::cell::RefCell::new(Vec::new());
    f(&mut |t| ev.borrow_mut().push(Ev::Time(t)), &mut |h, tok| {
        ev.borrow_mut().push(Ev::Value(h, tok.to_vec()))
    });
    ev.into_inner()
}

#[test]
fn whole_and_segment_wise_replays_agree() {
    let store = svcd::Store::open(fixture()).unwrap();
    let n = store.segments();
    assert!(n > 5, "a fixture of many segments ({n})");
    let whole = events(|t, v| store.replay(None, t, v).unwrap());
    let parts = events(|t, v| {
        for i in 0..n {
            store.replay_segments(i, 1, None, &mut *t, &mut *v).unwrap();
        }
    });
    assert_eq!(whole, parts);

    // times in order, none twice (the continuation segment at 100 too)
    let times: Vec<u64> = whole
        .iter()
        .filter_map(|e| match e {
            Ev::Time(t) => Some(*t),
            _ => None,
        })
        .collect();
    assert!(times.windows(2).all(|w| w[0] < w[1]), "{times:?}");
    assert!(times.contains(&100));
    let continuation = (1..n).any(|i| {
        store.segment_times(i).map(|t| t.0) == store.segment_times(i - 1).map(|t| t.1)
            && store.segment_times(i).unwrap().0 == 100
    });
    assert!(
        continuation,
        "the fixture has a continuation segment at 100"
    );

    // v3 (handle 4) and v5 (handle 6): unknown at 50
    let at = |t: u64| -> Vec<(u32, String)> {
        let mut cur = None;
        let mut out = Vec::new();
        for e in &whole {
            match e {
                Ev::Time(x) => cur = Some(*x),
                Ev::Value(h, tok) if cur == Some(t) => {
                    out.push((*h, String::from_utf8_lossy(tok).into_owned()))
                }
                _ => {}
            }
        }
        out
    };
    let at50 = at(50);
    assert!(at50.contains(&(4, "bxxxxxxxx".into())), "{at50:?}");
    assert!(at50.contains(&(6, "bxxxxxxxx".into())), "{at50:?}");
    let at100 = at(100);
    assert!(
        at100.iter().any(|(h, tok)| *h == 4 && !tok.contains('x')),
        "{at100:?}"
    );
    // off and on again within the step at 150, across a seal: nothing
    let at150 = at(150);
    assert!(at150.iter().all(|(h, _)| *h != 4), "{at150:?}");
    let continued = (1..n).any(|i| {
        store.segment_times(i).unwrap().0 == 150 && store.segment_times(i - 1).unwrap().1 == 150
    });
    assert!(continued, "the fixture has a continuation segment at 150");
}

fn value_string(v: SignalValueRef) -> String {
    match v {
        SignalValueRef::Event => "event".into(),
        SignalValueRef::String(s) => format!("s{s}"),
        SignalValueRef::Real(r) => format!("r{r}"),
        SignalValueRef::RealSlope(s) => format!("r{}", s.level),
        SignalValueRef::BitVec(_) => v.to_bit_string().unwrap(),
    }
}

fn changes(sig: &Signal, table: &[Time]) -> Vec<(Time, String)> {
    let mut out: Vec<(Time, String)> = Vec::new();
    for (idx, v) in sig.iter_changes() {
        let s = value_string(v);
        if out.last().map(|(_, l)| l) != Some(&s) {
            out.push((table[idx as usize], s));
        }
    }
    out
}

fn var(h: &Hierarchy, name: &str) -> VarRef {
    h.all_vars()
        .find(|&r| h[r].full_name(h) == name)
        .unwrap_or_else(|| panic!("no {name}"))
}

#[test]
fn snapshot_shows_the_unknown_spans() {
    let opts = LoadOptions::default();
    let h = Arc::new(svcd::read_header(fixture(), &opts).unwrap().hierarchy);
    let snap = svcd::Snapshot::open(fixture(), h.clone()).unwrap();
    let table = snap.time_table();
    let (mut source, body_table) = svcd::read_body(fixture(), &h, None).unwrap();
    assert_eq!(table, body_table);

    let all: Vec<_> = h.all_vars().map(|r| h[r].signal_ref()).collect();
    let snapped = snap.load_signals(&all).unwrap();
    let bodied = source.load_signals(&all, &h, false);
    for s in &all {
        let a = snapped.iter().find(|x| x.signal_ref() == *s).unwrap();
        let b = bodied.iter().find(|x| x.signal_ref() == *s).unwrap();
        assert_eq!(changes(a, &table), changes(b, &table), "{s:?}");
    }

    let sig = |name: &str| {
        let r = h[var(&h, name)].signal_ref();
        changes(
            snapped.iter().find(|x| x.signal_ref() == r).unwrap(),
            &table,
        )
    };
    let x = "xxxxxxxx".to_string();
    let v3 = sig("top.v3");
    let i = v3.iter().position(|c| c.0 == 50).expect("v3 changes at 50");
    assert_eq!(v3[i].1, x, "v3 unknown from 50: {v3:?}");
    assert_eq!(v3[i + 1].0, 100, "until 100: {v3:?}");
    assert!(!v3[i + 1].1.contains('x'), "{v3:?}");
    assert!(v3[..i].iter().all(|c| !c.1.contains('x')));
    assert!(
        v3[i + 1..].iter().all(|c| !c.1.contains('x')),
        "never unknown after 100: {v3:?}"
    );
    let v5 = sig("top.v5");
    assert_eq!(
        v5.last().unwrap(),
        &(50, x.clone()),
        "v5 unknown from 50 to the end: {v5:?}"
    );
    let v0 = sig("top.v0");
    assert!(
        v0.iter().all(|c| !c.1.contains('x')),
        "v0 recorded throughout"
    );
    assert!(v0.len() > 20);
}

#[test]
fn variables_of_handles_and_names() {
    let opts = LoadOptions::default();
    let h = Arc::new(svcd::read_header(fixture(), &opts).unwrap().hierarchy);
    let snap = svcd::Snapshot::open(fixture(), h.clone()).unwrap();
    // v<i> has handle i + 1
    for i in 0..8u32 {
        assert_eq!(snap.var_of(i + 1), Some(i));
        let s = h[var(&h, &format!("top.v{i}"))].signal_ref();
        assert_eq!(snap.var_of_signal(s), Some(i));
    }
    assert_eq!(snap.var_of(0), None);
    assert_eq!(snap.var_of(9), None);
    assert_eq!(snap.var_of(u32::MAX), None);

    let store = svcd::Store::open(fixture()).unwrap();
    let names = store.names().unwrap();
    let want: Vec<(String, u32, u32)> = (0..8).map(|i| (format!("top.v{i}"), i, i + 1)).collect();
    assert_eq!(names, want);
    let by_handle = store.var_of_handles(10).unwrap();
    assert_eq!(by_handle.len(), 11);
    assert_eq!(by_handle[4], Some(3));
    assert_eq!(by_handle[0], None);
    assert_eq!(by_handle[10], None);
}

#[test]
fn aliases_name_one_variable() {
    // types.svcd: t1.clk and t1.u.clk are one handle, so one variable
    let p = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/data/types.svcd");
    let names = svcd::Store::open(&p).unwrap().names().unwrap();
    let clk: Vec<_> = names.iter().filter(|n| n.0.ends_with(".clk")).collect();
    assert_eq!(clk.len(), 2, "{names:?}");
    assert_eq!((clk[0].1, clk[0].2), (clk[1].1, clk[1].2));
    assert!(names.iter().any(|n| n.0 == "t1.u.cnt[7:0]"), "{names:?}");
}
