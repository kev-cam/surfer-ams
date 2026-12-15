/* SPDX-License-Identifier: GPL-3.0-or-later
 * SPDX-FileCopyrightText: 2026 D. Kevin Cameron
 *
 * The stores of tests/run-diff.sh: one small run and variants of it, each
 * with a known difference.
 *
 *   diff_gen DIR VARIANT [--seal-steps K] [--top NAME]
 *
 * Unit 1 ps, scope "module top" (or NAME).  k = 0..99 at 10k ns: clk (1 bit) = k & 1,
 * cnt (8 bits) = k / 2, v (real, V) slope(L_k, +1e8 for even k, -1e8 for
 * odd) with L_0 = 0 and L_k = eval(event k-1, t_k) (a triangle, 0..1 V),
 * w (real) level(0.01 k).  Ends at 1000 ns.  Variants:
 *
 *   base     as above
 *   edge     clk's change of k = 50 at 502 ns instead of 500 ns
 *   jump     v's level at k = 70 is 0.001 higher (then the triangle goes on
 *            from there)
 *   drift    v's slope at k = 30 is 1.01e8 (v parts from base along the line)
 *   drift2   drift, and cnt = 99 at an extra step at 307 ns (and back at 310)
 *   short    ends at 900 ns (k = 0..89)
 *   extra    another real, x, level 1.0 at 0
 *   kind     w is 8 bits (w = k) instead of a real
 *   off      w deselected at 600 ns: not recorded from 610 ns, on again at 650 ns
 *   spike    w is 0.5 at k = 40 (400 ns), back to 0.41 at 410 ns: 10 ns
 *   spikejump spike, and jump
 *
 * --spectrum adds a spectrum of 4 lines, scope "spec" with sp[k].re and
 * sp[k].im, levels at 0: line 0 1.0 (the peak), 1 0.1, 2 1e-3, 3 1e-6
 * (-120 dBc); variants:
 *   noise    line 3 is 3e-6 (still -110 dBc) from 500 ns
 *   tone     line 2 is 2e-3 from 500 ns
 */
#include "svcd.h"
#include "svcd_nvc.h"
#include "svcd_nvcw.h"

#include <stdio.h>
#include <stdlib.h>
#include <string.h>

static svcd_nvcw *w;

static void die(const char *what)
{
    fprintf(stderr, "diff_gen: %s failed\n", what);
    exit(1);
}

static svcd_time ns(uint64_t n)
{
    svcd_time t;
    svcd_time_set(&t, n, 0, -9);
    return t;
}

int main(int argc, char **argv)
{
    char err[512] = "";
    svcd_nvcw_opts o;
    memset(&o, 0, sizeof o);
    o.unit_exp = -12;
    if (argc < 3) {
        fprintf(stderr, "usage: diff_gen DIR VARIANT [--seal-steps K]\n");
        return 2;
    }
    const char *dir = argv[1], *var = argv[2], *top = "top";
    int spectrum = 0;
    for (int i = 3; i < argc; ++i)
        if (!strcmp(argv[i], "--seal-steps") && i + 1 < argc) o.seal_steps = (uint32_t)atoi(argv[++i]);
        else if (!strcmp(argv[i], "--spectrum")) spectrum = 1;
        else if (!strcmp(argv[i], "--top") && i + 1 < argc) top = argv[++i];
        else return 2;
    const int edge = !strcmp(var, "edge"), jump = !strcmp(var, "jump"),
              drift2 = !strcmp(var, "drift2"), drift = drift2 || !strcmp(var, "drift"),
              shrt = !strcmp(var, "short"), extra = !strcmp(var, "extra"),
              kind = !strcmp(var, "kind"), off = !strcmp(var, "off"),
              spikejump = !strcmp(var, "spikejump"), spike = spikejump || !strcmp(var, "spike"),
              noise = !strcmp(var, "noise"), tone = !strcmp(var, "tone");
    const int jump2 = jump || spikejump;
    if (!edge && !jump2 && !drift && !shrt && !extra && !kind && !off && !spike && !noise && !tone
        && strcmp(var, "base")) {
        fprintf(stderr, "diff_gen: no variant '%s'\n", var);
        return 2;
    }
    if (!(w = svcd_nvcw_open(dir, &o, err, sizeof err))) {
        fprintf(stderr, "diff_gen: %s\n", err);
        return 1;
    }
    if (svcd_nvcw_scope(w, "module", top)) die("scope");
    const int clk = svcd_nvcw_bits(w, "clk", 1), cnt = svcd_nvcw_bits(w, "cnt", 8);
    const int v = svcd_nvcw_real(w, "v", 0, "V");
    const int wv = kind ? svcd_nvcw_bits(w, "w", 8) : svcd_nvcw_real(w, "w", 0, NULL);
    const int x = extra ? svcd_nvcw_real(w, "x", 0, NULL) : -1;
    if (clk < 0 || cnt < 0 || v < 0 || wv < 0 || (extra && x < 0)) die("declarations");
    int sp[4][2];
    static const double sp_lev[4] = {1.0, 0.1, 1e-3, 1e-6};
    if (spectrum) {
        if (svcd_nvcw_scope(w, "module", "spec")) die("spectrum scope");
        for (int k = 0; k < 4; ++k)
            for (int part = 0; part < 2; ++part) {
                char nm[32];
                snprintf(nm, sizeof nm, "sp[%d].%s", k, part ? "im" : "re");
                if ((sp[k][part] = svcd_nvcw_real(w, nm, 0, NULL)) < 0) die("spectrum line");
            }
        if (svcd_nvcw_upscope(w)) die("spectrum upscope");
    }
    if (svcd_nvcw_begin(w)) die("begin");
    const int last = shrt ? 89 : 99;
    double lev = 0, slo = 0;
    {
        svcd_time t_prev = ns(0);
        for (int k = 0; k <= last; ++k) {
            svcd_time t = ns(10 * (uint64_t)k);
            if (k > 0) lev = svcd_analog_eval(lev, slo, 1, &t, &t_prev);
            if (jump2 && k == 70) lev += 0.001;
            slo = (k & 1) ? -1e8 : 1e8;
            if (drift && k == 30) slo = 1.01e8;
            if (drift2 && k == 31) {
                /* the extra step at 307 ns */
                svcd_time te = ns(307);
                if (svcd_nvcw_time(w, &te) || svcd_nvcw_bits_value(w, cnt, 99)
                    || svcd_nvcw_end_step(w))
                    die("the extra step");
            }
            if (svcd_nvcw_time(w, &t)) die("time");
            if (!(edge && k == 50) && svcd_nvcw_bits_value(w, clk, (uint64_t)(k & 1))) die("clk");
            if ((k % 2 == 0 || (drift2 && k == 31)) && svcd_nvcw_bits_value(w, cnt, (uint64_t)(k / 2)))
                die("cnt");
            if (svcd_nvcw_slope(w, v, lev, slo)) die("v");
            if (kind) {
                if (svcd_nvcw_bits_value(w, wv, (uint64_t)k)) die("w");
            } else if (off && k == 60) {
                /* deselected: not recorded from the next step (610 ns) */
                if (svcd_nvcw_level(w, wv, 0.01 * k) || svcd_nvcw_select(w, wv, 0)) die("w off");
            } else if (off && k > 60 && k < 65) {
                /* not recorded */
            } else if (off && k == 65) {
                if (svcd_nvcw_select(w, wv, 1) || svcd_nvcw_level(w, wv, 0.01 * k)) die("w on");
            } else if (svcd_nvcw_level(w, wv, spike && k == 40 ? 0.5 : 0.01 * k)) die("w");
            if (spectrum && (k == 0 || (k == 50 && (noise || tone))))
                for (int l = 0; l < 4; ++l) {
                    double re = sp_lev[l];
                    if (k == 50 && noise && l == 3) re = 3e-6;
                    else if (k == 50 && tone && l == 2) re = 2e-3;
                    else if (k == 50) continue;
                    if (svcd_nvcw_level(w, sp[l][0], re) || svcd_nvcw_level(w, sp[l][1], 0)) die("spectrum");
                }
            if (extra && k == 0 && svcd_nvcw_level(w, x, 1.0)) die("x");
            if (svcd_nvcw_end_step(w)) die("end_step");
            if (edge && k == 50) {
                svcd_time te = ns(502);
                if (svcd_nvcw_time(w, &te) || svcd_nvcw_bits_value(w, clk, 0)
                    || svcd_nvcw_end_step(w))
                    die("the moved edge");
            }
            t_prev = t;
        }
    }
    svcd_time end = ns(shrt ? 900 : 1000);
    if (svcd_nvcw_close(w, &end, err, sizeof err)) {
        fprintf(stderr, "diff_gen: %s\n", err);
        return 1;
    }
    return 0;
}
