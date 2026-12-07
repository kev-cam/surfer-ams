/* SPDX-License-Identifier: GPL-3.0-or-later
 * SPDX-FileCopyrightText: 2026 D. Kevin Cameron
 *
 * Snapshot ring: fixed-size slots in shared memory, written by one
 * producer (the simulation thread) and read by consumer processes forked
 * from it.  Entry e lives in slot e % nslots.  The producer may reuse a
 * slot once every reader the entry was published for has released it.
 */
#ifndef SVCD_RING_H
#define SVCD_RING_H

#include <stddef.h>
#include <stdint.h>

#ifdef __cplusplus
extern "C" {
#endif

typedef struct svcd_ring svcd_ring;

typedef struct svcd_ring_entry {
    uint32_t kind;  /* writer-defined; SVCD_RING_END ends the stream */
    uint32_t flags;
    uint64_t time;
    uint64_t arg;
} svcd_ring_entry;

#define SVCD_RING_END 0xffffffffu

svcd_ring *svcd_ring_create(size_t nslots, size_t slot_bytes);
void svcd_ring_destroy(svcd_ring *r);
size_t svcd_ring_slots(const svcd_ring *r);

/* Producer: wait until entry e's slot is free, return its payload. */
void *svcd_ring_acquire(svcd_ring *r, uint64_t e);
/* Producer: publish entry e for `readers` releases. */
void svcd_ring_publish(svcd_ring *r, uint64_t e, const svcd_ring_entry *hdr, int readers);

/* Consumer: wait until entry e is published; NULL if the ring was
 * abandoned (producer died).  *hdr gets the header. */
const void *svcd_ring_wait(svcd_ring *r, uint64_t e, svcd_ring_entry *hdr);
void svcd_ring_release(svcd_ring *r, uint64_t e);

/* Producer: no entries from `nentries` on; waiting consumers get kind
 * SVCD_RING_END for them. */
void svcd_ring_close(svcd_ring *r, uint64_t nentries);

/* Producer: watch consumer process `pid` (a child).  If it exits before
 * the ring is closed, the ring fails (acquire returns NULL).  At most 64. */
void svcd_ring_watch(svcd_ring *r, int pid);
/* Producer: wait for every watched consumer; 0 if all exited with 0. */
int svcd_ring_reap(svcd_ring *r);

/* A consumer reports failure; producers stop waiting on it. */
void svcd_ring_fail(svcd_ring *r);
int svcd_ring_failed(const svcd_ring *r);

#ifdef __cplusplus
}
#endif

#endif
