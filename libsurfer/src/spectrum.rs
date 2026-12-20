//! Spectra: signals that carry a spectrum at every event, and the pane that
//! shows them against frequency.
//!
//! An RF signal of an event-driven simulation (nvc `--std=2040`, stat-sim
//! `rf`) is a record that holds the lines of a spectrum: the complex
//! amplitude of each line, the carrier and the line spacing.  A dump has it
//! as a scope of real variables and nothing says it is a spectrum, so it is
//! recognised by its shape (see [`spectrum_of`]):
//!
//! - real variables `freq` (Hz, the carrier: line 0) and `df` (Hz, the
//!   spacing of the lines) in the scope;
//! - one or more arrays of lines, each a run of scopes `NAME[0]` ..
//!   `NAME[N-1]` holding two reals, the line's real and imaginary parts
//!   (`i`/`q`, `re`/`im` or `real`/`imag`).  Several arrays are several sets
//!   of lines on the same grid, such as two polarisations: their powers add.
//! - optionally `seq`, which changes at every event (an event that leaves
//!   every number as it was is still an event).
//!
//! A carrier below 0 Hz means nothing is on the net, and `seq` = 0 that
//! nothing was ever written to it.  Line `k` is at `freq + k df` in natural
//! order; in FFT order (stat-sim's, the default) the upper half of the lines
//! are the negative offsets, `k - N`.
//!
//! Amplitudes are taken to be in √W, so the power of a line is
//! `re² + im²` W, shown in dBm unless the pane is set to dB or magnitude.
//!
//! The pane shows the spectrum in force at the cursor, or a waterfall of the
//! events in the active viewport (frequency across, time down; a click moves
//! the cursor to that event).

use std::collections::HashMap;
use std::sync::Arc;

use ecolor::Color32;
use egui::{ColorImage, TextureHandle, TextureOptions, Ui};
use egui_plot::{
    HLine, HoverPosition, Legend, Line, LineStyle, Plot, PlotImage, PlotPoint, PlotPoints, Points,
    Text, VLine,
};
use num::{BigInt, BigUint, ToPrimitive};
use surfer_translation_types::VariableValue;

use crate::fft::{
    FFT_KEY_PREFIX, FFT_POINTS, FftSettings, FftSource, FftSpan, FftWindow, fft_key, fft_source,
    take_fft,
};
use crate::freq_table::{Plot as TablePlot, Table, TableKind, unwrap_deg};
use crate::message::Message;
use crate::system_state::SystemState;
use crate::time::{TimeFormatter, TimeUnit};
use crate::wave_container::{ScopeRef, ScopeRefExt, VariableRef, VariableRefExt, WaveContainer};
use crate::wave_data::WaveData;

/// The names a line's two parts go by: (real part, imaginary part)
pub const LINE_PARTS: [(&str, &str); 3] = [("i", "q"), ("re", "im"), ("real", "imag")];

/// The (real part, imaginary part) of a line
pub type LineVars = (VariableRef, VariableRef);

/// One array of lines of a spectrum record: `name[0]` .. `name[N-1]`
#[derive(Debug, Clone, PartialEq)]
pub struct LineSet {
    pub name: String,
    /// (real part, imaginary part) of each line, line 0 first
    pub lines: Vec<LineVars>,
}

/// A scope that holds a spectrum (see the module's description)
#[derive(Debug, Clone, PartialEq)]
pub struct SpectrumRecord {
    pub scope: ScopeRef,
    pub freq: VariableRef,
    pub df: VariableRef,
    pub seq: Option<VariableRef>,
    /// All of the same length, at least one
    pub sets: Vec<LineSet>,
}

impl SpectrumRecord {
    /// Lines per set
    #[must_use]
    pub fn lines(&self) -> usize {
        self.sets.first().map_or(0, |s| s.lines.len())
    }

    /// Every variable of the record
    #[must_use]
    pub fn variables(&self) -> Vec<VariableRef> {
        let mut vars = vec![self.freq.clone(), self.df.clone()];
        vars.extend(self.seq.iter().cloned());
        for set in &self.sets {
            for (re, im) in &set.lines {
                vars.push(re.clone());
                vars.push(im.clone());
            }
        }
        vars
    }

    /// A short name: the record and the two scopes above it
    #[must_use]
    pub fn short_name(&self) -> String {
        let strs = self.scope.strs();
        let from = strs.len().saturating_sub(3);
        strs[from..].join(".")
    }
}

fn is_real(waves: &WaveContainer, variable: &VariableRef) -> bool {
    waves
        .variable_meta(variable)
        .is_ok_and(|m| m.encoding == surfer_translation_types::VariableEncoding::Real)
}

/// `name[k]` as (name, k)
fn indexed(name: &str) -> Option<(&str, usize)> {
    let open = name.rfind('[')?;
    let index = name[open + 1..].strip_suffix(']')?.trim().parse().ok()?;
    Some((&name[..open], index))
}

/// The spectrum `scope` holds, if it has the shape of one
#[must_use]
pub fn spectrum_of(waves: &WaveContainer, scope: &ScopeRef) -> Option<SpectrumRecord> {
    let vars = waves.variables_in_scope(scope);
    let find = |name: &str| vars.iter().find(|v| v.name.eq_ignore_ascii_case(name));
    let freq = find("freq").filter(|v| is_real(waves, v))?.clone();
    let df = find("df").filter(|v| is_real(waves, v))?.clone();
    let seq = find("seq").cloned();

    // the arrays of lines, by name, in the order they come
    let mut sets: Vec<(String, Vec<Option<LineVars>>)> = vec![];
    for child in waves.child_scopes(scope).ok()? {
        let Some((name, k)) = child.strs().last().and_then(|s| indexed(s)) else {
            continue;
        };
        let parts = waves.variables_in_scope(&child);
        if parts.len() != 2 {
            continue;
        }
        let part = |n: &str| parts.iter().find(|v| v.name.eq_ignore_ascii_case(n));
        let Some(line) = LINE_PARTS.iter().find_map(|(re, im)| {
            let (re, im) = (part(re)?, part(im)?);
            (is_real(waves, re) && is_real(waves, im)).then(|| (re.clone(), im.clone()))
        }) else {
            continue;
        };
        let at = match sets.iter().position(|(n, _)| n == name) {
            Some(at) => at,
            None => {
                sets.push((name.to_string(), vec![]));
                sets.len() - 1
            }
        };
        let lines = &mut sets[at].1;
        if lines.len() <= k {
            lines.resize(k + 1, None);
        }
        lines[k] = Some(line);
    }
    // whole arrays only, all of one length
    let sets: Vec<LineSet> = sets
        .into_iter()
        .filter_map(|(name, lines)| {
            let lines: Option<Vec<_>> = lines.into_iter().collect();
            Some(LineSet {
                name,
                lines: lines?,
            })
        })
        .collect();
    let n = sets.first()?.lines.len();
    if n == 0 || sets.iter().any(|s| s.lines.len() != n) {
        return None;
    }
    Some(SpectrumRecord {
        scope: scope.clone(),
        freq,
        df,
        seq,
        sets,
    })
}

/// Every spectrum of the design, in hierarchy order (at most `limit`)
#[must_use]
pub fn find_spectra(waves: &WaveContainer, limit: usize) -> Vec<SpectrumRecord> {
    let mut found = vec![];
    let mut stack: Vec<ScopeRef> = waves.root_scopes().into_iter().rev().collect();
    while let Some(scope) = stack.pop() {
        if found.len() >= limit {
            break;
        }
        if let Some(record) = spectrum_of(waves, &scope) {
            found.push(record);
            continue; // the lines are not spectra of their own
        }
        if let Ok(children) = waves.child_scopes(&scope) {
            stack.extend(children.into_iter().rev());
        }
    }
    found
}

/// Where line `k` of `n` sits, in lines from the carrier
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, serde::Serialize, serde::Deserialize)]
pub enum LineOrder {
    /// `k` for the lower half, `k - n` for the upper (stat-sim's)
    #[default]
    Fft,
    /// `k`
    Natural,
}

impl LineOrder {
    #[must_use]
    pub fn offset(self, k: usize, n: usize) -> i64 {
        let (k, n) = (k as i64, n as i64);
        match self {
            LineOrder::Fft if k >= n / 2 && n > 1 => k - n,
            _ => k,
        }
    }
}

/// How the power of a line is shown
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, serde::Serialize, serde::Deserialize)]
pub enum PowerScale {
    /// 10 log10(P / 1 mW), the amplitudes taken as √W
    #[default]
    Dbm,
    /// 10 log10(P)
    Db,
    /// |X| = √P
    Magnitude,
}

impl PowerScale {
    #[must_use]
    pub fn of(self, power: f64) -> f64 {
        match self {
            PowerScale::Dbm => 10.0 * (power.max(1e-300) / 1e-3).log10(),
            PowerScale::Db => 10.0 * power.max(1e-300).log10(),
            PowerScale::Magnitude => power.sqrt(),
        }
    }

    #[must_use]
    pub fn unit(self) -> &'static str {
        match self {
            PowerScale::Dbm => "dBm",
            PowerScale::Db => "dB",
            PowerScale::Magnitude => "|X|",
        }
    }

    /// A logarithmic scale (the floor of a plot is a distance below its peak)
    #[must_use]
    pub fn is_log(self) -> bool {
        !matches!(self, PowerScale::Magnitude)
    }
}

/// What a spectrum record holds at each of its events
#[derive(Debug, Clone, PartialEq)]
pub struct SpectrumHistory {
    /// Lines per set
    pub n: usize,
    pub set_names: Vec<String>,
    /// The time of each event, rising
    pub times: Vec<u64>,
    /// The carrier at each event: NaN when nothing is on the net
    pub freq: Vec<f64>,
    pub df: Vec<f64>,
    /// `re² + im²` of each line: event-major, then set, then line.  NaN:
    /// no number (not written, not recorded).
    pub power: Vec<f32>,
    /// The power of every line of each event, W: NaN when nothing is on the
    /// net
    pub total: Vec<f64>,
}

/// The number of a real's value (NaN: none, or not recorded)
fn real_of(value: &VariableValue) -> f64 {
    match value {
        VariableValue::BigUint(bits) => bits.to_u64().map_or(f64::NAN, f64::from_bits),
        VariableValue::String(s) => s.trim().parse().unwrap_or(f64::NAN),
    }
}

/// The changes of `variable` as (time, number); `None` when it is not loaded
fn changes(waves: &WaveContainer, variable: &VariableRef) -> Option<Vec<(u64, f64)>> {
    let id = waves.signal_id(variable).ok()?;
    if !waves.is_signal_loaded(&id) {
        return None;
    }
    let accessor = waves.signal_accessor(id).ok()?;
    Some(
        accessor
            .iter_changes()
            .map(|(t, v)| (t, real_of(&v)))
            .collect(),
    )
}

/// The change times of `variable` (any kind)
fn change_times(waves: &WaveContainer, variable: &VariableRef) -> Option<Vec<u64>> {
    let id = waves.signal_id(variable).ok()?;
    if !waves.is_signal_loaded(&id) {
        return None;
    }
    let accessor = waves.signal_accessor(id).ok()?;
    let mut times: Vec<u64> = accessor.iter_changes().map(|(t, _)| t).collect();
    times.dedup();
    Some(times)
}

/// A walk through the changes of one variable at rising times
struct Cursor<'a> {
    changes: &'a [(u64, f64)],
    at: usize,
}

impl Cursor<'_> {
    /// The number in force at `t` (NaN before the first change)
    fn at(&mut self, t: u64) -> f64 {
        while self.at < self.changes.len() && self.changes[self.at].0 <= t {
            self.at += 1;
        }
        if self.at == 0 {
            f64::NAN
        } else {
            self.changes[self.at - 1].1
        }
    }
}

impl SpectrumHistory {
    /// The events of `record`, from its loaded signals (`None` while any of
    /// them is not loaded)
    #[must_use]
    pub fn build(waves: &WaveContainer, record: &SpectrumRecord) -> Option<Self> {
        let n = record.lines();
        let freq = changes(waves, &record.freq)?;
        let df = changes(waves, &record.df)?;
        let mut lines = vec![];
        for set in &record.sets {
            for (re, im) in &set.lines {
                lines.push((changes(waves, re)?, changes(waves, im)?));
            }
        }
        // the events: the changes of seq, else of any number of the record
        let mut times = match &record.seq {
            Some(seq) => change_times(waves, seq)?,
            None => {
                let mut times: Vec<u64> = freq.iter().chain(&df).map(|c| c.0).collect();
                for (re, im) in &lines {
                    times.extend(re.iter().chain(im).map(|c| c.0));
                }
                times.sort_unstable();
                times
            }
        };
        times.dedup();
        let seq0: Option<Vec<(u64, f64)>> = record.seq.as_ref().and_then(|seq| {
            // seq = 0: never written (an integer: its value as bits)
            let id = waves.signal_id(seq).ok()?;
            let accessor = waves.signal_accessor(id).ok()?;
            Some(
                accessor
                    .iter_changes()
                    .map(|(t, v)| {
                        let zero = match &v {
                            VariableValue::BigUint(b) => *b == BigUint::ZERO,
                            VariableValue::String(s) => s.trim().trim_start_matches('0').is_empty(),
                        };
                        (t, if zero { 0.0 } else { 1.0 })
                    })
                    .collect(),
            )
        });

        let mut f_at = Cursor {
            changes: &freq,
            at: 0,
        };
        let mut df_at = Cursor {
            changes: &df,
            at: 0,
        };
        let mut seq_at = seq0.as_deref().map(|c| Cursor { changes: c, at: 0 });
        let mut line_at: Vec<(Cursor, Cursor)> = lines
            .iter()
            .map(|(re, im)| (Cursor { changes: re, at: 0 }, Cursor { changes: im, at: 0 }))
            .collect();

        let mut h = SpectrumHistory {
            n,
            set_names: record.sets.iter().map(|s| s.name.clone()).collect(),
            times: Vec::with_capacity(times.len()),
            freq: Vec::with_capacity(times.len()),
            df: Vec::with_capacity(times.len()),
            power: Vec::with_capacity(times.len() * line_at.len()),
            total: vec![],
        };
        for t in times {
            let written = seq_at.as_mut().is_none_or(|s| s.at(t) != 0.0);
            let f = f_at.at(t);
            let d = df_at.at(t);
            h.times.push(t);
            h.freq.push(if written && f >= 0.0 { f } else { f64::NAN });
            h.df.push(d);
            for (re, im) in &mut line_at {
                let (re, im) = (re.at(t), im.at(t));
                h.power.push(if written {
                    (re * re + im * im) as f32
                } else {
                    f32::NAN
                });
            }
        }
        h.total = (0..h.times.len())
            .map(|e| {
                if h.silent(e) {
                    f64::NAN
                } else {
                    (0..n).map(|k| h.line_power(e, None, k)).sum()
                }
            })
            .collect();
        Some(h)
    }

    /// The lowest and highest total power of the events that have a
    /// signal, W (`None`: there is none)
    #[must_use]
    pub fn total_range(&self) -> Option<(f64, f64)> {
        let mut live = self.total.iter().copied().filter(|p| p.is_finite());
        let first = live.next()?;
        Some(live.fold((first, first), |(lo, hi), p| (lo.min(p), hi.max(p))))
    }

    /// The event in force at `t`: the last at or before it
    #[must_use]
    pub fn event_at(&self, t: u64) -> Option<usize> {
        self.times.partition_point(|&e| e <= t).checked_sub(1)
    }

    /// Nothing on the net at event `e` (or never written)
    #[must_use]
    pub fn silent(&self, e: usize) -> bool {
        self.freq[e].is_nan()
    }

    /// The frequency of line `k` at event `e`, Hz
    #[must_use]
    pub fn line_freq(&self, e: usize, k: usize, order: LineOrder) -> f64 {
        self.freq[e] + order.offset(k, self.n) as f64 * self.df[e]
    }

    /// The power of line `k` at event `e`: of set `set`, or of all sets
    #[must_use]
    pub fn line_power(&self, e: usize, set: Option<usize>, k: usize) -> f64 {
        let sets = self.set_names.len();
        let base = e * sets * self.n;
        match set {
            Some(s) => f64::from(self.power[base + s * self.n + k]),
            None => (0..sets)
                .map(|s| f64::from(self.power[base + s * self.n + k]))
                .sum(),
        }
    }

    /// The power of every line at event `e`, W (NaN: nothing on the net)
    #[must_use]
    pub fn total_power(&self, e: usize) -> f64 {
        self.total[e]
    }

    /// The events at `t0..=t1`
    #[must_use]
    pub fn events_in(&self, t0: u64, t1: u64) -> std::ops::Range<usize> {
        let first = self.times.partition_point(|&e| e < t0);
        let last = self.times.partition_point(|&e| e <= t1);
        first..last.max(first)
    }
}

/// The colour of `x` in 0..=1 (dark blue through green to yellow)
#[must_use]
pub fn heat(x: f32) -> Color32 {
    const STOPS: [[f32; 3]; 5] = [
        [68.0, 1.0, 84.0],
        [59.0, 82.0, 139.0],
        [33.0, 145.0, 140.0],
        [94.0, 201.0, 98.0],
        [253.0, 231.0, 37.0],
    ];
    let x = x.clamp(0.0, 1.0) * (STOPS.len() - 1) as f32;
    let i = (x.floor() as usize).min(STOPS.len() - 2);
    let f = x - i as f32;
    let c = |j: usize| (STOPS[i][j] + (STOPS[i + 1][j] - STOPS[i][j]) * f).round() as u8;
    Color32::from_rgb(c(0), c(1), c(2))
}

/// A time with an SI prefix and up to 7 significant digits: 298.4215 µs
#[must_use]
pub fn fmt_seconds(t: f64) -> String {
    if t == 0.0 {
        return "0 s".to_string();
    }
    let a = t.abs();
    let (scale, unit) = [
        (1.0, "s"),
        (1e-3, "ms"),
        (1e-6, "µs"),
        (1e-9, "ns"),
        (1e-12, "ps"),
        (1e-15, "fs"),
    ]
    .into_iter()
    .find(|(scale, _)| a >= *scale)
    .unwrap_or((1e-15, "fs"));
    let v = t / scale;
    let digits = 6usize.saturating_sub(v.abs().log10().floor().max(0.0) as usize);
    let s = format!("{v:.digits$}");
    let s = s.trim_end_matches('0').trim_end_matches('.');
    format!("{s} {unit}")
}

/// A frequency with an SI prefix: 2.402 GHz
#[must_use]
pub fn fmt_hz(f: f64) -> String {
    let (scale, unit) = hz_unit(f);
    let v = f / scale;
    let s = format!("{v:.6}");
    let s = s.trim_end_matches('0').trim_end_matches('.');
    format!("{s} {unit}")
}

fn hz_unit(f: f64) -> (f64, &'static str) {
    let a = f.abs();
    if a >= 1e9 {
        (1e9, "GHz")
    } else if a >= 1e6 {
        (1e6, "MHz")
    } else if a >= 1e3 {
        (1e3, "kHz")
    } else {
        (1.0, "Hz")
    }
}

/// A frequency to 4 significant digits ("784.2 kHz", "3.164 MHz"): one
/// found between the points of a sweep
#[must_use]
pub fn fmt_hz4(f: f64) -> String {
    let (scale, unit) = hz_unit(f);
    let v = f / scale;
    let digits = if v.abs() >= 100.0 {
        3
    } else if v.abs() >= 10.0 {
        2
    } else {
        1
    };
    format!("{v:.prec$} {unit}", prec = 4 - digits)
}

/// The grid of a phase axis: steps of 1, 5, 15, 45, 90, 180, 360 ... degrees
fn degree_steps(input: egui_plot::GridInput) -> [f64; 3] {
    const LADDER: [f64; 10] = [
        1.0, 5.0, 15.0, 45.0, 90.0, 180.0, 360.0, 720.0, 1440.0, 2880.0,
    ];
    let i = LADDER
        .iter()
        .position(|&s| s >= input.base_step_size)
        .unwrap_or(LADDER.len())
        .min(LADDER.len() - 3);
    [LADDER[i], LADDER[i + 1], LADDER[i + 2]]
}

/// The waterfall of `t0..t1` as an image of `rows` rows, each an equal slice
/// of the time (the first at `t0`, at the top), and at most `max_cols`
/// columns (frequency).  A pixel is the largest power of what is in force
/// in its slice and line, on the scale `scale` from `top - range` (dark) to
/// `top` (bright); a pixel with nothing is transparent.  Returns the image,
/// its frequency span and the peak (`None`: no signal in `t0..t1`).
#[must_use]
pub fn waterfall_image(
    h: &SpectrumHistory,
    (t0, t1): (u64, u64),
    rows: usize,
    order: LineOrder,
    scale: PowerScale,
    range: f64,
    max_cols: usize,
) -> Option<(ColorImage, (f64, f64), f64)> {
    if h.n == 0 || t1 <= t0 || rows == 0 {
        return None;
    }
    // the events in force somewhere in t0..t1, those with a signal
    let first = h.event_at(t0).unwrap_or(0);
    let last = h.times.partition_point(|&e| e < t1);
    let live: Vec<usize> = (first..last.max(first)).filter(|&e| !h.silent(e)).collect();
    if live.is_empty() {
        return None;
    }
    let (mut fmin, mut fmax, mut df) = (f64::INFINITY, f64::NEG_INFINITY, f64::INFINITY);
    for &e in &live {
        for k in 0..h.n {
            let f = h.line_freq(e, k, order);
            fmin = fmin.min(f);
            fmax = fmax.max(f);
        }
        if h.df[e] > 0.0 {
            df = df.min(h.df[e]);
        }
    }
    if !df.is_finite() {
        df = 1.0;
    }
    // a column per line spacing (and half a spacing round the ends)
    let (f0, f1) = (fmin - df / 2.0, fmax + df / 2.0);
    let cols = (((f1 - f0) / df).round() as usize).clamp(1, max_cols);

    let span = (t1 - t0) as f64;
    let at = |t: u64| (t.clamp(t0, t1) - t0) as f64 / span * rows as f64;
    let mut grid = vec![f64::NEG_INFINITY; rows * cols];
    let mut peak = f64::NEG_INFINITY;
    for &e in &live {
        // in force from its time to the next event's
        let end = h.times.get(e + 1).copied().unwrap_or(t1).min(t1);
        // the rows it is in: from the one of its start to the one before its end
        let r0 = (at(h.times[e]) as usize).min(rows - 1);
        let r1 = ((at(end).ceil() as usize).saturating_sub(1)).clamp(r0, rows - 1);
        for k in 0..h.n {
            let p = h.line_power(e, None, k);
            if p.is_nan() {
                continue;
            }
            let v = scale.of(p);
            peak = peak.max(v);
            let col = ((h.line_freq(e, k, order) - f0) / (f1 - f0) * cols as f64) as usize;
            let col = col.min(cols - 1);
            for row in r0..=r1 {
                let cell = &mut grid[row * cols + col];
                *cell = cell.max(v);
            }
        }
    }
    if !peak.is_finite() {
        return None;
    }
    let bottom = if scale.is_log() { peak - range } else { 0.0 };
    let pixels = grid
        .iter()
        .map(|&v| {
            if v == f64::NEG_INFINITY {
                Color32::TRANSPARENT
            } else {
                heat(((v - bottom) / (peak - bottom).max(1e-30)) as f32)
            }
        })
        .collect();
    Some((ColorImage::new([cols, rows], pixels), (f0, f1), peak))
}

/// What the pane shows
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, serde::Serialize, serde::Deserialize)]
pub enum SpectrumMode {
    /// The spectrum in force at the cursor
    #[default]
    AtCursor,
    /// The events of the active viewport
    Waterfall,
}

impl SpectrumMode {
    #[must_use]
    pub fn parse(s: &str) -> Option<Self> {
        match s {
            "cursor" | "at_cursor" => Some(SpectrumMode::AtCursor),
            "waterfall" => Some(SpectrumMode::Waterfall),
            _ => None,
        }
    }
}

struct CachedHistory {
    generation: (u64, u64),
    end: Option<BigUint>,
    history: Arc<SpectrumHistory>,
}

/// The histories of the spectra of one waveform, shared by the pane and the
/// power rows (`WaveData::spectrum_cache`): each is built once for the data
/// as it is, again when it is reloaded, followed further or replaced.
#[derive(Default)]
pub struct HistoryCache(std::sync::Mutex<HashMap<ScopeRef, CachedHistory>>);

/// The history of `record` in `waves`; `Err` with the variables to load
/// while any of them is not loaded
pub fn history_of(
    waves: &WaveData,
    record: &SpectrumRecord,
) -> Result<Arc<SpectrumHistory>, Vec<VariableRef>> {
    let Some(wc) = waves.inner.as_waves() else {
        return Err(vec![]);
    };
    let generation = (waves.cache_generation, waves.signal_generation);
    let end = wc.max_timestamp();
    let mut cache = waves
        .spectrum_cache
        .0
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    if let Some(c) = cache.get(&record.scope)
        && c.generation == generation
        && c.end == end
    {
        return Ok(c.history.clone());
    }
    match SpectrumHistory::build(wc, record) {
        Some(history) => {
            let history = Arc::new(history);
            cache.insert(
                record.scope.clone(),
                CachedHistory {
                    generation,
                    end,
                    history: history.clone(),
                },
            );
            Ok(history)
        }
        None => Err(record
            .variables()
            .into_iter()
            .filter(|v| {
                wc.signal_id(v)
                    .map(|id| !wc.is_signal_loaded(&id))
                    .unwrap_or(false)
            })
            .collect()),
    }
}

#[derive(PartialEq, Clone)]
struct WaterfallKey {
    scope: ScopeRef,
    generation: u64,
    end: Option<BigUint>,
    span: (u64, u64),
    rows: usize,
    max_cols: usize,
    order: LineOrder,
    scale: PowerScale,
    range: u32,
}

/// The spectrum pane: what it shows and how, kept in the state file
/// (`UserState::spectrum`)
#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
#[serde(default)]
pub struct SpectrumPane {
    pub open: bool,
    /// The spectra shown, in the order they were added
    pub shown: Vec<ScopeRef>,
    pub mode: SpectrumMode,
    pub scale: PowerScale,
    pub order: LineOrder,
    /// Each set of lines (polarisation) on its own instead of their sum
    pub split: bool,
    /// The span of the colours of the waterfall and the floor of the stems
    /// below the peak, dB
    pub range_db: f32,
    /// The spectrum the waterfall is of (index into `shown`)
    pub waterfall_of: usize,
    /// The frequency tables loaded (SPICE AC, noise and HB results:
    /// `freq_table`), by path
    pub tables: Vec<String>,
    /// The columns of them shown at the cursor
    pub columns: Vec<TableColumn>,
    /// At the cursor: frequency on a log axis
    pub log_f: bool,
    /// At the cursor: power, or the phase of complex values, or both (Bode)
    pub y: YAxis,
    /// Bode: read out and draw each curve's gain and phase margins (where
    /// it crosses 0 dB and -180°), as for a loop gain
    pub margins: bool,
    /// At the cursor: the marks A and B (a click, and a shift- or
    /// right-click, on the plot), read out with what lies between them
    pub marks: [Option<SpectrumMark>; 2],
    /// The rows whose FFTs are shown (each a table of one column, under
    /// `fft::fft_key`), in the order they were added
    pub ffts: Vec<VariableRef>,
    /// How the FFTs are taken
    pub fft: FftSettings,
}

/// A mark on the plot at the cursor: a frequency, and the series it reads
/// (a spectrum's lines: the line nearest it; a sweep: its value there).  Its
/// value is read again on every frame, so it follows the cursor.
#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct SpectrumMark {
    pub hz: f64,
    /// The series' name as in the legend; None (or one not shown): the
    /// series with a value nearest the mark
    pub series: Option<String>,
}

/// A frequency: a number, an SI prefix (T, G, M, k, m, u, µ, n, p) and "Hz"
/// if wanted ("2.402GHz", "159k", "1e6")
#[must_use]
pub fn parse_hz(s: &str) -> Option<f64> {
    let s = s.trim();
    let s = s
        .strip_suffix("Hz")
        .or_else(|| s.strip_suffix("hz"))
        .unwrap_or(s)
        .trim_end();
    let (num, mul) = match s.chars().last()? {
        'T' => (&s[..s.len() - 1], 1e12),
        'G' => (&s[..s.len() - 1], 1e9),
        'M' => (&s[..s.len() - 1], 1e6),
        'k' | 'K' => (&s[..s.len() - 1], 1e3),
        // (negative powers: divided, so "5u" is the double nearest 5e-6)
        'm' => (&s[..s.len() - 1], -1e3),
        'u' => (&s[..s.len() - 1], -1e6),
        'µ' => (&s[..s.len() - 'µ'.len_utf8()], -1e6),
        'n' => (&s[..s.len() - 1], -1e9),
        'p' => (&s[..s.len() - 1], -1e12),
        _ => (s, 1.0),
    };
    let n = num.trim().parse::<f64>().ok()?;
    let v = if mul < 0.0 { n / -mul } else { n * mul };
    v.is_finite().then_some(v)
}

/// A series of the plot at the cursor, as the marks see it: plot x (Hz, or
/// log10 Hz), y, sorted by x; stems are lines of a spectrum (a mark takes
/// the nearest), the rest a curve (a mark takes the value between points)
pub struct MarkSeries<'a> {
    pub name: &'a str,
    pub points: &'a [[f64; 2]],
    pub stems: bool,
}

/// Where a mark is on a series: (x, y) of the point it reads
#[must_use]
pub fn mark_on(series: &MarkSeries, x: f64) -> Option<[f64; 2]> {
    let p = series.points;
    if p.is_empty() {
        return None;
    }
    let i = p.partition_point(|q| q[0] < x);
    if series.stems {
        let before = i.checked_sub(1).map(|j| p[j]);
        let after = p.get(i).copied();
        return match (before, after) {
            (Some(b), Some(a)) => Some(if x - b[0] <= a[0] - x { b } else { a }),
            (b, a) => b.or(a),
        };
    }
    if i < p.len() && p[i][0] == x {
        return Some(p[i]);
    }
    if i == 0 || i >= p.len() {
        return None; // (off the sweep)
    }
    let (a, b) = (p[i - 1], p[i]);
    let f = (x - a[0]) / (b[0] - a[0]);
    Some([x, a[1] + f * (b[1] - a[1])])
}

/// The series a mark reads and its point: the one it names if shown, else
/// the one whose point is nearest in x (then the highest)
#[must_use]
pub fn resolve_mark<'a>(
    series: &'a [MarkSeries<'a>],
    x: f64,
    name: Option<&str>,
) -> Option<(&'a str, [f64; 2])> {
    if let Some(n) = name
        && let Some(s) = series.iter().find(|s| s.name == n)
    {
        return mark_on(s, x).map(|p| (s.name, p));
    }
    series
        .iter()
        .filter_map(|s| mark_on(s, x).map(|p| (s.name, p)))
        .min_by(|a, b| {
            (a.1[0] - x)
                .abs()
                .total_cmp(&(b.1[0] - x).abs())
                .then(b.1[1].total_cmp(&a.1[1]))
        })
}

/// The series nearest a click at (x, y) in plot units: of those with a value
/// at x, the one whose value is nearest y (ys: a plot unit's worth of y in
/// x's, so that a click is judged as it looks)
#[must_use]
pub fn series_at(series: &[MarkSeries], x: f64, y: f64) -> Option<String> {
    series
        .iter()
        .filter_map(|s| mark_on(s, x).map(|p| (s.name, (p[1] - y).abs())))
        .min_by(|a, b| a.1.total_cmp(&b.1))
        .map(|(n, _)| n.to_string())
}

/// What lies between marks A and B (each: Hz, y): the readout's last part.
/// dB scales: the difference in dB (and on a log frequency axis the slope
/// per decade); |X|: the ratio; phase: degrees
#[must_use]
pub fn mark_delta(
    a: (f64, f64),
    b: (f64, f64),
    scale: PowerScale,
    y: YAxis,
    log_f: bool,
) -> String {
    let mut out = format!("Δf {}", fmt_hz(b.0 - a.0));
    if a.0 > 0.0 && b.0 > 0.0 && log_f {
        out += &format!("  ×{:.4}", b.0 / a.0);
    }
    let dy = b.1 - a.1;
    match (y, scale) {
        (YAxis::Phase, _) => out += &format!("  Δ {dy:+.2}°"),
        (YAxis::Power | YAxis::Bode, PowerScale::Magnitude) => {
            out += &format!("  Δ {dy:+.4}");
            if a.1 != 0.0 {
                out += &format!("  B/A {:.4}", b.1 / a.1);
            }
        }
        (YAxis::Power | YAxis::Bode, _) => {
            out += &format!("  Δ {dy:+.2} dB");
            if log_f && a.0 > 0.0 && b.0 > 0.0 && a.0 != b.0 {
                out += &format!("  {:+.2} dB/dec", dy / (b.0 / a.0).log10());
            }
        }
    }
    out
}

/// A column of a frequency table, or the ratio of two of the same plot
#[derive(Debug, Clone, PartialEq, Eq, Default, serde::Serialize, serde::Deserialize)]
pub struct TableColumn {
    /// The table's path
    pub table: String,
    /// Which of its plots (from 0)
    pub plot: usize,
    pub column: String,
    /// A ratio: `column` over this column of the same plot, Y/X (a
    /// transfer function)
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub over: Option<String>,
    /// Negated: with `over`, -Y/X, the loop gain measured across an
    /// injection source in the loop (Middlebrook)
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub negate: bool,
}

impl TableColumn {
    /// What it shows: the column's name, or the ratio ("-o/f")
    #[must_use]
    pub fn name(&self) -> String {
        let sign = if self.negate { "-" } else { "" };
        match &self.over {
            Some(x) => format!("{sign}{}/{x}", self.column),
            None => format!("{sign}{}", self.column),
        }
    }

    /// Its name with its file's ("OUT (rc_ac.raw)"; the plot's number too
    /// when the file has several)
    #[must_use]
    pub fn label(&self, plots: usize) -> String {
        if self.table.starts_with(FFT_KEY_PREFIX) {
            return format!("{} (FFT)", self.name());
        }
        let file = file_name(&self.table);
        if plots > 1 {
            format!("{} ({file}, {})", self.name(), self.plot + 1)
        } else {
            format!("{} ({file})", self.name())
        }
    }
}

/// What a table column (or ratio) shows at each point of its plot
#[derive(Debug, Clone, PartialEq)]
pub struct ColumnValues {
    /// |X|², or X for a power-like column (a density)
    pub power: Vec<f64>,
    /// Degrees, (-180, 180]; `None` for a real column
    pub phase: Option<Vec<f64>>,
}

/// The values of `c` in `plot`: the column's, or for a ratio Y/X (and a
/// negated column) the complex quotient's.  A density has no amplitude, so
/// it cannot be divided or negated.
pub fn column_values(plot: &TablePlot, c: &TableColumn) -> Result<ColumnValues, String> {
    let n = plot.freq.len();
    let num = plot
        .column(&c.column)
        .ok_or_else(|| format!("no column {}", c.column))?;
    let den = match &c.over {
        Some(x) => Some(plot.column(x).ok_or_else(|| format!("no column {x}"))?),
        None => None,
    };
    if den.is_none() && !c.negate {
        return Ok(ColumnValues {
            power: (0..n).map(|k| num.power(k)).collect(),
            phase: (0..n).map(|k| num.phase_deg(k)).collect(),
        });
    }
    if let Some(d) = [Some(num), den]
        .into_iter()
        .flatten()
        .find(|d| d.power_like)
    {
        return Err(format!(
            "{} is a power spectral density: it has no amplitude to divide or negate",
            d.name
        ));
    }
    let sign = if c.negate { -1.0 } else { 1.0 };
    let mut power = Vec::with_capacity(n);
    let mut phase = Vec::with_capacity(n);
    for k in 0..n {
        let Some([a, b]) = num.value(k) else {
            unreachable!("not power-like")
        };
        let (re, im) = match den.and_then(|d| d.value(k)) {
            Some([x, y]) => {
                let m = x * x + y * y;
                ((a * x + b * y) / m, (b * x - a * y) / m)
            }
            None => (a, b),
        };
        let (re, im) = (sign * re, sign * im);
        power.push(re * re + im * im);
        phase.push(im.atan2(re).to_degrees());
    }
    Ok(ColumnValues {
        power,
        phase: Some(phase),
    })
}

/// Where a loop gain crosses 0 dB and where its phase crosses -180°
/// (modulo 360°), each in order of frequency
#[derive(Debug, Clone, PartialEq, Default)]
pub struct Margins {
    /// (Hz, phase margin in degrees: 180° plus the phase there, in
    /// (-180, 180])
    pub crossovers: Vec<(f64, f64)>,
    /// (Hz, gain margin in dB: minus the gain there)
    pub phase_crossovers: Vec<(f64, f64)>,
}

/// An angle in degrees brought into (-180, 180]
#[must_use]
pub fn wrap_deg(a: f64) -> f64 {
    let r = a.rem_euclid(360.0);
    if r > 180.0 { r - 360.0 } else { r }
}

/// The margins of a loop gain swept in frequency: `db` its gain in dB and
/// `deg` its phase in degrees, unwrapped, at the frequencies `freq`
/// (ascending, Hz).  Between points both are linear in log f (in f next to
/// a point at 0 Hz).
#[must_use]
pub fn margins(freq: &[f64], db: &[f64], deg: &[f64]) -> Margins {
    let mut m = Margins::default();
    let n = freq.len().min(db.len()).min(deg.len());
    for i in 0..n.saturating_sub(1) {
        let (f0, f1) = (freq[i], freq[i + 1]);
        let (a, b) = (db[i], db[i + 1]);
        let (p, q) = (deg[i], deg[i + 1]);
        if ![f0, f1, a, b, p, q].iter().all(|v| v.is_finite()) {
            continue;
        }
        let hz = |t: f64| {
            if f0 > 0.0 && f1 > 0.0 {
                10f64.powf(f0.log10() + t * (f1.log10() - f0.log10()))
            } else {
                f0 + t * (f1 - f0)
            }
        };
        // (a crossing: from one side to the level or past it, so that a
        // point on the level is counted once)
        if (a > 0.0 && b <= 0.0) || (a < 0.0 && b >= 0.0) {
            let t = a / (a - b);
            m.crossovers
                .push((hz(t), wrap_deg(p + t * (q - p) + 180.0)));
        }
        // -180° + 360° k: u = phase + 180° through multiples of 360°
        // (a phase can pass several in one step: in the order it reaches them)
        let (u, v) = (p + 180.0, q + 180.0);
        let mut at = vec![];
        let mut k = (u.min(v) / 360.0).ceil();
        while k * 360.0 <= u.max(v) {
            let level = k * 360.0;
            if (u < level && v >= level) || (u > level && v <= level) {
                at.push((level - u) / (v - u));
            }
            k += 1.0;
        }
        at.sort_by(f64::total_cmp);
        m.phase_crossovers
            .extend(at.into_iter().map(|t| (hz(t), -(a + t * (b - a)))));
    }
    m
}

/// A one-line readout of the margins of a loop gain
#[must_use]
pub fn margins_text(m: &Margins) -> String {
    let more = |n: usize| {
        if n > 1 {
            format!(" (+{} more)", n - 1)
        } else {
            String::new()
        }
    };
    let gain = match m.crossovers.first() {
        Some((f, pm)) => format!(
            "0 dB at {}, phase margin {pm:.1}°{}",
            fmt_hz4(*f),
            more(m.crossovers.len())
        ),
        None => "no 0 dB crossing".to_string(),
    };
    let phase = match m.phase_crossovers.first() {
        Some((f, gm)) => format!(
            "-180° at {}, gain margin {gm:.1} dB{}",
            fmt_hz4(*f),
            more(m.phase_crossovers.len())
        ),
        None => "the phase does not reach -180°".to_string(),
    };
    format!("{gain}; {phase}")
}

/// What the y axis of the plot at the cursor is
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, serde::Serialize, serde::Deserialize)]
pub enum YAxis {
    /// The power scale (dBm, dB, |X|)
    #[default]
    Power,
    /// The phase of complex table columns, degrees (a sweep unwrapped)
    Phase,
    /// Table columns as a Bode plot: gain in dB above, phase below, against
    /// log frequency, with the margins of a loop gain if asked for
    Bode,
}

impl YAxis {
    #[must_use]
    pub fn parse(s: &str) -> Option<Self> {
        match s {
            "power" => Some(YAxis::Power),
            "phase" => Some(YAxis::Phase),
            "bode" => Some(YAxis::Bode),
            _ => None,
        }
    }
}

impl Default for SpectrumPane {
    fn default() -> Self {
        SpectrumPane {
            open: false,
            shown: vec![],
            mode: SpectrumMode::default(),
            scale: PowerScale::default(),
            order: LineOrder::default(),
            split: false,
            range_db: 80.0,
            waterfall_of: 0,
            tables: vec![],
            columns: vec![],
            log_f: false,
            y: YAxis::default(),
            margins: false,
            marks: [None, None],
            ffts: vec![],
            fft: FftSettings::default(),
        }
    }
}

/// What the spectrum pane keeps from one frame to the next, not saved
/// (`SystemState::spectrum_view`)
#[derive(Default)]
pub struct SpectrumView {
    /// The size of the waterfall's plot area when last drawn, points
    waterfall_px: Option<egui::Vec2>,
    texture: Option<(WaterfallKey, TextureHandle, (f64, f64), f64)>,
    /// The frequency tables read, by path (or why one could not be)
    tables: HashMap<String, Result<Arc<Table>, String>>,
    /// The filter of the columns in the Add… menu
    column_filter: String,
    /// What each FFT in `tables` was taken of, by key: taken again when
    /// that changes
    ffts: HashMap<String, FftTaken>,
}

/// What an FFT was taken of
struct FftTaken {
    entry: Arc<crate::analog_signal_cache::AnalogCacheEntry>,
    t0: u64,
    t1: u64,
    interpolated: bool,
    settings: FftSettings,
}

impl SpectrumView {
    /// The table at `path`, read the first time it is asked for
    pub fn table(&mut self, path: &str) -> Result<Arc<Table>, String> {
        if path.starts_with(FFT_KEY_PREFIX) {
            // (taken by `update_fft`, never read)
            return self
                .tables
                .get(path)
                .cloned()
                .unwrap_or_else(|| Err("not taken yet".to_string()));
        }
        self.tables
            .entry(path.to_string())
            .or_insert_with(|| read_table(path))
            .clone()
    }

    /// The FFTs of `pane`, each taken again where what it is of has changed
    /// since (on every frame the pane is drawn)
    pub fn update_ffts(&mut self, pane: &SpectrumPane, waves: Option<&WaveData>) {
        for var in &pane.ffts {
            let src = waves
                .ok_or_else(|| "no waveform".to_string())
                .and_then(|w| fft_source(w, var, pane.fft.span));
            self.update_fft(var, src, pane.fft);
        }
    }

    /// The FFT of `var` taken again where what it is of has changed since
    /// (or the reason there is none)
    pub fn update_fft(
        &mut self,
        var: &VariableRef,
        src: Result<FftSource, String>,
        settings: FftSettings,
    ) {
        let key = fft_key(var);
        let src = match src {
            Ok(src) => src,
            Err(e) => {
                self.ffts.remove(&key);
                self.tables.insert(key, Err(e));
                return;
            }
        };
        let same = self.ffts.get(&key).is_some_and(|taken| {
            Arc::ptr_eq(&taken.entry, &src.entry)
                && taken.t0 == src.t0
                && taken.t1 == src.t1
                && taken.interpolated == src.interpolated
                && taken.settings == settings
        });
        if same && self.tables.contains_key(&key) {
            return;
        }
        let table = take_fft(&src, &var.full_path_string(), settings).map(Arc::new);
        self.tables.insert(key.clone(), table);
        self.ffts.insert(
            key,
            FftTaken {
                entry: src.entry,
                t0: src.t0,
                t1: src.t1,
                interpolated: src.interpolated,
                settings,
            },
        );
    }

    /// The table at `path` read again (when it is added again)
    pub fn reload(&mut self, path: &str) -> Result<Arc<Table>, String> {
        self.tables.remove(path);
        self.table(path)
    }
}

fn file_name(path: &str) -> String {
    std::path::Path::new(path)
        .file_name()
        .map_or(path.to_string(), |f| f.to_string_lossy().to_string())
}

/// A table's bytes: a raw file's, or, for the store of a SPICE run
/// (`NAME.svcd`, Xyce's or VACASK's), the raw file it keeps.  A raw file
/// that is a link into svcdfs, which is not mounted now, is read from its
/// store (`NAME.raw` beside `NAME.svcd`).
fn read_table(path: &str) -> Result<Arc<Table>, String> {
    let p = std::path::Path::new(path);
    #[cfg(all(not(windows), not(target_arch = "wasm32")))]
    let bytes = if svcd::is_store(p) {
        svcd::spice_raw(p).map_err(|e| format!("{path}: {e}"))?
    } else {
        match std::fs::read(p) {
            Ok(b) => b,
            Err(e) => match raw_store(p) {
                Some(store) => svcd::spice_raw(&store).map_err(|e| format!("{path}: {e}"))?,
                None => return Err(format!("{path}: {e}")),
            },
        }
    };
    // (no Super-VCD stores here)
    #[cfg(not(all(not(windows), not(target_arch = "wasm32"))))]
    let bytes = std::fs::read(p).map_err(|e| format!("{path}: {e}"))?;
    Table::parse(&bytes, path).map(Arc::new)
}

/// The store beside a raw file that is a link (`NAME.raw` -> svcdfs,
/// `NAME.svcd` the store), if there is one
#[cfg(all(not(windows), not(target_arch = "wasm32")))]
fn raw_store(raw: &std::path::Path) -> Option<std::path::PathBuf> {
    if !raw.is_symlink() || raw.extension()? != "raw" {
        return None;
    }
    let store = raw.with_extension("svcd");
    svcd::is_spice_run(&store).then_some(store)
}

/// A table's path as it is kept: absolute, so that a state file finds it
/// from anywhere.  Its directory is made canonical, not the file: a raw
/// file that is a link into svcdfs keeps its own name (svcdfs's path is
/// good only while it is mounted).
#[must_use]
pub fn table_path(path: &str) -> String {
    let p = std::path::Path::new(path);
    let canonical = match (p.parent(), p.file_name()) {
        (Some(dir), Some(name)) => {
            let dir = if dir.as_os_str().is_empty() {
                std::path::Path::new(".")
            } else {
                dir
            };
            std::fs::canonicalize(dir).ok().map(|d| d.join(name))
        }
        _ => std::fs::canonicalize(p).ok(),
    };
    canonical
        .and_then(|p| p.to_str().map(str::to_string))
        .unwrap_or_else(|| path.to_string())
}

impl SpectrumPane {
    pub fn add(&mut self, scope: ScopeRef) {
        if !self.shown.contains(&scope) {
            self.shown.push(scope);
        }
        self.open = true;
    }

    /// A table and its columns taken out
    pub fn remove_table(&mut self, path: &str) {
        self.tables.retain(|t| t != path);
        self.columns.retain(|c| c.table != path);
        self.retain_ffts();
    }

    /// The FFT of `var` added (its one column shown)
    pub fn add_fft(&mut self, var: VariableRef) {
        let column = TableColumn {
            table: fft_key(&var),
            plot: 0,
            column: var.full_path_string(),
            ..TableColumn::default()
        };
        if !self.columns.contains(&column) {
            self.columns.push(column);
        }
        if !self.ffts.contains(&var) {
            self.ffts.push(var);
        }
        self.open = true;
    }

    /// The FFT of `var` removed
    pub fn remove_fft(&mut self, var: &VariableRef) {
        let key = fft_key(var);
        self.columns.retain(|c| c.table != key);
        self.retain_ffts();
    }

    /// Only the FFTs whose column is shown kept (the column is all there is
    /// of one)
    pub fn retain_ffts(&mut self) {
        let columns = &self.columns;
        self.ffts
            .retain(|v| columns.iter().any(|c| c.table == fft_key(v)));
    }

    pub fn remove(&mut self, scope: &ScopeRef) {
        self.shown.retain(|s| s != scope);
        if self.waterfall_of >= self.shown.len() {
            self.waterfall_of = 0;
        }
    }
}

/// The marks A and B (not among the series' colours)
const MARK_COLORS: [Color32; 2] = [
    Color32::from_rgb(0xff, 0x6e, 0xc7),
    Color32::from_rgb(0x00, 0xbc, 0xd4),
];

const COLORS: [Color32; 6] = [
    Color32::from_rgb(0x4e, 0x9a, 0xe6),
    Color32::from_rgb(0xe6, 0x7e, 0x22),
    Color32::from_rgb(0x2e, 0xcc, 0x71),
    Color32::from_rgb(0xe7, 0x4c, 0x3c),
    Color32::from_rgb(0x9b, 0x59, 0xb6),
    Color32::from_rgb(0xf1, 0xc4, 0x0f),
];

impl SystemState {
    /// The spectrum pane, at the bottom of the window
    pub(crate) fn add_spectrum_panel(&mut self, ui: &mut Ui, msgs: &mut Vec<Message>) {
        if !self.user.spectrum.open {
            return;
        }
        egui::Panel::bottom("spectrum")
            .resizable(true)
            .default_size(280.0)
            .show(ui, |ui| {
                self.draw_spectrum_pane(ui, msgs);
                // the rest: the pane keeps its size while it has little to show
                ui.allocate_space(ui.available_size());
            });
    }

    fn draw_spectrum_pane(&mut self, ui: &mut Ui, msgs: &mut Vec<Message>) {
        let time_format = self.get_time_format();
        let waves = self.user.waves.as_ref();
        let wc = waves.and_then(|w| w.inner.as_waves());
        // one tick of the time table, s
        let tick = wc.map_or(1.0, |wc| {
            let timescale = wc.metadata().timescale;
            f64::from(timescale.multiplier.unwrap_or(1))
                * 10f64.powi(i32::from(timescale.unit.exponent()))
        });
        let pane = &mut self.user.spectrum;
        let view = &mut self.spectrum_view;

        // the controls
        let mut add = None;
        let mut add_column = None;
        let mut remove_table = None;
        let mut add_fft = None;
        ui.horizontal(|ui| {
            ui.strong("Spectrum");
            ui.selectable_value(&mut pane.mode, SpectrumMode::AtCursor, "At cursor")
                .on_hover_text("click the plot: mark A; shift-click or right-click: mark B");
            ui.selectable_value(&mut pane.mode, SpectrumMode::Waterfall, "Waterfall");
            ui.separator();
            // (Bode: dB always)
            let bode = pane.mode == SpectrumMode::AtCursor && pane.y == YAxis::Bode;
            if !bode {
                egui::ComboBox::from_id_salt("spectrum scale")
                    .selected_text(pane.scale.unit())
                    .show_ui(ui, |ui| {
                        for s in [PowerScale::Dbm, PowerScale::Db, PowerScale::Magnitude] {
                            ui.selectable_value(&mut pane.scale, s, s.unit());
                        }
                    });
            }
            if !bode {
            egui::ComboBox::from_id_salt("spectrum order")
                .selected_text(match pane.order {
                    LineOrder::Fft => "FFT order",
                    LineOrder::Natural => "natural order",
                })
                .show_ui(ui, |ui| {
                    ui.selectable_value(&mut pane.order, LineOrder::Fft, "FFT order")
                        .on_hover_text("the upper half of the lines are below the carrier");
                    ui.selectable_value(&mut pane.order, LineOrder::Natural, "natural order")
                        .on_hover_text("line k at the carrier + k spacings");
                });
            }
            if pane.mode == SpectrumMode::AtCursor {
                if !bode {
                    ui.checkbox(&mut pane.split, "each set")
                        .on_hover_text("each array of lines (polarisation) on its own");
                    ui.checkbox(&mut pane.log_f, "log f")
                        .on_hover_text("frequency on a log axis");
                }
                egui::ComboBox::from_id_salt("spectrum y")
                    .selected_text(match pane.y {
                        YAxis::Power => "power",
                        YAxis::Phase => "phase",
                        YAxis::Bode => "Bode",
                    })
                    .show_ui(ui, |ui| {
                        ui.selectable_value(&mut pane.y, YAxis::Power, "power");
                        ui.selectable_value(&mut pane.y, YAxis::Phase, "phase")
                            .on_hover_text("the phase of complex table columns, degrees");
                        ui.selectable_value(&mut pane.y, YAxis::Bode, "Bode").on_hover_text(
                            "table columns: gain in dB above, phase below, against log frequency",
                        );
                    });
                if bode {
                    ui.checkbox(&mut pane.margins, "margins").on_hover_text(
                        "each curve as a loop gain: where it crosses 0 dB (the phase margin) and -180° (the gain margin)",
                    );
                }
            }
            if pane.scale.is_log() && pane.y == YAxis::Power {
                ui.add(
                    egui::DragValue::new(&mut pane.range_db)
                        .range(10.0..=300.0)
                        .suffix(" dB")
                        .speed(1.0),
                )
                .on_hover_text("the range shown below the peak");
            }
            if !pane.ffts.is_empty() {
                ui.separator();
                ui.label("FFT");
                egui::ComboBox::from_id_salt("fft window")
                    .selected_text(pane.fft.window.label())
                    .show_ui(ui, |ui| {
                        for w in FftWindow::ALL {
                            ui.selectable_value(&mut pane.fft.window, w, w.label());
                        }
                    })
                    .response
                    .on_hover_text("the window the samples are weighed with");
                egui::ComboBox::from_id_salt("fft points")
                    .selected_text(pane.fft.points.to_string())
                    .show_ui(ui, |ui| {
                        for n in FFT_POINTS {
                            ui.selectable_value(&mut pane.fft.points, n, n.to_string());
                        }
                    })
                    .response
                    .on_hover_text("samples taken evenly over the span");
                egui::ComboBox::from_id_salt("fft span")
                    .selected_text(match pane.fft.span {
                        FftSpan::View => "view",
                        FftSpan::Markers => "markers",
                    })
                    .show_ui(ui, |ui| {
                        ui.selectable_value(&mut pane.fft.span, FftSpan::View, "view")
                            .on_hover_text("what the waveform view shows");
                        ui.selectable_value(&mut pane.fft.span, FftSpan::Markers, "markers")
                            .on_hover_text("between the two markers with the lowest numbers");
                    });
            }
            ui.separator();
            ui.menu_button("Add…", |ui| {
                if let Some(wc) = wc {
                    let found = find_spectra(wc, 500);
                    if found.is_empty() {
                        ui.label("No spectra in this design");
                    }
                    for record in found {
                        if pane.shown.contains(&record.scope) {
                            continue;
                        }
                        if ui
                            .button(record.scope.to_string())
                            .on_hover_text(format!(
                                "{} lines × {} ({})",
                                record.lines(),
                                record.sets.len(),
                                record
                                    .sets
                                    .iter()
                                    .map(|s| s.name.as_str())
                                    .collect::<Vec<_>>()
                                    .join(", ")
                            ))
                            .clicked()
                        {
                            add = Some(record.scope.clone());
                            ui.close();
                        }
                    }
                    ui.separator();
                }
                if let Some(waves) = waves {
                    let rows = analog_rows(waves)
                        .into_iter()
                        .filter(|v| !pane.ffts.contains(v))
                        .collect::<Vec<_>>();
                    ui.menu_button("FFT of a row", |ui| {
                        if rows.is_empty() {
                            ui.label("No analog rows: show a signal as one (Analog → Step or Interpolated in its menu)");
                        }
                        for var in rows {
                            if ui.button(var.full_path_string()).clicked() {
                                add_fft = Some(var);
                                ui.close();
                            }
                        }
                    });
                }
                #[cfg(not(target_arch = "wasm32"))]
                if ui
                    .button("Frequency table…")
                    .on_hover_text(
                        "A SPICE AC, noise or harmonic-balance result: a raw file, or an Xyce .prn file",
                    )
                    .clicked()
                {
                    msgs.push(Message::SpectrumTableOpenDialog);
                    ui.close();
                }
                for path in pane.tables.clone() {
                    let file = file_name(&path);
                    match view.table(&path) {
                        Err(e) => {
                            ui.label(e).on_hover_text(path.as_str());
                        }
                        Ok(t) => {
                            ui.menu_button(file, |ui| {
                                let ncols: usize = t.plots.iter().map(|p| p.columns.len()).sum();
                                if ncols > 20 {
                                    ui.add(
                                        egui::TextEdit::singleline(&mut view.column_filter)
                                            .hint_text("filter"),
                                    );
                                }
                                let filter = view.column_filter.to_lowercase();
                                egui::ScrollArea::vertical().max_height(400.0).show(ui, |ui| {
                                    for (pi, plot) in t.plots.iter().enumerate() {
                                        let title = if t.plots.len() > 1 {
                                            format!("{}: {}", pi + 1, plot.title)
                                        } else {
                                            plot.title.clone()
                                        };
                                        ui.weak(title);
                                        for col in &plot.columns {
                                            if (ncols > 20
                                                && !col.name.to_lowercase().contains(&filter))
                                                || pane.columns.iter().any(|c| {
                                                    c.table == path
                                                        && c.plot == pi
                                                        && c.column == col.name
                                                })
                                            {
                                                continue;
                                            }
                                            let what = format!(
                                                "{} column{}{}",
                                                if col.is_complex() { "complex" } else { "real" },
                                                col.unit
                                                    .as_ref()
                                                    .map_or(String::new(), |u| format!(", {u}")),
                                                if col.power_like {
                                                    ", a power spectral density"
                                                } else {
                                                    ""
                                                }
                                            );
                                            if ui.button(&col.name).on_hover_text(what).clicked() {
                                                add_column = Some(TableColumn {
                                                    table: path.clone(),
                                                    plot: pi,
                                                    column: col.name.clone(),
                                                    ..TableColumn::default()
                                                });
                                                ui.close();
                                            }
                                        }
                                    }
                                });
                                ui.separator();
                                // Y/X and -Y/X of two columns of one plot
                                ui.menu_button("Ratio…", |ui| {
                                    ui.weak("Y/X: a transfer function; -Y/X: the loop gain across an injection source");
                                    egui::ScrollArea::vertical().max_height(400.0).show(ui, |ui| {
                                        for (pi, plot) in t.plots.iter().enumerate() {
                                            let amplitudes: Vec<&str> = plot
                                                .columns
                                                .iter()
                                                .filter(|c| !c.power_like)
                                                .map(|c| c.name.as_str())
                                                .collect();
                                            if amplitudes.len() < 2 {
                                                continue;
                                            }
                                            if t.plots.len() > 1 {
                                                ui.weak(format!("{}: {}", pi + 1, plot.title));
                                            }
                                            for &y in &amplitudes {
                                                if ncols > 20
                                                    && !y.to_lowercase().contains(&filter)
                                                {
                                                    continue;
                                                }
                                                ui.menu_button(format!("{y} / …"), |ui| {
                                                    egui::ScrollArea::vertical()
                                                        .max_height(400.0)
                                                        .show(ui, |ui| {
                                                            for &x in amplitudes.iter().filter(|&&x| x != y) {
                                                                ui.horizontal(|ui| {
                                                                    for negate in [false, true] {
                                                                        let c = TableColumn {
                                                                            table: path.clone(),
                                                                            plot: pi,
                                                                            column: y.to_string(),
                                                                            over: Some(x.to_string()),
                                                                            negate,
                                                                        };
                                                                        let shown = pane.columns.contains(&c);
                                                                        if ui
                                                                            .add_enabled(!shown, egui::Button::new(c.name()))
                                                                            .clicked()
                                                                        {
                                                                            add_column = Some(c);
                                                                            ui.close();
                                                                        }
                                                                    }
                                                                });
                                                            }
                                                        });
                                                });
                                            }
                                        }
                                    });
                                });
                                if ui.button("Remove the table").clicked() {
                                    remove_table = Some(path.clone());
                                    ui.close();
                                }
                            })
                            .response
                            .on_hover_text(format!("{path}\n{}", t.describe()));
                        }
                    }
                }
            });
            if ui.button("Close").clicked() {
                msgs.push(Message::SpectrumClose);
            }
        });
        if let Some(scope) = add {
            pane.add(scope);
        }
        if let Some(column) = add_column {
            pane.columns.push(column);
        }
        if let Some(path) = remove_table {
            pane.remove_table(&path);
        }
        if let Some(var) = add_fft {
            pane.add_fft(var);
        }
        view.update_ffts(pane, waves);

        // the spectra shown
        let records: Vec<SpectrumRecord> = match wc {
            Some(wc) => pane
                .shown
                .iter()
                .filter_map(|s| spectrum_of(wc, s))
                .collect(),
            None => vec![],
        };
        // the table columns shown, and the tables they are of
        let columns: Vec<(TableColumn, Result<Arc<Table>, String>)> = pane
            .columns
            .iter()
            .map(|c| (c.clone(), view.table(&c.table)))
            .collect();
        if records.is_empty() && columns.is_empty() {
            ui.label(if wc.is_some() {
                "Nothing shown: add a spectrum (Add…, or right-click its record in the hierarchy) or a frequency table (Add… → Frequency table…)"
            } else {
                "Nothing shown: add a frequency table (Add… → Frequency table…, or spectrum_table_add FILE)"
            });
            return;
        }
        let mut to_load = vec![];
        let mut histories = vec![];
        for record in &records {
            let Some(waves) = waves else { break };
            match history_of(waves, record) {
                Ok(h) => histories.push(Some(h)),
                Err(vars) => {
                    to_load.extend(vars);
                    histories.push(None);
                }
            }
        }
        if !to_load.is_empty() {
            msgs.push(Message::LoadVariables(to_load));
        }
        let mut remove = None;
        let cursor = waves
            .and_then(|w| w.cursor.as_ref())
            .and_then(BigInt::to_u64);
        if !records.is_empty() {
            ui.horizontal_wrapped(|ui| {
                for (i, (record, h)) in records.iter().zip(&histories).enumerate() {
                    let color = COLORS[i % COLORS.len()];
                    if ui.small_button("×").on_hover_text("remove").clicked() {
                        remove = Some(record.scope.clone());
                    }
                    let text = match (h, cursor) {
                        (None, _) => "loading…".to_string(),
                        (Some(_), None) => "place the cursor".to_string(),
                        (Some(h), Some(t)) => match h.event_at(t) {
                            None => "no event yet".to_string(),
                            Some(e) if h.silent(e) => format!(
                                "nothing on the net (event at {})",
                                fmt_seconds(h.times[e] as f64 * tick)
                            ),
                            Some(e) => format!(
                                "event at {}: carrier {}, {} lines of {}, {:.1} {}",
                                fmt_seconds(h.times[e] as f64 * tick),
                                fmt_hz(h.freq[e]),
                                h.n,
                                fmt_hz(h.df[e]),
                                pane.scale.of(h.total_power(e)),
                                pane.scale.unit()
                            ),
                        },
                    };
                    ui.colored_label(color, record.short_name())
                        .on_hover_text(record.scope.to_string());
                    ui.label(text);
                    if ui
                        .small_button("⏷ row")
                        .on_hover_text("Show its power over time as a row of the waveform view")
                        .clicked()
                    {
                        msgs.push(Message::SpectrumPowerRow(record.scope.clone()));
                    }
                    ui.add_space(12.0);
                }
            });
        }
        let mut remove_column = None;
        if !columns.is_empty() {
            ui.horizontal_wrapped(|ui| {
                for (i, (c, t)) in columns.iter().enumerate() {
                    let color = COLORS[(records.len() + i) % COLORS.len()];
                    if ui.small_button("×").on_hover_text("remove").clicked() {
                        remove_column = Some(c.clone());
                    }
                    match t {
                        Ok(t) => {
                            let what =
                                t.plots.get(c.plot).map_or("no such plot".to_string(), |p| {
                                    let complex = c.over.is_some()
                                        || c.negate
                                        || p.column(&c.column).is_some_and(|c| c.is_complex());
                                    format!(
                                        "{}, {} points{}",
                                        p.kind.label(),
                                        p.freq.len(),
                                        if complex { "" } else { ", real" }
                                    )
                                });
                            let hover = if c.table.starts_with(FFT_KEY_PREFIX) {
                                t.plots.first().map_or(String::new(), |p| p.title.clone())
                            } else {
                                c.table.clone()
                            };
                            ui.colored_label(color, c.label(t.plots.len()))
                                .on_hover_text(hover);
                            ui.label(what);
                        }
                        Err(e) => {
                            ui.colored_label(color, c.label(1));
                            ui.label(e);
                        }
                    }
                    ui.add_space(12.0);
                }
            });
        }
        if let Some(scope) = remove {
            pane.remove(&scope);
        }
        if let Some(column) = remove_column {
            pane.columns.retain(|c| *c != column);
            pane.retain_ffts();
        }

        match pane.mode {
            SpectrumMode::AtCursor if pane.y == YAxis::Bode => {
                draw_bode(ui, pane, &columns, records.len());
            }
            SpectrumMode::AtCursor => {
                let floor_of = |peak: f64| {
                    if pane.scale.is_log() && pane.y == YAxis::Power {
                        peak - f64::from(pane.range_db)
                    } else {
                        0.0
                    }
                };
                let log_f = pane.log_f;
                let x_of = move |f: f64| {
                    if !log_f {
                        Some(f)
                    } else if f > 0.0 {
                        Some(f.log10())
                    } else {
                        None
                    }
                };
                let hz_of = move |x: f64| if log_f { 10f64.powf(x) } else { x };
                // (name, colour, points, stems)
                let mut series: Vec<(String, Color32, Vec<[f64; 2]>, bool)> = vec![];
                let mut peak = f64::NEG_INFINITY;
                if let Some(t) = cursor
                    && pane.y == YAxis::Power
                {
                    for (i, (record, h)) in records.iter().zip(&histories).enumerate() {
                        let Some(h) = h else { continue };
                        let Some(e) = h.event_at(t).filter(|&e| !h.silent(e)) else {
                            continue;
                        };
                        let sets: Vec<Option<usize>> = if pane.split && h.set_names.len() > 1 {
                            (0..h.set_names.len()).map(Some).collect()
                        } else {
                            vec![None]
                        };
                        for (j, set) in sets.into_iter().enumerate() {
                            let mut points: Vec<[f64; 2]> = (0..h.n)
                                .filter_map(|k| {
                                    Some([
                                        x_of(h.line_freq(e, k, pane.order))?,
                                        pane.scale.of(h.line_power(e, set, k)),
                                    ])
                                })
                                .filter(|p| p[1].is_finite())
                                .collect();
                            points.sort_by(|a, b| a[0].total_cmp(&b[0]));
                            peak = points.iter().fold(peak, |m, p| m.max(p[1]));
                            let name = match set {
                                Some(s) => format!("{}.{}", record.short_name(), h.set_names[s]),
                                None => record.short_name(),
                            };
                            let color = COLORS[(i + j * records.len()) % COLORS.len()];
                            series.push((name, color, points, true));
                        }
                    }
                }
                for (i, (c, t)) in columns.iter().enumerate() {
                    let Ok(t) = t else { continue };
                    let Some(plot) = t.plots.get(c.plot) else {
                        continue;
                    };
                    let Ok(values) = column_values(plot, c) else {
                        continue;
                    };
                    let stems = plot.kind == TableKind::Hb;
                    let ys: Vec<f64> = match pane.y {
                        YAxis::Power | YAxis::Bode => {
                            values.power.iter().map(|&p| pane.scale.of(p)).collect()
                        }
                        YAxis::Phase => {
                            let Some(phases) = values.phase else {
                                continue;
                            };
                            if stems { phases } else { unwrap_deg(&phases) }
                        }
                    };
                    let mut points: Vec<[f64; 2]> = plot
                        .freq
                        .iter()
                        .zip(ys)
                        .filter_map(|(&f, y)| Some([x_of(f)?, y]))
                        .filter(|p| p[1].is_finite())
                        .collect();
                    if stems {
                        points.sort_by(|a, b| a[0].total_cmp(&b[0]));
                    }
                    if pane.y == YAxis::Power {
                        peak = points.iter().fold(peak, |m, p| m.max(p[1]));
                    }
                    let color = COLORS[(records.len() + i) % COLORS.len()];
                    series.push((c.label(t.plots.len()), color, points, stems));
                }
                if series.is_empty() && pane.y == YAxis::Phase {
                    ui.label("Phase: of the complex columns of frequency tables (none shown)");
                }
                let floor = floor_of(peak);
                // (the power scale's floor; phases are drawn as they are)
                let clamp = pane.y == YAxis::Power;
                let unit = match pane.y {
                    YAxis::Power | YAxis::Bode => pane.scale.unit(),
                    YAxis::Phase => "°",
                };
                // The marks: on the series as drawn (the floor's clamp too)
                let drawn: Vec<Vec<[f64; 2]>> = series
                    .iter()
                    .map(|(_, _, points, stems)| {
                        let mut v: Vec<[f64; 2]> = points
                            .iter()
                            .map(|p| [p[0], if clamp { p[1].max(floor) } else { p[1] }])
                            .collect();
                        if !stems {
                            v.sort_by(|a, b| a[0].total_cmp(&b[0]));
                        }
                        v
                    })
                    .collect();
                let mark_series: Vec<MarkSeries> = series
                    .iter()
                    .zip(&drawn)
                    .map(|((name, _, _, stems), points)| MarkSeries {
                        name: name.as_str(),
                        points,
                        stems: *stems,
                    })
                    .collect();
                // (each mark: its series and point, x in plot units)
                let resolved: Vec<Option<(String, [f64; 2])>> = pane
                    .marks
                    .iter()
                    .map(|m| {
                        let m = m.as_ref()?;
                        let x = x_of(m.hz)?;
                        resolve_mark(&mark_series, x, m.series.as_deref())
                            .map(|(n, p)| (n.to_string(), p))
                    })
                    .collect();
                if pane.marks.iter().any(Option::is_some) {
                    let mut clear = false;
                    ui.horizontal_wrapped(|ui| {
                        for (k, (m, r)) in pane.marks.iter().zip(&resolved).enumerate() {
                            let Some(m) = m else { continue };
                            let name = ["A", "B"][k];
                            ui.colored_label(MARK_COLORS[k], name);
                            match r {
                                Some((series, p)) => ui.label(format!(
                                    "{}  {:.2} {unit}  ({series})",
                                    fmt_hz(hz_of(p[0])),
                                    p[1]
                                )),
                                None => ui.label(format!("{}: no value there", fmt_hz(m.hz))),
                            };
                            ui.add_space(12.0);
                        }
                        if let (Some((_, a)), Some((_, b))) = (&resolved[0], &resolved[1]) {
                            ui.strong(mark_delta(
                                (hz_of(a[0]), a[1]),
                                (hz_of(b[0]), b[1]),
                                pane.scale,
                                pane.y,
                                log_f,
                            ));
                        }
                        if ui
                            .small_button("× marks")
                            .on_hover_text("remove the marks A and B")
                            .clicked()
                        {
                            clear = true;
                        }
                    });
                    if clear {
                        pane.marks = [None, None];
                    }
                }
                let response = Plot::new("spectrum at cursor")
                    .legend(Legend::default())
                    .x_axis_formatter(move |mark, _| fmt_hz(hz_of(mark.value)))
                    .y_axis_formatter(move |mark, _| format!("{:.0} {unit}", mark.value))
                    .label_formatter(move |pos| match pos {
                        HoverPosition::NearDataPoint {
                            plot_name,
                            position,
                            ..
                        } => Some(format!(
                            "{plot_name}\n{}\n{:.2} {unit}",
                            fmt_hz(hz_of(position.x)),
                            position.y
                        )),
                        HoverPosition::Elsewhere { position } => Some(fmt_hz(hz_of(position.x))),
                    })
                    .include_y(if peak.is_finite() { floor } else { 0.0 })
                    .show(ui, |plot_ui| {
                        for ((name, color, _, stems), points) in series.iter().zip(drawn.clone()) {
                            let (name, color, stems) = (name.clone(), *color, *stems);
                            if stems {
                                plot_ui.points(
                                    Points::new(name.clone(), PlotPoints::from(points.clone()))
                                        .color(color)
                                        .radius(2.5)
                                        .stems(floor as f32),
                                );
                                plot_ui.line(
                                    Line::new(name, PlotPoints::from(points))
                                        .color(color.gamma_multiply(0.35))
                                        .width(1.0),
                                );
                            } else {
                                plot_ui.line(
                                    Line::new(name, PlotPoints::from(points))
                                        .color(color)
                                        .width(1.5),
                                );
                            }
                        }
                        for (k, r) in resolved.iter().enumerate() {
                            let Some((_, p)) = r else { continue };
                            let c = MARK_COLORS[k];
                            plot_ui.vline(
                                VLine::new("", p[0]).color(c.gamma_multiply(0.6)).width(1.0),
                            );
                            plot_ui.points(
                                Points::new("", PlotPoints::from(vec![*p]))
                                    .color(c)
                                    .radius(4.0),
                            );
                            plot_ui.text(
                                Text::new(
                                    "",
                                    PlotPoint::new(p[0], p[1]),
                                    egui::RichText::new(format!(" {}", ["A", "B"][k]))
                                        .size(14.0)
                                        .strong(),
                                )
                                .color(c)
                                .anchor(egui::Align2::LEFT_CENTER),
                            );
                        }
                    });
                // A click marks A; a shift-click or a right-click, B
                let r = &response.response;
                let which = if r.secondary_clicked() {
                    Some(1)
                } else if r.clicked() {
                    Some(usize::from(ui.input(|i| i.modifiers.shift)))
                } else {
                    None
                };
                if let Some(k) = which
                    && let Some(pos) = r.interact_pointer_pos()
                {
                    let at = response.transform.value_from_position(pos);
                    let hz = hz_of(at.x);
                    if hz.is_finite() {
                        let s = series_at(&mark_series, at.x, at.y);
                        pane.marks[k] = Some(SpectrumMark { hz, series: s });
                    }
                }
            }
            SpectrumMode::Waterfall => {
                let (Some(waves), Some(wc)) = (waves, wc) else {
                    ui.label("The waterfall is of a spectrum record of the waveform");
                    return;
                };
                if records.is_empty() {
                    ui.label("The waterfall is of a spectrum record; frequency tables are shown at the cursor");
                    return;
                }
                let formatter =
                    TimeFormatter::new(&wc.metadata().timescale, &TimeUnit::Auto, &time_format);
                if pane.waterfall_of >= records.len() {
                    pane.waterfall_of = 0;
                }
                if records.len() > 1 {
                    ui.horizontal(|ui| {
                        ui.label("Waterfall of");
                        for (i, record) in records.iter().enumerate() {
                            ui.selectable_value(&mut pane.waterfall_of, i, record.short_name());
                        }
                    });
                }
                let Some(h) = histories[pane.waterfall_of].clone() else {
                    ui.label("loading…");
                    return;
                };
                let viewport = waves.viewports[waves.last_active_viewport_idx];
                let range = waves.time_range();
                let t0 = viewport.left_edge_time(range).max(BigInt::ZERO);
                let t1 = viewport.right_edge_time(range).max(BigInt::ZERO);
                let (t0, t1) = (t0.to_u64().unwrap_or(0), t1.to_u64().unwrap_or(u64::MAX));
                // a row and a column per pixel at most, each the most of what is in it: the
                // texture is never scaled down (which would drop rows, short bursts with them)
                // (the plot's area of the frame before: the image fills it)
                let px =
                    view.waterfall_px.unwrap_or(ui.available_size()) * ui.ctx().pixels_per_point();
                let rows = (px.y as usize).clamp(16, 4096);
                let max_cols = (px.x as usize).clamp(16, 4096);
                let key = WaterfallKey {
                    scope: records[pane.waterfall_of].scope.clone(),
                    generation: waves.cache_generation,
                    end: wc.max_timestamp(),
                    span: (t0, t1),
                    rows,
                    max_cols,
                    order: pane.order,
                    scale: pane.scale,
                    range: pane.range_db as u32,
                };
                if view.texture.as_ref().is_none_or(|(k, ..)| *k != key) {
                    view.texture = waterfall_image(
                        &h,
                        (t0, t1),
                        rows,
                        pane.order,
                        pane.scale,
                        f64::from(pane.range_db),
                        max_cols,
                    )
                    .map(|(image, span, peak)| {
                        // the lines sharp; were it scaled down after all, rows are blended,
                        // not dropped
                        let options = TextureOptions {
                            magnification: egui::TextureFilter::Nearest,
                            minification: egui::TextureFilter::Linear,
                            ..TextureOptions::NEAREST
                        };
                        let texture = ui.ctx().load_texture("spectrum waterfall", image, options);
                        (key.clone(), texture, span, peak)
                    });
                }
                let Some((_, texture, (f0, f1), peak)) = &view.texture else {
                    ui.label("No signal in the visible time range");
                    return;
                };
                // time down: y = -t
                let center = PlotPoint::new((f0 + f1) / 2.0, -((t0 as f64 + t1 as f64) / 2.0));
                let size = egui::vec2((f1 - f0) as f32, (t1 - t0) as f32);
                let fmt = formatter;
                let unit = pane.scale.unit();
                ui.label(format!(
                    "peak {peak:.1} {unit} in the visible time range; a click moves the cursor to the event there"
                ));
                let response = Plot::new("spectrum waterfall")
                    .x_axis_formatter(|mark, _| fmt_hz(mark.value))
                    .y_axis_formatter(move |mark, _| {
                        fmt.format(&BigInt::from((-mark.value).max(0.0) as u64))
                    })
                    .label_formatter(|pos| match pos {
                        HoverPosition::NearDataPoint { position, .. }
                        | HoverPosition::Elsewhere { position } => Some(fmt_hz(position.x)),
                    })
                    .include_y(-(t0 as f64))
                    .include_y(-(t1 as f64))
                    // the image fills the plot: a pixel of it to a pixel of the screen
                    .set_margin_fraction(egui::Vec2::ZERO)
                    .show(ui, |plot_ui| {
                        plot_ui.image(PlotImage::new("waterfall", texture.id(), center, size));
                        if let Some(t) = cursor {
                            plot_ui.hline(HLine::new("cursor", -(t as f64)).color(Color32::WHITE));
                        }
                        plot_ui.pointer_coordinate()
                    });
                view.waterfall_px = Some(response.transform.frame().size());
                if response.response.clicked()
                    && let Some(p) = response.inner
                    && let Some(e) = h.event_at((-p.y).max(0.0) as u64)
                {
                    msgs.push(Message::CursorSet(BigInt::from(h.times[e])));
                }
            }
        }
    }
}

// --- the Bode plot ---

/// A curve of the Bode plot: a table column (or ratio) at frequencies above
/// 0 Hz, x = log10 Hz
struct BodeCurve {
    name: String,
    color: Color32,
    /// (x, dB)
    gain: Vec<[f64; 2]>,
    /// (x, degrees, a sweep unwrapped); empty for a real column
    phase: Vec<[f64; 2]>,
    /// The lines of a spectrum (HB): points, not a curve
    stems: bool,
    margins: Option<Margins>,
}

fn bode_curves(
    pane: &SpectrumPane,
    columns: &[(TableColumn, Result<Arc<Table>, String>)],
    first_color: usize,
) -> Vec<BodeCurve> {
    let mut curves = vec![];
    for (i, (c, t)) in columns.iter().enumerate() {
        let Ok(t) = t else { continue };
        let Some(plot) = t.plots.get(c.plot) else {
            continue;
        };
        let Ok(values) = column_values(plot, c) else {
            continue;
        };
        let stems = plot.kind == TableKind::Hb;
        let phases = values.phase.map(|p| if stems { p } else { unwrap_deg(&p) });
        // (Hz, dB, degrees) of the points that can be drawn
        let mut points: Vec<(f64, f64, Option<f64>)> = (0..plot.freq.len())
            .map(|k| {
                (
                    plot.freq[k],
                    10.0 * values.power[k].log10(),
                    phases.as_ref().map(|p| p[k]),
                )
            })
            .filter(|&(f, db, _)| f > 0.0 && f.is_finite() && db.is_finite())
            .collect();
        points.sort_by(|a, b| a.0.total_cmp(&b.0));
        let gain = points.iter().map(|&(f, db, _)| [f.log10(), db]).collect();
        let phase: Vec<[f64; 2]> = points
            .iter()
            .filter_map(|&(f, _, p)| Some([f.log10(), p.filter(|p| p.is_finite())?]))
            .collect();
        let margins = (pane.margins && !stems && phase.len() == points.len() && !phase.is_empty())
            .then(|| {
                let f: Vec<f64> = points.iter().map(|p| p.0).collect();
                let db: Vec<f64> = points.iter().map(|p| p.1).collect();
                let deg: Vec<f64> = phase.iter().map(|p| p[1]).collect();
                margins(&f, &db, &deg)
            });
        curves.push(BodeCurve {
            name: c.label(t.plots.len()),
            color: COLORS[(first_color + i) % COLORS.len()],
            gain,
            phase,
            stems,
            margins,
        });
    }
    curves
}

/// Where a mark is on the Bode plot: its series, (x, dB), and the phase
/// there if the series has one
type BodeMark = (String, [f64; 2], Option<f64>);

fn bode_label(unit: &'static str) -> impl Fn(&HoverPosition) -> Option<String> {
    move |pos| match pos {
        HoverPosition::NearDataPoint {
            plot_name,
            position,
            ..
        } => Some(format!(
            "{plot_name}\n{}\n{:.2} {unit}",
            fmt_hz(10f64.powf(position.x)),
            position.y
        )),
        HoverPosition::Elsewhere { position } => Some(fmt_hz(10f64.powf(position.x))),
    }
}

fn draw_bode_curve(plot_ui: &mut egui_plot::PlotUi, c: &BodeCurve, points: &[[f64; 2]]) {
    if c.stems {
        plot_ui.points(
            Points::new(c.name.clone(), PlotPoints::from(points.to_vec()))
                .color(c.color)
                .radius(2.5),
        );
    } else {
        plot_ui.line(
            Line::new(c.name.clone(), PlotPoints::from(points.to_vec()))
                .color(c.color)
                .width(1.5),
        );
    }
}

fn draw_bode_marks(plot_ui: &mut egui_plot::PlotUi, marks: &[Option<[f64; 2]>]) {
    for (k, p) in marks.iter().enumerate() {
        let Some(p) = p else { continue };
        let c = MARK_COLORS[k];
        plot_ui.vline(VLine::new("", p[0]).color(c.gamma_multiply(0.6)).width(1.0));
        plot_ui.points(
            Points::new("", PlotPoints::from(vec![*p]))
                .color(c)
                .radius(4.0),
        );
        plot_ui.text(
            Text::new(
                "",
                PlotPoint::new(p[0], p[1]),
                egui::RichText::new(format!(" {}", ["A", "B"][k]))
                    .size(14.0)
                    .strong(),
            )
            .color(c)
            .anchor(egui::Align2::LEFT_CENTER),
        );
    }
}

/// The margin lines' colour (the 0 dB and -180° levels)
const LEVEL_COLOR: Color32 = Color32::from_rgb(0x90, 0x90, 0x90);

/// The Bode plot of the table columns shown: gain in dB above, phase below,
/// one log frequency axis; the marks read both; with margins, each curve's
/// gain margin is drawn at its -180° crossing and its phase margin at its
/// 0 dB crossing
fn draw_bode(
    ui: &mut Ui,
    pane: &mut SpectrumPane,
    columns: &[(TableColumn, Result<Arc<Table>, String>)],
    first_color: usize,
) {
    let curves = bode_curves(pane, columns, first_color);
    if curves.is_empty() {
        ui.label(
            "Bode: of the columns of frequency tables (none shown: Add… → a table → a column, or its Ratio…)",
        );
        return;
    }
    let show_margins = pane.margins;
    if show_margins {
        for c in &curves {
            ui.horizontal_wrapped(|ui| {
                ui.colored_label(c.color, &c.name);
                match &c.margins {
                    Some(m) => ui.label(margins_text(m)),
                    None => ui.weak("no phase: no margins"),
                };
            });
        }
    }

    let gain_series: Vec<MarkSeries> = curves
        .iter()
        .map(|c| MarkSeries {
            name: &c.name,
            points: &c.gain,
            stems: c.stems,
        })
        .collect();
    let phase_series: Vec<MarkSeries> = curves
        .iter()
        .map(|c| MarkSeries {
            name: &c.name,
            points: &c.phase,
            stems: c.stems,
        })
        .collect();
    // (each mark: its series, (x, dB) and the phase there)
    let resolved: Vec<Option<BodeMark>> = pane
        .marks
        .iter()
        .map(|m| {
            let m = m.as_ref().filter(|m| m.hz > 0.0)?;
            let (name, p) = resolve_mark(&gain_series, m.hz.log10(), m.series.as_deref())?;
            let ph = phase_series
                .iter()
                .find(|s| s.name == name)
                .and_then(|s| mark_on(s, p[0]))
                .map(|q| q[1]);
            Some((name.to_string(), p, ph))
        })
        .collect();
    if pane.marks.iter().any(Option::is_some) {
        let mut clear = false;
        ui.horizontal_wrapped(|ui| {
            for (k, (m, r)) in pane.marks.iter().zip(&resolved).enumerate() {
                let Some(m) = m else { continue };
                ui.colored_label(MARK_COLORS[k], ["A", "B"][k]);
                match r {
                    Some((series, p, ph)) => ui.label(format!(
                        "{}  {:.2} dB{}  ({series})",
                        fmt_hz(10f64.powf(p[0])),
                        p[1],
                        ph.map_or(String::new(), |ph| format!("  {ph:.2}°"))
                    )),
                    None => ui.label(format!("{}: no value there", fmt_hz(m.hz))),
                };
                ui.add_space(12.0);
            }
            if let (Some((_, a, pa)), Some((_, b, pb))) = (&resolved[0], &resolved[1]) {
                let mut d = mark_delta(
                    (10f64.powf(a[0]), a[1]),
                    (10f64.powf(b[0]), b[1]),
                    PowerScale::Db,
                    YAxis::Bode,
                    true,
                );
                if let (Some(pa), Some(pb)) = (pa, pb) {
                    d += &format!("  Δ {:+.2}°", pb - pa);
                }
                ui.strong(d);
            }
            if ui
                .small_button("× marks")
                .on_hover_text("remove the marks A and B")
                .clicked()
            {
                clear = true;
            }
        });
        if clear {
            pane.marks = [None, None];
        }
    }
    let gain_marks: Vec<Option<[f64; 2]>> =
        resolved.iter().map(|r| r.as_ref().map(|r| r.1)).collect();
    let phase_marks: Vec<Option<[f64; 2]>> = resolved
        .iter()
        .map(|r| r.as_ref().and_then(|r| Some([r.1[0], r.2?])))
        .collect();

    // the levels the margins are taken from: 0 dB, and the odd multiples of
    // 180° the phases reach
    let mut levels: Vec<f64> = vec![];
    if show_margins {
        for c in curves.iter().filter(|c| c.margins.is_some()) {
            let lo = c.phase.iter().map(|p| p[1]).fold(f64::INFINITY, f64::min);
            let hi = c
                .phase
                .iter()
                .map(|p| p[1])
                .fold(f64::NEG_INFINITY, f64::max);
            let mut k = ((lo + 180.0) / 360.0).ceil();
            while 360.0 * k - 180.0 <= hi {
                levels.push(360.0 * k - 180.0);
                k += 1.0;
            }
            // (and the one each phase margin is measured from, which a
            // phase that never reaches it does not bring in)
            let s = MarkSeries {
                name: &c.name,
                points: &c.phase,
                stems: c.stems,
            };
            for &(f, pm) in c.margins.iter().flat_map(|m| &m.crossovers) {
                if let Some([_, ph]) = mark_on(&s, f.log10()) {
                    levels.push(360.0 * ((ph - pm + 180.0) / 360.0).round() - 180.0);
                }
            }
        }
        levels.sort_by(f64::total_cmp);
        levels.dedup();
    }

    let group = ui.scope_id().with("bode frequency");
    let gap = ui.spacing().item_spacing.y;
    let avail = ui.available_height() - gap;
    let h_gain = (avail * 0.55).max(80.0);
    let h_phase = (avail - h_gain).max(80.0);
    let hz_axis = |mark: egui_plot::GridMark, _: &std::ops::RangeInclusive<f64>| {
        fmt_hz(10f64.powf(mark.value))
    };
    let gain_response = Plot::new("bode gain")
        .height(h_gain)
        .legend(Legend::default())
        .link_axis(group, [true, false])
        .link_cursor(group, [true, false])
        .show_axes([false, true])
        .y_axis_min_width(56.0)
        .x_axis_formatter(hz_axis)
        .y_axis_formatter(|mark, _| format!("{:.0} dB", mark.value))
        .label_formatter(bode_label("dB"))
        .show(ui, |plot_ui| {
            for c in &curves {
                draw_bode_curve(plot_ui, c, &c.gain);
            }
            if show_margins {
                plot_ui.hline(
                    HLine::new("", 0.0)
                        .color(LEVEL_COLOR)
                        .style(LineStyle::dashed_loose())
                        .width(1.0),
                );
                for c in &curves {
                    let Some(m) = &c.margins else { continue };
                    for &(f, gm) in &m.phase_crossovers {
                        let x = f.log10();
                        plot_ui.line(
                            Line::new("", PlotPoints::from(vec![[x, 0.0], [x, -gm]]))
                                .color(c.color)
                                .width(3.0),
                        );
                        plot_ui.text(
                            Text::new(
                                "",
                                PlotPoint::new(x, -gm / 2.0),
                                egui::RichText::new(format!(" GM {gm:.1} dB"))
                                    .size(13.0)
                                    .strong(),
                            )
                            .color(c.color)
                            .anchor(egui::Align2::LEFT_CENTER),
                        );
                    }
                }
            }
            draw_bode_marks(plot_ui, &gain_marks);
        });
    let mut phase_plot = Plot::new("bode phase");
    if let Some(lowest) = levels.first() {
        // (room below the lowest level, so that it is not the plot's edge)
        phase_plot = phase_plot.include_y(lowest - 15.0);
    }
    let phase_response = phase_plot
        .height(h_phase)
        .link_axis(group, [true, false])
        .link_cursor(group, [true, false])
        .y_axis_min_width(56.0)
        .x_axis_formatter(hz_axis)
        .y_axis_formatter(|mark, _| format!("{:.0}°", mark.value))
        .y_grid_spacer(egui_plot::uniform_grid_spacer(degree_steps))
        .label_formatter(bode_label("°"))
        .show(ui, |plot_ui| {
            for c in &curves {
                draw_bode_curve(plot_ui, c, &c.phase);
            }
            for &level in &levels {
                plot_ui.hline(
                    HLine::new("", level)
                        .color(LEVEL_COLOR)
                        .style(LineStyle::dashed_loose())
                        .width(1.0),
                );
            }
            for (c, s) in curves.iter().zip(&phase_series) {
                let Some(m) = &c.margins else { continue };
                for &(f, pm) in &m.crossovers {
                    let x = f.log10();
                    let Some([_, ph]) = mark_on(s, x) else {
                        continue;
                    };
                    plot_ui.line(
                        Line::new("", PlotPoints::from(vec![[x, ph - pm], [x, ph]]))
                            .color(c.color)
                            .width(3.0),
                    );
                    plot_ui.text(
                        Text::new(
                            "",
                            PlotPoint::new(x, ph - pm / 2.0),
                            egui::RichText::new(format!(" PM {pm:.1}°"))
                                .size(13.0)
                                .strong(),
                        )
                        .color(c.color)
                        .anchor(egui::Align2::LEFT_CENTER),
                    );
                }
            }
            draw_bode_marks(plot_ui, &phase_marks);
        });

    // A click on either marks A; a shift-click or a right-click, B
    for (response, series) in [
        (&gain_response, &gain_series),
        (&phase_response, &phase_series),
    ] {
        let r = &response.response;
        let which = if r.secondary_clicked() {
            Some(1)
        } else if r.clicked() {
            Some(usize::from(ui.input(|i| i.modifiers.shift)))
        } else {
            None
        };
        if let Some(k) = which
            && let Some(pos) = r.interact_pointer_pos()
        {
            let at = response.transform.value_from_position(pos);
            let hz = 10f64.powf(at.x);
            if hz.is_finite() {
                let s = series_at(series, at.x, at.y);
                pane.marks[k] = Some(SpectrumMark { hz, series: s });
            }
        }
    }
}

// --- the power row ---
//
// A field of a spectrum record shown in the view `AnalogView::SpectrumPower`
// is the record's total power over time, in dBm: per pixel the most of the
// events in force in it, nothing where nothing is on the net.

/// The spectrum record a variable is a field of
#[must_use]
pub fn record_of_field(waves: &WaveContainer, variable: &VariableRef) -> Option<SpectrumRecord> {
    spectrum_of(waves, &variable.path)
}

/// The variables of the spectra `waves` shows, in the pane (`pane`) and as
/// power rows: what a state file needs loaded once it is loaded
#[must_use]
pub fn shown_variables(waves: &WaveData, pane: &SpectrumPane) -> Vec<VariableRef> {
    let Some(wc) = waves.inner.as_waves() else {
        return vec![];
    };
    let rows = waves
        .displayed_items
        .values()
        .filter_map(|item| match item {
            crate::displayed_item::DisplayedItem::Variable(var)
                if var.analog.as_ref().is_some_and(|a| {
                    a.settings.view == crate::displayed_item::AnalogView::SpectrumPower
                }) =>
            {
                record_of_field(wc, &var.variable_ref)
            }
            _ => None,
        });
    let in_pane = pane.shown.iter().filter_map(|s| spectrum_of(wc, s));
    let mut vars: Vec<VariableRef> = vec![];
    for record in in_pane.chain(rows) {
        for v in record.variables() {
            if !vars.contains(&v) {
                vars.push(v);
            }
        }
    }
    vars
}

/// One pixel of a power row
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct PowerColumn {
    pub px: f32,
    /// The most total power in the pixel, W; `None`: nothing on the net
    pub power: Option<f64>,
}

/// The power row of `h` over pixels `0..end_px`, the time at a pixel's left
/// edge `time_at(px)`, nothing after `last_time`
pub fn power_columns(
    h: &SpectrumHistory,
    time_at: impl Fn(f64) -> u64,
    end_px: f32,
    last_time: u64,
) -> Vec<PowerColumn> {
    let mut columns = vec![];
    let mut px = 0.0f32;
    while px < end_px {
        let t0 = time_at(f64::from(px));
        if t0 > last_time {
            break;
        }
        let t1 = time_at(f64::from(px) + 1.0).max(t0 + 1).min(last_time + 1);
        // the event in force at t0, and those that start before t1
        let first = h.event_at(t0);
        let last = h.times.partition_point(|&e| e < t1);
        let power = first
            .map_or(0..last, |f| f..last.max(f + 1))
            .map(|e| h.total[e])
            .filter(|p| p.is_finite())
            .fold(None, |m: Option<f64>, p| Some(m.map_or(p, |m| m.max(p))));
        columns.push(PowerColumn { px, power });
        px += 1.0;
    }
    columns
}

/// What a power row draws
pub struct PowerDrawingCommands {
    pub columns: Vec<PowerColumn>,
    /// The scale of the row, dBm: (bottom, top)
    pub range: (f64, f64),
    /// The record's signals are being loaded
    pub loading: bool,
}

/// The scale of a power row, dBm: from below the weakest event with a
/// signal (no more than 100 dB below the strongest), so that it still shows
/// as a bar, to a little above the strongest
#[must_use]
pub fn power_scale(h: &SpectrumHistory) -> (f64, f64) {
    let Some((lo, hi)) = h.total_range() else {
        return (-100.0, 0.0);
    };
    let (lo, hi) = (PowerScale::Dbm.of(lo), PowerScale::Dbm.of(hi));
    let lo = lo.max(hi - 100.0);
    let span = hi - lo;
    (lo - (span * 0.25).max(6.0), hi + (span * 0.05).max(1.0))
}

pub(crate) fn power_draw_commands(
    displayed_variable: &crate::displayed_item::DisplayedVariable,
    display_id: crate::displayed_item::DisplayedItemRef,
    waves: &WaveData,
    view_width: f32,
    viewport_idx: usize,
) -> Option<crate::drawing_canvas::VariableDrawCommands> {
    let wc = waves.inner.as_waves()?;
    let record = record_of_field(wc, &displayed_variable.variable_ref)?;
    let (commands, local_msgs) = match history_of(waves, &record) {
        Err(unloaded) => (
            PowerDrawingCommands {
                columns: vec![],
                range: (0.0, 1.0),
                loading: true,
            },
            if unloaded.is_empty() {
                vec![]
            } else {
                vec![Message::LoadVariables(unloaded)]
            },
        ),
        Ok(h) => {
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
            (
                PowerDrawingCommands {
                    columns: power_columns(
                        &h,
                        time_at,
                        view_width.floor().max(0.0) + 1.0,
                        last_time,
                    ),
                    range: power_scale(&h),
                    loading: false,
                },
                vec![],
            )
        }
    };
    let mut local_commands = HashMap::new();
    local_commands.insert(
        vec![],
        crate::drawing_canvas::DrawingCommands::SpectrumPower(commands),
    );
    Some(crate::drawing_canvas::VariableDrawCommands {
        draw_clock_edges: false,
        clock_edges: vec![],
        sample_edges: vec![],
        display_id,
        local_commands,
        local_msgs,
    })
}

/// Draw a power row: the power as a line filled down to the row's bottom
/// where something is on the net, nothing elsewhere; the top and bottom of
/// the scale written at the left
pub fn draw_power(
    commands: &PowerDrawingCommands,
    color: Color32,
    offset: f32,
    height_scaling_factor: f32,
    ctx: &mut crate::view::DrawingContext,
) {
    use emath::{Align2, Pos2, Rect};
    use epaint::{CornerRadius, PathShape, Stroke};

    let row_height = ctx.cfg.line_height * height_scaling_factor;
    if commands.loading {
        let pos = (ctx.to_screen)(ctx.cfg.canvas_size.x * 0.5, offset + row_height * 0.5);
        ctx.painter.text(
            pos,
            Align2::CENTER_CENTER,
            "Loading the spectrum...",
            egui::FontId::monospace(ctx.cfg.text_size),
            ctx.theme.foreground.gamma_multiply(0.6),
        );
        return;
    }
    let (bottom, top_dbm) = commands.range;
    let top = offset + row_height * 0.1;
    let height = row_height * 0.8;
    let y_at = |dbm: f64| {
        let f = ((dbm - bottom) / (top_dbm - bottom).max(1e-9)).clamp(0.0, 1.0);
        top + height * (1.0 - f as f32)
    };
    let base = top + height;
    let stroke = Stroke::new(1.5, color);
    let mut line: Vec<Pos2> = vec![];
    let flush = |line: &mut Vec<Pos2>, ctx: &mut crate::view::DrawingContext| {
        if line.len() > 1 {
            ctx.painter
                .add(PathShape::line(std::mem::take(line), stroke));
        }
        line.clear();
    };
    for (i, column) in commands.columns.iter().enumerate() {
        let x0 = column.px;
        let x1 = commands
            .columns
            .get(i + 1)
            .map_or(column.px + 1.0, |next| next.px);
        let Some(power) = column.power else {
            flush(&mut line, ctx);
            continue;
        };
        let y = y_at(PowerScale::Dbm.of(power));
        ctx.painter.rect_filled(
            Rect::from_two_pos((ctx.to_screen)(x0, y), (ctx.to_screen)(x1, base)),
            CornerRadius::ZERO,
            color.gamma_multiply(0.3),
        );
        if line.is_empty() {
            line.push((ctx.to_screen)(x0, base));
        }
        line.push((ctx.to_screen)(x0, y));
        line.push((ctx.to_screen)(x1, y));
        if commands
            .columns
            .get(i + 1)
            .is_none_or(|c| c.power.is_none())
        {
            line.push((ctx.to_screen)(x1, base));
        }
    }
    flush(&mut line, ctx);

    // the scale
    let font = egui::FontId::monospace(ctx.cfg.text_size * 0.8);
    let weak = ctx.theme.foreground.gamma_multiply(0.55);
    for (dbm, y, align) in [
        (top_dbm, offset + 1.0, Align2::LEFT_TOP),
        (bottom, offset + row_height - 1.0, Align2::LEFT_BOTTOM),
    ] {
        ctx.painter.text(
            (ctx.to_screen)(2.0, y),
            align,
            format!("{dbm:.0} dBm"),
            font.clone(),
            weak,
        );
    }
}

/// The value of a power row at `t`: the power of the event in force, or
/// what is (not) on the net
#[must_use]
pub fn power_text(waves: &WaveData, variable: &VariableRef, t: u64) -> Option<String> {
    let record = record_of_field(waves.inner.as_waves()?, variable)?;
    let Ok(h) = history_of(waves, &record) else {
        return Some("loading…".to_string());
    };
    Some(match h.event_at(t) {
        None => "-".to_string(),
        Some(e) if h.silent(e) => "nothing".to_string(),
        Some(e) => format!("{:.1} dBm", PowerScale::Dbm.of(h.total[e])),
    })
}

/// The variables shown as analog rows, in the order of the rows (each once)
fn analog_rows(waves: &WaveData) -> Vec<VariableRef> {
    let mut vars: Vec<VariableRef> = vec![];
    for node in waves.items_tree.iter_visible() {
        if let Some(crate::displayed_item::DisplayedItem::Variable(v)) =
            waves.displayed_items.get(&node.item_ref)
            && v.analog.is_some()
            && !vars.contains(&v.variable_ref)
        {
            vars.push(v.variable_ref.clone());
        }
    }
    vars
}

#[cfg(test)]
mod pane_tests {
    use super::*;

    // What a state file keeps of the pane: its tables and columns too
    #[test]
    fn the_pane_goes_through_a_state_file() {
        let pane = SpectrumPane {
            open: true,
            tables: vec!["/x/rc_ac.raw".to_string()],
            columns: vec![
                TableColumn {
                    table: "/x/rc_ac.raw".to_string(),
                    plot: 0,
                    column: "OUT".to_string(),
                    ..TableColumn::default()
                },
                TableColumn {
                    table: "/x/loop1.raw".to_string(),
                    plot: 0,
                    column: "o".to_string(),
                    over: Some("f".to_string()),
                    negate: true,
                },
            ],
            log_f: true,
            y: YAxis::Bode,
            margins: true,
            ..SpectrumPane::default()
        };
        let text = ron::to_string(&pane).unwrap();
        let back: SpectrumPane = ron::from_str(&text).unwrap();
        assert_eq!(back, pane);
        // a plain column is saved as before ratios were
        assert!(
            text.contains(r#"(table:"/x/rc_ac.raw",plot:0,column:"OUT")"#),
            "{text}"
        );
        let old: SpectrumPane =
            ron::from_str(r#"(columns: [(table: "/t.raw", plot: 1, column: "v")])"#).unwrap();
        assert_eq!(old.columns[0].over, None);
        assert!(!old.columns[0].negate && !old.margins);
        // a pane saved before tables were kept
        let old: SpectrumPane = ron::from_str("(open: true, range_db: 60.0)").unwrap();
        assert!(old.open && old.columns.is_empty() && old.range_db == 60.0);
        // (and before FFTs)
        assert!(old.ffts.is_empty() && old.fft == FftSettings::default());
        // FFTs and their settings kept
        let mut pane = SpectrumPane::default();
        pane.add_fft(VariableRef::from_hierarchy_string("top.out"));
        pane.fft = FftSettings {
            window: FftWindow::BlackmanHarris,
            points: 65536,
            span: FftSpan::Markers,
        };
        let back: SpectrumPane = ron::from_str(&ron::to_string(&pane).unwrap()).unwrap();
        assert_eq!(back, pane);
        assert_eq!(back.columns[0].table, "fft:top.out");
    }

    fn ac_store() -> std::path::PathBuf {
        std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../libsvcd/rust/tests/data/xyce-ac.svcd")
    }

    fn copy_store(to: &std::path::Path) {
        std::fs::create_dir(to).unwrap();
        for f in std::fs::read_dir(ac_store()).unwrap() {
            let f = f.unwrap();
            std::fs::copy(f.path(), to.join(f.file_name())).unwrap();
        }
    }

    #[test]
    fn a_spice_runs_store_is_a_table() {
        let t = read_table(ac_store().to_str().unwrap()).unwrap();
        assert_eq!(t.plots.len(), 1);
        assert_eq!(t.plots[0].kind, TableKind::Ac);
        assert_eq!(t.plots[0].freq.len(), 41);
        assert!(t.plots[0].freq[0] == 1e3, "{}", t.plots[0].freq[0]);
    }

    #[test]
    fn a_raw_link_into_svcdfs_unmounted_is_read_from_its_store() {
        let dir = tempfile::tempdir().unwrap();
        copy_store(&dir.path().join("rc_ac.svcd"));
        let raw = dir.path().join("rc_ac.raw");
        std::os::unix::fs::symlink("/nonexistent-svcdfs/rc_ac.raw", &raw).unwrap();
        let t = read_table(raw.to_str().unwrap()).unwrap();
        assert_eq!(t.plots[0].freq.len(), 41);
        // and a raw file that is missing, with no store: the error
        let lone = dir.path().join("lone.raw");
        std::os::unix::fs::symlink("/nonexistent-svcdfs/lone.raw", &lone).unwrap();
        assert!(read_table(lone.to_str().unwrap()).is_err());
    }

    #[test]
    fn a_tables_path_keeps_a_links_name() {
        let dir = tempfile::tempdir().unwrap();
        let raw = dir.path().join("x.raw");
        std::os::unix::fs::symlink("/nonexistent-svcdfs/x.raw", &raw).unwrap();
        let kept = table_path(raw.to_str().unwrap());
        let want = std::fs::canonicalize(dir.path()).unwrap().join("x.raw");
        assert_eq!(kept, want.to_str().unwrap());
    }
}
