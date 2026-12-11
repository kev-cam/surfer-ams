// released under BSD 3-Clause License
//
// Level + slope events of real signals: `RealSlope`, the `Encoder` calls that make them,
// how they are kept in blocks and read back, and the evaluation rule.

use wellen::*;

/// A change of a real signal by its bits, so that NaNs and `-0.0` compare as what they are.
#[derive(Debug, PartialEq, Clone, Copy)]
enum Ev {
    Level(u64),
    Slope { level: u64, slope: u64, age: u64 },
}

fn lv(level: f64) -> Ev {
    Ev::Level(level.to_bits())
}

fn sl(level: f64, slope: f64) -> Ev {
    aged(level, slope, 0)
}

fn aged(level: f64, slope: f64, age: u64) -> Ev {
    Ev::Slope {
        level: level.to_bits(),
        slope: slope.to_bits(),
        age,
    }
}

fn ev(value: SignalValueRef) -> Ev {
    match value {
        SignalValueRef::Real(r) => Ev::Level(r.to_bits()),
        SignalValueRef::RealSlope(s) => Ev::Slope {
            level: s.level.to_bits(),
            slope: s.slope.to_bits(),
            age: s.age,
        },
        other => panic!("not a real: {other:?}"),
    }
}

/// All changes of a real signal with their times.
fn events(signal: &Signal, table: &[Time]) -> Vec<(Time, Ev)> {
    signal
        .iter_changes()
        .map(|(idx, value)| (table[idx as usize], ev(value)))
        .collect()
}

struct Fixture {
    hier: Hierarchy,
    /// two reals
    a: SignalRef,
    b: SignalRef,
    /// one bit, a 9-bit vector, a string, an event
    bit: SignalRef,
    vec: SignalRef,
    string: SignalRef,
    event: SignalRef,
}

fn fixture_with(timescale: Timescale) -> Fixture {
    let mut builder = HierarchyBuilder::new(timescale, None, None);
    builder.push_scope("top", ScopeType::Module, None);
    let mut var = |name: &str, tpe: VarType, enc: SignalEncoding| {
        let signal = builder.new_signal(enc);
        let index = match enc {
            SignalEncoding::BitVector(bits) if bits > 1 => Some(VarIndex::new(bits as i64 - 1, 0)),
            _ => None,
        };
        builder.add_var(name, tpe, VarDirection::Unknown, None, index, None, signal);
        signal
    };
    let a = var("a", VarType::Real, SignalEncoding::Real);
    let b = var("b", VarType::Real, SignalEncoding::Real);
    let bit = var("bit", VarType::Wire, SignalEncoding::BitVector(1));
    let vec = var("vec", VarType::Wire, SignalEncoding::BitVector(9));
    let string = var("string", VarType::String, SignalEncoding::String);
    let event = var("event", VarType::Event, SignalEncoding::BitVector(0));
    builder.pop_scope();
    Fixture {
        hier: builder.finish(),
        a,
        b,
        bit,
        vec,
        string,
        event,
    }
}

fn fixture() -> Fixture {
    fixture_with(Timescale::new(1, TimescaleUnit::FemtoSeconds))
}

fn load(source: &mut SignalSource, hier: &Hierarchy, id: SignalRef) -> Signal {
    let mut signals = source.load_signals(&[id], hier, false);
    assert_eq!(signals.len(), 1);
    signals.pop().unwrap()
}

/// Finishes the encoder and gives the changes of one real signal.
fn finish_and_read(enc: Encoder, f: &Fixture, id: SignalRef) -> (Signal, Vec<(Time, Ev)>) {
    let (mut source, table) = enc.finish();
    let signal = load(&mut source, &f.hier, id);
    let changes = events(&signal, &table);
    (signal, changes)
}

/// A quiet NaN with a payload (the one the svcd crate uses for "not recorded").
const NAN_PAYLOAD: u64 = 0x7ff8_0000_0000_0002;
/// A negative quiet NaN with another payload.
const NAN_NEGATIVE: u64 = 0xfff8_dead_beef_0001;
/// A signalling NaN.
const NAN_SIGNALLING: u64 = 0x7ff0_0000_0bad_cafe;

/// Spec section 4, the vectors of `libsvcd/tests/golden/eval-vectors.txt`:
/// `level_bits slope_bits has_slope n exp value_bits`.
const EVAL_VECTORS: &str = "\
3ff0000000000000 412e848000000000 1 250 -15 3ff00000431bde83
3fe0000000000000 c1adcd6500000000 1 5000000 -15 bfe8000000000000
3fe0000000000000 c1adcd6500000000 1 5 -9 bfe8000000000000
400a666666666666 41d2a05f20000000 1 123 -18 400a66667b0935b3
0000000000000000 3ff0000000000000 1 1152921504606846977 -21 3f52e3b40a0e9b4f
3f50624dd2f1a9fc 401c000000000000 1 300000000000000000007 -21 4000ced916872b02
3fb999999999999a 3fd5555555555555 1 1000000007 -15 3fb9999f31417a7f
4000000000000000 7ff8000000000000 1 0 -15 4000000000000000
8000000000000000 8000000000000000 1 10 -9 8000000000000000
8000000000000000 0000000000000000 0 10 -9 8000000000000000
3ff0000000000000 3fd0000000000000 1 3 0 3ffc000000000000
";

/// Checks vectors in the form of [EVAL_VECTORS] (`#` starts a comment line) and counts them.
fn check_eval_vectors(text: &str) -> usize {
    let mut count = 0;
    for line in text.lines().map(str::trim) {
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let fields: Vec<&str> = line.split_whitespace().collect();
        assert_eq!(fields.len(), 6, "{line}");
        let bits = |s: &str| u64::from_str_radix(s, 16).unwrap();
        let level = f64::from_bits(bits(fields[0]));
        let slope = f64::from_bits(bits(fields[1]));
        let has_slope = match fields[2] {
            "0" => false,
            "1" => true,
            other => panic!("has_slope {other}"),
        };
        let n: u128 = fields[3].parse().unwrap();
        let exp: i32 = fields[4].parse().unwrap();
        let expected = bits(fields[5]);
        let value = analog::eval(level, has_slope.then_some(slope), n, exp);
        assert_eq!(
            value.to_bits(),
            expected,
            "{line}: got {:016x}",
            value.to_bits()
        );
        count += 1;
    }
    count
}

/// The vector files of the svcd library, which defines the rule. They are there when this
/// crate is where it lives, in the surfer-ams tree next to `libsvcd`; `WELLEN_EVAL_VECTORS`
/// names another directory to take them from. Without them there is nothing to compare.
#[test]
fn svcd_eval_vector_files() {
    let (dir, asked_for) = match std::env::var_os("WELLEN_EVAL_VECTORS") {
        Some(dir) => (std::path::PathBuf::from(dir), true),
        None => (
            std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../libsvcd/tests/golden"),
            false,
        ),
    };
    let read = |name: &str| match std::fs::read_to_string(dir.join(name)) {
        Ok(text) => Some(text),
        Err(e) if asked_for => panic!("{}: {e}", dir.join(name).display()),
        Err(_) => {
            eprintln!("no {}: not compared", dir.join(name).display());
            None
        }
    };
    // the copy above is the file
    if let Some(text) = read("eval-vectors.txt") {
        let lines = |t: &str| -> Vec<String> {
            t.lines()
                .map(str::trim)
                .filter(|l| !l.is_empty() && !l.starts_with('#'))
                .map(|l| l.split_whitespace().collect::<Vec<_>>().join(" "))
                .collect()
        };
        assert_eq!(lines(&text), lines(EVAL_VECTORS));
    }
    // more vectors, made to tell the rule from other ways to compute the value
    if let Some(text) = read("eval-vectors-extra.txt") {
        assert!(check_eval_vectors(&text) >= 100);
    }
}

#[test]
fn analog_eval_vectors() {
    assert_eq!(check_eval_vectors(EVAL_VECTORS), 11);

    // the time in seconds on its own: 250 fs, and one instant in two units
    assert_eq!(analog::dt_seconds(250, -15), 250.0 / 1e15);
    assert_eq!(
        analog::dt_seconds(5_000_000, -15).to_bits(),
        analog::dt_seconds(5, -9).to_bits()
    );
    assert_eq!(analog::dt_seconds(5, -9), 5.0 / 1e9);
    assert_eq!(analog::dt_seconds(0, -15), 0.0);
    // a level never does arithmetic: a NaN "slope" that is not there does not matter
    assert_eq!(
        analog::eval(-0.0, None, 7, -9).to_bits(),
        (-0.0f64).to_bits()
    );
    // -0.0 + 0.0 * dt would be +0.0: at the event's own time the level is returned as it is
    assert_eq!(
        analog::eval(-0.0, Some(0.0), 0, -9).to_bits(),
        (-0.0f64).to_bits()
    );
    assert_eq!(
        analog::eval(-0.0, Some(0.0), 1, -9).to_bits(),
        0.0f64.to_bits()
    );
}

#[test]
fn real_change_keeps_bits() {
    let f = fixture();
    let values = [
        f64::from_bits(NAN_PAYLOAD),
        -0.0,
        f64::from_bits(1), // the smallest subnormal
        f64::MIN_POSITIVE / 2.0,
        f64::from_bits(NAN_NEGATIVE),
        0.0,
        f64::from_bits(NAN_SIGNALLING),
        f64::INFINITY,
        f64::NEG_INFINITY,
        f64::MAX,
        f64::NAN,
        0.1,
    ];
    let mut enc = Encoder::new(&f.hier);
    let mut expected = Vec::new();
    for (ii, value) in values.iter().enumerate() {
        let time = ii as u64 * 3;
        enc.time_change(time);
        assert_eq!(enc.real_change(f.a, *value), Ok(()));
        expected.push((time, lv(*value)));
    }
    let (signal, changes) = finish_and_read(enc, &f, f.a);
    assert_eq!(changes, expected);
    assert!(!signal.has_slopes());
}

#[test]
fn slope_round_trip() {
    let f = fixture();
    let nan = f64::from_bits(NAN_PAYLOAD);
    let script: Vec<(u64, f64, Option<f64>)> = vec![
        (0, 1.0, Some(2.5e9)),
        (10, -0.0, Some(-0.0)), // a slope of -0.0 is a slope
        (20, 3.0, Some(nan)),
        (30, f64::from_bits(1), Some(f64::MIN_POSITIVE)),
        (40, 7.0, None),
        (41, nan, Some(f64::from_bits(NAN_NEGATIVE))),
        (50, f64::from_bits(NAN_SIGNALLING), Some(f64::NEG_INFINITY)),
        (60, 7.0, Some(0.0)), // a slope of +0.0 is a level
        (70, 0.25, Some(-1e-300)),
    ];
    let mut enc = Encoder::new(&f.hier);
    let mut expected = Vec::new();
    for (time, level, slope) in &script {
        enc.time_change(*time);
        match slope {
            Some(slope) => {
                assert_eq!(enc.real_slope_change(f.a, *level, *slope), Ok(()));
                if slope.to_bits() == 0 {
                    expected.push((*time, lv(*level)));
                } else {
                    expected.push((*time, sl(*level, *slope)));
                }
            }
            None => {
                assert_eq!(enc.real_change(f.a, *level), Ok(()));
                expected.push((*time, lv(*level)));
            }
        }
    }
    // enough of them for the block to be worth compressing
    for ii in 0..500u64 {
        let time = 100 + ii;
        enc.time_change(time);
        let (level, slope) = ((ii % 7) as f64, 1e6 * (ii % 3) as f64 + 1.0);
        enc.real_slope_change(f.a, level, slope).unwrap();
        expected.push((time, sl(level, slope)));
    }
    let (mut source, table) = enc.finish();
    let signal = load(&mut source, &f.hier, f.a);
    assert!(signal.has_slopes());
    assert_eq!(events(&signal, &table), expected);
    // the entry that was given as a level reads back as the Real kind, not as a slope of 0
    let at_40 = signal.get_offset(4).unwrap();
    assert!(matches!(
        signal.get_value_at(&at_40, 0),
        SignalValueRef::Real(v) if v == 7.0
    ));

    // the same through the multi-threaded loader, together with other signals
    let mut all = source.load_signals(&[f.b, f.a, f.bit], &f.hier, true);
    all.sort_by_key(|s| s.signal_ref().index());
    assert_eq!(all[0].signal_ref(), f.a);
    assert_eq!(events(&all[0], &table), expected);
    // b never changed
    assert_eq!(all[1].signal_ref(), f.b);
    assert_eq!(all[1].time_indices().len(), 0);
    assert!(!all[1].has_slopes());
}

#[test]
fn widen_inside_a_block() {
    let f = fixture();
    let mut enc = Encoder::new(&f.hier);
    let mut expected = Vec::new();
    // Levels first, with time index deltas that take one, two and three bytes, then the first
    // slope of the block: what the block already holds is re-encoded.
    let level_steps = [0u64, 1, 2, 130, 131, 17_000];
    for step in 0..20_000u64 {
        enc.time_change(step * 5);
        if level_steps.contains(&step) {
            let level = -(step as f64) - 0.5;
            enc.real_change(f.a, level).unwrap();
            expected.push((step * 5, lv(level)));
        }
        if step == 17_001 {
            enc.real_slope_change(f.a, 1.0, -3.0).unwrap();
            expected.push((step * 5, sl(1.0, -3.0)));
        }
        if step == 17_002 {
            // a level after the slope, in the wide block
            enc.real_change(f.a, 2.0).unwrap();
            expected.push((step * 5, lv(2.0)));
        }
        if step == 19_000 {
            // and as a VCD token
            enc.vcd_value_change(f.a, b"r-4.5");
            expected.push((step * 5, lv(-4.5)));
        }
        if step == 19_500 {
            enc.try_vcd_value_change(f.a, b"R1e3").unwrap();
            expected.push((step * 5, lv(1000.0)));
        }
        // the other real stays a plain one
        if step % 1000 == 0 {
            enc.real_change(f.b, step as f64).unwrap();
        }
    }
    let (mut source, table) = enc.finish();
    let a = load(&mut source, &f.hier, f.a);
    assert!(a.has_slopes());
    assert_eq!(events(&a, &table), expected);
    // the earlier entries are levels again, of the Real kind
    for (_, value) in a.iter_changes().take(level_steps.len()) {
        assert!(matches!(value, SignalValueRef::Real(_)), "{value:?}");
    }
    let b = load(&mut source, &f.hier, f.b);
    assert!(!b.has_slopes());
    assert_eq!(b.time_indices().len(), 20);
}

/// The number of time steps in one of the encoder's blocks. A new block continues the time
/// step the block before it ended with.
const BLOCK_STEPS: u64 = u16::MAX as u64;

#[test]
fn wide_and_narrow_blocks_mix() {
    let f = fixture();
    let mut enc = Encoder::new(&f.hier);
    let mut expected_a = Vec::new();
    let mut expected_b = Vec::new();
    // block 0 has steps 0..=65534, block 1 steps 65535..=131068, block 2 the rest
    let last_of_block_0 = BLOCK_STEPS - 1;
    let first_of_block_1 = BLOCK_STEPS;
    let last_of_block_1 = 2 * (BLOCK_STEPS - 1);
    let first_of_block_2 = last_of_block_1 + 1;
    let total = 150_000u64;
    assert!(first_of_block_2 + 1000 < total);
    let time = |step: u64| step * 2 + 1;
    for step in 0..total {
        enc.time_change(time(step));
        // a: a level every 5000 steps in all blocks
        if step % 5000 == 0 {
            enc.real_change(f.a, step as f64 + 0.5).unwrap();
            expected_a.push((time(step), lv(step as f64 + 0.5)));
        }
        // a level ends block 0 and the same level begins block 1, which is the wide one:
        // a repeat across the boundary is dropped
        if step == last_of_block_0 {
            enc.real_change(f.a, 11.0).unwrap();
            expected_a.push((time(step), lv(11.0)));
        }
        if step == first_of_block_1 {
            enc.real_change(f.a, 11.0).unwrap();
        }
        // slopes in block 1 only
        if step > first_of_block_1 && step < last_of_block_1 && step % 7001 == 0 {
            let (lvl, slope) = (step as f64, -(step as f64) * 1e3);
            enc.real_slope_change(f.a, lvl, slope).unwrap();
            expected_a.push((time(step), sl(lvl, slope)));
        }
        // block 1 ends with a slope, block 2 (narrow again) begins with the same level:
        // that is a change, the ramp ends there
        if step == last_of_block_1 {
            enc.real_slope_change(f.a, 12.0, 1.0).unwrap();
            expected_a.push((time(step), sl(12.0, 1.0)));
        }
        if step == first_of_block_2 {
            enc.real_change(f.a, 12.0).unwrap();
            expected_a.push((time(step), lv(12.0)));
        }
        // b: levels only, in all blocks
        if step % 3000 == 0 {
            enc.real_change(f.b, -(step as f64)).unwrap();
            expected_b.push((time(step), lv(-(step as f64))));
        }
    }
    let (mut source, table) = enc.finish();
    assert_eq!(table.len(), total as usize);
    let a = load(&mut source, &f.hier, f.a);
    assert!(a.has_slopes());
    assert_eq!(events(&a, &table), expected_a);
    // there are slopes, and levels from before, inside and after the wide block
    assert!(
        expected_a
            .iter()
            .filter(|e| matches!(e.1, Ev::Slope { .. }))
            .count()
            > 5
    );
    let b = load(&mut source, &f.hier, f.b);
    assert!(!b.has_slopes());
    assert_eq!(events(&b, &table), expected_b);
}

#[test]
fn slope_repeat_kept_level_repeat_dropped() {
    let f = fixture();
    let mut enc = Encoder::new(&f.hier);
    let script: Vec<(u64, f64, f64, bool)> = vec![
        (0, 1.0, 0.0, true),
        (1, 1.0, 0.0, false), // level repeats level: dropped
        (2, 1.0, 5.0, true),  // a slope from the same level: a change
        (3, 1.0, 5.0, true),  // the same event again: kept, the ramp starts over at 1.0
        (4, 1.0, 5.0, true),
        (5, 1.0, 0.0, true), // a level after a slope with the same level: kept
        (6, 1.0, 0.0, false),
        (7, 1.0, -0.0, true), // -0.0 is a slope
        (8, 1.0, -0.0, true),
        (9, 2.0, 0.0, true),
        (10, 2.0, 0.0, false),
        (11, -2.0, 0.0, true),
        (12, 0.0, 0.0, true),
        (13, -0.0, 0.0, true), // other bits, another level
        (14, -0.0, 0.0, false),
    ];
    let mut expected = Vec::new();
    for (time, level, slope, kept) in &script {
        enc.time_change(*time);
        enc.real_slope_change(f.a, *level, *slope).unwrap();
        if *kept {
            let event = if slope.to_bits() == 0 {
                lv(*level)
            } else {
                sl(*level, *slope)
            };
            expected.push((*time, event));
        }
        // the same levels in a signal without slopes: the rule that was there before
        enc.real_change(f.b, *level).unwrap();
    }
    let (mut source, table) = enc.finish();
    let a = load(&mut source, &f.hier, f.a);
    assert_eq!(events(&a, &table), expected);
    let b = load(&mut source, &f.hier, f.b);
    assert_eq!(
        events(&b, &table),
        vec![
            (0, lv(1.0)),
            (9, lv(2.0)),
            (11, lv(-2.0)),
            (12, lv(0.0)),
            (13, lv(-0.0))
        ]
    );
}

#[test]
fn two_changes_at_one_time_last_wins() {
    let f = fixture();
    let mut enc = Encoder::new(&f.hier);
    enc.time_change(2);
    enc.real_change(f.a, 0.5).unwrap();
    enc.time_change(5);
    enc.real_slope_change(f.a, 1.0, 2.0).unwrap();
    enc.real_slope_change(f.a, 3.0, 4.0).unwrap();
    enc.time_change(5); // an equal time is not a new time step
    enc.real_change(f.a, 9.0).unwrap();
    enc.time_change(8);
    enc.real_change(f.a, 1.0).unwrap();
    enc.real_slope_change(f.a, 1.0, 1.0).unwrap();
    // a signal without slopes: two levels at one time
    enc.real_change(f.b, 1.0).unwrap();
    enc.real_change(f.b, 2.0).unwrap();
    enc.time_change(9);
    let (mut source, table) = enc.finish();
    assert_eq!(table, vec![2, 5, 8, 9]);

    let a = load(&mut source, &f.hier, f.a);
    assert_eq!(
        events(&a, &table),
        vec![
            (2, lv(0.5)),
            (5, sl(1.0, 2.0)),
            (5, sl(3.0, 4.0)),
            (5, lv(9.0)),
            (8, lv(1.0)),
            (8, sl(1.0, 1.0)),
        ]
    );
    // all of them are there in order, and the last one is the value from that time on
    let at_5 = a.get_offset(1).unwrap();
    assert_eq!(at_5.elements, 3);
    assert!(at_5.time_match);
    assert_eq!(ev(a.get_value_at(&at_5, 0)), sl(1.0, 2.0));
    assert_eq!(ev(a.get_value_at(&at_5, 1)), sl(3.0, 4.0));
    assert_eq!(ev(a.get_value_at(&at_5, at_5.elements - 1)), lv(9.0));
    let at_8 = a.get_offset(2).unwrap();
    assert_eq!(at_8.elements, 2);
    assert_eq!(ev(a.get_value_at(&at_8, at_8.elements - 1)), sl(1.0, 1.0));
    // a later time finds the same changes
    let at_9 = a.get_offset(3).unwrap();
    assert!(!at_9.time_match);
    assert_eq!(at_9.elements, 2);
    assert_eq!(ev(a.get_value_at(&at_9, at_9.elements - 1)), sl(1.0, 1.0));

    let b = load(&mut source, &f.hier, f.b);
    assert!(!b.has_slopes());
    assert_eq!(events(&b, &table), vec![(8, lv(1.0)), (8, lv(2.0))]);
    let at_8 = b.get_offset(2).unwrap();
    assert_eq!(ev(b.get_value_at(&at_8, at_8.elements - 1)), lv(2.0));
}

#[test]
fn aged_change() {
    let f = fixture();
    let mut enc = Encoder::new(&f.hier);
    enc.time_change(100);
    assert_eq!(enc.real_slope_change_aged(f.a, 1.0, 2e12, 40), Ok(()));
    enc.time_change(200);
    // as old as the run
    assert_eq!(enc.real_slope_change_aged(f.a, -1.0, 0.5, 200), Ok(()));
    enc.time_change(300);
    // an age of 0 is the plain call
    assert_eq!(enc.real_slope_change_aged(f.a, 4.0, 0.5, 0), Ok(()));
    enc.time_change(400);
    // a slope of +0.0 with an age is not a level: it is kept as given
    assert_eq!(enc.real_slope_change_aged(f.a, 4.0, 0.0, 7), Ok(()));
    enc.time_change(500);
    // a slope of +0.0 with an age of 0 is a level
    assert_eq!(enc.real_slope_change_aged(f.a, 4.0, 0.0, 0), Ok(()));
    enc.time_change(u64::MAX);
    assert_eq!(enc.real_slope_change_aged(f.a, 5.0, 1.0, u64::MAX), Ok(()));
    let (signal, changes) = finish_and_read(enc, &f, f.a);
    assert!(signal.has_slopes());
    assert_eq!(
        changes,
        vec![
            (100, aged(1.0, 2e12, 40)),
            (200, aged(-1.0, 0.5, 200)),
            (300, sl(4.0, 0.5)),
            (400, aged(4.0, 0.0, 7)),
            (500, lv(4.0)),
            (u64::MAX, aged(5.0, 1.0, u64::MAX)),
        ]
    );
    // the event began 40 fs before the change: at the change it has already risen
    let fs = Timescale::new(1, TimescaleUnit::FemtoSeconds);
    let first = match signal.iter_changes().next().unwrap().1 {
        SignalValueRef::RealSlope(s) => s,
        other => panic!("{other:?}"),
    };
    assert_eq!(first.value_after(0, fs), 1.0 + 2e12 * (40.0 / 1e15));
    assert_eq!(first.value_after(60, fs), 1.0 + 2e12 * (100.0 / 1e15));
}

#[test]
fn bad_age() {
    let f = fixture();
    let mut enc = Encoder::new(&f.hier);
    enc.time_change(0);
    assert_eq!(
        enc.real_slope_change_aged(f.a, 1.0, 2.0, 1),
        Err(EncodeError::BadAge(f.a, 1))
    );
    enc.time_change(100);
    assert_eq!(
        enc.real_slope_change_aged(f.a, 1.0, 2.0, 101),
        Err(EncodeError::BadAge(f.a, 101))
    );
    assert_eq!(
        enc.real_slope_change_aged(f.a, 1.0, 0.0, u64::MAX),
        Err(EncodeError::BadAge(f.a, u64::MAX))
    );
    assert_eq!(
        EncodeError::BadAge(f.a, 101).to_string(),
        format!("age 101 is before time 0 for signal {:?}", f.a)
    );
    // nothing was stored
    let (signal, changes) = finish_and_read(enc, &f, f.a);
    assert_eq!(changes, vec![]);
    assert!(!signal.has_slopes());
}

#[test]
fn try_vcd_value_change_reports() {
    let f = fixture();
    let mut enc = Encoder::new(&f.hier);
    let missing = SignalRef::from_index(99).unwrap();

    // before any time step
    assert_eq!(
        enc.try_vcd_value_change(f.a, b"r1.5"),
        Err(EncodeError::NoTimeStep)
    );
    assert_eq!(enc.real_change(f.a, 1.5), Err(EncodeError::NoTimeStep));
    assert_eq!(
        enc.real_slope_change(f.a, 1.5, 1.0),
        Err(EncodeError::NoTimeStep)
    );
    assert_eq!(
        enc.real_slope_change_aged(f.a, 1.5, 1.0, 0),
        Err(EncodeError::NoTimeStep)
    );

    enc.time_change(10);
    type Outcome = std::result::Result<(), EncodeError>;
    let malformed = |result: Outcome, signal: SignalRef, token: &[u8]| match result {
        Err(EncodeError::Malformed(s, reason)) => {
            assert_eq!(s, signal);
            assert!(!reason.is_empty());
        }
        other => panic!(
            "{:?} on {signal:?}: expected Malformed, got {other:?}",
            String::from_utf8_lossy(token)
        ),
    };
    // a real
    for token in [
        b"rxyz".as_slice(),
        b"r",
        b"1",
        b"",
        b"b1010",
        b"s1.5",
        b"r1.5 ",
        b"r 1.5",
        b"r1.5.2",
        b"r0x10",
        b"r\xff\xfe",
        b"1.5",
    ] {
        malformed(enc.try_vcd_value_change(f.a, token), f.a, token);
    }
    // one bit
    for token in [b"2".as_slice(), b"r1.5", b"1q"] {
        malformed(enc.try_vcd_value_change(f.bit, token), f.bit, token);
    }
    // nine bits
    for token in [
        b"".as_slice(),
        b"b",
        b"b0101010102",
        b"b0101010101",
        b"b101q",
        b"bh01",
        b"r1.5",
    ] {
        malformed(enc.try_vcd_value_change(f.vec, token), f.vec, token);
    }
    // a string
    for token in [b"".as_slice(), b"hello", b"r1.5"] {
        malformed(enc.try_vcd_value_change(f.string, token), f.string, token);
    }
    // an event
    malformed(enc.try_vcd_value_change(f.event, b"11"), f.event, b"11");

    // a signal that is not there
    assert_eq!(
        enc.try_vcd_value_change(missing, b"r1.5"),
        Err(EncodeError::UnknownSignal(missing))
    );
    assert_eq!(
        enc.real_change(missing, 1.5),
        Err(EncodeError::UnknownSignal(missing))
    );
    assert_eq!(
        enc.real_slope_change(missing, 1.5, 1.0),
        Err(EncodeError::UnknownSignal(missing))
    );
    // a signal of another kind
    assert_eq!(
        enc.real_change(f.bit, 1.5),
        Err(EncodeError::WrongKind(f.bit, SignalEncoding::BitVector(1)))
    );
    assert_eq!(
        enc.real_slope_change(f.string, 1.5, 1.0),
        Err(EncodeError::WrongKind(f.string, SignalEncoding::String))
    );
    assert_eq!(
        enc.real_slope_change_aged(f.vec, 1.5, 1.0, 1),
        Err(EncodeError::WrongKind(f.vec, SignalEncoding::BitVector(9)))
    );
    // the messages say what is wrong
    assert_eq!(EncodeError::NoTimeStep.to_string(), "no time step yet");
    assert!(
        enc.try_vcd_value_change(f.a, b"rxyz")
            .unwrap_err()
            .to_string()
            .contains("rxyz")
    );

    // none of that stored anything, and the encoder still works
    let (mut source, table) = enc.snapshot();
    for id in [f.a, f.bit, f.vec, f.string, f.event] {
        assert_eq!(load(&mut source, &f.hier, id).time_indices().len(), 0);
    }
    assert_eq!(table, vec![10]);

    enc.time_change(20);
    for (id, token) in [
        (f.a, b"r1.5".as_slice()),
        (f.bit, b"1"),
        (f.vec, b"b101"),
        (f.string, b"shello world"),
        (f.event, b"1"),
    ] {
        assert_eq!(enc.try_vcd_value_change(id, token), Ok(()));
    }
    enc.time_change(30);
    for (id, token) in [
        (f.a, b"R-2e3".as_slice()),
        (f.bit, b"x"),
        (f.vec, b"bz"),
        (f.string, b"S"),
        (f.event, b""),
    ] {
        assert_eq!(enc.try_vcd_value_change(id, token), Ok(()));
    }
    enc.time_change(40);
    for token in [b"rnan".as_slice(), b"r-inf", b"r+1.", b"r.5e-3"] {
        assert_eq!(enc.try_vcd_value_change(f.b, token), Ok(()));
    }
    let (mut source, table) = enc.finish();
    assert_eq!(
        events(&load(&mut source, &f.hier, f.a), &table),
        vec![(20, lv(1.5)), (30, lv(-2000.0))]
    );
    let strings = |id: SignalRef, source: &mut SignalSource| -> Vec<(Time, String)> {
        load(source, &f.hier, id)
            .iter_changes()
            .map(|(idx, v)| (table[idx as usize], v.to_string()))
            .collect()
    };
    assert_eq!(
        strings(f.bit, &mut source),
        vec![(20, "1".to_string()), (30, "x".to_string())]
    );
    assert_eq!(
        strings(f.vec, &mut source),
        vec![(20, "000000101".to_string()), (30, "zzzzzzzzz".to_string())]
    );
    assert_eq!(
        strings(f.string, &mut source),
        vec![(20, "hello world".to_string()), (30, "".to_string())]
    );
    assert_eq!(
        strings(f.event, &mut source),
        vec![(20, "Event".to_string()), (30, "Event".to_string())]
    );
    let b = load(&mut source, &f.hier, f.b);
    let b_values: Vec<f64> = b
        .iter_changes()
        .map(|(_, v)| f64::try_from(v).unwrap())
        .collect();
    assert_eq!(b_values.len(), 4);
    assert!(b_values[0].is_nan());
    assert_eq!(b_values[1..], [f64::NEG_INFINITY, 1.0, 0.0005]);
}

/// A signal with levels, slopes, an aged event and two changes at one time.
fn slopes_signal(f: &Fixture) -> (Signal, Vec<Time>, Vec<(Time, Ev)>) {
    let mut enc = Encoder::new(&f.hier);
    let mut expected = Vec::new();
    for step in 0..400u64 {
        let time = step * 10;
        enc.time_change(time);
        match step % 4 {
            0 => {
                enc.real_change(f.a, step as f64).unwrap();
                expected.push((time, lv(step as f64)));
            }
            1 => {
                enc.real_slope_change(f.a, step as f64, 1e9).unwrap();
                expected.push((time, sl(step as f64, 1e9)));
            }
            2 => {
                enc.real_slope_change_aged(f.a, 0.5, -1e9, step).unwrap();
                expected.push((time, aged(0.5, -1e9, step)));
                enc.real_slope_change(f.a, 0.5, -0.0).unwrap();
                expected.push((time, sl(0.5, -0.0)));
            }
            _ => {}
        }
    }
    let (mut source, table) = enc.finish();
    let signal = load(&mut source, &f.hier, f.a);
    assert_eq!(events(&signal, &table), expected);
    (signal, table, expected)
}

#[test]
fn compressed_signal_round_trip_with_slopes() {
    let f = fixture();
    let (signal, table, expected) = slopes_signal(&f);
    assert!(signal.has_slopes());

    let compressed = CompressedSignal::compress(&signal);
    let back = compressed.uncompress();
    assert!(back.has_slopes());
    assert_eq!(back.signal_ref(), f.a);
    assert_eq!(events(&back, &table), expected);
    assert_eq!(back.time_indices(), signal.time_indices());
    assert_eq!(back, signal);
    assert!(back.data() == signal.data());

    // a signal without slopes stays one
    let mut enc = Encoder::new(&f.hier);
    for step in 0..100u64 {
        enc.time_change(step);
        enc.real_change(f.b, (step / 2) as f64).unwrap();
    }
    let (mut source, _) = enc.finish();
    let plain = load(&mut source, &f.hier, f.b);
    let plain_back = CompressedSignal::compress(&plain).uncompress();
    assert!(!plain_back.has_slopes());
    assert!(plain_back.data() == plain.data());
    assert_eq!(plain_back.time_indices().len(), 50);

    // an empty real signal
    let mut enc = Encoder::new(&f.hier);
    enc.time_change(0);
    let (mut source, _) = enc.finish();
    let empty = load(&mut source, &f.hier, f.a);
    let empty_back = CompressedSignal::compress(&empty).uncompress();
    assert!(!empty_back.has_slopes());
    assert_eq!(empty_back.time_indices().len(), 0);
}

#[cfg(feature = "serde1")]
mod serde_forms {
    use super::*;

    #[test]
    fn serde_round_trip_with_slopes() {
        let f = fixture();
        let (signal, table, expected) = slopes_signal(&f);

        let bytes = bincode::serialize(&signal).unwrap();
        let back: Signal = bincode::deserialize(&bytes).unwrap();
        assert!(back.has_slopes());
        assert_eq!(events(&back, &table), expected);
        assert!(back.data() == signal.data());

        let compressed = CompressedSignal::compress(&signal);
        let bytes = bincode::serialize(&compressed).unwrap();
        let back: CompressedSignal = bincode::deserialize(&bytes).unwrap();
        let back = back.uncompress();
        assert!(back.has_slopes());
        assert_eq!(events(&back, &table), expected);

        let event = RealSlope {
            level: f64::from_bits(NAN_PAYLOAD),
            slope: -0.0,
            age: 7,
        };
        let bytes = bincode::serialize(&event).unwrap();
        assert_eq!(bytes.len(), 24);
        let back: RealSlope = bincode::deserialize(&bytes).unwrap();
        assert_eq!(back.level.to_bits(), NAN_PAYLOAD);
        assert_eq!(back.slope.to_bits(), (-0.0f64).to_bits());
        assert_eq!(back.age, 7);
    }

    /// The signals `serde_forms_of_existing_kinds_are_unchanged` pins the bytes of.
    fn existing_kinds(f: &Fixture) -> Vec<Signal> {
        let mut enc = Encoder::new(&f.hier);
        enc.time_change(0);
        enc.vcd_value_change(f.a, b"r1.5");
        enc.vcd_value_change(f.bit, b"1");
        enc.vcd_value_change(f.vec, b"b101");
        enc.vcd_value_change(f.string, b"sidle");
        enc.vcd_value_change(f.event, b"1");
        enc.time_change(7);
        enc.vcd_value_change(f.a, b"r-2");
        enc.vcd_value_change(f.bit, b"z");
        enc.vcd_value_change(f.vec, b"bx01");
        enc.vcd_value_change(f.string, b"srun");
        enc.vcd_value_change(f.event, b"1");
        let (mut source, _) = enc.finish();
        [f.a, f.bit, f.vec, f.string, f.event]
            .into_iter()
            .map(|id| load(&mut source, &f.hier, id))
            .collect()
    }

    fn hex(bytes: &[u8]) -> String {
        bytes.iter().map(|b| format!("{b:02x}")).collect()
    }

    /// The fork shares its crate version with upstream wellen, and that version is all a
    /// Surfer client and server compare. So what upstream serialises must not change: these
    /// bytes were made by unmodified wellen 0.25.7 (bincode 1.3.3, as Surfer uses) from the
    /// same calls.
    #[test]
    fn serde_forms_of_existing_kinds_are_unchanged() {
        let f = fixture();
        let signals = existing_kinds(&f);
        let plain: Vec<String> = signals
            .iter()
            .map(|s| hex(&bincode::serialize(s).unwrap()))
            .collect();
        let compressed: Vec<String> = signals
            .iter()
            .map(|s| hex(&bincode::serialize(&CompressedSignal::compress(s)).unwrap()))
            .collect();
        assert_eq!(plain, UPSTREAM_SIGNALS, "Signal");
        assert_eq!(compressed, UPSTREAM_COMPRESSED, "CompressedSignal");
    }

    /// a (real), bit, vec (9 bits, 4 states), string, event
    const UPSTREAM_SIGNALS: [&str; 5] = [
        "01000000020000000000000000000000010000000000000001000000080000001000000000000000000000000000f83f00000000000000c0",
        "030000000200000000000000000000000100000000000000000000000100000001000000000100000002000000000000000143",
        "0400000002000000000000000000000001000000000000000000000001000000090000000003000000060000000000000000000542aaa1",
        "0500000002000000000000000000000001000000010000000200000000000000040000000000000069646c65030000000000000072756e",
        "06000000020000000000000000000000010000000000000002000000000000000000000000000000",
    ];
    const UPSTREAM_COMPRESSED: [&str; 5] = [
        "0100000001000000120000000000000000000000000000f83f0100000000000000c00000000000000000",
        "030000000200000001000000020000000000000001130000000001000000",
        "04000000020000000900000007000000000000000000050502aaa10000000001000000",
        "05000000000000000b00000000000000000469646c65010372756e0000000000000000",
        "060000000200000000000000020000000000000000010000000000000000",
    ];
}

#[test]
fn value_after_matches_eval() {
    let event = RealSlope {
        level: 0.5,
        slope: -1e9,
        age: 0,
    };
    let old = RealSlope { age: 3, ..event };
    for factor in [1u32, 10, 100] {
        for (unit, exp) in [
            (TimescaleUnit::ZeptoSeconds, -21),
            (TimescaleUnit::AttoSeconds, -18),
            (TimescaleUnit::FemtoSeconds, -15),
            (TimescaleUnit::PicoSeconds, -12),
            (TimescaleUnit::NanoSeconds, -9),
            (TimescaleUnit::MicroSeconds, -6),
            (TimescaleUnit::MilliSeconds, -3),
            (TimescaleUnit::Seconds, 0),
            (TimescaleUnit::Unknown, 0),
        ] {
            let timescale = Timescale::new(factor, unit);
            for ticks in [0u64, 1, 7, 250, 5_000_000, 1 << 54, u64::MAX] {
                let n = u128::from(ticks) * u128::from(factor);
                assert_eq!(
                    event.value_after(ticks, timescale).to_bits(),
                    analog::eval(0.5, Some(-1e9), n, exp).to_bits(),
                    "{ticks} x {factor} {unit:?}"
                );
                // the age counts in ticks of the time table, like `ticks`
                let n = (u128::from(ticks) + 3) * u128::from(factor);
                assert_eq!(
                    old.value_after(ticks, timescale).to_bits(),
                    analog::eval(0.5, Some(-1e9), n, exp).to_bits(),
                    "{ticks} + 3 x {factor} {unit:?}"
                );
            }
        }
    }
    // one instant in three timescales: the same bits
    let in_fs = event.value_after(5_000_000, Timescale::new(1, TimescaleUnit::FemtoSeconds));
    let in_100fs = event.value_after(50_000, Timescale::new(100, TimescaleUnit::FemtoSeconds));
    let in_ns = event.value_after(5, Timescale::new(1, TimescaleUnit::NanoSeconds));
    assert_eq!(in_fs, -4.5);
    assert_eq!(in_fs.to_bits(), in_100fs.to_bits());
    assert_eq!(in_fs.to_bits(), in_ns.to_bits());
    // at the change itself: the level, whatever the slope is
    let nan_slope = RealSlope {
        level: -0.0,
        slope: f64::NAN,
        age: 0,
    };
    assert_eq!(
        nan_slope
            .value_after(0, Timescale::new(1, TimescaleUnit::NanoSeconds))
            .to_bits(),
        (-0.0f64).to_bits()
    );
}

#[test]
fn has_slopes_is_the_encoding() {
    let f = fixture();
    let mut enc = Encoder::new(&f.hier);
    enc.time_change(0);
    enc.real_change(f.a, 1.0).unwrap();
    enc.real_change(f.b, 1.0).unwrap();
    enc.vcd_value_change(f.bit, b"1");
    enc.time_change(1);
    enc.real_change(f.a, 2.0).unwrap();
    // a slope of +0.0 is a level: it does not make the signal one with slopes
    enc.real_slope_change(f.a, 3.0, 0.0).unwrap();

    let (mut source, _) = enc.snapshot();
    let a = load(&mut source, &f.hier, f.a);
    assert!(!a.has_slopes());
    assert_eq!(
        format!("{:?}", a.data()),
        "SignalChangeData(Real, 24 data bytes)"
    );

    // one slope, and the signal is of the other form, with all its entries
    enc.time_change(2);
    enc.real_slope_change(f.a, 4.0, 1.0).unwrap();
    let (mut source, table) = enc.snapshot();
    let a = load(&mut source, &f.hier, f.a);
    assert!(a.has_slopes());
    assert_eq!(
        format!("{:?}", a.data()),
        "SignalChangeData(RealSlope, 96 data bytes)"
    );
    assert_eq!(
        events(&a, &table),
        vec![(0, lv(1.0)), (1, lv(2.0)), (1, lv(3.0)), (2, sl(4.0, 1.0))]
    );
    // the other signals are what they were
    assert!(!load(&mut source, &f.hier, f.b).has_slopes());
    assert!(!load(&mut source, &f.hier, f.bit).has_slopes());
    assert!(!load(&mut source, &f.hier, f.string).has_slopes());

    // the encoder goes on after a snapshot taken inside a wide block
    enc.time_change(3);
    enc.real_change(f.a, 5.0).unwrap();
    enc.time_change(4);
    enc.real_slope_change(f.a, 6.0, -1.0).unwrap();
    let (signal, changes) = finish_and_read(enc, &f, f.a);
    assert!(signal.has_slopes());
    assert_eq!(
        changes,
        vec![
            (0, lv(1.0)),
            (1, lv(2.0)),
            (1, lv(3.0)),
            (2, sl(4.0, 1.0)),
            (3, lv(5.0)),
            (4, sl(6.0, -1.0))
        ]
    );
}

#[test]
fn a_ramp_is_not_an_integer() {
    let ramp = SignalValueRef::RealSlope(RealSlope {
        level: 4.0,
        slope: 1.0,
        age: 0,
    });
    assert_eq!(u64::try_from(ramp), Err(()));
    assert_eq!(bool::try_from(ramp), Err(()));
    // the level alone is integral, and as a level it converts
    assert_eq!(u64::try_from(SignalValueRef::Real(4.0)), Ok(4));
    assert_eq!(f64::try_from(ramp), Ok(4.0));
    // also when it is read from a signal
    let f = fixture();
    let mut enc = Encoder::new(&f.hier);
    enc.time_change(0);
    enc.real_slope_change(f.a, 1.0, 0.0).unwrap();
    enc.time_change(1);
    enc.real_slope_change(f.a, 2.0, 8.0).unwrap();
    let (mut source, _) = enc.finish();
    let signal = load(&mut source, &f.hier, f.a);
    let values: Vec<_> = signal.iter_changes().map(|(_, v)| v).collect();
    assert_eq!(u64::try_from(values[0]), Ok(1));
    assert_eq!(u64::try_from(values[1]), Err(()));
    assert_eq!(bool::try_from(values[1]), Err(()));
    assert_eq!(f64::try_from(values[1]), Ok(2.0));
}

#[test]
fn slope_value_kinds() {
    let event = RealSlope {
        level: 1.5,
        slope: -2e6,
        age: 0,
    };
    let value = SignalValueRef::RealSlope(event);
    assert_eq!(value.to_string(), "1.5+-2000000/s");
    assert_eq!(String::from(value), "1.5+-2000000/s");
    assert_eq!(
        SignalValueRef::from(RealSlope {
            level: 0.0,
            slope: 0.25,
            age: 9
        })
        .to_string(),
        "0+0.25/s"
    );
    // not a bit vector
    assert_eq!(value.to_bit_string(), None);
    assert_eq!(value.width(), None);
    assert!(value.states().is_none());
    assert!(!value.is_event());
    // equal when all three fields are, like reals: a NaN is not equal to itself
    assert_eq!(value, SignalValueRef::RealSlope(event));
    assert_ne!(value, SignalValueRef::Real(1.5));
    assert_ne!(
        value,
        SignalValueRef::RealSlope(RealSlope { age: 1, ..event })
    );
    assert_ne!(
        value,
        SignalValueRef::RealSlope(RealSlope {
            slope: 2e6,
            ..event
        })
    );
    let nan = SignalValueRef::RealSlope(RealSlope {
        slope: f64::NAN,
        ..event
    });
    assert_ne!(nan, nan);
    // the owned value and back
    let owned = SignalValue::from(value);
    assert_eq!(SignalValueRef::from(&owned), value);
    let owned = SignalValue::from(event);
    assert_eq!(SignalValueRef::from(&owned), value);
}

#[test]
fn skipped_time_step_stores_nothing() {
    let f = fixture();
    let mut enc = Encoder::new(&f.hier);
    enc.time_change(10);
    enc.real_slope_change(f.a, 1.0, 1.0).unwrap();
    // time goes backwards: the encoder drops that step, as for VCD values
    enc.time_change(5);
    assert_eq!(enc.real_change(f.a, 2.0), Ok(()));
    assert_eq!(enc.real_slope_change(f.a, 3.0, 1.0), Ok(()));
    // no age is refused in a dropped step: nothing is stored anyway
    assert_eq!(enc.real_slope_change_aged(f.a, 3.0, 1.0, 7), Ok(()));
    assert_eq!(enc.real_slope_change_aged(f.a, 3.0, 1.0, 11), Ok(()));
    // but the other checks are made
    assert_eq!(
        enc.real_slope_change_aged(f.bit, 3.0, 1.0, 7),
        Err(EncodeError::WrongKind(f.bit, SignalEncoding::BitVector(1)))
    );
    assert!(matches!(
        enc.try_vcd_value_change(f.a, b"rxyz"),
        Err(EncodeError::Malformed(..))
    ));
    assert_eq!(enc.try_vcd_value_change(f.a, b"r4"), Ok(()));
    enc.time_change(20);
    enc.real_change(f.a, 5.0).unwrap();
    let (mut source, table) = enc.finish();
    assert_eq!(table, vec![10, 20]);
    assert_eq!(
        events(&load(&mut source, &f.hier, f.a), &table),
        vec![(10, sl(1.0, 1.0)), (20, lv(5.0))]
    );
}
