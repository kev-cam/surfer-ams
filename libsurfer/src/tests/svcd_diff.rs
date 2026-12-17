//! Two runs side by side (`diff_with`): the stores of libsvcd's
//! tests/diff_gen, a run and variants of it with known differences (see
//! libsvcd/tests/diff_gen.c; units 1 ps, scope `top`: clk, cnt, v a
//! triangle with slopes, w levels; 0 .. 1 us).
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, Instant};

use camino::Utf8PathBuf;
use num::BigInt;
use test_log::test;

use crate::displayed_item::{DisplayedItem, DisplayedItemRef};
use crate::drawing_canvas::{AnalogDrawingCommands, DrawingCommands};
use crate::fzcmd::parse_command;
use crate::tests::analog_slope::program::{frame, settle};
use crate::wave_container::VariableRefExt;
use crate::{
    CachedDrawData, Message, StartupParams, SystemState, WaveSource, command_parser::get_parser,
};

/// libsvcd's tests/diff_gen (build libsvcd), or None: the test is skipped
fn diff_gen() -> Option<PathBuf> {
    let p = Path::new(env!("CARGO_MANIFEST_DIR")).join("../libsvcd/build/diff_gen");
    if !p.is_file() {
        eprintln!("skipped: no {} (smak in libsvcd)", p.display());
        return None;
    }
    Some(p)
}

/// Variants of diff_gen's run in a directory of their own (its cache too)
struct Runs {
    dir: tempfile::TempDir,
}

impl Runs {
    fn make(variants: &[&str]) -> Option<Runs> {
        let g = diff_gen()?;
        let dir = tempfile::tempdir().unwrap();
        for v in variants {
            let out = Command::new(&g)
                .arg(dir.path().join(format!("{v}.svcd")))
                .arg(v)
                .env("SVCD_CACHE_DIR", dir.path().join("shm"))
                .env_remove("SVCD_SEGMENT")
                .env_remove("SVCD_INTERVAL")
                .env_remove("SVCD_INDEX")
                .output()
                .unwrap();
            assert!(out.status.success(), "diff_gen {v}: {out:?}");
        }
        Some(Runs { dir })
    }

    fn get(&self, v: &str) -> PathBuf {
        self.dir.path().join(format!("{v}.svcd"))
    }
}

/// The async runtime Surfer's background work runs on
pub(crate) fn runtime() -> tokio::runtime::EnterGuard<'static> {
    let runtime = Box::leak(Box::new(
        tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap(),
    ));
    let handle: &'static tokio::runtime::Runtime = runtime;
    std::thread::spawn(move || {
        handle.block_on(async {
            loop {
                tokio::time::sleep(tokio::time::Duration::from_secs(3600)).await;
            }
        });
    });
    handle.enter()
}

fn wait_until(state: &mut SystemState, what: &str, done: impl Fn(&SystemState) -> bool) {
    let start = Instant::now();
    while !(done(state) && state.waves_fully_loaded() && state.batch_commands_completed()) {
        state.handle_async_messages();
        state.handle_batch_commands();
        assert!(
            start.elapsed() < Duration::from_secs(20),
            "{what}: timed out"
        );
        std::thread::sleep(Duration::from_millis(1));
    }
}

fn load(path: &Path) -> SystemState {
    let mut state = SystemState::new_default_config()
        .unwrap()
        .with_params(StartupParams {
            waves: Some(WaveSource::File(
                Utf8PathBuf::from_path_buf(path.to_path_buf()).unwrap(),
            )),
            ..Default::default()
        });
    wait_until(&mut state, "load", |_| true);
    state
}

/// `diff_with ARGS`, and waits until the pair is on screen and compared
fn diff_with(state: &mut SystemState, args: &str) {
    state.update(Message::SvcdDiffWith(args.to_string()));
    wait_until(state, "diff_with", |s| {
        s.svcd_diff
            .as_ref()
            .is_some_and(|d| d.result.is_some() && d.scope.is_some())
    });
}

/// The rows on screen, as full paths, in order
fn rows(state: &SystemState) -> Vec<String> {
    let waves = state.user.waves.as_ref().unwrap();
    waves
        .items_tree
        .iter_visible()
        .filter_map(|n| match waves.displayed_items.get(&n.item_ref)? {
            DisplayedItem::Variable(v) => Some(v.variable_ref.full_path_string()),
            _ => None,
        })
        .collect()
}

fn row_ref(state: &SystemState, path: &str) -> DisplayedItemRef {
    let waves = state.user.waves.as_ref().unwrap();
    *waves
        .displayed_items
        .iter()
        .find(|(_, i)| matches!(i, DisplayedItem::Variable(v) if v.variable_ref.full_path_string() == path))
        .unwrap_or_else(|| panic!("no row {path}"))
        .0
}

fn compare_of(state: &SystemState, path: &str) -> Option<DisplayedItemRef> {
    let waves = state.user.waves.as_ref().unwrap();
    match waves.displayed_items.get(&row_ref(state, path))? {
        DisplayedItem::Variable(v) => v.compare_with,
        _ => None,
    }
}

fn has_variable(state: &SystemState, path: &str) -> bool {
    let wc = state.user.waves.as_ref().unwrap().inner.as_waves().unwrap();
    wc.variables().iter().any(|v| v.full_path_string() == path)
}

fn cursor(state: &SystemState) -> Option<BigInt> {
    state.user.waves.as_ref()?.cursor.clone()
}

/// The analog rows the draw just done made, with whether each has the
/// other run's line
fn analog_rows(state: &SystemState) -> Vec<bool> {
    let draw_data = state.draw_data.borrow();
    let Some(Some(CachedDrawData::WaveDrawData(data))) = draw_data.first() else {
        return vec![];
    };
    data.draw_commands
        .values()
        .filter_map(|c| match c {
            DrawingCommands::Analog(AnalogDrawingCommands::Ready { compare, .. }) => {
                Some(compare.is_some())
            }
            _ => None,
        })
        .collect()
}

#[test]
fn diff_with_shows_both_runs_and_goes_to_where_they_part() {
    let _rt = runtime();
    let Some(r) = Runs::make(&["base", "jump"]) else {
        return;
    };
    let mut state = load(&r.get("base"));
    assert!(!has_variable(&state, "B.top.v"));
    diff_with(&mut state, r.get("jump").to_str().unwrap());

    // one waveform: A as it was, B under B
    assert!(has_variable(&state, "top.v"));
    assert!(has_variable(&state, "B.top.v"));
    let d = state.svcd_diff.as_ref().unwrap();
    assert_eq!(d.scope.as_deref(), Some("B"));
    let diff = d.result.as_ref().unwrap().as_ref().unwrap();
    // (svcd diff base jump: v's level at k = 70 is higher)
    let first = &diff.hits[d.current.unwrap()];
    assert_eq!(first.path.as_deref(), Some("top.v"));
    assert_eq!(svcd::format_axis(first.t, "s"), "700ns");
    let (n, at) = (diff.hits.len(), d.current.unwrap());

    // gone there: both rows, B's after A's, each with the other, the cursor
    // at 700 ns (1 ps ticks)
    assert_eq!(rows(&state), ["top.v", "B.top.v"]);
    assert_eq!(
        compare_of(&state, "top.v"),
        Some(row_ref(&state, "B.top.v"))
    );
    assert_eq!(
        compare_of(&state, "B.top.v"),
        Some(row_ref(&state, "top.v"))
    );
    assert_eq!(cursor(&state), Some(BigInt::from(700_000u64)));

    // drawn: each analog row with the other run's line
    settle(&mut state);
    let start = Instant::now();
    loop {
        frame(&mut state);
        let rows = analog_rows(&state);
        if rows.len() == 2 && rows.iter().all(|c| *c) {
            break;
        }
        assert!(
            start.elapsed() < Duration::from_secs(20),
            "rows drawn: {rows:?}"
        );
        std::thread::sleep(Duration::from_millis(1));
    }

    // the next and previous differences (there may be only the one: then
    // they stay)
    state.update(Message::SvcdDiffStep(true));
    assert_eq!(
        state.svcd_diff.as_ref().unwrap().current,
        Some((at + 1).min(n - 1))
    );
    state.update(Message::SvcdDiffStep(false));
    state.update(Message::SvcdDiffStep(false));
    assert_eq!(
        state.svcd_diff.as_ref().unwrap().current,
        Some(at.saturating_sub(1))
    );

    // closed: A alone again, B's rows gone
    state.update(Message::SvcdDiffClose);
    wait_until(&mut state, "close", |s| {
        s.user
            .waves
            .as_ref()
            .and_then(|w| w.inner.as_waves())
            .is_some_and(|w| {
                w.variables()
                    .iter()
                    .all(|v| v.path.strs.first().map(String::as_str) != Some("B"))
            })
    });
    assert!(state.svcd_diff.is_none());
    assert_eq!(rows(&state), ["top.v"]);
}

#[test]
fn runs_that_do_not_differ_and_runs_that_cannot_be_compared() {
    let _rt = runtime();
    let Some(r) = Runs::make(&["base", "short"]) else {
        return;
    };
    // a run with itself: no difference, nothing added
    let mut state = load(&r.get("base"));
    diff_with(&mut state, r.get("base").to_str().unwrap());
    let d = state.svcd_diff.as_ref().unwrap();
    let diff = d.result.as_ref().unwrap().as_ref().unwrap();
    assert!(diff.hits.is_empty());
    assert_eq!(diff.compared, 4);
    assert_eq!(d.current, None);
    assert!(rows(&state).is_empty());

    // runs that end apart: the end is a difference, the cursor there
    let mut state = load(&r.get("base"));
    diff_with(&mut state, r.get("short").to_str().unwrap());
    let d = state.svcd_diff.as_ref().unwrap();
    let hit = &d.result.as_ref().unwrap().as_ref().unwrap().hits[d.current.unwrap()];
    assert_eq!(hit.what, svcd::DiffWhat::End);
    assert_eq!(cursor(&state), Some(BigInt::from(900_000u64)));

    // another file loaded: the comparison ends
    let vcd = project_root::get_project_root()
        .unwrap()
        .join("examples/counter.vcd");
    state.update(Message::LoadFile(
        Utf8PathBuf::from_path_buf(vcd.clone()).unwrap(),
        crate::wave_source::LoadOptions::Clear,
    ));
    wait_until(&mut state, "load over", |s| {
        s.user.waves.as_ref().is_some_and(|w| {
            w.source == WaveSource::File(Utf8PathBuf::from_path_buf(vcd.clone()).unwrap())
        })
    });
    assert!(state.svcd_diff.is_none());

    // B not a store, A not a store: nothing changes
    let mut state = load(&r.get("base"));
    state.update(Message::SvcdDiffWith(
        r.dir.path().join("nothing.svcd").to_str().unwrap().into(),
    ));
    assert!(state.svcd_diff.is_none());
    let mut state = load(&vcd);
    state.update(Message::SvcdDiffWith(
        r.get("base").to_str().unwrap().into(),
    ));
    assert!(state.svcd_diff.is_none());
}

#[test]
fn diff_commands_parse_and_are_listed_when_they_apply() {
    let _rt = runtime();
    let Some(r) = Runs::make(&["base", "jump"]) else {
        return;
    };
    let mut state = load(&r.get("base"));
    let parse = |state: &SystemState, cmd: &str| {
        parse_command(cmd, get_parser(state))
            .ok()
            .map(|m| format!("{m:?}"))
    };
    assert_eq!(
        parse(&state, "diff_with b.svcd top.* --ttol 1ns").as_deref(),
        Some(r#"SvcdDiffWith("b.svcd top.* --ttol 1ns")"#)
    );
    // (listed only while there is a comparison)
    let listed = |state: &SystemState| match get_parser(state) {
        crate::fzcmd::Command::NonTerminal(_, words, _) => {
            ["diff_with", "diff_next", "diff_go"].map(|c| words.iter().any(|w| w == c))
        }
        crate::fzcmd::Command::Terminal(_) => [false; 3],
    };
    assert_eq!(listed(&state), [true, false, false]);
    diff_with(&mut state, r.get("jump").to_str().unwrap());
    assert_eq!(listed(&state), [true, true, true]);
    assert_eq!(
        parse(&state, "diff_next").as_deref(),
        Some("SvcdDiffStep(true)")
    );
    assert_eq!(
        parse(&state, "diff_previous").as_deref(),
        Some("SvcdDiffStep(false)")
    );
    assert_eq!(parse(&state, "diff_go 3").as_deref(), Some("SvcdDiffGo(2)"));
    assert_eq!(parse(&state, "diff_go 0"), None);
    assert_eq!(
        parse(&state, "diff_close").as_deref(),
        Some("SvcdDiffClose")
    );
}
