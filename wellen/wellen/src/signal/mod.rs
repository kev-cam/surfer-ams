// Copyright 2023-2024 The Regents of the University of California
// Copyright 2024-2026 Cornell University
// released under BSD 3-Clause License
// author: Kevin Laeufer <laeufer@cornell.edu>

use crate::{SignalEncoding, SignalRef};
use num_enum::TryFromPrimitive;
use std::fmt::{Debug, Formatter};
use std::num::NonZeroU32;

mod compressed;
pub use compressed::{CompressedSignal, CompressedTimeTable, Compression};
mod value;
pub use value::{
    Bit, BitVecRef, Real, RealSlope, SignalValue, SignalValueRef, States, bit_char_to_num,
};
mod map;
mod source;
mod transform;

pub use map::SignalMap;
pub use source::{SignalSource, SignalSourceImplementation};
pub use transform::DerivedBitVecSignal;

pub type Time = u64;
pub type TimeTableIdx = u32;
pub type NonZeroTimeTableIdx = NonZeroU32;

/// Specifies the encoding of a signal.
#[derive(Debug, Clone, Copy, Eq, PartialEq)]
#[cfg_attr(feature = "serde1", derive(serde::Serialize, serde::Deserialize))]
pub enum FixedWidthEncoding {
    /// Bitvector of length N (u32) with 2, 4 or 9 states.
    /// If `meta_byte` is `true`, each sequence of data bytes is preceded by a meta-byte indicating whether the states
    /// are reduced by 1 (Four -> Two, Nine -> Four) or by 2 (Nine -> Two).
    BitVector {
        max_states: States,
        width: u32,
        meta_byte: bool,
    },
    /// Each value is encoded as an 8-byte f64 in little endian.
    Real,
    /// No values, just the timetable to indicate when the event occurred.
    Event,
    /// A real signal with at least one level + slope event.
    /// Each value is 24 bytes: the level and the slope (per second) as 8-byte f64 and the
    /// age in time table ticks as u64, all little endian.
    /// A level is an entry with a slope of `+0.0` and an age of 0.
    /// This variant must stay behind the others, they keep their serialised form that way.
    RealSlope,
}

/// Bytes per entry of [FixedWidthEncoding::Real].
pub(crate) const REAL_BYTES: usize = 8;
/// Bytes per entry of [FixedWidthEncoding::RealSlope].
pub(crate) const REAL_SLOPE_BYTES: usize = 24;

impl FixedWidthEncoding {
    pub fn signal_encoding(&self) -> SignalEncoding {
        match self {
            FixedWidthEncoding::BitVector { width: bits, .. } => SignalEncoding::BitVector(*bits),
            FixedWidthEncoding::Real => SignalEncoding::Real,
            FixedWidthEncoding::Event => SignalEncoding::BitVector(0),
            FixedWidthEncoding::RealSlope => SignalEncoding::Real,
        }
    }
}

#[derive(Clone)]
#[cfg_attr(feature = "serde1", derive(serde::Serialize, serde::Deserialize))]
pub struct Signal {
    idx: SignalRef,
    time_indices: Vec<TimeTableIdx>,
    data: SignalChangeData,
}

impl Debug for Signal {
    fn fmt(&self, f: &mut Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "Signal({:?}, {} changes, {:?})",
            self.idx,
            self.time_indices.len(),
            self.data
        )
    }
}

impl PartialEq for Signal {
    fn eq(&self, other: &Self) -> bool {
        if self.idx == other.idx {
            let mut our_iter = self.iter_changes();
            let mut other_iter = other.iter_changes();
            loop {
                if let Some((our_time, our_value)) = our_iter.next() {
                    if let Some((other_time, other_value)) = other_iter.next() {
                        if our_time != other_time || our_value != other_value {
                            return false;
                        }
                    } else {
                        return false;
                    }
                } else {
                    return other_iter.next().is_none();
                }
            }
        } else {
            false
        }
    }
}

impl Eq for Signal {}

impl Signal {
    pub fn new_fixed_len(
        idx: SignalRef,
        time_indices: Vec<TimeTableIdx>,
        encoding: FixedWidthEncoding,
        width: u32,
        bytes: Vec<u8>,
    ) -> Self {
        if width > 0 {
            debug_assert_eq!(time_indices.len(), bytes.len() / width as usize);
        }
        let data = ChangeData::FixedLength {
            encoding,
            bytes_per_entry: width,
            bytes,
        };
        Signal {
            idx,
            time_indices,
            data: SignalChangeData(data),
        }
    }

    pub fn new_var_len(
        idx: SignalRef,
        time_indices: Vec<TimeTableIdx>,
        strings: Vec<String>,
    ) -> Self {
        assert_eq!(time_indices.len(), strings.len());
        let data = SignalChangeData(ChangeData::VariableLength(strings));
        Signal {
            idx,
            time_indices,
            data,
        }
    }

    pub fn size_in_memory(&self) -> usize {
        let base = std::mem::size_of::<Self>();
        let time = self.time_indices.len() * std::mem::size_of::<TimeTableIdx>();
        let data = match &self.data.0 {
            ChangeData::FixedLength { bytes, .. } => bytes.len(),
            ChangeData::VariableLength(strings) => strings
                .iter()
                .map(|s| s.len() + std::mem::size_of::<String>())
                .sum::<usize>(),
        };
        base + time + data
    }

    /// Returns the data offset for the nearest change at or before the provided idx.
    /// Returns `None` of not data is available for this signal at or before the idx.
    pub fn get_offset(&self, time_table_idx: TimeTableIdx) -> Option<DataOffset> {
        match self.time_indices.first() {
            None => None,
            Some(first) if *first > time_table_idx => None,
            _ => Some(find_offset_from_time_table_idx(
                &self.time_indices,
                time_table_idx,
            )),
        }
    }

    pub fn get_time_idx_at(&self, offset: &DataOffset) -> TimeTableIdx {
        self.time_indices[offset.start]
    }

    pub fn get_value_at(&self, offset: &DataOffset, element: u16) -> SignalValueRef<'_> {
        assert!(element < offset.elements);
        self.data.get_value_at(offset.start + element as usize)
    }

    pub fn get_first_time_idx(&self) -> Option<TimeTableIdx> {
        self.time_indices.first().cloned()
    }

    pub fn time_indices(&self) -> &[TimeTableIdx] {
        &self.time_indices
    }

    pub fn iter_changes(&self) -> impl Iterator<Item = (TimeTableIdx, SignalValueRef<'_>)> {
        SignalChangeIterator::new(self)
    }

    pub fn signal_ref(&self) -> SignalRef {
        self.idx
    }

    /// The signal as signal `idx` of another hierarchy (one that has it under another
    /// number, such as one made of two waveforms)
    pub fn set_signal_ref(&mut self, idx: SignalRef) {
        self.idx = idx;
    }

    pub(crate) fn signal_encoding(&self) -> SignalEncoding {
        self.data.signal_encoding()
    }

    pub fn max_states(&self) -> Option<States> {
        if let ChangeData::FixedLength { encoding, .. } = self.data.0
            && let FixedWidthEncoding::BitVector { max_states, .. } = encoding
        {
            Some(max_states)
        } else {
            None
        }
    }

    pub fn data(&self) -> &SignalChangeData {
        &self.data
    }

    /// Moves the signal onto another time table that has every time of its own: the change
    /// at index `i` of the old table goes to index `map[i]` of the new one.  `map` must be
    /// strictly increasing (the times keep their order).  The new table's unit is
    /// `age_mul` times finer than the old one (1: the same unit), so the age of a
    /// [RealSlope] event, counted in ticks of the table, is multiplied by it; its slope is per
    /// second and stays as it is.  Between its changes the signal is what it was: a level
    /// holds, a level and slope goes on along its line, whatever times the new table has
    /// there.
    pub fn remap_time(&mut self, map: &[TimeTableIdx], age_mul: u64) {
        for t in &mut self.time_indices {
            *t = map[*t as usize];
        }
        if age_mul == 1 {
            return;
        }
        if let ChangeData::FixedLength {
            encoding: FixedWidthEncoding::RealSlope,
            bytes,
            ..
        } = &mut self.data.0
        {
            for entry in bytes.chunks_mut(REAL_SLOPE_BYTES) {
                let at = REAL_SLOPE_BYTES - 8;
                let age = u64::from_le_bytes(entry[at..].try_into().unwrap());
                entry[at..].copy_from_slice(&age.saturating_mul(age_mul).to_le_bytes());
            }
        }
    }

    /// Replaces this signal's changes from its time table index `at` on with those of `more`
    /// from its index `more_from` on: `more`'s index `more_from + d` becomes `at + d`. For a
    /// waveform that has grown: this signal is what was loaded of the shorter run, `more` what
    /// was loaded of the part of the longer one that begins `more_from` steps before `at`, the
    /// shorter run's last step (which the longer run can have more of).
    ///
    /// The result is the signal a load of the whole longer run gives: as there, a change that
    /// repeats the value before it is dropped (a level that repeats the level before it, for
    /// real signals), and the encoding is the widest the two need (more states, a meta byte,
    /// level + slope entries) -- it stays as wide when only the changes replaced needed it.
    /// Gives false, changing nothing, when `more` is not a signal of the same kind (strings,
    /// events, reals, or bit vectors of the same width).
    pub fn append(&mut self, more: &Signal, more_from: TimeTableIdx, at: TimeTableIdx) -> bool {
        if self.signal_encoding() != more.signal_encoding() {
            return false;
        }
        // what is replaced goes
        let keep = self.time_indices.partition_point(|i| *i < at);
        if keep < self.time_indices.len() {
            self.time_indices.truncate(keep);
            match &mut self.data.0 {
                ChangeData::VariableLength(v) => v.truncate(keep),
                ChangeData::FixedLength {
                    bytes_per_entry,
                    bytes,
                    ..
                } => bytes.truncate(keep * *bytes_per_entry as usize),
            }
        }
        let start = more.time_indices.partition_point(|i| *i < more_from);
        let index = |i: TimeTableIdx| at + (i - more_from);
        // (an empty signal has no encoding of its own: a load gives one with no changes the
        // widest states)
        if start == more.time_indices.len() {
            return true;
        }
        if self.time_indices.is_empty() {
            self.time_indices = more.time_indices[start..]
                .iter()
                .map(|i| index(*i))
                .collect();
            self.data = SignalChangeData(match &more.data.0 {
                ChangeData::VariableLength(v) => ChangeData::VariableLength(v[start..].to_vec()),
                ChangeData::FixedLength {
                    encoding,
                    bytes_per_entry,
                    bytes,
                } => ChangeData::FixedLength {
                    encoding: *encoding,
                    bytes_per_entry: *bytes_per_entry,
                    bytes: bytes[start * *bytes_per_entry as usize..].to_vec(),
                },
            });
            return true;
        }
        match (&mut self.data.0, &more.data.0) {
            (ChangeData::VariableLength(ours), ChangeData::VariableLength(theirs)) => {
                for (i, v) in more.time_indices[start..].iter().zip(&theirs[start..]) {
                    if ours.last() != Some(v) {
                        ours.push(v.clone());
                        self.time_indices.push(index(*i));
                    }
                }
                true
            }
            (
                ChangeData::FixedLength {
                    encoding: ours,
                    bytes_per_entry,
                    bytes,
                },
                ChangeData::FixedLength {
                    encoding: theirs,
                    bytes: more_bytes,
                    bytes_per_entry: more_per,
                },
            ) => {
                use FixedWidthEncoding as F;
                let more_per = *more_per as usize;
                let added = more.time_indices.len() - start;
                let their_entries = &more_bytes[start * more_per..];
                let indices = &more.time_indices[start..];
                match (*ours, *theirs) {
                    (F::Event, F::Event) => {
                        self.time_indices.extend(indices.iter().map(|i| index(*i)));
                        return true;
                    }
                    (F::Real | F::RealSlope, F::Real | F::RealSlope) => {
                        // the wide form if either has a slope
                        let wide = *ours == F::RealSlope || *theirs == F::RealSlope;
                        if wide && *ours == F::Real {
                            *bytes = widen_reals(bytes);
                            *ours = F::RealSlope;
                            *bytes_per_entry = REAL_SLOPE_BYTES as u32;
                        }
                        let theirs_wide;
                        let their_entries = if wide && *theirs == F::Real {
                            theirs_wide = widen_reals(their_entries);
                            &theirs_wide[..]
                        } else {
                            their_entries
                        };
                        let per = *bytes_per_entry as usize;
                        for (i, entry) in indices.iter().zip(their_entries.chunks(per)) {
                            // a level that repeats the level before it is not a change; an
                            // entry with a slope (or an age) always is (`load_real_slopes`)
                            let level = entry[REAL_BYTES..].iter().all(|b| *b == 0);
                            let repeats =
                                level && bytes.len() >= per && bytes[bytes.len() - per..] == *entry;
                            if !repeats {
                                bytes.extend_from_slice(entry);
                                self.time_indices.push(index(*i));
                            }
                        }
                        true
                    }
                    (
                        F::BitVector {
                            max_states: our_states,
                            width,
                            ..
                        },
                        F::BitVector {
                            max_states: their_states,
                            width: their_width,
                            ..
                        },
                    ) if width == their_width => {
                        let states = States::join(our_states, their_states);
                        let (len, meta_byte) = crate::fst::get_len_and_meta(states, width);
                        let per = crate::fst::get_bytes_per_entry(len, meta_byte);
                        if states != our_states {
                            let n = self.time_indices.len();
                            *bytes =
                                crate::fst::expand_entries(our_states, states, bytes, n, width);
                            *ours = F::BitVector {
                                max_states: states,
                                width,
                                meta_byte,
                            };
                            *bytes_per_entry = per as u32;
                        }
                        let their_entries = if states == their_states {
                            std::borrow::Cow::Borrowed(their_entries)
                        } else {
                            std::borrow::Cow::Owned(crate::fst::expand_entries(
                                their_states,
                                states,
                                their_entries,
                                added,
                                width,
                            ))
                        };
                        for (i, entry) in indices.iter().zip(their_entries.chunks(per)) {
                            if bytes.len() < per || bytes[bytes.len() - per..] != *entry {
                                bytes.extend_from_slice(entry);
                                self.time_indices.push(index(*i));
                            }
                        }
                        true
                    }
                    _ => false,
                }
            }
            _ => false,
        }
    }

    /// True iff this is a real signal that holds at least one level + slope event, i.e. one
    /// whose changes can be [SignalValueRef::RealSlope]. Such a signal is not a staircase:
    /// between two changes its value moves, see [RealSlope::value_after].
    /// This is a property of how the signal is stored, it does not look at the changes.
    pub fn has_slopes(&self) -> bool {
        matches!(
            self.data.0,
            ChangeData::FixedLength {
                encoding: FixedWidthEncoding::RealSlope,
                ..
            }
        )
    }
}

/// Real entries of [REAL_BYTES] as level + slope entries of [REAL_SLOPE_BYTES]: a slope of
/// `+0.0` and an age of 0
fn widen_reals(narrow: &[u8]) -> Vec<u8> {
    let mut wide = Vec::with_capacity(narrow.len() * 3);
    for level in narrow.chunks(REAL_BYTES) {
        wide.extend_from_slice(level);
        wide.extend_from_slice(&[0; REAL_SLOPE_BYTES - REAL_BYTES]);
    }
    wide
}

pub struct SignalChangeIterator<'a> {
    signal: &'a Signal,
    offset: usize,
}

impl<'a> SignalChangeIterator<'a> {
    fn new(signal: &'a Signal) -> Self {
        Self { signal, offset: 0 }
    }
}

impl<'a> Iterator for SignalChangeIterator<'a> {
    type Item = (TimeTableIdx, SignalValueRef<'a>);

    fn next(&mut self) -> Option<Self::Item> {
        if let Some(time_idx) = self.signal.time_indices.get(self.offset) {
            let data = self.signal.data.get_value_at(self.offset);
            self.offset += 1;
            Some((*time_idx, data))
        } else {
            None
        }
    }
}

/// Finds the index that is the same or less than the needle and returns the position of it.
/// Note that `indices` needs to be sorted from smallest to largest.
/// Essentially implements a binary search!
fn find_offset_from_time_table_idx(indices: &[TimeTableIdx], needle: TimeTableIdx) -> DataOffset {
    debug_assert!(!indices.is_empty(), "empty time table");

    // find the index of a matching time
    let res = binary_search(indices, needle);
    let res_index = indices[res];

    // find start
    let mut start = res;
    while start > 0 && indices[start - 1] == res_index {
        start -= 1;
    }
    // find number of elements
    let mut elements = 1;
    while start + elements < indices.len() && indices[start + elements] == res_index {
        elements += 1;
    }

    // find next index
    let next_index = if start + elements < indices.len() {
        NonZeroTimeTableIdx::new(indices[start + elements])
    } else {
        None
    };

    DataOffset {
        start,
        elements: elements as u16,
        time_match: res_index == needle,
        next_index,
    }
}

#[inline]
fn binary_search(indices: &[TimeTableIdx], needle: TimeTableIdx) -> usize {
    debug_assert!(!indices.is_empty(), "empty time table!");
    let mut lower_idx = 0usize;
    let mut upper_idx = indices.len() - 1;
    while lower_idx <= upper_idx {
        let mid_idx = lower_idx + ((upper_idx - lower_idx) / 2);

        match indices[mid_idx].cmp(&needle) {
            std::cmp::Ordering::Less => {
                lower_idx = mid_idx + 1;
            }
            std::cmp::Ordering::Equal => {
                return mid_idx;
            }
            std::cmp::Ordering::Greater => {
                upper_idx = mid_idx - 1;
            }
        }
    }
    lower_idx - 1
}

#[derive(Debug, Eq, PartialEq, Clone)]
pub struct DataOffset {
    /// Offset of the first data value at the time requested (or earlier).
    pub start: usize,
    /// Number of elements that have the same time index. This is usually 1. Greater when there are delta cycles.
    pub elements: u16,
    /// Indicates that the offset exactly matches the time requested. If false, then we are matching an earlier time step.
    pub time_match: bool,
    /// Indicates the time table index of the next change.
    pub next_index: Option<NonZeroTimeTableIdx>,
}

#[derive(Eq, PartialEq, Clone)]
#[cfg_attr(feature = "serde1", derive(serde::Serialize, serde::Deserialize))]
pub struct SignalChangeData(ChangeData);

#[derive(Eq, PartialEq, Clone)]
#[cfg_attr(feature = "serde1", derive(serde::Serialize, serde::Deserialize))]
enum ChangeData {
    FixedLength {
        encoding: FixedWidthEncoding,
        bytes_per_entry: u32,
        bytes: Vec<u8>,
    },
    VariableLength(Vec<String>),
}

impl SignalChangeData {
    fn signal_encoding(&self) -> SignalEncoding {
        match self.0 {
            ChangeData::FixedLength { encoding, .. } => encoding.signal_encoding(),
            ChangeData::VariableLength(_) => SignalEncoding::String,
        }
    }

    #[allow(dead_code)]
    fn is_empty(&self) -> bool {
        match &self.0 {
            ChangeData::FixedLength { bytes, .. } => bytes.is_empty(),
            ChangeData::VariableLength(data) => data.is_empty(),
        }
    }
}

impl Debug for SignalChangeData {
    fn fmt(&self, f: &mut Formatter<'_>) -> std::fmt::Result {
        match &self.0 {
            ChangeData::FixedLength {
                encoding, bytes, ..
            } => {
                write!(
                    f,
                    "SignalChangeData({encoding:?}, {} data bytes)",
                    bytes.len()
                )
            }
            ChangeData::VariableLength(values) => {
                write!(f, "SignalChangeData({} strings)", values.len())
            }
        }
    }
}

impl SignalChangeData {
    pub fn get_value_at(&self, offset: usize) -> SignalValueRef<'_> {
        match &self.0 {
            ChangeData::FixedLength {
                encoding,
                bytes_per_entry,
                bytes,
            } => {
                let start = offset * (*bytes_per_entry as usize);
                let raw_data = &bytes[start..(start + (*bytes_per_entry as usize))];
                match encoding {
                    FixedWidthEncoding::Event => SignalValueRef::Event,
                    FixedWidthEncoding::BitVector {
                        max_states,
                        width,
                        meta_byte,
                    } => {
                        let data = if *meta_byte { &raw_data[1..] } else { raw_data };
                        match max_states {
                            States::Two => {
                                debug_assert!(!meta_byte);
                                // if the max state is 2, then all entries must be binary
                                SignalValueRef::bit_vec(*max_states, *width, data)
                            }
                            States::Four | States::Nine => {
                                // otherwise the actual number of states is encoded in the meta data
                                let meta_value = (raw_data[0] >> 6) & 0x3;
                                debug_assert!(
                                    States::try_from_primitive(meta_value).is_ok(),
                                    "ERROR: offset={offset}, encoding={encoding:?}, width={bytes_per_entry}, raw_data[0]={}",
                                    raw_data[0]
                                );
                                let states = States::try_from_primitive(meta_value).unwrap();
                                let num_out_bytes = states.bytes_required(*width);
                                debug_assert!(num_out_bytes <= data.len());
                                let signal_bytes = if num_out_bytes == data.len() {
                                    data
                                } else {
                                    debug_assert!(states != *max_states);
                                    &data[(data.len() - num_out_bytes)..]
                                };
                                SignalValueRef::bit_vec(states, *width, signal_bytes)
                            }
                        }
                    }
                    FixedWidthEncoding::Real => SignalValueRef::Real(Real::from_le_bytes(
                        <[u8; 8]>::try_from(raw_data).unwrap(),
                    )),
                    FixedWidthEncoding::RealSlope => {
                        let level_bytes = <[u8; 8]>::try_from(&raw_data[0..8]).unwrap();
                        let slope_bits =
                            u64::from_le_bytes(<[u8; 8]>::try_from(&raw_data[8..16]).unwrap());
                        let age =
                            u64::from_le_bytes(<[u8; 8]>::try_from(&raw_data[16..24]).unwrap());
                        let level = Real::from_le_bytes(level_bytes);
                        if slope_bits == 0 && age == 0 {
                            // a level: only a slope of +0.0 counts, not -0.0
                            SignalValueRef::Real(level)
                        } else {
                            SignalValueRef::RealSlope(RealSlope {
                                level,
                                slope: Real::from_bits(slope_bits),
                                age,
                            })
                        }
                    }
                }
            }
            ChangeData::VariableLength(strings) => SignalValueRef::String(&strings[offset]),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_sizes() {
        assert_eq!(std::mem::size_of::<SignalRef>(), 4);

        // 4 bytes for length + tag + padding
        assert_eq!(std::mem::size_of::<FixedWidthEncoding>(), 8);

        assert_eq!(std::mem::size_of::<ChangeData>(), 40);
        assert_eq!(std::mem::size_of::<Signal>(), 72);

        // since there is some empty space in the Signal struct, we can make it an option for free!
        assert_eq!(std::mem::size_of::<Option<Signal>>(), 72);
    }
}
