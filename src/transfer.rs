//! The window that shows how far a command is.

use leptos::prelude::*;
use serde::{Serialize, de::DeserializeOwned};

use crate::components::Modal;
use crate::error::IpcError;
use crate::invoke::invoke_command_with_channel;
use crate::ipc_channel::IpcChannel;
use crate::ipc_types::ProgressUpdate;

/// What the window shows.
#[derive(Clone, Default)]
struct Progress {
    /// How many commands are running. Without one, there is no window.
    running_commands: usize,
    /// How far the last command is that has said it. A short one, or one that fails, may never say it.
    latest: Option<ProgressUpdate>,
}

impl Progress {
    fn start_command(&mut self) {
        self.running_commands += 1;
        self.latest = None;
    }

    /// A message can arrive after the command has ended. Then it doesn't open the window again.
    fn report(&mut self, update: ProgressUpdate) {
        self.latest = Some(update);
    }

    fn end_command(&mut self) {
        self.running_commands -= 1;
    }

    fn is_shown(&self) -> bool {
        self.running_commands > 0
    }
}

/// Runs commands, and shows a window for exactly as long as one of them runs.
///
/// The window can't be closed in another way, and it covers everything else. So only [`Self::invoke`] opens and
/// closes it, and never because of what the command says: an empty file has no 100%, and neither has an error.
///
/// Show it with [`ProgressModal`] on the page that runs the commands.
#[derive(Clone, Copy)]
pub struct CommandProgress {
    progress: RwSignal<Progress>,
}

impl CommandProgress {
    /// Creates the progress of a page that hasn't run a command yet.
    pub fn new() -> Self {
        Self {
            progress: RwSignal::default(),
        }
    }

    /// Runs a command that reports to a `progress` channel, with the window open until it has ended.
    pub async fn invoke<A, R>(self, command: &str, args: &A) -> Result<R, IpcError>
    where
        A: Serialize,
        R: DeserializeOwned,
    {
        let channel = IpcChannel::<ProgressUpdate>::new();
        channel.on_message(move |update| {
            self.progress.update(|progress| progress.report(update));
        });
        self.progress.update(Progress::start_command);
        let result = invoke_command_with_channel(command, args, "progress", channel.inner()).await;
        self.progress.update(Progress::end_command);
        result
    }
}

impl Default for CommandProgress {
    fn default() -> Self {
        Self::new()
    }
}

/// The window for the commands of a [`CommandProgress`].
#[component]
pub fn ProgressModal(
    /// The commands to show.
    progress: CommandProgress,
    /// What the commands do, for the user.
    title: &'static str,
) -> impl IntoView {
    let progress = progress.progress;
    view! {
        <Modal
            open=Signal::derive(move || progress.read().is_shown())
            // The command can't be stopped, so the window stays.
            on_close=|| {}
        >
            <div data-testid="progress-modal">
                <h2 class="text-lg text-bone mb-4">{title}</h2>
                {move || match progress.get().latest {
                    None => view! {
                        <div class="mb-2">
                            <div class="h-2 bg-surface-overlay rounded-full overflow-hidden">
                                <div class="h-full bg-rune/40 animate-pulse w-full" />
                            </div>
                        </div>
                        <p class="text-sm text-text-secondary">"Preparing…"</p>
                    }.into_any(),
                    Some(ProgressUpdate { percent, status, .. }) => view! {
                        <div class="mb-2">
                            <div class="h-2 bg-surface-overlay rounded-full overflow-hidden">
                                <div
                                    class="h-full bg-rune transition-all"
                                    style=format!("width: {percent}%")
                                />
                            </div>
                        </div>
                        <p class="text-sm text-text-secondary">{status}</p>
                    }.into_any(),
                }}
            </div>
        </Modal>
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn done() -> ProgressUpdate {
        ProgressUpdate {
            percent: 100,
            bytes_processed: 1,
            bytes_total: 1,
            status: "Uploading".into(),
        }
    }

    #[test]
    fn test_progress_is_shown_until_the_last_command_has_ended() {
        let mut progress = Progress::default();
        progress.start_command();
        progress.start_command();
        progress.end_command();
        assert!(progress.is_shown());
        progress.end_command();
        assert!(!progress.is_shown());
    }

    #[test]
    fn test_progress_is_not_opened_or_closed_by_a_message() {
        let mut progress = Progress::default();
        progress.start_command();
        progress.report(done());
        assert!(progress.is_shown());
        progress.end_command();
        progress.report(done());
        assert!(!progress.is_shown());
    }

    #[test]
    fn test_progress_forgets_the_command_before() {
        let mut progress = Progress::default();
        progress.start_command();
        progress.report(done());
        progress.end_command();
        progress.start_command();
        assert!(progress.latest.is_none());
    }
}
