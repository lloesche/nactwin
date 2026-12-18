//! The inertial sensors: the gyroscope and the accelerometer on the unit's first I2C bus, hosted
//! on the bus's device host (`/dev/nac-i2c-0`, see `docs/i2c.md`), and the motion they measure.

use std::fs;
use std::io;
use std::sync::{Arc, Mutex};
use std::thread;

use guest_daemon::I2cHost;
use nac_gnss::motion::{Inertia, Orientation};
use nac_gnss::sensors::{
    ACCEL_ADDRESS, Accelerometer, GYRO_ADDRESS, Gyroscope, Physics, SharedPhysics, steady_clock,
};
use nac_i2c::Bus;

/// The unit's first I2C bus (`/dev/i2c-0`), where the sensors are.
const BUS: u8 = 0;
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

/// Answers the transfers on the sensors' bus, one at a time, as long as the daemon runs; the
/// device host failing ends the thread, reported to `failed`.
fn host_bus(physics: SharedPhysics, failed: impl Fn(io::Error) + Send + 'static) -> io::Result<()> {
    let mut host = I2cHost::open(BUS)?;
    thread::Builder::new().name("i2c-0".into()).spawn(move || {
        let mut bus = Bus::new();
        bus.attach(GYRO_ADDRESS, Box::new(Gyroscope::new(Arc::clone(&physics), steady_clock())));
        bus.attach(ACCEL_ADDRESS, Box::new(Accelerometer::new(physics)));
        let result = (|| -> io::Result<()> {
            loop {
                let transfer = host.next_transfer()?;
                host.answer(&bus.transfer(&transfer))?;
            }
        })();
        if let Err(err) = result {
            failed(err);
        }
    })?;
    Ok(())
}
