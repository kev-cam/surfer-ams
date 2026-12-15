/* SPDX-License-Identifier: GPL-3.0-or-later
 * SPDX-FileCopyrightText: 2026 D. Kevin Cameron
 *
 * A writer of nvc-dialect stores with r2 records (svcd_nvcw.h).
 */
#include "svcd.h"
#include "svcd_nvc.h"
#include "svcd_nvcw.h"

#include <stdio.h>
#include <stdlib.h>
#include <string.h>

typedef struct nvcw_var {
    uint8_t real;    /* F_ANALOG, else F_INT */
    uint8_t on;      /* selected: its values are recorded */
    uint8_t off_due; /* selected out in the step under way: off from its end
                        (1: in this visit of the step; 2: in an earlier one) */
    uint8_t pend;    /* off, its M_OFF not written yet */
    uint8_t logoff;  /* off in the log (the keyframe's off-bitmap) */
    uint8_t valued;  /* has been given a value */
    uint32_t aflags;
    uint32_t width;
    char *unit;
    size_t off;       /* of its state */
    svcd_time pend_t; /* the step it was selected out at */
} nvcw_var;

typedef struct nvcw_buf {
    char *p;
    size_t len, cap;
    int oom;
} nvcw_buf;

struct svcd_nvcw {
    svcd_writer *w;
    char *wp;
    int begun;
    int32_t unit_exp;
    uint32_t seal_steps;
    char *info;
    char *axis; /* name\0unit\0, or NULL */
    size_t axis_len;
    nvcw_buf hdr; /* the scopes and $var lines */
    int depth;
    nvcw_var *vars;
    uint32_t nvars, capvars;
    uint8_t *state;
    size_t state_bytes;
    char *kf;

    int have_reached;  /* a step has ended */
    svcd_time reached; /* the time reached: of the last step ended */
    int in_step;
    svcd_time cur;     /* the step under way */
    uint32_t delta;
    int step_timed;    /* the TIME2 of (cur, delta) is in the log */
    int step_any;      /* a TIME2 of cur is in the open segment's log */
    int first_done;    /* the first step has ended */
    uint32_t steps;    /* ended since the last seal */

    int seg_open;       /* the open segment has records, so a base */
    svcd_time seg_base;
    uint64_t seg_ticks; /* from the base to the log's now */
    uint32_t noff;      /* variables with logoff */
};

static void nvcw_put(nvcw_buf *b, const void *p, size_t n)
{
    if (b->oom) return;
    if (b->len + n > b->cap) {
        size_t cap = (b->len + n) * 2 + 64;
        char *q = (char *)realloc(b->p, cap);
        if (!q) {
            b->oom = 1;
            return;
        }
        b->p = q;
        b->cap = cap;
    }
    if (n) memcpy(b->p + b->len, p, n);
    b->len += n;
}

static void nvcw_puts(nvcw_buf *b, const char *s) { nvcw_put(b, s, strlen(s)); }
static void nvcw_put32(nvcw_buf *b, uint32_t v) { nvcw_put(b, &v, 4); }

static void nvcw_section(nvcw_buf *blob, uint32_t type, const void *p, size_t n)
{
    const uint64_t len = n;
    nvcw_put32(blob, type);
    nvcw_put32(blob, 0);
    nvcw_put(blob, &len, 8);
    nvcw_put(blob, p, n);
}

/* fstVcdID */
static void nvcw_vcd_id(char *buf, uint32_t value)
{
    char *p = buf;
    while (value) {
        value--;
        *p++ = (char)('!' + value % 94);
        value /= 94;
    }
    *p = 0;
}

/* A word of a VCD header: not empty, no white space */
static int nvcw_word_ok(const char *s)
{
    if (!s || !*s) return 0;
    for (; *s; ++s)
        if ((unsigned char)*s <= ' ') return 0;
    return 1;
}

/* A time of a store: an exponent of a segment unit, within the range */
static int nvcw_time_ok(const svcd_time *t)
{
    svcd_time z;
    return svcd_time_rescale(t, SVCD_EXP_MIN, &z) == 0 && !(z.hi >> 63);
}

static uint64_t nvcw_units(const svcd_nvcw *w, const svcd_time *t)
{
    return svcd_time_to_units(t, 1, w->unit_exp, NULL);
}

/* The 64-bit times of a store (a segment's t_first and t_last, the
 * commits, the index) are floors in store units, and UINT64_MAX is "not
 * known": a time of UINT64_MAX units or more has none, so the run must
 * stay below it.  (From 10 ms up, 2^64 units are past the range of a
 * store anyway.) */
static int nvcw_units_fit(const svcd_nvcw *w, const svcd_time *t)
{
    svcd_time lim;
    if (w->unit_exp > -3) return 1;
    svcd_time_set(&lim, UINT64_MAX, 0, w->unit_exp);
    return svcd_time_cmp(t, &lim) < 0;
}

static void nvcw_free(svcd_nvcw *w)
{
    for (uint32_t i = 0; i < w->nvars; ++i) free(w->vars[i].unit);
    free(w->vars);
    free(w->hdr.p);
    free(w->state);
    free(w->kf);
    free(w->info);
    free(w->axis);
    free(w);
}

svcd_nvcw *svcd_nvcw_open(const char *dir, const svcd_nvcw_opts *o, char *err, size_t errlen)
{
    const int32_t unit_exp = o ? o->unit_exp : -15;
    const char *info = o && o->info ? o->info : "libsvcd nvcw";
    if (unit_exp < SVCD_EXP_MIN || unit_exp > SVCD_EXP_MAX) {
        if (err && errlen) snprintf(err, errlen, "nvcw: the store unit must be 10^-21 .. 10^0 s");
        return NULL;
    }
    svcd_nvcw *w = (svcd_nvcw *)calloc(1, sizeof *w);
    if (w) w->info = (char *)malloc(strlen(info) + 1);
    if (!w || !w->info) {
        free(w);
        if (err && errlen) snprintf(err, errlen, "out of memory");
        return NULL;
    }
    strcpy(w->info, info);
    if (o && (o->axis_name || o->axis_unit)) {
        const char *an = o->axis_name, *au = o->axis_unit;
        /* a unit svcd_axis_format can print: a word of up to 16 bytes */
        if (!an || !*an || !au || !*au || strlen(au) > 16 || strpbrk(au, " \t\n")
            || !strcmp(au, "s")) {
            nvcw_free(w);
            if (err && errlen)
                snprintf(err, errlen, "nvcw: an axis needs a name and a unit (a word, not \"s\")");
            return NULL;
        }
        w->axis_len = strlen(an) + 1 + strlen(au) + 1;
        if (!(w->axis = (char *)malloc(w->axis_len))) {
            nvcw_free(w);
            if (err && errlen) snprintf(err, errlen, "out of memory");
            return NULL;
        }
        memcpy(w->axis, an, strlen(an) + 1);
        memcpy(w->axis + strlen(an) + 1, au, strlen(au) + 1);
    }
    w->unit_exp = unit_exp;
    w->seal_steps = o ? o->seal_steps : 0;
    w->w = svcd_writer_open(dir, o ? o->store : NULL, err, errlen);
    if (!w->w) {
        nvcw_free(w);
        return NULL;
    }
    return w;
}

int svcd_nvcw_scope(svcd_nvcw *w, const char *type, const char *name)
{
    if (w->begun || !nvcw_word_ok(type) || !nvcw_word_ok(name)) return -1;
    nvcw_puts(&w->hdr, "$scope ");
    nvcw_puts(&w->hdr, type);
    nvcw_puts(&w->hdr, " ");
    nvcw_puts(&w->hdr, name);
    nvcw_puts(&w->hdr, " $end\n");
    w->depth++;
    return 0;
}

int svcd_nvcw_upscope(svcd_nvcw *w)
{
    if (w->begun || !w->depth) return -1;
    nvcw_puts(&w->hdr, "$upscope $end\n");
    w->depth--;
    return 0;
}

static int nvcw_add_var(svcd_nvcw *w, const char *name, int real, uint32_t width, uint32_t aflags,
                        const char *unit)
{
    if (w->begun || !nvcw_word_ok(name) || w->nvars >= 0x7fffff00u) return -1;
    if (w->nvars == w->capvars) {
        const uint32_t cap = w->capvars ? 2 * w->capvars : 16;
        nvcw_var *p = (nvcw_var *)realloc(w->vars, (size_t)cap * sizeof *p);
        if (!p) return -1;
        w->vars = p;
        w->capvars = cap;
    }
    nvcw_var *v = &w->vars[w->nvars];
    memset(v, 0, sizeof *v);
    v->real = (uint8_t)real;
    v->on = 1;
    v->aflags = aflags;
    v->width = width;
    if (unit && *unit) {
        if (!(v->unit = (char *)malloc(strlen(unit) + 1))) return -1;
        strcpy(v->unit, unit);
    }
    v->off = w->state_bytes;
    w->state_bytes += real ? SVCD_NVC_ASTATE_BYTES : 8;

    char line[64], id[16];
    nvcw_vcd_id(id, w->nvars + 1);
    if (real)
        snprintf(line, sizeof line, "$var real 64 %s ", id);
    else
        snprintf(line, sizeof line, "$var wire %u %s ", width, id);
    nvcw_puts(&w->hdr, line);
    nvcw_puts(&w->hdr, name);
    nvcw_puts(&w->hdr, " $end\n");
    return (int)w->nvars++;
}

int svcd_nvcw_real(svcd_nvcw *w, const char *name, uint32_t aflags, const char *unit)
{
    if (aflags & ~(uint32_t)SVCD_NVC_AF_LOWPREC) return -1;
    return nvcw_add_var(w, name, 1, 64, aflags, unit);
}

int svcd_nvcw_bits(svcd_nvcw *w, const char *name, uint32_t width)
{
    if (width < 1 || width > 64) return -1;
    return nvcw_add_var(w, name, 0, width, 0, NULL);
}

int svcd_nvcw_begin(svcd_nvcw *w)
{
    static const char *const names[] = {"s", "ms", "us", "ns", "ps", "fs", "as", "zs"};
    nvcw_buf head = {NULL, 0, 0, 0}, vars = {NULL, 0, 0, 0}, blob = {NULL, 0, 0, 0};
    char line[64];
    int rc = -1;
    if (w->begun) return -1;

    /* The store unit as a $timescale: 1, 10 or 100 of the largest unit
     * not above it */
    {
        const int u = (-w->unit_exp + 2) / 3; /* 0: s .. 7: zs */
        const int k = w->unit_exp + 3 * u;    /* 0, 1, 2 */
        snprintf(line, sizeof line, "$timescale\n\t%s%s\n$end\n", k == 0 ? "1" : k == 1 ? "10" : "100",
                 names[u]);
    }
    nvcw_puts(&head, line);
    nvcw_put(&head, w->hdr.p, w->hdr.len);
    for (; w->depth; w->depth--) nvcw_puts(&head, "$upscope $end\n");
    nvcw_puts(&head, "$enddefinitions $end\n");

    nvcw_put32(&vars, w->nvars);
    for (uint32_t i = 0; i < w->nvars; ++i) {
        const nvcw_var *v = &w->vars[i];
        svcd_nvc_var d;
        memset(&d, 0, sizeof d);
        d.count = 1;
        d.esize = 8;
        if (v->real) {
            const uint32_t ulen = v->unit ? (uint32_t)strlen(v->unit) : 0;
            d.fmt = SVCD_NVC_F_ANALOG;
            d.vartype = SVCD_NVC_VT_REAL;
            d.size = 64;
            d.vsize = SVCD_NVC_ASTATE_BYTES;
            d.auxlen = v->aflags || ulen ? 8 + ulen : 0;
            nvcw_put(&vars, &d, sizeof d);
            nvcw_put32(&vars, i + 1);
            if (d.auxlen) {
                static const char pad[4] = {0, 0, 0, 0};
                nvcw_put32(&vars, v->aflags);
                nvcw_put32(&vars, ulen);
                nvcw_put(&vars, v->unit, ulen);
                nvcw_put(&vars, pad, (4 - (ulen & 3)) & 3);
            }
        } else {
            d.fmt = SVCD_NVC_F_INT;
            d.vartype = 16; /* FST_VT_VCD_WIRE */
            d.size = v->width;
            d.tsize = v->width;
            d.vsize = 8;
            nvcw_put(&vars, &d, sizeof d);
            nvcw_put32(&vars, i + 1);
        }
    }
    nvcw_section(&blob, SVCD_NVC_S_HEADER, head.p, head.len);
    nvcw_section(&blob, SVCD_NVC_S_VARS, vars.p, vars.len);
    nvcw_section(&blob, SVCD_NVC_S_INFO, w->info, strlen(w->info));
    {
        const uint32_t fmt[2] = {2, 0}; /* records r2 */
        nvcw_section(&blob, SVCD_NVC_S_FORMAT, fmt, sizeof fmt);
    }
    if (w->axis) nvcw_section(&blob, SVCD_NVC_S_AXIS, w->axis, w->axis_len);
    w->state = (uint8_t *)calloc(w->state_bytes + 1, 1);
    w->kf = (char *)calloc(SVCD_NVC_KF_HEAD2 + w->state_bytes + 4 * (((size_t)w->nvars + 31) / 32) + 1, 1);
    if (w->hdr.oom || head.oom || vars.oom || blob.oom || !w->state || !w->kf) goto done;
    if (svcd_writer_set_unit(w->w, 1, w->unit_exp)) goto done;
    if (svcd_writer_put_schema(w->w, SVCD_NVC_DIALECT, blob.p, blob.len)) goto done;
    w->wp = svcd_writer_log_begin(w->w);
    w->begun = 1;
    rc = 0;

done:
    free(head.p);
    free(vars.p);
    free(blob.p);
    return rc;
}

/* Seal the open segment at the time reached */
static int nvcw_seal_now(svcd_nvcw *w)
{
    if (!w->seg_open) return 0; /* nothing in the log */
    const size_t bm = w->noff ? 4 * (((size_t)w->nvars + 31) / 32) : 0;
    const size_t kflen = SVCD_NVC_KF_HEAD2 + w->state_bytes + bm;
    char *kf = w->kf;
    /* The time reached as it was given, with its own exponent; every
     * variable's live state (an analog one's: the event as recorded) */
    const uint32_t zero = 0;
    memcpy(kf, &w->reached.lo, 8);
    memcpy(kf + 8, &w->reached.hi, 8);
    memcpy(kf + 16, &w->reached.exp, 4);
    memcpy(kf + 20, &zero, 4);
    memcpy(kf + SVCD_NVC_KF_HEAD2, w->state, w->state_bytes);
    if (bm) {
        char *q = kf + SVCD_NVC_KF_HEAD2 + w->state_bytes;
        memset(q, 0, bm);
        for (uint32_t i = 0; i < w->nvars; ++i)
            if (w->vars[i].logoff) {
                uint32_t word;
                memcpy(&word, q + 4 * (size_t)(i / 32), 4);
                word |= 1u << (i % 32);
                memcpy(q + 4 * (size_t)(i / 32), &word, 4);
            }
    }
    if (svcd_writer_seal(w->w, w->wp, nvcw_units(w, &w->seg_base), nvcw_units(w, &w->reached), kf,
                         kflen))
        return -1;
    w->wp = svcd_writer_log_begin(w->w);
    w->seg_open = 0;
    w->seg_ticks = 0;
    w->step_timed = 0;
    w->step_any = 0;
    w->steps = 0;
    return 0;
}

/* The TIME2 of the step under way (and its delta cycle), if the log does
 * not have it yet */
static int nvcw_time2(svcd_nvcw *w)
{
    const svcd_time *t = &w->cur;
    uint64_t dt = 0;
    if (w->step_timed) return 0;
    if (w->seg_open) {
        /* Another unit than the segment's, or 2^64 of its ticks or more
         * after its base: seal it at the time reached */
        int fits = t->exp == w->seg_base.exp;
        if (fits) {
            const uint64_t lo = t->lo - w->seg_base.lo;
            const uint64_t hi = t->hi - w->seg_base.hi - (t->lo < w->seg_base.lo);
            if (hi)
                fits = 0;
            else
                dt = lo - w->seg_ticks;
        }
        if (!fits && nvcw_seal_now(w)) return -1;
    }
    if (!w->seg_open) {
        if (svcd_writer_seg_time(w->w, t)) return -1;
        w->seg_base = *t;
        w->seg_ticks = 0;
        w->seg_open = 1;
        dt = 0;
    }
    w->wp = svcd_writer_grow(w->w, w->wp, 19);
    w->wp = svcd_nvc_put_time2(w->wp, dt, w->delta);
    w->seg_ticks += dt;
    w->step_timed = 1;
    w->step_any = 1;
    return 0;
}

int svcd_nvcw_time(svcd_nvcw *w, const svcd_time *t)
{
    if (!w->begun || w->in_step || !nvcw_time_ok(t) || !nvcw_units_fit(w, t)) return -1;
    if (w->have_reached && svcd_time_cmp(t, &w->reached) < 0) return -1;
    svcd_time_set(&w->cur, t->lo, t->hi, t->exp);
    w->in_step = 1;
    w->delta = 0;
    w->step_timed = 0;
    w->step_any = 0;
    /* The time reached again: that step goes on.  A variable selected out
     * in an earlier visit of it is off from the end of the step, not of
     * the visit: its values here are recorded like the others (the log
     * must hold the state the step ends with), and the end of this visit
     * selects it out again. */
    for (uint32_t i = 0; i < w->nvars; ++i) {
        nvcw_var *v = &w->vars[i];
        if (v->pend == 1 && !v->on && svcd_time_cmp(t, &v->pend_t) == 0) {
            v->on = 1;
            v->pend = 0;
            v->off_due = 2;
        }
    }
    return 0;
}

int svcd_nvcw_delta(svcd_nvcw *w, uint32_t delta)
{
    if (!w->in_step) return -1;
    w->delta = delta;
    w->step_timed = 0;
    return 0;
}

static nvcw_var *nvcw_var_of(svcd_nvcw *w, int var, int real)
{
    if (!w->begun || !w->in_step || var < 0 || (uint32_t)var >= w->nvars) return NULL;
    return w->vars[var].real == real ? &w->vars[var] : NULL;
}

static void nvcw_recorded(svcd_nvcw *w, nvcw_var *v)
{
    if (v->logoff) {
        v->logoff = 0;
        w->noff--;
    }
}

int svcd_nvcw_slope(svcd_nvcw *w, int var, double level, double slope)
{
    nvcw_var *v = nvcw_var_of(w, var, 1);
    char rec[48];
    svcd_nvc_astate st;
    if (!v || nvcw_time2(w)) return -1;
    const char *e = svcd_nvc_put_analog(rec, (uint32_t)var, level, slope, v->aflags, &w->cur, &st);
    memcpy(w->state + v->off, &st, sizeof st);
    v->valued = 1;
    if (v->on) {
        const size_t n = (size_t)(e - rec);
        w->wp = svcd_writer_grow(w->w, w->wp, n);
        memcpy(w->wp, rec, n);
        w->wp += n;
        nvcw_recorded(w, v);
    }
    return 0;
}

int svcd_nvcw_level(svcd_nvcw *w, int var, double level)
{
    return svcd_nvcw_slope(w, var, level, 0.0);
}

static void nvcw_put_bits(svcd_nvcw *w, uint32_t var, const nvcw_var *v)
{
    w->wp = svcd_writer_grow(w->w, w->wp, 12);
    memcpy(w->wp, &var, 4);
    memcpy(w->wp + 4, w->state + v->off, 8);
    w->wp += 12;
}

int svcd_nvcw_bits_value(svcd_nvcw *w, int var, uint64_t value)
{
    nvcw_var *v = nvcw_var_of(w, var, 0);
    if (!v || nvcw_time2(w)) return -1;
    if (v->width < 64) value &= (UINT64_C(1) << v->width) - 1;
    memcpy(w->state + v->off, &value, 8);
    v->valued = 1;
    if (v->on) {
        nvcw_put_bits(w, (uint32_t)var, v);
        nvcw_recorded(w, v);
    }
    return 0;
}

int svcd_nvcw_select(svcd_nvcw *w, int var, int on)
{
    if (!w->begun || !w->in_step || var < 0 || (uint32_t)var >= w->nvars) return -1;
    nvcw_var *v = &w->vars[var];
    if (!on) {
        if (v->on && !v->off_due) v->off_due = 1;
        return 0;
    }
    if (v->off_due == 1) { /* selected out in this very visit: it never was off */
        v->off_due = 0;
        return 0;
    }
    if (v->off_due == 2)
        /* selected out in an earlier visit of this step: its M_OFF was
         * still due and is dropped, the event in force is recorded */
        v->off_due = 0;
    else if (v->on)
        return 0;
    v->on = 1;
    v->pend = 0; /* its M_OFF, if still due, is dropped */
    if (!v->valued) return 0; /* nothing to record: off until its first value */
    /* The event in force, as it stands */
    if (nvcw_time2(w)) return -1;
    if (v->real) {
        svcd_nvc_astate st;
        memcpy(&st, w->state + v->off, sizeof st);
        w->wp = svcd_writer_grow(w->w, w->wp, 41);
        w->wp = svcd_nvc_put_analog_past(w->wp, (uint32_t)var, &st, v->aflags);
    } else
        nvcw_put_bits(w, (uint32_t)var, v);
    nvcw_recorded(w, v);
    return 0;
}

int svcd_nvcw_end_step(svcd_nvcw *w)
{
    if (!w->begun || !w->in_step) return -1;
    /* The M_OFFs of this step: at the first step ended, the variables
     * not given a value yet; then those selected out at an earlier step
     * (a variable's value is exact through the step it was selected out
     * at) */
    uint32_t due = 0;
    for (uint32_t i = 0; i < w->nvars; ++i) {
        nvcw_var *v = &w->vars[i];
        if (v->pend && svcd_time_cmp(&w->cur, &v->pend_t) > 0)
            v->pend = 2;
        else if (!w->first_done && !v->valued && !v->logoff)
            v->pend = 2;
        if (v->pend == 2) ++due;
    }
    if (due) {
        if (!w->step_any && nvcw_time2(w)) {
            for (uint32_t i = 0; i < w->nvars; ++i)
                if (w->vars[i].pend == 2) w->vars[i].pend = 1;
            return -1;
        }
        w->wp = svcd_writer_grow(w->w, w->wp, 8 * (size_t)due);
        for (uint32_t i = 0; i < w->nvars; ++i) {
            nvcw_var *v = &w->vars[i];
            if (v->pend != 2) continue;
            const uint32_t tag = SVCD_NVC_M_OFF;
            v->pend = 0;
            if (v->logoff) continue; /* (off in the log already: never had a value) */
            memcpy(w->wp, &tag, 4);
            memcpy(w->wp + 4, &i, 4);
            w->wp += 8;
            v->logoff = 1;
            w->noff++;
        }
    }
    /* Selected out in this step: off from here */
    for (uint32_t i = 0; i < w->nvars; ++i) {
        nvcw_var *v = &w->vars[i];
        if (!v->off_due) continue;
        v->off_due = 0;
        v->on = 0;
        v->pend = 1;
        v->pend_t = w->cur;
    }
    w->reached = w->cur;
    w->have_reached = 1;
    w->in_step = 0;
    w->first_done = 1;
    w->steps++;

    const size_t used = (size_t)(w->wp - svcd_writer_log_begin(w->w));
    int seal = svcd_writer_due(w->w, used);
    if (w->seal_steps && w->steps >= w->seal_steps) {
        seal = 1;
        w->steps = 0;
    }
    if (seal && w->seg_open) return nvcw_seal_now(w);
    svcd_writer_commit(w->w, used, nvcw_units(w, &w->reached));
    return 0;
}

int svcd_nvcw_seal(svcd_nvcw *w)
{
    if (!w->begun || w->in_step) return -1;
    return nvcw_seal_now(w);
}

int svcd_nvcw_close(svcd_nvcw *w, const svcd_time *t_end, char *err, size_t errlen)
{
    int rc = 0;
    const char *why = NULL;
    if (!w->begun)
        why = "nvcw: closed before svcd_nvcw_begin";
    else if (w->in_step && svcd_nvcw_end_step(w))
        why = "nvcw: cannot end the last step";
    else if (!nvcw_time_ok(t_end) || (w->have_reached && svcd_time_cmp(t_end, &w->reached) < 0))
        why = "nvcw: the end is before the time reached, or past the range";
    else if (!nvcw_units_fit(w, t_end))
        why = "nvcw: the end is beyond 64 bits of the store unit";
    if (!why) {
        if (w->seg_open) {
            /* In the open segment if it can hold that time: exact in
             * its unit, less than 2^64 ticks after its base */
            svcd_time e;
            int fits = svcd_time_rescale(t_end, w->seg_base.exp, &e) == 0;
            if (fits) {
                const uint64_t lo = e.lo - w->seg_base.lo;
                const uint64_t hi = e.hi - w->seg_base.hi - (e.lo < w->seg_base.lo);
                if (hi)
                    fits = 0;
                else {
                    w->wp = svcd_writer_grow(w->w, w->wp, 14);
                    w->wp = svcd_nvc_put_end2(w->wp, lo - w->seg_ticks);
                    w->seg_ticks = lo;
                }
            }
            if (!fits && nvcw_seal_now(w)) why = "nvcw: cannot seal";
        }
        if (!why && !w->seg_open) {
            /* The end alone, in a segment that starts there */
            svcd_time b;
            svcd_time_set(&b, t_end->lo, t_end->hi, t_end->exp);
            if (svcd_writer_seg_time(w->w, &b))
                why = "nvcw: cannot set the last segment's time";
            else {
                w->seg_base = b;
                w->seg_ticks = 0;
                w->seg_open = 1;
                w->wp = svcd_writer_grow(w->w, w->wp, 14);
                w->wp = svcd_nvc_put_end2(w->wp, 0);
            }
        }
        if (!why) {
            svcd_time_set(&w->reached, t_end->lo, t_end->hi, t_end->exp);
            w->have_reached = 1;
            if (nvcw_seal_now(w)) why = "nvcw: cannot seal";
        }
    }
    if (why) {
        /* The store stays valid up to the last step ended: what the log
         * holds is sealed at the time reached, without an end */
        if (w->begun && !w->in_step) (void)nvcw_seal_now(w);
        if (err && errlen) snprintf(err, errlen, "%s", why);
        svcd_writer_close(w->w, NULL, 0);
        rc = -1;
    } else if (svcd_writer_close(w->w, err, errlen))
        rc = -1;
    nvcw_free(w);
    return rc;
}
