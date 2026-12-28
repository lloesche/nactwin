//! The coding's zones: packed copies of the coding's settings.
//!
//! The unit stores its coding twice. Its programs read the single settings; diagnostic tools read
//! and write zones, each of which packs several settings into a few bytes. The unit's coding
//! service keeps the two in step. The emulator installs the settings' values itself, so it has to
//! work out the zones from them.
//!
//! The table is that of firmware 21.08.90.52.

use super::coding::Coding;

/// One zone.
struct Zone {
    /// The resource the unit stores it in.
    resource: &'static str,
    contents: Contents,
}

enum Contents {
    /// The bits of each setting: the zone's byte, the bits in it, and the resource whose first byte
    /// they are. Where several settings have the same bits, the first one leads: the others are its
    /// copies.
    Packed(&'static [(usize, u8, &'static str)]),
    /// All bytes of one resource.
    Copy(&'static str),
}

/// Whether the value of `resource` follows from others ([`derive`]): that of a zone, or of a
/// setting that has the same bits in its zone as an earlier one.
pub fn is_derived(resource: &str) -> bool {
    ZONES.iter().any(|zone| {
        zone.resource == resource
            || match zone.contents {
                Contents::Packed(settings) => copies(settings).any(|(copy, _)| copy == resource),
                Contents::Copy(_) => false,
            }
    })
}

/// Gives everything in `values` that [`is_derived`] its value. A zone's bits without a setting stay
/// as they are, and a setting's value that is too large for its bits (as some of the firmware's
/// defaults are) is cut there.
pub fn derive(values: &mut Coding) {
    for zone in ZONES {
        match zone.contents {
            Contents::Copy(setting) => copy(values, setting, zone.resource),
            Contents::Packed(settings) => {
                for (copied, leader) in copies(settings) {
                    copy(values, leader, copied);
                }
                pack(values, zone.resource, settings);
            }
        }
    }
}

/// The settings that have the same bits as an earlier one, each with that one.
fn copies(
    settings: &'static [(usize, u8, &'static str)],
) -> impl Iterator<Item = (&'static str, &'static str)> {
    settings.iter().enumerate().filter_map(|(index, &(byte, bits, setting))| {
        let leader = settings[..index].iter().find(|(b, m, _)| (*b, *m) == (byte, bits))?;
        Some((setting, leader.2))
    })
}

/// Copies a value to another resource of the same size, if the firmware has both.
fn copy(values: &mut Coding, from: &str, to: &str) {
    let Some(value) = values.get(from).cloned() else { return };
    if let Some(target) = values.get_mut(to).filter(|target| target.len() == value.len()) {
        *target = value;
    }
}

fn pack(values: &mut Coding, zone: &str, settings: &[(usize, u8, &str)]) {
    let Some(packed) = values.get(zone) else { return };
    let mut packed = bytes(packed);
    for &(byte, bits, setting) in settings {
        let value = values.get(setting).and_then(|value| bytes(value).first().copied());
        if let (Some(target), Some(value)) = (packed.get_mut(byte), value) {
            *target = *target & !bits | value << bits.trailing_zeros() & bits;
        }
    }
    let packed = packed.iter().map(|byte| format!("{byte:02X}")).collect();
    values.insert(zone.to_owned(), packed);
}

/// The bytes of a value, which is valid hex.
fn bytes(hex: &str) -> Vec<u8> {
    let digit = |digit: u8| (digit as char).to_digit(16).expect("validated hex") as u8;
    let (pairs, _) = hex.as_bytes().as_chunks();
    pairs.iter().map(|&[high, low]| digit(high) << 4 | digit(low)).collect()
}

const ZONES: &[Zone] = &[
    Zone {
        resource: "ERG_OVIP_SSW_TELECODING_FCT_AAS",
        contents: Contents::Packed(&[
            (0, 0x80, "ERG_OVIP_D8R_BTEL_ATT_DG_AAS_PUSH_000"),
            (0, 0x40, "ERG_OVIP_DMX_BTEL_DG_AAS_PUSH_PANEL_000"),
            (0, 0x3e, "ERG_OVIP_DMM_BTEL_DG_AAS_PUSH_POS_000"),
            (0, 0x01, "ERG_OVIP_DUL_BTEL_AAS_PUSH_LED_000"),
            (1, 0xc0, "ERG_OVIP_AKS_BTEL_AAS_000"),
        ]),
    },
    Zone {
        resource: "ERG_OVIP_SSW_TELECODING_FCT_AFIL",
        contents: Contents::Packed(&[
            (0, 0x80, "ERG_OVIP_D8N_BTEL_ATT_DG_AFIL_PUSH_000"),
            (0, 0x40, "ERG_OVIP_DMV_BTEL_DG_AFIL_PUSH_PANEL_000"),
            (0, 0x3e, "ERG_OVIP_DMK_BTEL_DG_AFIL_PUSH_POS_000"),
        ]),
    },
    Zone {
        resource: "ERG_OVIP_SSW_TELECODING_FCT_ARTIV",
        contents: Contents::Packed(&[
            (0, 0x40, "ERG_OVIP_D8M_BTEL_ATT_DG_ARTIV_PUSH_000"),
            (0, 0x20, "ERG_OVIP_DMU_BTEL_DG_ARTIV_PUSH_PANEL_000"),
            (0, 0x1f, "ERG_OVIP_DMX_BTEL_DG_ARTIV_PUSH_POS_000"),
            (1, 0xc0, "ERG_OVIP_DOE_BTEL_DAT_DG_ARTIV_PUSHES_000"),
            (1, 0x20, "ERG_OVIP_DNH_BTEL_DAT_DG_DRIVE_IVTRA_000"),
        ]),
    },
    Zone {
        resource: "ERG_OVIP_SSW_TELECODING_FCT_AUDIO",
        contents: Contents::Packed(&[
            (0, 0xe0, "ERG_OVIP_BT6_BTEL_ATT_DG_HIFI_000"),
            (0, 0x04, "ERG_OVIP_B8J_BTEL_FADER_000"),
            (0, 0x02, "ERG_OVIP_DSE_BTEL_SOUNDHARMONY_000"),
            (0, 0x01, "ERG_OVIP_DTT_BTEL_NB_MICRO_000"),
            (1, 0xff, "ERG_OVIP_DER_BTEL_SPEED_SVR"),
            (2, 0x80, "ERG_OVIP_BTEL_OPTION_COLORATION_MO_000"),
            (2, 0x40, "ERG_OVIP_BTEL_TYPE_COLOR_MOTEUR_001"),
            (2, 0x30, "ERG_OVIP_BTEL_PARAM_EFF_COLOR_MOTE_000"),
            (2, 0x0c, "ERG_OVIP_BTEL_LOI_DX_000"),
            (2, 0x02, "ERG_OVIP_BTEL_ACQ_IHM_COLOR_000"),
            (2, 0x01, "ERG_OVIP_BTEL_ATT_DG_AVC_000"),
            (3, 0x80, "ERG_OVIP_BTEL_OPTION_EXPORT_MEDIA_000"),
            (3, 0x60, "ERG_OVIP_BTEL_TYPE_EXPORT_MEDIA_000"),
            (3, 0x18, "ERG_OVIP_BTEL_TYPE_EXP_MEDIA_CAN_000"),
            (3, 0x04, "ERG_OVIP_BTEL_AMPLI_SURRND_BY_CDC_000"),
            (3, 0x02, "ERG_OVIP_BTEL_CENTRAL_SPK_SETTING_000"),
        ]),
    },
    Zone {
        resource: "ERG_OVIP_SSW_TELECODING_FCT_AVP",
        contents: Contents::Packed(&[
            (0, 0x40, "ERG_OVIP_PVC_PUSH_PANEL"),
            (0, 0x3e, "ERG_OVIP_PVC_PUSH_POS"),
            (1, 0x80, "ERG_OVIP_PVC_PUSH"),
            (1, 0x40, "ERG_OVIP_PVC_MENU"),
            (1, 0x20, "ERG_OVIP_VISIOPARK_LEGAL"),
            (1, 0x18, "ERG_OVIP_PVC_TYPE"),
            (1, 0x04, "ERG_OVIP_PANORAMIC_VC"),
        ]),
    },
    Zone {
        resource: "ERG_OVIP_SSW_TELECODING_FCT_AVR",
        contents: Contents::Packed(&[
            (0, 0x80, "ERG_OVIP_DR3_BTEL_REAR_VC_000"),
            (0, 0x20, "ERG_OVIP_DUB_BTEL_RVC_LEGAL_000"),
            (0, 0x10, "ERG_OVIP_DUC_BTEL_RVC_REF_000"),
        ]),
    },
    Zone {
        resource: "ERG_OVIP_SSW_TELECODING_FCT_BT",
        contents: Contents::Packed(&[
            (0, 0x80, "ERG_OVIP_BTEL_BT"),
            (0, 0x40, "ERG_OVIP_APW_BTEL_OPTION_BLUETOOTH_000"),
        ]),
    },
    Zone {
        resource: "ERG_OVIP_SSW_TELECODING_FCT_BTEL",
        contents: Contents::Packed(&[
            (0, 0x80, "ERG_OVIP_AD4_BTEL_T_EXT_000"),
            (0, 0x78, "ERG_OVIP_D32_BTEL_TYPE_ENERGIE_000"),
            (0, 0x04, "ERG_OVIP_DNY_BTEL_OPTION_SD_MEDIA_EVO_000"),
            (0, 0x02, "ERG_OVIP_DMD_BTEL_DAT_DG_WELCOMEPAGE_C_000"),
            (2, 0xe0, "ERG_OVIP_DME_BTEL_DAT_DG_BRAND_CFG_000"),
            (2, 0x10, "ERG_OVIP_DK3_BTEL_SMARTAPPS_000"),
            (3, 0xf0, "ERG_OVIP_DRE_BTEL_THEME_DEFAULT_000"),
            (4, 0x80, "ERG_OVIP_DSF_BTEL_VEHICLE_000"),
            (4, 0x60, "ERG_DSG_BTEL_OUTLINE_000"),
            (4, 0x10, "ERG_DUZ_BTEL_DIAG_ML_ON_OFF_000"),
            (5, 0xff, "ERG_OVIP_HMI_DAT_DG_ICE_WARNING_TEMP"),
            (6, 0x80, "ERG_OVIP_DZK_BTEL_DRIVER_REST_CFG_000"),
            (6, 0x40, "ERG_OVIP_BSZ_BTEL_ATT_DG_JDA_000"),
            (6, 0x20, "ERG_OVIP_DZR_BTEL_DIPO_ON_OFF_000"),
            (6, 0x20, "ERG_OIP_MMS_IPOD_USE_HOST_MODE"),
            (6, 0x1e, "ERG_OVIP_E3W_BTEL_DAT_DG_CARLINE_002"),
            (8, 0xc0, "ERG_OVIP_E5B_BTEL_DOORS_TYPE_001"),
            (8, 0x18, "ERG_OVIP_E88_BTEL_ODS_TYPE_000"),
            (8, 0x04, "ERG_OVIP_EIO_BTEL_PERSO_CFG_000"),
        ]),
    },
    Zone {
        resource: "ERG_OVIP_SSW_TELECODING_FCT_CAFR",
        contents: Contents::Packed(&[
            (0, 0x80, "ERG_OVIP_D8L_BTEL_ATT_DG_CAFR_PUSH_000"),
            (0, 0x40, "ERG_OVIP_DMZ_BTEL_DG_CAFR_PUSH_PANEL_000"),
            (0, 0x3e, "ERG_OVIP_DMO_BTEL_DG_CAFR_PUSH_POS_000"),
        ]),
    },
    Zone {
        resource: "ERG_OVIP_SSW_TELECODING_FCT_CHANGER_CD",
        contents: Contents::Packed(&[(0, 0x80, "ERG_OVIP_ACS_BTEL_CDC_000")]),
    },
    Zone {
        resource: "ERG_OVIP_SSW_TELECODING_FCT_CHECK",
        contents: Contents::Packed(&[(0, 0x80, "ERG_OVIP_DMB_BTEL_DAT_DG_CHECK_PUSH_000")]),
    },
    Zone {
        resource: "ERG_OVIP_SSW_TELECODING_FCT_CITYPARK",
        contents: Contents::Packed(&[
            (0, 0x80, "ERG_OVIP_D8Q_BTEL_ATT_DG_CITYPARK_PUSH_000"),
            (0, 0x60, "ERG_OVIP_D7L_BTEL_ATT_DG_CFG_CITYPARK_000"),
            (0, 0x1f, "ERG_OVIP_DMH_BTEL_DG_CPAS_PUSH_POS_000"),
            (1, 0x80, "ERG_OVIP_DMH_BTEL_DG_CPAS_PUSH_PANEL_000"),
            (1, 0x10, "ERG_OVIP_DR4_BTEL_CONF_DOP_000"),
        ]),
    },
    Zone {
        resource: "ERG_OVIP_SSW_TELECODING_FCT_CLIM",
        contents: Contents::Packed(&[
            (0, 0x80, "ERG_OVIP_DG5_BTEL_CLIM_ACTIVATION_000"),
            (0, 0x40, "ERG_OVIP_BTEL_ATT_DG_TYPE_MIX_000"),
            (0, 0x20, "ERG_OVIP_D90_BTEL_ATT_DG_PRES_AQS_000"),
            (0, 0x10, "ERG_OVIP_D8Z_BTEL_ATT_DG_PRES_CLIM_AR_000"),
            (0, 0x08, "ERG_OVIP_D8W_BTEL_ATT_DG_PRES_RECYCL_000"),
            (0, 0x04, "ERG_OVIP_D9Y_BTEL_ATT_DG_PRES_TYPAGE_000"),
            (0, 0x01, "ERG_OVIP_DBH_BTEL_ATT_DG_TYPE_DIST_000"),
            (1, 0xe0, "ERG_OVIP_DBD_BTEL_ATT_DG_TYPE_CLIM_001"),
            (1, 0x10, "ERG_OVIP_DBI_BTEL_ATT_DG_PRES_AC_MAX_000"),
            (1, 0x08, "ERG_OVIP_DFP_BTEL_ENERGY_SAVER_PUSH_000"),
            (1, 0x04, "ERG_OVIP_DFQ_BTEL_AIRFLOW_BY_LEVEL_000"),
            (1, 0x02, "ERG_OVIP_DFZ_BTEL_AIRFLOW_BY_INC_000"),
            (1, 0x01, "ERG_OVIP_DFW_BTEL_AIRFLOW_DIR_ADJUST_000"),
            (2, 0x80, "ERG_OVIP_DFV_BTEL_TEMP_ADJUST_000"),
            (2, 0x40, "ERG_OVIP_DFY_BTEL_CLIM_AUTO_000"),
            (2, 0x01, "ERG_OVIP_DUR_BTEL_CLIM_PRECOND_000"),
            (3, 0x20, "ERG_OVIP_E2I_BTEL_CLIM_RECALL_INFO_000"),
            (3, 0x18, "ERG_OVIP_DBE_BTEL_ATT_DG_PRES_MONO_000"),
            (3, 0x04, "ERG_OVIP_E8M_BTEL_CLIM_OFF_BUTTON_000"),
        ]),
    },
    Zone {
        resource: "ERG_OVIP_SSW_TELECODING_FCT_DSG",
        contents: Contents::Packed(&[
            (0, 0x80, "ERG_OVIP_DRG_BTEL_INIT_DSGI_001"),
            (0, 0x40, "ERG_OVIP_DMT_BTEL_DG_DGSI_PUSH_PANEL_000"),
            (0, 0x3e, "ERG_OVIP_DMI_BTEL_DG_DGSI_PUSH_POS_000"),
        ]),
    },
    Zone {
        resource: "ERG_OVIP_SSW_TELECODING_FCT_ECRAN_PRINCIPAL",
        contents: Contents::Packed(&[(0, 0x78, "ERG_OVIP_DBM_BTEL_ATT_DG_CHX_CAL_ECRAN_000")]),
    },
    Zone {
        resource: "ERG_OVIP_SSW_TELECODING_FCT_ECRAN_SECONDAIRE",
        contents: Contents::Packed(&[(0, 0xff, "ERG_OVIP_DBZ_BTEL_ATT_DG_ECRAN_SECOND_000")]),
    },
    Zone {
        resource: "ERG_OVIP_SSW_TELECODING_FCT_HDC",
        contents: Contents::Packed(&[(0, 0xf0, "ERG_OVIP_DVB_BTEL_CMD_TYP_000")]),
    },
    Zone {
        resource: "ERG_OVIP_SSW_TELECODING_FCT_HY",
        contents: Contents::Packed(&[
            (0, 0x80, "ERG_OVIP_DLZ_BTEL_ATT_DG_HY_PRESENT_000"),
            (0, 0x40, "ERG_OVIP_DT2_BTEL_HY_HISTO_PRESENT_000"),
            (0, 0x30, "ERG_OVIP_DOA_BTEL_DG_HY_BAT_HYST_DOWN_000"),
            (0, 0x0c, "ERG_OVIP_DO9_BTEL_DG_HY_BAT_HYST_UP_001"),
            (1, 0xff, "ERG_OVIP_DOC_BTEL_DAT_DG_HY_BAT_LEVEL0_000"),
            (2, 0xff, "ERG_OVIP_DO7_BTEL_DAT_DG_HY_BAT_LEVEL1_000"),
            (3, 0xff, "ERG_OVIP_DO6_BTEL_DAT_DG_HY_BAT_LEVEL2_000"),
            (4, 0xff, "ERG_OVIP_DO5_BTEL_DAT_DG_HY_BAT_LEVEL3_000"),
            (5, 0xff, "ERG_OVIP_DO4_BTEL_DAT_DG_HY_BAT_LEVEL4_000"),
            (6, 0xff, "ERG_OVIP_DO3_BTEL_DAT_DG_HY_BAT_LEVEL5_000"),
            (7, 0xff, "ERG_OVIP_DO2_BTEL_DAT_DG_HY_BAT_LEVEL6_000"),
            (8, 0xff, "ERG_OVIP_DO1_BTEL_DAT_DG_HY_BAT_LEVEL7_000"),
            (9, 0xff, "ERG_OVIP_DO0_BTEL_DAT_DG_HY_BAT_LEVEL8_000"),
            (10, 0xff, "ERG_OVIP_DNZ_BTEL_DAT_DG_HY_BAT_LEVEL9_000"),
        ]),
    },
    Zone {
        resource: "ERG_OVIP_SSW_TELECODING_FCT_INTERNET",
        contents: Contents::Packed(&[
            (0, 0x80, "ERG_OVIP_BZ3_BTEL_ATT_DG_INTERNET_000"),
            (0, 0x60, "ERG_OVIP_D2E_BTEL_ATT_DG_CONF_INTERNET_001"),
            (0, 0x10, "ERG_OVIP_EHT_BTEL_CONF_WEB_PORTAL_001"),
            (1, 0xff, "ERG_OVIP_BZ8_BTEL_VERR_INTERNET_000"),
        ]),
    },
    Zone {
        resource: "ERG_OVIP_SSW_TELECODING_FCT_MPD",
        contents: Contents::Packed(&[
            (0, 0x80, "ERG_OVIP_D8O_BTEL_ATT_DG_MPD_PUSH_POS_000"),
            (0, 0x7c, "ERG_OVIP_DMP_BTEL_DG_MPD_PUSH_POS_000"),
            (0, 0x02, "ERG_OVIP_DN0_BTEL_DG_MPD_PUSH_PANEL_000"),
        ]),
    },
    Zone {
        resource: "ERG_OVIP_SSW_TELECODING_FCT_NAV",
        contents: Contents::Packed(&[
            (0, 0x80, "ERG_OVIP_BT5_BTEL_ATT_DG_VITESSE_LIMIT_000"),
            (0, 0x40, "ERG_OVIP_D9G_BTEL_ATT_DG_EXP_NAV_CSR_000"),
            (0, 0x20, "ERG_OVIP_D9H_BTEL_ATT_DG_EXP_NAV_CAR_000"),
            (0, 0x10, "ERG_OVIP_D9I_BTEL_ATT_DG_EXP_NAV_JVAR_000"),
            (0, 0x08, "ERG_OVIP_BK6_BTEL_RADAR_000"),
            (0, 0x04, "ERG_OVIP_DM4_BTEL_ATT_DG_EXP_NAV_ILV_000"),
            (0, 0x02, "ERG_OVIP_DLD_BTEL_DG_EXP_NAV_JVRP16_000"),
            (0, 0x01, "ERG_OVIP_DT3_BTEL_DISPLAY_RISK_ALERT_000"),
            (1, 0xf0, "ERG_OVIP_BHC_BTEL_NB_SATELLITES_FLAG_000"),
            (3, 0xff, "ERG_OVIP_DT7_BTEL_SELECT_CAR_TO_NAV_000"),
        ]),
    },
    Zone {
        resource: "ERG_OVIP_SSW_TELECODING_FCT_RADIO",
        contents: Contents::Packed(&[
            (0, 0xe0, "ERG_AKT_BTEL_COUNTRY_000"),
            (0, 0x10, "ERG_B8C_BTEL_AM_000"),
            (0, 0x08, "ERG_B8P_BTEL_NB_ANTENNE_000"),
            (0, 0x04, "ERG_BFO_BTEL_ANTENNE_1_000"),
            (0, 0x02, "ERG_BFP_BTEL_ANTENNE_2_000"),
            (1, 0xff, "ERG_OVIP_BTA_BTEL_ATT_DG_RAD_SEUIL_000"),
            (2, 0xff, "ERG_BT9_BTEL_ATT_DG_SID_000"),
            (3, 0xc0, "ERG_DT4_BTEL_EXPORT_TUNER_000"),
        ]),
    },
    Zone {
        resource: "ERG_OVIP_SSW_TELECODING_FCT_RADIO_NUM",
        contents: Contents::Packed(&[
            (0, 0xff, "ERG_BTEL_ATT_DG_RAD_NUM_SEUIL_000"),
            (1, 0xc0, "ERG_BO5_BTEL_ATT_DG_RADIO_NUM_000"),
        ]),
    },
    Zone {
        resource: "ERG_OVIP_SSW_TELECODING_FCT_SAM",
        contents: Contents::Packed(&[
            (0, 0x80, "ERG_D8P_BTEL_ATT_DG_SAM_PUSH_000"),
            (0, 0x7c, "ERG_DMG_BTEL_DG_SAM_PUSH_POS_000"),
            (0, 0x02, "ERG_DMR_BTEL_DG_SAM_PUSH_PANEL_000"),
        ]),
    },
    Zone {
        resource: "ERG_OVIP_SSW_TELECODING_FCT_STT",
        contents: Contents::Packed(&[
            (0, 0x40, "ERG_D8T_BTEL_ATT_DG_STT_PUSH_000"),
            (0, 0x3e, "ERG_DMQ_BTEL_DG_STT_PUSH_LED_POS_000"),
            (0, 0x01, "ERG_DN1_BTEL_DG_STT_PUSH_PANEL_000"),
        ]),
    },
    Zone {
        resource: "ERG_OVIP_SSW_TELECODING_FCT_XVV",
        contents: Contents::Packed(&[
            (0, 0x80, "ERG_DTG_BTEL_XVV_DMD_000"),
            (0, 0x40, "ERG_DSW_BTEL_RLVV_MEMORIZATION_000"),
            (0, 0x20, "ERG_DSX_BTEL_RLVV_SELECTION_000"),
            (0, 0x10, "ERG_DSV_BTEL_CONF_RVVI_000"),
            (0, 0x08, "ERG_E03_BTEL_XVV_STOPADJUST_000"),
            (0, 0x04, "ERG_OVIP_E09_BTEL_RVV_RVVI_PUSH_LED_000"),
            (1, 0xff, "ERG_DRK_BTEL_XVV_MAX_000"),
            (2, 0xff, "ERG_DRL_BTEL_XVV_MIN_000"),
            (3, 0xff, "ERG_DSI_BTEL_LVV_MAX_000"),
            (4, 0xff, "ERG_DSJ_BTEL_LVV_MIN_000"),
            (5, 0xff, "ERG_DSK_BTEL_RVV_MAX_000"),
            (6, 0xff, "ERG_DSL_BTEL_RVV_MIN_000"),
            (7, 0x80, "ERG_OVIP_E4I_BTEL_RVV_RVVI_PUSH_LED_PA_000"),
            (7, 0x7c, "ERG_OVIP_E4J_BTEL_RVV_RVVI_PUSH_LED_PO_000"),
        ]),
    },
    Zone {
        resource: "ERG_OVIP_SSW_TELECODING_FCT_WIFI",
        contents: Contents::Packed(&[
            (0, 0x80, "ERG_DTU_BTEL_CONNECT_WIFI_CLI_000"),
            (0, 0x40, "ERG_DTW_BTEL_CONNECT_WIFI_AP_000"),
            (0, 0x20, "ERG_DUU_BTEL_HW_WIFI_000"),
            (0, 0x10, "ERG_E2R_BTEL_OPTION_WIFI_000"),
        ]),
    },
    Zone {
        resource: "ERG_OVIP_SSW_TELECODING_FCT_ASR",
        contents: Contents::Packed(&[
            (0, 0x80, "ERG_DNJ_BTEL_DAT_DG_DRIVE_ASRPLUS_000"),
            (0, 0x40, "ERG_OVIP_BTEL_ASR_PUSH_LED_PANEL_000"),
            (0, 0x40, "ERG_OVIP_E7X_BTEL_ASR_PUSH_LED_PANEL_000"),
            (0, 0x3e, "ERG_OVIP_BTEL_ASR_PUSH_LED_POS_000"),
            (0, 0x3e, "ERG_OVIP_E7Y_BTEL_ASR_PUSH_LED_POS_000"),
            (0, 0x01, "ERG_OVIP_BTEL_ASR_PUSH_LED_000"),
            (0, 0x01, "ERG_OVIP_E7Z_BTEL_ASR_PUSH_LED_000"),
        ]),
    },
    Zone {
        resource: "ERG_OVIP_SSW_TELECODING_FCT_LANG",
        contents: Contents::Packed(&[
            (0, 0xfc, "ERG_OVIP_DNJ_BTEL_DAT_DNN_BTEL_DAT_DG_LANGUAGE_0000"),
            (0, 0x02, "ERG_OVIP_DRJ_BTEL_UNITS_LANGUAGE_000"),
        ]),
    },
    Zone {
        resource: "ERG_OVIP_SSW_TELECODING_FCT_LKA",
        contents: Contents::Packed(&[
            (0, 0x80, "ERG_DM9_BTEL_DAT_DG_LKA_PUSH_LED_000"),
            (0, 0x40, "ERG_DMW_BTEL_DG_LKA_PUSH_PANEL_000"),
            (0, 0x3e, "ERG_DML_BTEL_DG_LKA_PUSH_POS_000"),
        ]),
    },
    Zone {
        resource: "ERG_OVIP_SSW_TELECODING_FCT_ACV",
        contents: Contents::Packed(&[
            (0, 0x80, "ERG_DMA_BTEL_DAT_DG_ACV_PUSH_LED_000"),
            (0, 0x40, "ERG_DOB_BTEL_DG_ACV_PUSH_PANEL_000"),
            (0, 0x3e, "ERG_DN2_BTEL_DG_ACV_PUSH_POS_000"),
        ]),
    },
    Zone {
        resource: "ERG_OVIP_SSW_TELECODING_FCT_ALARM",
        contents: Contents::Packed(&[
            (0, 0x80, "ERG_DNL_BTEL_DAT_DG_ALARM_HISTORY_000"),
            (0, 0x40, "ERG_DNM_BTEL_DAT_DG_ALARM_000"),
        ]),
    },
    Zone {
        resource: "ERG_OVIP_SSW_TELECODING_FCT_LUM",
        contents: Contents::Packed(&[(0, 0x80, "ERG_DAT_DG_LUM_MANAGEMENT")]),
    },
    Zone {
        resource: "ERG_OVIP_SSW_TELECODING_FCT_OBC",
        contents: Contents::Packed(&[
            (0, 0x80, "ERG_DNF_BTEL_DAT_DG_TYRES_PRES_000"),
            (0, 0x40, "ERG_DNE_BTEL_DAT_DG_UREA_000"),
            (0, 0x20, "ERG_DUD_BTEL_OBC_PERMANENTPAGE_000"),
            (0, 0x10, "ERG_DUG_BTEL_ODO_PARTIAL_000"),
            (0, 0x08, "ERG_DUH_BTEL_OBC_000"),
            (0, 0x04, "ERG_DUI_BTEL_OBC_STT_000"),
            (0, 0x03, "ERG_DUP_BTEL_OBC_PAGE_000"),
            (1, 0xff, "ERG_DSQ_BTEL_DATE_TIME_ZONE_000"),
            (2, 0xff, "ERG_DTQ_BTEL_DATE_TIME_ZONE_INIT_000"),
            (3, 0xc0, "ERG_DST_BTEL_DATE_FORMAT_INIT_000"),
            (3, 0x30, "ERG_DSU_NTEL_NOT_DATE_000"),
            (3, 0x08, "ERG_DTO_BTEL_DATE_TIME_SYNC_000"),
            (3, 0x04, "ERG_DTP_BTEL_DATE_TIME_SYNC_INIT_000"),
            (3, 0x02, "ERG_DSN_BTEL_DATE_TIME_DISP_000"),
            (3, 0x01, "ERG_DSO_BTEL_DATE_TIME_MENU_000"),
            (4, 0x80, "ERG_DUJ_BTEL_OBC_POPPAGE_000"),
            (4, 0x40, "ERG_DUK_BTEL_OBC_PUSH_000"),
            (4, 0x20, "ERG_DUQ_BTEL_MAINTEANCE_000"),
        ]),
    },
    Zone {
        resource: "ERG_OVIP_SSW_TELECODING_FCT_CPUSH",
        contents: Contents::Packed(&[
            (0, 0x40, "ERG_DR7_BTEL_CPUSH_BLACK_PANEL_000"),
            (0, 0x20, "ERG_DR8_BTEL_CPUSH_COLORCLUST_000"),
            (0, 0x10, "ERG_DR9_BTEL_CPUSH_CHECK_000"),
            (0, 0x04, "ERG_DRB_BTEL_CPUSH_DOMELIGHT_000"),
        ]),
    },
    Zone {
        resource: "ERG_OVIP_SSW_TELECODING_FCT_IHM",
        contents: Contents::Packed(&[
            (0, 0x80, "ERG_OVIP_DRM_BTEL_MENU_AMBIANCE_8_000"),
            (0, 0x40, "ERG_OVIP_DRN_BTEL_MENU_AMBIANCE_7_000"),
            (0, 0x20, "ERG_OVIP_DRO_BTEL_MENU_AMBIANCE_6_000"),
            (0, 0x10, "ERG_OVIP_DRP_BTEL_MENU_AMBIANCE_5_000"),
            (0, 0x08, "ERG_OVIP_DRQ_BTEL_MENU_AMBIANCE_4_000"),
            (0, 0x04, "ERG_OVIP_DRR_BTEL_MENU_AMBIANCE_3_000"),
            (0, 0x02, "ERG_OVIP_DRS_BTEL_MENU_AMBIANCE_2_000"),
            (0, 0x01, "ERG_OVIP_DRT_BTEL_MENU_AMBIANCE_1_000"),
            (1, 0xe0, "ERG_OVIP_DRU_BTEL_FAMILY_NAME_1_000"),
            (1, 0x1c, "ERG_OVIP_DRV_BTEL_FAMILY_NAME_2_000"),
            (2, 0xe0, "ERG_DRW_BTEL_FAMILY_NAME_3_000"),
            (2, 0x1c, "ERG_DRX_BTEL_FAMILY_NAME_4_000"),
            (3, 0xe0, "ERG_DSH_BTEL_AMBIANCE_DEFAULT_000"),
            (4, 0xff, "ERG_DSA_BTEL_NOM_ITEM1_FAMILLE__1_000"),
            (5, 0xff, "ERG_OVIP_DSB_BTEL_NOM_ITEM2_FAMILLE__1_000"),
            (6, 0xff, "ERG_DSC_BTEL_NOM_ITEM3_FAMILLE__1_000"),
            (7, 0xff, "ERG_OVIP_DY3_BTEL_NOM_ITEM4_FAMILLE__1_001"),
            (8, 0xff, "ERG_OVIP_DZ6_BTEL_NOM_ITEM5_FAMILLE_1_000"),
            (9, 0xff, "ERG_OVIP_DZ5_BTEL_NOM_ITEM6_FAMILLE_1_000"),
            (10, 0xff, "ERG_OVIP_DZ4_BTEL_NOM_ITEM7_FAMILLE_1_000"),
            (11, 0xff, "ERG_OVIP_DZ3_BTEL_NOM_ITEM8_FAMILLE_1_000"),
            (12, 0xff, "ERG_OVIP_DZ2_BTEL_NOM_ITEM9_FAMILLE_1_000"),
            (13, 0xff, "ERG_OVIP_DZ1_BTEL_NOM_ITEM10_FAMILLE_1_000"),
            (14, 0xff, "ERG_DS9_BTEL_NOM_ITEM1_FAMILLE__2_000"),
            (15, 0xff, "ERG_DS8_BTEL_NOM_ITEM2_FAMILLE__2_000"),
            (16, 0xff, "ERG_DS7_BTEL_NOM_ITEM3_FAMILLE__2_000"),
            (17, 0xff, "ERG_DS6_BTEL_NOM_ITEM4_FAMILLE__2_000"),
            (18, 0xff, "ERG_OVIP_DZ0_BTEL_NOM_ITEM5_FAMILLE_2_000"),
            (19, 0xff, "ERG_OVIP_DYZ_BTEL_NOM_ITEM6_FAMILLE_2_000"),
            (20, 0xff, "ERG_OVIP_DYY_BTEL_NOM_ITEM7_FAMILLE_2_001"),
            (21, 0xff, "ERG_OVIP_DYW_BTEL_NOM_ITEM8_FAMILLE_2_000"),
            (22, 0xff, "ERG_OVIP_DYV_BTEL_NOM_ITEM9_FAMILLE_2_001"),
            (23, 0xff, "ERG_OVIP_DYT_BTEL_NOM_ITEM10_FAMILLE_2_000"),
            (24, 0xff, "ERG_DS2_BTEL_NOM_ITEM1_FAMILLE__3_000"),
            (25, 0xff, "ERG_DS3_BTEL_NOM_ITEM2_FAMILLE__3_000"),
            (26, 0xff, "ERG_DS4_BTEL_NOM_ITEM3_FAMILLE__3_000"),
            (27, 0xff, "ERG_DS5_BTEL_NOM_ITEM4_FAMILLE__3_000"),
            (28, 0xff, "ERG_OVIP_DZ7_BTEL_NOM_ITEM5_FAMILLE_3_000"),
            (29, 0xff, "ERG_OVIP_DZ8_BTEL_NOM_ITEM6_FAMILLE_3_000"),
            (30, 0xff, "ERG_OVIP_DZ9_BTEL_NOM_ITEM7_FAMILLE_3_000"),
            (31, 0xff, "ERG_OVIP_DYQ_BTEL_NOM_ITEM8_FAMILLE_3_000"),
            (32, 0xff, "ERG_OVIP_DYP_BTEL_NOM_ITEM9_FAMILLE_3_000"),
            (33, 0xff, "ERG_OVIP_DYO_BTEL_NOM_ITEM10_FAMILLE_3_000"),
            (34, 0xff, "ERG_DS1_BTEL_NOM_ITEM1_FAMILLE__4_000"),
            (35, 0xff, "ERG_DS0_BTEL_NOM_ITEM2_FAMILLE__4_000"),
            (36, 0xff, "ERG_DRZ_BTEL_NOM_ITEM3_FAMILLE__4_000"),
            (37, 0xff, "ERG_DRY_BTEL_NOM_ITEM4_FAMILLE__4_000"),
            (38, 0xff, "ERG_OVIP_DYN_BTEL_NOM_ITEM5_FAMILLE_4_000"),
            (39, 0xff, "ERG_OVIP_DYM_BTEL_NOM_ITEM6_FAMILLE_4_000"),
            (40, 0xff, "ERG_OVIP_DYL_BTEL_NOM_ITEM7_FAMILLE_4_000"),
            (41, 0xff, "ERG_OVIP_DYK_BTEL_NOM_ITEM8_FAMILLE_4_000"),
            (42, 0xff, "ERG_OVIP_DYJ_BTEL_NOM_ITEM9_FAMILLE_4_000"),
            (43, 0xff, "ERG_OVIP_DYH_BTEL_NOM_ITEM10_FAMILLE_4_000"),
        ]),
    },
    Zone {
        resource: "ERG_OVIP_SSW_TELECODING_FCT_SPY",
        contents: Contents::Packed(&[(0, 0x40, "ERG_OVIP_DTR_BTEL_ENGINEERING_MODE_000")]),
    },
    Zone {
        resource: "ERG_OVIP_SSW_TELECODING_FCT_LVDS",
        contents: Contents::Packed(&[
            (0, 0x80, "ERG_OVIP_DW0_BTEL_LVDS_SPEED_000"),
            (0, 0x40, "ERG_OVIP_DW1_BTEL_LVDS_BWS_CONFIG_000"),
            (1, 0x20, "ERG_OVIP_EG5_BTEL_VIDEO_CODING_1_000"),
            (1, 0x10, "ERG_OVIP_EG6_BTEL_VIDEO_CODING_2_000"),
        ]),
    },
    Zone {
        resource: "ERG_OVIP_SSW_TELECODING_FCT_VISOPARK",
        contents: Contents::Copy("ERG_OVIP_VISIOPARK_TELE"),
    },
    Zone {
        resource: "ERG_OVIP_SSW_TELECODING_FCT_ION",
        contents: Contents::Packed(&[
            (0, 0x80, "ERG_OVIP_E83_BTEL_CLIM_IONISOR_CFGS_000"),
            (0, 0x40, "ERG_OVIP_E84_BTEL_FRAGRANCE_CFG_000"),
            (0, 0x20, "ERG_OVIP_E85_BTEL_CLIM_STATUSLINE_000"),
        ]),
    },
    Zone {
        resource: "ERG_OVIP_SSW_TELECODING_FCT_PPS",
        contents: Contents::Packed(&[
            (0, 0xc0, "ERG_OVIP_EBR_BTEL_PPS_MODE_CFG_000"),
            (0, 0x20, "ERG_OVIP_EBQ_BTEL_MASSAGING_SEAT_CFG_000"),
            (0, 0x10, "ERG_OVIP_EBP_BTEL_DYNAMIC_MODE_000"),
        ]),
    },
    Zone {
        resource: "ERG_OVIP_SSW_TELECODING_FCT_IDVR",
        contents: Contents::Packed(&[(0, 0x80, "ERG_OVIP_OPTION_IDVR")]),
    },
    Zone {
        resource: "ERG_OVIP_SSW_TELECODING_FCT_AUDIO2",
        contents: Contents::Packed(&[
            (0, 0x40, "ERG_OVIP_AWG_BTEL_ENT_AUDIO_000"),
            (0, 0x10, "ERG_OVIP_ED3_BTEL_MOOD_GRID_000"),
            (0, 0x08, "ERG_OVIP_EGQ_BTEL_AUDIO_PRESET_LIVE_000"),
        ]),
    },
    Zone {
        resource: "ERG_OVIP_SSW_TELECODING_FCT_BTA",
        contents: Contents::Packed(&[
            (0, 0x80, "ERG_OVIP_BTEL_BCALL_VHL_SPEAKER_000"),
            (0, 0x40, "ERG_OVIP_BTEL_ICALL_VHL_SPEAKER_000"),
            (0, 0x20, "ERG_OVIP_E8Q_BTEL_OPT_REMOTE_MNGT_VHL_000"),
        ]),
    },
    Zone {
        resource: "ERG_OVIP_SSW_TELECODING_FCT_ANDROID",
        contents: Contents::Packed(&[(0, 0x80, "ERG_OVIP_EEN_BTEL_AAP_ON_OFF_000")]),
    },
    Zone {
        resource: "ERG_OVIP_SSW_TELECODING_FCT_IDVR_HMI",
        contents: Contents::Packed(&[
            (0, 0x40, "ERG_OVIP_IDVR_FCW_PUSH_LED_PN"),
            (0, 0x3e, "ERG_OVIP_IDVR_FCW_PUSH_LED_PO"),
            (0, 0x01, "ERG_OVIP_IDVR_FCW_PUSH_LED"),
            (1, 0x40, "ERG_OVIP_IDVR_LDW_PUSH_LED_PN"),
            (1, 0x3e, "ERG_OVIP_IDVR_LDW_PUSH_LED_PO"),
            (1, 0x01, "ERG_OVIP_IDVR_LDW_PUSH_LED"),
        ]),
    },
];

#[cfg(test)]
mod tests {
    use std::collections::BTreeSet;

    use super::*;
    use crate::factory::catalog;

    const INTERNET: &str = "ERG_OVIP_SSW_TELECODING_FCT_INTERNET";
    const BTEL: &str = "ERG_OVIP_SSW_TELECODING_FCT_BTEL";
    const BROWSER: &str = "ERG_OVIP_BZ3_BTEL_ATT_DG_INTERNET_000";
    const PORTAL: &str = "ERG_OVIP_EHT_BTEL_CONF_WEB_PORTAL_001";
    const ACCESS: &str = "ERG_OVIP_D2E_BTEL_ATT_DG_CONF_INTERNET_001";
    const CARPLAY: &str = "ERG_OVIP_DZR_BTEL_DIPO_ON_OFF_000";
    const IPOD: &str = "ERG_OIP_MMS_IPOD_USE_HOST_MODE";

    fn coding(values: &[(&str, &str)]) -> Coding {
        values.iter().map(|(key, value)| ((*key).to_owned(), (*value).to_owned())).collect()
    }

    #[test]
    fn every_zone_and_setting_is_in_the_catalogue_once() {
        let mut settings = 0;
        let mut seen = BTreeSet::new();
        for zone in ZONES {
            let resources = match zone.contents {
                Contents::Copy(resource) => vec![resource],
                Contents::Packed(settings) => {
                    assert!(settings.iter().all(|(_, bits, _)| *bits != 0), "{}", zone.resource);
                    settings.iter().map(|(.., setting)| *setting).collect()
                }
            };
            settings += resources.len();
            for resource in resources.into_iter().chain([zone.resource]) {
                assert!(catalog::lookup(resource).is_some(), "{resource}");
                assert!(seen.insert(resource), "{resource} twice");
            }
        }
        assert_eq!((ZONES.len(), settings), (46, 279));
    }

    #[test]
    fn a_zone_has_its_settings_bits_and_keeps_the_others() {
        let mut values = coding(&[
            (INTERNET, "0F00"),
            (BROWSER, "01"),
            (PORTAL, "01"),
            // Only the first byte is in the zone.
            (ACCESS, "0201"),
        ]);
        derive(&mut values);
        assert_eq!(values[INTERNET], "DF00");
        values.insert(BROWSER.to_owned(), "00".to_owned());
        derive(&mut values);
        assert_eq!(values[INTERNET], "5F00");
    }

    #[test]
    fn a_zone_that_is_one_resource_is_its_copy() {
        let zone = ZONES.iter().find(|zone| matches!(zone.contents, Contents::Copy(_))).unwrap();
        let Contents::Copy(resource) = zone.contents else { unreachable!() };
        let mut values = coding(&[(zone.resource, "0000"), (resource, "12AB")]);
        derive(&mut values);
        assert_eq!(values[zone.resource], "12AB");
    }

    #[test]
    fn what_the_firmware_lacks_is_left_out() {
        let mut values = coding(&[(BROWSER, "01")]);
        derive(&mut values);
        assert_eq!(values, coding(&[(BROWSER, "01")]));
    }

    #[test]
    fn settings_with_the_same_bits_are_copies_of_the_first() {
        let copied = ZONES
            .iter()
            .filter_map(|zone| match zone.contents {
                Contents::Packed(settings) => Some(copies(settings)),
                Contents::Copy(_) => None,
            })
            .flatten();
        assert_eq!(
            copied.collect::<Vec<_>>(),
            [
                (IPOD, CARPLAY),
                (
                    "ERG_OVIP_E7X_BTEL_ASR_PUSH_LED_PANEL_000",
                    "ERG_OVIP_BTEL_ASR_PUSH_LED_PANEL_000"
                ),
                ("ERG_OVIP_E7Y_BTEL_ASR_PUSH_LED_POS_000", "ERG_OVIP_BTEL_ASR_PUSH_LED_POS_000"),
                ("ERG_OVIP_E7Z_BTEL_ASR_PUSH_LED_000", "ERG_OVIP_BTEL_ASR_PUSH_LED_000"),
            ]
        );
        assert!(is_derived(IPOD) && is_derived(BTEL) && !is_derived(CARPLAY));

        let mut values = coding(&[(BTEL, "000000000000000000"), (CARPLAY, "00"), (IPOD, "01")]);
        derive(&mut values);
        assert_eq!((&values[IPOD][..], &values[BTEL][..]), ("00", "000000000000000000"));
    }

    #[test]
    fn a_zone_of_another_size_than_its_only_setting_stays() {
        let zone = ZONES.iter().find(|zone| matches!(zone.contents, Contents::Copy(_))).unwrap();
        let Contents::Copy(resource) = zone.contents else { unreachable!() };
        let mut values = coding(&[(zone.resource, "0000"), (resource, "12")]);
        derive(&mut values);
        assert_eq!(values[zone.resource], "0000");
    }
}
