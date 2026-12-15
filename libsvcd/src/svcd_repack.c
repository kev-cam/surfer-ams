/* SPDX-License-Identifier: GPL-3.0-or-later
 * SPDX-FileCopyrightText: 2026 D. Kevin Cameron
 *
 * Repack: after a run, a store's saved segments rewritten with zstd at a
 * high level and a long window.  The data is the same (every block's raw
 * bytes and hash), the files smaller.  Each segment is written beside the
 * old one and renamed over it, so a reader sees the old or the new file,
 * never a mix; the manifest is rewritten the same way with the new sizes.
 */
#include "svcd.h"
#include "svcd_index.h"
#include "svcd_internal.h"

#include <dirent.h>
#include <errno.h>
#include <fcntl.h>
#include <signal.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/mman.h>
#include <sys/stat.h>
#include <unistd.h>

/* The writer of the store is still at it (or may be: on another host) */
static int repack_busy(const char *dir, char *err, size_t errlen)
{
    svcd_ident id;
    if (svcd_ident_read(dir, &id) != 0 || strcmp(id.state, "running")) return 0;
    char host[256] = "";
    gethostname(host, sizeof host - 1);
    if (strcmp(host, id.host)) {
        svcd_seterr(err, errlen, "repack: %s is being written on %s (its ident says running)", dir,
                    id.host);
        return 1;
    }
    if (id.pid > 0 && (kill((pid_t)id.pid, 0) == 0 || errno != ESRCH)) {
        svcd_seterr(err, errlen, "repack: %s is being written (pid %lld)", dir, id.pid);
        return 1;
    }
    return 0; /* a writer that died: its saved segments are whole */
}

/* The smallest window that holds n bytes, 2^10 .. 2^27 (2^27 is what every
 * zstd decoder takes without being told) */
static int repack_window(uint64_t n)
{
    int w = 10;
    while (w < 27 && ((uint64_t)1 << w) < n) ++w;
    return w;
}

/* One segment file: 0 rewritten (or already as small), -1 err */
static int repack_seg(int dirfd, const char *name, int level, svcd_repack_stats *st,
                      uint64_t *new_total, char *err, size_t errlen)
{
    int fd = openat(dirfd, name, O_RDONLY | O_CLOEXEC);
    if (fd < 0) {
        svcd_seterr(err, errlen, "repack: %s: %s", name, strerror(errno));
        return -1;
    }
    struct stat sb;
    if (fstat(fd, &sb) != 0 || (uint64_t)sb.st_size < sizeof(svcd_seg_head) + sizeof(svcd_seg_foot)) {
        close(fd);
        svcd_seterr(err, errlen, "repack: %s: not a segment", name);
        return -1;
    }
    const size_t size = (size_t)sb.st_size;
    uint8_t *m = (uint8_t *)mmap(NULL, size, PROT_READ, MAP_PRIVATE, fd, 0);
    close(fd);
    if (m == MAP_FAILED) {
        svcd_seterr(err, errlen, "repack: %s: %s", name, strerror(errno));
        return -1;
    }
    int rc = -1, out = -1;
    char tmp[64];
    tmp[0] = 0;
    svcd_seg_head h;
    svcd_seg_foot f;
    memcpy(&h, m, sizeof h);
    memcpy(&f, m + size - sizeof f, sizeof f);
    if (memcmp(h.magic, SVCD_SEG_MAGIC, 8) || memcmp(f.magic, SVCD_FOOT_MAGIC, 8)
        || f.total_len != size) {
        svcd_seterr(err, errlen, "repack: %s: not a whole segment", name);
        goto done;
    }
    snprintf(tmp, sizeof tmp, "%s.repack", name);
    out = openat(dirfd, tmp, O_CREAT | O_WRONLY | O_TRUNC | O_CLOEXEC, sb.st_mode & 0777);
    if (out < 0) {
        svcd_seterr(err, errlen, "repack: %s: %s", tmp, strerror(errno));
        tmp[0] = 0;
        goto done;
    }
    (void)fchmod(out, sb.st_mode & 0777);
    uint64_t total = sizeof h;
    if (svcd_write_all(out, &h, sizeof h)) goto io;
    size_t at = sizeof h;
    for (uint32_t b = 0; b < h.nblocks; ++b) {
        svcd_block_head bh;
        if (at + sizeof bh > size - sizeof f) goto bad;
        memcpy(&bh, m + at, sizeof bh);
        at += sizeof bh;
        if (bh.stored_len > size - sizeof f - at || bh.raw_len > ((uint64_t)1 << 40)) goto bad;
        const uint8_t *stored = m + at;
        at += bh.stored_len;
        /* the raw bytes, checked against their hash before anything is
         * written from them */
        uint8_t *raw = NULL;
        const uint8_t *rp;
        if (bh.codec == SVCD_CODEC_RAW) {
            if (bh.stored_len != bh.raw_len) goto bad;
            rp = stored;
        } else if (bh.codec == SVCD_CODEC_ZSTD) {
            raw = (uint8_t *)malloc(bh.raw_len ? bh.raw_len : 1);
            if (!raw) goto oom;
            if (svcd_zstd_decompress(raw, bh.raw_len, stored, bh.stored_len)) {
                free(raw);
                goto bad;
            }
            rp = raw;
        } else {
            svcd_seterr(err, errlen, "repack: %s: block codec %u is not known", name, bh.codec);
            goto done;
        }
        if (svcd_hash(rp, bh.raw_len) != bh.raw_hash) {
            free(raw);
            svcd_seterr(err, errlen, "repack: %s: block %u does not match its hash", name, b);
            goto done;
        }
        size_t cap = svcd_zstd_bound(bh.raw_len), zn = 0;
        uint8_t *z = cap ? (uint8_t *)malloc(cap) : NULL;
        if (z && bh.raw_len > 64)
            zn = svcd_zstd_compress_long(z, cap, rp, bh.raw_len, level, repack_window(bh.raw_len));
        svcd_block_head nb = bh;
        const uint8_t *put;
        if (zn && zn < bh.raw_len && (bh.codec != SVCD_CODEC_ZSTD || zn <= bh.stored_len)) {
            nb.codec = SVCD_CODEC_ZSTD;
            nb.stored_len = zn;
            put = z;
        } else if (bh.codec == SVCD_CODEC_ZSTD && bh.stored_len < bh.raw_len) {
            /* (the old frame is smaller: kept) */
            put = stored;
        } else {
            nb.codec = SVCD_CODEC_RAW;
            nb.stored_len = bh.raw_len;
            put = rp;
        }
        int w = svcd_write_all(out, &nb, sizeof nb) | svcd_write_all(out, put, (size_t)nb.stored_len);
        total += sizeof nb + nb.stored_len;
        free(z);
        free(raw);
        if (w) goto io;
        st->blocks++;
    }
    if (at != size - sizeof f) goto bad;
    total += sizeof f;
    f.total_len = total;
    if (svcd_write_all(out, &f, sizeof f) || fdatasync(out)) goto io;
    if (close(out)) {
        out = -1;
        goto io;
    }
    out = -1;
    if (renameat(dirfd, tmp, dirfd, name)) goto io;
    tmp[0] = 0;
    st->segments++;
    st->before += size;
    st->after += total;
    *new_total = total;
    rc = 0;
    goto done;
bad:
    svcd_seterr(err, errlen, "repack: %s: a block runs past the segment", name);
    goto done;
oom:
    svcd_seterr(err, errlen, "repack: out of memory");
    goto done;
io:
    svcd_seterr(err, errlen, "repack: %s: %s", tmp[0] ? tmp : name, strerror(errno));
done:
    if (out >= 0) close(out);
    if (tmp[0]) unlinkat(dirfd, tmp, 0);
    munmap(m, size);
    return rc;
}

typedef struct seg_size {
    char name[32];
    uint64_t total;
} seg_size;

/* manifest lines "NAME SEQ T0 T1 LOGLEN TOTAL": TOTAL as the files are now */
static int repack_manifest(int dirfd, const seg_size *v, size_t n, char *err, size_t errlen)
{
    int fd = openat(dirfd, "manifest", O_RDONLY | O_CLOEXEC);
    if (fd < 0) return errno == ENOENT ? 0 : -1;
    struct stat sb;
    char *text = NULL;
    if (fstat(fd, &sb) || !(text = (char *)malloc((size_t)sb.st_size + 1))
        || svcd_read_all(fd, text, (size_t)sb.st_size, 0)) {
        close(fd);
        free(text);
        svcd_seterr(err, errlen, "repack: manifest: cannot read it");
        return -1;
    }
    close(fd);
    text[sb.st_size] = 0;
    int out = openat(dirfd, "manifest.repack", O_CREAT | O_WRONLY | O_TRUNC | O_CLOEXEC,
                     sb.st_mode & 0777);
    if (out < 0) {
        free(text);
        svcd_seterr(err, errlen, "repack: manifest: %s", strerror(errno));
        return -1;
    }
    (void)fchmod(out, sb.st_mode & 0777);
    int w = 0;
    for (char *line = text, *nl; *line; line = nl) {
        nl = strchr(line, '\n');
        nl = nl ? nl + 1 : line + strlen(line);
        const size_t len = (size_t)(nl - line);
        char name[32];
        const char *sp = (const char *)memchr(line, ' ', len);
        const char *last = NULL;
        for (const char *q = line; q < nl; ++q)
            if (*q == ' ') last = q;
        const seg_size *hit = NULL;
        if (sp && last && (size_t)(sp - line) < sizeof name) {
            memcpy(name, line, (size_t)(sp - line));
            name[sp - line] = 0;
            for (size_t i = 0; i < n && !hit; ++i)
                if (v[i].total && !strcmp(v[i].name, name)) hit = &v[i];
        }
        if (hit) {
            char tail[32];
            int k = snprintf(tail, sizeof tail, " %llu\n", (unsigned long long)hit->total);
            w |= svcd_write_all(out, line, (size_t)(last - line));
            w |= svcd_write_all(out, tail, (size_t)k);
        } else
            w |= svcd_write_all(out, line, len);
    }
    free(text);
    if (w || fdatasync(out) || close(out) || renameat(dirfd, "manifest.repack", dirfd, "manifest")) {
        unlinkat(dirfd, "manifest.repack", 0);
        svcd_seterr(err, errlen, "repack: manifest: %s", strerror(errno));
        return -1;
    }
    return 0;
}

static int seg_name_cmp(const void *a, const void *b)
{
    return strcmp(((const seg_size *)a)->name, ((const seg_size *)b)->name);
}

int svcd_store_repack(const char *dir, int level, svcd_repack_stats *st, char *err, size_t errlen)
{
    svcd_repack_stats local;
    if (!st) st = &local;
    memset(st, 0, sizeof *st);
    if (level <= 0) level = 19;
    if (level > 22) level = 22;
    if (repack_busy(dir, err, errlen)) return -1;
    {
        /* a store (its schema is there), not any directory */
        char e2[256];
        svcd_store *s = svcd_store_open(dir, e2, sizeof e2);
        if (!s) {
            svcd_seterr(err, errlen, "repack: %s", e2);
            return -1;
        }
        svcd_store_close(s);
    }
    if (svcd_zstd_load() != 0) {
        svcd_seterr(err, errlen, "repack: libzstd.so.1 cannot be loaded");
        return -1;
    }
    int dirfd = open(dir, O_RDONLY | O_DIRECTORY | O_CLOEXEC);
    if (dirfd < 0) {
        svcd_seterr(err, errlen, "repack: %s: %s", dir, strerror(errno));
        return -1;
    }
    DIR *d = fdopendir(dup(dirfd));
    seg_size *v = NULL;
    size_t n = 0, cap = 0;
    int rc = -1;
    if (!d) {
        svcd_seterr(err, errlen, "repack: %s: %s", dir, strerror(errno));
        goto out;
    }
    for (struct dirent *e; (e = readdir(d));) {
        const size_t l = strlen(e->d_name);
        if (l < 5 || l >= sizeof v->name || strcmp(e->d_name + l - 4, ".seg")) continue;
        if (n == cap) {
            cap = cap ? 2 * cap : 64;
            seg_size *nv = (seg_size *)realloc(v, cap * sizeof *v);
            if (!nv) {
                closedir(d);
                svcd_seterr(err, errlen, "repack: out of memory");
                goto out;
            }
            v = nv;
        }
        memcpy(v[n].name, e->d_name, l + 1);
        v[n].total = 0;
        ++n;
    }
    closedir(d);
    if (n) qsort(v, n, sizeof *v, seg_name_cmp);
    int failed = 0;
    for (size_t i = 0; i < n && !failed; ++i)
        failed = repack_seg(dirfd, v[i].name, level, st, &v[i].total, err, errlen) != 0;
    {
        /* the sizes of the ones done, also when one failed */
        char e2[256];
        const int m = repack_manifest(dirfd, v, n, failed ? e2 : err, failed ? sizeof e2 : errlen);
        rc = failed || m ? -1 : 0;
    }
out:
    free(v);
    close(dirfd);
    return rc;
}
