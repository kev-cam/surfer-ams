//! Analog signal rendering: command generation and waveform drawing.

use crate::analog_signal_cache::{
    AnalogSignalCache, CacheQueryResult, NAN_UNDEF, NAN_UNRECORDED, Piece, is_nan_highimp,
    is_nan_unrecorded,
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
use std::fmt::Write as _;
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
                    sample_edges: vec![],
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
                sample_edges: vec![],
                display_id,
                local_commands,
                local_msgs: vec![Message::BuildAnalogCache {
                    display_id,
                    cache_key,
                }],
            });
        }
    };

    // The logic view of the signal: from the same cache
    if render_mode.settings.view == crate::displayed_item::AnalogView::Logic {
        let local_msgs = if rebuild {
            vec![Message::BuildAnalogCache {
                display_id,
                cache_key,
            }]
        } else {
            vec![]
        };
        // (an out-of-date cache is not run on past its end, as below)
        let mut last_time = range.end.to_u64().unwrap_or(0);
        if rebuild || wave_container.signals_behind_time_table() {
            last_time = last_time.min(cache.max_timestamp);
        }
        let time_at = |px: f64| {
            viewport
                .as_absolute_time(px, view_width, range)
                .0
                .to_u64()
                .unwrap_or(0)
        };
        return Some(crate::pwl_views::logic_draw_commands(
            cache,
            &render_mode.settings,
            time_at,
            view_width,
            last_time,
            display_id,
            local_msgs,
            crate::pwl_views::is_clock_name(&displayed_variable.variable_ref),
        ));
    }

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
    // (what the numbers of the signal are numbers of, where the waveform
    // says: it goes on the labels of the scale)
    builder.unit = wave_container
        .physical_unit(&displayed_variable.variable_ref)
        .filter(|unit| !unit.trim().is_empty());
    let mut analog_commands = builder.build();
    // (the dots of the data points, where they are asked for)
    if render_mode.settings.show_points
        && let AnalogDrawingCommands::Ready { points, .. } = &mut analog_commands
    {
        let cap =
            (rebuild || wave_container.signals_behind_time_table()).then_some(cache.max_timestamp);
        *points = data_points(cache, viewport, range, view_width, cap);
    }
    // (the other run's line in this row, when two runs are compared)
    if let AnalogDrawingCommands::Ready { compare, .. } = &mut analog_commands {
        *compare = compare_commands(
            displayed_variable,
            waves,
            viewport,
            range,
            view_width,
            render_mode.settings,
        )
        .map(Box::new);
    }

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
        sample_edges: vec![],
        display_id,
        local_commands,
        local_msgs,
    })
}

/// The line of the row this one is compared with (`diff_with`: the same
/// signal of the other run), from that row's cache, if it has one ready:
/// drawn over the same viewport, with this row's settings
fn compare_commands(
    displayed_variable: &DisplayedVariable,
    waves: &WaveData,
    viewport: &Viewport,
    range: &TimeRange,
    view_width: f32,
    settings: AnalogSettings,
) -> Option<AnalogDrawingCommands> {
    let other = displayed_variable.compare_with?;
    let crate::displayed_item::DisplayedItem::Variable(v) = waves.displayed_items.get(&other)?
    else {
        return None;
    };
    let entry = v.analog.as_ref()?.cache.as_ref()?;
    if entry.generation != waves.cache_generation {
        return None;
    }
    let cache = entry.get()?;
    let mut builder = CommandBuilder::new(cache, viewport, range, view_width, settings, None);
    if entry.signal_generation != waves.signal_generation
        || waves
            .inner
            .as_waves()
            .is_some_and(crate::wave_container::WaveContainer::signals_behind_time_table)
    {
        builder.end_cap = Some(cache.max_timestamp);
    }
    let built = builder.build();
    matches!(built, AnalogDrawingCommands::Ready { .. }).then_some(built)
}

/// Data points closer together than this, pixels on average, are not
/// dotted: the dots would be one line
const POINTS_MIN_SPACING: f32 = 4.0;

/// The data points of `cache` in view, as (pixel, value), drawn no further
/// than `cap` (an out-of-date cache's end); none where there are more than
/// one per `POINTS_MIN_SPACING` pixels
fn data_points(
    cache: &AnalogSignalCache,
    viewport: &Viewport,
    range: &TimeRange,
    view_width: f32,
    cap: Option<u64>,
) -> Vec<(f32, f64)> {
    let time_at = |px: f64| {
        viewport
            .as_absolute_time(px, view_width, range)
            .0
            .to_u64()
            .unwrap_or(0)
    };
    let start = time_at(0.0);
    let mut end = time_at(f64::from(view_width));
    if let Some(cap) = cap {
        end = end.min(cap);
    }
    let most = (view_width / POINTS_MIN_SPACING).max(0.0) as usize;
    cache
        .samples_in(start, end, most)
        .unwrap_or_default()
        .into_iter()
        .map(|(t, v)| {
            (
                viewport.pixel_from_time(&BigInt::from(t), view_width, range),
                v,
            )
        })
        .collect()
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
        unit,
        compare,
        points,
    } = analog_commands
    else {
        draw_building_indicator(offset, height_scaling_factor, ctx);
        return;
    };

    // (with the other run's line: one scale for both)
    let other = match compare.as_deref() {
        Some(AnalogDrawingCommands::Ready {
            viewport_min,
            viewport_max,
            global_min,
            global_max,
            values,
            min_valid_pixel,
            max_valid_pixel,
            ..
        }) => Some((
            (*viewport_min, *viewport_max, *global_min, *global_max),
            values,
            (*min_valid_pixel, *max_valid_pixel),
        )),
        _ => None,
    };
    let both = |a: f64, b: Option<f64>, f: fn(f64, f64) -> f64| b.map_or(a, |b| f(a, b));
    let (min_val, max_val) = select_value_range(
        both(*viewport_min, other.map(|o| o.0.0), f64::min),
        both(*viewport_max, other.map(|o| o.0.1), f64::max),
        both(*global_min, other.map(|o| o.0.2), f64::min),
        both(*global_max, other.map(|o| o.0.3), f64::max),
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
    // (the grid of the scale goes under the lines)
    let ticks = scale_ticks(&render_ctx, ctx);
    if let Some((ticks, _)) = &ticks {
        draw_grid(&render_ctx, ticks, ctx);
    }

    if let Some((_, values, (lo_px, hi_px))) = other {
        let faint = ctx.theme.foreground.gamma_multiply(0.45);
        let other_ctx = RenderContext::new(
            faint,
            min_val,
            max_val,
            lo_px,
            hi_px,
            offset,
            height_scaling_factor,
            None,
            ctx,
        );
        match analog_settings.render_style {
            crate::displayed_item::AnalogRenderStyle::Step => {
                let mut strategy = StepStrategy::default();
                render_with_strategy(values, &other_ctx, &mut strategy, ctx);
            }
            crate::displayed_item::AnalogRenderStyle::Interpolated => {
                let mut strategy = InterpolatedStrategy::default();
                render_with_strategy(values, &other_ctx, &mut strategy, ctx);
            }
        }
    }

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

    draw_points(&render_ctx, points, ctx);

    match &ticks {
        Some((ticks, step_exp)) => {
            draw_tick_labels(&render_ctx, ticks, *step_exp, unit.as_deref(), ctx);
        }
        None => draw_amplitude_labels(&render_ctx, unit.as_deref(), ctx),
    }
}

/// The radius of the dot at a data point, points
const POINT_RADIUS: f32 = 2.5;

/// The dots of the data points (`AnalogSettings::show_points`): one at each
/// sample, where its value is.  The builder leaves `points` empty where
/// they are too close together to be told apart.
fn draw_points(render_ctx: &RenderContext, points: &[(f32, f64)], ctx: &mut DrawingContext) {
    for &(px, value) in points {
        if value.is_finite() {
            let at = render_ctx.to_screen(px, value, ctx);
            ctx.painter
                .circle_filled(at, POINT_RADIUS, render_ctx.stroke.color);
        }
    }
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
    /// The physical unit of the signal ("V", "A", ...), if it has one
    unit: Option<String>,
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
            unit: None,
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
                // (as a value that is not finite inside the range: the mark
                // of a span that was not recorded stays that, unless the
                // range has a NaN or an infinity of the signal's own)
                max = if is_nan_unrecorded(limit) && (max.is_finite() || is_nan_unrecorded(max)) {
                    NAN_UNRECORDED
                } else {
                    NAN_UNDEF
                };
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
            unit: self.unit,
            compare: None,
            points: vec![],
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
            unit: self.unit,
            compare: None,
            points: vec![],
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
        if is_nan_unrecorded(value) {
            self.draw_not_recorded(start_x, end_x, ctx);
            return;
        }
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

    /// A span in which the signal was not recorded.  It is not a value the
    /// signal had (those are the blocks of [`Self::draw_undefined`]): there
    /// is nothing to show, and that is what it looks like -- no trace, and
    /// the row hatched in the grey of the theme's weak values, faint enough
    /// to be told from data at a glance.
    ///
    /// The hatching is fixed to the row (lines at 45 degrees, `HATCH_SPACING`
    /// apart, through multiples of it along the row's top edge), not to the
    /// span: spans drawn side by side, pixel by pixel when zoomed out, make
    /// one pattern.
    pub fn draw_not_recorded(&self, start_x: f32, end_x: f32, ctx: &mut DrawingContext) {
        const HATCH_SPACING: f32 = 8.0;
        const HATCH_OPACITY: f32 = 0.55;
        const BAND_OPACITY: f32 = 0.10;

        // (only what is in view: a span can begin or end far outside it)
        let x0 = start_x.max(0.0);
        let x1 = end_x.min(ctx.cfg.canvas_size.x);
        let height = self.line_height * self.height_scale;
        if x0.is_nan() || x1.is_nan() || x1 <= x0 || height.is_nan() || height <= 0.0 {
            return;
        }
        let color = crate::drawing_canvas::apply_brightness_shift(
            ctx.theme.variable_weak,
            self.brightness_shift,
            ctx.theme.canvas_colors.background,
        );
        let top = self.offset;
        ctx.painter.rect_filled(
            Rect::from_min_max((ctx.to_screen)(x0, top), (ctx.to_screen)(x1, top + height)),
            CornerRadius::ZERO,
            color.gamma_multiply(BAND_OPACITY),
        );
        // The line through `c` on the top edge is x + (y - top) = c: it
        // runs from (c - height, bottom) up to (c, top), and what the span
        // has of it is between x0 and x1.
        let stroke = Stroke::new(1.0, color.gamma_multiply(HATCH_OPACITY));
        let mut k = (x0 / HATCH_SPACING).floor() + 1.0;
        loop {
            let c = k * HATCH_SPACING;
            let from = x0.max(c - height);
            let to = x1.min(c);
            if from >= x1 {
                break;
            }
            if to > from {
                ctx.painter.add(PathShape::line(
                    vec![
                        (ctx.to_screen)(from, top + (c - from)),
                        (ctx.to_screen)(to, top + (c - to)),
                    ],
                    stroke,
                ));
            }
            k += 1.0;
        }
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
///
/// Two decimals whatever the value: this is what the labels of the scale
/// were, and what they still are wherever it says both bounds exactly (see
/// [`amplitude_labels`]).
fn format_amplitude_value(value: f64) -> String {
    let abs_val = value.abs();
    if abs_val == 0.0 {
        "0.00".to_string()
    } else if !(SCIENTIFIC_THRESHOLD_LOW..SCIENTIFIC_THRESHOLD_HIGH).contains(&abs_val) {
        format!("{value:.2e}")
    } else {
        format!("{value:.2}")
    }
}

/// Values from here on are written with an exponent or a unit prefix
const SCIENTIFIC_THRESHOLD_HIGH: f64 = 1e4;
/// Values below this are written with an exponent or a unit prefix
const SCIENTIFIC_THRESHOLD_LOW: f64 = 1e-3;

/// The decimal digits of a finite number other than zero, as its shortest
/// text has them (the fewest digits that read back as the same number,
/// which is how the value is shown everywhere else): the number is
/// `d0.d1d2... x 10^exp`.
struct Decimal {
    digits: Vec<u8>,
    exp: i32,
}

impl Decimal {
    fn of(value: f64) -> Self {
        let text = format!("{:e}", value.abs());
        let (mantissa, exp) = text.split_once('e').unwrap_or((&text, "0"));
        Self {
            digits: mantissa
                .bytes()
                .filter(u8::is_ascii_digit)
                .map(|digit| digit - b'0')
                .collect(),
            exp: exp.parse().unwrap_or(0),
        }
    }

    /// The number divided by `10^shift`, with `decimals` digits after the
    /// point (no sign).  It is rounded on its decimal digits, a half away
    /// from zero: 10.625 is 10.63 and not, as the binary number rounded to
    /// even has it, 10.62.
    fn fixed(&self, shift: i32, decimals: usize) -> String {
        // digits kept: those worth 10^-decimals or more
        let keep = i64::from(self.exp) - i64::from(shift) + 1 + decimals as i64;
        let mut kept: Vec<u8> = match usize::try_from(keep) {
            Ok(keep) => {
                let mut kept: Vec<u8> = self.digits.iter().copied().take(keep).collect();
                kept.resize(keep, 0);
                if self.digits.get(keep).is_some_and(|next| *next >= 5) {
                    let mut at = keep;
                    loop {
                        if at == 0 {
                            kept.insert(0, 1);
                            break;
                        }
                        at -= 1;
                        if kept[at] == 9 {
                            kept[at] = 0;
                        } else {
                            kept[at] += 1;
                            break;
                        }
                    }
                }
                kept
            }
            Err(_) => Vec::new(), // less than half of the last digit shown
        };
        // (at least one digit before the point)
        while kept.len() < decimals + 1 {
            kept.insert(0, 0);
        }
        let mut text: String = kept.iter().map(|digit| char::from(b'0' + digit)).collect();
        if decimals > 0 {
            text.insert(text.len() - decimals, '.');
        }
        text
    }
}

/// The SI prefix for `10^exp` (`exp` a multiple of 3 from -30 to 30)
fn si_prefix(exp: i32) -> Option<&'static str> {
    const PREFIXES: [&str; 21] = [
        "q", "r", "y", "z", "a", "f", "p", "n", "\u{3bc}", "m", "", "k", "M", "G", "T", "P", "E",
        "Z", "Y", "R", "Q",
    ];
    if exp % 3 != 0 {
        return None;
    }
    usize::try_from(exp / 3 + 10)
        .ok()
        .and_then(|index| PREFIXES.get(index).copied())
}

/// True for a unit that takes SI prefixes as it stands: the symbol of a
/// unit, without a prefix of its own.  A unit is free text in a store, and
/// "mV", "dB" or "V/V" with a prefix in front would be another unit or none.
fn takes_si_prefix(unit: &str) -> bool {
    const UNITS: [&str; 33] = [
        "V", "A", "W", "Hz", "\u{3a9}", "\u{2126}", "Ohm", "ohm", "F", "H", "s", "S", "C", "J",
        "K", "T", "Wb", "N", "Pa", "m", "g", "VA", "var", "eV", "lm", "lx", "cd", "mol", "Bq",
        "Gy", "Sv", "rad", "sr",
    ];
    UNITS.contains(&unit)
}

/// One bound of the scale as (number, what follows it: nothing, or a blank,
/// a prefix and the unit).  `range_exp`: the scale spans `10^range_exp` or
/// more.  The number has the decimals it takes to show a tenth of that, two
/// at least; a value too large or too small to be written out
/// (`SCIENTIFIC_THRESHOLD_*`) has the SI prefix of its unit, or an exponent
/// where there is no unit that takes one.
fn amplitude_label(value: f64, range_exp: i32, unit: Option<&str>) -> (String, String) {
    let plain_unit = unit.map_or_else(String::new, |unit| format!(" {unit}"));
    if value == 0.0 {
        return ("0.00".to_string(), plain_unit);
    }
    let decimal = Decimal::of(value);
    let sign = if value < 0.0 { "-" } else { "" };
    let written_out = (SCIENTIFIC_THRESHOLD_LOW..SCIENTIFIC_THRESHOLD_HIGH).contains(&value.abs());
    let prefixed = unit.is_some_and(takes_si_prefix);
    // The power of ten the number is divided by; one more step of it when
    // rounding takes the number to the next power (9.999e4 is 1.00e5)
    let mut shift = if written_out {
        0
    } else if prefixed && si_prefix(decimal.exp.div_euclid(3) * 3).is_some() {
        decimal.exp.div_euclid(3) * 3
    } else {
        decimal.exp
    };
    loop {
        let prefix = if written_out || !prefixed {
            None
        } else {
            si_prefix(shift)
        };
        // digits before the point, and no more than 17 digits in all (an
        // f64 has no more to show)
        let before = (decimal.exp - shift + 1).max(1);
        let decimals = (1 - range_exp + shift).clamp(2, (17 - before).max(2)) as usize;
        let number = decimal.fixed(shift, decimals);
        let digits_before = number.find('.').unwrap_or(number.len());
        let step = match prefix {
            _ if written_out => None,
            Some(_) => (digits_before > 3 && si_prefix(shift + 3).is_some()).then_some(3),
            None => (digits_before > 1).then_some(1),
        };
        if let Some(step) = step {
            shift += step;
            continue;
        }
        // (a number that rounds to nothing has no sign)
        let sign = if number.bytes().any(|b| (b'1'..=b'9').contains(&b)) {
            sign
        } else {
            ""
        };
        return match prefix {
            _ if written_out => (format!("{sign}{number}"), plain_unit),
            Some(prefix) => (
                format!("{sign}{number}"),
                format!(" {prefix}{}", unit.unwrap_or_default()),
            ),
            None => (format!("{sign}{number}e{shift}"), plain_unit),
        };
    }
}

/// The labels of the two ends of the scale of an analog row, each as
/// (number, what follows it).  `unit`: the physical unit of the signal, if
/// it has one.
///
/// Where two decimals of each bound say it exactly, and the two differ,
/// that is the label, as it always was.  Elsewhere the number of digits is
/// taken from the range shown: enough of them that a tenth of the range can
/// be read, so that the two labels of a narrow range around a large value
/// differ ("1.000000" and "1.000018", not "1.00" twice), each rounded as a
/// decimal number.
fn amplitude_labels(min: f64, max: f64, unit: Option<&str>) -> [(String, String); 2] {
    let old = [format_amplitude_value(min), format_amplitude_value(max)];
    let says = |text: &str, value: f64| text.parse::<f64>().is_ok_and(|read| read == value);
    // (with a unit that takes a prefix, an exponent is not how it is said)
    let exponents =
        unit.is_some_and(takes_si_prefix) && old.iter().any(|label| label.contains('e'));
    if old[0] != old[1] && says(&old[0], min) && says(&old[1], max) && !exponents {
        let unit = unit.map_or_else(String::new, |unit| format!(" {unit}"));
        return old.map(|label| (label, unit.clone()));
    }
    let range = max - min;
    let range = if range.is_finite() && range > 0.0 {
        range
    } else {
        // (bounds so far apart that their distance is no number)
        min.abs().max(max.abs()).max(f64::MIN_POSITIVE)
    };
    // The power of ten of the range, of its first two digits rounded: the
    // difference of two bounds a thousandth apart is 0.00099999..., which
    // is a thousandth here
    let range_exp = format!("{range:.1e}")
        .split_once('e')
        .and_then(|(_, exp)| exp.parse().ok())
        .unwrap_or(0);
    [
        amplitude_label(min, range_exp, unit),
        amplitude_label(max, range_exp, unit),
    ]
}

fn draw_amplitude_labels(render_ctx: &RenderContext, unit: Option<&str>, ctx: &mut DrawingContext) {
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
    let [(min_number, min_unit), (max_number, max_unit)] =
        amplitude_labels(render_ctx.min_val, render_ctx.max_val, unit);

    if render_ctx.height_scale < SPLIT_LABEL_HEIGHT_THRESHOLD {
        // (the unit once, where both bounds are in the same)
        let combined_text = if min_unit == max_unit {
            format!("[{min_number}, {max_number}]{min_unit}")
        } else {
            format!("[{min_number}{min_unit}, {max_number}{max_unit}]")
        };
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
        let max_text = format!("{max_number}{max_unit}");
        let min_text = format!("{min_number}{min_unit}");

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

/// A quantity to four significant digits, with the SI prefix of its unit
/// where the unit takes one ("134.0 mV", "2.500 V"; "1.234e7" without a
/// unit): how a value read off a row is said
pub(crate) fn format_quantity(value: f64, unit: Option<&str>) -> String {
    if !value.is_finite() {
        return format!("{value}");
    }
    let range_exp = if value == 0.0 {
        0
    } else {
        Decimal::of(value).exp - 2
    };
    let (number, after) = amplitude_label(value, range_exp, unit);
    format!("{number}{after}")
}

/// What a row reads at the cursor against each marker: the value at each,
/// and the difference with the slope between them.  `cursor`: the cursor's
/// time as text and the value there; `markers`: each marker's name, time as
/// text, value there and time from it to the cursor in seconds.
pub(crate) fn marker_delta_text(
    cursor: (&str, f64),
    markers: &[(String, String, f64, f64)],
    unit: Option<&str>,
) -> String {
    let mut text = format!("Cursor ({}): {}", cursor.0, format_quantity(cursor.1, unit));
    for (name, time, value, dt) in markers {
        let dy = cursor.1 - value;
        let _ = write!(
            text,
            "\n{name} ({time}): {}\n    Δ cursor − marker: {}{}",
            format_quantity(*value, unit),
            if dy > 0.0 { "+" } else { "" },
            format_quantity(dy, unit)
        );
        if *dt != 0.0 && dy.is_finite() {
            let _ = write!(text, ", slope {}/s", format_quantity(dy / dt, unit));
        }
    }
    text
}

/// The height a row has for each tick of its scale, in lines of text: no
/// more ticks than leave this much room for each
const TICK_SPACING_LINES: f32 = 2.2;
/// The most ticks a scale has, however tall its row
const MOST_TICKS: usize = 7;

/// The values of the ticks of a scale from `min` to `max`, at most `most`
/// of them: the multiples, between the two, of a step of 1, 2 or 5 times a
/// power of ten, the smallest such step that leaves no more than `most`.
/// Returned with the power of ten of the step.  `None` where not two fit:
/// bounds that are no numbers, or not in order, or too few ticks asked for.
fn tick_values(min: f64, max: f64, most: usize) -> Option<(Vec<f64>, i32)> {
    if !(min.is_finite() && max.is_finite()) || max <= min || most < 2 {
        return None;
    }
    let raw = (max - min) / (most - 1) as f64;
    if !(raw.is_finite() && raw > 0.0) {
        return None;
    }
    // (log10 can be a hair off at a power of ten: the next mantissa up
    // covers it)
    let mut exp = raw.log10().floor() as i32;
    let (step, step_exp) = loop {
        let power = 10f64.powi(exp);
        if let Some(m) = [1.0, 2.0, 5.0]
            .into_iter()
            .find(|m| m * power >= raw * (1.0 - 1e-9))
        {
            break (m * power, exp);
        }
        exp += 1;
    };
    if !(step.is_finite() && step > 0.0) {
        return None;
    }
    let first = (min / step - 1e-9).ceil();
    let last = (max / step + 1e-9).floor();
    if !(first.is_finite() && last.is_finite()) || last < first + 1.0 {
        return None;
    }
    // (k times the step, not a sum, so that no error builds up; a tick a
    // rounding away from zero is zero)
    let ticks: Vec<f64> = (first as i64..=last as i64)
        .map(|k| k as f64 * step)
        .map(|v| if v.abs() < step * 1e-9 { 0.0 } else { v })
        .collect();
    (ticks.len() <= most).then_some((ticks, step_exp))
}

/// The labels of the ticks `ticks`, whose step is a power of ten times 1, 2
/// or 5 with `step_exp` its power (see [`tick_values`]), each as (number,
/// what follows it).  All of them are written alike, with the decimals that
/// tell one tick from the next and no more: with one SI prefix of the unit
/// where it takes one, written out where the largest is from 0.001 to
/// 9999, and with one exponent elsewhere.
fn tick_labels(ticks: &[f64], step_exp: i32, unit: Option<&str>) -> Vec<(String, String)> {
    let plain_unit = unit.map_or_else(String::new, |unit| format!(" {unit}"));
    let largest = ticks.iter().fold(0.0f64, |a, v| a.max(v.abs()));
    let largest_exp = if largest > 0.0 {
        Decimal::of(largest).exp
    } else {
        step_exp
    };
    let prefixed = unit.is_some_and(takes_si_prefix);
    let prefix_shift = largest_exp.div_euclid(3) * 3;
    // (the power of ten the numbers are divided by, what follows each
    // number, and whether that power is written as an exponent)
    let (shift, after, exponent) = match (prefixed, si_prefix(prefix_shift)) {
        (true, Some(prefix)) => (
            prefix_shift,
            format!(" {prefix}{}", unit.unwrap_or_default()),
            false,
        ),
        _ if largest == 0.0
            || (SCIENTIFIC_THRESHOLD_LOW..SCIENTIFIC_THRESHOLD_HIGH).contains(&largest) =>
        {
            (0, plain_unit.clone(), false)
        }
        _ => (largest_exp, plain_unit.clone(), true),
    };
    let decimals = usize::try_from(shift - step_exp).unwrap_or(0);
    ticks
        .iter()
        .map(|&value| {
            // (zero is zero in any prefix: it has the unit as it is)
            if value == 0.0 {
                let number = if exponent || shift != 0 {
                    "0".to_string()
                } else {
                    Decimal {
                        digits: vec![0],
                        exp: 0,
                    }
                    .fixed(0, decimals)
                };
                return (number, plain_unit.clone());
            }
            let number = {
                let fixed = Decimal::of(value).fixed(shift, decimals);
                // (a number that rounds to nothing has no sign)
                let sign = if value < 0.0 && fixed.bytes().any(|b| (b'1'..=b'9').contains(&b)) {
                    "-"
                } else {
                    ""
                };
                if exponent {
                    format!("{sign}{fixed}e{shift}")
                } else {
                    format!("{sign}{fixed}")
                }
            };
            (number, after.clone())
        })
        .collect()
}

/// The ticks of the scale of a row, as [`tick_values`] has them, where the
/// row is tall enough for a scale of two or more (`None`: it has only the
/// labels of its two ends, [`draw_amplitude_labels`])
fn scale_ticks(render_ctx: &RenderContext, ctx: &DrawingContext) -> Option<(Vec<f64>, i32)> {
    const SPLIT_LABEL_HEIGHT_THRESHOLD: f32 = 2.0;
    if render_ctx.height_scale < SPLIT_LABEL_HEIGHT_THRESHOLD {
        return None;
    }
    let height = render_ctx.line_height * render_ctx.height_scale;
    let per_tick = ctx.cfg.text_size * TICK_SPACING_LINES;
    if !(height.is_finite() && per_tick > 0.0) {
        return None;
    }
    let most = ((height / per_tick).floor() as usize).min(MOST_TICKS);
    tick_values(render_ctx.min_val, render_ctx.max_val, most)
}

/// The lines of the grid of a row's scale, faint, across the canvas
fn draw_grid(render_ctx: &RenderContext, ticks: &[f64], ctx: &mut DrawingContext) {
    const GRID_OPACITY: f32 = 0.15;
    let stroke = Stroke::new(1.0, ctx.theme.foreground.gamma_multiply(GRID_OPACITY));
    for &tick in ticks {
        let left = render_ctx.to_screen(0.0, tick, ctx);
        let right = render_ctx.to_screen(ctx.cfg.canvas_size.x, tick, ctx);
        ctx.painter.line_segment([left, right], stroke);
    }
}

/// The labels of the ticks of a row's scale, at the right edge of the
/// canvas, each on its line of the grid (the two at the ends kept inside the
/// row)
fn draw_tick_labels(
    render_ctx: &RenderContext,
    ticks: &[f64],
    step_exp: i32,
    unit: Option<&str>,
    ctx: &mut DrawingContext,
) {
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
    let top = (ctx.to_screen)(0.0, render_ctx.offset).y;
    let bottom = (ctx.to_screen)(
        0.0,
        render_ctx.offset + render_ctx.line_height * render_ctx.height_scale,
    )
    .y;
    let right = ctx.cfg.canvas_size.x - 5.0;
    for (&tick, (number, after)) in ticks.iter().zip(tick_labels(ticks, step_exp, unit)) {
        let text = format!("{number}{after}");
        let galley = ctx
            .painter
            .layout_no_wrap(text.clone(), font.clone(), text_color);
        let size = galley.size();
        let at = render_ctx.to_screen(right, tick, ctx);
        let y = (at.y - size.y * 0.5)
            .min(bottom - size.y - 1.0)
            .max(top + 1.0);
        let min = Pos2::new(at.x - size.x, y);
        ctx.painter.rect_filled(
            Rect::from_min_size(
                Pos2::new(min.x - 2.0, min.y - 1.0),
                Vec2::new(size.x + 4.0, size.y + 2.0),
            ),
            CornerRadius::same(2),
            bg_color,
        );
        ctx.painter
            .text(min, Align2::LEFT_TOP, text, font.clone(), text_color);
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

    /// The numbers of a command bit for bit: a NaN has a payload, which is
    /// what tells a span that was not recorded from a NaN of the signal
    fn bits(cmd: &Cmd) -> (&'static str, Vec<u64>) {
        match *cmd {
            Cmd::Flat(_, a, _, b) => ("flat", vec![a.to_bits(), b.to_bits()]),
            Cmd::Range(_, a, b) => ("range", vec![a.to_bits(), b.to_bits()]),
            Cmd::Ramp(_, a, _, b) => ("ramp", vec![a.to_bits(), b.to_bits()]),
        }
    }

    /// A span that was not recorded reaches the drawing as what it is, in a
    /// row of levels and in a row with slopes, as a span of its own and
    /// inside a pixel with other events; a NaN of the signal stays a NaN.
    #[test]
    fn a_span_not_recorded_is_not_drawn_as_a_bad_value() {
        let unrecorded = NAN_UNRECORDED.to_bits();
        let undef = NAN_UNDEF.to_bits();
        let nan = f64::NAN.to_bits();
        let mut events = vec![
            (0, Ev::Level(1.0)),
            (310, Ev::Level(NAN_UNRECORDED)),
            (320, Ev::Level(1.5)),
            (330, Ev::Level(NAN_UNRECORDED)),
            (500, Ev::Level(2.0)),
            (610, Ev::Level(f64::NAN)),
            (620, Ev::Level(NAN_UNRECORDED)),
            (630, Ev::Level(3.0)),
            (850, Ev::Level(3.5)),
            (860, Ev::Level(NAN_UNRECORDED)),
            (900, Ev::Level(4.0)),
        ];
        for sloped in [false, true] {
            if sloped {
                // (the same levels in a signal that has a slope later on)
                events.push((5000, Ev::Slope(4.0, 1.0)));
            }
            let cache = cache(&events);
            assert_eq!(cache.has_slopes(), sloped);

            // 10 ticks a pixel: every event has its pixel, and each span is
            // a flat piece with the bits of what it is
            let built = build(&cache, 1000, 100.0, (0.0, 1.0));
            let flats: Vec<u64> = built
                .commands
                .iter()
                .map(|cmd| {
                    let (kind, values) = bits(cmd);
                    assert_eq!(kind, "flat", "{sloped}: {:?}", built.commands);
                    values[0]
                })
                .collect();
            assert_eq!(
                flats,
                vec![
                    1.0f64.to_bits(),
                    unrecorded,
                    1.5f64.to_bits(),
                    unrecorded,
                    2.0f64.to_bits(),
                    nan,
                    unrecorded,
                    3.0f64.to_bits(),
                    3.5f64.to_bits(),
                    unrecorded,
                    4.0f64.to_bits(),
                ],
                "{sloped}"
            );
            // (the scale is of the values there are)
            assert_eq!(built.viewport, (1.0, 4.0), "{sloped}");

            // 100 ticks a pixel.  Pixel 3 has recorded values and spans
            // that were not: it says so.  Pixel 6 also has a NaN of the
            // signal: that is what it shows, as it always did.  Pixel 8
            // ends in a span not recorded that runs exactly to the pixel's
            // end, where the next event is.
            let built = build(&cache, 1000, 10.0, (0.0, 1.0));
            let range = |px: f32| {
                built
                    .commands
                    .iter()
                    .find_map(|cmd| match cmd {
                        Cmd::Range(at, min, max) if *at == px => Some((*min, max.to_bits())),
                        _ => None,
                    })
                    .unwrap_or_else(|| panic!("{sloped}: no bar at {px}: {:?}", built.commands))
            };
            assert_eq!(range(3.0), (1.5, unrecorded), "{sloped}");
            assert_eq!(range(6.0).1, undef, "{sloped}");
            assert_eq!(range(8.0), (3.5, unrecorded), "{sloped}");
        }
    }

    /// What the two ends of a scale are labelled, as one text each
    fn labels(min: f64, max: f64, unit: Option<&str>) -> (String, String) {
        let [(low, low_unit), (high, high_unit)] = amplitude_labels(min, max, unit);
        (format!("{low}{low_unit}"), format!("{high}{high_unit}"))
    }

    fn texts(low: &str, high: &str) -> (String, String) {
        (low.to_string(), high.to_string())
    }

    /// Where two decimals said both bounds exactly, the labels are what they
    /// were, to the letter (the pictures of every such row stay as they are)
    #[test]
    fn exact_two_decimal_labels_are_kept() {
        for (min, max) in [
            (0.0, 19.0),
            (-0.5, 0.5),
            (0.0, 1.0),
            (0.0, 0.05),
            (0.25, 0.26),
            (-128.0, 127.0),
            (0.0, 255.0),
            (0.0, 9999.0),
            (-1.5, 2.25),
            (0.0, 20000.0),
            (100.0, 20000.0),
            (-1e9, 1e9),
            (0.0, 1.5e-5),
            (-2.5e-7, 0.0),
        ] {
            assert_eq!(
                labels(min, max, None),
                (format_amplitude_value(min), format_amplitude_value(max)),
                "{min} {max}"
            );
        }
        assert_eq!(labels(0.0, 19.0, None), texts("0.00", "19.00"));
        assert_eq!(labels(-1e9, 1e9, None), texts("-1.00e9", "1.00e9"));
        assert_eq!(labels(0.0, 1.5e-5, None), texts("0.00", "1.50e-5"));

        // Every pair of bounds that two decimals say exactly, and that
        // differ, on a grid of hundredths: nothing but the old text.  And
        // wherever the range is a tenth or more, bounds that two decimals
        // do not say exactly have the old text too, which was right (no
        // bound here is a tie of the third decimal, and none rounds to
        // nothing: that was "-0.00" for a negative one, and is "0.00").
        let mut kept = 0;
        let mut same = 0;
        for a in -300i32..300 {
            for step in [1, 7, 50, 333, 2999] {
                let (min, max) = (f64::from(a) / 100.0, f64::from(a + step) / 100.0);
                let old = (format_amplitude_value(min), format_amplitude_value(max));
                assert_eq!(labels(min, max, None), old, "{min} {max}");
                kept += 1;
                // (thirds of hundredths: not exact in two decimals)
                let (min, max) = (min + 1.0 / 300.0, max + 2.0 / 300.0);
                if step >= 50 && min.abs() >= 0.005 && max.abs() >= 0.005 {
                    let old = (format_amplitude_value(min), format_amplitude_value(max));
                    assert_eq!(labels(min, max, None), old, "{min} {max}");
                    same += 1;
                }
            }
        }
        assert!(kept == 3000 && same > 1500, "{kept} {same}");
    }

    /// The digits are taken from the range shown: two bounds that two
    /// decimals cannot tell apart get as many as it takes to read a tenth
    /// of the range, and a bound is rounded as the decimal number it is.
    #[test]
    fn labels_have_the_digits_the_range_needs() {
        // (the scale of `analog_slope_integrator`, and the round numbers
        // the same was reported with)
        assert_eq!(
            labels(1.0, 1.000_017_497_500_000_5, None),
            texts("1.000000", "1.000017")
        );
        assert_eq!(
            labels(1.0, 1.000_017_5, None),
            texts("1.000000", "1.000018")
        );
        assert_eq!(format_amplitude_value(1.000_017_5), "1.00");
        // a tie is rounded away from zero (the binary number rounded to
        // even is what the old labels had: 10.62)
        assert_eq!(format_amplitude_value(10.625), "10.62");
        assert_eq!(labels(0.0, 10.625, None), texts("0.00", "10.63"));
        assert_eq!(labels(-10.625, 0.0, None), texts("-10.63", "0.00"));
        assert_eq!(labels(0.125, 2.0, None), texts("0.13", "2.00"));
        // (0.285 is a little less than that in binary; it is shown as
        // 0.285 everywhere else, and rounded as that)
        assert_eq!(labels(0.0, 0.285, None), texts("0.00", "0.29"));
        // a narrow range around a large value, and a small one
        assert_eq!(
            labels(1000.0, 1000.001, None),
            texts("1000.0000", "1000.0010")
        );
        assert_eq!(labels(0.0, 0.0123, None), texts("0.00", "0.012"));
        assert_eq!(labels(0.001, 0.0123, None), texts("0.001", "0.012"));
        assert_eq!(format_amplitude_value(0.002), "0.00");
        assert_eq!(labels(0.001, 0.002, None), texts("0.0010", "0.0020"));
        assert_eq!(format_amplitude_value(-0.004), "-0.00");
        assert_eq!(labels(-0.004, 100.3, None), texts("0.00", "100.30"));
        // large and small values keep their exponent, each bound its own;
        // rounding up to the next power of ten moves it
        assert_eq!(labels(0.0, 65535.0, None), texts("0.00", "6.55e4"));
        assert_eq!(labels(-32768.0, 32767.0, None), texts("-3.28e4", "3.28e4"));
        assert_eq!(labels(-1e9, 2.9375, None), texts("-1.00e9", "2.94"));
        assert_eq!(labels(101.0, 20001.0, None), texts("101.00", "2.00e4"));
        assert_eq!(labels(0.0, 99996.0, None), texts("0.00", "1.00e5"));
        assert_eq!(labels(0.0, 9.9996e-4, None), texts("0.00", "1.00e-3"));
        assert_eq!(
            labels(30000.0, 30001.0, None),
            texts("3.00000e4", "3.00010e4")
        );
        assert_eq!(
            labels(1.234e-7, 1.239e-7, None),
            texts("1.2340e-7", "1.2390e-7")
        );
        // bounds too far apart for their distance to be a number
        assert_eq!(labels(-1e308, 1e308, None), texts("-1.00e308", "1.00e308"));
        assert_eq!(labels(-f64::MAX, f64::MAX, None).1, "1.80e308");
        // the smallest number there is (4.94e-324 reads back as it)
        assert_eq!(labels(0.0, 5e-324, None), texts("0.00", "4.94e-324"));
        assert_eq!(labels(-5e-324, 5e-324, None).1, "4.94e-324");

        // Whatever the bounds, the two labels differ, and each reads back
        // as its bound to within a tenth of the range (a made-up sequence
        // of values and ranges of every size)
        let mut seed = 0x2545_f491_4f6c_dd1du64;
        let mut next = || {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            seed
        };
        for round in 0..20_000 {
            let centre_exp = (next() % 25) as i32 - 12;
            let range_exp = centre_exp - (next() % 12) as i32 + 2;
            let centre = ((next() % 20_001) as f64 / 10_000.0 - 1.0) * 10f64.powi(centre_exp);
            let range = ((next() % 9_000) as f64 / 1_000.0 + 1.0) * 10f64.powi(range_exp);
            let (min, max) = (centre, centre + range);
            if max - min < range / 2.0 {
                continue; // (more digits apart than an f64 has)
            }
            let unit = [None, Some("V"), Some("dB")][round % 3];
            let (low, high) = labels(min, max, unit);
            assert_ne!(low, high, "{min:e} {max:e}");
            for (label, bound) in [(&low, min), (&high, max)] {
                let number = label.split(' ').next().unwrap();
                let scale = match label.split(' ').nth(1) {
                    Some("dB" | "V") | None => 1.0,
                    Some(prefixed) => {
                        let prefix = prefixed.strip_suffix('V').unwrap();
                        let exp = (-30..=30)
                            .step_by(3)
                            .find(|exp| si_prefix(*exp) == Some(prefix))
                            .unwrap();
                        10f64.powi(exp)
                    }
                };
                let read = number.parse::<f64>().unwrap() * scale;
                assert!(
                    (read - bound).abs() <= (max - min) / 10.0,
                    "{label} for {bound:e} of {min:e}..{max:e}"
                );
            }
        }
    }

    /// The unit of the signal is on the labels; a value that is not written
    /// out has the SI prefix of its unit where the unit takes one.
    #[test]
    fn labels_have_the_unit() {
        assert_eq!(labels(0.0, 19.0, Some("V")), texts("0.00 V", "19.00 V"));
        assert_eq!(labels(0.0, 10.625, Some("V")), texts("0.00 V", "10.63 V"));
        assert_eq!(labels(2.0, 2.9375, Some("V")), texts("2.00 V", "2.94 V"));
        assert_eq!(labels(-1e9, 2.9375, Some("V")), texts("-1.00 GV", "2.94 V"));
        assert_eq!(
            labels(0.0, 2.5e-6, Some("A")),
            texts("0.00 A", "2.50 \u{3bc}A")
        );
        assert_eq!(
            labels(-4.7e-10, 4.7e-10, Some("F")),
            texts("-470.00 pF", "470.00 pF")
        );
        assert_eq!(
            labels(9.0e9, 1.0e10, Some("Hz")),
            texts("9.00 GHz", "10.00 GHz")
        );
        assert_eq!(labels(0.0, 20000.0, Some("V")), texts("0.00 V", "20.00 kV"));
        // rounding up to a thousand is the next prefix
        assert_eq!(
            labels(0.0, 999_999.6, Some("V")),
            texts("0.00 V", "1.00 MV")
        );
        // a narrow range of a prefixed value
        assert_eq!(
            labels(1.0e-6 - 1.0e-12, 1.0e-6 + 1.0e-12, Some("A")),
            texts("999.9990 nA", "1.0000010 \u{3bc}A")
        );
        // beyond the prefixes there are: an exponent
        assert_eq!(labels(0.0, 3.0e40, Some("V")), texts("0.00 V", "3.00e40 V"));
        // a unit that is not the bare symbol of one takes no prefix: it may
        // have one already, or not be a unit that has them
        for unit in ["mV", "dB", "V/V", "%", "degC"] {
            assert_eq!(
                labels(0.0, 20000.0, Some(unit)),
                (format!("0.00 {unit}"), format!("2.00e4 {unit}")),
            );
            assert_eq!(
                labels(0.0, 2.5e-6, Some(unit)),
                (format!("0.00 {unit}"), format!("2.50e-6 {unit}")),
            );
        }
        assert!(takes_si_prefix("V") && takes_si_prefix("Hz") && takes_si_prefix("\u{3a9}"));
        assert!(!takes_si_prefix("mV") && !takes_si_prefix("") && !takes_si_prefix("v"));
        // every prefix, and none beyond
        assert_eq!(si_prefix(-30), Some("q"));
        assert_eq!(si_prefix(-6), Some("\u{3bc}"));
        assert_eq!(si_prefix(0), Some(""));
        assert_eq!(si_prefix(3), Some("k"));
        assert_eq!(si_prefix(30), Some("Q"));
        assert_eq!(si_prefix(33), None);
        assert_eq!(si_prefix(-33), None);
        assert_eq!(si_prefix(4), None);
    }
}

#[cfg(test)]
mod scale_tests {
    use super::*;

    fn labels(min: f64, max: f64, most: usize, unit: Option<&str>) -> Vec<String> {
        let (ticks, exp) = tick_values(min, max, most).expect("ticks");
        tick_labels(&ticks, exp, unit)
            .into_iter()
            .map(|(n, a)| format!("{n}{a}"))
            .collect()
    }

    #[test]
    fn ticks_are_multiples_of_1_2_5() {
        assert_eq!(
            tick_values(0.0, 1.0, 6),
            Some((vec![0.0, 0.2, 0.4, 0.6000000000000001, 0.8, 1.0], -1))
        );
        assert_eq!(
            tick_values(0.0, 1.0, 3).map(|t| t.0),
            Some(vec![0.0, 0.5, 1.0])
        );
        assert_eq!(tick_values(-3.0, 7.0, 3).map(|t| t.0), Some(vec![0.0, 5.0]));
        assert_eq!(
            tick_values(-3.0, 7.0, 6).map(|t| t.0),
            Some(vec![-2.0, 0.0, 2.0, 4.0, 6.0])
        );
        // (a tick on each bound, and none past them)
        let (t, _) = tick_values(0.13, 0.97, 6).unwrap();
        assert!(t.iter().all(|v| (0.13..=0.97).contains(v)), "{t:?}");
        assert_eq!(t.len(), 4, "{t:?}");
    }

    #[test]
    fn no_ticks_without_room_or_range() {
        assert_eq!(tick_values(0.0, 1.0, 1), None);
        assert_eq!(tick_values(1.0, 1.0, 5), None);
        assert_eq!(tick_values(2.0, 1.0, 5), None);
        assert_eq!(tick_values(f64::NAN, 1.0, 5), None);
        assert_eq!(tick_values(0.0, f64::INFINITY, 5), None);
    }

    #[test]
    fn never_more_ticks_than_asked_for() {
        for (min, max) in [
            (0.0, 1.0),
            (-1.7, 3.3),
            (1e-9, 3e-9),
            (12345.0, 12346.0),
            (-1e6, 1e6),
        ] {
            for most in 2..=8 {
                if let Some((t, _)) = tick_values(min, max, most) {
                    assert!(t.len() <= most, "{min}..{max} most {most}: {t:?}");
                    assert!(t.windows(2).all(|w| w[0] < w[1]), "{t:?}");
                }
            }
        }
    }

    #[test]
    fn tick_labels_share_a_prefix_and_decimals() {
        assert_eq!(
            labels(0.0, 1.0, 6, Some("V")),
            ["0.0 V", "0.2 V", "0.4 V", "0.6 V", "0.8 V", "1.0 V"]
        );
        assert_eq!(
            labels(0.0, 0.5, 6, Some("V")),
            ["0 V", "100 mV", "200 mV", "300 mV", "400 mV", "500 mV"]
        );
        assert_eq!(
            labels(-0.002, 0.002, 5, Some("A")),
            ["-2 mA", "-1 mA", "0 A", "1 mA", "2 mA"]
        );
        assert_eq!(
            labels(0.0, 3e-6, 4, Some("V")),
            ["0 V", "1 \u{3bc}V", "2 \u{3bc}V", "3 \u{3bc}V"]
        );
        assert_eq!(
            labels(1.2e9, 1.5e9, 4, Some("Hz")),
            ["1.2 GHz", "1.3 GHz", "1.4 GHz", "1.5 GHz"]
        );
        // (no unit: written out, or one exponent for all)
        assert_eq!(labels(0.0, 1.0, 3, None), ["0.0", "0.5", "1.0"]);
        assert_eq!(
            labels(0.0, 50000.0, 6, None),
            ["0", "1e4", "2e4", "3e4", "4e4", "5e4"]
        );
        // (a unit that takes no prefix keeps an exponent)
        assert_eq!(
            labels(0.0, 2e-6, 3, Some("dB")),
            ["0 dB", "1e-6 dB", "2e-6 dB"]
        );
        // (a narrow range around a large value: the decimals tell them apart)
        assert_eq!(
            labels(1.0, 1.00003, 4, Some("V")),
            ["1.00000 V", "1.00001 V", "1.00002 V", "1.00003 V"]
        );
    }

    #[test]
    fn quantities_have_four_digits_and_a_prefix() {
        assert_eq!(format_quantity(0.134, Some("V")), "0.1340 V");
        assert_eq!(format_quantity(1.34e-4, Some("V")), "134.00 \u{3bc}V");
        assert_eq!(format_quantity(2.5, Some("V")), "2.500 V");
        assert_eq!(format_quantity(-58.26e6, Some("V")), "-58.26 MV");
        assert_eq!(format_quantity(0.0, Some("V")), "0.00 V");
        assert_eq!(format_quantity(12345.0, None), "1.235e4");
        assert_eq!(format_quantity(f64::NAN, Some("V")), "NaN");
    }

    #[test]
    fn marker_deltas_read_value_difference_and_slope() {
        let text = marker_delta_text(
            ("12.3 ns", 1.234),
            &[
                ("Marker 1".into(), "10 ns".into(), 1.1, 2.3e-9),
                ("2: edge".into(), "12.3 ns".into(), 1.234, 0.0),
            ],
            Some("V"),
        );
        assert_eq!(
            text,
            "Cursor (12.3 ns): 1.234 V\n\
             Marker 1 (10 ns): 1.100 V\n    Δ cursor − marker: +0.1340 V, slope 58.26 MV/s\n\
             2: edge (12.3 ns): 1.234 V\n    Δ cursor − marker: 0.00 V"
        );
    }
}
