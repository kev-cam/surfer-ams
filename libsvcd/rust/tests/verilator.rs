// SPDX-License-Identifier: GPL-3.0-or-later
//
// Stores the Verilator drop-in wrote (tests/data, from
// libsvcd/tests/make-vlt-fixture.sh) against the VCD the stock runtime
// wrote for the same run: wellen must get the same hierarchy, the same
// time table and, for every variable, the same value changes -- exactly,
// repeats included (a full dump states every value again in both).

use std::path::{Path, PathBuf};
use std::sync::Arc;

use wellen::{Hierarchy, LoadOptions, Signal, SignalValueRef, Time};

fn data() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/data")
}

fn value_string(v: SignalValueRef) -> String {
    match v {
        SignalValueRef::Event => "event".into(),
        SignalValueRef::String(s) => format!("s{s}"),
        SignalValueRef::Real(r) => format!("r{r:?}"),
        SignalValueRef::RealSlope(s) => format!("r{:?}", s.level),
        SignalValueRef::BitVec(_) => v.to_bit_string().unwrap(),
    }
}

fn changes(sig: &Signal, table: &[Time]) -> Vec<(Time, String)> {
    sig.iter_changes()
        .map(|(idx, v)| (table[idx as usize], value_string(v)))
        .collect()
}

fn names(h: &Hierarchy) -> Vec<(String, wellen::VarRef)> {
    let mut v: Vec<_> = h.all_vars().map(|r| (h[r].full_name(h), r)).collect();
    v.sort_by(|a, b| a.0.cmp(&b.0));
    v
}

fn compare(store: &str) {
    let dir = data().join(store);
    assert!(svcd::is_store(&dir));
    assert_eq!(svcd::Store::open(&dir).unwrap().dialect(), "verilator");

    let mut vcd = wellen::simple::read(data().join("vlt-types.vcd")).unwrap();
    let header = svcd::read_header(&dir, &LoadOptions::default()).unwrap();
    let h = Arc::new(header.hierarchy);
    assert_eq!(h.timescale(), vcd.hierarchy().timescale(), "the timescale");
    let (mut source, table) = svcd::read_body(&dir, &h, None).unwrap();
    assert_eq!(table, vcd.time_table(), "the time table");

    let vn = names(vcd.hierarchy());
    let sn = names(&h);
    assert_eq!(
        vn.iter().map(|(n, _)| n.clone()).collect::<Vec<_>>(),
        sn.iter().map(|(n, _)| n.clone()).collect::<Vec<_>>(),
        "the same variables"
    );
    for want in [
        "TOP.vlt_types.bitv",
        "TOP.vlt_types.w100",
        "TOP.vlt_types.r",
        "TOP.vlt_types.ev",
        "TOP.vlt_types.u2.y",
    ] {
        assert!(
            sn.iter().any(|(n, _)| n == want),
            "{want} in {:?}",
            sn.iter().map(|n| &n.0).collect::<Vec<_>>()
        );
    }

    // The same signals share one in both (Verilator gives them one code)
    let share = |hier: &Hierarchy, names: &[(String, wellen::VarRef)]| {
        let mut by: Vec<Vec<&str>> = Vec::new();
        let mut seen: Vec<wellen::SignalRef> = Vec::new();
        for (n, r) in names {
            let s = hier[*r].signal_ref();
            match seen.iter().position(|x| *x == s) {
                Some(i) => by[i].push(n),
                None => {
                    seen.push(s);
                    by.push(vec![n]);
                }
            }
        }
        by.retain(|g| g.len() > 1);
        by.into_iter().map(|g| g.join(" ")).collect::<Vec<String>>()
    };
    let shared = share(&h, &sn);
    assert_eq!(shared, share(vcd.hierarchy(), &vn), "aliases");
    assert!(!shared.is_empty(), "the fixture has aliases");

    let vrefs: Vec<_> = vn
        .iter()
        .map(|(_, r)| vcd.hierarchy()[*r].signal_ref())
        .collect();
    vcd.load_signals(&vrefs);
    let srefs: Vec<_> = sn.iter().map(|(_, r)| h[*r].signal_ref()).collect();
    let loaded = source.load_signals(&srefs, &h, false);
    for (i, (name, _)) in vn.iter().enumerate() {
        let a = changes(vcd.get_signal(vrefs[i]).unwrap(), vcd.time_table());
        let sig = loaded.iter().find(|s| s.signal_ref() == srefs[i]).unwrap();
        let b = changes(sig, &table);
        assert!(!b.is_empty(), "{name}: no values from the store");
        assert_eq!(a, b, "{name}");
    }

    // A snapshot: the same table, the same signals asked for one at a
    // time, and nothing more to read
    let snap = svcd::Snapshot::open(&dir, h.clone()).unwrap();
    assert_eq!(snap.time_table(), table, "the snapshot's time table");
    assert_eq!(snap.view_timescale(), None, "times count the $timescale");
    for (i, (name, _)) in vn.iter().enumerate() {
        let full = loaded.iter().find(|s| s.signal_ref() == srefs[i]).unwrap();
        let b = snap.load_signals(&[srefs[i]]).unwrap();
        assert_eq!(b.len(), 1);
        assert_eq!(
            changes(full, &table),
            changes(&b[0], &table),
            "{name}, alone"
        );
    }
    assert!(matches!(snap.update().unwrap(), svcd::Update::Same));
}

#[test]
fn in_process_store_equals_stock_vcd() {
    compare("vlt-types.svcd");
}

#[test]
fn parallel_trace_buffers_equal_stock_vcd() {
    compare("vlt-types-mt.svcd");
}

#[test]
fn deferred_tracing_store_equals_stock_vcd() {
    compare("vlt-types-defer.svcd");
}

/// The time steps are the VCD's: a dump nothing changed in leaves no
/// timestamp (the stock writer overwrites it), the run's last one does
#[test]
fn empty_dumps_leave_no_step() {
    let dir = data().join("vlt-types.svcd");
    let st = svcd::Store::open(&dir).unwrap();
    let mut times: Vec<u64> = Vec::new();
    st.replay(Some(&[]), |t| times.push(t), |_, _| {}).unwrap();
    // tb.cpp dumps every 250 ticks; values change only at clock edges
    // (500 apart)
    assert!(times.windows(2).all(|w| w[1] > w[0]));
    assert!(
        times.iter().take(times.len() - 1).all(|t| t % 500 == 0),
        "{times:?}"
    );
    let mut all = 0usize;
    st.replay(None, |_| {}, |_, _| all += 1).unwrap();
    assert!(all > times.len());
}
