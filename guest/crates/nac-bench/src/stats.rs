//! Pure calculation helpers, pointer-chasing cycle generation, and EEMBC CoreMark log parsing.

use std::time::Duration;

use crate::BenchOutcome;

/// Minimum elapsed time (seconds) required by EEMBC CoreMark reporting rules.
pub const COREMARK_MIN_SECS: f64 = 10.0;

/// Throughput or latency unit with its conversion from `(total_work, elapsed)`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Metric {
    /// Decimal megabytes per second (`10^6` B/s, matching STREAM).
    MbPerS,
    /// Nanoseconds per operation.
    NsPerOp,
    /// Microseconds per operation.
    UsPerOp,
    /// Milliseconds per operation.
    MsPerOp,
}

impl Metric {
    /// Display unit label printed in `unit=...`.
    pub const fn unit(self) -> &'static str {
        match self {
            Metric::MbPerS => "MB/s",
            Metric::NsPerOp => "ns/op",
            Metric::UsPerOp => "us/op",
            Metric::MsPerOp => "ms/op",
        }
    }

    /// Computes the score in [`Self::unit`] from total work and positive finite `elapsed` time.
    pub fn compute(self, total: u64, elapsed: Duration) -> Result<f64, String> {
        let secs = elapsed.as_secs_f64();
        if !secs.is_finite() || secs <= 0.0 {
            return Err("elapsed time must be positive and finite".into());
        }
        if !matches!(self, Metric::MbPerS) && total == 0 {
            return Err("operation count must be positive".into());
        }
        Ok(match self {
            Metric::MbPerS => (total as f64) / 1e6 / secs,
            Metric::NsPerOp => (secs * 1e9) / (total as f64),
            Metric::UsPerOp => (secs * 1e6) / (total as f64),
            Metric::MsPerOp => (secs * 1e3) / (total as f64),
        })
    }
}

/// Builds a [`BenchOutcome::Measured`] from a [`Metric`], work total, and elapsed duration.
pub fn measured(
    metric: Metric,
    count_key: &'static str,
    total: u64,
    elapsed: Duration,
    note: impl Into<String>,
) -> Result<BenchOutcome, String> {
    Ok(BenchOutcome::Measured {
        score: metric.compute(total, elapsed)?,
        unit: metric.unit(),
        time_s: elapsed.as_secs_f64(),
        count_key,
        count: total,
        note: note.into(),
    })
}

/// Formats an exact power-of-two byte size using IEC suffixes (`MiB`, `KiB`, `B`).
pub fn format_iec(bytes: usize) -> String {
    const MIB: usize = 1024 * 1024;
    const KIB: usize = 1024;
    if bytes >= MIB && bytes.is_multiple_of(MIB) {
        format!("{}MiB", bytes / MIB)
    } else if bytes >= KIB && bytes.is_multiple_of(KIB) {
        format!("{}KiB", bytes / KIB)
    } else {
        format!("{bytes}B")
    }
}

/// Builds a deterministic single-cycle pointer-chasing table using Sattolo's algorithm.
///
/// The returned vector has `nodes * stride_words` `u32` elements. Slot `i * stride_words` stores
/// the word index `next_node * stride_words` of the next node in the cycle, visiting every one of
/// the `nodes` cache-line slots exactly once before returning to `0`.
pub fn build_chase_cycle(nodes: usize, stride_words: usize, seed: u64) -> Result<Vec<u32>, String> {
    if nodes < 2 {
        return Err("pointer-chase cycle requires at least two nodes".into());
    }
    if stride_words == 0 {
        return Err("stride_words must be positive".into());
    }
    let total_words =
        nodes.checked_mul(stride_words).ok_or_else(|| "buffer size overflow".to_owned())?;
    if u32::try_from(total_words).is_err() {
        return Err("chase index exceeds u32".into());
    }

    // Sattolo's shuffle produces a uniform cyclic permutation of length `nodes`.
    let mut order: Vec<usize> = (0..nodes).collect();
    let mut state = if seed == 0 { 0x9e37_79b9_7f4a_7c15 } else { seed };
    for i in (1..nodes).rev() {
        state = splitmix64(state);
        let j = (state as usize) % i;
        order.swap(i, j);
    }

    let mut table = vec![0u32; total_words];
    for (idx, &next_node) in order.iter().enumerate() {
        table[idx * stride_words] = (next_node * stride_words) as u32;
    }
    Ok(table)
}

/// SplitMix64 step for deterministic, dependency-free PRNG.
fn splitmix64(mut x: u64) -> u64 {
    x = x.wrapping_add(0x9e37_79b9_7f4a_7c15);
    x = (x ^ (x >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
    x = (x ^ (x >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
    x ^ (x >> 31)
}

/// Validated summary parsed from unmodified EEMBC CoreMark `core_main.c` stdout.
#[derive(Debug, Clone, PartialEq)]
pub struct CoreMarkReport {
    /// Iterations per second (`CoreMark 1.0` / `Iterations/Sec`).
    pub score: f64,
    /// Total benchmark duration in seconds (must be >= 10.0 for a valid run).
    pub time_s: f64,
    /// Total iterations across all contexts (`default_num_contexts * iterations`).
    pub iterations: u64,
    /// Compiler version string reported by CoreMark.
    pub compiler_version: String,
    /// Compiler flags string reported by CoreMark.
    pub compiler_flags: String,
    /// Memory location reported by CoreMark (e.g. `Heap`).
    pub memory_location: String,
}

impl CoreMarkReport {
    /// Compact compiler label (drops parenthetical distro/URL build suffixes) for single-line notes.
    pub fn short_compiler_version(&self) -> &str {
        self.compiler_version.split(" (").next().unwrap_or(&self.compiler_version).trim()
    }
}

/// Result of parsing captured EEMBC CoreMark output.
#[derive(Debug, Clone, PartialEq)]
pub enum CoreMarkParse {
    /// Run satisfied CRC validation and the 10-second EEMBC minimum.
    Valid(CoreMarkReport),
    /// Run had no CRC/runtime errors and failed solely because elapsed time was under 10 seconds.
    TooShort { rate: f64 },
}

/// Parses and validates output captured from EEMBC CoreMark's `ee_printf`.
pub fn parse_coremark_output(output: &str) -> Result<CoreMarkParse, String> {
    let mut validated = false;
    let mut too_short_error = false;
    let mut other_error = false;
    let mut score: Option<f64> = None;
    let mut time_s: Option<f64> = None;
    let mut iterations: Option<u64> = None;
    let mut compiler_version = String::new();
    let mut compiler_flags = String::new();
    let mut memory_location = String::new();

    for line in output.lines() {
        let trimmed = line.trim();
        if trimmed.starts_with("Correct operation validated.") {
            validated = true;
            continue;
        }
        if trimmed.contains("Must execute for at least 10 secs") {
            too_short_error = true;
            continue;
        }
        if trimmed.starts_with("Errors detected") {
            continue;
        }
        if trimmed.contains("ERROR!")
            || trimmed.starts_with("ERROR:")
            || trimmed.starts_with("Cannot validate operation")
        {
            other_error = true;
            continue;
        }
        let Some((key, raw_val)) = trimmed.split_once(':') else {
            continue;
        };
        let val = raw_val.trim();
        match key.trim() {
            "Iterations/Sec" => score = Some(parse_finite_f64(val)?),
            "Total time (secs)" => time_s = Some(parse_finite_f64(val)?),
            "Iterations" => {
                iterations = Some(
                    val.parse::<u64>()
                        .map_err(|_| format!("invalid CoreMark Iterations line: {trimmed:?}"))?,
                );
            }
            "Compiler version" => compiler_version = val.to_owned(),
            "Compiler flags" => compiler_flags = val.to_owned(),
            "Memory location" => memory_location = val.to_owned(),
            _ => {}
        }
    }

    if other_error {
        return Err("CoreMark output reported CRC or runtime errors".into());
    }
    let score = score.ok_or_else(|| "CoreMark output missing Iterations/Sec".to_owned())?;
    let time_s = time_s.ok_or_else(|| "CoreMark output missing Total time (secs)".to_owned())?;
    let iterations = iterations.ok_or_else(|| "CoreMark output missing Iterations".to_owned())?;
    if !score.is_finite() || score <= 0.0 {
        return Err(format!("non-positive or non-finite CoreMark score: {score}"));
    }
    if iterations == 0 {
        return Err("CoreMark reported zero iterations".into());
    }
    if too_short_error {
        return Ok(CoreMarkParse::TooShort { rate: score });
    }
    if time_s < COREMARK_MIN_SECS {
        return Err(format!("CoreMark duration {time_s:.3}s is below {COREMARK_MIN_SECS:.0}s"));
    }
    if !validated {
        return Err("CoreMark output missing validation confirmation".into());
    }

    Ok(CoreMarkParse::Valid(CoreMarkReport {
        score,
        time_s,
        iterations,
        compiler_version,
        compiler_flags,
        memory_location,
    }))
}

/// Computes a safe per-context iteration count targeting ~12.5 seconds for a CoreMark retry.
///
/// Respects both 32-bit C limits in unmodified CoreMark: `core_util.c:parseval` parses `argv[4]`
/// into signed `ee_s32` (`i32::MAX`) and `core_main.c` computes `default_num_contexts * iterations`
/// in 32-bit `ee_u32` (`u32::MAX / threads`).
pub fn retry_iterations_for_rate(rate: f64, threads: u32) -> Option<u32> {
    if threads == 0 || !rate.is_finite() || rate <= 0.0 {
        return None;
    }
    let max_per_ctx = (u32::MAX / threads).min(i32::MAX as u32);
    let max_k = max_per_ctx / 1000;
    if max_k == 0 {
        return None;
    }
    let desired = (rate / f64::from(threads) * 12.5).ceil();
    let desired_k = if desired >= f64::from(max_k) * 1000.0 {
        max_k
    } else {
        ((desired as u64).div_ceil(1000) as u32).clamp(1, max_k)
    };
    Some(desired_k * 1000)
}

fn parse_finite_f64(val: &str) -> Result<f64, String> {
    let parsed: f64 =
        val.parse().map_err(|_| format!("invalid floating-point CoreMark field: {val:?}"))?;
    if !parsed.is_finite() {
        return Err(format!("non-finite CoreMark field: {val:?}"));
    }
    Ok(parsed)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn metric_compute_and_format_iec_match_expected_units() {
        let mb_s = Metric::MbPerS.compute(100_000_000, Duration::from_secs(2)).unwrap();
        assert!((mb_s - 50.0).abs() < 1e-9);
        assert_eq!(Metric::MbPerS.unit(), "MB/s");

        let ns = Metric::NsPerOp.compute(1_000_000, Duration::from_millis(500)).unwrap();
        assert!((ns - 500.0).abs() < 1e-9);
        assert_eq!(Metric::NsPerOp.unit(), "ns/op");

        let us = Metric::UsPerOp.compute(100_000, Duration::from_secs(2)).unwrap();
        assert!((us - 20.0).abs() < 1e-9);
        assert_eq!(Metric::UsPerOp.unit(), "us/op");

        let ms = Metric::MsPerOp.compute(250, Duration::from_secs(1)).unwrap();
        assert!((ms - 4.0).abs() < 1e-9);
        assert_eq!(Metric::MsPerOp.unit(), "ms/op");

        assert!(Metric::MbPerS.compute(1024, Duration::ZERO).is_err());
        assert!(Metric::NsPerOp.compute(0, Duration::from_secs(1)).is_err());

        assert_eq!(format_iec(16 * 1024 * 1024), "16MiB");
        assert_eq!(format_iec(64 * 1024), "64KiB");
        assert_eq!(format_iec(64), "64B");
    }

    #[test]
    fn sattolo_cycle_visits_every_node_exactly_once_with_no_short_loops() {
        for (nodes, seed) in [(2, 0), (256, 0x1234_5678)] {
            let stride = 16;
            let table = build_chase_cycle(nodes, stride, seed).unwrap();
            assert_eq!(table.len(), nodes * stride);

            let mut visited = vec![false; nodes];
            let mut idx = 0usize;
            for step in 0..nodes {
                assert_eq!(idx % stride, 0);
                let node = idx / stride;
                assert!(!visited[node], "revisited node {node} at step {step}");
                visited[node] = true;
                let next = table[idx] as usize;
                assert_ne!(next, idx, "self-loop at node {node}");
                idx = next;
            }
            assert_eq!(idx, 0, "cycle did not return to start after {nodes} hops");
            assert!(visited.into_iter().all(|v| v));
        }
    }

    #[test]
    fn chase_cycle_rejects_degenerate_and_overflowing_parameters() {
        assert!(build_chase_cycle(0, 16, 1).is_err());
        assert!(build_chase_cycle(1, 16, 1).is_err());
        assert!(build_chase_cycle(16, 0, 1).is_err());
        assert!(build_chase_cycle(usize::MAX, 2, 1).is_err());
    }

    #[test]
    fn parses_valid_coremark_output_and_compacts_compiler_version() {
        let sample = "\
2K performance run parameters for coremark.
CoreMark Size    : 666
Total ticks      : 12345678
Total time (secs): 12.345678
Iterations/Sec   : 3240.123456
Iterations       : 40000
Compiler version : clang 23.1.4 (https://example.invalid/pkg 1234)
Compiler flags   : -O3 -mcpu=cortex-a9 -mfloat-abi=soft
Parallel PThreads : 4
Memory location  : Heap
seedcrc          : 0xe9f5
[0]crclist       : 0xe714
[0]crcmatrix     : 0x1fd7
[0]crcstate      : 0x8e3a
[0]crcfinal      : 0x5275
Correct operation validated. See README.md for run and reporting rules.
CoreMark 1.0 : 3240.123456 / clang 23.1.4 -O3 -mcpu=cortex-a9 -mfloat-abi=soft / Heap / 4:PThreads
";
        let CoreMarkParse::Valid(report) = parse_coremark_output(sample).unwrap() else {
            panic!("expected Valid");
        };
        assert!((report.score - 3240.123456).abs() < 1e-6);
        assert!((report.time_s - 12.345678).abs() < 1e-6);
        assert_eq!(report.iterations, 40_000);
        assert_eq!(report.short_compiler_version(), "clang 23.1.4");
        assert_eq!(report.compiler_flags, "-O3 -mcpu=cortex-a9 -mfloat-abi=soft");
        assert_eq!(report.memory_location, "Heap");
    }

    #[test]
    fn distinguishes_retryable_short_runs_from_hard_errors() {
        let short_ok = "\
Total time (secs): 7.121880
Iterations/Sec   : 8424.741782
ERROR! Must execute for at least 10 secs for a valid result!
Iterations       : 60000
Errors detected
";
        assert_eq!(
            parse_coremark_output(short_ok).unwrap(),
            CoreMarkParse::TooShort { rate: 8424.741782 }
        );

        for bad in [
            // Missing validation line.
            "Total time (secs): 12.0\nIterations/Sec : 1000.0\nIterations : 12000\n",
            // Short without the official 10s error.
            "Total time (secs): 9.5\nIterations/Sec : 1000.0\nIterations : 9500\nCorrect operation validated.\n",
            // CRC mismatch combined with short run must NOT retry.
            "[0]ERROR! list crc 0x0000 - should be 0xe714\nTotal time (secs): 7.0\nIterations/Sec : 1000.0\nERROR! Must execute for at least 10 secs\nIterations : 7000\nErrors detected\n",
            // check_data_types() error.
            "ERROR: ee_u32 is not a 32b datatype!\nTotal time (secs): 7.0\nIterations/Sec : 1000.0\nERROR! Must execute for at least 10 secs\nIterations : 7000\n",
            // pthread failure from core_portme.c.
            "ERROR! pthread_create failed\nTotal time (secs): 12.0\nIterations/Sec : 1000.0\nIterations : 12000\nCorrect operation validated.\n",
            // Zero iterations.
            "Total time (secs): 12.0\nIterations/Sec : 1000.0\nIterations : 0\nCorrect operation validated.\n",
            // Non-finite score.
            "Total time (secs): 12.0\nIterations/Sec : NaN\nIterations : 12000\nCorrect operation validated.\n",
        ] {
            assert!(parse_coremark_output(bad).is_err(), "expected error for {bad:?}");
        }
    }

    #[test]
    fn retry_iterations_caps_safely_within_32bit_coremark_limits() {
        assert_eq!(retry_iterations_for_rate(8424.741782, 1), Some(106_000));
        assert_eq!(retry_iterations_for_rate(8424.741782, 4), Some(27_000));
        assert_eq!(retry_iterations_for_rate(8424.741782, 0), None);
        assert_eq!(retry_iterations_for_rate(f64::NAN, 1), None);
        assert_eq!(retry_iterations_for_rate(-5.0, 1), None);

        let cap_1t = retry_iterations_for_rate(1e30, 1).unwrap();
        assert!(cap_1t <= i32::MAX as u32);
        assert_eq!(cap_1t % 1000, 0);

        let cap_4t = retry_iterations_for_rate(1e30, 4).unwrap();
        assert!(cap_4t <= u32::MAX / 4);
        assert_eq!(cap_4t % 1000, 0);
    }
}
