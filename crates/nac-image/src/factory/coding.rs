//! Diagnostic coding from the unit's own public persistence resources.
use std::collections::BTreeMap;
use std::io;

use nac_vuc::can::Language;
use serde_json::Value;

/// Hex bytes by public key. Settings contain just the differences from the car.
pub type Coding = BTreeMap<String, String>;
/// Editable resources in stable name order.
pub type Catalogue = BTreeMap<String, CodingEntry>;

/// Firmware defaults and those of the emulated car for one fixed-width resource.
#[derive(Debug, PartialEq, Eq)]
pub struct CodingEntry {
    /// The firmware default, including any configurable default in the package.
    pub factory: String,
    /// The value in the emulated car before edits.
    pub car: String,
    /// Only known binary switches use checkboxes.
    pub flag: bool,
    /// The vehicle function or firmware resource family.
    pub group: &'static str,
}

impl CodingEntry {
    /// Accept exactly the declared number of bytes and the documented values for flags.
    pub fn accepts(&self, data: &str) -> bool {
        valid(data, self.car.len() / 2)
            && (!self.flag || matches!(data, "00" | "01") || data == self.factory)
    }
}

/// One public persistence key-value default installed into the unit's calibration archive.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct DefaultValue {
    key: &'static str,
    group: &'static str,
    flag: bool,
    data: &'static str,
}

const fn flag(group: &'static str, key: &'static str) -> DefaultValue {
    DefaultValue { key, group, flag: true, data: "01" }
}

const fn value(group: &'static str, key: &'static str, data: &'static str) -> DefaultValue {
    DefaultValue { key, group, flag: false, data }
}

const HWCONFIG: &str = "ERG_OVIP_LOADING_SETUP_HWCONFIG";
const VARIANTS: &str = "ERG_OVIP_LOADING_SETUP_VARIANTS";

/// Display defaults for the touchscreen and secondary 12" panoramic instrument cluster:
/// - `ERG_DSN_BTEL_DATE_TIME_DISP_000`: the cluster alone shows the clock.
/// - `ERG_DSO_BTEL_DATE_TIME_MENU_000`: show the date and time settings.
/// - `ERG_DTO_BTEL_DATE_TIME_SYNC_000`: offer GPS clock synchronization.
/// - `ERG_DTP_BTEL_DATE_TIME_SYNC_INIT_000`: enable sync until the user chooses otherwise.
/// - `ERG_DTQ_BTEL_DATE_TIME_ZONE_INIT_000`: Berlin standard time (52 quarter-hours from UTC-12).
/// - `ERG_OVIP_LOADING_SETUP_HWCONFIG` byte 2 bit 1 (`0x02`): hardware capability `VIDEO_OUT`
///   (LVDS2 output fitted).
/// - `ERG_OVIP_DBZ_BTEL_ATT_DG_ECRAN_SECOND_000`: secondary cluster display fitted.
/// - `ERG_OVIP_BTEL_OPTION_EXPORT_MEDIA_000`: enable the media export to the cluster (`0x328`).
/// - `D9G`, `D9H`, `D9I`, `DLD`, `DM4`, `BT5`: CAN navigation guidance and speed-limit export to
///   the instrument cluster.
const CAR: &[DefaultValue] = &[
    value("Display", HWCONFIG, "00000200000000000000"),
    DefaultValue { key: "ERG_DSN_BTEL_DATE_TIME_DISP_000", group: "Clock", flag: true, data: "00" },
    flag("Clock", "ERG_DSO_BTEL_DATE_TIME_MENU_000"),
    flag("Clock", "ERG_DTO_BTEL_DATE_TIME_SYNC_000"),
    flag("Clock", "ERG_DTP_BTEL_DATE_TIME_SYNC_INIT_000"),
    value("Clock", "ERG_DTQ_BTEL_DATE_TIME_ZONE_INIT_000", "34"),
    flag("Display", "ERG_OVIP_DBZ_BTEL_ATT_DG_ECRAN_SECOND_000"),
    flag("Display", "ERG_OVIP_BTEL_OPTION_EXPORT_MEDIA_000"),
    flag("Display", "ERG_OVIP_D9G_BTEL_ATT_DG_EXP_NAV_CSR_000"),
    flag("Display", "ERG_OVIP_D9H_BTEL_ATT_DG_EXP_NAV_CAR_000"),
    flag("Display", "ERG_OVIP_D9I_BTEL_ATT_DG_EXP_NAV_JVAR_000"),
    flag("Display", "ERG_OVIP_DLD_BTEL_DG_EXP_NAV_JVRP16_000"),
    flag("Display", "ERG_OVIP_DM4_BTEL_ATT_DG_EXP_NAV_ILV_000"),
    flag("Display", "ERG_OVIP_BT5_BTEL_ATT_DG_VITESSE_LIMIT_000"),
    // Connectivity requires both Bluetooth switches.
    flag("Bluetooth", "ERG_OVIP_BTEL_BT"),
    flag("Bluetooth", "ERG_OVIP_APW_BTEL_OPTION_BLUETOOTH_000"),
    flag("CarPlay", "ERG_OVIP_DZR_BTEL_DIPO_ON_OFF_000"),
    flag("Android Auto", "ERG_OVIP_EEN_BTEL_AAP_ON_OFF_000"),
    flag("MirrorLink", "ERG_DUZ_BTEL_DIAG_ML_ON_OFF_000"),
    // Orange, red, blue and brown, with blue for a fresh profile.
    flag("Themes", "ERG_OVIP_DRT_BTEL_MENU_AMBIANCE_1_000"),
    flag("Themes", "ERG_OVIP_DRS_BTEL_MENU_AMBIANCE_2_000"),
    flag("Themes", "ERG_OVIP_DRR_BTEL_MENU_AMBIANCE_3_000"),
    flag("Themes", "ERG_OVIP_DRQ_BTEL_MENU_AMBIANCE_4_000"),
    value("Themes", "ERG_DSH_BTEL_AMBIANCE_DEFAULT_000", "02"),
    // As fitted in the emulated car, the second row needs a panoramic camera controller.
    // Leave its position open until the unit has that controller.
    flag("Driving aids", "ERG_OVIP_D8L_BTEL_ATT_DG_CAFR_PUSH_000"),
    value("Driving aids", "ERG_OVIP_DMO_BTEL_DG_CAFR_PUSH_POS_000", "01"),
    flag("Driving aids", "ERG_DM9_BTEL_DAT_DG_LKA_PUSH_LED_000"),
    value("Driving aids", "ERG_DML_BTEL_DG_LKA_PUSH_POS_000", "03"),
    flag("Driving aids", "ERG_D8T_BTEL_ATT_DG_STT_PUSH_000"),
    value("Driving aids", "ERG_DMQ_BTEL_DG_STT_PUSH_LED_POS_000", "04"),
    flag("Driving aids", "ERG_OVIP_DUL_BTEL_AAS_PUSH_LED_000"),
    value("Driving aids", "ERG_OVIP_DMX_BTEL_DG_AAS_PUSH_PANEL_000", "00"),
    value("Driving aids", "ERG_OVIP_DMM_BTEL_DG_AAS_PUSH_POS_000", "05"),
    flag("Driving aids", "ERG_D8P_BTEL_ATT_DG_SAM_PUSH_000"),
    value("Driving aids", "ERG_DMG_BTEL_DG_SAM_PUSH_POS_000", "06"),
    flag("Driving aids", "ERG_OVIP_BTEL_ASR_PUSH_LED_000"),
    value("Driving aids", "ERG_OVIP_BTEL_ASR_PUSH_LED_POS_000", "07"),
    value("Driving aids", "ERG_OVIP_DRG_BTEL_INIT_DSGI_001", "01"),
    value("Driving aids", "ERG_OVIP_DMI_BTEL_DG_DGSI_PUSH_POS_000", "08"),
    // Without DSF the category tiles still appear, but the unit ignores the BSI's rows.
    flag("Vehicle settings", "ERG_OVIP_DSF_BTEL_VEHICLE_000"),
    // The Drive application enumerates categories and the items in each category
    // separately (EVehicleFamilyNameValues and EFamilyItemNameValues).
    value("Driving lights", "ERG_OVIP_DRU_BTEL_FAMILY_NAME_1_000", "04"),
    value("Driving lights", "ERG_DSA_BTEL_NOM_ITEM1_FAMILLE__1_000", "01"),
    value("Access", "ERG_OVIP_DRV_BTEL_FAMILY_NAME_2_000", "02"),
    value("Access", "ERG_DS9_BTEL_NOM_ITEM1_FAMILLE__2_000", "07"),
    value("Access", "ERG_DS8_BTEL_NOM_ITEM2_FAMILLE__2_000", "1A"),
    value("Access", "ERG_DS7_BTEL_NOM_ITEM3_FAMILLE__2_000", "10"),
    value("Access", "ERG_DS6_BTEL_NOM_ITEM4_FAMILLE__2_000", "1B"),
    value("Comfort", "ERG_DRW_BTEL_FAMILY_NAME_3_000", "06"),
    value("Comfort", "ERG_DS2_BTEL_NOM_ITEM1_FAMILLE__3_000", "06"),
    value("Comfort", "ERG_DS3_BTEL_NOM_ITEM2_FAMILLE__3_000", "17"),
    value("Comfort", "ERG_DS4_BTEL_NOM_ITEM3_FAMILLE__3_000", "03"),
    value("Comfort", "ERG_DS5_BTEL_NOM_ITEM4_FAMILLE__3_000", "0F"),
    value("Comfort", "ERG_OVIP_DZ7_BTEL_NOM_ITEM5_FAMILLE_3_000", "04"),
    value("Safety", "ERG_DRX_BTEL_FAMILY_NAME_4_000", "01"),
    value("Safety", "ERG_DS1_BTEL_NOM_ITEM1_FAMILLE__4_000", "1C"),
    value("Safety", "ERG_DS0_BTEL_NOM_ITEM2_FAMILLE__4_000", "18"),
    flag("Display", "ERG_OVIP_EIO_BTEL_PERSO_CFG_000"),
    // Half-pane 400 px width (0x0190) for LVDS2 `Window` mode in the Personal cluster view.
    value("Display", "ERG_OVIP_EXPORT_NAV_VIDEO_FENETRE_WIDTH", "0190"),
    value("Display", "ERG_OVIP_DRJ_BTEL_UNITS_LANGUAGE_000", "01"),
    flag("Wi-Fi", "ERG_DTU_BTEL_CONNECT_WIFI_CLI_000"),
    flag("Wi-Fi", "ERG_DTW_BTEL_CONNECT_WIFI_AP_000"),
    flag("Wi-Fi", "ERG_DUU_BTEL_HW_WIFI_000"),
    flag("Wi-Fi", "ERG_E2R_BTEL_OPTION_WIFI_000"),
    // Two independent temperature zones and the status bar readout.
    flag("Climate", "ERG_OVIP_DG5_BTEL_CLIM_ACTIVATION_000"),
    // Type 03, as in the car: the status bar summary also shows AUTO; the panel is unchanged.
    value("Climate", "ERG_OVIP_DBD_BTEL_ATT_DG_TYPE_CLIM_001", "03"),
    value("Climate", "ERG_OVIP_BTEL_ATT_DG_TYPE_MIX_000", "01"),
    // The HMI registers the climate summary only with both recall and status line fitted.
    flag("Climate", "ERG_OVIP_E2I_BTEL_CLIM_RECALL_INFO_000"),
    flag("Climate", "ERG_OVIP_E85_BTEL_CLIM_STATUSLINE_000"),
    flag("Climate", "ERG_OVIP_DFV_BTEL_TEMP_ADJUST_000"),
    flag("Climate", "ERG_OVIP_DFY_BTEL_CLIM_AUTO_000"),
    // The fitted panel places MONO in Options (2), alongside AUTO mode and REAR.
    value("Climate", "ERG_OVIP_DBE_BTEL_ATT_DG_PRES_MONO_000", "02"),
    flag("Climate", "ERG_OVIP_D8Z_BTEL_ATT_DG_PRES_CLIM_AR_000"),
    flag("Climate", "ERG_OVIP_D9Y_BTEL_ATT_DG_PRES_TYPAGE_000"),
    flag("Climate", "ERG_OVIP_DFZ_BTEL_AIRFLOW_BY_INC_000"),
    flag("Climate", "ERG_OVIP_DFW_BTEL_AIRFLOW_DIR_ADJUST_000"),
];

fn car() -> impl Iterator<Item = DefaultValue> {
    Language::SWITCHES.iter().copied().map(|key| flag("Languages", key)).chain(CAR.iter().copied())
}

fn invalid(key: &str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, format!("invalid vehicle coding for {key}"))
}

fn valid(value: &str, size: usize) -> bool {
    size != 0
        && size.checked_mul(2) == Some(value.len())
        && value.bytes().all(|b| b.is_ascii_hexdigit())
}

/// The public resource table identifies a ten-byte hardware record. SystemConfiguration
/// reads MIRRORLINK from byte 2 bit 3 before Wi-Fi consults the DUZ switch. Leave all other
/// capabilities as supplied, including the ones sharing this byte.
fn mirrorlink_variants(descriptor: &Value, data: &str) -> Option<String> {
    const VARIANT_BYTES: usize = 10;
    const FEATURE_DIGITS: std::ops::Range<usize> = 4..6;
    const MIRRORLINK: u8 = 0x08;
    if descriptor["permission"] != "RO"
        || descriptor["storage"] != "hwinfo"
        || data.len() != 2 * VARIANT_BYTES
    {
        return None;
    }
    let mut variants = data.to_owned();
    let byte = u8::from_str_radix(&data[FEATURE_DIGITS], 16).expect("validated hex");
    variants.replace_range(FEATURE_DIGITS, &format!("{:02X}", byte | MIRRORLINK));
    Some(variants)
}

/// Only the editable entries take part in the sidebar and its resets.
pub(super) struct Resources {
    /// The switches and calibration values the user can change.
    pub editable: Catalogue,
    /// What is fitted to the emulated unit regardless of user settings.
    pub hardware: Coding,
}

pub(super) fn catalogue(table: &str, factory: &str, defaults: &str) -> io::Result<Resources> {
    let table: Value = serde_json::from_str(table)?;
    let factory: Value = serde_json::from_str(factory)?;
    let defaults: Value = serde_json::from_str(defaults)?;
    let car: BTreeMap<_, _> = car().map(|item| (item.key, item)).collect();
    let mut editable = Catalogue::new();
    let mut hardware = Coding::new();
    for (key, descriptor) in table["resources"].as_object().ok_or_else(|| invalid("resources"))? {
        // The package can provide a configurable default on top of the factory value.
        let source = defaults["resources"].get(key).unwrap_or(&factory["resources"][key]);
        let Some(size) = source["size"].as_str().and_then(|n| n.parse().ok()) else {
            continue;
        };
        let Some(data) = source["data"].as_str() else {
            continue;
        };
        if descriptor["max_size"] != source["size"] || !valid(data, size) {
            continue;
        }
        if key == VARIANTS {
            if let Some(variants) = mirrorlink_variants(descriptor, data) {
                hardware.insert(key.clone(), variants);
            }
            continue;
        }
        let preset = car.get(key.as_str()).copied();
        let category = match descriptor["responsible"].as_str() {
            Some("ovip-core-ssw-diag-telecoding") => "Telecoding",
            Some("ovip-core-ssw-diag-calibration") => "Calibration",
            _ if key.contains("_BTEL_") || preset.is_some() => "Equipment",
            _ => continue,
        };
        // The unit also uses our display override for the hardware descriptor,
        // which reads as read-only in this table.
        if descriptor["permission"] != "RW"
            && !(key == HWCONFIG && descriptor["permission"] == "RO")
        {
            continue;
        }
        let value = preset.map_or(data, |item| item.data);
        if !valid(value, size) {
            continue;
        }
        editable.insert(
            key.clone(),
            CodingEntry {
                factory: data.to_ascii_uppercase(),
                car: value.to_ascii_uppercase(),
                flag: preset.is_some_and(|item| item.flag),
                group: preset.map_or(category, |item| item.group),
            },
        );
    }
    Ok(Resources { editable, hardware })
}

/// What the editor can show for the package built at startup.
#[derive(Debug)]
pub struct CodingReport {
    /// Factory and car values before applying any saved changes.
    pub catalogue: Catalogue,
    /// Saved keys absent from the firmware or with values it cannot use.
    pub ignored: Vec<String>,
}

pub(super) fn effective(resources: Resources, changes: &Coding) -> (Coding, CodingReport) {
    let Resources { editable: catalogue, hardware } = resources;
    let mut values: Coding =
        catalogue.iter().map(|(key, entry)| (key.clone(), entry.car.clone())).collect();
    values.extend(hardware);
    let mut ignored = Vec::new();
    for (key, data) in changes {
        if catalogue.get(key).is_some_and(|entry| entry.accepts(data)) {
            values.insert(key.clone(), data.to_ascii_uppercase());
        } else {
            ignored.push(key.clone());
        }
    }
    (values, CodingReport { catalogue, ignored })
}

#[cfg(test)]
pub(super) fn car_keys() -> impl Iterator<Item = &'static str> {
    car().map(|item| item.key)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mono_location_is_a_three_way_choice_in_the_car() {
        let key = "ERG_OVIP_DBE_BTEL_ATT_DG_PRES_MONO_000";
        let table = serde_json::json!({"resources": { key: {
            "permission":"RW","max_size":"1"
        }}});
        let factory = serde_json::json!({"resources": { key: {
            "size":"1","data":"00"
        }}});
        let resources = catalogue(&table.to_string(), &factory.to_string(), "{}").unwrap();
        let entry = &resources.editable[key];
        assert!(!entry.flag);
        assert_eq!(entry.car, "02");
        assert!(entry.accepts("02"));
    }

    #[test]
    fn the_car_enables_the_vehicle_settings_rows() {
        let key = "ERG_OVIP_DSF_BTEL_VEHICLE_000";
        let table = serde_json::json!({"resources": { key: {
            "permission":"RW","max_size":"1"
        }}});
        let factory = serde_json::json!({"resources": { key: {
            "size":"1","data":"00"
        }}});
        let resources = catalogue(&table.to_string(), &factory.to_string(), "{}").unwrap();
        let entry = &resources.editable[key];
        assert_eq!(entry.factory, "00");
        assert_eq!(entry.car, "01");
        assert!(entry.flag);
    }

    #[test]
    fn only_a_read_only_ten_byte_hardware_record_supplies_the_variant() {
        for (permission, storage, size) in
            [("RW", "hwinfo", 10), ("RO", "hwinfo", 9), ("RO", "other", 10)]
        {
            let table = serde_json::json!({"resources": { VARIANTS: {
                "responsible":"ovip-core-ssw-diag-telecoding",
                "permission":permission, "storage":storage, "max_size":size.to_string()
            }}});
            let factory = serde_json::json!({"resources": { VARIANTS: {
                "size":size.to_string(),"data":"00".repeat(size)
            }}});
            let resources = catalogue(&table.to_string(), &factory.to_string(), "{}").unwrap();
            assert!(resources.hardware.is_empty());
            assert!(resources.editable.is_empty());
        }
    }

    #[test]
    fn a_configurable_variant_with_mirrorlink_already_fitted_stays_intact() {
        let table = serde_json::json!({"resources": { VARIANTS: {
            "permission":"RO","storage":"hwinfo","max_size":"10"
        }}});
        let factory = serde_json::json!({"resources": { VARIANTS: {
            "size":"10","data":"00".repeat(10)
        }}});
        let defaults = serde_json::json!({"resources": { VARIANTS: {
            "size":"10","data":"ABCDFE11223344556677"
        }}});
        let resources =
            catalogue(&table.to_string(), &factory.to_string(), &defaults.to_string()).unwrap();
        assert_eq!(resources.hardware[VARIANTS], "ABCDFE11223344556677");
    }

    #[test]
    fn malformed_or_read_only_presets_do_not_hide_valid_switches() {
        let clock = "ERG_DSN_BTEL_DATE_TIME_DISP_000";
        let defaults = serde_json::json!({"resources": {
            clock: {"size":"1", "data":"00"},
            "GOOD_BTEL_KEY": {"size":"1", "data":"01"}
        }})
        .to_string();
        for descriptor in [
            serde_json::json!({"permission":"RO","max_size":"1"}),
            serde_json::json!({"max_size":"1"}),
            serde_json::json!({"permission":"RW","max_size":"2"}),
        ] {
            let table = serde_json::json!({"resources": {
                clock: descriptor,
                "GOOD_BTEL_KEY": {"permission":"RW","max_size":"1"}
            }});
            let entries = catalogue(&table.to_string(), &defaults, "{}").unwrap().editable;
            assert!(!entries.contains_key(clock));
            assert_eq!(entries["GOOD_BTEL_KEY"].car, "01");
        }
    }

    #[test]
    fn a_flag_can_restore_the_firmware_sentinel_but_cannot_save_an_arbitrary_byte() {
        let entry =
            CodingEntry { car: "01".into(), factory: "FF".into(), flag: true, group: "Demo" };
        for data in ["FF", "00", "01"] {
            assert!(entry.accepts(data));
        }
        for data in ["02", "FF00", "Z0"] {
            assert!(!entry.accepts(data));
        }
    }

    #[test]
    fn cluster_window_width_coding_matches_cluster_display_mode_constant() {
        let entry = CAR
            .iter()
            .find(|v| v.key == "ERG_OVIP_EXPORT_NAV_VIDEO_FENETRE_WIDTH")
            .expect("LVDS2 window width coding entry must exist");
        let px = u16::from_str_radix(entry.data, 16).expect("valid 16-bit hex width");
        assert_eq!(px, nac_vuc::can::ClusterDisplayMode::WINDOW_WIDTH_PX);
    }
}
