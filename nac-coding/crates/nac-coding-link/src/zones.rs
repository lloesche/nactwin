//! The coding's zones, as the coding service of the supported firmware numbers them.

/// One zone: the smallest part of the coding that is read or written.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Zone {
    /// The number diagnostic tools know it by, e.g. `0x2114`.
    pub id: u16,
    /// The number of the coding service's function that writes it. The one that reads it has the
    /// same number in its upper half.
    pub function: u16,
    /// Its length in bytes.
    pub len: usize,
    /// The end of the name of the resource that the unit stores it in.
    pub resource: &'static str,
}

const fn zone(function: u16, id: u16, len: usize, resource: &'static str) -> Zone {
    Zone { id, function, len, resource }
}

/// Every zone the service has, by function.
pub const ALL: [Zone; 46] = [
    zone(1, 0x2100, 2, "AAS"),
    zone(2, 0x2104, 4, "AUDIO"),
    zone(3, 0x2107, 1, "BT"),
    zone(4, 0x210A, 1, "CHANGER_CD"),
    zone(5, 0x2112, 1, "HDC"),
    zone(6, 0x2114, 2, "INTERNET"),
    zone(7, 0x2117, 4, "RADIO"),
    zone(8, 0x2118, 2, "RADIO_NUM"),
    zone(9, 0x2113, 11, "HY"),
    zone(10, 0x2116, 5, "NAV"),
    zone(11, 0x2101, 1, "AFIL"),
    zone(13, 0x2103, 2, "ARTIV"),
    zone(14, 0x2108, 9, "BTEL"),
    zone(15, 0x2109, 1, "CAFR"),
    zone(16, 0x210B, 1, "CHECK"),
    zone(17, 0x210C, 2, "CITYPARK"),
    zone(18, 0x210D, 4, "CLIM"),
    zone(19, 0x210E, 1, "DSG"),
    zone(20, 0x210F, 1, "ECRAN_PRINCIPAL"),
    zone(21, 0x2110, 1, "ECRAN_SECONDAIRE"),
    zone(22, 0x2115, 1, "MPD"),
    zone(23, 0x2119, 1, "SAM"),
    zone(24, 0x211A, 1, "STT"),
    zone(25, 0x211B, 8, "XVV"),
    zone(26, 0x211D, 1, "ASR"),
    zone(28, 0x211F, 1, "LANG"),
    zone(29, 0x2120, 1, "LKA"),
    zone(30, 0x2121, 1, "ACV"),
    zone(32, 0x2123, 1, "ALARM"),
    zone(33, 0x2124, 1, "LUM"),
    zone(34, 0x2125, 5, "OBC"),
    zone(35, 0x2105, 2, "AVP"),
    zone(36, 0x2106, 1, "AVR"),
    zone(37, 0x211C, 1, "WIFI"),
    zone(38, 0x2126, 1, "CPUSH"),
    zone(39, 0x2127, 44, "IHM"),
    zone(40, 0x2128, 1, "SPY"),
    zone(41, 0x2129, 2, "LVDS"),
    zone(48, 0x212A, 41, "VISOPARK"),
    zone(49, 0x212C, 1, "ION"),
    zone(50, 0x212D, 1, "PPS"),
    zone(51, 0x212E, 1, "IDVR"),
    zone(52, 0x212F, 1, "AUDIO2"),
    zone(53, 0x2130, 1, "BTA"),
    zone(54, 0x2131, 1, "ANDROID"),
    zone(55, 0x2132, 2, "IDVR_HMI"),
];

/// The zone with the number `id`.
pub fn find(id: u16) -> Option<Zone> {
    ALL.into_iter().find(|zone| zone.id == id)
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeSet;

    use super::*;

    #[test]
    fn every_zone_and_function_is_there_once() {
        assert_eq!(ALL.iter().map(|zone| zone.id).collect::<BTreeSet<_>>().len(), ALL.len());
        assert_eq!(ALL.iter().map(|zone| zone.function).collect::<BTreeSet<_>>().len(), ALL.len());
        assert_eq!(find(0x2114), Some(zone(6, 0x2114, 2, "INTERNET")));
        assert_eq!(find(0x2102), None);
    }
}
