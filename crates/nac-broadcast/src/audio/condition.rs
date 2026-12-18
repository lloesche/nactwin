//! What the tuner's reception does to the sound: a strong FM station plays clean and in
//! stereo; as its signal-to-noise ratio falls the receiver blends to mono, hiss rises, and
//! below a usable signal its soft mute fades the sound out. AM plays in mono, its bandwidth
//! limited to about 4.5 kHz. The volume the unit set comes last.

use nac_dirana::stations::Band;

/// The SNRs (dB) between which the receiver blends from mono to stereo.
const STEREO_FROM: f32 = 20.0;
const STEREO_FULL: f32 = 30.0;
/// The SNRs between which the soft mute fades the sound in.
const MUTE_FULL: f32 = 3.0;
const MUTE_FROM: f32 = 12.0;
/// The hiss's level at 0 dB SNR (full scale).
const HISS: f32 = 0.5;
/// AM's audio bandwidth (Hz).
const AM_BANDWIDTH: f32 = 4500.0;

/// How the station is received.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Reception {
    pub band: Band,
    /// dB.
    pub snr: f32,
}

/// Applies the reception and the volume to a stream's sound, block after block.
#[derive(Clone, Debug)]
pub struct Conditioner {
    rate: u32,
    /// The hiss's generator (xorshift).
    noise: u32,
    /// The AM low-pass filter's state.
    low_pass: [f32; 2],
}

impl Conditioner {
    /// For sound at `rate` frames a second.
    pub fn new(rate: u32) -> Self {
        Conditioner { rate, noise: 0x9e37_79b9, low_pass: [0.0; 2] }
    }

    /// Conditions `frames` (stereo, interleaved) for `reception`, at `gain` (linear).
    pub fn apply(&mut self, frames: &mut [f32], reception: Reception, gain: f32) {
        let snr = reception.snr;
        let stereo = match reception.band {
            Band::Fm => ((snr - STEREO_FROM) / (STEREO_FULL - STEREO_FROM)).clamp(0.0, 1.0),
            Band::Am => 0.0,
        };
        let audible = ((snr - MUTE_FULL) / (MUTE_FROM - MUTE_FULL)).clamp(0.0, 1.0);
        let hiss = HISS * 10f32.powf(-snr / 20.0);
        let smoothing = (-2.0 * std::f32::consts::PI * AM_BANDWIDTH / self.rate as f32).exp();
        for frame in frames.as_chunks_mut::<2>().0 {
            let (mid, side) = ((frame[0] + frame[1]) / 2.0, (frame[0] - frame[1]) / 2.0);
            let mut out = [mid + side * stereo, mid - side * stereo];
            if reception.band == Band::Am {
                for (channel, state) in out.iter_mut().zip(&mut self.low_pass) {
                    *state = *state * smoothing + *channel * (1.0 - smoothing);
                    *channel = *state;
                }
            }
            let noise = hiss * self.next_noise();
            for (sample, value) in frame.iter_mut().zip(out) {
                *sample = ((value + noise) * audible * gain).clamp(-1.0, 1.0);
            }
        }
    }

    /// White noise in -1..1.
    fn next_noise(&mut self) -> f32 {
        self.noise ^= self.noise << 13;
        self.noise ^= self.noise >> 17;
        self.noise ^= self.noise << 5;
        (self.noise as f32 / u32::MAX as f32) * 2.0 - 1.0
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A stereo test signal: left and right differ.
    fn signal() -> Vec<f32> {
        (0..4800)
            .flat_map(|i| {
                let t = i as f32 / 48_000.0;
                [
                    0.5 * (t * 440.0 * std::f32::consts::TAU).sin(),
                    0.25 * (t * 1000.0 * std::f32::consts::TAU).sin(),
                ]
            })
            .collect()
    }

    fn rms(samples: impl Iterator<Item = f32>) -> f32 {
        let (sum, n) = samples.fold((0.0, 0), |(s, n), x| (s + x * x, n + 1));
        (sum / n as f32).sqrt()
    }

    fn conditioned(band: Band, snr: f32, gain: f32) -> Vec<f32> {
        let mut frames = signal();
        Conditioner::new(48_000).apply(&mut frames, Reception { band, snr }, gain);
        frames
    }

    #[test]
    fn a_strong_station_plays_clean_and_in_stereo() {
        let clean = conditioned(Band::Fm, 60.0, 1.0);
        let error = rms(clean.iter().zip(signal()).map(|(a, b)| a - b));
        assert!(error < 0.001, "{error}");
        let half = conditioned(Band::Fm, 60.0, 0.5);
        assert!((rms(half.iter().copied()) * 2.0 - rms(signal().into_iter())).abs() < 0.001);
    }

    #[test]
    fn a_weak_one_blends_to_mono_hisses_and_fades_out() {
        let weak = conditioned(Band::Fm, 15.0, 1.0);
        let difference = rms(weak.chunks(2).map(|f| f[0] - f[1]));
        assert!(difference < 0.06, "mono but for the hiss: {difference}");
        let hiss = rms(weak.iter().zip(signal()).map(|(a, b)| a - b));
        assert!(hiss > 0.02, "{hiss}");
        assert!(conditioned(Band::Fm, 2.0, 1.0).iter().all(|&s| s == 0.0), "muted");
    }

    #[test]
    fn am_is_mono_and_narrow() {
        let am = conditioned(Band::Am, 60.0, 1.0);
        assert!(am.chunks(2).all(|f| (f[0] - f[1]).abs() < 1e-6));
        // the 440 Hz tone and the 1 kHz one pass, mixed to mono, slightly damped
        let level = rms(am.iter().copied());
        assert!((0.17..0.2).contains(&level), "{level}");
    }
}
