//! Windows physical USB passthrough backend: `usbipd-win`, and Windows' own drivers for iPhones,
//! with a USB/IP→`usb-redir` bridge.
//!
//! Uses `usbipd-win` so physical devices keep their normal Windows drivers while detached:
//! - [`device`]: enumerating connected devices via `usbipd state` (unprivileged);
//! - [`process`]: non-elevated console subprocess execution with kill-on-close Win32 Job Objects;
//! - [`elevated`]: thin `ShellExecuteExW` (`"runas"`) FFI for `usbipd bind`, `usbipd unbind`,
//!   the opt-in firewall restriction and the setup of iPhones;
//! - [`firewall`]: read-only inspection of the `usbipd` inbound Windows Firewall rule;
//! - [`hub`]: refusing devices the driver of `usbipd-win` can't take safely;
//! - [`state`], [`bridge`]: bridging a shared device over loopback
//!   USB/IP v1.1.1 into a loopback `usb-redir` v0.7 TCP endpoint for QEMU;
//! - [`iphone`]: iPhones that are set up for CarPlay, without `usbipd-win`;
//! - [`overlapped`]: requests to Windows' drivers that end when they have to;
//! - [`devnode`]: what Windows' configuration manager knows of devices.

mod bridge;
mod device;
mod devnode;
mod elevated;
mod firewall;
mod hub;
pub(crate) mod iphone;
mod overlapped;
mod process;
mod state;

use std::ffi::OsStr;
use std::io;
use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use crate::backend::{
    ActionOutcome, AttachError, AttachedEndpoint, BackendStatus, BridgeStatus, CarPlay,
    DeviceSetup, HostDevice, SecurityNotice, SetupAction, ShareState, UsbBackend,
};

use self::bridge::{IphoneRole, UsbBridge};
use self::elevated::{
    ELEVATED_TIMEOUT, ERROR_CANCELLED, ElevatedOutcome, RESTRICT_FIREWALL_PARAMETERS, Usbipd,
    run_elevated, usbipd_parameters,
};
use self::process::{CommandOutput, StdoutMode, run_command_status};

/// How often the cached read-only firewall check is refreshed while the app is open.
const FIREWALL_CACHE_TTL: Duration = Duration::from_secs(60);
/// Backoff before retrying a failed read-only firewall query so a missing or slow PowerShell
/// never stalls every 3-second device refresh.
const FIREWALL_RETRY_BACKOFF: Duration = Duration::from_secs(30);
/// Timeout for `winget install --id dorssel.usbipd-win --exact` (download + MSI install + UAC).
const INSTALL_TIMEOUT: Duration = Duration::from_secs(300);
/// Maximum stdout bytes retained from `winget install` for error diagnostics (extra progress
/// output is drained without failing or breaking the pipe).
const INSTALL_DIAGNOSTIC_CAP: usize = 64 * 1024;
/// Windows Installer user-cancellation exit code (`ERROR_INSTALL_USEREXIT`).
const ERROR_INSTALL_USEREXIT: i32 = 1602;
/// `HRESULT_FROM_WIN32(ERROR_CANCELLED)` returned by `winget` when MSI UAC is declined.
const HRESULT_CANCELLED: i32 = 0x8007_04C7u32 as i32;

impl AttachedEndpoint for UsbBridge {
    fn listen_addr(&self) -> SocketAddr {
        UsbBridge::listen_addr(self)
    }

    fn status(&self) -> BridgeStatus {
        UsbBridge::status(self)
    }

    fn stop(&mut self) {
        UsbBridge::stop(self);
    }
}

struct CachedFirewall {
    expires_at: Instant,
    notice: Option<SecurityNotice>,
}

/// Windows USB passthrough backend powered by `usbipd-win`.
pub(crate) struct WindowsBackend {
    usbip_addr: SocketAddr,
    firewall_cache: Mutex<Option<CachedFirewall>>,
}

impl WindowsBackend {
    pub(crate) fn new() -> Self {
        Self { usbip_addr: nac_link::usbip::DEFAULT_ADDR, firewall_cache: Mutex::new(None) }
    }

    fn invalidate_firewall_cache(&self) {
        *self.firewall_cache.lock().unwrap_or_else(|e| e.into_inner()) = None;
    }

    fn firewall_notice(&self, shutdown: &AtomicBool) -> Option<SecurityNotice> {
        let previous = {
            let cache = self.firewall_cache.lock().unwrap_or_else(|e| e.into_inner());
            if let Some(entry) = cache.as_ref() {
                if Instant::now() < entry.expires_at {
                    return entry.notice.clone();
                }
                entry.notice.clone()
            } else {
                None
            }
        };
        let (notice, ttl) = match firewall::check_usbipd_firewall(shutdown) {
            Ok(notice) => (notice, FIREWALL_CACHE_TTL),
            // On transient query failure, preserve any previously known notice and back off so
            // slow or unavailable PowerShell does not block every 3-second device list refresh.
            Err(()) => (previous, FIREWALL_RETRY_BACKOFF),
        };
        if !shutdown.load(Ordering::SeqCst) {
            *self.firewall_cache.lock().unwrap_or_else(|e| e.into_inner()) =
                Some(CachedFirewall { expires_at: Instant::now() + ttl, notice: notice.clone() });
        }
        notice
    }
}

impl UsbBackend for WindowsBackend {
    fn list(&self, shutdown: &AtomicBool) -> BackendStatus {
        match device::enumerate_usbipd(shutdown) {
            Ok(devices) => {
                let devices = with_iphones(devices, iphone::list());
                let notice = self.firewall_notice(shutdown);
                BackendStatus::Ready { devices, notice }
            }
            Err(device::EnumerateError::NotInstalled) => {
                self.invalidate_firewall_cache();
                let action = SetupAction {
                    message: "usbipd-win is required to pass physical USB devices to the head \
                              unit without replacing Windows drivers (installing accepts the \
                              winget package and source agreements)."
                        .into(),
                    button_label: "Install usbipd-win".into(),
                };
                BackendStatus::SetupRequired { action, devices: iphone::list() }
            }
            Err(device::EnumerateError::Failed(message)) => {
                BackendStatus::Error { message, devices: iphone::list() }
            }
        }
    }

    fn share(&self, id: &str, shutdown: &AtomicBool) -> ActionOutcome {
        run_usbipd_elevated(
            Usbipd::Bind,
            id,
            &format!("could not share device {id}"),
            "Not shared (permission prompt cancelled).",
            shutdown,
        )
    }

    fn unshare(&self, id: &str, shutdown: &AtomicBool) -> ActionOutcome {
        run_usbipd_elevated(
            Usbipd::Unbind,
            id,
            &format!("could not stop sharing device {id}"),
            "Still shared (permission prompt cancelled).",
            shutdown,
        )
    }

    fn attach(
        &self,
        id: &str,
        carplay: Option<&CarPlay>,
        shutdown: &AtomicBool,
    ) -> Result<Box<dyn AttachedEndpoint>, AttachError> {
        if let Some(endpoint) = iphone::attach(id, carplay, shutdown)? {
            return Ok(endpoint);
        }
        // Before anything claims the device, every time: a phone changes its configurations.
        let instance_id = device::instance_id(id, shutdown).map_err(AttachError::NotReady)?;
        hub::check_configurations(&instance_id)?;
        // `usbipd-win` restarts the port of a device it attaches, with which an iPhone forgets its
        // CarPlay mode.
        let role = carplay.map_or(IphoneRole::Device, |_| IphoneRole::WithoutCarPlay);
        UsbBridge::start(self.usbip_addr, id, role, shutdown)
            .map(|bridge| Box::new(bridge) as Box<dyn AttachedEndpoint>)
            .map_err(|err| AttachError::NotReady(err.to_string()))
    }

    fn keeps_carplay_mode(&self) -> bool {
        iphone::any_is_set_up()
    }

    fn set_up(&self, id: &str, shutdown: &AtomicBool) -> ActionOutcome {
        iphone::set_up(id, shutdown)
    }

    fn undo_setup(&self, id: &str, shutdown: &AtomicBool) -> ActionOutcome {
        iphone::undo(id, shutdown)
    }

    fn recover(&self) {
        iphone::recover();
    }

    fn install(&self, shutdown: &AtomicBool) -> ActionOutcome {
        let args = [
            "install",
            "--id",
            "dorssel.usbipd-win",
            "--exact",
            "--accept-package-agreements",
            "--accept-source-agreements",
        ];
        match run_command_status(
            OsStr::new("winget"),
            &args,
            INSTALL_TIMEOUT,
            StdoutMode::TruncateAndDrain(INSTALL_DIAGNOSTIC_CAP),
            shutdown,
        ) {
            Ok(CommandOutput { exit_code: Some(0), .. }) => {
                self.invalidate_firewall_cache();
                ActionOutcome::Done
            }
            Ok(CommandOutput {
                exit_code: Some(ERROR_INSTALL_USEREXIT | ERROR_CANCELLED | HRESULT_CANCELLED),
                ..
            }) => ActionOutcome::Cancelled("Installation cancelled.".into()),
            Ok(CommandOutput { exit_code, stdout, stderr }) => {
                // `winget` returns a non-zero "already installed / no upgrade" code when
                // `usbipd-win` is already present; treat that as done if the executable is found.
                if resolve_usbipd_exe().is_some() {
                    self.invalidate_firewall_cache();
                    return ActionOutcome::Done;
                }
                let detail = first_non_empty(&stderr, &stdout);
                let code_str = exit_code.map_or_else(|| "unknown".into(), |c| c.to_string());
                let msg = if detail.is_empty() {
                    format!("winget install failed (exit code {code_str})")
                } else {
                    format!("winget install failed: {detail}")
                };
                log::warn!("usb: {msg}");
                ActionOutcome::Failed(msg)
            }
            Err(err) if err.kind() == io::ErrorKind::Interrupted => {
                ActionOutcome::Cancelled("Installation cancelled.".into())
            }
            Err(err) if err.kind() == io::ErrorKind::NotFound => ActionOutcome::Failed(
                "winget was not found; install usbipd-win manually from \
                 github.com/dorssel/usbipd-win."
                    .into(),
            ),
            Err(err) => ActionOutcome::Failed(err.to_string()),
        }
    }

    fn resolve_notice(&self, shutdown: &AtomicBool) -> ActionOutcome {
        let Some(ps) = resolve_powershell_exe() else {
            return ActionOutcome::Failed(
                "Windows PowerShell was not found under System32; update the usbipd firewall rule \
                 manually."
                    .into(),
            );
        };
        let outcome =
            run_elevated(ps.as_os_str(), RESTRICT_FIREWALL_PARAMETERS, ELEVATED_TIMEOUT, shutdown);
        self.invalidate_firewall_cache();
        map_elevated(
            outcome,
            "firewall restriction",
            "could not update the usbipd firewall rule",
            "Firewall rule unchanged (permission prompt cancelled).",
        )
    }
}

/// The devices of `usbipd-win` with what is known of the iPhones among them. One that is set up can
/// be attached without being shared, unless somebody has it attached there. If it is shared all the
/// same, that can still be ended.
fn with_iphones(mut devices: Vec<HostDevice>, iphones: Vec<HostDevice>) -> Vec<HostDevice> {
    for iphone in iphones {
        let Some(device) = devices.iter_mut().find(|device| device.identity == iphone.identity)
        else {
            devices.push(iphone);
            continue;
        };
        let is_in_use = matches!(device.share, ShareState::Attached { .. });
        if iphone.can_attach && !is_in_use {
            device.can_attach = true;
            if device.share == ShareState::NotShared {
                device.share = ShareState::NotApplicable;
            }
        }
        // The way back is always there.
        if !is_in_use || matches!(iphone.setup, Some(DeviceSetup::Done(_))) {
            device.setup = iphone.setup;
        }
    }
    devices
}

fn run_usbipd_elevated(
    verb: Usbipd,
    id: &str,
    fail_prefix: &str,
    cancelled_note: &str,
    shutdown: &AtomicBool,
) -> ActionOutcome {
    let Some(exe) = resolve_usbipd_exe() else {
        return ActionOutcome::Failed("usbipd-win is not installed".into());
    };
    let params = match usbipd_parameters(verb, id) {
        Ok(p) => p,
        Err(err) => return ActionOutcome::Failed(err),
    };
    let outcome = run_elevated(exe.as_os_str(), &params, ELEVATED_TIMEOUT, shutdown);
    map_elevated(outcome, &format!("`usbipd {params}`"), fail_prefix, cancelled_note)
}

fn map_elevated(
    outcome: ElevatedOutcome,
    log_label: &str,
    fail_prefix: &str,
    cancelled_note: &str,
) -> ActionOutcome {
    match outcome {
        ElevatedOutcome::Exited(0) => ActionOutcome::Done,
        ElevatedOutcome::Exited(code) => {
            log::warn!("usb: {log_label} exited with code {code}");
            ActionOutcome::Failed(format!("{fail_prefix} (exit code {code})"))
        }
        ElevatedOutcome::Cancelled => ActionOutcome::Cancelled(cancelled_note.into()),
        ElevatedOutcome::Failed(err) => ActionOutcome::Failed(err),
        ElevatedOutcome::Unknown(reason) => {
            log::warn!("usb: {log_label}: {reason}");
            ActionOutcome::Failed(format!("{fail_prefix}: {reason}"))
        }
    }
}

/// Locates `usbipd.exe`, preferring the standard `%ProgramFiles%\usbipd-win\usbipd.exe` MSI
/// install path before falling back to absolute directories on `PATH` (ignoring empty or relative
/// entries so an untrusted working directory can never be elevated).
pub(super) fn resolve_usbipd_exe() -> Option<PathBuf> {
    let base = std::env::var_os("ProgramFiles")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(r"C:\Program Files"));
    let standard = base.join("usbipd-win").join("usbipd.exe");
    if standard.is_file() {
        return Some(standard);
    }
    if let Some(path_var) = std::env::var_os("PATH") {
        for dir in std::env::split_paths(&path_var) {
            if !dir.is_absolute() {
                continue;
            }
            let candidate = dir.join("usbipd.exe");
            if candidate.is_file() {
                return Some(candidate);
            }
        }
    }
    None
}

/// Locates Windows PowerShell strictly under `%SystemRoot%\System32\WindowsPowerShell\v1.0\` so
/// elevated firewall updates cannot be hijacked via `PATH` and always have the `NetSecurity`
/// module.
pub(super) fn resolve_powershell_exe() -> Option<PathBuf> {
    let root = std::env::var_os("SystemRoot")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(r"C:\Windows"));
    let candidate = root.join(r"System32\WindowsPowerShell\v1.0\powershell.exe");
    candidate.is_file().then_some(candidate)
}

fn first_non_empty<'a>(a: &'a str, b: &'a str) -> &'a str {
    let a = a.trim();
    if !a.is_empty() { a } else { b.trim() }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::backend::DeviceIdentity;

    fn iphone(share: ShareState, setup: Option<fn(SetupAction) -> DeviceSetup>) -> HostDevice {
        let action = SetupAction { message: String::new(), button_label: String::new() };
        HostDevice {
            id: "6-3".into(),
            identity: DeviceIdentity::new("the iPhone"),
            vendor_id: 0x05ac,
            product_id: 0x12a8,
            description: "iPhone".into(),
            can_attach: matches!(share, ShareState::Shared { .. }),
            share,
            setup: setup.map(|setup| setup(action)),
        }
    }

    #[test]
    fn an_iphone_that_is_set_up_can_be_attached_shared_or_not_and_always_undone() {
        let shared = ShareState::Shared { driver_replaced: false };
        let attached = ShareState::Attached { by: "127.0.0.1".into(), driver_replaced: false };
        let merged = |share: &ShareState, is_set_up| {
            let setup = if is_set_up { DeviceSetup::Done } else { DeviceSetup::Offered };
            let known = iphone(ShareState::NotApplicable, Some(setup));
            let known = HostDevice { can_attach: is_set_up, ..known };
            let [device] = with_iphones(vec![iphone(share.clone(), None)], vec![known])
                .try_into()
                .expect("one device");
            (device.share, device.can_attach, device.setup.is_some())
        };
        let not_shared = ShareState::NotShared;
        assert_eq!(merged(&not_shared, true), (ShareState::NotApplicable, true, true));
        assert_eq!(merged(&not_shared, false), (not_shared, false, true));
        for is_set_up in [true, false] {
            assert_eq!(merged(&shared, is_set_up), (shared.clone(), true, true));
            assert_eq!(merged(&attached, is_set_up), (attached.clone(), false, is_set_up));
        }
        // Without usbipd-win, or if it fails.
        assert_eq!(with_iphones(Vec::new(), vec![iphone(shared.clone(), None)]).len(), 1);
    }
}
