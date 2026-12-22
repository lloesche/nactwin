//! Bundled default radio data: the FM transmitter catalogue and prefetched stream table.
//!
//! `data/transmitters/transmitters.tsv` is adapted from German Wikipedia articles under
//! CC BY-SA 4.0 (see `data/transmitters/LICENSE` and `data/transmitters/ATTRIBUTION.md`).
//! `data/streams.tsv` holds factual stream URLs prefetched from radio-browser.info's
//! public-domain directory (see `data/README.md`).

use std::collections::HashMap;

use crate::streams::{self, Stream};
use crate::transmitter::Catalogue;

/// The bundled FM transmitter catalogue (`data/transmitters/transmitters.tsv`).
pub const CATALOGUE_TSV: &str = include_str!("../data/transmitters/transmitters.tsv");

/// The bundled stream table (`data/streams.tsv`).
pub const STREAMS_TSV: &str = include_str!("../data/streams.tsv");

/// Parses the bundled FM transmitter catalogue.
pub fn catalogue() -> Catalogue {
    Catalogue::parse(CATALOGUE_TSV).expect("the bundled transmitter catalogue is valid (tested)")
}

/// Parses the bundled stream table.
pub fn streams() -> HashMap<String, Stream> {
    streams::parse_table(STREAMS_TSV)
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeSet;

    use super::*;

    const ATTRIBUTION_MD: &str = include_str!("../data/transmitters/ATTRIBUTION.md");
    const LICENSE_TXT: &str = include_str!("../data/transmitters/LICENSE");

    #[test]
    fn bundled_catalogue_parses_and_carries_cc_by_sa_header() {
        let catalogue = catalogue();
        assert!(
            catalogue.transmitters().len() > 1000,
            "expected > 1000 bundled transmitters, got {}",
            catalogue.transmitters().len()
        );
        let header = catalogue.source.join("\n");
        assert!(header.contains("CC BY-SA 4.0"), "missing CC BY-SA 4.0 header: {header}");
        assert!(
            !header.contains("for this machine's use only"),
            "stale local-only wording in header: {header}"
        );
        let tmc_stations: Vec<_> = catalogue.transmitters().iter().filter(|t| t.tmc).collect();
        assert!(
            tmc_stations.iter().any(|t| t.programme == "NDR 2")
                && tmc_stations.iter().any(|t| t.programme == "NDR 90,3")
                && tmc_stations.iter().any(|t| t.programme == "N-Joy")
                && tmc_stations.iter().any(|t| t.programme == "Deutschlandfunk"),
            "expected NDR programmes and Deutschlandfunk to carry TMC"
        );
        assert!(tmc_stations.iter().all(|t| t.pi.is_some()), "TMC flag requires RDS (a PI)");
        assert!(
            catalogue
                .transmitters()
                .iter()
                .filter(|t| t.programme == "Radio Hamburg")
                .all(|t| !t.tmc),
            "commercial stations should not carry the public-broadcaster TMC flag"
        );
    }

    #[test]
    fn bundled_attribution_and_license_cover_every_catalogue_site() {
        assert!(LICENSE_TXT.contains("Attribution-ShareAlike 4.0 International"));
        assert!(ATTRIBUTION_MD.contains("https://creativecommons.org/licenses/by-sa/4.0/"));
        assert!(ATTRIBUTION_MD.contains("**Changes made:**"));

        let catalogue = catalogue();
        #[cfg(feature = "cli")]
        assert_eq!(
            ATTRIBUTION_MD,
            crate::import::attribution_markdown(&catalogue),
            "ATTRIBUTION.md is out of sync with transmitters.tsv; refresh with `make radio-data`"
        );
        let sites: BTreeSet<&str> =
            catalogue.transmitters().iter().map(|t| t.site.as_str()).collect();
        for site in sites {
            let label = site.replace('[', "\\[").replace(']', "\\]");
            assert!(
                ATTRIBUTION_MD.contains(&format!("- [{label}](")),
                "ATTRIBUTION.md is missing source article {site:?}"
            );
        }
    }

    #[test]
    fn bundled_streams_parse_without_malformed_lines() {
        let data_lines = STREAMS_TSV
            .lines()
            .filter(|line| !line.starts_with('#') && !line.trim().is_empty())
            .count();
        let table = streams();
        assert!(!table.is_empty(), "bundled streams table must not be empty");
        assert_eq!(
            table.len(),
            data_lines,
            "every non-comment line in streams.tsv must be unique and parse cleanly"
        );
        let catalogue = catalogue();
        let programmes: BTreeSet<&str> =
            catalogue.transmitters().iter().map(|t| t.programme.as_str()).collect();
        for (name, stream) in &table {
            assert!(
                programmes.contains(name.as_str()),
                "streams.tsv entry {name:?} does not match any programme in transmitters.tsv"
            );
            assert!(
                !streams::is_playlist_url(&stream.url),
                "streams.tsv entry {name:?} points to a playlist: {}",
                stream.url
            );
            assert!(
                !streams::has_ephemeral_token(&stream.url),
                "streams.tsv entry {name:?} carries an ephemeral/session token: {}",
                stream.url
            );
            assert_eq!(
                streams::strip_dropped_params(&stream.url),
                stream.url,
                "streams.tsv entry {name:?} carries a droppable query tag: {}",
                stream.url
            );
        }
    }
}
