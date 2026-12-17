//! The guest's root shell on the tool channel (a virtio console, see [`crate::machine`]), as
//! the machine uses it itself.

use std::io::{self, Read, Write};
use std::net::{SocketAddr, TcpStream};
use std::time::{Duration, Instant};

/// Printed by the guest once `sync` has returned. It is typed with quotes inside, so a shell
/// that echoes its input doesn't show it before the command has run.
const SYNCED: &[u8] = b"nac-emu-synced";
const SYNC_COMMAND: &[u8] = b"\x03\nsync; echo nac-emu''-synced\n";

/// Flushes the guest's filesystems to its disks: interrupts whatever the shell runs, runs
/// `sync` and waits for it, at most `timeout` in all. Fails if the shell doesn't answer in
/// time, e.g. while the guest is still booting.
pub fn sync_filesystems(shell: SocketAddr, timeout: Duration) -> io::Result<()> {
    let deadline = Instant::now() + timeout;
    let mut stream = TcpStream::connect_timeout(&shell, timeout)?;
    stream.write_all(SYNC_COMMAND)?;
    let mut output = Vec::new();
    let mut buffer = [0; 4096];
    while !output.windows(SYNCED.len()).any(|window| window == SYNCED) {
        let left = deadline.saturating_duration_since(Instant::now());
        if left.is_zero() {
            return Err(io::Error::new(io::ErrorKind::TimedOut, "the guest's shell didn't sync"));
        }
        stream.set_read_timeout(Some(left))?;
        match stream.read(&mut buffer) {
            Ok(0) => return Err(io::ErrorKind::UnexpectedEof.into()),
            Ok(read) => output.extend_from_slice(&buffer[..read]),
            // A read timeout (WouldBlock on Unix): the deadline decides.
            Err(err)
                if matches!(err.kind(), io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut) => {}
            Err(err) => return Err(err),
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::net::TcpListener;
    use std::thread;

    use super::*;

    /// A fake guest shell that echoes the command and then answers with `reply`.
    fn shell(reply: &'static [u8]) -> (SocketAddr, thread::JoinHandle<Vec<u8>>) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let guest = thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let mut command = vec![0; SYNC_COMMAND.len()];
            stream.read_exact(&mut command).unwrap();
            stream.write_all(&command).unwrap();
            stream.write_all(reply).unwrap();
            thread::sleep(Duration::from_millis(300));
            command
        });
        (addr, guest)
    }

    #[test]
    fn waits_for_the_guest_to_have_synced() {
        let (addr, guest) = shell(b"nac-emu-synced\r\n");
        sync_filesystems(addr, Duration::from_secs(5)).unwrap();
        assert_eq!(guest.join().unwrap(), SYNC_COMMAND);
    }

    #[test]
    fn the_echoed_command_is_no_answer() {
        let (addr, guest) = shell(b"");
        let err = sync_filesystems(addr, Duration::from_millis(200)).unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::TimedOut);
        guest.join().unwrap();
    }
}
