//! A unit in memory with made-up tables, for tests.

use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU32, Ordering};

use nac_coding_link::{Error, FLASH_LEN, Info, SUPPORTED_FIRMWARE, Unit, ZoneChange, Zones, zones};
use nac_iio::ImageId;
use nac_iio::image::Writes;
use nac_iio::nba::{self, BlockHeader, HEADER_PAGES};
use nac_iio::secured::Secured;

use crate::layout::Layout;
use crate::stored;

/// The settings in the made-up tables: zone, first byte, length, mask and resource. An empty
/// resource is one that the second table lacks.
const SETTINGS: &[(u16, usize, usize, u8, &str)] = &[
    (0x2108, 2, 1, 0xE0, "ERG_OVIP_DME_BTEL_DAT_DG_BRAND_CFG_000"),
    (0x2108, 6, 1, 0x80, "ERG_OVIP_DZK_BTEL_DRIVER_REST_CFG_000"),
    (0x2108, 6, 1, 0x20, "ERG_OIP_MMS_IPOD_USE_HOST_MODE"),
    (0x2108, 6, 1, 0x20, "ERG_OVIP_DZR_BTEL_DIPO_ON_OFF_000"),
    (0x210C, 0, 1, 0x60, "ERG_OVIP_D7L_BTEL_ATT_DG_CFG_CITYPARK_000"),
    (0x210C, 0, 1, 0x1F, "ERG_OVIP_DMH_BTEL_DG_CPAS_PUSH_POS_000"),
    (0x210C, 1, 1, 0x80, "ERG_OVIP_DMH_BTEL_DG_CPAS_PUSH_PANEL_000"),
    (0x2114, 0, 1, 0x80, "ERG_OVIP_BZ3_BTEL_ATT_DG_INTERNET_000"),
    (0x2114, 0, 1, 0x60, "ERG_OVIP_D2E_BTEL_ATT_DG_CONF_INTERNET_001"),
    (0x2114, 0, 1, 0x10, "ERG_OVIP_EHT_BTEL_CONF_WEB_PORTAL_001"),
    (0x211B, 1, 1, 0xFF, "ERG_DRK_BTEL_XVV_MAX_000"),
    (0x211C, 0, 1, 0x80, "ERG_DTU_BTEL_CONNECT_WIFI_CLI_000"),
    (0x211D, 0, 1, 0x01, "ERG_OVIP_BTEL_ASR_PUSH_LED_000"),
    (0x211D, 0, 1, 0x01, "ERG_OVIP_E7Z_BTEL_ASR_PUSH_LED_000"),
    (0x2125, 0, 1, 0x03, "ERG_DUP_BTEL_OBC_PAGE_000"),
    (0x2127, 4, 1, 0xFF, "ERG_DSA_BTEL_NOM_ITEM1_FAMILLE__1_000"),
    (0x2128, 0, 1, 0x02, "ERG_MADE_UP"),
    (0x2128, 0, 1, 0x01, ""),
    (0x212A, 0, 41, 0xFF, "ERG_OVIP_VISIOPARK_TELE"),
];

/// A unit's tables, as short as they can be.
pub fn info() -> Info {
    let (mut coding, mut resources) = ("<CAF><Data>".to_owned(), "<MAPF><MapCToP>".to_owned());
    for zone in zones::ALL {
        let _ = write!(
            coding,
            r#"<Datagroup address="{:04X}h" name="Zone_{0:04X}" units="{:X}h">"#,
            zone.id, zone.len
        );
        let _ = write!(resources, r#"<Datagroup name="Zone_{:04X}">"#, zone.id);
        for (_, start, len, mask, resource) in SETTINGS.iter().filter(|row| row.0 == zone.id) {
            let function = resource.strip_prefix("ERG_").unwrap_or("NO_RESOURCE");
            let _ = write!(
                coding,
                r#"<Function name="{function}"><StorageInfo><Start>{start:02X}h</Start>
                <Size>{len:02X}h</Size><Mask>{mask:02X}h, h</Mask></StorageInfo></Function>"#
            );
            if !resource.is_empty() {
                let _ = write!(
                    resources,
                    r#"<Function name="{function}"><Address>{resource}</Address></Function>"#
                );
            }
        }
        coding.push_str("</Datagroup>");
        resources.push_str("</Datagroup>");
    }
    coding.push_str("</Data></CAF>");
    resources.push_str("</MapCToP></MAPF>");
    Info {
        firmware: SUPPORTED_FIRMWARE.to_owned(),
        coding_table: coding,
        resource_table: resources,
    }
}

pub fn layout() -> Layout {
    Layout::new(&info()).unwrap()
}

/// The coding of a Peugeot with the web portal but without the browser.
pub fn zones() -> Zones {
    let mut zones: Zones = zones::ALL.iter().map(|zone| (zone.id, vec![0; zone.len])).collect();
    zones.insert(0x2114, vec![0x10, 0]);
    zones
}

/// What the flash has under each key.
pub type Keys = BTreeMap<u16, Vec<u8>>;

/// The keys of a unit that was coded with `zones`: the zones and all their settings.
pub fn keys(zones: &Zones) -> Keys {
    let mut keys: Keys = zones
        .iter()
        .map(|(zone, bytes)| (stored::zone_key(*zone).unwrap(), bytes.clone()))
        .collect();
    for setting in &layout().settings {
        let known = setting.names.iter().filter_map(|name| name.info);
        keys.extend(known.map(|info| (info.id, setting.field.get(zones))));
    }
    keys
}

/// The image of a flash that has `keys`.
pub fn flash(keys: &Keys) -> Vec<u8> {
    let mut image = vec![0xFF; FLASH_LEN as usize];
    write_coding(&mut image, keys, 16, 1);
    image
}

/// Writes `keys` into the flash's eraseblock `peb`, as the `update`th copy.
pub fn write_coding(image: &mut [u8], keys: &Keys, peb: u32, update: u32) {
    let coding = keys.iter().fold(Secured::new(), |coding, (key, value)| coding.with(*key, value));
    let coding = coding.image(Writes::FIRST);
    let (leb, _) = nba::place(ImageId::SECURED).unwrap();
    let header = BlockHeader { peb, leb, sequence: update, state_page: HEADER_PAGES, update };
    let layout = nba::Layout::UNIT;
    let start = layout.first_page(peb) as usize * layout.page;
    let data = start + HEADER_PAGES as usize * layout.page;
    image[start..][..nba::HEADER_SIZE].copy_from_slice(&header.encode());
    image[data..][..coding.len()].copy_from_slice(&coding);
}

/// The unit. Its fields can be changed to make it fail.
pub struct FakeUnit {
    pub info: Info,
    pub zones: Zones,
    /// What its flash has.
    pub keys: Keys,
    pub flash_len: u64,
    /// Refuses to write this zone, after those before it.
    pub refuses: Option<u16>,
    /// Loses the connection after a change, before it answers.
    pub loses_connection: bool,
    /// Makes the logs in the backups of this folder unusable during a change.
    pub breaks_logs_in: Option<PathBuf>,
    /// The zones that were written, in this order.
    pub written: Vec<u16>,
    /// How often it was asked to write.
    pub write_requests: usize,
    /// How often the flash was read.
    pub flash_reads: usize,
    /// How often the coding was read.
    pub zone_reads: usize,
}

impl Default for FakeUnit {
    fn default() -> Self {
        Self {
            info: info(),
            zones: zones(),
            keys: keys(&zones()),
            flash_len: FLASH_LEN,
            refuses: None,
            loses_connection: false,
            breaks_logs_in: None,
            written: Vec::new(),
            write_requests: 0,
            flash_reads: 0,
            zone_reads: 0,
        }
    }
}

impl Unit for FakeUnit {
    fn info(&mut self) -> Result<Info, Error> {
        Ok(self.info.clone())
    }

    fn read_zones(&mut self) -> Result<Zones, Error> {
        self.zone_reads += 1;
        Ok(self.zones.clone())
    }

    fn write_zones(&mut self, changes: &[ZoneChange]) -> Result<(), Error> {
        self.write_requests += 1;
        for change in changes {
            assert_eq!(self.zones[&change.zone], change.old);
        }
        for change in changes {
            if self.refuses == Some(change.zone) {
                let problem = format!("the coding service refused zone {:04X}", change.zone);
                return Err(Error::Refused(problem));
            }
            self.zones.insert(change.zone, change.new.clone());
            self.keys.extend(keys(&self.zones));
            self.written.push(change.zone);
        }
        for backup in self.breaks_logs_in.iter().flat_map(|path| std::fs::read_dir(path).unwrap()) {
            let log = backup.unwrap().path().join("changes.log");
            std::fs::remove_file(&log).unwrap();
            std::fs::create_dir(&log).unwrap();
        }
        if self.loses_connection {
            return Err(Error::Connection(io::ErrorKind::UnexpectedEof.into()));
        }
        Ok(())
    }

    fn read_flash(&mut self, output: &mut dyn FnMut(&[u8]) -> io::Result<()>) -> Result<(), Error> {
        self.flash_reads += 1;
        let flash = &flash(&self.keys)[..self.flash_len as usize];
        flash.chunks(64 << 10).try_for_each(output).map_err(Error::Output)
    }
}

/// So that a test can look at the unit after it was used.
impl Unit for &mut FakeUnit {
    fn info(&mut self) -> Result<Info, Error> {
        (**self).info()
    }

    fn read_zones(&mut self) -> Result<Zones, Error> {
        (**self).read_zones()
    }

    fn write_zones(&mut self, changes: &[ZoneChange]) -> Result<(), Error> {
        (**self).write_zones(changes)
    }

    fn read_flash(&mut self, output: &mut dyn FnMut(&[u8]) -> io::Result<()>) -> Result<(), Error> {
        (**self).read_flash(output)
    }
}

/// A folder of its own for a test, deleted at its end.
pub struct TestFolder(PathBuf);

impl TestFolder {
    pub fn new() -> Self {
        static COUNT: AtomicU32 = AtomicU32::new(0);
        let count = COUNT.fetch_add(1, Ordering::Relaxed);
        let path = std::env::temp_dir().join(format!("nac-coding-{}-{count}", std::process::id()));
        std::fs::create_dir_all(&path).unwrap();
        Self(path)
    }

    pub fn path(&self) -> &Path {
        &self.0
    }

    /// The backups in the folder.
    pub fn entries(&self) -> Vec<PathBuf> {
        std::fs::read_dir(&self.0).unwrap().map(|entry| entry.unwrap().path()).collect()
    }
}

impl Drop for TestFolder {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}
