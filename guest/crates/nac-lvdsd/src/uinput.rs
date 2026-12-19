//! The thin unsafe layer: input devices created with uinput.
//!
//! The structures are Linux's `uinput.h` and `input.h` for the guest kernel's native ABI: an
//! event's timestamp is two `__kernel_ulong_t` words (filled in by the kernel; zero here).

use std::ffi::c_ulong;
use std::fs::{File, OpenOptions};
use std::io::{self, Write};
use std::os::fd::AsRawFd;

use nac_lvds::input::{Capabilities, Event};

const UINPUT: &str = "/dev/uinput";
const NAME_SIZE: usize = 80;

#[repr(C)]
struct InputId {
    bustype: u16,
    vendor: u16,
    product: u16,
    version: u16,
}

#[repr(C)]
struct UinputSetup {
    id: InputId,
    name: [u8; NAME_SIZE],
    ff_effects_max: u32,
}

#[repr(C)]
struct AbsInfo {
    value: i32,
    minimum: i32,
    maximum: i32,
    fuzz: i32,
    flat: i32,
    resolution: i32,
}

#[repr(C)]
struct UinputAbsSetup {
    code: u16,
    absinfo: AbsInfo,
}

/// Matches Linux's `struct input_event` (`include/uapi/linux/input.h`), whose timestamp fields are
/// `__kernel_ulong_t` (`c_ulong`: 32 bits on ARM32 even under musl's 64-bit `time_t`, 64 bits on
/// x86-64 and arm64). `nac-lvdsd` runs natively on the guest kernel, so `/dev/uinput` expects the
/// kernel's native width (16 bytes on 32-bit, 24 bytes on 64-bit).
#[repr(C)]
struct InputEvent {
    seconds: c_ulong,
    microseconds: c_ulong,
    kind: u16,
    code: u16,
    value: i32,
}

const _: () = {
    const W: usize = size_of::<c_ulong>();
    assert!(W == 4 || W == 8);
    assert!(size_of::<UinputSetup>() == 92);
    assert!(size_of::<UinputAbsSetup>() == 28);
    assert!(size_of::<InputEvent>() == 2 * W + 8);
    assert!(std::mem::offset_of!(InputEvent, seconds) == 0);
    assert!(std::mem::offset_of!(InputEvent, microseconds) == W);
    assert!(std::mem::offset_of!(InputEvent, kind) == 2 * W);
    assert!(std::mem::offset_of!(InputEvent, code) == 2 * W + 2);
    assert!(std::mem::offset_of!(InputEvent, value) == 2 * W + 4);
};

/// `_IO('U', nr)` and `_IOW('U', nr, size)`.
const fn io(nr: u32) -> c_ulong {
    (0x55 << 8 | nr) as c_ulong
}
const fn iow(nr: u32, size: usize) -> c_ulong {
    (1 << 30 | (size as u32) << 16 | 0x55 << 8 | nr) as c_ulong
}
const UI_DEV_CREATE: c_ulong = io(1);
const UI_DEV_SETUP: c_ulong = iow(3, size_of::<UinputSetup>());
const UI_ABS_SETUP: c_ulong = iow(4, size_of::<UinputAbsSetup>());
const UI_SET_EVBIT: c_ulong = iow(100, size_of::<libc::c_int>());
const UI_SET_KEYBIT: c_ulong = iow(101, size_of::<libc::c_int>());
const UI_SET_ABSBIT: c_ulong = iow(103, size_of::<libc::c_int>());
const UI_SET_PROPBIT: c_ulong = iow(110, size_of::<libc::c_int>());

/// An input device; closing it removes it.
pub struct UinputDevice {
    file: File,
}

impl UinputDevice {
    /// Creates the device `name` with `capabilities`, an all-zero id and no `phys`.
    pub fn create(name: &str, capabilities: &Capabilities) -> io::Result<Self> {
        let file = OpenOptions::new().write(true).open(UINPUT)?;
        let device = Self { file };
        for &event in capabilities.events {
            device.ioctl_value(UI_SET_EVBIT, event)?;
        }
        for &key in capabilities.keys {
            device.ioctl_value(UI_SET_KEYBIT, key)?;
        }
        for axis in capabilities.axes {
            device.ioctl_value(UI_SET_ABSBIT, axis.code)?;
            let setup = UinputAbsSetup {
                code: axis.code,
                absinfo: AbsInfo {
                    value: 0,
                    minimum: axis.min,
                    maximum: axis.max,
                    fuzz: 0,
                    flat: 0,
                    resolution: 0,
                },
            };
            device.ioctl_struct(UI_ABS_SETUP, &setup)?;
        }
        for &property in capabilities.properties {
            device.ioctl_value(UI_SET_PROPBIT, property)?;
        }
        let mut setup = UinputSetup {
            id: InputId { bustype: 0, vendor: 0, product: 0, version: 0 },
            name: [0; NAME_SIZE],
            ff_effects_max: 0,
        };
        let bytes = name.as_bytes();
        if bytes.len() >= NAME_SIZE {
            return Err(io::Error::new(io::ErrorKind::InvalidInput, "name too long"));
        }
        setup.name[..bytes.len()].copy_from_slice(bytes);
        device.ioctl_struct(UI_DEV_SETUP, &setup)?;
        // SAFETY: UI_DEV_CREATE takes no argument.
        device.check(unsafe { libc::ioctl(device.file.as_raw_fd(), UI_DEV_CREATE as _) })?;
        Ok(device)
    }

    /// Sends events, as the device's driver would report them.
    pub fn send(&self, events: &[Event]) -> io::Result<()> {
        let raw: Vec<InputEvent> = events
            .iter()
            .map(|event| InputEvent {
                seconds: 0,
                microseconds: 0,
                kind: event.kind,
                code: event.code,
                value: event.value,
            })
            .collect();
        // SAFETY: `raw` is a live, initialized slice of plain `repr(C)` values; viewing its
        // memory as bytes for the duration of the write is sound.
        let bytes = unsafe {
            std::slice::from_raw_parts(raw.as_ptr().cast::<u8>(), size_of_val(raw.as_slice()))
        };
        (&self.file).write_all(bytes)
    }

    fn ioctl_value(&self, request: c_ulong, value: u16) -> io::Result<()> {
        // SAFETY: the UI_SET_*BIT requests take an integer argument by value.
        self.check(unsafe {
            libc::ioctl(self.file.as_raw_fd(), request as _, libc::c_int::from(value))
        })
    }

    fn ioctl_struct<T>(&self, request: c_ulong, value: &T) -> io::Result<()> {
        // SAFETY: `request` reads a `T` (its size is encoded in the request) from the pointer,
        // which is valid for the call.
        self.check(unsafe {
            libc::ioctl(self.file.as_raw_fd(), request as _, std::ptr::from_ref(value))
        })
    }

    fn check(&self, result: libc::c_int) -> io::Result<()> {
        if result < 0 { Err(io::Error::last_os_error()) } else { Ok(()) }
    }
}
