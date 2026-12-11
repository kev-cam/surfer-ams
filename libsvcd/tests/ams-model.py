#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-3.0-or-later
"""A second witness for the analog goldens.

The seven cases of tests/ams_gen.c, worked out again here from their
definitions: what each variable is given at each step, what a low-precision
variable stores, when a selected-out variable stops and starts being
recorded, which events a reader passes on (a level given again is a repeat,
a slope given again is not), and the value of an event at a time (the
evaluation rule: an integer difference of times made canonical, then a
divide, a multiply and an add in binary64).  No line of the C library is
used.  What comes out must be tests/golden/ams-CASE.events and, at the
times of tests/golden/ams-CASE.eval, its lines.

    tests/ams-model.py tests/golden      exit 0 if every case agrees

Python floats are IEEE binary64 without fused operations, and int -> float
rounds to nearest even, which is all the rule needs.
"""
import struct, sys
from fractions import Fraction

def bits(x): return struct.unpack('<Q', struct.pack('<d', x))[0]
def frombits(b): return struct.unpack('<d', struct.pack('<Q', b))[0]
def isnan(b): return (b & 0x7fffffffffffffff) > 0x7ff0000000000000
def g17(b):
    if isnan(b): return 'nan'
    return '%.17g' % frombits(b)

def canon(count, exp):
    if count == 0: return (0, 0)
    while exp < 0 and count % 10 == 0:
        count //= 10; exp += 1
    return (count, exp)
def instant(t): return Fraction(t[0]) * Fraction(10) ** t[1]

def dt_seconds(t, te):
    e = min(t[1], te[1])
    n = t[0] * 10 ** (t[1] - e) - te[0] * 10 ** (te[1] - e)
    if n <= 0: return None
    while e < 0 and n % 10 == 0:
        n //= 10; e += 1
    return float(n) / float(10 ** (-e))      # int -> float: round to nearest even

def ev(level, slope, t, te):
    """level, slope: floats"""
    d = dt_seconds(t, te)
    if d is None: return level
    p = slope * d
    return level + p

def narrow32(b):
    """bits of a double -> bits of the widened binary32 a low-precision variable stores"""
    if isnan(b): return 0x7ff8000000000000
    x = frombits(b)
    try:
        f = struct.unpack('<f', struct.pack('<f', x))[0]
    except OverflowError:
        f = float('inf') if x > 0 else float('-inf')
    return bits(f)

class Var:
    def __init__(s, name, kind, lowprec=False, unit=None, width=0):
        s.name, s.kind, s.lowprec, s.unit, s.width = name, kind, lowprec, unit, width
        s.on, s.off_due, s.pend, s.logoff, s.valued, s.state = True, False, None, False, False, None

class Model:
    def __init__(s, unit_exp):
        s.unit_exp = unit_exp; s.vars = []; s.steps = []; s.first_done = False
        s.cur = None; s.recs = None; s.reached = None
    def real(s, name, lowprec=False, unit=None):
        s.vars.append(Var(name, 'real', lowprec, unit)); return len(s.vars) - 1
    def wire(s, name, width):
        s.vars.append(Var(name, 'bits', width=width)); return len(s.vars) - 1
    def time(s, t):
        s.cur = t; s.recs = []
    def _val(s, v, state):
        var = s.vars[v]; var.state = state; var.valued = True
        if var.on:
            s.recs.append(('val', v, state)); var.logoff = False
    def slope(s, v, level, slope):
        lb, sb = bits(level), bits(slope)
        if s.vars[v].lowprec: lb, sb = narrow32(lb), narrow32(sb)
        if sb == 0: s._val(v, ('L', lb))
        else: s._val(v, ('S', lb, sb, s.cur))
    def level(s, v, level): s.slope(v, level, 0.0)
    def bits(s, v, x): s._val(v, ('B', x & ((1 << s.vars[v].width) - 1)))
    def select(s, v, on):
        var = s.vars[v]
        if not on:
            if var.on: var.off_due = True
            return
        if var.off_due: var.off_due = False; return
        if var.on: return
        var.on = True; var.pend = None
        if not var.valued: return
        s.recs.append(('val', v, var.state)); var.logoff = False
    def end_step(s):
        for i, var in enumerate(s.vars):
            due = (var.pend is not None and instant(s.cur) > instant(var.pend)) or \
                  (not s.first_done and not var.valued and not var.logoff)
            if due:
                var.pend = None
                if not var.logoff:
                    s.recs.append(('off', i)); var.logoff = True
        for var in s.vars:
            if var.off_due:
                var.off_due = False; var.on = False; var.pend = s.cur
        s.first_done = True; s.reached = s.cur
        if s.recs:
            if s.steps and instant(s.steps[-1][0]) == instant(s.cur): s.steps[-1][1].extend(s.recs)
            else: s.steps.append((s.cur, list(s.recs)))
        s.recs = None

    # ---- what a reader passes on ----
    def token(s, i, x):
        w = s.vars[i].width
        return ('%d' % x) if w == 1 else 'b' + format(x, '0%db' % w)
    def line(s, i, st):
        h = i + 1
        if st == 'U': return 'U %d' % h
        if st[0] == 'B': return 'V %d %s' % (h, s.token(i, st[1]))
        if st[0] == 'L': return 'L %d %016x # %s' % (h, st[1], g17(st[1]))
        c = canon(*st[3])
        return 'S %d %016x %016x %d %d # %s %s' % (h, st[1], st[2], c[0], c[1], g17(st[1]), g17(st[2]))
    def events(s, t_end, reals_only=False):
        out = ['svcd-events 1', 'unit 1e%d' % s.unit_exp]
        for i, v in enumerate(s.vars):
            out.append('var %d %s %d %s top.%s' % (i + 1, 'real' if v.kind == 'real' else 'other',
                                                   1 if v.lowprec else 0, v.unit or '-', v.name))
        state = [None] * len(s.vars); off = [False] * len(s.vars); passed = [None] * len(s.vars)
        s.history = []      # (time, [state per var or 'U' or None])
        first = True
        for t, recs in s.steps:
            c = canon(*t)
            out.append('T %d %d %s' % (c[0], c[1], 'F' if first else 'S'))
            order = []
            for r in recs:
                if r[1] not in order: order.append(r[1])
                if r[0] == 'off': off[r[1]] = True
                else: state[r[1]] = r[2]; off[r[1]] = False
            if first: order = list(range(len(s.vars)))
            for i in order:
                now = 'U' if off[i] else state[i]
                if now is None: now = ('L', 0) if s.vars[i].kind == 'real' else ('B', 0)
                if not first and passed[i] == now: continue
                passed[i] = now
                out.append(s.line(i, now))
            first = False
            s.history.append((t, [('U' if off[i] else state[i]) for i in range(len(s.vars))]))
        if instant(t_end) != instant(s.steps[-1][0]):
            c = canon(*t_end); out.append('T %d %d E' % (c[0], c[1]))
        return out
    def eval_at(s, t):
        cur = None
        for st, states in s.history:
            if instant(st) <= instant(t): cur = states
        out = []
        if cur is None: return out
        for i, v in enumerate(s.vars):
            if v.kind != 'real': continue
            st = cur[i]
            if st == 'U': out.append('top.%s 7ff8000000000002 nan U' % v.name); continue
            if st[0] == 'L':
                out.append('top.%s %016x %s L' % (v.name, st[1], g17(st[1])))
            else:
                val = bits(ev(frombits(st[1]), frombits(st[2]), t, st[3]))
                c = canon(*st[3])
                out.append('top.%s %016x %s S %d %d' % (v.name, val, g17(val), c[0], c[1]))
        return out

def ramp():
    m = Model(-15); r = m.real('ramp', unit='V')
    for k in range(101):
        m.time((10 * k, -9))
        if k < 100: m.slope(r, 0.25 * k, 2.5e7)
        else: m.level(r, 25.0)
        m.end_step()
    return m, (1000, -9)

def tri():
    m = Model(-12); tr = m.real('tri', unit='V'); gate = m.wire('gate', 1); saw = m.real('saw')
    l, sl, tp = 0.0, 0.0, None
    for k in range(41):
        t = (k, -6)
        if k > 0:
            l = ev(l, sl, t, tp)
            if k % 8 == 5: l = l + 0.125
        sl = -1e6 if k & 1 else 1e6
        tp = t
        m.time(t); m.slope(tr, l, sl); m.bits(gate, k & 1); m.slope(saw, 0.0, 1e6); m.end_step()
        if k == 14:
            m.time((14500, -9)); m.end_step()
    return m, (50, -6)

def widths():
    m = Model(-9)
    f32 = m.real('f32'); f64 = m.real('f64'); mix = m.real('mix'); lp = m.real('lp', lowprec=True)
    special = m.real('special'); lps = m.real('lps', lowprec=True)
    for k in range(16):
        m.time((k, -9))
        if k == 8:
            m.level(f32, 100.0); m.slope(mix, 7.0, 3.0)
        m.level(f32, 0.5 * k); m.level(f64, 0.1 * k)
        if k & 1: m.slope(mix, 0.1 * k, 2.0)
        else: m.slope(mix, 0.5 * k, 0.1)
        m.level(lp, 0.1 * k)
        if k == 0: m.level(special, frombits(0x7ff8000000abcdef))
        elif k == 1: m.level(special, frombits(0x7ff0000000000000))
        elif k == 2: m.level(special, frombits(0x8000000000000000))
        elif k == 3: m.slope(special, 1.0, frombits(0x8000000000000000))
        elif k == 4: m.slope(special, 1.0, frombits(0x7ff80000deadbeef))
        elif k == 5: m.level(special, frombits(1))
        else: m.level(special, 1.0)
        if k == 0: m.slope(lps, 1.0, 1e-50)
        else: m.slope(lps, 1.0 + k, 0.1)
        m.end_step()
    return m, (15, -9)

def integ():
    m = Model(-15); x = m.real('x'); xk = 1.0
    for k in range(5000):
        t, tn = (k, -12), (k + 1, -12); u = 1000.0 + k
        m.time(t); m.slope(x, xk, u); m.end_step()
        xk = ev(xk, u, tn, t)
    return m, (4999, -12)

def burst():
    m = Model(-9); v = m.real('v', unit='V'); clk = m.wire('clk', 1); hold = m.real('hold')
    for j in range(5):
        m.time((j * 10**6, -9)); m.level(v, 0.5 * j); m.bits(clk, j & 1)
        if j == 0: m.slope(hold, 1.0, 0.5)
        m.end_step()
    for i in range(2000):
        m.time((4000001000000000 + 250 * i, -18))
        m.slope(v, 2.0 + 0.0625 * (i % 16), -1e12 if i & 1 else 1e12); m.bits(clk, (i // 100) & 1)
        m.end_step()
    m.time((5000000, -9)); m.level(v, 0.0); m.bits(clk, 0); m.end_step()
    m.time((6000000, -9)); m.level(v, 1.0); m.bits(clk, 1); m.end_step()
    return m, (6000000, -9)

def far():
    m = Model(-9); v = m.real('v')
    for i in range(10):
        m.time((10**21 + i, -21)); m.slope(v, 1.0, 1e15); m.end_step()
    return m, (10**21 + 9, -21)

def select():
    m = Model(-9); a = m.real('a'); b = m.real('b'); d = m.wire('d', 8); c = m.real('c')
    for k in range(20):
        m.time((10 * k, -9))
        if not k & 1: m.slope(a, float(k), 1e8)
        m.level(b, 0.5 * k); m.bits(d, k)
        if k == 0: m.level(c, 2.5)
        if k == 3: m.select(c, 0)
        if k == 4: m.select(c, 1)
        if k == 6: m.select(a, 0); m.select(b, 0); m.select(c, 0)
        if k == 13: m.select(a, 1); m.select(b, 1); m.select(c, 1)
        if k == 15: m.select(b, 0)
        m.end_step()
        if k == 17:
            m.time((170, -9)); m.select(b, 1); m.end_step()
    return m, (190, -9)

UNITS = {'s': 0, 'ms': -3, 'us': -6, 'ns': -9, 'ps': -12, 'fs': -15, 'as': -18, 'zs': -21}
def parse_time(s):
    i = len(s)
    while s[i - 1].isalpha(): i -= 1
    num, unit = s[:i], s[i:]
    frac = len(num.split('.')[1]) if '.' in num else 0
    return (int(num.replace('.', '')), UNITS[unit] - frac)

def main(golden):
    bad = 0
    for name, fn in (('ramp', ramp), ('tri', tri), ('widths', widths), ('integ', integ),
                     ('burst', burst), ('far', far), ('select', select)):
        m, t_end = fn()
        want = m.events(t_end)
        got = open('%s/ams-%s.events' % (golden, name)).read().split('\n')[:-1]
        ok = want == got
        if not ok:
            for i, (x, y) in enumerate(zip(want, got)):
                if x != y:
                    print('  first difference at line %d:\n   model  %s\n   golden %s' % (i + 1, x, y)); break
            else: print('  lengths differ: model %d, golden %d' % (len(want), len(got)))
        # the .eval golden
        text = open('%s/ams-%s.eval' % (golden, name)).read().split('\n')[:-1]
        mine = []; ntimes = 0
        for ln in text:
            if ln.startswith('@ '):
                ntimes += 1
                mine.append(ln); mine.extend(m.eval_at(parse_time(ln[2:])))
        ok2 = mine == text
        if not ok2:
            for i, (x, y) in enumerate(zip(mine, text)):
                if x != y:
                    print('  eval: first difference at line %d:\n   model  %s\n   golden %s' % (i + 1, x, y)); break
            else: print('  eval: lengths differ: model %d, golden %d' % (len(mine), len(text)))
        print('%-7s events %s (%d lines), eval %s (%d times)' % (name, 'same' if ok else 'DIFFER', len(got),
                                                                  'same' if ok2 else 'DIFFER', ntimes))
        bad += (not ok) + (not ok2)
    return 1 if bad else 0

if __name__ == '__main__':
    sys.exit(main(sys.argv[1]))
