/* SPDX-License-Identifier: GPL-3.0-or-later
 * SPDX-FileCopyrightText: 2026 D. Kevin Cameron
 *
 * `map_threads STORE [THREADS]`: threads of one reader map every segment
 * of a store at once (log and keyframe, each thread in its own order), as
 * Surfer's parallel replay does, and compare what they get with
 * svcd_store_load.  Two threads filling the cache with the same segment
 * must not spoil each other's file.
 */
#include "svcd.h"

#include <pthread.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>

static svcd_store *store;
static size_t nsegs;
static void **logs, **kfs;
static size_t *loglens, *kflens;
static int bad;

static void *worker(void *arg)
{
    size_t k = (size_t)(uintptr_t)arg;
    char err[512];
    for (size_t j = 0; j < nsegs; ++j) {
        size_t i = (j * 7 + k) % nsegs;
        const void *log, *kf;
        size_t ll, kl;
        svcd_view *v;
        err[0] = 0;
        if (svcd_store_map(store, i, &log, &ll, &kf, &kl, &v, err, sizeof err)) {
            fprintf(stderr, "segment %zu: %s\n", i, err);
            __atomic_store_n(&bad, 1, __ATOMIC_RELAXED);
            continue;
        }
        if (ll != loglens[i] || kl != kflens[i] || memcmp(log, logs[i], ll)
            || (kl && memcmp(kf, kfs[i], kl))) {
            fprintf(stderr, "segment %zu: mapped data differs\n", i);
            __atomic_store_n(&bad, 1, __ATOMIC_RELAXED);
        }
        svcd_view_release(v);
    }
    return NULL;
}

int main(int argc, char **argv)
{
    if (argc < 2) return 2;
    int nt = argc > 2 ? atoi(argv[2]) : 8;
    char err[512] = "";
    store = svcd_store_open(argv[1], err, sizeof err);
    if (!store) {
        fprintf(stderr, "%s\n", err);
        return 1;
    }
    nsegs = svcd_store_nsegs(store);
    logs = calloc(nsegs, sizeof *logs);
    kfs = calloc(nsegs, sizeof *kfs);
    loglens = calloc(nsegs, sizeof *loglens);
    kflens = calloc(nsegs, sizeof *kflens);
    for (size_t i = 0; i < nsegs; ++i)
        if (svcd_store_load(store, i, &logs[i], &loglens[i], &kfs[i], &kflens[i], err, sizeof err)) {
            fprintf(stderr, "%s\n", err);
            return 1;
        }
    pthread_t *t = calloc((size_t)nt, sizeof *t);
    for (int k = 0; k < nt; ++k) pthread_create(&t[k], NULL, worker, (void *)(uintptr_t)k);
    for (int k = 0; k < nt; ++k) pthread_join(t[k], NULL);
    uint64_t st[3];
    svcd_store_map_stats(store, st);
    printf("%llu %llu %llu\n", (unsigned long long)st[0], (unsigned long long)st[1],
           (unsigned long long)st[2]);
    svcd_store_close(store);
    return bad;
}
