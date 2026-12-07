#!/bin/bash
# SPDX-License-Identifier: GPL-3.0-or-later
#
# nvc's own waveform tests (test/regress, option "wave"), each run twice:
# `--format=vcd` and `--format=svcd` (256-byte segments, so most stores have
# several).  Every store must pass `svcd check` (hashes, keyframe replay)
# and its export must equal nvc's VCD (wavediff: same values at the same
# times; the order of lines inside a time step is free).
#
#   tests/run-nvc.sh NVC_SRC NVC_BUILD [WORK]
#
# Shell tests (wave2, wave7) are not run: their commands are in scripts.
set -u
src=${1:?nvc source tree}
bld=${2:?nvc build tree}
work=${3:-$HOME/build/svcd-nvc-regress}
here=$(cd "$(dirname "$0")/.." && pwd)
svcd=$here/build/svcd
nvc=$bld/bin/nvc
export NVC_LIBPATH=$bld/lib
command -v wavediff >/dev/null || { echo "wavediff not found"; exit 2; }
[ -x "$svcd" ] || { echo "build libsvcd first ($svcd)"; exit 2; }

rm -rf "$work"; mkdir -p "$work"
pass=0 fail=0
failed=()

while read -r name opts; do
  case ",$opts," in *,shell,*|*,tcl,*) continue ;; esac
  case ",$opts," in *,wave,*) ;; *) continue ;; esac

  std=--std=1993 files=() run=() ana=() elab=()
  vlog=0
  IFS=, read -ra o <<< "$opts"
  for x in "${o[@]}"; do
    case $x in
      1993|2000|2002|2008|2019) std=--std=$x ;;
      2040|mixed) std=--std=2040 ;;
      verilog) std=--std=2040; vlog=1 ;;
      dump-arrays) run+=(--dump-arrays) ;;
      dump-arrays=*) run+=(--dump-arrays=${x#dump-arrays=}) ;;
      stop-time=*) run+=(--stop-time=${x#stop-time=}) ;;
      no-collapse) elab+=(--no-collapse) ;;
      psl) ana+=(--psl) ;;
      relaxed) ana+=(--relaxed) ;;
    esac
  done
  t=$src/test/regress
  [ $vlog = 0 ] && files+=("$t/$name.vhd")
  if [ $vlog = 1 ]; then
    if [ -f "$t/$name.sv" ]; then files+=("$t/$name.sv"); else files+=("$t/$name.v"); fi
  fi

  d=$work/$name; mkdir -p "$d"; cd "$d" || exit 2
  a=("$nvc" "$std" -a "${files[@]}" "${ana[@]}" -e "$name" "${elab[@]}")
  ok=1
  "${a[@]}" -r -w --format=vcd --wave="$name.vcd" "${run[@]}" > vcd.log 2>&1 || true
  SVCD_SEGMENT=256 "${a[@]}" -r -w --format=svcd --wave="$name.svcd" "${run[@]}" > svcd.log 2>&1 || true
  if [ ! -f "$name.vcd" ]; then
    why="no VCD"; ok=0
  elif ! "$svcd" check "$name.svcd" > check.log 2>&1; then
    why="svcd check: $(tail -1 check.log)"; ok=0
  elif ! "$svcd" export-vcd "$name.svcd" -o export.vcd > export.log 2>&1; then
    why="export: $(tail -1 export.log)"; ok=0
  elif ! wavediff "$name.vcd" export.vcd > diff.log 2>&1; then
    why="wavediff: $(head -1 diff.log)"; ok=0
  fi
  segs=$(ls "$name.svcd" 2>/dev/null | grep -c '\.seg$')
  if [ $ok = 1 ]; then
    pass=$((pass+1)); echo "  ok    $name ($segs segments)"
  else
    fail=$((fail+1)); failed+=("$name"); echo "  FAIL  $name: $why"
  fi
done < "$src/test/regress/testlist.txt"

echo "run-nvc: $pass passed, $fail failed"
[ $fail = 0 ]
