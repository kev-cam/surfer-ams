/* SPDX-License-Identifier: GPL-3.0-or-later
 * SPDX-FileCopyrightText: 2026 D. Kevin Cameron
 *
 * A slow writer for the live tests: `live_writer DIR MS` appends a small
 * record every 10 ms for MS milliseconds, sealing whenever
 * svcd_writer_due() says so (SVCD_INTERVAL), and prints how many seals
 * that made before close.  Each step is committed, so a reader can follow
 * the open segment.
 */
#include "svcd.h"

#include <stdio.h>
#include <stdlib.h>
#include <time.h>

int main(int argc, char **argv)
{
    if (argc < 3) return 2;
    int steps = atoi(argv[2]) / 10, seals = 0;
    char err[512] = "";
    svcd_writer *w = svcd_writer_open(argv[1], NULL, err, sizeof err);
    if (!w) {
        fprintf(stderr, "%s\n", err);
        return 1;
    }
    if (svcd_writer_put_schema(w, "test", "schema", 6)) return 1;
    char *p = svcd_writer_log_begin(w);
    uint64_t t0 = 0;
    for (int t = 0; t < steps; ++t) {
        p += sprintf(p, "%d\n", t);
        if (svcd_writer_due(w, (size_t)(p - svcd_writer_log_begin(w)))) {
            uint64_t kf = (uint64_t)t;
            if (svcd_writer_seal(w, p, t0, (uint64_t)t, &kf, sizeof kf)) return 1;
            p = svcd_writer_log_begin(w);
            t0 = (uint64_t)t + 1;
            ++seals;
        } else {
            svcd_writer_commit(w, (size_t)(p - svcd_writer_log_begin(w)), (uint64_t)t);
        }
        struct timespec ts = {0, 10 * 1000 * 1000};
        nanosleep(&ts, NULL);
    }
    if (p != svcd_writer_log_begin(w)) {
        uint64_t kf = 0;
        if (svcd_writer_seal(w, p, t0, (uint64_t)steps, &kf, sizeof kf)) return 1;
    }
    if (svcd_writer_close(w, err, sizeof err)) {
        fprintf(stderr, "%s\n", err);
        return 1;
    }
    printf("%d\n", seals);
    return 0;
}
