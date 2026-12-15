#!/bin/sh
# SPDX-License-Identifier: GPL-3.0-or-later
# svcdfs shared with other users (allow_other), run by run-spice.sh in a
# user namespace of its own: this user is root there (whose svcdfs is
# shared), and uid 1000 there another user (one of this user's subordinate
# ids outside).  The other user reads the raw files of the stores it may
# read and no others: the kernel checks the owners and modes svcdfs shows,
# which are the files' own, links included.  And a writer does not use an
# svcdfs mounted by someone else.
#
# svcdfs-share.sh T BUILD   (T: a directory others can reach; prints ok/FAIL lines)
set -u
T=$1 B=$2
rt=$B/spice_rt svcdfs=$B/svcdfs
ok() { echo "ok   $1"; }
bad() { echo "FAIL $1"; }
as_other() { setpriv --reuid=1000 --regid=1000 --clear-groups "$@"; }
unset SVCDFS_MOUNT SVCDFS_PRIVATE SVCDFS_FUSE_CONF
export SVCD_RAW=none
umask 022
mkdir -p "$T/mnt" "$T/pub" "$T/priv" "$T/tmp" "$T/other"
chmod 0755 "$T" "$T/mnt" "$T/pub"
chmod 0700 "$T/priv"
"$rt" "$T/pub" >/dev/null 2>&1
"$rt" "$T/priv" >/dev/null 2>&1
"$rt" "$T/tmp" >/dev/null 2>&1
mv "$T/tmp/run.svcd" "$T/pub/closed.svcd"
chmod 0700 "$T/pub/closed.svcd"
ln -s ../priv "$T/pub/rel"
ln -s "$T/priv" "$T/pub/abs"
chown 1000:1000 "$T/other"
"$svcdfs" "$T/mnt" || { bad "svcdfs mounted as root of a user namespace"; exit 0; }
M=$T/mnt$T
if grep " $T/mnt " /proc/self/mountinfo | grep -q 'default_permissions.*allow_other\|allow_other.*default_permissions'; then
    ok "shared: allow_other, default_permissions"
else
    bad "shared: allow_other, default_permissions: $(grep " $T/mnt " /proc/self/mountinfo)"
fi
if as_other cat "$M/pub/run.raw" | cmp -s - "$M/pub/run.raw"; then
    ok "another user reads a raw file whose store it may read"
else
    bad "another user reads a raw file whose store it may read"
fi
for p in priv/run.raw pub/closed.raw pub/rel/run.raw pub/abs/run.raw; do
    if as_other cat "$M/$p" >/dev/null 2>&1; then bad "another user cannot read $p"; else ok "another user cannot read $p"; fi
done
m="$(stat -c %a "$M/pub/run.raw") $(stat -c %a "$M/pub/closed.raw") $(stat -c %a "$M/priv") $(stat -c %U "$M/pub/run.raw")"
case $m in
    "444 400 500 root") ok "modes and owners as the files' (raw 444, closed store's 400, directory 700 read-only)" ;;
    *) bad "modes and owners as the files': $m" ;;
esac
if [ "$(readlink "$M/pub/abs")" = "$T/mnt$T/priv" ] && [ "$(readlink "$M/pub/rel")" = "../priv" ]; then
    ok "links shown as links, an absolute one through the mount"
else
    bad "links shown as links: $(readlink "$M/pub/abs") $(readlink "$M/pub/rel")"
fi
if as_other ls "$M/pub" 2>/dev/null | tr '\n' ' ' | grep -q '^abs ac.raw closed.raw empty.raw old-ac.raw rel run.raw sweep.raw $'; then
    ok "another user lists a directory it may list"
else
    bad "another user lists a directory it may list: $(as_other ls "$M/pub" 2>&1 | tr '\n' ' ')"
fi
# someone else's svcdfs where a writer would mount its own: not used
if as_other env SVCD_RAW= SVCDFS_MOUNT="$T/mnt" SVCDFS="$svcdfs" "$rt" "$T/other" link "$T/other/run.raw" >"$T/other.out" 2>&1; :
   [ -f "$T/other/run.raw" ] && [ ! -L "$T/other/run.raw" ]; then
    ok "a writer does not link into someone else's svcdfs (raw written as a file)"
else
    bad "a writer does not link into someone else's svcdfs: $(ls -l "$T/other" 2>&1 | tail -2)"
fi
umount "$T/mnt"
# (the other user's files: removed here, where this user is root)
rm -rf "${T:?}/other"
