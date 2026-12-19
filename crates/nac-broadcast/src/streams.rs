//! The stations' live streams, bundled and looked up in radio-browser.info's public directory.
//!
//! A programme is looked up by its name; of the directory's entries with that name, the one
//! most likely the broadcaster's own stream in a format the player decodes wins ([`choose`]):
//! the name matching exactly, the stream served from the broadcaster's own domain (a word of
//! the name in its host, e.g. `ndr` in `icecast.ndr.de`), MP3 over AAC (HE-AAC and playlists
//! can't be played), Germany over elsewhere, then the listeners' votes. [`Directory`] checks the
//! host's local cache first, then any bundled default table, and falls back to live lookup
//! (writing the result to the local cache); that a programme has no stream is kept for
//! [`NOTHING_KEPT`] (the directory grows), and a stream that keeps failing is forgotten
//! ([`Directory::forget`]) and looked up again.
//!
//! The stream file: one programme a line, tab-separated: its name, then the stream's URL, codec
//! and bitrate, or (in the local cache) `-` and the time (Unix seconds) the directory had none,
//! or `!` and a bundled URL that kept failing. Lines starting with `#` are comments.

use std::collections::HashMap;
use std::fmt::Write as _;
use std::path::PathBuf;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use serde_json::Value;

use crate::http::{self, Timeouts};

/// The directory's API: a name that resolves to all of its servers.
const API: &str = "https://all.api.radio-browser.info/json/stations/search";

/// A live stream.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Stream {
    pub url: String,
    pub codec: Codec,
    /// kbit/s, 0 where unknown.
    pub bitrate: u32,
}

/// A stream's format, as the player decodes it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Codec {
    Mp3,
    /// AAC-LC in ADTS frames.
    Aac,
}

impl Codec {
    /// The codec a directory entry names, if the player decodes it.
    fn of(name: &str) -> Option<Self> {
        match name.to_uppercase().as_str() {
            "MP3" => Some(Codec::Mp3),
            "AAC" => Some(Codec::Aac),
            _ => None,
        }
    }

    fn name(self) -> &'static str {
        match self {
            Codec::Mp3 => "MP3",
            Codec::Aac => "AAC",
        }
    }
}

/// An entry of the directory.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Entry {
    pub name: String,
    pub url: String,
    pub homepage: String,
    pub codec: String,
    pub bitrate: u32,
    pub country: String,
    pub votes: u32,
    /// The directory's last check found the stream working.
    pub working: bool,
    /// An HLS playlist rather than a stream.
    pub hls: bool,
}

impl Entry {
    fn from_json(value: &Value) -> Option<Self> {
        let text = |key: &str| value[key].as_str().unwrap_or_default().to_owned();
        let number = |key: &str| value[key].as_u64().unwrap_or(0) as u32;
        let url = Some(text("url_resolved")).filter(|url| !url.is_empty()).unwrap_or(text("url"));
        Some(Entry {
            name: value["name"].as_str()?.trim().to_owned(),
            url,
            homepage: text("homepage"),
            codec: text("codec"),
            bitrate: number("bitrate"),
            country: text("countrycode"),
            votes: number("votes"),
            working: value["lastcheckok"].as_u64() == Some(1),
            hls: value["hls"].as_u64() == Some(1),
        })
    }
}

/// A name's words and numbers, lowercase (`NDR 90,3 Hamburg`: ndr, 90, 3, hamburg).
fn tokens(name: &str) -> Vec<String> {
    name.split(|c: char| !c.is_alphanumeric())
        .filter(|token| !token.is_empty())
        .map(str::to_lowercase)
        .collect()
}

/// A name for comparing: letters and digits, lowercase (`NDR 90,3` and `ndr 90.3` alike).
#[cfg(any(feature = "cli", test))]
fn normalised(name: &str) -> String {
    tokens(name).concat()
}

/// The words of a name that can stand for its broadcaster in a host name (`ndr`, `antenne`).
fn words(tokens: &[String]) -> Vec<&str> {
    tokens
        .iter()
        .filter(|word| word.chars().count() >= 3 && !word.chars().all(char::is_numeric))
        .map(String::as_str)
        .collect()
}

/// The host of a URL.
fn host(url: &str) -> &str {
    let rest = url.split_once("://").map_or(url, |(_, rest)| rest);
    rest.split(['/', ':', '?']).next().unwrap_or_default()
}

/// The explicit port of a URL's authority, if any.
fn port(url: &str) -> Option<&str> {
    let rest = url.split_once("://").map_or(url, |(_, rest)| rest);
    let authority = rest.split(['/', '?', '#']).next().unwrap_or_default();
    authority.rsplit_once(':').map(|(_, port)| port)
}

/// Whether `url` is a clean HTTP(S) URL with a non-empty host, no whitespace or HTML entities,
/// and not an `https://` URL targeting plaintext port 80.
fn is_http_url(url: &str) -> bool {
    (url.starts_with("http://") || url.starts_with("https://"))
        && !host(url).is_empty()
        && !(url.starts_with("https://") && port(url) == Some("80"))
        && !url.chars().any(char::is_whitespace)
        && !url.contains("&amp;")
}

/// Whether `url`'s path ends with a playlist file extension (Symphonia decodes direct streams,
/// not `.pls`/`.m3u`/`.asx`/`.xspf` playlists).
pub(crate) fn is_playlist_url(url: &str) -> bool {
    let without_query = url.split(['?', '#']).next().unwrap_or(url);
    let lower = without_query.to_ascii_lowercase();
    [".pls", ".m3u", ".m3u8", ".asx", ".xspf"].iter().any(|ext| lower.ends_with(ext))
}

/// Query-parameter keys that carry session, listener or expiring tokens (matched after stripping
/// dotted prefixes and leading underscores).
const TOKEN_KEYS: [&str; 14] = [
    "token",
    "sid",
    "listenerid",
    "skey",
    "sabc",
    "art",
    "listen",
    "i",
    "metaid",
    "expires",
    "exp",
    "sig",
    "auth",
    "session",
];

/// Harmless referral-tracking and cache-buster query keys stripped from chosen stream URLs
/// (matched after stripping leading underscores; AdsWizz `aw_0_*` tags and bare numeric
/// cache-busters are also dropped).
const DROPPED_KEYS: [&str; 8] =
    ["aggregator", "ref", "referer", "dist", "origine", "ar-distributor", "cb", "nocache"];

fn query_of(url: &str) -> Option<&str> {
    let (_, rest) = url.split_once('?')?;
    Some(rest.split_once('#').map_or(rest, |(query, _)| query))
}

fn param_key(part: &str) -> String {
    part.split_once('=').map_or(part, |(key, _)| key).to_ascii_lowercase()
}

fn is_token_param(part: &str) -> bool {
    let key = param_key(part);
    let leaf = key.rsplit('.').next().unwrap_or(&key);
    if TOKEN_KEYS.contains(&leaf.trim_start_matches('_')) {
        return true;
    }
    // Catch nested key:value token blobs such as `amsparams=playerid:...;skey:1797...`.
    let value = part.split_once('=').map_or("", |(_, val)| val).to_ascii_lowercase();
    value.contains("skey:") || value.contains("skey%3a")
}

/// Whether `part` is a harmless referral tag, AdsWizz `aw_0_*` tag or cache-buster (`cb`,
/// `___cb`, `nocache`, or bare numeric timestamp `?1728424471708`).
fn is_droppable_param(part: &str) -> bool {
    if !part.contains('=') && part.len() >= 8 && part.bytes().all(|b| b.is_ascii_digit()) {
        return true;
    }
    let key = param_key(part);
    key.starts_with("aw_0_") || DROPPED_KEYS.contains(&key.trim_start_matches('_'))
}

/// Whether `url`'s query string carries session, listener or expiring tokens.
pub(crate) fn has_ephemeral_token(url: &str) -> bool {
    query_of(url).is_some_and(|query| query.split('&').any(is_token_param))
}

/// Removes harmless referral, AdsWizz and cache-buster query parameters (plus empty segments)
/// from `url`, dropping `?` if no query parameters remain.
pub(crate) fn strip_dropped_params(url: &str) -> String {
    let Some((base, rest)) = url.split_once('?') else {
        return url.to_owned();
    };
    let (query, fragment) = match rest.split_once('#') {
        Some((q, f)) => (q, Some(f)),
        None => (rest, None),
    };
    let kept: Vec<&str> = query
        .split('&')
        .filter(|part| !part.is_empty() && *part != "=" && !is_droppable_param(part))
        .collect();
    let mut out = base.to_owned();
    if !kept.is_empty() {
        out.push('?');
        out.push_str(&kept.join("&"));
    }
    if let Some(frag) = fragment {
        out.push('#');
        out.push_str(frag);
    }
    out
}

/// The entry most likely the broadcaster's own playable stream of `programme`, if any is.
pub fn choose(programme: &str, entries: &[Entry]) -> Option<Stream> {
    let wanted_tokens = tokens(programme);
    if wanted_tokens.is_empty() {
        return None;
    }
    let wanted = wanted_tokens.concat();
    let broadcaster = words(&wanted_tokens);
    let score = |entry: &Entry| -> Option<f64> {
        let codec = Codec::of(&entry.codec)?;
        if !entry.working
            || entry.hls
            || !is_http_url(&entry.url)
            || is_playlist_url(&entry.url)
            || has_ephemeral_token(&entry.url)
        {
            return None;
        }
        let entry_tokens = tokens(&entry.name);
        let naming = if entry_tokens.concat() == wanted {
            100.0
        } else if entry_tokens.starts_with(&wanted_tokens) {
            // the programme's name and more: a regional variant, a sister stream
            40.0
        } else {
            return None;
        };
        let own_host = broadcaster.iter().any(|word| host(&entry.url).contains(*word));
        let official = if own_host { 30.0 } else { 0.0 };
        let format = match codec {
            Codec::Mp3 => 20.0,
            Codec::Aac => 10.0,
        };
        let germany = if entry.country == "DE" { 10.0 } else { 0.0 };
        let popular = 5.0 * f64::from(entry.votes + 1).log10();
        Some(naming + official + format + germany + popular)
    };
    let best = entries
        .iter()
        .filter_map(|entry| Some((score(entry)?, entry)))
        .max_by(|a, b| a.0.total_cmp(&b.0))?
        .1;
    Some(Stream {
        url: strip_dropped_params(&best.url),
        codec: Codec::of(&best.codec)?,
        bitrate: best.bitrate,
    })
}

/// How long the cache keeps that a programme has no stream.
pub const NOTHING_KEPT: Duration = Duration::from_secs(7 * 24 * 3600);

/// What went wrong looking a stream up.
#[derive(Debug, thiserror::Error)]
pub enum LookupError {
    #[error("asking the stream directory: {0}")]
    Http(#[from] ureq::Error),
    #[error("the stream directory's answer: {0}")]
    Answer(String),
    #[error("the stream cache {path}: {source}")]
    Cache { path: PathBuf, source: std::io::Error },
}

/// What the cache knows of a programme.
#[derive(Clone, Debug, PartialEq, Eq)]
enum Known {
    Stream(Stream),
    /// The directory had none at this time.
    Nothing(SystemTime),
    /// This bundled URL kept failing: bypass it only while the bundled table still carries it.
    Forgotten {
        url: String,
    },
}

/// Parses a stream table's text (comments, blank lines and cache-only entries skipped).
pub fn parse_table(text: &str) -> HashMap<String, Stream> {
    text.lines()
        .filter_map(parse_cached)
        .filter_map(|(name, known)| match known {
            Known::Stream(stream) => Some((name, stream)),
            Known::Nothing(_) | Known::Forgotten { .. } => None,
        })
        .collect()
}

/// HTTP agent for querying radio-browser.info.
pub fn agent() -> ureq::Agent {
    http::agent(Timeouts {
        connect: Duration::from_secs(10),
        response: Duration::from_secs(20),
        whole: Some(Duration::from_secs(30)),
    })
}

/// Queries radio-browser.info for entries named like `programme`.
fn search(agent: &ureq::Agent, programme: &str) -> Result<Vec<Entry>, LookupError> {
    let mut response = agent
        .get(API)
        .query("name", programme)
        .query("hidebroken", "true")
        .query("order", "votes")
        .query("reverse", "true")
        .query("limit", "50")
        .call()?;
    let text = response.body_mut().read_to_string()?;
    let value: Value =
        serde_json::from_str(&text).map_err(|err| LookupError::Answer(err.to_string()))?;
    let entries = value.as_array().ok_or_else(|| LookupError::Answer("not a list".into()))?;
    Ok(entries.iter().filter_map(Entry::from_json).collect())
}

#[cfg(feature = "cli")]
mod prefetch {
    use std::collections::BTreeMap;
    use std::fmt::Write as _;
    use std::time::Duration;

    use super::{Entry, LookupError, Stream, choose, normalised, search, write_stream_row};
    use crate::http;

    /// Pause between radio-browser.info API requests during bulk stream prefetching.
    const PREFETCH_PAUSE: Duration = Duration::from_millis(150);
    /// Retries per programme on transient mirror errors during stream prefetching.
    const PREFETCH_ATTEMPTS: usize = 3;

    /// Prefetches playable live streams from radio-browser.info for `programmes` (positive matches
    /// only), deduplicating identical queries while trying distinct spacing/punctuation variants
    /// (`"1 Live"` then `"1Live"`) until one matches. Returns an error if any lookup still fails
    /// after retries, so callers never overwrite a table with partial results.
    pub fn prefetch<'a>(
        agent: &ureq::Agent,
        programmes: impl IntoIterator<Item = &'a str>,
        progress: impl FnMut(&str),
    ) -> Result<BTreeMap<String, Stream>, LookupError> {
        let mut first = true;
        prefetch_with(
            programmes,
            |query| {
                if !std::mem::replace(&mut first, false) {
                    std::thread::sleep(PREFETCH_PAUSE);
                }
                search_with_retry(agent, query)
            },
            progress,
        )
    }

    pub(super) fn prefetch_with<'a>(
        programmes: impl IntoIterator<Item = &'a str>,
        mut lookup: impl FnMut(&str) -> Result<Vec<Entry>, LookupError>,
        mut progress: impl FnMut(&str),
    ) -> Result<BTreeMap<String, Stream>, LookupError> {
        let mut groups: BTreeMap<String, Vec<String>> = BTreeMap::new();
        for name in programmes {
            let key = normalised(name);
            if key.is_empty() {
                continue;
            }
            let variants = groups.entry(key).or_default();
            if !variants.iter().any(|existing| existing == name) {
                variants.push(name.to_owned());
            }
        }
        let total = groups.len();
        progress(&format!("{total} distinct programmes to look up"));

        let mut found: BTreeMap<String, Stream> = BTreeMap::new();
        let mut failed: Vec<String> = Vec::new();
        for (index, (_, mut variants)) in groups.into_iter().enumerate() {
            variants.sort();
            // Deduplicate queries that differ only in casing, but keep spacing/punctuation variants
            // (radio-browser's `?name=` search is literal, so `"1 Live"` can miss `"1Live"`).
            let mut queries: Vec<&str> = Vec::new();
            let mut seen_lower: Vec<String> = Vec::new();
            for variant in &variants {
                let lower = variant.to_lowercase();
                if !seen_lower.contains(&lower) {
                    seen_lower.push(lower);
                    queries.push(variant.as_str());
                }
            }
            let mut matched = None;
            for query in queries {
                match lookup(query) {
                    Ok(entries) => {
                        if let Some(stream) = choose(query, &entries) {
                            matched = Some(stream);
                            break;
                        }
                    }
                    Err(err) => {
                        progress(&format!("error: {query}: {err}"));
                        failed.push(format!("{query} ({err})"));
                        break;
                    }
                }
            }
            if let Some(stream) = matched {
                for variant in variants {
                    found.insert(variant, stream.clone());
                }
            }
            let done = index + 1;
            if done.is_multiple_of(50) || done == total {
                progress(&format!(
                    "checked {done} of {total} programmes: {} streams found",
                    found.len()
                ));
            }
        }

        if !failed.is_empty() {
            return Err(LookupError::Answer(format!(
                "{} lookup(s) failed; refusing to write partial stream table: {}",
                failed.len(),
                failed.join(", ")
            )));
        }
        Ok(found)
    }

    fn search_with_retry(agent: &ureq::Agent, programme: &str) -> Result<Vec<Entry>, LookupError> {
        http::retry(
            PREFETCH_ATTEMPTS,
            |attempt| Duration::from_secs(2u64 << attempt),
            |err| {
                matches!(err, LookupError::Answer(_))
                    || matches!(err, LookupError::Http(http_err) if http::is_transient(http_err))
            },
            || search(agent, programme),
        )
    }

    /// Formats a sorted stream map as `streams.tsv` with its provenance header (`fetched_date` in
    /// `YYYY-MM-DD`).
    pub fn format_table(streams: &BTreeMap<String, Stream>, fetched_date: &str) -> String {
        let mut out = String::new();
        let _ = writeln!(out, "# Live stream URLs for programmes in transmitters.tsv");
        let _ = writeln!(
            out,
            "# Source: radio-browser.info community directory (https://www.radio-browser.info/),"
        );
        let _ = writeln!(out, "# directory metadata dedicated to the public domain.");
        let _ = writeln!(out, "# Fetched {fetched_date}");
        for (name, stream) in streams {
            write_stream_row(&mut out, name, stream);
        }
        out
    }
}

#[cfg(feature = "cli")]
pub use self::prefetch::{format_table, prefetch};

/// Result of checking the local cache and bundled defaults before a live network lookup.
#[derive(Debug, PartialEq, Eq)]
enum CacheLookup {
    Hit(Stream),
    Negative,
    Miss,
}

/// The streams looked up: local cache, then bundled defaults, then live lookup.
pub struct Directory {
    path: Option<PathBuf>,
    defaults: HashMap<String, Stream>,
    known: HashMap<String, Known>,
    agent: ureq::Agent,
}

impl Directory {
    /// The directory backed by `defaults`, with an optional local cache file at `path`.
    pub fn with_defaults(path: Option<PathBuf>, defaults: HashMap<String, Stream>) -> Self {
        let text =
            path.as_deref().and_then(|path| std::fs::read_to_string(path).ok()).unwrap_or_default();
        let known = text.lines().filter_map(parse_cached).collect();
        Directory { path, defaults, known, agent: agent() }
    }

    /// Checks local cache, then bundled defaults, without performing network I/O.
    fn lookup_cached(&self, programme: &str) -> CacheLookup {
        match self.known.get(programme) {
            Some(Known::Stream(stream)) => CacheLookup::Hit(stream.clone()),
            Some(Known::Nothing(when)) if when.elapsed().is_ok_and(|age| age < NOTHING_KEPT) => {
                CacheLookup::Negative
            }
            Some(Known::Forgotten { url }) => match self.defaults.get(programme) {
                // Only bypass the bundled default while its URL is still the forgotten one,
                // so a refreshed bundle with a new URL heals itself automatically.
                Some(stream) if stream.url != *url => CacheLookup::Hit(stream.clone()),
                _ => CacheLookup::Miss,
            },
            // Absent or expired negative entry: try the bundled default (which may have been
            // added in a newer bundle), else go live.
            Some(Known::Nothing(_)) | None => match self.defaults.get(programme) {
                Some(stream) => CacheLookup::Hit(stream.clone()),
                None => CacheLookup::Miss,
            },
        }
    }

    /// Records the result of a live lookup in `self.known` without shadowing future bundle
    /// updates or clearing a `Forgotten` tombstone unless a different live URL was found.
    /// Returns `true` if `self.known` changed and needs saving.
    fn record_live(&mut self, programme: &str, found: Option<&Stream>) -> bool {
        if let Some(Known::Forgotten { url }) = self.known.get(programme)
            && self.defaults.get(programme).is_some_and(|d| d.url == *url)
            && found.is_none_or(|stream| stream.url == *url)
        {
            return false;
        }
        match found {
            Some(stream) if self.defaults.get(programme).is_some_and(|d| d.url == stream.url) => {
                self.known.remove(programme).is_some()
            }
            Some(stream) => {
                let entry = Known::Stream(stream.clone());
                let changed = self.known.get(programme) != Some(&entry);
                if changed {
                    self.known.insert(programme.to_owned(), entry);
                }
                changed
            }
            None => {
                self.known.insert(programme.to_owned(), Known::Nothing(SystemTime::now()));
                true
            }
        }
    }

    /// The stream of `programme`: local cache, then bundled defaults, else looked up live
    /// (and saved to the local cache).
    pub fn stream(&mut self, programme: &str) -> Result<Option<Stream>, LookupError> {
        match self.lookup_cached(programme) {
            CacheLookup::Hit(stream) => return Ok(Some(stream)),
            CacheLookup::Negative => return Ok(None),
            CacheLookup::Miss => {}
        }
        let found = choose(programme, &search(&self.agent, programme)?);
        if self.record_live(programme, found.as_ref())
            && let Err(err) = self.save()
        {
            // Keep playing the resolved live stream even if the local cache cannot be written.
            log::warn!("radio: {err}");
        }
        Ok(found)
    }

    /// Forgets what is known of `programme`'s stream (it keeps failing): drops a failing local
    /// override first (so a healthy bundled default can be tried), or records which bundled URL
    /// failed so a refreshed bundle heals itself automatically.
    pub fn forget(&mut self, programme: &str) -> Result<(), LookupError> {
        match (self.known.get(programme), self.defaults.get(programme)) {
            (Some(Known::Stream(cached)), Some(default)) if cached.url != default.url => {
                self.known.remove(programme);
                self.save()?;
            }
            (_, Some(default)) => {
                let entry = Known::Forgotten { url: default.url.clone() };
                if self.known.get(programme) != Some(&entry) {
                    self.known.insert(programme.to_owned(), entry);
                    self.save()?;
                }
            }
            (Some(_), None) => {
                self.known.remove(programme);
                self.save()?;
            }
            (None, None) => {}
        }
        Ok(())
    }

    fn save(&self) -> Result<(), LookupError> {
        let Some(path) = &self.path else { return Ok(()) };
        let mut names: Vec<&String> = self.known.keys().collect();
        names.sort();
        let mut lines = String::new();
        for name in names {
            match &self.known[name] {
                Known::Stream(stream) => write_stream_row(&mut lines, name, stream),
                Known::Nothing(when) => {
                    let unix = when.duration_since(UNIX_EPOCH).unwrap_or_default().as_secs();
                    let _ = writeln!(lines, "{}\t-\t{unix}", clean_field(name));
                }
                Known::Forgotten { url } => {
                    let _ = writeln!(lines, "{}\t!\t{}", clean_field(name), clean_field(url));
                }
            }
        }
        let error = |source| LookupError::Cache { path: path.clone(), source };
        if let Some(parent) = path.parent().filter(|parent| !parent.as_os_str().is_empty()) {
            std::fs::create_dir_all(parent).map_err(error)?;
        }
        let mut tmp = path.as_os_str().to_owned();
        tmp.push(format!(".{}.tmp", std::process::id()));
        let tmp = PathBuf::from(tmp);
        let written = std::fs::write(&tmp, lines).and_then(|()| std::fs::rename(&tmp, path));
        if let Err(err) = written {
            let _ = std::fs::remove_file(&tmp);
            return Err(error(err));
        }
        Ok(())
    }
}

fn clean_field(text: &str) -> String {
    text.replace(['\t', '\n', '\r'], " ")
}

fn write_stream_row(out: &mut String, name: &str, stream: &Stream) {
    let _ = writeln!(
        out,
        "{}\t{}\t{}\t{}",
        clean_field(name),
        clean_field(&stream.url),
        stream.codec.name(),
        stream.bitrate
    );
}

/// A line of a stream table or cache file.
fn parse_cached(line: &str) -> Option<(String, Known)> {
    if line.starts_with('#') || line.trim().is_empty() {
        return None;
    }
    let fields: Vec<&str> = line.split('\t').collect();
    match fields[..] {
        [name, "-", unix] if !name.is_empty() => {
            let when = UNIX_EPOCH.checked_add(Duration::from_secs(unix.parse().ok()?))?;
            Some((name.to_owned(), Known::Nothing(when)))
        }
        [name, "!", url] if !name.is_empty() && is_http_url(url) => {
            Some((name.to_owned(), Known::Forgotten { url: url.to_owned() }))
        }
        [name, url, codec, bitrate] if !name.is_empty() && is_http_url(url) => Some((
            name.to_owned(),
            Known::Stream(Stream {
                url: url.to_owned(),
                codec: Codec::of(codec)?,
                bitrate: bitrate.parse().ok()?,
            }),
        )),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entry(name: &str, url: &str, codec: &str, votes: u32) -> Entry {
        Entry {
            name: name.into(),
            url: url.into(),
            codec: codec.into(),
            bitrate: 128,
            country: "DE".into(),
            votes,
            working: true,
            ..Entry::default()
        }
    }

    #[test]
    fn the_broadcaster_s_own_stream_wins() {
        let entries = [
            entry("NDR 90,3", "http://aggregator.example/ndr903.mp3", "MP3", 5000),
            entry(
                "NDR 90.3",
                "https://icecast.ndr.de/ndr/ndr903/hamburg/mp3/128/stream.mp3",
                "MP3",
                10,
            ),
            entry("NDR 90,3 Hamburg", "https://icecast.ndr.de/other.mp3", "MP3", 9000),
            entry(
                "NDR 90,3",
                "https://icecast.ndr.de/ndr/ndr903/hamburg/aac/stream.aac",
                "AAC+",
                99_999,
            ),
        ];
        let stream = choose("NDR 90,3", &entries).unwrap();
        assert_eq!(stream.url, "https://icecast.ndr.de/ndr/ndr903/hamburg/mp3/128/stream.mp3");
        assert_eq!((stream.codec, stream.bitrate), (Codec::Mp3, 128));
    }

    #[test]
    fn only_playable_streams_of_the_programme_are_taken() {
        let broken =
            Entry { working: false, ..entry("Radio X", "http://radiox.example/a", "MP3", 1) };
        let playlist =
            Entry { hls: true, ..entry("Radio X", "http://radiox.example/b.m3u8", "MP3", 1) };
        let other = entry("Radio XY", "http://radioxy.example/c", "MP3", 1);
        let video = entry("Radio X", "http://radiox.example/d", "OGG", 1);
        assert_eq!(choose("Radio X", &[broken, playlist, other, video]), None);
        let aac = entry("radio x", "http://radiox.example/e", "AAC", 1);
        assert_eq!(choose("Radio X", &[aac]).unwrap().codec, Codec::Aac);
        assert_eq!(choose("Anything", &[]), None);
    }

    #[test]
    fn the_cache_answers_and_forgets() {
        let dir =
            std::env::temp_dir().join(format!("nac-broadcast-streams-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("streams.tsv");
        let now = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_secs();
        let cache =
            format!("NDR 2\thttps://icecast.ndr.de/ndr2.mp3\tMP3\t128\nNothing FM\t-\t{now}\n");
        std::fs::write(&path, cache).unwrap();
        let mut directory = Directory::with_defaults(Some(path.clone()), HashMap::new());
        let stream = directory.stream("NDR 2").unwrap().unwrap();
        assert_eq!(
            stream.url, "https://icecast.ndr.de/ndr2.mp3",
            "from the cache, not the network"
        );
        assert_eq!(directory.stream("Nothing FM").unwrap(), None, "lately found to have none");
        directory.forget("NDR 2").unwrap();
        let saved = std::fs::read_to_string(&path).unwrap();
        assert!(!saved.contains("NDR 2") && saved.contains("Nothing FM"), "{saved}");
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn names_hosts_and_cache_lines() {
        assert_eq!(normalised("N-JOY"), normalised("N-Joy"));
        assert_eq!(words(&tokens("NDR 90,3")), ["ndr"]);
        assert_eq!(host("https://icecast.ndr.de:8000/x?y"), "icecast.ndr.de");
        let line = "NDR 2\thttps://icecast.ndr.de/ndr/ndr2/hamburg/mp3/128/stream.mp3\tMP3\t128";
        let (name, known) = parse_cached(line).unwrap();
        let Known::Stream(stream) = known else { panic!("{known:?}") };
        assert_eq!((name.as_str(), stream.codec), ("NDR 2", Codec::Mp3));
        let nothing = Known::Nothing(UNIX_EPOCH + Duration::from_secs(1_797_544_800));
        assert_eq!(parse_cached("Nothing\t-\t1797544800"), Some(("Nothing".into(), nothing)));
        assert_eq!(parse_cached("Nothing\t-"), None, "an old cache's line is looked up again");
        assert_eq!(
            parse_cached(&format!("Overflow\t-\t{}", u64::MAX)),
            None,
            "overflowing timestamps are rejected without panicking"
        );
        assert_eq!(parse_cached("broken"), None);
        let json: Value = serde_json::from_str(
            r#"{"name":" NDR 2 ","url":"http://a","url_resolved":"https://b","codec":"MP3","bitrate":128,"countrycode":"DE","votes":3,"lastcheckok":1,"hls":0}"#,
        )
        .unwrap();
        let entry = Entry::from_json(&json).unwrap();
        assert_eq!(
            (entry.name.as_str(), entry.url.as_str(), entry.working),
            ("NDR 2", "https://b", true)
        );
    }

    #[test]
    fn punctuation_only_names_do_not_match_any_station() {
        let entries = [entry("NDR 2", "https://icecast.ndr.de/ndr2.mp3", "MP3", 500)];
        for placeholder in ["", "-", "?", "–", "..."] {
            assert_eq!(choose(placeholder, &entries), None, "{placeholder:?}");
        }
    }

    #[test]
    fn umlaut_names_stay_distinct_from_plain_digits() {
        let entries = [
            entry("1Live", "https://wdr.example/1live.mp3", "MP3", 5000),
            entry("104.6 RTL", "https://rtl.example/1046.mp3", "MP3", 4000),
            entry("3FM", "https://npo.example/3fm.mp3", "MP3", 3000),
        ];
        assert_eq!(choose("Ö1", &entries), None);
        assert_eq!(choose("Ö3", &entries), None);

        let austrian = [
            entry("1Live", "https://wdr.example/1live.mp3", "MP3", 5000),
            entry("Ö1", "https://orf.example/oe1.mp3", "MP3", 200),
            entry("Hitradio Ö3", "https://orf.example/oe3.mp3", "MP3", 300),
            entry("ö3", "https://orf.example/oe3-short.mp3", "MP3", 100),
        ];
        assert_eq!(choose("Ö1", &austrian).unwrap().url, "https://orf.example/oe1.mp3");
        assert_eq!(choose("Ö3", &austrian).unwrap().url, "https://orf.example/oe3-short.mp3");
    }

    #[test]
    fn playlists_tokens_and_referral_tags_are_handled() {
        let entries = [
            entry("Power Radio", "http://stream.power-radio.de:8020/listen.pls", "MP3", 500),
            entry("Power Radio", "http://stream.power-radio.de:8020/play.m3u", "MP3", 400),
            entry("Power Radio", "http://stream.power-radio.de:8020/live.asx?x=1", "MP3", 300),
            entry("Power Radio", "https://stream.power-radio.de/live.mp3?a=1&amp;b=2", "MP3", 200),
            entry("Power Radio", "https://", "MP3", 200),
            entry("Power Radio", "https://clean.example/power.mp3?aggregator=web", "MP3", 1),
        ];
        assert_eq!(choose("Power Radio", &entries).unwrap().url, "https://clean.example/power.mp3");

        // Tokenised URLs are ineligible even when they are the only entry.
        for bad_url in [
            "https://cdn.example/s?token=abc&sid=123",
            "https://cdn.example/s?listenerid=abc&aw_0_1st.skey=1722167636",
            "https://cdn.example/s?_art=dj0yJmlwPTEuMi4zLjQ=",
            "https://cdn.example/s?sABC=6553rs55",
            "https://cdn.example/s?listen=webGJmqBU59",
            "https://cdn.example/s?_i=5b8169cb",
            "https://cdn.example/s?metaid=1781426",
        ] {
            let only = [entry("Token FM", bad_url, "MP3", 500)];
            assert_eq!(choose("Token FM", &only), None, "{bad_url}");
        }

        // Harmless referral, AdsWizz (`aw_0_*`) and cache-buster params are stripped while
        // preserving other query parameters.
        assert_eq!(
            strip_dropped_params(
                "https://example.org/s?aggregator=web&ref=hp&referer=x&dist=rb&origine=mt&ar-distributor=f0b7&cb=1&___cb=916093692&nocache=984545&aw_0_req.gdpr=true&aw_0_1st.playerId=x&1728424471708"
            ),
            "https://example.org/s"
        );
        assert_eq!(
            strip_dropped_params("https://example.org/s?platform=website&=&aggregator=web"),
            "https://example.org/s?platform=website"
        );
        // HTTPS on plaintext port 80 is rejected.
        assert_eq!(
            choose(
                "NPO Radio 4",
                &[entry("NPO Radio 4", "https://icecast.omroep.nl:80/radio4.mp3", "MP3", 100)]
            ),
            None
        );
    }

    #[test]
    fn bundled_defaults_sit_between_local_cache_and_live_lookup() {
        let dir =
            std::env::temp_dir().join(format!("nac-broadcast-defaults-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("streams.tsv");
        let mut defaults = parse_table(
            "# Source: radio-browser.info\n\n\
             NDR 2\thttps://bundled.example/ndr2.mp3\tMP3\t128\n\
             WDR 2\thttps://bundled.example/wdr2.mp3\tMP3\t128\n\
             Expired FM\thttps://bundled.example/expired.mp3\tMP3\t128\n",
        );
        assert_eq!(defaults.len(), 3);

        // Local cache overrides bundled entries; a fresh negative shadows the default; an expired
        // negative heals to the bundled default (which may have been added in a newer bundle).
        let now = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_secs();
        std::fs::write(
            &path,
            format!(
                "NDR 2\thttps://local.example/ndr2.mp3\tMP3\t192\n\
                 Dead FM\t-\t{now}\n\
                 Expired FM\t-\t1\n\
                 Expired Missing\t-\t1\n"
            ),
        )
        .unwrap();
        defaults.insert(
            "Dead FM".to_owned(),
            Stream {
                url: "https://bundled.example/dead.mp3".into(),
                codec: Codec::Mp3,
                bitrate: 128,
            },
        );
        let mut directory = Directory::with_defaults(Some(path.clone()), defaults.clone());
        assert_eq!(
            directory.stream("NDR 2").unwrap().unwrap().url,
            "https://local.example/ndr2.mp3"
        );
        assert_eq!(directory.stream("Dead FM").unwrap(), None);
        assert_eq!(
            directory.lookup_cached("Expired FM"),
            CacheLookup::Hit(Stream {
                url: "https://bundled.example/expired.mp3".into(),
                codec: Codec::Mp3,
                bitrate: 128,
            })
        );
        assert_eq!(directory.lookup_cached("Expired Missing"), CacheLookup::Miss);
        assert_eq!(
            directory.stream("WDR 2").unwrap().unwrap().url,
            "https://bundled.example/wdr2.mp3"
        );
        let saved = std::fs::read_to_string(&path).unwrap();
        assert!(!saved.contains("WDR 2"), "bundled hits do not bloat the local cache: {saved}");

        // Forgetting a failing local override drops it so the healthy bundled default is tried
        // next (instead of tombstoning the untried default).
        directory.forget("NDR 2").unwrap();
        assert_eq!(
            directory.lookup_cached("NDR 2"),
            CacheLookup::Hit(Stream {
                url: "https://bundled.example/ndr2.mp3".into(),
                codec: Codec::Mp3,
                bitrate: 128,
            })
        );

        // Malformed / non-http(s) URLs are rejected by parse_table.
        assert!(parse_table("Bad\thttpnoturl\tMP3\t128\n").is_empty());
        assert!(parse_table("Bad\thttps://\tMP3\t128\n").is_empty());
        assert!(parse_table("Bad\thttps://a.example/x?a=1&amp;b=2\tMP3\t128\n").is_empty());

        // Forgetting a bundled station persists `name\t!\t<url>`, bypassing that URL across reload
        // while healing automatically if a refreshed bundle supplies a new URL.
        directory.forget("WDR 2").unwrap();
        assert_eq!(directory.lookup_cached("WDR 2"), CacheLookup::Miss);
        let cache_text = std::fs::read_to_string(&path).unwrap();
        assert!(cache_text.contains("WDR 2\t!\thttps://bundled.example/wdr2.mp3"), "{cache_text}");
        let reloaded = Directory::with_defaults(Some(path.clone()), defaults.clone());
        assert_eq!(reloaded.lookup_cached("WDR 2"), CacheLookup::Miss);

        // A `Forgotten` tombstone stays in place (without dirtying the cache) when live lookup
        // finds nothing (so the dead bundled URL does not return weekly) or returns that same dead
        // URL, and is replaced only when live lookup finds a different working URL.
        let dead_wdr = defaults["WDR 2"].clone();
        assert!(!directory.record_live("WDR 2", None));
        assert_eq!(
            directory.known.get("WDR 2"),
            Some(&Known::Forgotten { url: dead_wdr.url.clone() })
        );
        assert!(!directory.record_live("WDR 2", Some(&dead_wdr)));
        assert_eq!(
            directory.known.get("WDR 2"),
            Some(&Known::Forgotten { url: dead_wdr.url.clone() })
        );
        let replacement = Stream {
            url: "https://live.example/wdr2-new.mp3".into(),
            codec: Codec::Mp3,
            bitrate: 128,
        };
        assert!(directory.record_live("WDR 2", Some(&replacement)));
        assert_eq!(directory.known.get("WDR 2"), Some(&Known::Stream(replacement)));

        // Without a tombstone, live lookup resolving to the bundled default itself does not
        // persist a redundant local `Stream` entry that would shadow future bundle upgrades.
        assert!(!directory.record_live("NDR 2", defaults.get("NDR 2")));
        assert!(!directory.known.contains_key("NDR 2"));

        let mut refreshed = defaults.clone();
        refreshed.insert(
            "WDR 2".to_owned(),
            Stream {
                url: "https://bundled.example/wdr2-v2.mp3".into(),
                codec: Codec::Mp3,
                bitrate: 128,
            },
        );
        let healed = Directory::with_defaults(Some(path.clone()), refreshed);
        assert_eq!(
            healed.lookup_cached("WDR 2"),
            CacheLookup::Hit(Stream {
                url: "https://bundled.example/wdr2-v2.mp3".into(),
                codec: Codec::Mp3,
                bitrate: 128,
            })
        );

        // Cache-less mode serves defaults and forgets without touching disk.
        let mut memory_only = Directory::with_defaults(None, defaults);
        assert_eq!(
            memory_only.stream("WDR 2").unwrap().unwrap().url,
            "https://bundled.example/wdr2.mp3"
        );
        memory_only.forget("WDR 2").unwrap();
        assert_eq!(memory_only.lookup_cached("WDR 2"), CacheLookup::Miss);

        // Saving sanitizes tabs and newlines in fields.
        let mut sanitize_dir = Directory::with_defaults(Some(path.clone()), HashMap::new());
        sanitize_dir.known.insert(
            "Odd\tName\n".to_owned(),
            Known::Stream(Stream {
                url: "https://example.org/a".into(),
                codec: Codec::Mp3,
                bitrate: 128,
            }),
        );
        sanitize_dir.save().unwrap();
        let raw = std::fs::read_to_string(&path).unwrap();
        assert!(raw.lines().any(|line| line.starts_with("Odd Name \thttps://example.org/a\t")));

        std::fs::remove_dir_all(dir).unwrap();
    }

    #[cfg(feature = "cli")]
    #[test]
    fn prefetch_falls_back_across_spacing_variants_and_refuses_partial_errors() {
        let mut queries = Vec::new();
        let found = self::prefetch::prefetch_with(
            ["-", "1 Live", "1Live", "N-JOY", "N-Joy"],
            |query| {
                queries.push(query.to_owned());
                match query {
                    "1 Live" => Ok(Vec::new()),
                    "1Live" => Ok(vec![entry("1LIVE", "https://wdr.example/1live.mp3", "MP3", 99)]),
                    "N-JOY" => Ok(vec![entry("N-JOY", "https://ndr.example/njoy.mp3", "MP3", 50)]),
                    _ => Ok(Vec::new()),
                }
            },
            |_| {},
        )
        .unwrap();
        assert_eq!(queries, ["1 Live", "1Live", "N-JOY"], "case-only variant queries once");
        assert_eq!(found["1 Live"].url, "https://wdr.example/1live.mp3");
        assert_eq!(found["1Live"].url, "https://wdr.example/1live.mp3");
        assert_eq!(found["N-JOY"].url, "https://ndr.example/njoy.mp3");
        assert_eq!(found["N-Joy"].url, "https://ndr.example/njoy.mp3");

        let partial = self::prefetch::prefetch_with(
            ["Good FM", "Broken FM"],
            |query| {
                if query == "Broken FM" {
                    Err(LookupError::Answer("mirror down".into()))
                } else {
                    Ok(vec![entry("Good FM", "https://good.example/s.mp3", "MP3", 10)])
                }
            },
            |_| {},
        );
        assert!(partial.is_err(), "partial scrape errors must fail closed");
    }

    #[cfg(feature = "cli")]
    #[test]
    fn formatted_stream_table_parses_back_cleanly() {
        let mut table = std::collections::BTreeMap::new();
        table.insert(
            "NDR 2".to_owned(),
            Stream {
                url: "https://icecast.ndr.de/ndr2.mp3".into(),
                codec: Codec::Mp3,
                bitrate: 128,
            },
        );
        let text = format_table(&table, "2026-12-19");
        assert!(text.contains("radio-browser.info"));
        assert!(text.contains("public domain"));
        assert!(text.contains("# Fetched 2026-12-19"));
        let parsed = parse_table(&text);
        assert_eq!(parsed.get("NDR 2"), table.get("NDR 2"));
    }
}
