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
/// compared.
///
/// # Errors
/// [`CloudTransportError::Timeout`] if nothing moves any more. `work` is dropped then.
pub(super) async fn while_it_moves<T, Look: Future<Output: PartialEq>>(
    work: impl Future<Output = Result<T, CloudTransportError>>,
    moved: impl Fn() -> Look,
) -> Result<T, CloudTransportError> {
    let mut work = pin!(work);
    let mut last_look = None;
    let mut steps = 0;
    while steps < LAST_STEP {
        tokio::select! {
            biased;
            result = &mut work => return result,
            () = tokio::time::sleep(STEP) => {}
        }
        // Without an answer, nothing has moved.
        let look = tokio::time::timeout(STEP, moved()).await.ok();
        steps = if look == last_look { steps + 1 } else { 1 };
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
        let result = while_it_moves(work, || ready(7)).await;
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
            while_it_moves(work, every_four_minutes).await.unwrap(),
            "done"
        );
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
            result = while_it_moves(work, || ready(7)) => assert!(result.is_ok(), "{result:?}"),
            () = sleeping_computer => {}
        }
    }
}
