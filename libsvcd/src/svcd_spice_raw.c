/* SPDX-License-Identifier: GPL-3.0-or-later
 * SPDX-FileCopyrightText: 2026 D. Kevin Cameron
 *
 * The SPICE3 raw file of a SPICE run's store made again (svcd_spice.h):
 * the reading half of svcd_spice, on its own so that a reader without the
 * writer (Surfer's svcd crate) has it.
 */
#ifndef _GNU_SOURCE
#define _GNU_SOURCE
#endif
#include "svcd_spice.h"
#include "svcd.h"
#include "svcd_nvc.h"

#include <errno.h>
#include <stdarg.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>

/* (its own name: the vendored builds include every file in one unit) */
static int raw_fail(char *err, size_t errlen, const char *fmt, ...)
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
 * The raw file again
 */

/* The INFO section of the store's schema, after SVCD_SPICE_INFO: the
 * header text (not NUL terminated) */
static int spice_header(svcd_store *st, const char **text, size_t *len)
{
    size_t blen = 0;
    const uint8_t *b = (const uint8_t *)svcd_store_schema(st, &blen);
    if (!b || strcmp(svcd_store_dialect(st), SVCD_NVC_DIALECT)) return -1;
    const size_t pre = strlen(SVCD_SPICE_INFO);
    for (size_t at = 0; at + 16 <= blen;) {
        uint32_t type;
        uint64_t n;
        memcpy(&type, b + at, 4);
        memcpy(&n, b + at + 8, 8);
        if (n > blen - at - 16) return -1;
        if (type == SVCD_NVC_S_INFO) {
            if (n < pre || memcmp(b + at + 16, SVCD_SPICE_INFO, pre)) return -1;
            *text = (const char *)b + at + 16 + pre;
            *len = (size_t)n - pre;
            return 0;
        }
        at += 16 + (size_t)n;
    }
    return -1;
}

int svcd_spice_is_run(const char *dir)
{
    char err[256];
    svcd_store *st = svcd_store_open(dir, err, sizeof err);
    if (!st) return 0;
    const char *text;
    size_t len;
    int r = spice_header(st, &text, &len) == 0;
    svcd_store_close(st);
    return r;
}

typedef struct rows {
    size_t nvars;
    double *cur;      /* the values in force, per store variable */
    int open;         /* a step is under way */
    char *buf;        /* the rows */
    size_t len, cap;
    unsigned long long points;
    int oom;
} rows;

static void rows_flush(rows *r)
{
    if (!r->open) return;
    r->open = 0;
    const size_t need = r->nvars * sizeof(double);
    if (r->len + need > r->cap) {
        size_t cap = r->cap ? r->cap * 2 : 1 << 16;
        while (cap < r->len + need) cap *= 2;
        char *b = (char *)realloc(r->buf, cap);
        if (!b) {
            r->oom = 1;
            return;
        }
        r->buf = b;
        r->cap = cap;
    }
    memcpy(r->buf + r->len, r->cur, need); /* (little-endian doubles) */
    r->len += need;
    r->points++;
}

static void rows_time(void *user, const svcd_time *t, int kind)
{
    rows *r = (rows *)user;
    (void)t;
    rows_flush(r);
    if (kind != SVCD_NVC_END) r->open = 1;
}

static void rows_event(void *user, const svcd_nvc_event *ev)
{
    rows *r = (rows *)user;
    if (ev->var >= r->nvars) return;
    /* a point is an event's start (the writer writes each at its own
     * point), so its value there is the level */
    r->cur[ev->var] = ev->level;
}

static void rows_value(void *user, uint32_t handle, const char *tok, size_t len)
{
    (void)user;
    (void)handle;
    (void)tok;
    (void)len;
}

static void count_var(void *user, const char *path, uint32_t var, uint32_t handle)
{
    size_t *nv = (size_t *)user;
    (void)path;
    (void)handle;
    if ((size_t)var + 1 > *nv) *nv = (size_t)var + 1;
}

int svcd_spice_raw_mem(const char *dir, char **out, size_t *outlen, int *live, char *err,
                       size_t errlen)
{
    svcd_store *st = svcd_store_open(dir, err, errlen);
    if (!st) return -1;
    const char *text;
    size_t tlen;
    if (spice_header(st, &text, &tlen) < 0) {
        svcd_store_close(st);
        return raw_fail(err, errlen, "%s is not the store of a SPICE run", dir);
    }
    /* the variables: one past the highest the store names */
    size_t nv = 0;
    if (svcd_nvc_names(st, count_var, &nv, err, errlen) < 0) {
        svcd_store_close(st);
        return -1;
    }
    rows r = {nv, (double *)calloc(nv ? nv : 1, sizeof(double)), 0, NULL, 0, 0, 0, 0};
    svcd_nvc_sink k = {rows_time, rows_value, rows_event, &r};
    /* what a writer has not saved yet too (on this host: the run going on,
     * or killed) */
    unsigned rflags = 0;
    int rc = r.cur ? svcd_nvc_xreplay_live(st, NULL, 0, &k, NULL, &rflags, err, errlen) : -1;
    if (live) *live = (rflags & SVCD_NVC_R_OPEN) != 0;
    rows_flush(&r);
    /* (the store stays open: text is in its schema) */
    if (rc < 0 || r.oom) {
        svcd_store_close(st);
        free(r.cur);
        free(r.buf);
        return rc < 0 ? -1 : raw_fail(err, errlen, "out of memory");
    }
    /* the header with the number of points */
    char count[32];
    snprintf(count, sizeof count, "%llu", r.points);
    const char *mark = (const char *)memmem(text, tlen, SVCD_SPICE_POINTS, strlen(SVCD_SPICE_POINTS));
    const size_t mlen = strlen(SVCD_SPICE_POINTS), clen = strlen(count);
    const size_t before = mark ? (size_t)(mark - text) : tlen;
    /* the field: the marker and the spaces after it, the count left in it
     * (as a writer that kept room for the count and wrote it there) */
    size_t field = mlen;
    while (mark && before + field < tlen && text[before + field] == ' ') ++field;
    const size_t after = mark ? tlen - before - field : 0;
    /* (a marker with no spaces after it: the count alone) */
    const size_t width = field == mlen || clen > field ? clen : field;
    const size_t total = before + (mark ? width : 0) + after + r.len;
    char *b = (char *)malloc(total ? total : 1);
    if (!b) {
        svcd_store_close(st);
        free(r.cur);
        free(r.buf);
        return raw_fail(err, errlen, "out of memory");
    }
    memcpy(b, text, before);
    size_t at = before;
    if (mark) {
        memcpy(b + at, count, clen);
        memset(b + at + clen, ' ', width - clen);
        at += width;
        memcpy(b + at, text + before + field, after);
        at += after;
    }
    if (r.len) memcpy(b + at, r.buf, r.len);
    svcd_store_close(st);
    free(r.cur);
    free(r.buf);
    *out = b;
    *outlen = total;
    return 0;
}

int svcd_spice_raw(const char *dir, FILE *f, char *err, size_t errlen)
{
    char *b;
    size_t n;
    if (svcd_spice_raw_mem(dir, &b, &n, NULL, err, errlen) < 0) return -1;
    int r = fwrite(b, 1, n, f) == n ? 0 : raw_fail(err, errlen, "write: %s", strerror(errno));
    free(b);
    return r;
}

