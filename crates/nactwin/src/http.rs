//! Bounded HTTP requests for weather, IP location, geocoding, and routing lookups.

use std::time::Duration;

// Weather and IP location return small JSON documents. Keep a slow provider from tying up a worker.
const MAX_REPLY: u64 = 4096;
const TIMEOUT: Duration = Duration::from_secs(5);

/// Why a bounded HTTP GET failed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum HttpError {
    /// Connection, DNS, TLS, or timeout failure (no internet or unreachable server).
    Network,
    /// Server replied with a non-2xx HTTP status.
    Status(u16),
    /// Response body exceeded the limit or failed to read.
    Body,
}

/// Fetches a small response without following redirects or exposing the URL in errors.
pub(crate) fn get(url: &str) -> Option<Vec<u8>> {
    fetch(url, None, MAX_REPLY, TIMEOUT).ok()
}

/// Fetches a bounded response with an explicit `User-Agent`, distinguishing network failures from
/// HTTP/body errors.
pub(crate) fn get_with_user_agent(
    url: &str,
    user_agent: &str,
    max_bytes: u64,
    timeout: Duration,
) -> Result<Vec<u8>, HttpError> {
    fetch(url, Some(user_agent), max_bytes, timeout)
}

fn fetch(
    url: &str,
    user_agent: Option<&str>,
    max_bytes: u64,
    timeout: Duration,
) -> Result<Vec<u8>, HttpError> {
    let mut request = ureq::get(url);
    if let Some(ua) = user_agent {
        request = request.header("User-Agent", ua);
    }
    let mut response = request
        .config()
        .max_redirects(0)
        .http_status_as_error(false)
        .timeout_global(Some(timeout))
        .build()
        .call()
        .map_err(|_| HttpError::Network)?;
    let status = response.status().as_u16();
    if !(200..300).contains(&status) {
        return Err(HttpError::Status(status));
    }
    response.body_mut().with_config().limit(max_bytes).read_to_vec().map_err(|_| HttpError::Body)
}
