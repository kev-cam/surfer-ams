//! Hazard marks at clock edges in the stat-sim view (`pwl_views`), on
//! stat-sim's CDC testbench (examples/svcd/statsim-cdc.svcd, units 1 fs):
//! clk.p1 a step up at 3 ns and at 8 ns; d steps at 6 ns and at 8 ns, the
//! second with the clock (the setup violation); q is invalid (px 1) until
//! it resolves from 3 ns on, and its px ramps again from 8 ns (the invalid
//! capture).  And a long run of a fast clock, zoomed out (`zoomed_out`).
use std::time::{Duration, Instant};

use camino::Utf8PathBuf;
use test_log::test;

use crate::VisibleItemIndex;
use crate::displayed_item::{AnalogView, DisplayedFieldRef, DisplayedItem};
use crate::drawing_canvas::DrawingCommands;
use crate::message::MessageTarget;
use crate::pwl_views::{is_clock_name, statsim_hazard_at, statsim_siblings};
use crate::tests::analog_slope::program::frame;
use crate::tests::svcd_diff::runtime;
use crate::wave_container::{VariableRef, VariableRefExt};
use crate::{CachedDrawData, Message, StartupParams, SystemState, WaveSource};

const NS: u64 = 1_000_000;

fn load(rows: &[(&str, AnalogView)]) -> SystemState {
    let path = project_root::get_project_root()
        .unwrap()
        .join("examples/svcd/statsim-cdc.svcd");
    load_file(path, "statsim_cdc_tb", rows)
}

/// `path` with the rows `rows` (names in scope `top`), each in its view; a
/// name ending in `!clock` is a digital row in the clock format
fn load_file(path: std::path::PathBuf, top: &str, rows: &[(&str, AnalogView)]) -> SystemState {
    let mut state = SystemState::new_default_config()
        .unwrap()
        .with_params(StartupParams {
            waves: Some(WaveSource::File(Utf8PathBuf::from_path_buf(path).unwrap())),
            ..Default::default()
        });
    let wait = |state: &mut SystemState| {
        let start = Instant::now();
        while !(state.waves_fully_loaded() && state.batch_commands_completed()) {
            state.handle_async_messages();
            state.handle_batch_commands();
            assert!(start.elapsed() < Duration::from_secs(10), "load timed out");
            std::thread::sleep(Duration::from_millis(1));
        }
    };
    wait(&mut state);
    let name_of = |n: &str| n.trim_end_matches("!clock").to_string();
    state.update(Message::AddVariables(
        rows.iter()
            .map(|(name, _)| {
                VariableRef::from_hierarchy_string(&format!("{top}.{}", name_of(name)))
            })
            .collect(),
    ));
    for (i, (name, view)) in rows.iter().enumerate() {
        if name.ends_with("!clock") {
            let item = state
                .user
                .waves
                .as_ref()
                .unwrap()
                .items_tree
                .get_visible(VisibleItemIndex(i))
                .unwrap()
                .item_ref;
            state.update(Message::VariableFormatChange(
                MessageTarget::Explicit(DisplayedFieldRef {
                    item,
                    field: vec![],
                }),
                String::from("Clock"),
            ));
        } else {
            state.update(Message::SetAnalogView(
                MessageTarget::Explicit(VisibleItemIndex(i)),
                *view,
            ));
        }
    }
    wait(&mut state);
    state
}

fn var(name: &str) -> VariableRef {
    VariableRef::from_hierarchy_string(&format!("statsim_cdc_tb.{name}"))
}

/// The hazard marks (pixels) of each stat-sim row, by its record, once
/// every row is drawn
fn marks(state: &mut SystemState) -> Vec<(String, Vec<f32>)> {
    let start = Instant::now();
    loop {
        frame(state);
        let rows = {
            let waves = state.user.waves.as_ref().unwrap();
            let draw_data = state.draw_data.borrow();
            let commands = match draw_data.first() {
                Some(Some(CachedDrawData::WaveDrawData(data))) => Some(&data.draw_commands),
                _ => None,
            };
            let mut rows: Vec<_> = commands
                .into_iter()
                .flatten()
                .filter_map(|(field, c)| match c {
                    DrawingCommands::StatSim(s) if !s.loading => {
                        let DisplayedItem::Variable(v) = waves.displayed_items.get(&field.item)?
                        else {
                            return None;
                        };
                        Some((v.variable_ref.path.strs.join("."), s.hazard_edges.clone()))
                    }
                    _ => None,
                })
                .collect();
            rows.sort_by(|a, b| a.0.cmp(&b.0));
            rows
        };
        let statsim_rows = state
            .user
            .waves
            .as_ref()
            .unwrap()
            .displayed_items
            .values()
            .filter(|i| {
                matches!(i, DisplayedItem::Variable(v)
                    if v.analog.as_ref().is_some_and(|a| a.settings.view == AnalogView::StatSim))
            })
            .count();
        if rows.len() == statsim_rows && state.analog_caches_ready() {
            return rows;
        }
        assert!(
            start.elapsed() < Duration::from_secs(20),
            "rows drawn: {rows:?}"
        );
        std::thread::sleep(Duration::from_millis(1));
    }
}

#[test]
fn clock_edges_that_sample_unstable_data_are_marked() {
    let _rt = runtime();
    let rows = [
        ("clk.p1", AnalogView::Logic),
        ("d.p0", AnalogView::StatSim),
        ("q.p0", AnalogView::StatSim),
        ("clk.p0", AnalogView::StatSim),
    ];
    let mut state = load(&rows);
    let m = marks(&mut state);
    let names: Vec<&str> = m.iter().map(|(n, _)| n.as_str()).collect();
    assert_eq!(
        names,
        ["statsim_cdc_tb.clk", "statsim_cdc_tb.d", "statsim_cdc_tb.q"]
    );
    let (clk, d, q) = (&m[0].1, &m[1].1, &m[2].1);
    // the clock's own record: its edges are not looked at in its row
    assert!(clk.is_empty(), "{clk:?}");
    // d: the edge at 8 ns, where it steps with the clock
    assert_eq!(d.len(), 1, "{d:?}");
    // q: invalid at the 3 ns edge; at the 8 ns one it is stable (the ramp
    // of its own capture begins there: q's old value is what is sampled)
    assert_eq!(q.len(), 1, "{q:?}");
    assert!(q[0] < d[0]);

    // as the record says it at those times
    let wc = state.user.waves.as_ref().unwrap().inner.as_waves().unwrap();
    let fields = |r: &str| statsim_siblings(wc, &var(&format!("{r}.p0"))).unwrap();
    assert!(statsim_hazard_at(wc, &fields("d"), 8 * NS));
    assert!(!statsim_hazard_at(wc, &fields("d"), 3 * NS));
    assert!(!statsim_hazard_at(wc, &fields("d"), 8 * NS + 1));
    assert!(statsim_hazard_at(wc, &fields("q"), 3 * NS));
    assert!(!statsim_hazard_at(wc, &fields("q"), 8 * NS));
    assert!(statsim_hazard_at(wc, &fields("q"), 8 * NS + 1));
}

#[test]
fn clk_p0_is_no_clock() {
    let _rt = runtime();
    // p0 of the clock rises at its falling edge: not a sample edge
    let mut state = load(&[
        ("clk.p0", AnalogView::Logic),
        ("d.p0", AnalogView::StatSim),
        ("q.p0", AnalogView::StatSim),
    ]);
    let m = marks(&mut state);
    assert_eq!(m.len(), 2);
    assert!(m.iter().all(|(_, marks)| marks.is_empty()), "{m:?}");
}

/// A VCD (1 ps): a clock of 2 ns rising at odd ns, as a bit `clk` and a
/// real `rclk`, and its inverse `clkn` (rising at even ns), over 20 us;
/// records `d`, which steps with the edge of `clk` at 10001 ns, `e`, which
/// steps with the edge of `clkn` at 10002 ns, and `quiet`
fn fast_clock_vcd(dir: &std::path::Path) -> std::path::PathBuf {
    use std::fmt::Write as _;
    let mut v = String::from("$timescale 1ps $end\n$scope module top $end\n");
    v += "$var wire 1 c clk $end\n$var real 64 r rclk $end\n$var wire 1 n clkn $end\n";
    for (rec, id) in [("d", 'd'), ("e", 'e'), ("quiet", 'q')] {
        let _ = write!(
            v,
            "$scope module {rec} $end\n$var real 64 {id}0 p0 $end\n$var real 64 {id}x px $end\n$var real 64 {id}1 p1 $end\n$upscope $end\n"
        );
    }
    v += "$upscope $end\n$enddefinitions $end\n#0\n0c\nr0 r\n1n\n";
    for id in ['d', 'e', 'q'] {
        let _ = write!(v, "r1 {id}0\nr0 {id}x\nr0 {id}1\n");
    }
    for ns in 1..20_000u64 {
        let _ = writeln!(v, "#{}", ns * 1000);
        let high = ns % 2 == 1;
        let _ = writeln!(
            v,
            "{}c\nr{} r\n{}n",
            u8::from(high),
            u8::from(high),
            u8::from(!high)
        );
        if ns == 10_001 {
            v += "r0 d0\nr1 d1\n";
        }
        if ns == 10_002 {
            v += "r0 e0\nr1 e1\n";
        }
    }
    let path = dir.join("fast-clock.vcd");
    std::fs::write(&path, v).unwrap();
    path
}

#[test]
fn zoomed_out() {
    let _rt = runtime();
    let dir = tempfile::tempdir().unwrap();
    let vcd = fast_clock_vcd(dir.path());
    // (pixels of 40 ns that end a little before a whole ns: clk is high at
    // their ends, an edge drawn in each; clkn is low there, none)
    for (clock, marked) in [
        (("clk!clock", AnalogView::Voltage), 0),
        (("rclk", AnalogView::Logic), 0),
        (("clkn!clock", AnalogView::Voltage), 1),
    ] {
        // the whole 20 us: twenty edges in a pixel
        let mut state = load_file(
            vcd.clone(),
            "top",
            &[
                clock,
                ("d.p0", AnalogView::StatSim),
                ("e.p0", AnalogView::StatSim),
                ("quiet.p0", AnalogView::StatSim),
            ],
        );
        let m = marks(&mut state);
        let names: Vec<&str> = m.iter().map(|(n, _)| n.as_str()).collect();
        assert_eq!(names, ["top.d", "top.e", "top.quiet"], "{}", clock.0);
        for (i, (record, marks)) in m.iter().take(2).enumerate() {
            let want = usize::from(i == marked);
            assert_eq!(marks.len(), want, "{}: {record}: {m:?}", clock.0);
        }
        assert!(m[2].1.is_empty(), "{}: {m:?}", clock.0);
    }
}

#[test]
fn no_clock_on_screen_no_marks() {
    let _rt = runtime();
    // clk.p1 as a voltage, not logic: no edges to look at
    let mut state = load(&[
        ("clk.p1", AnalogView::Voltage),
        ("d.p0", AnalogView::StatSim),
        ("q.p0", AnalogView::StatSim),
    ]);
    let m = marks(&mut state);
    assert_eq!(m.len(), 2);
    assert!(m.iter().all(|(_, marks)| marks.is_empty()), "{m:?}");
}

#[test]
fn clocks_are_known_by_name() {
    let v = |s: &str| VariableRef::from_hierarchy_string(s);
    assert!(is_clock_name(&v("top.clk")));
    assert!(is_clock_name(&v("top.sys_CLK_div2")));
    assert!(is_clock_name(&v("top.clock_in")));
    // a field of a stat-sim record: the record's name
    assert!(is_clock_name(&v("tb.tclk.p1")));
    assert!(!is_clock_name(&v("tb.d.p1")));
    // (p0 and px of a clock record do not rise with it)
    assert!(!is_clock_name(&v("tb.tclk.p0")));
    assert!(!is_clock_name(&v("tb.tclk.px")));
    assert!(!is_clock_name(&v("top.data")));
    // (p1 of a record named for something else, in a clock's scope)
    assert!(!is_clock_name(&v("clk_domain.d.p1")));
}
