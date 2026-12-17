// SPDX-License-Identifier: GPL-3.0-or-later
// SPDX-FileCopyrightText: 2026 D. Kevin Cameron
//
// Two runs as one waveform, to look at them side by side: run A as it is,
// run B under a scope of its own, one time table for both.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use wellen::{Hierarchy, LoadOptions, Signal, SignalRef, TimeTable, Timescale};

use crate::{Error, Result, Snapshot, Store, Time, parse_header, read_header, timescale_of};

/// The hierarchies of two stores as one (from [`Pair::header`]): A's as it
/// is, B's under the scope [`PairSides::scope`]
pub struct PairHeader {
    pub hierarchy: Hierarchy,
    /// What [`Pair::open`] opens the stores with
    pub sides: PairSides,
}

/// The two stores of a [`PairHeader`], and their own hierarchies
pub struct PairSides {
    scope: String,
    a: PathBuf,
    b: PathBuf,
    a_hierarchy: Hierarchy,
    b_hierarchy: Hierarchy,
}

impl PairSides {
    /// The top scope B's scopes are under ("B", or "B_", ... when A has a
    /// top scope of that name)
    pub fn scope(&self) -> &str {
        &self.scope
    }
}

/// Two stores, each as far as it had got, shown as one waveform: the
/// hierarchy of [`Pair::header`], one time table with the steps of both
/// (in the finer of their view units), and their signals on it.
///
/// Signals are those of each store, moved onto the common table: a
/// signal of A has no change at a step of B's only, and holds there what
/// it had (a level, or the line of a level and slope).  Stores with
/// records r1 (no view unit) cannot be paired.
pub struct Pair {
    a: Snapshot,
    b: Snapshot,
    hierarchy: Arc<Hierarchy>,
    scope: String,
    /// For every signal of the pair's hierarchy: the store (true: B) and
    /// its signal there
    side: Vec<Option<(bool, SignalRef)>>,
    exp: i32,
    table: TimeTable,
    map_a: Vec<u32>,
    map_b: Vec<u32>,
    mul_a: u64,
    mul_b: u64,
}

impl std::fmt::Debug for Pair {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Pair")
            .field("a", &self.a.path())
            .field("b", &self.b.path())
            .field("scope", &self.scope)
            .field("exp", &self.exp)
            .field("steps", &self.table.len())
            .finish()
    }
}

/// The `$var` id codes of a VCD header
fn var_ids(text: &str) -> HashSet<&str> {
    let mut ids = HashSet::new();
    let mut toks = text.split_ascii_whitespace();
    while let Some(t) = toks.next() {
        if t == "$var" {
            let _tpe = toks.next();
            let _size = toks.next();
            if let Some(id) = toks.next() {
                ids.insert(id);
            }
        }
    }
    ids
}

/// An id code that is not in `taken`, from a counter (printable ASCII but
/// space, as VCD ids are)
fn fresh_id(n: &mut u64, taken: &HashSet<&str>) -> String {
    loop {
        let mut v = *n;
        *n += 1;
        let mut id = String::new();
        loop {
            id.push(char::from(b'!' + (v % 94) as u8));
            v /= 94;
            if v == 0 {
                break;
            }
        }
        if !taken.contains(id.as_str()) {
            return id;
        }
    }
}

/// A's header with B's scopes added under `scope`, B's ids renumbered so
/// that none is one of A's
fn union_header(a: &str, b: &str, scope: &str) -> Result<String> {
    let bad = |which: &str| Error(format!("pair: {which}'s header has no $enddefinitions"));
    let a_end = a.find("$enddefinitions").ok_or_else(|| bad("A"))?;
    let b_end = b.find("$enddefinitions").ok_or_else(|| bad("B"))?;
    let b_start = b[..b_end].find("$scope").unwrap_or(b_end);
    let taken = var_ids(a);
    let mut renamed: HashMap<&str, String> = HashMap::new();
    let mut n = 0u64;
    let mut out = String::with_capacity(a.len() + b.len() + 64);
    out.push_str(&a[..a_end]);
    out.push_str(&format!("$scope module {scope} $end\n"));
    let mut toks = b[b_start..b_end].split_ascii_whitespace().peekable();
    while let Some(t) = toks.next() {
        out.push_str(t);
        if t == "$var" {
            for _ in 0..2 {
                if let Some(x) = toks.next() {
                    out.push(' ');
                    out.push_str(x);
                }
            }
            if let Some(id) = toks.next() {
                let new = renamed
                    .entry(id)
                    .or_insert_with(|| fresh_id(&mut n, &taken));
                out.push(' ');
                out.push_str(new);
            }
        }
        out.push(if t == "$end" { '\n' } else { ' ' });
    }
    out.push_str("$upscope $end\n$enddefinitions $end\n");
    Ok(out)
}

/// Every variable of a hierarchy by its full name, with its signal
fn signals_by_name(h: &Hierarchy) -> HashMap<String, SignalRef> {
    h.all_vars()
        .map(|v| (h[v].full_name(h), h[v].signal_ref()))
        .collect()
}

/// `10^n`, if it fits
fn pow10(n: i32) -> Option<u64> {
    10u64.checked_pow(u32::try_from(n).ok()?)
}

impl Pair {
    /// The hierarchy of stores `a` and `b` together
    pub fn header(
        a: impl AsRef<Path>,
        b: impl AsRef<Path>,
        options: &LoadOptions,
    ) -> Result<PairHeader> {
        let (a, b) = (a.as_ref(), b.as_ref());
        let (ta, _) = Store::open(a)?.vcd_header()?;
        let (tb, _) = Store::open(b)?.vcd_header()?;
        let (ta, tb) = (String::from_utf8_lossy(&ta), String::from_utf8_lossy(&tb));
        let a_hierarchy = read_header(a, options)?.hierarchy;
        let b_hierarchy = read_header(b, options)?.hierarchy;
        let tops: HashSet<String> = a_hierarchy
            .scopes()
            .map(|s| a_hierarchy[s].name(&a_hierarchy).to_string())
            .collect();
        let mut scope = "B".to_string();
        while tops.contains(&scope) {
            scope.push('_');
        }
        let hierarchy = parse_header(union_header(&ta, &tb, &scope)?.into_bytes(), options)?;
        Ok(PairHeader {
            hierarchy,
            sides: PairSides {
                scope,
                a: a.to_path_buf(),
                b: b.to_path_buf(),
                a_hierarchy,
                b_hierarchy,
            },
        })
    }

    /// Opens both stores of a [`PairHeader`]: its sides, with its
    /// hierarchy as the viewer holds it
    pub fn open(sides: PairSides, hierarchy: Arc<Hierarchy>) -> Result<Pair> {
        let PairSides {
            scope,
            a,
            b,
            a_hierarchy,
            b_hierarchy,
        } = sides;
        let by_a = signals_by_name(&a_hierarchy);
        let by_b = signals_by_name(&b_hierarchy);
        let sa = Snapshot::open(&a, Arc::new(a_hierarchy))?;
        let sb = Snapshot::open(&b, Arc::new(b_hierarchy))?;
        let (Some(ea), Some(eb)) = (sa.view_exp(), sb.view_exp()) else {
            return Err(Error(format!(
                "pair: {} has records r1 (an old store): it cannot be shown with another",
                if sa.view_exp().is_none() { &a } else { &b }.display()
            )));
        };
        // The finer unit; both tables in it
        let exp = ea.min(eb);
        let too_long = || Error("pair: the runs do not fit one time table".into());
        let (mul_a, mul_b) = (
            pow10(ea - exp).ok_or_else(too_long)?,
            pow10(eb - exp).ok_or_else(too_long)?,
        );
        let scale = |t: TimeTable, mul: u64| -> Result<TimeTable> {
            t.into_iter()
                .map(|x| x.checked_mul(mul).ok_or_else(too_long))
                .collect()
        };
        let (ta, tb) = (
            scale(sa.time_table(), mul_a)?,
            scale(sb.time_table(), mul_b)?,
        );
        let mut table = Vec::with_capacity(ta.len() + tb.len());
        let (mut map_a, mut map_b) = (Vec::with_capacity(ta.len()), Vec::with_capacity(tb.len()));
        let (mut i, mut j) = (0, 0);
        while i < ta.len() || j < tb.len() {
            let t = match (ta.get(i), tb.get(j)) {
                (Some(x), Some(y)) => *x.min(y),
                (Some(x), None) => *x,
                (None, Some(y)) => *y,
                (None, None) => unreachable!(),
            };
            let at = u32::try_from(table.len()).map_err(|_| too_long())?;
            if ta.get(i) == Some(&t) {
                map_a.push(at);
                i += 1;
            }
            if tb.get(j) == Some(&t) {
                map_b.push(at);
                j += 1;
            }
            table.push(t);
        }
        // Each variable of the pair: in B if under B's scope
        let prefix = format!("{scope}.");
        let mut side: Vec<Option<(bool, SignalRef)>> = Vec::new();
        for v in hierarchy.all_vars() {
            let var = &hierarchy[v];
            let name = var.full_name(&hierarchy);
            let found = match name.strip_prefix(&prefix) {
                Some(rest) => by_b.get(rest).map(|s| (true, *s)),
                None => by_a.get(&name).map(|s| (false, *s)),
            };
            let k = var.signal_ref().index();
            if side.len() <= k {
                side.resize(k + 1, None);
            }
            if found.is_some() {
                side[k] = found;
            }
        }
        Ok(Pair {
            a: sa,
            b: sb,
            hierarchy,
            scope,
            side,
            exp,
            table,
            map_a,
            map_b,
            mul_a,
            mul_b,
        })
    }

    pub fn hierarchy(&self) -> &Arc<Hierarchy> {
        &self.hierarchy
    }

    /// The top scope B's scopes are under
    pub fn scope(&self) -> &str {
        &self.scope
    }

    pub fn path_a(&self) -> &Path {
        self.a.path()
    }

    pub fn path_b(&self) -> &Path {
        self.b.path()
    }

    /// The exponent of the unit of the time table, `10^exp` s
    pub fn view_exp(&self) -> i32 {
        self.exp
    }

    pub fn view_timescale(&self) -> Timescale {
        timescale_of(self.exp)
    }

    /// Whether every step of both is a whole tick (see
    /// [`Snapshot::view_exact`])
    pub fn view_exact(&self) -> bool {
        self.a.view_exact() && self.b.view_exact()
    }

    /// The steps of both runs, in view ticks
    pub fn time_table(&self) -> TimeTable {
        self.table.clone()
    }

    /// `t` in view ticks, rounded down; `u64::MAX` if it does not fit
    pub fn to_view(&self, t: Time) -> u64 {
        t.in_exp(self.exp)
            .and_then(|(c, _)| u64::try_from(c).ok())
            .unwrap_or(u64::MAX)
    }

    /// The store of a signal of the pair (true: B) and its signal there
    pub fn side_of(&self, id: SignalRef) -> Option<(bool, SignalRef)> {
        self.side.get(id.index()).copied().flatten()
    }

    /// The physical unit of a real signal, if its store has one
    pub fn unit_of_signal(&self, id: SignalRef) -> Option<String> {
        let (in_b, s) = self.side_of(id)?;
        if in_b { &self.b } else { &self.a }.unit_of_signal(s)
    }

    /// The signals `ids` of the pair's hierarchy, over its time table
    pub fn load_signals(&self, ids: &[SignalRef]) -> Result<Vec<Signal>> {
        let mut want: [Vec<SignalRef>; 2] = [Vec::new(), Vec::new()];
        for id in ids {
            if let Some((in_b, s)) = self.side_of(*id) {
                let w = &mut want[usize::from(in_b)];
                if !w.contains(&s) {
                    w.push(s);
                }
            }
        }
        let mut loaded: [HashMap<SignalRef, Signal>; 2] = [HashMap::new(), HashMap::new()];
        for (k, snap) in [&self.a, &self.b].into_iter().enumerate() {
            let (map, mul) = if k == 0 {
                (&self.map_a, self.mul_a)
            } else {
                (&self.map_b, self.mul_b)
            };
            for mut s in snap.load_signals(&want[k])? {
                s.remap_time(map, mul);
                loaded[k].insert(s.signal_ref(), s);
            }
        }
        Ok(ids
            .iter()
            .filter_map(|id| {
                let (in_b, s) = self.side_of(*id)?;
                let mut sig = loaded[usize::from(in_b)].get(&s)?.clone();
                sig.set_signal_ref(*id);
                Some(sig)
            })
            .collect())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn b_ids_are_renamed_apart_from_a() {
        let a = "$timescale 1ps $end\n$scope module top $end\n$var wire 1 ! x $end\n\
                 $var real 64 \" y $end\n$upscope $end\n$enddefinitions $end\n";
        let b = "$timescale 1ns $end\n$scope module top $end\n$var wire 1 ! x $end\n\
                 $var wire 1 ! x_alias $end\n$scope module sub $end\n$var real 64 # z $end\n\
                 $upscope $end\n$upscope $end\n$enddefinitions $end\n";
        let u = union_header(a, b, "B").unwrap();
        assert!(u.starts_with("$timescale 1ps $end"), "{u}");
        // B's ! is renamed (A has it), its alias keeps the same new id, # is
        // renamed only if A had it (it did not, but fresh ids do not reuse A's)
        let ids: Vec<&str> = u
            .lines()
            .filter(|l| l.starts_with("$var"))
            .map(|l| l.split_whitespace().nth(3).unwrap())
            .collect();
        assert_eq!(ids[..2], ["!", "\""]);
        assert!(!["!", "\""].contains(&ids[2]), "{u}");
        assert_eq!(ids[2], ids[3], "{u}");
        assert!(u.contains("$scope module B $end"), "{u}");
        assert!(u.ends_with("$upscope $end\n$upscope $end\n$upscope $end\n$enddefinitions $end\n"));
    }
}
