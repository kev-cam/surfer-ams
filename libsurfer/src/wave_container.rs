use std::sync::Mutex;

use chrono::prelude::{DateTime, Utc};
use eyre::{Result, bail};
use num::BigUint;
use serde::{Deserialize, Serialize};
use surfer_translation_types::VariableValue;

use crate::cxxrtl_container::CxxrtlContainer;
#[cfg(not(target_arch = "wasm32"))]
use crate::fst_export::FstExport;
use crate::time::{TimeScale, TimeUnit};
use crate::wellen::{BodyResult, LoadSignalsCmd, LoadSignalsResult, WellenContainer};

pub type FieldRef = surfer_translation_types::FieldRef<VarId, ScopeId>;
pub type ScopeRef = surfer_translation_types::ScopeRef<ScopeId>;
pub type VariableRef = surfer_translation_types::VariableRef<VarId, ScopeId>;
pub type VariableMeta = surfer_translation_types::VariableMeta<VarId, ScopeId>;

/// Cache key for analog signal data: (`signal_id`, `translator_name`)
pub type AnalogCacheKey = (SignalId, String);

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SimulationStatus {
    Paused,
    Running,
    Finished,
}

/// Where a simulation behind the wave source is, as the toolbar shows it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SimulationPhase {
    Running,
    /// Running, with a pause asked for and not taken in yet
    Pausing,
    /// Paused, and why ("step", "until reached", ...)
    Paused(String),
    /// Ended, and how ("Finished", "Stopped", "Interrupted", "Failed")
    Finished(String),
    /// The writer is gone without closing the store
    Gone {
        pid: i32,
    },
    /// A live run on another host: control it there
    Remote {
        host: String,
        pid: i32,
    },
    /// Another user's live run: status only
    ReadOnly,
}

/// A button of the toolbar's Simulation group
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SimulationAction {
    Run,
    Pause,
    Step,
    RunUntil,
}

/// A simulation behind the wave source: its state, what can be done with it
/// from here, and why not.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SimulationInfo {
    pub phase: SimulationPhase,
    /// The time the phase is at, in ticks of the waveform's timescale (paused
    /// at, reached while running, finished at), if known
    pub at: Option<BigUint>,
    pub can_run: bool,
    pub can_pause: bool,
    pub can_step: bool,
    pub can_run_until: bool,
    /// Why the run cannot be controlled from here (for the disabled buttons)
    pub why_not: Option<String>,
    /// Why Pause, Step and Run until are disabled when that is particular
    /// to them (the writer's capabilities); else `why_not` applies
    pub why_not_pause: Option<String>,
    pub why_not_step: Option<String>,
    pub why_not_until: Option<String>,
    /// More about the run (hover text of the status label)
    pub detail: String,
    /// A live Super-VCD run (step, run until, stop and the status label);
    /// false: a CXXRTL server (run and pause only)
    pub live: bool,
    /// (recorded, of) variables, for a writer that can select what it
    /// records
    pub recording: Option<(u32, u32)>,
    /// Variables can be recorded or not from here (a local run of this
    /// user, live, whose writer can select)
    pub can_record: bool,
    /// Why not, if known
    pub why_not_record: Option<String>,
}

/// How a variable that is not recorded is drawn (in the store it is the
/// VCD unknown: x, rnan, an empty string)
pub const UNRECORDED_SHOWN: &str = "undefined from the step after it was stopped \
     (x or UNDEF, by format; NaN for reals, empty for strings)";

/// Whether a variable is recorded by the live run writing the store on
/// screen ([`WaveContainer::recording_mark`])
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RecordMark {
    /// Recorded now
    pub recorded: bool,
    /// Asked for by controllers (the run takes it in at the end of the
    /// step under way, at once while paused)
    pub wanted: bool,
    /// Not recorded since this time (ticks), when known
    pub since: Option<BigUint>,
}

impl RecordMark {
    /// Shown as not recorded (dimmed): not recorded now, or asked to stop
    #[must_use]
    pub fn is_off(&self) -> bool {
        !self.recorded || !self.wanted
    }

    /// The tooltip line; `fmt` shows a time
    #[must_use]
    pub fn text(&self, fmt: impl Fn(&BigUint) -> String) -> Option<String> {
        let pending = "the run takes it in at the end of its step under way";
        match (self.recorded, self.wanted) {
            (true, true) => None,
            (true, false) => Some(format!("Stop recording asked for: {pending}")),
            (false, true) => Some(format!("Recording asked for again: {pending}")),
            (false, false) => Some(match &self.since {
                Some(t) => format!("Not recorded since {}: {UNRECORDED_SHOWN}", fmt(t)),
                None => format!("Not recorded: {UNRECORDED_SHOWN}"),
            }),
        }
    }
}

impl SimulationInfo {
    /// The status the controls follow; None when the run cannot be
    /// controlled from here at all (another host, another user's)
    #[must_use]
    pub fn status(&self) -> Option<SimulationStatus> {
        match self.phase {
            SimulationPhase::Running | SimulationPhase::Pausing => Some(SimulationStatus::Running),
            SimulationPhase::Paused(_) => Some(SimulationStatus::Paused),
            SimulationPhase::Finished(_) | SimulationPhase::Gone { .. } => {
                Some(SimulationStatus::Finished)
            }
            SimulationPhase::Remote { .. } | SimulationPhase::ReadOnly => None,
        }
    }

    /// The paused-at time, when paused
    #[must_use]
    pub fn paused_at(&self) -> Option<&BigUint> {
        match self.phase {
            SimulationPhase::Paused(_) => self.at.as_ref(),
            _ => None,
        }
    }

    fn of_status(status: SimulationStatus) -> Self {
        let phase = match status {
            SimulationStatus::Paused => SimulationPhase::Paused(String::new()),
            SimulationStatus::Running => SimulationPhase::Running,
            SimulationStatus::Finished => SimulationPhase::Finished("Finished".into()),
        };
        SimulationInfo {
            can_run: status == SimulationStatus::Paused,
            can_pause: status == SimulationStatus::Running,
            can_step: false,
            can_run_until: false,
            phase,
            at: None,
            why_not: None,
            why_not_pause: None,
            why_not_step: None,
            why_not_until: None,
            detail: String::new(),
            live: false,
            recording: None,
            can_record: false,
            why_not_record: None,
        }
    }

    /// The status label of the toolbar's Simulation group; `fmt` shows a
    /// time
    #[must_use]
    pub fn label(&self, fmt: impl Fn(&BigUint) -> String) -> String {
        let label = self.phase_label(fmt);
        match self.recording {
            Some((n, of)) if n < of => format!("{label} \u{b7} recording {n} of {of}"),
            _ => label,
        }
    }

    /// The recording line of the status label's hover text, if the writer
    /// can select what it records
    #[must_use]
    pub fn recording_text(&self) -> Option<String> {
        let (n, of) = self.recording?;
        let how = if self.can_record {
            "\n(Record / Stop recording: in a variable's or a scope's menu)"
        } else {
            ""
        };
        Some(format!("Recording {n} of {of} variables{how}"))
    }

    fn phase_label(&self, fmt: impl Fn(&BigUint) -> String) -> String {
        let at = self.at.as_ref().map(fmt);
        let at_or = |prefix: &str| match &at {
            Some(t) => format!("{prefix} {t}"),
            None => String::new(),
        };
        match &self.phase {
            SimulationPhase::Paused(cause) if cause.is_empty() => {
                format!("Paused{}", at_or(" at"))
            }
            SimulationPhase::Paused(cause) => format!("Paused{} ({cause})", at_or(" at")),
            SimulationPhase::Running => match &at {
                Some(t) => format!("Running ({t})"),
                None => "Running".to_string(),
            },
            SimulationPhase::Pausing => "Pausing\u{2026}".to_string(),
            SimulationPhase::Finished(how) => format!("{how}{}", at_or(" at")),
            SimulationPhase::Gone { pid } => format!("Ended without closing (pid {pid} gone)"),
            SimulationPhase::Remote { host, pid } => {
                format!("Live on {host} (pid {pid}) \u{b7} control with svcd")
            }
            SimulationPhase::ReadOnly => "Live run of another user (read-only)".to_string(),
        }
    }

    /// Why the button of `action` is disabled, if a reason is known
    #[must_use]
    pub fn reason(&self, action: SimulationAction) -> Option<&str> {
        let particular = match action {
            SimulationAction::Run => None,
            SimulationAction::Pause => self.why_not_pause.as_deref(),
            SimulationAction::Step => self.why_not_step.as_deref(),
            SimulationAction::RunUntil => self.why_not_until.as_deref(),
        };
        particular.or(self.why_not.as_deref())
    }
}

pub struct MetaData {
    pub date: Option<DateTime<Utc>>,
    pub version: Option<String>,
    pub timescale: TimeScale,
}

/// A backend-specific, numeric reference for fast access to the associated scope.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, Default)]
pub enum ScopeId {
    #[default]
    None,
    Wellen(wellen::ScopeRef),
}

/// A backend-specific, numeric reference for fast access to the associated variable.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, Default)]
pub enum VarId {
    #[default]
    None,
    Wellen(wellen::VarRef),
}

/// A backend-specific, numeric reference for fast access to the associated signal data.
/// Used as cache key for signal data lookups.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum SignalId {
    #[default]
    None,
    Wellen(wellen::SignalRef),
}

/// Backend-agnostic enum for accessing signal data.
/// Variants provide iteration over signal changes.
pub enum SignalAccessor {
    Wellen(crate::wellen::WellenSignalAccessor),
    // Future: Cxxrtl(CxxrtlSignalAccessor),
}

/// One event of a real signal: from `time` on its value is `level`, or, with a
/// slope, `level + slope * (seconds since the event began)`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct AnalogEvent {
    /// The time of the change (in ticks of the time table)
    pub time: u64,
    pub level: f64,
    /// Per second; 0.0: a level
    pub slope: f64,
    /// Ticks the event had already run at `time` (the value there is then not
    /// `level` but `level + slope * age`); 0 normally
    pub age: u64,
}

impl SignalAccessor {
    /// Iterator over signal changes as (`time_u64`, value) pairs
    pub fn iter_changes(&self) -> Box<dyn Iterator<Item = (u64, VariableValue)> + '_> {
        match self {
            SignalAccessor::Wellen(accessor) => accessor.iter_changes(),
        }
    }

    /// The events of a real signal that has level + slope events, with the
    /// numbers as they are stored (no translator in between).  `None` for
    /// every other signal: those are read through [`Self::iter_changes`].
    pub fn real_events(&self) -> Option<Box<dyn Iterator<Item = AnalogEvent> + '_>> {
        match self {
            SignalAccessor::Wellen(accessor) => accessor.real_events(),
        }
    }
}

#[derive(Debug, Default)]
pub struct QueryResult {
    /// The time of the last change at or before the queried time, and the
    /// value at the queried time (for a level + slope event that is not the
    /// value at the change, see `ramp`)
    pub current: Option<(BigUint, VariableValue)>,
    pub next: Option<BigUint>,
    /// When the value in force is a level + slope event: its level, its slope
    /// per second and the time it began at (where it had that level)
    pub ramp: Option<(f64, f64, BigUint)>,
}

#[local_impl::local_impl]
impl ScopeRefExt for ScopeRef {
    fn empty() -> Self {
        Self {
            strs: vec![],
            id: ScopeId::default(),
        }
    }

    fn from_strs<S: ToString>(s: &[S]) -> Self {
        Self::from_strs_with_id(s, ScopeId::default())
    }

    fn from_strs_with_id(s: &[impl ToString], id: ScopeId) -> Self {
        let strs = s.iter().map(ToString::to_string).collect();
        Self { strs, id }
    }

    /// Creates a `ScopeRef` from a string with each scope separated by `.`
    fn from_hierarchy_string(s: &str) -> Self {
        let strs = s.split('.').map(ToString::to_string).collect();
        let id = ScopeId::default();
        Self { strs, id }
    }

    fn with_subscope(&self, subscope: String, id: ScopeId) -> Self {
        let mut result = self.clone();
        result.strs.push(subscope);
        // the result refers to a different scope, which we do not know the ID of
        result.id = id;
        result
    }

    fn name(&self) -> String {
        self.strs.last().cloned().unwrap_or_default()
    }

    fn full_name(&self) -> String {
        self.strs.join(".")
    }

    fn strs(&self) -> &[String] {
        &self.strs
    }

    fn with_id(&self, id: ScopeId) -> Self {
        let mut out = self.clone();
        out.id = id;
        out
    }

    fn cxxrtl_repr(&self) -> String {
        self.strs.join(" ")
    }

    fn has_empty_strs(&self) -> bool {
        self.strs.is_empty()
    }
}

fn extract_index(s: &str) -> (String, Option<i64>) {
    if let Some(start_idx) = s.rfind('[')
        && start_idx > 0
        && s.ends_with(']')
    {
        let index_str = &s[start_idx + 1..s.len() - 1];
        if let Ok(index) = index_str.parse::<i64>() {
            let name = s[..start_idx].to_string();
            return (name, Some(index));
        }
    }
    (s.to_string(), None)
}

#[local_impl::local_impl]
impl VariableRefExt for VariableRef {
    fn new(path: ScopeRef, name: String) -> Self {
        Self::new_with_id_and_index(path, name, VarId::default(), None)
    }

    fn new_with_id_and_index(path: ScopeRef, name: String, id: VarId, index: Option<i64>) -> Self {
        let (name, index) = if index.is_none() {
            extract_index(&name)
        } else {
            (name, index)
        };
        Self {
            path,
            name,
            id,
            index,
        }
    }

    fn from_hierarchy_string(s: &str) -> Self {
        let components = s.split('.').map(ToString::to_string).collect::<Vec<_>>();

        if components.is_empty() {
            Self {
                path: ScopeRef::empty(),
                name: String::new(),
                id: VarId::default(),
                index: None,
            }
        } else {
            let name = components.last().unwrap();
            let (name, index) = extract_index(name);
            Self {
                path: ScopeRef::from_strs(&components[..(components.len()) - 1]),
                name,
                id: VarId::default(),
                index,
            }
        }
    }

    fn from_hierarchy_string_with_id(s: &str, id: VarId) -> Self {
        let components = s
            .split('.')
            .map(std::string::ToString::to_string)
            .collect::<Vec<_>>();

        if components.is_empty() {
            Self {
                path: ScopeRef::empty(),
                name: String::new(),
                id,
                index: None,
            }
        } else {
            Self {
                path: ScopeRef::from_strs(&components[..(components.len()) - 1]),
                name: components.last().unwrap().clone(),
                id,
                index: None,
            }
        }
    }

    /// A human readable full path to the variable, including scope, but no index
    fn full_path_string_no_index(&self) -> String {
        if self.path.has_empty_strs() {
            self.name.clone()
        } else {
            format!("{}.{}", self.path, self.name)
        }
    }

    /// A human readable full path to the variable, including scope and index if present
    fn full_path_string(&self) -> String {
        if let Some(index) = self.index {
            format!("{}.{}[{}]", self.path, self.name, index)
        } else {
            self.full_path_string_no_index()
        }
    }

    /// The full path as a vector of strings, including scope and variable name
    fn full_path(&self) -> Vec<String> {
        self.path
            .strs()
            .iter()
            .cloned()
            .chain([self.name.clone()])
            .collect()
    }

    /// The full path as a vector of strings, including scope, variable name and index if present
    fn full_path_with_index(&self) -> Vec<String> {
        if let Some(index) = self.index {
            self.path
                .strs()
                .iter()
                .cloned()
                .chain([self.name.clone(), format!("[{index}]")])
                .collect()
        } else {
            self.full_path()
        }
    }

    fn from_strs(s: &[&str]) -> Self {
        Self {
            path: ScopeRef::from_strs(&s[..(s.len() - 1)]),
            name: (*s.last().expect("from_strs called with an empty string")).to_string(),
            id: VarId::default(),
            index: None,
        }
    }

    fn clear_id(&mut self) {
        self.id = VarId::default();
    }

    fn cxxrtl_repr(&self) -> String {
        self.full_path().join(" ")
    }
}

#[local_impl::local_impl]
impl FieldRefExt for FieldRef {
    fn without_fields(root: VariableRef) -> Self {
        Self {
            root,
            field: vec![],
        }
    }

    fn from_strs(root: &[&str], field: &[&str]) -> Self {
        Self {
            root: VariableRef::from_strs(root),
            field: field.iter().map(ToString::to_string).collect(),
        }
    }
}

pub enum WaveContainer {
    Wellen(Box<WellenContainer>),
    /// A wave container that contains nothing.
    ///
    /// Currently, the only practical use for this is a placeholder when
    /// serializing and deserializing wave state.
    Empty,
    Cxxrtl(Box<Mutex<CxxrtlContainer>>),
}

impl WaveContainer {
    #[must_use]
    pub fn new_waveform(hierarchy: std::sync::Arc<wellen::Hierarchy>) -> Self {
        WaveContainer::Wellen(Box::new(WellenContainer::new(hierarchy, None, None)))
    }

    #[must_use]
    pub fn new_remote_waveform(
        server_url: &str,
        hierarchy: std::sync::Arc<wellen::Hierarchy>,
        file_index: usize,
    ) -> Self {
        WaveContainer::Wellen(Box::new(WellenContainer::new(
            hierarchy,
            Some(server_url.to_string()),
            Some(file_index),
        )))
    }

    /// Creates a new empty wave container.
    ///
    /// Should only be used as a default for serde. If no wave container is present,
    /// the `WaveData` should be None, rather than this being Empty
    #[must_use]
    pub fn __new_empty() -> Self {
        WaveContainer::Empty
    }

    // Perform tasks that are done on the main thread each frame
    pub fn tick(&self) {
        match self {
            WaveContainer::Wellen(_) => {}
            WaveContainer::Empty => {}
            WaveContainer::Cxxrtl(c) => c.lock().unwrap().tick(),
        }
    }

    #[must_use]
    pub fn wants_anti_aliasing(&self) -> bool {
        match self {
            WaveContainer::Wellen(_) => true,
            WaveContainer::Empty => true,
            // FIXME: Once we do AA on the server side, we can set this to false
            WaveContainer::Cxxrtl(_) => true,
        }
    }

    /// Returns true if all requested signals have been loaded.
    /// Used for testing to make sure the GUI is at its final state before taking a
    /// snapshot.
    #[must_use]
    pub fn is_fully_loaded(&self) -> bool {
        match self {
            WaveContainer::Wellen(f) => f.is_fully_loaded(),
            WaveContainer::Empty => true,
            WaveContainer::Cxxrtl(_) => true,
        }
    }

    /// See [`WellenContainer::view_exp`]: the exponent of the view unit of
    /// the Super-VCD store shown.  None for everything else: ticks are
    /// counts of the file's own timescale.
    #[must_use]
    pub fn view_exp(&self) -> Option<i32> {
        match self {
            WaveContainer::Wellen(f) => f.view_exp(),
            WaveContainer::Empty | WaveContainer::Cxxrtl(_) => None,
        }
    }

    /// See [`WellenContainer::view_exact`]: false when the times shown are
    /// the times of a Super-VCD store rounded down to its view unit
    #[must_use]
    pub fn view_exact(&self) -> bool {
        match self {
            WaveContainer::Wellen(f) => f.view_exact(),
            WaveContainer::Empty | WaveContainer::Cxxrtl(_) => true,
        }
    }

    /// See [`WellenContainer::file_tick_exp`]
    #[must_use]
    pub fn file_tick_exp(&self) -> Option<i32> {
        match self {
            WaveContainer::Wellen(f) => f.file_tick_exp(),
            WaveContainer::Empty | WaveContainer::Cxxrtl(_) => None,
        }
    }

    /// See [`WellenContainer::physical_unit`]
    #[must_use]
    pub fn physical_unit(&self, var: &VariableRef) -> Option<String> {
        match self {
            WaveContainer::Wellen(f) => f.physical_unit(var),
            WaveContainer::Empty | WaveContainer::Cxxrtl(_) => None,
        }
    }

    /// See [`WellenContainer::has_slopes`]: whether the signal of `var` is a
    /// real one with level + slope events, once its data is here.  `None`
    /// until then, and for containers that have no such signals.
    #[must_use]
    pub fn has_slopes(&self, var: &VariableRef) -> Option<bool> {
        match self {
            WaveContainer::Wellen(f) => f.has_slopes(var),
            WaveContainer::Empty | WaveContainer::Cxxrtl(_) => None,
        }
    }

    /// See [`WellenContainer::may_get_slopes`]: whether the signal of `var`,
    /// without slopes so far, can still come to have them.  Never for the
    /// other containers.
    #[must_use]
    pub fn may_get_slopes(&self, var: &VariableRef) -> bool {
        match self {
            WaveContainer::Wellen(f) => f.may_get_slopes(var),
            WaveContainer::Empty | WaveContainer::Cxxrtl(_) => false,
        }
    }

    /// See [`WellenContainer::signals_behind_time_table`]: true between the
    /// new time table of a follow and the arrival of the signals it loads
    /// again.  Never for the other containers (nothing is followed in place).
    #[must_use]
    pub fn signals_behind_time_table(&self) -> bool {
        match self {
            WaveContainer::Wellen(f) => f.signals_behind_time_table(),
            WaveContainer::Empty => false,
            WaveContainer::Cxxrtl(_) => false,
        }
    }

    /// Returns the full names of all variables in the design.
    #[must_use]
    pub fn variable_names(&self) -> Vec<String> {
        match self {
            WaveContainer::Wellen(f) => f.variable_names(),
            WaveContainer::Empty => vec![],
            // I don't know if we can do
            WaveContainer::Cxxrtl(_) => vec![], // FIXME: List variable names
        }
    }

    /// Return all variables (excluding parameters) in the whole design.
    #[must_use]
    pub fn variables(&self) -> Vec<VariableRef> {
        match self {
            WaveContainer::Wellen(f) => f.variables(),
            WaveContainer::Empty => vec![],
            WaveContainer::Cxxrtl(_) => vec![],
        }
    }

    /// Return all variables (excluding parameters) in a scope.
    #[must_use]
    pub fn variables_in_scope(&self, scope: &ScopeRef) -> Vec<VariableRef> {
        match self {
            WaveContainer::Wellen(f) => f.variables_in_scope(scope),
            WaveContainer::Empty => vec![],
            WaveContainer::Cxxrtl(c) => c.lock().unwrap().variables_in_module(scope),
        }
    }

    /// Return all parameters in a scope.
    #[must_use]
    pub fn parameters_in_scope(&self, scope: &ScopeRef) -> Vec<VariableRef> {
        match self {
            WaveContainer::Wellen(f) => f.parameters_in_scope(scope),
            WaveContainer::Empty => vec![],
            // No parameters in Cxxrtl
            WaveContainer::Cxxrtl(_) => vec![],
        }
    }

    /// Return true if there are no variables or parameters in the scope.
    #[must_use]
    pub fn no_variables_in_scope(&self, scope: &ScopeRef) -> bool {
        match self {
            WaveContainer::Wellen(f) => f.no_variables_in_scope(scope),
            WaveContainer::Empty => true,
            WaveContainer::Cxxrtl(c) => c.lock().unwrap().no_variables_in_module(scope),
        }
    }

    /// Loads multiple variables at once.
    ///
    /// This is useful when we want to add multiple variables in one go.
    pub fn load_variables<S: AsRef<VariableRef>, T: Iterator<Item = S>>(
        &mut self,
        variables: T,
    ) -> Result<Option<LoadSignalsCmd>> {
        match self {
            WaveContainer::Wellen(f) => f.load_variables(variables),
            WaveContainer::Empty => {
                bail!("Cannot load variables from empty container.");
            }
            WaveContainer::Cxxrtl(c) => {
                c.get_mut().unwrap().load_variables(variables);
                Ok(None)
            }
        }
    }
    /// Load all the parameters in the design so that the value can be displayed.
    pub fn load_parameters(&mut self) -> Result<Option<LoadSignalsCmd>> {
        match self {
            WaveContainer::Wellen(f) => f.load_all_params(),
            WaveContainer::Empty => {
                bail!("Cannot load parameters from empty container.");
            }
            WaveContainer::Cxxrtl(_) => {
                // Cxxrtl does not deal with parameters
                Ok(None)
            }
        }
    }

    /// Callback for when wellen signals have been loaded.
    ///
    /// Might lead to a new load variable command since new variables might
    /// have been requested in the meantime.
    ///
    /// The flag says whether a signal that was already loaded has been
    /// replaced (a store followed in place): what was derived from the old
    /// one, the analog caches, is then out of date.
    pub fn on_signals_loaded(
        &mut self,
        res: LoadSignalsResult,
    ) -> Result<(Option<LoadSignalsCmd>, bool)> {
        match self {
            WaveContainer::Wellen(f) => f.on_signals_loaded(res),
            WaveContainer::Empty => {
                bail!("on_load_signals should only be called with the wellen backend.");
            }
            WaveContainer::Cxxrtl(_) => {
                bail!("on_load_signals should only be called with the wellen backend.");
            }
        }
    }

    pub fn variable_meta<'a>(&'a self, variable: &'a VariableRef) -> Result<VariableMeta> {
        match self {
            WaveContainer::Wellen(f) => f.variable_to_meta(variable),
            WaveContainer::Empty => {
                bail!("Getting meta from empty wave container");
            }
            WaveContainer::Cxxrtl(c) => c.lock().unwrap().variable_meta(variable),
        }
    }

    /// Query the value of the variable at a certain time step.
    /// Returns `None` if we do not have any values for the variable.
    /// That generally happens if the corresponding variable is still being loaded.
    pub fn query_variable(
        &self,
        variable: &VariableRef,
        time: &BigUint,
    ) -> Result<Option<QueryResult>> {
        match self {
            WaveContainer::Wellen(f) => f.query_variable(variable, time),
            WaveContainer::Empty => {
                bail!("Querying variable from empty wave container");
            }
            WaveContainer::Cxxrtl(c) => Ok(c.lock().unwrap().query_variable(variable, time)),
        }
    }

    /// One tick of the time table as (factor, exponent of 10 s), for the
    /// slopes of real signals, which are per second.  `None` when the unit is
    /// not known, and for containers that have no such signals.
    #[must_use]
    pub fn analog_tick(&self) -> Option<(u32, i32)> {
        match self {
            WaveContainer::Wellen(f) => {
                let timescale = f.timescale()?;
                Some((timescale.factor, i32::from(timescale.unit.to_exponent()?)))
            }
            WaveContainer::Empty | WaveContainer::Cxxrtl(_) => None,
        }
    }

    pub fn signal_accessor(&self, signal_id: SignalId) -> Result<SignalAccessor> {
        match (self, signal_id) {
            (WaveContainer::Wellen(f), SignalId::Wellen(signal_ref)) => {
                Ok(SignalAccessor::Wellen(f.signal_accessor(signal_ref)?))
            }
            _ => {
                bail!("Invalid signal accessor combination");
            }
        }
    }
    /// Get the `SignalId` for a variable (canonical signal identity for cache keys)
    pub fn signal_id(&self, variable: &VariableRef) -> Result<SignalId> {
        match self {
            WaveContainer::Wellen(f) => Ok(SignalId::Wellen(f.signal_ref(variable)?)),
            WaveContainer::Empty => {
                bail!("No signal data");
            }
            WaveContainer::Cxxrtl(_) => {
                bail!("Not supported for Cxxrtl yet");
            }
        }
    }

    /// Check if a signal is already loaded (data available)
    #[must_use]
    pub fn is_signal_loaded(&self, signal_id: &SignalId) -> bool {
        match (self, signal_id) {
            (WaveContainer::Wellen(f), SignalId::Wellen(signal_ref)) => {
                f.is_signal_loaded(*signal_ref)
            }
            _ => false,
        }
    }

    #[cfg(not(target_arch = "wasm32"))]
    /// Prepares an owned snapshot of `variables` (and only the scopes needed to reach
    /// them) that can later be written out to an FST file, e.g. from a background task.
    pub(crate) fn prepare_fst_export(&self, variables: &[VariableRef]) -> Result<FstExport> {
        match self {
            WaveContainer::Wellen(f) => Ok(FstExport::Wellen(f.prepare_fst_export(variables)?)),
            WaveContainer::Empty => {
                bail!("No waveform data to export");
            }
            WaveContainer::Cxxrtl(_) => {
                bail!("Exporting to FST is not supported for Cxxrtl");
            }
        }
    }

    /// Looks up the variable _by name_ and returns a new reference with an updated `id` if the variable is found.
    #[must_use]
    pub fn update_variable_ref(&self, variable: &VariableRef) -> Option<VariableRef> {
        match self {
            WaveContainer::Wellen(f) => f.update_variable_ref(variable),
            WaveContainer::Empty => None,
            WaveContainer::Cxxrtl(_) => None,
        }
    }

    /// Returns the full names of all scopes in the design.
    #[must_use]
    pub fn scope_names(&self) -> Vec<String> {
        match self {
            WaveContainer::Wellen(f) => f.scope_names(),
            WaveContainer::Empty => vec![],
            WaveContainer::Cxxrtl(c) => c
                .lock()
                .unwrap()
                .modules()
                .iter()
                .map(|m| m.strs().last().cloned().unwrap_or("root".to_string()))
                .collect(),
        }
    }

    /// Returns the full names of all array scopes in the design.
    #[must_use]
    pub fn array_names(&self) -> Vec<String> {
        match self {
            WaveContainer::Wellen(f) => f.array_scope_names(),
            WaveContainer::Empty => vec![],
            WaveContainer::Cxxrtl(_) => vec![],
        }
    }

    #[must_use]
    pub fn metadata(&self) -> MetaData {
        match self {
            WaveContainer::Wellen(f) => f.metadata(),
            WaveContainer::Empty => MetaData {
                date: None,
                version: None,
                timescale: TimeScale {
                    unit: TimeUnit::None,
                    multiplier: None,
                },
            },
            WaveContainer::Cxxrtl(_) => {
                MetaData {
                    date: None,
                    version: None,
                    timescale: TimeScale {
                        // Cxxrtl always uses FemtoSeconds
                        unit: TimeUnit::FemtoSeconds,
                        multiplier: None,
                    },
                }
            }
        }
    }

    #[must_use]
    pub fn root_scopes(&self) -> Vec<ScopeRef> {
        match self {
            WaveContainer::Wellen(f) => f.root_scopes(),
            WaveContainer::Empty => vec![],
            WaveContainer::Cxxrtl(c) => c.lock().unwrap().root_modules(),
        }
    }

    pub fn child_scopes(&self, scope: &ScopeRef) -> Result<Vec<ScopeRef>> {
        match self {
            WaveContainer::Wellen(f) => f.child_scopes(scope),
            WaveContainer::Empty => {
                bail!("Getting child modules from empty wave container");
            }
            WaveContainer::Cxxrtl(c) => Ok(c.lock().unwrap().child_scopes(scope)),
        }
    }

    #[must_use]
    pub fn max_timestamp(&self) -> Option<BigUint> {
        match self {
            WaveContainer::Wellen(f) => f.max_timestamp(),
            WaveContainer::Empty => None,
            WaveContainer::Cxxrtl(c) => c
                .lock()
                .unwrap()
                .max_displayed_timestamp()
                .map(|t| t.as_femtoseconds()),
        }
    }
    #[must_use]
    pub fn min_timestamp(&self) -> Option<BigUint> {
        match self {
            WaveContainer::Wellen(f) => f.min_timestamp(),
            WaveContainer::Empty => None,
            WaveContainer::Cxxrtl(_) => None,
        }
    }

    #[must_use]
    pub fn scope_exists(&self, scope: &ScopeRef) -> bool {
        match self {
            WaveContainer::Wellen(f) => f.scope_exists(scope),
            WaveContainer::Empty => false,
            WaveContainer::Cxxrtl(c) => c.lock().unwrap().module_exists(scope),
        }
    }

    #[must_use]
    /// True if scope is a compound variable
    pub fn scope_is_variable(&self, scope: &ScopeRef) -> bool {
        match self {
            WaveContainer::Wellen(f) => f.scope_is_variable(scope),
            WaveContainer::Empty => false,
            WaveContainer::Cxxrtl(_) => false, // TODO: Check if scope is variable
        }
    }

    #[must_use]
    /// True if scope is an array
    pub fn scope_is_array(&self, scope: &ScopeRef) -> bool {
        match self {
            WaveContainer::Wellen(f) => f.scope_is_array(scope),
            WaveContainer::Empty => false,
            WaveContainer::Cxxrtl(_) => false, // TODO: Check if scope is array
        }
    }

    /// Returns a human readable string with information about a scope.
    /// The scope name itself should not be included, since it will be prepended automatically.
    #[must_use]
    pub fn get_scope_tooltip_data(&self, scope: &ScopeRef) -> String {
        match self {
            WaveContainer::Wellen(f) => f.get_scope_tooltip_data(scope),
            WaveContainer::Empty => String::new(),
            // FIXME: Tooltip
            WaveContainer::Cxxrtl(_) => String::new(),
        }
    }

    /// Returns the scope type for a given scope.
    /// Returns `None` for backends that don't support scope types
    #[must_use]
    pub fn get_scope_type(&self, scope: &ScopeRef) -> Option<wellen::ScopeType> {
        match self {
            WaveContainer::Wellen(f) => f.get_scope_type(scope),
            WaveContainer::Empty | WaveContainer::Cxxrtl(_) => None,
        }
    }

    /// Returns the simulation status for this wave source if it exists.
    ///
    /// Wave sources which have no simulation status should return None here,
    /// otherwise buttons for controlling simulation will be shown
    #[must_use]
    pub fn simulation_status(&self) -> Option<SimulationStatus> {
        match self {
            WaveContainer::Wellen(_) => self.simulation_info().and_then(|i| i.status()),
            WaveContainer::Empty => None,
            WaveContainer::Cxxrtl(c) => c.lock().unwrap().simulation_status(),
        }
    }

    /// The simulation behind this wave source, if there is one: a CXXRTL
    /// server, or a live run writing a Super-VCD store (also one that cannot
    /// be controlled from here).  The toolbar's Simulation group shows it.
    #[must_use]
    pub fn simulation_info(&self) -> Option<SimulationInfo> {
        match self {
            #[cfg(all(not(windows), not(target_arch = "wasm32")))]
            WaveContainer::Wellen(f) => f.simulation_info(),
            #[cfg(any(windows, target_arch = "wasm32"))]
            WaveContainer::Wellen(_) => None,
            WaveContainer::Empty => None,
            WaveContainer::Cxxrtl(c) => c
                .lock()
                .unwrap()
                .simulation_status()
                .map(SimulationInfo::of_status),
        }
    }

    /// If [`WaveContainer::simulation_status`] is `Some(SimulationStatus::Paused)`, attempt to unpause the
    /// simulation otherwise does nothing
    pub fn unpause_simulation(&self) {
        match self {
            #[cfg(all(not(windows), not(target_arch = "wasm32")))]
            WaveContainer::Wellen(f) => f.svcd_command("run", |c| c.run()),
            #[cfg(any(windows, target_arch = "wasm32"))]
            WaveContainer::Wellen(_) => {}
            WaveContainer::Empty => {}
            WaveContainer::Cxxrtl(c) => c.lock().unwrap().unpause(),
        }
    }

    /// See [`WaveContainer::unpause_simulation`].  A live Super-VCD run is
    /// paused with a lease: it goes on by itself if Surfer exits.
    pub fn pause_simulation(&self) {
        match self {
            #[cfg(all(not(windows), not(target_arch = "wasm32")))]
            WaveContainer::Wellen(f) => f.svcd_command("pause", |c| c.pause(true)),
            #[cfg(any(windows, target_arch = "wasm32"))]
            WaveContainer::Wellen(_) => {}
            WaveContainer::Empty => {}
            WaveContainer::Cxxrtl(c) => c.lock().unwrap().pause(),
        }
    }

    /// Run `n` time steps, then pause (a live Super-VCD run; leased)
    pub fn step_simulation(&self, n: u64) {
        match self {
            #[cfg(all(not(windows), not(target_arch = "wasm32")))]
            WaveContainer::Wellen(f) => f.svcd_command("step", |c| c.step(n.max(1))),
            #[cfg(any(windows, target_arch = "wasm32"))]
            WaveContainer::Wellen(_) => {}
            WaveContainer::Empty => {}
            WaveContainer::Cxxrtl(_) => {
                tracing::warn!("Stepping {n} time steps is not supported for CXXRTL");
            }
        }
    }

    /// Run until `ticks` (of the waveform's timescale), then pause (a live
    /// Super-VCD run; leased)
    pub fn run_simulation_until(&self, ticks: &BigUint) {
        match self {
            #[cfg(all(not(windows), not(target_arch = "wasm32")))]
            WaveContainer::Wellen(f) => f.svcd_run_until(ticks),
            #[cfg(any(windows, target_arch = "wasm32"))]
            WaveContainer::Wellen(_) => {}
            WaveContainer::Empty => {}
            WaveContainer::Cxxrtl(c) => c.lock().unwrap().run_until(ticks.clone()),
        }
    }

    /// Pause without a lease: the run stays paused after Surfer exits,
    /// until someone resumes it
    pub fn hold_simulation(&self) {
        match self {
            #[cfg(all(not(windows), not(target_arch = "wasm32")))]
            WaveContainer::Wellen(f) => f.svcd_command("hold", |c| c.pause(false)),
            #[cfg(any(windows, target_arch = "wasm32"))]
            WaveContainer::Wellen(_) => {}
            WaveContainer::Empty => {}
            WaveContainer::Cxxrtl(c) => c.lock().unwrap().pause(),
        }
    }

    /// End the run gracefully (a live Super-VCD run)
    pub fn stop_simulation(&self) {
        match self {
            #[cfg(all(not(windows), not(target_arch = "wasm32")))]
            WaveContainer::Wellen(f) => f.svcd_command("stop", |c| c.stop()),
            #[cfg(any(windows, target_arch = "wasm32"))]
            WaveContainer::Wellen(_) => {}
            WaveContainer::Empty => {}
            WaveContainer::Cxxrtl(_) => {
                tracing::warn!("Stopping the simulation is not supported for CXXRTL");
            }
        }
    }

    /// `ticks` of the waveform's timescale in writer units of the live
    /// Super-VCD run on screen
    #[cfg(all(not(windows), not(target_arch = "wasm32")))]
    #[must_use]
    pub fn svcd_units_of(&self, ticks: &BigUint) -> Option<u64> {
        match self {
            WaveContainer::Wellen(f) => f.svcd_to_units(ticks),
            _ => None,
        }
    }

    /// The store variables behind `vars` (sorted, without repeats; those
    /// the live run does not record at all are left out)
    #[cfg(all(not(windows), not(target_arch = "wasm32")))]
    #[must_use]
    pub fn svcd_units_of_vars(&self, vars: &[VariableRef]) -> Vec<u32> {
        match self {
            WaveContainer::Wellen(f) => {
                let mut units: Vec<u32> = vars.iter().filter_map(|v| f.svcd_unit_of(v)).collect();
                units.sort_unstable();
                units.dedup();
                units
            }
            _ => vec![],
        }
    }

    /// Asks the live run to record store variables `units` from now on,
    /// or to stop recording them (`on` false)
    #[cfg(all(not(windows), not(target_arch = "wasm32")))]
    pub fn svcd_select(&self, units: &[u32], on: bool) {
        if let WaveContainer::Wellen(f) = self {
            let what = if on { "record" } else { "stop recording" };
            f.svcd_command(what, |c| c.select(units, on));
        }
    }

    /// A time of two Super-VCD stores shown as one (`diff_with`), in ticks
    /// of their time table; None when no pair is shown
    #[cfg(all(not(windows), not(target_arch = "wasm32")))]
    #[must_use]
    pub fn svcd_pair_ticks(&self, t: svcd::Time) -> Option<u64> {
        match self {
            WaveContainer::Wellen(f) => f.svcd_pair_ticks(t),
            _ => None,
        }
    }

    /// Whether the live run writing the store on screen records `var`
    /// (None: no such run, a writer that cannot select, or a variable it
    /// does not have)
    #[must_use]
    pub fn recording_mark(&self, var: &VariableRef) -> Option<RecordMark> {
        match self {
            #[cfg(all(not(windows), not(target_arch = "wasm32")))]
            WaveContainer::Wellen(f) => f.recording_mark(var),
            _ => {
                let _ = var;
                None
            }
        }
    }

    /// Whether the variables of the live run on screen are marked as
    /// recorded or not (its writer can select)
    #[must_use]
    pub fn has_recording_marks(&self) -> bool {
        self.simulation_info()
            .is_some_and(|i| i.recording.is_some())
    }

    /// See [`WellenContainer::set_svcd_live`]
    #[cfg(all(not(windows), not(target_arch = "wasm32")))]
    pub fn set_svcd_live(&mut self, live: Option<std::sync::Arc<crate::svcd_live::SvcdLive>>) {
        if let WaveContainer::Wellen(inner) = self {
            inner.set_svcd_live(live);
        }
    }

    /// Called for `wellen` container, when the body of the waveform file has been parsed.
    /// See [`WellenContainer::svcd_refresh`]
    #[cfg(all(not(windows), not(target_arch = "wasm32")))]
    #[allow(clippy::type_complexity)]
    pub fn svcd_refresh(
        &mut self,
        snap: svcd::Snapshot,
    ) -> std::result::Result<(Option<LoadSignalsCmd>, Option<(i32, i32)>), svcd::Snapshot> {
        match self {
            WaveContainer::Wellen(inner) => inner.svcd_refresh(snap),
            _ => Err(snap),
        }
    }

    pub fn wellen_add_body(&mut self, body: BodyResult) -> Result<Option<LoadSignalsCmd>> {
        match self {
            WaveContainer::Wellen(inner) => inner.add_body(body),
            _ => {
                bail!("Should never call this function on a non wellen container!");
            }
        }
    }

    #[must_use]
    pub fn body_loaded(&self) -> bool {
        match self {
            WaveContainer::Wellen(inner) => inner.body_loaded(),
            WaveContainer::Empty => true,
            WaveContainer::Cxxrtl(_) => true,
        }
    }

    /// Returns true if this wave container supports analog rendering options in the GUI.
    /// Currently only the wellen backend (VCD/FST/GHW) supports analog rendering.
    #[must_use]
    pub fn supports_analog(&self) -> bool {
        matches!(self, WaveContainer::Wellen(_))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn extract_index_with_valid_index() {
        let (name, index) = extract_index("signal[5]");
        assert_eq!(name, "signal");
        assert_eq!(index, Some(5));
    }

    #[test]
    fn extract_index_with_zero_index() {
        let (name, index) = extract_index("data[0]");
        assert_eq!(name, "data");
        assert_eq!(index, Some(0));
    }

    #[test]
    fn extract_index_with_negative_index() {
        let (name, index) = extract_index("array[-1]");
        assert_eq!(name, "array");
        assert_eq!(index, Some(-1));
    }

    #[test]
    fn extract_index_with_large_number() {
        let (name, index) = extract_index("mem[999999]");
        assert_eq!(name, "mem");
        assert_eq!(index, Some(999999));
    }

    #[test]
    fn extract_index_no_brackets() {
        let (name, index) = extract_index("simple_signal");
        assert_eq!(name, "simple_signal");
        assert_eq!(index, None);
    }

    #[test]
    fn extract_index_empty_brackets() {
        let (name, index) = extract_index("signal[]");
        assert_eq!(name, "signal[]");
        assert_eq!(index, None);
    }

    #[test]
    fn extract_index_non_numeric_index() {
        let (name, index) = extract_index("signal[abc]");
        assert_eq!(name, "signal[abc]");
        assert_eq!(index, None);
    }

    #[test]
    fn extract_index_only_opening_bracket() {
        let (name, index) = extract_index("signal[5");
        assert_eq!(name, "signal[5");
        assert_eq!(index, None);
    }

    #[test]
    fn extract_index_only_closing_bracket() {
        let (name, index) = extract_index("signal5]");
        assert_eq!(name, "signal5]");
        assert_eq!(index, None);
    }

    #[test]
    fn extract_index_multiple_brackets() {
        let (name, index) = extract_index("array[3][5]");
        assert_eq!(name, "array[3]");
        assert_eq!(index, Some(5));
    }

    #[test]
    fn extract_index_with_dot_notation() {
        let (name, index) = extract_index("struct.field[10]");
        assert_eq!(name, "struct.field");
        assert_eq!(index, Some(10));
    }

    #[test]
    fn extract_index_bracket_at_start() {
        let (name, index) = extract_index("[5]signal");
        assert_eq!(name, "[5]signal");
        assert_eq!(index, None);
    }

    #[test]
    fn extract_index_no_text() {
        let (name, index) = extract_index("[5]");
        assert_eq!(name, "[5]");
        assert_eq!(index, None);
    }
}
