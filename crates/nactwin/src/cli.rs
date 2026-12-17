//! Command line. Files dropped onto the executable arrive as plain arguments.

use std::ffi::OsString;
use std::net::SocketAddr;
use std::path::PathBuf;

pub const USAGE: &str = "\
nactwin — virtual cockpit for the emulated Continental NAC head unit

usage: nactwin [options] [files...]

Files are firmware update packages, map update packages, keys and unit licenses; they can also be
dropped onto the executable or into the window.

options:
  --vnc <addr>         attach to an emulator already running with its display at <addr>
                       instead of starting one; without files right away
  --serial <addr>      with --vnc: the emulator's serial console is at <addr>
  --touch <addr>       with --vnc: the emulator's touch link is at <addr>
  --start              press START right away: the head unit boots once its firmware is
                       read (otherwise it waits for START/STOP in the cockpit)
  --console            start with the laptop's serial console enlarged over the cockpit
  --no-atb             the car has no telematics box (by default it has one: the SOS and
                       assistance buttons in the roof, and the head unit's mobile data)
  --runtime <dir>      the emulator's runtime: QEMU, guest kernel, nac-init, guest files
                       (default: $NACTWIN_RUNTIME, else runtime next to the program)
  --wsl <distro>       run QEMU in this WSL distribution (Windows)
  --data-dir <dir>     where prepared firmware is kept (default: nactwin-data next to the program)
  --screenshot <png>   save a picture of the window and quit
  --after <seconds>    wait this long before the screenshot (default 3)
  --size <W>x<H>       window size in points
  -h, --help           this text
";

#[derive(Clone, Debug, PartialEq)]
pub struct Options {
    pub files: Vec<PathBuf>,
    /// Set when given explicitly.
    pub vnc: Option<SocketAddr>,
    /// The serial console of the emulator given by `vnc`.
    pub serial: Option<SocketAddr>,
    /// The touch link of the emulator given by `vnc`.
    pub touch: Option<SocketAddr>,
    pub enlarge_console: bool,
    /// The car has a telematics box.
    pub telematics_box: bool,
    /// Press START at the start.
    pub start: bool,
    pub data_dir: Option<PathBuf>,
    pub runtime: Option<PathBuf>,
    pub wsl: Option<String>,
    pub screenshot: Option<Screenshot>,
    pub size: Option<[f32; 2]>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Screenshot {
    pub path: PathBuf,
    pub after_secs: f32,
}

#[derive(Debug, PartialEq)]
pub enum Command {
    Run(Box<Options>),
    Help,
}

pub fn parse(args: impl IntoIterator<Item = OsString>) -> Result<Command, String> {
    let mut options = Options {
        files: Vec::new(),
        vnc: None,
        serial: None,
        touch: None,
        enlarge_console: false,
        telematics_box: true,
        start: false,
        data_dir: None,
        runtime: None,
        wsl: None,
        screenshot: None,
        size: None,
    };
    let mut after_secs = 3.0;
    let mut screenshot = None;
    let mut args = args.into_iter();
    while let Some(arg) = args.next() {
        let Some(flag) = arg.to_str().filter(|a| a.starts_with('-')) else {
            options.files.push(arg.into());
            continue;
        };
        let mut value = || args.next().ok_or_else(|| format!("{flag} needs a value"));
        match flag {
            "-h" | "--help" => return Ok(Command::Help),
            "--vnc" | "--serial" | "--touch" => {
                let addr = value()?;
                let addr = addr.to_string_lossy();
                let addr = addr.parse().map_err(|_| format!("{flag}: not an address: {addr}"))?;
                *match flag {
                    "--vnc" => &mut options.vnc,
                    "--serial" => &mut options.serial,
                    _ => &mut options.touch,
                } = Some(addr);
            }
            "--console" => options.enlarge_console = true,
            "--no-atb" => options.telematics_box = false,
            "--start" => options.start = true,
            "--data-dir" => options.data_dir = Some(value()?.into()),
            "--runtime" => options.runtime = Some(value()?.into()),
            "--wsl" => options.wsl = Some(value()?.to_string_lossy().into_owned()),
            "--screenshot" => screenshot = Some(PathBuf::from(value()?)),
            "--after" => {
                let secs = value()?;
                let secs = secs.to_string_lossy();
                after_secs = secs
                    .parse()
                    .ok()
                    .filter(|s: &f32| s.is_finite() && *s >= 0.0)
                    .ok_or_else(|| format!("--after: not a number of seconds: {secs}"))?;
            }
            "--size" => {
                let size = value()?;
                let size = size.to_string_lossy();
                options.size = Some(parse_size(&size).ok_or_else(|| format!("--size: {size}"))?);
            }
            _ => return Err(format!("unknown option {flag}")),
        }
    }
    if options.start && options.vnc.is_some() {
        return Err(
            "--start powers a head unit started here, not one attached to with --vnc".into()
        );
    }
    if options.serial.is_some() && options.vnc.is_none() {
        return Err("--serial needs --vnc: it names the console of an emulator to attach to".into());
    }
    if options.touch.is_some() && options.vnc.is_none() {
        return Err(
            "--touch needs --vnc: it names the touch link of an emulator to attach to".into()
        );
    }
    options.screenshot = screenshot.map(|path| Screenshot { path, after_secs });
    Ok(Command::Run(Box::new(options)))
}

fn parse_size(s: &str) -> Option<[f32; 2]> {
    let (w, h) = s.split_once('x')?;
    let (w, h): (f32, f32) = (w.parse().ok()?, h.parse().ok()?);
    (w >= 100.0 && h >= 100.0).then_some([w, h])
}

#[cfg(test)]
mod tests {
    use super::*;

    fn run(args: &[&str]) -> Result<Command, String> {
        parse(args.iter().map(OsString::from))
    }

    #[test]
    fn files_and_options() {
        let Command::Run(o) = run(&[
            "fw.tar",
            "--vnc",
            "127.0.0.1:5940",
            "maps.tar",
            "--screenshot",
            "out.png",
            "--after",
            "1.5",
            "--size",
            "1280x720",
            "--runtime",
            "rt",
            "--wsl",
            "Fedora",
            "--serial",
            "127.0.0.1:4646",
            "--touch",
            "127.0.0.1:4648",
            "--console",
        ])
        .unwrap() else {
            panic!()
        };
        assert_eq!(o.files, [PathBuf::from("fw.tar"), PathBuf::from("maps.tar")]);
        assert_eq!(o.vnc, Some("127.0.0.1:5940".parse().unwrap()));
        assert_eq!(o.screenshot, Some(Screenshot { path: "out.png".into(), after_secs: 1.5 }));
        assert_eq!(o.size, Some([1280.0, 720.0]));
        assert_eq!((o.runtime, o.wsl), (Some("rt".into()), Some("Fedora".into())));
        assert_eq!((o.serial, o.enlarge_console), (Some("127.0.0.1:4646".parse().unwrap()), true));
        assert_eq!(o.touch, Some("127.0.0.1:4648".parse().unwrap()));
    }

    #[test]
    fn defaults_and_errors() {
        let Command::Run(o) = run(&["--screenshot", "a.png"]).unwrap() else { panic!() };
        assert_eq!(o.screenshot.unwrap().after_secs, 3.0);
        assert_eq!(run(&["--help"]).unwrap(), Command::Help);
        assert!(run(&["--vnc"]).is_err());
        assert!(run(&["--vnc", "localhost"]).is_err());
        assert!(run(&["--after", "-1"]).is_err());
        assert!(run(&["--size", "big"]).is_err());
        assert!(run(&["--frobnicate"]).is_err());
        assert!(run(&["--serial", "127.0.0.1:4446"]).is_err(), "only with --vnc");
        assert!(run(&["--touch", "127.0.0.1:4448"]).is_err(), "only with --vnc");
        assert!(!o.start, "the head unit waits for START");
        let Command::Run(o) = run(&["fw.tar", "--start"]).unwrap() else { panic!() };
        assert!(o.start);
        assert!(run(&["--start", "--vnc", "127.0.0.1:5940"]).is_err(), "nothing to power");
    }
}
