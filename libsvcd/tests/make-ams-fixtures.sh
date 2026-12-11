#!/bin/sh
# SPDX-License-Identifier: GPL-3.0-or-later
# Make the analog fixtures and their goldens: the seven stores of
# tests/ams_gen.c (real signals as events: a level, or a level and a
# slope; exact times; a segment unit of its own per segment), written with
# a private cache, the default segment size and compression.
#
#   rust/tests/data/ams-CASE.svcd       all seven (schema, manifest, *.seg)
#   ../examples/svcd/ams-CASE.svcd      tri widths integ burst select
#   tests/golden/ams-CASE.events        svcd export-events of the store
#   tests/golden/ams-CASE.info          the format, unit, segments, time,
#                                       units and reals lines of svcd info
#   tests/golden/ams-CASE.eval          svcd eval at three times per segment
#                                       (tests/nvc_parts --eval-times: its
#                                       first step, the middle of its first
#                                       two, its last) as "@ TIME" and the
#                                       lines svcd eval printed; tri also at
#                                       14700ns (between a keyframe time and
#                                       the next base), far at 2s (past the end)
#   rust/tests/data/golden              a copy of tests/golden (the crate's
#                                       tests do not reach outside the crate)
#
# The stores are the interface: tests/run-ams.sh makes each case again,
# also cut into other segments, and compares with these goldens; the
# hand-kept files of tests/golden (the vector files, v1-*.vcd) are not
# touched.  The segment files depend on the zstd at hand; their content
# (what svcd export-events prints) does not.
#
# tests/make-ams-fixtures.sh    (after: smak build/ams_gen build/nvc_parts)
set -eu
here=$(cd "$(dirname "$0")/.." && pwd)
B=${SVCD_BUILD:-$here/build}
G=$here/tests/golden
for t in svcd ams_gen nvc_parts; do
    [ -x "$B/$t" ] || { echo "make-ams-fixtures: build first (smak all build/ams_gen build/nvc_parts)" >&2; exit 2; }
done
W=$(mktemp -d)
trap 'rm -rf "$W"' EXIT
unset SVCD_INDEX SVCD_SEGMENT SVCD_INTERVAL SVCD_CACHE SVCD_CTL SVCD_PAUSE SVCD_RECORD SVCD_DEFER SVCD_ZSTD SVCD_NOFORK SVCD_SAVERS SVCD_SYNC
export SVCD_CACHE_DIR=$W/shm
mkdir -p "$G"
for c in ramp tri widths integ burst far select; do
    S=$W/ams-$c.svcd
    "$B/ams_gen" "$S" "$c"
    "$B/svcd" check "$S" > /dev/null
    "$B/svcd" export-events "$S" -o "$G/ams-$c.events"
    "$B/svcd" info "$S" | grep -E '^(format|unit|segments|time|units|reals) ' > "$G/ams-$c.info"
    {
        "$B/nvc_parts" --eval-times "$S"
        case $c in tri) echo 14700ns;; far) echo 2s;; esac
    } > "$W/$c.times"
    : > "$G/ams-$c.eval"
    while read -r t; do
        echo "@ $t" >> "$G/ams-$c.eval"
        "$B/svcd" eval "$S" "$t" >> "$G/ams-$c.eval"
    done < "$W/$c.times"
    dests="$here/rust/tests/data/ams-$c.svcd"
    case $c in tri|widths|integ|burst|select) dests="$dests $here/../examples/svcd/ams-$c.svcd";; esac
    for out in $dests; do
        rm -rf "${out:?}"
        mkdir -p "$out"
        cp "$S/schema" "$S"/*.seg "$out/"
        # (savers append to the manifest as they finish: in segment order here)
        sort -n -k2,2 "$S/manifest" > "$out/manifest"
    done
    echo "ams-$c.svcd: $(ls "$S" | grep -c '\.seg$') segments, $(grep -c . "$G/ams-$c.events") event lines, $(grep -c '^@' "$G/ams-$c.eval") eval times"
done
rm -rf "${here:?}/rust/tests/data/golden"
mkdir -p "$here/rust/tests/data/golden"
cp "$G"/* "$here/rust/tests/data/golden/"
echo "rust/tests/data/golden: $(ls "$here/rust/tests/data/golden" | wc -l) files"
