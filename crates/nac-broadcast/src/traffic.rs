//! Simulated traffic around Hamburg, and the ALERT-C messages that report it.
//!
//! [`Roads`] makes up a plausible day: jams come and go, now and then roadworks, an accident
//! or, rarely, a closure, on a handful of the [`PLACES`] at once. A report that is over is
//! cancelled on air for a while ([`CANCELLING`]) before it falls silent. There is no traffic
//! flow behind it: places, kinds and times are drawn from a seeded random source.
//!
//! `docs/broadcast.md` (Simulated traffic) names the sources of the codes.

use std::ops::RangeInclusive;

use nac_dirana::rds::{Direction, Traffic};

/// Hamburg NDR 2, Billwerder-Moorfleet: the station that reports the traffic.
const NDR_2_HAMBURG: u16 = 0xd582;

/// Whether the station with programme identification `pi` reports the traffic.
pub(crate) fn reported_by(pi: u16) -> bool {
    pi == NDR_2_HAMBURG
}

/// A stretch of road: its downstream end in the German location table 1, the direction of
/// travel along the table's chain, and how many points back it reaches. Stretches of the same
/// direction don't overlap; a cancellation is about one location and direction.
#[derive(Debug, PartialEq, Eq)]
struct Place {
    location: u16,
    direction: Direction,
    extent: u8,
}

const fn along(location: u16, extent: u8) -> Place {
    Place { location, direction: Direction::Positive, extent }
}

const fn against(location: u16, extent: u8) -> Place {
    Place { location, direction: Direction::Negative, extent }
}

/// A loop around Hamburg in the order it is driven, then the other direction of its busiest
/// parts.
const PLACES: &[Place] = &[
    // Ring 2, clockwise from Altona to Moorfleet
    along(35506, 3), // Alsenstraße
    along(35883, 3), // Breitenfelder Straße
    along(35510, 2), // Deelböge
    along(35542, 3), // Jahnring
    along(35543, 3), // Habichtstraße
    along(35513, 3), // Nordschleswiger Straße
    along(35546, 2), // Robert-Schuman-Brücke
    along(35516, 3), // Wöhlerstraße
    along(35548, 3), // Andreas-Meyer-Straße
    // A 1 southbound
    against(10140, 2), // Moorfleet to Dreieck Norderelbe
    against(10137, 2), // Stillhorn to Harburg
    // A 7 northbound
    along(12371, 2), // Fleestedt to Marmstorf
    along(12374, 1), // Heimfeld to Hausbruch
    along(12377, 2), // Waltershof through the Elbtunnel to Othmarschen
    // Elbchaussee towards Altona
    along(35684, 1),
    // the other way
    against(12375, 2), // A 7 Othmarschen through the Elbtunnel to Waltershof
    along(10142, 2),   // A 1 Dreieck Norderelbe to Moorfleet
    against(35513, 2), // Ring 2 Wandsbeker Allee
];

/// A kind of report: its ALERT-C event, the "message cancelled" event of the same update
/// class, how often it is drawn, and how long it lasts.
#[derive(Debug, PartialEq, Eq)]
struct Kind {
    event: u16,
    cancelled: u16,
    weight: u32,
    minutes: RangeInclusive<u32>,
}

const KINDS: &[Kind] = &[
    // slow traffic
    Kind { event: 115, cancelled: 128, weight: 40, minutes: 10..=30 },
    // queuing traffic
    Kind { event: 108, cancelled: 128, weight: 32, minutes: 10..=40 },
    // stationary traffic
    Kind { event: 101, cancelled: 128, weight: 10, minutes: 8..=25 },
    // accident
    Kind { event: 201, cancelled: 334, weight: 10, minutes: 25..=60 },
    // roadworks
    Kind { event: 701, cancelled: 801, weight: 6, minutes: 60..=180 },
    // closed
    Kind { event: 401, cancelled: 625, weight: 2, minutes: 30..=90 },
];

const MINUTE: u32 = 60;
/// Reports there are when traffic is switched on, below which the next one comes soon, and
/// at most.
const AT_FIRST: usize = 5;
const FEW: usize = 3;
const MOST: usize = 8;
/// Minutes from one new report to the next.
const PAUSE: RangeInclusive<u32> = 2..=8;
/// How long a cancellation is on air (s): each message has its turn many times.
const CANCELLING: u32 = 3 * MINUTE;

/// A report, on air until it is over and then as its cancellation. Times are seconds on the
/// clock [`Roads::advance`] is given.
#[derive(Debug)]
struct Report {
    place: &'static Place,
    kind: &'static Kind,
    over: u32,
}

/// The traffic on the roads. They are clear until [`switch`](Self::switch)ed.
#[derive(Debug)]
pub(crate) struct Roads {
    random: Random,
    busy: bool,
    now: u32,
    next_report: u32,
    reports: Vec<Report>,
}

impl Roads {
    /// Clear roads; the traffic they get follows from `seed`.
    pub fn new(seed: u64) -> Self {
        Roads { random: Random(seed), busy: false, now: 0, next_report: 0, reports: Vec::new() }
    }

    /// Fills the roads with traffic, some of it there for a while already, or clears them:
    /// what was reported is cancelled.
    pub fn switch(&mut self, busy: bool) {
        if self.busy == busy {
            return;
        }
        self.busy = busy;
        if busy {
            for _ in 0..AT_FIRST {
                if let Some(mut report) = self.new_report() {
                    let left = report.over - self.now;
                    report.over = self.now + self.random.within(MINUTE..=left);
                    self.reports.push(report);
                }
            }
            self.next_report = self.now + self.pause();
        } else {
            for report in &mut self.reports {
                report.over = report.over.min(self.now);
            }
        }
    }

    /// Lets time pass until `now` (s).
    pub fn advance(&mut self, now: u32) {
        self.now = now;
        self.reports.retain(|report| now < report.over + CANCELLING);
        if !self.busy {
            return;
        }
        if self.current() < FEW {
            self.next_report = self.next_report.min(now + MINUTE);
        }
        if now >= self.next_report {
            if self.current() < MOST {
                let report = self.new_report();
                self.reports.extend(report);
            }
            self.next_report = now + self.pause();
        }
    }

    /// The messages on air.
    pub fn messages(&self) -> Vec<Traffic> {
        self.reports
            .iter()
            .map(|Report { place, kind, over }| {
                let event = if self.now < *over { kind.event } else { kind.cancelled };
                Traffic::new(event, place.location, place.extent, place.direction)
                    .expect("the tables hold valid codes")
            })
            .collect()
    }

    /// How many reports are not over.
    fn current(&self) -> usize {
        self.reports.iter().filter(|report| self.now < report.over).count()
    }

    /// Something that happens now at a place nothing is on air about, if there is one.
    fn new_report(&mut self) -> Option<Report> {
        let free: Vec<&'static Place> = PLACES
            .iter()
            .filter(|place| self.reports.iter().all(|report| report.place != *place))
            .collect();
        if free.is_empty() {
            return None;
        }
        let place = free[self.random.below(free.len() as u32) as usize];
        let kind = self.random.kind();
        let over = self.now + self.random.within(kind.minutes.clone()) * MINUTE;
        Some(Report { place, kind, over })
    }

    fn pause(&mut self) -> u32 {
        self.random.within(PAUSE) * MINUTE
    }
}

/// The random source: SplitMix64, from any seed.
#[derive(Debug)]
struct Random(u64);

impl Random {
    fn next(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9e37_79b9_7f4a_7c15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
        z ^ (z >> 31)
    }

    /// A number below `limit`, which isn't 0.
    fn below(&mut self, limit: u32) -> u32 {
        (self.next() % u64::from(limit)) as u32
    }

    fn within(&mut self, range: RangeInclusive<u32>) -> u32 {
        range.start() + self.below(range.end() - range.start() + 1)
    }

    /// A kind of report, by weight.
    fn kind(&mut self) -> &'static Kind {
        let mut draw = self.below(KINDS.iter().map(|kind| kind.weight).sum());
        for kind in KINDS {
            if draw < kind.weight {
                return kind;
            }
            draw -= kind.weight;
        }
        unreachable!("the draw is below the sum of the weights")
    }
}

#[cfg(test)]
mod tests {
    use std::collections::HashSet;

    use nac_dirana::rds::Programme;
    use nac_dirana::stations::Station;

    use super::*;

    const HOUR: u32 = 60 * MINUTE;

    /// Every ten seconds of a day on the roads.
    fn day(seed: u64) -> (Roads, impl FnMut(&mut Roads) -> Option<Vec<Traffic>>) {
        let mut roads = Roads::new(seed);
        roads.switch(true);
        let mut times = (0..24 * HOUR).step_by(10);
        (roads, move |roads| {
            roads.advance(times.next()?);
            Some(roads.messages())
        })
    }

    #[test]
    fn only_the_hamburg_edition_of_ndr_2_reports_the_traffic() {
        assert!(reported_by(0xd582));
        assert!(!reported_by(0xd382));
    }

    #[test]
    fn every_place_and_kind_makes_a_valid_message() {
        for place in PLACES {
            for event in KINDS.iter().flat_map(|kind| [kind.event, kind.cancelled]) {
                Traffic::new(event, place.location, place.extent, place.direction).unwrap();
            }
        }
        let places: HashSet<_> =
            PLACES.iter().map(|p| (p.location, p.direction == Direction::Positive)).collect();
        assert_eq!(places.len(), PLACES.len());
    }

    #[test]
    fn clear_roads_report_nothing() {
        let mut roads = Roads::new(1);
        for now in (0..HOUR).step_by(10) {
            roads.advance(now);
            assert!(roads.messages().is_empty());
        }
    }

    #[test]
    fn a_handful_of_reports_comes_and_goes_all_day() {
        for seed in 0..20 {
            let (mut roads, mut next) = day(seed);
            let mut seen = HashSet::new();
            while let Some(messages) = next(&mut roads) {
                assert!((1..=MOST).contains(&roads.current()), "{} reports", roads.current());
                let places: HashSet<_> = messages.iter().map(|m| format!("{m:?}")).collect();
                assert_eq!(places.len(), messages.len());
                seen.extend(places);
            }
            assert!(seen.len() > 100, "{} different messages", seen.len());
        }
    }

    #[test]
    fn jams_are_common_and_closures_rare() {
        let mut random = Random(7);
        let mut count = |event| (0..10_000).filter(|_| random.kind().event == event).count();
        let (slow, accident, closed) = (count(115), count(201), count(401));
        assert!(slow > 3 * accident && accident > 3 * closed && closed > 0);
    }

    #[test]
    fn switching_back_and_forth_ends_as_switched() {
        let mut roads = Roads::new(5);
        for _ in 0..PLACES.len() {
            roads.switch(true);
            roads.switch(false);
        }
        assert_eq!(roads.reports.len(), PLACES.len(), "every place has its cancellation");
        roads.switch(true);
        roads.advance(CANCELLING);
        roads.advance(CANCELLING + MINUTE);
        assert!(roads.current() > 0);
    }

    #[test]
    fn a_report_that_is_over_is_cancelled_before_it_falls_silent() {
        let mut roads = Roads::new(3);
        roads.switch(true);
        let first = &roads.reports[0];
        let (place, kind, over) = (first.place, first.kind, first.over);
        let event_at = |roads: &mut Roads, now| {
            roads.advance(now);
            let index = roads.reports.iter().position(|report| report.place == place)?;
            let cancelled = roads.messages()[index]
                == Traffic::new(kind.cancelled, place.location, place.extent, place.direction)
                    .unwrap();
            Some(cancelled)
        };
        assert_eq!(event_at(&mut roads, over - 1), Some(false));
        assert_eq!(event_at(&mut roads, over), Some(true));
        assert_eq!(event_at(&mut roads, over + CANCELLING - 1), Some(true));
        roads.busy = false; // nothing new at the same place
        assert_eq!(event_at(&mut roads, over + CANCELLING), None);
    }

    #[test]
    fn clearing_the_roads_cancels_everything_then_sends_nothing() {
        let mut roads = Roads::new(4);
        roads.switch(true);
        roads.advance(100);
        let before = roads.messages().len();
        roads.switch(false);
        assert_eq!(roads.current(), 0);
        assert_eq!(roads.messages().len(), before, "each is cancelled");
        roads.switch(true);
        assert_eq!(roads.current(), AT_FIRST, "traffic again while the old is being cancelled");
        roads.switch(false);
        roads.advance(100 + CANCELLING);
        assert!(roads.messages().is_empty());
    }

    #[test]
    fn a_seed_always_gives_the_same_day() {
        let reports = |seed| {
            let (mut roads, mut next) = day(seed);
            std::iter::from_fn(|| next(&mut roads)).collect::<Vec<_>>()
        };
        assert_eq!(reports(5), reports(5));
        assert_ne!(reports(5), reports(6));
    }

    #[test]
    fn a_message_at_every_place_fits_the_radio_link() {
        let mut programme = Programme::new(NDR_2_HAMBURG, 0, "NDR 2", &"x".repeat(64))
            .with_af((0..25).map(|i| 100_000 + i * 100));
        programme.traffic = PLACES
            .iter()
            .map(|p| Traffic::new(401, p.location, p.extent, p.direction).unwrap())
            .collect();
        let line = Station::new(87_600, Some(programme)).to_string();
        assert!(line.len() + 20 < nac_link::MAX_LINE, "{} characters", line.len());
    }
}
