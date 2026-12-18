//! Builds the transmitter catalogue from the German Wikipedia ([`crate::wikipedia`]).
//!
//! The importer walks category trees of transmitter sites ([`CATEGORIES`]: Germany and its
//! neighbours) through the MediaWiki API, fetches the articles' wikitext fifty at a time and
//! reads their transmitter tables. A few hundred requests, one after the other, as the API's
//! etiquette asks of a bulk reader.

use std::collections::{HashSet, VecDeque};
use std::time::{Duration, SystemTime};

use nac_gnss::fix::UtcTime;
use serde_json::Value;

use crate::http::{self, Timeouts};
use crate::transmitter::{Catalogue, Transmitter};
use crate::wikipedia;

/// The API of the German Wikipedia.
const API: &str = "https://de.wikipedia.org/w/api.php";
/// The category trees walked: transmitter sites in Germany and the countries around it, whose
/// stations reach into it.
pub const CATEGORIES: [&str; 10] = [
    "Sendeanlage in Deutschland",
    "Sendeanlage in Österreich",
    "Sendeanlage in der Schweiz",
    "Sendeanlage in Dänemark",
    "Sendeanlage in den Niederlanden",
    "Sendeanlage in Belgien",
    "Sendeanlage in Luxemburg",
    "Sendeanlage in Frankreich",
    "Sendeanlage in Polen",
    "Sendeanlage in Tschechien",
];
/// How deep below a root category the walk goes (states, then kinds of site).
const MAX_DEPTH: usize = 3;
/// Articles fetched per request (the API's limit).
const BATCH: usize = 50;

/// What went wrong importing.
#[derive(Debug, thiserror::Error)]
pub enum ImportError {
    #[error("asking Wikipedia: {0}")]
    Http(#[from] ureq::Error),
    #[error("Wikipedia's answer: {0}")]
    Answer(String),
}

/// The importer's HTTP agent.
pub fn agent() -> ureq::Agent {
    http::agent(Timeouts {
        connect: Duration::from_secs(10),
        response: Duration::from_secs(60),
        whole: Some(Duration::from_secs(120)),
    })
}

/// Imports the transmitters of the sites below `categories`, telling `progress` how it goes.
pub fn import(
    agent: &ureq::Agent,
    categories: &[&str],
    mut progress: impl FnMut(&str),
) -> Result<Catalogue, ImportError> {
    let articles = articles(agent, categories, &mut progress)?;
    progress(&format!("{} articles on transmitter sites", articles.len()));
    let mut transmitters: Vec<Transmitter> = Vec::new();
    for (done, batch) in articles.chunks(BATCH).enumerate() {
        for (title, text) in contents(agent, batch)? {
            transmitters.extend(wikipedia::transmitters(&title, &text));
        }
        progress(&format!(
            "read {} of {} articles: {} transmitters",
            (done * BATCH + batch.len()),
            articles.len(),
            transmitters.len()
        ));
    }
    // a site described twice (an article and its redirect) counts once
    let mut seen = HashSet::new();
    transmitters.retain(|t| seen.insert((t.khz, t.position.to_string(), t.programme.clone())));
    transmitters.sort_by(|a, b| a.khz.cmp(&b.khz).then(a.site.cmp(&b.site)));
    let date = UtcTime::from_system(SystemTime::now());
    let source = vec![
        "Transmitters from the German Wikipedia's articles on transmitter sites".to_owned(),
        "(https://de.wikipedia.org), text licensed CC BY-SA 4.0; for this machine's use only."
            .to_owned(),
        format!("Categories: {}", categories.join(", ")),
        format!("Imported {:04}-{:02}-{:02}", date.year, date.month, date.day),
    ];
    Ok(Catalogue::new(transmitters, source))
}

/// The articles below `roots`, walking subcategories breadth-first.
fn articles(
    agent: &ureq::Agent,
    roots: &[&str],
    progress: &mut impl FnMut(&str),
) -> Result<Vec<String>, ImportError> {
    let mut queue: VecDeque<(String, usize)> =
        roots.iter().map(|root| (format!("Kategorie:{root}"), 0)).collect();
    let mut seen: HashSet<String> = queue.iter().map(|(c, _)| c.clone()).collect();
    let mut articles = Vec::new();
    let mut known = HashSet::new();
    while let Some((category, depth)) = queue.pop_front() {
        progress(&format!("category {category}"));
        let mut next: Option<String> = None;
        loop {
            let mut parameters = vec![
                ("list", "categorymembers"),
                ("cmtitle", category.as_str()),
                ("cmtype", "page|subcat"),
                ("cmlimit", "500"),
            ];
            if let Some(token) = &next {
                parameters.push(("cmcontinue", token));
            }
            let answer = query(agent, &parameters)?;
            for member in answer["query"]["categorymembers"].as_array().into_iter().flatten() {
                let (Some(title), Some(namespace)) =
                    (member["title"].as_str(), member["ns"].as_u64())
                else {
                    continue;
                };
                match namespace {
                    0 if known.insert(title.to_owned()) => articles.push(title.to_owned()),
                    14 if depth < MAX_DEPTH && seen.insert(title.to_owned()) => {
                        queue.push_back((title.to_owned(), depth + 1));
                    }
                    _ => {}
                }
            }
            next = answer["continue"]["cmcontinue"].as_str().map(str::to_owned);
            if next.is_none() {
                break;
            }
        }
    }
    Ok(articles)
}

/// The wikitext of `titles` (redirects followed), by title.
fn contents(agent: &ureq::Agent, titles: &[String]) -> Result<Vec<(String, String)>, ImportError> {
    let titles = titles.join("|");
    let answer = query(
        agent,
        &[
            ("prop", "revisions"),
            ("rvprop", "content"),
            ("rvslots", "main"),
            ("redirects", "1"),
            ("titles", &titles),
        ],
    )?;
    let pages = answer["query"]["pages"].as_array().map(Vec::as_slice).unwrap_or_default();
    Ok(pages
        .iter()
        .filter_map(|page| {
            let title = page["title"].as_str()?;
            let text = page["revisions"][0]["slots"]["main"]["content"].as_str()?;
            Some((title.to_owned(), text.to_owned()))
        })
        .collect())
}

/// How often a request is tried while the servers are busy, how long to wait then, and the
/// pause between two requests.
const ATTEMPTS: usize = 8;
const BUSY_WAIT: Duration = Duration::from_secs(10);
const PAUSE: Duration = Duration::from_millis(500);

/// The answer to a query with `parameters` (JSON). The requests are paced; when the servers
/// ask a client to slow down (`429`, `503`, or their replicas lagging behind the `maxlag` the
/// request allows) it waits a while and asks again.
fn query(agent: &ureq::Agent, parameters: &[(&str, &str)]) -> Result<Value, ImportError> {
    for _ in 0..ATTEMPTS {
        std::thread::sleep(PAUSE);
        let request = agent
            .get(API)
            .query("action", "query")
            .query("format", "json")
            .query("formatversion", "2")
            .query("maxlag", "5")
            .query_pairs(parameters.iter().copied());
        let mut response = match request.call() {
            Ok(response) => response,
            Err(ureq::Error::StatusCode(429 | 503)) => {
                std::thread::sleep(BUSY_WAIT);
                continue;
            }
            Err(err) => return Err(err.into()),
        };
        let text = response.body_mut().with_config().limit(64 << 20).read_to_string()?;
        let value: Value =
            serde_json::from_str(&text).map_err(|err| ImportError::Answer(err.to_string()))?;
        match value.get("error") {
            None => return Ok(value),
            Some(error) if error["code"] == "maxlag" => std::thread::sleep(BUSY_WAIT),
            Some(error) => {
                let info = error["info"].as_str().unwrap_or("an error");
                return Err(ImportError::Answer(info.to_owned()));
            }
        }
    }
    Err(ImportError::Answer("the servers stayed busy".to_owned()))
}
