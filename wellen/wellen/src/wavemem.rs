// Copyright 2023-2024 The Regents of the University of California
// Copyright 2024-2026 Cornell University
// released under BSD 3-Clause License
// author: Kevin Laeufer <laeufer@cornell.edu>
//
// Fast and compact wave-form representation inspired by the FST on disk format.

use crate::Compression;
use crate::fst::{get_bytes_per_entry, get_len_and_meta, push_zeros};
use crate::hierarchy::{Hierarchy, SignalRef};
use crate::signal::{
    Bit, BitVecRef, FixedWidthEncoding, REAL_BYTES, REAL_SLOPE_BYTES, Real, Signal, SignalSource,
    SignalSourceImplementation, States, Time, TimeTableIdx, bit_char_to_num,
};
use crate::vcd::{VcdBitVecChange, decode_vcd_bit_vec_change};
use crate::{SignalEncoding, SignalValueRef, TimeTable};
use num_enum::TryFromPrimitive;
use rayon::prelude::*;
use std::borrow::Cow;
use std::cmp::Ordering;
use std::io::Read;
use std::num::NonZeroU32;

/// Holds queryable waveform data. Use the `Encoder` to generate.
pub struct Reader {
    blocks: Vec<Block>,
}

impl SignalSourceImplementation for Reader {
    fn load_signals(
        &mut self,
        ids: &[SignalRef],
        types: &[SignalEncoding],
        multi_threaded: bool,
    ) -> Vec<Signal> {
        if multi_threaded {
            ids.par_iter()
                .zip(types.par_iter())
                .map(|(id, len)| self.load_signal(*id, *len))
                .collect::<Vec<_>>()
        } else {
            ids.iter()
                .zip(types.iter())
                .map(|(id, len)| self.load_signal(*id, *len))
                .collect::<Vec<_>>()
        }
    }

    fn print_statistics(&self) {
        println!("[wavemem] size in memory: {} bytes", self.size_in_memory());
        self.print_statistics();
    }
}

impl Reader {
    pub fn size_in_memory(&self) -> usize {
        let base = std::mem::size_of::<Self>();
        let blocks = self
            .blocks
            .iter()
            .map(|b| b.size_in_memory())
            .sum::<usize>();
        base + blocks
    }

    pub fn print_statistics(&self) {
        println!("[wavemem] there are {} blocks.", self.blocks.len());
        let max_time_table_size = self
            .blocks
            .iter()
            .map(|b| b.time_table.len())
            .max()
            .unwrap();
        println!("[wavemem] the maximum time table size is {max_time_table_size}.");
        let total_data_size = self
            .blocks
            .iter()
            .map(|b| b.data.len() * std::mem::size_of::<u8>())
            .sum::<usize>();
        let total_offset_size = self
            .blocks
            .iter()
            .map(|b| b.offsets.len() * std::mem::size_of::<SignalDataOffset>())
            .sum::<usize>();
        let total_time_table_size = self
            .blocks
            .iter()
            .map(|b| b.time_table.len() * std::mem::size_of::<Time>())
            .sum::<usize>();
        println!("[wavemem] data across all blocks takes up {total_data_size} bytes.");
        println!("[wavemem] offsets across all blocks take up {total_offset_size} bytes.");
        println!(
            "[wavemem] time table data across all blocks takes up {total_time_table_size} bytes."
        );
    }

    fn collect_signal_meta_data(&self, id: SignalRef) -> SignalMetaData<'_> {
        // collect meta data for all blocks
        let mut time_idx_offset = 0;
        let mut block_meta_data = Vec::with_capacity(self.blocks.len());
        let mut prev_end_time = None;
        for block in &self.blocks {
            // adjust time index offset to take overlapping blocks into account
            let end_time = *block.time_table.last().unwrap();
            debug_assert_eq!(*block.time_table.first().unwrap(), block.start_time);
            if let Some(prev_end_time) = prev_end_time
                && block.start_time == prev_end_time
            {
                time_idx_offset -= 1;
            }
            prev_end_time = Some(end_time);

            // add block meta data
            if let Some((start_ii, data_len)) = block.get_offset_and_length(id) {
                let end_ii = start_ii + data_len;
                // uncompress if necessary
                let mut reader = std::io::Cursor::new(&block.data[start_ii..end_ii]);
                let meta_data_raw = leb128::read::unsigned(&mut reader).unwrap();
                let meta_data = SignalEncodingMetaData::decode(meta_data_raw);
                let data_block = &block.data[start_ii + reader.position() as usize..end_ii];
                block_meta_data.push((time_idx_offset, data_block, meta_data));
            }

            // increment offset for next block
            time_idx_offset += block.time_table.len() as u32;
        }

        // summarize max states accress all blocks
        let max_states = block_meta_data
            .iter()
            .map(|b| b.2.max_states)
            .reduce(States::join)
            .unwrap_or(States::Nine);
        SignalMetaData {
            max_states,
            blocks: block_meta_data,
        }
    }

    fn load_signal(&self, id: SignalRef, tpe: SignalEncoding) -> Signal {
        let meta = self.collect_signal_meta_data(id);
        load_compressed_signal(meta, id, tpe)
    }
}

pub(crate) fn load_compressed_signal(
    meta: SignalMetaData,
    id: SignalRef,
    tpe: SignalEncoding,
) -> Signal {
    let mut time_indices: Vec<TimeTableIdx> = Vec::new();
    let mut data_bytes: Vec<u8> = Vec::new();
    let mut strings: Vec<String> = Vec::new();
    // A real signal with a level + slope event in any of its blocks gets the wide form.
    let real_slopes =
        tpe == SignalEncoding::Real && meta.blocks.iter().any(|b| b.2.max_states == REAL_WIDE);
    for (time_idx_offset, data_block, meta_data) in meta.blocks {
        let data = match meta_data.compression {
            Compression::Lz4(uncompressed_len) => {
                let data = lz4_flex::decompress(data_block, uncompressed_len).unwrap();
                Cow::Owned(data)
            }
            Compression::None => Cow::Borrowed(data_block),
        };

        match tpe {
            SignalEncoding::String => {
                load_signal_strings(
                    &mut data.as_ref(),
                    time_idx_offset,
                    &mut time_indices,
                    &mut strings,
                );
            }
            SignalEncoding::BitVector(0) => {
                load_events(&mut data.as_ref(), time_idx_offset, &mut time_indices);
            }
            SignalEncoding::BitVector(signal_len) => {
                load_fixed_len_signal(
                    &mut data.as_ref(),
                    time_idx_offset,
                    signal_len,
                    meta.max_states,
                    &mut time_indices,
                    &mut data_bytes,
                    id,
                );
            }
            SignalEncoding::Real if real_slopes => {
                load_real_slopes(
                    &mut data.as_ref(),
                    time_idx_offset,
                    meta_data.max_states == REAL_WIDE,
                    &mut time_indices,
                    &mut data_bytes,
                );
            }
            SignalEncoding::Real => {
                load_reals(
                    &mut data.as_ref(),
                    time_idx_offset,
                    &mut time_indices,
                    &mut data_bytes,
                );
            }
        }
    }

    match tpe {
        SignalEncoding::String => {
            debug_assert!(data_bytes.is_empty());
            Signal::new_var_len(id, time_indices, strings)
        }
        SignalEncoding::BitVector(0) => {
            debug_assert!(data_bytes.is_empty());
            debug_assert!(strings.is_empty());
            Signal::new_fixed_len(id, time_indices, FixedWidthEncoding::Event, 0, data_bytes)
        }
        SignalEncoding::BitVector(width) => {
            debug_assert!(strings.is_empty());
            let (bytes, meta_byte) = get_len_and_meta(meta.max_states, width);
            let encoding = FixedWidthEncoding::BitVector {
                max_states: meta.max_states,
                width,
                meta_byte,
            };
            Signal::new_fixed_len(
                id,
                time_indices,
                encoding,
                get_bytes_per_entry(bytes, meta_byte) as u32,
                data_bytes,
            )
        }
        SignalEncoding::Real if real_slopes => {
            assert!(strings.is_empty());
            Signal::new_fixed_len(
                id,
                time_indices,
                FixedWidthEncoding::RealSlope,
                REAL_SLOPE_BYTES as u32,
                data_bytes,
            )
        }
        SignalEncoding::Real => {
            assert!(strings.is_empty());
            Signal::new_fixed_len(id, time_indices, FixedWidthEncoding::Real, 8, data_bytes)
        }
    }
}

/// Data about a single signal inside a Reader.
/// Only used internally by `collect_signal_meta_data`
pub(crate) struct SignalMetaData<'a> {
    pub(crate) max_states: States,
    /// For every block that contains the signal: time_idx_offset, data and meta-data
    pub(crate) blocks: Vec<(u32, &'a [u8], SignalEncodingMetaData)>,
}

/// Events do not have data, only leb128 encoded time idx deltas.
#[inline]
fn load_events(data: &mut impl Read, time_idx_offset: u32, time_indices: &mut Vec<TimeTableIdx>) {
    let mut last_time_idx = time_idx_offset;
    while let Ok(value) = leb128::read::unsigned(data) {
        let time_idx_delta = value as u32;
        last_time_idx += time_idx_delta;
        time_indices.push(last_time_idx)
    }
}

#[inline]
fn load_reals(
    data: &mut impl Read,
    time_idx_offset: u32,
    time_indices: &mut Vec<TimeTableIdx>,
    out: &mut Vec<u8>,
) {
    let mut last_time_idx = time_idx_offset;

    while let Ok(value) = leb128::read::unsigned(data) {
        let time_idx_delta = value as u32;
        last_time_idx += time_idx_delta;

        // read 8 bytes of reald
        let mut buf = vec![0u8; 8];
        data.read_exact(buf.as_mut()).unwrap();

        // check to see if the value actually changed
        let changed = if out.is_empty() {
            true
        } else {
            out[out.len() - 8..] != buf
        };
        if changed {
            out.append(&mut buf);
            time_indices.push(last_time_idx)
        }
    }
}

/// Loads one block of a real signal that has level + slope events in at least one block.
/// Every entry is [REAL_SLOPE_BYTES] long: level, slope, age.
/// `block_wide` says how this block is encoded: a narrow block holds levels only.
#[inline]
fn load_real_slopes(
    data: &mut impl Read,
    time_idx_offset: u32,
    block_wide: bool,
    time_indices: &mut Vec<TimeTableIdx>,
    out: &mut Vec<u8>,
) {
    const TAIL: std::ops::Range<usize> = REAL_BYTES..REAL_SLOPE_BYTES;
    let mut last_time_idx = time_idx_offset;

    while let Ok(value) = leb128::read::unsigned(data) {
        let time_idx_delta = value as u32;
        last_time_idx += time_idx_delta;

        // level, then slope and age if the block has them; otherwise slope +0.0 and age 0
        let mut entry = [0u8; REAL_SLOPE_BYTES];
        data.read_exact(&mut entry[..REAL_BYTES]).unwrap();
        if block_wide {
            data.read_exact(&mut entry[REAL_BYTES..2 * REAL_BYTES])
                .unwrap();
            let age = leb128::read::unsigned(data).unwrap();
            entry[2 * REAL_BYTES..].copy_from_slice(&age.to_le_bytes());
        }

        // A level that repeats the level before it is not a change, as in `load_reals`.
        // An entry with a slope (or an age) always is: it restarts the ramp at its time.
        let is_level = entry[TAIL].iter().all(|b| *b == 0);
        let repeats = is_level
            && out.len() >= REAL_SLOPE_BYTES
            && out[out.len() - REAL_SLOPE_BYTES..] == entry;
        if !repeats {
            out.extend_from_slice(&entry);
            time_indices.push(last_time_idx)
        }
    }
}

#[inline]
fn load_fixed_len_signal(
    data: &mut impl Read,
    time_idx_offset: u32,
    bits: u32,
    signal_states: States,
    time_indices: &mut Vec<TimeTableIdx>,
    out: &mut Vec<u8>,
    _signal_id: SignalRef, // for debugging
) {
    let mut last_time_idx = time_idx_offset;
    let (len, has_meta) = get_len_and_meta(signal_states, bits);
    let bytes_per_entry = get_bytes_per_entry(len, has_meta);

    while let Ok(value) = leb128::read::unsigned(data) {
        let time_idx_delta_raw = value as u32;
        // now the decoding depends on the size and whether it is two state
        let time_idx_delta = match bits {
            1 => {
                let value = Bit::new((time_idx_delta_raw & 0xf) as u8);
                // unwrap cannot fail because of prior masking
                let states = States::from_bit(value);
                let meta_data = (states as u8) << 6;
                out.push(u8::from(value) | meta_data);
                // time delta is encoded together with the value
                time_idx_delta_raw >> 4
            }
            other_len => {
                // the lower 2 bits of the time idx delta encode how many state bits are encoded in the local signal
                let local_encoding =
                    States::try_from_primitive((time_idx_delta_raw & 0x3) as u8).unwrap();
                let num_bytes = local_encoding.bytes_required(other_len);
                let mut buf = vec![0u8; num_bytes];
                data.read_exact(buf.as_mut()).unwrap();
                let (local_len, local_has_meta) = get_len_and_meta(local_encoding, bits);

                // append data
                let meta_data = (local_encoding as u8) << 6;
                if local_len == len && local_has_meta == has_meta {
                    // same meta-data location and length as the maximum
                    if has_meta {
                        out.push(meta_data);
                        out.append(&mut buf);
                    } else {
                        if meta_data > 0 {
                            debug_assert_eq!(
                                buf[0] & 0x3f,
                                buf[0],
                                "unexpected data in upper 2-bits of buf[0]={:x} {_signal_id:?} {len} {signal_states:?}",
                                buf[0]
                            );
                        }
                        out.push(meta_data | buf[0]);
                        out.extend_from_slice(&buf[1..]);
                    }
                } else {
                    // smaller encoding than the maximum
                    out.push(meta_data);
                    if has_meta {
                        push_zeros(out, len - local_len);
                    } else {
                        push_zeros(out, len - local_len - 1);
                    }
                    out.append(&mut buf);
                }
                //
                time_idx_delta_raw >> 2
            }
        };
        // see if there actually was a change and revert if there was not
        last_time_idx += time_idx_delta;
        if check_if_changed_and_truncate(bytes_per_entry, out) {
            time_indices.push(last_time_idx);
        }
    }

    debug_assert_eq!(out.len(), time_indices.len() * bytes_per_entry);
}

pub fn check_if_changed_and_truncate(bytes_per_entry: usize, out: &mut Vec<u8>) -> bool {
    let changed = if out.len() < 2 * bytes_per_entry {
        true
    } else {
        let prev_start = out.len() - 2 * bytes_per_entry;
        let new_start = out.len() - bytes_per_entry;
        out[prev_start..new_start] != out[new_start..]
    };

    if !changed {
        // remove new value
        out.truncate(out.len() - bytes_per_entry);
    }

    changed
}

#[inline]
fn load_signal_strings(
    data: &mut impl Read,
    time_idx_offset: u32,
    time_indices: &mut Vec<TimeTableIdx>,
    out: &mut Vec<String>,
) {
    let mut last_time_idx = time_idx_offset;

    while let Ok(value) = leb128::read::unsigned(data) {
        let time_idx_delta = value as u32;
        last_time_idx += time_idx_delta;

        // read variable length string
        let len = leb128::read::unsigned(data).unwrap() as usize;
        let mut buf = vec![0u8; len];
        data.read_exact(&mut buf).unwrap();
        let str_value = String::from_utf8_lossy(&buf).to_string();

        // check to see if the value actually changed
        let changed = out.last() != Some(&str_value);
        if changed {
            out.push(str_value);
            time_indices.push(last_time_idx);
        }
    }
}

/// A block that contains all value changes in a certain time segment.
/// Note that while in FST blocks can be skipped, here we only use blocks
/// in order to combine data from different threads and to compress partial data.
#[derive(Clone)]
struct Block {
    start_time: Time,
    time_table: Vec<Time>,
    /// Offsets of (potentially compressed) signal data.
    offsets: Vec<Option<SignalDataOffset>>,
    /// Data for all signals in block
    data: Vec<u8>,
}

impl Block {
    fn size_in_memory(&self) -> usize {
        let base = std::mem::size_of::<Self>();
        let time = self.time_table.len() * std::mem::size_of::<Time>();
        let offsets = self.offsets.len() * std::mem::size_of::<SignalDataOffset>();
        let data = self.data.len() * std::mem::size_of::<u8>();
        base + time + offsets + data
    }

    fn end_time(&self) -> Time {
        *self.time_table.last().unwrap()
    }

    fn get_offset_and_length(&self, id: SignalRef) -> Option<(usize, usize)> {
        let offset = {
            let offset = self.offsets[id.index()]?;
            offset.get_index()
        };
        // find the next offset or take the data len
        let next_offset = self
            .offsets
            .iter()
            .skip(id.index() + 1)
            .find(|o| o.is_some())
            .map_or(self.data.len(), |o| o.unwrap().get_index());
        Some((offset, next_offset - offset))
    }
}

/// Position of first byte of a signal in the block data.
#[derive(Debug, Clone, Copy)]
struct SignalDataOffset(NonZeroU32);

impl SignalDataOffset {
    fn new(index: usize) -> Self {
        SignalDataOffset(NonZeroU32::new((index as u32) + 1).unwrap())
    }
    fn get_index(self) -> usize {
        (self.0.get() - 1) as usize
    }
}

/// Encodes value and time changes into a compressed in-memory representation.
#[derive(Clone)]
pub struct Encoder {
    /// Time table under construction
    time_table: Vec<Time>,
    /// Signals under construction
    signals: Vec<Option<SignalEncoder>>,
    /// Tracks if there has been any new data that would require us to create another block.
    has_new_data: bool,
    /// Tracks if we are skipping a timestep because it came with an invalid time.
    skipping_time_step: bool,
    /// Finished blocks
    blocks: Vec<Block>,
}

/// Indexes the time table inside a block.
type BlockTimeIdx = u16;

impl Encoder {
    pub fn new(hierarchy: &Hierarchy) -> Self {
        let signals = hierarchy
            .ground_signal_encodings()
            .enumerate()
            .map(|(pos, maybe_enc)| maybe_enc.map(|enc| SignalEncoder::new(enc, pos)))
            .collect();

        Encoder {
            time_table: Vec::default(),
            signals,
            has_new_data: false,
            skipping_time_step: false,
            blocks: Vec::default(),
        }
    }

    pub fn time_change(&mut self, time: u64) {
        // sanity check to make sure that time is increasing
        if let Some(prev_time) = self.time_table.last() {
            match prev_time.cmp(&time) {
                Ordering::Equal => {
                    return; // ignore calls to time_change that do not actually change anything
                }
                Ordering::Greater => {
                    println!(
                        "WARN: time decreased from {} to {}. Skipping!",
                        *prev_time, time
                    );
                    self.skipping_time_step = true;
                    return;
                }
                Ordering::Less => {
                    // this is the normal situation where we actually increment the time
                }
            }
        }
        // if we run out of time indices => start a new block
        if self.time_table.len() >= BlockTimeIdx::MAX as usize {
            self.finish_block();
        }
        self.time_table.push(time);
        self.has_new_data = true;
        self.skipping_time_step = false;
    }

    /// Call with an unaltered VCD value.
    pub fn vcd_value_change(&mut self, id: u64, value: &[u8]) {
        debug_assert!(
            !self.time_table.is_empty(),
            "We need a call to time_change first!"
        );
        if !self.skipping_time_step {
            let time_idx = (self.time_table.len() - 1) as TimeTableIdx;
            self.signals[id as usize]
                .as_mut()
                .unwrap()
                .add_vcd_change(time_idx, value);
            self.has_new_data = true;
        }
    }

    /// Call with a value that is already encoded in our internal format.
    /// This is mostly used by the GHW backend.
    pub fn raw_value_change(&mut self, id: SignalRef, value: &[u8], states: States) {
        debug_assert!(
            !self.time_table.is_empty(),
            "We need a call to time_change first!"
        );
        if !self.skipping_time_step {
            let time_idx = (self.time_table.len() - 1) as TimeTableIdx;
            let signal = &mut self.signals[id.index()].as_mut().unwrap();
            if let SignalEncoding::BitVector(width) = signal.tpe {
                // sometimes we might include some leading bytes that are not necessary
                let required_bytes = states.bytes_required(width);
                debug_assert!(value.len() >= required_bytes);
                let value = &value[(value.len() - required_bytes)..];

                signal.add_n_bit_change(time_idx, BitVecRef::new(states, width, value));
                self.has_new_data = true;
            }
        }
    }

    pub fn real_change(&mut self, id: SignalRef, value: f64) {
        assert!(
            !self.time_table.is_empty(),
            "We need a call to time_change first!"
        );
        if !self.skipping_time_step {
            let time_idx = (self.time_table.len() - 1) as TimeTableIdx;
            self.signals[id.index()]
                .as_mut()
                .unwrap()
                .add_real_change(time_idx, value);
            self.has_new_data = true;
        }
    }

    /// A level + slope event of a real signal, see [crate::RealSlope].
    /// A slope of `+0.0` with an age of 0 is a level and the same as [Self::real_change].
    pub fn real_slope_change(&mut self, id: SignalRef, level: f64, slope: f64, age: Time) {
        assert!(
            !self.time_table.is_empty(),
            "We need a call to time_change first!"
        );
        if !self.skipping_time_step {
            let time_idx = (self.time_table.len() - 1) as TimeTableIdx;
            self.signals[id.index()]
                .as_mut()
                .unwrap()
                .add_real_slope_change(time_idx, level, slope, age);
            self.has_new_data = true;
        }
    }

    pub fn finish(mut self) -> (SignalSource, TimeTable) {
        // ensure that we have no open blocks
        self.finish_block();
        // create a new reader with the blocks that we have
        let reader = Reader {
            blocks: self.blocks,
        };
        let time_table = Self::combine_time_tables(&reader.blocks);
        (SignalSource::new(Box::new(reader)), time_table)
    }
    fn combine_time_tables(blocks: &[Block]) -> TimeTable {
        // create a combined time table from all blocks
        let max_len = blocks.iter().map(|b| b.time_table.len()).sum::<usize>();
        let mut table = Vec::with_capacity(max_len);
        let mut prev_end_time = None;
        for block in blocks {
            if let Some(prev_end_time) = prev_end_time {
                let start_time = block.time_table[0];
                debug_assert!(prev_end_time <= start_time);
                if prev_end_time == start_time {
                    // avoid duplicate entries for overlapping time tables
                    table.extend_from_slice(&block.time_table[1..]);
                } else {
                    table.extend_from_slice(&block.time_table);
                }
            } else {
                table.extend_from_slice(&block.time_table);
            }
            prev_end_time = Some(*block.time_table.last().unwrap());
        }
        table
    }

    // appends the contents of the other encoder to this one
    pub fn append(&mut self, mut other: Encoder) {
        // ensure that we have no open blocks
        self.finish_block();
        debug_assert!(!self.blocks.is_empty(), "cannot append to an empty encoder");
        debug_assert_eq!(
            self.time_table.len(),
            1,
            "should have started a new time table"
        );
        // ensure that the other encoder is also done
        other.finish_block();

        // if the other encoder has no blocks, there is nothing for us to do
        if let Some(other_first_block) = other.blocks.first() {
            // make sure the timeline fits
            let us_end_time = self.blocks.last().unwrap().end_time();
            let other_start = other_first_block.start_time;
            debug_assert_eq!(
                other_first_block.start_time,
                other_first_block.time_table[0]
            );
            debug_assert!(
                us_end_time <= other_start,
                "Can only append encoders in chronological order!"
            );
            // append all blocks from the other encoder
            self.blocks.append(&mut other.blocks);
        }
    }

    fn finish_block(&mut self) {
        if !self.has_new_data {
            return; // nothing to do!
        }
        let signal_count = self.signals.len();
        let mut offsets = Vec::with_capacity(signal_count);
        let mut data: Vec<u8> = Vec::with_capacity(128);
        for signal in &mut self.signals {
            if let Some(signal) = signal {
                if let Some((mut signal_data, is_compressed)) = signal.finish() {
                    let offset = SignalDataOffset::new(data.len());
                    offsets.push(Some(offset));
                    let meta_data = is_compressed.encode();
                    leb128::write::unsigned(&mut data, meta_data).unwrap();
                    data.append(&mut signal_data);
                } else {
                    offsets.push(None);
                }
            } else {
                offsets.push(None)
            }
        }
        let start_time = *self.time_table.first().unwrap();
        // the next block might continue the time step
        let end_time = *self.time_table.last().unwrap();
        let new_time_table = vec![end_time];
        let mut time_table = std::mem::replace(&mut self.time_table, new_time_table);
        time_table.shrink_to_fit();
        offsets.shrink_to_fit();
        data.shrink_to_fit();
        let block = Block {
            start_time,
            time_table,
            offsets,
            data,
        };
        self.blocks.push(block);
        self.has_new_data = false;
    }
}

#[derive(Debug, Clone, PartialEq)]
#[cfg_attr(feature = "serde1", derive(serde::Serialize, serde::Deserialize))]
pub(crate) struct SignalEncodingMetaData {
    pub(crate) compression: Compression,
    pub(crate) max_states: States,
}

/// We divide the decompressed size by this number and round up.
/// This is OK, since it will just make us allocate a slightly too larger buffer.
const SIGNAL_DECOMPRESSED_LEN_DIV: u32 = 32;

impl SignalEncodingMetaData {
    fn uncompressed(max_states: States) -> Self {
        SignalEncodingMetaData {
            compression: Compression::None,
            max_states,
        }
    }

    fn compressed(max_states: States, uncompressed_len: usize) -> Self {
        // turn the length into a value that we can actually encode
        let uncompressed_len_approx = (uncompressed_len as u32)
            .div_ceil(SIGNAL_DECOMPRESSED_LEN_DIV)
            * SIGNAL_DECOMPRESSED_LEN_DIV;
        SignalEncodingMetaData {
            compression: Compression::Lz4(uncompressed_len_approx as usize),
            max_states,
        }
    }

    fn decode(data: u64) -> Self {
        let max_states = States::try_from_primitive((data & 3) as u8).unwrap();
        let is_compressed = (data >> 2) & 1 == 1;
        let compression = if is_compressed {
            let decompressed_len_bits = ((data >> 3) & u64::from(u32::MAX)) as u32;
            let decompressed_len = decompressed_len_bits * SIGNAL_DECOMPRESSED_LEN_DIV;
            Compression::Lz4(decompressed_len as usize)
        } else {
            Compression::None
        };
        SignalEncodingMetaData {
            compression,
            max_states,
        }
    }
    fn encode(&self) -> u64 {
        match &self.compression {
            Compression::Lz4(decompressed_len) => {
                let decompressed_len_bits =
                    ((*decompressed_len) as u32).div_ceil(SIGNAL_DECOMPRESSED_LEN_DIV);

                (u64::from(decompressed_len_bits) << 3) | (1 << 2) | (self.max_states as u64)
            }
            Compression::None => self.max_states as u64,
        }
    }
}

/// A real signal has no states. The two bits that hold `max_states` in a block's meta-data are
/// always [States::Two] for the data that VCD, FST and GHW files make. This value in their
/// place marks a block in which the signal has level + slope events: each change is then
/// `leb128(time idx delta)`, level (8 bytes), slope (8 bytes), `leb128(age)` instead of
/// `leb128(time idx delta)`, level (8 bytes).
const REAL_WIDE: States = States::Four;

/// What follows the level of a plain level in a wide block: a slope of `+0.0` and `leb128(0)`.
const REAL_WIDE_LEVEL_TAIL: [u8; REAL_BYTES + 1] = [0; REAL_BYTES + 1];

/// Encodes changes for a single signal.
#[derive(Debug, Clone)]
struct SignalEncoder {
    data: Vec<u8>,
    tpe: SignalEncoding,
    prev_time_idx: TimeTableIdx,
    max_states: States,
    /// Real signals only: the data of the block under construction is in the wide form,
    /// because it has at least one level + slope event. See [REAL_WIDE].
    real_wide: bool,
    /// Same as the index of this encoder in a Vec<_>. Used for debugging purposes.
    #[allow(unused)]
    signal_idx: u32,
}

impl SignalEncoder {
    fn new(tpe: SignalEncoding, pos: usize) -> Self {
        SignalEncoder {
            data: Vec::default(),
            tpe,
            prev_time_idx: 0,
            max_states: States::Two, // we start out assuming we are dealing with a two state signal
            real_wide: false,
            signal_idx: pos as u32,
        }
    }
}

/// Minimum number of bytes for a signal to warrant an attempt at LZ4 compression.
const MIN_SIZE_TO_COMPRESS: usize = 32;
/// Flag to turn off compression.
const SKIP_COMPRESSION: bool = false;

impl SignalEncoder {
    /// Adds a 2, 4 or 9-value change that has already been converted into our internal format.
    fn add_n_bit_change(&mut self, time_index: TimeTableIdx, value: BitVecRef<'_>) {
        let time_idx_delta = time_index - self.prev_time_idx;
        self.max_states = States::join(self.max_states, value.states());
        if let SignalEncoding::BitVector(len) = self.tpe {
            debug_assert_eq!(len, value.width());
        } else {
            unreachable!(
                "Cannot call add_n_bit_change on signal of type: {:?}",
                self.tpe
            );
        }

        if value.width() == 1 {
            let write_value = (u64::from(time_idx_delta) << 4) + u64::from(value.get_bit(0));
            leb128::write::unsigned(&mut self.data, write_value).unwrap();
        } else {
            // we automatically compress the signal to its minimum states encoding
            let min_states = value.find_min_states();

            // write time and meta data
            let time_and_meta = u64::from(time_idx_delta) << 2 | (min_states as u64);
            leb128::write::unsigned(&mut self.data, time_and_meta).unwrap();
            let data_start_index = self.data.len();
            if min_states == value.states() {
                // values are already minimal
                value.append_to_vec(&mut self.data);
            } else {
                // we need to compress the representation
                compress_state_representation(value, min_states, &mut self.data);
            }

            // when debugging: make sure the leading bits are 0
            if cfg!(debug_assertions) {
                debug_assert!(
                    self.data.len() > data_start_index,
                    "No data was added! (value.width={})",
                    value.width()
                );
                let first_byte = self.data[data_start_index];
                let first_byte_mask = min_states.first_byte_mask(value.width());
                debug_assert_eq!(
                    first_byte & first_byte_mask,
                    first_byte,
                    "{first_byte:x} & {first_byte_mask:x} {} {min_states:?}\n{value:?}",
                    value.width()
                );
            }
        }

        // update time index to calculate next delta
        self.prev_time_idx = time_index;
    }

    fn add_real_change(&mut self, time_index: TimeTableIdx, value: f64) {
        let time_idx_delta = time_index - self.prev_time_idx;
        // write var-length time index + fixed little endian float bytes
        leb128::write::unsigned(&mut self.data, u64::from(time_idx_delta)).unwrap();
        self.data.extend_from_slice(&value.to_le_bytes());
        if self.real_wide {
            self.data.extend_from_slice(&REAL_WIDE_LEVEL_TAIL);
        }
        // update time index to calculate next delta
        self.prev_time_idx = time_index;
    }

    /// Adds a level + slope event to a real signal. The f64 bits are stored as given.
    fn add_real_slope_change(
        &mut self,
        time_index: TimeTableIdx,
        level: f64,
        slope: f64,
        age: Time,
    ) {
        debug_assert_eq!(
            self.tpe,
            SignalEncoding::Real,
            "Cannot call add_real_slope_change on signal of type: {:?}",
            self.tpe
        );
        // Only a slope of +0.0 makes a level: -0.0 and NaN are slopes.
        if slope.to_bits() == 0 && age == 0 {
            return self.add_real_change(time_index, level);
        }
        if !self.real_wide {
            self.widen_reals();
        }
        let time_idx_delta = time_index - self.prev_time_idx;
        leb128::write::unsigned(&mut self.data, u64::from(time_idx_delta)).unwrap();
        self.data.extend_from_slice(&level.to_le_bytes());
        self.data.extend_from_slice(&slope.to_le_bytes());
        leb128::write::unsigned(&mut self.data, age).unwrap();
        // update time index to calculate next delta
        self.prev_time_idx = time_index;
    }

    /// Re-encodes the levels that the block under construction already holds to the wide form.
    fn widen_reals(&mut self) {
        debug_assert!(!self.real_wide);
        let narrow = std::mem::take(&mut self.data);
        let mut wide = Vec::with_capacity(narrow.len() * 2 + 32);
        let mut rest = narrow.as_slice();
        while !rest.is_empty() {
            // the leb128 encoded time idx delta ends with the first byte without the top bit
            let delta_len = rest.iter().position(|b| b & 0x80 == 0).unwrap() + 1;
            let (delta_and_level, others) = rest.split_at(delta_len + REAL_BYTES);
            wide.extend_from_slice(delta_and_level);
            wide.extend_from_slice(&REAL_WIDE_LEVEL_TAIL);
            rest = others;
        }
        self.data = wide;
        self.real_wide = true;
    }

    fn add_str_change(&mut self, time_index: TimeTableIdx, value: &str) {
        let time_idx_delta = time_index - self.prev_time_idx;

        // string: var-length time index + var-len length + content
        leb128::write::unsigned(&mut self.data, u64::from(time_idx_delta)).unwrap();
        leb128::write::unsigned(&mut self.data, value.len() as u64).unwrap();
        self.data.extend_from_slice(value.as_bytes());

        // update time index to calculate next delta
        self.prev_time_idx = time_index;
    }

    fn add_event(&mut self, time_index: TimeTableIdx) {
        // just write down the time idx delta
        let time_idx_delta = time_index - self.prev_time_idx;
        leb128::write::unsigned(&mut self.data, u64::from(time_idx_delta)).unwrap();

        // update time index to calculate next delta
        self.prev_time_idx = time_index;
    }

    /// Adds a change from a VCD string.
    fn add_vcd_change(&mut self, time_index: TimeTableIdx, value: &[u8]) {
        let time_idx_delta = time_index - self.prev_time_idx;
        match self.tpe {
            SignalEncoding::BitVector(0) => {
                debug_assert!(
                    value.len() <= 1,
                    "event changes carry no value, or a 1-bit value"
                );
                // just write down the time idx delta
                leb128::write::unsigned(&mut self.data, u64::from(time_idx_delta)).unwrap();
            }
            SignalEncoding::BitVector(len) => {
                let (data, states) = decode_vcd_bit_vec_change(len, value);
                self.max_states = States::join(self.max_states, states);

                match data {
                    VcdBitVecChange::SingleBit(bit_value) => {
                        let write_value = (u64::from(time_idx_delta) << 4) + u64::from(bit_value);
                        leb128::write::unsigned(&mut self.data, write_value).unwrap();
                    }
                    VcdBitVecChange::MultiBit(data_to_write) => {
                        // write time delta + num-states meta-data
                        let time_and_meta = u64::from(time_idx_delta) << 2 | (states as u64);
                        leb128::write::unsigned(&mut self.data, time_and_meta).unwrap();
                        write_n_state_from_ascii(
                            states,
                            &data_to_write,
                            |data| self.data.push(data),
                            None,
                        );
                    }
                }
            }
            SignalEncoding::String => {
                assert!(
                    matches!(value[0], b's' | b'S'),
                    "expected a string, not {}",
                    String::from_utf8_lossy(value)
                );
                // string: var-length time index + var-len length + content
                leb128::write::unsigned(&mut self.data, u64::from(time_idx_delta)).unwrap();
                leb128::write::unsigned(&mut self.data, (value.len() - 1) as u64).unwrap();
                self.data.extend_from_slice(&value[1..]);
            }
            SignalEncoding::Real => {
                assert!(
                    matches!(value[0], b'r' | b'R'),
                    "expected a real, not {}",
                    String::from_utf8_lossy(value)
                );
                // parse float
                let float_value: Real = std::str::from_utf8(&value[1..])
                    .unwrap()
                    .parse::<Real>()
                    .unwrap();
                // write var-length time index + fixed little endian float bytes
                leb128::write::unsigned(&mut self.data, u64::from(time_idx_delta)).unwrap();
                self.data.extend_from_slice(&float_value.to_le_bytes());
                if self.real_wide {
                    self.data.extend_from_slice(&REAL_WIDE_LEVEL_TAIL);
                }
            }
        }
        self.prev_time_idx = time_index;
    }

    /// generic value change
    fn add_value_change(&mut self, time_index: TimeTableIdx, value: SignalValueRef) {
        match value {
            SignalValueRef::Event => self.add_event(time_index),
            SignalValueRef::BitVec(data) => self.add_n_bit_change(time_index, data),
            SignalValueRef::String(data) => self.add_str_change(time_index, data),
            SignalValueRef::Real(data) => self.add_real_change(time_index, data),
            SignalValueRef::RealSlope(data) => {
                self.add_real_slope_change(time_index, data.level, data.slope, data.age)
            }
        }
    }

    /// returns a compressed signal representation
    fn finish(&mut self) -> Option<(Vec<u8>, SignalEncodingMetaData)> {
        // reset time index for the next block
        self.prev_time_idx = 0;

        // no updates
        if self.data.is_empty() {
            return None;
        }
        // replace data, the actual meta data stays the same
        let data = std::mem::take(&mut self.data);
        // ... except for the wide form of a real signal, which is a property of one block
        let max_states = if std::mem::take(&mut self.real_wide) {
            REAL_WIDE
        } else {
            self.max_states
        };

        // is there so little data that compression does not make sense?
        if data.len() < MIN_SIZE_TO_COMPRESS || SKIP_COMPRESSION {
            return Some((data, SignalEncodingMetaData::uncompressed(max_states)));
        }
        // attempt a compression
        let compressed = lz4_flex::compress(&data);
        if (compressed.len() + 1) >= data.len() {
            Some((data, SignalEncodingMetaData::uncompressed(max_states)))
        } else {
            Some((
                compressed,
                SignalEncodingMetaData::compressed(max_states, data.len()),
            ))
        }
    }
}

/// Compress a Signal by replaying all changes on our SignalEncoder.
pub(crate) fn compress_signal(signal: &Signal) -> Option<(Vec<u8>, SignalEncodingMetaData)> {
    let mut enc = SignalEncoder::new(signal.signal_encoding(), signal.signal_ref().index());
    for (time, value) in signal.iter_changes() {
        enc.add_value_change(time, value);
    }
    enc.finish()
}

/// Compresses a 4-state value into a 2-state value or a 9-state into a 4- or 2-state value.
/// This is only possible, if each bit fits into the smaller state representation.
fn compress_state_representation(value: BitVecRef, out_states: States, out: &mut Vec<u8>) {
    debug_assert!(value.states().bits_in_a_byte() < out_states.bits_in_a_byte());
    let mut working_byte = 0u8;
    for (bit, bit_pos) in value.iter_msb_to_lsb().zip((0..value.width()).rev()) {
        debug_assert!(
            u8::from(bit) <= out_states.mask(),
            "{bit:?} does not fit into {out_states:?}"
        );
        working_byte = (working_byte << out_states.bits()) + u8::from(bit);
        if bit_pos % out_states.bits_in_a_byte() == 0 {
            out.push(working_byte);
            working_byte = 0;
        }
    }
}

#[inline]
pub fn write_n_state_from_ascii(
    states: States,
    value: &[u8],
    mut data_push: impl FnMut(u8),
    meta_data: Option<u8>,
) {
    let states_bits = states.bits();
    debug_assert!(states_bits == 1 || states_bits == 2 || states_bits == 4);
    let bits = value.len() as u32 * states_bits;
    let bit_values = value.iter().map(|b| bit_char_to_num(*b).unwrap());
    let mut working_byte = 0u8;
    let mut first_push = true;
    for (ii, value) in bit_values.enumerate() {
        let bit_id = bits - (ii as u32 * states_bits) - states_bits;
        working_byte = (working_byte << states_bits) + u8::from(value);
        // Is there old data to push?
        // we use the bit_id here instead of just testing ii % bits_in_a_byte == 0
        // because for e.g. a 7-bit signal, the push needs to happen after 3 iterations!
        if bit_id.is_multiple_of(8) {
            // this allows us to add some meta-data to the first byte.
            if let Some(meta_data) = meta_data {
                debug_assert_eq!(meta_data & (0b11 << 6), meta_data);
                if first_push {
                    first_push = false;
                    working_byte |= meta_data;
                }
            }
            data_push(working_byte);
            working_byte = 0;
        }
    }
}

/// What a checked call of the [`Encoder`](PublicEncoder) refuses.
#[derive(Debug, thiserror::Error, PartialEq)]
pub enum EncodeError {
    /// There has to be a call to `time_change` before the first value.
    #[error("no time step yet")]
    NoTimeStep,
    #[error("signal {0:?} is not in the hierarchy")]
    UnknownSignal(SignalRef),
    /// The call is for another kind of signal than the hierarchy declares.
    #[error("signal {0:?} is {1:?}")]
    WrongKind(SignalRef, SignalEncoding),
    #[error("malformed value for signal {0:?}: {1}")]
    Malformed(SignalRef, String),
    /// An event cannot have begun before time 0.
    #[error("age {1} is before time 0 for signal {0:?}")]
    BadAge(SignalRef, Time),
}

/// Checks a VCD value token for a signal of the given kind. `Ok` means that
/// `SignalEncoder::add_vcd_change` will not panic on it.
fn check_vcd_value(tpe: SignalEncoding, value: &[u8]) -> std::result::Result<(), String> {
    let shown = || String::from_utf8_lossy(value).into_owned();
    match tpe {
        SignalEncoding::BitVector(0) => {
            if value.len() > 1 {
                return Err(format!(
                    "an event takes no value or a single character, not {:?}",
                    shown()
                ));
            }
        }
        SignalEncoding::BitVector(1) => {
            // as `decode_vcd_bit_vec_change`: only the last character counts,
            // an empty value and a lone `b` are a zero
            match value.last() {
                None | Some(b'b') => {}
                Some(c) => {
                    if bit_char_to_num(*c).is_none() {
                        return Err(format!("{:?} is not a bit", shown()));
                    }
                }
            }
        }
        SignalEncoding::BitVector(bits) => {
            // as `decode_vcd_bit_vec_change`: an optional `b`, then an optional `0b`
            let digits = match value.first() {
                None => return Err("empty value for a bit vector".to_string()),
                Some(b'b' | b'B') => &value[1..],
                Some(_) => value,
            };
            let digits = if digits.len() > 2 && &digits[0..2] == b"0b" {
                &digits[2..]
            } else {
                digits
            };
            if States::from_ascii(digits).is_none() {
                return Err(format!("{:?} has a character that is not a bit", shown()));
            }
            let bits = bits as usize;
            if digits.len() > bits {
                return Err(format!(
                    "{:?} has {} bits, the signal has {bits}",
                    shown(),
                    digits.len()
                ));
            }
            // a shorter value is extended, which takes a 0, 1, x or z in front
            if digits.len() < bits
                && !matches!(
                    digits.first(),
                    Some(b'0' | b'1' | b'x' | b'X' | b'z' | b'Z')
                )
            {
                return Err(format!(
                    "{:?} has {} bits and cannot be extended to {bits}",
                    shown(),
                    digits.len()
                ));
            }
        }
        SignalEncoding::String => {
            if !matches!(value.first(), Some(b's' | b'S')) {
                return Err(format!("expected a string (s...), not {:?}", shown()));
            }
        }
        SignalEncoding::Real => {
            parse_vcd_real(value)?;
        }
    }
    Ok(())
}

/// Parses the VCD value token of a real: `r` or `R`, then a number in Rust's float syntax.
fn parse_vcd_real(value: &[u8]) -> std::result::Result<Real, String> {
    let shown = || String::from_utf8_lossy(value).into_owned();
    if !matches!(value.first(), Some(b'r' | b'R')) {
        return Err(format!("expected a real (r...), not {:?}", shown()));
    }
    let digits =
        std::str::from_utf8(&value[1..]).map_err(|_| format!("{:?} is not UTF-8", shown()))?;
    digits
        .parse::<Real>()
        .map_err(|_| format!("{:?} is not a number", shown()))
}

/// Allows construction of a [[SignalSource]]
/// Note: this struct wraps a more powerful internal version in order to provide a simpler API.
pub struct PublicEncoder {
    e: Encoder,
}

impl PublicEncoder {
    pub fn new(h: &Hierarchy) -> Self {
        let e = Encoder::new(h);
        Self { e }
    }

    pub fn time_change(&mut self, time: u64) {
        self.e.time_change(time);
    }

    /// Adds a change from an unaltered VCD value token (`1`, `b0101`, `r1.5`, `sidle`).
    ///
    /// Panics when `signal` is not in the hierarchy or `value` is malformed for the kind of
    /// signal it is. Use [Self::try_vcd_value_change] for values that are not known to be good.
    pub fn vcd_value_change(&mut self, signal: SignalRef, value: &[u8]) {
        self.e.vcd_value_change(signal.index() as u64, value);
    }

    /// Like [Self::vcd_value_change], but reports what is wrong instead of panicking: no time
    /// step yet, a signal that is not in the hierarchy, a value that does not start with the
    /// letter of the signal's kind (`r`/`R` for a real, `s`/`S` for a string), a real that is
    /// not UTF-8 or not a number, a bit vector with a character that is not a bit or with more
    /// bits than the signal has. Nothing is stored when it returns an error.
    /// The value is also checked in a time step that is dropped because its time went
    /// backwards.
    pub fn try_vcd_value_change(
        &mut self,
        signal: SignalRef,
        value: &[u8],
    ) -> std::result::Result<(), EncodeError> {
        let tpe = self.check_signal(signal)?;
        if tpe == SignalEncoding::Real {
            // parsed once, here
            let parsed = parse_vcd_real(value).map_err(|e| EncodeError::Malformed(signal, e))?;
            self.e.real_change(signal, parsed);
        } else {
            check_vcd_value(tpe, value).map_err(|e| EncodeError::Malformed(signal, e))?;
            self.e.vcd_value_change(signal.index() as u64, value);
        }
        Ok(())
    }

    /// Adds a level to a real signal: from the current time on, the value is `value`.
    /// The bits of `value` are stored as given, a NaN keeps its payload and `-0.0` its sign.
    /// (Two equal levels in a row read back as one change, as for every kind of signal.)
    pub fn real_change(
        &mut self,
        signal: SignalRef,
        value: f64,
    ) -> std::result::Result<(), EncodeError> {
        self.check_real_signal(signal)?;
        self.e.real_change(signal, value);
        Ok(())
    }

    /// Adds a level + slope event to a real signal: from the current time on, the value is
    /// `level + slope * seconds since the current time`, see [crate::RealSlope::value_after].
    /// `slope` is per second, whatever the timescale of the hierarchy is.
    /// The bits of both numbers are stored as given. A slope of `+0.0` is a level and the same
    /// as [Self::real_change]; `-0.0` and NaN are slopes.
    pub fn real_slope_change(
        &mut self,
        signal: SignalRef,
        level: f64,
        slope: f64,
    ) -> std::result::Result<(), EncodeError> {
        self.real_slope_change_aged(signal, level, slope, 0)
    }

    /// Like [Self::real_slope_change] for an event that began `age` time table ticks before
    /// the current time, where it had the value `level`. This is how a signal is picked up in
    /// the middle of a ramp without changing the numbers of the event.
    /// `age` cannot be more than the current time.
    /// (In a time step that is dropped because its time went backwards, nothing is stored
    /// and no age is refused.)
    pub fn real_slope_change_aged(
        &mut self,
        signal: SignalRef,
        level: f64,
        slope: f64,
        age: Time,
    ) -> std::result::Result<(), EncodeError> {
        self.check_real_signal(signal)?;
        if self.e.skipping_time_step {
            // this time step is dropped (its time went backwards), as in `vcd_value_change`
            return Ok(());
        }
        // cannot fail: `check_real_signal` has seen a time step
        let now = *self.e.time_table.last().unwrap();
        if age > now {
            return Err(EncodeError::BadAge(signal, age));
        }
        self.e.real_slope_change(signal, level, slope, age);
        Ok(())
    }

    /// The kind of a signal that values can be added to.
    fn check_signal(&self, signal: SignalRef) -> std::result::Result<SignalEncoding, EncodeError> {
        if self.e.time_table.is_empty() {
            return Err(EncodeError::NoTimeStep);
        }
        match self.e.signals.get(signal.index()) {
            Some(Some(encoder)) => Ok(encoder.tpe),
            // not declared, or derived from other signals
            _ => Err(EncodeError::UnknownSignal(signal)),
        }
    }

    fn check_real_signal(&self, signal: SignalRef) -> std::result::Result<(), EncodeError> {
        match self.check_signal(signal)? {
            SignalEncoding::Real => Ok(()),
            other => Err(EncodeError::WrongKind(signal, other)),
        }
    }

    pub fn snapshot(&self) -> (SignalSource, TimeTable) {
        let snapshot = self.e.clone();
        snapshot.finish()
    }

    pub fn finish(self) -> (SignalSource, TimeTable) {
        self.e.finish()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_meta_data_encoding() {
        do_test_meta_data_round_trip(SignalEncodingMetaData::uncompressed(States::Two));
        do_test_meta_data_round_trip(SignalEncodingMetaData::uncompressed(States::Four));
        do_test_meta_data_round_trip(SignalEncodingMetaData::uncompressed(States::Nine));
        do_test_meta_data_round_trip(SignalEncodingMetaData::compressed(States::Two, 12345));
        do_test_meta_data_round_trip(SignalEncodingMetaData::compressed(States::Four, 12345));
        do_test_meta_data_round_trip(SignalEncodingMetaData::compressed(States::Nine, 12345));
    }

    fn do_test_meta_data_round_trip(data: SignalEncodingMetaData) {
        let encoded = data.encode();
        let decoded = SignalEncodingMetaData::decode(encoded);
        assert_eq!(data, decoded);
        assert_eq!(encoded, decoded.encode())
    }

    #[test]
    fn test_try_write_4_state() {
        // write all ones
        do_test_try_write_4_state(b"1111".as_slice(), Some([0b01010101].as_slice()), true);
        do_test_try_write_4_state(
            b"11111".as_slice(),
            Some([0b01, 0b01010101].as_slice()),
            true,
        );
        do_test_try_write_4_state(
            b"111111".as_slice(),
            Some([0b0101, 0b01010101].as_slice()),
            true,
        );
        do_test_try_write_4_state(
            b"111111".as_slice(),
            Some([0b0101, 0b01010101].as_slice()),
            true,
        );
        do_test_try_write_4_state(
            b"1111111".as_slice(),
            Some([0b010101, 0b01010101].as_slice()),
            true,
        );
        do_test_try_write_4_state(
            b"11111111".as_slice(),
            Some([0b01010101, 0b01010101].as_slice()),
            true,
        );
        // write some zeros, including leading zeros
        do_test_try_write_4_state(
            b"011111111".as_slice(),
            Some([0, 0b01010101, 0b01010101].as_slice()),
            true,
        );
        do_test_try_write_4_state(
            b"1011001".as_slice(),
            Some([0b010001, 0b01000001].as_slice()),
            true,
        );
        // write some X/Z
        do_test_try_write_4_state(b"xz01".as_slice(), Some([0b10110001].as_slice()), false);

        // write a long value
        do_test_try_write_4_state(
            b"000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000001100010000001110110011".as_slice(),
           Some([0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0b0101, 0b01, 0, 0b0101, 0b01000101, 0b0101].as_slice()),
           true,
        );
    }

    fn do_test_try_write_4_state(value: &[u8], expected: Option<&[u8]>, is_two_state: bool) {
        let mut out = vec![5u8, 7u8];
        let out_starting_len = out.len();
        let identified_state = States::from_ascii(value).unwrap();
        if is_two_state {
            assert_eq!(identified_state, States::Two);
        }
        write_n_state_from_ascii(States::Four, value, |data| out.push(data), None);
        match expected {
            None => {}
            Some(expect) => {
                assert_eq!(&out[out_starting_len..], expect);
            }
        }
    }

    use proptest::prelude::*;

    fn convert_to_bits(states: States, chars: &str) -> Vec<u8> {
        let mut out = Vec::new();
        write_n_state_from_ascii(states, chars.as_bytes(), |data| out.push(data), None);
        out
    }

    fn do_test_compress(value: String, max_states: States) {
        let min_states = States::from_ascii(value.as_bytes()).unwrap();
        let bits = value.len() as u32;
        // convert string to bit vector
        let max_value_bytes = convert_to_bits(max_states, &value);
        let max_value = BitVecRef::new(max_states, bits, &max_value_bytes);
        // compress
        let mut out = Vec::new();
        compress_state_representation(max_value, min_states, &mut out);
        // check
        let direct_conversion = convert_to_bits(min_states, &value);
        assert_eq!(
            direct_conversion, out,
            "{value} - write_n_states -> {max_value:?} - compress -> {out:?} != {direct_conversion:?}"
        );
    }

    // ---- real signals: levels and level + slope events ----

    use crate::{HierarchyBuilder, ScopeType, Timescale, TimescaleUnit, VarDirection, VarType};

    /// One real, one single bit, one 9-bit vector, one string, one event.
    fn mixed_hierarchy() -> (Hierarchy, [SignalRef; 5]) {
        let mut builder =
            HierarchyBuilder::new(Timescale::new(1, TimescaleUnit::FemtoSeconds), None, None);
        builder.push_scope("top", ScopeType::Module, None);
        let mut var = |name: &str, tpe: VarType, enc: SignalEncoding| {
            let signal = builder.new_signal(enc);
            builder.add_var(name, tpe, VarDirection::Unknown, None, None, None, signal);
            signal
        };
        let signals = [
            var("real", VarType::Real, SignalEncoding::Real),
            var("bit", VarType::Wire, SignalEncoding::BitVector(1)),
            var("vec", VarType::Wire, SignalEncoding::BitVector(9)),
            var("string", VarType::String, SignalEncoding::String),
            var("event", VarType::Event, SignalEncoding::BitVector(0)),
        ];
        builder.pop_scope();
        (builder.finish(), signals)
    }

    /// Everything a block holds, in a form that can be compared.
    type BlockContent = (Time, Vec<Time>, Vec<Option<usize>>, Vec<u8>);

    fn block_contents(mut encoder: Encoder) -> Vec<BlockContent> {
        encoder.finish_block();
        encoder
            .blocks
            .iter()
            .map(|b| {
                (
                    b.start_time,
                    b.time_table.clone(),
                    b.offsets.iter().map(|o| o.map(|o| o.get_index())).collect(),
                    b.data.clone(),
                )
            })
            .collect()
    }

    /// The meta-data word of a signal in every block that has data for it.
    fn block_meta_data(encoder: &Encoder, id: SignalRef) -> Vec<SignalEncodingMetaData> {
        let mut encoder = encoder.clone();
        encoder.finish_block();
        let reader = Reader {
            blocks: encoder.blocks,
        };
        reader
            .collect_signal_meta_data(id)
            .blocks
            .into_iter()
            .map(|b| b.2)
            .collect()
    }

    fn load_one(encoder: &Encoder, hierarchy: &Hierarchy, id: SignalRef) -> Signal {
        let (mut source, _) = encoder.clone().finish();
        source.load_signals(&[id], hierarchy, false).pop().unwrap()
    }

    /// 9.4 `levels_only_signal_is_unchanged`: a real that only ever gets levels is, byte for
    /// byte, what the VCD path makes of the same values: in the blocks and when loaded.
    #[test]
    fn levels_only_signal_is_unchanged() {
        let (hierarchy, [real, bit, ..]) = mixed_hierarchy();
        // by VCD tokens (the code path of a VCD file), by `real_change`, by a slope of +0.0,
        // and by checked VCD tokens
        let mut by_token = PublicEncoder::new(&hierarchy);
        let mut by_level = PublicEncoder::new(&hierarchy);
        let mut by_zero_slope = PublicEncoder::new(&hierarchy);
        let mut by_checked_token = PublicEncoder::new(&hierarchy);
        // more than one block, repeats, and values whose text form needs care
        let special = [
            -0.0,
            0.0,
            f64::INFINITY,
            f64::NEG_INFINITY,
            f64::MAX,
            5e-324,
        ];
        for step in 0..70_000u64 {
            let time = step * 3;
            for encoder in [
                &mut by_token,
                &mut by_level,
                &mut by_zero_slope,
                &mut by_checked_token,
            ] {
                encoder.time_change(time);
                if step % 11 == 0 {
                    encoder.vcd_value_change(bit, if step % 2 == 0 { b"1" } else { b"x" });
                }
            }
            if step % 13 == 5 {
                continue;
            }
            let value = if step % 1000 == 999 {
                special[(step / 1000) as usize % special.len()]
            } else {
                // every value is there twice in a row
                (step / 2) as f64 * 0.37 - 5.0
            };
            // the shortest text that reads back as the same double
            let token = format!("r{value}");
            assert_eq!(
                token[1..].parse::<f64>().unwrap().to_bits(),
                value.to_bits()
            );
            by_token.vcd_value_change(real, token.as_bytes());
            assert_eq!(by_level.real_change(real, value), Ok(()));
            assert_eq!(by_zero_slope.real_slope_change(real, value, 0.0), Ok(()));
            assert_eq!(
                by_checked_token.try_vcd_value_change(real, token.as_bytes()),
                Ok(())
            );
        }

        let expected_blocks = block_contents(by_token.e.clone());
        assert!(expected_blocks.len() >= 2);
        let expected_signal = load_one(&by_token.e, &hierarchy, real);
        assert!(expected_signal.time_indices().len() > 30_000);
        // FixedWidthEncoding::Real, 8 bytes per entry
        assert_eq!(
            format!("{:?}", expected_signal.data()),
            format!(
                "SignalChangeData(Real, {} data bytes)",
                expected_signal.time_indices().len() * 8
            )
        );
        for (name, other) in [
            ("real_change", &by_level),
            ("real_slope_change with +0.0", &by_zero_slope),
            ("try_vcd_value_change", &by_checked_token),
        ] {
            assert!(
                block_contents(other.e.clone()) == expected_blocks,
                "{name}: blocks differ"
            );
            let signal = load_one(&other.e, &hierarchy, real);
            assert!(!signal.has_slopes(), "{name}");
            assert_eq!(signal.time_indices(), expected_signal.time_indices());
            assert!(signal.data() == expected_signal.data(), "{name}: data");
            // no block is marked wide
            assert!(
                block_meta_data(&other.e, real)
                    .iter()
                    .all(|m| m.max_states == States::Two),
                "{name}"
            );
        }
    }

    /// 7.2: a block in which a real has a slope is marked in its meta-data word, and only it.
    #[test]
    fn wide_block_marking() {
        let (hierarchy, [real, ..]) = mixed_hierarchy();
        let mut encoder = PublicEncoder::new(&hierarchy);
        let block_steps = u64::from(BlockTimeIdx::MAX);
        for step in 0..(3 * block_steps) {
            encoder.time_change(step);
            if step % 100 == 0 {
                encoder.real_change(real, step as f64).unwrap();
            }
            // one slope, in the second block
            if step == block_steps + 50 {
                encoder.real_slope_change(real, 1.0, 2.0).unwrap();
            }
        }
        let meta = block_meta_data(&encoder.e, real);
        let wide: Vec<bool> = meta.iter().map(|m| m.max_states == REAL_WIDE).collect();
        // (the fourth block has two time steps and no change of the signal)
        assert_eq!(wide, [false, true, false]);
        assert!(meta.iter().all(|m| m.max_states != States::Nine));
        // the bits of the word: 0 (narrow) and 1 (wide) in bits 0-1
        assert_eq!(meta[0].encode() & 3, 0);
        assert_eq!(meta[1].encode() & 3, 1);
        // the flag is per block: the encoder starts the next block narrow
        assert!(!encoder.e.signals[real.index()].as_ref().unwrap().real_wide);
        let signal = load_one(&encoder.e, &hierarchy, real);
        assert!(signal.has_slopes());
        // FixedWidthEncoding::RealSlope, 24 bytes per entry
        assert_eq!(
            format!("{:?}", signal.data()),
            format!(
                "SignalChangeData(RealSlope, {} data bytes)",
                signal.time_indices().len() * 24
            )
        );
    }

    /// The bytes of a narrow and of a wide block, spelled out.
    #[test]
    fn real_block_bytes() {
        let (hierarchy, [real, ..]) = mixed_hierarchy();
        let mut encoder = PublicEncoder::new(&hierarchy);
        encoder.time_change(0);
        encoder.real_change(real, 1.0).unwrap();
        for time in 1..=200 {
            encoder.time_change(time);
        }
        encoder.real_change(real, -2.0).unwrap();
        let level = |v: f64| v.to_le_bytes().to_vec();
        let narrow = [vec![0], level(1.0), vec![0xc8, 0x01], level(-2.0)].concat();
        assert_eq!(
            encoder.e.signals[real.index()].as_ref().unwrap().data,
            narrow
        );

        encoder.time_change(201);
        encoder.real_slope_change_aged(real, 3.0, 0.5, 130).unwrap();
        encoder.time_change(202);
        encoder.real_change(real, 4.0).unwrap();
        let wide = [
            // the two levels from before, re-encoded: slope +0.0, age 0
            vec![0],
            level(1.0),
            level(0.0),
            vec![0],
            vec![0xc8, 0x01],
            level(-2.0),
            level(0.0),
            vec![0],
            // level, slope, leb128(130)
            vec![1],
            level(3.0),
            level(0.5),
            vec![0x82, 0x01],
            // a level in a wide block
            vec![1],
            level(4.0),
            level(0.0),
            vec![0],
        ]
        .concat();
        assert_eq!(encoder.e.signals[real.index()].as_ref().unwrap().data, wide);
    }

    /// `try_vcd_value_change` accepts exactly what `vcd_value_change` does not panic on,
    /// and stores the same.
    #[test]
    fn checked_vcd_values_are_the_unchecked_ones() {
        let (hierarchy, signals) = mixed_hierarchy();
        let tokens: Vec<&[u8]> = vec![
            b"",
            b"0",
            b"1",
            b"x",
            b"Z",
            b"h",
            b"-",
            b"2",
            b"b",
            b"B",
            b"b1",
            b"b0",
            b"bx",
            b"bz",
            b"bX1",
            b"bh",
            b"bu01",
            b"b-",
            b"b101",
            b"101",
            b"b000000101",
            b"b0000001010",
            b"b1x0z1x0z1",
            b"0b101",
            b"b0b101",
            b"b0b",
            b"0b",
            b"b12",
            b"b 1",
            b"q1",
            b"1q",
            b"r",
            b"R",
            b"r1",
            b"R1.5e3",
            b"r-0",
            b"rnan",
            b"rNaN",
            b"rinf",
            b"r-infinity",
            b"r1e400",
            b"r1_0",
            b"r1.5f",
            b"r+",
            b"r.",
            b"r.5",
            b"r5.",
            b"r\xff",
            b"1.5",
            b"s",
            b"S",
            b"shello",
            b"Shello world",
            b"s\xff\xfe",
            b"hello",
            b"11",
            b"1x",
            b"x1",
            b"rb1",
            b"b1r",
        ];
        for id in signals {
            let kind = hierarchy.get_signal_tpe(id).unwrap();
            for token in &tokens {
                let mut checked = PublicEncoder::new(&hierarchy);
                checked.time_change(1);
                let result = checked.try_vcd_value_change(id, token);

                let unchecked = std::panic::catch_unwind(|| {
                    let mut unchecked = PublicEncoder::new(&hierarchy);
                    unchecked.time_change(1);
                    unchecked.vcd_value_change(id, token);
                    // loading must not panic either
                    let signal = load_one(&unchecked.e, &hierarchy, id);
                    (block_contents(unchecked.e), signal)
                });
                let shown = String::from_utf8_lossy(token);
                match (result, unchecked) {
                    (Ok(()), Ok((blocks, signal))) => {
                        assert!(
                            block_contents(checked.e.clone()) == blocks,
                            "{kind:?} {shown:?}: blocks differ"
                        );
                        let checked_signal = load_one(&checked.e, &hierarchy, id);
                        assert!(checked_signal.data() == signal.data());
                    }
                    (Err(EncodeError::Malformed(signal, _)), Err(_)) => {
                        assert_eq!(signal, id);
                        // and nothing was stored
                        assert!(
                            block_contents(checked.e)
                                .iter()
                                .all(|b| b.2.iter().all(|o| o.is_none())),
                            "{kind:?} {shown:?}: data after an error"
                        );
                    }
                    (Ok(()), Err(_)) => {
                        panic!("{kind:?} {shown:?}: accepted, but vcd_value_change panics")
                    }
                    (Err(e), Ok(_)) => {
                        // the one difference: the length of an event's value is only looked
                        // at in debug builds by vcd_value_change
                        assert!(
                            kind == SignalEncoding::BitVector(0) && !cfg!(debug_assertions),
                            "{kind:?} {shown:?}: refused ({e}), but vcd_value_change takes it"
                        );
                    }
                    (Err(e), Err(_)) => panic!("{kind:?} {shown:?}: unexpected error {e:?}"),
                }
            }
        }
    }

    proptest! {
        /// Whatever the bytes, the checked call returns and does not panic.
        #[test]
        fn try_vcd_value_change_never_panics(
            token in proptest::collection::vec(any::<u8>(), 0..24),
            likely in "[bBrRsS]?[01xzXZhuwl\\-]{0,12}[0-9.eE+\\-nai ]{0,6}",
        ) {
            let (hierarchy, signals) = mixed_hierarchy();
            let mut encoder = PublicEncoder::new(&hierarchy);
            encoder.time_change(0);
            for id in signals {
                let _ = encoder.try_vcd_value_change(id, &token);
                let _ = encoder.try_vcd_value_change(id, likely.as_bytes());
            }
            // and what it took can be loaded
            let (mut source, _) = encoder.finish();
            let loaded = source.load_signals(&signals, &hierarchy, false);
            prop_assert_eq!(loaded.len(), signals.len());
        }

        /// Any mix of levels and slopes reads back as given, except for repeated levels.
        #[test]
        fn real_events_round_trip(
            script in proptest::collection::vec(
                (0u64..4, any::<u64>(), prop_oneof![Just(0u64), Just(1u64 << 63), any::<u64>()], 0u64..3),
                0..200,
            ),
        ) {
            let (hierarchy, [real, ..]) = mixed_hierarchy();
            let mut encoder = PublicEncoder::new(&hierarchy);
            let mut time = 0u64;
            let mut expected: Vec<(Time, u64, u64, u64)> = Vec::new();
            encoder.time_change(time);
            for (time_step, level_bits, slope_bits, age) in script {
                time += time_step;
                encoder.time_change(time);
                let age = age.min(time);
                let (level, slope) = (f64::from_bits(level_bits), f64::from_bits(slope_bits));
                prop_assert_eq!(encoder.real_slope_change_aged(real, level, slope, age), Ok(()));
                let is_level = slope_bits == 0 && age == 0;
                let repeat = is_level
                    && matches!(expected.last(), Some((_, l, 0, 0)) if *l == level_bits);
                if !repeat {
                    expected.push((time, level_bits, slope_bits, age));
                }
            }
            let any_slope = expected.iter().any(|e| e.2 != 0 || e.3 != 0);
            let (mut source, table) = encoder.finish();
            let signal = source.load_signals(&[real], &hierarchy, false).pop().unwrap();
            prop_assert_eq!(signal.has_slopes(), any_slope);
            let read = |signal: &Signal| -> Vec<(Time, u64, u64, u64)> {
                signal
                    .iter_changes()
                    .map(|(idx, value)| match value {
                        SignalValueRef::Real(level) => (table[idx as usize], level.to_bits(), 0, 0),
                        SignalValueRef::RealSlope(s) => {
                            (table[idx as usize], s.level.to_bits(), s.slope.to_bits(), s.age)
                        }
                        other => panic!("{other:?}"),
                    })
                    .collect()
            };
            prop_assert_eq!(&read(&signal), &expected);
            // and through the single signal compression
            let back = crate::CompressedSignal::compress(&signal).uncompress();
            prop_assert_eq!(back.has_slopes(), any_slope);
            prop_assert_eq!(&read(&back), &expected);
            prop_assert!(back.data() == signal.data());
        }
    }

    proptest! {
        #[test]
        fn compress_from_nine_state(value in "[01xz]{0,127}") {
            do_test_compress(value, States::Nine);
        }

        #[test]
        fn compress_from_four_state(value in "[01]{0,127}") {
            do_test_compress(value, States::Four);
        }
    }
}
