//! Session-key container and lifecycle manager.
//!
//! This module separates key derivation/expansion (`SessionKeys`) from session
//! lifecycle orchestration (`SessionManager`) while keeping the existing public
//! API stable for auth and ceremony flows.

mod keys;
mod manager;
mod open_vault;
mod vault_files;

pub(crate) use keys::SessionKeys;
pub(crate) use manager::VaultOperation;
pub use manager::{LifecycleState, OperationGuard, SessionEvent, SessionManager};
pub use open_vault::{OpenVault, UnlockMethods};
pub(crate) use vault_files::VaultFilesError;
