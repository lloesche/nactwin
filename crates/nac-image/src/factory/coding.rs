//! Diagnostic coding from the unit's own public persistence resources.
use std::collections::BTreeMap;
use std::io;

use nac_vuc::can::Language;
use serde_json::Value;

use super::zones;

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

const fn flag_off(group: &'static str, key: &'static str) -> DefaultValue {
    DefaultValue { key, group, flag: true, data: "00" }
}

const fn value(group: &'static str, key: &'static str, data: &'static str) -> DefaultValue {
    DefaultValue { key, group, flag: false, data }
}

const HWCONFIG: &str = "ERG_OVIP_LOADING_SETUP_HWCONFIG";
const VARIANTS: &str = "ERG_OVIP_LOADING_SETUP_VARIANTS";
/// Ten-byte software/feature variants mask from the reference car's hardware info (`0x4005`):
/// includes byte 2 bit 2 (`0x04`, `VOICEREC`) and bit 3 (`0x08`, `MIRRORLINK`) alongside the
/// car's remaining Wave 2 variant bits.
const CAR_VARIANTS: [u8; 10] = [0x04, 0x03, 0x1d, 0, 0, 0, 0, 0, 0, 0];

/// Vehicle coding defaults matching the reference Citroën C4 Grand Picasso II (`0x0636`/`0x0637`
/// secured container and `0x0606`/`0x0635` hardware info).
///
/// Tier 3 hardware-specific items are intentionally omitted until their subsystems are emulated:
/// - `ERG_OVIP_BT6_BTEL_ATT_DG_HIFI_000` (multiplexed external CAN amplifier, `02` in the car)
///   stays `00` because enabling it switches the audio stack to `SINK_MAIN_EXTERN`;
/// - 360° panoramic camera (`ERG_OVIP_PANORAMIC_VC`, `PVC_PUSH`, `PVC_PUSH_POS = 03`), the reversing
///   camera's display options (`DUB`, `DUC`) and semi-automatic CityPark (`D7L = 02`, `DMH = 01`)
///   wait until their controllers are emulated;
/// - binary DSP/radio/camera calibration blobs and unit-unique identifiers are never included.
const CAR: &[DefaultValue] = &[
    // Hardware capability descriptor (`0x4004` in HWINFO): byte 1 is capability schema version
    // `0x04` and byte 2 includes bit 0 (`0x01` WIFI, required by MirrorLink HMI to stay running
    // and acquire its D-Bus name) and bit 1 (`0x02` VIDEO_OUT).
    value("Display", HWCONFIG, "0504BB00000000000000"),
    // Vehicle identity, silhouette (`E3W = 07` -> `carline_8`, 7-seat Grand C4 Picasso II),
    // power source (`03` = Diesel), welcome screen, ice warning (+3 °C), front/rear ODS,
    // driver restriction while moving, and expert engineering menu.
    value("Vehicle", "ERG_OVIP_E3W_BTEL_DAT_DG_CARLINE_002", "07"),
    // Citroën, as in the flash (`factory::secured`), where the unit looks first.
    value("Vehicle", "ERG_OVIP_DME_BTEL_DAT_DG_BRAND_CFG_000", "01"),
    value("Vehicle", "ERG_OVIP_D32_BTEL_TYPE_ENERGIE_000", "03"),
    flag("Vehicle", "ERG_OVIP_DMD_BTEL_DAT_DG_WELCOMEPAGE_C_000"),
    value("Vehicle", "ERG_OVIP_HMI_DAT_DG_ICE_WARNING_TEMP", "56"),
    value("Vehicle", "ERG_OVIP_E88_BTEL_ODS_TYPE_000", "01"),
    value("Vehicle", "ERG_OVIP_AKS_BTEL_AAS_000", "01"),
    value("Vehicle", "ERG_OVIP_DZK_BTEL_DRIVER_REST_CFG_000", "01"),
    // `ERG_OVIP_DTR_BTEL_ENGINEERING_MODE_000` (`0xA781`) = `01` makes `sem_dm_server`
    // (`ovip-core-ssw-semdaemon.service`) create `/tmp/.startSEMApplication` at boot, which
    // satisfies `ConditionPathExists` and triggers `ovip-sys-spy-semapplication.service`.
    flag("Vehicle", "ERG_OVIP_DTR_BTEL_ENGINEERING_MODE_000"),
    // The hybrid battery's gauge, coded in the car though it has no such battery.
    value("Vehicle", "ERG_OVIP_DOA_BTEL_DG_HY_BAT_HYST_DOWN_000", "02"),
    value("Vehicle", "ERG_OVIP_DO9_BTEL_DG_HY_BAT_HYST_UP_001", "02"),
    value("Vehicle", "ERG_OVIP_DO7_BTEL_DAT_DG_HY_BAT_LEVEL1_000", "05"),
    value("Vehicle", "ERG_OVIP_DO6_BTEL_DAT_DG_HY_BAT_LEVEL2_000", "12"),
    value("Vehicle", "ERG_OVIP_DO5_BTEL_DAT_DG_HY_BAT_LEVEL3_000", "1F"),
    value("Vehicle", "ERG_OVIP_DO4_BTEL_DAT_DG_HY_BAT_LEVEL4_000", "2C"),
    value("Vehicle", "ERG_OVIP_DO3_BTEL_DAT_DG_HY_BAT_LEVEL5_000", "39"),
    value("Vehicle", "ERG_OVIP_DO2_BTEL_DAT_DG_HY_BAT_LEVEL6_000", "46"),
    value("Vehicle", "ERG_OVIP_DO1_BTEL_DAT_DG_HY_BAT_LEVEL7_000", "53"),
    value("Vehicle", "ERG_OVIP_DO0_BTEL_DAT_DG_HY_BAT_LEVEL8_000", "5F"),
    value("Vehicle", "ERG_OVIP_DNZ_BTEL_DAT_DG_HY_BAT_LEVEL9_000", "64"),
    // Clock: cluster alone shows the clock; settings menu, GPS sync and Berlin timezone (UTC+1).
    flag_off("Clock", "ERG_DSN_BTEL_DATE_TIME_DISP_000"),
    flag("Clock", "ERG_DSO_BTEL_DATE_TIME_MENU_000"),
    flag("Clock", "ERG_DTO_BTEL_DATE_TIME_SYNC_000"),
    flag("Clock", "ERG_DTP_BTEL_DATE_TIME_SYNC_INIT_000"),
    value("Clock", "ERG_DSQ_BTEL_DATE_TIME_ZONE_000", "34"),
    value("Clock", "ERG_DTQ_BTEL_DATE_TIME_ZONE_INIT_000", "34"),
    // Secondary 12" panoramic instrument cluster, LVDS2 video geometry (`384×400` Popup/Window,
    // `768×400` Full-screen, 3D buildings, reticle heights), display luminance curve, and media
    // / CAN navigation export (`D9I`, `DLD`, `DM4`; `BT5`/`D9G`/`D9H` are off in the car).
    flag("Display", "ERG_OVIP_DBZ_BTEL_ATT_DG_ECRAN_SECOND_000"),
    value("Display", "ERG_OVIP_DBM_BTEL_ATT_DG_CHX_CAL_ECRAN_000", "04"),
    value("Display", "ERG_OVIP_EG6_BTEL_VIDEO_CODING_2_000", "01"),
    value("Display", "ERG_OVIP_EXPORT_NAV_VIDEO_POPUP_HEIGHT", "0190"),
    value("Display", "ERG_OVIP_EXPORT_NAV_VIDEO_POPUP_WIDTH", "0180"),
    value("Display", "ERG_OVIP_EXPORT_NAV_VIDEO_POPUP_POS_RETICULE_HEIGHT", "0028"),
    value("Display", "ERG_OVIP_EXPORT_NAV_VIDEO_FENETRE_HEIGHT", "0190"),
    value("Display", "ERG_OVIP_EXPORT_NAV_VIDEO_FENETRE_WIDTH", "0180"),
    value("Display", "ERG_OVIP_EXPORT_NAV_VIDEO_FENETRE_POS_RETICULE_HEIGHT", "0028"),
    value("Display", "ERG_OVIP_EXPORT_NAV_VIDEO_FULL_HEIGHT", "0190"),
    value("Display", "ERG_OVIP_EXPORT_NAV_VIDEO_FULL_WIDTH", "0300"),
    value("Display", "ERG_OVIP_EXPORT_NAV_VIDEO_FULL_POS_RETICULE_HEIGHT", "0032"),
    flag("Display", "ERG_OVIP_EXPORT_NAV_VIDEO_FULL_OPTION_BUILDING"),
    value("Display", "ERG_OVIP_DAT_DG_LUMINOSITY_DAYLIGHT", "0F"),
    value("Display", "ERG_OVIP_DAT_DG_LUM_OFFSET_DARKNESS", "04"),
    value("Display", "ERG_OVIP_DAT_DG_LUM_OFFSET_DAYLIGHT", "02"),
    value("Display", "ERG_OVIP_DAT_DG_LUM_TABLE_SLAVE_16", "01020305070A0E131A233040557196C7"),
    flag("Display", "ERG_OVIP_BTEL_OPTION_EXPORT_MEDIA_000"),
    value("Display", "ERG_OVIP_BTEL_TYPE_EXPORT_MEDIA_000", "01"),
    value("Display", "ERG_OVIP_BTEL_TYPE_EXP_MEDIA_CAN_000", "02"),
    value("Display", "ERG_DT4_BTEL_EXPORT_TUNER_000", "03"),
    flag_off("Display", "ERG_OVIP_BT5_BTEL_ATT_DG_VITESSE_LIMIT_000"),
    flag_off("Display", "ERG_OVIP_D9G_BTEL_ATT_DG_EXP_NAV_CSR_000"),
    flag_off("Display", "ERG_OVIP_D9H_BTEL_ATT_DG_EXP_NAV_CAR_000"),
    flag("Display", "ERG_OVIP_D9I_BTEL_ATT_DG_EXP_NAV_JVAR_000"),
    flag("Display", "ERG_OVIP_DLD_BTEL_DG_EXP_NAV_JVRP16_000"),
    flag("Display", "ERG_OVIP_DM4_BTEL_ATT_DG_EXP_NAV_ILV_000"),
    flag("Display", "ERG_OVIP_EIO_BTEL_PERSO_CFG_000"),
    value("Display", "ERG_OVIP_DRJ_BTEL_UNITS_LANGUAGE_000", "01"),
    // Navigation alerts and GPS fix threshold.
    flag("Navigation", "ERG_OVIP_BK6_BTEL_RADAR_000"),
    flag("Navigation", "ERG_OVIP_DT3_BTEL_DISPLAY_RISK_ALERT_000"),
    value("Navigation", "ERG_OVIP_BHC_BTEL_NB_SATELLITES_FLAG_000", "03"),
    // Dead-reckoning wheel geometry matching the reference car: wheel diameter (413) and ticks per
    // revolution (48) prevent a zero-division NaN in the wheel-speed service, while track width
    // (1574 mm) follows the car (nothing in the firmware reads it). Mounting angles stay at 0000
    // because the virtual inertial sensor is aligned with the vehicle frame.
    value("Navigation", "ERG_OVIP_ATT_DG_WHEEL_DIAMETER", "019D"),
    value("Navigation", "ERG_OVIP_ATT_DG_TICKS_REVOLUTION", "30"),
    value("Navigation", "ERG_OVIP_ATT_DG_VHL_WIDTH", "0626"),
    // Connectivity: Bluetooth (`BT_CITROEN`), CarPlay, Android Auto, MirrorLink (`citroen`),
    // Wi-Fi, and voice recognition triggers (`SVR_*`).
    flag("Bluetooth", "ERG_OVIP_BTEL_BT"),
    flag("Bluetooth", "ERG_OVIP_APW_BTEL_OPTION_BLUETOOTH_000"),
    value(
        "Bluetooth",
        "ERG_OVIP_BT_NAME",
        "42545F434954524F454E0000000000000000000000000000000000000000",
    ),
    flag("CarPlay", "ERG_OVIP_DZR_BTEL_DIPO_ON_OFF_000"),
    flag("Android Auto", "ERG_OVIP_EEN_BTEL_AAP_ON_OFF_000"),
    flag("MirrorLink", "ERG_DUZ_BTEL_DIAG_ML_ON_OFF_000"),
    value(
        "MirrorLink",
        "ERG_OVIP_DIAG_ML_MANUFACTURER",
        "636974726F656E20202020202020202020202020202020202020202020202020",
    ),
    flag("Voice", "ERG_OVIP_SVR_APPLE_DIPO"),
    flag("Voice", "ERG_OVIP_SVR_APPLE_SIRI_EF"),
    flag("Voice", "ERG_OVIP_SVR_OTHERS"),
    flag("Voice", "ERG_OVIP_SVR_SAMSUNG_SVOICE"),
    flag("Voice", "ERG_OVIP_SVR_SPEED_LIMIT_ACTIVIATION"),
    flag("Voice", "ERG_OVIP_SVR_MIRRORLINK"),
    // Orange, red, blue and brown, with `04` as coded in the reference car.
    flag("Themes", "ERG_OVIP_DRT_BTEL_MENU_AMBIANCE_1_000"),
    flag("Themes", "ERG_OVIP_DRS_BTEL_MENU_AMBIANCE_2_000"),
    flag("Themes", "ERG_OVIP_DRR_BTEL_MENU_AMBIANCE_3_000"),
    flag("Themes", "ERG_OVIP_DRQ_BTEL_MENU_AMBIANCE_4_000"),
    value("Themes", "ERG_DSH_BTEL_AMBIANCE_DEFAULT_000", "04"),
    // Steering-wheel controls: State 13 (Transversal — AEE2010, matching the 4-zone wheel).
    value("Steering wheel", "ERG_OVIP_DVB_BTEL_CMD_TYP_000", "0C"),
    // Driving aids: 10-slot numbering from the reference car (`1` CityPark [hidden], `2` CAFR,
    // `3` 360° camera [unemulated], `4` ACC [hidden], `5` LKA, `6` STT, `7` AAS, `8` SAM,
    // `9` ASR, `10` DSGi). AFIL is explicitly off (overriding the firmware default).
    flag_off("Driving aids", "ERG_OVIP_D8N_BTEL_ATT_DG_AFIL_PUSH_000"),
    value("Driving aids", "ERG_OVIP_DMV_BTEL_DG_AFIL_PUSH_PANEL_000", "00"),
    value("Driving aids", "ERG_OVIP_DMK_BTEL_DG_AFIL_PUSH_POS_000", "00"),
    flag("Driving aids", "ERG_OVIP_D8L_BTEL_ATT_DG_CAFR_PUSH_000"),
    value("Driving aids", "ERG_OVIP_DMO_BTEL_DG_CAFR_PUSH_POS_000", "02"),
    flag("Driving aids", "ERG_DM9_BTEL_DAT_DG_LKA_PUSH_LED_000"),
    value("Driving aids", "ERG_DML_BTEL_DG_LKA_PUSH_POS_000", "05"),
    flag("Driving aids", "ERG_D8T_BTEL_ATT_DG_STT_PUSH_000"),
    value("Driving aids", "ERG_DMQ_BTEL_DG_STT_PUSH_LED_POS_000", "06"),
    flag("Driving aids", "ERG_OVIP_DUL_BTEL_AAS_PUSH_LED_000"),
    value("Driving aids", "ERG_OVIP_DMX_BTEL_DG_AAS_PUSH_PANEL_000", "00"),
    value("Driving aids", "ERG_OVIP_DMM_BTEL_DG_AAS_PUSH_POS_000", "07"),
    flag("Driving aids", "ERG_D8P_BTEL_ATT_DG_SAM_PUSH_000"),
    value("Driving aids", "ERG_DMG_BTEL_DG_SAM_PUSH_POS_000", "08"),
    flag("Driving aids", "ERG_OVIP_BTEL_ASR_PUSH_LED_000"),
    value("Driving aids", "ERG_OVIP_BTEL_ASR_PUSH_LED_POS_000", "09"),
    value("Driving aids", "ERG_OVIP_DRG_BTEL_INIT_DSGI_001", "01"),
    value("Driving aids", "ERG_OVIP_DMI_BTEL_DG_DGSI_PUSH_POS_000", "0A"),
    // Cruise control (40–180 km/h), speed limiter (30–180 km/h), adaptive cruise and ARTIV.
    value("Driving aids", "ERG_DRK_BTEL_XVV_MAX_000", "B4"),
    value("Driving aids", "ERG_DRL_BTEL_XVV_MIN_000", "28"),
    value("Driving aids", "ERG_DSI_BTEL_LVV_MAX_000", "B4"),
    value("Driving aids", "ERG_DSJ_BTEL_LVV_MIN_000", "1E"),
    value("Driving aids", "ERG_DSK_BTEL_RVV_MAX_000", "B4"),
    value("Driving aids", "ERG_DSL_BTEL_RVV_MIN_000", "28"),
    flag("Driving aids", "ERG_DSV_BTEL_CONF_RVVI_000"),
    value("Driving aids", "ERG_OVIP_E4J_BTEL_RVV_RVVI_PUSH_LED_PO_000", "04"),
    value("Driving aids", "ERG_DSX_BTEL_RLVV_SELECTION_000", "00"),
    flag_off("Driving aids", "ERG_E03_BTEL_XVV_STOPADJUST_000"),
    value("Driving aids", "ERG_OVIP_DMU_BTEL_DG_ARTIV_PUSH_PANEL_000", "01"),
    flag("Driving aids", "ERG_OVIP_DNH_BTEL_DAT_DG_DRIVE_IVTRA_000"),
    flag("Driving aids", "ERG_OVIP_DN0_BTEL_DG_MPD_PUSH_PANEL_000"),
    flag("Driving aids", "ERG_DOB_BTEL_DG_ACV_PUSH_PANEL_000"),
    // Without DSF the category tiles still appear, but the unit ignores the BSI's rows.
    flag("Vehicle settings", "ERG_OVIP_DSF_BTEL_VEHICLE_000"),
    // The Drive application enumerates categories and the items in each category
    // separately (EVehicleFamilyNameValues and EFamilyItemNameValues).
    value("Driving lights", "ERG_OVIP_DRU_BTEL_FAMILY_NAME_1_000", "04"),
    value("Driving lights", "ERG_DSA_BTEL_NOM_ITEM1_FAMILLE__1_000", "05"),
    value("Driving lights", "ERG_OVIP_DSB_BTEL_NOM_ITEM2_FAMILLE__1_000", "01"),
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
    value("Safety", "ERG_DS1_BTEL_NOM_ITEM1_FAMILLE__4_000", "00"),
    value("Safety", "ERG_DS0_BTEL_NOM_ITEM2_FAMILLE__4_000", "1C"),
    value("Safety", "ERG_DRZ_BTEL_NOM_ITEM3_FAMILLE__4_000", "18"),
    // Radio, Audio and ATB speaker routing (DAB explicitly off, matching HWINFO DAB=010000).
    value("Radio", "ERG_OIP_BRS_CODING_DAB", "00"),
    flag("Radio", "ERG_B8C_BTEL_AM_000"),
    value("Radio", "ERG_B8P_BTEL_NB_ANTENNE_000", "01"),
    value("Radio", "ERG_BFO_BTEL_ANTENNE_1_000", "01"),
    value("Radio", "ERG_BFP_BTEL_ANTENNE_2_000", "01"),
    value("Radio", "ERG_BT9_BTEL_ATT_DG_SID_000", "3A"),
    value("Radio", "ERG_BTEL_ATT_DG_RAD_NUM_SEUIL_000", "11"),
    value("Audio", "ERG_OVIP_AWG_BTEL_ENT_AUDIO_000", "01"),
    flag("Audio", "ERG_OVIP_ED3_BTEL_MOOD_GRID_000"),
    flag("Audio", "ERG_OVIP_EGQ_BTEL_AUDIO_PRESET_LIVE_000"),
    flag("Audio", "ERG_OVIP_BTEL_ATT_DG_AVC_000"),
    value("Audio", "ERG_OVIP_DER_BTEL_SPEED_SVR", "FE"),
    flag("Audio", "ERG_OVIP_BTEL_ICALL_VHL_SPEAKER_000"),
    // The firmware's default (`04`) is too large for its bits in the coding's zones.
    value("Audio", "ERG_OVIP_BTEL_LOI_DX_000", "01"),
    value("Audio", "ERG_OVIP_BTEL_PARAM_EFF_COLOR_MOTE_000", "01"),
    // The web portal's icon needs both flags. The reference car has the browser (`BZ3`) off, which
    // greys the icon out: the one intended difference.
    flag("Web portal", "ERG_OVIP_BZ3_BTEL_ATT_DG_INTERNET_000"),
    flag("Web portal", "ERG_OVIP_EHT_BTEL_CONF_WEB_PORTAL_001"),
    value("Web portal", "ERG_OVIP_D2E_BTEL_ATT_DG_CONF_INTERNET_001", "0001"),
    value("Web portal", "ERG_OVIP_BZ8_BTEL_VERR_INTERNET_000", "00"),
    flag("Wi-Fi", "ERG_DTU_BTEL_CONNECT_WIFI_CLI_000"),
    flag("Wi-Fi", "ERG_DTW_BTEL_CONNECT_WIFI_AP_000"),
    flag("Wi-Fi", "ERG_DUU_BTEL_HW_WIFI_000"),
    flag("Wi-Fi", "ERG_E2R_BTEL_OPTION_WIFI_000"),
    // Two independent temperature zones, blower controls, and the status bar readout.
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
    flag("Climate", "ERG_OVIP_DFQ_BTEL_AIRFLOW_BY_LEVEL_000"),
    flag("Climate", "ERG_OVIP_DFZ_BTEL_AIRFLOW_BY_INC_000"),
    flag("Climate", "ERG_OVIP_DFW_BTEL_AIRFLOW_DIR_ADJUST_000"),
];

fn car() -> impl Iterator<Item = DefaultValue> {
    Language::ALL
        .iter()
        .copied()
        .map(|lang| match lang {
            // 26 languages enabled in the reference car; Simplified Chinese stays off.
            Language::SimplifiedChinese => flag_off("Languages", lang.switch()),
            _ => flag("Languages", lang.switch()),
        })
        .chain(CAR.iter().copied())
}

fn invalid(key: &str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, format!("invalid vehicle coding for {key}"))
}

fn valid(value: &str, size: usize) -> bool {
    size != 0
        && size.checked_mul(2) == Some(value.len())
        && value.bytes().all(|b| b.is_ascii_hexdigit())
}

/// The public resource table identifies a ten-byte hardware record (`0x4005` in HWINFO).
/// Merge the reference car's variant bits (`04 03 1D 00…`, which include byte 2 bit 2 `0x04`
/// `VOICEREC` and bit 3 `0x08` `MIRRORLINK`) while preserving any additional bits already present
/// in the package.
fn hardware_variants(descriptor: &Value, data: &str) -> Option<String> {
    const VARIANT_BYTES: usize = CAR_VARIANTS.len();
    if descriptor["permission"] != "RO"
        || descriptor["storage"] != "hwinfo"
        || data.len() != 2 * VARIANT_BYTES
    {
        return None;
    }
    let mut out = String::with_capacity(2 * VARIANT_BYTES);
    for (idx, &car_byte) in CAR_VARIANTS.iter().enumerate() {
        let byte = u8::from_str_radix(&data[2 * idx..2 * idx + 2], 16).expect("validated hex");
        out.push_str(&format!("{:02X}", byte | car_byte));
    }
    Some(out)
}

/// Only the editable entries take part in the sidebar and its resets.
pub(super) struct Resources {
    /// The switches and calibration values the user can change.
    pub editable: Catalogue,
    /// What the user can't change: what is fitted to the emulated unit, and what follows from the
    /// editable settings ([`zones::derive`]).
    pub fixed: Coding,
}

pub(super) fn catalogue(table: &str, factory: &str, defaults: &str) -> io::Result<Resources> {
    let table: Value = serde_json::from_str(table)?;
    let factory: Value = serde_json::from_str(factory)?;
    let defaults: Value = serde_json::from_str(defaults)?;
    let car: BTreeMap<_, _> = car().map(|item| (item.key, item)).collect();
    let mut editable = Catalogue::new();
    let mut fixed = Coding::new();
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
            if let Some(variants) = hardware_variants(descriptor, data) {
                fixed.insert(key.clone(), variants);
            }
            continue;
        }
        if zones::is_derived(key) {
            fixed.insert(key.clone(), data.to_ascii_uppercase());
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
    Ok(Resources { editable, fixed })
}

/// What the editor can show for the package built at startup.
#[derive(Debug)]
pub struct CodingReport {
    /// Factory and car values before applying any saved changes.
    pub catalogue: Catalogue,
    /// Saved keys absent from the firmware or with values it cannot use. Without those that follow
    /// from others: they were editable once.
    pub ignored: Vec<String>,
}

pub(super) fn effective(resources: Resources, changes: &Coding) -> (Coding, CodingReport) {
    let Resources { editable: catalogue, fixed } = resources;
    let mut values: Coding =
        catalogue.iter().map(|(key, entry)| (key.clone(), entry.car.clone())).collect();
    values.extend(fixed);
    let mut ignored = Vec::new();
    for (key, data) in changes {
        if catalogue.get(key).is_some_and(|entry| entry.accepts(data)) {
            values.insert(key.clone(), data.to_ascii_uppercase());
        } else if !zones::is_derived(key) {
            ignored.push(key.clone());
        }
    }
    zones::derive(&mut values);
    (values, CodingReport { catalogue, ignored })
}

#[cfg(test)]
pub(super) fn car_key_sizes() -> impl Iterator<Item = (&'static str, usize)> {
    car().map(|item| (item.key, item.data.len() / 2))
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
            assert!(resources.fixed.is_empty());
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
        assert_eq!(resources.fixed[VARIANTS], "AFCFFF11223344556677");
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
    fn zones_and_copies_follow_the_editable_settings() {
        let zone = "ERG_OVIP_SSW_TELECODING_FCT_ASR";
        let button = "ERG_OVIP_BTEL_ASR_PUSH_LED_000";
        let copy = "ERG_OVIP_E7Z_BTEL_ASR_PUSH_LED_000";
        let keys = [zone, button, copy];
        let table: serde_json::Map<_, _> = keys
            .map(|key| (key.to_owned(), serde_json::json!({"permission":"RW","max_size":"1"})))
            .into_iter()
            .collect();
        let factory: serde_json::Map<_, _> = keys
            .map(|key| (key.to_owned(), serde_json::json!({"size":"1","data":"00"})))
            .into_iter()
            .collect();
        let [table, factory] =
            [table, factory].map(|map| serde_json::json!({"resources": map}).to_string());
        let values = |changes: &[(&str, &str)]| {
            let changes =
                changes.iter().map(|(key, value)| ((*key).into(), (*value).into())).collect();
            let (values, report) = effective(catalogue(&table, &factory, "{}").unwrap(), &changes);
            assert_eq!(report.catalogue.keys().collect::<Vec<_>>(), [button]);
            assert!(report.ignored.is_empty());
            keys.map(|key| values[key].clone())
        };
        assert_eq!(values(&[]), ["01", "01", "01"]);
        // Saved when zones and copies were still editable.
        assert_eq!(values(&[(copy, "00"), (zone, "FF")]), ["01", "01", "01"]);
        assert_eq!(values(&[(button, "00"), (copy, "01")]), ["00", "00", "00"]);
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
    fn cluster_video_dimensions_match_cluster_display_mode_constants() {
        let hex_u16 = |key: &str| {
            let entry =
                CAR.iter().find(|v| v.key == key).unwrap_or_else(|| panic!("missing {key}"));
            u16::from_str_radix(entry.data, 16).expect("valid 16-bit hex")
        };
        assert_eq!(
            hex_u16("ERG_OVIP_EXPORT_NAV_VIDEO_FENETRE_WIDTH"),
            nac_vuc::can::ClusterDisplayMode::WINDOW_WIDTH_PX
        );
        assert_eq!(
            hex_u16("ERG_OVIP_EXPORT_NAV_VIDEO_FENETRE_HEIGHT"),
            nac_vuc::can::ClusterDisplayMode::WINDOW_HEIGHT_PX
        );
        assert_eq!(
            hex_u16("ERG_OVIP_EXPORT_NAV_VIDEO_FULL_WIDTH"),
            nac_vuc::can::ClusterDisplayMode::FULL_WIDTH_PX
        );
        assert_eq!(
            hex_u16("ERG_OVIP_EXPORT_NAV_VIDEO_FULL_HEIGHT"),
            nac_vuc::can::ClusterDisplayMode::FULL_HEIGHT_PX
        );
    }

    #[test]
    fn car_keys_are_unique_and_valid_even_hex() {
        let mut seen = std::collections::BTreeSet::new();
        for item in car() {
            assert!(seen.insert(item.key), "duplicate car coding key {}", item.key);
            assert!(item.data.len() >= 2 && item.data.len().is_multiple_of(2), "{}", item.key);
            assert!(valid(item.data, item.data.len() / 2), "invalid hex for {}", item.key);
        }
    }

    #[test]
    fn car_coding_satisfies_mirrorlink_hardware_and_feature_requirements() {
        let ml_switch = "ERG_DUZ_BTEL_DIAG_ML_ON_OFF_000";
        let table = serde_json::json!({"resources": {
            HWCONFIG: {"permission": "RO", "storage": "hwinfo", "max_size": "10"},
            VARIANTS: {"permission": "RO", "storage": "hwinfo", "max_size": "10"},
            ml_switch: {"permission": "RW", "max_size": "1"},
        }});
        let factory = serde_json::json!({"resources": {
            HWCONFIG: {"size": "10", "data": "00".repeat(10)},
            VARIANTS: {"size": "10", "data": "00".repeat(10)},
            ml_switch: {"size": "1", "data": "00"},
        }});
        let resources = catalogue(&table.to_string(), &factory.to_string(), "{}").unwrap();
        let (values, report) = effective(resources, &Coding::new());
        assert!(report.ignored.is_empty());

        let byte = |hex: &str, idx: usize| {
            assert_eq!(hex.len(), 20);
            u8::from_str_radix(&hex[2 * idx..2 * idx + 2], 16).unwrap()
        };

        let hwconfig = &values[HWCONFIG];
        assert_eq!(
            byte(hwconfig, 1),
            0x04,
            "HWCONFIG byte 1 must carry capability schema version 4"
        );
        assert_ne!(
            byte(hwconfig, 2) & 0x01,
            0,
            "HWCONFIG byte 2 bit 0 (WIFI) must be set for MirrorLink"
        );

        let variants = &values[VARIANTS];
        assert_eq!(byte(variants, 1), 0x03, "VARIANTS byte 1 must carry feature schema version 3");
        assert_ne!(byte(variants, 2) & 0x08, 0, "VARIANTS byte 2 bit 3 (MIRRORLINK) must be set");

        assert!(report.catalogue[ml_switch].flag);
        assert_eq!(values[ml_switch], "01");
    }

    #[test]
    fn car_coding_enables_engineering_mode_for_sem_application() {
        let key = "ERG_OVIP_DTR_BTEL_ENGINEERING_MODE_000";
        let table = serde_json::json!({"resources": {
            key: {
                "responsible": "ovip-core-ssw-diag-telecoding",
                "permission": "RW",
                "max_size": "1",
            },
        }});
        let factory = serde_json::json!({"resources": {
            key: {"size": "1", "data": "00"},
        }});
        let resources = catalogue(&table.to_string(), &factory.to_string(), "{}").unwrap();
        let (values, report) = effective(resources, &Coding::new());
        assert!(report.ignored.is_empty());
        assert!(report.catalogue[key].flag);
        assert_eq!(report.catalogue[key].factory, "00");
        assert_eq!(values[key], "01");
    }

    #[test]
    fn car_coding_sets_dead_reckoning_wheel_geometry_and_leaves_mounting_angles_zero() {
        let find = |key: &str| CAR.iter().find(|v| v.key == key);
        let diam = find("ERG_OVIP_ATT_DG_WHEEL_DIAMETER").expect("wheel diameter key");
        let ticks = find("ERG_OVIP_ATT_DG_TICKS_REVOLUTION").expect("ticks per rev key");
        let width = find("ERG_OVIP_ATT_DG_VHL_WIDTH").expect("track width key");
        assert!(!diam.flag && diam.data == "019D");
        assert!(!ticks.flag && ticks.data == "30");
        assert!(!width.flag && width.data == "0626");
        for axis in ["X", "Y", "Z"] {
            let key = format!("ERG_OVIP_ATT_DG_SYSTEM_MOUTING_ANGLE_{axis}");
            assert!(find(&key).is_none(), "{key} must stay at firmware 0000 for aligned IMU");
        }
    }
}
