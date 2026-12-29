//! Requests to Windows' drivers that end when they have to, whatever the device does.
//!
//! A driver passes a request on to the device, which may never answer. Some drivers have a limit of
//! their own, such as WinUSB's five seconds for a control transfer, others have none, such as
//! WinUSB's for bulk transfers. None knows of our limits and of a [`nac_link::Stop`].

use std::fs::File;
use std::io;
use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
use std::ptr::null;
use std::time::Duration;

use nac_link::Deadline;
use windows_sys::Win32::Foundation::{ERROR_IO_PENDING, WAIT_OBJECT_0};
use windows_sys::Win32::System::IO::{CancelIoEx, GetOverlappedResult, OVERLAPPED};
use windows_sys::Win32::System::Threading::{CreateEventW, WaitForSingleObject};

/// How often a request under way looks whether it is still wanted.
const SLICE: Duration = Duration::from_millis(50);
/// How long a driver may take to give back a request that was cancelled.
const CANCEL_LIMIT: Duration = Duration::from_secs(1);

/// What the driver uses until the request is over.
struct Request {
    overlapped: OVERLAPPED,
    /// Set at the end of the request.
    _event: OwnedHandle,
    buffer: Vec<u8>,
}

/// Starts a request with `start` and waits for its end until `deadline`. Returns the buffer, cut to
/// the bytes transferred. A request that isn't over by then is cancelled, and the error is the
/// deadline's.
///
/// # Safety
///
/// `file` is open for overlapped use. `start` starts one request with it that uses only the buffer
/// and the structure it is given, and returns what the call did: 0 for an error, as Windows'
/// functions do.
pub(super) unsafe fn request(
    file: &File,
    buffer: Vec<u8>,
    deadline: Deadline<'_>,
    start: impl FnOnce(*mut u8, *mut OVERLAPPED) -> i32,
) -> io::Result<Vec<u8>> {
    // SAFETY: no name and no security attributes; an event that is reset by hand.
    let event = unsafe { CreateEventW(null(), 1, 0, null()) };
    if event.is_null() {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: the event was just created and is owned by nothing else.
    let event = unsafe { OwnedHandle::from_raw_handle(event) };
    let overlapped = OVERLAPPED { hEvent: event.as_raw_handle(), ..Default::default() };
    let handle = event.as_raw_handle();
    // The driver's until the request is over, so it is only reached through this pointer.
    let request = Box::into_raw(Box::new(Request { overlapped, _event: event, buffer }));
    // SAFETY: the request was just made; nothing else uses it yet.
    let (data, overlapped) =
        unsafe { ((*request).buffer.as_mut_ptr(), &raw mut (*request).overlapped) };
    if start(data, overlapped) == 0 {
        let err = io::Error::last_os_error();
        if err.raw_os_error() != Some(ERROR_IO_PENDING as i32) {
            // SAFETY: it wasn't started, so it is ours alone again.
            drop(unsafe { Box::from_raw(request) });
            return Err(err);
        }
    }
    let is_over = |wait: Duration| {
        // SAFETY: the event lives as long as the request.
        unsafe { WaitForSingleObject(handle, wait.as_millis() as u32) == WAIT_OBJECT_0 }
    };
    let mut given_up = None;
    while !is_over(SLICE) {
        if let Err(reason) = deadline.check() {
            // SAFETY: the file is open and the request under way, or just over, which is an error.
            unsafe { CancelIoEx(file.as_raw_handle(), overlapped) };
            if !is_over(CANCEL_LIMIT) {
                log::warn!("usb: a driver doesn't give a cancelled request back");
                // Its memory stays the driver's for good.
                return Err(reason);
            }
            given_up = Some(reason);
            break;
        }
    }
    let mut length = 0;
    // SAFETY: the request is the file's and over; `length` is valid for the write.
    let is_done = unsafe { GetOverlappedResult(file.as_raw_handle(), overlapped, &mut length, 0) };
    let result = if is_done == 0 { Err(io::Error::last_os_error()) } else { Ok(length as usize) };
    // SAFETY: the request is over, so it is ours alone again.
    let mut buffer = unsafe { Box::from_raw(request) }.buffer;
    match (result, given_up) {
        (Ok(length), _) => {
            buffer.truncate(length);
            Ok(buffer)
        }
        (Err(_), Some(reason)) => Err(reason),
        (Err(err), None) => Err(err),
    }
}

#[cfg(test)]
mod tests {
    use std::fs::{self, OpenOptions};
    use std::os::windows::fs::OpenOptionsExt;
    use std::path::Path;
    use std::ptr::null_mut;
    use std::time::Instant;
    use std::{env, process, thread};

    use nac_link::{Stop, deadline};
    use windows_sys::Win32::Storage::FileSystem::{
        FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OVERLAPPED, FILE_LIST_DIRECTORY,
        FILE_NOTIFY_CHANGE_FILE_NAME, ReadDirectoryChangesW,
    };

    use super::*;

    /// A request that is over when a file comes to `folder`, which may be never.
    fn next_change(folder: &Path, deadline: Deadline<'_>) -> io::Result<Vec<u8>> {
        let file = OpenOptions::new()
            .access_mode(FILE_LIST_DIRECTORY)
            .custom_flags(FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OVERLAPPED)
            .open(folder)?;
        let handle = file.as_raw_handle();
        let start = |data: *mut u8, overlapped| {
            let what = FILE_NOTIFY_CHANGE_FILE_NAME;
            // SAFETY: the folder is open, and `data` valid for writes of 1024 bytes.
            unsafe {
                let data = data.cast();
                ReadDirectoryChangesW(handle, data, 1024, 0, what, null_mut(), overlapped, None)
            }
        };
        // SAFETY: the folder is open for overlapped use; `start` starts one request.
        unsafe { request(&file, vec![0; 1024], deadline, start) }
    }

    #[test]
    fn a_request_nobody_answers_ends_all_the_same() {
        let folder = env::temp_dir().join(format!("nac-usb-overlapped-{}", process::id()));
        fs::create_dir_all(&folder).unwrap();
        let started = Instant::now();
        let limit = Deadline::after(Duration::from_millis(200));
        let expired = next_change(&folder, limit).unwrap_err();
        assert_eq!(expired.kind(), io::ErrorKind::TimedOut);

        let (stop, limit) = (Stop::new(), Duration::from_secs(60));
        stop.stop();
        let stopped = next_change(&folder, Deadline::after(limit).with_stop(&stop)).unwrap_err();
        assert!(deadline::stopped(&stopped));
        assert!(started.elapsed() < limit / 2);

        // One that is answered.
        thread::scope(|scope| {
            let change = scope.spawn(|| next_change(&folder, Deadline::after(limit)));
            for number in 0.. {
                if change.is_finished() {
                    break;
                }
                fs::write(folder.join(number.to_string()), "").unwrap();
                thread::sleep(Duration::from_millis(20));
            }
            assert!(!change.join().unwrap().unwrap().is_empty());
        });
        fs::remove_dir_all(folder).unwrap();
    }
}
