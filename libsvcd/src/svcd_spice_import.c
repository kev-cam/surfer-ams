/* SPDX-License-Identifier: GPL-3.0-or-later
 * SPDX-FileCopyrightText: 2026 D. Kevin Cameron
 *
 * The raw file of another simulator as a store (svcd_spice.h,
 * svcd_spice_import): what Xyce and VACASK write themselves, made of the
 * file a SPICE simulator leaves.  Read are
 *
 *   - SPICE3 raw files (ngspice, Xyce, VACASK, svcd export-raw, ...):
 *     an ASCII header, then "Binary:" and a double per value (two with
 *     "Flags: complex"), or "Values:" and the values as text;
 *     several plots one after another (ngspice's write of more than one
 *     analysis);
 *   - LTspice's: the header in UTF-16LE; binary values float32 but the
 *     axis (time: a double, its sign a mark of LTspice's own, dropped), all
 *     doubles with "Flags: double", complex as doubles; "fastaccess"
 *     (column by column) too.
 *
 * The store keeps the header (as UTF-8, "Values:" read as "Binary:", the
 * number of points its own), so svcd export-raw gives back a SPICE3
 * binary raw file of the run: the same bytes for one that was one.
 */
#ifndef _GNU_SOURCE
#define _GNU_SOURCE
#endif
#include "svcd_spice.h"

#include <ctype.h>
#include <errno.h>
#include <fcntl.h>
#include <math.h>
#include <stdarg.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/mman.h>
#include <sys/stat.h>
#include <unistd.h>

static int imp_fail(char *err, size_t errlen, const char *fmt, ...)
{
    if (err && errlen) {
        va_list ap;
        va_start(ap, fmt);
        vsnprintf(err, errlen, fmt, ap);
        va_end(ap);
    }
    return -1;
}

/* A growing string */
typedef struct sbuf {
    char *s;
    size_t len, cap;
    int oom;
} sbuf;

static void sb_add(sbuf *b, const char *p, size_t n)
{
    if (b->oom) return;
    if (b->len + n + 1 > b->cap) {
        size_t cap = b->cap ? b->cap : 256;
        while (b->len + n + 1 > cap) cap *= 2;
        char *s = (char *)realloc(b->s, cap);
        if (!s) {
            b->oom = 1;
            return;
        }
        b->s = s;
        b->cap = cap;
    }
    memcpy(b->s + b->len, p, n);
    b->len += n;
    b->s[b->len] = 0;
}

static void sb_str(sbuf *b, const char *p) { sb_add(b, p, strlen(p)); }

/* The file, and where in it */
typedef struct rfile {
    const unsigned char *d;
    size_t size;
    int wide; /* UTF-16LE (LTspice) */
} rfile;

/* The next line from *pos, UTF-8 into line (without its end); *pos past
 * it.  0, or -1 at the end of the file. */
static int read_line(const rfile *f, size_t *pos, sbuf *line)
{
    line->len = 0;
    if (line->s) line->s[0] = 0;
    if (*pos >= f->size) return -1;
    size_t p = *pos;
    if (!f->wide) {
        const unsigned char *nl = (const unsigned char *)memchr(f->d + p, '\n', f->size - p);
        size_t end = nl ? (size_t)(nl - f->d) : f->size;
        size_t n = end - p;
        if (n && f->d[p + n - 1] == '\r') --n;
        sb_add(line, (const char *)f->d + p, n);
        *pos = nl ? end + 1 : f->size;
    } else {
        int ended = 0;
        while (p + 1 < f->size) {
            unsigned c = f->d[p] | (unsigned)f->d[p + 1] << 8;
            p += 2;
            if (c == '\n') {
                ended = 1;
                break;
            }
            if (c == '\r') continue;
            char u[3];
            if (c < 0x80) {
                u[0] = (char)c;
                sb_add(line, u, 1);
            } else if (c < 0x800) {
                u[0] = (char)(0xc0 | c >> 6);
                u[1] = (char)(0x80 | (c & 0x3f));
                sb_add(line, u, 2);
            } else if (c >= 0xd800 && c < 0xe000) {
                sb_add(line, "?", 1); /* (a surrogate: not in a header) */
            } else {
                u[0] = (char)(0xe0 | c >> 12);
                u[1] = (char)(0x80 | ((c >> 6) & 0x3f));
                u[2] = (char)(0x80 | (c & 0x3f));
                sb_add(line, u, 3);
            }
        }
        /* (no end of line: the rest of the file, an odd byte too) */
        *pos = ended ? p : f->size;
    }
    if (!line->s) sb_add(line, "", 0);
    return line->oom ? -1 : 0;
}

static int starts(const char *s, const char *prefix)
{
    return !strncasecmp(s, prefix, strlen(prefix));
}

/* One plot of the file */
typedef struct rplot {
    sbuf header; /* for svcd_spice_open: UTF-8, the points marker in it */
    char plotname[128];
    size_t nvars;
    char **names, **types;
    int complex, ascii, fastaccess, all_double, axis_double;
    unsigned long long header_points, points;
    int truncated;
    int cut; /* (text: the file ends in a point) */
    size_t data, end; /* the values, in the file (binary) */
    double *values;   /* ascii: points x (nvars or 2 nvars) */
} rplot;

static void plot_free(rplot *p)
{
    free(p->header.s);
    for (size_t i = 0; i < p->nvars; ++i) {
        if (p->names) free(p->names[i]);
        if (p->types) free(p->types[i]);
    }
    free(p->names);
    free(p->types);
    free(p->values);
    memset(p, 0, sizeof *p);
}

/* The bytes of value v of a binary point */
static size_t value_size(const rplot *p, size_t v)
{
    if (p->complex) return 16;
    if (p->all_double || (v == 0 && p->axis_double)) return 8;
    return 4;
}

static size_t row_size(const rplot *p)
{
    size_t n = 0;
    for (size_t v = 0; v < p->nvars; ++v) n += value_size(p, v);
    return n;
}

/* The header of a plot from *pos (its "Binary:" or "Values:" line read) */
static int read_header(const rfile *f, size_t *pos, rplot *p, const rplot *first, char *err,
                       size_t errlen)
{
    sbuf line = {0};
    int have_vars = 0, have_points = 0, done = 0;
    size_t nvars = 0;
    while (!done && read_line(f, pos, &line) == 0) {
        const char *l = line.s;
        if (!*l && !p->header.len) continue; /* (blank lines between plots) */
        if (starts(l, "Binary:") || starts(l, "Values:")) {
            p->ascii = starts(l, "Values:");
            if (!have_points) sb_str(&p->header, "No. Points: " SVCD_SPICE_POINTS "\n");
            sb_str(&p->header, "Binary:\n");
            done = 1;
            break;
        }
        if (!p->header.len && first && starts(l, "Plotname:")) {
            /* Xyce's .STEP: the plots after the first have no Title: (or
             * Date:): the first's, so each store's header is a whole one */
            const char *h = first->header.s, *e = h;
            while (*e && !starts(e, "Plotname:")) {
                const char *nl = strchr(e, '\n');
                e = nl ? nl + 1 : e + strlen(e);
            }
            sb_add(&p->header, h, (size_t)(e - h));
        }
        if (!p->header.len && !starts(l, "Title:")) {
            imp_fail(err, errlen, "not a SPICE raw file (it begins \"%.40s\")", l);
            free(line.s);
            return -1;
        }
        if (starts(l, "Plotname:")) {
            const char *v = l + 9;
            while (*v == ' ' || *v == '\t') ++v;
            snprintf(p->plotname, sizeof p->plotname, "%s", v);
        } else if (starts(l, "No. Variables:")) {
            char *e;
            unsigned long n = strtoul(l + 14, &e, 10);
            if (e == l + 14 || n == 0 || n > 1000000) {
                imp_fail(err, errlen, "bad \"%s\"", l);
                free(line.s);
                return -1;
            }
            nvars = n;
        } else if (starts(l, "No. Points:")) {
            /* the count's field (it and the spaces after it) as the marker
             * and as many spaces, so the store gives back the same bytes */
            const char *v = l + 11;
            const char *d = v;
            while (*d == ' ' || *d == '\t') ++d;
            char *e;
            p->header_points = strtoull(d, &e, 10);
            size_t field = strlen(d);
            sb_add(&p->header, l, (size_t)(d - l));
            sb_str(&p->header, SVCD_SPICE_POINTS);
            for (size_t i = strlen(SVCD_SPICE_POINTS); i < field; ++i) sb_add(&p->header, " ", 1);
            sb_add(&p->header, "\n", 1);
            have_points = 1;
            continue;
        } else if (starts(l, "Flags:")) {
            /* (fastaccess, by column, is no more: the store gives points) */
            sbuf fl = {0};
            sb_str(&fl, "Flags:");
            char *copy = strdup(l + 6);
            if (!copy) break;
            for (char *t = strtok(copy, " \t"); t; t = strtok(NULL, " \t")) {
                if (!strcasecmp(t, "complex")) p->complex = 1;
                if (!strcasecmp(t, "double")) p->all_double = 1;
                if (!strcasecmp(t, "fastaccess")) {
                    p->fastaccess = 1;
                    continue;
                }
                sb_str(&fl, " ");
                sb_str(&fl, t);
            }
            free(copy);
            sb_add(&p->header, fl.s, fl.len);
            sb_add(&p->header, "\n", 1);
            free(fl.s);
            continue;
        } else if (starts(l, "Variables:")) {
            if (have_vars) {
                free(line.s);
                return imp_fail(err, errlen, "two \"Variables:\" in a plot");
            }
            if (!nvars) {
                free(line.s);
                return imp_fail(err, errlen, "\"Variables:\" before \"No. Variables:\"");
            }
            if (!have_points) {
                sb_str(&p->header, "No. Points: " SVCD_SPICE_POINTS "\n");
                have_points = 1;
            }
            sb_add(&p->header, l, line.len);
            sb_add(&p->header, "\n", 1);
            p->names = (char **)calloc(nvars, sizeof *p->names);
            p->types = (char **)calloc(nvars, sizeof *p->types);
            if (!p->names || !p->types) break;
            p->nvars = nvars;
            /* (ngspice may put the first on the Variables: line itself) */
            const char *rest = l + 10;
            while (*rest == ' ' || *rest == '\t') ++rest;
            size_t got = 0;
            int first_inline = *rest != 0;
            while (got < nvars) {
                const char *vl;
                if (first_inline) {
                    vl = rest;
                    first_inline = 0;
                } else {
                    if (read_line(f, pos, &line) < 0) break;
                    vl = line.s;
                    sb_add(&p->header, line.s, line.len);
                    sb_add(&p->header, "\n", 1);
                }
                char idx[32], name[1024], type[256];
                type[0] = 0;
                if (sscanf(vl, "%31s %1023s %255s", idx, name, type) < 2) {
                    imp_fail(err, errlen, "bad variable line \"%s\"", vl);
                    free(line.s);
                    return -1;
                }
                p->names[got] = strdup(name);
                p->types[got] = strdup(type);
                if (!p->names[got] || !p->types[got]) break;
                ++got;
            }
            if (got < nvars) {
                free(line.s);
                return imp_fail(err, errlen, "%zu variables of %zu", got, nvars);
            }
            have_vars = 1;
            continue;
        }
        sb_add(&p->header, l, line.len);
        sb_add(&p->header, "\n", 1);
    }
    free(line.s);
    if (p->header.oom) return imp_fail(err, errlen, "out of memory");
    if (!done) return imp_fail(err, errlen, "the header has no \"Binary:\" or \"Values:\"");
    if (!have_vars) return imp_fail(err, errlen, "the header has no variables");
    return 0;
}

/* (for a variable's type) */
static const char *unit_of(const char *type)
{
    if (!strcasecmp(type, "time")) return "s";
    if (!strcasecmp(type, "frequency")) return "Hz";
    if (!strcasecmp(type, "voltage")) return "V";
    if (!strcasecmp(type, "current") || !strcasecmp(type, "device_current")) return "A";
    return NULL;
}

/* The unit of variable v: by its type, or for a type that says nothing
 * (VACASK's "notype") by the name of an axis, as VACASK's own writer goes */
static const char *unit_of_var(const rplot *p, size_t v)
{
    const char *u = unit_of(p->types[v]);
    if (u || (*p->types[v] && strcasecmp(p->types[v], "notype"))) return u;
    if (!strcasecmp(p->names[v], "time")) return "s";
    if (!strcasecmp(p->names[v], "frequency")) return "Hz";
    return NULL;
}

/* The axis: the first variable of time or frequency, else the first */
static size_t axis_of(const rplot *p)
{
    for (size_t v = 0; v < p->nvars; ++v) {
        const char *u = unit_of_var(p, v);
        if (u && (!strcmp(u, "s") || !strcmp(u, "Hz"))) return v;
    }
    return 0;
}

/* The binary values of a plot: which layout, and where they end.  More
 * points than the file holds (a run cut short) is the points it holds, the
 * last plot only. */
static int binary_extent(const rfile *f, rplot *p, int last, char *err, size_t errlen)
{
    size_t left = f->size - p->data;
    if (f->wide && !p->complex && !p->all_double) {
        /* LTspice: floats, but the axis (a double) of a plot that has one */
        p->axis_double = strcasecmp(p->types[0], "time") == 0 ||
                         strcasecmp(p->types[0], "frequency") == 0;
        /* (the size decides where the plot says nothing) */
        if (last && p->header_points) {
            rplot q = *p;
            for (int a = 0; a < 2; ++a) {
                q.axis_double = a;
                if (row_size(&q) * p->header_points == left) p->axis_double = a;
            }
        }
    } else if (!f->wide) {
        p->all_double = 1;
    }
    size_t row = row_size(p);
    unsigned long long fit = row ? left / row : 0;
    p->points = p->header_points;
    if (p->points > fit || (last && !p->points)) {
        if (!last && p->points > fit)
            return imp_fail(err, errlen, "plot \"%s\": %llu points, room for %llu", p->plotname,
                            p->points, fit);
        if (p->fastaccess && p->points)
            return imp_fail(err, errlen, "plot \"%s\": cut short, by column (fastaccess)",
                            p->plotname);
        /* (a count not given, and part of a point: cut short too) */
        p->truncated = p->points > fit || (!p->points && row && left % row);
        p->points = fit;
    }
    p->end = p->data + (size_t)(p->points * row);
    return 0;
}

static double le_double(const unsigned char *b)
{
    double d;
    memcpy(&d, b, 8);
    return d;
}

static double le_float(const unsigned char *b)
{
    float x;
    memcpy(&x, b, 4);
    return x;
}

/* Point k of a binary plot into out (nvars, or 2 nvars with complex) */
static void binary_point(const rfile *f, const rplot *p, unsigned long long k, double *out)
{
    size_t col = p->data;
    size_t off = p->data + (size_t)(k * row_size(p));
    for (size_t v = 0; v < p->nvars; ++v) {
        size_t sz = value_size(p, v);
        const unsigned char *b = f->d + (p->fastaccess ? col + (size_t)(k * sz) : off);
        if (p->complex) {
            out[2 * v] = le_double(b);
            out[2 * v + 1] = le_double(b + 8);
        } else {
            out[v] = sz == 8 ? le_double(b) : le_float(b);
        }
        col += (size_t)(p->points * sz);
        off += sz;
    }
    /* (LTspice marks points of its own with the sign of the time) */
    if (f->wide && !p->complex && (!strcasecmp(p->names[0], "time") || !strcasecmp(p->types[0], "time")))
        out[0] = fabs(out[0]);
}

/* The token at *t of s (n bytes) into tok: -1 if it does not fit */
static int read_token(const char *s, size_t n, size_t *t, char *tok, size_t size)
{
    size_t j = 0;
    while (*t < n && !isspace((unsigned char)s[*t])) {
        if (j + 1 >= size) {
            tok[j] = 0;
            return -1;
        }
        tok[j++] = s[(*t)++];
    }
    tok[j] = 0;
    return 0;
}

/* The values of an ASCII plot from *pos: kept (keep) or only read past */
static int ascii_values(const rfile *f, size_t *pos, rplot *p, int keep, char *err, size_t errlen)
{
    const size_t per = p->complex ? 2 * p->nvars : p->nvars;
    size_t cap = 0;
    unsigned long long k = 0;
    /* (wide: the values as narrow text first) */
    char *text = NULL;
    size_t tlen = 0, t = 0;
    if (f->wide) {
        tlen = (f->size - *pos) / 2;
        text = (char *)malloc(tlen + 1);
        if (!text) return imp_fail(err, errlen, "out of memory");
        for (size_t i = 0; i < tlen; ++i) {
            unsigned c = f->d[*pos + 2 * i] | (unsigned)f->d[*pos + 2 * i + 1] << 8;
            text[i] = c < 0x80 ? (char)c : ' ';
        }
        text[tlen] = 0;
    }
    const char *s = f->wide ? text : (const char *)f->d + *pos;
    const size_t n = f->wide ? tlen : f->size - *pos;
#define SKIP_WS                                                                                    \
    while (t < n && isspace((unsigned char)s[t])) ++t
    int rc = 0;
    for (;;) {
        SKIP_WS;
        if (t >= n || (p->header_points && k >= p->header_points)) break;
        /* the next plot (Xyce's .STEP: from the second on, Plotname:) */
        if ((n - t >= 6 && !strncasecmp(s + t, "Title:", 6)) ||
            (n - t >= 9 && !strncasecmp(s + t, "Plotname:", 9)))
            break;
        /* the point's number */
        char num[64];
        size_t j = 0;
        if (read_token(s, n, &t, num, sizeof num) < 0) num[sizeof num - 1] = 0;
        j = strlen(num);
        if (!j || strspn(num, "0123456789") != j) {
            rc = imp_fail(err, errlen, "plot \"%s\": point %llu: \"%s\" is not its number",
                          p->plotname, k, num);
            break;
        }
        if (keep && (k + 1) * per > cap) {
            cap = cap ? 2 * cap : 1024 * per;
            double *nv = (double *)realloc(p->values, cap * sizeof *nv);
            if (!nv) {
                rc = imp_fail(err, errlen, "out of memory");
                break;
            }
            p->values = nv;
        }
        int cut = 0; /* (the file ends in the point: a run cut short) */
        for (size_t v = 0; v < p->nvars && !rc && !cut; ++v) {
            SKIP_WS;
            char tok[128];
            if (read_token(s, n, &t, tok, sizeof tok) < 0) {
                rc = imp_fail(err, errlen,
                              "plot \"%s\": point %llu: a value of %zu characters or more",
                              p->plotname, k, sizeof tok);
                break;
            }
            /* (the last value of the file with nothing after it, where the
             * header wants more: it may be cut in two) */
            if (t >= n && !(p->header_points && k + 1 == p->header_points && v + 1 == p->nvars)) {
                cut = 1;
                break;
            }
            char *e;
            double re = strtod(tok, &e), im = 0;
            /* (a number the end of the file cuts: "", "-", "1e") */
            if ((e == tok || (*e && *e != ',')) && t >= n) {
                cut = 1;
                break;
            }
            if (e == tok || (*e && !(p->complex && *e == ','))) {
                rc = imp_fail(err, errlen, "plot \"%s\": point %llu: \"%s\" is not a number",
                              p->plotname, k, tok);
                break;
            }
            if (p->complex) {
                if (*e != ',') {
                    rc = imp_fail(err, errlen, "plot \"%s\": point %llu: \"%s\" is not re,im",
                                  p->plotname, k, tok);
                    break;
                }
                const char *ip = e + 1;
                if (!*ip) {
                    /* Xyce: "re, im" (a space after the comma) */
                    SKIP_WS;
                    if (read_token(s, n, &t, tok, sizeof tok) < 0) {
                        rc = imp_fail(err, errlen,
                                      "plot \"%s\": point %llu: a value of %zu characters or more",
                                      p->plotname, k, sizeof tok);
                        break;
                    }
                    ip = tok;
                }
                im = strtod(ip, &e);
                if ((e == ip || *e) && t >= n) {
                    cut = 1;
                    break;
                }
                if (e == ip || *e) {
                    rc = imp_fail(err, errlen, "plot \"%s\": point %llu: \"%s\" is not re,im",
                                  p->plotname, k, ip);
                    break;
                }
            }
            if (keep) {
                double *row = p->values + k * per;
                if (p->complex) {
                    row[2 * v] = re;
                    row[2 * v + 1] = im;
                } else {
                    row[v] = re;
                }
            }
        }
        if (cut) {
            p->cut = 1;
            break;
        }
        if (rc) break;
        ++k;
    }
#undef SKIP_WS
    if (!rc) {
        p->truncated = (p->header_points && k < p->header_points) || p->cut;
        p->points = k;
        if (!f->wide) *pos += t;
        else *pos = f->size;
    }
    free(text);
    return rc;
}

/* The kind of analysis of a plot name, as ngspice and VACASK name
 * analyses (the first that is in the name, as a word; Xyce's .STEP plots
 * begin "Step Analysis: ... params: ..." and end in the analysis's name) */
static const char *kind_of(const char *plotname)
{
    static const struct {
        const char *word, *kind;
    } kinds[] = {
        {"S-parameter", "sp"},
        {"S-Parameter", "sp"},
        {"HBAC", "hbac"},
        {"HB Periodic Noise", "hbnoise"},
        {"PSS Periodic Noise", "pnoise"},
        {"PAC", "pac"},
        {"Harmonic Balance", "hb"},
        {"Stability", "stb"},
        {"Transfer Function", "tf"},
        {"Incremental", "dcinc"},
        {"Noise", "noise"},
        {"Transient", "tran"},
        {"Operating Point", "op"},
        {"Pole", "pz"},
        {"Distortion", "disto"},
        {"Sensitivity", "sens"},
        {"DC", "dc"},
        {"AC", "ac"},
    };
    const char *name = plotname;
    if (starts(plotname, "Step Analysis") && strstr(plotname, "params:")) {
        /* (the analysis: after the last "value = V") */
        const char *v = strstr(plotname, "params:"), *last;
        while ((last = strstr(v, "value =")) != NULL) v = last + 7;
        while (*v == ' ') ++v;
        while (*v && *v != ' ') ++v;
        name = v;
    }
    for (size_t i = 0; i < sizeof kinds / sizeof kinds[0]; ++i) {
        const size_t wl = strlen(kinds[i].word);
        const char *at = strstr(name, kinds[i].word);
        /* (a word of its own: the AC of "PAC" is not) */
        while (at && ((at > name && isalnum((unsigned char)at[-1])) || isalnum((unsigned char)at[wl])))
            at = strstr(at + 1, kinds[i].word);
        if (at) return kinds[i].kind;
    }
    return "plot";
}

/* The scope of plot k: its kind, numbered as ngspice numbers its plots
 * (tran1, ac1, op1, noise2, ...) */
static void scope_of(rplot *plots, int k, char *out, size_t n)
{
    const char *kind = kind_of(plots[k].plotname);
    int nth = 0;
    for (int j = 0; j <= k; ++j)
        if (!strcmp(kind_of(plots[j].plotname), kind)) ++nth;
    snprintf(out, n, "%s%d", kind, nth);
}

int svcd_spice_import(const char *raw, const char *dir, int plot, const char *scope_name,
                      svcd_spice_import_info *info, char *err, size_t errlen)
{
    if (info) memset(info, 0, sizeof *info);
    int fd = open(raw, O_RDONLY | O_CLOEXEC);
    if (fd < 0) return imp_fail(err, errlen, "%s: %s", raw, strerror(errno));
    struct stat sb;
    if (fstat(fd, &sb) < 0 || !S_ISREG(sb.st_mode) || sb.st_size == 0) {
        close(fd);
        return imp_fail(err, errlen, "%s: not a file with something in it", raw);
    }
    void *m = mmap(NULL, (size_t)sb.st_size, PROT_READ, MAP_PRIVATE, fd, 0);
    close(fd);
    if (m == MAP_FAILED) return imp_fail(err, errlen, "%s: %s", raw, strerror(errno));
    rfile f = {(const unsigned char *)m, (size_t)sb.st_size, 0};
    f.wide = f.size >= 4 && f.d[1] == 0 && f.d[3] == 0 && f.d[0] != 0;

    rplot *plots = NULL;
    int nplots = 0, rc = 0;
    size_t pos = 0;
    while (pos < f.size) {
        /* (nothing but blank space left: done) */
        size_t q = pos;
        while (q < f.size && (isspace(f.d[q]) || (f.wide && f.d[q] == 0))) ++q;
        if (q >= f.size) break;
        rplot *np = (rplot *)realloc(plots, (size_t)(nplots + 1) * sizeof *plots);
        if (!np) {
            rc = imp_fail(err, errlen, "out of memory");
            break;
        }
        plots = np;
        rplot *p = &plots[nplots++];
        memset(p, 0, sizeof *p);
        if ((rc = read_header(&f, &pos, p, nplots > 1 ? &plots[0] : NULL, err, errlen)) < 0) break;
        p->data = pos;
        if (p->ascii) {
            rc = ascii_values(&f, &pos, p, plot == nplots && dir, err, errlen);
        } else {
            /* (the last plot: nothing that could be another after it) */
            int last = 1;
            rplot probe = *p;
            probe.all_double = probe.all_double || !f.wide;
            size_t end = p->data + (size_t)(p->header_points * row_size(&probe));
            if (!f.wide && end < f.size) {
                size_t r = end;
                while (r < f.size && isspace(f.d[r])) ++r;
                last = !((f.size - r >= 6 && !strncmp((const char *)f.d + r, "Title:", 6)) ||
                         (f.size - r >= 9 && !strncmp((const char *)f.d + r, "Plotname:", 9)));
            }
            rc = binary_extent(&f, p, last, err, errlen);
            pos = p->end;
            /* (the last plot, or one cut short: the end of what was
             * written; what is after it is no plot) */
            if (!rc && (p->truncated || last)) break;
        }
        if (rc < 0) break;
        if (f.wide) break; /* (LTspice: one plot a file) */
    }
    if (!rc && !nplots) rc = imp_fail(err, errlen, "%s: no plot", raw);
    if (!rc && (plot < 0 || plot > nplots))
        rc = imp_fail(err, errlen, "%s has %d plot%s, not a plot %d", raw, nplots,
                      nplots == 1 ? "" : "s", plot);
    rplot *p = !rc && plot > 0 ? &plots[plot - 1] : NULL;
    if (info && !rc) {
        info->plots = nplots;
        info->dialect = f.wide ? (plots[0].ascii ? "LTspice text" : "LTspice binary")
                               : (plots[0].ascii ? "SPICE3 text" : "SPICE3 binary");
        if (p) {
            info->plot = plot;
            info->points = p->points;
            info->nvars = p->nvars;
            info->complex = p->complex;
            info->truncated = p->truncated;
            snprintf(info->plotname, sizeof info->plotname, "%s", p->plotname);
            if (scope_name) snprintf(info->scope, sizeof info->scope, "%s", scope_name);
            else scope_of(plots, plot - 1, info->scope, sizeof info->scope);
        }
    }
    if (!rc && p && dir) {
        const size_t per = p->complex ? 2 * p->nvars : p->nvars;
        const size_t axis = axis_of(p);
        const char **units = (const char **)calloc(p->nvars, sizeof *units);
        double *row = (double *)calloc(per, sizeof *row);
        if (!units || !row) rc = imp_fail(err, errlen, "out of memory");
        double t_stop = 0;
        for (unsigned long long k = 0; !rc && k < p->points; ++k) {
            const double *r = p->ascii ? p->values + k * per : (binary_point(&f, p, k, row), row);
            double a = fabs(r[p->complex ? 2 * axis : axis]);
            if (a > t_stop && isfinite(a)) t_stop = a;
        }
        if (!rc) {
            for (size_t v = 0; v < p->nvars; ++v) units[v] = unit_of_var(p, v);
            char scope[64];
            if (scope_name) snprintf(scope, sizeof scope, "%s", scope_name);
            else scope_of(plots, plot - 1, scope, sizeof scope);
            svcd_spice_opts o;
            memset(&o, 0, sizeof o);
            o.header = p->header.s;
            o.nvars = p->nvars;
            o.names = (const char *const *)p->names;
            o.units = units;
            o.scope = scope;
            /* the unit Xyce's and VACASK's own stores have (they give no
             * end: 1 fs, 1 uHz for Hz), so a run imported and one stored
             * by its simulator are on the same times; the finest that fits
             * only for a run that does not fit that (2^62 units) */
            const int hz = units[axis] && !strcmp(units[axis], "Hz");
            o.t_stop = t_stop < (hz ? 4.6e12 : 4.6e3) ? 0 : t_stop;
            o.axis = axis;
            o.complex = p->complex;
            /* (no time or frequency: a DC sweep, an operating point) */
            o.by_point = !units[axis] || (strcmp(units[axis], "s") && strcmp(units[axis], "Hz"));
            svcd_spice *s = svcd_spice_open(dir, &o, err, errlen);
            if (!s) rc = -1;
            for (unsigned long long k = 0; !rc && k < p->points; ++k) {
                const double *r =
                    p->ascii ? p->values + k * per : (binary_point(&f, p, k, row), row);
                if (svcd_spice_point(s, r) < 0)
                    rc = imp_fail(err, errlen, "%s: point %llu could not be written", dir, k);
            }
            if (s && svcd_spice_close(s, rc ? NULL : err, rc ? 0 : errlen) < 0 && !rc) rc = -1;
        }
        free(units);
        free(row);
    }
    for (int i = 0; i < nplots; ++i) plot_free(&plots[i]);
    free(plots);
    munmap(m, f.size);
    return rc;
}
