/* SPDX-License-Identifier: GPL-3.0-or-later
 * SPDX-FileCopyrightText: 2026 D. Kevin Cameron
 *
 * The "verilator" dialect: what the Verilator VCD drop-in records.
 *
 * Log records start with a 32-bit tag: kind in the top 4 bits, Verilator
 * trace code in the low 28.  Values follow raw, sized by kind (and, for
 * wide values, by the declared width).  Markers have kind 0xF.
 *
 *   BIT  u8      C u8     S u16     I u32     Q u64
 *   W    u32 x ceil(bits/32)        D double  EV (nothing)
 *   TIME_CHG / TIME_FULL  u64 time  (one per dump() call)
 *   GET     a parallel trace buffer was taken (one per callback, in order)
 *   COMMIT  the previous callback's records end here
 *   FLUSH   flush() was called
 *   OPENNEXT u32 incFilename
 *   CLOSE
 *
 * The exporter turns a store back into the VCD file(s) the stock
 * VerilatedVcd would have written, byte for byte.  The schema carries
 * what Verilator printed during open() (header, declarations) and the
 * state of its output buffer afterwards; the exporter then re-runs the
 * stock buffering rules (flush points, rewinding an empty timestamp,
 * parallel buffer commits, _catNNNN names) over the records.
 */
#ifndef SVCD_VLT_H
#define SVCD_VLT_H

#include "svcd.h"

#ifdef __cplusplus
extern "C" {
#endif

#define SVCD_VLT_DIALECT "verilator"

enum {
    SVCD_VLT_K_BIT = 1,
    SVCD_VLT_K_C = 2,
    SVCD_VLT_K_S = 3,
    SVCD_VLT_K_I = 4,
    SVCD_VLT_K_Q = 5,
    SVCD_VLT_K_W = 6,
    SVCD_VLT_K_D = 7,
    SVCD_VLT_K_EV = 8,
    SVCD_VLT_K_MARK = 15
};
#define SVCD_VLT_CODE_MAX 0x0fffffffu
#define SVCD_VLT_TAG(k, code) (((uint32_t)(k) << 28) | (uint32_t)(code))

enum {
    SVCD_VLT_M_TIME_CHG = 1,
    SVCD_VLT_M_TIME_FULL = 2,
    SVCD_VLT_M_GET = 3,
    SVCD_VLT_M_COMMIT = 4,
    SVCD_VLT_M_FLUSH = 5,
    SVCD_VLT_M_OPENNEXT = 6,
    SVCD_VLT_M_CLOSE = 7,
    /* Dumps are missing before this point (deferred tracing lost blocks);
     * what follows starts from a full dump.  Writes nothing to the VCD. */
    SVCD_VLT_M_GAP = 8
};

/* Schema blob: a sequence of {u32 type, u32 0, u64 len, bytes[len]}. */
enum {
    SVCD_VLT_S_FILENAME = 1, /* name given to open() */
    SVCD_VLT_S_FLUSHED = 2,  /* bytes written to the file during open() */
    SVCD_VLT_S_PENDING = 3,  /* bytes left in the output buffer after open() */
    SVCD_VLT_S_STATE = 4,    /* svcd_vlt_state */
    SVCD_VLT_S_SUFFIXES = 5, /* VerilatedVcd::m_suffixes, 8 bytes per code */
    SVCD_VLT_S_BITS = 6,     /* u32 declared width per code, 0 = none */
    SVCD_VLT_S_INFO = 7      /* free text */
};

typedef struct svcd_vlt_state {
    uint64_t chunk;            /* m_wrChunkSize after open() */
    uint64_t wrote;            /* m_wroteBytes after open() */
    uint64_t max_signal_bytes; /* m_maxSignalBytes */
    uint64_t next_code;        /* codes in use = keyframe words */
    uint64_t reserved[4];
} svcd_vlt_state;

/* Write the VCD file(s).  out = NULL: the names the simulation used;
 * otherwise out replaces the first name (later _catNNNN names follow it). */
int svcd_vlt_export_vcd(svcd_store *s, const char *out, char *err, size_t errlen);

/* Replay every segment's log and compare with its keyframe. */
int svcd_vlt_verify(svcd_store *s, char *err, size_t errlen);

/* Record counts (for `svcd info`). */
typedef struct svcd_vlt_counts {
    uint64_t values, dumps, markers, bytes;
    uint64_t parallel_buffers; /* GET markers: callbacks traced in parallel */
} svcd_vlt_counts;
int svcd_vlt_count(svcd_store *s, svcd_vlt_counts *c, char *err, size_t errlen);

/* For readers (Surfer).  The VCD header Verilator printed during open():
 * the schema's FLUSHED bytes, then its PENDING ones, malloc'ed (free()
 * it); *next_code is the codes in use (trace codes are 1 .. next_code-1;
 * a value wider than 32 bits takes one code per 32 bits, the first of
 * them is the one declared). */
int svcd_vlt_header(svcd_store *s, char **text, size_t *len, uint32_t *next_code, char *err,
                    size_t errlen);

/* Replay with values formatted as VCD tokens.  time() for every dump in
 * order that the VCD keeps a timestamp of (t in the header's $timescale,
 * as its "#t"): one with values, or the last one before a flush, the
 * next file or the close -- an empty one the next timestamp overwrites;
 * a dump at a time not later than the one passed before it in the same
 * replay is folded into that one.  Then value() for each record of the
 * dump: handle = the trace code, the token as the VCD line has it
 * without its identifier ("1", "b0101", "r0.5"; an event is "1").  The records are what Verilator
 * emitted: changes, and every value at a full dump (the first one, and
 * after a gap).  A replay needs no keyframe, so segments can be replayed
 * one by one in parallel (each caller with its own svcd_store) and fed on
 * in order.  Only codes c with want[c] != 0 (c < nwant) are passed; want
 * = NULL passes all.  Dumps lost by deferred tracing (a GAP marker)
 * leave the values as they were until the full dump after it. */
typedef void (*svcd_vlt_time_fn)(void *user, uint64_t t);
typedef void (*svcd_vlt_value_fn)(void *user, uint32_t code, const char *tok, size_t len);
int svcd_vlt_replay_segments(svcd_store *s, size_t first, size_t count, const uint8_t *want,
                             size_t nwant, svcd_vlt_time_fn time, svcd_vlt_value_fn value,
                             void *user, char *err, size_t errlen);
/* The same for segment seg, the one after the last saved (svcd_store_tail):
 * its first len committed bytes (a writer commits whole dumps).  If the
 * writer has saved it meanwhile, its saved log is used, to the same
 * length.  Returns 1 (and err) when the open segment is not there as
 * asked for: the writer has moved on since the caller looked. */
int svcd_vlt_replay_tail(svcd_store *s, size_t seg, size_t len, const uint8_t *want,
                         size_t nwant, svcd_vlt_time_fn time, svcd_vlt_value_fn value,
                         void *user, char *err, size_t errlen);

#ifdef __cplusplus
}
#endif

#endif
