//! Two runs side by side.  `diff_with B` shows the Super-VCD store on
//! screen (run A) together with another one (run B) as one waveform
//! ([`svcd::Pair`]: A as it was, B's scopes under the scope `B`), and
//! where the runs differ ([`svcd::diff`], what `svcd diff A B` finds) in a
//! pane under the waves.  Going to a difference shows the signal of both
//! runs, B's row right after A's (an analog row of either also draws the
//! other run's line, faintly), with the cursor where they part.
//! `diff_close` shows A alone again.

use camino::Utf8PathBuf;
use egui::Ui;
use num::BigInt;
use tracing::{error, warn};

use crate::async_util::perform_work;
use crate::channels::checked_send;
use crate::displayed_item::{DisplayedItem, DisplayedItemRef};
use crate::message::Message;
use crate::system_state::SystemState;
use crate::wave_container::{VariableRef, VariableRefExt};

/// A comparison of the store on screen with another
pub struct DiffView {
    /// Run A: the store on screen when it was asked for
    pub a: Utf8PathBuf,
    /// Run B
    pub b: Utf8PathBuf,
    pub options: svcd::DiffOptions,
    /// The scope B's scopes are under, once the pair's hierarchy is loaded
    pub scope: Option<String>,
    /// None while the runs are being compared
    pub result: Option<Result<svcd::Diff, String>>,
    /// The difference last gone to
    pub current: Option<usize>,
    /// The first difference is to be gone to once there are both the
    /// result and the pair's hierarchy
    pub go_first: bool,
}

/// `B [GLOB...] [--abstol X] [--reltol X] [--ttol T] [--start T] [--end T]
/// [--min-span T] [--floor-dbc DB] [--map A_PREFIX=B_PREFIX] [--common]`:
/// times on the axis of the runs (`unit`: "s", or "Hz" for sweeps)
pub fn parse_args(args: &str, unit: &str) -> Result<(Utf8PathBuf, svcd::DiffOptions), String> {
    let mut words = args.split_whitespace();
    let b = words
        .next()
        .ok_or("diff_with: which store? (diff_with B [GLOB...] [OPTIONS])")?;
    let mut o = svcd::DiffOptions {
        all: true,
        ..svcd::DiffOptions::default()
    };
    while let Some(w) = words.next() {
        let mut value = |what: &str| {
            words
                .next()
                .ok_or_else(|| format!("diff_with: {w} wants {what}"))
        };
        let time = |s: &str| {
            svcd::parse_axis(s, unit).ok_or_else(|| {
                format!(
                    "diff_with: '{s}' is not a value on the axis ({unit}): 10ns, 1.5us, 1kHz, 0"
                )
            })
        };
        let number = |s: &str| {
            s.parse::<f64>()
                .ok()
                .filter(|v| v.is_finite())
                .ok_or_else(|| format!("diff_with: {w} wants a number, not '{s}'"))
        };
        match w {
            "--abstol" => o.abstol = number(value("a number")?)?.max(0.0),
            "--reltol" => o.reltol = number(value("a number")?)?.max(0.0),
            "--floor-dbc" => {
                let db = number(value("dB below the peak")?)?;
                if !(-400.0..=0.0).contains(&db) {
                    return Err(format!(
                        "diff_with: --floor-dbc wants dB below the peak (0 to -400), not {db}"
                    ));
                }
                o.floor_dbc = Some(db);
            }
            "--ttol" => o.ttol = Some(time(value("a time")?)?),
            "--start" => o.start = Some(time(value("a time")?)?),
            "--end" => o.end = Some(time(value("a time")?)?),
            "--min-span" => o.min_span = Some(time(value("a time")?)?),
            "--map" => {
                let m = value("A_PREFIX=B_PREFIX")?;
                let (pa, pb) = m.split_once('=').ok_or_else(|| {
                    format!("diff_with: --map wants A_PREFIX=B_PREFIX, not '{m}'")
                })?;
                o.map = Some((pa.to_string(), pb.to_string()));
            }
            "--common" => o.common = true,
            "--all" => {}
            _ if w.starts_with("--") => return Err(format!("diff_with: no option {w}")),
            glob => o.globs.push(glob.to_string()),
        }
    }
    Ok((Utf8PathBuf::from(b), o))
}

/// The path of B's signal for A's `path`, in a pair whose B is under `scope`
fn b_path(scope: &str, path: &str, map: Option<&(String, String)>) -> String {
    let mapped = match map {
        Some((pa, pb)) => match path.strip_prefix(pa.as_str()) {
            Some(rest) if rest.is_empty() || rest.starts_with(['.', '[']) => format!("{pb}{rest}"),
            _ => path.to_string(),
        },
        None => path.to_string(),
    };
    format!("{scope}.{mapped}")
}

impl DiffView {
    /// The hits gone to by next/previous (all of them, in their order)
    fn hits(&self) -> &[svcd::DiffHit] {
        match &self.result {
            Some(Ok(d)) => &d.hits,
            _ => &[],
        }
    }

    /// The variables of a hit: A's and B's, where they are in their run
    fn variables_of(&self, hit: &svcd::DiffHit) -> (Option<String>, Option<String>) {
        let (Some(scope), Some(path)) = (&self.scope, &hit.path) else {
            return (None, None);
        };
        match hit.what {
            svcd::DiffWhat::OnlyA => (Some(path.clone()), None),
            // (B's own path)
            svcd::DiffWhat::OnlyB => (None, Some(format!("{scope}.{path}"))),
            _ => (
                Some(path.clone()),
                Some(b_path(scope, path, self.options.map.as_ref())),
            ),
        }
    }
}

impl SystemState {
    /// `diff_with B ...`: the store on screen with B, and where they differ
    pub(crate) fn svcd_diff_with(&mut self, args: &str) {
        let Some(a) = self
            .user
            .waves
            .as_ref()
            .and_then(|w| w.source.as_file().map(ToOwned::to_owned))
            .filter(|a| svcd::is_store(a.as_std_path()))
        else {
            error!("diff_with: the waveform on screen is not a Super-VCD store");
            return;
        };
        let unit = svcd::store_axis_unit(a.as_std_path()).unwrap_or_else(|_| "s".into());
        let (b, options) = match parse_args(args, &unit) {
            Ok(x) => x,
            Err(e) => {
                error!("{e}");
                return;
            }
        };
        if !svcd::is_store(b.as_std_path()) {
            error!("diff_with: {b} is not a Super-VCD store");
            return;
        }
        let sender = self.channels.msg_sender.clone();
        {
            let (a, b, options) = (a.clone(), b.clone(), options.clone());
            perform_work(move || {
                let result = svcd::diff(&a, &b, &options).map_err(|e| e.to_string());
                checked_send(&sender, Message::SvcdDiffDone(b, result));
            });
        }
        self.svcd_diff = Some(DiffView {
            a,
            b,
            options,
            scope: None,
            result: None,
            current: None,
            go_first: true,
        });
        // (A again, now with B: what is shown of A stays)
        self.update(Message::ReloadWaveform(true));
    }

    /// The pair `a` with whatever is to be shown with it, if it is the
    /// comparison asked for (a comparison of another store ends)
    pub(crate) fn svcd_diff_partner(&mut self, a: &Utf8PathBuf) -> Option<Utf8PathBuf> {
        let same = self.svcd_diff.as_ref().is_some_and(|d| {
            d.a == *a || std::fs::canonicalize(&d.a).ok() == std::fs::canonicalize(a).ok()
        });
        if !same {
            self.svcd_diff = None;
        }
        self.svcd_diff.as_ref().map(|d| d.b.clone())
    }

    /// The pair's hierarchy is on screen: B is under `scope`
    pub(crate) fn svcd_diff_scope(&mut self, scope: String) {
        if let Some(d) = self.svcd_diff.as_mut() {
            d.scope = Some(scope);
        }
        self.svcd_diff_go_first();
    }

    /// The comparison has been made
    pub(crate) fn svcd_diff_done(&mut self, b: Utf8PathBuf, result: Result<svcd::Diff, String>) {
        let Some(d) = self.svcd_diff.as_mut().filter(|d| d.b == b) else {
            return;
        };
        if let Err(e) = &result {
            error!("diff_with: {e}");
        }
        d.result = Some(result);
        self.svcd_diff_go_first();
    }

    /// Goes to the first difference, once there are the comparison and
    /// both runs on screen (their hierarchy and their time table)
    pub(crate) fn svcd_diff_go_first(&mut self) {
        let paired = self
            .user
            .waves
            .as_ref()
            .and_then(|w| w.inner.as_waves())
            .is_some_and(|w| w.svcd_pair_ticks(svcd::Time { count: 0, exp: 0 }).is_some());
        let Some(d) = self.svcd_diff.as_mut() else {
            return;
        };
        if !d.go_first || d.scope.is_none() || d.result.is_none() || !paired {
            return;
        }
        d.go_first = false;
        // (the first divergence of a value, else the first difference)
        let first = d
            .hits()
            .iter()
            .position(|h| h.what == svcd::DiffWhat::Value)
            .or_else(|| (!d.hits().is_empty()).then_some(0));
        if let Some(i) = first {
            self.svcd_diff_go(i);
        }
    }

    /// Goes to difference `i`: both runs' signal shown, B's right after
    /// A's, each drawn in the other's analog row too, the cursor where it is
    pub(crate) fn svcd_diff_go(&mut self, i: usize) {
        let Some(d) = self.svcd_diff.as_mut() else {
            return;
        };
        let Some(hit) = d.hits().get(i).cloned() else {
            return;
        };
        d.current = Some(i);
        let (pa, pb) = d.variables_of(&hit);
        let Some(waves) = self.user.waves.as_mut() else {
            return;
        };
        let Some(wc) = waves.inner.as_waves() else {
            return;
        };
        let resolve = |p: Option<String>| {
            p.and_then(|p| wc.update_variable_ref(&VariableRef::from_hierarchy_string(&p)))
        };
        let (va, vb) = (resolve(pa), resolve(pb));
        let ticks = waves
            .inner
            .as_waves()
            .and_then(|w| w.svcd_pair_ticks(hit.t));

        let shown = |waves: &crate::wave_data::WaveData, v: &VariableRef| {
            waves
                .displayed_items
                .iter()
                .find_map(|(r, item)| match item {
                    DisplayedItem::Variable(x)
                        if x.variable_ref.path.strs == v.path.strs
                            && x.variable_ref.name == v.name =>
                    {
                        Some(*r)
                    }
                    _ => None,
                })
        };
        let mut cmds = Vec::new();
        let mut add = |waves: &mut crate::wave_data::WaveData,
                       v: VariableRef,
                       after: Option<DisplayedItemRef>|
         -> Option<DisplayedItemRef> {
            if let Some(r) = shown(waves, &v) {
                return Some(r);
            }
            let pos = after.and_then(|a| waves.insert_position(waves.get_displayed_item_index(&a)));
            let (cmd, refs) =
                waves.add_variables(&self.translators, vec![v], pos, true, false, None);
            cmds.extend(cmd);
            refs.first().copied()
        };
        let ra = va.and_then(|v| add(waves, v, None));
        let rb = vb.and_then(|v| add(waves, v, ra));
        // each in the other's row
        if let (Some(ra), Some(rb)) = (ra, rb) {
            for (me, other) in [(ra, rb), (rb, ra)] {
                if let Some(DisplayedItem::Variable(v)) = waves.displayed_items.get_mut(&me) {
                    v.compare_with = Some(other);
                }
            }
        }
        if let Some(t) = ticks {
            let t = BigInt::from(t);
            waves.cursor = Some(t.clone());
            let range = waves.time_range().clone();
            for vp in &mut waves.viewports {
                vp.go_to_time(&t, &range);
            }
        }
        if let Some(r) = ra.or(rb)
            && let Some(vidx) = waves.get_displayed_item_index(&r)
        {
            waves.focused_item = Some(vidx);
        }
        for cmd in cmds {
            self.load_variables(cmd);
        }
        self.invalidate_draw_commands();
    }

    /// The next (`forward`) or previous difference
    pub(crate) fn svcd_diff_step(&mut self, forward: bool) {
        let Some(d) = self.svcd_diff.as_ref() else {
            return;
        };
        let n = d.hits().len();
        if n == 0 {
            return;
        }
        let i = match (d.current, forward) {
            (None, _) => 0,
            (Some(c), true) => (c + 1).min(n - 1),
            (Some(c), false) => c.saturating_sub(1),
        };
        self.svcd_diff_go(i);
    }

    /// `diff_close`: A alone again (B's rows go)
    pub(crate) fn svcd_diff_close(&mut self) {
        if self.svcd_diff.take().is_some() {
            self.update(Message::ReloadWaveform(false));
        } else {
            warn!("diff_close: no comparison on screen");
        }
    }

    /// The pane of differences, under the waves, while there is a
    /// comparison
    pub(crate) fn add_svcd_diff_panel(&mut self, ui: &mut Ui, msgs: &mut Vec<Message>) {
        let Some(d) = self.svcd_diff.as_ref() else {
            return;
        };
        egui::Panel::bottom("svcd diff")
            .resizable(true)
            .default_size(180.0)
            .show(ui, |ui| {
                draw_pane(d, ui, msgs);
                ui.allocate_space(ui.available_size());
            });
    }
}

fn kind_text(h: &svcd::DiffHit) -> &'static str {
    match h.what {
        svcd::DiffWhat::Value => "",
        svcd::DiffWhat::End => "the runs end apart",
        svcd::DiffWhat::OnlyA => "in A only",
        svcd::DiffWhat::OnlyB => "in B only",
        svcd::DiffWhat::Kind => "real in one run only",
    }
}

fn draw_pane(d: &DiffView, ui: &mut Ui, msgs: &mut Vec<Message>) {
    ui.horizontal(|ui| {
        ui.strong("Differences");
        ui.label(format!(
            "A: {}   B: {}{}",
            d.a,
            d.b,
            d.scope
                .as_ref()
                .map_or(String::new(), |s| format!(" (shown under {s})"))
        ));
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            if ui
                .button("Close")
                .on_hover_text("Show run A alone again (diff_close)")
                .clicked()
            {
                msgs.push(Message::SvcdDiffClose);
            }
            if ui.button("Next ▶").on_hover_text("diff_next").clicked() {
                msgs.push(Message::SvcdDiffStep(true));
            }
            if ui
                .button("◀ Previous")
                .on_hover_text("diff_previous")
                .clicked()
            {
                msgs.push(Message::SvcdDiffStep(false));
            }
        });
    });
    match &d.result {
        None => {
            ui.horizontal(|ui| {
                crate::wave_source::slow_spinner(ui);
                ui.label("Comparing the runs…");
            });
        }
        Some(Err(e)) => {
            ui.colored_label(ui.visuals().error_fg_color, e);
        }
        Some(Ok(diff)) => {
            let through = svcd::format_axis(diff.through, &diff.axis_unit);
            if diff.hits.is_empty() {
                ui.label(format!(
                    "No difference: {} signal{} compared up to {through}",
                    diff.compared,
                    if diff.compared == 1 { "" } else { "s" }
                ));
                return;
            }
            ui.label(format!(
                "{} difference{} ({} signal{} compared up to {through}); click one to go there",
                diff.hits.len(),
                if diff.hits.len() == 1 { "" } else { "s" },
                diff.compared,
                if diff.compared == 1 { "" } else { "s" }
            ));
            ui.separator();
            let row_height = ui.text_style_height(&egui::TextStyle::Body) + 4.0;
            egui::ScrollArea::vertical()
                .auto_shrink([false, true])
                .show_rows(ui, row_height, diff.hits.len(), |ui, rows| {
                    egui::Grid::new("svcd diff hits")
                        .striped(true)
                        .num_columns(4)
                        .start_row(rows.start)
                        .show(ui, |ui| {
                            for i in rows {
                                let h = &diff.hits[i];
                                let t = match h.what {
                                    svcd::DiffWhat::Value | svcd::DiffWhat::End => format!(
                                        "{}{}",
                                        if h.estimated { "~" } else { "" },
                                        svcd::format_axis(h.t, &diff.axis_unit)
                                    ),
                                    _ => String::new(),
                                };
                                let name = h.path.clone().unwrap_or_else(|| "(end)".into());
                                let selected = d.current == Some(i);
                                let hover = if h.estimated {
                                    "~: where the difference of two straight lines passed the \
                                     tolerance"
                                } else {
                                    "Go there"
                                };
                                if ui
                                    .selectable_label(selected, egui::RichText::new(t).monospace())
                                    .on_hover_text(hover)
                                    .clicked()
                                    | ui.selectable_label(selected, name).clicked()
                                {
                                    msgs.push(Message::SvcdDiffGo(i));
                                }
                                let kind = kind_text(h);
                                if kind.is_empty() || h.what == svcd::DiffWhat::End {
                                    ui.monospace(format!("A = {}", h.a));
                                    ui.monospace(format!("B = {}", h.b));
                                } else {
                                    ui.label(kind);
                                    ui.label("");
                                }
                                ui.end_row();
                            }
                        });
                });
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn diff_with_arguments_are_read_as_svcd_diff_reads_them() {
        let (b, o) = parse_args(
            "run2.svcd top.v* clk --abstol 1e-3 --reltol 0.01 --ttol 2ns --start 100ns \
             --end 1us --min-span 5ns --floor-dbc -80 --map top=tb --common",
            "s",
        )
        .unwrap();
        assert_eq!(b, Utf8PathBuf::from("run2.svcd"));
        assert_eq!(o.globs, ["top.v*", "clk"]);
        assert_eq!((o.abstol, o.reltol), (1e-3, 0.01));
        assert_eq!(o.ttol, svcd::parse_axis("2ns", "s"));
        assert_eq!(o.start, svcd::parse_axis("100ns", "s"));
        assert_eq!(o.end, svcd::parse_axis("1us", "s"));
        assert_eq!(o.min_span, svcd::parse_axis("5ns", "s"));
        assert_eq!(o.floor_dbc, Some(-80.0));
        assert_eq!(o.map, Some(("top".into(), "tb".into())));
        assert!(o.common && o.all);

        let (_, o) = parse_args("b.svcd", "s").unwrap();
        assert!(o.globs.is_empty() && o.ttol.is_none() && o.all && !o.common);

        assert!(parse_args("", "s").is_err());
        assert!(parse_args("b.svcd --ttol", "s").is_err());
        assert!(parse_args("b.svcd --ttol soon", "s").is_err());
        assert!(parse_args("b.svcd --abstol x", "s").is_err());
        assert!(parse_args("b.svcd --map top", "s").is_err());
        assert!(parse_args("b.svcd --frobnicate", "s").is_err());
        assert!(parse_args("b.svcd --floor-dbc 3", "s").is_err());
        assert!(parse_args("b.svcd --floor-dbc -401", "s").is_err());
        let (_, o) = parse_args("b.svcd --start 1kHz", "Hz").unwrap();
        assert_eq!(o.start, svcd::parse_axis("1kHz", "Hz"));
    }

    #[test]
    fn b_paths_are_under_the_scope_and_mapped() {
        assert_eq!(b_path("B", "top.v", None), "B.top.v");
        let m = ("top".to_string(), "tb.dut".to_string());
        assert_eq!(b_path("B", "top.v", Some(&m)), "B.tb.dut.v");
        assert_eq!(b_path("B", "top[3]", Some(&m)), "B.tb.dut[3]");
        // (a prefix of a name is no scope)
        assert_eq!(b_path("B", "topper.v", Some(&m)), "B.topper.v");
    }
}
