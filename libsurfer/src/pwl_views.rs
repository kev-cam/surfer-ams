//! The views of a real signal other than its line ([`AnalogView`]).
//!
//! A waveform store holds a real signal one way only: levels and level +
//! slope events (piecewise-linear).  How it is shown is the viewer's choice
//! (and the user's), so the same dump of nvc or an analog simulator is seen
//! as
//!
//! - a voltage: the line itself (`analog_renderer`);
//! - logic: 0 below a low threshold, 1 above a high one and x between, the
//!   edges where the line crosses the thresholds, not where its events are;
//! - stat-sim: the probabilities `p0`, `p1` and `px` of the record the signal
//!   is a field of (stat-sim's `prob_load`), stacked, with the spans where
//!   the data is not stable highlighted.  A clock edge in such a span samples
//!   data that is in a ramp, or invalid: a timing hazard, marked in the row
//!   at the edge.  The edges are the rising ones of the clocks on screen: a
//!   digital row in the clock format, or a real in the logic view named as a
//!   clock ([`is_clock_name`]), where its line rises through the high
//!   threshold.  Each is looked at at its own time, not its pixel's; where
//!   a pixel holds more than one edge (zoomed out), the record's changes in
//!   it are looked at too, so a step at an edge is marked at any zoom.

use std::collections::HashMap;

use ecolor::Color32;
use emath::{Pos2, Rect};
use epaint::{CornerRadius, Stroke};
use num::{BigUint, ToPrimitive};
use surfer_translation_types::{TranslatedValue, ValueKind, VariableValue};

use crate::analog_signal_cache::{AnalogSignalCache, is_nan_unrecorded};
use crate::displayed_item::DisplayedFieldRef;
use crate::displayed_item::{AnalogSettings, DisplayedItemRef, DisplayedVariable};
use crate::drawing_canvas::{
    DigitalDrawingCommands, DigitalDrawingType, DrawingCommands, DrawnRegion, VariableDrawCommands,
};
use crate::message::Message;
use crate::view::DrawingContext;
use crate::wave_container::{VariableRef, WaveContainer};
use crate::wave_data::WaveData;

/// The fields of a stat-sim probability record, in the order drawn from the
/// bottom up
pub const STATSIM_FIELDS: [&str; 3] = ["p0", "px", "p1"];

/// The thresholds of the logic view, low and high: the ones set for the row,
/// or 30 % and 70 % of the signal's range (0.3 and 0.7 for a probability, of
/// VDD for a voltage that swings rail to rail)
#[must_use]
pub fn logic_thresholds(settings: &AnalogSettings, cache: &AnalogSignalCache) -> (f64, f64) {
    if let Some(thresholds) = settings.logic_thresholds {
        return thresholds;
    }
    let (mut lo, mut hi) = (cache.global_min, cache.global_max);
    if !lo.is_finite() || !hi.is_finite() || lo >= hi {
        // (a signal that never moves has no range of its own: 0..1, or as
        // far as its value is outside that)
        let v = if lo.is_finite() { lo } else { 0.0 };
        (lo, hi) = (v.min(0.0), v.max(1.0));
    }
    (lo + 0.3 * (hi - lo), lo + 0.7 * (hi - lo))
}

/// A logic value of the logic view
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Logic {
    Low,
    High,
    /// Between the thresholds
    Mid,
    /// Not a number (undefined, high impedance)
    Undef,
    /// A span that was not recorded
    Unrecorded,
}

/// The logic value of `v`: 0 at or below `lo`, 1 at or above `hi`, x
/// between (one threshold, `lo == hi`: 1 from it on)
#[must_use]
pub fn classify(v: f64, lo: f64, hi: f64) -> Logic {
    if is_nan_unrecorded(v) {
        Logic::Unrecorded
    } else if v.is_nan() {
        Logic::Undef
    } else if v >= hi {
        Logic::High
    } else if v <= lo {
        Logic::Low
    } else {
        Logic::Mid
    }
}

/// One change of the logic view: from pixel `px` on the value is `value`;
/// `glitch` when the value went elsewhere and back inside the pixel before
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct LogicChange {
    pub px: f32,
    pub value: Logic,
    pub glitch: bool,
}

/// The logic view of `cache` over pixels `0..end_px`, `time_at` giving the
/// time of a pixel's left edge.  A pixel holds the value the signal has at
/// its end; one in which the signal crosses a threshold and comes back is a
/// glitch (drawn as an edge, never lost when zoomed out).  The last change
/// is at `end_px`, closing the one before.
pub fn logic_changes(
    cache: &AnalogSignalCache,
    (lo, hi): (f64, f64),
    time_at: impl Fn(f64) -> u64,
    end_px: f32,
    last_time: u64,
) -> Vec<LogicChange> {
    let mut changes: Vec<LogicChange> = vec![];
    let mut px = 0.0f32;
    while px < end_px {
        let t0 = time_at(f64::from(px));
        if t0 > last_time {
            break;
        }
        let t1 = time_at(f64::from(px) + 1.0)
            .saturating_sub(1)
            .max(t0)
            .min(last_time);
        let Some(v_end) = cache.value_at(t1) else {
            px += 1.0;
            continue; // (before the first event: nothing to draw)
        };
        let value = classify(v_end, lo, hi);
        // what the signal does inside the pixel: does it cross?
        let crossed = cache.query_time_range(t0, t1).is_some_and(|(min, max)| {
            let (a, b) = (classify(min, lo, hi), classify(max, lo, hi));
            a != b || (max.is_nan() && !min.is_nan())
        });
        match changes.last() {
            Some(last) if last.value == value => {
                // the same value at both ends: a glitch if it left it
                if crossed && value != Logic::Mid {
                    changes.push(LogicChange {
                        px,
                        value,
                        glitch: true,
                    });
                }
            }
            _ => changes.push(LogicChange {
                px,
                value,
                glitch: false,
            }),
        }
        px += 1.0;
    }
    if let Some(last) = changes.last().copied() {
        changes.push(LogicChange {
            px: end_px,
            value: last.value,
            glitch: false,
        });
    }
    changes
}

fn logic_region(change: &LogicChange) -> DrawnRegion {
    let inner = match change.value {
        Logic::Low => Some(TranslatedValue {
            value: "0".to_string(),
            kind: ValueKind::Normal,
        }),
        Logic::High => Some(TranslatedValue {
            value: "1".to_string(),
            kind: ValueKind::Normal,
        }),
        Logic::Mid | Logic::Undef => Some(TranslatedValue {
            value: "x".to_string(),
            kind: ValueKind::Undef,
        }),
        Logic::Unrecorded => None,
    };
    DrawnRegion::new(inner, change.glitch)
}

/// Whether a real signal in the logic view is taken for a clock (its rising
/// edges are where the stat-sim rows look for hazards): its name, or for a
/// field of a stat-sim record the record's name, has `clk` or `clock` in it
#[must_use]
pub fn is_clock_name(variable: &VariableRef) -> bool {
    let clockish = |s: &str| {
        let s = s.to_lowercase();
        s.contains("clk") || s.contains("clock")
    };
    let field = variable.name.to_lowercase();
    if STATSIM_FIELDS.contains(&field.as_str()) {
        // (p1 rises with the clock; p0 and px do not)
        field == "p1" && variable.path.strs.last().is_some_and(|s| clockish(s))
    } else {
        clockish(&variable.name)
    }
}

/// The first time in `t0..=t1` at which the line of `cache` is at or above
/// `hi` (`t1` if it never is: the pixel ends high)
fn rise_time(cache: &AnalogSignalCache, hi: f64, t0: u64, t1: u64) -> u64 {
    let high = |t: u64| cache.value_at(t).is_some_and(|v| v >= hi);
    if high(t0) {
        return t0;
    }
    // (low at `low`, high at `high_t`)
    let (mut low, mut high_t) = (t0, t1);
    while high_t - low > 1 {
        let mid = low + (high_t - low) / 2;
        if high(mid) {
            high_t = mid;
        } else {
            low = mid;
        }
    }
    high_t
}

/// The draw commands of the logic view of a signal whose analog cache is
/// `cache`; with `clock`, its rising edges as sample edges
#[allow(clippy::too_many_arguments)]
pub(crate) fn logic_draw_commands(
    cache: &AnalogSignalCache,
    settings: &AnalogSettings,
    time_at: impl Fn(f64) -> u64,
    view_width: f32,
    last_time: u64,
    display_id: DisplayedItemRef,
    local_msgs: Vec<Message>,
    clock: bool,
) -> VariableDrawCommands {
    let thresholds = logic_thresholds(settings, cache);
    let end_px = view_width.floor().max(0.0) + 1.0;
    let changes = logic_changes(cache, thresholds, &time_at, end_px, last_time);
    // (every pixel in which the line changes, before the closing change;
    // its edge: a rise to 1 that is not a glitch)
    let mut sample_edges = vec![];
    if clock {
        for pair in changes.windows(2) {
            let (before, change) = (pair[0], pair[1]);
            if change.px >= end_px {
                continue;
            }
            let t0 = time_at(f64::from(change.px));
            let t1 = time_at(f64::from(change.px) + 1.0)
                .saturating_sub(1)
                .max(t0)
                .min(last_time);
            let rises =
                change.value == Logic::High && before.value != Logic::High && !change.glitch;
            sample_edges.push(SampleSpan {
                px: change.px,
                edge: rises.then(|| rise_time(cache, thresholds.1, t0, t1)),
                from: t0,
                to: t1,
                high: Some(thresholds.1),
            });
        }
    }
    let mut commands = DigitalDrawingCommands {
        drawing_type: DigitalDrawingType::Bool,
        values: vec![],
    };
    for change in &changes {
        commands.push((change.px, logic_region(change)));
    }
    let mut local_commands = HashMap::new();
    local_commands.insert(vec![], DrawingCommands::Digital(commands));
    VariableDrawCommands {
        draw_clock_edges: false,
        clock_edges: vec![],
        sample_edges,
        display_id,
        local_commands,
        local_msgs,
    }
}

// --- stat-sim ---

/// The variables `p0`, `px` and `p1` (as [`STATSIM_FIELDS`]) of the scope of
/// `variable`, when it is a field of a stat-sim probability record
#[must_use]
pub fn statsim_siblings(waves: &WaveContainer, variable: &VariableRef) -> Option<[VariableRef; 3]> {
    if !STATSIM_FIELDS.contains(&variable.name.to_lowercase().as_str()) {
        return None;
    }
    let in_scope = waves.variables_in_scope(&variable.path);
    let find = |name: &str| {
        in_scope
            .iter()
            .find(|v| v.name.eq_ignore_ascii_case(name))
            .cloned()
    };
    Some([
        find(STATSIM_FIELDS[0])?,
        find(STATSIM_FIELDS[1])?,
        find(STATSIM_FIELDS[2])?,
    ])
}

/// One pixel of the stat-sim view
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct StatSimColumn {
    pub px: f32,
    /// At the end of the pixel, as [`STATSIM_FIELDS`]: p0, px, p1
    pub p: [f64; 3],
    /// One of them is on a ramp somewhere in the pixel: the data is not
    /// stable
    pub ramping: bool,
    /// The probability of invalid data is not 0 somewhere in the pixel
    pub invalid: bool,
}

impl StatSimColumn {
    /// Data sampled here would be a timing hazard
    #[must_use]
    pub fn hazard(&self) -> bool {
        self.ramping || self.invalid
    }
}

fn real_of(value: &VariableValue) -> Option<f64> {
    match value {
        VariableValue::BigUint(bits) => bits.to_u64().map(f64::from_bits),
        VariableValue::String(s) => s.trim().parse().ok(),
    }
}

/// Below this a probability is 0 (the numbers of a resolution are sums)
const P_EPSILON: f64 = 1e-12;

/// What `variable` does over `t0..=t1`: its value at `t1`, whether it is on
/// a ramp anywhere there, and its largest value there (`None`: no value yet
/// or not loaded).  Every event inside the span is looked at (up to a
/// limit, past which the span counts as ramping: it is not stable).
fn span_of(
    waves: &WaveContainer,
    variable: &VariableRef,
    t0: u64,
    t1: u64,
) -> Option<(f64, bool, f64)> {
    const MAX_EVENTS: usize = 64;
    let mut t = t0;
    let mut ramping = false;
    let mut max = f64::NEG_INFINITY;
    for _ in 0..MAX_EVENTS {
        let q = waves.query_variable(variable, &BigUint::from(t)).ok()??;
        let (_, value) = q.current.as_ref()?;
        let v = real_of(value)?;
        max = max.max(v);
        if let Some((level, slope, _)) = q.ramp
            && slope != 0.0
        {
            ramping = true;
            // (the most a ramp reaches is at one end of it)
            max = max.max(level);
        }
        match q.next.and_then(|n| n.to_u64()) {
            Some(next) if next <= t1 => t = next,
            _ => {
                let q = waves.query_variable(variable, &BigUint::from(t1)).ok()??;
                let v_end = real_of(&q.current?.1)?;
                return Some((v_end, ramping, max.max(v_end)));
            }
        }
    }
    let q = waves.query_variable(variable, &BigUint::from(t1)).ok()??;
    let v_end = real_of(&q.current?.1)?;
    Some((v_end, true, max.max(v_end)))
}

/// The stat-sim view of the record of `fields` (as [`statsim_siblings`])
/// over pixels `0..end_px`
pub fn statsim_columns(
    waves: &WaveContainer,
    fields: &[VariableRef; 3],
    time_at: impl Fn(f64) -> u64,
    end_px: f32,
    last_time: u64,
) -> Vec<StatSimColumn> {
    let mut columns = vec![];
    let mut px = 0.0f32;
    while px < end_px {
        let t0 = time_at(f64::from(px));
        if t0 > last_time {
            break;
        }
        let t1 = time_at(f64::from(px) + 1.0)
            .saturating_sub(1)
            .max(t0)
            .min(last_time);
        let spans: Vec<_> = fields.iter().map(|f| span_of(waves, f, t0, t1)).collect();
        if let [Some(p0), Some(pxx), Some(p1)] = spans[..] {
            columns.push(StatSimColumn {
                px,
                p: [p0.0, pxx.0, p1.0],
                ramping: p0.1 || pxx.1 || p1.1,
                invalid: pxx.2 > P_EPSILON,
            });
        }
        px += 1.0;
    }
    columns
}

/// What a stat-sim row draws
pub struct StatSimDrawingCommands {
    pub columns: Vec<StatSimColumn>,
    /// The signals of the fields are being loaded
    pub loading: bool,
    /// p0, px and p1 of the record
    pub fields: [VariableRef; 3],
    /// The pixels of the clock edges at which the record is not stable
    /// ([`mark_hazard_edges`])
    pub hazard_edges: Vec<f32>,
}

/// Whether the record of `fields` is not stable at `t`: one of them on a
/// ramp that began before `t` (a ramp that begins at `t` has its old level
/// there: a flop's output, scheduled at the edge that samples it), changing
/// at `t` itself (a step at the clock edge: what it samples is the old
/// value or the new), or px not 0
#[must_use]
pub fn statsim_hazard_at(waves: &WaveContainer, fields: &[VariableRef; 3], t: u64) -> bool {
    let at = BigUint::from(t);
    fields.iter().enumerate().any(|(i, f)| {
        let Ok(Some(q)) = waves.query_variable(f, &at) else {
            return false;
        };
        let ramping = q
            .ramp
            .as_ref()
            .is_some_and(|(_, slope, began)| *slope != 0.0 && *began < at);
        let value = |q: &crate::wave_container::QueryResult| {
            q.current.as_ref().and_then(|(_, v)| real_of(v))
        };
        let stepping = t > 0
            && q.current
                .as_ref()
                .is_some_and(|(changed, _)| *changed == at)
            && waves
                .query_variable(f, &BigUint::from(t - 1))
                .ok()
                .flatten()
                .is_some_and(|before| value(&before) != value(&q));
        // (px: index 1, as STATSIM_FIELDS)
        let invalid = i == 1
            && q.current
                .as_ref()
                .and_then(|(_, v)| real_of(v))
                .is_some_and(|v| v > P_EPSILON);
        ramping || stepping || invalid
    })
}

/// A pixel of a clock row that a stat-sim row looks at: the pixel, the
/// rising edge in it (if one is drawn there), the times it covers and, for
/// a real in the logic view, the high threshold (none: a digital clock,
/// high when its value is 1)
#[derive(Clone, Debug, PartialEq)]
pub struct SampleSpan {
    pub px: f32,
    pub edge: Option<u64>,
    pub from: u64,
    pub to: u64,
    pub high: Option<f64>,
}

/// The changes of one field looked at in one pixel (zoomed out): beyond
/// them a pixel's other edges are not looked at (its edge is)
const SPAN_CHANGES: usize = 16;

/// Whether `clock` rises at exactly `t`: a digital clock from 0 to 1, a
/// real through `high`
fn clock_rises_at(waves: &WaveContainer, clock: &VariableRef, high: Option<f64>, t: u64) -> bool {
    if t == 0 {
        return false;
    }
    let at = |t: u64| {
        waves
            .query_variable(clock, &BigUint::from(t))
            .ok()
            .flatten()
            .and_then(|q| q.current)
    };
    let (Some(now), Some(before)) = (at(t), at(t - 1)) else {
        return false;
    };
    match high {
        Some(hi) => {
            real_of(&now.1).is_some_and(|v| v >= hi) && real_of(&before.1).is_some_and(|v| v < hi)
        }
        None => {
            let bit = |v: &VariableValue| match v {
                VariableValue::BigUint(b) => {
                    (*b <= BigUint::from(1u8)).then(|| *b == BigUint::from(1u8))
                }
                VariableValue::String(s) => match s.as_str() {
                    "1" => Some(true),
                    "0" => Some(false),
                    _ => None,
                },
            };
            now.0 == BigUint::from(t) && bit(&now.1) == Some(true) && bit(&before.1) == Some(false)
        }
    }
}

/// Whether, in a pixel that holds more than its edge, a field of the record
/// changes at a rising edge of `clock` at which the record is not stable
fn hazard_in_span(
    waves: &WaveContainer,
    fields: &[VariableRef; 3],
    clock: &VariableRef,
    span: &SampleSpan,
) -> bool {
    fields.iter().any(|f| {
        let mut t = span.from;
        let mut seen = 0;
        while t <= span.to && seen < SPAN_CHANGES {
            let Ok(Some(q)) = waves.query_variable(f, &BigUint::from(t)) else {
                return false;
            };
            if q.current
                .as_ref()
                .is_some_and(|(c, _)| *c == BigUint::from(t))
            {
                seen += 1;
                if Some(t) != span.edge
                    && clock_rises_at(waves, clock, span.high, t)
                    && statsim_hazard_at(waves, fields, t)
                {
                    return true;
                }
            }
            match q.next.and_then(|n| n.to_u64()) {
                Some(n) if n > t => t = n,
                _ => break,
            }
        }
        false
    })
}

/// Marks in every stat-sim row of `commands` the clock edges (a pixel of a
/// clock row, and the clock) at which its record is not stable.  The edges
/// of a record's own fields are not looked at in its row (a clock that is
/// itself a stat-sim record ramps at every edge of its own).
pub(crate) fn mark_hazard_edges(
    waves: &WaveContainer,
    commands: &mut HashMap<DisplayedFieldRef, DrawingCommands>,
    spans: Vec<(SampleSpan, VariableRef)>,
) {
    if spans.is_empty() {
        return;
    }
    for command in commands.values_mut() {
        let DrawingCommands::StatSim(row) = command else {
            continue;
        };
        if row.loading {
            continue;
        }
        let record = &row.fields[0].path;
        let mut marked: Vec<f32> = spans
            .iter()
            .filter(|(_, clock)| clock.path != *record)
            .filter(|(span, clock)| {
                span.edge
                    .is_some_and(|t| statsim_hazard_at(waves, &row.fields, t))
                    || (span.to > span.from && hazard_in_span(waves, &row.fields, clock, span))
            })
            .map(|(span, _)| span.px)
            .collect();
        marked.sort_by(f32::total_cmp);
        marked.dedup();
        row.hazard_edges = marked;
    }
}

pub(crate) fn statsim_draw_commands(
    displayed_variable: &DisplayedVariable,
    display_id: DisplayedItemRef,
    waves: &WaveData,
    view_width: f32,
    viewport_idx: usize,
) -> Option<VariableDrawCommands> {
    let wave_container = waves.inner.as_waves()?;
    let fields = statsim_siblings(wave_container, &displayed_variable.variable_ref)?;
    let unloaded: Vec<VariableRef> = fields
        .iter()
        .filter(|f| {
            wave_container
                .signal_id(f)
                .is_ok_and(|id| !wave_container.is_signal_loaded(&id))
        })
        .cloned()
        .collect();

    let viewport = &waves.viewports[viewport_idx];
    let range = waves.time_range();
    let last_time = range.end.to_u64().unwrap_or(0);
    let time_at = |px: f64| {
        viewport
            .as_absolute_time(px, view_width, range)
            .0
            .to_u64()
            .unwrap_or(0)
    };
    let loading = !unloaded.is_empty();
    let columns = if loading {
        vec![]
    } else {
        statsim_columns(
            wave_container,
            &fields,
            time_at,
            view_width.floor().max(0.0) + 1.0,
            last_time,
        )
    };
    let local_msgs = if loading {
        vec![Message::LoadVariables(unloaded)]
    } else {
        vec![]
    };

    let mut local_commands = HashMap::new();
    local_commands.insert(
        vec![],
        DrawingCommands::StatSim(StatSimDrawingCommands {
            columns,
            loading,
            fields,
            hazard_edges: vec![],
        }),
    );
    Some(VariableDrawCommands {
        draw_clock_edges: false,
        clock_edges: vec![],
        sample_edges: vec![],
        display_id,
        local_commands,
        local_msgs,
    })
}

/// The shade behind the pixels where the data is not stable
const HAZARD: Color32 = Color32::from_rgba_premultiplied(96, 64, 0, 96);
/// The mark of a clock edge that samples data that is not stable
const HAZARD_EDGE: Color32 = Color32::from_rgb(235, 64, 52);

/// Draw a stat-sim row.  Per pixel, from the bottom: p1 (the row's colour),
/// px (the colour of undefined values) and p0 (the row's colour, faint),
/// and a line at p1 + px/2: high for a 1, low for a 0, in the middle for an
/// invalid value, between them as the probabilities are.  The pixels where
/// the data is not stable (on a ramp, or px not 0) are shaded amber; a clock
/// edge at which it is not is marked red across the row, with a notch at
/// its top.
pub fn draw_statsim(
    commands: &StatSimDrawingCommands,
    color: Color32,
    offset: f32,
    height_scaling_factor: f32,
    ctx: &mut DrawingContext,
) {
    let row_height = ctx.cfg.line_height * height_scaling_factor;
    if commands.loading {
        let pos = (ctx.to_screen)(ctx.cfg.canvas_size.x * 0.5, offset + row_height * 0.5);
        ctx.painter.text(
            pos,
            emath::Align2::CENTER_CENTER,
            "Loading p0/p1/px...",
            egui::FontId::monospace(ctx.cfg.text_size),
            ctx.theme.foreground.gamma_multiply(0.6),
        );
        return;
    }

    // (bottom up: p1, px, p0 -- indices into StatSimColumn::p)
    let order = [
        (2, color.gamma_multiply(0.45)),
        (1, ctx.theme.variable_undef),
        (0, color.gamma_multiply(0.12)),
    ];
    // (a margin, as the other rows have)
    let top = offset + row_height * 0.1;
    let height = row_height * 0.8;
    let y_at = |fraction: f64| top + height * (1.0 - fraction.clamp(0.0, 1.0) as f32);

    let mut line: Vec<Pos2> = vec![];
    for (i, column) in commands.columns.iter().enumerate() {
        let x0 = column.px;
        let x1 = commands
            .columns
            .get(i + 1)
            .map_or(column.px + 1.0, |next| next.px);
        if column.hazard() {
            let rect = Rect::from_two_pos(
                (ctx.to_screen)(x0, offset),
                (ctx.to_screen)(x1, offset + row_height),
            );
            ctx.painter.rect_filled(rect, CornerRadius::ZERO, HAZARD);
        }
        let p = column
            .p
            .map(|p| if p.is_finite() { p.max(0.0) } else { 0.0 });
        let total: f64 = p.iter().sum();
        let scale = if total > 1.0 { 1.0 / total } else { 1.0 };
        let mut below = 0.0;
        for (index, fill) in order {
            if p[index] <= 0.0 {
                continue;
            }
            let above = below + p[index] * scale;
            let rect = Rect::from_two_pos(
                (ctx.to_screen)(x0, y_at(above)),
                (ctx.to_screen)(x1, y_at(below)),
            );
            ctx.painter.rect_filled(rect, CornerRadius::ZERO, fill);
            below = above;
        }
        let y = y_at((p[2] + p[1] * 0.5) * scale);
        if line
            .last()
            .is_some_and(|last| (last.x - (ctx.to_screen)(x0, y).x).abs() > 1.5)
        {
            draw_line(&mut line, color, ctx);
        }
        line.push((ctx.to_screen)(x0, y));
        line.push((ctx.to_screen)(x1, y));
    }
    draw_line(&mut line, color, ctx);

    for &x in &commands.hazard_edges {
        let top_px = (ctx.to_screen)(x, offset);
        let bottom = (ctx.to_screen)(x, offset + row_height);
        ctx.painter
            .line_segment([top_px, bottom], Stroke::new(2.0, HAZARD_EDGE));
        let notch = (row_height * 0.18).clamp(3.0, 6.0);
        ctx.painter.add(epaint::PathShape::convex_polygon(
            vec![
                top_px + emath::vec2(-notch, 0.0),
                top_px + emath::vec2(notch, 0.0),
                top_px + emath::vec2(0.0, notch * 1.4),
            ],
            HAZARD_EDGE,
            Stroke::NONE,
        ));
    }
}

fn draw_line(line: &mut Vec<Pos2>, color: Color32, ctx: &mut DrawingContext) {
    if line.len() > 1 {
        ctx.painter.add(epaint::PathShape::line(
            std::mem::take(line),
            Stroke::new(1.5, color),
        ));
    }
    line.clear();
}
