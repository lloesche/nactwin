//! What the hub a USB device is on knows of it, without claiming the device.
//!
//! The driver `usbipd-win` puts on an attached device (VirtualBox's `VBoxUSB`) copies all the
//! device's configurations into a table of [`MAX_CONFIGURATIONS`] in kernel memory and doesn't
//! check their number. A device with more, such as an iPhone in its CarPlay mode, must therefore
//! never be attached: [`check_configurations`] asks before every attach. Windows' hub driver keeps
//! the descriptor of each device it has, and gives it to any user.

use std::fs::OpenOptions;
use std::io;
use std::os::windows::fs::OpenOptionsExt;
use std::os::windows::io::AsRawHandle;
use std::ptr;

use windows_sys::Win32::Devices::DeviceAndDriverInstallation::{
    CM_DRP_ADDRESS, CM_GET_DEVICE_INTERFACE_LIST_PRESENT, CM_Get_DevNode_Registry_PropertyW,
    CM_Get_Device_IDW, CM_Get_Device_Interface_List_SizeW, CM_Get_Device_Interface_ListW,
    CM_Get_Parent, CM_LOCATE_DEVNODE_NORMAL, CM_Locate_DevNodeW, CR_SUCCESS, MAX_DEVICE_ID_LEN,
};
use windows_sys::Win32::Devices::Usb::{
    GUID_DEVINTERFACE_USB_HUB, IOCTL_USB_GET_NODE_CONNECTION_INFORMATION_EX,
};
use windows_sys::Win32::Foundation::GENERIC_WRITE;
use windows_sys::Win32::Storage::FileSystem::{FILE_SHARE_READ, FILE_SHARE_WRITE};
use windows_sys::Win32::System::IO::DeviceIoControl;

/// How many configurations `VBoxUSB` has room for.
const MAX_CONFIGURATIONS: u8 = 4;

/// `USB_NODE_CONNECTION_INFORMATION_EX`, which is packed: the port's number, the descriptor of the
/// device on it, and further on the port's status.
const DESCRIPTOR_AT: usize = 4;
const DESCRIPTOR_LEN: usize = 18;
const STATUS_AT: usize = 31;
const DEVICE_CONNECTED: u32 = 1;
/// The structure with the pipes that may follow it, as many as a device can have.
const INFORMATION_LEN: usize = 35 + 32 * 11;

/// Refuses the device with this PnP instance id if it has more configurations than `usbipd-win`
/// can take, or if that can't be found out.
pub(super) fn check_configurations(instance_id: &str) -> Result<(), String> {
    let information = port_information(instance_id)
        .map_err(|err| format!("Windows doesn't tell its number of configurations: {err}"))?;
    check_port(&information)
}

/// The same for what the hub says of the device's port.
fn check_port(information: &[u8; INFORMATION_LEN]) -> Result<(), String> {
    let status = &information[STATUS_AT..STATUS_AT + 4];
    if status != DEVICE_CONNECTED.to_le_bytes() {
        return Err("it isn't plugged in any more".into());
    }
    // `bNumConfigurations` is the descriptor's last byte.
    let count = information[DESCRIPTOR_AT + DESCRIPTOR_LEN - 1];
    if count > MAX_CONFIGURATIONS {
        return Err(format!(
            "it has {count} USB configurations, and usbipd-win can't take more than \
             {MAX_CONFIGURATIONS} safely. If it is a phone, unplug it and plug it in again"
        ));
    }
    Ok(())
}

/// Asks the hub the device is on about the device's port.
fn port_information(instance_id: &str) -> io::Result<[u8; INFORMATION_LEN]> {
    let device = locate(instance_id)?;
    let mut hub = 0;
    // SAFETY: `hub` is valid for the write; `device` is a device instance from `locate`.
    configuration_manager(unsafe { CM_Get_Parent(&mut hub, device, 0) })?;
    let hub = OpenOptions::new()
        .access_mode(GENERIC_WRITE)
        .share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE)
        .open(hub_interface(hub)?)?;

    let mut information = [0; INFORMATION_LEN];
    information[..DESCRIPTOR_AT].copy_from_slice(&port_number(device)?.to_le_bytes());
    let buffer = information.as_mut_ptr().cast();
    let mut returned = 0;
    // SAFETY: the handle is open for the call, which is synchronous as the file isn't opened
    // overlapped; `buffer` is valid for reads and writes of the length given for both directions,
    // which this request allows to be the same memory; `returned` is valid for the write.
    let done = unsafe {
        DeviceIoControl(
            hub.as_raw_handle(),
            IOCTL_USB_GET_NODE_CONNECTION_INFORMATION_EX,
            buffer,
            INFORMATION_LEN as u32,
            buffer,
            INFORMATION_LEN as u32,
            &mut returned,
            ptr::null_mut(),
        )
    };
    if done == 0 {
        return Err(io::Error::last_os_error());
    }
    if (returned as usize) < STATUS_AT + 4 {
        return Err(io::ErrorKind::UnexpectedEof.into());
    }
    Ok(information)
}

/// The device instance with this id, if it is plugged in.
fn locate(instance_id: &str) -> io::Result<u32> {
    let id: Vec<u16> = instance_id.encode_utf16().chain([0]).collect();
    let mut device = 0;
    // SAFETY: `id` is a NUL-terminated string and `device` valid for the write, both for the call.
    configuration_manager(unsafe {
        CM_Locate_DevNodeW(&mut device, id.as_ptr(), CM_LOCATE_DEVNODE_NORMAL)
    })?;
    Ok(device)
}

/// The number of the hub's port the device is on, which is a USB device's address to Windows.
fn port_number(device: u32) -> io::Result<u32> {
    let mut port = 0u32;
    let mut length = size_of::<u32>() as u32;
    // SAFETY: `port` is valid for writes of `length` bytes, its size.
    configuration_manager(unsafe {
        CM_Get_DevNode_Registry_PropertyW(
            device,
            CM_DRP_ADDRESS,
            ptr::null_mut(),
            (&raw mut port).cast(),
            &mut length,
            0,
        )
    })?;
    Ok(port)
}

/// The path by which the hub's driver is opened.
fn hub_interface(hub: u32) -> io::Result<String> {
    let mut id = [0u16; MAX_DEVICE_ID_LEN as usize + 1];
    // SAFETY: `id` is valid for writes of the length given; the string comes NUL-terminated.
    configuration_manager(unsafe { CM_Get_Device_IDW(hub, id.as_mut_ptr(), id.len() as u32, 0) })?;
    let mut length = 0;
    // SAFETY: `length` is valid for the write, and `id` a NUL-terminated string.
    configuration_manager(unsafe {
        CM_Get_Device_Interface_List_SizeW(
            &mut length,
            &GUID_DEVINTERFACE_USB_HUB,
            id.as_ptr(),
            CM_GET_DEVICE_INTERFACE_LIST_PRESENT,
        )
    })?;
    let mut paths = vec![0u16; length as usize];
    // SAFETY: `paths` is valid for writes of the length given, and `id` a NUL-terminated string.
    configuration_manager(unsafe {
        CM_Get_Device_Interface_ListW(
            &GUID_DEVINTERFACE_USB_HUB,
            id.as_ptr(),
            paths.as_mut_ptr(),
            length,
            CM_GET_DEVICE_INTERFACE_LIST_PRESENT,
        )
    })?;
    let path = paths.split(|&unit| unit == 0).next().unwrap_or_default();
    if path.is_empty() {
        return Err(io::Error::new(io::ErrorKind::NotFound, "its hub can't be asked"));
    }
    String::from_utf16(path).map_err(io::Error::other)
}

fn configuration_manager(result: u32) -> io::Result<()> {
    if result == CR_SUCCESS {
        Ok(())
    } else {
        Err(io::Error::other(format!("configuration manager error {result:#x}")))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// What the hub says of a port with a device of `configurations` configurations.
    fn port_with(configurations: u8) -> [u8; INFORMATION_LEN] {
        let mut information = [0; INFORMATION_LEN];
        information[0] = 3;
        let descriptor =
            [18, 1, 0, 2, 0, 0, 0, 64, 0xac, 0x05, 0xa8, 0x12, 0, 1, 1, 2, 3, configurations];
        information[DESCRIPTOR_AT..][..DESCRIPTOR_LEN].copy_from_slice(&descriptor);
        information[STATUS_AT] = 1;
        information
    }

    #[test]
    fn a_device_with_more_configurations_than_the_driver_can_take_is_refused() {
        for count in 1..=4 {
            assert_eq!(check_port(&port_with(count)), Ok(()));
        }
        for count in [5, 6, 255] {
            let refusal = check_port(&port_with(count)).unwrap_err();
            assert!(refusal.contains(&format!("{count} USB configurations")), "{refusal}");
            assert!(refusal.contains("plug it in again"), "{refusal}");
        }
        assert!(check_port(&[0; INFORMATION_LEN]).is_err(), "nothing on the port");
    }

    #[test]
    fn a_device_nobody_knows_is_refused() {
        assert!(check_configurations(r"USB\VID_1209&PID_0001\NOTPLUGGEDIN").is_err());
    }
}
