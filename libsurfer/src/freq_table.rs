//! Frequency tables: what a SPICE simulator writes for an AC, noise or
//! harmonic-balance analysis, read for the spectrum pane (`spectrum`).
//!
//! Two kinds of file are read:
//! - SPICE3 raw files (Xyce `-r`, VACASK, ngspice): binary or ASCII, real
//!   or complex, one or more plots, whose first variable is the frequency.
//!   A plot whose frequency starts again (a sweep) is split into one plot
//!   per run.
//! - Xyce `.prn` files with a `FREQ` column: `.FD.prn` (AC), `.NOISE.prn`
//!   and `.HB.FD.prn`, whitespace or comma separated.  `Re(X)`/`Im(X)` and
//!   `VR(X)`/`VI(X)` (also `IR`/`II`) pairs are read as one complex column.
//!
//! A harmonic-balance spectrum is kept one-sided with peak amplitudes, as
//! VACASK writes it: Xyce's two-sided `.HB.FD.prn` is folded (2 X(f) at
//! f > 0, X(0) at 0, the negative frequencies dropped).
//!
//! The power of a point (what the pane's dBm/dB/|X| scales take): |X|² for
//! a complex column and for a real one, except the columns of a noise
//! analysis (output and input noise, each source's part, VACASK's power
//! gain), which are power spectral densities already (V²/Hz): their value.

use std::fmt::Write as _;

/// What analysis a plot is of: how it is drawn
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TableKind {
    /// A small-signal sweep (AC, and VACASK's HBAC and PAC): a curve
    Ac,
    /// Noise densities: a curve
    Noise,
    /// The lines of a periodic steady state: stems
    Hb,
    /// Anything else against frequency: a curve
    Other,
    /// The FFT of a stretch of a time signal (the bins): a curve
    Fft,
}

impl TableKind {
    fn of_plotname(name: &str) -> TableKind {
        let n = name.to_ascii_lowercase();
        if n.contains("noise") {
            TableKind::Noise
        } else if n.contains("harmonic balance") {
            TableKind::Hb
        } else if n.contains("ac") || n.contains("small signal") || n.contains("small-signal") {
            TableKind::Ac
        } else {
            TableKind::Other
        }
    }

    #[must_use]
    pub fn label(self) -> &'static str {
        match self {
            TableKind::Ac => "AC",
            TableKind::Noise => "noise",
            TableKind::Hb => "HB",
            TableKind::Other => "table",
            TableKind::Fft => "FFT",
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub enum Values {
    Real(Vec<f64>),
    Complex(Vec<[f64; 2]>),
}

#[derive(Debug, Clone, PartialEq)]
pub struct Column {
    pub name: String,
    /// The raw file's type of it ("voltage", "current"; VACASK "notype")
    pub unit: Option<String>,
    pub values: Values,
    /// Its values are powers (spectral densities), not amplitudes
    pub power_like: bool,
}

impl Column {
    /// The power of point `i`: |X|², or X for a power-like column
    #[must_use]
    pub fn power(&self, i: usize) -> f64 {
        match &self.values {
            Values::Real(v) => {
                if self.power_like {
                    v[i]
                } else {
                    v[i] * v[i]
                }
            }
            Values::Complex(v) => v[i][0] * v[i][0] + v[i][1] * v[i][1],
        }
    }

    /// The phase of point `i` in degrees (-180, 180]; `None` for a real
    /// column
    #[must_use]
    pub fn phase_deg(&self, i: usize) -> Option<f64> {
        match &self.values {
            Values::Real(_) => None,
            Values::Complex(v) => Some(v[i][1].atan2(v[i][0]).to_degrees()),
        }
    }

    /// Point `i` as a complex amplitude (re, im): a real column's value
    /// with no imaginary part; `None` for a power-like column, which is a
    /// density, not an amplitude
    #[must_use]
    pub fn value(&self, i: usize) -> Option<[f64; 2]> {
        match &self.values {
            Values::Real(_) if self.power_like => None,
            Values::Real(v) => Some([v[i], 0.0]),
            Values::Complex(v) => Some(v[i]),
        }
    }

    #[must_use]
    pub fn is_complex(&self) -> bool {
        matches!(self.values, Values::Complex(_))
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct Plot {
    /// The raw file's plot name ("AC Analysis"), or what the `.prn` file is
    pub title: String,
    pub kind: TableKind,
    /// Hz, one per point
    pub freq: Vec<f64>,
    pub columns: Vec<Column>,
}

impl Plot {
    #[must_use]
    pub fn column(&self, name: &str) -> Option<&Column> {
        self.columns.iter().find(|c| c.name == name)
    }

    /// The name of the column `name` gives: itself, or for `X[K]` VACASK's
    /// sideband column `X;K` (a command line cannot have a `;` in a word)
    #[must_use]
    pub fn column_named(&self, name: &str) -> Option<String> {
        if self.column(name).is_some() {
            return Some(name.to_string());
        }
        let (base, k) = name.strip_suffix(']')?.rsplit_once('[')?;
        k.parse::<i64>().ok()?;
        let sideband = format!("{base};{k}");
        self.column(&sideband).map(|_| sideband)
    }
}

/// The plots of one file
#[derive(Debug, Clone, PartialEq)]
pub struct Table {
    pub plots: Vec<Plot>,
}

impl Table {
    /// The file's contents, by what they start with: a raw file has a
    /// `Title:` or `Plotname:` line first, anything else is read as `.prn`.
    /// `name` (the file name) tells a `.prn` file's analysis.
    pub fn parse(bytes: &[u8], name: &str) -> Result<Table, String> {
        let head = String::from_utf8_lossy(&bytes[..bytes.len().min(4096)]);
        let first = head.lines().next().unwrap_or("").trim_start();
        let plots = if first.starts_with("Title:") || first.starts_with("Plotname:") {
            parse_raw(bytes)?
        } else {
            let text = std::str::from_utf8(bytes)
                .map_err(|_| format!("{name} is neither a raw file nor a .prn file"))?;
            parse_prn(text, name)?
        };
        if plots.is_empty() {
            return Err(format!("{name} has no analysis against frequency"));
        }
        Ok(Table { plots })
    }

    /// A one-line description of each plot, for menus and messages
    #[must_use]
    pub fn describe(&self) -> String {
        let mut s = String::new();
        for (i, p) in self.plots.iter().enumerate() {
            if i > 0 {
                s.push_str("; ");
            }
            let _ = write!(
                s,
                "{} ({}, {} points, {} columns)",
                p.title,
                p.kind.label(),
                p.freq.len(),
                p.columns.len()
            );
        }
        s
    }
}

fn power_like(kind: TableKind, name: &str) -> bool {
    // The columns of a noise analysis are densities (VACASK: onoise, gain
    // (a power gain), n(...); Xyce: ONOISE, INOISE, DNO(...), DNI(...)).
    // Complex columns never are.
    let _ = name;
    kind == TableKind::Noise
}

// ---------------------------------------------------------------- raw files

struct RawHeader {
    plotname: String,
    complex: bool,
    nvars: usize,
    npoints: Option<usize>,
    names: Vec<String>,
    types: Vec<String>,
    binary: bool,
    /// Where the data starts
    data: usize,
}

/// The header of the plot that starts at `pos`
fn raw_header(bytes: &[u8], pos: usize) -> Result<Option<RawHeader>, String> {
    let mut at = pos;
    let mut plotname = String::new();
    let mut flags = String::new();
    let mut nvars = None;
    let mut npoints = None;
    let mut names = vec![];
    let mut types = vec![];
    let mut in_vars = false;
    loop {
        if at >= bytes.len() {
            return if at == pos || bytes[pos..].iter().all(u8::is_ascii_whitespace) {
                Ok(None)
            } else {
                Err("a raw file's header ends before its data".to_string())
            };
        }
        let end = bytes[at..]
            .iter()
            .position(|&b| b == b'\n')
            .map_or(bytes.len(), |e| at + e);
        let line = String::from_utf8_lossy(&bytes[at..end]);
        let line = line.trim_end_matches('\r');
        let next = (end + 1).min(bytes.len());
        let trimmed = line.trim();
        if in_vars && names.len() < nvars.unwrap_or(0) {
            // "\t0\tfrequency\tfrequency" (and maybe more fields)
            let mut f = trimmed.split_whitespace();
            let _index = f.next();
            let name = f
                .next()
                .ok_or_else(|| format!("a variable without a name: {trimmed:?}"))?;
            names.push(name.to_string());
            types.push(f.next().unwrap_or("").to_string());
            at = next;
            continue;
        }
        if let Some((key, value)) = trimmed.split_once(':') {
            let value = value.trim();
            match key.trim().to_ascii_lowercase().as_str() {
                "plotname" => plotname = value.to_string(),
                "flags" => flags = value.to_ascii_lowercase(),
                "no. variables" => {
                    nvars = Some(
                        value
                            .parse::<usize>()
                            .map_err(|_| format!("No. Variables: {value:?}"))?,
                    );
                }
                // Xyce leaves it blank when a run is cut short
                "no. points" => npoints = value.parse::<usize>().ok(),
                "variables" => in_vars = true,
                "binary" | "values" => {
                    let nvars = nvars.ok_or("a raw file without No. Variables")?;
                    if names.len() != nvars {
                        return Err(format!(
                            "a raw file with {} of its {nvars} variables",
                            names.len()
                        ));
                    }
                    return Ok(Some(RawHeader {
                        plotname,
                        complex: flags.contains("complex"),
                        nvars,
                        npoints,
                        names,
                        types,
                        binary: key.trim().eq_ignore_ascii_case("binary"),
                        data: next,
                    }));
                }
                _ => {}
            }
        }
        at = next;
    }
}

/// The plots of a raw file whose first variable is the frequency; the
/// others are skipped
pub fn parse_raw(bytes: &[u8]) -> Result<Vec<Plot>, String> {
    let mut plots = vec![];
    let mut pos = 0;
    while let Some(h) = raw_header(bytes, pos)? {
        let width = if h.complex { 16 } else { 8 };
        let row = width * h.nvars;
        let mut data: Vec<Vec<[f64; 2]>> = vec![vec![]; h.nvars];
        if h.binary {
            let avail = (bytes.len() - h.data) / row.max(1);
            // the count given, or (a run cut short) as many as there are;
            // never more than there are
            let n = h.npoints.unwrap_or(avail).min(avail);
            for p in 0..n {
                for (v, col) in data.iter_mut().enumerate() {
                    let at = h.data + p * row + v * width;
                    let re = f64::from_le_bytes(bytes[at..at + 8].try_into().unwrap());
                    let im = if h.complex {
                        f64::from_le_bytes(bytes[at + 8..at + 16].try_into().unwrap())
                    } else {
                        0.0
                    };
                    col.push([re, im]);
                }
            }
            pos = h.data + n * row;
        } else {
            // "0\t1.0e3\n\t2.5\n" ...; complex values "re,im"
            let text = String::from_utf8_lossy(&bytes[h.data..]);
            let mut tokens = text.split_whitespace();
            let mut consumed_plot = false;
            'points: while h.npoints.is_none_or(|n| data[0].len() < n) {
                let Some(first) = tokens.next() else { break };
                if first.contains(':') {
                    // the next plot's header
                    consumed_plot = true;
                    break;
                }
                for col in &mut data {
                    let Some(tok) = tokens.next() else {
                        break 'points;
                    };
                    let (re, im) = match tok.split_once(',') {
                        Some((re, im)) => (re, im),
                        None => (tok, "0"),
                    };
                    let re = re.parse::<f64>().map_err(|_| format!("a value {tok:?}"))?;
                    let im = im.parse::<f64>().map_err(|_| format!("a value {tok:?}"))?;
                    col.push([re, im]);
                }
            }
            let n = data.iter().map(Vec::len).min().unwrap_or(0);
            for col in &mut data {
                col.truncate(n);
            }
            let _ = consumed_plot;
            // An ASCII raw file is read to its end: one plot
            pos = bytes.len();
        }
        let axis_is_freq = h.names[0].eq_ignore_ascii_case("frequency")
            || h.types[0].eq_ignore_ascii_case("frequency");
        if axis_is_freq {
            plots.extend(split_sweeps(make_plot(&h, data)));
        }
    }
    Ok(plots)
}

fn make_plot(h: &RawHeader, data: Vec<Vec<[f64; 2]>>) -> Plot {
    let kind = TableKind::of_plotname(&h.plotname);
    let mut data = data.into_iter();
    let freq = data
        .next()
        .unwrap_or_default()
        .iter()
        .map(|p| p[0])
        .collect();
    let columns = data
        .zip(h.names.iter().skip(1).zip(h.types.iter().skip(1)))
        .map(|(values, (name, ty))| Column {
            name: name.clone(),
            unit: (!ty.is_empty() && ty != "notype").then(|| ty.clone()),
            power_like: !h.complex && power_like(kind, name),
            values: if h.complex {
                Values::Complex(values)
            } else {
                Values::Real(values.into_iter().map(|p| p[0]).collect())
            },
        })
        .collect();
    Plot {
        title: h.plotname.clone(),
        kind,
        freq,
        columns,
    }
}

/// A sweep of sweeps (the frequency starts again) as one plot per run
fn split_sweeps(plot: Plot) -> Vec<Plot> {
    if plot.kind == TableKind::Hb {
        return vec![plot];
    }
    let mut starts = vec![0];
    for i in 1..plot.freq.len() {
        if plot.freq[i] < plot.freq[i - 1] {
            starts.push(i);
        }
    }
    if starts.len() == 1 {
        return vec![plot];
    }
    starts.push(plot.freq.len());
    let runs = starts.len() - 1;
    starts
        .windows(2)
        .enumerate()
        .map(|(k, w)| {
            let (a, b) = (w[0], w[1]);
            Plot {
                title: format!("{} ({} of {runs})", plot.title, k + 1),
                kind: plot.kind,
                freq: plot.freq[a..b].to_vec(),
                columns: plot
                    .columns
                    .iter()
                    .map(|c| Column {
                        values: match &c.values {
                            Values::Real(v) => Values::Real(v[a..b].to_vec()),
                            Values::Complex(v) => Values::Complex(v[a..b].to_vec()),
                        },
                        ..c.clone()
                    })
                    .collect(),
            }
        })
        .collect()
}

// ---------------------------------------------------------------- .prn files

/// `Re(X)`/`Im(X)`, `VR(X)`/`VI(X)`, `IR(X)`/`II(X)`: the name X (with V
/// or I) and whether it is the real part
fn complex_part(name: &str) -> Option<(String, bool)> {
    let upper = name.to_ascii_uppercase();
    let inner = |prefix: &str| {
        upper
            .strip_prefix(prefix)
            .filter(|r| r.starts_with('(') && r.ends_with(')'))
            .map(|_| name[prefix.len()..].to_string())
    };
    if let Some(x) = inner("RE") {
        return Some((x[1..x.len() - 1].to_string(), true));
    }
    if let Some(x) = inner("IM") {
        return Some((x[1..x.len() - 1].to_string(), false));
    }
    for (prefix, quantity, real) in [
        ("VR", "V", true),
        ("VI", "V", false),
        ("IR", "I", true),
        ("II", "I", false),
    ] {
        if let Some(x) = inner(prefix) {
            return Some((format!("{quantity}{x}"), real));
        }
    }
    None
}

fn prn_kind(name: &str) -> TableKind {
    let n = name.to_ascii_lowercase();
    if n.ends_with(".hb.fd.prn") {
        TableKind::Hb
    } else if n.ends_with(".noise.prn") {
        TableKind::Noise
    } else if n.ends_with(".fd.prn") {
        TableKind::Ac
    } else {
        TableKind::Other
    }
}

/// An Xyce `.prn` file with a `FREQ` column; `name` (the file name) tells
/// the analysis.  An Index that starts again (.STEP) starts a new plot.
pub fn parse_prn(text: &str, name: &str) -> Result<Vec<Plot>, String> {
    let kind = prn_kind(name);
    let mut lines = text.lines().filter(|l| !l.trim().is_empty());
    let header = lines.next().ok_or_else(|| format!("{name} is empty"))?;
    let comma = header.contains(',');
    let split = |l: &str| -> Vec<String> {
        if comma {
            l.split(',').map(|s| s.trim().to_string()).collect()
        } else {
            l.split_whitespace().map(str::to_string).collect()
        }
    };
    let names = split(header);
    let freq_col = names
        .iter()
        .position(|n| n.eq_ignore_ascii_case("FREQ"))
        .ok_or_else(|| format!("{name} has no FREQ column (not an analysis against frequency)"))?;
    let index_col = names.iter().position(|n| n.eq_ignore_ascii_case("Index"));

    let mut runs: Vec<Vec<Vec<f64>>> = vec![];
    let mut last_index = None;
    for line in lines {
        if line.starts_with("End of") {
            continue;
        }
        let fields = split(line);
        if fields.len() != names.len() {
            return Err(format!(
                "{name}: a row of {} values for {} columns",
                fields.len(),
                names.len()
            ));
        }
        let values = fields
            .iter()
            .map(|f| {
                f.parse::<f64>()
                    .map_err(|_| format!("{name}: a value {f:?}"))
            })
            .collect::<Result<Vec<f64>, String>>()?;
        let index = index_col.map(|i| values[i]);
        let new_run = match (index, last_index) {
            (Some(i), Some(l)) => i <= l,
            _ => runs.is_empty(),
        };
        if new_run || runs.is_empty() {
            runs.push(vec![]);
        }
        last_index = index;
        runs.last_mut().unwrap().push(values);
    }

    // the columns: pairs of parts joined, the others as they are
    enum Col {
        Real(usize, String),
        Complex(usize, usize, String),
    }
    let mut cols: Vec<Col> = vec![];
    let mut used = vec![false; names.len()];
    for (i, n) in names.iter().enumerate() {
        if used[i] || Some(i) == index_col || i == freq_col {
            continue;
        }
        if let Some((x, true)) = complex_part(n)
            && let Some(j) = names
                .iter()
                .enumerate()
                .position(|(j, m)| !used[j] && complex_part(m) == Some((x.clone(), false)))
        {
            used[i] = true;
            used[j] = true;
            cols.push(Col::Complex(i, j, x));
            continue;
        }
        used[i] = true;
        cols.push(Col::Real(i, n.clone()));
    }

    let title = match kind {
        TableKind::Hb => "Harmonic Balance (Xyce)",
        TableKind::Noise => "Noise Analysis (Xyce)",
        TableKind::Ac => "AC Analysis (Xyce)",
        TableKind::Other | TableKind::Fft => "Xyce .prn",
    };
    let nruns = runs.len();
    let plots = runs
        .into_iter()
        .enumerate()
        .map(|(k, rows)| {
            let freq: Vec<f64> = rows.iter().map(|r| r[freq_col]).collect();
            let columns = cols
                .iter()
                .map(|c| match c {
                    Col::Real(i, n) => Column {
                        name: n.clone(),
                        unit: None,
                        power_like: power_like(kind, n),
                        values: Values::Real(rows.iter().map(|r| r[*i]).collect()),
                    },
                    Col::Complex(i, j, n) => Column {
                        name: n.clone(),
                        unit: None,
                        power_like: false,
                        values: Values::Complex(rows.iter().map(|r| [r[*i], r[*j]]).collect()),
                    },
                })
                .collect();
            let plot = Plot {
                title: if nruns > 1 {
                    format!("{title} ({} of {nruns})", k + 1)
                } else {
                    title.to_string()
                },
                kind,
                freq,
                columns,
            };
            if kind == TableKind::Hb {
                one_sided(plot)
            } else {
                plot
            }
        })
        .collect();
    Ok(plots)
}

/// A two-sided spectrum (negative frequencies too, X(-f) = X(f)* for a real
/// signal) as one-sided peak amplitudes: 2 X(f) at f > 0, X(0) at 0
fn one_sided(plot: Plot) -> Plot {
    if !plot.freq.iter().any(|&f| f < 0.0) {
        return plot;
    }
    let keep: Vec<usize> = (0..plot.freq.len())
        .filter(|&i| plot.freq[i] >= 0.0)
        .collect();
    let factor = |i: usize| if plot.freq[i] > 0.0 { 2.0 } else { 1.0 };
    Plot {
        freq: keep.iter().map(|&i| plot.freq[i]).collect(),
        columns: plot
            .columns
            .iter()
            .map(|c| Column {
                values: match &c.values {
                    Values::Real(v) => {
                        Values::Real(keep.iter().map(|&i| v[i] * factor(i)).collect())
                    }
                    Values::Complex(v) => Values::Complex(
                        keep.iter()
                            .map(|&i| [v[i][0] * factor(i), v[i][1] * factor(i)])
                            .collect(),
                    ),
                },
                ..c.clone()
            })
            .collect(),
        ..plot
    }
}

/// The phases of a sweep unwrapped: no jump of more than 180° from one
/// point to the next
#[must_use]
pub fn unwrap_deg(phases: &[f64]) -> Vec<f64> {
    let mut out = Vec::with_capacity(phases.len());
    let mut offset = 0.0;
    for (i, &p) in phases.iter().enumerate() {
        if i > 0 {
            let prev = phases[i - 1];
            let d = p - prev;
            if d > 180.0 {
                offset -= 360.0;
            } else if d < -180.0 {
                offset += 360.0;
            }
        }
        out.push(p + offset);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn raw_binary(
        plotname: &str,
        complex: bool,
        names: &[&str],
        rows: &[Vec<[f64; 2]>],
    ) -> Vec<u8> {
        let mut s = format!(
            "Title: t\nDate: d\nPlotname: {plotname}\nFlags: {}\nNo. Variables: {}\nNo. Points: {}              \nVariables:\n",
            if complex { "complex" } else { "real" },
            names.len(),
            rows.len()
        );
        for (i, n) in names.iter().enumerate() {
            let _ = writeln!(s, "\t{i}\t{n}\tnotype");
        }
        s.push_str("Binary:\n");
        let mut b = s.into_bytes();
        for r in rows {
            for v in r {
                b.extend_from_slice(&v[0].to_le_bytes());
                if complex {
                    b.extend_from_slice(&v[1].to_le_bytes());
                }
            }
        }
        b
    }

    #[test]
    fn a_binary_complex_raw_file() {
        let b = raw_binary(
            "AC Analysis",
            true,
            &["frequency", "out"],
            &[vec![[1e3, 0.0], [1.0, 0.0]], vec![[1e4, 0.0], [0.0, -0.5]]],
        );
        let t = Table::parse(&b, "x.raw").unwrap();
        assert_eq!(t.plots.len(), 1);
        let p = &t.plots[0];
        assert_eq!(p.kind, TableKind::Ac);
        assert_eq!(p.freq, vec![1e3, 1e4]);
        let c = p.column("out").unwrap();
        assert_eq!(c.power(0), 1.0);
        assert_eq!(c.power(1), 0.25);
        assert_eq!(c.phase_deg(1), Some(-90.0));
        assert!(!c.power_like);
    }

    #[test]
    fn two_plots_and_a_transient_skipped() {
        let mut b = raw_binary(
            "Transient Analysis",
            false,
            &["time", "v"],
            &[vec![[0.0, 0.0], [1.0, 0.0]]],
        );
        b.extend(raw_binary(
            "Noise Analysis",
            false,
            &["frequency", "onoise"],
            &[
                vec![[1.0, 0.0], [4e-18, 0.0]],
                vec![[2.0, 0.0], [2e-18, 0.0]],
            ],
        ));
        b.extend(raw_binary(
            "Harmonic Balance Analysis",
            true,
            &["frequency", "out"],
            &[vec![[0.0, 0.0], [0.1, 0.0]], vec![[1e6, 0.0], [0.0, 1.0]]],
        ));
        let t = Table::parse(&b, "x.raw").unwrap();
        assert_eq!(t.plots.len(), 2);
        assert_eq!(t.plots[0].kind, TableKind::Noise);
        let n = &t.plots[0].columns[0];
        assert!(n.power_like);
        assert_eq!(n.power(0), 4e-18);
        assert_eq!(t.plots[1].kind, TableKind::Hb);
        assert_eq!(t.plots[1].column("out").unwrap().power(1), 1.0);
    }

    #[test]
    fn no_point_count_reads_what_is_there() {
        let mut b = raw_binary(
            "AC Analysis",
            true,
            &["frequency", "out"],
            &[vec![[1.0, 0.0], [1.0, 0.0]], vec![[2.0, 0.0], [1.0, 0.0]]],
        );
        let s = String::from_utf8_lossy(&b).replace("No. Points: 2", "No. Points:  ");
        let at = s.find("Binary:\n").unwrap() + 8;
        let mut fixed = s.as_bytes()[..at].to_vec();
        fixed.extend_from_slice(&b.split_off(b.len() - 2 * 2 * 16));
        let t = Table::parse(&fixed, "x.raw").unwrap();
        assert_eq!(t.plots[0].freq, vec![1.0, 2.0]);
    }

    #[test]
    fn an_ascii_raw_file() {
        let s = "Title: t\nPlotname: AC Analysis\nFlags: complex\nNo. Variables: 2\nNo. Points: 2\nVariables:\n\t0\tfrequency\tfrequency\n\t1\tv(out)\tvoltage\nValues:\n 0\t1.0e3,0.0\n\t1.0,0.0\n 1\t1.0e4,0.0\n\t0.0,2.0\n";
        let t = Table::parse(s.as_bytes(), "x.raw").unwrap();
        let p = &t.plots[0];
        assert_eq!(p.freq, vec![1e3, 1e4]);
        let c = p.column("v(out)").unwrap();
        assert_eq!(c.unit.as_deref(), Some("voltage"));
        assert_eq!(c.power(1), 4.0);
    }

    #[test]
    fn a_sweep_of_sweeps_is_split() {
        let b = raw_binary(
            "AC Analysis",
            false,
            &["frequency", "g"],
            &[
                vec![[1.0, 0.0], [1.0, 0.0]],
                vec![[2.0, 0.0], [2.0, 0.0]],
                vec![[1.0, 0.0], [3.0, 0.0]],
                vec![[2.0, 0.0], [4.0, 0.0]],
            ],
        );
        let t = Table::parse(&b, "x.raw").unwrap();
        assert_eq!(t.plots.len(), 2);
        assert_eq!(t.plots[1].title, "AC Analysis (2 of 2)");
        assert_eq!(t.plots[1].columns[0].values, Values::Real(vec![3.0, 4.0]));
    }

    #[test]
    fn a_time_axis_is_not_a_table() {
        let b = raw_binary(
            "Transient Analysis",
            false,
            &["time", "v"],
            &[vec![[0.0, 0.0], [1.0, 0.0]]],
        );
        assert!(Table::parse(&b, "x.raw").is_err());
    }

    #[test]
    fn xyce_hb_is_folded_to_one_side() {
        let prn = "Index       FREQ           Re(V(OUT))        Im(V(OUT))         Re(V(IN))         Im(V(IN))\n\
                   0       -1.00000000e+06    0.0   0.25    0.5  0.0\n\
                   1        0.00000000e+00    0.1   0.0     0.0  0.0\n\
                   2        1.00000000e+06    0.0  -0.25    0.5  0.0\n\
                   End of Xyce(TM) Simulation\n";
        let t = Table::parse(prn.as_bytes(), "clip.cir.HB.FD.prn").unwrap();
        let p = &t.plots[0];
        assert_eq!(p.kind, TableKind::Hb);
        assert_eq!(p.freq, vec![0.0, 1e6]);
        let names: Vec<&str> = p.columns.iter().map(|c| c.name.as_str()).collect();
        assert_eq!(names, ["V(OUT)", "V(IN)"]);
        // a 1 V sine: 0.5 either side, 1 V one-sided
        assert_eq!(p.column("V(IN)").unwrap().power(1), 1.0);
        assert_eq!(
            p.column("V(OUT)").unwrap().values,
            Values::Complex(vec![[0.1, 0.0], [0.0, -0.5]])
        );
    }

    #[test]
    fn xyce_noise_and_ac() {
        let prn = "Index       FREQ             ONOISE            INOISE            DNO(R1)\n\
                   0        1.00000000e+03    1.65751006e-17    1.65757549e-17    1.65751006e-17\n\
                   End of Xyce(TM) Simulation\n";
        let t = Table::parse(prn.as_bytes(), "rc.cir.NOISE.prn").unwrap();
        let p = &t.plots[0];
        assert_eq!(p.kind, TableKind::Noise);
        assert!(p.columns.iter().all(|c| c.power_like));
        assert_eq!(p.column("ONOISE").unwrap().power(0), 1.65751006e-17);

        let csv =
            "Index,FREQ,VR(OUT),VI(OUT),VM(OUT)\n0,1.0e3,0.6,-0.8,1.0\n1,1.0e4,0.0,-0.1,0.1\n";
        let t = Table::parse(csv.as_bytes(), "rc.cir.FD.prn").unwrap();
        let p = &t.plots[0];
        assert_eq!(p.kind, TableKind::Ac);
        let names: Vec<&str> = p.columns.iter().map(|c| c.name.as_str()).collect();
        assert_eq!(names, ["V(OUT)", "VM(OUT)"]);
        assert!((p.column("V(OUT)").unwrap().power(0) - 1.0).abs() < 1e-12);
        assert!(!p.column("VM(OUT)").unwrap().power_like);
    }

    #[test]
    fn steps_in_a_prn_file_are_plots() {
        let prn = "Index FREQ ONOISE\n0 1 1\n1 2 2\n0 1 3\n1 2 4\n";
        let t = Table::parse(prn.as_bytes(), "a.NOISE.prn").unwrap();
        assert_eq!(t.plots.len(), 2);
        assert_eq!(t.plots[1].columns[0].values, Values::Real(vec![3.0, 4.0]));
    }

    #[test]
    fn a_time_domain_prn_is_refused() {
        let prn = "Index TIME V(OUT)\n0 0 1\n";
        assert!(Table::parse(prn.as_bytes(), "a.HB.TD.prn").is_err());
    }

    #[test]
    fn a_sideband_column_by_index() {
        let b = raw_binary(
            "HBAC Small Signal Analysis",
            true,
            &["frequency", "outp;-1", "outp;1"],
            &[vec![[1.0, 0.0], [1.0, 0.0], [2.0, 0.0]]],
        );
        let t = Table::parse(&b, "x.raw").unwrap();
        let p = &t.plots[0];
        assert_eq!(p.column_named("outp[1]").as_deref(), Some("outp;1"));
        assert_eq!(p.column_named("outp[-1]").as_deref(), Some("outp;-1"));
        assert_eq!(p.column_named("outp;1").as_deref(), Some("outp;1"));
        assert_eq!(p.column_named("outp[2]"), None);
    }

    #[test]
    fn phases_unwrap() {
        assert_eq!(
            unwrap_deg(&[170.0, -170.0, -10.0]),
            vec![170.0, 190.0, 350.0]
        );
        assert_eq!(unwrap_deg(&[-170.0, 170.0]), vec![-170.0, -190.0]);
    }

    fn example(path: &str) -> Table {
        let path = format!("{}/../examples/spice/{path}", env!("CARGO_MANIFEST_DIR"));
        let bytes = std::fs::read(&path).unwrap();
        Table::parse(&bytes, &path).unwrap()
    }

    fn at(p: &Plot, f: f64) -> usize {
        p.freq
            .iter()
            .position(|&x| (x - f).abs() <= f * 1e-9)
            .unwrap()
    }

    // The examples: the same RC low-pass (1 kΩ, 1 nF) and diode clipper
    // (1 V at 1 MHz through 1 kΩ) in Xyce and VACASK agree
    #[test]
    fn xyce_and_vacask_agree() {
        // AC: 1 at 1 kHz, -3 dB at 1/(2π RC) = 159 kHz (between points:
        // 3.6 dB down at 200 kHz -- |H|² = 1/(1 + (f/fc)²))
        let x = example("xyce/rc_ac.raw");
        let v = example("vacask/ac1.raw");
        let fx = &x.plots[0];
        let fv = &v.plots[0];
        assert_eq!(fx.kind, TableKind::Ac);
        assert_eq!(fv.kind, TableKind::Ac);
        let fc = 1.0 / (2.0 * std::f64::consts::PI * 1e3 * 1e-9);
        for f in [1e3, 1e4, 1e5, 1e6, 1e7] {
            let want = 1.0 / (1.0 + (f / fc).powi(2));
            let px = fx.column("OUT").unwrap().power(at(fx, f));
            let pv = fv.column("out").unwrap().power(at(fv, f));
            assert!(
                (px - want).abs() < 1e-6 * want.max(1e-3),
                "{f}: {px} {want}"
            );
            assert!(
                (pv - want).abs() < 1e-6 * want.max(1e-3),
                "{f}: {pv} {want}"
            );
        }
        let prn = example("xyce/rc_ac.cir.FD.prn");
        let pp = &prn.plots[0];
        let vout = pp.column("V(OUT)").unwrap();
        assert!(
            (vout.power(at(pp, 1e6)) - fx.column("OUT").unwrap().power(at(fx, 1e6))).abs() < 1e-9
        );

        // noise: 4kTR of the 1 kΩ at low frequencies, V²/Hz
        let x = example("xyce/rc_noise.cir.NOISE.prn");
        let v = example("vacask/noise1.raw");
        let nx = x.plots[0].column("ONOISE").unwrap().power(0);
        let nv = v.plots[0].column("onoise").unwrap().power(0);
        assert!((nx - 1.6575e-17).abs() < 1e-20, "{nx}");
        assert!((nv - nx).abs() < 1e-3 * nx, "{nv} {nx}");

        // HB: the source at 1 MHz is 1 V peak in both (Xyce's two sides
        // folded); the clipped output has nearly the same fundamental (0.812
        // V against 0.815 V: Xyce's level-1 diode is not VACASK's diode.osdi)
        let x = example("xyce/diode_hb.cir.HB.FD.prn");
        let v = example("vacask/hb1.raw");
        let hx = &x.plots[0];
        let hv = &v.plots[0];
        assert_eq!(hx.kind, TableKind::Hb);
        assert_eq!(hv.kind, TableKind::Hb);
        assert!((hx.column("V(IN)").unwrap().power(at(hx, 1e6)) - 1.0).abs() < 1e-9);
        assert!((hv.column("cin").unwrap().power(at(hv, 1e6)) - 1.0).abs() < 1e-9);
        let ox = hx.column("V(OUT)").unwrap().power(at(hx, 1e6)).sqrt();
        let ov = hv.column("cout").unwrap().power(at(hv, 1e6)).sqrt();
        assert!((ox - ov).abs() < 1e-2 * ov, "{ox} {ov}");
    }
}
