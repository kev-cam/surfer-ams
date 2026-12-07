#!/bin/sh
# SPDX-License-Identifier: GPL-3.0-or-later
# SPDX-FileCopyrightText: 2026 D. Kevin Cameron
#
# mkroot.sh STOCK_ROOT DEST [svcd|stock]
#
# Make a shadow VERILATOR_ROOT: symlinks to a built Verilator tree, with
# include/verilated_vcd_c.{h,cpp} replaced by the Super-VCD drop-in (svcd,
# the default) or left alone (stock, for reference runs).  test_regress is
# a real directory so test output lands in DEST, not in STOCK_ROOT.
set -eu
stock=$(cd "$1" && pwd)
dest=$2
mode=${3:-svcd}
here=$(cd "$(dirname "$0")" && pwd)
lib=$(cd "$here/.." && pwd)
[ -x "$stock/bin/verilator_bin" ] || { echo "mkroot: $stock is not a built Verilator tree" >&2; exit 1; }
mkdir -p "$dest/include" "$dest/test_regress"
dest=$(cd "$dest" && pwd)
for e in "$stock"/* "$stock"/.[!.]*; do
    [ -e "$e" ] || continue
    n=$(basename "$e")
    case $n in include|test_regress|bin|.git) continue ;; esac
    ln -sfn "$e" "$dest/$n"
done
# bin/verilator checks that it lives in VERILATOR_ROOT (realpath of its own
# directory), so scripts are copied; binaries stay links.
mkdir -p "$dest/bin"
for e in "$stock"/bin/*; do
    n=$(basename "$e")
    rm -f "$dest/bin/$n"
    if [ "$(head -c 2 "$e")" = "#!" ]; then cp -p "$e" "$dest/bin/$n"; else ln -s "$e" "$dest/bin/$n"; fi
done
for e in "$stock"/include/*; do
    n=$(basename "$e")
    [ "$n" = include ] && continue
    ln -sfn "$e" "$dest/include/$n"
done
if [ "$mode" = svcd ]; then
    for f in verilated_vcd_c.h verilated_vcd_c.cpp svcd_trace_imp.h verilated_force.h; do ln -sfn "$here/include/$f" "$dest/include/$f"; done
    for f in "$lib"/include/*.h "$lib"/src/*.h "$lib"/src/*.c; do ln -sfn "$f" "$dest/include/$(basename "$f")"; done
fi
for e in "$stock"/test_regress/*; do
    n=$(basename "$e")
    case $n in obj_*|logs|*.log) continue ;; esac
    ln -sfn "$e" "$dest/test_regress/$n"
done
echo "$dest ($mode)"
