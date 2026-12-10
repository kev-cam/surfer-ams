// SPDX-License-Identifier: GPL-3.0-or-later
// Time the parts of opening a store: `replay_time STORE`.
use std::time::Instant;
fn main() {
    let path = std::env::args().nth(1).expect("store");
    let store = svcd::Store::open(&path).unwrap();
    let t0 = Instant::now();
    store.replay(Some(&[]), |_| {}, |_, _| {}).unwrap();
    let t1 = Instant::now();
    let mut n = 0u64;
    store
        .replay(None, |_| {}, |_, tok| n += tok.len() as u64)
        .unwrap();
    let t2 = Instant::now();
    let opts = wellen::LoadOptions::default();
    let h = svcd::read_header(&path, &opts).unwrap().hierarchy;
    let t3 = Instant::now();
    let _ = svcd::read_body(&path, &h, None).unwrap();
    let t4 = Instant::now();
    println!(
        "replay, no values {:.2} s; formatted values {:.2} s ({n} bytes); header {:.2} s; body with encoder {:.2} s",
        (t1 - t0).as_secs_f64(),
        (t2 - t1).as_secs_f64(),
        (t3 - t2).as_secs_f64(),
        (t4 - t3).as_secs_f64()
    );
}
