//! Real signals made of level and level + slope events, in a wave container
//! built in memory through `wellen::Encoder` (no file format carries a slope
//! except a Super-VCD store; the tests on stores are in `svcd_live.rs` and
//! `snapshot.rs`).  The fixture here is also what the unit tests of the
//! analog cache, the renderer and `query_variable` are made from.
use std::sync::Arc;

use wellen::{
    Encoder, HierarchyBuilder, ScopeType, SignalEncoding, SignalRef, Timescale, VarDirection,
    VarType,
};

use crate::analog_signal_cache::AnalogSignalCache;
use crate::translation::AnyTranslator;
use crate::translation::numeric_translators::DoublePrecisionTranslator;
use crate::wave_container::{VariableRef, VariableRefExt, WaveContainer};
use crate::wellen::{BodyResult, LoadSignalPayload, LoadSignalsResult, WellenContainer};

/// One event of a real signal, as a test writes it
#[derive(Debug, Clone, Copy)]
pub(crate) enum Ev {
    /// `Encoder::real_change`
    Level(f64),
    /// `Encoder::real_slope_change`: level, slope per second
    Slope(f64, f64),
    /// `Encoder::real_slope_change_aged`: level, slope per second, the ticks
    /// the event has already run
    Aged(f64, f64, u64),
}

/// The events of the real signal `top.<name>`, as (time in ticks, event)
pub(crate) type Trace<'a> = (&'a str, &'a [(u64, Ev)]);

/// What `wellen::Encoder` makes of `signals` (each `top.<name>`, a `real`):
/// the hierarchy and the body.  `end`: a last time step in which nothing
/// changes, so the time table runs on to there.
pub(crate) fn encode(
    timescale: Timescale,
    signals: &[Trace],
    end: Option<u64>,
) -> (wellen::Hierarchy, wellen::viewers::BodyResult) {
    let mut builder = HierarchyBuilder::new(timescale, None, None);
    builder.push_scope("top", ScopeType::Module, None);
    let ids: Vec<SignalRef> = signals
        .iter()
        .map(|(name, _)| {
            let id = builder.new_signal(SignalEncoding::Real);
            builder.add_var(
                name,
                VarType::Real,
                VarDirection::Unknown,
                None,
                None,
                None,
                id,
            );
            id
        })
        .collect();
    builder.pop_scope();
    let hierarchy = builder.finish();

    // all events in time order; those of one signal at one time stay in theirs
    let mut events: Vec<(u64, SignalRef, Ev)> = signals
        .iter()
        .zip(&ids)
        .flat_map(|((_, events), id)| events.iter().map(|(t, ev)| (*t, *id, *ev)))
        .collect();
    events.sort_by_key(|(t, _, _)| *t);

    let mut encoder = Encoder::new(&hierarchy);
    let mut now = None;
    for (t, id, ev) in events {
        if now != Some(t) {
            encoder.time_change(t);
            now = Some(t);
        }
        match ev {
            Ev::Level(level) => encoder.real_change(id, level),
            Ev::Slope(level, slope) => encoder.real_slope_change(id, level, slope),
            Ev::Aged(level, slope, age) => encoder.real_slope_change_aged(id, level, slope, age),
        }
        .unwrap();
    }
    if let Some(end) = end
        && now.is_none_or(|now| end > now)
    {
        encoder.time_change(end);
    }
    let (source, time_table) = encoder.finish();
    (
        hierarchy,
        wellen::viewers::BodyResult { source, time_table },
    )
}

/// A wave container of `signals` (see [`encode`]), body in, no signal loaded yet
pub(crate) fn real_waves(
    timescale: Timescale,
    signals: &[Trace],
    end: Option<u64>,
) -> WaveContainer {
    let (hierarchy, body) = encode(timescale, signals, end);
    let mut container = WellenContainer::new(Arc::new(hierarchy), None, None);
    assert!(
        container
            .add_body(BodyResult::Local(body))
            .unwrap()
            .is_none()
    );
    WaveContainer::Wellen(Box::new(container))
}

/// The variable `top.<name>` of such a container
pub(crate) fn var(name: &str) -> VariableRef {
    VariableRef::from_hierarchy_string(&format!("top.{name}"))
}

/// Loads `names` here and now (what Surfer does on a worker thread)
pub(crate) fn load_now(waves: &mut WaveContainer, names: &[&str]) {
    let vars: Vec<VariableRef> = names.iter().map(|n| var(n)).collect();
    let mut cmd = waves.load_variables(vars.iter()).unwrap();
    while let Some(c) = cmd {
        let (signals, from_unique_id, payload) = c.destruct();
        let LoadSignalPayload::Local(mut source, hierarchy) = payload else {
            panic!("a local container")
        };
        let loaded = source.load_signals(&signals, &hierarchy, false);
        let res = LoadSignalsResult::local(source, loaded, from_unique_id);
        cmd = waves.on_signals_loaded(res).unwrap().0;
    }
}

/// [`real_waves`] with every signal loaded
pub(crate) fn loaded_waves(
    timescale: Timescale,
    signals: &[Trace],
    end: Option<u64>,
) -> WaveContainer {
    let mut waves = real_waves(timescale, signals, end);
    let names: Vec<&str> = signals.iter().map(|(name, _)| *name).collect();
    load_now(&mut waves, &names);
    waves
}

/// The analog cache of `top.<name>` as Surfer builds it: the numbers through
/// the translator of reals, or straight from the events when the signal has
/// slopes, the tick taken from the container
pub(crate) fn cache_of(
    waves: &WaveContainer,
    name: &str,
    block_size: Option<usize>,
) -> Option<AnalogSignalCache> {
    let variable = var(name);
    let meta = waves.variable_meta(&variable).unwrap();
    let accessor = waves
        .signal_accessor(waves.signal_id(&variable).unwrap())
        .unwrap();
    let translator = AnyTranslator::Basic(Arc::new(DoublePrecisionTranslator {}));
    let max_timestamp = num::ToPrimitive::to_u64(&waves.max_timestamp().unwrap()).unwrap();
    AnalogSignalCache::build(
        accessor,
        &translator,
        &meta,
        max_timestamp,
        block_size,
        waves.analog_tick(),
    )
}

/// A cache of one signal `top.x`
pub(crate) fn cache_of_events(
    timescale: Timescale,
    events: &[(u64, Ev)],
    block_size: Option<usize>,
) -> AnalogSignalCache {
    let waves = loaded_waves(timescale, &[("x", events)], None);
    cache_of(&waves, "x", block_size).expect("a signal with events")
}

// --- the whole program on such a container ---

pub(crate) mod program {
    use std::sync::Arc;
    use std::sync::atomic::Ordering;
    use std::time::{Duration, Instant};

    use egui_skia_renderer::{
        EncodedImageFormat, RasterizeOptions, create_surface, draw_onto_surface,
    };
    use emath::Vec2;
    use num::{BigInt, BigUint};
    use test_log::test;
    use wellen::{Timescale, TimescaleUnit};

    use super::{Ev, cache_of, encode, load_now, real_waves, var};
    use crate::analog_signal_cache::AnalogCacheEntry;
    use crate::displayed_item::{
        AnalogRenderStyle, AnalogSettings, AnalogVarState, AnalogYAxisScale, DisplayedFieldRef,
        DisplayedItem, DisplayedItemRef,
    };
    use crate::displayed_item_tree::VisibleItemIndex;
    use crate::drawing_canvas::{AnalogDrawingCommands, DrawingCommands};
    use crate::message::MessageTarget;
    use crate::wave_container::{AnalogCacheKey, WaveContainer};
    use crate::wave_source::LoadOptions;
    use crate::wellen::{BodyResult, WellenContainer};
    use crate::{
        CachedDrawData, Message, OUTSTANDING_TRANSACTIONS, StartupParams, SystemState, WaveFormat,
        WaveSource, setup_custom_font,
    };

    /// The async runtime Surfer's background work runs on (as the snapshot
    /// tests have it)
    pub(crate) fn runtime() -> tokio::runtime::EnterGuard<'static> {
        let runtime = Box::leak(Box::new(
            tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .unwrap(),
        ));
        let handle: &'static tokio::runtime::Runtime = runtime;
        std::thread::spawn(move || {
            handle.block_on(async {
                loop {
                    tokio::time::sleep(tokio::time::Duration::from_secs(3600)).await;
                }
            });
        });
        handle.enter()
    }

    const US: u64 = 1_000_000; // ps
    pub(crate) const SIZE: Vec2 = Vec2::new(1000.0, 400.0);

    fn ps() -> Timescale {
        Timescale::new(1, TimescaleUnit::PicoSeconds)
    }

    /// The triangle of the store fixture `ams-tri`, as far as step `steps`:
    /// an event every microsecond, 1 V/us up and down in turn, each starting
    /// where the one before has got to, except for a jump of 0.125 at every
    /// eighth step from the fifth.
    fn tri(steps: u64) -> Vec<(u64, Ev)> {
        let mut events = Vec::new();
        let mut before: Option<(f64, f64)> = None;
        for k in 0..=steps {
            let slope = if k % 2 == 0 { 1e6 } else { -1e6 };
            let mut level = match before {
                Some((level, slope)) => {
                    wellen::analog::eval(level, Some(slope), u128::from(US), -12)
                }
                None => 0.0,
            };
            if k % 8 == 5 {
                level += 0.125;
            }
            events.push((k * US, Ev::Slope(level, slope)));
            before = Some((level, slope));
        }
        events
    }

    /// Surfer showing `waves`, with nothing but the waveform area on screen
    pub(crate) fn state_of(waves: WaveContainer) -> SystemState {
        let mut state = SystemState::new_default_config()
            .unwrap()
            .with_params(StartupParams::default());
        state.update(Message::WavesLoaded(
            WaveSource::Data,
            WaveFormat::Vcd,
            Box::new(waves),
            LoadOptions::Clear,
        ));
        for msg in [
            Message::SetMenuVisible(false),
            Message::SetSidePanelVisible(false),
            Message::SetToolbarVisible(false),
            Message::SetOverviewVisible(false),
        ] {
            state.update(msg);
        }
        state.user.show_statusbar = Some(false);
        state
    }

    pub(crate) fn wait_for(
        state: &mut SystemState,
        what: &str,
        done: impl Fn(&SystemState) -> bool,
    ) {
        let start = Instant::now();
        while !done(state) {
            state.handle_async_messages();
            state.handle_batch_commands();
            assert!(
                start.elapsed() < Duration::from_secs(20),
                "{what}: timed out"
            );
            std::thread::sleep(Duration::from_millis(1));
        }
    }

    /// Adds `top.<name>` as the next row, drawn as an analog trace
    pub(crate) fn add_analog(
        state: &mut SystemState,
        name: &str,
        style: AnalogRenderStyle,
    ) -> DisplayedItemRef {
        let row = state
            .user
            .waves
            .as_ref()
            .unwrap()
            .items_tree
            .iter_visible()
            .count();
        state.update(Message::AddVariables(vec![var(name)]));
        wait_for(
            state,
            "loading the variable",
            SystemState::waves_fully_loaded,
        );
        let target = MessageTarget::Explicit(VisibleItemIndex(row));
        state.update(Message::SetAnalogSettings(
            target,
            Some(AnalogSettings {
                render_style: style,
                y_axis_scale: AnalogYAxisScale::Viewport,
                ..Default::default()
            }),
        ));
        state.update(Message::ItemHeightScalingFactorChange(target, 8.0));
        let waves = state.user.waves.as_ref().unwrap();
        waves.items_tree.iter_visible().nth(row).unwrap().item_ref
    }

    /// One frame as the program's main loop has it: a draw, the analog cache
    /// builds the draw asked for, and what background work has sent since.
    /// Gives what the draw made of the analog row.
    pub(crate) fn frame(state: &mut SystemState) -> Option<Drawn> {
        frame_and_bounds(state).0
    }

    /// [`frame`], and the value bounds its draw gave the analog row
    pub(crate) fn frame_and_bounds(state: &mut SystemState) -> (Option<Drawn>, Option<Bounds>) {
        let mut seen = None;
        let mut bounds = None;
        let mut surface = create_surface((SIZE.x as i32, SIZE.y as i32));
        draw_onto_surface(
            &mut surface,
            |ctx| {
                ctx.set_visuals(state.get_visuals());
                setup_custom_font(ctx);
                let msgs = state.draw(ctx, Some(SIZE));
                seen = drawn(state);
                bounds = bounds_of(state);
                for msg in msgs {
                    if matches!(msg, Message::BuildAnalogCache { .. }) {
                        state.update(msg);
                    }
                }
            },
            Some(RasterizeOptions {
                frames_before_screenshot: 1,
                ..Default::default()
            }),
        );
        state.handle_async_messages();
        (seen, bounds)
    }

    /// Frames until the analog caches are built and drawn
    pub(crate) fn settle(state: &mut SystemState) {
        let start = Instant::now();
        loop {
            let seen = frame(state);
            if state.analog_caches_ready() && seen == Some(Drawn::Ready) {
                break;
            }
            assert!(
                start.elapsed() < Duration::from_secs(20),
                "analog caches: timed out"
            );
            std::thread::sleep(Duration::from_millis(1));
        }
    }

    /// The picture of the program as it is, once the analog caches are in
    pub(crate) fn picture(state: &mut SystemState) -> image::RgbaImage {
        settle(state);
        let mut surface = create_surface((SIZE.x as i32, SIZE.y as i32));
        surface.canvas().clear(egui_skia_renderer::Color::BLACK);
        draw_onto_surface(
            &mut surface,
            |ctx| {
                ctx.memory_mut(|mem| mem.options.tessellation_options.feathering = false);
                ctx.set_visuals(state.get_visuals());
                setup_custom_font(ctx);
                state.draw(ctx, Some(SIZE));
            },
            Some(RasterizeOptions {
                frames_before_screenshot: 5,
                ..Default::default()
            }),
        );
        let data = surface
            .image_snapshot()
            .encode(None, EncodedImageFormat::PNG, None)
            .expect("Failed to encode image");
        let picture = image::load_from_memory(&data).unwrap().into_rgba8();
        // To look at what these tests draw: SURFER_TEST_PICTURES=<directory>
        if let Ok(dir) = std::env::var("SURFER_TEST_PICTURES") {
            static COUNT: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
            let name = std::thread::current()
                .name()
                .unwrap_or("test")
                .replace("::", "-");
            let n = COUNT.fetch_add(1, Ordering::SeqCst);
            picture
                .save(std::path::Path::new(&dir).join(format!("{name}-{n}.png")))
                .unwrap();
        }
        picture
    }

    #[derive(Debug, Clone, Copy, PartialEq)]
    pub(crate) enum Drawn {
        /// "Building..."
        Loading,
        Ready,
    }

    /// What the draw just done made of the (one) analog row
    pub(crate) fn drawn(state: &SystemState) -> Option<Drawn> {
        let draw_data = state.draw_data.borrow();
        let Some(CachedDrawData::WaveDrawData(data)) = draw_data.first()?.as_ref() else {
            return None;
        };
        data.draw_commands.values().find_map(|c| match c {
            DrawingCommands::Analog(AnalogDrawingCommands::Loading) => Some(Drawn::Loading),
            DrawingCommands::Analog(AnalogDrawingCommands::Ready { .. }) => Some(Drawn::Ready),
            DrawingCommands::Digital(_)
            | DrawingCommands::StatSim(_)
            | DrawingCommands::SpectrumPower(_) => None,
        })
    }

    /// The values an analog row is scaled for: those of what is in view (the
    /// Viewport scale) and those of the whole signal (the Global scale)
    #[derive(Debug, Clone, Copy, PartialEq)]
    pub(crate) struct Bounds {
        pub(crate) viewport: (f64, f64),
        pub(crate) global: (f64, f64),
    }

    impl Bounds {
        /// True when neither scale goes beyond `min..=max`
        pub(crate) fn within(&self, min: f64, max: f64) -> bool {
            [self.viewport, self.global]
                .iter()
                .all(|(low, high)| *low >= min && *high <= max)
        }
    }

    /// The bounds the draw just done gave the (one) analog row
    pub(crate) fn bounds_of(state: &SystemState) -> Option<Bounds> {
        let draw_data = state.draw_data.borrow();
        let Some(CachedDrawData::WaveDrawData(data)) = draw_data.first()?.as_ref() else {
            return None;
        };
        data.draw_commands.values().find_map(|c| match c {
            DrawingCommands::Analog(AnalogDrawingCommands::Ready {
                viewport_min,
                viewport_max,
                global_min,
                global_max,
                ..
            }) => Some(Bounds {
                viewport: (*viewport_min, *viewport_max),
                global: (*global_min, *global_max),
            }),
            _ => None,
        })
    }

    /// The least and the greatest value the signal of `events` takes from
    /// its first event to `end`
    fn extremes(events: &[(u64, Ev)], end: u64) -> (f64, f64) {
        let cache = super::cache_of_events(ps(), events, None);
        let at_end = cache.value_at(end).unwrap();
        (cache.global_min.min(at_end), cache.global_max.max(at_end))
    }

    pub(crate) fn entry_of(
        state: &SystemState,
        item: DisplayedItemRef,
    ) -> Option<Arc<AnalogCacheEntry>> {
        let waves = state.user.waves.as_ref().unwrap();
        let DisplayedItem::Variable(var) = &waves.displayed_items[&item] else {
            panic!("a variable")
        };
        var.analog.as_ref().unwrap().cache.clone()
    }

    fn key_of(state: &SystemState, item: DisplayedItemRef) -> AnalogCacheKey {
        let waves = state.user.waves.as_ref().unwrap();
        let DisplayedItem::Variable(var) = &waves.displayed_items[&item] else {
            panic!("a variable")
        };
        let signal_id = waves
            .inner
            .as_waves()
            .unwrap()
            .signal_id(&var.variable_ref)
            .unwrap();
        let translator = waves.variable_translator(&item.into(), &state.translators);
        (signal_id, translator.name())
    }

    /// The time of the last sample of a cache
    pub(crate) fn last_sample(entry: &AnalogCacheEntry) -> u64 {
        entry
            .get()
            .unwrap()
            .query_at_time(u64::MAX)
            .current
            .unwrap()
            .0
    }

    pub(crate) fn text_of(value: f64) -> String {
        crate::translation::numeric_translators::shortest_float_representation(value)
    }

    #[test]
    fn value_column_shows_the_interpolated_value() {
        let _rt = runtime();
        let mut state = state_of(real_waves(ps(), &[("tri", &tri(40))], Some(50 * US)));
        let item = add_analog(&mut state, "tri", AnalogRenderStyle::Step);
        let field: DisplayedFieldRef = item.into();
        let value_at = |state: &mut SystemState, ps: u64| {
            state.update(Message::CursorSet(BigInt::from(ps)));
            let waves = state.user.waves.as_ref().unwrap();
            state
                .get_variable_value(waves, &field, Some(&BigUint::from(ps)))
                .unwrap()
        };

        // 500 ns into the first piece (0 V, 1 V/us): the exact rule, as text
        let expected = wellen::analog::eval(0.0, Some(1e6), 500_000, -12);
        assert_eq!(expected, 0.5);
        assert_eq!(value_at(&mut state, 500_000), "0.5");
        // a time that is no round number of anything
        let expected = wellen::analog::eval(0.0, Some(1e6), 123_457, -12);
        assert_eq!(value_at(&mut state, 123_457), text_of(expected));
        assert_eq!(value_at(&mut state, 123_457), "0.123457");
        // on the way down from the first top
        let expected = wellen::analog::eval(1.0, Some(-1e6), 250_000, -12);
        assert_eq!(value_at(&mut state, US + 250_000), text_of(expected));
        // after the last event the last piece goes on
        let (_, Ev::Slope(level, slope)) = tri(40)[40] else {
            panic!()
        };
        let expected = wellen::analog::eval(level, Some(slope), u128::from(7 * US), -12);
        assert_eq!(value_at(&mut state, 47 * US), text_of(expected));
        // at the jump (step 5): the level it jumps to; and with both sides
        // of a transition shown, (nearly) the left limit before it
        assert_eq!(value_at(&mut state, 5 * US), "1.125");
        state.user.transition_value = Some(crate::config::TransitionValue::Both);
        let (_, Ev::Slope(before, slope)) = tri(40)[4] else {
            panic!()
        };
        let (_, Ev::Slope(after, _)) = tri(40)[5] else {
            panic!()
        };
        let limit = wellen::analog::eval(before, Some(slope), u128::from(US - 1), -12);
        assert_eq!(
            value_at(&mut state, 5 * US),
            format!("{} → {}", text_of(limit), text_of(after))
        );
    }

    #[test]
    fn tooltip_names_the_event_under_the_cursor() {
        let _rt = runtime();
        let events = [
            (0, Ev::Level(0.25)),
            (2 * US, Ev::Slope(1.5, -2.5e5)),
            (6 * US, Ev::Level(3.0)),
        ];
        let mut state = state_of(real_waves(ps(), &[("x", &events)], Some(10 * US)));
        add_analog(&mut state, "x", AnalogRenderStyle::Step);

        // no cursor, or a cursor on a level: no such line
        assert_eq!(state.ramp_text(&var("x")), None);
        state.update(Message::CursorSet(BigInt::from(US)));
        assert_eq!(state.ramp_text(&var("x")), None);
        state.update(Message::CursorSet(BigInt::from(7 * US)));
        assert_eq!(state.ramp_text(&var("x")), None);

        // on the ramp: the value there, and the event it comes from
        state.update(Message::CursorSet(BigInt::from(4 * US)));
        assert_eq!(
            state.ramp_text(&var("x")).as_deref(),
            Some("At cursor: 1  (level 1.5 at 2000000 ps, slope -2.5e5 /s)")
        );
        // (a variable that is not loaded has nothing to say)
        assert_eq!(state.ramp_text(&var("nope")), None);

        // it is the last line of the label's tooltip ...
        let root = crate::wave_container::FieldRef {
            root: var("x"),
            field: vec![],
        };
        assert_eq!(
            state.variable_label_tooltip(&root, None),
            "top.x\nNum bits: unknown\nType: real\nDirection: unknown\n\
             At cursor: 1  (level 1.5 at 2000000 ps, slope -2.5e5 /s)"
        );
        // ... of the variable, not of a field a translator made of it
        let field = crate::wave_container::FieldRef {
            root: var("x"),
            field: vec!["part".to_string()],
        };
        assert_eq!(
            state.variable_label_tooltip(&field, None),
            "From translator"
        );
        // and with the cursor off the ramp the tooltip is what it always was
        state.update(Message::CursorSet(BigInt::from(US)));
        assert_eq!(
            state.variable_label_tooltip(&root, None),
            "top.x\nNum bits: unknown\nType: real\nDirection: unknown"
        );
    }

    /// The rows of the picture that have the trace's colour in column `x`
    pub(crate) fn trace_rows(
        picture: &image::RgbaImage,
        x: u32,
        colour: ecolor::Color32,
    ) -> Vec<u32> {
        (0..picture.height())
            .filter(|y| {
                let p = picture.get_pixel(x, *y).0;
                (i32::from(p[0]) - i32::from(colour.r())).abs() < 40
                    && (i32::from(p[1]) - i32::from(colour.g())).abs() < 40
                    && (i32::from(p[2]) - i32::from(colour.b())).abs() < 40
            })
            .collect()
    }

    pub(crate) fn mean(rows: &[u32]) -> f64 {
        assert!(!rows.is_empty(), "no trace in this column");
        rows.iter().map(|r| f64::from(*r)).sum::<f64>() / rows.len() as f64
    }

    /// Where the trace of the triangle is in the picture, around the piece
    /// from 2 to 3 us: its rows a little after 2 us, in the middle and a
    /// little before 3 us, and how many rows the trace spans in all
    fn piece_in_the_picture(style: AnalogRenderStyle, events: &[(u64, Ev)]) -> ([f64; 3], f64) {
        let mut state = state_of(real_waves(ps(), &[("tri", events)], Some(8 * US)));
        add_analog(&mut state, "tri", style);
        let picture = picture(&mut state);
        let canvas = state.last_canvas_rect.borrow().expect("a canvas was drawn");
        let waves = state.user.waves.as_ref().unwrap();
        let colour = state.user.config.theme.variable_default;
        let column = |ps: u64| {
            let px = waves.viewports[0].pixel_from_time(
                &BigInt::from(ps),
                canvas.width(),
                waves.time_range(),
            );
            (canvas.left() + px).round() as u32
        };
        let rows = [2_100_000, 2_500_000, 2_900_000]
            .map(|t| mean(&trace_rows(&picture, column(t), colour)));
        let all: Vec<u32> = (column(100_000)..column(7_900_000))
            .flat_map(|x| trace_rows(&picture, x, colour))
            .collect();
        let height = f64::from(all.iter().max().unwrap() - all.iter().min().unwrap());
        (rows, height)
    }

    #[test]
    fn ramp_is_drawn_as_a_line() {
        let _rt = runtime();
        // the piece from 2 to 3 us goes up by 1 V of the 1.125 V the trace spans
        for style in [AnalogRenderStyle::Step, AnalogRenderStyle::Interpolated] {
            let ([start, middle, end], height) = piece_in_the_picture(style, &tri(8));
            assert!(height > 100.0, "the trace has room: {height} rows");
            // it rises (rows count downwards) by most of that ...
            assert!(
                start - end > 0.6 * height,
                "{start} {end} of {height} ({style:?})"
            );
            // ... and in the middle it is half way: a line, in both styles
            assert!(
                (middle - (start + end) / 2.0).abs() <= 2.0,
                "{start} {middle} {end} ({style:?})"
            );
        }

        // the check does tell a line from a step: the levels of the same
        // events without their slopes, drawn in the Step style, hold until
        // the next one
        let levels: Vec<_> = tri(8)
            .iter()
            .map(|(t, ev)| match ev {
                Ev::Slope(level, _) => (*t, Ev::Level(*level)),
                other => (*t, *other),
            })
            .collect();
        let ([start, middle, end], height) = piece_in_the_picture(AnalogRenderStyle::Step, &levels);
        assert!(height > 100.0);
        assert!((start - end).abs() <= 2.0, "a step holds: {start} {end}");
        assert!((middle - start).abs() <= 2.0, "{start} {middle}");
    }

    /// How much of the picture has the trace's colour
    fn trace_pixels(picture: &image::RgbaImage, colour: ecolor::Color32) -> usize {
        (0..picture.width())
            .map(|x| trace_rows(picture, x, colour).len())
            .sum()
    }

    #[test]
    fn sloped_rows_draw_at_every_zoom_and_scale() {
        let _rt = runtime();
        // the triangle with its jumps, a level, values and slopes that are
        // not finite, a gap that was not recorded, and a last ramp that runs
        // on for a while after its event
        let mut events = tri(20);
        events.extend([
            (21 * US, Ev::Level(0.5)),
            (22 * US, Ev::Slope(0.25, f64::INFINITY)),
            (23 * US, Ev::Slope(0.25, 2.5e5)),
            (24 * US, Ev::Level(f64::NAN)),
            (25 * US, Ev::Level(surfer_translation_types::NAN_UNRECORDED)),
            (26 * US, Ev::Slope(f64::NEG_INFINITY, 1.0)),
            (27 * US, Ev::Slope(1.0, f64::NAN)),
            (28 * US, Ev::Slope(1.0, -5.0e5)),
            (29 * US, Ev::Aged(0.0, 1.0e5, 3 * US)),
        ]);
        let end = 40 * US;
        let views: [(u64, u64); 5] = [
            (0, end),                             // all of it
            (0, 4 * end),                         // far out: several events a pixel
            (4 * US + 900_000, 5 * US + 100_000), // one jump
            (21 * US, 30 * US),                   // the odd ones
            (39 * US, 39 * US + 10),              // far in: many pixels a tick
        ];
        for style in [AnalogRenderStyle::Step, AnalogRenderStyle::Interpolated] {
            for scale in [
                AnalogYAxisScale::Viewport,
                AnalogYAxisScale::Global,
                AnalogYAxisScale::TypeLimits,
            ] {
                let mut state = state_of(real_waves(ps(), &[("x", &events)], Some(end)));
                add_analog(&mut state, "x", style);
                state.update(Message::SetAnalogSettings(
                    MessageTarget::Explicit(VisibleItemIndex(0)),
                    Some(AnalogSettings {
                        render_style: style,
                        y_axis_scale: scale,
                        ..Default::default()
                    }),
                ));
                for (start, stop) in views {
                    state.update(Message::ZoomToRange {
                        start: BigInt::from(start),
                        end: BigInt::from(stop),
                        viewport_idx: 0,
                    });
                    let picture = picture(&mut state);
                    let colour = state.user.config.theme.variable_default;
                    assert!(
                        trace_pixels(&picture, colour) > 100,
                        "a trace is drawn: {style:?} {scale:?} {start}..{stop}"
                    );
                }
            }
        }
    }

    /// A run of more ticks than an f64 has bits (5e16 zs here), zoomed by
    /// range to its last three ticks: the two edges of the view are f64
    /// relative to the run and cannot be three ticks apart there.  The view
    /// keeps a width (the narrowest they can hold) and the row is drawn,
    /// whether the signal has slopes or only levels.
    #[test]
    fn a_view_of_a_few_ticks_of_a_very_long_run_is_drawn() {
        let _rt = runtime();
        let zs = Timescale::new(1, TimescaleUnit::ZeptoSeconds);
        let end: u64 = 50_000_000_000_000_000;
        let step = end / 50;
        let sloped: Vec<(u64, Ev)> = (0..50u64)
            .map(|k| {
                let slope = if k % 2 == 0 { 1e6 } else { -1e6 };
                (k * step, Ev::Slope((k % 2) as f64, slope))
            })
            .collect();
        let levels: Vec<(u64, Ev)> = (0..50u64)
            .map(|k| (k * step, Ev::Level((k % 5) as f64)))
            .collect();
        for (events, style) in [
            (&sloped, AnalogRenderStyle::Step),
            (&sloped, AnalogRenderStyle::Interpolated),
            (&levels, AnalogRenderStyle::Step),
            (&levels, AnalogRenderStyle::Interpolated),
        ] {
            let mut state = state_of(real_waves(zs, &[("x", events)], Some(end)));
            add_analog(&mut state, "x", style);
            settle(&mut state);
            for (start, stop) in [
                (end - 3, end),
                (end, end),
                (end / 2, end / 2 + 1),
                (0, 1),
                (step - 1, step + 1),
            ] {
                state.update(Message::ZoomToRange {
                    start: BigInt::from(start),
                    end: BigInt::from(stop),
                    viewport_idx: 0,
                });
                let view = state.user.waves.as_ref().unwrap().viewports[0];
                assert!(
                    view.curr_left < view.curr_right,
                    "a view has a width: {start}..{stop} gives {:e}..{:e}",
                    view.curr_left.0,
                    view.curr_right.0
                );
                assert_eq!(
                    frame(&mut state),
                    Some(Drawn::Ready),
                    "{style:?} {start}..{stop}"
                );
            }
        }
    }

    /// A view without a width (a state file can hold one: the two edges are
    /// plain numbers in it) is not a view of anything, but drawing it must
    /// not bring the program down: no pixel has a time in it.
    #[test]
    fn a_view_without_a_width_does_not_stop_the_program() {
        let _rt = runtime();
        // a last ramp that runs on to the end, a level after the ramps, and
        // levels only
        let ramps = tri(20);
        let end = 40 * US;
        let levels: Vec<(u64, Ev)> = (0..20u64).map(|k| (k * US, Ev::Level(k as f64))).collect();
        let mut both = tri(20);
        both.push((21 * US, Ev::Level(0.5)));
        for events in [&ramps, &both, &levels] {
            for style in [AnalogRenderStyle::Step, AnalogRenderStyle::Interpolated] {
                // (an analog row, and the same signal as a row of text)
                let mut state =
                    state_of(real_waves(ps(), &[("x", events), ("y", events)], Some(end)));
                add_analog(&mut state, "x", style);
                state.update(Message::AddVariables(vec![var("y")]));
                wait_for(
                    &mut state,
                    "loading the variable",
                    SystemState::waves_fully_loaded,
                );
                settle(&mut state);
                for at in [0.0, 0.5, 1.0, 1.2, -0.2] {
                    let waves = state.user.waves.as_mut().unwrap();
                    waves.viewports[0].curr_left = crate::viewport::Relative(at);
                    waves.viewports[0].curr_right = crate::viewport::Relative(at);
                    state.invalidate_draw_commands();
                    // (whatever it makes of the row: it comes back)
                    frame(&mut state);
                }
                // and a view the wrong way round
                let waves = state.user.waves.as_mut().unwrap();
                waves.viewports[0].curr_left = crate::viewport::Relative(0.75);
                waves.viewports[0].curr_right = crate::viewport::Relative(0.25);
                state.invalidate_draw_commands();
                frame(&mut state);
                // with everything else that draws the view on screen
                // (overview, toolbar, status bar) and the cursor in it
                for msg in [
                    Message::SetOverviewVisible(true),
                    Message::SetToolbarVisible(true),
                    Message::SetStatusbarVisible(true),
                    Message::CursorSet(BigInt::from(end)),
                ] {
                    state.update(msg);
                }
                let waves = state.user.waves.as_mut().unwrap();
                waves.viewports[0].curr_left = crate::viewport::Relative(1.0);
                waves.viewports[0].curr_right = crate::viewport::Relative(1.0);
                state.invalidate_draw_commands();
                frame(&mut state);
                // a view with a width is drawn as ever afterwards
                state.update(Message::ZoomToFit { viewport_idx: 0 });
                state.invalidate_draw_commands();
                assert_eq!(frame(&mut state), Some(Drawn::Ready));
            }
        }
    }

    #[test]
    fn a_burst_is_a_bar_between_levels() {
        let _rt = runtime();
        // levels a microsecond apart, and between two of them 2000 teeth of a
        // sawtooth 250 fs apart (in a run of 10 us: far less than a pixel)
        let fs = Timescale::new(1, TimescaleUnit::FemtoSeconds);
        const US_FS: u64 = 1_000_000_000;
        let mut events: Vec<(u64, Ev)> = (0..5)
            .map(|j| (j * US_FS, Ev::Level(0.5 * j as f64)))
            .collect();
        let burst = 4 * US_FS + 1_000_000;
        events.extend((0..2000u64).map(|i| {
            let slope = if i % 2 == 0 { 1e12 } else { -1e12 };
            (
                burst + 250 * i,
                Ev::Slope(2.0 + 0.0625 * (i % 16) as f64, slope),
            )
        }));
        // (the burst ends on a level: its last slope would otherwise run on
        // for a microsecond, a million times further than any tooth)
        events.extend([
            (burst + 250 * 2000, Ev::Level(2.0)),
            (5 * US_FS, Ev::Level(0.0)),
            (6 * US_FS, Ev::Level(1.0)),
        ]);
        let mut state = state_of(real_waves(fs, &[("v", &events)], Some(10 * US_FS)));
        add_analog(&mut state, "v", AnalogRenderStyle::Step);
        let picture = picture(&mut state);

        let canvas = state.last_canvas_rect.borrow().expect("a canvas was drawn");
        let waves = state.user.waves.as_ref().unwrap();
        let colour = state.user.config.theme.variable_default;
        let column = |fs: u64| {
            let px = waves.viewports[0].pixel_from_time(
                &BigInt::from(fs),
                canvas.width(),
                waves.time_range(),
            );
            (canvas.left() + px).round() as u32
        };
        let rows = |fs: u64| trace_rows(&picture, column(fs), colour);
        // the levels are thin horizontal lines, each higher than the last
        let steps: Vec<f64> = (0..4).map(|j| mean(&rows(j * US_FS + US_FS / 2))).collect();
        for j in 0..4 {
            assert!(
                rows(j * US_FS + US_FS / 2).len() <= 3,
                "level {j} is a line"
            );
        }
        assert!(steps.windows(2).all(|w| w[1] < w[0] - 5.0), "{steps:?}");
        // the burst is one bar: from the level before it (2.0, where it
        // starts) up to its highest top, the maximum of the whole row
        let bar: Vec<u32> = (column(burst) - 1..=column(burst) + 1)
            .flat_map(|x| trace_rows(&picture, x, colour))
            .collect();
        let (top, bottom) = (*bar.iter().min().unwrap(), *bar.iter().max().unwrap());
        let all: Vec<u32> = (column(US_FS / 10)..column(9 * US_FS))
            .flat_map(|x| trace_rows(&picture, x, colour))
            .collect();
        assert_eq!(top, *all.iter().min().unwrap(), "the tops of the burst");
        assert!(f64::from(bottom) >= steps[3] - 1.0, "{bottom} {steps:?}");
        assert!(bottom - top > 20, "a bar: rows {top}..{bottom}");
        // after it the levels again: 0.0 is the lowest line of the row
        let low = mean(&rows(5 * US_FS + US_FS / 2));
        assert!((low - f64::from(*all.iter().max().unwrap())).abs() <= 2.0);
        assert!(rows(8 * US_FS).len() <= 3);
    }

    #[test]
    fn a_sawtooth_keeps_its_scale_where_the_run_ends() {
        let _rt = runtime();
        // 20000 teeth of 0 to 1 V, 10 ps each, far finer than a pixel; the
        // run ends 5 ps into the last one, where it has got to 0.5 V.
        let events: Vec<(u64, Ev)> = (0..20000u64)
            .map(|i| (i * 10, Ev::Slope(0.0, 1e11)))
            .collect();
        let end = 19999 * 10 + 5;
        // The whole run, and a view that goes on past its end: the end is
        // then inside a pixel that has teeth in it, about 200 ps wide.  The
        // last tooth is not drawn on to where that pixel ends (to 20 V):
        // the row is scaled for the teeth, which fill it.
        for zoom in [None, Some((0, end + end / 10))] {
            let mut state = state_of(real_waves(ps(), &[("x", &events)], Some(end)));
            add_analog(&mut state, "x", AnalogRenderStyle::Step);
            if let Some((start, end)) = zoom {
                state.update(Message::ZoomToRange {
                    start: BigInt::from(start),
                    end: BigInt::from(end),
                    viewport_idx: 0,
                });
            }
            let picture = picture(&mut state);
            let bounds = frame_and_bounds(&mut state).1.unwrap();
            for (low, high) in [bounds.viewport, bounds.global] {
                assert!(
                    low == 0.0 && (high - 1.0).abs() < 1e-9,
                    "{zoom:?}: {bounds:?}"
                );
            }

            let colour = state.user.config.theme.variable_default;
            let canvas = state.last_canvas_rect.borrow().expect("a canvas was drawn");
            let waves = state.user.waves.as_ref().unwrap();
            let column = |t: u64| {
                let px = waves.viewports[0].pixel_from_time(
                    &BigInt::from(t),
                    canvas.width(),
                    waves.time_range(),
                );
                (canvas.left() + px).round() as u32
            };
            let height = |x: u32| {
                let rows = trace_rows(&picture, x, colour);
                rows.iter().max().unwrap() - rows.iter().min().unwrap()
            };
            let all: Vec<u32> = (column(0) + 2..column(end) - 2)
                .flat_map(|x| trace_rows(&picture, x, colour))
                .collect();
            let whole = all.iter().max().unwrap() - all.iter().min().unwrap();
            // (8 lines of text high)
            assert!(whole > 100, "{zoom:?}: {whole}");
            // (the labels of the scale are over the right edge of the view,
            // which is the end of the run when it is not zoomed out)
            let near_end = if zoom.is_some() {
                end - end / 100
            } else {
                end / 4 * 3
            };
            for t in [end / 4, end / 2, near_end] {
                let bar = height(column(t));
                assert!(bar + 2 >= whole, "{zoom:?}: {bar} of {whole} rows at {t}");
            }
        }
    }

    /// A state showing the triangle as an analog row, cache built and drawn
    fn tri_state(steps: u64, end: u64) -> (SystemState, DisplayedItemRef) {
        let mut state = state_of(real_waves(ps(), &[("tri", &tri(steps))], Some(end)));
        let item = add_analog(&mut state, "tri", AnalogRenderStyle::Step);
        settle(&mut state);
        (state, item)
    }

    /// The run of the triangle has got to step `steps` and the time `end`:
    /// what following a store in place does (`Message::SvcdUpdated`), up to
    /// the load of the signals shown, which is given back to be started.
    /// Until it has come in, the time table is ahead of the signals.
    fn follow_tri(state: &mut SystemState, steps: u64, end: u64) -> crate::wellen::LoadSignalsCmd {
        let (_, body) = encode(ps(), &[("tri", &tri(steps))], Some(end));
        let waves = state.user.waves.as_mut().unwrap();
        let WaveContainer::Wellen(container) = waves.inner.as_waves_mut().unwrap() else {
            panic!("a wellen container")
        };
        let cmd = container
            .follow_body(body)
            .expect("the signal is loaded again");
        waves.refresh_time_range(false);
        waves.update_viewports();
        state.invalidate_draw_commands();
        cmd
    }

    #[test]
    fn analog_row_follows_replaced_signals() {
        let _rt = runtime();
        // the run as far as step 14 (and a little: a step that changed nothing)
        let (mut state, item) = tri_state(14, 14 * US + US / 2);
        let first = entry_of(&state, item).unwrap();
        assert_eq!(last_sample(&first), 14 * US);
        assert_eq!(first.signal_generation, 0);
        let cache_generation = state.user.waves.as_ref().unwrap().cache_generation;
        // what the row is scaled for: the run so far, whose last piece (up
        // from 0.25 at 14 us) has got to 0.75
        let before = frame_and_bounds(&mut state).1.unwrap();
        assert_eq!(before.viewport, extremes(&tri(14), 14 * US + US / 2));
        assert_eq!(before.viewport, (0.0, 1.25));
        assert_eq!(before.global, before.viewport);
        // and what the whole run will be: it never leaves this
        let (low, high) = extremes(&tri(40), 50 * US);
        assert!(low == 0.0 && high < 12.0, "{low} {high}");

        // the run has got further: a longer time table, and the signals shown
        // are loaded again (what following a store in place does)
        let cmd = follow_tri(&mut state, 40, 50 * US);
        state.load_variables(cmd);

        // Every frame from here on draws the row: the old samples until the
        // new cache is ready, never "Building".
        let start = Instant::now();
        let mut frames = 0;
        let mut old_frames = 0;
        loop {
            let old = Arc::ptr_eq(&first, &entry_of(&state, item).unwrap());
            let (seen, bounds) = frame_and_bounds(&mut state);
            frames += 1;
            assert_eq!(seen, Some(Drawn::Ready), "frame {frames}");
            // The old samples are drawn as far as they were known, in a time
            // range that has grown: the last piece is not run on over the
            // 35 us that have arrived (to 36.25), which no frame may be
            // scaled for.
            let bounds = bounds.unwrap();
            assert!(bounds.within(low, high), "frame {frames}: {bounds:?}");
            if old {
                old_frames += 1;
                assert_eq!(bounds, before, "frame {frames}");
            }
            let waves = state.user.waves.as_ref().unwrap();
            if state.waves_fully_loaded()
                && waves.signal_generation == 1
                && state.analog_caches_ready()
            {
                break;
            }
            // (signals replaced and the row not rebuilt yet: not ready)
            assert!(
                waves.signal_generation == 0 || !state.analog_caches_ready(),
                "frame {frames}"
            );
            assert!(
                start.elapsed() < Duration::from_secs(20),
                "follow timed out"
            );
            std::thread::sleep(Duration::from_millis(1));
        }

        // the row has the new samples; nothing else was thrown away
        let second = entry_of(&state, item).unwrap();
        assert!(!Arc::ptr_eq(&first, &second));
        assert_eq!(last_sample(&second), 40 * US);
        assert_eq!(second.signal_generation, 1);
        let waves = state.user.waves.as_ref().unwrap();
        assert_eq!(waves.cache_generation, cache_generation);
        assert!(waves.inflight_caches.is_empty());
        assert_eq!(waves.max_timestamp(), Some(BigInt::from(50 * US)));
        // (the old cache was drawn at least once after the range had grown)
        assert!(old_frames >= 1);
        // and a frame later it is still that one: nothing more is asked for
        let bounds = frame_and_bounds(&mut state).1.unwrap();
        assert!(Arc::ptr_eq(&second, &entry_of(&state, item).unwrap()));
        assert!(state.analog_caches_ready());
        // drawn to the end of the run, which the new cache does follow
        assert_eq!(bounds.viewport, (low, high));
        assert_eq!(bounds.global, (low, high));
    }

    #[test]
    fn no_cache_is_built_while_signals_are_behind_the_time_table() {
        let _rt = runtime();
        let (mut state, item) = tri_state(14, 14 * US + US / 2);
        let first = entry_of(&state, item).unwrap();
        let before = frame_and_bounds(&mut state).1.unwrap();
        assert_eq!(before.viewport, (0.0, 1.25));

        // The run is followed to step 20, and its signals have come in, but
        // no frame was drawn since: the row has not asked for a new cache.
        let cmd = follow_tri(&mut state, 20, 20 * US + US / 2);
        state.load_variables(cmd);
        wait_for(&mut state, "the signals of step 20", |s| {
            s.waves_fully_loaded() && s.user.waves.as_ref().unwrap().signal_generation == 1
        });
        // It is followed again at once, to step 40 and 50 us, and those
        // signals are slow to come: the time table is at 50 us, the signals
        // are those of step 20.
        let cmd = follow_tri(&mut state, 40, 50 * US);
        assert!(!state.waves_fully_loaded());

        // The frames drawn meanwhile ask for a new cache.  One built now
        // would be of the signals of step 20 and count as built for a run
        // that ends at 50 us: it would be drawn with its last piece run on
        // from 20 us to there, to 30.75.  So none is built yet, and the row
        // stays as it was.
        let start = Instant::now();
        let mut frames = 0;
        while frames < 10 || start.elapsed() < Duration::from_millis(100) {
            let (seen, bounds) = frame_and_bounds(&mut state);
            frames += 1;
            assert_eq!(seen, Some(Drawn::Ready), "frame {frames}");
            assert_eq!(bounds.unwrap(), before, "frame {frames}");
            let waves = state.user.waves.as_ref().unwrap();
            assert!(waves.inflight_caches.is_empty(), "frame {frames}");
            assert!(!state.analog_caches_ready(), "frame {frames}");
            std::thread::sleep(Duration::from_millis(1));
        }
        assert!(Arc::ptr_eq(&first, &entry_of(&state, item).unwrap()));

        // The signals come in: now the cache is built, of the whole run.
        state.load_variables(cmd);
        let (low, high) = extremes(&tri(40), 50 * US);
        let start = Instant::now();
        loop {
            let old = Arc::ptr_eq(&first, &entry_of(&state, item).unwrap());
            let (seen, bounds) = frame_and_bounds(&mut state);
            assert_eq!(seen, Some(Drawn::Ready));
            let bounds = bounds.unwrap();
            if old {
                assert_eq!(bounds, before);
            } else {
                assert_eq!((bounds.viewport, bounds.global), ((low, high), (low, high)));
            }
            let waves = state.user.waves.as_ref().unwrap();
            if state.waves_fully_loaded()
                && waves.signal_generation == 2
                && state.analog_caches_ready()
            {
                break;
            }
            assert!(
                start.elapsed() < Duration::from_secs(20),
                "follow timed out"
            );
            std::thread::sleep(Duration::from_millis(1));
        }
        let second = entry_of(&state, item).unwrap();
        assert_eq!(last_sample(&second), 40 * US);
        assert_eq!(second.signal_generation, 2);
        assert_eq!(second.get().unwrap().max_timestamp, 50 * US);
        let bounds = frame_and_bounds(&mut state).1.unwrap();
        assert_eq!((bounds.viewport, bounds.global), ((low, high), (low, high)));
    }

    /// A load of `top.<name>` that is under way: asked for, its signals not
    /// come in yet.  `state.load_variables` of what is given back brings
    /// them in.
    fn slow_load(state: &mut SystemState, name: &str) -> crate::wellen::LoadSignalsCmd {
        let waves = state.user.waves.as_mut().unwrap();
        let cmd = waves
            .inner
            .as_waves_mut()
            .unwrap()
            .load_variables([var(name)].iter())
            .unwrap()
            .expect("a load");
        state.invalidate_draw_commands();
        assert!(!state.waves_fully_loaded());
        cmd
    }

    /// Whether a follow's signals are still to come (the time table is
    /// ahead of them)
    fn behind(state: &SystemState) -> bool {
        let waves = state.user.waves.as_ref().unwrap();
        waves.inner.as_waves().unwrap().signals_behind_time_table()
    }

    #[test]
    fn a_row_is_built_while_another_signal_is_loading() {
        let _rt = runtime();
        // an ordinary file (nothing is followed) with two signals; `tri` is
        // loaded and shown as a plain row
        let mut state = state_of(real_waves(
            ps(),
            &[("tri", &tri(14)), ("other", &tri(6))],
            Some(15 * US),
        ));
        state.update(Message::AddVariables(vec![var("tri")]));
        wait_for(&mut state, "loading", SystemState::waves_fully_loaded);
        let item = {
            let waves = state.user.waves.as_ref().unwrap();
            waves.items_tree.iter_visible().next().unwrap().item_ref
        };

        // `other` is being loaded, and that takes its time
        let cmd = slow_load(&mut state, "other");
        assert!(!behind(&state));

        // Meanwhile `tri`, whose data is all there, is switched to analog:
        // its cache is built at once.  Only a follow holds a build up (the
        // signals shown are then older than the time table); a load of
        // something else does not.
        state.update(Message::SetAnalogSettings(
            MessageTarget::Explicit(VisibleItemIndex(0)),
            Some(AnalogSettings {
                render_style: AnalogRenderStyle::Step,
                y_axis_scale: AnalogYAxisScale::Viewport,
                ..Default::default()
            }),
        ));
        let start = Instant::now();
        let mut frames = 0;
        while frame(&mut state) != Some(Drawn::Ready) {
            frames += 1;
            assert!(
                start.elapsed() < Duration::from_secs(5),
                "the row says Building while another signal is loading ({frames} frames)"
            );
            std::thread::sleep(Duration::from_millis(1));
        }
        assert!(!state.waves_fully_loaded());
        let entry = entry_of(&state, item).unwrap();
        assert_eq!(last_sample(&entry), 14 * US);
        assert_eq!(entry.get().unwrap().max_timestamp, 15 * US);
        assert_eq!(entry.signal_generation, 0);
        assert!(state.analog_caches_ready());
        let bounds = frame_and_bounds(&mut state).1.unwrap();
        let whole = extremes(&tri(14), 15 * US);
        assert_eq!((bounds.viewport, bounds.global), (whole, whole));

        // the other signal comes in: it replaced nothing, the row stays
        state.load_variables(cmd);
        wait_for(
            &mut state,
            "the other signal",
            SystemState::waves_fully_loaded,
        );
        assert_eq!(frame(&mut state), Some(Drawn::Ready));
        assert_eq!(state.user.waves.as_ref().unwrap().signal_generation, 0);
        assert!(Arc::ptr_eq(&entry, &entry_of(&state, item).unwrap()));
        assert!(state.analog_caches_ready());
    }

    #[test]
    fn a_row_runs_to_the_end_while_another_signal_is_loading() {
        let _rt = runtime();
        let both = |end: u64| encode(ps(), &[("tri", &tri(14)), ("other", &tri(6))], Some(end));
        // A run that stands at 20 us, its last step at 14 us; the row's
        // cache was built when it had got to 15 us, and the time range has
        // grown since without a signal being loaded again (a run that is
        // held: the end of the range is how far it has got).
        let mut state = state_of(real_waves(
            ps(),
            &[("tri", &tri(14)), ("other", &tri(6))],
            Some(20 * US),
        ));
        let item = add_analog(&mut state, "tri", AnalogRenderStyle::Step);
        settle(&mut state);
        let built = entry_of(&state, item).unwrap();
        let earlier = {
            let (hierarchy, body) = both(15 * US);
            let mut container = WellenContainer::new(Arc::new(hierarchy), None, None);
            container.add_body(BodyResult::Local(body)).unwrap();
            let mut waves = WaveContainer::Wellen(Box::new(container));
            load_now(&mut waves, &["tri"]);
            cache_of(&waves, "tri", None).unwrap()
        };
        assert_eq!(earlier.max_timestamp, 15 * US);
        let entry = Arc::new(AnalogCacheEntry::new(
            built.cache_key.clone(),
            built.generation,
            built.signal_generation,
        ));
        entry.set(earlier);
        {
            let waves = state.user.waves.as_mut().unwrap();
            let Some(DisplayedItem::Variable(v)) = waves.displayed_items.get_mut(&item) else {
                panic!("a variable")
            };
            v.analog.as_mut().unwrap().cache = Some(entry.clone());
        }
        state.invalidate_draw_commands();

        // The cache is of the signals as they are, so its last piece (up
        // from 0.25 at 14 us) is drawn on to the end of the range: 6.25.
        let whole = extremes(&tri(14), 20 * US);
        assert_eq!(whole, (0.0, 6.25));
        let bounds = frame_and_bounds(&mut state).1.unwrap();
        assert_eq!((bounds.viewport, bounds.global), (whole, whole));

        // And so it is while another signal is being loaded: that load has
        // nothing to say about this one.
        let cmd = slow_load(&mut state, "other");
        assert!(!behind(&state));
        for n in 0..3 {
            let (seen, bounds) = frame_and_bounds(&mut state);
            assert_eq!(seen, Some(Drawn::Ready), "frame {n}");
            let bounds = bounds.unwrap();
            assert_eq!(
                (bounds.viewport, bounds.global),
                (whole, whole),
                "frame {n}"
            );
        }
        state.load_variables(cmd);
        wait_for(
            &mut state,
            "the other signal",
            SystemState::waves_fully_loaded,
        );
        let bounds = frame_and_bounds(&mut state).1.unwrap();
        assert_eq!((bounds.viewport, bounds.global), (whole, whole));
        // (nothing was replaced, no other cache was asked for)
        assert!(Arc::ptr_eq(&entry, &entry_of(&state, item).unwrap()));
        assert!(state.analog_caches_ready());

        // Not so while a follow's signals are to come: the time table is at
        // 25 us, what this cache knows of ends at 15 us, and it is drawn no
        // further (to 1.25) until a newer one is built.
        let cmd = {
            let (_, body) = both(25 * US);
            let waves = state.user.waves.as_mut().unwrap();
            let WaveContainer::Wellen(container) = waves.inner.as_waves_mut().unwrap() else {
                panic!("a wellen container")
            };
            let cmd = container
                .follow_body(body)
                .expect("the signals are loaded again");
            waves.refresh_time_range(false);
            waves.update_viewports();
            state.invalidate_draw_commands();
            cmd
        };
        assert!(behind(&state));
        let capped = extremes(&tri(14), 15 * US);
        assert_eq!(capped, (0.0, 1.25));
        for n in 0..3 {
            let (seen, bounds) = frame_and_bounds(&mut state);
            assert_eq!(seen, Some(Drawn::Ready), "frame {n}");
            let bounds = bounds.unwrap();
            assert_eq!(
                (bounds.viewport, bounds.global),
                (capped, capped),
                "frame {n}"
            );
            assert!(Arc::ptr_eq(&entry, &entry_of(&state, item).unwrap()));
            let waves = state.user.waves.as_ref().unwrap();
            assert!(waves.inflight_caches.is_empty(), "frame {n}");
        }
        state.load_variables(cmd);
        wait_for(&mut state, "the signals of the follow", |s| {
            s.waves_fully_loaded() && s.user.waves.as_ref().unwrap().signal_generation == 1
        });
        assert!(!behind(&state));
        settle(&mut state);
        let rebuilt = entry_of(&state, item).unwrap();
        assert_eq!(rebuilt.signal_generation, 1);
        assert_eq!(rebuilt.get().unwrap().max_timestamp, 25 * US);
        let whole = extremes(&tri(14), 25 * US);
        let bounds = frame_and_bounds(&mut state).1.unwrap();
        assert_eq!((bounds.viewport, bounds.global), (whole, whole));
    }

    /// The same on a real store that grows (an nvc store of 8-bit signals
    /// from before slopes, `examples/svcd/select.svcd`: 13 segments, 0 to
    /// 290 ns): what Surfer did not do before there was `signal_generation`.
    #[cfg(all(not(windows), not(target_arch = "wasm32")))]
    #[test]
    fn analog_row_of_a_store_follows_it_growing() {
        let _rt = runtime();
        let example = project_root::get_project_root()
            .unwrap()
            .join("examples/svcd/select.svcd");
        let dir = tempfile::tempdir().unwrap();
        let store = dir.path().join("grow.svcd");
        std::fs::create_dir(&store).unwrap();
        let copy = |name: &str| {
            std::fs::copy(example.join(name), store.join(name)).unwrap();
        };
        // the run as far as its third segment (80 ns)
        for name in ["schema", "000000.seg", "000001.seg", "000002.seg"] {
            copy(name);
        }
        let manifest = std::fs::read_to_string(example.join("manifest")).unwrap();
        let so_far: Vec<&str> = manifest.lines().take(3).collect();
        std::fs::write(store.join("manifest"), so_far.join("\n") + "\n").unwrap();

        let mut state = SystemState::new_default_config()
            .unwrap()
            .with_params(StartupParams {
                waves: Some(WaveSource::File(
                    camino::Utf8PathBuf::from_path_buf(store.clone()).unwrap(),
                )),
                ..Default::default()
            });
        wait_for(&mut state, "loading the store", |s| {
            s.waves_fully_loaded() && s.batch_commands_completed()
        });
        for msg in [
            Message::SetMenuVisible(false),
            Message::SetSidePanelVisible(false),
            Message::SetToolbarVisible(false),
            Message::SetOverviewVisible(false),
        ] {
            state.update(msg);
        }
        let item = add_analog(&mut state, "v2", AnalogRenderStyle::Step);
        settle(&mut state);
        let first = entry_of(&state, item).unwrap();
        let end_before = last_sample(&first);
        assert!(end_before <= 80, "the store ends at 80 ns: {end_before}");
        let cache_generation = state.user.waves.as_ref().unwrap().cache_generation;

        // the rest of the run arrives, and Surfer follows the store in place
        for seg in 3..=12 {
            copy(&format!("{seg:06}.seg"));
        }
        copy("manifest");
        assert!(state.svcd_follow(), "the store on screen is followed");

        let start = Instant::now();
        let mut frames = 0;
        let mut drawn_for = Vec::new();
        loop {
            let (seen, bounds) = frame_and_bounds(&mut state);
            frames += 1;
            // the row is drawn in every frame, never "Building"
            assert_eq!(seen, Some(Drawn::Ready), "frame {frames}");
            drawn_for.push(bounds.unwrap());
            let waves = state.user.waves.as_ref().unwrap();
            if waves.signal_generation > 0
                && state.waves_fully_loaded()
                && state.analog_caches_ready()
            {
                break;
            }
            assert!(
                start.elapsed() < Duration::from_secs(20),
                "follow timed out"
            );
            std::thread::sleep(Duration::from_millis(1));
        }

        let second = entry_of(&state, item).unwrap();
        assert!(
            last_sample(&second) > 200 && last_sample(&second) > end_before,
            "the row has the samples of the whole run: {} after {end_before}",
            last_sample(&second)
        );
        let waves = state.user.waves.as_ref().unwrap();
        assert_eq!(second.signal_generation, waves.signal_generation);
        // followed in place: not a reload (the list of variables is kept)
        assert_eq!(waves.cache_generation, cache_generation);
        assert_eq!(waves.max_timestamp(), Some(BigInt::from(290)));
        // no frame on the way was scaled for more than the signal ever is
        let whole = second.get().unwrap();
        let (low, high) = (whole.global_min, whole.global_max);
        assert!(low < high, "{low} {high}");
        for (frame, bounds) in drawn_for.iter().enumerate() {
            assert!(bounds.within(low, high), "frame {frame}: {bounds:?}");
        }
        // and the row ends up knowing all of it (the view itself stays
        // where it was, on the part of the run there was at first)
        let bounds = frame_and_bounds(&mut state).1.unwrap();
        assert_eq!(bounds.global, (low, high));
        assert!(bounds.within(low, high), "{bounds:?}");
    }

    #[test]
    fn a_row_whose_build_gave_nothing_is_built_when_its_signal_has_events() {
        let _rt = runtime();
        // The run so far has no event of `late` (`tri` gives it its length):
        // there is nothing to make a cache of, and the row says "Building".
        let none: [(u64, Ev); 0] = [];
        let mut state = state_of(real_waves(
            ps(),
            &[("tri", &tri(3)), ("late", &none)],
            Some(4 * US),
        ));
        let item = add_analog(&mut state, "late", AnalogRenderStyle::Step);
        let start = Instant::now();
        loop {
            assert_eq!(frame(&mut state), Some(Drawn::Loading));
            let waves = state.user.waves.as_ref().unwrap();
            if entry_of(&state, item).is_some() && waves.inflight_caches.is_empty() {
                break;
            }
            assert!(start.elapsed() < Duration::from_secs(20), "the first build");
            std::thread::sleep(Duration::from_millis(1));
        }
        let first = entry_of(&state, item).unwrap();
        assert!(!first.is_ready());
        // (a build that gave nothing is not one to wait for)
        assert!(state.analog_caches_ready());
        // and nothing more is asked for while the signals are the same
        assert_eq!(frame(&mut state), Some(Drawn::Loading));
        assert!(Arc::ptr_eq(&first, &entry_of(&state, item).unwrap()));
        assert!(
            state
                .user
                .waves
                .as_ref()
                .unwrap()
                .inflight_caches
                .is_empty()
        );

        // The run goes on (a store followed in place) and the signal has
        // events now: the row is built from them.
        let (_, body) = encode(
            ps(),
            &[("tri", &tri(10)), ("late", &tri(10))],
            Some(11 * US),
        );
        let cmd = {
            let waves = state.user.waves.as_mut().unwrap();
            let WaveContainer::Wellen(container) = waves.inner.as_waves_mut().unwrap() else {
                panic!("a wellen container")
            };
            let cmd = container
                .follow_body(body)
                .expect("the signal is loaded again");
            waves.refresh_time_range(false);
            waves.update_viewports();
            cmd
        };
        state.invalidate_draw_commands();
        state.load_variables(cmd);
        let start = Instant::now();
        while frame(&mut state) != Some(Drawn::Ready) {
            // (once the signals are in, ready means the row has been built
            // from them, whether or not that had been asked for yet)
            let replaced = state.user.waves.as_ref().unwrap().signal_generation == 1;
            if replaced && state.analog_caches_ready() {
                let entry = entry_of(&state, item).unwrap();
                assert!(entry.is_ready() && entry.signal_generation == 1);
            }
            assert!(
                start.elapsed() < Duration::from_secs(20),
                "the row still says Building"
            );
            std::thread::sleep(Duration::from_millis(1));
        }
        let second = entry_of(&state, item).unwrap();
        assert!(!Arc::ptr_eq(&first, &second));
        assert_eq!(last_sample(&second), 10 * US);
        assert_eq!(second.signal_generation, 1);
        settle(&mut state);
        assert!(Arc::ptr_eq(&second, &entry_of(&state, item).unwrap()));
    }

    #[test]
    fn a_reload_never_draws_the_cache_of_the_file_before() {
        let _rt = runtime();
        let (mut state, item) = tri_state(14, 15 * US);
        let first = entry_of(&state, item).unwrap();
        assert_eq!((first.generation, first.signal_generation), (0, 0));

        // the file is loaded again, as another one with a longer run (the
        // row is kept): the count of replaced signals starts again, and what
        // tells the old cache from a current one is the file's generation
        state.update(Message::WavesLoaded(
            WaveSource::Data,
            WaveFormat::Vcd,
            Box::new(real_waves(ps(), &[("tri", &tri(40))], Some(50 * US))),
            LoadOptions::KeepAll,
        ));
        wait_for(&mut state, "loading again", SystemState::waves_fully_loaded);
        {
            let waves = state.user.waves.as_ref().unwrap();
            assert_eq!((waves.cache_generation, waves.signal_generation), (1, 0));
        }
        let start = Instant::now();
        loop {
            let seen = frame(&mut state);
            let entry = entry_of(&state, item).unwrap();
            if seen == Some(Drawn::Ready) {
                assert!(!Arc::ptr_eq(&first, &entry));
                break;
            }
            assert_eq!(seen, Some(Drawn::Loading));
            assert!(start.elapsed() < Duration::from_secs(20), "the new cache");
            std::thread::sleep(Duration::from_millis(1));
        }
        settle(&mut state);
        let second = entry_of(&state, item).unwrap();
        assert_eq!((second.generation, second.signal_generation), (1, 0));
        assert_eq!(last_sample(&second), 40 * US);
    }

    /// A cache built here and now for the row `item`, as a build of `entry`
    /// reports it
    fn deliver(state: &mut SystemState, entry: &Arc<AnalogCacheEntry>) {
        let cache = {
            let waves = state.user.waves.as_ref().unwrap();
            cache_of(waves.inner.as_waves().unwrap(), "tri", None).unwrap()
        };
        // (the worker counts its message before sending it)
        OUTSTANDING_TRANSACTIONS.fetch_add(1, Ordering::SeqCst);
        state.update(Message::AnalogCacheBuilt {
            entry: entry.clone(),
            result: Ok(cache),
        });
    }

    fn registered(state: &SystemState, key: &AnalogCacheKey) -> Option<Arc<AnalogCacheEntry>> {
        state
            .user
            .waves
            .as_ref()
            .unwrap()
            .inflight_caches
            .get(key)
            .cloned()
    }

    fn ask(state: &mut SystemState, item: DisplayedItemRef, key: &AnalogCacheKey) {
        state.update(Message::BuildAnalogCache {
            display_id: item,
            cache_key: key.clone(),
        });
    }

    /// Takes in the builds under way, so that none reports into a later test step
    fn drain(state: &mut SystemState) {
        wait_for(state, "builds under way", |s| {
            s.user.waves.as_ref().unwrap().inflight_caches.is_empty()
        });
    }

    #[test]
    fn one_build_per_key() {
        let _rt = runtime();
        let (mut state, item) = tri_state(14, 15 * US);
        let key = key_of(&state, item);
        let first = entry_of(&state, item).unwrap();

        // the entry is of the signals as they are: nothing to build
        ask(&mut state, item, &key);
        assert!(registered(&state, &key).is_none());
        assert!(Arc::ptr_eq(&first, &entry_of(&state, item).unwrap()));

        // the signals are replaced: one build starts, and the row keeps what
        // it can draw
        state.user.waves.as_mut().unwrap().signal_generation = 1;
        assert!(!state.analog_caches_ready());
        ask(&mut state, item, &key);
        let building = registered(&state, &key).expect("a build was started");
        assert_eq!(
            (building.generation, building.signal_generation),
            (first.generation, 1)
        );
        assert!(Arc::ptr_eq(&first, &entry_of(&state, item).unwrap()));

        // asked again while it runs (every draw asks): no second build
        ask(&mut state, item, &key);
        ask(&mut state, item, &key);
        assert!(Arc::ptr_eq(&building, &registered(&state, &key).unwrap()));
        assert!(Arc::ptr_eq(&first, &entry_of(&state, item).unwrap()));

        // a second row of the same signal, with nothing to draw yet, takes
        // the build under way
        state.update(Message::AddVariables(vec![var("tri")]));
        let waves = state.user.waves.as_mut().unwrap();
        let other = waves.items_tree.iter_visible().nth(1).unwrap().item_ref;
        let Some(DisplayedItem::Variable(v)) = waves.displayed_items.get_mut(&other) else {
            panic!("a variable")
        };
        v.analog = Some(AnalogVarState::new(AnalogSettings::default()));
        assert_eq!(key_of(&state, other), key);
        ask(&mut state, other, &key);
        assert!(Arc::ptr_eq(&building, &registered(&state, &key).unwrap()));
        assert!(Arc::ptr_eq(&building, &entry_of(&state, other).unwrap()));

        // when it is built both rows have it, and it is no longer in flight
        drain(&mut state);
        assert!(building.is_ready());
        assert!(Arc::ptr_eq(&building, &entry_of(&state, item).unwrap()));
        assert!(Arc::ptr_eq(&building, &entry_of(&state, other).unwrap()));
        assert!(state.analog_caches_ready());
        // and asking now builds nothing
        ask(&mut state, item, &key);
        assert!(registered(&state, &key).is_none());
    }

    #[test]
    fn a_late_build_is_still_installed() {
        let _rt = runtime();
        let (mut state, item) = tri_state(14, 15 * US);
        let key = key_of(&state, item);
        let first = entry_of(&state, item).unwrap();
        let generation = first.generation;

        // a build started for signal generation 1 ...
        let late = Arc::new(AnalogCacheEntry::new(key.clone(), generation, 1));
        let waves = state.user.waves.as_mut().unwrap();
        waves.inflight_caches.insert(key.clone(), late.clone());
        // ... is still running when the signals are replaced again
        waves.signal_generation = 2;
        ask(&mut state, item, &key);
        assert!(
            Arc::ptr_eq(&late, &registered(&state, &key).unwrap()),
            "one build per key"
        );

        // it lands: newer than what the row draws, so the row advances
        deliver(&mut state, &late);
        assert!(Arc::ptr_eq(&late, &entry_of(&state, item).unwrap()));
        assert!(registered(&state, &key).is_none());
        // but it is not what the signals are now: the next draw asks again
        assert!(!state.analog_caches_ready());
        assert_eq!(frame(&mut state), Some(Drawn::Ready));
        let newest = registered(&state, &key)
            .or_else(|| entry_of(&state, item))
            .unwrap();
        assert_eq!(newest.signal_generation, 2);
        drain(&mut state);
        assert!(Arc::ptr_eq(&newest, &entry_of(&state, item).unwrap()));
        assert!(state.analog_caches_ready());

        // a build older than what a row draws is not put back
        let stale = Arc::new(AnalogCacheEntry::new(key.clone(), generation, 1));
        deliver(&mut state, &stale);
        assert!(Arc::ptr_eq(&newest, &entry_of(&state, item).unwrap()));
        // nor one of another file (an earlier cache generation)
        let foreign = Arc::new(AnalogCacheEntry::new(key.clone(), generation + 1, 9));
        deliver(&mut state, &foreign);
        assert!(Arc::ptr_eq(&newest, &entry_of(&state, item).unwrap()));
        // a build that failed leaves the row what it has
        let failed = Arc::new(AnalogCacheEntry::new(key.clone(), generation, 3));
        OUTSTANDING_TRANSACTIONS.fetch_add(1, Ordering::SeqCst);
        state.update(Message::AnalogCacheBuilt {
            entry: failed,
            result: Err("no changes".into()),
        });
        assert!(Arc::ptr_eq(&newest, &entry_of(&state, item).unwrap()));
    }

    #[test]
    fn an_old_build_does_not_unregister_a_newer_one() {
        let _rt = runtime();
        let (mut state, item) = tri_state(14, 15 * US);
        let key = key_of(&state, item);
        let generation = entry_of(&state, item).unwrap().generation;

        // two builds of one key exist, the newer one registered
        let old = Arc::new(AnalogCacheEntry::new(key.clone(), generation, 1));
        let new = Arc::new(AnalogCacheEntry::new(key.clone(), generation, 2));
        let waves = state.user.waves.as_mut().unwrap();
        waves.signal_generation = 2;
        waves.inflight_caches.insert(key.clone(), new.clone());

        // the old one ends: the newer one is still in flight
        deliver(&mut state, &old);
        assert!(Arc::ptr_eq(&new, &registered(&state, &key).unwrap()));
        assert!(!state.analog_caches_ready());
        // (the row has advanced to it meanwhile)
        assert!(Arc::ptr_eq(&old, &entry_of(&state, item).unwrap()));
        // and no second build of the key is started on top of it
        ask(&mut state, item, &key);
        assert!(Arc::ptr_eq(&new, &registered(&state, &key).unwrap()));

        // the newer one ends: registered no more, and the row has it
        deliver(&mut state, &new);
        assert!(registered(&state, &key).is_none());
        assert!(Arc::ptr_eq(&new, &entry_of(&state, item).unwrap()));
        assert!(state.analog_caches_ready());
    }

    #[test]
    fn a_build_that_cannot_start_is_not_waited_for() {
        let _rt = runtime();
        // a run that is still at time zero: there is no time range to build
        // a cache for, and no build is started
        let mut state = state_of(real_waves(ps(), &[("tri", &tri(0))], None));
        let item = add_analog(&mut state, "tri", AnalogRenderStyle::Step);
        let key = key_of(&state, item);
        assert_eq!(state.user.waves.as_ref().unwrap().max_timestamp(), None);
        ask(&mut state, item, &key);
        // nothing is in flight (nothing would ever report back), so nothing
        // is waited for, and no later build of the key is held up
        assert!(registered(&state, &key).is_none());
        assert!(state.analog_caches_ready());
        let first = entry_of(&state, item).expect("the row has its entry");
        assert!(!first.is_ready());

        // the run goes on: the row is built
        let cmd = follow_tri(&mut state, 14, 15 * US);
        state.load_variables(cmd);
        let start = Instant::now();
        while frame(&mut state) != Some(Drawn::Ready) {
            assert!(
                start.elapsed() < Duration::from_secs(20),
                "the row still says Building"
            );
            std::thread::sleep(Duration::from_millis(1));
        }
        settle(&mut state);
        let second = entry_of(&state, item).unwrap();
        assert_eq!(last_sample(&second), 14 * US);
        assert_eq!(second.signal_generation, 1);
    }

    #[test]
    fn a_row_without_a_cache_is_built_as_before() {
        let _rt = runtime();
        // the first build of a row: "Building" until it is in, then the trace
        let mut state = state_of(real_waves(ps(), &[("tri", &tri(14))], Some(15 * US)));
        let item = add_analog(&mut state, "tri", AnalogRenderStyle::Step);
        assert!(entry_of(&state, item).is_none());
        // (nothing drawn yet: nothing is waiting)
        assert!(state.analog_caches_ready());
        let mut surface = create_surface((SIZE.x as i32, SIZE.y as i32));
        draw_onto_surface(
            &mut surface,
            |ctx| {
                setup_custom_font(ctx);
                let msgs = state.draw(ctx, Some(SIZE));
                assert_eq!(drawn(&state), Some(Drawn::Loading));
                for msg in msgs {
                    if matches!(msg, Message::BuildAnalogCache { .. }) {
                        state.update(msg);
                    }
                }
            },
            Some(RasterizeOptions {
                frames_before_screenshot: 1,
                ..Default::default()
            }),
        );
        let entry = entry_of(&state, item).expect("the row waits for its build");
        assert_eq!((entry.generation, entry.signal_generation), (0, 0));
        settle(&mut state);
        assert!(Arc::ptr_eq(&entry, &entry_of(&state, item).unwrap()));
        assert_eq!(last_sample(&entry), 14 * US);
        // a signal loaded for the first time replaces nothing
        assert_eq!(state.user.waves.as_ref().unwrap().signal_generation, 0);

        // the unit tests' way of loading agrees with the program's
        let mut waves = real_waves(ps(), &[("tri", &tri(14))], Some(15 * US));
        load_now(&mut waves, &["tri"]);
        let cache = cache_of(&waves, "tri", None).unwrap();
        assert!(cache.has_slopes());
        assert_eq!(
            cache.query_at_time(u64::MAX).current,
            entry.get().unwrap().query_at_time(u64::MAX).current
        );
    }

    /// What part of the pixels of a span of the first row (the middle half
    /// of `from..to`, in ps, so that neither end of the span is in it; the
    /// picture's rows `band`) is of each kind: the solid colour of a value
    /// that is undefined, the trace, the bare background, grey (no colour
    /// to speak of) clearly lighter than the background, and any colour.
    struct Span {
        undefined: f64,
        trace: f64,
        bare: f64,
        grey_lines: f64,
        coloured: f64,
    }

    fn span_of(
        state: &SystemState,
        picture: &image::RgbaImage,
        band: (u32, u32),
        from: u64,
        to: u64,
    ) -> Span {
        let canvas = state.last_canvas_rect.borrow().expect("a canvas was drawn");
        let waves = state.user.waves.as_ref().unwrap();
        let theme = &state.user.config.theme;
        let (top, bottom) = band;
        let column = |ps: u64| {
            let px = waves.viewports[0].pixel_from_time(
                &BigInt::from(ps),
                canvas.width(),
                waves.time_range(),
            );
            (canvas.left() + px).round() as u32
        };
        let quarter = (to - from) / 4;
        let (left, right) = (column(from + quarter), column(to - quarter));
        assert!(right > left + 20 && bottom > top + 40, "a span with room");
        let near = |p: [u8; 4], colour: ecolor::Color32, by: i32| {
            (i32::from(p[0]) - i32::from(colour.r())).abs() <= by
                && (i32::from(p[1]) - i32::from(colour.g())).abs() <= by
                && (i32::from(p[2]) - i32::from(colour.b())).abs() <= by
        };
        let background = theme.canvas_colors.background;
        let mut counts = [0usize; 5];
        for x in left..right {
            for y in top..bottom {
                let p = picture.get_pixel(x, y).0;
                let (r, g, b) = (i32::from(p[0]), i32::from(p[1]), i32::from(p[2]));
                let spread = r.max(g).max(b) - r.min(g).min(b);
                if near(p, theme.variable_undef, 40) {
                    counts[0] += 1;
                }
                if near(p, theme.variable_default, 40) {
                    counts[1] += 1;
                }
                if near(p, background, 2) {
                    counts[2] += 1;
                }
                if spread <= 24 && r > i32::from(background.r()) + 30 {
                    counts[3] += 1;
                }
                if spread > 60 {
                    counts[4] += 1;
                }
            }
        }
        let all = ((right - left) * (bottom - top)) as f64;
        Span {
            undefined: counts[0] as f64 / all,
            trace: counts[1] as f64 / all,
            bare: counts[2] as f64 / all,
            grey_lines: counts[3] as f64 / all,
            coloured: counts[4] as f64 / all,
        }
    }

    /// In the picture: a NaN of the signal is the solid block it always
    /// was, and a span that was not recorded is not -- no colour of a value
    /// in it, no trace, the row hatched in grey -- in a row of levels and in
    /// a row with slopes, in both styles.
    #[test]
    fn a_span_not_recorded_does_not_look_like_a_bad_value() {
        let _rt = runtime();
        for sloped in [false, true] {
            for style in [AnalogRenderStyle::Step, AnalogRenderStyle::Interpolated] {
                // (the first level is in the middle of the row's scale)
                let mut events = vec![
                    (0, Ev::Level(1.5)),
                    (2 * US, Ev::Level(surfer_translation_types::NAN_UNRECORDED)),
                    (4 * US, Ev::Level(2.0)),
                    (6 * US, Ev::Level(f64::NAN)),
                    (8 * US, Ev::Level(1.0)),
                ];
                if sloped {
                    events.push((9 * US, Ev::Slope(1.0, 2.0e5)));
                }
                let mut state = state_of(real_waves(ps(), &[("x", &events)], Some(10 * US)));
                add_analog(&mut state, "x", style);
                let picture = picture(&mut state);
                let what = format!("{style:?}, slopes: {sloped}");

                // The NaN: a block of the colour of the undefined, as high
                // as the trace has room (eight lines of text).  Its rows
                // are the rows looked at in the other spans, less two at
                // each edge.
                let block = {
                    let canvas = state.last_canvas_rect.borrow().unwrap();
                    let waves = state.user.waves.as_ref().unwrap();
                    let px = waves.viewports[0].pixel_from_time(
                        &BigInt::from(7 * US),
                        canvas.width(),
                        waves.time_range(),
                    );
                    let x = (canvas.left() + px).round() as u32;
                    trace_rows(&picture, x, state.user.config.theme.variable_undef)
                };
                let (top, bottom) = (block[0], *block.last().unwrap());
                assert_eq!(block.len() as u32, bottom - top + 1, "{what}: one block");
                let line = state.user.config.layout.waveforms_line_height;
                assert!(
                    (block.len() as f32 - 8.0 * line).abs() <= 2.0,
                    "{what}: {} rows",
                    block.len()
                );
                let band = (top + 2, bottom - 2);
                let span = |from: u64, to: u64| span_of(&state, &picture, band, from, to);
                let nan = span(6 * US, 8 * US);
                assert_eq!(nan.undefined, 1.0, "{what}");
                // not recorded: none of that colour, nor any other, and no
                // trace; the row is not left bare either, and has the grey
                // lines of the hatching, which are lines and not a block
                let gap = span(2 * US, 4 * US);
                assert_eq!(gap.undefined, 0.0, "{what}");
                assert_eq!(gap.trace, 0.0, "{what}");
                assert_eq!(gap.coloured, 0.0, "{what}");
                assert!(gap.bare < 0.01, "{what}: {}", gap.bare);
                assert!(
                    gap.grey_lines > 0.08 && gap.grey_lines < 0.5,
                    "{what}: {}",
                    gap.grey_lines
                );
                // where the signal was recorded: the trace on the bare row
                let level = span(0, 2 * US);
                assert_eq!(level.undefined, 0.0, "{what}");
                assert_eq!(level.grey_lines, 0.0, "{what}");
                assert!(level.trace > 0.0 && level.trace < 0.1, "{what}");
                assert!(level.bare > 0.8, "{what}: {}", level.bare);
            }
        }
    }

    /// A signal without a single change (a run that has written nothing of
    /// it yet) has no data to go by: how its row is drawn is decided when it
    /// has.  `late` then has ramps and becomes an analog row; `flat` has
    /// levels and stays a row of texts.
    #[test]
    fn a_signal_without_a_change_yet_is_decided_when_it_has_one() {
        let _rt = runtime();
        let none: [(u64, Ev); 0] = [];
        let mut state = state_of(real_waves(
            ps(),
            &[("tri", &tri(3)), ("late", &none), ("flat", &none)],
            Some(4 * US),
        ));
        let height = state.user.config.layout.analog_waveform_multiplier;
        let shown = |state: &SystemState, name: &str| {
            let waves = state.user.waves.as_ref().unwrap();
            let want = var(name);
            let row = waves
                .displayed_items
                .values()
                .find_map(|item| match item {
                    DisplayedItem::Variable(v) if v.variable_ref == want => Some(v),
                    _ => None,
                })
                .expect("a row of the variable");
            (
                row.analog.as_ref().map(|analog| analog.settings),
                row.height_scaling_factor,
                row.analog_default_pending,
            )
        };
        state.update(Message::AddVariables(vec![var("late"), var("flat")]));
        wait_for(&mut state, "loading", SystemState::waves_fully_loaded);
        // loaded, and nothing in them
        {
            let waves = state.user.waves.as_ref().unwrap().inner.as_waves().unwrap();
            assert!(waves.is_signal_loaded(&waves.signal_id(&var("late")).unwrap()));
            assert_eq!(waves.has_slopes(&var("late")), None);
        }
        assert_eq!(shown(&state, "late"), (None, None, true));
        assert_eq!(shown(&state, "flat"), (None, None, true));

        // the run goes on (a store followed in place)
        let levels = [(5 * US, Ev::Level(1.0)), (6 * US, Ev::Level(2.0))];
        let (_, body) = encode(
            ps(),
            &[("tri", &tri(10)), ("late", &tri(10)), ("flat", &levels)],
            Some(11 * US),
        );
        let cmd = {
            let waves = state.user.waves.as_mut().unwrap();
            let WaveContainer::Wellen(container) = waves.inner.as_waves_mut().unwrap() else {
                panic!("a wellen container")
            };
            let cmd = container
                .follow_body(body)
                .expect("the signals are loaded again");
            waves.refresh_time_range(false);
            waves.update_viewports();
            cmd
        };
        state.invalidate_draw_commands();
        state.load_variables(cmd);
        wait_for(&mut state, "loading again", |s| {
            s.waves_fully_loaded() && s.user.waves.as_ref().unwrap().signal_generation == 1
        });
        assert_eq!(
            shown(&state, "late"),
            (
                Some(AnalogSettings {
                    render_style: AnalogRenderStyle::Step,
                    y_axis_scale: AnalogYAxisScale::Viewport,
                    ..Default::default()
                }),
                Some(height),
                false
            )
        );
        // (levels, in a waveform that is not a store: none of its signals
        // can get slopes, so this is decided for good)
        assert_eq!(shown(&state, "flat"), (None, None, false));
        {
            let waves = state.user.waves.as_ref().unwrap().inner.as_waves().unwrap();
            assert_eq!(waves.has_slopes(&var("flat")), Some(false));
            assert!(!waves.may_get_slopes(&var("flat")));
        }
        // and the row is drawn from what has arrived
        settle(&mut state);
    }
}
