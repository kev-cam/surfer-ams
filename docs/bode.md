# Bode plots and loop gain

Surfer's spectrum pane plots the results of SPICE frequency-domain analyses (AC, noise,
harmonic balance, VACASK's periodic AC) and the ratios of their columns. As a Bode plot it
shows gain and phase against one log-frequency axis, and it can read a loop gain's phase and
gain margins off the curve. This page shows how, step by step. The commands are listed in
[Commands](./commands/README.md#frequency-tables).

![The loop gain of a three-pole feedback loop with its margins](images/bode-loop-margins.png)

## Opening a result

The pane is at the bottom of the window. Open it with **View → Toggle spectrum pane**, then
**Add… → Frequency table…** and pick the file. Any `spectrum_` command opens it too, so a
result can be shown from the command line without a waveform loaded:

```bash
surfer -C 'spectrum_table_add ac1.raw'
```

Surfer reads:

- SPICE3 raw files, binary or ASCII, from VACASK, Xyce (`-r`) and ngspice: AC and noise
  sweeps, harmonic balance spectra, VACASK's `pac` and `hbac` results. A VACASK or Xyce run
  that wrote a Super-VCD store (`NAME.svcd` with `NAME.raw` a link into svcdfs) is read through
  the store.
- Xyce `.prn` files with a `FREQ` column (`.FD.prn`, `.NOISE.prn`, `.HB.FD.prn`).

A table loads with nothing shown. **Add…** lists the loaded tables; each table's submenu lists
its columns (hover over one to see whether it is complex, its unit, and whether it is a noise
density). Click a column to plot it. The command is
`spectrum_column_add FILE COLUMN`.

VACASK names the sidebands of a periodic analysis `node;h` (`out;0`, `out;-1`). Since `;`
separates Surfer's commands, write them `out[0]`, `out[-1]` in a command; the menus show the
real names.

To take a curve out, click **×** in front of it in the list above the plot. To unload a table,
use **Remove the table** in its submenu.

## The Bode view

The drop-down next to **margins** chooses what the y axis shows:

| Choice | Shows |
|---|---|
| power | \|X\|² in the pane's scale (dB, dBm or magnitude); dB is 20 log₁₀\|X\| for an amplitude |
| phase | the phase of complex columns in degrees, unwrapped along the sweep |
| Bode | gain in dB above, phase in degrees below, against a shared log-frequency axis |

In the Bode view the two plots move together: zooming or dragging one moves the other, and
the hover readout follows across both. The command is `spectrum_y bode`.

Noise columns are power spectral densities (V²/Hz) and are plotted as such (10 log₁₀); they
have no phase.

## Transfer functions: ratios of columns

The quantity you want is often a ratio: output over input, or a loop gain. In **Add…**, a
table's submenu has **Ratio…**. Pick the numerator Y (the entry `Y / …`), then the
denominator X. There are two buttons for each X:

- **`Y/X`**, a transfer function such as `out/in`;
- **`-Y/X`**, the loop gain measured across an injection source (below).

Or, from the command line:

```text
spectrum_ratio_add ac1.raw out in
spectrum_ratio_add pac1.raw -out[0] x[0]
```

A ratio is computed point by point from the complex values, so the excitation's magnitude and
phase cancel. Both columns must come from the same plot of the same file. A noise density has
no ratio.

## Loop gain and stability margins

### Measuring the loop gain in the simulator

Middlebrook's voltage injection measures a loop's gain without opening it. Put a voltage
source in series with the loop, 0 V DC, carrying the AC (or PAC) excitation:

```text
vinj (x out) vsource dc=0 mag=1
```

Choose a place where the impedance on the driving side (here an amplifier's or converter's
output, low) is much lower than on the receiving side (a divider's or compensator's input,
high). The loop is then driven at `x` and comes back at `out`, and the loop gain is

> T = −V(out) / V(x)

which is the `-out/x` ratio in Surfer. The minus sign is the loop's own inversion: with
negative feedback the signal comes back as −T times what was sent.

### Reading the margins

Switch on **margins** (it appears in the Bode view; `spectrum_margins on` also switches to the
Bode view). Each curve is then read as a loop gain:

- the **phase margin**, 180° plus the phase where the gain crosses 0 dB;
- the **gain margin**, minus the gain where the phase crosses −180° (or −180° ± 360°·k).

The line above the plot reads them out, for example

```text
-o/f (loop1.raw)  0 dB at 784.2 kHz, phase margin 47.5°; -180° at 3.164 MHz, gain margin 20.8 dB
```

The plots show them as bars: the gain margin in the gain plot, from 0 dB down to the curve at
the −180° frequency; the phase margin in the phase plot, from the −180° level up to the curve
at the crossover. The 0 dB and −180° levels are drawn dashed. If the phase never reaches
−180°, the readout says so ("the phase does not reach -180°") and there is no gain margin.
A curve that crosses several times has a bar at every crossing, and the readout gives the
first with "(+N more)".

The crossings are found between the sweep's points, linear in log f, so the readout is
only as good as the sweep. Ten points a decade is enough for a smooth loop. The picture at
the top is `examples/spice/vacask/loop.sim`, a three-pole loop whose exact answer is 784.4 kHz /
47.48° and 3.164 MHz / 20.84 dB; at 20 points a decade the readout is 784.2 kHz / 47.5°.

### Reading values with the marks

Click the plot to put mark **A** at that frequency; shift-click or right-click for **B**. In
the Bode view a mark reads both gain and phase. With both set, the pane shows Δf and the
frequency ratio, the gain difference in dB and in dB per decade, and the phase difference. **× marks** removes them. The
command is `spectrum_mark A 5k`.

## Example: a switching converter's loop gain

An AC analysis cannot linearize a switching converter: it has no DC operating point, only a
periodic one. VACASK's `pss` + `pac method="td"` linearizes around the periodic steady state
(see VACASK's guide `docs/guide-switching-small-signal.md` and `demo/buck`). The closed-loop
buck in `demo/buck/loop.sim` has `vinj` between the output `out` and the compensator's input
`x`; its PAC result is in `examples/spice/vacask/buck_loop_pac1.raw`:

```bash
surfer -C 'spectrum_ratio_add buck_loop_pac1.raw -out[0] x[0]; spectrum_margins on; spectrum_mark A 5k'
```

![The loop gain of a closed-loop buck converter](images/bode-buck-loop.png)

The loop crosses 0 dB at 18.41 kHz with 74.0° of phase margin, and its phase never reaches
−180° below half the switching frequency. Mark A reads the loop gain at the LC resonance:
17.29 dB, −56.3°.

## Saving the view

A state file (**File → Save state**) keeps the pane: the tables, the columns and ratios
plotted, the y-axis choice, log f, and whether margins are shown. Loading it reloads the
tables from their files, so a re-run simulation shows its new results.

## Commands

| Command | Does |
|---|---|
| `spectrum_table_add FILE` | load a table (again, if loaded), open the pane |
| `spectrum_table_remove FILE` | unload a table and its curves |
| `spectrum_column_add FILE COLUMN [PLOT]` | plot a column |
| `spectrum_column_remove FILE COLUMN [PLOT]` | take it out |
| `spectrum_ratio_add FILE [-]Y X [PLOT]` | plot Y/X, or −Y/X |
| `spectrum_ratio_remove FILE [-]Y X [PLOT]` | take it out |
| `spectrum_y power\|phase\|bode` | what the y axis shows |
| `spectrum_log_f on\|off` | log frequency axis (outside the Bode view) |
| `spectrum_margins on\|off` | read each Bode curve as a loop gain |
| `spectrum_mark A\|B FREQ [SERIES]`, `spectrum_mark A\|B off` | set or remove a mark |
| `spectrum_close` | close the pane |

PLOT numbers a file's plots from 1 when it has several (a sweep of sweeps); by default the
first plot with the column is used. More detail is in [Commands](./commands/README.md#frequency-tables).
