use std::{
    collections::{HashMap, HashSet, VecDeque},
    mem,
};

use camino::Utf8PathBuf;

use crate::{
    CanvasState, StartupParams,
    annotation_list::{AnnotationGroup, DEFAULT_GROUP_NAME},
    clock_highlighting::ClockHighlightType,
    config::{
        ArrowKeyBindings, AutoLoad, FocusHighlight, PrimaryMouseDrag, SurferConfig, TransitionValue,
    },
    data_container::DataContainer,
    dialog::{OpenSiblingStateFileDialog, ReloadWaveformDialog},
    displayed_item_tree::{DisplayedItemTree, VisibleItemIndex},
    frame_buffer::FrameBufferSettings,
    hierarchy::{HierarchyStyle, ParameterDisplayLocation},
    message::Message,
    system_state::SystemState,
    time::{TimeStringFormatting, TimeUnit},
    trace_style::TraceStyle,
    transaction_container::TransactionContainer,
    variable_filter::VariableFilter,
    viewport::Viewport,
    wave_container::{ScopeRef, VariableRef, WaveContainer},
    wave_data::{TimeRange, WaveData, rescale_tick},
    wave_source::{LoadOptions, WaveFormat, WaveSource},
};
use egui::{
    Visuals,
    style::{Selection, WidgetVisuals, Widgets},
};
use epaint::{CornerRadius, Stroke};
use eyre::{Result, WrapErr as _};
use itertools::Itertools;
use serde::{Deserialize, Serialize};
use surfer_translation_types::Translator;
use surver::SurverFileInfo;
use tracing::{error, info, trace, warn};

/// The parts of the program state that need to be serialized when loading/saving state
#[derive(Serialize, Deserialize)]
#[serde(default)]
pub struct UserState {
    #[serde(skip)]
    pub config: SurferConfig,

    /// Overrides for the config show_* fields.
    ///
    /// Defaults to `config.show_*` if not present
    pub(crate) show_hierarchy: Option<bool>,
    pub(crate) show_menu: Option<bool>,
    pub(crate) show_ticks: Option<bool>,
    pub(crate) show_toolbar: Option<bool>,
    pub(crate) show_tooltip: Option<bool>,
    pub(crate) show_scope_tooltip: Option<bool>,
    pub(crate) show_default_timeline: Option<bool>,
    pub(crate) show_overview: Option<bool>,
    pub(crate) show_statusbar: Option<bool>,
    pub(crate) align_names_right: Option<bool>,
    pub(crate) show_variable_indices: Option<bool>,
    pub(crate) show_variable_direction: Option<bool>,
    pub(crate) show_empty_scopes: Option<bool>,
    pub(crate) show_hierarchy_icons: Option<bool>,
    pub(crate) show_parameters_in_scopes: Option<bool>,
    #[serde(default)]
    pub(crate) parameter_display_location: Option<ParameterDisplayLocation>,
    #[serde(default)]
    pub(crate) fill_high_values: Option<bool>,
    #[serde(default)]
    pub(crate) primary_button_drag_behavior: Option<PrimaryMouseDrag>,
    #[serde(default)]
    pub(crate) arrow_key_bindings: Option<ArrowKeyBindings>,
    #[serde(default)]
    pub(crate) clock_highlight_type: Option<ClockHighlightType>,
    #[serde(default)]
    pub(crate) hierarchy_style: Option<HierarchyStyle>,
    #[serde(default)]
    pub(crate) autoload_sibling_state_files: Option<AutoLoad>,
    #[serde(default)]
    pub(crate) autoreload_files: Option<AutoLoad>,
    /// Overrides `live_session_restore` ("don't ask again")
    #[serde(default)]
    pub(crate) live_session_restore: Option<AutoLoad>,

    /// The spectrum pane: whether it is open, the spectra it shows and how
    #[serde(default)]
    pub(crate) spectrum: crate::spectrum::SpectrumPane,

    pub(crate) waves: Option<WaveData>,
    pub(crate) drag_started: bool,
    pub(crate) drag_source_idx: Option<VisibleItemIndex>,
    pub(crate) drag_target_idx: Option<crate::displayed_item_tree::TargetPosition>,

    pub(crate) previous_waves: Option<WaveData>,

    /// Count argument for movements
    pub(crate) count: Option<String>,

    // Vector of translators which have failed at the `translates` function for a variable.
    pub(crate) blacklisted_translators: HashSet<(VariableRef, String)>,

    pub(crate) show_about: bool,
    pub(crate) show_keys: bool,
    pub(crate) show_gestures: bool,
    pub(crate) show_quick_start: bool,
    pub(crate) show_license: bool,
    pub(crate) show_performance: bool,
    pub(crate) show_logs: bool,
    pub(crate) show_cursor_window: bool,
    #[serde(default)]
    pub(crate) frame_buffer: FrameBufferSettings,
    pub(crate) wanted_timeunit: TimeUnit,
    pub(crate) time_string_format: Option<TimeStringFormatting>,
    pub(crate) show_url_entry: bool,
    /// Show a confirmation dialog asking the user for confirmation
    /// that surfer should reload changed files from disk.
    #[serde(skip, default)]
    pub(crate) show_reload_suggestion: Option<ReloadWaveformDialog>,
    #[serde(skip, default)]
    pub(crate) show_open_sibling_state_file_suggestion: Option<OpenSiblingStateFileDialog>,
    /// Unused, but kept for backward compatibility with old state files.
    pub(crate) variable_name_filter_focused: bool,
    pub(crate) variable_filter: VariableFilter,
    //Sidepanel width
    pub(crate) sidepanel_width: Option<f32>,
    /// UI zoom factor if set by the user
    pub(crate) ui_zoom_factor: Option<f32>,
    #[serde(default)]
    pub(crate) animation_enabled: Option<bool>,
    #[serde(skip, default)]
    pub(crate) use_dinotrace_style: Option<bool>,
    #[serde(default)]
    pub(crate) trace_style: Option<TraceStyle>,
    #[serde(skip, default)]
    pub(crate) show_server_file_window: bool,
    #[serde(skip, default)]
    pub(crate) selected_server_file_index: Option<usize>,
    #[serde(skip, default)]
    pub(crate) surver_file_infos: Option<Vec<SurverFileInfo>>,
    #[serde(skip, default)]
    pub(crate) surver_url: Option<String>,
    #[serde(default)]
    pub(crate) transition_value: Option<TransitionValue>,
    #[serde(default)]
    pub(crate) toolbar_group_enabled: HashMap<String, Option<bool>>,
    #[serde(default)]
    pub(crate) toolbar_group_rows: Vec<Vec<String>>,
    #[serde(default)]
    pub(crate) draw_vector_unknowns_as_line: Option<bool>,
    #[serde(default)]
    pub(crate) focus_highlight: Option<FocusHighlight>,

    // Path of last saved-to state file
    // Do not serialize as this causes a few issues and doesn't help:
    // - We need to set it on load of a state anyways since the file could have been renamed
    // - Bad interoperatility story between native and wasm builds
    // - Sequencing issue in serialization, due to us having to run that async
    #[serde(skip)]
    pub state_file: Option<Utf8PathBuf>,

    pub(crate) show_annotation_list: bool,
    #[serde(default)]
    pub(crate) enable_time_offset: Option<bool>,
}

// Impl needed since for loading we need to put State into a Message
// Snip out the actual contents to not completely spam the terminal
impl std::fmt::Debug for UserState {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "SharedState {{ <snipped> }}")
    }
}

impl UserState {
    pub fn new(force_default_config: bool) -> Result<UserState> {
        let config = SurferConfig::new(force_default_config)
            .with_context(|| "Failed to load config file")?;

        Ok(UserState {
            config,
            ..Default::default()
        })
    }
}

impl Default for UserState {
    fn default() -> Self {
        Self {
            config: SurferConfig::default(),
            spectrum: crate::spectrum::SpectrumPane::default(),
            show_hierarchy: None,
            show_menu: None,
            show_ticks: None,
            show_toolbar: None,
            show_tooltip: None,
            show_scope_tooltip: None,
            show_default_timeline: None,
            show_overview: None,
            show_statusbar: None,
            align_names_right: None,
            show_variable_indices: None,
            show_variable_direction: None,
            show_empty_scopes: None,
            show_hierarchy_icons: None,
            show_parameters_in_scopes: None,
            parameter_display_location: None,
            fill_high_values: None,
            primary_button_drag_behavior: None,
            arrow_key_bindings: None,
            clock_highlight_type: None,
            hierarchy_style: None,
            autoload_sibling_state_files: None,
            autoreload_files: None,
            live_session_restore: None,
            enable_time_offset: None,
            waves: None,
            drag_started: false,
            drag_source_idx: None,
            drag_target_idx: None,
            previous_waves: None,
            count: None,
            blacklisted_translators: HashSet::new(),
            show_about: false,
            show_keys: false,
            show_gestures: false,
            show_quick_start: false,
            show_license: false,
            show_performance: false,
            show_logs: false,
            show_cursor_window: false,
            frame_buffer: FrameBufferSettings::default(),
            wanted_timeunit: TimeUnit::None,
            time_string_format: None,
            show_url_entry: false,
            show_reload_suggestion: None,
            show_open_sibling_state_file_suggestion: None,
            variable_name_filter_focused: false,
            variable_filter: VariableFilter::new(),
            sidepanel_width: None,
            ui_zoom_factor: None,
            state_file: None,
            animation_enabled: None,
            use_dinotrace_style: None,
            trace_style: None,
            selected_server_file_index: None,
            show_server_file_window: false,
            surver_file_infos: None,
            surver_url: None,
            transition_value: None,
            show_annotation_list: false,
            toolbar_group_enabled: HashMap::new(),
            toolbar_group_rows: Vec::new(),
            draw_vector_unknowns_as_line: None,
            focus_highlight: None,
        }
    }
}

impl SystemState {
    pub fn with_params(mut self, args: StartupParams) -> Self {
        self.user.previous_waves = self.user.waves;
        self.user.waves = None;
        // (nothing to load: no file, state file, commands or WCP client)
        #[cfg(all(not(windows), not(target_arch = "wasm32")))]
        let no_file = args.waves.is_none()
            && args.wcp_initiate.is_none()
            && args.startup_commands.is_empty()
            && self.user.state_file.is_none()
            && self.user.previous_waves.is_none();

        // we turn the waveform argument and any startup command file into batch commands
        self.batch_messages = VecDeque::new();

        match args.waves {
            Some(WaveSource::Url(url)) => {
                self.add_batch_message(Message::LoadWaveformFileFromUrl(url, LoadOptions::KeepAll));
            }
            Some(WaveSource::File(file)) => {
                self.add_batch_message(Message::LoadFile(file, LoadOptions::KeepAll));
            }
            Some(WaveSource::Data) => error!("Attempted to load data at startup"),
            Some(WaveSource::Cxxrtl(url)) => {
                self.add_batch_message(Message::SetupCxxrtl(url));
            }
            Some(WaveSource::DragAndDrop(_)) => {
                error!("Attempted to load from drag and drop at startup (how?)");
            }
            None => {}
        }

        if let Some(port) = args.wcp_initiate {
            let addr = format!("127.0.0.1:{port}");
            self.add_batch_message(Message::StartWcpServer {
                address: Some(addr),
                initiate: true,
            });
        }

        self.add_batch_commands(args.startup_commands);

        // (old live session records go; with no file, a live run an
        // earlier Surfer had on screen is offered)
        #[cfg(all(not(windows), not(target_arch = "wasm32")))]
        self.live_session_startup(no_file);

        self
    }

    pub fn wcp(&mut self) {
        self.handle_wcp_commands();
    }

    pub(crate) fn get_scope(&mut self, scope: &ScopeRef, recursive: bool) -> Vec<VariableRef> {
        let Some(waves) = self.user.waves.as_mut() else {
            return vec![];
        };

        let wave_cont = waves.inner.as_waves().unwrap();

        let children = wave_cont.child_scopes(scope);
        let mut variables = wave_cont
            .variables_in_scope(scope)
            .iter()
            .sorted_by(|a, b| numeric_sort::cmp(&a.name, &b.name))
            .cloned()
            .collect_vec();

        if recursive && let Ok(children) = children {
            for child in children {
                variables.append(&mut self.get_scope(&child, true));
            }
        }

        variables
    }

    pub(crate) fn on_waves_loaded(
        &mut self,
        filename: WaveSource,
        format: WaveFormat,
        new_waves: Box<WaveContainer>,
        load_options: LoadOptions,
    ) {
        let filename_for_title = filename.clone();
        info!("{format} file loaded");
        // (a store's live run is kept or replaced by its own load)
        #[cfg(all(not(windows), not(target_arch = "wasm32")))]
        if format != WaveFormat::Svcd {
            self.svcd_live_drop();
        }
        let viewport = Viewport::new();
        let viewports = [viewport].to_vec();

        for translator in self.translators.all_translators() {
            translator.set_wave_source(Some(filename.into_translation_type()));
        }

        let ((new_wave, load_commands), is_reload) =
            if load_options != LoadOptions::Clear && self.user.waves.is_some() {
                (
                    self.user.waves.take().unwrap().update_with_waves(
                        new_waves,
                        filename,
                        format,
                        &self.translators,
                        load_options == LoadOptions::KeepAll,
                    ),
                    true,
                )
            } else if let Some(old) = self.user.previous_waves.take() {
                (
                    old.update_with_waves(
                        new_waves,
                        filename,
                        format,
                        &self.translators,
                        load_options == LoadOptions::KeepAll,
                    ),
                    true,
                )
            } else {
                (
                    (
                        WaveData {
                            inner: DataContainer::Waves(*new_waves),
                            source: filename,
                            format,
                            active_scope: None,
                            items_tree: DisplayedItemTree::default(),
                            displayed_items: HashMap::new(),
                            viewports,
                            cursor: None,
                            markers: HashMap::new(),
                            annotations: Vec::new(),
                            selected_annotation: None,
                            annotation_counter: 0,
                            last_active_viewport_idx: 0,
                            annotation_menu_pos: None,
                            annotation_menu_time: None,
                            focused_item: None,
                            focused_transaction: (None, None),
                            default_variable_name_type: self.user.config.default_variable_name_type,
                            display_variable_indices: self.show_variable_indices(),
                            scroll_offset: 0.,
                            drawing_infos: vec![],
                            drawing_infos_signature: None,
                            total_height: 0.,
                            display_item_ref_counter: 0,
                            old_max_timestamp: None,
                            graphics: HashMap::new(),
                            view_exp: None,
                            cache_generation: 0,
                            signal_generation: 0,
                            inflight_caches: HashMap::new(),
                            annotation_groups: vec![],
                            annotation_list_visible: false,
                            cached_time_range: TimeRange::default(),
                            spectrum_cache: crate::spectrum::HistoryCache::default(),
                        },
                        None,
                    ),
                    false,
                )
            };

        if let Some(cmd) = load_commands {
            self.load_variables(cmd);
        }
        self.invalidate_draw_commands();

        // Get enable_time_offset before modifying self.user.waves
        let enable_time_offset = self.enable_time_offset();
        self.user.waves = Some(new_wave);

        // Refresh time offset cache after loading waves
        if let Some(waves) = &mut self.user.waves {
            waves.refresh_time_range(enable_time_offset);

            // Update window title with waveform name
            let title = waves.window_title();
            if let Some(ctx) = self.context.as_ref() {
                ctx.send_viewport_cmd(egui::ViewportCommand::Title(title.clone()));
            }
            // eframe's web backend doesn't act on ViewportCommand::Title, so the browser
            // tab title has to be set directly via web_sys.
            #[cfg(target_arch = "wasm32")]
            if let Some(document) = web_sys::window().and_then(|w| w.document()) {
                document.set_title(&title);
            }
        }

        self.record_file_history(&filename_for_title);

        if !is_reload && let Some(waves) = &mut self.user.waves {
            // Set time unit
            self.user.wanted_timeunit = waves.inner.metadata().timescale.unit;

            let ungrouped = AnnotationGroup {
                name: String::from(DEFAULT_GROUP_NAME),
                cycle_counter: 0,
                annotations: Vec::new(),
            };

            waves.annotation_groups.push(ungrouped);

            // Possibly open state file load dialog
            if waves.source.sibling_state_file().is_some() {
                self.update(Message::SuggestOpenSiblingStateFile);
            }
        }
    }

    pub(crate) fn on_transaction_streams_loaded(
        &mut self,
        filename: WaveSource,
        format: WaveFormat,
        new_ftr: TransactionContainer,
        _loaded_options: LoadOptions,
    ) {
        info!("Transaction streams are loaded.");
        // (not a store: the live run on screen so far is let go)
        #[cfg(all(not(windows), not(target_arch = "wasm32")))]
        self.svcd_live_drop();
        self.record_file_history(&filename);

        let viewport = Viewport::new();
        let viewports = [viewport].to_vec();

        let mut new_transaction_streams = WaveData {
            inner: DataContainer::Transactions(new_ftr),
            source: filename,
            format,
            active_scope: None,
            items_tree: DisplayedItemTree::default(),
            displayed_items: HashMap::new(),
            viewports,
            cursor: None,
            markers: HashMap::new(),
            annotations: Vec::new(),
            selected_annotation: None,
            annotation_counter: 1,
            last_active_viewport_idx: 0,
            annotation_menu_pos: None,
            annotation_menu_time: None,
            focused_item: None,
            focused_transaction: (None, None),
            default_variable_name_type: self.user.config.default_variable_name_type,
            display_variable_indices: self.show_variable_indices(),
            scroll_offset: 0.,
            drawing_infos: vec![],
            drawing_infos_signature: None,
            total_height: 0.,
            display_item_ref_counter: 0,
            old_max_timestamp: None,
            graphics: HashMap::new(),
            view_exp: None,
            cache_generation: 0,
            signal_generation: 0,
            inflight_caches: HashMap::new(),
            annotation_groups: vec![],
            annotation_list_visible: false,
            cached_time_range: TimeRange::default(),
            spectrum_cache: crate::spectrum::HistoryCache::default(),
        };

        let enable_time_offset = self.enable_time_offset();
        new_transaction_streams.refresh_time_range(enable_time_offset);

        self.invalidate_draw_commands();

        self.user.config.theme.alt_frequency = 0;
        self.user.wanted_timeunit = new_transaction_streams.inner.metadata().timescale.unit;
        self.user.waves = Some(new_transaction_streams);
    }

    fn record_file_history(&mut self, source: &WaveSource) {
        if let Some(path) = source.path() {
            self.file_history.add(path);
        }
    }

    #[cfg(test)]
    pub(crate) fn handle_async_messages(&mut self) {
        let mut msgs = vec![];
        loop {
            match self.channels.msg_receiver.try_recv() {
                Ok(msg) => msgs.push(msg),
                Err(std::sync::mpsc::TryRecvError::Empty) => break,
                Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                    trace!("Message sender disconnected");
                    break;
                }
            }
        }

        while let Some(msg) = msgs.pop() {
            self.update(msg);
        }
    }

    pub(crate) fn push_async_messages(&mut self, msgs: &mut Vec<Message>) {
        loop {
            match self.channels.msg_receiver.try_recv() {
                Ok(msg) => msgs.push(msg),
                Err(std::sync::mpsc::TryRecvError::Empty) => break,
                Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                    trace!("Message sender disconnected");
                    break;
                }
            }
        }
    }

    pub fn get_visuals(&self) -> Visuals {
        let widget_style = WidgetVisuals {
            bg_fill: self.user.config.theme.secondary_ui_color.background,
            fg_stroke: Stroke {
                color: self.user.config.theme.secondary_ui_color.foreground,
                width: 1.0,
            },
            weak_bg_fill: self.user.config.theme.secondary_ui_color.background,
            bg_stroke: Stroke {
                color: self.user.config.theme.border_color,
                width: 1.0,
            },
            corner_radius: CornerRadius::same(2),
            expansion: 0.0,
        };

        Visuals {
            override_text_color: Some(self.user.config.theme.foreground),
            extreme_bg_color: self.user.config.theme.secondary_ui_color.background,
            panel_fill: self.user.config.theme.secondary_ui_color.background,
            window_fill: self.user.config.theme.primary_ui_color.background,
            window_stroke: Stroke {
                width: 1.0,
                color: self.user.config.theme.border_color,
            },
            selection: Selection {
                bg_fill: self.user.config.theme.selected_elements_colors.background,
                stroke: Stroke {
                    color: self.user.config.theme.selected_elements_colors.foreground,
                    width: 1.0,
                },
            },
            widgets: Widgets {
                noninteractive: widget_style,
                inactive: widget_style,
                hovered: widget_style,
                active: widget_style,
                open: widget_style,
            },
            ..Visuals::dark()
        }
    }

    pub(crate) fn load_state(
        &mut self,
        mut loaded_state: Box<UserState>,
        path: Option<Utf8PathBuf>,
    ) {
        // first swap everything, fix special cases afterwards
        mem::swap(&mut self.user, &mut loaded_state);

        // swap back waves for inner, source, format since we want to keep the file
        // fix up all wave references from paths if a wave is loaded
        mem::swap(&mut loaded_state.waves, &mut self.user.waves);
        // The ticks of the state loaded (cursor, markers, annotations) are
        // in the unit it was saved in, which need not be the unit of the
        // waves on screen: a store has a finer view unit once a segment in
        // a finer unit has arrived.
        if let (Some(waves), Some(saved)) = (&self.user.waves, &mut loaded_state.waves)
            && waves.view_exp != saved.view_exp
        {
            let file = waves
                .inner
                .as_waves()
                .and_then(WaveContainer::file_tick_exp);
            let (here, there) = (waves.view_exp, saved.view_exp);
            if waves.inner.body_loaded() {
                // (the unit on screen is that of the waves: the state's
                // ticks come to it)
                if let (Some(from), Some(to)) = (there.or(file), here.or(file)) {
                    saved.rescale_time(from, to);
                }
            } else {
                // (the waves have not said yet what unit they have: what is
                // here goes to the state's unit, and the body, when it
                // comes, brings all of it to its own)
                if let (Some(from), Some(to)) = (here.or(file), there.or(file)) {
                    self.rescale_time(from, to);
                }
                if let Some(waves) = &mut self.user.waves {
                    waves.view_exp = there;
                }
            }
        }
        let load_commands = if let (Some(waves), Some(new_waves)) =
            (&mut self.user.waves, &mut loaded_state.waves)
        {
            mem::swap(&mut waves.active_scope, &mut new_waves.active_scope);
            let items = std::mem::take(&mut new_waves.displayed_items);
            let items_tree = std::mem::take(&mut new_waves.items_tree);
            let load_commands = waves.update_with_items(&items, items_tree, &self.translators);

            mem::swap(&mut waves.viewports, &mut new_waves.viewports);
            mem::swap(&mut waves.cursor, &mut new_waves.cursor);
            mem::swap(&mut waves.markers, &mut new_waves.markers);
            mem::swap(&mut waves.focused_item, &mut new_waves.focused_item);

            mem::swap(&mut waves.annotations, &mut new_waves.annotations);
            //load annotations
            mem::swap(
                &mut waves.annotation_groups,
                &mut new_waves.annotation_groups,
            );
            mem::swap(
                &mut waves.annotation_list_visible,
                &mut new_waves.annotation_list_visible,
            );
            mem::swap(
                &mut waves.annotation_counter,
                &mut new_waves.annotation_counter,
            );
            mem::swap(
                &mut waves.selected_annotation,
                &mut new_waves.selected_annotation,
            );
            waves.default_variable_name_type = new_waves.default_variable_name_type;
            waves.scroll_offset = new_waves.scroll_offset;
            load_commands
        } else {
            None
        };
        if let Some(load_commands) = load_commands {
            self.load_variables(load_commands);
        }
        // the spectra the state shows draw from every line of their records
        if let Some(waves) = &self.user.waves {
            let vars = crate::spectrum::shown_variables(waves, &self.user.spectrum);
            if !vars.is_empty() {
                self.update(Message::LoadVariables(vars));
            }
        }

        // reset drag to avoid confusion
        self.user.drag_started = false;
        self.user.drag_source_idx = None;
        self.user.drag_target_idx = None;

        // reset previous_waves & count to prevent unintuitive state here
        self.user.previous_waves = None;
        self.user.count = None;

        // use just loaded path since path is not part of the export as it might have changed anyways
        self.user.state_file = path;

        let enable_time_offset = self.enable_time_offset();
        self.invalidate_draw_commands();
        if let Some(waves) = &mut self.user.waves {
            waves.refresh_time_range(enable_time_offset);
            waves.update_viewports();
        }
    }

    /// Every tick kept outside the wave container, from counts of
    /// `10^old_exp` s to counts of `10^new_exp` s: multiplied when the new
    /// unit is the finer one, else divided and rounded down.  That is what
    /// `WaveData::rescale_time` has (cursor, markers, annotations, graphics,
    /// the end of the run as it was), the markers and annotations of the
    /// undo and redo steps, and the time a mouse gesture began at.
    /// Viewports are relative to the time range and need nothing.
    ///
    /// The unit of the time table has changed: a Super-VCD store being
    /// followed got a segment in a finer unit, or what was saved is applied
    /// to a store that has another view unit by now.
    pub fn rescale_time(&mut self, old_exp: i32, new_exp: i32) {
        if old_exp == new_exp {
            return;
        }
        if let Some(waves) = &mut self.user.waves {
            waves.rescale_time(old_exp, new_exp);
        }
        for step in self.undo_stack.iter_mut().chain(&mut self.redo_stack) {
            for tick in step.markers.values_mut() {
                rescale_tick(tick, old_exp, new_exp);
            }
            for annotation in &mut step.annotations {
                annotation.rescale_time(old_exp, new_exp);
            }
        }
        if let Some(tick) = &mut self.gesture_start_time {
            rescale_tick(tick, old_exp, new_exp);
        }
        self.invalidate_draw_commands();
    }

    /// The exponents to take ticks saved with `saved` (`WaveData::view_exp`
    /// as it was then) to the ticks of the waves on screen: (from, to).
    /// None: they are the same, or one of them is of a timescale that is
    /// not known.  (For session records, which only native Surfer keeps.)
    #[cfg(all(not(windows), not(target_arch = "wasm32")))]
    pub(crate) fn rescale_from(&self, saved: Option<i32>) -> Option<(i32, i32)> {
        let waves = self.user.waves.as_ref()?;
        if saved == waves.view_exp {
            return None;
        }
        let file = waves
            .inner
            .as_waves()
            .and_then(WaveContainer::file_tick_exp);
        let (from, to) = (saved.or(file)?, waves.view_exp.or(file)?);
        (from != to).then_some((from, to))
    }

    /// Brings every tick kept outside the wave container to the unit its
    /// time table has now, if that is not the unit they are in
    /// (`WaveData::view_exp`): after the body of a waveform has come in (a
    /// state from a file or from the waves shown before is applied to it),
    /// and after a store was followed into another view unit.  Says whether
    /// the unit changed.  The time range is to be refreshed after it.
    pub(crate) fn sync_view_unit(&mut self) -> bool {
        let Some(waves) = self.user.waves.as_ref() else {
            return false;
        };
        let Some(container) = waves.inner.as_waves() else {
            return false;
        };
        if !container.body_loaded() {
            return false;
        }
        let now = container.view_exp();
        if waves.view_exp == now {
            return false;
        }
        let file = container.file_tick_exp();
        let (was, is) = (waves.view_exp.or(file), now.or(file));
        if let (Some(old), Some(new)) = (was, is) {
            self.rescale_time(old, new);
        }
        if let Some(waves) = &mut self.user.waves {
            waves.view_exp = now;
        }
        true
    }

    /// Returns true if the waveform and all requested signals have been loaded.
    /// Used for testing to make sure the GUI is at its final state before taking a
    /// snapshot.
    pub fn waves_fully_loaded(&self) -> bool {
        self.user
            .waves
            .as_ref()
            .is_some_and(|w| w.inner.is_fully_loaded())
    }

    /// Returns true if no analog caches are currently being built, and no
    /// row is waiting for one to be: a cache made from signals that have
    /// been replaced since (a store followed in place) is rebuilt only when a
    /// draw asks for it, so no build in flight does not mean up to date.
    pub fn analog_caches_ready(&self) -> bool {
        self.user
            .waves
            .as_ref()
            .is_none_or(|w| w.inflight_caches.is_empty() && w.analog_caches_current())
    }

    /// Returns the current canvas state
    pub(crate) fn current_canvas_state(waves: &WaveData, message: String) -> CanvasState {
        CanvasState {
            message,
            focused_item: waves.focused_item,
            focused_transaction: waves.focused_transaction.clone(),
            items_tree: waves.items_tree.clone(),
            displayed_items: waves.displayed_items.clone(),
            markers: waves.markers.clone(),
            annotations: waves.annotations.clone(),
            annotation_group: waves.annotation_groups.clone(),
            annotation_list: waves.annotation_list_visible,
            selected_annotation: waves.selected_annotation,
            annotation_counter: waves.annotation_counter,
        }
    }

    /// Push the current canvas state to the undo stack
    pub(crate) fn save_current_canvas(&mut self, message: String) {
        if let Some(waves) = &self.user.waves {
            self.undo_stack
                .push(SystemState::current_canvas_state(waves, message));

            if self.undo_stack.len() > self.user.config.undo_stack_size {
                self.undo_stack.remove(0);
            }
            self.redo_stack.clear();
        }
    }

    #[cfg(not(target_arch = "wasm32"))]
    pub(crate) fn start_wcp_server(&mut self, address: Option<String>, initiate: bool) {
        use wcp::wcp_server::WcpServer;

        use crate::wcp;

        if self.wcp_server_thread.as_ref().is_some()
            || self
                .wcp_running_signal
                .load(std::sync::atomic::Ordering::Relaxed)
        {
            warn!("WCP HTTP server is already running");
            return;
        }
        // TODO: Consider an unbounded channel?
        let (wcp_s2c_sender, wcp_s2c_receiver) = tokio::sync::mpsc::channel(100);
        let (wcp_c2s_sender, wcp_c2s_receiver) = tokio::sync::mpsc::channel(100);

        self.channels.wcp_c2s_receiver = Some(wcp_c2s_receiver);
        self.channels.wcp_s2c_sender = Some(wcp_s2c_sender);
        let stop_signal_copy = self.wcp_stop_signal.clone();
        stop_signal_copy.store(false, std::sync::atomic::Ordering::Relaxed);
        let running_signal_copy = self.wcp_running_signal.clone();
        running_signal_copy.store(true, std::sync::atomic::Ordering::Relaxed);
        let greeted_signal_copy = self.wcp_greeted_signal.clone();
        greeted_signal_copy.store(true, std::sync::atomic::Ordering::Relaxed);

        let ctx = self.context.clone();
        let address = address.unwrap_or(self.user.config.wcp.address.clone());
        self.wcp_server_address = Some(address.clone());
        self.wcp_server_thread = Some(tokio::spawn(async move {
            let server = WcpServer::new(
                address,
                initiate,
                wcp_c2s_sender,
                wcp_s2c_receiver,
                stop_signal_copy,
                running_signal_copy,
                greeted_signal_copy,
                ctx,
            )
            .await;
            match server {
                Ok(mut server) => server.run().await,
                Err(m) => {
                    error!("Could not start WCP server. {m:?}");
                }
            }
        }));
    }

    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    pub(crate) fn stop_wcp_server(&mut self) {
        // stop wcp server if there is one running

        if self.wcp_server_address.is_some() && self.wcp_server_thread.is_some() {
            // signal the server to stop
            self.wcp_stop_signal
                .store(true, std::sync::atomic::Ordering::Relaxed);

            self.wcp_server_thread = None;
            self.wcp_server_address = None;
            self.channels.wcp_s2c_sender = None;
            self.channels.wcp_c2s_receiver = None;
            info!("Stopped WCP server");
        }
    }
}
