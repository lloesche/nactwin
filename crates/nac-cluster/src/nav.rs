//! Navigation status, road speed limit and turn-by-turn guidance frames
//! (`0x169`, `0x1e9`, `0x3a1`, `0x229`, `0x0a9`).
//!
//! From the firmware's code, the navigation application exports route status, ETA and speed
//! limits through `libAfwNavExport.so` onto `/dev/vuc_can`, along with turn-by-turn maneuver
//! pictograms, distances, bargraph steps, lane codes and street names in either MATT Gen 1/2
//! (`0x229`), MATT Gen 3 (`0x0a9`) or compact `NavRosace` (`0x3a1`) frames. All bit offsets use
//! MSB-first `B<byte>.<bit>` numbering matching `docs/cluster.md`.

use crate::bits::{decode_text, read_bits, set};

/// Maximum street name length in `NavZoom`, `NavNomRue`, `Nav2Zoom` and `Nav2NomRue`.
const MAX_STREET_BYTES: usize = 71;
/// Maximum exit street name length in `NavLane` and `Nav2JV`.
const MAX_EXIT_STREET_BYTES: usize = 15;
/// Maximum road panel sign text length in `NavLane` and `Nav2JV`.
const MAX_ROAD_PANEL_BYTES: usize = 99;
/// Invalid 6-bit pictogram code.
const INVALID_PICTO: u8 = 0x3f;
/// Invalid 5-bit maneuver distance code.
const INVALID_DIST_5: u16 = 0x1f;
/// Invalid 13-bit pre-instruction distance code.
const INVALID_DIST_13: u16 = 0x1fff;
/// Invalid 14-bit arrival distance code.
const INVALID_ARRIVAL_DIST: u32 = 0x3fff;
/// Maximum plausible road speed limit in km/h (inferred: `0` and `>250` treated as no limit).
const MAX_SPEED_LIMIT_KMH: u8 = 250;

/// Distance to a maneuver or destination, decoded from the head unit's non-linear CAN distance
/// code.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Distance {
    /// Distance in meters (`0..=2800`).
    Meters(u32),
    /// Distance in whole kilometers (`3..`).
    Kilometers(u32),
}

impl Distance {
    /// Decodes the 5-bit distance code carried in `0x3a1`, `0x229` and `0x0a9` (`31` is invalid).
    pub(crate) fn from_5bit(code: u8) -> Option<Self> {
        let code = u16::from(code);
        (code < INVALID_DIST_5).then(|| Self::from_code(code))
    }

    /// Decodes the 13-bit pre-instruction distance code carried in `0x169` (`0x1fff` is invalid).
    pub(crate) fn from_13bit(code: u16) -> Option<Self> {
        (code < INVALID_DIST_13).then(|| Self::from_code(code))
    }

    /// Applies the metric step table from the navigation export library:
    /// - `0..=9`: 0..90 m in 10 m steps
    /// - `10..=15`: 100..350 m in 50 m steps
    /// - `16..=28`: 400..2800 m in 200 m steps
    /// - `29..`: `(code - 26)` km
    fn from_code(code: u16) -> Self {
        let code = u32::from(code);
        match code {
            0..=9 => Distance::Meters(code * 10),
            10..=15 => Distance::Meters(100 + (code - 10) * 50),
            16..=28 => Distance::Meters(400 + (code - 16) * 200),
            _ => Distance::Kilometers(code - 26),
        }
    }
}

/// Estimated time of arrival (`HH:MM`) from `0x169`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Eta {
    /// Arrival hour (`0..=23`).
    pub hour: u8,
    /// Arrival minute (`0..=59`).
    pub minute: u8,
}

/// Direction side for mirrored turn-by-turn maneuver arrows.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Side {
    /// Turn or exit to the left.
    Left,
    /// Turn or exit to the right.
    Right,
}

/// High-level visual shape for a 6-bit navigation maneuver pictogram code.
///
/// The code-to-shape grouping in [`ManeuverPicto::shape`] is inferred and not yet verified
/// against live firmware guidance frames.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ManeuverShape {
    /// Continue straight ahead.
    Straight,
    /// Bear slightly left or right.
    Slight(Side),
    /// Standard 90-degree turn left or right.
    Turn(Side),
    /// Sharp turn left or right.
    Sharp(Side),
    /// U-turn left or right.
    UTurn(Side),
    /// Roundabout entry and exit.
    Roundabout,
    /// Highway or multi-lane exit left or right.
    Exit(Side),
    /// Arrival at destination or waypoint.
    Destination,
    /// Valid pictogram code whose visual glyph is not yet mapped.
    Other(u8),
}

/// A validated 6-bit maneuver pictogram code (`1..=62`) sent in `0x169`, `0x3a1`, `0x229` or
/// `0x0a9`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ManeuverPicto(u8);

impl ManeuverPicto {
    /// Parses a 6-bit raw pictogram code, returning `None` for absent (`0`), invalid (`63`), or
    /// out-of-range (`>= 64`) values.
    pub fn from_raw(code: u8) -> Option<Self> {
        (1..INVALID_PICTO).contains(&code).then_some(Self(code))
    }

    /// Returns the validated 6-bit pictogram code (`1..=62`).
    pub fn code(self) -> u8 {
        self.0
    }

    /// Classifies a 6-bit maneuver code into a high-level arrow shape (inferred grouping;
    /// unmapped codes return [`ManeuverShape::Other`] so callers never invent a direction).
    pub fn shape(self, roundabout_mask: bool) -> ManeuverShape {
        if roundabout_mask {
            return ManeuverShape::Roundabout;
        }
        match self.0 {
            1..=3 => ManeuverShape::Straight,
            4 | 5 => ManeuverShape::Slight(Side::Right),
            6 | 7 => ManeuverShape::Turn(Side::Right),
            8 | 9 => ManeuverShape::Sharp(Side::Right),
            10 | 11 => ManeuverShape::Slight(Side::Left),
            12 | 13 => ManeuverShape::Turn(Side::Left),
            14 | 15 => ManeuverShape::Sharp(Side::Left),
            16 | 17 => ManeuverShape::UTurn(Side::Left),
            18 | 19 => ManeuverShape::UTurn(Side::Right),
            20..=22 => ManeuverShape::Exit(Side::Right),
            23..=25 => ManeuverShape::Exit(Side::Left),
            26..=35 => ManeuverShape::Roundabout,
            36..=38 => ManeuverShape::Destination,
            other => ManeuverShape::Other(other),
        }
    }
}

/// Navigation state aggregated from `0x169`, `0x1e9`, `0x3a1`, `0x229` and `0x0a9`.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Navigation {
    /// Route guidance is active (`0x169` `B0.0`).
    pub active: bool,
    /// Route is currently being calculated (`0x169` `B0.1`).
    pub calculating: bool,
    /// Pre-instruction pictogram (`0x169` `B0.2`, 6 bits).
    pub pre_picto: Option<ManeuverPicto>,
    /// Pre-instruction distance (`0x169` `B5.0`, 13 bits).
    pub pre_distance: Option<Distance>,
    /// Remaining distance to destination in km (inferred unit; `0x169` `B3.2`, 14 bits).
    pub arrival_distance_km: Option<u32>,
    /// Estimated time of arrival (`0x169` `B6.5` 5b hour, `B7.2` 6b minute).
    pub eta: Option<Eta>,
    /// Current road speed limit in km/h (`0x1e9` `B0.0`, 8 bits).
    pub speed_limit_kmh: Option<u8>,
    /// Whether the head unit authorizes displaying the speed-limit sign (`0x1e9` `B2.4`, 1 bit).
    pub speed_display_authorized: bool,
    /// Active turn-by-turn maneuver (`0x229`, `0x0a9`, `0x3a1`).
    pub guidance: Guidance,
}

/// State of one 22.5-degree ray in the 15-segment intersection rose (`0x3a1`, `0x229`, `0x0a9`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum RoseSegment {
    /// No road arm at this angle (`0`), or invalid/unavailable (`3`).
    #[default]
    Absent,
    /// Passive road arm present at the junction (`1`).
    Road,
    /// Active maneuver exit arm (`2`).
    Active,
}

/// Fifteen 22.5-degree rays around a junction decoded from `0x3a1` (`B2.0`), `0x229` type 1
/// (`B2.0`), and `0x0a9` type 1 (`B3.0`).
///
/// Ray `0` (segment `1`) is 22.5 degrees counter-clockwise from the implicit 6 o'clock approach
/// stem; ray `3` (segment `4`) points right (3 o'clock), ray `7` (segment `8`) points straight
/// ahead (12 o'clock), and ray `11` (segment `12`) points left (9 o'clock).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct IntersectionRose {
    /// States of segments `1..=15` in counter-clockwise 22.5-degree steps from 6 o'clock.
    pub segments: [RoseSegment; 15],
}

impl IntersectionRose {
    /// Returns whether at least one segment is present (a passive road arm or an active exit).
    pub fn has_any(self) -> bool {
        self.segments.iter().any(|&seg| seg != RoseSegment::Absent)
    }

    /// Returns whether at least one segment carries an active maneuver exit arrow.
    pub fn has_active(self) -> bool {
        self.segments.contains(&RoseSegment::Active)
    }
}

/// Detailed turn-by-turn instruction decoded from `0x229`, `0x0a9` or `0x3a1`.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Guidance {
    /// True while a maneuver instruction is active.
    pub instruction_active: bool,
    /// Maneuver pictogram for the immediate instruction.
    pub picto: Option<ManeuverPicto>,
    /// Dynamic 15-segment intersection rose used for normal road turns when `picto` is absent.
    pub rose: IntersectionRose,
    /// Distance to the immediate maneuver.
    pub distance: Option<Distance>,
    /// Lit segments in the 8-segment approach bargraph (`0..=8`).
    pub bargraph: u8,
    /// True when the roundabout flag is set for this maneuver.
    pub roundabout: bool,
    /// Raw 4-bit lane guidance entries (`0` means absent; per-bit direction encoding is unknown).
    pub lane_guidance: [u8; 8],
    /// Current or next street name.
    pub street_name: String,
    /// Highway exit street name from `NavLane` / `Nav2JV`.
    pub exit_street_name: String,
    /// Overhead road panel sign text from `NavLane` / `Nav2JV`.
    pub road_panel_name: String,
}

impl Guidance {
    fn has_maneuver_graphic(&self) -> bool {
        self.picto.is_some() || self.rose.has_any()
    }
}

impl Navigation {
    /// Returns the speed limit to show on the cluster's road-sign icon when authorized and valid.
    pub fn displayed_speed_limit(&self) -> Option<u8> {
        self.speed_display_authorized.then_some(self.speed_limit_kmh).flatten()
    }

    /// Returns whether route guidance, route calculation, or a maneuver instruction is active.
    pub fn has_guidance(&self) -> bool {
        self.active || self.calculating || self.guidance.instruction_active
    }

    /// Applies `0x169` (`InfoNav`).
    pub(crate) fn apply_info_nav(&mut self, data: &[u8]) -> bool {
        self.try_apply_info_nav(data).unwrap_or(false)
    }

    fn try_apply_info_nav(&mut self, data: &[u8]) -> Option<bool> {
        let active = read_bits(data, 0, 0, 1)? != 0;
        let calculating = read_bits(data, 0, 1, 1)? != 0;
        let picto_raw = read_bits(data, 0, 2, 6)? as u8;
        let arrival_raw = read_bits(data, 3, 2, 14)?;
        let pre_dist_raw = read_bits(data, 5, 0, 13)? as u16;
        let hour = read_bits(data, 6, 5, 5)? as u8;
        let minute = read_bits(data, 7, 2, 6)? as u8;

        let mut changed = false;
        changed |= set(&mut self.active, active);
        changed |= set(&mut self.calculating, calculating);
        if active {
            changed |= set(&mut self.pre_picto, ManeuverPicto::from_raw(picto_raw));
            changed |= set(&mut self.pre_distance, Distance::from_13bit(pre_dist_raw));
            changed |= set(
                &mut self.arrival_distance_km,
                (arrival_raw != INVALID_ARRIVAL_DIST).then_some(arrival_raw),
            );
            changed |=
                set(&mut self.eta, (hour <= 23 && minute <= 59).then_some(Eta { hour, minute }));
        } else {
            changed |= set(&mut self.pre_picto, None);
            changed |= set(&mut self.pre_distance, None);
            changed |= set(&mut self.arrival_distance_km, None);
            changed |= set(&mut self.eta, None);
            changed |= set(&mut self.guidance, Guidance::default());
        }
        Some(changed)
    }

    /// Applies `0x1e9` (`InfoNav2`).
    pub(crate) fn apply_info_nav2(&mut self, data: &[u8]) -> bool {
        self.try_apply_info_nav2(data).unwrap_or(false)
    }

    fn try_apply_info_nav2(&mut self, data: &[u8]) -> Option<bool> {
        let speed_raw = read_bits(data, 0, 0, 8)? as u8;
        let authorized = read_bits(data, 2, 4, 1)? != 0;

        let mut changed = false;
        changed |= set(
            &mut self.speed_limit_kmh,
            (1..=MAX_SPEED_LIMIT_KMH).contains(&speed_raw).then_some(speed_raw),
        );
        changed |= set(&mut self.speed_display_authorized, authorized);
        Some(changed)
    }

    /// Applies `0x3a1` (`NavRosace`).
    pub(crate) fn apply_rosace(&mut self, data: &[u8]) -> bool {
        apply_rosace_fields(&mut self.guidance, data, None).unwrap_or(false)
    }

    /// Applies `0x229` (MATT Gen 1/2 USDT: `NavZoom`, `NavNomRue`, `NavLane`).
    pub(crate) fn apply_matt_gen2(&mut self, data: &[u8]) -> bool {
        let Some(kind) = read_bits(data, 0, 0, 2) else { return false };
        match kind {
            1 => self.apply_nav_zoom(data),
            2 => self.apply_nom_rue(data),
            3 => self.apply_nav_lane(data),
            _ => false,
        }
    }

    /// Applies `0x0a9` (MATT Gen 3 USDT: `Nav2Zoom`, `Nav2NomRue`, `Nav2JV`).
    pub(crate) fn apply_matt_gen3(&mut self, data: &[u8]) -> bool {
        let Some(kind) = read_bits(data, 0, 0, 4) else { return false };
        match kind {
            1 => self.apply_nav2_zoom(data),
            2 => self.apply_nom_rue(data),
            3 => self.apply_nav_lane(data),
            _ => false,
        }
    }

    fn apply_nav_zoom(&mut self, data: &[u8]) -> bool {
        let street = data
            .get(7..)
            .filter(|tail| !tail.is_empty())
            .map(|tail| decode_text(tail, MAX_STREET_BYTES));
        apply_rosace_fields(&mut self.guidance, data, street).unwrap_or(false)
    }

    fn apply_nav2_zoom(&mut self, data: &[u8]) -> bool {
        self.try_apply_nav2_zoom(data).unwrap_or(false)
    }

    fn try_apply_nav2_zoom(&mut self, data: &[u8]) -> Option<bool> {
        let active = read_bits(data, 0, 4, 1)? != 0;
        let dist_code = read_bits(data, 1, 0, 5)? as u8;
        let bargraph_mask = read_bits(data, 1, 5, 8)?;
        let rose = decode_rose(data, 3)?;
        let roundabout = read_bits(data, 11, 0, 1)? != 0;
        let picto_raw = read_bits(data, 11, 2, 6)? as u8;
        let lanes = decode_lanes(data, 12);
        let street = data
            .get(23..)
            .filter(|tail| !tail.is_empty())
            .map(|tail| decode_text(tail, MAX_STREET_BYTES));

        let mut changed = apply_maneuver_update(
            &mut self.guidance,
            ManeuverUpdate {
                active,
                picto: ManeuverPicto::from_raw(picto_raw),
                rose,
                roundabout,
                distance: Distance::from_5bit(dist_code),
                bargraph: bargraph_mask.count_ones() as u8,
                street,
            },
        );
        if active && let Some(lanes) = lanes {
            changed |= set(&mut self.guidance.lane_guidance, lanes);
        }
        Some(changed)
    }

    fn apply_nom_rue(&mut self, data: &[u8]) -> bool {
        if !self.guidance.instruction_active {
            return false;
        }
        let text = decode_text(data.get(1..).unwrap_or(&[]), MAX_STREET_BYTES);
        set(&mut self.guidance.street_name, text)
    }

    /// Applies `NavLane` (`0x229` type 3) or `Nav2JV` (`0x0a9` type 3).
    ///
    /// When `B7.7` (`active`) is clear, stale payload bytes are ignored: if a zoom/rosace
    /// maneuver is still active (`picto` or `rose` present), only the complementary
    /// lane/exit/panel overlay is cleared; otherwise the whole [`Guidance`] state is reset.
    fn apply_nav_lane(&mut self, data: &[u8]) -> bool {
        self.try_apply_nav_lane(data).unwrap_or(false)
    }

    fn try_apply_nav_lane(&mut self, data: &[u8]) -> Option<bool> {
        let lanes = decode_lanes(data, 1)?;
        let bargraph_mask = read_bits(data, 6, 0, 8)?;
        let dist_code = read_bits(data, 7, 0, 5)? as u8;
        let active = read_bits(data, 7, 7, 1)? != 0;

        if !active {
            return Some(if self.guidance.has_maneuver_graphic() {
                clear_complementary_fields(&mut self.guidance)
            } else {
                set(&mut self.guidance, Guidance::default())
            });
        }

        let mut changed = false;
        if !self.guidance.instruction_active {
            changed |= clear_string(&mut self.guidance.street_name);
        }
        changed |= set(&mut self.guidance.instruction_active, true);
        changed |= set(&mut self.guidance.bargraph, bargraph_mask.count_ones() as u8);
        changed |= set(&mut self.guidance.distance, Distance::from_5bit(dist_code));
        changed |= set(&mut self.guidance.lane_guidance, lanes);
        changed |= set(
            &mut self.guidance.exit_street_name,
            decode_text(data.get(8..).unwrap_or(&[]), MAX_EXIT_STREET_BYTES),
        );
        changed |= set(
            &mut self.guidance.road_panel_name,
            decode_text(data.get(24..).unwrap_or(&[]), MAX_ROAD_PANEL_BYTES),
        );
        Some(changed)
    }
}

struct ManeuverUpdate {
    active: bool,
    picto: Option<ManeuverPicto>,
    rose: IntersectionRose,
    roundabout: bool,
    distance: Option<Distance>,
    bargraph: u8,
    street: Option<String>,
}

/// Shared 7-byte header of `0x3a1` (`NavRosace`) and `0x229` type 1 (`NavZoom`).
fn apply_rosace_fields(
    guidance: &mut Guidance,
    data: &[u8],
    street: Option<String>,
) -> Option<bool> {
    let active = read_bits(data, 0, 2, 1)? != 0;
    let dist_code = read_bits(data, 0, 3, 5)? as u8;
    let bargraph_mask = read_bits(data, 1, 0, 8)?;
    let rose = decode_rose(data, 2)?;
    let roundabout = read_bits(data, 5, 6, 1)? != 0;
    let picto_raw = read_bits(data, 6, 2, 6)? as u8;
    Some(apply_maneuver_update(
        guidance,
        ManeuverUpdate {
            active,
            picto: ManeuverPicto::from_raw(picto_raw),
            rose,
            roundabout,
            distance: Distance::from_5bit(dist_code),
            bargraph: bargraph_mask.count_ones() as u8,
            street,
        },
    ))
}

/// Updates maneuver fields atomically while keeping complementary lane/exit/road-panel details
/// across repeated zoom/rosace frames of the *same* maneuver. Deactivation resets [`Guidance`]
/// completely, ignoring any stale payload bytes in the inactive frame; transitioning to a new
/// maneuver clears stale complementary fields and any street name not replaced by the new frame.
fn apply_maneuver_update(guidance: &mut Guidance, update: ManeuverUpdate) -> bool {
    if !update.active {
        return set(guidance, Guidance::default());
    }
    let maneuver_changed = !guidance.instruction_active
        || (guidance.has_maneuver_graphic()
            && (guidance.picto != update.picto
                || guidance.rose != update.rose
                || guidance.roundabout != update.roundabout));

    let mut changed = false;
    changed |= set(&mut guidance.instruction_active, true);
    changed |= set(&mut guidance.distance, update.distance);
    changed |= set(&mut guidance.bargraph, update.bargraph);
    changed |= set(&mut guidance.roundabout, update.roundabout);
    changed |= set(&mut guidance.picto, update.picto);
    changed |= set(&mut guidance.rose, update.rose);
    if maneuver_changed {
        changed |= clear_complementary_fields(guidance);
        if update.street.is_none() {
            changed |= clear_string(&mut guidance.street_name);
        }
    }
    if let Some(name) = update.street {
        changed |= set(&mut guidance.street_name, name);
    }
    changed
}

/// Decodes fifteen consecutive 2-bit intersection-rose segments starting at `B<start_byte>.0`.
fn decode_rose(data: &[u8], start_byte: usize) -> Option<IntersectionRose> {
    let mut segments = [RoseSegment::Absent; 15];
    for (i, slot) in segments.iter_mut().enumerate() {
        let bit_offset = i * 2;
        let byte = start_byte + bit_offset / 8;
        let bit = bit_offset % 8;
        *slot = match read_bits(data, byte, bit, 2)? {
            1 => RoseSegment::Road,
            2 => RoseSegment::Active,
            _ => RoseSegment::Absent,
        };
    }
    Some(IntersectionRose { segments })
}

fn clear_complementary_fields(guidance: &mut Guidance) -> bool {
    let mut changed = false;
    changed |= set(&mut guidance.lane_guidance, [0; 8]);
    changed |= clear_string(&mut guidance.exit_street_name);
    changed |= clear_string(&mut guidance.road_panel_name);
    changed
}

fn clear_string(slot: &mut String) -> bool {
    if slot.is_empty() {
        return false;
    }
    slot.clear();
    true
}

/// Decodes eight 4-bit lane guidance nibbles starting at `B<start_byte>.0`.
fn decode_lanes(data: &[u8], start_byte: usize) -> Option<[u8; 8]> {
    let mut out = [0u8; 8];
    for (i, slot) in out.iter_mut().enumerate() {
        let byte = start_byte + i / 2;
        let bit = (i % 2) * 4;
        *slot = read_bits(data, byte, bit, 4)? as u8;
    }
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn decodes_metric_distance_steps() {
        assert_eq!(Distance::from_5bit(0), Some(Distance::Meters(0)));
        assert_eq!(Distance::from_5bit(5), Some(Distance::Meters(50)));
        assert_eq!(Distance::from_5bit(10), Some(Distance::Meters(100)));
        assert_eq!(Distance::from_5bit(13), Some(Distance::Meters(250)));
        assert_eq!(Distance::from_5bit(16), Some(Distance::Meters(400)));
        assert_eq!(Distance::from_5bit(20), Some(Distance::Meters(1200)));
        assert_eq!(Distance::from_5bit(28), Some(Distance::Meters(2800)));
        assert_eq!(Distance::from_5bit(29), Some(Distance::Kilometers(3)));
        assert_eq!(Distance::from_5bit(30), Some(Distance::Kilometers(4)));
        assert_eq!(Distance::from_5bit(31), None);

        assert_eq!(Distance::from_13bit(40), Some(Distance::Kilometers(14)));
        assert_eq!(Distance::from_13bit(0x1fff), None);
    }

    #[test]
    fn classifies_maneuver_pictograms_and_roundabout_override() {
        assert_eq!(ManeuverPicto::from_raw(0), None);
        assert_eq!(ManeuverPicto::from_raw(63), None);
        assert_eq!(ManeuverPicto::from_raw(64), None);
        assert_eq!(ManeuverPicto::from_raw(70), None);
        let turn_right = ManeuverPicto::from_raw(6).unwrap();
        assert_eq!(turn_right.code(), 6);
        assert_eq!(turn_right.shape(false), ManeuverShape::Turn(Side::Right));
        assert_eq!(turn_right.shape(true), ManeuverShape::Roundabout);
        assert_eq!(ManeuverPicto::from_raw(1).unwrap().shape(false), ManeuverShape::Straight);
        assert_eq!(
            ManeuverPicto::from_raw(12).unwrap().shape(false),
            ManeuverShape::Turn(Side::Left)
        );
        assert_eq!(
            ManeuverPicto::from_raw(16).unwrap().shape(false),
            ManeuverShape::UTurn(Side::Left)
        );
        assert_eq!(
            ManeuverPicto::from_raw(20).unwrap().shape(false),
            ManeuverShape::Exit(Side::Right)
        );
        assert_eq!(ManeuverPicto::from_raw(36).unwrap().shape(false), ManeuverShape::Destination);
        assert_eq!(ManeuverPicto::from_raw(50).unwrap().shape(false), ManeuverShape::Other(50));
    }

    #[test]
    fn decodes_info_nav_and_clears_guidance_when_inactive() {
        let mut nav = Navigation::default();
        let mut zoom = vec![0x6d, 0b1111_0000, 0, 0, 0, 0, 6];
        zoom.extend_from_slice(b"Mainzer Landstr.");
        assert!(nav.apply_matt_gen2(&zoom));
        assert!(nav.guidance.instruction_active);
        assert_eq!(nav.guidance.distance, Some(Distance::Meters(250)));
        assert_eq!(nav.guidance.bargraph, 4);
        assert_eq!(nav.guidance.picto.map(ManeuverPicto::code), Some(6));
        assert_eq!(nav.guidance.street_name, "Mainzer Landstr.");

        let mut info = [0u8; 8];
        info[0] = 0b1000_0110;
        info[3] = 0b1100_0000;
        info[4] = 18;
        info[6] = (13 << 3) | (14 >> 2);
        info[7] = ((14 & 0x03) << 6) | 35;
        assert!(nav.apply_info_nav(&info));
        assert!(nav.active);
        assert_eq!(nav.pre_picto.map(ManeuverPicto::code), Some(6));
        assert_eq!(nav.pre_distance, Some(Distance::Meters(250)));
        assert_eq!(nav.arrival_distance_km, Some(18));
        assert_eq!(nav.eta, Some(Eta { hour: 14, minute: 35 }));

        // Inactive 0x169 with non-zero leftover ETA/distance/picto bytes clears all route fields.
        info[0] = 0b0000_0110; // active=0, calculating=0, stale picto=6
        assert!(nav.apply_info_nav(&info));
        assert!(!nav.active);
        assert!(!nav.has_guidance());
        assert_eq!(nav.pre_picto, None);
        assert_eq!(nav.pre_distance, None);
        assert_eq!(nav.arrival_distance_km, None);
        assert_eq!(nav.eta, None);
        assert_eq!(nav.guidance, Guidance::default());

        // Calculating while active=0 still counts as active guidance for "Calculating...".
        info[0] = 0b0100_0000;
        assert!(nav.apply_info_nav(&info));
        assert!(nav.calculating);
        assert!(nav.has_guidance());
        assert_eq!(nav.eta, None);
    }

    #[test]
    fn speed_limit_requires_authorization_and_valid_range() {
        let mut nav = Navigation::default();
        assert!(nav.apply_info_nav2(&[50, 0xff, 0x00, 0x00]));
        assert_eq!(nav.displayed_speed_limit(), None);

        assert!(nav.apply_info_nav2(&[50, 0xff, 0x08, 0x00]));
        assert_eq!(nav.displayed_speed_limit(), Some(50));

        assert!(nav.apply_info_nav2(&[0xff, 0xff, 0x08, 0x00]));
        assert_eq!(nav.displayed_speed_limit(), None);
    }

    #[test]
    fn alternating_zoom_and_lane_frames_preserve_same_maneuver_and_clear_on_maneuver_change() {
        let mut nav = Navigation::default();

        // First maneuver: right turn (picto 6) at 250 m.
        let mut zoom1 = vec![0x6d, 0b1111_0000, 0, 0, 0, 0, 6];
        zoom1.extend_from_slice(b"Mainzer Landstr.");
        assert!(nav.apply_matt_gen2(&zoom1));

        // Complementary lane/JV frame for the same maneuver.
        let mut lane = vec![0u8; 24];
        lane[0] = 0xc0; // 0x229 type 3
        lane[1] = 0x12;
        lane[6] = 0b1111_1000;
        lane[7] = (12 << 3) | 1; // 200 m, active
        lane[8..15].copy_from_slice(b"Exit 12");
        lane.extend_from_slice(b"Frankfurt West");
        assert!(nav.apply_matt_gen2(&lane));
        assert_eq!(nav.guidance.lane_guidance[0], 1);
        assert_eq!(nav.guidance.exit_street_name, "Exit 12");
        assert_eq!(nav.guidance.road_panel_name, "Frankfurt West");

        // Another zoom frame for the *same* maneuver (picto 6, closer at 150 m): must NOT wipe
        // complementary lane, exit, or road-panel fields.
        let mut zoom2 = vec![0x6b, 0b1111_1100, 0, 0, 0, 0, 6];
        zoom2.extend_from_slice(b"Mainzer Landstr.");
        assert!(nav.apply_matt_gen2(&zoom2));
        assert_eq!(nav.guidance.distance, Some(Distance::Meters(150)));
        assert_eq!(nav.guidance.lane_guidance[0], 1);
        assert_eq!(nav.guidance.exit_street_name, "Exit 12");
        assert_eq!(nav.guidance.road_panel_name, "Frankfurt West");

        // Next maneuver: left turn (picto 12) at 400 m -> clears stale lane, exit and panel.
        let mut zoom3 = vec![0x70, 0b1100_0000, 0, 0, 0, 0, 12];
        zoom3.extend_from_slice(b"Berliner Str.");
        assert!(nav.apply_matt_gen2(&zoom3));
        assert_eq!(nav.guidance.picto.map(ManeuverPicto::code), Some(12));
        assert_eq!(nav.guidance.street_name, "Berliner Str.");
        assert_eq!(nav.guidance.lane_guidance, [0; 8]);
        assert!(nav.guidance.exit_street_name.is_empty());
        assert!(nav.guidance.road_panel_name.is_empty());
    }

    #[test]
    fn decodes_rosace_nom_rue_and_matt_gen3_and_clears_when_deactivated() {
        let mut nav = Navigation::default();
        let mut zoom = vec![0u8; 23];
        zoom[0] = 0x18;
        zoom[1] = (16 << 3) | 0b111;
        zoom[2] = 0b1100_0000;
        zoom[11] = 0x80 | 26;
        zoom[12] = 0x81;
        zoom.extend_from_slice(b"A66 Wiesbaden");
        assert!(nav.apply_matt_gen3(&zoom));
        assert_eq!(nav.guidance.distance, Some(Distance::Meters(400)));
        assert_eq!(nav.guidance.bargraph, 5);
        assert!(nav.guidance.roundabout);
        assert_eq!(nav.guidance.lane_guidance[0], 8);
        assert_eq!(nav.guidance.street_name, "A66 Wiesbaden");

        // Complementary Gen-3 JV frame for the same maneuver keeps street name and adds exit/panel.
        let mut jv = vec![0u8; 24];
        jv[0] = 0x30;
        jv[1] = 0x12;
        jv[6] = 0b1111_1100;
        jv[7] = (10 << 3) | 1;
        jv[8..15].copy_from_slice(b"Exit 12");
        jv.extend_from_slice(b"Frankfurt West");
        assert!(nav.apply_matt_gen3(&jv));
        assert_eq!(nav.guidance.street_name, "A66 Wiesbaden");
        assert_eq!(nav.guidance.exit_street_name, "Exit 12");
        assert_eq!(nav.guidance.road_panel_name, "Frankfurt West");

        // 0x229 type 2 (NavNomRue) updates street name.
        let mut rue = vec![0x81];
        rue.extend_from_slice(b"Berliner Str.");
        assert!(nav.apply_matt_gen2(&rue));
        assert_eq!(nav.guidance.street_name, "Berliner Str.");

        // 0x3a1 (NavRosace) active=0 with non-zero leftover payload clears the whole guidance.
        assert!(nav.apply_rosace(&[0x0d, 0b1111_0000, 0, 0, 0, 0x02, 6]));
        assert_eq!(nav.guidance, Guidance::default());
    }

    #[test]
    fn maneuver_change_without_street_and_short_or_inactive_lane_frames_clear_stale_fields() {
        let mut nav = Navigation::default();

        // Active zoom maneuver with street name, then lane overlay with exit + road panel.
        let mut zoom = vec![0x6d, 0b1111_0000, 0, 0, 0, 0, 6];
        zoom.extend_from_slice(b"Mainzer Landstr.");
        assert!(nav.apply_matt_gen2(&zoom));
        let mut lane = vec![0u8; 24];
        lane[0] = 0xc0;
        lane[1] = 0x12;
        lane[6] = 0b1111_1000;
        lane[7] = (12 << 3) | 1;
        lane[8..15].copy_from_slice(b"Exit 12");
        lane.extend_from_slice(b"Frankfurt West");
        assert!(nav.apply_matt_gen2(&lane));

        // Shorter active lane frame (8 bytes) clears omitted exit and road panel strings.
        assert!(nav.apply_matt_gen2(&[0xc0, 0x34, 0, 0, 0, 0, 0b1100_0000, (10 << 3) | 1]));
        assert_eq!(nav.guidance.lane_guidance[0], 3);
        assert!(nav.guidance.exit_street_name.is_empty());
        assert!(nav.guidance.road_panel_name.is_empty());

        // Inactive lane frame with non-zero leftover payload clears only lane overlay when a zoom
        // maneuver is still active.
        assert!(nav.apply_matt_gen2(&[0xc0, 0x99, 0, 0, 0, 0, 0xff, 15 << 3]));
        assert!(nav.guidance.instruction_active);
        assert_eq!(nav.guidance.picto.map(ManeuverPicto::code), Some(6));
        assert_eq!(nav.guidance.distance, Some(Distance::Meters(100)));
        assert_eq!(nav.guidance.lane_guidance, [0; 8]);
        assert_eq!(nav.guidance.street_name, "Mainzer Landstr.");

        // New maneuver via NavRosace (no street tail) clears the previous maneuver's street name.
        assert!(nav.apply_rosace(&[0x30, 0b1100_0000, 0, 0, 0, 0, 12]));
        assert_eq!(nav.guidance.picto.map(ManeuverPicto::code), Some(12));
        assert!(nav.guidance.street_name.is_empty());

        // Standalone NavLane (no zoom picto) deactivated with non-zero payload resets Guidance.
        let mut lane_only = Navigation::default();
        // Inactive NavNomRue is ignored and does not leak into a later standalone NavLane.
        let mut stale_rue = vec![0x81];
        stale_rue.extend_from_slice(b"Stale Street");
        assert!(!lane_only.apply_matt_gen2(&stale_rue));
        assert_eq!(lane_only.guidance, Guidance::default());

        assert!(lane_only.apply_matt_gen2(&lane));
        assert!(lane_only.guidance.instruction_active);
        assert!(lane_only.guidance.street_name.is_empty());
        assert!(lane_only.apply_matt_gen2(&[0xc0, 0x55, 0, 0, 0, 0, 0xff, 14 << 3]));
        assert_eq!(lane_only.guidance, Guidance::default());
    }

    #[test]
    fn decodes_live_intersection_rose_across_rosace_gen2_and_gen3_frames() {
        let mut nav = Navigation::default();

        // Real firmware 0x169 (InfoNav): active=1, pre_picto=7, 1 km arrival, 20 m pre, ETA 07:25.
        assert!(nav.apply_info_nav(&[0x87, 0x3f, 0xff, 0x00, 0x01, 0x00, 0x11, 0xd9]));
        assert!(nav.active);
        assert!(!nav.calculating);
        assert_eq!(nav.pre_picto.map(ManeuverPicto::code), Some(7));
        assert_eq!(nav.pre_distance, Some(Distance::Meters(20)));
        assert_eq!(nav.arrival_distance_km, Some(1));
        assert_eq!(nav.eta, Some(Eta { hour: 7, minute: 25 }));

        // Real firmware 0x229 type 1 (NavZoom): active=1, 20 m, bargraph=8, rose=00 81 00 00
        // (segment 5 active turn right-northeast, segment 8 passive road straight ahead), picto=0.
        let mut gen2 = vec![0x62, 0xff, 0x00, 0x81, 0x00, 0x00, 0x00];
        gen2.extend_from_slice(b"Neuer Jungfernstieg\0");
        assert!(nav.apply_matt_gen2(&gen2));
        assert!(nav.guidance.instruction_active);
        assert_eq!(nav.guidance.picto, None);
        assert_eq!(nav.guidance.distance, Some(Distance::Meters(20)));
        assert_eq!(nav.guidance.bargraph, 8);
        assert_eq!(nav.guidance.street_name, "Neuer Jungfernstieg");
        assert_eq!(nav.guidance.rose.segments[4], RoseSegment::Active);
        assert_eq!(nav.guidance.rose.segments[7], RoseSegment::Road);
        assert!(nav.guidance.rose.has_active());

        // Real firmware 0x0a9 type 1 (Nav2Zoom) for the same maneuver at 100 m carries the same
        // rose shifted to B3..B6 and lane guidance nibbles.
        let mut gen3 = vec![
            0x18, 0x57, 0xf8, 0x00, 0x81, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x11, 0x1b,
            0x81, 0x11, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
        ];
        gen3.extend_from_slice(b"Neuer Jungfernstieg\0");
        assert!(nav.apply_matt_gen3(&gen3));
        assert_eq!(nav.guidance.distance, Some(Distance::Meters(100)));
        assert_eq!(nav.guidance.rose.segments[4], RoseSegment::Active);
        assert_eq!(nav.guidance.rose.segments[7], RoseSegment::Road);
        assert_eq!(nav.guidance.lane_guidance[3], 0x0b);

        // Matching 0x3a1 (NavRosace, no street tail) for the same rose preserves street & lanes.
        assert!(!nav.apply_rosace(&[0x2a, 0xff, 0x00, 0x81, 0x00, 0x00, 0x00, 0x00]));
        assert_eq!(nav.guidance.street_name, "Neuer Jungfernstieg");
        assert_eq!(nav.guidance.lane_guidance[3], 0x0b);

        // Next maneuver with a different rose (segment 12 active left turn) clears stale street
        // and lane guidance even though picto remains None.
        assert!(nav.apply_rosace(&[0x2a, 0xf0, 0x00, 0x00, 0x02, 0x00, 0x00, 0x00]));
        assert_eq!(nav.guidance.rose.segments[11], RoseSegment::Active);
        assert_eq!(nav.guidance.rose.segments[4], RoseSegment::Absent);
        assert!(nav.guidance.street_name.is_empty());
        assert_eq!(nav.guidance.lane_guidance, [0; 8]);
    }
}
