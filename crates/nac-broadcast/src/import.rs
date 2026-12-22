//! Builds the transmitter catalogue from the German Wikipedia ([`crate::wikipedia`]) and
//! generates its CC BY-SA 4.0 attribution.
//!
//! The importer walks category trees of transmitter sites ([`CATEGORIES`]: Germany and its
//! neighbours) through the MediaWiki API, fetches the articles' wikitext fifty at a time and
//! reads their transmitter tables. A few hundred requests, one after the other, as the API's
//! etiquette asks of a bulk reader.

use std::collections::{BTreeSet, HashSet, VecDeque};
use std::fmt::Write as _;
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
    #[error("Wikipedia's servers stayed busy")]
    Busy,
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
    for t in &mut transmitters {
        t.tmc = carries_tmc(t);
    }
    transmitters.sort_by(|a, b| a.khz.cmp(&b.khz).then(a.site.cmp(&b.site)));
    let date = UtcTime::from_system(SystemTime::now());
    let source = vec![
        "FM transmitters adapted from German Wikipedia articles on transmitter sites".to_owned(),
        "(https://de.wikipedia.org), licensed under CC BY-SA 4.0".to_owned(),
        "(https://creativecommons.org/licenses/by-sa/4.0/).".to_owned(),
        "Authors: see each article's revision history at https://de.wikipedia.org/wiki/<site>."
            .to_owned(),
        "Changes: coordinates, structure heights (90% estimated antenna height, 100 m default),"
            .to_owned(),
        "and FM transmitter tables extracted and normalised to TSV; non-FM, historical and"
            .to_owned(),
        "digital tables omitted; redirects resolved and duplicate entries removed.".to_owned(),
        format!("Categories: {}", categories.join(", ")),
        format!("Imported {:04}-{:02}-{:02}", date.year, date.month, date.day),
    ];
    Ok(Catalogue::new(transmitters, source))
}

/// Whether an imported transmitter carries RDS-TMC in the bundled catalogue: the RDS-bearing NDR
/// programmes and Deutschlandfunk, as the German Wikipedia's article "Traffic Message Channel"
/// lists them (NDR Kultur and Deutschlandfunk Kultur are not among them).
fn carries_tmc(transmitter: &Transmitter) -> bool {
    if transmitter.pi.is_none() {
        return false;
    }
    let name = transmitter.programme.trim();
    (name.starts_with("NDR") && name != "NDR Kultur")
        || name.eq_ignore_ascii_case("N-Joy")
        || matches!(
            name,
            "Deutschlandfunk" | "DLF" | "Deutschlandfunk (DLF)" | "Deutschlandfunk DLF"
        )
}

/// Canonical German Wikipedia article URL for `title`, percent-encoded for Markdown links.
pub fn wikipedia_url(title: &str) -> String {
    let mut url = String::from("https://de.wikipedia.org/wiki/");
    for byte in title.replace(' ', "_").bytes() {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'.' | b'_' | b'~' | b'/' | b':') {
            url.push(char::from(byte));
        } else {
            let _ = write!(url, "%{byte:02X}");
        }
    }
    url
}

/// Renders the CC BY-SA 4.0 `ATTRIBUTION.md` listing every contributing German Wikipedia article
/// in `catalogue`, the modifications made, and the licence references.
pub fn attribution_markdown(catalogue: &Catalogue) -> String {
    let sites: BTreeSet<&str> = catalogue.transmitters().iter().map(|t| t.site.as_str()).collect();
    let categories = catalogue.source.iter().find(|line| line.starts_with("Categories:"));
    let imported = catalogue.source.iter().find(|line| line.starts_with("Imported "));

    let mut out = String::new();
    out.push_str("# Attribution: FM Transmitter Catalogue\n\n");
    out.push_str(
        "`transmitters.tsv` is adapted from articles on transmitter sites in the German\n\
         Wikipedia ([de.wikipedia.org](https://de.wikipedia.org)) and is redistributed under\n\
         the [Creative Commons Attribution-ShareAlike 4.0 International\n\
         (CC BY-SA 4.0)](https://creativecommons.org/licenses/by-sa/4.0/) licence. The full\n\
         licence text sits next to this file in [`LICENSE`](LICENSE).\n\n",
    );
    out.push_str(
        "**Authors:** Contributors to the German Wikipedia. Per the Wikimedia Terms of Use, the\n\
         complete list of contributors for each source article is available in that article's\n\
         revision history at its linked URL below.\n\n",
    );
    out.push_str(
        "**Changes made:** Coordinates, structure heights (scaled to 90% as estimated antenna\n\
         height, clamped to 10–600 m, defaulting to 100 m when omitted), and FM transmitter\n\
         tables (87.5–108.0 MHz) were extracted from each article's wikitext and normalised\n\
         into tab-separated records. Non-FM, historical, planned and digital broadcast tables\n\
         were omitted, redirects were resolved, and duplicate transmitter entries were removed.\n\n",
    );
    if let Some(categories) = categories.and_then(|line| line.strip_prefix("Categories:")) {
        let _ = writeln!(out, "**Categories:** {}\n", categories.trim());
    }
    if let Some(imported) = imported.and_then(|line| line.strip_prefix("Imported ")) {
        let _ = writeln!(out, "**Imported:** {}\n", imported.trim());
    }
    let _ = writeln!(out, "## Source articles ({})\n", sites.len());
    for site in sites {
        let label = site.replace('[', "\\[").replace(']', "\\]");
        let _ = writeln!(out, "- [{label}]({})", wikipedia_url(site));
    }
    out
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
/// ask a client to slow down (`429`, `5xx`, transport errors, or their replicas lagging behind
/// the `maxlag` the request allows) it waits a while and asks again.
fn query(agent: &ureq::Agent, parameters: &[(&str, &str)]) -> Result<Value, ImportError> {
    std::thread::sleep(PAUSE);
    http::retry(
        ATTEMPTS,
        |_| BUSY_WAIT,
        |err| match err {
            ImportError::Busy => true,
            ImportError::Http(http_err) => http::is_transient(http_err),
            ImportError::Answer(_) => false,
        },
        || {
            let mut response = agent
                .get(API)
                .query("action", "query")
                .query("format", "json")
                .query("formatversion", "2")
                .query("maxlag", "5")
                .query_pairs(parameters.iter().copied())
                .call()?;
            let text = response.body_mut().with_config().limit(64 << 20).read_to_string()?;
            let value: Value =
                serde_json::from_str(&text).map_err(|err| ImportError::Answer(err.to_string()))?;
            match value.get("error") {
                None => Ok(value),
                Some(error) if error["code"] == "maxlag" => Err(ImportError::Busy),
                Some(error) => {
                    let info = error["info"].as_str().unwrap_or("an error");
                    Err(ImportError::Answer(info.to_owned()))
                }
            }
        },
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn carries_tmc_marks_the_listed_programmes_with_rds_only() {
        let base = crate::transmitter::tests::catalogue().transmitters()[0].clone();
        let make = |programme: &str, pi: Option<u16>| Transmitter {
            programme: programme.to_owned(),
            pi,
            ..base.clone()
        };
        assert!(carries_tmc(&make("NDR 2", Some(0xd582))));
        assert!(carries_tmc(&make("N-Joy", Some(0xd385))));
        assert!(carries_tmc(&make("Deutschlandfunk", Some(0xd210))));
        assert!(!carries_tmc(&make("Deutschlandfunk Kultur", Some(0xd220))));
        assert!(!carries_tmc(&make("NDR Kultur", Some(0xd383))));
        assert!(!carries_tmc(&make("NDR 2", None)), "TMC requires RDS PI");
        assert!(!carries_tmc(&make("Radio Hamburg", Some(0xd358))));
    }

    #[test]
    fn wikipedia_urls_encode_spaces_umlauts_and_parentheses() {
        assert_eq!(
            wikipedia_url("Sender Billwerder-Moorfleet"),
            "https://de.wikipedia.org/wiki/Sender_Billwerder-Moorfleet"
        );
        assert_eq!(
            wikipedia_url("Sender Hoyerswerda/Zeißig"),
            "https://de.wikipedia.org/wiki/Sender_Hoyerswerda/Zei%C3%9Fig"
        );
        assert_eq!(
            wikipedia_url("Sender Bad Mergentheim (Löffelstelzen)"),
            "https://de.wikipedia.org/wiki/Sender_Bad_Mergentheim_%28L%C3%B6ffelstelzen%29"
        );
    }

    #[test]
    fn attribution_lists_sorted_unique_sites_and_cc_by_sa_notice() {
        let catalogue = Catalogue::parse(
            "# Categories: Sendeanlage in Deutschland\n\
             # Imported 2026-12-19\n\
             90300\t53.519228\t10.102836\t280\t80\tH\tND\tD451\tNDR 90,3\tNDR 90,3\tSender [Z]\n\
             87600\t53.519228\t10.102836\t280\t80\tH\tND\tD582\tNDR 2\tNDR 2\tSender A (B)\n\
             89500\t53.519228\t10.102836\t280\t10\tH\tND\tD8E1\tNDR 1 SH\tNDR 1\tSender [Z]\n",
        )
        .unwrap();
        let md = attribution_markdown(&catalogue);
        assert!(md.contains("CC BY-SA 4.0"));
        assert!(md.contains("https://creativecommons.org/licenses/by-sa/4.0/"));
        assert!(md.contains("**Changes made:**"));
        assert!(md.contains("**Categories:** Sendeanlage in Deutschland"));
        assert!(md.contains("**Imported:** 2026-12-19"));
        assert!(md.contains("## Source articles (2)"));
        let a =
            md.find("- [Sender A (B)](https://de.wikipedia.org/wiki/Sender_A_%28B%29)").unwrap();
        let z =
            md.find("- [Sender \\[Z\\]](https://de.wikipedia.org/wiki/Sender_%5BZ%5D)").unwrap();
        assert!(a < z, "source articles should be sorted alphabetically");
    }
}
