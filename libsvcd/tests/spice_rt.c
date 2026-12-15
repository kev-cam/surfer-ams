/* SPDX-License-Identifier: GPL-3.0-or-later
 * SPDX-FileCopyrightText: 2026 D. Kevin Cameron
 *
 * svcd_spice round trip: a transient run written as a store gives back the
 * raw file the simulator would have written, byte for byte; between two
 * points the store is the straight line between them.
 *
 *   spice_rt DIR            write DIR/run.svcd, compare its raw file
 *   spice_rt DIR link RAW   also svcd_spice_link_raw(DIR/run.svcd, RAW),
 *                           and compare RAW (read through whatever it is)
 *   spice_rt DIR kill RAW   a run whose writer is killed: DIR/killed.svcd
 *                           with RAW given at the open, no close; RAW must
 *                           be there (a link: svcdfs) and hold every point
 *                           but the last (written when the next comes)
 */
#define _GNU_SOURCE
#include "svcd.h"
#include "svcd_nvc.h"
#include "svcd_spice.h"
#include "svcd_nvcw.h"

#include <math.h>
#include <sys/wait.h>
#include <unistd.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>

#define NV 5
#define NP 2000

static void die(const char *what)
{
    fprintf(stderr, "spice_rt: %s\n", what);
    exit(1);
}

static const char *const names[NV] = {"time", "v(out)", "v(in)", "i(vdd)", "v(flat)"};
static const char *const units[NV] = {"s", "V", "V", "A", "V"};

static const char header[] = "Title: spice_rt\n"
                             "Date: Thu Jan  1 00:00:00 1970\n"
                             "Plotname: Transient Analysis\n"
                             "Flags: real\n"
                             "No. Variables: 5\n"
                             "No. Points: " SVCD_SPICE_POINTS "        \n"
                             "Variables:\n"
                             "\t0\ttime\ttime\n"
                             "\t1\tv(out)\tvoltage\n"
                             "\t2\tv(in)\tvoltage\n"
                             "\t3\ti(vdd)\tcurrent\n"
                             "\t4\tv(flat)\tvoltage\n"
                             "Binary:\n";

/* the points: uneven steps, two closer than the store unit (1 as here), a
 * step of the input, flat spans, and a second run of a sweep from 1600 */
static void point(int k, double *v)
{
    double t = k * 1e-9 + (k % 7) * 1.3e-11;
    if (k == 500) t = 500e-9 + 4e-19; /* within an attosecond of the last */
    if (k == 499) t = 500e-9;
    if (k >= 1600) t = (k - 1600) * 1e-9; /* the next run of a sweep: from 0 again */
    v[0] = t;
    v[1] = sin(2 * M_PI * 1e6 * t) * (k < 1500 ? 1.0 : 0.5);
    v[2] = k < 1000 ? 0.0 : 1.8; /* a level, a step, a level */
    v[3] = -1e-3 * v[1] + 1e-6 * k;
    v[4] = 0.9; /* never changes */
}

/* The raw file of the first n points */
static void raw_of(int n, char **raw, size_t *rawlen)
{
    FILE *want = open_memstream(raw, rawlen);
    const char *m = strstr(header, SVCD_SPICE_POINTS);
    fprintf(want, "%.*s%-16d%s", (int)(m - header), header, n, m + strlen(SVCD_SPICE_POINTS) + 8);
    double v[NV];
    for (int k = 0; k < n; ++k) {
        point(k, v);
        fwrite(v, sizeof(double), NV, want);
    }
    fclose(want);
}

/* A run that ends before its first point (a co-simulation stopped before the
 * .tran start): a store, and a raw file with no points */
static void empty(const char *dir)
{
    char store[4096], err[512] = "";
    snprintf(store, sizeof store, "%s/empty.svcd", dir);
    svcd_spice_opts o = {header, NV, names, units, "tran1", 3e-6, 0, NULL, 0};
    svcd_spice *s = svcd_spice_open(store, &o, err, sizeof err);
    if (!s) die(err);
    if (svcd_spice_close(s, err, sizeof err)) die(err);
    char *raw, *got;
    size_t rawlen, gotlen;
    raw_of(0, &raw, &rawlen);
    if (svcd_spice_raw_mem(store, &got, &gotlen, NULL, err, sizeof err)) die(err);
    if (gotlen != rawlen || memcmp(got, raw, rawlen)) die("the empty run's raw file differs");
    printf("empty: %zu bytes, no points, identical\n", gotlen);
    free(raw);
    free(got);
}

static svcd_nvc_event vout;
static int found;
static uint32_t want_var = 1; /* the variable on_event keeps */
static void on_event(void *user, const svcd_nvc_event *ev)
{
    (void)user;
    if (ev->var == want_var) {
        vout = *ev;
        found = 1;
    }
}

/* A sweep as VACASK writes it: the sweep's parameter first, time second,
 * the second run from 0 again with another value of the parameter */
static void sweep(const char *dir)
{
    static const char sh[] = "Title: sweep\n"
                             "Date: x\n"
                             "Plotname: Transient Analysis\n"
                             "Flags: real\n"
                             "No. Variables: 3\n"
                             "No. Points: " SVCD_SPICE_POINTS "\n"
                             "Variables:\n"
                             "\t0\tscale\tnotype\n"
                             "\t1\ttime\tnotype\n"
                             "\t2\t1\tnotype\n"
                             "Binary:\n";
    static const char *const sn[3] = {"scale", "time", "1"};
    char store[4096], err[512] = "";
    snprintf(store, sizeof store, "%s/sweep.svcd", dir);
    svcd_spice_opts o = {sh, 3, sn, NULL, "tran1", 0, 1, NULL, 0};
    svcd_spice *s = svcd_spice_open(store, &o, err, sizeof err);
    if (!s) die(err);
    char *raw;
    size_t rawlen;
    FILE *want = open_memstream(&raw, &rawlen);
    const char *m = strstr(sh, SVCD_SPICE_POINTS);
    fprintf(want, "%.*s%d%s", (int)(m - sh), sh, 2 * 300, m + strlen(SVCD_SPICE_POINTS));
    for (int run = 0; run < 2; ++run)
        for (int k = 0; k < 300; ++k) {
            double v[3] = {run ? 2.0 : 1.0, k * 1e-6, (run ? 2.0 : 1.0) * sin(k * 0.05)};
            fwrite(v, sizeof(double), 3, want);
            if (svcd_spice_point(s, v)) die("svcd_spice_point (sweep)");
        }
    fclose(want);
    if (svcd_spice_close(s, err, sizeof err)) die(err);
    char *got;
    size_t gotlen;
    if (svcd_spice_raw_mem(store, &got, &gotlen, NULL, err, sizeof err)) die(err);
    if (gotlen != rawlen || memcmp(got, raw, rawlen)) die("the sweep's raw file differs");
    printf("sweep: %zu bytes, identical\n", gotlen);
    free(raw);
    free(got);
    /* an axis that is not a variable */
    o.axis = 3;
    if (svcd_spice_open(store, &o, err, sizeof err)) die("an axis past the variables opened");
}

static char *names_seen;
static void note_name(void *user, const char *path, uint32_t var, uint32_t handle)
{
    (void)user;
    (void)handle;
    size_t len = names_seen ? strlen(names_seen) : 0;
    names_seen = (char *)realloc(names_seen, len + strlen(path) + 16);
    sprintf(names_seen + len, "%u:%s ", var, path);
}

/* An AC run as VACASK and Xyce write it: complex, the frequency the axis
 * (its imaginary part 0), a log sweep, and a second run of a sweep (the
 * frequency from the start again) */
static void ac(const char *dir)
{
    static const char ah[] = "Title: ac\n"
                             "Date: x\n"
                             "Plotname: AC Analysis\n"
                             "Flags: complex\n"
                             "No. Variables: 3\n"
                             "No. Points: " SVCD_SPICE_POINTS "        \n"
                             "Variables:\n"
                             "\t0\tfrequency\tfrequency\n"
                             "\t1\tv(out)\tvoltage\n"
                             "\t2\ti(vin)\tcurrent\n"
                             "Binary:\n";
    static const char *const an[3] = {"frequency", "v(out)", "i(vin)"};
    static const char *const au[3] = {"Hz", "V", "A"};
    enum { PER = 61 };
    char store[4096], err[512] = "";
    snprintf(store, sizeof store, "%s/ac.svcd", dir);
    /* (no end given: the unit for an axis in Hz, 1 uHz) */
    svcd_spice_opts o = {ah, 3, an, au, "ac1", 0, 0, NULL, 1};
    svcd_spice *s = svcd_spice_open(store, &o, err, sizeof err);
    if (!s) die(err);
    char *raw;
    size_t rawlen;
    FILE *want = open_memstream(&raw, &rawlen);
    const char *m = strstr(ah, SVCD_SPICE_POINTS);
    fprintf(want, "%.*s%-16d%s", (int)(m - ah), ah, 2 * PER, m + strlen(SVCD_SPICE_POINTS) + 8);
    double first[6] = {0}, second[6] = {0};
    for (int run = 0; run < 2; ++run)
        for (int k = 0; k < PER; ++k) {
            /* 1 Hz .. 1 GHz, 10 points a decade; an RC low-pass at 1 kHz */
            const double f = pow(10.0, k / 10.0 + (run ? 0.05 : 0.0));
            const double x = f / 1e3 * (run ? 2.0 : 1.0);
            const double d = 1 + x * x;
            double v[6] = {f, 0.0, 1 / d, -x / d, -x * x / d * 1e-3, x / d * 1e-3};
            if (run == 0 && k == 20) memcpy(first, v, sizeof v);
            if (run == 0 && k == 21) memcpy(second, v, sizeof v);
            fwrite(v, sizeof(double), 6, want);
            if (svcd_spice_point(s, v)) die("svcd_spice_point (ac)");
        }
    fclose(want);
    if (svcd_spice_close(s, err, sizeof err)) die(err);
    char *got;
    size_t gotlen;
    if (svcd_spice_raw_mem(store, &got, &gotlen, NULL, err, sizeof err)) die(err);
    if (gotlen != rawlen || memcmp(got, raw, rawlen)) die("the AC run's raw file differs");
    printf("ac: %zu bytes, complex, identical\n", gotlen);
    /* the store's variables: the parts, in the raw file's order */
    svcd_store *st = svcd_store_open(store, err, sizeof err);
    if (!st) die(err);
    {
        /* its times are Hz (SVCD_NVC_S_AXIS) */
        const char *an_ = NULL, *au_ = NULL;
        if (svcd_nvc_axis(st, &an_, &au_) != 1 || strcmp(an_, "frequency") || strcmp(au_, "Hz"))
            die("ac: the axis is not frequency (Hz)");
        printf("ac: axis %s (%s)\n", an_, au_);
    }
    free(names_seen);
    names_seen = NULL;
    if (svcd_nvc_names(st, note_name, NULL, err, sizeof err) < 0) die(err);
    if (!names_seen || !strstr(names_seen, "0:ac1.re(frequency) ") ||
        !strstr(names_seen, "1:ac1.im(frequency) ") || !strstr(names_seen, "2:ac1.re(v(out)) ") ||
        !strstr(names_seen, "3:ac1.im(v(out)) ") || !strstr(names_seen, "5:ac1.im(i(vin)) ")) {
        fprintf(stderr, "spice_rt: ac: variables %s\n", names_seen ? names_seen : "(none)");
        die("the AC run's variables");
    }
    /* between two points (100 Hz .. 126 Hz): re(v(out)) on the straight line */
    {
        uint64_t ta = (uint64_t)(first[0] * 1e6 + 0.5), tb = (uint64_t)(second[0] * 1e6 + 0.5);
        uint64_t tm = ta + (tb - ta) / 2;
        svcd_time t;
        svcd_time_set(&t, tm, 0, -6);
        found = 0;
        want_var = 2; /* re(v(out)) */
        if (svcd_nvc_reals_at(st, &t, NULL, 0, on_event, NULL, err, sizeof err) < 0) die(err);
        want_var = 1;
        if (!found) die("ac: no re(v(out)) between points");
        const double f = (double)(tm - ta) / (double)(tb - ta);
        const double line = first[2] + (second[2] - first[2]) * f;
        const double at = svcd_analog_eval(vout.level, vout.slope,
                                           (vout.flags & SVCD_NVC_EV_SLOPE) != 0, &t, &vout.t_event);
        if (fabs(at - line) > 1e-9 * fabs(line)) {
            fprintf(stderr, "spice_rt: ac: re(v(out)) between points %.17g, the line %.17g\n", at, line);
            exit(1);
        }
        printf("ac: between points on the line\n");
    }
    svcd_store_close(st);
    free(raw);
    free(got);
}

/* Times on an axis that is not time: printed and read in its unit */
static void axis_one(const char *text, const char *unit, const char *back)
{
    svcd_time t;
    char buf[96];
    if (svcd_axis_parse(text, unit, &t)) {
        fprintf(stderr, "spice_rt: axis: '%s' (%s) not read\n", text, unit ? unit : "NULL");
        exit(1);
    }
    svcd_axis_format(&t, unit, buf, sizeof buf);
    if (strcmp(buf, back)) {
        fprintf(stderr, "spice_rt: axis: '%s' (%s) printed as '%s', not '%s'\n", text,
                unit ? unit : "NULL", buf, back);
        exit(1);
    }
}

static void axis_units(const char *dir)
{
    axis_one("1000Hz", "Hz", "1kHz");
    axis_one("1kHz", "Hz", "1kHz");
    axis_one("1.5kHz", "Hz", "1.5kHz");
    axis_one("2.45GHz", "Hz", "2.45GHz");
    axis_one("1500.25Hz", "Hz", "1500.25Hz"); /* 1.50025kHz: more than 3 decimals */
    axis_one("1234Hz", "Hz", "1.234kHz");
    axis_one("10MHz", "Hz", "10MHz");
    axis_one("100mHz", "Hz", "100mHz");
    axis_one("1uHz", "Hz", "1uHz");
    axis_one("0", "Hz", "0Hz");
    axis_one("1000THz", "Hz", "1000THz");
    /* seconds as svcd_time_format_exact, whichever way asked */
    axis_one("1000s", NULL, "1000s");
    axis_one("1.5us", "s", "1.5us");
    axis_one("1ms", "", "1ms");
    svcd_time t;
    if (!svcd_axis_parse("1ms", "Hz", &t) || !svcd_axis_parse("1kHz", "s", &t)
        || !svcd_axis_parse("1kHz", NULL, &t) || !svcd_axis_parse("1k", "Hz", &t)
        || !svcd_axis_parse("1.5kHz", "a unit far too long", &t))
        die("axis: a value in another unit was read");
    {
        /* a unit that cannot be one: printed as seconds */
        char buf[64];
        svcd_time_set(&t, 1, 0, 0);
        svcd_axis_format(&t, "far too long a unit, with spaces", buf, sizeof buf);
        if (strcmp(buf, "1s")) die("axis: a bad unit is not printed as seconds");
    }

    /* A SPICE store written before the axis section: the raw header's
     * first variable says (VACASK: "frequency notype") */
    char store[4096], err[512] = "";
    snprintf(store, sizeof store, "%s/old-ac.svcd", dir);
    svcd_nvcw_opts no;
    memset(&no, 0, sizeof no);
    no.unit_exp = -6;
    no.info = SVCD_SPICE_INFO "Title: x\nPlotname: AC Analysis\nFlags: complex\nNo. Variables: 1\n"
              "No. Points: 1\nVariables:\n\t0\tfrequency\tnotype\nBinary:\n";
    svcd_nvcw *w = svcd_nvcw_open(store, &no, err, sizeof err);
    if (!w) die(err);
    if (svcd_nvcw_scope(w, "module", "ac") < 0 || svcd_nvcw_real(w, "x", 0, NULL) < 0
        || svcd_nvcw_upscope(w) < 0 || svcd_nvcw_begin(w) < 0)
        die("axis: the old store");
    svcd_time_set(&t, 0, 0, 0);
    if (svcd_nvcw_close(w, &t, err, sizeof err)) die(err);
    svcd_store *st = svcd_store_open(store, err, sizeof err);
    if (!st) die(err);
    const char *an = NULL, *au = NULL;
    if (svcd_nvc_axis(st, &an, &au) != 1 || strcmp(an, "frequency") || strcmp(au, "Hz"))
        die("axis: an old SPICE AC store is not frequency (Hz)");
    svcd_store_close(st);

    /* a transient: time, and no section */
    snprintf(store, sizeof store, "%s/run.svcd", dir);
    if (!(st = svcd_store_open(store, err, sizeof err))) die(err);
    if (svcd_nvc_axis(st, &an, &au) != 0 || strcmp(an, "time") || strcmp(au, "s"))
        die("axis: a transient is not time (s)");
    svcd_store_close(st);

    /* an axis needs a name and a word for a unit */
    snprintf(store, sizeof store, "%s/bad-axis.svcd", dir);
    no.info = NULL;
    no.axis_name = "frequency";
    no.axis_unit = "H z";
    if ((w = svcd_nvcw_open(store, &no, err, sizeof err))) die("axis: a unit with a space taken");
    no.axis_unit = "s";
    if ((w = svcd_nvcw_open(store, &no, err, sizeof err))) die("axis: \"s\" taken as an axis unit");
    no.axis_name = NULL;
    no.axis_unit = "Hz";
    if ((w = svcd_nvcw_open(store, &no, err, sizeof err))) die("axis: a unit without a name taken");
    printf("axis: units ok\n");
}

static int killed(const char *dir, const char *rawpath)
{
    char store[4096], err[512] = "";
    snprintf(store, sizeof store, "%s/killed.svcd", dir);
    pid_t pid = fork();
    if (pid == 0) {
        svcd_spice_opts o = {header, NV, names, units, "tran1", 3e-6, 0, rawpath, 0};
        svcd_spice *s = svcd_spice_open(store, &o, err, sizeof err);
        if (!s) {
            fprintf(stderr, "spice_rt: %s\n", err);
            _exit(1);
        }
        double v[NV];
        for (int k = 0; k < NP; ++k) {
            point(k, v);
            if (svcd_spice_point(s, v)) _exit(1);
        }
        _exit(0); /* killed: no close */
    }
    int st;
    if (pid < 0 || waitpid(pid, &st, 0) != pid || !WIFEXITED(st) || WEXITSTATUS(st))
        die("the killed writer");
    char *raw;
    size_t rawlen;
    raw_of(NP - 1, &raw, &rawlen);
    FILE *f = fopen(rawpath, "rb");
    if (!f) die("no raw file after the writer was killed");
    char *back = (char *)malloc(rawlen + 1);
    size_t n = fread(back, 1, rawlen + 1, f);
    fclose(f);
    if (n != rawlen || memcmp(back, raw, rawlen)) {
        fprintf(stderr, "spice_rt: killed: the raw file differs (%zu bytes, want %zu)\n", n, rawlen);
        return 1;
    }
    printf("killed: %s, %d points, identical\n", rawpath, NP - 1);
    free(back);
    free(raw);
    return 0;
}

int main(int argc, char **argv)
{
    if (argc < 2) die("usage: spice_rt DIR [link RAW | kill RAW]");
    if (argc >= 4 && !strcmp(argv[2], "kill")) return killed(argv[1], argv[3]);
    char store[4096], err[512] = "";
    snprintf(store, sizeof store, "%s/run.svcd", argv[1]);

    svcd_spice_opts o = {header, NV, names, units, "tran1", 3e-6, 0, NULL, 0};
    svcd_spice *s = svcd_spice_open(store, &o, err, sizeof err);
    if (!s) die(err);

    /* the raw file the simulator would have written */
    char *raw;
    size_t rawlen;
    FILE *want = open_memstream(&raw, &rawlen);
    char hdr[sizeof header + 32];
    {
        const char *m = strstr(header, SVCD_SPICE_POINTS);
        /* the count in the field of the marker and the 8 spaces after it */
        snprintf(hdr, sizeof hdr, "%.*s%-16d%s", (int)(m - header), header, NP,
                 m + strlen(SVCD_SPICE_POINTS) + 8);
        fputs(hdr, want);
    }
    double v[NV];
    for (int k = 0; k < NP; ++k) {
        point(k, v);
        fwrite(v, sizeof(double), NV, want);
        if (svcd_spice_point(s, v)) die("svcd_spice_point");
    }
    fclose(want);
    if (svcd_spice_points(s) != NP) die("svcd_spice_points");
    if (svcd_spice_close(s, err, sizeof err)) die(err);
    if (!svcd_spice_is_run(store)) die("not seen as a SPICE run");

    char *got;
    size_t gotlen;
    if (svcd_spice_raw_mem(store, &got, &gotlen, NULL, err, sizeof err)) die(err);
    if (gotlen != rawlen || memcmp(got, raw, rawlen)) {
        size_t i = 0;
        while (i < gotlen && i < rawlen && got[i] == raw[i]) ++i;
        fprintf(stderr, "spice_rt: raw file differs at byte %zu (%zu vs %zu bytes)\n", i, gotlen,
                rawlen);
        return 1;
    }
    printf("raw: %zu bytes, %d points, identical\n", gotlen, NP);

    /* between points 10 and 11: the straight line (by the store's times) */
    {
        svcd_store *st = svcd_store_open(store, err, sizeof err);
        if (!st) die(err);
        double a[NV], b[NV];
        point(10, a);
        point(11, b);
        /* a third of the way, in attoseconds */
        uint64_t ta = (uint64_t)(a[0] * 1e18 + 0.5), tb = (uint64_t)(b[0] * 1e18 + 0.5);
        uint64_t tm = ta + (tb - ta) / 3;
        svcd_time t;
        svcd_time_set(&t, tm, 0, -18);
        found = 0;
        if (svcd_nvc_reals_at(st, &t, NULL, 0, on_event, NULL, err, sizeof err) < 0) die(err);
        int checked = 0;
        if (found) {
            const double f = (double)(tm - ta) / (double)(tb - ta);
            const double line = a[1] + (b[1] - a[1]) * f;
            const double at = svcd_analog_eval(vout.level, vout.slope,
                                               (vout.flags & SVCD_NVC_EV_SLOPE) != 0, &t,
                                               &vout.t_event);
            if (fabs(at - line) > 1e-12 * (fabs(line) + 1e-3)) {
                fprintf(stderr, "spice_rt: v(out) between points %.17g, the line %.17g\n", at,
                        line);
                return 1;
            }
            checked = 1;
        }
        if (!checked) die("v(out) not found between points");
        svcd_store_close(st);
        printf("between points: on the line\n");
    }

    sweep(argv[1]);
    ac(argv[1]);
    axis_units(argv[1]);
    empty(argv[1]);

    if (argc >= 4 && !strcmp(argv[2], "link")) {
        const char *how = NULL;
        if (svcd_spice_link_raw(store, argv[3], &how, err, sizeof err)) die(err);
        FILE *f = fopen(argv[3], "rb");
        if (!f) die("cannot read the linked raw file");
        char *back = (char *)malloc(rawlen + 1);
        size_t n = fread(back, 1, rawlen + 1, f);
        fclose(f);
        if (n != rawlen || memcmp(back, raw, rawlen)) die("the linked raw file differs");
        printf("%s: %s, identical\n", argv[3], how);
        free(back);
    }
    free(raw);
    free(got);
    return 0;
}
