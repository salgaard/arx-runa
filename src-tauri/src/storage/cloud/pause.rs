//! Pauses that a cloud asks for, read from rclone's log.
//!
//! After too many requests, a cloud can ask the app to wait. rclone does that, but it only says so in its log. After
//! the pause it stays slow for some time: it leaves a gap between two requests that is nearly as long as the pause
//! first, and gets shorter with each one.

use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use tokio::io::{AsyncBufRead, AsyncBufReadExt};
use tokio::time::Instant;
use zeroize::Zeroizing;

/// Shorter pauses and gaps aren't worth a message.
const SHORTEST_PAUSE: Duration = Duration::from_secs(5);
/// How long after its end a pause still counts when the log says nothing new. Then rclone has nothing more to do.
const TIME_TO_GO_ON: Duration = Duration::from_secs(30);
/// How late the app can read a line. Then the pause seems to end later than for rclone.
const LATEST_READING: Duration = Duration::from_secs(2);
/// Longer lines aren't read, such as those with a whole list of files.
const LONGEST_LINE_BYTES: usize = 16 * 1024;

/// Why rclone sends nothing at the moment, although it works.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Pause {
    /// The cloud has asked the app to wait until then.
    Asked { until: Instant },
    /// The pause is over, but rclone still leaves long gaps between its requests. The next one comes before `until`.
    Slowed { until: Instant },
}

impl Pause {
    /// When rclone goes on at the latest. If it says nothing until then, it has nothing more to do.
    fn end(self) -> Instant {
        let (Self::Asked { until } | Self::Slowed { until }) = self;
        until + TIME_TO_GO_ON
    }
}

/// The last pause of one rclone. Whoever reads it compares it with the clock, so nobody has to remove it in time.
#[derive(Clone, Default)]
pub(super) struct LastPause(Arc<Mutex<Option<Pause>>>);

impl LastPause {
    pub(super) fn is_going_on(&self) -> bool {
        self.get().is_some_and(|pause| Instant::now() < pause.end())
    }

    fn get(&self) -> Option<Pause> {
        *self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn set(&self, pause: Option<Pause>) {
        *self.0.lock().unwrap_or_else(PoisonError::into_inner) = pause;
    }
}

/// Reads the log of one rclone until it ends, and keeps `last_pause` up to date. `on_pause` gets each new pause, and
/// `None` when it is over.
///
/// The log can have the login in it. So nothing of it is saved or shown.
pub(super) async fn follow_pauses(
    mut log: impl AsyncBufRead + Unpin,
    last_pause: LastPause,
    on_pause: impl Fn(Option<Pause>),
) {
    let mut line = Zeroizing::new(Vec::with_capacity(LONGEST_LINE_BYTES));
    // The end of the pause that `on_pause` knows.
    let mut end = None;
    loop {
        let part = tokio::select! {
            biased;
            () = tokio::time::sleep_until(end.unwrap_or_else(Instant::now)), if end.is_some() => {
                // `last_pause` stays: the next request can take long, or come much later, and rclone is still slow
                // then.
                end = None;
                on_pause(None);
                continue;
            }
            part = log.fill_buf() => part,
        };
        let Ok(part) = part else { break };
        if part.is_empty() {
            break;
        }
        let end_of_line = part.iter().position(|byte| *byte == b'\n');
        let text = &part[..end_of_line.unwrap_or(part.len())];
        let room = LONGEST_LINE_BYTES - line.len();
        line.extend_from_slice(&text[..text.len().min(room)]);
        let read = text.len() + usize::from(end_of_line.is_some());
        log.consume(read);
        if end_of_line.is_none() {
            continue;
        }
        let last = last_pause.get();
        let next = after_line(last, &String::from_utf8_lossy(&line), Instant::now());
        line.clear();
        if next != last {
            last_pause.set(next);
            if next.is_some() || end.is_some() {
                on_pause(next);
            }
            end = next.map(Pause::end);
        }
    }
    if end.is_some() {
        on_pause(None);
    }
}

/// Returns the pause after a line of the log.
///
/// These lines come from the code that all storages of rclone share. When nothing answers, rclone waits too, but then
/// they aren't there: it says `increasing sleep`, and names no time that the cloud has asked for.
fn after_line(current: Option<Pause>, line: &str, now: Instant) -> Option<Pause> {
    let line = line.trim_end();
    let asked = line
        .split_once("DEBUG : pacer: low level retry ")
        .and_then(|(_, retry)| retry.strip_suffix(')')?.rsplit_once(": trying again in "));
    if let Some((_, wait)) = asked {
        let until = parse_duration(wait)
            .filter(|wait| *wait >= SHORTEST_PAUSE)
            .and_then(|wait| now.checked_add(wait));
        return match (current, until) {
            // Several requests can each get a pause, and all of them must be able to end.
            (Some(Pause::Asked { until: other }), Some(until)) if other > until => current,
            (_, Some(until)) => Some(Pause::Asked { until }),
            (_, None) => current,
        };
    }
    let Some((_, gap)) = line.split_once("pacer: Reducing sleep to ") else {
        return current;
    };
    match (current?, parse_duration(gap)) {
        // An answer to a request from before the pause.
        (Pause::Asked { until }, _) if now + LATEST_READING < until => current,
        // The gap before this one still counts, and was at most twice as long.
        (_, Some(gap)) if gap >= SHORTEST_PAUSE => now
            .checked_add(gap.saturating_mul(2))
            .map(|until| Pause::Slowed { until }),
        _ => None,
    }
}

/// Reads a duration as Go writes it, such as `1m55s`, `2.25s` or `800.903319ms`.
fn parse_duration(text: &str) -> Option<Duration> {
    let mut rest = text;
    let mut seconds = 0.0;
    while !rest.is_empty() {
        let (number, after) = rest.split_at(rest.find(char::is_alphabetic)?);
        let end = after
            .find(|character: char| !character.is_alphabetic())
            .unwrap_or(after.len());
        let (unit, after) = after.split_at(end);
        let seconds_of_unit = match unit {
            "h" => 3600.0,
            "m" => 60.0,
            "s" => 1.0,
            "ms" => 1e-3,
            "µs" => 1e-6,
            "ns" => 1e-9,
            _ => return None,
        };
        seconds += number.parse::<f64>().ok()? * seconds_of_unit;
        rest = after;
    }
    Duration::try_from_secs_f64(seconds).ok()
}

#[cfg(test)]
mod tests {
    use tokio::io::{AsyncWriteExt, BufReader, DuplexStream};
    use tokio::sync::mpsc::UnboundedReceiver;

    use super::*;

    const ASKED: &str = "2026/12/30 13:40:00 DEBUG : pacer: low level retry 1/10 (error activityLimitReached: wait: \
                         trying again in 1m55s)\n";

    fn reducing(gap: &str) -> String {
        format!("2026/12/30 13:40:00 DEBUG : pacer: Reducing sleep to {gap}\n")
    }

    fn seconds(seconds: u64) -> Duration {
        Duration::from_secs(seconds)
    }

    #[test]
    fn test_durations_are_read_as_go_writes_them() {
        for (text, expected) in [
            ("35s", Some(35_000)),
            ("1m55s", Some(115_000)),
            ("1h0m0s", Some(3_600_000)),
            ("2.25s", Some(2250)),
            ("800.5ms", Some(800)),
            ("0s", Some(0)),
            ("35", None),
            ("-35s", None),
            ("s", None),
            ("35 s", None),
            ("soon", None),
        ] {
            let read = parse_duration(text).map(|duration| duration.as_millis());
            assert_eq!(read, expected, "{text}");
        }
    }

    #[test]
    fn test_only_a_wait_that_the_cloud_asked_for_is_a_pause() {
        let now = Instant::now();
        let asked = Some(Pause::Asked {
            until: now + seconds(115),
        });
        assert_eq!(after_line(None, ASKED, now), asked);
        for line in [
            // Without internet.
            "DEBUG : pacer: Rate limited, increasing sleep to 10.24s",
            "DEBUG : pacer: low level retry 1/10 (error dial tcp 127.0.0.1:1: connectex: refused)",
            "DEBUG : pacer: Reducing sleep to 10.24s",
            "DEBUG : pacer: low level retry 1/10 (error wait: trying again in 4s)",
            // Longer than the clock can count.
            "DEBUG : pacer: low level retry 1/10 (error wait: trying again in 99999999999999999h)",
            // Whatever a storage says somewhere else.
            "ERROR : a.blob: Couldn't delete: (please wait: trying again in 1m55s)",
            "INFO  : trying again in 1m55s).blob: Deleted",
        ] {
            assert_eq!(after_line(None, line, now), None, "{line}");
        }
        // It has no end yet, whatever another request says.
        for line in [&*reducing("1m26s"), "DEBUG : a.blob: Deleted"] {
            assert_eq!(after_line(asked, line, now), asked, "{line}");
        }
    }

    /// Otherwise the request with the long pause would seem to stand still.
    #[test]
    fn test_longest_pause_counts() {
        let now = Instant::now();
        let long = after_line(None, ASKED, now);
        let short = ASKED.replace("1m55s", "10s");
        assert_eq!(after_line(long, &short, now), long);
        assert_eq!(after_line(after_line(None, &short, now), ASKED, now), long);
    }

    #[test]
    fn test_pause_ends_when_the_gaps_are_short_again() {
        let now = Instant::now();
        // The app has read the line with the pause a second too late.
        let until = now + seconds(1);
        let asked = Some(Pause::Asked { until });
        let slowed = after_line(asked, &reducing("6s"), now);
        let until = now + seconds(12);
        assert_eq!(slowed, Some(Pause::Slowed { until }));
        assert_eq!(after_line(slowed, &reducing("4.5s"), now), None);
        assert!(matches!(
            after_line(slowed, ASKED, now),
            Some(Pause::Asked { .. })
        ));
    }

    /// Follows a log that the test writes. Returns the pauses that are told.
    fn follow() -> (DuplexStream, LastPause, UnboundedReceiver<Option<Pause>>) {
        let (log, rclone) = tokio::io::duplex(1024);
        let (sender, pauses) = tokio::sync::mpsc::unbounded_channel();
        let last_pause = LastPause::default();
        let on_pause = move |pause| sender.send(pause).unwrap();
        let log = BufReader::new(log);
        tokio::spawn(follow_pauses(log, last_pause.clone(), on_pause));
        (rclone, last_pause, pauses)
    }

    #[tokio::test(start_paused = true)]
    async fn test_pause_ends_with_the_log_and_when_nothing_more_happens() {
        for (ends_with_the_log, expected) in [(true, 0), (false, 115 + 30)] {
            let (mut rclone, last_pause, mut pauses) = follow();
            let started = Instant::now();
            rclone.write_all(ASKED.as_bytes()).await.unwrap();
            assert!(pauses.recv().await.unwrap().is_some());
            assert!(last_pause.is_going_on());
            let _open = (!ends_with_the_log).then_some(rclone);
            assert_eq!(pauses.recv().await, Some(None));
            assert_eq!(started.elapsed().as_secs(), expected);
        }
    }

    /// Otherwise a storage that has stopped would seem to pause for as long as something keeps the reader of the log busy.
    #[tokio::test(start_paused = true)]
    async fn test_pause_is_over_by_the_clock_also_when_nobody_reads_the_log() {
        let last_pause = LastPause::default();
        assert!(!last_pause.is_going_on());
        let until = Instant::now() + seconds(60);
        last_pause.set(Some(Pause::Asked { until }));
        tokio::time::advance(seconds(89)).await;
        assert!(last_pause.is_going_on());
        tokio::time::advance(seconds(1)).await;
        assert!(!last_pause.is_going_on());
    }

    /// The first request after a pause can take minutes, such as a large part of a file on a slow line.
    #[tokio::test(start_paused = true)]
    async fn test_slow_time_is_noticed_also_when_it_begins_late() {
        let (mut rclone, last_pause, mut pauses) = follow();
        rclone.write_all(ASKED.as_bytes()).await.unwrap();
        assert!(pauses.recv().await.unwrap().is_some());
        assert_eq!(pauses.recv().await, Some(None));
        assert!(!last_pause.is_going_on());

        let line = reducing("1m26.25s");
        rclone.write_all(line.as_bytes()).await.unwrap();
        let told = pauses.recv().await.unwrap();
        assert!(matches!(told, Some(Pause::Slowed { .. })));
        assert!(last_pause.is_going_on());
    }

    #[tokio::test]
    async fn test_lines_that_are_long_or_not_utf_8_do_not_end_the_reading() {
        let mut text = vec![b'x'; 5 * LONGEST_LINE_BYTES];
        text.extend_from_slice(b"\nf\xfcr\n");
        text.extend_from_slice(ASKED.as_bytes());
        let (mut rclone, _, mut pauses) = follow();
        rclone.write_all(&text).await.unwrap();
        let told = pauses.recv().await.unwrap();
        assert!(matches!(told, Some(Pause::Asked { .. })));
    }
}
