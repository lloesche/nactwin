// Release builds are GUI applications on Windows: no console window behind the cockpit.
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

use std::path::PathBuf;
use std::process::ExitCode;
use std::sync::Arc;

use eframe::egui;
use nactwin::app::{Config, NactwinApp};
use nactwin::cli::{self, Command};
use nactwin::firmware::PackageFirmware;
use nactwin::machine::{Endpoints, ExternalLauncher};
use nactwin::session::Session;

fn main() -> ExitCode {
    #[cfg(windows)]
    attach_parent_console();
    env_logger::Builder::from_env(env_logger::Env::default().default_filter_or("info")).init();

    let options = match cli::parse(std::env::args_os().skip(1)) {
        Ok(Command::Run(options)) => options,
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
    let vnc = options.vnc.unwrap_or_else(|| cli::DEFAULT_VNC.parse().expect("valid default"));
    // Without files, an address on the command line means: show that display now.
    let attach = options.vnc.filter(|_| options.files.is_empty());

    let firmware = Arc::new(PackageFirmware::new(data_dir.join("keys")));
    // Until the emulator crate is wired in: attach to an emulator running at the given display.
    let launcher = Arc::new(ExternalLauncher::new(Endpoints {
        vnc,
        qmp: None,
        shell: None,
        serial_log: None,
    }));

    let viewport = egui::ViewportBuilder::default()
        .with_title("nactwin")
        .with_app_id("nactwin")
        .with_inner_size(options.size.unwrap_or([1600.0, 940.0]))
        .with_min_inner_size([800.0, 480.0])
        .with_drag_and_drop(true);
    let native = eframe::NativeOptions { viewport, ..Default::default() };
    let config = Config { files: options.files, attach, screenshot: options.screenshot };

    let result = eframe::run_native(
        "nactwin",
        native,
        Box::new(move |cc| {
            let ctx = cc.egui_ctx.clone();
            let session = Session::new(firmware, launcher, data_dir, move || ctx.request_repaint());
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

/// The platform's place for application data (e.g. `%LOCALAPPDATA%\nactwin\data` on Windows).
fn default_data_dir() -> PathBuf {
    directories::ProjectDirs::from("", "", "nactwin")
        .map_or_else(|| PathBuf::from("nactwin-data"), |dirs| dirs.data_local_dir().to_owned())
}

/// A GUI-subsystem program has no console; started from a terminal, print into the terminal's
/// (help, errors, log). Started from Explorer, there is none and nothing changes.
#[cfg(windows)]
fn attach_parent_console() {
    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn AttachConsole(process_id: u32) -> i32;
    }
    const ATTACH_PARENT_PROCESS: u32 = u32::MAX;
    // SAFETY: a Win32 call with a plain integer argument; it fails harmlessly without a parent
    // console.
    unsafe {
        AttachConsole(ATTACH_PARENT_PROCESS);
    }
}
