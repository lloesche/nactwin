//! Where the radio's sound goes: the PC's default output device, or a WAV file (to listen to a
//! test run afterwards, headless).

use std::collections::VecDeque;
use std::fs::File;
use std::io::{self, BufWriter, Seek, SeekFrom, Write};
use std::path::Path;
use std::sync::{Arc, Mutex, PoisonError};
use std::thread;
use std::time::{Duration, Instant};

use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use cpal::{FromSample, SizedSample};

/// Takes stereo frames (interleaved, -1..1) at its rate.
pub trait Sink {
    /// Frames a second.
    fn rate(&self) -> u32;
    /// Plays `frames`; may block until there is room, which paces the caller in real time (an
    /// output that takes nothing for long is an error).
    fn play(&mut self, frames: &[f32]) -> io::Result<()>;
    /// Drops what is queued and not yet heard (the radio switched).
    fn flush(&mut self) {}
}

/// How much sound the speakers queue (s): enough to bridge the network's hiccups, little
/// enough that a switch of station is heard at once.
const QUEUE: f32 = 0.4;
/// How long the device may take no sound before it counts as gone.
const STUCK: Duration = Duration::from_secs(2);

/// The PC's default output device.
pub struct Speakers {
    rate: u32,
    queue: Arc<Mutex<VecDeque<f32>>>,
    limit: usize,
    /// Plays while it exists; it stays on the thread that made it.
    _stream: cpal::Stream,
}

impl Speakers {
    /// Opens the default output device.
    pub fn open() -> io::Result<Self> {
        let device = cpal::default_host()
            .default_output_device()
            .ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "no output device"))?;
        let config = device.default_output_config().map_err(io::Error::other)?;
        let rate = config.sample_rate().0;
        let channels = usize::from(config.channels());
        let queue = Arc::new(Mutex::new(VecDeque::new()));
        let stream = match config.sample_format() {
            cpal::SampleFormat::F32 => build::<f32>(&device, &config.into(), channels, &queue),
            cpal::SampleFormat::I16 => build::<i16>(&device, &config.into(), channels, &queue),
            cpal::SampleFormat::U16 => build::<u16>(&device, &config.into(), channels, &queue),
            other => return Err(io::Error::other(format!("output sample format {other}"))),
        }?;
        stream.play().map_err(io::Error::other)?;
        let limit = (rate as f32 * QUEUE) as usize * 2;
        Ok(Speakers { rate, queue, limit, _stream: stream })
    }

    fn queue(&self) -> std::sync::MutexGuard<'_, VecDeque<f32>> {
        self.queue.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

/// An output stream playing from `queue`: left and right on the first two channels, their mix
/// on any others, silence when the queue runs dry.
fn build<T: SizedSample + FromSample<f32>>(
    device: &cpal::Device,
    config: &cpal::StreamConfig,
    channels: usize,
    queue: &Arc<Mutex<VecDeque<f32>>>,
) -> io::Result<cpal::Stream> {
    let queue = Arc::clone(queue);
    device
        .build_output_stream(
            config,
            move |data: &mut [T], _| {
                let mut queue = queue.lock().unwrap_or_else(PoisonError::into_inner);
                for frame in data.chunks_mut(channels) {
                    let (left, right) = match (queue.pop_front(), queue.pop_front()) {
                        (Some(left), Some(right)) => (left, right),
                        _ => (0.0, 0.0),
                    };
                    for (channel, sample) in frame.iter_mut().enumerate() {
                        let value = match (channels, channel) {
                            (1, _) => (left + right) / 2.0,
                            (_, 0) => left,
                            (_, 1) => right,
                            _ => (left + right) / 2.0,
                        };
                        *sample = T::from_sample(value);
                    }
                }
            },
            |err| log::warn!("radio: the output device: {err}"),
            None,
        )
        .map_err(io::Error::other)
}

impl Sink for Speakers {
    fn rate(&self) -> u32 {
        self.rate
    }

    fn play(&mut self, frames: &[f32]) -> io::Result<()> {
        let waiting = Instant::now();
        while self.queue().len() > self.limit {
            if waiting.elapsed() > STUCK {
                return Err(io::Error::new(
                    io::ErrorKind::TimedOut,
                    "the output device takes no sound",
                ));
            }
            thread::sleep(Duration::from_millis(10));
        }
        self.queue().extend(frames);
        Ok(())
    }

    fn flush(&mut self) {
        self.queue().clear();
    }
}

/// The rate of recordings.
const RECORDING_RATE: u32 = 48_000;

/// A WAV file (16-bit stereo, 48 kHz) of everything played, its header kept up to date so that
/// it is whole whenever the recording stops.
pub struct Recorder {
    file: BufWriter<File>,
    data_bytes: u32,
}

impl Recorder {
    pub fn create(path: &Path) -> io::Result<Self> {
        let mut file = BufWriter::new(File::create(path)?);
        file.write_all(&wav_header(0))?;
        Ok(Recorder { file, data_bytes: 0 })
    }
}

impl Sink for Recorder {
    fn rate(&self) -> u32 {
        RECORDING_RATE
    }

    fn play(&mut self, frames: &[f32]) -> io::Result<()> {
        let bytes: Vec<u8> = frames
            .iter()
            .flat_map(|&sample| ((sample.clamp(-1.0, 1.0) * 32_767.0) as i16).to_le_bytes())
            .collect();
        self.file.write_all(&bytes)?;
        self.data_bytes = self.data_bytes.saturating_add(bytes.len() as u32);
        self.file.seek(SeekFrom::Start(0))?;
        self.file.write_all(&wav_header(self.data_bytes))?;
        self.file.seek(SeekFrom::End(0))?;
        self.file.flush()
    }
}

/// A WAV header for `data_bytes` of 16-bit stereo at [`RECORDING_RATE`].
fn wav_header(data_bytes: u32) -> [u8; 44] {
    let mut header = [0; 44];
    let mut at = 0;
    let mut put = |bytes: &[u8]| {
        header[at..at + bytes.len()].copy_from_slice(bytes);
        at += bytes.len();
    };
    let (channels, bits) = (2u16, 16u16);
    let block = channels * bits / 8;
    put(b"RIFF");
    put(&(36 + data_bytes).to_le_bytes());
    put(b"WAVEfmt ");
    put(&16u32.to_le_bytes());
    put(&1u16.to_le_bytes());
    put(&channels.to_le_bytes());
    put(&RECORDING_RATE.to_le_bytes());
    put(&(RECORDING_RATE * u32::from(block)).to_le_bytes());
    put(&block.to_le_bytes());
    put(&bits.to_le_bytes());
    put(b"data");
    put(&data_bytes.to_le_bytes());
    header
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_recording_is_a_whole_wav_file_at_any_time() {
        let dir = std::env::temp_dir().join(format!("nac-broadcast-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("recording.wav");
        let mut recorder = Recorder::create(&path).unwrap();
        recorder.play(&[0.5, -0.5, 1.5, 0.0]).unwrap();
        let bytes = std::fs::read(&path).unwrap();
        assert_eq!(&bytes[..4], b"RIFF");
        assert_eq!(u32::from_le_bytes(bytes[4..8].try_into().unwrap()), 36 + 8);
        assert_eq!(u32::from_le_bytes(bytes[24..28].try_into().unwrap()), 48_000);
        assert_eq!(u32::from_le_bytes(bytes[40..44].try_into().unwrap()), 8);
        let samples: Vec<i16> =
            bytes[44..].chunks(2).map(|b| i16::from_le_bytes([b[0], b[1]])).collect();
        assert_eq!(samples, [16_383, -16_383, 32_767, 0]);
        drop(recorder);
        std::fs::remove_dir_all(dir).unwrap();
    }
}
