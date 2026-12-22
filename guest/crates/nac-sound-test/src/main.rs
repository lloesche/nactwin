//! nac-sound-test: tests the streams of the guest kernel's sound cards (the `nac-audio` driver,
//! `emu/kernel/nac-audio.patch`) through their PCM devices, without the firmware's ALSA library.
//!
//! ```text
//! nac-sound-test
//! ```
//!
//! Each stream has to run at its pace while another program is refused it, and be free again once
//! closed. Playback is silence. A stream some program of the unit holds is skipped. Audio injected
//! into the microphone has to come back at its level. It prints each check and fails if one does.
//! See `docs/sound.md`.

mod mic;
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
    (mic::CARD, mic::DEVICE, Direction::Capture, mic::RATE),
];
/// How long a running stream may take to have room, or data, for the next period.
const STALLED: Duration = Duration::from_secs(2);

fn main() -> ExitCode {
    let mut failed = false;
    let mut report = |check: &str, result: io::Result<Outcome>| {
        let verdict = match result {
            Ok(Outcome::Passed) => "ok".to_owned(),
            Ok(Outcome::Skipped(why)) => format!("skipped ({why})"),
            Err(err) if is_busy(&err) => "skipped (in use)".to_owned(),
            Err(err) => {
                failed = true;
                format!("FAILED: {err}")
            }
        };
        println!("{check}: {verdict}");
    };
    for (card, device, direction, rate) in STREAMS {
        let check = format!("{card},{device} {direction:?}");
        report(&check, check_stream(card, device, direction, rate));
    }
    report("microphone level", mic::check_driver(STALLED).map(|()| Outcome::Passed));
    let voice = if mic::has_voice() {
        mic::check_voice().map(|()| Outcome::Passed)
    } else {
        Ok(Outcome::Skipped("no arecord"))
    };
    report("microphone level through pcm.voice", voice);
    if failed { ExitCode::FAILURE } else { ExitCode::SUCCESS }
}

enum Outcome {
    Passed,
    Skipped(&'static str),
}

/// Fails with `EBUSY` if another program holds the stream from the start.
fn check_stream(card: &str, device: u32, direction: Direction, rate: u32) -> io::Result<Outcome> {
    let open = || Pcm::open(card, device, direction);
    // Twice: a closed stream has to work for the next program too.
    for _ in 0..2 {
        let first = open()?;
        // As on the unit, a stream has one user; refusing the second must not disturb the first.
        match open() {
            Err(err) if is_busy(&err) => {}
            Err(err) => return Err(err),
            Ok(_) => return Err(io::Error::other("a second program could open it")),
        }
        first.run_for_a_second(rate, STALLED)?;
    }
    Ok(Outcome::Passed)
}

fn is_busy(err: &io::Error) -> bool {
    err.raw_os_error() == Some(libc::EBUSY)
}
