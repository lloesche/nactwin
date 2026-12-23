// Release builds are GUI applications on Windows: no console window behind the cockpit.
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::sync::Arc;

use eframe::egui;
use nactwin::app::{Config, NactwinApp};
use nactwin::car::BroadcastSource;
use nactwin::carplay::IdentityStore;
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
    if let Some(code) = nac_usb::elevated_main(std::env::args_os().skip(1)) {
        return code;
    }
    nactwin::os::attach_parent_console();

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
    let identity = IdentityStore::new(&data_dir);
    let (launcher, launcher_error, car_notice) =
        launcher(&options, &data_dir, &machine.dir, identity.clone());
    let record = Record::new(&machine.dir);

    let viewport = egui::ViewportBuilder::default()
        .with_title("nactwin")
        .with_app_id("nactwin")
        .with_inner_size(options.size.unwrap_or([1600.0, 940.0]))
        .with_min_inner_size([800.0, 480.0])
        .with_drag_and_drop(true)
        .with_icon(window_icon());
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
            #[cfg(windows)]
            nactwin::os::set_window_icon(cc);
            if let Some(state) = &cc.wgpu_render_state {
                let adapter = eframe::egui_wgpu::adapter_info_summary(&state.adapter.get_info());
                log::info!("dashboard renderer: {adapter}");
                // wgpu sends device loss to this callback instead of its normal error handler.
                state.device.set_device_lost_callback(|reason, message| {
                    if reason != eframe::wgpu::DeviceLostReason::Destroyed {
                        log::error!("dashboard GPU device lost ({reason:?}): {message}");
                    }
                });
            }
            let ctx = cc.egui_ctx.clone();
            let mut session =
                Session::new(firmware, launcher, data_dir, record, identity, move || {
                    ctx.request_repaint()
                });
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

/// The icon eframe gives the window. On Windows and the Mac that is none, which keeps eframe's own
/// away: there it comes from the executable (`os::set_window_icon`) and from the app bundle.
fn window_icon() -> egui::IconData {
    if cfg!(any(windows, target_os = "macos")) {
        return egui::IconData::default();
    }
    eframe::icon_data::from_png_bytes(include_bytes!("../assets/icon/nactwin.png"))
        .expect("the bundled icon is a PNG")
}

/// The machine's folder name below `machines/` in the data folder.
const MACHINE: &str = "default";

/// Starts QEMU from the runtime folder, or attaches to a running emulator given by `--vnc`.
/// Without either, booting fails with the reason, which is also returned to show right away;
/// the third value is a notice if a local transmitter catalogue override could not be used.
fn launcher(
    options: &Options,
    data_dir: &Path,
    machine_dir: &Path,
    identity: IdentityStore,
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
            usb_gadget: None,
        };
        return (Arc::new(ExternalLauncher::new(endpoints)), None, None);
    }
    if let Err(error) = nac_emu::check_host_accel() {
        let reason = error.to_string();
        log::error!("{reason}");
        return (Arc::new(UnavailableLauncher::new(reason.clone())), Some(reason), None);
    }
    match Runtime::locate(options.runtime.as_deref(), data_dir) {
        Ok(runtime) => {
            let (broadcast, notice) = BroadcastSource::load(data_dir);
            let launcher = QemuLauncher::new(runtime, machine_dir, Some(broadcast))
                .with_identity(identity)
                .with_usb_otg(|| nac_usb::default_backend().keeps_carplay_mode());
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
/// together. A Mac app bundle keeps it in the platform's place for application data instead, and
/// so does a program whose folder can't be written (an installed or read-only location).
fn default_data_dir() -> PathBuf {
    let portable = std::env::current_exe()
        .ok()
        .filter(|exe| !(cfg!(target_os = "macos") && is_in_app_bundle(exe)))
        .and_then(|exe| Some(exe.parent()?.join("nactwin-data")))
        .filter(|dir| is_writable_dir(dir));
    portable.unwrap_or_else(|| {
        directories::ProjectDirs::from("", "", "nactwin")
            .map_or_else(|| PathBuf::from("nactwin-data"), |dirs| dirs.data_local_dir().to_owned())
    })
}

/// Whether `exe` is the program of a Mac app bundle, `<name>.app/Contents/MacOS/<program>`. Files
/// added in there would break the bundle's signature, and macOS may run a downloaded bundle from a
/// read-only copy, so its data can't be beside it either.
fn is_in_app_bundle(exe: &Path) -> bool {
    exe.parent()
        .filter(|dir| dir.ends_with("Contents/MacOS"))
        .and_then(|dir| dir.ancestors().nth(2))
        .and_then(Path::extension)
        .is_some_and(|extension| extension == "app")
}

/// Creates `dir` if needed and checks that files can be written into it.
fn is_writable_dir(dir: &Path) -> bool {
    let probe = dir.join(".write-test");
    let writable = std::fs::create_dir_all(dir).is_ok() && std::fs::write(&probe, b"").is_ok();
    let _ = std::fs::remove_file(probe);
    writable
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_the_program_of_an_app_bundle_is_in_one() {
        assert!(is_in_app_bundle(Path::new("/Users/me/nactwin.app/Contents/MacOS/nactwin")));
        for exe in [
            "/Users/me/nactwin/target/dist/nactwin",
            "/Users/me/nactwin.app/nactwin",
            "/Users/me/nactwin/Contents/MacOS/nactwin",
            "nactwin",
        ] {
            assert!(!is_in_app_bundle(Path::new(exe)), "{exe}");
        }
    }
}
