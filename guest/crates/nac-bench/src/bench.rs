//! Safe Linux memory and system benchmark runners for `nac-bench`.
//!
//! All `unsafe` Linux FFI lives in [`crate::sys`]. Each benchmark self-calibrates against
//! `--duration` (default 1.0 s) via [`run_timed`] so measurements stay accurate across slow
//! full-system emulation (QEMU TCG), fast user-mode translation (`qemu-arm`) and real i.MX6
//! hardware.

use std::ffi::CString;
use std::fs::{self, File, OpenOptions};
use std::hint::black_box;
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::os::fd::AsRawFd;
use std::time::{Duration, Instant};

use crate::cli::{Options, TestId};
use crate::coremark::{self, CoreMarkThreads};
use crate::format::RunHeader;
use crate::stats::{Metric, build_chase_cycle, format_iec, measured};
use crate::sys::{
    self, AffinityGuard, AnonMapping, PipeRead, create_pipe, os_page_size, path_to_cstring,
    read_byte_raw, spawn_exec_child, spawn_pipe_echo_child, statfs_is_tmpfs, write_byte_raw,
};
use crate::{BenchOutcome, BenchRow};

/// Buffer size for sequential memory bandwidth and DRAM pointer-chase benchmarks (16 MiB, well
/// above Cortex-A9's 1 MiB L2 cache and QEMU's SoftTLB).
const LARGE_BUF_BYTES: usize = 16 * 1024 * 1024;

/// Buffer size for L1-resident pointer-chasing latency (16 KiB, fits Cortex-A9's 32 KiB L1D).
const L1_BUF_BYTES: usize = 16 * 1024;

/// Cache-line stride for pointer chasing (64 B: distinct lines on both Cortex-A9 and x86-64).
const CHASE_STRIDE_BYTES: usize = 64;
const CHASE_STRIDE_WORDS: usize = CHASE_STRIDE_BYTES / size_of::<u32>();

/// Size mapped, faulted, and unmapped per iteration of `sys_mmap_fault` (4 MiB).
const MMAP_CHUNK_BYTES: usize = 4 * 1024 * 1024;

/// Temporary file size and I/O block size for `sys_tmpfs_write` / `sys_tmpfs_read`.
const TMPFS_FILE_BYTES: usize = 16 * 1024 * 1024;
const TMPFS_BLOCK_BYTES: usize = 64 * 1024;

/// Collects architecture, online CPU count and kernel release via `uname(2)`.
pub fn collect_header() -> RunHeader {
    let (arch, kernel) = sys::uname_machine_release();
    let cpus = std::thread::available_parallelism().map(usize::from).unwrap_or(1);
    RunHeader { arch, cpus, kernel, coremark_built: coremark::is_built() }
}

/// Runs a single benchmark identified by `id`.
pub fn run_test(id: TestId, opts: &Options) -> BenchRow {
    match id {
        TestId::Coremark1t => coremark::run_coremark(id.name(), CoreMarkThreads::One, opts.verbose),
        TestId::Coremark4t => {
            coremark::run_coremark(id.name(), CoreMarkThreads::Four, opts.verbose)
        }
        TestId::MemBwRead => wrap(id.name(), || mem_bw_read(opts.duration)),
        TestId::MemBwCopy => wrap(id.name(), || mem_bw_copy(opts.duration)),
        TestId::MemLatL1 => wrap(id.name(), || mem_lat(L1_BUF_BYTES, opts.duration)),
        TestId::MemLatDram => wrap(id.name(), || mem_lat(LARGE_BUF_BYTES, opts.duration)),
        TestId::SysGetpid => wrap(id.name(), || sys_getpid(opts.duration)),
        TestId::SysCtxSwitch => wrap(id.name(), || sys_ctx_switch(opts.duration)),
        TestId::SysForkExec => wrap(id.name(), || sys_fork_exec(opts)),
        TestId::SysMmapFault => wrap(id.name(), || sys_mmap_fault(opts.duration)),
        TestId::SysTmpfsWrite => wrap(id.name(), || sys_tmpfs_write(opts)),
        TestId::SysTmpfsRead => wrap(id.name(), || sys_tmpfs_read(opts)),
    }
}

fn wrap(name: &'static str, f: impl FnOnce() -> Result<BenchOutcome, String>) -> BenchRow {
    let outcome = match f() {
        Ok(outcome) => outcome,
        Err(reason) => BenchOutcome::Failed { reason },
    };
    BenchRow { name, outcome }
}

/// Runs `step` repeatedly until `target` wall-clock time has elapsed, returning `(total_work,
/// elapsed)`. Every call to `step` returns the units of work (bytes, ops, hops) completed in that
/// batch.
fn run_timed(
    target: Duration,
    mut step: impl FnMut() -> Result<u64, String>,
) -> Result<(u64, Duration), String> {
    let mut total = 0u64;
    let start = Instant::now();
    loop {
        total += step()?;
        let elapsed = start.elapsed();
        if elapsed >= target {
            return Ok((total, elapsed));
        }
    }
}

/// Sequential 32-bit read bandwidth over a prefaulted buffer.
fn mem_bw_read(target: Duration) -> Result<BenchOutcome, String> {
    let mut buf = vec![0u32; LARGE_BUF_BYTES / size_of::<u32>()];
    for (i, slot) in buf.iter_mut().enumerate() {
        *slot = (i as u32).wrapping_mul(0x9e37_79b9) ^ 0xa5a5_5a5a;
    }

    let mut sink = 0u32;
    let (total_bytes, elapsed) = run_timed(target, || {
        // `black_box` on the slice prevents LTO LICM from hoisting the read loop.
        let slice = black_box(buf.as_slice());
        let (mut s0, mut s1, mut s2, mut s3) = (0u32, 0u32, 0u32, 0u32);
        for chunk in slice.as_chunks::<8>().0 {
            s0 = s0.wrapping_add(chunk[0]).wrapping_add(chunk[4]);
            s1 = s1.wrapping_add(chunk[1]).wrapping_add(chunk[5]);
            s2 = s2.wrapping_add(chunk[2]).wrapping_add(chunk[6]);
            s3 = s3.wrapping_add(chunk[3]).wrapping_add(chunk[7]);
        }
        sink = sink.wrapping_add(s0 ^ s1 ^ s2 ^ s3);
        Ok(LARGE_BUF_BYTES as u64)
    })?;
    black_box(sink);

    measured(
        Metric::MbPerS,
        "bytes",
        total_bytes,
        elapsed,
        format!("buf={} seq-read", format_iec(LARGE_BUF_BYTES)),
    )
}

/// STREAM Copy bandwidth (`2 * bytes_copied / s`) between two prefaulted buffers.
fn mem_bw_copy(target: Duration) -> Result<BenchOutcome, String> {
    let mut src = vec![0u8; LARGE_BUF_BYTES];
    let mut dst = vec![0u8; LARGE_BUF_BYTES];
    for (i, byte) in src.iter_mut().enumerate() {
        *byte = (i as u8).wrapping_mul(31).wrapping_add(7);
    }
    dst.fill(0x55);

    // STREAM Copy counts both the read of `src` and the write of `dst`.
    let traffic_per_pass = (LARGE_BUF_BYTES as u64) * 2;
    let (total_bytes, elapsed) = run_timed(target, || {
        let s = black_box(src.as_slice());
        let d = black_box(dst.as_mut_slice());
        d.copy_from_slice(s);
        black_box(d);
        Ok(traffic_per_pass)
    })?;

    measured(
        Metric::MbPerS,
        "bytes",
        total_bytes,
        elapsed,
        format!("buf={} STREAM-copy(2x)", format_iec(LARGE_BUF_BYTES)),
    )
}

/// Random pointer-chasing latency over a Sattolo single-cycle cache-line ring.
fn mem_lat(buf_bytes: usize, target: Duration) -> Result<BenchOutcome, String> {
    let nodes = buf_bytes / CHASE_STRIDE_BYTES;
    let table = build_chase_cycle(nodes, CHASE_STRIDE_WORDS, 0x5eed_cafe_1234_5678)?;

    // Warm up one full cycle so pages are faulted in before timing.
    let mut idx = 0usize;
    for _ in 0..nodes {
        idx = table[idx] as usize;
    }

    let batch_hops: u64 = 65_536;
    let (total_hops, elapsed) = run_timed(target, || {
        let ring = black_box(table.as_slice());
        let mut cur = idx;
        for _ in 0..(batch_hops / 8) {
            cur = ring[cur] as usize;
            cur = ring[cur] as usize;
            cur = ring[cur] as usize;
            cur = ring[cur] as usize;
            cur = ring[cur] as usize;
            cur = ring[cur] as usize;
            cur = ring[cur] as usize;
            cur = ring[cur] as usize;
        }
        idx = cur;
        Ok(batch_hops)
    })?;
    black_box(idx);

    measured(
        Metric::NsPerOp,
        "hops",
        total_hops,
        elapsed,
        format!("buf={} stride={}", format_iec(buf_bytes), format_iec(CHASE_STRIDE_BYTES)),
    )
}

/// Raw `SYS_getpid` syscall latency (bypasses any libc PID caching).
fn sys_getpid(target: Duration) -> Result<BenchOutcome, String> {
    let batch: u64 = 16_384;
    let mut acc = 0isize;
    let (total, elapsed) = run_timed(target, || {
        for _ in 0..batch {
            acc = acc.wrapping_add(sys::raw_getpid());
        }
        Ok(batch)
    })?;
    black_box(acc);

    measured(Metric::NsPerOp, "iters", total, elapsed, "raw SYS_getpid")
}

/// Two-process 1-byte pipe ping-pong context-switch latency (pinned to CPU 0 when permitted).
fn sys_ctx_switch(target: Duration) -> Result<BenchOutcome, String> {
    let (p2c_r, p2c_w) = create_pipe()?;
    let (c2p_r, c2p_w) = create_pipe()?;

    // Flush stdout before fork so buffered lines are never duplicated in the child.
    let _ = io::stdout().flush();

    // Pin to CPU 0 before fork so the child inherits the same affinity automatically.
    let affinity_guard = AffinityGuard::pin_cpu0();
    let pinned = affinity_guard.is_pinned();
    let child = spawn_pipe_echo_child(&p2c_r, &p2c_w, &c2p_r, &c2p_w)?;
    drop(p2c_r);
    drop(c2p_w);

    let write_fd = p2c_w.as_raw_fd();
    let read_fd = c2p_r.as_raw_fd();

    // Warm up one round-trip to ensure child is scheduled and pipes are live.
    let mut byte = 0x42u8;
    ping_pong_once(write_fd, read_fd, &mut byte)?;

    let batch_trips: u64 = 256;
    let (total_switches, elapsed) = run_timed(target, || {
        for _ in 0..batch_trips {
            ping_pong_once(write_fd, read_fd, &mut byte)?;
        }
        // One parent->child->parent round-trip performs two context switches.
        Ok(batch_trips * 2)
    })?;

    // Close write end so child observes EOF and exits cleanly before reaping.
    drop(p2c_w);
    drop(c2p_r);
    match child.wait("sys_ctx_switch child")? {
        0 => {}
        code => return Err(format!("sys_ctx_switch child exited with {code}")),
    }

    let pin_note = if pinned { "pinned=cpu0" } else { "unpinned" };
    measured(
        Metric::UsPerOp,
        "iters",
        total_switches,
        elapsed,
        format!("2-proc pipe ping-pong {pin_note}"),
    )
}

fn ping_pong_once(
    write_fd: libc::c_int,
    read_fd: libc::c_int,
    byte: &mut u8,
) -> Result<(), String> {
    let wrc = write_byte_raw(write_fd, *byte);
    if wrc != 0 {
        return Err(format!("pipe write failed: {}", io::Error::from_raw_os_error(wrc)));
    }
    match read_byte_raw(read_fd, byte) {
        PipeRead::Byte => Ok(()),
        PipeRead::Eof => Err("context-switch child exited unexpectedly".into()),
        PipeRead::Err(errno) => {
            Err(format!("pipe read failed: {}", io::Error::from_raw_os_error(errno)))
        }
    }
}

/// `fork` + `execve` + `waitpid` of a fast-exit `--noop` self-exec child (or wrapped child).
fn sys_fork_exec(opts: &Options) -> Result<BenchOutcome, String> {
    let (program, argv, note) = build_exec_command(opts)?;

    // Flush stdout once before forking; nothing prints inside the timed loop.
    let _ = io::stdout().flush();

    // Verify one child succeeds before timing so ENOEXEC or bad paths fail immediately.
    run_exec_once(&program, &argv)?;

    let (total, elapsed) = run_timed(opts.duration, || {
        run_exec_once(&program, &argv)?;
        Ok(1)
    })?;

    measured(Metric::MsPerOp, "iters", total, elapsed, note)
}

fn run_exec_once(program: &CString, argv: &[CString]) -> Result<(), String> {
    match spawn_exec_child(program, argv)?.wait("sys_fork_exec child")? {
        0 => Ok(()),
        126 => Err(
            "sys_fork_exec child failed with ENOEXEC (try --exec-wrapper under qemu-arm without \
             binfmt_misc)"
                .into(),
        ),
        code => Err(format!("sys_fork_exec child exited with status {code}")),
    }
}

fn build_exec_command(opts: &Options) -> Result<(CString, Vec<CString>, String), String> {
    let noop = CString::new("--noop").expect("static ASCII");
    if let Some((first, rest)) = opts.exec_wrapper.split_first() {
        let self_path = fs::read_link("/proc/self/exe")
            .map_err(|err| format!("readlink /proc/self/exe failed: {err}"))?;
        let prog = CString::new(first.as_bytes())
            .map_err(|_| format!("NUL byte in --exec-wrapper {first:?}"))?;
        let mut argv = vec![prog.clone()];
        for extra in rest {
            argv.push(
                CString::new(extra.as_bytes())
                    .map_err(|_| format!("NUL byte in --exec-wrapper {extra:?}"))?,
            );
        }
        argv.push(path_to_cstring(&self_path)?);
        argv.push(noop);
        let note = format!("fork+exec {first} <self> --noop");
        Ok((prog, argv, note))
    } else {
        let prog = CString::new("/proc/self/exe").expect("static ASCII");
        let argv = vec![prog.clone(), noop];
        Ok((prog, argv, "fork+exec /proc/self/exe --noop".into()))
    }
}

/// Anonymous `mmap` + touch every page + `munmap` (TLB flush).
fn sys_mmap_fault(target: Duration) -> Result<BenchOutcome, String> {
    let page_bytes = os_page_size(MMAP_CHUNK_BYTES);
    let pages_per_chunk = (MMAP_CHUNK_BYTES / page_bytes) as u64;
    let (total_pages, elapsed) = run_timed(target, || {
        let mut mapping = AnonMapping::new(MMAP_CHUNK_BYTES)?;
        mapping.touch_pages(page_bytes);
        mapping.unmap()?;
        Ok(pages_per_chunk)
    })?;

    measured(
        Metric::UsPerOp,
        "iters",
        total_pages,
        elapsed,
        format!("{} anon mmap+touch+munmap", format_iec(MMAP_CHUNK_BYTES)),
    )
}

/// Sequential writes of an unlinked scratch file in tmpfs.
fn sys_tmpfs_write(opts: &Options) -> Result<BenchOutcome, String> {
    let (mut file, fs_label) = open_tmpfs_scratch(opts, "write")?;
    let block = vec![0x5au8; TMPFS_BLOCK_BYTES];
    let blocks_per_pass = TMPFS_FILE_BYTES / TMPFS_BLOCK_BYTES;

    let (total_bytes, elapsed) = run_timed(opts.duration, || {
        file.seek(SeekFrom::Start(0)).map_err(|err| format!("seek failed: {err}"))?;
        for _ in 0..blocks_per_pass {
            file.write_all(&block).map_err(|err| format!("tmpfs write failed: {err}"))?;
        }
        Ok(TMPFS_FILE_BYTES as u64)
    })?;

    measured(
        Metric::MbPerS,
        "bytes",
        total_bytes,
        elapsed,
        format!(
            "file={} blk={} fs={fs_label}",
            format_iec(TMPFS_FILE_BYTES),
            format_iec(TMPFS_BLOCK_BYTES)
        ),
    )
}

/// Sequential reads of an unlinked scratch file in tmpfs.
fn sys_tmpfs_read(opts: &Options) -> Result<BenchOutcome, String> {
    let (mut file, fs_label) = open_tmpfs_scratch(opts, "read")?;
    let blocks_per_pass = TMPFS_FILE_BYTES / TMPFS_BLOCK_BYTES;
    let init_block = vec![0xa5u8; TMPFS_BLOCK_BYTES];
    for _ in 0..blocks_per_pass {
        file.write_all(&init_block).map_err(|err| format!("tmpfs seed write failed: {err}"))?;
    }

    let mut buf = vec![0u8; TMPFS_BLOCK_BYTES];
    let mut checksum = 0u64;
    let (total_bytes, elapsed) = run_timed(opts.duration, || {
        file.seek(SeekFrom::Start(0)).map_err(|err| format!("seek failed: {err}"))?;
        for _ in 0..blocks_per_pass {
            file.read_exact(&mut buf).map_err(|err| format!("tmpfs read failed: {err}"))?;
            checksum = checksum.wrapping_add(u64::from(buf[0]));
        }
        Ok(TMPFS_FILE_BYTES as u64)
    })?;
    black_box(checksum);

    measured(
        Metric::MbPerS,
        "bytes",
        total_bytes,
        elapsed,
        format!(
            "file={} blk={} fs={fs_label}",
            format_iec(TMPFS_FILE_BYTES),
            format_iec(TMPFS_BLOCK_BYTES)
        ),
    )
}

/// Verifies `--tmp-dir` is tmpfs (unless `--allow-non-tmpfs`), creates an exclusive scratch file
/// without following symlinks, and immediately unlinks it so the kernel reclaims its space on
/// close, abort, `SIGINT` or `SIGKILL`.
fn open_tmpfs_scratch(opts: &Options, tag: &str) -> Result<(File, &'static str), String> {
    let (is_tmpfs, f_type) = statfs_is_tmpfs(&opts.tmp_dir)?;
    let fs_label = if is_tmpfs {
        "tmpfs"
    } else if opts.allow_non_tmpfs {
        "non-tmpfs"
    } else {
        return Err(format!(
            "{} is not tmpfs (f_type=0x{f_type:x}); refusing to write (pass --tmp-dir on tmpfs \
             or --allow-non-tmpfs)",
            opts.tmp_dir.display(),
        ));
    };

    let pid = std::process::id();
    for attempt in 0..16u32 {
        let path = opts.tmp_dir.join(format!("nac-bench-{tag}-{pid}-{attempt}.tmp"));
        match OpenOptions::new().create_new(true).read(true).write(true).open(&path) {
            Ok(file) => {
                let _ = fs::remove_file(&path);
                return Ok((file, fs_label));
            }
            Err(err) if err.kind() == io::ErrorKind::AlreadyExists => continue,
            Err(err) => return Err(format!("create {} failed: {err}", path.display())),
        }
    }
    Err(format!("could not create unique scratch file in {}", opts.tmp_dir.display()))
}
