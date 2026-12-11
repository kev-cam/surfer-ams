/* SPDX-License-Identifier: GPL-3.0-or-later
 * SPDX-FileCopyrightText: 2026 D. Kevin Cameron
 *
 * A controllable nvc-dialect writer for the control channel tests:
 *
 *   ctl_writer DIR NSTEPS [--every MS] [--vars N] [--seal-every K] [--fork] [--threads]
 *              [--chdir] [--select]
 *
 * N F_INT variables (4-byte elements, 8 bits; default 8) under scope top,
 * unit 1 ns.  Step k is at t = 10k; variable i changes at every (i+1)th
 * step, and every 5th step (k % 5 == 4) is quiet: nothing changes, the
 * step is only committed.  Each step is sealed when svcd_writer_due() says
 * so (or every K steps), committed otherwise, and then handed to the
 * control channel as nvc does at the end of a time step.  MS: sleep
 * between steps.  SIGINT (SA_RESTART, as nvc) ends the run as interrupted;
 * a STOP from a controller ends it gracefully ("stopped").  At the end:
 * "steps=N seals=M".
 *
 * --fork: after step 5, with a PAUSE pending, a forked child calls hold,
 * which must return GO without taking the PAUSE or publishing anything
 * (prints "fork: ok"); the parent then replaces the PAUSE with a RUN.
 * --threads: the steps run on a second thread.  --chdir: change to / after
 * opening the store (a relative DIR then no longer names it).
 *
 * --select: the variables can be selected (SVCD_CTL_CAP_SELECT), and the
 * writer does what nvc's wave.c does: a variable selected out stops being
 * recorded at once and is "pending"; its SVCD_NVC_M_OFF goes into the log
 * at the end of the next step; one selected back records its value at the
 * step it is selected at (or, if still pending, just cancels the M_OFF);
 * keyframes carry the off-bitmap while a variable is off.  Every
 * variable's value still changes (the keyframes hold the live values).
 *
 * After SIGINT it also prints "sigint_to_close_ms=N": from the signal to
 * the return of svcd_writer_close (CLOCK_MONOTONIC, in-process).
 */
#include "svcd.h"
#include "svcd_nvc.h"

#include <pthread.h>
#include <signal.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/wait.h>
#include <time.h>
#include <unistd.h>

static volatile sig_atomic_t interrupted;
static struct timespec sigint_at;
static void on_sigint(int sig)
{
    (void)sig;
    if (!interrupted) clock_gettime(CLOCK_MONOTONIC, &sigint_at); /* async-signal-safe */
    interrupted = 1;
}
static int stopped_cb(void *arg)
{
    (void)arg;
    return interrupted != 0;
}

typedef struct sec {
    char *p;
    size_t len, cap;
} sec;
static void put(sec *s, const void *p, size_t n)
{
    if (s->len + n > s->cap) {
        s->cap = (s->len + n) * 2 + 64;
        s->p = (char *)realloc(s->p, s->cap);
    }
    memcpy(s->p + s->len, p, n);
    s->len += n;
}
static void put32(sec *s, uint32_t v) { put(s, &v, 4); }
static void section(sec *blob, uint32_t type, const sec *body)
{
    uint64_t n = body->len;
    put32(blob, type);
    put32(blob, 0);
    put(blob, &n, 8);
    put(blob, body->p, body->len);
}

/* fstVcdID */
static void vcd_id(char *buf, uint32_t value)
{
    char *p = buf;
    while (value) {
        value--;
        *p++ = (char)('!' + value % 94);
        value /= 94;
    }
    *p = 0;
}

static const char *dir;
static int nsteps, every_ms, nvars = 8, seal_every, do_fork, do_select;
static svcd_writer *w;
static char *wp;
static int mark = 1;      /* the next record needs a TIME */
static uint64_t first_t;  /* first record of the segment */
static uint64_t cur_t;    /* the time of the last TIME in the log */
static uint32_t *vals;
static int seals, steps_done, was_stopped;
/* --select, per variable (as wave.c's tap, svcd_off and svcd_pending):
 * recorded (tapped), its M_OFF is in the log, its M_OFF is due */
static uint8_t *rec_on, *rec_off, *rec_pend;
static int npend, noff;

static void seal_at(uint64_t t)
{
    const size_t bm = noff ? 4 * (((size_t)nvars + 31) / 32) : 0;
    size_t kflen = 8 + 4 * (size_t)nvars + bm;
    char *kf = (char *)calloc(1, kflen);
    memcpy(kf, &t, 8);
    memcpy(kf + 8, vals, 4 * (size_t)nvars);
    /* the long form: bit i of u32 word i / 32 = var i not recorded */
    for (int i = 0; bm && i < nvars; ++i)
        if (rec_off[i]) {
            uint32_t word;
            char *q = kf + 8 + 4 * (size_t)nvars + 4 * (size_t)(i / 32);
            memcpy(&word, q, 4);
            word |= 1u << (i % 32);
            memcpy(q, &word, 4);
        }
    if (wp != svcd_writer_log_begin(w)) ++seals;
    if (svcd_writer_seal(w, wp, first_t, t, kf, kflen)) {
        fprintf(stderr, "ctl_writer: seal failed\n");
        exit(1);
    }
    free(kf);
    wp = svcd_writer_log_begin(w);
    mark = 1;
}

static void put_time(uint64_t t)
{
    uint32_t tag = SVCD_NVC_M_TIME, d = 0;
    memcpy(wp, &tag, 4);
    memcpy(wp + 4, &t, 8);
    memcpy(wp + 12, &d, 4);
    wp += 16;
    if (mark) first_t = t;
    mark = 0;
    cur_t = t;
}

/* A record at t follows a TIME t in the same log */
static void need_time(uint64_t t)
{
    if (mark || cur_t != t) put_time(t);
}

static void put_value(int i)
{
    uint32_t tag = (uint32_t)i;
    memcpy(wp, &tag, 4);
    memcpy(wp + 4, &vals[i], 4);
    wp += 8;
}

/* wave.c's svcd_flush_off: the M_OFFs of the variables selected out at
 * the step before, at the end of step t */
static void flush_off(uint64_t t)
{
    wp = svcd_writer_grow(w, wp, 16 + 8 * (size_t)nvars);
    need_time(t);
    for (int i = 0; i < nvars; ++i) {
        if (!rec_pend[i]) continue;
        uint32_t tag = SVCD_NVC_M_OFF, v = (uint32_t)i;
        memcpy(wp, &tag, 4);
        memcpy(wp + 4, &v, 4);
        wp += 8;
        rec_pend[i] = 0;
        rec_off[i] = 1;
        ++noff;
    }
    npend = 0;
}

/* wave.c's svcd_apply_select, paused or not, at the end of step t */
static void apply_select(uint64_t t)
{
    uint32_t n = 0;
    const uint8_t *want = svcd_writer_ctl_want(w, &n);
    if (!want || n != (uint32_t)nvars) {
        fprintf(stderr, "ctl_writer: SELECT without a selection\n");
        exit(1);
    }
    wp = svcd_writer_grow(w, wp, 16 + 8 * (size_t)nvars);
    for (int i = 0; i < nvars; ++i) {
        const int on = (want[i / 8] >> (i % 8)) & 1;
        if (on && !rec_on[i]) {
            /* the new tap records the value now (a pending M_OFF is
             * cancelled: the value is the one recorded last) */
            if (rec_pend[i]) {
                rec_pend[i] = 0;
                --npend;
            }
            if (rec_off[i]) {
                rec_off[i] = 0;
                --noff;
            }
            rec_on[i] = 1;
            need_time(t);
            put_value(i);
        } else if (!on && rec_on[i]) {
            rec_on[i] = 0;
            rec_pend[i] = 1;
            ++npend;
        }
    }
    svcd_writer_commit(w, (size_t)(wp - svcd_writer_log_begin(w)), t);
    svcd_writer_ctl_selected(w, t);
}

/* Hand the end of step t to the control channel, as nvc's svcd_end_step:
 * 0 go on, 1 stop */
static int control(const svcd_ctl_poll *poll, uint64_t t, uint64_t t_next)
{
    if (!svcd_ctl_pending(poll)) return 0;
    for (;;) {
        svcd_writer_ctl_enter(w);
        switch (svcd_writer_ctl_hold(w, t, t_next, stopped_cb, NULL)) {
        case SVCD_HOLD_SEAL:
            if (wp != svcd_writer_log_begin(w)) seal_at(t);
            continue;
        case SVCD_HOLD_SELECT:
            if (!do_select) {
                fprintf(stderr, "ctl_writer: SELECT without the cap\n");
                exit(1);
            }
            apply_select(t);
            continue;
        case SVCD_HOLD_STOP:
            return 1;
        default:
            return 0;
        }
    }
}

static void *run(void *arg)
{
    (void)arg;
    const svcd_ctl_poll *poll = svcd_writer_ctl_poll(w);
    uint64_t t = 0;
    for (int k = 0; k < nsteps && !interrupted; ++k) {
        t = 10 * (uint64_t)k;
        wp = svcd_writer_grow(w, wp, 16 + 8 * (size_t)nvars);
        if (k % 5 != 4 || k == 0) {
            int any = 0;
            for (int i = 0; i < nvars; ++i) {
                if (k && k % (i + 1)) continue;
                vals[i] = (uint32_t)(k * 7 + i) & 0xff;
                if (!rec_on[i]) continue; /* selected out: not recorded */
                if (!any) need_time(t);
                any = 1;
                put_value(i);
            }
        }
        if (npend) flush_off(t);
        size_t used = (size_t)(wp - svcd_writer_log_begin(w));
        if (svcd_writer_due(w, used) || (seal_every && k % seal_every == seal_every - 1))
            seal_at(t);
        else
            svcd_writer_commit(w, used, t);
        steps_done = k + 1;

        if (do_fork && k == 5) {
            /* A PAUSE is pending when the child holds: an unguarded hold
             * would take it, publish PAUSED and block (alarm kills it).
             * The status generation and the ack must not move. */
            svcd_ctl *c = svcd_ctl_open(dir, NULL, NULL, 0);
            uint32_t sq = 0;
            int ok = c && svcd_ctl_send(c, SVCD_CTL_PAUSE, 0, 0, &sq) == 0;
            const uint32_t gen_before = c ? svcd_ctl_gen(c) : 0;
            svcd_ctl_status st0;
            if (c) svcd_ctl_status_get(c, &st0);
            fflush(stdout);
            pid_t pid = fork();
            if (pid == 0) {
                alarm(2);
                svcd_writer_ctl_enter(w);
                int r = svcd_writer_ctl_hold(w, t, t + 10, NULL, NULL);
                const svcd_ctl_poll *q = svcd_writer_ctl_poll(w);
                _exit(r == SVCD_HOLD_GO && !svcd_ctl_pending(q) ? 0 : 1);
            }
            int wst = 0;
            waitpid(pid, &wst, 0);
            ok = ok && WIFEXITED(wst) && WEXITSTATUS(wst) == 0;
            if (c) {
                svcd_ctl_status st1;
                svcd_ctl_status_get(c, &st1);
                ok = ok && svcd_ctl_gen(c) == gen_before && st1.cmd_acked == st0.cmd_acked
                     && st1.cmd_acked != sq && st1.state == SVCD_CTL_RUNNING;
                /* the PAUSE was for the child only: replace it (not leased,
                 * so close sends nothing) */
                uint32_t rq;
                if (svcd_ctl_send(c, SVCD_CTL_RUN, 0, 0, &rq) != 0) ok = 0;
                svcd_ctl_close(c);
            }
            printf("fork: %s\n", ok ? "ok" : "FAILED");
            fflush(stdout);
        }

        const uint64_t t_next = k + 1 < nsteps ? t + 10 : SVCD_T_UNKNOWN;
        if (control(poll, t, t_next)) {
            was_stopped = 1;
            break;
        }
        if (every_ms) {
            struct timespec ts = {every_ms / 1000, (long)(every_ms % 1000) * 1000000L};
            nanosleep(&ts, NULL);
        }
    }
    /* The end, as nvc's svcd_close: END after a TIME if the log is empty */
    wp = svcd_writer_grow(w, wp, 32);
    if (mark) put_time(t);
    uint32_t tag = SVCD_NVC_M_END;
    memcpy(wp, &tag, 4);
    memcpy(wp + 4, &t, 8);
    wp += 12;
    seal_at(t);
    return NULL;
}

int main(int argc, char **argv)
{
    int threads = 0, do_chdir = 0;
    if (argc < 3) {
        fprintf(stderr, "usage: ctl_writer DIR NSTEPS [--every MS] [--vars N] [--seal-every K] "
                        "[--fork] [--threads] [--chdir]\n");
        return 2;
    }
    dir = argv[1];
    nsteps = atoi(argv[2]);
    for (int i = 3; i < argc; ++i) {
        if (!strcmp(argv[i], "--every") && i + 1 < argc) every_ms = atoi(argv[++i]);
        else if (!strcmp(argv[i], "--vars") && i + 1 < argc) nvars = atoi(argv[++i]);
        else if (!strcmp(argv[i], "--seal-every") && i + 1 < argc) seal_every = atoi(argv[++i]);
        else if (!strcmp(argv[i], "--fork")) do_fork = 1;
        else if (!strcmp(argv[i], "--threads")) threads = 1;
        else if (!strcmp(argv[i], "--chdir")) do_chdir = 1;
        else if (!strcmp(argv[i], "--select")) do_select = 1;
        else return 2;
    }
    if (nvars < 1) nvars = 1;

    struct sigaction sa;
    memset(&sa, 0, sizeof sa);
    sa.sa_handler = on_sigint;
    sa.sa_flags = SA_RESTART;
    sigaction(SIGINT, &sa, NULL);

    /* Schema: the VCD header and the variables */
    sec hdr = {0, 0, 0}, vars = {0, 0, 0}, blob = {0, 0, 0};
    char line[128], id[16];
    const char *h0 = "$timescale\n\t1ns\n$end\n$scope module top $end\n";
    put(&hdr, h0, strlen(h0));
    put32(&vars, (uint32_t)nvars);
    for (int i = 0; i < nvars; ++i) {
        vcd_id(id, (uint32_t)i + 1);
        int n = snprintf(line, sizeof line, "$var wire 8 %s v%d $end\n", id, i);
        put(&hdr, line, (size_t)n);
        svcd_nvc_var v = {SVCD_NVC_F_INT, 16, 4, 8, 1, 8, 4, 0};
        put(&vars, &v, sizeof v);
        put32(&vars, (uint32_t)i + 1);
    }
    const char *h1 = "$upscope $end\n$enddefinitions $end\n";
    put(&hdr, h1, strlen(h1));
    section(&blob, SVCD_NVC_S_HEADER, &hdr);
    section(&blob, SVCD_NVC_S_VARS, &vars);

    char err[512] = "";
    w = svcd_writer_open(dir, NULL, err, sizeof err);
    if (!w) {
        fprintf(stderr, "%s\n", err);
        return 1;
    }
    /* The store unit: 1 ns, as the header's $timescale and the control
     * channel's unit below (r1 records in a format 2 store) */
    if (svcd_writer_set_unit(w, 1, -9)) return 1;
    if (svcd_writer_put_schema(w, SVCD_NVC_DIALECT, blob.p, blob.len)) return 1;
    svcd_ctl_opts o = {1, -9, do_select ? (uint32_t)nvars : 0,
                       SVCD_CTL_CAP_PAUSE | SVCD_CTL_CAP_STEP | SVCD_CTL_CAP_UNTIL
                           | SVCD_CTL_CAP_SEAL | SVCD_CTL_CAP_STOP | SVCD_CTL_CAP_TNEXT
                           | (do_select ? SVCD_CTL_CAP_SELECT : 0),
                       0};
    svcd_writer_ctl_open(w, &o);
    if (do_chdir && (do_fork || chdir("/") != 0)) return 2;
    vals = (uint32_t *)calloc((size_t)nvars, 4);
    rec_on = (uint8_t *)malloc((size_t)nvars);
    rec_off = (uint8_t *)calloc((size_t)nvars, 1);
    rec_pend = (uint8_t *)calloc((size_t)nvars, 1);
    /* every variable is tapped at the start, SVCD_RECORD or not: with
     * none, the first hold's SELECT frees them after the first step */
    memset(rec_on, 1, (size_t)nvars);
    wp = svcd_writer_log_begin(w);

    if (threads) {
        pthread_t th;
        pthread_create(&th, NULL, run, NULL);
        pthread_join(th, NULL);
    } else {
        run(NULL);
    }

    if (svcd_writer_close(w, err, sizeof err)) {
        fprintf(stderr, "%s\n", err);
        return 1;
    }
    if (interrupted) {
        struct timespec now;
        clock_gettime(CLOCK_MONOTONIC, &now);
        printf("sigint_to_close_ms=%ld\n", (long)(now.tv_sec - sigint_at.tv_sec) * 1000
                                               + (now.tv_nsec - sigint_at.tv_nsec) / 1000000);
    }
    if (was_stopped) printf("stopped\n");
    if (interrupted) printf("interrupted\n");
    printf("steps=%d seals=%d\n", steps_done, seals);
    free(vals);
    free(rec_on);
    free(rec_off);
    free(rec_pend);
    free(hdr.p);
    free(vars.p);
    free(blob.p);
    return interrupted ? 1 : 0;
}
