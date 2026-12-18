//! From a stream's sample rate to the output's: linear interpolation between frames, which is
//! plenty for a radio stream.

/// Converts stereo frames (interleaved) from one rate to another, a block at a time.
#[derive(Clone, Debug)]
pub struct Resampler {
    /// Input frames per output frame.
    step: f64,
    /// Where the next output frame lies, in input frames after `previous`.
    position: f64,
    /// The last frame of the previous block.
    previous: [f32; 2],
}

impl Resampler {
    pub fn new(from: u32, to: u32) -> Self {
        Resampler {
            step: f64::from(from) / f64::from(to.max(1)),
            position: 1.0,
            previous: [0.0; 2],
        }
    }

    /// Converts `input` (stereo, interleaved), appending to `output`.
    pub fn process(&mut self, input: &[f32], output: &mut Vec<f32>) {
        let frames = input.len() / 2;
        let frame = |i: usize| match i {
            0 => self.previous,
            i => [input[2 * (i - 1)], input[2 * (i - 1) + 1]],
        };
        while self.position <= frames as f64 {
            let at = self.position.floor() as usize;
            let fraction = (self.position - at as f64) as f32;
            let (a, b) = (frame(at), frame((at + 1).min(frames)));
            output.push(a[0] + (b[0] - a[0]) * fraction);
            output.push(a[1] + (b[1] - a[1]) * fraction);
            self.position += self.step;
        }
        if frames > 0 {
            self.previous = frame(frames);
            self.position -= frames as f64;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ramp(frames: usize) -> Vec<f32> {
        (0..frames).flat_map(|i| [i as f32, -(i as f32)]).collect()
    }

    #[test]
    fn the_same_rate_passes_frames_unchanged() {
        let mut resampler = Resampler::new(48_000, 48_000);
        let mut output = Vec::new();
        resampler.process(&ramp(10), &mut output);
        assert_eq!(output, ramp(10));
    }

    #[test]
    fn rates_convert_in_blocks_as_in_one() {
        let input = ramp(441);
        let mut whole = Vec::new();
        Resampler::new(44_100, 48_000).process(&input, &mut whole);
        let mut blocks = Vec::new();
        let mut resampler = Resampler::new(44_100, 48_000);
        for block in input.chunks(2 * 37) {
            resampler.process(block, &mut blocks);
        }
        assert_eq!(whole.len(), blocks.len());
        assert!((whole.len() / 2).abs_diff(480) <= 1, "{}", whole.len() / 2);
        assert!(whole.iter().zip(&blocks).all(|(a, b)| (a - b).abs() < 1e-3));
        // a ramp stays a ramp, at the new spacing
        assert!((whole[2 * 100] - 100.0 * 44_100.0 / 48_000.0).abs() < 1e-3);
        let mut down = Vec::new();
        Resampler::new(48_000, 24_000).process(&ramp(100), &mut down);
        assert_eq!(down.len() / 2, 50);
    }
}
