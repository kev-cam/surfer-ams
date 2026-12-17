// SPDX-License-Identifier: GPL-3.0-or-later
// SPDX-FileCopyrightText: 2026 D. Kevin Cameron
//
// Two runs side by side: `svcd::diff` (what `svcd diff` finds, as
// tests/run-diff.sh checks it) and `svcd::Pair` (both runs as one
// waveform), on the stores of libsvcd's tests/diff_gen and on fixtures.

use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;

use svcd::{DiffOptions, DiffWhat, Pair, Snapshot, Time, format_axis, glob_matches, parse_axis};
use wellen::{LoadOptions, Signal, SignalRef, SignalValueRef, TimeTable};

fn data(name: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/data")
        .join(name)
}

/// libsvcd's tests/diff_gen (build libsvcd, or set SVCD_DIFF_GEN)
fn diff_gen() -> Option<PathBuf> {
    let p = match std::env::var_os("SVCD_DIFF_GEN") {
        Some(v) if v.is_empty() || v == "0" => None,
        Some(v) => Some(PathBuf::from(v)),
        None => {
            let p = Path::new(env!("CARGO_MANIFEST_DIR")).join("../build/diff_gen");
            p.is_file().then_some(p)
        }
    };
    if p.is_none() {
        eprintln!("skipped: no diff_gen (build libsvcd, or set SVCD_DIFF_GEN)");
    }
    p
}

/// The variants of diff_gen in a directory of their own (with its own
/// cache, gone with it)
struct Runs {
    dir: tempfile::TempDir,
}

impl Runs {
    fn make(gen_path: &Path, variants: &[&str]) -> Runs {
        let dir = tempfile::tempdir().unwrap();
        for v in variants {
            let st = Command::new(gen_path)
                .arg(dir.path().join(v))
                .arg(v)
                .env("SVCD_CACHE_DIR", dir.path().join("shm"))
                .env_remove("SVCD_SEGMENT")
                .env_remove("SVCD_INTERVAL")
                .env_remove("SVCD_INDEX")
                .output()
                .unwrap();
            assert!(st.status.success(), "diff_gen {v}: {st:?}");
        }
        Runs { dir }
    }

    fn get(&self, v: &str) -> PathBuf {
        self.dir.path().join(v)
    }
}

fn first_value(d: &svcd::Diff) -> Option<(String, String, String, String)> {
    d.hits.iter().find(|h| h.what == DiffWhat::Value).map(|h| {
        (
            format_axis(h.t, &d.axis_unit),
            h.path.clone().unwrap_or_default(),
            h.a.clone(),
            h.b.clone(),
        )
    })
}

#[test]
fn diff_finds_what_svcd_diff_prints() {
    let Some(g) = diff_gen() else { return };
    let r = Runs::make(&g, &["base", "edge", "jump", "short", "extra"]);
    let o = DiffOptions::default();

    let same = svcd::diff(r.get("base"), r.get("base"), &o).unwrap();
    assert!(same.hits.is_empty(), "{:?}", same.hits);
    assert_eq!(same.compared, 4);
    assert_eq!(format_axis(same.through, "s"), "1us");

    // (as run-diff.sh has them)
    let d = svcd::diff(r.get("base"), r.get("edge"), &o).unwrap();
    assert_eq!(
        first_value(&d),
        Some(("500ns".into(), "top.clk".into(), "0".into(), "1".into()))
    );
    let d = svcd::diff(r.get("edge"), r.get("base"), &o).unwrap();
    assert_eq!(
        first_value(&d),
        Some(("500ns".into(), "top.clk".into(), "1".into(), "0".into()))
    );
    // an edge moved by 2 ns is none with a time tolerance of 2 ns
    let ttol = DiffOptions {
        ttol: parse_axis("2ns", "s"),
        ..DiffOptions::default()
    };
    assert!(
        svcd::diff(r.get("base"), r.get("edge"), &ttol)
            .unwrap()
            .hits
            .is_empty()
    );

    // the runs end apart
    let d = svcd::diff(r.get("base"), r.get("short"), &o).unwrap();
    let end = d.hits.iter().find(|h| h.what == DiffWhat::End).unwrap();
    assert_eq!(format_axis(end.t, "s"), "900ns");
    assert_eq!(end.path, None);

    // a path in one store only, unless only the common ones are compared
    let d = svcd::diff(r.get("base"), r.get("extra"), &o).unwrap();
    assert_eq!(d.hits[0].what, DiffWhat::OnlyB);
    assert_eq!(d.hits[0].path.as_deref(), Some("top.x"));
    let common = DiffOptions {
        common: true,
        ..DiffOptions::default()
    };
    assert!(
        svcd::diff(r.get("base"), r.get("extra"), &common)
            .unwrap()
            .hits
            .is_empty()
    );

    // globs: only the signals they name are compared
    let only = |g: &str| DiffOptions {
        globs: vec![g.into()],
        all: true,
        ..DiffOptions::default()
    };
    let d = svcd::diff(r.get("base"), r.get("jump"), &only("clk")).unwrap();
    assert!(d.hits.is_empty(), "{:?}", d.hits);
    assert_eq!(d.compared, 1);
    let d = svcd::diff(r.get("base"), r.get("jump"), &only("top.v")).unwrap();
    assert_eq!(first_value(&d).unwrap().1, "top.v");
    assert_eq!(first_value(&d).unwrap().0, "700ns");

    // a store that is not there
    assert!(svcd::diff(r.get("base"), r.get("nothing"), &o).is_err());
}

#[test]
fn times_and_globs_are_read_as_svcd_diff_reads_them() {
    assert_eq!(parse_axis("502ns", "s"), Some(Time::new(502, -9)));
    assert_eq!(parse_axis("0", "s").map(|t| t.count), Some(0));
    assert_eq!(parse_axis("ten", "s"), None);
    assert_eq!(
        parse_axis("1.5kHz", "Hz").map(|t| t.canonical()),
        Some(Time::new(1500, 0))
    );
    assert_eq!(format_axis(Time::new(1500, -12), "s"), "1.5ns");
    assert!(glob_matches("clk", "top.clk"));
    assert!(glob_matches("top.*", "top.sub.v"));
    assert!(glob_matches("bus", "top.bus[7:0]"));
    assert!(!glob_matches("top.clk", "top.clk2"));
    assert!(!glob_matches("sub.v", "top.sub.v"));
}

/// The changes of `s` as (time, value) on `table`, times multiplied by
/// `mul` and slope ages too: what they are on a finer table
fn changes(s: &Signal, table: &TimeTable, mul: u64) -> Vec<(u64, String)> {
    s.iter_changes()
        .map(|(i, v)| {
            let v = match v {
                SignalValueRef::RealSlope(mut r) => {
                    r.age *= mul;
                    format!("{:?}/{:?}/{}", r.level.to_bits(), r.slope.to_bits(), r.age)
                }
                SignalValueRef::Real(x) => format!("{:?}", x.to_bits()),
                other => format!("{other:?}"),
            };
            (table[i as usize] * mul, v)
        })
        .collect()
}

/// Every signal of the pair is the signal of its store, on the common
/// table: its changes at the same times with the same values
fn check_pair(a: &Path, b: &Path) -> Pair {
    let opts = LoadOptions::default();
    let header = Pair::header(a, b, &opts).unwrap();
    let hier = Arc::new(header.hierarchy);
    let pair = Pair::open(header.sides, hier.clone()).unwrap();
    let table = pair.time_table();
    assert!(
        table.windows(2).all(|w| w[0] < w[1]),
        "table not increasing"
    );

    for (k, path) in [a, b].into_iter().enumerate() {
        let h = Arc::new(svcd::read_header(path, &opts).unwrap().hierarchy);
        let snap = Snapshot::open(path, h.clone()).unwrap();
        let mul = 10u64.pow((snap.view_exp().unwrap() - pair.view_exp()) as u32);
        let own = snap.time_table();
        // every step of each run is on the common table
        for t in &own {
            assert!(
                table.binary_search(&(t * mul)).is_ok(),
                "step {t} of {}",
                path.display()
            );
        }
        let prefix = if k == 0 {
            String::new()
        } else {
            format!("{}.", pair.scope())
        };
        let vars: Vec<_> = h.all_vars().collect();
        let mut ids: Vec<SignalRef> = Vec::new();
        let mut theirs: Vec<SignalRef> = Vec::new();
        for v in &vars {
            let name = format!("{prefix}{}", h[*v].full_name(&h));
            let pv = hier
                .all_vars()
                .find(|x| hier[*x].full_name(&hier) == name)
                .unwrap_or_else(|| panic!("{name} not in the pair"));
            ids.push(hier[pv].signal_ref());
            theirs.push(h[*v].signal_ref());
            assert_eq!(
                pair.side_of(hier[pv].signal_ref()),
                Some((k == 1, h[*v].signal_ref()))
            );
        }
        let ours = pair.load_signals(&ids).unwrap();
        let alone = snap.load_signals(&theirs).unwrap();
        assert_eq!(ours.len(), alone.len());
        for (i, (o, s)) in ours.iter().zip(&alone).enumerate() {
            assert_eq!(o.signal_ref(), ids[i]);
            assert_eq!(
                changes(o, &table, 1),
                changes(s, &own, mul),
                "{} of {}",
                h[vars[i]].full_name(&h),
                path.display()
            );
        }
    }
    pair
}

#[test]
fn a_pair_is_both_runs_on_one_table() {
    // units 1 ps and 1 ns: B's steps and slope ages a thousand times finer
    let p = check_pair(&data("ams-tri.svcd"), &data("ams-select.svcd"));
    assert_eq!(p.view_exp(), -12);
    assert_eq!(p.scope(), "B");
    // and the other way round
    check_pair(&data("ams-select.svcd"), &data("ams-tri.svcd"));
    // a run with itself: one table, B's signals A's
    let p = check_pair(&data("ams-burst.svcd"), &data("ams-burst.svcd"));
    let h = Snapshot::open(
        data("ams-burst.svcd"),
        Arc::new(
            svcd::read_header(data("ams-burst.svcd"), &LoadOptions::default())
                .unwrap()
                .hierarchy,
        ),
    )
    .unwrap();
    assert_eq!(p.time_table(), h.time_table());
}

#[test]
fn a_pair_of_diff_gen_runs() {
    let Some(g) = diff_gen() else { return };
    let r = Runs::make(&g, &["base", "edge"]);
    let p = check_pair(&r.get("base"), &r.get("edge"));
    // the step of B's moved edge is B's only
    let t = p.to_view(parse_axis("502ns", "s").unwrap());
    assert!(p.time_table().contains(&t));
    assert_eq!(p.to_view(Time::new(1, -9)), 1000);
}

#[test]
fn a_store_with_records_r1_is_not_paired() {
    let opts = LoadOptions::default();
    let h = Pair::header(data("select.svcd"), data("ams-tri.svcd"), &opts).unwrap();
    let e = Pair::open(h.sides, Arc::new(h.hierarchy)).unwrap_err();
    assert!(e.0.contains("records r1"), "{e}");
}
