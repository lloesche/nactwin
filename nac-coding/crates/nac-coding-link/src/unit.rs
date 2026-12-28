use std::collections::BTreeMap;
use std::{fmt, io};

/// The coding: the bytes of each zone, by the zone's number.
pub type Zones = BTreeMap<u16, Vec<u8>>;

/// What a unit says about itself.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Info {
    /// Its firmware's version, e.g. `21.08.90.52`.
    pub firmware: String,
    /// The table of the coding's zones and the bits in them (XML).
    pub coding_table: String,
    /// The table that gives those bits the names of the unit's resources (XML).
    pub resource_table: String,
}

/// A new content for one zone.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ZoneChange {
    pub zone: u16,
    /// What the zone must have for the change to be made.
    pub old: Vec<u8>,
    pub new: Vec<u8>,
}

#[derive(Debug)]
pub enum Error {
    /// The unit can't or won't, and why.
    Refused(String),
    /// The connection to the unit doesn't work, or not any more.
    Connection(io::Error),
    /// The flash's content couldn't be passed on.
    Output(io::Error),
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Refused(reason) => f.write_str(reason),
            Self::Connection(err) => write!(f, "no connection to the unit: {err}"),
            Self::Output(err) => write!(f, "couldn't store the flash's content: {err}"),
        }
    }
}

impl std::error::Error for Error {}

/// What can be asked of a unit.
pub trait Unit {
    fn info(&mut self) -> Result<Info, Error>;

    /// Reads all of the coding.
    fn read_zones(&mut self) -> Result<Zones, Error>;

    /// Makes all changes if every zone still has its old content, else none, and makes sure the
    /// unit reports the new contents afterwards. An error says which zones have which content if
    /// some may have been written.
    fn write_zones(&mut self, changes: &[ZoneChange]) -> Result<(), Error>;

    /// Reads the flash partition with the unit's persistent state, without its out-of-band bytes,
    /// passing it on piece by piece.
    fn read_flash(&mut self, output: &mut dyn FnMut(&[u8]) -> io::Result<()>) -> Result<(), Error>;
}
