// Release builds are GUI applications on Windows: no console window behind the cockpit.
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::sync::Arc;

use eframe::egui;
use nac_broadcast::audio::Output;
use nac_broadcast::host::{Settings as BroadcastSettings, Sound};
use nac_broadcast::transmitter::Catalogue;
use nactwin::app::{Config, NactwinApp};
use nactwin::car::CarSettings;
use nactwin::cli::{self, Command, Options, RadioSound};
use nactwin::firmware::PackageFirmware;
use nactwin::installed::Record;
use nactwin::machine::{
    Endpoints, ExternalLauncher, Launcher, QemuLauncher, Runtime, UnavailableLauncher, folder,
};
use nactwin::session::Session;
use nactwin::settings::{Place, Settings};

fn main() -> ExitCode {
    #[cfg(windows)]
    os::attach_parent_console();
    env_logger::Builder::from_env(env_logger::Env::default().default_filter_or("info")).init();

    let options = match cli::parse(std::env::args_os().skip(1)) {
        Ok(Command::Run(options)) => *options,
        Ok(Command::Help) => {
            print!("{}", cli::USAGE);
            return ExitCode::SUCCESS;
        }
        Err(error) => {
            eprintln!("nactwin: {error}\n\n{}", cli::USAGE);
            return ExitCode::from(2);
        }
    };

    let data_dir = options.data_dir.clone().unwrap_or_else(default_data_dir);
    // Without files, an address on the command line means: show that display now.
    let attach = options.vnc.filter(|_| options.files.is_empty());

    let firmware = Arc::new(PackageFirmware::new(data_dir.join("keys")));
    // The car's head unit: its NAND and eMMC, and the record of what is installed on it.
    let machine = folder::open(&data_dir.join("machines"), MACHINE);
    let (launcher, launcher_error, car_notice) = launcher(&options, &data_dir, &machine.dir);
    let record = Record::new(&machine.dir);

    let viewport = egui::ViewportBuilder::default()
        .with_title("nactwin")
        .with_app_id("nactwin")
        .with_inner_size(options.size.unwrap_or([1600.0, 940.0]))
        .with_min_inner_size([800.0, 480.0])
        .with_drag_and_drop(true);
    let native = eframe::NativeOptions { viewport, ..Default::default() };
    let config = Config {
        files: options.files,
        attach,
        attach_console: attach.and(options.serial),
        attach_touch: attach.and(options.touch),
        attach_vuc: attach.and(options.vuc),
        enlarge_console: options.enlarge_console,
        telematics_box: options.telematics_box,
        cluster_guidance: options.cluster_guidance,
        start: options.start,
        screenshot: options.screenshot,
    };

    let result = eframe::run_native(
        "nactwin",
        native,
        Box::new(move |cc| {
            let ctx = cc.egui_ctx.clone();
            let mut session =
                Session::new(firmware, launcher, data_dir, record, move || ctx.request_repaint());
            for notice in machine.notices.into_iter().chain(car_notice) {
                session.report_info(notice);
            }
            if let Some(error) = launcher_error {
                session.report_error(error);
            }
            Ok(Box::new(NactwinApp::new(&cc.egui_ctx, session, config)))
        }),
    );
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            log::error!("{error}");
            ExitCode::FAILURE
        }
    }
}

/// The machine's folder name below `machines/` in the data folder.
const MACHINE: &str = "default";

/// The transmitter catalogue in the data folder (`nac-broadcast import` makes it).
const CATALOGUE: &str = "broadcast/transmitters.tsv";
/// The stations' streams found, cached in the data folder.
const STREAMS: &str = "broadcast/streams.tsv";

/// The car of the machines started here: parked at `--place`, else the settings' place, else
/// the default; its radio receiving what is on air there from the transmitter catalogue in the
/// data folder and playing it unless turned off. Without a catalogue the radio receives the
/// emulated chip's built-in test stations; the second value says why, for the user.
fn car(options: &Options, data_dir: &Path) -> (CarSettings, Option<String>) {
    let settings = Settings::load(data_dir).unwrap_or_else(|err| {
        log::error!("{err}");
        Settings::default()
    });
    let place = options.place.map(Place::at).or(settings.place).unwrap_or(Place::DEFAULT);
    log::info!("the car is parked at {place:?}");
    let path = data_dir.join(CATALOGUE);
    let catalogue = std::fs::read_to_string(&path)
        .map_err(|err| format!("there is no transmitter catalogue ({}: {err})", path.display()))
        .and_then(|text| Catalogue::parse(&text).map_err(|err| err.to_string()));
    let catalogue = match catalogue {
        Ok(catalogue) => catalogue,
        Err(err) => {
            let notice = format!(
                "The radio receives its built-in test stations: {err}. `nac-broadcast import \
                 --catalogue {}` makes the catalogue.",
                path.display()
            );
            log::info!("{notice}");
            return (CarSettings { place, broadcast: None }, Some(notice));
        }
    };
    log::info!("{} transmitters known", catalogue.transmitters().len());
    let output = match options.radio_sound.clone() {
        Some(RadioSound::Speakers) => Some(Output::Speakers),
        Some(RadioSound::Off) => None,
        Some(RadioSound::Record(file)) => Some(Output::Record(file)),
        None => settings.radio_sound.then_some(Output::Speakers),
    };
    let sound = output.map(|output| Sound { output, streams: data_dir.join(STREAMS) });
    let broadcast = BroadcastSettings { catalogue: Arc::new(catalogue), sound };
    (CarSettings { place, broadcast: Some(broadcast) }, None)
}

/// Starts QEMU from the runtime folder, with its car ([`car`]), or attaches to a running
/// emulator given by `--vnc`. Without either, booting fails with the reason, which is also
/// returned to show right away; the third value is what the user should know of the car.
fn launcher(
    options: &Options,
    data_dir: &Path,
    machine_dir: &Path,
) -> (Arc<dyn Launcher>, Option<String>, Option<String>) {
    if let Some(vnc) = options.vnc {
        let endpoints = Endpoints {
            vnc,
            qmp: None,
            shell: None,
            serial: options.serial,
            serial_log: None,
            vuc: options.vuc,
            touch: options.touch,
            position: None,
        };
        return (Arc::new(ExternalLauncher::new(endpoints)), None, None);
    }
    match Runtime::locate(options.runtime.as_deref(), data_dir) {
        Ok(runtime) => {
            let runtime = match &options.wsl {
                Some(distro) => runtime.with_wsl(distro.clone()),
                None => runtime,
            };
            let (car, notice) = car(options, data_dir);
            let launcher = QemuLauncher::new(runtime, machine_dir, car);
            let launcher =
                if options.telematics_box { launcher } else { launcher.without_telematics_box() };
            let launcher = if options.quiet { launcher.quiet() } else { launcher };
            (Arc::new(launcher), None, notice)
        }
        Err(error) => {
            let reason = format!(
                "{error}; booting needs the emulator's runtime (--runtime), or an emulator to \
                 attach to (--vnc)"
            );
            log::error!("{reason}");
            (Arc::new(UnavailableLauncher::new(reason.clone())), Some(reason), None)
        }
    }
}

/// Where prepared firmware and keys are kept. nactwin is portable: by default its data lives in
/// `nactwin-data` next to the executable, so the program and everything it made move (or go)
/// together. Where that folder can't be written (an installed or read-only location), the
/// platform's place for application data is used instead.
fn default_data_dir() -> PathBuf {
    let portable = std::env::current_exe()
        .ok()
        .and_then(|exe| Some(exe.parent()?.join("nactwin-data")))
        .filter(|dir| is_writable_dir(dir));
    portable.unwrap_or_else(|| {
        directories::ProjectDirs::from("", "", "nactwin")
            .map_or_else(|| PathBuf::from("nactwin-data"), |dirs| dirs.data_local_dir().to_owned())
    })
}

/// Creates `dir` if needed and checks that files can be written into it.
fn is_writable_dir(dir: &Path) -> bool {
    let probe = dir.join(".write-test");
    let writable = std::fs::create_dir_all(dir).is_ok() && std::fs::write(&probe, b"").is_ok();
    let _ = std::fs::remove_file(probe);
    writable
}

/// The Windows API calls of the program itself: the only `unsafe` code of this crate.
#[cfg(windows)]
mod os {
    use windows_sys::Win32::System::Console::{ATTACH_PARENT_PROCESS, AttachConsole};

    /// A GUI-subsystem program has no console; started from a terminal, print into the
    /// terminal's (help, errors, log). Started from Explorer, there is none and nothing changes.
    pub fn attach_parent_console() {
        // SAFETY: a Win32 call with a plain integer argument; it fails harmlessly without a
        // parent console.
        unsafe { AttachConsole(ATTACH_PARENT_PROCESS) };
    }
}
