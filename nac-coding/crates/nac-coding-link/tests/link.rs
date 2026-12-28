//! Both ends of the link, over pipes, with a unit in memory.

use std::io::{self, PipeReader, PipeWriter};
use std::thread;

use nac_coding_link::{Client, Error, Info, Unit, ZoneChange, Zones, serve};

struct Memory {
    zones: Zones,
    flash: Vec<u8>,
    /// How often it was asked to write.
    writes: usize,
}

impl Default for Memory {
    fn default() -> Self {
        let flash = (0..200_000_u32).map(|n| (n / 7) as u8).collect();
        let zones = Zones::from([(0x2114, vec![0x10, 0]), (0x2131, vec![0x80])]);
        Self { zones, flash, writes: 0 }
    }
}

impl Unit for Memory {
    fn info(&mut self) -> Result<Info, Error> {
        let text = |text: &str| text.to_owned();
        Ok(Info { firmware: text("1"), coding_table: text("<a/>"), resource_table: text("é") })
    }

    fn read_zones(&mut self) -> Result<Zones, Error> {
        Ok(self.zones.clone())
    }

    fn write_zones(&mut self, changes: &[ZoneChange]) -> Result<(), Error> {
        self.writes += 1;
        if changes.iter().any(|change| self.zones[&change.zone] != change.old) {
            return Err(Error::Refused("changed".into()));
        }
        self.zones.extend(changes.iter().map(|change| (change.zone, change.new.clone())));
        Ok(())
    }

    fn read_flash(&mut self, output: &mut dyn FnMut(&[u8]) -> io::Result<()>) -> Result<(), Error> {
        self.flash.chunks(65_536).try_for_each(output).map_err(Error::Output)
    }
}

/// A change of both zones.
fn changes() -> [ZoneChange; 2] {
    [
        ZoneChange { zone: 0x2114, old: vec![0x10, 0], new: vec![0x90, 0] },
        ZoneChange { zone: 0x2131, old: vec![0x80], new: vec![0] },
    ]
}

fn with_client<T>(test: impl FnOnce(&mut Client<PipeReader, PipeWriter>) -> T) -> T {
    let (requests, to_unit) = io::pipe().unwrap();
    let (answers, to_client) = io::pipe().unwrap();
    let unit = thread::spawn(move || serve(&mut Memory::default(), requests, to_client));
    let result = test(&mut Client::new(answers, to_unit));
    unit.join().unwrap().unwrap();
    result
}

#[test]
fn everything_arrives_as_the_unit_has_it() {
    with_client(|client| {
        assert_eq!(client.info().unwrap(), Memory::default().info().unwrap());
        assert_eq!(client.read_zones().unwrap(), Memory::default().zones);
        let mut flash = Vec::new();
        let mut store = |piece: &[u8]| {
            flash.extend_from_slice(piece);
            Ok(())
        };
        client.read_flash(&mut store).unwrap();
        assert_eq!(flash, Memory::default().flash);
    });
}

#[test]
fn a_change_is_made_once_and_a_refusal_says_why() {
    with_client(|client| {
        let changes = changes();
        client.write_zones(&changes).unwrap();
        let zones = client.read_zones().unwrap();
        assert_eq!((&zones[&0x2114][..], &zones[&0x2131][..]), (&[0x90, 0][..], &[0][..]));
        assert_eq!(client.write_zones(&changes).unwrap_err().to_string(), "changed");
    });
}

/// The PC sends the whole change at once, so the unit finishes it without the PC.
#[test]
fn all_zones_arrive_in_one_request_that_needs_no_connection_any_more() {
    let mut request = Vec::new();
    // Nobody answers this client: its connection breaks as soon as it has sent the request.
    let result = Client::new(io::empty(), &mut request).write_zones(&changes());
    assert!(matches!(result, Err(Error::Connection(_))));

    struct Broken;
    impl io::Write for Broken {
        fn write(&mut self, _: &[u8]) -> io::Result<usize> {
            Err(io::ErrorKind::BrokenPipe.into())
        }
        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }
    let mut unit = Memory::default();
    assert!(serve(&mut unit, &request[..], Broken).is_err());
    assert_eq!(unit.writes, 1);
    assert_eq!(unit.zones, Zones::from([(0x2114, vec![0x90, 0]), (0x2131, vec![0])]));
}

#[test]
fn old_and_new_content_have_the_same_length() {
    let change = ZoneChange { zone: 0x2131, old: vec![0x80], new: vec![0, 0] };
    let mut request = Vec::new();
    assert!(Client::new(io::empty(), &mut request).write_zones(&[change]).is_err());
    assert!(request.is_empty());
}

#[test]
fn the_link_goes_on_after_the_flash_could_not_be_stored() {
    with_client(|client| {
        let full = client.read_flash(&mut |_| Err(io::ErrorKind::StorageFull.into()));
        assert!(matches!(full, Err(Error::Output(_))));
        client.read_zones().unwrap();
    });
}

#[test]
fn a_damaged_flash_is_noticed() {
    let mut answers = Vec::new();
    serve(&mut Memory::default(), &b"F\0\0\0\0"[..], &mut answers).unwrap();
    answers[1000] ^= 1;
    let damaged = Client::new(&answers[..], io::sink()).read_flash(&mut |_| Ok(()));
    assert!(matches!(damaged, Err(Error::Refused(reason)) if reason.contains("checksum")));
}

#[test]
fn other_programs_output_and_a_lost_connection_are_errors() {
    for answer in [&b"Welcome to this unit!"[..], b"d\0\0", b""] {
        let result = Client::new(answer, io::sink()).read_zones();
        assert!(matches!(result, Err(Error::Connection(_))), "{answer:?}");
    }
}

#[test]
fn a_request_cut_short_is_never_carried_out() {
    let mut unit = Memory::default();
    for request in [
        &b"W\0\0\0\x08\x21\x14\0\x02\x10\0\x90"[..], // the frame's end is missing
        b"W\0\0\0\x07\x21\x14\0\x02\x10\0\x90",      // the change's end is missing in the frame
    ] {
        assert!(serve(&mut unit, request, io::sink()).is_err());
    }
    assert_eq!(unit.writes, 0);
}
