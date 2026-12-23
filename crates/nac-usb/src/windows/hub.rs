//! What the hub a USB device is on knows of it, without claiming the device.
//!
//! The driver `usbipd-win` puts on an attached device (VirtualBox's `VBoxUSB`) copies all the
//! device's configurations into a table of [`MAX_CONFIGURATIONS`] in kernel memory and doesn't
//! check their number. A device with more, such as an iPhone in its CarPlay mode, must therefore
//! never be attached: [`check_configurations`] asks before every attach. Windows' hub driver keeps
//! the descriptor of each device it has, and gives it and the device's other descriptors to any
//! user ([`Port`]).

use std::fs::{File, OpenOptions};
use std::io;
use std::os::windows::fs::OpenOptionsExt;
use std::os::windows::io::AsRawHandle;
use std::ptr;

use nac_link::usbredir::Speed;
use windows_sys::Win32::Devices::Usb::{
    GUID_DEVINTERFACE_USB_HUB, IOCTL_USB_GET_DESCRIPTOR_FROM_NODE_CONNECTION,
    IOCTL_USB_GET_NODE_CONNECTION_INFORMATION_EX, IOCTL_USB_HUB_CYCLE_PORT,
};
use windows_sys::Win32::Foundation::GENERIC_WRITE;
use windows_sys::Win32::Storage::FileSystem::{FILE_SHARE_READ, FILE_SHARE_WRITE};
use windows_sys::Win32::System::IO::DeviceIoControl;

use super::devnode::{DevNode, interface};

/// How many configurations `VBoxUSB` has room for.
const MAX_CONFIGURATIONS: u8 = 4;

/// `USB_NODE_CONNECTION_INFORMATION_EX`, which is packed: the port's number, the descriptor of the
/// device on it, and further on the port's status.
const DESCRIPTOR_AT: usize = 4;
pub(super) const DESCRIPTOR_LEN: usize = 18;
/// The value of the configuration Windows has set, 0 if none.
const CONFIGURATION_AT: usize = 22;
const SPEED_AT: usize = 23;
const STATUS_AT: usize = 31;
const DEVICE_CONNECTED: u32 = 1;
/// The structure with the pipes that may follow it, as many as a device can have.
const INFORMATION_LEN: usize = 35 + 32 * 11;

/// `USB_DESCRIPTOR_REQUEST` without its data: the port's number and a setup packet.
const DESCRIPTOR_REQUEST_LEN: usize = 12;

/// Refuses the device with this PnP instance id if it has more configurations than `usbipd-win`
/// can take, or if that can't be found out.
pub(super) fn check_configurations(instance_id: &str) -> Result<(), String> {
    let device = Port::of(instance_id)
        .and_then(|port| port.device())
        .map_err(|err| format!("Windows doesn't tell its number of configurations: {err}"))?;
    check_device(device.as_ref())
}

/// The same for what the hub says of the device's port.
fn check_device(device: Option<&Device>) -> Result<(), String> {
    let count = device.ok_or("it isn't plugged in any more")?.configurations();
    if count > MAX_CONFIGURATIONS {
        return Err(format!(
            "it has {count} USB configurations, and usbipd-win can't take more than \
             {MAX_CONFIGURATIONS} safely. If it is a phone, unplug it and plug it in again"
        ));
    }
    Ok(())
}

/// What a hub knows of the device on one of its ports.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Device {
    pub descriptor: [u8; DESCRIPTOR_LEN],
    /// The value of the configuration Windows has set, 0 if none.
    pub configuration: u8,
    pub speed: Speed,
}

impl Device {
    /// From the hub's answer; `None` if nothing is on the port.
    fn parse(information: &[u8; INFORMATION_LEN]) -> Option<Self> {
        let connected = information[STATUS_AT..STATUS_AT + 4] == DEVICE_CONNECTED.to_le_bytes();
        let mut descriptor = [0; DESCRIPTOR_LEN];
        descriptor.copy_from_slice(&information[DESCRIPTOR_AT..DESCRIPTOR_AT + DESCRIPTOR_LEN]);
        connected.then_some(Self {
            descriptor,
            configuration: information[CONFIGURATION_AT],
            speed: match information[SPEED_AT] {
                0 => Speed::Low,
                1 => Speed::Full,
                2 => Speed::High,
                3 => Speed::Super,
                _ => Speed::Unknown,
            },
        })
    }

    /// The same if its descriptor is there: a hub may say that something is on the port before it has
    /// read it.
    fn known(self) -> io::Result<Self> {
        if usize::from(self.descriptor[0]) == DESCRIPTOR_LEN && self.configurations() > 0 {
            Ok(self)
        } else {
            Err(io::Error::other("the hub hasn't read the device's descriptor yet"))
        }
    }

    /// `bNumConfigurations`, the descriptor's last byte.
    pub fn configurations(&self) -> u8 {
        self.descriptor[DESCRIPTOR_LEN - 1]
    }
}

/// A hub's port with a device on it.
pub(super) struct Port {
    hub: File,
    number: u32,
}

impl Port {
    /// The port the device with this instance id is on now.
    pub fn of(instance_id: &str) -> io::Result<Self> {
        let device = DevNode::present(instance_id)?;
        let path = interface(&GUID_DEVINTERFACE_USB_HUB, &device.parent()?.instance_id()?)?;
        let hub = OpenOptions::new()
            .access_mode(GENERIC_WRITE)
            .share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE)
            .open(path)?;
        Ok(Self { hub, number: device.port()? })
    }

    /// The device on the port, if there is one. An error if the hub hasn't read its descriptor
    /// yet, as when it has just come back.
    pub fn device(&self) -> io::Result<Option<Device>> {
        let mut information = [0; INFORMATION_LEN];
        information[..DESCRIPTOR_AT].copy_from_slice(&self.number.to_le_bytes());
        let returned =
            self.control(IOCTL_USB_GET_NODE_CONNECTION_INFORMATION_EX, &mut information)?;
        if returned < STATUS_AT + 4 {
            return Err(io::ErrorKind::UnexpectedEof.into());
        }
        Device::parse(&information).map(Device::known).transpose()
    }

    /// A descriptor of the device, as `GET_DESCRIPTOR` has it: `value` is its type and index,
    /// `index` the language of a string.
    pub fn descriptor(&self, value: u16, index: u16, length: u16) -> io::Result<Vec<u8>> {
        let mut request = vec![0; DESCRIPTOR_REQUEST_LEN + usize::from(length)];
        request[..4].copy_from_slice(&self.number.to_le_bytes());
        request[4..6].copy_from_slice(&[0x80, 0x06]);
        request[6..8].copy_from_slice(&value.to_le_bytes());
        request[8..10].copy_from_slice(&index.to_le_bytes());
        request[10..12].copy_from_slice(&length.to_le_bytes());
        let returned = self.control(IOCTL_USB_GET_DESCRIPTOR_FROM_NODE_CONNECTION, &mut request)?;
        request.truncate(returned);
        Ok(request.split_off(DESCRIPTOR_REQUEST_LEN.min(returned)))
    }

    /// Takes the device's power away for a moment, as if it were plugged in again. Needs an
    /// administrator.
    pub fn cycle(&self) -> io::Result<()> {
        // `USB_CYCLE_PORT_PARAMS`: the port's number, and room for a status.
        let mut parameters = [0; 8];
        parameters[..4].copy_from_slice(&self.number.to_le_bytes());
        self.control(IOCTL_USB_HUB_CYCLE_PORT, &mut parameters).map(drop)
    }

    /// A request to the hub's driver whose answer takes the place of its input; the answer's length.
    fn control(&self, code: u32, buffer: &mut [u8]) -> io::Result<usize> {
        let (data, length) = (buffer.as_mut_ptr().cast(), buffer.len() as u32);
        let mut returned = 0;
        // SAFETY: the handle is open for the call, which is synchronous as the file isn't opened
        // overlapped; `data` is valid for reads and writes of `length` bytes for both directions,
        // which these requests allow to be the same memory; `returned` is valid for the write.
        let done = unsafe {
            DeviceIoControl(
                self.hub.as_raw_handle(),
                code,
                data,
                length,
                data,
                length,
                &mut returned,
                ptr::null_mut(),
            )
        };
        if done == 0 { Err(io::Error::last_os_error()) } else { Ok(returned as usize) }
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
            assert_eq!(check_device(Device::parse(&port_with(count)).as_ref()), Ok(()));
        }
        for count in [5, 6, 255] {
            let refusal = check_device(Device::parse(&port_with(count)).as_ref()).unwrap_err();
            assert!(refusal.contains(&format!("{count} USB configurations")), "{refusal}");
            assert!(refusal.contains("plug it in again"), "{refusal}");
        }
        assert!(
            check_device(Device::parse(&[0; INFORMATION_LEN]).as_ref()).is_err(),
            "nothing on the port"
        );
    }

    #[test]
    fn the_hub_tells_the_devices_configuration_and_speed() {
        let mut information = port_with(6);
        (information[CONFIGURATION_AT], information[SPEED_AT]) = (3, 2);
        let device = Device::parse(&information).unwrap();
        assert_eq!((device.configurations(), device.configuration), (6, 3));
        assert_eq!((device.speed, device.descriptor[0]), (Speed::High, 18));
    }

    #[test]
    fn a_device_without_its_descriptor_yet_is_neither_there_nor_gone() {
        assert!(Device::parse(&port_with(4)).unwrap().known().is_ok());
        let mut unread = port_with(4);
        unread[DESCRIPTOR_AT..][..DESCRIPTOR_LEN].fill(0);
        assert!(Device::parse(&unread).unwrap().known().is_err());
        assert!(Device::parse(&port_with(0)).unwrap().known().is_err());
    }

    #[test]
    fn a_device_nobody_knows_is_refused() {
        assert!(check_configurations(r"USB\VID_1209&PID_0001\NOTPLUGGEDIN").is_err());
    }
}
