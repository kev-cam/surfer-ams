use std::collections::{HashMap, HashSet};
use std::fmt::Write;
use std::sync::Arc;

use derive_more::Debug;
use eyre::{Result, anyhow, bail};
use num::{BigUint, ToPrimitive};
use surfer_translation_types::{
    VariableDirection, VariableEncoding, VariableIndex, VariableType, VariableValue,
};
use tracing::warn;
use wellen::{
    FileFormat, Hierarchy, ScopeType, Signal, SignalEncoding, SignalRef, SignalSource, Time,
    TimeTable, TimeTableIdx, Timescale, TimescaleUnit, Var, VarRef, VarType,
};

use crate::time::{TimeScale, TimeUnit};
use crate::variable_direction::VariableDirectionExt;
use crate::variable_index::VariableIndexExt;
use crate::wave_container::{
    MetaData, QueryResult, ScopeId, ScopeRef, ScopeRefExt, VarId, VariableMeta, VariableRef,
    VariableRefExt,
};

static UNIQUE_ID_COUNT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

#[derive(Debug)]
pub struct WellenContainer {
    #[debug(skip)]
    pub(crate) hierarchy: std::sync::Arc<Hierarchy>,
    /// the url of a remote server, None if waveforms are loaded locally
    server: Option<String>,
    /// selected file index on the remote server, None for local waveforms
    remote_file_index: Option<usize>,
    scopes: Vec<String>,
    vars: Vec<String>,
    varrefs: Vec<VariableRef>,
    pub(crate) signals: HashMap<SignalRef, Arc<Signal>>,
    /// keeps track of signals that need to be loaded once the body of the waveform file has been loaded
    signals_to_be_loaded: HashSet<SignalRef>,
    pub(crate) time_table: Arc<TimeTable>,
    #[debug(skip)]
    source: Option<Source>,
    unique_id: u64,
    body_loaded: bool,
    /// True from a follow's new time table until the signals it queued to be
    /// loaded again have come in: the signals shown are older than the time
    /// table (see `signals_behind_time_table`)
    signals_behind: bool,
    /// The view unit of the Super-VCD store shown: the unit of its time
    /// table and of every signal loaded from it, which is not the unit its
    /// header declares (a store has segments in finer units).  None: the
    /// hierarchy's own timescale holds (a store of plain records, every
    /// other format).  It can change when a growing store is followed.
    svcd_view: Option<Timescale>,
    /// The same as an exponent: one tick is `10^exp` s
    svcd_view_exp: Option<i32>,
    /// False when the view unit is coarser than the times of the store (its
    /// run does not fit 63 bits of its finest unit): the times shown are
    /// rounded down to view ticks.  See [`Self::view_exact`].
    svcd_view_exact: bool,
    /// The live run writing the Super-VCD store shown, if any (shared with
    /// `SystemState`, which keeps it across reloads of the store)
    #[cfg(all(not(windows), not(target_arch = "wasm32")))]
    #[debug(skip)]
    svcd_live: Option<Arc<crate::svcd_live::SvcdLive>>,
    /// The latest snapshot of the Super-VCD store shown, for its variable
    /// numbers (`source` is away while signals load)
    #[cfg(all(not(windows), not(target_arch = "wasm32")))]
    #[debug(skip)]
    svcd_map: Option<svcd::Snapshot>,
    /// Two stores shown as one (`diff_with`): for the units of their
    /// signals and the ticks of their times (`source` is away while
    /// signals load)
    #[cfg(all(not(windows), not(target_arch = "wasm32")))]
    #[debug(skip)]
    svcd_pair: Option<Arc<svcd::Pair>>,
    /// What a followed store has gained, for the signals loaded: to go out
    /// with the next load (see [`SvcdAppend`])
    #[cfg(all(not(windows), not(target_arch = "wasm32")))]
    #[debug(skip)]
    svcd_append: Option<SvcdAppend>,
    /// For tests: how many loads brought signals up by appending
    #[cfg(test)]
    pub(crate) svcd_appends: usize,
}

/// Returned by `load_variables` if we want to load the variables on a background thread.
/// This struct is currently only used by wellen
pub struct LoadSignalsCmd {
    signals: Vec<SignalRef>,
    from_unique_id: u64,
    payload: LoadSignalPayload,
    /// Signals already loaded to be brought up to a store that has grown
    #[cfg(all(not(windows), not(target_arch = "wasm32")))]
    svcd_append: Option<SvcdAppend>,
}

/// The signals loaded from a Super-VCD store that has grown since, and what
/// it has gained: a load reads only that ([`svcd::Snapshot::load_since`]),
/// and the signals are appended to where they are held
/// ([`wellen::Signal::append`]), instead of being read again from the start.
#[cfg(all(not(windows), not(target_arch = "wasm32")))]
pub struct SvcdAppend {
    since: svcd::Since,
    ids: Vec<SignalRef>,
}

/// What a load made of a [`SvcdAppend`]: the new part of each signal, or
/// (if that could not be read) the whole signals
#[cfg(all(not(windows), not(target_arch = "wasm32")))]
pub struct SvcdAppended {
    redo: u32,
    back: u32,
    pieces: Vec<Signal>,
    whole: Vec<Signal>,
}

#[cfg(all(not(windows), not(target_arch = "wasm32")))]
impl SvcdAppend {
    /// How many signals it brings up
    #[must_use]
    pub fn len(&self) -> usize {
        self.ids.len()
    }

    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.ids.is_empty()
    }

    /// Reads the new part of the signals from `source`, the snapshot the
    /// store has grown into; if that fails, the whole signals
    #[must_use]
    pub fn run(self, source: &Source) -> SvcdAppended {
        let Source::Svcd(snap) = source else {
            unreachable!("an append is made only for a store");
        };
        let (redo, back) = (self.since.redo, self.since.back);
        match snap.load_since(&self.since, &self.ids) {
            Ok(pieces) => SvcdAppended {
                redo,
                back,
                pieces,
                whole: Vec::new(),
            },
            Err(e) => {
                tracing::warn!("{e}: loading the signals again");
                SvcdAppended {
                    redo,
                    back,
                    pieces: Vec::new(),
                    whole: snap.load_signals(&self.ids).unwrap_or_else(|e| {
                        tracing::error!("{e}");
                        Vec::new()
                    }),
                }
            }
        }
    }
}

pub enum HeaderResult {
    /// Result of locally parsing the header of a waveform file with wellen from a file.
    LocalFile(Box<wellen::viewers::HeaderResult<std::io::BufReader<std::fs::File>>>),
    /// Result of locally parsing the header of a waveform file with wellen from bytes.
    LocalBytes(Box<wellen::viewers::HeaderResult<std::io::Cursor<Vec<u8>>>>),
    /// Result of querying a remote surfer server (which has used wellen).
    Remote(std::sync::Arc<Hierarchy>, FileFormat, String, usize),
    /// The hierarchy of a Super-VCD store (libsvcd).
    #[cfg(all(not(windows), not(target_arch = "wasm32")))]
    Svcd(Box<svcd::Header>),
    /// The hierarchy of two Super-VCD stores shown as one (`diff_with`)
    #[cfg(all(not(windows), not(target_arch = "wasm32")))]
    SvcdPair(Box<svcd::PairHeader>),
}

/// Where a local waveform's signals come from.
pub enum Source {
    /// wellen's own, from parsing the body
    Wellen(SignalSource),
    /// A Super-VCD store as far as it had got: signals are read from its
    /// segments when they are asked for
    #[cfg(all(not(windows), not(target_arch = "wasm32")))]
    Svcd(svcd::Snapshot),
    /// Two stores as one (`diff_with`), as far as each had got
    #[cfg(all(not(windows), not(target_arch = "wasm32")))]
    SvcdPair(Arc<svcd::Pair>),
}

impl Source {
    pub fn load_signals(
        &mut self,
        ids: &[SignalRef],
        hierarchy: &Hierarchy,
        multi_threaded: bool,
    ) -> Vec<Signal> {
        match self {
            Source::Wellen(s) => s.load_signals(ids, hierarchy, multi_threaded),
            #[cfg(all(not(windows), not(target_arch = "wasm32")))]
            Source::Svcd(snap) => snap.load_signals(ids).unwrap_or_else(|e| {
                tracing::error!("{e}");
                Vec::new()
            }),
            #[cfg(all(not(windows), not(target_arch = "wasm32")))]
            Source::SvcdPair(pair) => pair.load_signals(ids).unwrap_or_else(|e| {
                tracing::error!("{e}");
                Vec::new()
            }),
        }
    }
}

pub enum BodyResult {
    /// Result of locally parsing the body of a waveform file with wellen.
    Local(wellen::viewers::BodyResult),
    /// A Super-VCD store: its time table now, signals on demand.
    #[cfg(all(not(windows), not(target_arch = "wasm32")))]
    Svcd(svcd::Snapshot),
    /// Two stores as one (`diff_with`)
    #[cfg(all(not(windows), not(target_arch = "wasm32")))]
    SvcdPair(Arc<svcd::Pair>),
    /// Result of querying a remote surfer server (which has used wellen).
    Remote(Vec<wellen::Time>, String),
}

pub enum LoadSignalPayload {
    Local(Source, std::sync::Arc<Hierarchy>),
    Remote(String, usize),
}

impl LoadSignalsCmd {
    /// The signals already loaded that are to be brought up to a store that
    /// has grown: [`SvcdAppend::run`] on the source of the payload, with
    /// the result in [`LoadSignalsResult::with_svcd_appended`]
    #[cfg(all(not(windows), not(target_arch = "wasm32")))]
    pub fn take_svcd_append(&mut self) -> Option<SvcdAppend> {
        self.svcd_append.take()
    }

    #[must_use]
    pub fn destruct(self) -> (Vec<SignalRef>, u64, LoadSignalPayload) {
        (self.signals, self.from_unique_id, self.payload)
    }
}

pub struct LoadSignalsResult {
    source: Option<Source>,
    server: Option<String>,
    signals: Vec<Signal>,
    from_unique_id: u64,
    #[cfg(all(not(windows), not(target_arch = "wasm32")))]
    svcd_appended: Option<SvcdAppended>,
}

impl LoadSignalsResult {
    #[must_use]
    pub fn local(source: Source, signals: Vec<Signal>, from_unique_id: u64) -> Self {
        Self {
            source: Some(source),
            server: None,
            signals,
            from_unique_id,
            #[cfg(all(not(windows), not(target_arch = "wasm32")))]
            svcd_appended: None,
        }
    }

    /// With what a [`SvcdAppend`] of the load made
    #[cfg(all(not(windows), not(target_arch = "wasm32")))]
    #[must_use]
    pub fn with_svcd_appended(mut self, appended: Option<SvcdAppended>) -> Self {
        self.svcd_appended = appended;
        self
    }

    #[must_use]
    pub fn remote(server: String, signals: Vec<Signal>, from_unique_id: u64) -> Self {
        Self {
            source: None,
            server: Some(server),
            signals,
            from_unique_id,
            #[cfg(all(not(windows), not(target_arch = "wasm32")))]
            svcd_appended: None,
        }
    }

    #[must_use]
    pub fn len(&self) -> usize {
        #[cfg(all(not(windows), not(target_arch = "wasm32")))]
        if let Some(a) = &self.svcd_appended {
            return self.signals.len() + a.pieces.len() + a.whole.len();
        }
        self.signals.len()
    }

    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }
}

#[must_use]
pub fn convert_format(format: FileFormat) -> crate::WaveFormat {
    match format {
        FileFormat::Vcd => crate::WaveFormat::Vcd,
        FileFormat::Fst => crate::WaveFormat::Fst,
        FileFormat::Ghw => crate::WaveFormat::Ghw,
        FileFormat::Unknown => unreachable!("should never get here"),
    }
}

impl WellenContainer {
    pub fn new(
        hierarchy: std::sync::Arc<Hierarchy>,
        server: Option<String>,
        remote_file_index: Option<usize>,
    ) -> Self {
        // generate a list of names for all variables and scopes since they will be requested by the parser
        let h = &hierarchy;
        let scopes = h
            .all_scopes()
            .map(|r| h[r].full_name(h))
            .collect::<Vec<_>>();
        let vars: Vec<String> = h
            .all_vars()
            .map(|r| {
                let r = &h[r];
                if let Some(i) = r.index()
                    && i.width() == 1
                {
                    format!("{}[{}]", r.full_name(h), i.lsb())
                } else {
                    r.full_name(h)
                }
            })
            .collect::<Vec<_>>();
        let varrefs = vars
            .iter()
            .enumerate()
            .filter_map(|(n, name)| {
                let r = VarRef::from_index(n).unwrap();
                let var = &h[r];
                if var.var_type().is_parameter() {
                    None
                } else {
                    Some(VariableRef::from_hierarchy_string_with_id(
                        name,
                        VarId::Wellen(r),
                    ))
                }
            })
            .collect::<Vec<_>>();

        let unique_id = UNIQUE_ID_COUNT.fetch_add(1, std::sync::atomic::Ordering::SeqCst);

        Self {
            hierarchy,
            server,
            remote_file_index,
            scopes,
            vars,
            varrefs,
            signals: HashMap::new(),
            signals_to_be_loaded: HashSet::new(),
            time_table: Arc::new(vec![]),
            source: None,
            unique_id,
            body_loaded: false,
            signals_behind: false,
            svcd_view: None,
            svcd_view_exp: None,
            svcd_view_exact: true,
            #[cfg(all(not(windows), not(target_arch = "wasm32")))]
            svcd_live: None,
            #[cfg(all(not(windows), not(target_arch = "wasm32")))]
            svcd_map: None,
            #[cfg(all(not(windows), not(target_arch = "wasm32")))]
            svcd_pair: None,
            #[cfg(all(not(windows), not(target_arch = "wasm32")))]
            svcd_append: None,
            #[cfg(test)]
            svcd_appends: 0,
        }
    }

    #[must_use]
    pub fn body_loaded(&self) -> bool {
        self.body_loaded
    }

    pub fn add_body(&mut self, body: BodyResult) -> Result<Option<LoadSignalsCmd>> {
        if self.body_loaded {
            bail!("Did we just parse the body twice? That should not happen!");
        }
        match body {
            BodyResult::Local(body) => {
                if self.server.is_some() {
                    bail!(
                        "We are connected to a server, but also received the result of parsing a file locally. Something is going wrong here!"
                    );
                }
                self.time_table = Arc::new(body.time_table);
                self.source = Some(Source::Wellen(body.source));
            }
            #[cfg(all(not(windows), not(target_arch = "wasm32")))]
            BodyResult::Svcd(snap) => {
                self.set_svcd_view(&snap);
                self.time_table = Arc::new(snap.time_table());
                self.svcd_map = Some(snap.clone());
                self.source = Some(Source::Svcd(snap));
            }
            #[cfg(all(not(windows), not(target_arch = "wasm32")))]
            BodyResult::SvcdPair(pair) => {
                self.svcd_view = Some(pair.view_timescale());
                self.svcd_view_exp = Some(pair.view_exp());
                self.svcd_view_exact = pair.view_exact();
                self.time_table = Arc::new(pair.time_table());
                self.svcd_pair = Some(pair.clone());
                self.source = Some(Source::SvcdPair(pair));
            }
            BodyResult::Remote(time_table, server) => {
                if let Some(old) = &self.server {
                    if old != &server {
                        bail!("Inconsistent server URLs: {old} vs. {server}");
                    }
                } else {
                    bail!("Missing server URL!");
                }
                self.time_table = Arc::new(time_table);
            }
        }
        self.body_loaded = true;

        // we might have to load some signals that the user has already added while the
        // body of the waveform file was being parser
        Ok(self.load_signals(&[]))
    }

    /// Takes the view unit of a snapshot: from here on the time table and
    /// the signals are to be those of this snapshot
    #[cfg(all(not(windows), not(target_arch = "wasm32")))]
    fn set_svcd_view(&mut self, snap: &svcd::Snapshot) {
        self.svcd_view = snap.view_timescale();
        self.svcd_view_exp = snap.view_exp();
        self.svcd_view_exact = snap.view_exact();
    }

    /// Takes in a newer snapshot of the Super-VCD store this container
    /// shows: its time table, and the signals already loaded are loaded
    /// again from it.  Until they are, the old ones stay (an older time
    /// table is the start of a newer one).  Gives the snapshot back if
    /// this is not such a container, or a load is under way.
    ///
    /// A snapshot a run has grown into can have another view unit than the
    /// one before (a segment in a finer unit has arrived).  Then the signals
    /// loaded are dropped at once -- their times are ticks of the old unit,
    /// which mean nothing against the new time table -- and the old and the
    /// new exponent (`10^exp` s a tick) are returned with the load command:
    /// every tick kept outside this container has to be rescaled
    /// (`SystemState::rescale_time`).
    #[cfg(all(not(windows), not(target_arch = "wasm32")))]
    #[allow(clippy::type_complexity)]
    pub fn svcd_refresh(
        &mut self,
        snap: svcd::Snapshot,
    ) -> std::result::Result<(Option<LoadSignalsCmd>, Option<(i32, i32)>), svcd::Snapshot> {
        if !self.body_loaded || !matches!(self.source, Some(Source::Svcd(_))) {
            return Err(snap);
        }
        let before = self.tick_exp();
        let unit_changed = snap.view_exp() != self.svcd_view_exp;
        // what the snapshot shown has gained, if only that can be read
        let since = match &self.source {
            Some(Source::Svcd(base)) if !unit_changed => snap
                .since(base, &self.time_table)
                .map(|since| (since, snap.extent() == base.extent())),
            _ => None,
        };
        self.set_svcd_view(&snap);
        self.svcd_map = Some(snap.clone());
        if let Some((since, same_data)) = since {
            return Ok((self.follow_since(since, same_data, snap), None));
        }
        let cmd = self.follow(snap.time_table(), Source::Svcd(snap));
        if !unit_changed {
            return Ok((cmd, None));
        }
        // (`follow` has queued them, and the load command has them)
        self.signals.clear();
        let change = match (before, self.tick_exp()) {
            (Some(old), Some(new)) if old != new => Some((old, new)),
            _ => None,
        };
        Ok((cmd, change))
    }

    /// Takes in a longer run of what is shown: its time table now, and the
    /// signals already loaded are queued to be loaded again from `source`.
    /// Until they have come in they are behind the time table.
    #[cfg(any(test, all(not(windows), not(target_arch = "wasm32"))))]
    fn follow(&mut self, time_table: TimeTable, source: Source) -> Option<LoadSignalsCmd> {
        self.time_table = Arc::new(time_table);
        self.source = Some(source);
        let loaded: Vec<SignalRef> = self.signals.keys().copied().collect();
        if !loaded.is_empty() {
            self.signals_behind = true;
        }
        self.signals_to_be_loaded.extend(loaded);
        self.load_signals(&[])
    }

    /// Takes in a store that has grown into `snap`, of which `since` is what
    /// it gained: the new entries of the time table now, and the signals
    /// loaded are queued to have that appended.  `same_data`: the store has
    /// not grown (only the time the run has reached has moved), so the
    /// signals stay as they are.
    #[cfg(all(not(windows), not(target_arch = "wasm32")))]
    fn follow_since(
        &mut self,
        since: svcd::Since,
        same_data: bool,
        snap: svcd::Snapshot,
    ) -> Option<LoadSignalsCmd> {
        // (in place, unless something holds the table: then a copy)
        Arc::make_mut(&mut self.time_table).extend_from_slice(&since.table);
        self.source = Some(Source::Svcd(snap));
        let mut ids: Vec<SignalRef> = self.signals.keys().copied().collect();
        if !ids.is_empty() && !same_data {
            ids.sort();
            self.signals_behind = true;
            self.svcd_append = Some(SvcdAppend { since, ids });
        }
        self.load_signals(&[])
    }

    /// For tests: what `svcd_refresh` does for a store, with a body made by
    /// `wellen::Encoder` (a longer run with the same hierarchy)
    #[cfg(test)]
    pub(crate) fn follow_body(
        &mut self,
        body: wellen::viewers::BodyResult,
    ) -> Option<LoadSignalsCmd> {
        assert!(self.body_loaded && self.source.is_some());
        self.follow(body.time_table, Source::Wellen(body.source))
    }

    /// The unit of the time table: the view unit of a Super-VCD store that
    /// has one, else the timescale the file declares.  This is the one place
    /// a timescale is read for anything that depends on what a tick is worth
    /// (the time axis and every time shown, the value of a level + slope
    /// event, the analog cache, an export): `hierarchy.timescale()` is what
    /// the header says, which for a store is not what its times count.
    #[must_use]
    pub fn timescale(&self) -> Option<Timescale> {
        self.svcd_view.or_else(|| self.hierarchy.timescale())
    }

    /// The exponent of the view unit of the Super-VCD store shown (one tick
    /// is `10^exp` s).  None: the ticks are counts of the file's own
    /// timescale (a store of plain records, every other format).
    #[must_use]
    pub fn view_exp(&self) -> Option<i32> {
        self.svcd_view_exp
    }

    /// False when the times shown are not the exact times of the Super-VCD
    /// store shown but those times rounded down to ticks of its view unit:
    /// the run is too long to be counted in the finest unit its segments
    /// have (more than 2^63 ticks).  Steps less than a tick apart then share
    /// one time, the last event given there holds from it on, and a slope
    /// runs from the tick its event began in -- so a value read at the cursor
    /// can differ from what the store's own tools say for the exact time.
    /// True for everything else.  It can change when a run is followed.
    #[must_use]
    pub fn view_exact(&self) -> bool {
        self.svcd_view_exact
    }

    /// One tick of the file's own timescale as a power of ten of a second
    /// (`10^exp` s), when that is known and its factor is 1, 10, 100, ...:
    /// what ticks kept without a view exponent count
    #[must_use]
    pub fn file_tick_exp(&self) -> Option<i32> {
        let ts = self.hierarchy.timescale()?;
        let exp = i32::from(ts.unit.to_exponent()?);
        let digits = ts.factor.checked_ilog10()?;
        (10u32.checked_pow(digits) == Some(ts.factor)).then(|| exp + digits as i32)
    }

    /// One tick of the time table as a power of ten of a second, if it is
    /// one: the view unit of a store, else [`Self::file_tick_exp`]
    #[must_use]
    pub fn tick_exp(&self) -> Option<i32> {
        self.svcd_view_exp.or_else(|| self.file_tick_exp())
    }

    /// The physical unit of a real variable ("V", "A", ...), if the
    /// Super-VCD store shown has one for it.  It is data of the store.
    #[must_use]
    pub fn physical_unit(&self, var: &VariableRef) -> Option<String> {
        #[cfg(all(not(windows), not(target_arch = "wasm32")))]
        {
            let signal = self.signal_ref(var).ok()?;
            if let Some(pair) = &self.svcd_pair {
                return pair.unit_of_signal(signal);
            }
            let snap = self.svcd_map.as_ref()?;
            snap.unit_of_signal(signal)
        }
        #[cfg(not(all(not(windows), not(target_arch = "wasm32"))))]
        {
            let _ = var;
            None
        }
    }

    #[must_use]
    pub fn metadata(&self) -> MetaData {
        let timescale = self
            .timescale()
            .unwrap_or(Timescale::new(1, TimescaleUnit::Unknown));
        let date = None;
        MetaData {
            date,
            version: Some(self.hierarchy.version().to_string()),
            timescale: TimeScale {
                unit: TimeUnit::from(timescale.unit),
                multiplier: Some(timescale.factor),
            },
        }
    }

    /// The last time step; for a live run under control, at least the time
    /// the run has reached (steps that changed nothing) and the time it is
    /// paused at (a run-until target), so the cursor can be placed there.
    #[must_use]
    pub fn max_timestamp(&self) -> Option<BigUint> {
        let last = self.time_table.last().map(|t| BigUint::from(*t));
        #[cfg(all(not(windows), not(target_arch = "wasm32")))]
        if let Some(live) = &self.svcd_live
            && let Some(st) = live.status()
        {
            let reached = self.svcd_reached();
            let held = (st.state == svcd::RunState::Paused).then(|| self.svcd_to_ticks(st.t_hold));
            return [last, reached, held].into_iter().flatten().max();
        }
        last
    }

    /// Shares the live run of the Super-VCD store shown (None: none)
    #[cfg(all(not(windows), not(target_arch = "wasm32")))]
    pub fn set_svcd_live(&mut self, live: Option<Arc<crate::svcd_live::SvcdLive>>) {
        self.svcd_live = live;
    }

    /// The waveform's timescale as (factor, exponent of 10 s), if known
    #[cfg(all(not(windows), not(target_arch = "wasm32")))]
    fn timescale_exp(&self) -> Option<(u32, i32)> {
        let ts = self.timescale()?;
        Some((ts.factor.max(1), i32::from(ts.unit.to_exponent()?)))
    }

    /// `t` writer units of the live run in ticks of the waveform's timescale
    /// (as is when either unit is unknown)
    #[cfg(all(not(windows), not(target_arch = "wasm32")))]
    fn svcd_to_ticks(&self, t: u64) -> BigUint {
        let unit = self
            .svcd_live
            .as_ref()
            .and_then(|l| l.status())
            .map(|s| s.unit);
        match (self.timescale_exp(), unit) {
            (Some((factor, exp)), Some(unit)) => {
                svcd::ctl::to_ticks(t, exp, unit) / BigUint::from(factor)
            }
            _ => BigUint::from(t),
        }
    }

    /// `ticks` of the waveform's timescale in writer units of the live run
    #[cfg(all(not(windows), not(target_arch = "wasm32")))]
    pub(crate) fn svcd_to_units(&self, ticks: &BigUint) -> Option<u64> {
        let unit = self
            .svcd_live
            .as_ref()
            .and_then(|l| l.status())
            .map(|s| s.unit);
        match (self.timescale_exp(), unit) {
            (Some((factor, exp)), Some(unit)) => {
                svcd::ctl::to_units(&(ticks * BigUint::from(factor)), exp, unit)
            }
            _ => ticks.to_u64(),
        }
    }

    /// A time of two stores shown as one (`diff_with`), in ticks of their
    /// time table; None when no pair is shown
    #[cfg(all(not(windows), not(target_arch = "wasm32")))]
    pub(crate) fn svcd_pair_ticks(&self, t: svcd::Time) -> Option<u64> {
        let pair = self.svcd_pair.as_ref()?;
        Some(pair.to_view(t)).filter(|t| *t != u64::MAX)
    }

    /// The time the store shown has reached, in ticks of the time table
    /// (the snapshot's view unit: `Snapshot::reached` is in store units,
    /// which are the ticks only for a store of plain records)
    #[cfg(all(not(windows), not(target_arch = "wasm32")))]
    fn svcd_reached(&self) -> Option<BigUint> {
        match &self.source {
            Some(Source::Svcd(snap)) => snap.reached_view().map(BigUint::from),
            _ => None,
        }
    }

    /// The live run writing the Super-VCD store shown, for the toolbar
    #[cfg(all(not(windows), not(target_arch = "wasm32")))]
    #[must_use]
    pub fn simulation_info(&self) -> Option<crate::wave_container::SimulationInfo> {
        let live = self.svcd_live.as_ref()?;
        let reached = self
            .svcd_reached()
            .or_else(|| self.time_table.last().map(|t| BigUint::from(*t)));
        live.info(|t| self.svcd_to_ticks(t), reached)
    }

    /// The store variable of `var` (what the live run records or not)
    #[cfg(all(not(windows), not(target_arch = "wasm32")))]
    pub(crate) fn svcd_unit_of(&self, var: &VariableRef) -> Option<u32> {
        let snap = self.svcd_map.as_ref()?;
        snap.var_of_signal(self.signal_ref(var).ok()?)
    }

    /// Whether the live run records `var` (None: no run, a writer that
    /// cannot select, or a variable it does not have)
    #[cfg(all(not(windows), not(target_arch = "wasm32")))]
    pub fn recording_mark(&self, var: &VariableRef) -> Option<crate::wave_container::RecordMark> {
        let live = self.svcd_live.as_ref()?;
        let m = live.mark(self.svcd_unit_of(var)?)?;
        Some(crate::wave_container::RecordMark {
            recorded: m.recorded,
            wanted: m.wanted,
            since: m.since.map(|t| self.svcd_to_ticks(t)),
        })
    }

    /// Sends a command to the live run (a warning if there is none)
    #[cfg(all(not(windows), not(target_arch = "wasm32")))]
    pub fn svcd_command(&self, what: &str, f: impl FnOnce(&svcd::Control) -> svcd::Result<u32>) {
        match self.svcd_live.as_ref().and_then(|l| l.control()) {
            Some(c) => crate::svcd_live::log_command(what, f(&c)),
            None => warn!("Simulation {what}: no live run under control"),
        }
    }

    /// Runs the live run until `ticks` (of the waveform's timescale)
    #[cfg(all(not(windows), not(target_arch = "wasm32")))]
    pub fn svcd_run_until(&self, ticks: &BigUint) {
        match self.svcd_to_units(ticks) {
            Some(t) => self.svcd_command("run until", |c| c.run_until(t)),
            None => warn!("Simulation run until: {ticks} is out of range"),
        }
    }

    #[must_use]
    pub fn min_timestamp(&self) -> Option<BigUint> {
        self.time_table.first().map(|t| BigUint::from(*t))
    }

    #[must_use]
    pub fn is_fully_loaded(&self) -> bool {
        (self.source.is_some() || self.server.is_some()) && self.signals_to_be_loaded.is_empty()
    }

    /// True while the signals shown are older than the time table: a longer
    /// run has been taken in (a store followed in place: its time table is
    /// there at once) and the signals that were loaded are being loaded
    /// again from it.  Not true during any other load: a signal loaded for
    /// the first time comes with the time table as it is.
    #[must_use]
    pub fn signals_behind_time_table(&self) -> bool {
        self.signals_behind
    }

    #[must_use]
    pub fn variable_names(&self) -> Vec<String> {
        self.vars.clone()
    }

    fn lookup_scope(&self, scope: &ScopeRef) -> Option<wellen::ScopeRef> {
        match scope.id {
            ScopeId::Wellen(id) => Some(id),
            ScopeId::None => self.hierarchy.lookup_scope(scope.strs()),
        }
    }

    fn has_scope(&self, scope: &ScopeRef) -> bool {
        match scope.id {
            ScopeId::Wellen(_) => true,
            ScopeId::None => self.hierarchy.lookup_scope(scope.strs()).is_some(),
        }
    }

    #[must_use]
    pub fn get_scope_type(&self, scope: &ScopeRef) -> Option<ScopeType> {
        self.lookup_scope(scope)
            .map(|scope_ref| self.hierarchy[scope_ref].scope_type())
    }

    #[must_use]
    pub fn variables(&self) -> Vec<VariableRef> {
        self.varrefs.clone()
    }

    pub fn variables_in_scope(&self, scope_ref: &ScopeRef) -> Vec<VariableRef> {
        let h = &self.hierarchy;
        // special case of an empty scope means that we want to variables that are part of the toplevel
        if scope_ref.has_empty_strs() {
            h.vars()
                .filter(|id| !h[*id].var_type().is_parameter())
                .map(|id| {
                    let v = &h[id];
                    let index = v
                        .index()
                        .and_then(|i| if i.width() == 1 { Some(i.lsb()) } else { None });
                    VariableRef::new_with_id_and_index(
                        scope_ref.clone(),
                        v.name(h).to_string(),
                        VarId::Wellen(id),
                        index,
                    )
                })
                .collect::<Vec<_>>()
        } else {
            let scope = if let Some(id) = self.lookup_scope(scope_ref) {
                &h[id]
            } else {
                warn!("Found no scope '{scope_ref}'. Defaulting to no variables");
                return vec![];
            };
            scope
                .vars(h)
                .filter(|id| !h[*id].var_type().is_parameter())
                .map(|id| {
                    let v = &h[id];
                    let index = v
                        .index()
                        .and_then(|i| if i.width() == 1 { Some(i.lsb()) } else { None });
                    VariableRef::new_with_id_and_index(
                        scope_ref.clone(),
                        v.name(h).to_string(),
                        VarId::Wellen(id),
                        index,
                    )
                })
                .collect::<Vec<_>>()
        }
    }

    pub fn parameters_in_scope(&self, scope_ref: &ScopeRef) -> Vec<VariableRef> {
        let h = &self.hierarchy;
        // special case of an empty scope means that we want to variables that are part of the toplevel
        if scope_ref.strs().is_empty() {
            h.vars()
                .filter(|id| h[*id].var_type().is_parameter())
                .map(|id| {
                    let v = &h[id];
                    let index = v
                        .index()
                        .and_then(|i| if i.width() == 1 { Some(i.lsb()) } else { None });
                    VariableRef::new_with_id_and_index(
                        scope_ref.clone(),
                        v.name(h).to_string(),
                        VarId::Wellen(id),
                        index,
                    )
                })
                .collect::<Vec<_>>()
        } else {
            let scope = if let Some(id) = self.lookup_scope(scope_ref) {
                &h[id]
            } else {
                warn!("Found no scope '{scope_ref}'. Defaulting to no variables");
                return vec![];
            };
            scope
                .vars(h)
                .filter(|id| h[*id].var_type().is_parameter())
                .map(|id| {
                    let v = &h[id];
                    let index = v
                        .index()
                        .and_then(|i| if i.width() == 1 { Some(i.lsb()) } else { None });
                    VariableRef::new_with_id_and_index(
                        scope_ref.clone(),
                        v.name(h).to_string(),
                        VarId::Wellen(id),
                        index,
                    )
                })
                .collect::<Vec<_>>()
        }
    }

    pub fn no_variables_in_scope(&self, scope_ref: &ScopeRef) -> bool {
        let h = &self.hierarchy;
        // special case of an empty scope means that we want to variables that are part of the toplevel
        if scope_ref.has_empty_strs() {
            h.vars().next().is_none()
        } else {
            let scope = if let Some(id) = self.lookup_scope(scope_ref) {
                &h[id]
            } else {
                warn!("Found no scope '{scope_ref}'. Defaulting to no variables");
                return true;
            };
            scope.vars(h).next().is_none()
        }
    }

    #[must_use]
    pub fn update_variable_ref(&self, variable: &VariableRef) -> Option<VariableRef> {
        // IMPORTANT: lookup by name! Also consider index if a single-digit index is provided.
        let h = &self.hierarchy;
        let index = variable
            .index
            .as_ref()
            .map(|i| wellen::VarIndex::new(*i, *i));
        let (var, new_scope_ref) = if variable.path.has_empty_strs() {
            // lookup the variable with index if provided
            if let Some(var) = h.lookup_var_with_index(&[], &variable.name, &index) {
                (var, variable.path.clone())
            } else {
                // fallback to lookup without index
                let var = h.lookup_var(&[], &variable.name)?;
                (var, variable.path.clone())
            }
        } else {
            // first we lookup the scope in order to update the scope reference
            let scope = h.lookup_scope(variable.path.strs())?;
            let new_scope_ref = variable.path.with_id(ScopeId::Wellen(scope));

            // now we lookup the variable with index if provided
            let var = h[scope].vars(h).find(|r| {
                h[*r].name(h) == variable.name && {
                    let var_index = h[*r].index();
                    // match either exact index, or if no index is provided, match only variables with length >= 2
                    var_index == index
                        || (index.is_none() && var_index.is_some_and(|i| i.width() >= 2))
                }
            })?;
            (var, new_scope_ref)
        };

        let new_variable_ref = VariableRef::new_with_id_and_index(
            new_scope_ref,
            variable.name.clone(),
            VarId::Wellen(var),
            variable.index,
        );
        Some(new_variable_ref)
    }

    pub fn get_var(&self, r: &VariableRef) -> Result<&Var> {
        let h = &self.hierarchy;
        self.get_var_ref(r).map(|r| &h[r])
    }

    #[must_use]
    pub fn get_enum_map(&self, v: &Var) -> HashMap<String, String> {
        match v.enum_type(&self.hierarchy) {
            None => HashMap::new(),
            Some((_, mapping)) => HashMap::from_iter(
                mapping
                    .into_iter()
                    .map(|(k, v)| (k.to_string(), v.to_string())),
            ),
        }
    }

    pub(crate) fn get_var_ref(&self, r: &VariableRef) -> Result<VarRef> {
        match r.id {
            VarId::Wellen(id) => Ok(id),
            VarId::None => {
                let h = &self.hierarchy;
                let index = r.index.as_ref().map(|i| wellen::VarIndex::new(*i, *i));

                let Some(var) = h.lookup_var_with_index(r.path.strs(), r.name.clone(), &index)
                else {
                    bail!("Failed to find variable: {r:?}");
                };
                Ok(var)
            }
        }
    }

    pub fn load_variables<S: AsRef<VariableRef>, T: Iterator<Item = S>>(
        &mut self,
        variables: T,
    ) -> Result<Option<LoadSignalsCmd>> {
        let h = &self.hierarchy;
        let signal_refs = variables
            .flat_map(|s| {
                let r = s.as_ref();
                self.get_var_ref(r).map(|v| h[v].signal_ref())
            })
            .collect::<Vec<_>>();
        Ok(self.load_signals(&signal_refs))
    }

    pub fn load_all_params(&mut self) -> Result<Option<LoadSignalsCmd>> {
        let h = &self.hierarchy;
        let params = h
            .all_vars()
            .map(|r| &h[r])
            .filter(|r| r.var_type().is_parameter())
            .map(wellen::Var::signal_ref)
            .collect::<Vec<_>>();
        Ok(self.load_signals(&params))
    }

    /// Installs loaded signals.  Also says whether one of them replaced a
    /// signal that was already loaded (a store followed in place).
    pub fn on_signals_loaded(
        &mut self,
        res: LoadSignalsResult,
    ) -> Result<(Option<LoadSignalsCmd>, bool)> {
        let mut replaced = false;
        // check to see if this command came from our container, or from a previous file that was open
        let ours = res.from_unique_id == self.unique_id;
        if ours {
            // return source or server
            debug_assert!(self.source.is_none());
            debug_assert!(self.server.is_none());
            self.source = res.source;
            self.server = res.server;
            debug_assert!(self.server.is_some() || self.source.is_some());
            // install signals
            for signal in res.signals {
                replaced |= self
                    .signals
                    .insert(signal.signal_ref(), Arc::new(signal))
                    .is_some();
            }
            #[cfg(all(not(windows), not(target_arch = "wasm32")))]
            if let Some(a) = res.svcd_appended {
                replaced |= self.install_appended(a);
            }
        }

        // see if there are any more signals to dispatch
        let cmd = self.load_signals(&[]);
        // A follow is taken in only when no load is under way, and queues
        // every loaded signal in one load: with its result in (and nothing
        // left waiting) the signals are those of the time table again.  A
        // result for a container shown before changes nothing here.
        if ours && self.signals_to_be_loaded.is_empty() {
            self.signals_behind = false;
        }
        Ok((cmd, replaced))
    }

    /// Brings the signals held up to a store that has grown: the new part
    /// of each is appended where it is held.  A signal it cannot be
    /// appended to (not of the same kind) is loaded again.  Says whether a
    /// signal held has changed.
    #[cfg(all(not(windows), not(target_arch = "wasm32")))]
    fn install_appended(&mut self, a: SvcdAppended) -> bool {
        #[cfg(test)]
        if !a.pieces.is_empty() {
            self.svcd_appends += 1;
        }
        let mut changed = false;
        for signal in a.whole {
            changed |= self
                .signals
                .insert(signal.signal_ref(), Arc::new(signal))
                .is_some();
        }
        for piece in a.pieces {
            let id = piece.signal_ref();
            // (a signal unloaded meanwhile is not there)
            let Some(held) = self.signals.get_mut(&id) else {
                continue;
            };
            // (in place, unless a reader holds the signal: then a copy)
            if Arc::make_mut(held).append(&piece, a.back, a.redo) {
                changed = true;
            } else {
                tracing::warn!("{id:?}: not appended, loading it again");
                self.signals_to_be_loaded.insert(id);
            }
        }
        changed
    }

    fn load_signals(&mut self, ids: &[SignalRef]) -> Option<LoadSignalsCmd> {
        // make sure that we do not load signals that have already been loaded
        let filtered_ids = ids
            .iter()
            .filter(|id| !self.signals.contains_key(id) && !self.signals_to_be_loaded.contains(id))
            .copied()
            .collect::<Vec<_>>();

        // add signals to signals that need to be loaded
        self.signals_to_be_loaded.extend(filtered_ids.iter());

        #[cfg(all(not(windows), not(target_arch = "wasm32")))]
        let appending = self.svcd_append.is_some();
        #[cfg(not(all(not(windows), not(target_arch = "wasm32"))))]
        let appending = false;
        if self.signals_to_be_loaded.is_empty() && !appending {
            return None; // nothing to do here
        }

        if !self.body_loaded {
            return None; // it only makes sense to load signals after we have loaded the body
        }

        // we remove the server name in order to ensure that we do not load the same signal twice
        if let Some(server) = std::mem::take(&mut self.server) {
            let Some(file_index) = self.remote_file_index else {
                warn!("Missing remote file index while loading signals from {server}");
                return None;
            };
            // load remote signals
            let mut signals = self.signals_to_be_loaded.drain().collect::<Vec<_>>();
            signals.sort(); // for some determinism!
            let cmd = LoadSignalsCmd {
                signals,
                payload: LoadSignalPayload::Remote(server, file_index),
                from_unique_id: self.unique_id,
                #[cfg(all(not(windows), not(target_arch = "wasm32")))]
                svcd_append: None,
            };
            Some(cmd)
        } else if let Some(source) = std::mem::take(&mut self.source) {
            // if we have a source available, let's load all signals!
            let mut signals = self.signals_to_be_loaded.drain().collect::<Vec<_>>();
            signals.sort(); // for some determinism!
            let cmd = LoadSignalsCmd {
                signals,
                payload: LoadSignalPayload::Local(source, self.hierarchy.clone()),
                from_unique_id: self.unique_id,
                #[cfg(all(not(windows), not(target_arch = "wasm32")))]
                svcd_append: self.svcd_append.take(),
            };
            Some(cmd)
        } else {
            None
        }
    }

    fn time_to_time_table_idx(&self, time: &BigUint) -> Option<TimeTableIdx> {
        let time: Time = time.to_u64().expect("unsupported time!");
        let table = &self.time_table;
        if table.is_empty() || table[0] > time {
            None
        } else {
            // binary search to find correct index
            let idx = binary_search(table, time);
            assert!(table[idx] <= time);
            Some(idx as TimeTableIdx)
        }
    }

    pub fn query_variable(
        &self,
        variable: &VariableRef,
        time: &BigUint,
    ) -> Result<Option<QueryResult>> {
        let h = &self.hierarchy;
        // find variable from string
        let var_ref = self.get_var_ref(variable)?;
        // map variable to variable ref
        let signal_ref = h[var_ref].signal_ref();
        let Some(sig) = self.signals.get(&signal_ref) else {
            // if the signal has not been loaded yet, we return an empty result
            return Ok(None);
        };
        let time_table = &self.time_table;

        // convert time to index
        if let Some(idx) = self.time_to_time_table_idx(time) {
            // get data offset
            if let Some(offset) = sig.get_offset(idx) {
                // which time did we actually get the value for?
                let offset_time_idx = sig.get_time_idx_at(&offset);
                let offset_time = time_table[offset_time_idx as usize];
                // get the last value in a time step (since we ignore delta cycles for now)
                let current_value = sig.get_value_at(&offset, offset.elements - 1);
                // the next time the variable changes
                let next_time = offset
                    .next_index
                    .and_then(|i| time_table.get(i.get() as usize));

                // a level + slope event has moved on since it began: its value
                // at the time asked for, by the exact rule (wellen::analog),
                // and the event itself for whoever wants to show it
                let (converted_value, ramp) = match (current_value, self.timescale()) {
                    (wellen::SignalValueRef::RealSlope(rs), Some(timescale))
                        if timescale.unit.to_exponent().is_some() =>
                    {
                        let time: Time = time.to_u64().expect("unsupported time!");
                        let value = rs.value_after(time - offset_time, timescale);
                        (
                            VariableValue::BigUint(BigUint::from(value.to_bits())),
                            Some((
                                rs.level,
                                rs.slope,
                                BigUint::from(offset_time.saturating_sub(rs.age)),
                            )),
                        )
                    }
                    (value, _) => (convert_variable_value(value), None),
                };
                let result = QueryResult {
                    current: Some((BigUint::from(offset_time), converted_value)),
                    next: next_time.map(|t| BigUint::from(*t)),
                    ramp,
                };
                return Ok(Some(result));
            }
        }

        // if `get_offset` returns None, this means that there is no change at or before the requested time
        let first_index = sig.get_first_time_idx();
        let next_time = first_index.and_then(|i| time_table.get(i as usize));
        let result = QueryResult {
            current: None,
            next: next_time.map(|t| BigUint::from(*t)),
            ramp: None,
        };
        Ok(Some(result))
    }

    #[must_use]
    pub fn scope_names(&self) -> Vec<String> {
        self.scopes.clone()
    }

    #[must_use]
    pub fn array_scope_names(&self) -> Vec<String> {
        let h = &self.hierarchy;

        fn collect_array_scopes(h: &Hierarchy, scope_id: wellen::ScopeRef, out: &mut Vec<String>) {
            let scope = &h[scope_id];
            if matches!(
                scope.scope_type(),
                ScopeType::VhdlArray | ScopeType::SvArray
            ) {
                out.push(scope.full_name(h));
            }

            for child in scope.scopes(h) {
                collect_array_scopes(h, child, out);
            }
        }

        let mut out = Vec::new();
        for root in h.scopes() {
            collect_array_scopes(h, root, &mut out);
        }
        out
    }

    #[must_use]
    pub fn root_scopes(&self) -> Vec<ScopeRef> {
        let h = &self.hierarchy;
        h.scopes()
            .map(|id| ScopeRef::from_strs_with_id(&[h[id].name(h)], ScopeId::Wellen(id)))
            .collect::<Vec<_>>()
    }

    pub fn child_scopes(&self, scope_ref: &ScopeRef) -> Result<Vec<ScopeRef>> {
        let h = &self.hierarchy;
        let scope = match self.lookup_scope(scope_ref) {
            Some(id) => &h[id],
            None => return Err(anyhow!("Failed to find scope {scope_ref:?}")),
        };
        Ok(scope
            .scopes(h)
            .map(|id| scope_ref.with_subscope(h[id].name(h).to_string(), ScopeId::Wellen(id)))
            .collect::<Vec<_>>())
    }

    #[must_use]
    pub fn scope_exists(&self, scope: &ScopeRef) -> bool {
        scope.has_empty_strs() || self.has_scope(scope)
    }

    #[must_use]
    /// True if the scope represents a compound variable
    pub fn scope_is_variable(&self, scope: &ScopeRef) -> bool {
        if let Some(scope_ref) = self.lookup_scope(scope) {
            let h = &self.hierarchy;
            let scope = &h[scope_ref];
            matches!(
                scope.scope_type(),
                ScopeType::Struct
                    | ScopeType::Union
                    | ScopeType::Class
                    | ScopeType::Interface
                    | ScopeType::VhdlRecord
                    | ScopeType::VhdlArray
                    | ScopeType::SvArray
            )
        } else {
            false
        }
    }

    #[must_use]
    /// True if the scope represents an array
    pub fn scope_is_array(&self, scope: &ScopeRef) -> bool {
        if let Some(scope_ref) = self.lookup_scope(scope) {
            let h = &self.hierarchy;
            let scope = &h[scope_ref];
            matches!(
                scope.scope_type(),
                ScopeType::VhdlArray | ScopeType::SvArray
            )
        } else {
            false
        }
    }

    #[must_use]
    pub fn get_scope_tooltip_data(&self, scope: &ScopeRef) -> String {
        let mut out = String::new();
        if let Some(scope_ref) = self.lookup_scope(scope) {
            let h = &self.hierarchy;
            let scope = &h[scope_ref];
            writeln!(&mut out, "{}", scope_type_to_string(scope.scope_type())).unwrap();
            if let Some((path, line)) = scope.instantiation_source_loc(h) {
                writeln!(&mut out, "{path}:{line}").unwrap();
            }
            match (scope.component(h), scope.source_loc(h)) {
                (Some(name), Some((path, line))) => {
                    write!(&mut out, "{name} : {path}:{line}").unwrap();
                }
                (None, Some((path, line))) => {
                    // check to see if instance and definition are the same
                    let same = scope
                        .instantiation_source_loc(h)
                        .is_some_and(|(i_path, i_line)| path == i_path && line == i_line);
                    if !same {
                        write!(&mut out, "{path}:{line}").unwrap();
                    }
                }
                (Some(name), None) => write!(&mut out, "{name}").unwrap(),
                // remove possible trailing new line
                (None, None) => {}
            }
        }
        if out.ends_with('\n') {
            out.pop().unwrap();
        }
        out
    }

    pub fn variable_to_meta(&self, variable: &VariableRef) -> Result<VariableMeta> {
        let var = self.get_var(variable)?;
        let encoding = match var.signal_encoding(&self.hierarchy) {
            SignalEncoding::String => VariableEncoding::String,
            SignalEncoding::Real => VariableEncoding::Real,
            SignalEncoding::BitVector(_) => VariableEncoding::BitVector,
        };
        Ok(VariableMeta {
            var: variable.clone(),
            num_bits: var.length(&self.hierarchy),
            variable_type: Some(VariableType::from_wellen_type(var.var_type())),
            variable_type_name: var.vhdl_type_name(&self.hierarchy).map(ToString::to_string),
            index: var.index().map(VariableIndex::from_wellen_type),
            direction: Some(VariableDirection::from_wellen_direction(var.direction())),
            enum_map: self.get_enum_map(var),
            encoding,
        })
    }

    pub fn signal_accessor(&self, signal_ref: SignalRef) -> Result<WellenSignalAccessor> {
        let signal = self
            .signals
            .get(&signal_ref)
            .cloned()
            .ok_or_else(|| anyhow!("Signal not loaded"))?;
        Ok(WellenSignalAccessor::new(
            signal,
            Arc::clone(&self.time_table),
        ))
    }

    /// Get the `SignalRef` for a variable (canonical signal identity for cache keys)
    pub fn signal_ref(&self, variable: &VariableRef) -> Result<SignalRef> {
        let var_ref = self.get_var_ref(variable)?;
        Ok(self.hierarchy[var_ref].signal_ref())
    }

    /// Check if a signal is already loaded (data available)
    #[must_use]
    pub fn is_signal_loaded(&self, signal_ref: SignalRef) -> bool {
        self.signals.contains_key(&signal_ref)
    }

    /// Whether the signal of `variable` is a real one that has level + slope
    /// events (`Signal::has_slopes`): one that moves between its events.
    /// It is known from the data, so only once the signal is loaded and has a
    /// change: `None` until then (a variable just added, a run that has
    /// written nothing of it yet).
    #[must_use]
    pub fn has_slopes(&self, variable: &VariableRef) -> Option<bool> {
        let signal = self.signals.get(&self.signal_ref(variable).ok()?)?;
        (!signal.time_indices().is_empty()).then(|| signal.has_slopes())
    }

    /// Whether the signal of `variable` can still come to have level + slope
    /// events: a real signal of a Super-VCD store whose reals are events
    /// (one that has a view unit).  Such a store grows while its run is
    /// followed, and a signal that is levels so far can get its first slope
    /// then, or when the store is read again.  False for everything else:
    /// no other waveform has such events.
    #[must_use]
    pub fn may_get_slopes(&self, variable: &VariableRef) -> bool {
        self.svcd_view_exp.is_some()
            && self.signal_ref(variable).is_ok_and(|signal| {
                self.hierarchy.get_signal_tpe(signal) == Some(SignalEncoding::Real)
            })
    }
}

/// Wellen-specific accessor for iterating through signal changes in a time range
pub struct WellenSignalAccessor {
    signal: Arc<Signal>,
    time_table: Arc<TimeTable>,
}

impl WellenSignalAccessor {
    /// Create a new `WellenSignalAccessor` from Arc pointers
    #[must_use]
    pub fn new(signal: Arc<Signal>, time_table: Arc<TimeTable>) -> Self {
        Self { signal, time_table }
    }

    /// Iterator over signal changes as (`time_u64`, value) pairs
    pub fn iter_changes(
        &self,
    ) -> Box<dyn Iterator<Item = (u64, surfer_translation_types::VariableValue)> + '_> {
        Box::new(
            self.signal
                .iter_changes()
                .filter_map(|(time_idx, signal_value)| {
                    let time_u64 = *self.time_table.get(time_idx as usize)?;
                    let var_value = convert_variable_value(signal_value);
                    Some((time_u64, var_value))
                }),
        )
    }

    /// The events of a real signal that has level + slope events
    /// (`Signal::has_slopes`), `None` for any other signal.  A level inside
    /// such a signal is an event with slope 0.
    pub fn real_events(
        &self,
    ) -> Option<Box<dyn Iterator<Item = crate::wave_container::AnalogEvent> + '_>> {
        use crate::wave_container::AnalogEvent;
        if !self.signal.has_slopes() {
            return None;
        }
        Some(Box::new(self.signal.iter_changes().filter_map(
            |(time_idx, signal_value)| {
                let time = *self.time_table.get(time_idx as usize)?;
                match signal_value {
                    wellen::SignalValueRef::Real(level) => Some(AnalogEvent {
                        time,
                        level,
                        slope: 0.0,
                        age: 0,
                    }),
                    wellen::SignalValueRef::RealSlope(rs) => Some(AnalogEvent {
                        time,
                        level: rs.level,
                        slope: rs.slope,
                        age: rs.age,
                    }),
                    // (a real signal has no other kind of change)
                    _ => None,
                }
            },
        )))
    }
}

fn scope_type_to_string(tpe: ScopeType) -> &'static str {
    match tpe {
        ScopeType::Module => "module",
        ScopeType::Task => "task",
        ScopeType::Function | ScopeType::VhdlFunction => "function",
        ScopeType::Begin => "begin",
        ScopeType::Fork => "fork",
        ScopeType::Generate | ScopeType::VhdlGenerate => "generate",
        ScopeType::Struct => "struct",
        ScopeType::Union => "union",
        ScopeType::Class => "class",
        ScopeType::Interface => "interface",
        ScopeType::Package | ScopeType::VhdlPackage => "package",
        ScopeType::Program => "program",
        ScopeType::VhdlArchitecture => "architecture",
        ScopeType::VhdlProcedure => "procedure",
        ScopeType::VhdlRecord => "record",
        ScopeType::VhdlProcess => "process",
        ScopeType::VhdlBlock => "block",
        ScopeType::VhdlForGenerate => "for-generate",
        ScopeType::VhdlIfGenerate => "if-generate",
        ScopeType::GhwGeneric => "generic",
        ScopeType::VhdlArray | ScopeType::SvArray => "array",
        ScopeType::Unknown => "unknown",
        _ => todo!(),
    }
}

fn convert_variable_value(value: wellen::SignalValueRef) -> VariableValue {
    match value {
        wellen::SignalValueRef::BitVec(bv) => {
            if let Some(be_bytes) = bv.be_bytes() {
                VariableValue::BigUint(BigUint::from_bytes_be(be_bytes))
            } else {
                VariableValue::String(bv.bit_string())
            }
        }
        wellen::SignalValueRef::String(value) => VariableValue::String(value.to_string()),
        wellen::SignalValueRef::Real(value) => {
            VariableValue::BigUint(BigUint::from(value.to_bits()))
        }
        // a level + slope event: its level
        wellen::SignalValueRef::RealSlope(value) => {
            VariableValue::BigUint(BigUint::from(value.level.to_bits()))
        }
        wellen::SignalValueRef::Event => VariableValue::String("Event".to_string()),
    }
}

#[local_impl::local_impl]
impl FromVarType for VariableType {
    fn from_wellen_type(signaltype: VarType) -> Self {
        match signaltype {
            VarType::Reg => VariableType::VCDReg,
            VarType::Wire => VariableType::VCDWire,
            VarType::Integer => VariableType::VCDInteger,
            VarType::Real => VariableType::VCDReal,
            VarType::Parameter => VariableType::VCDParameter,
            VarType::String => VariableType::VCDString,
            VarType::Time => VariableType::VCDTime,
            VarType::Event => VariableType::VCDEvent,
            VarType::Supply0 => VariableType::VCDSupply0,
            VarType::Supply1 => VariableType::VCDSupply1,
            VarType::Tri => VariableType::VCDTri,
            VarType::TriAnd => VariableType::VCDTriAnd,
            VarType::TriOr => VariableType::VCDTriOr,
            VarType::TriReg => VariableType::VCDTriReg,
            VarType::Tri0 => VariableType::VCDTri0,
            VarType::Tri1 => VariableType::VCDTri1,
            VarType::WAnd => VariableType::VCDWAnd,
            VarType::WOr => VariableType::VCDWOr,
            VarType::Port => VariableType::Port,
            VarType::Bit => VariableType::Bit,
            VarType::Logic => VariableType::Logic,
            VarType::Int => VariableType::Int,
            VarType::Enum => VariableType::Enum,
            VarType::SparseArray => VariableType::SparseArray,
            VarType::RealTime => VariableType::RealTime,
            VarType::ShortInt => VariableType::ShortInt,
            VarType::LongInt => VariableType::LongInt,
            VarType::Byte => VariableType::Byte,
            VarType::ShortReal => VariableType::ShortReal,
            VarType::Boolean => VariableType::Boolean,
            VarType::BitVector => VariableType::BitVector,
            VarType::StdLogic => VariableType::StdLogic,
            VarType::StdLogicVector => VariableType::StdLogicVector,
            VarType::StdULogic => VariableType::StdULogic,
            VarType::StdULogicVector => VariableType::StdULogicVector,
            VarType::RealParameter => VariableType::RealParameter,
            VarType::EventParameter => VariableType::EventParameter,
        }
    }
}

#[local_impl::local_impl]
impl ToVarType for VariableType {
    fn to_wellen_type(&self) -> VarType {
        match self {
            VariableType::VCDReg => VarType::Reg,
            VariableType::VCDWire => VarType::Wire,
            VariableType::VCDInteger => VarType::Integer,
            VariableType::VCDReal => VarType::Real,
            VariableType::VCDParameter => VarType::Parameter,
            VariableType::VCDString => VarType::String,
            VariableType::VCDTime => VarType::Time,
            VariableType::VCDEvent => VarType::Event,
            VariableType::VCDSupply0 => VarType::Supply0,
            VariableType::VCDSupply1 => VarType::Supply1,
            VariableType::VCDTri => VarType::Tri,
            VariableType::VCDTriAnd => VarType::TriAnd,
            VariableType::VCDTriOr => VarType::TriOr,
            VariableType::VCDTriReg => VarType::TriReg,
            VariableType::VCDTri0 => VarType::Tri0,
            VariableType::VCDTri1 => VarType::Tri1,
            VariableType::VCDWAnd => VarType::WAnd,
            VariableType::VCDWOr => VarType::WOr,
            VariableType::Port => VarType::Port,
            VariableType::Bit => VarType::Bit,
            VariableType::Logic => VarType::Logic,
            VariableType::Int => VarType::Int,
            VariableType::Enum => VarType::Enum,
            VariableType::SparseArray => VarType::SparseArray,
            VariableType::ShortInt => VarType::ShortInt,
            VariableType::LongInt => VarType::LongInt,
            VariableType::Byte => VarType::Byte,
            VariableType::ShortReal => VarType::ShortReal,
            VariableType::Boolean => VarType::Boolean,
            VariableType::BitVector => VarType::BitVector,
            VariableType::StdLogic => VarType::StdLogic,
            VariableType::StdLogicVector => VarType::StdLogicVector,
            VariableType::StdULogic => VarType::StdULogic,
            VariableType::StdULogicVector => VarType::StdULogicVector,
            VariableType::RealParameter => VarType::RealParameter,
            VariableType::EventParameter => VarType::EventParameter,
            VariableType::RealTime => VarType::RealTime,
        }
    }
}

#[local_impl::local_impl]
impl VarTypeExt for VarType {
    fn is_parameter(&self) -> bool {
        matches!(self, VarType::Parameter | VarType::RealParameter)
    }
}

#[inline]
fn binary_search(times: &[Time], needle: Time) -> usize {
    let mut lower_idx = 0usize;
    let mut upper_idx = times.len() - 1;
    while lower_idx <= upper_idx {
        let mid_idx = lower_idx + ((upper_idx - lower_idx) / 2);

        match times[mid_idx].cmp(&needle) {
            std::cmp::Ordering::Less => {
                lower_idx = mid_idx + 1;
            }
            std::cmp::Ordering::Equal => {
                return mid_idx;
            }
            std::cmp::Ordering::Greater => {
                upper_idx = mid_idx - 1;
            }
        }
    }
    lower_idx - 1
}

#[cfg(test)]
mod tests {
    use super::*;
    use wellen::States;

    #[test]
    fn test_signal_conversion() {
        let inp0: &[u8] = &[128, 0, 0, 3];
        let out0 = convert_variable_value(wellen::SignalValueRef::bit_vec(States::Two, 32, inp0));
        assert_eq!(out0, VariableValue::BigUint(BigUint::from(0x80000003u64)));
    }

    use crate::tests::analog_slope::{Ev, encode, loaded_waves, var};

    fn query(waves: &crate::wave_container::WaveContainer, name: &str, time: u64) -> QueryResult {
        waves
            .query_variable(&var(name), &BigUint::from(time))
            .unwrap()
            .unwrap()
    }

    fn real(value: f64) -> VariableValue {
        VariableValue::BigUint(BigUint::from(value.to_bits()))
    }

    /// What a tick is worth when nothing but the file says: its timescale
    /// with the factor (1, 10 or 100 in a VCD) folded in.  A file has no view
    /// unit; ticks kept without one count this.
    #[test]
    fn a_files_tick_is_its_timescale_as_a_power_of_ten() {
        use crate::tests::analog_slope::real_waves;
        let tick = |factor: u32, unit: TimescaleUnit| {
            let waves = real_waves(
                Timescale::new(factor, unit),
                &[("x", &[(0, Ev::Level(1.0))])],
                Some(10),
            );
            let crate::wave_container::WaveContainer::Wellen(container) = &waves else {
                panic!("a wellen container")
            };
            assert_eq!(container.view_exp(), None, "a file has no view unit");
            assert_eq!(waves.view_exp(), None);
            assert_eq!(container.tick_exp(), container.file_tick_exp());
            assert_eq!(waves.file_tick_exp(), container.file_tick_exp());
            assert_eq!(
                container.timescale(),
                Some(Timescale::new(factor, unit)),
                "and its timescale is the hierarchy's"
            );
            container.file_tick_exp()
        };
        assert_eq!(tick(1, TimescaleUnit::NanoSeconds), Some(-9));
        assert_eq!(tick(10, TimescaleUnit::NanoSeconds), Some(-8));
        assert_eq!(tick(100, TimescaleUnit::PicoSeconds), Some(-10));
        assert_eq!(tick(1, TimescaleUnit::ZeptoSeconds), Some(-21));
        assert_eq!(tick(100, TimescaleUnit::Seconds), Some(2));
        // not a power of ten, or no unit: not known
        assert_eq!(tick(5, TimescaleUnit::NanoSeconds), None);
        assert_eq!(tick(0, TimescaleUnit::NanoSeconds), None);
        assert_eq!(tick(1, TimescaleUnit::Unknown), None);
    }

    #[test]
    fn query_variable_interpolates_a_slope() {
        const US: u64 = 1_000_000_000; // fs
        let fs = Timescale::new(1, TimescaleUnit::FemtoSeconds);
        let events = [
            (0, Ev::Level(0.25)),
            // 2 V/us up from 1.0
            (US, Ev::Slope(1.0, 2.0e6)),
            (3 * US, Ev::Level(-1.5)),
            // picked up 123 fs into a ramp that began with 3.3
            (4 * US, Ev::Aged(3.3, 1.25e9, 123)),
        ];
        let waves = loaded_waves(fs, &[("x", &events)], Some(5 * US));

        // a level: itself, and no ramp
        let q = query(&waves, "x", 500);
        assert_eq!(q.current, Some((BigUint::from(0u64), real(0.25))));
        assert_eq!(q.next, Some(BigUint::from(US)));
        assert_eq!(q.ramp, None);

        // at the event: its level, exactly; the event is reported
        let q = query(&waves, "x", US);
        assert_eq!(q.current, Some((BigUint::from(US), real(1.0))));
        assert_eq!(q.ramp, Some((1.0, 2.0e6, BigUint::from(US))));

        // after it: the exact rule on the time passed, 250 fs and 1.5 us
        // here, whatever unit the file counts in
        for dt in [250, US / 2, US + US / 2, 2 * US - 1] {
            let q = query(&waves, "x", US + dt);
            let expected = wellen::analog::eval(1.0, Some(2.0e6), u128::from(dt), -15);
            assert_eq!(
                q.current,
                Some((BigUint::from(US), real(expected))),
                "{dt} fs after the event"
            );
            assert_eq!(q.next, Some(BigUint::from(3 * US)));
            assert_eq!(q.ramp, Some((1.0, 2.0e6, BigUint::from(US))));
        }
        // (1.5 us at 2 V/us)
        assert_eq!(
            query(&waves, "x", US + US + US / 2).current.unwrap().1,
            real(4.0)
        );
        // the first of the evaluation rule's own vectors (1.0, 1e6 per
        // second, 250 fs), as its bits
        let vector = loaded_waves(fs, &[("v", &[(US, Ev::Slope(1.0, 1.0e6))])], Some(2 * US));
        assert_eq!(
            query(&vector, "v", US + 250).current.unwrap().1,
            real(f64::from_bits(0x3ff0_0000_431b_de83)),
        );

        // the level after the ramp
        let q = query(&waves, "x", 3 * US + 7);
        assert_eq!(q.current, Some((BigUint::from(3 * US), real(-1.5))));
        assert_eq!(q.ramp, None);

        // an event with an age: it began before the change that carries it
        let q = query(&waves, "x", 4 * US + 1000);
        let expected = wellen::analog::eval(3.3, Some(1.25e9), 1123, -15);
        assert_eq!(q.current, Some((BigUint::from(4 * US), real(expected))));
        assert_eq!(q.next, None);
        assert_eq!(q.ramp, Some((3.3, 1.25e9, BigUint::from(4 * US - 123))));
        // (at the change itself it has already run for its age)
        assert_eq!(
            query(&waves, "x", 4 * US).current.unwrap().1,
            real(wellen::analog::eval(3.3, Some(1.25e9), 123, -15))
        );
    }

    /// The reals `top.x` and `top.y` of a run as far as `end`: an event of
    /// each at every tick before it
    fn two_signals(end: u64) -> (Hierarchy, wellen::viewers::BodyResult) {
        let ns = Timescale::new(1, TimescaleUnit::NanoSeconds);
        let x: Vec<(u64, Ev)> = (0..end).map(|t| (t, Ev::Slope(t as f64, 1.0e9))).collect();
        let y: Vec<(u64, Ev)> = (0..end).map(|t| (t, Ev::Level(-(t as f64)))).collect();
        encode(ns, &[("x", &x), ("y", &y)], Some(end))
    }

    /// A container of that run, body in, no signal loaded
    fn two_signal_container(end: u64) -> WellenContainer {
        let (hierarchy, body) = two_signals(end);
        let mut container = WellenContainer::new(Arc::new(hierarchy), None, None);
        assert!(
            container
                .add_body(BodyResult::Local(body))
                .unwrap()
                .is_none()
        );
        container
    }

    /// What a worker makes of a load
    fn run(cmd: LoadSignalsCmd) -> LoadSignalsResult {
        let (signals, from_unique_id, payload) = cmd.destruct();
        let LoadSignalPayload::Local(mut source, hierarchy) = payload else {
            panic!("a local container")
        };
        let loaded = source.load_signals(&signals, &hierarchy, false);
        LoadSignalsResult::local(source, loaded, from_unique_id)
    }

    /// The number of changes of `top.<name>` as loaded
    fn changes(container: &WellenContainer, name: &str) -> usize {
        let signal = container.signal_ref(&var(name)).unwrap();
        container.signals[&signal].time_indices().len()
    }

    #[test]
    fn only_a_follow_puts_signals_behind_the_time_table() {
        let mut container = two_signal_container(10);
        assert!(container.is_fully_loaded());
        assert!(!container.signals_behind_time_table());

        // an ordinary load: under way, the container is not fully loaded,
        // but no signal is older than the time table
        let cmd = container
            .load_variables([var("x")].iter())
            .unwrap()
            .expect("a load");
        assert!(!container.is_fully_loaded());
        assert!(!container.signals_behind_time_table());
        let (more, replaced) = container.on_signals_loaded(run(cmd)).unwrap();
        assert!(more.is_none() && !replaced);
        assert!(container.is_fully_loaded());
        assert!(!container.signals_behind_time_table());
        assert_eq!(changes(&container, "x"), 10);

        // the run has got further: the time table is the new one at once,
        // the signal loaded is the old one until its load is in
        let (_, body) = two_signals(30);
        let reload = container.follow_body(body).expect("x is loaded again");
        assert_eq!(container.time_table.last(), Some(&30));
        assert_eq!(changes(&container, "x"), 10);
        assert!(!container.is_fully_loaded());
        assert!(container.signals_behind_time_table());

        // the result of a load of a container shown before: not ours
        let mut before = two_signal_container(10);
        let stale = before
            .load_variables([var("x")].iter())
            .unwrap()
            .expect("a load");
        let (more, replaced) = container.on_signals_loaded(run(stale)).unwrap();
        assert!(more.is_none() && !replaced);
        assert_eq!(changes(&container, "x"), 10);
        assert!(container.signals_behind_time_table());

        // a variable added meanwhile waits for that load, and changes nothing
        assert!(
            container
                .load_variables([var("y")].iter())
                .unwrap()
                .is_none()
        );
        assert!(container.signals_behind_time_table());

        // the follow's signals come in: no longer behind, though the load
        // of the variable added meanwhile starts only now
        let (more, replaced) = container.on_signals_loaded(run(reload)).unwrap();
        assert!(replaced);
        assert_eq!(changes(&container, "x"), 30);
        let more = more.expect("the load of y");
        assert!(!container.is_fully_loaded());
        assert!(!container.signals_behind_time_table());
        let (more, replaced) = container.on_signals_loaded(run(more)).unwrap();
        assert!(more.is_none() && !replaced);
        assert_eq!(changes(&container, "y"), 30);
        assert!(container.is_fully_loaded());
        assert!(!container.signals_behind_time_table());

        // a follow with nothing loaded has nothing to load again
        let mut empty = two_signal_container(10);
        let (_, body) = two_signals(30);
        assert!(empty.follow_body(body).is_none());
        assert_eq!(empty.time_table.last(), Some(&30));
        assert!(empty.is_fully_loaded());
        assert!(!empty.signals_behind_time_table());
    }

    #[test]
    fn query_variable_counts_ticks_in_the_files_unit() {
        // 10 ns a tick: 3 ticks are 30 ns
        let ns10 = Timescale::new(10, TimescaleUnit::NanoSeconds);
        let waves = loaded_waves(ns10, &[("x", &[(5, Ev::Slope(1.0, 1.0e6))])], Some(100));
        assert_eq!(
            query(&waves, "x", 8).current.unwrap().1,
            real(wellen::analog::eval(1.0, Some(1.0e6), 30, -9))
        );

        // no unit: a slope per second cannot be applied, the level is shown
        let unknown = Timescale::new(1, TimescaleUnit::Unknown);
        let waves = loaded_waves(unknown, &[("x", &[(5, Ev::Slope(1.0, 1.0e6))])], Some(100));
        let q = query(&waves, "x", 8);
        assert_eq!(q.current, Some((BigUint::from(5u64), real(1.0))));
        assert_eq!(q.ramp, None);
    }
}
