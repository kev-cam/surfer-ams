/* SPDX-License-Identifier: GPL-3.0-or-later
 * SPDX-FileCopyrightText: 2026 D. Kevin Cameron
 *
 * The store layer of format 2, with the plain writer and reader (dialect
 * "test": this layer only moves bytes): the store unit, a segment's time
 * base from the writer to the segment head, the cache file and the reader,
 * and the bytes on disk at their documented offsets.
 *
 *   store2 write DIR   write a store of six segments and check every call
 *   store2 read DIR    read it back (run under each cache setting: mapped
 *                      from the writer's cache files, decompressed into a
 *                      new cache, read into memory); prints which
 *   store2 live DIR    a writer and a reader in one process: the base of
 *                      the open segment, read from the writer's header
 *   store2 gap DIR     a segment saved before an earlier one (savers
 *                      finish out of order): the store's segments stop at
 *                      the first number that is missing, so index i is
 *                      segment i, until the missing one is saved
 *   store2 unsaved DIR one look at what a writer has not saved yet
 *                      (svcd_store_unsaved): the open segment; a segment
 *                      that is sealed and whose saver is held, with the
 *                      open one behind it; one saved ahead of it; and
 *                      that a saved segment whose file is gone is not
 *                      read from the cache
 *   store2 open DIR    (no checks) the open segment of a store some other
 *                      process is writing: "open SEQ committed N base
 *                      COUNT_HI:COUNT_LO EXP", or "... base none"; exit 3
 *                      if there is none
 *
 * Last line "store2 MODE: N passed, M failed"; exit 1 if M > 0.
 */
#include "svcd.h"

#include <fcntl.h>
#include <inttypes.h>
#include <pthread.h>
#include <stdarg.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <unistd.h>

static int npass, nfail;

static void check(int ok, const char *fmt, ...)
#ifdef __GNUC__
    __attribute__((format(printf, 2, 3)))
#endif
    ;
static void check(int ok, const char *fmt, ...)
{
    va_list ap;
    va_start(ap, fmt);
    if (ok) {
        ++npass;
    } else {
        ++nfail;
        printf("FAIL: ");
        vprintf(fmt, ap);
        printf("\n");
    }
    va_end(ap);
}

/* The six segments `write` makes: base (exp SVCD_EXP_NONE: none) and times */
typedef struct {
    uint64_t lo, hi;
    int32_t exp;
    uint64_t t_first, t_last;
} seg_want;
#define NONE SVCD_EXP_NONE
static const seg_want want[6] = {
    /* 4.000001 ms in as: 400000.1 units of 10 ns */
    {UINT64_C(4000001000000000), 0, -18, 400000, 400007},
    {0, 0, NONE, 400007, 400010},
    {7, 0, 0, 700000000, 700000000},
    {123456789, 0, -15, 12, 13},
    {0, 0, NONE, 13, 14},
    /* 10^21 + 3 zs: above 2^64 */
    {UINT64_C(3875820019684212739), 54, -21, 100000000, 100000001},
};

static uint32_t rd32(const unsigned char *p)
{
    uint32_t v;
    memcpy(&v, p, 4);
    return v;
}
static uint64_t rd64(const unsigned char *p)
{
    uint64_t v;
    memcpy(&v, p, 8);
    return v;
}

static ssize_t slurp(const char *dir, const char *name, unsigned char *buf, size_t n)
{
    int dfd = open(dir, O_RDONLY | O_DIRECTORY);
    if (dfd < 0) return -1;
    int fd = openat(dfd, name, O_RDONLY);
    close(dfd);
    if (fd < 0) return -1;
    ssize_t r = read(fd, buf, n);
    close(fd);
    return r;
}

/* Fill the open log with `text`, seal it */
static char *put(svcd_writer *w, const char *text)
{
    char *p = svcd_writer_log_begin(w);
    memcpy(p, text, strlen(text));
    return p + strlen(text);
}

static int do_write(const char *dir)
{
    char err[512] = "";
    svcd_time b, bad;
    svcd_writer *w = svcd_writer_open(dir, NULL, err, sizeof err);
    if (!w) {
        fprintf(stderr, "%s\n", err);
        return 2;
    }
    /* The store unit: before the schema, mul >= 1, exp -21..2 */
    check(svcd_writer_set_unit(w, 0, -9) == -1, "set_unit takes a multiplier of 0");
    check(svcd_writer_set_unit(w, 1, 3) == -1, "set_unit takes 10^3 s");
    check(svcd_writer_set_unit(w, 1, -22) == -1, "set_unit takes 10^-22 s");
    check(svcd_writer_set_unit(w, 1, 2) == 0 && svcd_writer_set_unit(w, 1, -21) == 0,
          "set_unit refuses the ends of its range");
    check(svcd_writer_set_unit(w, 10, -9) == 0, "set_unit 10 ns");
    check(svcd_writer_put_schema(w, "test", "schema", 6) == 0, "put_schema");
    check(svcd_writer_set_unit(w, 1, -9) == -1, "set_unit after the schema is taken");

    /* Segment 0: what is refused, then a base in as */
    svcd_time_set(&bad, 1, 0, 1);
    check(svcd_writer_seg_time(w, &bad) == -1, "seg_time takes exp 1");
    svcd_time_set(&bad, 1, 0, -22);
    check(svcd_writer_seg_time(w, &bad) == -1, "seg_time takes exp -22");
    svcd_time_set(&bad, UINT64_C(170141183460469232), 0, 0);
    check(svcd_writer_seg_time(w, &bad) == -1, "seg_time takes a base past the range");
    svcd_time_set(&bad, 0, UINT64_C(1) << 63, -21);
    check(svcd_writer_seg_time(w, &bad) == -1, "seg_time takes 2^127 zs");
    svcd_time_set(&b, want[0].lo, want[0].hi, want[0].exp);
    check(svcd_writer_seg_time(w, &b) == 0, "seg_time of segment 0");
    check(svcd_writer_seg_time(w, &b) == -1, "a second seg_time in one segment is taken");
    {
        int exact = 1;
        check(svcd_time_to_units(&b, 10, -9, &exact) == want[0].t_first && !exact,
              "the base of segment 0 in store units is the floor");
    }
    char *p = put(w, "seg0");
    svcd_writer_commit(w, 4, want[0].t_last);
    check(svcd_writer_seal(w, p, want[0].t_first, want[0].t_last, "kf0", 3) == 0, "seal 0");

    /* Segment 1: no segment time */
    p = put(w, "seg1");
    check(svcd_writer_seal(w, p, want[1].t_first, want[1].t_last, "kf1", 3) == 0, "seal 1");

    /* Segment 2: a base, a seal of the empty log (nothing is saved, the
     * base goes with it), another base */
    svcd_time_set(&b, 5, 1, -21);
    check(svcd_writer_seg_time(w, &b) == 0, "seg_time before an empty seal");
    check(svcd_writer_seal(w, svcd_writer_log_begin(w), 1, 2, NULL, 0) == 0, "seal of an empty log");
    svcd_time_set(&b, want[2].lo, want[2].hi, want[2].exp);
    check(svcd_writer_seg_time(w, &b) == 0, "seg_time again after the empty seal");
    p = put(w, "seg2");
    check(svcd_writer_seal(w, p, want[2].t_first, want[2].t_last, "kf2", 3) == 0, "seal 2");

    /* Segments 3 and 4: written directly, with and without a base */
    svcd_time_set(&b, want[3].lo, want[3].hi, want[3].exp);
    check(svcd_writer_save_segment_at(w, 3, "seg3", 4, "kf3", 3, want[3].t_first, want[3].t_last, &b) == 0,
          "save_segment_at with a base");
    check(svcd_writer_save_segment_at(w, 4, "seg4", 4, "kf4", 3, want[4].t_first, want[4].t_last, NULL) == 0,
          "save_segment_at without one");
    {
        char path[4096];
        snprintf(path, sizeof path, "%s/000009.seg", dir);
        check(svcd_writer_save_segment_at(w, 9, "seg9", 4, "kf9", 3, 1, 2, &bad) == -1
                  && access(path, F_OK) != 0,
              "save_segment_at takes a base past the range");
    }
    svcd_writer_set_seq(w, 5);

    /* Segment 5: a base above 2^64 ticks */
    svcd_time_set(&b, want[5].lo, want[5].hi, want[5].exp);
    check(svcd_writer_seg_time(w, &b) == 0, "seg_time of segment 5");
    p = put(w, "seg5");
    check(svcd_writer_seal(w, p, want[5].t_first, want[5].t_last, "kf5", 3) == 0, "seal 5");
    check(svcd_writer_close(w, err, sizeof err) == 0, "close: %s", err);
    return 0;
}

/* Segment seq's cache file, for a store that names its cache (its writer
 * kept one): the first 112 bytes */
static int raw_head(const char *dir, uint64_t seq, unsigned char *buf)
{
    unsigned char line[4096];
    ssize_t n = slurp(dir, "cache", line, sizeof line - 1);
    if (n <= 0) return -1;
    line[n] = 0;
    char *sp = strrchr((char *)line, ' ');
    if (!sp) return -1;
    *sp = 0;
    char name[32];
    snprintf(name, sizeof name, "%06" PRIu64 ".raw", seq);
    return slurp((char *)line, name, buf, 112) == 112 ? 0 : -1;
}

static int do_read(const char *dir)
{
    char err[512] = "";
    unsigned char raw[256];
    int ncache = 0;
    svcd_store *s = svcd_store_open(dir, err, sizeof err);
    if (!s) {
        fprintf(stderr, "%s\n", err);
        return 2;
    }
    uint32_t mul = 0;
    int32_t exp = 0;
    check(svcd_store_format(s) == 2, "format %d", svcd_store_format(s));
    check(svcd_store_unit(s, &mul, &exp) == 0 && mul == 10 && exp == -9, "unit %u x 10^%d", mul, exp);
    check(svcd_store_unit(s, NULL, NULL) == 0, "store_unit with no place to put it");
    check(!strcmp(svcd_store_dialect(s), "test"), "dialect %s", svcd_store_dialect(s));
    {
        size_t len = 0;
        const void *blob = svcd_store_schema(s, &len);
        check(len == 6 && !memcmp(blob, "schema", 6), "the schema blob");
    }
    check(svcd_store_nsegs(s) == 6, "%zu segments", svcd_store_nsegs(s));
    check(sizeof(svcd_seg_info) == 88, "svcd_seg_info is %zu bytes", sizeof(svcd_seg_info));

    /* The schema's bytes */
    ssize_t n = slurp(dir, "schema", raw, sizeof raw);
    check(n == 48 + 4 + 6 && !memcmp(raw, "SVCDSCH2", 8) && rd32(raw + 8) == 2 && rd32(raw + 12) == 4
              && rd64(raw + 16) == 6 && rd32(raw + 32) == 48 && rd32(raw + 36) == 10
              && (int32_t)rd32(raw + 40) == -9 && rd32(raw + 44) == 0 && !memcmp(raw + 48, "testschema", 10),
          "the schema file's bytes (%zd)", n);

    for (size_t i = 0; i < svcd_store_nsegs(s) && i < 6; ++i) {
        const svcd_seg_info *g = svcd_store_seg(s, i);
        const seg_want *x = &want[i];
        check(g->seq == i && g->version == 2 && g->time_exp == x->exp && g->base_lo == x->lo
                  && g->base_hi == x->hi && g->t_first == x->t_first && g->t_last == x->t_last,
              "segment %zu info: version %u, base %" PRIu64 ":%" PRIu64 " exp %d, t %" PRIu64 "..%" PRIu64, i,
              g->version, g->base_hi, g->base_lo, g->time_exp, g->t_first, g->t_last);

        /* The segment head's bytes */
        char name[32];
        snprintf(name, sizeof name, "%06zu.seg", i);
        n = slurp(dir, name, raw, 64);
        check(n == 64 && !memcmp(raw, "SVCDSEG1", 8) && rd32(raw + 8) == 2 && rd64(raw + 16) == i
                  && rd64(raw + 24) == x->t_first && rd64(raw + 32) == x->t_last && rd64(raw + 40) == x->lo
                  && rd64(raw + 48) == x->hi && (int32_t)rd32(raw + 56) == x->exp && rd32(raw + 60) == 0,
              "segment %zu: the head's bytes", i);

        const void *log, *kf;
        size_t loglen, kflen;
        svcd_view *v;
        svcd_time b;
        char text[8];
        snprintf(text, sizeof text, "seg%zu", i);
        if (svcd_store_map(s, i, &log, &loglen, &kf, &kflen, &v, err, sizeof err)) {
            check(0, "map %zu: %s", i, err);
            continue;
        }
        check(loglen == 4 && !memcmp(log, text, 4) && kflen == 3 && !memcmp(kf, "kf", 2), "segment %zu: log and keyframe", i);
        svcd_time_set(&b, 99, 99, -3);
        const int r = svcd_view_base(v, &b);
        if (x->exp == NONE)
            check(r == -1, "segment %zu: view_base gives a base (%d)", i, r);
        else
            check(r == 0 && b.lo == x->lo && b.hi == x->hi && b.exp == x->exp && b.zero == 0,
                  "segment %zu: view_base rc %d, %" PRIu64 ":%" PRIu64 " exp %d", i, r, b.hi, b.lo, b.exp);
        /* Its cache file, made by the writer or just now by this reader,
         * carries the base too (none: SVCD_EXP_NONE, never zero bytes that
         * would read as seconds) */
        unsigned char rh[112];
        if (raw_head(dir, i, rh) == 0) {
            ++ncache;
            check(!memcmp(rh, "SVCDRAW1", 8) && rd32(rh + 8) == 2 && (int32_t)rd32(rh + 88) == x->exp
                      && rd32(rh + 92) == 0 && rd64(rh + 96) == x->lo && rd64(rh + 104) == x->hi,
                  "segment %zu: the cache file's head (from_reader %u): exp %d, base %" PRIu64 ":%" PRIu64, i,
                  rd32(rh + 84), (int32_t)rd32(rh + 88), rd64(rh + 104), rd64(rh + 96));
        }
        svcd_view_release(v);
    }
    printf("cache files looked at: %d\n", ncache);
    check(svcd_store_check(s, err, sizeof err) == 0, "check: %s", err);
    uint64_t st[3];
    svcd_store_map_stats(s, st);
    printf("mapped: %" PRIu64 " from the cache, %" PRIu64 " decompressed into it, %" PRIu64 " read into memory\n",
           st[0], st[1], st[2]);
    svcd_store_close(s);
    return 0;
}

static int do_live(const char *dir)
{
    char err[512] = "";
    unsigned char raw[112];
    svcd_time b, got;
    svcd_writer *w = svcd_writer_open(dir, NULL, err, sizeof err);
    if (!w) {
        fprintf(stderr, "%s\n", err);
        return 2;
    }
    if (svcd_writer_set_unit(w, 1, -9) || svcd_writer_put_schema(w, "test", "schema", 6)) return 2;
    svcd_store *s = svcd_store_open(dir, err, sizeof err);
    if (!s) {
        fprintf(stderr, "%s\n", err);
        return 2;
    }
    uint64_t seq;
    const void *log;
    size_t cap;
    const volatile uint64_t *committed;
    const volatile uint32_t *state;
    svcd_view *v;
    if (svcd_store_map_open(s, &seq, &log, &cap, &committed, &state, &v)) {
        /* SVCD_CACHE=0: no open segment to follow */
        printf("no cache: the open segment cannot be followed\n");
        svcd_store_close(s);
        svcd_writer_close(w, err, sizeof err);
        return 0;
    }
    check(seq == 0 && *state == 1 && *committed == 0, "the open segment at the start");
    check(svcd_view_base(v, &got) == -1, "no base before seg_time");
    check(raw_head(dir, 0, raw) == 0 && !memcmp(raw, "SVCDRAW1", 8) && rd32(raw + 8) == 2
              && (int32_t)rd32(raw + 88) == NONE && rd32(raw + 92) == 0 && rd64(raw + 96) == 0
              && rd64(raw + 104) == 0,
          "the cache file's head before seg_time");

    /* The base is in the header as soon as it is set: this view was mapped
     * before, and reads it now */
    svcd_time_set(&b, UINT64_C(3875820019684212739), 54, -21);
    check(svcd_writer_seg_time(w, &b) == 0, "seg_time");
    check(svcd_view_base(v, &got) == 0 && got.lo == b.lo && got.hi == b.hi && got.exp == -21 && got.zero == 0,
          "the base through a view mapped before it was set");
    check(raw_head(dir, 0, raw) == 0 && (int32_t)rd32(raw + 88) == -21 && rd32(raw + 92) == 0
              && rd64(raw + 96) == b.lo && rd64(raw + 104) == b.hi,
          "the cache file's head after seg_time");

    /* An empty seal takes the base back; a new one can be set */
    check(svcd_writer_seal(w, svcd_writer_log_begin(w), 0, 0, NULL, 0) == 0, "seal of the empty log");
    check(svcd_view_base(v, &got) == -1, "no base after the empty seal");
    svcd_time_set(&b, 1500, 0, -9);
    check(svcd_writer_seg_time(w, &b) == 0, "seg_time after the empty seal");

    char *p = svcd_writer_log_begin(w);
    memcpy(p, "live0", 5);
    svcd_writer_commit(w, 5, 1500);
    const uint64_t c = __atomic_load_n((const uint64_t *)committed, __ATOMIC_ACQUIRE);
    check(c == 5 && svcd_view_base(v, &got) == 0 && got.lo == 1500 && got.hi == 0 && got.exp == -9,
          "committed bytes, then their base");
    {
        uint64_t tseq, tc, tl;
        check(svcd_store_tail_at(s, &tseq, &tc, &tl) == 0 && tseq == 0 && tc == 5 && tl == 1500, "tail_at");
    }
    check(svcd_writer_seal(w, p + 5, 1500, 1500, "kf", 2) == 0, "seal 0");
    /* The view of what is now segment 0 keeps its base */
    check(svcd_view_base(v, &got) == 0 && got.lo == 1500 && got.exp == -9, "the sealed segment's view keeps its base");
    svcd_view_release(v);

    /* The next open segment starts without one, and may stay so */
    int found = -1;
    for (int k = 0; k < 500 && found; ++k) {
        svcd_store_rescan(s);
        found = svcd_store_map_open(s, &seq, &log, &cap, &committed, &state, &v);
        if (!found && seq != 1) {
            svcd_view_release(v);
            found = -1;
        }
        if (found) usleep(10000);
    }
    check(found == 0, "the second open segment is there");
    if (!found) {
        check(svcd_view_base(v, &got) == -1, "the second segment has no base yet");
        p = svcd_writer_log_begin(w);
        memcpy(p, "live1", 5);
        svcd_writer_commit(w, 5, 1600);
        check(*committed == 5 && svcd_view_base(v, &got) == -1, "bytes committed in a segment without a base");
        check(raw_head(dir, 1, raw) == 0 && (int32_t)rd32(raw + 88) == NONE, "its cache file says none");
        check(svcd_writer_seal(w, p + 5, 1600, 1600, "kf", 2) == 0, "seal 1");
        svcd_view_release(v);
    }
    check(svcd_writer_close(w, err, sizeof err) == 0, "close: %s", err);
    svcd_store_rescan(s);
    check(svcd_store_nsegs(s) == 2, "%zu segments after the close", svcd_store_nsegs(s));
    if (svcd_store_nsegs(s) == 2) {
        const svcd_seg_info *g0 = svcd_store_seg(s, 0), *g1 = svcd_store_seg(s, 1);
        check(g0->time_exp == -9 && g0->base_lo == 1500 && g0->base_hi == 0 && g0->version == 2,
              "segment 0 was saved with the base set after the empty seal");
        check(g1->time_exp == NONE && g1->base_lo == 0 && g1->base_hi == 0, "segment 1 was saved without one");
    }
    svcd_store_close(s);
    return 0;
}

/* The log of segment i through each of the reader's ways to it */
static int seg_is(svcd_store *s, size_t i, const char *want)
{
    char err[512] = "";
    void *log = NULL;
    const void *mlog = NULL;
    size_t len = 0, mlen = 0;
    svcd_view *v = NULL;
    const size_t n = strlen(want);
    int ok = svcd_store_load(s, i, &log, &len, NULL, NULL, err, sizeof err) == 0 && len == n
             && !memcmp(log, want, n);
    free(log);
    ok = ok && svcd_store_map(s, i, &mlog, &mlen, NULL, NULL, &v, err, sizeof err) == 0 && mlen == n
         && !memcmp(mlog, want, n);
    svcd_view_release(v);
    return ok;
}

static int do_gap(const char *dir)
{
    char err[512] = "";
    svcd_writer_opts o;
    svcd_writer_opts_default(&o);
    o.no_fork = 1; /* (a seal is saved when it returns) */
    svcd_writer *w = svcd_writer_open(dir, &o, err, sizeof err);
    if (!w) {
        fprintf(stderr, "%s\n", err);
        return 2;
    }
    if (svcd_writer_set_unit(w, 1, -9) || svcd_writer_put_schema(w, "test", "schema", 6)) return 2;
    char *p = svcd_writer_log_begin(w);
    memcpy(p, "log-0", 5);
    check(svcd_writer_seal(w, p + 5, 0, 10, "k0", 2) == 0, "seal 0");
    p = svcd_writer_log_begin(w);
    memcpy(p, "log-1", 5);
    check(svcd_writer_seal(w, p + 5, 10, 20, "k1", 2) == 0, "seal 1");

    /* A reader from before: two segments */
    svcd_store *early = svcd_store_open(dir, err, sizeof err);
    if (!early) {
        fprintf(stderr, "%s\n", err);
        return 2;
    }
    check(svcd_store_nsegs(early) == 2 && svcd_store_gap(early, NULL) == 0, "two segments, no gap");

    /* Segment 3 is saved while 2 is still being filled */
    check(svcd_writer_save_segment(w, 3, "log-3", 5, "k3", 2, 30, 40) == 0, "segment 3 saved before segment 2");
    svcd_store *s = svcd_store_open(dir, err, sizeof err);
    if (!s) {
        fprintf(stderr, "%s\n", err);
        return 2;
    }
    for (int pass = 0; pass < 2; ++pass) {
        /* a store opened with the gap, and one that lists the files again */
        svcd_store *r = pass ? early : s;
        const char *who = pass ? "rescanned" : "opened";
        uint64_t missing = 99;
        if (pass) check(svcd_store_rescan(r) == 0, "%s: no new segment", who);
        check(svcd_store_nsegs(r) == 2, "%s: %zu segments with 000003.seg there and 000002.seg not", who,
              svcd_store_nsegs(r));
        check(svcd_store_seg(r, 0) && svcd_store_seg(r, 0)->seq == 0 && svcd_store_seg(r, 1)
                  && svcd_store_seg(r, 1)->seq == 1,
              "%s: segments 0 and 1 are 0 and 1", who);
        check(svcd_store_seg(r, 2) == NULL, "%s: index 2 is no segment (not segment %d)", who,
              svcd_store_seg(r, 2) ? (int)svcd_store_seg(r, 2)->seq : -1);
        check(svcd_store_gap(r, &missing) == 1 && missing == 2, "%s: one file after the gap at 2 (%zu, %d)", who,
              svcd_store_gap(r, &missing), (int)missing);
        check(seg_is(r, 0, "log-0") && seg_is(r, 1, "log-1"), "%s: the logs of 0 and 1", who);
        void *log = NULL;
        const void *mlog = NULL;
        size_t len = 0;
        svcd_view *v = NULL;
        err[0] = 0;
        check(svcd_store_load(r, 2, &log, &len, NULL, NULL, err, sizeof err) == -1 && !log
                  && !strcmp(err, "svcd: no segment 2"),
              "%s: load of index 2 fails (%s)", who, err);
        free(log);
        check(svcd_store_map(r, 2, &mlog, &len, NULL, NULL, &v, err, sizeof err) == -1,
              "%s: map of index 2 fails", who);
        svcd_view_release(v);
        err[0] = 0;
        check(svcd_store_check(r, err, sizeof err) == -1 && strstr(err, ": segment 2 missing"),
              "%s: check says segment 2 is missing (%s)", who, err);
        /* The open segment is the one after the segments, the one in the
         * gap: not one after the highest file */
        uint64_t seq = 99, c = 99;
        if (svcd_store_tail(r, &seq, &c) == 0)
            check(seq == 2 && c == 0, "%s: the open segment is %d", who, (int)seq);
        else
            printf("no cache: the open segment cannot be followed\n");
    }

    /* The writer fills and saves segment 2: both files count now */
    p = svcd_writer_log_begin(w);
    memcpy(p, "log-2", 5);
    svcd_writer_commit(w, 5, 25);
    {
        uint64_t seq = 99, c = 99;
        if (svcd_store_tail(s, &seq, &c) == 0) check(seq == 2 && c == 5, "segment 2 is being filled");
    }
    check(svcd_writer_seal(w, p + 5, 20, 30, "k2", 2) == 0, "seal 2");
    check(svcd_store_rescan(s) == 2, "the rescan finds two segments");
    check(svcd_store_rescan(early) == 2, "also in the store opened before");
    check(svcd_store_rescan(s) == 0, "and none at the next");
    for (int pass = 0; pass < 2; ++pass) {
        svcd_store *r = pass ? early : s;
        int dense = svcd_store_nsegs(r) == 4;
        for (size_t i = 0; dense && i < 4; ++i) dense = svcd_store_seg(r, i)->seq == i;
        check(dense && svcd_store_gap(r, NULL) == 0, "four segments 0..3, no gap");
        check(seg_is(r, 2, "log-2") && seg_is(r, 3, "log-3"), "index 2 is segment 2, index 3 segment 3");
        const svcd_seg_info *g2 = svcd_store_seg(r, 2), *g3 = svcd_store_seg(r, 3);
        check(g2 && g3 && g2->t_first == 20 && g2->t_last == 30 && g3->t_first == 30 && g3->t_last == 40,
              "their times");
    }
    svcd_writer_set_seq(w, 4);
    check(svcd_writer_close(w, err, sizeof err) == 0, "close: %s", err);
    err[0] = 0;
    check(svcd_store_rescan(s) == 0 && svcd_store_check(s, err, sizeof err) == 0, "the store checks (%s)", err);

    /* A gap at the very start, and two files after one: no segments */
    {
        char from[4200], to[4200];
        snprintf(from, sizeof from, "%s/000000.seg", dir);
        snprintf(to, sizeof to, "%s/000000.away", dir);
        check(rename(from, to) == 0, "segment 0 taken away");
        uint64_t missing = 99;
        check(svcd_store_rescan(s) == 0 && svcd_store_nsegs(s) == 0 && svcd_store_gap(s, &missing) == 3
                  && missing == 0 && svcd_store_seg(s, 0) == NULL,
              "no segment 0: no segments, three files after the gap");
        err[0] = 0;
        check(svcd_store_check(s, err, sizeof err) == -1 && strstr(err, ": segment 0 missing"),
              "check says segment 0 is missing (%s)", err);
        check(rename(to, from) == 0 && svcd_store_rescan(s) == 4 && svcd_store_nsegs(s) == 4,
              "and with it back there are four again");
    }
    svcd_store_close(early);
    svcd_store_close(s);
    return 0;
}

/* unsaved: the writer forks a saver per seal; the one of the fork
 * us_hold waits for a byte on the pipe before it writes anything */
static int us_forks, us_hold = -1, us_pipe[2] = {-1, -1};
static void us_prepare(void) { ++us_forks; }
static void us_child(void)
{
    char c;
    /* (without the other end: if the test dies the read ends, and the
     * saver with it) */
    close(us_pipe[1]);
    if (us_forks == us_hold && read(us_pipe[0], &c, 1) != 1) _exit(9);
}

/* One look; n = (size_t)-1 if it fails */
static svcd_unsaved *us_look(svcd_store *s, size_t *n)
{
    svcd_unsaved *u = NULL;
    if (svcd_store_unsaved(s, &u, n) != 0) *n = (size_t)-1;
    return u;
}

/* Is entry u segment seq in that state, with that log and time; base:
 * its time base in ns, -1: none */
static int us_is(const svcd_unsaved *u, uint64_t seq, uint32_t state, const char *log, uint64_t t_last,
                 int64_t base)
{
    svcd_time b;
    const int have = svcd_view_base(u->v, &b) == 0;
    return u->seq == seq && u->state == state && u->committed == strlen(log)
           && !memcmp(u->log, log, strlen(log)) && u->t_last == t_last
           && (base < 0 ? !have : have && b.lo == (uint64_t)base && !b.hi && b.exp == -9);
}

static int do_unsaved(const char *dir)
{
    char err[512] = "", from[4200], to[4200];
    svcd_writer_opts o;
    svcd_writer_opts_default(&o);
    o.no_fork = 0; /* (savers are what this is about) */
    if (pthread_atfork(us_prepare, NULL, us_child) || pipe(us_pipe)) return 2;
    svcd_writer *w = svcd_writer_open(dir, &o, err, sizeof err);
    if (!w) {
        fprintf(stderr, "%s\n", err);
        return 2;
    }
    if (svcd_writer_set_unit(w, 1, -9) || svcd_writer_put_schema(w, "test", "schema", 6)) return 2;
    svcd_store *s = svcd_store_open(dir, err, sizeof err);
    if (!s) {
        fprintf(stderr, "%s\n", err);
        return 2;
    }
    svcd_time b;
    size_t n = 99;
    uint64_t seq = 99, c = 99, missing = 99;
    svcd_unsaved *u = us_look(s, &n);
    if (n == 0) {
        /* SVCD_CACHE=0: what is not saved cannot be read; the look is
         * the saved segments, listed again */
        printf("no cache: nothing unsaved can be read\n");
        check(u == NULL, "no cache: no entries");
        check(svcd_writer_seal(w, put(w, "live0"), 1500, 1600, "k0", 2) == 0, "seal 0");
        check(svcd_writer_close(w, err, sizeof err) == 0, "close: %s", err);
        u = us_look(s, &n);
        check(n == 0 && svcd_store_nsegs(s) == 1, "no cache: the look lists the saved segment (%zu, %zu)", n,
              svcd_store_nsegs(s));
        svcd_store_close(s);
        return 0;
    }
    check(n == 1 && us_is(&u[0], 0, SVCD_SEG_OPEN, "", 0, -1), "at the start: the open segment, empty (%zu)", n);
    svcd_store_unsaved_free(u, n);

    /* Bytes committed in the open segment */
    svcd_time_set(&b, 1500, 0, -9);
    check(svcd_writer_seg_time(w, &b) == 0, "seg_time 0");
    char *p = put(w, "live0"); /* (the end of the bytes) */
    svcd_writer_commit(w, 5, 1500);
    u = us_look(s, &n);
    check(n == 1 && us_is(&u[0], 0, SVCD_SEG_OPEN, "live0", 1500, 1500), "the open segment with a step (%zu)", n);
    svcd_store_unsaved_free(u, n);

    /* Sealed, its saver held: it is not saved, and the open one is
     * behind it.  (The one after the saved ones is the one being saved:
     * what svcd_store_tail gives.) */
    us_hold = us_forks + 1;
    check(svcd_writer_seal(w, p, 1500, 1600, "k0", 2) == 0, "seal 0");
    u = us_look(s, &n);
    check(n == 2 && us_is(&u[0], 0, SVCD_SEG_SAVING, "live0", 1600, 1500)
              && us_is(&u[1], 1, SVCD_SEG_OPEN, "", 1600, -1),
          "segment 0 being saved, the open segment 1 behind it (%zu)", n);
    check(svcd_store_nsegs(s) == 0 && svcd_store_tail(s, &seq, &c) == 0 && seq == 0 && c == 5,
          "no segment is saved; the tail is the one being saved");
    svcd_store_unsaved_free(u, n);
    svcd_time_set(&b, 1700, 0, -9);
    check(svcd_writer_seg_time(w, &b) == 0, "seg_time 1");
    p = put(w, "live1x");
    svcd_writer_commit(w, 6, 1700);
    u = us_look(s, &n);
    check(n == 2 && us_is(&u[0], 0, SVCD_SEG_SAVING, "live0", 1600, 1500)
              && us_is(&u[1], 1, SVCD_SEG_OPEN, "live1x", 1700, 1700),
          "a step committed in the open segment behind it (%zu)", n);
    svcd_store_unsaved_free(u, n);

    /* The next one is saved while segment 0 is still held: saved ahead,
     * its file after a number that has none */
    check(svcd_writer_seal(w, p, 1700, 1800, "k1", 2) == 0, "seal 1");
    int ahead = 0;
    for (int k = 0; k < 2000 && !ahead; ++k) {
        u = us_look(s, &n);
        ahead = n == 3 && u[1].state == SVCD_SEG_SAVED;
        if (!ahead) {
            svcd_store_unsaved_free(u, n == (size_t)-1 ? 0 : n);
            usleep(5000);
        }
    }
    check(ahead, "segment 1 is saved ahead of segment 0");
    if (ahead) {
        check(us_is(&u[0], 0, SVCD_SEG_SAVING, "live0", 1600, 1500)
                  && us_is(&u[1], 1, SVCD_SEG_SAVED, "live1x", 1800, 1700)
                  && us_is(&u[2], 2, SVCD_SEG_OPEN, "", 1800, -1),
              "being saved, saved ahead, open");
        check(svcd_store_nsegs(s) == 0 && svcd_store_gap(s, &missing) == 1 && missing == 0,
              "no segment yet: one file after the missing number 0");
        svcd_store_unsaved_free(u, n);
    }

    /* The held saver goes on: both are segments, the open one is the look */
    check(write(us_pipe[1], "g", 1) == 1, "the saver of segment 0 let go");
    int saved = 0;
    for (int k = 0; k < 2000 && !saved; ++k) {
        u = us_look(s, &n);
        saved = n == 1 && u[0].seq == 2;
        if (!saved) {
            svcd_store_unsaved_free(u, n == (size_t)-1 ? 0 : n);
            usleep(5000);
        }
    }
    check(saved && us_is(&u[0], 2, SVCD_SEG_OPEN, "", 1800, -1), "segment 0 saved: the look is the open segment 2");
    check(svcd_store_nsegs(s) == 2 && svcd_store_gap(s, NULL) == 0, "the look has listed both segments (%zu)",
          svcd_store_nsegs(s));
    if (saved) svcd_store_unsaved_free(u, n);

    /* A saved segment whose file is gone is not read from its cache
     * file, and nothing behind it either */
    snprintf(from, sizeof from, "%s/000001.seg", dir);
    snprintf(to, sizeof to, "%s/000001.away", dir);
    check(rename(from, to) == 0, "segment 1 taken away");
    {
        svcd_store *r = svcd_store_open(dir, err, sizeof err);
        check(r != NULL, "open: %s", err);
        if (r) {
            u = us_look(r, &n);
            check(n == 0 && u == NULL && svcd_store_nsegs(r) == 1,
                  "without the file of segment 1 there is no look (%zu entries, %zu segments)", n,
                  svcd_store_nsegs(r));
            if (n != (size_t)-1) svcd_store_unsaved_free(u, n);
            check(rename(to, from) == 0, "and back");
            u = us_look(r, &n);
            check(n == 1 && us_is(&u[0], 2, SVCD_SEG_OPEN, "", 1800, -1) && svcd_store_nsegs(r) == 2,
                  "with it back: the open segment 2 after two segments (%zu)", n);
            if (n != (size_t)-1) svcd_store_unsaved_free(u, n);
            svcd_store_close(r);
        }
    }

    /* The end: nothing unsaved, three segments */
    check(svcd_writer_seal(w, put(w, "live2"), 1800, 1900, "k2", 2) == 0, "seal 2");
    check(svcd_writer_close(w, err, sizeof err) == 0, "close: %s", err);
    u = us_look(s, &n);
    check(n == 0 && u == NULL && svcd_store_nsegs(s) == 3, "after the close: no look, three segments (%zu, %zu)",
          n, svcd_store_nsegs(s));
    err[0] = 0;
    check(svcd_store_check(s, err, sizeof err) == 0, "the store checks (%s)", err);
    svcd_store_close(s);
    return 0;
}

static int do_open(const char *dir)
{
    char err[512] = "";
    svcd_store *s = svcd_store_open(dir, err, sizeof err);
    if (!s) {
        fprintf(stderr, "%s\n", err);
        return 2;
    }
    uint64_t seq;
    const void *log;
    size_t cap;
    const volatile uint64_t *committed;
    const volatile uint32_t *state;
    svcd_view *v;
    if (svcd_store_map_open(s, &seq, &log, &cap, &committed, &state, &v)) {
        svcd_store_close(s);
        return 3;
    }
    /* committed first, then the base */
    const uint64_t c = __atomic_load_n((const uint64_t *)committed, __ATOMIC_ACQUIRE);
    svcd_time b;
    if (svcd_view_base(v, &b) == 0)
        printf("open %" PRIu64 " committed %" PRIu64 " base %" PRIu64 ":%" PRIu64 " %d\n", seq, c, b.hi, b.lo, b.exp);
    else
        printf("open %" PRIu64 " committed %" PRIu64 " base none\n", seq, c);
    svcd_view_release(v);
    svcd_store_close(s);
    return 0;
}

int main(int argc, char **argv)
{
    int rc = 2;
    if (argc == 3 && !strcmp(argv[1], "open")) return do_open(argv[2]);
    if (argc == 3 && !strcmp(argv[1], "write")) rc = do_write(argv[2]);
    else if (argc == 3 && !strcmp(argv[1], "read")) rc = do_read(argv[2]);
    else if (argc == 3 && !strcmp(argv[1], "live")) rc = do_live(argv[2]);
    else if (argc == 3 && !strcmp(argv[1], "gap")) rc = do_gap(argv[2]);
    else if (argc == 3 && !strcmp(argv[1], "unsaved")) rc = do_unsaved(argv[2]);
    else fprintf(stderr, "usage: store2 write|read|live|gap|unsaved|open DIR\n");
    if (rc) return rc;
    printf("store2 %s: %d passed, %d failed\n", argv[1], npass, nfail);
    return nfail ? 1 : 0;
}
