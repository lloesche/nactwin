//! Deterministic Markdown renderer for verifying `docs/coding-reference.md` in tests.

use std::collections::BTreeMap;
use std::fmt::Write;

use super::{CodingGroup, CodingKeyInfo, ValueKind, all};

/// Opening marker around the generated tables in `docs/coding-reference.md`.
const DOC_BEGIN_MARKER: &str = "<!-- BEGIN GENERATED CODING REFERENCE -->";
/// Closing marker around the generated tables in `docs/coding-reference.md`.
const DOC_END_MARKER: &str = "<!-- END GENERATED CODING REFERENCE -->";

fn escape_cell(text: &str) -> String {
    text.replace('|', "\\|").replace('\n', " ")
}

/// Format a [`ValueKind`] as a Markdown table cell for `docs/coding-reference.md`.
fn format_values(kind: ValueKind) -> String {
    match kind {
        ValueKind::Bool => "`00` Off, `01` On".to_owned(),
        ValueKind::Enum(variants) => variants
            .iter()
            .map(|(code, label)| format!("`{code:02X}` {}", escape_cell(label)))
            .collect::<Vec<_>>()
            .join("; "),
        ValueKind::Unsigned("") => "Unsigned".to_owned(),
        ValueKind::Unsigned(unit) => format!("Unsigned ({})", escape_cell(unit)),
        ValueKind::Raw => "Raw hex".to_owned(),
        ValueKind::Ascii => "ASCII text".to_owned(),
        ValueKind::Blob => "Binary block".to_owned(),
    }
}

fn generated_span(doc: &str) -> (usize, usize) {
    let start = doc.find(DOC_BEGIN_MARKER).expect("docs/coding-reference.md missing BEGIN marker")
        + DOC_BEGIN_MARKER.len();
    let end = doc.find(DOC_END_MARKER).expect("docs/coding-reference.md missing END marker");
    assert!(start <= end, "coding-reference markers out of order");
    (start, end)
}

/// Extract the trimmed generated tables between [`DOC_BEGIN_MARKER`] and [`DOC_END_MARKER`].
fn extract_generated_section(doc: &str) -> &str {
    let (start, end) = generated_span(doc);
    doc[start..end].trim()
}

/// Replace the generated section between [`DOC_BEGIN_MARKER`] and [`DOC_END_MARKER`].
fn replace_generated_section(doc: &str, tables: &str) -> String {
    let (start, end) = generated_span(doc);
    format!("{}\n\n{}\n\n{}", &doc[..start], tables.trim(), &doc[end..])
}

/// Render the topic-grouped Markdown reference tables from [`all`].
fn render_reference_tables() -> String {
    let mut grouped: BTreeMap<CodingGroup, Vec<&CodingKeyInfo>> = BTreeMap::new();
    let mut total = 0usize;
    let mut in_car = 0usize;
    let mut in_sidebar = 0usize;
    for item in all() {
        grouped.entry(item.group).or_default().push(item);
        total += 1;
        if item.scope.in_car_coding() {
            in_car += 1;
        }
        if item.scope.in_sidebar() {
            in_sidebar += 1;
        }
    }

    let mut out = String::new();
    let _ = writeln!(
        out,
        "Catalog summary: **{total}** keys ({in_car} present in the reference car's secured \
         coding container, {in_sidebar} exposed as editable resources in the sidebar)."
    );

    for &group in CodingGroup::ALL {
        let Some(rows) = grouped.get_mut(&group) else {
            continue;
        };
        rows.sort_by(|a, b| a.id.cmp(&b.id).then_with(|| a.erg_name.cmp(b.erg_name)));
        let _ = writeln!(out, "\n### {} ({})\n", group.label_en(), rows.len());
        let _ = writeln!(out, "| ID | PSA | Resource | Name | Summary | Values | Scope | Source |");
        let _ = writeln!(out, "|---|---|---|---|---|---|---|---|");
        for row in rows.iter() {
            let psa = if row.psa_code.is_empty() {
                "-".to_owned()
            } else {
                format!("`{}`", row.psa_code)
            };
            let _ = writeln!(
                out,
                "| `0x{:04X}` | {psa} | `{}` | {} | {} | {} | {} | {} |",
                row.id,
                row.erg_name,
                escape_cell(row.name_en),
                escape_cell(row.summary),
                format_values(row.values),
                row.scope.as_str(),
                row.source.as_str(),
            );
        }
    }

    out
}

mod tests {
    use std::path::Path;

    use super::*;

    #[test]
    fn format_values_renders_markdown_cells_for_every_value_kind() {
        assert_eq!(format_values(ValueKind::Bool), "`00` Off, `01` On");
        assert_eq!(
            format_values(ValueKind::Enum(&[(0x01, "Citroen"), (0x02, "Peugeot | DS")])),
            "`01` Citroen; `02` Peugeot \\| DS"
        );
        assert_eq!(format_values(ValueKind::Unsigned("px")), "Unsigned (px)");
        assert_eq!(format_values(ValueKind::Unsigned("")), "Unsigned");
        assert_eq!(format_values(ValueKind::Raw), "Raw hex");
        assert_eq!(format_values(ValueKind::Ascii), "ASCII text");
        assert_eq!(format_values(ValueKind::Blob), "Binary block");
    }

    #[test]
    fn replace_generated_section_preserves_surrounding_text_and_markers() {
        let original =
            format!("# Header\n\n{DOC_BEGIN_MARKER}\n\nold body\n\n{DOC_END_MARKER}\nFooter\n");
        let updated = replace_generated_section(&original, "new body\n");
        assert_eq!(
            updated,
            format!("# Header\n\n{DOC_BEGIN_MARKER}\n\nnew body\n\n{DOC_END_MARKER}\nFooter\n")
        );
        assert_eq!(extract_generated_section(&updated), "new body");
        assert_eq!(replace_generated_section(&updated, "new body\n"), updated);
    }

    #[test]
    fn coding_reference_doc_matches_catalog() {
        let doc_path = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../docs/coding-reference.md");
        let raw_doc = std::fs::read_to_string(&doc_path)
            .unwrap_or_else(|e| panic!("failed to read {}: {e}", doc_path.display()));
        let doc = raw_doc.replace("\r\n", "\n");
        let expected = render_reference_tables();
        if std::env::var_os("UPDATE_CODING_REFERENCE")
            .is_some_and(|value| !value.is_empty() && value != "0")
        {
            let updated = replace_generated_section(&doc, &expected);
            if updated != raw_doc {
                std::fs::write(&doc_path, updated)
                    .unwrap_or_else(|e| panic!("failed to write {}: {e}", doc_path.display()));
            }
            return;
        }
        assert_eq!(
            extract_generated_section(&doc),
            expected.trim(),
            "docs/coding-reference.md is out of sync with crates/nac-image/src/factory/catalog \
             (run `UPDATE_CODING_REFERENCE=1 cargo test -p nac-image --features calibration coding_reference_doc_matches_catalog` to update)"
        );
    }
}
