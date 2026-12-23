//! What Windows' configuration manager knows of devices: a thin layer over `cfgmgr32`.
//!
//! A device's instance id may contain its serial number, so ids and the paths made of them belong
//! in no log or message.

use std::io;
use std::ptr;

use windows_sys::Win32::Devices::DeviceAndDriverInstallation::{
    CM_DRP_ADDRESS, CM_DRP_COMPATIBLEIDS, CM_DRP_LOCATION_INFORMATION, CM_DRP_LOWERFILTERS,
    CM_GET_DEVICE_INTERFACE_LIST_PRESENT, CM_GETIDLIST_FILTER_ENUMERATOR,
    CM_GETIDLIST_FILTER_PRESENT, CM_Get_DevNode_Registry_PropertyW, CM_Get_DevNode_Status,
    CM_Get_Device_ID_List_SizeW, CM_Get_Device_ID_ListW, CM_Get_Device_IDW,
    CM_Get_Device_Interface_List_SizeW, CM_Get_Device_Interface_ListW, CM_Get_Parent,
    CM_LOCATE_DEVNODE_NORMAL, CM_LOCATE_DEVNODE_PHANTOM, CM_Locate_DevNodeW,
    CM_PROB_NEED_CLASS_CONFIG, CM_PROB_NOT_CONFIGURED, CM_Set_DevNode_Registry_PropertyW,
    CR_BUFFER_SMALL, CR_NO_SUCH_DEVNODE, CR_NO_SUCH_VALUE, CR_SUCCESS, DN_STARTED,
    MAX_DEVICE_ID_LEN,
};
use windows_sys::core::GUID;

/// Longer than any property read here.
const MAX_PROPERTY: usize = 8 * 1024;

/// A property of a device as the registry has it.
#[derive(Clone, Copy)]
#[repr(u32)]
pub(super) enum Property {
    /// The ids by which Windows finds a driver for a device's kind.
    CompatibleIds = CM_DRP_COMPATIBLEIDS,
    /// Where a USB device is: `Port_#0003.Hub_#0006`.
    Location = CM_DRP_LOCATION_INFORMATION,
    /// The drivers between the device and its bus.
    LowerFilters = CM_DRP_LOWERFILTERS,
}

/// A device known to Windows.
#[derive(Clone, Copy)]
pub(super) struct DevNode(u32);

impl DevNode {
    /// The device with this instance id, if it is plugged in.
    pub fn present(instance_id: &str) -> io::Result<Self> {
        Self::locate(instance_id, CM_LOCATE_DEVNODE_NORMAL)
    }

    /// The device with this instance id, plugged in or not. An error of kind `NotFound` says that
    /// Windows doesn't know it.
    pub fn known(instance_id: &str) -> io::Result<Self> {
        Self::locate(instance_id, CM_LOCATE_DEVNODE_PHANTOM)
    }

    fn locate(instance_id: &str, flags: u32) -> io::Result<Self> {
        let id = wide(instance_id);
        let mut device = 0;
        // SAFETY: `id` is a NUL-terminated string and `device` valid for the write, both for the
        // call.
        check(unsafe { CM_Locate_DevNodeW(&mut device, id.as_ptr(), flags) })?;
        Ok(Self(device))
    }

    pub fn parent(self) -> io::Result<Self> {
        let mut parent = 0;
        // SAFETY: `parent` is valid for the write; a stale device instance is an error.
        check(unsafe { CM_Get_Parent(&mut parent, self.0, 0) })?;
        Ok(Self(parent))
    }

    /// Whether its driver runs.
    pub fn is_started(self) -> bool {
        self.status().is_some_and(|(status, _)| status & DN_STARTED != 0)
    }

    /// Whether Windows is still about to choose or start its driver.
    pub fn is_being_set_up(self) -> bool {
        const NO_PROBLEM: u32 = 0;
        self.status().is_none_or(|(status, problem)| {
            let for_now = [NO_PROBLEM, CM_PROB_NOT_CONFIGURED, CM_PROB_NEED_CLASS_CONFIG];
            status & DN_STARTED == 0 && for_now.contains(&problem)
        })
    }

    /// Its status and what is wrong with it.
    fn status(self) -> Option<(u32, u32)> {
        let (mut status, mut problem) = (0, 0);
        // SAFETY: both are valid for the write; a stale device instance is an error.
        let result = unsafe { CM_Get_DevNode_Status(&mut status, &mut problem, self.0, 0) };
        (result == CR_SUCCESS).then_some((status, problem))
    }

    /// The number of the hub's port the device is on, which is a USB device's address to Windows.
    pub fn port(self) -> io::Result<u32> {
        let missing = || io::Error::new(io::ErrorKind::NotFound, "its port has no number");
        let address = self.raw_property(CM_DRP_ADDRESS)?.ok_or_else(missing)?;
        Ok(u32::from_le_bytes(address.try_into().map_err(|_| missing())?))
    }

    /// The strings of a property; none if the device doesn't have it.
    pub fn strings(self, property: Property) -> io::Result<Vec<String>> {
        Ok(strings(&self.raw_property(property as u32)?.unwrap_or_default()))
    }

    fn raw_property(self, property: u32) -> io::Result<Option<Vec<u8>>> {
        let mut value = vec![0u8; MAX_PROPERTY];
        let mut length = value.len() as u32;
        // SAFETY: `value` is valid for writes of `length` bytes, its size.
        let result = unsafe {
            CM_Get_DevNode_Registry_PropertyW(
                self.0,
                property,
                ptr::null_mut(),
                value.as_mut_ptr().cast(),
                &mut length,
                0,
            )
        };
        if result == CR_NO_SUCH_VALUE {
            return Ok(None);
        }
        check(result)?;
        value.truncate(length as usize);
        Ok(Some(value))
    }

    /// Sets a property that is a list of strings; an empty list removes it. Needs an administrator.
    pub fn set_strings(self, property: Property, strings: &[String]) -> io::Result<()> {
        let list = multi_string(strings);
        let (value, length) = if strings.is_empty() {
            (ptr::null(), 0)
        } else {
            (list.as_ptr().cast(), size_of_val(&list[..]) as u32)
        };
        // SAFETY: `value` is null with length 0, or valid for reads of `length` bytes.
        let result =
            unsafe { CM_Set_DevNode_Registry_PropertyW(self.0, property as u32, value, length, 0) };
        if strings.is_empty() && result == CR_NO_SUCH_VALUE { Ok(()) } else { check(result) }
    }

    pub fn instance_id(self) -> io::Result<String> {
        let mut id = [0u16; MAX_DEVICE_ID_LEN as usize + 1];
        // SAFETY: `id` is valid for writes of the length given; the string comes NUL-terminated.
        check(unsafe { CM_Get_Device_IDW(self.0, id.as_mut_ptr(), id.len() as u32, 0) })?;
        Ok(split(&id).into_iter().next().unwrap_or_default())
    }
}

/// The instance ids of the devices with this hardware id, such as `USB\VID_1209&PID_0001`:
/// those plugged in, or all Windows knows.
pub(super) fn instances(hardware_id: &str, only_present: bool) -> io::Result<Vec<String>> {
    let filter = wide(hardware_id);
    let present = if only_present { CM_GETIDLIST_FILTER_PRESENT } else { 0 };
    let flags = CM_GETIDLIST_FILTER_ENUMERATOR | present;
    let list = list(
        // SAFETY: `length` is valid for the write, and `filter` a NUL-terminated string.
        |length| unsafe { CM_Get_Device_ID_List_SizeW(length, filter.as_ptr(), flags) },
        // SAFETY: `list` is valid for writes of its length, and `filter` as above.
        |list| unsafe {
            CM_Get_Device_ID_ListW(filter.as_ptr(), list.as_mut_ptr(), list.len() as u32, flags)
        },
    );
    match list {
        // None was ever plugged in.
        Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(Vec::new()),
        list => list,
    }
}

/// The path by which the driver of a device that is plugged in is opened, for the interface class
/// `class`. An error of kind `NotFound` says that it doesn't offer one.
pub(super) fn interface(class: &GUID, instance_id: &str) -> io::Result<String> {
    let id = wide(instance_id);
    let flags = CM_GET_DEVICE_INTERFACE_LIST_PRESENT;
    let paths = list(
        // SAFETY: `length` is valid for the write, and `id` a NUL-terminated string.
        |length| unsafe { CM_Get_Device_Interface_List_SizeW(length, class, id.as_ptr(), flags) },
        // SAFETY: `list` is valid for writes of its length, and `id` as above.
        |list| unsafe {
            let length = list.len() as u32;
            CM_Get_Device_Interface_ListW(class, id.as_ptr(), list.as_mut_ptr(), length, flags)
        },
    )?;
    paths.into_iter().next().ok_or_else(|| io::ErrorKind::NotFound.into())
}

/// A list of strings from a pair of functions, one for its length and one for the list.
fn list(
    size: impl Fn(&mut u32) -> u32,
    fill: impl Fn(&mut [u16]) -> u32,
) -> io::Result<Vec<String>> {
    loop {
        let mut length = 0;
        check(size(&mut length))?;
        let mut list = vec![0u16; length as usize];
        match fill(&mut list) {
            // It has grown in between.
            CR_BUFFER_SMALL => {}
            result => return check(result).map(|()| split(&list)),
        }
    }
}

/// A NUL-terminated UTF-16 string.
pub(super) fn wide(text: &str) -> Vec<u16> {
    text.encode_utf16().chain([0]).collect()
}

/// A list of strings as Windows keeps them: each ends with a NUL, and the list with another.
pub(super) fn multi_string(strings: &[impl AsRef<str>]) -> Vec<u16> {
    strings.iter().flat_map(|text| wide(text.as_ref())).chain([0]).collect()
}

/// The strings of such a list, or a single one, from its bytes as the registry has them.
pub(super) fn strings(bytes: &[u8]) -> Vec<String> {
    let units: Vec<_> = bytes.as_chunks().0.iter().map(|unit| u16::from_le_bytes(*unit)).collect();
    split(&units)
}

fn split(units: &[u16]) -> Vec<String> {
    let strings = units.split(|&unit| unit == 0).filter(|text| !text.is_empty());
    strings.map(String::from_utf16_lossy).collect()
}

fn check(result: u32) -> io::Result<()> {
    match result {
        CR_SUCCESS => Ok(()),
        CR_NO_SUCH_DEVNODE => Err(io::Error::new(io::ErrorKind::NotFound, "no such device")),
        result => Err(io::Error::other(format!("configuration manager error {result:#x}"))),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lists_of_strings_are_split_as_they_are_made() {
        let strings = ["one", "two"];
        assert_eq!(split(&multi_string(&strings)), strings);
        assert_eq!(multi_string(&["a"]), [97, 0, 0]);
        assert!(split(&multi_string(&[""; 0])).is_empty());
        // Without the last NUL, and with half a character after it.
        assert_eq!(super::strings(&[97, 0, 0, 0, 98, 0, 99]), ["a", "b"]);
    }

    #[test]
    fn a_device_nobody_knows_is_not_found() {
        let id = r"USB\VID_1209&PID_0001\NOTPLUGGEDIN";
        assert!(DevNode::present(id).is_err_and(|err| err.kind() == io::ErrorKind::NotFound));
        assert!(DevNode::known(id).is_err_and(|err| err.kind() == io::ErrorKind::NotFound));
    }
}
