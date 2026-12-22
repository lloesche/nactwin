//! What is on air where the emulated car is: builds the transmitter catalogue, shows the
//! reception at a place, and serves a running emulator's radio.
//!
//! See `USAGE`.

use std::error::Error;
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime};

use nac_broadcast::audio::Output;
use nac_broadcast::bundled;
use nac_broadcast::geo::Position;
use nac_broadcast::host::{Broadcast, Settings, Sound};
use nac_broadcast::import::{self, CATEGORIES};
use nac_broadcast::reception;
use nac_broadcast::streams;
use nac_broadcast::transmitter::Catalogue;
use nac_gnss::fix::{Fix, UtcTime};
use nac_gnss::host::PositionLink;

const USAGE: &str = "\
usage: nac-broadcast <command> [options]

  import --catalogue <file> [--attribution <file>] [--category <name>]...
        build the transmitter catalogue from the German Wikipedia's articles on transmitter
        sites (default: the trees of Germany and its neighbours; one request at a time);
        --attribution writes ATTRIBUTION.md listing every contributing article
  streams [--catalogue <file>] --output <file>
        prefetch live stream URLs from radio-browser.info for every programme in the
        catalogue (default: the bundled catalogue)
  at <lat>,<lon> [--catalogue <file>]
        the stations on air at a place, as the radio link would carry them (default: the
        bundled catalogue)
  serve <lat>,<lon> --radio <addr> [--catalogue <file>] [--position <addr>] [options]
        serve a running emulator's radio link (and position link) with the car parked at a
        place: the stations on air there, and the sound of the one the radio plays
          --altitude <m>          the place's height above sea level (default 0)
          --drive-to <lat>,<lon>  drive there in a straight line
          --speed <km/h>          at this speed (default 50)
          --sound <where>         speakers (the default output device), none, or a WAV file
          --streams <file>        local cache of live stream lookups layered over the bundled
                                  table (default: streams.tsv next to --catalogue, if given)
          --for <seconds>         stop after this long (default: run until killed)

The bundled FM transmitter catalogue is adapted from German Wikipedia articles on transmitter
sites (https://de.wikipedia.org; coordinates, scaled heights and FM tables normalised to TSV)
under CC BY-SA 4.0 (https://creativecommons.org/licenses/by-sa/4.0/); authors are listed in
each source article's revision history (see ATTRIBUTION.md alongside the catalogue).";

fn main() -> ExitCode {
    env_logger::Builder::from_env(env_logger::Env::default().default_filter_or("info")).init();
    let args: Vec<String> = std::env::args().skip(1).collect();
    if args.is_empty() || args.iter().any(|arg| matches!(arg.as_str(), "-h" | "--help")) {
        println!("{USAGE}");
        return ExitCode::SUCCESS;
    }
    match run(&args) {
        Ok(()) => ExitCode::SUCCESS,
        Err(err) => {
            eprintln!("nac-broadcast: {err}");
            ExitCode::FAILURE
        }
    }
}

fn run(args: &[String]) -> Result<(), Box<dyn Error>> {
    let (command, rest) = args.split_first().ok_or(USAGE)?;
    let options = Options::parse(rest)?;
    match command.as_str() {
        "import" => {
            let path = options.catalogue.ok_or("import needs --catalogue")?;
            let categories: Vec<&str> = if options.categories.is_empty() {
                CATEGORIES.to_vec()
            } else {
                options.categories.iter().map(String::as_str).collect()
            };
            let catalogue =
                import::import(&import::agent(), &categories, |news| eprintln!("{news}"))?;
            write_file(&path, &catalogue.to_string())?;
            eprintln!("{} transmitters in {}", catalogue.transmitters().len(), path.display());
            if let Some(attribution) = options.attribution {
                write_file(&attribution, &import::attribution_markdown(&catalogue))?;
                eprintln!("attribution in {}", attribution.display());
            }
        }
        "streams" => {
            let output = options.output.ok_or("streams needs --output")?;
            let catalogue = load_or_bundled(options.catalogue.as_deref())?;
            let programmes = catalogue.transmitters().iter().map(|t| t.programme.as_str());
            let found =
                streams::prefetch(&streams::agent(), programmes, |news| eprintln!("{news}"))?;
            let date = UtcTime::from_system(SystemTime::now());
            let fetched = format!("{:04}-{:02}-{:02}", date.year, date.month, date.day);
            let table = streams::format_table(&found, &fetched);
            write_file(&output, &table)?;
            eprintln!("{} streams in {}", found.len(), output.display());
        }
        "at" => {
            let place = options.place.ok_or("at needs a place")?;
            let catalogue = load_or_bundled(options.catalogue.as_deref())?;
            for received in reception::on_air(&catalogue, &place) {
                let transmitter = &catalogue.transmitters()[received.transmitter];
                let km = transmitter.position.distance_km(&place);
                println!("{:<70} {km:>5.0} km  {}", received.station.to_string(), transmitter.site);
            }
        }
        "serve" => serve(options)?,
        _ => return Err(format!("unknown command {command:?}\n{USAGE}").into()),
    }
    Ok(())
}

/// Serves an emulator's radio until the time is up (or forever).
fn serve(options: Options) -> Result<(), Box<dyn Error>> {
    let place = options.place.ok_or("serve needs a place")?;
    let catalogue = Arc::new(load_or_bundled(options.catalogue.as_deref())?);
    let radio = options.radio.ok_or("serve needs --radio")?;
    let streams = options
        .streams
        .or_else(|| options.catalogue.as_deref().map(|path| path.with_file_name("streams.tsv")));
    let sound = match options.sound.as_deref() {
        None | Some("speakers") => Some(Output::Speakers),
        Some("none") => None,
        Some(file) => Some(Output::Record(file.into())),
    };
    let fix = |at: Position, speed: f64, course: f64| Fix {
        latitude: at.latitude,
        longitude: at.longitude,
        altitude: options.altitude,
        speed,
        course,
    };
    // the one owner of the car's place: the GNSS receiver and the radio hear the same
    let position = options.position.map(|addr| PositionLink::spawn(addr, fix(place, 0.0, 0.0)));
    let sound = sound.map(|output| Sound { output, streams });
    let broadcast = Broadcast::start(Settings { catalogue, sound, traffic: true }, place, radio);
    let started = Instant::now();
    let deadline = options.duration.map(|duration| started + duration);
    let mut car = place;
    let speed = options.speed / 3.6;
    loop {
        if deadline.is_some_and(|deadline| Instant::now() >= deadline) {
            return Ok(());
        }
        std::thread::sleep(Duration::from_secs(1));
        let Some(destination) = options.drive_to else { continue };
        let left = car.distance_km(&destination);
        if left < 0.001 {
            continue;
        }
        let course = car.bearing_to(&destination);
        let step = (speed / 1000.0).min(left);
        car = car.moved(course, step);
        let arrived = step >= left;
        broadcast.move_to(car);
        if let Some(position) = &position {
            position.move_to(fix(car, if arrived { 0.0 } else { speed }, course), true);
        }
    }
}

/// Reads a catalogue file, or returns the bundled catalogue when `path` is `None`.
fn load_or_bundled(path: Option<&Path>) -> Result<Catalogue, Box<dyn Error>> {
    match path {
        Some(path) => {
            let text = std::fs::read_to_string(path)
                .map_err(|err| format!("{}: {err}", path.display()))?;
            Ok(Catalogue::parse(&text)?)
        }
        None => Ok(bundled::catalogue()),
    }
}

fn write_file(path: &Path, text: &str) -> Result<(), Box<dyn Error>> {
    if let Some(parent) = path.parent().filter(|parent| !parent.as_os_str().is_empty()) {
        std::fs::create_dir_all(parent).map_err(|err| format!("{}: {err}", parent.display()))?;
    }
    let mut tmp = path.as_os_str().to_owned();
    tmp.push(format!(".{}.tmp", std::process::id()));
    let tmp = PathBuf::from(tmp);
    let written = std::fs::write(&tmp, text).and_then(|()| std::fs::rename(&tmp, path));
    if let Err(err) = written {
        let _ = std::fs::remove_file(&tmp);
        return Err(format!("{}: {err}", path.display()).into());
    }
    Ok(())
}

struct Options {
    catalogue: Option<PathBuf>,
    attribution: Option<PathBuf>,
    output: Option<PathBuf>,
    categories: Vec<String>,
    place: Option<Position>,
    radio: Option<SocketAddr>,
    position: Option<SocketAddr>,
    altitude: f64,
    drive_to: Option<Position>,
    /// km/h.
    speed: f64,
    sound: Option<String>,
    streams: Option<PathBuf>,
    duration: Option<Duration>,
}

impl Options {
    fn parse(args: &[String]) -> Result<Self, String> {
        let mut options = Options {
            catalogue: None,
            attribution: None,
            output: None,
            categories: Vec::new(),
            place: None,
            radio: None,
            position: None,
            altitude: 0.0,
            drive_to: None,
            speed: 50.0,
            sound: None,
            streams: None,
            duration: None,
        };
        let mut args = args.iter();
        while let Some(arg) = args.next() {
            let mut value = || args.next().ok_or_else(|| format!("{arg} needs a value"));
            match arg.as_str() {
                "--catalogue" => options.catalogue = Some(value()?.into()),
                "--attribution" => options.attribution = Some(value()?.into()),
                "--output" => options.output = Some(value()?.into()),
                "--category" => options.categories.push(value()?.clone()),
                "--radio" => options.radio = Some(address(value()?)?),
                "--position" => options.position = Some(address(value()?)?),
                "--altitude" => options.altitude = number(value()?)?,
                "--drive-to" => options.drive_to = Some(value()?.parse()?),
                "--speed" => options.speed = number(value()?)?,
                "--sound" => options.sound = Some(value()?.clone()),
                "--streams" => options.streams = Some(value()?.into()),
                "--for" => options.duration = Some(Duration::from_secs_f64(number(value()?)?)),
                place if !place.starts_with('-') && options.place.is_none() => {
                    options.place = Some(place.parse()?);
                }
                _ => return Err(format!("unexpected argument {arg:?}\n{USAGE}")),
            }
        }
        Ok(options)
    }
}

fn address(text: &str) -> Result<SocketAddr, String> {
    text.parse().map_err(|_| format!("{text:?} is not an address (127.0.0.1:<port>)"))
}

fn number(text: &str) -> Result<f64, String> {
    text.parse()
        .ok()
        .filter(|n: &f64| n.is_finite() && *n >= 0.0)
        .ok_or_else(|| format!("{text:?} is not a number"))
}
