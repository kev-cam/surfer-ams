// SPDX-License-Identifier: GPL-3.0-or-later
// Time opening waveforms as Surfer does (header, then the whole body) and
// loading every signal: `load_time FILE_OR_STORE...`.
use std::sync::Arc;
use std::time::Instant;

fn main() {
    let opts = wellen::LoadOptions::default();
    for path in std::env::args().skip(1) {
        let t0 = Instant::now();
        let (h, mut source, table) = if svcd::is_store(&path) {
            let header = svcd::read_header(&path, &opts).unwrap();
            let h = Arc::new(header.hierarchy);
            let (source, table) = svcd::read_body(&path, &h, None).unwrap();
            (h, source, table)
        } else {
            let header = wellen::viewers::read_header_from_file(&path, &opts).unwrap();
            let h = Arc::new(header.hierarchy);
            let body = wellen::viewers::read_body(header.body, &h, None).unwrap();
            (h, body.source, body.time_table)
        };
        let t1 = Instant::now();
        let ids: Vec<_> = h.all_vars().map(|v| h[v].signal_ref()).collect();
        let n = source.load_signals(&ids, &h, true).len();
        let t2 = Instant::now();
        println!(
            "{path}: open {:.2} s, load {n} signals {:.2} s, {} time steps",
            (t1 - t0).as_secs_f64(),
            (t2 - t1).as_secs_f64(),
            table.len()
        );
        if svcd::is_store(&path) {
            // On demand: the time steps, then one signal, ten, all
            let t0 = Instant::now();
            let snap = svcd::Snapshot::open(&path, h.clone()).unwrap();
            let tt = snap.time_table();
            let t1 = Instant::now();
            assert_eq!(tt, table);
            let one = snap.load_signals(&ids[..1]).unwrap();
            let t2 = Instant::now();
            let ten = snap.load_signals(&ids[..ids.len().min(10)]).unwrap();
            let t3 = Instant::now();
            let all = snap.load_signals(&ids).unwrap();
            let t4 = Instant::now();
            println!(
                "{path}: snapshot {:.2} s, 1 signal {:.2} s, {} signals {:.2} s, {} signals {:.2} s",
                (t1 - t0).as_secs_f64(),
                (t2 - t1).as_secs_f64(),
                ten.len(),
                (t3 - t2).as_secs_f64(),
                all.len(),
                (t4 - t3).as_secs_f64(),
            );
            assert_eq!(one.len(), 1);
        }
    }
}
