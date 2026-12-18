//! Kernel command-line policy parsed by `soft-gpu`.
//!
//! Kept in sync with `KERNEL_ARG_VIRGL` in `crates/nac-emu/src/gpu.rs`.

/// Prefix of the kernel parameter controlling the guest's Mesa driver.
const GPU_ARG_PREFIX: &[u8] = b"nac.gpu=";

/// Whether `/proc/cmdline` enables host-GPU (`virgl`) rendering.
///
/// Inspects the last `nac.gpu=` token so user-appended kernel arguments override the host's
/// default. Works on raw bytes so unrelated non-UTF-8 arguments never disable `virgl`.
pub fn hardware_gpu_enabled(cmdline: &[u8]) -> bool {
    cmdline
        .split(u8::is_ascii_whitespace)
        .filter_map(|arg| arg.strip_prefix(GPU_ARG_PREFIX))
        .next_back()
        == Some(b"virgl")
}

#[cfg(test)]
mod tests {
    use super::hardware_gpu_enabled;

    #[test]
    fn enables_virgl_only_when_the_last_nac_gpu_arg_is_virgl() {
        assert!(hardware_gpu_enabled(b"console=ttyAMA0 nac.gpu=virgl\n"));
        assert!(!hardware_gpu_enabled(b"console=ttyAMA0\n"));
        assert!(!hardware_gpu_enabled(b""));
        assert!(!hardware_gpu_enabled(b"console=ttyAMA0 nac.gpu=virgl nac.gpu=software\n"));
        assert!(hardware_gpu_enabled(b"console=ttyAMA0 nac.gpu=software nac.gpu=virgl\t"));
        assert!(!hardware_gpu_enabled(b"foo.nac.gpu=virgl"));
        assert!(hardware_gpu_enabled(b"bad=\xff\xfe nac.gpu=virgl"));
        assert!(!hardware_gpu_enabled(b"nac.gpu=virgl bad=\xff nac.gpu=0"));
    }
}
