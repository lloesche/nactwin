//! The inertial sensors on the unit's first I2C bus, as register models for the emulated bus
//! (`nac_i2c::Device`s): the gyroscope, an ST A3G4250D at 0x68, and the accelerometer at 0x18,
//! whose part isn't known (no firmware program talks to it) and which answers with the LIS3DH's
//! register map.
//!
//! Both follow ST's I2C conventions: the first byte written is the register address, its top
//! bit asking for auto-increment, and further bytes go to (or come from) successive registers.
//! What they measure is the car's motion in each sensor's own axes ([`Physics`], shared with
//! whoever moves the car); the gyroscope samples it at its output data rate into its FIFO, on
//! the time of a [`Clock`].

use std::collections::VecDeque;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use nac_i2c::{Device, Nack};

/// The gyroscope's and the accelerometer's addresses on the bus.
pub const GYRO_ADDRESS: u16 = 0x68;
pub const ACCEL_ADDRESS: u16 = 0x18;

/// What the sensors measure, each in its own axes (x, y, z).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Physics {
    /// The gyroscope's angular rate, in mdps.
    pub rate_mdps: [i32; 3],
    /// The accelerometer's acceleration, in mg.
    pub accel_mg: [i32; 3],
    /// The gyroscope's temperature, in deg C.
    pub temperature: i32,
}

impl Default for Physics {
    /// At rest and level: no rotation, 1 g up (the unit's accelerometer is mounted with its z
    /// axis down).
    fn default() -> Self {
        Self { rate_mdps: [0; 3], accel_mg: [0, 0, -1000], temperature: 25 }
    }
}

/// The physics the sensors share with whoever moves the car.
pub type SharedPhysics = Arc<Mutex<Physics>>;

/// Time since some start: when a sensor samples.
pub type Clock = Box<dyn Fn() -> Duration + Send>;

/// A steady clock from now.
pub fn steady_clock() -> Clock {
    let start = Instant::now();
    Box::new(move || start.elapsed())
}

/// Register addresses: the top bit of the first byte written asks for auto-increment.
const AUTO_INCREMENT: u8 = 0x80;
const REGISTERS: usize = 0x40;

/// ST's register pointer: where the next byte goes to or comes from.
#[derive(Default)]
struct Pointer {
    register: u8,
    increment: bool,
}

impl Pointer {
    /// A write's first byte.
    fn set(&mut self, address: u8) {
        self.register = address & !AUTO_INCREMENT & (REGISTERS as u8 - 1);
        self.increment = address & AUTO_INCREMENT != 0;
    }

    /// Moves on to `next` after an access, if auto-incrementing.
    fn advance(&mut self, next: u8) {
        if self.increment {
            self.register = next & (REGISTERS as u8 - 1);
        }
    }
}

/// The register writes in a write message: its first byte sets the pointer, the others go to
/// the registers it points to, moving on to `next`'s. A message without bytes isn't
/// acknowledged.
fn register_writes(
    pointer: &mut Pointer,
    bytes: &[u8],
    next: impl Fn(u8) -> u8,
) -> Result<Vec<(u8, u8)>, Nack> {
    let (&address, values) = bytes.split_first().ok_or(Nack)?;
    pointer.set(address);
    let mut writes = Vec::with_capacity(values.len());
    for &value in values {
        writes.push((pointer.register, value));
        pointer.advance(next(pointer.register));
    }
    Ok(writes)
}

/// The gyroscope's register after `register` for an auto-incrementing access: with the FIFO
/// on, reading on from the last output starts the next sample.
fn gyro_next(register: u8, fifo_on: bool) -> u8 {
    if register == g::OUT_Z_H && fifo_on { g::OUT_X_L } else { register + 1 }
}

/// The A3G4250D's registers (data sheet DocID023047).
mod g {
    pub const WHO_AM_I: u8 = 0x0f;
    pub const CTRL_REG1: u8 = 0x20;
    pub const CTRL_REG4: u8 = 0x23;
    pub const CTRL_REG5: u8 = 0x24;
    pub const REFERENCE: u8 = 0x25;
    pub const OUT_TEMP: u8 = 0x26;
    pub const STATUS_REG: u8 = 0x27;
    pub const OUT_X_L: u8 = 0x28;
    pub const OUT_Z_H: u8 = 0x2d;
    pub const FIFO_CTRL_REG: u8 = 0x2e;
    pub const FIFO_SRC_REG: u8 = 0x2f;
    pub const INT1_CFG: u8 = 0x30;
    pub const INT1_SRC: u8 = 0x31;
    pub const INT1_TSH_XH: u8 = 0x32;
    pub const INT1_DURATION: u8 = 0x38;

    pub const ID: u8 = 0xd3;
    pub const CTRL_REG1_DEFAULT: u8 = 0x07;
    /// CTRL_REG1: normal mode (else power-down).
    pub const PD: u8 = 1 << 3;
    /// CTRL_REG4: big-endian outputs.
    pub const BLE: u8 = 1 << 6;
    /// CTRL_REG5: reload the registers' defaults; the FIFO's enable.
    pub const BOOT: u8 = 1 << 7;
    pub const FIFO_EN: u8 = 1 << 6;
    /// FIFO_CTRL_REG: the FIFO mode (top three bits) and the watermark.
    pub const FM_SHIFT: u8 = 5;
    pub const WTM_MASK: u8 = 0x1f;
    pub const FM_BYPASS: u8 = 0;
    pub const FM_FIFO: u8 = 1;
}

/// The samples the gyroscope's FIFO holds.
const FIFO_DEPTH: usize = 32;
/// Its one full scale: 8.75 mdps per digit.
const MDPS_PER_100_DIGITS: i32 = 875;
/// The output data rates CTRL_REG1's top two bits select.
const RATES_HZ: [u32; 4] = [100, 200, 400, 800];

/// The ST A3G4250D, 3-axis MEMS gyroscope: its registers, and a FIFO sampled at the output
/// data rate. Bypass, FIFO (which stops when full) and stream (which drops the oldest sample)
/// are modelled; the two modes that switch between them on an interrupt (stream-to-FIFO,
/// bypass-to-stream) act as stream, as the interrupt lines aren't wired here.
pub struct Gyroscope {
    regs: [u8; REGISTERS],
    pointer: Pointer,
    physics: SharedPhysics,
    clock: Clock,
    /// When the last sample was taken.
    sampled: Duration,
    /// Samples not yet read, oldest first.
    fifo: VecDeque<[i16; 3]>,
    overrun: bool,
    latest: [i16; 3],
}

impl Gyroscope {
    pub fn new(physics: SharedPhysics, clock: Clock) -> Self {
        let sampled = clock();
        let mut gyro = Self {
            regs: [0; REGISTERS],
            pointer: Pointer::default(),
            physics,
            clock,
            sampled,
            fifo: VecDeque::with_capacity(FIFO_DEPTH),
            overrun: false,
            latest: [0; 3],
        };
        gyro.reset();
        gyro
    }

    fn reset(&mut self) {
        self.regs = [0; REGISTERS];
        self.regs[usize::from(g::WHO_AM_I)] = g::ID;
        self.regs[usize::from(g::CTRL_REG1)] = g::CTRL_REG1_DEFAULT;
        self.fifo.clear();
        self.overrun = false;
        self.latest = [0; 3];
    }

    fn reg(&self, register: u8) -> u8 {
        self.regs[usize::from(register)]
    }

    fn fifo_mode(&self) -> u8 {
        self.reg(g::FIFO_CTRL_REG) >> g::FM_SHIFT
    }

    fn fifo_on(&self) -> bool {
        self.reg(g::CTRL_REG5) & g::FIFO_EN != 0 && self.fifo_mode() != g::FM_BYPASS
    }

    fn powered(&self) -> bool {
        self.reg(g::CTRL_REG1) & g::PD != 0
    }

    /// Takes the samples due since the last one, while powered; more than the FIFO holds
    /// overrun it.
    fn sample(&mut self) {
        let now = (self.clock)();
        if !self.powered() {
            self.sampled = now;
            return;
        }
        let period = Duration::from_secs(1) / RATES_HZ[usize::from(self.reg(g::CTRL_REG1) >> 6)];
        let due = (now.saturating_sub(self.sampled).as_nanos() / period.as_nanos()) as u32;
        if due == 0 {
            return;
        }
        self.sampled += period * due;
        let rate = self.physics.lock().expect("physics").rate_mdps;
        let sample = rate.map(|mdps| {
            (i64::from(mdps) * 100 / i64::from(MDPS_PER_100_DIGITS)).clamp(-32768, 32767) as i16
        });
        self.latest = sample;
        if !self.fifo_on() {
            return;
        }
        for _ in 0..due.min(2 * FIFO_DEPTH as u32) {
            if self.fifo.len() == FIFO_DEPTH {
                self.overrun = true;
                // FIFO mode stops when full; the stream modes drop the oldest sample.
                if self.fifo_mode() == g::FM_FIFO {
                    break;
                }
                self.fifo.pop_front();
            }
            self.fifo.push_back(sample);
        }
    }

    /// An output register's byte: the FIFO's oldest sample when it is on, which reading its
    /// last byte removes.
    fn output(&mut self, register: u8) -> u8 {
        let index = usize::from(register - g::OUT_X_L);
        let fifo = self.fifo_on();
        let sample = match (fifo, self.fifo.front()) {
            (true, Some(oldest)) => *oldest,
            _ => self.latest,
        };
        let value = sample[index / 2] as u16;
        let high = (index % 2 == 1) != (self.reg(g::CTRL_REG4) & g::BLE != 0);
        if fifo && register == g::OUT_Z_H && self.fifo.pop_front().is_some() {
            self.overrun = false;
        }
        if high { (value >> 8) as u8 } else { value as u8 }
    }

    fn read_register(&mut self, register: u8) -> u8 {
        match register {
            g::OUT_TEMP => {
                // -1 digit per deg C; the data sheet leaves the offset open: 0 at 25 deg C.
                let temperature = self.physics.lock().expect("physics").temperature;
                (25 - temperature).clamp(-128, 127) as i8 as u8
            }
            g::STATUS_REG if !self.powered() => 0,
            // New data on every axis; overrun on every axis after the FIFO overran.
            g::STATUS_REG => 0x0f | if self.overrun { 0xf0 } else { 0 },
            g::OUT_X_L..=g::OUT_Z_H => self.output(register),
            g::FIFO_SRC_REG => {
                let fifo_on = self.fifo_on();
                let level = if fifo_on { self.fifo.len() as u8 } else { 0 };
                let watermark = fifo_on && level >= self.reg(g::FIFO_CTRL_REG) & g::WTM_MASK;
                u8::from(watermark) << 7
                    | u8::from(self.overrun) << 6
                    | u8::from(level == 0) << 5
                    | level.min(g::WTM_MASK)
            }
            g::INT1_SRC => 0,
            _ => self.reg(register),
        }
    }

    fn write_register(&mut self, register: u8, value: u8) {
        let writable = matches!(
            register,
            g::CTRL_REG1..=g::REFERENCE
                | g::FIFO_CTRL_REG
                | g::INT1_CFG
                | g::INT1_TSH_XH..=g::INT1_DURATION
        );
        if !writable {
            return;
        }
        let fifo_was_on = self.fifo_on();
        self.regs[usize::from(register)] = value;
        if register == g::CTRL_REG5 && value & g::BOOT != 0 {
            self.reset();
        } else if fifo_was_on && !self.fifo_on() {
            // Bypass mode, or the FIFO switched off, empties it.
            self.fifo.clear();
            self.overrun = false;
        }
    }
}

impl Device for Gyroscope {
    fn write(&mut self, data: &[u8]) -> Result<(), Nack> {
        self.sample();
        let fifo_on = self.fifo_on();
        let writes =
            register_writes(&mut self.pointer, data, |register| gyro_next(register, fifo_on))?;
        for (register, value) in writes {
            self.write_register(register, value);
        }
        Ok(())
    }

    fn read(&mut self, buf: &mut [u8]) -> Result<(), Nack> {
        self.sample();
        for byte in buf {
            let register = self.pointer.register;
            *byte = self.read_register(register);
            let next = gyro_next(register, self.fifo_on());
            self.pointer.advance(next);
        }
        Ok(())
    }
}

/// The LIS3DH's registers (data sheet DocID17530).
mod a {
    pub const WHO_AM_I: u8 = 0x0f;
    pub const CTRL_REG1: u8 = 0x20;
    pub const CTRL_REG6: u8 = 0x25;
    pub const STATUS_REG: u8 = 0x27;
    pub const OUT_X_L: u8 = 0x28;
    pub const OUT_Z_H: u8 = 0x2d;

    pub const ID: u8 = 0x33;
    pub const CTRL_REG1_DEFAULT: u8 = 0x07;
    /// CTRL_REG1: the output data rate (top four bits), 0 = power-down.
    pub const ODR_SHIFT: u8 = 4;
}

/// The accelerometer: ST's LIS3DH register map, at +-2 g (1 mg per digit, left-justified).
pub struct Accelerometer {
    regs: [u8; REGISTERS],
    pointer: Pointer,
    physics: SharedPhysics,
}

impl Accelerometer {
    pub fn new(physics: SharedPhysics) -> Self {
        let mut regs = [0; REGISTERS];
        regs[usize::from(a::WHO_AM_I)] = a::ID;
        regs[usize::from(a::CTRL_REG1)] = a::CTRL_REG1_DEFAULT;
        Self { regs, pointer: Pointer::default(), physics }
    }

    fn powered(&self) -> bool {
        self.regs[usize::from(a::CTRL_REG1)] >> a::ODR_SHIFT != 0
    }

    fn read_register(&self, register: u8) -> u8 {
        match register {
            a::STATUS_REG => {
                if self.powered() {
                    0x0f
                } else {
                    0
                }
            }
            a::OUT_X_L..=a::OUT_Z_H if !self.powered() => 0,
            a::OUT_X_L..=a::OUT_Z_H => {
                let index = usize::from(register - a::OUT_X_L);
                let mg = self.physics.lock().expect("physics").accel_mg[index / 2];
                let value = (mg.clamp(-2048, 2047) * 16) as u16;
                if index % 2 == 1 { (value >> 8) as u8 } else { value as u8 }
            }
            _ => self.regs[usize::from(register)],
        }
    }
}

impl Device for Accelerometer {
    fn write(&mut self, data: &[u8]) -> Result<(), Nack> {
        for (register, value) in register_writes(&mut self.pointer, data, |register| register + 1)?
        {
            if (a::CTRL_REG1..=a::CTRL_REG6).contains(&register) {
                self.regs[usize::from(register)] = value;
            }
        }
        Ok(())
    }

    fn read(&mut self, buf: &mut [u8]) -> Result<(), Nack> {
        for byte in buf {
            *byte = self.read_register(self.pointer.register);
            self.pointer.advance(self.pointer.register + 1);
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU64, Ordering};

    /// A clock the test moves, in milliseconds.
    fn test_clock() -> (Arc<AtomicU64>, Clock) {
        let ms = Arc::new(AtomicU64::new(0));
        let read = Arc::clone(&ms);
        (ms, Box::new(move || Duration::from_millis(read.load(Ordering::Relaxed))))
    }

    fn read(device: &mut dyn Device, register: u8, len: usize) -> Vec<u8> {
        let address = if len > 1 { register | AUTO_INCREMENT } else { register };
        device.write(&[address]).unwrap();
        let mut buf = vec![0; len];
        device.read(&mut buf).unwrap();
        buf
    }

    fn turning(mdps: [i32; 3]) -> SharedPhysics {
        Arc::new(Mutex::new(Physics { rate_mdps: mdps, ..Physics::default() }))
    }

    #[test]
    fn the_gyroscope_identifies_itself_and_keeps_its_settings() {
        let (_, clock) = test_clock();
        let mut gyro = Gyroscope::new(turning([0; 3]), clock);
        assert_eq!(read(&mut gyro, g::WHO_AM_I, 1), [0xd3]);
        assert_eq!(read(&mut gyro, g::CTRL_REG1, 1), [0x07]);
        // Control and threshold registers read back what was written; read-only ones don't
        // change.
        gyro.write(&[g::CTRL_REG1 | AUTO_INCREMENT, 0x0f, 0x01, 0x08, 0x10, 0x40]).unwrap();
        assert_eq!(read(&mut gyro, g::CTRL_REG1, 5), [0x0f, 0x01, 0x08, 0x10, 0x40]);
        gyro.write(&[g::WHO_AM_I, 0x00]).unwrap();
        assert_eq!(read(&mut gyro, g::WHO_AM_I, 1), [0xd3]);
        // BOOT reloads the defaults.
        gyro.write(&[g::CTRL_REG5, g::BOOT]).unwrap();
        assert_eq!(read(&mut gyro, g::CTRL_REG1, 1), [0x07]);
    }

    #[test]
    fn the_fifo_collects_samples_at_the_output_data_rate() {
        let (ms, clock) = test_clock();
        // 8.75 mdps per digit: 87.5 dps is 10000 digits.
        let mut gyro = Gyroscope::new(turning([87_500, -8_750, 0]), clock);
        gyro.write(&[g::CTRL_REG1, 0x0f]).unwrap(); // 100 Hz, powered, all axes
        gyro.write(&[g::CTRL_REG5, g::FIFO_EN]).unwrap();
        gyro.write(&[g::FIFO_CTRL_REG, 2 << g::FM_SHIFT | 5]).unwrap(); // stream, watermark 5
        ms.store(50, Ordering::Relaxed);
        assert_eq!(read(&mut gyro, g::FIFO_SRC_REG, 1), [0x80 | 5]);
        // Two samples in one burst: the address wraps from OUT_Z_H to OUT_X_L.
        let samples = read(&mut gyro, g::OUT_X_L, 12);
        assert_eq!(&samples[..6], &[0x10, 0x27, 0x18, 0xfc, 0, 0]);
        assert_eq!(&samples[6..], &samples[..6]);
        assert_eq!(read(&mut gyro, g::FIFO_SRC_REG, 1), [3]);
        // A second without reading overruns the 32 samples.
        ms.store(1050, Ordering::Relaxed);
        assert_eq!(read(&mut gyro, g::FIFO_SRC_REG, 1), [0x80 | 0x40 | 0x1f]);
        assert_eq!(read(&mut gyro, g::STATUS_REG, 1), [0xff]);
        // Bypass empties it.
        gyro.write(&[g::FIFO_CTRL_REG, 0]).unwrap();
        assert_eq!(read(&mut gyro, g::FIFO_SRC_REG, 1), [0x20]);
        // Big-endian outputs.
        gyro.write(&[g::CTRL_REG4, g::BLE]).unwrap();
        ms.store(1060, Ordering::Relaxed);
        assert_eq!(read(&mut gyro, g::OUT_X_L, 2), [0x27, 0x10]);
    }

    #[test]
    fn a_powered_down_gyroscope_takes_no_samples() {
        let (ms, clock) = test_clock();
        let mut gyro = Gyroscope::new(turning([1000; 3]), clock);
        gyro.write(&[g::CTRL_REG5, g::FIFO_EN]).unwrap();
        gyro.write(&[g::FIFO_CTRL_REG, 1 << g::FM_SHIFT]).unwrap();
        ms.store(500, Ordering::Relaxed);
        // Empty, at its watermark of 0.
        assert_eq!(read(&mut gyro, g::FIFO_SRC_REG, 1), [0xa0]);
        assert_eq!(read(&mut gyro, g::STATUS_REG, 1), [0]);
        // A write without even a register address isn't acknowledged.
        assert!(gyro.write(&[]).is_err());
    }

    #[test]
    fn the_accelerometer_feels_gravity() {
        let physics = Arc::new(Mutex::new(Physics::default()));
        let mut accel = Accelerometer::new(Arc::clone(&physics));
        assert_eq!(read(&mut accel, a::WHO_AM_I, 1), [0x33]);
        assert_eq!(read(&mut accel, a::OUT_X_L, 6), [0; 6]);
        accel.write(&[a::CTRL_REG1, 0x57]).unwrap(); // 100 Hz
        // -1000 mg left-justified: -16000 = 0xc180.
        assert_eq!(read(&mut accel, a::OUT_X_L, 6), [0, 0, 0, 0, 0x80, 0xc1]);
        physics.lock().unwrap().accel_mg = [250, 0, -1000];
        assert_eq!(read(&mut accel, a::OUT_X_L, 2), [0xa0, 0x0f]);
    }
}
