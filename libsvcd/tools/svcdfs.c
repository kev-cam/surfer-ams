/* SPDX-License-Identifier: GPL-3.0-or-later
 * SPDX-FileCopyrightText: 2026 D. Kevin Cameron
 *
 * svcdfs: the SPICE3 raw files of SPICE runs kept as stores, made when
 * they are read (svcd_spice.h).
 *
 *   svcdfs [-f] MOUNTPOINT        (returns once mounted; -f: stays)
 *   svcdfs -u MOUNTPOINT          (unmount)
 *   svcdfs --where                (where simulators mount it; shared or private)
 *
 * The mount shows the file system's directories by their absolute paths,
 * read-only, with the raw file X.raw beside each store X.svcd of a SPICE
 * run in them (and nothing else): MOUNTPOINT/home/u/run/tran1.raw is the
 * raw file of the store /home/u/run/tran1.svcd.  A simulator that writes
 * a store leaves a symbolic link to it where its raw file would have been
 * (svcd_spice_link_raw), and starts svcdfs if it is not mounted.
 *
 * A raw file is made whole when it is first looked at (its size is needed
 * then) and kept, in memory, until its store changes (that of a store whose
 * writer has not finished -- running, or killed -- is made at each look); up to $SVCDFS_CACHE
 * MiB (default 1024) of raw files no one has open are kept.  The root has
 * a file .svcdfs, which tells a writer that svcdfs is mounted there and
 * what it can do ("svcdfs N", SVCD_SPICE_FS_PROTO).
 *
 * Who may read what: the mount shows each directory with its owner and
 * mode, each symbolic link as one (an absolute target taken through the
 * mount), and a raw file with its store's owner, readable by those who may
 * read the store; the kernel checks them (default_permissions).  Where
 * /etc/fuse.conf has user_allow_other (or as root) the mount is shared
 * (allow_other), so other users read the raw files of the stores they may
 * read; else only its owner sees it.  SVCDFS_PRIVATE=1: not shared.
 */
#define _GNU_SOURCE
#define FUSE_USE_VERSION 31
#include <fuse.h>

#include "svcd_spice.h"

#include <dirent.h>
#include <stddef.h>
#include <errno.h>
#include <pthread.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/stat.h>
#include <sys/wait.h>
#include <time.h>
#include <unistd.h>

typedef struct ent {
    struct ent *next;
    char *store;
    struct timespec mtime; /* of the store's manifest when made */
    off_t msize;
    char *buf;
    size_t len;
    int refs;
    int live; /* the store's writer has not finished: made again each time */
    unsigned long used;
} ent;

static pthread_mutex_t lock = PTHREAD_MUTEX_INITIALIZER;
static char marker[32]; /* .svcdfs */
static ent *cache;
static unsigned long clock_ticks;
static size_t cache_limit = (size_t)1024 << 20;
static char *mount_path; /* (not shown in itself) */

static int under(const char *path, const char *top)
{
    size_t n = strlen(top);
    return n && !strncmp(path, top, n) && (path[n] == 0 || path[n] == '/' || !strcmp(top, "/"));
}

/* the svcdfs mounts there are (other users' too: going through one that
 * goes through this one would never end), from /proc/self/mountinfo, read
 * again a second after it was last read */
static pthread_mutex_t mounts_lock = PTHREAD_MUTEX_INITIALIZER;
static char **mounts;
static size_t n_mounts;
static struct timespec mounts_read;

static void unescape_mi(char *s)
{
    char *d = s;
    for (; *s; ++s, ++d) {
        if (s[0] == '\\' && s[1] >= '0' && s[1] <= '3' && s[2] >= '0' && s[2] <= '7' &&
            s[3] >= '0' && s[3] <= '7') {
            *d = (char)((s[1] - '0') << 6 | (s[2] - '0') << 3 | (s[3] - '0'));
            s += 3;
        } else {
            *d = *s;
        }
    }
    *d = 0;
}

static void read_mounts(void)
{
    struct timespec now;
    clock_gettime(CLOCK_MONOTONIC, &now);
    if (mounts_read.tv_sec && now.tv_sec - mounts_read.tv_sec < 1) return;
    FILE *f = fopen("/proc/self/mountinfo", "r");
    if (!f) return;
    for (size_t i = 0; i < n_mounts; ++i) free(mounts[i]);
    n_mounts = 0;
    char line[8192];
    while (fgets(line, sizeof line, f)) {
        char *dash = strstr(line, " - fuse.svcdfs ");
        if (!dash) continue;
        char *fld[5], *save = NULL, *p = line;
        int i;
        for (i = 0; i < 5; ++i, p = NULL)
            if (!(fld[i] = strtok_r(p, " ", &save))) break;
        if (i < 5) continue;
        unescape_mi(fld[4]);
        char **m = realloc(mounts, (n_mounts + 1) * sizeof *m);
        if (!m) break;
        mounts = m;
        if ((mounts[n_mounts] = strdup(fld[4]))) ++n_mounts;
    }
    fclose(f);
    mounts_read = now;
}

static int is_mount(const char *path)
{
    if (mount_path && under(path, mount_path)) return 1;
    pthread_mutex_lock(&mounts_lock);
    read_mounts();
    int r = 0;
    for (size_t i = 0; i < n_mounts && !r; ++i) r = under(path, mounts[i]);
    pthread_mutex_unlock(&mounts_lock);
    return r;
}

/* path (in the mount) of a raw file: the store's path, or NULL.  A real
 * directory named X.raw is a directory (a run's directory can be named so:
 * vamos's tests) */
static char *store_of(const char *path)
{
    size_t n = strlen(path);
    if (n < 5 || strcmp(path + n - 4, ".raw")) return NULL;
    /* (lstat: X.raw is mostly a writer's link into this mount, which stat
     * would follow back into svcdfs and wait for itself.  A link elsewhere
     * is followed.) */
    struct stat sb;
    if (lstat(path, &sb) == 0) {
        if (S_ISLNK(sb.st_mode)) {
            char t[4096];
            ssize_t k = readlink(path, t, sizeof t - 1);
            if (k > 0) {
                t[k] = 0;
                if (!(t[0] == '/' && is_mount(t)) && stat(path, &sb) == 0 && S_ISDIR(sb.st_mode)) return NULL;
            }
        } else if (S_ISDIR(sb.st_mode)) {
            return NULL;
        }
    }
    char *s = (char *)malloc(n + 2);
    if (!s) return NULL;
    memcpy(s, path, n - 4);
    strcpy(s + n - 4, ".svcd");
    return s;
}

static int manifest_stat(const char *store, struct stat *sb)
{
    char m[4096];
    if (snprintf(m, sizeof m, "%s/manifest", store) >= (int)sizeof m) return -1;
    return stat(m, sb);
}

static void evict(void)
{
    size_t total = 0;
    for (ent *e = cache; e; e = e->next) total += e->len;
    while (total > cache_limit) {
        ent **victim = NULL;
        for (ent **pe = &cache; *pe; pe = &(*pe)->next)
            if ((*pe)->refs == 0 && (!victim || (*pe)->used < (*victim)->used)) victim = pe;
        if (!victim) break;
        ent *e = *victim;
        *victim = e->next;
        total -= e->len;
        free(e->store);
        free(e->buf);
        free(e);
    }
}

/* The raw file of store, made or as it was made; with ref, held */
static ent *get(const char *store, int ref, int *eno)
{
    struct stat sb;
    if (manifest_stat(store, &sb) < 0) {
        *eno = ENOENT;
        return NULL;
    }
    pthread_mutex_lock(&lock);
    ent *e = cache;
    for (; e; e = e->next)
        if (!strcmp(e->store, store)) break;
    if (e && (e->live || e->mtime.tv_sec != sb.st_mtim.tv_sec ||
              e->mtime.tv_nsec != sb.st_mtim.tv_nsec || e->msize != sb.st_size)) {
        /* the store changed: a new one (an open file keeps its own) */
        if (e->refs == 0) {
            for (ent **pe = &cache; *pe; pe = &(*pe)->next)
                if (*pe == e) {
                    *pe = e->next;
                    break;
                }
            free(e->store);
            free(e->buf);
            free(e);
        } else {
            free(e->store);
            e->store = strdup("");
        }
        e = NULL;
    }
    if (!e) {
        char err[512] = "";
        char *buf;
        size_t len;
        pthread_mutex_unlock(&lock);
        int live = 0;
        if (!svcd_spice_is_run(store) ||
            svcd_spice_raw_mem(store, &buf, &len, &live, err, sizeof err) < 0) {
            *eno = ENOENT;
            return NULL;
        }
        pthread_mutex_lock(&lock);
        e = (ent *)calloc(1, sizeof *e);
        if (!e || !(e->store = strdup(store))) {
            free(e);
            free(buf);
            pthread_mutex_unlock(&lock);
            *eno = ENOMEM;
            return NULL;
        }
        e->mtime = sb.st_mtim;
        e->msize = sb.st_size;
        e->buf = buf;
        e->len = len;
        e->live = live;
        e->next = cache;
        cache = e;
    }
    e->used = ++clock_ticks;
    if (ref) e->refs++;
    evict();
    pthread_mutex_unlock(&lock);
    return e;
}

static void *fs_init(struct fuse_conn_info *conn, struct fuse_config *cfg)
{
    (void)conn;
    /* a raw file changes when its store does: look each time (a size
     * the kernel kept would cut a raw file made again short) */
    cfg->attr_timeout = 0.0;
    cfg->entry_timeout = 0.0;
    cfg->negative_timeout = 0.0;
    cfg->use_ino = 0;
    return NULL;
}

/* the permission bits of a raw file: a class may read it if it may list
 * and enter the store and read its manifest (as the store's files say:
 * the kernel checks them, default_permissions).  Owner and group are the
 * store's; where the manifest's differ, only what both give everyone. */
static mode_t raw_mode(const struct stat *sd, const struct stat *sm)
{
    mode_t m = 0;
    if (sd->st_uid == sm->st_uid && sd->st_gid == sm->st_gid) {
        for (int sh = 0; sh <= 6; sh += 3)
            if ((sd->st_mode >> sh & 5) == 5 && (sm->st_mode >> sh & 4)) m |= (mode_t)4 << sh;
    } else if ((sd->st_mode & 5) == 5 && (sm->st_mode & 4)) {
        m = 0444;
    }
    return m;
}

/* what a symbolic link in the mirror points at: an absolute target is
 * taken through the mount too (so the kernel checks every directory on the
 * way, as it would outside); n: the buffer's size */
static int mirror_link(const char *path, char *buf, size_t n)
{
    char t[4096];
    ssize_t k = readlink(path, t, sizeof t - 1);
    if (k < 0) return -errno;
    t[k] = 0;
    int w;
    if (t[0] == '/' && !is_mount(t))
        w = snprintf(buf, n, "%s%s", mount_path, t);
    else
        w = snprintf(buf, n, "%s", t);
    return w < 0 || (size_t)w >= n ? -ENAMETOOLONG : w;
}

static int fs_getattr(const char *path, struct stat *st, struct fuse_file_info *fi)
{
    (void)fi;
    memset(st, 0, sizeof *st);
    st->st_uid = getuid();
    st->st_gid = getgid();
    if (!strcmp(path, "/.svcdfs")) {
        st->st_mode = S_IFREG | 0444;
        st->st_nlink = 1;
        st->st_size = (off_t)strlen(marker);
        return 0;
    }
    if (is_mount(path)) return -ENOENT;
    char *store = store_of(path);
    if (store) {
        /* the store a directory of its own (not a link to one elsewhere,
         * whose directories the kernel would not check) */
        struct stat sd, sm;
        if (lstat(store, &sd) < 0 || !S_ISDIR(sd.st_mode)) {
            free(store);
            return -ENOENT;
        }
        int eno = 0;
        ent *e = get(store, 0, &eno);
        if (e && manifest_stat(store, &sm) == 0) {
            st->st_mode = S_IFREG | raw_mode(&sd, &sm);
            st->st_uid = sd.st_uid;
            st->st_gid = sd.st_gid;
            st->st_nlink = 1;
            st->st_size = (off_t)e->len;
            st->st_mtim = sm.st_mtim;
            st->st_ctim = sm.st_mtim;
            st->st_atim = sm.st_mtim;
        }
        free(store);
        return e ? 0 : -eno;
    }
    struct stat sb;
    if (lstat(path, &sb) < 0) return -errno;
    st->st_uid = sb.st_uid;
    st->st_gid = sb.st_gid;
    st->st_mtim = sb.st_mtim;
    st->st_ctim = sb.st_ctim;
    st->st_atim = sb.st_atim;
    if (S_ISLNK(sb.st_mode)) {
        char t[4096];
        int n = mirror_link(path, t, sizeof t);
        if (n < 0) return n;
        st->st_mode = S_IFLNK | 0777;
        st->st_nlink = 1;
        st->st_size = n;
        return 0;
    }
    if (!S_ISDIR(sb.st_mode)) return -ENOENT;
    /* the directory's own bits, read-only (sticky and set-id dropped) */
    st->st_mode = S_IFDIR | (sb.st_mode & 0555);
    st->st_nlink = 2;
    return 0;
}

static int fs_readlink(const char *path, char *buf, size_t size)
{
    if (is_mount(path)) return -ENOENT;
    int n = mirror_link(path, buf, size);
    return n < 0 ? n : 0;
}

static int fs_readdir(const char *path, void *buf, fuse_fill_dir_t fill, off_t off,
                      struct fuse_file_info *fi, enum fuse_readdir_flags flags)
{
    (void)off;
    (void)fi;
    (void)flags;
    if (is_mount(path)) return -ENOENT;
    DIR *d = opendir(path);
    if (!d) return -errno;
    fill(buf, ".", NULL, 0, 0);
    fill(buf, "..", NULL, 0, 0);
    if (!strcmp(path, "/")) fill(buf, ".svcdfs", NULL, 0, 0);
    struct dirent *de;
    while ((de = readdir(d))) {
        if (!strcmp(de->d_name, ".") || !strcmp(de->d_name, "..")) continue;
        char full[4096];
        if (snprintf(full, sizeof full, "%s/%s", strcmp(path, "/") ? path : "", de->d_name) >=
            (int)sizeof full)
            continue;
        struct stat sb;
        if (is_mount(full) || lstat(full, &sb) < 0) continue;
        if (S_ISLNK(sb.st_mode)) {
            /* a link to a directory (one to a file shows nothing here; nor
             * one into an svcdfs mount, which stat would follow into this
             * one or another: a writer's raw link is shown from its store) */
            char t[4096];
            ssize_t k = readlink(full, t, sizeof t - 1);
            if (k <= 0) continue;
            t[k] = 0;
            if (t[0] == '/' && is_mount(t)) continue;
            if (stat(full, &sb) == 0 && S_ISDIR(sb.st_mode)) fill(buf, de->d_name, NULL, 0, 0);
            continue;
        }
        if (!S_ISDIR(sb.st_mode)) continue;
        size_t n = strlen(de->d_name);
        if (n > 5 && !strcmp(de->d_name + n - 5, ".svcd")) {
            if (!svcd_spice_is_run(full)) continue;
            char name[NAME_MAX + 1];
            snprintf(name, sizeof name, "%.*s.raw", (int)(n - 5), de->d_name);
            fill(buf, name, NULL, 0, 0);
        } else {
            fill(buf, de->d_name, NULL, 0, 0);
        }
    }
    closedir(d);
    return 0;
}

static int fs_open(const char *path, struct fuse_file_info *fi)
{
    if ((fi->flags & O_ACCMODE) != O_RDONLY) return -EROFS;
    if (!strcmp(path, "/.svcdfs")) {
        fi->fh = 0;
        fi->direct_io = 1;
        return 0;
    }
    char *store = store_of(path);
    if (!store) return -ENOENT;
    int eno = 0;
    ent *e = get(store, 1, &eno);
    free(store);
    if (!e) return -eno;
    fi->fh = (uint64_t)(uintptr_t)e;
    /* the page cache holds what was made from the same store.  (A store
     * that is being written grows: a reader gets as much as the size it
     * was told, a whole header and the points then.  No direct I/O: readers
     * map raw files.) */
    fi->keep_cache = 0;
    return 0;
}

static int fs_read(const char *path, char *buf, size_t size, off_t off, struct fuse_file_info *fi)
{
    (void)path;
    ent *e = (ent *)(uintptr_t)fi->fh;
    if (!e) {
        /* .svcdfs */
        size_t n = strlen(marker);
        if (off < 0 || (size_t)off >= n) return 0;
        if (size > n - (size_t)off) size = n - (size_t)off;
        memcpy(buf, marker + off, size);
        return (int)size;
    }
    if (off < 0 || (size_t)off >= e->len) return 0;
    if (size > e->len - (size_t)off) size = e->len - (size_t)off;
    memcpy(buf, e->buf + off, size);
    return (int)size;
}

static int fs_release(const char *path, struct fuse_file_info *fi)
{
    (void)path;
    ent *e = (ent *)(uintptr_t)fi->fh;
    if (!e) return 0;
    pthread_mutex_lock(&lock);
    e->refs--;
    if (e->refs == 0 && e->store[0] == 0) {
        /* replaced while open */
        for (ent **pe = &cache; *pe; pe = &(*pe)->next)
            if (*pe == e) {
                *pe = e->next;
                break;
            }
        free(e->store);
        free(e->buf);
        free(e);
    }
    pthread_mutex_unlock(&lock);
    return 0;
}

static const struct fuse_operations ops = {
    .init = fs_init,
    .getattr = fs_getattr,
    .readlink = fs_readlink,
    .readdir = fs_readdir,
    .open = fs_open,
    .read = fs_read,
    .release = fs_release,
};

int main(int argc, char **argv)
{
    int fg = 0;
    const char *mnt = NULL;
    for (int i = 1; i < argc; ++i) {
        if (!strcmp(argv[i], "-f")) {
            fg = 1;
        } else if (!strcmp(argv[i], "-u") && i + 1 < argc) {
            execlp("fusermount3", "fusermount3", "-u", argv[i + 1], (char *)NULL);
            perror("svcdfs: fusermount3");
            return 1;
        } else if (!strcmp(argv[i], "--where")) {
            /* where a simulator mounts it, and whether other users read
             * the raw files there */
            char w[4096];
            if (svcd_spice_fs_mount(w, sizeof w) < 0) return 1;
            printf("%s %s\n", w, svcd_spice_fs_shared() ? "shared" : "private");
            return 0;
        } else if (!strcmp(argv[i], "-h") || !strcmp(argv[i], "--help")) {
            printf("usage: svcdfs [-f] MOUNTPOINT | svcdfs -u MOUNTPOINT | svcdfs --where\n");
            return 0;
        } else if (!mnt) {
            mnt = argv[i];
        } else {
            fprintf(stderr, "usage: svcdfs [-f] MOUNTPOINT | svcdfs -u MOUNTPOINT\n");
            return 2;
        }
    }
    if (!mnt) {
        fprintf(stderr, "usage: svcdfs [-f] MOUNTPOINT | svcdfs -u MOUNTPOINT\n");
        return 2;
    }
    mount_path = realpath(mnt, NULL);
    /* (SVCDFS_TEST_PROTO: what the marker says, for the tests of a writer
     * that finds an older svcdfs) */
    const char *tp = getenv("SVCDFS_TEST_PROTO");
    snprintf(marker, sizeof marker, "svcdfs %d\n", tp && *tp ? atoi(tp) : SVCD_SPICE_FS_PROTO);
    const char *c = getenv("SVCDFS_CACHE");
    if (c && atol(c) > 0) cache_limit = (size_t)atol(c) << 20;
    /* Other users read raw files too where fuse.conf lets a user's mount
     * be shared (user_allow_other; root may anyway): allow_other, with the
     * kernel checking the owners and modes svcdfs reports, which are the
     * files' own (default_permissions, on in either case).
     * SVCDFS_PRIVATE=1: not shared (svcd_spice_fs_shared). */
    int shared = svcd_spice_fs_shared();
    char *fargv[] = {argv[0], (char *)mnt, "-o",
                     shared ? "ro,fsname=svcdfs,subtype=svcdfs,auto_unmount,default_permissions,allow_other"
                            : "ro,fsname=svcdfs,subtype=svcdfs,auto_unmount,default_permissions",
                     fg ? "-f" : NULL, NULL};
    int fargc = fg ? 5 : 4;
    /* As fuse_main(), declaring the oldest libfuse 3 that has the
     * versioned entry (3.17), not the headers' own: the operations here
     * are all 3.0's, and a system libfuse older than the headers then
     * runs them without a warning */
    struct libfuse_version v = {3, 17, 0, 0};
    /* (the operations up to lseek: a 3.17 library has no statx) */
    const size_t op_size = offsetof(struct fuse_operations, lseek) + sizeof ops.lseek;
    return fuse_main_real_versioned(fargc, fargv, &ops, op_size, &v, NULL);
}
