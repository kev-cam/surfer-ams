/* SPDX-License-Identifier: GPL-3.0-or-later
 * SPDX-FileCopyrightText: 2026 D. Kevin Cameron
 *
 * ctl_lease STORE: pause a run with a lease (as Surfer does), wait until
 * it is paused, print "paused", then sleep until killed.  The writer
 * resumes when this process dies.
 *
 * ctl_lease STORE --zombie: a child takes the leased pause; this process
 * kills it (SIGKILL) and does not reap it, so the leaseholder is a zombie,
 * then measures in-process how long the writer takes to run again.
 * Prints "holder=PID zombie=0|1 resumed_ms=N lost=0|1" (resumed_ms -1:
 * not within 5 s), then reaps the child.
 */
#include "svcd.h"

#include <signal.h>
#include <stdio.h>
#include <string.h>
#include <sys/wait.h>
#include <time.h>
#include <unistd.h>

static long ms_since(const struct timespec *t0)
{
    struct timespec t1;
    clock_gettime(CLOCK_MONOTONIC, &t1);
    return (long)(t1.tv_sec - t0->tv_sec) * 1000 + (t1.tv_nsec - t0->tv_nsec) / 1000000;
}

static int lease_pause(const char *store)
{
    int why;
    char err[1024];
    svcd_ctl *c = svcd_ctl_open(store, &why, err, sizeof err);
    if (!c) {
        fprintf(stderr, "ctl_lease: %s\n", err);
        return 3;
    }
    uint32_t seq;
    if (svcd_ctl_send(c, SVCD_CTL_PAUSE, 0, SVCD_CTL_F_LEASE, &seq)) {
        perror("ctl_lease: pause");
        return 1;
    }
    if (svcd_ctl_wait(c, SVCD_CTL_W_PAUSED, seq, 10000) != 0) {
        fprintf(stderr, "ctl_lease: not paused\n");
        return 1;
    }
    return 0;
}

static int zombie(const char *store)
{
    int fds[2];
    if (pipe(fds)) return 1;
    pid_t pid = fork();
    if (pid == 0) {
        close(fds[0]);
        int r = lease_pause(store);
        if (r) _exit(r);
        if (write(fds[1], "p", 1) != 1) _exit(1);
        for (;;) pause();
    }
    close(fds[1]);
    char b;
    if (read(fds[0], &b, 1) != 1) {
        fprintf(stderr, "ctl_lease: the child did not pause the run\n");
        waitpid(pid, NULL, 0);
        return 1;
    }
    int why;
    char err[1024];
    svcd_ctl *c = svcd_ctl_open(store, &why, err, sizeof err);
    if (!c) {
        fprintf(stderr, "ctl_lease: %s\n", err);
        kill(pid, SIGKILL);
        waitpid(pid, NULL, 0);
        return 3;
    }
    struct timespec t0;
    kill(pid, SIGKILL);
    clock_gettime(CLOCK_MONOTONIC, &t0);
    /* a zombie once the kill has landed: wait for that (unreaped) */
    int z = 0;
    for (int i = 0; i < 1000 && !z; ++i) {
        char path[64], buf[512];
        snprintf(path, sizeof path, "/proc/%ld/stat", (long)pid);
        FILE *f = fopen(path, "r");
        if (f) {
            size_t n = fread(buf, 1, sizeof buf - 1, f);
            fclose(f);
            buf[n] = 0;
            char *q = strrchr(buf, ')');
            z = q && q[1] == ' ' && q[2] == 'Z';
        }
        if (!z) {
            struct timespec ts = {0, 1000000};
            nanosleep(&ts, NULL);
        }
    }
    long resumed = -1;
    svcd_ctl_status st;
    while (ms_since(&t0) < 5000) {
        svcd_ctl_status_get(c, &st);
        if (st.state == SVCD_CTL_RUNNING) {
            resumed = ms_since(&t0);
            break;
        }
        if (st.state == SVCD_CTL_CLOSED) break;
        struct timespec ts = {0, 1000000};
        nanosleep(&ts, NULL);
    }
    svcd_ctl_status_get(c, &st);
    printf("holder=%ld zombie=%d resumed_ms=%ld lost=%d\n", (long)pid, z, resumed,
           (st.st_flags & SVCD_CTL_SF_LOST) ? 1 : 0);
    fflush(stdout);
    svcd_ctl_close(c);
    waitpid(pid, NULL, 0);
    return 0;
}

int main(int argc, char **argv)
{
    if (argc == 3 && !strcmp(argv[2], "--zombie")) return zombie(argv[1]);
    if (argc != 2) return 2;
    int r = lease_pause(argv[1]);
    if (r) return r;
    printf("paused\n");
    fflush(stdout);
    for (;;) pause();
}
