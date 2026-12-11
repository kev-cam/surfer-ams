// SPDX-License-Identifier: GPL-3.0-or-later
// Follow a store while a simulation writes it, then check what was seen:
// `follow STORE SECONDS`.  Every few updates the snapshot's signals are
// loaded; once the run is over (the caller makes sure it is by the end),
// each of those must be the finished store's signal up to the snapshot's
// last time step, and the last snapshot must equal a whole replay.
use std::sync::Arc;
use std::time::{Duration, Instant};

use wellen::{Signal, SignalValueRef, Time};

fn changes(sig: &Signal, table: &[Time], upto: Time) -> Vec<(Time, String)> {
    let mut out: Vec<(Time, String)> = Vec::new();
    for (idx, v) in sig.iter_changes() {
        let t = table[idx as usize];
        if t > upto {
            break;
        }
        let s = match v {
            SignalValueRef::Event => "event".into(),
            SignalValueRef::String(s) => format!("s{s}"),
            SignalValueRef::Real(r) => format!("r{r}"),
            SignalValueRef::RealSlope(s) => format!("r{}", s.level),
            SignalValueRef::BitVec(_) => v.to_bit_string().unwrap(),
        };
        if out.last().map(|(_, l)| l) != Some(&s) {
            out.push((t, s));
        }
    }
    out
}

fn main() {
    let args: Vec<String> = std::env::args().collect();
    let path = &args[1];
    let secs: f64 = args[2].parse().unwrap();
    let opts = wellen::LoadOptions::default();
    let h = Arc::new(svcd::read_header(path, &opts).unwrap().hierarchy);
    let mut ids: Vec<_> = h.all_vars().map(|v| h[v].signal_ref()).collect();
    ids.sort();
    ids.dedup();

    let mut snap = svcd::Snapshot::open(path, h.clone()).unwrap();
    let (mut updates, mut tails) = (0, 0);
    let mut seen: Vec<(Time, Vec<Signal>, Vec<Time>)> = Vec::new();
    let start = Instant::now();
    let mut last_report = 0.0;
    loop {
        let done = start.elapsed().as_secs_f64() >= secs;
        if !done {
            std::thread::sleep(Duration::from_millis(100));
        }
        match snap.update().unwrap() {
            svcd::Update::Same => {}
            svcd::Update::Grew(s) => {
                updates += 1;
                let (segs, tail) = s.extent();
                if tail.is_some() {
                    tails += 1;
                }
                if updates % 5 == 1 {
                    let table = s.time_table();
                    let t0 = Instant::now();
                    let sigs = s.load_signals(&ids).unwrap();
                    assert_eq!(sigs.len(), ids.len());
                    if let Some(&last) = table.last() {
                        if start.elapsed().as_secs_f64() - last_report > 1.0 {
                            last_report = start.elapsed().as_secs_f64();
                            println!(
                                "{segs} segments{}, {} time steps, to {last}, all signals in {:.3} s",
                                tail.map_or(String::new(), |b| format!(" + {b} bytes open")),
                                table.len(),
                                t0.elapsed().as_secs_f64()
                            );
                        }
                        seen.push((last, sigs, table));
                    }
                }
                snap = s;
            }
            svcd::Update::Replaced => panic!("the store was replaced"),
        }
        if done {
            break;
        }
    }
    let (segs, tail) = snap.extent();
    assert!(
        tail.is_none(),
        "the run is not over: {segs} segments and an open one"
    );
    let table = snap.time_table();
    let (mut source, whole_table) = svcd::read_body(path, &h, None).unwrap();
    assert_eq!(table, whole_table, "the last snapshot's time table");
    let whole = source.load_signals(&ids, &h, true);
    let last = snap.load_signals(&ids).unwrap();
    for (w, l) in whole.iter().zip(&last) {
        assert_eq!(changes(w, &table, Time::MAX), changes(l, &table, Time::MAX));
    }
    for (upto, sigs, t) in &seen {
        for (w, s) in whole.iter().zip(sigs) {
            assert_eq!(w.signal_ref(), s.signal_ref());
            assert_eq!(
                changes(w, &table, *upto),
                changes(s, t, *upto),
                "a snapshot to {upto}"
            );
        }
    }
    println!(
        "{updates} updates ({tails} with part of the open segment), {} snapshots checked against the finished store",
        seen.len()
    );
}
