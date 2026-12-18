//! The inertial sensors: the gyroscope and the accelerometer on the unit's first I2C bus, hosted
//! on the bus's device host (`/dev/nac-i2c-0`, see `docs/i2c.md`), and the motion they measure.

use std::fs::{self, OpenOptions};
use std::io::{self, Read, Write};
use std::sync::{Arc, Mutex};
use std::thread;

use guest_daemon::log;
use nac_gnss::motion::{Inertia, Orientation};
use nac_gnss::sensors::{
    ACCEL_ADDRESS, Accelerometer, GYRO_ADDRESS, Gyroscope, Physics, SharedPhysics, steady_clock,
};
use nac_i2c::{Bus, MAX_RECORD, Transfer};

/// The device host of the unit's first I2C bus (`/dev/i2c-0`), where the sensors are.
const BUS_HOST: &str = "/dev/nac-i2c-0";
/// The sensors' mountings, from the device tree the firmware reads them from too.
const GYRO_ORIENTATION: &str = "/proc/device-tree/positioning/gyro/orientation";
const ACCEL_ORIENTATION: &str = "/proc/device-tree/positioning/acc/orientation";

/// The sensors as the car moves them.
pub struct Sensors {
    gyro: Orientation,
    accel: Orientation,
    physics: SharedPhysics,
}

impl Sensors {
    /// Puts the sensors on their bus, answering the firmware's transfers on a thread of their
    /// own, at rest until the car moves. The bus host failing is reported to `failed`.
    pub fn attach(failed: impl Fn(io::Error) + Send + 'static) -> io::Result<Self> {
        let gyro = orientation(GYRO_ORIENTATION)?;
        let accel = orientation(ACCEL_ORIENTATION)?;
        let physics = Arc::new(Mutex::new(Physics::default()));
        host_bus(Arc::clone(&physics), failed)?;
        let sensors = Self { gyro, accel, physics };
        sensors.feel(&Inertia::AT_REST);
        Ok(sensors)
    }

    /// The car moves as `inertia` says: the sensors measure it from now on.
    pub fn feel(&self, inertia: &Inertia) {
        let mut physics = self.physics.lock().expect("physics");
        physics.rate_mdps = inertia.gyro_mdps(&self.gyro);
        physics.accel_mg = inertia.accel_mg(&self.accel);
    }
}

fn orientation(path: &str) -> io::Result<Orientation> {
    let text = fs::read_to_string(path)?;
    Orientation::parse(&text)
        .map_err(|err| io::Error::new(io::ErrorKind::InvalidData, format!("{path}: {err}")))
}

/// Answers the transfers on the sensors' bus, one at a time, as long as the daemon runs. A
/// record that can't be read is skipped (the kernel fails that transfer when its time is up);
/// the device host failing ends the thread, reported to `failed`.
fn host_bus(physics: SharedPhysics, failed: impl Fn(io::Error) + Send + 'static) -> io::Result<()> {
    let mut host = OpenOptions::new()
        .read(true)
        .write(true)
        .open(BUS_HOST)
        .map_err(|err| io::Error::new(err.kind(), format!("{BUS_HOST}: {err}")))?;
    thread::Builder::new().name("i2c-0".into()).spawn(move || {
        let mut bus = Bus::new();
        bus.attach(GYRO_ADDRESS, Box::new(Gyroscope::new(Arc::clone(&physics), steady_clock())));
        bus.attach(ACCEL_ADDRESS, Box::new(Accelerometer::new(physics)));
        let mut record = vec![0; MAX_RECORD];
        let result = (|| -> io::Result<()> {
            loop {
                let len = match host.read(&mut record) {
                    Err(err) if err.kind() == io::ErrorKind::Interrupted => continue,
                    read => read?,
                };
                match Transfer::parse(&record[..len]) {
                    Ok(transfer) => host.write_all(&bus.transfer(&transfer).encode())?,
                    Err(err) => log!("skipping a transfer on the sensors' bus: {err}"),
                }
            }
        })();
        if let Err(err) = result {
            failed(err);
        }
    })?;
    Ok(())
}
