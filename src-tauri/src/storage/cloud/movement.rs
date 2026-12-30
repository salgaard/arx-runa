//! Decides when a storage has stopped: when nothing has moved for five minutes.
//!
//! There is no other limit for work in a storage. A slow line, a large file and a long list may take as long as they
//! need. See Decision-015.

use std::pin::pin;
use std::time::Duration;

use super::CloudTransportError;

/// How often to look if something has moved.
const STEP: Duration = Duration::from_secs(10);
/// After so many looks without a change, the storage has stopped. They are counted, and not measured with the clock,
/// because that can go on while the computer sleeps.
const LAST_STEP: u32 = 30;

/// Waits for `work` as long as something moves. `moved` says how much has moved until now, in any form that can be
/// compared. While `is_pausing`, nothing has to move, because the cloud has asked for it. `on_sign` is called whenever
/// something has moved or the cloud asks for a pause.
///
/// # Errors
/// [`CloudTransportError::Timeout`] if nothing moves any more. `work` is dropped then.
pub(super) async fn while_it_moves<T, Look: Future<Output: PartialEq>>(
    work: impl Future<Output = Result<T, CloudTransportError>>,
    moved: impl Fn() -> Look,
    is_pausing: impl Fn() -> bool,
    on_sign: impl Fn(),
) -> Result<T, CloudTransportError> {
    let mut work = pin!(work);
    let mut last_look = None;
    let mut steps = 0;
    while steps < LAST_STEP {
        tokio::select! {
            biased;
            result = &mut work => {
                if result.is_ok() {
                    on_sign();
                }
                return result;
            }
            () = tokio::time::sleep(STEP) => {}
        }
        // Without an answer, nothing has moved.
        let look = tokio::time::timeout(STEP, moved()).await.ok();
        let is_pausing = is_pausing();
        let stands_still = look == last_look && !is_pausing;
        // The first look and one without an answer don't say that something moves.
        if is_pausing || (look != last_look && look.is_some() && last_look.is_some()) {
            on_sign();
        }
        steps = if stands_still { steps + 1 } else { 1 };
        last_look = look;
    }
    Err(CloudTransportError::Timeout)
}

#[cfg(test)]
mod tests {
    use std::future::ready;

    use tokio::time::Instant;

    use super::*;

    const HOUR: Duration = Duration::from_secs(60 * 60);

    #[tokio::test(start_paused = true)]
    async fn test_work_in_which_nothing_moves_ends_after_five_minutes() {
        let started = Instant::now();
        let work = std::future::pending::<Result<(), _>>();
        let result = while_it_moves(work, || ready(7), || false, || {}).await;
        assert!(matches!(result, Err(CloudTransportError::Timeout)));
        assert_eq!(started.elapsed(), Duration::from_secs(5 * 60));
    }

    /// Such as a large file on a slow line. It may also stand still for some minutes in between.
    #[tokio::test(start_paused = true)]
    async fn test_work_that_moves_may_take_for_hours() {
        let started = Instant::now();
        let work = async {
            tokio::time::sleep(10 * HOUR).await;
            Ok("done")
        };
        let every_four_minutes = || ready(started.elapsed().as_secs() / 240);
        assert_eq!(
            while_it_moves(work, every_four_minutes, || false, || {})
                .await
                .unwrap(),
            "done"
        );
    }

    /// A cloud can ask for a pause of any length. After it, the five minutes begin again.
    #[tokio::test(start_paused = true)]
    async fn test_pause_that_the_cloud_asks_for_does_not_end_the_work() {
        let started = Instant::now();
        let work = std::future::pending::<Result<(), _>>();
        let is_pausing = || started.elapsed() < HOUR;
        let result = while_it_moves(work, || ready(7), is_pausing, || {}).await;
        assert!(matches!(result, Err(CloudTransportError::Timeout)));
        assert!(started.elapsed() >= HOUR + Duration::from_secs(4 * 60));
        assert!(started.elapsed() <= HOUR + Duration::from_secs(6 * 60));
    }

    #[tokio::test(start_paused = true)]
    async fn test_sleep_of_the_computer_does_not_end_the_work() {
        let work = async {
            tokio::time::sleep(10 * HOUR).await;
            Ok(())
        };
        // The clock jumps on by an hour, again and again.
        let sleeping_computer = async {
            loop {
                tokio::time::sleep(Duration::from_secs(15)).await;
                tokio::time::advance(HOUR).await;
            }
        };
        tokio::select! {
            result = while_it_moves(work, || ready(7), || false, || {}) => assert!(result.is_ok(), "{result:?}"),
            () = sleeping_computer => {}
        }
    }

    /// The automatic lock goes by these signs. Work that stands still may not hold it back.
    #[tokio::test(start_paused = true)]
    async fn test_only_movement_pauses_and_success_are_signs() {
        let signs = std::cell::Cell::new(0);
        let on_sign = || signs.set(signs.get() + 1);
        let nothing_moves = std::future::pending::<Result<(), _>>();
        let _ = while_it_moves(nothing_moves, || ready(7), || false, on_sign).await;
        assert_eq!(signs.get(), 0);

        let work = async {
            tokio::time::sleep(Duration::from_secs(60)).await;
            Ok(())
        };
        let started = Instant::now();
        let always = || ready(started.elapsed());
        while_it_moves(work, always, || false, on_sign)
            .await
            .unwrap();
        // One at each look after the first one, and one at the end.
        assert!((4..=6).contains(&signs.get()), "{}", signs.get());

        signs.set(0);
        let started = Instant::now();
        let is_pausing = || started.elapsed() < HOUR;
        let work = std::future::pending::<Result<(), _>>();
        let _ = while_it_moves(work, || ready(7), is_pausing, on_sign).await;
        assert!(signs.get() >= 350, "{}", signs.get());
    }
}
