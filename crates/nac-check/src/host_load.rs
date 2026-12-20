//! Host load sampler: counts running `qemu-system-x86_64` processes and estimates overall host
//! CPU utilisation without spawning external commands.
//!
//! Because emulation speed can depend on host contention (e.g. other emulators running
//! concurrently), the lifecycle report records these readings alongside every start.

use crate::verdict::HostLoad;

/// Cumulative host CPU counters `(idle, total)` in platform-native ticks.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct CpuTicks {
    idle: u64,
    total: u64,
}

/// Stateful host load sampler that computes CPU utilisation across consecutive polls.
pub struct HostLoadSampler {
    logical_cpus: usize,
    previous: Option<CpuTicks>,
}

impl Default for HostLoadSampler {
    fn default() -> Self {
        Self::new()
    }
}

impl HostLoadSampler {
    /// Creates a sampler primed with an initial CPU tick reading.
    pub fn new() -> Self {
        let logical_cpus = std::thread::available_parallelism().map(usize::from).unwrap_or(1);
        let previous = read_cpu_ticks();
        Self { logical_cpus, previous }
    }

    /// Samples current `qemu-system-x86_64` process count and host CPU percentage since the last
    /// call.
    pub fn sample(&mut self) -> HostLoad {
        let current = read_cpu_ticks();
        let cpu_percent = match (self.previous, current) {
            (Some(prev), Some(curr)) => cpu_percent_delta(prev, curr),
            _ => None,
        };
        if current.is_some() {
            self.previous = current;
        }
        HostLoad {
            qemu_processes: count_qemu_processes(),
            logical_cpus: self.logical_cpus,
            cpu_percent,
        }
    }
}

/// Pure CPU percentage calculation from two cumulative `(idle, total)` counter snapshots.
fn cpu_percent_delta(prev: CpuTicks, curr: CpuTicks) -> Option<f64> {
    let total = curr.total.checked_sub(prev.total)?;
    if total == 0 {
        return None;
    }
    let idle = curr.idle.saturating_sub(prev.idle).min(total);
    let busy = total - idle;
    let pct = (busy as f64 / total as f64) * 100.0;
    pct.is_finite().then_some(pct.clamp(0.0, 100.0))
}

/// Whether an executable name refers to `qemu-system-x86_64` (case-insensitive, with or without
/// `.exe`).
#[cfg(any(windows, target_os = "linux", test))]
fn is_qemu_system_x86_64(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    lower == "qemu-system-x86_64" || lower == "qemu-system-x86_64.exe"
}

/// Extracts the executable basename from Linux `/proc/<pid>/cmdline` (NUL-separated argv).
///
/// `/proc/<pid>/comm` is truncated by the kernel to 15 bytes (`TASK_COMM_LEN - 1`), which cuts
/// `"qemu-system-x86_64"` to `"qemu-system-x86"`, so Linux process matching reads `cmdline`
/// instead.
#[cfg(any(target_os = "linux", test))]
fn parse_proc_cmdline_exe(cmdline: &[u8]) -> Option<&str> {
    let argv0 = cmdline.split(|&b| b == 0).next()?;
    let path = std::str::from_utf8(argv0).ok()?;
    let base = path.rsplit('/').next().unwrap_or(path);
    (!base.is_empty()).then_some(base)
}

/// Parses the aggregate `cpu ...` line of Linux `/proc/stat` into [`CpuTicks`].
#[cfg(any(target_os = "linux", test))]
fn parse_proc_stat(text: &str) -> Option<CpuTicks> {
    let first = text.lines().next()?;
    let mut fields = first.split_ascii_whitespace();
    if fields.next()? != "cpu" {
        return None;
    }
    let mut values = Vec::new();
    for field in fields {
        values.push(field.parse::<u64>().ok()?);
    }
    if values.len() < 4 {
        return None;
    }
    // Fields: user, nice, system, idle, [iowait, irq, softirq, steal, ...].
    let idle = values[3].saturating_add(values.get(4).copied().unwrap_or(0));
    let total: u64 = values.iter().copied().fold(0u64, u64::saturating_add);
    Some(CpuTicks { idle, total })
}

#[cfg(windows)]
fn read_cpu_ticks() -> Option<CpuTicks> {
    use windows_sys::Win32::Foundation::FILETIME;
    use windows_sys::Win32::System::Threading::GetSystemTimes;

    let [mut idle, mut kernel, mut user] = [FILETIME::default(); 3];
    // SAFETY: All three out-pointers refer to valid, writable FILETIME structs.
    let ok = unsafe { GetSystemTimes(&mut idle, &mut kernel, &mut user) };
    if ok == 0 {
        return None;
    }
    let to_u64 = |ft: FILETIME| (u64::from(ft.dwHighDateTime) << 32) | u64::from(ft.dwLowDateTime);
    let idle_ticks = to_u64(idle);
    // On Windows `kernel` already includes `idle`, so total = kernel + user.
    let total_ticks = to_u64(kernel).saturating_add(to_u64(user));
    Some(CpuTicks { idle: idle_ticks, total: total_ticks })
}

#[cfg(windows)]
fn count_qemu_processes() -> usize {
    use std::os::windows::io::{FromRawHandle, OwnedHandle};

    use windows_sys::Win32::Foundation::INVALID_HANDLE_VALUE;
    use windows_sys::Win32::System::Diagnostics::ToolHelp::{
        CreateToolhelp32Snapshot, PROCESSENTRY32W, Process32FirstW, Process32NextW,
        TH32CS_SNAPPROCESS,
    };

    // SAFETY: Plain integer flags; invalid handle is checked before wrapping.
    let snap = unsafe { CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) };
    if snap == INVALID_HANDLE_VALUE || snap.is_null() {
        return 0;
    }
    // SAFETY: `snap` is a valid snapshot handle owned exclusively by this scope.
    let _guard = unsafe { OwnedHandle::from_raw_handle(snap) };
    let mut entry =
        PROCESSENTRY32W { dwSize: size_of::<PROCESSENTRY32W>() as u32, ..Default::default() };
    let mut count = 0usize;
    // SAFETY: `snap` is valid and `entry.dwSize` is initialised to the struct size.
    let mut has_entry = unsafe { Process32FirstW(snap, &mut entry) } != 0;
    while has_entry {
        let len = entry.szExeFile.iter().position(|&c| c == 0).unwrap_or(entry.szExeFile.len());
        let name = String::from_utf16_lossy(&entry.szExeFile[..len]);
        if is_qemu_system_x86_64(&name) {
            count += 1;
        }
        // SAFETY: `snap` is valid and `entry` remains initialised.
        has_entry = unsafe { Process32NextW(snap, &mut entry) } != 0;
    }
    count
}

#[cfg(target_os = "linux")]
fn read_cpu_ticks() -> Option<CpuTicks> {
    let text = std::fs::read_to_string("/proc/stat").ok()?;
    parse_proc_stat(&text)
}

#[cfg(target_os = "linux")]
fn count_qemu_processes() -> usize {
    let Ok(entries) = std::fs::read_dir("/proc") else {
        return 0;
    };
    let mut count = 0usize;
    for entry in entries.flatten() {
        let name = entry.file_name();
        if !name.to_string_lossy().bytes().all(|b| b.is_ascii_digit()) {
            continue;
        }
        if let Ok(cmdline) = std::fs::read(entry.path().join("cmdline"))
            && let Some(exe) = parse_proc_cmdline_exe(&cmdline)
            && is_qemu_system_x86_64(exe)
        {
            count += 1;
        }
    }
    count
}

#[cfg(not(any(windows, target_os = "linux")))]
fn read_cpu_ticks() -> Option<CpuTicks> {
    None
}

#[cfg(not(any(windows, target_os = "linux")))]
fn count_qemu_processes() -> usize {
    0
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn computes_cpu_percent_from_tick_deltas() {
        let a = CpuTicks { idle: 100, total: 200 };
        let b = CpuTicks { idle: 125, total: 300 };
        let pct = cpu_percent_delta(a, b).unwrap();
        assert!((pct - 75.0).abs() < 1e-6, "{pct}");
        assert_eq!(cpu_percent_delta(b, b), None, "zero delta");
        assert_eq!(cpu_percent_delta(b, a), None, "counter went backwards");
    }

    #[test]
    fn parses_linux_proc_stat_and_rejects_malformed() {
        let stat = "cpu  100 10 50 300 40 0 0 0 0 0\ncpu0 50 5 25 150 20 0 0 0 0 0\n";
        assert_eq!(parse_proc_stat(stat), Some(CpuTicks { idle: 340, total: 500 }));
        assert_eq!(parse_proc_stat("not-cpu 1 2 3 4\n"), None);
        assert_eq!(parse_proc_stat("cpu 1 2\n"), None);
        assert_eq!(parse_proc_stat(""), None);
    }

    #[test]
    fn extracts_executable_basename_from_linux_proc_cmdline() {
        assert_eq!(
            parse_proc_cmdline_exe(b"/usr/bin/qemu-system-x86_64\0-M\0q35\0"),
            Some("qemu-system-x86_64")
        );
        assert_eq!(parse_proc_cmdline_exe(b"qemu-system-x86_64\0"), Some("qemu-system-x86_64"));
        assert_eq!(parse_proc_cmdline_exe(b"/usr/bin/qemu-system-arm\0"), Some("qemu-system-arm"));
        assert_eq!(parse_proc_cmdline_exe(b""), None);
        assert_eq!(parse_proc_cmdline_exe(b"\0-M\0q35\0"), None);
        assert!(
            parse_proc_cmdline_exe(b"/usr/bin/qemu-system-x86_64\0-M\0q35\0")
                .is_some_and(is_qemu_system_x86_64)
        );
    }

    #[test]
    fn matches_only_qemu_system_x86_64_executables() {
        assert!(is_qemu_system_x86_64("qemu-system-x86_64"));
        assert!(is_qemu_system_x86_64("qemu-system-x86_64.exe"));
        assert!(is_qemu_system_x86_64("QEMU-SYSTEM-X86_64.EXE"));
        assert!(!is_qemu_system_x86_64("qemu-system-arm.exe"));
        assert!(!is_qemu_system_x86_64("qemu-img.exe"));
    }
}
