//! An interface of a device that has Windows' WinUSB driver: a thin layer over `winusb.dll`. Any
//! user can open one.

use std::fs::{File, OpenOptions};
use std::io;
use std::os::windows::fs::OpenOptionsExt;
use std::os::windows::io::AsRawHandle;
use std::ptr::null_mut;
use std::time::Duration;

use nac_link::usbredir::Setup;
use nac_link::{Deadline, Stop};
use windows_sys::Win32::Devices::Usb::{
    WINUSB_INTERFACE_HANDLE, WINUSB_SETUP_PACKET, WinUsb_ControlTransfer, WinUsb_Free,
    WinUsb_Initialize, WinUsb_ReadPipe, WinUsb_SetCurrentAlternateSetting, WinUsb_WritePipe,
};
use windows_sys::Win32::Storage::FileSystem::{
    FILE_FLAG_OVERLAPPED, FILE_SHARE_READ, FILE_SHARE_WRITE,
};
use windows_sys::Win32::System::IO::OVERLAPPED;

use super::super::overlapped;

/// For transfers that end when they are stopped.
const FOREVER: Duration = Duration::from_secs(100 * 365 * 24 * 60 * 60);

/// An open interface.
pub(super) struct Interface {
    handle: WINUSB_INTERFACE_HANDLE,
    /// Closed after `handle`.
    file: File,
}

// SAFETY: WinUSB's handles may be used by any thread, and by several at once.
unsafe impl Send for Interface {}
// SAFETY: as above.
unsafe impl Sync for Interface {}

impl Drop for Interface {
    fn drop(&mut self) {
        // SAFETY: the handle is ours and freed only here, and no call uses it any more, as each
        // borrows the interface. A request the driver hasn't given back has memory of its own that
        // is never freed.
        unsafe { WinUsb_Free(self.handle) };
    }
}

fn check(result: i32) -> io::Result<()> {
    if result == 0 { Err(io::Error::last_os_error()) } else { Ok(()) }
}

impl Interface {
    /// Opens the interface at the path Windows has for it.
    pub fn open(path: &str) -> io::Result<Self> {
        let file = OpenOptions::new()
            .read(true)
            .write(true)
            .share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE)
            .custom_flags(FILE_FLAG_OVERLAPPED)
            .open(path)?;
        let mut handle = null_mut();
        // SAFETY: the file is open, for overlapped use as WinUSB wants it, and `handle` valid for
        // the write.
        check(unsafe { WinUsb_Initialize(file.as_raw_handle(), &mut handle) })?;
        Ok(Self { handle, file })
    }

    /// A control request: `data` is what it sends. Returns what comes back. A device that doesn't
    /// answer by `deadline` is an error of kind `TimedOut`.
    pub fn control(
        &self,
        setup: Setup,
        data: &[u8],
        deadline: Deadline<'_>,
    ) -> io::Result<Vec<u8>> {
        let mut buffer = data.to_vec();
        buffer.resize(setup.length.into(), 0);
        let packet = WINUSB_SETUP_PACKET {
            RequestType: setup.request_type,
            Request: setup.request,
            Value: setup.value,
            Index: setup.index,
            Length: setup.length,
        };
        let (handle, length) = (self.handle, setup.length.into());
        let answer = self.request(buffer, deadline, |data, overlapped| {
            // SAFETY: the handle is valid, and `data` valid for reads and writes of the length given.
            unsafe { WinUsb_ControlTransfer(handle, packet, data, length, null_mut(), overlapped) }
        })?;
        Ok(if setup.is_in() { answer } else { Vec::new() })
    }

    /// Selects an alternate setting. The call waits for the device, and Windows documents no limit
    /// for that and has no way to cancel it.
    pub fn set_alternate(&self, alternate: u8) -> io::Result<()> {
        // SAFETY: the handle is valid.
        check(unsafe { WinUsb_SetCurrentAlternateSetting(self.handle, alternate) })
    }

    /// One transfer of at most `length` bytes from an IN endpoint, whenever it comes, unless `stop`
    /// is set first.
    pub fn read(&self, endpoint: u8, length: usize, stop: &Stop) -> io::Result<Vec<u8>> {
        let (handle, size) = (self.handle, length as u32);
        let deadline = Deadline::after(FOREVER).with_stop(stop);
        self.request(vec![0; length], deadline, |data, overlapped| {
            // SAFETY: the handle is valid, and `data` valid for writes of `size` bytes.
            unsafe { WinUsb_ReadPipe(handle, endpoint, data, size, null_mut(), overlapped) }
        })
    }

    /// Sends `data` to an OUT endpoint as one transfer, unless `stop` is set before it is through.
    pub fn write(&self, endpoint: u8, data: &[u8], stop: &Stop) -> io::Result<()> {
        let (handle, size) = (self.handle, data.len() as u32);
        let deadline = Deadline::after(FOREVER).with_stop(stop);
        let sent = self.request(data.to_vec(), deadline, |data, overlapped| {
            // SAFETY: the handle is valid, and `data` valid for reads of `size` bytes.
            unsafe { WinUsb_WritePipe(handle, endpoint, data, size, null_mut(), overlapped) }
        });
        sent.map(drop)
    }

    /// Makes the request `start` starts, which uses only what it is given.
    fn request(
        &self,
        buffer: Vec<u8>,
        deadline: Deadline<'_>,
        start: impl FnOnce(*mut u8, *mut OVERLAPPED) -> i32,
    ) -> io::Result<Vec<u8>> {
        // SAFETY: the file is open for overlapped use, WinUSB's requests are the file's, and `start`
        // is one of the three above.
        unsafe { overlapped::request(&self.file, buffer, deadline, start) }
    }
}
