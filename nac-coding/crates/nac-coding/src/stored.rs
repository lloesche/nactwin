//! The coding as the unit's flash has it, which is there twice: as packed zones, which the coding
//! service reads, and as single settings, which the unit's programs read. Writing a zone sets all
//! of its settings, so before a change both have to agree.

use nac_coding_link::{ZoneChange, Zones, hex, zones};
use nac_iio::ImageId;
use nac_iio::nba::{self, BlockState, Flash, Map, Volume};
use nac_iio::secured::Secured;
use nac_image::factory::catalog;

use crate::layout::Layout;
use crate::message::{Message, Result};

/// The key under which the flash has a zone.
pub fn zone_key(zone: u16) -> Option<u16> {
    let resource = format!("ERG_OVIP_SSW_TELECODING_FCT_{}", zones::find(zone)?.resource);
    Some(catalog::lookup(&resource)?.id)
}

/// Both copies of the coding, from an image of the flash.
#[derive(Debug)]
pub struct StoredCoding(Secured);

impl StoredCoding {
    /// Finds the coding in the flash partition's image.
    pub fn parse(image: &[u8]) -> Result<Self> {
        let layout = nba::Layout::UNIT;
        let mut image = Image(image);
        let map = Map::scan(&mut image, layout, Volume::UNIT)?;
        nba::read_pair(&mut image, layout, &map, ImageId::SECURED, ImageId::SECURED_ALT)?
            .and_then(|(header, container)| Secured::parse(header.data(&container)?))
            .map(Self)
            .ok_or_else(|| {
                Message::new(
                    "the coding can't be found in the unit's flash, or is damaged there; nothing \
                     was changed",
                )
            })
    }

    /// Checks that `changes` change no more than they say, `zones` being the coding as the coding
    /// service reads it. If the flash lacks something that would be written, returns the dangers.
    pub fn check(
        &self,
        layout: &Layout,
        zones: &Zones,
        changes: &[ZoneChange],
    ) -> Result<Vec<String>> {
        let mut different = Vec::new();
        let mut dangers = Vec::new();
        for ZoneChange { zone, .. } in changes {
            let stored = zone_key(*zone).and_then(|key| self.0.get(key));
            if let Some(stored) = stored.filter(|stored| *stored != zones[zone]) {
                different.push(format!(
                    "zone {zone:04X}: {} in the flash, but {} from the coding service",
                    hex(stored),
                    hex(&zones[zone])
                ));
            }
            let (mut absent, mut count) = (0, 0);
            for setting in layout.settings.iter().filter(|setting| setting.field.zone == *zone) {
                let in_zone = setting.field.get(zones);
                for name in &setting.names {
                    count += 1;
                    match name.info.and_then(|info| self.0.get(info.id)) {
                        // Some resources go on with bytes that the coding doesn't set.
                        Some(single) if single.starts_with(&in_zone) => {}
                        Some(single) => different.push(format!(
                            "{} ({}): {} in the zone, but {} as a single setting",
                            name.code().unwrap_or(&name.resource),
                            setting.title(),
                            setting.describe(&in_zone),
                            setting.describe(&single[..single.len().min(in_zone.len())])
                        )),
                        None => absent += 1,
                    }
                }
            }
            let lacks = match (stored, absent) {
                (Some(_), 0) => continue,
                (Some(_), _) => format!("{absent} of its {count} settings"),
                (None, 0) => "it as a whole".to_owned(),
                (None, _) => format!("it as a whole, nor of {absent} of its {count} settings"),
            };
            dangers.push(format!(
                "zone {zone:04X}: the unit's flash has no copy of {lacks}, so it was never fully \
                 coded; the change also sets all the zone's other settings, with an unknown effect"
            ));
        }
        if different.is_empty() {
            return Ok(dangers);
        }
        let different: String = different.iter().map(|what| format!("\n  {what}")).collect();
        Err(Message::new(format!(
            "the unit stores its coding twice, and the two copies differ. The change would \
             silently change these settings too, so nothing was changed:{different}\nTry again. If \
             it stays like this, don't change this unit with nac-coding."
        )))
    }
}

/// An image of the flash partition without its out-of-band bytes.
///
/// Those would tell the blocks in use from discarded ones. Here all count as in use, and of
/// several copies of a block the one with the highest update count is the current one anyway.
struct Image<'a>(&'a [u8]);

impl Flash for Image<'_> {
    type Error = Message;

    fn read_page(&mut self, page: u32, data: &mut [u8]) -> Result<()> {
        let start = page as usize * data.len();
        let bytes = self.0.get(start..start + data.len());
        data.copy_from_slice(bytes.ok_or_else(|| Message::new("the flash's image is too short"))?);
        Ok(())
    }

    fn read_oob(&mut self, _: u32, oob: &mut [u8]) -> Result<()> {
        // The block's state is at the end.
        let state = BlockState::InUse.code();
        let start = oob.len() - state.len();
        oob[start..].copy_from_slice(&state);
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testing::{self, Keys};

    #[test]
    fn every_zone_has_a_key_of_its_own() {
        let keys: std::collections::BTreeSet<u16> =
            zones::ALL.iter().map(|zone| zone_key(zone.id).unwrap()).collect();
        assert_eq!(keys.len(), zones::ALL.len());
        assert_eq!(zone_key(0x2114), Some(0x8085));
        assert_eq!(zone_key(0x2102), None);
    }

    fn key(resource: &str) -> u16 {
        catalog::lookup(resource).unwrap().id
    }

    /// Checks a change of zone 2114 on a unit whose flash has `keys`.
    fn check(keys: &Keys) -> Result<Vec<String>> {
        let zones = testing::zones();
        let change = ZoneChange { zone: 0x2114, old: vec![0x10, 0], new: vec![0x90, 0] };
        StoredCoding::parse(&testing::flash(keys))?.check(&testing::layout(), &zones, &[change])
    }

    #[test]
    fn copies_that_agree_are_fine() {
        let mut keys = testing::keys(&testing::zones());
        assert_eq!(check(&keys), Ok(Vec::new()));
        // As on a real unit, whose resource has a second byte that isn't in the zone.
        keys.insert(key("ERG_OVIP_D2E_BTEL_ATT_DG_CONF_INTERNET_001"), vec![0, 1]);
        assert_eq!(check(&keys), Ok(Vec::new()));
        keys.insert(key("ERG_OVIP_D2E_BTEL_ATT_DG_CONF_INTERNET_001"), vec![1, 0]);
        assert!(check(&keys).is_err());
    }

    #[test]
    fn settings_that_would_change_silently_are_named() {
        let mut keys = testing::keys(&testing::zones());
        keys.insert(key("ERG_OVIP_EHT_BTEL_CONF_WEB_PORTAL_001"), vec![0]);
        // Another zone isn't written, so what is in it doesn't matter.
        keys.insert(key("ERG_OVIP_DME_BTEL_DAT_DG_BRAND_CFG_000"), vec![2]);
        let problem = check(&keys).unwrap_err().to_string();
        assert!(problem.contains("EHT (") && !problem.contains("DME"), "{problem}");
        assert!(problem.contains("On in the zone, but Off as a single setting"), "{problem}");

        // This also holds if the flash lacks the zone.
        keys.remove(&zone_key(0x2114).unwrap());
        assert!(check(&keys).unwrap_err().to_string().contains("EHT ("));
    }

    #[test]
    fn a_zone_that_the_coding_service_reads_differently_is_refused() {
        let mut keys = testing::keys(&testing::zones());
        keys.insert(zone_key(0x2114).unwrap(), vec![0x30, 0]);
        assert!(check(&keys).unwrap_err().to_string().contains("3000 in the flash"));
    }

    #[test]
    fn what_was_never_coded_is_a_danger() {
        let mut keys = testing::keys(&testing::zones());
        keys.remove(&key("ERG_OVIP_BZ3_BTEL_ATT_DG_INTERNET_000"));
        let dangers = check(&keys).unwrap();
        assert!(dangers[0].contains("no copy of 1 of its 3 settings"), "{dangers:?}");

        keys.remove(&zone_key(0x2114).unwrap());
        let dangers = check(&keys).unwrap();
        assert!(dangers[0].contains("it as a whole, nor of 1 of its 3 settings"), "{dangers:?}");
        assert_eq!(dangers.len(), 1);
    }

    #[test]
    fn the_newer_copy_of_a_block_counts() {
        let mut keys = testing::keys(&testing::zones());
        let mut image = testing::flash(&keys);
        keys.insert(zone_key(0x2114).unwrap(), vec![0x30, 0]);
        testing::write_coding(&mut image, &keys, 17, 2);
        let newer = StoredCoding::parse(&image).unwrap();
        assert_eq!(newer.0.get(zone_key(0x2114).unwrap()), Some(&[0x30, 0][..]));
    }

    #[test]
    fn a_flash_without_the_coding_is_refused() {
        let empty = vec![0xFF; nac_coding_link::FLASH_LEN as usize];
        assert!(StoredCoding::parse(&empty).is_err());
        assert!(StoredCoding::parse(&empty[..1000]).is_err());
    }
}
