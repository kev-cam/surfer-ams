/* SPDX-License-Identifier: GPL-3.0-or-later
 * SPDX-FileCopyrightText: 2026 D. Kevin Cameron
 *
 * A writer of nvc-dialect stores with r2 records (svcd_nvc.h), for tests,
 * importers and other simulators: it owns an svcd_writer and does what a
 * simulator's own code does by hand -- the schema, TIME2 records, each
 * variable's state, keyframes, seals, M_OFF.  Real variables are events:
 * a level, or a level and a slope per second.  It has no control channel
 * (select by calling svcd_nvcw_select).
 *
 *   w = svcd_nvcw_open(dir, &opts, err, sizeof err);
 *   svcd_nvcw_scope(w, "module", "top");
 *   v = svcd_nvcw_real(w, "v", 0, "V");
 *   svcd_nvcw_begin(w);
 *   for each time step:
 *       svcd_nvcw_time(w, &t);
 *       svcd_nvcw_slope(w, v, level, slope);   (any number of values)
 *       svcd_nvcw_end_step(w);
 *   svcd_nvcw_close(w, &t_end, err, sizeof err);
 *
 * Times are exact (svcd_time).  A segment's unit is the exponent of the
 * time its first step was given with; a step given with another exponent,
 * or 2^64 ticks or more after the segment's base, starts a new segment.
 * Every call returns 0, or -1: a time going back, an unknown variable or
 * one of the other kind, a value before the first svcd_nvcw_time, a time
 * past the range of svcd_time or beyond 64 bits of the store unit.  The
 * store stays valid up to the last step ended.
 */
#ifndef SVCD_NVCW_H
#define SVCD_NVCW_H

#include "svcd.h"
#include "svcd_nvc.h"

#ifdef __cplusplus
extern "C" {
#endif

typedef struct svcd_nvcw svcd_nvcw;

typedef struct svcd_nvcw_opts {
    const svcd_writer_opts *store; /* NULL: defaults + environment (svcd_writer_opts_default) */
    int32_t unit_exp;              /* store unit 1 x 10^unit_exp s, -21..0; also the header's $timescale */
    const char *info;              /* INFO section; NULL: "libsvcd nvcw" */
    uint32_t seal_steps;           /* also seal every this many steps; 0: by size/interval only */
    const char *axis_name;         /* times that are not time (SVCD_NVC_S_AXIS): */
    const char *axis_unit;         /*   "frequency", "Hz"; NULL: time in seconds */
} svcd_nvcw_opts;

/* o NULL: a store unit of 1 fs and the rest as above */
svcd_nvcw *svcd_nvcw_open(const char *dir, const svcd_nvcw_opts *o, char *err, size_t errlen);

/* Declarations, before svcd_nvcw_begin().  Variables return their index
 * (the record tag), -1 on error.  FST handle = index + 1; the $var
 * identifier is fstVcdID's.  Names have no white space. */
int svcd_nvcw_scope(svcd_nvcw *w, const char *type, const char *name); /* "$scope TYPE NAME $end" */
int svcd_nvcw_upscope(svcd_nvcw *w);
/* F_ANALOG, "$var real 64".  aflags: SVCD_NVC_AF_LOWPREC or 0.  unit: the
 * physical unit ("V"), or NULL */
int svcd_nvcw_real(svcd_nvcw *w, const char *name, uint32_t aflags, const char *unit);
int svcd_nvcw_bits(svcd_nvcw *w, const char *name, uint32_t width); /* F_INT, 1..64 bits, "$var wire W" */
/* Writes the schema (HEADER, VARS, INFO, FORMAT r2) and sets the store
 * unit.  The header's $timescale is the store unit: 1, 10 or 100 of the
 * largest of s .. zs not above it. */
int svcd_nvcw_begin(svcd_nvcw *w);

/* A step at t (t >= the time reached; equal = that step goes on).
 * Nothing is written yet: a step with no value call leaves no record,
 * and svcd_nvcw_end_step() still moves the time reached.
 * -1 for a time going back, past the range of a store, or of UINT64_MAX
 * store units or more: the 64-bit times of a store (a segment's t_first
 * and t_last, commits, the index, the token API, a VCD) are in store
 * units, so pick a unit_exp the whole run fits (1 fs: 18446 s). */
int svcd_nvcw_time(svcd_nvcw *w, const svcd_time *t);
/* A further delta cycle of the same time: the next value is preceded by
 * TIME2 dt=0, delta */
int svcd_nvcw_delta(svcd_nvcw *w, uint32_t delta);
/* The first value call of a step writes its TIME2 (whether or not the
 * variable is recorded).  A recorded variable: the record, and the state
 * it leaves (low-precision: the stored binary32, widened).  A variable
 * selected out: the state only.  Two values of one variable in a step
 * are two records; the last wins. */
int svcd_nvcw_level(svcd_nvcw *w, int var, double level);
int svcd_nvcw_slope(svcd_nvcw *w, int var, double level, double slope); /* slope per second */
int svcd_nvcw_bits_value(svcd_nvcw *w, int var, uint64_t value);
/* Stop / start recording var, as README "Selecting what is recorded";
 * between svcd_nvcw_time() and svcd_nvcw_end_step().
 * on = 0: from the end of the step under way, whose values are all
 * recorded -- also those of a later visit of the same time (a
 * svcd_nvcw_time() with the time reached), which the variable is selected
 * out at the end of again; the M_OFF is written at the end of the next
 * later step.
 * on = 1: a pending M_OFF is dropped and the event in force is recorded
 * in the step under way as it stands (a level; with a slope the PAST
 * form with the time it began), for bits the value -- unless the variable
 * has had no value yet, or was selected out in this very visit (it never
 * was off: nothing is written). */
int svcd_nvcw_select(svcd_nvcw *w, int var, int on);
/* The step is complete: at the first step ended an M_OFF for every
 * variable not given a value yet (it is not recorded until its first
 * value; nothing is made up); the M_OFFs due; then a seal if one is due
 * (svcd_writer_due, seal_steps), else a commit.  The step's time is the
 * time reached. */
int svcd_nvcw_end_step(svcd_nvcw *w);
/* Seal now; between steps.  A svcd_nvcw_time() with the same time and
 * more values then makes a continuation segment. */
int svcd_nvcw_seal(svcd_nvcw *w);
/* END2 at t_end (>= the time reached) -- in a segment of its own when the
 * open one has no records or cannot hold that time -- the last seal,
 * close.  Frees w.  0, or -1 (err): with a t_end that is refused (before
 * the time reached, past the range, UINT64_MAX store units or more) the
 * steps ended are still sealed, and the store has no end record. */
int svcd_nvcw_close(svcd_nvcw *w, const svcd_time *t_end, char *err, size_t errlen);

#ifdef __cplusplus
}
#endif

#endif
