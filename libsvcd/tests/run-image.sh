#!/bin/sh
# SPDX-License-Identifier: GPL-3.0-or-later
# Stores after the run: svcd repack (the same events in smaller segments;
# a running store refused), and in images, without root (tools/svcd-image):
# pack into ext4 (qcow2 and bare) and squashfs, mount read-only and
# writable, a run written into a mounted image, unpack, serve over NBD,
# and with an index the stores found in the image and its run fields
# brought back.  Parts whose tools are missing are skipped and said so.
#
# tests/run-image.sh [WORK]   (without WORK: a directory of its own, removed)
set -u
here=$(cd "$(dirname "$0")/.." && pwd)
if [ $# -ge 1 ]; then W=$1; own=; else W=$(mktemp -d); own=1; fi
mkdir -p "$W"; W=$(cd "$W" && pwd)
B=${SVCD_BUILD:-$here/build}
svcd=$B/svcd
rt=$B/spice_rt
[ -x "$svcd" ] && [ -x "$rt" ] && [ -x "$B/svcd-image" ] ||
    { echo "run-image: build first (smak build/svcd build/svcd-image build/spice_rt)" >&2; exit 2; }
unset SVCD_INDEX SVCD_SEGMENT SVCD_INTERVAL SVCD_CACHE SVCD_CTL SVCD_PAUSE SVCD_RECORD SVCD_DEFER SVCD_ZSTD SVCD_NOFORK SVCD_SAVERS SVCD_SYNC SVCD_RAW
export SVCD_CACHE_DIR=$W/shm
export XDG_RUNTIME_DIR=$W/run   # the mounts' state: this test's own
mkdir -p "$XDG_RUNTIME_DIR"; chmod 700 "$XDG_RUNTIME_DIR"
PATH=$PATH:/usr/sbin:/sbin
fails=0
ok() { echo "ok   $1"; }
bad() { echo "FAIL $1"; fails=$((fails + 1)); }
skip() { echo "skip $1"; }
spid=
done_() {
    for m in "$W"/m*; do
        [ -d "$m" ] && grep -q " $m " /proc/self/mountinfo 2>/dev/null && "$svcd" umount "$m" >/dev/null 2>&1
    done
    [ -n "$spid" ] && kill "$spid" 2>/dev/null
    [ -n "$own" ] && rm -rf "${W:?}"
}
trap done_ EXIT
rm -rf "${W:?}/src" "${W:?}/rp" "${W:?}/shm" "${W:?}"/m* "${W:?}"/*.qcow2 "${W:?}"/*.img "${W:?}"/*.sqfs "${W:?}/out"

# The stores: a transient, an AC sweep, a sweep of two runs
mkdir -p "$W/src"
SVCD_RAW=file "$rt" "$W/src" link "$W/src/run.raw" >"$W/src.out" 2>&1 || { cat "$W/src.out"; exit 1; }
rm -f "$W"/src/*.raw
rm -rf "${W:?}/src/old-ac.svcd"
events() { "$svcd" export-events "$1" -o "$2" >/dev/null 2>&1; }
for s in run ac sweep; do events "$W/src/$s.svcd" "$W/src-$s.ev" || bad "export-events $s"; done

#----------------------------------------------------------------------
# repack
mkdir -p "$W/rp"
cp -a "$W/src/run.svcd" "$W/rp/run.svcd"
before=$(du -b "$W"/rp/run.svcd/*.seg | awk '{s += $1} END {print s}')
if "$svcd" repack "$W/rp/run.svcd" >"$W/rp.out" 2>&1 && "$svcd" check "$W/rp/run.svcd" >/dev/null 2>&1 &&
   events "$W/rp/run.svcd" "$W/rp.ev" && cmp -s "$W/rp.ev" "$W/src-run.ev"; then
    ok "repack: the same events ($(cat "$W/rp.out" | sed 's/^.*: //'))"
else
    bad "repack: the same events"; cat "$W/rp.out"
fi
after=$(du -b "$W"/rp/run.svcd/*.seg | awk '{s += $1} END {print s}')
if [ "$after" -le "$before" ]; then ok "repack: not larger ($before -> $after)"; else bad "repack: larger ($before -> $after)"; fi
# the manifest has the new sizes
m_ok=1
while read -r name seq t0 t1 loglen total; do
    [ "$(stat -c %s "$W/rp/run.svcd/$name")" = "$total" ] || m_ok=0
done <"$W/rp/run.svcd/manifest"
if [ $m_ok = 1 ]; then ok "repack: the manifest has the segments' sizes"; else bad "repack: the manifest has the segments' sizes"; fi
# a store being written is refused
cp -a "$W/src/ac.svcd" "$W/rp/busy.svcd"
sed -i -e "s/^state .*/state running/" -e "s/^pid .*/pid $$/" "$W/rp/busy.svcd/ident"
if ! "$svcd" repack "$W/rp/busy.svcd" >"$W/busy.out" 2>&1 && grep -q 'being written' "$W/busy.out"; then
    ok "repack: a store whose writer runs is refused"
else
    bad "repack: a store whose writer runs is refused"; cat "$W/busy.out"
fi
# one whose writer died is not
sed -i -e "s/^pid .*/pid 999999999/" "$W/rp/busy.svcd/ident"
if "$svcd" repack "$W/rp/busy.svcd" >/dev/null 2>&1; then ok "repack: a store whose writer died"; else bad "repack: a store whose writer died"; fi

#----------------------------------------------------------------------
# images
have() { command -v "$1" >/dev/null 2>&1; }
if ! have qemu-img || ! have qemu-storage-daemon || ! have mke2fs || ! have fuse2fs || ! have fusermount3 ||
   [ ! -w /dev/fuse ]; then
    skip "images: needs qemu-img, qemu-storage-daemon, mke2fs, fuse2fs, fusermount3 and /dev/fuse"
    echo "run-image: $fails failed"
    [ $fails = 0 ]; exit $?
fi
same_events() { # DIR: the stores in it hold the sources' events
    for s in run ac sweep; do
        events "$1/$s.svcd" "$W/got-$s.ev" && cmp -s "$W/got-$s.ev" "$W/src-$s.ev" || return 1
    done
}
mounted() { grep -q " $1 " /proc/self/mountinfo; }

# a live image: ext4 in qcow2
mkdir -p "$W/m1"
if "$svcd" pack -o "$W/live.qcow2" "$W/src/run.svcd" "$W/src/ac.svcd" "$W/src/sweep.svcd" >"$W/pack.out" 2>&1 &&
   [ "$(qemu-img info "$W/live.qcow2" | sed -n 's/^file format: //p')" = qcow2 ]; then
    ok "pack: ext4 in qcow2 ($(sed 's/^.*(//; s/)$//' "$W/pack.out"))"
else
    bad "pack: ext4 in qcow2"; cat "$W/pack.out"
fi
if "$svcd" mount "$W/live.qcow2" "$W/m1" >"$W/mount.out" 2>&1 && mounted "$W/m1" && same_events "$W/m1" &&
   "$svcd" check "$W/m1/ac.svcd" >/dev/null 2>&1; then
    ok "mount: read-only, the stores as they were"
else
    bad "mount: read-only, the stores as they were"; cat "$W/mount.out"
fi
if ! touch "$W/m1/x" 2>/dev/null; then ok "mount: read-only is read-only"; else bad "mount: read-only is read-only"; fi
if "$svcd" mounts | grep -q "^$W/m1  $W/live.qcow2  ext4 ro$"; then ok "mounts"; else bad "mounts"; "$svcd" mounts; fi
if "$svcd" umount "$W/m1" >/dev/null && ! mounted "$W/m1" && [ -z "$(ls "$XDG_RUNTIME_DIR"/svcd-image-*/ 2>/dev/null)" ] &&
   ! pgrep -u "$(id -u)" -f "qemu-storage-daemon.*$W/live.qcow2" >/dev/null; then
    ok "umount: the file system, the disk and the state gone"
else
    bad "umount: the file system, the disk and the state gone"
fi

# writable: a run written into the image stays there
if "$svcd" mount --rw "$W/live.qcow2" "$W/m1" >/dev/null 2>&1 && mkdir "$W/m1/later" &&
   SVCD_RAW=file "$rt" "$W/m1/later" link "$W/m1/later/run.raw" >/dev/null 2>&1 &&
   "$svcd" umount "$W/m1" >/dev/null && "$svcd" mount "$W/live.qcow2" "$W/m1" >/dev/null 2>&1 &&
   "$svcd" check "$W/m1/later/run.svcd" >/dev/null 2>&1 && "$svcd" check "$W/m1/later/ac.svcd" >/dev/null 2>&1 &&
   qemu-img check "$W/live.qcow2" >/dev/null 2>&1; then
    ok "mount --rw: a run written into the image, there after a remount"
else
    bad "mount --rw: a run written into the image, there after a remount"
fi
"$svcd" umount "$W/m1" >/dev/null 2>&1

# a bare ext4 file (no qemu-storage-daemon)
if "$svcd" pack -o "$W/bare.img" "$W/src/run.svcd" "$W/src/ac.svcd" "$W/src/sweep.svcd" >/dev/null 2>&1 &&
   "$svcd" mount "$W/bare.img" "$W/m1" >/dev/null 2>&1 && same_events "$W/m1" && [ ! -e "$(ls -d "$XDG_RUNTIME_DIR"/svcd-image-*/m*)/blk" ]; then
    ok "pack and mount: a bare ext4 file"
else
    bad "pack and mount: a bare ext4 file"
fi
"$svcd" umount "$W/m1" >/dev/null 2>&1

# unpack: the files as they were packed
if "$svcd" unpack "$W/live.qcow2" -o "$W/out" >/dev/null 2>&1 &&
   diff -r "$W/src/run.svcd" "$W/out/run.svcd" >/dev/null && diff -r "$W/src/ac.svcd" "$W/out/ac.svcd" >/dev/null &&
   [ -d "$W/out/later" ]; then
    ok "unpack"
else
    bad "unpack"
fi

# an archive: repacked stores in squashfs; the sources untouched
sq=
have mksquashfs && sq=1
[ -n "${SVCD_MKSQUASHFS:-}" ] && [ -x "$SVCD_MKSQUASHFS" ] && sq=1
if [ -n "$sq" ] && have squashfuse; then
    sums=$(cat "$W"/src/*.svcd/*.seg | cksum)
    if "$svcd" pack --archive -o "$W/arch.qcow2" "$W/src/run.svcd" "$W/src/ac.svcd" "$W/src/sweep.svcd" >"$W/arch.out" 2>&1 &&
       "$svcd" mount "$W/arch.qcow2" "$W/m1" >/dev/null 2>&1 && same_events "$W/m1" &&
       "$svcd" mounts | grep -q "squashfs ro$"; then
        ok "pack --archive: squashfs in qcow2, the same events ($(sed 's/^.*(//; s/)$//' "$W/arch.out"))"
    else
        bad "pack --archive: squashfs in qcow2, the same events"; cat "$W/arch.out"
    fi
    "$svcd" umount "$W/m1" >/dev/null 2>&1
    if [ "$(cat "$W"/src/*.svcd/*.seg | cksum)" = "$sums" ]; then ok "pack --archive: the sources untouched"; else bad "pack --archive: the sources untouched"; fi
    if ! "$svcd" mount --rw "$W/arch.qcow2" "$W/m1" >/dev/null 2>&1 && ! mounted "$W/m1" &&
       [ -z "$(ls "$XDG_RUNTIME_DIR"/svcd-image-*/ 2>/dev/null)" ]; then
        ok "mount --rw of a squashfs image refused, nothing left"
    else
        bad "mount --rw of a squashfs image refused, nothing left"; "$svcd" umount "$W/m1" >/dev/null 2>&1
    fi
else
    skip "pack --archive: needs mksquashfs (squashfs-tools, or SVCD_MKSQUASHFS) and squashfuse"
fi

# serve over NBD, on a unix socket
"$svcd" serve --socket "$W/nbd.sock" "$W/live.qcow2" >"$W/serve.out" 2>&1 &
spid=$!
n=0; while [ ! -S "$W/nbd.sock" ] && [ $n -lt 100 ]; do n=$((n + 1)); sleep 0.1; done
url=$(sed -n 's/^serving: svcd mount \(.*\) DIR$/\1/p' "$W/serve.out")
if [ -n "$url" ] && "$svcd" mount "$url" "$W/m1" >/dev/null 2>&1 && same_events "$W/m1"; then
    ok "serve and mount over NBD ($url)"
else
    bad "serve and mount over NBD"; cat "$W/serve.out"
fi
"$svcd" umount "$W/m1" >/dev/null 2>&1
kill "$spid" 2>/dev/null; wait "$spid" 2>/dev/null; spid=

# a dead mount (its processes killed) is cleared by umount
if "$svcd" mount "$W/live.qcow2" "$W/m1" >/dev/null 2>&1; then
    st=$(ls -d "$XDG_RUNTIME_DIR"/svcd-image-*/m*)
    kill -9 "$(cat "$st/fs.pid")" "$(cat "$st/qsd.pid")" 2>/dev/null
    sleep 0.3
    if "$svcd" umount "$W/m1" >/dev/null 2>&1 && ! mounted "$W/m1" && [ ! -d "$st" ]; then
        ok "umount of a mount whose processes died"
    else
        bad "umount of a mount whose processes died"
        fusermount3 -uz "$W/m1" 2>/dev/null; fusermount3 -uz "$st/blk" 2>/dev/null
    fi
fi

#----------------------------------------------------------------------
# with an index: the image carries its runs' fields; mounted, its stores
# are found where they are and the image is noted
srv=${VALKEY_SERVER:-}
for c in valkey-server redis-server $HOME/.local/valkey-*/usr/bin/valkey-server; do
    [ -n "$srv" ] && break
    command -v "$c" >/dev/null 2>&1 && srv=$(command -v "$c")
done
if [ -n "$srv" ]; then
    cli=$(dirname "$srv")/valkey-cli; [ -x "$cli" ] || cli=$(dirname "$srv")/redis-cli
    sock=$W/index.sock; rm -f "$sock"
    "$srv" --port 0 --unixsocket "$sock" --save '' --appendonly no --dir "$W" --logfile "$W/server.log" &
    spid=$!
    n=0; while ! "$cli" -s "$sock" ping >/dev/null 2>&1 && [ $n -lt 100 ]; do n=$((n + 1)); sleep 0.05; done
    export SVCD_INDEX=unix:$sock
    q() { "$cli" -s "$sock" "$@"; }
    run=$(sed -n 's/^run //p' "$W/src/ac.svcd/ident")
    "$svcd" reindex "$W/src" >/dev/null && "$svcd" set "$run" result=fail "note=a	tab" >/dev/null
    "$svcd" pack -o "$W/ix.qcow2" "$W/src/ac.svcd" >/dev/null 2>&1
    q flushall >/dev/null
    "$svcd" mount "$W/ix.qcow2" "$W/m1" >"$W/ixmount.out" 2>&1
    slice=$(q keys "wdb:slice:$run:*" | head -1)
    if [ "$(q hget "$slice" path)" = "$W/m1/ac.svcd" ] && [ "$(q hget "$slice" image)" = "$(hostname):$W/ix.qcow2" ] &&
       [ "$(q hget "$slice" written_at)" = "$W/src/ac.svcd" ]; then
        ok "mount with an index: the store found in the image"
    else
        bad "mount with an index: the store found in the image"; cat "$W/ixmount.out"; q hgetall "$slice"
    fi
    if [ "$(q hget "wdb:run:$run" result)" = fail ] && [ "$(q hget "wdb:run:$run" note)" = "a	tab" ]; then
        ok "mount with an index: the run's fields from the image"
    else
        bad "mount with an index: the run's fields from the image"
    fi
    "$svcd" umount "$W/m1" >/dev/null 2>&1
    if "$svcd" find "$run" | grep -q "in image $(hostname):$W/ix.qcow2 (svcd mount IMAGE DIR)"; then
        ok "find: a store in an image that is not mounted"
    else
        bad "find: a store in an image that is not mounted"; "$svcd" find "$run"
    fi
    unset SVCD_INDEX
    kill "$spid" 2>/dev/null; wait "$spid" 2>/dev/null; spid=
else
    skip "index: no valkey-server or redis-server"
fi

echo "run-image: $fails failed"
[ $fails = 0 ]
