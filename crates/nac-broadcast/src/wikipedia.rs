//! Transmitters from the German Wikipedia's articles on transmitter sites.
//!
//! The articles on German broadcasting sites (the category tree "Sendeanlage in Deutschland")
//! describe a site in an infobox (`Infobox Sendeanlage`: coordinates `NS`/`EW`, structure
//! height `S_HOCH_GES`) and list what it transmits in tables, one per service: for FM a row per
//! frequency with the programme, its RDS programme service name and identification, the
//! effective radiated power, the antenna pattern (`ND`, or `D (280°-40°)` for the main
//! directions of a directional one) and the polarisation. This module reads those tables out of
//! an article's wikitext: tables under headings about former, planned or digital services are
//! skipped, as are rows outside the FM band. Long and medium wave are left out: the articles'
//! tables of them list services that have ended (Germany's AM broadcasting closed down by the
//! 2010s, its neighbours' long wave by the early 2020s), mostly without saying so. The antenna height is taken
//! as nine tenths of the structure's height (the antennas sit near its top), 100 m where the
//! article doesn't say.
//!
//! The articles' text is licensed CC BY-SA 4.0: the importer records the licence and source in
//! the catalogue's header and writes `ATTRIBUTION.md` listing every contributing article.

use crate::geo::Position;
use crate::transmitter::{Pattern, Polarisation, Transmitter};

/// The band read (kHz): FM.
const FM_BAND: std::ops::RangeInclusive<u32> = 87_500..=108_000;
/// The antenna height where the article doesn't give the structure's (m).
const DEFAULT_HEIGHT: f32 = 100.0;
/// Headings over tables of services that aren't on air (lowercase).
const SKIPPED_HEADINGS: [&str; 11] = [
    "ehemal",
    "früher",
    "histor",
    "bis 19",
    "bis 20",
    "abgeschaltet",
    "eingestellt",
    "geplant",
    "dab",
    "dvb",
    "fernseh",
];

/// The transmitters of the site described by the article `title` (its wikitext).
pub fn transmitters(title: &str, wikitext: &str) -> Vec<Transmitter> {
    let Some(position) = position(wikitext) else { return Vec::new() };
    let height = parameter(wikitext, "S_HOCH_GES")
        .and_then(|text| number(&clean(&text)))
        .map_or(DEFAULT_HEIGHT, |height| (height * 0.9).clamp(10.0, 600.0) as f32);
    let site = Site { name: title, position, height };
    tables(wikitext)
        .filter(|table| {
            let heading = table.heading.to_lowercase();
            !SKIPPED_HEADINGS.iter().any(|skipped| heading.contains(skipped))
        })
        .flat_map(|table| site.read(&table.text))
        .collect()
}

/// Where the site is, and how high its antennas are.
struct Site<'a> {
    name: &'a str,
    position: Position,
    height: f32,
}

/// What a table's columns hold, by index.
#[derive(Default)]
struct Columns {
    frequency: Option<usize>,
    /// The frequency column's unit is kHz (else MHz).
    kilohertz: bool,
    programme: Option<usize>,
    ps: Option<usize>,
    pi: Option<usize>,
    erp: Option<usize>,
    /// The power column's unit is W (else kW).
    watts: bool,
    pattern: Option<usize>,
    polarisation: Option<usize>,
}

impl Columns {
    fn of(headers: &[String]) -> Self {
        let mut columns = Columns::default();
        for (index, header) in headers.iter().enumerate() {
            let header = header.to_lowercase();
            let slot = if header.contains("frequenz") {
                columns.kilohertz = header.contains("khz");
                &mut columns.frequency
            } else if header.contains("programm") {
                &mut columns.programme
            } else if header.contains("rds ps") || header == "ps" {
                &mut columns.ps
            } else if header.contains("rds pi") || header.contains("pi-code") || header == "pi" {
                &mut columns.pi
            } else if header.contains("erp") || header.contains("leistung") {
                columns.watts =
                    (header.contains("(w)") || header.contains("[w]")) && !header.contains("kw");
                &mut columns.erp
            } else if header.contains("diagramm") {
                &mut columns.pattern
            } else if header.contains("polarisation") {
                &mut columns.polarisation
            } else {
                continue;
            };
            slot.get_or_insert(index);
        }
        columns
    }
}

impl Site<'_> {
    /// The transmitters in one table, if it lists any.
    fn read(&self, table: &str) -> Vec<Transmitter> {
        let rows = rows(table);
        let Some((headers, data)) = rows.split_first() else { return Vec::new() };
        let headers: Vec<String> = headers.iter().map(|h| clean(h).replace('\n', " ")).collect();
        let columns = Columns::of(&headers);
        let (Some(frequency), Some(programme), Some(erp)) =
            (columns.frequency, columns.programme, columns.erp)
        else {
            return Vec::new();
        };
        data.iter()
            .filter_map(|row| {
                let cell =
                    |column: Option<usize>| column.and_then(|c| row.get(c)).map(|text| clean(text));
                let value = number(&first_line(&cell(Some(frequency))?))?;
                let khz = if columns.kilohertz { value } else { value * 1000.0 }.round() as u32;
                if !FM_BAND.contains(&khz) {
                    return None;
                }
                let erp = number(&first_line(&cell(Some(erp))?))?;
                let erp_kw = if columns.watts { erp / 1000.0 } else { erp } as f32;
                let name = first_line(&cell(Some(programme))?);
                if name.is_empty() || erp_kw <= 0.0 {
                    return None;
                }
                Some(Transmitter {
                    khz,
                    position: self.position,
                    height: self.height,
                    erp_kw,
                    polarisation: cell(columns.polarisation)
                        .map_or(Polarisation::Horizontal, |p| polarisation(&p)),
                    pattern: cell(columns.pattern)
                        .map_or(Pattern::Omnidirectional, |p| pattern(&p)),
                    pi: cell(columns.pi).and_then(|pi| programme_identification(&pi)),
                    ps: cell(columns.ps)
                        .map(|ps| service_name(&ps))
                        .filter(|ps| !ps.trim().is_empty()),
                    programme: name,
                    site: self.name.to_owned(),
                    tmc: false,
                })
            })
            .collect()
    }
}

/// A table's wikitext, and the heading it is under.
struct Table {
    heading: String,
    text: String,
}

/// The tables of an article (nested ones are part of the table around them).
fn tables(wikitext: &str) -> impl Iterator<Item = Table> {
    let mut tables = Vec::new();
    let mut heading = String::new();
    let mut current: Option<(String, usize)> = None;
    for line in wikitext.lines() {
        let trimmed = line.trim();
        if let Some((text, depth)) = &mut current {
            text.push_str(line);
            text.push('\n');
            if trimmed.starts_with("{|") {
                *depth += 1;
            } else if trimmed.starts_with("|}") {
                *depth -= 1;
                if *depth == 0 {
                    let (text, _) = current.take().unwrap_or_default();
                    tables.push(Table { heading: heading.clone(), text });
                }
            }
        } else if trimmed.starts_with("{|") {
            current = Some((format!("{line}\n"), 1));
        } else if trimmed.starts_with("==") && trimmed.ends_with("==") {
            heading = trimmed.trim_matches('=').trim().to_owned();
        }
    }
    tables.into_iter()
}

/// A table's rows: its cells' raw text, with cells spanning rows (`rowspan`) or columns
/// (`colspan`) repeated in each. The header row comes first.
fn rows(table: &str) -> Vec<Vec<String>> {
    // the cells of each row as written: header and data cells alike
    let mut written: Vec<Vec<String>> = vec![Vec::new()];
    for line in table.lines().skip(1) {
        let trimmed = line.trim_start();
        if trimmed.starts_with("|-") {
            written.push(Vec::new());
        } else if trimmed.starts_with("|}") || trimmed.starts_with("|+") {
            continue;
        } else if let Some(cells) = trimmed.strip_prefix('!') {
            let row = written.last_mut().expect("a row");
            row.extend(
                split_outside(cells, "!!").into_iter().flat_map(|c| split_outside(&c, "||")),
            );
        } else if let Some(cells) = trimmed.strip_prefix('|') {
            written.last_mut().expect("a row").extend(split_outside(cells, "||"));
        } else if let Some(last) = written.last_mut().and_then(|row| row.last_mut()) {
            // a cell going on over several lines
            last.push('\n');
            last.push_str(line);
        }
    }
    written.retain(|row| !row.is_empty());

    let mut rows = Vec::new();
    // per column: a value spanning further rows, and how many
    let mut spans: Vec<Option<(String, usize)>> = Vec::new();
    for cells in written {
        let mut row = Vec::new();
        let mut cells = cells.into_iter();
        loop {
            let column = row.len();
            if let Some(Some((value, left))) = spans.get_mut(column) {
                row.push(value.clone());
                *left -= 1;
                if *left == 0 {
                    spans[column] = None;
                }
                continue;
            }
            let Some(cell) = cells.next() else { break };
            let (attributes, value) = split_attributes(&cell);
            let span = |name| attribute(attributes, name).unwrap_or(1).clamp(1, 50);
            let (rowspan, colspan) = (span("rowspan"), span("colspan"));
            for _ in 0..colspan {
                if rowspan > 1 {
                    let column = row.len();
                    if spans.len() <= column {
                        spans.resize(column + 1, None);
                    }
                    spans[column] = Some((value.to_owned(), rowspan - 1));
                }
                row.push(value.to_owned());
            }
        }
        rows.push(row);
    }
    rows
}

/// Splits `text` at `separator` where it isn't inside a link or template.
fn split_outside(text: &str, separator: &str) -> Vec<String> {
    let mut parts = Vec::new();
    let mut depth = 0i32;
    let mut start = 0;
    let bytes = text.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        match &bytes[i..] {
            [b'[', b'[', ..] | [b'{', b'{', ..] => {
                depth += 1;
                i += 2;
            }
            [b']', b']', ..] | [b'}', b'}', ..] => {
                depth -= 1;
                i += 2;
            }
            rest if depth <= 0 && rest.starts_with(separator.as_bytes()) => {
                parts.push(text[start..i].to_owned());
                i += separator.len();
                start = i;
            }
            _ => i += 1,
        }
    }
    parts.push(text[start..].to_owned());
    parts
}

/// A cell's attributes (`align="right"`) and its content: the content is after the first `|`
/// outside links and templates, if what is before it reads as attributes.
fn split_attributes(cell: &str) -> (&str, &str) {
    let parts = split_outside(cell, "|");
    match parts.first() {
        Some(attributes)
            if parts.len() > 1 && attributes.contains('=') && !attributes.contains('<') =>
        {
            (&cell[..attributes.len()], &cell[attributes.len() + 1..])
        }
        _ => ("", cell),
    }
}

/// The number an attribute `name="n"` gives, if the attributes give it.
fn attribute(attributes: &str, name: &str) -> Option<usize> {
    let at = attributes.to_lowercase().find(name)? + name.len();
    let value = attributes[at..].trim_start().strip_prefix('=')?.trim_start();
    let digits: String =
        value.trim_start_matches(['"', '\'']).chars().take_while(char::is_ascii_digit).collect();
    digits.parse().ok()
}

/// The value of an infobox parameter `| name = value`.
fn parameter(wikitext: &str, name: &str) -> Option<String> {
    wikitext.lines().find_map(|line| {
        let (key, value) = line.trim().strip_prefix('|')?.split_once('=')?;
        (key.trim() == name).then(|| value.trim().to_owned()).filter(|value| !value.is_empty())
    })
}

/// The site's position: the infobox's `NS` and `EW`, else the first `{{Coordinate|…}}`.
fn position(wikitext: &str) -> Option<Position> {
    let from_infobox = || {
        Some(Position::new(
            degrees(&parameter(wikitext, "NS")?)?,
            degrees(&parameter(wikitext, "EW")?)?,
        ))
    };
    let from_template = || {
        let at = wikitext.find("{{Coordinate")?;
        let template = &wikitext[at..at + wikitext[at..].find("}}")?];
        let value = |name: &str| {
            template.split('|').find_map(|part| {
                let (key, value) = part.split_once('=')?;
                (key.trim() == name).then(|| value.trim().to_owned())
            })
        };
        Some(Position::new(degrees(&value("NS")?)?, degrees(&value("EW")?)?))
    };
    from_infobox().or_else(from_template).filter(Position::is_valid)
}

/// Degrees written as a decimal (`53.519228`) or in the coordinate templates' form
/// (`53/31/09.22/N`, west and south negative).
fn degrees(text: &str) -> Option<f64> {
    let text = text.trim();
    if !text.contains('/') {
        return text.parse().ok().filter(|d: &f64| d.is_finite());
    }
    let parts: Vec<&str> = text.split('/').map(str::trim).collect();
    let (numbers, hemisphere) = match parts.split_last() {
        Some((&hemisphere, numbers)) if hemisphere.parse::<f64>().is_err() => (numbers, hemisphere),
        _ => (&parts[..], "N"),
    };
    let mut value = 0.0;
    for (number, unit) in numbers.iter().zip([1.0, 60.0, 3600.0]) {
        value += number.parse::<f64>().ok()? / unit;
    }
    Some(if matches!(hemisphere, "S" | "W") { -value } else { value })
}

/// The first number in `text`, with a decimal comma or point (`6,3` → 6.3).
fn number(text: &str) -> Option<f64> {
    let start = text.find(|c: char| c.is_ascii_digit())?;
    let digits: String = text[start..]
        .chars()
        .take_while(|c| c.is_ascii_digit() || *c == ',' || *c == '.')
        .map(|c| if c == ',' { '.' } else { c })
        .collect();
    let digits = digits.trim_end_matches('.');
    // a thousands point (`1.000`) has three digits after it and another point or none
    digits.parse().ok().or_else(|| digits.replace('.', "").parse().ok())
}

/// The first line of a cleaned cell (others are notes or alternatives).
fn first_line(text: &str) -> String {
    text.lines().map(str::trim).find(|line| !line.is_empty()).unwrap_or_default().to_owned()
}

/// A programme identification: the first four hex digits standing alone (`D8E1 (regional)`).
fn programme_identification(text: &str) -> Option<u16> {
    text.split(|c: char| !c.is_ascii_alphanumeric())
        .find(|word| word.len() == 4 && word.chars().all(|c| c.is_ascii_hexdigit()))
        .and_then(|word| u16::from_str_radix(word, 16).ok())
}

/// A programme service name as written (`_NDR_2__`, spaces as underscores), eight characters.
fn service_name(text: &str) -> String {
    first_line(text).replace('_', " ").chars().take(8).collect()
}

fn polarisation(text: &str) -> Polarisation {
    let text = text.to_uppercase();
    match (text.contains('H'), text.contains('V')) {
        (true, true) => Polarisation::Mixed,
        (false, true) => Polarisation::Vertical,
        _ if text.contains('M') => Polarisation::Mixed,
        _ => Polarisation::Horizontal,
    }
}

/// `ND`, or `D (280°-40°, 100–130°)`: the sectors of a directional antenna.
fn pattern(text: &str) -> Pattern {
    let text: String = text.chars().map(|c| if matches!(c, '–' | '—') { '-' } else { c }).collect();
    if !text.trim_start().starts_with('D') {
        return Pattern::Omnidirectional;
    }
    let numbers = whole_numbers(&text);
    let sectors: Vec<(u16, u16)> = numbers
        .windows(2)
        .filter(|pair| text[pair[0].1.end..pair[1].1.start].replace(['°', ' '], "") == "-")
        .map(|pair| (pair[0].0, pair[1].0))
        .filter(|&(from, to)| from < 360 && to < 360)
        .collect();
    if sectors.is_empty() { Pattern::Omnidirectional } else { Pattern::Directional(sectors) }
}

/// The whole numbers in `text`, with where each is.
fn whole_numbers(text: &str) -> Vec<(u16, std::ops::Range<usize>)> {
    let mut found = Vec::new();
    let mut start = None;
    for (i, c) in text.char_indices().chain([(text.len(), ' ')]) {
        match (c.is_ascii_digit(), start) {
            (true, None) => start = Some(i),
            (false, Some(from)) => {
                if let Ok(value) = text[from..i].parse() {
                    found.push((value, from..i));
                }
                start = None;
            }
            _ => {}
        }
    }
    found
}

/// A cell's text without markup: references, comments, templates and tags removed, links
/// replaced by their text, line breaks as new lines.
fn clean(text: &str) -> String {
    let mut text = text.to_owned();
    text = remove_between(&text, "<!--", "-->");
    text = remove_references(&text);
    text = replace_case_insensitive(&text, &["<br />", "<br/>", "<br>", "<br >"], "\n");
    text = remove_templates(&text);
    text = links(&text);
    text = remove_between(&text, "<", ">");
    for (entity, replacement) in
        [("&nbsp;", " "), ("&ndash;", "–"), ("&shy;", ""), ("&amp;", "&"), ("'''", ""), ("''", "")]
    {
        text = text.replace(entity, replacement);
    }
    text.lines().map(str::trim).collect::<Vec<_>>().join("\n").trim().to_owned()
}

fn remove_between(text: &str, open: &str, close: &str) -> String {
    let mut out = String::new();
    let mut rest = text;
    while let Some(at) = rest.find(open) {
        out.push_str(&rest[..at]);
        match rest[at..].find(close) {
            Some(end) => rest = &rest[at + end + close.len()..],
            None => return out,
        }
    }
    out.push_str(rest);
    out
}

/// Removes `<ref …/>` and `<ref …>…</ref>`.
fn remove_references(text: &str) -> String {
    let mut out = String::new();
    let mut rest = text;
    while let Some(at) = rest.find("<ref") {
        out.push_str(&rest[..at]);
        let Some(tag_end) = rest[at..].find('>') else { return out };
        let tag = &rest[at..at + tag_end + 1];
        rest = &rest[at + tag_end + 1..];
        if !tag.ends_with("/>") {
            rest = rest.find("</ref>").map_or("", |end| &rest[end + "</ref>".len()..]);
        }
    }
    out.push_str(rest);
    out
}

fn replace_case_insensitive(text: &str, patterns: &[&str], replacement: &str) -> String {
    let mut text = text.to_owned();
    for pattern in patterns {
        let mut out = String::new();
        let mut rest = text.as_str();
        while let Some(at) = rest.to_lowercase().find(pattern) {
            out.push_str(&rest[..at]);
            out.push_str(replacement);
            rest = &rest[at + pattern.len()..];
        }
        out.push_str(rest);
        text = out;
    }
    text
}

/// Removes templates (`{{…}}`, nested ones too).
fn remove_templates(text: &str) -> String {
    let mut out = String::new();
    let mut depth = 0;
    let mut chars = text.char_indices().peekable();
    while let Some((_, c)) = chars.next() {
        match c {
            '{' if chars.peek().is_some_and(|&(_, next)| next == '{') => {
                chars.next();
                depth += 1;
            }
            '}' if depth > 0 && chars.peek().is_some_and(|&(_, next)| next == '}') => {
                chars.next();
                depth -= 1;
            }
            c if depth == 0 => out.push(c),
            _ => {}
        }
    }
    out
}

/// Replaces wiki links by their text (`[[Target|text]]` → text) and external ones too
/// (`[http://… text]` → text).
fn links(text: &str) -> String {
    let mut out = String::new();
    let mut rest = text;
    while let Some(at) = rest.find('[') {
        out.push_str(&rest[..at]);
        if rest[at..].starts_with("[[") {
            let Some(end) = rest[at..].find("]]") else { break };
            let inner = &rest[at + 2..at + end];
            out.push_str(inner.rsplit('|').next().unwrap_or(inner));
            rest = &rest[at + end + 2..];
        } else {
            let Some(end) = rest[at..].find(']') else { break };
            let inner = &rest[at + 1..at + end];
            out.push_str(inner.split_once(' ').map_or("", |(_, text)| text));
            rest = &rest[at + end + 1..];
        }
    }
    out.push_str(rest);
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A made-up article in the form of the real ones.
    const ARTICLE: &str = r#"{{Infobox Sendeanlage
| NAME       = Sender Musterberg
| S_HOCH_GES = 200/80
| NS         = 53.519228
| EW         = 10.102836
}}
Der '''Sender Musterberg''' ist eine Sendeanlage.

== Frequenzen und Programme ==
=== Analoges Radio (UKW) ===
{| class="wikitable sortable"
! [[Frequenz]]<br /><small>(MHz)</small>
! Programm
! [[Radio Data System#Programme Service Name (PS)|RDS PS]]
! [[Radio Data System#Program Identification (PI)|RDS PI]]
! Regionalisierung
! [[Effektive Strahlungsleistung|ERP]]<br /><small>(kW)</small>
! [[Antennendiagramm]]<br /><small>rund (ND)/gerichtet (D)</small>
! [[Polarisation (Antennen)|Polarisation]]
|-
| align="right" | 90,3
| align="center" | [[Muster Welle|Muster 90,3]]
| <span style="color: gray">'''MUST_903'''</span><ref name="dyn" group="A">Dynamisch</ref>
| align="center" | D451
| align="center" | –
| align="right" | 80
| align="center" | ND
| align="center" | H
|-
| align="right" | 89,5
| [[Muster Regional]]
| <span style="color: gray">'''REG_SH__'''</span>&nbsp;<br /><span>'''__REG___'''</span>
| D8E1 (regional),&nbsp;<br />D3E1
| rowspan="2" | Nord
| align="right" | 6,3<ref>{{Internetquelle |url=https://example.org |titel=x}}</ref>
| D (280°-40°, 100–130°)
| H/V
|-
| 92,3 || Muster Info || Info || D384 || 0,5 || ND || V
|}

=== Digitales Radio (DAB+) ===
{| class="wikitable"
! Frequenz (MHz) !! Programm !! ERP (kW)
|-
| 94,0 || DAB-Programm || 10
|}

== Ehemalige Mittelwelle ==
{| class="wikitable"
! Frequenz (kHz) !! Programm !! Leistung (kW)
|-
| 972 || Alte Welle || 100
|}

== Mittelwelle ==
{| class="wikitable"
! Frequenz (kHz) !! Programm !! Leistung (kW)
|-
| 1.575 || Kurze Welle || 1
|-
| 2.000 || Außerhalb || 1
|}

== Fernsehen ==
{| class="wikitable"
! Kanal !! Frequenz (MHz) !! Programme im Multiplex !! ERP (kW)
|-
| 21 || 474 || Fernsehen || 50
|}
"#;

    #[test]
    fn a_site_s_fm_transmitters_are_read() {
        let transmitters = transmitters("Sender Musterberg", ARTICLE);
        let summary: Vec<(u32, &str)> =
            transmitters.iter().map(|t| (t.khz, t.programme.as_str())).collect();
        assert_eq!(
            summary,
            [(90_300, "Muster 90,3"), (89_500, "Muster Regional"), (92_300, "Muster Info"),]
        );
        let [first, second, third] = &transmitters[..] else { panic!() };
        assert_eq!(first.position, Position::new(53.519228, 10.102836));
        assert_eq!((first.height, first.erp_kw), (180.0, 80.0));
        assert_eq!((first.pi, first.ps.as_deref()), (Some(0xd451), Some("MUST 903")));
        assert_eq!(first.site, "Sender Musterberg");
        assert_eq!((second.pi, second.ps.as_deref()), (Some(0xd8e1), Some("REG SH  ")));
        assert_eq!(second.erp_kw, 6.3);
        assert_eq!(second.pattern, Pattern::Directional(vec![(280, 40), (100, 130)]));
        assert_eq!(second.polarisation, Polarisation::Mixed);
        // the region spans two rows: the third row's cells stay in their columns
        assert_eq!(
            (third.pi, third.erp_kw, third.polarisation),
            (Some(0xd384), 0.5, Polarisation::Vertical)
        );
    }

    #[test]
    fn coordinates_in_either_form() {
        assert_eq!(degrees("53/31/09.22/N").map(|d| (d * 1e4).round()), Some(535_192.0));
        assert_eq!(degrees("10/6/10.21/W").map(|d| (d * 1e4).round()), Some(-101_028.0));
        assert_eq!(degrees("8.682"), Some(8.682));
        let template = "Text {{Coordinate|NS=53/31/09.22/N|EW=10/6/10.21/E|type=landmark}} more";
        assert!(position(template).is_some_and(|p| (p.longitude - 10.1028).abs() < 1e-3));
        assert_eq!(position("no coordinates"), None);
        assert!(
            transmitters("Nowhere", "{|\n! Frequenz !! Programm !! ERP\n|-\n| 90,3 || X || 1\n|}")
                .is_empty()
        );
    }

    #[test]
    fn cells_are_cleaned_of_markup() {
        assert_eq!(clean("[[Deutschlandfunk Kultur]]"), "Deutschlandfunk Kultur");
        assert_eq!(clean("6,3<ref>{{Internetquelle |url=x}}</ref>"), "6,3");
        assert_eq!(clean("a<ref name=\"x\" />b{{FNZ|1}}"), "ab");
        assert_eq!(clean("[http://example.org Example] &nbsp;x"), "Example  x");
        assert_eq!(first_line(&clean("D7E8 (regional),&nbsp;<br />D3E8")), "D7E8 (regional),");
        assert_eq!(number("0,05"), Some(0.05));
        assert_eq!(number("ca. 1.575 kHz"), Some(1.575));
        assert_eq!(programme_identification("D7E8 (regional), D3E8"), Some(0xd7e8));
        assert_eq!(programme_identification("–"), None);
        assert_eq!(service_name("Radio TEDDY HH"), "Radio TE");
        assert_eq!(
            pattern("D (70–110°, 140–300°, 340–10°)"),
            Pattern::Directional(vec![(70, 110), (140, 300), (340, 10)])
        );
        assert_eq!(pattern("ND"), Pattern::Omnidirectional);
    }
}
