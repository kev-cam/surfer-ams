# libsvcd: known bugs

Open bugs, to fix later.  Remove an entry in the commit that fixes it.

## `svcd info` shows a sweep's end as 999999999999.999mHz instead of 1GHz

Found 2026-12-21 (surfer-ams a9c2f113, VACASK 0.3.4-182-ge670b50).

A VACASK AC sweep `from=1k to=1e9 mode="dec" points=10` gives:

    $ svcd info ac1.svcd
    ...
    unit      1 uHz
    frequency 1000000000 .. 999999999999999  (1kHz .. 999999999999.999mHz)

Expected: `(1kHz .. 1GHz)`.  Surfer's spectrum pane shows the axis
correctly (it ends at 1 GHz).

Cause: the sweep's last point in VACASK's raw file is 999999999.99999928
Hz, not 1e9 (rounding in its log steps).  The store's grid is 1 uHz
(`svcd_spice_open`, exp -6 for an axis in Hz).  The point is
999999999999999.25 uHz, and its nearest tick (`point_time` in
`src/svcd_spice.c` rounds to nearest) is 999999999999999 uHz.  (The exact double is kept in
the record.)  `svcd_axis_format` prints a value exactly, in the largest
unit in which it has at most 3 decimals (`include/svcd.h`).  For that
tick that unit is mHz.  So each step behaves as specified, and the
result still misleads.

Ways to fix (either; both would be best):

- libsvcd, `svcd info`'s range in brackets: print the ends rounded to a
  few significant digits (`%g`-like, "1GHz"), and keep the exact ticks in
  the numbers before them.  Other exact uses of `svcd_axis_format`
  (`eval`, `diff` times) stay as they are.
- VACASK: make the last point of a log sweep exactly `to` (and the
  decades exact).  This would also help raw-file readers that compare
  frequencies.

Reproduce: the netlist below, `vacask rc.sim`, then `svcd info ac1.svcd`.

    RC low-pass

    ground 0

    load "resistor.osdi"
    load "capacitor.osdi"

    model resistor resistor
    model capacitor capacitor
    model vsource vsource

    v1 (in 0) vsource dc=0 mag=1
    r1 (in out) resistor r=1k
    c1 (out 0) capacitor c=100p

    control
      analysis ac1 ac from=1k to=1e9 mode="dec" points=10
    endc
