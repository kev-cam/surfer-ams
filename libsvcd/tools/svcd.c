/* SPDX-License-Identifier: GPL-3.0-or-later
 * SPDX-FileCopyrightText: 2026 D. Kevin Cameron
 *
 * svcd: inspect, check and export Super-VCD stores.
 */
#include "svcd.h"
#include "svcd_vlt.h"
#include "svcd_nvc.h"

#include <stdio.h>
#include <stdlib.h>
#include <string.h>

static int usage(void)
{
    fprintf(stderr,
            "usage: svcd info STORE\n"
            "       svcd check STORE       (files, hashes, keyframe replay)\n"
            "       svcd export-vcd STORE [-o FILE]  (-o needed for an nvc store)\n"
            "       svcd version\n");
    return 2;
}

static svcd_store *open_store(const char *dir)
{
    char err[512] = "";
    svcd_store *s = svcd_store_open(dir, err, sizeof err);
    if (!s) fprintf(stderr, "%s\n", err);
    return s;
}

int main(int argc, char **argv)
{
    if (argc >= 2 && !strcmp(argv[1], "version")) {
        printf("svcd (Super-VCD) format %d\n", SVCD_FORMAT_VERSION);
        return 0;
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
