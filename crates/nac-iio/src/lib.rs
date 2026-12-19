//! The NAC head unit's image I/O service ("ImageIO"), in its formats.
//!
//! The firmware keeps small, separately updatable data on raw flash as *images*: the hardware
//! info the factory writes, the persistence's early, secured and emergency containers, the
//! kernels, the audio DSP's data. Each has a 16-bit id, often a pair of ids (a standard and an
//! alternative copy), and a 64-byte header. The bootloader reads some of them before the kernel
//! starts and leaves them in RAM for user space: the *exchange data*.
//!
//! - [`crc16`]: the checksum of image data and container entries.
//! - [`fcb`]: the i.MX6 NAND boot control blocks (FCB and DBBT) on the raw partition.
//! - [`image`]: the image header, and FLI images.
//! - [`hwinfo`]: the hardware info's key container.
//! - [`secured`]: the persistence's secured key container.
//! - [`exchange`]: the bootloader's exchange data and the images it carries on a Wave 2 unit.
//! - [`nba`]: NBA's on-flash format on the NAND's raw partition, where the images are.
//!
//! See docs/imageio.md. Everything is little-endian, as on the unit.

#![no_std]

extern crate alloc;

pub mod crc16;
pub mod exchange;
pub mod fcb;
pub mod hwinfo;
pub mod image;
pub mod nba;
pub mod secured;

pub use image::ImageId;
