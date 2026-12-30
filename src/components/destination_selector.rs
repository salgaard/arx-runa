//! Lets the user choose a storage and fill in what it needs, such as a folder or a login.
//!
//! [`DestinationSelector`] reports a [`StorageChoice`]: the complete storage, or what is still
//! missing. So a form can't continue with half of one, or with the kind that was selected before.

use std::time::Duration;

use gloo_timers::future::sleep;
use leptos::prelude::*;

use crate::dialog::open_directory_dialog;
use crate::invoke::invoke_command;
use crate::ipc_types::{
    BeginGoogleDriveSetupRequest, BeginOauthSetupResponse, CancelOauthSetupRequest, ChosenLogin,
    ChosenStorage, DriveChoice, Login, OauthPollResponse, OpenUrlRequest, PollOauthSetupRequest,
    SelectOauthDriveRequest,
};

/// Explains how to make the client ID that Google Drive needs.
const GOOGLE_DRIVE_GUIDE_URL: &str = "https://salgaard.github.io/arx-runa/guides/google-drive.html";

// ─── Destination kind ────────────────────────────────────────────────────────

/// The kinds of storage that the user can choose from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DestinationKind {
    /// A folder on this computer, on a drive or on a network share.
    Folder,
    /// Backblaze B2 object storage (key-ID + app-key credentials).
    BackblazeB2,
    /// Microsoft OneDrive (OAuth; prompts to choose a drive when several exist).
    OneDrive,
    /// Google Drive (OAuth).
    GoogleDrive,
    /// Any rclone remote — user pastes a full INI stanza.
    CustomRclone,
}

impl DestinationKind {
    /// The name that the user sees.
    pub fn name(self) -> &'static str {
        match self {
            DestinationKind::Folder => "Folder or drive",
            DestinationKind::BackblazeB2 => "Backblaze B2",
            DestinationKind::OneDrive => "OneDrive",
            DestinationKind::GoogleDrive => "Google Drive",
            DestinationKind::CustomRclone => "Custom (Rclone)",
        }
    }

    /// Returns `true` for providers that use the two-phase OAuth flow.
    fn is_oauth(self) -> bool {
        matches!(
            self,
            DestinationKind::OneDrive | DestinationKind::GoogleDrive
        )
    }
}

// ─── The choice ───────────────────────────────────────────────────────────────

/// The complete storage, or what the user still has to do, in words for a message.
pub type StorageChoice = Result<ChosenStorage, String>;

/// What a form has before the user has chosen anything.
pub fn nothing_chosen() -> StorageChoice {
    Err("Choose a storage".to_string())
}

/// Everything that the user can fill in, for all kinds of storage.
#[derive(Default)]
struct StorageFields {
    folder_path: String,
    b2_key_id: String,
    b2_application_key: String,
    rclone_config: String,
    /// For Backblaze B2 and rclone.
    bucket: String,
    /// For Backblaze B2 and rclone.
    cloud_folder: String,
    /// The login from the browser. `None` until the user has signed in to the selected provider.
    oauth_login: Option<Login>,
    oauth_folder: String,
}

/// Returns the storage if everything that this kind needs is filled in.
///
/// Whether it can be used, such as a path that must be complete, is checked by the backend.
fn storage_from_fields(kind: Option<DestinationKind>, fields: StorageFields) -> StorageChoice {
    let require = |value: &str, message: &str| {
        if value.trim().is_empty() {
            Err(message.to_string())
        } else {
            Ok(())
        }
    };
    let Some(kind) = kind else {
        return nothing_chosen();
    };
    match kind {
        DestinationKind::Folder => {
            require(&fields.folder_path, "Choose a folder for the storage")?;
            Ok(ChosenStorage::Folder {
                path: fields.folder_path,
            })
        }
        DestinationKind::BackblazeB2 => {
            require(&fields.b2_key_id, "Enter the key ID of Backblaze B2")?;
            require(
                &fields.b2_application_key,
                "Enter the application key of Backblaze B2",
            )?;
            require(&fields.bucket, "Enter the bucket of Backblaze B2")?;
            Ok(ChosenStorage::Cloud {
                // Copied text often has a space at the end, which B2 would refuse.
                login: ChosenLogin::Settings(Login::new(
                    "b2",
                    [
                        ("account", fields.b2_key_id.trim()),
                        ("key", fields.b2_application_key.trim()),
                    ],
                )),
                bucket: fields.bucket,
                folder: fields.cloud_folder,
            })
        }
        DestinationKind::OneDrive | DestinationKind::GoogleDrive => {
            let login = fields
                .oauth_login
                .ok_or_else(|| format!("Connect {} first", kind.name()))?;
            Ok(ChosenStorage::Cloud {
                login: ChosenLogin::Settings(login),
                bucket: String::new(),
                folder: fields.oauth_folder,
            })
        }
        DestinationKind::CustomRclone => {
            require(&fields.rclone_config, "Paste a section of an rclone config")?;
            Ok(ChosenStorage::Cloud {
                login: ChosenLogin::PastedSection(fields.rclone_config),
                bucket: fields.bucket,
                folder: fields.cloud_folder,
            })
        }
    }
}

// ─── OAuth state machine ──────────────────────────────────────────────────────

/// State of an in-progress OAuth setup flow. It has no `Debug`, because it can hold the login.
#[derive(Clone, PartialEq)]
enum OAuthFlowState {
    /// No OAuth in progress.
    Idle,
    /// `begin_*_setup` IPC call is in flight.
    Starting,
    /// rclone is running; user is completing the browser flow.
    WaitingForBrowser { setup_id: String, auth_url: String },
    /// Account exposes multiple drives; user must pick one before finishing.
    SelectingDrive {
        setup_id: String,
        drives: Vec<DriveChoice>,
    },
    /// `select_oauth_drive` is in flight after the user picked a drive.
    FinishingDrive,
    /// The user has signed in, and this is the login.
    Completed { login: Login },
    /// OAuth failed.
    Failed { message: String },
}

// ─── Component ────────────────────────────────────────────────────────────────

/// The kinds of storage, with the fields that belong to the selected one.
#[component]
pub fn DestinationSelector(
    /// Called at the start and after each change, with the storage or with what is missing.
    on_change: impl Fn(StorageChoice) + 'static,
    /// Called when the user selects another kind, before anything is filled in.
    #[prop(optional)]
    on_kind_change: Option<Box<dyn Fn(DestinationKind) + Send + Sync>>,
    /// Called with `true` when an OAuth flow is in progress, `false` when it ends.
    #[prop(optional)]
    on_oauth_pending_change: Option<Box<dyn Fn(bool) + Send + Sync>>,
    /// Signs in to this kind only: hides the list of kinds and the folder name.
    #[prop(optional)]
    sign_in_only: Option<DestinationKind>,
) -> impl IntoView {
    let (kind, set_kind) = signal(sign_in_only);
    let (google_client_id, set_google_client_id) = signal(String::new());
    let (google_client_secret, set_google_client_secret) = signal(String::new());
    let (folder_path, set_folder_path) = signal(String::new());
    let (b2_key_id, set_b2_key_id) = signal(String::new());
    let (b2_application_key, set_b2_application_key) = signal(String::new());
    let (bucket, set_bucket) = signal(String::new());
    let (cloud_folder, set_cloud_folder) = signal(String::new());
    let (rclone_config, set_rclone_config) = signal(String::new());
    let (oauth_folder, set_oauth_folder) = signal(String::from("arx-runa"));
    let (oauth_state, set_oauth_state) = signal(OAuthFlowState::Idle);

    let on_kind_change_sv = StoredValue::new(on_kind_change);
    let on_oauth_pending_sv = StoredValue::new(on_oauth_pending_change);

    let choice = Memo::new(move |_| {
        storage_from_fields(
            kind.get(),
            StorageFields {
                folder_path: folder_path.get(),
                b2_key_id: b2_key_id.get(),
                b2_application_key: b2_application_key.get(),
                bucket: bucket.get(),
                cloud_folder: cloud_folder.get(),
                rclone_config: rclone_config.get(),
                oauth_login: match oauth_state.get() {
                    OAuthFlowState::Completed { login } => Some(login),
                    _ => None,
                },
                oauth_folder: oauth_folder.get(),
            },
        )
    });
    Effect::new(move |_| on_change(choice.get()));

    // Notify caller whenever OAuth pending state changes.
    Effect::new(move |_| {
        let pending = matches!(
            oauth_state.get(),
            OAuthFlowState::Starting
                | OAuthFlowState::WaitingForBrowser { .. }
                | OAuthFlowState::SelectingDrive { .. }
                | OAuthFlowState::FinishingDrive
        );
        on_oauth_pending_sv.with_value(|cb| {
            if let Some(cb) = cb {
                cb(pending);
            }
        });
    });

    let browse_folder = move |_| {
        leptos::task::spawn_local(async move {
            if let Some(path) = open_directory_dialog().await {
                set_folder_path.set(path);
            }
        });
    };

    // Stops the sign-in, and removes the login that it may have saved on the disk already.
    let cancel_setup = move |setup_id: String| {
        leptos::task::spawn_local(async move {
            let request = CancelOauthSetupRequest { setup_id };
            let _ = invoke_command::<_, ()>("cancel_oauth_setup", &request).await;
        });
    };
    let cancel_unfinished_setup = move || {
        if let Some(
            OAuthFlowState::WaitingForBrowser { setup_id, .. }
            | OAuthFlowState::SelectingDrive { setup_id, .. },
        ) = oauth_state.try_get_untracked()
        {
            cancel_setup(setup_id);
        }
    };
    on_cleanup(cancel_unfinished_setup);

    let handle_kind_change = move |new_kind: DestinationKind| {
        cancel_unfinished_setup();
        set_oauth_state.set(OAuthFlowState::Idle);
        set_kind.set(Some(new_kind));
        on_kind_change_sv.with_value(|cb| {
            if let Some(cb) = cb {
                cb(new_kind);
            }
        });
    };

    // Used after the browser, and after the user has picked a drive.
    let complete_with_login = move |login: Login| {
        set_google_client_secret.set(String::new());
        set_oauth_state.set(OAuthFlowState::Completed { login });
    };
    // The user can cancel, select another kind or leave the page while the app waits for an answer.
    // The answer is then for a provider that isn't selected any more, and the state can be gone.
    let is_waiting_for = move |expected: &str| {
        matches!(
            oauth_state.try_get_untracked(),
            Some(OAuthFlowState::WaitingForBrowser { setup_id, .. }) if setup_id == expected
        )
    };

    let begin_oauth = StoredValue::new(move |provider_kind: DestinationKind| {
        set_oauth_state.set(OAuthFlowState::Starting);
        leptos::task::spawn_local(async move {
            let begin_result = match provider_kind {
                DestinationKind::GoogleDrive => {
                    invoke_command::<_, BeginOauthSetupResponse>(
                        "begin_google_drive_setup",
                        &BeginGoogleDriveSetupRequest {
                            client_id: google_client_id.get_untracked(),
                            client_secret: google_client_secret.get_untracked(),
                        },
                    )
                    .await
                }
                DestinationKind::OneDrive => {
                    invoke_command::<_, BeginOauthSetupResponse>("begin_onedrive_setup", &()).await
                }
                _ => return,
            };

            let is_still_wanted = kind.try_get_untracked() == Some(Some(provider_kind))
                && oauth_state.try_get_untracked() == Some(OAuthFlowState::Starting);
            if !is_still_wanted {
                if let Ok(response) = begin_result {
                    cancel_setup(response.setup_id);
                }
                return;
            }
            let response = match begin_result {
                Ok(response) => response,
                Err(error) => {
                    set_oauth_state.set(OAuthFlowState::Failed {
                        message: error.to_string(),
                    });
                    return;
                }
            };

            let setup_id = response.setup_id.clone();
            let auth_url = response.auth_url.clone();
            set_oauth_state.set(OAuthFlowState::WaitingForBrowser {
                setup_id: setup_id.clone(),
                auth_url,
            });

            // 150 polls × 2 s = 5 minutes frontend timeout.
            let mut polls_remaining: u32 = 150;
            loop {
                sleep(Duration::from_secs(2)).await;

                if !is_waiting_for(&setup_id) {
                    break;
                }

                if polls_remaining == 0 {
                    cancel_setup(setup_id);
                    set_oauth_state.set(OAuthFlowState::Failed {
                        message: "Cloud provider authorization timed out. Please try again.".into(),
                    });
                    break;
                }
                polls_remaining -= 1;

                let poll_result = invoke_command::<_, OauthPollResponse>(
                    "poll_oauth_setup",
                    &PollOauthSetupRequest {
                        setup_id: setup_id.clone(),
                    },
                )
                .await;

                // It was cancelled during the poll, which may have saved a login since then.
                if !is_waiting_for(&setup_id) {
                    cancel_setup(setup_id);
                    break;
                }
                match poll_result {
                    Err(error) => {
                        cancel_setup(setup_id);
                        set_oauth_state.set(OAuthFlowState::Failed {
                            message: error.to_string(),
                        });
                        break;
                    }
                    Ok(OauthPollResponse::Pending) => {
                        continue;
                    }
                    Ok(OauthPollResponse::NeedsDriveSelection { drives }) => {
                        // Stop polling and hand off to the picker dialog.
                        set_oauth_state.set(OAuthFlowState::SelectingDrive {
                            setup_id: setup_id.clone(),
                            drives,
                        });
                        break;
                    }
                    Ok(OauthPollResponse::Failed { message }) => {
                        set_oauth_state.set(OAuthFlowState::Failed { message });
                        break;
                    }
                    Ok(OauthPollResponse::Completed { login }) => {
                        complete_with_login(login);
                        break;
                    }
                }
            }
        });
    });

    // Resume the flow once the user picks a drive in the chooser dialog.
    let select_drive = StoredValue::new(move |setup_id: String, drive_id: String| {
        set_oauth_state.set(OAuthFlowState::FinishingDrive);
        leptos::task::spawn_local(async move {
            let result = invoke_command::<_, OauthPollResponse>(
                "select_oauth_drive",
                &SelectOauthDriveRequest { setup_id, drive_id },
            )
            .await;
            if oauth_state.try_get_untracked() != Some(OAuthFlowState::FinishingDrive) {
                return;
            }
            match result {
                Err(error) => set_oauth_state.set(OAuthFlowState::Failed {
                    message: error.to_string(),
                }),
                Ok(OauthPollResponse::Completed { login }) => {
                    complete_with_login(login);
                }
                Ok(OauthPollResponse::Failed { message }) => {
                    set_oauth_state.set(OAuthFlowState::Failed { message });
                }
                Ok(_) => set_oauth_state.set(OAuthFlowState::Failed {
                    message: "Unexpected response while selecting a drive. Please try again."
                        .into(),
                }),
            }
        });
    });

    let cancel_oauth = move |_| {
        cancel_unfinished_setup();
        set_oauth_state.set(OAuthFlowState::Idle);
    };

    let field_class = "w-full bg-surface-overlay border border-border-default rounded-lg px-3 py-2 text-bone text-sm focus:outline-none focus:border-rune";

    let render_option = move |option: DestinationKind,
                              desc: &'static str,
                              sharing_supported: bool| {
        let is_selected = move || kind.get() == Some(option);
        view! {
            <label
                class="flex items-start gap-3 p-3 border rounded-lg cursor-pointer hover:bg-surface-overlay transition-colors"
                class=("border-rune", is_selected)
                class=("bg-surface-overlay", is_selected)
                class=("border-border-default", move || !is_selected())
            >
                <input
                    type="radio"
                    name="destination-kind"
                    data-testid=format!("storage-{option:?}")
                    checked=is_selected
                    on:change=move |_| handle_kind_change(option)
                    class="mt-0.5 cursor-pointer accent-rune"
                />
                <div class="flex-1 min-w-0">
                    <div class="flex items-center gap-2 flex-wrap">
                        <span class="font-medium text-bone text-sm">{option.name()}</span>
                        {if sharing_supported {
                            view! {
                                <span class="text-xs px-1.5 py-0.5 rounded bg-green-900/40 text-green-400 border border-green-800/40 whitespace-nowrap">
                                    "Sharing Supported"
                                </span>
                            }.into_any()
                        } else {
                            view! {
                                <span class="text-xs px-1.5 py-0.5 rounded bg-surface-overlay text-text-muted border border-border-default whitespace-nowrap">
                                    "No sharing"
                                </span>
                            }.into_any()
                        }}
                    </div>
                    <div class="text-xs text-text-secondary mt-0.5">{desc}</div>
                </div>
            </label>
        }
    };

    let bucket_and_folder = move |bucket_label: &'static str| {
        view! {
            <div class="space-y-1">
                <label class="text-xs text-text-secondary">{bucket_label}</label>
                <input
                    type="text"
                    data-testid="storage-bucket"
                    placeholder="my-arx-bucket"
                    prop:value=move || bucket.get()
                    on:input=move |ev| set_bucket.set(event_target_value(&ev))
                    class=field_class
                />
            </div>
            <div class="space-y-1">
                <label class="text-xs text-text-secondary">"Folder (optional)"</label>
                <input
                    type="text"
                    placeholder="arx-runa/vault"
                    prop:value=move || cloud_folder.get()
                    on:input=move |ev| set_cloud_folder.set(event_target_value(&ev))
                    class=field_class
                />
            </div>
        }
    };

    // Also shown after signing in, because the name can still turn out to be in use or not allowed.
    let oauth_folder_field = move || {
        sign_in_only.is_none().then(|| {
            view! {
                <div class="space-y-1">
                    <label class="text-xs text-text-secondary">"Folder name"</label>
                    <input
                        type="text"
                        data-testid="storage-cloud-folder"
                        placeholder="arx-runa"
                        prop:value=move || oauth_folder.get()
                        on:input=move |ev| set_oauth_folder.set(event_target_value(&ev))
                        class=field_class
                    />
                    <p class="text-xs text-text-secondary">
                        "Subfolder to create inside your cloud drive. Leave blank to use the drive root."
                    </p>
                </div>
            }
        })
    };

    view! {
        <div class="space-y-3">
            {sign_in_only.is_none().then(|| view! {
            {render_option(DestinationKind::Folder,
                "A folder on this computer, a USB drive or a network share — must be connected to sync and to open files", false)}
            {render_option(DestinationKind::BackblazeB2,
                "Object storage via Backblaze B2 — key ID and application key", true)}
            {render_option(DestinationKind::OneDrive,
                "Personal Microsoft OneDrive — sign in with your Microsoft account", false)}
            {render_option(DestinationKind::GoogleDrive,
                "Google Drive — sign in with your Google account and your own client ID", true)}
            {render_option(DestinationKind::CustomRclone,
                "Any rclone-compatible remote — paste your rclone config stanza", false)}
            })}

            // ── Folder ────────────────────────────────────────────────────────
            <Show when=move || kind.get() == Some(DestinationKind::Folder)>
                <div class="mt-2 space-y-1">
                    <label class="text-xs text-text-secondary">"Folder"</label>
                    <div class="flex gap-2">
                        <input
                            type="text"
                            data-testid="storage-folder"
                            placeholder="E:\\arx-runa or /media/usb/arx-runa"
                            prop:value=move || folder_path.get()
                            on:input=move |ev| set_folder_path.set(event_target_value(&ev))
                            class=field_class
                        />
                        <button
                            type="button"
                            on:click=browse_folder
                            class="px-3 py-2 rounded-lg border border-border-default text-bone text-sm cursor-pointer hover:bg-surface-overlay transition-colors whitespace-nowrap"
                        >
                            "Browse"
                        </button>
                    </div>
                </div>
            </Show>

            // ── Backblaze B2 ─────────────────────────────────────────────────
            <Show when=move || kind.get() == Some(DestinationKind::BackblazeB2)>
                <div class="mt-2 space-y-3">
                    <div class="p-3 bg-surface-overlay border border-border-default rounded-lg">
                        <p class="text-xs text-text-secondary">
                            "Enter your Backblaze B2 application key credentials. "
                            "Find these in the B2 Console under "
                            <span class="text-rune">"Account → App Keys"</span>
                            "."
                        </p>
                    </div>
                    <div class="space-y-1">
                        <label class="text-xs text-text-secondary">"Key ID"</label>
                        <input
                            type="text"
                            placeholder="123456789abcdef"
                            prop:value=move || b2_key_id.get()
                            on:input=move |ev| {
                                use leptos::prelude::event_target_value;
                                set_b2_key_id.set(event_target_value(&ev));
                            }
                            class=field_class
                        />
                    </div>
                    <div class="space-y-1">
                        <label class="text-xs text-text-secondary">"Application Key"</label>
                        <input
                            type="password"
                            placeholder="K003..."
                            prop:value=move || b2_application_key.get()
                            on:input=move |ev| {
                                use leptos::prelude::event_target_value;
                                set_b2_application_key.set(event_target_value(&ev));
                            }
                            class=field_class
                        />
                    </div>
                    {bucket_and_folder("Bucket")}
                </div>
            </Show>

            // ── OneDrive / Google Drive — shared OAuth flow UI ────────────────
            <Show when=move || kind.get().is_some_and(DestinationKind::is_oauth)>
                {move || {
                    let Some(current_kind) = kind.get() else {
                        return ().into_any();
                    };
                    let provider_name = current_kind.name();
                    let scope_note = match current_kind {
                        DestinationKind::OneDrive => {
                            "Connects to Microsoft OneDrive. If your account has more \
                            than one drive, you'll be asked which one to use."
                        }
                        _ => {
                            "Connects to your Google Drive. \
                            Shared drives and Workspace accounts may need Custom (Rclone)."
                        }
                    };

                    match oauth_state.get() {
                        OAuthFlowState::Idle | OAuthFlowState::Failed { .. } => {
                            let error_msg = if let OAuthFlowState::Failed { message } = oauth_state.get() {
                                Some(message)
                            } else {
                                None
                            };
                            view! {
                                <div class="mt-2 space-y-3">
                                    <div class="p-3 bg-surface-overlay border border-border-default rounded-lg">
                                        <p class="text-xs text-text-secondary">{scope_note}</p>
                                    </div>
                                    {(current_kind == DestinationKind::GoogleDrive).then(|| view! {
                                        <p class="text-xs text-text-secondary">
                                            "Google Drive needs a client ID and client secret of your own. "
                                            "They are free, and only you control them. "
                                            <button
                                                type="button"
                                                on:click=move |_| {
                                                    leptos::task::spawn_local(async {
                                                        let _ = invoke_command::<_, ()>(
                                                            "open_url",
                                                            &OpenUrlRequest { url: GOOGLE_DRIVE_GUIDE_URL.into() },
                                                        )
                                                        .await;
                                                    });
                                                }
                                                class="text-rune hover:underline cursor-pointer"
                                            >
                                                "How to get them ↗"
                                            </button>
                                        </p>
                                        <div class="space-y-1">
                                            <label class="text-xs text-text-secondary">"Client ID"</label>
                                            <input
                                                type="text"
                                                data-testid="google-client-id"
                                                placeholder="….apps.googleusercontent.com"
                                                prop:value=move || google_client_id.get()
                                                on:input=move |ev| set_google_client_id.set(event_target_value(&ev))
                                                class=field_class
                                            />
                                        </div>
                                        <div class="space-y-1">
                                            <label class="text-xs text-text-secondary">"Client secret"</label>
                                            <input
                                                type="password"
                                                data-testid="google-client-secret"
                                                placeholder="GOCSPX-…"
                                                prop:value=move || google_client_secret.get()
                                                on:input=move |ev| set_google_client_secret.set(event_target_value(&ev))
                                                class=field_class
                                            />
                                        </div>
                                    })}
                                    {oauth_folder_field()}
                                    {error_msg.map(|msg| view! {
                                        <div class="p-3 bg-surface-overlay border border-red-500 rounded-lg">
                                            <p class="text-xs text-red-400">{msg}</p>
                                        </div>
                                    })}
                                    <button
                                        type="button"
                                        on:click=move |_| begin_oauth.with_value(|f| f(current_kind))
                                        disabled=move || {
                                            current_kind == DestinationKind::GoogleDrive
                                                && (google_client_id.read().trim().is_empty()
                                                    || google_client_secret.read().trim().is_empty())
                                        }
                                        class="w-full px-4 py-2 bg-rune text-white text-sm font-medium rounded-lg hover:bg-rune/90 transition-colors cursor-pointer disabled:opacity-50 disabled:cursor-not-allowed"
                                    >
                                        {format!("Connect {provider_name}")}
                                    </button>
                                </div>
                            }.into_any()
                        }
                        OAuthFlowState::Starting => view! {
                            <div class="mt-2 p-3 bg-surface-overlay border border-border-default rounded-lg flex items-center gap-2">
                                <div class="w-4 h-4 border-2 border-rune border-t-transparent rounded-full animate-spin" />
                                <span class="text-xs text-text-secondary">"Starting authorization…"</span>
                            </div>
                        }.into_any(),
                        OAuthFlowState::WaitingForBrowser { auth_url, .. } => view! {
                            <div class="mt-2 space-y-3">
                                <div class="p-3 bg-surface-overlay border border-border-default rounded-lg flex items-center gap-2">
                                    <div class="w-4 h-4 border-2 border-rune border-t-transparent rounded-full animate-spin" />
                                    <span class="text-xs text-text-secondary">
                                        "Waiting for browser authorization — complete sign-in then return here"
                                    </span>
                                </div>
                                <p class="text-xs text-text-secondary">
                                    "If your browser did not open, "
                                    <a
                                        href=auth_url
                                        target="_blank"
                                        class="text-rune underline hover:no-underline"
                                    >
                                        "click here to authorize"
                                    </a>
                                    "."
                                </p>
                                <button
                                    type="button"
                                    on:click=cancel_oauth
                                    class="w-full px-4 py-2 border border-border-default text-bone text-sm font-medium rounded-lg hover:bg-surface-overlay transition-colors cursor-pointer"
                                >
                                    "Cancel"
                                </button>
                            </div>
                        }.into_any(),
                        OAuthFlowState::SelectingDrive { setup_id, drives } => {
                            let drive_buttons = drives
                                .into_iter()
                                .map(|drive| {
                                    let setup_id = setup_id.clone();
                                    let drive_id = drive.id.clone();
                                    let label = drive.label.clone();
                                    view! {
                                        <button
                                            type="button"
                                            on:click=move |_| {
                                                select_drive.with_value(|f| {
                                                    f(setup_id.clone(), drive_id.clone())
                                                });
                                            }
                                            class="w-full px-3 py-2 border border-border-default text-bone text-sm rounded-lg hover:bg-surface-overlay transition-colors cursor-pointer text-left"
                                        >
                                            {label}
                                        </button>
                                    }
                                })
                                .collect_view();
                            view! {
                                <div class="mt-2 space-y-2">
                                    <p class="text-xs text-text-secondary">
                                        "This account has multiple drives. Choose which one to use:"
                                    </p>
                                    {drive_buttons}
                                    <button
                                        type="button"
                                        on:click=cancel_oauth
                                        class="w-full px-4 py-2 border border-border-default text-bone text-sm font-medium rounded-lg hover:bg-surface-overlay transition-colors cursor-pointer"
                                    >
                                        "Cancel"
                                    </button>
                                </div>
                            }.into_any()
                        }
                        OAuthFlowState::FinishingDrive => view! {
                            <div class="mt-2 p-3 bg-surface-overlay border border-border-default rounded-lg flex items-center gap-2">
                                <div class="w-4 h-4 border-2 border-rune border-t-transparent rounded-full animate-spin" />
                                <span class="text-xs text-text-secondary">"Finishing setup…"</span>
                            </div>
                        }.into_any(),
                        OAuthFlowState::Completed { .. } => view! {
                            <div class="mt-2 space-y-3">
                                <div class="p-3 bg-surface-overlay border border-green-500 rounded-lg flex items-center gap-2">
                                    <span class="text-green-400 text-lg">"✓"</span>
                                    <span class="text-xs text-bone">
                                        {format!("{provider_name} connected successfully")}
                                    </span>
                                </div>
                                {oauth_folder_field()}
                            </div>
                        }.into_any(),
                    }
                }}
            </Show>

            // ── Custom rclone ─────────────────────────────────────────────────
            <Show when=move || kind.get() == Some(DestinationKind::CustomRclone)>
                <div class="mt-2 space-y-3">
                    <div class="space-y-1">
                        <label class="text-xs text-text-secondary">"Rclone config section"</label>
                        <textarea
                            data-testid="storage-rclone-config"
                            placeholder="[myremote]\ntype = s3\n..."
                            prop:value=move || rclone_config.get()
                            on:input=move |ev| set_rclone_config.set(event_target_value(&ev))
                            class=format!("{field_class} h-32 font-mono resize-y")
                            rows="6"
                        />
                        <p class="text-xs text-text-secondary">
                            "Paste one complete section, starting with its [name]. \
                            OneDrive Business and SharePoint users should use this option."
                        </p>
                    </div>
                    {bucket_and_folder("Bucket or share (for S3, SMB and similar storages)")}
                </div>
            </Show>
        </div>
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const KINDS: [DestinationKind; 5] = [
        DestinationKind::Folder,
        DestinationKind::BackblazeB2,
        DestinationKind::OneDrive,
        DestinationKind::GoogleDrive,
        DestinationKind::CustomRclone,
    ];

    fn everything_filled_in() -> StorageFields {
        StorageFields {
            folder_path: "/vault".into(),
            b2_key_id: " id".into(),
            b2_application_key: "key\n".into(),
            bucket: "bucket".into(),
            cloud_folder: "folder".into(),
            rclone_config: "[custom]\ntype = s3\n".into(),
            oauth_login: Some(Login::new("drive", [("token", "t")])),
            oauth_folder: "arx-runa".into(),
        }
    }

    /// Known issue 39: the form continued with an empty folder.
    #[test]
    fn test_storage_that_is_not_filled_in_says_what_is_missing() {
        assert!(storage_from_fields(None, everything_filled_in()).is_err());
        for kind in KINDS {
            assert!(
                storage_from_fields(Some(kind), StorageFields::default()).is_err(),
                "{kind:?}"
            );
            assert!(
                storage_from_fields(Some(kind), everything_filled_in()).is_ok(),
                "{kind:?}"
            );
        }
        let blank = StorageFields {
            folder_path: "  ".into(),
            ..Default::default()
        };
        assert!(storage_from_fields(Some(DestinationKind::Folder), blank).is_err());
    }

    #[test]
    fn test_backblaze_needs_all_three_fields() {
        type Clear = fn(&mut StorageFields);
        let cases: [(Clear, &str); 3] = [
            (|fields| fields.b2_key_id.clear(), "key ID"),
            (
                |fields| fields.b2_application_key.clear(),
                "application key",
            ),
            (|fields| fields.bucket.clear(), "bucket"),
        ];
        for (clear, missing) in cases {
            let mut fields = everything_filled_in();
            clear(&mut fields);
            let message = storage_from_fields(Some(DestinationKind::BackblazeB2), fields)
                .expect_err("incomplete");
            assert!(message.contains(missing), "{message}");
        }
    }

    /// The form used to keep what was filled in for the kind that was selected before.
    #[test]
    fn test_kind_without_a_login_never_uses_the_fields_of_another_kind() {
        for kind in [DestinationKind::OneDrive, DestinationKind::GoogleDrive] {
            let fields = StorageFields {
                oauth_login: None,
                ..everything_filled_in()
            };
            assert_eq!(
                storage_from_fields(Some(kind), fields),
                Err(format!("Connect {} first", kind.name()))
            );
        }
    }

    #[test]
    fn test_custom_storage_has_a_bucket_and_a_folder() {
        assert_eq!(
            storage_from_fields(Some(DestinationKind::CustomRclone), everything_filled_in()),
            Ok(ChosenStorage::Cloud {
                login: ChosenLogin::PastedSection("[custom]\ntype = s3\n".into()),
                bucket: "bucket".into(),
                folder: "folder".into(),
            })
        );
    }

    #[test]
    fn test_storage_has_the_fields_of_its_own_kind() {
        let choice = |kind| storage_from_fields(Some(kind), everything_filled_in()).unwrap();
        assert_eq!(
            choice(DestinationKind::Folder),
            ChosenStorage::Folder {
                path: "/vault".into()
            }
        );
        assert_eq!(
            choice(DestinationKind::BackblazeB2),
            ChosenStorage::Cloud {
                login: ChosenLogin::Settings(Login::new("b2", [("account", "id"), ("key", "key")])),
                bucket: "bucket".into(),
                folder: "folder".into(),
            }
        );
        assert_eq!(
            choice(DestinationKind::GoogleDrive),
            ChosenStorage::Cloud {
                login: ChosenLogin::Settings(Login::new("drive", [("token", "t")])),
                bucket: String::new(),
                folder: "arx-runa".into(),
            }
        );
    }
}
