/* SPDX-License-Identifier: GPL-3.0-or-later
 * SPDX-FileCopyrightText: 2026 D. Kevin Cameron
 *
 * The first divergence of two runs: `svcd diff A B`.
 *
 * Both stores are nvc-dialect stores (nvc runs, and the SPICE runs of
 * Xyce and VACASK, svcd_spice.h).  Signals are matched by their dotted
 * path (svcd_nvc_names); aliases of one signal are compared once.  The
 * two stores are replayed side by side a segment at a time, so a diff
 * holds no more than the events of a segment and the time tolerance.
 *
 * A signal's value is a function of time: a token (digital, enums,
 * strings) that holds until the next change, or for a real the level and
 * slope of its event (svcd_analog_eval), a straight line between events.
 * The two runs are compared at every change of either run, and for reals
 * just before every change too (the end of the straight line before it),
 * so a difference that grows along a slope is caught:
 *
 *   ttol 0:   A(t) and B(t) differ: a token, or a real by more than
 *             abstol + reltol * max(|A(t)|, |B(t)|).  Where the
 *             difference of two reals grows past that along their lines,
 *             the time is where it crossed (estimated: hit.estimated).
 *   ttol > 0: A(t) is not a value B has within [t - ttol, t + ttol] (a
 *             token B takes there; for a real, B's range there widened
 *             by the tolerance), or the same with A and B swapped.  An
 *             edge or a ramp moved by up to ttol is no divergence.
 *
 * Unrecorded spans (M_OFF) equal only unrecorded spans; a NaN equals a
 * NaN.  Two runs whose ends differ by more than ttol diverge at the
 * earlier end, if nothing diverged before it.  Only saved segments are
 * read: a store still being written is compared as far as it is saved.
 */
#ifndef SVCD_DIFF_H
#define SVCD_DIFF_H
#include "svcd.h"
#ifdef __cplusplus
extern "C" {
#endif

typedef struct svcd_diff_opts {
    double abstol, reltol; /* reals; both 0: exact */
    svcd_time ttol;        /* zero: none */
    svcd_time start, end;  /* the times compared, with has_start / has_end */
    int has_start, has_end;
    /* The paths compared: those want() says 1 of; want NULL: every path */
    int (*want)(void *user, const char *path);
    void *want_user;
    /* A's paths that start with map_a (then a dot, a '[' or nothing) are
     * compared with B's that start with map_b instead (another top) */
    const char *map_a, *map_b;
    int all;    /* the first divergence of every signal, not only the first one */
    int common; /* a path in one store only is not a difference */
    /* A divergence counts once it lasts this long (every time checked
     * from its start to start + min_span diverges, or the runs end
     * first); a shorter one is a spike.  Zero: every divergence counts.
     * The hit is where it began. */
    svcd_time min_span;
    /* Spectra (paths NAME[k].re/.im, .i/.q, .real/.imag of one NAME): a
     * line whose power (re^2 + im^2) is more than -floor_dbc dB under the
     * spectrum's peak in both runs is not compared there (noise).  Used
     * with has_floor; floor_dbc <= 0, e.g. -80. */
    double floor_dbc;
    int has_floor;
} svcd_diff_opts;

void svcd_diff_opts_default(svcd_diff_opts *o);

enum {
    SVCD_DIFF_VALUE = 1,  /* path diverges at t; a, b: the values there */
    SVCD_DIFF_END = 2,    /* the runs end at different times; t: the
                             earlier end, a, b: the ends */
    SVCD_DIFF_ONLY_A = 3, /* path is in A only (not with common) */
    SVCD_DIFF_ONLY_B = 4,
    SVCD_DIFF_KIND = 5    /* path is real in one store, not in the other;
                             a, b: "real" or "other" */
};

typedef struct svcd_diff_hit {
    int what;         /* SVCD_DIFF_* */
    const char *path; /* NULL for END */
    svcd_time t;      /* canonical; zero for ONLY_A/B and KIND */
    int estimated;    /* t is where two straight lines' difference crossed
                         the tolerance, floored to A's store unit */
    char a[96], b[96];
} svcd_diff_hit;

typedef struct svcd_diff_stats {
    uint64_t compared;     /* signals compared */
    uint64_t candidates;   /* times checked, over all signals */
    svcd_time through;     /* compared up to here */
    uint64_t names_a, names_b; /* paths of each store (wanted) */
    char first_a[256], first_b[256]; /* the first of them (sorted), "" if none */
} svcd_diff_stats;

/* hit() for every difference, in time order (ONLY/KIND first).  The
 * number of hits (0: the runs agree), or -1 with err.  stats may be NULL. */
int svcd_diff(svcd_store *a, svcd_store *b, const svcd_diff_opts *o,
              void (*hit)(void *user, const svcd_diff_hit *h), void *user,
              svcd_diff_stats *stats, char *err, size_t errlen);

#ifdef __cplusplus
}
#endif
#endif
