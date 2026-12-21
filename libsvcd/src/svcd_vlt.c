/* SPDX-License-Identifier: GPL-3.0-or-later
 * SPDX-FileCopyrightText: 2026 D. Kevin Cameron
 *
 * Verilator dialect: schema parsing, exact VCD export, keyframe check.
 *
 * The export re-implements the output side of Verilator's
 * include/verilated_vcd_c.cpp (Verilator 5.05x): VerilatedVcd::printStr,
 * bufferCheck/bufferFlush/bufferResize, emitTimeChange (which rewinds a
 * timestamp nothing was written after, but only while it is still in the
 * buffer), getTraceBuffer/commitTraceBuffer for parallel tracing (buffer
 * sizes start at 4*maxSignalBytes rounded to a page and double, and are
 * reused through a free list), openNextImp's _catNNNN names, and the
 * VerilatedVcdBuffer::emit* line formats.  If those change in Verilator,
 * this has to follow; the svcd tests compare against a stock run.
 */
#include "svcd_vlt.h"
#include "svcd_internal.h"

#include <ctype.h>
#include <errno.h>
#include <fcntl.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <unistd.h>

typedef struct svcd_vlt_schema {
    const char *filename;
    size_t filename_len;
    const char *flushed;
    size_t flushed_len;
    const char *pending;
    size_t pending_len;
    svcd_vlt_state st;
    const uint8_t *suf;
    size_t suf_len;
    const uint32_t *bits;
    size_t nbits;
} svcd_vlt_schema;

static int svcd_vlt_parse(svcd_store *s, svcd_vlt_schema *o, char *err, size_t errlen)
{
    memset(o, 0, sizeof *o);
    if (strcmp(svcd_store_dialect(s), SVCD_VLT_DIALECT)) {
        svcd_seterr(err, errlen, "svcd: dialect '%s', not '%s'", svcd_store_dialect(s),
                    SVCD_VLT_DIALECT);
        return -1;
    }
    size_t n;
    const char *p = (const char *)svcd_store_schema(s, &n);
    size_t off = 0;
    int have_state = 0;
    while (off + 16 <= n) {
        uint32_t type;
        uint64_t len;
        memcpy(&type, p + off, 4);
        memcpy(&len, p + off + 8, 8);
        off += 16;
        if (len > n - off) break;
        const char *v = p + off;
        switch (type) {
        case SVCD_VLT_S_FILENAME: o->filename = v; o->filename_len = len; break;
        case SVCD_VLT_S_FLUSHED: o->flushed = v; o->flushed_len = len; break;
        case SVCD_VLT_S_PENDING: o->pending = v; o->pending_len = len; break;
        case SVCD_VLT_S_STATE:
            if (len >= sizeof o->st) {
                memcpy(&o->st, v, sizeof o->st);
                have_state = 1;
            }
            break;
        case SVCD_VLT_S_SUFFIXES: o->suf = (const uint8_t *)v; o->suf_len = len; break;
        case SVCD_VLT_S_BITS: o->bits = (const uint32_t *)v; o->nbits = len / 4; break;
        default: break;
        }
        off += len;
    }
    if (!have_state || !o->filename || !o->suf || !o->bits) {
        svcd_seterr(err, errlen, "svcd: verilator schema incomplete");
        return -1;
    }
    return 0;
}

/* Bytes of value after a tag; -1 if malformed. */
static long svcd_vlt_vsize(const svcd_vlt_schema *sc, uint32_t kind, uint32_t code)
{
    switch (kind) {
    case SVCD_VLT_K_BIT:
    case SVCD_VLT_K_C: return 1;
    case SVCD_VLT_K_S: return 2;
    case SVCD_VLT_K_I: return 4;
    case SVCD_VLT_K_Q:
    case SVCD_VLT_K_D: return 8;
    case SVCD_VLT_K_EV: return 0;
    case SVCD_VLT_K_W:
        if (code >= sc->nbits || !sc->bits[code]) return -1;
        return 4L * ((sc->bits[code] + 31) / 32);
    default: return -1;
    }
}

static long svcd_vlt_msize(uint32_t id)
{
    switch (id) {
    case SVCD_VLT_M_TIME_CHG:
    case SVCD_VLT_M_TIME_FULL: return 8;
    case SVCD_VLT_M_OPENNEXT: return 4;
    case SVCD_VLT_M_GET:
    case SVCD_VLT_M_COMMIT:
    case SVCD_VLT_M_FLUSH:
    case SVCD_VLT_M_CLOSE:
    case SVCD_VLT_M_GAP: return 0;
    default: return -1;
    }
}

/*----------------------------------------------------------------------
 * The stock output emulator
 */
typedef struct svcd_vemu {
    const svcd_vlt_schema *sc;
    size_t maxSig;
    char *buf;
    size_t chunk;
    size_t pos;
    long long tb, te; /* m_wrTimeBeginp / m_wrTimeEndp as offsets, -1 = null */
    uint64_t wrote;
    int fd;
    int isOpen;
    char *fname;
    /* parallel */
    size_t *fl, nfl, capfl; /* m_freeBuffers sizes (a stack) */
    size_t *q, qh, qn, qcap; /* sizes of buffers taken by GET, in order */
    char *cb;
    size_t cbcap, cbpos, cbsize;
    int incb;
    char *line;
    int failed;
    char *err;
    size_t errlen;
} svcd_vemu;

static void svcd_vemu_fail(svcd_vemu *e, const char *what)
{
    if (!e->failed) svcd_seterr(e->err, e->errlen, "svcd export: %s", what);
    e->failed = 1;
}

static void svcd_vemu_flush(svcd_vemu *e)
{
    if (!e->isOpen) return;
    if (e->pos && svcd_write_all(e->fd, e->buf, e->pos)) svcd_vemu_fail(e, strerror(errno));
    e->wrote += e->pos;
    e->pos = 0;
    e->tb = e->te = -1;
}

static void svcd_vemu_resize(svcd_vemu *e, size_t minsize)
{
    if (minsize <= e->chunk) return;
    e->chunk = ((minsize * 2) + 1023) / 1024 * 1024;
    char *nb = (char *)realloc(e->buf, e->chunk * 8 + 64);
    if (!nb) {
        svcd_vemu_fail(e, "out of memory");
        return;
    }
    e->buf = nb;
}

static void svcd_vemu_putc(svcd_vemu *e, char c)
{
    e->buf[e->pos++] = c;
    if (e->pos > e->chunk * 6) svcd_vemu_flush(e);
}

static void svcd_vemu_print(svcd_vemu *e, const char *s)
{
    while (*s) svcd_vemu_putc(e, *s++);
}

static int svcd_vemu_openfile(svcd_vemu *e)
{
    e->fd = open(e->fname, O_CREAT | O_WRONLY | O_TRUNC | O_CLOEXEC, 0666);
    if (e->fd < 0) {
        char m[512];
        snprintf(m, sizeof m, "cannot create %s: %s", e->fname, strerror(errno));
        svcd_vemu_fail(e, m);
        e->isOpen = 0;
        return -1;
    }
    e->isOpen = 1;
    return 0;
}

static void svcd_vemu_closeprev(svcd_vemu *e)
{
    if (!e->isOpen) return;
    svcd_vemu_flush(e);
    e->isOpen = 0;
    close(e->fd);
    e->fd = -1;
}

/* VerilatedVcd::openNextImp's renaming. */
static void svcd_vemu_nextname(svcd_vemu *e)
{
    size_t n = strlen(e->fname);
    char *name = e->fname;
    char *dot = strrchr(name, '.');
    size_t pos = dot ? (size_t)(dot - name) : n;
    if (dot && pos > 8 && !strncmp("_cat", name + pos - 8, 4) && isdigit((unsigned char)name[pos - 4])
        && isdigit((unsigned char)name[pos - 3]) && isdigit((unsigned char)name[pos - 2])
        && isdigit((unsigned char)name[pos - 1])) {
        for (size_t d = pos - 1; d >= pos - 4; --d) {
            if (++name[d] <= '9') break;
            name[d] = '0';
        }
    } else {
        char *nn = (char *)malloc(n + 9);
        memcpy(nn, name, pos);
        memcpy(nn + pos, "_cat0000", 8);
        memcpy(nn + pos + 8, name + pos, n - pos + 1);
        free(e->fname);
        e->fname = nn;
    }
}

/* Format one value line into e->line; returns its length. */
static size_t svcd_vemu_format(svcd_vemu *e, uint32_t kind, uint32_t code, const unsigned char *v)
{
    char *w = e->line;
    const svcd_vlt_schema *sc = e->sc;
    switch (kind) {
    case SVCD_VLT_K_BIT: *w++ = (char)('0' | v[0]); break;
    case SVCD_VLT_K_EV: *w++ = '1'; break;
    case SVCD_VLT_K_D: {
        double d;
        memcpy(&d, v, 8);
        snprintf(w, e->maxSig, "r%.16g", d);
        w += strlen(w);
        break;
    }
    default: {
        if (code >= sc->nbits || !sc->bits[code]) {
            svcd_vemu_fail(e, "value for an undeclared code");
            return 0;
        }
        uint32_t bits = sc->bits[code];
        *w++ = 'b';
        if (kind == SVCD_VLT_K_W) {
            for (int b = (int)bits - 1; b >= 0; --b) {
                uint32_t word;
                memcpy(&word, v + 4 * (b / 32), 4);
                *w++ = (char)('0' | ((word >> (b % 32)) & 1));
            }
        } else {
            uint64_t x = 0;
            memcpy(&x, v, kind == SVCD_VLT_K_C ? 1 : kind == SVCD_VLT_K_S ? 2 : kind == SVCD_VLT_K_I ? 4 : 8);
            for (int b = (int)bits - 1; b >= 0; --b) *w++ = (char)('0' | ((x >> b) & 1));
        }
        break;
    }
    }
    if ((size_t)code * 8 + 8 > sc->suf_len) {
        svcd_vemu_fail(e, "code outside the suffix table");
        return 0;
    }
    const uint8_t *suf = sc->suf + (size_t)code * 8;
    memcpy(w, suf, suf[7]);
    w += suf[7];
    return (size_t)(w - e->line);
}

static void svcd_vemu_cb_begin(svcd_vemu *e)
{
    if (e->incb) return;
    if (!e->qn) {
        svcd_vemu_fail(e, "parallel records without a GET");
        return;
    }
    e->cbsize = e->q[e->qh];
    e->qh = (e->qh + 1) % e->qcap;
    --e->qn;
    e->cbpos = 0;
    e->incb = 1;
}

static void svcd_vemu_line(svcd_vemu *e, const char *l, size_t n)
{
    if (e->incb || e->qn) {
        svcd_vemu_cb_begin(e);
        if (e->cbpos + n + 64 > e->cbcap) {
            e->cbcap = (e->cbpos + n + 64) * 2;
            e->cb = (char *)realloc(e->cb, e->cbcap);
        }
        memcpy(e->cb + e->cbpos, l, n);
        e->cbpos += n;
        if (e->cbpos >= e->cbsize - 2 * e->maxSig) e->cbsize *= 2;
        return;
    }
    memcpy(e->buf + e->pos, l, n);
    e->pos += n;
    if (e->pos > e->chunk * 6) svcd_vemu_flush(e);
}

static void svcd_vemu_get(svcd_vemu *e)
{
    if (!e->nfl) {
        size_t sz = (4 * e->maxSig + 4095) / 4096 * 4096;
        if (e->nfl == e->capfl) {
            e->capfl = e->capfl ? e->capfl * 2 : 16;
            e->fl = (size_t *)realloc(e->fl, e->capfl * sizeof *e->fl);
        }
        e->fl[e->nfl++] = sz;
    }
    size_t sz = e->fl[--e->nfl];
    if (e->qn == e->qcap) {
        size_t ncap = e->qcap ? e->qcap * 2 : 16;
        size_t *nq = (size_t *)malloc(ncap * sizeof *nq);
        for (size_t i = 0; i < e->qn; ++i) nq[i] = e->q[(e->qh + i) % e->qcap];
        free(e->q);
        e->q = nq;
        e->qh = 0;
        e->qcap = ncap;
    }
    e->q[(e->qh + e->qn) % e->qcap] = sz;
    ++e->qn;
}

static void svcd_vemu_commit(svcd_vemu *e)
{
    svcd_vemu_cb_begin(e);
    if (e->failed) return;
    svcd_vemu_resize(e, e->cbsize);
    memcpy(e->buf + e->pos, e->cb, e->cbpos);
    e->pos += e->cbpos;
    if (e->pos > e->chunk * 6) svcd_vemu_flush(e);
    if (e->nfl == e->capfl) {
        e->capfl = e->capfl ? e->capfl * 2 : 16;
        e->fl = (size_t *)realloc(e->fl, e->capfl * sizeof *e->fl);
    }
    e->fl[e->nfl++] = e->cbsize;
    e->incb = 0;
}

static void svcd_vemu_time(svcd_vemu *e, uint64_t t)
{
    if (e->tb >= 0 && e->te == (long long)e->pos) e->pos = (size_t)e->tb;
    e->tb = (long long)e->pos;
    char s[32];
    snprintf(s, sizeof s, "#%llu\n", (unsigned long long)t);
    svcd_vemu_print(e, s);
    e->te = (long long)e->pos;
}

static void svcd_vemu_records(svcd_vemu *e, const unsigned char *p, size_t n)
{
    size_t off = 0;
    while (off < n && !e->failed) {
        if (n - off < 4) {
            svcd_vemu_fail(e, "truncated record");
            return;
        }
        uint32_t tag;
        memcpy(&tag, p + off, 4);
        off += 4;
        uint32_t kind = tag >> 28, code = tag & SVCD_VLT_CODE_MAX;
        long sz = kind == SVCD_VLT_K_MARK ? svcd_vlt_msize(code) : svcd_vlt_vsize(e->sc, kind, code);
        if (sz < 0 || (size_t)sz > n - off) {
            svcd_vemu_fail(e, "malformed record");
            return;
        }
        const unsigned char *v = p + off;
        off += (size_t)sz;
        if (kind != SVCD_VLT_K_MARK) {
            size_t l = svcd_vemu_format(e, kind, code, v);
            if (!e->failed) svcd_vemu_line(e, e->line, l);
            continue;
        }
        switch (code) {
        case SVCD_VLT_M_TIME_CHG:
        case SVCD_VLT_M_TIME_FULL: {
            uint64_t t;
            memcpy(&t, v, 8);
            svcd_vemu_time(e, t);
            break;
        }
        case SVCD_VLT_M_GET: svcd_vemu_get(e); break;
        case SVCD_VLT_M_COMMIT: svcd_vemu_commit(e); break;
        case SVCD_VLT_M_FLUSH: svcd_vemu_flush(e); break;
        case SVCD_VLT_M_OPENNEXT: {
            uint32_t inc;
            memcpy(&inc, v, 4);
            svcd_vemu_closeprev(e);
            if (inc) svcd_vemu_nextname(e);
            if (svcd_vemu_openfile(e) == 0) e->wrote = 0;
            break;
        }
        case SVCD_VLT_M_CLOSE: svcd_vemu_closeprev(e); break;
        default: break;
        }
    }
}

int svcd_vlt_export_vcd(svcd_store *s, const char *out, char *err, size_t errlen)
{
    svcd_vlt_schema sc;
    if (svcd_vlt_parse(s, &sc, err, errlen)) return -1;
    svcd_vemu e;
    memset(&e, 0, sizeof e);
    e.sc = &sc;
    e.err = err;
    e.errlen = errlen;
    e.fd = -1;
    e.tb = e.te = -1;
    e.maxSig = (size_t)sc.st.max_signal_bytes;
    e.chunk = (size_t)sc.st.chunk;
    e.wrote = sc.st.wrote;
    if (out) {
        e.fname = strdup(out);
    } else {
        e.fname = (char *)malloc(sc.filename_len + 1);
        memcpy(e.fname, sc.filename, sc.filename_len);
        e.fname[sc.filename_len] = 0;
    }
    e.buf = (char *)malloc(e.chunk * 8 + 64);
    e.line = (char *)malloc(e.maxSig + 64);
    int rc = -1;
    if (!e.buf || !e.line || sc.pending_len > e.chunk * 8) {
        svcd_seterr(err, errlen, "svcd export: bad buffer state in schema");
        goto out;
    }
    if (svcd_vemu_openfile(&e)) goto out;
    if (sc.flushed_len && svcd_write_all(e.fd, sc.flushed, sc.flushed_len)) {
        svcd_vemu_fail(&e, strerror(errno));
        goto out;
    }
    memcpy(e.buf, sc.pending, sc.pending_len);
    e.pos = sc.pending_len;

    for (size_t i = 0; i < svcd_store_nsegs(s) && !e.failed; ++i) {
        void *log;
        size_t len;
        if (svcd_store_load(s, i, &log, &len, NULL, NULL, err, errlen)) {
            e.failed = 1;
            break;
        }
        svcd_vemu_records(&e, (const unsigned char *)log, len);
        free(log);
    }
    {
        /* The segments stop at the first number that has no file: with
         * files after it the export is not the whole run */
        uint64_t missing;
        if (!e.failed && svcd_store_gap(s, &missing)) {
            svcd_seterr(err, errlen, "svcd export: segment %llu missing",
                        (unsigned long long)missing);
            e.failed = 1;
        }
    }
    rc = e.failed ? -1 : 0;
out:
    if (e.fd >= 0) close(e.fd);
    free(e.buf);
    free(e.line);
    free(e.cb);
    free(e.fl);
    free(e.q);
    free(e.fname);
    return rc;
}

/*----------------------------------------------------------------------
 * Keyframe check: replaying segment k's log over the keyframe of segment
 * k-1 (the oldval store at its end) must give segment k's keyframe, for
 * every code that has been recorded at least once.
 */
int svcd_vlt_verify(svcd_store *s, char *err, size_t errlen)
{
    svcd_vlt_schema sc;
    if (svcd_vlt_parse(s, &sc, err, errlen)) return -1;
    size_t nw = (size_t)sc.st.next_code;
    uint32_t *st = (uint32_t *)calloc(nw + 2, 4);
    unsigned char *seen = (unsigned char *)calloc(nw + 2, 1);
    int rc = 0;
    for (size_t i = 0; i < svcd_store_nsegs(s) && !rc; ++i) {
        void *log, *kf;
        size_t len, kflen;
        if (svcd_store_load(s, i, &log, &len, &kf, &kflen, err, errlen)) {
            rc = -1;
            break;
        }
        const unsigned char *p = (const unsigned char *)log;
        size_t off = 0;
        while (off < len) {
            uint32_t tag;
            memcpy(&tag, p + off, 4);
            off += 4;
            uint32_t kind = tag >> 28, code = tag & SVCD_VLT_CODE_MAX;
            long sz = kind == SVCD_VLT_K_MARK ? svcd_vlt_msize(code) : svcd_vlt_vsize(&sc, kind, code);
            if (sz < 0 || (size_t)sz > len - off) {
                svcd_seterr(err, errlen, "svcd verify: segment %zu: malformed record at %zu", i, off - 4);
                rc = -1;
                break;
            }
            if (kind == SVCD_VLT_K_MARK && code == SVCD_VLT_M_GAP) memset(seen, 0, nw);
            if (kind != SVCD_VLT_K_MARK && kind != SVCD_VLT_K_EV) {
                size_t words = kind == SVCD_VLT_K_Q || kind == SVCD_VLT_K_D ? 2
                               : kind == SVCD_VLT_K_W ? (size_t)sz / 4 : 1;
                if (code + words > nw) {
                    svcd_seterr(err, errlen, "svcd verify: code %u beyond %zu", code, nw);
                    rc = -1;
                    break;
                }
                if (words == 1) {
                    uint32_t x = 0;
                    memcpy(&x, p + off, (size_t)sz);
                    st[code] = x;
                } else {
                    memcpy(&st[code], p + off, (size_t)sz);
                }
                memset(seen + code, 1, words);
            }
            off += (size_t)sz;
        }
        if (!rc && kf) {
            if (kflen != nw * 4) {
                svcd_seterr(err, errlen, "svcd verify: segment %zu keyframe is %zu bytes, want %zu", i, kflen, nw * 4);
                rc = -1;
            }
            const uint32_t *k = (const uint32_t *)kf;
            for (size_t c = 0; c < nw && !rc; ++c) {
                if (seen[c] && st[c] != k[c]) {
                    svcd_seterr(err, errlen,
                                "svcd verify: segment %zu: code %zu replays to %08x, keyframe has %08x",
                                i, c, st[c], k[c]);
                    rc = -1;
                }
            }
            /* Codes not recorded yet take the keyframe's value. */
            if (!rc)
                for (size_t c = 0; c < nw; ++c) st[c] = k[c];
        }
        free(log);
        free(kf);
    }
    free(st);
    free(seen);
    return rc;
}

int svcd_vlt_count(svcd_store *s, svcd_vlt_counts *c, char *err, size_t errlen)
{
    svcd_vlt_schema sc;
    memset(c, 0, sizeof *c);
    if (svcd_vlt_parse(s, &sc, err, errlen)) return -1;
    for (size_t i = 0; i < svcd_store_nsegs(s); ++i) {
        void *log;
        size_t len;
        if (svcd_store_load(s, i, &log, &len, NULL, NULL, err, errlen)) return -1;
        const unsigned char *p = (const unsigned char *)log;
        size_t off = 0;
        while (off + 4 <= len) {
            uint32_t tag;
            memcpy(&tag, p + off, 4);
            off += 4;
            uint32_t kind = tag >> 28, code = tag & SVCD_VLT_CODE_MAX;
            long sz = kind == SVCD_VLT_K_MARK ? svcd_vlt_msize(code) : svcd_vlt_vsize(&sc, kind, code);
            if (sz < 0) break;
            if (kind != SVCD_VLT_K_MARK) ++c->values;
            else if (code == SVCD_VLT_M_TIME_CHG || code == SVCD_VLT_M_TIME_FULL) ++c->dumps;
            else {
                ++c->markers;
                if (code == SVCD_VLT_M_GET) ++c->parallel_buffers;
            }
            off += (size_t)sz;
        }
        c->bytes += len;
        free(log);
    }
    return 0;
}

/*----------------------------------------------------------------------
 * Replay for readers: the records as VCD value tokens, trace code as the
 * handle.  Verilator's records are what it would have printed (changes,
 * and everything at a full dump), so a segment replays on its own: no
 * keyframe, no state carried from the segment before.
 */
int svcd_vlt_header(svcd_store *s, char **text, size_t *len, uint32_t *next_code, char *err,
                    size_t errlen)
{
    svcd_vlt_schema sc;
    *text = NULL;
    *len = 0;
    *next_code = 0;
    if (svcd_vlt_parse(s, &sc, err, errlen)) return -1;
    if (sc.st.next_code > (uint64_t)SVCD_VLT_CODE_MAX + 1) {
        svcd_seterr(err, errlen, "svcd: verilator schema: %llu codes, more than a tag holds",
                    (unsigned long long)sc.st.next_code);
        return -1;
    }
    const size_t n = sc.flushed_len + sc.pending_len;
    char *t = (char *)malloc(n + 1);
    if (!t) {
        svcd_seterr(err, errlen, "svcd: out of memory");
        return -1;
    }
    if (sc.flushed_len) memcpy(t, sc.flushed, sc.flushed_len);
    if (sc.pending_len) memcpy(t + sc.flushed_len, sc.pending, sc.pending_len);
    t[n] = 0;
    *text = t;
    *len = n;
    *next_code = (uint32_t)sc.st.next_code;
    return 0;
}

typedef struct vlt_play {
    const svcd_vlt_schema *sc;
    const uint8_t *want;
    size_t nwant;
    svcd_vlt_time_fn time;
    svcd_vlt_value_fn value;
    void *user;
    int started;      /* a dump has been passed */
    uint64_t last;    /* its time */
    int pending;      /* a dump whose time is not passed yet */
    uint64_t pending_t;
    char *tok;
    size_t tokcap;
} vlt_play;

/* The token of one value record; its length, or -1 if malformed */
static long vlt_token(vlt_play *p, uint32_t kind, uint32_t code, const unsigned char *v)
{
    const svcd_vlt_schema *sc = p->sc;
    char *w = p->tok;
    switch (kind) {
    case SVCD_VLT_K_BIT: *w++ = (char)('0' | (v[0] & 1)); break;
    case SVCD_VLT_K_EV: *w++ = '1'; break;
    case SVCD_VLT_K_D: {
        double d;
        memcpy(&d, v, 8);
        /* (as VerilatedVcdBuffer::emitDouble) */
        w += snprintf(w, p->tokcap, "r%.16g", d);
        break;
    }
    default: {
        if (code >= sc->nbits || !sc->bits[code]) return -1;
        const uint32_t bits = sc->bits[code];
        if ((size_t)bits + 2 > p->tokcap) {
            size_t cap = (size_t)bits + 64;
            char *nt = (char *)realloc(p->tok, cap);
            if (!nt) return -1;
            p->tok = nt;
            p->tokcap = cap;
            w = nt;
        }
        *w++ = 'b';
        if (kind == SVCD_VLT_K_W) {
            for (int b = (int)bits - 1; b >= 0; --b) {
                uint32_t word;
                memcpy(&word, v + 4 * (b / 32), 4);
                *w++ = (char)('0' | ((word >> (b % 32)) & 1));
            }
        } else {
            const size_t bytes = kind == SVCD_VLT_K_C   ? 1
                                 : kind == SVCD_VLT_K_S ? 2
                                 : kind == SVCD_VLT_K_I ? 4
                                                        : 8;
            if (bits > 8 * bytes) return -1;
            uint64_t x = 0;
            memcpy(&x, v, bytes);
            for (int b = (int)bits - 1; b >= 0; --b) *w++ = (char)('0' | ((x >> b) & 1));
        }
        break;
    }
    }
    return (long)(w - p->tok);
}

static void vlt_pass_time(vlt_play *p)
{
    if (!p->pending) return;
    if (p->time) p->time(p->user, p->pending_t);
    p->last = p->pending_t;
    p->started = 1;
    p->pending = 0;
}

static int vlt_play_log(vlt_play *p, const unsigned char *log, size_t n, size_t seg, char *err,
                        size_t errlen)
{
    size_t off = 0;
    while (off < n) {
        const size_t at = off;
        if (n - off < 4) {
            svcd_seterr(err, errlen, "replay: segment %zu: truncated record at %zu", seg, at);
            return -1;
        }
        uint32_t tag;
        memcpy(&tag, log + off, 4);
        off += 4;
        const uint32_t kind = tag >> 28, code = tag & SVCD_VLT_CODE_MAX;
        const long sz = kind == SVCD_VLT_K_MARK ? svcd_vlt_msize(code) : svcd_vlt_vsize(p->sc, kind, code);
        if (sz < 0 || (size_t)sz > n - off) {
            svcd_seterr(err, errlen, "replay: segment %zu: malformed record at %zu", seg, at);
            return -1;
        }
        const unsigned char *v = log + off;
        off += (size_t)sz;
        if (kind == SVCD_VLT_K_MARK) {
            switch (code) {
            case SVCD_VLT_M_TIME_CHG:
            case SVCD_VLT_M_TIME_FULL: {
                /* A timestamp nothing was written after is rewound by the
                 * next (emitTimeChange), so its time is passed only once
                 * a value follows (or the buffer is written out first) */
                uint64_t t;
                memcpy(&t, v, 8);
                p->pending = !p->started || t > p->last;
                p->pending_t = t;
                break;
            }
            case SVCD_VLT_M_FLUSH:
            case SVCD_VLT_M_OPENNEXT:
            case SVCD_VLT_M_CLOSE: vlt_pass_time(p); break;
            default: break;
            }
            continue;
        }
        vlt_pass_time(p);
        if (!p->value || (p->want && (code >= p->nwant || !p->want[code]))) continue;
        if (!p->started && seg == 0) {
            svcd_seterr(err, errlen, "replay: segment 0: a value before the first dump (at %zu)", at);
            return -1;
        }
        const long len = vlt_token(p, kind, code, v);
        if (len < 0) {
            svcd_seterr(err, errlen, "replay: segment %zu: bad value for code %u at %zu", seg, code, at);
            return -1;
        }
        p->value(p->user, code, p->tok, (size_t)len);
    }
    return 0;
}

static int vlt_play_init(vlt_play *p, svcd_store *s, svcd_vlt_schema *sc, const uint8_t *want,
                         size_t nwant, svcd_vlt_time_fn time, svcd_vlt_value_fn value, void *user,
                         char *err, size_t errlen)
{
    memset(p, 0, sizeof *p);
    if (svcd_vlt_parse(s, sc, err, errlen)) return -1;
    p->sc = sc;
    p->want = want;
    p->nwant = want ? nwant : 0;
    p->time = time;
    p->value = value;
    p->user = user;
    p->tokcap = (size_t)sc->st.max_signal_bytes + 64;
    p->tok = (char *)malloc(p->tokcap);
    if (!p->tok) {
        svcd_seterr(err, errlen, "svcd: out of memory");
        return -1;
    }
    return 0;
}

int svcd_vlt_replay_segments(svcd_store *s, size_t first, size_t count, const uint8_t *want,
                             size_t nwant, svcd_vlt_time_fn time, svcd_vlt_value_fn value,
                             void *user, char *err, size_t errlen)
{
    svcd_vlt_schema sc;
    vlt_play p;
    if (vlt_play_init(&p, s, &sc, want, nwant, time, value, user, err, errlen)) return -1;
    const size_t nsegs = svcd_store_nsegs(s);
    int rc = 0;
    if (first > nsegs || count > nsegs - first) {
        svcd_seterr(err, errlen, "replay: no such segment");
        rc = -1;
    }
    for (size_t i = first; !rc && i < first + count; ++i) {
        const void *log;
        size_t len;
        svcd_view *v;
        if (svcd_store_map(s, i, &log, &len, NULL, NULL, &v, err, errlen)) {
            rc = -1;
            break;
        }
        rc = vlt_play_log(&p, (const unsigned char *)log, len, i, err, errlen);
        svcd_view_release(v);
    }
    free(p.tok);
    return rc;
}

int svcd_vlt_replay_tail(svcd_store *s, size_t seg, size_t len, const uint8_t *want,
                         size_t nwant, svcd_vlt_time_fn time, svcd_vlt_value_fn value,
                         void *user, char *err, size_t errlen)
{
    svcd_vlt_schema sc;
    vlt_play p;
    if (vlt_play_init(&p, s, &sc, want, nwant, time, value, user, err, errlen)) return -1;
    const void *log = NULL;
    size_t have = 0;
    svcd_view *v = NULL;
    int rc = 0;
    if (seg > svcd_store_nsegs(s)) {
        svcd_seterr(err, errlen, "replay: no such segment");
        rc = -1;
    } else if (seg < svcd_store_nsegs(s)) {
        /* saved meanwhile */
        if (svcd_store_map(s, seg, &log, &have, NULL, NULL, &v, err, errlen)) rc = -1;
    } else {
        uint64_t seq;
        const volatile uint64_t *committed;
        const volatile uint32_t *state;
        if (svcd_store_map_open(s, &seq, &log, &have, &committed, &state, &v)) {
            svcd_seterr(err, errlen, "replay: the open segment is gone");
            v = NULL;
            rc = 1;
        } else if (seq != seg || __atomic_load_n((const uint64_t *)committed, __ATOMIC_ACQUIRE) < len) {
            svcd_seterr(err, errlen, "replay: the open segment is not the one asked for");
            rc = 1;
        }
    }
    if (!rc && have < len) {
        svcd_seterr(err, errlen, "replay: the open segment is shorter than asked for");
        rc = 1;
    }
    if (!rc) rc = vlt_play_log(&p, (const unsigned char *)log, len, seg, err, errlen);
    if (v) svcd_view_release(v);
    free(p.tok);
    return rc;
}
