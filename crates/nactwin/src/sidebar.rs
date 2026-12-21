//! The sidebar: head-unit status, persistent user settings, log folder links, cockpit input log,
//! and dropped-file notices / running machine endpoints.

mod coding;

use std::io;
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use eframe::egui::{self, Color32, RichText, Ui};
use nac_vuc::can::{ClusterTheme, LifePhase};
use nac_vuc::config::Watchdog;
use nac_vuc::sys::{AppMode, Popup};

use crate::bsi::Bsi;
use crate::error_chain;
use crate::events::{EventLog, Unit};
use crate::firmware::FileKind;
use crate::installed::Plan;
use crate::location;
use crate::logging;
use crate::machine;
use crate::net::Status;
use crate::session::{Phase, Session};
use crate::settings::{Language, Place, RadioSound, SettingsError, UserSettings};
use crate::ui::{ChipState, ERROR_TEXT, Mark, chip_state, console_toggle};
use crate::usb::UsbPassthrough;
use crate::vuc::VucStatus;

// Below this width the default 300-point sidebar crowds the cockpit.
const NARROW_WIDTH: f32 = 1024.0;

/// Callback that opens a folder in the platform's file manager.
pub type FolderOpener = Arc<dyn Fn(&Path) -> io::Result<()> + Send + Sync>;

/// Snapshot of the VNC display connection, for describing a running head unit in the sidebar.
pub(crate) struct DisplayInfo {
    pub addr: SocketAddr,
    pub status: Status,
    pub has_picture: bool,
}

/// Typed user action emitted by the sidebar so [`crate::app::NactwinApp`] stays the sole owner
/// of [`Bsi`] mutations and VUC protocol sends.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum SidebarAction {
    DriverDoor(bool),
    Locked(bool),
    PowerSave(bool),
    SleepBusNow,
    ResetClock,
    Language(Language),
    ShutdownMediaEvo(bool),
}

/// Borrowed state the sidebar renders and updates during one frame.
pub(crate) struct SidebarView<'a> {
    pub session: &'a mut Session,
    pub vehicle: &'a Bsi,
    pub vuc_status: VucStatus,
    pub now: Instant,
    pub attached: bool,
    pub weather_available: bool,
    pub display: Option<DisplayInfo>,
    pub console_enlarged: &'a mut bool,
    pub console_available: bool,
    pub input_log: &'a EventLog,
    pub usb: &'a UsbPassthrough,
    pub machine_running: bool,
}

/// Sidebar state: user settings editor, place input buffer, and log folder opener.
pub(crate) struct Sidebar {
    data_dir: PathBuf,
    machine_logs_dir: PathBuf,
    settings: UserSettings,
    expanded_narrow: bool,
    coding: coding::Editor,
    default_place_input: String,
    place_input: String,
    place_error: Option<String>,
    lookup: location::Lookup,
    open_folder: FolderOpener,
}

impl Sidebar {
    pub(crate) fn new(data_dir: PathBuf, machine_dir: PathBuf, settings: UserSettings) -> Self {
        let default_place_input = Place::DEFAULT.format_input();
        let place_input = settings.effective().place.format_input();
        Sidebar {
            data_dir,
            machine_logs_dir: machine_dir.join(machine::RUN_DIR),
            settings,
            expanded_narrow: false,
            coding: coding::Editor::default(),
            default_place_input,
            place_input,
            place_error: None,
            lookup: location::Lookup::default(),
            open_folder: Arc::new(crate::os::open_folder),
        }
    }

    pub(crate) fn set_folder_opener(&mut self, opener: FolderOpener) {
        self.open_folder = opener;
    }

    pub(crate) fn settings(&self) -> &UserSettings {
        &self.settings
    }

    /// Leave room for the cockpit until the user asks for the controls in a narrow window.
    pub(crate) fn visible(&self, width: f32) -> bool {
        self.settings.saved().show_sidebar && (width >= NARROW_WIDTH || self.expanded_narrow)
    }

    /// Keep the toggle above the scrolling controls so it is always reachable.
    pub(crate) fn show_toggle(&mut self, ui: &mut Ui, visible: bool, session: &mut Session) {
        let button = if visible {
            ui.horizontal(|ui| {
                ui.heading("Head unit");
                ui.button("> Sidebar").on_hover_text("Collapse sidebar")
            })
            .inner
        } else {
            ui.button("<").on_hover_text("Show sidebar").accessible_name("Show sidebar")
        };
        if button.clicked() {
            self.expanded_narrow = !visible && ui.ctx().content_rect().width() < NARROW_WIDTH;
            self.settings.set_show_sidebar(!visible);
            report_save_result(self.settings.save(&self.data_dir), session);
        }
    }

    pub(crate) fn show(&mut self, ui: &mut Ui, view: SidebarView<'_>) -> Vec<SidebarAction> {
        egui::ScrollArea::vertical().id_salt("sidebar").show(ui, |ui| self.sections(ui, view)).inner
    }

    fn sections(&mut self, ui: &mut Ui, view: SidebarView<'_>) -> Vec<SidebarAction> {
        let SidebarView {
            session,
            vehicle,
            vuc_status,
            now,
            attached,
            weather_available,
            display,
            console_enlarged,
            console_available,
            input_log,
            usb,
            machine_running,
        } = view;
        unit_status(session, vehicle, attached, display, vuc_status).show(ui);

        ui.separator();
        if let Some(error) = self.settings.read_error() {
            ui.label(
                RichText::new(format!(
                    "Could not read settings.json ({error}). Changes below apply to this run \
                     only until fixed or overwritten."
                ))
                .small()
                .color(ERROR_TEXT),
            );
            if ui
                .button("Overwrite settings.json")
                .on_hover_text("Replace the unreadable settings.json with the current settings")
                .clicked()
            {
                self.overwrite_settings(session);
            }
        }

        self.coding.set_revision(session.coding_revision());
        ui.collapsing("Vehicle coding", |ui| {
            if let Some(changes) =
                self.coding.show(ui, session.catalogue(), &self.settings.saved().coding)
                && self.settings.set_coding(changes)
            {
                self.apply_and_save_settings(session);
            }
        });

        ui.heading("Vehicle");
        let mut actions = vehicle_section(ui, vehicle, now);

        ui.separator();
        usb.show_sidebar(ui, machine_running);

        ui.separator();
        ui.heading("Settings");
        self.settings_section(ui, session, &mut actions, attached, weather_available);

        ui.separator();
        ui.heading("Logs");
        self.logs_section(ui, session);

        ui.separator();
        ui.heading("Input");
        ui.label(RichText::new("Every control of the cockpit, with the unit that owns it.").weak());
        ui.add_space(4.0);
        egui::ScrollArea::vertical()
            .id_salt("input")
            .max_height((ui.available_height() * 0.45).max(80.0))
            .show(ui, |ui| {
                if input_log.is_empty() {
                    ui.label(RichText::new("Press a key, turn a wheel, touch the screen.").weak());
                }
                for (time, event) in input_log.recent() {
                    ui.horizontal(|ui| {
                        ui.label(
                            RichText::new(format!("{:7.2}", time.as_secs_f32())).monospace().weak(),
                        );
                        let owner = event.owner();
                        ui.label(RichText::new(owner.label()).small().color(unit_color(owner)));
                        ui.label(event.to_string());
                    });
                }
            });

        ui.separator();
        ui.heading("Files");
        let license = chip_state(session.installed(), session.media(), FileKind::License);
        match license {
            ChipState::Installed(_) => {
                ui.weak("Optional unit license saved");
            }
            ChipState::Pending(_) => {
                ui.weak("Optional unit license pending");
            }
            ChipState::Absent | ChipState::Given(_) => {}
        }
        egui::ScrollArea::vertical().id_salt("files").show(ui, |ui| {
            if session.notices().is_empty() {
                ui.label(RichText::new("Drop firmware, maps or a key onto the window.").weak());
            }
            for notice in session.notices().iter().rev() {
                let text = RichText::new(&notice.text);
                ui.label(if notice.is_error { text.color(ERROR_TEXT) } else { text });
            }
            if let Phase::Running { endpoints, version }
            | Phase::SwitchingOff { endpoints, version } = session.phase()
            {
                ui.separator();
                ui.heading("Machine");
                if let Some(version) = version {
                    ui.label(format!("firmware {version}"));
                }
                ui.label(format!("display {}", endpoints.vnc));
                if let Some(qmp) = endpoints.qmp {
                    ui.label(format!("QMP {qmp}"));
                }
                if let Some(shell) = endpoints.shell {
                    ui.label(format!("shell {shell}"));
                }
                if let Some(serial) = endpoints.serial {
                    ui.label(format!("serial console {serial}"));
                    let action = if *console_enlarged {
                        "Close serial console"
                    } else {
                        "Open serial console"
                    };
                    console_toggle(ui, console_enlarged, console_available, action);
                }
                if let Some(log) = &endpoints.serial_log {
                    ui.label(format!("console log {}", log.display()));
                }
                if let Some(vuc) = endpoints.vuc {
                    ui.label(format!("VUC link {vuc}"));
                }
                if let Some(touch) = endpoints.touch {
                    ui.label(format!("touch link {touch}"));
                }
            }
        });
        actions
    }

    fn settings_section(
        &mut self,
        ui: &mut Ui,
        session: &mut Session,
        actions: &mut Vec<SidebarAction>,
        attached: bool,
        weather_available: bool,
    ) {
        let effective = self.settings.effective();
        if let Some(resets) = setting_checkbox(
            ui,
            "Watchdog resets the unit",
            effective.watchdog == Watchdog::Reset,
            self.settings.overrides().watchdog.map(|_| "--watchdog"),
            "On, as in the car: when the unit's lifesign stops or a VUC power timeout expires, \
             its vehicle controller resets it. Off, it only reports it. Applies from the next \
             start.",
        ) {
            let watchdog = if resets { Watchdog::Reset } else { Watchdog::Log };
            if self.settings.set_watchdog(watchdog) {
                self.apply_and_save_settings(session);
            }
        }

        let radio_label = match &effective.radio_sound {
            RadioSound::Record(path) => format!("Radio sound (recording {})", path.display()),
            RadioSound::Speakers | RadioSound::Off => "Radio sound".into(),
        };
        if let Some(radio_on) = setting_checkbox(
            ui,
            &radio_label,
            !matches!(effective.radio_sound, RadioSound::Off),
            self.settings.overrides().radio_sound.as_ref().map(|_| "--radio-sound"),
            "On, as in the car: the station the radio is tuned to plays on the PC's default \
             output device (needs the transmitter catalogue). Applies from the next start.",
        ) && self.settings.set_radio_sound(radio_on)
        {
            self.apply_and_save_settings(session);
        }

        ui.horizontal(|ui| {
            ui.label("Language").on_hover_text("The car's display language. Applies immediately.");
            let mut language = self.settings.saved().language;
            egui::ComboBox::from_id_salt("language").selected_text(language.label()).show_ui(
                ui,
                |ui| {
                    for &choice in Language::ALL {
                        ui.selectable_value(&mut language, choice, choice.label());
                    }
                },
            );
            if self.settings.set_language(language) {
                self.apply_and_save_settings(session);
                actions.push(SidebarAction::Language(language));
            }
        });

        if let Some(after_run) = setting_checkbox(
            ui,
            "Keep radio on until door opens",
            self.settings.saved().shutdown_media_evo,
            None,
            "VUC option OPTION_SHUTDOWN_MEDIA_EVO (off by default, matching the car this \
             emulation follows): keeps the head unit in user-on after ignition off until the \
             driver's door opens, the car locks, power save activates, or the simulated BSI's \
             3-minute bus sleep timer expires (emulator limit: the VUC's CAN keep-awake request \
             to the BSI is not yet identified). Saved in settings.json and applied immediately.",
        ) && self.settings.set_shutdown_media_evo(after_run)
        {
            self.apply_and_save_settings(session);
            actions.push(SidebarAction::ShutdownMediaEvo(after_run));
        }

        if let Some(usb_video) = setting_checkbox(
            ui,
            "USB video playback (off in the car)",
            self.settings.saved().usb_video,
            None,
            "Off by default, matching the car (factory hardware info sets MMS_VIDEO_ENABLED to \
             00). Enable to set it to 01 so the multimedia service indexes and plays USB video \
             files via software decoding. Saved in settings.json; applies from the next start.",
        ) && self.settings.set_usb_video(usb_video)
        {
            self.apply_and_save_settings(session);
        }

        if ui
            .add_enabled(
                self.settings.saved().clock_offset_minutes != 0,
                egui::Button::new("Reset clock to PC time"),
            )
            .clicked()
        {
            actions.push(SidebarAction::ResetClock);
        }

        let mut real = self.settings.saved().real_weather;
        let mut fixed = self.settings.saved().fixed_temperature;
        weather_controls(ui, &mut real, &mut fixed, attached, weather_available);
        if real != self.settings.saved().real_weather
            || fixed != self.settings.saved().fixed_temperature
        {
            self.settings.set_weather(real, fixed);
            report_save_result(self.settings.save(&self.data_dir), session);
        }

        self.place_controls(ui, session);
    }

    fn place_controls(&mut self, ui: &mut Ui, session: &mut Session) {
        let place_overridden = self.settings.overrides().place.is_some();
        let editable = !place_overridden && !self.lookup.is_running();
        let place_hover = if place_overridden {
            "Overridden by --place for this run."
        } else if self.lookup.is_running() {
            "Looking up your approximate location…"
        } else {
            "Latitude, longitude[, altitude in m]."
        };
        ui.horizontal(|ui| {
            ui.label("GPS position").on_hover_text(place_hover);
            ui.small("Applies on the next boot.");
        });
        ui.horizontal(|ui| {
            let edit = ui
                .add_enabled(
                    editable,
                    egui::TextEdit::singleline(&mut self.place_input)
                        .desired_width(135.0)
                        .hint_text("lat, lon[, alt]"),
                )
                .on_hover_text(place_hover)
                .on_disabled_hover_text(place_hover);
            if edit.changed() {
                self.place_error = None;
            }
            let enter = edit.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter));
            let set_clicked = ui
                .add_enabled(editable, egui::Button::new("Set"))
                .on_hover_text("Save this place to settings.json")
                .on_disabled_hover_text(place_hover)
                .clicked();
            if editable && (enter || set_clicked) {
                self.apply_place_input(session);
            }
            let is_custom = self.settings.saved().place.is_some_and(|p| p != Place::DEFAULT);
            let can_reset = editable
                && (is_custom
                    || self.place_error.is_some()
                    || self.place_input != self.default_place_input);
            let reset_disabled_hover =
                if !editable { place_hover } else { "Already using the default place (Hamburg)" };
            if ui
                .add_enabled(can_reset, egui::Button::new("Default"))
                .on_hover_text("Reset to the default place (Hamburg)")
                .on_disabled_hover_text(reset_disabled_hover)
                .clicked()
            {
                self.set_manual_place(None, session);
            }
        });
        self.location_button(ui, editable);
        if !place_overridden && let Some(city) = &self.settings.saved().place_city {
            ui.label(format!("≈ {city} (from IP)"));
        }
        if let Some(error) = &self.place_error {
            ui.label(RichText::new(error).small().color(ERROR_TEXT));
        }
    }

    fn location_button(&mut self, ui: &mut Ui, editable: bool) {
        if self.lookup.is_running() {
            ui.label("Looking up your approximate location…");
        } else if ui
            .add_enabled(editable, egui::Button::new("Use my IP-based location"))
            .on_hover_text("Asks ipwho.is for your approximate location from your IP address.")
            .clicked()
        {
            self.place_error = None;
            if let Err(message) = self.lookup.start() {
                self.place_error = Some(message.into());
            }
        }
    }

    /// Apply a completed lookup even if the sidebar has since been collapsed.
    pub(crate) fn poll_location(&mut self, session: &mut Session) {
        if let Some(result) = self.lookup.poll()
            && self.finish_location(result)
        {
            self.apply_and_save_settings(session);
        }
    }

    fn finish_location(&mut self, result: Result<location::Estimate, &'static str>) -> bool {
        match result {
            Ok(estimate) => self.update_place(Some(estimate.place), Some(estimate.city)),
            Err(message) => {
                log::warn!("{message}");
                self.place_error = Some(message.into());
                false
            }
        }
    }

    fn logs_section(&self, ui: &mut Ui, session: &mut Session) {
        let logs_dir = self.data_dir.join(logging::DIR);
        ui.horizontal(|ui| {
            if ui.button("App logs").on_hover_text(format!("Open {}", logs_dir.display())).clicked()
            {
                self.open_app_logs(session);
            }
            if ui
                .button("Machine logs")
                .on_hover_text(format!("Open {}", self.machine_logs_dir.display()))
                .clicked()
            {
                self.open_machine_logs(session);
            }
        });
    }

    pub(crate) fn save_climate(
        &mut self,
        climate: nac_vuc::can::climate::Climate,
        session: &mut Session,
    ) {
        if self.settings.set_climate(climate) {
            report_save_result(self.settings.save(&self.data_dir), session);
        }
    }

    pub(crate) fn save_switches(
        &mut self,
        aids: nac_vuc::can::DrivingAids,
        settings: nac_vuc::can::VehicleSettings,
        session: &mut Session,
    ) {
        if self.settings.set_switches(aids, settings) {
            report_save_result(self.settings.save(&self.data_dir), session);
        }
    }

    pub(crate) fn save_cluster_theme(&mut self, theme: ClusterTheme, session: &mut Session) {
        if self.settings.set_cluster_theme(theme) {
            report_save_result(self.settings.save(&self.data_dir), session);
        }
    }

    pub(crate) fn save_clock_offset(&mut self, minutes: i32, session: &mut Session) {
        if self.settings.set_clock_offset(minutes) {
            report_save_result(self.settings.save(&self.data_dir), session);
        }
    }

    fn apply_and_save_settings(&self, session: &mut Session) {
        session.set_settings(self.settings.effective());
        report_save_result(self.settings.save(&self.data_dir), session);
    }

    fn overwrite_settings(&mut self, session: &mut Session) {
        session.set_settings(self.settings.effective());
        report_save_result(self.settings.overwrite(&self.data_dir), session);
    }

    fn apply_place_input(&mut self, session: &mut Session) {
        let trimmed = self.place_input.trim();
        let parsed =
            if trimmed.is_empty() { Ok(None) } else { Place::parse_input(trimmed).map(Some) };
        match parsed {
            Ok(place) => self.set_manual_place(place, session),
            Err(err) => self.place_error = Some(err),
        }
    }

    fn set_manual_place(&mut self, place: Option<Place>, session: &mut Session) {
        if self.update_place(place, None) {
            self.apply_and_save_settings(session);
        }
    }

    fn update_place(&mut self, place: Option<Place>, city: Option<String>) -> bool {
        self.place_error = None;
        let changed = self.settings.set_place(place, city);
        self.place_input = self.settings.effective().place.format_input();
        changed
    }

    fn open_app_logs(&self, session: &mut Session) {
        let dir = self.data_dir.join(logging::DIR);
        if let Err(err) = std::fs::create_dir_all(&dir) {
            let message = format!("could not create {}: {err}", dir.display());
            log::warn!("{message}");
            session.report_error(message);
            return;
        }
        self.open_dir(&dir, session);
    }

    fn open_machine_logs(&self, session: &mut Session) {
        if !self.machine_logs_dir.is_dir() {
            session.report_info("No machine has started yet.");
            return;
        }
        self.open_dir(&self.machine_logs_dir, session);
    }

    fn open_dir(&self, dir: &Path, session: &mut Session) {
        if let Err(err) = (self.open_folder)(dir) {
            let message = format!("could not open {}: {err}", dir.display());
            log::warn!("{message}");
            session.report_error(message);
        }
    }
}

fn report_save_result(result: Result<(), SettingsError>, session: &mut Session) {
    if let Err(err) = result {
        let message = format!("saving settings: {}", error_chain(&err));
        log::error!("{message}");
        session.report_error(message);
    }
}

fn weather_controls(
    ui: &mut Ui,
    real: &mut bool,
    fixed: &mut i8,
    attached: bool,
    weather_available: bool,
) {
    ui.horizontal(|ui| {
        if !attached {
            ui.checkbox(real, "Real weather");
        }
        if attached || !*real {
            ui.label("Outside");
            ui.add(
                egui::DragValue::new(fixed).range(nac_vuc::can::OUTSIDE_TEMPERATURE).suffix(" °C"),
            );
        } else if !weather_available {
            ui.label(format!("No reading. Using {fixed} °C"));
        }
    });
    if *real && !attached {
        ui.label(
            "Outside temperature from Open-Meteo for the GPS position (rounded to about 10 km).",
        )
        .on_hover_text("Updated every 15 minutes.");
    }
}

/// Draws a settings checkbox, disabled with an override tooltip when a CLI flag pins it for
/// this run; returns `Some(new_value)` when toggled by the user.
fn setting_checkbox(
    ui: &mut Ui,
    label: &str,
    mut value: bool,
    overridden_by: Option<&str>,
    hover: &str,
) -> Option<bool> {
    let tooltip = match overridden_by {
        Some(flag) => format!("Overridden by {flag} for this run."),
        None => hover.to_owned(),
    };
    let response = ui
        .add_enabled(overridden_by.is_none(), egui::Checkbox::new(&mut value, label))
        .on_hover_text(&tooltip)
        .on_disabled_hover_text(&tooltip);
    response.changed().then_some(value)
}

/// Renders the sidebar's BSI / vehicle controls and returns any user actions triggered.
fn vehicle_section(ui: &mut Ui, vehicle: &Bsi, now: Instant) -> Vec<SidebarAction> {
    let mut out = Vec::new();
    ui.horizontal(|ui| {
        let mut door_open = vehicle.driver_door_open();
        if ui
            .checkbox(&mut door_open, "Driver's door open")
            .on_hover_text(
                "Opening the driver's door with the ignition off asserts DMD_EXTINCTION_MEDIA on \
                 CAN 0x036.",
            )
            .changed()
        {
            out.push(SidebarAction::DriverDoor(door_open));
        }
        let mut locked = vehicle.locked();
        let lock_hint = "Locking with the ignition off asserts DMD_EXTINCTION_MEDIA and shortens \
                         the BSI bus sleep delay from 3 min to 1 min (also controlled by the key \
                         fob in the cockpit; unavailable while the ignition is on).";
        if ui
            .add_enabled(
                !vehicle.can().is_ignition_on(),
                egui::Checkbox::new(&mut locked, "Central lock"),
            )
            .on_hover_text(lock_hint)
            .on_disabled_hover_text(lock_hint)
            .changed()
        {
            out.push(SidebarAction::Locked(locked));
        }
    });

    ui.horizontal(|ui| {
        let mut power_save = vehicle.can().electrical_network.is_economy();
        if ui
            .checkbox(&mut power_save, "Power save")
            .on_hover_text(
                "The car switches accessories off to save the battery while the engine is off.",
            )
            .changed()
        {
            out.push(SidebarAction::PowerSave(power_save));
        }
        if !power_save && let Some(left) = vehicle.economy_remaining(now) {
            ui.label(RichText::new(format!("Activates in {}", format_mm_ss(left))).small().weak());
        }
    });

    if !vehicle.can().is_ignition_on() && vehicle.can().life_phase.is_awake() {
        ui.horizontal(|ui| {
            let label = match vehicle.can().life_phase {
                LifePhase::SwitchToStandby => "Bus entering standby…".into(),
                _ => match vehicle.sleep_remaining(now) {
                    Some(left) => format!("Bus sleeps in {}", format_mm_ss(left)),
                    None => "Bus awake".into(),
                },
            };
            ui.label(RichText::new(label).small().weak());
            if vehicle.can().life_phase != LifePhase::SwitchToStandby
                && ui
                    .small_button("Sleep bus now")
                    .on_hover_text(
                        "Send PHASE_VIE = switch-to-standby then standby so the head unit runs \
                         its normal shutdown now.",
                    )
                    .clicked()
            {
                out.push(SidebarAction::SleepBusNow);
            }
        });
    }
    out
}

fn format_mm_ss(duration: Duration) -> String {
    let secs = duration.as_secs();
    format!("{}:{:02}", secs / 60, secs % 60)
}

fn stage_title(stage: machine::Stage) -> String {
    let mut title = stage.label().to_owned();
    if let Some(first) = title.get_mut(..1) {
        first.make_ascii_uppercase();
    }
    title
}

/// The head unit's state in words, for the sidebar.
fn unit_status(
    session: &Session,
    vehicle: &Bsi,
    attached: bool,
    display: Option<DisplayInfo>,
    vuc_status: VucStatus,
) -> UnitStatus {
    let ignition = vehicle.can().is_ignition_on();
    let power_save = vehicle.can().electrical_network.is_economy();
    let restart = || line("Press START/STOP twice to start it again".into(), Mark::Info);
    let mut status = UnitStatus::default();
    match session.phase() {
        _ if session.is_inspecting() => {
            status.title = "Reading files…".into();
            status.busy = true;
        }
        Phase::Collecting if attached => {
            display_status(display, vuc_status, power_save, &mut status)
        }
        Phase::Collecting => {
            status.title = match (session.plan(), ignition) {
                (Plan::NoFirmware, true) => {
                    "Ignition on. Head unit off. Drop a firmware update onto the window."
                }
                (Plan::NoFirmware, false) => "Off: drop a firmware update onto the window",
                (Plan::PackagesNeeded(_), _) => {
                    "The prepared firmware is gone: drop its update package again"
                }
                (Plan::Boot { .. }, true) => "On",
                (Plan::Boot { .. }, false) => "Off: press START to power it on",
            }
            .into();
            status.lines = media_lines(session);
        }
        Phase::Preparing(progress) => {
            status.title = progress.stage.clone();
            status.progress = Some(progress.fraction);
        }
        Phase::Launching => {
            status.title = stage_title(machine::Stage::Starting);
            status.busy = true;
        }
        Phase::Running { .. } => {
            if let Some(stage) = session.startup() {
                status.title = stage_title(stage);
                status.busy = true;
                status.lines.push(line(
                    "Leave the app open. Red messages in the unit's serial console can be normal."
                        .into(),
                    Mark::Info,
                ));
            } else {
                display_status(display, vuc_status, power_save, &mut status);
            }
        }
        Phase::SwitchingOff { .. } => {
            status.title = "Switching off".into();
            status.busy = true;
        }
        Phase::Stopped { reason } => {
            status.title = if ignition { "Shut down" } else { "Off" }.into();
            status.lines = vec![line(format!("Last run: {reason}"), Mark::Info)];
            status.lines.extend(ignition.then(restart));
            status.lines.extend(media_lines(session));
        }
        Phase::Failed { error } => {
            status.title = "Could not start the head unit".into();
            status.lines = vec![line(error.clone(), Mark::Error)];
            status.lines.extend(ignition.then(restart));
            status.lines.extend(media_lines(session));
        }
    }
    if let Some(notice) = session.notices().last().filter(|n| n.is_error) {
        status.lines.push(line(notice.text.clone(), Mark::Error));
    }
    status
}

/// What is installed on the head unit and what was dropped onto it, and the packages the
/// next boot needs again.
fn media_lines(session: &Session) -> Vec<StatusLine> {
    let (installed, dropped) = (session.installed(), session.media());
    let mut lines = Vec::new();
    if let Plan::PackagesNeeded(needed) = session.plan() {
        lines.extend(needed.iter().map(|file| {
            let text = format!("{file}: drop it again (it was {})", file.path.display());
            line(text, Mark::Missing)
        }));
    }
    for (kind, absent) in
        [(FileKind::Firmware, "needed"), (FileKind::Maps, "optional, for navigation")]
    {
        if let Some(current) = installed.get(kind) {
            lines.push(line(format!("Installed: {current}"), Mark::Done));
        }
        match chip_state(installed, dropped, kind) {
            ChipState::Pending(file) => {
                lines.push(line(format!("{file}: will install at the next start"), Mark::Info));
            }
            ChipState::Absent => lines.push(line(format!("{kind}: {absent}"), Mark::Missing)),
            ChipState::Installed(_) | ChipState::Given(_) => {}
        }
    }
    if installed.firmware.is_none() || dropped.key.is_some() {
        lines.push(match &dropped.key {
            Some(_) => line(FileKind::Key.to_string(), Mark::Done),
            None => line("The app will load the key if needed".into(), Mark::Info),
        });
    }
    lines
}

/// A running head unit, as its display connection and VUC lifecycle show it.
fn display_status(
    display: Option<DisplayInfo>,
    vuc: VucStatus,
    power_save: bool,
    status: &mut UnitStatus,
) {
    if let Some((title, busy)) = crate::ui::vuc_phase(vuc.mode) {
        status.title = title.into();
        status.busy = busy;
        if vuc.mode == Some(AppMode::VisualOff) {
            let wake = if power_save {
                "Power save is on. Press START/STOP to wake the touchscreen."
            } else {
                "Press START/STOP or the volume knob to wake the touchscreen."
            };
            status.lines.push(line(wake.into(), Mark::Info));
        }
        return;
    }
    if let Some(popup) = vuc.popup {
        let label = match popup {
            Popup::ModeEco => "Power save pop-up shown",
            Popup::PhoneEco => "Phone power-save pop-up shown",
            Popup::PhoneStop => "Phone power-save warning shown",
            Popup::PhoneOngoing => "Active phone call hold notice shown",
            Popup::ComLost => "CAN communication lost pop-up shown",
            Popup::OverTemp => "Over-temperature pop-up shown",
            Popup::DiagStatus => "Diagnostic status pop-up shown",
        };
        status.lines.push(line(label.into(), Mark::Info));
    }
    let Some(display) = display else {
        status.title = "Waiting for the head unit's display".into();
        status.busy = true;
        return;
    };
    match display.status {
        Status::Connected if display.has_picture => status.title = "On".into(),
        Status::Connected => {
            status.title = "On. The touchscreen lights up when the firmware is ready.".into();
        }
        Status::Connecting { attempt, last_error } => {
            status.title = "Waiting for the head unit's display".into();
            status.busy = true;
            status.lines.push(line(format!("Display at {}", display.addr), Mark::Info));
            if let Some(error) = last_error {
                status.lines.push(line(format!("Attempt {attempt}: {error}"), Mark::Missing));
            }
        }
        Status::Closed => status.title = "The display connection closed".into(),
    }
}

/// The head unit's state in words: a title, details, and progress.
#[derive(Default)]
struct UnitStatus {
    title: String,
    lines: Vec<StatusLine>,
    progress: Option<f32>,
    /// Work of unknown length is going on.
    busy: bool,
}

struct StatusLine {
    text: String,
    mark: Mark,
}

impl UnitStatus {
    fn show(&self, ui: &mut Ui) {
        ui.horizontal(|ui| {
            if self.busy {
                ui.spinner();
            }
            ui.add(egui::Label::new(RichText::new(&self.title).strong()).wrap());
        });
        if let Some(fraction) = self.progress {
            ui.add(egui::ProgressBar::new(fraction).show_percentage());
        }
        for StatusLine { text, mark } in &self.lines {
            ui.horizontal_wrapped(|ui| {
                mark.show(ui);
                ui.label(text);
            });
        }
    }
}

fn line(text: String, mark: Mark) -> StatusLine {
    StatusLine { text, mark }
}

fn unit_color(unit: Unit) -> Color32 {
    match unit {
        Unit::HeadUnit => Color32::from_rgb(64, 190, 210),
        Unit::Cluster => Color32::from_rgb(160, 140, 230),
        Unit::Engine => Color32::from_rgb(244, 160, 40),
        Unit::Vehicle => Color32::from_rgb(150, 200, 110),
        Unit::TelematicsBox => Color32::from_rgb(230, 90, 80),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_failed_lookup_keeps_the_saved_position_city_and_edit_buffer() {
        let mut settings = UserSettings::default();
        let place = Place::new(48.1, 11.6, 0.0).unwrap();
        settings.set_place(Some(place), Some("Munich".into()));
        let mut sidebar = Sidebar::new(PathBuf::new(), PathBuf::new(), settings);
        sidebar.place_input = "48.15,".into();
        assert!(!sidebar.finish_location(Err("Invalid location response.")));
        assert_eq!(sidebar.settings.saved().place_city.as_deref(), Some("Munich"));
        assert_eq!(sidebar.settings.effective().place, place);
        assert_eq!(sidebar.place_input, "48.15,");
        assert!(sidebar.place_error.is_some());
    }

    #[test]
    fn showing_the_location_button_does_not_start_a_request() {
        let mut sidebar = Sidebar::new(PathBuf::new(), PathBuf::new(), UserSettings::default());
        let ctx = egui::Context::default();
        for _ in 0..2 {
            let _ = crate::ui::test_frame(&ctx, Default::default(), |ui| {
                sidebar.location_button(ui, true);
            });
            assert!(!sidebar.lookup.is_running());
        }
    }

    #[test]
    fn the_fixed_fallback_is_visible_until_a_weather_reading_arrives() {
        let ctx = egui::Context::default();
        let mut real = true;
        let mut fixed = -17;
        for available in [false, true] {
            let frame = crate::ui::test_frame(&ctx, Default::default(), |ui| {
                weather_controls(ui, &mut real, &mut fixed, false, available);
            });
            let shows = |label: &str| {
                frame.shapes.iter().any(
                    |s| matches!(&s.shape, egui::Shape::Text(t) if t.galley.text().contains(label)),
                )
            };
            assert!(shows(
                "Outside temperature from Open-Meteo for the GPS position (rounded to about 10 km)."
            ));
            assert_eq!(shows("No reading. Using -17 °C"), !available);
        }
    }

    #[test]
    fn standby_only_offers_the_knob_outside_power_save() {
        let vuc = VucStatus { mode: Some(AppMode::VisualOff), ..Default::default() };
        for power_save in [true, false] {
            let mut status = UnitStatus::default();
            display_status(None, vuc, power_save, &mut status);
            let advice = &status.lines[0].text;
            assert!(advice.contains("START/STOP"));
            assert_eq!(advice.contains("knob"), !power_save);
        }
    }
}
