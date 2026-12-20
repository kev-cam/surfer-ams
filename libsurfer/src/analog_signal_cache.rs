//! Analog signal cache with fast min/max queries using Blocked RMQ + Binary Search
//!
//! # Complexity
//!
//! - Construction: O(N + N/B · log(N/B))
//! - Time queries: O(log N) for binary search + O(1) for min/max
//!
//! - Memory: O(N + N/B · log(N/B)) where B is the block size
//!
//! Per-sample storage (N samples):
//! - `timestamps: Vec<u64>` = 8N bytes
//! - `values: Vec<f64>` = 8N bytes
//! - `slope: Vec<f64>` = 8N bytes, only for a signal with level + slope events
//!
//! Sparse table storage (B = 64 default block size):
//! - `MinMax` struct = 24 bytes (8 + 8 + 2 + padding)
//! - `num_blocks` = ⌈N/B⌉
//! - `num_levels` = 1 + ⌊`log₂(num_blocks)`⌋
//! - Sparse table = `num_blocks` × `num_levels` × 24 bytes
//!
//! Total ≈ 16N + (N/64) × (1 + log₂(N/64)) × 24 bytes
//!
//! # Examples
//!   1M Samples ~ 21.3 MB
//!   100M Samples ~ 2.39 GB
//!
//! # Level + slope events
//!
//! A real signal can be made of events that are not levels but lines: from
//! the event on the value is `level + slope * (seconds since the event)`.
//! The cache of such a signal (see [`AnalogSignalCache::has_slopes`]) keeps
//! the slope of every sample, and everything it answers is about the lines:
//! a sample is a *piece* that runs to the next event, where it has reached
//! its *left limit*; the minimum and maximum of a time range are those of
//! every value the signal takes in it.  The cache of any other signal is
//! what it always was.
//!
//! The arithmetic here is the fast form used for drawing
//! (`value + slope * (ticks * seconds per tick)`); the value shown at the
//! cursor is computed exactly elsewhere (`wellen::analog`).

use crate::translation::DynTranslator;
use crate::wave_container::{AnalogCacheKey, AnalogEvent, SignalAccessor, VariableMeta};
use std::sync::OnceLock;

pub use surfer_translation_types::{
    NAN_HIGHIMP, NAN_UNDEF, NAN_UNRECORDED, is_nan_highimp, is_nan_unrecorded,
};

#[derive(Clone, Copy, PartialEq)]
struct MinMax {
    min: f64,
    max: f64,
    has_non_finite: bool,
    /// One of the non-finite values is a value: a NaN or an infinity the
    /// signal had (or an undefined or high-impedance one), not the mark of a
    /// span that was not recorded ([`NAN_UNRECORDED`]), which is no value
    has_invalid: bool,
}

impl MinMax {
    fn new(value: f64) -> Self {
        if value.is_finite() {
            Self {
                min: value,
                max: value,
                has_non_finite: false,
                has_invalid: false,
            }
        } else {
            // Use identity values for min/max operations:
            // INFINITY.min(x) == x for any finite x
            // NEG_INFINITY.max(x) == x for any finite x
            Self {
                min: f64::INFINITY,
                max: f64::NEG_INFINITY,
                has_non_finite: true,
                has_invalid: !is_nan_unrecorded(value),
            }
        }
    }

    fn combine(&self, other: &Self) -> Self {
        Self {
            min: self.min.min(other.min),
            max: self.max.max(other.max),
            has_non_finite: self.has_non_finite || other.has_non_finite,
            has_invalid: self.has_invalid || other.has_invalid,
        }
    }

    fn from_slice(values: &[f64]) -> Self {
        values
            .iter()
            .fold(Self::new(values[0]), |acc, &v| acc.combine(&Self::new(v)))
    }
}

pub struct CacheQueryResult {
    pub current: Option<(u64, f64)>,
    pub next: Option<u64>,
}

/// One sample of a cache as the line it is: from `t0`, where the value is
/// `v0`, with `slope` per second (0.0: a level) until the next event at `t1`.
/// [`AnalogSignalCache::value_in`] and [`AnalogSignalCache::end_of`] evaluate it.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Piece {
    pub t0: u64,
    pub v0: f64,
    pub slope: f64,
    /// The next event; `None`: the last piece, which runs on to wherever the
    /// time range ends (the cache does not know where that is)
    pub t1: Option<u64>,
}

/// The value at `t` of a line that has the value `v0` at `t0`.  The two cases
/// without arithmetic matter: `inf * 0` is NaN, and a level is its own bits.
#[inline]
fn line_value(v0: f64, slope: f64, t0: u64, t: u64, tick_seconds: f64) -> f64 {
    if slope == 0.0 || t <= t0 {
        v0
    } else {
        v0 + slope * ((t - t0) as f64 * tick_seconds)
    }
}

struct SignalRMQ {
    timestamps: Vec<u64>,
    /// The value at each sample's own time
    values: Vec<f64>,
    /// The slope of each sample, per second (0.0: a level).  Empty for a
    /// signal without level + slope events: that is what tells the two kinds
    /// of cache apart.
    slope: Vec<f64>,
    /// What one tick of `timestamps` is in seconds (used with `slope` only)
    tick_seconds: f64,
    block_size: usize,
    /// `sparse_table`\[level\]\[`block_idx`\] contains min/max for 2^level blocks starting at `block_idx`
    /// Level 0 contains individual block summaries.
    sparse_table: Vec<Vec<MinMax>>,
}

impl SignalRMQ {
    /// A signal of samples that hold until the next one.  Of several samples
    /// at one time the last is kept: it is the value from that time on.
    fn new(signal: impl IntoIterator<Item = (u64, f64)>, block_size: usize) -> Self {
        let mut timestamps = Vec::new();
        let mut values = Vec::new();
        for (time, value) in signal {
            if timestamps.last() == Some(&time) {
                *values.last_mut().unwrap() = value;
            } else {
                timestamps.push(time);
                values.push(value);
            }
        }
        Self::from_arrays(timestamps, values, Vec::new(), 0.0, block_size)
    }

    /// A signal of level and level + slope events, `tick_seconds` being what
    /// a tick of their times is worth.  The arrays are filled straight from
    /// the events.  Of several events at one time the last is kept.
    fn new_sloped(
        events: impl IntoIterator<Item = AnalogEvent>,
        tick_seconds: f64,
        block_size: usize,
    ) -> Self {
        let mut timestamps = Vec::new();
        let mut values = Vec::new();
        let mut slope = Vec::new();
        for event in events {
            // the value at the sample's own time: an event that began earlier
            // has run for `age` ticks by then
            let value = if event.slope == 0.0 || event.age == 0 {
                event.level
            } else {
                event.level + event.slope * (event.age as f64 * tick_seconds)
            };
            if timestamps.last() == Some(&event.time) {
                *values.last_mut().unwrap() = value;
                *slope.last_mut().unwrap() = event.slope;
            } else {
                timestamps.push(event.time);
                values.push(value);
                slope.push(event.slope);
            }
        }
        timestamps.shrink_to_fit();
        values.shrink_to_fit();
        slope.shrink_to_fit();
        Self::from_arrays(timestamps, values, slope, tick_seconds, block_size)
    }

    fn from_arrays(
        timestamps: Vec<u64>,
        values: Vec<f64>,
        slope: Vec<f64>,
        tick_seconds: f64,
        block_size: usize,
    ) -> Self {
        debug_assert!(
            timestamps.windows(2).all(|w| w[1] > w[0]),
            "Timestamps must be strictly increasing"
        );

        let mut rmq = Self {
            timestamps,
            values,
            slope,
            tick_seconds,
            block_size,
            sparse_table: Vec::new(),
        };

        let num_blocks = rmq.values.len().div_ceil(block_size);

        let block_summaries = (0..num_blocks)
            .map(|block_idx| {
                let start = block_idx * block_size;
                let end = (start + block_size).min(rmq.values.len());
                rmq.summary(start, end - 1)
            })
            .collect::<Vec<_>>();

        rmq.sparse_table = Self::build_sparse_table(&block_summaries);
        rmq
    }

    fn is_sloped(&self) -> bool {
        !self.slope.is_empty()
    }

    /// The value of sample `i` at time `t` (at or after the sample)
    fn value(&self, i: usize, t: u64) -> f64 {
        match self.slope.get(i) {
            Some(&slope) => line_value(
                self.values[i],
                slope,
                self.timestamps[i],
                t,
                self.tick_seconds,
            ),
            None => self.values[i],
        }
    }

    /// The left limit of sample `i` before the next event (`i` is not the last)
    fn end(&self, i: usize) -> f64 {
        self.value(i, self.timestamps[i + 1])
    }

    /// Min/max of the samples `l..=r`.  A sample of a signal with slopes is
    /// its whole piece: a line has its extremes at its ends, so that is the
    /// value at the sample and the left limit before the next one.  The last
    /// sample has no end here and counts as its own value alone.
    fn summary(&self, l: usize, r: usize) -> MinMax {
        if !self.is_sloped() {
            return MinMax::from_slice(&self.values[l..=r]);
        }
        let last = self.values.len() - 1;
        (l..=r).fold(MinMax::new(self.values[l]), |acc, i| {
            let acc = acc.combine(&MinMax::new(self.values[i]));
            if self.slope[i] != 0.0 && i < last {
                acc.combine(&MinMax::new(self.end(i)))
            } else {
                acc
            }
        })
    }

    /// Builds a sparse table for O(1) range min/max queries over blocks.
    ///
    /// `table[k][i]` stores min/max over up to 2^k consecutive blocks starting at block i.
    /// Any range query can be answered by combining at most two overlapping entries.
    fn build_sparse_table(block_summaries: &[MinMax]) -> Vec<Vec<MinMax>> {
        let num_blocks = block_summaries.len();
        if num_blocks == 0 {
            // (no samples: nothing is ever asked of the table)
            return vec![Vec::new()];
        }
        let num_levels = num_blocks.ilog2() as usize;

        // Level 0 contains individual block summaries
        let mut table = vec![block_summaries.to_vec()];

        for level in 0..num_levels {
            let prev = &table[level];
            let span = 1 << level; // Each entry covers 2^level blocks

            // Level (level+1) combines pairs of entries from current level
            let next_level = (0..num_blocks)
                .map(|i| {
                    let left = prev[i];
                    // If (i + span) is out of bounds, just use 'left' (self-combine/no-op).
                    prev.get(i + span).map_or(left, |right| left.combine(right))
                })
                .collect::<Vec<_>>();

            table.push(next_level);
        }

        table
    }

    /// Min/max of the samples whose time is in the range (a signal of held
    /// samples; `None`: no sample in it)
    fn query_time_range(&self, t_start: u64, t_end: u64) -> Option<MinMax> {
        if t_start > t_end {
            return None;
        }

        let l = self
            .timestamps
            .binary_search(&t_start)
            .unwrap_or_else(|x| x);
        let r = match self.timestamps.binary_search(&t_end) {
            Ok(idx) => idx,
            Err(idx) => {
                if idx == 0 {
                    return None;
                }
                idx - 1
            }
        };

        if l > r || l >= self.values.len() {
            return None;
        }

        Some(self.query_index_range(l, r))
    }

    /// Min/max of every value a signal with slopes takes in the range, the
    /// left limits before the events inside it included (`None`: the range
    /// ends before the first event).  With `a`, `b` the samples in force at
    /// the two ends, that is
    ///
    /// - the value of `a` where the range starts and that of `b` where it ends,
    /// - the left limit of `a` and the value `b` begins with, when they are
    ///   not the same sample,
    /// - the whole pieces strictly between the two, from the sparse table.
    fn query_time_range_sloped(&self, t_start: u64, t_end: u64) -> Option<MinMax> {
        if t_start > t_end {
            return None;
        }
        let b = self.index_at(t_end)?;
        let mut result = MinMax::new(self.value(b, t_end));
        let first_whole = match self.index_at(t_start) {
            Some(a) => {
                result = result.combine(&MinMax::new(self.value(a, t_start)));
                if a == b {
                    return Some(result);
                }
                result = result.combine(&MinMax::new(self.end(a)));
                a + 1
            }
            // the range starts before the first event
            None => 0,
        };
        result = result.combine(&MinMax::new(self.values[b]));
        if first_whole < b {
            result = result.combine(&self.query_index_range(first_whole, b - 1));
        }
        Some(result)
    }

    fn query_index_range(&self, l: usize, r: usize) -> MinMax {
        debug_assert!(l <= r && r < self.values.len(), "Invalid index range");

        let l_block = l / self.block_size;
        let r_block = r / self.block_size;

        if l_block == r_block {
            return self.summary(l, r);
        }

        // Left partial block: from l to end of l_block (or r if smaller)
        let l_block_end = (l_block + 1) * self.block_size - 1;
        let mut result = self.summary(l, l_block_end.min(r));

        // Right partial block: from start of r_block to r
        let r_block_start = r_block * self.block_size;
        if r_block > l_block {
            let partial = self.summary(r_block_start, r);
            result = result.combine(&partial);
        }

        // Full blocks in the middle
        let first_full_block = l_block + 1;
        let last_full_block = r_block - 1;

        if first_full_block <= last_full_block {
            let middle = self.query_blocks(first_full_block, last_full_block);
            result = result.combine(&middle);
        }

        result
    }

    fn query_blocks(&self, l_block: usize, r_block: usize) -> MinMax {
        debug_assert!(
            l_block <= r_block,
            "query_blocks called with l_block > r_block"
        );

        if l_block == r_block {
            return self.sparse_table[0][l_block];
        }

        let range_len = r_block - l_block + 1;
        let level = range_len.ilog2() as usize;
        let jump = 1 << level;

        let left = self.sparse_table[level][l_block];
        let right = self.sparse_table[level][r_block - jump + 1];

        left.combine(&right)
    }

    fn time_range(&self) -> Option<(u64, u64)> {
        if self.timestamps.is_empty() {
            None
        } else {
            Some((self.timestamps[0], *self.timestamps.last().unwrap()))
        }
    }

    /// The sample in force at `time`: the last one at or before it
    fn index_at(&self, time: u64) -> Option<usize> {
        match self.timestamps.binary_search(&time) {
            Ok(idx) => Some(idx),
            Err(0) => None,
            Err(idx) => Some(idx - 1),
        }
    }

    /// Query the signal value at a specific time.
    ///
    /// Returns the value at or before the query time, along with the next transition time.
    /// If the query time is before the first sample, `current` is `None` but `next` points
    /// to the first sample.
    fn query_at_time(&self, time: u64) -> CacheQueryResult {
        match self.timestamps.binary_search(&time) {
            Ok(idx) => CacheQueryResult {
                current: Some((self.timestamps[idx], self.values[idx])),
                next: self.timestamps.get(idx + 1).copied(),
            },
            Err(0) => CacheQueryResult {
                current: None, // Before first sample
                next: self.timestamps.first().copied(),
            },
            Err(idx) => CacheQueryResult {
                current: Some((self.timestamps[idx - 1], self.values[idx - 1])),
                next: self.timestamps.get(idx).copied(),
            },
        }
    }
}

/// Cache entry for a single analog signal.
pub struct AnalogSignalCache {
    rmq: SignalRMQ,
    /// Min and max over the samples; for a signal with slopes also over the
    /// left limits before each event, that is over everything from the first
    /// to the last event.  What the last piece does after its event is not in
    /// here: where it ends is not the cache's to know.
    pub global_min: f64,
    pub global_max: f64,
    /// The end of the time range when the cache was built (for cache
    /// invalidation on reload).  Builds start only when every signal asked
    /// for is loaded, so this is the end the signal was known to: a cache
    /// that is out of date is drawn no further (see `analog_renderer`).
    pub max_timestamp: u64,
}

impl AnalogSignalCache {
    /// `tick` is what one tick of the signal's times is, as (factor, exponent
    /// of 10 s).  It is needed for a signal with level + slope events only,
    /// whose slopes are per second: without it (a file that names no time
    /// unit) such a signal is cached by its levels alone.
    ///
    /// The numbers of a signal with slopes are read as stored; the translator
    /// is asked for those of every other signal.
    pub fn build(
        accessor: SignalAccessor,
        translator: &DynTranslator,
        meta: &VariableMeta,
        max_timestamp: u64,
        block_size: Option<usize>,
        tick: Option<(u32, i32)>,
    ) -> Option<Self> {
        let block_size = block_size.unwrap_or(64);

        let rmq = match (accessor.real_events(), tick) {
            (Some(events), Some((factor, exp))) => {
                let tick_seconds = wellen::analog::dt_seconds(u128::from(factor), exp);
                SignalRMQ::new_sloped(events, tick_seconds, block_size)
            }
            _ => SignalRMQ::new(
                accessor.iter_changes().map(|(time_u64, var_value)| {
                    let numeric = translator
                        .translate_numeric(meta, &var_value)
                        .unwrap_or(f64::NAN);
                    (time_u64, numeric)
                }),
                block_size,
            ),
        };

        Self::from_rmq(rmq, max_timestamp)
    }

    fn from_rmq(rmq: SignalRMQ, max_timestamp: u64) -> Option<Self> {
        // (None: a signal without a single change)
        rmq.time_range()?;
        let global = rmq.query_index_range(0, rmq.timestamps.len() - 1);

        Some(Self {
            rmq,
            global_min: global.min,
            global_max: global.max,
            max_timestamp,
        })
    }

    /// True for the cache of a signal with level + slope events: its samples
    /// are pieces of lines.  False for every other signal, whose samples hold
    /// until the next one.
    #[must_use]
    pub fn has_slopes(&self) -> bool {
        self.rmq.is_sloped()
    }

    /// The sample in force at `t` (`None` before the first)
    #[must_use]
    pub fn piece_at(&self, t: u64) -> Option<Piece> {
        let i = self.rmq.index_at(t)?;
        Some(Piece {
            t0: self.rmq.timestamps[i],
            v0: self.rmq.values[i],
            slope: self.rmq.slope.get(i).copied().unwrap_or(0.0),
            t1: self.rmq.timestamps.get(i + 1).copied(),
        })
    }

    /// The value the signal has at `t`: that of the sample in force, moved
    /// along its slope (`None` before the first sample)
    #[must_use]
    pub fn value_at(&self, t: u64) -> Option<f64> {
        let i = self.rmq.index_at(t)?;
        Some(self.rmq.value(i, t))
    }

    /// The value of `piece` at `t` (its own value at or before its start)
    #[must_use]
    pub fn value_in(&self, piece: &Piece, t: u64) -> f64 {
        line_value(piece.v0, piece.slope, piece.t0, t, self.rmq.tick_seconds)
    }

    /// The left limit of `piece` before the next event (`None`: the last piece)
    #[must_use]
    pub fn end_of(&self, piece: &Piece) -> Option<f64> {
        piece.t1.map(|t1| self.value_in(piece, t1))
    }

    /// Min and max of the signal over `start..=end`.
    ///
    /// For a signal with slopes: of every value it takes in the range, the
    /// left limits before the events inside it included; `None` when the
    /// range ends before the first event.  For any other signal: of the
    /// samples whose time is in the range; `None` when there is none.
    ///
    /// A range holding a non-finite value gives `(min, NAN_UNDEF)`; one
    /// whose only non-finite values are the mark of a span that was not
    /// recorded gives `(min, NAN_UNRECORDED)`.
    #[must_use]
    pub fn query_time_range(&self, start: u64, end: u64) -> Option<(f64, f64)> {
        let result = if self.rmq.is_sloped() {
            self.rmq.query_time_range_sloped(start, end)?
        } else {
            self.rmq.query_time_range(start, end)?
        };
        if result.has_invalid {
            // Propagate NaN so renderer draws undefined for ranges containing non-finite values
            Some((result.min, NAN_UNDEF))
        } else if result.has_non_finite {
            // (nothing in the range but what was recorded and what was not)
            Some((result.min, NAN_UNRECORDED))
        } else {
            Some((result.min, result.max))
        }
    }

    /// The value at `t` as the row draws it: with `interpolated`, a signal
    /// without slopes is the line from each sample to the next (the
    /// Interpolated style); otherwise the sample in force, moved along its
    /// slope ([`Self::value_at`]).  `None` before the first sample.
    #[must_use]
    pub fn shown_value_at(&self, t: u64, interpolated: bool) -> Option<f64> {
        if !interpolated || self.has_slopes() {
            return self.value_at(t);
        }
        let piece = self.piece_at(t)?;
        match piece.t1 {
            Some(t1) if t1 > piece.t0 && t > piece.t0 => {
                let v1 = self.value_at(t1)?;
                if !(piece.v0.is_finite() && v1.is_finite()) {
                    return Some(piece.v0);
                }
                let f = (t - piece.t0) as f64 / (t1 - piece.t0) as f64;
                Some(piece.v0 + (v1 - piece.v0) * f)
            }
            _ => Some(piece.v0),
        }
    }

    /// The time of the first sample (a cache has one at least)
    #[must_use]
    pub fn first_time(&self) -> u64 {
        self.rmq.timestamps[0]
    }

    /// [`Self::shown_value_at`] at `t + frac` ticks, `frac` in `0..1`: the
    /// value between two ticks, along the slope of a level + slope event, or
    /// on the line between two samples where `interpolated`
    #[must_use]
    pub fn shown_value_at_frac(&self, t: u64, frac: f64, interpolated: bool) -> Option<f64> {
        if frac <= 0.0 {
            return self.shown_value_at(t, interpolated);
        }
        let piece = self.piece_at(t)?;
        let ticks = (t - piece.t0) as f64 + frac;
        if self.has_slopes() {
            if piece.slope == 0.0 {
                return Some(piece.v0);
            }
            return Some(piece.v0 + piece.slope * ticks * self.rmq.tick_seconds);
        }
        match piece.t1 {
            Some(t1) if interpolated && t1 > piece.t0 => {
                let v1 = self.value_at(t1)?;
                if !(piece.v0.is_finite() && v1.is_finite()) {
                    return Some(piece.v0);
                }
                Some(piece.v0 + (v1 - piece.v0) * (ticks / (t1 - piece.t0) as f64))
            }
            _ => Some(piece.v0),
        }
    }

    /// A cache of these samples (levels), for tests elsewhere
    #[cfg(test)]
    pub(crate) fn of_samples(samples: Vec<(u64, f64)>, max_timestamp: u64) -> Self {
        Self::from_rmq(SignalRMQ::new(samples, 4), max_timestamp).expect("samples")
    }

    /// The samples whose times are in `start..=end`, as (time, value), in
    /// order; `None` where there are more than `most` of them
    #[must_use]
    pub fn samples_in(&self, start: u64, end: u64, most: usize) -> Option<Vec<(u64, f64)>> {
        let times = &self.rmq.timestamps;
        let first = times.partition_point(|&t| t < start);
        let past = times.partition_point(|&t| t <= end);
        if past.saturating_sub(first) > most {
            return None;
        }
        Some(
            (first..past)
                .map(|i| (times[i], self.rmq.values[i]))
                .collect(),
        )
    }

    /// The sample in force at `time` (its own time and its value there) and
    /// the time of the next one
    #[must_use]
    pub fn query_at_time(&self, time: u64) -> CacheQueryResult {
        self.rmq.query_at_time(time)
    }
}

/// Wrapper for analog cache with reference counting and lazy initialization.
///
/// Used for cache sharing between variables with the same signal+translator combo.
/// The cache is built asynchronously and set via `OnceLock` when ready.
pub struct AnalogCacheEntry {
    inner: OnceLock<AnalogSignalCache>,
    pub cache_key: AnalogCacheKey,
    /// `WaveData::cache_generation` when the build was started: an entry of
    /// another generation belongs to another file and is never drawn
    pub generation: u64,
    /// `WaveData::signal_generation` when the build was started: an entry of
    /// an older one was made from signals that have been replaced since (a
    /// store followed in place).  It is still drawn until a newer one is ready.
    pub signal_generation: u64,
}

impl AnalogCacheEntry {
    #[must_use]
    pub fn new(cache_key: AnalogCacheKey, generation: u64, signal_generation: u64) -> Self {
        Self {
            inner: OnceLock::new(),
            cache_key,
            generation,
            signal_generation,
        }
    }

    pub fn is_ready(&self) -> bool {
        self.inner.get().is_some()
    }

    pub fn get(&self) -> Option<&AnalogSignalCache> {
        self.inner.get()
    }

    pub fn set(&self, cache: AnalogSignalCache) {
        let _ = self.inner.set(cache);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_single_sample() {
        let signal = vec![(100, 5.0)];
        let rmq = SignalRMQ::new(signal, 64);

        assert_eq!(rmq.timestamps.len(), 1);
        assert_eq!(rmq.time_range(), Some((100, 100)));

        let result = rmq.query_time_range(100, 100).unwrap();
        assert_eq!(result.min, 5.0);
        assert_eq!(result.max, 5.0);

        assert!(rmq.query_time_range(0, 99).is_none());
        assert!(rmq.query_time_range(101, 200).is_none());
    }

    #[test]
    fn test_two_samples() {
        let signal = vec![(10, 3.0), (20, 7.0)];
        let rmq = SignalRMQ::new(signal, 64);

        let result = rmq.query_time_range(10, 20).unwrap();
        assert_eq!(result.min, 3.0);
        assert_eq!(result.max, 7.0);

        let result = rmq.query_time_range(10, 10).unwrap();
        assert_eq!(result.min, 3.0);
        assert_eq!(result.max, 3.0);

        let result = rmq.query_time_range(20, 20).unwrap();
        assert_eq!(result.min, 7.0);
        assert_eq!(result.max, 7.0);
    }

    #[cfg(debug_assertions)]
    #[test]
    #[should_panic(expected = "Timestamps must be strictly increasing")]
    fn test_unsorted_input() {
        let signal = vec![(20, 7.0), (10, 3.0), (15, 5.0)];
        SignalRMQ::new(signal, 64);
    }

    #[test]
    fn test_irregular_timestamps() {
        let signal = vec![
            (1, 1.0),
            (37, 5.0),
            (41, 2.0),
            (512, 8.0),
            (513, 3.0),
            (2080, 6.0),
        ];
        let rmq = SignalRMQ::new(signal, 2);

        // Query full range
        let result = rmq.query_time_range(1, 2080).unwrap();
        assert_eq!(result.min, 1.0);
        assert_eq!(result.max, 8.0);

        // Query subrange
        let result = rmq.query_time_range(37, 513).unwrap();
        assert_eq!(result.min, 2.0);
        assert_eq!(result.max, 8.0);

        // Query exact timestamp
        let result = rmq.query_time_range(512, 512).unwrap();
        assert_eq!(result.min, 8.0);
        assert_eq!(result.max, 8.0);
    }

    #[test]
    fn test_large_signal_multiple_blocks() {
        let mut signal = Vec::new();
        for i in 0..1000 {
            signal.push((i as u64, f64::from(i % 100)));
        }

        let rmq = SignalRMQ::new(signal, 32);

        // Query full range
        let result = rmq.query_time_range(0, 999).unwrap();
        assert_eq!(result.min, 0.0);
        assert_eq!(result.max, 99.0);

        // Query first block
        let result = rmq.query_time_range(0, 31).unwrap();
        assert_eq!(result.min, 0.0);
        assert_eq!(result.max, 31.0);

        // Query spanning blocks
        let result = rmq.query_time_range(50, 150).unwrap();
        assert_eq!(result.min, 0.0);
        assert_eq!(result.max, 99.0);
    }

    #[test]
    fn test_all_same_values() {
        let signal: Vec<_> = (0..100).map(|i| (i as u64, 42.0)).collect();
        let rmq = SignalRMQ::new(signal, 32);

        let result = rmq.query_time_range(0, 99).unwrap();
        assert_eq!(result.min, 42.0);
        assert_eq!(result.max, 42.0);

        let result = rmq.query_time_range(25, 75).unwrap();
        assert_eq!(result.min, 42.0);
        assert_eq!(result.max, 42.0);
    }

    #[test]
    fn test_monotonic_increasing() {
        let signal: Vec<_> = (0..100).map(|i| (i as u64, f64::from(i))).collect();
        let rmq = SignalRMQ::new(signal, 32);

        let result = rmq.query_time_range(0, 99).unwrap();
        assert_eq!(result.min, 0.0);
        assert_eq!(result.max, 99.0);

        let result = rmq.query_time_range(20, 40).unwrap();
        assert_eq!(result.min, 20.0);
        assert_eq!(result.max, 40.0);
    }

    #[test]
    fn test_monotonic_decreasing() {
        let signal: Vec<_> = (0..100).map(|i| (i as u64, f64::from(99 - i))).collect();
        let rmq = SignalRMQ::new(signal, 32);

        let result = rmq.query_time_range(0, 99).unwrap();
        assert_eq!(result.min, 0.0);
        assert_eq!(result.max, 99.0);

        let result = rmq.query_time_range(20, 40).unwrap();
        assert_eq!(result.min, 59.0);
        assert_eq!(result.max, 79.0);
    }

    #[test]
    fn test_negative_values() {
        let signal = vec![(0, -5.0), (1, 3.0), (2, -2.0), (3, 8.0), (4, -10.0)];
        let rmq = SignalRMQ::new(signal, 2);

        let result = rmq.query_time_range(0, 4).unwrap();
        assert_eq!(result.min, -10.0);
        assert_eq!(result.max, 8.0);

        let result = rmq.query_time_range(0, 2).unwrap();
        assert_eq!(result.min, -5.0);
        assert_eq!(result.max, 3.0);
    }

    #[test]
    fn test_very_large_timestamps() {
        let signal = vec![
            (1_000_000_000, 1.0),
            (2_000_000_000, 5.0),
            (3_000_000_000, 2.0),
            (u64::MAX - 1, 10.0),
        ];
        let rmq = SignalRMQ::new(signal, 2);

        let result = rmq.query_time_range(1_000_000_000, u64::MAX).unwrap();
        assert_eq!(result.min, 1.0);
        assert_eq!(result.max, 10.0);
    }

    #[test]
    fn test_query_before_signal() {
        let signal = vec![(100, 5.0), (200, 10.0)];
        let rmq = SignalRMQ::new(signal, 64);

        assert!(rmq.query_time_range(0, 50).is_none());
        assert!(rmq.query_time_range(0, 99).is_none());
    }

    #[test]
    fn test_query_after_signal() {
        let signal = vec![(100, 5.0), (200, 10.0)];
        let rmq = SignalRMQ::new(signal, 64);

        assert!(rmq.query_time_range(300, 400).is_none());
    }

    #[test]
    fn test_query_partial_overlap_start() {
        let signal = vec![(100, 5.0), (200, 10.0), (300, 15.0)];
        let rmq = SignalRMQ::new(signal, 64);

        let result = rmq.query_time_range(50, 150).unwrap();
        assert_eq!(result.min, 5.0);
        assert_eq!(result.max, 5.0);
    }

    #[test]
    fn test_query_partial_overlap_end() {
        let signal = vec![(100, 5.0), (200, 10.0), (300, 15.0)];
        let rmq = SignalRMQ::new(signal, 64);

        let result = rmq.query_time_range(250, 400).unwrap();
        assert_eq!(result.min, 15.0);
        assert_eq!(result.max, 15.0);
    }

    #[test]
    fn test_query_between_samples() {
        let signal = vec![(100, 5.0), (200, 10.0), (300, 15.0)];
        let rmq = SignalRMQ::new(signal, 64);

        assert!(rmq.query_time_range(110, 190).is_none());
    }

    #[test]
    fn test_small_block_size() {
        let signal: Vec<_> = (0..20).map(|i| (i as u64, f64::from(i))).collect();
        let rmq = SignalRMQ::new(signal, 2);

        let result = rmq.query_time_range(0, 19).unwrap();
        assert_eq!(result.min, 0.0);
        assert_eq!(result.max, 19.0);

        let result = rmq.query_time_range(5, 15).unwrap();
        assert_eq!(result.min, 5.0);
        assert_eq!(result.max, 15.0);
    }

    #[test]
    fn test_large_block_size() {
        let signal: Vec<_> = (0..20).map(|i| (i as u64, f64::from(i))).collect();
        let rmq = SignalRMQ::new(signal, 100);

        let result = rmq.query_time_range(0, 19).unwrap();
        assert_eq!(result.min, 0.0);
        assert_eq!(result.max, 19.0);
    }

    #[test]
    fn test_floating_point_precision() {
        let signal = vec![(0, 0.1), (1, 0.2), (2, 0.3)];
        let rmq = SignalRMQ::new(signal, 64);

        let result = rmq.query_time_range(0, 2).unwrap();
        assert!((result.min - 0.1).abs() < 1e-10);
        assert!((result.max - 0.3).abs() < 1e-10);
    }

    #[test]
    fn test_special_float_values() {
        let signal = vec![(0, 0.0), (1, -0.0), (2, 1.0)];
        let rmq = SignalRMQ::new(signal, 64);

        let result = rmq.query_time_range(0, 2).unwrap();
        assert_eq!(result.min, 0.0);
        assert_eq!(result.max, 1.0);
    }

    #[test]
    fn test_query_exact_boundaries() {
        let signal = vec![(10, 1.0), (20, 2.0), (30, 3.0), (40, 4.0)];
        let rmq = SignalRMQ::new(signal, 2);

        // Query exact sample points
        let result = rmq.query_time_range(20, 30).unwrap();
        assert_eq!(result.min, 2.0);
        assert_eq!(result.max, 3.0);
    }

    #[test]
    fn test_index_range_query() {
        let signal: Vec<_> = (0..100).map(|i| (i as u64, f64::from(i))).collect();
        let rmq = SignalRMQ::new(signal, 32);

        let result = rmq.query_index_range(10, 20);
        assert_eq!(result.min, 10.0);
        assert_eq!(result.max, 20.0);

        let result = rmq.query_index_range(0, 99);
        assert_eq!(result.min, 0.0);
        assert_eq!(result.max, 99.0);
    }

    #[test]
    fn test_nans_in_signal() {
        let mut signal: Vec<_> = (0..100).map(|i| (i + i, i as f64)).collect();
        signal[10].1 = f64::NAN;
        let rmq = SignalRMQ::new(signal, 32);

        // Range containing NaN
        let result = rmq.query_time_range(0, 30).unwrap();
        assert!(result.has_non_finite);

        // Range NOT containing NaN
        let result = rmq.query_time_range(30, 50).unwrap();
        assert!(!result.has_non_finite);
        assert_eq!(result.min, 15.0);
        assert_eq!(result.max, 25.0);
    }

    /// A span that was not recorded is told from a value that is not
    /// finite: a range with nothing but recorded values and such spans says
    /// so, a range that also has a NaN or an infinity of the signal's own
    /// is as it was.
    #[test]
    fn test_not_recorded_is_not_a_nan() {
        let signal = vec![
            (0, 1.0),
            (10, NAN_UNRECORDED),
            (20, 3.0),
            (30, f64::NAN),
            (40, NAN_UNRECORDED),
            (50, 5.0),
            (60, f64::NEG_INFINITY),
            (70, NAN_HIGHIMP),
            (80, 7.0),
        ];
        let rmq = SignalRMQ::new(signal.clone(), 2);
        let flags = |from: u64, to: u64| {
            let result = rmq.query_time_range(from, to).unwrap();
            (result.has_non_finite, result.has_invalid)
        };
        assert_eq!(flags(0, 9), (false, false));
        assert_eq!(flags(0, 29), (true, false));
        assert_eq!(flags(10, 10), (true, false));
        assert_eq!(flags(0, 39), (true, true));
        assert_eq!(flags(30, 30), (true, true));
        assert_eq!(flags(40, 59), (true, false));
        assert_eq!(flags(40, 69), (true, true));
        assert_eq!(flags(70, 70), (true, true));
        assert_eq!(flags(0, 80), (true, true));
        // (the finite values are what they were)
        let result = rmq.query_time_range(0, 29).unwrap();
        assert_eq!((result.min, result.max), (1.0, 3.0));

        // what the renderer is given: the mark of each kind, bit for bit,
        // whatever the block size (2: the sparse table is asked)
        for block_size in [2, 64] {
            let cache =
                AnalogSignalCache::from_rmq(SignalRMQ::new(signal.clone(), block_size), 100)
                    .unwrap();
            let range = |from: u64, to: u64| {
                let (min, max) = cache.query_time_range(from, to).unwrap();
                (min, max.to_bits())
            };
            assert_eq!(range(0, 9), (1.0, 1.0f64.to_bits()));
            assert_eq!(range(0, 29), (1.0, NAN_UNRECORDED.to_bits()));
            assert_eq!(range(10, 19), (f64::INFINITY, NAN_UNRECORDED.to_bits()));
            assert_eq!(range(40, 59), (5.0, NAN_UNRECORDED.to_bits()));
            assert_eq!(range(0, 39), (1.0, NAN_UNDEF.to_bits()));
            assert_eq!(range(40, 69), (5.0, NAN_UNDEF.to_bits()));
            assert_eq!(range(0, 80), (1.0, NAN_UNDEF.to_bits()));
            // (the scale of the row is of the finite values, as before)
            assert_eq!((cache.global_min, cache.global_max), (1.0, 7.0));
        }
    }

    #[test]
    fn test_all_nans() {
        let signal: Vec<_> = (0..10).map(|i| (i as u64, f64::NAN)).collect();
        let rmq = SignalRMQ::new(signal, 4);

        let result = rmq.query_time_range(0, 9).unwrap();
        assert!(result.has_non_finite);
        // With identity values, min stays INFINITY and max stays NEG_INFINITY
        assert_eq!(result.min, f64::INFINITY);
        assert_eq!(result.max, f64::NEG_INFINITY);
    }

    #[test]
    fn test_nan_propagation() {
        let signal = vec![(0, 1.0), (1, f64::NAN), (2, 3.0)];
        let rmq = SignalRMQ::new(signal, 64);

        // Query including NaN
        let result = rmq.query_time_range(0, 2).unwrap();
        assert!(result.has_non_finite);

        // Non-finite values are excluded from min/max computation.
        // We get the min/max of finite values only.
        assert_eq!(result.min, 1.0);
        assert_eq!(result.max, 3.0);

        // Query excluding NaN
        let result = rmq.query_time_range(2, 2).unwrap();
        assert!(!result.has_non_finite);
        assert_eq!(result.min, 3.0);
    }

    #[test]
    fn test_neg_infinity_values() {
        let signal = vec![(0, 1.0), (1, f64::NEG_INFINITY), (2, 5.0)];
        let rmq = SignalRMQ::new(signal, 64);

        let result = rmq.query_time_range(0, 2).unwrap();
        assert!(result.has_non_finite);
        // NEG_INFINITY is excluded from min/max
        assert_eq!(result.min, 1.0);
        assert_eq!(result.max, 5.0);
    }

    #[test]
    fn test_mixed_non_finite() {
        let signal = vec![
            (0, 1.0),
            (1, f64::NAN),
            (2, 3.0),
            (3, f64::INFINITY),
            (4, 5.0),
            (5, f64::NEG_INFINITY),
            (6, 2.0),
        ];
        let rmq = SignalRMQ::new(signal, 64);

        let result = rmq.query_time_range(0, 6).unwrap();
        assert!(result.has_non_finite);
        // min/max are the extremes of finite values only
        assert_eq!(result.min, 1.0);
        assert_eq!(result.max, 5.0);
    }

    #[test]
    fn test_all_infinity() {
        let signal = vec![
            (0, f64::INFINITY),
            (1, f64::NEG_INFINITY),
            (2, f64::INFINITY),
        ];
        let rmq = SignalRMQ::new(signal, 64);

        let result = rmq.query_time_range(0, 2).unwrap();
        assert!(result.has_non_finite);
        // No finite values, so min/max remain at identity values
        assert_eq!(result.min, f64::INFINITY);
        assert_eq!(result.max, f64::NEG_INFINITY);
    }

    #[test]
    fn test_single_block_query() {
        let signal: Vec<_> = (0..10).map(|i| (i as u64, f64::from(i))).collect();
        let rmq = SignalRMQ::new(signal, 64);

        // All samples in one block
        let result = rmq.query_time_range(0, 9).unwrap();
        assert_eq!(result.min, 0.0);
        assert_eq!(result.max, 9.0);
    }

    #[test]
    fn test_cross_block_boundary() {
        let signal: Vec<_> = (0..100).map(|i| (i as u64, f64::from(i))).collect();
        let rmq = SignalRMQ::new(signal, 32);

        // Query that crosses block boundary at 32
        let result = rmq.query_time_range(30, 35).unwrap();
        assert_eq!(result.min, 30.0);
        assert_eq!(result.max, 35.0);
    }

    #[test]
    fn test_zigzag_pattern() {
        let mut signal = Vec::new();
        for i in 0..100 {
            let value = if i % 2 == 0 { 0.0 } else { 100.0 };
            signal.push((i as u64, value));
        }
        let rmq = SignalRMQ::new(signal, 16);

        let result = rmq.query_time_range(0, 99).unwrap();
        assert_eq!(result.min, 0.0);
        assert_eq!(result.max, 100.0);

        // Any subrange should also contain both extremes
        let result = rmq.query_time_range(10, 20).unwrap();
        assert_eq!(result.min, 0.0);
        assert_eq!(result.max, 100.0);
    }

    #[test]
    fn test_query_at_time_exact_match() {
        let signal = vec![(10, 1.0), (20, 2.0), (30, 3.0)];
        let rmq = SignalRMQ::new(signal, 64);

        let result = rmq.query_at_time(20);
        assert_eq!(result.current, Some((20, 2.0)));
        assert_eq!(result.next, Some(30));
    }

    #[test]
    fn test_query_at_time_between_samples() {
        let signal = vec![(10, 1.0), (20, 2.0), (30, 3.0)];
        let rmq = SignalRMQ::new(signal, 64);

        // Query at time 15 (between 10 and 20)
        let result = rmq.query_at_time(15);
        assert_eq!(result.current, Some((10, 1.0)));
        assert_eq!(result.next, Some(20));

        // Query at time 25 (between 20 and 30)
        let result = rmq.query_at_time(25);
        assert_eq!(result.current, Some((20, 2.0)));
        assert_eq!(result.next, Some(30));
    }

    #[test]
    fn test_query_at_time_before_first_sample() {
        let signal = vec![(10, 1.0), (20, 2.0), (30, 3.0)];
        let rmq = SignalRMQ::new(signal, 64);

        let result = rmq.query_at_time(5);
        assert_eq!(result.current, None);
        assert_eq!(result.next, Some(10));
    }

    #[test]
    fn test_query_at_time_after_last_sample() {
        let signal = vec![(10, 1.0), (20, 2.0), (30, 3.0)];
        let rmq = SignalRMQ::new(signal, 64);

        let result = rmq.query_at_time(40);
        assert_eq!(result.current, Some((30, 3.0)));
        assert_eq!(result.next, None);
    }

    #[test]
    fn test_query_at_time_single_sample() {
        let signal = vec![(100, 5.0)];
        let rmq = SignalRMQ::new(signal, 64);

        // Before
        let result = rmq.query_at_time(50);
        assert_eq!(result.current, None);
        assert_eq!(result.next, Some(100));

        // Exact
        let result = rmq.query_at_time(100);
        assert_eq!(result.current, Some((100, 5.0)));
        assert_eq!(result.next, None);

        // After
        let result = rmq.query_at_time(200);
        assert_eq!(result.current, Some((100, 5.0)));
        assert_eq!(result.next, None);
    }

    #[test]
    fn test_query_at_time_at_boundaries() {
        let signal = vec![(0, 1.0), (100, 2.0)];
        let rmq = SignalRMQ::new(signal, 64);

        // At first sample
        let result = rmq.query_at_time(0);
        assert_eq!(result.current, Some((0, 1.0)));
        assert_eq!(result.next, Some(100));

        // At last sample
        let result = rmq.query_at_time(100);
        assert_eq!(result.current, Some((100, 2.0)));
        assert_eq!(result.next, None);
    }

    // --- level + slope events (signals made through wellen's Encoder) ---

    use crate::tests::analog_slope::{Ev, cache_of, cache_of_events, loaded_waves};
    use wellen::{Timescale, TimescaleUnit};

    /// One tick is one second: slopes per second are slopes per tick, and
    /// small integers stay exact.
    fn seconds() -> Timescale {
        Timescale::new(1, TimescaleUnit::Seconds)
    }

    /// Min/max of every value the signal takes in `start..=end`, the slow way:
    /// the points of the definition, one by one.
    fn brute_force(events: &[(u64, f64, f64)], start: u64, end: u64) -> Option<(f64, f64, bool)> {
        let value = |i: usize, t: u64| {
            let (t0, v0, slope) = events[i];
            if slope == 0.0 || t == t0 {
                v0
            } else {
                v0 + slope * (t - t0) as f64
            }
        };
        let in_force = |t: u64| events.iter().rposition(|(t0, _, _)| *t0 <= t);
        let b = in_force(end)?;
        let mut points = vec![value(b, end)];
        if let Some(a) = in_force(start) {
            points.push(value(a, start));
        }
        for (i, (t, level, _)) in events.iter().enumerate() {
            if start < *t && *t <= end {
                points.push(*level);
                if i > 0 {
                    points.push(value(i - 1, *t));
                }
            }
        }
        let finite = points.iter().filter(|p| p.is_finite());
        Some((
            finite.clone().fold(f64::INFINITY, |a, p| a.min(*p)),
            finite.fold(f64::NEG_INFINITY, |a, p| a.max(*p)),
            points.iter().any(|p| !p.is_finite()),
        ))
    }

    #[test]
    fn sloped_extremes_are_at_piece_ends() {
        // up to 20, down to 0, a jump to -10, up again
        let cache = cache_of_events(
            seconds(),
            &[
                (0, Ev::Slope(0.0, 2.0)),
                (10, Ev::Slope(20.0, -1.0)),
                (30, Ev::Level(-10.0)),
                (40, Ev::Slope(-10.0, 0.5)),
            ],
            None,
        );
        assert!(cache.has_slopes());
        // inside one piece: the values at the two ends of the range
        assert_eq!(cache.query_time_range(2, 7), Some((4.0, 14.0)));
        assert_eq!(cache.query_time_range(12, 29), Some((1.0, 18.0)));
        // over the corner at 10, which no sample of its own marks as the top
        assert_eq!(cache.query_time_range(5, 25), Some((5.0, 20.0)));
        // the level piece, and the piece after it
        assert_eq!(cache.query_time_range(31, 39), Some((-10.0, -10.0)));
        assert_eq!(cache.query_time_range(31, 44), Some((-10.0, -8.0)));
        // from the first to the last event
        assert_eq!((cache.global_min, cache.global_max), (-10.0, 20.0));
        // before the first event there is nothing
        let late = cache_of_events(seconds(), &[(5, Ev::Slope(1.0, 1.0))], None);
        assert_eq!(late.query_time_range(0, 4), None);
        assert_eq!(late.query_time_range(0, 7), Some((1.0, 3.0)));
        assert_eq!(late.query_time_range(7, 5), None);
    }

    #[test]
    fn sloped_ranges_match_the_definition_for_every_block_size() {
        // a zig-zag with jumps, levels and pieces of all lengths
        let mut events = Vec::new();
        let mut plain = Vec::new();
        let mut t = 3u64;
        let mut seed = 12345u64;
        let mut next = |n: u64| {
            seed = seed
                .wrapping_mul(6364136223846793005)
                .wrapping_add(1442695040888963407);
            (seed >> 33) % n
        };
        for i in 0..300 {
            let level = next(41) as f64 - 20.0;
            let slope = match next(4) {
                0 => 0.0,
                1 => 0.25,
                2 => -0.5,
                _ => next(9) as f64 - 4.0,
            };
            if slope == 0.0 {
                events.push((t, Ev::Level(level)));
            } else {
                events.push((t, Ev::Slope(level, slope)));
            }
            plain.push((t, level, slope));
            t += 1 + next(if i % 7 == 0 { 40 } else { 5 });
        }
        let last = t + 50;
        for block_size in [1, 2, 3, 7, 64] {
            let cache = cache_of_events(seconds(), &events, Some(block_size));
            for _ in 0..2000 {
                let a = next(last);
                let b = next(last);
                let (start, end) = (a.min(b), a.max(b));
                let expected = brute_force(&plain, start, end).map(|(min, max, _)| (min, max));
                assert_eq!(
                    cache.query_time_range(start, end),
                    expected,
                    "{start}..={end}, block size {block_size}"
                );
            }
            let whole = brute_force(&plain, 0, plain.last().unwrap().0).unwrap();
            assert_eq!((cache.global_min, cache.global_max), (whole.0, whole.1));
        }
    }

    #[test]
    fn range_has_the_left_limit_before_a_jump() {
        // a sawtooth: every sample is 0, the tops exist only as left limits
        let events: Vec<_> = (0..20).map(|i| (i * 10, Ev::Slope(0.0, 1.0))).collect();
        for block_size in [1, 4, 64] {
            let cache = cache_of_events(seconds(), &events, Some(block_size));
            assert_eq!((cache.global_min, cache.global_max), (0.0, 10.0));
            // the jump at 10 is inside: the top before it and the level after it
            assert_eq!(cache.query_time_range(5, 12), Some((0.0, 10.0)));
            assert_eq!(cache.query_time_range(9, 10), Some((0.0, 10.0)));
            // no event inside: the top is not reached
            assert_eq!(cache.query_time_range(5, 9), Some((5.0, 9.0)));
            // a range that starts on the event has only what comes after it
            assert_eq!(cache.query_time_range(10, 12), Some((0.0, 2.0)));
            // many teeth
            assert_eq!(cache.query_time_range(33, 177), Some((0.0, 10.0)));
        }
    }

    #[test]
    fn last_piece_runs_to_the_end_given() {
        let cache = cache_of_events(
            seconds(),
            &[(0, Ev::Level(4.0)), (40, Ev::Slope(1.0, 2.0))],
            None,
        );
        // the cache does not know where the last piece ends
        let last = cache.piece_at(1_000_000).unwrap();
        assert_eq!(
            last,
            Piece {
                t0: 40,
                v0: 1.0,
                slope: 2.0,
                t1: None
            }
        );
        assert_eq!(cache.end_of(&last), None);
        // its bounds stop at the last event
        assert_eq!((cache.global_min, cache.global_max), (1.0, 4.0));
        // whoever asks says how far: the value there, and it is in the range
        assert_eq!(cache.value_at(50), Some(21.0));
        assert_eq!(cache.value_in(&last, 50), 21.0);
        assert_eq!(cache.query_time_range(45, 50), Some((11.0, 21.0)));
        assert_eq!(cache.query_time_range(0, 60), Some((1.0, 41.0)));
        // the piece before has an end: the next event
        let first = cache.piece_at(39).unwrap();
        assert_eq!((first.t0, first.slope, first.t1), (0, 0.0, Some(40)));
        assert_eq!(cache.end_of(&first), Some(4.0));
        assert_eq!(cache.piece_at(0), Some(first));
    }

    #[test]
    fn value_at_an_event_is_its_level() {
        let cache = cache_of_events(
            seconds(),
            &[
                (5, Ev::Slope(3.0, f64::INFINITY)),
                (10, Ev::Slope(-0.0, 1.0)),
                (20, Ev::Slope(7.0, f64::NAN)),
                (30, Ev::Slope(1.0, -0.0)),
            ],
            None,
        );
        // no arithmetic at the event: inf * 0 would be NaN
        assert_eq!(cache.value_at(5), Some(3.0));
        assert_eq!(cache.query_at_time(5).current, Some((5, 3.0)));
        let piece = cache.piece_at(5).unwrap();
        assert_eq!(cache.value_in(&piece, 5), 3.0);
        assert_eq!(cache.query_time_range(5, 5), Some((3.0, 3.0)));
        // after it the infinite slope has its way
        assert_eq!(cache.value_at(6), Some(f64::INFINITY));
        let (min, max) = cache.query_time_range(5, 6).unwrap();
        assert_eq!(min, 3.0);
        assert_eq!(max.to_bits(), NAN_UNDEF.to_bits());
        // -0.0 stays what it is
        assert_eq!(
            cache.value_at(10).map(f64::to_bits),
            Some((-0.0f64).to_bits())
        );
        assert_eq!(cache.value_at(12), Some(2.0));
        // a NaN slope: the level at the event, NaN after it
        assert_eq!(cache.value_at(20), Some(7.0));
        assert!(cache.value_at(21).unwrap().is_nan());
        // a slope of -0.0 is no slope
        assert_eq!(cache.value_at(35), Some(1.0));
        // nor is there arithmetic on a level, at any time: -0.0 + 0.0 * dt
        // would be +0.0
        let levels = cache_of_events(
            seconds(),
            &[(0, Ev::Slope(1.0, 1.0)), (5, Ev::Level(-0.0))],
            None,
        );
        assert!(levels.has_slopes());
        assert_eq!(
            levels.value_at(9).map(f64::to_bits),
            Some((-0.0f64).to_bits())
        );
        let piece = levels.piece_at(9).unwrap();
        assert_eq!(levels.value_in(&piece, 9).to_bits(), (-0.0f64).to_bits());
        // before the first event there is no value
        assert_eq!(cache.value_at(4), None);
        assert_eq!(cache.piece_at(4), None);
    }

    #[test]
    fn aged_event_is_folded_in() {
        // picked up at 10 in the middle of a ramp that began at 7 with 1.0
        let cache = cache_of_events(
            seconds(),
            &[(0, Ev::Level(0.0)), (10, Ev::Aged(1.0, 2.0, 3))],
            None,
        );
        assert_eq!(cache.query_at_time(10).current, Some((10, 7.0)));
        assert_eq!(cache.value_at(10), Some(7.0));
        assert_eq!(cache.value_at(12), Some(11.0));
        assert_eq!(
            cache.piece_at(11),
            Some(Piece {
                t0: 10,
                v0: 7.0,
                slope: 2.0,
                t1: None
            })
        );
        assert_eq!((cache.global_min, cache.global_max), (0.0, 7.0));

        // an age without a slope changes nothing
        let level = cache_of_events(seconds(), &[(10, Ev::Aged(1.0, 0.0, 3))], None);
        assert_eq!(level.value_at(10), Some(1.0));
        assert_eq!(level.value_at(99), Some(1.0));

        // the tick is what the file says it is: 2 ns here, slopes per second
        let cache = cache_of_events(
            Timescale::new(2, TimescaleUnit::NanoSeconds),
            &[(0, Ev::Level(0.0)), (10, Ev::Aged(1.0, 0.5e9, 3))],
            None,
        );
        // 3 ticks of 2 ns at 0.5 per ns: 3 more
        assert!((cache.value_at(10).unwrap() - 4.0).abs() < 1e-12);
        // and one more for each tick after
        assert!((cache.value_at(15).unwrap() - 9.0).abs() < 1e-12);
    }

    #[test]
    fn same_time_entries_keep_the_last() {
        // the samples themselves
        let rmq = SignalRMQ::new(
            vec![(10, 1.0), (10, 2.0), (20, 3.0), (20, 9.0), (20, 4.0)],
            64,
        );
        assert_eq!(rmq.timestamps, vec![10, 20]);
        assert_eq!(rmq.values, vec![2.0, 4.0]);

        // two changes of a real in one time step, as a file can have them
        let waves = loaded_waves(
            seconds(),
            &[
                (
                    "levels",
                    &[
                        (10, Ev::Level(1.0)),
                        (10, Ev::Level(2.0)),
                        (20, Ev::Level(3.0)),
                    ],
                ),
                (
                    "slopes",
                    &[
                        (10, Ev::Slope(0.0, 1.0)),
                        (10, Ev::Level(5.0)),
                        (20, Ev::Level(6.0)),
                        (20, Ev::Slope(8.0, -1.0)),
                    ],
                ),
            ],
            None,
        );
        let levels = cache_of(&waves, "levels", None).unwrap();
        assert!(!levels.has_slopes());
        assert_eq!(levels.query_at_time(10).current, Some((10, 2.0)));
        assert_eq!(levels.query_at_time(15).next, Some(20));
        assert_eq!(levels.query_time_range(0, 30), Some((2.0, 3.0)));

        let slopes = cache_of(&waves, "slopes", None).unwrap();
        assert!(slopes.has_slopes());
        // the level written last at 10 is the value from then on
        assert_eq!(slopes.value_at(10), Some(5.0));
        assert_eq!(slopes.value_at(19), Some(5.0));
        // and at 20 the slope written last
        assert_eq!(slopes.value_at(20), Some(8.0));
        assert_eq!(slopes.value_at(23), Some(5.0));
        assert_eq!(slopes.query_time_range(0, 23), Some((5.0, 8.0)));
    }

    #[test]
    fn a_signal_without_slopes_is_cached_as_before() {
        // plain levels through the same Encoder: the two arrays, no slopes,
        // and ranges over the samples only
        let waves = loaded_waves(
            seconds(),
            &[(
                "x",
                &[
                    (0, Ev::Level(1.0)),
                    (10, Ev::Level(5.0)),
                    (20, Ev::Level(2.0)),
                ],
            )],
            Some(100),
        );
        let cache = cache_of(&waves, "x", None).unwrap();
        assert!(!cache.has_slopes());
        assert!(cache.rmq.slope.is_empty());
        assert_eq!(cache.rmq.timestamps, vec![0, 10, 20]);
        assert_eq!(cache.rmq.values, vec![1.0, 5.0, 2.0]);
        assert_eq!(cache.max_timestamp, 100);
        assert_eq!((cache.global_min, cache.global_max), (1.0, 5.0));
        // (no sample between 11 and 19: nothing, as ever)
        assert_eq!(cache.query_time_range(11, 19), None);
        assert_eq!(cache.query_time_range(5, 25), Some((2.0, 5.0)));
        // a level is a piece without a slope
        assert_eq!(
            cache.piece_at(15),
            Some(Piece {
                t0: 10,
                v0: 5.0,
                slope: 0.0,
                t1: Some(20)
            })
        );
        assert_eq!(cache.value_at(15), Some(5.0));
    }

    #[test]
    fn slopes_need_a_time_unit() {
        // a file that does not say what a tick is: per second means nothing,
        // the signal is its levels
        let events = [(0, Ev::Slope(1.0, 2.0)), (10, Ev::Slope(4.0, -1.0))];
        let cache = cache_of_events(Timescale::new(1, TimescaleUnit::Unknown), &events, None);
        assert!(!cache.has_slopes());
        assert_eq!(cache.value_at(5), Some(1.0));
        assert_eq!(cache.query_time_range(0, 20), Some((1.0, 4.0)));
        // with a unit the same events move
        let cache = cache_of_events(seconds(), &events, None);
        assert!(cache.has_slopes());
        assert_eq!(cache.value_at(5), Some(11.0));
    }
}

#[cfg(test)]
mod shown_value_tests {
    use super::*;

    fn cache(samples: &[(u64, f64)]) -> AnalogSignalCache {
        AnalogSignalCache::from_rmq(SignalRMQ::new(samples.to_vec(), 4), 1000).unwrap()
    }

    #[test]
    fn samples_in_a_range_or_none_when_too_many() {
        let c = cache(&[(10, 1.0), (20, 2.0), (30, 3.0), (40, 4.0)]);
        assert_eq!(c.samples_in(15, 35, 10), Some(vec![(20, 2.0), (30, 3.0)]));
        assert_eq!(c.samples_in(10, 40, 4).map(|s| s.len()), Some(4));
        assert_eq!(c.samples_in(10, 40, 3), None);
        assert_eq!(c.samples_in(41, 99, 3), Some(vec![]));
        assert_eq!(c.samples_in(0, 9, 3), Some(vec![]));
    }

    #[test]
    fn shown_value_steps_or_interpolates() {
        let c = cache(&[(10, 1.0), (20, 3.0), (30, f64::NAN), (40, 5.0)]);
        // step: the sample in force
        assert_eq!(c.shown_value_at(15, false), Some(1.0));
        // interpolated: on the line to the next sample
        assert_eq!(c.shown_value_at(15, true), Some(2.0));
        assert_eq!(c.shown_value_at(20, true), Some(3.0));
        // (no line to or from a value that is no number)
        assert_eq!(c.shown_value_at(25, true), Some(3.0));
        // (the last sample holds)
        assert_eq!(c.shown_value_at(99, true), Some(5.0));
        assert_eq!(c.shown_value_at(5, true), None);
    }

    #[test]
    fn shown_value_between_ticks() {
        let c = cache(&[(10, 1.0), (20, 3.0), (30, 5.0)]);
        assert_eq!(c.shown_value_at_frac(15, 0.5, false), Some(1.0));
        assert_eq!(c.shown_value_at_frac(15, 0.5, true), Some(2.1));
        assert_eq!(c.shown_value_at_frac(15, 0.0, true), Some(2.0));
        assert_eq!(c.shown_value_at_frac(9, 0.5, true), None);
        // along the slope of a level + slope event (2 per second, a tick a
        // quarter second)
        let rmq = SignalRMQ::from_arrays(vec![0, 10], vec![1.0, 7.0], vec![2.0, 0.0], 0.25, 4);
        let c = AnalogSignalCache::from_rmq(rmq, 100).unwrap();
        assert_eq!(c.shown_value_at_frac(2, 0.5, false), Some(2.25));
        assert_eq!(c.shown_value_at_frac(12, 0.5, true), Some(7.0));
    }
}
