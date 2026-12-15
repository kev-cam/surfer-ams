#!/bin/sh
# SPDX-License-Identifier: GPL-3.0-or-later
# A SPICE run as a store (svcd_spice.h): tests/spice_rt.c writes a
# transient run and reads back the raw file the simulator would have
# written, byte for byte, and the straight line between two points; then
# the raw file where the simulator would have put it: written as a file
# (SVCD_RAW=file), not at all (SVCD_RAW=none), and -- where FUSE can be
# had -- a symbolic link into svcdfs, mounted on demand, that follows the
# store when it is written again.  `svcd export-raw` gives the same bytes.
#
# tests/run-spice.sh [WORK]   (without WORK: a directory of its own, removed)
set -u
here=$(cd "$(dirname "$0")/.." && pwd)
if [ $# -ge 1 ]; then W=$1; own=; else W=$(mktemp -d); own=1; fi
mkdir -p "$W"; W=$(cd "$W" && pwd)
B=${SVCD_BUILD:-$here/build}
svcd=$B/svcd
rt=$B/spice_rt
[ -x "$rt" ] && [ -x "$svcd" ] || { echo "run-spice: build first (smak build/svcd build/spice_rt)" >&2; exit 2; }
unset SVCD_INDEX SVCD_SEGMENT SVCD_INTERVAL SVCD_CACHE SVCD_CTL SVCD_PAUSE SVCD_RECORD SVCD_DEFER SVCD_ZSTD SVCD_NOFORK SVCD_SAVERS SVCD_SYNC SVCD_RAW
export SVCD_CACHE_DIR=$W/shm
export SVCDFS_MOUNT=$W/mnt SVCDFS=$B/svcdfs
fails=0
ok() { echo "ok   $1"; }
bad() { echo "FAIL $1"; fails=$((fails + 1)); }
done_() {
    [ -x "$SVCDFS" ] && grep -q " $W/mnt " /proc/self/mountinfo 2>/dev/null && "$SVCDFS" -u "$W/mnt"
    [ -n "$own" ] && rm -rf "${W:?}"
}
trap done_ EXIT
rm -rf "${W:?}/file" "${W:?}/none" "${W:?}/link" "${W:?}/shm"

# the raw file written as a file
mkdir -p "$W/file"
if SVCD_RAW=file "$rt" "$W/file" link "$W/file/run.raw" >"$W/file.out" 2>&1 &&
   grep -q ': file, identical' "$W/file.out" && grep -q '^sweep: .*identical' "$W/file.out" &&
   grep -q '^empty: .*identical' "$W/file.out" &&
   [ -f "$W/file/run.raw" ] && [ ! -L "$W/file/run.raw" ]; then
    ok "round trip, raw file written as a file; a sweep (time second); no points"
else
    bad "round trip, raw file written as a file; a sweep (time second); no points"; cat "$W/file.out"
fi
# an AC run's times are Hz: svcd prints and reads them so
if grep -q '^ac: axis frequency (Hz)$' "$W/file.out" && grep -q '^axis: units ok$' "$W/file.out" &&
   "$svcd" info "$W/file/ac.svcd" >"$W/ac-info.out" 2>&1 &&
   grep -q '^axis      frequency (Hz)$' "$W/ac-info.out" && grep -q '^unit      1 uHz$' "$W/ac-info.out" &&
   grep -q '^frequency 1000000 \.\. .*(1Hz \.\. ' "$W/ac-info.out" &&
   "$svcd" eval "$W/file/ac.svcd" 1kHz 'ac1.re(v(out))' >"$W/ac-eval.out" 2>&1 &&
   grep -q '^ac1.re(v(out)) 3fe0000000000000 0.5 ' "$W/ac-eval.out" &&
   ! "$svcd" eval "$W/file/ac.svcd" 1ms >/dev/null 2>&1 &&
   "$svcd" diff "$W/file/ac.svcd" "$W/file/ac.svcd" --end 1MHz >"$W/ac-diff.out" 2>&1 &&
   grep -q 'compared to 1MHz$' "$W/ac-diff.out"; then
    ok "an AC store's axis is frequency: svcd info, eval and diff in Hz"
else
    bad "an AC store's axis is frequency: svcd info, eval and diff in Hz"; cat "$W/ac-info.out" "$W/ac-eval.out" "$W/ac-diff.out" 2>/dev/null
fi
"$svcd" diff "$W/file/ac.svcd" "$W/file/run.svcd" >"$W/ac-tran.out" 2>&1
if [ $? -eq 2 ] && grep -q 'not comparable' "$W/ac-tran.out"; then
    ok "svcd diff of a frequency sweep and a transient: not comparable"
else
    bad "svcd diff of a frequency sweep and a transient: not comparable"; cat "$W/ac-tran.out"
fi
if "$svcd" export-raw "$W/file/run.svcd" -o "$W/file/export.raw" && cmp -s "$W/file/export.raw" "$W/file/run.raw"; then
    ok "svcd export-raw"
else
    bad "svcd export-raw"
fi
if "$svcd" check "$W/file/run.svcd" >/dev/null 2>&1; then ok "svcd check"; else bad "svcd check"; fi
if ! "$svcd" export-raw "$here/tests/golden/does-not-exist.svcd" >/dev/null 2>&1; then
    ok "export-raw of no store fails"
else
    bad "export-raw of no store fails"
fi

# the same under AddressSanitizer (where the compiler has it): the raw
# file is made from the store's own memory
asan=$W/spice_rt_asan
if ${CC:-cc} -O1 -g -fsanitize=address,undefined -fno-omit-frame-pointer -I"$here/include" -I"$here/src" \
       -ffp-contract=off -o "$asan" "$here/tests/spice_rt.c" "$here/src/svcd_util.c" "$here/src/svcd_cache.c" \
       "$here/src/svcd_ctl.c" "$here/src/svcd_writer.c" "$here/src/svcd_reader.c" "$here/src/svcd_nvc.c" \
       "$here/src/svcd_nvcw.c" "$here/src/svcd_spice.c" "$here/src/svcd_spice_raw.c" "$here/src/svcd_index.c" -lm -ldl 2>/dev/null; then
    rm -rf "${W:?}/asan"; mkdir -p "$W/asan"
    if SVCD_NOFORK=1 SVCD_RAW=file "$asan" "$W/asan" link "$W/asan/run.raw" >"$W/asan.out" 2>&1; then
        ok "round trip under AddressSanitizer"
    else
        bad "round trip under AddressSanitizer"; grep -m3 'ERROR\|SUMMARY\|spice_rt' "$W/asan.out"
    fi
else
    echo "skip AddressSanitizer (the compiler has none)"
fi

# no raw file at all
mkdir -p "$W/none"
if SVCD_RAW=none "$rt" "$W/none" link "$W/none/run.raw" >"$W/none.out" 2>&1; then
    bad "SVCD_RAW=none leaves no raw file"; cat "$W/none.out"
elif [ ! -e "$W/none/run.raw" ] && [ ! -L "$W/none/run.raw" ]; then
    ok "SVCD_RAW=none leaves no raw file"
else
    bad "SVCD_RAW=none leaves no raw file"
fi

# a link into svcdfs
if [ ! -x "$SVCDFS" ] || [ ! -w /dev/fuse ] || ! command -v fusermount3 >/dev/null 2>&1; then
    echo "skip svcdfs (no build/svcdfs, /dev/fuse or fusermount3)"
else
    mkdir -p "$W/link" "$W/mnt"
    # an older svcdfs is mounted: the writer mounts its own instead
    SVCDFS_TEST_PROTO=1 "$SVCDFS" "$W/mnt"
    if [ "$(cat "$W/mnt/.svcdfs")" = "svcdfs 1" ]; then ok "an older svcdfs mounted (marker svcdfs 1)"; else bad "an older svcdfs mounted"; fi
    if "$rt" "$W/link" link "$W/link/run.raw" >"$W/link.out" 2>&1 &&
       grep -q ': link, identical' "$W/link.out" && [ -L "$W/link/run.raw" ] && ! grep -q warning "$W/link.out"; then
        ok "round trip, raw file a link into svcdfs (mounted on demand)"
    else
        bad "round trip, raw file a link into svcdfs (mounted on demand)"; cat "$W/link.out"
    fi
    if [ "$(cat "$W/mnt/.svcdfs")" = "svcdfs $(sed -n "s/^#define SVCD_SPICE_FS_PROTO \([0-9]*\).*/\1/p" "$here/include/svcd_spice.h")" ]; then ok "the older svcdfs replaced"; else bad "the older svcdfs replaced: $(cat "$W/mnt/.svcdfs")"; fi
    # a run in a directory named X.raw: the directory is a directory
    mkdir -p "$W/dir.raw"
    if "$rt" "$W/dir.raw" link "$W/dir.raw/run.raw" >"$W/dirraw.out" 2>&1 &&
       grep -q ': link, identical' "$W/dirraw.out"; then
        ok "a raw file in a directory named *.raw"
    else
        bad "a raw file in a directory named *.raw: $(tail -3 "$W/dirraw.out")"
    fi
    case $(readlink "$W/link/run.raw") in
        "$W/mnt$W/link/run.raw") ok "the link names the store's path in the mount" ;;
        *) bad "the link names the store's path in the mount: $(readlink "$W/link/run.raw")" ;;
    esac
    # written again with the mount up: the raw file follows the new store
    rm -rf "${W:?}/link/run.svcd"
    SVCD_RAW=file "$rt" "$W/link" >/dev/null 2>&1
    "$svcd" export-raw "$W/link/run.svcd" -o "$W/link/export.raw"
    if cmp -s "$W/link/export.raw" "$W/link/run.raw"; then
        ok "the raw file follows a store written again"
    else
        bad "the raw file follows a store written again"
    fi
    # what is not a SPICE run's store has no raw file; the mount is not in itself
    mkdir -p "$W/link/plain.svcd"
    if [ ! -e "$W/mnt$W/link/plain.raw" ] && [ ! -e "$W/mnt$W/mnt" ] &&
       ls "$W/mnt$W/link" | grep -qx run.raw && ! ls "$W/mnt$W/link" | grep -q plain; then
        ok "only SPICE runs' stores show, the mount does not"
    else
        bad "only SPICE runs' stores show, the mount does not"
    fi
    if ! sh -c ": > '$W/mnt$W/link/x.raw'" 2>/dev/null; then ok "read-only"; else bad "read-only"; fi
    # a run whose writer is killed: the raw file is there, as far as it got
    if "$rt" "$W/link" kill "$W/link/killed.raw" >"$W/kill.out" 2>&1 && [ -L "$W/link/killed.raw" ]; then
        ok "a killed run's raw file: there, every point written"
    else
        bad "a killed run's raw file: there, every point written"; cat "$W/kill.out"
    fi
    # the store gone: the link dangles
    rm -rf "${W:?}/link/run.svcd"
    if [ ! -e "$W/link/run.raw" ]; then ok "a store removed takes its raw file"; else bad "a store removed takes its raw file"; fi
fi

# shared with other users (allow_other), as root of a user namespace with
# subordinate ids: tests/svcdfs-share.sh
if [ -x "$SVCDFS" ] && [ -w /dev/fuse ] && command -v setpriv >/dev/null 2>&1 &&
   unshare --user --map-root-user --map-auto --mount true 2>/dev/null &&
   unshare --user --map-root-user --map-auto --mount sh -c 'setpriv --reuid=1000 --regid=1000 --clear-groups true' 2>/dev/null; then
    S=$(mktemp -d /tmp/svcdfs-share.XXXXXX)
    unshare --user --map-root-user --map-auto --mount sh "$here/tests/svcdfs-share.sh" "$S" "$B" >"$W/share.out" 2>&1
    cat "$W/share.out"
    n=$(grep -c '^FAIL' "$W/share.out")
    grep -q '^ok' "$W/share.out" || n=$((n + 1))
    fails=$((fails + n))
    rm -rf "${S:?}"
else
    echo "skip svcdfs shared with other users (no user namespaces with subordinate ids)"
fi
# where a simulator mounts svcdfs: /tmp/svcdfs-UID if it is shared (not if
# someone else's is there), else the user's own place
if [ -x "$SVCDFS" ]; then
    printf 'user_allow_other\n' >"$W/fuse.conf"
    sh_where=$(env -u SVCDFS_MOUNT SVCDFS_FUSE_CONF="$W/fuse.conf" HOME="$W/home" XDG_RUNTIME_DIR= "$SVCDFS" --where)
    pr_where=$(env -u SVCDFS_MOUNT SVCDFS_FUSE_CONF="$W/fuse.conf" SVCDFS_PRIVATE=1 HOME="$W/home" XDG_RUNTIME_DIR= "$SVCDFS" --where)
    no_where=$(env -u SVCDFS_MOUNT SVCDFS_FUSE_CONF=/nonexistent HOME="$W/home" XDG_RUNTIME_DIR= "$SVCDFS" --where)
    t=/tmp/svcdfs-$(id -u)
    if [ "$sh_where" = "$t shared" ] || { [ -e "$t" ] && [ ! -O "$t" ] && [ "$sh_where" = "$W/home/.cache/svcd/rawfs shared" ]; }; then
        ok "shared: mounted at $t"
    else
        bad "shared: mounted at $t: $sh_where"
    fi
    if [ "$pr_where" = "$W/home/.cache/svcd/rawfs private" ] && [ "$no_where" = "$W/home/.cache/svcd/rawfs private" ]; then
        ok "not shared (fuse.conf, SVCDFS_PRIVATE=1): the user's own place"
    else
        bad "not shared: the user's own place: $pr_where / $no_where"
    fi
fi

if [ "$fails" -eq 0 ]; then echo "run-spice: all passed"; else echo "run-spice: $fails failed"; exit 1; fi
