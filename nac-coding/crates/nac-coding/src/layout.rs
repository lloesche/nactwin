//! Which settings the coding has and where: from the unit's own two tables.

use nac_coding_link::zones::{self, Zone};
use nac_coding_link::{Info, SUPPORTED_FIRMWARE};
use nac_image::factory::{CodingGroup, catalog};
use roxmltree::{Document, Node};

use crate::message::{Message, Result};
use crate::setting::{Field, Name, Setting};

/// All settings, by topic and then in the order of the zones.
#[derive(Clone, Debug)]
pub struct Layout {
    pub settings: Vec<Setting>,
}

impl Layout {
    /// Reads the unit's tables. Only a unit whose firmware is known gets a layout, and only if its
    /// table has the zones with the lengths that the coding service has.
    pub fn new(info: &Info) -> Result<Self> {
        if info.firmware != SUPPORTED_FIRMWARE {
            return Err(Message::new(format!(
                "the unit has firmware {}, and only {SUPPORTED_FIRMWARE} is known; nothing was \
                 changed",
                info.firmware
            )));
        }
        let parse = |table| {
            Document::parse(table)
                .map_err(|err| Message::new(format!("the unit's coding table is damaged: {err}")))
        };
        let (coding, resources) = (parse(&info.coding_table)?, parse(&info.resource_table)?);

        let mut settings: Vec<Setting> = Vec::new();
        for zone in zones::ALL {
            let group = zone_group(&coding, zone)?;
            let group_name = group.attribute("name").unwrap_or_default();
            let group_resources = child_named(resources.root_element(), "Datagroup", group_name);
            for function in descendants(group, "Function") {
                let function_name = function.attribute("name").unwrap_or_default();
                let name = group_resources
                    .and_then(|group| child_named(group, "Function", function_name))
                    .and_then(|function| text(function, "Address"))
                    .unwrap_or(function_name);
                let name = Name { resource: name.to_owned(), info: catalog::lookup(name) };
                let field = field(function, zone).ok_or_else(|| unknown(zone))?;
                if let Some(same) = settings.iter_mut().find(|setting| setting.field == field) {
                    same.names.push(name);
                } else if settings.iter().any(|setting| setting.field.overlaps(field)) {
                    return Err(unknown(zone));
                } else {
                    settings.push(Setting { id: String::new(), field, names: vec![name] });
                }
            }
        }
        for setting in &mut settings {
            // A name with a PSA code comes first: it is the one people know.
            setting.names.sort_by_key(|name| name.code().is_none());
        }
        let codes: Vec<_> = settings.iter().filter_map(|setting| setting.names[0].code()).collect();
        for setting in &mut settings {
            let name = &setting.names[0];
            let own_code =
                name.code().filter(|code| codes.iter().filter(|other| other == &code).count() == 1);
            setting.id = own_code.unwrap_or(&name.resource).to_owned();
        }
        let position = |group| CodingGroup::ALL.iter().position(|other| *other == group);
        settings.sort_by_key(|setting| {
            let Field { zone, start, mask, .. } = setting.field;
            (position(setting.group()), zone, start, std::cmp::Reverse(mask))
        });
        Ok(Self { settings })
    }

    /// The setting with a PSA code or resource name.
    pub fn find(&self, name: &str) -> Result<usize> {
        let mut found =
            (0..self.settings.len()).filter(|index| self.settings[*index].is_called(name));
        let first = found.next().ok_or_else(|| {
            Message::new(format!("there is no setting {name}; \"nac-coding list\" shows them all"))
        })?;
        let rest: Vec<usize> = found.collect();
        if rest.is_empty() {
            return Ok(first);
        }
        let resources: Vec<&str> = std::iter::once(first)
            .chain(rest)
            .flat_map(|index| &self.settings[index].names)
            .filter(|resource| resource.code().is_some_and(|code| code.eq_ignore_ascii_case(name)))
            .map(|resource| resource.resource.as_str())
            .collect();
        Err(Message::new(format!(
            "several settings have the code {name}; give one of their full names: {}",
            resources.join(", ")
        )))
    }
}

/// The description of `zone` in the unit's table, if it is as the coding service has it.
fn zone_group<'a, 'input>(coding: &'a Document<'input>, zone: Zone) -> Result<Node<'a, 'input>> {
    let mut groups = descendants(coding.root_element(), "Datagroup")
        .filter(|group| group.attribute("address").and_then(number) == Some(zone.id.into()));
    match (groups.next(), groups.next()) {
        (Some(group), None) if group.attribute("units").and_then(number) == Some(zone.len) => {
            Ok(group)
        }
        _ => Err(unknown(zone)),
    }
}

fn unknown(zone: Zone) -> Message {
    Message::new(format!(
        "the unit's table describes coding zone {:04X} differently than expected, so its coding \
         isn't safe to change; nothing was changed",
        zone.id
    ))
}

/// The bits of a setting, if they are within its zone and without gaps.
fn field(function: Node, zone: Zone) -> Option<Field> {
    let start = text(function, "Start").and_then(number)?;
    let len = text(function, "Size").and_then(number)?;
    // The mask comes with a second, empty part.
    let mask = text(function, "Mask")?.split(',').next().and_then(number)?;
    let mask = u8::try_from(mask).ok().filter(|mask| *mask != 0)?;
    let has_gaps = !(mask >> mask.trailing_zeros()).wrapping_add(1).is_power_of_two()
        && mask >> mask.trailing_zeros() != 0xFF;
    let fits = len > 0 && start.checked_add(len)? <= zone.len;
    (fits && !has_gaps && (len == 1 || mask == 0xFF)).then_some(Field {
        zone: zone.id,
        start,
        len,
        mask,
    })
}

/// A number as the tables have it: hex digits and an `h`.
fn number(text: &str) -> Option<usize> {
    usize::from_str_radix(text.trim().strip_suffix('h')?, 16).ok()
}

fn descendants<'a, 'input: 'a>(
    node: Node<'a, 'input>,
    tag: &'static str,
) -> impl Iterator<Item = Node<'a, 'input>> {
    node.descendants().filter(move |node| node.has_tag_name(tag))
}

fn child_named<'a, 'input: 'a>(
    node: Node<'a, 'input>,
    tag: &'static str,
    name: &str,
) -> Option<Node<'a, 'input>> {
    descendants(node, tag).find(|node| node.attribute("name") == Some(name))
}

fn text<'a>(node: Node<'a, '_>, tag: &'static str) -> Option<&'a str> {
    descendants(node, tag).next()?.text().map(str::trim)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testing;

    #[test]
    fn settings_get_their_place_and_their_names() {
        let layout = testing::layout();
        let browser = &layout.settings[layout.find("bz3").unwrap()];
        assert_eq!(browser.field, Field { zone: 0x2114, start: 0, len: 1, mask: 0x80 });
        assert_eq!(browser.title(), "Embedded Web Browser Function");
        assert_eq!(layout.find("erg_ovip_bz3_btel_att_dg_internet_000"), layout.find("BZ3"));
        assert!(layout.find("XYZ").is_err());
    }

    #[test]
    fn a_setting_the_catalogue_lacks_has_the_units_name() {
        let layout = testing::layout();
        let unknown = &layout.settings[layout.find("ERG_MADE_UP").unwrap()];
        assert_eq!(
            (unknown.title(), unknown.group()),
            ("Unknown setting", CodingGroup::Unidentified)
        );
        assert!(layout.find("NO_RESOURCE").is_ok(), "without a resource, the function's name");
    }

    #[test]
    fn names_for_the_same_bits_are_one_setting() {
        let layout = testing::layout();
        assert_eq!(layout.find("E7Z"), layout.find("ERG_OVIP_BTEL_ASR_PUSH_LED_000"));
        let traction = &layout.settings[layout.find("E7Z").unwrap()];
        assert_eq!((traction.names.len(), &traction.id[..]), (2, "E7Z"));
    }

    #[test]
    fn a_code_of_several_settings_asks_for_the_full_name() {
        let layout = testing::layout();
        let position = layout.find("ERG_OVIP_DMH_BTEL_DG_CPAS_PUSH_POS_000").unwrap();
        assert_eq!(layout.settings[position].id, "ERG_OVIP_DMH_BTEL_DG_CPAS_PUSH_POS_000");
        let problem = layout.find("DMH").unwrap_err().to_string();
        assert!(problem.contains("ERG_OVIP_DMH_BTEL_DG_CPAS_PUSH_PANEL_000"), "{problem}");
        assert!(problem.contains("ERG_OVIP_DMH_BTEL_DG_CPAS_PUSH_POS_000"), "{problem}");
    }

    #[test]
    fn another_firmware_is_refused() {
        let info = Info { firmware: "21.08.90.53".to_owned(), ..testing::info() };
        assert!(Layout::new(&info).unwrap_err().to_string().contains("21.08.90.53"));
    }

    #[test]
    fn a_table_that_isnt_as_expected_is_refused() {
        let good = testing::info().coding_table;
        for (from, to) in [
            (r#"address="2114h""#, r#"address="2199h""#), // a zone is missing
            (r#"address="2100h""#, r#"address="2114h""#), // one is there twice
            (r#"units="2Ch""#, r#"units="2Dh""#),         // another length
            ("<Mask>60h", "<Mask>50h"),                   // a gap
            ("<Mask>60h", "<Mask>C0h"),                   // half of another setting's bits
            ("<Mask>60h", "<Mask>00h"),
            ("<Start>02h", "<Start>09h"), // beyond the zone
            ("</CAF>", ""),
        ] {
            let coding_table = good.replacen(from, to, 1);
            assert_ne!(coding_table, good, "{from}");
            let info = Info { coding_table, ..testing::info() };
            assert!(Layout::new(&info).is_err(), "{from} -> {to}");
        }
    }
}
