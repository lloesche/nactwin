//! nac-sound-test: tests the streams of the guest kernel's sound cards (the `nac-audio` driver,
//! `emu/kernel/nac-audio.patch`) through their PCM devices, without the firmware's ALSA library.
//!
//! ```text
//! nac-sound-test
//! ```
//!
//! Each stream has to run at its pace while another program is refused it, and be free again once
//! closed. Playback is silence. A stream some program of the unit holds is skipped. It prints
//! each check and fails if one does. See `docs/sound.md`.

mod pcm;

use std::io;
use std::process::ExitCode;
use std::time::Duration;

use pcm::{Direction, Pcm};

/// The streams the unit's firmware uses, by card id, device and direction, with a rate they take.
const STREAMS: [(&str, u32, Direction, u32); 8] = [
    ("imxesai", 0, Direction::Playback, 48_000),
    ("imxesai", 1, Direction::Playback, 48_000),
    ("soundbluetooth", 0, Direction::Playback, 8_000),
    ("soundtexttospee", 0, Direction::Playback, 48_000),
    ("soundsoundgener", 0, Direction::Playback, 48_000),
    ("imxesai", 2, Direction::Capture, 48_000),
    ("soundbluetooth", 0, Direction::Capture, 8_000),
    // The microphone, as speech recognition opens it.
    ("soundsoundgener", 1, Direction::Capture, 16_000),
];
/// How long a running stream may take to have room, or data, for the next period.
const STALLED: Duration = Duration::from_secs(2);

fn main() -> ExitCode {
    let mut failed = 0;
    for (card, device, direction, rate) in STREAMS {
        let stream = format!("{card},{device} {direction:?}");
        let verdict = match check(card, device, direction, rate) {
            Ok(Outcome::Passed) => "ok".to_owned(),
            Ok(Outcome::InUse) => "skipped (in use)".to_owned(),
            Ok(Outcome::Shared) => "FAILED: a second program could open it".to_owned(),
            Err(err) => format!("FAILED: {err}"),
        };
        failed += usize::from(verdict.starts_with("FAILED"));
        println!("{stream}: {verdict}");
    }
    if failed == 0 { ExitCode::SUCCESS } else { ExitCode::FAILURE }
}

enum Outcome {
    Passed,
    /// Another program held the stream from the start.
    InUse,
    /// The stream could be opened twice.
    Shared,
}

fn check(card: &str, device: u32, direction: Direction, rate: u32) -> io::Result<Outcome> {
    let open = || Pcm::open(card, device, direction);
    // Twice: a closed stream has to work for the next program too.
    for _ in 0..2 {
        let first = match open() {
            Err(err) if is_busy(&err) => return Ok(Outcome::InUse),
            first => first?,
        };
        // As on the unit, a stream has one user; refusing the second must not disturb the first.
        match open() {
            Err(err) if is_busy(&err) => {}
            Err(err) => return Err(err),
            Ok(_) => return Ok(Outcome::Shared),
        }
        first.run_for_a_second(rate, STALLED)?;
    }
    Ok(Outcome::Passed)
}

fn is_busy(err: &io::Error) -> bool {
    err.raw_os_error() == Some(libc::EBUSY)
}
