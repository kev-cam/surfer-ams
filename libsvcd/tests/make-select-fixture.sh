#!/bin/sh
# SPDX-License-Identifier: GPL-3.0-or-later
# Make rust/tests/data/select.svcd: a store of tests/ctl_writer --select
# (8 variables, steps at 10k ns, sealed every 3 steps) in which v3 and v5
# were selected out while paused at 40 (unknown from 50), the run went on
# to 100, was sealed there, and v3 was selected back (a continuation
# segment starts at 100 again); v5 stays out to the end.  Then v3 was
# selected out at 140, the run went on to 150 (v3's M_OFF is at 150), was
# sealed there and v3 selected back: a continuation of the step that
# turned it off, so v3 is never unknown at 150.
# tests/make-select-fixture.sh [OUT]   (default rust/tests/data/select.svcd)
set -eu
here=$(cd "$(dirname "$0")/.." && pwd)
out=${1:-$here/rust/tests/data/select.svcd}
B=${SVCD_BUILD:-$here/build}
W=$(mktemp -d)
trap 'rm -rf "$W"' EXIT
unset SVCD_INDEX SVCD_SEGMENT SVCD_INTERVAL SVCD_CACHE SVCD_CTL SVCD_PAUSE SVCD_RECORD SVCD_DEFER
export SVCD_CACHE_DIR=$W/shm
S=$W/select.svcd
SVCD_PAUSE=start "$B/ctl_writer" "$S" 30 --select --seal-every 3 > "$W/out" 2>&1 &
wp=$!
k=0; while [ ! -f "$S/ctl" ] && [ $k -lt 250 ]; do k=$((k+1)); sleep 0.02; done
sv() { timeout 30 "$B/svcd" "$@" > /dev/null; }
sv wait "$S" --paused --timeout 5
sv run "$S" --until 40
sv select "$S" -v3 -v5
sv run "$S" --until 100
sv seal "$S"
sv select "$S" +v3
sv run "$S" --until 140
sv select "$S" -v3
sv run "$S" --until 150
sv seal "$S"
sv select "$S" +v3
sv run "$S"
wait $wp
"$B/svcd" check "$S" > /dev/null
rm -rf "${out:?}"
mkdir -p "$out"
cp "$S/schema" "$S/manifest" "$S"/*.seg "$out/"
echo "$out: $(ls "$out" | wc -l) files"
