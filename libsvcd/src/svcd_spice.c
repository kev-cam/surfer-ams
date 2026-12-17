/* SPDX-License-Identifier: GPL-3.0-or-later
 * SPDX-FileCopyrightText: 2026 D. Kevin Cameron
 *
 * A SPICE run as a store, and the SPICE3 raw file of it made again
 * (svcd_spice.h).
 */
#ifndef _GNU_SOURCE
#define _GNU_SOURCE
#endif
#include "svcd_spice.h"
#include "svcd.h"
#include "svcd_nvc.h"
#include "svcd_nvcw.h"

#include <errno.h>
#include <fcntl.h>
#include <math.h>
#include <spawn.h>
#include <stdarg.h>
#include <stdint.h>
#include <stdlib.h>
#include <string.h>
#include <sys/file.h>
#include <sys/stat.h>
#include <sys/wait.h>
#include <unistd.h>

extern char **environ;

static int fail(char *err, size_t errlen, const char *fmt, ...)
{
    if (err && errlen) {
        va_list ap;
        va_start(ap, fmt);
        vsnprintf(err, errlen, fmt, ap);
        va_end(ap);
    }
    return -1;
}

/*----------------------------------------------------------------------
 * Writing
 */
struct svcd_spice {
    svcd_nvcw *w;
    size_t n, axis;      /* the store's variables (a complex raw variable
                            is two), and which one is the axis */
    int *var;            /* the nvcw variable of each of them */
    double *prev;        /* the point given last, not written yet */
    double *level;       /* the last event written per variable */
    double *slope;
    int have_prev, written;
    int32_t exp;         /* the store unit, 10^exp s */
    int by_point;        /* the time: the point's number */
    uint64_t tick;       /* the store time of the point written last */
    uint64_t base;       /* store time - the point's time (sweeps) */
    double t_last;       /* the time of the point written last */
    unsigned long long points;
    char *dir;           /* the store */
    char *raw;           /* the raw file to write at the close, or NULL */
};

static char *clean_name(const char *s)
{
    char *c = strdup(s && *s ? s : "_");
    if (!c) return NULL;
    for (char *p = c; *p; ++p)
        if ((unsigned char)*p <= ' ' || *p == '$' || *p == 0x7f) *p = '_';
    return c;
}

static double pow10i(int k)
{
    double p = 1.0;
    for (int i = 0; i < k; ++i) p *= 10.0;
    return p;
}

static int raw_link(const char *dir, const char *raw);

/* The scope and the variables */
static int declare(svcd_spice *s, const svcd_spice_opts *o)
{
    char *scope = clean_name(o->scope ? o->scope : "spice");
    int r = scope && svcd_nvcw_scope(s->w, "module", scope) >= 0 ? 0 : -1;
    free(scope);
    const size_t parts = o->complex ? 2 : 1;
    for (size_t i = 0; r == 0 && i < s->n; ++i) {
        const size_t rv = i / parts; /* the raw variable */
        char *name = clean_name(o->names[rv]);
        if (name && parts == 2) {
            /* re(NAME), im(NAME): Xyce's names for the parts */
            size_t len = strlen(name) + 5;
            char *part = (char *)malloc(len);
            if (part) snprintf(part, len, "%s(%s)", i % 2 ? "im" : "re", name);
            free(name);
            name = part;
        }
        const char *unit = o->units ? o->units[rv] : NULL;
        s->var[i] = name ? svcd_nvcw_real(s->w, name, 0, unit && *unit ? unit : NULL) : -1;
        free(name);
        r = s->var[i] < 0 ? -1 : 0;
    }
    return r;
}

svcd_spice *svcd_spice_open(const char *dir, const svcd_spice_opts *o, char *err,
                            size_t errlen)
{
    if (!o || !o->header || o->nvars < 1 || !o->names) {
        fail(err, errlen, "svcd_spice_open: a header and at least the axis");
        return NULL;
    }
    if (o->axis >= o->nvars) {
        fail(err, errlen, "svcd_spice_open: the axis is not one of the variables");
        return NULL;
    }
    if (!strstr(o->header, SVCD_SPICE_POINTS)) {
        fail(err, errlen, "svcd_spice_open: the header has no %s", SVCD_SPICE_POINTS);
        return NULL;
    }
    /* The finest unit the run fits, with room: 2^62 units.  Not given: 1 fs
     * (4600 s), or for an axis in Hz 1 uHz (4.6 THz) */
    int32_t exp = -15;
    const char *axis_unit = o->units ? o->units[o->axis] : NULL;
    if (o->t_stop <= 0 && axis_unit && !strcmp(axis_unit, "Hz")) exp = -6;
    if (o->t_stop > 0 && !o->by_point) {
        static const int32_t exps[] = {-18, -15, -12, -9, -6, -3, 0};
        for (size_t i = 0; i < sizeof exps / sizeof exps[0]; ++i) {
            exp = exps[i];
            if (o->t_stop * pow10i(-exp) < 4.6e18) break;
        }
    }
    svcd_spice *s = (svcd_spice *)calloc(1, sizeof *s);
    size_t infolen = strlen(SVCD_SPICE_INFO) + strlen(o->header) + 1;
    char *info = (char *)malloc(infolen);
    if (!s || !info) {
        free(s);
        free(info);
        fail(err, errlen, "out of memory");
        return NULL;
    }
    snprintf(info, infolen, "%s%s", SVCD_SPICE_INFO, o->header);
    s->n = o->complex ? 2 * o->nvars : o->nvars;
    s->axis = o->complex ? 2 * o->axis : o->axis;
    s->exp = exp;
    s->by_point = o->by_point;
    s->var = (int *)calloc(s->n, sizeof *s->var);
    s->prev = (double *)calloc(s->n, sizeof *s->prev);
    s->level = (double *)calloc(s->n, sizeof *s->level);
    s->slope = (double *)calloc(s->n, sizeof *s->slope);
    svcd_nvcw_opts no = {NULL, exp, info, 0, NULL, NULL};
    if (!o->by_point && axis_unit && *axis_unit && strcmp(axis_unit, "s") && o->names &&
        o->names[o->axis]) {
        /* not time: a frequency sweep (its times are Hz) */
        no.axis_name = o->names[o->axis];
        no.axis_unit = axis_unit;
    }
    if (s->var && s->prev && s->level && s->slope) s->w = svcd_nvcw_open(dir, &no, err, errlen);
    free(info);
    if (!s->w) goto bad;
    if (declare(s, o) < 0 || svcd_nvcw_upscope(s->w) < 0 || svcd_nvcw_begin(s->w) < 0) {
        fail(err, errlen, "svcd_spice_open: the variables of %s", dir);
        goto bad;
    }
    s->dir = strdup(dir);
    if (!s->dir) goto bad;
    if (o->raw) {
        /* the raw file: a link now (it shows the run as it goes, and what
         * it got to if it is killed), else the file at the close */
        const char *mode = getenv("SVCD_RAW");
        if (!(mode && !strcmp(mode, "none"))) {
            (void)unlink(o->raw);
            if ((mode && !strcmp(mode, "file")) || raw_link(dir, o->raw) < 0) {
                s->raw = strdup(o->raw);
                if (!s->raw) goto bad;
            }
        }
    }
    return s;
bad:
    if (s->w) {
        svcd_time zero;
        svcd_time_set(&zero, 0, 0, s->exp);
        svcd_nvcw_close(s->w, &zero, NULL, 0);
    }
    free(s->dir);
    free(s->var);
    free(s->prev);
    free(s->level);
    free(s->slope);
    free(s);
    return NULL;
}

/* The store time of a point at t seconds: after the one before.  A point
 * earlier than the one before (the next run of a sweep, which starts
 * again at 0) starts a new stretch of store time just after it. */
static int point_time(svcd_spice *s, double t, svcd_time *out)
{
    if (s->by_point) {
        s->tick = s->written ? s->tick + 1 : 0;
        s->t_last = t;
        svcd_time_set(out, s->tick, 0, s->exp);
        return 0;
    }
    /* (rounded to the nearest unit; libsvcd needs no libm) */
    double ticks = t > 0 ? t * pow10i(-s->exp) + 0.5 : 0.0;
    uint64_t raw = ticks < 1.8e19 ? (uint64_t)ticks : UINT64_MAX / 2;
    if (s->written && t < s->t_last) s->base = s->tick + 1 - raw;
    uint64_t tick = raw + s->base;
    if (s->written && tick <= s->tick) tick = s->tick + 1;
    s->tick = tick;
    s->t_last = t;
    svcd_time_set(out, tick, 0, s->exp);
    return 0;
}

/* The point p, with the slopes to next (NULL: the last, levels) */
static int write_point(svcd_spice *s, const double *p, const double *next)
{
    svcd_time t;
    const size_t ax = s->axis;
    point_time(s, p[ax], &t);
    if (svcd_nvcw_time(s->w, &t) < 0) return -1;
    /* the axis: its exact value, every point (the point is a step of the
     * store even where nothing else changes) */
    if (svcd_nvcw_level(s->w, s->var[ax], p[ax]) < 0) return -1;
    /* (by point: the line from one point to the next in store time) */
    const double dt = !next ? 0.0 : s->by_point ? pow10i(s->exp) : next[ax] - p[ax];
    for (size_t i = 0; i < s->n; ++i) {
        if (i == ax) continue;
        double slope = 0.0;
        if (next && dt > 0) {
            slope = (next[i] - p[i]) / dt;
            if (!isfinite(slope)) slope = 0.0;
        }
        /* a level that stays as it is needs no event */
        if (s->written && slope == 0.0 && s->slope[i] == 0.0 &&
            memcmp(&p[i], &s->level[i], sizeof(double)) == 0)
            continue;
        int r = slope != 0.0 ? svcd_nvcw_slope(s->w, s->var[i], p[i], slope)
                             : svcd_nvcw_level(s->w, s->var[i], p[i]);
        if (r < 0) return -1;
        s->level[i] = p[i];
        s->slope[i] = slope;
    }
    s->written = 1;
    return svcd_nvcw_end_step(s->w);
}

int svcd_spice_point(svcd_spice *s, const double *values)
{
    if (!s || !values) return -1;
    if (s->have_prev && write_point(s, s->prev, values) < 0) return -1;
    memcpy(s->prev, values, s->n * sizeof(double));
    s->have_prev = 1;
    s->points++;
    return 0;
}

unsigned long long svcd_spice_points(const svcd_spice *s)
{
    return s ? s->points : 0;
}

int svcd_spice_close(svcd_spice *s, char *err, size_t errlen)
{
    if (!s) return -1;
    int r = 0;
    if (s->have_prev && write_point(s, s->prev, NULL) < 0)
        r = fail(err, errlen, "svcd_spice: the last point");
    svcd_time end;
    svcd_time_set(&end, s->tick, 0, s->exp);
    /* (no point: the run ends at 0) */
    if (svcd_nvcw_close(s->w, &end, err, errlen) < 0) r = -1;
    if (r == 0 && s->raw) {
        FILE *f = fopen(s->raw, "wb");
        if (!f) {
            r = fail(err, errlen, "%s: %s", s->raw, strerror(errno));
        } else {
            r = svcd_spice_raw(s->dir, f, err, errlen);
            if (fclose(f) != 0 && r == 0) r = fail(err, errlen, "%s: %s", s->raw, strerror(errno));
        }
    }
    free(s->dir);
    free(s->raw);
    free(s->var);
    free(s->prev);
    free(s->level);
    free(s->slope);
    free(s);
    return r;
}

/*----------------------------------------------------------------------
 * The raw file where the simulator would have written it
 */
/* whether a user's svcdfs is shared with other users: /etc/fuse.conf
 * ($SVCDFS_FUSE_CONF, for tests: it only decides what is asked for; fusermount3
 * reads the real one) has user_allow_other, or root; not SVCDFS_PRIVATE=1 */
int svcd_spice_fs_shared(void)
{
    const char *priv = getenv("SVCDFS_PRIVATE");
    if (priv && *priv && strcmp(priv, "0")) return 0;
    if (geteuid() == 0) return 1;
    const char *conf = getenv("SVCDFS_FUSE_CONF");
    FILE *f = fopen(conf && *conf ? conf : "/etc/fuse.conf", "r");
    if (!f) return 0;
    char line[512];
    int yes = 0;
    while (fgets(line, sizeof line, f)) {
        char *p = line;
        while (*p == ' ' || *p == '\t') ++p;
        size_t k = strlen("user_allow_other");
        if (!strncmp(p, "user_allow_other", k) && strchr(" \t\r\n", p[k])) yes = 1;
    }
    fclose(f);
    return yes;
}

/* /proc/self/mountinfo's mount point field, unescaped (\040 and so on) */
static void unescape_mi(char *s)
{
    char *d = s;
    for (; *s; ++s, ++d) {
        if (s[0] == '\\' && s[1] >= '0' && s[1] <= '3' && s[2] >= '0' && s[2] <= '7' &&
            s[3] >= '0' && s[3] <= '7') {
            *d = (char)((s[1] - '0') << 6 | (s[2] - '0') << 3 | (s[3] - '0'));
            s += 3;
        } else {
            *d = *s;
        }
    }
    *d = 0;
}

/* what is mounted at mnt (a full path): 0 nothing, 1 this user's svcdfs
 * (the kernel's user_id, which a file system cannot make up), -1 anything
 * else */
static int mount_at(const char *mnt)
{
    FILE *f = fopen("/proc/self/mountinfo", "r");
    if (!f) return -1;
    char line[8192];
    int r = 0;
    char uid[32];
    snprintf(uid, sizeof uid, "user_id=%u", (unsigned)getuid());
    while (fgets(line, sizeof line, f)) {
        /* id parent maj:min root mountpoint opts [optional...] - fstype source superopts */
        char *fld[5], *save = NULL, *p = line;
        int i;
        for (i = 0; i < 5; ++i, p = NULL)
            if (!(fld[i] = strtok_r(p, " ", &save))) break;
        if (i < 5) continue;
        char *rest = save;
        unescape_mi(fld[4]);
        if (strcmp(fld[4], mnt)) continue;
        char *dash = rest ? strstr(rest, " - ") : NULL;
        if (!dash) { r = -1; continue; }
        char fstype[64] = "", src[256] = "", opts[1024] = "";
        if (sscanf(dash + 3, "%63s %255s %1023s", fstype, src, opts) < 3) { r = -1; continue; }
        int ours = !strcmp(fstype, "fuse.svcdfs");
        if (ours) {
            ours = 0;
            for (char *o = strtok_r(opts, ",", &save); o; o = strtok_r(NULL, ",", &save))
                if (!strcmp(o, uid)) ours = 1;
        }
        /* (the last mount at a place is the one seen) */
        r = ours ? 1 : -1;
    }
    fclose(f);
    return r;
}

/* the shared place /tmp/svcdfs-UID usable: made if missing; a directory of
 * this user's that no one else can write, or this user's svcdfs mounted
 * there (else someone else's: not used) */
static int shared_dir(char *buf, size_t n)
{
    if (snprintf(buf, n, "/tmp/svcdfs-%u", (unsigned)getuid()) >= (int)n) return -1;
    int m = mount_at(buf);
    if (m == 1) return 0;
    if (m < 0) return -1;
    struct stat sb;
    if (lstat(buf, &sb) < 0) {
        if (errno != ENOENT || mkdir(buf, 0755) < 0) return -1;
        if (chmod(buf, 0755) < 0 || lstat(buf, &sb) < 0) return -1;
    }
    if (!S_ISDIR(sb.st_mode) || sb.st_uid != getuid() || (sb.st_mode & 022)) return -1;
    return 0;
}

int svcd_spice_fs_mount(char *buf, size_t n)
{
    const char *m = getenv("SVCDFS_MOUNT");
    if (m && *m) return snprintf(buf, n, "%s", m) < (int)n ? 0 : -1;
    if (svcd_spice_fs_shared() && shared_dir(buf, n) == 0) return 0;
    const char *x = getenv("XDG_RUNTIME_DIR");
    struct stat sb;
    if (x && *x && stat(x, &sb) == 0 && S_ISDIR(sb.st_mode))
        return snprintf(buf, n, "%s/svcdfs", x) < (int)n ? 0 : -1;
    const char *h = getenv("HOME");
    if (!h || !*h) return -1;
    return snprintf(buf, n, "%s/.cache/svcd/rawfs", h) < (int)n ? 0 : -1;
}

/* Whether svcdfs is mounted at mnt: 0 no, 1 one older than
 * SVCD_SPICE_FS_PROTO, 2 yes (the marker file svcdfs keeps at its root
 * says which), -1 something else is mounted there (another user's, say:
 * not to be used or unmounted) */
static int fs_mounted(const char *mnt)
{
    char *full = realpath(mnt, NULL);
    int at = full ? mount_at(full) : 0;
    free(full);
    if (at < 0) return -1;
    if (at == 0) return 0;
    char p[4096], buf[64] = "";
    if (snprintf(p, sizeof p, "%s/.svcdfs", mnt) >= (int)sizeof p) return 0;
    int fd = open(p, O_RDONLY | O_CLOEXEC);
    if (fd < 0) return 1;
    ssize_t n = read(fd, buf, sizeof buf - 1);
    close(fd);
    int proto = 0;
    if (n > 0 && sscanf(buf, "svcdfs %d", &proto) != 1) proto = 0;
    return proto >= SVCD_SPICE_FS_PROTO ? 2 : 1;
}

static int run_wait(char *const argv[])
{
    pid_t pid;
    int status;
    if (posix_spawnp(&pid, argv[0], NULL, NULL, argv, environ) != 0) return -1;
    while (waitpid(pid, &status, 0) < 0)
        if (errno != EINTR) return -1;
    return WIFEXITED(status) && WEXITSTATUS(status) == 0 ? 0 : -1;
}

static int mkdirs(const char *path)
{
    char p[4096];
    if (snprintf(p, sizeof p, "%s", path) >= (int)sizeof p) return -1;
    for (char *s = p + 1; *s; ++s) {
        if (*s != '/') continue;
        *s = 0;
        if (mkdir(p, 0700) < 0 && errno != EEXIST) return -1;
        *s = '/';
    }
    return mkdir(p, 0700) < 0 && errno != EEXIST ? -1 : 0;
}

/* svcdfs mounted at mnt, started if it is not (one starter at a time); an
 * older one is unmounted first (lazily: open raw files keep it until they
 * are closed) */
static int fs_ensure(const char *mnt)
{
    if (fs_mounted(mnt) == 2) return 0;
    if (mkdirs(mnt) < 0) return -1;
    char lock[4096];
    if (snprintf(lock, sizeof lock, "%s.lock", mnt) >= (int)sizeof lock) return -1;
    int fd = open(lock, O_RDWR | O_CREAT | O_CLOEXEC | O_NOFOLLOW, 0600);
    if (fd < 0) return -1;
    struct stat lb;
    if (fstat(fd, &lb) < 0 || lb.st_uid != getuid()) {
        close(fd);
        return -1;
    }
    int r = -1;
    if (flock(fd, LOCK_EX) == 0) {
        int m = fs_mounted(mnt);
        if (m == 1) {
            char *um[] = {(char *)"fusermount3", (char *)"-u", (char *)"-z", (char *)mnt, (char *)NULL};
            (void)run_wait(um);
            m = fs_mounted(mnt);
        }
        if (m == 2) {
            r = 0;
        } else if (m == 0) {
            const char *bin = getenv("SVCDFS");
            char *argv[] = {(char *)(bin && *bin ? bin : "svcdfs"), (char *)mnt, (char *)NULL};
            /* svcdfs returns once it is mounted (it goes on in the
             * background) */
            (void)run_wait(argv);
            r = fs_mounted(mnt) == 2 ? 0 : -1;
        }
    }
    close(fd);
    return r;
}

/* raw a symbolic link to the raw file of the store dir in svcdfs (mounted
 * if it is not): 0, or -1 (nothing made) */
static int raw_link(const char *dir, const char *raw)
{
    char mnt[4096], target[8192];
    char *rdir = realpath(dir, NULL);
    int r = -1;
    /* the raw file's place in svcdfs: the store's absolute path, with .raw
     * for the store's own suffix */
    if (rdir && svcd_spice_fs_mount(mnt, sizeof mnt) == 0 && fs_ensure(mnt) == 0) {
        size_t n = strlen(rdir);
        if (n > 5 && !strcmp(rdir + n - 5, ".svcd")) rdir[n - 5] = 0;
        if (snprintf(target, sizeof target, "%s%s.raw", mnt, rdir) < (int)sizeof target &&
            symlink(target, raw) == 0)
            r = 0;
    }
    free(rdir);
    return r;
}

int svcd_spice_link_raw(const char *dir, const char *raw, const char **how, char *err,
                        size_t errlen)
{
    const char *mode = getenv("SVCD_RAW");
    if (how) *how = "none";
    if (mode && !strcmp(mode, "none")) return 0;
    (void)unlink(raw);
    if (!(mode && !strcmp(mode, "file")) && raw_link(dir, raw) == 0) {
        if (how) *how = "link";
        return 0;
    }
    /* the file itself */
    FILE *f = fopen(raw, "wb");
    if (!f) return fail(err, errlen, "%s: %s", raw, strerror(errno));
    int r = svcd_spice_raw(dir, f, err, errlen);
    if (fclose(f) != 0 && r == 0) r = fail(err, errlen, "%s: %s", raw, strerror(errno));
    if (r == 0 && how) *how = "file";
    return r;
}
