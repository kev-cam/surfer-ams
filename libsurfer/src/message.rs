use bytes::Bytes;
use camino::Utf8PathBuf;
use derive_more::Debug;
use egui::{DroppedFileHandle, Id, Rect};
use emath::{Pos2, RectTransform, Vec2};
use ftr_parser::types::Transaction;
use num::BigInt;
use serde::Deserialize;
use std::sync::Arc;
use surver::SurverStatus;

use crate::annotation_list::AnnotationGroup;
use crate::arrow::{ArrowHeadMode, WavePoint};
use crate::async_util::AsyncJob;
use crate::comment::Comment;
use crate::config::{FocusHighlight, PrimaryMouseDrag, TransitionValue};
use crate::displayed_item_tree::{ItemIndex, VisibleItemIndex};
use crate::frame_buffer::FrameBufferColorMode;
use crate::graphics::{Graphic, GraphicId, GraphicsY};
use crate::hierarchy::{ParameterDisplayLocation, ScopeExpandType};
use crate::mousegestures::AnnotationKind;
use crate::state::UserState;
use crate::trace_style::TraceStyle;
use crate::transaction_container::{
    StreamScopeRef, TransactionContainer, TransactionRef, TransactionStreamRef,
};
use crate::translation::DynTranslator;
use crate::viewport::ViewportStrategy;
use crate::wave_data::ScopeType;
use crate::{
    MoveDir, VariableNameFilterType, WaveSource,
    clock_highlighting::ClockHighlightType,
    config::ArrowKeyBindings,
    dialog::{LiveSessionDialog, OpenSiblingStateFileDialog, ReloadWaveformDialog},
    displayed_item::{DisplayedFieldRef, DisplayedItemRef},
    file_dialog::OpenMode,
    hierarchy::HierarchyStyle,
    time::{TimeStringFormatting, TimeUnit},
    variable_filter::VariableIOFilterType,
    variable_name_type::VariableNameType,
    wave_container::{AnalogCacheKey, ScopeRef, VariableRef, WaveContainer},
    wave_source::{CxxrtlKind, LoadOptions, WaveFormat},
    wellen::{BodyResult, HeaderResult, LoadSignalsResult},
};

type CommandCount = usize;

/// Encapsulates either a specific variable or all selected variables
#[derive(Debug, Deserialize, Clone)]
pub enum MessageTarget<T> {
    Explicit(T),
    CurrentSelection,
}

impl<T> From<MessageTarget<T>> for Option<T> {
    fn from(value: MessageTarget<T>) -> Self {
        match value {
            MessageTarget::Explicit(val) => Some(val),
            MessageTarget::CurrentSelection => None,
        }
    }
}

impl<T> From<Option<T>> for MessageTarget<T> {
    fn from(value: Option<T>) -> Self {
        match value {
            Some(val) => Self::Explicit(val),
            None => Self::CurrentSelection,
        }
    }
}

impl<T: Copy> Copy for MessageTarget<T> {}

#[derive(Debug, Deserialize)]
/// The design of Surfer relies on sending messages to trigger actions.
pub enum Message {
    /// Set active scope, None corresponds to the top-level scope.
    SetActiveScope(Option<ScopeType>),
    ExpandScope(ScopeExpandType),
    /// Add one or more variables to wave view.
    AddVariables(Vec<VariableRef>),
    /// Add scope to wave view.
    ///
    /// If second argument is true, add subscopes recursively.
    AddScope(ScopeRef, bool),
    /// Add scope to wave view as a group.
    ///
    /// If second argument is true, add subscopes recursively.
    AddScopeAsGroup(ScopeRef, bool),
    /// Add a character to the repeat command counter.
    AddCount(char),
    AddStreamOrGenerator(TransactionStreamRef),
    AddStreamOrGeneratorFromName(Option<StreamScopeRef>, String),
    AddAllFromStreamScope(String),
    /// Reset the repeat command counter.
    InvalidateCount,
    RemoveVisibleItems(MessageTarget<VisibleItemIndex>),
    RemoveItems(Vec<DisplayedItemRef>),
    /// Focus a wave/item.
    FocusItem(VisibleItemIndex),
    ItemSelectRange(VisibleItemIndex),
    /// Select all waves/items.
    ItemSelectAll,
    SetItemSelected(VisibleItemIndex, bool),
    /// Unfocus a wave/item.
    UnfocusItem,
    MoveFocus(MoveDir, CommandCount, bool),
    MoveFocusedItem(MoveDir, CommandCount),
    FocusTransaction(Option<TransactionRef>, Option<Transaction>),
    VerticalScroll(MoveDir, CommandCount),
    /// Scroll in vertical direction so that the item at a given location in the list is at the top (or visible).
    ScrollToItem(usize),
    SetScrollOffset(f32),
    /// Change format (translator) of a variable.
    ///
    /// Passing None as first element means all selected variables.
    VariableFormatChange(MessageTarget<DisplayedFieldRef>, String),
    ItemSelectionClear,
    /// Change color of waves/items.
    ///
    /// If first argument is None, change for selected items. If second argument is None, change to default value.
    ItemColorChange(MessageTarget<VisibleItemIndex>, Option<String>),
    /// Change background color of waves/items.
    ///
    /// If first argument is None, change for selected items. If second argument is None, change to default value.
    ItemBackgroundColorChange(MessageTarget<VisibleItemIndex>, Option<String>),
    ItemNameChange(Option<VisibleItemIndex>, Option<String>),
    ItemNameReset(MessageTarget<VisibleItemIndex>),
    /// Change scaling factor/height of waves/items.
    ///
    /// If first argument is None, change for selected items.
    ItemHeightScalingFactorChange(MessageTarget<VisibleItemIndex>, f32),
    /// Change variable name type of waves/items.
    ///
    /// If first argument is None, change for selected items.
    ChangeVariableNameType(MessageTarget<VisibleItemIndex>, VariableNameType),
    ForceVariableNameTypes(VariableNameType),
    /// Set or unset right alignment of names
    SetNameAlignRight(bool),
    SetClockHighlightType(ClockHighlightType),
    SetFillHighValues(bool),
    SetTraceStyle(TraceStyle),
    /// Reset the translator for this variable back to default.
    ///
    /// Sub-variables, i.e., those with the variable idx and a shared path are also reset.
    ResetVariableFormat(DisplayedFieldRef),
    CanvasScroll {
        delta: Vec2,
        viewport_idx: usize,
    },
    CanvasZoom {
        mouse_ptr: Option<BigInt>,
        delta: f32,
        viewport_idx: usize,
    },
    ZoomToCursor {
        delta: f32,
        viewport_idx: usize,
    },
    ZoomToRange {
        start: BigInt,
        end: BigInt,
        viewport_idx: usize,
    },
    /// Set cursor at time.
    CursorSet(BigInt),
    #[serde(skip)]
    SetSurverStatus(web_time::Instant, String, SurverStatus),
    /// Load file from file path.
    LoadFile(Utf8PathBuf, LoadOptions),
    /// Load file from URL.
    LoadWaveformFileFromUrl(String, LoadOptions),
    /// Load file from data.
    LoadFromData(Vec<u8>, LoadOptions),
    #[cfg(feature = "python")]
    /// Load translator from Python file path.
    LoadPythonTranslator(Utf8PathBuf),
    /// Load a web assembly translator from file.
    ///
    /// This is loaded in addition to the translators loaded on startup.
    #[cfg(all(not(target_arch = "wasm32"), feature = "wasm_plugins"))]
    LoadWasmTranslator(Utf8PathBuf),
    /// Load command file from file path.
    LoadCommandFile(Utf8PathBuf),
    /// Load commands from data.
    LoadCommandFromData(Vec<u8>),
    /// Load command file from URL.
    LoadCommandFileFromUrl(String),
    #[serde(skip)]
    ExecuteBatchCommand {
        line: usize,
        command: String,
    },
    SetupCxxrtl(CxxrtlKind),
    #[serde(skip)]
    /// Message sent when waveform file header is loaded.
    WaveHeaderLoaded(
        web_time::Instant,
        WaveSource,
        LoadOptions,
        #[debug(skip)] HeaderResult,
    ),
    #[serde(skip)]
    /// Message sent when waveform file body is loaded.
    WaveBodyLoaded(web_time::Instant, WaveSource, #[debug(skip)] BodyResult),
    #[serde(skip)]
    WavesLoaded(
        WaveSource,
        WaveFormat,
        #[debug(skip)] Box<WaveContainer>,
        LoadOptions,
    ),
    #[serde(skip)]
    SignalsLoaded(web_time::Instant, #[debug(skip)] LoadSignalsResult),
    #[serde(skip)]
    TransactionStreamsLoaded(
        WaveSource,
        WaveFormat,
        #[debug(skip)] TransactionContainer,
        LoadOptions,
    ),
    #[serde(skip)]
    TranslatorLoaded(#[debug(skip)] Arc<DynTranslator>),
    /// Take note that the specified translator errored on a `translates` call on the
    /// specified variable
    BlacklistTranslator(VariableRef, String),
    HideCommandPrompt,
    ShowCommandPrompt(String, Option<String>),
    /// Message sent when file is dropped onto Surfer.
    #[serde(skip)]
    FileDropped(DroppedFileHandle),
    #[serde(skip)]
    /// Message sent when dropped-file bytes are asynchronously available.
    DroppedFileBytesLoaded(Option<Utf8PathBuf>, Vec<u8>),
    #[serde(skip)]
    /// Message sent when download of a waveform file is complete.
    FileDownloaded(String, Bytes, LoadOptions),
    #[serde(skip)]
    /// Message sent when download of a command file is complete.
    CommandFileDownloaded(String, Bytes),
    ReloadConfig,
    ReloadWaveform(bool),
    /// Suggest reloading the current waveform as the file on disk has changed.
    /// This should first take the user's confirmation before reloading the waveform.
    /// However, there is a configuration setting that the user can overwrite.
    #[serde(skip)]
    SuggestReloadWaveform,
    /// The segment a running simulation is still writing into the
    /// Super-VCD store on screen has grown: followed in place (unless
    /// `follow_live_stores` is off; then reloaded only if files are reloaded
    /// without asking).
    #[serde(skip)]
    SvcdTailGrew,
    /// The Super-VCD store on screen has a new segment (its manifest
    /// changed: a seal, or the end of the run): followed in place, or after
    /// the load if the store is still loading; with `follow_live_stores`
    /// off, a changed file (`SuggestReloadWaveform`).
    #[serde(skip)]
    SvcdSealed,
    /// A newer snapshot of the Super-VCD store on screen, taken in place;
    /// `None` if a new run has replaced the store (it is loaded again).
    #[cfg(all(not(windows), not(target_arch = "wasm32")))]
    #[serde(skip)]
    SvcdUpdated(Option<svcd::Snapshot>),
    /// `diff_with B [GLOB...] [OPTIONS]`: the Super-VCD store on screen
    /// (run A) with store B, B's scopes under the scope `B`, and where the
    /// runs differ in a pane (`svcd diff A B`'s options)
    SvcdDiffWith(String),
    /// The comparison of A with B (the path given) has been made
    #[cfg(all(not(windows), not(target_arch = "wasm32")))]
    #[serde(skip)]
    SvcdDiffDone(camino::Utf8PathBuf, Result<svcd::Diff, String>),
    /// Go to difference N of the comparison (from 0, in the pane's order)
    SvcdDiffGo(usize),
    /// Go to the next (true) or previous difference
    SvcdDiffStep(bool),
    /// End the comparison: run A alone again
    SvcdDiffClose,
    /// Close the '`reload_waveform`' dialog.
    /// The `reload_file` boolean is the return value of the dialog.
    /// If `do_not_show_again` is true, the `reload_file` setting will be persisted.
    #[serde(skip)]
    CloseReloadWaveformDialog {
        reload_file: bool,
        do_not_show_again: bool,
    },
    /// Update the waveform dialog UI with the provided dialog model.
    #[serde(skip)]
    UpdateReloadWaveformDialog(ReloadWaveformDialog),
    // When a file is open, suggest opening state files in the same directory
    OpenSiblingStateFile(bool),
    #[serde(skip)]
    SuggestOpenSiblingStateFile,
    #[serde(skip)]
    CloseOpenSiblingStateFileDialog {
        load_state: bool,
        do_not_show_again: bool,
    },
    #[serde(skip)]
    UpdateOpenSiblingStateFileDialog(OpenSiblingStateFileDialog),
    RemovePlaceholders,
    ZoomToFit {
        viewport_idx: usize,
    },
    GoToStart {
        viewport_idx: usize,
    },
    GoToEnd {
        viewport_idx: usize,
    },
    GoToTime(Option<BigInt>, usize),
    SetMenuVisible(bool),
    ToggleMenu,
    SetToolbarVisible(bool),
    SetToolbarGroupEnabled(String, bool),
    SetToolbarGroupRow(String, u8),
    SetOverviewVisible(bool),
    SetStatusbarVisible(bool),
    SetShowIndices(bool),
    SetShowVariableDirection(bool),
    SetShowEmptyScopes(bool),
    SetShowHierarchyIcons(bool),
    SetParameterDisplayLocation(ParameterDisplayLocation),
    SetSidePanelVisible(bool),
    ToggleItemSelected(Option<VisibleItemIndex>),
    SetDefaultTimeline(bool),
    SetTickLines(bool),
    SetVariableTooltip(bool),
    SetScopeTooltip(bool),
    SetSurverFileWindowVisible(bool),
    LoadSurverFileByIndex(Option<usize>, LoadOptions),
    LoadSurverFileByName(String, LoadOptions),
    SetTransitionValue(TransitionValue),
    ToggleFullscreen,
    StopProgressTracker,
    /// Set which time unit to use.
    SetTimeUnit(TimeUnit),
    /// Set how to format the time strings.
    ///
    /// Passing None resets it to default.
    SetTimeStringFormatting(Option<TimeStringFormatting>),
    CommandPromptClear,
    CommandPromptUpdate {
        suggestions: Vec<(String, Vec<bool>)>,
    },
    CommandPromptPushPrevious(String),
    SelectPrevCommand,
    SelectNextCommand,
    OpenFileDialog(OpenMode),
    OpenCommandFileDialog,
    #[cfg(feature = "python")]
    OpenPythonPluginDialog,
    #[cfg(feature = "python")]
    ReloadPythonPlugin,
    SaveStateFile(Option<Utf8PathBuf>),
    /// Export the currently displayed variables (and only the hierarchy needed for them) to an FST file.
    #[cfg(not(target_arch = "wasm32"))]
    ExportSignalsToFst(Option<Utf8PathBuf>),
    /// Load state from data.
    /// Note: the internal state is not a stable format and this should not be
    /// relied on to work across revisions.
    LoadStateFromData(Vec<u8>),
    LoadStateFile(Option<Utf8PathBuf>),
    LoadState(Box<UserState>, Option<Utf8PathBuf>),
    SetStateFile(Utf8PathBuf),
    SetAboutVisible(bool),
    SetKeyHelpVisible(bool),
    SetGestureHelpVisible(bool),
    SetQuickStartVisible(bool),
    #[serde(skip)]
    SetUrlEntryVisible(
        bool,
        #[debug(skip)] Option<Box<dyn Fn(String) -> Message + Send + 'static>>,
    ),
    SetLicenseVisible(bool),
    SetLogsVisible(bool),
    SetFrameBufferVariable(VariableRef),
    SetFrameBufferVisibleVariable(Option<VisibleItemIndex>),
    SetFrameBufferArray(ScopeRef),
    SetFrameBufferMode(FrameBufferColorMode, u8, u8, u8),
    SetFrameBufferWidth(usize),
    SetFrameBufferRange(Vec<(i64, i64)>),
    SetMouseGestureDragStart(Option<Pos2>, Option<BigInt>),
    OpenMemoryViewer {
        scope: ScopeRef,
        name: Option<String>,
    },
    /// Show the spectrum of a record (a scope `spectrum::spectrum_of`
    /// recognises) in the spectrum pane, opening it; `None`: only open it
    SpectrumAdd(Option<ScopeRef>),
    /// Take a spectrum out of the spectrum pane
    SpectrumRemove(ScopeRef),
    /// Close the spectrum pane (what it shows is kept)
    SpectrumClose,
    /// What the spectrum pane shows: the spectrum at the cursor, or a
    /// waterfall of the visible time range
    SpectrumSetMode(crate::spectrum::SpectrumMode),
    /// Add a row with the total power of a spectrum record over time to
    /// the waveform view (its `freq`, in the view `SpectrumPower`)
    SpectrumPowerRow(ScopeRef),
    /// Load a frequency table (a SPICE AC, noise or HB result: a raw file or
    /// an Xyce .prn file) into the spectrum pane, opening it; read again if
    /// it is there
    SpectrumTableAdd(String),
    /// Take a frequency table and its columns out of the spectrum pane
    SpectrumTableRemove(String),
    /// Pick a frequency table file to load
    SpectrumTableOpenDialog,
    /// Show a column of a frequency table at the cursor (the table loaded
    /// first if it is not); `plot` from 0, `None`: the first plot that has
    /// the column
    SpectrumColumnAdd {
        table: String,
        column: String,
        plot: Option<usize>,
    },
    /// Take a column of a frequency table out of the plot
    SpectrumColumnRemove {
        table: String,
        column: String,
        plot: Option<usize>,
    },
    /// At the cursor: frequency on a log axis or not
    SpectrumSetLogF(bool),
    /// At the cursor: power or phase
    SpectrumSetY(crate::spectrum::YAxis),
    /// Show the ratio of two columns of a table's plot, Y/X, or -Y/X (a loop
    /// gain): of plot PLOT, or of the first plot that has both
    SpectrumRatioAdd {
        table: String,
        num: String,
        den: String,
        negate: bool,
        plot: Option<usize>,
    },
    /// Take such a ratio out
    SpectrumRatioRemove {
        table: String,
        num: String,
        den: String,
        negate: bool,
        plot: Option<usize>,
    },
    /// Bode: read out and draw the curves' gain and phase margins, or not
    SpectrumSetMargins(bool),
    /// At the cursor: mark A (0) or B (1) set, or removed
    SpectrumSetMark(usize, Option<crate::spectrum::SpectrumMark>),
    /// The FFT of a row (an analog one) added to the spectrum pane
    SpectrumFftAdd(VariableRef),
    /// The FFT of a row taken out of the spectrum pane
    SpectrumFftRemove(VariableRef),
    /// The window the FFTs are taken with
    SpectrumFftWindow(crate::fft::FftWindow),
    /// The number of points of the FFTs (a power of two)
    SpectrumFftPoints(usize),
    /// What part of the rows the FFTs are of
    SpectrumFftSpan(crate::fft::FftSpan),
    SetMeasureDragStart(Option<Pos2>),
    /// Set or clear focus state for a widget identified by id string.
    SetTextEditFocused(String, bool),
    /// Request focus (one-shot) for a widget identified by id string.
    SetRequestTextEditFocus(String, bool),
    /// Clear focus state for all widgets.
    ClearAllTextEditFocuses,
    SetVariableNameFilterType(VariableNameFilterType),
    SetVariableNameFilterCaseInsensitive(bool),
    SetVariableIOFilter(VariableIOFilterType, bool),
    SetVariableGroupByDirection(bool),
    SetUIZoomFactor(f32),
    SetPerformanceVisible(bool),
    SetContinuousRedraw(bool),
    SetCursorWindowVisible(bool),
    SetDrawVectorUnknownsAsLine(bool),
    SetFocusHighlight(FocusHighlight),
    SetHierarchyStyle(HierarchyStyle),
    SetArrowKeyBindings(ArrowKeyBindings),
    SetPrimaryMouseDragBehavior(PrimaryMouseDrag),
    SetTimeOffsetEnabled(bool),
    // Second argument is position to insert after, None inserts after focused item,
    // or last if no focused item
    AddDivider(Option<String>, Option<VisibleItemIndex>),
    // Argument is position to insert after, None inserts after focused item,
    // or last if no focused item
    AddTimeLine(Option<VisibleItemIndex>),
    AddMarker {
        time: BigInt,
        name: Option<String>,
        move_focus: bool,
    },
    /// Resolve a marker name or `#id` at execution time, then set or create the marker.
    // FIXME Resolving by `#id` does not work as expected; characters after a `#` are
    // stripped as comments before being parsed.
    ResolveMarkerSet {
        name: String,
        time: BigInt,
    },
    /// Set a marker at a specific position.
    ///
    /// If it doesn't exist, it will be created
    SetMarker {
        id: u8,
        time: BigInt,
    },
    /// Resolve a marker name or `#id` at execution time, then remove the marker if it exists.
    // FIXME Resolving by `#id` does not work as expected; characters after a `#` are
    // stripped as comments before being parsed.
    ResolveMarkerRemove(String),
    /// Remove marker.
    RemoveMarker(u8),
    /// Set or move a marker to the position of the current cursor.
    MoveMarkerToCursor(u8),
    /// Scroll in horizontal direction so that the cursor is visible.
    GoToCursorIfNotInView,
    GoToMarkerPosition(u8, usize),
    MoveCursorToTransition {
        next: bool,
        variable: Option<VisibleItemIndex>,
        skip_zero: bool,
    },
    MoveTransaction {
        next: bool,
    },
    VariableValueToClipbord(MessageTarget<VisibleItemIndex>),
    VariableNameToClipboard(MessageTarget<VisibleItemIndex>),
    VariableFullNameToClipboard(MessageTarget<VisibleItemIndex>),
    InvalidateDrawCommands,
    AddGraphic(GraphicId, Graphic),
    RemoveGraphic(GraphicId),

    /// Variable dragging messages
    VariableDragStarted(VisibleItemIndex),
    VariableDragTargetChanged(crate::displayed_item_tree::TargetPosition),
    VariableDragFinished,
    AddDraggedVariables(Vec<VariableRef>),
    /// Unpauses the simulation if the wave source supports this kind of interactivity.
    ///
    /// Otherwise does nothing
    UnpauseSimulation,
    /// Pause the simulation if the wave source supports this kind of interactivity.
    ///
    /// Otherwise does nothing
    PauseSimulation,
    /// Run this many time steps, then pause (a live Super-VCD run: nvc steps
    /// to the next event, Verilator to the next dump).  The run goes on by
    /// itself if Surfer exits.
    StepSimulation(u64),
    /// Run until this time (in ticks of the waveform's timescale), then pause
    RunSimulationUntil(num::BigUint),
    /// Run until the cursor (if it is after the time the run is paused at)
    RunSimulationToCursor,
    /// Pause and stay paused after Surfer exits, until someone resumes it
    HoldSimulation,
    /// End the simulation gracefully
    StopSimulation,
    /// Record these variables from now on, or stop recording them (a live
    /// Super-VCD run whose writer can select; aliases change too).  The run
    /// takes it in at the end of the step under way, at once while paused;
    /// a variable not recorded is undefined from the step after (the VCD
    /// unknown in the store: drawn as x or UNDEF, NaN for reals).
    SetRecording {
        variables: Vec<VariableRef>,
        recorded: bool,
    },
    /// [`Message::SetRecording`] for the variables of a scope (and of the
    /// scopes under it if `recursive`)
    SetScopeRecording {
        scope: ScopeRef,
        recursive: bool,
        recorded: bool,
    },
    /// The status of the live run on screen changed (from its watcher)
    #[serde(skip)]
    SimulationChanged,
    /// Close the dialog offering to restore an earlier live session:
    /// restore its control state and/or its view (neither: the record is
    /// dropped).  `do_not_ask_again` sets `live_session_restore`.
    #[serde(skip)]
    CloseLiveSessionDialog {
        control: bool,
        view: bool,
        do_not_ask_again: bool,
    },
    #[serde(skip)]
    UpdateLiveSessionDialog(LiveSessionDialog),
    /// Restore the earlier live session of the store on screen (with none
    /// on screen: the latest live one), whatever `live_session_restore` says
    RestoreLiveSession,
    /// Drop the live session record of the store on screen
    ForgetLiveSession,
    /// Expand the displayed item into subfields.
    ///
    /// Levels controls how many layers of subfields are expanded. 0 unexpands it completely.
    ExpandDrawnItem {
        item: DisplayedItemRef,
        levels: usize,
    },
    /// Toggle whether a compound variable's field (path relative to the variable's root) is
    /// expanded to show its own subfields.
    ToggleVariableFieldFold(DisplayedItemRef, Vec<String>),
    SetAnalogSettings(
        MessageTarget<VisibleItemIndex>,
        Option<crate::displayed_item::AnalogSettings>,
    ),
    /// Show the rows as a voltage, as logic or as stat-sim probabilities
    /// (making them analog rows if they are not), their other analog
    /// settings kept
    SetAnalogView(
        MessageTarget<VisibleItemIndex>,
        crate::displayed_item::AnalogView,
    ),
    /// A dot at each data point of the rows, or none (making them analog
    /// rows if they are not), their other analog settings kept
    SetAnalogPoints(MessageTarget<VisibleItemIndex>, bool),
    /// The thresholds (low, high) of the logic view of the rows; `None`:
    /// 30 % and 70 % of each signal's range
    SetLogicThresholds(MessageTarget<VisibleItemIndex>, Option<(f64, f64)>),
    /// Load the signals of variables that are not shown themselves (the
    /// fields a stat-sim row draws)
    LoadVariables(Vec<VariableRef>),
    BuildAnalogCache {
        display_id: DisplayedItemRef,
        cache_key: AnalogCacheKey,
    },
    #[serde(skip)]
    AnalogCacheBuilt {
        #[debug(skip)]
        entry: Arc<crate::analog_signal_cache::AnalogCacheEntry>,
        #[debug(skip)]
        result: Result<crate::analog_signal_cache::AnalogSignalCache, String>,
    },

    SetViewportStrategy(ViewportStrategy),
    SetConfigFromString(String),
    AddCharToPrompt(char),

    /// Run more than one message in sequence
    Batch(Vec<Message>),
    AddViewport,
    RemoveViewport,
    /// Select Theme
    SelectTheme(Option<String>),
    /// Enable animations
    EnableAnimations(bool),
    /// Show text of the dividers inline with the signals
    ShowDividerText(bool),
    /// Undo the last n changes
    Undo(usize),
    /// Redo the last n changes
    Redo(usize),
    DumpTree,
    GroupNew {
        name: Option<String>,
        before: Option<ItemIndex>,
        items: Option<Vec<DisplayedItemRef>>,
    },
    GroupDissolve(Option<DisplayedItemRef>),
    GroupFold(Option<DisplayedItemRef>),
    GroupUnfold(Option<DisplayedItemRef>),
    GroupFoldRecursive(Option<DisplayedItemRef>),
    GroupUnfoldRecursive(Option<DisplayedItemRef>),
    GroupFoldAll,
    GroupUnfoldAll,
    /// WCP Server
    StartWcpServer {
        address: Option<String>,
        initiate: bool,
    },
    StopWcpServer,
    /// Configures the WCP system to listen for messages over internal channels.
    /// This is used to start WCP on wasm
    SetupChannelWCP,
    DownloadDefaultConfig,
    /// Exit the application.
    ///
    /// This has no effect on wasm and closes the window
    /// on other platforms
    Exit,
    /// Expands the parameter section so that one can test the rendering.
    ///
    /// Should only used for tests.
    ExpandParameterSection,
    AsyncDone(AsyncJob),
    SetMouseGestureAnnotation(Option<AnnotationKind>),
    RectangleAdded {
        time_at_start: BigInt,
        time_at_end: BigInt,
        wave_from: Option<GraphicsY>,
        wave_to: Option<GraphicsY>,
        rect: Rect,
    },
    ArrowAdded {
        wave_point_from: WavePoint,
        wave_point_to: WavePoint,
        head_mode: ArrowHeadMode,
    },
    RemoveAnnotation(Id),
    ToggleAnnotationVisiblility(Id),
    ToggleAnnotationListShowComments(Id),
    GoToAnnotationPosition(Id, usize),
    ToggleAnnotationlistVisibility(),
    CreateAnnotationGroup(String),
    DeleteAnnotationGroup(String),
    DeleteAllAnnotationInGroup(String),
    UpdateAnnotationGroup(Id, Option<String>),
    SetGroupVisibility(AnnotationGroup, bool),
    UpdateAnnotationName(Id, String),
    AnnotationClicked(
        Option<Id>,
        Option<Pos2>,
        Option<usize>,
        Option<RectTransform>,
        Option<f32>,
    ),
    SetActiveViewport(usize),
    ClickHandled(),
    UpdateCommentBox(Vec<(Id, Comment)>),
    AddCommentMessage(Id, String, String),
    RemoveCommentMessage(Id, Id),
    ToggleCommentVisibility(Id),
}
