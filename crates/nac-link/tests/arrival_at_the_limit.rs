//! Data that arrives just as a read's time limit runs out is not lost.
//!
//! With the socket's own receive timeout, Windows loses it now and then: the read fails with a
//! nonsensical error, and what arrived is gone. At random that takes some hundred thousand reads,
//! so the test aims. Windows ends all waits whose time is up together, at intervals of up to
//! 15.6 ms, so a writer that waits just like the readers is woken when it should send.

use std::io::{self, ErrorKind, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::thread;
use std::time::{Duration, Instant};

use nac_link::Deadline;
use nac_link::testing::accept;

/// Enough for several losses during the test with the socket's own timeout.
const CONNECTIONS: usize = 32;
const TEST_DURATION: Duration = Duration::from_secs(10);
const LIMIT: Duration = Duration::from_millis(2);

/// A connection's two ends.
fn connection(listener: &TcpListener) -> (TcpStream, TcpStream) {
    let end = TcpStream::connect(listener.local_addr().unwrap()).unwrap();
    end.set_nodelay(true).unwrap();
    (end, accept(listener))
}

fn read_with_limit(stream: &mut TcpStream, buf: &mut [u8]) -> io::Result<usize> {
    Deadline::after(LIMIT).io(stream).read(buf)
}

/// Sends numbers, counted up from 0, each when a read on `silent`, which nothing arrives on, has
/// run into its limit, until the reader is gone. Returns how many.
fn write_at_limits(mut stream: TcpStream, mut silent: TcpStream) -> u32 {
    let end = Instant::now() + TEST_DURATION;
    let mut sent = 0u32;
    while Instant::now() < end {
        let err = read_with_limit(&mut silent, &mut [0]).unwrap_err();
        assert_eq!(err.kind(), ErrorKind::TimedOut);
        if stream.write_all(&sent.to_be_bytes()).is_err() {
            break;
        }
        sent += 1;
    }
    sent
}

/// Windows' error for a read that lost what arrived (`ERROR_IO_PENDING`).
const LOST: i32 = 997;

/// What came over a connection until its end, or until a read failed otherwise than by [`LOST`].
#[derive(Default)]
struct Received {
    messages: u32,
    /// Reads that ran into their limit.
    expired: u32,
    /// Failed reads and messages out of turn.
    failures: Vec<String>,
}

fn read_with_limits(mut stream: TcpStream) -> Received {
    let mut received = Received::default();
    let mut expected = 0;
    let mut message = [0; 4];
    loop {
        match read_with_limit(&mut stream, &mut message) {
            Ok(0) => return received,
            Ok(read) => {
                assert_eq!(read, message.len(), "messages arrive whole");
                let number = u32::from_be_bytes(message);
                if number != expected {
                    received.failures.push(format!("message {number} instead of {expected}"));
                }
                received.messages += 1;
                expected = number + 1;
            }
            Err(err) if err.kind() == ErrorKind::TimedOut => received.expired += 1,
            Err(err) => {
                received.failures.push(format!("before message {expected}: {err}"));
                if err.raw_os_error() != Some(LOST) {
                    return received;
                }
            }
        }
    }
}

#[test]
#[ignore = "takes 10 s; deadline_io_leaves_the_sockets_own_timeouts_alone guards the cause"]
fn a_message_that_meets_the_end_of_a_read_arrives() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let running: Vec<_> = (0..CONNECTIONS)
        .map(|_| {
            let (sending, receiving) = connection(&listener);
            let (silent, silent_peer) = connection(&listener);
            let writer = thread::spawn(move || {
                let _open = silent_peer;
                write_at_limits(sending, silent)
            });
            (writer, thread::spawn(move || read_with_limits(receiving)))
        })
        .collect();

    let (mut sent, mut messages, mut expired, mut failures) = (0, 0, 0, Vec::new());
    for (writer, reader) in running {
        sent += writer.join().unwrap();
        let received = reader.join().unwrap();
        messages += received.messages;
        expired += received.expired;
        failures.extend(received.failures);
    }
    println!("{sent} messages sent, {messages} received; {expired} reads ran into their limit");
    assert!(expired > 0, "no read ran into its limit");
    assert_eq!((messages, failures), (sent, Vec::new()));
}
