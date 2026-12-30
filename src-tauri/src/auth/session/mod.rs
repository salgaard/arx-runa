//! The open vault: what belongs to it, who may use it, and how it is locked. See Decision-014.

mod activity;
mod keys;
mod manager;
mod open_vault;
mod place;
mod vault_files;
mod vault_handle;

pub(crate) use keys::SessionKeys;
pub use manager::{LifecycleState, SessionEvent, SessionManager};
pub(crate) use open_vault::OpenVault;
pub use open_vault::{UnlockMethods, VaultDescription};
pub(crate) use vault_files::VaultFilesError;
pub use vault_handle::VaultHandle;
