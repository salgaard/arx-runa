//! How work borrows the open vault.

use std::sync::{Arc, Weak};

use tokio::sync::{OwnedMutexGuard, watch};

use super::activity::Activity;
use super::open_vault::OpenVault;
use crate::auth::error::AuthenticationError;

/// Lets one command work with the vault that was open when it began, and never with another one.
///
/// The vault itself can only be reached inside [`Self::run`] and [`Self::finish`]. Whoever has only the handle doesn't
/// hold back a lock.
#[derive(Clone)]
pub struct VaultHandle {
    vault: Weak<OpenVault>,
    is_locking: watch::Receiver<bool>,
    syncing: Arc<tokio::sync::Mutex<()>>,
    activity: Arc<Activity>,
}

impl VaultHandle {
    pub(super) fn new(vault: &Arc<OpenVault>) -> Self {
        Self {
            vault: Arc::downgrade(vault),
            is_locking: vault.is_locking.subscribe(),
            syncing: Arc::clone(&vault.syncing),
            activity: Arc::clone(&vault.activity),
        }
    }

    /// Works with the vault until a lock stops it where it is, as a crash would. So this is for everything that can
    /// take long, and each step must leave the files so that the next try works.
    ///
    /// A query of the database runs on another thread, and is finished before the lock is done.
    ///
    /// # Errors
    /// [`AuthenticationError::SessionNotActive`] if the vault is locked, or was locked meanwhile.
    pub(crate) async fn run<T>(
        &self,
        work: impl AsyncFnOnce(&OpenVault) -> T,
    ) -> Result<T, AuthenticationError> {
        let vault = self.borrow_vault()?;
        let mut is_locking = self.is_locking.clone();
        let result = tokio::select! {
            biased;
            _ = is_locking.wait_for(|is_locking| *is_locking) => {
                Err(AuthenticationError::SessionNotActive)
            }
            result = work(&vault) => Ok(result),
        };
        self.activity.note();
        result
    }

    /// Works with the vault, and lets a lock wait for that. Only for a few steps on this computer that belong
    /// together: never for a cloud, the user's files or anything else that can take long or stand still.
    ///
    /// Only one runs at a time. So none can see the vault while another one gives it new keys or another database, and
    /// what it saves can't get lost there. Not inside [`Self::run`], which would stop it anyway, and not inside another
    /// one, which would wait forever.
    ///
    /// # Errors
    /// [`AuthenticationError::SessionNotActive`] if the vault is locked, or a lock has begun. Then nothing was done.
    pub(crate) async fn finish<T>(
        &self,
        work: impl AsyncFnOnce(&OpenVault) -> T,
    ) -> Result<T, AuthenticationError> {
        let vault = self.borrow_vault()?;
        let mut is_locking = self.is_locking.clone();
        let _my_turn = tokio::select! {
            biased;
            _ = is_locking.wait_for(|is_locking| *is_locking) => {
                return Err(AuthenticationError::SessionNotActive);
            }
            my_turn = vault.finishing.lock() => my_turn,
        };
        let result = work(&vault).await;
        self.activity.note();
        Ok(result)
    }

    /// Keeps syncs, and everything else that needs the same files or database, from running at the same time. Returns
    /// `None` if one of them is running.
    pub(crate) fn lock_out_sync(&self) -> Option<OwnedMutexGuard<()>> {
        Arc::clone(&self.syncing).try_lock_owned().ok()
    }

    fn borrow_vault(&self) -> Result<Arc<OpenVault>, AuthenticationError> {
        // Whoever gets the vault here just before a lock begins has a marker, and the lock waits for it.
        let vault = self.vault.upgrade().filter(|vault| !vault.is_locking());
        vault.ok_or(AuthenticationError::SessionNotActive)
    }
}
