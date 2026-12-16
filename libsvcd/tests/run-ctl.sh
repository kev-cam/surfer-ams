#!/bin/sh
# SPDX-License-Identifier: GPL-3.0-or-later
# The control channel: pause, step, run until, seal and stop a running
# writer (tests/ctl_writer.c, nvc dialect) with the svcd CLI; leases,
# Ctrl-C, dead and stale writers, permissions, other hosts, eviction, a
# close while another thread is paused, forked children; selecting what is
# recorded.
# tests/run-ctl.sh [WORK]
set -u
here=$(cd "$(dirname "$0")/.." && pwd)
if [ $# -ge 1 ]; then W=$1; own=; else W=$(mktemp -d); own=1; fi
# (a work directory of its own goes at the end when all passed, and is
# kept to look into when not)
tidy() {
    [ -n "$own" ] || return 0
    if [ "$1" = 0 ]; then rm -rf "${W:?}"; else echo "${0##*/}: work kept in $W" >&2; fi
}
trap 'tidy $?' EXIT
mkdir -p "$W"; W=$(cd "$W" && pwd)
B=${SVCD_BUILD:-$here/build}
svcd=$B/svcd
for t in ctl_writer ctl_lease ctl_close_race; do
    cc ${SVCD_CFLAGS:-} -O1 -g -Wall -Wextra -pthread -I"$here/include" -o "$W/$t" "$here/tests/$t.c" \
       "$B/libsvcd.a" || exit 1
done
cc ${SVCD_CFLAGS:-} -O1 -g -Wall -Wextra -I"$here/include" -o "$W/nvc_parts" "$here/tests/nvc_parts.c" \
   "$B/libsvcd.a" || exit 1
# STORE: replayed whole and segment by segment (as Surfer does), the same
parts() { "$W/nvc_parts" "$1" > "$1.parts" 2>&1; echo $?; }
cw=$W/ctl_writer
unset SVCD_INDEX SVCD_SEGMENT SVCD_INTERVAL SVCD_CACHE SVCD_CTL SVCD_PAUSE SVCD_RECORD SVCD_DEFER
export SVCD_CACHE_DIR=$W/shm
rm -rf "$W/shm" "$W/shmrel" "$W"/*.svcd "$W"/*.out "$W"/*.err "$W"/*.vcd
pids=""
trap 'st=$?; for p in $pids; do kill -9 $p 2>/dev/null; done; tidy $st' EXIT
# (dash runs the EXIT trap on a signal only when the signal is trapped)
trap 'exit 130' INT; trap 'exit 143' TERM; trap 'exit 129' HUP
pass=0; fail=0
check() { # name condition-result
    if [ "$2" = 0 ]; then pass=$((pass+1)); echo "pass: $1"; else fail=$((fail+1)); echo "fail: $1"; fi
}
eq() { [ "$1" = "$2" ]; echo $?; }
ms() { date +%s%3N; }
# STORE FIELD: one field of `svcd status --raw`
raw() { "$svcd" status "$1" --raw 2>/dev/null | tr ' ' '\n' | sed -n "s/^$2=//p"; }
# Wait (up to 5 s) for STORE/ctl
wait_ctl() {
    k=0; while [ ! -f "$1/ctl" ] && [ $k -lt 250 ]; do k=$((k+1)); sleep 0.02; done
    [ -f "$1/ctl" ]
}
page_of() { cut -d' ' -f6- "$1/ctl"; }
mlines() { wc -l < "$1/manifest" | tr -d ' '; }
# Wait up to $2 seconds (in 20 ms steps) for the manifest of $1 to have $3 lines
wait_lines() {
    k=0; n=$(($2 * 50))
    while [ "$(mlines "$1")" -lt "$3" ] && [ $k -lt $n ]; do k=$((k+1)); sleep 0.02; done
    mlines "$1"
}
# The open segment's committed bytes and t_last: "BYTES T"
tail_of() {
    "$svcd" cache "$1" 2>/dev/null \
        | sed -n 's/^open *segment [0-9]*, \([0-9]*\) bytes committed through t \([0-9]*\).*/\1 \2/p'
}
# Wait up to 1 s for tail_of STORE to be WANT; prints the last seen
wait_tail() {
    k=0; v=$(tail_of "$1")
    while [ "$v" != "$2" ] && [ $k -lt 50 ]; do k=$((k+1)); sleep 0.02; v=$(tail_of "$1"); done
    echo "$v"
}
# Wait for writer $1, at most 30 s (then kill it: a hang is a failure)
wait_w() {
    k=0; while kill -0 "$1" 2>/dev/null && [ $k -lt 1500 ]; do k=$((k+1)); sleep 0.02; done
    kill -9 "$1" 2>/dev/null
    wait "$1"
}
# The CLI with a time limit, so a hang fails instead of stopping the tests
sv() { timeout 30 "$svcd" "$@"; }
start() { # STORE ARGS... (env from the caller); output in STORE.out
    s=$1; shift
    "$cw" "$s" "$@" > "$s.out" 2> "$s.err" &
    wp=$!; pids="$pids $wp"
}

# 1. No control and no viewer: SVCD_CTL=0 has no pointer and no status;
# the default run has the pointer and a 0644 page while running and none
# after, and the two stores export the same VCD.
S=$W/c1a.svcd
SVCD_CTL=0 start "$S" 100 --every 20
k=0; while [ ! -f "$S/schema" ] && [ $k -lt 250 ]; do k=$((k+1)); sleep 0.02; done
sleep 0.1
a0=$(kill -0 $wp 2>/dev/null; echo $?)
noctl=$([ ! -e "$S/ctl" ]; echo $?)
"$svcd" status "$S" > "$W/c1.status"; rc=$?
a1=$(kill -0 $wp 2>/dev/null; echo $?)
check "1: SVCD_CTL=0: (the writer still runs during the checks)" $(eq "$a0 $a1" "0 0")
check "1: SVCD_CTL=0: no STORE/ctl" $noctl
check "1: SVCD_CTL=0: status exit 3 (got $rc)" $(eq $rc 3)
check "1: SVCD_CTL=0: status says no control channel" $(grep -q '^not controllable: no control channel' "$W/c1.status"; echo $?)
wait_w $wp
S2=$W/c1b.svcd
SVCD_PAUSE=start start "$S2" 100 --every 3
wait_ctl "$S2"; ok=$?
check "1: default: STORE/ctl while running" $ok
sv wait "$S2" --paused --timeout 5 > /dev/null
check "1: default: the page is mode 0644" $(eq "$(stat -c %a "$(page_of "$S2")" 2>/dev/null)" 644)
pg=$(page_of "$S2")
sv run "$S2" > /dev/null
wait_w $wp
check "1: default: no STORE/ctl after" $([ ! -e "$S2/ctl" ]; echo $?)
check "1: default: no page after" $([ ! -e "$pg" ]; echo $?)
"$svcd" export-vcd "$S" -o "$W/c1a.vcd" && "$svcd" export-vcd "$S2" -o "$W/c1b.vcd"
check "1: the two exports are the same" $(cmp -s "$W/c1a.vcd" "$W/c1b.vcd"; echo $?)

# 2. Start paused, step, run until (exact with t_next), pause while
# paused, until in the past
S=$W/c2.svcd
SVCD_PAUSE=start start "$S" 100
wait_ctl "$S"
sv wait "$S" --paused --timeout 5 > /dev/null
check "2: SVCD_PAUSE=start: paused at the start, t=0" \
    $(eq "$(raw "$S" state) $(raw "$S" cause) $(raw "$S" t)" "paused start 0")
check "2: the writer said so" $(grep -q 'paused at the start' "$S.err"; echo $?)
sv step "$S" 3 > "$W/c2.step"; rc=$?
check "2: step 3: t=30 (exit $rc)" $(eq "$rc $(raw "$S" state) $(raw "$S" t)" "0 paused 30")
sv run "$S" --until 125 > "$W/c2.until"; rc=$?
check "2: run --until 125: t=120 t_hold=125 t_next=130 cause=until (exit $rc)" \
    $(eq "$rc $(raw "$S" t) $(raw "$S" t_hold) $(raw "$S" t_next) $(raw "$S" cause)" "0 120 125 130 until")
check "2: run --until 125 prints the pause" \
    $(grep -q '^paused at 125 ns (until; last step 120 ns, next event 130 ns)$' "$W/c2.until"; echo $?)
# (the status but its sender)
st0=$("$svcd" status "$S" --raw | sed 's/ by=[0-9]*//')
sv pause "$S" > /dev/null; rc=$?
st1=$("$svcd" status "$S" --raw | sed 's/ by=[0-9]*//')
check "2: pause while paused: an acked no-op (t=120 t_hold=125 cause=until until=125) (exit $rc)" \
    $([ "$st0" = "$st1" ] && [ "$(eq "$rc $(raw "$S" state) $(raw "$S" t) $(raw "$S" t_hold) $(raw "$S" cause) $(raw "$S" until) $(raw "$S" pending)" \
         "0 paused 120 125 until 125 0")" = 0 ]; echo $?)
sv run "$S" --until 100 > "$W/c2.past"; rc=$?
check "2: run --until 100 again: stays at 120, exit 0 (exit $rc)" \
    $(eq "$rc $(raw "$S" state) $(raw "$S" t) $(raw "$S" cause)" "0 paused 120 until")
check "2: ... and says it is already past" $(grep -q '^paused at 120 ns (already past 100 ns)$' "$W/c2.past"; echo $?)

# 3. A quiet step (k % 5 == 4: nothing recorded) moves t, not the bytes
sv step "$S" > /dev/null    # t=130
a=$(tail_of "$S")
sv step "$S" > /dev/null    # t=140, quiet
b=$(tail_of "$S")
check "3: quiet step: t=140" $(eq "$(raw "$S" t)" 140)
check "3: committed bytes unchanged, t_last = t ($a -> $b)" \
    $(eq "${a% *} 140" "$b")
sv run "$S" > /dev/null
wait_w $wp; rc=$?
check "3: the writer finishes (exit $rc)" $(eq "$rc $(tail -1 "$S.out")" "0 steps=100 seals=1")
check "3: svcd check" $("$svcd" check "$S" > /dev/null 2>&1; echo $?)

# 4. Pause while running: nothing moves while paused; run --for while
# running counts from the time reached; run to the end
S=$W/c4.svcd
start "$S" 400 --every 10
wait_ctl "$S"; sleep 0.2
sv pause "$S" > "$W/c4.pause"; rc=$?
check "4: pause while running (exit $rc)" $(eq "$rc $(raw "$S" state) $(raw "$S" cause)" "0 paused pause")
c1=$("$svcd" cache "$S"); sleep 0.3; c2=$("$svcd" cache "$S")
check "4: nothing moves while paused" $(eq "$c1" "$c2")
sv run "$S" > "$W/c4.run"; rc=$?
check "4: run (exit $rc)" $(grep -q '^running (reached ' "$W/c4.run"; echo $?)
sleep 0.2
rr=$(raw "$S" reached); rt=$(raw "$S" t)
r0=$(tail_of "$S"); r0=${r0#* }
check "4: status --raw while running: reached from the store, t from the page (t=$rt reached=$rr tail=$r0)" \
    $([ -n "$rr" ] && [ -n "$r0" ] && [ "$rr" -gt 0 ] && [ "$rr" -ge "$rt" ] && [ "$rr" -le "$r0" ]; echo $?)
sv run "$S" --for 50ns > "$W/c4.for"; rc=$?
th=$(raw "$S" t_hold)
check "4: run --for 50ns while running: until reached + 50 ($r0 -> $th, exit $rc)" \
    $([ $rc = 0 ] && [ -n "$r0" ] && [ "$(raw "$S" state) $(raw "$S" cause)" = "paused until" ] \
      && [ "$th" -ge $((r0 + 50)) ] && ! grep -q 'already past' "$W/c4.for"; echo $?)
sv run "$S" > /dev/null
wait_w $wp; rc=$?
check "4: the writer finishes all its steps (exit $rc)" $(eq "$rc $(tail -1 "$S.out")" "0 steps=400 seals=1")

# 5. Stop while paused: a graceful end
S=$W/c5.svcd
SVCD_PAUSE=start start "$S" 100
wait_ctl "$S"; sv wait "$S" --paused --timeout 5 > /dev/null
sv step "$S" 2 > /dev/null
sv stop "$S" > "$W/c5.stop"; rc=$?
check "5: stop: exit $rc, $(cat "$W/c5.stop")" $(eq "$rc $(cat "$W/c5.stop")" "0 finished at 20 ns (stopped)")
wait_w $wp; rc=$?
check "5: the writer stopped (exit $rc)" $(eq "$rc $(head -1 "$S.out")" "0 stopped")
check "5: svcd check" $("$svcd" check "$S" > /dev/null 2>&1; echo $?)
"$svcd" status "$S" > /dev/null; rc=$?
check "5: no channel after the end (exit $rc)" $(eq $rc 3)

# 6. Leases: the run goes on when the leaseholder dies; a CLI pause stays
S=$W/c6.svcd
start "$S" 2000 --every 5
wait_ctl "$S"
"$W/ctl_lease" "$S" > "$W/c6.lease" &
lp=$!; pids="$pids $lp"
k=0; while ! grep -q paused "$W/c6.lease" 2>/dev/null && [ $k -lt 250 ]; do k=$((k+1)); sleep 0.02; done
check "6: leased pause" $(eq "$(raw "$S" state) $(raw "$S" lease)" "paused 1")
kill -9 $lp; wait $lp 2>/dev/null
# (a hang guard only: the latency is measured in-process below)
k=0; while [ "$(raw "$S" state)" != running ] && [ $k -lt 250 ]; do k=$((k+1)); sleep 0.02; done
check "6: running again after the leaseholder's death" $(eq "$(raw "$S" state)" running)
check "6: lost in --raw" $(eq "$(raw "$S" lost)" 1)
check "6: the writer said so" $(grep -q "the viewer that set this (pid $lp) is gone; running on" "$S.err"; echo $?)
# A leaseholder killed but not reaped (a zombie) is dead too; timed from
# the kill, in-process
timeout 30 "$W/ctl_lease" "$S" --zombie > "$W/c6.zombie"
zl=$(cat "$W/c6.zombie")
zp=$(sed -n 's/^holder=\([0-9]*\) .*/\1/p' "$W/c6.zombie")
zms=$(sed -n 's/.* resumed_ms=\(-\{0,1\}[0-9]*\) .*/\1/p' "$W/c6.zombie")
check "6: a zombie leaseholder: running within 0.5 s, lost ($zl)" \
    $([ -n "$zms" ] && [ "$zms" -ge 0 ] && [ "$zms" -le 500 ] \
      && echo "$zl" | grep -q ' zombie=1 .* lost=1$'; echo $?)
check "6: ... and the writer said so" \
    $([ -n "$zp" ] && grep -q "the viewer that set this (pid $zp) is gone; running on" "$S.err"; echo $?)
sv pause "$S" > /dev/null
sleep 1
check "6: a CLI pause outlives the CLI" $(eq "$(raw "$S" state) $(raw "$S" lease) $(raw "$S" lost)" "paused 0 0")
"$svcd" status "$S" > "$W/c6.status"
check "6: status says who paused it and that it stays" \
    $(grep -Eq "paused by (svcd )?pid [0-9]+ [0-9]+ s ago; stays paused until \`svcd run\`" "$W/c6.status"; echo $?)
# Another controller's command replaces a step before it pauses: the step's
# CLI says so and exits 1 instead of waiting for ever
sv step "$S" 100000 > "$W/c6.step" 2> "$W/c6.step.err" &
sp=$!; pids="$pids $sp"
k=0; while [ "$(raw "$S" state)" != running ] && [ $k -lt 250 ]; do k=$((k+1)); sleep 0.02; done
sv run "$S" > /dev/null
k=0; while kill -0 $sp 2>/dev/null && [ $k -lt 250 ]; do k=$((k+1)); sleep 0.02; done
kill -0 $sp 2>/dev/null; still=$?
wait $sp; rc=$?
check "6: a superseded step: exit 1 and says so (exit $rc: $(cat "$W/c6.step.err"))" \
    $([ $still != 0 ] && [ $rc = 1 ] && grep -q 'superseded by ' "$W/c6.step.err"; echo $?)
sv stop "$S" > /dev/null; wait_w $wp

# 7. Ctrl-C while paused: out within 0.5 s, interrupted, the store whole
S=$W/c7.svcd
SVCD_PAUSE=start start "$S" 100
wait_ctl "$S"; sv wait "$S" --paused --timeout 5 > /dev/null
pg=$(page_of "$S")
timeout 150 "$svcd" wait "$S" --closed --timeout 120 > "$W/c7.wait" &
vp=$!; pids="$pids $vp"
# The waiter (the child of timeout) must have mapped the page before the
# writer closes.  (Its child list is read without a fork: cheap under load.)
att=1; k=0
while [ $att != 0 ] && [ $k -lt 500 ]; do
    kids=""; read -r kids < /proc/$vp/task/$vp/children 2>/dev/null
    for c in $kids; do grep -qF "$pg" /proc/$c/maps 2>/dev/null && att=0; done
    [ $att = 0 ] || { k=$((k+1)); sleep 0.02; }
done
check "7: (the waiter has the page mapped)" $att
kill -INT $wp; wait_w $wp; rc=$?
wait $vp
ims=$(sed -n 's/^sigint_to_close_ms=//p' "$S.out")
check "7: SIGINT: closed within 0.5 s of the signal (${ims:-?} ms in-process, exit $rc)" \
    $([ -n "$ims" ] && [ "$ims" -le 500 ] && [ $rc = 1 ]; echo $?)
check "7: the writer was interrupted" $(grep -q '^interrupted$' "$S.out"; echo $?)
check "7: closed with cause interrupted ($(cat "$W/c7.wait"))" $(eq "$(cat "$W/c7.wait")" "finished at 0 ns (interrupted)")
check "7: svcd check" $("$svcd" check "$S" > /dev/null 2>&1; echo $?)

# 8. Seal: pause --seal and svcd seal each add a segment; with
# SVCD_INTERVAL set, a pause seals by itself after 0.5 s
S=$W/c8.svcd
start "$S" 2000 --every 5
wait_ctl "$S"; sleep 0.1
m0=$(mlines "$S")
sv pause "$S" --seal > /dev/null
check "8: pause --seal adds a manifest line" $(eq "$(wait_lines "$S" 2 $((m0+1)))" $((m0+1)))
t8=$(raw "$S" t)
v=$(wait_tail "$S" "0 $t8")
check "8: after the seal the empty open segment is through t ($v, t=$t8)" $(eq "$v" "0 $t8")
sv step "$S" 2 > /dev/null
sv seal "$S" > "$W/c8.seal"; rc=$?
check "8: svcd seal adds one (exit $rc)" $(eq "$(wait_lines "$S" 2 $((m0+2)))" $((m0+2)))
t8=$(raw "$S" t)
v=$(wait_tail "$S" "0 $t8")
check "8: ... and so after svcd seal ($v, t=$t8)" $(eq "$v" "0 $t8")
check "8: svcd seal says where" $(grep -q '^sealed at ' "$W/c8.seal"; echo $?)
sv stop "$S" > /dev/null; wait_w $wp
S=$W/c8i.svcd
SVCD_INTERVAL=1000 start "$S" 2000 --every 5
wait_ctl "$S"; sleep 0.1
sv pause "$S" > /dev/null
m1=$(mlines "$S")   # (counted from the pause: interval seals before it are fine)
sleep 0.9
m2=$(wait_lines "$S" 1 $((m1+1)))
sleep 0.6
m3=$(mlines "$S")
check "8: SVCD_INTERVAL: no seal at the pause, one after 0.5 s, no more ($m1 $m2 $m3)" \
    $(eq "$m2 $m3" "$((m1+1)) $((m1+1))")
sv stop "$S" > /dev/null; wait_w $wp

# 9. SVCD_CACHE=0: controllable; a pause seals within 1 s, through t
S=$W/c9.svcd
SVCD_CACHE=0 start "$S" 2000 --every 5
wait_ctl "$S"; ok=$?
check "9: SVCD_CACHE=0: controllable, no cache" $([ $ok = 0 ] && [ ! -e "$S/cache" ]; echo $?)
sleep 0.1
m0=$(mlines "$S")
sv pause "$S" > /dev/null
m1=$(wait_lines "$S" 1 $((m0+1)))
t=$(raw "$S" t)
check "9: a pause seals within 1 s ($m0 -> $m1)" $(eq "$m1" $((m0+1)))
check "9: the last segment ends at t ($t)" $(eq "$(tail -1 "$S/manifest" | cut -d' ' -f4)" "$t")
sv stop "$S" > /dev/null; wait_w $wp

# 10. A dead writer is gone; a new writer on the store replaces it; a
# pointer that does not match the page is refused
S=$W/c10.svcd
SVCD_PAUSE=start start "$S" 100
wait_ctl "$S"; sv wait "$S" --paused --timeout 5 > /dev/null
old=$(cut -d' ' -f2 "$S/ctl")
kill -9 $wp; wait $wp 2>/dev/null
"$svcd" status "$S" > "$W/c10.status"; rc=$?
check "10: a dead writer: gone, exit 3 (exit $rc)" \
    $([ $rc = 3 ] && grep -q "^not controllable: the writer (pid $wp) is gone; the store was never closed$" "$W/c10.status"; echo $?)
start "$S" 2000 --every 5
k=0; while [ "$(cut -d' ' -f2 "$S/ctl" 2>/dev/null)" = "$old" ] && [ $k -lt 250 ]; do k=$((k+1)); sleep 0.02; done
check "10: a new writer on the store: running, new nonce" \
    $([ "$(raw "$S" state)" = running ] && [ "$(cut -d' ' -f2 "$S/ctl")" != "$old" ]; echo $?)
cp "$S/ctl" "$W/c10.ctl"
sed 's/^svcdctl1 [0-9a-f]* /svcdctl1 0000000000000001 /' "$W/c10.ctl" > "$S/ctl"
"$svcd" status "$S" > /dev/null; rc=$?
check "10: a pointer with another nonce: exit 3 (exit $rc)" $(eq $rc 3)
cp "$W/c10.ctl" "$S/ctl"
sv stop "$S" > /dev/null; wait_w $wp

# 11. Permissions: a page others can write is refused; a cache root of
# another owner costs the channel, not the run; our own root loses go-w
S=$W/c11.svcd
start "$S" 2000 --every 5
wait_ctl "$S"
pg=$(page_of "$S")
chmod 666 "$pg"
"$svcd" status "$S" > "$W/c11.status"; rc=$?
check "11: chmod 666 control: not controllable (exit $rc)" \
    $([ $rc = 3 ] && grep -q '^not controllable: ' "$W/c11.status"; echo $?)
chmod 644 "$pg"
sv stop "$S" > /dev/null; wait_w $wp
if [ "$(id -u)" != 0 ] && [ "$(stat -c %u /)" != "$(id -u)" ]; then
    S=$W/c11r.svcd
    SVCD_CACHE_DIR=/ "$cw" "$S" 20 > "$S.out" 2> "$S.err"; rc=$?
    check "11: a root of another owner: warned (exit $rc)" \
        $(grep -q '^svcd: no control channel: / is not a directory of your own$' "$S.err"; echo $?)
    check "11: ... and the run is unaffected" \
        $([ $rc = 0 ] && [ ! -e "$S/ctl" ] && "$svcd" check "$S" > /dev/null 2>&1; echo $?)
else
    check "11: a root of another owner (skipped: no such directory)" 0
fi
mkdir -p "$W/shm777"; chmod 777 "$W/shm777"
SVCD_CACHE_DIR=$W/shm777 "$cw" "$W/c11m.svcd" 5 > /dev/null 2>&1
check "11: our own root with mode 0777 becomes 0755" $(eq "$(stat -c %a "$W/shm777")" 755)
# A relative SVCD_CACHE_DIR: the pointer names the page absolutely, so
# the run is controllable from any directory
S=$W/c11rel.svcd
(cd "$W" && SVCD_CACHE_DIR=shmrel SVCD_PAUSE=start exec "$cw" "$S" 50 > "$S.out" 2> "$S.err") &
wp=$!; pids="$pids $wp"
wait_ctl "$S"
(cd / && timeout 30 "$svcd" wait "$S" --paused --timeout 5 > /dev/null); rc=$?
check "11: a relative SVCD_CACHE_DIR: an absolute page, controllable from / (exit $rc)" \
    $([ $rc = 0 ] && case "$(page_of "$S")" in /*) true;; *) false;; esac; echo $?)
sv run "$S" > /dev/null; wait_w $wp

# 12. Another host: exit 3 and the ssh hint
S=$W/c12.svcd
start "$S" 2000 --every 5
wait_ctl "$S"
cp "$S/ctl" "$W/c12.ctl"
awk '{ $3 = "elsewhere"; print }' "$W/c12.ctl" > "$S/ctl"
abs=$(realpath "$S")
hint="not controllable: the run is on host elsewhere (pid $wp): ssh elsewhere svcd"
sv pause "$S" > "$W/c12.out" 2>&1; rc=$?
check "12: another host: exit 3 and the ssh hint (exit $rc)" \
    $([ $rc = 3 ] && grep -qxF "$hint pause $abs --seal" "$W/c12.out"; echo $?)
sv run "$S" --until 125ns > "$W/c12.until" 2>&1; rc=$?
check "12: ... the hint keeps the arguments (exit $rc)" \
    $([ $rc = 3 ] && grep -qxF "$hint run $abs --until 125ns --seal" "$W/c12.until"; echo $?)
sv step "$S" 3 --seal > "$W/c12.step" 2>&1; rc=$?
check "12: ... and adds no second --seal (exit $rc)" \
    $([ $rc = 3 ] && grep -qxF "$hint step $abs 3 --seal" "$W/c12.step"; echo $?)
cp "$W/c12.ctl" "$S/ctl"
sv stop "$S" > /dev/null; wait_w $wp

# 13. Eviction: a dead writer's page goes with an eviction pass, then its
# empty key dir
S=$W/c13.svcd
SVCD_PAUSE=start start "$S" 100
wait_ctl "$S"; sv wait "$S" --paused --timeout 5 > /dev/null
pg=$(page_of "$S"); kd=$(dirname "$pg")
kill -9 $wp; wait $wp 2>/dev/null
check "13: the dead writer's page is there" $([ -f "$pg" ]; echo $?)
SVCD_CACHE=64k "$cw" "$W/c13b.svcd" 5 > /dev/null 2>&1
check "13: an eviction pass removes it" $([ ! -e "$pg" ]; echo $?)
check "13: (its key dir is empty but for the file naming its store)" $(eq "$(ls -A "$kd" 2>/dev/null | grep -vx store | wc -l)" 0)
touch -d '2 minutes ago' "$kd"
SVCD_CACHE=64k "$cw" "$W/c13c.svcd" 5 > /dev/null 2>&1
check "13: the empty key dir goes" $([ ! -e "$kd" ]; echo $?)

# 14 (spec 18). Close while a thread is paused in hold; a forked child
# does not act on the page
out=$("$W/ctl_close_race" "$W/c14.svcd" 2> "$W/c14.err"); rc=$?
check "14: close while paused in another thread: $out" $rc
check "14: ... no thread was left in hold" \
    $([ -z "$(grep -v 'paused at the start' "$W/c14.err")" ]; echo $?)
S=$W/c14f.svcd
"$cw" "$S" 20 --fork > "$S.out" 2> "$S.err"; rc=$?
check "14: --fork: the child's hold returns GO and publishes nothing (exit $rc)" \
    $([ $rc = 0 ] && grep -q '^fork: ok$' "$S.out"; echo $?)
S=c14d.svcd
(cd "$W" && exec "$cw" "$S" 20 --chdir > "$S.out" 2> "$S.err"); rc=$?
check "14: a writer that changed directory removes its relative STORE/ctl at close (exit $rc)" \
    $([ $rc = 0 ] && [ ! -e "$W/$S/ctl" ]; echo $?)
S=$W/c14t.svcd
SVCD_PAUSE=start start "$S" 30 --threads
wait_ctl "$S"; sv wait "$S" --paused --timeout 5 > /dev/null
sv step "$S" 4 > /dev/null
check "14: --threads: step from another thread than main" $(eq "$(raw "$S" t)" 40)
sv run "$S" > /dev/null; wait_w $wp; rc=$?
check "14: --threads: finished (exit $rc)" $(eq "$rc $(tail -1 "$S.out")" "0 steps=30 seals=1")

# Selecting what is recorded (nvc dialect; ctl_writer --select does what
# nvc's wave.c does).  Exports are compared as sorted "time id value"
# lines with an expected one made from an uncontrolled run's export: a
# variable not recorded is x from the step after it was selected out
# until the value recorded when it is selected back.
canon() { # VCD: its value changes, one "time id value" line each, sorted
    awk '/^\$enddefinitions/ { d = 1; next } !d { next } /^#/ { t = substr($0, 2); next }
         /^\$/ { next } NF == 2 { print t, $2, $1; next } { print t, substr($0, 2), substr($0, 1, 1) }' \
        "$1" | sort -k1,1n -k2,2 -s
}
# xspan ID FROM TO < CANON: ID not recorded from FROM until TO ("end": to
# the end): bxxxxxxxx at FROM, its values dropped, its value at TO
xspan() {
    awk -v id="$1" -v from="$2" -v to="$3" '
        $2 != id { print; next }
        { t = $1 + 0 }
        t < from + 0 { last = $3; print; next }
        to == "end" || t < to + 0 { last = $3; next }
        t == to + 0 { at_to = 1 }
        { print }
        END { print from, id, "bxxxxxxxx"; if (to != "end" && !at_to) print to, id, last }'
}
sortc() { sort -k1,1n -k2,2 -s; }
# The uncontrolled run every select case is compared with (30 steps)
SVCD_CTL=0 "$cw" "$W/sref.svcd" 30 > /dev/null 2>&1
"$svcd" export-vcd "$W/sref.svcd" -o "$W/sref.vcd"
canon "$W/sref.vcd" > "$W/sref.canon"
# v3 ($) off at 40 (x from 50), back at 90; v5 (&) off from 50 to the end
xspan '$' 50 90 < "$W/sref.canon" | xspan '&' 50 end | sortc > "$W/s35.expect"

# 15 (spec 14). Select while paused: -v3 -v5 at 40, run to 90, +v3, run;
# -v1 then +v1 in the same pause cancels (no unknown span)
S=$W/c15.svcd
SVCD_PAUSE=start start "$S" 30 --select
wait_ctl "$S"; sv wait "$S" --paused --timeout 5 > /dev/null
check "15: a select-capable writer: recorded=8/8" $(eq "$(raw "$S" recorded)" 8/8)
sv run "$S" --until 40 > /dev/null
sv select "$S" -v3 -'top.v5' --list > "$W/c15.sel"; rc=$?
check "15: select -v3 -top.v5 (exit $rc)" \
    $([ $rc = 0 ] && grep -qx 'recording 6 of 8 variables (since 40 ns)' "$W/c15.sel" \
      && grep -qx -- '- top.v3' "$W/c15.sel" && grep -qx -- '- top.v5' "$W/c15.sel" \
      && grep -qx '+ top.v4' "$W/c15.sel"; echo $?)
sv select "$S" -v1 > /dev/null && sv select "$S" '+top.v*1' > /dev/null; rc=$?
check "15: -v1 then +top.v*1 while paused: recorded=6/8 (exit $rc)" $(eq "$rc $(raw "$S" recorded)" "0 6/8")
"$svcd" status "$S" > "$W/c15.status"
check "15: status shows what is recorded" \
    $(grep -qx '  recording 6 of 8 variables (since 40 ns)' "$W/c15.status"; echo $?)
sv select "$S" -nosuch > "$W/c15.none" 2>&1; rc=$?
check "15: a glob that matches nothing: exit 1, nothing sent (exit $rc)" \
    $([ $rc = 1 ] && grep -q "no variable matches 'nosuch'" "$W/c15.none" \
      && [ "$(raw "$S" recorded)" = 6/8 ]; echo $?)
sv run "$S" --until 90 > /dev/null
sv select "$S" -v3 > "$W/c15.same"; rc=$?
check "15: -v3 again at 90 changes nothing: still since 40 (exit $rc)" \
    $([ $rc = 0 ] && grep -qx 'recording 6 of 8 variables (since 40 ns)' "$W/c15.same"; echo $?)
sv select "$S" +v3 > "$W/c15.back"; rc=$?
check "15: +v3 at 90 (exit $rc)" \
    $([ "$rc $(raw "$S" recorded)" = "0 7/8" ] \
      && grep -qx 'recording 7 of 8 variables (since 90 ns)' "$W/c15.back"; echo $?)
sv run "$S" > /dev/null
wait_w $wp; rc=$?
check "15: the writer finishes (exit $rc)" $(eq "$rc $(tail -1 "$S.out")" "0 steps=30 seals=1")
check "15: svcd check" $("$svcd" check "$S" > /dev/null 2>&1; echo $?)
"$svcd" info "$S" > "$W/c15.info"
check "15: info: not recorded: 2 spans" $(grep -q '^not recorded: 2 spans' "$W/c15.info"; echo $?)
"$svcd" export-vcd "$S" -o "$W/c15.vcd"
canon "$W/c15.vcd" > "$W/c15.canon"
check "15: the export: v3 x from 50 until 90, v5 x from 50 on, the rest as without control" \
    $(cmp -s "$W/c15.canon" "$W/s35.expect"; echo $?)
check "15: ... v3 is bxxxxxxxx at #50" \
    $(awk '/^#/ { t = $0 } t == "#50" && $0 == "bxxxxxxxx $" { f = 1 } END { exit !f }' "$W/c15.vcd"; echo $?)
S=$W/c15n.svcd
SVCD_PAUSE=start start "$S" 30
wait_ctl "$S"; sv wait "$S" --paused --timeout 5 > /dev/null
sv select "$S" -v3 > "$W/c15n.out" 2>&1; rc=$?
check "15: a writer without SELECT: exit 1 (exit $rc)" \
    $([ $rc = 1 ] && grep -q 'this writer cannot change what it records' "$W/c15n.out"; echo $?)
sv run "$S" > /dev/null; wait_w $wp

# 16 (spec 15). The same across seals (every 3 steps): long keyframes
S=$W/c16.svcd
SVCD_PAUSE=start start "$S" 30 --select --seal-every 3
wait_ctl "$S"; sv wait "$S" --paused --timeout 5 > /dev/null
sv run "$S" --until 40 > /dev/null
sv select "$S" -v3 -v5 > /dev/null
sv run "$S" --until 90 > /dev/null
sv select "$S" +v3 > /dev/null
sv run "$S" > /dev/null
wait_w $wp; rc=$?
check "16: the writer finishes (exit $rc)" $(eq "$rc" 0)
check "16: svcd check" $("$svcd" check "$S" > /dev/null 2>&1; echo $?)
"$svcd" info "$S" > "$W/c16.info"
check "16: keyframes with an off-bitmap ($(grep '^not recorded' "$W/c16.info"))" \
    $(grep -Eq '^not recorded: 2 spans \([1-9][0-9]* keyframes? with an off-bitmap\)' "$W/c16.info"; echo $?)
"$svcd" export-vcd "$S" -o "$W/c16.vcd"
canon "$W/c16.vcd" > "$W/c16.canon"
check "16: the export is the same as without seals" $(cmp -s "$W/c16.canon" "$W/s35.expect"; echo $?)
check "16: segment-wise replay is the same as whole" $(parts "$S")

# 17 (spec 16). Continuation: sealed while paused at 90, then v3 selected
# back: the next segment starts with TIME 90 again
S=$W/c17.svcd
SVCD_PAUSE=start start "$S" 30 --select
wait_ctl "$S"; sv wait "$S" --paused --timeout 5 > /dev/null
sv run "$S" --until 40 > /dev/null
sv select "$S" -v3 > /dev/null
sv run "$S" --until 90 > /dev/null
sv seal "$S" > /dev/null
sv select "$S" +v3 > /dev/null
sv run "$S" > /dev/null
wait_w $wp; rc=$?
check "17: the writer finishes (exit $rc)" $(eq "$rc" 0)
check "17: a segment starts at the time the one before ends (90)" \
    $(sort -k2,2n "$S/manifest" | awk 'NR > 1 && $3 == p && p == 90 { c = 1 } { p = $4 } END { exit !c }'; echo $?)
check "17: svcd check" $("$svcd" check "$S" > /dev/null 2>&1; echo $?)
"$svcd" export-vcd "$S" -o "$W/c17.vcd"
check "17: no time twice in the export" $([ -z "$(grep '^#' "$W/c17.vcd" | sort | uniq -d)" ]; echo $?)
canon "$W/c17.vcd" > "$W/c17.canon"
xspan '$' 50 90 < "$W/sref.canon" | sortc > "$W/c17.expect"
check "17: the export: v3 x from 50 until 90" $(cmp -s "$W/c17.canon" "$W/c17.expect"; echo $?)
check "17: segment-wise replay is the same as whole" $(parts "$S")
# A continuation of the step that wrote the M_OFF: -v3 at 40 (M_OFF at
# 50), sealed at 50, +v3 there: v3 is never x.  Then seals in a row while
# paused at 50 (+v5, +v6 each in a continuation segment of its own), -v1
# at 50 and +v1 after a seal at 60.  Checked while the continuation is
# still in the open segment, once saved, and at the end.
S=$W/c17c.svcd
SVCD_PAUSE=start start "$S" 30 --select
wait_ctl "$S"; sv wait "$S" --paused --timeout 5 > /dev/null
sv run "$S" --until 40 > /dev/null
sv select "$S" -v3 -v5 -v6 > /dev/null
sv run "$S" --until 50 > /dev/null
sv seal "$S" > /dev/null
sv select "$S" +v3 > /dev/null
check "17: continuation still open: segment-wise replay is the same as whole" $(parts "$S")
check "17: ... and v3 is not x at 50" $(! grep -q '^V 4 bx' "$S.parts"; echo $?)
sv seal "$S" > /dev/null
check "17: continuation saved: the same" $(parts "$S")
sv select "$S" +v5 > /dev/null
sv seal "$S" > /dev/null
sv select "$S" +v6 -v1 > /dev/null
sv run "$S" --until 60 > /dev/null
sv seal "$S" > /dev/null
sv select "$S" +v1 > /dev/null
sv run "$S" > /dev/null
wait_w $wp; rc=$?
check "17: the writer finishes (exit $rc)" $(eq "$rc" 0)
check "17: continuations in a row: svcd check" $("$svcd" check "$S" > /dev/null 2>&1; echo $?)
check "17: ... three segments start at 50, one at 60" \
    $([ "$(cut -d' ' -f3 "$S/manifest" | grep -cx 50)" = 3 ] \
      && [ "$(cut -d' ' -f3 "$S/manifest" | grep -cx 60)" = 1 ]; echo $?)
check "17: ... segment-wise replay is the same as whole" $(parts "$S")
"$svcd" export-vcd "$S" -o "$W/c17c.vcd"
canon "$W/c17c.vcd" > "$W/c17c.canon"
sortc < "$W/sref.canon" > "$W/c17c.expect"
check "17: ... the export is the same as without control" $(cmp -s "$W/c17c.canon" "$W/c17c.expect"; echo $?)

# 18 (spec 17). SVCD_RECORD=none: every variable x from the second step
# (10) until selected; +all (as --all) at 40 brings them back
S=$W/c18.svcd
SVCD_RECORD=none SVCD_PAUSE=start start "$S" 30 --select
wait_ctl "$S"; sv wait "$S" --paused --timeout 5 > /dev/null
check "18: SVCD_RECORD=none: recorded=0/8 at the start" $(eq "$(raw "$S" recorded)" 0/8)
sv run "$S" --until 40 > /dev/null
sv select "$S" --all > /dev/null; rc=$?
check "18: --all (exit $rc)" $(eq "$rc $(raw "$S" recorded)" "0 8/8")
sv run "$S" > /dev/null
wait_w $wp; rc=$?
check "18: the writer finishes, no warning (exit $rc)" $([ $rc = 0 ] && ! grep -q SVCD_RECORD "$S.err"; echo $?)
check "18: svcd check" $("$svcd" check "$S" > /dev/null 2>&1; echo $?)
"$svcd" export-vcd "$S" -o "$W/c18.vcd"
canon "$W/c18.vcd" > "$W/c18.canon"
cp "$W/sref.canon" "$W/c18.e0"
for id in '!' '"' '#' '$' '%' '&' "'" '('; do xspan "$id" 10 40 < "$W/c18.e0" > "$W/c18.e1"; mv "$W/c18.e1" "$W/c18.e0"; done
sortc < "$W/c18.e0" > "$W/c18.expect"
check "18: the export: every variable x from 10 until 40" $(cmp -s "$W/c18.canon" "$W/c18.expect"; echo $?)
SVCD_RECORD=none "$cw" "$W/c18w.svcd" 5 > /dev/null 2> "$W/c18w.err"
check "18: SVCD_RECORD=none without SELECT: a warning" \
    $(grep -q 'SVCD_RECORD=none: this writer cannot change what it records; ignored' "$W/c18w.err"; echo $?)
SVCD_CTL=0 SVCD_RECORD=none "$cw" "$W/c18c.svcd" 5 --select > /dev/null 2> "$W/c18c.err"
check "18: SVCD_RECORD=none with SVCD_CTL=0: a warning" \
    $(grep -q 'SVCD_RECORD=none: no control channel (SVCD_CTL=0); every variable is recorded' "$W/c18c.err"; echo $?)
SVCD_RECORD=some SVCD_PAUSE= "$cw" "$W/c18x.svcd" 5 --select > /dev/null 2> "$W/c18x.err"
check "18: SVCD_RECORD=some: a warning" \
    $(grep -q "SVCD_RECORD=some is neither 'none' nor 'all'; ignored" "$W/c18x.err"; echo $?)

echo "run-ctl: $pass passed, $fail failed"
[ $fail = 0 ]
