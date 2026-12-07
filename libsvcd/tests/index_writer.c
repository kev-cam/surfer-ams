/* SPDX-License-Identifier: GPL-3.0-or-later
 * SPDX-FileCopyrightText: 2026 D. Kevin Cameron
 *
 * A writer for the index tests: `index_writer DIR NSEG [crash]` writes a
 * store of NSEG segments, segment i covering times 100*i .. 100*i+99; with
 * "crash" it exits after two segments without closing the writer.
 */
#include "svcd.h"

#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <unistd.h>

int main(int argc, char **argv)
{
    if (argc < 3) return 2;
    int nseg = atoi(argv[2]), crash = argc > 3 && !strcmp(argv[3], "crash");
    char err[512] = "";
    svcd_writer *w = svcd_writer_open(argv[1], NULL, err, sizeof err);
    if (!w) {
        fprintf(stderr, "%s\n", err);
        return 1;
    }
    if (svcd_writer_put_schema(w, "test", "schema", 6)) return 1;
    for (int i = 0; i < nseg; ++i) {
        char *p = svcd_writer_log_begin(w);
        for (int k = 0; k < 1000; ++k) p += sprintf(p, "%d:%d\n", i, k);
        uint64_t kf = (uint64_t)i;
        if (svcd_writer_seal(w, p, 100 * (uint64_t)i, 100 * (uint64_t)i + 99, &kf, sizeof kf))
            return 1;
        if (crash && i == 1) {
            sleep(1); /* let the savers finish */
            _exit(0);
        }
    }
    if (svcd_writer_close(w, err, sizeof err)) {
        fprintf(stderr, "%s\n", err);
        return 1;
    }
    return 0;
}
