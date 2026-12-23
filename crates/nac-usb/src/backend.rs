//! Platform-neutral interface for physical host USB passthrough.
//!
//! The desktop app and QMP hot-plug layer talk only to [`UsbBackend`] and [`AttachedEndpoint`].
//! Platform backends live behind this trait: Windows currently uses `usbipd-win` bridged into a
//! loopback `usb-redir` TCP endpoint, while platforms without a backend yet fall back to
//! [`UnsupportedBackend`].

use std::fmt;
use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::AtomicBool;

/// Current state of an attached host USB device endpoint.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum BridgeStatus {
    /// Device claimed from the host; waiting for QEMU's `usb-redir` chardev to connect.
    Connecting,
    /// Actively bridging transfers between QEMU and the physical device.
    Attached,
    /// Endpoint ended because the device left the host: it was unplugged, or re-enumerates. It can
    /// be attached again when it is back.
    Unplugged(String),
    /// Endpoint ended for any other reason (QEMU closed, a failure, or detached).
    Detached(String),
}

/// Whether a host USB device is ready to be attached to the emulated head unit.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ShareState {
    /// Not yet shared for passthrough; requires a one-time Share step.
    NotShared,
    /// Shared and idle on the host, ready to attach without elevation.
    ///
    /// `driver_replaced` is an optional backend-specific detail: true only when a backend knows
    /// the host driver was forcefully replaced rather than kept intact while detached, and `false`
    /// on backends where that concept does not apply.
    Shared { driver_replaced: bool },
    /// Currently attached by a passthrough client (this app or another client).
    ///
    /// `by` and `driver_replaced` are optional backend-specific details and may be empty or
    /// `false` on backends that do not report them.
    Attached { by: String, driver_replaced: bool },
}

/// What tells a device from others of its kind, whichever port it is plugged into. It may contain
/// the device's serial number, so it is only there to be compared: `Debug` doesn't show it.
#[derive(Clone, PartialEq, Eq)]
pub struct DeviceIdentity(String);

impl DeviceIdentity {
    /// The identity a backend knows as `text`: the same text for the same device only.
    pub fn new(text: impl Into<String>) -> Self {
        Self(text.into())
    }
}

impl fmt::Debug for DeviceIdentity {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("DeviceIdentity(..)")
    }
}

/// A physical USB device currently plugged into the host computer.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HostDevice {
    /// Opaque platform backend identifier for this plugged-in device (e.g. bus address).
    pub id: String,
    /// The device itself, wherever it is plugged in. A device without a serial number has another
    /// one at each port.
    pub identity: DeviceIdentity,
    /// USB vendor identifier.
    pub vendor_id: u16,
    /// USB product identifier.
    pub product_id: u16,
    /// Human-readable device name reported by the host OS.
    pub description: String,
    /// Current sharing and attachment state.
    pub share: ShareState,
}

impl HostDevice {
    /// Formatted `VID:PID` identifier in lowercase hex.
    pub fn vid_pid(&self) -> String {
        format!("{:04x}:{:04x}", self.vendor_id, self.product_id)
    }
}

impl fmt::Display for HostDevice {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{} ({}) [{}]", self.description, self.vid_pid(), self.id)
    }
}

/// One-time host setup required before USB devices can be listed or shared.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SetupAction {
    /// Plain explanation of what is missing.
    pub message: String,
    /// Label for the in-app setup button.
    pub button_label: String,
}

/// Optional security or configuration notice surfaced alongside the device list.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SecurityNotice {
    /// Plain explanation of the exposure or configuration issue.
    pub message: String,
    /// Label for the opt-in button that fixes the issue.
    pub action_label: String,
}

/// Result of querying the host USB passthrough backend.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum BackendStatus {
    /// The backend is installed and reported the currently connected devices.
    Ready { devices: Vec<HostDevice>, notice: Option<SecurityNotice> },
    /// A host prerequisite is missing and can be installed through [`UsbBackend::install`].
    SetupRequired(SetupAction),
    /// No USB passthrough backend is implemented on this operating system yet.
    Unsupported,
    /// Querying the backend failed.
    Error(String),
}

/// Outcome of a user-triggered backend action (`share`, `unshare`, `install`, `resolve_notice`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ActionOutcome {
    /// The action completed successfully.
    Done,
    /// The user declined or cancelled a permission prompt (a quiet status note, not an error).
    Cancelled(String),
    /// The action failed.
    Failed(String),
}

/// A live physical USB device exposed as a loopback `usb-redir` TCP endpoint for QEMU.
///
/// Dropping the endpoint releases the physical device back to the host OS promptly and stops all
/// background threads it owns.
pub trait AttachedEndpoint: Send {
    /// Loopback TCP address that QEMU's `usb-redir` chardev connects to.
    fn listen_addr(&self) -> SocketAddr;

    /// Current connection state of this endpoint.
    fn status(&self) -> BridgeStatus;

    /// Stops bridging and releases the device back to the host immediately.
    fn stop(&mut self);
}

/// What an iPhone needs besides being passed through when the unit asks it to switch USB roles for
/// wired CarPlay (see `nac-iphone`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CarPlay {
    /// The machine's gadget link, where the unit is a USB device then.
    pub gadget: SocketAddr,
    /// The folder of the pairings with iPhones.
    pub pairings: PathBuf,
}

/// Platform backend for discovering, sharing, and attaching host physical USB devices.
pub trait UsbBackend: Send + Sync {
    /// Lists currently plugged-in physical USB devices and any active host setup/security notice.
    fn list(&self, shutdown: &AtomicBool) -> BackendStatus;

    /// Shares a device for passthrough (may prompt once for elevation).
    fn share(&self, id: &str, shutdown: &AtomicBool) -> ActionOutcome;

    /// Stops sharing a device and restores its default host state (may prompt for elevation).
    fn unshare(&self, id: &str, shutdown: &AtomicBool) -> ActionOutcome;

    /// Claims a shared device and opens a loopback `usb-redir` endpoint for QEMU. With `carplay`,
    /// the endpoint of an iPhone goes on when the unit asks the iPhone to switch roles.
    fn attach(
        &self,
        id: &str,
        carplay: Option<&CarPlay>,
        shutdown: &AtomicBool,
    ) -> Result<Box<dyn AttachedEndpoint>, String>;

    /// Whether an iPhone keeps the configurations of its CarPlay mode while the backend takes it
    /// from the host again. Wired CarPlay needs that. Where it is `false`, the unit gets no OTG
    /// port, so its software never asks an iPhone to switch USB roles, and [`Self::attach`] gets no
    /// [`CarPlay`]: an iPhone is a USB device like any other.
    fn keeps_carplay_mode(&self) -> bool {
        false
    }

    /// Runs the backend's one-time host setup step when [`BackendStatus::SetupRequired`] is shown.
    fn install(&self, shutdown: &AtomicBool) -> ActionOutcome;

    /// Applies the opt-in fix advertised by [`SecurityNotice`]. Never called without a user click.
    fn resolve_notice(&self, shutdown: &AtomicBool) -> ActionOutcome;
}

/// Fallback backend used on platforms without a USB passthrough implementation yet.
#[derive(Clone, Copy, Debug, Default)]
pub struct UnsupportedBackend;

const UNSUPPORTED_MESSAGE: &str = "no USB backend on this platform yet";

impl UsbBackend for UnsupportedBackend {
    fn list(&self, _shutdown: &AtomicBool) -> BackendStatus {
        BackendStatus::Unsupported
    }

    fn share(&self, _id: &str, _shutdown: &AtomicBool) -> ActionOutcome {
        ActionOutcome::Failed(UNSUPPORTED_MESSAGE.into())
    }

    fn unshare(&self, _id: &str, _shutdown: &AtomicBool) -> ActionOutcome {
        ActionOutcome::Failed(UNSUPPORTED_MESSAGE.into())
    }

    fn attach(
        &self,
        _id: &str,
        _carplay: Option<&CarPlay>,
        _shutdown: &AtomicBool,
    ) -> Result<Box<dyn AttachedEndpoint>, String> {
        Err(UNSUPPORTED_MESSAGE.into())
    }

    fn install(&self, _shutdown: &AtomicBool) -> ActionOutcome {
        ActionOutcome::Failed(UNSUPPORTED_MESSAGE.into())
    }

    fn resolve_notice(&self, _shutdown: &AtomicBool) -> ActionOutcome {
        ActionOutcome::Failed(UNSUPPORTED_MESSAGE.into())
    }
}

/// Returns the default physical USB passthrough backend for the current operating system.
pub fn default_backend() -> Arc<dyn UsbBackend> {
    #[cfg(windows)]
    {
        Arc::new(crate::windows::WindowsBackend::new())
    }
    #[cfg(not(windows))]
    {
        Arc::new(UnsupportedBackend)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn host_device_formats_vid_pid_and_display() {
        let dev = HostDevice {
            id: "1-4".into(),
            identity: DeviceIdentity::new("SERIAL"),
            vendor_id: 0x1209,
            product_id: 0x0001,
            description: "Example Flash Drive".into(),
            share: ShareState::NotShared,
        };
        assert_eq!(dev.vid_pid(), "1209:0001");
        assert_eq!(dev.to_string(), "Example Flash Drive (1209:0001) [1-4]");
        assert!(!format!("{dev:?}").contains("SERIAL"));
    }

    #[test]
    fn unsupported_backend_reports_unsupported_and_rejects_actions() {
        let backend = UnsupportedBackend;
        let shutdown = AtomicBool::new(false);
        assert_eq!(backend.list(&shutdown), BackendStatus::Unsupported);
        assert_eq!(
            backend.share("1-1", &shutdown),
            ActionOutcome::Failed(UNSUPPORTED_MESSAGE.into())
        );
        assert_eq!(
            backend.unshare("1-1", &shutdown),
            ActionOutcome::Failed(UNSUPPORTED_MESSAGE.into())
        );
        assert_eq!(backend.install(&shutdown), ActionOutcome::Failed(UNSUPPORTED_MESSAGE.into()));
        assert_eq!(
            backend.resolve_notice(&shutdown),
            ActionOutcome::Failed(UNSUPPORTED_MESSAGE.into())
        );
        assert_eq!(
            backend.attach("1-1", None, &shutdown).err().as_deref(),
            Some(UNSUPPORTED_MESSAGE)
        );
    }
}
