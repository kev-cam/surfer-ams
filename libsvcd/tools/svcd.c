/* SPDX-License-Identifier: GPL-3.0-or-later
 * SPDX-FileCopyrightText: 2026 D. Kevin Cameron
 *
 * svcd: inspect, check and export Super-VCD stores.
 */
#include "svcd.h"
#include "svcd_vlt.h"
#include "svcd_nvc.h"
#include "svcd_index.h"
#include "svcd_spice.h"
#include "svcd_diff.h"

#include <dirent.h>
#include <errno.h>
#include <fnmatch.h>
#include <signal.h>
#include <sys/stat.h>
#include <time.h>
#include <unistd.h>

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
            "       svcd export-events STORE [-o FILE] [--reals] [--parts]  (lossless text, exact times)\n"
            "       svcd export-raw STORE [-o FILE]  (the SPICE3 raw file of a SPICE run's store)\n"
            "       svcd import-raw RAW [-o STORE] [--plot N|all] [--scope NAME] [--list]  (another simulator's raw file as a store)\n"
            "       svcd eval STORE TIME [GLOB...] [--from-start]  (real variables at TIME, e.g. 15ns)\n"
            "       svcd diff A B [GLOB...] [options]  (where two runs first differ; svcd diff lists the options)\n"
            "       svcd reindex [--clear] [--image IMAGE] PATH...  (every store under the paths)\n"
            "       svcd index-export PATH... [-o FILE]  (the run fields of the stores under the paths)\n"
            "       svcd index-import FILE    (such fields into the index, where not set)\n"
            "       svcd find                 (runs, newest first; -n N, default 50)\n"
            "       svcd find RUN             (its slices and segments)\n"
            "       svcd find RUN TIME        (the segment of each slice holding TIME)\n"
            "       svcd find --failed [PREFIX]  (failed runs and how to open their waves)\n"
            "       svcd set RUN KEY=VALUE...\n"
            "       svcd status STORE [--raw]   (a running simulation; see svcd help-control)\n"
            "       svcd pause|step|run|continue|seal|stop|wait|select STORE ...\n"
            "       svcd repack [--level N] STORE...  (after a run: zstd N, default 19, long window)\n"
            "       svcd pack [--archive] [--size SIZE] -o IMAGE SRC...  (stores into an ext4 or\n"
            "                 squashfs image, .qcow2 or raw)\n"
            "       svcd mount [--rw] IMAGE|ssh://HOST/PATH|nbd://HOST:PORT/NAME DIR\n"
            "       svcd umount DIR,  svcd mounts,  svcd unpack IMAGE -o DIR\n"
            "       svcd serve [--listen ADDR:PORT | --socket PATH] IMAGE...  (read-only, over NBD)\n"
            "       svcd version\n"
            "The index is at $SVCD_INDEX (unix:/path, host:port), or -x ADDR before the command.\n");
    return 2;
}

/* A message of the library on stderr, as this tool's own: with "svcd: "
 * before it unless it says svcd already ("svcd: ...", "svcd export: ...") */
static void say(const char *msg)
{
    const int own = !strncmp(msg, "svcd", 4) && (msg[4] == ':' || msg[4] == ' ');
    fprintf(stderr, "%s%s\n", own ? "" : "svcd: ", msg);
}

static svcd_store *open_store(const char *dir)
{
    char err[512] = "";
    svcd_store *s = svcd_store_open(dir, err, sizeof err);
    if (!s) say(err);
    return s;
}

/*----------------------------------------------------------------------
 * Control commands (README, Control channel): exit 0 target reached, 1
 * error, 2 usage, 3 not controllable, 4 the run finished first, 5 timeout
 */
enum { CTL_EXIT_OK = 0, CTL_EXIT_ERR = 1, CTL_EXIT_USAGE = 2, CTL_EXIT_NOCTL = 3,
       CTL_EXIT_FINISHED = 4, CTL_EXIT_TIMEOUT = 5 };

static const char *ctl_state_name(uint32_t s)
{
    switch (s) {
    case SVCD_CTL_RUNNING: return "running";
    case SVCD_CTL_PAUSED: return "paused";
    case SVCD_CTL_CLOSED: return "closed";
    default: return "unknown";
    }
}

static const char *ctl_cause_name(uint32_t c)
{
    switch (c) {
    case SVCD_CTL_C_PAUSE: return "pause";
    case SVCD_CTL_C_STEPS: return "steps";
    case SVCD_CTL_C_UNTIL: return "until";
    case SVCD_CTL_C_START: return "start";
    case SVCD_CTL_C_FINISHED: return "finished";
    case SVCD_CTL_C_STOPPED: return "stopped";
    case SVCD_CTL_C_INTERRUPTED: return "interrupted";
    case SVCD_CTL_C_FAILED: return "failed";
    default: return "-";
    }
}

static int64_t ctl_now_ns(void)
{
    struct timespec ts;
    clock_gettime(CLOCK_REALTIME, &ts);
    return (int64_t)ts.tv_sec * 1000000000LL + ts.tv_nsec;
}

static void ctl_fmt(const svcd_ctl_status *st, uint64_t t, char *buf, size_t n)
{
    svcd_time_format(t, st->time_mul, st->time_exp, buf, n);
}

static void ctl_comm(int32_t pid, char *buf, size_t n)
{
    char path[64];
    snprintf(path, sizeof path, "/proc/%ld/comm", (long)pid);
    FILE *f = fopen(path, "r");
    buf[0] = 0;
    if (f) {
        if (!fgets(buf, (int)n, f)) buf[0] = 0;
        fclose(f);
    }
    buf[strcspn(buf, "\n")] = 0;
}

/* A running writer publishes its status on transitions only: how far it
 * has got is in the store (the open segment's t_last, or the last
 * segment's end) */
static void ctl_reached(const char *store, svcd_ctl_status *st)
{
    if (st->state != SVCD_CTL_RUNNING) return;
    char err[512];
    svcd_store *s = svcd_store_open(store, err, sizeof err);
    if (!s) return;
    /* (one look: behind a segment that is still being saved the open
     * one is further on) */
    svcd_unsaved *u = NULL;
    size_t nu = 0;
    if (svcd_store_unsaved(s, &u, &nu) != 0) nu = 0;
    const size_t n = svcd_store_nsegs(s);
    uint64_t t = n ? svcd_store_seg(s, n - 1)->t_last : 0;
    for (size_t i = 0; i < nu; ++i)
        if (u[i].t_last > t) t = u[i].t_last;
    svcd_store_unsaved_free(u, nu);
    if (t > st->t) st->t = t;
    svcd_store_close(s);
}

/* The one-line summary: "paused at 102 ns (until; last step 100 ns, next
 * event 105 ns)", "running (reached 1.204 ms); nvc pid 4242 on HOST",
 * "finished at 2 ms (stopped)".  short_form: no detail. */
static void ctl_line(const svcd_ctl_status *st, int short_form, char *out, size_t n)
{
    char a[48], b[48], c[48];
    if (st->state == SVCD_CTL_PAUSED) {
        ctl_fmt(st, st->t_hold, a, sizeof a);
        if (short_form) {
            snprintf(out, n, "paused at %s", a);
            return;
        }
        ctl_fmt(st, st->t, b, sizeof b);
        ctl_fmt(st, st->t_next, c, sizeof c);
        int last = st->t_hold != st->t, next = st->t_next != SVCD_T_UNKNOWN;
        snprintf(out, n, "paused at %s (%s%s%s%s%s%s)", a, ctl_cause_name(st->cause),
                 last ? "; last step " : "", last ? b : "",
                 next ? (last ? ", next event " : "; next event ") : "", next ? c : "", "");
    } else if (st->state == SVCD_CTL_RUNNING) {
        ctl_fmt(st, st->t, a, sizeof a);
        if (short_form) {
            snprintf(out, n, "running (reached %s)", a);
            return;
        }
        char extra[128] = "";
        if (st->steps_left)
            snprintf(extra, sizeof extra, ", %llu step%s left", (unsigned long long)st->steps_left,
                     st->steps_left == 1 ? "" : "s");
        else if (st->until != SVCD_T_UNKNOWN) {
            ctl_fmt(st, st->until, b, sizeof b);
            snprintf(extra, sizeof extra, ", until %s", b);
        }
        if (st->st_flags & SVCD_CTL_SF_STOPPING)
            snprintf(extra + strlen(extra), sizeof extra - strlen(extra), ", stopping");
        snprintf(out, n, "running (reached %s%s); %s pid %ld on %s%s", a, extra,
                 st->dialect[0] ? st->dialect : "writer", (long)st->pid, st->host,
                 (st->st_flags & SVCD_CTL_SF_LOST) ? "; the viewer that paused it is gone" : "");
    } else if (st->state == SVCD_CTL_CLOSED) {
        ctl_fmt(st, st->t, a, sizeof a);
        if (st->cause == SVCD_CTL_C_FINISHED || short_form)
            snprintf(out, n, "finished at %s", a);
        else
            snprintf(out, n, "finished at %s (%s)", a, ctl_cause_name(st->cause));
    } else {
        snprintf(out, n, "starting");
    }
}

/* reached: as the human status's time (ctl_reached); t stays the page's.
 * nrec: units recorded now */
static void ctl_print_raw(const char *store, const svcd_ctl_status *st, uint32_t nrec)
{
    svcd_ctl_status r = *st;
    ctl_reached(store, &r);
    char tn[32], un[32];
    if (st->t_next == SVCD_T_UNKNOWN) snprintf(tn, sizeof tn, "-");
    else snprintf(tn, sizeof tn, "%llu", (unsigned long long)st->t_next);
    if (st->until == SVCD_T_UNKNOWN) snprintf(un, sizeof un, "-");
    else snprintf(un, sizeof un, "%llu", (unsigned long long)st->until);
    char unit[32];
    if (st->time_mul == 1) snprintf(unit, sizeof unit, "1e%d", (int)st->time_exp);
    else snprintf(unit, sizeof unit, "%ue%d", (unsigned)st->time_mul, (int)st->time_exp);
    printf("state=%s cause=%s t=%llu t_hold=%llu t_next=%s unit=%s pid=%ld host=%s by=%ld "
           "lease=%d recorded=%u/%u pending=%u seq=%llu lost=%d steps_left=%llu until=%s "
           "reached=%llu\n",
           ctl_state_name(st->state), ctl_cause_name(st->cause), (unsigned long long)st->t,
           (unsigned long long)st->t_hold, tn, unit, (long)st->pid, st->host, (long)st->by_pid,
           (st->by_flags & SVCD_CTL_F_LEASE) ? 1 : 0, nrec, st->nunits, st->pending,
           (unsigned long long)st->seq, (st->st_flags & SVCD_CTL_SF_LOST) ? 1 : 0,
           (unsigned long long)st->steps_left, un, (unsigned long long)r.t);
}

/* "recording 118 of 3400 variables (since 96 ns)" */
static void ctl_recording(const svcd_ctl_status *st, uint32_t nrec, const char *indent)
{
    if (!st->nunits) return;
    char since[64] = "";
    if (st->sel_t != SVCD_T_UNKNOWN) {
        char a[48];
        ctl_fmt(st, st->sel_t, a, sizeof a);
        snprintf(since, sizeof since, " (since %s)", a);
    }
    printf("%srecording %u of %u variable%s%s\n", indent, nrec, st->nunits,
           st->nunits == 1 ? "" : "s", since);
}

static void ctl_print_human(const svcd_ctl_status *st, uint32_t nrec)
{
    char line[512];
    ctl_line(st, 0, line, sizeof line);
    printf("%s\n", line);
    if (st->state == SVCD_CTL_RUNNING) ctl_recording(st, nrec, "  ");
    if (st->state != SVCD_CTL_PAUSED) return;
    char who[160], comm[32];
    long ago = (long)((ctl_now_ns() - st->changed_ns) / 1000000000LL);
    if (ago < 0) ago = 0;
    if (st->by_pid > 0) {
        ctl_comm(st->by_pid, comm, sizeof comm);
        /* the sender's name while it lives (a CLI has usually exited) */
        snprintf(who, sizeof who, "paused by %s%spid %ld %ld s ago", comm, comm[0] ? " " : "",
                 (long)st->by_pid, ago);
    } else {
        snprintf(who, sizeof who, "paused by SVCD_PAUSE %ld s ago", ago);
    }
    char hold[96];
    if (st->by_pid > 0 && (st->by_flags & SVCD_CTL_F_LEASE))
        snprintf(hold, sizeof hold, "resumes when pid %ld exits", (long)st->by_pid);
    else
        snprintf(hold, sizeof hold, "stays paused until `svcd run`");
    printf("  %s pid %ld on %s; %s; %s\n", st->dialect[0] ? st->dialect : "writer", (long)st->pid,
           st->host, who, hold);
    ctl_recording(st, nrec, "  ");
}

/* s quoted for a POSIX shell when it needs it */
static void ctl_put_word(FILE *f, const char *s)
{
    int plain = *s != 0;
    for (const char *q = s; *q && plain; ++q)
        plain = (*q >= 'a' && *q <= 'z') || (*q >= 'A' && *q <= 'Z') || (*q >= '0' && *q <= '9')
                || strchr("/._-+=:,@%", *q);
    if (plain) {
        fputs(s, f);
        return;
    }
    fputc('\'', f);
    for (const char *q = s; *q; ++q) {
        if (*q == '\'') fputs("'\\''", f);
        else fputc(*q, f);
    }
    fputc('\'', f);
}

/* "not controllable: ..." for a store that has no usable channel.  For a
 * run on another host, the command to paste: the same command and
 * arguments with the absolute store path, plus --seal for pause, step and
 * run (argv[0] the command, argv[1] the store). */
static int ctl_not_controllable(const char *store, int why, const char *err, int argc,
                                char **argv, int seal, FILE *f)
{
    if (why == SVCD_CTL_REMOTE) {
        svcd_ctl_where w;
        char abs[4096];
        if (!realpath(store, abs)) snprintf(abs, sizeof abs, "%s", store);
        if (svcd_ctl_where_of(store, &w) == 0) {
            const char *cmd = argv[0];
            int run_cmd = !strcmp(cmd, "pause") || !strcmp(cmd, "step") || !strcmp(cmd, "run")
                          || !strcmp(cmd, "continue");
            fprintf(f, "not controllable: the run is on host %s (pid %ld): ssh ", w.host,
                    (long)w.pid);
            ctl_put_word(f, w.host);
            fprintf(f, " svcd %s ", cmd);
            ctl_put_word(f, abs);
            for (int i = 2; i < argc; ++i) {
                fputc(' ', f);
                ctl_put_word(f, argv[i]);
            }
            fprintf(f, "%s\n", run_cmd && !seal ? " --seal" : "");
            return CTL_EXIT_NOCTL;
        }
    }
    fprintf(f, "not controllable: %s\n", err);
    return CTL_EXIT_NOCTL;
}

static int ctl_send_failed(const char *store, const char *what)
{
    if (errno == EROFS)
        fprintf(stderr, "svcd: %s: the run belongs to another user (read-only)\n", store);
    else if (errno == ENOTSUP)
        fprintf(stderr, "svcd: %s: this writer cannot %s\n", store, what);
    else
        fprintf(stderr, "svcd: %s: %s: %s\n", store, what, strerror(errno));
    return CTL_EXIT_ERR;
}

/* After a wait that did not reach its target: the run ended or went */
static int ctl_ended(svcd_ctl *c, const char *store)
{
    svcd_ctl_status st;
    svcd_ctl_status_get(c, &st);
    if (st.state == SVCD_CTL_CLOSED) {
        char line[512];
        ctl_line(&st, 0, line, sizeof line);
        printf("%s\n", line);
        return CTL_EXIT_FINISHED;
    }
    fprintf(stderr, "svcd: %s: the writer (pid %ld) is gone; the store was never closed\n", store,
            (long)st.pid);
    return CTL_EXIT_NOCTL;
}

/* After svcd_ctl_wait() returned 2: another controller's command
 * replaced ours before the run paused for it */
static int ctl_superseded(svcd_ctl *c, const char *store, const char *what)
{
    svcd_ctl_status st;
    svcd_ctl_status_get(c, &st);
    char comm[32] = "", line[512];
    if (st.by_pid > 0) ctl_comm(st.by_pid, comm, sizeof comm);
    ctl_reached(store, &st);
    ctl_line(&st, 1, line, sizeof line);
    fprintf(stderr, "svcd: %s: the %s was superseded by %s%spid %ld's command (%s)\n", store,
            what, comm, comm[0] ? " " : "", (long)st.by_pid, line);
    return CTL_EXIT_ERR;
}

static int ctl_usage(void)
{
    fprintf(stderr,
            "usage: svcd status STORE [--raw]\n"
            "       svcd pause  STORE [--seal] [--timeout S] [--no-wait]\n"
            "       svcd step   STORE [N] [--seal] [--no-wait]\n"
            "       svcd run    STORE [--until T | --for D] [--seal] [--no-wait]  (or continue)\n"
            "       svcd seal   STORE\n"
            "       svcd stop   STORE [--no-wait]\n"
            "       svcd wait   STORE (--paused | --closed) [--timeout S]\n"
            "       svcd select STORE [+GLOB | -GLOB | +all | -all | --all | --none]... [--list]\n"
            "                   [--no-wait]\n"
            "Times: 102ns, 1.5us, or a whole number of the writer's units.\n"
            "select: +GLOB records the variables whose dotted path (or the path without\n"
            "a trailing [range]; for a GLOB without a dot, also the last name) matches\n"
            "GLOB (fnmatch: * crosses dots), -GLOB stops recording them, in order (the\n"
            "last one wins); --list shows + recorded, - not, * changing.  A variable\n"
            "not recorded reads as x (nvc stores).\n");
    return CTL_EXIT_USAGE;
}

static int is_ctl_cmd(const char *s)
{
    return !strcmp(s, "status") || !strcmp(s, "pause") || !strcmp(s, "step") || !strcmp(s, "run")
           || !strcmp(s, "continue") || !strcmp(s, "seal") || !strcmp(s, "stop")
           || !strcmp(s, "wait") || !strcmp(s, "select");
}

/*----------------------------------------------------------------------
 * svcd select
 */
typedef struct sel_name {
    char *path;
    uint32_t var;
} sel_name;

typedef struct sel_names {
    sel_name *v;
    size_t n, cap;
    int oom;
} sel_names;

static void sel_name_cb(void *user, const char *path, uint32_t var, uint32_t handle)
{
    sel_names *ns = (sel_names *)user;
    (void)handle;
    if (ns->n == ns->cap) {
        size_t cap = ns->cap ? 2 * ns->cap : 256;
        sel_name *v = (sel_name *)realloc(ns->v, cap * sizeof *v);
        if (!v) {
            ns->oom = 1;
            return;
        }
        ns->v = v;
        ns->cap = cap;
    }
    if (!(ns->v[ns->n].path = strdup(path))) {
        ns->oom = 1;
        return;
    }
    ns->v[ns->n++].var = var;
}

/* GLOB against the path, or the path without a trailing [range]; a GLOB
 * without a dot also against the last name of the path */
static int sel_match1(const char *glob, const char *path)
{
    if (fnmatch(glob, path, 0) == 0) return 1;
    const size_t n = strlen(path);
    const char *b = strrchr(path, '[');
    if (!n || path[n - 1] != ']' || !b || b == path || (strrchr(path, '.') > b)) return 0;
    char *bare = strndup(path, (size_t)(b - path));
    int m = bare && fnmatch(glob, bare, 0) == 0;
    free(bare);
    return m;
}

static int sel_match(const char *glob, const char *path)
{
    if (sel_match1(glob, path)) return 1;
    if (strchr(glob, '.')) return 0;
    /* the last name: after the last dot outside a [range] */
    const char *leaf = path;
    int depth = 0;
    for (const char *q = path; *q; ++q) {
        if (*q == '[') ++depth;
        else if (*q == ']' && depth) --depth;
        else if (*q == '.' && !depth) leaf = q + 1;
    }
    return leaf != path && sel_match1(glob, leaf);
}

static int ctl_select_main(int argc, char **argv)
{
    const char *store = argv[1];
    int list = 0, nowait = 0, nops = 0;
    for (int i = 2; i < argc; ++i) {
        const char *a = argv[i];
        if (!strcmp(a, "--list")) list = 1;
        else if (!strcmp(a, "--no-wait")) nowait = 1;
        else if (!strcmp(a, "--all") || !strcmp(a, "--none")) ++nops;
        else if ((a[0] == '+' || (a[0] == '-' && a[1] != '-')) && a[1]) ++nops;
        else return ctl_usage();
    }
    int why = 0;
    char err[1024] = "";
    svcd_ctl *c = svcd_ctl_open(store, &why, err, sizeof err);
    if (!c) return ctl_not_controllable(store, why, err, argc, argv, 1, stderr);
    svcd_ctl_status st;
    svcd_ctl_status_get(c, &st);
    int rc = CTL_EXIT_OK;
    sel_names ns = {NULL, 0, 0, 0};
    uint8_t *on = NULL, *off = NULL;
    svcd_store *s = NULL;
    if (!(st.caps & SVCD_CTL_CAP_SELECT) || !st.nunits) {
        fprintf(stderr, "svcd: %s: this writer cannot change what it records\n", store);
        rc = CTL_EXIT_ERR;
        goto done;
    }
    if (st.read_only) {
        fprintf(stderr, "svcd: %s: the run belongs to another user (read-only)\n", store);
        if (nops) {
            rc = CTL_EXIT_ERR;
            goto done;
        }
    }
    if (!(s = svcd_store_open(store, err, sizeof err))
        || svcd_nvc_names(s, sel_name_cb, &ns, err, sizeof err)) {
        fprintf(stderr, "svcd: %s: %s\n", store, err);
        rc = CTL_EXIT_ERR;
        goto done;
    }
    if (ns.oom) {
        fprintf(stderr, "svcd: out of memory\n");
        rc = CTL_EXIT_ERR;
        goto done;
    }
    for (size_t k = 0; k < ns.n; ++k)
        if (ns.v[k].var >= st.nunits) {
            fprintf(stderr, "svcd: %s: the store has more variables than its control page\n",
                    store);
            rc = CTL_EXIT_ERR;
            goto done;
        }
    if (nops) {
        /* what each argument asks for, in order: the last one wins */
        const size_t nb = ((size_t)st.nunits + 7) / 8;
        signed char *act = (signed char *)calloc(st.nunits, 1);
        on = (uint8_t *)calloc(nb, 1);
        off = (uint8_t *)calloc(nb, 1);
        if (!act || !on || !off) {
            free(act);
            fprintf(stderr, "svcd: out of memory\n");
            rc = CTL_EXIT_ERR;
            goto done;
        }
        for (int i = 2; i < argc && rc == CTL_EXIT_OK; ++i) {
            const char *a = argv[i];
            if (!strcmp(a, "--list") || !strcmp(a, "--no-wait")) continue;
            const int plus = !strcmp(a, "--all") || a[0] == '+';
            const char *glob = a[0] == '-' && a[1] == '-' ? "all" : a + 1;
            int hit = 0;
            if (!strcmp(glob, "all")) {
                memset(act, plus ? 1 : -1, st.nunits);
                hit = 1;
            } else {
                for (size_t k = 0; k < ns.n; ++k)
                    if (sel_match(glob, ns.v[k].path)) {
                        act[ns.v[k].var] = (signed char)(plus ? 1 : -1);
                        hit = 1;
                    }
            }
            if (!hit) {
                fprintf(stderr, "svcd: %s: no variable matches '%s'\n", store, glob);
                rc = CTL_EXIT_ERR;
            }
        }
        for (uint32_t u = 0; u < st.nunits; ++u) {
            if (act[u] > 0) on[u / 8] |= (uint8_t)(1u << (u % 8));
            if (act[u] < 0) off[u / 8] |= (uint8_t)(1u << (u % 8));
        }
        free(act);
        if (rc != CTL_EXIT_OK) goto done;
        uint32_t gen = 0;
        if (svcd_ctl_select_masks(c, on, off, &gen)) {
            rc = ctl_send_failed(store, "change what it records");
            goto done;
        }
        if (nowait) {
            printf("selection requested\n");
            goto listing;
        }
        int r = svcd_ctl_wait(c, SVCD_CTL_W_SELECTED, gen, 5000);
        if (r == 1) {
            printf("selection requested; the simulation has not finished a time step in 5 s\n");
            rc = CTL_EXIT_TIMEOUT;
            goto listing;
        } else if (r != 0) {
            rc = ctl_ended(c, store);
            goto done;
        }
    }
    svcd_ctl_status_get(c, &st);
    ctl_recording(&st, svcd_ctl_recorded_count(c), "");
listing:
    if (list)
        for (size_t k = 0; k < ns.n; ++k) {
            const int wnt = svcd_ctl_wanted(c, ns.v[k].var), got = svcd_ctl_recorded(c, ns.v[k].var);
            printf("%c %s\n", wnt != got ? '*' : got ? '+' : '-', ns.v[k].path);
        }
done:
    for (size_t k = 0; k < ns.n; ++k) free(ns.v[k].path);
    free(ns.v);
    free(on);
    free(off);
    if (s) svcd_store_close(s);
    svcd_ctl_close(c);
    return rc;
}

static int ctl_main(int argc, char **argv)
{
    const char *cmd = argv[0];
    if (argc < 2 || argv[1][0] == '-') return ctl_usage();
    if (!strcmp(cmd, "select")) return ctl_select_main(argc, argv);
    const char *store = argv[1];
    int raw = 0, seal = 0, nowait = 0, wpaused = 0, wclosed = 0;
    double timeout_s = -1;
    const char *until_s = NULL, *for_s = NULL;
    uint64_t nsteps = 1;
    int have_n = 0;
    for (int i = 2; i < argc; ++i) {
        const char *a = argv[i];
        if (!strcmp(cmd, "status") && !strcmp(a, "--raw")) raw = 1;
        else if (!strcmp(a, "--seal") && (!strcmp(cmd, "pause") || !strcmp(cmd, "step")
                                          || !strcmp(cmd, "run") || !strcmp(cmd, "continue")))
            seal = 1;
        else if (!strcmp(a, "--no-wait") && strcmp(cmd, "status") && strcmp(cmd, "seal")
                 && strcmp(cmd, "wait"))
            nowait = 1;
        else if (!strcmp(a, "--timeout") && i + 1 < argc
                 && (!strcmp(cmd, "pause") || !strcmp(cmd, "wait"))) {
            char *end;
            timeout_s = strtod(argv[++i], &end);
            if (*end || timeout_s < 0) return ctl_usage();
        } else if (!strcmp(cmd, "wait") && !strcmp(a, "--paused")) wpaused = 1;
        else if (!strcmp(cmd, "wait") && !strcmp(a, "--closed")) wclosed = 1;
        else if ((!strcmp(cmd, "run") || !strcmp(cmd, "continue")) && !strcmp(a, "--until")
                 && i + 1 < argc && !for_s)
            until_s = argv[++i];
        else if ((!strcmp(cmd, "run") || !strcmp(cmd, "continue")) && !strcmp(a, "--for")
                 && i + 1 < argc && !until_s)
            for_s = argv[++i];
        else if (!strcmp(cmd, "step") && !have_n && a[0] >= '0' && a[0] <= '9') {
            char *end;
            nsteps = strtoull(a, &end, 10);
            if (*end || !nsteps) return ctl_usage();
            have_n = 1;
        } else
            return ctl_usage();
    }
    if (!strcmp(cmd, "wait") && wpaused + wclosed != 1) return ctl_usage();
    FILE *nf = !strcmp(cmd, "status") ? stdout : stderr;

    int why = 0;
    char err[1024] = "";
    svcd_ctl *c = svcd_ctl_open(store, &why, err, sizeof err);
    if (!c) return ctl_not_controllable(store, why, err, argc, argv, seal, nf);

    int rc = CTL_EXIT_OK;
    svcd_ctl_status st;
    svcd_ctl_status_get(c, &st);
    char line[512];
    const uint32_t flags = seal ? SVCD_CTL_F_SEAL : 0;
    uint32_t seq = 0;

    if (!strcmp(cmd, "status")) {
        const uint32_t nrec = svcd_ctl_recorded_count(c);
        if (raw) ctl_print_raw(store, &st, nrec);
        else {
            ctl_reached(store, &st);
            ctl_print_human(&st, nrec);
        }
    } else if (!strcmp(cmd, "pause")) {
        if (svcd_ctl_send(c, SVCD_CTL_PAUSE, 0, flags, &seq)) rc = ctl_send_failed(store, "pause");
        else if (nowait) printf("pause requested\n");
        else {
            if (timeout_s < 0) timeout_s = 10;
            int r = svcd_ctl_wait(c, SVCD_CTL_W_PAUSED, seq, (int)(timeout_s * 1000));
            if (r == 0) {
                svcd_ctl_status_get(c, &st);
                ctl_line(&st, 0, line, sizeof line);
                printf("%s\n", line);
            } else if (r == 1) {
                printf("pause requested; the simulation has not finished a time step in %g s\n",
                       timeout_s);
                rc = CTL_EXIT_TIMEOUT;
            } else if (r == 2)
                rc = ctl_superseded(c, store, "pause");
            else
                rc = ctl_ended(c, store);
        }
    } else if (!strcmp(cmd, "step")) {
        if (svcd_ctl_send(c, SVCD_CTL_STEP, nsteps, flags, &seq)) rc = ctl_send_failed(store, "step");
        else if (nowait) printf("step requested\n");
        else {
            int r = svcd_ctl_wait(c, SVCD_CTL_W_PAUSED, seq, -1);
            if (r == 0) {
                svcd_ctl_status_get(c, &st);
                ctl_line(&st, 0, line, sizeof line);
                printf("%s\n", line);
            } else if (r == 2)
                rc = ctl_superseded(c, store, "step");
            else
                rc = ctl_ended(c, store);
        }
    } else if (!strcmp(cmd, "run") || !strcmp(cmd, "continue")) {
        if (until_s || for_s) {
            uint64_t t;
            if (svcd_time_parse(until_s ? until_s : for_s, st.time_mul, st.time_exp, &t)) {
                char unit[48];
                ctl_fmt(&st, 1, unit, sizeof unit);
                fprintf(stderr, "svcd: '%s' is not a time in whole writer units (%s)\n",
                        until_s ? until_s : for_s, unit);
                rc = CTL_EXIT_ERR;
            } else {
                /* While running, the page's t is the last transition's:
                 * count from what the store has reached */
                if (st.state == SVCD_CTL_RUNNING) ctl_reached(store, &st);
                const uint64_t base = st.state == SVCD_CTL_PAUSED ? st.t_hold : st.t;
                if (for_s) t = base + t < base ? SVCD_T_UNKNOWN - 1 : base + t;
                /* "already past" only if the run was there before we asked
                 * (a writer that pauses at its next step after T, like
                 * Verilator at its next dump, overshoots T legitimately) */
                const int past = base >= t && st.state == SVCD_CTL_PAUSED;
                if (svcd_ctl_send(c, SVCD_CTL_UNTIL, t, flags, &seq))
                    rc = ctl_send_failed(store, "run until a time");
                else if (nowait) printf("run until requested\n");
                else {
                    int r = svcd_ctl_wait(c, SVCD_CTL_W_PAUSED, seq, -1);
                    if (r == 0) {
                        svcd_ctl_status_get(c, &st);
                        if (past && st.t_hold > t) {
                            char a[48], b[48];
                            ctl_fmt(&st, st.t_hold, a, sizeof a);
                            ctl_fmt(&st, t, b, sizeof b);
                            printf("paused at %s (already past %s)\n", a, b);
                        } else {
                            ctl_line(&st, 0, line, sizeof line);
                            printf("%s\n", line);
                        }
                    } else if (r == 2)
                        rc = ctl_superseded(c, store, "run until a time");
                    else
                        rc = ctl_ended(c, store);
                }
            }
        } else if (svcd_ctl_send(c, SVCD_CTL_RUN, 0, flags, &seq))
            rc = ctl_send_failed(store, "run");
        else if (nowait) printf("run requested\n");
        else {
            int r = svcd_ctl_wait(c, SVCD_CTL_W_ACK, seq, 5000);
            if (r == 0) {
                svcd_ctl_status_get(c, &st);
                ctl_reached(store, &st);
                ctl_line(&st, 0, line, sizeof line);
                printf("%s\n", line);
            } else if (r == 1) {
                printf("run requested; the simulation has not taken it in within 5 s\n");
                rc = CTL_EXIT_TIMEOUT;
            } else
                rc = ctl_ended(c, store);
        }
    } else if (!strcmp(cmd, "seal")) {
        if (svcd_ctl_seal(c, &seq)) rc = ctl_send_failed(store, "seal");
        else {
            int r = svcd_ctl_wait(c, SVCD_CTL_W_SEALED, seq, 5000);
            if (r == 0) {
                svcd_ctl_status_get(c, &st);
                char a[48];
                ctl_fmt(&st, st.t, a, sizeof a);
                printf("sealed at %s\n", a);
            } else if (r == 1) {
                printf("seal requested; the simulation has not finished a time step in 5 s\n");
                rc = CTL_EXIT_TIMEOUT;
            } else
                rc = ctl_ended(c, store);
        }
    } else if (!strcmp(cmd, "stop")) {
        if (svcd_ctl_send(c, SVCD_CTL_STOP, 0, 0, &seq)) rc = ctl_send_failed(store, "stop");
        else if (nowait) printf("stop requested\n");
        else if (svcd_ctl_wait(c, SVCD_CTL_W_CLOSED, 0, -1) == 0) {
            svcd_ctl_status_get(c, &st);
            ctl_line(&st, 0, line, sizeof line);
            printf("%s\n", line);
        } else
            rc = ctl_ended(c, store);
    } else if (!strcmp(cmd, "wait")) {
        int ms = timeout_s < 0 ? -1 : (int)(timeout_s * 1000);
        int r;
        if (wpaused) {
            /* Paused after whatever command is in force; one that a newer
             * command replaces before it pauses is followed by that one */
            struct timespec t0, t1;
            clock_gettime(CLOCK_MONOTONIC, &t0);
            uint32_t want = st.cmd_seq;
            for (;;) {
                int left = ms;
                if (ms >= 0) {
                    clock_gettime(CLOCK_MONOTONIC, &t1);
                    long el = (long)(t1.tv_sec - t0.tv_sec) * 1000
                              + (t1.tv_nsec - t0.tv_nsec) / 1000000;
                    left = el >= ms ? 0 : (int)(ms - el);
                }
                r = svcd_ctl_wait(c, SVCD_CTL_W_PAUSED, want, left);
                if (r != 2) break;
                svcd_ctl_status_get(c, &st);
                want = st.cmd_seq;
            }
        } else
            r = svcd_ctl_wait(c, SVCD_CTL_W_CLOSED, 0, ms);
        if (r == 0) {
            svcd_ctl_status_get(c, &st);
            ctl_line(&st, 0, line, sizeof line);
            printf("%s\n", line);
        } else if (r == 1) {
            printf("still %s after %g s\n", ctl_state_name(st.state), timeout_s);
            rc = CTL_EXIT_TIMEOUT;
        } else
            rc = ctl_ended(c, store);
    }
    svcd_ctl_close(c);
    return rc;
}

/*----------------------------------------------------------------------
 * Index commands
 */
static svcd_index *open_index(const char *addr)
{
    char err[512] = "";
    svcd_index *ix = svcd_index_open(addr, err, sizeof err);
    if (!ix) say(err[0] ? err : "svcd: no index: set SVCD_INDEX or use -x ADDR");
    return ix;
}

/* Send and keep the replies; NULL (message printed) on failure */
static svcd_ixreply **ask(svcd_index *ix, svcd_ixcmds *c)
{
    char err[512] = "";
    svcd_ixreply **r = NULL;
    if (svcd_index_send(ix, c, &r, 30000, err, sizeof err) != 0) {
        say(err);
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

static const char *reindex_image; /* svcd reindex --image */

static int reindex_tree(svcd_index *ix, const char *p, int *nstores)
{
    if (is_store_dir(p)) {
        char err[512] = "";
        if (svcd_index_reindex_at(ix, p, reindex_image, err, sizeof err) != 0) {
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
            const char *img = svcd_ixreply_field(h, "image");
            const char *wat = svcd_ixreply_field(h, "written_at");
            if (img && *img) {
                /* not there unless the image is mounted */
                struct stat sb;
                if (!path || stat(path, &sb) != 0)
                    printf("  in image %s (svcd mount IMAGE DIR)\n", img);
                else
                    printf("  in image %s\n", img);
            }
            if (wat && *wat) printf("  written at %s\n", wat);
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

/* index-export: "RUN\tFIELD\tVALUE" lines, \t \n \\ escaped, of the runs
 * of the stores under the paths: what `svcd set` put there (result,
 * fail_time, diverge_time, ...) is in no file of the store, so an image
 * carries it beside them */
static void tsv_put(FILE *f, const char *s, size_t n)
{
    for (size_t i = 0; i < n; ++i) {
        const char c = s[i];
        if (c == '\t') fputs("\\t", f);
        else if (c == '\n') fputs("\\n", f);
        else if (c == '\\') fputs("\\\\", f);
        else fputc(c, f);
    }
}

static size_t tsv_get(char *s)
{
    char *o = s;
    for (char *p = s; *p; ++p) {
        if (*p == '\\' && p[1]) {
            ++p;
            *o++ = *p == 't' ? '\t' : *p == 'n' ? '\n' : *p;
        } else
            *o++ = *p;
    }
    *o = 0;
    return (size_t)(o - s);
}

typedef struct run_names {
    char **v;
    size_t n, cap;
} run_names;

static void runs_of_tree(const char *p, run_names *rn)
{
    if (is_store_dir(p)) {
        svcd_ident id;
        svcd_ident_read(p, &id);
        for (size_t i = 0; i < rn->n; ++i)
            if (!strcmp(rn->v[i], id.run)) return;
        if (rn->n == rn->cap) {
            rn->cap = rn->cap ? 2 * rn->cap : 16;
            char **nv = (char **)realloc(rn->v, rn->cap * sizeof *nv);
            if (!nv) return;
            rn->v = nv;
        }
        if ((rn->v[rn->n] = strdup(id.run))) rn->n++;
        return;
    }
    DIR *d = opendir(p);
    if (!d) return;
    struct dirent *e;
    while ((e = readdir(d))) {
        if (e->d_name[0] == '.') continue;
        char q[4200];
        snprintf(q, sizeof q, "%s/%s", p, e->d_name);
        struct stat st;
        if (lstat(q, &st) == 0 && S_ISDIR(st.st_mode)) runs_of_tree(q, rn);
    }
    closedir(d);
}

static int index_export(svcd_index *ix, int argc, char **argv)
{
    const char *out = NULL;
    run_names rn = {NULL, 0, 0};
    int npaths = 0;
    for (int i = 0; i < argc; ++i) {
        if (!strcmp(argv[i], "-o") && i + 1 < argc) out = argv[++i];
        else {
            runs_of_tree(argv[i], &rn);
            ++npaths;
        }
    }
    if (!npaths) return usage();
    FILE *f = out ? fopen(out, "w") : stdout;
    if (!f) {
        fprintf(stderr, "svcd: index-export: %s: %s\n", out, strerror(errno));
        return 1;
    }
    int rc = 0;
    svcd_ixcmds c;
    memset(&c, 0, sizeof c);
    char key[700];
    for (size_t i = 0; i < rn.n; ++i) {
        snprintf(key, sizeof key, "wdb:run:%s", rn.v[i]);
        SVCD_IX(&c, "HGETALL", key);
    }
    svcd_ixreply **r = rn.n ? ask(ix, &c) : NULL;
    if (rn.n && !r) rc = 1;
    for (size_t i = 0; r && i < rn.n; ++i) {
        const svcd_ixreply *h = r[i];
        if (!h || h->type != '*') continue;
        for (size_t j = 0; j + 1 < h->n; j += 2) {
            const svcd_ixreply *k = h->elem[j], *v = h->elem[j + 1];
            if (!k->str || !v->str) continue;
            tsv_put(f, rn.v[i], strlen(rn.v[i]));
            fputc('\t', f);
            tsv_put(f, k->str, k->len);
            fputc('\t', f);
            tsv_put(f, v->str, v->len);
            fputc('\n', f);
        }
    }
    if (r) svcd_ixreplies_free(r, c.n);
    svcd_ix_free(&c);
    for (size_t i = 0; i < rn.n; ++i) free(rn.v[i]);
    free(rn.v);
    if (out && fclose(f) != 0) rc = 1;
    return rc;
}

static int index_import(svcd_index *ix, int argc, char **argv)
{
    if (argc != 1) return usage();
    FILE *f = fopen(argv[0], "r");
    if (!f) {
        fprintf(stderr, "svcd: index-import: %s: %s\n", argv[0], strerror(errno));
        return 1;
    }
    svcd_ixcmds c;
    memset(&c, 0, sizeof c);
    char *line = NULL;
    size_t cap = 0;
    ssize_t len;
    int n = 0, bad = 0;
    while ((len = getline(&line, &cap, f)) > 0) {
        if (line[len - 1] == '\n') line[--len] = 0;
        char *t1 = strchr(line, '\t'), *t2 = t1 ? strchr(t1 + 1, '\t') : NULL;
        if (!t2) {
            if (len) ++bad;
            continue;
        }
        *t1 = *t2 = 0;
        tsv_get(line);
        tsv_get(t1 + 1);
        tsv_get(t2 + 1);
        char key[700];
        snprintf(key, sizeof key, "wdb:run:%s", line);
        /* (what the index has already is newer than the image's) */
        SVCD_IX(&c, "HSETNX", key, t1 + 1, t2 + 1);
        if (!strcmp(t1 + 1, "start")) SVCD_IX(&c, "ZADD", "wdb:runs", "NX", t2 + 1, line);
        ++n;
    }
    free(line);
    fclose(f);
    int rc = 0;
    if (c.n) {
        svcd_ixreply **r = ask(ix, &c);
        if (!r) rc = 1;
        else svcd_ixreplies_free(r, c.n);
    }
    svcd_ix_free(&c);
    if (bad) fprintf(stderr, "svcd: index-import: %d line%s not RUN<TAB>FIELD<TAB>VALUE\n", bad,
                     bad == 1 ? "" : "s");
    if (!rc) printf("imported %d field%s\n", n, n == 1 ? "" : "s");
    return rc || bad ? 1 : 0;
}

static int index_main(const char *addr, int argc, char **argv)
{
    const char *cmd = argv[0];
    svcd_index *ix = open_index(addr);
    if (!ix) return 1;
    int rc;
    if (!strcmp(cmd, "reindex")) {
        int clear = 0, i = 1, n = 0;
        for (; i < argc; ++i) {
            if (!strcmp(argv[i], "--clear")) clear = 1;
            else if (!strcmp(argv[i], "--image") && i + 1 < argc) reindex_image = argv[++i];
            else break;
        }
        if (i >= argc) {
            svcd_index_close(ix);
            return usage();
        }
        char err[512] = "";
        rc = 0;
        if (clear && svcd_index_clear(ix, err, sizeof err) != 0) {
            say(err);
            rc = 1;
        }
        for (; !rc && i < argc; ++i) rc |= reindex_tree(ix, argv[i], &n);
        if (!rc || n) printf("reindexed %d store%s\n", n, n == 1 ? "" : "s");
    } else if (!strcmp(cmd, "find"))
        rc = cmd_find(ix, argc - 1, argv + 1);
    else if (!strcmp(cmd, "index-export"))
        rc = index_export(ix, argc - 1, argv + 1);
    else if (!strcmp(cmd, "index-import"))
        rc = index_import(ix, argc - 1, argv + 1);
    else
        rc = cmd_set(ix, argc - 1, argv + 1);
    svcd_index_close(ix);
    return rc;
}

/* What is not saved yet of a store that is being written, as one look
 * gives it (svcd_store_unsaved; the segments are listed again when the
 * writer has saved some since): the segments sealed and still being
 * saved, and the open one after them.  Everything `svcd info` says of a
 * running store is of one such look. */
typedef struct live_look {
    svcd_unsaved *u;
    size_t n;
    int open; /* the last one is the open segment */
} live_look;

static void look_live(svcd_store *s, live_look *l)
{
    memset(l, 0, sizeof *l);
    if (svcd_store_unsaved(s, &l->u, &l->n) != 0) {
        l->u = NULL;
        l->n = 0;
    }
    l->open = l->n && l->u[l->n - 1].state == SVCD_SEG_OPEN;
}

/* Its time base, if it has one: bytes are committed in a format 2 segment */
static int live_base(const svcd_unsaved *u, svcd_time *base)
{
    return u->committed > 0 && svcd_view_base(u->v, base) == 0;
}

static void print_live(const live_look *l)
{
    for (size_t i = 0; i < l->n; ++i) {
        const svcd_unsaved *u = &l->u[i];
        if (u->state == SVCD_SEG_OPEN)
            printf("open      segment %llu, %llu bytes committed through t %llu (open)\n",
                   (unsigned long long)u->seq, (unsigned long long)u->committed,
                   (unsigned long long)u->t_last);
        else
            printf("sealed    segment %llu, %llu bytes through t %llu (%s)\n",
                   (unsigned long long)u->seq, (unsigned long long)u->committed,
                   (unsigned long long)u->t_last,
                   u->state == SVCD_SEG_SAVING ? "being saved" : "saved");
    }
}

/* info: "units     1 ns x 1 segment, 1 as x 4, 1 ns x 1": runs of equal
 * segment units, in order (after the saved ones' those of the segments
 * that are not saved yet, when they have one); nothing if every segment
 * has the store's unit (or none) */
/* The unit of the store's times: "s", or for a store whose times are not
 * time (a frequency sweep) its axis unit ("Hz"); *name (may be NULL):
 * "time" or the axis name */
static const char *store_axis(svcd_store *s, const char **name)
{
    const char *n = "time", *u = "s";
    if (!strcmp(svcd_store_dialect(s), SVCD_NVC_DIALECT)) (void)svcd_nvc_axis(s, &n, &u);
    if (name) *name = n;
    return u;
}

/* The units an axis is written in, for messages */
static const char *axis_units_hint(const char *unit, char *buf, size_t n)
{
    if (!strcmp(unit, "s")) return "s ms us ns ps fs as zs";
    snprintf(buf, n, "T%s G%s M%s k%s %s m%s u%s ...", unit, unit, unit, unit, unit, unit, unit);
    return buf;
}

static void info_units(svcd_store *s, const live_look *l)
{
    const char *axu = store_axis(s, NULL);
    const size_t nsaved = svcd_store_nsegs(s);
    size_t n = nsaved;
    uint32_t umul = 0;
    int32_t uexp = 0;
    int differ = 0, first = 1;
    uint32_t last_state = 0; /* of the last unsaved one that has a unit */
    const int have_unit = svcd_store_unit(s, &umul, &uexp) == 0;
    int32_t *exps = (int32_t *)calloc(nsaved + l->n + 1, sizeof *exps);
    if (!exps) return;
    for (size_t i = 0; i < nsaved; ++i) exps[i] = svcd_store_seg(s, i)->time_exp;
    for (size_t i = 0; i < l->n; ++i) {
        svcd_time base;
        if (!live_base(&l->u[i], &base)) continue;
        exps[n++] = base.exp;
        last_state = l->u[i].state;
    }
    for (size_t i = 0; i < n; ++i)
        if (exps[i] != SVCD_EXP_NONE && !(have_unit && umul == 1 && exps[i] == uexp)) differ = 1;
    if (!differ) {
        free(exps);
        return;
    }
    printf("units     ");
    for (size_t i = 0; i < n;) {
        const int32_t e = exps[i];
        size_t j = i;
        while (j < n && exps[j] == e) ++j;
        if (!first) printf(", ");
        if (e == SVCD_EXP_NONE)
            printf("none");
        else {
            svcd_time one;
            char unit[64];
            svcd_time_set(&one, 1, 0, e);
            svcd_axis_format(&one, axu, unit, sizeof unit);
            size_t nd = strspn(unit, "0123456789.");
            printf("%.*s %s", (int)nd, unit, unit + nd);
        }
        printf(" x %zu", j - i);
        if (first) printf(" segment%s", j - i == 1 ? "" : "s");
        first = 0;
        i = j;
    }
    printf("%s\n", n == nsaved                    ? ""
                   : last_state == SVCD_SEG_OPEN   ? " (the last is the open one)"
                   : last_state == SVCD_SEG_SAVING ? " (the last is being saved)"
                                                   : " (the last is saved ahead)");
    free(exps);
}

/* After an export: segment files after a missing number are not in it
 * (the segments are 0, 1, ... as far as they are there).  While the run
 * is going that is a moment -- a saver that finished before an earlier
 * one -- and the export is the run so far.  In a store nobody is writing
 * a segment is lost: said, and the exit is 1. */
static int lost_segment(svcd_store *s, const char *dir, const char *cmd)
{
    uint64_t missing = 0;
    svcd_ident id;
    if (!svcd_store_gap(s, &missing)) return 0;
    if (svcd_ident_read(dir, &id) == 0 && !strcmp(id.state, "running")) return 0;
    /* (a run that ended between the two looks has saved them all by now) */
    if (svcd_store_rescan(s) < 0) return 0;
    const size_t after = svcd_store_gap(s, &missing);
    if (!after) return 0;
    fprintf(stderr,
            "svcd: %s: segment %llu is missing: the export ends before it (%zu later segment "
            "file%s not read)\n",
            cmd, (unsigned long long)missing, after, after == 1 ? " is" : "s are");
    return 1;
}

/*----------------------------------------------------------------------
 * svcd eval STORE TIME [GLOB...] [--from-start]: the value of each real
 * variable at TIME.  From the keyframe before the segment holding TIME
 * (svcd_nvc_reals_at), or with --from-start from a replay of the whole
 * store: the same lines, bit for bit.
 *
 * A store that is being written: the bytes committed in its open segment
 * count, and a value is defined up to the time reached; a later TIME is
 * refused (exit 1), nothing is carried on past what the run has done.
 * The same when the run is not finished and its open segment cannot be
 * read from here (another host or user, no cache), and when a segment is
 * missing before one that is there: up to the end of the segments that
 * can be read.  A finished store: a TIME after its end gives the last
 * events, a slope carried on.
 */
typedef struct eval_ctx {
    svcd_time t;
    svcd_nvc_event *ev; /* [handle]: the event in force */
    uint8_t *have;
    size_t n;
    int past; /* --from-start: the replay has passed TIME */
} eval_ctx;

static void eval_event(void *user, const svcd_nvc_event *ev)
{
    eval_ctx *c = (eval_ctx *)user;
    if (c->past || ev->handle >= c->n) return;
    c->ev[ev->handle] = *ev;
    c->have[ev->handle] = 1;
}

static void eval_time(void *user, const svcd_time *t, int kind)
{
    eval_ctx *c = (eval_ctx *)user;
    (void)kind;
    if (svcd_time_cmp(t, &c->t) > 0) c->past = 1;
}

/* A 128-bit count in decimal */
static const char *eval_count(const svcd_time *t, char *buf, size_t n)
{
    char *p = buf + n;
    uint64_t hi = t->hi, lo = t->lo;
    *--p = 0;
    do {
        /* (hi:lo) / 10 by 32-bit limbs */
        uint64_t limb[4] = {hi >> 32, hi & 0xffffffffu, lo >> 32, lo & 0xffffffffu}, r = 0;
        for (int i = 0; i < 4; ++i) {
            const uint64_t x = (r << 32) | limb[i];
            limb[i] = x / 10;
            r = x % 10;
        }
        hi = (limb[0] << 32) | limb[1];
        lo = (limb[2] << 32) | limb[3];
        *--p = (char)('0' + r);
    } while ((hi | lo) && p > buf);
    return p;
}

static int eval_by_handle(const void *a, const void *b)
{
    const sel_name *x = (const sel_name *)a, *y = (const sel_name *)b;
    return x->var < y->var ? -1 : x->var > y->var; /* (var holds the handle here) */
}

static void eval_name_cb(void *user, const char *path, uint32_t var, uint32_t handle)
{
    (void)var;
    sel_name_cb(user, path, handle, handle);
}

/* 1 if the text is a number with an exponent, alone or before a unit
 * ("1e-7", "100e-9s", "1E3ns"): digits and points with a digit among
 * them, e or E, a sign or none, digits, then nothing or letters.  (Not
 * what strtod takes: that is also "inf", "nan" and "0x10".) */
static int eval_has_exponent(const char *s)
{
    const size_t num = strspn(s, "0123456789.");
    const char *p = s + num;
    if (strcspn(s, "0123456789") >= num || (*p != 'e' && *p != 'E')) return 0;
    ++p;
    if (*p == '+' || *p == '-') ++p;
    const size_t digits = strspn(p, "0123456789");
    if (!digits) return 0;
    p += digits;
    while ((*p >= 'a' && *p <= 'z') || (*p >= 'A' && *p <= 'Z')) ++p;
    return !*p;
}

/* Why TIME is not a time, for the message: a number without a unit is
 * the usual slip, one with an exponent the next */
static void eval_bad_time(const char *when, const char *axn, const char *axu)
{
    if (strcmp(axu, "s")) {
        char hint[96];
        fprintf(stderr,
                "svcd: eval: '%s' is not a %s: a decimal number with a unit (%s), e.g. 1k%s, "
                "2.5M%s; 0 needs none\n",
                when, axn, axis_units_hint(axu, hint, sizeof hint), axu, axu);
        return;
    }
    const size_t num = strspn(when, "0123456789.");
    /* "15" could be "15ns": said only if that is a time ("." and "1.2.3"
     * are no better with a unit) */
    char with_unit[80];
    svcd_time t;
    const int unit_helps = num && !when[num] && num + 3 <= sizeof with_unit
                           && snprintf(with_unit, sizeof with_unit, "%sns", when) > 0
                           && svcd_time_parse_exact(with_unit, &t) == 0;
    if (unit_helps)
        fprintf(stderr,
                "svcd: eval: '%s' is not a time: it needs a unit (s ms us ns ps fs as zs), e.g. "
                "%s\n",
                when, with_unit);
    else if (eval_has_exponent(when))
        fprintf(stderr,
                "svcd: eval: '%s' is not a time: a time is a decimal number with a unit (s ms us "
                "ns ps fs as zs) and no exponent, e.g. 100ns, 1.5us, 250as\n",
                when);
    else
        fprintf(stderr,
                "svcd: eval: '%s' is not a time: a decimal number with a unit (s ms us ns ps fs "
                "as zs), e.g. 102ns, 1.5us, 250as; 0 needs none\n",
                when);
}

static int eval_main(svcd_store *s, const char *dir, int argc, char **argv)
{
    char err[512] = "";
    eval_ctx c;
    sel_names ns = {NULL, 0, 0, 0};
    const char *when = NULL;
    int from_start = 0, rc = 1, nglobs = 0, nomatch = 0;
    uint8_t *want = NULL, *match = NULL, *real = NULL; /* per handle; per name; per handle */
    uint32_t records = 0, maxh = 0;
    const char *text;
    size_t tlen, nreal = 0;
    memset(&c, 0, sizeof c);
    for (int i = 3; i < argc; ++i) {
        if (!strcmp(argv[i], "--from-start")) from_start = 1;
        else if (!when) when = argv[i];
        else ++nglobs;
    }
    if (!when) return usage();
    if (strcmp(svcd_store_dialect(s), SVCD_NVC_DIALECT)) {
        fprintf(stderr, "svcd: eval: dialect '%s' has no real events (nvc stores only)\n",
                svcd_store_dialect(s));
        return 1;
    }
    if (svcd_nvc_schema_info(s, &records, NULL, NULL, err, sizeof err)
        || svcd_nvc_vcd_header(s, &text, &tlen, &maxh, err, sizeof err)) {
        say(err);
        return 1;
    }
    if (records != 2) {
        fprintf(stderr,
                "svcd: eval: this store has r1 records: its reals are values at the time steps, "
                "with nothing to work out between them; svcd export-events %s --reals lists "
                "them\n",
                dir);
        return 1;
    }
    const char *axn, *axu = store_axis(s, &axn);
    if (svcd_axis_parse(when, axu, &c.t)) {
        eval_bad_time(when, axn, axu);
        return 1;
    }
    c.n = (size_t)maxh + 1;
    c.ev = (svcd_nvc_event *)calloc(c.n, sizeof *c.ev);
    c.have = (uint8_t *)calloc(c.n, 1);
    real = (uint8_t *)calloc(c.n, 1);
    if (!c.ev || !c.have || !real || svcd_nvc_names(s, eval_name_cb, &ns, err, sizeof err) || ns.oom
        || svcd_nvc_real_handles(s, real, c.n, err, sizeof err)) {
        fprintf(stderr, "svcd: eval: %s\n", *err ? err : "out of memory");
        goto done;
    }
    qsort(ns.v, ns.n, sizeof *ns.v, eval_by_handle);
    for (size_t h = 0; h < c.n; ++h) nreal += real[h];
    if (!nreal) {
        fprintf(stderr, "svcd: eval: this store has no real variables\n");
        goto done;
    }
    /* With GLOBs only the handles of the paths they match are asked for.
     * One that gives no line -- no path matches it, or none that is a
     * real variable -- is said (and the exit is 1): no silence for a
     * mistyped name */
    if (nglobs) {
        if (!(want = (uint8_t *)calloc(c.n, 1)) || !(match = (uint8_t *)calloc(ns.n + 1, 1))) {
            fprintf(stderr, "svcd: eval: out of memory\n");
            goto done;
        }
        for (int a = 3; a < argc; ++a) {
            size_t any = 0, reals = 0;
            if (!strcmp(argv[a], "--from-start") || argv[a] == when) continue;
            for (size_t i = 0; i < ns.n; ++i) {
                if (!sel_match(argv[a], ns.v[i].path)) continue;
                ++any;
                if (ns.v[i].var >= c.n || !real[ns.v[i].var]) continue;
                ++reals;
                match[i] = 1;
                want[ns.v[i].var] = 1;
            }
            if (reals) continue;
            ++nomatch;
            if (any)
                fprintf(stderr,
                        "svcd: eval: '%s' matches no real variable (%zu that %s not real)\n",
                        argv[a], any, any == 1 ? "is" : "are");
            else
                fprintf(stderr, "svcd: eval: no variable matches '%s'\n", argv[a]);
        }
    }
    {
        /* How far the store goes, and whether that is the end of a run.
         * --from-start: the replay of the whole store first, with what
         * is not saved yet as one look gives it, and how far that look
         * goes: the values are of the look that says which times have
         * one */
        svcd_time reached;
        unsigned rf = 0;
        uint64_t missing = 0;
        char at[64], got[64];
        svcd_ident id;
        if (from_start) {
            svcd_nvc_sink k;
            k.time = eval_time;
            k.value = NULL;
            k.event = eval_event;
            k.user = &c;
            if (svcd_nvc_xreplay_live(s, want, want ? c.n : 0, &k, &reached, &rf, err, sizeof err)) {
                say(err);
                goto done;
            }
        } else if (svcd_nvc_reached(s, &reached, &rf, err, sizeof err)) {
            say(err);
            goto done;
        }
        const size_t after = svcd_store_gap(s, &missing);
        const int open = (rf & SVCD_NVC_R_OPEN) != 0;
        const int unfinished = !open && svcd_ident_read(dir, &id) == 0 && !strcmp(id.state, "running");
        svcd_axis_format(&c.t, axu, at, sizeof at);
        svcd_axis_format(&reached, axu, got, sizeof got);
        if ((open || after || unfinished) && (rf & SVCD_NVC_R_NONE)) {
            if (open)
                fprintf(stderr, "svcd: eval: nothing is recorded yet (the run is at its start)\n");
            else if (after)
                fprintf(stderr,
                        "svcd: eval: segment %llu is missing (%zu later segment file%s there): "
                        "nothing can be read\n",
                        (unsigned long long)missing, after, after == 1 ? " is" : "s are");
            else
                fprintf(stderr,
                        "svcd: eval: no segment is saved yet, and the open segment of this run "
                        "cannot be read from here\n");
            goto done;
        }
        if ((open || after || unfinished) && svcd_time_cmp(&c.t, &reached) > 0) {
            if (open)
                fprintf(stderr,
                        "svcd: eval: %s is after the time the run has reached (%s): not known "
                        "yet\n",
                        at, got);
            else if (after)
                fprintf(stderr,
                        "svcd: eval: %s is after the end of segment %llu (%s), and segment %llu "
                        "is missing (%zu later segment file%s there)\n",
                        at, (unsigned long long)(missing - 1), got, (unsigned long long)missing,
                        after, after == 1 ? " is" : "s are");
            else
                fprintf(stderr,
                        "svcd: eval: %s is after the end of the last saved segment (%s); the run "
                        "is not finished and its open segment cannot be read from here\n",
                        at, got);
            goto done;
        }
    }
    if (!from_start
        && svcd_nvc_reals_at(s, &c.t, want, want ? c.n : 0, eval_event, &c, err, sizeof err)) {
        say(err);
        goto done;
    }
    /* One line per path of a real variable, in handle order */
    for (size_t i = 0; i < ns.n; ++i) {
        const uint32_t h = ns.v[i].var;
        if (h >= c.n || !c.have[h]) continue;
        if (match && !match[i]) continue;
        const svcd_nvc_event *ev = &c.ev[h];
        if (ev->flags & SVCD_NVC_EV_UNRECORDED) {
            printf("%s %016llx nan U\n", ns.v[i].path, (unsigned long long)SVCD_NVC_NAN_UNRECORDED);
            continue;
        }
        const int has_slope = (ev->flags & SVCD_NVC_EV_SLOPE) != 0;
        const double v = svcd_analog_eval(ev->level, ev->slope, has_slope, &c.t, &ev->t_event);
        uint64_t bits;
        char g[40];
        memcpy(&bits, &v, 8);
        /* (one spelling for every NaN: its bits are in the hex) */
        if ((bits & UINT64_C(0x7fffffffffffffff)) > UINT64_C(0x7ff0000000000000))
            snprintf(g, sizeof g, "nan");
        else
            snprintf(g, sizeof g, "%.17g", v);
        if (has_slope) {
            svcd_time te = ev->t_event;
            char num[64];
            svcd_time_canon(&te);
            printf("%s %016llx %s S %s %d\n", ns.v[i].path, (unsigned long long)bits, g,
                   eval_count(&te, num, sizeof num), (int)te.exp);
        } else
            printf("%s %016llx %s L\n", ns.v[i].path, (unsigned long long)bits, g);
    }
    rc = nomatch ? 1 : 0;

done:
    for (size_t i = 0; i < ns.n; ++i) free(ns.v[i].path);
    free(ns.v);
    free(c.ev);
    free(c.have);
    free(want);
    free(match);
    free(real);
    return rc;
}

/*----------------------------------------------------------------------
 * svcd import-raw RAW: another simulator's raw file as a store
 * (svcd_spice_import).  Exit 0, 1: not imported, 2: usage.
 */
static int import_one(const char *raw, const char *out, int plot, const char *scope, int of)
{
    char err[512] = "";
    struct stat sb;
    if (lstat(out, &sb) == 0) {
        fprintf(stderr, "svcd: import-raw: %s is there already (remove it, or -o another)\n", out);
        return 1;
    }
    svcd_spice_import_info in;
    if (svcd_spice_import(raw, out, plot, scope, &in, err, sizeof err) < 0) {
        fprintf(stderr, "svcd: import-raw: %s\n", err);
        return 1;
    }
    printf("%s: plot %d of %d of %s (%s, %s): %zu variable%s, %llu point%s, scope %s%s\n", out,
           in.plot, in.plots, raw, in.plotname, in.dialect, in.nvars, in.nvars == 1 ? "" : "s",
           in.points, in.points == 1 ? "" : "s", in.scope,
           in.truncated ? " (cut short: fewer points than its header says)" : "");
    if (of > 1 && plot == 1)
        printf("(%d plots: svcd import-raw %s --list; --plot N or --plot all)\n", of, raw);
    return 0;
}

static int import_main(int argc, char **argv)
{
    const char *raw = NULL, *out = NULL, *which = NULL, *scope = NULL;
    int list = 0;
    for (int i = 2; i < argc; ++i) {
        if (!strcmp(argv[i], "-o") && i + 1 < argc) out = argv[++i];
        else if (!strcmp(argv[i], "--plot") && i + 1 < argc) which = argv[++i];
        else if (!strcmp(argv[i], "--list")) list = 1;
        else if (!strcmp(argv[i], "--scope") && i + 1 < argc) scope = argv[++i];
        else if (argv[i][0] == '-' || raw) return usage();
        else raw = argv[i];
    }
    if (!raw) return usage();
    char err[512] = "";
    svcd_spice_import_info in;
    if (svcd_spice_import(raw, NULL, 0, NULL, &in, err, sizeof err) < 0) {
        fprintf(stderr, "svcd: import-raw: %s\n", err);
        return 1;
    }
    const int plots = in.plots;
    if (list) {
        printf("%s: %s, %d plot%s\n", raw, in.dialect, plots, plots == 1 ? "" : "s");
        for (int k = 1; k <= plots; ++k) {
            if (svcd_spice_import(raw, NULL, k, NULL, &in, err, sizeof err) < 0) {
                fprintf(stderr, "svcd: import-raw: %s\n", err);
                return 1;
            }
            printf("  %d  %-8s %s: %zu variable%s, %llu point%s%s%s\n", k, in.scope, in.plotname,
                   in.nvars, in.nvars == 1 ? "" : "s", in.points, in.points == 1 ? "" : "s",
                   in.complex ? ", complex" : "", in.truncated ? " (cut short)" : "");
        }
        return 0;
    }
    /* where: -o, else the raw file's name, .raw made .svcd */
    char base[4096];
    snprintf(base, sizeof base, "%s", out ? out : raw);
    size_t bl = strlen(base);
    const char *drop = out ? ".svcd" : ".raw";
    if (bl > strlen(drop) && !strcasecmp(base + bl - strlen(drop), drop)) base[bl - strlen(drop)] = 0;
    if (scope && (!*scope || strpbrk(scope, ". \t"))) {
        fprintf(stderr, "svcd: import-raw: --scope wants a name (no dots or spaces), not '%s'\n", scope);
        return 2;
    }
    if (which && !strcmp(which, "all")) {
        if (scope) {
            fprintf(stderr, "svcd: import-raw: --scope is for one plot (--plot all names each its own)\n");
            return 2;
        }
        int rc = 0;
        for (int k = 1; k <= plots && !rc; ++k) {
            if (svcd_spice_import(raw, NULL, k, NULL, &in, err, sizeof err) < 0) {
                fprintf(stderr, "svcd: import-raw: %s\n", err);
                return 1;
            }
            char path[4200];
            snprintf(path, sizeof path, "%s.%s.svcd", base, in.scope);
            rc = import_one(raw, path, k, NULL, 1);
        }
        return rc;
    }
    int plot = 1;
    if (which) {
        char *e;
        long k = strtol(which, &e, 10);
        if (*e || k < 1 || k > plots) {
            fprintf(stderr, "svcd: import-raw: %s has %d plot%s, not a plot %s\n", raw, plots,
                    plots == 1 ? "" : "s", which);
            return 2;
        }
        plot = (int)k;
    }
    char path[4200];
    snprintf(path, sizeof path, "%s.svcd", base);
    return import_one(raw, out ? out : path, plot, scope, which ? 1 : plots);
}

/*----------------------------------------------------------------------
 * svcd diff A B: the first divergence (svcd_diff.h).  Exit 0: the runs
 * agree, 1: they differ, 2: trouble (as diff(1)).
 */
typedef struct diff_out {
    const char *a, *b;
    const char *axu; /* the unit of the stores' times ("s", "Hz") */
    int quiet;
    char first_path[512], first_time[64];
    int have_first;
    char with[2048]; /* B and the options for Surfer's diff_with */
} diff_out;

/* Adds ' ARG' to Surfer's diff_with (false: no room, or a word Surfer
 * cannot be given: its commands are split at spaces, and the command is
 * printed in single quotes) */
static int diff_with_add(diff_out *d, const char *arg)
{
    size_t n = strlen(d->with);
    if (!*arg || strpbrk(arg, " \t\n'") || n + 1 + strlen(arg) + 1 > sizeof d->with) return 0;
    snprintf(d->with + n, sizeof d->with - n, "%s%s", n ? " " : "", arg);
    return 1;
}

static void diff_hit(void *user, const svcd_diff_hit *h)
{
    diff_out *d = (diff_out *)user;
    char t[64];
    if (h->what == SVCD_DIFF_VALUE && !d->have_first) {
        svcd_axis_format(&h->t, d->axu, d->first_time, sizeof d->first_time);
        snprintf(d->first_path, sizeof d->first_path, "%s", h->path);
        d->have_first = 1;
    }
    if (d->quiet) return;
    switch (h->what) {
    case SVCD_DIFF_ONLY_A: printf("only in A: %s\n", h->path); break;
    case SVCD_DIFF_ONLY_B: printf("only in B: %s\n", h->path); break;
    case SVCD_DIFF_KIND:
        printf("kind: %s is %s in A, %s in B\n", h->path, h->a, h->b);
        break;
    case SVCD_DIFF_END:
        svcd_axis_format(&h->t, d->axu, t, sizeof t);
        printf("%s  (end)  A ends at %s, B at %s\n", t, h->a, h->b);
        break;
    default:
        svcd_axis_format(&h->t, d->axu, t, sizeof t);
        printf("%s%s  %s  A=%s  B=%s\n", h->estimated ? "~" : "", t, h->path, h->a, h->b);
    }
}

typedef struct diff_globs {
    char **v;
    int n;
} diff_globs;

static int diff_want(void *user, const char *path)
{
    const diff_globs *g = (const diff_globs *)user;
    for (int i = 0; i < g->n; ++i)
        if (sel_match(g->v[i], path)) return 1;
    return 0;
}

static int diff_usage(void)
{
    fprintf(stderr,
            "usage: svcd diff A B [GLOB...] [--abstol X] [--reltol X] [--ttol TIME]\n"
            "                 [--start TIME] [--end TIME] [--map A_PREFIX=B_PREFIX] [--all]\n"
            "                 [--common] [--min-span TIME] [--floor-dbc DB] [-q] [--record RUN]\n"
            "  The first time the runs in stores A and B differ: a signal's value (a real by\n"
            "  more than abstol + reltol*|value|; ttol: an edge or a ramp moved by up to TIME is\n"
            "  no difference), or where they end.  GLOBs: the signals compared (default: all).\n"
            "  --all: the first divergence of every signal.  --common: paths in one store only\n"
            "  are not a difference.  --map: A's paths under A_PREFIX are B's under B_PREFIX\n"
            "  (runs of two tops).  --min-span: a divergence counts once it lasts TIME (spikes\n"
            "  are not differences; said where it began).  --floor-dbc: in spectra (NAME[k].re/.im,\n"
            "  .i/.q), a line more than -DB dB under the spectrum's peak in both runs is noise\n"
            "  and not compared (e.g. -80).  -q: no output.  --record RUN: diverge_time and\n"
            "  diverge_signal of RUN in the index.  Exit 0: no difference, 1: differ, 2: trouble.\n");
    return 2;
}

static int diff_time_arg(const char *s, const char *axu, svcd_time *t)
{
    if (svcd_axis_parse(s, axu, t) == 0) return 0;
    if (strcmp(axu, "s"))
        fprintf(stderr, "svcd: diff: '%s' is not a %s value (a number and a unit: 1k%s, 2.5M%s, 0)\n",
                s, axu, axu, axu);
    else
        fprintf(stderr, "svcd: diff: '%s' is not a time (a number and a unit: 10ns, 1.5us, 0)\n",
                s);
    return -1;
}

static int diff_num_arg(const char *opt, const char *s, double *v)
{
    char *end;
    *v = strtod(s, &end);
    if (end != s && !*end && *v >= 0) return 0;
    fprintf(stderr, "svcd: diff: %s wants a number >= 0, not '%s'\n", opt, s);
    return -1;
}

static int diff_main(int argc, char **argv)
{
    svcd_diff_opts o;
    diff_globs g = {NULL, 0};
    diff_out d;
    const char *record = NULL, *ttol = NULL, *start = NULL, *end = NULL, *span = NULL;
    char err[512] = "";
    svcd_diff_opts_default(&o);
    memset(&d, 0, sizeof d);
    if (argc < 4) return diff_usage();
    d.a = argv[2];
    d.b = argv[3];
    int with_ok = diff_with_add(&d, d.b);
    if (!(g.v = (char **)calloc((size_t)argc, sizeof *g.v))) return 2;
    for (int i = 4; i < argc; ++i) {
        const char *a = argv[i];
        const int more = i + 1 < argc;
        int bad = 0;
        if (!strcmp(a, "--all")) o.all = 1;
        else if (!strcmp(a, "--common")) o.common = 1;
        else if (!strcmp(a, "-q")) d.quiet = 1;
        else if (!strcmp(a, "--abstol") && more) bad = diff_num_arg(a, argv[++i], &o.abstol);
        else if (!strcmp(a, "--reltol") && more) bad = diff_num_arg(a, argv[++i], &o.reltol);
        else if (!strcmp(a, "--ttol") && more) ttol = argv[++i];
        else if (!strcmp(a, "--start") && more) start = argv[++i];
        else if (!strcmp(a, "--end") && more) end = argv[++i];
        else if (!strcmp(a, "--min-span") && more) span = argv[++i];
        else if (!strcmp(a, "--floor-dbc") && more) {
            char *e;
            o.floor_dbc = strtod(argv[++i], &e);
            if (e == argv[i] || *e || !(o.floor_dbc <= 0) || o.floor_dbc < -400) {
                fprintf(stderr, "svcd: diff: --floor-dbc wants dB below the peak (0 to -400), not '%s'\n",
                        argv[i]);
                bad = -1;
            }
            o.has_floor = 1;
        }
        else if (!strcmp(a, "--record") && more) record = argv[++i];
        else if (!strcmp(a, "--map") && more) {
            char *eq = strchr(argv[++i], '=');
            if (!eq || eq == argv[i] || !eq[1]) {
                fprintf(stderr, "svcd: diff: --map wants A_PREFIX=B_PREFIX, not '%s'\n", argv[i]);
                bad = -1;
            } else {
                *eq = 0;
                o.map_a = argv[i];
                o.map_b = eq + 1;
            }
        }
        else if (a[0] == '-' && a[1]) {
            free(g.v);
            return diff_usage();
        } else g.v[g.n++] = argv[i];
        if (bad) {
            free(g.v);
            return 2;
        }
    }
    /* what Surfer is given: the options, but -q, --all and --record
     * (Surfer finds every difference; it records nothing) */
    for (int i = 4; i < argc && with_ok; ++i) {
        const char *a = argv[i];
        if (!strcmp(a, "-q") || !strcmp(a, "--all")) continue;
        if (!strcmp(a, "--record")) {
            ++i;
            continue;
        }
        if (!strcmp(a, "--map")) {
            char m[512];
            snprintf(m, sizeof m, "%s=%s", o.map_a, o.map_b);
            with_ok = diff_with_add(&d, a) && diff_with_add(&d, m);
            ++i;
            continue;
        }
        with_ok = diff_with_add(&d, a);
    }
    if (!with_ok) d.with[0] = 0;
    if (g.n) {
        o.want = diff_want;
        o.want_user = &g;
    }
    svcd_store *sa = open_store(d.a), *sb = sa ? open_store(d.b) : NULL;
    if (!sa || !sb) {
        if (sa) svcd_store_close(sa);
        free(g.v);
        return 2;
    }
    /* times in the unit of A's axis (svcd_diff says if B's is another) */
    d.axu = store_axis(sa, NULL);
    if ((ttol && diff_time_arg(ttol, d.axu, &o.ttol)) || (start && diff_time_arg(start, d.axu, &o.start))
        || (end && diff_time_arg(end, d.axu, &o.end))
        || (span && diff_time_arg(span, d.axu, &o.min_span))) {
        svcd_store_close(sa);
        svcd_store_close(sb);
        free(g.v);
        return 2;
    }
    o.has_start = start != NULL;
    o.has_end = end != NULL;
    svcd_diff_stats st;
    const int n = svcd_diff(sa, sb, &o, diff_hit, &d, &st, err, sizeof err);
    int rc = n < 0 ? 2 : n > 0 ? 1 : 0;
    if (n < 0) say(err);
    else if (!d.quiet) {
        char through[64];
        svcd_axis_format(&st.through, d.axu, through, sizeof through);
        if (d.have_first && strcmp(d.axu, "s")) {
            /* A sweep: its curves in the spectrum pane (Surfer's cursor
             * is a time); the column is the raw variable, without the
             * scope and re()/im() */
            const char *v = strrchr(d.first_path, '.');
            v = v ? v + 1 : d.first_path;
            size_t vl = strlen(v);
            if (vl > 4 && (!strncmp(v, "re(", 3) || !strncmp(v, "im(", 3)) && v[vl - 1] == ')') {
                v += 3;
                vl -= 4;
            }
            printf("open: surfer %s -C 'spectrum_table_add %s; spectrum_column_add %s %.*s'\n",
                   d.a, d.a, d.a, (int)vl, v);
        } else if (d.have_first && d.with[0] && !strpbrk(d.a, " \t\n'"))
            /* both runs, the differences in a pane, the cursor at the first */
            printf("open: surfer %s -C 'diff_with %s'\n", d.a, d.with);
        else if (d.have_first)
            printf("open: surfer %s -C 'variable_add %s; cursor_set %s'\n", d.a, d.first_path,
                   d.first_time);
        else if (!n)
            printf("no difference: %llu signal%s compared to %s\n",
                   (unsigned long long)st.compared, st.compared == 1 ? "" : "s", through);
        if (!st.compared && g.n)
            fprintf(stderr, "svcd: diff: no signal of both stores matches the globs given\n");
        else if (!st.compared && st.names_a && st.names_b && !o.map_a) {
            /* Runs of two tops: say how to pair them */
            char ta[256], tb[256];
            snprintf(ta, sizeof ta, "%s", st.first_a);
            snprintf(tb, sizeof tb, "%s", st.first_b);
            ta[strcspn(ta, ".[")] = 0;
            tb[strcspn(tb, ".[")] = 0;
            fprintf(stderr,
                    "svcd: diff: no path is in both stores (A: %s..., B: %s...); "
                    "--map %s=%s compares A's %s with B's %s\n",
                    st.first_a, st.first_b, ta, tb, ta, tb);
        }
    }
    {
        /* A store still being written is compared as far as it is saved */
        svcd_store *both[2] = {sa, sb};
        for (int k = 0; k < 2 && n >= 0; ++k) {
            svcd_time t;
            unsigned f = 0;
            if (svcd_nvc_reached(both[k], &t, &f, NULL, 0) == 0 && (f & SVCD_NVC_R_OPEN))
                fprintf(stderr,
                        "svcd: diff: %s is still being written: compared as far as it is saved\n",
                        k ? d.b : d.a);
        }
    }
    if (record && n >= 0) {
        char kt[600], ks[600];
        char *av[3];
        av[0] = (char *)record;
        if (d.have_first) {
            snprintf(kt, sizeof kt, "diverge_time=%s", d.first_time);
            snprintf(ks, sizeof ks, "diverge_signal=%s", d.first_path);
        } else {
            snprintf(kt, sizeof kt, "diverge_time=%s", n ? "end" : "none");
            snprintf(ks, sizeof ks, "diverge_signal=");
        }
        av[1] = kt;
        av[2] = ks;
        svcd_index *ix = open_index(NULL);
        if (!ix || cmd_set(ix, 3, av)) rc = 2;
        if (ix) svcd_index_close(ix);
    }
    svcd_store_close(sa);
    svcd_store_close(sb);
    free(g.v);
    return rc;
}

/*----------------------------------------------------------------------
 * svcd repack [--level N] STORE...
 */
static int repack_main(int argc, char **argv)
{
    int level = 19, n = 0, rc = 0;
    for (int i = 2; i < argc; ++i) {
        if (!strcmp(argv[i], "--level") && i + 1 < argc) {
            char *end;
            long l = strtol(argv[++i], &end, 10);
            if (*end || l < 1 || l > 22) {
                fprintf(stderr, "svcd: repack: --level wants 1 .. 22, not '%s'\n", argv[i]);
                return 2;
            }
            level = (int)l;
            continue;
        }
        if (argv[i][0] == '-') return usage();
        ++n;
        char err[512] = "";
        svcd_repack_stats st;
        if (svcd_store_repack(argv[i], level, &st, err, sizeof err) != 0) {
            say(err);
            rc = 1;
        }
        if (st.segments)
            printf("%s: %llu segment%s, %llu -> %llu bytes (%.2fx)\n", argv[i],
                   (unsigned long long)st.segments, st.segments == 1 ? "" : "s",
                   (unsigned long long)st.before, (unsigned long long)st.after,
                   st.after ? (double)st.before / (double)st.after : 0.0);
        else if (!rc)
            printf("%s: no saved segments\n", argv[i]);
        /* the index has the segments' sizes */
        if (st.segments && getenv("SVCD_INDEX") && *getenv("SVCD_INDEX")) {
            svcd_index *ix = svcd_index_open(NULL, err, sizeof err);
            if (ix) {
                if (svcd_index_reindex(ix, argv[i], err, sizeof err) != 0)
                    fprintf(stderr, "svcd: repack: %s: index not updated: %s\n", argv[i], err);
                svcd_index_close(ix);
            }
        }
    }
    return n ? rc : usage();
}

/*----------------------------------------------------------------------
 * Images: pack, mount, umount, mounts, unpack, serve are tools/svcd-image,
 * a shell script (they drive mke2fs, mksquashfs, qemu-img,
 * qemu-storage-daemon, fuse2fs and squashfuse).  It is looked for in
 * $SVCD_IMAGE, beside this program, then on PATH.
 */
static int is_image_cmd(const char *c)
{
    static const char *const cmds[] = {"pack", "mount", "umount", "mounts", "unpack", "serve"};
    for (size_t i = 0; i < sizeof cmds / sizeof cmds[0]; ++i)
        if (!strcmp(c, cmds[i])) return 1;
    return 0;
}

static int image_main(char **argv)
{
    char path[4200];
    const char *env = getenv("SVCD_IMAGE");
    if (env && *env) snprintf(path, sizeof path, "%s", env);
    else {
        ssize_t n = readlink("/proc/self/exe", path, sizeof path - 32);
        path[n > 0 ? n : 0] = 0;
        char *slash = strrchr(path, '/');
        if (slash) strcpy(slash + 1, "svcd-image");
        if (!slash || access(path, X_OK) != 0) snprintf(path, sizeof path, "svcd-image");
    }
    /* svcd-image finds this program as $SVCD (for reindex, repack) */
    char self[4200];
    ssize_t n = readlink("/proc/self/exe", self, sizeof self - 1);
    if (n > 0) {
        self[n] = 0;
        setenv("SVCD", self, 0);
    }
    argv[0] = path;
    execvp(path, argv);
    fprintf(stderr, "svcd: %s: cannot run svcd-image (%s): %s\n", argv[1], path, strerror(errno));
    return 2;
}

int main(int argc, char **argv)
{
    if (argc >= 2 && !strcmp(argv[1], "version")) {
        printf("svcd (Super-VCD) format %d (reads %d-%d; nvc records r1-r2)\n", SVCD_FORMAT_VERSION,
               SVCD_FORMAT_MIN, SVCD_FORMAT_VERSION);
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
                         || !strcmp(argv[a], "set") || !strcmp(argv[a], "index-export")
                         || !strcmp(argv[a], "index-import")))
            return index_main(addr, argc - a, argv + a);
        if (a != 1) return usage();
    }
    if (argc >= 2 && !strcmp(argv[1], "help-control")) {
        ctl_usage();
        return 0;
    }
    if (argc >= 2 && !strcmp(argv[1], "diff")) return diff_main(argc, argv);
    if (argc >= 2 && !strcmp(argv[1], "import-raw")) return import_main(argc, argv);
    if (argc >= 2 && !strcmp(argv[1], "repack")) return repack_main(argc, argv);
    if (argc >= 2 && is_image_cmd(argv[1])) return image_main(argv);
    if (argc >= 2 && is_ctl_cmd(argv[1])) return ctl_main(argc - 1, argv + 1);
    if (argc < 3) return usage();
    const char *cmd = argv[1], *dir = argv[2];
    char err[512] = "";
    svcd_store *s = open_store(dir);
    if (!s) return 1;
    int rc = 0;
    if (!strcmp(cmd, "info")) {
        uint64_t raw = 0, stored = 0, files = 0;
        const int is_nvc = !strcmp(svcd_store_dialect(s), SVCD_NVC_DIALECT);
        svcd_nvc_counts nvc_reals;
        memset(&nvc_reals, 0, sizeof nvc_reals);
        /* A store that is being written: what is not saved yet -- the
         * segments being saved, what is committed in the open one -- is
         * part of what the store holds now (the look lists the segments
         * again if the writer has saved some meanwhile).  One look for
         * every line below. */
        live_look op;
        look_live(s, &op);
        size_t n = svcd_store_nsegs(s);
        for (size_t i = 0; i < n; ++i) {
            const svcd_seg_info *g = svcd_store_seg(s, i);
            raw += g->log_raw + g->kf_raw;
            stored += g->log_stored + g->kf_stored;
            files += g->file_bytes;
        }
        printf("dialect   %s\n", svcd_store_dialect(s));
        {
            /* The store format, and for the nvc dialect its records (the
             * Verilator dialect has one layout in every format) */
            uint32_t records = 0, umul;
            int32_t uexp;
            if (is_nvc && svcd_nvc_schema_info(s, &records, NULL, NULL, NULL, 0) != 0) records = 0;
            if (records)
                printf("format    %d, records r%u\n", svcd_store_format(s), records);
            else
                printf("format    %d\n", svcd_store_format(s));
            const char *axn, *axu = store_axis(s, &axn);
            if (strcmp(axu, "s")) printf("axis      %s (%s)\n", axn, axu);
            if (svcd_store_unit(s, &umul, &uexp) == 0) {
                /* "1 ns", "10 ps", "250 as": exact, down to zs ("1 uHz" on
                 * a frequency axis) */
                svcd_time one;
                char unit[64];
                svcd_time_from_units(&one, 1, umul, uexp);
                svcd_axis_format(&one, axu, unit, sizeof unit);
                size_t nd = strspn(unit, "0123456789.");
                printf("unit      %.*s %s\n", (int)nd, unit, unit + nd);
            }
        }
        svcd_ident id;
        if (svcd_ident_read(dir, &id) == 0) {
            /* a writer that never finished and whose process is gone (on
             * this host): dead, as the index says */
            char host[256] = "";
            gethostname(host, sizeof host - 1);
            if (!strcmp(id.state, "running") && !strcmp(host, id.host) && id.pid > 0
                && kill((pid_t)id.pid, 0) != 0 && errno == ESRCH)
                snprintf(id.state, sizeof id.state, "dead");
            printf("run       %s, slice %s (%s, pid %lld on %s)\n", id.run, id.slice, id.state,
                   id.pid, id.host);
        }
        printf("segments  %zu\n", n);
        {
            /* Segment files after a number that has none are not segments
             * (index i is segment i): saved ahead by a writer whose savers
             * finish out of order, or left behind by a lost segment.  The
             * ones the look has (after a segment that is being saved) are
             * read: they are in its lines */
            uint64_t missing = 0;
            size_t after = svcd_store_gap(s, &missing), ahead = 0;
            for (size_t i = 0; i < op.n; ++i) ahead += op.u[i].state == SVCD_SEG_SAVED;
            if (after > ahead)
                printf("gap       no segment %llu: %zu segment file%s after it %s not read "
                       "(svcd check)\n",
                       (unsigned long long)missing, after, after == 1 ? "" : "s",
                       after == 1 ? "is" : "are");
        }
        print_live(&op);
        {
            /* The first unsaved segment that has a time base (bytes
             * committed, format 2) */
            svcd_time ubase;
            int have_ubase = 0;
            for (size_t i = 0; i < op.n && !have_ubase; ++i) have_ubase = live_base(&op.u[i], &ubase);
            if (n || have_ubase) {
                /* Store units; with segment time bases also exact: the
                 * first base .. the time reached (at the last seal, or as
                 * far as the unsaved segments of the look say: both ends
                 * of the line are of that one look) */
                uint32_t umul = 0;
                int32_t uexp = 0;
                const svcd_seg_info *g0 = n ? svcd_store_seg(s, 0) : NULL;
                const int unit = svcd_store_unit(s, &umul, &uexp) == 0;
                svcd_time t0, t1;
                unsigned rf = 0;
                uint64_t first = g0 ? g0->t_first : 0,
                         last = n ? svcd_store_seg(s, n - 1)->t_last : 0;
                const int based = g0 ? g0->time_exp != SVCD_EXP_NONE : 1;
                if (g0)
                    svcd_time_set(&t0, g0->base_lo, g0->base_hi, g0->time_exp);
                else
                    t0 = ubase;
                if (!g0 && unit) first = svcd_time_to_units(&t0, umul, uexp, NULL);
                for (size_t i = 0; i < op.n; ++i)
                    if (op.u[i].t_last > last) last = op.u[i].t_last;
                if (g0 || unit) {
                    const int exact = based && is_nvc
                                      && svcd_nvc_reached_at(s, op.u, op.n, &t1, &rf, NULL, 0) == 0
                                      && !(rf & SVCD_NVC_R_NONE);
                    /* (the end in store units is the exact one's floor:
                     * a writer stores an open segment's bytes before its
                     * time, so a look can have a step's bytes and not yet
                     * its time) */
                    if (exact && unit) last = svcd_time_to_units(&t1, umul, uexp, NULL);
                    const char *axn, *axu = store_axis(s, &axn);
                    printf("%-9.9s %llu .. %llu", axn, (unsigned long long)first,
                           (unsigned long long)last);
                    if (exact) {
                        char a[64], b[64];
                        svcd_axis_format(&t0, axu, a, sizeof a);
                        svcd_axis_format(&t1, axu, b, sizeof b);
                        printf("  (%s .. %s)", a, b);
                    }
                    printf("\n");
                }
                info_units(s, &op);
            }
        }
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
        if (is_nvc) {
            svcd_nvc_counts c;
            /* (with what the look has of unsaved segments: 1) */
            const int live = svcd_nvc_count_at(s, op.u, op.n, &c, err, sizeof err);
            if (live >= 0) {
                printf("changes   %llu of %llu variables in %llu time steps, %llu delta cycles%s\n",
                       (unsigned long long)c.values, (unsigned long long)c.vars,
                       (unsigned long long)c.steps, (unsigned long long)c.deltas,
                       !live     ? ""
                       : op.open ? " (with the open segment)"
                                 : " (with the segments being saved)");
                if (c.offs)
                    printf("not recorded: %llu span%s (%llu keyframe%s with an off-bitmap)\n",
                           (unsigned long long)c.offs, c.offs == 1 ? "" : "s",
                           (unsigned long long)c.kf_bitmaps, c.kf_bitmaps == 1 ? "" : "s");
                nvc_reals = c;
            } else
                say(err);
        }
        {
            int why;
            svcd_ctl *c = svcd_ctl_open(dir, &why, NULL, 0);
            if (c) {
                svcd_ctl_status st;
                char line[512];
                svcd_ctl_status_get(c, &st);
                /* (as ctl_reached, of the look above) */
                if (st.state == SVCD_CTL_RUNNING) {
                    uint64_t t = n ? svcd_store_seg(s, n - 1)->t_last : 0;
                    for (size_t i = 0; i < op.n; ++i)
                        if (op.u[i].t_last > t) t = op.u[i].t_last;
                    if (t > st.t) st.t = t;
                }
                ctl_line(&st, 1, line, sizeof line);
                printf("control   %s\n", line);
                svcd_ctl_close(c);
            }
        }
        svcd_store_unsaved_free(op.u, op.n);
        if (nvc_reals.reals)
            printf("reals     %llu variable%s (%llu low-precision): %llu events, %llu with a slope; "
                   "narrow: %llu levels, %llu slopes\n",
                   (unsigned long long)nvc_reals.reals, nvc_reals.reals == 1 ? "" : "s",
                   (unsigned long long)nvc_reals.lowprec, (unsigned long long)nvc_reals.events,
                   (unsigned long long)nvc_reals.slopes, (unsigned long long)nvc_reals.level32,
                   (unsigned long long)nvc_reals.slope32);
    } else if (!strcmp(cmd, "cache")) {
        size_t n = svcd_store_nsegs(s);
        uint64_t bytes = 0;
        for (size_t i = 0; i < n && !rc; ++i) {
            const void *log, *kf;
            size_t loglen, kflen;
            svcd_view *v;
            if (svcd_store_map(s, i, &log, &loglen, &kf, &kflen, &v, err, sizeof err)) {
                say(err);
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
            const int open = *state == 1;
            svcd_view_release(v);
            uint64_t c = 0, t_last = 0;
            if (svcd_store_tail_at(s, &seq, &c, &t_last) == 0)
                printf("open      segment %llu, %llu bytes committed through t %llu (%s)\n",
                       (unsigned long long)seq, (unsigned long long)c,
                       (unsigned long long)t_last, open ? "open" : "saving");
        }
    } else if (!strcmp(cmd, "check")) {
        rc = svcd_store_check(s, err, sizeof err);
        if (!rc && !strcmp(svcd_store_dialect(s), SVCD_VLT_DIALECT))
            rc = svcd_vlt_verify(s, err, sizeof err);
        else if (!rc && !strcmp(svcd_store_dialect(s), SVCD_NVC_DIALECT))
            rc = svcd_nvc_verify(s, err, sizeof err);
        if (rc) say(err);
        else printf("ok: %zu segments\n", svcd_store_nsegs(s));
    } else if (!strcmp(cmd, "export-vcd")) {
        const char *out = NULL;
        for (int i = 3; i < argc; ++i)
            if (!strcmp(argv[i], "-o") && i + 1 < argc) out = argv[++i];
            else { svcd_store_close(s); return usage(); }
        if (!strcmp(svcd_store_dialect(s), SVCD_NVC_DIALECT)) {
            if (svcd_nvc_export_vcd(s, out, err, sizeof err)) {
                say(err);
                rc = 1;
            } else if (lost_segment(s, dir, "export-vcd"))
                rc = 1;
        } else if (strcmp(svcd_store_dialect(s), SVCD_VLT_DIALECT)) {
            fprintf(stderr, "svcd: no VCD exporter for dialect '%s' yet\n", svcd_store_dialect(s));
            rc = 1;
        } else if (svcd_vlt_export_vcd(s, out, err, sizeof err)) {
            say(err);
            rc = 1;
        }
    } else if (!strcmp(cmd, "export-events")) {
        const char *out = NULL;
        unsigned flags = 0;
        for (int i = 3; i < argc; ++i)
            if (!strcmp(argv[i], "-o") && i + 1 < argc) out = argv[++i];
            else if (!strcmp(argv[i], "--reals")) flags |= SVCD_NVC_XE_REALS;
            else if (!strcmp(argv[i], "--parts")) flags |= SVCD_NVC_XE_PARTS;
            else { svcd_store_close(s); return usage(); }
        if (strcmp(svcd_store_dialect(s), SVCD_NVC_DIALECT)) {
            fprintf(stderr, "svcd: export-events: dialect '%s' has no events (nvc stores only)\n",
                    svcd_store_dialect(s));
            rc = 1;
        } else {
            FILE *f = out ? fopen(out, "wb") : stdout;
            if (!f) {
                fprintf(stderr, "svcd: cannot write %s\n", out);
                rc = 1;
            } else {
                if (svcd_nvc_export_events(s, f, flags, err, sizeof err)) {
                    say(err);
                    rc = 1;
                } else if (lost_segment(s, dir, "export-events"))
                    rc = 1;
                if ((out ? fclose(f) : fflush(f)) != 0 && !rc) {
                    fprintf(stderr, "svcd: cannot write %s\n", out ? out : "the output");
                    rc = 1;
                }
            }
        }
    } else if (!strcmp(cmd, "export-raw")) {
        const char *out = NULL;
        for (int i = 3; i < argc; ++i)
            if (!strcmp(argv[i], "-o") && i + 1 < argc) out = argv[++i];
            else { svcd_store_close(s); return usage(); }
        FILE *f = out ? fopen(out, "wb") : stdout;
        if (!f) {
            fprintf(stderr, "svcd: cannot write %s\n", out);
            rc = 1;
        } else {
            if (svcd_spice_raw(dir, f, err, sizeof err)) {
                say(err);
                rc = 1;
            }
            if ((out ? fclose(f) : fflush(f)) != 0 && !rc) {
                fprintf(stderr, "svcd: cannot write %s\n", out ? out : "the output");
                rc = 1;
            }
        }
    } else if (!strcmp(cmd, "eval")) {
        rc = eval_main(s, dir, argc, argv);
        if (rc == 2) { svcd_store_close(s); return 2; }
    } else {
        rc = usage();
    }
    svcd_store_close(s);
    return rc ? 1 : 0;
}
