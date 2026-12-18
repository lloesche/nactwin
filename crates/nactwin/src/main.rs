// Release builds are GUI applications on Windows: no console window behind the cockpit.
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::sync::Arc;

use eframe::egui;
use nac_broadcast::transmitter::Catalogue;
use nactwin::app::{Config, NactwinApp};
use nactwin::car::BroadcastSource;
use nactwin::cli::{self, Command, Options};
use nactwin::firmware::PackageFirmware;
use nactwin::installed::Record;
use nactwin::logging;
use nactwin::machine::{
    Endpoints, ExternalLauncher, Launcher, QemuLauncher, Runtime, UnavailableLauncher, folder,
};
use nactwin::session::Session;
use nactwin::settings::UserSettings;

fn main() -> ExitCode {
    #[cfg(windows)]
    os::attach_parent_console();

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
    let log_error = match logging::init(&data_dir.join(logging::DIR)) {
        Ok(path) => {
            log::info!("app log: {}", path.display());
            None
        }
        Err(error) => Some(error),
    };

    let user_settings = UserSettings::load(&data_dir, options.overrides());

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
        data_dir: data_dir.clone(),
        machine_dir: machine.dir,
        settings: user_settings,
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
            for error in [log_error, launcher_error].into_iter().flatten() {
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

/// Loads the transmitter catalogue for the car's radio. Without a catalogue the radio receives
/// the emulated chip's built-in test stations; the second value says why, for the user.
fn broadcast(data_dir: &Path) -> (Option<BroadcastSource>, Option<String>) {
    let path = data_dir.join(CATALOGUE);
    let catalogue = std::fs::read_to_string(&path)
        .map_err(|err| format!("there is no transmitter catalogue ({}: {err})", path.display()))
        .and_then(|text| Catalogue::parse(&text).map_err(|err| err.to_string()));
    match catalogue {
        Ok(catalogue) => {
            log::info!("{} transmitters known", catalogue.transmitters().len());
            let source =
                BroadcastSource { catalogue: Arc::new(catalogue), streams: data_dir.join(STREAMS) };
            (Some(source), None)
        }
        Err(err) => {
            let notice = format!(
                "The radio receives its built-in test stations: {err}. `nac-broadcast import \
                 --catalogue {}` makes the catalogue.",
                path.display()
            );
            log::info!("{notice}");
            (None, Some(notice))
        }
    }
}

/// Starts QEMU from the runtime folder, or attaches to a running emulator given by `--vnc`.
/// Without either, booting fails with the reason, which is also returned to show right away;
/// the third value is what the user should know of the car's radio catalogue.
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
            let (broadcast, notice) = broadcast(data_dir);
            let launcher = QemuLauncher::new(runtime, machine_dir, broadcast);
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
