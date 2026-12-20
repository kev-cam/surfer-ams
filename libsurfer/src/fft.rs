//! The spectrum of a stretch of a time signal: the FFT the spectrum pane
//! shows for an analog row (`SpectrumPane::ffts`).
//!
//! The row is sampled at N points evenly spaced over the span, its value at
//! each as the row draws it (on the line between two samples in the
//! Interpolated style, along the slope of a level + slope event), from the
//! start of the span to one step short of its end: the N steps make the
//! span, so that the bins are the multiples of 1/span and a signal with a
//! whole number of periods in the span falls on one.  A window is applied
//! and the result scaled so that a sinusoid of amplitude A on a bin reads A
//! there (one-sided; the bin at 0 Hz is the mean).  The phase of a bin is
//! that of a cosine starting at the start of the span.
//!
//! The result is a frequency table of one plot and one complex column
//! (`freq_table`), so that the pane draws, marks and reads it as it does a
//! SPICE AC result: dB of the amplitude (dBV for volts, with the scale dB),
//! phase, Bode.

use std::f64::consts::PI;
use std::sync::Arc;

use itertools::Itertools;
use num::ToPrimitive;

use crate::analog_signal_cache::{AnalogCacheEntry, AnalogSignalCache};
use crate::displayed_item::{AnalogRenderStyle, DisplayedItem};
use crate::freq_table::{Column, Plot, Table, TableKind, Values};
use crate::wave_container::{VariableRef, VariableRefExt};
use crate::wave_data::WaveData;

/// The window the samples are weighed with before the transform
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, serde::Serialize, serde::Deserialize)]
pub enum FftWindow {
    /// No window: exact on a bin, the most leakage off one
    Rectangular,
    /// Hann: the usual compromise
    #[default]
    Hann,
    /// Blackman-Harris (4 terms): the least leakage, for distortion and
    /// spurs 90 dB down, at the cost of wider lines
    BlackmanHarris,
}

impl FftWindow {
    pub const ALL: [FftWindow; 3] = [
        FftWindow::Rectangular,
        FftWindow::Hann,
        FftWindow::BlackmanHarris,
    ];

    #[must_use]
    pub fn parse(s: &str) -> Option<Self> {
        match s {
            "rectangular" | "rect" | "none" => Some(FftWindow::Rectangular),
            "hann" | "hanning" => Some(FftWindow::Hann),
            "blackman-harris" | "blackmanharris" | "bh" => Some(FftWindow::BlackmanHarris),
            _ => None,
        }
    }

    /// Its name in commands
    #[must_use]
    pub fn name(self) -> &'static str {
        match self {
            FftWindow::Rectangular => "rectangular",
            FftWindow::Hann => "hann",
            FftWindow::BlackmanHarris => "blackman-harris",
        }
    }

    /// Its name in the pane
    #[must_use]
    pub fn label(self) -> &'static str {
        match self {
            FftWindow::Rectangular => "Rectangular",
            FftWindow::Hann => "Hann",
            FftWindow::BlackmanHarris => "Blackman-Harris",
        }
    }

    /// The weight of sample `i` of `n` (the periodic form of the window,
    /// which is what a transform of `n` points wants)
    fn weight(self, i: usize, n: usize) -> f64 {
        let x = 2.0 * PI * i as f64 / n as f64;
        match self {
            FftWindow::Rectangular => 1.0,
            FftWindow::Hann => 0.5 - 0.5 * x.cos(),
            FftWindow::BlackmanHarris => {
                0.35875 - 0.48829 * x.cos() + 0.14128 * (2.0 * x).cos() - 0.01168 * (3.0 * x).cos()
            }
        }
    }
}

/// What part of the signal the FFT is of
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, serde::Serialize, serde::Deserialize)]
pub enum FftSpan {
    /// What the waveform view shows (its active viewport)
    #[default]
    View,
    /// From the first to the second of the two markers with the lowest
    /// numbers
    Markers,
}

impl FftSpan {
    #[must_use]
    pub fn parse(s: &str) -> Option<Self> {
        match s {
            "view" => Some(FftSpan::View),
            "markers" => Some(FftSpan::Markers),
            _ => None,
        }
    }

    #[must_use]
    pub fn name(self) -> &'static str {
        match self {
            FftSpan::View => "view",
            FftSpan::Markers => "markers",
        }
    }
}

/// The numbers of points an FFT can have (powers of two)
pub const FFT_POINTS: [usize; 6] = [1024, 4096, 16384, 65536, 262_144, 1_048_576];

/// How the FFTs of the pane are taken: the same for all of them
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(default)]
pub struct FftSettings {
    pub window: FftWindow,
    /// The number of samples, a power of two (one of [`FFT_POINTS`])
    pub points: usize,
    pub span: FftSpan,
}

impl Default for FftSettings {
    fn default() -> Self {
        FftSettings {
            window: FftWindow::default(),
            points: 16384,
            span: FftSpan::default(),
        }
    }
}

/// The discrete Fourier transform of (`re`, `im`) in place, X_k =
/// Σ x_j e^(-2πi jk/n); `n` a power of two (radix 2, decimation in time)
///
/// # Panics
/// Where the two are not of the same length, a power of two
pub fn fft_in_place(re: &mut [f64], im: &mut [f64]) {
    let n = re.len();
    assert_eq!(n, im.len(), "re and im of one length");
    assert!(n.is_power_of_two(), "{n} points: not a power of two");
    if n < 2 {
        return;
    }
    // the inputs in bit-reversed order
    let bits = n.trailing_zeros();
    for i in 0..n {
        let j = i.reverse_bits() >> (usize::BITS - bits);
        if j > i {
            re.swap(i, j);
            im.swap(i, j);
        }
    }
    // the twiddles of the last stage; a stage of length `len` takes every
    // (n / len)th of them (each a cos and sin of its own, so that no error
    // builds up from one to the next)
    let twiddles: Vec<(f64, f64)> = (0..n / 2)
        .map(|k| {
            let a = -2.0 * PI * k as f64 / n as f64;
            (a.cos(), a.sin())
        })
        .collect();
    let mut len = 2;
    while len <= n {
        let half = len / 2;
        let step = n / len;
        for start in (0..n).step_by(len) {
            for k in 0..half {
                let (wr, wi) = twiddles[k * step];
                let (a, b) = (start + k, start + k + half);
                let tr = re[b] * wr - im[b] * wi;
                let ti = re[b] * wi + im[b] * wr;
                re[b] = re[a] - tr;
                im[b] = im[a] - ti;
                re[a] += tr;
                im[a] += ti;
            }
        }
        len *= 2;
    }
}

/// The one-sided amplitude spectrum of `samples` (a power of two of them,
/// `dt` seconds apart) under `window`: the frequency of each bin from 0 to
/// half the sampling rate, and its complex amplitude, scaled so that a
/// cosine of amplitude A on a bin reads A there with its phase
#[must_use]
pub fn amplitude_spectrum(
    samples: &[f64],
    dt: f64,
    window: FftWindow,
) -> (Vec<f64>, Vec<[f64; 2]>) {
    let n = samples.len();
    let weights: Vec<f64> = (0..n).map(|i| window.weight(i, n)).collect();
    // (the window's coherent gain: what a line on a bin is weighed by)
    let gain = weights.iter().sum::<f64>() / n as f64;
    let mut re: Vec<f64> = samples.iter().zip(&weights).map(|(x, w)| x * w).collect();
    let mut im = vec![0.0; n];
    fft_in_place(&mut re, &mut im);
    let bins = n / 2 + 1;
    let freq = (0..bins).map(|k| k as f64 / (n as f64 * dt)).collect();
    let amps = (0..bins)
        .map(|k| {
            // (the bins at 0 and at half the rate have no twin)
            let twin = if k == 0 || 2 * k == n { 1.0 } else { 2.0 };
            let scale = twin / (n as f64 * gain);
            [re[k] * scale, im[k] * scale]
        })
        .collect();
    (freq, amps)
}

/// The values of a row from tick `t0` to `t1`, at `n` points evenly spaced,
/// the first at `t0` and the last one step short of `t1`, each as the row
/// draws the signal there.  An error where the span begins before the
/// signal's first sample, or where the signal has no number over part of
/// it (undefined, or not recorded).
pub fn sample_row(
    cache: &AnalogSignalCache,
    t0: u64,
    t1: u64,
    n: usize,
    interpolated: bool,
) -> Result<Vec<f64>, String> {
    if t1 <= t0 {
        return Err("the span has no length".to_string());
    }
    let span = u128::from(t1 - t0);
    let n128 = n as u128;
    (0..n)
        .map(|i| {
            // (exactly: the tick and the fraction of the next one)
            let at = span * i as u128;
            let whole = t0 + (at / n128) as u64;
            let frac = (at % n128) as f64 / n as f64;
            match cache.shown_value_at_frac(whole, frac, interpolated) {
                None => Err("the span begins before the signal's first sample".to_string()),
                Some(v) if !v.is_finite() => Err(
                    "the signal has no number over part of the span (undefined or not recorded)"
                        .to_string(),
                ),
                Some(v) => Ok(v),
            }
        })
        .collect()
}

/// The table of an FFT: one plot of the bins against frequency, one
/// complex column `name` of their amplitudes in `unit`
#[must_use]
pub fn fft_table(
    name: &str,
    unit: Option<&str>,
    title: String,
    freq: Vec<f64>,
    amps: Vec<[f64; 2]>,
) -> Table {
    Table {
        plots: vec![Plot {
            title,
            kind: TableKind::Fft,
            freq,
            columns: vec![Column {
                name: name.to_string(),
                unit: unit.map(str::to_string),
                values: Values::Complex(amps),
                power_like: false,
            }],
        }],
    }
}

/// The key of the FFT of `var` among the pane's tables (no file has it)
#[must_use]
pub fn fft_key(var: &VariableRef) -> String {
    format!("{FFT_KEY_PREFIX}{}", var.full_path_string())
}

/// What the keys of FFTs among the pane's tables begin with
pub const FFT_KEY_PREFIX: &str = "fft:";

/// What the FFT of a row is taken of: the row's cache, how it draws the
/// signal, and the span in ticks of the time table
#[derive(Clone)]
pub struct FftSource {
    pub entry: Arc<AnalogCacheEntry>,
    pub interpolated: bool,
    pub unit: Option<String>,
    pub t0: u64,
    pub t1: u64,
    /// Seconds per tick
    pub tick: f64,
}

/// What the FFT of `var` is to be taken of: its analog row (the first that
/// shows it), over `span`.  An error, to show in the pane, where there is
/// none, or nothing to take.
pub fn fft_source(waves: &WaveData, var: &VariableRef, span: FftSpan) -> Result<FftSource, String> {
    let name = var.full_path_string();
    let shown = waves
        .items_tree
        .iter_visible()
        .filter_map(|node| match waves.displayed_items.get(&node.item_ref) {
            Some(DisplayedItem::Variable(v)) if v.variable_ref == *var => Some(v),
            _ => None,
        })
        .collect_vec();
    if shown.is_empty() {
        return Err(format!("{name} is not shown: add it to the waveform view"));
    }
    let Some(analog) = shown.iter().find_map(|v| v.analog.as_ref()) else {
        return Err(format!(
            "{name} is not an analog row: Analog → Step or Interpolated in its menu"
        ));
    };
    let Some(entry) = analog.cache.clone() else {
        return Err("waiting for the row to be drawn".to_string());
    };
    let Some(cache) = entry.get() else {
        return Err("waiting for the row to be drawn".to_string());
    };
    let tick = waves
        .inner
        .as_waves()
        .and_then(|w| crate::view::tick_seconds(&w.metadata().timescale))
        .ok_or("the waveform has no time unit")?;
    let end = waves
        .max_timestamp()
        .and_then(|t| t.to_u64())
        .unwrap_or(cache.max_timestamp);
    let (t0, t1) = match span {
        FftSpan::View => {
            let viewport = waves.viewports[waves.last_active_viewport_idx];
            let range = waves.time_range();
            let t0 = viewport.left_edge_time(range).to_u64().unwrap_or(0);
            let t1 = viewport.right_edge_time(range).to_u64().unwrap_or(0);
            // (what there is of the signal in view)
            (t0.max(cache.first_time()), t1.min(end))
        }
        FftSpan::Markers => {
            let times = waves
                .markers
                .iter()
                .sorted_by_key(|(idx, _)| **idx)
                .take(2)
                .filter_map(|(_, t)| t.to_u64())
                .sorted()
                .collect_vec();
            let [t0, t1] = times[..] else {
                return Err("place two markers: the FFT is of the span between them".to_string());
            };
            (t0, t1)
        }
    };
    if t1 <= t0 {
        return Err(format!(
            "no span of {name} to take (the view is outside it)"
        ));
    }
    let unit = waves
        .inner
        .as_waves()
        .and_then(|w| w.physical_unit(var))
        .filter(|u| !u.trim().is_empty());
    Ok(FftSource {
        entry,
        interpolated: analog.settings.render_style == AnalogRenderStyle::Interpolated,
        unit,
        t0,
        t1,
        tick,
    })
}

/// The FFT of `src` under `settings`, as a table of one column named
/// `name`, and its title saying what it is of
pub fn take_fft(src: &FftSource, name: &str, settings: FftSettings) -> Result<Table, String> {
    let cache = src.entry.get().ok_or("waiting for the row to be drawn")?;
    let n = settings.points;
    let samples = sample_row(cache, src.t0, src.t1, n, src.interpolated)?;
    let span = (src.t1 - src.t0) as f64 * src.tick;
    let (freq, amps) = amplitude_spectrum(&samples, span / n as f64, settings.window);
    let title = format!(
        "FFT of {name} from {} to {}: {n} points, {} window, bins {} apart",
        crate::spectrum::fmt_seconds(src.t0 as f64 * src.tick),
        crate::spectrum::fmt_seconds(src.t1 as f64 * src.tick),
        settings.window.label(),
        crate::spectrum::fmt_hz(1.0 / span),
    );
    Ok(fft_table(name, src.unit.as_deref(), title, freq, amps))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The transform the slow way
    fn dft(x: &[f64]) -> Vec<[f64; 2]> {
        let n = x.len();
        (0..n)
            .map(|k| {
                x.iter().enumerate().fold([0.0, 0.0], |acc, (j, v)| {
                    let a = -2.0 * PI * (j * k) as f64 / n as f64;
                    [acc[0] + v * a.cos(), acc[1] + v * a.sin()]
                })
            })
            .collect()
    }

    #[test]
    fn fft_is_the_dft() {
        for n in [1, 2, 4, 8, 64, 256] {
            let x: Vec<f64> = (0..n)
                .map(|i| ((i * 7919) % 97) as f64 / 13.0 - 3.0)
                .collect();
            let (mut re, mut im) = (x.clone(), vec![0.0; n]);
            fft_in_place(&mut re, &mut im);
            for (k, [dr, di]) in dft(&x).into_iter().enumerate() {
                assert!((re[k] - dr).abs() < 1e-9 * n as f64, "n {n} k {k}");
                assert!((im[k] - di).abs() < 1e-9 * n as f64, "n {n} k {k}");
            }
        }
    }

    #[test]
    #[should_panic(expected = "not a power of two")]
    fn fft_wants_a_power_of_two() {
        fft_in_place(&mut [0.0; 6], &mut [0.0; 6]);
    }

    /// A cosine on a bin reads its amplitude and phase there, under every
    /// window; the mean is the bin at 0 Hz
    #[test]
    fn a_cosine_on_a_bin_reads_its_amplitude_and_phase() {
        let n = 1024;
        let dt = 1e-6;
        for window in FftWindow::ALL {
            let x: Vec<f64> = (0..n)
                .map(|i| 0.25 + 1.5 * (2.0 * PI * 50.0 * i as f64 / n as f64 + 0.3).cos())
                .collect();
            let (freq, amps) = amplitude_spectrum(&x, dt, window);
            assert_eq!(freq.len(), n / 2 + 1);
            assert!((freq[50] - 50.0 / (n as f64 * dt)).abs() < 1e-6);
            let [re, im] = amps[50];
            assert!(
                (re.hypot(im) - 1.5).abs() < 1e-9,
                "{window:?}: {}",
                re.hypot(im)
            );
            assert!((im.atan2(re) - 0.3).abs() < 1e-9, "{window:?}");
            assert!(
                (amps[0][0] - 0.25).abs() < 1e-9,
                "{window:?}: {:?}",
                amps[0]
            );
            // (far from the line and from 0 Hz: nothing, to the window's
            // leakage)
            let far = amps[200][0].hypot(amps[200][1]);
            assert!(far < 1e-9, "{window:?}: {far}");
        }
    }

    /// Off a bin the windows differ in leakage: Blackman-Harris keeps a
    /// line's skirt 90 dB down a few bins away, where the rectangular
    /// window does not get to 40 dB
    #[test]
    fn windows_differ_in_leakage_off_a_bin() {
        let n = 4096;
        let x: Vec<f64> = (0..n)
            .map(|i| (2.0 * PI * 100.5 * i as f64 / n as f64).cos())
            .collect();
        let db = |window: FftWindow, k: usize| {
            let (_, a) = amplitude_spectrum(&x, 1.0, window);
            20.0 * a[k][0].hypot(a[k][1]).log10()
        };
        assert!(db(FftWindow::BlackmanHarris, 110) < -90.0);
        assert!(db(FftWindow::Rectangular, 110) > -40.0);
        assert!(db(FftWindow::Hann, 110) < db(FftWindow::Rectangular, 110));
    }

    fn cache(samples: &[(u64, f64)]) -> AnalogSignalCache {
        AnalogSignalCache::of_samples(samples.to_vec(), 1000)
    }

    #[test]
    fn a_row_is_sampled_evenly_as_it_is_drawn() {
        let c = cache(&[(0, 0.0), (10, 10.0), (20, 0.0)]);
        // 4 points over 0..20: 0, 5, 10, 15
        assert_eq!(
            sample_row(&c, 0, 20, 4, false).unwrap(),
            [0.0, 0.0, 10.0, 10.0]
        );
        assert_eq!(
            sample_row(&c, 0, 20, 4, true).unwrap(),
            [0.0, 5.0, 10.0, 5.0]
        );
        // (between ticks: 8 points over 0..2, a quarter tick apart)
        assert_eq!(
            sample_row(&c, 0, 2, 8, true).unwrap(),
            [0.0, 0.25, 0.5, 0.75, 1.0, 1.25, 1.5, 1.75]
        );
        assert!(sample_row(&c, 5, 5, 4, true).is_err());
        let c = cache(&[(10, 1.0), (20, f64::NAN), (30, 1.0)]);
        assert!(
            sample_row(&c, 0, 30, 4, false)
                .unwrap_err()
                .contains("first sample")
        );
        assert!(
            sample_row(&c, 10, 30, 4, false)
                .unwrap_err()
                .contains("no number")
        );
    }

    #[test]
    fn settings_parse_and_have_names() {
        for w in FftWindow::ALL {
            assert_eq!(FftWindow::parse(w.name()), Some(w));
        }
        for s in [FftSpan::View, FftSpan::Markers] {
            assert_eq!(FftSpan::parse(s.name()), Some(s));
        }
        assert!(FFT_POINTS.iter().all(|n| n.is_power_of_two()));
        assert!(FFT_POINTS.contains(&FftSettings::default().points));
    }
}
