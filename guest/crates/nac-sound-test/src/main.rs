//! nac-sound-test: tests the streams of the guest kernel's sound cards (the `nac-audio` driver,
//! `emu/kernel/nac-audio.patch`) through their PCM devices, without the firmware's ALSA library.
//!
//! ```text
//! nac-sound-test
//! ```
//!
//! Each stream has to run at its pace while another program is refused it, and be free again once
//! closed. Playback is silence. A stream some program of the unit holds from the start is skipped;
//! one that is busy later fails, as the driver may not have released it. Audio injected into the
//! microphone has to come back at its level. It prints each check and fails if one does. See
//! `docs/sound.md`.

mod mic;
mod pcm;

use std::io;
use std::process::ExitCode;
use std::time::Duration;

use pcm::{Direction, Pcm};

/// The streams the unit's firmware uses besides the microphone, by card id, device, direction,
/// sample rate, and channel count.
const STREAMS: [(&str, u32, Direction, u32, u32); 8] = [
    ("imxesai", 0, Direction::Playback, 48_000, 1),
    ("imxesai", 1, Direction::Playback, 48_000, 1),
    ("soundbluetooth", 0, Direction::Playback, 8_000, 1),
    ("soundtexttospee", 0, Direction::Playback, 48_000, 1),
    ("soundsoundgener", 0, Direction::Playback, 48_000, 1),
    ("imxspdif", 0, Direction::Playback, 48_000, 2),
    ("imxesai", 2, Direction::Capture, 48_000, 1),
    ("soundbluetooth", 0, Direction::Capture, 8_000, 1),
];
/// How long a running stream may take to have room, or data, for the next period.
const STALLED: Duration = Duration::from_secs(2);

fn main() -> ExitCode {
    let mut failed = false;
    let mut report = |check: &str, result: io::Result<Outcome>| {
        let verdict = match result {
            Ok(Outcome::Passed) => "ok".to_owned(),
            Ok(Outcome::Skipped(why)) => format!("skipped ({why})"),
            Err(err) => {
                failed = true;
                format!("FAILED: {err}")
            }
        };
        println!("{check}: {verdict}");
    };
    for (card, device, direction, rate, channels) in STREAMS {
        let check = format!("{card},{device} {direction:?}");
        report(&check, check_stream(card, device, direction, rate, channels));
    }
    let microphone = check_stream(mic::CARD, mic::DEVICE, Direction::Capture, mic::RATE, 1);
    let in_use = matches!(microphone, Ok(Outcome::Skipped(_)));
    report("microphone", microphone);
    // Its level can't be checked while another program records.
    if !in_use {
        report("microphone level", mic::check_driver(STALLED).map(|()| Outcome::Passed));
        let voice = if mic::has_voice() {
            mic::check_voice().map(|()| Outcome::Passed)
        } else {
            Ok(Outcome::Skipped("no arecord"))
        };
        report("microphone level through pcm.voice", voice);
    }
    if failed { ExitCode::FAILURE } else { ExitCode::SUCCESS }
}

enum Outcome {
    Passed,
    Skipped(&'static str),
}

/// Skips the stream only if its very first open is busy. Any later `EBUSY` is a failure: the
/// driver returns it when an earlier release got stuck.
fn check_stream(
    card: &str,
    device: u32,
    direction: Direction,
    rate: u32,
    channels: u32,
) -> io::Result<Outcome> {
    let open = || Pcm::open(card, device, direction);
    // Twice: a closed stream has to work for the next program too. With long periods, and with
    // about the shortest the cards take.
    for (pass, period) in [rate / 25, 96].into_iter().enumerate() {
        let first = match open() {
            Err(err) if pass == 0 && is_busy(&err) => {
                return Ok(Outcome::Skipped("in use"));
            }
            opened => opened?,
        };
        // As on the unit, a stream has one user; refusing the second must not disturb the first.
        match open() {
            Err(err) if is_busy(&err) => {}
            Err(err) => return Err(err),
            Ok(_) => return Err(io::Error::other("a second program could open it")),
        }
        first.run_for_a_second(rate, channels, period, STALLED)?;
    }
    Ok(Outcome::Passed)
}

fn is_busy(err: &io::Error) -> bool {
    err.raw_os_error() == Some(libc::EBUSY)
}
