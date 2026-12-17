//! The INI dialect of the media metadata: `[section]` headers, `key = value` pairs, `;` and `#`
//! comments, LF or CRLF line ends. Double quotes around a value are not part of it.

/// A `[section]` and its entries, in file order.
#[derive(Debug)]
pub(crate) struct Section<'a> {
    pub name: &'a str,
    pub entries: Vec<(&'a str, &'a str)>,
}

impl<'a> Section<'a> {
    /// The value of the first entry named `key`.
    pub fn get(&self, key: &str) -> Option<&'a str> {
        self.entries.iter().find(|(k, _)| *k == key).map(|&(_, v)| v)
    }
}

/// Parses `text` into its sections. Entries before the first header form a section named "".
pub(crate) fn parse(text: &str) -> Result<Vec<Section<'_>>, String> {
    let mut sections = vec![Section { name: "", entries: Vec::new() }];
    for (number, line) in text.lines().enumerate() {
        let line = line.trim();
        if line.is_empty() || line.starts_with([';', '#']) {
            continue;
        }
        if let Some(name) = line.strip_prefix('[').and_then(|l| l.strip_suffix(']')) {
            sections.push(Section { name, entries: Vec::new() });
        } else if let Some((key, value)) = line.split_once('=') {
            let value = value.trim();
            let value = value.strip_prefix('"').and_then(|v| v.strip_suffix('"')).unwrap_or(value);
            sections.last_mut().expect("never empty").entries.push((key.trim(), value));
        } else {
            return Err(format!("line {}: expected `[section]` or `key = value`", number + 1));
        }
    }
    if sections[0].entries.is_empty() {
        sections.remove(0);
    }
    Ok(sections)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sections_entries_comments_and_quotes() {
        let text =
            "top=1\r\n; comment\r\n[A]\r\nkey = value \r\n# other\r\nq=\"quoted\"\r\n\r\n[B]\r\n";
        let sections = parse(text).unwrap();
        let names: Vec<_> = sections.iter().map(|s| s.name).collect();
        assert_eq!(names, ["", "A", "B"]);
        assert_eq!(sections[0].get("top"), Some("1"));
        assert_eq!(sections[1].get("key"), Some("value"));
        assert_eq!(sections[1].get("q"), Some("quoted"));
        assert_eq!(sections[1].get("missing"), None);
        assert!(sections[2].entries.is_empty());
    }

    #[test]
    fn empty_value_and_no_leading_section() {
        let sections = parse("[S]\nempty=\n").unwrap();
        assert_eq!(sections.len(), 1);
        assert_eq!(sections[0].get("empty"), Some(""));
    }

    #[test]
    fn rejects_stray_lines() {
        assert_eq!(
            parse("[S]\nnot an entry\n").unwrap_err(),
            "line 2: expected `[section]` or `key = value`"
        );
    }
}
