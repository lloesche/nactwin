//! The receiver's messages in SiRF's binary protocol (OSP, see [`crate::osp`]): the navigation
//! output of a SiRFstarV receiver and the answers to the host's commands.
//!
//! The navigation data and satellite data of MID 67 (multi-constellation output) replace the
//! older MID 41 and MID 4; they are the messages the firmware expects every second
//! (`EXPECTED_GPS_MESSAGE` 0x6000: SID 1 and SID 16). Field layouts follow SiRF's OSP
//! extensions for SiRFstarV, as open-source decoders (gpsd) read them.

use crate::fix::{Fix, GEOID_SEPARATION_M, GpsTime, LEAP_SECONDS, UtcTime};
use crate::sky::{Satellite, System};

/// Message ids.
pub mod mid {
    pub const SOFTWARE_VERSION: u8 = 6;
    pub const ACK: u8 = 11;
    pub const MULTI_CONSTELLATION: u8 = 67;
    pub const GNSS_STATUS: u8 = 78;
    pub const POLL_SOFTWARE_VERSION: u8 = 132;
    pub const GNSS_CONFIGURATION: u8 = 222;
}

/// Sub-ids of [`mid::MULTI_CONSTELLATION`].
pub const SID_NAV_DATA: u8 = 1;
pub const SID_SATELLITE_DATA: u8 = 16;

/// Sub-ids of [`mid::GNSS_CONFIGURATION`] (the SoC's) and [`mid::GNSS_STATUS`] (the answer).
pub const SID_SET_SYSTEMS: u8 = 16;
pub const SID_LOCATION_TECHNOLOGY: u8 = 17;

/// The navigation systems in SiRF's location technology masks.
pub const TECHNOLOGY_GPS: u16 = 1 << 0;
pub const TECHNOLOGY_GLONASS: u16 = 1 << 1;

/// The satellites one satellite data message carries.
pub const SATELLITES_PER_MESSAGE: usize = 15;

/// What the receiver reports as its software. The firmware only records the answer (its
/// diagnosis shows it) and compares it with nothing; the unit's receiver's own version isn't
/// known, so the emulated receiver says what it is.
pub const SOFTWARE_VERSION: &str = "nactwin emulated SiRFstarV receiver";

/// SiRF's code for the WGS84 datum.
const DATUM_WGS84: u8 = 21;
/// Navigation types in the solution info: a Kalman filter solution with four or more satellites.
const NAV_TYPE_KF_4_SV: u32 = 4;
/// A satellite's status bit: used in the solution.
const STATUS_USED: u32 = 0x8000;
/// The solution's quality: horizontal and vertical position error (cm), velocity error (cm/s),
/// dilutions of precision (in fifths).
const EHPE_CM: u32 = 300;
const EVPE_CM: u32 = 500;
const EHVE_CM_S: u16 = 10;
const DOPS: [u8; 5] = [8, 7, 5, 4, 4];

/// Appends big-endian fields to a payload.
#[derive(Default)]
struct Payload(Vec<u8>);

impl Payload {
    fn u8(mut self, value: u8) -> Self {
        self.0.push(value);
        self
    }
    fn u16(mut self, value: u16) -> Self {
        self.0.extend_from_slice(&value.to_be_bytes());
        self
    }
    fn i16(mut self, value: i16) -> Self {
        self.0.extend_from_slice(&value.to_be_bytes());
        self
    }
    fn u32(mut self, value: u32) -> Self {
        self.0.extend_from_slice(&value.to_be_bytes());
        self
    }
    fn i32(mut self, value: i32) -> Self {
        self.0.extend_from_slice(&value.to_be_bytes());
        self
    }
    fn i64(mut self, value: i64) -> Self {
        self.0.extend_from_slice(&value.to_be_bytes());
        self
    }
    fn bytes(mut self, value: &[u8]) -> Self {
        self.0.extend_from_slice(value);
        self
    }
}

/// The time fields that start both MID 67 messages: week, time of week (ms and the ns
/// beyond), time bias, time accuracy, time source.
fn time_header(payload: Payload, gps: GpsTime) -> Payload {
    payload.u16(gps.week).u32(gps.tow_ms).u32(0).i16(0).u8(0).u8(1)
}

/// MID 67 SID 1, navigation data: the solution at `gps`/`utc`, or none (`fix` absent).
pub fn nav_data(gps: GpsTime, utc: UtcTime, fix: Option<&Fix>, sky: &[Satellite]) -> Vec<u8> {
    let used: Vec<&Satellite> = sky.iter().filter(|satellite| satellite.used).collect();
    let (validity, info, fix) = match fix {
        Some(fix) => (0, NAV_TYPE_KF_4_SV, *fix),
        // No solution: every validity flag says why, the position fields are zero.
        None => (
            u32::MAX,
            0,
            Fix { latitude: 0.0, longitude: 0.0, altitude: 0.0, speed: 0.0, course: 0.0 },
        ),
    };
    let msl_cm = (fix.altitude * 100.0).round() as i32;
    let hae_cm = msl_cm + (GEOID_SEPARATION_M * 100.0).round() as i32;
    let mut sv_lists = [0u32; 5];
    for satellite in &used {
        let list = match satellite.system {
            System::Gps => 0,
            System::Glonass => 1,
        };
        sv_lists[list] |= 1 << ((satellite.number - 1) % 32);
    }
    let payload =
        Payload::default().u8(mid::MULTI_CONSTELLATION).u8(SID_NAV_DATA).u32(validity).u32(info);
    let mut payload = time_header(payload, gps)
        .u16(utc.year)
        .u8(utc.month)
        .u8(utc.day)
        .u8(utc.hour)
        .u8(utc.minute)
        .u16(utc.millisecond)
        .u8(LEAP_SECONDS)
        .u8(DATUM_WGS84)
        // Clock bias and its error, clock drift and its error.
        .i64(0)
        .u32(0)
        .i32(0)
        .u32(0)
        .i32((fix.latitude * 1e7).round() as i32)
        .i32((fix.longitude * 1e7).round() as i32)
        .i32(hae_cm)
        .i32(msl_cm)
        .u16((fix.speed * 100.0).round() as u16)
        .u16(((fix.course * 100.0).round() as u32 % 36_000) as u16)
        // Climb rate, heading rate, distance travelled; heading and distance errors.
        .i16(0)
        .i16(0)
        .u32(0)
        .u16(0)
        .u16(0)
        .u32(EHPE_CM)
        .u32(EVPE_CM)
        .u16(EHVE_CM_S)
        .bytes(&DOPS)
        .u8(used.len() as u8);
    for list in sv_lists {
        payload = payload.u32(list);
    }
    // Additional info.
    payload.u32(0).0
}

/// MID 67 SID 16, satellite data: every satellite in view, fifteen to a message.
pub fn satellite_data(gps: GpsTime, sky: &[Satellite]) -> Vec<Vec<u8>> {
    let pages: Vec<&[Satellite]> =
        if sky.is_empty() { vec![&[]] } else { sky.chunks(SATELLITES_PER_MESSAGE).collect() };
    let count = pages.len() as u8;
    pages
        .iter()
        .enumerate()
        .map(|(index, page)| {
            let payload = Payload::default().u8(mid::MULTI_CONSTELLATION).u8(SID_SATELLITE_DATA);
            let mut payload = time_header(payload, gps)
                // This message's number (from 1) and how many there are; the satellites in all.
                .u8((count << 4) | (index as u8 + 1))
                .u8(sky.len() as u8);
            for slot in 0..SATELLITES_PER_MESSAGE {
                payload = match page.get(slot) {
                    Some(satellite) => satellite_entry(payload, satellite),
                    // Empty slots: the message always has room for fifteen.
                    None => payload.bytes(&[0; 12]),
                };
            }
            payload.0
        })
        .collect()
}

fn satellite_entry(payload: Payload, satellite: &Satellite) -> Payload {
    let system: u16 = match satellite.system {
        System::Gps => 0,
        System::Glonass => 2,
    };
    payload
        .u16(system << 13 | u16::from(satellite.number))
        .u16((satellite.azimuth * 10.0).round() as u16)
        .u16((satellite.elevation * 10.0).round() as u16)
        .u16((satellite.cn0 * 10.0).round() as u16)
        .u32(if satellite.used { STATUS_USED } else { 0 })
}

/// MID 6, the software version: the lengths of the version and the customer version, then
/// both strings.
pub fn software_version() -> Vec<u8> {
    Payload::default()
        .u8(mid::SOFTWARE_VERSION)
        .u8(SOFTWARE_VERSION.len() as u8)
        .u8(0)
        .bytes(SOFTWARE_VERSION.as_bytes())
        .0
}

/// Commands from MID 210 on carry a sub-id, which their acknowledgement repeats.
const FIRST_MID_WITH_SID: u8 = 210;

/// MID 11, the acknowledgement of a command: its MID, and its SID where it has one.
pub fn ack(command: &[u8]) -> Vec<u8> {
    let mut payload = vec![mid::ACK, command[0]];
    if command[0] >= FIRST_MID_WITH_SID
        && let Some(&sid) = command.get(1)
    {
        payload.push(sid);
    }
    payload
}

/// MID 78 SID 17, the location technology usage status: the navigation systems in use (a
/// mask of `TECHNOLOGY_*`). The fields before it (a byte, a 16-bit and a 32-bit word), which
/// the firmware reads and doesn't use, are zero.
pub fn location_technology(systems: u16) -> Vec<u8> {
    Payload::default()
        .u8(mid::GNSS_STATUS)
        .u8(SID_LOCATION_TECHNOLOGY)
        .u8(0)
        .u16(0)
        .u32(0)
        .u16(systems)
        .0
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::sky::sky;

    fn be32(bytes: &[u8], at: usize) -> u32 {
        u32::from_be_bytes(bytes[at..at + 4].try_into().unwrap())
    }

    fn be16(bytes: &[u8], at: usize) -> u16 {
        u16::from_be_bytes([bytes[at], bytes[at + 1]])
    }

    const GPS: GpsTime = GpsTime { week: 2449, tow_ms: 424_818_000 };
    const UTC: UtcTime =
        UtcTime { year: 2026, month: 12, day: 17, hour: 22, minute: 0, millisecond: 0 };

    #[test]
    fn nav_data_carries_the_fix_where_decoders_read_it() {
        let sky = sky(0);
        let frankfurt = Fix {
            latitude: 50.110_9,
            longitude: 8.682_1,
            altitude: 112.0,
            speed: 13.9,
            course: 271.5,
        };
        let data = nav_data(GPS, UTC, Some(&frankfurt), &sky);
        assert_eq!(data.len(), 126);
        assert_eq!(&data[..2], &[67, 1]);
        assert_eq!(be32(&data, 2), 0);
        assert_eq!(be32(&data, 6) & 7, 4);
        assert_eq!(be16(&data, 10), 2449);
        assert_eq!(be32(&data, 12), 424_818_000);
        assert_eq!(be16(&data, 24), 2026);
        assert_eq!(&data[26..30], &[12, 17, 22, 0]);
        assert_eq!(data[32], 18);
        assert_eq!(be32(&data, 54) as i32, 501_109_000);
        assert_eq!(be32(&data, 58) as i32, 86_821_000);
        assert_eq!(be32(&data, 62) as i32, 15_900);
        assert_eq!(be32(&data, 66) as i32, 11_200);
        assert_eq!(be16(&data, 70), 1390);
        assert_eq!(be16(&data, 72), 27_150);
        assert_eq!(data[101] as usize, sky.iter().filter(|s| s.used).count());

        let near_north = Fix { course: 359.999, ..frankfurt };
        let wrapped = nav_data(GPS, UTC, Some(&near_north), &sky);
        assert_eq!(be16(&wrapped, 72), 0);
    }

    #[test]
    fn without_a_fix_the_solution_is_invalid() {
        let data = nav_data(GPS, UTC, None, &sky(0));
        assert_eq!(data.len(), 126);
        assert_ne!(be32(&data, 2), 0);
        assert_eq!(be32(&data, 54), 0);
    }

    #[test]
    fn satellite_data_lists_every_satellite_fifteen_to_a_message() {
        let sky = sky(0);
        let pages = satellite_data(GPS, &sky);
        assert_eq!(pages.len(), 1);
        let page = &pages[0];
        assert_eq!(page.len(), 18 + 15 * 12);
        assert_eq!(&page[..2], &[67, 16]);
        assert_eq!(page[16], 0x11);
        assert_eq!(page[17] as usize, sky.len());
        // The first: GPS 2 at 45.0 deg, 62.0 deg, 44 dB-Hz, used.
        assert_eq!(&page[18..26], &[0, 2, 1, 194, 2, 108, 1, 184]);
        assert_eq!(be32(page, 26), 0x8000);
        // A GLONASS satellite is system 2.
        let glonass = 18 + 8 * 12;
        assert_eq!(be16(page, glonass), 2 << 13 | 3);
        assert_eq!(&page[18 + sky.len() * 12..], &vec![0; (15 - sky.len()) * 12][..]);

        let many: Vec<Satellite> = sky.iter().cycle().take(20).copied().collect();
        let pages = satellite_data(GPS, &many);
        assert_eq!(pages.len(), 2);
        assert_eq!((pages[0][16], pages[1][16]), (0x21, 0x22));
        assert_eq!(satellite_data(GPS, &[]).len(), 1);
    }

    #[test]
    fn commands_are_acknowledged_by_id_and_sub_id() {
        assert_eq!(ack(&[166, 0, 41, 0, 0, 0, 0, 0]), [11, 166]);
        assert_eq!(ack(&[222, 16, 0, 3]), [11, 222, 16]);
        assert_eq!(ack(&[232, 32, 0]), [11, 232, 32]);
        assert_eq!(location_technology(3), [78, 17, 0, 0, 0, 0, 0, 0, 0, 0, 3]);
        let version = software_version();
        assert_eq!(&version[..3], &[6, SOFTWARE_VERSION.len() as u8, 0]);
        assert_eq!(&version[3..], SOFTWARE_VERSION.as_bytes());
    }
}
