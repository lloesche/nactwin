//! Which settings can be changed without `--dangerous`, and why the others can't.
//!
//! Everything is dangerous unless it was reviewed and put on [`OPEN`]. For that, a setting must be a
//! comfort feature whose values all have a documented meaning, seen in the firmware or tested,
//! and the worst that a wrong value does must be that something is shown or offered, or isn't.

use nac_image::factory::CodingGroup;

use crate::setting::Setting;

/// The settings that are open, by resource name, each with the reason.
///
/// If the unit has several names for a setting's bits, all of them must be here.
const OPEN: &[(&str, &str)] = &[
    // Smartphone and web functions: they offer something on the Connected Apps page.
    ("ERG_OVIP_BZ3_BTEL_ATT_DG_INTERNET_000", "offers the web browser with the web portal"),
    ("ERG_OVIP_EHT_BTEL_CONF_WEB_PORTAL_001", "offers the web portal"),
    ("ERG_OVIP_DZR_BTEL_DIPO_ON_OFF_000", "offers CarPlay for a connected iPhone"),
    ("ERG_OIP_MMS_IPOD_USE_HOST_MODE", "the same bit as CarPlay, which uses that mode"),
    ("ERG_OVIP_EEN_BTEL_AAP_ON_OFF_000", "offers Android Auto for a connected phone"),
    ("ERG_DUZ_BTEL_DIAG_ML_ON_OFF_000", "offers MirrorLink for a connected phone"),
    // Sound and radio.
    ("ERG_OVIP_BTEL_ATT_DG_AVC_000", "lets the volume follow the speed"),
    ("ERG_B8C_BTEL_AM_000", "one waveband more or less in the radio"),
    // What the status bar shows.
    ("ERG_OVIP_AD4_BTEL_T_EXT_000", "shows the outside temperature"),
    ("ERG_DSN_BTEL_DATE_TIME_DISP_000", "shows the clock"),
    ("ERG_OVIP_E2I_BTEL_CLIM_RECALL_INFO_000", "shows the climate settings; changes none"),
    // Clock, language and units.
    ("ERG_DSO_BTEL_DATE_TIME_MENU_000", "offers the clock's settings"),
    ("ERG_DTO_BTEL_DATE_TIME_SYNC_000", "sets the clock by GPS"),
    ("ERG_DTP_BTEL_DATE_TIME_SYNC_INIT_000", "the same after a reset to factory settings"),
    ("ERG_DSU_NTEL_NOT_DATE_000", "how the date is written"),
    ("ERG_DST_BTEL_DATE_FORMAT_INIT_000", "the same after a reset to factory settings"),
    ("ERG_OVIP_DRJ_BTEL_UNITS_LANGUAGE_000", "offers the choice of language and units"),
    // The on-board computer's pages: they only show what the car reports anyway.
    ("ERG_DUH_BTEL_OBC_000", "shows the trip computer"),
    ("ERG_DUP_BTEL_OBC_PAGE_000", "which page of the trip computer comes first"),
    ("ERG_DUD_BTEL_OBC_PERMANENTPAGE_000", "keeps the trip computer's page on the screen"),
    ("ERG_DUI_BTEL_OBC_STT_000", "shows how long Stop & Start had the engine off"),
    ("ERG_DNL_BTEL_DAT_DG_ALARM_HISTORY_000", "shows the list of past alerts"),
];

/// Why `setting` can be changed only with `--dangerous`, or `None` if it is open.
pub fn danger(setting: &Setting) -> Option<&'static str> {
    let is_open = |resource: &str| OPEN.iter().any(|(open, _)| *open == resource);
    if setting.has_named_values() && setting.names.iter().all(|name| is_open(&name.resource)) {
        None
    } else {
        Some(reason(setting))
    }
}

fn reason(setting: &Setting) -> &'static str {
    let is_one_of = |codes: &[&str]| codes.iter().any(|code| setting.is_called(code));
    match (setting.field.zone, setting.group()) {
        (_, CodingGroup::Unidentified) => "nobody knows what it does",
        (0x211C, _) => "without Wi-Fi this program may not reach the unit any more",
        (0x2108, _) if is_one_of(&["DZK"]) => "a safety restriction while driving",
        (0x2108, _) if is_one_of(&["D32", "DME", "DSG", "E3W", "E5B"]) => {
            "tells the unit what car it is in"
        }
        (0x2105 | 0x2106 | 0x212A | 0x212E, _) => {
            "must match the car's cameras, or is a legal notice"
        }
        (0x2112, _) => "with the wrong one the steering wheel's buttons don't work",
        (0x2113, _) => "must match the car's drive",
        (0x210F | 0x2110 | 0x2124 | 0x2129, _) => "a wrong value can leave the screens dark",
        (0x2128, _) => "opens the engineering menu, which can do damage",
        (0x2116, _) => {
            "about speed limits, speed camera warnings (forbidden in some countries), the \
             instrument cluster or the navigation's basics"
        }
        (0x2127, CodingGroup::DisplayBrightness) => "the theme may not suit the car's brand",
        (0x2127, _) => "must match what the car can be set to",
        (_, CodingGroup::DrivingAids | CodingGroup::Lights) => {
            "about driving aids or the car's equipment"
        }
        (_, CodingGroup::Climate) => "must match the car's climate control",
        (_, CodingGroup::VehicleSettings | CodingGroup::AudioRadio | CodingGroup::Connectivity) => {
            "must match the car's equipment, or its effect isn't sure"
        }
        _ => "not sure to be harmless",
    }
}

#[cfg(test)]
mod tests {
    use nac_image::factory::{EvidenceSource, ValueKind, catalog};

    use super::*;
    use crate::setting::{Field, Name};
    use crate::testing;

    #[test]
    fn open_settings_are_known_and_their_values_too() {
        for (index, (resource, why)) in OPEN.iter().enumerate() {
            let info = catalog::lookup(resource).unwrap_or_else(|| panic!("{resource}"));
            assert!(matches!(info.values, ValueKind::Bool | ValueKind::Enum(_)), "{resource}");
            assert!(
                matches!(info.source, EvidenceSource::Firmware | EvidenceSource::Tested),
                "{resource}: its meaning was only read about"
            );
            assert!(
                !matches!(info.group, CodingGroup::DrivingAids | CodingGroup::DiagnosticsExpert),
                "{resource}"
            );
            assert!(!why.is_empty());
            assert!(OPEN[..index].iter().all(|(other, _)| other != resource), "{resource} twice");
        }
    }

    #[test]
    fn what_can_mess_something_up_is_dangerous() {
        let layout = testing::layout();
        let danger = |name| danger(&layout.settings[layout.find(name).unwrap()]);
        for open in ["BZ3", "EHT", "DZR"] {
            assert_eq!(danger(open), None, "{open}");
        }
        for dangerous in ["DME", "DZK", "D7L", "DRK", "DTU", "E7Z", "D2E", "ERG_MADE_UP"] {
            assert!(danger(dangerous).is_some(), "{dangerous}");
        }
        assert_eq!(danger("DZK"), Some("a safety restriction while driving"));
    }

    #[test]
    fn themes_are_dangerous() {
        for (number, code) in [(1, "DRT"), (2, "DRS"), (3, "DRR"), (4, "DRQ")] {
            let resource = format!("ERG_OVIP_{code}_BTEL_MENU_AMBIANCE_{number}_000");
            let info = catalog::lookup(&resource);
            let setting = Setting {
                id: code.to_owned(),
                field: Field { zone: 0x2127, start: 0, len: 1, mask: 1 },
                names: vec![Name { resource, info }],
            };
            assert_eq!(danger(&setting), Some("the theme may not suit the car's brand"));
        }
    }

    #[test]
    fn one_unreviewed_name_for_the_bits_is_enough_to_be_dangerous() {
        let name = |resource: &str| Name {
            resource: resource.to_owned(),
            info: catalog::lookup(resource),
        };
        let field = Field { zone: 0x2108, start: 6, len: 1, mask: 0x20 };
        let mut setting = Setting {
            id: "DZR".to_owned(),
            field,
            names: vec![name("ERG_OVIP_DZR_BTEL_DIPO_ON_OFF_000")],
        };
        assert_eq!(danger(&setting), None);
        setting.names.push(name("ERG_MADE_UP"));
        assert!(danger(&setting).is_some());
    }
}
