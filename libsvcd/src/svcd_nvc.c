/* SPDX-License-Identifier: GPL-3.0-or-later
 * SPDX-FileCopyrightText: 2026 D. Kevin Cameron
 *
 * The "nvc" dialect (svcd_nvc.h): replay, VCD export, verify, counts.
 *
 * Values are formatted as nvc's fst_fmt_* functions format them for its
 * FST writer, and written with the syntax FST's own VCD conversion uses
 * (fstReaderIterBlocks), so an export compares equal (wavediff) to what
 * `nvc --format=vcd` writes for the same run.
 */
#include "svcd.h"
#include "svcd_nvc.h"
#include "svcd_internal.h"

#include <inttypes.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>

typedef struct nvc_var {
    svcd_nvc_var v;
    const uint32_t *handles; /* v.count */
    const uint8_t *aux;      /* v.auxlen */
    size_t off;              /* of its value in the state */
    char id[16];             /* VCD identifier of handles[0] */
} nvc_var;

typedef struct nvc_schema {
    const char *header;
    size_t header_len;
    nvc_var *vars;
    uint32_t nvars;
    size_t state_bytes;
} nvc_schema;

static int nvc_fail(char *err, size_t errlen, const char *fmt, const char *arg)
{
    if (err && errlen) snprintf(err, errlen, fmt, arg ? arg : "");
    return -1;
}

/* fstVcdID */
static void nvc_vcd_id(char *buf, uint32_t value)
{
    char *p = buf;
    while (value) {
        value--;
        *p++ = (char)('!' + value % 94);
        value /= 94;
    }
    *p = 0;
}

static int nvc_parse(svcd_store *s, nvc_schema *sc, char *err, size_t errlen)
{
    memset(sc, 0, sizeof *sc);
    if (strcmp(svcd_store_dialect(s), SVCD_NVC_DIALECT))
        return nvc_fail(err, errlen, "store dialect is '%s', not nvc", svcd_store_dialect(s));

    size_t len;
    const uint8_t *p = (const uint8_t *)svcd_store_schema(s, &len);
    const uint8_t *end = p + len;
    const uint8_t *vars = NULL;
    size_t vars_len = 0;

    while (p < end) {
        if ((size_t)(end - p) < 16) return nvc_fail(err, errlen, "schema: truncated section%s", NULL);
        uint32_t type;
        uint64_t n;
        memcpy(&type, p, 4);
        memcpy(&n, p + 8, 8);
        p += 16;
        if (n > (uint64_t)(end - p)) return nvc_fail(err, errlen, "schema: section past the end%s", NULL);
        if (type == SVCD_NVC_S_HEADER) {
            sc->header = (const char *)p;
            sc->header_len = n;
        } else if (type == SVCD_NVC_S_VARS) {
            vars = p;
            vars_len = n;
        }
        p += n;
    }
    if (!sc->header || !vars || vars_len < 4) return nvc_fail(err, errlen, "schema: no header or variables%s", NULL);

    memcpy(&sc->nvars, vars, 4);
    const uint8_t *q = vars + 4, *qend = vars + vars_len;
    if (sc->nvars > vars_len / sizeof(svcd_nvc_var)) return nvc_fail(err, errlen, "schema: bad variable count%s", NULL);
    sc->vars = (nvc_var *)calloc(sc->nvars ? sc->nvars : 1, sizeof(nvc_var));
    if (!sc->vars) return nvc_fail(err, errlen, "out of memory%s", NULL);

    for (uint32_t i = 0; i < sc->nvars; ++i) {
        nvc_var *v = &sc->vars[i];
        if ((size_t)(qend - q) < sizeof v->v) goto bad;
        memcpy(&v->v, q, sizeof v->v);
        q += sizeof v->v;
        if (v->v.count == 0 || v->v.count > (size_t)(qend - q) / 4) goto bad;
        v->handles = (const uint32_t *)q;
        q += 4 * (size_t)v->v.count;
        if (v->v.auxlen > (size_t)(qend - q)) goto bad;
        v->aux = q;
        q += (v->v.auxlen + 3) & ~3u;
        if (q > qend) goto bad;

        /* Sizes the formatter relies on */
        const svcd_nvc_var *d = &v->v;
        if (d->esize != 1 && d->esize != 2 && d->esize != 4 && d->esize != 8) goto bad;
        if (d->vsize == 0 || d->vsize > (1u << 30)) goto bad;
        switch (d->fmt) {
        case SVCD_NVC_F_INT:
            if (d->tsize > 64 || (uint64_t)d->count * d->esize > d->vsize) goto bad;
            break;
        case SVCD_NVC_F_REAL:
            if (d->vsize < 8) goto bad;
            break;
        case SVCD_NVC_F_PHYSICAL:
        case SVCD_NVC_F_ENUM:
            if (d->vsize < d->esize || d->auxlen < 8) goto bad;
            break;
        case SVCD_NVC_F_CHARS:
        case SVCD_NVC_F_VERILOG:
            if ((uint64_t)d->count * d->size > d->vsize) goto bad;
            break;
        case SVCD_NVC_F_LOGIC3D:
            if ((uint64_t)d->count * d->size * d->esize > d->vsize || d->auxlen < 8) goto bad;
            break;
        default:
            goto bad;
        }

        uint32_t h0;
        memcpy(&h0, v->handles, 4);
        nvc_vcd_id(v->id, h0);
        v->off = sc->state_bytes;
        sc->state_bytes += d->vsize;
    }
    return 0;

bad:
    free(sc->vars);
    sc->vars = NULL;
    return nvc_fail(err, errlen, "schema: bad variable description%s", NULL);
}

/* Handle h of a variable (the schema has no alignment) */
static uint32_t nvc_handle(const nvc_var *v, uint32_t h)
{
    uint32_t x;
    memcpy(&x, (const uint8_t *)v->handles + 4 * (size_t)h, 4);
    return x;
}

static uint64_t nvc_uint(const uint8_t *p, uint32_t esize)
{
    switch (esize) {
    case 1: return *p;
    case 2: { uint16_t x; memcpy(&x, p, 2); return x; }
    case 4: { uint32_t x; memcpy(&x, p, 4); return x; }
    default: { uint64_t x; memcpy(&x, p, 8); return x; }
    }
}

/* fstUtilityBinToEsc */
static void nvc_put_esc(FILE *f, const uint8_t *s, size_t n)
{
    for (size_t i = 0; i < n; ++i) {
        unsigned c = s[i];
        switch (c) {
        case '\a': fputs("\\a", f); break;
        case '\b': fputs("\\b", f); break;
        case '\f': fputs("\\f", f); break;
        case '\n': fputs("\\n", f); break;
        case '\r': fputs("\\r", f); break;
        case '\t': fputs("\\t", f); break;
        case '\v': fputs("\\v", f); break;
        case '\'': fputs("\\'", f); break;
        case '"': fputs("\\\"", f); break;
        case '\\': fputs("\\\\", f); break;
        case '?': fputs("\\?", f); break;
        default:
            if (c > ' ' && c <= '~')
                fputc((int)c, f);
            else
                fprintf(f, "\\%c%c%c", '0' + c / 64, '0' + (c & 63) / 8, '0' + (c & 7));
        }
    }
}

/* Where formatted values go.  FST's writer drops a value that is the
 * handle's last one, so a handle's line is written when it is not the
 * line written for it last; before the first is written, "#time". */
typedef struct nvc_sink {
    FILE *f;
    FILE *mem;          /* the line being made */
    char *line;
    size_t line_len;
    char ***last;       /* [variable][handle] last line, malloc'ed */
    uint64_t time;
    int time_due;       /* "#time" not written yet for this step */
    int all;            /* keep every handle's line, write none (the
                           $dumpvars block, written afterwards) */
} nvc_sink;

static void nvc_emit(nvc_sink *k, uint32_t vi, uint32_t h)
{
    fflush(k->mem);
    const char *line = k->line;
    size_t n = k->line_len;
    char **slot = &k->last[vi][h];
    if (!k->all && *slot && strlen(*slot) == n && !memcmp(*slot, line, n)) {
        rewind(k->mem);
        return;
    }
    if (k->time_due) {
        fprintf(k->f, "#%" PRIu64 "\n", k->time);
        k->time_due = 0;
    }
    if (!k->all) fwrite(line, 1, n, k->f);
    char *copy = (char *)malloc(n + 1);
    if (copy) {
        memcpy(copy, line, n);
        copy[n] = 0;
    }
    free(*slot);
    *slot = copy;
    rewind(k->mem);
}

/* One FST variable's value, as FST's VCD conversion writes it */
static void nvc_put(nvc_sink *k, const nvc_var *v, uint32_t vi, uint32_t h, const char *val, size_t n)
{
    FILE *f = k->mem;
    char id[16];
    nvc_vcd_id(id, nvc_handle(v, h));
    if (v->v.vartype == SVCD_NVC_VT_GEN_STRING) {
        fputc('s', f);
        nvc_put_esc(f, (const uint8_t *)val, n);
        fprintf(f, " %s\n", id);
    } else if (n == 1)
        fprintf(f, "%c%s\n", val[0], id);
    else {
        fputc('b', f);
        fwrite(val, 1, n, f);
        fprintf(f, " %s\n", id);
    }
    nvc_emit(k, vi, h);
}

/* fst_fmt_*: the variable's FST values from its raw bytes */
static void nvc_format(nvc_sink *k, const nvc_var *var, uint32_t vi, const uint8_t *raw)
{
    const svcd_nvc_var *v = &var->v;
    char small[128];
    size_t need = v->size + 1 > 72 ? v->size + 1 : 72;
    char *buf = need <= sizeof small ? small : (char *)malloc(need);
    if (!buf) return;

    switch (v->fmt) {
    case SVCD_NVC_F_INT:
        for (uint32_t i = 0; i < v->count; ++i) {
            uint64_t val = nvc_uint(raw + (size_t)i * v->esize, v->esize);
            for (uint32_t j = 0; j < v->tsize; ++j)
                buf[v->tsize - 1 - j] = (val & (UINT64_C(1) << j)) ? '1' : '0';
            nvc_put(k, var, vi, i, buf, v->tsize);
        }
        break;
    case SVCD_NVC_F_REAL: {
        double d;
        memcpy(&d, raw, 8);
        char id[16];
        nvc_vcd_id(id, nvc_handle(var, 0));
        fprintf(k->mem, "r%.16g %s\n", d, id);
        nvc_emit(k, vi, 0);
        break;
    }
    case SVCD_NVC_F_PHYSICAL: {
        uint64_t val = nvc_uint(raw, v->esize);
        uint32_t nunits;
        memcpy(&nunits, var->aux, 4);
        const uint8_t *u = var->aux + 4, *uend = var->aux + v->auxlen;
        for (uint32_t ui = 0; ui < nunits && u + 12 <= uend; ++ui) {
            int64_t mult;
            uint32_t len;
            memcpy(&mult, u, 8);
            memcpy(&len, u + 8, 4);
            const char *name = (const char *)u + 12;
            if (len > (size_t)(uend - u) - 12) break;
            if (mult != 0 && ((val % (uint64_t)mult) == 0 || ui + 1 == nunits)) {
                int n = snprintf(buf, need, "%" PRIi64 " %.*s", (int64_t)(val / (uint64_t)mult), (int)len, name);
                nvc_put(k, var, vi, 0, buf, n < 0 ? 0 : (size_t)n < need ? (size_t)n : need - 1);
                break;
            }
            u += 12 + ((len + 3) & ~3u);
        }
        break;
    }
    case SVCD_NVC_F_CHARS:
        for (uint32_t i = 0; i < v->count; ++i) {
            const uint8_t *p = raw + (size_t)i * v->size;
            if (v->auxlen) {
                for (uint32_t j = 0; j < v->size; ++j)
                    buf[j] = p[j] < v->auxlen ? (char)var->aux[p[j]] : '?';
                nvc_put(k, var, vi, i, buf, v->size);
            } else
                nvc_put(k, var, vi, i, (const char *)p, v->size);
        }
        break;
    case SVCD_NVC_F_ENUM: {
        uint64_t val = nvc_uint(raw, v->esize);
        uint32_t cnt, size;
        memcpy(&cnt, var->aux, 4);
        memcpy(&size, var->aux + 4, 4);
        if (val < cnt && 8 + (uint64_t)cnt * size <= v->auxlen) {
            const char *lit = (const char *)var->aux + 8 + val * size;
            nvc_put(k, var, vi, 0, lit, strnlen(lit, size));
        }
        break;
    }
    case SVCD_NVC_F_LOGIC3D: {
        const uint8_t *p = raw;
        for (uint32_t i = 0; i < v->count; ++i) {
            for (uint32_t j = 0; j < v->size; ++j, p += v->esize) {
                uint64_t code = nvc_uint(p, v->esize);
                buf[j] = code < 8 ? (char)var->aux[code] : 'x';
            }
            nvc_put(k, var, vi, i, buf, v->size);
        }
        break;
    }
    case SVCD_NVC_F_VERILOG:
        for (uint32_t i = 0; i < v->count; ++i) {
            const uint8_t *p = raw + (size_t)i * v->size;
            for (uint32_t j = 0; j < v->size; ++j)
                buf[j] = (char)var->aux[p[j] & 3];
            nvc_put(k, var, vi, i, buf, v->size);
        }
        break;
    }

    if (buf != small) free(buf);
}

/* Replay: walk the records of one log.  on_time(t, delta), on_value(i). */
typedef struct nvc_replay {
    const nvc_schema *sc;
    uint8_t *state;
    void *user;
    int (*on_time)(struct nvc_replay *r, uint64_t t, uint32_t delta);
    int (*on_value)(struct nvc_replay *r, uint32_t i);
    int (*on_end)(struct nvc_replay *r, uint64_t t);
    uint64_t now;
    uint64_t values, deltas;
} nvc_replay;

static int nvc_run(nvc_replay *r, const uint8_t *p, size_t len, char *err, size_t errlen)
{
    const uint8_t *end = p + len;
    while (p < end) {
        if (end - p < 4) return nvc_fail(err, errlen, "log: truncated record%s", NULL);
        uint32_t tag;
        memcpy(&tag, p, 4);
        p += 4;
        if (tag == SVCD_NVC_M_TIME) {
            if (end - p < 12) return nvc_fail(err, errlen, "log: truncated time%s", NULL);
            uint64_t t;
            uint32_t d;
            memcpy(&t, p, 8);
            memcpy(&d, p + 8, 4);
            p += 12;
            r->deltas++;
            if (r->on_time && r->on_time(r, t, d)) return -1;
            r->now = t;
        } else if (tag == SVCD_NVC_M_END) {
            if (end - p < 8) return nvc_fail(err, errlen, "log: truncated end%s", NULL);
            uint64_t t;
            memcpy(&t, p, 8);
            p += 8;
            if (r->on_end && r->on_end(r, t)) return -1;
            r->now = t;
        } else if (tag < r->sc->nvars) {
            const nvc_var *v = &r->sc->vars[tag];
            if ((size_t)(end - p) < v->v.vsize) return nvc_fail(err, errlen, "log: truncated value%s", NULL);
            memcpy(r->state + v->off, p, v->v.vsize);
            p += v->v.vsize;
            r->values++;
            if (r->on_value && r->on_value(r, tag)) return -1;
        } else
            return nvc_fail(err, errlen, "log: bad record tag%s", NULL);
    }
    return 0;
}

/*----------------------------------------------------------------------
 * VCD export
 */
typedef struct nvc_export {
    FILE *f;
    nvc_sink sink;
    uint8_t *out;      /* values last written */
    uint32_t *changed; /* variables changed in this time step, in order */
    uint8_t *mark;
    uint32_t nchanged;
    int started;       /* the first time step was written */
    int have_step;     /* records seen for the current time step */
    uint64_t step;     /* its time */
    uint64_t written;  /* last #time written */
    int wrote_time;
} nvc_export;

static void nvc_flush_step(nvc_replay *r)
{
    nvc_export *x = (nvc_export *)r->user;
    const nvc_schema *sc = r->sc;
    if (!x->have_step) return;

    nvc_sink *k = &x->sink;
    if (!x->started) {
        /* The values at the end of the first step, every variable */
        fprintf(x->f, "#%" PRIu64 "\n$dumpvars\n", x->step);
        k->all = 1;
        k->time_due = 0;
        for (uint32_t i = 0; i < sc->nvars; ++i)
            nvc_format(k, &sc->vars[i], i, r->state + sc->vars[i].off);
        k->all = 0;
        /* In FST's order: its first frame has the handles from the last */
        uint32_t maxh = 0;
        for (uint32_t i = 0; i < sc->nvars; ++i)
            for (uint32_t h = 0; h < sc->vars[i].v.count; ++h)
                if (nvc_handle(&sc->vars[i], h) > maxh) maxh = nvc_handle(&sc->vars[i], h);
        const char **byh = (const char **)calloc((size_t)maxh + 1, sizeof(char *));
        for (uint32_t i = 0; byh && i < sc->nvars; ++i)
            for (uint32_t h = 0; h < sc->vars[i].v.count; ++h)
                byh[nvc_handle(&sc->vars[i], h)] = k->last[i][h];
        for (uint32_t h = maxh; byh && h > 0; --h)
            if (byh[h]) fputs(byh[h], x->f);
        free(byh);
        fputs("$end\n", x->f);
        memcpy(x->out, r->state, sc->state_bytes);
        x->started = 1;
        x->written = x->step;
        x->wrote_time = 1;
    } else {
        k->time = x->step;
        k->time_due = 1;
        for (uint32_t c = 0; c < x->nchanged; ++c) {
            const uint32_t vi = x->changed[c];
            const nvc_var *v = &sc->vars[vi];
            if (!memcmp(x->out + v->off, r->state + v->off, v->v.vsize)) continue;
            nvc_format(k, v, vi, r->state + v->off);
            memcpy(x->out + v->off, r->state + v->off, v->v.vsize);
        }
        if (!k->time_due) x->written = x->step;
    }
    for (uint32_t c = 0; c < x->nchanged; ++c) x->mark[x->changed[c]] = 0;
    x->nchanged = 0;
    x->have_step = 0;
}

static int nvc_x_time(nvc_replay *r, uint64_t t, uint32_t delta)
{
    nvc_export *x = (nvc_export *)r->user;
    (void)delta;
    if (x->have_step && t != x->step) nvc_flush_step(r);
    x->step = t;
    x->have_step = 1;
    return 0;
}

static int nvc_x_value(nvc_replay *r, uint32_t i)
{
    nvc_export *x = (nvc_export *)r->user;
    if (!x->mark[i]) {
        x->mark[i] = 1;
        x->changed[x->nchanged++] = i;
    }
    return 0;
}

static int nvc_x_end(nvc_replay *r, uint64_t t)
{
    nvc_export *x = (nvc_export *)r->user;
    nvc_flush_step(r);
    /* As fst_close: the time the simulation ended */
    if (!x->started || x->written != t) fprintf(x->f, "#%" PRIu64 "\n", t);
    x->written = t;
    return 0;
}

int svcd_nvc_export_vcd(svcd_store *s, const char *out, char *err, size_t errlen)
{
    nvc_schema sc;
    if (nvc_parse(s, &sc, err, errlen)) return -1;

    int rc = -1;
    FILE *f = NULL;
    nvc_export x;
    memset(&x, 0, sizeof x);
    nvc_replay r;
    memset(&r, 0, sizeof r);

    r.sc = &sc;
    r.state = (uint8_t *)calloc(sc.state_bytes + 1, 1);
    x.out = (uint8_t *)calloc(sc.state_bytes + 1, 1);
    x.changed = (uint32_t *)calloc(sc.nvars + 1, 4);
    x.mark = (uint8_t *)calloc(sc.nvars + 1, 1);
    if (!r.state || !x.out || !x.changed || !x.mark) {
        nvc_fail(err, errlen, "out of memory%s", NULL);
        goto done;
    }
    if (!out) {
        nvc_fail(err, errlen, "export-vcd: an output file is needed for an nvc store (-o FILE)%s", NULL);
        goto done;
    }
    f = fopen(out, "wb");
    if (!f) {
        nvc_fail(err, errlen, "cannot write %s", out);
        goto done;
    }
    fwrite(sc.header, 1, sc.header_len, f);

    x.f = f;
    x.sink.f = f;
    x.sink.mem = open_memstream(&x.sink.line, &x.sink.line_len);
    x.sink.last = (char ***)calloc(sc.nvars + 1, sizeof(char **));
    if (!x.sink.mem || !x.sink.last) {
        nvc_fail(err, errlen, "out of memory%s", NULL);
        goto done;
    }
    for (uint32_t i = 0; i < sc.nvars; ++i)
        if (!(x.sink.last[i] = (char **)calloc(sc.vars[i].v.count, sizeof(char *)))) {
            nvc_fail(err, errlen, "out of memory%s", NULL);
            goto done;
        }
    r.user = &x;
    r.on_time = nvc_x_time;
    r.on_value = nvc_x_value;
    r.on_end = nvc_x_end;

    for (size_t i = 0; i < svcd_store_nsegs(s); ++i) {
        void *log = NULL;
        size_t loglen = 0;
        if (svcd_store_load(s, i, &log, &loglen, NULL, NULL, err, errlen)) goto done;
        int bad = nvc_run(&r, (const uint8_t *)log, loglen, err, errlen);
        free(log);
        if (bad) goto done;
    }
    nvc_flush_step(&r);

    if (fclose(f) != 0) {
        f = NULL;
        nvc_fail(err, errlen, "cannot write %s", out);
        goto done;
    }
    f = NULL;
    rc = 0;

done:
    if (f) fclose(f);
    if (x.sink.mem) fclose(x.sink.mem);
    free(x.sink.line);
    if (x.sink.last) {
        for (uint32_t i = 0; i < sc.nvars; ++i) {
            if (x.sink.last[i])
                for (uint32_t h = 0; h < sc.vars[i].v.count; ++h) free(x.sink.last[i][h]);
            free(x.sink.last[i]);
        }
        free(x.sink.last);
    }
    free(r.state);
    free(x.out);
    free(x.changed);
    free(x.mark);
    free(sc.vars);
    return rc;
}

/*----------------------------------------------------------------------
 * Verify and count
 */
int svcd_nvc_verify(svcd_store *s, char *err, size_t errlen)
{
    nvc_schema sc;
    if (nvc_parse(s, &sc, err, errlen)) return -1;

    int rc = -1;
    nvc_replay r;
    memset(&r, 0, sizeof r);
    r.sc = &sc;
    r.state = (uint8_t *)calloc(sc.state_bytes + 1, 1);
    if (!r.state) {
        nvc_fail(err, errlen, "out of memory%s", NULL);
        goto done;
    }

    for (size_t i = 0; i < svcd_store_nsegs(s); ++i) {
        void *log = NULL, *kf = NULL;
        size_t loglen = 0, kflen = 0;
        if (svcd_store_load(s, i, &log, &loglen, &kf, &kflen, err, errlen)) goto done;
        int bad = nvc_run(&r, (const uint8_t *)log, loglen, err, errlen);
        free(log);
        if (!bad && kflen != 8 + sc.state_bytes) {
            char what[64];
            snprintf(what, sizeof what, "%zu", i);
            nvc_fail(err, errlen, "segment %s: keyframe has the wrong size", what);
            bad = 1;
        }
        if (!bad) {
            uint64_t t;
            memcpy(&t, kf, 8);
            const svcd_seg_info *si = svcd_store_seg(s, i);
            if (t != si->t_last || r.now > t) {
                char what[64];
                snprintf(what, sizeof what, "%zu", i);
                nvc_fail(err, errlen, "segment %s: keyframe time is not the segment's end", what);
                bad = 1;
            }
        }
        if (!bad && memcmp((const uint8_t *)kf + 8, r.state, sc.state_bytes)) {
            for (uint32_t k = 0; k < sc.nvars; ++k) {
                const nvc_var *v = &sc.vars[k];
                if (memcmp((const uint8_t *)kf + 8 + v->off, r.state + v->off, v->v.vsize)) {
                    char what[64];
                    snprintf(what, sizeof what, "%zu (variable %u)", i, k);
                    nvc_fail(err, errlen, "segment %s: replay does not reach the keyframe", what);
                    break;
                }
            }
            bad = 1;
        }
        free(kf);
        if (bad) goto done;
    }
    rc = 0;

done:
    free(r.state);
    free(sc.vars);
    return rc;
}

typedef struct nvc_count_ctx {
    uint64_t steps;
    int any;
    uint64_t last;
} nvc_count_ctx;

static int nvc_c_time(nvc_replay *r, uint64_t t, uint32_t delta)
{
    nvc_count_ctx *c = (nvc_count_ctx *)r->user;
    (void)delta;
    if (!c->any || t != c->last) c->steps++;
    c->any = 1;
    c->last = t;
    return 0;
}

int svcd_nvc_count(svcd_store *s, svcd_nvc_counts *out, char *err, size_t errlen)
{
    nvc_schema sc;
    if (nvc_parse(s, &sc, err, errlen)) return -1;
    memset(out, 0, sizeof *out);

    nvc_count_ctx c;
    memset(&c, 0, sizeof c);
    nvc_replay r;
    memset(&r, 0, sizeof r);
    r.sc = &sc;
    r.user = &c;
    r.on_time = nvc_c_time;
    r.state = (uint8_t *)calloc(sc.state_bytes + 1, 1);
    int rc = -1;
    if (!r.state) {
        nvc_fail(err, errlen, "out of memory%s", NULL);
        goto done;
    }
    for (size_t i = 0; i < svcd_store_nsegs(s); ++i) {
        void *log = NULL;
        size_t loglen = 0;
        if (svcd_store_load(s, i, &log, &loglen, NULL, NULL, err, errlen)) goto done;
        out->bytes += loglen;
        int bad = nvc_run(&r, (const uint8_t *)log, loglen, err, errlen);
        free(log);
        if (bad) goto done;
    }
    out->vars = sc.nvars;
    out->values = r.values;
    out->deltas = r.deltas;
    out->steps = c.steps;
    rc = 0;

done:
    free(r.state);
    free(sc.vars);
    return rc;
}
