//! The guest's root shell on the virtio tool channel (`hvc0`, see [`crate::machine`]).
//!
//! Provides:
//! - [`sync_filesystems`]: best-effort `sync` used during [`crate::Machine::stop`];
//! - [`run_command`]: bounded marker-framed command execution (shared by `nac-check` and
//!   `nac-testbed`);
//! - [`put_file`]: atomic binary-safe file upload over `hvc0` via base64 decoding.

use std::io::{self, Read, Write};
use std::net::{SocketAddr, TcpStream};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::{Duration, Instant};

use nac_link::deadline::Deadline;
use nac_link::socket::{read_within, write_within};

/// Printed by the guest once `sync` has returned. It is typed with quotes inside, so a shell
/// that echoes its input doesn't show it before the command has run.
const SYNCED: &[u8] = b"nac-emu-synced";
const SYNC_COMMAND: &[u8] = b"\x03\nsync; echo nac-emu''-synced\n";

/// Maximum bytes accepted while preparing or running a single guest shell command.
const MAX_SHELL_BYTES: usize = 512 * 1024;
/// Poll granularity for connect/read/write slices so cancellation is prompt.
const READ_SLICE: Duration = Duration::from_millis(200);
/// Interval between readiness pings while waiting for `hvc0` to answer.
const PREPARE_RESEND: Duration = Duration::from_secs(1);
/// Base64 output line width when streaming file uploads (multiple of 4, safely under TTY line
/// discipline buffers).
const BASE64_LINE_CHARS: usize = 76;
/// Raw input bytes per base64 line (`76 / 4 * 3 = 57`).
const BASE64_LINE_RAW_BYTES: usize = (BASE64_LINE_CHARS / 4) * 3;
/// Maximum size of a single file uploaded via [`put_file`] (64 MiB).
const MAX_PUT_BYTES: usize = 64 * 1024 * 1024;

/// Monotonic counter so markers never collide even across rapid probes.
static MARKER_SEQ: AtomicU64 = AtomicU64::new(1);

/// Result of running a command in the guest root shell.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ShellOutput {
    pub stdout: String,
    pub exit_code: i32,
}

/// Errors returned by [`run_command`] and [`put_file`].
#[derive(Debug, thiserror::Error)]
pub enum ShellError {
    #[error("guest shell I/O failed: {0}")]
    Io(#[from] io::Error),
    #[error("guest shell timed out")]
    Timeout,
    #[error("guest shell closed the connection")]
    Closed,
    #[error("guest shell output exceeded {MAX_SHELL_BYTES} bytes")]
    OutputTooLarge,
    #[error("cancelled while talking to guest shell")]
    Cancelled,
    #[error("invalid upload argument: {0}")]
    InvalidInput(String),
    #[error("guest command failed with exit code {exit_code}: {detail}")]
    CommandFailed { exit_code: i32, detail: String },
}

/// Flushes the guest's filesystems to its disks: interrupts whatever the shell runs, runs
/// `sync` and waits for it within `deadline`. Fails if the shell doesn't answer in time (e.g.
/// while the guest is still booting) or if `deadline`'s [`Stop`](nac_link::Stop) is set.
pub fn sync_filesystems(shell: SocketAddr, deadline: Deadline<'_>) -> io::Result<()> {
    let mut stream = deadline.connect(shell)?;
    let mut io = deadline.io(&mut stream);
    io.write_all(SYNC_COMMAND)?;
    let mut output = Vec::new();
    let mut buffer = [0; 4096];
    loop {
        let read = match io.read(&mut buffer) {
            Ok(0) => return Err(io::ErrorKind::UnexpectedEof.into()),
            Ok(read) => read,
            Err(err) if err.kind() == io::ErrorKind::TimedOut => {
                return Err(io::Error::new(
                    io::ErrorKind::TimedOut,
                    "the guest's shell didn't sync",
                ));
            }
            Err(err) => return Err(err),
        };
        output.extend_from_slice(&buffer[..read]);
        if output.windows(SYNCED.len()).any(|window| window == SYNCED) {
            return Ok(());
        }
        // Keep only the tail that could start a match spanning the next read, bounding memory on
        // a noisy shell.
        if output.len() >= SYNCED.len() {
            let drop_len = output.len() - (SYNCED.len() - 1);
            output.drain(..drop_len);
        }
    }
}

/// Connects to the guest root shell at `addr`, prepares a clean non-echoing prompt, runs
/// `command`, and returns its output and exit code within `timeout`.
pub fn run_command(
    addr: SocketAddr,
    command: &str,
    timeout: Duration,
    stop: &AtomicBool,
) -> Result<ShellOutput, ShellError> {
    if stop.load(Ordering::Relaxed) {
        return Err(ShellError::Cancelled);
    }
    if timeout.is_zero() {
        return Err(ShellError::Timeout);
    }
    let deadline = Instant::now() + timeout;
    let mut stream = connect_shell(addr, deadline, stop)?;
    prepare(&mut stream, deadline, stop)?;
    execute(&mut stream, command, deadline, stop)
}

/// Copies `data` into `guest_path` on the unit with POSIX permissions `mode` (e.g. `0o755`).
///
/// Creates parent directories if missing, writes to a temporary sibling file, sets its mode, and
/// atomically renames it into place. Uses `base64 -d` over `hvc0` so no SSH or 9p share is
/// required.
pub fn put_file(
    addr: SocketAddr,
    data: &[u8],
    guest_path: &str,
    mode: u32,
    timeout: Duration,
    stop: &AtomicBool,
) -> Result<(), ShellError> {
    if stop.load(Ordering::Relaxed) {
        return Err(ShellError::Cancelled);
    }
    if timeout.is_zero() {
        return Err(ShellError::Timeout);
    }
    if !guest_path.starts_with('/') || guest_path.ends_with('/') || guest_path.contains('\0') {
        return Err(ShellError::InvalidInput(format!(
            "guest path must be an absolute file path: {guest_path:?}"
        )));
    }
    if data.len() > MAX_PUT_BYTES {
        return Err(ShellError::InvalidInput(format!(
            "upload of {} bytes exceeds {MAX_PUT_BYTES}-byte limit",
            data.len()
        )));
    }

    let deadline = Instant::now() + timeout;
    let mut stream = connect_shell(addr, deadline, stop)?;
    prepare(&mut stream, deadline, stop)?;

    let eof = next_marker("eof");
    let begin = next_marker("begin");
    let end = next_marker("end");
    let b_mid = begin.len() / 2;
    let e_mid = end.len() / 2;
    let quoted_path = shell_quote(guest_path);
    let seq = MARKER_SEQ.fetch_add(1, Ordering::Relaxed);
    let tmp_path = format!("{guest_path}.tmp.{}.{seq}", std::process::id());
    let quoted_tmp = shell_quote(&tmp_path);
    let parent =
        guest_path.rsplit_once('/').map_or("/", |(p, _)| if p.is_empty() { "/" } else { p });
    let quoted_parent = shell_quote(parent);
    let mode_octal = mode & 0o7777;

    let header = format!(
        "echo '{}'\"{}\"\nmkdir -p {quoted_parent} && base64 -d > {quoted_tmp} <<'{eof}'\n",
        &begin[..b_mid],
        &begin[b_mid..],
    );
    write_before(&mut stream, header.as_bytes(), deadline, stop)?;

    // Stream base64 lines in bounded chunks, checking cancellation on every slice.
    let mut encoded = Vec::with_capacity(64 * 1024);
    for chunk in data.chunks(BASE64_LINE_RAW_BYTES * 512) {
        if stop.load(Ordering::Relaxed) {
            return Err(ShellError::Cancelled);
        }
        encoded.clear();
        encode_base64_lines(chunk, &mut encoded);
        write_before(&mut stream, &encoded, deadline, stop)?;
    }

    let footer = format!(
        "{eof}\n\
         if [ $? -eq 0 ]; then chmod {mode_octal:04o} {quoted_tmp} && mv -f {quoted_tmp} {quoted_path}; else rm -f {quoted_tmp}; false; fi\n\
         echo '{}'\"{}\"$?\n",
        &end[..e_mid],
        &end[e_mid..],
    );
    write_before(&mut stream, footer.as_bytes(), deadline, stop)?;

    let out = wait_for_marked_output(&mut stream, &begin, &end, deadline, stop)?;
    if out.exit_code != 0 {
        return Err(ShellError::CommandFailed {
            exit_code: out.exit_code,
            detail: out.stdout.trim().to_owned(),
        });
    }
    Ok(())
}

fn connect_shell(
    addr: SocketAddr,
    deadline: Instant,
    stop: &AtomicBool,
) -> Result<TcpStream, ShellError> {
    loop {
        if stop.load(Ordering::Relaxed) {
            return Err(ShellError::Cancelled);
        }
        let left = deadline.saturating_duration_since(Instant::now());
        if left.is_zero() {
            return Err(ShellError::Timeout);
        }
        match TcpStream::connect_timeout(&addr, left.min(READ_SLICE)) {
            Ok(stream) => return Ok(stream),
            Err(err)
                if matches!(err.kind(), io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut) =>
            {
                continue;
            }
            Err(err) => return Err(ShellError::Io(err)),
        }
    }
}

fn next_marker(kind: &str) -> String {
    let seq = MARKER_SEQ.fetch_add(1, Ordering::Relaxed);
    format!("__nac_{kind}_{}_{seq}__", std::process::id())
}

fn shell_quote(value: &str) -> String {
    let mut out = String::with_capacity(value.len() + 2);
    out.push('\'');
    for ch in value.chars() {
        if ch == '\'' {
            out.push_str("'\\''");
        } else {
            out.push(ch);
        }
    }
    out.push('\'');
    out
}

/// Encodes `input` into standard RFC 4648 base64 wrapped at [`BASE64_LINE_CHARS`] columns.
fn encode_base64_lines(input: &[u8], out: &mut Vec<u8>) {
    const TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    for line in input.chunks(BASE64_LINE_RAW_BYTES) {
        for triple in line.chunks(3) {
            let b0 = triple[0];
            let b1 = triple.get(1).copied().unwrap_or(0);
            let b2 = triple.get(2).copied().unwrap_or(0);
            out.push(TABLE[(b0 >> 2) as usize]);
            out.push(TABLE[(((b0 & 0x03) << 4) | (b1 >> 4)) as usize]);
            out.push(if triple.len() > 1 {
                TABLE[(((b1 & 0x0f) << 2) | (b2 >> 6)) as usize]
            } else {
                b'='
            });
            out.push(if triple.len() > 2 { TABLE[(b2 & 0x3f) as usize] } else { b'=' });
        }
        out.push(b'\n');
    }
}

fn write_before(
    stream: &mut TcpStream,
    data: &[u8],
    deadline: Instant,
    stop: &AtomicBool,
) -> Result<(), ShellError> {
    let mut offset = 0;
    while offset < data.len() {
        if stop.load(Ordering::Relaxed) {
            return Err(ShellError::Cancelled);
        }
        let left = deadline.saturating_duration_since(Instant::now());
        if left.is_zero() {
            return Err(ShellError::Timeout);
        }
        match write_within(stream, &data[offset..], left.min(READ_SLICE))? {
            None => continue,
            Some(0) => return Err(ShellError::Closed),
            Some(n) => offset += n,
        }
    }
    Ok(())
}

fn prepare(stream: &mut TcpStream, deadline: Instant, stop: &AtomicBool) -> Result<(), ShellError> {
    // Interrupt any leftover command on hvc0.
    write_before(stream, b"\x03\n", deadline, stop)?;
    let ready = next_marker("ready");
    // Quote the marker inside echo so an echoing terminal cannot match our own input before the
    // shell executes the command.
    let mid = ready.len() / 2;
    let ping = format!(
        "stty -echo 2>/dev/null; PS1=; PS2=; echo '{}'\"{}\"\n",
        &ready[..mid],
        &ready[mid..]
    );
    let mut buf = Vec::new();
    let mut next_send = Instant::now();
    loop {
        if stop.load(Ordering::Relaxed) {
            return Err(ShellError::Cancelled);
        }
        let now = Instant::now();
        if now >= deadline {
            return Err(ShellError::Timeout);
        }
        if now >= next_send {
            write_before(stream, ping.as_bytes(), deadline, stop)?;
            next_send = now + PREPARE_RESEND;
        }
        if read_chunk(stream, &mut buf)? > 0 && has_complete_line(&buf, &ready) {
            return Ok(());
        }
    }
}

fn execute(
    stream: &mut TcpStream,
    command: &str,
    deadline: Instant,
    stop: &AtomicBool,
) -> Result<ShellOutput, ShellError> {
    let begin = next_marker("begin");
    let end = next_marker("end");
    let b_mid = begin.len() / 2;
    let e_mid = end.len() / 2;
    let script = format!(
        "echo '{}'\"{}\"\n{command}\necho '{}'\"{}\"$?\n",
        &begin[..b_mid],
        &begin[b_mid..],
        &end[..e_mid],
        &end[e_mid..]
    );
    write_before(stream, script.as_bytes(), deadline, stop)?;
    wait_for_marked_output(stream, &begin, &end, deadline, stop)
}

fn wait_for_marked_output(
    stream: &mut TcpStream,
    begin: &str,
    end: &str,
    deadline: Instant,
    stop: &AtomicBool,
) -> Result<ShellOutput, ShellError> {
    let mut buf = Vec::new();
    loop {
        if stop.load(Ordering::Relaxed) {
            return Err(ShellError::Cancelled);
        }
        if Instant::now() >= deadline {
            return Err(ShellError::Timeout);
        }
        if read_chunk(stream, &mut buf)? > 0
            && let Some(result) = extract_marked_output(&buf, begin, end)
        {
            return Ok(result);
        }
    }
}

/// Adds what arrives within [`READ_SLICE`] to `buf`; returns how much that was.
fn read_chunk(stream: &TcpStream, buf: &mut Vec<u8>) -> Result<usize, ShellError> {
    let mut chunk = [0u8; 4096];
    match read_within(stream, &mut chunk, READ_SLICE)? {
        None => Ok(0),
        Some(0) => Err(ShellError::Closed),
        Some(read) => {
            if buf.len() + read > MAX_SHELL_BYTES {
                return Err(ShellError::OutputTooLarge);
            }
            buf.extend_from_slice(&chunk[..read]);
            Ok(read)
        }
    }
}

/// Returns the prefix of `buf` ending at the last complete `\n`-terminated line.
fn complete_lines_prefix(buf: &[u8]) -> &[u8] {
    match buf.iter().rposition(|&b| b == b'\n') {
        Some(pos) => &buf[..=pos],
        None => &[],
    }
}

/// Checks whether `buf` contains `marker` as a complete `\n`-terminated standalone line.
fn has_complete_line(buf: &[u8], marker: &str) -> bool {
    let complete = complete_lines_prefix(buf);
    if complete.is_empty() {
        return false;
    }
    let text = String::from_utf8_lossy(complete);
    text.lines().any(|line| line.trim_end_matches('\r') == marker)
}

/// Extracts the output between a complete `begin` line and a complete `\n`-terminated
/// `end<status>` line. Incomplete trailing bytes without `\n` are ignored so exit codes split
/// across TCP segments (e.g. `__end__1` followed by `27\n`) are never parsed prematurely.
fn extract_marked_output(buf: &[u8], begin: &str, end: &str) -> Option<ShellOutput> {
    let complete = complete_lines_prefix(buf);
    if complete.is_empty() {
        return None;
    }
    let text = String::from_utf8_lossy(complete);
    let mut started = false;
    let mut collected = String::new();
    for raw_line in text.lines() {
        let line = raw_line.trim_end_matches('\r');
        if !started {
            if line == begin {
                started = true;
            }
            continue;
        }
        if let Some((before, code_str)) = line.split_once(end)
            && let Ok(exit_code) = code_str.trim().parse::<i32>()
        {
            if !before.is_empty() {
                collected.push_str(before);
            }
            return Some(ShellOutput { stdout: collected, exit_code });
        }
        collected.push_str(line);
        collected.push('\n');
    }
    None
}

#[cfg(test)]
mod tests {
    use std::io::{BufRead, Read, Write};
    use std::net::TcpListener;
    use std::thread;
    use std::time::{Duration, Instant};

    use nac_link::deadline::{Stop, stopped};
    use nac_link::testing::{accept, accept_within};

    use super::*;

    /// A fake guest shell that echoes the command and then answers with `reply`.
    fn shell(reply: &'static [u8]) -> (SocketAddr, thread::JoinHandle<Option<Vec<u8>>>) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let guest = thread::spawn(move || {
            let mut stream = accept_within(&listener, Duration::from_secs(5))?;
            let mut command = vec![0; SYNC_COMMAND.len()];
            stream.read_exact(&mut command).unwrap();
            stream.write_all(&command).unwrap();
            stream.write_all(reply).unwrap();
            thread::sleep(Duration::from_millis(300));
            Some(command)
        });
        (addr, guest)
    }

    #[test]
    fn waits_for_the_guest_to_have_synced() {
        let (addr, guest) = shell(b"nac-emu-synced\r\n");
        sync_filesystems(addr, Deadline::after(Duration::from_secs(5))).unwrap();
        assert_eq!(guest.join().unwrap().unwrap(), SYNC_COMMAND);
    }

    #[test]
    fn the_echoed_command_is_no_answer() {
        let (addr, guest) = shell(b"");
        let err = sync_filesystems(addr, Deadline::after(Duration::from_millis(200))).unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::TimedOut);
        assert!(!stopped(&err));
        guest.join().unwrap();
    }

    #[test]
    fn stops_promptly_against_a_silent_shell() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let guest = thread::spawn(move || {
            if let Some(mut stream) = accept_within(&listener, Duration::from_secs(5)) {
                let _ = stream.read_to_end(&mut Vec::new());
            }
        });
        let stop = Stop::default();
        let stopper = stop.clone();
        let trigger = thread::spawn(move || {
            thread::sleep(Duration::from_millis(50));
            stopper.stop();
        });
        let start = Instant::now();
        let err = sync_filesystems(addr, Deadline::after(Duration::from_secs(30)).with_stop(&stop))
            .unwrap_err();
        assert!(stopped(&err), "expected stopped error, got {err:?}");
        assert!(start.elapsed() < Duration::from_secs(2), "{:?}", start.elapsed());
        trigger.join().unwrap();
        guest.join().unwrap();
    }

    fn fake_shell(reply: &'static str, exit_code: i32) -> (SocketAddr, thread::JoinHandle<()>) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let handle = thread::spawn(move || {
            let mut stream = accept(&listener);
            let mut reader = io::BufReader::new(stream.try_clone().unwrap());
            let mut line = String::new();
            let mut begin_marker = None;
            loop {
                line.clear();
                if reader.read_line(&mut line).unwrap_or(0) == 0 {
                    break;
                }
                if let Some(pos) = line.find("echo '__nac_") {
                    let marker = parse_quoted_marker(&line[pos..]);
                    if marker.starts_with("__nac_ready_") {
                        let _ = writeln!(stream, "{marker}\r");
                    } else if marker.starts_with("__nac_begin_") {
                        begin_marker = Some(marker);
                    } else if marker.starts_with("__nac_end_") {
                        if let Some(begin) = begin_marker.take() {
                            let _ = write!(stream, "{begin}\r\n{reply}{marker}{exit_code}\r\n");
                        }
                        break;
                    }
                }
            }
        });
        (addr, handle)
    }

    fn parse_quoted_marker(cmd: &str) -> String {
        let rest = cmd.strip_prefix("echo '").unwrap();
        let (left, after) = rest.split_once('\'').unwrap();
        let (right, _) = after.strip_prefix('"').unwrap().split_once('"').unwrap();
        format!("{left}{right}")
    }

    #[test]
    fn runs_command_and_extracts_stdout_and_exit_code() {
        let (addr, server) = fake_shell("line one\nline two\n", 7);
        let stop = AtomicBool::new(false);
        let output = run_command(addr, "true", Duration::from_secs(5), &stop).unwrap();
        assert_eq!(output.stdout, "line one\nline two\n");
        assert_eq!(output.exit_code, 7);
        server.join().unwrap();
    }

    #[test]
    fn respects_timeout_and_cancellation() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let server = thread::spawn(move || {
            let _stream = accept_within(&listener, Duration::from_secs(5));
            thread::sleep(Duration::from_millis(600));
        });
        let stop = AtomicBool::new(false);
        let err = run_command(addr, "true", Duration::from_millis(250), &stop).unwrap_err();
        assert!(matches!(err, ShellError::Timeout));
        server.join().unwrap();

        let cancelled = AtomicBool::new(true);
        let err = run_command(addr, "true", Duration::from_secs(1), &cancelled).unwrap_err();
        assert!(matches!(err, ShellError::Cancelled));
    }

    #[test]
    fn caps_oversized_guest_output() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let server = thread::spawn(move || {
            let mut stream = accept(&listener);
            let _ = stream.set_nonblocking(true);
            let mut sink = [0u8; 256];
            let junk = vec![b'x'; 16 * 1024];
            let mut sent = 0usize;
            while sent < MAX_SHELL_BYTES + 64 * 1024 {
                let _ = stream.read(&mut sink);
                match stream.write(&junk) {
                    Ok(n) if n > 0 => sent += n,
                    Ok(_) => break,
                    Err(err) if err.kind() == io::ErrorKind::WouldBlock => {
                        thread::sleep(Duration::from_millis(5));
                    }
                    Err(_) => break,
                }
            }
            thread::sleep(Duration::from_millis(200));
        });
        let stop = AtomicBool::new(false);
        let err = run_command(addr, "true", Duration::from_secs(5), &stop).unwrap_err();
        assert!(matches!(err, ShellError::OutputTooLarge), "got {err:?}");
        server.join().unwrap();
    }

    #[test]
    fn waits_for_newline_before_parsing_markers_or_exit_code() {
        assert!(!has_complete_line(b"__r__", "__r__"));
        assert!(has_complete_line(b"__r__\n", "__r__"));

        assert_eq!(extract_marked_output(b"__b__\nhello\n__e__1", "__b__", "__e__"), None);
        let full = b"noise\xff\xfe\r\n__b__\r\nhello\r\nworld\r\n__e__127\r\ntrailing";
        let out = extract_marked_output(full, "__b__", "__e__").unwrap();
        assert_eq!(out.stdout, "hello\nworld\n");
        assert_eq!(out.exit_code, 127);

        // Output without a trailing newline places the end marker on the same line.
        let no_nl = b"__b__\nfirst\nno-newline__e__0\n";
        let out = extract_marked_output(no_nl, "__b__", "__e__").unwrap();
        assert_eq!(out.stdout, "first\nno-newline");
        assert_eq!(out.exit_code, 0);
    }

    #[test]
    fn encodes_rfc4648_base64_and_quotes_shell_paths() {
        let mut out = Vec::new();
        encode_base64_lines(b"hello!", &mut out);
        assert_eq!(out, b"aGVsbG8h\n");
        out.clear();
        encode_base64_lines(b"a", &mut out);
        assert_eq!(out, b"YQ==\n");
        out.clear();
        encode_base64_lines(b"ab", &mut out);
        assert_eq!(out, b"YWI=\n");
        assert_eq!(shell_quote("/tmp/a'b"), "'/tmp/a'\\''b'");
    }

    #[test]
    fn put_file_validates_inputs_and_reports_guest_failure() {
        let stop = AtomicBool::new(false);
        let dummy: SocketAddr = "127.0.0.1:1".parse().unwrap();
        assert!(matches!(
            put_file(dummy, b"x", "relative/path", 0o644, Duration::from_secs(1), &stop),
            Err(ShellError::InvalidInput(_))
        ));
        assert!(matches!(
            put_file(dummy, b"x", "/tmp/dir/", 0o644, Duration::from_secs(1), &stop),
            Err(ShellError::InvalidInput(_))
        ));

        let (addr, server) = fake_shell("", 0);
        put_file(addr, b"hello", "/tmp/test.bin", 0o755, Duration::from_secs(5), &stop).unwrap();
        server.join().unwrap();

        let (addr, server) = fake_shell("no space left\n", 1);
        let err = put_file(addr, b"hello", "/tmp/test.bin", 0o755, Duration::from_secs(5), &stop)
            .unwrap_err();
        assert!(matches!(err, ShellError::CommandFailed { exit_code: 1, .. }), "got {err:?}");
        server.join().unwrap();
    }
}
