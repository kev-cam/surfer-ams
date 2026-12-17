use std::fmt::{Display, Formatter};
use std::fs;
use std::io::Cursor;
use std::sync::Arc;
use std::sync::Mutex;
use std::sync::atomic::AtomicU64;
#[cfg(all(not(windows), not(target_arch = "wasm32")))]
use std::sync::atomic::Ordering;

use crate::async_util::{perform_async_work, perform_work};
use crate::channels::checked_send;
use crate::cxxrtl_container::CxxrtlContainer;
use crate::file_dialog::OpenMode;
use crate::remote::{get_hierarchy_from_server, get_server_status, server_reload};
use crate::transactions::TRANSACTIONS_FILE_EXTENSION;
use crate::util::get_multi_extension;
use camino::{Utf8Path, Utf8PathBuf};
use eyre::Result;
use eyre::{WrapErr as _, anyhow};
use ftr_parser::parse;
use futures_util::FutureExt;
use serde::{Deserialize, Serialize};
use tracing::{error, info, warn};
use web_time::Instant;

use crate::transaction_container::TransactionContainer;
use crate::wave_container::WaveContainer;
use crate::wellen::{
    BodyResult, HeaderResult, LoadSignalPayload, LoadSignalsCmd, LoadSignalsResult,
};
use crate::{SystemState, message::Message};
use surver::{
    HTTP_SERVER_KEY, HTTP_SERVER_VALUE_SURFER, SurverFileInfo, WELLEN_SURFER_DEFAULT_OPTIONS,
};

#[derive(Debug, Serialize, Deserialize, PartialEq, Clone)]
pub enum CxxrtlKind {
    Tcp { url: String },
    Mailbox,
}
impl std::fmt::Display for CxxrtlKind {
    fn fmt(&self, f: &mut Formatter<'_>) -> std::fmt::Result {
        match self {
            CxxrtlKind::Tcp { url } => write!(f, "cxxrtl+tcp://{url}"),
            CxxrtlKind::Mailbox => write!(f, "cxxrtl mailbox"),
        }
    }
}

#[derive(Debug, Serialize, Deserialize, PartialEq, Clone)]
pub enum WaveSource {
    File(Utf8PathBuf),
    Data,
    DragAndDrop(Option<Utf8PathBuf>),
    Url(String),
    Cxxrtl(CxxrtlKind),
}

pub const STATE_FILE_EXTENSION: &str = "surf.ron";

impl WaveSource {
    #[must_use]
    pub fn as_file(&self) -> Option<&Utf8Path> {
        match self {
            WaveSource::File(path) => Some(path.as_path()),
            _ => None,
        }
    }

    #[must_use]
    pub fn path(&self) -> Option<&Utf8PathBuf> {
        match self {
            WaveSource::File(path) => Some(path),
            WaveSource::DragAndDrop(Some(path)) => Some(path),
            _ => None,
        }
    }

    #[must_use]
    pub fn sibling_state_file(&self) -> Option<Utf8PathBuf> {
        let path = self.path()?;
        let directory = path.parent()?;
        let paths = fs::read_dir(directory).ok()?;

        for entry in paths {
            let Ok(entry) = entry else { continue };
            if let Ok(path) = Utf8PathBuf::from_path_buf(entry.path()) {
                let Some(ext) = get_multi_extension(&path) else {
                    continue;
                };
                if ext.as_str() == STATE_FILE_EXTENSION {
                    return Some(path);
                }
            }
        }

        None
    }

    #[must_use]
    pub fn into_translation_type(&self) -> surfer_translation_types::WaveSource {
        use surfer_translation_types::WaveSource as Ws;
        match self {
            WaveSource::File(file) => Ws::File(file.to_string()),
            WaveSource::Data => Ws::Data,
            WaveSource::DragAndDrop(file) => {
                Ws::DragAndDrop(file.as_ref().map(ToString::to_string))
            }
            WaveSource::Url(u) => Ws::Url(u.clone()),
            WaveSource::Cxxrtl(_) => Ws::Cxxrtl,
        }
    }

    /// The file/URL name to show in the window title for this source, if it has one of
    /// its own. `None` for sources with no inherent name (dropped raw data, cxxrtl), which
    /// fall back to the design's top-level scope name(s); see `WaveData::window_title`.
    #[must_use]
    pub(crate) fn title_name(&self) -> Option<String> {
        match self {
            WaveSource::File(_) | WaveSource::DragAndDrop(Some(_)) => self
                .path()
                .and_then(|p| p.file_name())
                .map(ToString::to_string),
            WaveSource::Url(url) => url
                .split(['?', '#'])
                .next()
                .and_then(|u| u.rsplit('/').next())
                .filter(|name| !name.is_empty())
                .map(ToString::to_string),
            WaveSource::Data | WaveSource::DragAndDrop(None) | WaveSource::Cxxrtl(_) => None,
        }
    }

    /// The window/tab title to show while this source is loaded, e.g. "foo.vcd - Surfer",
    /// based only on the source's own name (see `title_name`). Used where no design
    /// hierarchy is available yet to fall back on; see `WaveData::window_title` for that.
    #[must_use]
    pub fn window_title(&self) -> String {
        format_window_title(self.title_name().as_deref())
    }
}

/// Formats the final window/tab title, e.g. "foo.vcd - Surfer", falling back to plain
/// "Surfer" when `name` is `None`.
#[must_use]
pub(crate) fn format_window_title(name: Option<&str>) -> String {
    match name {
        Some(name) => format!("{name} - Surfer"),
        None => "Surfer".to_string(),
    }
}

pub fn url_to_wavesource(url: &str) -> Option<WaveSource> {
    if url.starts_with("https://") || url.starts_with("http://") {
        info!("Wave source is url");
        Some(WaveSource::Url(url.to_string()))
    } else if url.starts_with("cxxrtl+tcp://") {
        #[cfg(not(target_arch = "wasm32"))]
        {
            info!("Wave source is cxxrtl tcp");
            Some(WaveSource::Cxxrtl(CxxrtlKind::Tcp {
                url: url.replace("cxxrtl+tcp://", ""),
            }))
        }
        #[cfg(target_arch = "wasm32")]
        {
            warn!("Loading waves from cxxrtl via tcp is unsupported in WASM builds.");
            None
        }
    } else {
        None
    }
}

pub fn string_to_wavesource(path: &str) -> WaveSource {
    if let Some(source) = url_to_wavesource(path) {
        source
    } else {
        info!("Wave source is file");
        WaveSource::File(path.into())
    }
}

impl Display for WaveSource {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            WaveSource::File(file) => write!(f, "{file}"),
            WaveSource::Data => write!(f, "File data"),
            WaveSource::DragAndDrop(None) => write!(f, "Dropped file"),
            WaveSource::DragAndDrop(Some(filename)) => write!(f, "Dropped file ({filename})"),
            WaveSource::Url(url) => write!(f, "{url}"),
            WaveSource::Cxxrtl(CxxrtlKind::Tcp { url }) => write!(f, "cxxrtl+tcp://{url}"),
            WaveSource::Cxxrtl(CxxrtlKind::Mailbox) => write!(f, "cxxrtl mailbox"),
        }
    }
}

#[derive(Debug, PartialEq, Eq, Copy, Clone, Serialize, Deserialize)]
pub enum WaveFormat {
    Vcd,
    Fst,
    Ghw,
    CxxRtl,
    Ftr,
    /// A Super-VCD store (libsvcd), a directory
    Svcd,
}

impl Display for WaveFormat {
    fn fmt(&self, f: &mut Formatter<'_>) -> std::fmt::Result {
        match self {
            WaveFormat::Vcd => write!(f, "VCD"),
            WaveFormat::Fst => write!(f, "FST"),
            WaveFormat::Ghw => write!(f, "GHW"),
            WaveFormat::CxxRtl => write!(f, "CXXRTL"),
            WaveFormat::Ftr => write!(f, "FTR"),
            WaveFormat::Svcd => write!(f, "Super-VCD"),
        }
    }
}

#[derive(Debug, Deserialize, PartialEq, Eq, Clone, Copy)]
pub enum LoadOptions {
    Clear,
    KeepAvailable,
    KeepAll,
}

impl From<(OpenMode, bool)> for LoadOptions {
    fn from(val: (OpenMode, bool)) -> Self {
        match val {
            (OpenMode::Open, _) => LoadOptions::Clear,
            (OpenMode::Switch, false) => LoadOptions::KeepAvailable,
            (OpenMode::Switch, true) => LoadOptions::KeepAll,
        }
    }
}

pub struct LoadProgress {
    pub started: Instant,
    pub progress: LoadProgressStatus,
}

impl LoadProgress {
    #[must_use]
    pub fn new(progress: LoadProgressStatus) -> Self {
        LoadProgress {
            started: Instant::now(),
            progress,
        }
    }
}

pub enum LoadProgressStatus {
    Downloading(String),
    Connecting(String),
    ReadingHeader(WaveSource),
    ReadingBody(WaveSource, u64, Arc<AtomicU64>),
    LoadingVariables(u64),
}

impl SystemState {
    pub fn load_from_file(
        &mut self,
        filename: Utf8PathBuf,
        load_options: LoadOptions,
    ) -> Result<()> {
        match get_multi_extension(&filename) {
            Some(ext) => match ext.as_str() {
                STATE_FILE_EXTENSION => {
                    self.load_state_file(Some(filename));
                    Ok(())
                }
                TRANSACTIONS_FILE_EXTENSION => {
                    self.load_transactions_from_file(filename, load_options)
                }
                _ => self.load_wave_from_file(filename, load_options),
            },
            _ => self.load_wave_from_file(filename, load_options),
        }
    }

    pub fn load_from_bytes(
        &mut self,
        source: WaveSource,
        bytes: Vec<u8>,
        load_options: LoadOptions,
    ) {
        if parse::is_ftr(&mut Cursor::new(&bytes)).is_ok_and(|is_ftr| is_ftr) {
            self.load_transactions_from_bytes(source, bytes, load_options);
        } else {
            self.load_wave_from_bytes(source, bytes, load_options);
        }
    }

    pub fn load_wave_from_file(
        &mut self,
        filename: Utf8PathBuf,
        load_options: LoadOptions,
    ) -> Result<()> {
        info!("Loading a waveform file: {filename}");
        let start = web_time::Instant::now();
        let source = WaveSource::File(filename.clone());
        let source_copy = source.clone();
        let sender = self.channels.msg_sender.clone();
        if !filename.exists() {
            error!("Waveform file is missing: {filename}");
            return Ok(());
        }
        // (the comparison of another file ends)
        #[cfg(all(not(windows), not(target_arch = "wasm32")))]
        let partner = self.svcd_diff_partner(&filename);
        #[cfg(all(not(windows), not(target_arch = "wasm32")))]
        if svcd::is_store(filename.as_std_path())
            && let Some(b) = partner
        {
            // (with the store it is compared with: `diff_with`)
            perform_work(move || {
                match svcd::Pair::header(
                    filename.as_std_path(),
                    b.as_std_path(),
                    &WELLEN_SURFER_DEFAULT_OPTIONS,
                ) {
                    Ok(header) => checked_send(
                        &sender,
                        Message::WaveHeaderLoaded(
                            start,
                            source,
                            load_options,
                            HeaderResult::SvcdPair(Box::new(header)),
                        ),
                    ),
                    Err(e) => {
                        // (A alone again)
                        error!("Failed to open {source} with {b}: {e}");
                        checked_send(&sender, Message::StopProgressTracker);
                        checked_send(&sender, Message::SvcdDiffClose);
                    }
                }
            });
            self.progress_tracker = Some(LoadProgress::new(LoadProgressStatus::ReadingHeader(
                source_copy,
            )));
            return Ok(());
        }
        #[cfg(all(not(windows), not(target_arch = "wasm32")))]
        if svcd::is_store(filename.as_std_path()) {
            perform_work(move || {
                match svcd::read_header(filename.as_std_path(), &WELLEN_SURFER_DEFAULT_OPTIONS) {
                    Ok(header) => checked_send(
                        &sender,
                        Message::WaveHeaderLoaded(
                            start,
                            source,
                            load_options,
                            HeaderResult::Svcd(Box::new(header)),
                        ),
                    ),
                    Err(e) => error!("Failed to open the Super-VCD store {source}: {e}"),
                }
            });
            self.progress_tracker = Some(LoadProgress::new(LoadProgressStatus::ReadingHeader(
                source_copy,
            )));
            return Ok(());
        }
        perform_work(move || {
            let header_result = wellen::viewers::read_header_from_file(
                filename.as_str(),
                &WELLEN_SURFER_DEFAULT_OPTIONS,
            )
            .map_err(|e| anyhow!("{e:?}"))
            .with_context(|| format!("Failed to parse wave file: {source}"));

            let header = match header_result {
                Ok(header) => header,
                Err(e) => {
                    error!("{e:?}");
                    return;
                }
            };
            checked_send(
                &sender,
                Message::WaveHeaderLoaded(
                    start,
                    source,
                    load_options,
                    HeaderResult::LocalFile(Box::new(header)),
                ),
            );
        });

        self.progress_tracker = Some(LoadProgress::new(LoadProgressStatus::ReadingHeader(
            source_copy,
        )));
        Ok(())
    }

    pub fn load_from_data(&mut self, data: Vec<u8>, load_options: LoadOptions) -> Result<()> {
        self.load_from_bytes(WaveSource::Data, data, load_options);
        Ok(())
    }

    #[cfg(not(target_arch = "wasm32"))]
    pub fn load_from_dropped(&mut self, file: egui::DroppedFileHandle) -> Result<()> {
        info!("Got a dropped file");

        let path = file.path().to_str().map(Utf8PathBuf::from);

        if let Some(path) = path {
            return self.load_from_file(path, LoadOptions::Clear);
        }

        if let Ok(bytes) = file.bytes() {
            return self.load_from_dropped_bytes(path, bytes.clone());
        }

        Err(anyhow!(
            "Unknown how to load dropped file w/o path or bytes"
        ))
    }

    #[cfg(target_arch = "wasm32")]
    pub fn load_from_dropped(&mut self, file: egui::DroppedFileHandle) -> Result<()> {
        info!("Got a dropped file");

        let path = file
            .path()
            .to_str()
            .and_then(|p| Some(Utf8PathBuf::from(p)));

        let sender = self.channels.msg_sender.clone();
        perform_async_work(async move {
            match file.bytes_async().await {
                Ok(bytes) => {
                    checked_send(
                        &sender,
                        Message::DroppedFileBytesLoaded(path, bytes.to_vec()),
                    );
                }
                Err(_) => {
                    if let Some(path) = path {
                        checked_send(&sender, Message::LoadFile(path, LoadOptions::Clear));
                    } else {
                        error!("Unknown how to load dropped file w/o path or bytes");
                    }
                }
            }
        });

        Ok(())
    }

    pub fn load_from_dropped_bytes(
        &mut self,
        path: Option<Utf8PathBuf>,
        bytes: Vec<u8>,
    ) -> Result<()> {
        if bytes.is_empty() {
            return Err(anyhow!("Dropped an empty file"));
        }

        if let Some(path) = path.clone() {
            if get_multi_extension(&path) == Some(STATE_FILE_EXTENSION.to_string()) {
                let sender = self.channels.msg_sender.clone();
                perform_async_work(async move {
                    let new_state = match ron::de::from_bytes(&bytes)
                        .context(format!("Failed loading {path}"))
                    {
                        Ok(s) => s,
                        Err(e) => {
                            error!("Failed to load state: {e:#?}");
                            return;
                        }
                    };

                    checked_send(&sender, Message::LoadState(new_state, Some(path)));
                });
            } else {
                self.load_from_bytes(
                    WaveSource::DragAndDrop(Some(path)),
                    bytes,
                    LoadOptions::Clear,
                );
            }
        } else {
            self.load_from_bytes(WaveSource::DragAndDrop(None), bytes, LoadOptions::Clear);
        }

        Ok(())
    }

    pub fn load_wave_from_url(
        &mut self,
        url: String,
        load_options: LoadOptions,
        force_switch: bool,
        file_index: Option<usize>,
    ) {
        #[cfg(all(not(target_arch = "wasm32"), feature = "https"))]
        crate::async_util::ensure_rustls_crypto_provider();
        if file_index.is_some() {
            self.user.selected_server_file_index = file_index;
            *self.surver_selected_file.borrow_mut() = file_index;
        }

        match url_to_wavesource(&url) {
            // We want to support opening cxxrtl urls using open url and friends,
            // so we'll special case
            #[cfg(not(target_arch = "wasm32"))]
            Some(WaveSource::Cxxrtl(kind)) => {
                self.connect_to_cxxrtl(kind, load_options != LoadOptions::Clear);
            }
            // However, if we don't get a cxxrtl url, we want to continue loading this as
            // a url even if it isn't auto detected as a url.
            _ => {
                let sender = self.channels.msg_sender.clone();
                let url_ = url.clone();
                info!("Loading wave from url: {url}");
                perform_async_work(async move {
                    let maybe_response = reqwest::get(&url)
                        .map(|e| e.with_context(|| format!("Failed fetch download {url}")))
                        .await;
                    let response: reqwest::Response = match maybe_response {
                        Ok(r) => r,
                        Err(e) => {
                            error!("{e:?}");
                            return;
                        }
                    };

                    // check to see if the response came from a Surfer running in server mode
                    if let Some(value) = response.headers().get(HTTP_SERVER_KEY)
                        && matches!(value.to_str(), Ok(HTTP_SERVER_VALUE_SURFER))
                    {
                        match load_options {
                            LoadOptions::Clear => {
                                info!("Connecting to a surfer server at: {url}");
                                // Request status
                                get_server_status(sender.clone(), url.clone(), 0);
                                // Request hierarchy
                                if let Some(file_index) = file_index {
                                    get_hierarchy_from_server(
                                        sender.clone(),
                                        url,
                                        load_options,
                                        file_index,
                                    );
                                }
                            }
                            LoadOptions::KeepAvailable | LoadOptions::KeepAll => {
                                // Request a reload (will also get status and request hierarchy if needed)
                                if let Some(file_index) = file_index {
                                    if force_switch {
                                        get_hierarchy_from_server(
                                            sender.clone(),
                                            url,
                                            load_options,
                                            file_index,
                                        );
                                    } else {
                                        info!("Reloading from surver instance at: {url}");
                                        server_reload(
                                            sender.clone(),
                                            url,
                                            load_options,
                                            file_index,
                                        );
                                    }
                                } else if force_switch {
                                    // We started Surfer with a Surver URL as argument, so request status
                                    get_server_status(sender.clone(), url.clone(), 0);
                                } else {
                                    warn!(
                                        "Cannot reload from surver instance without a selected file index"
                                    );
                                }
                            }
                        }
                        return;
                    }

                    // otherwise we load the body to get at the file
                    let bytes = response
                        .bytes()
                        .map(|e| e.with_context(|| format!("Failed to download {url}")))
                        .await;

                    let bytes = match bytes {
                        Ok(bytes) => bytes,
                        Err(e) => {
                            error!("{e:?}");
                            return;
                        }
                    };
                    checked_send(&sender, Message::FileDownloaded(url, bytes, load_options));
                });

                self.progress_tracker =
                    Some(LoadProgress::new(LoadProgressStatus::Downloading(url_)));
            }
        }
    }

    pub fn load_transactions_from_file(
        &mut self,
        filename: camino::Utf8PathBuf,
        load_options: LoadOptions,
    ) -> Result<()> {
        info!("Loading a transaction file: {filename}");
        let sender = self.channels.msg_sender.clone();
        let source = WaveSource::File(filename.clone());
        let format = WaveFormat::Ftr;

        let result = ftr_parser::parse::parse_ftr(filename.into_std_path_buf());

        info!("Done with loading ftr file");

        match result {
            Ok(ftr) => checked_send(
                &sender,
                Message::TransactionStreamsLoaded(
                    source,
                    format,
                    TransactionContainer { inner: ftr },
                    load_options,
                ),
            ),
            Err(e) => error!("{e:?}"),
        };
        Ok(())
    }
    pub fn load_transactions_from_bytes(
        &mut self,
        source: WaveSource,
        bytes: Vec<u8>,
        load_options: LoadOptions,
    ) {
        let sender = self.channels.msg_sender.clone();

        let result = parse::parse_ftr_from_bytes(bytes);

        info!("Done with loading ftr file");

        match result {
            Ok(ftr) => checked_send(
                &sender,
                Message::TransactionStreamsLoaded(
                    source,
                    WaveFormat::Ftr,
                    TransactionContainer { inner: ftr },
                    load_options,
                ),
            ),
            Err(e) => error!("{e:?}"),
        };
    }

    /// uses the server status in order to display a loading bar
    pub fn server_status_to_progress(&mut self, server: &str, file_info: &SurverFileInfo) {
        // once the body is loaded, we are no longer interested in the status
        let body_loaded = self
            .user
            .waves
            .as_ref()
            .is_some_and(|w| w.inner.body_loaded());
        if !body_loaded {
            // the progress tracker will be cleared once the hierarchy is returned from the server
            let source = WaveSource::Url(server.to_string());
            let sender = self.channels.msg_sender.clone();
            self.progress_tracker = Some(LoadProgress::new(LoadProgressStatus::ReadingBody(
                source,
                file_info.bytes,
                Arc::new(AtomicU64::new(file_info.bytes_loaded)),
            )));
            // get another status update
            get_server_status(sender, server.to_string(), 250);
        }
    }

    pub fn connect_to_cxxrtl(&mut self, kind: CxxrtlKind, keep_variables: bool) {
        let sender = self.channels.msg_sender.clone();

        self.progress_tracker = Some(LoadProgress::new(LoadProgressStatus::Connecting(format!(
            "{kind}"
        ))));

        let task = async move {
            let container = match &kind {
                #[cfg(not(target_arch = "wasm32"))]
                CxxrtlKind::Tcp { url } => {
                    CxxrtlContainer::new_tcp(url, self.channels.msg_sender.clone()).await
                }
                #[cfg(target_arch = "wasm32")]
                CxxrtlKind::Tcp { .. } => {
                    error!("Cxxrtl tcp is not supported om wasm");
                    return;
                }
                #[cfg(not(target_arch = "wasm32"))]
                CxxrtlKind::Mailbox => {
                    error!("CXXRTL mailboxes are only supported on wasm for now");
                    return;
                }
                #[cfg(target_arch = "wasm32")]
                CxxrtlKind::Mailbox => CxxrtlContainer::new_wasm_mailbox(sender.clone()).await,
            };

            let load_options = if keep_variables {
                LoadOptions::KeepAvailable
            } else {
                LoadOptions::Clear
            };
            match container {
                Ok(c) => checked_send(
                    &sender,
                    Message::WavesLoaded(
                        WaveSource::Cxxrtl(kind),
                        WaveFormat::CxxRtl,
                        Box::new(WaveContainer::Cxxrtl(Box::new(Mutex::new(c)))),
                        load_options,
                    ),
                ),
                Err(e) => error!("{e:?}"),
            };
        };
        #[cfg(not(target_arch = "wasm32"))]
        futures::executor::block_on(task);
        #[cfg(target_arch = "wasm32")]
        wasm_bindgen_futures::spawn_local(task);
    }

    pub fn load_wave_from_bytes(
        &mut self,
        source: WaveSource,
        bytes: Vec<u8>,
        load_options: LoadOptions,
    ) {
        let start = web_time::Instant::now();
        let sender = self.channels.msg_sender.clone();
        let source_copy = source.clone();
        perform_work(move || {
            let header_result =
                wellen::viewers::read_header(Cursor::new(bytes), &WELLEN_SURFER_DEFAULT_OPTIONS)
                    .map_err(|e| anyhow!("{e:?}"))
                    .with_context(|| format!("Failed to parse wave file: {source}"));

            let header = match header_result {
                Ok(header) => header,
                Err(e) => {
                    error!("{e:?}");
                    return;
                }
            };
            checked_send(
                &sender,
                Message::WaveHeaderLoaded(
                    start,
                    source,
                    load_options,
                    HeaderResult::LocalBytes(Box::new(header)),
                ),
            );
        });

        self.progress_tracker = Some(LoadProgress::new(LoadProgressStatus::ReadingHeader(
            source_copy,
        )));
    }

    fn get_thread_pool() -> Option<rayon::ThreadPool> {
        // try to create a new rayon thread pool so that we do not block drawing functionality
        // which might be blocked by the waveform reader using up all the threads in the global pool
        match rayon::ThreadPoolBuilder::new().build() {
            Ok(pool) => Some(pool),
            Err(e) => {
                // on wasm this will always fail
                warn!("failed to create thread pool: {e:?}");
                None
            }
        }
    }

    /// The body of a Super-VCD store: its time table, off the UI thread.
    /// Signals are read from its segments when they are shown.  A reload
    /// of the store last loaded reads only what it has gained since.
    #[cfg(all(not(windows), not(target_arch = "wasm32")))]
    pub fn load_svcd_body(
        &mut self,
        source: WaveSource,
        path: std::path::PathBuf,
        hierarchy: Arc<wellen::Hierarchy>,
    ) {
        let start = web_time::Instant::now();
        let sender = self.channels.msg_sender.clone();
        let last = self.svcd_snapshot.clone();
        // (a spinner: the store is read by segments, not by bytes)
        self.progress_tracker = Some(LoadProgress::new(LoadProgressStatus::ReadingBody(
            source.clone(),
            0,
            Arc::new(AtomicU64::new(0)),
        )));
        perform_work(move || {
            let prev = last.lock().unwrap().clone().filter(|s| {
                s.path() == path
                    || std::fs::canonicalize(s.path()).ok() == std::fs::canonicalize(&path).ok()
            });
            let snap = match prev.map(|p| (p.update(), p)) {
                Some((Ok(svcd::Update::Same), p)) => Ok(p),
                Some((Ok(svcd::Update::Grew(s)), _)) => Ok(s),
                Some((Ok(svcd::Update::Replaced) | Err(_), _)) | None => {
                    svcd::Snapshot::open(&path, hierarchy)
                }
            };
            match snap {
                Ok(snap) => {
                    let (segs, tail) = snap.extent();
                    info!(
                        "Super-VCD store {source}: {segs} segments{}",
                        tail.map_or(String::new(), |b| format!(" and {b} bytes of the open one"))
                    );
                    *last.lock().unwrap() = Some(snap.clone());
                    checked_send(
                        &sender,
                        Message::WaveBodyLoaded(start, source, BodyResult::Svcd(snap)),
                    );
                }
                Err(e) => error!("Failed to read the Super-VCD store {source}: {e}"),
            }
        });
    }

    /// The body of two Super-VCD stores shown as one (`diff_with`): both
    /// opened, one time table, off the UI thread
    #[cfg(all(not(windows), not(target_arch = "wasm32")))]
    pub fn load_svcd_pair_body(
        &mut self,
        source: WaveSource,
        sides: svcd::PairSides,
        hierarchy: Arc<wellen::Hierarchy>,
    ) {
        let start = web_time::Instant::now();
        let sender = self.channels.msg_sender.clone();
        self.progress_tracker = Some(LoadProgress::new(LoadProgressStatus::ReadingBody(
            source.clone(),
            0,
            Arc::new(AtomicU64::new(0)),
        )));
        perform_work(move || match svcd::Pair::open(sides, hierarchy) {
            Ok(pair) => {
                info!("{pair:?}");
                checked_send(
                    &sender,
                    Message::WaveBodyLoaded(start, source, BodyResult::SvcdPair(Arc::new(pair))),
                );
            }
            Err(e) => {
                // (A alone again)
                error!("Failed to read {source} with the store it is compared with: {e}");
                checked_send(&sender, Message::StopProgressTracker);
                checked_send(&sender, Message::SvcdDiffClose);
            }
        });
    }

    /// Super-VCD stores are not read on this target: nothing to follow
    #[cfg(not(all(not(windows), not(target_arch = "wasm32"))))]
    pub(crate) fn svcd_follow(&mut self) -> bool {
        false
    }

    /// Follows the Super-VCD store on screen in place: reads what it has
    /// gained since the last snapshot (off the UI thread) and sends
    /// `SvcdUpdated`.  False if what is on screen is not that store.
    #[cfg(all(not(windows), not(target_arch = "wasm32")))]
    pub(crate) fn svcd_follow(&mut self) -> bool {
        let Some(snap) = self.svcd_snapshot.lock().unwrap().clone() else {
            return false;
        };
        let Some(WaveSource::File(path)) = self.user.waves.as_ref().map(|w| &w.source) else {
            return false;
        };
        if snap.path() != path.as_std_path()
            && std::fs::canonicalize(snap.path()).ok() != std::fs::canonicalize(path).ok()
        {
            return false;
        }
        // (counted before the look below can start: a look under way that
        // started before this request reads again when it is done)
        self.svcd_follow_requests.fetch_add(1, Ordering::SeqCst);
        if self.svcd_updating.swap(true, Ordering::SeqCst) {
            return true; // (one at a time)
        }
        let updating = self.svcd_updating.clone();
        let requests = self.svcd_follow_requests.clone();
        let sender = self.channels.msg_sender.clone();
        perform_work(move || {
            let mut snap = snap;
            // the requests this look answers: those counted before it
            let mut seen = requests.load(Ordering::SeqCst);
            loop {
                let (msg, next) = match snap.update() {
                    Ok(svcd::Update::Same) => (None, Some(snap.clone())),
                    Ok(svcd::Update::Grew(s)) => {
                        (Some(Message::SvcdUpdated(Some(s.clone()))), Some(s))
                    }
                    Ok(svcd::Update::Replaced) => (Some(Message::SvcdUpdated(None)), None),
                    Err(e) => {
                        error!(
                            "Failed to follow the Super-VCD store {}: {e}",
                            snap.path().display()
                        );
                        (None, None)
                    }
                };
                if let Some(msg) = msg {
                    checked_send(&sender, msg);
                    if let Some(ctx) = crate::EGUI_CONTEXT.read().unwrap().as_ref() {
                        ctx.request_repaint();
                    }
                }
                let Some(next) = next else {
                    // (replaced: the reload reads it all; an error: the
                    // next request tries again)
                    updating.store(false, Ordering::SeqCst);
                    break;
                };
                snap = next;
                let now = requests.load(Ordering::SeqCst);
                if now != seen {
                    seen = now;
                    continue;
                }
                updating.store(false, Ordering::SeqCst);
                // A request counted between the load above and letting go
                // found this look still holding `updating`: look again,
                // unless a newer look has taken over (its `seen` was read
                // before it looked: it answers the request, or reads again
                // for it when done)
                let now = requests.load(Ordering::SeqCst);
                if now != seen && !updating.swap(true, Ordering::SeqCst) {
                    seen = now;
                    continue;
                }
                break;
            }
        });
        true
    }

    pub fn load_wave_body<R: std::io::BufRead + std::io::Seek + Sync + Send + 'static>(
        &mut self,
        source: WaveSource,
        cont: wellen::viewers::ReadBodyContinuation<R>,
        body_len: u64,
        hierarchy: Arc<wellen::Hierarchy>,
    ) {
        let start = web_time::Instant::now();
        let sender = self.channels.msg_sender.clone();
        let source_copy = source.clone();
        let progress = Arc::new(AtomicU64::new(0));
        let progress_copy = progress.clone();
        let pool = Self::get_thread_pool();

        perform_work(move || {
            let action = || {
                let p = Some(progress_copy);
                let body_result = wellen::viewers::read_body(cont, &hierarchy, p)
                    .map_err(|e| anyhow!("{e:?}"))
                    .with_context(|| format!("Failed to parse body of wave file: {source}"));

                let body = match body_result {
                    Ok(body) => body,
                    Err(e) => {
                        error!("{e:?}");
                        return;
                    }
                };
                checked_send(
                    &sender,
                    Message::WaveBodyLoaded(start, source, BodyResult::Local(body)),
                );
            };
            if let Some(pool) = pool {
                pool.install(action);
            } else {
                action();
            }
        });

        self.progress_tracker = Some(LoadProgress::new(LoadProgressStatus::ReadingBody(
            source_copy,
            body_len,
            progress,
        )));
    }

    pub fn load_variables(&mut self, mut cmd: LoadSignalsCmd) {
        #[cfg(all(not(windows), not(target_arch = "wasm32")))]
        let append = cmd.take_svcd_append();
        #[cfg(all(not(windows), not(target_arch = "wasm32")))]
        let appending = append.as_ref().map_or(0, |a| a.len());
        #[cfg(not(all(not(windows), not(target_arch = "wasm32"))))]
        let appending = 0;
        let (signals, from_unique_id, payload) = cmd.destruct();
        if signals.is_empty() && appending == 0 {
            return;
        }
        let num_signals = (signals.len() + appending) as u64;
        let start = web_time::Instant::now();
        let sender = self.channels.msg_sender.clone();
        let max_url_length = self.user.config.max_url_length;
        match payload {
            LoadSignalPayload::Local(mut source, hierarchy) => {
                let pool = Self::get_thread_pool();

                perform_work(move || {
                    let action = || {
                        let loaded = if signals.is_empty() {
                            Vec::new()
                        } else {
                            source.load_signals(&signals, &hierarchy, true)
                        };
                        #[cfg(all(not(windows), not(target_arch = "wasm32")))]
                        let appended = append.map(|a| a.run(&source));
                        let res = LoadSignalsResult::local(source, loaded, from_unique_id);
                        #[cfg(all(not(windows), not(target_arch = "wasm32")))]
                        let res = res.with_svcd_appended(appended);
                        checked_send(&sender, Message::SignalsLoaded(start, res));
                    };
                    if let Some(pool) = pool {
                        pool.install(action);
                    } else {
                        action();
                    }
                });
            }
            LoadSignalPayload::Remote(server, file_index) => {
                perform_async_work(async move {
                    let res =
                        crate::remote::get_signals(
                            server.clone(),
                            &signals,
                            max_url_length,
                            file_index,
                        )
                        .await
                        .map_err(|e| anyhow!("{e:?}"))
                        .with_context(|| {
                            format!(
                                "Failed to retrieve signals from remote server {server} file index {file_index}"
                            )
                        });

                    let loaded = match res {
                        Ok(loaded) => loaded,
                        Err(e) => {
                            error!("{e:?}");
                            return;
                        }
                    };
                    let res = LoadSignalsResult::remote(server, loaded, from_unique_id);
                    checked_send(&sender, Message::SignalsLoaded(start, res));
                });
            }
        }

        self.progress_tracker = Some(LoadProgress::new(LoadProgressStatus::LoadingVariables(
            num_signals,
        )));
    }
}

/// A spinner for work that can go on for long (a load, a store followed as
/// it grows): it turns a few times a second and asks for no more frames
/// than that.  (egui's spinner asks for every frame while it is shown, as
/// many as can be drawn: with no vsync, a virtual display or a software
/// renderer, those take whole cores away from a simulation running.)
pub fn slow_spinner(ui: &mut egui::Ui) {
    const STEP: std::time::Duration = std::time::Duration::from_millis(100);
    let size = ui.style().spacing.interact_size.y;
    let (rect, _) = ui.allocate_exact_size(egui::vec2(size, size), egui::Sense::hover());
    if !ui.is_rect_visible(rect) {
        return;
    }
    ui.ctx().request_repaint_after(STEP);
    // egui's arc, at the time rounded down to a step
    let time = (ui.input(|i| i.time) / STEP.as_secs_f64()).floor() * STEP.as_secs_f64();
    let color = ui.visuals().strong_text_color();
    let radius = rect.height().min(rect.width()) * 0.5 - 2.0;
    let n = (radius.round() as u32).clamp(8, 128);
    let start = time * std::f64::consts::TAU;
    let end = start + 240f64.to_radians() * time.sin();
    let points: Vec<egui::Pos2> = (0..n)
        .map(|i| {
            let angle = egui::emath::lerp(start..=end, f64::from(i) / f64::from(n));
            let (sin, cos) = angle.sin_cos();
            rect.center() + radius * egui::vec2(cos as f32, sin as f32)
        })
        .collect();
    ui.painter()
        .add(egui::Shape::line(points, egui::Stroke::new(3.0, color)));
}

pub fn draw_progress_information(ui: &mut egui::Ui, progress_data: &LoadProgress) {
    match &progress_data.progress {
        LoadProgressStatus::Connecting(url) => {
            ui.horizontal(|ui| {
                slow_spinner(ui);
                ui.monospace(format!("Connecting {url}"));
            });
        }
        LoadProgressStatus::Downloading(url) => {
            ui.horizontal(|ui| {
                slow_spinner(ui);
                ui.monospace(format!("Downloading {url}"));
            });
        }
        LoadProgressStatus::ReadingHeader(source) => {
            slow_spinner(ui);
            ui.monospace(format!("Loading variable names from {source}"));
        }
        LoadProgressStatus::ReadingBody(source, 0, _) => {
            slow_spinner(ui);
            ui.monospace(format!("Loading variable change data from {source}"));
        }
        LoadProgressStatus::LoadingVariables(num) => {
            slow_spinner(ui);
            ui.monospace(format!("Loading {num} variables"));
        }
        LoadProgressStatus::ReadingBody(source, total, bytes_done) => {
            let num_bytes = bytes_done.load(std::sync::atomic::Ordering::SeqCst);
            let progress = num_bytes as f32 / *total as f32;
            ui.monospace(format!(
                "Loading variable change data from {source}. {} / {}",
                bytesize::ByteSize::b(num_bytes),
                bytesize::ByteSize::b(*total),
            ));
            let progress_bar = egui::ProgressBar::new(progress)
                .show_percentage()
                .desired_width(300.);
            ui.add(progress_bar);
        }
    }
}
