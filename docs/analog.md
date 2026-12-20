# Analog Signal Rendering System

This document describes the analog signal visualization system implemented in Surfer, covering both user-facing features and internal implementation details.

## Feature Description

Analog rendering mode displays numeric signals as continuous waveforms rather than discrete digital transitions.
Analog visualization is particularly valuable when the **numeric magnitude** of a multi-bit signal carries meaning beyond its binary representation. Common use cases include:

- **Data converters**: ADC outputs, DAC inputs, and sigma-delta modulators—visualize quantization behavior, missing codes, and reconstructed signal envelopes
- **DSP pipelines**: Filter responses (FIR/IIR/CIC), FFT magnitudes, CORDIC outputs, and fixed-point arithmetic showing overflows and saturation
- **FIFO fill levels, Scoreboard queues**: Watermark signals and buffer occupancy, outstanding transaction counts.
- **Event counters**: Packet counts, error tallies, and performance metrics over time.

### Enabling Analog Mode

Right-click on a variable in the waveform view and select the analog rendering style from the context menu. Available options:

- **Off** - Standard digital rendering (default)
- **Step (Viewport)** - Step-function rendering with Y-axis scaled to visible range
- **Step (Global)** - Step-function rendering with Y-axis scaled to entire signal range
- **Interpolated (Viewport)** - Linear interpolation between values, Y-axis scaled to visible range
- **Interpolated (Global)** - Linear interpolation between values, Y-axis scaled to entire signal range

Note: The Analog submenu is only shown for waveforms loaded via the wellen backend (VCD/FST/GHW). It is hidden for other backends, such as CXXRTL live simulations and transaction/FTR sources.

When a variable is switched to analog rendering, Surfer applies a default row-height multiplier from the configuration key `layout.analog_waveform_multiplier` (default: `4`).
You can still override the row height per item afterwards using the item height controls.

A real signal of a Super-VCD store whose values move between its events (a signal with level + slope events) is added as an analog row (Step, Viewport) of that height: a row of texts cannot show it.
The slopes are drawn as the lines they are in either style; in Step a level is held until the next event, which is what the store says of it.
This is decided when the values of the added variable are loaded, and it is only a default: switch it **Off** or to another style as for any row, and a saved state keeps the rows as they were saved.
Reals of levels only and all other signals are added as before.
A real signal of a store that has only levels so far (a run followed from its start, where a signal has just its initial level) is a row of texts until its first slope arrives; the row becomes an analog one then, unless you have chosen a style for it, or **Off**, in the meantime.

### The scale

A row at least twice as high as a line of text has a scale at its right edge: ticks at multiples of 1, 2 or 5 times a power of ten, each with a faint line across the row, as many as fit with room for their labels (up to seven).
The ticks follow the selected scaling mode:
- In Viewport mode: the visible range
- In Global mode: the overall signal range

The labels of a scale are written alike, with the decimals that tell one tick from the next (`0.0 V`, `0.2 V`, ... ; `1.000000` to `1.000015`).
Where the waveform has a physical unit for the signal (a Super-VCD store can), the labels end with it, all in the one SI prefix that suits the largest (`0 V`, `100 mV`, `200 mV`); zero has the unit as it is.
Without a unit, values from 0.001 to 9999 are written out and others have one exponent for the scale (`1e4`, `2e4`).

A lower row, or one where not two ticks fit, has the two ends of its range as labels instead: in one label (`[0.00, 10.63] V`) where the row is too low for two.
These have two decimals where that says both bounds exactly. Otherwise they have as many as it takes to read a tenth of the range shown (`1.000000` and `1.000017`, not `1.00` twice), each bound rounded as a decimal number.
Values of 10000 and more, or below 0.001, are written with an exponent (`6.55e4`), or with the SI prefix of the signal's unit (`2.50 μA`, `-1.00 GV`).

### Data points

*Data points* in the row's *Analog* menu, or `item_set_analog_points on`, puts a dot at each sample of the signal: where a solver took its time steps, or where an event changed a slope.
The dots are drawn only where the samples in view are at least 4 pixels apart on average; zoom in to see them.
`item_set_analog_points off` takes them away.

### Reading against markers

With markers placed, hovering over the value of an analog row (Voltage view) shows the row's value at the cursor and at each marker, the difference (cursor minus marker), and the slope between them per second.
The values are those the row draws: in Interpolated style, on the line between two samples.
Hovering over a marker's own value (its time from the cursor, `Δ`) shows that time with 1/Δt, the frequency of a period that long.

### Views: voltage, logic, stat-sim

A waveform stores a real signal one way only, as levels and level + slope
events (piecewise-linear).  How a row shows it is chosen per row, under
*Analog → View* in the row's menu or with `item_set_analog_view`:

- **Voltage**: the line itself (the default).
- **Logic (0/1)**: 0 at or below a low threshold, 1 at or above a high one,
  x between.  The edges are where the line crosses the thresholds, which on
  a ramp is between its events.  A signal that crosses and comes back
  inside one pixel still gets an edge, so a glitch never disappears when
  zoomed out.  The thresholds are 30 % and 70 % of the signal's range
  unless set with `item_set_logic_thresholds LOW HIGH` (or one `LEVEL`;
  `auto` to go back).  The row is a normal logic row's height.
- **Stat-sim (p0/p1/px)**: for a field `p0`, `p1` or `px` of a record that
  has all three (stat-sim's `prob_load`, as nvc dumps it).  The three
  probabilities are stacked per pixel: p1 filled from the bottom in the
  row's colour, px above it in the colour of undefined values, p0 faint at
  the top.  The line is at p1 + px/2: high for a clean 1, low for a clean
  0, in the middle for invalid data.  Pixels where the data is not stable,
  on a ramp or with px above 0, are shaded amber.  A clock edge inside such
  a span samples data that is changing or invalid: a timing hazard.  The
  other two fields are loaded when the view is chosen; they need not be
  rows themselves.

Nothing about the view is written into the waveform: one dump of nvc,
Xyce or VACASK can be looked at all three ways.

### Anti-Aliasing Behavior

When zoomed out such that multiple signal transitions occur within a single pixel, the renderer displays a vertical bar spanning the true min/max range for that pixel.
This ensures no peaks or troughs are visually lost due to aliasing—a critical feature when:
- Viewing long simulations at overview zoom levels
- Identifying glitches or outliers that would otherwise be invisible
- Verifying that a signal stays within expected bounds across the entire simulation

### Translator Compatibility

Analog mode works with any translator that produces numeric output:
- Unsigned/Signed: Direct integer interpretation
- Hex/Binary: Parsed as integers for plotting
- Float (IEEE 754, bfloat16, fp8 etc.)
- Custom translators: Any translator returning numeric strings

Non-numeric values are rendered as highlighted regions rather than plotted points:
- **X (undefined)**: Red highlighting
- **Z (high-impedance)**: Yellow highlighting

A span in which a signal was not recorded (a Super-VCD store whose run stopped recording the variable for a while) is not a value: the row is hatched in grey there, with no trace.

---

## Performance Considerations

- To improve performance, analog rendering is built on top of a cache that stores pre-computed signal ranges and min/max values.
- After the cache is built, analog rendering is effectively as fast as digital rendering; frames reuse cached data and pay only the per-frame draw cost.
- Translators implement `translate_numeric()` which returns f64 directly, avoiding string parsing overhead.

---

## CXXRTL Limitations

Analog rendering is not supported for CXXRTL live simulation connections due to architectural differences from file-based waveforms.
CXXRTL stores data in a `BTreeMap` structure, uses `VariableRef` identifiers, and fetches data remotely—requiring either memory-intensive
local snapshots or protocol changes for server-side range queries. Supporting CXXRTL analog would require a unified cache key type,
a custom signal accessor, version-based invalidation for live data, and updates across message types and renderers.

---

## Design Decisions / Developer Notes

### Signal Representation for Analog Rendering

Two complementary structures handle analog signals:

1. **`AnalogSignalCache`** (`analog_signal_cache.rs`): Pre-computed cache with a Range Min/Max Query structure for O(1) range queries, plus global signal bounds.

2. **`AnalogDrawingCommands`** (`drawing_canvas.rs`): Per-frame drawing instructions with viewport/global Y-axis bounds, clipping bounds, and a vector of draw commands.
  Pixel positions use f32 to support samples outside viewport (negative or beyond width) for correct edge interpolation.

Signal values are converted to f64 via translators. Non-finite values get special handling: undefined (X) and high-impedance (Z) are encoded as quiet NaNs with distinguishing payloads (`NAN_UNDEF`, `NAN_HIGHIMP`).
Infinity is treated like NaN. Range queries always return finite min/max values, with a flag indicating if non-finite values were present.
A span that was not recorded is a third payload (`NAN_UNRECORDED`), kept apart from the others: a range with such spans and no other non-finite value says so.

### Analog Cache Architecture

The cache system uses reference counting with `Arc<OnceLock<>>` for automatic lifecycle management.

**Per-Variable State** (`displayed_item.rs`): `AnalogVarState` contains render settings and an optional shared cache reference. `DisplayedVariable.analog` is `None` when disabled, `Some` when enabled. Multiple variables with the same signal+translator share the same cache via `Arc`.

**Cache Entry** (`analog_signal_cache.rs`): `AnalogCacheEntry` wraps the cache in `OnceLock` (set by worker thread), stores the cache key and a generation number for staleness detection.

**Cache Key**: `(SignalId, String)` — the signal identity (handles aliases) and translator name (different translators produce different numeric interpretations).

**Generation-Based Invalidation**: `WaveData.cache_generation` is incremented on waveform reload. Caches with mismatched generation are considered stale and rebuilt.

**Automatic Cleanup**: When analog mode is disabled (`analog = None`), the `Arc` is dropped. The cache is freed when its reference count reaches zero. No explicit sweep or garbage collection required.

### Async Cache Building

Cache construction runs on background threads to prevent UI blocking:

**Flow:**
1. Draw command generation checks for valid cache (exists and generation matches)
2. If missing/stale, returns `Message::BuildAnalogCache { display_id, cache_key }`
3. Handler scans displayed items for existing shareable entry with same cache key, or creates new `Arc<AnalogCacheEntry>`
4. Worker thread spawned with Arc clone, builds RMQ structure
5. On completion, sends `Message::AnalogCacheBuilt { entry: Arc, result }`
6. Handler calls `entry.set(cache)` — no lookup needed since Arc is passed directly
7. Next frame uses the ready cache (all variables sharing the Arc benefit immediately)

**Thread Safety**: `OnceLock` provides lock-free reads (`get()`) and safe concurrent writes (`set()`). `SignalAccessor` holds `Arc<Signal>` and `Arc<TimeTable>` for zero-copy transfer to workers.

**Undo/Redo Compatibility**: `AnalogVarState::clone()` intentionally sets `cache: None` to avoid holding strong references in the undo/redo stack. Caches are rebuilt on demand when state is restored.

### Drawing Command Generation

The `CommandBuilder` struct in `analog_renderer.rs` generates minimal draw instructions using a hybrid approach that combines pixel-by-pixel iteration (for correct Range commands in dense regions) with signal-centric positioning (for correct interpolation at viewport edges).

**Algorithm:** Query sample before viewport for left-edge interpolation. Iterate pixels: for each pixel's time range, emit Flat if signal is constant (with jump-ahead optimization), or Range if multiple transitions occur. Query sample after viewport for right-edge interpolation. Finalize by flushing pending commands.

**Command Types:**
- `Flat`: Constant value spanning pixels, stores start/end positions and values (f32 positions can extend beyond viewport for edge interpolation)
- `Range`: Pixel with multiple transitions, stores position and min/max values for anti-aliased vertical bar

**Why Hybrid Approach**: The algorithm must handle two distinct scenarios:
- **Dense regions** (many transitions per pixel): Requires pixel-by-pixel iteration to correctly detect and emit Range commands for anti-aliasing
- **Sparse regions** (few transitions): Requires signal-centric positioning to correctly interpolate at viewport boundaries

A purely signal-centric approach would skip over pixels needing Range commands. A purely pixel-centric approach would not include samples outside the viewport needed for edge interpolation.

**Jump-Ahead Optimization**: When a flat region is detected, the algorithm computes the pixel position of `next_change` and skips directly there, avoiding per-pixel iteration over constant regions.

**Viewport Edge Interpolation**: For interpolated rendering mode, the algorithm includes:
- The sample BEFORE the viewport (may have negative pixel position) for left-edge interpolation
- The sample AFTER the viewport (may have pixel > view_width) for right-edge interpolation

This ensures diagonal interpolation lines are drawn correctly even when the actual sample points are outside the visible viewport.

**Viewport Min/Max Tracking**: As commands are generated, viewport bounds are accumulated for Y-axis scaling in Viewport mode.
