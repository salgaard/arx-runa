//! The connection to one storage: an rclone that starts when it is needed first, and stops at a lock.

use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{Arc, Mutex, OnceLock, PoisonError, Weak};
use std::time::Duration;

use tokio::sync::watch;

use super::CloudTransportError;
use super::destination_session::DestinationSession;
use super::login::Login;
use super::pause::Pause;
use super::rclone::RcloneTransport;
use super::running_rclone::{OnSign, RunningRclone};

/// The waits before the next try when a cloud can't be reached. After a sleep, the internet needs up to half a
/// minute to come back.
const WAITS_FOR_THE_INTERNET: [Duration; 2] = if cfg!(test) {
    [Duration::from_millis(500); 2]
} else {
    [Duration::from_secs(10), Duration::from_secs(20)]
};
/// The waits after any other failure. Some pass in a moment: a virus scanner has a file open, or another device has
/// just replaced the file on B2. The others only cost the user a second.
const SHORT_WAITS: [Duration; 2] = [Duration::from_millis(200), Duration::from_secs(1)];

/// Gets the ID of an rclone, and its new pause or `None` when that is over.
type OnPauseOfRclone = dyn Fn(u32, Option<Pause>) + Send + Sync;

/// One storage, and the only rclone that has its login.
pub(super) struct Connection {
    binary_path: PathBuf,
    /// `None` once the connection is closed. It never gets a login again.
    login: watch::Sender<Option<Arc<Login>>>,
    /// The vault's own folder in the storage, with the bucket in front if there is one.
    folder: String,
    /// `None` until the first command, and after rclone has ended by itself.
    rclone: tokio::sync::Mutex<Option<Arc<RunningRclone>>>,
    /// Whether the last command reached the storage. If it didn't, the next one doesn't wait for the internet: a backup without
    /// internet would otherwise wait for each of its files.
    is_answering: AtomicBool,
    /// Gets the pauses that the cloud asks for, if somebody wants to know them.
    on_pause: OnceLock<Arc<OnPauseOfRclone>>,
    /// Is told whenever something happens, for the automatic lock.
    on_sign: OnceLock<Arc<OnSign>>,
}

impl Connection {
    /// Prepares a connection. rclone only starts when it is needed.
    pub(super) fn new(binary_path: PathBuf, login: Login, folder: String) -> Self {
        Self {
            binary_path,
            login: watch::Sender::new(Some(Arc::new(login))),
            folder,
            rclone: tokio::sync::Mutex::default(),
            is_answering: AtomicBool::new(true),
            on_pause: OnceLock::new(),
            on_sign: OnceLock::new(),
        }
    }

    /// Don't keep it: a lock must leave no login in memory.
    ///
    /// # Errors
    /// [`CloudTransportError::ConnectionClosed`] if the connection is closed.
    pub(super) fn login(&self) -> Result<Arc<Login>, CloudTransportError> {
        let login = self.login.borrow().clone();
        login.ok_or(CloudTransportError::ConnectionClosed)
    }

    pub(super) fn folder(&self) -> &str {
        &self.folder
    }

    /// Runs `work` with rclone, which is started if it isn't running. If `work` fails, it is
    /// tried again twice. When this is dropped, rclone stops what it does.
    ///
    /// # Errors
    /// [`CloudTransportError::ConnectionClosed`] as soon as the connection is closed.
    /// [`CloudTransportError::RcloneGone`] if rclone has ended by itself. The next work starts a new one, with
    /// another port and password, because another program can wait on the old port.
    pub(super) async fn run<T, Work>(
        &self,
        work: impl Fn(Arc<RunningRclone>) -> Work,
    ) -> Result<T, CloudTransportError>
    where
        Work: Future<Output = Result<T, CloudTransportError>>,
    {
        self.until_closed(self.try_again_after_failures(work)).await
    }

    /// Stops `work` as soon as the connection is closed. For work with the API of a cloud, which doesn't use rclone.
    pub(super) async fn until_closed<T>(
        &self,
        work: impl Future<Output = Result<T, CloudTransportError>>,
    ) -> Result<T, CloudTransportError> {
        let mut login = self.login.subscribe();
        tokio::select! {
            biased;
            _ = login.wait_for(Option::is_none) => Err(CloudTransportError::ConnectionClosed),
            result = work => {
                if let (Ok(_), Some(on_sign)) = (&result, self.on_sign.get()) {
                    on_sign();
                }
                result
            }
        }
    }

    async fn try_again_after_failures<T, Work>(
        &self,
        work: impl Fn(Arc<RunningRclone>) -> Work,
    ) -> Result<T, CloudTransportError>
    where
        Work: Future<Output = Result<T, CloudTransportError>>,
    {
        let was_answering = self.is_answering.load(Ordering::Relaxed);
        // Each kind has its own waits: the first error after a sleep can look like any other failure.
        let mut waits_for_the_internet = WAITS_FOR_THE_INTERNET.into_iter();
        let mut short_waits = SHORT_WAITS.into_iter();
        let result = loop {
            let rclone = self.running().await?;
            let result = work(Arc::clone(&rclone)).await;
            let wait = match &result {
                Err(CloudTransportError::Unreachable { .. }) if was_answering => {
                    waits_for_the_internet.next()
                }
                Err(CloudTransportError::RcloneFailed { .. }) => short_waits.next(),
                Err(CloudTransportError::RcloneGone) => {
                    self.forget(&rclone).await;
                    return result;
                }
                _ => None,
            };
            match wait {
                Some(wait) => tokio::time::sleep(wait).await,
                None => break result,
            }
        };
        let is_unreachable = matches!(result, Err(CloudTransportError::Unreachable { .. }));
        self.is_answering.store(!is_unreachable, Ordering::Relaxed);
        result
    }

    async fn running(&self) -> Result<Arc<RunningRclone>, CloudTransportError> {
        let mut running = self.rclone.lock().await;
        if let Some(rclone) = running.as_ref().filter(|rclone| !rclone.is_gone()) {
            return Ok(Arc::clone(rclone));
        }
        let login = self.login()?;
        static LAST_ID: AtomicU32 = AtomicU32::new(0);
        let id = LAST_ID.fetch_add(1, Ordering::Relaxed);
        let on_pause = self.on_pause.get().cloned();
        let on_pause = move |pause| {
            if let Some(on_pause) = &on_pause {
                on_pause(id, pause);
            }
        };
        let on_sign = self.on_sign.get().cloned();
        let on_sign = on_sign.unwrap_or_else(|| Arc::new(|| {}));
        let start =
            RunningRclone::start(&self.binary_path, &login, &self.folder, on_pause, on_sign);
        let rclone = start.await?;
        Ok(Arc::clone(running.insert(Arc::new(rclone))))
    }

    /// Lets the next work start a new rclone.
    async fn forget(&self, rclone: &Arc<RunningRclone>) {
        let mut running = self.rclone.lock().await;
        // Another command can have started a new one already.
        if running
            .as_ref()
            .is_some_and(|other| Arc::ptr_eq(other, rclone))
        {
            *running = None;
        }
    }

    /// Stops all work and rclone, forgets the login, and returns when rclone has ended. It never starts again.
    pub(super) async fn close(&self) {
        // Also stops a start, which has the lock.
        self.login.send_replace(None);
        let rclone = self.rclone.lock().await.take();
        if let Some(rclone) = rclone {
            rclone.stop().await;
        }
    }
}

/// The connections of an open vault, wherever they are used: to its storage, its backups, and the clouds of
/// people who have shared a file. A lock closes all of them.
///
/// Whoever still has this after the lock can't make new ones, also when a vault is open again.
#[derive(Clone)]
pub(crate) struct OpenConnections {
    /// `None` after the lock.
    connections: Arc<Mutex<Option<Vec<Weak<RcloneTransport>>>>>,
    on_pause: Arc<OnPause>,
    on_sign: Arc<OnSign>,
}

/// Says that a cloud wants the app to wait, or no longer does.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CloudPause {
    /// Belongs to one rclone. Several storages can have the same name, and one can get a new rclone during a pause.
    pub id: u32,
    /// What the user calls the storage.
    pub storage: String,
    /// `None` when the pause is over.
    pub pause: Option<Pause>,
}

type OnPause = dyn Fn(CloudPause) + Send + Sync;

impl OpenConnections {
    /// `on_pause` is called whenever a pause of one of the connections begins, changes or ends, but never after
    /// [`Self::close`]. `on_sign` is called as long as something happens in one of them: something moves, or a cloud
    /// wants the app to wait. Both must be quick, and not use the connections.
    pub(crate) fn new(
        on_pause: impl Fn(CloudPause) + Send + Sync + 'static,
        on_sign: impl Fn() + Send + Sync + 'static,
    ) -> Self {
        Self {
            connections: Arc::new(Mutex::new(Some(Vec::new()))),
            on_pause: Arc::new(on_pause),
            on_sign: Arc::new(on_sign),
        }
    }

    /// Lets the lock close this connection. Before this, it must not be used for the open vault.
    ///
    /// # Errors
    /// [`CloudTransportError::ConnectionClosed`] if the vault was locked.
    pub(crate) fn add(
        &self,
        connection: RcloneTransport,
    ) -> Result<Arc<RcloneTransport>, CloudTransportError> {
        let connection = Arc::new(connection);
        let mut connections = self
            .connections
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        let connections = connections
            .as_mut()
            .ok_or(CloudTransportError::ConnectionClosed)?;
        connections.retain(|other| other.strong_count() > 0);
        connections.push(Arc::downgrade(&connection));
        let storage = connection.name().to_owned();
        let open_connections = Arc::clone(&self.connections);
        let on_pause = Arc::clone(&self.on_pause);
        let on_pause = move |id, pause| {
            // Held during the call, so that nothing is said after a lock: the window would keep it for the next vault.
            let open = open_connections
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            if open.is_some() {
                let storage = storage.clone();
                on_pause(CloudPause { id, storage, pause });
            }
        };
        // rclone only starts when the connection is used, so nothing is missed. And it is new, so it has none yet.
        let _ = connection.connection.on_pause.set(Arc::new(on_pause));
        let _ = (connection.connection.on_sign).set(Arc::clone(&self.on_sign));
        Ok(connection)
    }

    /// Closes all connections, and returns when each rclone has ended.
    ///
    /// Already the call keeps them from being dropped, before the first `await`: dropping one stops its rclone too, but
    /// doesn't wait for its end. So call this before anybody lets go of them.
    pub(crate) fn close(&self) -> impl Future<Output = ()> + use<> {
        let connections = self
            .connections
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .take();
        let connections = connections.unwrap_or_default();
        let open: Vec<_> = connections.iter().filter_map(Weak::upgrade).collect();
        async move {
            let close = |connection: Arc<RcloneTransport>| async move { connection.close().await };
            futures_util::future::join_all(open.into_iter().map(close)).await;
        }
    }
}

/// Makes connections for the open vault that a lock closes.
#[derive(Clone)]
pub(crate) struct Connector {
    pub(crate) rclone_binary_path: PathBuf,
    pub(crate) connections: OpenConnections,
}

impl Connector {
    /// Connects to one of the vault's destinations.
    ///
    /// # Errors
    /// [`CloudTransportError::ConnectionClosed`] if the vault was locked. Any other error is about the saved
    /// destination, because rclone only starts when the connection is used.
    pub(crate) fn connect(
        &self,
        destination: &DestinationSession,
    ) -> Result<Arc<RcloneTransport>, CloudTransportError> {
        let connection = RcloneTransport::new(self.rclone_binary_path.clone(), destination)?;
        self.connections.add(connection)
    }
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::AtomicUsize;

    use super::*;
    use crate::tests::bundled_rclone::bundled_rclone;

    fn folder_connection() -> Connection {
        Connection::new(bundled_rclone(), Login::for_folder(), String::new())
    }

    fn no_internet() -> CloudTransportError {
        CloudTransportError::Unreachable {
            message: String::new(),
        }
    }

    fn failure() -> CloudTransportError {
        CloudTransportError::RcloneFailed {
            message: String::new(),
        }
    }

    /// Counts how often the work is tried when it always gives this error.
    async fn tries_with(connection: &Connection, error: fn() -> CloudTransportError) -> usize {
        let tries = AtomicUsize::new(0);
        let result = connection
            .run(|_| async {
                tries.fetch_add(1, Ordering::Relaxed);
                Err::<(), _>(error())
            })
            .await;
        assert_eq!(result.unwrap_err().to_string(), error().to_string());
        tries.into_inner()
    }

    /// Without internet, a backup of a thousand files would otherwise wait half a minute for each of them.
    #[tokio::test]
    async fn test_work_is_only_tried_again_until_the_storage_stops_answering() {
        let connection = folder_connection();
        assert_eq!(tries_with(&connection, no_internet).await, 3);
        assert_eq!(tries_with(&connection, no_internet).await, 1);
        // An answer, also if it isn't the wanted one.
        assert_eq!(
            tries_with(&connection, || CloudTransportError::NotFound).await,
            1
        );
        assert_eq!(tries_with(&connection, no_internet).await, 3);
    }

    /// Such as a name of a bucket that somebody else has. The user must not wait half a minute for the message.
    #[tokio::test]
    async fn test_other_failures_are_only_tried_again_quickly() {
        let connection = folder_connection();
        let started = std::time::Instant::now();
        assert_eq!(tries_with(&connection, failure).await, 3);
        assert_eq!(tries_with(&connection, failure).await, 3, "it has answered");
        assert!(started.elapsed() < Duration::from_secs(20));
    }

    #[tokio::test]
    async fn test_rclone_that_ended_by_itself_is_started_again_by_the_next_work() {
        let connection = folder_connection();
        let first = connection.run(|rclone| async { Ok(rclone) }).await.unwrap();
        first.stop().await;

        let use_it = |rclone: Arc<RunningRclone>| async move {
            rclone.login_setting("encoding").await.map(|_| rclone)
        };
        // Its end is noticed when the log ends, which can be a moment later.
        let second = match connection.run(use_it).await {
            Err(CloudTransportError::RcloneGone) => connection.run(use_it).await.unwrap(),
            result => result.unwrap(),
        };
        assert!(!Arc::ptr_eq(&first, &second));
    }

    #[tokio::test]
    async fn test_closed_connection_stops_its_work_and_never_starts_again() {
        let connection = folder_connection();
        let login = Arc::downgrade(&connection.login().unwrap());
        let rclone = connection.run(|rclone| async { Ok(rclone) }).await.unwrap();
        let never_ends = connection.run(|_| std::future::pending::<Result<(), _>>());

        let (stopped, ()) = tokio::join!(never_ends, connection.close());

        assert!(matches!(
            stopped,
            Err(CloudTransportError::ConnectionClosed)
        ));
        let is_used = AtomicBool::new(false);
        let later = connection.run(|_| async {
            is_used.store(true, Ordering::Relaxed);
            Ok(())
        });
        assert!(matches!(
            later.await,
            Err(CloudTransportError::ConnectionClosed)
        ));
        assert!(!is_used.into_inner());
        assert!(rclone.login_setting("encoding").await.is_err());
        // The app keeps the closed connection after an automatic lock.
        assert!(login.upgrade().is_none(), "the login is still in memory");
    }

    /// After a sleep, the first error can be about the old connection, and only the next one says that the internet is
    /// gone. All waits for the internet must still come then.
    #[tokio::test]
    async fn test_another_failure_does_not_use_up_the_waits_for_the_internet() {
        let connection = folder_connection();
        let tries = AtomicUsize::new(0);
        let result = connection.run(|_| async {
            let is_first = tries.fetch_add(1, Ordering::Relaxed) == 0;
            Err::<(), _>(if is_first { failure() } else { no_internet() })
        });
        assert!(result.await.is_err());
        assert_eq!(tries.into_inner(), 4);
    }

    /// The window would keep it, and show it in the next vault.
    #[tokio::test]
    async fn test_nothing_is_said_about_a_pause_after_a_lock() {
        let said = Arc::new(Mutex::new(Vec::new()));
        let on_pause = {
            let said = Arc::clone(&said);
            move |pause: CloudPause| said.lock().unwrap().push(pause.pause)
        };
        let connections = OpenConnections::new(on_pause, || {});
        let (login, folder) = (Login::for_folder(), String::new());
        let connection = RcloneTransport::new_for_share(bundled_rclone(), login, folder);
        let connection = connections.add(connection).unwrap();
        let on_pause = connection.connection.on_pause.get().unwrap();
        on_pause(1, None);

        // The log can still have a line that nobody has read yet.
        connections.close().await;
        on_pause(1, None);

        assert_eq!(said.lock().unwrap().len(), 1);
    }

    /// rclone needs a moment to start, and the user can lock the vault in between.
    #[tokio::test]
    async fn test_connection_that_is_closed_while_rclone_starts_does_not_keep_it() {
        let connection = folder_connection();
        let start = connection.run(|rclone| async { Ok(rclone) });
        let (started, ()) = tokio::join!(start, async {
            tokio::time::sleep(Duration::from_millis(20)).await;
            connection.close().await;
        });
        assert!(matches!(
            started,
            Err(CloudTransportError::ConnectionClosed)
        ));
        assert!(connection.rclone.lock().await.is_none());
    }
}
