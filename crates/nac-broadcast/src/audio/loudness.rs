//! Brings every station's stream to one loudness.
//!
//! On air, broadcasting rules limit how loud a station may be. Their web streams have no such
//! limit: they lie up to 10 dB apart, and the loud ones drown other sources at the same volume.
//! The [`Leveller`] measures a stream as it plays and turns it up or down slowly enough to leave
//! the programme's own dynamics alone. Loudness is as in ITU-R BS.1770, but as a running mean
//! with a time constant of half a minute, which leaves out pauses only.

use std::f64::consts::PI;

/// Emulator choice: the loudness every station plays at (LUFS), about that of music streaming.
const TARGET: f64 = -16.0;
/// What a stream counts as before it is measured (LUFS): typical of the stations' streams.
const ASSUMED: f64 = -12.0;
/// The measurement's steps, in a second.
const BLOCKS_PER_SECOND: u32 = 10;
/// The blocks the assumption weighs as much as: few, so it doesn't hold a quiet stream down.
const ASSUMED_BLOCKS: f64 = 3.0;
/// The time constant of the running mean, in blocks: half a minute.
const REMEMBERED_BLOCKS: f64 = 300.0;
/// Quieter blocks (LUFS) are pauses and leave the measurement alone.
const SILENCE: f64 = -50.0;
/// The most a quiet stream is turned up (dB): it limits how loud a sudden change comes out.
const MOST_BOOST: f64 = 6.0;

/// Levels one stream, block after block.
#[derive(Clone, Debug)]
pub struct Leveller {
    weighting: [Weighting; 2],
    /// Frames in a block, and those of the current one so far.
    block: u32,
    frames: u32,
    /// The current block's weighted energy so far.
    energy: f64,
    /// The stream's mean energy, and the blocks it stands for.
    mean: f64,
    blocks: f64,
    /// The gain now, and its change per frame: it moves to its next value over a block.
    gain: f64,
    step: f64,
}

impl Leveller {
    /// For stereo sound at `rate` frames a second.
    pub fn new(rate: u32) -> Self {
        let mean = energy(ASSUMED);
        Leveller {
            weighting: [Weighting::new(rate), Weighting::new(rate)],
            block: rate / BLOCKS_PER_SECOND,
            frames: 0,
            energy: 0.0,
            mean,
            blocks: ASSUMED_BLOCKS,
            gain: gain(mean),
            step: 0.0,
        }
    }

    /// Levels `frames` (stereo, interleaved). Turned up, peaks may exceed full scale; the volume,
    /// which comes after, brings them back below it except near its maximum.
    pub fn apply(&mut self, frames: &mut [f32]) {
        for frame in frames.as_chunks_mut::<2>().0 {
            for (sample, weighting) in frame.iter_mut().zip(&mut self.weighting) {
                // A misdecoded frame can be far beyond full scale: it mustn't spoil the mean.
                self.energy += weighting.filter(f64::from(sample.clamp(-1.0, 1.0))).powi(2);
                *sample = (f64::from(*sample) * self.gain) as f32;
            }
            self.gain += self.step;
            self.frames += 1;
            if self.frames == self.block {
                self.end_block();
            }
        }
    }

    /// Takes the finished block into the measurement and heads for the gain that follows.
    fn end_block(&mut self) {
        let measured = self.energy / f64::from(self.block);
        if measured > energy(SILENCE) {
            self.blocks = (self.blocks + 1.0).min(REMEMBERED_BLOCKS);
            self.mean += (measured - self.mean) / self.blocks;
        }
        self.step = (gain(self.mean) - self.gain) / f64::from(self.block);
        (self.frames, self.energy) = (0, 0.0);
    }
}

/// The mean weighted energy, summed over the channels, of sound at `loudness` (LUFS).
fn energy(loudness: f64) -> f64 {
    10f64.powf((loudness + 0.691) / 10.0)
}

/// The gain that brings sound of the mean energy `mean` to the target.
fn gain(mean: f64) -> f64 {
    (energy(TARGET) / mean).sqrt().min(10f64.powf(MOST_BOOST / 20.0))
}

/// BS.1770's K-weighting of one channel: a high shelf for the head, then a high-pass.
#[derive(Clone, Debug)]
struct Weighting([Biquad; 2]);

impl Weighting {
    /// The recommendation gives the filters for 48 kHz only; these are the analogue
    /// prototypes behind them, for any rate.
    fn new(rate: u32) -> Self {
        let warped = |frequency: f64| (PI * frequency / f64::from(rate)).tan();

        let (k, q) = (warped(1_681.974_450_955_533), 0.707_175_236_955_419_6);
        let high = 10f64.powf(3.999_843_853_973_347 / 20.0);
        let band = high.powf(0.499_666_774_154_541_6);
        let shelf = Biquad::new(
            [high + band * k / q + k * k, 2.0 * (k * k - high), high - band * k / q + k * k],
            k,
            q,
        );

        let (k, q) = (warped(38.135_470_876_024_44), 0.500_327_037_323_877_3);
        let high_pass = Biquad { b: [1.0, -2.0, 1.0], ..Biquad::new([0.0; 3], k, q) };
        Weighting([shelf, high_pass])
    }

    fn filter(&mut self, sample: f64) -> f64 {
        self.0.iter_mut().fold(sample, |sample, stage| stage.filter(sample))
    }
}

/// A second-order filter (transposed direct form II).
#[derive(Clone, Debug)]
struct Biquad {
    b: [f64; 3],
    a: [f64; 2],
    state: [f64; 2],
}

impl Biquad {
    /// With the numerator `b`, and the poles at the warped frequency `k` with quality `q`.
    fn new(b: [f64; 3], k: f64, q: f64) -> Self {
        let a0 = 1.0 + k / q + k * k;
        Biquad {
            b: b.map(|b| b / a0),
            a: [2.0 * (k * k - 1.0) / a0, (1.0 - k / q + k * k) / a0],
            state: [0.0; 2],
        }
    }

    fn filter(&mut self, x: f64) -> f64 {
        let y = self.b[0] * x + self.state[0];
        self.state = [self.b[1] * x - self.a[0] * y + self.state[1], self.b[2] * x - self.a[1] * y];
        y
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const RATE: u32 = 48_000;

    /// A 997 Hz tone on both channels, whose level in dBFS is its loudness in LUFS.
    fn tone(rate: u32, seconds: f64, loudness: f64) -> Vec<f32> {
        let peak = 10f64.powf(loudness / 20.0);
        (0..(f64::from(rate) * seconds) as u32)
            .flat_map(|i| {
                let phase = f64::from(i) * 997.0 / f64::from(rate) * std::f64::consts::TAU;
                [(peak * phase.sin()) as f32; 2]
            })
            .collect()
    }

    /// The loudness of `frames`, ungated.
    fn loudness(frames: &[f32], rate: u32) -> f64 {
        let mut weighting = [Weighting::new(rate), Weighting::new(rate)];
        let mut sum = 0.0;
        for frame in frames.as_chunks::<2>().0 {
            for (&sample, weighting) in frame.iter().zip(&mut weighting) {
                sum += weighting.filter(sample.into()).powi(2);
            }
        }
        10.0 * (sum / (frames.len() / 2) as f64).log10() - 0.691
    }

    /// The last second of `frames`, levelled.
    fn levelled_end(mut frames: Vec<f32>, rate: u32) -> Vec<f32> {
        Leveller::new(rate).apply(&mut frames);
        frames.split_off(frames.len() - rate as usize * 2)
    }

    #[test]
    fn loudness_is_measured_as_bs_1770_says() {
        for rate in [44_100, 48_000, 96_000] {
            let measured = loudness(&tone(rate, 2.0, -23.0), rate);
            assert!((measured + 23.0).abs() < 0.1, "{measured} at {rate} Hz");
        }
    }

    #[test]
    fn the_weighting_filters_are_the_recommendations() {
        // BS.1770-5, tables 1 and 2, for 48 kHz
        let published = [[1.53512485958697, -2.69169618940638, 1.19839281085285], [1.0, -2.0, 1.0]];
        let poles = [[-1.69065929318241, 0.73248077421585], [-1.99004745483398, 0.99007225036621]];
        for ((stage, b), a) in Weighting::new(RATE).0.iter().zip(published).zip(poles) {
            assert!(stage.b.iter().zip(b).all(|(x, y)| (x - y).abs() < 1e-8), "{stage:?}");
            assert!(stage.a.iter().zip(a).all(|(x, y)| (x - y).abs() < 1e-8), "{stage:?}");
        }
    }

    #[test]
    fn a_misdecoded_block_barely_moves_the_gain() {
        for broken in [1000.0, f32::INFINITY] {
            let mut leveller = Leveller::new(RATE);
            leveller.apply(&mut tone(RATE, 30.0, -12.0));
            let before = leveller.gain;
            leveller.apply(&mut vec![broken; RATE as usize / 10 * 2]);
            leveller.apply(&mut tone(RATE, 1.0, -12.0));
            let change = 20.0 * (leveller.gain / before).log10();
            assert!(change.abs() < 0.5, "{change} dB after {broken}");
        }
    }

    #[test]
    fn loud_and_quiet_stations_end_up_equally_loud() {
        for station in [-8.0, -12.0, -16.0, -22.0] {
            let level = loudness(&levelled_end(tone(RATE, 40.0, station), RATE), RATE);
            assert!((level - TARGET).abs() < 0.5, "{station} LUFS plays at {level}");
        }
    }

    #[test]
    fn a_loud_station_is_close_to_the_target_within_seconds() {
        let level = loudness(&levelled_end(tone(RATE, 5.0, -8.0), RATE), RATE);
        assert!((level - TARGET).abs() < 1.5, "{level}");
    }

    #[test]
    fn a_very_quiet_stream_is_turned_up_only_so_far() {
        let level = loudness(&levelled_end(tone(RATE, 40.0, -40.0), RATE), RATE);
        assert!((level - (MOST_BOOST - 40.0)).abs() < 0.5, "{level}");
    }

    #[test]
    fn a_pause_changes_nothing() {
        let mut leveller = Leveller::new(RATE);
        leveller.apply(&mut tone(RATE, 10.0, -8.0));
        leveller.apply(&mut vec![0.0; RATE as usize / 5 * 2]);
        let before = leveller.gain;
        leveller.apply(&mut vec![0.0; RATE as usize * 10 * 2]);
        assert!((leveller.gain / before - 1.0).abs() < 0.001);
    }

    #[test]
    fn the_gain_never_jumps() {
        let mut leveller = Leveller::new(RATE);
        let mut frames = tone(RATE, 5.0, -30.0);
        frames.extend(tone(RATE, 5.0, -3.0));
        let mut before = leveller.gain;
        for frame in frames.chunks_mut(2) {
            leveller.apply(frame);
            let change = 20.0 * (leveller.gain / before).log10().abs();
            assert!(change < 0.01, "{change} dB from one frame to the next");
            before = leveller.gain;
        }
    }
}
