//! The emulator's stand-in for two things outside the unit's running firmware that put images of
//! the image I/O service in place, both through the firmware's own library:
//!
//! - `nac-imageio factory <image>...`: the factory, which writes the unit's hardware info
//!   (`ssw-imageio-update -o write`, a test tool the root filesystem doesn't carry): writes each
//!   image whose id has no copy on flash yet. An image already there stays as it is.
//! - `nac-imageio preload <file>`: the bootloader, which reads the images of its cache table
//!   before it starts the kernel and leaves them in RAM: reads the newer copy of each pair there
//!   is, writes the exchange data to `<file>` and hands it to the kernel's `nac-shm-access`,
//!   which presents the images in `/proc/oip/ssw/shm_access`.
//!
//! Both run once the image I/O service can reach the flash (after `iio-starter.service`) and
//! before the persistence's services, the images' first readers. See docs/imageio.md.

#![no_std]
#![no_main]

extern crate alloc;

use alloc::vec::Vec;
use core::ffi::{CStr, c_char, c_int};

use guest_runtime as _;
use nac_iio::exchange;
use nac_iio::image::Header;

mod sys;

use sys::{Args, IioError, Policy};

/// A line for the journal (standard error).
macro_rules! log {
    ($($arg:tt)*) => { sys::log(&alloc::format!("nac-imageio: {}", format_args!($($arg)*))) };
}

/// Where the kernel's driver takes the exchange data from.
const EXCHANGE_PARAMETER: &CStr = c"/sys/module/nac_shm_access/parameters/exchange";

/// The largest image the bootloader reads: the audio data's four logical eraseblocks of NBA.
const IMAGE_LIMIT: usize = 4 * 0x3e000;

/// A command failed; what went wrong is in the journal.
struct Failure;

#[unsafe(no_mangle)]
extern "C" fn main(argc: c_int, argv: *const *const c_char) -> c_int {
    // SAFETY: the C library passes main its arguments.
    let args = unsafe { Args::new(argc, argv) };
    let result = match args.get(1).map(CStr::to_bytes) {
        Some(b"factory") => factory(&args),
        Some(b"preload") => match args.get(2) {
            Some(file) if args.get(3).is_none() => preload(file),
            _ => usage(),
        },
        _ => usage(),
    };
    if result.is_ok() { 0 } else { 1 }
}

fn usage() -> Result<(), Failure> {
    log!("usage: nac-imageio factory <image>... | nac-imageio preload <file>");
    Err(Failure)
}

/// Writes every image, also after one failed; fails if any did.
fn factory(args: &Args) -> Result<(), Failure> {
    let failed = (2..).map_while(|i| args.get(i)).filter(|path| write_if_missing(path).is_err());
    if failed.count() == 0 { Ok(()) } else { Err(Failure) }
}

fn write_if_missing(path: &CStr) -> Result<(), Failure> {
    let name = path.to_string_lossy();
    let image = sys::read_file(path).map_err(|errno| {
        log!("reading {name}: errno {errno}");
        Failure
    })?;
    let Some(header) = Header::of(&image) else {
        log!("{name} is no image");
        return Err(Failure);
    };
    let id = header.id.0;
    let Some(alt) = header.id.pair() else {
        log!("{name}: image {id:#06x} is no image the factory writes");
        return Err(Failure);
    };
    // The factory writes the standard copy; either copy on flash is the unit's. Only an image
    // the library reports missing is written: a read that fails otherwise may hide one.
    match sys::read_image(header.id, alt, Policy::NewestHeader, 64) {
        Ok(_) => {
            log!("image {id:#06x} is on flash");
            return Ok(());
        }
        Err(IioError::NOT_FOUND) => {}
        Err(IioError(err)) => {
            log!("looking for image {id:#06x} failed: {err:#x}");
            return Err(Failure);
        }
    }
    sys::write_image(&image).map_err(|IioError(err)| {
        log!("writing image {id:#06x} failed: {err:#x}");
        Failure
    })?;
    log!("wrote image {id:#06x} from {name}");
    Ok(())
}

fn preload(file: &CStr) -> Result<(), Failure> {
    let mut images = Vec::new();
    for cached in exchange::WAVE2 {
        let id = cached.id.0;
        match sys::read_image(cached.id, cached.alt, Policy::Newest, IMAGE_LIMIT) {
            Ok(image) => {
                log!("preloaded image {id:#06x}");
                images.push((cached, image));
            }
            Err(IioError::NOT_FOUND) => log!("no image {id:#06x}"),
            Err(IioError(err)) => log!("reading image {id:#06x} failed: {err:#x}"),
        }
    }
    if images.is_empty() {
        log!("no image to preload");
        return Ok(());
    }
    let handed = sys::write_file(file, &exchange::build(&images))
        .and_then(|()| sys::write_file(EXCHANGE_PARAMETER, file.to_bytes()));
    sys::remove_file(file);
    handed.map_err(|errno| {
        log!("handing over the exchange data: errno {errno}");
        Failure
    })
}
