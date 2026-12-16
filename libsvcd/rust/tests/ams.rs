// SPDX-License-Identifier: GPL-3.0-or-later
//
// Real signals as events (a level, or a level and a slope) and exact time,
// read back from the stores of libsvcd's tests/ams_gen.c (tests/data/
// ams-<case>.svcd, made by libsvcd/tests/make-ams-fixtures.sh) and compared
// with what the C tool printed for them (tests/data/golden, a copy of
// libsvcd/tests/golden):
//
//   ramp    one segment; store unit fs, steps in ns
//   tri     a triangle and a sawtooth; store unit ps, segments in us; a
//           seal at a step without values
//   widths  narrow and wide forms, NaNs, -0.0, two records in one step
//   integ   5000 events that each start where the last one ended
//   burst   ns segments, then four of as, then ns again; an event (hold)
//           that lives through all of them
//   far     ten steps 1 zs apart, a second into the run: more than 64 bits
//           of zs
//   select  variables selected out and back on, also in the middle of a
//           ramp, and a continuation segment

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use svcd::{NAN_UNRECORDED, RealEvent, Record, Snapshot, StepKind, Store, Time, Update};
use wellen::{Hierarchy, LoadOptions, Signal, SignalRef, SignalValueRef, Timescale, TimescaleUnit};

const CASES: [&str; 7] = ["ramp", "tri", "widths", "integ", "burst", "far", "select"];

fn data() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/data")
}

fn fixture(case: &str) -> PathBuf {
    data().join(format!("ams-{case}.svcd"))
}

fn golden(name: &str) -> String {
    let p = data().join("golden").join(name);
    std::fs::read_to_string(&p).unwrap_or_else(|e| panic!("{}: {e}", p.display()))
}

/// C's `%.17g`, with one spelling for every NaN (as the tool prints it)
fn g17(bits: u64) -> String {
    let v = f64::from_bits(bits);
    if v.is_nan() {
        return "nan".into();
    }
    if v.is_infinite() {
        return if v > 0.0 { "inf".into() } else { "-inf".into() };
    }
    if v == 0.0 {
        return if v.is_sign_negative() {
            "-0".into()
        } else {
            "0".into()
        };
    }
    // 17 significant digits, correctly rounded, and the exponent after rounding
    let e = format!("{v:.16e}");
    let (mant, exp) = e.split_once('e').unwrap();
    let x: i32 = exp.parse().unwrap();
    let strip = |s: &str| -> String {
        if s.contains('.') {
            s.trim_end_matches('0').trim_end_matches('.').to_string()
        } else {
            s.to_string()
        }
    };
    if !(-4..17).contains(&x) {
        format!(
            "{}e{}{:02}",
            strip(mant),
            if x < 0 { '-' } else { '+' },
            x.abs()
        )
    } else {
        strip(&format!("{v:.*}", (16 - x) as usize))
    }
}

#[test]
fn g17_is_c_s() {
    for (bits, text) in [
        (0x3ff0000000000000u64, "1"),
        (0x3fb999999999999a, "0.10000000000000001"),
        (0x3fd3333333333334, "0.30000000000000004"),
        (0x4197d78400000000, "100000000"),
        (0x430c6bf526340000, "1000000000000000"),
        (0x430c6bf526340008, "1000000000000001"),
        (0x3dcb7cdfd9d7bdbc, "5.0000000000000008e-11"),
        (0x8000000000000000, "-0"),
        (0x7ff0000000000000, "inf"),
        (0xfff0000000000000, "-inf"),
        (0x7ff8000000abcdef, "nan"),
        (0xfff8000000000000, "nan"),
        (0x0000000000000001, "4.9406564584124654e-324"),
        (0x3f1a36e2eb1c432d, "0.0001"),
        (0x3f0a36e2eb1c432d, "5.0000000000000002e-05"),
        (0x4376345785d8a000, "1e+17"),
        (0x436c6bf526340000, "64000000000000000"),
        (0xc004000000000000, "-2.5"),
    ] {
        assert_eq!(g17(bits), text, "{bits:016x}");
    }
}

/// A token or a unit as `svcd export-events` writes it: bytes outside
/// 0x21..0x7e and the backslash as \ooo
fn escaped(bytes: &[u8]) -> String {
    let mut s = String::new();
    for &c in bytes {
        if !(0x21..=0x7e).contains(&c) || c == b'\\' {
            s.push_str(&format!("\\{:03o}", c));
        } else {
            s.push(c as char);
        }
    }
    s
}

/// A record with nothing borrowed, reals as bits (a NaN equals itself)
#[derive(Clone, Debug, PartialEq, Eq)]
enum Rec {
    Time(Time, StepKind),
    Value(u32, Vec<u8>),
    Real {
        handle: u32,
        var: u32,
        level: u64,
        slope: Option<u64>,
        recorded: bool,
        t_event: Time,
    },
}

impl Rec {
    fn of(r: Record<'_>) -> Rec {
        match r {
            Record::Time { t, kind } => Rec::Time(t, kind),
            Record::Value { handle, token } => Rec::Value(handle, token.to_vec()),
            Record::Real(ev) => Rec::Real {
                handle: ev.handle,
                var: ev.var,
                level: ev.level.to_bits(),
                slope: ev.slope.map(f64::to_bits),
                recorded: ev.recorded,
                t_event: ev.t_event,
            },
        }
    }
}

fn whole(store: &Store, want: Option<&[bool]>) -> Vec<Rec> {
    let mut out = Vec::new();
    store
        .replay_records(0, store.segments(), want, |r| out.push(Rec::of(r)))
        .unwrap();
    out
}

fn by_parts(store: &Store, want: Option<&[bool]>) -> Vec<Rec> {
    let mut out = Vec::new();
    for i in 0..store.segments() {
        store
            .replay_records(i, 1, want, |r| out.push(Rec::of(r)))
            .unwrap();
    }
    out
}

/// The text of `svcd export-events` (libsvcd README), from the crate's API
fn events_text(store: &Store, recs: &[Rec]) -> String {
    let mut s = String::from("svcd-events 1\n");
    match store.unit() {
        Some((mul, exp)) => s.push_str(&format!("unit {mul}e{exp}\n")),
        None => s.push_str("unit -\n"),
    }
    // (in these stores every real variable is an analog one)
    let analog: HashMap<u32, (u32, String)> = store
        .analog_vars()
        .unwrap()
        .into_iter()
        .map(|(var, aflags, unit)| (var, (aflags, unit)))
        .collect();
    let mut names = store.names().unwrap();
    names.sort_by_key(|n| n.2); // by handle; stable: aliases in header order
    for (path, var, handle) in &names {
        let (kind, aflags, unit) = match analog.get(var) {
            Some((aflags, unit)) => ("real", *aflags, unit.as_str()),
            None => ("other", 0, ""),
        };
        let unit = match unit {
            "" => "-".to_string(),
            "-" => "\\055".to_string(),
            u => escaped(u.as_bytes()),
        };
        s.push_str(&format!(
            "var {handle} {kind} {aflags} {unit} {}\n",
            escaped(path.as_bytes())
        ));
    }
    for r in recs {
        match r {
            Rec::Time(t, kind) => {
                let c = t.canonical();
                let k = match kind {
                    StepKind::First => 'F',
                    StepKind::Step => 'S',
                    StepKind::End => 'E',
                };
                s.push_str(&format!("T {} {} {k}\n", c.count, c.exp));
            }
            Rec::Value(h, tok) => s.push_str(&format!("V {h} {}\n", escaped(tok))),
            Rec::Real {
                handle, recorded, ..
            } if !recorded => s.push_str(&format!("U {handle}\n")),
            Rec::Real {
                handle,
                level,
                slope: Some(slope),
                t_event,
                ..
            } => s.push_str(&format!(
                "S {handle} {level:016x} {slope:016x} {} {} # {} {}\n",
                t_event.count,
                t_event.exp,
                g17(*level),
                g17(*slope)
            )),
            Rec::Real { handle, level, .. } => {
                s.push_str(&format!("L {handle} {level:016x} # {}\n", g17(*level)))
            }
        }
    }
    s
}

fn first_difference(a: &str, b: &str) -> String {
    for (i, (x, y)) in a.lines().zip(b.lines()).enumerate() {
        if x != y {
            return format!("line {}: {x:?} != {y:?}", i + 1);
        }
    }
    format!("{} lines != {} lines", a.lines().count(), b.lines().count())
}

#[test]
fn events_match_the_golden_export() {
    for case in CASES {
        let store = Store::open(fixture(case)).unwrap();
        assert_eq!(store.format(), 2, "{case}");
        assert_eq!(store.records().unwrap(), 2, "{case}");
        let text = events_text(&store, &whole(&store, None));
        let want = golden(&format!("ams-{case}.events"));
        assert!(text == want, "{case}: {}", first_difference(&text, &want));
        // every event's beginning is in canonical form, a level has none
        for r in whole(&store, None) {
            if let Rec::Real { slope, t_event, .. } = r {
                assert_eq!(t_event, t_event.canonical(), "{case}");
                if slope.is_none() {
                    assert_eq!(t_event, Time::ZERO, "{case}");
                }
            }
        }
    }
}

#[test]
fn segment_wise_replay_equals_whole() {
    for case in CASES {
        let store = Store::open(fixture(case)).unwrap();
        let n = store.segments();
        let all = whole(&store, None);
        assert!(!all.is_empty(), "{case}");
        assert_eq!(all, by_parts(&store, None), "{case}");
        // a range passes what its segments pass one by one
        for cut in 0..=n {
            let mut two = Vec::new();
            store
                .replay_records(0, cut, None, |r| two.push(Rec::of(r)))
                .unwrap();
            store
                .replay_records(cut, n - cut, None, |r| two.push(Rec::of(r)))
                .unwrap();
            assert_eq!(all, two, "{case}: cut at {cut}");
        }
        // time steps only: the same steps
        let steps = |v: &[Rec]| -> Vec<Rec> {
            v.iter()
                .filter(|r| matches!(r, Rec::Time(..)))
                .cloned()
                .collect()
        };
        assert_eq!(steps(&all), whole(&store, Some(&[])), "{case}");
        assert_eq!(steps(&all), by_parts(&store, Some(&[])), "{case}");
        // one handle: its records only
        let mut want = vec![false; 2];
        want[1] = true;
        let one: Vec<Rec> = all
            .iter()
            .filter(|r| match r {
                Rec::Time(..) => true,
                Rec::Value(h, _) | Rec::Real { handle: h, .. } => *h == 1,
            })
            .cloned()
            .collect();
        assert_eq!(one, whole(&store, Some(&want)), "{case}");
        assert_eq!(one, by_parts(&store, Some(&want)), "{case}");
        assert!(store.replay_records(n, 1, None, |_| {}).is_err(), "{case}");
    }
    // Stores written before format 2 (records r1): the same holds, times
    // have the exponent of the header's timescale and reals are levels
    for (name, exp) in [
        ("types.svcd", -15),
        ("types-seg.svcd", -15),
        ("select.svcd", -9),
    ] {
        let store = Store::open(data().join(name)).unwrap();
        assert_eq!((store.format(), store.records().unwrap()), (1, 1), "{name}");
        let all = whole(&store, None);
        assert_eq!(all, by_parts(&store, None), "{name}");
        let mut steps = 0;
        for r in &all {
            match r {
                Rec::Time(t, _) => {
                    assert_eq!(t.exp, exp, "{name}");
                    steps += 1;
                }
                Rec::Real { slope, t_event, .. } => {
                    assert_eq!((*slope, *t_event), (None, Time::ZERO), "{name}")
                }
                Rec::Value(..) => {}
            }
        }
        assert!(steps > 10, "{name}");
    }
}

/// "102ns", "1.5us", "4000001000124.75fs", "0s", "0": canonical
/// (libsvcd's svcd_time_parse_exact, for the times of the golden files)
fn parse_time(s: &str) -> Time {
    let digits_end = s
        .find(|c: char| !(c.is_ascii_digit() || c == '.'))
        .unwrap_or(s.len());
    let (num, unit) = s.split_at(digits_end);
    let exp = match unit.trim() {
        "s" | "" => 0,
        "ms" => -3,
        "us" => -6,
        "ns" => -9,
        "ps" => -12,
        "fs" => -15,
        "as" => -18,
        "zs" => -21,
        u => panic!("unit {u:?} in {s:?}"),
    };
    let (int, frac) = num.split_once('.').unwrap_or((num, ""));
    let count: u128 = format!("{int}{frac}").parse().unwrap();
    assert!(!unit.trim().is_empty() || count == 0, "{s:?} has no unit");
    Time::new(count, exp - frac.len() as i32).canonical()
}

#[test]
fn time_vectors() {
    use std::cmp::Ordering;
    let text = golden("time-vectors.txt");
    let (mut canon, mut cmp, mut units, mut parse) = (0, 0, 0, 0);
    for line in text.lines() {
        let w: Vec<&str> = line.split_whitespace().collect();
        let num = |i: usize| -> u128 { w[i].parse().unwrap() };
        let exp = |i: usize| -> i32 { w[i].parse().unwrap() };
        match w.first().copied() {
            Some("canon") => {
                assert_eq!(w[3], "=", "{line}");
                let t = Time::new(num(1), exp(2));
                let c = Time::new(num(4), exp(5));
                assert_eq!(t.canonical(), c, "{line}");
                assert_eq!(c.canonical(), c, "{line}");
                assert_eq!(t.cmp_exact(&c), Ordering::Equal, "{line}");
                canon += 1;
            }
            Some("cmp") => {
                assert_eq!(w[5], "=", "{line}");
                let a = Time::new(num(1), exp(2));
                let b = Time::new(num(3), exp(4));
                let want = match exp(6) {
                    -1 => Ordering::Less,
                    0 => Ordering::Equal,
                    1 => Ordering::Greater,
                    x => panic!("{x} in {line}"),
                };
                assert_eq!(a.cmp_exact(&b), want, "{line}");
                assert_eq!(b.cmp_exact(&a), want.reverse(), "{line}");
                assert_eq!(
                    a.canonical().cmp_exact(&b.canonical()),
                    want,
                    "{line}, canonical"
                );
                assert_eq!(a.canonical() == b.canonical(), want == Ordering::Equal);
                cmp += 1;
            }
            Some("units") => {
                assert_eq!(w[5], "=", "{line}");
                let t = Time::new(num(1), exp(2));
                let (mul, unit_exp) = (num(3) as u32, exp(4));
                let exact = match w[7] {
                    "exact" => true,
                    "floor" => false,
                    x => panic!("{x} in {line}"),
                };
                assert_eq!(t.to_units(mul, unit_exp), (num(6) as u64, exact), "{line}");
                // and through the ticks of the unit's exponent
                let (ticks, whole) = t.in_exp(unit_exp).unwrap();
                assert_eq!(ticks / u128::from(mul), num(6), "{line}");
                assert_eq!(whole && ticks % u128::from(mul) == 0, exact, "{line}");
                if exact {
                    assert_eq!(
                        Time::from_units(num(6) as u64, mul, unit_exp),
                        t.canonical(),
                        "{line}"
                    );
                }
                units += 1;
            }
            // (the C library's parser and formatter; the line checks the
            // parser of this file, which reads the golden files' times)
            Some("parse") => {
                assert_eq!(parse_time(w[1]), Time::new(num(3), exp(4)), "{line}");
                parse += 1;
            }
            Some("format") => {
                assert_eq!(parse_time(w[4]), Time::new(num(1), exp(2)), "{line}");
            }
            _ => assert!(line.is_empty() || line.starts_with('#'), "{line}"),
        }
    }
    assert_eq!((canon, cmp, units, parse), (4, 3, 5, 4));
}

/// Lines `level_bits slope_bits has_slope n exp value_bits` (section 4 of
/// the format's specification): the value `n` ticks of `10^exp` s after an
/// event began
fn eval_vectors(name: &str) -> usize {
    let text = golden(name);
    let mut count = 0;
    for line in text.lines() {
        let w: Vec<&str> = line.split_whitespace().collect();
        if w.is_empty() || w[0].starts_with('#') {
            continue;
        }
        assert_eq!(w.len(), 6, "{name}: {line}");
        let bits = |i: usize| u64::from_str_radix(w[i], 16).unwrap();
        let (level, slope, value) = (bits(0), bits(1), bits(5));
        let has_slope = w[2] == "1";
        let n: u128 = w[3].parse().unwrap();
        let exp: i32 = w[4].parse().unwrap();
        let event = |t_event: Time| RealEvent {
            handle: 1,
            var: 0,
            slope: has_slope.then_some(f64::from_bits(slope)),
            level: f64::from_bits(level),
            recorded: true,
            t_event,
        };
        let check = |began: Time, at: Time, how: &str| {
            let got = event(began).value_at(at).to_bits();
            assert_eq!(got, value, "{name}: {line} ({how}): {got:016x}");
        };
        // from time zero, in the vector's unit
        check(Time::ZERO, Time::new(n, exp), "from 0");
        // the same instants in other forms: canonical, in zs
        check(Time::ZERO, Time::new(n, exp).canonical(), "canonical");
        if let Some(zs) = 10u128
            .checked_pow((exp + 21) as u32)
            .and_then(|p| n.checked_mul(p))
        {
            check(Time::new(0, -21), Time::new(zs, -21), "in zs");
        }
        // an event that began 3 s into the run, given in seconds, and one
        // that began 7 ticks of the vector's unit in
        let three = 3 * 10u128.pow(exp.unsigned_abs());
        check(Time::new(3, 0), Time::new(three + n, exp), "from 3 s");
        check(Time::new(7, exp), Time::new(7 + n, exp), "from 7 ticks");
        // (wellen's own entry, which the viewer uses)
        let direct = wellen::analog::eval(
            f64::from_bits(level),
            has_slope.then_some(f64::from_bits(slope)),
            n,
            exp,
        );
        assert_eq!(direct.to_bits(), value, "{name}: {line} (wellen)");
        // before the event began, and at that time: the level
        let e = event(Time::new(5, 0));
        assert_eq!(e.value_at(Time::new(4, 0)).to_bits(), level, "{line}");
        assert_eq!(e.value_at(Time::new(5000, -3)).to_bits(), level, "{line}");
        count += 1;
    }
    count
}

#[test]
fn eval_vectors_of_the_format() {
    assert_eq!(eval_vectors("eval-vectors.txt"), 11);
}

#[test]
fn eval_vectors_extra() {
    // (these tell the rule from a fused multiply-add, a missing sticky
    // bit, a tick count that is not brought to canonical form)
    assert_eq!(eval_vectors("eval-vectors-extra.txt"), 166);
}

#[test]
fn reals_at_starts_from_the_keyframe() {
    for case in CASES {
        let store = Store::open(fixture(case)).unwrap();
        let path_of: HashMap<u32, String> = store
            .names()
            .unwrap()
            .into_iter()
            .map(|(path, _, handle)| (handle, path))
            .collect();
        let line = |ev: &RealEvent, t: Time| -> String {
            let v = ev.value_at(t).to_bits();
            let path = &path_of[&ev.handle];
            match ev.slope {
                _ if !ev.recorded => format!("{path} {NAN_UNRECORDED:016x} nan U"),
                None => format!("{path} {v:016x} {} L", g17(v)),
                Some(_) => format!(
                    "{path} {v:016x} {} S {} {}",
                    g17(v),
                    ev.t_event.count,
                    ev.t_event.exp
                ),
            }
        };
        // The state of every real at each step, by a replay from the start
        let all = whole(&store, None);
        let from_start = |t: Time| -> Vec<RealEvent> {
            let mut state: Vec<RealEvent> = Vec::new();
            let mut live = true;
            for r in &all {
                match r {
                    Rec::Time(step, _) => live = step.cmp_exact(&t).is_le(),
                    Rec::Real {
                        handle,
                        var,
                        level,
                        slope,
                        recorded,
                        t_event,
                    } if live => {
                        let ev = RealEvent {
                            handle: *handle,
                            var: *var,
                            slope: slope.map(f64::from_bits),
                            level: f64::from_bits(*level),
                            recorded: *recorded,
                            t_event: *t_event,
                        };
                        match state.iter_mut().find(|e| e.handle == *handle) {
                            Some(e) => *e = ev,
                            None => state.push(ev),
                        }
                    }
                    _ => {}
                }
            }
            state.sort_by_key(|e| e.handle);
            state
        };

        let text = golden(&format!("ams-{case}.eval"));
        let mut blocks: Vec<(Time, Vec<&str>)> = Vec::new();
        for l in text.lines() {
            match l.strip_prefix("@ ") {
                Some(t) => blocks.push((parse_time(t), Vec::new())),
                None => blocks.last_mut().unwrap().1.push(l),
            }
        }
        assert!(blocks.len() >= 3, "{case}");
        for (t, want) in &blocks {
            let evs = store.reals_at(*t, None).unwrap();
            let got: Vec<String> = evs.iter().map(|e| line(e, *t)).collect();
            assert_eq!(&got, want, "{case} at {t:?}");
            assert!(evs.windows(2).all(|w| w[0].handle < w[1].handle));
            // the same lines from a replay of the whole store
            let got: Vec<String> = from_start(*t).iter().map(|e| line(e, *t)).collect();
            assert_eq!(&got, want, "{case} at {t:?}, from the start");
            // the time in another form, and one handle only
            let zs = Time::new(t.in_exp(-21).unwrap().0, -21);
            let again = store.reals_at(zs, None).unwrap();
            assert_eq!(format!("{evs:?}"), format!("{again:?}"), "{case} at {t:?}");
            let first = evs[0].handle;
            let mut want1 = vec![false; first as usize + 1];
            want1[first as usize] = true;
            let one = store.reals_at(*t, Some(&want1)).unwrap();
            assert_eq!(format!("{one:?}"), format!("{:?}", &evs[..1]), "{case}");
        }
    }

    // An event that began in the first segment, read from the keyframe
    // before the last one: the time it began comes with it
    let store = Store::open(fixture("burst")).unwrap();
    let t = Time::new(6, -3);
    let evs = store.reals_at(t, None).unwrap();
    let hold = evs.iter().find(|e| e.handle == 3).unwrap();
    assert_eq!(hold.t_event, Time::ZERO);
    assert_eq!((hold.level, hold.slope), (1.0, Some(0.5)));
    assert_eq!(hold.value_at(t).to_bits(), 0x3ff00c49ba5e353f);

    // before the first step of far (1 s): nothing; beyond the end: the last
    let far = Store::open(fixture("far")).unwrap();
    assert!(far.reals_at(Time::new(999, -3), None).unwrap().is_empty());
    assert_eq!(far.reals_at(Time::new(1, 6), None).unwrap().len(), 1);
    // times no store can hold are refused, not passed on
    assert!(far.reals_at(Time::new(1, 30), None).is_err());
    assert!(far.reals_at(Time::new(1, -22), None).is_err());
    assert_eq!(far.reals_at(Time::new(10, -22), None).unwrap().len(), 0);
    // records r1 have no keyframes of events
    let v1 = Store::open(data().join("types.svcd")).unwrap();
    let e = v1.reals_at(Time::ZERO, None).unwrap_err();
    assert_eq!(e.0, "reals_at: this store has r1 records");
}

struct Loaded {
    h: Arc<Hierarchy>,
    snap: Snapshot,
    /// handle -> (dotted path, signal)
    signals: HashMap<u32, (String, SignalRef)>,
}

fn load(dir: &Path) -> Loaded {
    let opts = LoadOptions::default();
    let h = Arc::new(svcd::read_header(dir, &opts).unwrap().hierarchy);
    let snap = Snapshot::open(dir, h.clone()).unwrap();
    let store = Store::open(dir).unwrap();
    let is_ams = store.records().unwrap() == 2;
    let mut signals = HashMap::new();
    for (path, _, handle) in store.names().unwrap() {
        // (wellen keeps a vector's range apart from its name)
        let bare = match path.rfind('[') {
            Some(i) if path.ends_with(']') => &path[..i],
            _ => &path[..],
        };
        let var = h.all_vars().find(|&r| {
            let name = h[r].full_name(&h);
            name == path || name == bare
        });
        match var {
            Some(var) => {
                signals.insert(handle, (path, h[var].signal_ref()));
            }
            // (the analog stores have plain names; nvc's own, in the
            // stores from before format 2, wellen may spell otherwise)
            None => assert!(!is_ams, "no {path} in the hierarchy"),
        }
    }
    Loaded { h, snap, signals }
}

impl Loaded {
    fn signal(&self, name: &str) -> SignalRef {
        self.signals
            .values()
            .find(|(path, _)| path == name)
            .unwrap_or_else(|| panic!("no {name}"))
            .1
    }

    fn all(&self) -> Vec<SignalRef> {
        let mut ids: Vec<SignalRef> = self.signals.values().map(|s| s.1).collect();
        ids.sort();
        ids.dedup();
        ids
    }
}

/// An entry of a real signal in wellen, as bits
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Entry {
    Level(u64),
    Slope { level: u64, slope: u64, age: u64 },
}

/// (view tick, entry) of every change of a real signal
fn entries(sig: &Signal, table: &[u64]) -> Vec<(u64, Entry)> {
    sig.iter_changes()
        .map(|(idx, v)| {
            let e = match v {
                SignalValueRef::Real(r) => Entry::Level(r.to_bits()),
                SignalValueRef::RealSlope(s) => Entry::Slope {
                    level: s.level.to_bits(),
                    slope: s.slope.to_bits(),
                    age: s.age,
                },
                other => panic!("a real signal with {other:?}"),
            };
            (table[idx as usize], e)
        })
        .collect()
}

fn increasing(table: &[u64]) -> bool {
    table.windows(2).all(|w| w[0] < w[1])
}

#[test]
fn view_unit_is_the_finest_unit() {
    let l = load(&fixture("burst"));
    let snap = &l.snap;
    assert_eq!(snap.view_exp(), Some(-18));
    assert!(snap.view_exact());
    assert_eq!(
        snap.view_timescale(),
        Some(Timescale::new(1, TimescaleUnit::AttoSeconds))
    );
    let table = snap.time_table();
    assert_eq!(table.len(), 2007);
    assert!(increasing(&table));
    assert_eq!(table[0], 0);
    assert_eq!(table[4], 4_000_000_000_000_000); // 4 ms
    assert_eq!(table[5], 4_000_001_000_000_000); // 4 ms + 1 ns
    assert_eq!(table[6], 4_000_001_000_000_250); // 250 as later
    assert_eq!(table[2006], 6_000_000_000_000_000);
    assert_eq!(snap.reached(), Some(6_000_000)); // ns: the store unit
    assert_eq!(snap.reached_view(), Some(6_000_000_000_000_000));
    assert_eq!(snap.to_view(Time::new(6, -3)), 6_000_000_000_000_000);
    assert_eq!(snap.to_view(Time::new(1999, -21)), 1); // rounded down
    assert_eq!(snap.extent(), (6, None));

    // the store unit when it is the finer one: ramp ticks in ns
    let l = load(&fixture("ramp"));
    assert_eq!(l.snap.view_exp(), Some(-15));
    assert!(l.snap.view_exact());
    assert_eq!(
        l.snap.view_timescale(),
        Some(Timescale::new(1, TimescaleUnit::FemtoSeconds))
    );
    assert_eq!(l.snap.time_table().len(), 101);
    assert_eq!(l.snap.time_table()[100], 1_000_000_000); // 1 us in fs
    assert_eq!(l.snap.reached(), Some(1_000_000_000));
    assert_eq!(l.snap.reached_view(), Some(1_000_000_000));
    assert_eq!(
        l.snap.unit_of_signal(l.signal("top.ramp")).as_deref(),
        Some("V")
    );

    let l = load(&fixture("tri"));
    assert_eq!(l.snap.view_exp(), Some(-12));
    assert!(l.snap.view_exact());
    assert_eq!(
        l.snap.view_timescale(),
        Some(Timescale::new(1, TimescaleUnit::PicoSeconds))
    );
    // 41 steps and the end at 50 us (the step at 14500 ns had no values:
    // it is not a step for readers)
    let table = l.snap.time_table();
    assert_eq!(table.len(), 42);
    assert_eq!(table[41], 50_000_000);
    assert!(!table.contains(&14_500_000));
    assert_eq!(
        l.snap.unit_of_signal(l.signal("top.tri")).as_deref(),
        Some("V")
    );
    assert_eq!(l.snap.unit_of_signal(l.signal("top.saw")), None);
    assert_eq!(l.snap.unit_of_signal(l.signal("top.gate")), None);

    // every case: the table is the steps of a whole replay, in view ticks
    for case in CASES {
        let l = load(&fixture(case));
        let store = Store::open(fixture(case)).unwrap();
        let mut steps: Vec<u64> = Vec::new();
        for r in whole(&store, Some(&[])) {
            if let Rec::Time(t, _) = r {
                let v = l.snap.to_view(t);
                if steps.last() != Some(&v) {
                    steps.push(v);
                }
                if l.snap.view_exact() {
                    let e = l.snap.view_exp().unwrap();
                    assert_eq!(t.in_exp(e), Some((u128::from(v), true)), "{case}");
                }
            }
        }
        assert_eq!(l.snap.time_table(), steps, "{case}");
        assert!(increasing(&steps), "{case}");
        assert!(matches!(l.snap.update().unwrap(), Update::Same), "{case}");
        // the last step is not after the time reached
        let reached = l.snap.reached_view().unwrap();
        assert!(*steps.last().unwrap() <= reached, "{case}");
        assert!(reached < 1 << 63, "{case}");
    }

    // A store written before format 2: no view unit, the header's holds
    let v1 = data().join("types.svcd");
    let l = load(&v1);
    assert_eq!(l.snap.view_exp(), None);
    assert_eq!(l.snap.view_timescale(), None);
    assert!(l.snap.view_exact());
    assert_eq!(l.snap.reached_view(), l.snap.reached());
    assert_eq!(l.snap.reached(), Some(200_000_000));
    assert_eq!(l.snap.to_view(Time::new(5, -9)), 5_000_000); // fs, its timescale
    assert_eq!(
        l.h.timescale(),
        Some(Timescale::new(1, TimescaleUnit::FemtoSeconds))
    );
}

#[test]
fn view_coarsens_when_the_run_does_not_fit() {
    let l = load(&fixture("far"));
    let snap = &l.snap;
    // 10^21 zs is more than 63 bits: as is the finest unit that holds it
    assert_eq!(snap.view_exp(), Some(-18));
    assert!(!snap.view_exact());
    assert_eq!(
        snap.view_timescale(),
        Some(Timescale::new(1, TimescaleUnit::AttoSeconds))
    );
    assert_eq!(snap.time_table(), vec![1_000_000_000_000_000_000]);
    assert_eq!(snap.reached(), Some(1_000_000_000));
    assert_eq!(snap.reached_view(), Some(1_000_000_000_000_000_000));

    // The ten events share the tick, in order; the last one holds from it
    let v = l.signal("top.v");
    let sigs = snap.load_signals(&[v]).unwrap();
    let got = entries(&sigs[0], &snap.time_table());
    let one = 1.0f64.to_bits();
    let slope = 1e15f64.to_bits();
    assert_eq!(got.len(), 10);
    for (t, e) in &got {
        assert_eq!(*t, 1_000_000_000_000_000_000);
        assert_eq!(
            *e,
            Entry::Slope {
                level: one,
                slope,
                age: 0
            }
        );
    }
    // (the store itself is exact: the events differ in when they began)
    let store = Store::open(fixture("far")).unwrap();
    let began: Vec<Time> = whole(&store, None)
        .iter()
        .filter_map(|r| match r {
            Rec::Real { t_event, .. } => Some(*t_event),
            _ => None,
        })
        .collect();
    assert_eq!(began.len(), 10);
    assert_eq!(began[0], Time::new(1, 0));
    assert_eq!(began[9], Time::new(1_000_000_000_000_000_000_009, -21));
}

/// What the records of a whole replay say each real signal's entries are
fn expected_entries(snap: &Snapshot, recs: &[Rec]) -> HashMap<u32, Vec<(u64, Entry)>> {
    let mut out: HashMap<u32, Vec<(u64, Entry)>> = HashMap::new();
    let mut now = 0u64;
    for r in recs {
        match r {
            Rec::Time(t, _) => now = snap.to_view(*t),
            Rec::Real {
                handle,
                level,
                slope,
                recorded,
                t_event,
                ..
            } => {
                let e = match slope {
                    _ if !recorded => Entry::Level(NAN_UNRECORDED),
                    None => Entry::Level(*level),
                    Some(s) => Entry::Slope {
                        level: *level,
                        slope: *s,
                        age: now - snap.to_view(*t_event),
                    },
                };
                out.entry(*handle).or_default().push((now, e));
            }
            Rec::Value(..) => {}
        }
    }
    out
}

#[test]
fn signals_carry_exact_events() {
    for case in CASES {
        let l = load(&fixture(case));
        let snap = &l.snap;
        let store = Store::open(fixture(case)).unwrap();
        let recs = whole(&store, None);
        let want = expected_entries(snap, &recs);
        assert!(!want.is_empty(), "{case}");
        let table = snap.time_table();
        let ids = l.all();
        let together = snap.load_signals(&ids).unwrap();
        assert_eq!(together.len(), ids.len(), "{case}");
        let (mut source, body_table) = svcd::read_body(fixture(case), &l.h, None).unwrap();
        assert_eq!(body_table, table, "{case}: read_body's time table");
        let body = source.load_signals(&ids, &l.h, false);

        for (handle, want) in &want {
            let (path, id) = &l.signals[handle];
            let sig = together.iter().find(|s| s.signal_ref() == *id).unwrap();
            let got = entries(sig, &table);
            assert_eq!(&got, want, "{case} {path}");
            // the same asked for alone, and from read_body
            let alone = snap.load_signals(&[*id]).unwrap();
            assert_eq!(alone.len(), 1);
            assert_eq!(entries(&alone[0], &table), got, "{case} {path}, alone");
            let whole = body.iter().find(|s| s.signal_ref() == *id).unwrap();
            assert_eq!(entries(whole, &table), got, "{case} {path}, read_body");
            // a signal has slopes iff an entry has one
            let sloped = got.iter().any(|e| matches!(e.1, Entry::Slope { .. }));
            assert_eq!(sig.has_slopes(), sloped, "{case} {path}");
        }
        // signals that are not real are what they were: tokens
        for (handle, (path, id)) in &l.signals {
            if want.contains_key(handle) {
                continue;
            }
            let sig = together.iter().find(|s| s.signal_ref() == *id).unwrap();
            let got: Vec<(u64, String)> = sig
                .iter_changes()
                .map(|(idx, v)| (table[idx as usize], v.to_bit_string().unwrap()))
                .collect();
            let mut now = 0;
            let mut tokens: Vec<(u64, String)> = Vec::new();
            for r in &recs {
                match r {
                    Rec::Time(t, _) => now = snap.to_view(*t),
                    Rec::Value(h, tok) if h == handle => {
                        let bits = String::from_utf8(tok.clone()).unwrap();
                        tokens.push((now, bits.trim_start_matches('b').to_string()));
                    }
                    _ => {}
                }
            }
            assert!(!tokens.is_empty(), "{case} {path}");
            assert_eq!(got, tokens, "{case} {path}");
        }

        if !snap.view_exact() {
            assert_eq!(case, "far");
            continue;
        }
        // In an exact view the viewer's arithmetic on (level, slope, age)
        // and ticks gives the bits the store's events give with exact
        // times: at the next step after each event, and at the next event
        let ts = snap.view_timescale().unwrap();
        let exp = snap.view_exp().unwrap();
        let mut checked = 0;
        for (handle, want) in &want {
            let events: Vec<RealEvent> = recs
                .iter()
                .filter_map(|r| match r {
                    Rec::Real {
                        handle: h,
                        var,
                        level,
                        slope,
                        recorded,
                        t_event,
                    } if h == handle => Some(RealEvent {
                        handle: *h,
                        var: *var,
                        slope: slope.map(f64::from_bits),
                        level: f64::from_bits(*level),
                        recorded: *recorded,
                        t_event: *t_event,
                    }),
                    _ => None,
                })
                .collect();
            assert_eq!(events.len(), want.len());
            let (path, id) = &l.signals[handle];
            let sig = together.iter().find(|s| s.signal_ref() == *id).unwrap();
            let changes: Vec<_> = sig.iter_changes().collect();
            for (k, (idx, v)) in changes.iter().enumerate() {
                let SignalValueRef::RealSlope(rs) = v else {
                    continue;
                };
                let at = table[*idx as usize];
                let mut later: Vec<u64> = Vec::new();
                later.extend(table.get(*idx as usize + 1));
                later.extend(changes.get(k + 1).map(|c| table[c.0 as usize]));
                for t in later {
                    let viewer = rs.value_after(t - at, ts).to_bits();
                    let store = events[k].value_at(Time::new(u128::from(t), exp)).to_bits();
                    assert_eq!(
                        viewer, store,
                        "{case} {path}: the event at {at} read at {t}"
                    );
                    checked += 1;
                }
            }
        }
        assert!(checked > 0, "{case}");
    }

    // select: a is selected back on at 130 ns in the middle of the ramp
    // that began at 120 ns: the same event, 10 ticks (of 1 ns) old
    let l = load(&fixture("select"));
    assert_eq!(l.snap.view_exp(), Some(-9));
    let a = l.snap.load_signals(&[l.signal("top.a")]).unwrap();
    let got = entries(&a[0], &l.snap.time_table());
    let at130: Vec<_> = got.iter().filter(|e| e.0 == 130).collect();
    assert_eq!(
        at130,
        vec![&(
            130,
            Entry::Slope {
                level: 12.0f64.to_bits(),
                slope: 1e8f64.to_bits(),
                age: 10
            }
        )]
    );
    // every other slope of these stores starts at its step
    for case in CASES {
        let l = load(&fixture(case));
        let table = l.snap.time_table();
        for s in l.snap.load_signals(&l.all()).unwrap() {
            if !s.has_slopes() {
                continue;
            }
            for (t, e) in entries(&s, &table) {
                if let Entry::Slope { age, .. } = e {
                    assert!(age == 0 || (case == "select" && t == 130), "{case} at {t}");
                }
            }
        }
    }
}

#[test]
fn plain_levels_are_plain_reals() {
    let l = load(&fixture("widths"));
    let table = l.snap.time_table();
    assert_eq!(table, (0..16).collect::<Vec<u64>>());
    let sigs = l.snap.load_signals(&[l.signal("top.f64")]).unwrap();
    let sig = &sigs[0];
    assert!(!sig.has_slopes());
    let got = entries(sig, &table);
    let want: Vec<(u64, Entry)> = (0..16u64)
        .map(|k| (k, Entry::Level((0.1 * k as f64).to_bits())))
        .collect();
    assert_eq!(got, want);
    // (not what 16 digits of text give back: 0.1 * 3 is not 0.3)
    let text16 = |bits: u64| -> u64 {
        let v = f64::from_bits(bits);
        format!("{v:.15e}").parse::<f64>().unwrap().to_bits()
    };
    assert!(want.iter().any(|(_, e)| match e {
        Entry::Level(b) => text16(*b) != *b,
        _ => false,
    }));
    assert_eq!(got[3].1, Entry::Level(0x3fd3333333333334));

    // f32 and the low-precision lp: levels too, the stored binary32 widened
    for (name, f) in [
        ("top.f32", (|k| 0.5 * k as f64) as fn(u64) -> f64),
        ("top.lp", |k| f64::from((0.1 * k as f64) as f32)),
    ] {
        let sigs = l.snap.load_signals(&[l.signal(name)]).unwrap();
        assert!(!sigs[0].has_slopes(), "{name}");
        let got = entries(&sigs[0], &table);
        for (t, e) in &got {
            // (f32 at 8 ns: two records in the step, the last one wins)
            assert_eq!(*e, Entry::Level(f(*t).to_bits()), "{name} at {t}");
        }
        assert_eq!(got.len(), 16, "{name}");
    }
    // mix has a slope in every event; at 8 ns the step's last record
    let sigs = l.snap.load_signals(&[l.signal("top.mix")]).unwrap();
    assert!(sigs[0].has_slopes());
    let got = entries(&sigs[0], &table);
    assert_eq!(got.len(), 16);
    assert_eq!(
        got[8],
        (
            8,
            Entry::Slope {
                level: 4.0f64.to_bits(),
                slope: 0.1f64.to_bits(),
                age: 0
            }
        )
    );
    // lps: a slope that narrows to +0.0 is a level
    let sigs = l.snap.load_signals(&[l.signal("top.lps")]).unwrap();
    let got = entries(&sigs[0], &table);
    assert_eq!(got[0], (0, Entry::Level(1.0f64.to_bits())));
    assert_eq!(
        got[1],
        (
            1,
            Entry::Slope {
                level: 2.0f64.to_bits(),
                slope: f64::from(0.1f32).to_bits(),
                age: 0
            }
        )
    );

    // A store written before format 2: its real is the record's double,
    // as levels
    let v1 = data().join("types.svcd");
    let l = load(&v1);
    let store = Store::open(&v1).unwrap();
    let recs = whole(&store, None);
    let want = expected_entries(&l.snap, &recs);
    assert_eq!(want.len(), 1, "types.svcd has one real");
    let table = l.snap.time_table();
    for (handle, want) in &want {
        let sigs = l.snap.load_signals(&[l.signals[handle].1]).unwrap();
        assert!(!sigs[0].has_slopes());
        assert_eq!(&entries(&sigs[0], &table), want);
        assert!(want.len() > 3);
        assert!(want.iter().all(|e| matches!(e.1, Entry::Level(_))));
    }
}

#[test]
fn unrecorded_is_not_a_recorded_nan() {
    let l = load(&fixture("select"));
    let table = l.snap.time_table();
    assert_eq!(table, (0..20).map(|k| 10 * k).collect::<Vec<u64>>());
    // (ns) not recorded from the step after the one it was selected out in
    // until it is selected back on
    let spans: [(&str, &[(u64, u64)]); 3] = [
        ("top.a", &[(70, 130)]),
        ("top.b", &[(70, 130), (160, 170)]),
        ("top.c", &[(70, 130)]),
    ];
    for (name, spans) in spans {
        let sigs = l.snap.load_signals(&[l.signal(name)]).unwrap();
        let got = entries(&sigs[0], &table);
        // the value in force at each step
        for &t in &table {
            let in_force = got.iter().rev().find(|e| e.0 <= t).unwrap().1;
            let off = spans.iter().any(|&(from, to)| (from..to).contains(&t));
            assert_eq!(
                in_force == Entry::Level(NAN_UNRECORDED),
                off,
                "{name} at {t}: {in_force:?}"
            );
        }
        let n = got
            .iter()
            .filter(|e| e.1 == Entry::Level(NAN_UNRECORDED))
            .count();
        assert_eq!(n, spans.len(), "{name}");
    }
    // c was selected out and back on within one step (30, 40): never off
    // there, and its level is given once
    let c = l.snap.load_signals(&[l.signal("top.c")]).unwrap();
    assert_eq!(
        entries(&c[0], &table),
        vec![
            (0, Entry::Level(2.5f64.to_bits())),
            (70, Entry::Level(NAN_UNRECORDED)),
            (130, Entry::Level(2.5f64.to_bits())),
        ]
    );

    // widths records NaNs: they are values, with their payload
    let l = load(&fixture("widths"));
    let table = l.snap.time_table();
    for s in l.snap.load_signals(&l.all()).unwrap() {
        for (t, e) in entries(&s, &table) {
            let bits = match e {
                Entry::Level(b) => vec![b],
                Entry::Slope { level, slope, .. } => vec![level, slope],
            };
            assert!(!bits.contains(&NAN_UNRECORDED), "at {t}");
        }
    }
    let special = l.snap.load_signals(&[l.signal("top.special")]).unwrap();
    let got = entries(&special[0], &table);
    assert_eq!(got[0], (0, Entry::Level(0x7ff8000000abcdef)));
    assert_eq!(got[1], (1, Entry::Level(f64::INFINITY.to_bits())));
    assert_eq!(got[2], (2, Entry::Level((-0.0f64).to_bits())));
    assert_eq!(
        got[3],
        (
            3,
            Entry::Slope {
                level: 1.0f64.to_bits(),
                slope: (-0.0f64).to_bits(),
                age: 0
            }
        )
    );
    assert_eq!(
        got[4],
        (
            4,
            Entry::Slope {
                level: 1.0f64.to_bits(),
                slope: 0x7ff80000deadbeef,
                age: 0
            }
        )
    );
    assert_eq!(got[5], (5, Entry::Level(1)));
    assert_eq!(got[6], (6, Entry::Level(1.0f64.to_bits())));
    assert_eq!(got.len(), 7);
    // and the event API says which is which
    let store = Store::open(fixture("select")).unwrap();
    let unrecorded = whole(&store, None)
        .iter()
        .filter(|r| matches!(r, Rec::Real { recorded: false, level, slope: None, .. } if *level == NAN_UNRECORDED))
        .count();
    assert_eq!(unrecorded, 4);
}

/// A copy of the first `nsegs` segments of a fixture
fn copy_segments(from: &Path, to: &Path, nsegs: usize) {
    std::fs::create_dir_all(to).unwrap();
    if !to.join("schema").exists() {
        std::fs::copy(from.join("schema"), to.join("schema")).unwrap();
    }
    let manifest = std::fs::read_to_string(from.join("manifest")).unwrap();
    let mut cut = String::new();
    for (i, line) in manifest.lines().take(nsegs).enumerate() {
        let name = format!("{i:06}.seg");
        assert!(line.starts_with(&name), "{line}");
        if !to.join(&name).exists() {
            std::fs::copy(from.join(&name), to.join(&name)).unwrap();
        }
        cut.push_str(line);
        cut.push('\n');
    }
    std::fs::write(to.join("manifest"), cut).unwrap();
}

#[test]
fn update_follows_growth_and_a_unit_change() {
    let from = fixture("burst");
    let d = tempfile::tempdir().unwrap();
    let dir = d.path().join("burst.svcd");
    copy_segments(&from, &dir, 1);
    assert!(svcd::is_store(&dir));
    let opts = LoadOptions::default();
    let h = Arc::new(svcd::read_header(&dir, &opts).unwrap().hierarchy);
    let ids: Vec<SignalRef> = {
        let mut v: Vec<_> = h.all_vars().map(|r| h[r].signal_ref()).collect();
        v.sort();
        v.dedup();
        v
    };

    let mut snap = Snapshot::open(&dir, h.clone()).unwrap();
    // the first segment ticks in ns, the store unit
    assert_eq!(snap.extent(), (1, None));
    assert_eq!(snap.view_exp(), Some(-9));
    assert!(snap.view_exact());
    assert_eq!(
        snap.time_table(),
        vec![0, 1_000_000, 2_000_000, 3_000_000, 4_000_000]
    );
    assert_eq!(snap.reached(), Some(4_000_000));
    assert_eq!(snap.reached_view(), Some(4_000_000));
    assert!(matches!(snap.update().unwrap(), Update::Same));
    let first_signals = snap.load_signals(&ids).unwrap();

    let mut exps = vec![snap.view_exp().unwrap()];
    for n in 2..=6 {
        copy_segments(&from, &dir, n);
        let Update::Grew(next) = snap.update().unwrap() else {
            panic!("{n} segments: not grown");
        };
        assert_eq!(next.extent(), (n, None));
        // the older table, in the newer unit, is how the newer one starts
        let (old, new) = (snap.view_exp().unwrap(), next.view_exp().unwrap());
        assert!(new <= old);
        let scale = 10u64.pow((old - new) as u32);
        let older: Vec<u64> = snap.time_table().iter().map(|t| t * scale).collect();
        let newer = next.time_table();
        assert!(newer.len() > older.len());
        assert_eq!(older, newer[..older.len()], "{n} segments");
        assert!(increasing(&newer));
        assert!(next.view_exact());
        assert_eq!(
            next.reached_view().unwrap(),
            next.reached().unwrap() * 10u64.pow((-9 - new) as u32)
        );
        // the snapshot before is what it was
        assert_eq!(snap.extent(), (n - 1, None));
        assert_eq!(snap.view_exp(), Some(old));
        exps.push(new);
        snap = next;
    }
    // ns, then as from the first burst segment on (also in the last
    // segment, which ticks in ns again)
    assert_eq!(exps, vec![-9, -18, -18, -18, -18, -18]);
    assert!(matches!(snap.update().unwrap(), Update::Same));

    // grown into the whole store: what opening the whole store gives
    let l = load(&from);
    assert_eq!(snap.time_table(), l.snap.time_table());
    assert_eq!(snap.reached(), l.snap.reached());
    assert_eq!(snap.reached_view(), l.snap.reached_view());
    let grown = snap.load_signals(&ids).unwrap();
    let opened = l.snap.load_signals(&ids).unwrap();
    let table = snap.time_table();
    let scale = 1_000_000_000u64;
    for ((g, o), f) in grown.iter().zip(&opened).zip(&first_signals) {
        assert_eq!(g.signal_ref(), o.signal_ref());
        if h.get_signal_tpe(g.signal_ref()) != Some(wellen::SignalEncoding::Real) {
            continue;
        }
        let whole = entries(g, &table);
        assert_eq!(whole, entries(o, &table));
        // and the first snapshot's signals, in ns, are how they start
        let early: Vec<(u64, Entry)> = entries(f, &[0, 1_000_000, 2_000_000, 3_000_000, 4_000_000])
            .into_iter()
            .map(|(t, e)| (t * scale, e))
            .collect();
        assert!(!early.is_empty());
        assert_eq!(early, whole[..early.len()]);
    }

    // a new run over the directory (another schema file): Replaced
    std::fs::remove_file(dir.join("schema")).unwrap();
    std::fs::copy(from.join("schema"), dir.join("schema")).unwrap();
    assert!(matches!(snap.update().unwrap(), Update::Replaced));
}

#[test]
fn a_segment_saved_before_an_earlier_one_waits_for_it() {
    // The savers of a running writer can finish out of order: segment 3
    // is there before segment 2.  Segments are 0, 1, ... as far as they
    // are all there.
    let from = fixture("burst");
    let d = tempfile::tempdir().unwrap();
    let dir = d.path().join("burst.svcd");
    copy_segments(&from, &dir, 2);
    std::fs::copy(from.join("000003.seg"), dir.join("000003.seg")).unwrap();
    let store = Store::open(&dir).unwrap();
    assert_eq!(store.segments(), 2);
    assert_eq!(store.segment_times(1), Some((4_000_001, 4_000_001)));
    assert_eq!(store.segment_times(2), None);
    assert_eq!(store.segment_base(2), None);
    let full = Store::open(&from).unwrap();
    let mut want = Vec::new();
    full.replay_records(0, 2, None, |r| want.push(Rec::of(r)))
        .unwrap();
    assert_eq!(whole(&store, None), want);
    assert_eq!(by_parts(&store, None), want);
    // the one after the gap is not segment 2
    let e = store.replay_records(0, 3, None, |_| {}).unwrap_err();
    assert_eq!(e.0, "replay: segment 2 is not saved yet (a later one is)");
    let e = store.replay_records(2, 1, None, |_| {}).unwrap_err();
    assert_eq!(e.0, "replay: segment 2 is not saved yet (a later one is)");
    let e = store.replay_tail_records(2, 1, None, |_| {}).unwrap_err();
    assert_eq!(e.0, "replay: segment 2 is not saved yet (a later one is)");
    assert!(
        store
            .replay_segments(0, 3, None, |_| {}, |_, _| {})
            .is_err()
    );
    assert!(store.replay_records(1, 1, None, |_| {}).is_ok());
    drop(store);

    let opts = LoadOptions::default();
    let h = Arc::new(svcd::read_header(&dir, &opts).unwrap().hierarchy);
    let snap = Snapshot::open(&dir, h.clone()).unwrap();
    assert_eq!(snap.extent(), (2, None));
    assert_eq!(snap.time_table().len(), 5 + 500);
    assert_eq!(snap.reached(), Some(4_000_001));
    assert!(matches!(snap.update().unwrap(), Update::Same));
    let (_, table) = svcd::read_body(&dir, &h, None).unwrap();
    assert_eq!(table, snap.time_table());

    // segment 2 arrives: both are taken in
    copy_segments(&from, &dir, 4);
    let Update::Grew(next) = snap.update().unwrap() else {
        panic!("not grown");
    };
    assert_eq!(next.extent(), (4, None));
    assert_eq!(next.time_table().len(), 5 + 1500);
    let table = next.time_table();
    assert_eq!(table[..505], snap.time_table()[..]);
    let l = load(&from);
    assert_eq!(table[..], l.snap.time_table()[..1505]);
}

#[test]
fn a_store_that_changes_under_a_snapshot_is_noticed() {
    let from = fixture("burst");
    let d = tempfile::tempdir().unwrap();
    let dir = d.path().join("burst.svcd");
    copy_segments(&from, &dir, 2);
    let opts = LoadOptions::default();
    let h = Arc::new(svcd::read_header(&dir, &opts).unwrap().hierarchy);
    let snap = Snapshot::open(&dir, h.clone()).unwrap();
    let ids: Vec<SignalRef> = {
        let mut v: Vec<_> = h.all_vars().map(|r| h[r].signal_ref()).collect();
        v.sort();
        v.dedup();
        v
    };
    assert_eq!(snap.load_signals(&ids).unwrap().len(), 3);

    // Segment 1 becomes another segment (the last one of the run, made
    // segment 1: the number is in its head): other time steps
    let mut seg = std::fs::read(from.join("000005.seg")).unwrap();
    assert_eq!(seg[16..24], 5u64.to_le_bytes());
    seg[16..24].copy_from_slice(&1u64.to_le_bytes());
    std::fs::write(dir.join("000001.seg"), &seg).unwrap();
    let e = snap.load_signals(&ids).unwrap_err();
    assert!(
        e.0.ends_with("Sealed(1, 1) has changed since it was read"),
        "{e}"
    );
    // (what was read of it is not there to compare with any more, but a
    // snapshot taken now is of the store as it is)
    let now = Snapshot::open(&dir, h.clone()).unwrap();
    assert_eq!(now.time_table().len(), 5 + 2);
    assert_eq!(now.load_signals(&ids).unwrap().len(), 3);

    // As many steps at other times: select's segment 2 (80 .. 110 ns)
    // becomes its segment 3 (120 .. 150 ns)
    let from2 = fixture("select");
    let dir2 = d.path().join("select.svcd");
    copy_segments(&from2, &dir2, 3);
    let h2 = Arc::new(svcd::read_header(&dir2, &opts).unwrap().hierarchy);
    let snap2 = Snapshot::open(&dir2, h2.clone()).unwrap();
    assert_eq!(
        snap2.time_table(),
        (0..12).map(|k| 10 * k).collect::<Vec<u64>>()
    );
    let ids2: Vec<SignalRef> = h2.all_vars().map(|r| h2[r].signal_ref()).collect();
    assert_eq!(snap2.load_signals(&ids2).unwrap().len(), 4);
    let mut seg = std::fs::read(from2.join("000003.seg")).unwrap();
    assert_eq!(seg[16..24], 3u64.to_le_bytes());
    seg[16..24].copy_from_slice(&2u64.to_le_bytes());
    std::fs::write(dir2.join("000002.seg"), &seg).unwrap();
    let e = snap2.load_signals(&ids2).unwrap_err();
    assert!(
        e.0.ends_with("Sealed(2, 1) has changed since it was read"),
        "{e}"
    );
    let now = Snapshot::open(&dir2, h2.clone()).unwrap();
    assert_eq!(
        now.time_table(),
        [0, 10, 20, 30, 40, 50, 60, 70, 120, 130, 140, 150]
    );

    // A hierarchy that is not the store's: read_body says so; a snapshot
    // loads what the hierarchy has
    let other = Arc::new(svcd::read_header(fixture("ramp"), &opts).unwrap().hierarchy);
    let e = svcd::read_body(&from, &other, None).err().unwrap();
    assert!(
        e.0.ends_with("values for handles that are not in the hierarchy"),
        "{e}"
    );
    let snap = Snapshot::open(&from, other.clone()).unwrap();
    let ramp: Vec<SignalRef> = other.all_vars().map(|r| other[r].signal_ref()).collect();
    assert_eq!(snap.load_signals(&ramp).unwrap().len(), 1);
    // a real given to a signal that is not one is an error, not a panic
    let widths = Arc::new(
        svcd::read_header(fixture("widths"), &opts)
            .unwrap()
            .hierarchy,
    );
    let snap = Snapshot::open(&from, widths.clone()).unwrap();
    let all: Vec<SignalRef> = widths.all_vars().map(|r| widths[r].signal_ref()).collect();
    let e = snap.load_signals(&all).unwrap_err();
    assert!(e.0.contains("malformed value"), "{e}");
}

#[test]
fn times_outside_logs_are_in_the_store_unit() {
    // The store unit is the schema head's, whatever the header's
    // $timescale says: burst with its unit made 1 us (the word at offset
    // 40 of the schema; its 64-bit times then count us)
    let d = tempfile::tempdir().unwrap();
    let dir = d.path().join("burst.svcd");
    copy_segments(&fixture("burst"), &dir, 6);
    let schema = dir.join("schema");
    let mut bytes = std::fs::read(&schema).unwrap();
    assert_eq!(bytes[36..40], 1u32.to_le_bytes());
    assert_eq!(bytes[40..44], (-9i32).to_le_bytes());
    bytes[40..44].copy_from_slice(&(-6i32).to_le_bytes());
    std::fs::write(&schema, &bytes).unwrap();
    let store = Store::open(&dir).unwrap();
    assert_eq!(store.unit(), Some((1, -6)));
    drop(store);
    let l = load(&dir);
    assert_eq!(
        l.h.timescale(),
        Some(Timescale::new(1, TimescaleUnit::NanoSeconds))
    );
    // the steps are where they were (the logs are exact) ...
    assert_eq!(l.snap.view_exp(), Some(-18));
    assert_eq!(
        l.snap.time_table(),
        load(&fixture("burst")).snap.time_table()
    );
    // ... and the time reached is 6000000 of the store's units
    assert_eq!(l.snap.reached(), Some(6_000_000));
    assert_eq!(l.snap.reached_view(), Some(6_000_000_000_000_000_000));
}

#[test]
fn newer_format_is_refused() {
    let d = tempfile::tempdir().unwrap();
    let dir = d.path().join("ramp.svcd");
    copy_segments(&fixture("ramp"), &dir, 1);
    assert_eq!(Store::open(&dir).unwrap().format(), 2);

    // the version word of the schema head: offset 8, after the magic
    let schema = dir.join("schema");
    let mut bytes = std::fs::read(&schema).unwrap();
    assert_eq!(&bytes[..8], b"SVCDSCH2");
    assert_eq!(bytes[8..12], 2u32.to_le_bytes());
    bytes[8..12].copy_from_slice(&3u32.to_le_bytes());
    std::fs::write(&schema, &bytes).unwrap();
    let want = format!(
        "svcd: {} is a format 3 store; this svcd reads formats 1 to 2 (update svcd)",
        dir.display()
    );
    let e = Store::open(&dir)
        .err()
        .expect("a format 3 store was opened");
    assert_eq!(e.0, want);
    // and so by everything that opens a store
    let opts = LoadOptions::default();
    let e = svcd::read_header(&dir, &opts).err().unwrap();
    assert_eq!(e.0, want);
    let h = Arc::new(svcd::read_header(fixture("ramp"), &opts).unwrap().hierarchy);
    assert_eq!(Snapshot::open(&dir, h.clone()).unwrap_err().0, want);
    assert_eq!(svcd::read_body(&dir, &h, None).err().unwrap().0, want);

    // a version the magic does not go with is damage, not a newer format
    bytes[8..12].copy_from_slice(&1u32.to_le_bytes());
    std::fs::write(&schema, &bytes).unwrap();
    let e = Store::open(&dir).err().unwrap();
    assert_eq!(
        e.0,
        format!(
            "svcd: {}/schema: format 2 magic with version 1 (damaged)",
            dir.display()
        )
    );
    // records this crate does not know: the store's own word for it
    bytes[8..12].copy_from_slice(&2u32.to_le_bytes());
    std::fs::write(&schema, &bytes).unwrap();
    assert!(Store::open(&dir).is_ok());
}

#[test]
fn store_says_what_it_is() {
    let burst = Store::open(fixture("burst")).unwrap();
    assert_eq!(burst.format(), 2);
    assert_eq!(burst.records().unwrap(), 2);
    assert_eq!(burst.unit(), Some((1, -9)));
    assert_eq!(burst.segments(), 6);
    assert_eq!(burst.segment_base(0), Some(Time::new(0, -9)));
    // (as recorded, not canonical: the segment's unit is its exponent)
    assert_eq!(
        burst.segment_base(1),
        Some(Time::new(4_000_001_000_000_000, -18))
    );
    assert_eq!(burst.segment_base(5), Some(Time::new(5_000_000, -9)));
    assert_eq!(burst.segment_base(6), None);
    // store units, rounded down: the four as segments are within one ns
    assert_eq!(burst.segment_times(1), Some((4_000_001, 4_000_001)));
    assert_eq!(burst.segment_times(5), Some((5_000_000, 6_000_000)));
    assert_eq!(
        burst.analog_vars().unwrap(),
        vec![(0, 0, "V".to_string()), (2, 0, String::new())]
    );
    let far = Store::open(fixture("far")).unwrap();
    assert_eq!(
        far.segment_base(0),
        Some(Time::new(1_000_000_000_000_000_000_000, -21))
    );
    let widths = Store::open(fixture("widths")).unwrap();
    let low: Vec<u32> = widths
        .analog_vars()
        .unwrap()
        .iter()
        .filter(|v| v.1 & 1 != 0)
        .map(|v| v.0)
        .collect();
    assert_eq!(low, vec![3, 5]); // lp, lps
    assert_eq!(widths.analog_vars().unwrap().len(), 6);

    // before format 2
    let v1 = Store::open(data().join("types.svcd")).unwrap();
    assert_eq!(v1.format(), 1);
    assert_eq!(v1.records().unwrap(), 1);
    assert_eq!(v1.unit(), None);
    assert_eq!(v1.segment_base(0), None);
    assert!(v1.analog_vars().unwrap().is_empty());
    assert_eq!(v1.segment_times(0), Some((0, 200_000_000)));
}

#[test]
fn tokens_are_levels_in_store_units() {
    // The token replay of an r2 store: store units, a real as its level's
    // 16 digits, so only what changes the level's text is seen
    let store = Store::open(fixture("select")).unwrap();
    let times = std::cell::RefCell::new(Vec::new());
    let toks = std::cell::RefCell::new(Vec::new());
    store
        .replay(
            None,
            |t| times.borrow_mut().push(t),
            |h, tok| {
                toks.borrow_mut().push((
                    *times.borrow().last().unwrap(),
                    h,
                    String::from_utf8_lossy(tok).into_owned(),
                ))
            },
        )
        .unwrap();
    assert_eq!(
        times.into_inner(),
        (0..20).map(|k| 10 * k).collect::<Vec<u64>>()
    );
    let toks = toks.into_inner();
    let of = |h: u32| -> Vec<(u64, &str)> {
        toks.iter()
            .filter(|t| t.1 == h)
            .map(|t| (t.0, t.2.as_str()))
            .collect()
    };
    assert_eq!(of(4), vec![(0, "r2.5"), (70, "rnan"), (130, "r2.5")]);
    assert_eq!(of(1)[..4], [(0, "r0"), (20, "r2"), (40, "r4"), (60, "r6")]);

    // steps finer than the store unit cannot be said in it
    for case in ["burst", "far"] {
        let store = Store::open(fixture(case)).unwrap();
        let e = store.replay(None, |_| {}, |_, _| {}).unwrap_err();
        assert_eq!(
            e.0, "replay: this store has steps finer than its unit (use svcd_nvc_xreplay)",
            "{case}"
        );
    }
}

#[test]
fn a_panic_in_a_replay_callback_is_a_panic() {
    // not an abort from inside the C library's frames
    let store = Store::open(fixture("ramp")).unwrap();
    let mut seen = 0;
    let r = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        store
            .replay_records(0, 1, None, |_| {
                seen += 1;
                if seen == 3 {
                    panic!("third record");
                }
            })
            .unwrap();
    }));
    let msg = r.unwrap_err();
    assert_eq!(msg.downcast_ref::<&str>(), Some(&"third record"));
    assert_eq!(seen, 3, "nothing is passed after the panic");
    // the store is still usable
    assert_eq!(whole(&store, Some(&[])).len(), 101);
}

#[test]
fn a_store_with_nothing_yet_has_its_unit() {
    // A store with records r2 has a view unit from the start: the store
    // unit, which the schema has before there is a segment.  (None is a
    // store with records r1.)
    for (case, exp, unit) in [
        ("ramp", -15, TimescaleUnit::FemtoSeconds),
        ("tri", -12, TimescaleUnit::PicoSeconds),
        ("burst", -9, TimescaleUnit::NanoSeconds),
        ("far", -9, TimescaleUnit::NanoSeconds),
    ] {
        let from = fixture(case);
        let d = tempfile::tempdir().unwrap();
        let dir = d.path().join("empty.svcd");
        copy_segments(&from, &dir, 0);
        assert!(svcd::is_store(&dir));
        assert_eq!(Store::open(&dir).unwrap().segments(), 0);
        let opts = LoadOptions::default();
        let h = Arc::new(svcd::read_header(&dir, &opts).unwrap().hierarchy);
        let snap = Snapshot::open(&dir, h.clone()).unwrap();
        assert_eq!(snap.extent(), (0, None), "{case}");
        assert_eq!(snap.view_exp(), Some(exp), "{case}");
        assert_eq!(snap.view_timescale(), Some(Timescale::new(1, unit)));
        assert!(snap.view_exact());
        assert!(snap.time_table().is_empty());
        assert_eq!(snap.reached(), None);
        assert_eq!(snap.reached_view(), None);
        // a time is counted in that unit
        assert_eq!(snap.to_view(Time::new(3, 0)), 3 * 10u64.pow(-exp as u32));
        assert_eq!(snap.to_view(Time::new(7, exp)), 7);
        assert_eq!(snap.to_view(Time::new(79, exp - 1)), 7);
        assert!(matches!(snap.update().unwrap(), Update::Same));
        assert_eq!(snap.view_exp(), Some(exp));
        let (_, table) = svcd::read_body(&dir, &h, None).unwrap();
        assert!(table.is_empty());

        // the first segment arrives: there was a unit before it, and the
        // snapshot grown is the one opened then
        copy_segments(&from, &dir, 1);
        let Update::Grew(next) = snap.update().unwrap() else {
            panic!("{case}: not grown");
        };
        let opened = Snapshot::open(&dir, h.clone()).unwrap();
        assert_eq!(next.extent(), (1, None));
        assert_eq!(next.view_exp(), opened.view_exp());
        assert!(next.view_exp().unwrap() <= exp);
        assert_eq!(next.time_table(), opened.time_table());
        assert!(!next.time_table().is_empty());
        // (the empty one is what it was)
        assert_eq!(snap.view_exp(), Some(exp));
        assert!(snap.time_table().is_empty());
    }

    // The store unit, not the header's $timescale: burst (1 ns in its
    // header) with its unit made 1 us
    let d = tempfile::tempdir().unwrap();
    let dir = d.path().join("empty.svcd");
    copy_segments(&fixture("burst"), &dir, 0);
    let schema = dir.join("schema");
    let mut bytes = std::fs::read(&schema).unwrap();
    assert_eq!(bytes[40..44], (-9i32).to_le_bytes());
    bytes[40..44].copy_from_slice(&(-6i32).to_le_bytes());
    std::fs::write(&schema, &bytes).unwrap();
    let opts = LoadOptions::default();
    let h = Arc::new(svcd::read_header(&dir, &opts).unwrap().hierarchy);
    assert_eq!(
        h.timescale(),
        Some(Timescale::new(1, TimescaleUnit::NanoSeconds))
    );
    let snap = Snapshot::open(&dir, h).unwrap();
    assert_eq!(snap.view_exp(), Some(-6));
    assert_eq!(
        snap.view_timescale(),
        Some(Timescale::new(1, TimescaleUnit::MicroSeconds))
    );
    assert_eq!(snap.to_view(Time::new(1, -3)), 1000);

    // Records r1: no view unit, with nothing in the store or with
    // something; times are counts of the header's $timescale (1 fs in
    // one, 1 ns in the other)
    for (name, exp) in [("types.svcd", -15), ("select.svcd", -9)] {
        let from = data().join(name);
        let d = tempfile::tempdir().unwrap();
        let dir = d.path().join("empty.svcd");
        copy_segments(&from, &dir, 0);
        let h = Arc::new(svcd::read_header(&dir, &opts).unwrap().hierarchy);
        for (dir, nsegs) in [(&dir, 0), (&from, Store::open(&from).unwrap().segments())] {
            let snap = Snapshot::open(dir, h.clone()).unwrap();
            assert_eq!(snap.extent().0, nsegs, "{name}");
            assert!(nsegs == 0 || !snap.time_table().is_empty());
            assert_eq!(snap.view_exp(), None, "{name}");
            assert_eq!(snap.view_timescale(), None);
            assert!(snap.view_exact());
            assert_eq!(snap.to_view(Time::new(5, exp)), 5, "{name}");
            assert_eq!(snap.to_view(Time::new(5, exp + 6)), 5_000_000);
        }
    }
}

#[test]
fn segments_a_replay_finds_are_segments() {
    // libsvcd lists the segments again inside a replay, when it looks
    // after the last segment it was given for one that goes on with the
    // same step.  What it then finds is there for the store's later
    // calls too.
    let recs = |st: &Store, first: usize, count: usize| -> svcd::Result<Vec<Rec>> {
        let mut v = Vec::new();
        st.replay_records(first, count, None, |r| v.push(Rec::of(r)))?;
        Ok(v)
    };
    let tail = |st: &Store, seg: usize, len: usize| -> svcd::Result<Vec<Rec>> {
        let mut v = Vec::new();
        st.replay_tail_records(seg, len, None, |r| v.push(Rec::of(r)))?;
        Ok(v)
    };
    const GAP: &str = "replay: segment 2 is not saved yet (a later one is)";

    // select: segment 5 goes on with the step segment 4 ends in
    let from = fixture("select");
    let full = Store::open(&from).unwrap();
    let d = tempfile::tempdir().unwrap();
    let dir = d.path().join("select.svcd");
    copy_segments(&from, &dir, 5);
    let store = Store::open(&dir).unwrap();
    assert_eq!(store.segments(), 5);
    assert_eq!(store.segment_times(5), None);
    let alone = recs(&store, 4, 1).unwrap();
    // the writer saves segment 5; nothing has looked yet
    copy_segments(&from, &dir, 6);
    assert_eq!(store.segments(), 5);
    // the replay of segment 4 finds it and passes the rest of the step
    let with_rest = recs(&store, 4, 1).unwrap();
    assert_eq!(with_rest, recs(&full, 4, 1).unwrap());
    assert!(with_rest.len() > alone.len());
    assert_eq!(with_rest[..alone.len()], alone[..]);
    // and it is segment 5 from then on, with no segment missing
    assert_eq!(store.segments(), 6);
    assert_eq!(store.segment_times(5), Some((170, 190)));
    assert_eq!(store.segment_base(5), full.segment_base(5));
    let five = recs(&full, 5, 1).unwrap();
    assert!(!five.is_empty());
    assert_eq!(recs(&store, 5, 1).unwrap(), five);
    assert_eq!(recs(&store, 4, 2).unwrap(), recs(&full, 4, 2).unwrap());
    // as the open segment it was a moment ago: its saved log is used,
    // to the length asked for (87 bytes are all of it; a length that
    // cuts a record is refused for what it is)
    let mut lengths = 0;
    for len in 1..=87 {
        match tail(&full, 5, len) {
            Ok(part) => {
                assert_eq!(tail(&store, 5, len).unwrap(), part, "{len} bytes");
                lengths += usize::from(!part.is_empty());
            }
            Err(e) => {
                assert!(e.0.starts_with("log: truncated "), "{len} bytes: {e}");
                assert_eq!(tail(&store, 5, len).unwrap_err().0, e.0, "{len} bytes");
            }
        }
    }
    assert!(lengths > 2, "{lengths} lengths passed something");
    assert_eq!(tail(&store, 5, 87).unwrap(), five);
    let tokens = |st: &Store| {
        let mut v: Vec<(u32, Vec<u8>)> = Vec::new();
        st.replay_segments(5, 1, None, |_| {}, |h, tok| v.push((h, tok.to_vec())))
            .unwrap();
        v
    };
    assert_eq!(tokens(&store), tokens(&full));
    assert_eq!(whole(&store, None), whole(&full, None));
    assert_eq!(by_parts(&store, None), whole(&full, None));

    // A replay that finds a later segment while the one before it is not
    // there: that one is missing, as in a store opened with the gap
    let from = fixture("burst");
    let full = Store::open(&from).unwrap();
    let dir = d.path().join("burst.svcd");
    copy_segments(&from, &dir, 2);
    let store = Store::open(&dir).unwrap();
    assert_eq!(store.segments(), 2);
    std::fs::copy(from.join("000003.seg"), dir.join("000003.seg")).unwrap();
    assert_eq!(recs(&store, 1, 1).unwrap(), recs(&full, 1, 1).unwrap());
    assert_eq!(store.segments(), 2);
    assert_eq!(store.segment_times(2), None);
    assert_eq!(recs(&store, 2, 1).unwrap_err().0, GAP);
    assert_eq!(recs(&store, 0, 3).unwrap_err().0, GAP);
    assert_eq!(tail(&store, 2, 1).unwrap_err().0, GAP);
    assert_eq!(recs(&store, 0, 2).unwrap(), recs(&full, 0, 2).unwrap());
    // ... until it is saved: the store looks again before it refuses
    copy_segments(&from, &dir, 3);
    assert_eq!(recs(&store, 2, 1).unwrap(), recs(&full, 2, 1).unwrap());
    assert_eq!(store.segments(), 4);
    assert_eq!(store.segment_times(3), full.segment_times(3));
    assert_eq!(recs(&store, 0, 4).unwrap(), recs(&full, 0, 4).unwrap());
    assert_eq!(recs(&store, 3, 1).unwrap(), recs(&full, 3, 1).unwrap());
}

/// libsvcd's svcd_hash (svcd_util.c)
fn svcd_hash(b: &[u8]) -> u64 {
    const M1: u64 = 0xbf58_476d_1ce4_e5b9;
    const M2: u64 = 0x94d0_49bb_1331_11eb;
    let mut h = 0x9e37_79b9_7f4a_7c15u64 ^ b.len() as u64;
    let (words, rest) = b.as_chunks::<8>();
    for w in words {
        h ^= u64::from_le_bytes(*w).wrapping_mul(M1);
        h = h.rotate_left(31).wrapping_mul(M2);
    }
    let mut last = [0u8; 8];
    last[..rest.len()].copy_from_slice(rest);
    h ^= u64::from_le_bytes(last).wrapping_mul(M1);
    h ^= h >> 29;
    h = h.wrapping_mul(M2);
    h ^ (h >> 32)
}

/// A copy of a whole store
fn copy_store(from: &Path, to: &Path) {
    std::fs::create_dir_all(to).unwrap();
    for e in std::fs::read_dir(from).unwrap() {
        let e = e.unwrap();
        if e.file_type().unwrap().is_file() {
            std::fs::copy(e.path(), to.join(e.file_name())).unwrap();
        }
    }
}

/// Changes the dialect's part of a store's schema (the blob: sections of
/// u32 type, u32 0, u64 length, bytes) and gives the schema the hash of
/// what it then holds: a schema that is whole and says something else.
/// Returns the blob's length.
fn patch_schema(dir: &Path, edit: impl FnOnce(&mut [u8])) -> usize {
    let path = dir.join("schema");
    let mut bytes = std::fs::read(&path).unwrap();
    let u32_at = |b: &[u8], i: usize| u32::from_le_bytes(b[i..i + 4].try_into().unwrap());
    let head = match &bytes[..8] {
        b"SVCDSCH1" => 32,
        b"SVCDSCH2" => u32_at(&bytes, 32) as usize,
        other => panic!("schema magic {other:?}"),
    };
    let start = head + u32_at(&bytes, 12) as usize;
    let len = u64::from_le_bytes(bytes[16..24].try_into().unwrap()) as usize;
    let blob = &mut bytes[start..start + len];
    assert_eq!(
        svcd_hash(blob).to_le_bytes(),
        bytes[24..32],
        "svcd_hash is not libsvcd's"
    );
    let blob = &mut bytes[start..start + len];
    edit(blob);
    let hash = svcd_hash(blob);
    bytes[24..32].copy_from_slice(&hash.to_le_bytes());
    std::fs::write(&path, &bytes).unwrap();
    len
}

/// Where the bytes of section `ty` of a schema blob are (1: the VCD
/// header, 2: the variables)
fn section(blob: &[u8], ty: u32) -> std::ops::Range<usize> {
    let mut i = 0;
    while i + 16 <= blob.len() {
        let t = u32::from_le_bytes(blob[i..i + 4].try_into().unwrap());
        let n = u64::from_le_bytes(blob[i + 8..i + 16].try_into().unwrap()) as usize;
        if t == ty {
            return i + 16..i + 16 + n;
        }
        i += 16 + n;
    }
    panic!("no section {ty}");
}

#[test]
fn a_handle_the_schema_has_no_room_for_is_refused() {
    // A schema that is whole (its hash is right) with a variable whose
    // handle is not one: the tables by handle would be as large as it.
    // Each handle of a variable takes four bytes of the schema, so the
    // largest is at most a quarter of its bytes.
    let opts = LoadOptions::default();
    for src in [
        fixture("ramp"),
        fixture("select"),
        data().join("types.svcd"),
    ] {
        let h = Arc::new(svcd::read_header(&src, &opts).unwrap().hierarchy);
        let (_, max_handle) = Store::open(&src).unwrap().vcd_header().unwrap();
        let d = tempfile::tempdir().unwrap();
        let dir = d.path().join("s.svcd");
        copy_store(&src, &dir);
        // the first handle of the first variable: after the number of
        // variables and that variable's eight words
        let set_handle = |hd: u32| {
            patch_schema(&dir, |blob| {
                let at = section(blob, 2).start + 4 + 32;
                blob[at..at + 4].copy_from_slice(&hd.to_le_bytes());
            })
        };
        let blob_len = set_handle(1);
        let limit = (blob_len / 4) as u32;
        assert!(max_handle < limit, "{}", src.display());

        // the largest there is room for: a store as any other
        set_handle(limit);
        let st = Store::open(&dir).unwrap();
        assert_eq!(st.vcd_header().unwrap().1, limit);
        let vars = st.var_of_handles(limit).unwrap();
        assert_eq!(vars.len(), limit as usize + 1);
        assert_eq!(vars[limit as usize], Some(0));
        assert!(st.names().is_ok());
        drop(st);
        assert!(svcd::read_header(&dir, &opts).is_ok());
        let snap = Snapshot::open(&dir, h.clone()).unwrap();
        assert!(!snap.time_table().is_empty());

        // One more, then the one a fuzzer found (tables of 16 GB) and the
        // largest of all: refused by everything that makes a table by
        // handle.  (In this order: the huge ones are only tried once
        // every one of these calls has refused the small one.)
        for hd in [limit + 1, 0xff00_0003, u32::MAX] {
            set_handle(hd);
            // (the store itself is whole)
            let st = Store::open(&dir).unwrap();
            let text = format!(
                "schema: bad variable description (handle {hd}, {blob_len} bytes of schema)"
            );
            assert_eq!(st.vcd_header().unwrap_err().0, text);
            assert_eq!(st.var_of_handles(3).unwrap_err().0, text);
            assert_eq!(st.names().unwrap_err().0, text);
            assert_eq!(svcd::read_header(&dir, &opts).err().unwrap().0, text);
            assert_eq!(Snapshot::open(&dir, h.clone()).err().unwrap().0, text);
            assert_eq!(svcd::read_body(&dir, &h, None).err().unwrap().0, text);
            // what has no table by handle is as it was
            assert_eq!(
                st.records().unwrap(),
                Store::open(&src).unwrap().records().unwrap()
            );
            assert!(st.segments() > 0);
        }
    }
}

#[test]
fn a_header_wellen_cannot_read_is_an_error() {
    // The header is text in the schema, which can be whole (its hash
    // right) and hold anything: an error, not a panic.
    let opts = LoadOptions::default();
    // where token `n` of the first `$var` command starts (0: "$var", 1:
    // the type, 2: the size, 3: the id, 4: the name)
    fn var_token(blob: &[u8], n: usize) -> usize {
        let header = section(blob, 1);
        let text = &blob[header.clone()];
        let var = text.windows(5).position(|w| w == b"$var ").unwrap();
        let mut i = var;
        for _ in 0..n {
            while !text[i].is_ascii_whitespace() {
                i += 1;
            }
            while text[i].is_ascii_whitespace() {
                i += 1;
            }
        }
        header.start + i
    }
    for src in [fixture("ramp"), data().join("types.svcd")] {
        let good = svcd::read_header(&src, &opts).unwrap().hierarchy;
        let nvars = good.all_vars().count();
        assert!(nvars > 0);
        let d = tempfile::tempdir().unwrap();
        let patched = |name: &str, edit: &dyn Fn(&mut [u8])| {
            let dir = d.path().join(name);
            copy_store(&src, &dir);
            patch_schema(&dir, edit);
            // (the store is whole, and what does not need the hierarchy
            // works)
            let st = Store::open(&dir).unwrap();
            assert!(st.segments() > 0);
            st.replay_records(0, 1, None, |_| {}).unwrap();
            svcd::read_header(&dir, &opts).map(|h| h.hierarchy)
        };

        // it does not start as a VCD does: a first byte of 0 is what
        // wellen takes for an FST file
        let e = patched("nul.svcd", &|blob| {
            let at = section(blob, 1).start;
            blob[at] = 0;
        })
        .err()
        .unwrap();
        assert_eq!(e.0, "schema header: not a VCD header");
        let e = patched("blank.svcd", &|blob| {
            let header = section(blob, 1);
            blob[header].fill(b' ');
        })
        .err()
        .unwrap();
        assert_eq!(e.0, "schema header: not a VCD header");

        // a $var whose size is not text
        let e = patched("size.svcd", &|blob| {
            let at = var_token(blob, 2);
            assert!(blob[at].is_ascii_digit());
            blob[at] = 0xff;
        })
        .err()
        .unwrap();
        assert!(
            e.0.starts_with("schema header: wellen's VCD reader cannot read it ("),
            "{e}"
        );
        // a size that is text and not a number was an error before
        let e = patched("size2.svcd", &|blob| {
            let at = var_token(blob, 2);
            blob[at] = b'x';
        })
        .err()
        .unwrap();
        assert!(e.0.starts_with("schema header: "), "{e}");
        assert!(!e.0.contains("cannot read it"), "{e}");

        // A name that is not UTF-8 (Latin-1, as VHDL has them) is read as
        // before: the same variables
        let h = patched("name.svcd", &|blob| {
            let at = var_token(blob, 4);
            assert!(blob[at].is_ascii_alphabetic());
            blob[at] = 0xe9;
        })
        .unwrap();
        assert_eq!(h.all_vars().count(), nvars);
        let name = h.all_vars().map(|v| h[v].name(&h).to_string()).next();
        assert!(name.unwrap().starts_with('\u{fffd}'));
    }
}

//----------------------------------------------------------------------
// A store while its writer runs: libsvcd's tests/ams_gen (build libsvcd,
// or set SVCD_AMS_GEN; without it these are skipped)

use std::io::{BufRead, BufReader};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

fn ams_gen() -> Option<PathBuf> {
    let p = match std::env::var_os("SVCD_AMS_GEN") {
        Some(v) if v.is_empty() || v == "0" => None,
        Some(v) => Some(PathBuf::from(v)),
        None => {
            let p = Path::new(env!("CARGO_MANIFEST_DIR")).join("../build/ams_gen");
            p.is_file().then_some(p)
        }
    };
    if p.is_none() {
        eprintln!("skipped: no ams_gen (build libsvcd, or set SVCD_AMS_GEN)");
    }
    p
}

/// For a writer whose saved segments a test counts as soon as it is held:
/// the writer saves each segment itself, at the seal.  Savers are forked
/// otherwise, and the last ones can still be writing when the writer says
/// `held` (a segment that is being saved is not one of the store's yet).
const SAVED_AT_SEAL: &[(&str, &str)] = &[("SVCD_NOFORK", "1")];

struct Writer {
    child: Child,
    store: PathBuf,
    _dir: tempfile::TempDir,
}

impl Drop for Writer {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

impl Writer {
    /// `ams_gen STORE args...` with a cache directory of its own
    fn start(gen_path: &Path, args: &[&str], interval: Option<&str>) -> Writer {
        Writer::start_env(gen_path, args, interval, &[])
    }

    /// [`Writer::start`] with more of libsvcd's environment set
    fn start_env(
        gen_path: &Path,
        args: &[&str],
        interval: Option<&str>,
        env: &[(&str, &str)],
    ) -> Writer {
        let dir = tempfile::tempdir().unwrap();
        let store = dir.path().join("s.svcd");
        let mut cmd = Command::new(gen_path);
        cmd.arg(&store)
            .args(args)
            .env("SVCD_CACHE_DIR", dir.path().join("shm"))
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        for v in [
            "SVCD_CTL",
            "SVCD_CACHE",
            "SVCD_INTERVAL",
            "SVCD_SEGMENT",
            "SVCD_RECORD",
            "SVCD_PAUSE",
            "SVCD_ZSTD",
            "SVCD_NOFORK",
        ] {
            cmd.env_remove(v);
        }
        if let Some(i) = interval {
            cmd.env("SVCD_INTERVAL", i);
        }
        cmd.envs(env.iter().copied());
        let child = cmd
            .spawn()
            .unwrap_or_else(|e| panic!("{}: {e}", gen_path.display()));
        Writer {
            child,
            store,
            _dir: dir,
        }
    }

    /// Waits until the writer says it is held inside a step (--hold-at)
    fn wait_held(&mut self) {
        let out = self.child.stdout.as_mut().unwrap();
        let mut line = String::new();
        BufReader::new(out).read_line(&mut line).unwrap();
        assert_eq!(line.trim(), "held", "ams_gen: {}", self.stderr());
    }

    fn stderr(&mut self) -> String {
        use std::io::Read;
        let mut s = String::new();
        if let Some(mut e) = self.child.stderr.take() {
            let _ = e.read_to_string(&mut s);
        }
        s
    }

    /// Lets a held saver (--hold-save) go on
    fn save(&self) {
        let mut save = self.store.clone().into_os_string();
        save.push(".save");
        std::fs::write(&save, b"").unwrap();
    }

    /// Lets a held writer go on, and waits for its end
    fn go(&mut self) {
        let mut go = self.store.clone().into_os_string();
        go.push(".go");
        std::fs::write(&go, b"").unwrap();
        self.wait_end();
    }

    fn wait_end(&mut self) {
        let t0 = Instant::now();
        loop {
            if let Some(st) = self.child.try_wait().unwrap() {
                assert!(st.success(), "ams_gen: {st}: {}", self.stderr());
                return;
            }
            assert!(
                t0.elapsed() < Duration::from_secs(120),
                "ams_gen does not end"
            );
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    fn running(&mut self) -> bool {
        self.child.try_wait().unwrap().is_none()
    }
}

/// The real signals of a snapshot: (signal, its entries in view ticks)
fn real_entries(snap: &Snapshot) -> Vec<(SignalRef, Vec<(u64, Entry)>)> {
    let h = snap.hierarchy();
    let mut ids: Vec<SignalRef> = h
        .all_vars()
        .map(|r| h[r].signal_ref())
        .filter(|s| h.get_signal_tpe(*s) == Some(wellen::SignalEncoding::Real))
        .collect();
    ids.sort();
    ids.dedup();
    let table = snap.time_table();
    snap.load_signals(&ids)
        .unwrap()
        .iter()
        .map(|s| (s.signal_ref(), entries(s, &table)))
        .collect()
}

/// What a snapshot shows: its view unit, time table and real signals
struct Shown {
    exp: i32,
    table: Vec<u64>,
    reals: Vec<(SignalRef, Vec<(u64, Entry)>)>,
}

fn shown(snap: &Snapshot) -> Shown {
    Shown {
        exp: snap.view_exp().unwrap(),
        table: snap.time_table(),
        reals: real_entries(snap),
    }
}

/// Is what an earlier snapshot showed the start of what a later one
/// shows?  Ticks and ages in the later one's (finer or equal) unit.
fn assert_starts(early: &Shown, late: &Shown, what: &str) {
    let (e, l) = (early.exp, late.exp);
    assert!(l <= e, "{what}: the view unit got coarser ({e} to {l})");
    let scale = 10u64.pow((e - l) as u32);
    let a: Vec<u64> = early.table.iter().map(|t| t * scale).collect();
    let b = &late.table;
    assert!(a.len() <= b.len(), "{what}");
    assert_eq!(a, b[..a.len()], "{what}: time tables");
    let last = a.last().copied();
    assert_eq!(early.reals.len(), late.reals.len(), "{what}");
    for ((sa, ea), (sb, eb)) in early.reals.iter().zip(&late.reals) {
        assert_eq!(sa, sb);
        let ea: Vec<(u64, Entry)> = ea
            .iter()
            .map(|(t, e)| {
                let e = match *e {
                    Entry::Slope { level, slope, age } => Entry::Slope {
                        level,
                        slope,
                        age: age * scale,
                    },
                    l => l,
                };
                (t * scale, e)
            })
            .collect();
        // up to the earlier one's last step
        let eb: Vec<(u64, Entry)> = eb
            .iter()
            .filter(|x| last.is_some_and(|l| x.0 <= l))
            .copied()
            .collect();
        assert_eq!(ea, eb, "{what}: {sa:?}");
    }
}

fn assert_same_as_fixture(snap: &Snapshot, case: &str) {
    let l = load(&fixture(case));
    assert_eq!(snap.view_exp(), l.snap.view_exp(), "{case}");
    assert_eq!(snap.time_table(), l.snap.time_table(), "{case}");
    assert_eq!(snap.reached(), l.snap.reached(), "{case}");
    assert_eq!(snap.reached_view(), l.snap.reached_view(), "{case}");
    assert_eq!(real_entries(snap), real_entries(&l.snap), "{case}");
    let store = Store::open(snap.path()).unwrap();
    let text = events_text(&store, &whole(&store, None));
    assert!(text == golden(&format!("ams-{case}.events")), "{case}");
}

fn open_snapshot(dir: &Path) -> Snapshot {
    let opts = LoadOptions::default();
    let h = Arc::new(svcd::read_header(dir, &opts).unwrap().hierarchy);
    Snapshot::open(dir, h).unwrap()
}

#[test]
fn reals_at_reads_the_open_segment_up_to_the_time_reached() {
    let Some(gen_path) = ams_gen() else { return };
    // tri, stopped inside its step at 18 us: two segments are saved (to
    // 7 us, to 14.5 us), the steps at 15, 16 and 17 us are committed in
    // the open one.  (Saved by the writer itself: a forked saver can
    // still be writing when the writer says it is held.)
    let mut w = Writer::start_env(&gen_path, &["tri", "--hold-at", "19"], None, SAVED_AT_SEAL);
    w.wait_held();
    let live = Store::open(&w.store).unwrap();
    assert_eq!(live.segments(), 2);
    assert!(live.tail().is_some_and(|(seg, len)| seg == 2 && len > 0));
    let full = Store::open(fixture("tri")).unwrap();
    let show = |evs: &[RealEvent]| format!("{evs:?}");
    let us = |n: u128| Time::new(n, -6);
    let ns = |n: u128| Time::new(n, -9);
    // in each saved segment, in the open one, at the time reached: what
    // the finished store has there
    for t in [
        us(0),
        us(3),
        ns(14_500),
        ns(14_700),
        us(15),
        ns(16_500),
        us(17),
    ] {
        let got = live.reals_at(t, None).unwrap();
        assert_eq!(got.len(), 2, "{t:?}");
        assert_eq!(show(&got), show(&full.reals_at(t, None).unwrap()), "{t:?}");
    }
    // 16.5 us is on the event of 16 us, which only the open segment has
    // (the last saved one is slope(.., -1e6) from 14 us, 2.75 there)
    let evs = live.reals_at(ns(16_500), None).unwrap();
    let tri = evs.iter().find(|e| e.handle == 1).unwrap();
    assert!(tri.t_event.cmp_exact(&us(16)).is_eq(), "{tri:?}");
    assert_eq!(tri.value_at(ns(16_500)), 0.75);
    // one handle only
    let one = live.reals_at(ns(16_500), Some(&[false, true])).unwrap();
    assert_eq!(show(&one), show(&evs[..1]));
    // after the time reached there is no value yet: the step at 18 us
    // is in the log and not committed
    for t in [ns(17_001), us(18), Time::new(7, 0)] {
        let e = live.reals_at(t, None).unwrap_err();
        assert!(
            e.0.starts_with("reals_at: ")
                && e.0
                    .ends_with(" is after the time the run has reached (17us): not known yet"),
            "{t:?}: {e}"
        );
    }
    let e = live.reals_at(ns(17_001), None).unwrap_err();
    assert_eq!(
        e.0,
        "reals_at: 17.001us is after the time the run has reached (17us): not known yet"
    );
    // the run ends: every time has its value, in the store opened while
    // it ran too; after the end the last events, as in every finished store
    w.go();
    for st in [&live, &Store::open(&w.store).unwrap()] {
        for t in [ns(16_500), ns(17_001), us(18), us(45), Time::new(7, 0)] {
            assert_eq!(
                show(&st.reals_at(t, None).unwrap()),
                show(&full.reals_at(t, None).unwrap()),
                "{t:?}"
            );
        }
    }

    // nothing committed at all: no time is reached
    let mut w = Writer::start(&gen_path, &["ramp", "--hold-at", "0"], None);
    w.wait_held();
    let live = Store::open(&w.store).unwrap();
    assert_eq!(live.segments(), 0);
    let e = live.reals_at(Time::ZERO, None).unwrap_err();
    assert_eq!(
        e.0,
        "reals_at: nothing is recorded yet (the run is at its start)"
    );
    w.go();
    assert_eq!(live.reals_at(Time::ZERO, None).unwrap().len(), 1);
}

/// The store once it has `n` saved segments: forked savers finish in
/// their own time
fn wait_saved(dir: &Path, n: usize) -> Store {
    let t0 = Instant::now();
    loop {
        let s = Store::open(dir).unwrap();
        if s.segments() == n {
            return s;
        }
        assert!(
            s.segments() < n && t0.elapsed() < Duration::from_secs(60),
            "{} segments saved, waiting for {n}",
            s.segments()
        );
        std::thread::sleep(Duration::from_millis(2));
    }
}

#[test]
fn reals_at_reads_past_a_segment_that_is_being_saved() {
    let Some(gen_path) = ams_gen() else { return };
    // tri, stopped inside its step at 18 us, the saver of its second
    // segment stopped before it writes anything: segment 0 is saved (to
    // 7 us), segment 1 is sealed (to 14.5 us) and not saved, and the
    // steps at 15, 16 and 17 us are committed in the open one behind it
    let mut w = Writer::start(
        &gen_path,
        &["tri", "--hold-at", "19", "--hold-save", "1"],
        None,
    );
    w.wait_held();
    let live = wait_saved(&w.store, 1);
    // (the segment after the saved ones is the one being saved)
    assert!(live.tail().is_some_and(|(seg, len)| seg == 1 && len > 0));
    let full = Store::open(fixture("tri")).unwrap();
    let show = |evs: &[RealEvent]| format!("{evs:?}");
    let us = |n: u128| Time::new(n, -6);
    let ns = |n: u128| Time::new(n, -9);
    let times = [
        us(0),
        us(3),
        us(8),
        ns(14_500),
        ns(14_700),
        us(15),
        ns(16_500),
        us(17),
    ];
    let same_as_full = |st: &Store, what: &str| {
        for t in times {
            let got = st
                .reals_at(t, None)
                .unwrap_or_else(|e| panic!("{what}: {t:?}: {e}"));
            assert_eq!(got.len(), 2, "{what}: {t:?}");
            assert_eq!(
                show(&got),
                show(&full.reals_at(t, None).unwrap()),
                "{what}: {t:?}"
            );
        }
    };
    let not_yet = |st: &Store, what: &str| {
        // the time reached is the open segment's, not the seal before it
        let e = st.reals_at(ns(17_001), None).unwrap_err();
        assert_eq!(
            e.0, "reals_at: 17.001us is after the time the run has reached (17us): not known yet",
            "{what}"
        );
    };
    // in the saved segment, in the one being saved, in the open one, at
    // the time reached: what the finished store has there
    same_as_full(&live, "being saved");
    assert_eq!(live.segments(), 1);
    // 16.5 us is on the event of 16 us, which only the open segment has:
    // from the keyframe of segment 0 through the log of segment 1
    let evs = live.reals_at(ns(16_500), None).unwrap();
    let tri = evs.iter().find(|e| e.handle == 1).unwrap();
    assert!(tri.t_event.cmp_exact(&us(16)).is_eq(), "{tri:?}");
    assert_eq!(tri.value_at(ns(16_500)), 0.75);
    let one = live.reals_at(ns(16_500), Some(&[false, true])).unwrap();
    assert_eq!(show(&one), show(&evs[..1]));
    not_yet(&live, "being saved");
    // the saver goes on: the same answers, from the store opened before
    // and from one opened now
    w.save();
    let saved = wait_saved(&w.store, 2);
    for (st, what) in [(&live, "saved, opened before"), (&saved, "saved")] {
        same_as_full(st, what);
        not_yet(st, what);
        assert_eq!(st.segments(), 2, "{what}");
        assert!(
            st.tail().is_some_and(|(seg, len)| seg == 2 && len > 0),
            "{what}"
        );
    }
    // and the run ends
    w.go();
    for st in [&live, &Store::open(&w.store).unwrap()] {
        for t in [ns(16_500), ns(17_001), us(18), us(45), Time::new(7, 0)] {
            assert_eq!(
                show(&st.reals_at(t, None).unwrap()),
                show(&full.reals_at(t, None).unwrap()),
                "{t:?}"
            );
        }
    }
}

#[test]
fn an_open_segment_is_read_as_far_as_it_is_committed() {
    let Some(gen_path) = ams_gen() else { return };
    // ramp, stopped inside its step at 500 ns: that step's values are in
    // the log and not committed; nothing is saved yet
    let mut w = Writer::start(&gen_path, &["ramp", "--hold-at", "50"], None);
    w.wait_held();
    let snap = open_snapshot(&w.store);
    let (segs, open) = snap.extent();
    assert_eq!(segs, 0);
    assert!(open.is_some_and(|b| b > 0), "{open:?}");
    assert_eq!(snap.view_exp(), Some(-15));
    assert!(snap.view_exact());
    let table = snap.time_table();
    assert_eq!(table, (0..50).map(|k| k * 10_000_000).collect::<Vec<u64>>());
    assert_eq!(snap.reached(), Some(490_000_000));
    assert_eq!(snap.reached_view(), Some(490_000_000));
    let reals = real_entries(&snap);
    assert_eq!(reals.len(), 1);
    assert_eq!(reals[0].1.len(), 50);
    assert_eq!(
        reals[0].1[49],
        (
            490_000_000,
            Entry::Slope {
                level: (0.25 * 49.0f64).to_bits(),
                slope: 2.5e7f64.to_bits(),
                age: 0
            }
        )
    );
    assert!(matches!(snap.update().unwrap(), Update::Same));
    // the records of the open segment, as far as they are committed
    let store = Store::open(&w.store).unwrap();
    let (seg, len) = store.tail().unwrap();
    assert_eq!((seg, Some(len)), (0, open));
    let mut steps = 0;
    store
        .replay_tail_records(seg, len, None, |r| {
            if let Record::Time { .. } = r {
                steps += 1
            }
        })
        .unwrap();
    assert_eq!(steps, 50);
    assert!(
        store
            .replay_tail_records(seg, len + 1, None, |_| {})
            .is_err()
    );
    assert!(store.replay_tail_records(seg + 1, 1, None, |_| {}).is_err());
    drop(store);

    w.go();
    let Update::Grew(end) = snap.update().unwrap() else {
        panic!("not grown");
    };
    assert_eq!(end.extent(), (1, None));
    assert_starts(&shown(&snap), &shown(&end), "held ramp");
    assert_same_as_fixture(&end, "ramp");
    assert!(matches!(end.update().unwrap(), Update::Same));
    // the snapshot of the open segment still loads: the segment is saved
    // by now, and is read to the same length
    assert_eq!(real_entries(&snap), reals);
}

#[test]
fn a_run_with_nothing_to_read_yet_has_its_unit() {
    let Some(gen_path) = ams_gen() else { return };
    // ramp without a cache file (its open segment cannot be read),
    // stopped before it has saved a segment: a reader has the schema and
    // nothing else.  The snapshot has the store's unit, fs, as every
    // later one of this run.
    let mut w = Writer::start_env(
        &gen_path,
        &["ramp", "--hold-at", "50"],
        None,
        &[("SVCD_CACHE", "0")],
    );
    w.wait_held();
    let store = Store::open(&w.store).unwrap();
    assert_eq!((store.segments(), store.tail()), (0, None));
    assert_eq!(store.unit(), Some((1, -15)));
    drop(store);
    let snap = open_snapshot(&w.store);
    assert_eq!(snap.extent(), (0, None));
    assert_eq!(snap.view_exp(), Some(-15));
    assert_eq!(
        snap.view_timescale(),
        Some(Timescale::new(1, TimescaleUnit::FemtoSeconds))
    );
    assert!(snap.view_exact());
    assert!(snap.time_table().is_empty());
    assert_eq!((snap.reached(), snap.reached_view()), (None, None));
    assert_eq!(snap.to_view(Time::new(490, -9)), 490_000_000);
    assert!(matches!(snap.update().unwrap(), Update::Same));

    w.go();
    let Update::Grew(end) = snap.update().unwrap() else {
        panic!("not grown");
    };
    assert_eq!(end.extent(), (1, None));
    assert_eq!(end.view_exp(), snap.view_exp());
    assert_same_as_fixture(&end, "ramp");
}

#[test]
fn the_time_reached_moves_without_a_step() {
    let Some(gen_path) = ams_gen() else { return };
    // tri sealed at every step, stopped inside the step after the one
    // without values (14.5 us): the open segment is empty
    let mut w = Writer::start_env(
        &gen_path,
        &["tri", "--seal-steps", "1", "--hold-at", "16"],
        None,
        SAVED_AT_SEAL,
    );
    w.wait_held();
    let snap = open_snapshot(&w.store);
    assert_eq!(snap.extent(), (15, None));
    assert_eq!(snap.view_exp(), Some(-12));
    let table = snap.time_table();
    assert_eq!(table, (0..15).map(|k| k * 1_000_000).collect::<Vec<u64>>());
    // (ps) the step without values is not in the table; the run got there
    assert_eq!(snap.reached(), Some(14_500_000));
    assert_eq!(snap.reached_view(), Some(14_500_000));
    assert!(matches!(snap.update().unwrap(), Update::Same));
    w.go();
    let Update::Grew(end) = snap.update().unwrap() else {
        panic!("not grown");
    };
    assert_starts(&shown(&snap), &shown(&end), "held tri");
    assert_same_as_fixture(&end, "tri");
}

#[test]
fn a_running_writer_is_followed_through_unit_changes() {
    let Some(gen_path) = ams_gen() else { return };
    // burst, a step every ms, sealed every 10 ms and at its unit changes
    let mut w = Writer::start(&gen_path, &["burst", "--live", "1"], Some("10ms"));
    let t0 = Instant::now();
    while !svcd::is_store(&w.store) {
        assert!(w.running(), "ams_gen ended: {}", w.stderr());
        assert!(t0.elapsed() < Duration::from_secs(20), "no store");
        std::thread::sleep(Duration::from_millis(2));
    }
    let mut snap = open_snapshot(&w.store);
    let mut seen: Vec<Shown> = vec![shown(&snap)];
    let (mut updates, mut tails, mut loads) = (0, 0, 0);
    let mut exps = vec![snap.view_exp().unwrap()];
    loop {
        let running = w.running();
        match snap.update().unwrap() {
            Update::Same => {}
            Update::Grew(next) => {
                updates += 1;
                if next.extent().1.is_some() {
                    tails += 1;
                }
                let (a, b) = (snap.time_table(), next.time_table());
                assert!(increasing(&b));
                let (ea, eb) = (snap.view_exp().unwrap(), next.view_exp().unwrap());
                assert!(eb <= ea);
                let scale = 10u64.pow((ea - eb) as u32);
                assert!(a.len() <= b.len(), "{snap:?} to {next:?}");
                assert!(a.iter().zip(&b).all(|(x, y)| x * scale == *y));
                assert!(next.reached() >= snap.reached());
                assert!(next.view_exact());
                if *exps.last().unwrap() != eb {
                    exps.push(eb);
                }
                // every few updates the signals are loaded while the
                // writer goes on
                if updates % 4 == 1 {
                    let now = shown(&next);
                    assert_eq!(now.reals.len(), 2);
                    loads += 1;
                    seen.push(now);
                }
                snap = next;
            }
            Update::Replaced => panic!("replaced"),
        }
        if !running {
            // (one more look after the writer has ended)
            if matches!(snap.update().unwrap(), Update::Same) {
                break;
            }
        } else {
            std::thread::sleep(Duration::from_millis(3));
        }
    }
    w.wait_end();
    assert_eq!(snap.extent().1, None, "the run is over");
    assert_same_as_fixture(&snap, "burst");
    assert_eq!(*exps.last().unwrap(), -18);
    assert!(exps.len() <= 2, "{exps:?}");
    assert!(updates > 20, "{updates} updates");
    assert!(tails > 0, "no snapshot had part of the open segment");
    assert!(loads > 5);
    // what was seen on the way is how the finished run starts
    let end = shown(&snap);
    for (i, s) in seen.iter().enumerate() {
        assert_starts(s, &end, &format!("snapshot {i} of {}", seen.len()));
    }
    eprintln!(
        "{updates} updates ({tails} with part of the open segment), {} snapshots \
         checked against the finished run, view units {exps:?}",
        seen.len()
    );
}

#[test]
fn a_segment_being_saved_takes_nothing_away() {
    let Some(gen_path) = ams_gen() else { return };
    // tri sealed every 4 steps, stopped inside step 18: segments 0 .. 3
    // are saved, segment 4 is open with two steps committed
    let mut w = Writer::start_env(
        &gen_path,
        &["tri", "--seal-steps", "4", "--hold-at", "18"],
        None,
        SAVED_AT_SEAL,
    );
    w.wait_held();
    let dir = w.store.clone();
    let aside = dir.with_extension("aside");
    let held = open_snapshot(&dir);
    let (segs, open) = held.extent();
    assert_eq!(segs, 4);
    assert!(open.is_some_and(|b| b > 0));
    // (16 steps: 0 .. 14 us and the one without values; then 15, 16 us)
    assert_eq!(held.time_table().len(), 17);
    assert_eq!(*held.time_table().last().unwrap(), 16_000_000);

    // As if the saver of segment 3 had not finished: its file is not
    // there yet, the open segment is two after the last saved one.  A
    // snapshot taken now covers what is surely there ...
    std::fs::rename(dir.join("000003.seg"), &aside).unwrap();
    let early = open_snapshot(&dir);
    assert_eq!(early.extent(), (3, None));
    assert_eq!(early.time_table().len(), 12);
    assert!(matches!(early.update().unwrap(), Update::Same));
    // ... and takes in the rest when the segment is there
    std::fs::rename(&aside, dir.join("000003.seg")).unwrap();
    let Update::Grew(caught_up) = early.update().unwrap() else {
        panic!("not grown");
    };
    assert_eq!(caught_up.extent(), held.extent());
    assert_eq!(caught_up.time_table(), held.time_table());
    assert_eq!(real_entries(&caught_up), real_entries(&held));
    assert!(matches!(held.update().unwrap(), Update::Same));

    // The run goes on to its end.  As if the saver of segment 4, the one
    // `held` has the open part of, were still at it while later ones are
    // saved: `held` stays what it is, it does not lose its last steps
    w.go();
    std::fs::rename(dir.join("000004.seg"), &aside).unwrap();
    assert!(matches!(held.update().unwrap(), Update::Same));
    assert_eq!(held.time_table().len(), 17);
    // (a snapshot taken now has the first four segments)
    assert_eq!(open_snapshot(&dir).extent(), (4, None));
    std::fs::rename(&aside, dir.join("000004.seg")).unwrap();
    let Update::Grew(end) = held.update().unwrap() else {
        panic!("not grown");
    };
    assert_eq!(end.extent().1, None);
    assert_starts(&shown(&held), &shown(&end), "held tri");
    assert_same_as_fixture(&end, "tri");
}

#[test]
fn a_segment_cut_short_under_a_snapshot_is_noticed() {
    let Some(gen_path) = ams_gen() else { return };
    // ramp in segments of 50 steps, and the same run in segments of 20
    let mut a = Writer::start(&gen_path, &["ramp", "--seal-steps", "50"], None);
    a.wait_end();
    let mut b = Writer::start(&gen_path, &["ramp", "--seal-steps", "20"], None);
    b.wait_end();
    let snap = open_snapshot(&a.store);
    assert_eq!(snap.time_table().len(), 101);
    let reals = real_entries(&snap);
    assert_eq!(reals[0].1.len(), 101);
    // the first segment now ends after 20 steps: all of them steps the
    // snapshot has, but not all it has
    std::fs::copy(b.store.join("000000.seg"), a.store.join("000000.seg")).unwrap();
    let ids: Vec<SignalRef> = reals.iter().map(|r| r.0).collect();
    let e = snap.load_signals(&ids).unwrap_err();
    assert!(
        e.0.ends_with("Sealed(0, 1) has changed since it was read"),
        "{e}"
    );
}

// --- Loading only what a run has gained (Snapshot::since, load_since) ---

/// A signal's changes, reals by their bits (a NaN is not equal to itself)
fn bits_of(s: &Signal) -> Vec<(u32, String)> {
    s.iter_changes()
        .map(|(i, v)| {
            let v = match v {
                SignalValueRef::Real(r) => format!("{:x}", r.to_bits()),
                SignalValueRef::RealSlope(r) => {
                    format!("{:x} {:x} {}", r.level.to_bits(), r.slope.to_bits(), r.age)
                }
                other => format!("{other:?}"),
            };
            (i, v)
        })
        .collect()
}

/// Every signal of a snapshot's hierarchy
fn all_signals(snap: &Snapshot) -> Vec<SignalRef> {
    let h = snap.hierarchy();
    let mut v: Vec<_> = h.all_vars().map(|r| h[r].signal_ref()).collect();
    v.sort();
    v.dedup();
    v
}

/// What a viewer that follows `snap` into `next` holds: `table` and
/// `held` (loaded from `snap`) are made those of `next`, from what `next`
/// has gained if it can be had so (true), else by loading it all (false).
/// Either way they must be what loading `next` gives.
fn follow_by_appending(
    snap: &Snapshot,
    next: &Snapshot,
    table: &mut Vec<u64>,
    held: &mut Vec<Signal>,
    what: &str,
) -> bool {
    let ids = all_signals(next);
    let appended = match next.since(snap, table) {
        Some(since) => {
            assert_eq!(since.redo as usize + 1, table.len(), "{what}");
            table.extend_from_slice(&since.table);
            let pieces = next.load_since(&since, &ids).unwrap();
            assert_eq!(pieces.len(), held.len(), "{what}");
            for (s, p) in held.iter_mut().zip(&pieces) {
                assert!(
                    s.append(p, since.back, since.redo),
                    "{what}: {:?}",
                    s.signal_ref()
                );
            }
            true
        }
        None => {
            *table = next.time_table();
            *held = next.load_signals(&ids).unwrap();
            false
        }
    };
    assert_eq!(*table, next.time_table(), "{what}: time table");
    let whole = next.load_signals(&ids).unwrap();
    for (s, w) in held.iter().zip(&whole) {
        assert_eq!(bits_of(s), bits_of(w), "{what}: {:?}", s.signal_ref());
        assert_eq!(
            format!("{:?}", s.data()),
            format!("{:?}", w.data()),
            "{what}: {:?}",
            s.signal_ref()
        );
    }
    appended
}

#[test]
fn what_a_store_gains_is_loaded_alone() {
    for case in CASES {
        let from = fixture(case);
        let total = Store::open(&from).unwrap().segments();
        let d = tempfile::tempdir().unwrap();
        let dir = d.path().join("s.svcd");
        copy_segments(&from, &dir, 1);
        let mut snap = open_snapshot(&dir);
        let mut table = snap.time_table();
        let mut held = snap.load_signals(&all_signals(&snap)).unwrap();
        let (mut appended, mut unit_changes) = (0, 0);
        for n in 2..=total {
            copy_segments(&from, &dir, n);
            let Update::Grew(next) = snap.update().unwrap() else {
                panic!("{case}: {n} segments: not grown");
            };
            let what = format!("{case}, {n} of {total} segments");
            if follow_by_appending(&snap, &next, &mut table, &mut held, &what) {
                appended += 1;
            } else {
                // only when the view unit changed
                assert_ne!(next.view_exp(), snap.view_exp(), "{what}: loaded again");
                unit_changes += 1;
            }
            snap = next;
        }
        assert_eq!(appended + unit_changes, total.saturating_sub(1), "{case}");
        if total > 2 {
            assert!(appended > 0, "{case}: nothing appended");
        }
        assert_same_as_fixture(&snap, case);
    }
}

#[test]
fn a_running_writer_is_followed_by_appending() {
    let Some(gen_path) = ams_gen() else { return };
    let mut w = Writer::start(&gen_path, &["burst", "--live", "1"], Some("10ms"));
    let t0 = Instant::now();
    while !svcd::is_store(&w.store) {
        assert!(w.running(), "ams_gen ended: {}", w.stderr());
        assert!(t0.elapsed() < Duration::from_secs(20), "no store");
        std::thread::sleep(Duration::from_millis(2));
    }
    let mut snap = open_snapshot(&w.store);
    let mut table = snap.time_table();
    let mut held = snap.load_signals(&all_signals(&snap)).unwrap();
    let (mut appended, mut from_a_tail, mut loaded) = (0, 0, 0);
    loop {
        let running = w.running();
        match snap.update().unwrap() {
            Update::Same => {}
            Update::Grew(next) => {
                let in_tail = snap.extent().1.is_some();
                let what = format!("{snap:?} to {next:?}");
                if follow_by_appending(&snap, &next, &mut table, &mut held, &what) {
                    appended += 1;
                    if in_tail {
                        from_a_tail += 1;
                    }
                } else {
                    loaded += 1;
                }
                snap = next;
            }
            Update::Replaced => panic!("replaced"),
        }
        if !running {
            if matches!(snap.update().unwrap(), Update::Same) {
                break;
            }
        } else {
            std::thread::sleep(Duration::from_millis(3));
        }
    }
    w.wait_end();
    assert_same_as_fixture(&snap, "burst");
    assert!(appended > 10, "{appended} appended, {loaded} loaded again");
    assert!(from_a_tail > 0, "never from part of an open segment");
    // (loaded again: when the view unit changed)
    assert!(loaded <= 3, "{loaded} loaded again");
}
