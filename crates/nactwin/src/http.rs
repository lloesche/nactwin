//! Bounded requests for the dashboard's weather and IP location lookups.

use std::time::Duration;

// Both providers return small JSON documents. Keep a slow provider from tying up a worker.
const MAX_REPLY: u64 = 4096;
const TIMEOUT: Duration = Duration::from_secs(5);

/// Fetches a small response without following redirects or exposing the URL in errors.
pub(crate) fn get(url: &str) -> Option<Vec<u8>> {
    let mut response = ureq::get(url)
        .config()
        .max_redirects(0)
        .timeout_global(Some(TIMEOUT))
        .build()
        .call()
        .ok()?;
    if !response.status().is_success() {
        return None;
    }
    response.body_mut().with_config().limit(MAX_REPLY).read_to_vec().ok()
}
