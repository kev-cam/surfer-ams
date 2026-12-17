// released under BSD 3-Clause License
//
// `Signal::append`: a signal loaded from a shorter run, with the changes of the part of a
// longer run that begins at a keyframe before the shorter one's last step, from that step on,
// is the signal a load of the whole longer run gives -- also when the shorter run had only
// part of its last step.

use wellen::*;

/// One change of the made-up run
#[derive(Clone, Copy, Debug)]
enum Val {
    Bits(&'static str),
    Str(&'static str),
    Level(f64),
    Slope(f64, f64),
}

struct Run {
    hier: Hierarchy,
    ids: Vec<SignalRef>,
    /// per step: (signal number, value); events have `Val::Bits("1")`
    steps: Vec<Vec<(usize, Val)>>,
    /// signal number of the event
    event: usize,
}

fn lcg(seed: &mut u64) -> u64 {
    *seed = seed
        .wrapping_mul(6364136223846793005)
        .wrapping_add(1442695040888963407);
    *seed >> 33
}

/// Signals: a bit, a 9-bit and an 8-bit vector, a string, an event, a real that gets slopes
/// late, a real that has them early and then only levels.  `late` is the step from which
/// bits can be x/z and the late real has slopes.
fn run(n: usize, late: usize, seed: u64) -> Run {
    let mut b = HierarchyBuilder::new(Timescale::new(1, TimescaleUnit::NanoSeconds), None, None);
    b.push_scope("top", ScopeType::Module, None);
    let mut ids = Vec::new();
    for (name, tpe, enc) in [
        ("bit", VarType::Wire, SignalEncoding::BitVector(1)),
        ("v9", VarType::Wire, SignalEncoding::BitVector(9)),
        ("v8", VarType::Wire, SignalEncoding::BitVector(8)),
        ("s", VarType::String, SignalEncoding::String),
        ("e", VarType::Event, SignalEncoding::BitVector(0)),
        ("late", VarType::Real, SignalEncoding::Real),
        ("early", VarType::Real, SignalEncoding::Real),
    ] {
        let s = b.new_signal(enc);
        let index = match enc {
            SignalEncoding::BitVector(w) if w > 1 => Some(VarIndex::new(w as i64 - 1, 0)),
            _ => None,
        };
        b.add_var(name, tpe, VarDirection::Unknown, None, index, None, s);
        ids.push(s);
    }
    b.pop_scope();
    let mut seed = seed;
    let mut steps = Vec::new();
    const BIT2: [&str; 2] = ["0", "1"];
    const BIT9: [&str; 5] = ["0", "1", "x", "z", "h"];
    const V9_2: [&str; 3] = ["b000000000", "b101010101", "b111100001"];
    const V9_9: [&str; 3] = ["b10x0z0101", "bxxxxxxxxx", "b1-1w1l1h1"];
    const V8_2: [&str; 2] = ["b00001111", "b11110000"];
    const V8_4: [&str; 2] = ["b0000x111", "bzzzz0000"];
    const STR: [&str; 3] = ["idle", "busy", "done"];
    for i in 0..n {
        let mut ch = Vec::new();
        let r = lcg(&mut seed);
        let x = i >= late;
        if r % 3 == 0 {
            let v = if x {
                BIT9[(r / 3 % 5) as usize]
            } else {
                BIT2[(r / 3 % 2) as usize]
            };
            ch.push((0, Val::Bits(v)));
        }
        if r % 5 < 2 {
            let v = if x && r % 2 == 0 {
                V9_9[(r / 7 % 3) as usize]
            } else {
                V9_2[(r / 7 % 3) as usize]
            };
            ch.push((1, Val::Bits(v)));
        }
        if r % 4 == 1 {
            let v = if x && r % 3 == 0 {
                V8_4[(r / 11 % 2) as usize]
            } else {
                V8_2[(r / 11 % 2) as usize]
            };
            ch.push((2, Val::Bits(v)));
        }
        if r % 6 == 2 {
            ch.push((3, Val::Str(STR[(r / 13 % 3) as usize])));
        }
        if r % 7 == 3 {
            ch.push((4, Val::Bits("1")));
        }
        if r % 3 == 1 {
            let level = (r % 4) as f64 * 0.5;
            ch.push((
                5,
                if x && r % 2 == 1 {
                    Val::Slope(level, 1e6)
                } else {
                    Val::Level(level)
                },
            ));
        }
        if r % 4 == 2 {
            let level = (r % 3) as f64;
            ch.push((
                6,
                if !x && r % 2 == 0 {
                    Val::Slope(level, -2e6)
                } else {
                    Val::Level(level)
                },
            ));
        }
        steps.push(ch);
    }
    Run {
        hier: b.finish(),
        ids,
        steps,
        event: 4,
    }
}

/// Encodes steps `from..to` as a store replays them: segments of `seg` steps, each from a
/// keyframe at its first step that has every value set so far (events are not values).
/// A slope picked up at a keyframe has its age.  `part`: the last step has only its first
/// changes (it goes on in the longer run).
fn encode(r: &Run, seg: usize, from: usize, to: usize, part: bool) -> (SignalSource, TimeTable) {
    let mut enc = Encoder::new(&r.hier);
    // the value of each signal and when it was set
    let mut now: Vec<Option<(usize, Val)>> = vec![None; r.ids.len()];
    let put = |enc: &mut Encoder, s: SignalRef, v: Val, age: u64| match v {
        Val::Bits(b) => enc.vcd_value_change(s, b.as_bytes()),
        Val::Str(t) => enc.vcd_value_change(s, format!("s{t}").as_bytes()),
        Val::Level(l) => enc.real_change(s, l).unwrap(),
        Val::Slope(l, k) => enc.real_slope_change_aged(s, l, k, age).unwrap(),
    };
    for (i, ch) in r.steps.iter().enumerate().take(to) {
        if i >= from {
            enc.time_change(i as u64 * 10);
            if i % seg == 0 || i == from {
                for (k, v) in now.iter().enumerate() {
                    if let Some((at, v)) = v
                        && k != r.event
                    {
                        put(&mut enc, r.ids[k], *v, (i - at) as u64 * 10);
                    }
                }
            }
            let n = if part && i + 1 == to {
                ch.len() / 2
            } else {
                ch.len()
            };
            for (k, v) in &ch[..n] {
                put(&mut enc, r.ids[*k], *v, 0);
            }
        }
        for (k, v) in ch {
            now[*k] = Some((i, *v));
        }
    }
    enc.finish()
}

fn load(src: &mut SignalSource, r: &Run) -> Vec<Signal> {
    src.load_signals(&r.ids, &r.hier, false)
}

#[test]
fn appended_signals_are_those_of_a_whole_load() {
    let seg = 7;
    for (n, late, seed) in [
        (60, 30, 1),
        (60, 0, 2),
        (60, 59, 3),
        (45, 20, 4),
        (80, 41, 5),
    ] {
        let r = run(n, late, seed);
        let (mut whole_src, whole_table) = encode(&r, seg, 0, n, false);
        let whole = load(&mut whole_src, &r);
        for cut in 1..n {
            for part in [false, true] {
                // the shorter run, and the longer one from the keyframe at or before its last
                // step
                let (mut short_src, short_table) = encode(&r, seg, 0, cut, part);
                let last = cut - 1;
                let start = last / seg * seg;
                let (mut more_src, more_table) = encode(&r, seg, start, n, false);
                assert_eq!(short_table[..], whole_table[..cut]);
                assert_eq!(more_table[..], whole_table[start..]);
                let more = load(&mut more_src, &r);
                for (k, mut s) in load(&mut short_src, &r).into_iter().enumerate() {
                    assert!(
                        s.append(&more[k], (last - start) as u32, last as u32),
                        "signal {k}"
                    );
                    let what = format!("n {n} late {late} cut {cut} part {part} signal {k}");
                    assert_eq!(s, whole[k], "{what}: {s:?} vs {:?}", whole[k]);
                    // and it is stored as a whole load stores it (unless the part of the last
                    // step replaced was what needed more)
                    if !part {
                        assert_eq!(
                            format!("{:?}", s.data()),
                            format!("{:?}", whole[k].data()),
                            "{what}"
                        );
                    }
                }
            }
        }
    }
}

#[test]
fn a_signal_of_another_kind_is_not_appended() {
    let r = run(20, 10, 7);
    let (mut src, _) = encode(&r, 7, 0, 20, false);
    let signals = load(&mut src, &r);
    let mut bit = signals[0].clone();
    let before = format!("{bit:?}");
    for other in [1, 3, 4, 5] {
        assert!(!bit.append(&signals[other], 0, 20), "signal {other}");
    }
    assert_eq!(format!("{bit:?}"), before);
}

/// [encode] of the whole run on a table `mul` times finer (time `i * 10 * mul` for step
/// `i`, ages in its ticks), with an empty step between every two (`i * 10 * mul + 5 *
/// mul`): another run's steps, in a table of two runs
fn encode_finer(r: &Run, seg: usize, mul: u64) -> (SignalSource, TimeTable) {
    let mut enc = Encoder::new(&r.hier);
    let mut now: Vec<Option<(usize, Val)>> = vec![None; r.ids.len()];
    let put = |enc: &mut Encoder, s: SignalRef, v: Val, age: u64| match v {
        Val::Bits(b) => enc.vcd_value_change(s, b.as_bytes()),
        Val::Str(t) => enc.vcd_value_change(s, format!("s{t}").as_bytes()),
        Val::Level(l) => enc.real_change(s, l).unwrap(),
        Val::Slope(l, k) => enc.real_slope_change_aged(s, l, k, age).unwrap(),
    };
    for (i, ch) in r.steps.iter().enumerate() {
        enc.time_change(i as u64 * 10 * mul);
        if i % seg == 0 {
            for (k, v) in now.iter().enumerate() {
                if let Some((at, v)) = v
                    && k != r.event
                {
                    put(&mut enc, r.ids[k], *v, (i - at) as u64 * 10 * mul);
                }
            }
        }
        for (k, v) in ch {
            put(&mut enc, r.ids[*k], *v, 0);
        }
        for (k, v) in ch {
            now[*k] = Some((i, *v));
        }
        enc.time_change(i as u64 * 10 * mul + 5 * mul);
    }
    enc.finish()
}

#[test]
fn a_remapped_signal_is_the_one_on_the_finer_table() {
    for (n, late, seed) in [(60, 30, 1), (60, 0, 2), (45, 20, 4)] {
        let r = run(n, late, seed);
        let (mut src, table) = encode(&r, 7, 0, n, false);
        for mul in [1, 10, 1000] {
            let (mut fine_src, fine_table) = encode_finer(&r, 7, mul);
            // step i of the run is entry 2i of the finer table
            let map: Vec<TimeTableIdx> = (0..table.len() as u32).map(|i| 2 * i).collect();
            for (i, t) in table.iter().enumerate() {
                assert_eq!(fine_table[2 * i], t * mul);
            }
            let fine = load(&mut fine_src, &r);
            for (k, mut s) in load(&mut src, &r).into_iter().enumerate() {
                s.remap_time(&map, mul);
                assert_eq!(s, fine[k], "n {n} seed {seed} mul {mul} signal {k}");
            }
        }
    }
}
