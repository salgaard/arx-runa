//! The only place that has the open vault, and the only way to lock it.

use std::pin::pin;
use std::sync::{Arc, Weak};
use std::time::Duration;

use tokio::sync::{broadcast, watch};

use super::activity::Activity;
use super::manager::{LifecycleState, SessionEvent};
use super::open_vault::{OpenVault, Remains, remove_downloads};

pub(super) const PRE_WARNING_SECONDS: u64 = 60;
/// How often to look at the time at least.
const LOOK_EVERY: Duration = Duration::from_secs(1);
/// A lock normally takes less than this. After it, the log says that it waits.
const LONG_WAIT: Duration = Duration::from_secs(10);
const EVENTS_CAPACITY: usize = 16;

/// How long the vault may be quiet.
#[derive(Clone, Copy)]
pub(super) struct TimeLimit {
    pub(super) until_lock: Duration,
    /// How long before the lock the user is warned. Without room for it, there is no warning.
    pub(super) warning: Duration,
}

impl TimeLimit {
    pub(super) fn new(until_lock: Duration) -> Self {
        let warning = Duration::from_secs(PRE_WARNING_SECONDS);
        Self {
            until_lock,
            warning,
        }
    }
}

enum Vault {
    /// None was open since the start of the app.
    NeverOpen,
    Open(Arc<OpenVault>),
    /// Nobody can borrow it any more, but something of it may still be in use.
    Locking,
    Locked,
}

/// Holds the open vault, if there is one.
pub(super) struct Place {
    vault: watch::Sender<Vault>,
    pub(super) events: broadcast::Sender<SessionEvent>,
    time_limit: TimeLimit,
}

impl Place {
    pub(super) fn new(time_limit: TimeLimit) -> Arc<Self> {
        Arc::new(Self {
            vault: watch::Sender::new(Vault::NeverOpen),
            events: broadcast::channel(EVENTS_CAPACITY).0,
            time_limit,
        })
    }

    pub(super) fn state(&self) -> LifecycleState {
        match &*self.vault.borrow() {
            Vault::NeverOpen => LifecycleState::NoSession,
            Vault::Open(_) | Vault::Locking => LifecycleState::Active,
            Vault::Locked => LifecycleState::Expired,
        }
    }

    /// Returns the open vault, or `None` if there is none or a lock has begun.
    pub(super) fn vault(&self) -> Option<Arc<OpenVault>> {
        match &*self.vault.borrow() {
            Vault::Open(vault) => Some(Arc::clone(vault)),
            _ => None,
        }
    }

    /// Lets the others see a vault that is ready for use, and starts the time until it locks itself.
    pub(super) fn open(self: &Arc<Self>, vault: OpenVault) {
        let vault = Arc::new(vault);
        vault.note_activity();
        let is_locking = vault.is_locking.subscribe();
        tokio::spawn(lock_when_quiet(
            Arc::downgrade(self),
            Arc::downgrade(&vault),
            Arc::clone(&vault.activity),
            is_locking,
            self.time_limit,
        ));
        self.vault.send_replace(Vault::Open(vault));
    }

    /// Locks the vault, and returns when nothing of it is in use any more. If a lock has begun already, this waits for
    /// that one. Without an open vault, it does nothing.
    ///
    /// This is the only way to lock, whoever asks for it.
    pub(super) async fn lock(self: &Arc<Self>) {
        self.begin_to_lock(None);
        self.until_locked().await;
    }

    /// Waits for a lock that has begun.
    pub(super) async fn until_locked(&self) {
        let mut vault = self.vault.subscribe();
        // It can't fail: `self` has the sender.
        let _ = vault
            .wait_for(|vault| !matches!(vault, Vault::Locking))
            .await;
    }

    /// Begins to lock the vault that is open, but only if it is still `only`, if that is given.
    fn begin_to_lock(self: &Arc<Self>, only: Option<&Weak<OpenVault>>) {
        let mut taken = None;
        self.vault.send_if_modified(|place| match place {
            Vault::Open(vault)
                if only.is_none_or(|only| Weak::ptr_eq(only, &Arc::downgrade(vault))) =>
            {
                taken = Some(Arc::clone(vault));
                *place = Vault::Locking;
                true
            }
            _ => false,
        });
        if let Some(vault) = taken {
            let remains = vault.remains();
            // Before anything is dropped, see `OpenConnections::close`.
            let connections_are_closed = remains.connections.close();
            // Nothing new begins, and everything in `run` stops now, and with it what runs in the clouds.
            vault.is_locking.send_replace(true);
            drop(vault);
            // On its own, so that a lock that has begun is always finished, whoever stops waiting for it.
            let place = Arc::clone(self);
            tokio::spawn(async move {
                connections_are_closed.await;
                place.finish_lock(remains).await;
            });
        }
    }

    async fn finish_lock(&self, remains: Remains) {
        let Remains {
            in_use, downloads, ..
        } = remains;
        // The work in `finish`, and queries on other threads.
        let mut unused = pin!(in_use.until_unused());
        if tokio::time::timeout(LONG_WAIT, &mut unused).await.is_err() {
            // For example a disk that doesn't answer. Going on would let the vault be opened again meanwhile.
            tracing::warn!("the lock waits for something that still uses the vault");
            unused.await;
        }
        remove_downloads(&downloads).await;
        tracing::info!("the vault is locked");
        self.vault.send_replace(Vault::Locked);
        // Nobody has to listen.
        let _ = self.events.send(SessionEvent::Locked);
    }
}

/// Locks the vault when it has been quiet for too long, and warns the user before that.
async fn lock_when_quiet(
    place: Weak<Place>,
    vault: Weak<OpenVault>,
    activity: Arc<Activity>,
    mut is_locking: watch::Receiver<bool>,
    limit: TimeLimit,
) {
    let has_warning = !limit.warning.is_zero() && limit.until_lock > limit.warning;
    let warn_after = limit.until_lock.saturating_sub(limit.warning);
    let mut has_warned = false;
    loop {
        let quiet_for = activity.quiet_for();
        // Without the app, there is nobody to lock for. Only tests get here.
        let Some(place) = place.upgrade() else {
            return;
        };
        if quiet_for >= limit.until_lock {
            place.begin_to_lock(Some(&vault));
            return;
        }
        let is_time_to_warn = has_warning && quiet_for >= warn_after;
        if is_time_to_warn && !has_warned {
            let _ = place.events.send(SessionEvent::TimeoutWarning {
                seconds_remaining: PRE_WARNING_SECONDS,
            });
        }
        has_warned = is_time_to_warn;
        drop(place);
        let next = if has_warning && !is_time_to_warn {
            warn_after
        } else {
            limit.until_lock
        };
        tokio::select! {
            // Also when the vault is gone.
            _ = is_locking.wait_for(|is_locking| *is_locking) => return,
            () = tokio::time::sleep(LOOK_EVERY.min(next - quiet_for)) => {}
        }
    }
}
