//! Lets a command take the open vault as an argument.

use tauri::ipc::{CommandArg, CommandItem, InvokeError};
use tauri::{Manager as _, Runtime};

use crate::auth::session::VaultHandle;
use crate::ui::error::IpcError;
use crate::ui::state::AppState;

/// Without an open vault, the command doesn't even start, and the window gets [`IpcError::VaultLocked`]. The call
/// counts as activity.
impl<'de, R: Runtime> CommandArg<'de, R> for VaultHandle {
    fn from_command(command: CommandItem<'de, R>) -> Result<Self, InvokeError> {
        let webview = command.message.webview_ref();
        let vault = webview.state::<AppState>().session_manager.vault();
        vault.map_err(|error| InvokeError::from(IpcError::from(error)))
    }
}
