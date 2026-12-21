//! Deterministic Markdown renderer for verifying `docs/coding-reference.md` in tests.

use std::collections::BTreeMap;
use std::fmt::Write;

use super::{CodingGroup, CodingKeyInfo, all};

/// Opening marker around the generated tables in `docs/coding-reference.md`.
pub(super) const DOC_BEGIN_MARKER: &str = "<!-- BEGIN GENERATED CODING REFERENCE -->";
/// Closing marker around the generated tables in `docs/coding-reference.md`.
pub(super) const DOC_END_MARKER: &str = "<!-- END GENERATED CODING REFERENCE -->";

fn escape_cell(text: &str) -> String {
    text.replace('|', "\\|").replace('\n', " ")
}

/// Render the topic-grouped Markdown reference tables from [`all`].
pub(super) fn render_reference_tables() -> String {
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
                row.values.format(true),
                row.scope.as_str(),
                row.source.as_str(),
            );
        }
    }

    out
}
