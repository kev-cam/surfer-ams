//! Analog signal rendering: command generation and waveform drawing.

use crate::analog_signal_cache::{
    AnalogSignalCache, CacheQueryResult, NAN_UNDEF, Piece, is_nan_highimp,
};
use crate::displayed_item::{
    AnalogSettings, DisplayedFieldRef, DisplayedItemRef, DisplayedVariable,
};
use crate::drawing_canvas::{AnalogDrawingCommands, DrawingCommands, VariableDrawCommands};
use crate::message::Message;
use crate::translation::TranslatorList;
use crate::view::DrawingContext;
use crate::viewport::Viewport;
use crate::wave_data::{TimeRange, WaveData};
use ecolor::Color32;
use emath::{Align2, Pos2, Rect, Vec2};
use epaint::{CornerRadius, PathShape, Stroke};
use num::{BigInt, ToPrimitive};
use std::collections::HashMap;
use surfer_translation_types::NumericRange;

pub enum AnalogDrawingCommand {
    /// Constant value from `start_px` to `end_px`.
    /// In Step mode: horizontal line at `start_val`, vertical transition to next.
    /// In Interpolated mode: line from (`start_px`, `start_val`) to (`end_px`, `end_val`).
    Flat {
        start_px: f32,
        start_val: f64,
        end_px: f32,
        end_val: f64,
    },
    /// Multiple transitions in one pixel (anti-aliased vertical bar).
    /// Rendered identically in both Step and Interpolated modes.
    Range { px: f32, min_val: f64, max_val: f64 },
    /// An exact line, of a level + slope event: from the event's value at
    /// `start_px` to its value just before `end_px`.
    /// Rendered identically in both Step and Interpolated modes.
    Ramp {
        start_px: f32,
        start_val: f64,
        end_px: f32,
        end_val: f64,
    },
}

/// Generate draw commands for a displayed analog variable.
/// Returns `None` if unrenderable, or a cache-build command if cache not ready.
pub(crate) fn variable_analog_draw_commands(
    displayed_variable: &DisplayedVariable,
    display_id: DisplayedItemRef,
    waves: &WaveData,
    translators: &TranslatorList,
    view_width: f32,
    viewport_idx: usize,
) -> Option<VariableDrawCommands> {
    let render_mode = displayed_variable.analog.as_ref()?;

    let wave_container = waves.inner.as_waves()?;
    let displayed_field_ref: DisplayedFieldRef = display_id.into();
    let translator = waves.variable_translator(&displayed_field_ref, translators);
    let viewport = &waves.viewports[viewport_idx];
    let range = waves.time_range();

    let signal_id = wave_container
        .signal_id(&displayed_variable.variable_ref)
        .ok()?;
    let translator_name = translator.name();
    let cache_key = (signal_id, translator_name.clone());

    // Check if cache exists and is valid (correct generation and matching key).
    // A cache made from signals that have been replaced since (a store
    // followed in place) is still drawn, and a newer one is asked for: the
    // row shows what it has until that is ready.
    let (cache, rebuild) = match &render_mode.cache {
        Some(entry)
            if entry.generation == waves.cache_generation && entry.cache_key == cache_key =>
        {
            if let Some(cache) = entry.get() {
                (cache, entry.signal_generation != waves.signal_generation)
            } else {
                // Cache is building, return loading state.  An entry of
                // signals that have been replaced since may be one whose
                // build gave nothing (a signal that had no change yet, a run
                // still at time zero) and that nothing will ever fill: a
                // newer one is asked for.  (No build starts while one of the
                // key is in flight; the row then waits for that one.)
                let local_msgs = if entry.signal_generation == waves.signal_generation {
                    vec![]
                } else {
                    vec![Message::BuildAnalogCache {
                        display_id,
                        cache_key,
                    }]
                };
                let mut local_commands = HashMap::new();
                local_commands.insert(
                    vec![],
                    DrawingCommands::Analog(AnalogDrawingCommands::Loading),
                );
                return Some(VariableDrawCommands {
                    draw_clock_edges: false,
                    clock_edges: vec![],
                    display_id,
                    local_commands,
                    local_msgs,
                });
            }
        }
        _ => {
            // Cache missing or stale - request build and show loading
            let mut local_commands = HashMap::new();
            local_commands.insert(
                vec![],
                DrawingCommands::Analog(AnalogDrawingCommands::Loading),
            );
            return Some(VariableDrawCommands {
                draw_clock_edges: false,
                clock_edges: vec![],
                display_id,
                local_commands,
                local_msgs: vec![Message::BuildAnalogCache {
                    display_id,
                    cache_key,
                }],
            });
        }
    };

    let meta = wave_container
        .variable_meta(&displayed_variable.variable_ref)
        .ok();
    let type_limits = meta.as_ref().and_then(|m| translator.numeric_range(m));

    let mut builder = CommandBuilder::new(
        cache,
        viewport,
        range,
        view_width,
        render_mode.settings,
        type_limits,
    );
    // A cache that is out of date is not run on past the end it was built
    // for.  While a run is followed the time range grows first, and this
    // cache is drawn until the signals have been loaded again and a newer
    // one is built from them: what has happened since its last event is not
    // known here, and that event's line drawn on over all that has arrived
    // would have the row scaled for values the signal never has.  (Out of
    // date: the signals have been replaced since, or are about to be.  A
    // load of something else, a variable being added, says nothing about
    // this cache.)
    if rebuild || wave_container.signals_behind_time_table() {
        builder.end_cap = Some(cache.max_timestamp);
    }
    let analog_commands = builder.build();

    let mut local_commands = HashMap::new();
    local_commands.insert(vec![], DrawingCommands::Analog(analog_commands));

    let local_msgs = if rebuild {
        vec![Message::BuildAnalogCache {
            display_id,
            cache_key,
        }]
    } else {
        vec![]
    };

    Some(VariableDrawCommands {
        draw_clock_edges: false,
        clock_edges: vec![],
        display_id,
        local_commands,
        local_msgs,
    })
}

/// Render analog waveform from pre-computed commands.
pub fn draw_analog(
    analog_commands: &AnalogDrawingCommands,
    color: Color32,
    offset: f32,
    height_scaling_factor: f32,
    brightness_shift: Option<f32>,
    ctx: &mut DrawingContext,
) {
    let color = crate::drawing_canvas::apply_brightness_shift(
        color,
        brightness_shift,
        ctx.theme.canvas_colors.background,
    );
    let AnalogDrawingCommands::Ready {
        viewport_min,
        viewport_max,
        global_min,
        global_max,
        type_limits,
        values,
        min_valid_pixel,
        max_valid_pixel,
        analog_settings,
    } = analog_commands
    else {
        draw_building_indicator(offset, height_scaling_factor, ctx);
        return;
    };

    let (min_val, max_val) = select_value_range(
        *viewport_min,
        *viewport_max,
        *global_min,
        *global_max,
        *type_limits,
        analog_settings,
    );

    let render_ctx = RenderContext::new(
        color,
        min_val,
        max_val,
        *min_valid_pixel,
        *max_valid_pixel,
        offset,
        height_scaling_factor,
        brightness_shift,
        ctx,
    );

    // Use the appropriate strategy based on settings
    match analog_settings.render_style {
        crate::displayed_item::AnalogRenderStyle::Step => {
            let mut strategy = StepStrategy::default();
            render_with_strategy(values, &render_ctx, &mut strategy, ctx);
        }
        crate::displayed_item::AnalogRenderStyle::Interpolated => {
            let mut strategy = InterpolatedStrategy::default();
            render_with_strategy(values, &render_ctx, &mut strategy, ctx);
        }
    }

    draw_amplitude_labels(&render_ctx, ctx);
}

/// Draw a building indicator with animated dots while analog cache is being built.
fn draw_building_indicator(offset: f32, height_scaling_factor: f32, ctx: &mut DrawingContext) {
    // Animate dots: cycle through ".", "..", "..." every 333ms
    let elapsed = ctx.painter.ctx().input(|i| i.time);
    let dot_index = (elapsed * 3.) as usize % 3;
    let text = ["Building.  ", "Building.. ", "Building..."][dot_index];

    let row_height = ctx.cfg.line_height * height_scaling_factor;
    let center_y = offset + row_height * 0.5;
    let center_x = ctx.cfg.canvas_size.x * 0.5;
    let pos = (ctx.to_screen)(center_x, center_y);

    ctx.painter.text(
        pos,
        Align2::CENTER_CENTER,
        text,
        egui::FontId::monospace(ctx.cfg.text_size),
        ctx.theme.foreground.gamma_multiply(0.6),
    );
}

fn select_value_range(
    viewport_min: f64,
    viewport_max: f64,
    global_min: f64,
    global_max: f64,
    type_limits: Option<NumericRange>,
    settings: &AnalogSettings,
) -> (f64, f64) {
    let (min, max) = match settings.y_axis_scale {
        crate::displayed_item::AnalogYAxisScale::Viewport => (viewport_min, viewport_max),
        crate::displayed_item::AnalogYAxisScale::Global => (global_min, global_max),
        crate::displayed_item::AnalogYAxisScale::TypeLimits => {
            type_limits.map_or((global_min, global_max), |r| (r.min, r.max))
        }
    };

    // Handle all-NaN case: min=INFINITY, max=NEG_INFINITY
    if !min.is_finite() || !max.is_finite() || min > max {
        return (-0.5, 0.5);
    }

    // Avoid division by zero
    if (max - min).abs() < f64::EPSILON {
        (min - 0.5, max + 0.5)
    } else {
        (min, max)
    }
}

/// Builds drawing commands by iterating viewport pixels.
struct CommandBuilder<'a> {
    cache: &'a AnalogSignalCache,
    viewport: &'a Viewport,
    range: &'a TimeRange,
    view_width: f32,
    min_valid_pixel: f32,
    max_valid_pixel: f32,
    output: CommandOutput,
    analog_settings: AnalogSettings,
    type_limits: Option<NumericRange>,
    /// A time the lines of the cache are not drawn beyond, even where the
    /// time range goes on: the end an out-of-date cache was built for (see
    /// [`Self::live_end`]).  `None`: the cache is of the signals as they are.
    end_cap: Option<u64>,
}

/// Accumulates commands and tracks value bounds.
struct CommandOutput {
    commands: Vec<AnalogDrawingCommand>,
    pending_flat: Option<(f32, f64)>,
    viewport_min: f64,
    viewport_max: f64,
}

impl CommandOutput {
    fn new() -> Self {
        Self {
            commands: Vec::new(),
            pending_flat: None,
            viewport_min: f64::INFINITY,
            viewport_max: f64::NEG_INFINITY,
        }
    }

    fn update_bounds(&mut self, value: f64) {
        if value.is_finite() {
            self.viewport_min = self.viewport_min.min(value);
            self.viewport_max = self.viewport_max.max(value);
        }
    }

    fn emit_flat(&mut self, px: f32, value: f64) {
        match self.pending_flat {
            // Bit compare to distinguish different NaN payloads ( Undef / HighZ )
            Some((_, v)) if v.to_bits() == value.to_bits() => {
                // Same value, extend the flat region (no-op, end_px updated on flush)
            }
            Some((start, start_val)) => {
                // Value changed: flush previous flat
                let end_val = if start_val.is_finite() && value.is_finite() {
                    value
                } else {
                    start_val
                };
                self.commands.push(AnalogDrawingCommand::Flat {
                    start_px: start,
                    start_val,
                    end_px: px,
                    end_val,
                });
                self.pending_flat = Some((px, value));
            }
            None => self.pending_flat = Some((px, value)),
        }
    }

    fn emit_range(&mut self, px: f32, min: f64, max: f64, entry_val: f64, exit_val: f64) {
        // Flush pending flat - end_val is the first transition value (entry to range)
        // for correct interpolation in Interpolated mode
        if let Some((start, start_val)) = self.pending_flat.take() {
            let end_val = if start_val.is_finite() && entry_val.is_finite() {
                entry_val
            } else {
                start_val
            };
            self.commands.push(AnalogDrawingCommand::Flat {
                start_px: start,
                start_val,
                end_px: px,
                end_val,
            });
        }
        self.commands.push(AnalogDrawingCommand::Range {
            px,
            min_val: min,
            max_val: max,
        });
        // Start new flat from exit_val
        self.pending_flat = Some((px + 1.0, exit_val));
    }
}

impl<'a> CommandBuilder<'a> {
    fn new(
        cache: &'a AnalogSignalCache,
        viewport: &'a Viewport,
        range: &'a TimeRange,
        view_width: f32,
        analog_settings: AnalogSettings,
        type_limits: Option<NumericRange>,
    ) -> Self {
        let min_valid_pixel = viewport.pixel_from_time(&BigInt::from(0), view_width, range);
        let max_valid_pixel = viewport.pixel_from_time(&range.end, view_width, range);

        Self {
            cache,
            viewport,
            range,
            view_width,
            min_valid_pixel,
            max_valid_pixel,
            output: CommandOutput::new(),
            analog_settings,
            type_limits,
            end_cap: None,
        }
    }

    fn build(mut self) -> AnalogDrawingCommands {
        let end_px = self.view_width.floor().max(0.0) + 1.0;

        if self.cache.has_slopes() {
            self.iterate_pixels_sloped(end_px);
            return self.finalize_sloped();
        }

        let before_px = self.add_before_viewport_sample();
        self.iterate_pixels(0.0, end_px);
        self.add_after_viewport_sample(end_px);

        self.finalize(before_px)
    }

    fn time_at_pixel(&self, px: f64) -> u64 {
        self.viewport
            .as_absolute_time(px, self.view_width, self.range)
            .0
            .to_u64()
            .unwrap_or(0)
    }

    fn pixel_at_time(&self, time: u64) -> f32 {
        self.viewport
            .pixel_from_time(&BigInt::from(time), self.view_width, self.range)
    }

    fn query(&self, time: u64) -> CacheQueryResult {
        self.cache.query_at_time(time)
    }

    /// Captures the most recent sample occurring before the visible viewport.
    /// This method ensures rendering continuity when a signal value extends from before
    /// the viewport into the visible area.
    fn add_before_viewport_sample(&mut self) -> Option<f32> {
        let query = self.query(self.time_at_pixel(0.0));

        if let Some((time, value)) = query.current {
            let px = self.pixel_at_time(time);
            if px < 0.0 {
                self.output.update_bounds(value);
                self.output.pending_flat = Some((px, value));
                return Some(px);
            }
        }
        None
    }

    fn iterate_pixels(&mut self, start_px: f32, end_px: f32) {
        let mut px = start_px as u32;
        let end = end_px as u32;
        let mut next_query_time: Option<u64> = None;
        let mut last_queried_time: Option<u64> = None;

        while px < end {
            // Track if we jumped to this pixel for a specific transition
            let jumped_to_transition = next_query_time.is_some();
            let t0 = next_query_time.unwrap_or_else(|| self.time_at_pixel(f64::from(px)));
            let t1 = self.time_at_pixel(f64::from(px) + 1.0);
            next_query_time = None;

            // Skip if we already queried this exact time (optimization for zoomed-out views
            // where multiple pixels map to the same integer time). Don't skip if we jumped
            // here for a specific transition.
            if !jumped_to_transition && last_queried_time == Some(t0) {
                px += 1;
                continue;
            }

            let query = self.query(t0);
            last_queried_time = Some(t0);
            let next_change = query.next;
            let is_flat = next_change.is_none_or(|nc| nc >= t1);

            if is_flat {
                px = self.process_flat(px, end, &query, next_change, &mut next_query_time);
            } else {
                self.process_range(px, t0, t1);
                px += 1;
            }
        }
    }

    fn process_flat(
        &mut self,
        px: u32,
        end: u32,
        query: &CacheQueryResult,
        next_change: Option<u64>,
        next_query_time: &mut Option<u64>,
    ) -> u32 {
        if let Some((_, value)) = query.current {
            self.output.update_bounds(value);
            self.output.emit_flat(px as f32, value);
        }

        // Skip ahead to next transition
        if let Some(next) = next_change {
            let next_px = self.pixel_at_time(next);
            if next_px.is_finite() {
                let jump = next_px.floor().max(0.0) as u32;
                if jump > px {
                    *next_query_time = Some(next);
                    return jump.min(end);
                }
            }
            (px + 1).min(end)
        } else {
            end
        }
    }

    fn process_range(&mut self, px: u32, t0: u64, t1: u64) {
        if let Some((min, max)) = self.cache.query_time_range(t0, t1.saturating_sub(1)) {
            self.output.update_bounds(min);
            self.output.update_bounds(max);

            // Query the value at the first transition within the pixel (entry value)
            // This is used as end_val for the preceding Flat in interpolated mode
            let t0_query = self.query(t0);
            let entry_val = match t0_query.current {
                // If t0 is exactly on a transition (jumped here via next_query_time),
                // the current value is already the first transition value
                Some((time, value)) if time == t0 => value,
                // Otherwise t0 is at pixel start, so first transition is at t0_query.next
                _ => {
                    if let Some(first_change) = t0_query.next {
                        self.query(first_change).current.map_or(min, |(_, v)| v)
                    } else {
                        min
                    }
                }
            };

            // Query the value at the end of the range (exit value)
            let exit_query = self.query(t1.saturating_sub(1));
            let exit_val = exit_query.current.map_or(max, |(_, v)| v);

            self.output
                .emit_range(px as f32, min, max, entry_val, exit_val);
        }
    }

    /// The time the lines of the cache are known up to.  That is where the
    /// time range ends, which is where the run has got to and not where the
    /// cache's last sample is: while a run is followed the range grows
    /// without the cache being rebuilt.  It is no later than `end_cap`,
    /// though: the range also grows when events have arrived that a cache
    /// about to be replaced does not have.
    fn live_end(&self) -> u64 {
        let end = self.range.end.to_u64().unwrap_or(0);
        self.end_cap.map_or(end, |cap| end.min(cap))
    }

    /// Min and max of every value the signal (one with level + slope
    /// events) takes in a pixel, the ticks `t0..t1`, as
    /// [`AnalogSignalCache::query_time_range`] gives them:
    ///
    /// - as far as the lines are known ([`Self::live_end`]) and no further:
    ///   the last piece is not where the pixel ends when the run ended
    ///   inside the pixel;
    /// - with the left limit before an event on the tick `t1` itself.  That
    ///   event is the next pixel's, which starts with its level; what the
    ///   piece before it had got to is this pixel's, and is in no query of
    ///   whole ticks.
    fn pixel_extremes(&self, t0: u64, t1: u64) -> Option<(f64, f64)> {
        let live_end = self.live_end();
        let last = t1.saturating_sub(1).min(live_end);
        let (mut min, mut max) = self.cache.query_time_range(t0, last)?;
        if t1 <= live_end
            && let Some(piece) = self.cache.piece_at(last)
            && piece.t1 == Some(t1)
            && let Some(limit) = self.cache.end_of(&piece)
        {
            if !limit.is_finite() {
                // (as a value that is not finite inside the range)
                max = NAN_UNDEF;
            } else {
                min = min.min(limit);
                if max.is_finite() {
                    max = max.max(limit);
                }
            }
        }
        Some((min, max))
    }

    /// The pixels of a signal with level + slope events.  The walk is the one
    /// of [`Self::iterate_pixels`]: a run of pixels without an event in it is
    /// one piece of the signal and is drawn as such, a pixel with events in
    /// it is a `Range`.  What differs is that a piece is known exactly, so it
    /// is put where it is (fractional pixels) instead of on the pixel grid.
    fn iterate_pixels_sloped(&mut self, end_px: f32) {
        let end = end_px as u32;
        // Lines are cut off just outside the view: a pixel position far away
        // has no precision left.  (On whole ticks: the one before the view
        // starts and the one after it ends.)
        let view_start = self.time_at_pixel(-1.0);
        let view_end = self
            .time_at_pixel(f64::from(end_px) + 1.0)
            .saturating_add(1)
            .min(self.live_end());
        // After a `Range` pixel the next piece starts where that pixel ends
        let mut range_end: Option<u64> = None;
        // The piece drawn last (by its time): each is drawn once, as a whole
        let mut drawn: Option<u64> = None;

        let mut px = 0u32;
        let mut next_query_time: Option<u64> = None;
        let mut last_queried_time: Option<u64> = None;

        while px < end {
            let jumped_to_transition = next_query_time.is_some();
            let t0 = next_query_time
                .take()
                .unwrap_or_else(|| self.time_at_pixel(f64::from(px)));
            let t1 = self.time_at_pixel(f64::from(px) + 1.0);

            if !jumped_to_transition && last_queried_time == Some(t0) {
                px += 1;
                continue;
            }
            last_queried_time = Some(t0);

            let piece = self.cache.piece_at(t0);
            let next_change = match &piece {
                Some(piece) => piece.t1,
                None => self.query(t0).next, // before the first event
            };
            let is_flat = next_change.is_none_or(|nc| nc >= t1);

            if is_flat {
                if let Some(piece) = piece
                    && drawn != Some(piece.t0)
                {
                    self.emit_piece(&piece, view_start, view_end, range_end);
                    drawn = Some(piece.t0);
                }
                px = self.skip_to_next_change(px, end, next_change, &mut next_query_time);
            } else {
                // Every value the signal takes in the pixel: the top of a ramp
                // just before a jump and the level after it are both in the bar
                if let Some((min, max)) = self.pixel_extremes(t0, t1) {
                    self.output.update_bounds(min);
                    self.output.update_bounds(max);
                    self.output.commands.push(AnalogDrawingCommand::Range {
                        px: px as f32,
                        min_val: min,
                        max_val: max,
                    });
                }
                range_end = Some(t1);
                px += 1;
            }
        }
    }

    /// The pixel to go on with after a run without events that started at
    /// `px`: that of the next event (asked for by its time), or the end.
    fn skip_to_next_change(
        &self,
        px: u32,
        end: u32,
        next_change: Option<u64>,
        next_query_time: &mut Option<u64>,
    ) -> u32 {
        let Some(next) = next_change else {
            return end;
        };
        let next_px = self.pixel_at_time(next);
        if next_px.is_finite() {
            let jump = next_px.floor().max(0.0) as u32;
            if jump > px {
                *next_query_time = Some(next);
                return jump.min(end);
            }
        }
        (px + 1).min(end)
    }

    /// One piece of a signal with level + slope events, from where it begins
    /// (or where the `Range` pixel before it ended) to the next event.
    fn emit_piece(
        &mut self,
        piece: &Piece,
        view_start: u64,
        view_end: u64,
        range_end: Option<u64>,
    ) {
        let begin = piece.t0.max(range_end.unwrap_or(0));

        if piece.slope == 0.0 || !piece.v0.is_finite() {
            // A level (or nothing that can be drawn as a line): held to the
            // next event, whose level is what the Interpolated style draws to.
            let (end_px, end_val) = match piece.t1 {
                Some(t1) => {
                    let next = self.cache.piece_at(t1).map_or(piece.v0, |next| next.v0);
                    let end_val = if piece.v0.is_finite() && next.is_finite() {
                        next
                    } else {
                        piece.v0
                    };
                    (self.pixel_at_time(t1), end_val)
                }
                None => (self.max_valid_pixel, piece.v0), // Signal stays constant
            };
            self.output.update_bounds(piece.v0);
            self.output.commands.push(AnalogDrawingCommand::Flat {
                start_px: self.pixel_at_time(begin),
                start_val: piece.v0,
                end_px,
                end_val,
            });
            return;
        }

        // A line: to the next event, where it has reached its left limit, or
        // to the end of the view or of the time range, whichever is first.
        // The last piece so runs on to where the run has got to.
        let tau1 = piece.t1.map_or(view_end, |t1| t1.min(view_end));
        let tau0 = begin.max(view_start).min(tau1).max(piece.t0);
        let tau1 = tau1.max(tau0);
        let start_val = self.cache.value_in(piece, tau0);
        let end_val = self.cache.value_in(piece, tau1);
        let start_px = self.pixel_at_time(tau0);
        let end_px = self.pixel_at_time(tau1);
        // The bounds of the view are those of what is in it: the two ends of
        // the line, or where it crosses the edges of the view (the cuts
        // above are on whole ticks, which can be far outside when zoomed in).
        for edge in [0.0, self.view_width] {
            // (a view without a width gives pixels that are not numbers;
            // `clamp` panics on those, and such a line has no place in view)
            let (low, high) = (start_px.min(end_px), start_px.max(end_px));
            if low.is_nan() || high.is_nan() {
                continue;
            }
            let px = edge.clamp(low, high);
            let value = if px == start_px {
                start_val
            } else if px == end_px {
                end_val
            } else {
                let along = f64::from(px - start_px) / f64::from(end_px - start_px);
                start_val + (end_val - start_val) * along
            };
            self.output.update_bounds(value);
        }
        self.output.commands.push(AnalogDrawingCommand::Ramp {
            start_px,
            start_val,
            end_px,
            end_val,
        });
    }

    fn finalize_sloped(self) -> AnalogDrawingCommands {
        // The cache's bounds end at its last event; what the last piece has
        // done since, up to the end of the time range, is added here.
        let mut global_min = self.cache.global_min;
        let mut global_max = self.cache.global_max;
        if let Some(value) = self.cache.value_at(self.live_end())
            && value.is_finite()
        {
            global_min = global_min.min(value);
            global_max = global_max.max(value);
        }

        AnalogDrawingCommands::Ready {
            viewport_min: self.output.viewport_min,
            viewport_max: self.output.viewport_max,
            global_min,
            global_max,
            type_limits: self.type_limits,
            values: self.output.commands,
            min_valid_pixel: self.min_valid_pixel,
            max_valid_pixel: self.max_valid_pixel,
            analog_settings: self.analog_settings,
        }
    }

    /// Extends rendering to include the first sample occurring after the visible viewport.
    fn add_after_viewport_sample(&mut self, end_px: f32) {
        let query = self.query(self.time_at_pixel(f64::from(end_px)));

        let Some(next_time) = query.next else {
            return;
        };

        let after_px = self.pixel_at_time(next_time);
        if after_px <= end_px {
            return;
        }

        let after_query = self.query(next_time);

        if let Some((_, value)) = after_query.current {
            self.output.update_bounds(value);

            if let Some((start, start_val)) = self.output.pending_flat.take() {
                self.output.commands.push(AnalogDrawingCommand::Flat {
                    start_px: start,
                    start_val,
                    end_px: after_px,
                    end_val: value,
                });
            }
        }
    }

    fn finalize(mut self, before_px: Option<f32>) -> AnalogDrawingCommands {
        // Flush remaining pending flat with same end_val (constant to end)
        if let Some((start, start_val)) = self.output.pending_flat.take() {
            self.output.commands.push(AnalogDrawingCommand::Flat {
                start_px: start,
                start_val,
                end_px: self.max_valid_pixel,
                end_val: start_val, // Signal stays constant
            });
        }

        // Extend first command to include before-viewport sample
        if let Some(before) = before_px
            && let Some(AnalogDrawingCommand::Flat { start_px, .. }) =
                self.output.commands.first_mut()
        {
            *start_px = (*start_px).min(before);
        }

        AnalogDrawingCommands::Ready {
            viewport_min: self.output.viewport_min,
            viewport_max: self.output.viewport_max,
            global_min: self.cache.global_min,
            global_max: self.cache.global_max,
            type_limits: self.type_limits,
            values: self.output.commands,
            min_valid_pixel: self.min_valid_pixel,
            max_valid_pixel: self.max_valid_pixel,
            analog_settings: self.analog_settings,
        }
    }
}

/// Rendering strategy for analog waveforms.
pub trait RenderStrategy {
    /// Reset state after encountering undefined values.
    fn reset_state(&mut self);

    /// Get the last rendered point (for Range connection).
    fn last_point(&self) -> Option<Pos2>;

    /// Set the last rendered point (after Range draws).
    fn set_last_point(&mut self, point: Pos2);

    /// Render a flat segment.
    /// Step: horizontal line at `start_val`, connect to next.
    /// Interpolated: line from (`start_px`, `start_val`) to (`end_px`, `end_val`).
    fn render_flat(
        &mut self,
        ctx: &mut DrawingContext,
        render_ctx: &RenderContext,
        start_px: f32,
        start_val: f64,
        end_px: f32,
        end_val: f64,
    );

    /// Render a range segment (default impl, same for both strategies).
    /// Draws vertical bar at px from `min_val` to `max_val`.
    fn render_range(
        &mut self,
        ctx: &mut DrawingContext,
        render_ctx: &RenderContext,
        px: f32,
        min_val: f64,
        max_val: f64,
    ) {
        if !min_val.is_finite() || !max_val.is_finite() {
            let nan = if min_val.is_finite() {
                max_val
            } else {
                min_val
            };
            render_ctx.draw_undefined(px, px + 1.0, nan, ctx);
            self.reset_state();
            return;
        }

        let p_min = render_ctx.to_screen(px, min_val, ctx);
        let p_max = render_ctx.to_screen(px, max_val, ctx);

        // Connect from previous to closer endpoint
        let (connect, other) = match self.last_point() {
            Some(prev) if (prev.y - p_min.y).abs() < (prev.y - p_max.y).abs() => (p_min, p_max),
            _ => (p_max, p_min),
        };

        if let Some(prev) = self.last_point() {
            render_ctx.draw_line(prev, connect, ctx);
        }

        // Vertical bar
        render_ctx.draw_line(connect, other, ctx);
        self.set_last_point(other);
    }

    /// Render a ramp (default impl, same for both strategies): the line of a
    /// level + slope event.  A jump from where the previous piece ended is a
    /// vertical at the event; where the new line starts at the value the old
    /// one had reached, the trace is continuous.
    fn render_ramp(
        &mut self,
        ctx: &mut DrawingContext,
        render_ctx: &RenderContext,
        start_px: f32,
        start_val: f64,
        end_px: f32,
        end_val: f64,
    ) {
        let start_px = render_ctx.clamp_x(start_px);
        let end_px = render_ctx.clamp_x(end_px);

        // (an overflow on the way, an infinite or NaN slope)
        if !start_val.is_finite() || !end_val.is_finite() {
            let nan = if start_val.is_finite() {
                end_val
            } else {
                start_val
            };
            render_ctx.draw_undefined(start_px, end_px, nan, ctx);
            self.reset_state();
            return;
        }

        let p1 = render_ctx.to_screen(start_px, start_val, ctx);
        let p2 = render_ctx.to_screen(end_px, end_val, ctx);

        if let Some(prev) = self.last_point() {
            let corner = Pos2::new(p1.x, prev.y);
            if prev.x != p1.x {
                render_ctx.draw_line(prev, corner, ctx);
            }
            if corner != p1 {
                render_ctx.draw_line(corner, p1, ctx);
            }
        }

        render_ctx.draw_line(p1, p2, ctx);
        self.set_last_point(p2);
    }
}

/// Coordinate transformation state shared between rendering strategies.
/// Invariant: `min_val` and `max_val` are always finite.
pub struct RenderContext {
    pub stroke: Stroke,
    pub min_val: f64,
    pub max_val: f64,
    /// Pixel position of timestamp 0 (start of signal data).
    pub min_valid_pixel: f32,
    /// Pixel position of last timestamp (end of signal data).
    pub max_valid_pixel: f32,
    pub offset: f32,
    pub height_scale: f32,
    pub line_height: f32,
    pub brightness_shift: Option<f32>,
}

impl RenderContext {
    #[allow(clippy::too_many_arguments)]
    fn new(
        color: Color32,
        min_val: f64,
        max_val: f64,
        min_valid_pixel: f32,
        max_valid_pixel: f32,
        offset: f32,
        height_scale: f32,
        brightness_shift: Option<f32>,
        ctx: &DrawingContext,
    ) -> Self {
        Self {
            stroke: Stroke::new(ctx.theme.linewidth, color),
            min_val,
            max_val,
            min_valid_pixel,
            max_valid_pixel,
            offset,
            height_scale,
            line_height: ctx.cfg.line_height,
            brightness_shift,
        }
    }

    /// Normalize value to [0, 1].
    /// Invariant: `min_val` and `max_val` are always finite (guaranteed by `AnalogSignalCache`).
    #[must_use]
    pub fn normalize(&self, value: f64) -> f32 {
        debug_assert!(
            self.min_val.is_finite() && self.max_val.is_finite(),
            "RenderContext min_val and max_val must be finite"
        );
        let range = self.max_val - self.min_val;
        if range.abs() <= f64::EPSILON {
            0.5
        } else {
            ((value - self.min_val) / range) as f32
        }
    }

    /// Convert value to screen position.
    #[must_use]
    pub fn to_screen(&self, x: f32, y: f64, ctx: &DrawingContext) -> Pos2 {
        let y_norm = self.normalize(y);
        (ctx.to_screen)(
            x,
            (1.0 - y_norm) * self.line_height * self.height_scale + self.offset,
        )
    }

    /// Clamp x to valid pixel range (within VCD file bounds).
    #[must_use]
    pub fn clamp_x(&self, x: f32) -> f32 {
        // (`clamp` panics when the bounds are not in order or not numbers,
        // which is what a view without a width gives)
        if self.min_valid_pixel <= self.max_valid_pixel {
            x.clamp(self.min_valid_pixel, self.max_valid_pixel)
        } else {
            x
        }
    }

    pub fn draw_line(&self, from: Pos2, to: Pos2, ctx: &mut DrawingContext) {
        ctx.painter
            .add(PathShape::line(vec![from, to], self.stroke));
    }

    pub fn draw_undefined(&self, start_x: f32, end_x: f32, value: f64, ctx: &mut DrawingContext) {
        let color = if value == f64::INFINITY {
            ctx.theme.accent_error.background
        } else if value == f64::NEG_INFINITY {
            ctx.theme.variable_dontcare
        } else if is_nan_highimp(value) {
            ctx.theme.variable_highimp
        } else {
            ctx.theme.variable_undef
        };
        let color = crate::drawing_canvas::apply_brightness_shift(
            color,
            self.brightness_shift,
            ctx.theme.canvas_colors.background,
        );
        let min = (ctx.to_screen)(start_x, self.offset);
        let max = (ctx.to_screen)(end_x, self.offset + self.line_height * self.height_scale);
        ctx.painter
            .rect_filled(Rect::from_min_max(min, max), CornerRadius::ZERO, color);
    }
}

/// Step-style rendering: horizontal segments with vertical transitions.
#[derive(Default)]
pub struct StepStrategy {
    last_point: Option<Pos2>,
}

impl RenderStrategy for StepStrategy {
    fn reset_state(&mut self) {
        self.last_point = None;
    }

    fn last_point(&self) -> Option<Pos2> {
        self.last_point
    }

    fn set_last_point(&mut self, point: Pos2) {
        self.last_point = Some(point);
    }

    fn render_flat(
        &mut self,
        ctx: &mut DrawingContext,
        render_ctx: &RenderContext,
        start_px: f32,
        start_val: f64,
        end_px: f32,
        _end_val: f64, // Ignored in Step mode
    ) {
        let start_px = render_ctx.clamp_x(start_px);
        let end_px = render_ctx.clamp_x(end_px);

        if !start_val.is_finite() {
            render_ctx.draw_undefined(start_px, end_px, start_val, ctx);
            self.reset_state();
            return;
        }

        let p1 = render_ctx.to_screen(start_px, start_val, ctx);
        let p2 = render_ctx.to_screen(end_px, start_val, ctx);

        // Vertical transition from previous
        if let Some(prev) = self.last_point {
            render_ctx.draw_line(Pos2::new(p1.x, prev.y), p1, ctx);
        }

        // Horizontal line
        render_ctx.draw_line(p1, p2, ctx);
        self.last_point = Some(p2);
    }
}

/// Interpolated rendering: diagonal lines connecting consecutive values.
#[derive(Default)]
pub struct InterpolatedStrategy {
    last_point: Option<Pos2>,
    started: bool,
}

impl RenderStrategy for InterpolatedStrategy {
    fn reset_state(&mut self) {
        self.last_point = None;
        self.started = true;
    }

    fn last_point(&self) -> Option<Pos2> {
        self.last_point
    }

    fn set_last_point(&mut self, point: Pos2) {
        self.last_point = Some(point);
        self.started = true;
    }

    fn render_flat(
        &mut self,
        ctx: &mut DrawingContext,
        render_ctx: &RenderContext,
        start_px: f32,
        start_val: f64,
        end_px: f32,
        end_val: f64,
    ) {
        let start_px = render_ctx.clamp_x(start_px);
        let end_px = render_ctx.clamp_x(end_px);

        if !start_val.is_finite() {
            render_ctx.draw_undefined(start_px, end_px, start_val, ctx);
            self.reset_state();
            return;
        }

        // If end_val is NaN but start_val is finite, render as flat line using start_val
        let end_val = if end_val.is_finite() {
            end_val
        } else {
            start_val
        };

        let p1 = render_ctx.to_screen(start_px, start_val, ctx);
        let p2 = render_ctx.to_screen(end_px, end_val, ctx);

        // Connect from previous point
        if let Some(prev) = self.last_point {
            render_ctx.draw_line(prev, p1, ctx);
        } else if !self.started {
            // Connect from viewport edge
            let edge = render_ctx.to_screen(render_ctx.min_valid_pixel.max(0.0), start_val, ctx);
            render_ctx.draw_line(edge, p1, ctx);
        }

        render_ctx.draw_line(p1, p2, ctx);
        self.last_point = Some(p2);
        self.started = true;
    }
}

/// Render commands using the given strategy.
fn render_with_strategy<S: RenderStrategy>(
    commands: &[AnalogDrawingCommand],
    render_ctx: &RenderContext,
    strategy: &mut S,
    ctx: &mut DrawingContext,
) {
    for cmd in commands {
        match cmd {
            AnalogDrawingCommand::Flat {
                start_px,
                start_val,
                end_px,
                end_val,
            } => {
                strategy.render_flat(ctx, render_ctx, *start_px, *start_val, *end_px, *end_val);
            }
            AnalogDrawingCommand::Range {
                px,
                min_val,
                max_val,
            } => {
                strategy.render_range(ctx, render_ctx, *px, *min_val, *max_val);
            }
            AnalogDrawingCommand::Ramp {
                start_px,
                start_val,
                end_px,
                end_val,
            } => {
                strategy.render_ramp(ctx, render_ctx, *start_px, *start_val, *end_px, *end_val);
            }
        }
    }
}

/// Format amplitude value for display, using scientific notation for extreme values.
fn format_amplitude_value(value: f64) -> String {
    const SCIENTIFIC_THRESHOLD_HIGH: f64 = 1e4;
    const SCIENTIFIC_THRESHOLD_LOW: f64 = 1e-3;
    let abs_val = value.abs();
    if abs_val == 0.0 {
        "0.00".to_string()
    } else if !(SCIENTIFIC_THRESHOLD_LOW..SCIENTIFIC_THRESHOLD_HIGH).contains(&abs_val) {
        format!("{value:.2e}")
    } else {
        format!("{value:.2}")
    }
}

fn draw_amplitude_labels(render_ctx: &RenderContext, ctx: &mut DrawingContext) {
    const SPLIT_LABEL_HEIGHT_THRESHOLD: f32 = 2.0;
    const BACKGROUND_ALPHA: u8 = 200;

    let canvas_bg = ctx.theme.canvas_colors.background;
    let text_color = ctx.theme.canvas_colors.foreground;
    let bg_color = Color32::from_rgba_unmultiplied(
        canvas_bg.r(),
        canvas_bg.g(),
        canvas_bg.b(),
        BACKGROUND_ALPHA,
    );
    let font = egui::FontId::monospace(ctx.cfg.text_size);

    if render_ctx.height_scale < SPLIT_LABEL_HEIGHT_THRESHOLD {
        let combined_text = format!(
            "[{}, {}]",
            format_amplitude_value(render_ctx.min_val),
            format_amplitude_value(render_ctx.max_val)
        );
        let galley = ctx
            .painter
            .layout_no_wrap(combined_text.clone(), font.clone(), text_color);

        let label_x = ctx.cfg.canvas_size.x - galley.size().x - 5.0;
        let label_pos = render_ctx.to_screen(
            label_x,
            f64::midpoint(render_ctx.min_val, render_ctx.max_val),
            ctx,
        );

        let rect = Rect::from_min_size(
            Pos2::new(label_pos.x - 2.0, label_pos.y - galley.size().y * 0.5 - 2.0),
            Vec2::new(galley.size().x + 4.0, galley.size().y + 4.0),
        );
        ctx.painter
            .rect_filled(rect, CornerRadius::same(2), bg_color);
        ctx.painter.text(
            Pos2::new(label_pos.x, label_pos.y - galley.size().y * 0.5),
            Align2::LEFT_TOP,
            combined_text,
            font,
            text_color,
        );
    } else {
        let max_text = format_amplitude_value(render_ctx.max_val);
        let min_text = format_amplitude_value(render_ctx.min_val);

        let max_galley = ctx
            .painter
            .layout_no_wrap(max_text.clone(), font.clone(), text_color);
        let min_galley = ctx
            .painter
            .layout_no_wrap(min_text.clone(), font.clone(), text_color);

        let label_x = ctx.cfg.canvas_size.x - max_galley.size().x.max(min_galley.size().x) - 5.0;

        let max_pos = render_ctx.to_screen(label_x, render_ctx.max_val, ctx);
        let max_rect = Rect::from_min_size(
            Pos2::new(max_pos.x - 2.0, max_pos.y - 2.0),
            Vec2::new(max_galley.size().x + 4.0, max_galley.size().y + 4.0),
        );
        ctx.painter
            .rect_filled(max_rect, CornerRadius::same(2), bg_color);
        ctx.painter.text(
            max_pos,
            Align2::LEFT_TOP,
            max_text,
            font.clone(),
            text_color,
        );

        let min_pos = render_ctx.to_screen(label_x, render_ctx.min_val, ctx);
        let min_rect = Rect::from_min_size(
            Pos2::new(min_pos.x - 2.0, min_pos.y - min_galley.size().y - 2.0),
            Vec2::new(min_galley.size().x + 4.0, min_galley.size().y + 4.0),
        );
        ctx.painter
            .rect_filled(min_rect, CornerRadius::same(2), bg_color);
        ctx.painter
            .text(min_pos, Align2::LEFT_BOTTOM, min_text, font, text_color);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tests::analog_slope::{Ev, cache_of_events};
    use crate::viewport::Relative;
    use wellen::{Timescale, TimescaleUnit};

    /// A command by its numbers
    #[derive(Debug, Clone, Copy, PartialEq)]
    enum Cmd {
        Flat(f32, f64, f32, f64),
        Range(f32, f64, f64),
        Ramp(f32, f64, f32, f64),
    }

    struct Built {
        commands: Vec<Cmd>,
        viewport: (f64, f64),
        global: (f64, f64),
    }

    /// The commands for `cache` drawn `width` pixels wide, the view showing
    /// `view` (as fractions of the time range `0..=end`)
    fn build(cache: &AnalogSignalCache, end: u64, width: f32, view: (f64, f64)) -> Built {
        build_capped(cache, end, width, view, None)
    }

    /// [`build`] for a cache that is out of date when `end_cap` is given:
    /// the end it was built for, while the time range ends at `end`
    fn build_capped(
        cache: &AnalogSignalCache,
        end: u64,
        width: f32,
        view: (f64, f64),
        end_cap: Option<u64>,
    ) -> Built {
        let range = TimeRange {
            start: BigInt::from(0),
            end: BigInt::from(end),
        };
        let mut viewport = Viewport::new();
        viewport.curr_left = Relative(view.0);
        viewport.curr_right = Relative(view.1);
        let mut builder = CommandBuilder::new(
            cache,
            &viewport,
            &range,
            width,
            AnalogSettings::default(),
            None,
        );
        builder.end_cap = end_cap;
        let commands = builder.build();
        let AnalogDrawingCommands::Ready {
            viewport_min,
            viewport_max,
            global_min,
            global_max,
            values,
            ..
        } = commands
        else {
            panic!("a ready cache gives commands")
        };
        Built {
            commands: values
                .iter()
                .map(|c| match *c {
                    AnalogDrawingCommand::Flat {
                        start_px,
                        start_val,
                        end_px,
                        end_val,
                    } => Cmd::Flat(start_px, start_val, end_px, end_val),
                    AnalogDrawingCommand::Range {
                        px,
                        min_val,
                        max_val,
                    } => Cmd::Range(px, min_val, max_val),
                    AnalogDrawingCommand::Ramp {
                        start_px,
                        start_val,
                        end_px,
                        end_val,
                    } => Cmd::Ramp(start_px, start_val, end_px, end_val),
                })
                .collect(),
            viewport: (viewport_min, viewport_max),
            global: (global_min, global_max),
        }
    }

    fn assert_near(bounds: (f64, f64), expected: (f64, f64), tolerance: f64) {
        assert!(
            (bounds.0 - expected.0).abs() < tolerance && (bounds.1 - expected.1).abs() < tolerance,
            "{bounds:?} is not {expected:?}"
        );
    }

    /// One tick is one second, so a slope per second is a slope per tick
    fn cache(events: &[(u64, Ev)]) -> AnalogSignalCache {
        cache_of_events(Timescale::new(1, TimescaleUnit::Seconds), events, None)
    }

    #[test]
    fn sloped_piece_gives_one_ramp() {
        // a triangle: up for 50 ticks, down for 50
        let tri = cache(&[(0, Ev::Slope(0.0, 1.0)), (50, Ev::Slope(50.0, -1.0))]);
        let built = build(&tri, 100, 1000.0, (0.0, 1.0));
        // two lines for a thousand pixels, each from its event to the left
        // limit before the next one (or to the end)
        assert_eq!(
            built.commands,
            vec![
                Cmd::Ramp(0.0, 0.0, 500.0, 50.0),
                Cmd::Ramp(500.0, 50.0, 1000.0, 0.0)
            ]
        );
        assert_eq!(built.viewport, (0.0, 50.0));
        assert_eq!(built.global, (0.0, 50.0));

        // zoomed in on the middle of the first piece: one line still, cut
        // off just outside the view, with the values it has there
        let built = build(&tri, 100, 100.0, (0.2, 0.3));
        let [Cmd::Ramp(x0, v0, x1, v1)] = built.commands[..] else {
            panic!("one ramp: {:?}", built.commands)
        };
        // (the cuts are on whole ticks: a pixel is a tenth of one here)
        assert!((-10.0..=0.0).contains(&x0) && (100.0..=120.0).contains(&x1));
        assert!((f64::from(x0) / 10.0 + 20.0 - v0).abs() < 1e-4, "{x0} {v0}");
        assert!((f64::from(x1) / 10.0 + 20.0 - v1).abs() < 1e-4, "{x1} {v1}");
        // the bounds of the view are what the line has inside it, 20 to 30
        assert_near(built.viewport, (20.0, 30.0), 1e-4);

        // a view that ends between two ticks (at 29.5, a hundred pixels a
        // tick): the line goes on past the right edge, not to tick 29
        let built = build(&tri, 100, 950.0, (0.2, 0.295));
        let [Cmd::Ramp(x0, v0, x1, v1)] = built.commands[..] else {
            panic!("one ramp: {:?}", built.commands)
        };
        assert!(x0 <= 0.0 && x1 >= 950.0, "{x0} {x1}");
        assert_eq!((v0, v1), (19.0, 30.0));
        assert_near(built.viewport, (20.0, 29.5), 1e-4);

        // far in, a thousand pixels for a hundredth of a tick: the line is
        // cut a tick away on both sides, and the bounds are still the view's
        let built = build(&tri, 100, 1000.0, (0.2, 0.2001));
        let [Cmd::Ramp(x0, v0, x1, v1)] = built.commands[..] else {
            panic!("one ramp: {:?}", built.commands)
        };
        assert_eq!((v0, v1), (19.0, 21.0));
        assert!(x0 < -90_000.0 && x1 > 90_000.0, "{x0} {x1}");
        assert_near(built.viewport, (20.0, 20.01), 1e-3);

        // a jump between two pieces: the first ends on its left limit, the
        // second starts at its own level, at the same pixel
        let saw = cache(&[(0, Ev::Slope(0.0, 1.0)), (50, Ev::Slope(-5.0, 0.5))]);
        let built = build(&saw, 100, 1000.0, (0.0, 1.0));
        assert_eq!(
            built.commands,
            vec![
                Cmd::Ramp(0.0, 0.0, 500.0, 50.0),
                Cmd::Ramp(500.0, -5.0, 1000.0, 20.0)
            ]
        );
    }

    #[test]
    fn events_inside_a_pixel_give_a_range() {
        // a sawtooth much finer than a pixel (10 ticks each): bars only, each
        // with the tops (left limits; every sample is 0) in it
        let events: Vec<_> = (0..500).map(|i| (i * 2, Ev::Slope(0.0, 1.0))).collect();
        let saw = cache(&events);
        let built = build(&saw, 1000, 100.0, (0.0, 1.0));
        let ranges: Vec<_> = (0..100).map(|px| Cmd::Range(px as f32, 0.0, 2.0)).collect();
        assert_eq!(built.commands[..100], ranges[..]);
        assert_eq!(built.viewport, (0.0, 2.0));

        // a ramp that runs into a pixel with two events: the piece before
        // ends where the first event is, the bar has the left limit before
        // the second (0, from -3 at 1 per tick) and the level after it, and
        // what follows starts where the pixel ends
        let burst = cache(&[
            (0, Ev::Slope(0.0, 0.01)),
            (503, Ev::Slope(-3.0, 1.0)),
            (506, Ev::Level(20.0)),
        ]);
        let built = build(&burst, 1000, 100.0, (0.0, 1.0));
        assert_eq!(
            built.commands,
            vec![
                Cmd::Ramp(0.0, 0.0, 50.3, 5.03),
                Cmd::Range(50.0, -3.0, 20.0),
                Cmd::Flat(51.0, 20.0, 100.0, 20.0),
            ]
        );

        // events in the first pixel (nothing was jumped to): the top of the
        // ramp just before the jump and the level after it are in the bar
        let first = cache(&[(0, Ev::Slope(0.0, 1.0)), (5, Ev::Level(1.0))]);
        let built = build(&first, 1000, 100.0, (0.0, 1.0));
        assert_eq!(
            built.commands,
            vec![Cmd::Range(0.0, 0.0, 5.0), Cmd::Flat(1.0, 1.0, 100.0, 1.0)]
        );

        // a pixel with a value that is not finite is undefined as a whole
        let broken = cache(&[
            (0, Ev::Slope(0.0, 1.0)),
            (3, Ev::Level(f64::NAN)),
            (6, Ev::Level(2.0)),
        ]);
        let built = build(&broken, 1000, 100.0, (0.0, 1.0));
        let Cmd::Range(px, min, max) = built.commands[0] else {
            panic!("a range first: {:?}", built.commands)
        };
        assert_eq!((px, min), (0.0, 0.0));
        assert!(max.is_nan());

        // an event on the very tick a pixel ends at (20; the pixel is the
        // ticks 0 to 19): the next pixel starts with that event's level, so
        // the left limit before it, here the top of a spike one tick long,
        // is in this bar or in none
        let spike = cache(&[
            (0, Ev::Level(0.0)),
            (15, Ev::Slope(0.0, 2.0)),
            (19, Ev::Slope(0.0, 1000.0)),
            (20, Ev::Level(0.0)),
        ]);
        let built = build(&spike, 1000, 50.0, (0.0, 1.0));
        assert_eq!(
            built.commands,
            vec![Cmd::Range(0.0, 0.0, 1000.0), Cmd::Flat(1.0, 0.0, 50.0, 0.0)]
        );
        assert_eq!(built.viewport, (0.0, 1000.0));
        assert_eq!(built.global, (0.0, 1000.0));

        // such a limit that is not finite (a piece one tick long with an
        // infinite slope: its own value, at tick 19, is its level): the
        // pixel is undefined
        let broken = cache(&[
            (0, Ev::Level(0.0)),
            (15, Ev::Slope(0.0, 2.0)),
            (19, Ev::Slope(0.0, f64::INFINITY)),
            (20, Ev::Level(0.0)),
        ]);
        let built = build(&broken, 1000, 50.0, (0.0, 1.0));
        let Cmd::Range(px, min, max) = built.commands[0] else {
            panic!("a range first: {:?}", built.commands)
        };
        assert_eq!((px, min), (0.0, 0.0));
        assert!(max.is_nan());

        // and a pixel that is undefined for what is inside it stays so,
        // whatever the limit at its end (15 here)
        let broken = cache(&[
            (0, Ev::Slope(0.0, 1.0)),
            (3, Ev::Level(f64::NAN)),
            (5, Ev::Slope(-1.0, 1.0)),
            (20, Ev::Level(0.0)),
        ]);
        let built = build(&broken, 1000, 50.0, (0.0, 1.0));
        let Cmd::Range(px, min, max) = built.commands[0] else {
            panic!("a range first: {:?}", built.commands)
        };
        assert_eq!((px, min), (0.0, -1.0));
        assert!(max.is_nan());

        // an event on the tick the pixel ends at that is after the end the
        // lines are known to (a cache drawn up to tick 19 only): what the
        // spike would have got to by then is not in the bar
        let built = build_capped(&spike, 1000, 50.0, (0.0, 1.0), Some(19));
        assert_eq!(built.commands[0], Cmd::Range(0.0, 0.0, 8.0));
    }

    #[test]
    fn range_in_the_end_pixel_stops_at_the_range_end() {
        // a sawtooth much finer than a pixel (2 ticks a tooth, 0 to 2; 80
        // ticks a pixel) in a view that runs on past the end of the time
        // range: the run ends at tick 999, one tick into the last tooth, in
        // the middle of pixel 12 (ticks 959 to 1037).  The last piece has
        // got to 1 there, and the bar of that pixel is the teeth in it, not
        // where the last tooth would be at the end of the pixel (39).
        let events: Vec<_> = (0..500).map(|i| (i * 2, Ev::Slope(0.0, 1.0))).collect();
        let saw = cache(&events);
        let built = build(&saw, 999, 100.0, (0.0, 8.0));
        let ranges: Vec<_> = (0..13).map(|px| Cmd::Range(px as f32, 0.0, 2.0)).collect();
        assert_eq!(built.commands[..13], ranges[..], "{:?}", built.commands);
        // what follows the bar is the last piece where the run ends, and
        // nothing after it
        let [Cmd::Ramp(x0, v0, x1, v1)] = built.commands[13..] else {
            panic!("the end of the last piece: {:?}", &built.commands[13..])
        };
        assert!((12.0..13.0).contains(&x0) && x1 == x0, "{x0} {x1}");
        assert_eq!((v0, v1), (1.0, 1.0));
        // the row is scaled for the signal, as is the whole of it
        assert_eq!(built.viewport, (0.0, 2.0));
        assert_eq!(built.global, (0.0, 2.0));

        // the same with the end on the last tick of a pixel and on the first
        // of the next one (79.92 ticks a pixel: pixel 12 starts at tick 959)
        for end in [958, 959, 960] {
            let events: Vec<_> = (0..=(end - 1) / 2)
                .map(|i| (i * 2, Ev::Slope(0.0, 1.0)))
                .collect();
            let saw = cache(&events);
            let width = 100.0;
            let view = (0.0, 79.92 * f64::from(width) / end as f64);
            let built = build(&saw, end, width, view);
            assert_eq!(
                built.viewport,
                (0.0, 2.0),
                "end {end}: {:?}",
                built.commands
            );
            assert_eq!(built.global, (0.0, 2.0), "end {end}");
        }
    }

    #[test]
    fn unsloped_commands_are_unchanged() {
        // plain levels: the cache has no slopes and the commands are those
        // of the code path that was there before slopes: flats that start on
        // whole pixels, each drawn to the next sample's value, a bar where a
        // pixel holds several samples, and never a ramp
        let levels = cache(&[
            (0, Ev::Level(1.0)),
            (333, Ev::Level(3.0)),
            (600, Ev::Level(-1.0)),
            (602, Ev::Level(4.0)),
            (604, Ev::Level(2.0)),
        ]);
        assert!(!levels.has_slopes());
        let built = build(&levels, 1000, 100.0, (0.0, 1.0));
        assert_eq!(
            built.commands,
            vec![
                Cmd::Flat(0.0, 1.0, 33.0, 3.0),
                Cmd::Flat(33.0, 3.0, 60.0, -1.0),
                Cmd::Range(60.0, -1.0, 4.0),
                Cmd::Flat(61.0, 2.0, 100.0, 2.0),
            ]
        );
        assert_eq!(built.viewport, (-1.0, 4.0));
        assert_eq!(built.global, (-1.0, 4.0));

        // the same samples as events of a signal that has a slope somewhere
        // else: the flats then start where the events are
        let mixed = cache(&[
            (0, Ev::Level(1.0)),
            (333, Ev::Level(3.0)),
            (600, Ev::Level(-1.0)),
            (602, Ev::Level(4.0)),
            (604, Ev::Level(2.0)),
            (2000, Ev::Slope(2.0, 1.0)),
        ]);
        assert!(mixed.has_slopes());
        let built = build(&mixed, 1000, 100.0, (0.0, 1.0));
        assert_eq!(
            built.commands,
            vec![
                Cmd::Flat(0.0, 1.0, 33.3, 3.0),
                Cmd::Flat(33.3, 3.0, 60.0, -1.0),
                Cmd::Range(60.0, -1.0, 4.0),
                Cmd::Flat(61.0, 2.0, 200.0, 2.0),
            ]
        );
    }

    #[test]
    fn last_ramp_follows_the_range_end() {
        // the same cache while the run goes on: nothing is rebuilt, the time
        // range ends later, and the last line is drawn to there
        let cache = cache(&[(0, Ev::Level(1.0)), (40, Ev::Slope(1.0, 2.0))]);
        let at_100 = build(&cache, 100, 100.0, (0.0, 1.0));
        assert_eq!(
            at_100.commands,
            vec![
                Cmd::Flat(0.0, 1.0, 40.0, 1.0),
                Cmd::Ramp(40.0, 1.0, 100.0, 121.0)
            ]
        );
        assert_eq!(at_100.global, (1.0, 121.0));
        assert_eq!(at_100.viewport, (1.0, 121.0));

        // (the same pixels now show 200 ticks)
        let at_200 = build(&cache, 200, 100.0, (0.0, 1.0));
        assert_eq!(
            at_200.commands,
            vec![
                Cmd::Flat(0.0, 1.0, 20.0, 1.0),
                Cmd::Ramp(20.0, 1.0, 100.0, 321.0)
            ]
        );
        assert_eq!(at_200.global, (1.0, 321.0));
        // the cache itself has not changed
        assert_eq!((cache.global_min, cache.global_max), (1.0, 1.0));

        // a view that ends before the range does: the line stops just
        // outside it, the bounds of the whole signal still reach the end
        let part = build(&cache, 200, 100.0, (0.0, 0.5));
        let [Cmd::Flat(..), Cmd::Ramp(x0, v0, x1, v1)] = part.commands[..] else {
            panic!("a flat and a ramp: {:?}", part.commands)
        };
        assert_eq!((x0, v0), (40.0, 1.0));
        assert!((100.0..=103.0).contains(&x1), "{x1}");
        assert_eq!(v1, 1.0 + 2.0 * (f64::from(x1) - 40.0));
        assert_eq!(part.global, (1.0, 321.0));
    }

    #[test]
    fn an_out_of_date_cache_ends_where_it_was_built_for() {
        // A run followed: the time range has grown from 100 to 200 because
        // events have arrived, and the cache drawn is still the one built at
        // 100 (a newer one is on its way).  Its last line is not run on over
        // what has arrived: it is where it was, in pixels that now show 200
        // ticks, and the row keeps the scale it had.
        let cache = cache(&[(0, Ev::Level(1.0)), (40, Ev::Slope(1.0, 2.0))]);
        let at_100 = build(&cache, 100, 100.0, (0.0, 1.0));
        assert_eq!(
            (at_100.viewport, at_100.global),
            ((1.0, 121.0), (1.0, 121.0))
        );

        let stale = build_capped(&cache, 200, 100.0, (0.0, 1.0), Some(100));
        assert_eq!(
            stale.commands,
            vec![
                Cmd::Flat(0.0, 1.0, 20.0, 1.0),
                Cmd::Ramp(20.0, 1.0, 50.0, 121.0)
            ]
        );
        assert_eq!(stale.viewport, (1.0, 121.0));
        assert_eq!(stale.global, (1.0, 121.0));

        // (a cap is the latest the lines go to, not an end of its own: a
        // time range that ends before it ends the lines)
        let early = build_capped(&cache, 100, 100.0, (0.0, 1.0), Some(500));
        assert_eq!(early.commands, at_100.commands);
        assert_eq!(
            (early.viewport, early.global),
            (at_100.viewport, at_100.global)
        );

        // the same for a pixel with events in it: a sawtooth finer than a
        // pixel (2 ticks a tooth, 0 to 2) built for 999 ticks and drawn in a
        // range of 8000, 80 ticks a pixel.  The cache ends in pixel 12,
        // whose bar is the teeth and not the last tooth run on.
        let events: Vec<_> = (0..500).map(|i| (i * 2, Ev::Slope(0.0, 1.0))).collect();
        let saw = self::cache(&events);
        let stale = build_capped(&saw, 8000, 100.0, (0.0, 1.0), Some(999));
        let ranges: Vec<_> = (0..13).map(|px| Cmd::Range(px as f32, 0.0, 2.0)).collect();
        assert_eq!(stale.commands[..13], ranges[..], "{:?}", stale.commands);
        assert_eq!(stale.viewport, (0.0, 2.0));
        assert_eq!(stale.global, (0.0, 2.0));
        // while the same cache up to date is the last tooth run on to 8000
        let live = build(&saw, 8000, 100.0, (0.0, 1.0));
        assert_eq!(live.global, (0.0, 7002.0));
    }

    #[test]
    fn flat_after_a_ramp_starts_at_the_event() {
        // 10 ticks a pixel, the step at tick 33: the ramp ends at pixel 3.3
        // and the level starts there, not at pixel 3
        let cache = cache(&[(0, Ev::Slope(0.0, 1.0)), (33, Ev::Level(5.0))]);
        let built = build(&cache, 100, 10.0, (0.0, 1.0));
        assert_eq!(
            built.commands,
            vec![
                Cmd::Ramp(0.0, 0.0, 3.3, 33.0),
                Cmd::Flat(3.3, 5.0, 10.0, 5.0)
            ]
        );

        // a level that is not finite inside a signal with slopes is a flat
        // (drawn as undefined), whatever slope it carries
        let cache = cache_of_events(
            Timescale::new(1, TimescaleUnit::Seconds),
            &[
                (0, Ev::Slope(0.0, 1.0)),
                (30, Ev::Slope(f64::NAN, 1.0)),
                (60, Ev::Slope(1.0, 1.0)),
            ],
            None,
        );
        let built = build(&cache, 100, 10.0, (0.0, 1.0));
        assert_eq!(built.commands.len(), 3);
        assert_eq!(built.commands[0], Cmd::Ramp(0.0, 0.0, 3.0, 30.0));
        let Cmd::Flat(x0, v0, x1, v1) = built.commands[1] else {
            panic!("a flat: {:?}", built.commands)
        };
        assert_eq!((x0, x1), (3.0, 6.0));
        assert!(v0.is_nan() && v1.is_nan());
        assert_eq!(built.commands[2], Cmd::Ramp(6.0, 1.0, 10.0, 41.0));
    }

    #[test]
    fn a_piece_as_long_as_a_pixel_is_a_ramp() {
        // 10 ticks a pixel and an event on the first tick of each of the
        // first three: no pixel has an event inside it (the one on the tick
        // a pixel ends at is the next pixel's), so each piece is its line,
        // one pixel long, and none is a bar
        let cache = cache(&[
            (0, Ev::Slope(0.0, 1.0)),
            (10, Ev::Slope(5.0, -1.0)),
            (20, Ev::Level(0.5)),
        ]);
        let built = build(&cache, 100, 10.0, (0.0, 1.0));
        assert_eq!(
            built.commands,
            vec![
                Cmd::Ramp(0.0, 0.0, 1.0, 10.0),
                Cmd::Ramp(1.0, 5.0, 2.0, -5.0),
                Cmd::Flat(2.0, 0.5, 10.0, 0.5),
            ]
        );
        assert_eq!(built.viewport, (-5.0, 10.0));
    }

    /// The signal itself, the slow way: min and max of every value it takes
    /// in the time `a..=b` (not whole ticks: a pixel can be a fraction of
    /// one) and no later than `end`, the left limits before the events in it
    /// included.  `open`: `b` is the time of the next pixel's first tick, and
    /// an event on it is that pixel's (only what the piece before it had got
    /// to counts here).
    fn signal_extremes(
        events: &[(u64, f64, f64)],
        a: f64,
        b: f64,
        end: f64,
        open: bool,
    ) -> Option<(f64, f64)> {
        let mut extremes: Option<(f64, f64)> = None;
        let mut add = |value: f64| {
            extremes = Some(match extremes {
                Some((min, max)) => (min.min(value), max.max(value)),
                None => (value, value),
            });
        };
        for (i, &(t0, v0, slope)) in events.iter().enumerate() {
            let t0 = t0 as f64;
            let next = events.get(i + 1).map(|e| e.0 as f64);
            let value = |t: f64| if t == t0 { v0 } else { v0 + slope * (t - t0) };
            let from = a.max(t0);
            let to = b.min(end).min(next.unwrap_or(f64::INFINITY));
            if from > to || (from == to && Some(to) == next) {
                // (not in the range, or only its left limit on the first
                // moment of it, which is the range before's)
                continue;
            }
            if open && from == b {
                // (the event on the tick the next pixel starts with)
                continue;
            }
            add(value(from));
            add(value(to));
        }
        extremes
    }

    #[test]
    fn sloped_commands_show_the_signal_in_every_pixel() {
        // Signals, widths, zooms and positions from a fixed pseudo-random
        // sequence; for each, every pixel column of the commands against the
        // signal: what is drawn in a column are values the signal has there
        // (or within a tick of it: pixels start on whole ticks), and every
        // value the signal has there is between those drawn.
        struct Rng(u64);
        impl Rng {
            fn below(&mut self, n: u64) -> u64 {
                self.0 ^= self.0 << 13;
                self.0 ^= self.0 >> 7;
                self.0 ^= self.0 << 17;
                (self.0 >> 11) % n
            }
        }
        let mut rng = Rng(0x9E37_79B9_7F4A_7C15);
        let mut columns = 0u64;
        let mut kinds = [0u64; 3];

        for case in 0..3000 {
            // (every third signal is a dense one: many events in a pixel)
            let dense = case % 3 == 0;
            let count = 1 + rng.below(if dense { 400 } else { 30 });
            let mut t = rng.below(20);
            let mut events = Vec::new();
            let mut plain = Vec::new();
            for i in 0..count {
                let level = (rng.below(41) as f64 - 20.0) * 0.25;
                let slope = (rng.below(17) as f64 - 8.0) * 0.125;
                if slope == 0.0 || (i > 0 && rng.below(3) == 0) {
                    events.push((t, Ev::Level(level)));
                    plain.push((t, level, 0.0));
                } else {
                    events.push((t, Ev::Slope(level, slope)));
                    plain.push((t, level, slope));
                }
                t += 1 + match rng.below(if dense { 12 } else { 4 }) {
                    0 => rng.below(3),
                    1 => rng.below(30),
                    2 => rng.below(300),
                    _ => 0,
                };
            }
            let cache = cache(&events);
            if !cache.has_slopes() {
                continue;
            }
            let last = plain.last().unwrap().0;
            let end = (last + rng.below(200)).max(1);
            let width = [7.0f32, 50.0, 333.0, 1000.0][rng.below(4) as usize];
            // (a dense signal is looked at from far away more often)
            let zooms = if dense { 4 } else { 6 };
            let span = [2.0, 1.0, 0.5, 0.1, 0.013, 0.001][rng.below(zooms) as usize];
            let left = (rng.below(1400) as f64 - 200.0) / 1000.0;
            let view = (left, left + span);
            let built = build(&cache, end, width, view);

            // the time at a pixel, as the builder has it
            let range = TimeRange {
                start: BigInt::from(0),
                end: BigInt::from(end),
            };
            let mut viewport = Viewport::new();
            viewport.curr_left = Relative(view.0);
            viewport.curr_right = Relative(view.1);
            let time_at = |px: f64| viewport.as_absolute_time(px, width, &range).0;
            let ticks_per_px = time_at(1.0) - time_at(0.0);
            let end_time = end as f64;
            let context = |px: u32| {
                format!(
                    "case {case}, pixel {px} of {width} (ticks {} to {}), view {view:?}, \
                     end {end}\nevents {plain:?}\ncommands {:?}",
                    time_at(f64::from(px)),
                    time_at(f64::from(px) + 1.0),
                    built.commands
                )
            };

            // the commands are in the order of the pixels (a bar is its
            // whole pixel, also when a piece began inside it before the bar's
            // first event), and each piece of the signal is there once
            let place = |command: &Cmd| match *command {
                Cmd::Ramp(start, ..) | Cmd::Flat(start, ..) | Cmd::Range(start, ..) => {
                    start.floor()
                }
            };
            for pair in built.commands.windows(2) {
                assert!(
                    place(&pair[0]) <= place(&pair[1]) && pair[0] != pair[1],
                    "{:?} before {:?}\n{}",
                    pair[0],
                    pair[1],
                    context(0)
                );
            }

            for px in 0..width as u32 {
                let (x0, x1) = (f64::from(px), f64::from(px) + 1.0);
                let (a, b) = (time_at(x0), time_at(x1));

                // what the commands have in this column
                let mut shown: Vec<f64> = Vec::new();
                for command in &built.commands {
                    match *command {
                        Cmd::Ramp(start, start_val, end, end_val) => {
                            let (start, end) = (f64::from(start), f64::from(end));
                            if end < x0 || start > x1 {
                                continue;
                            }
                            kinds[0] += 1;
                            for x in [x0.clamp(start, end), x1.clamp(start, end)] {
                                shown.push(if x == start {
                                    start_val
                                } else if x == end {
                                    end_val
                                } else {
                                    start_val + (end_val - start_val) * (x - start) / (end - start)
                                });
                            }
                        }
                        Cmd::Flat(start, start_val, end, _) => {
                            if f64::from(end) < x0 || f64::from(start) > x1 {
                                continue;
                            }
                            kinds[1] += 1;
                            shown.push(start_val);
                        }
                        Cmd::Range(at, min, max) => {
                            if at as u32 == px {
                                kinds[2] += 1;
                                shown.push(min);
                                shown.push(max);
                            }
                        }
                    }
                }

                // every value shown is one the signal has in the column, give
                // or take a tick (and what a pixel position can be off by)
                let slack = 1.0 + 0.01 * ticks_per_px + 1e-9;
                let near = signal_extremes(&plain, a - slack, b + slack, end_time, false);
                for value in &shown {
                    let Some((min, max)) = near else {
                        panic!("{value} is drawn where there is no signal\n{}", context(px));
                    };
                    assert!(
                        *value >= min - 1e-6 && *value <= max + 1e-6,
                        "{value} is drawn, the signal is within {min}..{max}\n{}",
                        context(px)
                    );
                }

                // every value the signal has in the column is within what is
                // shown.  A column of a tick or more ends where its last tick
                // does; the tick after is the next column's.
                let last_tick = b.floor();
                let has_bar = built
                    .commands
                    .iter()
                    .any(|c| matches!(*c, Cmd::Range(at, ..) if at as u32 == px));
                let extremes = if has_bar {
                    // A bar is of the whole ticks of its column, and of what
                    // the piece before an event on the next column's first
                    // tick had got to.  (Where no event is there, the piece
                    // goes on into the next column, which starts with the
                    // value it has on that tick.)
                    let ticks = signal_extremes(&plain, a, last_tick - 1.0, end_time, false);
                    let limit = plain
                        .windows(2)
                        .find(|w| w[1].0 as f64 == last_tick && last_tick <= end_time)
                        .map(|w| {
                            let (t0, v0, slope) = w[0];
                            v0 + slope * (last_tick - t0 as f64)
                        });
                    match (ticks, limit) {
                        (Some((min, max)), Some(limit)) => Some((min.min(limit), max.max(limit))),
                        (ticks, _) => ticks,
                    }
                } else if last_tick > a {
                    signal_extremes(&plain, a, last_tick, end_time, true)
                } else {
                    signal_extremes(&plain, a, b, end_time, false)
                };
                let Some((min, max)) = extremes else {
                    continue;
                };
                columns += 1;
                let shown_min = shown.iter().copied().fold(f64::INFINITY, f64::min);
                let shown_max = shown.iter().copied().fold(f64::NEG_INFINITY, f64::max);
                // (slopes are at most 1 per tick)
                let tolerance = 1e-6 + 2e-3 * ticks_per_px.max(1e-3);
                assert!(
                    shown_min <= min + tolerance && shown_max >= max - tolerance,
                    "the signal is within {min}..{max}, shown is {shown_min}..{shown_max}\n{}",
                    context(px)
                );
            }
        }
        // (the test is of something: columns of each kind were looked at)
        assert!(columns > 100_000, "{columns}");
        // (ramps, flats, bars)
        assert!(
            kinds[0] > 100_000 && kinds[1] > 100_000 && kinds[2] > 10_000,
            "{kinds:?}"
        );
    }
}
