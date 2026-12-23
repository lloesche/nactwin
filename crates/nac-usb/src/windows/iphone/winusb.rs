//! An interface of a device that has Windows' WinUSB driver: a thin layer over `winusb.dll`. Any
//! user can open one.

use std::fs::{File, OpenOptions};
use std::io;
use std::os::windows::fs::OpenOptionsExt;
use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
use std::ptr::{null, null_mut};

use nac_link::Stop;
use nac_link::usbredir::Setup;
use windows_sys::Win32::Devices::Usb::{
    WINUSB_INTERFACE_HANDLE, WINUSB_SETUP_PACKET, WinUsb_AbortPipe, WinUsb_ControlTransfer,
    WinUsb_Free, WinUsb_GetOverlappedResult, WinUsb_Initialize, WinUsb_ReadPipe,
    WinUsb_SetCurrentAlternateSetting, WinUsb_WritePipe,
};
use windows_sys::Win32::Foundation::{ERROR_IO_PENDING, WAIT_OBJECT_0};
use windows_sys::Win32::Storage::FileSystem::{
    FILE_FLAG_OVERLAPPED, FILE_SHARE_READ, FILE_SHARE_WRITE,
};
use windows_sys::Win32::System::IO::OVERLAPPED;
use windows_sys::Win32::System::Threading::{CreateEventW, WaitForSingleObject};

/// How often a transfer under way looks whether it is still wanted.
const WAIT_SLICE_MS: u32 = 100;

/// An open interface.
pub(super) struct Interface {
    handle: WINUSB_INTERFACE_HANDLE,
    /// Closed after `handle`.
    _file: File,
}

// SAFETY: WinUSB's handles may be used by any thread, and by several at once.
unsafe impl Send for Interface {}
// SAFETY: as above.
unsafe impl Sync for Interface {}

impl Drop for Interface {
    fn drop(&mut self) {
        // SAFETY: the handle is ours and freed only here; no transfer is under way, as each borrows
        // the interface until it is over.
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
        Ok(Self { handle, _file: file })
    }

    /// A control request: `data` is what it sends. Returns what comes back.
    pub fn control(&self, setup: Setup, data: &[u8]) -> io::Result<Vec<u8>> {
        let mut buffer = data.to_vec();
        buffer.resize(setup.length.into(), 0);
        let packet = WINUSB_SETUP_PACKET {
            RequestType: setup.request_type,
            Request: setup.request,
            Value: setup.value,
            Index: setup.index,
            Length: setup.length,
        };
        let mut length = 0;
        // SAFETY: the handle is valid, `buffer` valid for reads and writes of the length given, and
        // `length` for the write; without an overlapped structure the call waits for the end.
        check(unsafe {
            WinUsb_ControlTransfer(
                self.handle,
                packet,
                buffer.as_mut_ptr(),
                setup.length.into(),
                &mut length,
                null(),
            )
        })?;
        buffer.truncate(if setup.is_in() { length as usize } else { 0 });
        Ok(buffer)
    }

    pub fn set_alternate(&self, alternate: u8) -> io::Result<()> {
        // SAFETY: the handle is valid.
        check(unsafe { WinUsb_SetCurrentAlternateSetting(self.handle, alternate) })
    }

    /// One transfer of at most `length` bytes from an IN endpoint, whenever it comes, unless `stop`
    /// is set first.
    pub fn read(&self, endpoint: u8, length: usize, stop: &Stop) -> io::Result<Vec<u8>> {
        let mut buffer = vec![0; length];
        let (data, size) = (buffer.as_mut_ptr(), length as u32);
        // SAFETY: the handle is valid; `buffer` is valid for writes of `size` bytes and isn't
        // touched before `transfer` returns, which is after the end of the transfer.
        let start = |overlapped: *const OVERLAPPED| unsafe {
            WinUsb_ReadPipe(self.handle, endpoint, data, size, null_mut(), overlapped)
        };
        let received = self.transfer(endpoint, stop, start)?;
        buffer.truncate(received);
        Ok(buffer)
    }

    /// Sends `data` to an OUT endpoint as one transfer, unless `stop` is set before it is through.
    pub fn write(&self, endpoint: u8, data: &[u8], stop: &Stop) -> io::Result<()> {
        // SAFETY: the handle is valid, and `data` valid for reads of its length until `transfer`
        // returns, which is after the end of the transfer.
        let start = |overlapped: *const OVERLAPPED| unsafe {
            let length = data.len() as u32;
            WinUsb_WritePipe(self.handle, endpoint, data.as_ptr(), length, null_mut(), overlapped)
        };
        self.transfer(endpoint, stop, start).map(drop)
    }

    /// Starts a transfer and waits for its end, which `stop` brings about by cancelling it. Returns
    /// the number of bytes transferred.
    fn transfer(
        &self,
        endpoint: u8,
        stop: &Stop,
        start: impl FnOnce(*const OVERLAPPED) -> i32,
    ) -> io::Result<usize> {
        // SAFETY: no name and no security attributes; an event that is reset by hand.
        let event = unsafe { CreateEventW(null(), 1, 0, null()) };
        if event.is_null() {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: the event was just created and is owned by nothing else.
        let event = unsafe { OwnedHandle::from_raw_handle(event) };
        let overlapped = OVERLAPPED { hEvent: event.as_raw_handle(), ..Default::default() };
        if let Err(err) = check(start(&overlapped))
            && err.raw_os_error() != Some(ERROR_IO_PENDING as i32)
        {
            return Err(err);
        }
        // SAFETY: the event is valid.
        while unsafe { WaitForSingleObject(event.as_raw_handle(), WAIT_SLICE_MS) } != WAIT_OBJECT_0
        {
            if stop.is_stopped() {
                // Again each time, in case it came before the transfer had reached the driver.
                // SAFETY: the handle is valid.
                unsafe { WinUsb_AbortPipe(self.handle, endpoint) };
            }
        }
        let mut length = 0;
        // SAFETY: `overlapped` is that of the transfer, which is over; `length` is valid for the
        // write.
        check(unsafe { WinUsb_GetOverlappedResult(self.handle, &overlapped, &mut length, 1) })?;
        Ok(length as usize)
    }
}
