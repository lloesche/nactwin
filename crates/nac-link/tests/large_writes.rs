//! A write that has to wait for its reader sends its data once, and in order.

use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::thread;
use std::time::Duration;

use nac_link::Deadline;
use nac_link::deadline::SLICE;
use nac_link::testing::accept;

#[test]
fn a_write_that_waits_for_several_slices_arrives_whole() {
    let data: Vec<u8> =
        (0..8 << 20).map(|i: u32| (i.wrapping_mul(2_654_435_761) >> 24) as u8).collect();
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let mut sending = TcpStream::connect(listener.local_addr().unwrap()).unwrap();
    let mut receiving = accept(&listener);
    let reading = thread::spawn(move || {
        let mut received = Vec::new();
        let mut chunk = vec![0; 1 << 20];
        loop {
            // Late each time, so that the writer runs into the ends of its slices.
            if received.len() < 3 << 20 {
                thread::sleep(SLICE * 3 / 2);
            }
            match receiving.read(&mut chunk).unwrap() {
                0 => return received,
                read => received.extend_from_slice(&chunk[..read]),
            }
        }
    });
    Deadline::after(Duration::from_secs(60)).io(&mut sending).write_all(&data).unwrap();
    drop(sending);
    let received = reading.join().unwrap();
    assert_eq!(received.len(), data.len());
    assert!(received == data, "the data arrives in order");
}
