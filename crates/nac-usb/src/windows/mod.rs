//! Windows physical USB passthrough backend (`usbipd-win` + USB/IP→`usb-redir` bridge).
//!
//! Uses `usbipd-win` so physical devices keep their normal Windows drivers while detached:
//! - [`device`]: enumerating connected devices via `usbipd state` (unprivileged);
//! - [`process`]: non-elevated console subprocess execution with kill-on-close Win32 Job Objects;
//! - [`elevated`]: thin `ShellExecuteExW` (`"runas"`) FFI for `usbipd bind`, `usbipd unbind`, and
//!   the opt-in firewall restriction;
//! - [`firewall`]: read-only inspection of the `usbipd` inbound Windows Firewall rule;
//! - [`hub`]: refusing devices the driver of `usbipd-win` can't take safely;
//! - [`state`], [`bridge`]: bridging a shared device over loopback
//!   USB/IP v1.1.1 into a loopback `usb-redir` v0.7 TCP endpoint for QEMU.

mod bridge;
mod device;
mod elevated;
mod firewall;
mod hub;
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
    ActionOutcome, AttachedEndpoint, BackendStatus, BridgeStatus, CarPlay, SecurityNotice,
    SetupAction, UsbBackend,
};

use self::bridge::UsbBridge;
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
/// `true` turns wired CarPlay on, in the app and in its machines. It has to stay `false` with
/// `usbipd-win`: that restarts the port of a device it attaches, with which an iPhone forgets its
/// CarPlay mode, and one that kept it would have more configurations than its driver can take (see
/// [`hub`]).
const KEEPS_CARPLAY_MODE: bool = false;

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
                let notice = self.firewall_notice(shutdown);
                BackendStatus::Ready { devices, notice }
            }
            Err(device::EnumerateError::NotInstalled) => {
                self.invalidate_firewall_cache();
                BackendStatus::SetupRequired(SetupAction {
                    message: "usbipd-win is required to pass physical USB devices to the head \
                              unit without replacing Windows drivers (installing accepts the \
                              winget package and source agreements)."
                        .into(),
                    button_label: "Install usbipd-win".into(),
                })
            }
            Err(device::EnumerateError::Failed(msg)) => BackendStatus::Error(msg),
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
    ) -> Result<Box<dyn AttachedEndpoint>, String> {
        // Before anything claims the device, every time: a phone changes its configurations.
        hub::check_configurations(&device::instance_id(id, shutdown)?)?;
        UsbBridge::start(self.usbip_addr, id, carplay, shutdown)
            .map(|bridge| Box::new(bridge) as Box<dyn AttachedEndpoint>)
            .map_err(|err| err.to_string())
    }

    fn keeps_carplay_mode(&self) -> bool {
        KEEPS_CARPLAY_MODE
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
