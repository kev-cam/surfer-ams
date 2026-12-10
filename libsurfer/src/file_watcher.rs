#[cfg(not(target_arch = "wasm32"))]
use camino::Utf8Path;
#[cfg(all(not(windows), not(target_arch = "wasm32")))]
use notify::Error;
#[cfg(all(not(windows), not(target_arch = "wasm32")))]
use notify::{Config, Event, EventKind, RecursiveMode, Watcher, event::ModifyKind};
#[cfg(all(not(windows), not(target_arch = "wasm32")))]
use std::time::Duration;
#[cfg(all(not(windows), not(target_arch = "wasm32")))]
use tracing::{error, info};

/// Watches a provided file for changes.
/// Currently, this only works for Unix-like systems (tested on linux and macOS).
pub struct FileWatcher {
    #[cfg(all(not(windows), not(target_arch = "wasm32")))]
    _inner: notify::RecommendedWatcher,
}

/// Checks whether two paths, pointing at a file, refer to the same file.
/// This might be slower than some platform-dependent alternatives,
/// but should be guaranteed to work on all platforms
#[allow(dead_code)] // Only used in tests on Windows
fn is_same_file(p1: impl AsRef<std::path::Path>, p2: impl AsRef<std::path::Path>) -> bool {
    match (
        std::fs::canonicalize(p1.as_ref()),
        std::fs::canonicalize(p2.as_ref()),
    ) {
        (Ok(p1_canon), Ok(p2_canon)) => p1_canon == p2_canon,
        _ => false,
    }
}

#[cfg(all(not(windows), not(target_arch = "wasm32")))]
impl FileWatcher {
    /// Create a watcher for a path pointing to some file.
    /// Whenever that file changes, the provided `on_change` will be called.
    /// The returned `FileWatcher` will stop watching files when dropped.
    pub fn new<F>(path: &Utf8Path, on_change: F) -> Result<FileWatcher, Error>
    where
        F: Fn() + Send + Sync + 'static,
    {
        let std_path = path.as_std_path().to_owned();
        let binding = std_path.clone();
        let parent = match binding.parent() {
            Some(p) if p.as_os_str().is_empty() => std::path::Path::new("."),
            Some(p) => p,
            None => return Err(Error::new(notify::ErrorKind::PathNotFound).add_path(std_path)),
        };
        let mut watcher = notify::RecommendedWatcher::new(
            move |res| match res {
                Ok(Event {
                    kind: EventKind::Modify(ModifyKind::Data(_)),
                    paths,
                    ..
                }) => {
                    if paths.iter().any(|path| is_same_file(path, &std_path)) {
                        info!("Observed file {} was changed on disk", std_path.display());
                        on_change();
                    }
                }
                Ok(_) => {}
                Err(e) => error!("Error while watching fil\n{}", e),
            },
            Config::default().with_poll_interval(Duration::from_secs(1)),
        )?;

        watcher.watch(parent, RecursiveMode::NonRecursive)?;
        info!("Watching file {} for changes", binding.display());

        Ok(FileWatcher { _inner: watcher })
    }
}

/// Follows the segment a running simulation on this host is still writing
/// into the Super-VCD store `dir`: every second, calls `on_grow` if more of
/// it has been committed since (a new segment changes the store's manifest,
/// which a [`FileWatcher`] sees).  Stops when `on_grow` returns false.
#[cfg(all(not(windows), not(target_arch = "wasm32")))]
pub fn follow_svcd_tail<F>(dir: std::path::PathBuf, on_grow: F)
where
    F: Fn() -> bool + Send + 'static,
{
    std::thread::spawn(move || {
        let mut last = None;
        loop {
            std::thread::sleep(Duration::from_secs(1));
            let now = svcd::Store::open(&dir)
                .ok()
                .map(|s| (s.segments(), s.tail()));
            if let (Some((n0, t0)), Some((n1, t1))) = (last, now)
                && n0 == n1
                && t1.is_some()
                && t0 != t1
                && !on_grow()
            {
                return;
            }
            last = now;
        }
    });
}

/// Follows the control page of the live run of `live` (a futex wait on its
/// status generation, so no polling and no repaint while idle): on every
/// status change sends `SimulationChanged` and asks for a repaint.  Every
/// second it also checks that the writer is still there (on death: one
/// last message, then it stops), and while the run is going, whether the
/// segment it writes has grown (`SvcdTailGrew`: stores opened from the UI
/// have no other follower).  Stops when `live` is dropped, its run has no
/// control, or the run has ended.
#[cfg(all(not(windows), not(target_arch = "wasm32")))]
pub fn watch_svcd_control(
    live: std::sync::Weak<crate::svcd_live::SvcdLive>,
    sender: std::sync::mpsc::Sender<crate::message::Message>,
) {
    use crate::message::Message;
    use std::sync::atomic::Ordering;
    use svcd::{Control, RunState};

    const SLICE: Duration = Duration::from_millis(250);
    let notify = move |msg: Message| -> bool {
        let ok = sender.send(msg).is_ok();
        if let Some(ctx) = crate::EGUI_CONTEXT.read().unwrap().as_ref() {
            ctx.request_repaint();
        }
        ok
    };
    let spawned = std::thread::Builder::new()
        .name("svcd-control".into())
        .spawn({
            let live = live.clone();
            move || {
                let mut seen: Option<(Control, u32)> = None;
                let mut last_check = std::time::Instant::now();
                let mut last_tail = None;
                loop {
                    let Some(l) = live.upgrade() else {
                        return;
                    };
                    let Some(ctl) = l.control() else {
                        l.watching.store(false, Ordering::SeqCst);
                        return;
                    };
                    let store = l.store().to_path_buf();
                    // (the status the UI has: a change since is seen at once)
                    let shown = l.status().map(|s| s.generation);
                    drop(l);
                    let generation = match &seen {
                        Some((c, g)) if Control::ptr_eq(c, &ctl) => *g,
                        _ => {
                            // a new run (or the first look): show it
                            if seen.is_some() && !notify(Message::SimulationChanged) {
                                return;
                            }
                            shown.unwrap_or_else(|| ctl.generation())
                        }
                    };
                    let changed = ctl.wait_gen(generation, SLICE);
                    // (on a timeout, the generation waited on: one published
                    // just after the wait gave up is seen by the next wait,
                    // not taken as seen without a message)
                    let now = if changed {
                        ctl.generation()
                    } else {
                        generation
                    };
                    seen = Some((ctl.clone(), now));
                    let mut ended = false;
                    if changed {
                        if !notify(Message::SimulationChanged) {
                            return;
                        }
                        ended = ctl.status().state == RunState::Closed;
                    } else if last_check.elapsed() >= Duration::from_secs(1) {
                        last_check = std::time::Instant::now();
                        if !ctl.alive() {
                            info!(
                                "Super-VCD live run of {}: the writer is gone",
                                store.display()
                            );
                            notify(Message::SimulationChanged);
                            ended = true;
                        } else if ctl.status().state == RunState::Running {
                            let now = svcd::Store::open(&store).ok().and_then(|s| s.tail_at());
                            if last_tail.is_some()
                                && now.is_some()
                                && now != last_tail
                                && !notify(Message::SvcdTailGrew)
                            {
                                return;
                            }
                            last_tail = now;
                        }
                    }
                    if ended {
                        // (the watcher of a later run over the store is
                        // started by its discovery)
                        if let Some(l) = live.upgrade() {
                            l.watching.store(false, Ordering::SeqCst);
                        }
                        return;
                    }
                }
            }
        });
    if let Err(e) = spawned {
        error!("Cannot start the Super-VCD control watcher: {e}");
        if let Some(l) = live.upgrade() {
            l.watching.store(false, Ordering::SeqCst);
        }
    }
}

// Currently, the windows tests fail with `exit code: 0xc000001d, STATUS_ILLEGAL_INSTRUCTION`.
// It is not quite clear whether this issue originates with the `tempfile` crate or `notify`
// (see https://github.com/notify-rs/notify/issues/624). Therefore, the FileWatcher is a noop
// implementation for windows. Since, at the time of initial implementation,
// this issue couldn't be resolved, the file watcher only has partial support for unix-like
// systems
#[cfg(windows)]
impl FileWatcher {
    pub fn new<F>(_path: &Utf8Path, _on_change: F) -> eyre::Result<FileWatcher>
    where
        F: Fn() + Send + Sync + 'static,
    {
        // blank implementation
        Ok(FileWatcher {})
    }
}

#[cfg(test)]
mod tests {
    use crate::file_watcher::{FileWatcher, is_same_file};
    use camino::Utf8Path;
    use std::fs;
    use std::fs::File;
    #[cfg(not(windows))]
    use std::fs::OpenOptions;
    #[cfg(not(windows))]
    use std::io::Write;
    use std::path::{Path, PathBuf};
    use std::sync::{Arc, Condvar, Mutex};
    use std::time::Duration;

    struct TempDir {
        inner: tempfile::TempDir,
    }

    impl TempDir {
        pub fn new() -> TempDir {
            TempDir {
                inner: tempfile::TempDir::new().unwrap(),
            }
        }

        pub fn create(&self, file: &str) -> PathBuf {
            let file_path = self.path().join(file);
            File::create(&file_path).unwrap();
            file_path
        }

        pub fn mkdir(&self, name: &str) -> PathBuf {
            let file_path = self.path().join(name);
            fs::create_dir(&file_path).unwrap();
            file_path
        }

        pub fn path(&self) -> &Path {
            self.inner.path()
        }
    }

    /// Guard ensuring that a callback is executed.
    pub struct CallbackGuard {
        called: Mutex<bool>,
        lock: Condvar,
    }

    impl CallbackGuard {
        pub fn new() -> Arc<Self> {
            Arc::new(CallbackGuard {
                called: Mutex::new(false),
                lock: Condvar::new(),
            })
        }

        pub fn signal(&self) {
            let mut guard = self.called.lock().unwrap();
            *guard = true;
            self.lock.notify_all();
        }

        /// Block until signal has been called or a timeout occurred.
        /// Panics on the timeout.
        #[cfg(not(windows))]
        pub fn assert_called(&self) {
            let mut started = self.called.lock().unwrap();
            let result = self
                .lock
                .wait_timeout(started, Duration::from_secs(10))
                .unwrap();
            started = result.0;
            if *started {
                // We received the notification and the value has been updated, we can leave.
                return;
            }
            panic!("Timeout while waiting for callback")
        }

        /// Block until signal has been called or a timeout occurred.
        /// Panics when the signal has been called.
        pub fn assert_not_called(&self) {
            let mut started = self.called.lock().unwrap();
            let result = self
                .lock
                .wait_timeout(started, Duration::from_secs(10))
                .unwrap();
            started = result.0;
            if *started {
                panic!("Callback was called");
            }
        }
    }

    #[test]
    #[cfg(not(windows))]
    pub fn notifies_on_change() -> Result<(), Box<dyn std::error::Error>> {
        let tmp_dir = TempDir::new();
        let path = tmp_dir.create("test");

        let barrier = CallbackGuard::new();
        let barrier_clone = barrier.clone();
        let _watcher = FileWatcher::new(Utf8Path::from_path(path.as_ref()).unwrap(), move || {
            barrier_clone.signal();
        });
        {
            // We open, write and close a file. The observer should have been called.
            let mut file = OpenOptions::new().write(true).open(&path)?;
            writeln!(file, "Changes")?;
        }
        barrier.assert_called();
        Ok(())
    }

    #[test]
    pub fn does_not_notify_on_create_and_delete() -> Result<(), Box<dyn std::error::Error>> {
        let tmp_dir = TempDir::new();
        let path = tmp_dir.path().join("test");

        let barrier = CallbackGuard::new();
        let barrier_clone = barrier.clone();

        let _watcher = FileWatcher::new(Utf8Path::from_path(path.as_ref()).unwrap(), move || {
            barrier_clone.signal();
        });
        {
            // open a file
            File::create(&path)?;
        }
        {
            // delete the file
            fs::remove_file(path)?;
        }
        barrier.assert_not_called();
        Ok(())
    }

    #[test]
    #[cfg(not(windows))]
    pub fn resolves_files_that_are_named_differently() -> Result<(), Box<dyn std::error::Error>> {
        let tmp_dir = TempDir::new();
        let mut path = tmp_dir.mkdir("test");
        path.push("test_file");
        File::create(&path).unwrap();

        let barrier = CallbackGuard::new();
        let barrier_clone = barrier.clone();

        let _watcher = FileWatcher::new(
            &Utf8Path::from_path(tmp_dir.path())
                .unwrap()
                .join("test/test_file"),
            move || {
                barrier_clone.signal();
            },
        );
        {
            // We open, write and close a file. The observer should have been called.
            let mut file = OpenOptions::new().write(true).open(&path)?;
            writeln!(file, "Changes")?;
        }
        barrier.assert_called();
        Ok(())
    }

    #[test]
    pub fn check_file_for_difference() {
        let tmp_dir = TempDir::new();
        let file1 = tmp_dir.create("file1");
        let dir = tmp_dir.mkdir("dir");
        let mut file2 = dir.clone();
        file2.push("file2");
        File::create(&file2).unwrap();
        assert!(is_same_file(&file1, &file1));
        assert!(!is_same_file(&file1, &file2));
        let mut complicated_file2 = dir.clone();
        complicated_file2.push("../dir/file2");
        assert!(is_same_file(&complicated_file2, &file2));
    }
}
