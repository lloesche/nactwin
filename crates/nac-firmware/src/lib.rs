//! Reads the Continental NAC's update packages and decrypts their payloads.
//!
//! An update package is a tar archive of the USB-stick media (`UpdateInfo.xml` and
//! `SWL/<media ID>/…`); `docs/firmware-update.md` describes the format. This crate works on the
//! archive in place — it indexes the members once and then reads them by offset, so the
//! multi-gigabyte packages are never unpacked as a whole.
//!
//! - [`artifact`]: what the emulator takes from a firmware update, and how each is extracted.
//! - [`package`]: opening a package, its identity and members, the media metadata.
//! - [`media`]: the metadata files `MediaVersion.ini` and `HashList.ini`.
//! - [`smime`]: the S/MIME containers — signed metadata and encrypted payloads.
//! - [`key`]: the per-version RSA decryption keys and where to get them.
//! - [`extract`]: decrypting, re-joining and verifying payloads.
//! - [`script`]: the update's install script, `FirmwareList.ini`, and the package files it names.
//! - [`medium`]: the update's steps for the update system (the datastore, the package stage)
//!   with their files, as the emulator's update medium.
//! - [`update_system`]: the update system (the update kernel's initramfs), as one seed archive
//!   for the emulator.
//! - [`resources`]: the persistence's resource package, which the factory installs on a new
//!   unit.
//! - [`nbx`]: the images the update installs through the unit's raw NAND, the kernels among them.
//! - [`maps`]: a map update installed into the navigation folder, as an image for the emulator.
//! - [`ttpkg`], [`ipk`]: the map update's packages, and the firmware update's.
//!
//! ```no_run
//! use std::ops::ControlFlow;
//!
//! use nac_firmware::{KeySource, UpdatePackage, extract_rootfs};
//!
//! let package = UpdatePackage::open("update.tar")?;
//! let key = KeySource::Upstream { cache_dir: "keys".into() }.load(package.info())?;
//! extract_rootfs(&package, &key, "rootfs.ubifs".as_ref(), |p| {
//!     eprint!("\r{}%", p.done * 100 / p.total);
//!     ControlFlow::Continue(()) // or Break(()) to cancel
//! })?;
//! # Ok::<(), nac_firmware::Error>(())
//! ```

pub mod artifact;
mod atomic;
pub mod error;
pub mod extract;
mod image;
mod ini;
pub mod ipk;
pub mod key;
pub mod maps;
pub mod media;
pub mod medium;
pub mod nbx;
pub mod package;
pub mod resources;
pub mod script;
pub mod smime;
pub mod ttpkg;
pub mod update_system;

pub use artifact::Artifact;
pub use error::{Error, Result};
pub use extract::{Payload, Progress, extract_rootfs, extract_test_software};
pub use key::{DecryptionKey, KeySource, UpstreamKey};
pub use maps::{MapImage, extract_maps};
pub use media::{HashList, MediaVersion, Sha256Digest};
pub use medium::extract_medium;
pub use package::{Member, PackageKind, UpdateInfo, UpdatePackage};
pub use resources::extract_resources;
pub use update_system::extract_update_system;

#[cfg(feature = "testing")]
pub mod testutil;
#[cfg(all(test, not(feature = "testing")))]
mod testutil;
