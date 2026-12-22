//! The guest's root shell on the tool channel (a virtio console, see [`crate::machine`]), as
//! the machine uses it itself.

use std::io::{self, Read, Write};
use std::net::SocketAddr;

use nac_link::deadline::Deadline;

/// Printed by the guest once `sync` has returned. It is typed with quotes inside, so a shell
/// that echoes its input doesn't show it before the command has run.
const SYNCED: &[u8] = b"nac-emu-synced";
const SYNC_COMMAND: &[u8] = b"\x03\nsync; echo nac-emu''-synced\n";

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

#[cfg(test)]
mod tests {
    use std::io::{Read, Write};
    use std::net::TcpListener;
    use std::thread;
    use std::time::{Duration, Instant};

    use nac_link::deadline::{Stop, stopped};
    use nac_link::testing::accept_within;

    use super::*;

    /// A fake guest shell that echoes the command and then answers with `reply`. It returns the
    /// command, or nothing if the client gave up before it was connected.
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
}
