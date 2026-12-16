// SPDX-License-Identifier: GPL-3.0-or-later
// SPDX-FileCopyrightText: 2026 D. Kevin Cameron
//
// A SPICE run's store: its raw file again (svcd::spice_raw).  The store is
// Xyce's `-r` raw file of an RC low-pass's AC run (complex, a frequency
// axis), its golden raw file the one Xyce wrote without a store (but its
// Date line, which is the store's).

use std::path::PathBuf;

fn data(name: &str) -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("tests/data")
        .join(name)
}

#[test]
fn an_ac_run_gives_its_raw_file_back() {
    let store = data("xyce-ac.svcd");
    assert!(svcd::is_spice_run(&store));
    let raw = svcd::spice_raw(&store).unwrap();
    let golden = std::fs::read(data("xyce-ac.raw")).unwrap();
    assert_eq!(raw, golden);
    let text = String::from_utf8_lossy(&raw[..200]);
    assert!(text.contains("Plotname: AC Analysis"), "{text}");
}

#[test]
fn other_stores_are_not_spice_runs() {
    let store = data("types.svcd");
    assert!(!svcd::is_spice_run(&store));
    assert!(svcd::spice_raw(&store).is_err());
    assert!(!svcd::is_spice_run(data("no-such.svcd")));
    assert!(svcd::spice_raw(data("no-such.svcd")).is_err());
}
