/* SPDX-License-Identifier: GPL-3.0-or-later
 * SPDX-FileCopyrightText: 2026 D. Kevin Cameron
 *
 * A SPICE run as a store, and the SPICE3 raw file of it made again.
 *
 * What an analog simulator (Xyce, VACASK) writes instead of a binary raw
 * file: an nvc-dialect store (svcd_nvcw) of its variables as events, each
 * point a level with the slope to the next point, so the store is the
 * straight lines between the points -- what a raw file's reader draws.
 * The axis is the store's time: a transient's time, or the frequency of an
 * AC, noise or harmonic-balance run (Hz counted as s), or a sweep's
 * parameter.  Complex data (svcd_spice_opts.complex) is two real variables
 * per raw variable, "re(NAME)" and "im(NAME)", in the raw file's order.  An event is written when the
 * next point is given (the slope is known then, exactly); the last point
 * is a level.  The points' exact double times are kept (the axis is a
 * variable, as in the raw file), and so is the raw file's header text:
 * svcd_spice_raw() gives back the raw file the simulator would have
 * written, the same header with the number of points, then the same
 * doubles, bit for bit.
 *
 *   s = svcd_spice_open(dir, &o, err, sizeof err);   (o: header, variables,
 *                                                     raw: "tran1.raw")
 *   for each accepted point:
 *       svcd_spice_point(s, values);   (values[o.axis]: the axis, e.g. time in s)
 *   svcd_spice_close(s, err, sizeof err);
 *
 * The raw file appears where the simulator would have written it,
 * without its bytes being stored anywhere: a symbolic link into svcdfs
 * (tools/svcdfs.c), the FUSE file system that makes the raw file from the
 * store when it is read, mounted on demand.  It is there from the open, as
 * a raw file being written is: a reader sees the points so far, and those
 * of a run that was killed.  Where svcdfs cannot be had (no svcdfs, no
 * FUSE) the raw file is written as a file at the close, so a reader always
 * finds it once the run is done.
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
/* What svcdfs's root file .svcdfs says ("svcdfs 5\n"): what it can do.  2:
 * the raw files of runs that are going on or were killed; 3: those can be
 * mapped (no direct I/O); 4: a directory named X.raw is a directory; 5:
 * files' own owners and modes, checked by the kernel, and shared with other
 * users where fuse.conf allows it.  A writer that finds an older svcdfs
 * mounted mounts its own (svcd_spice_link_raw). */
#define SVCD_SPICE_FS_PROTO 5
/* What the store's INFO section starts with */
#define SVCD_SPICE_INFO "svcd-spice-raw 1\n"

typedef struct svcd_spice svcd_spice;

typedef struct svcd_spice_opts {
    /* The raw file's header as the simulator writes it, from "Title:" to
     * "Binary:\n" included, with SVCD_SPICE_POINTS where the number of
     * points goes.  One double per variable per point, two (real,
     * imaginary) with complex. */
    const char *header;
    size_t nvars;             /* variables, as in the raw file */
    const char *const *names; /* as in the header ("time", "v(out)") */
    const char *const *units; /* physical units ("s", "V", "A"), NULL or
                                 entries NULL: none */
    const char *scope;        /* the scope the variables are in ("tran1") */
    double t_stop;            /* the axis's last value (s, Hz): picks the
                                 store unit (the finest of as .. s it fits);
                                 0: 1 fs, or 1 uHz for an axis whose unit
                                 is "Hz" (up to 4.6 THz) */
    size_t axis;              /* which variable is the axis: time, frequency
                                 (0 unless a sweep's parameters come first) */
    const char *raw;          /* the raw file, where the simulator would have
                                 written it (NULL: none): made at the open as
                                 svcd_spice_link_raw() makes it, so a link
                                 shows the run as it goes (and as far as it
                                 got if the run is killed); a file is written
                                 at the close */
    int complex;              /* complex data ("Flags: complex"): each point
                                 is 2 * nvars doubles, real and imaginary
                                 parts, as in the raw file; the axis is the
                                 real part of its variable */
    int by_point;             /* an axis that is no time or frequency (a DC
                                 sweep, an operating point): the store's
                                 time is the point's number, one store unit
                                 (1 fs) a point, and the store has no axis
                                 of its own; the axis variable's values are
                                 kept as they are, as every variable's */
} svcd_spice_opts;

svcd_spice *svcd_spice_open(const char *dir, const svcd_spice_opts *o, char *err,
                            size_t errlen);
/* One point: the variables' values (2 * nvars with complex), the axis's
 * value at values[axis] (values[2 * axis] with complex), the time in s.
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
 * of malloc (*buf, *len): the points saved, and on the host of the writer
 * those it has not saved yet (a run going on, or one that was killed:
 * *live, if live is not NULL, is then 1).  -1 (err) for a store that is
 * not such a run. */
int svcd_spice_raw(const char *dir, FILE *f, char *err, size_t errlen);
int svcd_spice_raw_mem(const char *dir, char **buf, size_t *len, int *live, char *err,
                       size_t errlen);
/* Whether the store dir is a SPICE run (svcd_spice_open's) */
int svcd_spice_is_run(const char *dir);

/* The mount point of svcdfs: $SVCDFS_MOUNT; else, if it is shared
 * (svcd_spice_fs_shared), /tmp/svcdfs-UID (where other users can reach
 * it; not if it is someone else's); else $XDG_RUNTIME_DIR/svcdfs, else
 * $HOME/.cache/svcd/rawfs.  Into buf; 0 or -1. */
int svcd_spice_fs_mount(char *buf, size_t n);
/* Whether this user's svcdfs is shared with other users (allow_other: root,
 * or user_allow_other in /etc/fuse.conf; not with SVCDFS_PRIVATE=1).  They
 * read the raw files of the stores they may read, no others. */
int svcd_spice_fs_shared(void);
/* raw (a path) made to be the raw file of the store dir: a symbolic link
 * to it in svcdfs, svcdfs mounted first if it is not; with
 * $SVCD_RAW=file, or where svcdfs cannot be had, the file itself.
 * $SVCD_RAW=none: nothing.  Whatever was at raw goes.  0 (*how: "link",
 * "file", "none"; how may be NULL) or -1. */
int svcd_spice_link_raw(const char *dir, const char *raw, const char **how, char *err,
                        size_t errlen);

/* The raw file of another simulator as a store: a SPICE3 raw file (binary
 * or text, of several plots too: ngspice's, Xyce's .STEP, whose plots
 * after the first have no Title: and get the first's) or LTspice's (UTF-16 header,
 * float32 values, fastaccess too), plot number `plot` (from 1) of it into
 * the store dir, as svcd_spice_open writes them (the header kept, so svcd
 * export-raw gives back a SPICE3 binary raw file of it).  The variables
 * are in the scope `scope`, or (NULL) one named as ngspice names plots:
 * tran1, ac1, op1, noise2, ... (Xyce's own stores have tran, ac, ...;
 * VACASK's the raw file's name, tran1 for its tran1.raw).  dir
 * NULL: nothing is written, info is filled (plot 0: about the file only).
 * The store unit is the one Xyce's and VACASK's own stores have (1 fs; 1
 * uHz for a frequency axis), finer only where the run does not fit it;
 * a plot with no time or frequency (a DC sweep, an operating point) is
 * stored by point (svcd_spice_opts.by_point).  A run cut short (the last
 * plot of the file: fewer points than its header says, or part of a
 * point) is imported as far as its last whole point (info->truncated).
 * 0 or -1. */
typedef struct svcd_spice_import_info {
    int plots;                 /* in the file */
    int plot;                  /* the one looked at (0: none) */
    unsigned long long points; /* its points */
    size_t nvars;              /* its variables, the axis one of them */
    int complex;
    int truncated;             /* fewer points than its header says */
    char plotname[128];        /* "Transient Analysis" */
    char scope[64];            /* "tran1" (or the scope given) */
    const char *dialect;       /* "SPICE3 binary", "SPICE3 text", "LTspice binary", ... */
} svcd_spice_import_info;

int svcd_spice_import(const char *raw, const char *dir, int plot, const char *scope,
                      svcd_spice_import_info *info, char *err, size_t errlen);

#ifdef __cplusplus
}
#endif
#endif
