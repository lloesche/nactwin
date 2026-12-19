//! The HTTP agents this crate uses: one identity, timeouts as each use needs them.

use std::time::Duration;

/// How the crate identifies itself to the servers it asks (Wikimedia's API asks for a way to
/// reach the client's maintainers).
const USER_AGENT: &str = concat!(
    "nactwin-broadcast/",
    env!("CARGO_PKG_VERSION"),
    " (+https://github.com/lloesche/nactwin)"
);

/// How long a request may take: to connect, until the response's head arrives, and in all
/// (`None` for a body that doesn't end, a live stream).
#[derive(Clone, Copy, Debug)]
pub struct Timeouts {
    pub connect: Duration,
    pub response: Duration,
    pub whole: Option<Duration>,
}

/// An agent with these timeouts; a response with an error status is an error.
pub fn agent(timeouts: Timeouts) -> ureq::Agent {
    ureq::Agent::config_builder()
        .user_agent(USER_AGENT)
        .timeout_connect(Some(timeouts.connect))
        .timeout_recv_response(Some(timeouts.response))
        .timeout_global(timeouts.whole)
        .build()
        .into()
}

#[cfg(feature = "cli")]
mod retry {
    use std::time::Duration;

    /// Runs `call` up to `attempts` times (at least once), sleeping `wait(attempt)` (0-indexed)
    /// between retries whenever `should_retry(&err)` returns `true`.
    pub(crate) fn retry<T, E>(
        attempts: usize,
        mut wait: impl FnMut(usize) -> Duration,
        mut should_retry: impl FnMut(&E) -> bool,
        mut call: impl FnMut() -> Result<T, E>,
    ) -> Result<T, E> {
        let attempts = attempts.max(1);
        for attempt in 0..attempts {
            match call() {
                Ok(value) => return Ok(value),
                Err(err) if attempt + 1 < attempts && should_retry(&err) => {
                    std::thread::sleep(wait(attempt));
                }
                Err(err) => return Err(err),
            }
        }
        unreachable!("loop executes at least once and returns on final attempt")
    }

    /// Whether an HTTP error is a transient server or transport failure worth retrying.
    pub(crate) fn is_transient(err: &ureq::Error) -> bool {
        matches!(
            err,
            ureq::Error::StatusCode(408 | 429 | 500..=599)
                | ureq::Error::Timeout(_)
                | ureq::Error::Io(_)
                | ureq::Error::ConnectionFailed
                | ureq::Error::HostNotFound
                | ureq::Error::BodyStalled
        )
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        #[test]
        fn retry_stops_on_success_or_hard_error_and_returns_last_transient_error() {
            let mut calls = 0;
            let ok: Result<u32, &str> = retry(
                3,
                |_| Duration::ZERO,
                |err| *err == "busy",
                || {
                    calls += 1;
                    if calls < 2 { Err("busy") } else { Ok(42) }
                },
            );
            assert_eq!((ok, calls), (Ok(42), 2));

            let mut hard_calls = 0;
            let hard: Result<u32, &str> = retry(
                3,
                |_| Duration::ZERO,
                |err| *err == "busy",
                || {
                    hard_calls += 1;
                    Err("bad request")
                },
            );
            assert_eq!((hard, hard_calls), (Err("bad request"), 1));

            let mut exhaust_calls = 0;
            let exhausted: Result<u32, usize> = retry(
                3,
                |_| Duration::ZERO,
                |_| true,
                || {
                    exhaust_calls += 1;
                    Err(exhaust_calls)
                },
            );
            assert_eq!((exhausted, exhaust_calls), (Err(3), 3));

            let zero_clamped: Result<u32, &str> = retry(0, |_| Duration::ZERO, |_| true, || Ok(7));
            assert_eq!(zero_clamped, Ok(7));
        }

        #[test]
        fn transient_classifier_retries_busy_and_server_errors_only() {
            for code in [408, 429, 500, 502, 503, 504] {
                assert!(is_transient(&ureq::Error::StatusCode(code)), "{code}");
            }
            for code in [400, 401, 403, 404, 410] {
                assert!(!is_transient(&ureq::Error::StatusCode(code)), "{code}");
            }
            assert!(is_transient(&ureq::Error::ConnectionFailed));
            assert!(is_transient(&ureq::Error::HostNotFound));
            assert!(is_transient(&ureq::Error::BodyStalled));
        }
    }
}

#[cfg(feature = "cli")]
pub(crate) use self::retry::{is_transient, retry};
