//! The radio's sound: the live stream of the station the unit's radio plays, as its tuner
//! receives it.
//!
//! On the unit the first tuner's audio goes into the Dirana3's DSP, which mixes it to the
//! outputs as the firmware set it (source, volume, mute); none of it passes the i.MX. The
//! emulated DSP is a register model, so the host stands in for that path: the [`Player`] plays
//! the stream of the station the first tuner receives ([`decode`]), as loud as every other
//! ([`loudness`]), conditioned by the reception ([`condition`]) and the unit's volume, on the
//! PC's output or into a recording ([`sink`]), beside what QEMU plays of the i.MX's sound cards.
//! A change of station stops one stream and starts the next. Between FM stations the tuner still
//! hisses.

pub mod condition;
pub mod decode;
pub mod icy;
pub mod loudness;
pub mod resample;
pub mod sink;

use std::path::PathBuf;
use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError};
use std::thread;
use std::time::{Duration, Instant};

use nac_dirana::stations::Band;

pub use condition::Reception;

use self::condition::Conditioner;
use self::loudness::Leveller;
use self::resample::Resampler;
use self::sink::{Recorder, Sink, Speakers};
use crate::http::{self, Timeouts};
use crate::streams::Directory;

/// Between stations the FM receiver has no programme above the noise.
const FM_NOISE: Reception = Reception { band: Band::Fm, snr: 0.0 };
/// Short blocks keep changes to the volume responsive.
const BLOCKS_PER_SECOND: u32 = 50;
/// Keep half the speaker queue filled so a late wakeup leaves no gap in the hiss.
const NOISE_LEAD: Duration = Duration::from_millis(200);

/// Where the radio's sound goes.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Output {
    /// The PC's default output device.
    Speakers,
    /// A WAV file.
    Record(PathBuf),
}

/// What the first tuner sends to the amplifier.
#[derive(Clone, Debug, PartialEq)]
pub enum Tuning {
    /// A programme by its name in the stream directory, as received.
    Station { programme: String, reception: Reception },
    /// The hiss between FM stations.
    Noise,
}

impl Tuning {
    fn reception(&self) -> Reception {
        match self {
            Tuning::Station { reception, .. } => *reception,
            Tuning::Noise => FM_NOISE,
        }
    }
}

/// Takes the titles a stream announces: the programme and its title.
pub type TitleHandler = Arc<dyn Fn(&str, &str) + Send + Sync>;

/// Plays the radio's station, on a thread of its own.
pub struct Player {
    shared: Arc<Shared>,
}

struct Shared {
    state: Mutex<State>,
    changed: Condvar,
}

#[derive(Default)]
struct State {
    tuning: Option<Tuning>,
    /// The volume (linear).
    gain: f32,
    /// Counts the changes of programme: a stream plays while it is the same.
    generation: u64,
    closed: bool,
}

impl State {
    /// A change in the reception of the same programme leaves its stream running.
    fn tune(&mut self, tuning: Option<Tuning>) {
        let changed = match (&self.tuning, &tuning) {
            (
                Some(Tuning::Station { programme: a, .. }),
                Some(Tuning::Station { programme: b, .. }),
            ) => a != b,
            _ => self.tuning != tuning,
        };
        if changed {
            self.generation += 1;
        }
        self.tuning = tuning;
    }

    /// Whether the programme tuned as `generation` is still wanted.
    fn wants(&self, generation: u64) -> bool {
        self.generation == generation && !self.closed
    }
}

impl Shared {
    fn state(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

impl Player {
    /// Starts the player, its sound to `output`, finding streams in `directory`; the titles
    /// the streams announce go to `titles`.
    pub fn spawn(output: Output, directory: Directory, titles: TitleHandler) -> Self {
        // Starts silent (gain 0.0), matching `Primary::RESET` until the DSP reports volume.
        let shared =
            Arc::new(Shared { state: Mutex::new(State::default()), changed: Condvar::new() });
        let player = Arc::clone(&shared);
        let spawned = thread::Builder::new().name("radio sound".into()).spawn(move || {
            let (sink, lead) = match &output {
                Output::Speakers => {
                    (Speakers::open().map(|s| Box::new(s) as Box<dyn Sink>), NOISE_LEAD)
                }
                Output::Record(path) => {
                    (Recorder::create(path).map(|r| Box::new(r) as Box<dyn Sink>), Duration::ZERO)
                }
            };
            let sink = sink.unwrap_or_else(|err| {
                log::error!("the radio's sound output ({output:?}): {err}");
                Box::new(Nowhere)
            });
            run(&player, sink, lead, directory, &titles);
            log::info!("radio: the sound stopped");
        });
        if let Err(err) = spawned {
            log::error!("starting the radio's sound: {err}");
        }
        Player { shared }
    }

    /// The radio plays `tuning` from now on (`None`: nothing). A new programme starts its
    /// stream; the same one goes on, received as `tuning` says.
    pub fn tune(&self, tuning: Option<Tuning>) {
        self.shared.state().tune(tuning);
        self.shared.changed.notify_all();
    }

    /// The volume (linear, 1 for full).
    pub fn set_gain(&self, gain: f32) {
        self.shared.state().gain = gain.clamp(0.0, 1.0);
    }
}

impl Drop for Player {
    fn drop(&mut self) {
        self.shared.state().closed = true;
        self.shared.changed.notify_all();
    }
}

/// A sink that drops the sound, where no output could be opened.
struct Nowhere;

impl Sink for Nowhere {
    fn rate(&self) -> u32 {
        48_000
    }

    fn play(&mut self, _frames: &[f32]) -> std::io::Result<()> {
        thread::sleep(Duration::from_millis(20));
        Ok(())
    }
}

/// The player's thread: plays a station or the hiss between FM stations.
fn run(
    shared: &Arc<Shared>,
    sink: Box<dyn Sink>,
    lead: Duration,
    directory: Directory,
    titles: &TitleHandler,
) {
    let agent = http::agent(Timeouts {
        connect: Duration::from_secs(10),
        response: Duration::from_secs(10),
        whole: None,
    });
    let mut radio = Radio { sink, directory, agent, titles: Arc::clone(titles) };
    loop {
        let (tuning, generation) = {
            let mut state = shared.state();
            loop {
                if state.closed {
                    return;
                }
                if let Some(tuning) = &state.tuning {
                    break (tuning.clone(), state.generation);
                }
                state = shared.changed.wait(state).unwrap_or_else(PoisonError::into_inner);
            }
        };
        radio.sink.flush();
        match tuning {
            Tuning::Station { programme, .. } => radio.station(shared, generation, &programme),
            Tuning::Noise => radio.noise(shared, generation, lead),
        }
    }
}

impl Shared {
    /// Whether the programme tuned as `generation` is still wanted.
    fn wants(&self, generation: u64) -> bool {
        self.state().wants(generation)
    }

    /// How the tuning at `generation` sounds now, while it is wanted.
    fn playing(&self, generation: u64) -> Option<(Reception, f32)> {
        let state = self.state();
        let tuning = state.tuning.as_ref()?;
        state.wants(generation).then_some((tuning.reception(), state.gain))
    }
}

/// How a programme's stream went.
enum Outcome {
    /// It played, then ended.
    Played,
    /// It couldn't be found or fetched, or played nothing.
    Failed,
    /// The programme has no stream.
    Nothing,
}

/// What the player's thread plays with.
struct Radio {
    sink: Box<dyn Sink>,
    directory: Directory,
    agent: ureq::Agent,
    titles: TitleHandler,
}

impl Radio {
    /// Keeps the stream playing while its programme is tuned.
    fn station(&mut self, shared: &Arc<Shared>, generation: u64, programme: &str) {
        let mut retry = Retry::default();
        // Kept when the stream is fetched again: the station is as loud as before.
        let mut leveller = Leveller::new(self.sink.rate());
        while shared.wants(generation) {
            match self.play(shared, generation, programme, &mut leveller) {
                // it ended or stalled after playing: try again soon
                Outcome::Played => retry = Retry::default(),
                Outcome::Failed => {
                    if retry.failed() {
                        // a stream that keeps failing may have moved: look it up again
                        if let Err(err) = self.directory.forget(programme) {
                            log::warn!("radio: {err}");
                        }
                    }
                }
                Outcome::Nothing => retry.give_up(),
            }
            let wanted = |state: &mut State| state.wants(generation);
            drop(shared.changed.wait_timeout_while(shared.state(), retry.wait, wanted));
        }
    }

    /// The receiver supplies its own noise. Pace it even when the sink is a recording.
    fn noise(&mut self, shared: &Shared, generation: u64, lead: Duration) {
        let rate = self.sink.rate();
        let mut conditioner = Conditioner::new(rate);
        let period = Duration::from_secs(1) / BLOCKS_PER_SECOND;
        let mut frames = vec![0.0; (rate / BLOCKS_PER_SECOND) as usize * 2];
        let mut next = Instant::now();
        let wanted = |state: &mut State| state.wants(generation);
        while let Some((reception, gain)) = shared.playing(generation) {
            frames.fill(0.0);
            conditioner.apply(&mut frames, reception, gain);
            let wait = match self.sink.play(&frames) {
                Ok(()) => {
                    next = (next + period).max(Instant::now());
                    next.saturating_duration_since(Instant::now() + lead)
                }
                Err(err) => {
                    log::error!("radio: the sound output: {err}");
                    next = Instant::now() + RETRY_FIRST;
                    RETRY_FIRST
                }
            };
            drop(shared.changed.wait_timeout_while(shared.state(), wait, wanted));
        }
    }

    /// Plays `programme`'s stream while it is wanted (tuned as `generation`).
    fn play(
        &mut self,
        shared: &Arc<Shared>,
        generation: u64,
        programme: &str,
        leveller: &mut Leveller,
    ) -> Outcome {
        let stream = match self.directory.stream(programme) {
            Ok(Some(stream)) => stream,
            Ok(None) => {
                log::info!("radio: no stream known for {programme}");
                return Outcome::Nothing;
            }
            Err(err) => {
                log::warn!("radio: looking up {programme}'s stream: {err}");
                return Outcome::Failed;
            }
        };
        log::info!("radio: playing {programme} ({})", stream.url);
        let (named, handler) = (programme.to_owned(), Arc::clone(&self.titles));
        let title = move |title: String| handler(&named, &title);
        let watched = Arc::clone(shared);
        let cancelled: decode::Cancelled = Arc::new(move || !watched.wants(generation));
        let sink = self.sink.as_mut();
        let mut resampler: Option<(u32, Resampler)> = None;
        let mut conditioner = Conditioner::new(sink.rate());
        let (mut frames, mut played) = (Vec::new(), false);
        let result = decode::play(&self.agent, &stream, title, cancelled, |stereo, rate| {
            let Some((reception, gain)) = shared.playing(generation) else { return false };
            let to = sink.rate();
            let resampler = match &mut resampler {
                Some((from, resampler)) if *from == rate => resampler,
                slot => &mut slot.insert((rate, Resampler::new(rate, to))).1,
            };
            frames.clear();
            resampler.process(stereo, &mut frames);
            leveller.apply(&mut frames);
            conditioner.apply(&mut frames, reception, gain);
            match sink.play(&frames) {
                Ok(()) => {
                    played = true;
                    true
                }
                Err(err) => {
                    log::error!("radio: the sound output: {err}");
                    false
                }
            }
        });
        if let Err(err) = result {
            log::warn!("radio: {programme}: {err}");
        }
        if played { Outcome::Played } else { Outcome::Failed }
    }
}

/// When to try a programme's stream again: soon, then less and less often.
struct Retry {
    wait: Duration,
    failures: u32,
}

/// The first wait, the longest, and the failures after which the stream is looked up again.
const RETRY_FIRST: Duration = Duration::from_secs(5);
const RETRY_LONGEST: Duration = Duration::from_secs(300);
const FAILURES_TO_FORGET: u32 = 3;

impl Default for Retry {
    fn default() -> Self {
        Retry { wait: RETRY_FIRST, failures: 0 }
    }
}

impl Retry {
    /// Another failure: waits twice as long; true when the stream should be looked up again.
    fn failed(&mut self) -> bool {
        self.failures += 1;
        self.wait = (self.wait * 2).min(RETRY_LONGEST);
        self.failures.is_multiple_of(FAILURES_TO_FORGET)
    }

    /// Nothing to retry: waits until the programme changes.
    fn give_up(&mut self) {
        self.wait = Duration::MAX;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_output_gain_is_clamped_to_full_scale() {
        let state = State { tuning: None, gain: 0.0, generation: 0, closed: false };
        let player = Player {
            shared: Arc::new(Shared { state: Mutex::new(state), changed: Condvar::new() }),
        };
        player.set_gain(1.8);
        assert_eq!(player.shared.state().gain, 1.0);
    }

    #[test]
    fn tuning_between_fm_stations_starts_the_hiss() {
        let mut state = State { tuning: None, gain: 1.0, generation: 0, closed: false };
        state.tune(Some(Tuning::Noise));
        assert!(!state.wants(0));
    }

    #[test]
    fn switching_off_cancels_the_hiss() {
        let mut state =
            State { tuning: Some(Tuning::Noise), gain: 1.0, generation: 0, closed: false };
        state.tune(None);
        assert!(!state.wants(0));
    }

    #[test]
    fn tuning_from_noise_to_a_station_starts_its_stream() {
        let mut state =
            State { tuning: Some(Tuning::Noise), gain: 1.0, generation: 0, closed: false };
        state.tune(Some(Tuning::Station {
            programme: "Twin FM".into(),
            reception: Reception { band: Band::Fm, snr: 30.0 },
        }));
        assert!(!state.wants(0));
    }

    #[test]
    fn changing_reception_keeps_the_same_stream_playing() {
        let station = |snr| Tuning::Station {
            programme: "Twin FM".into(),
            reception: Reception { band: Band::Fm, snr },
        };
        let mut state =
            State { tuning: Some(station(20.0)), gain: 1.0, generation: 0, closed: false };
        state.tune(Some(station(30.0)));
        assert_eq!(state.generation, 0);
        assert_eq!(state.tuning, Some(station(30.0)));
    }

    #[test]
    fn failures_back_off_and_are_looked_up_again_now_and_then() {
        let mut retry = Retry::default();
        let forgets: Vec<bool> = (0..7).map(|_| retry.failed()).collect();
        assert_eq!(forgets, [false, false, true, false, false, true, false]);
        assert_eq!(retry.wait, RETRY_LONGEST);
        let mut fresh = Retry::default();
        fresh.failed();
        assert_eq!(fresh.wait, RETRY_FIRST * 2);
    }
}
