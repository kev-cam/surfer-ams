/* SPDX-License-Identifier: GPL-3.0-or-later */
/* Replay an nvc-dialect store whole and segment by segment (each from the
 * keyframe before it, as Surfer replays it) and compare what they pass;
 * the open segment of a live store (its committed bytes) after both.
 * tests/nvc_parts STORE [-v]: exit 0 if the same, 1 if not (with -v, or
 * when different, both event lists on stdout), 2 on an error. */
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

int main(int argc, char **argv)
{
    if (argc < 2) {
        fprintf(stderr, "usage: nvc_parts STORE [-v]\n");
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
    for (size_t i = 0; i < n; ++i)
        if (svcd_nvc_replay_segments(s, i, 1, NULL, 0, on_time, on_value, &parts, err, sizeof err)) {
            fprintf(stderr, "nvc_parts: segment %zu: %s\n", i, err);
            return 2;
        }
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
    svcd_store_close(s);
    free(whole.p);
    free(parts.p);
    return same ? 0 : 1;
}
