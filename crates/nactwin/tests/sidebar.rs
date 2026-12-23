//! Drives the sidebar of `NactwinApp` in headless egui without a window: verifies that editing
//! settings persists `settings.json`, CLI overrides stay transient, invalid coordinates do not
//! overwrite saved settings, broken `settings.json` files are preserved until overwritten, and
//! the log buttons open the app and machine folders.

use std::fs;
use std::io::Write;
use std::net::{Ipv4Addr, SocketAddr, TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use eframe::egui::{self, Event, Key, Modifiers, PointerButton, Pos2, RawInput, Rect, Shape};
use nac_broadcast::geo::Position;
use nac_link::testing::accept;
use nac_link::{Stop, Traffic};
use nac_vuc::config::Watchdog;
use nac_vuc::protocol::{GuestMessage, VERSION};
use nactwin::app::{Config, NactwinApp};
use nactwin::carplay::IdentityStore;
use nactwin::firmware::{
    BootImage, CacheDirs, FileKind, Firmware, FirmwareError, MediaFile, MediaSet, PrepareEvent,
};
use nactwin::installed::Record;
use nactwin::logging;
use nactwin::machine::{
    self, Endpoints, Launcher, Machine, MachineError, MachineState, UnavailableLauncher,
};
use nactwin::session::Session;
use nactwin::settings::{
    EffectiveSettings, Language, Overrides, Place, RadioSound, Settings, UserSettings,
};
use nactwin::ssh::SshOp;

// Leave room for the battery switch, driving controls, wrapped weather disclosure, SSH setting
// and Files feedback after a Logs click.
const SCREEN: Rect = Rect { min: Pos2::ZERO, max: Pos2 { x: 1600.0, y: 1340.0 } };

/// Where nothing listens: a reserved port, unlike those a real emulator or the system's own screen
/// sharing serves.
const UNSERVED: &str = "127.0.0.1:1";

struct NullFirmware;

impl Firmware for NullFirmware {
    fn inspect(&self, path: &Path) -> Result<MediaFile, FirmwareError> {
        Err(FirmwareError::Unrecognised { path: path.to_owned() })
    }

    fn unprepared(&self, _media: &MediaSet, _cache: &CacheDirs) -> Vec<FileKind> {
        Vec::new()
    }

    fn prepare(
        &self,
        _media: &MediaSet,
        _cache: &CacheDirs,
        _report: &mut dyn FnMut(PrepareEvent),
        _cancel: &Stop,
    ) -> Result<BootImage, FirmwareError> {
        Err(FirmwareError::NoFirmware)
    }
}

/// The links of a running emulator to attach to.
#[derive(Default)]
struct Emulator {
    display: Option<SocketAddr>,
    vuc: Option<SocketAddr>,
}

struct Harness {
    ctx: egui::Context,
    app: NactwinApp,
    data_dir: PathBuf,
    machine_logs_dir: PathBuf,
    opened: Arc<Mutex<Vec<PathBuf>>>,
    last_shapes: Vec<Shape>,
}

impl Harness {
    fn new(name: &str, settings: UserSettings, create_machine_run_dir: bool) -> Self {
        let data_dir = fresh_dir(name);
        Self::build(
            data_dir,
            settings,
            create_machine_run_dir,
            false,
            true,
            None,
            Emulator::default(),
        )
    }

    fn without_atb(name: &str, settings: UserSettings) -> Self {
        let data_dir = fresh_dir(name);
        Self::build(data_dir, settings, false, false, false, None, Emulator::default())
    }

    fn with_start(name: &str) -> Self {
        let data_dir = fresh_dir(name);
        Self::build(data_dir, UserSettings::default(), false, true, true, None, Emulator::default())
    }

    fn with_startup_error(name: &str, error: &str) -> Self {
        let data_dir = fresh_dir(name);
        Self::build(
            data_dir,
            UserSettings::default(),
            false,
            false,
            true,
            Some(error),
            Emulator::default(),
        )
    }

    /// Attached to a running emulator.
    fn attached(name: &str, emulator: Emulator) -> Self {
        let data_dir = fresh_dir(name);
        Self::build(data_dir, UserSettings::default(), false, false, true, None, emulator)
    }

    fn in_dir(data_dir: PathBuf, settings: UserSettings, create_machine_run_dir: bool) -> Self {
        Self::build(
            data_dir,
            settings,
            create_machine_run_dir,
            false,
            true,
            None,
            Emulator::default(),
        )
    }

    fn build(
        data_dir: PathBuf,
        settings: UserSettings,
        create_machine_run_dir: bool,
        start: bool,
        telematics_box: bool,
        startup_error: Option<&str>,
        emulator: Emulator,
    ) -> Self {
        // These tests use the sidebar, which starts hidden.
        let settings = if settings.read_error().is_none() {
            let saved = Settings { show_sidebar: true, ..settings.saved().clone() };
            UserSettings::new(saved, settings.overrides().clone())
        } else {
            settings
        };
        let machine_dir = data_dir.join("machines/default");
        let machine_logs_dir = machine_dir.join(machine::RUN_DIR);
        if create_machine_run_dir {
            fs::create_dir_all(&machine_logs_dir).unwrap();
        }
        let opened = Arc::new(Mutex::new(Vec::new()));
        let record_opened = Arc::clone(&opened);
        let ctx = egui::Context::default();
        let mut session = Session::new(
            Arc::new(NullFirmware),
            Arc::new(UnavailableLauncher::new(startup_error.unwrap_or("test"))),
            data_dir.clone(),
            Record::new(&machine_dir),
            IdentityStore::new(&data_dir),
            || {},
        );
        if let Some(error) = startup_error {
            session.report_error(error);
        }
        let config = Config {
            files: Vec::new(),
            attach: emulator.display,
            attach_console: None,
            attach_touch: None,
            attach_vuc: emulator.vuc,
            enlarge_console: false,
            telematics_box,
            cluster_guidance: nactwin::dashboard::DEFAULT_CLUSTER_GUIDANCE,
            start,
            screenshot: None,
            data_dir: data_dir.clone(),
            machine_dir,
            settings,
        };
        let app =
            NactwinApp::new(&ctx, session, config).with_folder_opener(Arc::new(move |path| {
                record_opened.lock().unwrap().push(path.to_owned());
                Ok(())
            }));
        let mut h =
            Harness { ctx, app, data_dir, machine_logs_dir, opened, last_shapes: Vec::new() };
        // Two warm-up frames let egui lay out the panels.
        h.frame(vec![]);
        h.frame(vec![]);
        // Discovery changes the position of Settings and Logs. Wait before locating controls.
        h.wait_until(|h| h.find_text("Checking USB devices…").is_none(), "USB discovery");
        h
    }

    fn frame(&mut self, events: Vec<Event>) {
        let raw = RawInput { screen_rect: Some(SCREEN), events, ..Default::default() };
        let mut output = self.ctx.run_ui(raw, |ui| self.app.show(ui));
        output.textures_delta.clear();
        self.last_shapes = output.shapes.into_iter().map(|clipped| clipped.shape).collect();
        assert!(!self.has_text_containing("\u{fffd}"), "missing glyph replacement in sidebar");
    }

    /// Draws frames until `reached`.
    fn wait_until(&mut self, reached: impl Fn(&Self) -> bool, what: &str) {
        let deadline = Instant::now() + Duration::from_secs(30);
        while !reached(self) {
            assert!(Instant::now() < deadline, "timed out waiting for {what}");
            std::thread::sleep(Duration::from_millis(10));
            self.frame(vec![]);
        }
    }

    /// Finds the screen center of the first drawn text matching `needle`.
    fn find_text(&self, needle: &str) -> Option<Pos2> {
        find_text_in(&self.last_shapes, needle)
    }

    /// Whether any drawn text contains `needle`.
    fn has_text_containing(&self, needle: &str) -> bool {
        has_text_containing_in(&self.last_shapes, needle)
    }

    /// Clicks what the last frame drew at `pos`. The press comes with the very next frame, which
    /// egui matches against the last one: news from another thread may move the controls in any
    /// frame between the two.
    fn click(&mut self, pos: Pos2) {
        self.frame(vec![Event::PointerMoved(pos), pointer(pos, true)]);
        self.frame(vec![pointer(pos, false)]);
        self.frame(vec![]);
    }

    fn click_text(&mut self, label: &str) {
        let pos = self.find_text(label).unwrap_or_else(|| panic!("label {label:?} not rendered"));
        self.click(pos);
    }
}

impl Drop for Harness {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.data_dir);
    }
}

fn fresh_dir(name: &str) -> PathBuf {
    static NEXT: AtomicUsize = AtomicUsize::new(0);
    let n = NEXT.fetch_add(1, Ordering::Relaxed);
    let dir =
        std::env::temp_dir().join(format!("nactwin-sidebar-{name}-{}-{n}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    dir
}

fn pointer(pos: Pos2, pressed: bool) -> Event {
    Event::PointerButton {
        pos,
        button: PointerButton::Primary,
        pressed,
        modifiers: Modifiers::NONE,
    }
}

fn find_text_in(shapes: &[Shape], needle: &str) -> Option<Pos2> {
    for shape in shapes {
        match shape {
            Shape::Text(text) if text.galley.text() == needle => {
                return Some(text.pos + text.galley.rect.center().to_vec2());
            }
            Shape::Vec(children) => {
                if let Some(pos) = find_text_in(children, needle) {
                    return Some(pos);
                }
            }
            _ => {}
        }
    }
    None
}

fn has_text_containing_in(shapes: &[Shape], needle: &str) -> bool {
    shapes.iter().any(|shape| match shape {
        Shape::Text(text) => text.galley.text().contains(needle),
        Shape::Vec(children) => has_text_containing_in(children, needle),
        _ => false,
    })
}

#[test]
fn toggling_watchdog_and_radio_sound_in_the_sidebar_saves_settings_json() {
    let mut h = Harness::new("toggles", UserSettings::default(), false);
    assert!(!h.data_dir.join(nactwin::settings::FILE).exists(), "no write before an edit");

    h.click_text("Watchdog resets the unit");
    let loaded = Settings::load(&h.data_dir).unwrap();
    assert_eq!(loaded.watchdog, Watchdog::Log);
    assert!(loaded.radio_sound);

    h.click_text("Radio sound");
    let loaded = Settings::load(&h.data_dir).unwrap();
    assert_eq!(loaded.watchdog, Watchdog::Log);
    assert!(!loaded.radio_sound);
    assert!(loaded.road_traffic);

    h.click_text("Traffic (off: clear roads)");
    let loaded = Settings::load(&h.data_dir).unwrap();
    assert!(!loaded.road_traffic);
    assert!(!h.app.settings().effective().road_traffic);
}

#[test]
fn a_click_counts_although_the_status_above_grows_while_the_button_is_held() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let vnc = listener.local_addr().unwrap();
    let display = std::thread::spawn(move || {
        let mut viewer = accept(&listener);
        // The server's side of the RFB handshake: version, no security, accepted, a 1x1 screen
        // with a pixel format the viewer ignores and no name.
        viewer.write_all(b"RFB 003.008\n\x01\x01\0\0\0\0\0\x01\0\x01").unwrap();
        viewer.write_all(&[0; 16 + 4]).unwrap();
        (viewer, listener)
    });
    let mut h = Harness::attached("held-click", Emulator { display: Some(vnc), vuc: None });
    h.wait_until(|h| !h.has_text_containing("Waiting for the head unit's display"), "display");
    let display = display.join().unwrap();
    // However many frames the button is held for, it stays a click.
    h.ctx.options_mut(|options| options.input_options.max_click_duration = f64::INFINITY);

    let pos = h.find_text("Radio sound").unwrap();
    h.frame(vec![Event::PointerMoved(pos), pointer(pos, true)]);
    // The display goes away: its address and error are further status lines, above the settings.
    drop(display);
    h.wait_until(|h| h.has_text_containing("Attempt "), "the display's error");
    assert_ne!(h.find_text("Radio sound").unwrap(), pos, "the checkbox moved");
    h.frame(vec![pointer(pos, false)]);
    assert!(!h.app.settings().saved().radio_sound);
}

/// A sidebar on a VUC link, and the VUC's end of it.
fn linked_to_vuc(name: &str) -> (Harness, TcpStream) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let vuc = listener.local_addr().unwrap();
    let h = Harness::attached(name, Emulator { display: None, vuc: Some(vuc) });
    let mut vuc = accept(&listener);
    vuc.write_all(GuestMessage::Hello { version: VERSION }.line().as_bytes()).unwrap();
    (h, vuc)
}

/// The unit starts listening, which adds a row in the middle of the settings.
fn show_microphone_row(h: &mut Harness, vuc: &mut TcpStream) {
    vuc.write_all(GuestMessage::Microphone { capturing: true }.line().as_bytes()).unwrap();
    h.wait_until(|h| h.has_text_containing("Microphone active (listening)"), "microphone row");
}

#[test]
fn a_click_stays_on_its_checkbox_when_a_row_appears_among_the_settings() {
    let (mut h, mut vuc) = linked_to_vuc("click-below-row");
    h.ctx.options_mut(|options| options.input_options.max_click_duration = f64::INFINITY);
    let pos = h.find_text("Keep radio on until door opens").unwrap();
    h.frame(vec![Event::PointerMoved(pos), pointer(pos, true)]);
    show_microphone_row(&mut h, &mut vuc);
    h.frame(vec![pointer(pos, false)]);
    assert!(h.app.settings().saved().shutdown_media_evo);
}

#[test]
fn typing_a_place_goes_on_when_a_row_appears_above_it() {
    let (mut h, mut vuc) = linked_to_vuc("typing-below-row");
    h.click_text("Hamburg loop start (or address / lat, lon)");
    let select_all = Event::Key {
        key: Key::A,
        physical_key: None,
        pressed: true,
        repeat: false,
        modifiers: Modifiers::COMMAND,
    };
    h.frame(vec![select_all, Event::Text("53.5511".into())]);
    show_microphone_row(&mut h, &mut vuc);
    h.frame(vec![Event::Text(", 9.9937".into())]);
    h.frame(vec![]);
    assert!(h.find_text("53.5511, 9.9937").is_some());
}

#[test]
fn switching_off_real_weather_restores_the_fixed_outside_temperature() {
    let mut h = Harness::new("weather", UserSettings::default(), false);
    assert!(h.has_text_containing("Open-Meteo"));
    h.click_text("Real weather");
    assert!(!Settings::load(&h.data_dir).unwrap().real_weather);
    h.click_text("20");
    h.frame(vec![Event::Text("-7".into())]);
    h.click_text("Outside");
    assert_eq!(Settings::load(&h.data_dir).unwrap().fixed_temperature, -7);
    assert_eq!(h.app.vehicle().can().outside_temperature, -7);
    h.click_text("Real weather");
    assert!(Settings::load(&h.data_dir).unwrap().real_weather);
}

#[test]
fn a_saved_ip_location_shows_the_estimated_city_until_reset() {
    let mut settings = UserSettings::default();
    settings.set_place(Some(Place::new(48.1, 11.6, 0.0).unwrap()), Some("Munich".into()));
    let mut h = Harness::new("ip-city", settings, false);
    assert!(h.has_text_containing("≈ Munich (from IP)"));
    assert!(h.has_text_containing("Use my IP-based location"));
    h.click_text("Hamburg loop");
    let saved = Settings::load(&h.data_dir).unwrap();
    assert_eq!(saved.place, None);
    assert_eq!(saved.place_city, None);
}

#[test]
fn editing_and_resetting_the_car_place_in_the_sidebar_validates_and_saves() {
    let mut h = Harness::new("place", UserSettings::default(), false);
    assert!(h.app.vehicle().has_route(), "starts on the bundled Hamburg loop");

    // With the ignition off and nothing typed, the autopilot button does nothing.
    h.click_text("Autopilot off");
    assert!(!h.app.vehicle().autopilot());
    assert!(!h.data_dir.join(nactwin::settings::FILE).exists(), "default loop is a no-op");

    // Click inside the Place / Start text field, enter valid coordinates without a destination,
    // and turn the autopilot on: saved to settings.json and switches to free driving.
    h.click_text("Hamburg loop start (or address / lat, lon)");
    let select_all = Event::Key {
        key: Key::A,
        physical_key: None,
        pressed: true,
        repeat: false,
        modifiers: Modifiers::COMMAND,
    };
    h.frame(vec![select_all, Event::Text("53.5511, 9.9937, 15".into())]);
    h.click_text("Autopilot off");
    let loaded = Settings::load(&h.data_dir).unwrap();
    assert_eq!(loaded.place, Some(Place::new(53.5511, 9.9937, 15.0).unwrap()));
    assert!(!h.app.vehicle().has_route(), "place without destination leaves driving to the user");

    // Clicking Hamburg loop clears the custom place and restores the default loop immediately.
    h.click_text("Hamburg loop");
    let loaded = Settings::load(&h.data_dir).unwrap();
    assert_eq!(loaded.place, None);
    assert_eq!(h.app.settings().effective().place, Place::DEFAULT);
    assert!(h.app.vehicle().has_route(), "Hamburg loop restored");
}

#[test]
fn broken_settings_json_is_not_overwritten_until_the_user_explicitly_overwrites() {
    let data_dir = fresh_dir("broken-settings");
    let settings_path = data_dir.join(nactwin::settings::FILE);
    let broken = r#"{ "watcdhog": "log", "place": { "latitude": 48.1, "longitude": 11.5 } }"#;
    fs::write(&settings_path, broken).unwrap();

    let settings = UserSettings::load(&data_dir, Overrides::default());
    assert!(settings.read_error().is_some());
    let mut h = Harness::in_dir(data_dir, settings, false);

    // Toggling Watchdog updates in-memory settings for this run without clobbering disk.
    h.click_text("Watchdog resets the unit");
    assert_eq!(h.app.settings().effective().watchdog, Watchdog::Log);
    assert_eq!(
        fs::read_to_string(&settings_path).unwrap(),
        broken,
        "broken hand-edited settings.json must not be silently overwritten"
    );

    // Explicitly clicking Overwrite replaces settings.json with valid JSON.
    h.click_text("Overwrite settings.json");
    let loaded = Settings::load(&h.data_dir).unwrap();
    assert_eq!(loaded.watchdog, Watchdog::Log);
    assert!(h.app.settings().read_error().is_none());
}

#[test]
fn the_language_picker_updates_the_bsi_and_restores_the_selection() {
    let mut h = Harness::new("language", UserSettings::default(), false);
    h.click_text("German");
    h.click_text("Bulgarian");
    assert_eq!(h.app.settings().saved().language, Language::Bulgarian);
    assert_eq!(h.app.vehicle().can().language, Language::Bulgarian);

    let saved = UserSettings::load(&h.data_dir, Overrides::default());
    let restored = Harness::new("language-restored", saved, false);
    assert_eq!(restored.app.vehicle().can().language, Language::Bulgarian);
}

#[test]
fn cli_overrides_stay_locked_in_the_sidebar_and_never_save_to_settings_json() {
    let saved = Settings {
        place: Some(Place::new(48.137, 11.576, 519.0).unwrap()),
        show_sidebar: true,
        ..Settings::default()
    };
    let overrides = Overrides {
        place: Some(Place::at(Position::new(53.55, 9.99)).unwrap()),
        radio_sound: Some(RadioSound::Off),
        watchdog: None,
    };
    let mut h = Harness::new("overrides", UserSettings::new(saved.clone(), overrides), false);

    // Clicking the overridden Radio sound checkbox does nothing.
    h.click_text("Radio sound");
    assert!(!h.data_dir.join(nactwin::settings::FILE).exists());

    // Toggling the non-overridden Watchdog checkbox saves ONLY the saved settings, preserving
    // the persisted Munich place and radio_sound = true (never leaking CLI overrides).
    h.click_text("Watchdog resets the unit");
    let reloaded = Settings::load(&h.data_dir).unwrap();
    assert_eq!(reloaded.watchdog, Watchdog::Log);
    assert_eq!(reloaded.place, saved.place);
    assert!(reloaded.radio_sound);
}

#[test]
fn sidebar_log_buttons_open_app_logs_and_machine_logs_folders() {
    // When the machine folder doesn't exist yet, App logs opens (creating logs/) while Machine
    // logs stays clickable and reports that no machine has started yet.
    let mut without_machine = Harness::new("logs-no-machine", UserSettings::default(), false);
    without_machine.click_text("App logs");
    without_machine.click_text("Machine logs");
    let expected_logs = without_machine.data_dir.join(logging::DIR);
    assert!(expected_logs.is_dir(), "clicking App logs creates logs/ if missing");
    assert_eq!(without_machine.opened.lock().unwrap().as_slice(), &[expected_logs]);
    assert!(
        without_machine.find_text("No machine has started yet.").is_some(),
        "clicking Machine logs before first boot explains why nothing opened"
    );

    // When the machine run folder exists, both App logs and Machine logs open their folders.
    let mut with_machine = Harness::new("logs-with-machine", UserSettings::default(), true);
    with_machine.click_text("App logs");
    with_machine.click_text("Machine logs");
    assert_eq!(
        with_machine.opened.lock().unwrap().as_slice(),
        &[with_machine.data_dir.join(logging::DIR), with_machine.machine_logs_dir.clone()]
    );
}

#[test]
fn sidebar_vehicle_controls_update_bsi_and_persist_after_run_setting() {
    let mut h = Harness::new("vehicle", UserSettings::default(), false);
    assert!(!h.app.vehicle().driver_door_open());
    assert!(h.app.vehicle().locked(), "interactive default starts centrally locked");
    assert!(!h.app.vehicle().can().electrical_network.is_economy());
    assert!(!h.app.settings().saved().shutdown_media_evo, "OPTION_SHUTDOWN_MEDIA_EVO defaults off");

    h.click_text("Driver's door open");
    assert!(h.app.vehicle().driver_door_open());
    assert!(h.app.vehicle().can().life_phase.is_awake(), "opening door wakes parked bus");

    h.click_text("Central lock");
    assert!(!h.app.vehicle().locked());
    h.click_text("Central lock");
    assert!(h.app.vehicle().locked());

    // Disconnect battery kills electrical state, flips to Reconnect battery, and restores on click.
    h.click_text("Disconnect battery");
    assert!(!h.app.vehicle().battery_connected());
    assert!(h.find_text("Battery disconnected").is_some());
    assert!(h.find_text("Battery disconnected — no 12 V power").is_some());
    h.click_text("Reconnect battery");
    assert!(h.app.vehicle().battery_connected());
    assert!(h.find_text("Disconnect battery").is_some());

    // While ignition is on, "Central lock" is disabled and clicking it has no effect.
    let mut on = Harness::with_start("vehicle-ignition-on");
    assert!(on.app.vehicle().can().is_ignition_on());
    assert!(!on.app.vehicle().locked());
    on.click_text("Central lock");
    assert!(!on.app.vehicle().locked(), "Central lock must stay disabled while ignition is on");

    h.click_text("Power save");
    assert!(h.app.vehicle().can().electrical_network.is_economy());

    h.click_text("Keep radio on until door opens");
    assert!(h.app.settings().saved().shutdown_media_evo);
    assert!(
        Settings::load(&h.data_dir).unwrap().shutdown_media_evo,
        "OPTION_SHUTDOWN_MEDIA_EVO is persisted in settings.json"
    );
}

#[test]
fn sidebar_displays_missing_hypervisor_setup_hint() {
    let hint = "Windows Hypervisor Platform (WHPX) is not active. Enable Windows Hypervisor \
                Platform in \"Turn Windows features on or off\" (or run \
                `dism /Online /Enable-Feature /FeatureName:HypervisorPlatform /All` as \
                administrator) and restart Windows.";
    let h = Harness::with_startup_error("missing-whpx", hint);
    assert!(
        h.has_text_containing("HypervisorPlatform"),
        "sidebar should show the WHPX setup hint on startup when hypervisor is missing"
    );
}

#[test]
fn files_is_reachable_below_usb_with_vehicle_coding_open() {
    let mut h = Harness::new("files", UserSettings::default(), false);
    h.ctx.global_style_mut(|style| style.animation_time = 0.0);
    h.click_text("Vehicle coding");
    // Scroll over a heading outside the nested USB and input lists.
    let heading = h.find_text("Vehicle").unwrap();
    h.frame(vec![
        Event::PointerMoved(heading),
        Event::MouseWheel {
            unit: egui::MouseWheelUnit::Line,
            delta: egui::vec2(0.0, -20.0),
            phase: egui::TouchPhase::Move,
            modifiers: Modifiers::NONE,
            source: egui::MouseWheelSource::Wheel,
        },
    ]);
    for _ in 0..30 {
        h.frame(vec![]);
        if h.find_text("Files").is_some() {
            return;
        }
    }
    panic!("Files was not reachable by scrolling the sidebar");
}

#[test]
fn resetting_coding_requires_confirmation_and_preserves_other_settings() {
    let saved = Settings {
        coding: [("demo".into(), "02".into())].into(),
        radio_sound: false,
        show_sidebar: true,
        ..Settings::default()
    };
    let mut h =
        Harness::new("coding", UserSettings::new(saved.clone(), Overrides::default()), false);
    h.ctx.global_style_mut(|style| style.animation_time = 0.0);
    h.click_text("Vehicle coding");
    assert!(h.find_text("Vehicle").is_some());
    assert!(h.find_text("Coding overrides: 1").is_some());
    h.click_text("Reset to my car");
    h.click_text("Cancel");
    assert_eq!(h.app.settings().saved(), &saved);
    h.click_text("Reset to my car");
    h.click_text("Confirm reset");
    assert!(h.find_text("My car selected for the next start.").is_some());
    let reset = Settings { radio_sound: false, show_sidebar: true, ..Settings::default() };
    assert_eq!(Settings::load(&h.data_dir).unwrap(), reset);
}

#[test]
fn expose_ssh_on_lan_defaults_off_persists_and_is_disabled_without_atb() {
    let mut h = Harness::new("ssh-lan", UserSettings::default(), false);
    assert!(!h.app.settings().saved().expose_ssh_lan);
    assert!(h.find_text("Start SSH forwarding").is_some());
    assert!(!h.has_text_containing("ssh root@127.0.0.1 -p"));

    h.click_text("Expose SSH on LAN");
    assert!(h.app.settings().saved().expose_ssh_lan);
    assert!(Settings::load(&h.data_dir).unwrap().expose_ssh_lan);

    // Without a telematics box (--no-atb), the checkbox is disabled and explains why.
    let mut no_atb = Harness::without_atb("ssh-no-atb", UserSettings::default());
    assert!(no_atb.has_text_containing("SSH requires a telematics box (--no-atb)."));
    no_atb.click_text("Expose SSH on LAN");
    assert!(!no_atb.app.settings().saved().expose_ssh_lan);
    assert!(!no_atb.data_dir.join(nactwin::settings::FILE).exists());
}

#[test]
fn ssh_forwarding_starts_stops_respects_lan_toggle_and_clears_on_machine_stop() {
    struct ReadyFirmware;
    impl Firmware for ReadyFirmware {
        fn inspect(&self, path: &Path) -> Result<MediaFile, FirmwareError> {
            Ok(MediaFile::new(path, FileKind::Firmware))
        }
        fn unprepared(&self, _media: &MediaSet, _cache: &CacheDirs) -> Vec<FileKind> {
            Vec::new()
        }
        fn prepare(
            &self,
            _media: &MediaSet,
            _cache: &CacheDirs,
            _report: &mut dyn FnMut(PrepareEvent),
            _cancel: &Stop,
        ) -> Result<BootImage, FirmwareError> {
            Ok(BootImage {
                rootfs: "rootfs.fsn".into(),
                test_software: "tsw.fsn".into(),
                update_system: "update.tar".into(),
                medium: "medium.img".into(),
                resources: "rct.tar.gz".into(),
                maps: None,
                version: Some("test".into()),
                themes: None,
            })
        }
    }

    struct StoppableMachine {
        endpoints: Endpoints,
        stopped: Arc<AtomicBool>,
    }
    impl Machine for StoppableMachine {
        fn endpoints(&self) -> &Endpoints {
            &self.endpoints
        }
        fn state(&mut self) -> MachineState {
            if self.stopped.load(Ordering::SeqCst) {
                MachineState::Exited { reason: "stopped".into() }
            } else {
                MachineState::Running
            }
        }
        fn stop(&mut self) {
            self.stopped.store(true, Ordering::SeqCst);
        }
    }

    struct ReadyLauncher {
        qmp: SocketAddr,
        stopped: Arc<AtomicBool>,
    }
    impl Launcher for ReadyLauncher {
        fn launch(
            &self,
            _image: &BootImage,
            _settings: &EffectiveSettings,
            _vuc_traffic: Arc<Traffic>,
            _cancel: &Stop,
        ) -> Result<Box<dyn Machine>, MachineError> {
            Ok(Box::new(StoppableMachine {
                endpoints: Endpoints {
                    vnc: UNSERVED.parse().unwrap(),
                    qmp: Some(self.qmp),
                    shell: None,
                    serial: None,
                    serial_log: None,
                    vuc: None,
                    touch: None,
                    position: None,
                    usb_gadget: None,
                },
                stopped: Arc::clone(&self.stopped),
            }))
        }
    }

    let data_dir = fresh_dir("ssh-runtime-fwd");
    let machine_dir = data_dir.join("machines/default");
    let qmp: SocketAddr = UNSERVED.parse().unwrap();
    let stopped = Arc::new(AtomicBool::new(false));
    let seen = Arc::new(Mutex::new(Vec::<(SocketAddr, SshOp)>::new()));
    let seen_exec = Arc::clone(&seen);

    let ctx = egui::Context::default();
    let session = Session::new(
        Arc::new(ReadyFirmware),
        Arc::new(ReadyLauncher { qmp, stopped: Arc::clone(&stopped) }),
        data_dir.clone(),
        Record::new(&machine_dir),
        IdentityStore::new(&data_dir),
        || {},
    );
    let config = Config {
        files: vec![PathBuf::from("fw.tar")],
        attach: None,
        attach_console: None,
        attach_touch: None,
        attach_vuc: None,
        enlarge_console: false,
        telematics_box: true,
        cluster_guidance: nactwin::dashboard::DEFAULT_CLUSTER_GUIDANCE,
        start: true,
        screenshot: None,
        data_dir: data_dir.clone(),
        machine_dir: machine_dir.clone(),
        settings: UserSettings::new(
            Settings { show_sidebar: true, ..Settings::default() },
            Overrides::default(),
        ),
    };
    let app =
        NactwinApp::new(&ctx, session, config).with_ssh_executor(Arc::new(move |addr, op, _| {
            seen_exec.lock().unwrap().push((addr, op));
            Ok(())
        }));
    let mut h = Harness {
        ctx,
        app,
        data_dir,
        machine_logs_dir: machine_dir.join(machine::RUN_DIR),
        opened: Arc::new(Mutex::new(Vec::new())),
        last_shapes: Vec::new(),
    };

    // Wait for USB discovery and fake machine start. Nothing is forwarded automatically at start.
    h.wait_until(
        |h| {
            h.find_text("Checking USB devices…").is_none() && h.has_text_containing("firmware test")
        },
        "machine running",
    );
    assert!(seen.lock().unwrap().is_empty(), "nothing should be forwarded automatically at start");
    assert!(h.find_text("Start SSH forwarding").is_some());
    assert!(!h.has_text_containing("ssh root@127.0.0.1 -p"));

    // Start forwarding with LAN off -> 127.0.0.1, button flips to Stop, command shown.
    h.click_text("Start SSH forwarding");
    h.wait_until(|h| h.find_text("Stop SSH forwarding").is_some(), "SSH active");
    let local_addr = match seen.lock().unwrap()[0] {
        (addr, SshOp::Add(listen)) => {
            assert_eq!(addr, qmp);
            assert_eq!(listen.ip(), Ipv4Addr::LOCALHOST);
            listen
        }
        other => panic!("expected Add on loopback, got {other:?}"),
    };
    assert!(h.has_text_containing(&format!("SSH {local_addr}")));
    assert!(h.has_text_containing(&format!("ssh root@127.0.0.1 -p {}", local_addr.port())));
    assert!(h.find_text("Copy").is_some());

    // Checkbox is disabled while forwarding is active.
    h.click_text("Expose SSH on LAN");
    assert!(!h.app.settings().saved().expose_ssh_lan);

    // Stop forwarding -> Remove called, button returns to Start, command hidden.
    h.click_text("Stop SSH forwarding");
    h.wait_until(|h| h.find_text("Start SSH forwarding").is_some(), "SSH stopped");
    assert_eq!(seen.lock().unwrap()[1], (qmp, SshOp::Remove(local_addr)));
    assert!(!h.has_text_containing("ssh root@127.0.0.1 -p"));

    // Enable LAN toggle and start again -> Add targets 0.0.0.0 without binding a wildcard socket.
    h.click_text("Expose SSH on LAN");
    assert!(h.app.settings().saved().expose_ssh_lan);
    h.click_text("Start SSH forwarding");
    h.wait_until(|h| h.find_text("Stop SSH forwarding").is_some(), "SSH LAN active");
    let lan_addr = match seen.lock().unwrap()[2] {
        (addr, SshOp::Add(listen)) => {
            assert_eq!(addr, qmp);
            assert_eq!(listen.ip(), Ipv4Addr::UNSPECIFIED);
            listen
        }
        other => panic!("expected Add on 0.0.0.0, got {other:?}"),
    };
    assert!(h.has_text_containing(&format!("SSH {lan_addr} (LAN)")));
    assert!(h.has_text_containing(&format!("ssh root@127.0.0.1 -p {}", lan_addr.port())));

    // Stopping the machine clears forwarding state immediately.
    stopped.store(true, Ordering::SeqCst);
    h.wait_until(|h| h.find_text("Start SSH forwarding").is_some(), "cleared on stop");
    assert!(!h.has_text_containing("ssh root@127.0.0.1 -p"));
}

#[test]
fn wifi_sidebar_controls_toggle_live_validate_wpa2_and_persist_to_settings_json() {
    let mut h = Harness::new("wifi", UserSettings::default(), false);
    assert!(!h.app.settings().saved().wifi.enabled);
    assert_eq!(h.app.settings().saved().wifi.ssid, "nactwin");
    assert_eq!(h.app.settings().saved().wifi.security, nac_csr::wifi::Security::Open);

    // Expand the Wi-Fi section and toggle the open virtual network on -> saved immediately.
    h.click_text("Wi-Fi network");
    h.click_text("In range");
    assert!(h.app.settings().saved().wifi.enabled);
    let saved = Settings::load(&h.data_dir).unwrap();
    assert!(saved.wifi.enabled);
    assert_eq!(saved.wifi.ssid, "nactwin");

    // Switching to WPA2 with an empty passphrase shows validation error and disables the AP
    // without persisting an invalid config to settings.json.
    h.click_text("WPA2");
    assert!(h.has_text_containing("WPA2 passphrase must be 8 to 63 characters"));
    assert!(h.find_text("Show").is_some());
    assert!(!h.app.settings().saved().wifi.enabled);
    assert!(Settings::load(&h.data_dir).is_ok());

    // Show/Hide button toggles passphrase masking label without corrupting saved settings.
    h.click_text("Show");
    assert!(h.find_text("Hide").is_some());
    h.click_text("Hide");
    assert!(h.find_text("Show").is_some());

    // Switching back to Open clears the validation error and allows re-enabling.
    h.click_text("Open");
    assert!(!h.has_text_containing("WPA2 passphrase must be"));
    h.click_text("In range");
    assert!(h.app.settings().saved().wifi.enabled);
    h.click_text("In range");
    assert!(!h.app.settings().saved().wifi.enabled);
    assert_eq!(h.app.settings().saved().wifi.security, nac_csr::wifi::Security::Open);
}
