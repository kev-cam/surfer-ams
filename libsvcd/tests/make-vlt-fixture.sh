#!/bin/sh
# SPDX-License-Identifier: GPL-3.0-or-later
# SPDX-FileCopyrightText: 2026 D. Kevin Cameron
#
# Make the Verilator fixtures of rust/tests/compare.rs from tests/vlt
# (vlt_types.sv, tb.cpp): vlt-types.vcd from the stock runtime, and two
# stores of the same run from the Super-VCD drop-in, in 2 KiB segments --
#   vlt-types.svcd        traced in-process
#   vlt-types-mt.svcd     built with --threads 2: parallel trace buffers
#   vlt-types-defer.svcd  deferred tracing (SVCD_DEFER=1, 2 replay
#                         workers, 30 dumps a block)
# Each store must pass `svcd check` and export the VCD of a stock build
# with the same options byte for byte.  The model built with --threads 2
# declares its signals in another order: compare.rs compares the -mt store
# with vlt-types.vcd signal by signal.
# tests/make-vlt-fixture.sh [OUTDIR]   (default rust/tests/data)
# Environment: VLT_STOCK (built Verilator tree, default /usr/local/src/verilator)
set -eu
here=$(cd "$(dirname "$0")/.." && pwd)
out=${1:-$here/rust/tests/data}
stock=${VLT_STOCK:-/usr/local/src/verilator}
B=${SVCD_BUILD:-$here/build}
[ -x "$B/svcd" ] || { echo "make-vlt-fixture: build libsvcd first" >&2; exit 2; }
W=$(mktemp -d)
trap 'rm -rf "$W"' EXIT
unset SVCD SVCD_INDEX SVCD_INTERVAL SVCD_CACHE SVCD_CTL SVCD_PAUSE SVCD_RECORD SVCD_DEFER SVCD_VCD SVCD_DIR
export SVCD_CACHE_DIR=$W/shm
"$here/verilator/mkroot.sh" "$stock" "$W/root-stock" stock > /dev/null
"$here/verilator/mkroot.sh" "$stock" "$W/root-svcd" svcd > /dev/null
build() { # side mdir extra-flags...
    side=$1; mdir=$2; shift 2
    VERILATOR_ROOT=$W/root-$side "$W/root-$side/bin/verilator" --cc --exe --build --trace \
        -j 4 -Wall -Wno-UNUSEDSIGNAL -Wno-DECLFILENAME -Wno-MULTITOP -Wno-PROCASSINIT --top-module vlt_types \
        -Mdir "$W/$mdir" "$@" "$here/tests/vlt/vlt_types.sv" "$here/tests/vlt/tb.cpp" > "$W/$mdir.log" 2>&1 \
        || { cat "$W/$mdir.log" >&2; exit 1; }
}
build stock obj-stock
build svcd obj-svcd
build stock obj-stock-mt --threads 2
build svcd obj-mt --threads 2
"$W/obj-stock/Vvlt_types" "$W/vlt-types.vcd" > /dev/null
"$W/obj-stock-mt/Vvlt_types" "$W/vlt-types-mt.vcd" > /dev/null
mkdir -p "$W/st" "$W/mt" "$W/defer"
SVCD_SEGMENT=2048 "$W/obj-svcd/Vvlt_types" "$W/st/vlt-types.vcd" > /dev/null
SVCD_SEGMENT=2048 "$W/obj-mt/Vvlt_types" "$W/mt/vlt-types.vcd" > /dev/null
SVCD_SEGMENT=2048 SVCD_DEFER=1 SVCD_WORKERS=2 SVCD_BLOCK=30 \
    "$W/obj-svcd/Vvlt_types" "$W/defer/vlt-types.vcd" > "$W/defer.log" 2>&1
if grep -q "deferred tracing off" "$W/defer.log"; then
    echo "make-vlt-fixture: deferred tracing fell back:" >&2; cat "$W/defer.log" >&2; exit 1
fi
for d in st mt defer; do
    S=$W/$d/vlt-types.svcd
    ref=$W/vlt-types.vcd
    [ $d != mt ] || ref=$W/vlt-types-mt.vcd
    "$B/svcd" check "$S" > /dev/null
    "$B/svcd" export-vcd "$S" -o "$W/$d.vcd" > /dev/null
    cmp "$ref" "$W/$d.vcd" || { echo "make-vlt-fixture: $d export differs" >&2; diff "$ref" "$W/$d.vcd" | head >&2; exit 1; }
done
"$B/svcd" info "$W/mt/vlt-types.svcd" | grep -q "^parallel" \
    || { echo "make-vlt-fixture: the -mt store has no parallel buffers" >&2; exit 1; }
mkdir -p "$out"
cp "$W/vlt-types.vcd" "$out/vlt-types.vcd"
for d in st mt defer; do
    n=vlt-types-$d.svcd
    [ $d != st ] || n=vlt-types.svcd
    rm -rf "${out:?}/$n"
    cp -r "$W/$d/vlt-types.svcd" "$out/$n"
    rm -f "$out/$n/ctl" "$out/$n/cache"
    echo "make-vlt-fixture: $out/$n: $(ls "$out/$n" | grep -c 'seg$') segments, $(du -sk "$out/$n" | cut -f1) KiB"
done
