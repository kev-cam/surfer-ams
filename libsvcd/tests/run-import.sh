#!/bin/sh
# SPDX-License-Identifier: GPL-3.0-or-later
# Raw files of other simulators as stores (svcd import-raw,
# svcd_spice_import): the runs of tests/spice_rt.c (a transient, an AC
# run, a sweep) as SPICE3 binary raw files (svcd export-raw), and made of
# them by tests/rawgen.py: SPICE3 text, ngspice's several plots in one
# file, LTspice's (UTF-16 header; float32, double, fastaccess; complex), a
# run cut short.  Each imported store gives back, through svcd export-raw,
# the points the file holds: a SPICE3 one's bytes exactly.
#
# tests/run-import.sh [WORK]   (without WORK: a directory of its own, removed)
set -u
here=$(cd "$(dirname "$0")/.." && pwd)
if [ $# -ge 1 ]; then W=$1; own=; else W=$(mktemp -d); own=1; fi
mkdir -p "$W"; W=$(cd "$W" && pwd)
B=${SVCD_BUILD:-$here/build}
svcd=$B/svcd
rt=$B/spice_rt
gen="python3 $here/tests/rawgen.py"
[ -x "$rt" ] && [ -x "$svcd" ] || { echo "run-import: build first (smak build/svcd build/spice_rt)" >&2; exit 2; }
command -v python3 >/dev/null || { echo "run-import: python3 needed (tests/rawgen.py)" >&2; exit 2; }
unset SVCD_INDEX SVCD_SEGMENT SVCD_INTERVAL SVCD_CACHE SVCD_CTL SVCD_PAUSE SVCD_RECORD SVCD_DEFER SVCD_ZSTD SVCD_NOFORK SVCD_SAVERS SVCD_SYNC
export SVCD_CACHE_DIR=$W/shm SVCD_RAW=none
fails=0
ok() { echo "ok   $1"; }
bad() { echo "FAIL $1"; fails=$((fails + 1)); }
done_() { [ -n "$own" ] && rm -rf "${W:?}"; }
trap done_ EXIT
rm -rf "${W:?}/rt" "${W:?}/i" "${W:?}/shm"
mkdir -p "$W/rt" "$W/i"

"$rt" "$W/rt" >"$W/rt.out" 2>&1 || { echo "run-import: spice_rt failed" >&2; cat "$W/rt.out" >&2; exit 1; }
for r in run ac sweep; do
    "$svcd" export-raw "$W/rt/$r.svcd" -o "$W/i/$r.raw" || { echo "run-import: export-raw $r" >&2; exit 1; }
done

# import RAW STORE [ARGS]: quietly, the store's raw file to STORE.raw
imp() {
    raw=$1 st=$2; shift 2
    "$svcd" import-raw "$raw" -o "$st" "$@" >"$st.out" 2>&1 && "$svcd" export-raw "$st" -o "$st.raw"
}

# SPICE3 binary: the same bytes, and the axis as it was
for r in run ac sweep; do
    if imp "$W/i/$r.raw" "$W/i/$r.svcd" && cmp -s "$W/i/$r.raw" "$W/i/$r.svcd.raw"; then
        ok "SPICE3 binary, $r: export-raw gives the same bytes"
    else
        bad "SPICE3 binary, $r: $(cat "$W/i/$r.svcd.out")"
    fi
done
grep -q 'plot 1 of 1 .*(Transient Analysis, SPICE3 binary): 5 variables, 2000 points, scope tran1$' \
    "$W/i/run.svcd.out" && ok "  ... what it says" || bad "the line: $(cat "$W/i/run.svcd.out")"
[ "$("$svcd" eval "$W/i/run.svcd" 1us 'tran1.v(out)' 2>&1)" = "$("$svcd" eval "$W/rt/run.svcd" 1us 'tran1.v(out)' 2>&1)" ] &&
    ok "  ... svcd eval as in the simulator's store" || bad "svcd eval: $("$svcd" eval "$W/i/run.svcd" 1us 2>&1 | head -3)"
imp "$W/i/run.raw" "$W/i/scoped.svcd" --scope tran && "$svcd" eval "$W/i/scoped.svcd" 1us 'tran.v(out)' | grep -q '^tran.v(out) ' &&
    ok "  ... --scope tran: tran.v(out)" || bad "--scope: $(cat "$W/i/scoped.svcd.out")"
"$svcd" import-raw "$W/i/run.raw" -o "$W/i/x.svcd" --scope a.b >/dev/null 2>&1; [ $? = 2 ] &&
    ok "  ... --scope a.b: exit 2" || bad "--scope a.b"
"$svcd" info "$W/i/ac.svcd" | grep -q 'Hz' && ok "  ... the AC run's axis is frequency" || bad "AC axis: $("$svcd" info "$W/i/ac.svcd")"

# the default name: RAW without .raw, .svcd
cp "$W/i/run.raw" "$W/i/named.raw"
(cd "$W/i" && "$svcd" import-raw named.raw >/dev/null 2>&1) && [ -d "$W/i/named.svcd" ] &&
    ok "the store's name: named.raw -> named.svcd" || bad "default name"
(cd "$W/i" && "$svcd" import-raw named.raw >"$W/i/again.out" 2>&1); [ $? = 1 ] &&
    grep -q 'is there already' "$W/i/again.out" && ok "  ... not over a store that is there" || bad "over a store: $(cat "$W/i/again.out")"

# SPICE3 text
$gen ascii "$W/i/run.raw" "$W/i/text.raw"
$gen ascii "$W/i/ac.raw" "$W/i/actext.raw"
if imp "$W/i/text.raw" "$W/i/text.svcd" && cmp -s "$W/i/run.raw" "$W/i/text.svcd.raw" &&
   grep -q 'SPICE3 text' "$W/i/text.svcd.out"; then
    ok "SPICE3 text: the binary file's bytes"
else
    bad "SPICE3 text: $(cat "$W/i/text.svcd.out")"
fi
imp "$W/i/actext.raw" "$W/i/actext.svcd" && cmp -s "$W/i/ac.raw" "$W/i/actext.svcd.raw" &&
    ok "  ... complex (re,im)" || bad "SPICE3 text complex: $(cat "$W/i/actext.svcd.out")"
tr -d '\r' <"$W/i/text.raw" | sed 's/$/\r/' >"$W/i/crlf.raw"
imp "$W/i/crlf.raw" "$W/i/crlf.svcd" && cmp -s "$W/i/run.raw" "$W/i/crlf.svcd.raw" &&
    ok "  ... with CRLF line ends" || bad "CRLF: $(cat "$W/i/crlf.svcd.out")"

# ngspice: several plots in one file
cat "$W/i/run.raw" "$W/i/ac.raw" >"$W/i/two.raw"
out=$("$svcd" import-raw "$W/i/two.raw" --list 2>&1)
if printf '%s\n' "$out" | grep -q '^  1  tran1 ' && printf '%s\n' "$out" | grep -q '^  2  ac1  .*complex'; then
    ok "two plots: --list"
else
    bad "--list: $out"
fi
imp "$W/i/two.raw" "$W/i/two1.svcd" && cmp -s "$W/i/run.raw" "$W/i/two1.svcd.raw" &&
    grep -q '(2 plots: ' "$W/i/two1.svcd.out" && ok "  ... the first, and it says there are two" ||
    bad "the first plot: $(cat "$W/i/two1.svcd.out")"
imp "$W/i/two.raw" "$W/i/two2.svcd" --plot 2 && cmp -s "$W/i/ac.raw" "$W/i/two2.svcd.raw" &&
    ok "  ... --plot 2" || bad "--plot 2: $(cat "$W/i/two2.svcd.out")"
"$svcd" import-raw "$W/i/two.raw" -o "$W/i/all.svcd" --plot all >"$W/i/all.out" 2>&1 &&
    [ -d "$W/i/all.tran1.svcd" ] && [ -d "$W/i/all.ac1.svcd" ] && ok "  ... --plot all: all.tran1.svcd, all.ac1.svcd" ||
    bad "--plot all: $(cat "$W/i/all.out")"
"$svcd" import-raw "$W/i/two.raw" -o "$W/i/x.svcd" --plot 3 >/dev/null 2>&1; [ $? = 2 ] &&
    ok "  ... --plot 3: exit 2" || bad "--plot 3"
$gen ascii "$W/i/ac.raw" "$W/i/ac2.raw"
cat "$W/i/text.raw" "$W/i/ac2.raw" >"$W/i/twotext.raw"
imp "$W/i/twotext.raw" "$W/i/twotext.svcd" --plot 2 && cmp -s "$W/i/ac.raw" "$W/i/twotext.svcd.raw" &&
    ok "  ... two text plots, the second" || bad "two text plots: $(cat "$W/i/twotext.svcd.out")"

# LTspice
for m in float double fastaccess; do
    $gen lt $m "$W/i/run.raw" "$W/i/lt-$m.raw" "$W/i/lt-$m.want"
    if imp "$W/i/lt-$m.raw" "$W/i/lt-$m.svcd" && $gen dump "$W/i/lt-$m.svcd.raw" >"$W/i/lt-$m.got" &&
       cmp -s "$W/i/lt-$m.want" "$W/i/lt-$m.got" && grep -q 'LTspice binary' "$W/i/lt-$m.svcd.out"; then
        ok "LTspice $m: its values (times without the sign)"
    else
        bad "LTspice $m: $(cat "$W/i/lt-$m.svcd.out")"; diff "$W/i/lt-$m.want" "$W/i/lt-$m.got" | head -4
    fi
done
$gen lt float "$W/i/ac.raw" "$W/i/lt-ac.raw" "$W/i/lt-ac.want"
imp "$W/i/lt-ac.raw" "$W/i/lt-ac.svcd" && $gen dump "$W/i/lt-ac.svcd.raw" >"$W/i/lt-ac.got" &&
    cmp -s "$W/i/lt-ac.want" "$W/i/lt-ac.got" && ok "  ... AC (complex doubles)" || bad "LTspice AC: $(cat "$W/i/lt-ac.svcd.out")"
head -c 120 "$W/i/lt-float.svcd.raw" | grep -q '^Title: \* rawgen.py' && ok "  ... its header as text" ||
    bad "LTspice header: $(head -c 120 "$W/i/lt-float.svcd.raw" | od -c | head -3)"

# a run cut short: the points the file holds
$gen cut "$W/i/run.raw" "$W/i/cut.raw" 1234
$gen dump "$W/i/run.raw" 1234 >"$W/i/cut.want"
if imp "$W/i/cut.raw" "$W/i/cut.svcd" && $gen dump "$W/i/cut.svcd.raw" >"$W/i/cut.got" &&
   cmp -s "$W/i/cut.want" "$W/i/cut.got" && grep -q '1234 points.*cut short' "$W/i/cut.svcd.out"; then
    ok "a run cut short: the 1234 points it holds"
else
    bad "cut short: $(cat "$W/i/cut.svcd.out")"
fi

# not raw files
printf 'hello\n' >"$W/i/hello.raw"
"$svcd" import-raw "$W/i/hello.raw" -o "$W/i/hello.svcd" >"$W/i/hello.out" 2>&1; [ $? = 1 ] &&
    grep -q 'not a SPICE raw file' "$W/i/hello.out" && [ ! -e "$W/i/hello.svcd" ] &&
    ok "not a raw file: exit 1, no store" || bad "not a raw file: $(cat "$W/i/hello.out")"
"$svcd" import-raw "$W/i/nothing.raw" >/dev/null 2>&1; [ $? = 1 ] && ok "no file: exit 1" || bad "no file"
"$svcd" import-raw >/dev/null 2>&1; [ $? = 2 ] && ok "no argument: exit 2" || bad "no argument"
head -c 150 "$W/i/run.raw" >"$W/i/head.raw"
"$svcd" import-raw "$W/i/head.raw" -o "$W/i/head.svcd" >/dev/null 2>&1; [ $? = 1 ] &&
    ok "a header cut short: exit 1" || bad "a header cut short"

# under AddressSanitizer: the readers of every dialect
asan=$W/import_asan
# (svcd_all.c is the others in one file)
srcs=$(ls "$here"/src/svcd_*.c | grep -v '/svcd_all\.c$')
if cc -g -O1 -fsanitize=address,undefined -fno-omit-frame-pointer -Iinclude -Isrc -ffp-contract=off \
      -o "$asan" -I"$here/include" -I"$here/src" "$here/tools/svcd.c" $srcs -lm -ldl 2>"$W/asan-build.out"; then
    aok=1
    for f in run.raw text.raw crlf.raw two.raw twotext.raw lt-float.raw lt-fastaccess.raw lt-ac.raw cut.raw hello.raw head.raw; do
        rm -rf "${W:?}/i/asan.svcd"
        ASAN_OPTIONS=detect_leaks=1 "$asan" import-raw "$W/i/$f" -o "$W/i/asan.svcd" --plot 1 >"$W/asan.out" 2>&1
        if grep -q 'ERROR: \|runtime error' "$W/asan.out"; then aok=; echo "  asan: $f"; grep -m3 'ERROR\|runtime error\|SUMMARY' "$W/asan.out"; fi
    done
    [ -n "$aok" ] && ok "every dialect under AddressSanitizer" || bad "AddressSanitizer"
else
    echo "skip AddressSanitizer (no build: $(head -c 200 "$W/asan-build.out"))"
fi

[ $fails = 0 ] && echo "run-import: all passed" || echo "run-import: $fails failed"
[ $fails = 0 ]
