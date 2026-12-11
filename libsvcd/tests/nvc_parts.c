/* SPDX-License-Identifier: GPL-3.0-or-later */
/* Replay an nvc-dialect store whole and segment by segment (each from the
 * keyframe before it, as Surfer replays it) and compare what they pass;
 * the open segment of a live store (its committed bytes) after both.
 * tests/nvc_parts STORE [-v]: exit 0 if the same, 1 if not (with -v, or
 * when different, both event lists on stdout), 2 on an error.
 *
 * nvc_parts --events STORE [-v]: the same comparison through the exact
 * replays (svcd_nvc_xreplay*) with all three callbacks: times as "T count
 * exp kind" (as passed, not canonical), tokens as "V handle token", real
 * events as "E handle flags level slope t_event" (bits in hex).
 *
 * Both also replay ranges of several saved segments in one call, from
 * every segment: two, and all to the last one (at most RANGE_MAX; all of
 * them where the store has no more than that).  A range must pass what
 * its segments pass one by one -- which, the comparison above holding, is
 * what the whole replay passes for them.  A difference is exit 1 with
 * "== range FIRST+COUNT" and both lists.
 *
 * nvc_parts --range STORE FIRST COUNT: what the exact replay of saved
 * segments FIRST .. FIRST + COUNT - 1 in one call passes, in the lines of
 * --events; exit 2 with the error if it is refused.
 *
 * nvc_parts --truncate STORE: svcd_nvc_xreplay_tail(s, 0, len) for every
 * len from 0 to the length of segment 0's log.  Each must return 0 or
 * fail with a "log: truncated ..." error; where it returns 0, what it
 * passed before its last time step must be a prefix of what the whole
 * replay passes.  Prints "truncate: N lengths, M replayed, K truncated";
 * exit 0, or 1 with the first length that broke the rule.
 *
 * nvc_parts --tokens-of STORE SEG: the token replay of saved segment SEG
 * alone; prints its number of time steps; exit 2 with the error if it is
 * refused.
 *
 * nvc_parts --eval-times STORE: times to ask `svcd eval` for, one per
 * line as it reads them ("15ns"): of each saved segment the first step
 * its replay passes, the last, and the middle of its first two steps (the
 * middle of the last step and the time the segment ended at when it has
 * one step; none where the steps are 1 zs apart).
 *
 * nvc_parts --null-err STORE: every reading entry point of svcd_nvc.h
 * that takes an error buffer, called without one (err NULL, errlen 0),
 * the open segment of a live store included; then the two exports with a
 * buffer of 8 bytes.  Prints "NAME RC" per call (the exports to
 * /dev/null) and "short RC RC terminated"; exit 0 -- a crash is the
 * failure.
 */
#include <stdio.h>
#include <stdlib.h>
#include <string.h>

#include "svcd.h"
#include "svcd_nvc.h"

typedef struct {
    char *p;
    size_t len, cap;
} buf;

static void put(buf *b, const char *s, size_t n)
{
    if (b->len + n + 1 > b->cap) {
        b->cap = (b->len + n + 1) * 2;
        b->p = (char *)realloc(b->p, b->cap);
        if (!b->p) exit(2);
    }
    memcpy(b->p + b->len, s, n);
    b->len += n;
    b->p[b->len] = 0;
}

static void on_time(void *user, uint64_t t, int kind)
{
    char s[64];
    (void)kind;
    int n = snprintf(s, sizeof s, "T %llu\n", (unsigned long long)t);
    put((buf *)user, s, (size_t)n);
}

static void on_value(void *user, uint32_t h, const char *tok, size_t len)
{
    char s[32];
    int n = snprintf(s, sizeof s, "V %u ", h);
    put((buf *)user, s, (size_t)n);
    put((buf *)user, tok, len);
    put((buf *)user, "\n", 1);
}

static void x_time(void *user, const svcd_time *t, int kind)
{
    char s[96];
    int n = snprintf(s, sizeof s, "T %llu:%llu %d %d\n", (unsigned long long)t->hi,
                     (unsigned long long)t->lo, (int)t->exp, kind);
    put((buf *)user, s, (size_t)n);
}

static void x_event(void *user, const svcd_nvc_event *ev)
{
    char s[200];
    uint64_t l, sl;
    memcpy(&l, &ev->level, 8);
    memcpy(&sl, &ev->slope, 8);
    int n = snprintf(s, sizeof s, "E %u %u %016llx %016llx %llu:%llu %d\n", ev->handle, ev->flags,
                     (unsigned long long)l, (unsigned long long)sl,
                     (unsigned long long)ev->t_event.hi, (unsigned long long)ev->t_event.lo,
                     (int)ev->t_event.exp);
    put((buf *)user, s, (size_t)n);
}

/* A range of saved segments in one call: the exact replay, or the tokens */
typedef int (*range_fn)(svcd_store *s, size_t first, size_t count, buf *out, char *err,
                        size_t errlen);

static int x_range(svcd_store *s, size_t first, size_t count, buf *out, char *err, size_t errlen)
{
    const svcd_nvc_sink k = {x_time, on_value, x_event, out};
    return svcd_nvc_xreplay_segments(s, first, count, NULL, 0, &k, err, errlen);
}

static int tok_range(svcd_store *s, size_t first, size_t count, buf *out, char *err, size_t errlen)
{
    return svcd_nvc_replay_segments(s, first, count, NULL, 0, on_time, on_value, out, err, errlen);
}

/* The longest range taken from one segment (a store cut at every step
 * has thousands of segments) */
#define RANGE_MAX 64

/* Ranges of saved segments against the segment-wise replay: parts, where
 * the output of segment i is off[i] .. off[i + 1].  0 if every range
 * passes what its segments pass alone, 1 if not (both lists on stdout),
 * 2 on an error. */
static int check_ranges(svcd_store *s, size_t n, const buf *parts, const size_t *off,
                        range_fn replay)
{
    char err[512] = "";
    buf got = {0, 0, 0};
    put(&got, "", 0);
    int rc = 0;
    for (size_t i = 0; i + 2 <= n && !rc; ++i) {
        const size_t rest = n - i < RANGE_MAX ? n - i : RANGE_MAX;
        for (int pass = 0; pass < 2 && !rc; ++pass) {
            const size_t count = pass ? rest : 2;
            if (pass && count == 2) break;
            got.len = 0;
            got.p[0] = 0;
            if (replay(s, i, count, &got, err, sizeof err)) {
                fprintf(stderr, "nvc_parts: segments %zu+%zu: %s\n", i, count, err);
                rc = 2;
                break;
            }
            const size_t want = off[i + count] - off[i];
            if (got.len != want || memcmp(got.p, parts->p + off[i], want)) {
                printf("== range %zu+%zu\n%s== segment-wise\n%.*s", i, count, got.p, (int)want,
                       parts->p + off[i]);
                rc = 1;
            }
        }
    }
    free(got.p);
    return rc;
}

static int events_main(const char *dir, int verbose)
{
    char err[512] = "";
    svcd_store *s = svcd_store_open(dir, err, sizeof err);
    if (!s) {
        fprintf(stderr, "nvc_parts: %s\n", err);
        return 2;
    }
    buf whole = {0, 0, 0}, parts = {0, 0, 0};
    put(&whole, "", 0);
    put(&parts, "", 0);
    svcd_nvc_sink kw = {x_time, on_value, x_event, &whole}, kp = {x_time, on_value, x_event, &parts};
    if (svcd_nvc_xreplay(s, NULL, 0, &kw, err, sizeof err)) {
        fprintf(stderr, "nvc_parts: whole: %s\n", err);
        return 2;
    }
    const size_t n = svcd_store_nsegs(s);
    size_t *off = (size_t *)calloc(n + 1, sizeof *off);
    if (!off) return 2;
    for (size_t i = 0; i < n; ++i) {
        off[i] = parts.len;
        if (svcd_nvc_xreplay_segments(s, i, 1, NULL, 0, &kp, err, sizeof err)) {
            fprintf(stderr, "nvc_parts: segment %zu: %s\n", i, err);
            return 2;
        }
    }
    off[n] = parts.len;
    uint64_t seq = 0, committed = 0;
    if (!svcd_store_tail(s, &seq, &committed) && seq == n && committed > 0) {
        if (svcd_nvc_xreplay_tail(s, n, committed, NULL, 0, &kw, err, sizeof err)
            || svcd_nvc_xreplay_tail(s, n, committed, NULL, 0, &kp, err, sizeof err)) {
            fprintf(stderr, "nvc_parts: open segment: %s\n", err);
            return 2;
        }
    }
    const int same = whole.len == parts.len && !memcmp(whole.p, parts.p, whole.len);
    if (verbose || !same) printf("== whole\n%s== segment-wise (%zu)\n%s", whole.p, n, parts.p);
    const int ranges = same ? check_ranges(s, n, &parts, off, x_range) : 0;
    svcd_store_close(s);
    free(whole.p);
    free(parts.p);
    free(off);
    return same ? ranges : 1;
}

static int range_main(const char *dir, size_t first, size_t count)
{
    char err[512] = "";
    buf out = {0, 0, 0};
    put(&out, "", 0);
    svcd_store *s = svcd_store_open(dir, err, sizeof err);
    if (!s || x_range(s, first, count, &out, err, sizeof err)) {
        fprintf(stderr, "nvc_parts: %s\n", err);
        return 2;
    }
    fputs(out.p, stdout);
    svcd_store_close(s);
    free(out.p);
    return 0;
}

static int truncate_main(const char *dir)
{
    char err[512] = "";
    svcd_store *s = svcd_store_open(dir, err, sizeof err);
    if (!s) {
        fprintf(stderr, "nvc_parts: %s\n", err);
        return 2;
    }
    if (!svcd_store_nsegs(s)) {
        fprintf(stderr, "nvc_parts: no segment\n");
        return 2;
    }
    const size_t loglen = (size_t)svcd_store_seg(s, 0)->log_raw;
    buf whole = {0, 0, 0}, cut = {0, 0, 0};
    put(&whole, "", 0);
    put(&cut, "", 0);
    svcd_nvc_sink kw = {x_time, on_value, x_event, &whole}, kc = {x_time, on_value, x_event, &cut};
    if (svcd_nvc_xreplay(s, NULL, 0, &kw, err, sizeof err)) {
        fprintf(stderr, "nvc_parts: whole: %s\n", err);
        return 2;
    }
    size_t replayed = 0, truncated = 0;
    for (size_t len = 0; len <= loglen; ++len) {
        cut.len = 0;
        cut.p[0] = 0;
        err[0] = 0;
        if (svcd_nvc_xreplay_tail(s, 0, len, NULL, 0, &kc, err, sizeof err)) {
            if (strncmp(err, "log: truncated ", 15)) {
                printf("truncate: length %zu: %s\n", len, err);
                return 1;
            }
            ++truncated;
            continue;
        }
        ++replayed;
        /* up to its last time step */
        size_t last = 0;
        for (size_t i = 0; i < cut.len; ++i)
            if (cut.p[i] == 'T' && (i == 0 || cut.p[i - 1] == '\n')) last = i;
        if (last > whole.len || memcmp(cut.p, whole.p, last)) {
            printf("truncate: length %zu: not a prefix of the whole replay\n== whole\n%s== cut\n%s",
                   len, whole.p, cut.p);
            return 1;
        }
        if (len == loglen && svcd_store_nsegs(s) == 1
            && (cut.len != whole.len || memcmp(cut.p, whole.p, cut.len))) {
            printf("truncate: the whole log is not the whole replay\n");
            return 1;
        }
    }
    printf("truncate: %zu lengths, %zu replayed, %zu truncated\n", loglen + 1, replayed, truncated);
    svcd_store_close(s);
    free(whole.p);
    free(cut.p);
    return 0;
}

typedef struct {
    svcd_time t[3]; /* first, second, last */
    size_t n;
} seg_steps;

static void st_time(void *user, const svcd_time *t, int kind)
{
    seg_steps *g = (seg_steps *)user;
    if (kind == SVCD_NVC_END) return;
    if (g->n < 2) g->t[g->n] = *t;
    g->t[2] = *t;
    g->n++;
}

static void print_time(const svcd_time *t)
{
    char text[96];
    svcd_time_format_exact(t, text, sizeof text);
    printf("%s\n", text);
}

/* The middle of a and b (a < b), if there is a time there */
static void print_middle(const svcd_time *a, const svcd_time *b)
{
    const int32_t e = (a->exp < b->exp ? a->exp : b->exp) - 1;
    svcd_time x, y, m;
    if (e < SVCD_EXP_MIN || svcd_time_rescale(a, e, &x) || svcd_time_rescale(b, e, &y)) return;
    /* (x + y) / 2: both are multiples of 10 */
    const uint64_t lo = x.lo + y.lo;
    const uint64_t hi = x.hi + y.hi + (lo < x.lo);
    svcd_time_set(&m, (lo >> 1) | (hi << 63), hi >> 1, e);
    if (svcd_time_cmp(&m, a) > 0 && svcd_time_cmp(&m, b) < 0) print_time(&m);
}

static int eval_times_main(const char *dir)
{
    char err[512] = "";
    svcd_store *s = svcd_store_open(dir, err, sizeof err);
    if (!s) {
        fprintf(stderr, "nvc_parts: %s\n", err);
        return 2;
    }
    for (size_t i = 0; i < svcd_store_nsegs(s); ++i) {
        seg_steps g;
        svcd_time end;
        svcd_nvc_sink k = {st_time, NULL, NULL, &g};
        memset(&g, 0, sizeof g);
        if (svcd_nvc_xreplay_segments(s, i, 1, NULL, 0, &k, err, sizeof err)
            || svcd_nvc_seg_end(s, i, &end, err, sizeof err)) {
            fprintf(stderr, "nvc_parts: segment %zu: %s\n", i, err);
            return 2;
        }
        if (!g.n) continue; /* only the rest of a step, or the end */
        print_time(&g.t[0]);
        if (g.n > 1) {
            print_middle(&g.t[0], &g.t[1]);
            print_time(&g.t[2]);
        } else
            print_middle(&g.t[0], &end);
    }
    svcd_store_close(s);
    return 0;
}

static void count_time(void *user, uint64_t t, int kind)
{
    (void)t;
    (void)kind;
    ++*(size_t *)user;
}

static int tokens_of_main(const char *dir, size_t seg)
{
    char err[512] = "";
    size_t steps = 0;
    svcd_store *s = svcd_store_open(dir, err, sizeof err);
    if (!s || svcd_nvc_replay_segments(s, seg, 1, NULL, 0, count_time, NULL, &steps, err, sizeof err)) {
        fprintf(stderr, "nvc_parts: %s\n", err);
        return 2;
    }
    printf("%zu\n", steps);
    svcd_store_close(s);
    return 0;
}

static void no_time(void *user, uint64_t t, int kind)
{
    (void)user;
    (void)t;
    (void)kind;
}
static void no_value(void *user, uint32_t h, const char *tok, size_t len)
{
    (void)user;
    (void)h;
    (void)tok;
    (void)len;
}
static void no_xtime(void *user, const svcd_time *t, int kind)
{
    (void)user;
    (void)t;
    (void)kind;
}
static void no_event(void *user, const svcd_nvc_event *ev)
{
    (void)user;
    (void)ev;
}
static void no_name(void *user, const char *path, uint32_t var, uint32_t handle)
{
    (void)user;
    (void)path;
    (void)var;
    (void)handle;
}

static int null_err_main(const char *dir)
{
    char err[512] = "";
    svcd_store *s = svcd_store_open(dir, err, sizeof err);
    FILE *f = fopen("/dev/null", "w");
    if (!s || !f) {
        fprintf(stderr, "nvc_parts: %s\n", s ? "cannot write /dev/null" : err);
        return 2;
    }
    const svcd_nvc_sink k = {no_xtime, no_value, no_event, NULL};
    const size_t n = svcd_store_nsegs(s);
    uint64_t seq = 0, committed = 0;
    const int live = !svcd_store_tail(s, &seq, &committed) && seq == n && committed > 0;
    svcd_time t;
    svcd_nvc_counts c;
    const char *text;
    size_t len;
    uint32_t maxh, records, var[4];
    svcd_time_set(&t, 1, 0, 0);
    printf("names %d\n", svcd_nvc_names(s, no_name, NULL, NULL, 0));
    printf("schema_info %d\n", svcd_nvc_schema_info(s, &records, NULL, NULL, NULL, 0));
    printf("vcd_header %d\n", svcd_nvc_vcd_header(s, &text, &len, &maxh, NULL, 0));
    printf("var_of_handles %d\n", svcd_nvc_var_of_handles(s, var, 4, NULL, 0));
    printf("count %d\n", svcd_nvc_count(s, &c, NULL, 0));
    printf("verify %d\n", svcd_nvc_verify(s, NULL, 0));
    printf("replay %d\n", svcd_nvc_replay(s, NULL, 0, no_time, no_value, NULL, NULL, 0));
    printf("replay_segments %d\n",
           svcd_nvc_replay_segments(s, 0, n, NULL, 0, no_time, no_value, NULL, NULL, 0));
    printf("xreplay %d\n", svcd_nvc_xreplay(s, NULL, 0, &k, NULL, 0));
    printf("xreplay_segments %d\n", svcd_nvc_xreplay_segments(s, 0, n, NULL, 0, &k, NULL, 0));
    /* (no such segments: refused, without a buffer too) */
    printf("xreplay_segments_past %d\n", svcd_nvc_xreplay_segments(s, n, 2, NULL, 0, &k, NULL, 0));
    if (live) {
        printf("replay_tail %d\n",
               svcd_nvc_replay_tail(s, n, (size_t)committed, NULL, 0, no_time, no_value, NULL, NULL, 0));
        printf("xreplay_tail %d\n", svcd_nvc_xreplay_tail(s, n, (size_t)committed, NULL, 0, &k, NULL, 0));
    }
    /* (more than the open segment has, or no open segment at all) */
    printf("xreplay_tail_past %d\n",
           svcd_nvc_xreplay_tail(s, n, (size_t)committed + (1u << 30), NULL, 0, &k, NULL, 0));
    printf("seg_end %d\n", svcd_nvc_seg_end(s, n, &t, NULL, 0)); /* (no such segment) */
    printf("reals_at %d\n", svcd_nvc_reals_at(s, &t, NULL, 0, no_event, NULL, NULL, 0));
    printf("export_vcd %d\n", svcd_nvc_export_vcd(s, "/dev/null", NULL, 0));
    printf("export_events %d\n", svcd_nvc_export_events(s, f, 0, NULL, 0));
    printf("export_events_parts %d\n", svcd_nvc_export_events(s, f, SVCD_NVC_XE_PARTS, NULL, 0));
    {
        /* A buffer too short for any message: the same results, and the
         * text is cut, not run over */
        char e[16];
        memset(e, 'x', sizeof e);
        e[0] = 0;
        const int a = svcd_nvc_export_events(s, f, 0, e, 8);
        const int b = svcd_nvc_export_events(s, f, SVCD_NVC_XE_PARTS, e, 8);
        printf("short %d %d %s\n", a, b,
               memchr(e, 0, 8) && !memcmp(e + 8, "xxxxxxxx", 8) ? "terminated" : "OVERRUN");
    }
    fclose(f);
    svcd_store_close(s);
    return 0;
}

int main(int argc, char **argv)
{
    if (argc >= 3 && !strcmp(argv[1], "--eval-times")) return eval_times_main(argv[2]);
    if (argc >= 3 && !strcmp(argv[1], "--null-err")) return null_err_main(argv[2]);
    if (argc >= 4 && !strcmp(argv[1], "--tokens-of"))
        return tokens_of_main(argv[2], (size_t)strtoul(argv[3], NULL, 10));
    if (argc >= 3 && !strcmp(argv[1], "--events"))
        return events_main(argv[2], argc > 3 && !strcmp(argv[3], "-v"));
    if (argc >= 3 && !strcmp(argv[1], "--truncate")) return truncate_main(argv[2]);
    if (argc >= 5 && !strcmp(argv[1], "--range"))
        return range_main(argv[2], (size_t)strtoul(argv[3], NULL, 10),
                          (size_t)strtoul(argv[4], NULL, 10));
    if (argc < 2) {
        fprintf(stderr, "usage: nvc_parts STORE [-v]\n"
                        "       nvc_parts --events STORE [-v]\n"
                        "       nvc_parts --range STORE FIRST COUNT\n"
                        "       nvc_parts --truncate STORE\n"
                        "       nvc_parts --eval-times STORE\n"
                        "       nvc_parts --tokens-of STORE SEG\n"
                        "       nvc_parts --null-err STORE\n");
        return 2;
    }
    const int verbose = argc > 2 && !strcmp(argv[2], "-v");
    char err[512] = "";
    svcd_store *s = svcd_store_open(argv[1], err, sizeof err);
    if (!s) {
        fprintf(stderr, "nvc_parts: %s\n", err);
        return 2;
    }
    buf whole = {0, 0, 0}, parts = {0, 0, 0};
    put(&whole, "", 0);
    put(&parts, "", 0);
    if (svcd_nvc_replay(s, NULL, 0, on_time, on_value, &whole, err, sizeof err)) {
        fprintf(stderr, "nvc_parts: whole: %s\n", err);
        return 2;
    }
    const size_t n = svcd_store_nsegs(s);
    size_t *off = (size_t *)calloc(n + 1, sizeof *off);
    if (!off) return 2;
    for (size_t i = 0; i < n; ++i) {
        off[i] = parts.len;
        if (svcd_nvc_replay_segments(s, i, 1, NULL, 0, on_time, on_value, &parts, err, sizeof err)) {
            fprintf(stderr, "nvc_parts: segment %zu: %s\n", i, err);
            return 2;
        }
    }
    off[n] = parts.len;
    /* A live store: the open segment's committed bytes, after both */
    uint64_t seq = 0, committed = 0;
    if (!svcd_store_tail(s, &seq, &committed) && seq == n && committed > 0) {
        if (svcd_nvc_replay_tail(s, n, committed, NULL, 0, on_time, on_value, &whole, err, sizeof err)
            || svcd_nvc_replay_tail(s, n, committed, NULL, 0, on_time, on_value, &parts, err,
                                    sizeof err)) {
            fprintf(stderr, "nvc_parts: open segment: %s\n", err);
            return 2;
        }
    }
    const int same = whole.len == parts.len && !memcmp(whole.p, parts.p, whole.len);
    if (verbose || !same) printf("== whole\n%s== segment-wise (%zu)\n%s", whole.p, n, parts.p);
    const int ranges = same ? check_ranges(s, n, &parts, off, tok_range) : 0;
    svcd_store_close(s);
    free(whole.p);
    free(parts.p);
    free(off);
    return same ? ranges : 1;
}
