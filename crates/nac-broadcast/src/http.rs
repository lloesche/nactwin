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
