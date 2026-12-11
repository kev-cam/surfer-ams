// SPDX-License-Identifier: GPL-3.0-or-later
//
// A store and the VCD that `nvc --format=vcd` wrote for the same run
// (tests/data, from types.vhd) must give wellen the same hierarchy and,
// for every variable, the same changes: (time, value) with repeats of a
// value dropped.

use std::path::Path;
use std::sync::Arc;

use wellen::{Hierarchy, LoadOptions, Signal, SignalValueRef, Time};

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

fn names(h: &Hierarchy) -> Vec<(String, wellen::VarRef)> {
    let mut v: Vec<_> = h.all_vars().map(|r| (h[r].full_name(h), r)).collect();
    v.sort_by(|a, b| a.0.cmp(&b.0));
    v
}

fn compare(store: &str) {
    let data = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/data");
    assert!(svcd::is_store(data.join(store)));

    let mut vcd = wellen::simple::read(data.join("types.vcd")).unwrap();

    let opts = LoadOptions::default();
    let header = svcd::read_header(data.join(store), &opts).unwrap();
    let h = Arc::new(header.hierarchy);
    let (mut source, table) = svcd::read_body(data.join(store), &h, None).unwrap();

    let vn = names(vcd.hierarchy());
    let sn = names(&h);
    assert_eq!(
        vn.iter().map(|(n, _)| n.clone()).collect::<Vec<_>>(),
        sn.iter().map(|(n, _)| n.clone()).collect::<Vec<_>>(),
        "the same variables"
    );
    assert!(!vn.is_empty());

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

    // A snapshot gives the same time table, and the same signals whether
    // they are asked for together or one at a time
    let snap = svcd::Snapshot::open(data.join(store), h.clone()).unwrap();
    assert_eq!(snap.time_table(), table, "the snapshot's time table");
    let together = snap.load_signals(&srefs).unwrap();
    let mut distinct = srefs.clone();
    distinct.sort();
    distinct.dedup();
    assert_eq!(
        together.len(),
        distinct.len(),
        "one per signal (aliases share one)"
    );
    for (i, (name, _)) in vn.iter().enumerate() {
        let full = loaded.iter().find(|s| s.signal_ref() == srefs[i]).unwrap();
        let a = together
            .iter()
            .find(|s| s.signal_ref() == srefs[i])
            .unwrap();
        let b = snap.load_signals(&[srefs[i]]).unwrap();
        assert_eq!(b.len(), 1);
        assert_eq!(
            changes(full, &table),
            changes(a, &table),
            "{name}, together"
        );
        assert_eq!(
            changes(full, &table),
            changes(&b[0], &table),
            "{name}, alone"
        );
    }
    assert!(matches!(snap.update().unwrap(), svcd::Update::Same));
}

#[test]
fn one_segment_equals_vcd() {
    compare("types.svcd");
}

#[test]
fn many_segments_equal_vcd() {
    compare("types-seg.svcd");
}

#[test]
fn not_a_store() {
    let data = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/data");
    assert!(!svcd::is_store(data.join("types.vcd")));
    assert!(svcd::Store::open(data.join("missing.svcd")).is_err());
}
