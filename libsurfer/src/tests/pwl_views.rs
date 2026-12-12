//! The logic and stat-sim views of real signals (`pwl_views`): the same
//! levels and slopes as an analog row, shown as 0/1/x with the edges where
//! the line crosses the thresholds, or as stat-sim probabilities with the
//! spans where the data is not stable marked.

use wellen::{Timescale, TimescaleUnit};

use super::analog_slope::{Ev, cache_of_events, loaded_waves, real_waves, var};
use crate::displayed_item::{AnalogSettings, AnalogView};
use crate::pwl_views::{
    Logic, LogicChange, classify, logic_changes, logic_thresholds, statsim_columns,
    statsim_siblings,
};

fn ns() -> Timescale {
    Timescale::new(1, TimescaleUnit::NanoSeconds)
}

/// One pixel per `ticks` ticks
fn per_pixel(ticks: u64) -> impl Fn(f64) -> u64 {
    move |px: f64| (px.max(0.0) * ticks as f64) as u64
}

fn values(changes: &[LogicChange]) -> Vec<(f32, Logic, bool)> {
    changes.iter().map(|c| (c.px, c.value, c.glitch)).collect()
}

#[test]
fn classify_by_thresholds() {
    assert_eq!(classify(0.0, 0.3, 0.7), Logic::Low);
    assert_eq!(classify(0.3, 0.3, 0.7), Logic::Low);
    assert_eq!(classify(0.5, 0.3, 0.7), Logic::Mid);
    assert_eq!(classify(0.7, 0.3, 0.7), Logic::High);
    assert_eq!(classify(f64::NAN, 0.3, 0.7), Logic::Undef);
    assert_eq!(
        classify(surfer_translation_types::NAN_UNRECORDED, 0.3, 0.7),
        Logic::Unrecorded
    );
    // one threshold: 1 from it on
    assert_eq!(classify(0.5, 0.5, 0.5), Logic::High);
    assert_eq!(classify(0.49, 0.5, 0.5), Logic::Low);
}

#[test]
fn edges_where_the_ramp_crosses() {
    // 0, a ramp from 100 ns to 1 at 200 ns, 1 from there; one pixel per ns
    let cache = cache_of_events(
        ns(),
        &[
            (0, Ev::Level(0.0)),
            (100, Ev::Slope(0.0, 1e7)),
            (200, Ev::Level(1.0)),
        ],
        None,
    );
    let thresholds = logic_thresholds(&AnalogSettings::default(), &cache);
    assert!((thresholds.0 - 0.3).abs() < 1e-12 && (thresholds.1 - 0.7).abs() < 1e-12);
    let changes = logic_changes(&cache, thresholds, per_pixel(1), 300.0, 300);
    let v = values(&changes);
    assert_eq!(v.len(), 4, "{v:?}");
    assert_eq!(v[0], (0.0, Logic::Low, false));
    // the crossings of 0.3 and 0.7: at 130 and 170 ns, not at the events
    assert_eq!(v[1].1, Logic::Mid);
    assert!((v[1].0 - 130.0).abs() <= 1.0, "{v:?}");
    assert_eq!(v[2].1, Logic::High);
    assert!((v[2].0 - 170.0).abs() <= 1.0, "{v:?}");
    assert_eq!(v[3], (300.0, Logic::High, false));

    // thresholds of the user's: one at 0.5 is crossed at 150 ns
    let changes = logic_changes(&cache, (0.5, 0.5), per_pixel(1), 300.0, 300);
    let v = values(&changes);
    assert_eq!(v.len(), 3, "{v:?}");
    assert_eq!(v[1].1, Logic::High);
    assert!((v[1].0 - 150.0).abs() <= 1.0, "{v:?}");
}

#[test]
fn a_glitch_inside_a_pixel_is_kept() {
    // a pulse of 2 ns, drawn 10 ns to the pixel: the pixel starts and ends
    // at 0, and has an edge
    let cache = cache_of_events(
        ns(),
        &[
            (0, Ev::Level(0.0)),
            (53, Ev::Level(1.0)),
            (55, Ev::Level(0.0)),
            (100, Ev::Level(0.0)),
        ],
        None,
    );
    let changes = logic_changes(&cache, (0.3, 0.7), per_pixel(10), 10.0, 100);
    let v = values(&changes);
    assert_eq!(
        v,
        vec![
            (0.0, Logic::Low, false),
            (5.0, Logic::Low, true),
            (10.0, Logic::Low, false)
        ]
    );
}

#[test]
fn a_flat_signal_has_thresholds_of_0_to_1() {
    let cache = cache_of_events(ns(), &[(0, Ev::Level(0.0)), (10, Ev::Level(0.0))], None);
    let thresholds = logic_thresholds(&AnalogSettings::default(), &cache);
    let changes = logic_changes(&cache, thresholds, per_pixel(1), 10.0, 10);
    assert!(changes.iter().all(|c| c.value == Logic::Low), "{changes:?}");
}

/// A stat-sim record in `top`: a clean 1 -> 0 transition as ramps from 100
/// to 200 ns, then an invalid spike (px = 0.5) from 300 to 310 ns
fn record() -> [(&'static str, Vec<(u64, Ev)>); 3] {
    [
        (
            "p0",
            vec![
                (0, Ev::Level(0.0)),
                (100, Ev::Slope(0.0, 1e7)),
                (200, Ev::Level(1.0)),
                (300, Ev::Level(0.5)),
                (310, Ev::Level(1.0)),
            ],
        ),
        (
            "px",
            vec![
                (0, Ev::Level(0.0)),
                (300, Ev::Level(0.5)),
                (310, Ev::Level(0.0)),
            ],
        ),
        (
            "p1",
            vec![
                (0, Ev::Level(1.0)),
                (100, Ev::Slope(1.0, -1e7)),
                (200, Ev::Level(0.0)),
            ],
        ),
    ]
}

#[test]
fn statsim_fields_are_found_beside_the_signal() {
    let record = record();
    let traces: Vec<_> = record.iter().map(|(n, e)| (*n, &e[..])).collect();
    let waves = real_waves(ns(), &traces, Some(400));
    for name in ["p0", "p1", "px"] {
        let fields = statsim_siblings(&waves, &var(name)).expect("a stat-sim field");
        let names: Vec<_> = fields.iter().map(|f| f.name.as_str()).collect();
        assert_eq!(names, ["p0", "px", "p1"]);
    }
    // not a field of such a record
    let waves = real_waves(
        ns(),
        &[
            ("p0", &[(0, Ev::Level(0.0))]),
            ("x", &[(0, Ev::Level(0.0))]),
        ],
        None,
    );
    assert!(statsim_siblings(&waves, &var("p0")).is_none());
    assert!(statsim_siblings(&waves, &var("x")).is_none());
}

#[test]
fn statsim_columns_mark_ramps_and_invalid_data() {
    let record = record();
    let traces: Vec<_> = record.iter().map(|(n, e)| (*n, &e[..])).collect();
    let waves = loaded_waves(ns(), &traces, Some(400));
    let fields = statsim_siblings(&waves, &var("p0")).unwrap();
    // 10 ns to the pixel
    let columns = statsim_columns(&waves, &fields, per_pixel(10), 40.0, 400);
    assert_eq!(columns.len(), 40);
    let at = |px: usize| columns[px];

    // a clean 1, stable
    assert_eq!(at(5).p, [0.0, 0.0, 1.0]);
    assert!(!at(5).hazard());
    // on the ramp: the values on it, not stable
    assert!(at(15).ramping && !at(15).invalid);
    assert!((at(15).p[0] - 0.6).abs() < 0.11 && (at(15).p[2] - 0.4).abs() < 0.11);
    // the pixel holding the start of the ramp is not stable either
    assert!(at(10).ramping);
    // a clean 0 after it
    assert_eq!(at(25).p, [1.0, 0.0, 0.0]);
    assert!(!at(25).hazard());
    // invalid data
    assert!(at(30).invalid && at(30).hazard());
    assert_eq!(at(30).p, [0.5, 0.5, 0.0]);
    assert!(!at(35).hazard());
}

#[test]
fn statsim_spike_inside_a_pixel_is_marked() {
    // px is 0 at both ends of a 100 ns pixel, 0.5 from 350 to 360 ns inside
    // it; a ramp of p1 from 520 to 540 ns inside the next but one
    let p0: &[(u64, Ev)] = &[(0, Ev::Level(0.0)), (350, Ev::Level(0.0))];
    let px: &[(u64, Ev)] = &[
        (0, Ev::Level(0.0)),
        (350, Ev::Level(0.5)),
        (360, Ev::Level(0.0)),
    ];
    let p1: &[(u64, Ev)] = &[
        (0, Ev::Level(1.0)),
        (350, Ev::Level(0.5)),
        (360, Ev::Level(1.0)),
        (520, Ev::Slope(1.0, -1e6)),
        (540, Ev::Level(1.0)),
    ];
    let waves = loaded_waves(ns(), &[("p0", p0), ("px", px), ("p1", p1)], Some(700));
    let fields = statsim_siblings(&waves, &var("px")).unwrap();
    let columns = statsim_columns(&waves, &fields, per_pixel(100), 7.0, 700);
    assert_eq!(columns[3].p, [0.0, 0.0, 1.0]);
    assert!(columns[3].invalid && !columns[3].ramping, "{columns:?}");
    assert_eq!(columns[5].p, [0.0, 0.0, 1.0]);
    assert!(columns[5].ramping && !columns[5].invalid, "{columns:?}");
    for i in [0, 1, 2, 4, 6] {
        assert!(!columns[i].hazard(), "{i}: {columns:?}");
    }
}

#[test]
fn saved_settings_without_a_view_are_voltage() {
    let settings: AnalogSettings =
        ron::from_str("(render_style: Step, y_axis_scale: Viewport)").unwrap();
    assert_eq!(settings.view, AnalogView::Voltage);
    assert_eq!(settings.logic_thresholds, None);
    let settings: AnalogSettings = ron::from_str(
        "(render_style: Step, y_axis_scale: Global, view: Logic, logic_thresholds: Some((0.2, 0.8)))",
    )
    .unwrap();
    assert_eq!(settings.view, AnalogView::Logic);
    assert_eq!(settings.logic_thresholds, Some((0.2, 0.8)));
}
