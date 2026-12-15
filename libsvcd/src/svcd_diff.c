/* SPDX-License-Identifier: GPL-3.0-or-later
 * SPDX-FileCopyrightText: 2026 D. Kevin Cameron
 *
 * The first divergence of two runs (svcd_diff.h).
 *
 * Both stores are replayed (svcd_nvc_xreplay_segments) a segment at a
 * time, the one that is behind first; each wanted signal's changes go to
 * a track per store.  When both are known up to H, the times up to
 * H - ttol are checked (a check at t looks at the other run over
 * [t - ttol, t + ttol]) and the tracks are cut back to what later checks
 * can still look at.  Times are zs ticks (10^-21 s) in 128 bits: every
 * time of a store fits (svcd.h).
 */
#include "svcd_diff.h"
#include "svcd_nvc.h"
#include "svcd_internal.h"

#include <stdio.h>
#include <stdlib.h>
#include <string.h>

/* zs ticks */
typedef struct zt {
    uint64_t lo, hi;
} zt;

static const zt ZT_INF = {UINT64_MAX, UINT64_MAX};

static int zt_cmp(zt a, zt b)
{
    if (a.hi != b.hi) return a.hi < b.hi ? -1 : 1;
    if (a.lo != b.lo) return a.lo < b.lo ? -1 : 1;
    return 0;
}

static int zt_inf(zt a) { return a.lo == UINT64_MAX && a.hi == UINT64_MAX; }

static zt zt_add(zt a, zt b) /* saturating */
{
    if (zt_inf(a) || zt_inf(b)) return ZT_INF;
    zt r;
    r.lo = a.lo + b.lo;
    r.hi = a.hi + b.hi + (r.lo < a.lo);
    if (r.hi < a.hi || (r.hi == a.hi && r.lo < a.lo)) return ZT_INF;
    return r;
}

static zt zt_sub(zt a, zt b) /* a - b, 0 when b > a */
{
    if (zt_cmp(a, b) <= 0) return (zt){0, 0};
    if (zt_inf(a)) return ZT_INF;
    zt r;
    r.lo = a.lo - b.lo;
    r.hi = a.hi - b.hi - (a.lo < b.lo);
    return r;
}

static zt zt_min(zt a, zt b) { return zt_cmp(a, b) <= 0 ? a : b; }

static double zt_dbl(zt a) { return (double)a.hi * 18446744073709551616.0 + (double)a.lo; }

static zt zt_of_dbl(double d)
{
    zt r = {0, 0};
    if (!(d > 0)) return r;
    if (d >= 1.7e38) return ZT_INF;
    double h = d / 18446744073709551616.0;
    r.hi = (uint64_t)h;
    double rest = d - (double)r.hi * 18446744073709551616.0;
    if (rest < 0) rest = 0;
    r.lo = rest >= 18446744073709551615.0 ? UINT64_MAX : (uint64_t)rest;
    return r;
}

static int zt_of(const svcd_time *t, zt *out)
{
    svcd_time z;
    if (svcd_time_rescale(t, -21, &z) != 0) return -1;
    out->lo = z.lo;
    out->hi = z.hi;
    return 0;
}

static void zt_time(zt a, svcd_time *t)
{
    svcd_time_set(t, a.lo, a.hi, -21);
    svcd_time_canon(t);
}

/* A change of one signal in one run */
enum { CP_REAL = 1, CP_SLOPE = 2, CP_UNREC = 4 };
typedef struct cp {
    zt t;
    uint32_t flags;
    double level, slope;
    svcd_time t_event;
    char *tok; /* not real: the token */
    size_t toklen;
} cp;

typedef struct track {
    cp *v;
    size_t head, n, cap; /* the changes are v[head .. n) */
} track;

typedef struct side {
    svcd_store *s;
    size_t nsegs, next;
    int done;
    zt known; /* every step up to here is in the tracks */
    zt end;
    uint32_t nh; /* handles */
    track *tr;
    uint8_t *want, *real;
    zt now;
    int oom, bad_time;
} side;

static void cp_free(cp *c)
{
    free(c->tok);
    c->tok = NULL;
}

static cp *track_push(side *sd, uint32_t h)
{
    track *t = &sd->tr[h];
    if (t->n == t->cap) {
        if (t->head > 0 && t->head * 2 >= t->n) {
            memmove(t->v, t->v + t->head, (t->n - t->head) * sizeof *t->v);
            t->n -= t->head;
            t->head = 0;
        } else {
            size_t cap = t->cap ? t->cap * 2 : 8;
            cp *v = (cp *)realloc(t->v, cap * sizeof *v);
            if (!v) {
                sd->oom = 1;
                return NULL;
            }
            t->v = v;
            t->cap = cap;
        }
    }
    /* A second change in one step (a continuation): it replaces the first */
    if (t->n > t->head && !zt_cmp(t->v[t->n - 1].t, sd->now)) {
        cp *c = &t->v[t->n - 1];
        cp_free(c);
        memset(c, 0, sizeof *c);
        c->t = sd->now;
        return c;
    }
    cp *c = &t->v[t->n++];
    memset(c, 0, sizeof *c);
    c->t = sd->now;
    return c;
}

static const cp *track_last(const track *t) { return t->n > t->head ? &t->v[t->n - 1] : NULL; }

static void sink_time(void *user, const svcd_time *t, int kind)
{
    side *sd = (side *)user;
    zt z;
    (void)kind;
    if (zt_of(t, &z)) {
        sd->bad_time = 1;
        return;
    }
    sd->now = z;
}

static void sink_value(void *user, uint32_t h, const char *tok, size_t len)
{
    side *sd = (side *)user;
    if (h >= sd->nh || !sd->want[h] || sd->oom) return;
    const cp *last = track_last(&sd->tr[h]);
    if (last && !(last->flags & CP_REAL) && last->toklen == len && !memcmp(last->tok, tok, len))
        return;
    char *copy = (char *)malloc(len + 1);
    if (!copy) {
        sd->oom = 1;
        return;
    }
    memcpy(copy, tok, len);
    copy[len] = 0;
    cp *c = track_push(sd, h);
    if (!c) {
        free(copy);
        return;
    }
    c->tok = copy;
    c->toklen = len;
}

static void sink_event(void *user, const svcd_nvc_event *ev)
{
    side *sd = (side *)user;
    const uint32_t h = ev->handle;
    if (h >= sd->nh || !sd->want[h] || sd->oom) return;
    uint32_t f = CP_REAL;
    if (ev->flags & SVCD_NVC_EV_UNRECORDED) f |= CP_UNREC;
    else if (ev->flags & SVCD_NVC_EV_SLOPE) f |= CP_SLOPE;
    const cp *last = track_last(&sd->tr[h]);
    if (last && last->flags == f && !memcmp(&last->level, &ev->level, 8)
        && (!(f & CP_SLOPE)
            || (!memcmp(&last->slope, &ev->slope, 8)
                && !svcd_time_cmp(&last->t_event, &ev->t_event))))
        return;
    cp *c = track_push(sd, h);
    if (!c) return;
    c->flags = f;
    c->level = ev->level;
    if (f & CP_SLOPE) {
        c->slope = ev->slope;
        c->t_event = ev->t_event;
    }
}

/* The last change at or before t (strict: before t); NULL: none */
static const cp *track_at(const track *tr, zt t, int strict)
{
    size_t lo = tr->head, hi = tr->n; /* find the first change after t (at or after, strict) */
    while (lo < hi) {
        size_t mid = lo + (hi - lo) / 2;
        int c = zt_cmp(tr->v[mid].t, t);
        if (c < 0 || (c == 0 && !strict)) lo = mid + 1;
        else hi = mid;
    }
    return lo > tr->head ? &tr->v[lo - 1] : NULL;
}

/* The index of the first change at or after t */
static size_t track_from(const track *tr, zt t)
{
    size_t lo = tr->head, hi = tr->n;
    while (lo < hi) {
        size_t mid = lo + (hi - lo) / 2;
        if (zt_cmp(tr->v[mid].t, t) < 0) lo = mid + 1;
        else hi = mid;
    }
    return lo;
}

/* A value at an instant */
enum { V_NONE = 0, V_UNREC = 1, V_TOK = 2, V_REAL = 3 };
typedef struct val {
    int kind;
    double d;
    const char *tok;
    size_t len;
} val;

static val val_of(const cp *c, zt t)
{
    val v = {V_NONE, 0, NULL, 0};
    if (!c) return v;
    if (c->flags & CP_UNREC) {
        v.kind = V_UNREC;
        return v;
    }
    if (!(c->flags & CP_REAL)) {
        v.kind = V_TOK;
        v.tok = c->tok;
        v.len = c->toklen;
        return v;
    }
    svcd_time at;
    zt_time(t, &at);
    v.kind = V_REAL;
    v.d = svcd_analog_eval(c->level, c->slope, (c->flags & CP_SLOPE) != 0, &at, &c->t_event);
    return v;
}

static double dabs(double d) { return d < 0 ? -d : d; }
static int isnan_(double d) { return d != d; }

static double tol_of(const svcd_diff_opts *o, double a, double b)
{
    double m = dabs(a) > dabs(b) ? dabs(a) : dabs(b);
    return o->abstol + o->reltol * m;
}

static int val_eq(const svcd_diff_opts *o, const val *a, const val *b)
{
    if (a->kind != b->kind) return 0;
    switch (a->kind) {
    case V_TOK: return a->len == b->len && !memcmp(a->tok, b->tok, a->len);
    case V_REAL:
        if (a->d == b->d) return 1;
        if (isnan_(a->d) || isnan_(b->d)) return isnan_(a->d) && isnan_(b->d);
        return dabs(a->d - b->d) <= tol_of(o, a->d, b->d);
    default: return 1;
    }
}

/* Whether v is a value tr has over [lo, hi]: a token it takes there, a
 * real within its range there widened by the tolerance */
static int val_within(const svcd_diff_opts *o, const val *v, const track *tr, zt lo, zt hi)
{
    double mn = 0, mx = 0;
    int have = 0, any_nan = 0, any_kind[4] = {0, 0, 0, 0};
    val w = val_of(track_at(tr, lo, 0), lo);
    size_t i = track_from(tr, lo);
    for (;;) {
        if (w.kind == V_REAL && !isnan_(w.d)) {
            if (!have || w.d < mn) mn = w.d;
            if (!have || w.d > mx) mx = w.d;
            have = 1;
        } else if (w.kind == V_REAL) {
            any_nan = 1;
        } else if (w.kind == V_TOK && v->kind == V_TOK) {
            if (val_eq(o, v, &w)) return 1;
        }
        any_kind[w.kind] = 1;
        /* the next point: the left end of the line into the next change,
         * then that change; then the right end of the window */
        if (i < tr->n && zt_cmp(tr->v[i].t, hi) <= 0) {
            const cp *c = &tr->v[i];
            if (zt_cmp(c->t, lo) > 0) {
                val left = val_of(track_at(tr, c->t, 1), c->t);
                if (left.kind == V_REAL && !isnan_(left.d)) {
                    if (!have || left.d < mn) mn = left.d;
                    if (!have || left.d > mx) mx = left.d;
                    have = 1;
                }
            }
            w = val_of(c, c->t);
            ++i;
            continue;
        }
        break;
    }
    {
        val r = val_of(track_at(tr, hi, 0), hi);
        if (r.kind == V_REAL && !isnan_(r.d)) {
            if (!have || r.d < mn) mn = r.d;
            if (!have || r.d > mx) mx = r.d;
            have = 1;
        }
    }
    switch (v->kind) {
    case V_NONE:
    case V_UNREC: return any_kind[v->kind];
    case V_TOK: return 0;
    default:
        if (isnan_(v->d)) return any_nan;
        if (!have) return 0;
        {
            double m = dabs(mn) > dabs(mx) ? dabs(mn) : dabs(mx);
            if (dabs(v->d) > m) m = dabs(v->d);
            const double tol = o->abstol + o->reltol * m;
            return v->d >= mn - tol && v->d <= mx + tol;
        }
    }
}

typedef struct pair {
    char *path;
    uint32_t ha, hb;
    int real;
    int done;
    int have_last; /* the last time checked, and that it agreed there */
    zt last;
    int grp, line;  /* a line of a spectrum (floor_dbc): its group, or -1 */
    int pend, conf; /* min_span: diverging since ph.t; confirmed */
    zt pend_t;
    int pend_est;
    svcd_diff_hit ph; /* the values where it began */
} pair;

/* The lines NAME[k].re/.im (or .i/.q, .real/.imag) of one spectrum: the
 * pairs of each line's two parts (-1: none); the peak power of the last
 * instant asked */
typedef struct group {
    long (*lines)[2];
    size_t n;
    int cached, cache_strict;
    zt cache_t;
    double peak;
} group;

typedef struct ctx {
    const svcd_diff_opts *o;
    side a, b;
    zt ttol;
    uint32_t mul;
    int32_t uexp;
    int has_unit;
    uint64_t candidates;
    zt span; /* min_span, zero: none */
    int has_span;
    double floor_ratio; /* floor_dbc as a power ratio, 0: none */
    pair *pairs;
    group *grp;
    size_t ngrp;
} ctx;

static void fmt_val(char *buf, size_t n, const val *v, const val *other)
{
    switch (v->kind) {
    case V_NONE: snprintf(buf, n, "(no value)"); return;
    case V_UNREC: snprintf(buf, n, "(not recorded)"); return;
    case V_TOK: {
        /* the token without its kind: a string's "s" ("sdone": done) */
        size_t j = 0, i0 = v->len > 1 && v->tok[0] == 's';
        for (size_t i = i0; i < v->len && j + 4 < n; ++i) {
            unsigned char ch = (unsigned char)v->tok[i];
            buf[j++] = (ch >= 0x20 && ch < 0x7f) ? (char)ch : '?';
        }
        if (v->len && j + 4 >= n) {
            buf[j++] = '.';
            buf[j++] = '.';
            buf[j++] = '.';
        }
        buf[j] = 0;
        return;
    }
    default: {
        /* 10 digits, or all 17 where 10 do not tell the two apart */
        char x[40], y[40];
        snprintf(x, sizeof x, "%.10g", v->d);
        if (other && other->kind == V_REAL) {
            snprintf(y, sizeof y, "%.10g", other->d);
            if (!strcmp(x, y)) snprintf(x, sizeof x, "%.17g", v->d);
        }
        snprintf(buf, n, "%s", x);
    }
    }
}

/* t rounded up to A's store unit, not past cap */
static zt ceil_unit(const ctx *c, zt t, zt cap)
{
    if (!c->has_unit) return t;
    svcd_time tt, r;
    int exact = 0;
    zt_time(t, &tt);
    uint64_t u = svcd_time_to_units(&tt, c->mul, c->uexp, &exact);
    if (!exact && u < UINT64_MAX - 2) ++u;
    svcd_time_from_units(&r, u, c->mul, c->uexp);
    zt z;
    if (zt_of(&r, &z)) return t;
    return zt_cmp(z, cap) > 0 ? cap : z;
}

static void make_hit(const ctx *c, const pair *p, zt t, int estimated, svcd_diff_hit *h)
{
    const track *ta = &c->a.tr[p->ha], *tb = &c->b.tr[p->hb];
    val va = val_of(track_at(ta, t, 0), t), vb = val_of(track_at(tb, t, 0), t);
    memset(h, 0, sizeof *h);
    h->what = SVCD_DIFF_VALUE;
    h->path = p->path;
    zt_time(t, &h->t);
    h->estimated = estimated;
    fmt_val(h->a, sizeof h->a, &va, &vb);
    fmt_val(h->b, sizeof h->b, &vb, &va);
}

/* A part's value in one run at t (the line into t: strict); 0 if none */
static double part_at(const side *sd, uint32_t h, zt t, int strict)
{
    val v = val_of(track_at(&sd->tr[h], t, strict), t);
    return v.kind == V_REAL && !isnan_(v.d) ? v.d : 0.0;
}

/* The power of line l of group g in run a or b */
static double line_power(const ctx *c, const group *g, size_t l, int b, zt t, int strict)
{
    double pw = 0;
    for (int part = 0; part < 2; ++part) {
        const long k = g->lines[l][part];
        if (k < 0) continue;
        const pair *p = &c->pairs[k];
        const double x = b ? part_at(&c->b, p->hb, t, strict) : part_at(&c->a, p->ha, t, strict);
        pw += x * x;
    }
    return pw;
}

/* floor_dbc: the pair is a line of a spectrum whose power in both runs is
 * below the floor under the spectrum's peak (in either run) at t, where a
 * difference is noise */
static int below_floor(ctx *c, const pair *p, zt t, int strict)
{
    if (!(c->floor_ratio > 0) || p->grp < 0) return 0;
    group *g = &c->grp[p->grp];
    if (!g->cached || g->cache_strict != strict || zt_cmp(g->cache_t, t)) {
        double peak = 0;
        for (size_t l = 0; l < g->n; ++l)
            for (int b = 0; b < 2; ++b) {
                const double pw = line_power(c, g, l, b, t, strict);
                if (pw > peak) peak = pw;
            }
        g->peak = peak;
        g->cached = 1;
        g->cache_strict = strict;
        g->cache_t = t;
    }
    if (!(g->peak > 0)) return 0;
    const double lim = g->peak * c->floor_ratio;
    return line_power(c, g, (size_t)p->line, 0, t, strict) < lim
           && line_power(c, g, (size_t)p->line, 1, t, strict) < lim;
}

/* Whether the pair diverges at t; *at: where (t, or where the lines
 * crossed the tolerance before t: *estimated) */
static int check_at(ctx *c, pair *p, zt t, int first, int left_only, zt *at, int *estimated)
{
    const svcd_diff_opts *o = c->o;
    const track *ta = &c->a.tr[p->ha], *tb = &c->b.tr[p->hb];
    const int tt = c->ttol.lo || c->ttol.hi;
    const zt wlo = zt_sub(t, c->ttol), whi = zt_add(t, c->ttol);
    ++c->candidates;
    *at = t;
    *estimated = 0;
    val va = val_of(track_at(ta, t, 0), t), vb = val_of(track_at(tb, t, 0), t);
    /* the ends of the lines into t (reals; not at the first time) */
    if (p->real && !first) {
        val la = val_of(track_at(ta, t, 1), t), lb = val_of(track_at(tb, t, 1), t);
        int bad;
        if (!tt) bad = !val_eq(o, &la, &lb);
        else bad = !val_within(o, &la, tb, wlo, whi) || !val_within(o, &lb, ta, wlo, whi);
        if (bad && below_floor(c, p, t, 1)) bad = 0;
        if (bad) {
            /* where the difference crossed the tolerance: both straight
             * from the last time checked (which agreed) to t */
            if (!tt && p->have_last && la.kind == V_REAL && lb.kind == V_REAL
                && !isnan_(la.d) && !isnan_(lb.d)) {
                val a0 = val_of(track_at(ta, p->last, 0), p->last);
                val b0 = val_of(track_at(tb, p->last, 0), p->last);
                if (a0.kind == V_REAL && b0.kind == V_REAL && !isnan_(a0.d) && !isnan_(b0.d)) {
                    const double d0 = a0.d - b0.d, d1 = la.d - lb.d;
                    const double t0 = tol_of(o, a0.d, b0.d), t1 = tol_of(o, la.d, lb.d);
                    double den, f = 1;
                    if (d1 >= 0) {
                        den = (d1 - d0) - (t1 - t0);
                        if (den > 0) f = (t0 - d0) / den;
                    } else {
                        den = -(d1 - d0) - (t1 - t0);
                        if (den > 0) f = (t0 + d0) / den;
                    }
                    if (!(f > 0)) f = 0;
                    if (f > 1) f = 1;
                    const zt span = zt_sub(t, p->last);
                    zt x = zt_add(p->last, zt_of_dbl(f * zt_dbl(span)));
                    if (zt_cmp(x, p->last) <= 0) x = zt_add(p->last, (zt){1, 0});
                    x = ceil_unit(c, x, t);
                    if (zt_cmp(x, t) < 0) {
                        *at = x;
                        *estimated = 1;
                    }
                }
            }
            return 1;
        }
    }
    if (left_only) return 0;
    int bad;
    if (!tt) bad = !val_eq(o, &va, &vb);
    else bad = !val_within(o, &va, tb, wlo, whi) || !val_within(o, &vb, ta, wlo, whi);
    return bad && !below_floor(c, p, t, 0);
}

/* min_span: a divergence counts once it has lasted that long (every time
 * checked from its start to start + min_span diverged); one that ends
 * sooner is a spike.  d: the pair diverges at t (from x, est).  Without
 * min_span: d itself. */
static int span_step(ctx *c, pair *p, zt t, int d, zt x, int est, zt *at, int *estimated)
{
    if (!c->has_span) {
        if (d) {
            *at = x;
            *estimated = est;
        }
        return d;
    }
    if (!d) {
        p->pend = 0;
        return 0;
    }
    if (!p->pend) {
        p->pend = 1;
        p->pend_t = x;
        p->pend_est = est;
        make_hit(c, p, x, est, &p->ph); /* (the values there: trimmed later) */
    }
    if (zt_cmp(t, zt_add(p->pend_t, c->span)) >= 0) {
        *at = p->pend_t;
        *estimated = p->pend_est;
        return 1;
    }
    return 0;
}

/* The pair's first divergence in [lo, hi), with lo itself checked when
 * first; extra: one more time to check (the end), if in the window --
 * only the lines into it with extra_lonly (the end of one run, where it
 * has no values while the other goes on) */
static int check_window(ctx *c, pair *p, zt lo, zt hi, int first, const zt *extra,
                        int extra_lonly, zt *at, int *estimated)
{
    const track *ta = &c->a.tr[p->ha], *tb = &c->b.tr[p->hb];
    size_t i = track_from(ta, lo), j = track_from(tb, lo);
    int pending_first = first, pending_extra = extra != NULL;
    for (;;) {
        zt t = ZT_INF;
        if (pending_first) t = lo;
        if (i < ta->n) t = zt_min(t, ta->v[i].t);
        if (j < tb->n) t = zt_min(t, tb->v[j].t);
        if (pending_extra) t = zt_min(t, *extra);
        if (zt_inf(t) || zt_cmp(t, hi) >= 0) break;
        const int is_first = pending_first && !zt_cmp(t, lo);
        if (is_first) pending_first = 0;
        const int lonly = extra && extra_lonly && !zt_cmp(t, *extra);
        if (pending_extra && !zt_cmp(t, *extra)) pending_extra = 0;
        while (i < ta->n && !zt_cmp(ta->v[i].t, t)) ++i;
        while (j < tb->n && !zt_cmp(tb->v[j].t, t)) ++j;
        zt x;
        int est;
        const int d = check_at(c, p, t, is_first && !p->have_last, lonly, &x, &est);
        if (span_step(c, p, t, d, x, est, at, estimated)) return 1;
        if (!d) {
            p->last = t;
            p->have_last = 1;
        }
    }
    /* A real's lines can part between two changes: their ends at hi too,
     * so no later window holds an earlier divergence of this pair (not in
     * the last window: hi is past the end) */
    if (p->real && p->have_last && !extra) {
        zt x;
        int est;
        const int d = check_at(c, p, hi, 0, 1, &x, &est);
        return span_step(c, p, hi, d, x, est, at, estimated);
    }
    return 0;
}

/* Cut the track back to the change in force just before keep (the line
 * into a change at keep) and those after */
static void track_trim(track *tr, zt keep)
{
    const cp *c = track_at(tr, keep, 1);
    if (!c) return;
    size_t idx = (size_t)(c - tr->v);
    for (size_t k = tr->head; k < idx; ++k) cp_free(&tr->v[k]);
    tr->head = idx;
}

static int replay_next(side *sd, char *err, size_t errlen)
{
    svcd_nvc_sink k;
    k.time = sink_time;
    k.value = sink_value;
    k.event = sink_event;
    k.user = sd;
    if (svcd_nvc_xreplay_segments(sd->s, sd->next, 1, sd->want, sd->nh, &k, err, errlen))
        return -1;
    if (sd->oom) {
        svcd_seterr(err, errlen, "diff: out of memory");
        return -1;
    }
    if (sd->bad_time) {
        svcd_seterr(err, errlen, "diff: a time of the store is out of range");
        return -1;
    }
    svcd_time t;
    if (svcd_nvc_seg_end(sd->s, sd->next, &t, err, errlen) || zt_of(&t, &sd->known)) {
        if (!*err) svcd_seterr(err, errlen, "diff: a segment's end is out of range");
        return -1;
    }
    if (++sd->next >= sd->nsegs) {
        sd->done = 1;
        sd->known = ZT_INF;
    }
    return 0;
}

typedef struct names {
    struct name {
        char *key;  /* what pairs it: the path, with --map's prefix put in (A) */
        char *path; /* the path in its store */
        uint32_t h;
    } *v;
    size_t n, cap;
    int oom, is_a;
    const svcd_diff_opts *o;
} names;

static void name_cb(void *user, const char *path, uint32_t var, uint32_t handle)
{
    names *ns = (names *)user;
    (void)var;
    if (ns->oom) return;
    /* A's paths under map_a are taken as B's under map_b */
    const svcd_diff_opts *o = ns->o;
    char *key = NULL;
    if (ns->is_a && o->map_a && o->map_b) {
        const size_t n = strlen(o->map_a);
        if (!strncmp(path, o->map_a, n) && (!path[n] || path[n] == '.' || path[n] == '[')) {
            const size_t m = strlen(o->map_b), r = strlen(path + n);
            if (!(key = (char *)malloc(m + r + 1))) {
                ns->oom = 1;
                return;
            }
            memcpy(key, o->map_b, m);
            memcpy(key + m, path + n, r + 1);
        }
    }
    if (o->want && !o->want(o->want_user, path) && !(key && o->want(o->want_user, key))) {
        free(key);
        return;
    }
    if (ns->n == ns->cap) {
        size_t cap = ns->cap ? ns->cap * 2 : 64;
        struct name *v = (struct name *)realloc(ns->v, cap * sizeof *v);
        if (!v) {
            ns->oom = 1;
            free(key);
            return;
        }
        ns->v = v;
        ns->cap = cap;
    }
    if (!(ns->v[ns->n].path = strdup(path)) || (!key && !(key = strdup(path)))) {
        free(ns->v[ns->n].path);
        ns->oom = 1;
        return;
    }
    ns->v[ns->n].key = key;
    ns->v[ns->n++].h = handle;
}

static int name_cmp(const void *x, const void *y)
{
    return strcmp(((const struct name *)x)->key, ((const struct name *)y)->key);
}

static void names_free(names *ns)
{
    for (size_t i = 0; i < ns->n; ++i) {
        free(ns->v[i].path);
        free(ns->v[i].key);
    }
    free(ns->v);
}

static int side_open(side *sd, svcd_store *s, const svcd_diff_opts *o, names *ns, int is_a,
                     char *err, size_t errlen)
{
    const char *text;
    size_t tlen;
    uint32_t maxh = 0;
    memset(sd, 0, sizeof *sd);
    sd->s = s;
    if (strcmp(svcd_store_dialect(s), SVCD_NVC_DIALECT)) {
        svcd_seterr(err, errlen,
                    "diff: dialect '%s': svcd diff compares nvc-dialect stores (nvc, Xyce, "
                    "VACASK runs)",
                    svcd_store_dialect(s));
        return -1;
    }
    if (svcd_nvc_vcd_header(s, &text, &tlen, &maxh, err, errlen)) return -1;
    sd->nh = maxh + 1;
    sd->tr = (track *)calloc(sd->nh, sizeof *sd->tr);
    sd->want = (uint8_t *)calloc(sd->nh, 1);
    sd->real = (uint8_t *)calloc(sd->nh, 1);
    if (!sd->tr || !sd->want || !sd->real) {
        svcd_seterr(err, errlen, "diff: out of memory");
        return -1;
    }
    if (svcd_nvc_real_handles(s, sd->real, sd->nh, err, errlen)) return -1;
    memset(ns, 0, sizeof *ns);
    ns->o = o;
    ns->is_a = is_a;
    if (svcd_nvc_names(s, name_cb, ns, err, errlen)) return -1;
    if (ns->oom) {
        svcd_seterr(err, errlen, "diff: out of memory");
        return -1;
    }
    qsort(ns->v, ns->n, sizeof *ns->v, name_cmp);
    sd->nsegs = svcd_store_nsegs(s);
    if (!sd->nsegs) {
        sd->done = 1;
        sd->known = ZT_INF;
    } else {
        svcd_time t;
        if (svcd_nvc_seg_end(s, sd->nsegs - 1, &t, err, errlen)) return -1;
        if (zt_of(&t, &sd->end)) {
            svcd_seterr(err, errlen, "diff: the end of the store is out of range");
            return -1;
        }
    }
    return 0;
}

static void side_free(side *sd)
{
    if (sd->tr)
        for (uint32_t h = 0; h < sd->nh; ++h) {
            track *t = &sd->tr[h];
            for (size_t k = t->head; k < t->n; ++k) cp_free(&t->v[k]);
            free(t->v);
        }
    free(sd->tr);
    free(sd->want);
    free(sd->real);
}

void svcd_diff_opts_default(svcd_diff_opts *o) { memset(o, 0, sizeof *o); }

typedef struct found {
    size_t pair;
    zt t;
    int estimated;
} found;

static int found_cmp(const void *x, const void *y)
{
    const found *a = (const found *)x, *b = (const found *)y;
    int c = zt_cmp(a->t, b->t);
    if (c) return c;
    return a->pair < b->pair ? -1 : a->pair > b->pair;
}

/* floor_dbc: the pairs that are lines of a spectrum, NAME[k].PART with
 * PART re/i/real or im/q/imag, grouped by NAME */
static int spectra(ctx *c, size_t np, char *err, size_t errlen)
{
    {
        /* 10^(dB/10) without libm: tenths by repeated multiplication */
        double r = 1, db = c->o->floor_dbc;
        if (db > 0) db = -db;
        int tenths = (int)(-db * 10 + 0.5);
        static const double t10 = 0.7943282347242815; /* 10^(-1/10) */
        static const double t100 = 0.9772372209558107; /* 10^(-1/100) */
        for (int i = 0; i < tenths / 10; ++i) r *= t10;
        for (int i = 0; i < tenths % 10; ++i) r *= t100;
        c->floor_ratio = r;
    }
    for (size_t k = 0; k < np; ++k) {
        pair *p = &c->pairs[k];
        if (!p->real) continue;
        const char *path = p->path, *dot = strrchr(path, '.');
        if (!dot || dot == path || dot[-1] != ']') continue;
        const char *part = dot + 1;
        int which;
        if (!strcmp(part, "re") || !strcmp(part, "i") || !strcmp(part, "real")) which = 0;
        else if (!strcmp(part, "im") || !strcmp(part, "q") || !strcmp(part, "imag")) which = 1;
        else continue;
        const char *lb = dot - 1;
        while (lb > path && *lb != '[') --lb;
        if (*lb != '[' || lb + 1 >= dot - 1) continue;
        char *end;
        const unsigned long line = strtoul(lb + 1, &end, 10);
        if (end != dot - 1 || line > 1u << 20) continue;
        const size_t plen = (size_t)(lb - path);
        /* its group: the one of an earlier pair with the same NAME */
        long g = -1;
        for (size_t j = 0; j < k && g < 0; ++j) {
            const pair *q = &c->pairs[j];
            if (q->grp >= 0 && !strncmp(q->path, path, plen) && q->path[plen] == '[') g = q->grp;
        }
        if (g < 0) {
            group *ng = (group *)realloc(c->grp, (c->ngrp + 1) * sizeof *ng);
            if (!ng) goto oom;
            c->grp = ng;
            memset(&c->grp[c->ngrp], 0, sizeof *ng);
            g = (long)c->ngrp++;
        }
        group *gr = &c->grp[g];
        if (line >= gr->n) {
            long(*nl)[2] = (long(*)[2])realloc(gr->lines, (line + 1) * sizeof *nl);
            if (!nl) goto oom;
            for (size_t l = gr->n; l <= line; ++l) nl[l][0] = nl[l][1] = -1;
            gr->lines = nl;
            gr->n = line + 1;
        }
        gr->lines[line][which] = (long)k;
        p->grp = (int)g;
        p->line = (int)line;
    }
    return 0;
oom:
    svcd_seterr(err, errlen, "diff: out of memory");
    return -1;
}

int svcd_diff(svcd_store *sa, svcd_store *sb, const svcd_diff_opts *o,
              void (*hit)(void *user, const svcd_diff_hit *h), void *user,
              svcd_diff_stats *stats, char *err, size_t errlen)
{
    ctx c;
    names na, nb;
    pair *pairs = NULL;
    found *fv = NULL;
    size_t np = 0, nf = 0;
    int nhits = 0, rc = -1;
    svcd_diff_hit h;
    memset(&c, 0, sizeof c);
    memset(&na, 0, sizeof na);
    memset(&nb, 0, sizeof nb);
    if (err && errlen) *err = 0;
    c.o = o;
    if (zt_of(&o->ttol, &c.ttol)) {
        svcd_seterr(err, errlen, "diff: the time tolerance is out of range");
        return -1;
    }
    /* Times on one axis (a frequency sweep against a transient is no
     * comparison) */
    const char *axn_a = "time", *axu_a = "s", *axn_b = "time", *axu_b = "s";
    (void)svcd_nvc_axis(sa, &axn_a, &axu_a);
    (void)svcd_nvc_axis(sb, &axn_b, &axu_b);
    if (strcmp(axu_a, axu_b)) {
        char m[256];
        snprintf(m, sizeof m, "diff: A runs over %s (%s), B over %s (%s): not comparable", axn_a,
                 axu_a, axn_b, axu_b);
        svcd_seterr(err, errlen, "%s", m);
        return -1;
    }
    c.has_unit = svcd_store_unit(sa, &c.mul, &c.uexp) == 0;
    if (side_open(&c.a, sa, o, &na, 1, err, errlen) || side_open(&c.b, sb, o, &nb, 0, err, errlen))
        goto out;

    /* Pair the paths; aliases (one pair of handles) once */
    pairs = (pair *)calloc(na.n + 1, sizeof *pairs);
    if (!pairs) {
        svcd_seterr(err, errlen, "diff: out of memory");
        goto out;
    }
    for (size_t i = 0, j = 0; i < na.n || j < nb.n;) {
        int cmp = i >= na.n ? 1 : j >= nb.n ? -1 : strcmp(na.v[i].key, nb.v[j].key);
        if (cmp) {
            if (!o->common) {
                memset(&h, 0, sizeof h);
                h.what = cmp < 0 ? SVCD_DIFF_ONLY_A : SVCD_DIFF_ONLY_B;
                h.path = cmp < 0 ? na.v[i].path : nb.v[j].path;
                hit(user, &h);
                ++nhits;
            }
            if (cmp < 0) ++i;
            else ++j;
            continue;
        }
        const uint32_t ha = na.v[i].h, hb = nb.v[j].h;
        int dup = 0;
        for (size_t k = 0; k < np && !dup; ++k) dup = pairs[k].ha == ha && pairs[k].hb == hb;
        if (!dup && ha < c.a.nh && hb < c.b.nh) {
            const int ra = c.a.real[ha] != 0, rb = c.b.real[hb] != 0;
            if (ra != rb) {
                memset(&h, 0, sizeof h);
                h.what = SVCD_DIFF_KIND;
                h.path = na.v[i].path;
                snprintf(h.a, sizeof h.a, "%s", ra ? "real" : "other");
                snprintf(h.b, sizeof h.b, "%s", rb ? "real" : "other");
                hit(user, &h);
                ++nhits;
            } else {
                pair *p = &pairs[np++];
                p->path = na.v[i].path;
                p->ha = ha;
                p->hb = hb;
                p->real = ra;
                p->grp = -1;
                c.a.want[ha] = 1;
                c.b.want[hb] = 1;
            }
        }
        ++i;
        ++j;
    }
    if (!(fv = (found *)calloc(np + 1, sizeof *fv))) {
        svcd_seterr(err, errlen, "diff: out of memory");
        goto out;
    }
    c.pairs = pairs;
    if (o->min_span.lo || o->min_span.hi) {
        if (zt_of(&o->min_span, &c.span)) {
            svcd_seterr(err, errlen, "diff: --min-span is out of range");
            goto out;
        }
        c.has_span = 1;
    }
    if (o->has_floor && spectra(&c, np, err, errlen)) goto out;

    /* The times compared: [start, E], E the earlier end (or --end) */
    zt start = {0, 0}, E = zt_min(c.a.end, c.b.end);
    if (o->has_start && zt_of(&o->start, &start)) {
        svcd_seterr(err, errlen, "diff: --start is out of range");
        goto out;
    }
    if (o->has_end) {
        zt e;
        if (zt_of(&o->end, &e)) {
            svcd_seterr(err, errlen, "diff: --end is out of range");
            goto out;
        }
        E = zt_min(E, e);
    }
    /* The earlier end of two runs that end apart: the shorter one has no
     * values there */
    const int end_lonly = zt_cmp(c.a.end, c.b.end) != 0 && !zt_cmp(E, zt_min(c.a.end, c.b.end));
    zt lo = start;
    int first = 1, stop = 0;
    while (!stop && zt_cmp(lo, E) <= 0) {
        /* replay the side that is behind */
        side *sd = NULL;
        if (!c.a.done && (c.b.done || zt_cmp(c.a.known, c.b.known) <= 0)) sd = &c.a;
        else if (!c.b.done) sd = &c.b;
        if (sd && replay_next(sd, err, errlen)) goto out;
        const zt H = zt_min(c.a.known, c.b.known);
        zt hi;
        if (zt_inf(H)) hi = zt_add(E, (zt){1, 0});
        else {
            if (zt_cmp(H, c.ttol) < 0) continue;
            hi = zt_min(zt_sub(H, c.ttol), zt_add(E, (zt){1, 0}));
        }
        if (zt_cmp(hi, lo) <= 0 && !zt_inf(H)) continue;
        if (zt_cmp(hi, lo) < 0) hi = lo;
        const int last_window = zt_cmp(hi, E) > 0;
        if (!c.has_span) nf = 0; /* (with min_span: confirmed, not yet said) */
        for (size_t k = 0; k < np; ++k) {
            pair *p = &pairs[k];
            zt at;
            int est;
            if (p->done || p->conf) continue;
            if (check_window(&c, p, lo, hi, first, last_window ? &E : NULL, end_lonly, &at, &est)) {
                fv[nf].pair = k;
                fv[nf].t = at;
                fv[nf].estimated = est;
                ++nf;
                p->conf = 1;
            }
        }
        if (c.has_span && last_window) {
            /* diverging at the end: it lasted as long as the runs did */
            for (size_t k = 0; k < np; ++k) {
                pair *p = &pairs[k];
                if (p->done || p->conf || !p->pend) continue;
                fv[nf].pair = k;
                fv[nf].t = p->pend_t;
                fv[nf].estimated = p->pend_est;
                ++nf;
                p->conf = 1;
            }
        }
        if (nf) {
            qsort(fv, nf, sizeof *fv, found_cmp);
            /* With min_span a divergence is said once no earlier one can
             * still be confirmed (one pending since before it) */
            zt pend_min = ZT_INF;
            if (c.has_span)
                for (size_t k = 0; k < np; ++k)
                    if (!pairs[k].done && !pairs[k].conf && pairs[k].pend)
                        pend_min = zt_min(pend_min, pairs[k].pend_t);
            size_t said = 0;
            while (said < nf && (o->all || said == 0) && zt_cmp(fv[said].t, pend_min) <= 0) {
                pair *p = &pairs[fv[said].pair];
                if (c.has_span) h = p->ph;
                else make_hit(&c, p, fv[said].t, fv[said].estimated, &h);
                hit(user, &h);
                ++nhits;
                p->done = 1;
                ++said;
            }
            if (said) {
                memmove(fv, fv + said, (nf - said) * sizeof *fv);
                nf -= said;
                if (!o->all) stop = 1;
            }
        }
        first = 0;
        lo = hi;
        if (!stop) {
            const zt keep = zt_sub(hi, c.ttol);
            for (size_t k = 0; k < np; ++k) {
                track_trim(&c.a.tr[pairs[k].ha], keep);
                track_trim(&c.b.tr[pairs[k].hb], keep);
            }
        }
        if (last_window) break;
    }
    /* Runs that end apart */
    if (!stop && !(o->has_end && zt_cmp(E, zt_min(c.a.end, c.b.end)) < 0)) {
        const zt d = zt_cmp(c.a.end, c.b.end) < 0 ? zt_sub(c.b.end, c.a.end)
                                                   : zt_sub(c.a.end, c.b.end);
        if (zt_cmp(d, c.ttol) > 0) {
            svcd_time ta, tb;
            memset(&h, 0, sizeof h);
            h.what = SVCD_DIFF_END;
            zt_time(zt_min(c.a.end, c.b.end), &h.t);
            zt_time(c.a.end, &ta);
            zt_time(c.b.end, &tb);
            svcd_axis_format(&ta, axu_a, h.a, sizeof h.a);
            svcd_axis_format(&tb, axu_a, h.b, sizeof h.b);
            hit(user, &h);
            ++nhits;
        }
    }
    if (stats) {
        memset(stats, 0, sizeof *stats);
        stats->compared = np;
        stats->names_a = na.n;
        stats->names_b = nb.n;
        if (na.n) snprintf(stats->first_a, sizeof stats->first_a, "%s", na.v[0].path);
        if (nb.n) snprintf(stats->first_b, sizeof stats->first_b, "%s", nb.v[0].path);
        stats->candidates = c.candidates;
        zt_time(zt_cmp(lo, E) > 0 ? E : lo, &stats->through);
    }
    rc = nhits;
out:
    for (size_t g = 0; g < c.ngrp; ++g) free(c.grp[g].lines);
    free(c.grp);
    free(fv);
    free(pairs);
    side_free(&c.a);
    side_free(&c.b);
    names_free(&na);
    names_free(&nb);
    return rc;
}
