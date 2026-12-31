//! The microphone's level: what is written to `/dev/nac_mic` has to come back unchanged, from the
//! driver and through the firmware's `pcm.voice`, which speech recognition records from.

use std::fs;
use std::io;
use std::path::Path;
use std::process::Command;
use std::time::Duration;

use crate::pcm::{Direction, Pcm, Sample};

/// The microphone's card, device and rate.
pub const CARD: &str = "soundsoundgener";
pub const DEVICE: u32 = 1;
pub const RATE: u32 = 16_000;

/// Takes 16 kHz mono `S16_LE` audio and plays it into the microphone's stream.
const INJECT: &str = "/dev/nac_mic";
/// The firmware's recorder, a program of its ALSA library, which alone knows `pcm.voice`.
const ARECORD: &str = "/usr/bin/arecord";
/// Repeated to a fifth of a second: quiet, moderate and full-scale samples. None is zero, which
/// tells them from the silence around them.
const PATTERN: [Sample; 8] = [1, -1, 0x100, -0x100, 0x1000, -0x1000, Sample::MAX, Sample::MIN];

/// Records the injected audio from the driver.
pub fn check_driver(stalled: Duration) -> io::Result<()> {
    let microphone = Pcm::open(CARD, DEVICE, Direction::Capture)?;
    let injected = inject()?;
    compare(&injected, &microphone.run_for_a_second(RATE, 1, RATE / 25, stalled)?)
}

/// Whether the system has the firmware's recorder (a bare kernel doesn't).
pub fn has_voice() -> bool {
    Path::new(ARECORD).exists()
}

/// Records the injected audio from `pcm.voice`.
pub fn check_voice() -> io::Result<()> {
    // Fails if the stream is still held, which arecord would only tell in words.
    drop(Pcm::open(CARD, DEVICE, Direction::Capture)?);
    let injected = inject()?;
    let rate = RATE.to_string();
    let output = Command::new(ARECORD)
        .args(["-q", "-D", "voice", "-t", "raw", "-f", "S16_LE", "-c", "1", "-d", "1", "-r", &rate])
        .output()?;
    if !output.status.success() {
        let message = String::from_utf8_lossy(&output.stderr);
        return Err(io::Error::other(format!("arecord: {}", message.trim())));
    }
    let samples = output.stdout.as_chunks().0.iter().map(|&bytes| Sample::from_le_bytes(bytes));
    compare(&injected, &samples.collect::<Vec<_>>())
}

/// Queues the test audio for the next recording and returns it.
fn inject() -> io::Result<Vec<Sample>> {
    let samples = PATTERN.repeat(RATE as usize / 5 / PATTERN.len());
    let bytes: Vec<u8> = samples.iter().flat_map(|sample| sample.to_le_bytes()).collect();
    fs::write(INJECT, bytes)?;
    Ok(samples)
}

/// Expects `recorded` to be `injected` after any silence; what follows it doesn't matter.
fn compare(injected: &[Sample], recorded: &[Sample]) -> io::Result<()> {
    let start = recorded.iter().position(|&sample| sample != 0);
    let recorded = start.map_or(&[][..], |start| &recorded[start..]);
    if recorded.len() < injected.len() {
        let (got, all) = (recorded.len(), injected.len());
        return Err(io::Error::other(format!("only {got} of {all} samples came back")));
    }
    match injected.iter().zip(recorded).position(|(injected, recorded)| injected != recorded) {
        None => Ok(()),
        Some(at) => Err(io::Error::other(format!(
            "sample {at} came back as {} instead of {}",
            recorded[at], injected[at]
        ))),
    }
}
