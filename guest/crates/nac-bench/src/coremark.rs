//! Thin FFI bridge to the unmodified EEMBC CoreMark v1.02 archive (`libcoremark.a`).
//!
//! Only two C callbacks are exported to `core_portme.c`: monotonic microsecond timestamps and
//! log capture. Memory allocation (`malloc`/`free`) and multi-threading
//! (`pthread_create`/`pthread_join`) come directly from musl `libc.a`.

use crate::BenchRow;

/// Thread counts supported by the `MULTITHREAD=4` build in `coremark/core_portme.h`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u32)]
pub enum CoreMarkThreads {
    One = 1,
    Four = 4,
}

/// Returns whether this binary was linked against `libcoremark.a`.
pub const fn is_built() -> bool {
    cfg!(have_coremark)
}

/// Runs EEMBC CoreMark v1.02 (2K performance seeds, `Heap`, >= 10 s auto-calibrated) with
/// `threads` parallel contexts.
pub fn run_coremark(name: &'static str, threads: CoreMarkThreads, verbose: bool) -> BenchRow {
    #[cfg(have_coremark)]
    {
        imp::run(name, threads, verbose)
    }
    #[cfg(not(have_coremark))]
    {
        let _ = (threads, verbose);
        BenchRow {
            name,
            outcome: crate::BenchOutcome::Skipped {
                reason: "CoreMark not built (build with `make bench`)".into(),
            },
        }
    }
}

#[cfg(have_coremark)]
mod imp {
    use std::ffi::CString;
    use std::os::raw::{c_char, c_int};
    use std::ptr;
    use std::sync::{Mutex, OnceLock};
    use std::time::Instant;

    use super::CoreMarkThreads;
    use crate::stats::{
        CoreMarkParse, CoreMarkReport, parse_coremark_output, retry_iterations_for_rate,
    };
    use crate::{BenchOutcome, BenchRow};

    static EPOCH: OnceLock<Instant> = OnceLock::new();
    static CAPTURE: Mutex<String> = Mutex::new(String::new());

    unsafe extern "C" {
        static mut default_num_contexts: u32;
        fn coremark_main(argc: c_int, argv: *mut *mut c_char) -> c_int;
    }

    /// Monotonic microseconds since first call, used by `core_portme.c` (`start_time`/`stop_time`).
    #[unsafe(no_mangle)]
    pub extern "C" fn nac_coremark_now_us() -> u64 {
        let origin = EPOCH.get_or_init(Instant::now);
        u64::try_from(origin.elapsed().as_micros()).unwrap_or(u64::MAX)
    }

    /// Captures formatted output lines emitted by `core_portme.c`'s `ee_printf`.
    #[unsafe(no_mangle)]
    pub unsafe extern "C" fn nac_coremark_emit(ptr: *const c_char, len: usize) {
        if ptr.is_null() || len == 0 {
            return;
        }
        // SAFETY: `core_portme.c` passes a valid stack buffer of `len` initialized bytes.
        let bytes = unsafe { std::slice::from_raw_parts(ptr.cast::<u8>(), len) };
        if let Ok(mut buf) = CAPTURE.lock() {
            buf.push_str(&String::from_utf8_lossy(bytes));
        }
    }

    pub fn run(name: &'static str, threads: CoreMarkThreads, verbose: bool) -> BenchRow {
        let count = threads as u32;
        let outcome = match run_with_retry(name, count, verbose) {
            Ok(report) => report_to_outcome(report, count),
            Err(reason) => BenchOutcome::Failed { reason },
        };
        BenchRow { name, outcome }
    }

    fn run_with_retry(name: &str, threads: u32, verbose: bool) -> Result<CoreMarkReport, String> {
        match run_once(name, threads, 0, verbose)? {
            CoreMarkParse::Valid(report) => Ok(report),
            CoreMarkParse::TooShort { rate } => {
                let iters = retry_iterations_for_rate(rate, threads).ok_or_else(|| {
                    "CoreMark finished under 10s with invalid retry rate".to_owned()
                })?;
                match run_once(name, threads, iters, verbose)? {
                    CoreMarkParse::Valid(report) => Ok(report),
                    CoreMarkParse::TooShort { .. } => {
                        Err("CoreMark retry still finished under 10 seconds".into())
                    }
                }
            }
        }
    }

    fn run_once(
        name: &str,
        threads: u32,
        iterations: u32,
        verbose: bool,
    ) -> Result<CoreMarkParse, String> {
        if let Ok(mut buf) = CAPTURE.lock() {
            buf.clear();
        }
        // Standard EEMBC 2K performance run: seed1=0, seed2=0, seed3=0x66, iterations (0 = auto),
        // execs=7 (all algorithms), dummy=1, datasize=2000.
        let iter_str = iterations.to_string();
        let raw_args = ["coremark", "0", "0", "0x66", &iter_str, "7", "1", "2000"];
        let c_args: Vec<CString> = raw_args
            .iter()
            .map(|s| CString::new(*s).expect("static ASCII CoreMark argument"))
            .collect();
        let argc = c_args.len() as c_int;
        let mut ptrs: Vec<*mut c_char> = c_args.iter().map(|s| s.as_ptr().cast_mut()).collect();
        // ISO C guarantees `argv[argc] == NULL`.
        ptrs.push(ptr::null_mut());

        // SAFETY: `nac-bench` runs benchmarks sequentially on the main thread, so no concurrent
        // call accesses `default_num_contexts` or CoreMark's globals; `threads` comes from
        // `CoreMarkThreads` (1 or 4, within `core_portme.h`'s `MULTITHREAD=4` array bound); and
        // `ptrs` holds `argc` valid NUL-terminated strings followed by a null sentinel.
        unsafe {
            default_num_contexts = threads;
            let _ = coremark_main(argc, ptrs.as_mut_ptr());
        }

        let captured = CAPTURE
            .lock()
            .map(|buf| buf.clone())
            .map_err(|_| "capture buffer poisoned".to_owned())?;
        if verbose {
            eprintln!("--- raw {name} ---\n{captured}--- end {name} ---");
        }
        parse_coremark_output(&captured)
    }

    fn report_to_outcome(report: CoreMarkReport, threads: u32) -> BenchOutcome {
        let note = format!(
            "{threads}T {} 2K ({}; {})",
            report.memory_location,
            report.short_compiler_version(),
            report.compiler_flags
        );
        BenchOutcome::Measured {
            score: report.score,
            unit: "iter/s",
            time_s: report.time_s,
            count_key: "iters",
            count: report.iterations,
            note,
        }
    }
}
