//! An ALSA PCM device, as thin wrappers of its system calls (the kernel's `sound/asound.h`,
//! 64-bit layout).

use std::ffi::{c_long, c_ulong};
use std::fs::{self, File, OpenOptions};
use std::io;
use std::ops::RangeInclusive;
use std::os::fd::AsRawFd;
use std::os::unix::fs::OpenOptionsExt;
use std::time::{Duration, Instant};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Direction {
    Playback,
    Capture,
}

/// Samples are `S16_LE`, interleaved when more than one channel is used.
pub type Sample = i16;

/// `struct snd_interval`: a parameter's range.
#[repr(C)]
#[derive(Clone, Copy)]
struct Interval {
    min: u32,
    max: u32,
    flags: u32,
}

impl Interval {
    const ANY: Self = Self { min: 0, max: u32::MAX, flags: 0 };

    /// One value, a whole number (the `integer` flag).
    fn exactly(value: u32) -> Self {
        Self { min: value, max: value, flags: 1 << 2 }
    }
}

/// `struct snd_mask`: a parameter's choices, a bit each.
type Mask = [u32; 8];

/// `struct snd_pcm_hw_params`.
#[repr(C)]
struct HwParams {
    flags: u32,
    /// Access, format and subformat.
    masks: [Mask; 3],
    reserved_masks: [Mask; 5],
    intervals: [Interval; 12],
    reserved_intervals: [Interval; 9],
    requested: u32,
    changed: u32,
    info: u32,
    sample_bits: u32,
    rate_numerator: u32,
    rate_denominator: u32,
    fifo_size: c_ulong,
    reserved: [u8; 64],
}

/// `SNDRV_PCM_ACCESS_RW_INTERLEAVED`, `SNDRV_PCM_FORMAT_S16_LE`, `SNDRV_PCM_SUBFORMAT_STD`.
const CHOICES: [u32; 3] = [3, 2, 0];
/// The positions of the parameters set here among the intervals.
const CHANNELS: usize = 2;
const RATE: usize = 3;
const PERIOD_SIZE: usize = 5;
const PERIODS: usize = 7;

/// `struct snd_xferi`: frames to write or read.
#[repr(C)]
struct Transfer {
    result: c_long,
    buffer: *mut Sample,
    frames: c_ulong,
}

/// `_IOC(direction, 'A', nr, size)`.
const fn request(direction: u32, nr: u32, size: usize) -> u32 {
    (direction << 30) | ((size as u32) << 16) | ((b'A' as u32) << 8) | nr
}

const HW_PARAMS: u32 = request(3, 0x11, size_of::<HwParams>());
const PREPARE: u32 = request(0, 0x40, 0);
const START: u32 = request(0, 0x42, 0);
const WRITEI_FRAMES: u32 = request(1, 0x50, size_of::<Transfer>());
const READI_FRAMES: u32 = request(2, 0x51, size_of::<Transfer>());

const _: () = assert!(HW_PARAMS == 0xc260_4111 && WRITEI_FRAMES == 0x4018_4150);

/// An open stream. It never blocks in the kernel; [`Pcm::run_for_a_second`] waits by `poll()`.
pub struct Pcm {
    file: File,
    direction: Direction,
}

impl Pcm {
    pub fn open(card: &str, device: u32, direction: Direction) -> io::Result<Self> {
        // /proc/asound/<id> links to the card's folder, card<number>.
        let folder = fs::read_link(format!("/proc/asound/{card}"))?;
        let number = folder.to_string_lossy().trim_start_matches("card").to_owned();
        let suffix = if direction == Direction::Playback { 'p' } else { 'c' };
        let file = OpenOptions::new()
            .read(true)
            .write(true)
            .custom_flags(libc::O_NONBLOCK)
            .open(format!("/dev/snd/pcmC{number}D{device}{suffix}"))?;
        Ok(Self { file, direction })
    }

    /// Plays, or records, a second at `rate` with `channels` channels: several times the stream's
    /// buffer, so it only ends if the stream runs. The stream works in periods of `period` frames.
    /// Fails if it makes no progress for `stalled`, or takes much less or more than the second.
    /// Returns what it recorded, or the silence it played.
    pub fn run_for_a_second(
        &self,
        rate: u32,
        channels: u32,
        period: u32,
        stalled: Duration,
    ) -> io::Result<Vec<Sample>> {
        const PACE: RangeInclusive<Duration> =
            Duration::from_millis(700)..=Duration::from_millis(1500);
        /// The buffer holds a sixth of a second: four of the long periods.
        const BUFFERS_PER_SECOND: u32 = 6;
        let periods = rate / BUFFERS_PER_SECOND / period;
        let ch = channels as usize;
        self.set_parameters(rate, channels, period, periods)?;
        self.control(PREPARE)?;
        match self.direction {
            Direction::Playback => {
                self.transfer(&mut vec![0; (periods * period) as usize * ch], channels, stalled)?;
                // The write above may have started it (the default start threshold).
                match self.control(START) {
                    Err(err) if err.raw_os_error() == Some(libc::EBADFD) => {}
                    started => started?,
                }
            }
            Direction::Capture => self.control(START)?,
        }
        let started = Instant::now();
        let mut second = vec![0; rate as usize * ch];
        for samples in second.chunks_mut(period as usize * ch) {
            self.transfer(samples, channels, stalled)?;
        }
        let took = started.elapsed();
        if !PACE.contains(&took) {
            let problem = format!("a second took {took:.1?} in periods of {period} frames");
            return Err(io::Error::other(problem));
        }
        Ok(second)
    }

    fn set_parameters(
        &self,
        rate: u32,
        channels: u32,
        period: u32,
        periods: u32,
    ) -> io::Result<()> {
        let mut intervals = [Interval::ANY; 12];
        intervals[CHANNELS] = Interval::exactly(channels);
        intervals[RATE] = Interval::exactly(rate);
        intervals[PERIOD_SIZE] = Interval::exactly(period);
        intervals[PERIODS] = Interval::exactly(periods);
        let mut params = HwParams {
            flags: 0,
            masks: CHOICES.map(|choice| [1 << choice, 0, 0, 0, 0, 0, 0, 0]),
            reserved_masks: [[0; 8]; 5],
            intervals,
            reserved_intervals: [Interval { min: 0, max: 0, flags: 0 }; 9],
            requested: u32::MAX,
            changed: 0,
            info: 0,
            sample_bits: 0,
            rate_numerator: 0,
            rate_denominator: 0,
            fifo_size: 0,
            reserved: [0; 64],
        };
        self.ioctl(HW_PARAMS, &mut params)
    }

    /// Writes or reads all of `samples`, waiting up to `stalled` whenever the stream isn't ready.
    fn transfer(&self, samples: &mut [Sample], channels: u32, stalled: Duration) -> io::Result<()> {
        let request = match self.direction {
            Direction::Playback => WRITEI_FRAMES,
            Direction::Capture => READI_FRAMES,
        };
        let ch = channels as usize;
        let total = samples.len() / ch;
        let mut done = 0;
        while done < total {
            let rest = &mut samples[done * ch..];
            let frames = (total - done) as c_ulong;
            let mut transfer = Transfer { result: 0, buffer: rest.as_mut_ptr(), frames };
            match self.ioctl(request, &mut transfer) {
                Ok(()) => done += transfer.result as usize,
                Err(err) if err.kind() == io::ErrorKind::WouldBlock => self.wait(stalled)?,
                Err(err) => return Err(err),
            }
        }
        Ok(())
    }

    fn wait(&self, timeout: Duration) -> io::Result<()> {
        let events =
            if self.direction == Direction::Playback { libc::POLLOUT } else { libc::POLLIN };
        let mut poll = libc::pollfd { fd: self.file.as_raw_fd(), events, revents: 0 };
        // SAFETY: one valid pollfd.
        match unsafe { libc::poll(&mut poll, 1, timeout.as_millis() as libc::c_int) } {
            ..0 => Err(io::Error::last_os_error()),
            0 => Err(io::Error::new(io::ErrorKind::TimedOut, "the stream stands still")),
            _ => Ok(()),
        }
    }

    /// A request without an argument.
    fn control(&self, request: u32) -> io::Result<()> {
        self.ioctl(request, &mut ())
    }

    fn ioctl<T>(&self, request: u32, arg: &mut T) -> io::Result<()> {
        // SAFETY: `arg` is the structure the request number encodes, valid for its duration, as
        // are the samples a transfer points to; a request without an argument ignores it.
        let ret = unsafe { libc::ioctl(self.file.as_raw_fd(), request as _, arg as *mut T) };
        if ret < 0 { Err(io::Error::last_os_error()) } else { Ok(()) }
    }
}
