//! Drives the simulated car along routes and watches it from outside: where it is, how it
//! moves, and how far it is from the route's own points.

use std::fmt::Write as _;

use nac_broadcast::geo::Position;

use super::plane::{Plane, Vector, wrap_angle};
use super::*;
use crate::bsi::{DRIVING_TICK, DrivingCommand, GearSelector, LongitudinalInput, VehicleDynamics};

const HAMBURG: &str = include_str!("../../assets/routes/hamburg-ring-2.gpx");
const HAMBURG_ORIGIN: Position = Position::new(53.548016, 9.954446);
const METRES_PER_DEGREE: f64 = 111_194.93;

/// How far the car may be from the route (m).
const MAX_DISTANCE: f64 = 4.0;
const MAX_LATERAL: f64 = 3.5;
const MAX_STEERING_STEP: i16 = 60;

/// A car in D on an open plain, with someone who follows a route at the wheel.
struct Car {
    dynamics: VehicleDynamics,
    pose: Pose,
    follower: Follower,
    last: Drive,
}

impl Car {
    fn at(position: Position, heading_deg: f64, route: &Route) -> Self {
        let mut dynamics = VehicleDynamics::default();
        dynamics.shift(GearSelector::Drive);
        Self {
            dynamics,
            pose: Pose { position, heading_deg, speed_mps: 0.0 },
            follower: Follower::new(std::sync::Arc::new(route.clone())),
            last: Drive { steering_deg: 0, speed_kmh: 0.0, in_tunnel: false },
        }
    }

    /// One tick of driving; checks what holds for every one.
    fn tick(&mut self, limit_kmh: u16) {
        let drive = self.follower.drive(&self.pose, |limit| limit);
        let turned = drive.steering_deg - self.last.steering_deg;
        assert!(turned.abs() <= MAX_STEERING_STEP, "steering turned {turned}° at {:?}", self.pose);
        let speed_kmh = drive.speed_kmh.min(f32::from(limit_kmh));
        self.last = drive;

        self.dynamics.apply_command(DrivingCommand::Steering(Some(drive.steering_deg)));
        self.dynamics.step(DRIVING_TICK, false, LongitudinalInput::TargetSpeed(speed_kmh));
        let lateral = self.dynamics.lateral_accel_mps2();
        assert!(lateral.abs() < MAX_LATERAL, "{lateral} m/s² sideways at {:?}", self.pose);
        self.roll();
    }

    /// Moves the car on by a tick, along the arc its speed and yaw rate make.
    fn roll(&mut self) {
        let secs = DRIVING_TICK.as_secs_f64();
        let speed = self.dynamics.speed_mps();
        let way = 0.5 * (self.pose.speed_mps + speed) * secs;
        let turned = -self.dynamics.yaw_rate_rad_s().to_degrees() * secs;
        let course = (self.pose.heading_deg + 0.5 * turned).to_radians();
        let parallel = METRES_PER_DEGREE * self.pose.position.latitude.to_radians().cos();
        self.pose.position.latitude += way * course.cos() / METRES_PER_DEGREE;
        self.pose.position.longitude += way * course.sin() / parallel;
        self.pose.heading_deg = (self.pose.heading_deg + turned).rem_euclid(360.0);
        self.pose.speed_mps = speed;
    }

    fn speed_kmh(&self) -> f64 {
        self.pose.speed_mps * 3.6
    }
}

/// The route's points as given, and how far along them the car has come. Unlike a search for
/// the nearest leg, this notices when the car leaves out a part or takes a wrong turn.
struct Watcher {
    plane: Plane,
    points: Vec<Vector>,
    /// Each point's distance from the first one along the route (m).
    stations: Vec<f64>,
    /// The speed limit from each point to the next (km/h).
    limits: Vec<f64>,
    leg: usize,
}

impl Watcher {
    /// Watches a drive that goes along the points of `gpx` `laps` times.
    fn of(gpx: &str, laps: usize) -> Self {
        let track = gpx::track_points(gpx).unwrap();
        let plane = Plane::at(track[0].position);
        let lap: Vec<Vector> = track.iter().map(|point| plane.project(point.position)).collect();
        let points = lap.repeat(laps);
        let mut limit = f64::INFINITY;
        let limits = track.iter().cycle().take(points.len()).map(|point| {
            limit = point.limit_mps.map_or(limit, |mps| mps * 3.6);
            limit
        });
        let limits = limits.collect();
        let mut stations = vec![0.0];
        for leg in points.windows(2) {
            stations.push(stations[stations.len() - 1] + (leg[1] - leg[0]).length());
        }
        Self { plane, points, stations, limits, leg: 0 }
    }

    /// Notes where the car is now and checks that it is close to the leg it is on and within its
    /// speed limit: the nearest of the last one and those that begin in the next metres.
    fn watch(&mut self, car: &Car) {
        const VIEW: f64 = 15.0;
        let position = self.plane.project(car.pose.position);
        let distance =
            |&leg: &usize| distance_to_leg(position, self.points[leg], self.points[leg + 1]);
        let next = self.stations[self.leg + 1];
        self.leg = (self.leg..self.points.len() - 1)
            .take_while(|&leg| self.stations[leg] <= next + VIEW)
            .min_by(|a, b| distance(a).total_cmp(&distance(b)))
            .unwrap();
        let distance = distance(&self.leg);
        assert!(distance <= MAX_DISTANCE, "{distance} m from the route at {:?}", car.pose);
        let (speed, limit) = (car.speed_kmh(), self.limit());
        assert!(speed < limit + 0.01, "{speed} km/h at a limit of {limit} at {:?}", car.pose);
    }

    /// The speed limit where the car is (km/h).
    fn limit(&self) -> f64 {
        self.limits[self.leg]
    }

    fn at_last_leg(&self) -> bool {
        self.leg + 2 == self.points.len()
    }

    /// Whether the route has been nearly straight and under the same speed limit long enough to
    /// reach 130 km/h, and stays so long enough to need no braking.
    fn is_clear(&self) -> bool {
        const CHORD: f64 = 50.0;
        const TIGHTEST_RADIUS: f64 = 600.0;
        let here = self.stations[self.leg];
        (-30..=12).all(|step| {
            let middle = here + f64::from(step) * CHORD;
            let [from, via, to] = [-CHORD, 0.0, CHORD].map(|way| self.point_at(middle + way));
            let turned = wrap_angle((to - via).heading() - (via - from).heading());
            let is_straight = turned.abs() < CHORD / TIGHTEST_RADIUS;
            is_straight && self.limits[self.leg_at(middle)] == self.limit()
        })
    }

    fn leg_at(&self, station: f64) -> usize {
        self.stations.partition_point(|&s| s <= station).clamp(1, self.points.len() - 1) - 1
    }

    fn point_at(&self, station: f64) -> Vector {
        let leg = self.leg_at(station);
        let (from, to) = (self.points[leg], self.points[leg + 1]);
        let length = self.stations[leg + 1] - self.stations[leg];
        from + (to - from) * ((station - self.stations[leg]) / length)
    }
}

fn distance_to_leg(point: Vector, from: Vector, to: Vector) -> f64 {
    let way = to - from;
    let along = (point - from).dot(way) / way.dot(way).max(f64::MIN_POSITIVE);
    (from + way * along.clamp(0.0, 1.0) - point).length()
}

/// The place `east` and `north` metres from Hamburg's first point.
fn place(east: f64, north: f64) -> Position {
    let parallel = METRES_PER_DEGREE * HAMBURG_ORIGIN.latitude.to_radians().cos();
    Position::new(
        HAMBURG_ORIGIN.latitude + north / METRES_PER_DEGREE,
        HAMBURG_ORIGIN.longitude + east / parallel,
    )
}

/// A GPX track through places given in metres east and north.
fn track(places: &[(f64, f64)]) -> String {
    let places: Vec<_> = places.iter().map(|&place| (place, None)).collect();
    track_with_limits(&places)
}

/// The same with a `maxspeed` at some of the places.
fn track_with_limits(places: &[((f64, f64), Option<&str>)]) -> String {
    let mut gpx =
        String::from(r#"<gpx xmlns:n="https://github.com/lloesche/nactwin"><trk><trkseg>"#);
    for &((east, north), limit) in places {
        let Position { latitude, longitude } = place(east, north);
        write!(gpx, r#"<trkpt lat="{latitude}" lon="{longitude}">"#).unwrap();
        if let Some(limit) = limit {
            write!(gpx, "<extensions><n:maxspeed>{limit}</n:maxspeed></extensions>").unwrap();
        }
        gpx.push_str("</trkpt>");
    }
    gpx + "</trkseg></trk></gpx>"
}

/// `gpx` with its speed limits made into something a route doesn't know.
fn without_limits(gpx: &str) -> String {
    gpx.replace("maxspeed", "unknown")
}

/// Drives an open route from its first point until the car stands, close to the route all the
/// way and at every part of it in turn.
fn drive_to_the_end(places: &[(f64, f64)]) {
    let gpx = track(places);
    let route = Route::from_gpx(&gpx).unwrap();
    let mut watcher = Watcher::of(&gpx, 1);
    let heading = (watcher.points[1] - watcher.points[0]).heading().to_degrees();
    let mut car = Car::at(place(places[0].0, places[0].1), heading, &route);
    loop {
        car.tick(50);
        watcher.watch(&car);
        if car.pose.speed_mps == 0.0 {
            break;
        }
    }
    let last = *watcher.points.last().unwrap();
    let missed = (watcher.plane.project(car.pose.position) - last).length();
    assert!(watcher.at_last_leg() && missed < 5.0, "stands {missed} m from the last point");
    for _ in 0..100 {
        car.tick(50);
        assert_eq!(car.pose.speed_mps, 0.0, "the car stays");
    }
}

/// Drives two laps around Hamburg from the first point, and returns how many metres were clear.
/// There the car goes as fast as `limit_kmh` and the road allow, and nowhere faster.
fn drive_around_hamburg(gpx: &str, limit_kmh: u16) -> f64 {
    let route = Route::from_gpx(gpx).unwrap();
    let mut watcher = Watcher::of(gpx, 2);
    let mut car = Car::at(HAMBURG_ORIGIN, 25.0, &route);
    let mut clear_way = 0.0;
    while !watcher.at_last_leg() {
        car.tick(limit_kmh);
        watcher.watch(&car);
        let speed = car.speed_kmh();
        assert!(speed < f64::from(limit_kmh) + 0.01, "{speed} km/h");
        if watcher.is_clear() {
            clear_way += car.pose.speed_mps * DRIVING_TICK.as_secs_f64();
            let allowed = watcher.limit().min(f64::from(limit_kmh));
            assert!(speed > allowed - 0.5, "{speed} of {allowed} km/h on a clear stretch");
        }
    }
    clear_way
}

#[test]
fn two_laps_around_hamburg_stay_on_the_line_and_within_comfort() {
    let clear_way = drive_around_hamburg(&without_limits(HAMBURG), 130);
    assert!(clear_way > 10_000.0, "only {clear_way} m were clear");
}

#[test]
fn two_laps_around_hamburg_keep_to_the_speed_limits() {
    let clear_way = drive_around_hamburg(HAMBURG, 130);
    assert!(clear_way > 10_000.0, "only {clear_way} m were clear");
}

/// Each stretch is long enough to reach its limit, or 90 km/h where there is none.
#[test]
fn the_car_slows_down_before_a_lower_limit_and_speeds_up_after_a_higher_one() {
    let gpx = track_with_limits(&[
        ((0.0, 0.0), None),
        ((0.0, 600.0), Some("50")),
        ((0.0, 700.0), None),
        ((0.0, 900.0), Some("none")),
        ((0.0, 1500.0), Some("30")),
        ((200.0, 1500.0), Some("70")),
        ((600.0, 1500.0), Some("10")),
        ((700.0, 1500.0), None),
    ]);
    let mut watcher = Watcher::of(&gpx, 1);
    let mut car = Car::at(place(0.0, 0.0), 0.0, &Route::from_gpx(&gpx).unwrap());
    let mut fastest = [0.0_f64; 7];
    loop {
        car.tick(90);
        watcher.watch(&car);
        fastest[watcher.leg] = fastest[watcher.leg].max(car.speed_kmh());
        if car.pose.speed_mps == 0.0 {
            break;
        }
    }
    assert!(watcher.at_last_leg());
    assert_eq!(fastest.map(f64::round), [90.0, 50.0, 50.0, 90.0, 30.0, 70.0, 10.0]);
}

#[test]
fn around_a_loop_the_last_limit_holds_on_across_the_start() {
    let gpx = track_with_limits(&[
        ((0.0, 0.0), None),
        ((0.0, 300.0), Some("70")),
        ((300.0, 300.0), None),
        ((300.0, 0.0), Some("30")),
        ((0.0, 0.0), None),
    ]);
    let mut car = Car::at(place(0.0, 0.0), 0.0, &Route::from_gpx(&gpx).unwrap());
    let mut fastest = 0.0_f64;
    for _ in 0..200 {
        car.tick(90);
        fastest = fastest.max(car.speed_kmh());
    }
    assert_eq!(fastest.round(), 30.0);
}

/// Also where the car leaves the line to get to the end.
#[test]
fn a_car_beside_the_end_keeps_to_the_limit_there() {
    let gpx = track_with_limits(&[((0.0, 0.0), Some("10")), ((0.0, 200.0), None)]);
    let mut car = Car::at(place(0.0, 230.0), 0.0, &Route::from_gpx(&gpx).unwrap());
    for _ in 0..600 {
        car.tick(50);
        assert!(car.speed_kmh() < 10.01, "{} km/h", car.speed_kmh());
    }
    let missed = Plane::at(place(0.0, 200.0)).project(car.pose.position).length();
    assert!(car.pose.speed_mps == 0.0 && missed < 5.0, "stands {missed} m from the end");
}

/// Every so often along the loop, on both sides, facing eight ways.
#[test]
fn the_car_finds_to_the_route_from_beside_it() {
    let route = Route::from_gpx(HAMBURG).unwrap();
    let Watcher { plane, points, .. } = Watcher::of(HAMBURG, 1);
    for leg in points.windows(2).step_by(40) {
        let way = leg[1] - leg[0];
        let aside = Vector { east: -way.north, north: way.east } * (30.0 / way.length());
        for start in [leg[0] + aside, leg[0] - aside] {
            for heading in (0..360).step_by(45) {
                let mut car = Car::at(place(start.east, start.north), f64::from(heading), &route);
                for _ in 0..600 {
                    car.tick(130);
                }
                // From here on the car is on the route and stays there.
                for _ in 0..100 {
                    car.tick(130);
                    let position = plane.project(car.pose.position);
                    let distance = points
                        .windows(2)
                        .map(|leg| distance_to_leg(position, leg[0], leg[1]))
                        .fold(f64::INFINITY, f64::min);
                    assert!(
                        distance <= MAX_DISTANCE,
                        "{distance} m from the route after starting at {start:?} facing {heading}°"
                    );
                }
            }
        }
    }
}

#[test]
fn an_open_route_ends_with_the_car_standing_at_its_last_point() {
    drive_to_the_end(&[(0.0, 0.0), (0.0, 200.0)]);
    drive_to_the_end(&[(0.0, 0.0), (0.0, 200.0), (150.0, 200.0), (150.0, 210.0)]);
}

/// Around the end and beyond it, facing eight ways.
#[test]
fn a_car_that_starts_beside_the_end_drives_to_it() {
    let route = Route::from_gpx(&track(&[(0.0, 0.0), (0.0, 200.0)])).unwrap();
    for (east, north) in (-6..=6).flat_map(|e| (-1..=6).map(move |n| (e * 5, 200 + n * 5))) {
        let start = place(f64::from(east), f64::from(north));
        for heading in (0..360).step_by(45) {
            let mut car = Car::at(start, f64::from(heading), &route);
            for _ in 0..400 {
                car.tick(50);
            }
            let missed = Plane::at(place(0.0, 200.0)).project(car.pose.position).length();
            assert!(
                car.pose.speed_mps == 0.0 && missed < 5.0,
                "{missed} m from the end after starting at {east}, {north} facing {heading}°"
            );
        }
    }
}

#[test]
fn where_the_route_crosses_itself_the_car_goes_straight_on() {
    drive_to_the_end(&[(0.0, 0.0), (0.0, 200.0), (100.0, 200.0), (100.0, 100.0), (-150.0, 100.0)]);
}

#[test]
fn take_over_keeps_progress_where_route_reuses_a_street() {
    // Drive once around a block, then reuse the first north-bound street (0,0)->(0,100) and
    // continue straight to (0, 250). Taking over on the second pass must not jump back to pass 1.
    let places = [(0.0, 0.0), (0.0, 100.0), (100.0, 100.0), (100.0, 0.0), (0.0, 0.0), (0.0, 250.0)];
    let gpx = track(&places);
    let route = Route::from_gpx(&gpx).unwrap();
    let mut watcher = Watcher::of(&gpx, 1);
    let mut car = Car::at(place(0.0, 0.0), 0.0, &route);
    let mut took_over = false;
    for _ in 0..4000 {
        car.tick(50);
        watcher.watch(&car);
        // Once on the final leg (second pass along the reused street), simulate releasing the wheel.
        if !took_over && watcher.at_last_leg() {
            let pos = watcher.plane.project(car.pose.position);
            if pos.north > 30.0 && pos.north < 70.0 {
                car.follower.take_over(f64::from(car.last.steering_deg));
                took_over = true;
            }
        }
        if car.pose.speed_mps == 0.0 {
            break;
        }
    }
    assert!(took_over, "car never reached the reused street's second pass");
    let last = *watcher.points.last().unwrap();
    let missed = (watcher.plane.project(car.pose.position) - last).length();
    assert!(
        watcher.at_last_leg() && missed < 5.0,
        "after take_over on reused street, car must finish route instead of looping back (missed {missed} m)"
    );
}

#[test]
fn where_the_route_touches_itself_the_car_carries_on_in_order() {
    // Twice around the same block, then on along the first street.
    let block = [(0.0, 100.0), (100.0, 100.0), (100.0, 0.0), (0.0, 0.0)];
    let mut places = vec![(0.0, 0.0)];
    places.extend(block);
    places.extend(block);
    places.push((0.0, 250.0));
    drive_to_the_end(&places);
    // Two blocks that meet at a corner.
    drive_to_the_end(&[
        (0.0, 0.0),
        (100.0, 0.0),
        (100.0, 100.0),
        (200.0, 100.0),
        (200.0, 200.0),
        (100.0, 200.0),
        (100.0, 100.0),
        (0.0, 100.0),
        (0.0, 20.0),
    ]);
}

/// Drives north to `far_end` and back in one or more laps, and returns how often the car turned
/// round. No car can do that within 4 m of a line, but it needs little more.
fn drive_out_and_back(car: &mut Car, far_end: f64, ticks: usize) -> usize {
    let plane = Plane::at(HAMBURG_ORIGIN);
    let mut turns = 0;
    let mut is_northbound = true;
    for _ in 0..ticks {
        car.tick(50);
        let Vector { east, north } = plane.project(car.pose.position);
        let is_turning = north < 30.0 || north > far_end - 30.0;
        let allowed = if is_turning { 10.0 } else { 1.0 };
        assert!(east.abs() < allowed, "{east} m beside the road at {:?}", car.pose);
        assert!((-10.0..far_end + 10.0).contains(&north), "beyond the road at {:?}", car.pose);
        let faces_north = car.pose.heading_deg.to_radians().cos() > 0.0;
        if !is_turning && faces_north != is_northbound {
            is_northbound = faces_north;
            turns += 1;
        }
    }
    turns
}

/// With roads of several lengths, as the turn comes at another place between the line's samples
/// each time, and with a way back that is a little beside the way there.
#[test]
fn where_the_route_turns_back_on_itself_the_car_turns_round() {
    for far_end in (0..40).map(|step| 480.0 + 0.13 * f64::from(step)) {
        for aside in [0.0, 0.4] {
            let places = [(0.0, 0.0), (0.0, far_end), (aside, far_end), (aside, 250.0)];
            let route = Route::from_gpx(&track(&places)).unwrap();
            let mut car = Car::at(place(0.0, 0.0), 0.0, &route);
            assert_eq!(drive_out_and_back(&mut car, far_end, 1000), 1);
            let missed = Plane::at(place(aside, 250.0)).project(car.pose.position).length();
            assert_eq!(car.pose.speed_mps, 0.0);
            assert!(missed < 5.0, "stands {missed} m from the last point");
        }
    }
}

#[test]
fn a_loop_out_and_back_is_driven_lap_after_lap() {
    let route = Route::from_gpx(&track(&[(0.0, 0.0), (0.0, 500.0), (0.0, 0.0)])).unwrap();
    let mut car = Car::at(place(0.0, 0.0), 0.0, &route);
    let turns = drive_out_and_back(&mut car, 500.0, 3000);
    assert!(turns >= 5, "only {turns} turns in five minutes");
}

#[test]
fn only_track_points_make_a_route() {
    let no_track = r#"<gpx><wpt lat="1" lon="1"/><rte><rtept lat="1" lon="2"/></rte></gpx>"#;
    assert!(matches!(Route::from_gpx(no_track), Err(RouteError::NoLength)));
    assert!(matches!(Route::from_gpx(&track(&[(5.0, 5.0); 3])), Err(RouteError::NoLength)));
    assert!(matches!(Route::from_gpx("no XML"), Err(RouteError::Xml(_))));
    let off_the_earth = r#"<gpx><trk><trkseg><trkpt lat="1" lon="2"/><trkpt lat="91" lon="2"/></trkseg></trk></gpx>"#;
    assert!(matches!(Route::from_gpx(off_the_earth), Err(RouteError::InvalidPoint(2))));
}

#[test]
fn a_speed_limit_is_whole_kmh_above_zero_or_none() {
    let with_limit = |limit| {
        Route::from_gpx(&track_with_limits(&[((0.0, 0.0), None), ((0.0, 99.0), Some(limit))]))
    };
    for valid in ["30", " 120 ", "none"] {
        assert!(with_limit(valid).is_ok(), "{valid:?}");
    }
    for invalid in ["", "0", "-30", "fast"] {
        assert!(matches!(with_limit(invalid), Err(RouteError::InvalidLimit(2))), "{invalid:?}");
    }
}

#[test]
fn hamburg_loop_marks_elbtunnel_and_rejects_invalid_tunnel_tag() {
    let route = Route::hamburg_loop();
    // Outside before Waltershof south portal, inside Elbtunnel, outside after Othmarschen portal.
    assert!(!route.in_tunnel(Position::new(53.536389, 9.930811)));
    assert!(route.in_tunnel(Position::new(53.541277, 9.919944)));
    assert!(route.in_tunnel(Position::new(53.546451, 9.907669)));
    assert!(!route.in_tunnel(Position::new(53.555001, 9.897575)));

    let bad_tunnel = r#"<gpx xmlns:nactwin="https://github.com/lloesche/nactwin"><trk><trkseg>
        <trkpt lat="53.54" lon="9.92"><extensions><nactwin:tunnel>maybe</nactwin:tunnel></extensions></trkpt>
        <trkpt lat="53.55" lon="9.92"/>
    </trkseg></trk></gpx>"#;
    assert!(matches!(Route::from_gpx(bad_tunnel), Err(RouteError::InvalidTunnel(1))));
}
