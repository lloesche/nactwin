//! nac-vlow-test exercises the guest kernel's `vlow_handler` driver (`emu/kernel/nac-vlow.patch`)
//! on a spare MTD device through `/dev/vlow`, as the firmware's VLow library does.
//!
//! ```text
//! nac-vlow-test <mtd number>
//! ```
//!
//! It erases and uses the device's first three eraseblocks, and drives the detector's supply
//! line itself; nothing else may use the detector meanwhile (in the emulator the VLow container
//! is masked). It prints each check and fails if one does. `docs/vlow.md` says how to give the
//! guest a spare MTD device.

mod device;

use std::fmt::Debug;
use std::io;
use std::process::ExitCode;
use std::time::Duration;

use device::{Geometry, Mapping, Status, Vlow};

/// The pages at the start of each eraseblock never written, as the firmware asks.
const RESERVED: u32 = 3;
/// The eraseblocks the device is set up on, and the one that replaces a full one.
const PEBS: [u32; 2] = [0, 1];
const SPARE: u32 = 2;
/// The replacement request of a full eraseblock.
const REPLACE_FULL: u32 = 1;
/// How long a supply change may take to be reported.
const EVENT_TIMEOUT: Duration = Duration::from_secs(5);

fn main() -> ExitCode {
    let Some(mtd) = std::env::args().nth(1).and_then(|arg| arg.parse().ok()) else {
        eprintln!("usage: nac-vlow-test <mtd number>");
        return ExitCode::FAILURE;
    };
    let mut checks = Checks::default();
    if let Err(err) = run(mtd, &mut checks) {
        println!("ERROR {err}");
        checks.failed += 1;
    }
    println!("{} checks, {} failed", checks.run, checks.failed);
    if checks.failed == 0 { ExitCode::SUCCESS } else { ExitCode::FAILURE }
}

#[derive(Default)]
struct Checks {
    run: usize,
    failed: usize,
}

impl Checks {
    /// Records a check: `actual` must be `expected`.
    fn expect<T: PartialEq + Debug>(&mut self, what: &str, actual: T, expected: T) {
        self.run += 1;
        if actual == expected {
            println!("ok   {what}");
        } else {
            self.failed += 1;
            println!("FAIL {what}: {actual:?}, expected {expected:?}");
        }
    }

    /// Records a check of a request that must fail with `errno`.
    fn refused<T>(&mut self, what: &str, outcome: io::Result<T>, errno: i32) {
        let actual = outcome.map(drop).map_err(|err| err.raw_os_error());
        self.expect(what, actual, Err(Some(errno)));
    }
}

fn run(mtd: u32, checks: &mut Checks) -> io::Result<()> {
    let geometry = Geometry::of(mtd)?;
    let page_size = geometry.page as usize;
    device::erase(mtd, geometry, SPARE + 1)?;
    let vlow = Vlow::open()?;
    device::set_supply(false)?;
    // A device left set up (by an earlier run, or a container that ended) is released first.
    let _ = vlow.exit();

    set_up(&vlow, mtd, geometry, checks)?;
    let mut page = mapping(&vlow, page_size, checks)?;
    update_and_commit(&vlow, &mut page, mtd, checks)?;
    supply_changes(&vlow, &mut page, checks)?;

    // The mapping outlives the device's release, and goes once unmapped.
    vlow.exit()?;
    page[0] = 0;
    drop(page);
    let init = vlow.init(mtd, PEBS, RESERVED)?;
    let page = vlow.map(page_size, true)?;
    checks.expect("set up again, the page is the last committed", label(&page), 3);
    checks.expect("set up again, its eraseblock", init.status.active_peb, PEBS[1]);

    fill_and_rotate(&vlow, page, geometry, checks)?;
    vlow.exit()?;
    Ok(())
}

/// The page's contents in these tests: a label, a number.
fn label(page: &[u8]) -> u32 {
    u32::from_le_bytes(page[4..8].try_into().expect("four bytes"))
}

fn set_label(page: &mut [u8], number: u32) {
    page[..4].copy_from_slice(b"test");
    page[4..8].copy_from_slice(&number.to_le_bytes());
}

fn set_up(vlow: &Vlow, mtd: u32, geometry: Geometry, checks: &mut Checks) -> io::Result<()> {
    checks.refused("STATUS before INIT", vlow.status(), libc::EAGAIN);
    checks.refused("INIT on one eraseblock twice", vlow.init(mtd, [0, 0], RESERVED), libc::EINVAL);
    let beyond = [0, geometry.eraseblocks];
    checks.refused("INIT beyond the device", vlow.init(mtd, beyond, RESERVED), libc::EINVAL);
    let all = geometry.pages_per_block();
    checks.refused("INIT with every page reserved", vlow.init(mtd, PEBS, all), libc::EINVAL);

    let init = vlow.init(mtd, PEBS, RESERVED)?;
    checks.expect("INIT: interface version", init.version, 0x0200_0000);
    checks.expect("INIT: page size", init.page_size, geometry.page);
    checks.expect("INIT: pages per eraseblock", init.pages_per_block, geometry.pages_per_block());
    let fresh = Status { standby_peb: PEBS[0], active_peb: PEBS[1], ..Status::default() };
    checks.expect("INIT on erased eraseblocks", init.status, fresh);
    Ok(())
}

fn mapping(vlow: &Vlow, page_size: usize, checks: &mut Checks) -> io::Result<Mapping> {
    checks.refused("a private mapping", vlow.map(page_size, false), libc::EINVAL);
    let beyond = page_size.next_multiple_of(4096) + 4096;
    checks.refused("a mapping beyond the page", vlow.map(beyond, true), libc::EINVAL);
    let page = vlow.map(page_size, true)?;
    checks.expect("the page starts erased", page.iter().all(|&byte| byte == 0xff), true);
    Ok(page)
}

fn update_and_commit(
    vlow: &Vlow,
    page: &mut Mapping,
    mtd: u32,
    checks: &mut Checks,
) -> io::Result<()> {
    set_label(page, 1);
    checks.expect("UPDATE takes the mapping", vlow.update()?.result, 0);
    checks.expect("UPDATE without a change", vlow.update()?.result, 1);
    let committed = vlow.commit()?;
    checks.expect("COMMIT writes a page", (committed.result, committed.active_pages), (0, 1));
    checks.expect("COMMIT without a change", vlow.commit()?.active_pages, 1);

    // A second INIT, as from a restarted container, takes the device over as it is.
    page[..].fill(0);
    let again = vlow.init(mtd, PEBS, RESERVED)?;
    checks.expect("INIT while set up", (again.status.result, again.status.active_pages), (-1, 1));
    checks.expect("INIT while set up, the mapping is the page", label(page), 1);
    Ok(())
}

fn supply_changes(vlow: &Vlow, page: &mut Mapping, checks: &mut Checks) -> io::Result<()> {
    set_label(page, 2);
    vlow.update()?;
    checks.expect("no event while the supply holds", vlow.take_event()?, false);
    device::set_supply(true)?;
    checks.expect("undervoltage is an event", vlow.wait_event(EVENT_TIMEOUT)?, true);
    checks.expect("each event is read once", vlow.take_event()?, false);
    let low = vlow.status()?;
    checks.expect("STATUS: undervoltage", low.vlow, 1);
    let committed = if device::commits_at_undervoltage()? { 2 } else { 1 };
    checks.expect("undervoltage commits the page (vlowcommit)", low.active_pages, committed);
    device::set_supply(false)?;
    checks.expect("the supply back is an event", vlow.wait_event(EVENT_TIMEOUT)?, true);
    checks.expect("STATUS: supply normal", vlow.status()?.vlow, 0);
    checks.refused("a read of two bytes", vlow.read_bytes(2), libc::EINVAL);

    set_label(page, 3);
    vlow.update()?;
    vlow.commit()?;
    Ok(())
}

/// Fills both eraseblocks, then replaces the full standby one.
fn fill_and_rotate(
    vlow: &Vlow,
    mut page: Mapping,
    geometry: Geometry,
    checks: &mut Checks,
) -> io::Result<()> {
    let per_block = geometry.pages_per_block() - RESERVED;
    let mut number = 100;
    let mut commit = || -> io::Result<Status> {
        number += 1;
        set_label(&mut page, number);
        vlow.update()?;
        vlow.commit()
    };

    let mut status = vlow.status()?;
    while status.active_pages < per_block {
        status = commit()?;
    }
    checks.expect("a full eraseblock asks to be replaced", status.replace_request, REPLACE_FULL);
    // As on the unit, the full one hands over at the next commit, the other being empty.
    status = commit()?;
    let handed_over = (status.active_peb, status.active_pages, status.standby_pages);
    checks.expect(
        "the next commit goes to the other eraseblock",
        handed_over,
        (PEBS[0], 1, per_block),
    );
    while status.active_pages < per_block {
        status = commit()?;
    }
    // The request made when the first filled up is still pending.
    status = commit()?;
    let all_full = (status.result, status.replace_request);
    checks.expect("with both full, nothing is committed", all_full, (-1, REPLACE_FULL));

    checks.refused("REPLACE with the active eraseblock", vlow.replace(PEBS[0]), libc::EINVAL);
    let beyond = vlow.replace(geometry.eraseblocks);
    checks.refused("REPLACE beyond the device", beyond, libc::EINVAL);
    let replaced = vlow.replace(SPARE)?;
    let outcome = (replaced.old_peb, replaced.status.standby_peb, replaced.status.replace_request);
    checks.expect("REPLACE puts the new eraseblock on standby", outcome, (PEBS[1], SPARE, 0));
    status = commit()?;
    let resumed = (status.result, status.active_peb, status.active_pages);
    checks.expect("commits resume on the new eraseblock", resumed, (0, SPARE, 1));
    Ok(())
}
