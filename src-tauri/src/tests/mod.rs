pub(crate) mod bundled_rclone;
pub(crate) mod imitated_onedrive;
mod scenarios_auth;
mod scenarios_backup;
mod scenarios_destinations;
mod scenarios_fetch_vault;
mod scenarios_folder_in_trash;
mod scenarios_interrupted_key_upload;
mod scenarios_key_change;
mod scenarios_lock;
mod scenarios_lock_anywhere;
mod scenarios_login;
mod scenarios_rclone;
mod scenarios_real_cloud;
mod scenarios_sharing;
mod scenarios_simultaneous_sync;
mod scenarios_storage_choice;
mod scenarios_sync;
mod scenarios_two_devices;

/// The open vault of an app, as Tauri gives it to a command.
fn vault_of(
    app: &impl tauri::Manager<tauri::test::MockRuntime>,
) -> crate::auth::session::VaultHandle {
    let state = app.state::<crate::ui::AppState>();
    state.session_manager.vault().expect("a vault must be open")
}
