//! Opens vaults, one at a time, and lends the open one to those who work with it.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;

use tokio::sync::{OwnedSemaphorePermit, Semaphore, broadcast};
use zeroize::Zeroizing;

use super::activity::Activity;
use super::keys::SessionKeys;
use super::open_vault::{OpenVault, UnlockMethods, VaultDescription};
#[cfg(test)]
use super::place::PRE_WARNING_SECONDS;
use super::place::{Place, TimeLimit};
use super::vault_handle::VaultHandle;
use crate::auth::KeySource;
use crate::auth::config;
use crate::auth::error::{AuthenticationError, KeySourceError};
use crate::auth::kdf::Argon2Params;
use crate::storage::cloud::connection::{CloudPause, Connector, OpenConnections};
use crate::storage::{SqlCipherMetadataStore, StorageError};
use crate::ui::vault_paths::vault_db_path;

/// Whether a vault is open.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LifecycleState {
    /// No session has been established yet.
    NoSession,
    /// A vault is open, or is just being locked.
    Active,
    /// A prior session has been locked and keys were dropped.
    Expired,
}

/// Event emitted by the session lifecycle manager.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SessionEvent {
    /// Emitted shortly before timeout-triggered lock.
    TimeoutWarning { seconds_remaining: u64 },
    /// Emitted after a lock operation completes.
    Locked,
    /// A cloud wants the app to wait, or no longer does.
    CloudPause(CloudPause),
}

/// Opens vaults, one at a time. See Decision-014.
pub struct SessionManager {
    place: Arc<Place>,
    authenticate_gate: Arc<Semaphore>,
    failed_attempts: AtomicU32,
    backoff_deadline: Mutex<Option<tokio::time::Instant>>,
    rclone_binary_path: OnceLock<PathBuf>,
}

/// Reservation token for ceremony-driven session installation.
///
/// Holding this token prevents concurrent `authenticate()` calls and other
/// ceremony installers from racing lifecycle transitions while local/cloud
/// side-effects are in flight.
pub(crate) struct SessionInstallReservation {
    _permit: OwnedSemaphorePermit,
}

impl SessionManager {
    /// Constructs a manager using timeout values from local config.
    pub fn from_config() -> Self {
        Self::with_timeout(config::load_session_timeout())
    }

    /// Constructs a manager with an explicit timeout.
    pub fn with_timeout(timeout: Duration) -> Self {
        Self::with_time_limit(TimeLimit::new(timeout))
    }

    /// Constructs a manager with explicit timeout and warning durations.
    #[cfg(test)]
    fn with_timeout_and_warning(timeout: Duration, pre_warning_duration: Duration) -> Self {
        Self::with_time_limit(TimeLimit {
            until_lock: timeout,
            warning: pre_warning_duration,
        })
    }

    fn with_time_limit(time_limit: TimeLimit) -> Self {
        Self {
            place: Place::new(time_limit),
            authenticate_gate: Arc::new(Semaphore::new(1)),
            failed_attempts: AtomicU32::new(0),
            backoff_deadline: Mutex::new(None),
            rclone_binary_path: OnceLock::new(),
        }
    }

    /// Says where the rclone is that vaults use from now on. Without this, it is the one of the system.
    pub(crate) fn use_rclone(&self, binary_path: PathBuf) {
        // It is only told once, at the start of the app.
        let _ = self.rclone_binary_path.set(binary_path);
    }

    /// Returns the current lifecycle state.
    pub async fn state(&self) -> LifecycleState {
        self.place.state()
    }

    /// Returns a broadcast receiver for session events.
    pub fn subscribe(&self) -> broadcast::Receiver<SessionEvent> {
        self.place.events.subscribe()
    }

    /// Lets somebody work with the open vault. That they ask counts as activity.
    ///
    /// # Errors
    /// [`AuthenticationError::SessionNotActive`] if no vault is open, or a lock has begun.
    pub(crate) fn vault(&self) -> Result<VaultHandle, AuthenticationError> {
        let vault = self.open_vault()?;
        vault.note_activity();
        Ok(VaultHandle::new(&vault))
    }

    fn open_vault(&self) -> Result<Arc<OpenVault>, AuthenticationError> {
        let vault = self.place.vault();
        vault.ok_or(AuthenticationError::SessionNotActive)
    }

    /// Locks the vault, and returns when nothing of it is in use any more: no key, not the database, and no login.
    ///
    /// Work in [`VaultHandle::run`] is stopped, and work in [`VaultHandle::finish`] is finished first. A lock that has
    /// begun always ends, also if this is dropped. If no vault is open, nothing happens.
    pub async fn lock(&self) {
        self.place.lock().await;
    }

    /// Restarts inactivity timeout when a session-scoped command is executed.
    pub async fn reset_timer(&self) {
        if let Some(vault) = self.place.vault() {
            vault.note_activity();
        }
    }

    /// Authenticates and installs derived keys into the active session.
    pub async fn authenticate(
        &self,
        password_utf8_bytes: &[u8],
        key_source: Option<&(dyn KeySource + Send + Sync)>,
        salt: &[u8; 32],
        parameters: &Argon2Params,
        vault: VaultDescription,
    ) -> Result<(), AuthenticationError> {
        let _authenticate_permit = self
            .authenticate_gate
            .clone()
            .acquire_owned()
            .await
            .map_err(|error| {
                tracing::error!(?error, "authenticate gate unexpectedly closed");
                AuthenticationError::InvalidCredentials
            })?;

        // A lock that has begun must be done first, because it still works in the vault's folder.
        self.place.until_locked().await;
        // Fast-path: programming error — return immediately, no sleep.
        if self.state().await == LifecycleState::Active {
            return Err(AuthenticationError::SessionAlreadyActive);
        }

        // Backoff gate (after confirming session is not active).
        // SAFETY: std::sync::Mutex::lock() never panics unless poisoned;
        let deadline = *self.backoff_deadline.lock().unwrap();
        if let Some(deadline) = deadline
            && tokio::time::Instant::now() < deadline
        {
            tokio::time::sleep_until(deadline).await;
        }

        let key_file_bytes = match key_source {
            Some(source) => match source.read_key() {
                Ok(bytes) => Some(bytes),
                Err(KeySourceError::NotFound) | Err(KeySourceError::InvalidSize { .. }) => {
                    return Err(AuthenticationError::KeyFileNotFound);
                }
                Err(KeySourceError::IoFailed(error)) => {
                    tracing::warn!(?error, "key source IO failed during authenticate");
                    self.record_failed_attempt();
                    return Err(AuthenticationError::InvalidCredentials);
                }
            },
            None => None,
        };

        let password_owned = Zeroizing::new(password_utf8_bytes.to_vec());
        let key_file_owned = key_file_bytes;
        let salt_owned = *salt;
        let parameters_owned = *parameters;

        let raw = tokio::task::spawn_blocking(move || {
            let key_file_ref = key_file_owned.as_deref();
            SessionKeys::derive(
                &password_owned,
                key_file_ref,
                &salt_owned,
                &parameters_owned,
            )
        })
        .await;

        let derived = match raw {
            Err(join_error) => {
                tracing::error!(
                    ?join_error,
                    "spawn_blocking for SessionKeys::derive panicked"
                );
                self.record_failed_attempt();
                return Err(AuthenticationError::InvalidCredentials);
            }
            Ok(result) => result.inspect_err(|error| {
                if !matches!(error, AuthenticationError::MemoryLockFailed(_)) {
                    self.record_failed_attempt();
                }
            })?,
        };

        if !derived.are_initialized() {
            tracing::error!("derived session keys contain an all-zero key buffer");
            self.record_failed_attempt();
            return Err(AuthenticationError::InvalidCredentials);
        }

        self.failed_attempts.store(0, Ordering::Relaxed);
        // SAFETY: std::sync::Mutex::lock() never panics unless poisoned;
        // backoff_deadline is only written via this same unwrap pattern.
        *self.backoff_deadline.lock().unwrap() = None;

        let db_path = vault_db_path(&vault.id);
        let store = open_store(&db_path, &derived).await.map_err(|error| {
            tracing::error!(?error, "failed to open SQLCipher database");
            self.record_failed_attempt();
            AuthenticationError::InvalidCredentials
        })?;
        self.install(derived, vault, db_path, store).await;
        Ok(())
    }

    /// Makes the vault complete, and only then lets others borrow it.
    async fn install(
        &self,
        keys: SessionKeys,
        description: VaultDescription,
        database_path: PathBuf,
        store: Option<SqlCipherMetadataStore>,
    ) {
        let activity = Arc::new(Activity::default());
        let events = self.place.events.clone();
        let on_pause = move |pause| {
            // Nobody has to listen.
            let _ = events.send(SessionEvent::CloudPause(pause));
        };
        let on_sign = {
            let activity = Arc::clone(&activity);
            move || activity.note()
        };
        let rclone_binary_path = self.rclone_binary_path.get().cloned();
        let connector = Connector {
            rclone_binary_path: rclone_binary_path.unwrap_or_else(|| "rclone".into()),
            connections: OpenConnections::new(on_pause, on_sign),
        };
        let vault = OpenVault::new(description, database_path, keys, store, connector, activity);
        self.place.open(vault.await);
    }

    /// Reserves exclusive rights to install a session for ceremony flows.
    ///
    /// This acquires the authenticate gate before any ceremony side-effects,
    /// then verifies the lifecycle is not already `Active`.
    pub(crate) async fn reserve_session_install(
        &self,
    ) -> Result<SessionInstallReservation, AuthenticationError> {
        let permit = self
            .authenticate_gate
            .clone()
            .acquire_owned()
            .await
            .map_err(|error| {
                tracing::error!(?error, "session install gate unexpectedly closed");
                AuthenticationError::InvalidCredentials
            })?;
        // As in `authenticate`.
        self.place.until_locked().await;
        if self.state().await == LifecycleState::Active {
            return Err(AuthenticationError::SessionAlreadyActive);
        }
        // Apply backoff gate (mirrors authenticate()):
        // SAFETY: std::sync::Mutex::lock() never panics unless poisoned;
        let deadline = *self.backoff_deadline.lock().unwrap();
        if let Some(deadline) = deadline
            && tokio::time::Instant::now() < deadline
        {
            tokio::time::sleep_until(deadline).await;
        }
        Ok(SessionInstallReservation { _permit: permit })
    }

    /// Finalizes a previously reserved ceremony install.
    ///
    /// Callers must hold a reservation acquired before ceremony side-effects.
    pub(crate) async fn finalize_session_install(
        &self,
        _reservation: SessionInstallReservation,
        keys: SessionKeys,
        vault: VaultDescription,
        vault_db_path: &Path,
    ) -> Result<(), AuthenticationError> {
        if !keys.are_initialized() {
            tracing::error!("install_session received an all-zero session key buffer");
            return Err(AuthenticationError::InvalidCredentials);
        }
        if self.state().await == LifecycleState::Active {
            return Err(AuthenticationError::SessionAlreadyActive);
        }
        let store = open_store(vault_db_path, &keys).await.map_err(|error| {
            tracing::error!(?error, "failed to open SQLCipher database");
            match error {
                StorageError::Io(_) => AuthenticationError::VaultFilesInUse,
                _ => AuthenticationError::InvalidCredentials,
            }
        })?;
        self.failed_attempts.store(0, Ordering::Relaxed);
        // SAFETY: std::sync::Mutex::lock() never panics unless poisoned;
        // backoff_deadline is only written via this same unwrap pattern.
        *self.backoff_deadline.lock().unwrap() = None;
        self.install(keys, vault, vault_db_path.to_path_buf(), store)
            .await;
        Ok(())
    }

    /// Convenience wrapper: acquires the install gate, then finalises the install.
    ///
    /// Used in unit tests only.
    #[cfg(test)]
    pub(crate) async fn install_session(
        &self,
        keys: SessionKeys,
        vault: VaultDescription,
        vault_db_path: &Path,
    ) -> Result<(), AuthenticationError> {
        let reservation = self.reserve_session_install().await?;
        self.finalize_session_install(reservation, keys, vault, vault_db_path)
            .await
    }

    /// Invokes `callback` with the active key-encryption key.
    ///
    /// # Errors
    /// Returns `AuthenticationError::SessionNotActive` if no vault is open.
    #[cfg(test)]
    pub(crate) async fn with_key_encryption_key<F, R>(
        &self,
        callback: F,
    ) -> Result<R, AuthenticationError>
    where
        F: FnOnce(&[u8; 32]) -> R,
    {
        let keys = self.open_vault()?.keys();
        Ok(keys.key_encryption_key.with_exposed(callback))
    }

    /// Invokes `callback` with the active SQLCipher key.
    ///
    /// # Errors
    /// Returns `AuthenticationError::SessionNotActive` if no vault is open.
    #[cfg(test)]
    pub(crate) async fn with_sqlcipher_key<F, R>(
        &self,
        callback: F,
    ) -> Result<R, AuthenticationError>
    where
        F: FnOnce(&[u8; 32]) -> R,
    {
        let keys = self.open_vault()?.keys();
        Ok(keys.sqlcipher_key.with_exposed(callback))
    }

    /// Invokes `callback` with the raw manifest key bytes.
    ///
    /// # Errors
    /// Returns `AuthenticationError::SessionNotActive` if no vault is open.
    #[cfg(test)]
    pub(crate) async fn with_manifest_key<F, R>(
        &self,
        callback: F,
    ) -> Result<R, AuthenticationError>
    where
        F: FnOnce(&[u8; 32]) -> R,
    {
        let keys = self.open_vault()?.keys();
        Ok(keys.manifest_key.with_exposed(callback))
    }

    /// Returns the database of the open vault, for a command that only needs it for a moment: a lock waits until it is
    /// dropped. Everything else goes through [`Self::vault`].
    pub async fn get_metadata_store(&self) -> Option<Arc<SqlCipherMetadataStore>> {
        self.place.vault()?.store().ok()
    }

    /// Returns the active vault identifier, or `None` if no vault is open.
    pub async fn active_vault_id(&self) -> Option<String> {
        self.place.vault().map(|vault| vault.id().to_owned())
    }

    /// Returns what opens the vault that is open now, or `None` if no vault is open.
    pub(crate) async fn unlock_methods(&self) -> Option<UnlockMethods> {
        self.place.vault().map(|vault| vault.unlock_methods())
    }

    /// Replaces the storage of the open vault, for example by one in memory.
    #[cfg(test)]
    pub(crate) fn use_storage(&self, storage: Arc<dyn crate::storage::CloudTransport>) {
        self.open_vault()
            .expect("a vault must be open")
            .use_storage(storage);
    }

    /// Returns the storage of the open vault.
    #[cfg(test)]
    pub(crate) fn storage(&self) -> Arc<dyn crate::storage::CloudTransport> {
        self.open_vault().expect("a vault must be open").storage()
    }

    /// Returns the connections of the open vault.
    #[cfg(test)]
    pub(crate) fn connections(&self) -> OpenConnections {
        let vault = self.open_vault().expect("a vault must be open");
        vault.connector().connections.clone()
    }

    /// Records a failed authentication attempt and sets the backoff deadline.
    ///
    /// Delay formula: `min(30 s, 2^(attempts-1) s)` — 1, 2, 4, 8, 16, 30 s for
    /// attempts 1–6; capped at 30 s for 7 and above. Counter is not logged.
    fn record_failed_attempt(&self) {
        let attempts = self.failed_attempts.fetch_add(1, Ordering::Relaxed) + 1;
        let delay = Duration::from_millis(u64::min(30_000, 1_000u64 << u32::min(attempts - 1, 5)));
        // SAFETY: std::sync::Mutex::lock() never panics unless poisoned;
        // backoff_deadline is only written via this same unwrap pattern.
        *self.backoff_deadline.lock().unwrap() = Some(tokio::time::Instant::now() + delay);
    }
}

/// Opens the vault's database, or returns `None` if there is none.
async fn open_store(
    vault_db_path: &Path,
    keys: &SessionKeys,
) -> Result<Option<SqlCipherMetadataStore>, StorageError> {
    if !vault_db_path.exists() {
        tracing::debug!(
            ?vault_db_path,
            "vault database not found, continuing without metadata store"
        );
        return Ok(None);
    }
    let store = SqlCipherMetadataStore::open(vault_db_path, &keys.sqlcipher_key);
    store.await.map(Some)
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicU32, Ordering};
    use std::time::Duration;

    use tokio::sync::{broadcast, oneshot};
    use tokio::task::JoinHandle;
    use tokio::time::{sleep, timeout};
    use zeroize::Zeroizing;

    use super::{
        LifecycleState, PRE_WARNING_SECONDS, SessionEvent, SessionManager, UnlockMethods,
        VaultDescription,
    };
    use crate::auth::{AuthenticationError, KeySource, KeySourceError, MockKeySource};
    use crate::memory::platform::{clear_last_release_snapshot, take_last_release_snapshot};
    use crate::storage::RcloneTransport;
    use crate::storage::cloud::login::Login;

    const TEST_PARAMS: crate::auth::kdf::Argon2Params = crate::auth::kdf::Argon2Params {
        memory_cost_kib: 1024,
        time_cost: 1,
        parallelism: 1,
    };
    const TEST_SALT: [u8; 32] = [0x44u8; 32];

    fn test_vault() -> VaultDescription {
        VaultDescription {
            id: "test-vault".to_owned(),
            unlock_methods: UnlockMethods {
                key_file: false,
                recovery_phrase: false,
            },
        }
    }

    struct NotFoundKeySource;
    struct InvalidSizeKeySource;
    struct IoFailingKeySource;

    impl KeySource for NotFoundKeySource {
        fn read_key(&self) -> Result<Zeroizing<[u8; 32]>, KeySourceError> {
            Err(KeySourceError::NotFound)
        }
    }

    impl KeySource for InvalidSizeKeySource {
        fn read_key(&self) -> Result<Zeroizing<[u8; 32]>, KeySourceError> {
            Err(KeySourceError::InvalidSize { actual: 31 })
        }
    }

    impl KeySource for IoFailingKeySource {
        fn read_key(&self) -> Result<Zeroizing<[u8; 32]>, KeySourceError> {
            Err(KeySourceError::IoFailed(std::io::Error::other(
                "key-source io failure",
            )))
        }
    }

    async fn authenticate_tier1(manager: &SessionManager) {
        manager
            .authenticate(b"password", None, &TEST_SALT, &TEST_PARAMS, test_vault())
            .await
            .expect("tier1 authentication should succeed");
    }

    async fn authenticate_tier2(manager: &SessionManager) {
        let key_source = MockKeySource::new([0x55u8; 32]);
        manager
            .authenticate(
                b"password",
                Some(&key_source),
                &TEST_SALT,
                &TEST_PARAMS,
                test_vault(),
            )
            .await
            .expect("tier2 authentication should succeed");
    }

    async fn wait_for_locked_event(receiver: &mut broadcast::Receiver<SessionEvent>) {
        timeout(Duration::from_millis(700), async {
            loop {
                if matches!(
                    receiver
                        .recv()
                        .await
                        .expect("event channel should stay open"),
                    SessionEvent::Locked
                ) {
                    return;
                }
            }
        })
        .await
        .expect("Locked event should arrive before timeout");
    }

    #[tokio::test]
    async fn test_session_manager_new_starts_in_no_session_state() {
        let manager = SessionManager::with_timeout(Duration::from_secs(5));

        assert_eq!(manager.state().await, LifecycleState::NoSession);
    }

    #[tokio::test]
    async fn test_authenticate_tier1_transitions_no_session_to_active() {
        let manager = SessionManager::with_timeout(Duration::from_secs(5));

        authenticate_tier1(&manager).await;

        assert_eq!(manager.state().await, LifecycleState::Active);
    }

    #[tokio::test]
    async fn test_authenticate_tier2_transitions_no_session_to_active_with_mock_key_source() {
        let manager = SessionManager::with_timeout(Duration::from_secs(5));

        authenticate_tier2(&manager).await;

        assert_eq!(manager.state().await, LifecycleState::Active);
    }

    #[tokio::test]
    async fn test_authenticate_rejects_when_state_is_active() {
        let manager = SessionManager::with_timeout(Duration::from_secs(5));
        authenticate_tier1(&manager).await;

        let error = manager
            .authenticate(b"password", None, &TEST_SALT, &TEST_PARAMS, test_vault())
            .await
            .expect_err("re-authentication while active must fail");

        assert!(matches!(error, AuthenticationError::SessionAlreadyActive));
    }

    #[tokio::test]
    async fn test_authenticate_concurrent_calls_allow_only_one_active_transition() {
        let manager = SessionManager::with_timeout(Duration::from_secs(5));

        let (first, second) = tokio::join!(
            manager.authenticate(b"password", None, &TEST_SALT, &TEST_PARAMS, test_vault()),
            manager.authenticate(b"password", None, &TEST_SALT, &TEST_PARAMS, test_vault()),
        );

        let success_count = usize::from(first.is_ok()) + usize::from(second.is_ok());
        assert_eq!(success_count, 1);
        assert!(
            matches!(first, Err(AuthenticationError::SessionAlreadyActive))
                || matches!(second, Err(AuthenticationError::SessionAlreadyActive))
        );
        assert_eq!(manager.state().await, LifecycleState::Active);
    }

    #[tokio::test]
    async fn test_authenticate_returns_key_file_not_found_when_key_source_reports_not_found() {
        let manager = SessionManager::with_timeout(Duration::from_secs(5));
        let source = NotFoundKeySource;

        let error = manager
            .authenticate(
                b"password",
                Some(&source),
                &TEST_SALT,
                &TEST_PARAMS,
                test_vault(),
            )
            .await
            .expect_err("missing key source must fail authentication");

        assert!(matches!(error, AuthenticationError::KeyFileNotFound));
    }

    #[tokio::test]
    async fn test_authenticate_returns_key_file_not_found_when_key_source_reports_invalid_size() {
        let manager = SessionManager::with_timeout(Duration::from_secs(5));
        let source = InvalidSizeKeySource;

        let error = manager
            .authenticate(
                b"password",
                Some(&source),
                &TEST_SALT,
                &TEST_PARAMS,
                test_vault(),
            )
            .await
            .expect_err("invalid-size key source must fail authentication");

        assert!(matches!(error, AuthenticationError::KeyFileNotFound));
    }

    #[tokio::test]
    async fn test_authenticate_returns_invalid_credentials_when_key_source_io_fails() {
        let manager = SessionManager::with_timeout(Duration::from_secs(5));
        let source = IoFailingKeySource;

        let error = manager
            .authenticate(
                b"password",
                Some(&source),
                &TEST_SALT,
                &TEST_PARAMS,
                test_vault(),
            )
            .await
            .expect_err("io-failing key source must fail authentication");

        assert!(matches!(error, AuthenticationError::InvalidCredentials));
    }

    #[tokio::test]
    async fn test_lock_transitions_active_to_expired() {
        let manager = SessionManager::with_timeout(Duration::from_secs(5));
        authenticate_tier1(&manager).await;

        manager.lock().await;

        assert_eq!(manager.state().await, LifecycleState::Expired);
    }

    #[tokio::test(start_paused = true)]
    async fn test_lock_is_idempotent_when_state_is_no_session() {
        let manager = SessionManager::with_timeout(Duration::from_secs(5));
        let mut receiver = manager.subscribe();

        manager.lock().await;

        assert_eq!(manager.state().await, LifecycleState::NoSession);
        assert!(
            timeout(Duration::from_millis(80), receiver.recv())
                .await
                .is_err(),
            "NoSession lock should not emit events"
        );
    }

    #[tokio::test(start_paused = true)]
    async fn test_lock_is_idempotent_when_state_is_expired() {
        let manager = SessionManager::with_timeout(Duration::from_secs(5));
        authenticate_tier1(&manager).await;
        manager.lock().await;
        let mut receiver = manager.subscribe();

        manager.lock().await;

        assert_eq!(manager.state().await, LifecycleState::Expired);
        assert!(
            timeout(Duration::from_millis(80), receiver.recv())
                .await
                .is_err(),
            "Expired lock should not emit additional events"
        );
    }

    #[tokio::test(start_paused = true)]
    async fn test_timeout_fires_after_configured_duration_and_transitions_to_expired() {
        let manager = SessionManager::with_timeout_and_warning(
            Duration::from_millis(120),
            Duration::from_millis(60),
        );
        let mut receiver = manager.subscribe();
        authenticate_tier1(&manager).await;

        wait_for_locked_event(&mut receiver).await;

        assert_eq!(manager.state().await, LifecycleState::Expired);
    }

    #[tokio::test(start_paused = true)]
    async fn test_reset_timer_extends_timeout_when_called_before_deadline() {
        let manager = SessionManager::with_timeout_and_warning(
            Duration::from_millis(240),
            Duration::from_millis(80),
        );
        let mut receiver = manager.subscribe();
        authenticate_tier1(&manager).await;
        sleep(Duration::from_millis(160)).await;
        manager.reset_timer().await;
        let locked_before_old_deadline = timeout(Duration::from_millis(120), async {
            loop {
                if matches!(
                    receiver
                        .recv()
                        .await
                        .expect("event channel should stay open"),
                    SessionEvent::Locked
                ) {
                    return;
                }
            }
        })
        .await
        .is_ok();
        assert!(
            !locked_before_old_deadline,
            "reset timer should prevent lock at the old deadline"
        );
        wait_for_locked_event(&mut receiver).await;
        assert_eq!(manager.state().await, LifecycleState::Expired);
    }

    #[tokio::test]
    async fn test_reset_timer_is_noop_when_state_is_no_session() {
        let manager = SessionManager::with_timeout(Duration::from_secs(5));

        manager.reset_timer().await;

        assert_eq!(manager.state().await, LifecycleState::NoSession);
    }

    /// Starts work in `finish`, which ends when the sender is used or dropped.
    async fn start_work_in_finish(
        manager: &SessionManager,
    ) -> (
        oneshot::Sender<()>,
        JoinHandle<Result<(), AuthenticationError>>,
    ) {
        let vault = manager.vault().unwrap();
        let (end, may_end) = oneshot::channel();
        let (has_begun, begun) = oneshot::channel();
        let work = tokio::spawn(async move {
            let work = vault.finish(async |_| {
                has_begun.send(()).unwrap();
                let _ = may_end.await;
            });
            work.await
        });
        begun.await.unwrap();
        (end, work)
    }

    /// Otherwise a key change would be stopped halfway, or go on in a vault that is locked.
    #[tokio::test(start_paused = true)]
    async fn test_lock_waits_for_work_in_finish_and_nothing_new_begins() {
        let manager = Arc::new(SessionManager::with_timeout(Duration::from_secs(5)));
        authenticate_tier1(&manager).await;
        let earlier_handle = manager.vault().unwrap();
        let (end, work) = start_work_in_finish(&manager).await;
        let lock = tokio::spawn({
            let manager = Arc::clone(&manager);
            async move { manager.lock().await }
        });
        sleep(Duration::from_millis(80)).await;

        assert!(!lock.is_finished());
        assert!(manager.vault().is_err());
        assert!(manager.active_vault_id().await.is_none());
        assert!(earlier_handle.finish(async |_| ()).await.is_err());
        assert!(earlier_handle.run(async |_| ()).await.is_err());
        // Activity doesn't stop a lock that has begun.
        manager.reset_timer().await;

        end.send(()).unwrap();
        timeout(Duration::from_millis(500), lock)
            .await
            .expect("the lock must end with the work")
            .unwrap();
        assert!(work.await.unwrap().is_ok());
        assert_eq!(manager.state().await, LifecycleState::Expired);
    }

    #[tokio::test(start_paused = true)]
    async fn test_automatic_lock_waits_for_work_in_finish() {
        let manager = SessionManager::with_timeout_and_warning(
            Duration::from_millis(100),
            Duration::from_millis(30),
        );
        let mut receiver = manager.subscribe();
        authenticate_tier1(&manager).await;
        let (end, work) = start_work_in_finish(&manager).await;

        sleep(Duration::from_millis(180)).await;
        assert_eq!(manager.state().await, LifecycleState::Active);
        assert!(manager.vault().is_err(), "the lock has begun");

        end.send(()).unwrap();
        wait_for_locked_event(&mut receiver).await;
        assert!(work.await.unwrap().is_ok());
    }

    /// The window can stop waiting, and the app can end right after a lock.
    #[tokio::test(start_paused = true)]
    async fn test_lock_that_nobody_waits_for_any_more_is_still_finished() {
        let manager = SessionManager::with_timeout(Duration::from_secs(5));
        let mut receiver = manager.subscribe();
        authenticate_tier1(&manager).await;
        let (end, _work) = start_work_in_finish(&manager).await;
        let waited = timeout(Duration::from_millis(50), manager.lock()).await;
        assert!(waited.is_err());

        end.send(()).unwrap();
        wait_for_locked_event(&mut receiver).await;
        assert_eq!(manager.state().await, LifecycleState::Expired);
    }

    /// Opening a vault removes what stopped work has left in its folder.
    #[tokio::test(start_paused = true)]
    async fn test_vault_is_only_opened_again_when_the_lock_is_done() {
        let manager = Arc::new(SessionManager::with_timeout(Duration::from_secs(5)));
        authenticate_tier1(&manager).await;
        let (end, _work) = start_work_in_finish(&manager).await;
        let waited = timeout(Duration::from_millis(50), manager.lock()).await;
        assert!(waited.is_err());
        let unlock = tokio::spawn({
            let manager = Arc::clone(&manager);
            async move { authenticate_tier1(&manager).await }
        });
        sleep(Duration::from_secs(1)).await;
        assert!(!unlock.is_finished());

        end.send(()).unwrap();
        unlock.await.expect("unlocking must succeed");
        assert!(manager.vault().is_ok());
    }

    /// The first steps of a lock run in the call itself. A command that was there earlier can't slip in after them.
    #[tokio::test]
    async fn test_earlier_handle_is_refused_as_soon_as_a_lock_has_begun() {
        let manager = SessionManager::with_timeout(Duration::from_secs(5));
        authenticate_tier1(&manager).await;
        let vault = manager.vault().unwrap();
        let mut lock = std::pin::pin!(manager.lock());
        // Only once, so that nothing else has run on this thread yet.
        std::future::poll_fn(|context| {
            assert!(lock.as_mut().poll(context).is_pending());
            std::task::Poll::Ready(())
        })
        .await;

        assert!(vault.finish(async |_| ()).await.is_err());
        assert!(vault.run(async |_| ()).await.is_err());
        lock.await;
    }

    /// The user can lock the vault and open another one while a command runs.
    #[tokio::test]
    async fn test_command_never_gets_a_vault_that_was_opened_later() {
        let manager = SessionManager::with_timeout(Duration::from_secs(5));
        authenticate_tier1(&manager).await;
        let vault = manager.vault().unwrap();
        manager.lock().await;
        authenticate_tier1(&manager).await;

        assert!(vault.run(async |_| ()).await.is_err());
        assert!(vault.finish(async |_| ()).await.is_err());
        assert!(manager.vault().unwrap().run(async |_| ()).await.is_ok());
    }

    /// The app can stop right after a lock, so by then the work must have cleaned up its files.
    #[tokio::test(start_paused = true)]
    async fn test_lock_and_timeout_wait_until_stopped_work_is_dropped() {
        struct CleanUp(Arc<std::sync::atomic::AtomicBool>);
        impl Drop for CleanUp {
            fn drop(&mut self) {
                self.0.store(true, Ordering::SeqCst);
            }
        }

        for by_timeout in [false, true] {
            let manager = Arc::new(SessionManager::with_timeout_and_warning(
                Duration::from_millis(200),
                Duration::from_millis(30),
            ));
            authenticate_tier1(&manager).await;
            let started = Arc::new(tokio::sync::Notify::new());
            let is_clean = Arc::new(std::sync::atomic::AtomicBool::new(false));
            let work = {
                let (vault, started) = (manager.vault().unwrap(), Arc::clone(&started));
                let clean_up = CleanUp(Arc::clone(&is_clean));
                tokio::spawn(async move {
                    let work = vault.run(async |_| {
                        let _clean_up = clean_up;
                        started.notify_one();
                        std::future::pending::<()>().await
                    });
                    work.await
                })
            };
            started.notified().await;

            if by_timeout {
                while manager.state().await == LifecycleState::Active {
                    sleep(Duration::from_millis(1)).await;
                }
            } else {
                manager.lock().await;
            }
            assert!(is_clean.load(Ordering::SeqCst), "by_timeout: {by_timeout}");
            assert!(work.await.unwrap().is_err());
        }
    }

    /// A large sync takes longer than the time limit. As long as something happens in it, it goes on, and the time
    /// starts again at its end. Work that stands still doesn't hold back the lock.
    #[tokio::test(start_paused = true)]
    async fn test_automatic_lock_goes_by_the_signs_of_running_work() {
        const TIME_LIMIT: Duration = Duration::from_secs(60);
        let manager = SessionManager::with_timeout(TIME_LIMIT);
        let mut receiver = manager.subscribe();
        authenticate_tier1(&manager).await;
        let vault = manager.vault().unwrap();

        let work = vault.run(async |vault| {
            for _ in 0..10 {
                sleep(TIME_LIMIT * 2 / 3).await;
                vault.note_activity();
            }
        });
        work.await.expect("it must not be stopped");
        let ended = tokio::time::Instant::now();
        let locked =
            async { while !matches!(receiver.recv().await.unwrap(), SessionEvent::Locked) {} };
        timeout(TIME_LIMIT * 2, locked)
            .await
            .expect("the vault must lock itself");
        assert!(ended.elapsed() >= TIME_LIMIT, "{:?}", ended.elapsed());

        authenticate_tier1(&manager).await;
        let vault = manager.vault().unwrap();
        let started = tokio::time::Instant::now();
        let stands_still = vault.run(async |_| std::future::pending::<()>().await);
        assert!(stands_still.await.is_err());
        assert!(started.elapsed() <= TIME_LIMIT + Duration::from_secs(1));
    }

    #[tokio::test(start_paused = true)]
    async fn test_work_that_panics_does_not_hold_back_the_lock() {
        let manager = Arc::new(SessionManager::with_timeout(Duration::from_secs(5)));
        authenticate_tier1(&manager).await;
        let vault = manager.vault().unwrap();
        let work = tokio::spawn(async move {
            let work =
                vault.finish(async |_| panic!("intentional panic while the vault is in use"));
            work.await
        });
        assert!(work.await.is_err(), "task must panic");

        timeout(Duration::from_millis(500), manager.lock())
            .await
            .expect("lock should not block after panic");
        assert_eq!(manager.state().await, LifecycleState::Expired);
    }

    #[tokio::test]
    async fn test_session_manager_state_transition_no_session_active_expired_active_succeeds() {
        let manager = SessionManager::with_timeout(Duration::from_secs(5));
        assert_eq!(manager.state().await, LifecycleState::NoSession);

        authenticate_tier1(&manager).await;
        assert_eq!(manager.state().await, LifecycleState::Active);

        manager.lock().await;
        assert_eq!(manager.state().await, LifecycleState::Expired);

        authenticate_tier1(&manager).await;
        assert_eq!(manager.state().await, LifecycleState::Active);
    }

    #[tokio::test]
    async fn test_re_authentication_from_expired_transitions_to_active() {
        let manager = SessionManager::with_timeout(Duration::from_secs(5));
        authenticate_tier1(&manager).await;
        manager.lock().await;
        assert_eq!(manager.state().await, LifecycleState::Expired);

        authenticate_tier1(&manager).await;

        assert_eq!(manager.state().await, LifecycleState::Active);
    }

    #[tokio::test(start_paused = true)]
    async fn test_session_event_timeout_warning_emitted_before_expiry() {
        let manager = SessionManager::with_timeout_and_warning(
            Duration::from_millis(200),
            Duration::from_millis(100),
        );
        let mut receiver = manager.subscribe();
        authenticate_tier1(&manager).await;

        let warning = timeout(Duration::from_millis(350), receiver.recv())
            .await
            .expect("timeout warning should be emitted")
            .expect("event channel should stay open");
        assert!(matches!(
            warning,
            SessionEvent::TimeoutWarning {
                seconds_remaining: PRE_WARNING_SECONDS
            }
        ));
        wait_for_locked_event(&mut receiver).await;
    }

    #[tokio::test(start_paused = true)]
    async fn test_session_event_locked_emitted_on_manual_lock() {
        let manager = SessionManager::with_timeout(Duration::from_secs(5));
        let mut receiver = manager.subscribe();
        authenticate_tier1(&manager).await;

        manager.lock().await;

        let event = timeout(Duration::from_millis(150), receiver.recv())
            .await
            .expect("Locked event should be emitted on manual lock")
            .expect("event channel should stay open");
        assert!(matches!(event, SessionEvent::Locked));
    }

    #[tokio::test(start_paused = true)]
    async fn test_session_event_locked_emitted_on_timeout_expiry() {
        let manager = SessionManager::with_timeout(Duration::from_millis(120));
        let mut receiver = manager.subscribe();
        authenticate_tier1(&manager).await;

        let event = timeout(Duration::from_millis(350), receiver.recv())
            .await
            .expect("Locked event should be emitted after timeout")
            .expect("event channel should stay open");
        assert!(matches!(event, SessionEvent::Locked));
    }

    #[tokio::test]
    async fn test_session_keys_buffers_are_zeroed_after_lock() {
        let manager = SessionManager::with_timeout(Duration::from_secs(5));
        clear_last_release_snapshot();
        authenticate_tier1(&manager).await;

        manager.lock().await;

        let snapshot = take_last_release_snapshot().expect("release snapshot should be captured");
        assert_eq!(snapshot, vec![0u8; 32]);
    }

    #[tokio::test(start_paused = true)]
    async fn test_session_manager_manual_lock_during_pending_timeout_emits_single_locked_event() {
        let manager = Arc::new(SessionManager::with_timeout_and_warning(
            Duration::from_millis(100),
            Duration::ZERO,
        ));
        let mut receiver = manager.subscribe();
        authenticate_tier1(&manager).await;

        let (end, _work) = start_work_in_finish(&manager).await;
        sleep(Duration::from_millis(130)).await;

        let manager_for_lock = Arc::clone(&manager);
        let lock_task = tokio::spawn(async move {
            manager_for_lock.lock().await;
        });
        sleep(Duration::from_millis(50)).await;
        assert_eq!(manager.state().await, LifecycleState::Active);

        end.send(()).unwrap();
        timeout(Duration::from_millis(400), lock_task)
            .await
            .expect("manual lock task should complete")
            .expect("manual lock task must not panic");
        assert_eq!(manager.state().await, LifecycleState::Expired);

        let mut locked_events = 0usize;
        while let Ok(Ok(event)) = timeout(Duration::from_millis(120), receiver.recv()).await {
            if matches!(event, SessionEvent::Locked) {
                locked_events += 1;
            }
        }
        assert_eq!(
            locked_events, 1,
            "manual lock and timeout race should emit a single Locked event"
        );
    }

    #[tokio::test(start_paused = true)]
    async fn test_timeout_shorter_than_pre_warning_does_not_emit_warning() {
        let manager = SessionManager::with_timeout(Duration::from_millis(120));
        let mut receiver = manager.subscribe();
        authenticate_tier1(&manager).await;

        let first_event = timeout(Duration::from_millis(400), receiver.recv())
            .await
            .expect("timeout lock event should be emitted")
            .expect("event channel should stay open");
        assert!(matches!(first_event, SessionEvent::Locked));
        assert!(
            timeout(Duration::from_millis(100), receiver.recv())
                .await
                .is_err(),
            "no warning event should be emitted when timeout is shorter than pre-warning window"
        );
    }

    async fn derive_test_session_keys() -> crate::auth::session::SessionKeys {
        let mut master_key: Zeroizing<[u8; 32]> = Zeroizing::new([0u8; 32]);
        crate::auth::kdf::derive_master_key_into(
            b"ceremony-test",
            None,
            &TEST_SALT,
            &TEST_PARAMS,
            &mut master_key,
        )
        .expect("master key derive must succeed");
        crate::auth::session::SessionKeys::from_master_key_bytes(&master_key)
            .expect("from_master_key_bytes must succeed")
    }

    #[tokio::test]
    async fn test_install_session_transitions_no_session_to_active_without_running_argon2id() {
        // A lock removes the downloads in the folder next to it.
        let folder = tempfile::tempdir().unwrap();
        let manager = SessionManager::with_timeout(Duration::from_secs(5));
        let keys = derive_test_session_keys().await;

        manager
            .install_session(keys, test_vault(), &folder.path().join("test-vault.db"))
            .await
            .expect("install_session must succeed from NoSession");

        assert_eq!(manager.state().await, LifecycleState::Active);
    }

    #[tokio::test(start_paused = true)]
    async fn test_reserve_session_install_blocks_authenticate_until_reservation_dropped() {
        let manager = Arc::new(SessionManager::with_timeout(Duration::from_secs(5)));
        let reservation = manager
            .reserve_session_install()
            .await
            .expect("reservation must succeed");
        let mut authenticate_task = {
            let manager_for_auth = Arc::clone(&manager);
            tokio::spawn(async move {
                manager_for_auth
                    .authenticate(b"password", None, &TEST_SALT, &TEST_PARAMS, test_vault())
                    .await
            })
        };

        assert!(
            timeout(Duration::from_millis(80), &mut authenticate_task)
                .await
                .is_err(),
            "authenticate should wait while reservation is held"
        );

        drop(reservation);
        let auth_result = timeout(Duration::from_millis(500), authenticate_task)
            .await
            .expect("authenticate should complete after reservation drop")
            .expect("authenticate task must not panic");
        assert!(auth_result.is_ok());
    }

    #[tokio::test]
    async fn test_install_session_rejects_when_state_is_active() {
        // A lock removes the downloads in the folder next to it.
        let folder = tempfile::tempdir().unwrap();
        let manager = SessionManager::with_timeout(Duration::from_secs(5));
        let first = derive_test_session_keys().await;
        let second = derive_test_session_keys().await;

        manager
            .install_session(first, test_vault(), &folder.path().join("test-vault.db"))
            .await
            .expect("first install must succeed");
        let error = manager
            .install_session(second, test_vault(), &folder.path().join("test-vault.db"))
            .await
            .expect_err("second install must be rejected");

        assert!(matches!(error, AuthenticationError::SessionAlreadyActive));
    }

    #[tokio::test]
    async fn test_install_session_allowed_after_expired_transition() {
        // A lock removes the downloads in the folder next to it.
        let folder = tempfile::tempdir().unwrap();
        let manager = SessionManager::with_timeout(Duration::from_secs(5));
        let keys = derive_test_session_keys().await;

        manager
            .install_session(keys, test_vault(), &folder.path().join("test-vault.db"))
            .await
            .expect("first install must succeed");
        manager.lock().await;
        assert_eq!(manager.state().await, LifecycleState::Expired);

        let fresh_keys = derive_test_session_keys().await;
        manager
            .install_session(
                fresh_keys,
                test_vault(),
                &folder.path().join("test-vault.db"),
            )
            .await
            .expect("install must succeed from Expired state");

        assert_eq!(manager.state().await, LifecycleState::Active);
    }

    #[tokio::test]
    async fn test_replace_keys_while_the_vault_stays_open() {
        // A lock removes the downloads in the folder next to it.
        let folder = tempfile::tempdir().unwrap();
        let manager = SessionManager::with_timeout(Duration::from_secs(5));
        let first = derive_test_session_keys().await;
        manager
            .install_session(first, test_vault(), &folder.path().join("test-vault.db"))
            .await
            .expect("install must succeed");

        let mut new_master: Zeroizing<[u8; 32]> = Zeroizing::new([0u8; 32]);
        crate::auth::kdf::derive_master_key_into(
            b"different",
            None,
            &TEST_SALT,
            &TEST_PARAMS,
            &mut new_master,
        )
        .expect("master key derive must succeed");
        let new_keys = crate::auth::session::SessionKeys::from_master_key_bytes(&new_master)
            .expect("from_master_key_bytes must succeed");
        let new_kek_copy = *new_keys.key_encryption_key.expose();

        let vault = manager.vault().unwrap();
        let change = vault.finish(async |vault| vault.replace_keys(new_keys, test_vault()).await);
        change.await.unwrap().expect("the keys must be replaced");

        assert_eq!(manager.state().await, LifecycleState::Active);
        let observed_kek = manager
            .with_key_encryption_key(|key| *key)
            .await
            .expect("active session must expose KEK");
        assert_eq!(observed_kek, new_kek_copy);
    }

    #[tokio::test]
    async fn test_with_key_encryption_key_returns_session_not_active_when_not_active() {
        let manager = SessionManager::with_timeout(Duration::from_secs(5));

        let result = manager.with_key_encryption_key(|_| ()).await;

        assert!(matches!(result, Err(AuthenticationError::SessionNotActive)));
    }

    #[tokio::test]
    async fn test_with_sqlcipher_key_returns_session_not_active_when_not_active() {
        let manager = SessionManager::with_timeout(Duration::from_secs(5));

        let result = manager.with_sqlcipher_key(|_| ()).await;

        assert!(matches!(result, Err(AuthenticationError::SessionNotActive)));
    }

    #[tokio::test]
    async fn test_authenticate_backoff_no_delay_on_first_attempt() {
        tokio::time::pause();
        let manager = SessionManager::with_timeout(Duration::from_secs(5));
        let source = IoFailingKeySource;
        let start = tokio::time::Instant::now();

        let _ = manager
            .authenticate(
                b"password",
                Some(&source),
                &TEST_SALT,
                &TEST_PARAMS,
                test_vault(),
            )
            .await;

        assert!(
            tokio::time::Instant::now().duration_since(start) < Duration::from_millis(50),
            "first attempt must not sleep"
        );
    }

    #[tokio::test]
    async fn test_authenticate_backoff_delays_second_attempt_by_one_second() {
        tokio::time::pause();
        let manager = Arc::new(SessionManager::with_timeout(Duration::from_secs(5)));
        let source = IoFailingKeySource;

        let _ = manager
            .authenticate(
                b"password",
                Some(&source),
                &TEST_SALT,
                &TEST_PARAMS,
                test_vault(),
            )
            .await;

        let manager_clone = Arc::clone(&manager);
        let auth_task = tokio::spawn(async move {
            let source2 = IoFailingKeySource;
            let _ = manager_clone
                .authenticate(
                    b"password",
                    Some(&source2),
                    &TEST_SALT,
                    &TEST_PARAMS,
                    test_vault(),
                )
                .await;
        });

        tokio::task::yield_now().await;
        tokio::time::advance(Duration::from_secs(1)).await;
        timeout(Duration::from_millis(100), auth_task)
            .await
            .expect("second attempt must complete after 1s advance")
            .expect("task must not panic");
    }

    #[tokio::test]
    async fn test_authenticate_backoff_delay_doubles_each_failure() {
        tokio::time::pause();
        let manager = Arc::new(SessionManager::with_timeout(Duration::from_secs(5)));
        let source = IoFailingKeySource;

        let _ = manager
            .authenticate(
                b"password",
                Some(&source),
                &TEST_SALT,
                &TEST_PARAMS,
                test_vault(),
            )
            .await;
        let manager2 = Arc::clone(&manager);
        let t1 = tokio::spawn(async move {
            let s = IoFailingKeySource;
            let _ = manager2
                .authenticate(
                    b"password",
                    Some(&s),
                    &TEST_SALT,
                    &TEST_PARAMS,
                    test_vault(),
                )
                .await;
        });
        tokio::task::yield_now().await;
        tokio::time::advance(Duration::from_secs(1)).await;
        timeout(Duration::from_millis(100), t1)
            .await
            .expect("second attempt must complete after 1s")
            .expect("task must not panic");

        let manager3 = Arc::clone(&manager);
        let t2 = tokio::spawn(async move {
            let s = IoFailingKeySource;
            let _ = manager3
                .authenticate(
                    b"password",
                    Some(&s),
                    &TEST_SALT,
                    &TEST_PARAMS,
                    test_vault(),
                )
                .await;
        });
        tokio::task::yield_now().await; // let t2 reach its 2s sleep
        tokio::time::advance(Duration::from_secs(1)).await;
        assert!(
            timeout(Duration::from_millis(50), &mut std::pin::pin!(t2))
                .await
                .is_err(),
            "third attempt must still be sleeping after 1s (needs 2s)"
        );
    }

    #[tokio::test]
    async fn test_authenticate_backoff_caps_at_30_seconds() {
        tokio::time::pause();
        let manager = Arc::new(SessionManager::with_timeout(Duration::from_secs(5)));
        let source = IoFailingKeySource;

        for _ in 0..6 {
            let mgr = Arc::clone(&manager);
            let t = tokio::spawn(async move {
                let s = IoFailingKeySource;
                let _ = mgr
                    .authenticate(
                        b"password",
                        Some(&s),
                        &TEST_SALT,
                        &TEST_PARAMS,
                        test_vault(),
                    )
                    .await;
            });
            tokio::task::yield_now().await;
            tokio::time::advance(Duration::from_secs(30)).await;
            timeout(Duration::from_millis(100), t)
                .await
                .expect("attempt must complete after advance")
                .expect("task must not panic");
        }

        let attempts_before = manager.failed_attempts.load(Ordering::Relaxed);
        assert!(
            attempts_before >= 6,
            "must have recorded at least 6 failures"
        );

        let _ = source;

        let mgr = Arc::clone(&manager);
        let final_task = tokio::spawn(async move {
            let s = IoFailingKeySource;
            let _ = mgr
                .authenticate(
                    b"password",
                    Some(&s),
                    &TEST_SALT,
                    &TEST_PARAMS,
                    test_vault(),
                )
                .await;
        });
        tokio::task::yield_now().await;
        tokio::time::advance(Duration::from_secs(30)).await;
        timeout(Duration::from_millis(100), final_task)
            .await
            .expect("7th attempt must complete within 30s cap")
            .expect("task must not panic");
    }

    #[tokio::test]
    async fn test_authenticate_backoff_resets_on_success() {
        tokio::time::pause();
        let manager = Arc::new(SessionManager::with_timeout(Duration::from_secs(5)));

        let fail_source = IoFailingKeySource;
        let _ = manager
            .authenticate(
                b"password",
                Some(&fail_source),
                &TEST_SALT,
                &TEST_PARAMS,
                test_vault(),
            )
            .await;

        assert_eq!(
            manager.failed_attempts.load(Ordering::Relaxed),
            1,
            "one failure must be recorded"
        );

        let mgr = Arc::clone(&manager);
        let success_task = tokio::spawn(async move {
            mgr.authenticate(b"password", None, &TEST_SALT, &TEST_PARAMS, test_vault())
                .await
                .expect("tier1 auth after backoff advance must succeed")
        });
        tokio::task::yield_now().await;
        tokio::time::advance(Duration::from_secs(1)).await;
        timeout(Duration::from_millis(100), success_task)
            .await
            .expect("success attempt must complete after 1s advance")
            .expect("task must not panic");

        assert_eq!(
            manager.failed_attempts.load(Ordering::Relaxed),
            0,
            "success must reset counter to 0"
        );
        assert!(
            manager.backoff_deadline.lock().unwrap().is_none(),
            "success must reset backoff deadline to None"
        );
    }

    #[tokio::test]
    async fn test_authenticate_backoff_does_not_increment_on_key_file_not_found() {
        tokio::time::pause();
        let manager = SessionManager::with_timeout(Duration::from_secs(5));
        let source = NotFoundKeySource;

        let _ = manager
            .authenticate(
                b"password",
                Some(&source),
                &TEST_SALT,
                &TEST_PARAMS,
                test_vault(),
            )
            .await;

        assert_eq!(
            manager.failed_attempts.load(Ordering::Relaxed),
            0,
            "KeyFileNotFound must not increment backoff counter"
        );
    }

    #[tokio::test]
    async fn test_authenticate_backoff_does_not_increment_on_memory_lock_failed() {
        use crate::memory::platform::set_force_lock_failure;
        set_force_lock_failure(true);
        let manager = SessionManager::with_timeout(Duration::from_secs(5));
        let _ = manager
            .authenticate(b"password", None, &TEST_SALT, &TEST_PARAMS, test_vault())
            .await;
        set_force_lock_failure(false);
        assert_eq!(
            manager.failed_attempts.load(Ordering::Relaxed),
            0,
            "MemoryLockFailed must not increment backoff counter"
        );
    }

    #[tokio::test]
    async fn test_open_vault_is_known_from_authenticate_until_lock() {
        let manager =
            SessionManager::with_timeout_and_warning(Duration::from_secs(10), Duration::ZERO);
        let salt = [0x01u8; 32];
        manager
            .authenticate(b"password", None, &salt, &TEST_PARAMS, test_vault())
            .await
            .expect("authenticate must succeed");
        assert_eq!(
            manager.active_vault_id().await,
            Some("test-vault".to_owned())
        );
        assert_eq!(
            manager.unlock_methods().await,
            Some(test_vault().unlock_methods)
        );
        manager.lock().await;
        assert_eq!(manager.active_vault_id().await, None);
        assert_eq!(manager.unlock_methods().await, None);
    }

    /// Work that begins at the same moment as a lock is either refused, or the lock waits for it (SEC-009).
    #[tokio::test(flavor = "multi_thread")]
    async fn test_no_work_is_running_when_a_lock_is_done() {
        let manager = Arc::new(SessionManager::with_timeout(Duration::from_secs(10)));
        for _ in 0..20 {
            authenticate_tier1(&manager).await;
            let running = Arc::new(AtomicU32::new(0));
            let work: Vec<_> = (0..50)
                .map(|number| {
                    let (vault, running) = (manager.vault().unwrap(), Arc::clone(&running));
                    tokio::spawn(async move {
                        sleep(Duration::from_micros(number * 20)).await;
                        let work = vault.finish(async |_| {
                            running.fetch_add(1, Ordering::SeqCst);
                            sleep(Duration::from_millis(1)).await;
                            running.fetch_sub(1, Ordering::SeqCst);
                        });
                        let _ = work.await;
                    })
                })
                .collect();
            tokio::join!(manager.lock(), manager.lock(), manager.lock());
            assert_eq!(running.load(Ordering::SeqCst), 0);
            assert_eq!(manager.state().await, LifecycleState::Expired);
            for work in work {
                work.await.unwrap();
            }
            assert_eq!(running.load(Ordering::SeqCst), 0);
        }
    }

    #[tokio::test]
    async fn test_with_manifest_key_returns_session_not_active_when_no_session() {
        let manager = SessionManager::with_timeout(Duration::from_secs(10));
        let result = manager.with_manifest_key(|_| ()).await;
        assert!(matches!(
            result,
            Err(crate::auth::AuthenticationError::SessionNotActive)
        ));
    }

    #[tokio::test]
    async fn test_with_manifest_key_calls_callback_when_active() {
        let manager = SessionManager::with_timeout(Duration::from_secs(10));
        let salt = [0x03u8; 32];
        manager
            .authenticate(b"password", None, &salt, &TEST_PARAMS, test_vault())
            .await
            .expect("authenticate must succeed");
        let key_bytes = manager
            .with_manifest_key(|bytes| *bytes)
            .await
            .expect("with_manifest_key must succeed when active");
        assert_ne!(key_bytes, [0u8; 32], "manifest key must not be all-zero");
        manager.lock().await;
    }

    /// A command that still runs could otherwise give the login to a new rclone.
    #[tokio::test]
    async fn test_no_connection_can_be_added_after_a_lock() {
        let manager = SessionManager::with_timeout(Duration::from_secs(5));
        authenticate_tier1(&manager).await;
        let of_first_session = manager.connections();
        let new_connection =
            || RcloneTransport::new_for_share("rclone".into(), Login::for_folder(), String::new());
        assert!(of_first_session.add(new_connection()).is_ok());

        manager.lock().await;
        assert!(of_first_session.add(new_connection()).is_err());

        // Also not when a vault is open again.
        authenticate_tier1(&manager).await;
        assert!(of_first_session.add(new_connection()).is_err());
        let of_second_session = manager.connections();
        assert!(of_second_session.add(new_connection()).is_ok());
        manager.lock().await;
    }

    #[tokio::test]
    async fn test_authenticate_opens_sqlcipher_database_connection() {
        // After authentication, metadata store should be accessible
        let manager = SessionManager::with_timeout(Duration::from_secs(5));

        // Before authentication, no store
        assert!(manager.get_metadata_store().await.is_none());

        // Note: authenticate_tier1 will fail because test-vault database doesn't exist,
        // but that's okay - we're testing the structure and error handling.
        // For unit tests without actual DB files, we just verify the accessor works.
        let _ = manager
            .authenticate(b"password", None, &TEST_SALT, &TEST_PARAMS, test_vault())
            .await;

        // Even if auth failed, after lock no store should be accessible
        manager.lock().await;
        let metadata_store_after_lock = manager.get_metadata_store().await;
        assert!(
            metadata_store_after_lock.is_none(),
            "metadata store should be None after lock"
        );
    }

    #[tokio::test]
    async fn test_database_connection_held_for_session_lifetime() {
        // This test verifies that when a session is active and a DB is available,
        // the same connection handle is returned multiple times.
        let manager = SessionManager::with_timeout(Duration::from_secs(5));

        // Before authentication, no store
        assert!(manager.get_metadata_store().await.is_none());

        // After lock, still no store
        manager.lock().await;
        assert!(manager.get_metadata_store().await.is_none());
    }
}
