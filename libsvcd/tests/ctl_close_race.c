/* SPDX-License-Identifier: GPL-3.0-or-later
 * SPDX-FileCopyrightText: 2026 D. Kevin Cameron
 *
 * ctl_close_race DIR: closing a writer while another thread is paused in
 * svcd_writer_ctl_hold (the Verilator shape: dump() under a mutex, the
 * hold outside it).  Thread A appends, commits and, when control is
 * pending, enters under the mutex and holds after unlocking; it starts
 * paused (SVCD_PAUSE=start).  Once the status says paused, the main
 * thread closes the writer under the mutex.  Close must return within 1 s,
 * A must have held and got GONE, CLOSED must be published (close waited
 * for A to leave hold), and the page and STORE/ctl must be gone.
 * Prints "ok" or what failed.
 */
#include "svcd.h"
#include "svcd_nvc.h"

#include <pthread.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/stat.h>
#include <time.h>
#include <unistd.h>

static pthread_mutex_t mu = PTHREAD_MUTEX_INITIALIZER;
static svcd_writer *w;
static int closed, got_gone, holds;
static char page[4096];

static double now_s(void)
{
    struct timespec ts;
    clock_gettime(CLOCK_MONOTONIC, &ts);
    return (double)ts.tv_sec + (double)ts.tv_nsec / 1e9;
}

static void *thread_a(void *arg)
{
    (void)arg;
    char *wp = NULL;
    for (uint64_t t = 0;; t += 10) {
        pthread_mutex_lock(&mu);
        if (closed) {
            pthread_mutex_unlock(&mu);
            return NULL;
        }
        if (!wp) wp = svcd_writer_log_begin(w);
        wp = svcd_writer_grow(w, wp, 64);
        uint32_t tag = SVCD_NVC_M_TIME, d = 0;
        memcpy(wp, &tag, 4);
        memcpy(wp + 4, &t, 8);
        memcpy(wp + 12, &d, 4);
        wp += 16;
        svcd_writer_commit(w, (size_t)(wp - svcd_writer_log_begin(w)), t);
        const int gate = svcd_ctl_pending(svcd_writer_ctl_poll(w));
        if (gate) svcd_writer_ctl_enter(w);
        pthread_mutex_unlock(&mu);
        if (!gate) continue;
        ++holds;
        int r = svcd_writer_ctl_hold(w, t, SVCD_T_UNKNOWN, NULL, NULL);
        if (r == SVCD_HOLD_GONE) {
            got_gone = 1; /* touch nothing of w */
            return NULL;
        }
        struct timespec ts = {0, 1000000};
        nanosleep(&ts, NULL);
    }
}

int main(int argc, char **argv)
{
    if (argc != 2) return 2;
    setenv("SVCD_PAUSE", "start", 1);
    char err[512] = "";
    w = svcd_writer_open(argv[1], NULL, err, sizeof err);
    if (!w) {
        fprintf(stderr, "%s\n", err);
        return 1;
    }
    /* any schema: the store is not read back */
    if (svcd_writer_put_schema(w, "test", "schema", 6)) return 1;
    svcd_ctl_opts o = {1, -9, 0, SVCD_CTL_CAP_PAUSE | SVCD_CTL_CAP_STEP | SVCD_CTL_CAP_STOP, 0};
    if (svcd_writer_ctl_open(w, &o) != 0) {
        printf("FAILED: no control channel\n");
        return 1;
    }
    svcd_ctl_where where;
    if (svcd_ctl_where_of(argv[1], &where) != 0) {
        printf("FAILED: no STORE/ctl\n");
        return 1;
    }
    snprintf(page, sizeof page, "%s", where.page);

    svcd_ctl *c = svcd_ctl_open(argv[1], NULL, err, sizeof err);
    if (!c) {
        printf("FAILED: cannot open the channel: %s\n", err);
        return 1;
    }
    pthread_t th;
    pthread_create(&th, NULL, thread_a, NULL);
    /* close must race a thread that is really paused in hold */
    if (svcd_ctl_wait(c, SVCD_CTL_W_PAUSED, 0, 5000) != 0) {
        printf("FAILED: thread A did not pause within 5 s\n");
        return 1;
    }

    pthread_mutex_lock(&mu);
    double t0 = now_s();
    int rc = svcd_writer_close(w, err, sizeof err);
    double dt = now_s() - t0;
    closed = 1;
    pthread_mutex_unlock(&mu);
    pthread_join(th, NULL);
    /* (our mapping outlives the writer's) */
    svcd_ctl_status cst;
    svcd_ctl_status_get(c, &cst);
    svcd_ctl_close(c);

    char ctl[4200];
    snprintf(ctl, sizeof ctl, "%s/ctl", argv[1]);
    struct stat st;
    int fails = 0;
    if (rc) { printf("FAILED: close: %s\n", err); ++fails; }
    if (dt >= 1.0) { printf("FAILED: close took %.3f s\n", dt); ++fails; }
    if (!holds) { printf("FAILED: thread A never held\n"); ++fails; }
    if (cst.state != SVCD_CTL_CLOSED) { printf("FAILED: close did not publish CLOSED\n"); ++fails; }
    if (!got_gone) { printf("FAILED: thread A did not get GONE (%d holds)\n", holds); ++fails; }
    if (stat(page, &st) == 0) { printf("FAILED: %s is still there\n", page); ++fails; }
    if (stat(ctl, &st) == 0) { printf("FAILED: %s is still there\n", ctl); ++fails; }
    if (!fails) printf("ok (close %.3f s)\n", dt);
    return fails ? 1 : 0;
}
