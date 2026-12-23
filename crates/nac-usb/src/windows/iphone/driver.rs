//! Choosing Windows' own WinUSB driver for one interface of a device, as Device Manager does with
//! "Let me pick from a list", and taking the choice away again: a thin layer over SetupAPI.
//!
//! The driver is the one Windows comes with (`winusb.inf`); nothing is added to Windows. Both need
//! an administrator.

use std::ffi::c_void;
use std::io;
use std::mem::offset_of;
use std::ptr::{null, null_mut};

use windows_sys::Win32::Devices::DeviceAndDriverInstallation::{
    DI_ENUMSINGLEINF, DI_FLAGSEX_ALLOWEXCLUDEDDRVS, DIIDFLAG_NOFINISHINSTALLUI, DiInstallDevice,
    DiUninstallDevice, HDEVINFO, SP_DEVINFO_DATA, SP_DEVINSTALL_PARAMS_W, SP_DRVINFO_DATA_V2_W,
    SP_DRVINFO_DETAIL_DATA_W, SPDIT_CLASSDRIVER, SPDRP_CLASSGUID, SetupDiBuildDriverInfoList,
    SetupDiCreateDeviceInfoList, SetupDiDestroyDeviceInfoList, SetupDiEnumDriverInfoW,
    SetupDiGetDeviceInstallParamsW, SetupDiGetDriverInfoDetailW, SetupDiOpenDeviceInfoW,
    SetupDiSetDeviceInstallParamsW, SetupDiSetDeviceRegistryPropertyW, SetupDiSetSelectedDriverW,
};
use windows_sys::Win32::Foundation::{ERROR_INSUFFICIENT_BUFFER, INVALID_HANDLE_VALUE};
use windows_sys::Win32::System::SystemInformation::GetSystemWindowsDirectoryW;

use super::super::devnode::wide;

/// The class of the devices `winusb.inf` is for (`USBDevice`), which a device has to have before it
/// can be given a driver from there.
const USB_DEVICE_CLASS: &str = "{88bae032-5a81-49f0-bc3d-a4ff138216d6}";
/// By this id the INF file knows its entry for WinUSB devices in general; names are translated.
const WINUSB_DEVICE: &str = r"USB\MS_COMP_WINUSB";

/// A device in a set of its own, as SetupAPI wants it. Without a device, what is asked of it is
/// asked of the set's class.
struct Device {
    set: HDEVINFO,
    data: Option<SP_DEVINFO_DATA>,
}

impl Drop for Device {
    fn drop(&mut self) {
        // SAFETY: the set was created by us and is destroyed only here.
        unsafe { SetupDiDestroyDeviceInfoList(self.set) };
    }
}

fn check(result: i32) -> io::Result<()> {
    if result == 0 { Err(io::Error::last_os_error()) } else { Ok(()) }
}

impl Device {
    /// The device with this instance id, plugged in or not.
    fn open(instance_id: &str) -> io::Result<Self> {
        // SAFETY: both arguments may be null: no class, no window.
        let set = unsafe { SetupDiCreateDeviceInfoList(null(), null_mut()) };
        if set == INVALID_HANDLE_VALUE as HDEVINFO {
            return Err(io::Error::last_os_error());
        }
        let mut device = Self { set, data: None };
        let id = wide(instance_id);
        let cb_size = size_of::<SP_DEVINFO_DATA>() as u32;
        let mut data = SP_DEVINFO_DATA { cbSize: cb_size, ..Default::default() };
        // SAFETY: the set is valid, `id` a NUL-terminated string, and `data` has its size set.
        check(unsafe { SetupDiOpenDeviceInfoW(set, id.as_ptr(), null_mut(), 0, &mut data) })?;
        device.data = Some(data);
        Ok(device)
    }

    /// The device for a call, or null.
    fn data(&mut self) -> *mut SP_DEVINFO_DATA {
        self.data.as_mut().map_or(null_mut(), |data| data)
    }

    fn set_class(&mut self, class: &str) -> io::Result<()> {
        let class = wide(class);
        let (value, length) = (class.as_ptr().cast(), size_of_val(&class[..]) as u32);
        // SAFETY: the device is in the set; `value` is valid for reads of `length` bytes.
        check(unsafe {
            SetupDiSetDeviceRegistryPropertyW(self.set, self.data(), SPDRP_CLASSGUID, value, length)
        })
    }

    /// The driver for WinUSB devices in general, from the INF file Windows comes with.
    fn find_winusb(&mut self) -> io::Result<SP_DRVINFO_DATA_V2_W> {
        let mut parameters = SP_DEVINSTALL_PARAMS_W {
            cbSize: size_of::<SP_DEVINSTALL_PARAMS_W>() as u32,
            ..Default::default()
        };
        // SAFETY: the device is in the set, and `parameters` has its size set.
        check(unsafe { SetupDiGetDeviceInstallParamsW(self.set, self.data(), &mut parameters) })?;
        parameters.Flags |= DI_ENUMSINGLEINF;
        // The entry isn't offered for choice otherwise.
        parameters.FlagsEx |= DI_FLAGSEX_ALLOWEXCLUDEDDRVS;
        let inf = winusb_inf()?;
        parameters.DriverPath[..inf.len()].copy_from_slice(&inf);
        // SAFETY: as above.
        check(unsafe { SetupDiSetDeviceInstallParamsW(self.set, self.data(), &parameters) })?;
        // SAFETY: the device is in the set.
        check(unsafe { SetupDiBuildDriverInfoList(self.set, self.data(), SPDIT_CLASSDRIVER) })?;
        for index in 0.. {
            let mut driver = SP_DRVINFO_DATA_V2_W {
                cbSize: size_of::<SP_DRVINFO_DATA_V2_W>() as u32,
                ..Default::default()
            };
            // SAFETY: the device is in the set, and `driver` has its size set.
            let found = unsafe {
                SetupDiEnumDriverInfoW(self.set, self.data(), SPDIT_CLASSDRIVER, index, &mut driver)
            };
            if found == 0 {
                break;
            }
            if self.hardware_id(&driver)?.eq_ignore_ascii_case(WINUSB_DEVICE) {
                return Ok(driver);
            }
        }
        Err(io::Error::new(io::ErrorKind::NotFound, "Windows has no WinUSB driver to offer"))
    }

    /// The first id of the devices `driver` is for.
    fn hardware_id(&mut self, driver: &SP_DRVINFO_DATA_V2_W) -> io::Result<String> {
        // The structure with the ids that follow it, aligned for it.
        let mut detail = vec![0u64; 1024];
        let length = size_of_val(&detail[..]) as u32;
        let data: *mut SP_DRVINFO_DETAIL_DATA_W = detail.as_mut_ptr().cast();
        // SAFETY: `data` is valid for writes of `length` bytes, more than the structure has; the
        // device is in the set and `driver` one of its list.
        let read = unsafe {
            (*data).cbSize = size_of::<SP_DRVINFO_DETAIL_DATA_W>() as u32;
            SetupDiGetDriverInfoDetailW(self.set, self.data(), driver, data, length, null_mut())
        };
        if read == 0 {
            let err = io::Error::last_os_error();
            // Ids longer than the buffer: the first one is there.
            if err.raw_os_error() != Some(ERROR_INSUFFICIENT_BUFFER as i32) {
                return Err(err);
            }
        }
        let ids = offset_of!(SP_DRVINFO_DETAIL_DATA_W, HardwareID) / 2;
        let units = detail.iter().flat_map(|word| {
            let bytes = word.to_le_bytes();
            [0, 2, 4, 6].map(|at| u16::from_le_bytes([bytes[at], bytes[at + 1]]))
        });
        let id: Vec<_> = units.skip(ids).take_while(|&unit| unit != 0).collect();
        Ok(String::from_utf16_lossy(&id))
    }
}

/// The path of `winusb.inf`, NUL-terminated.
fn winusb_inf() -> io::Result<Vec<u16>> {
    let mut folder = [0u16; 200];
    // SAFETY: `folder` is valid for writes of the length given.
    let length = unsafe { GetSystemWindowsDirectoryW(folder.as_mut_ptr(), folder.len() as u32) };
    let folder = folder.get(..length as usize).filter(|folder| !folder.is_empty());
    let folder = folder.ok_or_else(|| io::Error::other("no Windows folder"))?;
    Ok([folder, &wide(r"\INF\winusb.inf")].concat())
}

/// Gives the device with this instance id Windows' WinUSB driver, in place of the one it has.
pub(super) fn install_winusb(instance_id: &str) -> io::Result<()> {
    Device::open(instance_id)?.set_class(USB_DEVICE_CLASS)?;
    // Opened again, so that the set has the device in its new class.
    let mut device = Device::open(instance_id)?;
    let mut driver = device.find_winusb()?;
    // SAFETY: the device is in the set, and `driver` one of its list.
    check(unsafe { SetupDiSetSelectedDriverW(device.set, device.data(), &mut driver) })?;
    let mut restart = 0;
    // SAFETY: as above; no window; `restart` is valid for the write.
    check(unsafe {
        DiInstallDevice(
            null_mut(),
            device.set,
            device.data(),
            &driver,
            DIIDFLAG_NOFINISHINSTALLUI,
            &mut restart,
        )
    })?;
    if restart != 0 {
        log::warn!("iPhone: Windows wants to be restarted for an interface's driver");
    }
    Ok(())
}

/// Removes the device with this instance id from what Windows knows, and with it the choice of its
/// driver and its values. When Windows sees the device again, it chooses by itself.
pub(super) fn forget(instance_id: &str) -> io::Result<()> {
    let mut device = Device::open(instance_id)?;
    let mut restart = 0;
    // SAFETY: the device is in the set; no window; `restart` is valid for the write.
    check(unsafe { DiUninstallDevice(null_mut(), device.set, device.data(), 0, &mut restart) })?;
    if restart != 0 {
        log::warn!("iPhone: Windows wants to be restarted to forget an interface");
    }
    Ok(())
}

const _: () = assert!(size_of::<*const c_void>() == 8, "SetupAPI's structures are packed on x86");

#[cfg(test)]
mod tests {
    use super::*;

    /// Read-only, and with no device: asked for the class alone.
    #[test]
    fn windows_offers_its_winusb_driver() {
        use windows_sys::core::GUID;
        let class = GUID::from_u128(0x88bae032_5a81_49f0_bc3d_a4ff138216d6);
        // SAFETY: `class` is valid for the call; no window.
        let set = unsafe { SetupDiCreateDeviceInfoList(&class, null_mut()) };
        assert_ne!(set, INVALID_HANDLE_VALUE as HDEVINFO);
        assert!(Device { set, data: None }.find_winusb().is_ok());
    }

    #[test]
    fn a_device_windows_doesnt_know_is_an_error() {
        let id = r"USB\VID_1209&PID_0001&MI_01\NOTPLUGGEDIN";
        assert!(install_winusb(id).is_err());
        assert!(forget(id).is_err());
    }
}
