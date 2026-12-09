/* SPDX-License-Identifier: GPL-3.0-or-later
 * SPDX-FileCopyrightText: 2026 D. Kevin Cameron
 *
 * svcd: inspect, check and export Super-VCD stores.
 */
#include "svcd.h"
#include "svcd_vlt.h"
#include "svcd_nvc.h"
#include "svcd_index.h"

#include <dirent.h>
#include <sys/stat.h>
#include <time.h>

#include <stdio.h>
#include <stdlib.h>
#include <string.h>

static int usage(void)
{
    fprintf(stderr,
            "usage: svcd info STORE\n"
            "       svcd check STORE       (files, hashes, keyframe replay)\n"
            "       svcd cache STORE       (map every segment through the cache; the open one)\n"
            "       svcd export-vcd STORE [-o FILE]  (-o needed for an nvc store)\n"
            "       svcd reindex [--clear] PATH...  (every store under the paths)\n"
            "       svcd find                 (runs, newest first; -n N, default 50)\n"
            "       svcd find RUN             (its slices and segments)\n"
            "       svcd find RUN TIME        (the segment of each slice holding TIME)\n"
            "       svcd find --failed [PREFIX]  (failed runs and how to open their waves)\n"
            "       svcd set RUN KEY=VALUE...\n"
            "       svcd version\n"
            "The index is at $SVCD_INDEX (unix:/path, host:port), or -x ADDR before the command.\n");
    return 2;
}

static svcd_store *open_store(const char *dir)
{
    char err[512] = "";
    svcd_store *s = svcd_store_open(dir, err, sizeof err);
    if (!s) fprintf(stderr, "%s\n", err);
    return s;
}

/*----------------------------------------------------------------------
 * Index commands
 */
static svcd_index *open_index(const char *addr)
{
    char err[512] = "";
    svcd_index *ix = svcd_index_open(addr, err, sizeof err);
    if (!ix) fprintf(stderr, "%s\n", err[0] ? err : "svcd: no index: set SVCD_INDEX or use -x ADDR");
    return ix;
}

/* Send and keep the replies; NULL (message printed) on failure */
static svcd_ixreply **ask(svcd_index *ix, svcd_ixcmds *c)
{
    char err[512] = "";
    svcd_ixreply **r = NULL;
    if (svcd_index_send(ix, c, &r, 30000, err, sizeof err) != 0) {
        fprintf(stderr, "%s\n", err);
        return NULL;
    }
    return r;
}

static int is_store_dir(const char *p)
{
    char q[4200];
    struct stat st;
    snprintf(q, sizeof q, "%s/schema", p);
    return stat(q, &st) == 0 && S_ISREG(st.st_mode);
}

static int reindex_tree(svcd_index *ix, const char *p, int *nstores)
{
    if (is_store_dir(p)) {
        char err[512] = "";
        if (svcd_index_reindex(ix, p, err, sizeof err) != 0) {
            fprintf(stderr, "%s: %s\n", p, err);
            return 1;
        }
        ++*nstores;
        return 0;
    }
    DIR *d = opendir(p);
    if (!d) return 0;
    int rc = 0;
    struct dirent *e;
    while ((e = readdir(d))) {
        if (e->d_name[0] == '.') continue;
        char q[4200];
        snprintf(q, sizeof q, "%s/%s", p, e->d_name);
        struct stat st;
        if (lstat(q, &st) == 0 && S_ISDIR(st.st_mode)) rc |= reindex_tree(ix, q, nstores);
    }
    closedir(d);
    return rc;
}

static const char *when(const char *unix_s, char *buf, size_t cap)
{
    if (!unix_s || !*unix_s || !strcmp(unix_s, "0")) return "-";
    time_t t = (time_t)strtoll(unix_s, NULL, 10);
    struct tm tm;
    localtime_r(&t, &tm);
    strftime(buf, cap, "%Y-%m-%d %H:%M:%S", &tm);
    return buf;
}

static const char *or_dash(const char *s) { return s && *s ? s : "-"; }

/* The last segment of a slice: "<seq> <t_last> <bytes> <file>" -> t_last */
static unsigned long long seg_t_last(const svcd_ixreply *zrev)
{
    if (!zrev || zrev->type != '*' || zrev->n == 0 || !zrev->elem[0]->str) return 0;
    unsigned long long seq, t;
    if (sscanf(zrev->elem[0]->str, "%llu %llu", &seq, &t) != 2) return 0;
    return t;
}

typedef struct run_view {
    char *run;
    svcd_ixreply *meta;   /* HGETALL wdb:run:<run> */
    svcd_ixreply *slices; /* SMEMBERS */
    char state[16];
    unsigned long long reached;
    int nslices;
    char path[4096];      /* the first slice's store */
} run_view;

static int by_str(const void *a, const void *b)
{
    return strcmp((*(svcd_ixreply *const *)a)->str, (*(svcd_ixreply *const *)b)->str);
}

/* Run hash, slices (sorted), and per slice its state and time reached (two round trips) */
static int view_runs(svcd_index *ix, run_view *v, size_t n)
{
    svcd_ixcmds c;
    memset(&c, 0, sizeof c);
    for (size_t i = 0; i < n; ++i) {
        char k[700];
        snprintf(k, sizeof k, "wdb:run:%s", v[i].run);
        SVCD_IX(&c, "HGETALL", k);
        snprintf(k, sizeof k, "wdb:run:%s:slices", v[i].run);
        SVCD_IX(&c, "SMEMBERS", k);
    }
    svcd_ixreply **r = ask(ix, &c);
    int nc = c.n;
    svcd_ix_free(&c);
    if (!r) return -1;
    for (size_t i = 0; i < n; ++i) {
        v[i].meta = r[2 * i];
        v[i].slices = r[2 * i + 1];
        r[2 * i] = r[2 * i + 1] = NULL;
        if (v[i].slices && v[i].slices->type == '*' && v[i].slices->n > 1)
            qsort(v[i].slices->elem, v[i].slices->n, sizeof *v[i].slices->elem, by_str);
    }
    svcd_ixreplies_free(r, nc);

    memset(&c, 0, sizeof c);
    for (size_t i = 0; i < n; ++i)
        for (size_t j = 0; v[i].slices && j < v[i].slices->n; ++j) {
            char k[900];
            snprintf(k, sizeof k, "wdb:slice:%s:%s", v[i].run, v[i].slices->elem[j]->str);
            SVCD_IX(&c, "HGETALL", k);
            snprintf(k, sizeof k, "wdb:seg:%s:%s", v[i].run, v[i].slices->elem[j]->str);
            SVCD_IX(&c, "ZREVRANGE", k, "0", "0");
        }
    r = ask(ix, &c);
    nc = c.n;
    svcd_ix_free(&c);
    if (!r && nc) return -1;
    int at = 0;
    for (size_t i = 0; i < n; ++i) {
        const int base = at;
        int running = 0, done = 0, other = 0;
        unsigned long long reached = ~0ULL;
        size_t ns = v[i].slices ? v[i].slices->n : 0;
        for (size_t j = 0; j < ns; ++j, at += 2) {
            const char *st = svcd_ixreply_field(r[at], "state");
            if (st && !strcmp(st, "running")) ++running;
            else if (st && !strcmp(st, "done")) ++done;
            else ++other;
            unsigned long long t = seg_t_last(r[at + 1]);
            if (t < reached) reached = t;
            const char *p = svcd_ixreply_field(r[at], "path");
            if (j == 0 && p) snprintf(v[i].path, sizeof v[i].path, "%s", p);
        }
        v[i].nslices = (int)ns;
        v[i].reached = ns ? reached : 0;
        snprintf(v[i].state, sizeof v[i].state, "%s",
                 !ns ? "-" : running ? "running" : other ? (done ? "mixed" : "failed") : "done");
        if (other && !running) {
            /* one word for what is not done: dead, failed, ... */
            for (size_t j = 0; j < ns; ++j) {
                const char *st = svcd_ixreply_field(r[base + 2 * (int)j], "state");
                if (st && strcmp(st, "done")) {
                    snprintf(v[i].state, sizeof v[i].state, "%s", st);
                    break;
                }
            }
        }
    }
    svcd_ixreplies_free(r, nc);
    return 0;
}

static void free_views(run_view *v, size_t n)
{
    for (size_t i = 0; i < n; ++i) {
        svcd_ixreply_free(v[i].meta);
        svcd_ixreply_free(v[i].slices);
        free(v[i].run);
    }
    free(v);
}

/* Runs from wdb:runs, newest first; with prefix, only runs starting with it */
static run_view *list_runs(svcd_index *ix, long limit, const char *prefix, size_t *n)
{
    svcd_ixcmds c;
    memset(&c, 0, sizeof c);
    char stop[32];
    snprintf(stop, sizeof stop, "%ld", prefix ? -1 : limit - 1);
    SVCD_IX(&c, "ZREVRANGE", "wdb:runs", "0", stop);
    svcd_ixreply **r = ask(ix, &c);
    svcd_ix_free(&c);
    if (!r) return NULL;
    size_t m = r[0] && r[0]->type == '*' ? r[0]->n : 0;
    run_view *v = (run_view *)calloc(m ? m : 1, sizeof *v);
    size_t k = 0;
    for (size_t i = 0; v && i < m; ++i) {
        const char *run = r[0]->elem[i]->str;
        if (prefix && strncmp(run, prefix, strlen(prefix))) continue;
        v[k++].run = strdup(run);
        if (limit > 0 && (long)k >= limit) break;
    }
    svcd_ixreplies_free(r, 1);
    *n = k;
    return v;
}

static void surfer_hint(const char *path, const char *fail_time)
{
    if (!path || !*path) return;
    if (fail_time && *fail_time)
        printf("    surfer '%s' -C 'cursor_set %s'\n", path, fail_time);
    else
        printf("    surfer '%s'\n", path);
}

static int cmd_find(svcd_index *ix, int argc, char **argv)
{
    long limit = 50;
    int failed = 0;
    const char *pos[2] = {NULL, NULL};
    int np = 0;
    for (int i = 0; i < argc; ++i) {
        if (!strcmp(argv[i], "-n") && i + 1 < argc) limit = atol(argv[++i]);
        else if (!strcmp(argv[i], "--failed")) failed = 1;
        else if (np < 2) pos[np++] = argv[i];
        else return usage();
    }
    char tb[32], tb2[32];

    if (failed) {
        size_t n = 0;
        run_view *v = list_runs(ix, limit, pos[0] ? pos[0] : "", &n);
        if (!v || view_runs(ix, v, n) != 0) return 1;
        int shown = 0;
        for (size_t i = 0; i < n; ++i) {
            const char *res = svcd_ixreply_field(v[i].meta, "result");
            if (!res || !strcmp(res, "pass") || !strcmp(res, "xfail") || !strcmp(res, "skip")) continue;
            const char *ft = svcd_ixreply_field(v[i].meta, "fail_time");
            const char *msg = svcd_ixreply_field(v[i].meta, "message");
            printf("%s  %s%s%s%s\n", v[i].run, res, ft ? " at " : "", ft ? ft : "",
                   v[i].nslices ? "" : "  (no waves)");
            if (msg && *msg) printf("    %.200s\n", msg);
            if (v[i].nslices) surfer_hint(v[i].path, ft);
            ++shown;
        }
        if (!shown) printf("no failed runs%s%s\n", pos[0] ? " under " : "", pos[0] ? pos[0] : "");
        free_views(v, n);
        return 0;
    }

    if (!pos[0]) {
        size_t n = 0;
        run_view *v = list_runs(ix, limit, NULL, &n);
        if (!v || view_runs(ix, v, n) != 0) return 1;
        printf("%-40s %-19s %6s %-8s %14s %s\n", "RUN", "STARTED", "SLICES", "STATE", "REACHED",
               "RESULT");
        for (size_t i = 0; i < n; ++i) {
            char reached[32];
            snprintf(reached, sizeof reached, "%llu", v[i].reached);
            printf("%-40s %-19s %6d %-8s %14s %s\n", v[i].run,
                   when(svcd_ixreply_field(v[i].meta, "start"), tb, sizeof tb), v[i].nslices,
                   v[i].state, v[i].nslices ? reached : "-",
                   or_dash(svcd_ixreply_field(v[i].meta, "result")));
        }
        free_views(v, n);
        return 0;
    }

    /* One run */
    run_view *v = (run_view *)calloc(1, sizeof *v);
    if (!v) return 1;
    v->run = strdup(pos[0]);
    if (view_runs(ix, v, 1) != 0) return 1;
    if ((!v->meta || v->meta->n == 0) && v->nslices == 0) {
        fprintf(stderr, "svcd: no run '%s' in the index\n", pos[0]);
        free_views(v, 1);
        return 1;
    }
    unsigned long long at = pos[1] ? strtoull(pos[1], NULL, 10) : 0;
    if (!pos[1]) {
        printf("run       %s\n", v->run);
        for (size_t i = 0; v->meta && i + 1 < v->meta->n; i += 2) {
            const char *k = v->meta->elem[i]->str, *val = v->meta->elem[i + 1]->str;
            if (!strcmp(k, "start")) val = when(val, tb, sizeof tb);
            printf("%-9s %s\n", k, val);
        }
    }
    svcd_ixcmds c;
    memset(&c, 0, sizeof c);
    char score[32];
    snprintf(score, sizeof score, "%llu", at);
    for (size_t j = 0; v->slices && j < v->slices->n; ++j) {
        char k[900];
        snprintf(k, sizeof k, "wdb:slice:%s:%s", v->run, v->slices->elem[j]->str);
        SVCD_IX(&c, "HGETALL", k);
        snprintf(k, sizeof k, "wdb:seg:%s:%s", v->run, v->slices->elem[j]->str);
        if (pos[1])
            SVCD_IX(&c, "ZREVRANGEBYSCORE", k, score, "-inf", "WITHSCORES", "LIMIT", "0", "1");
        else
            SVCD_IX(&c, "ZRANGE", k, "0", "-1", "WITHSCORES");
    }
    svcd_ixreply **r = ask(ix, &c);
    int nc = c.n;
    svcd_ix_free(&c);
    if (!r && nc) {
        free_views(v, 1);
        return 1;
    }
    int rc = 0;
    for (size_t j = 0; v->slices && j < v->slices->n; ++j) {
        svcd_ixreply *h = r[2 * j], *z = r[2 * j + 1];
        const char *path = svcd_ixreply_field(h, "path");
        if (!pos[1]) {
            printf("slice %s: %s, %s, pid %s on %s, heartbeat %s\n", v->slices->elem[j]->str,
                   or_dash(svcd_ixreply_field(h, "state")), or_dash(svcd_ixreply_field(h, "dialect")),
                   or_dash(svcd_ixreply_field(h, "pid")), or_dash(svcd_ixreply_field(h, "host")),
                   when(svcd_ixreply_field(h, "heartbeat"), tb2, sizeof tb2));
            printf("  %s\n", or_dash(path));
        }
        size_t nz = z && z->type == '*' ? z->n / 2 : 0;
        if (pos[1] && nz == 0) {
            printf("slice %s: nothing at %llu\n", v->slices->elem[j]->str, at);
            rc = 1;
        }
        for (size_t q = 0; q < nz; ++q) {
            unsigned long long seq = 0, t1 = 0, bytes = 0;
            char file[64] = "";
            sscanf(z->elem[2 * q]->str, "%llu %llu %llu %63s", &seq, &t1, &bytes, file);
            const char *t0 = z->elem[2 * q + 1]->str;
            if (pos[1]) {
                if (at > t1) {
                    printf("slice %s: nothing at %llu (ends at %llu)\n", v->slices->elem[j]->str,
                           at, t1);
                    rc = 1;
                } else
                    printf("slice %s: %s/%s  (segment %llu, %s .. %llu)\n",
                           v->slices->elem[j]->str, or_dash(path), file, seq, t0, t1);
            } else
                printf("  %s  %s .. %llu  %llu bytes\n", file, t0, t1, bytes);
        }
    }
    svcd_ixreplies_free(r, nc);
    free_views(v, 1);
    return rc;
}

static int cmd_set(svcd_index *ix, int argc, char **argv)
{
    if (argc < 2) return usage();
    const char *run = argv[0];
    char key[700], now[32];
    snprintf(key, sizeof key, "wdb:run:%s", run);
    snprintf(now, sizeof now, "%lld", (long long)time(NULL));
    svcd_ixcmds c;
    memset(&c, 0, sizeof c);
    SVCD_IX(&c, "ZADD", "wdb:runs", "NX", now, run);
    SVCD_IX(&c, "HSETNX", key, "start", now);
    for (int i = 1; i < argc; ++i) {
        char *eq = strchr(argv[i], '=');
        if (!eq || eq == argv[i]) {
            svcd_ix_free(&c);
            return usage();
        }
        *eq = 0;
        SVCD_IX(&c, "HSET", key, argv[i], eq + 1);
    }
    svcd_ixreply **r = ask(ix, &c);
    int nc = c.n, rc = r ? 0 : 1;
    for (int i = 0; r && i < nc; ++i)
        if (r[i] && r[i]->type == '-') {
            fprintf(stderr, "svcd: index: %s\n", r[i]->str);
            rc = 1;
        }
    svcd_ixreplies_free(r, nc);
    svcd_ix_free(&c);
    return rc;
}

static int index_main(const char *addr, int argc, char **argv)
{
    const char *cmd = argv[0];
    svcd_index *ix = open_index(addr);
    if (!ix) return 1;
    int rc;
    if (!strcmp(cmd, "reindex")) {
        int clear = 0, i = 1, n = 0;
        if (i < argc && !strcmp(argv[i], "--clear")) clear = 1, ++i;
        if (i >= argc) {
            svcd_index_close(ix);
            return usage();
        }
        char err[512] = "";
        rc = 0;
        if (clear && svcd_index_clear(ix, err, sizeof err) != 0) {
            fprintf(stderr, "%s\n", err);
            rc = 1;
        }
        for (; !rc && i < argc; ++i) rc |= reindex_tree(ix, argv[i], &n);
        if (!rc || n) printf("reindexed %d store%s\n", n, n == 1 ? "" : "s");
    } else if (!strcmp(cmd, "find"))
        rc = cmd_find(ix, argc - 1, argv + 1);
    else
        rc = cmd_set(ix, argc - 1, argv + 1);
    svcd_index_close(ix);
    return rc;
}

int main(int argc, char **argv)
{
    if (argc >= 2 && !strcmp(argv[1], "version")) {
        printf("svcd (Super-VCD) format %d\n", SVCD_FORMAT_VERSION);
        return 0;
    }
    {
        const char *addr = NULL;
        int a = 1;
        if (argc >= 3 && !strcmp(argv[1], "-x")) {
            addr = argv[2];
            a = 3;
        }
        if (a < argc && (!strcmp(argv[a], "reindex") || !strcmp(argv[a], "find")
                         || !strcmp(argv[a], "set")))
            return index_main(addr, argc - a, argv + a);
        if (a != 1) return usage();
    }
    if (argc < 3) return usage();
    const char *cmd = argv[1], *dir = argv[2];
    char err[512] = "";
    svcd_store *s = open_store(dir);
    if (!s) return 1;
    int rc = 0;
    if (!strcmp(cmd, "info")) {
        uint64_t raw = 0, stored = 0, files = 0;
        size_t n = svcd_store_nsegs(s);
        for (size_t i = 0; i < n; ++i) {
            const svcd_seg_info *g = svcd_store_seg(s, i);
            raw += g->log_raw + g->kf_raw;
            stored += g->log_stored + g->kf_stored;
            files += g->file_bytes;
        }
        printf("dialect   %s\n", svcd_store_dialect(s));
        svcd_ident id;
        if (svcd_ident_read(dir, &id) == 0)
            printf("run       %s, slice %s (%s, pid %lld on %s)\n", id.run, id.slice, id.state,
                   id.pid, id.host);
        printf("segments  %zu\n", n);
        if (n)
            printf("time      %llu .. %llu\n", (unsigned long long)svcd_store_seg(s, 0)->t_first,
                   (unsigned long long)svcd_store_seg(s, n - 1)->t_last);
        printf("raw       %llu bytes\n", (unsigned long long)raw);
        printf("on disk   %llu bytes (%.2fx)\n", (unsigned long long)files,
               files ? (double)raw / (double)files : 0.0);
        if (!strcmp(svcd_store_dialect(s), SVCD_VLT_DIALECT)) {
            svcd_vlt_counts c;
            if (svcd_vlt_count(s, &c, err, sizeof err) == 0)
            {
                printf("changes   %llu in %llu dumps\n", (unsigned long long)c.values,
                       (unsigned long long)c.dumps);
                if (c.parallel_buffers)
                    printf("parallel  %llu trace buffers\n", (unsigned long long)c.parallel_buffers);
            }
        }
        if (!strcmp(svcd_store_dialect(s), SVCD_NVC_DIALECT)) {
            svcd_nvc_counts c;
            if (svcd_nvc_count(s, &c, err, sizeof err) == 0)
                printf("changes   %llu of %llu variables in %llu time steps, %llu delta cycles\n",
                       (unsigned long long)c.values, (unsigned long long)c.vars,
                       (unsigned long long)c.steps, (unsigned long long)c.deltas);
            else
                fprintf(stderr, "%s\n", err);
        }
    } else if (!strcmp(cmd, "cache")) {
        size_t n = svcd_store_nsegs(s);
        uint64_t bytes = 0;
        for (size_t i = 0; i < n && !rc; ++i) {
            const void *log, *kf;
            size_t loglen, kflen;
            svcd_view *v;
            if (svcd_store_map(s, i, &log, &loglen, &kf, &kflen, &v, err, sizeof err)) {
                fprintf(stderr, "%s\n", err);
                rc = 1;
                break;
            }
            bytes += loglen + kflen;
            svcd_view_release(v);
        }
        uint64_t st[3];
        svcd_store_map_stats(s, st);
        printf("segments  %zu, %llu bytes: %llu from the cache, %llu decompressed into it, "
               "%llu read into memory\n",
               n, (unsigned long long)bytes, (unsigned long long)st[0],
               (unsigned long long)st[1], (unsigned long long)st[2]);
        uint64_t seq;
        const void *log;
        size_t cap;
        const volatile uint64_t *committed;
        const volatile uint32_t *state;
        svcd_view *v;
        if (svcd_store_map_open(s, &seq, &log, &cap, &committed, &state, &v) == 0) {
            printf("open      segment %llu, %llu bytes committed (%s)\n", (unsigned long long)seq,
                   (unsigned long long)*committed, *state == 1 ? "open" : "saving");
            svcd_view_release(v);
        }
    } else if (!strcmp(cmd, "check")) {
        rc = svcd_store_check(s, err, sizeof err);
        if (!rc && !strcmp(svcd_store_dialect(s), SVCD_VLT_DIALECT))
            rc = svcd_vlt_verify(s, err, sizeof err);
        else if (!rc && !strcmp(svcd_store_dialect(s), SVCD_NVC_DIALECT))
            rc = svcd_nvc_verify(s, err, sizeof err);
        if (rc) fprintf(stderr, "%s\n", err);
        else printf("ok: %zu segments\n", svcd_store_nsegs(s));
    } else if (!strcmp(cmd, "export-vcd")) {
        const char *out = NULL;
        for (int i = 3; i < argc; ++i)
            if (!strcmp(argv[i], "-o") && i + 1 < argc) out = argv[++i];
            else { svcd_store_close(s); return usage(); }
        if (!strcmp(svcd_store_dialect(s), SVCD_NVC_DIALECT)) {
            if (svcd_nvc_export_vcd(s, out, err, sizeof err)) {
                fprintf(stderr, "%s\n", err);
                rc = 1;
            }
        } else if (strcmp(svcd_store_dialect(s), SVCD_VLT_DIALECT)) {
            fprintf(stderr, "svcd: no VCD exporter for dialect '%s' yet\n", svcd_store_dialect(s));
            rc = 1;
        } else if (svcd_vlt_export_vcd(s, out, err, sizeof err)) {
            fprintf(stderr, "%s\n", err);
            rc = 1;
        }
    } else {
        rc = usage();
    }
    svcd_store_close(s);
    return rc ? 1 : 0;
}
