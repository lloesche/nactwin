//! Reads the Continental NAC's update packages and decrypts their payloads.
//!
//! An update package is a tar archive of the USB-stick media (`UpdateInfo.xml` and
//! `SWL/<media ID>/…`); `docs/firmware-update.md` describes the format. This crate works on the
//! archive in place — it indexes the members once and then reads them by offset, so the
//! multi-gigabyte packages are never unpacked as a whole.
//!
//! - [`package`]: opening a package, its identity and members, the media metadata.
//! - [`media`]: the metadata files `MediaVersion.ini` and `HashList.ini`.
//! - [`smime`]: the S/MIME containers — signed metadata and encrypted payloads.
//! - [`key`]: the per-version RSA decryption keys and where to get them.
//! - [`extract`]: decrypting, re-joining and verifying payloads.
//! - [`datastore`]: the payloads installed onto the eMMC, as one seed archive for the emulator.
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

mod atomic;
pub mod datastore;
pub mod error;
pub mod extract;
mod ini;
pub mod key;
pub mod media;
pub mod package;
pub mod smime;

pub use datastore::extract_datastore;
pub use error::{Error, Result};
pub use extract::{Payload, Progress, extract_rootfs};
pub use key::{DecryptionKey, KeySource, UpstreamKey};
pub use media::{HashList, MediaVersion, Sha256Digest};
pub use package::{Member, PackageKind, UpdateInfo, UpdatePackage};

#[cfg(test)]
mod testutil;
