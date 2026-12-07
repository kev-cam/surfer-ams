/* SPDX-License-Identifier: GPL-3.0-or-later
 * SPDX-FileCopyrightText: 2026 D. Kevin Cameron
 *
 * Snapshot ring.  Per slot: the entry number it holds (published), and how
 * many releases it still needs.  Waiting spins briefly, then sleeps in
 * short steps; consumers also give up if the producer process is gone.
 */
#include "svcd_ring.h"
#include "svcd_internal.h"

#include <signal.h>
#include <stdlib.h>
#include <string.h>
#include <errno.h>
#include <sys/mman.h>
#include <sys/wait.h>
#include <time.h>
#include <unistd.h>

typedef struct svcd_ring_slot {
    uint64_t entry;   /* entry number + 1 when published, 0 when empty */
    int32_t pending;  /* releases still needed */
    int32_t pad;
    svcd_ring_entry hdr;
} svcd_ring_slot;

struct svcd_ring {
    size_t nslots;
    size_t slot_bytes;
    size_t stride;
    size_t map_bytes;
    pid_t producer;
    int failed;
    uint64_t end; /* nentries + 1 once closed, 0 while open */
    int nwatch;   /* producer side: watched consumers */
    pid_t watch[64];
    int wstatus[64];
    int reaped[64];
    char *base; /* slot headers first, then payloads */
};

/* The descriptor sits at the start of the shared map, slot headers after it */
#define SVCD_RING_DESC_BYTES ((sizeof(struct svcd_ring) + 63) & ~(size_t)63)
#define SVCD_RING_HDR_BYTES(n) ((((n) * sizeof(svcd_ring_slot)) + 4095) & ~(size_t)4095)

static svcd_ring_slot *svcd_ring_slot_at(svcd_ring *r, uint64_t e)
{
    return (svcd_ring_slot *)(r->base + SVCD_RING_DESC_BYTES) + (e % r->nslots);
}

static void *svcd_ring_payload(svcd_ring *r, uint64_t e)
{
    return r->base + SVCD_RING_DESC_BYTES + SVCD_RING_HDR_BYTES(r->nslots) + (e % r->nslots) * r->stride;
}

svcd_ring *svcd_ring_create(size_t nslots, size_t slot_bytes)
{
    size_t stride = (slot_bytes + 63) & ~(size_t)63;
    size_t bytes = SVCD_RING_DESC_BYTES + SVCD_RING_HDR_BYTES(nslots) + nslots * stride;
    void *p = mmap(NULL, bytes, PROT_READ | PROT_WRITE, MAP_SHARED | MAP_ANONYMOUS | MAP_NORESERVE,
                   -1, 0);
    if (p == MAP_FAILED) return NULL;
    /* The ring descriptor itself lives at the start of the shared map, so
     * the failure flag is shared too. */
    svcd_ring *r = (svcd_ring *)p;
    r->nslots = nslots;
    r->slot_bytes = slot_bytes;
    r->stride = stride;
    r->map_bytes = bytes;
    r->producer = getpid();
    r->failed = 0;
    r->end = 0;
    r->nwatch = 0;
    r->base = (char *)p;
    return r;
}

void svcd_ring_destroy(svcd_ring *r)
{
    if (r) munmap(r->base, r->map_bytes);
}

size_t svcd_ring_slots(const svcd_ring *r) { return r->nslots; }

static void svcd_ring_pause(unsigned *spins)
{
    if (++*spins < 200) {
#if defined(__x86_64__) || defined(__i386__)
        __builtin_ia32_pause();
#endif
        return;
    }
    struct timespec ts = {0, *spins < 2000 ? 20000 : 200000};
    nanosleep(&ts, NULL);
}

void svcd_ring_watch(svcd_ring *r, int pid)
{
    if (r->nwatch < 64) {
        r->watch[r->nwatch] = pid;
        r->reaped[r->nwatch] = 0;
        r->wstatus[r->nwatch] = 0;
        ++r->nwatch;
    }
}

/* Collect exited consumers; 1 if any exited (all exits before close are
 * failures: consumers only finish at the end of the stream) */
static int svcd_ring_poll_watch(svcd_ring *r, int block)
{
    int any = 0;
    for (int i = 0; i < r->nwatch; ++i) {
        if (r->reaped[i]) continue;
        int st = 0;
        pid_t p;
        do p = waitpid(r->watch[i], &st, block ? 0 : WNOHANG);
        while (p < 0 && errno == EINTR);
        if (p == r->watch[i] || (p < 0 && errno == ECHILD)) {
            r->reaped[i] = 1;
            r->wstatus[i] = p < 0 ? -1 : st;
            any = 1;
        }
    }
    return any;
}

int svcd_ring_reap(svcd_ring *r)
{
    svcd_ring_poll_watch(r, 1);
    int bad = 0;
    for (int i = 0; i < r->nwatch; ++i)
        if (r->wstatus[i] == -1 || !WIFEXITED(r->wstatus[i]) || WEXITSTATUS(r->wstatus[i]) != 0) bad = 1;
    return bad ? -1 : 0;
}

void *svcd_ring_acquire(svcd_ring *r, uint64_t e)
{
    svcd_ring_slot *s = svcd_ring_slot_at(r, e);
    unsigned spins = 0;
    while (__atomic_load_n(&s->entry, __ATOMIC_ACQUIRE) != 0
           && __atomic_load_n(&s->pending, __ATOMIC_ACQUIRE) > 0) {
        if (__atomic_load_n(&r->failed, __ATOMIC_RELAXED)) return NULL;
        if ((spins & 255) == 255 && svcd_ring_poll_watch(r, 0)) {
            svcd_ring_fail(r);
            return NULL;
        }
        svcd_ring_pause(&spins);
    }
    return svcd_ring_payload(r, e);
}

void svcd_ring_publish(svcd_ring *r, uint64_t e, const svcd_ring_entry *hdr, int readers)
{
    svcd_ring_slot *s = svcd_ring_slot_at(r, e);
    s->hdr = *hdr;
    __atomic_store_n(&s->pending, readers, __ATOMIC_RELAXED);
    __atomic_store_n(&s->entry, e + 1, __ATOMIC_RELEASE);
}

const void *svcd_ring_wait(svcd_ring *r, uint64_t e, svcd_ring_entry *hdr)
{
    svcd_ring_slot *s = svcd_ring_slot_at(r, e);
    unsigned spins = 0;
    static const char none = 0;
    while (__atomic_load_n(&s->entry, __ATOMIC_ACQUIRE) != e + 1) {
        uint64_t end = __atomic_load_n(&r->end, __ATOMIC_ACQUIRE);
        if (end && e >= end - 1) {
            memset(hdr, 0, sizeof *hdr);
            hdr->kind = SVCD_RING_END;
            return &none;
        }
        if (__atomic_load_n(&r->failed, __ATOMIC_RELAXED)) return NULL;
        if ((spins & 1023) == 1023 && kill(r->producer, 0) != 0) return NULL;
        svcd_ring_pause(&spins);
    }
    *hdr = s->hdr;
    return svcd_ring_payload(r, e);
}

void svcd_ring_release(svcd_ring *r, uint64_t e)
{
    __atomic_sub_fetch(&svcd_ring_slot_at(r, e)->pending, 1, __ATOMIC_ACQ_REL);
}

void svcd_ring_close(svcd_ring *r, uint64_t nentries)
{
    __atomic_store_n(&r->end, nentries + 1, __ATOMIC_RELEASE);
}

void svcd_ring_fail(svcd_ring *r) { __atomic_store_n(&r->failed, 1, __ATOMIC_RELEASE); }
int svcd_ring_failed(const svcd_ring *r) { return __atomic_load_n(&r->failed, __ATOMIC_ACQUIRE); }
