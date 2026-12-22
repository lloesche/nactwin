//! How a human keeps to a speed limit: sometimes something is in the way, sometimes the road is
//! free and the foot gets heavy.

use crate::bsi::DRIVING_TICK;

/// At most this much slower and faster than the limit (km/h), at limits from [`FULL_FROM`] up;
/// below them, less in proportion. The farther from the limit, the rarer.
const SLOWER: f64 = 10.0;
const FASTER: f64 = 20.0;
const FULL_FROM: f64 = 50.0;
const TICKS_PER_SECOND: f64 = 1.0 / DRIVING_TICK.as_secs_f64();
/// How long a mood lasts, in ticks: 10 to 50 seconds.
const SHORTEST: u64 = (10.0 * TICKS_PER_SECOND) as u64;
const LONGEST: u64 = (50.0 * TICKS_PER_SECOND) as u64;
/// How fast one mood turns into the next (km/h per tick): by 0.8 km/h in a second.
const CHANGE: f64 = 0.8 / TICKS_PER_SECOND;

/// Wanders around the speed limit, the same way at every start.
#[derive(Clone, Debug)]
pub struct Mood {
    random: u64,
    /// From -1, slowest, to 1, fastest.
    goal: f64,
    ticks_left: u64,
    /// km/h.
    deviation: f64,
}

impl Default for Mood {
    fn default() -> Self {
        Self { random: 0x9e37_79b9_7f4a_7c15, goal: 0.0, ticks_left: SHORTEST, deviation: 0.0 }
    }
}

impl Mood {
    /// Call once per tick.
    pub fn tick(&mut self) {
        if self.ticks_left == 0 {
            // The difference of two even draws is most often near 0 and hardly ever near ±1.
            self.goal = self.draw() - self.draw();
            self.ticks_left = SHORTEST + (self.draw() * (LONGEST - SHORTEST) as f64) as u64;
        }
        self.ticks_left -= 1;
        let goal = self.goal * if self.goal < 0.0 { SLOWER } else { FASTER };
        self.deviation += (goal - self.deviation).clamp(-CHANGE, CHANGE);
    }

    /// The speed this driver takes a `limit` for (both m/s).
    pub fn take(&self, limit: f64) -> f64 {
        limit + self.deviation / 3.6 * (limit * 3.6 / FULL_FROM).min(1.0)
    }

    /// Evenly between 0 and 1 (xorshift).
    fn draw(&mut self) -> f64 {
        self.random ^= self.random << 13;
        self.random ^= self.random >> 7;
        self.random ^= self.random << 17;
        (self.random >> 11) as f64 / (1u64 << 53) as f64
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_speed_wanders_slowly_and_rarely_far_from_the_limit() {
        let mut mood = Mood::default();
        let mut last = 50.0;
        let mut kmh = Vec::new();
        for _ in 0..10 * 3600 * 10 {
            mood.tick();
            let speed = mood.take(50.0 / 3.6) * 3.6;
            assert!((40.0..=70.0).contains(&speed) && (speed - last).abs() <= CHANGE + 1e-9);
            last = speed;
            kmh.push(speed);
        }
        let share = |from: f64, to: f64| {
            kmh.iter().filter(|kmh| (from..to).contains(*kmh)).count() as f64 / kmh.len() as f64
        };
        let faster = [share(50.0, 55.0), share(55.0, 60.0), share(60.0, 65.0), share(65.0, 70.0)];
        let slower = [share(47.0, 50.0), share(44.0, 47.0), share(41.0, 44.0)];
        for shares in [&faster[..], &slower[..]] {
            assert!(shares.is_sorted_by(|near, far| near > far), "{shares:?}");
        }
        assert!(faster[3] > 0.0 && slower[2] > 0.0, "{faster:?} {slower:?}");
    }

    #[test]
    fn a_walking_pace_stays_one() {
        let mood = Mood { deviation: -SLOWER, ..Default::default() };
        assert!((mood.take(10.0 / 3.6) * 3.6 - 8.0).abs() < 1e-9);
        assert_eq!(mood.take(f64::INFINITY), f64::INFINITY);
    }
}
