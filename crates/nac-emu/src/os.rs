//! The host operating system's platform layer for QEMU: process and file control, host GL library
//! checks, and host OS identification. This is the only place in the crate with `unsafe` (Windows
//! API calls, and macOS' `sysctlbyname`).
//!
//! - [`kill_qemu`]: ends a QEMU left running by an earlier session: the one that wrote a given
//!   pid file, never a process that has since been given its number;
//! - [`KillOnExit`]: ties a child's life to this process, where the platform allows it;
//! - [`background_command`]: starts a console program without a console window of its own;
//! - [`make_sparse`]: has a new file take disk space only for what is written into it;
//! - [`restrict_to_owner`]: limits a newly created secret file to owner-only access where supported;
//! - [`check_host_gl_libraries`]: checks platform-specific host GL libraries for `egl-headless`;
//! - [`NATIVE_AUDIO_DRIVER`]: QEMU's native audio driver for this host operating system;
//! - [`probe_host_accel`]: checks whether host hardware virtualization (WHPX, KVM, HVF) is usable.

#[cfg(any(windows, test))]
use std::env;
#[cfg(any(windows, test))]
use std::ffi::OsStr;
use std::io;
use std::path::Path;
use std::process::Child;
use std::time::SystemTime;

/// A pid file as QEMU wrote it, with what tells the process that wrote it from others that
/// have since been given its number (after a reboot).
#[derive(Clone, Debug)]
pub struct PidFile {
    pub pid: u32,
    /// The path QEMU was given with `-pidfile`.
    #[cfg_attr(
        windows,
        expect(dead_code, reason = "processes are told by executable and start time")
    )]
    pub path: String,
    /// When QEMU wrote the file (Windows tells processes apart by their start).
    #[cfg_attr(not(windows), expect(dead_code, reason = "processes are told by command line"))]
    pub written: SystemTime,
}

/// Whether an executable's file name is QEMU's.
fn is_qemu(file_name: &str) -> bool {
    file_name.to_ascii_lowercase().starts_with("qemu-system")
}

/// Whether `cmdline` (as in `/proc/<pid>/cmdline`: the arguments, each ended by a NUL) is a
/// QEMU's that was started with `-pidfile <pid_file>`.
#[cfg(any(target_os = "linux", test))]
fn writes_pid_file(cmdline: &[u8], pid_file: &str) -> bool {
    let args: Vec<&[u8]> = cmdline.split(|&byte| byte == 0).collect();
    let Some((program, args)) = args.split_first() else { return false };
    let program = String::from_utf8_lossy(program);
    is_qemu(program.rsplit('/').next().unwrap_or_default())
        && args.windows(2).any(|pair| pair[0] == b"-pidfile" && pair[1] == pid_file.as_bytes())
}

/// Whether a process started at `started` can have written a pid file at `written`: QEMU is
/// started before it writes the file, a process that got the number later is started after.
/// The slack covers file systems with coarse timestamps.
#[cfg(any(windows, test))]
fn started_before(started: SystemTime, written: SystemTime) -> bool {
    started <= written + std::time::Duration::from_secs(2)
}

/// A Windows `FILETIME` (100 ns ticks since 1601) as a system time.
#[cfg(any(windows, test))]
fn from_filetime(ticks: u64) -> SystemTime {
    const UNIX_EPOCH_TICKS: u64 = 116_444_736_000_000_000;
    let since_epoch = std::time::Duration::from_nanos(ticks.abs_diff(UNIX_EPOCH_TICKS) * 100);
    if ticks >= UNIX_EPOCH_TICKS {
        SystemTime::UNIX_EPOCH + since_epoch
    } else {
        SystemTime::UNIX_EPOCH - since_epoch
    }
}

/// Whether the open `process` is the QEMU that wrote `pid_file`: it runs a QEMU executable and
/// was started before the file was written. (Windows keeps no other process's command line
/// within reach of its documented API.)
#[cfg(windows)]
fn owns_pid_file(
    process: windows_sys::Win32::Foundation::HANDLE,
    pid_file: &PidFile,
) -> io::Result<bool> {
    use windows_sys::Win32::Foundation::FILETIME;
    use windows_sys::Win32::System::Threading::{
        GetProcessTimes, PROCESS_NAME_WIN32, QueryFullProcessImageNameW,
    };

    // Room for the longest path Windows has (32767 units and the terminating NUL).
    let mut path = vec![0u16; 32_768];
    let mut len = path.len() as u32;
    // SAFETY: `path` holds `len` UTF-16 units; the call writes at most that many and updates
    // `len`.
    if unsafe {
        QueryFullProcessImageNameW(process, PROCESS_NAME_WIN32, path.as_mut_ptr(), &mut len)
    } == 0
    {
        return Err(io::Error::last_os_error());
    }
    let path = String::from_utf16_lossy(&path[..len as usize]);
    if !is_qemu(path.rsplit(['\\', '/']).next().unwrap_or_default()) {
        return Ok(false);
    }
    let [mut created, mut exited, mut kernel, mut user] = [FILETIME::default(); 4];
    // SAFETY: `process` is a valid handle with query access, the out-pointers valid.
    if unsafe { GetProcessTimes(process, &mut created, &mut exited, &mut kernel, &mut user) } == 0 {
        return Err(io::Error::last_os_error());
    }
    let created = u64::from(created.dwHighDateTime) << 32 | u64::from(created.dwLowDateTime);
    Ok(started_before(from_filetime(created), pid_file.written))
}

/// Whether `args` (as `ps -o args` shows a command line: the arguments joined by spaces) is a
/// QEMU's that was started with `-pidfile <pid_file>`.
#[cfg(any(all(unix, not(target_os = "linux")), test))]
fn args_write_pid_file(args: &str, pid_file: &str) -> bool {
    let program = args.split(' ').next().unwrap_or_default();
    let option = format!(" -pidfile {pid_file}");
    is_qemu(program.rsplit('/').next().unwrap_or_default())
        && args.match_indices(&option).any(|(at, _)| {
            args[at + option.len()..].is_empty() || args[at + option.len()..].starts_with(' ')
        })
}

/// Whether process `pid_file.pid` is the QEMU that wrote `pid_file`: its command line names
/// the file.
#[cfg(target_os = "linux")]
fn owns_pid_file(pid_file: &PidFile) -> io::Result<bool> {
    match std::fs::read(format!("/proc/{}/cmdline", pid_file.pid)) {
        Ok(cmdline) => Ok(writes_pid_file(&cmdline, &pid_file.path)),
        Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(false),
        Err(err) => Err(err),
    }
}

/// Whether process `pid_file.pid` is the QEMU that wrote `pid_file`: its command line, as `ps`
/// shows it (there is no `/proc`), names the file.
#[cfg(all(unix, not(target_os = "linux")))]
fn owns_pid_file(pid_file: &PidFile) -> io::Result<bool> {
    let pid = pid_file.pid.to_string();
    let ps = std::process::Command::new("ps")
        .args(["-ww", "-p", &pid, "-o", "args="])
        .stderr(std::process::Stdio::null())
        .output()?;
    let args = String::from_utf8_lossy(&ps.stdout);
    Ok(ps.status.success() && args_write_pid_file(args.trim_end(), &pid_file.path))
}

/// Kills the QEMU that wrote `pid_file` if it still runs, and returns whether it did; a process
/// of another program that has since been given the number is left alone.
#[cfg(windows)]
pub fn kill_qemu(pid_file: &PidFile) -> io::Result<bool> {
    use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
    use windows_sys::Win32::Foundation::{STILL_ACTIVE, WAIT_OBJECT_0, WAIT_TIMEOUT};
    use windows_sys::Win32::System::Threading::{
        GetExitCodeProcess, OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION, PROCESS_SYNCHRONIZE,
        PROCESS_TERMINATE, TerminateProcess, WaitForSingleObject,
    };

    let access = PROCESS_QUERY_LIMITED_INFORMATION | PROCESS_TERMINATE | PROCESS_SYNCHRONIZE;
    // SAFETY: plain integer arguments; a null handle means there is no such process (or no
    // access to it, which then isn't one of ours).
    let process = unsafe { OpenProcess(access, 0, pid_file.pid) };
    if process.is_null() {
        return Ok(false);
    }
    // SAFETY: a valid handle, just opened and owned by nothing else.
    let process = unsafe { OwnedHandle::from_raw_handle(process) };
    let handle = process.as_raw_handle();
    let mut exit_code = 0;
    // SAFETY: `handle` is valid while `process` lives, `exit_code` a valid out-pointer.
    if unsafe { GetExitCodeProcess(handle, &mut exit_code) } == 0
        || exit_code != STILL_ACTIVE as u32
        || !owns_pid_file(handle, pid_file)?
    {
        return Ok(false);
    }
    // SAFETY: `handle` is valid, with terminate access.
    if unsafe { TerminateProcess(handle, 1) } == 0 {
        return Err(io::Error::last_os_error());
    }
    // Waits until the process is gone (its ports are free).
    // SAFETY: `handle` is valid, with synchronize access.
    match unsafe { WaitForSingleObject(handle, 5000) } {
        WAIT_OBJECT_0 => Ok(true),
        WAIT_TIMEOUT => Err(io::Error::new(io::ErrorKind::TimedOut, "QEMU didn't end when killed")),
        _ => Err(io::Error::last_os_error()),
    }
}

/// Kills the QEMU that wrote `pid_file` if it still runs, and returns whether it did; a process
/// of another program that has since been given the number is left alone.
#[cfg(unix)]
pub fn kill_qemu(pid_file: &PidFile) -> io::Result<bool> {
    if !owns_pid_file(pid_file)? {
        return Ok(false);
    }
    let pid = pid_file.pid.to_string();
    Ok(std::process::Command::new("kill").args(["-KILL", &pid]).status()?.success())
}

/// A command for a console program run in the background (QEMU).
///
/// On Windows a console program started by a windowed one, such as the `nactwin` app, would
/// get a console window of its own: an empty terminal next to the app, and closing it would
/// end the program. This one gets no window. Its standard streams are still the ones the
/// command sets up, so output meant for a parent's terminal still arrives there.
pub fn background_command(program: impl AsRef<std::ffi::OsStr>) -> std::process::Command {
    let mut command = std::process::Command::new(program);
    hide_console_window(&mut command);
    command
}

#[cfg(windows)]
fn hide_console_window(command: &mut std::process::Command) {
    use std::os::windows::process::CommandExt;
    command.creation_flags(windows_sys::Win32::System::Threading::CREATE_NO_WINDOW);
}

#[cfg(not(windows))]
fn hide_console_window(_command: &mut std::process::Command) {}

/// Ends a child process when this process ends, however it ends.
///
/// On Windows the child joins a job object that kills its processes when its last handle is
/// closed, which the system does when this process exits. Elsewhere this does nothing: Linux's
/// `PR_SET_PDEATHSIG` fires when the spawning *thread* ends, and machines are started from
/// short-lived worker threads. There, a QEMU outliving a crashed host is found through its pid
/// file at the next start instead.
pub struct KillOnExit {
    #[cfg(windows)]
    _job: std::os::windows::io::OwnedHandle,
}

impl KillOnExit {
    #[cfg(windows)]
    pub fn new(child: &Child) -> io::Result<Self> {
        use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
        use windows_sys::Win32::System::JobObjects::{
            AssignProcessToJobObject, CreateJobObjectW, JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
            JOBOBJECT_EXTENDED_LIMIT_INFORMATION, JobObjectExtendedLimitInformation,
            SetInformationJobObject,
        };

        // SAFETY: null attributes and name create an anonymous, non-inheritable job.
        let job = unsafe { CreateJobObjectW(std::ptr::null(), std::ptr::null()) };
        if job.is_null() {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: a valid handle, just created and owned by nothing else.
        let job = unsafe { OwnedHandle::from_raw_handle(job) };
        let mut limits = JOBOBJECT_EXTENDED_LIMIT_INFORMATION::default();
        limits.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
        // SAFETY: `limits` is the structure the information class names, passed with its size.
        let set = unsafe {
            SetInformationJobObject(
                job.as_raw_handle(),
                JobObjectExtendedLimitInformation,
                (&raw const limits).cast(),
                size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>() as u32,
            )
        };
        // SAFETY: both handles are valid: the job above, the child's process handle.
        if set == 0
            || unsafe { AssignProcessToJobObject(job.as_raw_handle(), child.as_raw_handle()) } == 0
        {
            return Err(io::Error::last_os_error());
        }
        Ok(Self { _job: job })
    }

    #[cfg(not(windows))]
    pub fn new(_child: &Child) -> io::Result<Self> {
        Ok(Self {})
    }
}

/// Makes the empty file `file` sparse, so that extending it takes no disk space until its
/// blocks are written. Unix filesystems make every file so; NTFS only a file marked sparse.
#[cfg(windows)]
pub fn make_sparse(file: &std::fs::File) -> io::Result<()> {
    use std::os::windows::io::AsRawHandle;
    use windows_sys::Win32::System::IO::DeviceIoControl;
    use windows_sys::Win32::System::Ioctl::FSCTL_SET_SPARSE;

    let mut returned = 0;
    // SAFETY: the handle is the open file's; the request takes no input or output buffers.
    let done = unsafe {
        DeviceIoControl(
            file.as_raw_handle(),
            FSCTL_SET_SPARSE,
            std::ptr::null(),
            0,
            std::ptr::null_mut(),
            0,
            &mut returned,
            std::ptr::null_mut(),
        )
    };
    if done == 0 { Err(io::Error::last_os_error()) } else { Ok(()) }
}

/// Makes the empty file `file` sparse: Unix filesystems make every file so.
#[cfg(not(windows))]
pub fn make_sparse(_file: &std::fs::File) -> io::Result<()> {
    Ok(())
}

/// Restricts a newly created file to owner-only read/write where the platform supports it.
#[cfg(unix)]
pub(crate) fn restrict_to_owner(options: &mut std::fs::OpenOptions) {
    std::os::unix::fs::OpenOptionsExt::mode(options, 0o600);
}

/// Restricts a newly created file to owner-only read/write where the platform supports it.
#[cfg(not(unix))]
pub(crate) fn restrict_to_owner(_options: &mut std::fs::OpenOptions) {}

/// ANGLE libraries required beside `qemu-system-x86_64.exe` (or on `PATH`) for
/// `-display egl-headless` on Windows.
#[cfg(any(windows, test))]
const WINDOWS_ANGLE_DLLS: &[&str] = &["libEGL.dll", "libGLESv2.dll"];

/// Checks platform-specific host GL libraries required by QEMU's `egl-headless` backend.
#[cfg(windows)]
pub(crate) fn check_host_gl_libraries(qemu_path: &Path) -> Option<String> {
    let missing = missing_angle_dlls(qemu_path.parent(), env::var_os("PATH").as_deref());
    (!missing.is_empty()).then(|| format!("missing ANGLE libraries ({})", missing.join(", ")))
}

/// Native `virglrenderer` on non-Windows hosts uses the system's EGL/DRM stack without ANGLE.
#[cfg(not(windows))]
pub(crate) fn check_host_gl_libraries(_qemu_path: &Path) -> Option<String> {
    None
}

/// Lists any required Windows ANGLE DLLs not found beside `qemu_dir` or on `path_env`.
#[cfg(any(windows, test))]
fn missing_angle_dlls(qemu_dir: Option<&Path>, path_env: Option<&OsStr>) -> Vec<&'static str> {
    let search_dirs: Vec<std::path::PathBuf> = qemu_dir
        .filter(|dir| !dir.as_os_str().is_empty())
        .map(Path::to_path_buf)
        .into_iter()
        .chain(path_env.into_iter().flat_map(env::split_paths))
        .collect();
    WINDOWS_ANGLE_DLLS
        .iter()
        .copied()
        .filter(|dll| !search_dirs.iter().any(|dir| dir.join(dll).is_file()))
        .collect()
}

/// QEMU's default audio driver for native playback on this host operating system.
pub(crate) const NATIVE_AUDIO_DRIVER: crate::sound::AudioDriver = {
    #[cfg(windows)]
    {
        crate::sound::AudioDriver::DirectSound
    }
    #[cfg(target_os = "macos")]
    {
        crate::sound::AudioDriver::CoreAudio
    }
    #[cfg(not(any(windows, target_os = "macos")))]
    {
        crate::sound::AudioDriver::PulseAudio
    }
};

/// Actionable setup hint when Windows Hypervisor Platform is not enabled.
#[cfg(any(windows, test))]
const WHPX_SETUP_HINT: &str = "\
Enable Windows Hypervisor Platform in \"Turn Windows features on or off\" \
(or run `dism /Online /Enable-Feature /FeatureName:HypervisorPlatform /All` as administrator) \
and restart Windows. If it is already enabled, ensure hardware virtualization (Intel VT-x / AMD-V) \
is enabled in BIOS/UEFI.";

/// Actionable setup hint when `/dev/kvm` exists on Linux but cannot be opened by the current user.
#[cfg(any(target_os = "linux", test))]
const KVM_PERMISSION_HINT: &str = "\
Grant read/write access to /dev/kvm (for example `sudo usermod -aG kvm \"$USER\"` and log back in).";

/// Actionable setup hint when `/dev/kvm` is absent or has no loaded driver on Linux.
#[cfg(any(target_os = "linux", test))]
const KVM_MISSING_HINT: &str = "\
Ensure hardware virtualization (Intel VT-x / AMD-V) is enabled in BIOS/UEFI and the `kvm` kernel \
module is loaded.";

/// Linux `ENODEV`: returned for static `/dev/kvm` nodes when no KVM module is loaded.
#[cfg(any(target_os = "linux", test))]
const LINUX_ENODEV: i32 = 19;

/// Maps a [`WhpxProbe`] outcome to a [`crate::accel::HostAccel`] or actionable setup hint.
#[cfg(any(windows, test))]
fn map_whpx_probe(
    probe: WhpxProbe,
) -> Result<crate::accel::HostAccel, crate::accel::AccelUnavailable> {
    use crate::accel::{AccelUnavailable, HostAccel};

    match probe {
        WhpxProbe::Available => Ok(HostAccel::Whpx),
        WhpxProbe::NotInstalled => Err(AccelUnavailable {
            reason: "Windows Hypervisor Platform (WHPX) is not installed".into(),
            hint: Some(WHPX_SETUP_HINT.into()),
        }),
        WhpxProbe::MissingEntryPoint => Err(AccelUnavailable {
            reason: "WinHvPlatform.dll does not export WHvGetCapability".into(),
            hint: Some(WHPX_SETUP_HINT.into()),
        }),
        WhpxProbe::Inactive => Err(AccelUnavailable {
            reason: "Windows Hypervisor Platform (WHPX) is not active".into(),
            hint: Some(WHPX_SETUP_HINT.into()),
        }),
        WhpxProbe::ApiError(hr) => Err(AccelUnavailable {
            reason: format!("Windows Hypervisor Platform query failed (HRESULT 0x{hr:08x})"),
            hint: Some(WHPX_SETUP_HINT.into()),
        }),
    }
}

/// Maps a `/dev/kvm` open failure on Linux to an actionable [`crate::accel::AccelUnavailable`].
#[cfg(any(target_os = "linux", test))]
fn map_kvm_open_error(err: &io::Error) -> crate::accel::AccelUnavailable {
    use crate::accel::AccelUnavailable;

    if err.kind() == io::ErrorKind::PermissionDenied {
        AccelUnavailable {
            reason: "KVM (/dev/kvm) is present but permission was denied".into(),
            hint: Some(KVM_PERMISSION_HINT.into()),
        }
    } else if err.kind() == io::ErrorKind::NotFound || err.raw_os_error() == Some(LINUX_ENODEV) {
        AccelUnavailable {
            reason: "KVM (/dev/kvm) is not available".into(),
            hint: Some(KVM_MISSING_HINT.into()),
        }
    } else {
        AccelUnavailable {
            reason: format!("KVM (/dev/kvm) could not be opened: {err}"),
            hint: None,
        }
    }
}

/// Probes whether this host can run hardware-accelerated VMs.
#[cfg(windows)]
pub(crate) fn probe_host_accel() -> Result<crate::accel::HostAccel, crate::accel::AccelUnavailable>
{
    map_whpx_probe(probe_whpx())
}

/// Probes whether this host can run hardware-accelerated VMs.
#[cfg(target_os = "linux")]
pub(crate) fn probe_host_accel() -> Result<crate::accel::HostAccel, crate::accel::AccelUnavailable>
{
    use std::fs::OpenOptions;

    match OpenOptions::new().read(true).write(true).open("/dev/kvm") {
        Ok(_) => Ok(crate::accel::HostAccel::Kvm),
        Err(err) => Err(map_kvm_open_error(&err)),
    }
}

/// Probes whether this host can run hardware-accelerated VMs.
#[cfg(target_os = "macos")]
pub(crate) fn probe_host_accel() -> Result<crate::accel::HostAccel, crate::accel::AccelUnavailable>
{
    let supported = sysctl(c"kern.hv_support").map(|value| value == 1i32.to_ne_bytes());
    let version = sysctl(c"kern.osproductversion")
        .map(|value| String::from_utf8_lossy(&value).trim_end_matches('\0').to_owned());
    check_hvf(std::env::consts::ARCH, supported, version)
}

/// Reads the kernel state `name`.
#[cfg(target_os = "macos")]
fn sysctl(name: &std::ffi::CStr) -> io::Result<Vec<u8>> {
    let mut value = vec![0u8; 64];
    let mut len = value.len();
    // SAFETY: `name` is NUL-terminated, `value` is writable for the `len` bytes given with it, and
    // null and 0 leave the state as it is.
    let status = unsafe {
        libc::sysctlbyname(
            name.as_ptr(),
            value.as_mut_ptr().cast(),
            &raw mut len,
            std::ptr::null_mut(),
            0,
        )
    };
    if status != 0 {
        return Err(io::Error::last_os_error());
    }
    value.truncate(len);
    Ok(value)
}

/// Probes whether this host can run hardware-accelerated VMs.
#[cfg(not(any(windows, target_os = "linux", target_os = "macos")))]
pub(crate) fn probe_host_accel() -> Result<crate::accel::HostAccel, crate::accel::AccelUnavailable>
{
    Err(crate::accel::AccelUnavailable {
        reason: format!(
            "user-mode VM hardware acceleration is not yet supported on {}",
            std::env::consts::OS
        ),
        hint: None,
    })
}

/// The first macOS release whose Hypervisor framework has the interrupt controller the arm64 board
/// uses.
#[cfg(any(target_os = "macos", test))]
const HVF_MACOS_VERSION: u32 = 15;

/// Whether a Mac can run the machine, given this program's architecture (`arch`, in
/// [`std::env::consts::ARCH`]'s words), the kernel's word on the Hypervisor framework's support
/// and the version of macOS (such as `15.1`), as far as they could be read.
#[cfg(any(target_os = "macos", test))]
fn check_hvf(
    arch: &str,
    supported: io::Result<bool>,
    version: io::Result<String>,
) -> Result<crate::accel::HostAccel, crate::accel::AccelUnavailable> {
    use crate::accel::{AccelUnavailable, HostAccel};

    let unavailable = |reason: String, hint: Option<String>| Err(AccelUnavailable { reason, hint });

    // Intel Macs have the Hypervisor framework too, but the machine isn't made for them.
    if arch != "aarch64" {
        return unavailable(
            "the machine needs a Mac with Apple silicon".into(),
            Some("On such a Mac, use this program's arm64 build.".into()),
        );
    }
    match supported {
        Ok(true) => {}
        Ok(false) => {
            return unavailable(
                "this Mac has no hardware virtualization (HVF)".into(),
                Some(
                    "In a virtual machine, macOS offers it only where nested virtualization is on."
                        .into(),
                ),
            );
        }
        Err(err) => {
            return unavailable(
                format!("can't read whether macOS has hardware virtualization (HVF): {err}"),
                None,
            );
        }
    }
    let version = match version {
        Ok(version) => version,
        Err(err) => return unavailable(format!("can't read the version of macOS: {err}"), None),
    };
    match version.split('.').next().and_then(|major| major.parse::<u32>().ok()) {
        Some(major) if major >= HVF_MACOS_VERSION => Ok(HostAccel::Hvf),
        Some(_) => unavailable(
            format!("macOS {version} is too old for the machine"),
            Some(format!("Update to macOS {HVF_MACOS_VERSION} or later.")),
        ),
        None => unavailable(format!("macOS gives no usable version: {version:?}"), None),
    }
}

/// Result of probing Windows Hypervisor Platform via `WinHvPlatform.dll`.
#[cfg(any(windows, test))]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum WhpxProbe {
    /// WHPX is installed and a hypervisor is present.
    Available,
    /// `WinHvPlatform.dll` is not installed in `System32`.
    NotInstalled,
    /// `WinHvPlatform.dll` exists but does not export `WHvGetCapability`.
    MissingEntryPoint,
    /// `WHvGetCapability` reported `HypervisorPresent == 0`.
    Inactive,
    /// `WHvGetCapability` failed with the given `HRESULT`.
    ApiError(u32),
}

/// Checks whether Windows Hypervisor Platform (WHPX) is active without linking against
/// `WinHvPlatform.dll` at load time, loading exclusively from `System32`.
#[cfg(windows)]
fn probe_whpx() -> WhpxProbe {
    use std::ffi::c_void;
    use windows_sys::Win32::Foundation::{FreeLibrary, HMODULE};
    use windows_sys::Win32::System::LibraryLoader::{
        GetProcAddress, LOAD_LIBRARY_SEARCH_SYSTEM32, LoadLibraryExW,
    };
    use windows_sys::core::w;

    /// `WHvCapabilityCodeHypervisorPresent` from `<WinHvPlatformDefs.h>`.
    const WHV_CAPABILITY_CODE_HYPERVISOR_PRESENT: u32 = 0;

    struct LoadedLibrary(HMODULE);

    impl Drop for LoadedLibrary {
        fn drop(&mut self) {
            // SAFETY: `self.0` is a valid module handle returned by `LoadLibraryExW`.
            unsafe {
                FreeLibrary(self.0);
            }
        }
    }

    // Load exclusively from System32 so a stale or untrusted DLL beside the executable cannot
    // shadow the OS hypervisor library, and the binary still starts when WHPX is absent.
    // SAFETY: `w!("WinHvPlatform.dll")` is a static NUL-terminated UTF-16 string; `hFile` must be null.
    let module = unsafe {
        LoadLibraryExW(w!("WinHvPlatform.dll"), std::ptr::null_mut(), LOAD_LIBRARY_SEARCH_SYSTEM32)
    };
    if module.is_null() {
        return WhpxProbe::NotInstalled;
    }
    let _lib = LoadedLibrary(module);

    // SAFETY: `module` is valid while `_lib` lives; symbol name is NUL-terminated ASCII.
    let Some(proc) = (unsafe { GetProcAddress(module, c"WHvGetCapability".as_ptr().cast()) })
    else {
        return WhpxProbe::MissingEntryPoint;
    };

    type WhvGetCapabilityFn = unsafe extern "system" fn(u32, *mut c_void, u32, *mut u32) -> i32;
    // SAFETY: `WHvGetCapability` has the documented Win32 ABI signature above.
    let get_capability: WhvGetCapabilityFn = unsafe { std::mem::transmute(proc) };

    let mut present: i32 = 0;
    let mut written: u32 = 0;
    // SAFETY: `present` (Win32 `BOOL`) and `written` are valid writable 4-byte out-buffers.
    let hr = unsafe {
        get_capability(
            WHV_CAPABILITY_CODE_HYPERVISOR_PRESENT,
            (&raw mut present).cast(),
            size_of::<i32>() as u32,
            &raw mut written,
        )
    };
    if hr < 0 {
        return WhpxProbe::ApiError(hr as u32);
    }
    if written >= size_of::<i32>() as u32 && present != 0 {
        WhpxProbe::Available
    } else {
        WhpxProbe::Inactive
    }
}
#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn recognises_qemu_executables() {
        assert!(is_qemu("qemu-system-x86_64.exe"));
        assert!(is_qemu("QEMU-System-X86_64.EXE"));
        assert!(is_qemu("qemu-system-x86_64"));
        assert!(!is_qemu("nactwin.exe"));
        assert!(!is_qemu("qemu-img"));
    }

    #[test]
    fn a_qemu_is_known_by_the_pid_file_on_its_command_line() {
        let cmdline = b"/usr/bin/qemu-system-x86_64\0-M\0q35\0-pidfile\0/run/a/qemu.pid\0";
        assert!(writes_pid_file(cmdline, "/run/a/qemu.pid"));
        assert!(!writes_pid_file(cmdline, "/run/b/qemu.pid"), "another machine's");
        assert!(!writes_pid_file(cmdline, "/run/a/qemu"), "a prefix");
        assert!(!writes_pid_file(b"/usr/bin/vim\0-pidfile\0/run/a/qemu.pid\0", "/run/a/qemu.pid"));
        assert!(!writes_pid_file(b"qemu-system-x86_64\0/run/a/qemu.pid\0", "/run/a/qemu.pid"));
        assert!(!writes_pid_file(b"", "/run/a/qemu.pid"));
    }

    #[test]
    fn a_qemu_is_known_by_the_pid_file_in_its_arguments() {
        let args = "/opt/bin/qemu-system-x86_64 -M q35 -pidfile /run/a b/qemu.pid -S";
        assert!(args_write_pid_file(args, "/run/a b/qemu.pid"));
        assert!(args_write_pid_file("qemu-system-x86_64 -pidfile /run/qemu.pid", "/run/qemu.pid"));
        assert!(!args_write_pid_file(args, "/run/a b/qemu"), "a prefix");
        assert!(!args_write_pid_file(args, "/run/b/qemu.pid"), "another machine's");
        assert!(!args_write_pid_file("vim -pidfile /run/qemu.pid", "/run/qemu.pid"));
    }

    #[test]
    fn a_process_started_after_the_pid_file_was_written_did_not_write_it() {
        let secs = std::time::Duration::from_secs;
        let written = SystemTime::UNIX_EPOCH + secs(1_000_000);
        assert!(started_before(written - secs(60), written));
        assert!(started_before(written + secs(1), written), "within the timestamps' slack");
        assert!(!started_before(written + secs(60), written));
    }

    #[test]
    fn filetimes_count_from_1601() {
        assert_eq!(from_filetime(116_444_736_000_000_000), SystemTime::UNIX_EPOCH);
        let second_later = from_filetime(116_444_736_010_000_000);
        assert_eq!(second_later, SystemTime::UNIX_EPOCH + std::time::Duration::from_secs(1));
    }

    #[test]
    fn leaves_other_programs_alone() {
        // This test process is not a QEMU, and was started before the file was "written".
        let pid_file = PidFile {
            pid: std::process::id(),
            path: "qemu.pid".into(),
            written: SystemTime::now(),
        };
        assert!(!kill_qemu(&pid_file).unwrap());
    }

    struct TempDir(std::path::PathBuf);

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn detects_missing_angle_dlls_beside_qemu_or_on_path() {
        let dir = TempDir(env::temp_dir().join(format!("nac-emu-os-test-{}", std::process::id())));
        let _ = std::fs::remove_dir_all(&dir.0);
        let qemu_dir = dir.0.join("qemu");
        let path_dir = dir.0.join("bin");
        std::fs::create_dir_all(&qemu_dir).unwrap();
        std::fs::create_dir_all(&path_dir).unwrap();

        assert_eq!(missing_angle_dlls(Some(&qemu_dir), None), ["libEGL.dll", "libGLESv2.dll"]);

        std::fs::write(qemu_dir.join("libEGL.dll"), b"").unwrap();
        assert_eq!(missing_angle_dlls(Some(&qemu_dir), None), ["libGLESv2.dll"]);

        std::fs::write(path_dir.join("libGLESv2.dll"), b"").unwrap();
        let path_env = env::join_paths([&path_dir]).unwrap();
        assert!(missing_angle_dlls(Some(&qemu_dir), Some(&path_env)).is_empty());
    }

    #[test]
    fn maps_whpx_probe_outcomes_and_setup_hints() {
        assert_eq!(map_whpx_probe(WhpxProbe::Available), Ok(crate::accel::HostAccel::Whpx));
        for (probe, snippet) in [
            (WhpxProbe::NotInstalled, "not installed"),
            (WhpxProbe::MissingEntryPoint, "WHvGetCapability"),
            (WhpxProbe::Inactive, "not active"),
            (WhpxProbe::ApiError(0x8007_0005), "0x80070005"),
        ] {
            let err = map_whpx_probe(probe).unwrap_err();
            assert!(err.reason.contains(snippet), "{err}");
            assert!(err.hint.as_deref().is_some_and(|h| h.contains("HypervisorPlatform")));
        }
    }

    #[test]
    fn hvf_needs_apple_silicon_hardware_support_and_a_recent_macos() {
        let check =
            |arch, supported, version: &str| check_hvf(arch, Ok(supported), Ok(version.to_owned()));
        for version in ["15.0", "26.5.1", "27"] {
            let accel = check("aarch64", true, version);
            assert_eq!(accel, Ok(crate::accel::HostAccel::Hvf), "{version}");
        }
        let old = check("aarch64", true, "14.7.1").unwrap_err();
        assert!(old.reason.contains("14.7.1 is too old"), "{old}");
        assert!(old.hint.is_some_and(|hint| hint.contains("macOS 15")));
        let without = check("aarch64", false, "27.3").unwrap_err();
        assert!(without.reason.contains("no hardware virtualization"), "{without}");
        let intel = check("x86_64", true, "26.5.1").unwrap_err();
        assert!(intel.reason.contains("needs a Mac with Apple silicon"), "{intel}");
    }

    #[test]
    fn what_macos_doesnt_tell_is_reported_as_that() {
        let denied = || io::Error::from(io::ErrorKind::PermissionDenied);
        let supported = check_hvf("aarch64", Err(denied()), Ok("27.3".into())).unwrap_err();
        assert!(supported.reason.starts_with("can't read whether"), "{supported}");
        let version = check_hvf("aarch64", Ok(true), Err(denied())).unwrap_err();
        assert!(version.reason.starts_with("can't read the version"), "{version}");
        let empty = check_hvf("aarch64", Ok(true), Ok(String::new())).unwrap_err();
        assert!(empty.reason.contains("no usable version"), "{empty}");
    }

    #[test]
    fn maps_linux_kvm_open_errors_to_actionable_hints() {
        let denied = map_kvm_open_error(&io::Error::new(io::ErrorKind::PermissionDenied, "denied"));
        assert!(denied.reason.contains("permission"));
        assert!(denied.hint.as_deref().is_some_and(|h| h.contains("usermod")));

        let missing = map_kvm_open_error(&io::Error::new(io::ErrorKind::NotFound, "not found"));
        assert!(missing.reason.contains("not available"));
        assert!(missing.hint.as_deref().is_some_and(|h| h.contains("kvm")));

        let enodev = map_kvm_open_error(&io::Error::from_raw_os_error(LINUX_ENODEV));
        assert_eq!(enodev.hint.as_deref(), Some(KVM_MISSING_HINT));

        let other = map_kvm_open_error(&io::Error::other("I/O error"));
        assert!(other.reason.contains("I/O error"));
        assert_eq!(other.hint, None);
    }
}
