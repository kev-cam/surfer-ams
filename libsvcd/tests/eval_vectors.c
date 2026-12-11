/* SPDX-License-Identifier: GPL-3.0-or-later
 * SPDX-FileCopyrightText: 2026 D. Kevin Cameron
 *
 * Exact time and the evaluation rule of a real signal's event, against
 * vectors kept by hand and against a second implementation.
 *
 *   eval_vectors FILE...
 *
 * Every line of every FILE is one check ('#' starts a comment line):
 *
 *   level_bits slope_bits has_slope n exp value_bits
 *       svcd_analog_eval() of the event at a time n x 10^exp s after it
 *       gives value_bits (hex without 0x; n, exp, has_slope decimal).  The
 *       same instant is then put four more ways (canonical, from an event
 *       time that is not zero, in zs ticks, with a level's unused event
 *       time): the bits must not change.
 *   canon COUNT EXP = COUNT EXP
 *   cmp COUNT EXP COUNT EXP = -1|0|1
 *   units COUNT EXP MUL UNIT_EXP = VALUE exact|floor
 *   parse TEXT = COUNT EXP          (or "= error")
 *   format COUNT EXP = TEXT
 *
 * After the files: what the vectors do not reach (ranges, errors,
 * saturation), a few thousand random times and events compared with
 * this file's own arithmetic on the compiler's 128-bit integers, and the
 * header-only record encoders of svcd_nvc.h: svcd_fits32 and what is
 * stored narrow, every form of an analog record written, read back and
 * restated, the varints.
 *
 * The last line is "eval_vectors: N passed, M failed"; exit 1 if M > 0.
 * Build with -ffp-contract=off, as the library.
 */
#include "svcd.h"
#include "svcd_nvc.h"

#include <inttypes.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>

typedef unsigned __int128 u128;

static int npass, nfail;
static const char *cur_file = "(built in)";
static int cur_line;

static void check(int ok, const char *fmt, ...)
#ifdef __GNUC__
    __attribute__((format(printf, 2, 3)))
#endif
    ;
#include <stdarg.h>
static void check(int ok, const char *fmt, ...)
{
    if (ok) {
        ++npass;
        return;
    }
    ++nfail;
    va_list ap;
    va_start(ap, fmt);
    printf("FAIL: %s:%d: ", cur_file, cur_line);
    vprintf(fmt, ap);
    printf("\n");
    va_end(ap);
}

/* This file's own arithmetic -------------------------------------- */

static int dec(const char *s, u128 *out)
{
    u128 v = 0;
    if (!*s) return -1;
    for (; *s; ++s) {
        if (*s < '0' || *s > '9') return -1;
        if (v > ((u128)-1 - (unsigned)(*s - '0')) / 10) return -1;
        v = v * 10 + (unsigned)(*s - '0');
    }
    *out = v;
    return 0;
}

static const char *str(u128 v)
{
    static char bufs[8][48];
    static int k;
    char *b = bufs[k++ & 7], *p = b + 47;
    *p = 0;
    do {
        *--p = (char)('0' + (int)(v % 10));
        v /= 10;
    } while (v);
    return p;
}

static void tset(svcd_time *t, u128 c, int exp) { svcd_time_set(t, (uint64_t)c, (uint64_t)(c >> 64), exp); }
static u128 tcount(const svcd_time *t) { return ((u128)t->hi << 64) | t->lo; }

static u128 pow10u(int k)
{
    u128 r = 1;
    while (k-- > 0) r *= 10;
    return r;
}

static uint64_t bits(double d)
{
    uint64_t b;
    memcpy(&b, &d, 8);
    return b;
}

static double from_bits(uint64_t b)
{
    double d;
    memcpy(&d, &b, 8);
    return d;
}

/* count x 10^(exp + 21) < 2^127 */
static int in_range(u128 c, int exp)
{
    if (exp < -21 || exp > 0) return 0;
    u128 lim = ((u128)1 << 127) / pow10u(exp + 21); /* floor; 2^127 is no multiple of 10 */
    return c <= lim;
}

/* The rule of the spec's section 4, written again: (n, k) by integers,
 * double(n) by the compiler's own conversion of a 128-bit integer */
static double ref_eval(double level, double slope, int has_slope, u128 ct, int et, u128 ce, int ee)
{
    if (!has_slope) return level;
    int e = et < ee ? et : ee;
    ct *= pow10u(et - e);
    ce *= pow10u(ee - e);
    if (ct <= ce) return level;
    u128 n = ct - ce;
    while (e < 0 && n % 10 == 0) {
        n /= 10;
        ++e;
    }
    volatile double p10 = 1.0;
    for (int i = 0; i < -e; ++i) p10 = p10 * 10.0; /* exact up to 10^22 */
    volatile double x = (double)n;
    volatile double dt = x / p10;
    volatile double prod = slope * dt;
    volatile double sum = level + prod;
    return sum;
}

/* Vector lines ----------------------------------------------------- */

static void eval_line(char **w, int nw)
{
    u128 n;
    if (nw != 6 || dec(w[3], &n)) {
        check(0, "bad vector line");
        return;
    }
    const double level = from_bits(strtoull(w[0], NULL, 16)), slope = from_bits(strtoull(w[1], NULL, 16));
    const int has_slope = atoi(w[2]), exp = atoi(w[4]);
    const uint64_t want = strtoull(w[5], NULL, 16);
    svcd_time t, te;
    char why[256] = "";
    int ok = 1;

    /* 1. as the line has it: the event at 0, the time n ticks later */
    tset(&te, 0, exp);
    tset(&t, n, exp);
    uint64_t got = bits(svcd_analog_eval(level, slope, has_slope, &t, &te));
    const double dt0 = svcd_dt_seconds(&t, &te);
    if (got != want) {
        ok = 0;
        snprintf(why, sizeof why, "got %016" PRIx64 ", want %016" PRIx64, got, want);
    }
    if (ok && bits(ref_eval(level, slope, has_slope, n, exp, 0, exp)) != want) {
        ok = 0;
        snprintf(why, sizeof why, "this file's own rule disagrees with the vector");
    }
    /* 2. canonical times */
    if (ok) {
        svcd_time a = t, b = te;
        svcd_time_canon(&a);
        svcd_time_canon(&b);
        got = bits(svcd_analog_eval(level, slope, has_slope, &a, &b));
        if (got != want || bits(svcd_dt_seconds(&a, &b)) != bits(dt0)) {
            ok = 0;
            snprintf(why, sizeof why, "canonical times: got %016" PRIx64, got);
        }
    }
    /* 3. the event at 1000003 s (in seconds), the time in the line's unit;
     * 4. both in zs.  Skipped where that leaves the range. */
    const u128 base_s = 1000003;
    const u128 ct = base_s * pow10u(-exp) + n;
    if (ok && in_range(ct, exp)) {
        tset(&te, base_s, 0);
        tset(&t, ct, exp);
        got = bits(svcd_analog_eval(level, slope, has_slope, &t, &te));
        if (got != want || bits(svcd_dt_seconds(&t, &te)) != bits(dt0)) {
            ok = 0;
            snprintf(why, sizeof why, "event at 1000003 s: got %016" PRIx64, got);
        }
        tset(&te, base_s * pow10u(21), -21);
        tset(&t, ct * pow10u(exp + 21), -21);
        got = bits(svcd_analog_eval(level, slope, has_slope, &t, &te));
        if (ok && (got != want || bits(svcd_dt_seconds(&t, &te)) != bits(dt0))) {
            ok = 0;
            snprintf(why, sizeof why, "both in zs: got %016" PRIx64, got);
        }
        /* before the event: the level, and no time passed */
        got = bits(svcd_analog_eval(level, slope, has_slope, &te, &t));
        if (ok && n && (got != bits(level) || svcd_dt_seconds(&te, &t) != 0.0)) {
            ok = 0;
            snprintf(why, sizeof why, "t before t_event: got %016" PRIx64 ", want the level", got);
        }
    }
    /* 5. dt is 0 exactly when no time has passed */
    if (ok && (n == 0) != (dt0 == 0.0)) {
        ok = 0;
        snprintf(why, sizeof why, "svcd_dt_seconds gives %g for n = %s", dt0, str(n));
    }
    check(ok, "eval %s %s %s %s %s: %s", w[0], w[1], w[2], w[3], w[4], why);
}

/* A "COUNT EXP" pair at w[i] */
static int tm_arg(char **w, int nw, int i, svcd_time *t)
{
    u128 c;
    if (i + 1 >= nw || dec(w[i], &c)) return -1;
    tset(t, c, atoi(w[i + 1]));
    return 0;
}

static int tm_is(const svcd_time *t, const svcd_time *want)
{
    return t->lo == want->lo && t->hi == want->hi && t->exp == want->exp && t->zero == 0;
}

static void time_line(char *line, char **w, int nw, const char *raw)
{
    svcd_time a, b, want;
    (void)line;
    if (!strcmp(w[0], "canon") && nw == 6 && !tm_arg(w, nw, 1, &a) && !tm_arg(w, nw, 4, &want)) {
        svcd_time_canon(&a);
        check(tm_is(&a, &want), "%s: got %s %d", raw, str(tcount(&a)), a.exp);
    } else if (!strcmp(w[0], "cmp") && nw == 7 && !tm_arg(w, nw, 1, &a) && !tm_arg(w, nw, 3, &b)) {
        const int r = svcd_time_cmp(&a, &b), back = svcd_time_cmp(&b, &a);
        check(r == atoi(w[6]) && back == -r, "%s: got %d (and %d the other way round)", raw, r, back);
    } else if (!strcmp(w[0], "units") && nw == 8 && !tm_arg(w, nw, 1, &a)) {
        int exact = -1;
        u128 v;
        if (dec(w[6], &v)) {
            check(0, "%s: bad line", raw);
            return;
        }
        const uint64_t got = svcd_time_to_units(&a, (uint32_t)strtoul(w[3], NULL, 10), atoi(w[4]), &exact);
        const int want_exact = !strcmp(w[7], "exact");
        check(got == (uint64_t)v && exact == want_exact
                  && svcd_time_to_units(&a, (uint32_t)strtoul(w[3], NULL, 10), atoi(w[4]), NULL) == got,
              "%s: got %" PRIu64 " %s", raw, got, exact ? "exact" : "floor");
    } else if (!strcmp(w[0], "parse")) {
        /* the text is everything between "parse " and " = " */
        const char *eq = strstr(raw, " = ");
        char text[128];
        if (!eq || (size_t)(eq - raw) < 6 || (size_t)(eq - raw - 6) >= sizeof text) {
            check(0, "%s: bad line", raw);
            return;
        }
        memcpy(text, raw + 6, (size_t)(eq - raw - 6));
        text[eq - raw - 6] = 0;
        const int r = svcd_time_parse_exact(text, &a);
        if (!strcmp(eq + 3, "error")) {
            check(r == -1, "%s: was taken as %s %d", raw, str(tcount(&a)), a.exp);
        } else {
            char cs[64];
            int e;
            u128 c;
            if (sscanf(eq + 3, "%63s %d", cs, &e) != 2 || dec(cs, &c)) {
                check(0, "%s: bad line", raw);
                return;
            }
            tset(&want, c, e);
            check(r == 0 && tm_is(&a, &want), "%s: got %s %d (rc %d)", raw, r ? "-" : str(tcount(&a)),
                  r ? 0 : a.exp, r);
        }
    } else if (!strcmp(w[0], "format") && nw == 5 && !tm_arg(w, nw, 1, &a)) {
        char buf[80];
        svcd_time_format_exact(&a, buf, sizeof buf);
        /* ... and it reads back as the same instant */
        svcd_time c = a;
        svcd_time_canon(&c);
        const int r = svcd_time_parse_exact(buf, &b);
        check(!strcmp(buf, w[4]) && r == 0 && tm_is(&b, &c), "%s: got %s", raw, buf);
    } else {
        check(0, "%s: bad line", raw);
    }
}

static int run_file(const char *path)
{
    FILE *f = fopen(path, "r");
    if (!f) {
        fprintf(stderr, "eval_vectors: cannot open %s\n", path);
        return -1;
    }
    char line[512], raw[512];
    cur_file = path;
    cur_line = 0;
    while (fgets(line, sizeof line, f)) {
        ++cur_line;
        line[strcspn(line, "\n")] = 0;
        if (!line[0] || line[0] == '#') continue;
        memcpy(raw, line, sizeof raw);
        char *w[10];
        int nw = 0;
        for (char *p = strtok(line, " "); p && nw < 10; p = strtok(NULL, " ")) w[nw++] = p;
        if (!nw) continue;
        if (w[0][0] >= 'a' && w[0][0] <= 'z' && strlen(w[0]) != 16) time_line(line, w, nw, raw);
        else eval_line(w, nw);
    }
    fclose(f);
    cur_file = "(built in)";
    cur_line = 0;
    return 0;
}

/* What the vectors do not reach ------------------------------------ */

static uint64_t rng_state = UINT64_C(0x9e3779b97f4a7c15);
static uint64_t rnd(void)
{
    /* splitmix64: the same numbers on every machine */
    uint64_t z = (rng_state += UINT64_C(0x9e3779b97f4a7c15));
    z = (z ^ (z >> 30)) * UINT64_C(0xbf58476d1ce4e5b9);
    z = (z ^ (z >> 27)) * UINT64_C(0x94d049bb133111eb);
    return z ^ (z >> 31);
}

/* A count of a random number of bits, within the range for exp */
static u128 rnd_count(int exp)
{
    const u128 lim = ((u128)1 << 127) / pow10u(exp + 21);
    u128 c = ((u128)rnd() << 64) | rnd();
    c >>= rnd() % 128;
    return c % (lim + 1);
}

static void api_checks(void)
{
    svcd_time a, b, c;
    const u128 max_zs = ((u128)1 << 127) - 1;

    /* set keeps what it is given; canon is the same instant */
    svcd_time_set(&a, 1000, 7, -9);
    check(a.lo == 1000 && a.hi == 7 && a.exp == -9 && a.zero == 0, "set changes its arguments");
    check(sizeof(svcd_time) == 24, "svcd_time is %zu bytes", sizeof(svcd_time));
    tset(&a, 0, -21);
    svcd_time_canon(&a);
    check(a.exp == 0 && !a.lo && !a.hi, "canon of zero");
    tset(&a, 120, 0);
    svcd_time_canon(&a);
    check(a.lo == 120 && a.exp == 0, "canon stops at exp 0 (120 s stays 120 x 10^0)");

    /* add */
    tset(&a, UINT64_MAX, -21);
    check(svcd_time_add(&a, 2) == 0 && a.hi == 1 && a.lo == 1, "add carries into the high limb");
    tset(&a, max_zs, -21);
    b = a;
    check(svcd_time_add(&a, 1) == -1 && tm_is(&a, &b), "add past the range is refused, t unchanged");
    tset(&a, max_zs - 5, -21);
    check(svcd_time_add(&a, 5) == 0 && tcount(&a) == max_zs, "add up to the end of the range");
    tset(&a, 170141183460469231ull, 0);
    check(svcd_time_add(&a, 1) == -1, "add past the range in seconds");
    tset(&a, 5, 0);
    check(svcd_time_add(&a, 0) == 0 && a.lo == 5, "add 0");

    /* rescale */
    tset(&a, 15, -7);
    check(svcd_time_rescale(&a, -9, &b) == 0 && b.lo == 1500 && b.exp == -9, "rescale to finer is exact");
    check(svcd_time_rescale(&a, -6, &b) == 1 && b.lo == 1 && b.exp == -6, "rescale to coarser floors");
    check(svcd_time_rescale(&a, -7, &b) == 0 && tm_is(&a, &b), "rescale to its own exponent");
    check(svcd_time_rescale(&a, 1, &b) == -1 && svcd_time_rescale(&a, -22, &b) == -1,
          "rescale to an exponent no segment has");
    tset(&a, 1500, -9);
    check(svcd_time_rescale(&a, -6, &a) == 1 && a.lo == 1 && a.exp == -6, "rescale in place");
    tset(&a, 170141183460469232ull, 0);
    check(svcd_time_rescale(&a, -21, &b) == -1 && svcd_time_rescale(&a, 0, &b) == -1,
          "rescale of a time past the range");
    tset(&a, 170141183460469231ull, 0);
    check(svcd_time_rescale(&a, -21, &b) == 0 && tcount(&b) == (u128)170141183460469231ull * pow10u(21),
          "rescale of the last second to zs");
    tset(&a, 1, 1);
    check(svcd_time_rescale(&a, 0, &b) == -1, "rescale from an exponent no time has");

    /* cmp where one side does not fit the other's ticks */
    tset(&a, (u128)1 << 120, 0);
    tset(&b, 5, -21);
    check(svcd_time_cmp(&a, &b) == 1 && svcd_time_cmp(&b, &a) == -1, "cmp of times too far apart to scale");
    tset(&a, 0, -21);
    tset(&b, 0, 0);
    check(svcd_time_cmp(&a, &b) == 0, "cmp of two zeros");

    /* to_units: saturation, a multiplier, units coarser than a second */
    tset(&a, 170141183460469231ull, 0);
    int exact = 1;
    check(svcd_time_to_units(&a, 1, -15, &exact) == UINT64_MAX - 1 && !exact, "to_units saturates");
    tset(&a, UINT64_MAX, -15);
    exact = 1;
    check(svcd_time_to_units(&a, 1, -15, &exact) == UINT64_MAX - 1 && !exact,
          "to_units never gives UINT64_MAX (it means unknown)");
    tset(&a, UINT64_MAX - 1, -15);
    check(svcd_time_to_units(&a, 1, -15, &exact) == UINT64_MAX - 1 && exact, "to_units of UINT64_MAX - 1");
    tset(&a, 12345, 0);
    check(svcd_time_to_units(&a, 1, 2, &exact) == 123 && !exact, "to_units in units of 100 s");
    tset(&a, 12300, 0);
    check(svcd_time_to_units(&a, 1, 2, &exact) == 123 && exact, "to_units in units of 100 s, exact");
    tset(&a, 7, -6);
    check(svcd_time_to_units(&a, 250, -9, &exact) == 28 && exact, "to_units with a multiplier");
    check(svcd_time_to_units(&a, 300, -9, &exact) == 23 && !exact, "to_units with a multiplier, floored");
    check(svcd_time_to_units(&a, 0, -9, &exact) == 0 && !exact, "to_units of no unit");

    /* from_units */
    svcd_time_from_units(&a, 1000, 1, -9);
    check(a.lo == 1 && a.exp == -6 && a.zero == 0, "from_units is canonical");
    svcd_time_from_units(&a, 7, 1, 2);
    check(a.lo == 700 && a.exp == 0, "from_units of 100 s units");
    svcd_time_from_units(&a, 3, 250, -12);
    check(a.lo == 75 && a.exp == -11, "from_units with a multiplier");
    svcd_time_from_units(&a, UINT64_MAX, UINT32_MAX, 2);
    check(a.lo == 170141183460469231ull && !a.hi && a.exp == 0, "from_units saturates at the range's end");
    svcd_time_from_units(&a, 0, 1, -15);
    check(!a.lo && a.exp == 0, "from_units of 0");

    /* parse: the forms, and what is refused */
    static const struct {
        const char *text;
        const char *count; /* NULL: refused */
        int exp;
    } p[] = {{"3 zs", "3", -21},
             {" 1.50us ", "15", -7},
             {"0.000ms", "0", 0},
             {"0", "0", 0},
             {"0.0", "0", 0},
             {"1s", "1", 0},
             {"1000ms", "1", 0},
             {"120s", "120", 0},
             {"0.001as", "1", -21},
             {"12.5ps", "125", -13},
             {"1.fs", "1", -15},
             {"170141183460469231s", "170141183460469231", 0},
             {"170141183460469231731687303715884105727zs", "170141183460469231731687303715884105727", -21},
             {"170141183460469232s", NULL, 0},
             {"170141183460469231731687303715884105728zs", NULL, 0},
             {"340282366920938463463374607431768211456zs", NULL, 0},
             {"0.0001as", NULL, 0}, /* below 1 zs */
             {"0.5zs", NULL, 0},
             {"5", NULL, 0}, /* no unit */
             {"1.5", NULL, 0},
             {"", NULL, 0},
             {"ns", NULL, 0},
             {".ns", NULL, 0},
             {"1e3ns", NULL, 0},
             {"1.2.3ns", NULL, 0},
             {"-1ns", NULL, 0},
             {"1 xs", NULL, 0},
             {"1 n s", NULL, 0},
             {"1ns x", NULL, 0},
             {"1NS", NULL, 0}};
    for (size_t i = 0; i < sizeof p / sizeof p[0]; ++i) {
        svcd_time_set(&a, 99, 99, -3);
        const int r = svcd_time_parse_exact(p[i].text, &a);
        if (!p[i].count) {
            check(r == -1, "parse \"%s\" is taken (as %s %d)", p[i].text, str(tcount(&a)), a.exp);
        } else {
            u128 cnt = 0;
            dec(p[i].count, &cnt);
            tset(&b, cnt, p[i].exp);
            check(r == 0 && tm_is(&a, &b), "parse \"%s\": rc %d, %s %d", p[i].text, r, str(tcount(&a)), a.exp);
        }
    }

    /* format: the largest unit with a value of at least 1 and at most 3 decimals */
    static const struct {
        const char *count;
        int exp;
        const char *text;
    } f[] = {{"6", -3, "6ms"},         {"1", -6, "1us"},        {"102", -9, "102ns"},
             {"5", -1, "500ms"},       {"15", -1, "1.5s"},      {"123456", 0, "123456s"},
             {"1", -21, "1zs"},        {"15", -19, "1.5as"},    {"1001", -21, "1.001as"},
             {"999", -21, "999zs"},    {"1", -1, "100ms"},      {"1", -2, "10ms"},
             {"12345", -4, "1.234s"},  {"6000", -6, "6ms"},     {"25", -17, "250as"},
             {"170141183460469231", 0, "170141183460469231s"},
             {"170141183460469231731687303715884105727", -21, "170141183460469231731687303715884.105727as"}};
    for (size_t i = 0; i < sizeof f / sizeof f[0]; ++i) {
        u128 cnt = 0;
        char buf[80];
        dec(f[i].count, &cnt);
        tset(&a, cnt, f[i].exp);
        svcd_time_format_exact(&a, buf, sizeof buf);
        if (!strcmp(f[i].count, "12345")) {
            /* 1.2345 s has 4 decimals: the next unit down shows it whole */
            check(!strcmp(buf, "1234.5ms"), "format 12345 -4: got %s", buf);
            continue;
        }
        if (cnt > ((u128)1 << 126)) {
            /* 39 digits: whatever the unit, it reads back */
            c = a;
            svcd_time_canon(&c);
            check(svcd_time_parse_exact(buf, &b) == 0 && tm_is(&b, &c), "format of the range's end: %s", buf);
            continue;
        }
        check(!strcmp(buf, f[i].text), "format %s %d: got %s, want %s", f[i].count, f[i].exp, buf, f[i].text);
    }
    {
        char small[4];
        tset(&a, 102, -9);
        svcd_time_format_exact(&a, small, sizeof small);
        check(!strcmp(small, "102"), "format into a short buffer is cut, not overrun: %s", small);
    }

    /* eval: what a level is, and times that are not times of a store */
    tset(&a, 5, -9);
    tset(&b, 0, 0);
    check(bits(svcd_analog_eval(-0.0, 1.0, 0, &a, &b)) == bits(-0.0), "a level is returned untouched (-0.0)");
    check(bits(svcd_analog_eval(1.0, 2.0, 1, &a, &a)) == bits(1.0), "t == t_event gives the level");
    check(bits(svcd_analog_eval(1.0, 2.0, 1, &b, &a)) == bits(1.0), "t < t_event gives the level");
    check(bits(svcd_analog_eval(1.0, 2.0, 1, &a, &b)) == bits(1.0 + 2.0 * 5e-9), "a slope from time zero");
    check(svcd_dt_seconds(&a, &b) == 5e-9 && svcd_dt_seconds(&b, &a) == 0.0 && svcd_dt_seconds(&a, &a) == 0.0,
          "dt_seconds");
}

static void random_checks(void)
{
    static const int exps[] = {0, -1, -3, -6, -8, -9, -12, -15, -17, -18, -20, -21};
    const int nexp = (int)(sizeof exps / sizeof exps[0]);
    int bad_cmp = 0, bad_canon = 0, bad_units = 0, bad_rescale = 0, bad_text = 0, bad_eval = 0, bad_from = 0;
    char first[256] = "";
    for (int it = 0; it < 4000; ++it) {
        const int ea = exps[rnd() % nexp], eb = exps[rnd() % nexp];
        u128 ca = rnd_count(ea), cb = rnd_count(eb);
        if (it % 7 == 0) {
            /* near each other: the same instant when a is whole in b's
             * ticks (else the tick before it), or a tick or two later */
            cb = ca * pow10u(ea + 21) / pow10u(eb + 21);
            if (it % 14 == 0 && in_range(cb + 2, eb)) cb += rnd() % 3;
        }
        svcd_time a, b, c;
        tset(&a, ca, ea);
        tset(&b, cb, eb);
        const u128 za = ca * pow10u(ea + 21), zb = cb * pow10u(eb + 21);

        const int want = za < zb ? -1 : za > zb;
        if (svcd_time_cmp(&a, &b) != want && !bad_cmp++)
            snprintf(first, sizeof first, "cmp %s %d %s %d", str(ca), ea, str(cb), eb);

        c = a;
        svcd_time_canon(&c);
        u128 cc = ca;
        int ec = ea;
        while (ec < 0 && cc % 10 == 0) {
            cc /= 10;
            ++ec;
        }
        if (!cc) ec = 0;
        if ((tcount(&c) != cc || c.exp != ec || svcd_time_cmp(&a, &c) != 0) && !bad_canon++)
            snprintf(first, sizeof first, "canon %s %d", str(ca), ea);

        /* units of mul x 10^ue s */
        const uint32_t mul = it % 3 ? 1 : (uint32_t)(1 + rnd() % 1000);
        const int ue = (int)(rnd() % 24) - 21;
        const u128 den = (u128)mul * pow10u(ue + 21);
        u128 q = za / den;
        int qexact = za % den == 0;
        if (q >= UINT64_MAX) {
            q = UINT64_MAX - 1;
            qexact = 0;
        }
        int exact = -1;
        if ((svcd_time_to_units(&a, mul, ue, &exact) != (uint64_t)q || exact != qexact) && !bad_units++)
            snprintf(first, sizeof first, "units %s %d %u %d", str(ca), ea, mul, ue);

        /* and back: v units are v units */
        const uint64_t v = rnd() >> (rnd() % 64);
        svcd_time_from_units(&c, v, mul, ue);
        if (v <= (((u128)1 << 127) - 1) / den) { /* within the range */
            int ex2 = 0;
            svcd_time d = c;
            svcd_time_canon(&d);
            if ((svcd_time_to_units(&c, mul, ue, &ex2) != (v == UINT64_MAX ? UINT64_MAX - 1 : v)
                 || (!ex2 && v != UINT64_MAX) || !tm_is(&c, &d) || tcount(&c) * pow10u(c.exp + 21) != (u128)v * den)
                && !bad_from++)
                snprintf(first, sizeof first, "from_units %" PRIu64 " %u %d", v, mul, ue);
        }

        /* rescale to b's exponent */
        const int r = svcd_time_rescale(&a, eb, &c);
        const u128 unit_b = pow10u(eb + 21);
        if ((r != (za % unit_b ? 1 : 0) || tcount(&c) != za / unit_b || c.exp != eb) && !bad_rescale++)
            snprintf(first, sizeof first, "rescale %s %d to %d", str(ca), ea, eb);

        /* text and back */
        char buf[96];
        svcd_time_format_exact(&a, buf, sizeof buf);
        c = a;
        svcd_time_canon(&c);
        svcd_time d;
        if ((svcd_time_parse_exact(buf, &d) != 0 || !tm_is(&d, &c)) && !bad_text++)
            snprintf(first, sizeof first, "format/parse %s %d: %s", str(ca), ea, buf);

        /* an event at b, read at a (either order: before the event is the level) */
        const double level = from_bits(rnd()), slope = from_bits(rnd());
        double lv = level, sl = slope;
        if (lv != lv || sl != sl || lv - lv != 0 || sl - sl != 0) {
            /* NaN and infinity: their results are the processor's (payloads); small numbers here */
            lv = (double)(int64_t)(rnd() % 2000001 - 1000000) / 1024.0;
            sl = (double)(int64_t)(rnd() % 2000001 - 1000000) * 4096.0;
        }
        const uint64_t g = bits(svcd_analog_eval(lv, sl, 1, &a, &b));
        const uint64_t w = bits(ref_eval(lv, sl, 1, ca, ea, cb, eb));
        if (g != w && !bad_eval++)
            snprintf(first, sizeof first, "eval %016" PRIx64 " %016" PRIx64 " t %s %d t_event %s %d: got %016" PRIx64
                                          ", want %016" PRIx64,
                     bits(lv), bits(sl), str(ca), ea, str(cb), eb, g, w);
    }
    check(!bad_cmp, "random cmp: %d wrong, first: %s", bad_cmp, first);
    check(!bad_canon, "random canon: %d wrong, first: %s", bad_canon, first);
    check(!bad_units, "random to_units: %d wrong, first: %s", bad_units, first);
    check(!bad_from, "random from_units: %d wrong, first: %s", bad_from, first);
    check(!bad_rescale, "random rescale: %d wrong, first: %s", bad_rescale, first);
    check(!bad_text, "random format and parse: %d wrong, first: %s", bad_text, first);
    check(!bad_eval, "random eval against this file's rule: %d wrong, first: %s", bad_eval, first);
}

/*----------------------------------------------------------------------
 * The record encoders (svcd_nvc.h): header-only, so these are this
 * program's own copies
 */
static double dbits(uint64_t b)
{
    double d;
    memcpy(&d, &b, 8);
    return d;
}

static void fits32_checks(void)
{
    static const struct {
        uint64_t bits;
        int fits;
    } v[] = {
        {UINT64_C(0x3fe0000000000000), 1}, /* 0.5 */
        {UINT64_C(0x8000000000000000), 1}, /* -0.0 */
        {UINT64_C(0x0000000000000000), 1}, /* 0.0 */
        {UINT64_C(0x4170000000000000), 1}, /* 16777216.0 */
        {UINT64_C(0x7ff0000000000000), 1}, /* +inf */
        {UINT64_C(0xfff0000000000000), 1}, /* -inf */
        {UINT64_C(0x36a0000000000000), 1}, /* 0x1p-149, the smallest binary32 */
        {UINT64_C(0x47efffffe0000000), 1}, /* FLT_MAX */
        {UINT64_C(0xc7efffffe0000000), 1}, /* -FLT_MAX */
        {UINT64_C(0x3fb999999999999a), 0}, /* 0.1 */
        {UINT64_C(0x4170000010000000), 0}, /* 16777217.0 */
        {UINT64_C(0x48078287f49c4a1d), 0}, /* 1e39 */
        {UINT64_C(0x47efffffe0000001), 0}, /* just above FLT_MAX: rounds to it */
        {UINT64_C(0x47effffff0000000), 0}, /* halfway to 2^128: rounds to infinity */
        {UINT64_C(0x3690000000000000), 0}, /* 0x1p-150: rounds to 0 */
        {UINT64_C(0x0000000000000001), 0}, /* the smallest binary64 */
        {UINT64_C(0x7ff8000000000000), 0}, /* NaNs never */
        {UINT64_C(0x7ff8000000abcdef), 0},
        {UINT64_C(0xfff8000000000000), 0},
        {UINT64_C(0x7ff0000000000001), 0}, /* signalling */
        {UINT64_C(0x7ff8000020000000), 0}, /* a payload a binary32 could hold */
    };
    cur_file = "(svcd_fits32)";
    for (size_t i = 0; i < sizeof v / sizeof v[0]; ++i) {
        cur_line = (int)i + 1;
        check(svcd_fits32(dbits(v[i].bits)) == v[i].fits, "svcd_fits32(%016" PRIx64 ") is not %d",
              v[i].bits, v[i].fits);
        if (v[i].fits)
            check(svcd_nvc_widen32(svcd_nvc_narrow32(dbits(v[i].bits))) == v[i].bits,
                  "%016" PRIx64 " does not come back through binary32", v[i].bits);
    }
    /* What a low-precision variable stores: round to nearest even, NaN
     * as one NaN, overflow as the infinity of the sign */
    cur_line = 100;
    check(svcd_nvc_narrow32(0.1) == 0x3dcccccdu, "(float)0.1");
    check(svcd_nvc_widen32(0x3dcccccdu) == UINT64_C(0x3fb99999a0000000), "(double)0.1f");
    check(svcd_nvc_narrow32(dbits(UINT64_C(0x7ff8000000abcdef))) == 0x7fc00000u, "a NaN narrows to 7fc00000");
    check(svcd_nvc_narrow32(dbits(UINT64_C(0xfff0000000000001))) == 0x7fc00000u, "a negative signalling NaN too");
    check(svcd_nvc_widen32(0x7fc00000u) == UINT64_C(0x7ff8000000000000), "a binary32 NaN reads as 7ff8000000000000");
    check(svcd_nvc_widen32(0xffc12345u) == UINT64_C(0x7ff8000000000000), "any binary32 NaN does");
    check(svcd_nvc_widen32(0x7f800001u) == UINT64_C(0x7ff8000000000000), "a signalling one too");
    check(svcd_nvc_narrow32(1e39) == 0x7f800000u && svcd_nvc_narrow32(-1e39) == 0xff800000u, "overflow is an infinity");
    check(svcd_nvc_narrow32(1e-50) == 0 && svcd_nvc_narrow32(-1e-50) == 0x80000000u, "underflow is a zero of the sign");
    check(svcd_nvc_narrow32(dbits(UINT64_C(0x3ff0000010000000))) == 0x3f800000u, "a tie rounds to even (down)");
    check(svcd_nvc_narrow32(dbits(UINT64_C(0x3ff0000030000000))) == 0x3f800002u, "a tie rounds to even (up)");
    check(svcd_nvc_widen32(0x00000001u) == UINT64_C(0x36a0000000000000), "the smallest binary32 widens exactly");
}

static void varint_checks(void)
{
    static const struct {
        uint64_t v;
        int len;
    } v[] = {{0, 1}, {1, 1}, {127, 1}, {128, 2}, {16383, 2}, {16384, 3}, {UINT64_C(0xffffffff), 5},
             {UINT64_C(0x100000000), 5}, {UINT64_C(0x7fffffffffffffff), 9},
             {UINT64_C(0x8000000000000000), 10}, {UINT64_MAX, 10}};
    char buf[32];
    uint64_t got;
    cur_file = "(uvarint)";
    for (size_t i = 0; i < sizeof v / sizeof v[0]; ++i) {
        cur_line = (int)i + 1;
        memset(buf, 0x55, sizeof buf);
        const int n = (int)(svcd_nvc_put_uvarint(buf, v[i].v) - buf);
        check(n == v[i].len, "%" PRIu64 " is written in %d bytes, not %d", v[i].v, n, v[i].len);
        got = ~v[i].v;
        check(svcd_nvc_get_uvarint((const uint8_t *)buf, sizeof buf, &got) == n && got == v[i].v,
              "%" PRIu64 " reads back as %" PRIu64, v[i].v, got);
        for (int a = 0; a < n; ++a)
            check(svcd_nvc_get_uvarint((const uint8_t *)buf, (size_t)a, &got) == 0,
                  "%" PRIu64 " cut to %d bytes is not 'truncated'", v[i].v, a);
    }
    cur_line = 100;
    /* longer forms of a value are read; more than 64 bits are not */
    const uint8_t pad[3] = {0x80, 0x80, 0x00}, eleven[11] = {0x80, 0x80, 0x80, 0x80, 0x80, 0x80, 0x80, 0x80, 0x80, 0x80, 0x00};
    const uint8_t over[10] = {0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0x02};
    const uint8_t top[10] = {0x80, 0x80, 0x80, 0x80, 0x80, 0x80, 0x80, 0x80, 0x80, 0x01};
    got = 7;
    check(svcd_nvc_get_uvarint(pad, 3, &got) == 3 && got == 0, "a padded zero reads as zero in 3 bytes");
    check(svcd_nvc_get_uvarint(eleven, 11, &got) == -1, "11 bytes are refused");
    check(svcd_nvc_get_uvarint(over, 10, &got) == -1, "a 65th bit is refused");
    check(svcd_nvc_get_uvarint(top, 10, &got) == 10 && got == UINT64_C(0x8000000000000000), "bit 63 alone");
    check(svcd_nvc_put_time2(buf, UINT64_MAX, UINT32_MAX) - buf == 19, "the longest TIME2 is 19 bytes");
    check(svcd_nvc_put_time2(buf, 0, 0) - buf == 6, "the shortest TIME2 is 6 bytes");
    check(svcd_nvc_put_end2(buf, UINT64_MAX) - buf == 14, "the longest END2 is 14 bytes");
    uint32_t tag;
    svcd_nvc_put_time2(buf, 300, 2);
    memcpy(&tag, buf, 4);
    check(tag == SVCD_NVC_M_TIME2 && (uint8_t)buf[4] == 0xac && buf[5] == 2 && buf[6] == 2, "TIME2 300, 2: its bytes");
    svcd_nvc_put_end2(buf, 5);
    memcpy(&tag, buf, 4);
    check(tag == SVCD_NVC_M_END2 && buf[4] == 5, "END2 5: its bytes");
}

static void analog_checks(void)
{
    static const struct {
        uint64_t level, slope; /* given */
        uint32_t aflags;
        unsigned form;
        uint64_t st_level, st_slope; /* the state it leaves */
    } v[] = {
        /* exact: each of the two narrow when nothing is lost */
        {UINT64_C(0x3fb999999999999a), 0, 0, 0x00, UINT64_C(0x3fb999999999999a), 0},
        {UINT64_C(0x3fe0000000000000), 0, 0, 0x02, UINT64_C(0x3fe0000000000000), 0},
        {UINT64_C(0x3fb999999999999a), UINT64_C(0x3fb999999999999a), 0, 0x01, UINT64_C(0x3fb999999999999a), UINT64_C(0x3fb999999999999a)},
        {UINT64_C(0x3fe0000000000000), UINT64_C(0x3fb999999999999a), 0, 0x03, UINT64_C(0x3fe0000000000000), UINT64_C(0x3fb999999999999a)},
        {UINT64_C(0x3fb999999999999a), UINT64_C(0x4000000000000000), 0, 0x05, UINT64_C(0x3fb999999999999a), UINT64_C(0x4000000000000000)},
        {UINT64_C(0x3fe0000000000000), UINT64_C(0x4000000000000000), 0, 0x07, UINT64_C(0x3fe0000000000000), UINT64_C(0x4000000000000000)},
        /* a slope of -0.0 and a NaN slope are stored; a NaN keeps its payload */
        {UINT64_C(0x3ff0000000000000), UINT64_C(0x8000000000000000), 0, 0x07, UINT64_C(0x3ff0000000000000), UINT64_C(0x8000000000000000)},
        {UINT64_C(0x3ff0000000000000), UINT64_C(0x7ff80000deadbeef), 0, 0x03, UINT64_C(0x3ff0000000000000), UINT64_C(0x7ff80000deadbeef)},
        {UINT64_C(0x7ff8000000abcdef), 0, 0, 0x00, UINT64_C(0x7ff8000000abcdef), 0},
        {UINT64_C(0x7ff8000000abcdef), UINT64_C(0x7ff80000deadbeef), 0, 0x01, UINT64_C(0x7ff8000000abcdef), UINT64_C(0x7ff80000deadbeef)},
        {UINT64_C(0x7ff0000000000000), UINT64_C(0xfff0000000000000), 0, 0x07, UINT64_C(0x7ff0000000000000), UINT64_C(0xfff0000000000000)},
        {UINT64_C(0x0000000000000001), UINT64_C(0x0000000000000001), 0, 0x01, UINT64_C(0x0000000000000001), UINT64_C(0x0000000000000001)},
        {UINT64_C(0x8000000000000000), 0, 0, 0x02, UINT64_C(0x8000000000000000), 0},
        /* low-precision: always binary32, and the state is what was stored */
        {UINT64_C(0x3fb999999999999a), 0, 1, 0x02, UINT64_C(0x3fb99999a0000000), 0},
        {UINT64_C(0x3fb999999999999a), UINT64_C(0x3fb999999999999a), 1, 0x07, UINT64_C(0x3fb99999a0000000), UINT64_C(0x3fb99999a0000000)},
        {UINT64_C(0x3ff0000000000000), UINT64_C(0x3590000000000000) /* 2^-166 */, 1, 0x02, UINT64_C(0x3ff0000000000000), 0},
        {UINT64_C(0x3ff0000000000000), UINT64_C(0xb590000000000000), 1, 0x07, UINT64_C(0x3ff0000000000000), UINT64_C(0x8000000000000000)},
        {UINT64_C(0x48078287f49c4a1d), UINT64_C(0xc8078287f49c4a1d), 1, 0x07, UINT64_C(0x7ff0000000000000), UINT64_C(0xfff0000000000000)},
        {UINT64_C(0x7ff8000000abcdef), UINT64_C(0xfff80000deadbeef), 1, 0x07, UINT64_C(0x7ff8000000000000), UINT64_C(0x7ff8000000000000)},
    };
    svcd_time now, zs;
    svcd_time_set(&now, UINT64_C(0xfedcba9876543210), 54, -18);
    svcd_time_set(&zs, 7, 0, -21);
    cur_file = "(analog records)";
    for (size_t i = 0; i < sizeof v / sizeof v[0]; ++i) {
        cur_line = (int)i + 1;
        char buf[64];
        svcd_nvc_astate st, rd, want;
        memset(buf, 0x55, sizeof buf);
        memset(&st, 0xee, sizeof st);
        const int has = (v[i].form & SVCD_NVC_FM_SLOPE) != 0;
        const int len = 4 + 1 + ((v[i].form & SVCD_NVC_FM_L32) ? 4 : 8)
                        + (!has ? 0 : (v[i].form & SVCD_NVC_FM_S32) ? 4 : 8);
        const int n = (int)(svcd_nvc_put_analog(buf, 77, dbits(v[i].level), dbits(v[i].slope), v[i].aflags, &now, &st) - buf);
        uint32_t tag;
        memcpy(&tag, buf, 4);
        memset(&want, 0, sizeof want);
        want.level = v[i].st_level;
        want.slope = v[i].st_slope;
        if (has) {
            want.t_lo = now.lo;
            want.t_hi = now.hi;
            want.t_exp = now.exp;
            want.flags = 1;
        }
        check(tag == 77 && (unsigned)(uint8_t)buf[4] == v[i].form && n == len,
              "written as form %02x in %d bytes, not %02x in %d", (unsigned)(uint8_t)buf[4], n, v[i].form, len);
        check(n <= 21 && (uint8_t)buf[n] == 0x55, "more than its bytes were written");
        check(!memcmp(&st, &want, sizeof st), "the state it leaves: level %016" PRIx64 " slope %016" PRIx64 " flags %u",
              st.level, st.slope, st.flags);
        /* read back: the same state, with the reader's now */
        memset(&rd, 0xdd, sizeof rd);
        check(svcd_nvc_get_analog((const uint8_t *)buf + 4, sizeof buf - 4, &now, &rd) == n - 4
                  && !memcmp(&rd, &want, sizeof rd),
              "read back: level %016" PRIx64 " slope %016" PRIx64, rd.level, rd.slope);
        for (int a = 0; a < n - 4; ++a)
            check(svcd_nvc_get_analog((const uint8_t *)buf + 4, (size_t)a, &now, &rd) == 0,
                  "cut to %d bytes is not 'truncated'", a);
        /* restated (selected back on): the same state whatever now is */
        char again[64];
        memset(again, 0x55, sizeof again);
        const svcd_nvc_astate before = st;
        const int m = (int)(svcd_nvc_put_analog_past(again, 78, &st, v[i].aflags) - again);
        check(m == n + (has ? 20 : 0) && (unsigned)(uint8_t)again[4] == (v[i].form | (has ? SVCD_NVC_FM_PAST : 0u)),
              "restated as form %02x in %d bytes", (unsigned)(uint8_t)again[4], m);
        check(m <= 41 && (uint8_t)again[m] == 0x55 && !memcmp(&before, &st, sizeof st), "restating wrote where it must not");
        memset(&rd, 0xdd, sizeof rd);
        check(svcd_nvc_get_analog((const uint8_t *)again + 4, sizeof again - 4, &zs, &rd) == m - 4
                  && !memcmp(&rd, &want, sizeof rd),
              "restated and read back at another time: t_event %" PRIu64 ":%" PRIu64 " exp %d", rd.t_hi, rd.t_lo, (int)rd.t_exp);
        for (int a = 0; a < m - 4; ++a)
            check(svcd_nvc_get_analog((const uint8_t *)again + 4, (size_t)a, &zs, &rd) == 0,
                  "restated, cut to %d bytes is not 'truncated'", a);
    }
    /* Forms a reader refuses */
    cur_line = 100;
    {
        svcd_nvc_astate rd;
        uint8_t b[48];
        static const uint8_t forms[] = {0x10, 0x20, 0x40, 0x80, 0x12, 0x04, 0x06, 0x08, 0x0a, 0x0c, 0x0e};
        memset(b, 0x11, sizeof b);
        for (size_t i = 0; i < sizeof forms; ++i) {
            b[0] = forms[i];
            check(svcd_nvc_get_analog(b, sizeof b, &now, &rd) == -1, "form %02x is not refused", forms[i]);
        }
        memset(b, 0, sizeof b);
        b[0] = 0x01; /* 64-bit level, 64-bit slope of +0.0 */
        check(svcd_nvc_get_analog(b, sizeof b, &now, &rd) == -1, "a stored 64-bit slope of +0.0 is not refused");
        b[0] = 0x07;
        check(svcd_nvc_get_analog(b, sizeof b, &now, &rd) == -1, "a stored 32-bit slope of +0.0 is not refused");
        b[0] = 0x05;
        b[12] = 0x80; /* the binary32 -0.0 */
        check(svcd_nvc_get_analog(b, sizeof b, &now, &rd) == 13 && rd.slope == UINT64_C(0x8000000000000000) && rd.flags == 1,
              "a stored slope of -0.0 is a slope");
        /* PAST: the exponent must be a unit */
        memset(b, 0, sizeof b);
        b[0] = 0x0f;
        b[5] = 1; /* slope bits not zero */
        int32_t e = 1;
        memcpy(b + 9 + 16, &e, 4);
        check(svcd_nvc_get_analog(b, sizeof b, &now, &rd) == -1, "a PAST time with exponent 1 is not refused");
        e = -22;
        memcpy(b + 9 + 16, &e, 4);
        check(svcd_nvc_get_analog(b, sizeof b, &now, &rd) == -1, "a PAST time with exponent -22 is not refused");
        e = -21;
        memcpy(b + 9 + 16, &e, 4);
        check(svcd_nvc_get_analog(b, sizeof b, &now, &rd) == 29 && rd.t_exp == -21 && rd.t_lo == 0, "a PAST time in zs");
    }
    /* A level has no beginning: its state is the same wherever it is given */
    {
        char buf[64];
        svcd_nvc_astate a, b;
        svcd_nvc_put_analog(buf, 1, 2.5, 0.0, 0, &now, &a);
        svcd_nvc_put_analog(buf, 1, 2.5, 0.0, 0, &zs, &b);
        check(!memcmp(&a, &b, sizeof a) && a.t_lo == 0 && a.t_exp == 0, "a level's state does not hold a time");
        svcd_nvc_put_analog(buf, 1, 2.5, 1.0, 0, &now, &a);
        svcd_nvc_put_analog(buf, 1, 2.5, 1.0, 0, &zs, &b);
        check(memcmp(&a, &b, sizeof a) != 0 && b.t_lo == 7 && b.t_exp == -21, "a slope's state holds when it began");
    }
}

int main(int argc, char **argv)
{
    if (argc < 2) {
        fprintf(stderr, "usage: eval_vectors FILE...\n");
        return 2;
    }
    for (int i = 1; i < argc; ++i)
        if (run_file(argv[i])) return 2;
    api_checks();
    random_checks();
    fits32_checks();
    varint_checks();
    analog_checks();
    printf("eval_vectors: %d passed, %d failed\n", npass, nfail);
    return nfail ? 1 : 0;
}
