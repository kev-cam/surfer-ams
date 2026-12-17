#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-3.0-or-later
# SPDX-FileCopyrightText: 2026 D. Kevin Cameron
"""Raw files of other simulators' dialects, made of a SPICE3 binary one
(svcd export-raw's), for tests/run-import.sh:

  rawgen.py ascii IN OUT              SPICE3 text ("Values:"), same header
  rawgen.py lt MODE IN OUT EXPECT     LTspice's: the header in UTF-16LE;
                                      MODE float (float32 values, the time a
                                      double, every 5th point's time negated
                                      as LTspice marks it), double, fastaccess
                                      (float, by column); complex input: doubles.
                                      EXPECT: what a reader of it should get
                                      (rawgen.py dump's form)
  rawgen.py cut IN OUT K              IN with K points and half of the next
  rawgen.py dump RAW [K]              the points (first K) as text: one line
                                      each, every value exactly (repr)
"""
import struct
import sys


def parse(path):
    data = open(path, "rb").read()
    end = data.index(b"Binary:\n") + len(b"Binary:\n")
    header = data[:end].decode()
    lines = header.split("\n")
    get = lambda k: next(l.split(":", 1)[1].strip() for l in lines if l.startswith(k))
    nvars = int(get("No. Variables:"))
    npoints = int(get("No. Points:"))
    complex_ = "complex" in get("Flags:")
    per = 2 * nvars if complex_ else nvars
    rows = [struct.unpack_from("<%dd" % per, data, end + 8 * per * k) for k in range(npoints)]
    vi = lines.index("Variables:")
    variables = [l.split("\t")[1:] for l in lines[vi + 1 : vi + 1 + nvars]]
    return header, lines, nvars, complex_, rows, variables, end, data


def fmt(rows):
    return "".join(" ".join(repr(v) for v in r) + "\n" for r in rows)


def main(argv):
    cmd = argv[1]
    if cmd == "dump":
        rows = parse(argv[2])[4]
        if len(argv) > 3:
            rows = rows[: int(argv[3])]
        sys.stdout.write(fmt(rows))
    elif cmd == "ascii":
        header, lines, nvars, complex_, rows, _, _, _ = parse(argv[2])
        out = [header.replace("Binary:\n", "Values:\n")]
        for k, r in enumerate(rows):
            vals = (
                ["%r,%r" % (r[2 * i], r[2 * i + 1]) for i in range(nvars)]
                if complex_
                else [repr(v) for v in r]
            )
            out.append("%d\t%s\n" % (k, vals[0]) + "".join("\t%s\n" % v for v in vals[1:]))
        open(argv[3], "w").write("".join(out))
    elif cmd == "cut":
        header, lines, nvars, complex_, rows, _, end, data = parse(argv[2])
        k = int(argv[4])
        row = 8 * (2 * nvars if complex_ else nvars)
        open(argv[3], "wb").write(data[: end + k * row + row // 2])
    elif cmd == "lt":
        mode, src, dst, expect = argv[2:6]
        header, lines, nvars, complex_, rows, variables, _, _ = parse(src)
        flags = ("complex" if complex_ else "real") + " forward"
        if mode == "double":
            flags += " double"
        if mode == "fastaccess":
            flags += " fastaccess"
        plotname = next(l for l in lines if l.startswith("Plotname:"))
        text = (
            "Title: * rawgen.py\n"
            "Date: Thu Dec 17 12:00:00 2026\n"
            + plotname + "\n"
            "Flags: " + flags + "\n"
            "No. Variables: %d\n"
            "No. Points: %d\n"
            "Offset:   0.0000000000000000e+000\n"
            "Command: Linear Technology Corporation LTspice XVII\n"
            "Variables:\n" % (nvars, len(rows))
        )
        for i, v in enumerate(variables):
            text += "\t%d\t%s\t%s\n" % (i, v[0], v[1])
        text += "Binary:\n"
        out = bytearray(text.encode("utf-16-le"))
        got = []

        def kind(i):
            if complex_:
                return "C"
            if mode == "double" or i == 0:
                return "d"
            return "f"

        def value(r, i):
            if complex_:
                return (r[2 * i], r[2 * i + 1])
            v = r[i]
            if kind(i) == "f":
                v = struct.unpack("<f", struct.pack("<f", v))[0]
            return v

        cols = []
        for k, r in enumerate(rows):
            vals = [value(r, i) for i in range(nvars)]
            row_out = []
            for i, v in enumerate(vals):
                if kind(i) == "C":
                    row_out.append(struct.pack("<dd", *v))
                elif kind(i) == "d":
                    # (LTspice's own mark: some points' times negative)
                    w = -v if i == 0 and not complex_ and k % 5 == 4 and v else v
                    row_out.append(struct.pack("<d", w))
                else:
                    row_out.append(struct.pack("<f", v))
            cols.append(row_out)
            got.append(tuple(x for v in vals for x in (v if complex_ else (v,))))
        if mode == "fastaccess":
            for i in range(nvars):
                for row_out in cols:
                    out += row_out[i]
        else:
            for row_out in cols:
                out += b"".join(row_out)
        open(dst, "wb").write(out)
        open(expect, "w").write(fmt(got))
    else:
        sys.exit(__doc__)


main(sys.argv)
