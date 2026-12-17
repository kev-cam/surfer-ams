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
"$svcd" info "$W/i/run.svcd" | grep -q '^unit *1 fs$' && "$svcd" info "$W/i/ac.svcd" | grep -q '^unit *1 uHz$' &&
    ok "  ... in the units of Xyce's and VACASK's own stores: 1 fs, 1 uHz" ||
    bad "units: $("$svcd" info "$W/i/run.svcd" | grep unit) / $("$svcd" info "$W/i/ac.svcd" | grep unit)"
"$svcd" info "$W/i/ac.svcd" | grep -q 'Hz' && ok "  ... the AC run's axis is frequency" || bad "AC axis: $("$svcd" info "$W/i/ac.svcd")"

# VACASK's: every type "notype"; the axis and its unit by name, as
# VACASK's own stores have them (an axis record: frequency, Hz)
for r in run ac; do
    $gen notype "$W/i/$r.raw" "$W/i/$r-notype.raw"
    if imp "$W/i/$r-notype.raw" "$W/i/$r-notype.svcd" && cmp -s "$W/i/$r-notype.raw" "$W/i/$r-notype.svcd.raw"; then
        ok "types notype (VACASK), $r: the same bytes"
    else
        bad "notype $r: $(cat "$W/i/$r-notype.svcd.out")"
    fi
done
grep -qa 'frequency.Hz' "$W/i/ac-notype.svcd/schema" && "$svcd" info "$W/i/ac-notype.svcd" | grep -q 'axis *frequency (Hz)' &&
    ok "  ... the AC run's axis frequency (Hz), in the store's own record" ||
    bad "notype AC axis: $("$svcd" info "$W/i/ac-notype.svcd" | head -4)"

# a run too long for 1 fs (2^62 of them, 4600 s): the finest unit it fits
$gen scale "$W/i/run.raw" "$W/i/long.raw" 1e10
if imp "$W/i/long.raw" "$W/i/long.svcd" && cmp -s "$W/i/long.raw" "$W/i/long.svcd.raw" &&
   "$svcd" info "$W/i/long.svcd" | grep -q '^unit *1 ps$'; then
    ok "a run of 30000 s: unit 1 ps, the same bytes"
else
    bad "a long run: $("$svcd" info "$W/i/long.svcd" | grep unit) $(cat "$W/i/long.svcd.out")"
fi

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

# Xyce's .STEP: the plots after the first begin at Plotname:
for form in binary text; do
    $gen step "$W/i/run.raw" "$W/i/step-$form.raw" 3 $form
    "$svcd" import-raw "$W/i/step-$form.raw" --list >"$W/i/step-$form.list" 2>&1
    if [ "$(grep -c '^  [123]  tran[123] .*Step [123] of 3 .*Transient Analysis: 5 variables, 2000 points$' "$W/i/step-$form.list")" = 3 ] &&
       imp "$W/i/step-$form.raw" "$W/i/step-$form.svcd" --plot 2 &&
       head -1 "$W/i/step-$form.svcd.raw" | grep -q '^Title: ' &&
       [ "$($gen dump "$W/i/step-$form.svcd.raw")" = "$($gen dump "$W/i/run.raw")" ]; then
        ok "Xyce .STEP ($form): 3 plots tran1..3; plot 2 with the first's Title:"
    else
        bad "Xyce .STEP $form: $(cat "$W/i/step-$form.list" "$W/i/step-$form.svcd.out" 2>/dev/null | head -5)"
    fi
done

# Xyce's text complex values: "re, im"
$gen cspace "$W/i/actext.raw" "$W/i/acspace.raw"
imp "$W/i/acspace.raw" "$W/i/acspace.svcd" && cmp -s "$W/i/ac.raw" "$W/i/acspace.svcd.raw" &&
    ok "Xyce text complex (re, im): the same bytes" || bad "re, im: $(cat "$W/i/acspace.svcd.out")"

# runs cut short: a binary one whose count is 0 (ngspice's until the end),
# cut in a point; a text one cut in a point and in a number
$gen cut "$W/i/run.raw" "$W/i/cut0.tmp" 1234
$gen points "$W/i/cut0.tmp" "$W/i/cut0.raw" 0
imp "$W/i/cut0.raw" "$W/i/cut0.svcd" && grep -q '1234 points.*(cut short' "$W/i/cut0.svcd.out" &&
    [ "$($gen dump "$W/i/cut0.svcd.raw")" = "$($gen dump "$W/i/run.raw" 1234)" ] &&
    ok "binary, No. Points 0, cut in a point: its 1234 whole points" || bad "cut, count 0: $(cat "$W/i/cut0.svcd.out")"
# (the offset of the line of point K of text.raw)
line_of() { grep -b -m1 "^$1	" "$W/i/text.raw" | cut -d: -f1; }
textcut() {
    what=$1 cut=$2 want=$3
    head -c "$cut" "$W/i/text.raw" >"$W/i/textcut$cut.raw"
    imp "$W/i/textcut$cut.raw" "$W/i/textcut$cut.svcd" && grep -q " $want points.*(cut short" "$W/i/textcut$cut.svcd.out" &&
        [ "$($gen dump "$W/i/textcut$cut.svcd.raw")" = "$($gen dump "$W/i/run.raw" "$want")" ] &&
        ok "text cut $what: its $want whole points" || bad "text cut $what (byte $cut): $(cat "$W/i/textcut$cut.svcd.out")"
}
textcut "in the first number of point 100 (\"1.\")" $(($(line_of 100) + 6)) 100
# (the line of the last number of point 100: its tab and 2 characters, a
# number; its tab: no number)
last100=$(($(line_of 101) - $(sed -n "/^101	/{x;p;q};h" "$W/i/text.raw" | wc -c)))
textcut "in the last number of point 100" $((last100 + 3)) 100
textcut "after the tab of the last number of point 100" $((last100 + 1)) 100
# the last number the header counts, cut after its sign or exponent
for end in - 1e; do
    { head -c "$(($(wc -c <"$W/i/text.raw") - $(tail -1 "$W/i/text.raw" | wc -c)))" "$W/i/text.raw"; printf '\t%s' "$end"; } >"$W/i/lastcut.raw"
    rm -rf "${W:?}/i/lastcut.svcd"
    imp "$W/i/lastcut.raw" "$W/i/lastcut.svcd" && grep -q ' 1999 points.*(cut short' "$W/i/lastcut.svcd.out" &&
        ok "text cut in the last number the header counts (\"$end\"): 1999 points" ||
        bad "text cut in the last number (\"$end\"): $(cat "$W/i/lastcut.svcd.out")"
done
# a binary run cut in a point whose count is less than it holds: no plot after it
$gen points "$W/i/cut0.tmp" "$W/i/cut2.raw" 2
imp "$W/i/cut2.raw" "$W/i/cut2.svcd" && grep -q ' 2 points, scope tran1$' "$W/i/cut2.svcd.out" &&
    ok "binary, No. Points 2, then 1234 and a half points: 2" || bad "cut, count 2: $(cat "$W/i/cut2.svcd.out")"

# a plot of 0 points (an analysis with none) and one after it
$gen points "$W/i/run.raw" "$W/i/zero0.raw" 0
{ head -c "$(grep -abo 'Binary:' "$W/i/zero0.raw" | head -1 | cut -d: -f1)" "$W/i/zero0.raw"; printf 'Binary:\n'; cat "$W/i/ac.raw"; } >"$W/i/zero.raw"
"$svcd" import-raw "$W/i/zero.raw" --list >"$W/i/zero.list" 2>&1 &&
    grep -q '^  1  tran1 .*0 points$' "$W/i/zero.list" && grep -q '^  2  ac1 .*122 points, complex$' "$W/i/zero.list" &&
    ok "a plot of 0 points, then another: 2 plots" || bad "0 points: $(cat "$W/i/zero.list")"

# a DC sweep (down through 0): the store's time is the point's number
$gen dc "$W/i/dc.raw"
imp "$W/i/dc.raw" "$W/i/dc.svcd" && cmp -s "$W/i/dc.raw" "$W/i/dc.svcd.raw" &&
    "$svcd" info "$W/i/dc.svcd" | grep -q '^time *0 \.\. 4 ' && ! "$svcd" info "$W/i/dc.svcd" | grep -q '^axis' &&
    [ "$("$svcd" eval "$W/i/dc.svcd" 3fs dc1.sweep | cut -d' ' -f3)" = "-0.5" ] &&
    ok "a DC sweep 1 V .. -1 V: points 0 .. 4 fs, the sweep a variable, the same bytes" ||
    bad "DC sweep: $(cat "$W/i/dc.svcd.out"; "$svcd" info "$W/i/dc.svcd" | grep -E '^(time|axis)'; "$svcd" eval "$W/i/dc.svcd" 3fs dc1.sweep)"

# the scopes of other analyses' plots
names=
for pn in "Small-Signal Noise Analysis" "Integrated Noise" "AC S-parameter Analysis" "PAC Small Signal Analysis" \
          "HBAC Small Signal Analysis" "Harmonic Balance Analysis" "DC transfer characteristic" "Operating Point"; do
    $gen plotname "$W/i/run.raw" "$W/i/pn.raw" "$pn"
    names="$names $("$svcd" import-raw "$W/i/pn.raw" --list 2>&1 | awk '$1 == 1 { print $2 }')"
done
[ "$names" = " noise1 noise1 sp1 pac1 hbac1 hb1 dc1 op1" ] && ok "scopes by analysis:$names" || bad "scopes:$names"
$gen plotname "$W/i/run.raw" "$W/i/n1.raw" "Noise Spectral Density Curves"
$gen plotname "$W/i/run.raw" "$W/i/n2.raw" "Integrated Noise"
cat "$W/i/n1.raw" "$W/i/n2.raw" >"$W/i/n12.raw"
[ "$("$svcd" import-raw "$W/i/n12.raw" --list 2>&1 | awk '$1 ~ /^[12]$/ { printf " %s", $2 }')" = " noise1 noise2" ] &&
    ok "  ... ngspice's two noise plots: noise1, noise2" || bad "noise plots: $("$svcd" import-raw "$W/i/n12.raw" --list 2>&1)"

# malformed: refused with a reason
refuse() {
    what=$1 file=$2 says=$3
    "$svcd" import-raw "$file" -o "$W/i/refused.svcd" >"$W/i/refused.out" 2>&1; rc=$?
    [ $rc = 1 ] && grep -q "$says" "$W/i/refused.out" && [ ! -e "$W/i/refused.svcd" ] &&
        ok "refused: $what" || bad "$what: rc $rc, $(cat "$W/i/refused.out")"
}
python3 - "$W/i/run.raw" "$W/i/twovars.raw" <<'PY'
import sys
d = open(sys.argv[1], "rb").read()
v = d.index(b"Variables:\n"); b = d.index(b"Binary:\n")
open(sys.argv[2], "wb").write(d[:b] + d[v:b] + d[b:])
PY
refuse 'two "Variables:" in a plot' "$W/i/twovars.raw" 'two "Variables:"'
{ sed -n '1,/^Values:/p' "$W/i/text.raw"; printf '0\t%0200d\n' 1; } >"$W/i/longtok.raw"
refuse "a value of 200 characters" "$W/i/longtok.raw" 'a value of 128 characters or more'
{ sed -n '1,/^Values:/p' "$W/i/actext.raw"; printf '0\t1,abc\n\t2,3\n\t4,5\n1\t1,2\n'; } >"$W/i/badim.raw"
refuse "an imaginary part that is no number" "$W/i/badim.raw" '"abc" is not re,im'
{ sed -n '1,/^Values:/p' "$W/i/text.raw"; printf '0\t1x\n'; } >"$W/i/junk.raw"
refuse "a number with more after it" "$W/i/junk.raw" '"1x" is not a number'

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
