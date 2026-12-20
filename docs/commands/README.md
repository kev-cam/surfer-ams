# Commands

To execute a command, press space and type the command. There is fuzzy match support, so it is enough to type parts of the command name and it will display options that matches.

It is also possible to create a command file, extension `.sucl`, and run that. Running a command file can be done from within Surfer using the menu option in the File menu, through the toolbar button, or by typing the command ``run_command_file``. It can also be done using the ``--command-file`` argument when starting Surfer.

Not all commands are available unless a file is loaded. Also, some commands are not available in the WASM-build (browser/VS Code extension).

## Waveform/transaction loading and reloading

* ``load_file <FILE_NAME>``

    Load a file. Note that it works to load a waveform file from a command file.

    <div class="warning">In WASM-builds (web browser/VS Code plugin) it is not possible to open a file due to file access restrictions. Use <tt>load_url</tt>.</div>


* ``switch_file <FILE_NAME>``

    Load file, but keep waveform view.

* ``load_url <URL>``

    Load a URL.

* ``reload``

    Reload the current file. Does not work in a web browser.

* ``remove_unavailable``

    Remove variables that are not longer present in the reloaded/switched file.

## Add variable/transaction items

* ``scope_add <SCOPE_NAME>``, ``stream_add``, ``module_add``

    Add all variables in the specified scope to the waveform display. ``module_add`` is an alias for ``scope_add``.

* ``scope_add_recursive <SCOPE_NAME>``

    Add all variables in the specified scope and from all sub-scopes to the waveform display.

    <div class="warning">Adding large hierarchies with a large number of variables can freeze surfer for a significant amount of time.</div>

* ``scope_add_as_group <SCOPE_NAME>``

    Add all variables in the specified scope to the waveform display in a newly created group of the same name.

* ``scope_add_as_group_recursive <SCOPE_NAME>``

    Add all variables in the specified scope and all sub-scopes to the waveform display in a newly created groups nested.

    <div class="warning">Adding large hierarchies with a large number of variables can freeze surfer for a significant amount of time.</div>

* ``variable_add <FULL_VARIABLE_NAME>``, ``generator_add  <FULL_GENERATOR_NAME>``

    Add a variable/generator using the full path, including scopes/streams.

* ``scope_select <SCOPE_NAME>``, ``stream_select <STREAM_NAME>``

    Select a scope/stream to be active (shown in the side panel).

* ``scope_select_root``, ``stream_select_root``

    Deselect the active scope/stream (resets to the root).

* ``variable_add_from_scope <VARIABLE_NAME>``, ``generator_add_from_stream <GENERATOR_NAME>``

    Add variable/generator from currently selected scope/stream.

## Add other items

* ``divider_add [NAME]``

  Add a divider with the optional given name.

* ``timeline_add``

  Add a timeline row.

## Groups

* ``group_marked [NAME]``

    Group the currently selected items into a new group with the optional given name.

* ``group_dissolve``

  Remove the focused group, moving its contents to the parent level.

* ``group_fold_recursive``

  Collapse the focused group and all nested groups.

* ``group_unfold_recursive``

  Expand the focused group and all nested groups.

* ``group_fold_all``

  Collapse all groups.

* ``group_unfold_all``

  Expand all groups.

## Controlling item appearance

* ``item_focus <ITEM>``

  Set keyboard focus to the given item (referenced by its alphabetical index shown in the display).

* ``item_set_color <COLOR_NAME>``

  Set the foreground color of the focused item.

* ``item_set_background_color <COLOR_NAME>``

  Set the background color of the focused item.

* ``item_set_format <FORMAT_NAME>``

  Set the value display format of the focused item (e.g. ``hex``, ``binary``, ``decimal``, ``signed``).

* ``item_unset_color``

  Reset to default color.

* ``item_unset_background_color``

  Reset to default background color.

* ``item_unfocus``

  Remove focus from currently focused item.

* ``item_rename <NAME>``

  Rename the currently focused item.

* ``item_set_height <HEIGHT>``

  Set the height of the currently focused item.

* ``item_set_analog off | step | interpolated``

  Set the analog display mode of the currently focused item.

* ``item_set_analog_view voltage | logic | statsim | power``

  Show the selected real signals as a voltage (the line), as logic (0/1,
  x between the thresholds), as stat-sim probabilities (the fields p0, p1
  and px of the record the signal is a field of, with the spans where the
  data is not stable highlighted) or as the power of the spectrum record the
  signal is a field of (see Spectra).

* ``item_set_analog_points on | off``

  A dot at each data point of the selected analog rows, where the samples
  in view are far enough apart to be seen, or none.  The rows that are not
  analog yet become analog rows.

* ``item_set_logic_thresholds auto | <LEVEL> | <LOW> <HIGH>``

  The thresholds of the logic view of the selected signals: below LOW is
  0, above HIGH is 1, x between.  `auto` (the default) is 30 % and 70 % of
  each signal's range.  Numbers may have SI prefixes (`300m`).

* ``theme_select <THEME_NAME>``

  Switch to the given color theme.

## Navigation

* ``zoom_fit``

  Zoom to display the full simulation.

* ``zoom_in``

  Zoom in on the waveform.

* ``zoom_out``

  Zoom out of the waveform.

* ``scroll_to_start``, ``goto_start``

  Scroll to the beginning of the simulation.

* ``scroll_to_end``, ``goto_end``

  Scroll to the end of the simulation.

* ``goto_time <TIME>``

  Center the view at the given time without moving the cursor. ``TIME`` can be a plain integer (raw timescale ticks) or a value with a time unit, e.g. ``100ns``, ``1.5 ms``, ``2us``.

* ``zoom_to <START_TIME> <END_TIME>``

  Zoom the view to the given time range. ``START_TIME`` and ``END_TIME`` can be plain integers (raw timescale ticks) or values with a time unit, e.g. ``100ns``, ``1.5 ms``, ``2us``.

* ``transition_next``

  Move cursor to next transition of focused item. Scroll if not visible.

* ``transition_previous``

  Move cursor to previous transition of focused item. Scroll if not visible.

* ``transaction_next``

  Move to the next transaction of the focused item.

* ``transaction_prev``

  Move to the previous transaction of the focused item.

## UI control

* ``show_controls``

  Show keyboard shortcut help window.

* ``show_mouse_gestures``

  Show mouse gesture help window.

* ``show_quick_start``

  Show the quick start guide window.

* ``show_logs``

  Show log window.

* ``toggle_menu``

  Toggle visibility of menu. If not visible, there will be a burger menu in the toolbar.

* ``toggle_side_panel``

  Toggle visibility of the side panel, i.e., where the scopes and variables are shown.

* ``toggle_fullscreen``

  Toggle fullscreen view.

* ``toggle_tick_lines``

  Toggle display of vertical tick lines on the waveform.

* ``toolbar_set_visible <GROUP> <true | false>``

  Set visibility override for a toolbar group.

  ``GROUP`` accepts a group id. Group ids are:
  ``menu``, ``files``, ``copy``, ``zoom``, ``navigation``, ``transitions``,
  ``add_items``, ``viewports``, ``undo``, ``cxxrtl``, ``time``, ``annotations``.

* ``toolbar_set_row <GROUP> <ROW>``

  Move a toolbar group to the given row (`ROW` is an unsigned integer from `0` to `255`).

  ``GROUP`` accepts a group id.

* ``variable_set_name_type <Local | Unique | Global>``

  Set the name display style for the focused variable.

* ``variable_force_name_type <Local | Unique | Global>``

  Set the name display style for all variables.

* ``preference_set_clock_highlight <Line | Cycle | None>``

  Set how clock signals are highlighted: ``Line`` draws a vertical line, ``Cycle`` shades alternating cycles, ``None`` disables highlighting.

* ``preference_set_hierarchy_style <Separate | Tree>``

  Set how the design hierarchy is shown: ``Separate`` shows scopes and variables in separate panes, ``Tree`` shows them together as a tree.

* ``preference_set_arrow_key_bindings <Edge | Scroll>``

  Set whether arrow keys move to the next/previous signal edge (``Edge``) or scroll the view (``Scroll``).

* ``config_reload``

  Reload the configuration file.

* ``create_default_config``

  Create a default configuration file in the user config directory. See the log for the location of the created file.

## Cursor and markers

* ``goto_cursor``

  Go to the location of the main cursor. If off screen, scroll to it.

* ``goto_marker <MARKER_NAME> | #<MARKER_NUMBER>``

  Go to the location of the given marker. If off screen, scroll to it.

* ``cursor_set <TIME>``

  Move cursor to given time and scroll to it if not in view. ``TIME`` can be a plain integer (raw timescale ticks) or a value with a time unit, e.g. ``100ns``, ``1.5 ms``, ``2us``.

* ``marker_set  <MARKER_NAME> | #<MARKER_NUMBER>``

  Add/set marker to location of cursor.

* ``marker_set_at <TIME> <MARKER_NAME> | #<MARKER_NUMBER>``

  Add/set marker at the given time. ``TIME`` can be a plain integer (raw timescale ticks) or a value with a time unit, e.g. ``100ns``, ``1.5 ms``, ``2us``.

* ``marker_remove <MARKER_NAME> | #<MARKER_NUMBER>``

  Remove marker.

* ``show_marker_window``

  Display window with markers and differences between markers

## Frame buffer

* ``frame_buffer_set_array <SCOPE_NAME>`` / ``frame_buffer_set_variable <VARIABLE_NAME>``

  Set the data source for the frame buffer. Use ``frame_buffer_set_array`` to source pixel data
  from a memory array (a scope), or ``frame_buffer_set_variable`` to source it from a single
  variable.

* ``frame_buffer_set_mode <grayscale | rgb | ycbcr> <BITS> [BITS2 BITS3]``

  Set the color mode and bit widths used when decoding pixels.

  * ``grayscale <BITS>`` — each pixel is a single grey value of `BITS` bits (1–8).
  * ``rgb <R_BITS> <G_BITS> <B_BITS>`` — each pixel is packed as red/green/blue with the given bit widths (each 0–8).
  * ``ycbcr <Y_BITS> <CB_BITS> <CR_BITS>`` — each pixel is packed as Y/Cb/Cr (BT.601) with the given bit widths (each 0–8).

  Examples:

  ```
  frame_buffer_set_mode grayscale 8
  frame_buffer_set_mode rgb 5 6 5
  frame_buffer_set_mode ycbcr 8 8 8
  ```

* ``frame_buffer_set_width <WIDTH>``

  Set the number of pixels per row in the frame buffer display.

* ``frame_buffer_set_range <FIRST> <LAST> [FIRST2 LAST2 ...]``

  Set the displayed index range for each array level. Pairs of integers are matched to levels
  in order; extra pairs beyond the number of levels are ignored. Each value is clamped to the
  valid range of its level, and if `FIRST` > `LAST` the values are swapped automatically.

  Example — set level 0 to rows 0–479 and level 1 to columns 0–639:

  ```
  frame_buffer_set_range 0 479 0 639
  ```

## Memory viewer

* ``memory_viewer_open <SCOPE_NAME>``

  Open a memory viewer window for the given array (scope).

## Spectra

A spectrum is a record that holds, at each of its events, the lines of a spectrum: real
variables `freq` (the carrier, Hz; below 0: nothing on the net) and `df` (the line spacing),
and one or more arrays of lines `NAME[0]` .. `NAME[N-1]`, each a record of two reals (`i`/`q`,
`re`/`im` or `real`/`imag`), such as the `rf_spectrum` of an nvc `--std=2040` RF model.
Several arrays (polarisations) are added as powers; an optional `seq` marks the events.
The spectrum pane at the bottom of the window shows the spectrum in force at the cursor
(each line a stem, in dBm with the amplitudes taken as √W, or dB or magnitude; lines in FFT or
natural order) or a waterfall of the visible time range (frequency across, time down; a click
moves the cursor to the event there).  A record's right-click menu in the hierarchy has
"Show spectrum", and View has "Toggle spectrum pane".  A state file keeps the pane (open or
closed, the spectra in it, the mode, scale, order and range); loading one loads the lines of
the spectra it shows, in the pane and as power rows.

* ``spectrum_add <SCOPE_NAME>``

  Show the spectrum of a record in the spectrum pane, opening it.

* ``spectrum_remove <SCOPE_NAME>``

  Take a spectrum out of the pane.

* ``spectrum_mode <cursor|waterfall>``

  Show the spectra at the cursor, or the waterfall of one of them.

* ``spectrum_close``

  Close the spectrum pane (the spectra in it are kept).

* ``spectrum_power_row <SCOPE_NAME>``

  Add a row with the total power of a record over time to the waveform view, in dBm (the
  record's `freq` in the view `power`): per pixel the most of the events in it, nothing where
  nothing is on the net; its value at the cursor is the power of the event in force.  Also
  "Show spectrum power row" in the record's right-click menu, and "⏷ row" in the pane.

### Frequency tables

What a SPICE simulator writes for an AC, noise or harmonic-balance (HB) analysis is shown at
the cursor in the spectrum pane, against the same frequency axis as the spectra (with or without
a waveform open): an AC or noise sweep as a curve, the lines of an HB result as stems.  Read are
SPICE3 raw files (Xyce `-r`, VACASK, ngspice; binary or ASCII, real or complex, several plots, a
sweep of sweeps as one plot per run) whose first variable is the frequency, and Xyce `.prn`
files with a `FREQ` column (`.FD.prn`, `.NOISE.prn`, `.HB.FD.prn`; `Re(X)`/`Im(X)` and
`VR(X)`/`VI(X)` pairs are one complex column).  An HB spectrum is one-sided with peak
amplitudes, as VACASK writes it; Xyce's two-sided one is folded.  The power of a point is |X|²
(dB is then 20 log₁₀|X|: dBV for a voltage), except for the columns of a noise analysis, which
are power spectral densities (V²/Hz) already.  "log f" puts the frequency on a log axis, and
the y axis shows the power or the phase of complex columns (degrees, a sweep unwrapped), or
both as a Bode plot: the gain in dB above, the phase below, against one log frequency axis.
Add… in the pane lists the columns of the tables loaded and opens new ones; a table's Ratio…
adds the quotient of two of its columns, Y/X (a transfer function) or -Y/X: the loop gain
measured across a voltage source in series with the loop (Middlebrook's injection: X on the
side the loop is driven from, Y on the side it returns to).  With "margins" the Bode plot
reads out and draws each curve's phase margin where it crosses 0 dB and its gain margin where
its phase crosses -180° (modulo 360°), both found between the sweep's points (linear in log
f).  A state file keeps the tables, columns and ratios shown.  examples/spice has the same
small circuits run in Xyce and VACASK, and a loop with an injection source
(vacask/loop.sim).
A step-by-step guide is [Bode plots and loop gain](../bode.md).

* ``spectrum_table_add <FILE>``

  Load a frequency table (read again if it is loaded), opening the pane.

* ``spectrum_table_remove <FILE>``

  Take a table and its columns out of the pane.

* ``spectrum_column_add <FILE> <COLUMN> [PLOT]``

  Show a column of a table (loaded first if it is not): of plot PLOT of the file (from 1), or
  of the first plot that has it.  VACASK's sideband columns `X;K` (HBAC, PAC) are given as
  `X[K]`, since `;` ends a command; they are drawn against the frequency the file has, the
  offset from the sideband.

* ``spectrum_column_remove <FILE> <COLUMN> [PLOT]``

  Take a column out.

* ``spectrum_log_f <on|off>``

  Frequency on a log axis, or not.

* ``spectrum_y <power|phase|bode>``

  The power (in the pane's scale) or the phase of complex columns, or a Bode plot of both (dB
  and degrees against log frequency).  In the Bode plot the marks read both.

* ``spectrum_ratio_add <FILE> <[-]Y> <X> [PLOT]``, ``spectrum_ratio_remove <FILE> <[-]Y> <X> [PLOT]``

  Show (or take out) the ratio of two columns of a plot of a table, Y/X, or -Y/X with the
  `-`: of plot PLOT (from 1), or of the first plot that has both.  `X[K]` names VACASK's
  sideband `X;K`.  The loop gain of vacask/loop.sim: ``spectrum_ratio_add loop1.raw -o f``.
  The columns of a noise analysis are densities: they have no ratio.

* ``spectrum_margins <on|off>``

  Each curve of the Bode plot read as a loop gain (on also switches to the Bode plot): the
  frequency where it crosses 0 dB and its phase margin there (180° plus the phase), and the
  frequency where its phase crosses -180° and its gain margin there (minus the gain), read out
  above the plot and drawn as bars from the 0 dB and -180° levels.

* ``spectrum_mark <A|B> <FREQ> [SERIES]``, ``spectrum_mark <A|B> off``

  Sets or removes a mark on the plot at the cursor (a click sets A, a
  shift-click or a right-click B).  ``FREQ``: ``2.402GHz``, ``159k``, ``1e6``.
  ``SERIES``: the legend's name of the series it reads (default: the one
  with a value nearest the mark).  A mark on a spectrum takes its nearest
  line, on a sweep the value between points; with both set the pane reads out
  Δf and the difference in dB (in dB a decade on a log axis), the ratio of
  magnitudes, or the difference of phases in degrees.

* ``spectrum_fft_add <VARIABLE>``, ``spectrum_fft_remove <VARIABLE>``

  The FFT of an analog row in the spectrum pane, or taken out of it (see
  [The spectrum of a time signal](../fft.md)).

* ``spectrum_fft_window rectangular | hann | blackman-harris``

  The window the FFTs are taken with.

* ``spectrum_fft_points <N>``

  The number of samples of the FFTs: 1024, 4096, 16384, 65536, 262144 or
  1048576.

* ``spectrum_fft_span view | markers``

  The FFTs of what the waveform view shows, or of the span between the two
  markers with the lowest numbers.

## Viewports

* ``viewport_add``

  Add a new viewport (additional waveform view pane).

* ``viewport_remove``

  Remove the most recently added viewport.

* ``viewport_set_active <INDEX>``

  Set the active viewport by zero-based index.
  Command completion suggests currently available viewport indices.
  If ``INDEX`` is larger than the largest available viewport index,
  the active viewport is set to that largest available index instead.

## State files

* ``load_state <FILE_NAME>``

  Load a previously saved state file.

* ``save_state``

  Save the current state to the default state file.

* ``save_state_as <FILE_NAME>``

  Save the current state to the given file.

## Command files

* ``run_command_file <FILE_NAME>`` (not on WASM)

    Run the commands in the given file.

    <div class="warning">In WASM-builds (web browser/VS Code plugin) it is not possible to run another command file from a command file due to file access restrictions.</div>

* ``run_command_file_from_url <URL>``

    Run the commands at the given URL.

## Surver (streaming waveform server)

* ``surver_select_file <FILE_NAME>``

  Load a file from the connected Surver instance, discarding the current waveform view.

* ``surver_switch_file <FILE_NAME>``

  Load a file from the connected Surver instance, keeping the current waveform view.

## Waveform control protocol (WCP)

* ``wcp_server_start`` (not WASM)

  Start the [WCP](https://gitlab.com/waveform-control-protocol/wcp/) server.
  Typically, this is using port 54321 at address 127.0.0.1, but this can be changed
  using the `address` setting in the `wcp` part of the config file.

* ``wcp_server_stop`` (not WASM)

  Stop the WCP server.

## Other

* ``copy_value``

  Copy the variable name and value at cursor to the clipboard.

* ``undo``

  Undo the last action.

* ``redo``

  Redo the last undone action.

* ``exit`` (not WASM)

  Exit Surfer.

## Interactive simulation

* ``pause_simulation``

  Pause a running simulation.

* ``unpause_simulation``

  Resume a paused simulation.

## Debugging

* ``dump_tree``

  Print the current displayed item tree to the log.

* ``show_performance`` (performance_plot feature only)

  Show the performance plot window. Pass ``redraw`` to also enable continuous redraw mode.
