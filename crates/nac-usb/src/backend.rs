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
    /// Device claimed from the host, but not in use yet: waiting for QEMU's `usb-redir` chardev to
    /// connect, or for an iPhone and the unit to be connected for CarPlay.
    Connecting,
    /// The same, and it can't go on until the device's user has done this, or probably so.
    WaitingForUser(String),
    /// Actively bridging transfers between QEMU and the physical device, or an iPhone and the unit
    /// are connected for CarPlay.
    Attached,
    /// Endpoint ended because the device left the host: it was unplugged, or re-enumerates. It can
    /// be attached again when it is back.
    Unplugged(String),
    /// Endpoint ended because something didn't work or took too long. The device is there, as far as
    /// is known, and attaching it again may help.
    Interrupted(String),
    /// Endpoint ended for any other reason (QEMU closed, a failure, or detached).
    Detached(String),
}

impl BridgeStatus {
    /// Whether the endpoint has ended, for whatever reason.
    pub fn has_ended(&self) -> bool {
        matches!(self, Self::Unplugged(_) | Self::Interrupted(_) | Self::Detached(_))
    }
}

/// Why a device can't be attached.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum AttachError {
    /// The host or the device isn't ready, or didn't answer: another attempt may help.
    NotReady(String),
    /// Something has to be done first.
    Refused(String),
}

impl fmt::Display for AttachError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let (Self::NotReady(reason) | Self::Refused(reason)) = self;
        f.write_str(reason)
    }
}

/// How a host USB device stands with the service that shares devices for passthrough, and so what
/// the user can do about it. Whether it can be attached is [`HostDevice::can_attach`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ShareState {
    /// There is nothing to share: the device can be attached without it, or can't be shared as long
    /// as the service isn't there.
    NotApplicable,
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

impl ShareState {
    /// Whether other programs can reach the device through the service.
    pub fn is_shared(&self) -> bool {
        matches!(self, Self::Shared { .. } | Self::Attached { .. })
    }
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
    /// Whether it is shared, and can be.
    pub share: ShareState,
    /// Whether [`UsbBackend::attach`] takes it as it is now.
    pub can_attach: bool,
    /// The one-time setup the backend has for a device of this kind.
    pub setup: Option<DeviceSetup>,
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

/// A one-time setup step on the host, or its undoing, that the user can have done.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SetupAction {
    /// Plain explanation of what is missing, or what changes.
    pub message: String,
    /// Label for the in-app setup button.
    pub button_label: String,
}

/// A one-time setup of a single device, which changes what the host does with it, and its undoing.
/// The message says what changes; it is shown before the action's permission prompt.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum DeviceSetup {
    /// It can be done, with [`UsbBackend::set_up`].
    Offered(SetupAction),
    /// It has been done, at least in part, and can be undone with [`UsbBackend::undo_setup`].
    Done(SetupAction),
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
    /// A host prerequisite is missing and can be installed through [`UsbBackend::install`]. Until
    /// then, there are only the `devices` that do without it.
    SetupRequired { action: SetupAction, devices: Vec<HostDevice> },
    /// No USB passthrough backend is implemented on this operating system yet.
    Unsupported,
    /// Querying the backend failed. The `devices` are those that do without what failed.
    Error { message: String, devices: Vec<HostDevice> },
}

impl BackendStatus {
    /// The devices listed.
    pub fn devices(&self) -> &[HostDevice] {
        match self {
            Self::Ready { devices, .. }
            | Self::SetupRequired { devices, .. }
            | Self::Error { devices, .. } => devices,
            Self::Unsupported => &[],
        }
    }
}

/// Outcome of a user-triggered backend action (such as `share` or `install`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ActionOutcome {
    /// The action completed successfully.
    Done,
    /// The same, and the note says what is left for the user to do.
    DoneWithNote(String),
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

    /// Claims a device that [can be attached](HostDevice::can_attach) and opens a loopback
    /// `usb-redir` endpoint for QEMU. With `carplay`, for a machine with an OTG port, the endpoint of
    /// an iPhone that can be taken in its CarPlay mode goes on when the unit asks the iPhone to
    /// switch roles.
    fn attach(
        &self,
        id: &str,
        carplay: Option<&CarPlay>,
        shutdown: &AtomicBool,
    ) -> Result<Box<dyn AttachedEndpoint>, AttachError>;

    /// Whether there is an iPhone the backend can take from the host in its CarPlay mode, which
    /// wired CarPlay needs. While it is `false`, a machine that starts gets no OTG port, so its
    /// software never asks an iPhone to switch USB roles, and [`Self::attach`] gets no [`CarPlay`]:
    /// an iPhone is a USB device like any other.
    fn keeps_carplay_mode(&self) -> bool {
        false
    }

    /// Carries out the setup a device offers ([`DeviceSetup::Offered`]). Never called without a
    /// user click.
    fn set_up(&self, _id: &str, _shutdown: &AtomicBool) -> ActionOutcome {
        ActionOutcome::Failed(NO_SETUP_MESSAGE.into())
    }

    /// Undoes a device's setup ([`DeviceSetup::Done`]). Never called without a user click.
    fn undo_setup(&self, _id: &str, _shutdown: &AtomicBool) -> ActionOutcome {
        ActionOutcome::Failed(NO_SETUP_MESSAGE.into())
    }

    /// Puts right what a crash of the app may have left on the host. Called once, at its start.
    fn recover(&self) {}

    /// Runs the backend's one-time host setup step when [`BackendStatus::SetupRequired`] is shown.
    fn install(&self, shutdown: &AtomicBool) -> ActionOutcome;

    /// Applies the opt-in fix advertised by [`SecurityNotice`]. Never called without a user click.
    fn resolve_notice(&self, shutdown: &AtomicBool) -> ActionOutcome;
}

const NO_SETUP_MESSAGE: &str = "this device has no setup";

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
    ) -> Result<Box<dyn AttachedEndpoint>, AttachError> {
        Err(AttachError::Refused(UNSUPPORTED_MESSAGE.into()))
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
            can_attach: false,
            setup: None,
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
            backend.attach("1-1", None, &shutdown).err(),
            Some(AttachError::Refused(UNSUPPORTED_MESSAGE.into()))
        );
    }
}
