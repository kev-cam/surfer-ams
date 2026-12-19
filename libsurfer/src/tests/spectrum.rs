//! Spectra (`spectrum`): records recognised by their shape, what they hold
//! at each event, and the waterfall of a time range.  The fixture is built in
//! memory: a record `top.pin` with a carrier, a line spacing, a sequence
//! number and two sets of four lines (`h`, `v`), next to records that look
//! like one but are not.
use std::sync::Arc;

use ecolor::Color32;
use wellen::{
    Encoder, HierarchyBuilder, ScopeType, SignalEncoding, SignalRef, Timescale, TimescaleUnit,
    VarDirection, VarType,
};

use crate::freq_table::Table;
use crate::spectrum::{
    LineOrder, Margins, MarkSeries, PowerColumn, PowerScale, SpectrumHistory, SpectrumMark,
    TableColumn, YAxis, column_values, find_spectra, fmt_hz, fmt_hz4, fmt_seconds, heat, margins,
    margins_text, mark_delta, mark_on, parse_hz, power_columns, power_scale, record_of_field,
    resolve_mark, series_at, spectrum_of, waterfall_image, wrap_deg,
};
use crate::wave_container::{ScopeRef, ScopeRefExt, VariableRef, VariableRefExt, WaveContainer};
use crate::wellen::{BodyResult, LoadSignalPayload, LoadSignalsResult, WellenContainer};

/// The value of one signal at one time
enum V {
    Real(f64),
    Bits(u32),
}

/// What the fixture writes: (time in ns, signal name, value)
type Change = (u64, &'static str, V);

/// The fixture's signals, by full name below `top`
struct Fixture {
    waves: WaveContainer,
}

const LINES: usize = 4;

/// top.pin: freq, df, seq, h[0..4].{i,q}, v[0..4].{i,q}
/// top.cfg: freq only (no df, no lines)
/// top.gap: freq, df and h[0], h[2] (h[1] missing)
fn build(changes: &[Change], end: u64) -> Fixture {
    let mut b = HierarchyBuilder::new(Timescale::new(1, TimescaleUnit::NanoSeconds), None, None);
    let mut names: Vec<(String, SignalRef, SignalEncoding)> = vec![];
    let mut add = |b: &mut HierarchyBuilder, path: String, name: &str, enc: SignalEncoding| {
        let id = b.new_signal(enc);
        let vt = if enc == SignalEncoding::Real {
            VarType::Real
        } else {
            VarType::Integer
        };
        b.add_var(name, vt, VarDirection::Unknown, None, None, None, id);
        names.push((format!("{path}.{name}"), id, enc));
    };
    b.push_scope("top", ScopeType::Module, None);
    b.push_scope("pin", ScopeType::VhdlRecord, None);
    for set in ["h", "v"] {
        for k in 0..LINES {
            let scope = format!("{set}[{k}]");
            b.push_scope(&scope, ScopeType::VhdlRecord, None);
            add(&mut b, format!("pin.{scope}"), "i", SignalEncoding::Real);
            add(&mut b, format!("pin.{scope}"), "q", SignalEncoding::Real);
            b.pop_scope();
        }
    }
    add(&mut b, "pin".into(), "freq", SignalEncoding::Real);
    add(&mut b, "pin".into(), "df", SignalEncoding::Real);
    add(
        &mut b,
        "pin".into(),
        "seq",
        SignalEncoding::BitVector(32.try_into().unwrap()),
    );
    b.pop_scope();
    b.push_scope("cfg", ScopeType::VhdlRecord, None);
    add(&mut b, "cfg".into(), "freq", SignalEncoding::Real);
    b.pop_scope();
    b.push_scope("gap", ScopeType::VhdlRecord, None);
    add(&mut b, "gap".into(), "freq", SignalEncoding::Real);
    add(&mut b, "gap".into(), "df", SignalEncoding::Real);
    for k in [0, 2] {
        let scope = format!("h[{k}]");
        b.push_scope(&scope, ScopeType::VhdlRecord, None);
        add(&mut b, format!("gap.{scope}"), "i", SignalEncoding::Real);
        add(&mut b, format!("gap.{scope}"), "q", SignalEncoding::Real);
        b.pop_scope();
    }
    b.pop_scope();
    b.pop_scope();
    let hierarchy = b.finish();

    let mut e = Encoder::new(&hierarchy);
    let mut now = None;
    for (t, name, v) in changes {
        if now != Some(*t) {
            e.time_change(*t);
            now = Some(*t);
        }
        let (_, id, _) = names
            .iter()
            .find(|(n, ..)| n == name)
            .unwrap_or_else(|| panic!("no signal {name}"));
        match v {
            V::Real(x) => e.real_change(*id, *x).unwrap(),
            V::Bits(x) => e.vcd_value_change(*id, format!("b{x:b}").as_bytes()),
        }
    }
    e.time_change(end);
    let (source, time_table) = e.finish();
    let mut container = WellenContainer::new(Arc::new(hierarchy), None, None);
    assert!(
        container
            .add_body(BodyResult::Local(wellen::viewers::BodyResult {
                source,
                time_table
            }))
            .unwrap()
            .is_none()
    );
    Fixture {
        waves: WaveContainer::Wellen(Box::new(container)),
    }
}

fn load(waves: &mut WaveContainer, vars: &[VariableRef]) {
    let mut cmd = waves.load_variables(vars.iter()).unwrap();
    while let Some(c) = cmd {
        let (signals, from_unique_id, payload) = c.destruct();
        let LoadSignalPayload::Local(mut source, hierarchy) = payload else {
            panic!("a local container")
        };
        let loaded = source.load_signals(&signals, &hierarchy, false);
        let res = LoadSignalsResult::local(source, loaded, from_unique_id);
        cmd = waves.on_signals_loaded(res).unwrap().0;
    }
}

fn scope(s: &str) -> ScopeRef {
    ScopeRef::from_hierarchy_string(s)
}

/// Line k of h: (k + 1, 0); of v: (0, 1).  Power of line k: (k + 1)² + 1.
fn lines_at(t: u64) -> Vec<Change> {
    const H: [(&str, &str); LINES] = [
        ("pin.h[0].i", "pin.h[0].q"),
        ("pin.h[1].i", "pin.h[1].q"),
        ("pin.h[2].i", "pin.h[2].q"),
        ("pin.h[3].i", "pin.h[3].q"),
    ];
    const W: [(&str, &str); LINES] = [
        ("pin.v[0].i", "pin.v[0].q"),
        ("pin.v[1].i", "pin.v[1].q"),
        ("pin.v[2].i", "pin.v[2].q"),
        ("pin.v[3].i", "pin.v[3].q"),
    ];
    let mut c = vec![];
    for k in 0..LINES {
        c.push((t, H[k].0, V::Real((k + 1) as f64)));
        c.push((t, H[k].1, V::Real(0.0)));
        c.push((t, W[k].0, V::Real(0.0)));
        c.push((t, W[k].1, V::Real(1.0)));
    }
    c
}

/// seq 0 at 0 (never written); at 10 ns a spectrum on 100 Hz, 10 Hz apart;
/// at 20 ns nothing on the net; at 30 ns the same lines on 200 Hz with
/// h[0] = (0, 2); the run ends at 40 ns
fn fixture() -> Fixture {
    let mut c: Vec<Change> = vec![
        (0, "pin.seq", V::Bits(0)),
        (0, "pin.freq", V::Real(0.0)),
        (0, "pin.df", V::Real(0.0)),
        (0, "cfg.freq", V::Real(1.0)),
    ];
    c.extend(lines_at(10));
    c.extend([
        (10, "pin.seq", V::Bits(1)),
        (10, "pin.freq", V::Real(100.0)),
        (10, "pin.df", V::Real(10.0)),
        (20, "pin.seq", V::Bits(2)),
        (20, "pin.freq", V::Real(-1.0)),
        (30, "pin.seq", V::Bits(3)),
        (30, "pin.freq", V::Real(200.0)),
        (30, "pin.h[0].i", V::Real(0.0)),
        (30, "pin.h[0].q", V::Real(2.0)),
    ]);
    c.sort_by_key(|(t, ..)| *t);
    build(&c, 40)
}

fn loaded_history(f: &mut Fixture) -> SpectrumHistory {
    let record = spectrum_of(&f.waves, &scope("top.pin")).unwrap();
    assert!(
        SpectrumHistory::build(&f.waves, &record).is_none(),
        "nothing loaded yet"
    );
    load(&mut f.waves, &record.variables());
    SpectrumHistory::build(&f.waves, &record).unwrap()
}

#[test]
fn a_record_is_a_spectrum_by_its_shape() {
    let f = fixture();
    let record = spectrum_of(&f.waves, &scope("top.pin")).expect("top.pin");
    assert_eq!(record.lines(), LINES);
    let sets: Vec<&str> = record.sets.iter().map(|s| s.name.as_str()).collect();
    assert_eq!(sets, ["h", "v"]);
    assert_eq!(record.freq.name, "freq");
    assert_eq!(record.df.name, "df");
    assert_eq!(record.seq.as_ref().map(|v| v.name.as_str()), Some("seq"));
    let (re, im) = &record.sets[1].lines[2];
    assert_eq!(re.full_path_string(), "top.pin.v[2].i");
    assert_eq!(im.full_path_string(), "top.pin.v[2].q");
    // 3 + 2 × 4 × 2
    assert_eq!(record.variables().len(), 19);
    assert_eq!(record.short_name(), "top.pin");

    // no df and no lines; a hole in the lines; a line is not a spectrum
    assert!(spectrum_of(&f.waves, &scope("top.cfg")).is_none());
    assert!(spectrum_of(&f.waves, &scope("top.gap")).is_none());
    assert!(spectrum_of(&f.waves, &scope("top.pin.h[0]")).is_none());

    let found: Vec<String> = find_spectra(&f.waves, 100)
        .iter()
        .map(|r| r.scope.to_string())
        .collect();
    assert_eq!(found, ["top.pin"]);
    assert!(find_spectra(&f.waves, 0).is_empty());
}

#[test]
fn what_the_record_holds_at_each_event() {
    let mut f = fixture();
    let h = loaded_history(&mut f);
    assert_eq!(h.n, LINES);
    assert_eq!(h.set_names, ["h", "v"]);
    assert_eq!(h.times, [0, 10, 20, 30]);

    // before the first event, and seq = 0: nothing
    assert_eq!(h.event_at(0), Some(0));
    assert!(h.silent(0));
    // the spectrum on 100 Hz
    let e = h.event_at(15).unwrap();
    assert_eq!(e, 1);
    assert!(!h.silent(e));
    let freqs: Vec<f64> = (0..LINES)
        .map(|k| h.line_freq(e, k, LineOrder::Fft))
        .collect();
    assert_eq!(freqs, [100.0, 110.0, 80.0, 90.0]);
    let freqs: Vec<f64> = (0..LINES)
        .map(|k| h.line_freq(e, k, LineOrder::Natural))
        .collect();
    assert_eq!(freqs, [100.0, 110.0, 120.0, 130.0]);
    assert_eq!(h.line_power(e, Some(0), 2), 9.0);
    assert_eq!(h.line_power(e, Some(1), 2), 1.0);
    assert_eq!(h.line_power(e, None, 2), 10.0);
    assert_eq!(h.total_power(e), 2.0 + 5.0 + 10.0 + 17.0);
    // a carrier below 0: nothing on the net
    assert!(h.silent(h.event_at(25).unwrap()));
    // on 200 Hz, h[0] changed, the rest as they were
    let e = h.event_at(1000).unwrap();
    assert_eq!(e, 3);
    assert_eq!(h.line_freq(e, 0, LineOrder::Fft), 200.0);
    assert_eq!(h.line_power(e, None, 0), 4.0 + 1.0);
    assert_eq!(h.line_power(e, None, 3), 17.0);

    assert_eq!(h.events_in(10, 30), 1..4);
    assert_eq!(h.events_in(11, 29), 2..3);
    assert_eq!(h.events_in(31, 39), 4..4);
}

#[test]
fn the_power_row_has_the_most_of_each_pixel() {
    let mut f = fixture();
    let h = loaded_history(&mut f);
    // (silent, 34 W on 100 Hz, silent, 37 W on 200 Hz)
    assert!(h.total[0].is_nan() && h.total[2].is_nan());
    assert_eq!(h.total[1], 34.0);
    assert_eq!(h.total[3], 37.0);
    assert_eq!(h.total_range(), Some((34.0, 37.0)));
    let (lo, hi) = power_scale(&h);
    // (6 dB below the weakest: it shows as a bar; 1 dB above the strongest)
    assert!((lo - (PowerScale::Dbm.of(34.0) - 6.0)).abs() < 1e-9);
    assert!((hi - (PowerScale::Dbm.of(37.0) + 1.0)).abs() < 1e-9);

    let powers = |cols: Vec<PowerColumn>| cols.iter().map(|c| c.power).collect::<Vec<_>>();
    // 5 ticks a pixel: each event where it is in force, nothing where the
    // net is silent
    let fine = power_columns(&h, |px| (px * 5.0) as u64, 8.0, 40);
    assert_eq!(
        fine.iter().map(|c| c.px).collect::<Vec<_>>(),
        (0..8).map(|i| i as f32).collect::<Vec<_>>()
    );
    assert_eq!(
        powers(fine),
        [
            None,
            None,
            Some(34.0),
            Some(34.0),
            None,
            None,
            Some(37.0),
            Some(37.0)
        ]
    );
    // 20 ticks a pixel: the most of the events in it, a short burst kept
    assert_eq!(
        powers(power_columns(&h, |px| (px * 20.0) as u64, 2.0, 40)),
        [Some(34.0), Some(37.0)]
    );
    // nothing after the end of the data
    assert_eq!(power_columns(&h, |px| (px * 20.0) as u64, 4.0, 40).len(), 3);
    // a field of the record is in it; the record itself, another scope's
    // field are not
    let wc = &f.waves;
    let field = VariableRef::from_hierarchy_string("top.pin.freq");
    assert_eq!(record_of_field(wc, &field).unwrap().scope, scope("top.pin"));
    assert!(record_of_field(wc, &VariableRef::from_hierarchy_string("top.cfg.freq")).is_none());
}

#[test]
fn the_waterfall_has_a_row_per_slice_of_time() {
    let mut f = fixture();
    let h = loaded_history(&mut f);
    let (image, (f0, f1), peak) =
        waterfall_image(&h, (0, 40), 4, LineOrder::Fft, PowerScale::Dbm, 80.0, 1000).unwrap();
    // lines from 80 to 210 Hz, 10 Hz apart, and half a spacing round them
    assert_eq!((f0, f1), (75.0, 215.0));
    assert_eq!(image.size, [14, 4]);
    // 17 W
    assert!(
        (peak - 10.0 * (17.0f64 / 1e-3).log10()).abs() < 1e-9,
        "{peak}"
    );
    let lit = |row: usize| {
        (0..14)
            .filter(|&c| image.pixels[row * 14 + c] != Color32::TRANSPARENT)
            .collect::<Vec<_>>()
    };
    // 0..10: not written; 10..20: 80..110 Hz; 20..30: silent; 30..40: 180..210 Hz
    assert!(lit(0).is_empty());
    assert_eq!(lit(1), [0, 1, 2, 3]);
    assert!(lit(2).is_empty());
    assert_eq!(lit(3), [10, 11, 12, 13]);
    // the peak is the brightest: line 3 (17 W), at 90 Hz in FFT order
    assert_eq!(image.pixels[14 + 1], heat(1.0));
    assert_ne!(image.pixels[14 + 3], heat(1.0));

    // two rows per event, and a row per 40 ns: the most of what is in it
    let (image, ..) =
        waterfall_image(&h, (0, 40), 8, LineOrder::Fft, PowerScale::Dbm, 80.0, 1000).unwrap();
    assert_eq!(image.size, [14, 8]);
    let lit_rows: Vec<usize> = (0..8)
        .filter(|&r| (0..14).any(|c| image.pixels[r * 14 + c] != Color32::TRANSPARENT))
        .collect();
    // 10..20 ns and 30..40 ns, all of each: an event is in force up to the next
    assert_eq!(lit_rows, [2, 3, 6, 7]);
    // 3 rows over 0..40: 10..20 ns is in rows 0 and 1, 30..40 ns in row 2
    let (image, ..) =
        waterfall_image(&h, (0, 40), 3, LineOrder::Fft, PowerScale::Dbm, 80.0, 1000).unwrap();
    let lit_rows: Vec<usize> = (0..3)
        .filter(|&r| (0..14).any(|c| image.pixels[r * 14 + c] != Color32::TRANSPARENT))
        .collect();
    assert_eq!(lit_rows, [0, 1, 2]);
    let (image, ..) =
        waterfall_image(&h, (0, 40), 1, LineOrder::Fft, PowerScale::Dbm, 80.0, 1000).unwrap();
    let lit: Vec<usize> = (0..14)
        .filter(|&c| image.pixels[c] != Color32::TRANSPARENT)
        .collect();
    assert_eq!(lit, [0, 1, 2, 3, 10, 11, 12, 13]);

    // nothing on the net in 20..30
    assert!(
        waterfall_image(&h, (21, 29), 4, LineOrder::Fft, PowerScale::Dbm, 80.0, 1000).is_none()
    );
    // in force from before the range
    assert!(
        waterfall_image(&h, (12, 18), 4, LineOrder::Fft, PowerScale::Dbm, 80.0, 1000).is_some()
    );
}

#[test]
fn scales_orders_and_labels() {
    assert!((PowerScale::Dbm.of(1e-3) - 0.0).abs() < 1e-12);
    assert!((PowerScale::Dbm.of(1.0) - 30.0).abs() < 1e-12);
    assert!((PowerScale::Db.of(100.0) - 20.0).abs() < 1e-12);
    assert_eq!(PowerScale::Magnitude.of(9.0), 3.0);
    assert!(PowerScale::Dbm.of(0.0).is_finite());
    assert_eq!(LineOrder::Fft.offset(0, 64), 0);
    assert_eq!(LineOrder::Fft.offset(31, 64), 31);
    assert_eq!(LineOrder::Fft.offset(32, 64), -32);
    assert_eq!(LineOrder::Fft.offset(63, 64), -1);
    assert_eq!(LineOrder::Natural.offset(63, 64), 63);
    assert_eq!(LineOrder::Fft.offset(0, 1), 0);
    assert_eq!(fmt_hz(2.402e9), "2.402 GHz");
    assert_eq!(fmt_hz(500e3), "500 kHz");
    assert_eq!(fmt_hz(-250e3), "-250 kHz");
    assert_eq!(fmt_hz(12.0), "12 Hz");
    assert_eq!(fmt_seconds(298.421517357e-6), "298.4215 µs");
    assert_eq!(fmt_seconds(0.0), "0 s");
    assert_eq!(fmt_seconds(2e-6), "2 µs");
    assert_eq!(fmt_seconds(1.5), "1.5 s");
    assert_eq!(heat(0.0), Color32::from_rgb(68, 1, 84));
    assert_eq!(heat(1.0), Color32::from_rgb(253, 231, 37));
}

#[test]
fn frequencies_parse() {
    assert_eq!(parse_hz("2.402GHz"), Some(2.402e9));
    assert_eq!(parse_hz("159k"), Some(159e3));
    assert_eq!(parse_hz("1e6"), Some(1e6));
    assert_eq!(parse_hz("10 MHz"), Some(10e6));
    assert_eq!(parse_hz("5µHz"), Some(5e-6));
    assert_eq!(parse_hz("0"), Some(0.0));
    assert_eq!(parse_hz("GHz"), None);
    assert_eq!(parse_hz("fast"), None);
    assert_eq!(parse_hz(""), None);
}

#[test]
fn marks_take_the_nearest_line_or_the_value_on_a_curve() {
    let lines = [[1.0, -50.0], [2.0, -80.0], [3.0, -65.0]];
    let curve = [[1.0, 0.0], [3.0, -20.0]];
    let s = [
        MarkSeries {
            name: "lines",
            points: &lines,
            stems: true,
        },
        MarkSeries {
            name: "curve",
            points: &curve,
            stems: false,
        },
    ];
    // a spectrum's lines: the nearest (half way: the lower)
    assert_eq!(mark_on(&s[0], 2.4), Some([2.0, -80.0]));
    assert_eq!(mark_on(&s[0], 1.5), Some([1.0, -50.0]));
    assert_eq!(mark_on(&s[0], 9.0), Some([3.0, -65.0]));
    // a curve: between its points, none off its ends
    assert_eq!(mark_on(&s[1], 2.0), Some([2.0, -10.0]));
    assert_eq!(mark_on(&s[1], 1.0), Some([1.0, 0.0]));
    assert_eq!(mark_on(&s[1], 3.5), None);
    // the series named, else the nearest point in x, then the highest
    assert_eq!(
        resolve_mark(&s, 2.4, Some("lines")),
        Some(("lines", [2.0, -80.0]))
    );
    assert_eq!(resolve_mark(&s, 2.4, None), Some(("curve", [2.4, -14.0])));
    assert_eq!(resolve_mark(&s, 1.0, None), Some(("curve", [1.0, 0.0])));
    assert_eq!(
        resolve_mark(&s, 1.0, Some("gone")),
        Some(("curve", [1.0, 0.0]))
    );
    // a click: the series whose value there is nearest
    assert_eq!(series_at(&s, 2.0, -70.0).as_deref(), Some("lines"));
    assert_eq!(series_at(&s, 2.0, -5.0).as_deref(), Some("curve"));
}

#[test]
fn the_readout_between_the_marks() {
    let (db, power) = (PowerScale::Db, YAxis::Power);
    assert_eq!(
        mark_delta(
            (2.4015e9, -50.0),
            (2.4025e9, -80.0),
            PowerScale::Dbm,
            power,
            false
        ),
        "Δf 1 MHz  Δ -30.00 dB"
    );
    assert_eq!(
        mark_delta((1e6, -3.0), (10e6, -23.0), db, power, true),
        "Δf 9 MHz  ×10.0000  Δ -20.00 dB  -20.00 dB/dec"
    );
    assert_eq!(
        mark_delta((2e6, 1.0), (1e6, 0.5), PowerScale::Magnitude, power, false),
        "Δf -1 MHz  Δ -0.5000  B/A 0.5000"
    );
    assert_eq!(
        mark_delta((1e3, -10.0), (1e5, -80.0), db, YAxis::Phase, true),
        "Δf 99 kHz  ×100.0000  Δ -70.00°"
    );
    // kept in the state file
    let m = SpectrumMark {
        hz: 2.402e9,
        series: Some("top.pin".into()),
    };
    let back: SpectrumMark = ron::from_str(&ron::to_string(&m).unwrap()).unwrap();
    assert_eq!(back, m);
}

// --- Bode: ratios and margins ---

/// T(f) = 1000 / ((1 + jf/1k)(1 + jf/1M)(1 + jf/10M)): the loop of
/// examples/spice/vacask/loop.sim, as (dB, degrees)
fn three_poles(f: f64) -> (f64, f64) {
    let poles = [1e3, 1e6, 1e7];
    let db = 60.0
        - poles
            .iter()
            .map(|p| 10.0 * (1.0 + (f / p).powi(2)).log10())
            .sum::<f64>();
    let deg = -poles
        .iter()
        .map(|p| (f / p).atan().to_degrees())
        .sum::<f64>();
    (db, deg)
}

/// Its margins, solved to the last digit: (crossover Hz, phase margin °),
/// (-180° Hz, gain margin dB)
fn three_poles_margins() -> ((f64, f64), (f64, f64)) {
    let solve = |g: &dyn Fn(f64) -> f64| {
        let (mut a, mut b) = (1e3f64, 1e9f64);
        for _ in 0..200 {
            let m = (a * b).sqrt();
            if (g(a) > 0.0) == (g(m) > 0.0) {
                a = m;
            } else {
                b = m;
            }
        }
        (a * b).sqrt()
    };
    let fc = solve(&|f| three_poles(f).0);
    let f180 = solve(&|f| three_poles(f).1 + 180.0);
    (
        (fc, 180.0 + three_poles(fc).1),
        (f180, -three_poles(f180).0),
    )
}

fn near(a: f64, b: f64, tol: f64) -> bool {
    (a - b).abs() <= tol
}

#[test]
fn margins_of_a_sampled_loop_gain() {
    // 20 points a decade from 10 Hz to 100 MHz, as loop.sim sweeps
    let freq: Vec<f64> = (0..=140)
        .map(|k| 10f64.powf(1.0 + f64::from(k) / 20.0))
        .collect();
    let db: Vec<f64> = freq.iter().map(|&f| three_poles(f).0).collect();
    let deg: Vec<f64> = freq.iter().map(|&f| three_poles(f).1).collect();
    let m = margins(&freq, &db, &deg);
    let ((fc, pm), (f180, gm)) = three_poles_margins();
    assert_eq!(
        (m.crossovers.len(), m.phase_crossovers.len()),
        (1, 1),
        "{m:?}"
    );
    let (c, p) = (m.crossovers[0], m.phase_crossovers[0]);
    assert!(
        near(c.0 / fc, 1.0, 2e-3) && near(c.1, pm, 0.1),
        "{c:?} vs {fc} {pm}"
    );
    assert!(
        near(p.0 / f180, 1.0, 2e-3) && near(p.1, gm, 0.05),
        "{p:?} vs {f180} {gm}"
    );
    assert!(near(pm, 47.477, 1e-3) && near(gm, 20.837, 1e-3));
    assert_eq!(
        [fmt_hz4(c.0), fmt_hz4(p.0), fmt_hz4(5.0), fmt_hz4(12.5e3)],
        ["784.2 kHz", "3.164 MHz", "5.000 Hz", "12.50 kHz"]
    );
    assert_eq!(
        margins_text(&m),
        format!(
            "0 dB at {}, phase margin {:.1}°; -180° at {}, gain margin {:.1} dB",
            fmt_hz4(c.0),
            c.1,
            fmt_hz4(p.0),
            p.1
        )
    );
}

#[test]
fn margins_count_a_point_on_the_level_once_and_wrap() {
    // 0 dB exactly at the middle point, -180° exactly at the last
    let m = margins(
        &[1.0, 10.0, 100.0],
        &[20.0, 0.0, -20.0],
        &[-90.0, -135.0, -180.0],
    );
    assert_eq!(m.crossovers, vec![(10.0, 45.0)]);
    assert_eq!(m.phase_crossovers, vec![(100.0, 20.0)]);
    // the same loop a turn lower: the same margins
    let m2 = margins(
        &[1.0, 10.0, 100.0],
        &[20.0, 0.0, -20.0],
        &[-450.0, -495.0, -540.0],
    );
    assert_eq!(m2, m);
    // a phase that falls through -180° and -540°: two gain margins
    let m3 = margins(&[1.0, 10.0], &[0.0 - 1.0, -2.0], &[0.0, -720.0]);
    assert_eq!(m3.phase_crossovers.len(), 2);
    assert!(near(m3.phase_crossovers[0].0, 10f64.powf(0.25), 1e-12));
    // nothing crosses
    let none = margins(&[1.0, 10.0], &[-3.0, -6.0], &[-10.0, -20.0]);
    assert_eq!(none, Margins::default());
    assert_eq!(
        margins_text(&none),
        "no 0 dB crossing; the phase does not reach -180°"
    );
    // (−180, 180]
    assert_eq!(
        [
            wrap_deg(180.0),
            wrap_deg(-180.0),
            wrap_deg(540.0),
            wrap_deg(-190.0)
        ],
        [180.0, 180.0, 180.0, 170.0]
    );
}

fn loop_table() -> Table {
    let path = project_root::get_project_root()
        .unwrap()
        .join("examples/spice/vacask/loop1.raw");
    Table::parse(&std::fs::read(&path).unwrap(), "loop1.raw").unwrap()
}

fn loop_gain() -> TableColumn {
    TableColumn {
        table: "loop1.raw".to_string(),
        plot: 0,
        column: "o".to_string(),
        over: Some("f".to_string()),
        negate: true,
    }
}

// VACASK's AC of loop.sim: -V(o)/V(f) is the loop gain, and its margins
// are the circuit's
#[test]
fn the_loop_gain_of_an_injection() {
    let t = loop_table();
    let plot = &t.plots[0];
    let c = loop_gain();
    assert_eq!(c.name(), "-o/f");
    assert_eq!(c.label(1), "-o/f (loop1.raw)");
    let v = column_values(plot, &c).unwrap();
    let phase = v.phase.unwrap();
    for (k, &f) in plot.freq.iter().enumerate() {
        let (db, deg) = three_poles(f);
        assert!(near(10.0 * v.power[k].log10(), db, 1e-6), "{f} Hz");
        assert!(near(wrap_deg(phase[k] - deg), 0.0, 1e-6), "{f} Hz");
    }
    let db: Vec<f64> = v.power.iter().map(|p| 10.0 * p.log10()).collect();
    let m = margins(&plot.freq, &db, &crate::freq_table::unwrap_deg(&phase));
    let ((fc, pm), (f180, gm)) = three_poles_margins();
    assert!(near(m.crossovers[0].0 / fc, 1.0, 2e-3) && near(m.crossovers[0].1, pm, 0.1));
    assert!(near(m.phase_crossovers[0].0 / f180, 1.0, 2e-3));
    assert!(near(m.phase_crossovers[0].1, gm, 0.05));

    // Y/X without the sign: half a turn away
    let plain = TableColumn {
        negate: false,
        ..loop_gain()
    };
    let p = column_values(plot, &plain).unwrap();
    assert_eq!(p.power, v.power);
    assert!(near(
        wrap_deg(p.phase.unwrap()[0] - phase[0] - 180.0),
        0.0,
        1e-9
    ));
    // a column that is not there
    let gone = TableColumn {
        over: Some("nothing".to_string()),
        ..loop_gain()
    };
    assert_eq!(
        column_values(plot, &gone),
        Err("no column nothing".to_string())
    );
}

// A noise density has no amplitude: no ratio of it
#[test]
fn no_ratio_of_a_density() {
    let path = project_root::get_project_root()
        .unwrap()
        .join("examples/spice/vacask/noise1.raw");
    let t = Table::parse(&std::fs::read(&path).unwrap(), "noise1.raw").unwrap();
    let plot = &t.plots[0];
    let names: Vec<&str> = plot.columns.iter().map(|c| c.name.as_str()).collect();
    let c = TableColumn {
        table: "noise1.raw".to_string(),
        plot: 0,
        column: names[0].to_string(),
        over: Some(names[1].to_string()),
        negate: false,
    };
    let e = column_values(plot, &c).unwrap_err();
    assert!(e.contains("power spectral density"), "{e}");
}
