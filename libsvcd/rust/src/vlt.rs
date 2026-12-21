// SPDX-License-Identifier: GPL-3.0-or-later
// SPDX-FileCopyrightText: 2026 D. Kevin Cameron
//
//! The "verilator" dialect, as a reader sees it.
//!
//! A store written by the Verilator drop-in keeps, in its schema, the VCD
//! header Verilator printed during `open()`; its logs are the changes
//! Verilator would have printed, by trace code.  A trace code is a word
//! of Verilator's value store, so a value wider than 32 bits takes more
//! than one and the codes a header declares have gaps; signals Verilator
//! found to be the same share a code (one `$var` per name, the same
//! identifier).
//!
//! The header is given to wellen with its identifiers renumbered: each
//! code, in the order the header first declares it, becomes handle 1, 2,
//! ... with the identifier `'!'`, `'"'`, ... -- the layout of an nvc
//! store's header (FST handles), so the rest of this crate maps handles
//! to wellen's signals as it does there.  Nothing else in the header
//! changes.

use std::ffi::{c_char, c_void};

use crate::{Error, RawStore, Result, err_string};

unsafe extern "C" {
    fn svcd_vlt_header(
        s: *mut RawStore,
        text: *mut *mut c_char,
        len: *mut usize,
        next_code: *mut u32,
        err: *mut c_char,
        errlen: usize,
    ) -> i32;
}

pub(crate) const DIALECT: &str = "verilator";

/// What a reader keeps of a Verilator store's schema
pub(crate) struct View {
    /// The header with handles for identifiers
    pub header: Vec<u8>,
    /// The handle of each trace code (index), 0 for a code not declared
    pub handle_of_code: Vec<u32>,
    /// The trace code of each handle (index; 0 is not a handle)
    pub code_of_handle: Vec<u32>,
    /// What a dump's time counts, `(mul, exp)`: the header's `$timescale`
    pub tick: (u32, i32),
}

impl View {
    pub(crate) fn of(raw: *mut RawStore) -> Result<View> {
        let mut text: *mut c_char = std::ptr::null_mut();
        let mut len = 0usize;
        let mut next_code = 0u32;
        let mut err = [0u8; 512];
        let rc = unsafe {
            svcd_vlt_header(
                raw,
                &mut text,
                &mut len,
                &mut next_code,
                err.as_mut_ptr().cast(),
                err.len(),
            )
        };
        if rc != 0 {
            return Err(Error(err_string(&err)));
        }
        let header = if text.is_null() {
            Vec::new()
        } else {
            let v = unsafe { std::slice::from_raw_parts(text.cast::<u8>(), len) }.to_vec();
            unsafe { libc::free(text.cast::<c_void>()) };
            v
        };
        let (header, handle_of_code, code_of_handle) = renumber(&header, next_code)?;
        let tick = crate::header_tick(&header);
        Ok(View {
            header,
            handle_of_code,
            code_of_handle,
            tick,
        })
    }

    /// The largest handle
    pub(crate) fn max_handle(&self) -> u32 {
        (self.code_of_handle.len() - 1) as u32
    }

    /// `want` by handle as a list by trace code
    pub(crate) fn want_codes(&self, want: &[bool]) -> Vec<u8> {
        let mut out = vec![0u8; self.handle_of_code.len()];
        for (h, _) in want.iter().enumerate().filter(|w| *w.1) {
            if let Some(&c) = self.code_of_handle.get(h).filter(|&&c| c != 0) {
                out[c as usize] = 1;
            }
        }
        out
    }

    pub(crate) fn handle(&self, code: u32) -> Option<u32> {
        self.handle_of_code
            .get(code as usize)
            .copied()
            .filter(|&h| h != 0)
    }
}

/// A VCD identifier as Verilator makes it from a trace code (and wellen
/// reads it back: `id_to_int`): bijective base 94, least significant
/// first
pub(crate) fn code_to_id(mut c: u64) -> Vec<u8> {
    let mut v = Vec::with_capacity(5);
    loop {
        v.push(b'!' + (c % 94) as u8);
        c /= 94;
        if c == 0 {
            return v;
        }
        c -= 1;
    }
}

pub(crate) fn id_to_code(id: &[u8]) -> Option<u64> {
    if id.is_empty() {
        return None;
    }
    let mut r = 0u64;
    for &c in id.iter().rev() {
        if !(b'!'..=b'~').contains(&c) {
            return None;
        }
        r = r.checked_mul(94)?.checked_add(u64::from(c - b'!') + 1)?;
    }
    Some(r - 1)
}

/// The header with each `$var`'s identifier replaced by its handle's,
/// and the tables between codes and handles.  An identifier that is not
/// a trace code below `next_code` is an error.
#[allow(clippy::type_complexity)]
pub(crate) fn renumber(header: &[u8], next_code: u32) -> Result<(Vec<u8>, Vec<u32>, Vec<u32>)> {
    let mut handle_of_code = vec![0u32; next_code as usize];
    let mut code_of_handle = vec![0u32];
    let mut out = Vec::with_capacity(header.len() + header.len() / 16);
    let mut copied = 0usize;
    // the token number after the last `$var` (1 type, 2 size, 3 id), 0
    // outside one
    let mut in_var = 0u32;
    let mut i = 0usize;
    let ws = |c: u8| matches!(c, b' ' | b'\t' | b'\n' | b'\r');
    while i < header.len() {
        if ws(header[i]) {
            i += 1;
            continue;
        }
        let start = i;
        while i < header.len() && !ws(header[i]) {
            i += 1;
        }
        let tok = &header[start..i];
        if tok == b"$enddefinitions" {
            break;
        }
        if tok == b"$var" {
            in_var = 1;
            continue;
        }
        if in_var == 0 {
            continue;
        }
        if tok == b"$end" {
            in_var = 0;
            continue;
        }
        if in_var == 3 {
            let bad = || {
                Error(format!(
                    "schema header: $var identifier '{}' is not a trace code",
                    String::from_utf8_lossy(tok)
                ))
            };
            let code = id_to_code(tok)
                .filter(|&c| c < u64::from(next_code))
                .ok_or_else(bad)? as usize;
            if handle_of_code[code] == 0 {
                handle_of_code[code] = code_of_handle.len() as u32;
                code_of_handle.push(code as u32);
            }
            out.extend_from_slice(&header[copied..start]);
            out.extend_from_slice(&code_to_id(u64::from(handle_of_code[code]) - 1));
            copied = i;
            in_var = 0;
            continue;
        }
        in_var += 1;
    }
    out.extend_from_slice(&header[copied..]);
    Ok((out, handle_of_code, code_of_handle))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn identifiers_are_verilators() {
        // VerilatedVcd::declare: do { '!' + c % 94; c /= 94 } while (c--)
        for (c, id) in [
            (0u64, &b"!"[..]),
            (1, b"\""),
            (93, b"~"),
            (94, b"!!"),
            (95, b"\"!"),
            (94 + 94 * 94, b"!!!"),
        ] {
            assert_eq!(code_to_id(c), id, "{c}");
            assert_eq!(id_to_code(id), Some(c), "{c}");
        }
        for c in (0..2_000_000u64).step_by(997) {
            assert_eq!(id_to_code(&code_to_id(c)), Some(c));
        }
        assert_eq!(id_to_code(b""), None);
        assert_eq!(id_to_code(b"a b"), None);
    }

    #[test]
    fn identifiers_become_handles() {
        let h = b"$timescale 1ps $end\n $scope module top $end\n  \
                  $var wire 1 # clk $end\n  $var wire 64 $ q [63:0] $end\n  \
                  $var wire 8 & d [7:0] $end\n  $scope module u $end\n   \
                  $var wire 1 # clk $end\n  $upscope $end\n $upscope $end\n\
                  $enddefinitions $end\n\n";
        // codes 2 (clk), 3-4 (q), 5 (d)
        let (text, by_code, by_handle) = renumber(h, 6).unwrap();
        assert_eq!(by_code, vec![0, 0, 1, 2, 0, 3]);
        assert_eq!(by_handle, vec![0, 2, 3, 5]);
        let want = String::from_utf8_lossy(h)
            .replace("1 # clk", "1 ! clk")
            .replace("64 $ q", "64 \" q")
            .replace("8 & d", "8 # d");
        assert_eq!(String::from_utf8_lossy(&text), want);
        assert!(renumber(h, 5).is_err(), "code 5 is past next_code");
    }
}
