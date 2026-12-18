//! The stations' live streams, found in radio-browser.info's public directory.
//!
//! A programme is looked up by its name; of the directory's entries with that name, the one
//! most likely the broadcaster's own stream in a format the player decodes wins ([`choose`]):
//! the name matching exactly, the stream served from the broadcaster's own domain (a word of
//! the name in its host, e.g. `ndr` in `icecast.ndr.de`), MP3 over AAC (HE-AAC and playlists
//! can't be played), Germany over elsewhere, then the listeners' votes. What was found, or that
//! nothing was, is kept in a cache file on the host ([`Directory`]), so a programme is looked
//! up once; that it has no stream only for [`NOTHING_KEPT`] (the directory grows), and a stream
//! that keeps failing is forgotten ([`Directory::forget`]) and looked up again.
//!
//! The cache file: one programme a line, tab-separated: its name, then the stream's URL, codec
//! and bitrate, or `-` and the time (Unix seconds) the directory had none.

use std::collections::HashMap;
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

/// A name for comparing: letters and digits, lowercase (`NDR 90,3` and `ndr 90.3` alike).
fn normalised(name: &str) -> String {
    name.chars().filter(char::is_ascii_alphanumeric).map(|c| c.to_ascii_lowercase()).collect()
}

/// A name's words and numbers, lowercase (`NDR 90,3 Hamburg`: ndr, 90, 3, hamburg).
fn tokens(name: &str) -> Vec<String> {
    name.split(|c: char| !c.is_ascii_alphanumeric())
        .filter(|token| !token.is_empty())
        .map(str::to_ascii_lowercase)
        .collect()
}

/// The words of a name that can stand for its broadcaster in a host name (`ndr`, `antenne`).
fn words(name: &str) -> Vec<String> {
    name.split(|c: char| !c.is_ascii_alphanumeric())
        .filter(|word| word.len() >= 3 && !word.chars().all(|c| c.is_ascii_digit()))
        .map(str::to_ascii_lowercase)
        .collect()
}

/// The host of a URL.
fn host(url: &str) -> &str {
    let rest = url.split_once("://").map_or(url, |(_, rest)| rest);
    rest.split(['/', ':', '?']).next().unwrap_or_default()
}

/// The entry most likely the broadcaster's own playable stream of `programme`, if any is.
pub fn choose(programme: &str, entries: &[Entry]) -> Option<Stream> {
    let wanted = normalised(programme);
    let broadcaster = words(programme);
    let score = |entry: &Entry| -> Option<f64> {
        let codec = Codec::of(&entry.codec)?;
        if !entry.working || entry.hls || !entry.url.starts_with("http") {
            return None;
        }
        let naming = if normalised(&entry.name) == wanted {
            100.0
        } else if tokens(&entry.name).starts_with(&tokens(programme)) {
            // the programme's name and more: a regional variant, a sister stream
            40.0
        } else {
            return None;
        };
        let own_host = broadcaster.iter().any(|word| host(&entry.url).contains(word.as_str()));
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
    Some(Stream { url: best.url.clone(), codec: Codec::of(&best.codec)?, bitrate: best.bitrate })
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
}

/// The streams looked up, kept in a cache file.
pub struct Directory {
    path: PathBuf,
    known: HashMap<String, Known>,
    agent: ureq::Agent,
}

impl Directory {
    /// The directory with the cache at `path` (read if it is there).
    pub fn open(path: PathBuf) -> Self {
        let text = std::fs::read_to_string(&path).unwrap_or_default();
        let known = text.lines().filter_map(parse_cached).collect();
        let agent = http::agent(Timeouts {
            connect: Duration::from_secs(10),
            response: Duration::from_secs(20),
            whole: Some(Duration::from_secs(30)),
        });
        Directory { path, known, agent }
    }

    /// The stream of `programme`: from the cache, else looked up (and cached).
    pub fn stream(&mut self, programme: &str) -> Result<Option<Stream>, LookupError> {
        match self.known.get(programme) {
            Some(Known::Stream(stream)) => return Ok(Some(stream.clone())),
            Some(Known::Nothing(when)) if when.elapsed().is_ok_and(|age| age < NOTHING_KEPT) => {
                return Ok(None);
            }
            _ => {}
        }
        let found = choose(programme, &self.search(programme)?);
        let known = found.clone().map_or_else(|| Known::Nothing(SystemTime::now()), Known::Stream);
        self.known.insert(programme.to_owned(), known);
        self.save()?;
        Ok(found)
    }

    /// Forgets what is known of `programme`'s stream (it keeps failing): the next
    /// [`stream`](Self::stream) looks it up again.
    pub fn forget(&mut self, programme: &str) -> Result<(), LookupError> {
        if self.known.remove(programme).is_some() {
            self.save()?;
        }
        Ok(())
    }

    /// The directory's entries named like `programme`.
    fn search(&self, programme: &str) -> Result<Vec<Entry>, LookupError> {
        let mut response = self
            .agent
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

    fn save(&self) -> Result<(), LookupError> {
        let mut names: Vec<&String> = self.known.keys().collect();
        names.sort();
        let lines: String = names
            .into_iter()
            .map(|name| match &self.known[name] {
                Known::Stream(stream) => {
                    format!("{name}\t{}\t{}\t{}\n", stream.url, stream.codec.name(), stream.bitrate)
                }
                Known::Nothing(when) => {
                    let unix = when.duration_since(UNIX_EPOCH).unwrap_or_default().as_secs();
                    format!("{name}\t-\t{unix}\n")
                }
            })
            .collect();
        let error = |source| LookupError::Cache { path: self.path.clone(), source };
        if let Some(parent) = self.path.parent() {
            std::fs::create_dir_all(parent).map_err(error)?;
        }
        std::fs::write(&self.path, lines).map_err(error)
    }
}

/// A line of the cache file.
fn parse_cached(line: &str) -> Option<(String, Known)> {
    let fields: Vec<&str> = line.split('\t').collect();
    let known = match fields[..] {
        [_, "-", unix] => Known::Nothing(UNIX_EPOCH + Duration::from_secs(unix.parse().ok()?)),
        [_, url, codec, bitrate] => Known::Stream(Stream {
            url: url.to_owned(),
            codec: Codec::of(codec)?,
            bitrate: bitrate.parse().ok()?,
        }),
        _ => return None,
    };
    Some((fields[0].to_owned(), known))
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
        let mut directory = Directory::open(path.clone());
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
        assert_eq!(words("NDR 90,3"), ["ndr"]);
        assert_eq!(host("https://icecast.ndr.de:8000/x?y"), "icecast.ndr.de");
        let line = "NDR 2\thttps://icecast.ndr.de/ndr/ndr2/hamburg/mp3/128/stream.mp3\tMP3\t128";
        let (name, known) = parse_cached(line).unwrap();
        let Known::Stream(stream) = known else { panic!("{known:?}") };
        assert_eq!((name.as_str(), stream.codec), ("NDR 2", Codec::Mp3));
        let nothing = Known::Nothing(UNIX_EPOCH + Duration::from_secs(1_797_544_800));
        assert_eq!(parse_cached("Nothing\t-\t1797544800"), Some(("Nothing".into(), nothing)));
        assert_eq!(parse_cached("Nothing\t-"), None, "an old cache's line is looked up again");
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
}
