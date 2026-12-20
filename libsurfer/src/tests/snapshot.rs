use std::{env, fs::File, io::IsTerminal};

use crate::{arrow::WavePoint, graphics::Anchor};
use base64::{Engine, engine::general_purpose};
use camino::{Utf8Path, Utf8PathBuf};
use egui::{Event, Modifiers, PointerButton, Pos2, RawInput, Rect};
use egui_skia_renderer::{EguiSkia, EncodedImageFormat, create_surface, draw_onto_surface};
use emath::Vec2;
use ftr_parser::types::{GeneratorId, StreamId, TransactionId};
use image::{DynamicImage, ImageFormat};
use num::{BigInt, bigint::ToBigInt};
use project_root::get_project_root;
use test_log::test;
use tracing::info;

use crate::{
    Message, MoveDir, StartupParams, SystemState, WaveSource,
    async_util::AsyncJob,
    clock_highlighting::ClockHighlightType,
    config::{FocusHighlight, SurferConfig, TransitionValue},
    displayed_item::{DisplayedFieldRef, DisplayedItem, DisplayedItemRef},
    displayed_item_tree::VisibleItemIndex,
    graphics::{Direction, GrPoint, Graphic, GraphicId, GraphicsY},
    hierarchy::{HierarchyStyle, ParameterDisplayLocation, ScopeExpandType},
    message::MessageTarget,
    setup_custom_font,
    state::UserState,
    trace_style::TraceStyle,
    transaction_container::{StreamScopeRef, TransactionRef, TransactionStreamRef},
    variable_filter::{VariableIOFilterType, VariableNameFilterType},
    variable_name_type::VariableNameType,
    wave_container::{ScopeRef, ScopeRefExt, VariableRef, VariableRefExt},
    wave_data::ScopeType,
    wave_source::{LoadOptions, STATE_FILE_EXTENSION},
};

/// Default snapshot size
const SNAPSHOT_WIDTH: f32 = 1280.0;
const SNAPSHOT_HEIGHT: f32 = 720.0;
const SNAPSHOT_SIZE: Vec2 = Vec2::new(SNAPSHOT_WIDTH, SNAPSHOT_HEIGHT);

fn print_image(img: &DynamicImage) {
    if std::io::stdout().is_terminal() {
        let mut bytes = vec![];
        img.write_to(&mut std::io::Cursor::new(&mut bytes), ImageFormat::Png)
            .unwrap();
        let b64 = general_purpose::STANDARD.encode(&bytes);
        println!(
            "\x1b]1337;File=size={size};width=auto;height=auto;inline=1:{b64}\x1b]\x1b[1E",
            size = bytes.len()
        );
    }
}

/// Compare a rendered image against the stored snapshot, writing a new snapshot
/// and diff if they differ.  Shared by [`render_and_compare_inner`] and tests
/// that need custom rendering (e.g. injecting pointer events to open menus).
fn compare_with_snapshot(filename: &Utf8Path, new: &DynamicImage) {
    let root = get_project_root().expect("Failed to get root");
    let previous_image_file = root.join("snapshots").join(filename).with_extension("png");

    let (write_new_file, diff) = if previous_image_file.exists() {
        let prev = image::open(previous_image_file.clone()).unwrap_or_else(|_| {
            panic!("Failed to load previous image from {previous_image_file:?}")
        });
        let result =
            image_compare::rgb_hybrid_compare(&new.clone().into_rgb8(), &prev.clone().into_rgb8())
                .expect("Comparison failing");
        let (score, map) = (result.score, result.image);
        (score <= 0.99999, Some((score, map)))
    } else {
        (true, None)
    };

    let new_file = root
        .join("snapshots")
        .join(filename)
        .with_extension("new.png");

    if new_file.exists() {
        std::fs::remove_file(&new_file).expect("Failed to remove existing snapshot file");
    }
    if write_new_file {
        std::fs::create_dir_all("snapshots").expect("Failed to create snapshots dir");
        new.write_to(
            &mut File::create(&new_file)
                .unwrap_or_else(|_| panic!("Failed to create {new_file:?}")),
            ImageFormat::Png,
        )
        .unwrap_or_else(|_| panic!("Failed to write new image to {new_file:?}"));
    }

    match (write_new_file, diff) {
        (true, Some((score, map))) => {
            let diff_img = map.to_color_map();
            let diff_file = root
                .join("snapshots")
                .join(filename)
                .with_extension("diff.png");
            diff_img
                .save(diff_file.clone())
                .unwrap_or_else(|_| panic!("Failed to save diff file to {diff_file:?}"));

            let prev = image::open(previous_image_file.clone()).unwrap_or_else(|_| {
                panic!("Failed to load previous image from {previous_image_file:?}")
            });
            println!("Previous: {previous_image_file:?}");
            print_image(&prev);
            println!("New: {new_file:?}");
            print_image(new);
            println!("Diff: {diff_file:?}");
            print_image(&diff_img);
            panic!(
                "Snapshot diff. Score: {score}\n\told: {previous_image_file:?}\n\tnew: {new_file:?}"
            )
        }
        (true, None) => {
            print_image(new);
            panic!("New snapshot image (saved to {new_file:?})")
        }
        (false, _) => {}
    }
}

pub(crate) fn render_and_compare_inner(
    filename: &Utf8Path,
    state: impl Fn() -> SystemState,
    size: Vec2,
    feathering: bool,
    threshold_score: f64,
) {
    info!("test up and running");

    // https://tokio.rs/tokio/topics/bridging
    // We want to run the gui in the main thread, but some long running tasks like
    // loading VCDs should be done asynchronously. We can't just use std::thread to
    // do that due to wasm support, so we'll start a tokio runtime
    let runtime = tokio::runtime::Builder::new_current_thread()
        .worker_threads(1)
        .enable_all()
        .build()
        .unwrap();

    let _enter = runtime.enter();

    std::thread::spawn(move || {
        runtime.block_on(async {
            loop {
                tokio::time::sleep(tokio::time::Duration::from_secs(3600)).await;
            }
        });
    });

    let mut state = state();
    state.user.show_statusbar = Some(false);
    // disable the default timeline
    state.user.show_default_timeline = Some(!state.show_default_timeline());

    let size_i = (size.x as i32, size.y as i32);

    let mut surface = create_surface(size_i);
    surface.canvas().clear(egui_skia_renderer::Color::BLACK);

    draw_onto_surface(
        &mut surface,
        |ctx| {
            ctx.memory_mut(|mem| mem.options.tessellation_options.feathering = feathering);
            ctx.set_visuals(state.get_visuals());
            setup_custom_font(ctx);
            let msgs = state.draw(ctx, Some(size));
            // Process only BuildAnalogCache messages as other messages can be fuzzy (command matcher)
            for msg in msgs {
                if matches!(msg, Message::BuildAnalogCache { .. }) {
                    state.update(msg);
                }
            }
            // Wait for analog cache builds to complete
            while !state.analog_caches_ready() {
                std::thread::sleep(std::time::Duration::from_millis(1));
                state.handle_async_messages();
            }
        },
        Some(egui_skia_renderer::RasterizeOptions {
            frames_before_screenshot: 5,
            ..Default::default()
        }),
    );

    let data = surface
        .image_snapshot()
        .encode(None, EncodedImageFormat::PNG, None)
        .expect("Failed to encode image");
    let new = image::load_from_memory(&data).expect("Failed to decode png with image crate");

    let root = get_project_root().expect("Failed to get root");

    let previous_image_file = root.join("snapshots").join(filename).with_extension("png");

    let (write_new_file, diff) = if previous_image_file.exists() {
        let prev = image::open(previous_image_file.clone()).unwrap_or_else(|_| {
            panic!("Failed to load previous image from {previous_image_file:?}")
        });
        let result =
            image_compare::rgb_hybrid_compare(&new.clone().into_rgb8(), &prev.clone().into_rgb8())
                .expect("Comparison failing");
        // comparator.create_image_rgb(&prev_imgref.as_ref(), width, height);

        let (score, map) = (result.score, result.image);
        (score <= threshold_score, Some((score, map)))
    } else {
        (true, None)
    };

    let new_file = root
        .join("snapshots")
        .join(filename)
        .with_extension("new.png");

    if new_file.exists() {
        std::fs::remove_file(&new_file).expect("Failed to remove existing snapshot file");
    }
    if write_new_file {
        std::fs::create_dir_all("snapshots").expect("Failed to create snapshots dir");
        new.write_to(
            &mut File::create(&new_file)
                .unwrap_or_else(|_| panic!("Failed to create {new_file:?}")),
            ImageFormat::Png,
        )
        .unwrap_or_else(|_| panic!("Failed to write new image to {new_file:?}"));
    }

    match (write_new_file, diff) {
        (true, Some((score, map))) => {
            let diff_img = map.to_color_map();
            let diff_file = root
                .join("snapshots")
                .join(filename)
                .with_extension("diff.png");

            diff_img
                .save(diff_file.clone())
                .unwrap_or_else(|_| panic!("Failed to save diff file to {diff_file:?}"));

            let prev = image::open(previous_image_file.clone()).unwrap_or_else(|_| {
                panic!("Failed to load previous image from {previous_image_file:?}")
            });
            println!("Previous: {previous_image_file:?}");
            print_image(&prev);
            println!("New: {new_file:?}");
            print_image(&new);

            println!("Diff: {diff_file:?}");
            print_image(&diff_img);

            panic!(
                "Snapshot diff. Score: {score}\n\told: {previous_image_file:?}\n\tnew: {new_file:?}"
            )
        }
        (true, None) => {
            print_image(&new);
            panic!("New snapshot image (saved to {new_file:?})")
        }
        (false, _) => {}
    }
}

pub(crate) fn render_and_compare(filename: &Utf8Path, state: impl Fn() -> SystemState) {
    render_and_compare_inner(filename, state, SNAPSHOT_SIZE, false, 0.99999);
}

macro_rules! snapshot_ui {
    ($name:ident, $state:expr) => {
        #[test]
        fn $name() {
            render_and_compare(&Utf8PathBuf::from(stringify!($name)), $state);
        }
    };
}

macro_rules! snapshot_empty_state_with_msgs {
    ($name:ident, $msgs:expr) => {
        snapshot_ui! {$name, || {
            let mut state = SystemState::new_default_config().unwrap().with_params(StartupParams::default());
            for msg in $msgs {
                state.update(msg);
            }
            state
        }}
    };
}

macro_rules! snapshot_ui_with_file_and_msgs {
    ($name:ident, $file:expr,state_mods: $initial_state_mods:expr, $msgs:expr) => {
        snapshot_ui_with_file_and_msgs!($name, $file, $initial_state_mods, $msgs);
    };
    ($name:ident, $file:expr, $msgs:expr) => {
        snapshot_ui_with_file_and_msgs!($name, $file, (|_state| {}), $msgs);
    };
    ($name:ident, $file:expr, $initial_state_mod:expr, $msgs:expr) => {
        snapshot_ui_with_file_and_msgs!($name, $file, $initial_state_mod, $msgs, []);
    };
    ($name:ident, $file:expr, $initial_state_mod:expr, $msgs:expr, $late_msgs:expr) => {
        snapshot_ui!($name, || {
            let mut state = SystemState::new_default_config()
                .unwrap()
                .with_params(StartupParams {
                    waves: Some(WaveSource::File(
                        get_project_root().unwrap().join($file).try_into().unwrap(),
                    )),
                    startup_commands: vec![],
                    ..Default::default()
                });

            $initial_state_mod(&mut state);

            let load_start = std::time::Instant::now();

            loop {
                state.handle_async_messages();
                state.handle_batch_commands();
                if state.waves_fully_loaded() {
                    break;
                }

                if load_start.elapsed().as_secs() > 10 {
                    panic!("Timeout")
                }
            }
            state.add_batch_message(Message::SetMenuVisible(false));
            state.add_batch_message(Message::SetSidePanelVisible(false));
            state.add_batch_message(Message::SetToolbarVisible(false));
            state.add_batch_message(Message::SetOverviewVisible(false));
            state.add_batch_message(Message::CloseOpenSiblingStateFileDialog {
                load_state: false,
                do_not_show_again: true,
            });
            state.add_batch_messages($msgs);

            // make sure all the signals added by the proceeding messages are properly loaded
            wait_for_waves_fully_loaded(&mut state, 10);

            let late_msgs: Vec<Message> = $late_msgs.into();
            if !late_msgs.is_empty() {
                // Do a preliminary draw to enable scrolling before processing late messages
                let mut surface = create_surface((SNAPSHOT_WIDTH as i32, SNAPSHOT_HEIGHT as i32));
                draw_onto_surface(
                    &mut surface,
                    |ui| {
                        setup_custom_font(ui);
                        state.draw(ui, Some(SNAPSHOT_SIZE));
                    },
                    None,
                );

                for msg in late_msgs {
                    state.update(msg);
                }
            }

            state
        });
    };
}

/// Run a snapshot test called `$name` loading the theme `$theme`.
macro_rules! snapshot_ui_with_theme {
    ($name:ident, $theme:expr) => {
        snapshot_ui_with_file_and_msgs! {$name, "examples/theme_demo.ghw", [
            Message::AddScope(ScopeRef::from_strs(&["theme_demo"]), false),
            Message::AddTimeLine(None),
            Message::CloseOpenSiblingStateFileDialog {load_state: false, do_not_show_again: true},
            Message::FocusItem(VisibleItemIndex(0)),
            Message::MoveCursorToTransition { next: true, variable: None, skip_zero: true },
            Message::SetFocusHighlight(FocusHighlight::Background),
            Message::SelectTheme(Some($theme.to_string()))
        ]}
    };
}

#[test]
fn render_readme_screenshot() {
    render_and_compare_inner(
        &Utf8PathBuf::from("render_readme_screenshot"),
        || {
            let mut state = SystemState::new_default_config()
                .unwrap()
                .with_params(StartupParams {
                    waves: Some(WaveSource::File(
                        get_project_root()
                            .unwrap()
                            .join("examples")
                            .join("picorv32.vcd")
                            .try_into()
                            .unwrap(),
                    )),
                    ..Default::default()
                });

            let load_start = std::time::Instant::now();

            loop {
                state.handle_async_messages();
                state.handle_batch_commands();

                if state.waves_fully_loaded() {
                    break;
                }

                if load_start.elapsed().as_secs() > 10 {
                    panic!("Timeout")
                }
            }
            let msgs = vec![
                Message::SetActiveScope(Some(ScopeType::WaveScope(ScopeRef::from_strs(&[
                    "testbench",
                    "top",
                ])))),
                Message::AddVariables(vec![
                    VariableRef::from_hierarchy_string("testbench.top.clk"),
                    VariableRef::from_hierarchy_string("testbench.top.uut.pcpi_insn"),
                    VariableRef::from_hierarchy_string(
                        "testbench.top.uut.picorv32_core.mem_do_rinst",
                    ),
                ]),
                Message::CloseOpenSiblingStateFileDialog {
                    load_state: false,
                    do_not_show_again: true,
                },
                Message::VariableFormatChange(
                    MessageTarget::Explicit(DisplayedFieldRef {
                        item: DisplayedItemRef(1),
                        field: vec![],
                    }),
                    String::from("Clock"),
                ),
                Message::VariableFormatChange(
                    MessageTarget::Explicit(DisplayedFieldRef {
                        item: DisplayedItemRef(2),
                        field: vec![],
                    }),
                    String::from("RV32"),
                ),
                Message::FocusItem(VisibleItemIndex(2)),
                Message::AddDivider(None, None),
                Message::AddDivider(Some("Top module:".to_string()), None),
                Message::ItemColorChange(
                    MessageTarget::CurrentSelection,
                    Some("green".to_string()),
                ),
                Message::AddScope(ScopeRef::from_strs(&["testbench", "top"]), false),
                Message::ZoomToRange {
                    start: 1612078.to_bigint().unwrap(),
                    end: 2176254.to_bigint().unwrap(),
                    viewport_idx: 0,
                },
                Message::SetMarker {
                    id: 0,
                    time: 1764339.to_bigint().unwrap(),
                },
                Message::ItemColorChange(
                    MessageTarget::CurrentSelection,
                    Some("orange".to_string()),
                ),
                Message::SetMarker {
                    id: 1,
                    time: 1912676.to_bigint().unwrap(),
                },
                Message::ItemColorChange(
                    MessageTarget::CurrentSelection,
                    Some("violet".to_string()),
                ),
                Message::CursorSet(1820000.to_bigint().unwrap()),
            ];
            state.add_batch_messages(msgs);

            // make sure all the signals added by the proceeding messages are properly loaded
            wait_for_waves_fully_loaded(&mut state, 10);

            state
        },
        Vec2::new(1440., 810.),
        true,
        0.99,
    );
}

snapshot_ui! {startup_screen_looks_fine, || {
    SystemState::new_default_config().unwrap().with_params(StartupParams::default())
}}

snapshot_ui!(menu_can_be_hidden, || {
    let mut state = SystemState::new_default_config()
        .unwrap()
        .with_params(StartupParams::default());
    let msgs = [Message::SetMenuVisible(false)];
    for message in msgs {
        state.update(message);
    }
    state
});

snapshot_ui!(side_panel_can_be_hidden, || {
    let mut state = SystemState::new_default_config()
        .unwrap()
        .with_params(StartupParams::default());
    let msgs = [Message::SetSidePanelVisible(false)];
    for message in msgs {
        state.update(message);
    }
    state
});

snapshot_ui!(toolbar_can_be_hidden, || {
    let mut state = SystemState::new_default_config()
        .unwrap()
        .with_params(StartupParams::default());
    let msgs = [Message::SetToolbarVisible(false)];
    for message in msgs {
        state.update(message);
    }
    state
});

snapshot_ui!(overview_can_be_hidden, || {
    let mut state = SystemState::new_default_config()
        .unwrap()
        .with_params(StartupParams {
            waves: Some(WaveSource::File(
                get_project_root()
                    .unwrap()
                    .join("examples")
                    .join("counter.vcd")
                    .try_into()
                    .unwrap(),
            )),
            ..Default::default()
        });

    loop {
        state.handle_async_messages();
        state.handle_batch_commands();
        if state.waves_fully_loaded() {
            break;
        }
    }
    state.update(Message::CloseOpenSiblingStateFileDialog {
        load_state: false,
        do_not_show_again: true,
    });
    state.update(Message::AddVariables(vec![
        VariableRef::from_hierarchy_string("tb.dut.counter"),
    ]));
    state.update(Message::CursorSet(BigInt::from(10)));
    state.update(Message::SetOverviewVisible(false));
    // make sure all the signals added by the proceeding messages are properly loaded
    wait_for_waves_fully_loaded(&mut state, 10);
    state
});

snapshot_ui!(statusbar_can_be_hidden, || {
    let mut state = SystemState::new_default_config()
        .unwrap()
        .with_params(StartupParams {
            waves: Some(WaveSource::File(
                get_project_root()
                    .unwrap()
                    .join("examples")
                    .join("counter.vcd")
                    .try_into()
                    .unwrap(),
            )),
            ..Default::default()
        });

    loop {
        state.handle_async_messages();
        state.handle_batch_commands();
        if state.waves_fully_loaded() {
            break;
        }
    }
    state.update(Message::CloseOpenSiblingStateFileDialog {
        load_state: false,
        do_not_show_again: true,
    });
    state.update(Message::AddVariables(vec![
        VariableRef::from_hierarchy_string("tb.dut.counter"),
    ]));
    state.update(Message::CursorSet(BigInt::from(10)));
    state.update(Message::SetStatusbarVisible(false));
    // make sure all the signals added by the proceeding messages are properly loaded
    wait_for_waves_fully_loaded(&mut state, 10);
    state
});

snapshot_ui! {example_vcd_renders, || {
    let mut state = SystemState::new_default_config().unwrap().with_params(StartupParams {
        waves: Some(WaveSource::File(get_project_root().unwrap().join("examples").join("counter.vcd").try_into().unwrap())),
        ..Default::default()
    });

    loop {
        state.handle_async_messages();
        state.handle_batch_commands();
        if state.waves_fully_loaded() {
            break;
        }
    }

    state.update(Message::SetMenuVisible(false));
    state.update(Message::SetSidePanelVisible(false));
    state.update(Message::SetToolbarVisible(false));
    state.update(Message::SetOverviewVisible(false));
    state.update(Message::CloseOpenSiblingStateFileDialog {load_state: false, do_not_show_again: true});
    state.update(Message::AddScope(ScopeRef::from_strs(&["tb"]), false));
    state.update(Message::AddScope(ScopeRef::from_strs(&["tb", "dut"]), false));
    // make sure all the signals added by the proceeding messages are properly loaded
    wait_for_waves_fully_loaded(&mut state, 10);
    state
}}

snapshot_empty_state_with_msgs! {
    dialogs_work,
    [
        Message::SetMenuVisible(false),
        Message::SetSidePanelVisible(false),
        Message::SetToolbarVisible(false),
        Message::SetOverviewVisible(false),
        Message::CloseOpenSiblingStateFileDialog {load_state: false, do_not_show_again: true},
        Message::SetUrlEntryVisible(true, None),  // No need to provide callback
        Message::SetKeyHelpVisible(true),
        Message::SetGestureHelpVisible(true),
        Message::SetLicenseVisible(true),
    ]
}
snapshot_empty_state_with_msgs! {
    quick_start_works,
    [
        Message::SetQuickStartVisible(true),
    ]
}

snapshot_ui_with_file_and_msgs! {top_level_signals_have_no_aliasing, "examples/picorv32.vcd", [
    Message::AddScope(ScopeRef::from_strs(&["testbench"]), false)
]}

snapshot_ui_with_file_and_msgs! {expand_scope_works, "examples/counter.vcd", [
    Message::SetSidePanelVisible(true),
    Message::AddScope(ScopeRef::from_strs(&["tb"]), true),
    Message::ExpandScope(ScopeExpandType::ExpandSpecific(ScopeRef::from_strs(&["tb", "dut"]))),
]}

snapshot_ui_with_file_and_msgs! {expand_all_scopes_works, "examples/counter.vcd", [
    Message::SetSidePanelVisible(true),
    Message::AddScope(ScopeRef::from_strs(&["tb"]), true),
    Message::ExpandScope(ScopeExpandType::ExpandAll),
]}

snapshot_ui! {resizing_the_canvas_redraws, || {
    let mut state = SystemState::new_default_config().unwrap().with_params(StartupParams {
        waves: Some(WaveSource::File(get_project_root().unwrap().join("examples").join("counter.vcd").try_into().unwrap())),
        ..Default::default()
    });

    loop {
        state.handle_async_messages();
        state.handle_batch_commands();
        if state.waves_fully_loaded() {
            break;
        }
    }

    state.update(Message::SetMenuVisible(false));
    state.update(Message::SetToolbarVisible(false));
    state.update(Message::SetOverviewVisible(false));
    state.update(Message::AddScope(ScopeRef::from_strs(&["tb"]), false));
    state.update(Message::CloseOpenSiblingStateFileDialog {load_state: false, do_not_show_again: true});
    state.update(Message::CursorSet(BigInt::from(100)));
    // make sure all the signals added by the proceeding messages are properly loaded
    wait_for_waves_fully_loaded(&mut state, 10);

    // Render the UI once with the sidebar shown
    let size_i = (SNAPSHOT_WIDTH as i32, SNAPSHOT_HEIGHT as i32);
    let mut surface = create_surface(size_i);
    surface.canvas().clear(egui_skia_renderer::Color::BLACK);

    draw_onto_surface(
        &mut surface,
        |ctx| {
            ctx.memory_mut(|mem| mem.options.tessellation_options.feathering = false);
            ctx.set_visuals(state.get_visuals());

            state.draw(ctx, Some(SNAPSHOT_SIZE));
        },
        None,
    );

    state.update(Message::SetSidePanelVisible(false));

    state
}}

snapshot_ui_with_file_and_msgs! {set_variable_name_type, "examples/counter.vcd", [
    Message::AddVariables(vec![VariableRef::from_hierarchy_string("tb.dut.clk"),
                               VariableRef::from_hierarchy_string("tb.dut.clk"),
                               VariableRef::from_hierarchy_string("tb.dut.clk"),
                               VariableRef::from_hierarchy_string("tb.clk")]),
    Message::ChangeVariableNameType(MessageTarget::Explicit(VisibleItemIndex(0)), VariableNameType::Global),
    Message::FocusItem(VisibleItemIndex(1)),
    Message::ChangeVariableNameType(MessageTarget::CurrentSelection, VariableNameType::Unique),
    Message::ChangeVariableNameType(MessageTarget::Explicit(VisibleItemIndex(2)), VariableNameType::Local),
    Message::ChangeVariableNameType(MessageTarget::Explicit(VisibleItemIndex(3)), VariableNameType::Unique),
]}

snapshot_ui_with_file_and_msgs! {clock_pulses_render_line, "examples/counter.vcd", [
    Message::AddScope(ScopeRef::from_strs(&["tb"]), false),
    Message::VariableFormatChange(MessageTarget::Explicit(DisplayedFieldRef{item: DisplayedItemRef(2), field: vec![]}), String::from("Clock")),
    Message::SetClockHighlightType(ClockHighlightType::Line),
]}

snapshot_ui_with_file_and_msgs! {clock_pulses_render_cycle, "examples/counter.vcd", [
    Message::AddScope(ScopeRef::from_strs(&["tb"]), false),
    Message::VariableFormatChange(MessageTarget::Explicit(DisplayedFieldRef{item: DisplayedItemRef(2), field: vec![]}), String::from("Clock")),
    Message::SetClockHighlightType(ClockHighlightType::Cycle),
]}

snapshot_ui_with_file_and_msgs! {clock_pulses_render_none, "examples/counter.vcd", [
    Message::AddScope(ScopeRef::from_strs(&["tb"]), false),
    Message::VariableFormatChange(MessageTarget::Explicit(DisplayedFieldRef{item: DisplayedItemRef(2), field: vec![]}), String::from("Clock")),
    Message::SetClockHighlightType(ClockHighlightType::None),
]}

snapshot_ui_with_file_and_msgs! {multiple_clock_pulses_render_line, "examples/three_clocks.vcd", [
    Message::AddScope(ScopeRef::from_strs(&["logic"]), false),
    Message::VariableFormatChange(MessageTarget::Explicit(DisplayedFieldRef{item: DisplayedItemRef(2), field: vec![]}), String::from("Clock")),
    Message::VariableFormatChange(MessageTarget::Explicit(DisplayedFieldRef{item: DisplayedItemRef(3), field: vec![]}), String::from("Clock")),
    Message::VariableFormatChange(MessageTarget::Explicit(DisplayedFieldRef{item: DisplayedItemRef(1), field: vec![]}), String::from("Clock")),
    Message::SetClockHighlightType(ClockHighlightType::Line),
]}

snapshot_ui_with_file_and_msgs! {multiple_clock_pulses_render_cycle, "examples/three_clocks.vcd", [
    Message::AddScope(ScopeRef::from_strs(&["logic"]), false),
    Message::VariableFormatChange(MessageTarget::Explicit(DisplayedFieldRef{item: DisplayedItemRef(2), field: vec![]}), String::from("Clock")),
    Message::VariableFormatChange(MessageTarget::Explicit(DisplayedFieldRef{item: DisplayedItemRef(3), field: vec![]}), String::from("Clock")),
    Message::VariableFormatChange(MessageTarget::Explicit(DisplayedFieldRef{item: DisplayedItemRef(1), field: vec![]}), String::from("Clock")),
    Message::SetClockHighlightType(ClockHighlightType::Cycle),
]}

snapshot_ui_with_file_and_msgs! {multiple_clock_pulses_render_none, "examples/three_clocks.vcd", [
    Message::AddScope(ScopeRef::from_strs(&["logic"]), false),
    Message::VariableFormatChange(MessageTarget::Explicit(DisplayedFieldRef{item: DisplayedItemRef(3), field: vec![]}), String::from("Clock")),
    Message::VariableFormatChange(MessageTarget::Explicit(DisplayedFieldRef{item: DisplayedItemRef(1), field: vec![]}), String::from("Clock")),
    Message::VariableFormatChange(MessageTarget::Explicit(DisplayedFieldRef{item: DisplayedItemRef(2), field: vec![]}), String::from("Clock")),
    Message::SetClockHighlightType(ClockHighlightType::None),
]}

snapshot_ui_with_file_and_msgs! {recursive_add_scope, "examples/counter.vcd", [
    Message::AddScope(ScopeRef::from_strs(&["tb"]), true),
]}

snapshot_ui_with_file_and_msgs! {recursive_add_scope_with_types, "examples/manytypes2.fst", [
    Message::AddScope(ScopeRef::from_strs(&["comprehensive2_tb"]), true),
]}

snapshot_ui_with_file_and_msgs! {add_scope_as_group, "examples/picorv32.vcd", [
    Message::AddScopeAsGroup(ScopeRef::from_strs(&["testbench"]), false),
]}

snapshot_ui_with_file_and_msgs! {add_scope_as_group_recursively, "examples/picorv32.vcd", [
    Message::AddScopeAsGroup(ScopeRef::from_strs(&["testbench"]), true),
]}

snapshot_ui_with_file_and_msgs! {vertical_scrolling_works, "examples/picorv32.vcd",
    (|_state| {}),
    [Message::AddScope(ScopeRef::from_strs(&["testbench", "top", "mem"]), false)],
    [
        Message::VerticalScroll(MoveDir::Down, 3),
        Message::VerticalScroll(MoveDir::Up, 1),
    ]
}

snapshot_ui_with_file_and_msgs! {vcd_with_empty_scope_loads, "examples/verilator_empty_scope.vcd", [
    Message::AddScope(ScopeRef::from_strs(&["top_test"]), false),
]}

snapshot_ui_with_file_and_msgs! {fst_with_sv_data_types_loads, "examples/many_sv_datatypes.fst", [
    Message::AddScope(ScopeRef::from_strs(&["TOP", "SVDataTypeWrapper", "bb"]), false),
]}

snapshot_ui_with_file_and_msgs! {fst_from_vhdl_loads, "examples/vhdl3.fst", [
    Message::AddScope(ScopeRef::from_strs(&["test", "rr"]), false),
]}

snapshot_ui_with_file_and_msgs! {vcd_from_vhdl_loads, "examples/vhdl3.vcd", [
    Message::AddScope(ScopeRef::from_strs(&["test", "rr"]), false),
]}

// This VCD file contains signals that are not initialized at zero and only obtain their first value at a later point.
snapshot_ui_with_file_and_msgs! {vcd_with_non_zero_start_displays_correctly, "examples/gameroy_trace_with_non_zero_start.vcd", [
    Message::AddScope(ScopeRef::from_strs(&["gameroy", "cpu"]), false),
]}

// This VCD file used to cause Issue 145 (https://gitlab.com/surfer-project/surfer/-/issues/145).
// It contains "false" changes, where a change to the same value is reported.
snapshot_ui_with_file_and_msgs! {vcd_with_false_changes_correctly, "examples/issue_145.vcd", [
    Message::AddScope(ScopeRef::from_strs(&["logic"]), false),
]}

// This GHW file was generated with GHDL from a simple VHDL test provided by oscar.
snapshot_ui_with_file_and_msgs! {simple_ghw_loads, "examples/oscar_test.ghw", [
    Message::AddScope(ScopeRef::from_strs(&["test"]), false),
    Message::AddScope(ScopeRef::from_strs(&["test", "rr"]), false),
]}

// This GHW file comes from the GHDL regression suite.
snapshot_ui_with_file_and_msgs! {ghw_from_ghdl_suite_loads, "examples/tb_recv.ghw", [
    Message::AddScope(ScopeRef::from_strs(&["tb_recv"]), false),
    Message::AddScope(ScopeRef::from_strs(&["tb_recv", "dut"]), false),
]}

// This GHW file was generated with GHDL using VHDL fixed_pkg.
snapshot_ui_with_file_and_msgs! {fixedpoint_translator_selected, "examples/vhdlfixed.ghw", [
    Message::AddScope(ScopeRef::from_strs(&["constantadder_fixed_tb", "dut"]), false),
]}

// This FST file was generated with NVC using VHDL numeric_std.
snapshot_ui_with_file_and_msgs! {signed_translator_selected, "examples/vhdlsigned.fst", [
    Message::AddScope(ScopeRef::from_strs(&["constantadder_tb", "dut"]), false),
]}

snapshot_ui_with_file_and_msgs! {divider_works, "examples/counter.vcd", [
    Message::AddScope(ScopeRef::from_strs(&["tb"]), false),
    Message::AddDivider(Some("Divider".to_string()), None),
    Message::AddScope(ScopeRef::from_strs(&["tb"]), false),
    Message::ItemBackgroundColorChange(MessageTarget::Explicit(VisibleItemIndex(4)), Some("Blue".to_string())),
    Message::ItemColorChange(MessageTarget::Explicit(VisibleItemIndex(4)), Some("Green".to_string()))
]}

snapshot_ui_with_file_and_msgs! {markers_work, "examples/counter.vcd", [
    Message::SetOverviewVisible(true),
    Message::AddScope(ScopeRef::from_strs(&["tb"]), false),
    Message::CursorSet(BigInt::from(600)),
    Message::MoveMarkerToCursor(2),
    Message::ItemColorChange(MessageTarget::Explicit(VisibleItemIndex(4)), Some("Blue".to_string())),
    Message::CursorSet(BigInt::from(200)),
    Message::MoveMarkerToCursor(1),
    Message::ItemColorChange(MessageTarget::Explicit(VisibleItemIndex(5)), Some("Green".to_string())),
    Message::CursorSet(BigInt::from(500)),
]}

snapshot_ui_with_file_and_msgs! {markers_dialog_work, "examples/counter.vcd", [
    Message::SetOverviewVisible(true),
    Message::AddScope(ScopeRef::from_strs(&["tb"]), false),
    Message::CursorSet(BigInt::from(600)),
    Message::MoveMarkerToCursor(2),
    Message::ItemColorChange(MessageTarget::Explicit(VisibleItemIndex(4)), Some("Blue".to_string())),
    Message::CursorSet(BigInt::from(200)),
    Message::MoveMarkerToCursor(1),
    Message::ItemColorChange(MessageTarget::Explicit(VisibleItemIndex(5)), Some("Green".to_string())),
    Message::CursorSet(BigInt::from(100)),
    Message::MoveMarkerToCursor(3),
    Message::ItemColorChange(MessageTarget::Explicit(VisibleItemIndex(6)), Some("Orange".to_string())),
    Message::CursorSet(BigInt::from(350)),
    Message::MoveMarkerToCursor(4),
    Message::ItemColorChange(MessageTarget::Explicit(VisibleItemIndex(7)), Some("Yellow".to_string())),
    Message::CursorSet(BigInt::from(500)),
    Message::SetCursorWindowVisible(true)
]}

snapshot_ui_with_file_and_msgs! {transition_value_next, "examples/counter.vcd", [
    Message::SetOverviewVisible(true),
    Message::SetTransitionValue(TransitionValue::Next),
    Message::AddScope(ScopeRef::from_strs(&["tb"]), false),
    Message::AddScope(ScopeRef::from_strs(&["tb", "dut"]), false),
    Message::CursorSet(BigInt::from(390)),
]}

snapshot_ui_with_file_and_msgs! {transition_value_previous, "examples/counter.vcd", [
    Message::SetOverviewVisible(true),
    Message::SetTransitionValue(TransitionValue::Previous),
    Message::AddScope(ScopeRef::from_strs(&["tb"]), false),
    Message::AddScope(ScopeRef::from_strs(&["tb", "dut"]), false),
    Message::CursorSet(BigInt::from(390)),
]}

snapshot_ui_with_file_and_msgs! {transition_value_both, "examples/counter.vcd", [
    Message::SetOverviewVisible(true),
    Message::SetTransitionValue(TransitionValue::Both),
    Message::AddScope(ScopeRef::from_strs(&["tb"]), false),
    Message::AddScope(ScopeRef::from_strs(&["tb", "dut"]), false),
    Message::CursorSet(BigInt::from(390)),
]}

snapshot_ui_with_file_and_msgs! {transition_value_both_zero_works, "examples/counter.vcd", [
    Message::SetOverviewVisible(true),
    Message::SetTransitionValue(TransitionValue::Both),
    Message::AddScope(ScopeRef::from_strs(&["tb"]), false),
    Message::CursorSet(BigInt::from(0)),
]}

snapshot_ui_with_file_and_msgs! {add_move_delete_marker, "examples/counter.vcd", [
    Message::AddVariables(vec![VariableRef::from_hierarchy_string("tb.dut.counter")]),
    // Add marker with name
    Message::AddMarker{time: 200.into(), name:Some("Test".to_string()), move_focus: true},
    // Add marker w/o name and move it
    Message::AddMarker{time: 200.into(), name: None, move_focus: true},
    Message::SetMarker{id: 1, time: 250.into()},
    // Add marker by moving it to cursor, must create one bec. of ID
    Message::CursorSet(300.into()),
    Message::MoveMarkerToCursor(10),
    // Setting non-existing marker must create one (10)
    Message::SetMarker{id: 11, time: 400.into()},
    // Add and remove a marker again
    Message::AddMarker{time: 350.into(), name: None, move_focus: true},
    Message::RemoveMarker(2),
    // Removing a non-existing marker must not crash
    Message::RemoveMarker(100),
]}

snapshot_ui_with_file_and_msgs! {goto_markers, "examples/counter.vcd", [
    Message::AddScope(ScopeRef::from_strs(&["tb"]), false),
    Message::CursorSet(BigInt::from(600)),
    Message::MoveMarkerToCursor(2),
    Message::GoToMarkerPosition(2, 0)
]}

snapshot_ui_with_file_and_msgs! {delete_markers_via_item, "examples/counter.vcd", [
    Message::AddVariables(vec![VariableRef::from_hierarchy_string("tb.dut.counter")]),
    Message::AddMarker{time: 200.into(), name: None, move_focus: true},
    Message::RemoveVisibleItems(MessageTarget::Explicit(VisibleItemIndex(1))),
    Message::RemoveVisibleItems(MessageTarget::Explicit(VisibleItemIndex(1))),
]}

snapshot_ui_with_file_and_msgs! {add_annotation, "examples/counter.vcd", [
    Message::AddScope(ScopeRef::from_strs(&["tb"]), false),
    Message::RectangleAdded { time_at_start: BigInt::from(300), time_at_end: BigInt::from(500), wave_from: Some(GraphicsY {
        item: DisplayedItemRef(2),
        anchor: Anchor::Top,
    }), wave_to: Some(GraphicsY {
        item: DisplayedItemRef(3),
        anchor: Anchor::Bottom,
    }), rect: Rect::ZERO },
    Message::ArrowAdded { wave_point_from: WavePoint{
        time: BigInt::from(100),
        attached_item: Some(DisplayedItemRef(3)),
        screen_pos: Pos2::new(0., 0.),
    }, wave_point_to: WavePoint{
        time: BigInt::from(200),
        attached_item: Some(DisplayedItemRef(3)),
        screen_pos: Pos2::new(0., 0.)}, head_mode: crate::arrow::ArrowHeadMode::End },
    Message::ArrowAdded { wave_point_from: WavePoint{
        time: BigInt::from(100),
        attached_item: Some(DisplayedItemRef(1)),
        screen_pos: Pos2::new(0., 0.),
    }, wave_point_to: WavePoint{
        time: BigInt::from(200),
        attached_item: Some(DisplayedItemRef(1)),
        screen_pos: Pos2::new(0., 0.)}, head_mode: crate::arrow::ArrowHeadMode::Double },
]}

snapshot_ui_with_file_and_msgs! {annotation_list_works, "examples/counter.vcd", [
    Message::AddScope(ScopeRef::from_strs(&["tb"]), false),
    Message::RectangleAdded { time_at_start: BigInt::from(300), time_at_end: BigInt::from(500), wave_from: Some(GraphicsY {
        item: DisplayedItemRef(2),
        anchor: Anchor::Top,
    }), wave_to: Some(GraphicsY {
        item: DisplayedItemRef(3),
        anchor: Anchor::Bottom,
    }), rect: Rect::ZERO },
    Message::ToggleAnnotationlistVisibility(),
    Message::CreateAnnotationGroup("test".to_string()),
    Message::CreateAnnotationGroup("test2".to_string()),
    Message::DeleteAnnotationGroup("test2".to_string()),
]}

snapshot_ui_with_file_and_msgs! {
    startup_commands_work,
    "examples/counter.vcd",
    state_mods: (|state: &mut SystemState| {
        state.add_batch_commands(vec!["scope_add tb".to_string()]);
    }),
    []
}

// NOTE: The `divider_add .` command currently fails because of a bug in the CLI
// parsing library. If we fix that, it this test should be updated. For now, it is
// enough to make sure that this one broken command doesn't bring the rest of the
// test down
snapshot_ui_with_file_and_msgs! {
    yosys_blogpost_startup_commands_work,
    "examples/picorv32.vcd",
    state_mods: (|state: &mut SystemState| {
        state.add_batch_commands(vec!["startup_commands=module_add testbench;divider_add .;divider_add top;module_add testbench.top;show_quick_start".to_string()]);
    }),
    []
}

snapshot_ui_with_file_and_msgs! {signals_are_added_at_focus, "examples/counter.vcd", [
    Message::AddScope(ScopeRef::from_strs(&["tb"]), false),
    Message::FocusItem(VisibleItemIndex(1)),
    Message::AddVariables(vec![VariableRef::from_hierarchy_string("tb.dut.counter")])
]}

snapshot_ui_with_file_and_msgs! {dividers_are_added_at_focus, "examples/counter.vcd", [
    Message::AddScope(ScopeRef::from_strs(&["tb"]), false),
    Message::FocusItem(VisibleItemIndex(1)),
    Message::AddDivider(Some(String::from("Test")), None)
]}

snapshot_ui_with_file_and_msgs! {dividers_are_appended_without_focus, "examples/counter.vcd", [
    Message::AddScope(ScopeRef::from_strs(&["tb"]), false),
    Message::AddDivider(Some(String::from("Test")), None)
]}

snapshot_ui_with_file_and_msgs! {timeline_render, "examples/counter.vcd", [
    Message::AddScope(ScopeRef::from_strs(&["tb"]), false),
    Message::AddTimeLine(None)
]}

snapshot_ui_with_file_and_msgs! {toggle_tick_lines, "examples/counter.vcd", [
    Message::AddScope(ScopeRef::from_strs(&["tb"]), false),
    Message::SetTickLines(false)
]}

snapshot_ui_with_file_and_msgs! {command_prompt, "examples/counter.vcd", [
    Message::AddScope(ScopeRef::from_strs(&["tb"]), false),
    Message::ShowCommandPrompt(String::new(), None)
]}

snapshot_ui_with_file_and_msgs! {command_prompt_with_init_text, "examples/counter.vcd", [
    Message::AddScope(ScopeRef::from_strs(&["tb"]), false),
    Message::ShowCommandPrompt("test ".to_string(), None)
]}

snapshot_ui_with_file_and_msgs! {command_prompt_next_command, "examples/counter.vcd", [
    Message::ShowCommandPrompt(String::new(), None),
    Message::CommandPromptUpdate { suggestions: vec![("test".to_string(), vec![true, true, false, false]); 10] },
    Message::SelectNextCommand,
    Message::SelectNextCommand,
    Message::SelectNextCommand,
    Message::SelectNextCommand,
    Message::SelectNextCommand,
]}

snapshot_ui_with_file_and_msgs! {command_prompt_prev_command, "examples/counter.vcd", [
    Message::ShowCommandPrompt(String::new(), None),
    Message::CommandPromptUpdate { suggestions: vec![("test".to_string(), vec![true, true, false, false]); 10] },
    Message::SelectNextCommand,
    Message::SelectNextCommand,
    Message::SelectNextCommand,
    Message::SelectNextCommand,
    Message::SelectPrevCommand
]}

// FIXME: The test is broken, but scrolling still works
// snapshot_ui_with_file_and_msgs! {command_prompt_scrolls, "examples/counter.vcd", [
//     Message::ShowCommandPrompt(true),
//     Message::CommandPromptUpdate { suggestions: vec![("test".to_string(), vec![true, true, false, false]); 50] },
//     Message::SelectNextCommand,
//     Message::SelectNextCommand,
//     Message::SelectNextCommand,
//     Message::SelectNextCommand,
//     Message::SelectNextCommand,
//     Message::SelectNextCommand,
//     Message::SelectNextCommand,
//     Message::SelectNextCommand,
//     Message::SelectNextCommand,
//     Message::SelectNextCommand,
//     Message::SelectNextCommand,
//     Message::SelectNextCommand,
//     Message::SelectNextCommand,
//     Message::SelectNextCommand,
//     Message::SelectNextCommand,
//     Message::SelectNextCommand,
//     Message::SelectNextCommand,
//     Message::SelectNextCommand,
//     Message::SelectNextCommand,
//     Message::SelectNextCommand,
//     Message::SelectNextCommand,
//     Message::SelectNextCommand,
//     Message::SelectNextCommand
// ]}

snapshot_ui_with_file_and_msgs! {command_prompt_focus, "examples/counter.vcd", [
    Message::AddScope(ScopeRef::from_strs(&["tb"]), false),
    Message::ItemHeightScalingFactorChange(MessageTarget::Explicit(VisibleItemIndex(2)), 4.0),
    Message::ShowCommandPrompt("item_focus ".to_string(), None)
]}

snapshot_ui_with_file_and_msgs! {command_prompt_focus_item_selected, "examples/counter.vcd", [
    Message::AddScope(ScopeRef::from_strs(&["tb"]), false),
    Message::ShowCommandPrompt("item_focus b".to_string(), None)
]}

snapshot_ui_with_file_and_msgs!(
    command_prompt_scroll_bounds_prev,
    "examples/counter.vcd",
    [
        Message::ShowCommandPrompt(String::new(), None),
        Message::CommandPromptUpdate {
            suggestions: vec![("test".to_string(), vec![true, true, false, false]); 5]
        },
        Message::SelectPrevCommand,
    ]
);

snapshot_ui_with_file_and_msgs!(
    command_prompt_scroll_bounds_next,
    "examples/counter.vcd",
    [
        Message::ShowCommandPrompt(String::new(), None),
        Message::CommandPromptUpdate {
            suggestions: vec![("test".to_string(), vec![true, true, false, false]); 5]
        },
        // 5 items, 6 "select next command"
        Message::SelectNextCommand,
        Message::SelectNextCommand,
        Message::SelectNextCommand,
        Message::SelectNextCommand,
        Message::SelectNextCommand,
        Message::SelectNextCommand,
    ]
);

snapshot_ui_with_file_and_msgs! {zoom_in_exceedingly, "examples/counter.vcd", [
    Message::AddScope(ScopeRef::from_strs(&["tb"]), false),
    Message::CanvasZoom {mouse_ptr: None, delta:0.000000001, viewport_idx: 0},
]}

snapshot_ui_with_file_and_msgs! {negative_cursorlocation, "examples/counter.vcd", [
    Message::AddScope(ScopeRef::from_strs(&["tb"]), false),
    Message::GoToTime(Some(BigInt::from(-50)), 0),
    Message::CursorSet(BigInt::from(-100)),
]}

snapshot_ui_with_file_and_msgs! {goto_start, "examples/counter.vcd", [
    Message::AddScope(ScopeRef::from_strs(&["tb"]), false),
    Message::CanvasZoom {mouse_ptr: None, delta:0.2, viewport_idx: 0},
    Message::GoToStart{viewport_idx: 0}
]}

snapshot_ui_with_file_and_msgs! {goto_end, "examples/counter.vcd", [
    Message::AddScope(ScopeRef::from_strs(&["tb"]), false),
    Message::CanvasZoom {mouse_ptr: None, delta:0.2, viewport_idx: 0},
    Message::GoToEnd{viewport_idx: 0}
]}

snapshot_ui_with_file_and_msgs! {zoom_to_fit, "examples/counter.vcd", [
    Message::AddScope(ScopeRef::from_strs(&["tb"]), false),
    Message::CanvasZoom {mouse_ptr: None, delta:0.2, viewport_idx: 0},
    Message::GoToEnd{viewport_idx: 0},
    Message::ZoomToFit{viewport_idx: 0}
]}

snapshot_ui_with_file_and_msgs! {zoom_to_range, "examples/counter.vcd", [
    Message::AddScope(ScopeRef::from_strs(&["tb"]), false),
    Message::ZoomToRange { start: BigInt::from(100), end: BigInt::from(250) , viewport_idx: 0}
]}

snapshot_ui_with_file_and_msgs! {height_scaling, "examples/counter.vcd", [
    Message::AddScope(ScopeRef::from_strs(&["tb"]), false),
    Message::ItemHeightScalingFactorChange(MessageTarget::Explicit(VisibleItemIndex(2)), 4.0)
]}

snapshot_ui_with_file_and_msgs! {remove_item, "examples/counter.vcd", [
    Message::AddScope(ScopeRef::from_strs(&["tb"]), false),
    Message::RemoveVisibleItems(MessageTarget::Explicit(VisibleItemIndex(1))),
]}

snapshot_ui_with_file_and_msgs! {remove_item_with_focus, "examples/counter.vcd", [
    Message::AddScope(ScopeRef::from_strs(&["tb"]), false),
    Message::FocusItem(VisibleItemIndex(1)),
    Message::RemoveVisibleItems(MessageTarget::Explicit(VisibleItemIndex(1))),
]}

snapshot_ui_with_file_and_msgs! {remove_item_before_focus, "examples/counter.vcd", [
    Message::AddScope(ScopeRef::from_strs(&["tb"]), false),
    Message::FocusItem(VisibleItemIndex(3)),
    Message::RemoveVisibleItems(MessageTarget::Explicit(VisibleItemIndex(1))),
]}

snapshot_ui_with_file_and_msgs! {remove_item_after_focus, "examples/counter.vcd", [
    Message::AddScope(ScopeRef::from_strs(&["tb"]), false),
    Message::FocusItem(VisibleItemIndex(1)),
    Message::RemoveVisibleItems(MessageTarget::Explicit(VisibleItemIndex(2))),
]}

snapshot_ui_with_file_and_msgs! {canvas_scroll, "examples/counter.vcd", [
    Message::AddScope(ScopeRef::from_strs(&["tb"]), false),
    Message::CanvasScroll { delta: Vec2 { x: 0., y: 100.}, viewport_idx: 0 }
]}

snapshot_ui_with_file_and_msgs! {move_focused_item_up, "examples/counter.vcd", [
    Message::AddScope(ScopeRef::from_strs(&["tb"]), false),
    Message::FocusItem(VisibleItemIndex(2)),
    Message::MoveFocusedItem(MoveDir::Up, 1),
]}

snapshot_ui_with_file_and_msgs! {move_focused_item_to_top, "examples/counter.vcd", [
    Message::AddScope(ScopeRef::from_strs(&["tb"]), false),
    Message::FocusItem(VisibleItemIndex(2)),
    Message::MoveFocusedItem(MoveDir::Up, 4),
]}

snapshot_ui_with_file_and_msgs! {move_focused_item_down, "examples/counter.vcd", [
    Message::AddScope(ScopeRef::from_strs(&["tb"]), false),
    Message::FocusItem(VisibleItemIndex(0)),
    Message::MoveFocusedItem(MoveDir::Down, 2),
]}

snapshot_ui_with_file_and_msgs! {move_focused_item_to_bottom, "examples/counter.vcd", [
    Message::AddScope(ScopeRef::from_strs(&["tb"]), false),
    Message::FocusItem(VisibleItemIndex(0)),
    Message::MoveFocusedItem(MoveDir::Down, 10),
]}

snapshot_ui_with_file_and_msgs! {move_focus_up, "examples/counter.vcd", [
    Message::AddScope(ScopeRef::from_strs(&["tb"]), false),
    Message::FocusItem(VisibleItemIndex(2)),
    Message::MoveFocus(MoveDir::Up, 1, false),
]}

snapshot_ui_with_file_and_msgs! {move_focus_to_top, "examples/counter.vcd", [
    Message::AddScope(ScopeRef::from_strs(&["tb"]), false),
    Message::FocusItem(VisibleItemIndex(2)),
    Message::MoveFocus(MoveDir::Up, 4, false),
]}

snapshot_ui_with_file_and_msgs! {move_focus_down, "examples/counter.vcd", [
    Message::AddScope(ScopeRef::from_strs(&["tb"]), false),
    Message::FocusItem(VisibleItemIndex(0)),
    Message::MoveFocus(MoveDir::Down, 2, false),
]}

snapshot_ui_with_file_and_msgs! {move_focus_to_bottom, "examples/counter.vcd", [
    Message::AddScope(ScopeRef::from_strs(&["tb"]), false),
    Message::FocusItem(VisibleItemIndex(0)),
    Message::MoveFocus(MoveDir::Down, 10, false),
]}

snapshot_ui_with_file_and_msgs! {selection_extend_up, "examples/counter.vcd", [
    Message::AddScope(ScopeRef::from_strs(&["tb"]), false),
    Message::FocusItem(VisibleItemIndex(2)),
    Message::MoveFocus(MoveDir::Up, 1, true),
]}

snapshot_ui_with_file_and_msgs! {selection_extend_down, "examples/counter.vcd", [
    Message::AddScope(ScopeRef::from_strs(&["tb"]), false),
    Message::FocusItem(VisibleItemIndex(2)),
    Message::MoveFocus(MoveDir::Down, 1, true),
]}

snapshot_ui_with_file_and_msgs! {selection_extend_change_color, "examples/counter.vcd", [
    Message::AddScope(ScopeRef::from_strs(&["tb"]), false),
    Message::FocusItem(VisibleItemIndex(2)),
    Message::MoveFocus(MoveDir::Up, 1, true),
    Message::ItemColorChange(MessageTarget::CurrentSelection, Some("Blue".to_string())),
]}

snapshot_ui_with_file_and_msgs! {framebuffer_no_cursor, "examples/counter.vcd", [
    Message::AddScope(ScopeRef::from_strs(&["tb"]), false),
    Message::SetFrameBufferVisibleVariable(Some(VisibleItemIndex(1)))
]}

snapshot_ui_with_file_and_msgs! {framebuffer_cursor, "examples/picorv32.vcd", [
    Message::AddScope(ScopeRef::from_strs(&["testbench"]), false),
    Message::SetFrameBufferVisibleVariable(Some(VisibleItemIndex(2))),
    Message::CursorSet(BigInt::from(4700000))
]}

snapshot_ui_with_file_and_msgs! {framebuffer_array, "examples/manytypes2.fst", [
    Message::AddScopeAsGroup(ScopeRef::from_hierarchy_string("comprehensive2_tb.array_signal"), false),
    Message::CursorSet(BigInt::from(470000000)),
    Message::SetFrameBufferArray(ScopeRef::from_hierarchy_string("comprehensive2_tb.array_signal"))
]}

snapshot_ui_with_file_and_msgs! {framebuffer_array_no_need_to_display, "examples/manytypes2.fst", [
    Message::AddVariables(vec![VariableRef::from_hierarchy_string("comprehensive2_tb.bit_signal")]),
    Message::CursorSet(BigInt::from(470000000)),
    Message::SetFrameBufferArray(ScopeRef::from_hierarchy_string("comprehensive2_tb.array_signal"))
]}

snapshot_ui_with_file_and_msgs! {framebuffer_multidimensional_array, "examples/arrays_nvc.fst", [
    Message::AddVariables(vec![VariableRef::from_hierarchy_string("arrays_testbench.arr_1d.[1]")]),
    Message::CursorSet(BigInt::from(25000000)),
    Message::SetFrameBufferArray(ScopeRef::from_hierarchy_string("arrays_testbench.arr_1d_2d_as_3d"))
]}

snapshot_ui_with_file_and_msgs! {framebuffer_rgb, "examples/smallsurfer.vcd", [
    Message::AddVariables(vec![VariableRef::from_hierarchy_string("image_memory.height")]),
    Message::CursorSet(BigInt::from(0)),
    Message::SetFrameBufferArray(ScopeRef::from_hierarchy_string("image_memory.mem")),
    Message::SetFrameBufferMode(crate::frame_buffer::FrameBufferColorMode::Rgb, 8, 8, 8),
    Message::SetFrameBufferWidth(48),
]}

snapshot_ui_with_file_and_msgs! {framebuffer_ycbcr, "examples/smallsurfer.vcd", [
    Message::AddVariables(vec![VariableRef::from_hierarchy_string("image_memory.height")]),
    Message::CursorSet(BigInt::from(0)),
    Message::SetFrameBufferArray(ScopeRef::from_hierarchy_string("image_memory.mem")),
    Message::SetFrameBufferMode(crate::frame_buffer::FrameBufferColorMode::YCbCr, 8, 8, 8),
    Message::SetFrameBufferWidth(48),
]}

snapshot_ui_with_file_and_msgs! {memory_viewer_scope_open, "examples/smallsurfer.vcd", [
    Message::AddVariables(vec![VariableRef::from_hierarchy_string("image_memory.height")]),
    Message::CursorSet(BigInt::from(0)),
    Message::OpenMemoryViewer {
        scope: ScopeRef::from_hierarchy_string("image_memory.mem"),
        name: Some("image_memory.mem".to_string()),
    },
]}
snapshot_ui!(regex_error_indication, || {
    let mut state = SystemState::new_default_config()
        .unwrap()
        .with_params(StartupParams {
            waves: Some(WaveSource::File(
                get_project_root()
                    .unwrap()
                    .join("examples")
                    .join("counter.vcd")
                    .try_into()
                    .unwrap(),
            )),
            ..Default::default()
        });
    loop {
        state.handle_async_messages();
        state.handle_batch_commands();
        if state.waves_fully_loaded() {
            break;
        }
    }

    let msgs = [
        Message::SetMenuVisible(false),
        Message::SetToolbarVisible(false),
        Message::SetOverviewVisible(false),
        Message::CloseOpenSiblingStateFileDialog {
            load_state: false,
            do_not_show_again: true,
        },
        Message::SetActiveScope(Some(ScopeType::WaveScope(ScopeRef::from_strs(&["tb"])))),
        Message::AddVariables(vec![VariableRef::from_hierarchy_string("tb.clk")]),
        Message::SetVariableNameFilterType(VariableNameFilterType::Regex),
    ];
    for message in msgs {
        state.update(message);
    }
    state.user.variable_filter.name_filter_str.push_str("a(");
    // make sure all the signals added by the proceeding messages are properly loaded
    wait_for_waves_fully_loaded(&mut state, 10);
    state
});

snapshot_ui_with_file_and_msgs! {signal_list_works, "examples/counter.vcd", [
    Message::SetSidePanelVisible(true),
    Message::SetShowVariableDirection(false),
    Message::SetActiveScope(Some(ScopeType::WaveScope(ScopeRef::from_strs(&["tb"])))),
    Message::AddVariables(vec![VariableRef::from_hierarchy_string("tb.clk")]),
]}

snapshot_ui_with_file_and_msgs! {draw_from_first_value, "examples/offset_100us.vcd", [
    Message::AddVariables(vec![VariableRef::from_hierarchy_string("testbench.clock"),
                               VariableRef::from_hierarchy_string("testbench.counter"),
                               VariableRef::from_hierarchy_string("testbench.data"),
                               VariableRef::from_hierarchy_string("testbench.state")]),
    Message::SetDefaultTimeline(false),
    Message::SetTimeOffsetEnabled(true)
]}

snapshot_ui_with_file_and_msgs! {draw_from_start_even_without_values, "examples/offset_100us.vcd", [
    Message::AddVariables(vec![VariableRef::from_hierarchy_string("testbench.clock"),
                               VariableRef::from_hierarchy_string("testbench.counter"),
                               VariableRef::from_hierarchy_string("testbench.data"),
                               VariableRef::from_hierarchy_string("testbench.state")]),
    Message::SetDefaultTimeline(false),
    Message::SetTimeOffsetEnabled(false)
]}

snapshot_ui!(fuzzy_signal_filter_works, || {
    let mut state = SystemState::new_default_config()
        .unwrap()
        .with_params(StartupParams {
            waves: Some(WaveSource::File(
                get_project_root()
                    .unwrap()
                    .join("examples")
                    .join("picorv32.vcd")
                    .try_into()
                    .unwrap(),
            )),
            ..Default::default()
        });
    loop {
        state.handle_async_messages();
        state.handle_batch_commands();
        if state.waves_fully_loaded() {
            break;
        }
    }

    let msgs = [
        Message::SetMenuVisible(false),
        Message::SetToolbarVisible(false),
        Message::SetOverviewVisible(false),
        Message::SetShowVariableDirection(false),
        Message::CloseOpenSiblingStateFileDialog {
            load_state: false,
            do_not_show_again: true,
        },
        Message::SetActiveScope(Some(ScopeType::WaveScope(ScopeRef::from_strs(&[
            "testbench",
            "top",
            "mem",
        ])))),
        Message::AddVariables(vec![VariableRef::from_hierarchy_string("testbench.clk")]),
        Message::SetVariableNameFilterType(VariableNameFilterType::Fuzzy),
    ];
    for message in msgs {
        state.update(message);
    }
    state.user.variable_filter.name_filter_str.push_str("at");
    // make sure all the signals added by the proceeding messages are properly loaded
    wait_for_waves_fully_loaded(&mut state, 10);
    state
});

snapshot_ui!(contain_signal_filter_works, || {
    let mut state = SystemState::new_default_config()
        .unwrap()
        .with_params(StartupParams {
            waves: Some(WaveSource::File(
                get_project_root()
                    .unwrap()
                    .join("examples")
                    .join("picorv32.vcd")
                    .try_into()
                    .unwrap(),
            )),
            ..Default::default()
        });
    loop {
        state.handle_async_messages();
        state.handle_batch_commands();
        if state.waves_fully_loaded() {
            break;
        }
    }

    let msgs = [
        Message::SetMenuVisible(false),
        Message::SetToolbarVisible(false),
        Message::SetOverviewVisible(false),
        Message::SetShowVariableDirection(false),
        Message::CloseOpenSiblingStateFileDialog {
            load_state: false,
            do_not_show_again: true,
        },
        Message::SetActiveScope(Some(ScopeType::WaveScope(ScopeRef::from_strs(&[
            "testbench",
            "top",
            "mem",
        ])))),
        Message::AddVariables(vec![VariableRef::from_hierarchy_string("testbench.clk")]),
        Message::SetVariableNameFilterType(VariableNameFilterType::Contain),
    ];
    for message in msgs {
        state.update(message);
    }
    state.user.variable_filter.name_filter_str.push_str("at");
    // make sure all the signals added by the proceeding messages are properly loaded
    wait_for_waves_fully_loaded(&mut state, 10);
    state
});

snapshot_ui!(regex_signal_filter_works, || {
    let mut state = SystemState::new_default_config()
        .unwrap()
        .with_params(StartupParams {
            waves: Some(WaveSource::File(
                get_project_root()
                    .unwrap()
                    .join("examples")
                    .join("picorv32.vcd")
                    .try_into()
                    .unwrap(),
            )),
            ..Default::default()
        });
    loop {
        state.handle_async_messages();
        state.handle_batch_commands();
        if state.waves_fully_loaded() {
            break;
        }
    }

    let msgs = [
        Message::SetMenuVisible(false),
        Message::SetToolbarVisible(false),
        Message::SetOverviewVisible(false),
        Message::SetShowVariableDirection(false),
        Message::CloseOpenSiblingStateFileDialog {
            load_state: false,
            do_not_show_again: true,
        },
        Message::SetActiveScope(Some(ScopeType::WaveScope(ScopeRef::from_strs(&[
            "testbench",
            "top",
            "mem",
        ])))),
        Message::AddVariables(vec![VariableRef::from_hierarchy_string("testbench.clk")]),
        Message::SetVariableNameFilterType(VariableNameFilterType::Regex),
    ];
    for message in msgs {
        state.update(message);
    }
    state.user.variable_filter.name_filter_str.push_str("a[dx]");
    // make sure all the signals added by the proceeding messages are properly loaded
    wait_for_waves_fully_loaded(&mut state, 10);
    state
});

snapshot_ui!(start_signal_filter_works, || {
    let mut state = SystemState::new_default_config()
        .unwrap()
        .with_params(StartupParams {
            waves: Some(WaveSource::File(
                get_project_root()
                    .unwrap()
                    .join("examples")
                    .join("picorv32.vcd")
                    .try_into()
                    .unwrap(),
            )),
            ..Default::default()
        });
    loop {
        state.handle_async_messages();
        state.handle_batch_commands();
        if state.waves_fully_loaded() {
            break;
        }
    }

    let msgs = [
        Message::SetMenuVisible(false),
        Message::SetToolbarVisible(false),
        Message::SetOverviewVisible(false),
        Message::SetShowVariableDirection(false),
        Message::CloseOpenSiblingStateFileDialog {
            load_state: false,
            do_not_show_again: true,
        },
        Message::SetActiveScope(Some(ScopeType::WaveScope(ScopeRef::from_strs(&[
            "testbench",
            "top",
            "mem",
        ])))),
        Message::AddVariables(vec![VariableRef::from_hierarchy_string("testbench.clk")]),
        Message::SetVariableNameFilterType(VariableNameFilterType::Start),
    ];
    for message in msgs {
        state.update(message);
    }
    state.user.variable_filter.name_filter_str.push('a');
    // make sure all the signals added by the proceeding messages are properly loaded
    wait_for_waves_fully_loaded(&mut state, 10);
    state
});

snapshot_ui!(case_sensitive_signal_filter_works, || {
    let mut state = SystemState::new_default_config()
        .unwrap()
        .with_params(StartupParams {
            waves: Some(WaveSource::File(
                get_project_root()
                    .unwrap()
                    .join("examples")
                    .join("picorv32.vcd")
                    .try_into()
                    .unwrap(),
            )),
            ..Default::default()
        });
    loop {
        state.handle_async_messages();
        state.handle_batch_commands();
        if state.waves_fully_loaded() {
            break;
        }
    }

    let msgs = [
        Message::SetMenuVisible(false),
        Message::SetToolbarVisible(false),
        Message::SetOverviewVisible(false),
        Message::SetShowVariableDirection(false),
        Message::CloseOpenSiblingStateFileDialog {
            load_state: false,
            do_not_show_again: true,
        },
        Message::SetActiveScope(Some(ScopeType::WaveScope(ScopeRef::from_strs(&[
            "testbench",
            "top",
            "mem",
        ])))),
        Message::AddVariables(vec![VariableRef::from_hierarchy_string("testbench.clk")]),
        Message::SetVariableNameFilterType(VariableNameFilterType::Start),
        Message::SetVariableNameFilterCaseInsensitive(false),
    ];
    for message in msgs {
        state.update(message);
    }
    state.user.variable_filter.name_filter_str.push('a');
    // make sure all the signals added by the proceeding messages are properly loaded
    wait_for_waves_fully_loaded(&mut state, 10);
    state
});

snapshot_ui!(signal_type_filter_works_1, || {
    let mut state = SystemState::new_default_config()
        .unwrap()
        .with_params(StartupParams {
            waves: Some(WaveSource::File(
                get_project_root()
                    .unwrap()
                    .join("examples")
                    .join("many_sv_datatypes.fst")
                    .try_into()
                    .unwrap(),
            )),
            ..Default::default()
        });
    loop {
        state.handle_async_messages();
        state.handle_batch_commands();
        if state.waves_fully_loaded() {
            break;
        }
    }

    let msgs = [
        Message::SetMenuVisible(false),
        Message::SetToolbarVisible(false),
        Message::SetOverviewVisible(false),
        Message::SetShowVariableDirection(false),
        Message::CloseOpenSiblingStateFileDialog {
            load_state: false,
            do_not_show_again: true,
        },
        Message::SetActiveScope(Some(ScopeType::WaveScope(ScopeRef::from_strs(&[
            "TOP",
            "SVDataTypeWrapper",
            "bb",
        ])))),
        Message::SetVariableIOFilter(VariableIOFilterType::Other, false),
    ];
    for message in msgs {
        state.update(message);
    }
    // make sure all the signals added by the proceeding messages are properly loaded
    wait_for_waves_fully_loaded(&mut state, 10);
    state
});

snapshot_ui!(signal_type_filter_works_2, || {
    let mut state = SystemState::new_default_config()
        .unwrap()
        .with_params(StartupParams {
            waves: Some(WaveSource::File(
                get_project_root()
                    .unwrap()
                    .join("examples")
                    .join("many_sv_datatypes.fst")
                    .try_into()
                    .unwrap(),
            )),
            ..Default::default()
        });
    loop {
        state.handle_async_messages();
        state.handle_batch_commands();
        if state.waves_fully_loaded() {
            break;
        }
    }

    let msgs = [
        Message::SetMenuVisible(false),
        Message::SetToolbarVisible(false),
        Message::SetOverviewVisible(false),
        Message::SetShowVariableDirection(false),
        Message::CloseOpenSiblingStateFileDialog {
            load_state: false,
            do_not_show_again: true,
        },
        Message::SetActiveScope(Some(ScopeType::WaveScope(ScopeRef::from_strs(&[
            "TOP",
            "SVDataTypeWrapper",
            "bb",
        ])))),
        Message::SetVariableIOFilter(VariableIOFilterType::Other, false),
        Message::SetVariableIOFilter(VariableIOFilterType::Output, false),
    ];
    for message in msgs {
        state.update(message);
    }
    // make sure all the signals added by the proceeding messages are properly loaded
    wait_for_waves_fully_loaded(&mut state, 10);
    state
});

snapshot_ui!(signal_type_group_works, || {
    let mut state = SystemState::new_default_config()
        .unwrap()
        .with_params(StartupParams {
            waves: Some(WaveSource::File(
                get_project_root()
                    .unwrap()
                    .join("examples")
                    .join("many_sv_datatypes.fst")
                    .try_into()
                    .unwrap(),
            )),
            ..Default::default()
        });
    loop {
        state.handle_async_messages();
        state.handle_batch_commands();
        if state.waves_fully_loaded() {
            break;
        }
    }

    let msgs = [
        Message::SetMenuVisible(false),
        Message::SetToolbarVisible(false),
        Message::SetOverviewVisible(false),
        Message::SetShowVariableDirection(false),
        Message::CloseOpenSiblingStateFileDialog {
            load_state: false,
            do_not_show_again: true,
        },
        Message::SetActiveScope(Some(ScopeType::WaveScope(ScopeRef::from_strs(&[
            "TOP",
            "SVDataTypeWrapper",
            "bb",
        ])))),
        Message::SetVariableGroupByDirection(true),
    ];
    for message in msgs {
        state.update(message);
    }
    // make sure all the signals added by the proceeding messages are properly loaded
    wait_for_waves_fully_loaded(&mut state, 10);
    state
});

snapshot_ui!(load_keep_all_works, || {
    let mut state = SystemState::new_default_config()
        .unwrap()
        .with_params(StartupParams {
            waves: Some(WaveSource::File(
                get_project_root()
                    .unwrap()
                    .join("examples")
                    .join("xx_1.vcd")
                    .try_into()
                    .unwrap(),
            )),
            ..Default::default()
        });
    wait_for_waves_fully_loaded(&mut state, 10);

    let msgs = [
        Message::SetMenuVisible(false),
        Message::SetToolbarVisible(false),
        Message::SetOverviewVisible(false),
        Message::SetSidePanelVisible(false),
        Message::CloseOpenSiblingStateFileDialog {
            load_state: false,
            do_not_show_again: true,
        },
        Message::AddScope(ScopeRef::from_strs(&["TOP"]), false),
        Message::AddScope(ScopeRef::from_strs(&["TOP", "Foobar"]), false),
        Message::LoadFile(
            get_project_root()
                .unwrap()
                .join("examples")
                .join("xx_2.vcd")
                .try_into()
                .unwrap(),
            LoadOptions::KeepAll,
        ),
    ];
    for message in msgs {
        state.update(message);
    }
    loop {
        state.handle_async_messages();
        state.handle_batch_commands();
        if let Some(waves) = &state.user.waves
            && waves.source
                == WaveSource::File(
                    get_project_root()
                        .unwrap()
                        .join("examples")
                        .join("xx_2.vcd")
                        .try_into()
                        .unwrap(),
                )
        {
            break;
        }
    }
    wait_for_waves_fully_loaded(&mut state, 10);
    state
});

snapshot_ui!(load_keep_signal_remove_unavailable_works, || {
    let mut state = SystemState::new_default_config()
        .unwrap()
        .with_params(StartupParams {
            waves: Some(WaveSource::File(
                get_project_root()
                    .unwrap()
                    .join("examples")
                    .join("xx_1.vcd")
                    .try_into()
                    .unwrap(),
            )),
            ..Default::default()
        });
    wait_for_waves_fully_loaded(&mut state, 10);

    let msgs = [
        Message::SetMenuVisible(false),
        Message::SetToolbarVisible(false),
        Message::SetOverviewVisible(false),
        Message::SetSidePanelVisible(false),
        Message::CloseOpenSiblingStateFileDialog {
            load_state: false,
            do_not_show_again: true,
        },
        Message::AddScope(ScopeRef::from_strs(&["TOP"]), false),
        Message::AddScope(ScopeRef::from_strs(&["TOP", "Foobar"]), false),
        Message::LoadFile(
            get_project_root()
                .unwrap()
                .join("examples")
                .join("xx_2.vcd")
                .try_into()
                .unwrap(),
            LoadOptions::KeepAvailable,
        ),
    ];
    for message in msgs {
        state.update(message);
    }
    loop {
        state.handle_async_messages();
        state.handle_batch_commands();
        if let Some(waves) = &state.user.waves
            && waves.source
                == WaveSource::File(
                    get_project_root()
                        .unwrap()
                        .join("examples")
                        .join("xx_2.vcd")
                        .try_into()
                        .unwrap(),
                )
        {
            break;
        }
    }
    wait_for_waves_fully_loaded(&mut state, 10);
    state
});

snapshot_ui_with_file_and_msgs! {alignment_right_works, "examples/counter.vcd", [
Message::SetOverviewVisible(true),
Message::AddScope(ScopeRef::from_strs(&["tb"]), false),
Message::SetNameAlignRight(true)
]}

snapshot_ui_with_file_and_msgs! {add_viewport_works, "examples/counter.vcd", [
    Message::AddViewport,
    Message::AddViewport,
    Message::SetActiveScope(Some(ScopeType::WaveScope(ScopeRef::from_strs(&["tb"])))),
    Message::AddVariables(vec![VariableRef::from_hierarchy_string("tb.clk")]),
    Message::AddTimeLine(None),
]}

snapshot_ui_with_file_and_msgs! {remove_viewport_works, "examples/counter.vcd", [
    Message::AddViewport,
    Message::AddViewport,
    Message::SetActiveScope(Some(ScopeType::WaveScope(ScopeRef::from_strs(&["tb"])))),
    Message::AddVariables(vec![VariableRef::from_hierarchy_string("tb.clk")]),
    Message::AddTimeLine(None), Message::RemoveViewport
]}

snapshot_ui_with_file_and_msgs! {hierarchy_tree, "examples/counter.vcd", [
    Message::SetSidePanelVisible(true),
    Message::SetHierarchyStyle(HierarchyStyle::Tree),
]}

snapshot_ui_with_file_and_msgs! {hierarchy_variables, "examples/counter.vcd", [
    Message::SetSidePanelVisible(true),
    Message::SetHierarchyStyle(HierarchyStyle::Variables),
]}

snapshot_ui_with_file_and_msgs! {transaction_hierarchy_separate, "examples/my_db.ftr", [
    Message::SetActiveScope(Some(ScopeType::StreamScope(StreamScopeRef::Root))),
    Message::SetSidePanelVisible(true),
    Message::SetHierarchyStyle(HierarchyStyle::Separate),
]}

snapshot_ui_with_file_and_msgs! {transaction_hierarchy_tree, "examples/my_db.ftr", [
    Message::SetSidePanelVisible(true),
    Message::SetHierarchyStyle(HierarchyStyle::Tree),
]}

snapshot_ui_with_file_and_msgs! {transaction_hierarchy_variables, "examples/my_db.ftr", [
    Message::SetSidePanelVisible(true),
    Message::SetHierarchyStyle(HierarchyStyle::Variables),
]}

// makes sure that variables that are not part of a scope are properly displayed in the hierarchy tree view
snapshot_ui_with_file_and_msgs! {hierarchy_tree_with_root_vars, "examples/atxmega256a3u-bmda-jtag_short.vcd", [
    Message::SetSidePanelVisible(true),
    Message::SetShowVariableDirection(false),
    Message::SetHierarchyStyle(HierarchyStyle::Tree),
    Message::AddVariables(vec![
        VariableRef::from_strs(&["tck"]),
        VariableRef::from_strs(&["tms"]),
        VariableRef::from_strs(&["tdi"]),
        VariableRef::from_strs(&["tdo"]),
        VariableRef::from_strs(&["srst"])])
]}

// makes sure that variables that are not part of a scope are properly displayed in the separate hierarchy view
snapshot_ui_with_file_and_msgs! {hierarchy_separate_with_root_vars, "examples/atxmega256a3u-bmda-jtag_short.vcd", [
    Message::SetSidePanelVisible(true),
    Message::SetShowVariableDirection(false),
    Message::AddVariables(vec![
        VariableRef::from_strs(&["tck"]),
        VariableRef::from_strs(&["tms"]),
        VariableRef::from_strs(&["tdi"]),
        VariableRef::from_strs(&["tdo"]),
        VariableRef::from_strs(&["srst"])])
]}

snapshot_ui_with_file_and_msgs! {hierarchy_separate, "examples/counter.vcd", [
    Message::SetSidePanelVisible(true),
    Message::SetHierarchyStyle(HierarchyStyle::Separate),
]}

snapshot_ui_with_file_and_msgs! {fst_scope_and_variable_icons, "examples/fst_types.fst", [
    Message::SetSidePanelVisible(true),
    Message::SetShowHierarchyIcons(true),
    Message::SetHierarchyStyle(HierarchyStyle::Separate),
    Message::ExpandScope(ScopeExpandType::ExpandSpecific(ScopeRef::from_strs(&["rtl"]))),
    Message::SetActiveScope(Some(ScopeType::WaveScope(ScopeRef::from_strs(&["top"])))),
    Message::AddVariables(vec![
        VariableRef::from_hierarchy_string("top.clk"),
        VariableRef::from_hierarchy_string("top.data_reg"),
        VariableRef::from_hierarchy_string("top.trigger_event"),
    ]),
    Message::ExpandScope(ScopeExpandType::ExpandSpecific(ScopeRef::from_strs(&["top"]))),
]}

snapshot_ui_with_file_and_msgs! {vcd_scope_and_variable_icons, "examples/vcd_extensions.vcd", [
    Message::SelectTheme(Some("light+".to_string())),
    Message::SetSidePanelVisible(true),
    Message::SetShowHierarchyIcons(true),
    Message::SetHierarchyStyle(HierarchyStyle::Separate),
    Message::ExpandScope(ScopeExpandType::ExpandSpecific(ScopeRef::from_strs(&["main"]))),
    Message::SetActiveScope(Some(ScopeType::WaveScope(ScopeRef::from_strs(&["main"])))),
    Message::AddVariables(vec![
        VariableRef::from_hierarchy_string("main.EVENT_IN"),
        VariableRef::from_hierarchy_string("main.INT32_OUT"),
        VariableRef::from_hierarchy_string("main.REAL_BUF"),
        VariableRef::from_hierarchy_string("main.WIRE_var"),
    ]),
]}

snapshot_ui_with_file_and_msgs! {aliasing_works_on_random_3_16, "examples/random_3_16_true.vcd", [
    Message::AddVariables(vec![VariableRef::from_hierarchy_string("TOP.LEB128Compressor_3_16.adaptedCounterFlagBits")]),
]}

snapshot_ui_with_file_and_msgs! {next_transition, "examples/counter.vcd", [
    Message::AddScope(ScopeRef::from_strs(&["tb"]), false),
    Message::CursorSet(BigInt::from(500)),
    Message::FocusItem(VisibleItemIndex(0)),
    Message::MoveCursorToTransition { next: true, variable: None, skip_zero: false }
]}

snapshot_ui_with_file_and_msgs! {next_transition_numbered, "examples/counter.vcd", [
    Message::AddScope(ScopeRef::from_strs(&["tb"]), false),
    Message::CursorSet(BigInt::from(500)),
    Message::MoveCursorToTransition { next: true, variable: Some(VisibleItemIndex(0)), skip_zero: false }
]}

snapshot_ui_with_file_and_msgs! {next_transition_do_not_get_stuck, "examples/counter.vcd", [
    Message::AddScope(ScopeRef::from_strs(&["tb"]), false),
    Message::CursorSet(BigInt::from(500)),
    Message::FocusItem(VisibleItemIndex(0)),
    Message::MoveCursorToTransition { next: true, variable: None, skip_zero: false },
    Message::MoveCursorToTransition { next: true, variable: None, skip_zero: false }
]}

snapshot_ui_with_file_and_msgs! {previous_transition, "examples/counter.vcd", [
    Message::AddScope(ScopeRef::from_strs(&["tb"]), false),
    Message::CursorSet(BigInt::from(500)),
    Message::FocusItem(VisibleItemIndex(0)),
    Message::MoveCursorToTransition { next: false, variable: None, skip_zero: false}
]}

snapshot_ui_with_file_and_msgs! {previous_transition_numbered, "examples/counter.vcd", [
    Message::AddScope(ScopeRef::from_strs(&["tb"]), false),
    Message::CursorSet(BigInt::from(500)),
    Message::MoveCursorToTransition { next: false, variable: Some(VisibleItemIndex(0)), skip_zero: false }
]}

snapshot_ui_with_file_and_msgs! {previous_transition_do_not_get_stuck, "examples/counter.vcd", [
    Message::AddScope(ScopeRef::from_strs(&["tb"]), false),
    Message::CursorSet(BigInt::from(500)),
    Message::FocusItem(VisibleItemIndex(0)),
    Message::MoveCursorToTransition { next: false, variable: None, skip_zero: false },
    Message::MoveCursorToTransition { next: false, variable: None, skip_zero: false }
]}

snapshot_ui_with_file_and_msgs! {next_transition_no_cursor, "examples/counter.vcd", [
    Message::AddScope(ScopeRef::from_strs(&["tb"]), false),
    Message::FocusItem(VisibleItemIndex(0)),
    Message::MoveCursorToTransition { next: true, variable: None, skip_zero: false },
]}

snapshot_ui_with_file_and_msgs! {previous_transition_no_cursor, "examples/counter.vcd", [
    Message::AddScope(ScopeRef::from_strs(&["tb"]), false),
    Message::FocusItem(VisibleItemIndex(0)),
    Message::MoveCursorToTransition { next: false, variable: None, skip_zero: false },
]}

snapshot_ui_with_file_and_msgs! {next_transition_skip_zero, "examples/counter.vcd", [
    Message::AddScope(ScopeRef::from_strs(&["tb"]), false),
    Message::FocusItem(VisibleItemIndex(1)),
    Message::MoveCursorToTransition { next: true, variable: None, skip_zero: true },
    Message::MoveCursorToTransition { next: true, variable: None, skip_zero: true }
]}

snapshot_ui_with_file_and_msgs! {previous_transition_skip_zero, "examples/counter.vcd", [
    Message::AddScope(ScopeRef::from_strs(&["tb"]), false),
    Message::FocusItem(VisibleItemIndex(1)),
    Message::MoveCursorToTransition { next: false, variable: None, skip_zero: true },
    Message::MoveCursorToTransition { next: false, variable: None, skip_zero: true }
]}

snapshot_ui_with_file_and_msgs! {toggle_variable_indices, "examples/counter.vcd", [
    Message::AddVariables(vec![VariableRef::from_hierarchy_string("tb.dut.counter")]),
    Message::SetShowIndices(false),
]}

#[test]
fn renamed_variable_keeps_indices_when_toggled() {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .worker_threads(1)
        .enable_all()
        .build()
        .unwrap();
    let _enter = runtime.enter();
    std::thread::spawn(move || {
        runtime.block_on(async {
            loop {
                tokio::time::sleep(tokio::time::Duration::from_secs(3600)).await;
            }
        });
    });

    let mut state = SystemState::new_default_config()
        .unwrap()
        .with_params(StartupParams {
            waves: Some(WaveSource::File(
                get_project_root()
                    .unwrap()
                    .join("examples")
                    .join("counter.vcd")
                    .try_into()
                    .unwrap(),
            )),
            ..Default::default()
        });

    wait_for_waves_fully_loaded(&mut state, 10);
    state.update(Message::AddVariables(vec![
        VariableRef::from_hierarchy_string("tb.dut.counter"),
    ]));
    wait_for_waves_fully_loaded(&mut state, 10);

    state.update(Message::SetShowIndices(true));
    state.update(Message::ItemNameChange(
        Some(VisibleItemIndex(0)),
        Some("count".to_owned()),
    ));
    assert_eq!(displayed_variable_name(&state), "count [3:0]");

    state.update(Message::SetShowIndices(false));
    assert_eq!(displayed_variable_name(&state), "count");

    state.update(Message::ItemNameChange(
        Some(VisibleItemIndex(0)),
        Some("count".to_owned()),
    ));
    state.update(Message::SetShowIndices(true));
    assert_eq!(displayed_variable_name(&state), "count [3:0]");

    state.update(Message::ItemNameChange(
        Some(VisibleItemIndex(0)),
        Some("count [3:0]".to_owned()),
    ));
    assert_eq!(displayed_variable_name(&state), "count [3:0]");
}

fn displayed_variable_name(state: &SystemState) -> String {
    state
        .user
        .waves
        .as_ref()
        .and_then(|waves| {
            waves
                .displayed_items
                .values()
                .find(|item| matches!(item, DisplayedItem::Variable(_)))
        })
        .map(DisplayedItem::name)
        .expect("Expected the counter variable to be displayed")
}

snapshot_ui_with_file_and_msgs! {toggle_high_value_fill, "examples/counter.vcd", [
    Message::AddScope(ScopeRef::from_strs(&["tb", "dut"]), false),
    Message::SetFillHighValues(false),
]}

snapshot_ui_with_file_and_msgs! {dinotrace_works, "examples/counter.vcd", [
    Message::AddScope(ScopeRef::from_strs(&["tb", "dut"]), false),
    Message::SetTraceStyle(TraceStyle::Dinotrace),
    Message::ZoomToRange { start: BigInt::from(375), end: BigInt::from(435), viewport_idx: 0 }
]}

snapshot_ui_with_file_and_msgs! {zero_trace_works, "examples/counter.vcd", [
    Message::AddScope(ScopeRef::from_strs(&["tb", "dut"]), false),
    Message::SetTraceStyle(TraceStyle::Zero),
    Message::ZoomToRange { start: BigInt::from(375), end: BigInt::from(435), viewport_idx: 0 }
]}

snapshot_ui_with_file_and_msgs! {draw_events, "examples/events.vcd", [
    Message::AddScope(ScopeRef::from_strs(&["logic"]), false),
]}

snapshot_ui_with_file_and_msgs! {direction_works, "examples/tb_recv.ghw", [
    Message::SetSidePanelVisible(true),
    Message::SetActiveScope(Some(ScopeType::WaveScope(ScopeRef::from_strs(&["tb_recv", "dut"])))),
    Message::AddVariables(vec![VariableRef::from_hierarchy_string("tb_recv.dut.en")]),
]}

snapshot_ui!(signals_can_be_added_after_file_switch, || {
    let project_root: camino::Utf8PathBuf = get_project_root().unwrap().try_into().unwrap();
    let mut state = SystemState::new_default_config()
        .unwrap()
        .with_params(StartupParams {
            waves: Some(WaveSource::File(
                project_root.join("examples").join("counter.vcd"),
            )),
            ..Default::default()
        });

    wait_for_waves_fully_loaded(&mut state, 10);
    state.update(Message::CloseOpenSiblingStateFileDialog {
        load_state: false,
        do_not_show_again: true,
    });
    state.update(Message::SetToolbarVisible(false));
    state.update(Message::SetMenuVisible(false));
    state.update(Message::SetSidePanelVisible(false));
    state.update(Message::AddVariables(vec![
        VariableRef::from_hierarchy_string("tb.dut.counter"),
    ]));
    state.update(Message::LoadFile(
        project_root.join("examples").join("counter2.vcd"),
        LoadOptions::KeepAvailable,
    ));

    loop {
        state.handle_async_messages();
        state.handle_batch_commands();
        if state.user.waves.as_ref().is_some_and(|w| {
            w.source
                .as_file()
                .unwrap()
                .ends_with("examples/counter2.vcd")
        }) {
            break;
        }
    }

    state.update(Message::AddVariables(vec![
        VariableRef::from_hierarchy_string("tb.clk"),
    ]));
    state.update(Message::AddVariables(vec![
        VariableRef::from_hierarchy_string("tb.reset"),
    ]));

    wait_for_waves_fully_loaded(&mut state, 10);

    state
});

/// wait for GUI to converge
#[inline]
pub fn wait_for_waves_fully_loaded(state: &mut SystemState, timeout_s: u64) {
    let load_start = std::time::Instant::now();
    while !(state.waves_fully_loaded() && state.batch_commands_completed()) {
        state.handle_async_messages();
        state.handle_batch_commands();
        if load_start.elapsed().as_secs() > timeout_s {
            panic!("Timeout after {timeout_s}s!");
        }
    }
}

snapshot_ui_with_theme!(theme_dark_high_contrast, "dark-high-contrast");
snapshot_ui_with_theme!(theme_dark_plus, "dark+");
snapshot_ui_with_theme!(theme_default, "default");
snapshot_ui_with_theme!(theme_ibm, "IBM");
snapshot_ui_with_theme!(theme_light_high_contrast, "light-high-contrast");
snapshot_ui_with_theme!(theme_light_plus, "light+");
snapshot_ui_with_theme!(theme_petroff_dark, "Petroff Dark");
snapshot_ui_with_theme!(theme_petroff_light, "Petroff Light");
snapshot_ui_with_theme!(theme_solarized, "Solarized");
snapshot_ui_with_theme!(theme_rose_pine, "Rosé Pine");
snapshot_ui_with_theme!(theme_rose_pine_dawn, "Rosé Pine Dawn");
snapshot_ui_with_theme!(theme_rose_pine_moon, "Rosé Pine Moon");

snapshot_ui_with_file_and_msgs! {undo_redo_works, "examples/counter.vcd", [
    Message::AddVariables(vec![]),
    Message::AddVariables(vec![
        VariableRef::from_hierarchy_string("tb.dut.counter"),
        VariableRef::from_hierarchy_string("tb.dut.clk")]),
    Message::Undo(1),
    Message::Redo(1),
    Message::Undo(1),
    Message::AddVariables(vec![VariableRef::from_hierarchy_string("tb.dut.reset")]),
    Message::AddVariables(vec![VariableRef::from_hierarchy_string("tb.dut.reset")]),
    Message::AddVariables(vec![VariableRef::from_hierarchy_string("tb.dut.reset")]),
    Message::Undo(2),
    Message::AddVariables(vec![VariableRef::from_hierarchy_string("tb.dut.reset")]),
    // the redo stack is cleared when something is added to the view
    Message::Redo(1)
]}

snapshot_ui!(rising_clock_markers, || {
    let mut state = SystemState::new_default_config()
        .unwrap()
        .with_params(StartupParams {
            waves: Some(WaveSource::File(
                get_project_root()
                    .unwrap()
                    .join("examples/counter.vcd")
                    .try_into()
                    .unwrap(),
            )),
            ..Default::default()
        });
    loop {
        state.handle_async_messages();
        state.handle_batch_commands();
        if state.waves_fully_loaded() {
            break;
        }
    }
    state.user.config.theme.clock_rising_marker = true;
    state.update(Message::SetMenuVisible(false));
    state.update(Message::SetSidePanelVisible(false));
    state.update(Message::SetToolbarVisible(false));
    state.update(Message::SetOverviewVisible(false));
    state.update(Message::AddVariables(vec![
        VariableRef::from_hierarchy_string("tb.clk"),
    ]));
    state.update(Message::VariableFormatChange(
        MessageTarget::Explicit(DisplayedFieldRef {
            item: DisplayedItemRef(1),
            field: vec![],
        }),
        String::from("Clock"),
    ));
    state.update(Message::CanvasZoom {
        mouse_ptr: None,
        delta: 0.5,
        viewport_idx: 0,
    });
    wait_for_waves_fully_loaded(&mut state, 10);
    state
});

fn handle_messages_until(
    state: &mut SystemState,
    matcher: impl Fn(&Message) -> bool,
    timeout_s: u64,
) {
    let load_start = std::time::Instant::now();
    loop {
        if load_start.elapsed().as_secs() > timeout_s {
            panic!("Timeout waiting for message after {timeout_s}s!");
        }
        let msg = match state.channels.msg_receiver.try_recv() {
            Ok(msg) => msg,
            Err(std::sync::mpsc::TryRecvError::Empty) => {
                std::thread::sleep(std::time::Duration::from_millis(10));
                continue;
            }
            Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                panic!("message sender disconnected")
            }
        };

        let end = matcher(&msg);

        state.update(msg);

        if end {
            return;
        }
    }
}

snapshot_ui!(save_and_start_with_state, || {
    // FIXME refactor startup code so that we can test the actual code,
    // not with a separate load command like here
    let save_file = Utf8PathBuf::from_path_buf(
        env::temp_dir().join(format!("save_and_start_with_state.{STATE_FILE_EXTENSION}")),
    )
    .unwrap();
    let mut state = SystemState::new_default_config()
        .unwrap()
        .with_params(StartupParams {
            waves: Some(WaveSource::File(
                get_project_root()
                    .unwrap()
                    .join("examples")
                    .join("with_8_bit.vcd")
                    .try_into()
                    .unwrap(),
            )),
            ..Default::default()
        });
    wait_for_waves_fully_loaded(&mut state, 10);

    state.update(Message::AddVariables(
        [
            VariableRef::from_hierarchy_string("logic.data"),
            VariableRef::from_hierarchy_string("logic.data_valid"),
            VariableRef::from_hierarchy_string("logic.not_always"),
        ]
        .into(),
    ));
    state.update(Message::VariableFormatChange(
        MessageTarget::Explicit(DisplayedFieldRef {
            item: DisplayedItemRef(1),
            field: vec![],
        }),
        String::from("Binary"),
    ));
    state.update(Message::ZoomToFit { viewport_idx: 0 });

    state.handle_async_messages();

    state.update(Message::SaveStateFile(Some(save_file.clone())));

    handle_messages_until(
        &mut state,
        |msg| matches!(&msg, Message::AsyncDone(AsyncJob::SaveState)),
        10,
    );

    state.update(Message::VariableFormatChange(
        MessageTarget::Explicit(DisplayedFieldRef {
            item: DisplayedItemRef(2),
            field: vec![],
        }),
        String::from("RV32"),
    ));

    state.handle_async_messages();

    state.update(Message::SaveStateFile(state.user.state_file.clone()));

    handle_messages_until(
        &mut state,
        |msg| matches!(&msg, Message::AsyncDone(AsyncJob::SaveState)),
        1,
    );

    let mut state = SystemState::new_default_config().unwrap();

    // set shared state from file
    state.user = std::fs::read_to_string(&save_file)
        .map(|content| ron::from_str::<UserState>(&content).unwrap())
        .unwrap();

    // overwrite with startup params
    let mut state = state.with_params(StartupParams {
        waves: Some(WaveSource::File(
            get_project_root()
                .unwrap()
                .join("examples")
                .join("with_8_bit.vcd")
                .try_into()
                .unwrap(),
        )),
        ..Default::default()
    });

    // overwrite with default config
    state.user.config = SurferConfig::new(true).unwrap();

    wait_for_waves_fully_loaded(&mut state, 10);

    std::fs::remove_file(save_file).unwrap();

    state
});

snapshot_ui!(switch, || {
    // check that variables are kept, not available ones as well
    let mut state = SystemState::new_default_config()
        .unwrap()
        .with_params(StartupParams {
            waves: Some(WaveSource::File(
                get_project_root()
                    .unwrap()
                    .join("examples")
                    .join("with_8_bit.vcd")
                    .try_into()
                    .unwrap(),
            )),
            ..Default::default()
        });

    wait_for_waves_fully_loaded(&mut state, 10);

    state.update(Message::AddVariables(
        [
            VariableRef::from_hierarchy_string("logic.data"),
            VariableRef::from_hierarchy_string("logic.data_valid"),
            VariableRef::from_hierarchy_string("logic.not_always"),
        ]
        .into(),
    ));

    handle_messages_until(
        &mut state,
        |msg| matches!(&msg, Message::SignalsLoaded(..)),
        10,
    );

    state.update(Message::VariableFormatChange(
        MessageTarget::Explicit(DisplayedFieldRef {
            item: DisplayedItemRef(1),
            field: vec![],
        }),
        String::from("Binary"),
    ));
    state.update(Message::VariableFormatChange(
        MessageTarget::Explicit(DisplayedFieldRef {
            item: DisplayedItemRef(3),
            field: vec![],
        }),
        String::from("Hexadecimal"),
    ));
    state.update(Message::ZoomToFit { viewport_idx: 0 });
    state.update(Message::LoadFile(
        get_project_root()
            .unwrap()
            .join("examples")
            .join("with_1_bit.vcd")
            .try_into()
            .unwrap(),
        LoadOptions::KeepAll,
    ));

    handle_messages_until(
        &mut state,
        |msg| matches!(&msg, Message::WaveBodyLoaded(..)),
        10,
    );
    handle_messages_until(
        &mut state,
        |msg| matches!(&msg, Message::SignalsLoaded(..)),
        10,
    );

    state
});

snapshot_ui!(switch_and_switch_back, || {
    // verify that decoder settings are remembered even if not recommended / not available
    let mut state = SystemState::new_default_config()
        .unwrap()
        .with_params(StartupParams {
            waves: Some(WaveSource::File(
                get_project_root()
                    .unwrap()
                    .join("examples")
                    .join("with_8_bit.vcd")
                    .try_into()
                    .unwrap(),
            )),
            ..Default::default()
        });

    wait_for_waves_fully_loaded(&mut state, 10);

    state.update(Message::AddVariables(
        [
            VariableRef::from_hierarchy_string("logic.data"),
            VariableRef::from_hierarchy_string("logic.not_always"),
        ]
        .into(),
    ));
    state.update(Message::VariableFormatChange(
        MessageTarget::Explicit(DisplayedFieldRef {
            item: DisplayedItemRef(1),
            field: vec![],
        }),
        String::from("RV32"),
    ));
    state.update(Message::VariableFormatChange(
        MessageTarget::Explicit(DisplayedFieldRef {
            item: DisplayedItemRef(2),
            field: vec![],
        }),
        String::from("Hexadecimal"),
    ));
    state.update(Message::ZoomToFit { viewport_idx: 0 });

    handle_messages_until(
        &mut state,
        |msg| matches!(&msg, Message::SignalsLoaded(..)),
        10,
    );

    state.update(Message::LoadFile(
        get_project_root()
            .unwrap()
            .join("examples")
            .join("with_1_bit.vcd")
            .try_into()
            .unwrap(),
        LoadOptions::KeepAll,
    ));

    handle_messages_until(
        &mut state,
        |msg| matches!(&msg, Message::SignalsLoaded(..)),
        10,
    );

    state.update(Message::LoadFile(
        get_project_root()
            .unwrap()
            .join("examples")
            .join("with_8_bit.vcd")
            .try_into()
            .unwrap(),
        LoadOptions::KeepAll,
    ));
    handle_messages_until(
        &mut state,
        |msg| matches!(&msg, Message::SignalsLoaded(..)),
        10,
    );

    state
});

snapshot_ui!(save_and_load, || {
    let save_file = Utf8PathBuf::from_path_buf(
        env::temp_dir().join(format!("save_and_load.{STATE_FILE_EXTENSION}")),
    )
    .unwrap();
    let mut state = SystemState::new_default_config()
        .unwrap()
        .with_params(StartupParams {
            waves: Some(WaveSource::File(
                get_project_root()
                    .unwrap()
                    .join("examples")
                    .join("with_8_bit.vcd")
                    .try_into()
                    .unwrap(),
            )),
            ..Default::default()
        });

    wait_for_waves_fully_loaded(&mut state, 10);

    state.update(Message::AddVariables(
        [
            VariableRef::from_hierarchy_string("logic.data"),
            VariableRef::from_hierarchy_string("logic.data_valid"),
            VariableRef::from_hierarchy_string("logic.not_always"),
        ]
        .into(),
    ));
    state.update(Message::VariableFormatChange(
        MessageTarget::Explicit(DisplayedFieldRef {
            item: DisplayedItemRef(1),
            field: vec![],
        }),
        String::from("Binary"),
    ));

    state.update(Message::ZoomToFit { viewport_idx: 0 });

    handle_messages_until(
        &mut state,
        |msg| matches!(&msg, Message::SignalsLoaded(..)),
        10,
    );

    state.update(Message::SaveStateFile(Some(save_file.clone())));

    let mut state = SystemState::new_default_config()
        .unwrap()
        .with_params(StartupParams {
            waves: Some(WaveSource::File(
                get_project_root()
                    .unwrap()
                    .join("examples")
                    .join("with_8_bit.vcd")
                    .try_into()
                    .unwrap(),
            )),
            ..Default::default()
        });
    wait_for_waves_fully_loaded(&mut state, 10);

    state.update(Message::LoadStateFile(Some(save_file.clone())));

    handle_messages_until(
        &mut state,
        |msg| matches!(&msg, Message::SignalsLoaded(..)),
        10,
    );

    std::fs::remove_file(save_file).unwrap();

    state
});

snapshot_ui!(export_to_fst_and_reload, || {
    let export_file =
        Utf8PathBuf::from_path_buf(env::temp_dir().join("export_to_fst_and_reload.fst")).unwrap();

    let mut state = SystemState::new_default_config()
        .unwrap()
        .with_params(StartupParams {
            waves: Some(WaveSource::File(
                get_project_root()
                    .unwrap()
                    .join("examples")
                    .join("picorv32.vcd")
                    .try_into()
                    .unwrap(),
            )),
            ..Default::default()
        });

    wait_for_waves_fully_loaded(&mut state, 10);

    // Sparsely select variables from five different branches/depths of the hierarchy to
    // check that only the displayed variables (and only the hierarchy needed to reach
    // them) end up in the exported file.
    state.update(Message::AddVariables(
        [
            VariableRef::from_hierarchy_string("testbench.clk"),
            VariableRef::from_hierarchy_string("testbench.trace_data"),
            VariableRef::from_hierarchy_string("testbench.top.clk"),
            VariableRef::from_hierarchy_string("testbench.top.uut.pcpi_insn"),
            VariableRef::from_hierarchy_string("testbench.top.uut.picorv32_core.mem_do_rinst"),
        ]
        .into(),
    ));

    handle_messages_until(
        &mut state,
        |msg| matches!(&msg, Message::SignalsLoaded(..)),
        10,
    );

    state.update(Message::ExportSignalsToFst(Some(export_file.clone())));

    handle_messages_until(
        &mut state,
        |msg| matches!(&msg, Message::AsyncDone(AsyncJob::ExportFst)),
        10,
    );

    // Load the freshly exported FST file into a new state and show everything in it.
    let mut state = SystemState::new_default_config()
        .unwrap()
        .with_params(StartupParams {
            waves: Some(WaveSource::File(export_file.clone())),
            ..Default::default()
        });

    wait_for_waves_fully_loaded(&mut state, 10);

    state.update(Message::SetMenuVisible(false));
    state.update(Message::SetSidePanelVisible(false));
    state.update(Message::SetToolbarVisible(false));
    state.update(Message::SetOverviewVisible(false));
    state.update(Message::CloseOpenSiblingStateFileDialog {
        load_state: false,
        do_not_show_again: true,
    });
    state.update(Message::AddScope(ScopeRef::from_strs(&["testbench"]), true));

    wait_for_waves_fully_loaded(&mut state, 10);

    std::fs::remove_file(export_file).unwrap();

    state
});

#[cfg(feature = "python")]
snapshot_ui_with_file_and_msgs!(
    python_example_translator,
    "examples/with_8_bit.vcd",
    [
        Message::AddScope(ScopeRef::from_strs(&["logic"]), false),
        Message::LoadPythonTranslator(
            get_project_root()
                .unwrap()
                .join("examples")
                .join("hexadecimal.py")
                .try_into()
                .unwrap()
        ),
        Message::VariableFormatChange(
            MessageTarget::Explicit(DisplayedFieldRef {
                item: DisplayedItemRef(1),
                field: vec![],
            }),
            String::from("Hexadecimal (Python)"),
        ),
    ]
);

snapshot_ui_with_file_and_msgs! {simple_ftr_loads, "examples/my_db.ftr", [
    Message::AddStreamOrGenerator(TransactionStreamRef::new_stream(StreamId(1), "pipelined_stream".to_string())),
    Message::AddStreamOrGenerator(TransactionStreamRef::new_stream(StreamId(2), "addr_stream".to_string())),
    Message::AddStreamOrGenerator(TransactionStreamRef::new_stream(StreamId(3), "data_stream".to_string())),
    Message::AddDivider(Some("Divider".to_string()), None),
    Message::AddStreamOrGenerator(TransactionStreamRef::new_gen(StreamId(1), GeneratorId(4), "pipelined_stream.read".to_string())),
    Message::AddStreamOrGenerator(TransactionStreamRef::new_gen(StreamId(1), GeneratorId(5), "pipelined_stream.write".to_string())),
    Message::AddStreamOrGenerator(TransactionStreamRef::new_gen(StreamId(2), GeneratorId(6), "addr_stream.addr".to_string())),
    Message::AddStreamOrGenerator(TransactionStreamRef::new_gen(StreamId(3), GeneratorId(7), "data_stream.rdata".to_string())),
    Message::AddStreamOrGenerator(TransactionStreamRef::new_gen(StreamId(3), GeneratorId(8), "data_stream.wdata".to_string())),

]}

snapshot_ui_with_file_and_msgs! {add_stream_from_name, "examples/my_db.ftr", [
    Message::AddStreamOrGeneratorFromName(None, "read".to_string()),
    Message::AddDivider(Some("Add all for root".to_string()), None),
    Message::AddAllFromStreamScope("tr".to_string()),
    Message::AddDivider(Some("Add all for pipelined_stream".to_string()), None),
    Message::AddAllFromStreamScope("tr.pipelined_stream".to_string()),
    Message::MoveTransaction { next: true },
]}

snapshot_ui_with_file_and_msgs! {focus_transaction, "examples/my_db.ftr", [
    Message::AddStreamOrGenerator(TransactionStreamRef::new_stream(StreamId(1), "pipelined_stream".to_string())),
    Message::AddStreamOrGenerator(TransactionStreamRef::new_gen(StreamId(1), GeneratorId(4), "pipelined_stream.read".to_string())),
    Message::AddStreamOrGenerator(TransactionStreamRef::new_gen(StreamId(1), GeneratorId(5), "pipelined_stream.write".to_string())),
    Message::AddStreamOrGenerator(TransactionStreamRef::new_gen(StreamId(2), GeneratorId(6), "addr_stream.addr".to_string())),
    Message::FocusTransaction(
        Some(TransactionRef { id: TransactionId(4) }),
        None,
    ),
]}

snapshot_ui_with_file_and_msgs! {tx_stream_multiple_viewport_works, "examples/my_db.ftr", [
    Message::AddStreamOrGenerator(TransactionStreamRef::new_stream(StreamId(1), "pipelined_stream".to_string())),
    Message::AddStreamOrGenerator(TransactionStreamRef::new_stream(StreamId(2), "addr_stream".to_string())),
    Message::AddStreamOrGenerator(TransactionStreamRef::new_stream(StreamId(3), "data_stream".to_string())),
    Message::AddViewport,
    Message::CanvasScroll {delta: Vec2::new(-300., 0.),viewport_idx: 1},
    Message::FocusTransaction(Some(TransactionRef { id: TransactionId(34) }), None),
]}

snapshot_ui_with_file_and_msgs! {parameter_in_scopes, "examples/picorv32.vcd", [
    Message::SetSidePanelVisible(true),
    Message::ExpandParameterSection,
    Message::SetActiveScope(Some(ScopeType::WaveScope(ScopeRef::from_strs(&[
        "testbench",
        "top",
    ])))),
    Message::AddVariables(
        [
            VariableRef::from_hierarchy_string("testbench.top.clk"),
        ]
        .into(),
    )
]}

snapshot_ui_with_file_and_msgs! {parameter_in_variables, "examples/picorv32.vcd", [
    Message::SetSidePanelVisible(true),
    Message::SetParameterDisplayLocation(ParameterDisplayLocation::Variables),
    Message::SetActiveScope(Some(ScopeType::WaveScope(ScopeRef::from_strs(&[
        "testbench",
        "top",
    ])))),
    Message::AddVariables(
        [
            VariableRef::from_hierarchy_string("testbench.top.clk"),
        ]
        .into(),
    )
]}

snapshot_ui_with_file_and_msgs! {parameter_in_variables_expanded, "examples/picorv32.vcd", [
    Message::SetSidePanelVisible(true),
    Message::SetParameterDisplayLocation(ParameterDisplayLocation::Variables),
    Message::ExpandParameterSection,
    Message::SetActiveScope(Some(ScopeType::WaveScope(ScopeRef::from_strs(&[
        "testbench",
        "top",
    ])))),
    Message::AddVariables(
        [
            VariableRef::from_hierarchy_string("testbench.top.clk"),
        ]
        .into(),
    )
]}

snapshot_ui!(arrow_drawing, || {
    let mut state = SystemState::new_default_config()
        .unwrap()
        .with_params(StartupParams {
            waves: Some(WaveSource::File(
                get_project_root()
                    .unwrap()
                    .join("examples")
                    .join("counter.vcd")
                    .try_into()
                    .unwrap(),
            )),
            ..Default::default()
        });
    loop {
        state.handle_async_messages();
        state.handle_batch_commands();
        if state.waves_fully_loaded() {
            break;
        }
    }
    state.user.config.theme.clock_rising_marker = true;
    wait_for_waves_fully_loaded(&mut state, 10);
    state.update(Message::AddScope(ScopeRef::from_strs(&["tb"]), false));
    state.update(Message::SetToolbarVisible(false));
    state.update(Message::SetMenuVisible(false));
    state.update(Message::SetSidePanelVisible(false));
    state.update(Message::SetOverviewVisible(false));
    state.update(Message::ZoomToRange {
        start: 0u32.to_bigint().unwrap(),
        end: 100u32.to_bigint().unwrap(),
        viewport_idx: 0,
    });

    let mut idxes = state
        .user
        .waves
        .as_ref()
        .unwrap()
        .displayed_items
        .keys()
        .cloned()
        .collect::<Vec<_>>();

    idxes.sort_by_key(|r| r.0);

    state.update(Message::AddGraphic(
        GraphicId(0),
        Graphic::TextArrow {
            from: (
                GrPoint {
                    x: 5u32.to_bigint().unwrap(),
                    y: crate::graphics::GraphicsY {
                        item: idxes[0],
                        anchor: crate::graphics::Anchor::Top,
                    },
                },
                Direction::West,
            ),
            to: (
                GrPoint {
                    x: 10u32.to_bigint().unwrap(),
                    y: crate::graphics::GraphicsY {
                        item: idxes[1],
                        anchor: crate::graphics::Anchor::Top,
                    },
                },
                Direction::East,
            ),
            text: "A".to_string(),
        },
    ));
    state.update(Message::AddGraphic(
        GraphicId(1),
        Graphic::TextArrow {
            from: (
                GrPoint {
                    x: 15u32.to_bigint().unwrap(),
                    y: crate::graphics::GraphicsY {
                        item: idxes[0],
                        anchor: crate::graphics::Anchor::Top,
                    },
                },
                Direction::East,
            ),
            to: (
                GrPoint {
                    x: 20u32.to_bigint().unwrap(),
                    y: crate::graphics::GraphicsY {
                        item: idxes[1],
                        anchor: crate::graphics::Anchor::Bottom,
                    },
                },
                Direction::West,
            ),
            text: "B".to_string(),
        },
    ));
    state.update(Message::AddGraphic(
        GraphicId(2),
        Graphic::TextArrow {
            from: (
                GrPoint {
                    x: 30u32.to_bigint().unwrap(),
                    y: crate::graphics::GraphicsY {
                        item: idxes[0],
                        anchor: crate::graphics::Anchor::Top,
                    },
                },
                Direction::East,
            ),
            to: (
                GrPoint {
                    x: 25u32.to_bigint().unwrap(),
                    y: crate::graphics::GraphicsY {
                        item: idxes[1],
                        anchor: crate::graphics::Anchor::Center,
                    },
                },
                Direction::West,
            ),
            text: "C".to_string(),
        },
    ));
    state.update(Message::AddGraphic(
        GraphicId(3),
        Graphic::TextArrow {
            from: (
                GrPoint {
                    x: 40u32.to_bigint().unwrap(),
                    y: crate::graphics::GraphicsY {
                        item: idxes[1],
                        anchor: crate::graphics::Anchor::Center,
                    },
                },
                Direction::South,
            ),
            to: (
                GrPoint {
                    x: 35u32.to_bigint().unwrap(),
                    y: crate::graphics::GraphicsY {
                        item: idxes[3],
                        anchor: crate::graphics::Anchor::Center,
                    },
                },
                Direction::North,
            ),
            text: "D".to_string(),
        },
    ));
    state.update(Message::AddGraphic(
        GraphicId(4),
        Graphic::TextArrow {
            from: (
                GrPoint {
                    x: 45u32.to_bigint().unwrap(),
                    y: crate::graphics::GraphicsY {
                        item: idxes[3],
                        anchor: crate::graphics::Anchor::Top,
                    },
                },
                Direction::North,
            ),
            to: (
                GrPoint {
                    x: 50u32.to_bigint().unwrap(),
                    y: crate::graphics::GraphicsY {
                        item: idxes[1],
                        anchor: crate::graphics::Anchor::Center,
                    },
                },
                Direction::South,
            ),
            text: "E".to_string(),
        },
    ));
    wait_for_waves_fully_loaded(&mut state, 10);
    state
});

snapshot_ui_with_file_and_msgs! {default_timeline_works, "examples/counter.vcd", [
    Message::AddScope(ScopeRef::from_strs(&["tb"]), false),
    Message::SetDefaultTimeline(false),
]}

snapshot_ui!(command_file_loading_works, || {
    let mut state = SystemState::new_default_config()
        .unwrap()
        .with_params(StartupParams::default());
    state.update(Message::LoadCommandFile(
        get_project_root()
            .unwrap()
            .join("examples")
            .join("counter.sucl")
            .try_into()
            .unwrap(),
    ));
    wait_for_waves_fully_loaded(&mut state, 10);
    state
});

// Failing as the run_command_file command inserts commands after the ones in the current command file
snapshot_ui!(command_file_in_command_file_works, || {
    let mut state = SystemState::new_default_config()
        .unwrap()
        .with_params(StartupParams::default());
    state.update(Message::LoadCommandFile(
        get_project_root()
            .unwrap()
            .join("examples")
            .join("script_running_script.sucl")
            .try_into()
            .unwrap(),
    ));
    wait_for_waves_fully_loaded(&mut state, 10);
    state
});

snapshot_ui!(marker_set_then_remove_by_name, || {
    let wave_path = get_project_root()
        .unwrap()
        .join("examples")
        .join("counter.vcd")
        .try_into()
        .unwrap();
    let mut state = SystemState::new_default_config()
        .unwrap()
        .with_params(StartupParams {
            waves: Some(WaveSource::File(wave_path)),
            wcp_initiate: None,
            startup_commands: vec![],
        });

    wait_for_waves_fully_loaded(&mut state, 10);

    state.add_batch_commands(vec![
        "marker_set m0 2000".to_string(),
        "marker_remove m0".to_string(),
    ]);
    wait_for_waves_fully_loaded(&mut state, 10);
    state.update(Message::SetCursorWindowVisible(true));

    state
});

// FIXME Known to produce unexpected results (does not remove marker)
// as characters after a # are stripped as comments from batch commands
// before reaching marker parser.
snapshot_ui!(marker_set_then_remove_by_number, || {
    let wave_path = get_project_root()
        .unwrap()
        .join("examples/counter.vcd")
        .try_into()
        .unwrap();
    let mut state = SystemState::new_default_config()
        .unwrap()
        .with_params(StartupParams {
            waves: Some(WaveSource::File(wave_path)),
            wcp_initiate: None,
            startup_commands: vec![],
        });

    wait_for_waves_fully_loaded(&mut state, 10);

    state.add_batch_commands(vec![
        "marker_set m0 2000".to_string(),
        "marker_set m1 4000".to_string(),
        "marker_remove #0".to_string(),
    ]);
    wait_for_waves_fully_loaded(&mut state, 10);
    state.update(Message::SetCursorWindowVisible(true));

    state
});

snapshot_ui!(
    marker_remove_then_readd_does_not_create_default_marker,
    || {
        let wave_path = get_project_root()
            .unwrap()
            .join("examples/counter.vcd")
            .try_into()
            .unwrap();
        let mut state = SystemState::new_default_config()
            .unwrap()
            .with_params(StartupParams {
                waves: Some(WaveSource::File(wave_path)),
                wcp_initiate: None,
                startup_commands: vec![],
            });

        wait_for_waves_fully_loaded(&mut state, 10);

        state.add_batch_commands(vec!["marker_set m0 2000".to_string()]);
        wait_for_waves_fully_loaded(&mut state, 10);

        state.add_batch_commands(vec![
            "marker_remove m0".to_string(),
            "marker_set m0 3000".to_string(),
            "marker_remove m0".to_string(),
            "marker_set m0 4000".to_string(),
        ]);
        wait_for_waves_fully_loaded(&mut state, 10);
        state.update(Message::SetCursorWindowVisible(true));

        state
    }
);

#[cfg(feature = "wasm_plugins")]
snapshot_ui_with_file_and_msgs! {wasm_translator_works, "examples/picorv32.vcd", [
    Message::SetSidePanelVisible(true),
    Message::LoadWasmTranslator(
        get_project_root()
            .unwrap()
            .join("examples").join("wasm_example_translator.wasm")
            .try_into()
            .unwrap()
    ),
    Message::AddVariables(vec![VariableRef::from_hierarchy_string("testbench.top.uut.pcpi_insn")]),
    Message::AddScope(ScopeRef::from_hierarchy_string("testbench"), false),
    Message::SetActiveScope(Some(ScopeType::WaveScope(ScopeRef::from_hierarchy_string("testbench")))),
    Message::VariableFormatChange(
        MessageTarget::Explicit(DisplayedFieldRef {
            item: DisplayedItemRef(1),
            field: vec![],
        }),
        String::from("Wasm Example Translator"),
    ),
    Message::VariableFormatChange(
        MessageTarget::Explicit(DisplayedFieldRef {
            item: DisplayedItemRef(1),
            field: vec!["[6]".to_string()],
        }),
        String::from("Binary"),
    ),
    Message::ExpandDrawnItem { item: DisplayedItemRef(1), levels: 1 },
    Message::CursorSet(BigInt::from(5000000))
]}

snapshot_ui_with_file_and_msgs! {analog_waveform_with_4state, "examples/analog.vcd", [
    Message::SelectTheme(Some("light+".to_string())),
    Message::AddVariables(vec![
        VariableRef::from_hierarchy_string("top.clk_cnt"),
        VariableRef::from_hierarchy_string("top.sine_4state"),
        VariableRef::from_hierarchy_string("top.sine_4state"),
        VariableRef::from_hierarchy_string("top.sine_real"),
    ]),

    Message::VariableFormatChange(
        MessageTarget::Explicit(DisplayedFieldRef {
            item: DisplayedItemRef(2),
            field: vec![],
        }),
        String::from("Unsigned"),
    ),

    Message::SetAnalogSettings(
        MessageTarget::Explicit(VisibleItemIndex(0)),
        Some(crate::displayed_item::AnalogSettings { render_style: crate::displayed_item::AnalogRenderStyle::Interpolated, y_axis_scale: crate::displayed_item::AnalogYAxisScale::Viewport, ..Default::default() }),
    ),
    Message::SetAnalogSettings(
        MessageTarget::Explicit(VisibleItemIndex(1)),
        Some(crate::displayed_item::AnalogSettings { render_style: crate::displayed_item::AnalogRenderStyle::Step, y_axis_scale: crate::displayed_item::AnalogYAxisScale::Viewport, ..Default::default() }),
    ),
    Message::SetAnalogSettings(
        MessageTarget::Explicit(VisibleItemIndex(3)),
        Some(crate::displayed_item::AnalogSettings { render_style: crate::displayed_item::AnalogRenderStyle::Step, y_axis_scale: crate::displayed_item::AnalogYAxisScale::Viewport, ..Default::default() }),
    ),
    Message::ItemHeightScalingFactorChange(
        MessageTarget::Explicit(VisibleItemIndex(0)),
        8.0,
    ),
    Message::ItemHeightScalingFactorChange(
        MessageTarget::Explicit(VisibleItemIndex(1)),
        4.0,
    ),
    Message::ItemHeightScalingFactorChange(
        MessageTarget::Explicit(VisibleItemIndex(3)),
        2.0,
    ),
]}

// Test interpolation with valid values on both edges (no NaN)
snapshot_ui_with_file_and_msgs! {analog_waveform_interpolate_full, "examples/analog.vcd", [
    Message::AddVariables(vec![
        VariableRef::from_hierarchy_string("top.sine_4state"),
    ]),

    // Configure analog interpolated mode
    Message::SetAnalogSettings(
        MessageTarget::Explicit(VisibleItemIndex(0)),
        Some(crate::displayed_item::AnalogSettings { render_style: crate::displayed_item::AnalogRenderStyle::Interpolated, y_axis_scale: crate::displayed_item::AnalogYAxisScale::Viewport, ..Default::default() }),
    ),

    Message::ItemHeightScalingFactorChange(
        MessageTarget::Explicit(VisibleItemIndex(0)),
        8.0,
    ),

    Message::ZoomToRange {
        start: BigInt::from(7500),
        end: BigInt::from(8500),
        viewport_idx: 0
    },
]}

snapshot_ui_with_file_and_msgs! {analog_waveform_interpolate_nan, "examples/analog.vcd", [
    Message::AddVariables(vec![
        VariableRef::from_hierarchy_string("top.sine_4state"),
    ]),

    // Configure analog interpolated mode
    Message::SetAnalogSettings(
        MessageTarget::Explicit(VisibleItemIndex(0)),
        Some(crate::displayed_item::AnalogSettings { render_style: crate::displayed_item::AnalogRenderStyle::Interpolated, y_axis_scale: crate::displayed_item::AnalogYAxisScale::Viewport, ..Default::default() }),
    ),

    Message::ItemHeightScalingFactorChange(
        MessageTarget::Explicit(VisibleItemIndex(0)),
        8.0,
    ),

    Message::ZoomToRange {
        start: BigInt::from(16300),
        end: BigInt::from(36700),
        viewport_idx: 0
    },
]}

snapshot_ui_with_file_and_msgs! {analog_waveform_interpolate_nan_at_start, "examples/analog.vcd", [
    Message::AddVariables(vec![
        VariableRef::from_hierarchy_string("top.sine_4state"),
    ]),

    // Configure analog interpolated mode
    Message::SetAnalogSettings(
        MessageTarget::Explicit(VisibleItemIndex(0)),
        Some(crate::displayed_item::AnalogSettings { render_style: crate::displayed_item::AnalogRenderStyle::Interpolated, y_axis_scale: crate::displayed_item::AnalogYAxisScale::Viewport, ..Default::default() }),
    ),

    Message::ItemHeightScalingFactorChange(
        MessageTarget::Explicit(VisibleItemIndex(0)),
        8.0,
    ),

    // Zoom to viewport where X region (at 68000) is near the start
    Message::ZoomToRange {
        start: BigInt::from(77000),
        end: BigInt::from(87000),
        viewport_idx: 0
    },
]}

snapshot_ui_with_file_and_msgs! {analog_waveform_interpolate_at_start_range, "examples/analog.vcd", [
    Message::AddVariables(vec![
        VariableRef::from_hierarchy_string("top.sine_4state"),
        VariableRef::from_hierarchy_string("top.sine_4state"),
    ]),

    // Configure analog interpolated mode
    Message::SetAnalogSettings(
        MessageTarget::Explicit(VisibleItemIndex(0)),
        Some(crate::displayed_item::AnalogSettings { render_style: crate::displayed_item::AnalogRenderStyle::Interpolated, y_axis_scale: crate::displayed_item::AnalogYAxisScale::Viewport, ..Default::default() }),
    ),

    Message::ItemHeightScalingFactorChange(
        MessageTarget::Explicit(VisibleItemIndex(0)),
        8.0,
    ),

    Message::ZoomToRange {
        start: BigInt::from(0),
        end: BigInt::from(1400),
        viewport_idx: 0
    },
]}

snapshot_ui_with_file_and_msgs! {analog_waveform_scroll_negative, "examples/analog.vcd", [
    Message::AddVariables(vec![
        VariableRef::from_hierarchy_string("top.sine_4state"),
        VariableRef::from_hierarchy_string("top.sine_4state"),
        VariableRef::from_hierarchy_string("top.sine_4state"),
        VariableRef::from_hierarchy_string("top.sine_4state"),
    ]),

    Message::SetAnalogSettings(
        MessageTarget::Explicit(VisibleItemIndex(0)),
        Some(crate::displayed_item::AnalogSettings { render_style: crate::displayed_item::AnalogRenderStyle::Step, y_axis_scale: crate::displayed_item::AnalogYAxisScale::Global, ..Default::default() }),
    ),
    Message::SetAnalogSettings(
        MessageTarget::Explicit(VisibleItemIndex(1)),
        Some(crate::displayed_item::AnalogSettings { render_style: crate::displayed_item::AnalogRenderStyle::Step, y_axis_scale: crate::displayed_item::AnalogYAxisScale::Viewport, ..Default::default() }),
    ),
    Message::SetAnalogSettings(
        MessageTarget::Explicit(VisibleItemIndex(2)),
        Some(crate::displayed_item::AnalogSettings { render_style: crate::displayed_item::AnalogRenderStyle::Interpolated, y_axis_scale: crate::displayed_item::AnalogYAxisScale::Global, ..Default::default() }),
    ),
    Message::SetAnalogSettings(
        MessageTarget::Explicit(VisibleItemIndex(3)),
        Some(crate::displayed_item::AnalogSettings { render_style: crate::displayed_item::AnalogRenderStyle::Interpolated, y_axis_scale: crate::displayed_item::AnalogYAxisScale::Viewport, ..Default::default() }),
    ),
    Message::AddTimeLine(None),

    Message::CanvasScroll { delta: Vec2 { x: 500., y: 0.}, viewport_idx: 0 }

]}

snapshot_ui_with_file_and_msgs! {analog_pulses_no_aliasing1, "examples/analog_pulses.vcd", [
    Message::AddVariables(vec![
        VariableRef::from_hierarchy_string("top.pulse_int"),
        VariableRef::from_hierarchy_string("top.pulse_int"),
    ]),
    Message::AddTimeLine(None),

    Message::VariableFormatChange(
        MessageTarget::Explicit(DisplayedFieldRef {
            item: DisplayedItemRef(0),
            field: vec![],
        }),
        String::from("Unsigned"),
    ),

    Message::SetAnalogSettings(
        MessageTarget::Explicit(VisibleItemIndex(0)),
        Some(crate::displayed_item::AnalogSettings { render_style: crate::displayed_item::AnalogRenderStyle::Step, y_axis_scale: crate::displayed_item::AnalogYAxisScale::Viewport, ..Default::default() }),
    ),

    // Make it a bit taller so the analog shape is clear in the snapshot
    Message::ItemHeightScalingFactorChange(
        MessageTarget::Explicit(VisibleItemIndex(0)),
        16.0,
    ),
]}

snapshot_ui_with_file_and_msgs! {analog_pulses_interpolate_to_range, "examples/analog_pulses.vcd", [
    Message::AddVariables(vec![
        VariableRef::from_hierarchy_string("top.pulse_int"),
        VariableRef::from_hierarchy_string("top.pulse_int"),
    ]),
    Message::AddTimeLine(None),
    Message::SetAnalogSettings(
        MessageTarget::Explicit(VisibleItemIndex(0)),
        Some(crate::displayed_item::AnalogSettings { render_style: crate::displayed_item::AnalogRenderStyle::Interpolated, y_axis_scale: crate::displayed_item::AnalogYAxisScale::Global, ..Default::default() }),
    ),

    Message::ItemHeightScalingFactorChange(
        MessageTarget::Explicit(VisibleItemIndex(0)),
        16.0,
    ),

    Message::ZoomToRange {
        start: BigInt::from(1700000),
        end: BigInt::from(2100000),
        viewport_idx: 0
    },

]}

snapshot_ui_with_file_and_msgs! {analog_pulses_no_aliasing2, "examples/analog_pulses.vcd", [
    Message::AddVariables(vec![
        VariableRef::from_hierarchy_string("top.pulse_int"),
        VariableRef::from_hierarchy_string("top.pulse_int"),
    ]),

    Message::VariableFormatChange(
        MessageTarget::Explicit(DisplayedFieldRef {
            item: DisplayedItemRef(0),
            field: vec![],
        }),
        String::from("Unsigned"),
    ),

    Message::SetAnalogSettings(
        MessageTarget::Explicit(VisibleItemIndex(0)),
        Some(crate::displayed_item::AnalogSettings { render_style: crate::displayed_item::AnalogRenderStyle::Step, y_axis_scale: crate::displayed_item::AnalogYAxisScale::Viewport, ..Default::default() }),
    ),

    Message::ItemHeightScalingFactorChange(
        MessageTarget::Explicit(VisibleItemIndex(0)),
        16.0,
    ),

    Message::ZoomToRange {
        start: BigInt::from(800000),
        end: BigInt::from(1500000),
        viewport_idx: 0
    },
]}

snapshot_ui_with_file_and_msgs! {analog_pulses_4state, "examples/analog_pulses.vcd", [
    Message::AddVariables(vec![
        VariableRef::from_hierarchy_string("top.pulse_reg8"),
        VariableRef::from_hierarchy_string("top.pulse_reg8"),
    ]),

    Message::SetAnalogSettings(
        MessageTarget::Explicit(VisibleItemIndex(0)),
        Some(crate::displayed_item::AnalogSettings { render_style: crate::displayed_item::AnalogRenderStyle::Step, y_axis_scale: crate::displayed_item::AnalogYAxisScale::Viewport, ..Default::default() }),
    ),

    Message::ItemHeightScalingFactorChange(
        MessageTarget::Explicit(VisibleItemIndex(0)),
        8.0,
    ),
]}

snapshot_ui_with_file_and_msgs! {analog_pulses_4state_zoom, "examples/analog_pulses.vcd", [
    Message::AddTimeLine(None),
    Message::AddVariables(vec![
        VariableRef::from_hierarchy_string("top.pulse_reg8"),
        VariableRef::from_hierarchy_string("top.pulse_reg8"),
        VariableRef::from_hierarchy_string("top.pulse_reg8"),
    ]),

    Message::SetAnalogSettings(
        MessageTarget::Explicit(VisibleItemIndex(1)),
        Some(crate::displayed_item::AnalogSettings { render_style: crate::displayed_item::AnalogRenderStyle::Step, y_axis_scale: crate::displayed_item::AnalogYAxisScale::Viewport, ..Default::default() }),
    ),
    Message::SetAnalogSettings(
        MessageTarget::Explicit(VisibleItemIndex(2)),
        Some(crate::displayed_item::AnalogSettings { render_style: crate::displayed_item::AnalogRenderStyle::Interpolated, y_axis_scale: crate::displayed_item::AnalogYAxisScale::Viewport, ..Default::default() }),
    ),

    Message::SetItemSelected(VisibleItemIndex(1), true),
    Message::SetItemSelected(VisibleItemIndex(2), true),
    Message::ItemHeightScalingFactorChange(
        MessageTarget::CurrentSelection,
        8.0,
    ),

    Message::ZoomToRange {
        start: BigInt::from(1300000),
        end: BigInt::from(1300010),
        viewport_idx: 0
    },
]}

snapshot_ui_with_file_and_msgs! {analog_pulses_4state_zoom2, "examples/analog_pulses.vcd", [
    Message::AddTimeLine(None),
    Message::AddVariables(vec![
        VariableRef::from_hierarchy_string("top.pulse_reg8"),
        VariableRef::from_hierarchy_string("top.pulse_reg8"),
        VariableRef::from_hierarchy_string("top.pulse_reg8"),
        VariableRef::from_hierarchy_string("top.pulse_reg8"),
    ]),

    Message::SetAnalogSettings(
        MessageTarget::Explicit(VisibleItemIndex(1)),
        Some(crate::displayed_item::AnalogSettings { render_style: crate::displayed_item::AnalogRenderStyle::Step, y_axis_scale: crate::displayed_item::AnalogYAxisScale::Viewport, ..Default::default() }),
    ),
    Message::SetAnalogSettings(
        MessageTarget::Explicit(VisibleItemIndex(2)),
        Some(crate::displayed_item::AnalogSettings { render_style: crate::displayed_item::AnalogRenderStyle::Step, y_axis_scale: crate::displayed_item::AnalogYAxisScale::Global, ..Default::default() }),
    ),
    Message::SetAnalogSettings(
        MessageTarget::Explicit(VisibleItemIndex(3)),
        Some(crate::displayed_item::AnalogSettings { render_style: crate::displayed_item::AnalogRenderStyle::Interpolated, y_axis_scale: crate::displayed_item::AnalogYAxisScale::Global, ..Default::default() }),
    ),

    Message::SetAnalogSettings(
        MessageTarget::Explicit(VisibleItemIndex(4)),
        Some(crate::displayed_item::AnalogSettings { render_style: crate::displayed_item::AnalogRenderStyle::Interpolated, y_axis_scale: crate::displayed_item::AnalogYAxisScale::Viewport, ..Default::default() }),
    ),

    Message::ItemHeightScalingFactorChange(
        MessageTarget::Explicit(VisibleItemIndex(1)),
        4.0,
    ),
    Message::ItemHeightScalingFactorChange(
        MessageTarget::Explicit(VisibleItemIndex(2)),
        4.0,
    ),
    Message::ItemHeightScalingFactorChange(
        MessageTarget::Explicit(VisibleItemIndex(3)),
        4.0,
    ),
    Message::ItemHeightScalingFactorChange(
        MessageTarget::Explicit(VisibleItemIndex(4)),
        4.0,
    ),

    Message::ZoomToRange {
        start: BigInt::from(1100000),
        end: BigInt::from(2300010),
        viewport_idx: 0
    },
]}

snapshot_ui_with_file_and_msgs! {analog_pulses_4state_scroll_subscale, "examples/analog_pulses.vcd", [
    Message::AddTimeLine(None),
    Message::AddVariables(vec![
        VariableRef::from_hierarchy_string("top.pulse_reg8"),
        VariableRef::from_hierarchy_string("top.pulse_reg8"),
    ]),

    Message::SetAnalogSettings(
        MessageTarget::Explicit(VisibleItemIndex(1)),
        Some(crate::displayed_item::AnalogSettings { render_style: crate::displayed_item::AnalogRenderStyle::Interpolated, y_axis_scale: crate::displayed_item::AnalogYAxisScale::Global, ..Default::default() }),
    ),

    Message::ItemHeightScalingFactorChange(
        MessageTarget::Explicit(VisibleItemIndex(1)),
        4.0,
    ),

    Message::ZoomToRange {
        start: BigInt::from(2000002),
        end: BigInt::from(2000004),
        viewport_idx: 0
    },

    Message::CanvasScroll { delta: Vec2 { x: -50., y: 0.}, viewport_idx: 0 }
]}

snapshot_ui_with_file_and_msgs! {analog_waveform_negive_amplitude, "examples/analog_negative.vcd", [
    Message::AddVariables(vec![
        VariableRef::from_hierarchy_string("top.sine_int_neg"),
        VariableRef::from_hierarchy_string("top.sine_int_neg")
    ]),

    // Configure analog modes
    Message::SetAnalogSettings(
        MessageTarget::Explicit(VisibleItemIndex(0)),
        Some(crate::displayed_item::AnalogSettings { render_style: crate::displayed_item::AnalogRenderStyle::Step, y_axis_scale: crate::displayed_item::AnalogYAxisScale::Viewport, ..Default::default() }),
    ),
    Message::ItemHeightScalingFactorChange(
        MessageTarget::Explicit(VisibleItemIndex(0)),
        4.0,
    )
]}

snapshot_ui_with_file_and_msgs! {analog_waveform_ieee_inf_nan, "examples/analog_ieee_inf_nan.vcd", [
    Message::AddVariables(vec![
        VariableRef::from_hierarchy_string("top.reg32"),
        VariableRef::from_hierarchy_string("top.reg32"),
        VariableRef::from_hierarchy_string("top.reg64"),
        VariableRef::from_hierarchy_string("top.reg64")
    ]),
    Message::AddTimeLine(None),
    // Set IEEE 754 floating point translators
    Message::VariableFormatChange(
        MessageTarget::Explicit(DisplayedFieldRef {
            item: DisplayedItemRef(1),
            field: vec![],
        }),
        String::from("FP: 32-bit IEEE 754"),
    ),
    Message::VariableFormatChange(
        MessageTarget::Explicit(DisplayedFieldRef {
            item: DisplayedItemRef(2),
            field: vec![],
        }),
        String::from("FP: 32-bit IEEE 754"),
    ),
    Message::VariableFormatChange(
        MessageTarget::Explicit(DisplayedFieldRef {
            item: DisplayedItemRef(3),
            field: vec![],
        }),
        String::from("FP: 64-bit IEEE 754"),
    ),
    Message::VariableFormatChange(
        MessageTarget::Explicit(DisplayedFieldRef {
            item: DisplayedItemRef(4),
            field: vec![],
        }),
        String::from("FP: 64-bit IEEE 754"),
    ),
    Message::SetAnalogSettings(
        MessageTarget::Explicit(VisibleItemIndex(0)),
        Some(crate::displayed_item::AnalogSettings { render_style: crate::displayed_item::AnalogRenderStyle::Step, y_axis_scale: crate::displayed_item::AnalogYAxisScale::Global, ..Default::default() }),
    ),
    Message::SetAnalogSettings(
        MessageTarget::Explicit(VisibleItemIndex(2)),
        Some(crate::displayed_item::AnalogSettings { render_style: crate::displayed_item::AnalogRenderStyle::Interpolated, y_axis_scale: crate::displayed_item::AnalogYAxisScale::Viewport, ..Default::default() }),
    ),
    Message::ItemHeightScalingFactorChange(
        MessageTarget::Explicit(VisibleItemIndex(0)),
        4.0,
    ),
    Message::ItemHeightScalingFactorChange(
        MessageTarget::Explicit(VisibleItemIndex(2)),
        4.0,
    )
]}

snapshot_ui_with_file_and_msgs! {analog_waveform_reg1024, "examples/analog.vcd", [
    Message::AddVariables(vec![
        VariableRef::from_hierarchy_string("top.reg1024"),
        VariableRef::from_hierarchy_string("top.reg1024"),
    ]),
    Message::AddTimeLine(None),

    Message::VariableFormatChange(
        MessageTarget::Explicit(DisplayedFieldRef {
            item: DisplayedItemRef(1),
            field: vec![],
        }),
        String::from("Unsigned"),
    ),

    Message::SetAnalogSettings(
        MessageTarget::Explicit(VisibleItemIndex(0)),
        Some(crate::displayed_item::AnalogSettings { render_style: crate::displayed_item::AnalogRenderStyle::Interpolated, y_axis_scale: crate::displayed_item::AnalogYAxisScale::Global, ..Default::default() }),
    ),

    Message::SetAnalogSettings(
        MessageTarget::Explicit(VisibleItemIndex(1)),
        Some(crate::displayed_item::AnalogSettings { render_style: crate::displayed_item::AnalogRenderStyle::Step, y_axis_scale: crate::displayed_item::AnalogYAxisScale::Global, ..Default::default() }),
    ),

    Message::ItemHeightScalingFactorChange(
        MessageTarget::Explicit(VisibleItemIndex(0)),
        8.0,
    ),

    Message::ItemHeightScalingFactorChange(
        MessageTarget::Explicit(VisibleItemIndex(1)),
        8.0,
    ),

    Message::ZoomToRange {
        start: BigInt::from(0),
        end: BigInt::from(11000),
        viewport_idx: 0
    },
]}

snapshot_ui_with_file_and_msgs! {analog_waveform_type_limits, "examples/analog.vcd", [
    Message::AddVariables(vec![
        VariableRef::from_hierarchy_string("top.counter8"),
        VariableRef::from_hierarchy_string("top.counter8"),
        VariableRef::from_hierarchy_string("top.counter8"),
    ]),

    // First copy: Unsigned translator + step type limits
    Message::VariableFormatChange(
        MessageTarget::Explicit(DisplayedFieldRef {
            item: DisplayedItemRef(1),
            field: vec![],
        }),
        String::from("Unsigned"),
    ),

    // Second copy: Signed translator + interpolated type limits
    Message::VariableFormatChange(
        MessageTarget::Explicit(DisplayedFieldRef {
            item: DisplayedItemRef(2),
            field: vec![],
        }),
        String::from("Signed"),
    ),

    // Third copy: Unsigned translator + step global (for comparison)
    Message::VariableFormatChange(
        MessageTarget::Explicit(DisplayedFieldRef {
            item: DisplayedItemRef(3),
            field: vec![],
        }),
        String::from("Unsigned"),
    ),

    Message::SetAnalogSettings(
        MessageTarget::Explicit(VisibleItemIndex(0)),
        Some(crate::displayed_item::AnalogSettings { render_style: crate::displayed_item::AnalogRenderStyle::Step, y_axis_scale: crate::displayed_item::AnalogYAxisScale::TypeLimits, ..Default::default() }),
    ),

    Message::SetAnalogSettings(
        MessageTarget::Explicit(VisibleItemIndex(1)),
        Some(crate::displayed_item::AnalogSettings { render_style: crate::displayed_item::AnalogRenderStyle::Interpolated, y_axis_scale: crate::displayed_item::AnalogYAxisScale::TypeLimits, ..Default::default() }),
    ),

    Message::SetAnalogSettings(
        MessageTarget::Explicit(VisibleItemIndex(2)),
        Some(crate::displayed_item::AnalogSettings { render_style: crate::displayed_item::AnalogRenderStyle::Step, y_axis_scale: crate::displayed_item::AnalogYAxisScale::Global, ..Default::default() }),
    ),

    Message::ItemHeightScalingFactorChange(
        MessageTarget::Explicit(VisibleItemIndex(0)),
        5.0,
    ),
    Message::ItemHeightScalingFactorChange(
        MessageTarget::Explicit(VisibleItemIndex(1)),
        5.0,
    ),
    Message::ItemHeightScalingFactorChange(
        MessageTarget::Explicit(VisibleItemIndex(2)),
        5.0,
    ),
]}

snapshot_ui_with_file_and_msgs! {divider_text_works, "examples/picorv32.vcd", [
    Message::SetSidePanelVisible(true),
    Message::ExpandParameterSection,
    Message::SetActiveScope(Some(ScopeType::WaveScope(ScopeRef::from_strs(&[
        "testbench",
        "top",
    ])))),
    Message::AddDivider(Some("clk".to_string()), Some(VisibleItemIndex(0))),
    Message::ShowDividerText(true),
    Message::AddVariables(
        [
            VariableRef::from_hierarchy_string("testbench.top.clk"),
        ]
        .into(),
    ),
]}

snapshot_ui_with_file_and_msgs! {draw_vector_as_line, "examples/picorv32.vcd", [
    Message::AddVariables(
        [
            VariableRef::from_hierarchy_string("testbench.trace_data"),
        ]
        .into(),
    ),
    Message::SetDrawVectorUnknownsAsLine(true)
]}

snapshot_ui_with_file_and_msgs! {focus_highlight_line_width_and_brightness_shift, "examples/picorv32.vcd", [
    Message::AddVariables(
        [
            VariableRef::from_hierarchy_string("testbench.clk"),
            VariableRef::from_hierarchy_string("testbench.resetn"),
            VariableRef::from_hierarchy_string("testbench.trace_data"),
        ]
        .into(),
    ),
    Message::ZoomToRange {
        start: 952593.to_bigint().unwrap(),
        end: 2000047.to_bigint().unwrap(),
        viewport_idx: 0,
    },
    Message::FocusItem(VisibleItemIndex(1)),
    Message::SetFocusHighlight(FocusHighlight::LineWidthAndBrightnessShift)
]}

snapshot_ui_with_file_and_msgs! {focus_highlight_brightness_shift, "examples/picorv32.vcd", [
    Message::AddVariables(
        [
            VariableRef::from_hierarchy_string("testbench.clk"),
            VariableRef::from_hierarchy_string("testbench.resetn"),
            VariableRef::from_hierarchy_string("testbench.trace_data"),
        ]
        .into(),
    ),
    Message::ZoomToRange {
        start: 952593.to_bigint().unwrap(),
        end: 2000047.to_bigint().unwrap(),
        viewport_idx: 0,
    },
    Message::FocusItem(VisibleItemIndex(2)),
    Message::SetFocusHighlight(FocusHighlight::BrightnessShift)
]}

snapshot_ui_with_file_and_msgs! {focus_highlight_brightness_shift_dark_plus_theme, "examples/picorv32.vcd", [
    Message::AddScope(ScopeRef::from_strs(&["testbench", "top"]), false),
    Message::ZoomToRange {
        start: 4965000.to_bigint().unwrap(),
        end: 5842841.to_bigint().unwrap(),
        viewport_idx: 0,
    },
    Message::SelectTheme(Some("dark+".to_string())),
    Message::FocusItem(VisibleItemIndex(8)),
    Message::SetFocusHighlight(FocusHighlight::BrightnessShift)
]}

snapshot_ui_with_file_and_msgs! {focus_highlight_brightness_shift_light_plus_theme, "examples/picorv32.vcd", [
    Message::AddScope(ScopeRef::from_strs(&["testbench", "top"]), false),
    Message::ZoomToRange {
        start: 4965000.to_bigint().unwrap(),
        end: 5842841.to_bigint().unwrap(),
        viewport_idx: 0,
    },
    Message::SelectTheme(Some("light+".to_string())),
    Message::FocusItem(VisibleItemIndex(16)),
    Message::SetFocusHighlight(FocusHighlight::LineWidthAndBrightnessShift)
]}

snapshot_ui_with_file_and_msgs! {focus_highlight_background, "examples/analog.vcd", [
    Message::AddVariables(
        [
            VariableRef::from_hierarchy_string("top.clk_cnt"),
            VariableRef::from_hierarchy_string("top.sine_real"),
        ]
        .into(),
    ),
    Message::SetAnalogSettings(
        MessageTarget::Explicit(VisibleItemIndex(1)),
        Some(crate::displayed_item::AnalogSettings { render_style: crate::displayed_item::AnalogRenderStyle::Interpolated, y_axis_scale: crate::displayed_item::AnalogYAxisScale::Viewport, ..Default::default() }),
    ),
    Message::FocusItem(VisibleItemIndex(1)),
    Message::SetFocusHighlight(FocusHighlight::Background)
]}

/// Snapshot test showing the Theme submenu open with radio buttons.
///
/// The standard `snapshot_ui!` / `draw_onto_surface` helpers can't open menus
/// because they don't inject pointer events.  This test uses `EguiSkia`
/// directly so we can click "View" then hover "Theme" to open the submenu,
/// revealing the radio button on the selected theme.
#[test]
fn theme_menu_radio_button() {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .worker_threads(1)
        .enable_all()
        .build()
        .unwrap();
    let _enter = runtime.enter();
    std::thread::spawn(move || {
        runtime.block_on(async {
            loop {
                tokio::time::sleep(tokio::time::Duration::from_secs(3600)).await;
            }
        });
    });

    let mut state = SystemState::new_default_config()
        .unwrap()
        .with_params(StartupParams {
            waves: Some(WaveSource::File(
                get_project_root()
                    .unwrap()
                    .join("examples")
                    .join("counter.vcd")
                    .try_into()
                    .unwrap(),
            )),
            ..Default::default()
        });
    wait_for_waves_fully_loaded(&mut state, 10);

    // Select a non-default theme so the radio button is visible on it.
    state.update(Message::SelectTheme(Some("light+".to_string())));
    state.user.show_menu = Some(true);
    state.user.show_statusbar = Some(false);
    state.user.show_default_timeline = Some(false);

    let screen_rect = Rect::from_min_size(Pos2::ZERO, SNAPSHOT_SIZE);
    let mut surface = create_surface((SNAPSHOT_WIDTH as i32, SNAPSHOT_HEIGHT as i32));
    surface.canvas().clear(egui_skia_renderer::Color::BLACK);

    let mut backend = EguiSkia::new(1.0);
    let mut frame = 0u32;

    backend.run(
        RawInput {
            screen_rect: Some(screen_rect),
            ..Default::default()
        },
        |ui| {
            ui.set_visuals(state.get_visuals());
            setup_custom_font(ui.ctx());
            let msgs = state.draw(ui, Some(SNAPSHOT_SIZE));
            for msg in msgs {
                if matches!(msg, Message::BuildAnalogCache { .. }) {
                    state.update(msg);
                }
            }
            frame += 1;
        },
    );

    // Frame 2: click "View" to open the dropdown.
    let view_pos = Pos2::new(50.0, 10.0);
    backend.run(
        RawInput {
            screen_rect: Some(screen_rect),
            events: vec![
                Event::PointerMoved(view_pos),
                Event::PointerButton {
                    pos: view_pos,
                    button: PointerButton::Primary,
                    pressed: true,
                    modifiers: Modifiers::default(),
                },
                Event::PointerButton {
                    pos: view_pos,
                    button: PointerButton::Primary,
                    pressed: false,
                    modifiers: Modifiers::default(),
                },
            ],
            ..Default::default()
        },
        |ui| {
            ui.set_visuals(state.get_visuals());
            setup_custom_font(ui.ctx());
            let msgs = state.draw(ui, Some(SNAPSHOT_SIZE));
            for msg in msgs {
                if matches!(msg, Message::BuildAnalogCache { .. }) {
                    state.update(msg);
                }
            }
        },
    );

    // Frames 3-6: hover over "Theme" to open the submenu (no click, so the
    // View dropdown stays open).  "Theme" is near the bottom of the View
    // dropdown at approximately y=411.
    let theme_pos = Pos2::new(50.0, 411.0);
    for _ in 0..4 {
        backend.run(
            RawInput {
                screen_rect: Some(screen_rect),
                events: vec![Event::PointerMoved(theme_pos)],
                ..Default::default()
            },
            |ui| {
                ui.set_visuals(state.get_visuals());
                setup_custom_font(ui.ctx());
                let msgs = state.draw(ui, Some(SNAPSHOT_SIZE));
                for msg in msgs {
                    if matches!(msg, Message::BuildAnalogCache { .. }) {
                        state.update(msg);
                    }
                }
            },
        );
    }

    backend.paint(surface.canvas());

    let data = surface
        .image_snapshot()
        .encode(None, EncodedImageFormat::PNG, None)
        .expect("Failed to encode image");
    let new = image::load_from_memory(&data).expect("Failed to decode png");

    compare_with_snapshot(&Utf8PathBuf::from("theme_menu_radio_button"), &new);
}

snapshot_ui_with_file_and_msgs! {set_bit_indices_translator, "examples/bit_indices.vcd", [
    Message::AddVariables(vec![
        VariableRef::from_hierarchy_string("top.mask"),
        VariableRef::from_hierarchy_string("top.mask"),
    ]),
    Message::VariableFormatChange(MessageTarget::Explicit(DisplayedFieldRef{item: DisplayedItemRef(1), field: vec![]}), String::from("Binary")),
    Message::VariableFormatChange(MessageTarget::Explicit(DisplayedFieldRef{item: DisplayedItemRef(2), field: vec![]}), String::from("Set bit indices")),
]}

// A Super-VCD store that nvc wrote (--format=svcd) and the VCD nvc wrote
// (--format=vcd) for the same run: the two pictures must be the same.
#[cfg(all(not(windows), not(target_arch = "wasm32")))]
snapshot_ui_with_file_and_msgs! {svcd_store_from_nvc, "examples/svcd/types.svcd", [
    Message::AddScope(ScopeRef::from_strs(&["t1"]), true),
]}

#[cfg(all(not(windows), not(target_arch = "wasm32")))]
snapshot_ui_with_file_and_msgs! {svcd_store_from_nvc_as_vcd, "examples/svcd/types.vcd", [
    Message::AddScope(ScopeRef::from_strs(&["t1"]), true),
]}

// A store whose run selected v3 and v5 out (libsvcd's select fixture, a
// copy of libsvcd/rust/tests/data/select.svcd): v3 undefined from 50 to
// 100 ns, v5 from 50 ns to the end, across seals (long keyframes) and a
// continuation segment.
#[cfg(all(not(windows), not(target_arch = "wasm32")))]
snapshot_ui_with_file_and_msgs! {svcd_store_select, "examples/svcd/select.svcd", [
    Message::AddVariables(vec![
        VariableRef::from_hierarchy_string("top.v2"),
        VariableRef::from_hierarchy_string("top.v3"),
        VariableRef::from_hierarchy_string("top.v5"),
    ]),
]}

// ---------------------------------------------------------------------
// Real signals made of levels and level + slope events, from Super-VCD
// stores (libsvcd's `ams_gen` fixtures: examples/svcd/ams-*.svcd are
// copies of libsvcd/rust/tests/data/ams-*.svcd).  The time axis of each is
// in the store's view unit: the finest unit a segment of it has.

/// Surfer showing the store `file` after `msgs`, with nothing but the
/// waveform area on screen (what `snapshot_ui_with_file_and_msgs` sets up)
#[cfg(all(not(windows), not(target_arch = "wasm32")))]
fn store_state(file: &str, msgs: Vec<Message>) -> SystemState {
    let mut state = SystemState::new_default_config()
        .unwrap()
        .with_params(StartupParams {
            waves: Some(WaveSource::File(
                get_project_root().unwrap().join(file).try_into().unwrap(),
            )),
            startup_commands: vec![],
            ..Default::default()
        });
    wait_for_waves_fully_loaded(&mut state, 10);
    state.add_batch_message(Message::SetMenuVisible(false));
    state.add_batch_message(Message::SetSidePanelVisible(false));
    state.add_batch_message(Message::SetToolbarVisible(false));
    state.add_batch_message(Message::SetOverviewVisible(false));
    state.add_batch_message(Message::CloseOpenSiblingStateFileDialog {
        load_state: false,
        do_not_show_again: true,
    });
    state.add_batch_messages(msgs);
    // make sure all the signals added by the proceeding messages are properly loaded
    wait_for_waves_fully_loaded(&mut state, 10);
    state
}

/// `top.<name>` of each name as rows, the first one an analog trace eight
/// rows high (scaled to what is in view), then a time line
#[cfg(all(not(windows), not(target_arch = "wasm32")))]
fn analog_rows(names: &[&str], style: crate::displayed_item::AnalogRenderStyle) -> Vec<Message> {
    vec![
        Message::AddVariables(
            names
                .iter()
                .map(|name| VariableRef::from_hierarchy_string(&format!("top.{name}")))
                .collect(),
        ),
        Message::SetAnalogSettings(
            MessageTarget::Explicit(VisibleItemIndex(0)),
            Some(crate::displayed_item::AnalogSettings {
                render_style: style,
                y_axis_scale: crate::displayed_item::AnalogYAxisScale::Viewport,
                ..Default::default()
            }),
        ),
        Message::ItemHeightScalingFactorChange(MessageTarget::Explicit(VisibleItemIndex(0)), 8.0),
        Message::AddTimeLine(None),
    ]
}

#[cfg(all(not(windows), not(target_arch = "wasm32")))]
fn zoom(start: u64, end: u64) -> Message {
    Message::ZoomToRange {
        start: BigInt::from(start),
        end: BigInt::from(end),
        viewport_idx: 0,
    }
}

#[cfg(all(not(windows), not(target_arch = "wasm32")))]
fn triangle() -> SystemState {
    store_state(
        "examples/svcd/ams-tri.svcd",
        analog_rows(
            &["tri", "gate"],
            crate::displayed_item::AnalogRenderStyle::Step,
        ),
    )
}

// The triangle: 1 V/us up and down in turn from 0 to 40 us, each ramp
// exact between its two events, the five jumps of 0.125 V (at 5, 13, 21,
// 29 and 37 us) as verticals, and the last ramp running on to the end of
// the run at 50 us.  The style is Step: a slope is data, not a way to draw.
#[cfg(all(not(windows), not(target_arch = "wasm32")))]
snapshot_ui! {analog_slope_triangle, triangle}

// The FFT of the triangle between markers at 0 and 4 us, two whole periods
// with no jump (rectangular window, log f, dB): the mean at 0 Hz is off
// the axis, the lines at 500 kHz and its odd harmonics falling 40 dB a
// decade (8/(pi^2 k^2) of 0.5 V: -7.8 dBV at 500 kHz, -26.9 dBV at 1.5 MHz)
#[cfg(all(not(windows), not(target_arch = "wasm32")))]
snapshot_ui!(spectrum_fft_triangle, || {
    use crate::wave_container::{VariableRef, VariableRefExt};
    let mut state = triangle();
    for (t, name) in [(0u64, "a"), (4_000_000, "b")] {
        state.update(Message::AddMarker {
            time: BigInt::from(t),
            name: Some(name.to_string()),
            move_focus: false,
        });
    }
    for msg in [
        Message::SpectrumFftAdd(VariableRef::from_hierarchy_string("top.tri")),
        Message::SpectrumFftWindow(crate::fft::FftWindow::Rectangular),
        Message::SpectrumFftSpan(crate::fft::FftSpan::Markers),
        Message::SpectrumFftPoints(1024),
        Message::SpectrumSetLogF(true),
    ] {
        state.update(msg);
    }
    state.user.spectrum.scale = crate::spectrum::PowerScale::Db;
    state
});

// The same in a narrow window with four times the run in view: less than a
// pixel per ramp, so bars from the least to the greatest value in each
// pixel, the tops before the jumps included.
#[cfg(all(not(windows), not(target_arch = "wasm32")))]
#[test]
fn analog_slope_triangle_zoomed_out() {
    render_and_compare_inner(
        &Utf8PathBuf::from("analog_slope_triangle_zoomed_out"),
        || {
            let mut state = triangle();
            state.update(zoom(0, 200_000_000));
            state
        },
        Vec2::new(250.0, 400.0),
        false,
        0.99999,
    );
}

// 5000 pieces of an integrator (a step every ps, each starting where the
// one before has got to): a smooth curve, no staircase
#[cfg(all(not(windows), not(target_arch = "wasm32")))]
snapshot_ui! {analog_slope_integrator, || store_state(
    "examples/svcd/ams-integ.svcd",
    analog_rows(&["x"], crate::displayed_item::AnalogRenderStyle::Step),
)}

/// The first step of the burst in `ams-burst`, in as: 4 ms + 1 ns
#[cfg(all(not(windows), not(target_arch = "wasm32")))]
const BURST: u64 = 4_000_001_000_000_000;

// The burst: 2000 events 250 as apart in a run of 6 ms.  The time axis is
// in as (the store unit is ns); the first 60 fs: a sawtooth of sixteen
// levels with a slope of +-1e12 V/s on each, and the clock that turns every
// hundred events.
#[cfg(all(not(windows), not(target_arch = "wasm32")))]
snapshot_ui! {analog_slope_burst, || {
    let mut state = store_state(
        "examples/svcd/ams-burst.svcd",
        analog_rows(&["v", "clk"], crate::displayed_item::AnalogRenderStyle::Step),
    );
    state.update(zoom(BURST - 2_000, BURST + 60_000));
    state
}}

// The whole run of the same: the levels of the idle parts as steps, and the
// burst (500 fs of 6 ms) inside one pixel.
#[cfg(all(not(windows), not(target_arch = "wasm32")))]
snapshot_ui! {analog_slope_burst_whole, || store_state(
    "examples/svcd/ams-burst.svcd",
    analog_rows(&["v", "clk"], crate::displayed_item::AnalogRenderStyle::Step),
)}

// A run that stopped recording `a` and `b` from 60 to 130 ns: undefined in
// between, and `a` (a ramp begun at 120 ns) back on the line it was on.
#[cfg(all(not(windows), not(target_arch = "wasm32")))]
snapshot_ui! {analog_slope_select_gap, || {
    let mut state = store_state(
        "examples/svcd/ams-select.svcd",
        analog_rows(&["a", "b"], crate::displayed_item::AnalogRenderStyle::Step),
    );
    state.update(Message::SetAnalogSettings(
        MessageTarget::Explicit(VisibleItemIndex(1)),
        Some(crate::displayed_item::AnalogSettings {
            render_style: crate::displayed_item::AnalogRenderStyle::Step,
            y_axis_scale: crate::displayed_item::AnalogYAxisScale::Viewport,
            ..Default::default()
        }),
    ));
    state.update(Message::ItemHeightScalingFactorChange(
        MessageTarget::Explicit(VisibleItemIndex(1)),
        4.0,
    ));
    state
}}

// Levels only (0.1 k at k ns): the step drawing is what it always was ...
#[cfg(all(not(windows), not(target_arch = "wasm32")))]
snapshot_ui! {analog_levels_step, || store_state(
    "examples/svcd/ams-widths.svcd",
    analog_rows(&["f64"], crate::displayed_item::AnalogRenderStyle::Step),
)}

// ... and joining the levels by lines is a choice of the view
#[cfg(all(not(windows), not(target_arch = "wasm32")))]
snapshot_ui! {analog_levels_interpolated, || store_state(
    "examples/svcd/ams-widths.svcd",
    analog_rows(&["f64"], crate::displayed_item::AnalogRenderStyle::Interpolated),
)}

// Rows that nobody has said how to draw (the variables are added, and that
// is all): `a` has ramps and comes up as an analog row of the usual height,
// `b` (levels only) and `d` (a bit vector) are rows of texts as they always
// were.  From 70 to 130 ns the run did not record `a` and `b`: the analog
// row is hatched there, with no trace -- nothing is known -- where the
// rows of texts say so in their way.
#[cfg(all(not(windows), not(target_arch = "wasm32")))]
snapshot_ui! {analog_slope_default_rows, || store_state(
    "examples/svcd/ams-select.svcd",
    vec![
        Message::AddVariables(
            ["a", "b", "d"]
                .iter()
                .map(|name| VariableRef::from_hierarchy_string(&format!("top.{name}")))
                .collect(),
        ),
        Message::AddTimeLine(None),
    ],
)}

/// Surfer showing real signals made in memory (`top.<name>` each, see
/// `tests/analog_slope.rs`), every one an analog row `height` rows high,
/// then a time line
fn analog_state_of(
    signals: &[crate::tests::analog_slope::Trace],
    end: u64,
    height: f32,
) -> SystemState {
    use crate::tests::analog_slope::{program::state_of, real_waves, var};
    let waves = real_waves(
        wellen::Timescale::new(1, wellen::TimescaleUnit::NanoSeconds),
        signals,
        Some(end),
    );
    let mut state = state_of(waves);
    state.update(Message::AddVariables(
        signals.iter().map(|(name, _)| var(name)).collect(),
    ));
    wait_for_waves_fully_loaded(&mut state, 10);
    for row in 0..signals.len() {
        let target = MessageTarget::Explicit(VisibleItemIndex(row));
        state.update(Message::SetAnalogSettings(
            target,
            Some(crate::displayed_item::AnalogSettings::default()),
        ));
        state.update(Message::ItemHeightScalingFactorChange(target, height));
    }
    state.update(Message::AddTimeLine(None));
    state
}

// What an analog row has where there is no number to draw, in a row with
// ramps (`ramps`) and in a row of levels (`levels`), from left to right:
// a NaN, +inf and -inf are the solid blocks they always were (the colours
// of the undefined, of an error and of "don't care"); a span that was not
// recorded is no value at all and looks like it: hatched grey, no trace.
// `fine` is recorded and not recorded in turn in its second half, 1250
// times, more than twice a pixel: a pixel with a span not recorded
// in it is hatched (as one with a NaN in it is a bar of that), and the
// hatching of the pixels side by side is one pattern.
snapshot_ui! {analog_not_recorded_and_bad_values, || {
    use crate::tests::analog_slope::Ev;
    use surfer_translation_types::NAN_UNRECORDED;
    const K: u64 = 1000; // ticks (ns) to a tenth of the picture
    let levels = [
        (0, Ev::Level(0.5)),
        (K, Ev::Level(f64::NAN)),
        (2 * K, Ev::Level(1.0)),
        (3 * K, Ev::Level(f64::INFINITY)),
        (4 * K, Ev::Level(1.5)),
        (5 * K, Ev::Level(f64::NEG_INFINITY)),
        (6 * K, Ev::Level(2.0)),
        (7 * K, Ev::Level(NAN_UNRECORDED)),
        (9 * K, Ev::Level(1.0)),
    ];
    // (1 per 1000 ns)
    let up = 1.0e6;
    let ramps = [
        (0, Ev::Slope(0.5, up)),
        (K, Ev::Level(f64::NAN)),
        (2 * K, Ev::Slope(1.0, up)),
        (3 * K, Ev::Level(f64::INFINITY)),
        (4 * K, Ev::Slope(1.5, up)),
        (5 * K, Ev::Level(f64::NEG_INFINITY)),
        (6 * K, Ev::Slope(2.0, up)),
        (7 * K, Ev::Level(NAN_UNRECORDED)),
        (9 * K, Ev::Slope(1.0, up)),
    ];
    let mut fine = vec![(0, Ev::Level(0.5)), (5 * K / 2, Ev::Level(1.0))];
    for k in 0..2500u64 {
        let event = if k % 2 == 0 {
            Ev::Level(NAN_UNRECORDED)
        } else {
            Ev::Level(1.0 + k as f64 / 2500.0)
        };
        fine.push((5 * K + 2 * k, event));
    }
    analog_state_of(
        &[("ramps", &ramps), ("levels", &levels), ("fine", &fine)],
        10 * K,
        4.0,
    )
}}

/// Not a comparison with an accepted picture: in the picture of
/// `analog_slope_triangle`, the trace in the column at the middle of the
/// piece from 2 to 3 us is half way between the trace at its two ends.  A
/// ramp drawn as a step (held at its level until the next event) is not.
/// The same with the first 8 us in view, where the piece is most of the
/// row's height.
#[cfg(all(not(windows), not(target_arch = "wasm32")))]
#[test]
fn ramp_is_drawn_as_a_line() {
    use crate::tests::analog_slope::program::{mean, picture, runtime, trace_rows};
    let _rt = runtime();
    for whole_run in [true, false] {
        let mut state = triangle();
        // (as the snapshot harness has it)
        state.user.show_statusbar = Some(false);
        state.user.show_default_timeline = Some(!state.show_default_timeline());
        if !whole_run {
            state.update(zoom(0, 8_000_000));
        }
        let picture = picture(&mut state);
        let canvas = state.last_canvas_rect.borrow().expect("a canvas was drawn");
        let waves = state.user.waves.as_ref().unwrap();
        let colour = state.user.config.theme.variable_default;
        // (the rows of `tri`, the first item: `gate` below has its colour)
        let row = waves
            .drawing_infos
            .iter()
            .find(|info| info.vidx() == VisibleItemIndex(0))
            .expect("the row of tri");
        let (top, bottom) = (row.top().floor() as u32, row.bottom().ceil() as u32);
        let height = f64::from(bottom - top);
        assert!(height > 100.0, "the trace has room: {top}..{bottom}");
        let trace = |ps: u64| {
            let px = waves.viewports[0].pixel_from_time(
                &BigInt::from(ps),
                canvas.width(),
                waves.time_range(),
            );
            let x = (canvas.left() + px).round() as u32;
            let rows: Vec<u32> = trace_rows(&picture, x, colour)
                .into_iter()
                .filter(|y| *y >= top && *y <= bottom)
                .collect();
            mean(&rows)
        };
        let (start, middle, end) = (trace(2_100_000), trace(2_500_000), trace(2_900_000));
        // The piece goes up (rows count downwards) by 0.8 V between the two
        // columns.  With the whole run in view the row is scaled for the
        // last ramp, which runs on to 10.625 V at 50 us; with 8 us in view
        // for the 1.125 V there are.
        let rise = if whole_run {
            0.8 / 10.625 * height
        } else {
            0.8 / 1.125 * height
        };
        assert!(
            start - end > 0.8 * rise && start - end < 1.2 * rise,
            "{start} {end}: {rise} rows expected of {height}"
        );
        // half way in the middle: a line.  A step would still be at `start`.
        assert!(rise / 2.0 > 4.0, "the check tells a line from a step");
        assert!(
            (middle - (start + end) / 2.0).abs() <= 2.0,
            "{start} {middle} {end}"
        );
    }
}

// The views of one dump (`pwl_views`): stat-sim's CDC testbench run by nvc
// with its probabilities piecewise-linear (examples/svcd/statsim-cdc.svcd,
// nvc 7f347ba3d, stat-sim b09e428: segments, manifest and schema of the
// store, without the run's ident).  The flop's q.p1 as a voltage and as
// logic, d.p1 and clk.p1 as logic: their edges where the ramps cross 30 %
// and 70 %.
#[cfg(all(not(windows), not(target_arch = "wasm32")))]
fn statsim_cdc(rows: &[(&str, crate::displayed_item::AnalogView)]) -> SystemState {
    let mut msgs = vec![Message::AddVariables(
        rows.iter()
            .map(|(name, _)| VariableRef::from_hierarchy_string(&format!("statsim_cdc_tb.{name}")))
            .collect(),
    )];
    for (i, (_, view)) in rows.iter().enumerate() {
        msgs.push(Message::SetAnalogView(
            MessageTarget::Explicit(VisibleItemIndex(i)),
            *view,
        ));
    }
    msgs.push(Message::AddTimeLine(None));
    store_state("examples/svcd/statsim-cdc.svcd", msgs)
}

#[cfg(all(not(windows), not(target_arch = "wasm32")))]
snapshot_ui! {pwl_view_logic, || {
    use crate::displayed_item::AnalogView::{Logic, Voltage};
    statsim_cdc(&[("q.p1", Voltage), ("q.p1", Logic), ("d.p1", Logic), ("clk.p1", Logic)])
}}

// The stat-sim view of q, d and clk: p1 filled from the bottom, px above
// it, the line at p1 + px/2, the spans where the data is not stable (a
// ramp, or px not 0: the setup violation's invalid capture on q) shaded;
// with clk.p1 in the logic view (a clock by name), its rising edges at
// which a record is not stable marked red: q at 3 ns (invalid) and 8 ns,
// d at 8 ns (it steps with the clock), none on clk's own record
#[cfg(all(not(windows), not(target_arch = "wasm32")))]
snapshot_ui! {pwl_view_statsim, || {
    use crate::displayed_item::AnalogView::{Logic, StatSim};
    statsim_cdc(&[("q.p0", StatSim), ("d.p0", StatSim), ("clk.p0", StatSim), ("clk.p1", Logic)])
}}

// The spectrum pane: a record of examples/spectrum.vcd (8 lines in two sets,
// h 20 dB above v, a tone that moves a line either side of the carrier from
// one 2 ns event to the next; a packet on 2.402 GHz at 10 ns, one on 2.426
// GHz at 40 ns), at the cursor: stems in dBm about the carrier
snapshot_ui_with_file_and_msgs! {spectrum_at_cursor, "examples/spectrum.vcd", [
    Message::AddVariables(vec![VariableRef::from_hierarchy_string("top.pin.freq")]),
    Message::SpectrumAdd(Some(ScopeRef::from_strs(&["top", "pin"]))),
    Message::CursorSet(BigInt::from(13)),
]}

// ... with marks: A on the peak line, B near the line 1 MHz above it (it
// takes that line), and what lies between them: 1 MHz, -30 dB
snapshot_ui_with_file_and_msgs! {spectrum_marks, "examples/spectrum.vcd", [
    Message::AddVariables(vec![VariableRef::from_hierarchy_string("top.pin.freq")]),
    Message::SpectrumAdd(Some(ScopeRef::from_strs(&["top", "pin"]))),
    Message::CursorSet(BigInt::from(13)),
    Message::SpectrumSetMark(0, Some(crate::spectrum::SpectrumMark { hz: 2.4015e9, series: None })),
    Message::SpectrumSetMark(1, Some(crate::spectrum::SpectrumMark { hz: 2.4026e9, series: None })),
]}

// ... each set on its own
snapshot_ui_with_file_and_msgs! {spectrum_at_cursor_each_set, "examples/spectrum.vcd",
    (|state: &mut SystemState| state.user.spectrum.split = true), [
    Message::SpectrumAdd(Some(ScopeRef::from_strs(&["top", "pin"]))),
    Message::CursorSet(BigInt::from(41)),
]}

// ... and the waterfall of the whole run: the two packets, the tone moving
// from event to event, nothing between them
snapshot_ui_with_file_and_msgs! {spectrum_waterfall, "examples/spectrum.vcd", [
    Message::AddVariables(vec![VariableRef::from_hierarchy_string("top.pin.freq")]),
    Message::SpectrumAdd(Some(ScopeRef::from_strs(&["top", "pin"]))),
    Message::SpectrumSetMode(crate::spectrum::SpectrumMode::Waterfall),
    Message::CursorSet(BigInt::from(44)),
]}

// A power row: the record's total power over time in dBm, filled where
// something is on the net, nothing between the packets; its value at the
// cursor in dBm
snapshot_ui_with_file_and_msgs! {spectrum_power_row, "examples/spectrum.vcd", [
    Message::AddVariables(vec![VariableRef::from_hierarchy_string("top.pin.freq")]),
    Message::SpectrumPowerRow(ScopeRef::from_strs(&["top", "pin"])),
    Message::CursorSet(BigInt::from(44)),
]}

// The spectrum pane is kept in the state file: a waterfall with its range
// and a power row, saved and loaded into a Surfer that has just opened the
// file, come back as they were
snapshot_ui!(spectrum_saved_and_loaded, || {
    let save_file = Utf8PathBuf::from_path_buf(
        env::temp_dir().join(format!("spectrum_saved_and_loaded.{STATE_FILE_EXTENSION}")),
    )
    .unwrap();
    let open = || {
        let mut state = SystemState::new_default_config()
            .unwrap()
            .with_params(StartupParams {
                waves: Some(WaveSource::File(
                    get_project_root()
                        .unwrap()
                        .join("examples/spectrum.vcd")
                        .try_into()
                        .unwrap(),
                )),
                ..Default::default()
            });
        wait_for_waves_fully_loaded(&mut state, 10);
        state
    };
    let pin = ScopeRef::from_strs(&["top", "pin"]);

    let mut state = open();
    for msg in [
        Message::SetMenuVisible(false),
        Message::SetSidePanelVisible(false),
        Message::SetToolbarVisible(false),
        Message::SetOverviewVisible(false),
        Message::SpectrumPowerRow(pin.clone()),
        Message::SpectrumAdd(Some(pin.clone())),
        Message::SpectrumSetMode(crate::spectrum::SpectrumMode::Waterfall),
        Message::CursorSet(BigInt::from(44)),
    ] {
        state.update(msg);
    }
    state.user.spectrum.range_db = 40.0;
    state.user.spectrum.scale = crate::spectrum::PowerScale::Db;
    wait_for_waves_fully_loaded(&mut state, 10);
    let saved = state.user.spectrum.clone();
    state.update(Message::SaveStateFile(Some(save_file.clone())));

    let mut state = open();
    assert!(!state.user.spectrum.open);
    state.update(Message::LoadStateFile(Some(save_file.clone())));
    handle_messages_until(
        &mut state,
        |msg| matches!(&msg, Message::SignalsLoaded(..)),
        10,
    );
    wait_for_waves_fully_loaded(&mut state, 10);
    std::fs::remove_file(save_file).unwrap();

    assert_eq!(state.user.spectrum, saved);
    state
});

// Frequency tables: SPICE results in the spectrum pane, no waveform open.
// The examples are the same circuits in Xyce and VACASK (examples/spice).
fn spice_example(path: &str) -> String {
    get_project_root()
        .unwrap()
        .join("examples/spice")
        .join(path)
        .to_string_lossy()
        .to_string()
}

fn column(table: &str, column: &str) -> Message {
    Message::SpectrumColumnAdd {
        table: spice_example(table),
        column: column.to_string(),
        plot: None,
    }
}

fn tables_only(msgs: Vec<Message>) -> SystemState {
    let mut state = SystemState::new_default_config()
        .unwrap()
        .with_params(StartupParams::default());
    state.update(Message::SetMenuVisible(false));
    state.update(Message::SetToolbarVisible(false));
    state.update(Message::SetSidePanelVisible(false));
    for msg in msgs {
        state.update(msg);
    }
    state.user.spectrum.scale = crate::spectrum::PowerScale::Db;
    state
}

// The RC low-pass's AC response, Xyce's raw file and VACASK's: one curve on
// the other, flat to 159 kHz, then 20 dB a decade
snapshot_ui!(spectrum_tables_bode, || {
    tables_only(vec![
        column("xyce/rc_ac.raw", "OUT"),
        column("vacask/ac1.raw", "out"),
        Message::SpectrumSetLogF(true),
    ])
});

// ... marked a decade apart above the corner: close to -20 dB a decade
// (B on the sweep's last point)
snapshot_ui!(spectrum_tables_bode_marks, || {
    tables_only(vec![
        column("xyce/rc_ac.raw", "OUT"),
        Message::SpectrumSetLogF(true),
        Message::SpectrumSetMark(
            0,
            Some(crate::spectrum::SpectrumMark {
                hz: 1e6,
                series: None,
            }),
        ),
        Message::SpectrumSetMark(
            1,
            Some(crate::spectrum::SpectrumMark {
                hz: 10e6,
                series: None,
            }),
        ),
    ])
});

// ... its phase, 0 to -90°, -45° at 159 kHz (Xyce's .FD.prn as well)
snapshot_ui!(spectrum_tables_phase, || {
    tables_only(vec![
        column("xyce/rc_ac.cir.FD.prn", "V(OUT)"),
        column("vacask/ac1.raw", "out"),
        Message::SpectrumSetLogF(true),
        Message::SpectrumSetY(crate::spectrum::YAxis::Phase),
    ])
});

// ... as a Bode plot: the gain above, the phase below on the same
// frequency axis; mark A at the corner reads -3 dB and -45° together
snapshot_ui!(spectrum_tables_bode_view, || {
    tables_only(vec![
        column("xyce/rc_ac.raw", "OUT"),
        column("vacask/ac1.raw", "out"),
        Message::SpectrumSetY(crate::spectrum::YAxis::Bode),
        Message::SpectrumSetMark(
            0,
            Some(crate::spectrum::SpectrumMark {
                hz: 159.155e3,
                series: None,
            }),
        ),
    ])
});

// A loop gain measured across an injection source, -V(o)/V(f) of
// vacask/loop.sim (poles at 1 kHz, 1 MHz, 10 MHz), with its margins: 0 dB
// at 784 kHz with 47.5° of phase margin, -180° at 3.16 MHz with 20.8 dB
// of gain margin
snapshot_ui!(spectrum_tables_loop_gain, || {
    tables_only(vec![
        Message::SpectrumRatioAdd {
            table: spice_example("vacask/loop1.raw"),
            num: "o".to_string(),
            den: "f".to_string(),
            negate: true,
            plot: None,
        },
        Message::SpectrumSetMargins(true),
    ])
});

// A switching converter's loop gain: VACASK's demo/buck/loop.sim (a
// 200 kHz buck with a type-III compensator and an injection source),
// PSS + time-domain PAC, the ratio of the sideband columns out;0 and x;0:
// 0 dB at 18.4 kHz with 74° of phase margin, the phase never at -180°
snapshot_ui!(spectrum_tables_buck_loop_gain, || {
    tables_only(vec![
        Message::SpectrumRatioAdd {
            table: spice_example("vacask/buck_loop_pac1.raw"),
            num: "out[0]".to_string(),
            den: "x[0]".to_string(),
            negate: true,
            plot: None,
        },
        Message::SpectrumSetMargins(true),
    ])
});

// The diode clipper's harmonic balance: the lines of its output, Xyce's
// two-sided .HB.FD.prn folded to VACASK's one side
snapshot_ui!(spectrum_tables_hb, || {
    tables_only(vec![
        column("xyce/diode_hb.cir.HB.FD.prn", "V(OUT)"),
        column("vacask/hb1.raw", "cout"),
    ])
});

// The 1 kΩ's noise at the output, V²/Hz in dB (4kTR = -168 dB, rolled
// off by the capacitor)
snapshot_ui!(spectrum_tables_noise, || {
    let mut state = tables_only(vec![
        column("xyce/rc_noise.cir.NOISE.prn", "ONOISE"),
        column("vacask/noise1.raw", "onoise"),
        Message::SpectrumSetLogF(true),
    ]);
    state.user.spectrum.range_db = 40.0;
    state
});
