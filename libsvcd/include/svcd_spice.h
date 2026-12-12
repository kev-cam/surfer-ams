/* SPDX-License-Identifier: GPL-3.0-or-later
 * SPDX-FileCopyrightText: 2026 D. Kevin Cameron
 *
 * A SPICE run as a store, and the SPICE3 raw file of it made again.
 *
 * What an analog simulator (Xyce, VACASK) writes instead of the binary raw
 * file of a transient run: an nvc-dialect store (svcd_nvcw) of its real
 * variables as events, each accepted point a level with the slope to the
 * next accepted point, so the store is the straight lines between the
 * points -- what a raw file's reader draws.  An event is written when the
 * next point is given (the slope is known then, exactly); the last point
 * is a level.  The points' exact double times are kept (the axis is a
 * variable, as in the raw file), and so is the raw file's header text:
 * svcd_spice_raw() gives back the raw file the simulator would have
 * written, the same header with the number of points, then the same
 * doubles, bit for bit.
 *
 *   s = svcd_spice_open(dir, &o, err, sizeof err);   (o: header, variables)
 *   for each accepted point:
 *       svcd_spice_point(s, values);   (values[o.axis]: time in s)
 *   svcd_spice_close(s, err, sizeof err);
 *   svcd_spice_link_raw(dir, raw, err, sizeof err);  (raw: "tran1.raw")
 *
 * svcd_spice_link_raw() makes the raw file appear where the simulator
 * would have written it, without its bytes being stored anywhere: a
 * symbolic link into svcdfs (tools/svcdfs.c), the FUSE file system that
 * makes the raw file from the store when it is read, mounted on demand.
 * Where that cannot be (no svcdfs, no FUSE) the raw file is written as a
 * file, so a reader always finds it.
 */
#ifndef SVCD_SPICE_H
#define SVCD_SPICE_H
#include <stddef.h>
#include <stdio.h>
#ifdef __cplusplus
extern "C" {
#endif

/* The marker in the header text that the number of points replaces,
 * with as many of the spaces after it as it needs: "%POINTS%" gives
 * "2000", "%POINTS%        " (a field of 16) "2000" and 12 spaces */
#define SVCD_SPICE_POINTS "%POINTS%"
/* What the store's INFO section starts with */
#define SVCD_SPICE_INFO "svcd-spice-raw 1\n"

typedef struct svcd_spice svcd_spice;

typedef struct svcd_spice_opts {
    /* The raw file's header as the simulator writes it, from "Title:" to
     * "Binary:\n" included, with SVCD_SPICE_POINTS where the number of
     * points goes.  Real data only, one double per variable per point. */
    const char *header;
    size_t nvars;             /* variables, as in the raw file */
    const char *const *names; /* as in the header ("time", "v(out)") */
    const char *const *units; /* physical units ("s", "V", "A"), NULL or
                                 entries NULL: none */
    const char *scope;        /* the scope the variables are in ("tran1") */
    double t_stop;            /* the run's end, s: picks the store unit (the
                                 finest of as .. s it fits); 0: 1 fs */
    size_t axis;              /* which variable is time (0 unless a sweep's
                                 parameters come first) */
} svcd_spice_opts;

svcd_spice *svcd_spice_open(const char *dir, const svcd_spice_opts *o, char *err,
                            size_t errlen);
/* One accepted point: the variables' values, values[axis] the time in s.
 * The store's time goes on: a point no later than the one before is
 * written one store unit after it, and a point earlier than it (the next
 * run of a sweep, from 0 again) starts a stretch of store time after it;
 * the exact time is kept either way, and the raw file has it.  Between
 * two runs of a sweep the slopes are 0.  0 or -1. */
int svcd_spice_point(svcd_spice *s, const double *values);
/* The points given so far */
unsigned long long svcd_spice_points(const svcd_spice *s);
/* The last point, the end of the run, close.  Frees s.  0 or -1. */
int svcd_spice_close(svcd_spice *s, char *err, size_t errlen);

/* The raw file of the store dir, to f (svcd_spice_raw) or into a buffer
 * of malloc (*buf, *len).  -1 (err) for a store that is not such a run. */
int svcd_spice_raw(const char *dir, FILE *f, char *err, size_t errlen);
int svcd_spice_raw_mem(const char *dir, char **buf, size_t *len, char *err, size_t errlen);
/* Whether the store dir is a SPICE run (svcd_spice_open's) */
int svcd_spice_is_run(const char *dir);

/* The mount point of svcdfs: $SVCDFS_MOUNT, else $XDG_RUNTIME_DIR/svcdfs,
 * else $HOME/.cache/svcd/rawfs.  Into buf; 0 or -1. */
int svcd_spice_fs_mount(char *buf, size_t n);
/* raw (a path) made to be the raw file of the store dir: a symbolic link
 * to it in svcdfs, svcdfs mounted first if it is not; with
 * $SVCD_RAW=file, or where svcdfs cannot be had, the file itself.
 * $SVCD_RAW=none: nothing.  Whatever was at raw goes.  0 (*how: "link",
 * "file", "none"; how may be NULL) or -1. */
int svcd_spice_link_raw(const char *dir, const char *raw, const char **how, char *err,
                        size_t errlen);

#ifdef __cplusplus
}
#endif
#endif
