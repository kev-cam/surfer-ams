/* SPDX-License-Identifier: GPL-3.0-or-later
 * SPDX-FileCopyrightText: 2026 D. Kevin Cameron
 *
 * The stores of the analog tests: real signals as events (a level, or a
 * level and a slope), written with svcd_nvcw.h.
 *
 *   ams_gen DIR CASE [--seal-steps K] [--no-select] [--no-seal] [--flat]
 *                    [--unit-exp E] [--live MS] [--hold-at K] [--hold-save N]
 *
 * Every number is made with + - * / on doubles and integers, or given by
 * its bits (no libm), so a case is the same store on every machine.  All
 * cases: scope "module top", handles 1.. in the order below; eval(e, t)
 * is svcd_analog_eval.  Times are "count @ exp".  A case ends at the time
 * of its last step unless an end is given.
 *
 *   ramp    unit 1 fs.  ramp (real, V).  k = 0..100 at 10k @ -9: k < 100
 *           slope(0.25 k, 2.5e7), k = 100 level(25.0).  One segment.
 *   tri     unit 1 ps.  tri (real, V), gate (1 bit), saw (real).  k = 0..40
 *           at k @ -6: tri slope(Lk, +1e6 for even k, -1e6 for odd) with
 *           L0 = 0 and Lk = eval(event k-1, t_k), plus 0.125 when k % 8 ==
 *           5 (a jump); gate = k & 1; saw slope(0.0, 1e6) at every k (the
 *           same level and slope 41 times).  After k = 14 a step with no
 *           values at 14500 @ -9.  Ends at 50 @ -6.  Sealed every 8 steps:
 *           the second seal falls on the step with no values.
 *   widths  unit 1 ns.  f32, f64, mix, lp (low-precision), special, lps
 *           (low-precision): reals.  k = 0..15 at k @ -9: f32 level(0.5 k);
 *           f64 level(0.1 k); mix slope(0.5 k, 0.1) for even k, slope(0.1 k,
 *           2.0) for odd; lp level(0.1 k); special: NaN 7ff8000000abcdef,
 *           +inf, -0.0, slope(1.0, -0.0), slope(1.0, NaN 7ff80000deadbeef),
 *           the smallest denormal, then level(1.0); lps slope(1.0, 1e-50)
 *           at 0 (the slope narrows to +0.0: a level), then slope(1.0 + k,
 *           0.1).  At k = 8 first f32 level(100.0) and mix slope(7.0, 3.0),
 *           then delta cycle 1 with the step's values: the last wins.
 *   integ   unit 1 fs.  x (real).  k = 0..4999 at k @ -12: slope(x_k, 1000 +
 *           k) with x_0 = 1.0, x_{k+1} = eval(event k, t_{k+1}).  Sealed
 *           every 1000 steps.
 *   burst   unit 1 ns.  v (real, V), clk (1 bit), hold (real).  A: j = 0..4
 *           at j * 10^6 @ -9: v level(0.5 j), clk = j & 1; hold slope(1.0,
 *           0.5) at j = 0 and never again.  B: i = 0..1999 at
 *           4000001000000000 + 250 i @ -18: v slope(2.0 + 0.0625 (i % 16),
 *           +1e12 for even i, -1e12 for odd), clk = (i / 100) & 1.  C: at
 *           5000000 @ -9 v level(0.0), clk 0; at 6000000 @ -9 level(1.0),
 *           clk 1.  A change of unit seals; also every 500 steps: 6 segments.
 *   far     unit 1 ns.  v (real).  i = 0..9 at 10^21 + i @ -21: slope(1.0,
 *           1e15).  One segment.
 *   select  unit 1 ns.  a, b (reals), d (8 bits), c (real).  k = 0..19 at
 *           10k @ -9: a slope(k, 1e8) at even k; b level(0.5 k); d = k; c
 *           level(2.5) at k = 0 only.  After the step's values: k = 3 c
 *           off; k = 4 c on; k = 6 a, b, c off; k = 13 a, b, c on; k = 15 b
 *           off; after step 17: a seal, the step at 170 @ -9 again, b on (a
 *           continuation segment).  Sealed every 4 steps.
 *
 * Five more are not fixtures: corners of the writer (tests/run-ams.sh).
 *
 *   late    unit 1 ns.  a (real), b (real, A), c (real), n (4 bits).  k =
 *           0..5 at k @ -6: a slope(k, 1e3), selected out and back within
 *           step 1 (nothing happens); b has its first value at k = 3
 *           (level(1.5)) and slope(2.0, -1.0) at k = 4, given in a second
 *           visit of that step; c never has one (selected out at k = 1 and
 *           back at k = 2: nothing to write); n = k from k = 2, selected
 *           out at k = 4 before the second visit (its M_OFF belongs to the
 *           next later step, k = 5).  Ends at 5500 @ -9, which the us
 *           segment cannot hold: the end is alone in a segment of ns.
 *   span    unit 1 ns.  v (real).  Steps at 7, 7 + 2^64, 6 + 2 x 2^64 and
 *           14 + 3 x 2^64 @ -21: level(1.0), slope(3.0, 1.0), level(2.0),
 *           level(4.0).  The second is 2^64 ticks after the first and
 *           starts a segment; the third is the last tick that segment can
 *           hold; the fourth starts another.
 *   errors  every call that must return -1, between steps that are kept;
 *           prints "errors: N passed, M failed".
 *   revisit unit 1 ns.  v, s (reals), n (8 bits), q (real).  A variable
 *           selected out is recorded through the end of that step, later
 *           visits of it included.  At 10 @ -9: v level(1.0), s slope(1.0,
 *           1e6), n = 1, q level(0.25).  At 20 @ -9: v level(2.0), s
 *           slope(2.0, 1e6), n = 2, then v, s, n, q off.  A seal, and 20 @
 *           -9 again: v level(3.0), s slope(3.0, 2e6), n = 3 (recorded: the
 *           step's values), q on (its M_OFF was only due: the event in
 *           force once more, a repeat).  A seal, and the same time as 2 @
 *           -8: v level(3.5).  At 30 @ -9: v level(4.0), n = 4 (off now:
 *           the state only; the M_OFFs of v, s, n), q level(0.5).  At 40 @
 *           -9: v, s, n on (the events in force: v 4.0, s as it began at 20
 *           ns, n 4).  --no-seal: without the two seals.
 *   limit   unit 1 fs.  v (real).  level(1.0) at 1 @ 0, level(2.0) at 2^64 -
 *           2 @ -15: the last time 64 bits of the store unit can say.  The
 *           times after it are refused, and so is the end at 40000 @ 0
 *           (the store has none); prints "limit: N passed, M failed".
 *
 * More exist to be refused, written by hand (svcd.h and the record
 * encoders, not svcd_nvcw; four steps at k @ -9, every variable level(0.5
 * k)): bad-records (a ramp schema that declares records 3) and
 * bad-lowprec (the variables of widths, with one record of lp in the
 * 64-bit form); and bad-analog-r1, bad-past-late, bad-past-unit,
 * bad-kf-time, bad-kf-state, bad-kf-event, bad-base, bad-form, bad-zero-slope,
 * bad-r1-time, bad-span, bad-varint, bad-delta (see the H_ list below);
 * bad-open-base (a running writer whose open segment has bytes and no
 * time base).  And some that are right: freal, r2 records with an F_REAL
 * variable (a raw double per record) next to an F_ANALOG one; beyond, a
 * store of 1 ns whose times do not fit 64 bits of ns (svcd_nvcw would not
 * write it; exact readers read it, the 64-bit ones must refuse), with
 * beyond-open and beyond-end-open, the same in the open segment of a
 * running writer.
 *
 *   --seal-steps K   seal every K steps instead (0: never)
 *   --no-select      select without its script
 *   --no-seal        revisit without its seals
 *   --flat           every slope is given as +0.0: a store of levels only
 *   --unit-exp E     another store unit, 10^E s
 *   --live MS        sleep MS ms after each step; at the end "steps=N seals=M"
 *   --hold-at K      after the values of step K (the K+1st) and before its
 *                    end: print "held", wait until the file DIR.go exists
 *   --hold-save N    the saver of segment N (the forked child) waits until
 *                    the file DIR.save exists before it writes anything:
 *                    the segment stays sealed and not saved, the writer
 *                    goes on in the next one (not with SVCD_NOFORK=1)
 */
#include "svcd.h"
#include "svcd_nvc.h"
#include "svcd_nvcw.h"

#include <pthread.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <time.h>
#include <unistd.h>

static const char *dir;
static svcd_nvcw *w;
static int no_select, no_seal, flat, live_ms = -1, hold_at = -1, hold_save = -1;
static int nsteps;
static int nforks; /* so far: the writer forks once per segment, to save it */
static svcd_time t_last; /* of the last step begun */

static void hold(void);

static void die(const char *what)
{
    fprintf(stderr, "ams_gen: %s failed\n", what);
    exit(1);
}

static void sleep_ms(int ms)
{
    struct timespec ts;
    ts.tv_sec = ms / 1000;
    ts.tv_nsec = (long)(ms % 1000) * 1000000L;
    nanosleep(&ts, NULL);
}

static double from_bits(uint64_t b)
{
    double d;
    memcpy(&d, &b, 8);
    return d;
}

static svcd_time T2(uint64_t lo, uint64_t hi, int32_t exp)
{
    svcd_time t;
    svcd_time_set(&t, lo, hi, exp);
    return t;
}
static svcd_time T(uint64_t count, int32_t exp) { return T2(count, 0, exp); }

static void step(svcd_time t)
{
    t_last = t;
    if (svcd_nvcw_time(w, &t)) die("svcd_nvcw_time");
}

static void end_step(void)
{
    if (nsteps == hold_at) hold();
    if (svcd_nvcw_end_step(w)) die("svcd_nvcw_end_step");
    ++nsteps;
    if (live_ms > 0) sleep_ms(live_ms);
}

static void level(int v, double l)
{
    if (svcd_nvcw_level(w, v, l)) die("svcd_nvcw_level");
}
static void slope(int v, double l, double s)
{
    if (svcd_nvcw_slope(w, v, l, flat ? 0.0 : s)) die("svcd_nvcw_slope");
}
static void bits(int v, uint64_t x)
{
    if (svcd_nvcw_bits_value(w, v, x)) die("svcd_nvcw_bits_value");
}
static void sel(int v, int on)
{
    if (!no_select && svcd_nvcw_select(w, v, on)) die("svcd_nvcw_select");
}
static int real(const char *name, uint32_t aflags, const char *unit)
{
    const int v = svcd_nvcw_real(w, name, aflags, unit);
    if (v < 0) die("svcd_nvcw_real");
    return v;
}
static int wire(const char *name, uint32_t width)
{
    const int v = svcd_nvcw_bits(w, name, width);
    if (v < 0) die("svcd_nvcw_bits");
    return v;
}
static void begin(void)
{
    if (svcd_nvcw_begin(w)) die("svcd_nvcw_begin");
}

static void gen_ramp(void)
{
    const int ramp = real("ramp", 0, "V");
    begin();
    for (int k = 0; k <= 100; ++k) {
        step(T(10 * (uint64_t)k, -9));
        if (k < 100)
            slope(ramp, 0.25 * k, 2.5e7);
        else
            level(ramp, 25.0);
        end_step();
    }
}

static svcd_time gen_tri(void)
{
    const int tri = real("tri", 0, "V"), gate = wire("gate", 1), saw = real("saw", 0, NULL);
    double l = 0.0, s = 0.0;
    svcd_time tp = T(0, -6);
    begin();
    for (int k = 0; k <= 40; ++k) {
        const svcd_time t = T((uint64_t)k, -6);
        if (k > 0) {
            l = svcd_analog_eval(l, s, 1, &t, &tp);
            if (k % 8 == 5) l = l + 0.125;
        }
        s = (k & 1) ? -1e6 : 1e6;
        tp = t;
        step(t);
        slope(tri, l, s);
        bits(gate, (uint64_t)(k & 1));
        slope(saw, 0.0, 1e6);
        end_step();
        if (k == 14) {
            step(T(14500, -9));
            end_step();
        }
    }
    return T(50, -6);
}

static void gen_widths(void)
{
    const int f32 = real("f32", 0, NULL), f64 = real("f64", 0, NULL), mix = real("mix", 0, NULL);
    const int lp = real("lp", SVCD_NVC_AF_LOWPREC, NULL), special = real("special", 0, NULL);
    const int lps = real("lps", SVCD_NVC_AF_LOWPREC, NULL);
    begin();
    for (int k = 0; k <= 15; ++k) {
        step(T((uint64_t)k, -9));
        if (k == 8) {
            level(f32, 100.0);
            slope(mix, 7.0, 3.0);
            if (svcd_nvcw_delta(w, 1)) die("svcd_nvcw_delta");
        }
        level(f32, 0.5 * k);
        level(f64, 0.1 * k);
        if (k & 1)
            slope(mix, 0.1 * k, 2.0);
        else
            slope(mix, 0.5 * k, 0.1);
        level(lp, 0.1 * k);
        switch (k) {
        case 0: level(special, from_bits(UINT64_C(0x7ff8000000abcdef))); break;
        case 1: level(special, from_bits(UINT64_C(0x7ff0000000000000))); break;
        case 2: level(special, from_bits(UINT64_C(0x8000000000000000))); break;
        case 3: slope(special, 1.0, from_bits(UINT64_C(0x8000000000000000))); break;
        case 4: slope(special, 1.0, from_bits(UINT64_C(0x7ff80000deadbeef))); break;
        case 5: level(special, from_bits(UINT64_C(0x0000000000000001))); break;
        default: level(special, 1.0); break;
        }
        if (k == 0)
            slope(lps, 1.0, 1e-50);
        else
            slope(lps, 1.0 + k, 0.1);
        end_step();
    }
}

static void gen_integ(void)
{
    const int x = real("x", 0, NULL);
    double xk = 1.0;
    begin();
    for (int k = 0; k < 5000; ++k) {
        const svcd_time t = T((uint64_t)k, -12), tn = T((uint64_t)k + 1, -12);
        const double u = 1000.0 + k;
        step(t);
        slope(x, xk, u);
        end_step();
        xk = svcd_analog_eval(xk, u, 1, &tn, &t);
    }
}

static void gen_burst(void)
{
    const int v = real("v", 0, "V"), clk = wire("clk", 1), hold = real("hold", 0, NULL);
    begin();
    for (int j = 0; j <= 4; ++j) {
        step(T((uint64_t)j * 1000000, -9));
        level(v, 0.5 * j);
        bits(clk, (uint64_t)(j & 1));
        if (j == 0) slope(hold, 1.0, 0.5);
        end_step();
    }
    for (int i = 0; i < 2000; ++i) {
        step(T(UINT64_C(4000001000000000) + 250 * (uint64_t)i, -18));
        slope(v, 2.0 + 0.0625 * (i % 16), (i & 1) ? -1e12 : 1e12);
        bits(clk, (uint64_t)((i / 100) & 1));
        end_step();
    }
    step(T(5000000, -9));
    level(v, 0.0);
    bits(clk, 0);
    end_step();
    step(T(6000000, -9));
    level(v, 1.0);
    bits(clk, 1);
    end_step();
}

static void gen_far(void)
{
    const int v = real("v", 0, NULL);
    /* 10^21 = 54 * 2^64 + 3875820019684212736 */
    const uint64_t hi = 54, lo = UINT64_C(3875820019684212736);
    begin();
    for (int i = 0; i < 10; ++i) {
        step(T2(lo + (uint64_t)i, hi, -21));
        slope(v, 1.0, 1e15);
        end_step();
    }
}

static void gen_select(void)
{
    const int a = real("a", 0, NULL), b = real("b", 0, NULL), d = wire("d", 8);
    const int c = real("c", 0, NULL);
    begin();
    for (int k = 0; k < 20; ++k) {
        step(T(10 * (uint64_t)k, -9));
        if (!(k & 1)) slope(a, (double)k, 1e8);
        level(b, 0.5 * k);
        bits(d, (uint64_t)k);
        if (k == 0) level(c, 2.5);
        if (k == 3) sel(c, 0);
        if (k == 4) sel(c, 1);
        if (k == 6) {
            sel(a, 0);
            sel(b, 0);
            sel(c, 0);
        }
        if (k == 13) {
            sel(a, 1);
            sel(b, 1);
            sel(c, 1);
        }
        if (k == 15) sel(b, 0);
        end_step();
        if (k == 17 && !no_select) {
            /* a seal, and the step goes on in the next segment */
            if (svcd_nvcw_seal(w)) die("svcd_nvcw_seal");
            step(T(170, -9));
            sel(b, 1);
            end_step();
        }
    }
}

static svcd_time gen_late(void)
{
    const int a = real("a", 0, NULL), b = real("b", 0, "A"), c = real("c", 0, NULL);
    const int n = wire("n", 4);
    begin();
    for (int k = 0; k <= 5; ++k) {
        step(T((uint64_t)k, -6));
        slope(a, (double)k, 1e3);
        if (k == 1) {
            /* out and back in one step: a never is off */
            sel(a, 0);
            sel(a, 1);
        }
        if (k == 1) sel(c, 0);
        if (k == 2) sel(c, 1);
        if (k >= 2) bits(n, (uint64_t)k);
        if (k == 3) level(b, 1.5);
        if (k == 4) sel(n, 0);
        end_step();
        if (k == 4) {
            /* the step goes on */
            step(T(4, -6));
            slope(b, 2.0, -1.0);
            end_step();
        }
    }
    return T(5500, -9);
}

static void gen_span(void)
{
    const int v = real("v", 0, NULL);
    begin();
    step(T2(7, 0, -21));
    level(v, 1.0);
    end_step();
    step(T2(7, 1, -21)); /* 2^64 ticks after the base: a new segment */
    slope(v, 3.0, 1.0);
    end_step();
    step(T2(6, 2, -21)); /* 2^64 - 1 after that base: the last tick it holds */
    level(v, 2.0);
    end_step();
    step(T2(14, 3, -21)); /* 2^65 + 7 after that base */
    level(v, 4.0);
    end_step();
}

static void gen_revisit(void)
{
    const int v = real("v", 0, NULL), s = real("s", 0, NULL), n = wire("n", 8);
    const int q = real("q", 0, NULL);
    begin();
    step(T(10, -9));
    level(v, 1.0);
    slope(s, 1.0, 1e6);
    bits(n, 1);
    level(q, 0.25);
    end_step();
    step(T(20, -9));
    level(v, 2.0);
    slope(s, 2.0, 1e6);
    bits(n, 2);
    sel(v, 0);
    sel(s, 0);
    sel(n, 0);
    sel(q, 0);
    end_step();
    /* the step goes on: its values are the step's, selected out or not */
    if (!no_seal && svcd_nvcw_seal(w)) die("svcd_nvcw_seal");
    step(T(20, -9));
    level(v, 3.0);
    slope(s, 3.0, 2e6);
    bits(n, 3);
    sel(q, 1);
    end_step();
    if (!no_seal && svcd_nvcw_seal(w)) die("svcd_nvcw_seal");
    step(T(2, -8)); /* the same time, in another unit */
    level(v, 3.5);
    end_step();
    step(T(30, -9));
    level(v, 4.0);
    bits(n, 4);
    level(q, 0.5);
    end_step();
    step(T(40, -9));
    sel(v, 1);
    sel(s, 1);
    sel(n, 1);
    end_step();
}

static int e_pass, e_fail;
static void expect(int got, int want, const char *what)
{
    if (got == want)
        ++e_pass;
    else {
        ++e_fail;
        printf("FAIL: %s: returned %d, not %d\n", what, got, want);
    }
}

/* The last time 64 bits of the store unit (1 fs) can say, and none after */
static svcd_time gen_limit(void)
{
    const int v = real("v", 0, NULL);
    svcd_time t;
    begin();
    step(T(1, 0));
    level(v, 1.0);
    end_step();
    t = T(UINT64_MAX, -15);
    expect(svcd_nvcw_time(w, &t), -1, "a time of 2^64 - 1 store units");
    t = T2(0, 1, -15);
    expect(svcd_nvcw_time(w, &t), -1, "a time of 2^64 store units");
    t = T(18447, 0);
    expect(svcd_nvcw_time(w, &t), -1, "a time beyond 64 bits of the store unit, in seconds");
    /* (2^64 - 1) x 10^6 zs = 999999 x 2^64 + (2^64 - 10^6) */
    t = T2(UINT64_C(18446744073708551616), 999999, -21);
    expect(svcd_nvcw_time(w, &t), -1, "a time of 2^64 - 1 store units, in zs");
    t = T(UINT64_MAX - 1, -15);
    expect(svcd_nvcw_time(w, &t), 0, "a time of 2^64 - 2 store units");
    expect(svcd_nvcw_level(w, v, 2.0), 0, "a level there");
    expect(svcd_nvcw_end_step(w), 0, "that step's end");
    t = T(UINT64_MAX, -15);
    expect(svcd_nvcw_time(w, &t), -1, "the next store unit");
    return T(40000, 0);
}

/* The calls that are refused.  The scope "top" is open. */
static svcd_time gen_errors(void)
{
    svcd_time t;
    expect(svcd_nvcw_real(w, "x", 2, NULL), -1, "a real with an unknown flag");
    expect(svcd_nvcw_real(w, "two words", 0, NULL), -1, "a name with a blank");
    expect(svcd_nvcw_real(w, "", 0, NULL), -1, "an empty name");
    expect(svcd_nvcw_bits(w, "x", 0), -1, "0 bits");
    expect(svcd_nvcw_bits(w, "x", 65), -1, "65 bits");
    expect(svcd_nvcw_scope(w, "module", "a b"), -1, "a scope name with a blank");
    expect(svcd_nvcw_scope(w, "module", "u"), 0, "a scope");
    const int r = real("r", 0, NULL);
    expect(svcd_nvcw_upscope(w), 0, "upscope");
    const int n = wire("n", 64);
    expect(svcd_nvcw_upscope(w), 0, "upscope of top");
    expect(svcd_nvcw_upscope(w), -1, "upscope with no scope open");
    t = T(10, -9);
    expect(svcd_nvcw_time(w, &t), -1, "a time before svcd_nvcw_begin");
    expect(svcd_nvcw_level(w, r, 1.0), -1, "a value before svcd_nvcw_begin");
    begin();
    expect(svcd_nvcw_begin(w), -1, "svcd_nvcw_begin twice");
    expect(svcd_nvcw_real(w, "late", 0, NULL), -1, "a declaration after svcd_nvcw_begin");
    expect(svcd_nvcw_scope(w, "module", "late"), -1, "a scope after svcd_nvcw_begin");
    expect(svcd_nvcw_level(w, r, 1.0), -1, "a value before the first svcd_nvcw_time");
    expect(svcd_nvcw_bits_value(w, n, 1), -1, "bits before the first svcd_nvcw_time");
    expect(svcd_nvcw_select(w, r, 0), -1, "a select before the first svcd_nvcw_time");
    expect(svcd_nvcw_delta(w, 1), -1, "a delta before the first svcd_nvcw_time");
    expect(svcd_nvcw_end_step(w), -1, "svcd_nvcw_end_step with no step");
    expect(svcd_nvcw_seal(w), 0, "a seal with nothing to seal");
    expect(svcd_nvcw_time(w, &t), 0, "the first time");
    expect(svcd_nvcw_time(w, &t), -1, "svcd_nvcw_time inside a step");
    expect(svcd_nvcw_seal(w), -1, "a seal inside a step");
    expect(svcd_nvcw_level(w, 99, 1.0), -1, "an unknown variable");
    expect(svcd_nvcw_level(w, -1, 1.0), -1, "variable -1");
    expect(svcd_nvcw_level(w, n, 1.0), -1, "a level for bits");
    expect(svcd_nvcw_slope(w, n, 1.0, 1.0), -1, "a slope for bits");
    expect(svcd_nvcw_bits_value(w, r, 1), -1, "bits for a real");
    expect(svcd_nvcw_select(w, 99, 1), -1, "a select of an unknown variable");
    expect(svcd_nvcw_slope(w, r, 1.0, 2.0), 0, "a slope");
    expect(svcd_nvcw_bits_value(w, n, UINT64_MAX), 0, "64 bits");
    expect(svcd_nvcw_end_step(w), 0, "the step's end");
    t = T(5, -9);
    expect(svcd_nvcw_time(w, &t), -1, "a time going back");
    t = T(9999999, -15);
    expect(svcd_nvcw_time(w, &t), -1, "a time going back by 1 fs");
    t = T(1, 1);
    expect(svcd_nvcw_time(w, &t), -1, "a time with exponent 1");
    t = T(1, -22);
    expect(svcd_nvcw_time(w, &t), -1, "a time with exponent -22");
    t = T2(0, UINT64_C(1) << 63, -21);
    expect(svcd_nvcw_time(w, &t), -1, "a time of 2^127 zs");
    t = T(UINT64_C(170141183460469232), 0);
    expect(svcd_nvcw_time(w, &t), -1, "a time past the last second of the range");
    t = T(UINT64_MAX, -9);
    expect(svcd_nvcw_time(w, &t), -1, "a time of 2^64 - 1 store units");
    t = T(UINT64_C(18446744074), 0);
    expect(svcd_nvcw_time(w, &t), -1, "a time beyond 64 bits of the store unit, in seconds");
    t = T(10000, -12);
    expect(svcd_nvcw_time(w, &t), 0, "the time reached again, in another unit");
    expect(svcd_nvcw_level(w, r, 3.0), 0, "a level");
    expect(svcd_nvcw_end_step(w), 0, "that step's end");
    t = T(20, -9);
    expect(svcd_nvcw_time(w, &t), 0, "a later time");
    expect(svcd_nvcw_bits_value(w, n, 5), 0, "bits");
    expect(svcd_nvcw_end_step(w), 0, "its end");
    return T(20, -9);
}

/*----------------------------------------------------------------------
 * The cases that are not written with svcd_nvcw
 */
typedef struct sec {
    char *p;
    size_t len;
} sec;
static void put(sec *s, const void *p, size_t n)
{
    s->p = (char *)realloc(s->p, s->len + n + 1);
    if (!s->p) die("realloc");
    memcpy(s->p + s->len, p, n);
    s->len += n;
}
static void put32(sec *s, uint32_t v) { put(s, &v, 4); }
static void section(sec *blob, uint32_t type, const sec *body)
{
    const uint64_t n = body->len;
    put32(blob, type);
    put32(blob, 0);
    put(blob, &n, 8);
    put(blob, body->p, body->len);
}

/* nreal real variables (lowprec: a bit per variable that is low-precision;
 * plain: a bit per variable that is F_REAL, raw doubles, instead of
 * F_ANALOG) under top, a store unit of 1 ns, records as declared */
static svcd_writer *hand_open2(int nreal, const char *const *names, uint32_t lowprec,
                               uint32_t plain, uint32_t records)
{
    sec hdr = {NULL, 0}, vars = {NULL, 0}, fmt = {NULL, 0}, blob = {NULL, 0};
    char line[128], err[512] = "";
    const char *h0 = "$timescale\n\t1ns\n$end\n$scope module top $end\n";
    put(&hdr, h0, strlen(h0));
    put32(&vars, (uint32_t)nreal);
    for (int i = 0; i < nreal; ++i) {
        const int low = (lowprec >> i) & 1;
        svcd_nvc_var v = {SVCD_NVC_F_ANALOG, SVCD_NVC_VT_REAL, 8, 64, 1, 0, SVCD_NVC_ASTATE_BYTES, 0};
        const int n = snprintf(line, sizeof line, "$var real 64 %c %s $end\n", '!' + i, names[i]);
        put(&hdr, line, (size_t)n);
        if ((plain >> i) & 1) {
            /* two doubles (as nvc's real_vector): the first is shown */
            v.fmt = SVCD_NVC_F_REAL;
            v.vsize = 16;
        }
        if (low) v.auxlen = 8;
        put(&vars, &v, sizeof v);
        put32(&vars, (uint32_t)i + 1);
        if (low) {
            put32(&vars, SVCD_NVC_AF_LOWPREC);
            put32(&vars, 0);
        }
    }
    const char *h1 = "$upscope $end\n$enddefinitions $end\n";
    put(&hdr, h1, strlen(h1));
    put32(&fmt, records);
    put32(&fmt, 0);
    section(&blob, SVCD_NVC_S_HEADER, &hdr);
    section(&blob, SVCD_NVC_S_VARS, &vars);
    section(&blob, SVCD_NVC_S_FORMAT, &fmt);
    svcd_writer *sw = svcd_writer_open(dir, NULL, err, sizeof err);
    if (!sw) {
        fprintf(stderr, "ams_gen: %s\n", err);
        exit(1);
    }
    if (svcd_writer_set_unit(sw, 1, -9) || svcd_writer_put_schema(sw, SVCD_NVC_DIALECT, blob.p, blob.len))
        die("the schema");
    free(hdr.p);
    free(vars.p);
    free(fmt.p);
    free(blob.p);
    return sw;
}

static svcd_writer *hand_open(int nreal, const char *const *names, uint32_t lowprec,
                              uint32_t records)
{
    return hand_open2(nreal, names, lowprec, 0, records);
}

static void hold(void)
{
    char go[4096];
    snprintf(go, sizeof go, "%s.go", dir);
    printf("held\n");
    fflush(stdout);
    while (access(go, F_OK) != 0) sleep_ms(10);
}

/* --hold-save: the forks are the savers, one per segment in order.  A
 * held saver whose writer is gone (killed by a test) ends too. */
static pid_t writer_pid;
static void fork_prepare(void)
{
    ++nforks;
    writer_pid = getpid();
}
static void fork_child(void)
{
    char go[4096];
    if (nforks != hold_save + 1) return;
    snprintf(go, sizeof go, "%s.save", dir);
    while (access(go, F_OK) != 0) {
        if (getppid() != writer_pid) _exit(1);
        sleep_ms(10);
    }
}

/* freal: r2 records with an F_ANALOG variable a and an F_REAL variable r
 * (raw doubles per record, as in r1: two of them, the first is the one
 * shown).  k = 0..3 at k @ -9: a level(0.5 k); r = 0.0, 0.0 again, 0.1 x 2,
 * 0.1 x 3, its second element k (a change that is not shown). */
static void hand_freal(void)
{
    static const char *const names[] = {"a", "r"};
    svcd_writer *sw = hand_open2(2, names, 0, 2, 2);
    struct {
        svcd_nvc_astate a;
        double r[2];
    } st;
    char *wp = svcd_writer_log_begin(sw), err[512] = "", kf[SVCD_NVC_KF_HEAD2 + 56];
    svcd_time now = T(0, -9);
    memset(&st, 0, sizeof st);
    if (sizeof st != 56 || svcd_writer_seg_time(sw, &now)) die("the segment's time");
    for (int k = 0; k < 4; ++k) {
        const uint32_t tag = 1;
        now = T((uint64_t)k, -9);
        st.r[0] = k == 1 ? 0.0 : 0.1 * k;
        st.r[1] = (double)k;
        wp = svcd_writer_grow(sw, wp, 64);
        wp = svcd_nvc_put_time2(wp, k ? 1 : 0, 0);
        wp = svcd_nvc_put_analog(wp, 0, 0.5 * k, 0.0, 0, &now, &st.a);
        memcpy(wp, &tag, 4);
        memcpy(wp + 4, st.r, 16);
        wp += 20;
    }
    wp = svcd_nvc_put_end2(wp, 0);
    memset(kf, 0, sizeof kf);
    memcpy(kf, &now.lo, 8);
    memcpy(kf + 16, &now.exp, 4);
    memcpy(kf + SVCD_NVC_KF_HEAD2, &st, 56);
    if (svcd_writer_seal(sw, wp, 0, 3, kf, sizeof kf) || svcd_writer_close(sw, err, sizeof err))
        die("the seal");
}

/* bad-open-base: a writer that commits bytes of an r2 log without having
 * set the segment's time base; prints "held" and waits for DIR.go with
 * the segment open, then ends without saving it */
static void hand_open_base(void)
{
    static const char *const names[] = {"ramp"};
    svcd_writer *sw = hand_open(1, names, 0, 2);
    char *wp = svcd_writer_log_begin(sw), err[512] = "";
    const svcd_time now = T(0, -9);
    svcd_nvc_astate st;
    wp = svcd_nvc_put_time2(wp, 0, 0);
    wp = svcd_nvc_put_analog(wp, 0, 1.0, 0.0, 0, &now, &st);
    svcd_writer_commit(sw, (size_t)(wp - svcd_writer_log_begin(sw)), 0);
    hold();
    svcd_writer_close(sw, err, sizeof err);
}

/* beyond: v level(1.0 + k) at 1, 2 x 10^10 and 3 x 10^10 @ 0, the end at
 * 4 x 10^10 @ 0, in a store of 1 ns: from the second step on the times are
 * past 2^64 ns, so the segment's t_last is the most a 64-bit time says
 * (svcd_time_to_units).  open: the log is committed in the open segment
 * and not sealed; prints "held", waits for DIR.go and ends without saving
 * it.  end_only: the steps at 1, 2 and 3 @ 0, only the end is beyond. */
static void hand_beyond(int open, int end_only)
{
    static const char *const names[] = {"v"};
    const uint64_t far[3] = {1, UINT64_C(20000000000), UINT64_C(30000000000)}, near[3] = {1, 2, 3};
    const uint64_t *at = end_only ? near : far;
    const svcd_time base = T(1, 0), reached = T(UINT64_C(40000000000), 0);
    svcd_writer *sw = hand_open(1, names, 0, 2);
    char *wp = svcd_writer_log_begin(sw), err[512] = "", kf[SVCD_NVC_KF_HEAD2 + sizeof(svcd_nvc_astate)];
    svcd_nvc_astate st;
    if (svcd_writer_seg_time(sw, &base)) die("the segment's time");
    wp = svcd_writer_grow(sw, wp, 256);
    for (int k = 0; k < 3; ++k) {
        const svcd_time now = T(at[k], 0);
        wp = svcd_nvc_put_time2(wp, k ? at[k] - at[k - 1] : 0, 0);
        wp = svcd_nvc_put_analog(wp, 0, 1.0 + k, 0.0, 0, &now, &st);
    }
    wp = svcd_nvc_put_end2(wp, reached.lo - at[2]);
    const uint64_t t_last = svcd_time_to_units(&reached, 1, -9, NULL);
    if (open) {
        svcd_writer_commit(sw, (size_t)(wp - svcd_writer_log_begin(sw)), t_last);
        hold();
        svcd_writer_close(sw, err, sizeof err);
        return;
    }
    memset(kf, 0, sizeof kf);
    memcpy(kf, &reached.lo, 8);
    memcpy(kf + 16, &reached.exp, 4);
    memcpy(kf + SVCD_NVC_KF_HEAD2, &st, sizeof st);
    if (svcd_writer_seal(sw, wp, svcd_time_to_units(&base, 1, -9, NULL), t_last, kf, sizeof kf)
        || svcd_writer_close(sw, err, sizeof err))
        die("the seal");
}

/* What is wrong with a hand-written store */
enum {
    H_RECORDS,     /* the schema declares records 3 */
    H_WIDE,        /* a record of a low-precision variable in the 64-bit form */
    H_ANALOG_R1,   /* an analog variable in a schema that declares records 1 */
    H_PAST_LATE,   /* a PAST record whose time is after now */
    H_PAST_UNIT,   /* a PAST record whose time has a unit no segment has */
    H_KF_TIME,     /* a keyframe time before the log's last time */
    H_KF_STATE,    /* a keyframe state the log does not reach */
    H_KF_EVENT,    /* a keyframe whose event began at another time than the log's */
    H_BASE,        /* a second segment whose base is before the first one's end */
    H_FORM,        /* a form byte with an unknown bit */
    H_ZERO_SLOPE,  /* a stored slope of +0.0 */
    H_R1_TIME,     /* an r1 TIME record in an r2 log */
    H_SPAN,        /* a time 2^64 ticks after the base */
    H_VARINT,      /* a uvarint of 11 bytes */
    H_DELTA        /* a delta cycle number of 6 bytes */
};

/* Steps k = 0..3 at k @ -9, every variable level(0.5 k), then the end;
 * one thing is wrong, in the step k = 2 or in the keyframe */
static void hand_write(svcd_writer *sw, int nreal, uint32_t lowprec, int what)
{
    svcd_nvc_astate *st = (svcd_nvc_astate *)calloc((size_t)nreal, sizeof *st);
    char *wp = svcd_writer_log_begin(sw), err[512] = "";
    svcd_time now = T(0, -9);
    if (!st || svcd_writer_seg_time(sw, &now)) die("the segment's time");
    for (int k = 0; k < 4; ++k) {
        now = T((uint64_t)k, -9);
        wp = svcd_writer_grow(sw, wp, 128 + 41 * (size_t)nreal);
        if (what == H_R1_TIME && k == 2) {
            const uint32_t tag = SVCD_NVC_M_TIME, d = 0;
            const uint64_t t = 2;
            memcpy(wp, &tag, 4);
            memcpy(wp + 4, &t, 8);
            memcpy(wp + 12, &d, 4);
            wp += 16;
        } else if (what == H_SPAN && k == 2) {
            wp = svcd_nvc_put_time2(wp, UINT64_MAX, 0);
        } else if (what == H_VARINT && k == 2) {
            const uint32_t tag = SVCD_NVC_M_TIME2;
            memcpy(wp, &tag, 4);
            memset(wp + 4, 0x81, 10); /* ten bytes that each say "more" */
            wp[14] = 0;
            wp[15] = 0;
            wp += 16;
        } else if (what == H_DELTA && k == 2) {
            const uint32_t tag = SVCD_NVC_M_TIME2;
            memcpy(wp, &tag, 4);
            wp[4] = 1;                 /* dt */
            memset(wp + 5, 0x80, 5);   /* a zero in six bytes: one more than a delta has */
            wp[10] = 0;
            wp += 11;
        } else
            wp = svcd_nvc_put_time2(wp, k ? 1 : 0, 0);
        for (int i = 0; i < nreal; ++i) {
            const uint32_t af = ((lowprec >> i) & 1) ? SVCD_NVC_AF_LOWPREC : 0;
            const uint32_t tag = (uint32_t)i;
            if (what == H_WIDE && i == 3 && k == 2) {
                const double l = 0.1 * k;
                memcpy(wp, &tag, 4);
                wp[4] = 0; /* form: a 64-bit level */
                memcpy(wp + 5, &l, 8);
                wp += 13;
                memset(&st[i], 0, sizeof st[i]);
                memcpy(&st[i].level, &l, 8);
            } else if ((what == H_PAST_LATE || what == H_PAST_UNIT) && i == 0 && k == 2) {
                /* slope(1.0, 2.0) said to have begun at 5 ns (now is 2 ns),
                 * or at 1000 ps (no segment has ps) */
                const svcd_time then = what == H_PAST_LATE ? T(5, -9) : T(1000, -12);
                wp = svcd_nvc_put_analog(wp, tag, 1.0, 2.0, af, &then, &st[i]);
                wp = svcd_nvc_put_analog_past(wp, tag, &st[i], af);
            } else if (what == H_FORM && i == 0 && k == 2) {
                const float l = 1.0f;
                memcpy(wp, &tag, 4);
                wp[4] = 0x12; /* a 32-bit level, and bit 4 */
                memcpy(wp + 5, &l, 4);
                wp += 9;
            } else if (what == H_ZERO_SLOPE && i == 0 && k == 2) {
                const float l = 1.0f, sl = 0.0f;
                memcpy(wp, &tag, 4);
                wp[4] = 0x07;
                memcpy(wp + 5, &l, 4);
                memcpy(wp + 9, &sl, 4);
                wp += 13;
            } else if (what == H_KF_EVENT && i == 0 && k == 3) {
                wp = svcd_nvc_put_analog(wp, tag, 1.5, 2.0, af, &now, &st[i]);
            } else
                wp = svcd_nvc_put_analog(wp, tag, 0.5 * k, 0.0, af, &now, &st[i]);
        }
    }
    wp = svcd_writer_grow(sw, wp, 14);
    wp = svcd_nvc_put_end2(wp, 0);
    {
        const size_t kflen = SVCD_NVC_KF_HEAD2 + sizeof *st * (size_t)nreal;
        char *kf = (char *)calloc(1, kflen);
        svcd_time reached = now;
        if (!kf) die("calloc");
        if (what == H_KF_TIME) reached = T(2, -9);
        if (what == H_KF_STATE) st[0].level ^= 1;
        if (what == H_KF_EVENT) st[0].t_lo ^= 1; /* 2 ns, not 3 */
        memcpy(kf, &reached.lo, 8);
        memcpy(kf + 8, &reached.hi, 8);
        memcpy(kf + 16, &reached.exp, 4);
        memcpy(kf + SVCD_NVC_KF_HEAD2, st, sizeof *st * (size_t)nreal);
        if (svcd_writer_seal(sw, wp, 0, reached.lo, kf, kflen)) die("the seal");
        if (what == H_BASE) {
            /* a second segment: the end again, at 1 ns */
            const svcd_time base = T(1, -9);
            wp = svcd_writer_log_begin(sw);
            if (svcd_writer_seg_time(sw, &base)) die("the segment's time");
            wp = svcd_nvc_put_end2(wp, 2);
            if (svcd_writer_seal(sw, wp, 1, 3, kf, kflen)) die("the seal");
        }
        free(kf);
    }
    free(st);
    if (svcd_writer_close(sw, err, sizeof err)) {
        fprintf(stderr, "ams_gen: %s\n", err);
        exit(1);
    }
}

int main(int argc, char **argv)
{
    int seal_steps = -1, unit_exp = 1;
    if (argc < 3) {
        fprintf(stderr, "usage: ams_gen DIR CASE [--seal-steps K] [--no-select] [--no-seal] [--flat] "
                        "[--unit-exp E] [--live MS] [--hold-at K] [--hold-save N]\n"
                        "cases: ramp tri widths integ burst far select, and bad-records bad-lowprec ...\n");
        return 2;
    }
    dir = argv[1];
    const char *name = argv[2];
    for (int i = 3; i < argc; ++i) {
        if (!strcmp(argv[i], "--seal-steps") && i + 1 < argc) seal_steps = atoi(argv[++i]);
        else if (!strcmp(argv[i], "--unit-exp") && i + 1 < argc) unit_exp = atoi(argv[++i]);
        else if (!strcmp(argv[i], "--live") && i + 1 < argc) live_ms = atoi(argv[++i]);
        else if (!strcmp(argv[i], "--hold-at") && i + 1 < argc) hold_at = atoi(argv[++i]);
        else if (!strcmp(argv[i], "--hold-save") && i + 1 < argc) hold_save = atoi(argv[++i]);
        else if (!strcmp(argv[i], "--no-select")) no_select = 1;
        else if (!strcmp(argv[i], "--no-seal")) no_seal = 1;
        else if (!strcmp(argv[i], "--flat")) flat = 1;
        else return 2;
    }
    if (hold_save >= 0 && pthread_atfork(fork_prepare, NULL, fork_child)) die("pthread_atfork");

    if (!strcmp(name, "freal")) {
        hand_freal();
        return 0;
    }
    if (!strcmp(name, "bad-open-base")) {
        hand_open_base();
        return 0;
    }
    if (!strcmp(name, "beyond") || !strcmp(name, "beyond-open") || !strcmp(name, "beyond-end-open")) {
        hand_beyond(name[6] != 0, !strcmp(name, "beyond-end-open"));
        return 0;
    }
    {
        /* The stores that are wrong: the variables of ramp, or of widths */
        static const char *const one[] = {"ramp"};
        static const char *const six[] = {"f32", "f64", "mix", "lp", "special", "lps"};
        static const struct {
            const char *name;
            int what;
        } bad[] = {{"bad-records", H_RECORDS},       {"bad-lowprec", H_WIDE},
                   {"bad-analog-r1", H_ANALOG_R1},   {"bad-past-late", H_PAST_LATE},
                   {"bad-past-unit", H_PAST_UNIT},   {"bad-kf-time", H_KF_TIME},
                   {"bad-kf-state", H_KF_STATE},     {"bad-base", H_BASE},
                   {"bad-kf-event", H_KF_EVENT},
                   {"bad-form", H_FORM},             {"bad-zero-slope", H_ZERO_SLOPE},
                   {"bad-r1-time", H_R1_TIME},       {"bad-span", H_SPAN},
                   {"bad-varint", H_VARINT},         {"bad-delta", H_DELTA}};
        for (size_t i = 0; i < sizeof bad / sizeof bad[0]; ++i) {
            if (strcmp(name, bad[i].name)) continue;
            const int what = bad[i].what;
            const uint32_t records = what == H_RECORDS ? 3 : what == H_ANALOG_R1 ? 1 : 2;
            if (what == H_WIDE)
                hand_write(hand_open(6, six, 1u << 3 | 1u << 5, records), 6, 1u << 3 | 1u << 5, what);
            else
                hand_write(hand_open(1, one, 0, records), 1, 0, what);
            return 0;
        }
    }

    static const struct {
        const char *name;
        int unit_exp, seal_steps;
    } cases[] = {{"ramp", -15, 0},  {"tri", -12, 8},  {"widths", -9, 0}, {"integ", -15, 1000},
                 {"burst", -9, 500}, {"far", -9, 0},  {"select", -9, 4}, {"late", -9, 0},
                 {"span", -9, 0},    {"errors", -9, 0}, {"revisit", -9, 0}, {"limit", -15, 0}};
    int c = -1;
    for (int i = 0; i < (int)(sizeof cases / sizeof cases[0]); ++i)
        if (!strcmp(name, cases[i].name)) c = i;
    if (c < 0) {
        fprintf(stderr, "ams_gen: no case '%s'\n", name);
        return 2;
    }
    svcd_nvcw_opts o;
    memset(&o, 0, sizeof o);
    o.unit_exp = unit_exp <= 0 ? unit_exp : cases[c].unit_exp;
    o.seal_steps = (uint32_t)(seal_steps >= 0 ? seal_steps : cases[c].seal_steps);
    o.info = "libsvcd tests/ams_gen";
    char err[512] = "";
    if (!(w = svcd_nvcw_open(dir, &o, err, sizeof err))) {
        fprintf(stderr, "ams_gen: %s\n", err);
        return 1;
    }
    if (svcd_nvcw_scope(w, "module", "top")) die("svcd_nvcw_scope");
    svcd_time t_end;
    int ended = 0;
    switch (c) {
    case 0: gen_ramp(); break;
    case 1:
        t_end = gen_tri();
        ended = 1;
        break;
    case 2: gen_widths(); break;
    case 3: gen_integ(); break;
    case 4: gen_burst(); break;
    case 5: gen_far(); break;
    case 6: gen_select(); break;
    case 7:
        t_end = gen_late();
        ended = 1;
        break;
    case 8: gen_span(); break;
    case 9:
        t_end = gen_errors();
        ended = 1;
        break;
    case 10: gen_revisit(); break;
    default:
        t_end = gen_limit();
        ended = 1;
        break;
    }
    if (!ended) t_end = t_last;
    if (c == 9) {
        /* an end before the time reached: refused, and the steps ended
         * are in the store all the same */
        const svcd_time before = T(19, -9);
        expect(svcd_nvcw_close(w, &before, err, sizeof err), -1, "an end before the time reached");
        printf("errors: %d passed, %d failed (%s)\n", e_pass, e_fail, err);
        return e_fail ? 1 : 0;
    }
    if (c == 11) {
        /* an end the store unit cannot say: refused in the same way */
        expect(svcd_nvcw_close(w, &t_end, err, sizeof err), -1, "an end beyond 64 bits of the store unit");
        printf("limit: %d passed, %d failed (%s)\n", e_pass, e_fail, err);
        return e_fail ? 1 : 0;
    }
    if (svcd_nvcw_close(w, &t_end, err, sizeof err)) {
        fprintf(stderr, "ams_gen: %s\n", err);
        return 1;
    }
    if (live_ms >= 0) {
        svcd_store *s = svcd_store_open(dir, err, sizeof err);
        printf("steps=%d seals=%zu\n", nsteps, s ? svcd_store_nsegs(s) : (size_t)0);
        if (s) svcd_store_close(s);
    }
    return 0;
}
