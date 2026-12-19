//! The threads that read the devices' counts: one reads the links' counters every [`TICK`] and
//! wakes the UI only when a count changed, so an idle machine costs no frames; another asks QEMU
//! for its block statistics every [`DRIVE_POLL`], so a slow QMP connection never holds up the
//! links.

use std::net::SocketAddr;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::Duration;

use nac_atb::Control;
use nac_emu::qmp::{BlockStats, Qmp};
use nac_link::Traffic;

use super::{Device, Direction, Reading, Total};
use crate::net::lock;

/// How often the links' counters are read.
const TICK: Duration = Duration::from_millis(100);
/// How often QEMU is asked for its block statistics.
const DRIVE_POLL: Duration = Duration::from_millis(250);
/// How long a QMP session may take to answer; QEMU serves one client at a time, so a poll
/// gives way to anyone else using it.
const QMP_TIMEOUT: Duration = Duration::from_millis(500);

/// What the monitor reads: each device the machine and the app's links have.
#[derive(Clone, Default)]
pub struct Sources {
    /// QEMU's QMP server, for the block statistics of the NAND and eMMC drives.
    pub drives: Option<SocketAddr>,
    pub vuc: Option<Arc<Traffic>>,
    pub touch: Option<Arc<Traffic>>,
    pub telematics_box: Option<Control>,
    pub console: Option<Arc<Traffic>>,
}

impl Sources {
    /// Appends the links' readings, in the bar's order.
    fn read_links(&self, readings: &mut Vec<Reading>) {
        for (device, traffic) in [(Device::Vuc, &self.vuc), (Device::Touch, &self.touch)] {
            if let Some(traffic) = traffic {
                read_link(readings, device, None, Some("messages"), traffic);
            }
        }
        if let Some(control) = &self.telematics_box {
            let (traffic, device) = (control.traffic(), Device::TelematicsBox);
            read_link(readings, device, Some("USB"), Some("packets"), &traffic.usb);
            read_link(readings, device, Some("network"), Some("frames"), &traffic.network);
            read_link(readings, device, Some("MQTT"), Some("packets"), &traffic.mqtt);
        }
        if let Some(traffic) = &self.console {
            read_link(readings, Device::Console, None, None, traffic);
        }
    }
}

/// Reads the [sources](Self::set_sources) on threads of its own until dropped.
pub struct Monitor {
    shared: Arc<Shared>,
}

#[derive(Default)]
struct Shared {
    stop: AtomicBool,
    sources: Mutex<Sources>,
    /// The drives' latest statistics.
    drives: Mutex<Vec<BlockStats>>,
    /// The latest readings.
    readings: Mutex<Vec<Reading>>,
}

impl Monitor {
    /// Starts reading, with no sources yet; `wake` is called from the monitor's thread whenever
    /// a count changed.
    pub fn spawn(wake: impl Fn() + Send + 'static) -> Self {
        let shared = Arc::new(Shared::default());
        let links = Arc::clone(&shared);
        let drives = Arc::clone(&shared);
        let spawned = thread::Builder::new()
            .name("activity".into())
            .spawn(move || read_links(&links, &wake))
            .and_then(|_| {
                thread::Builder::new().name("activity-qmp".into()).spawn(move || poll(&drives))
            });
        if let Err(err) = spawned {
            log::warn!("no activity lights: {err}");
        }
        Self { shared }
    }

    /// What to read from now on.
    pub fn set_sources(&self, sources: Sources) {
        *lock(&self.shared.sources) = sources;
    }

    /// Hands the latest readings to `use_them`, without copying them.
    pub fn with_readings<T>(&self, use_them: impl FnOnce(&[Reading]) -> T) -> T {
        use_them(&lock(&self.shared.readings))
    }
}

impl Drop for Monitor {
    /// Stops the threads at their next tick, without waiting for them (a QMP poll may take a
    /// moment).
    fn drop(&mut self) {
        self.shared.stop.store(true, Ordering::Relaxed);
    }
}

impl Shared {
    fn stopped(&self) -> bool {
        self.stop.load(Ordering::Relaxed)
    }
}

/// The links' thread: publishes the readings and wakes the UI whenever they changed.
fn read_links(shared: &Shared, wake: &dyn Fn()) {
    let (mut current, mut published) = (Vec::new(), Vec::new());
    while !shared.stopped() {
        current.clear();
        current.extend(lock(&shared.drives).iter().flat_map(drive_readings));
        lock(&shared.sources).read_links(&mut current);
        if current != published {
            lock(&shared.readings).clone_from(&current);
            published.clone_from(&current);
            wake();
        }
        thread::sleep(TICK);
    }
}

/// The drives' thread: asks QEMU for its block statistics while there is a machine. A failed
/// poll (QEMU busy with another client, or stopping) keeps the last statistics.
fn poll(shared: &Shared) {
    while !shared.stopped() {
        let qmp = lock(&shared.sources).drives;
        match qmp.map(poll_drives) {
            Some(Ok(stats)) => *lock(&shared.drives) = stats,
            Some(Err(_)) => {}
            None => lock(&shared.drives).clear(),
        }
        thread::sleep(DRIVE_POLL);
    }
}

fn read_link(
    readings: &mut Vec<Reading>,
    device: Device,
    channel: Option<&'static str>,
    unit: Option<&'static str>,
    traffic: &Traffic,
) {
    for (direction, counter) in
        [(Direction::FromUnit, &traffic.received), (Direction::ToUnit, &traffic.sent)]
    {
        readings.push(Reading { device, channel, direction, unit, total: counter.total() });
    }
}

fn poll_drives(qmp: SocketAddr) -> Result<Vec<BlockStats>, nac_emu::qmp::QmpError> {
    let deadline = nac_link::Deadline::after(QMP_TIMEOUT);
    Qmp::connect(qmp, deadline)?.block_stats(deadline)
}

/// A drive's readings, if it is one with a light.
fn drive_readings(stats: &BlockStats) -> impl Iterator<Item = Reading> {
    let device = match stats.drive.as_str() {
        "nand" => Some(Device::Nand),
        "emmc" => Some(Device::Emmc),
        _ => None,
    };
    let ways = [(Direction::FromUnit, stats.read), (Direction::ToUnit, stats.written)];
    device.into_iter().flat_map(move |device| {
        ways.map(|(direction, total)| Reading {
            device,
            channel: None,
            direction,
            unit: Some("requests"),
            total: Total { messages: total.operations, bytes: total.bytes },
        })
    })
}

#[cfg(test)]
mod tests {
    use std::sync::mpsc;

    use nac_emu::qmp::BlockTotal;

    use super::*;

    #[test]
    fn the_drives_with_lights_are_read_both_ways() {
        let stats = |drive: &str| BlockStats {
            drive: drive.into(),
            read: BlockTotal { operations: 3, bytes: 300 },
            written: BlockTotal { operations: 1, bytes: 100 },
        };
        let nand: Vec<Reading> = drive_readings(&stats("nand")).collect();
        assert_eq!(nand.len(), 2);
        assert_eq!((nand[0].device, nand[0].direction), (Device::Nand, Direction::FromUnit));
        assert_eq!(nand[0].total, Total { messages: 3, bytes: 300 });
        assert_eq!(nand[1].total, Total { messages: 1, bytes: 100 });
        assert_eq!(drive_readings(&stats("rootfs")).count(), 0);
    }

    #[test]
    fn wakes_when_a_count_changes() {
        let traffic = Arc::new(Traffic::default());
        let (woken, wakes) = mpsc::channel();
        let monitor = Monitor::spawn(move || {
            let _ = woken.send(());
        });
        monitor.set_sources(Sources { vuc: Some(Arc::clone(&traffic)), ..Sources::default() });
        let wait = || wakes.recv_timeout(Duration::from_secs(5)).expect("woken");
        wait(); // the first readings
        traffic.received.arrived(7, 1);
        wait();
        let received = monitor.with_readings(|readings| {
            readings.iter().find(|r| r.direction == Direction::FromUnit).map(|r| r.total)
        });
        assert_eq!(received, Some(Total { messages: 1, bytes: 7 }));
        // Nothing moves: no wake.
        assert!(wakes.recv_timeout(TICK * 3).is_err());

        // The source gone, its light goes.
        monitor.set_sources(Sources::default());
        wait();
        assert!(monitor.with_readings(<[Reading]>::is_empty));
    }
}
