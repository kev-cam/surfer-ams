use camino::Utf8PathBuf;
use eyre::WrapErr as _;
use futures::FutureExt as _;
use tracing::{error, info, trace};

use crate::{
    SystemState,
    async_util::perform_async_work,
    channels::checked_send,
    message::Message,
    wave_source::{LoadProgress, LoadProgressStatus},
};

impl SystemState {
    /// After user messages are addressed, we try to execute batch commands as they are ready to run
    pub(crate) fn handle_batch_commands(&mut self) {
        let mut should_exit = false;
        // we only execute commands while we aren't waiting for background operations to complete
        while self.can_start_batch_command() {
            if let Some(cmd) = self.batch_messages.pop_front() {
                // (a command file's lines come as ExecuteBatchCommand: their
                // `exit` is parsed only when it is applied, to a Message::Exit
                // that `update` ignores, so it is recognised here)
                if is_exit(&cmd) {
                    should_exit = true;
                }
                info!("Applying batch command: {cmd:?}");
                self.update(cmd);
            } else {
                break; // no more messages
            }
        }

        // if there are no messages and all operations have completed, we are done
        if !self.batch_messages_completed
            && self.batch_messages.is_empty()
            && self.can_start_batch_command()
        {
            self.batch_messages_completed = true;

            if should_exit {
                info!("Exiting due to batch command");
                let sender = self.channels.msg_sender.clone();
                checked_send(&sender, Message::Exit);
            }
        }
    }

    /// Returns whether it is OK to start a new batch command.
    pub(crate) fn can_start_batch_command(&self) -> bool {
        // if the progress tracker is none -> all operations have completed
        self.progress_tracker.is_none()
    }

    /// Returns true once all batch commands have been completed and their effects are all executed.
    #[cfg(test)]
    pub(crate) fn batch_commands_completed(&self) -> bool {
        debug_assert!(
            self.batch_messages_completed || !self.batch_messages.is_empty(),
            "completed implies no commands"
        );
        self.batch_messages_completed
    }

    pub fn add_batch_commands<I: IntoIterator<Item = String>>(&mut self, commands: I) {
        let messages = self.parse_batch_commands(commands);
        self.add_batch_messages(messages);
    }

    #[inline(always)]
    pub fn add_batch_messages<I: IntoIterator<Item = Message>>(&mut self, messages: I) {
        messages
            .into_iter()
            .for_each(|msg| self.add_batch_message(msg));
    }

    #[inline(always)]
    pub fn add_batch_message(&mut self, msg: Message) {
        self.batch_messages.push_back(msg);
        self.batch_messages_completed = false;
    }

    #[inline(always)]
    fn parse_batch_commands<I: IntoIterator<Item = String>>(&mut self, cmds: I) -> Vec<Message> {
        trace!("Parsing batch commands");

        cmds
            .into_iter()
            // Add line numbers
            .enumerate()
            // trace
            .map(|(no, line)| {
                trace!("{no: >2} {line}");
                (no, line)
            })
            // Make the line numbers start at 1 as is tradition
            .map(|(no, line)| (no + 1, line))
            .map(|(no, line)| (no, line.trim().to_string()))
            // NOTE: Safe unwrap. Split will always return one element
            .map(|(no, line)| (no, line.split('#').next().unwrap().to_string()))
            .filter(|(_no, line)| !line.is_empty())
            .flat_map(|(no, line)| {
                line.split(';')
                    .map(|cmd| (no, cmd.trim().to_string()))
                    .collect::<Vec<_>>()
            })
            .filter_map(|(no, command)| {
                if let Some(path_str) = command.strip_prefix("run_command_file ") {
                    // Load commands from other file in place, otherwise they will be
                    // loaded when the corresponding message is processed, leading to
                    // a different position in the processing than expected.
                    #[cfg(not(target_arch = "wasm32"))]
                    {
                        let path_str = path_str.trim().trim_matches('"'); // remove quotes if present
                        if path_str.is_empty() {
                            error!("Empty path in run_command_file on line {no}");
                            return None;
                        }
                        match Utf8PathBuf::from_path_buf(path_str.into()) {
                            Ok(utf8_path) => {
                                self.add_batch_commands(read_command_file(&utf8_path));
                            }
                            Err(_) => {
                                error!("Invalid UTF-8 path in run_command_file on line {no}: {path_str}");
                            }
                        }
                    }
                    #[cfg(target_arch = "wasm32")]
                    error!("Cannot use run_command_file in command files running on WASM");
                    None
                } else {
                    Some(Message::ExecuteBatchCommand { line: no, command })
                }
            })
            .collect::<Vec<_>>()
    }

    pub(crate) fn load_commands_from_url(&mut self, url: String) {
        #[cfg(all(not(target_arch = "wasm32"), feature = "https"))]
        crate::async_util::ensure_rustls_crypto_provider();
        let sender = self.channels.msg_sender.clone();
        let url_ = url.clone();
        perform_async_work(async move {
            let maybe_response = reqwest::get(&url)
                .map(|e| e.with_context(|| format!("Failed to fetch {url}")))
                .await
                .and_then(|response| {
                    response.error_for_status().with_context(|| {
                        format!("Failed to fetch {url}: server returned error status")
                    })
                });
            let response: reqwest::Response = match maybe_response {
                Ok(r) => r,
                Err(e) => {
                    error!("{e:?}");
                    return;
                }
            };

            // load the body to get at the file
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
            checked_send(&sender, Message::CommandFileDownloaded(url, bytes));
        });

        self.progress_tracker = Some(LoadProgress::new(LoadProgressStatus::Downloading(url_)));
    }
}

#[must_use]
pub fn read_command_file(cmd_file: &Utf8PathBuf) -> Vec<String> {
    std::fs::read_to_string(cmd_file)
        .map_err(|e| error!("Failed to read commands from {cmd_file}. {e:#?}"))
        .ok()
        .map(|file_content| file_content.lines().map(str::to_string).collect())
        .unwrap_or_default()
}

#[must_use]
pub fn read_command_bytes(bytes: Vec<u8>) -> Vec<String> {
    String::from_utf8(bytes)
        .map_err(|e| error!("Failed to read commands from file. {e:#?}"))
        .ok()
        .map(|file_content| file_content.lines().map(str::to_string).collect())
        .unwrap_or_default()
}

/// A batch message that ends the batch with an exit: `Message::Exit`, or a
/// command file's `exit`
fn is_exit(cmd: &Message) -> bool {
    match cmd {
        Message::Exit => true,
        Message::ExecuteBatchCommand { command, .. } => command.trim() == "exit",
        _ => false,
    }
}

#[cfg(test)]
mod exit_tests {
    use super::*;
    use crate::StartupParams;

    /// `exit` in a command file (or after `-c`) exits once the commands
    /// before it are done: an Exit goes to the UI, which closes the window
    #[test]
    fn a_command_files_exit_exits() {
        let mut state = SystemState::new_default_config()
            .unwrap()
            .with_params(StartupParams::default());
        // (what -c FILE adds: lines of the file, each an ExecuteBatchCommand)
        state.add_batch_commands(["toggle_menu".to_string(), " exit ".to_string()]);
        assert!(matches!(
            state.batch_messages.back(),
            Some(Message::ExecuteBatchCommand { .. })
        ));
        state.handle_batch_commands();
        let sent: Vec<Message> = state.channels.msg_receiver.try_iter().collect();
        assert!(
            sent.iter().any(|m| matches!(m, Message::Exit)),
            "no Exit sent: {sent:?}"
        );
    }

    #[test]
    fn other_commands_do_not_exit() {
        let mut state = SystemState::new_default_config()
            .unwrap()
            .with_params(StartupParams::default());
        state.add_batch_commands(["toggle_menu".to_string(), "exit_fullscreen".to_string()]);
        state.handle_batch_commands();
        let sent: Vec<Message> = state.channels.msg_receiver.try_iter().collect();
        assert!(!sent.iter().any(|m| matches!(m, Message::Exit)), "{sent:?}");
    }
}
