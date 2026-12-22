//! The sidebar: head-unit status, persistent user settings, log folder links, cockpit input log,
//! and dropped-file notices / running machine endpoints.

mod coding;
mod status;
mod wifi;

use std::io;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use eframe::egui::{self, Color32, RichText, Ui};
use nac_vuc::can::{ClusterTheme, LifePhase};
use nac_vuc::config::Watchdog;

pub(crate) use status::DisplayInfo;
use status::unit_status;

use crate::bsi::{Bsi, DrivingCommand, GearSelector, MAX_STEERING_DEG};
use crate::error_chain;
use crate::events::{EventLog, Unit};
use crate::firmware::FileKind;
use crate::location;
use crate::logging;
use crate::machine;
use crate::session::{Phase, Session};
use crate::settings::{Language, Place, RadioSound, SettingsError, UserSettings};
use crate::ssh::{SshForward, SshUiEvent, show_machine_ssh};
use crate::ui::{ChipState, ERROR_TEXT, Mark, chip_state, console_toggle, optional_row};
use crate::usb::UsbPassthrough;
use crate::vuc::VucStatus;

// Below this width the default 300-point sidebar crowds the cockpit.
const NARROW_WIDTH: f32 = 1024.0;

/// Callback that opens a folder in the platform's file manager.
pub type FolderOpener = Arc<dyn Fn(&Path) -> io::Result<()> + Send + Sync>;

/// Typed user action emitted by the sidebar so [`crate::app::NactwinApp`] stays the sole owner
/// of [`Bsi`] mutations and VUC protocol sends.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum SidebarAction {
    DriverDoor(bool),
    Locked(bool),
    PowerSave(bool),
    SleepBusNow,
    DisconnectBattery,
    ReconnectBattery,
    ResetClock,
    Language(Language),
    ShutdownMediaEvo(bool),
    StartSshForward,
    StopSshForward,
    UsePcMicrophone(bool),
    Shift(GearSelector),
    Driving(DrivingCommand),
}

/// Borrowed state the sidebar renders and updates during one frame.
pub(crate) struct SidebarView<'a> {
    pub session: &'a mut Session,
    pub vehicle: &'a Bsi,
    pub vuc_status: VucStatus,
    pub now: Instant,
    pub attached: bool,
    pub telematics_box: bool,
    pub weather_available: bool,
    pub display: Option<DisplayInfo>,
    pub console_enlarged: &'a mut bool,
    pub console_available: bool,
    pub input_log: &'a EventLog,
    pub usb: &'a UsbPassthrough,
    pub ssh: &'a SshForward,
    pub machine_running: bool,
}

/// Sidebar state: user settings editor, place input buffer, and log folder opener.
pub(crate) struct Sidebar {
    data_dir: PathBuf,
    machine_logs_dir: PathBuf,
    settings: UserSettings,
    expanded_narrow: bool,
    coding: coding::Editor,
    wifi: wifi::Editor,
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
        let wifi = wifi::Editor::new(&settings.saved().wifi);
        Sidebar {
            data_dir,
            machine_logs_dir: machine_dir.join(machine::RUN_DIR),
            settings,
            expanded_narrow: false,
            coding: coding::Editor::default(),
            wifi,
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

    pub(crate) fn wheel_geometry(
        &self,
        catalogue: &nac_image::factory::Catalogue,
    ) -> crate::bsi::WheelGeometry {
        coding::wheel_geometry(catalogue, &self.settings.saved().coding)
    }

    /// Updates whether the sidebar is expanded (persisted on the next save).
    pub(crate) fn set_show_sidebar(&mut self, show: bool) {
        if !show {
            self.expanded_narrow = false;
        }
        self.settings.set_show_sidebar(show);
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
            self.set_show_sidebar(!visible);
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
            telematics_box,
            weather_available,
            display,
            console_enlarged,
            console_available,
            input_log,
            usb,
            ssh,
            machine_running,
        } = view;
        unit_status(session, vehicle, attached, display, vuc_status).show(ui);

        ui.separator();
        let overwrite = optional_row(ui, self.settings.read_error(), |ui, error| {
            ui.label(
                RichText::new(format!(
                    "Could not read settings.json ({error}). Changes below apply to this run \
                     only until fixed or overwritten."
                ))
                .small()
                .color(ERROR_TEXT),
            );
            ui.button("Overwrite settings.json")
                .on_hover_text("Replace the unreadable settings.json with the current settings")
                .clicked()
        });
        if overwrite == Some(true) {
            self.overwrite_settings(session);
        }

        self.coding.set_revision(session.coding_revision());
        let language = self.settings.saved().language;
        ui.collapsing("Vehicle coding", |ui| {
            if let Some(changes) =
                self.coding.show(ui, session.catalogue(), &self.settings.saved().coding, language)
                && self.settings.set_coding(changes)
            {
                self.apply_and_save_settings(session);
            }
        });

        ui.heading("Vehicle");
        let mut actions = vehicle_section(ui, vehicle, now, attached);

        ui.separator();
        usb.show_sidebar(ui, machine_running);

        ui.separator();
        ui.heading("Settings");
        self.settings_section(ui, session, &mut actions, attached, weather_available, vuc_status);
        for event in ssh.show_controls(
            ui,
            self.settings.saved().expose_ssh_lan,
            attached,
            telematics_box,
            machine_running,
        ) {
            match event {
                SshUiEvent::SetExposeLan(expose) => {
                    if self.settings.set_expose_ssh_lan(expose) {
                        self.apply_and_save_settings(session);
                    }
                }
                SshUiEvent::Start => actions.push(SidebarAction::StartSshForward),
                SshUiEvent::Stop => actions.push(SidebarAction::StopSshForward),
            }
        }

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
        let license = match license {
            ChipState::Installed(_) => Some("Optional unit license saved"),
            ChipState::Pending(_) => Some("Optional unit license pending"),
            ChipState::Absent | ChipState::Given => None,
        };
        optional_row(ui, license, |ui, text| ui.weak(text));
        egui::ScrollArea::vertical().id_salt("files").show(ui, |ui| {
            // One scope for all notices, as `optional_row` has: more of them leave the numbering
            // of what follows alone.
            ui.scope(|ui| {
                if session.notices().is_empty() {
                    ui.label(RichText::new("Drop firmware, maps or a key onto the window.").weak());
                }
                for notice in session.notices().iter().rev() {
                    let text = RichText::new(&notice.text);
                    ui.label(if notice.is_error { text.color(ERROR_TEXT) } else { text });
                }
            });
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
                show_machine_ssh(ui, ssh.state().active(), telematics_box, attached);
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
        vuc_status: VucStatus,
    ) {
        let effective = self.settings.effective();
        if let Some(resets) = setting_checkbox(
            ui,
            "Watchdog resets the unit",
            effective.watchdog == Watchdog::Reset,
            self.settings.overrides().watchdog.map(|_| "Overridden by --watchdog for this run."),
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
            self.settings
                .overrides()
                .radio_sound
                .as_ref()
                .map(|_| "Overridden by --radio-sound for this run."),
            "On, as in the car: the station the radio is tuned to plays on the PC's default \
             output device (needs the transmitter catalogue). Applies from the next start.",
        ) && self.settings.set_radio_sound(radio_on)
        {
            self.apply_and_save_settings(session);
        }

        if let Some(on) = setting_checkbox(
            ui,
            "Traffic (off: clear roads)",
            self.settings.saved().road_traffic,
            None,
            "On: simulated jams, roadworks and the odd accident or closure around Hamburg come \
             and go, and NDR 2 reports them to the navigation. Off: no reports. Applies \
             immediately; the unit takes a few minutes to hear of changes.",
        ) && self.settings.set_road_traffic(on)
        {
            self.apply_and_save_settings(session);
        }

        let mic_enabled = self.settings.saved().use_pc_microphone;
        if let Some(enabled) = setting_checkbox(
            ui,
            "Use this PC's microphone",
            mic_enabled,
            None,
            "On by default: opens your PC's default microphone only while the head unit is \
             actively listening for voice commands (never while idle). Off: the unit hears \
             silence and your microphone stays closed. Applies immediately.",
        ) && self.settings.set_use_pc_microphone(enabled)
        {
            self.apply_and_save_settings(session);
            actions.push(SidebarAction::UsePcMicrophone(enabled));
        }
        let capturing = vuc_status.mic_capturing;
        optional_row(ui, capturing.then_some(()), |ui, ()| {
            ui.horizontal(|ui| {
                Mark::Error.show(ui);
                ui.label(RichText::new("Microphone active (listening)").color(ERROR_TEXT));
            });
        });
        let muted = !capturing && !self.settings.saved().use_pc_microphone;
        optional_row(ui, muted.then_some(()), |ui, ()| {
            ui.label(RichText::new("Microphone muted (unit hears silence)").small().weak());
        });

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
        let fallback = weather_fallback(weather_available, session.place().is_some());
        weather_controls(ui, &mut real, &mut fixed, attached, fallback);
        if real != self.settings.saved().real_weather
            || fixed != self.settings.saved().fixed_temperature
        {
            self.settings.set_weather(real, fixed);
            report_save_result(self.settings.save(&self.data_dir), session);
        }

        self.place_controls(ui, session);

        if let Some(updated) = self.wifi.show(ui, &self.settings.saved().wifi, attached)
            && self.settings.set_wifi(updated)
        {
            self.apply_and_save_settings(session);
        }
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
        let city = self.settings.saved().place_city.as_ref().filter(|_| !place_overridden);
        optional_row(ui, city, |ui, city| ui.label(format!("≈ {city} (from IP)")));
        optional_row(ui, self.place_error.as_ref(), |ui, error| {
            ui.label(RichText::new(error).small().color(ERROR_TEXT));
        });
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

/// Why the fixed outside temperature stands in for real weather, if it does: weather is only
/// fetched for a running unit's GPS position.
fn weather_fallback(available: bool, unit_running: bool) -> Option<&'static str> {
    match (available, unit_running) {
        (true, _) => None,
        (false, true) => Some("No reading"),
        (false, false) => Some("Unit not running"),
    }
}

/// The outside temperature's settings; `fallback` says why the fixed value stands in for real
/// weather, if it does.
fn weather_controls(
    ui: &mut Ui,
    real: &mut bool,
    fixed: &mut i8,
    attached: bool,
    fallback: Option<&str>,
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
        } else if let Some(reason) = fallback {
            ui.label(format!("{reason}. Using {fixed} °C"));
        }
    });
    optional_row(ui, (*real && !attached).then_some(()), |ui, ()| {
        ui.label(
            "Outside temperature from Open-Meteo for the GPS position (rounded to about 10 km).",
        )
        .on_hover_text("Updated every 15 minutes while the head unit runs.");
    });
}

/// Draws a settings checkbox, disabled with `disabled_reason` when pinned or unavailable;
/// returns `Some(new_value)` when toggled by the user.
fn setting_checkbox(
    ui: &mut Ui,
    label: &str,
    mut value: bool,
    disabled_reason: Option<&str>,
    hover: &str,
) -> Option<bool> {
    let tooltip = disabled_reason.unwrap_or(hover);
    let response = ui
        .add_enabled(disabled_reason.is_none(), egui::Checkbox::new(&mut value, label))
        .on_hover_text(tooltip)
        .on_disabled_hover_text(tooltip);
    response.changed().then_some(value)
}

/// Renders the sidebar's BSI / vehicle controls and returns any user actions triggered.
fn vehicle_section(ui: &mut Ui, vehicle: &Bsi, now: Instant, attached: bool) -> Vec<SidebarAction> {
    let mut out = Vec::new();
    let battery = vehicle.battery_connected();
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
        let lock_disabled = if !battery { "Battery is disconnected." } else { lock_hint };
        if ui
            .add_enabled(
                battery && !vehicle.can().is_ignition_on(),
                egui::Checkbox::new(&mut locked, "Central lock"),
            )
            .on_hover_text(lock_hint)
            .on_disabled_hover_text(lock_disabled)
            .changed()
        {
            out.push(SidebarAction::Locked(locked));
        }
    });

    ui.horizontal(|ui| {
        let mut power_save = vehicle.can().electrical_network.is_economy();
        let eco_hint =
            "The car switches accessories off to save the battery while the engine is off.";
        if ui
            .add_enabled(battery, egui::Checkbox::new(&mut power_save, "Power save"))
            .on_hover_text(eco_hint)
            .on_disabled_hover_text("Battery is disconnected.")
            .changed()
        {
            out.push(SidebarAction::PowerSave(power_save));
        }
        if !power_save && let Some(left) = vehicle.economy_remaining(now) {
            ui.label(RichText::new(format!("Activates in {}", format_mm_ss(left))).small().weak());
        }
    });

    let awake = !vehicle.can().is_ignition_on() && vehicle.can().life_phase.is_awake();
    optional_row(ui, awake.then_some(()), |ui, ()| {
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
    });

    optional_row(ui, (!battery).then_some(()), |ui, ()| {
        ui.horizontal(|ui| {
            Mark::Missing.show(ui);
            ui.label("Battery disconnected — no 12 V power");
        });
    });
    let (label, hover, action) = if battery {
        (
            "Disconnect battery",
            "Cuts 12 V power immediately with no shutdown, as disconnecting the car battery does. \
             Unsaved state may be lost.",
            SidebarAction::DisconnectBattery,
        )
    } else {
        (
            "Reconnect battery",
            "Restores 12 V battery power so the car and head unit can cold-start normally.",
            SidebarAction::ReconnectBattery,
        )
    };
    if ui
        .add_enabled(!attached, egui::Button::new(label))
        .on_hover_text(hover)
        .on_disabled_hover_text("Unavailable when attached to an external emulator.")
        .clicked()
    {
        out.push(action);
    }

    driving_controls(ui, vehicle, &mut out);
    out
}

/// Compact driving controls (gear selector, target speed + Stop, steering + Center, fuel level)
/// plus a one-line telemetry readout. Never persisted to `settings.json`.
fn driving_controls(ui: &mut Ui, vehicle: &Bsi, out: &mut Vec<SidebarAction>) {
    let battery = vehicle.battery_connected();
    let ign_on = battery && vehicle.can().is_ignition_on();
    let inputs = vehicle.dynamics().inputs();

    ui.add_space(4.0);
    ui.horizontal(|ui| {
        ui.label("Gear");
        for sel in GearSelector::ALL {
            let shift_check = vehicle.can_shift(sel);
            let mut resp = ui.add_enabled(
                shift_check.is_ok(),
                egui::Button::selectable(inputs.gear_selector == sel, sel.label()),
            );
            if let Err(err) = shift_check {
                resp = resp.on_disabled_hover_text(err.reason());
            }
            if resp.clicked() {
                out.push(SidebarAction::Shift(sel));
            }
        }
        let moving = inputs.target_speed_kmh > 0.0 || vehicle.can().speed > 0;
        if ui
            .add_enabled(ign_on && moving, egui::Button::new("Stop"))
            .on_hover_text("Brake to 0 km/h and pause cruise control")
            .clicked()
        {
            out.push(SidebarAction::Driving(DrivingCommand::Stop));
        }
    });

    let max_speed = inputs.gear_selector.max_speed_kmh() as u16;
    let mut target_speed = inputs.target_speed_kmh.round() as u16;
    ui.horizontal(|ui| {
        ui.label("Speed");
        let slider = egui::Slider::new(&mut target_speed, 0..=max_speed.max(1)).suffix(" km/h");
        if ui.add_enabled(ign_on && max_speed > 0, slider).changed() {
            out.push(SidebarAction::Driving(DrivingCommand::TargetSpeed(target_speed)));
        }
    });

    let mut steering = inputs.steering_deg.round() as i16;
    let max_steer = MAX_STEERING_DEG as i16;
    ui.horizontal(|ui| {
        ui.label("Steer");
        let slider = egui::Slider::new(&mut steering, -max_steer..=max_steer).suffix("°");
        if ui.add_enabled(ign_on, slider).changed() {
            out.push(SidebarAction::Driving(DrivingCommand::Steering(steering)));
        }
        if ui.add_enabled(ign_on && steering != 0, egui::Button::new("Center")).clicked() {
            out.push(SidebarAction::Driving(DrivingCommand::Steering(0)));
        }
    });

    let mut fuel = inputs.fuel_level_pct;
    ui.horizontal(|ui| {
        ui.label("Fuel");
        if ui.add_enabled(battery, egui::Slider::new(&mut fuel, 0..=100).suffix("%")).changed() {
            out.push(SidebarAction::Driving(DrivingCommand::Fuel(fuel)));
        }
    });

    let snap = vehicle.dynamics().can_state(vehicle.can().is_ignition_on(), battery).telemetry;
    let conso = snap
        .instant_consumption_tenths
        .map_or_else(|| "---".into(), |t| format!("{}.{} L/100", t / 10, t % 10));
    ui.label(
        RichText::new(format!(
            "{} km/h · {} rpm · {} · {} km · {}.{} V",
            vehicle.can().speed_kmh(),
            snap.rpm,
            conso,
            snap.range_km,
            snap.battery_voltage_dv / 10,
            snap.battery_voltage_dv % 10,
        ))
        .small()
        .weak(),
    );
}

fn format_mm_ss(duration: Duration) -> String {
    let secs = duration.as_secs();
    format!("{}:{:02}", secs / 60, secs % 60)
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
    fn a_missing_reading_is_told_from_a_unit_that_is_not_running() {
        assert_eq!(weather_fallback(true, true), None);
        assert_eq!(weather_fallback(false, true), Some("No reading"));
        assert_eq!(weather_fallback(false, false), Some("Unit not running"));
    }

    #[test]
    fn the_fixed_fallback_is_visible_until_a_weather_reading_arrives() {
        let ctx = egui::Context::default();
        let mut real = true;
        let mut fixed = -17;
        for fallback in [Some("Unit not running"), Some("No reading"), None] {
            let frame = crate::ui::test_frame(&ctx, Default::default(), |ui| {
                weather_controls(ui, &mut real, &mut fixed, false, fallback);
            });
            let shows = |label: &str| {
                frame.shapes.iter().any(
                    |s| matches!(&s.shape, egui::Shape::Text(t) if t.galley.text().contains(label)),
                )
            };
            assert!(shows(
                "Outside temperature from Open-Meteo for the GPS position (rounded to about 10 km)."
            ));
            assert_eq!(shows("Using -17 °C"), fallback.is_some());
            assert!(fallback.is_none_or(|reason| shows(&format!("{reason}. Using -17 °C"))));
        }
    }

    #[test]
    fn the_rows_above_the_battery_switch_leave_the_numbering_alone() {
        let now = Instant::now();
        let after = |vehicle: &Bsi| {
            crate::ui::next_id_after(|ui| {
                vehicle_section(ui, vehicle, now, false);
            })
        };
        let mut vehicle = Bsi::default();
        vehicle.switch_ignition(true, now);
        let ignition_on = after(&vehicle);
        vehicle.switch_ignition(false, now);
        assert!(vehicle.can().life_phase.is_awake(), "the bus row is shown");
        assert_eq!(after(&vehicle), ignition_on);
        vehicle.disconnect_battery();
        assert_eq!(after(&vehicle), ignition_on);
    }

    #[test]
    fn battery_switch_flips_labels_emits_actions_and_disables_when_attached() {
        let ctx = egui::Context::default();
        let now = Instant::now();
        let mut vehicle = Bsi::default();
        vehicle.switch_ignition(true, now);

        let text_rect = |shapes: &[egui::epaint::ClippedShape], label: &str| {
            shapes.iter().find_map(|s| match &s.shape {
                egui::Shape::Text(t) if t.galley.text() == label => {
                    Some(t.pos + t.galley.size() * 0.5)
                }
                _ => None,
            })
        };
        let click = |pos| egui::RawInput {
            events: vec![
                egui::Event::PointerMoved(pos),
                egui::Event::PointerButton {
                    pos,
                    button: egui::PointerButton::Primary,
                    pressed: true,
                    modifiers: egui::Modifiers::NONE,
                },
                egui::Event::PointerButton {
                    pos,
                    button: egui::PointerButton::Primary,
                    pressed: false,
                    modifiers: egui::Modifiers::NONE,
                },
            ],
            ..Default::default()
        };

        // Connected: shows "Disconnect battery", clicking emits DisconnectBattery.
        let frame = crate::ui::test_frame(&ctx, Default::default(), |ui| {
            vehicle_section(ui, &vehicle, now, false);
        });
        let btn_pos = text_rect(&frame.shapes, "Disconnect battery").unwrap();
        let mut actions = Vec::new();
        let _ = crate::ui::test_frame(&ctx, click(btn_pos), |ui| {
            actions = vehicle_section(ui, &vehicle, now, false);
        });
        assert_eq!(actions, [SidebarAction::DisconnectBattery]);

        // Attached mode: clicking "Disconnect battery" is disabled and emits nothing.
        let mut attached_actions = Vec::new();
        let _ = crate::ui::test_frame(&ctx, click(btn_pos), |ui| {
            attached_actions = vehicle_section(ui, &vehicle, now, true);
        });
        assert!(attached_actions.is_empty());

        // Disconnected: shows warning + "Reconnect battery", clicking emits ReconnectBattery.
        vehicle.disconnect_battery();
        let frame = crate::ui::test_frame(&ctx, Default::default(), |ui| {
            vehicle_section(ui, &vehicle, now, false);
        });
        assert!(text_rect(&frame.shapes, "Battery disconnected — no 12 V power").is_some());
        let reconnect_pos = text_rect(&frame.shapes, "Reconnect battery").unwrap();
        let mut actions = Vec::new();
        let _ = crate::ui::test_frame(&ctx, click(reconnect_pos), |ui| {
            actions = vehicle_section(ui, &vehicle, now, false);
        });
        assert_eq!(actions, [SidebarAction::ReconnectBattery]);
    }

    #[test]
    fn driving_controls_emit_gear_stop_center_and_disable_when_ignition_off() {
        let ctx = egui::Context::default();
        let now = Instant::now();
        let mut vehicle = Bsi::default();
        vehicle.switch_ignition(true, now);

        let text_center = |shapes: &[egui::epaint::ClippedShape], label: &str| {
            shapes.iter().find_map(|s| match &s.shape {
                egui::Shape::Text(t) if t.galley.text() == label => {
                    Some(t.pos + t.galley.size() * 0.5)
                }
                _ => None,
            })
        };
        let click = |pos| egui::RawInput {
            events: vec![
                egui::Event::PointerMoved(pos),
                egui::Event::PointerButton {
                    pos,
                    button: egui::PointerButton::Primary,
                    pressed: true,
                    modifiers: egui::Modifiers::NONE,
                },
                egui::Event::PointerButton {
                    pos,
                    button: egui::PointerButton::Primary,
                    pressed: false,
                    modifiers: egui::Modifiers::NONE,
                },
            ],
            ..Default::default()
        };

        // Initial parked readout matches 875 rpm / 440 km / 14.2 V.
        let parked_next_id = crate::ui::next_id_after(|ui| {
            vehicle_section(ui, &vehicle, now, false);
        });
        let frame = crate::ui::test_frame(&ctx, Default::default(), |ui| {
            vehicle_section(ui, &vehicle, now, false);
        });
        assert!(
            text_center(&frame.shapes, "0 km/h · 875 rpm · --- · 440 km · 14.2 V").is_some(),
            "parked telemetry readout must match idle defaults"
        );

        // Clicking "D" and "M" emit SidebarAction::Shift.
        let d_pos = text_center(&frame.shapes, "D").unwrap();
        let m_pos = text_center(&frame.shapes, "M").unwrap();
        let mut actions = Vec::new();
        let _ = crate::ui::test_frame(&ctx, click(d_pos), |ui| {
            actions = vehicle_section(ui, &vehicle, now, false);
        });
        assert_eq!(actions, [SidebarAction::Shift(GearSelector::Drive)]);
        let _ = crate::ui::test_frame(&ctx, click(m_pos), |ui| {
            actions = vehicle_section(ui, &vehicle, now, false);
        });
        assert_eq!(actions, [SidebarAction::Shift(GearSelector::Manual)]);

        // While driving and steering, clicking "Stop" and "Center" emit Stop and Steering(0).
        vehicle.shift(GearSelector::Drive, now).unwrap();
        vehicle.apply_driving(DrivingCommand::TargetSpeed(60), now);
        vehicle.apply_driving(DrivingCommand::Steering(120), now);
        let mut t = now;
        for _ in 0..30 {
            t += crate::bsi::DRIVING_TICK;
            vehicle.tick(t);
        }
        let frame = crate::ui::test_frame(&ctx, Default::default(), |ui| {
            vehicle_section(ui, &vehicle, t, false);
        });
        assert_eq!(
            crate::ui::next_id_after(|ui| {
                vehicle_section(ui, &vehicle, t, false);
            }),
            parked_next_id,
            "driving controls must keep sidebar widget numbering stable across parked and driving"
        );
        let p_pos = text_center(&frame.shapes, "P").unwrap();
        let r_pos = text_center(&frame.shapes, "R").unwrap();
        let stop_pos = text_center(&frame.shapes, "Stop").unwrap();
        let center_pos = text_center(&frame.shapes, "Center").unwrap();
        // Moving above 5 km/h: P and R are disabled; M and N stay clickable.
        let _ = crate::ui::test_frame(&ctx, click(p_pos), |ui| {
            actions = vehicle_section(ui, &vehicle, t, false);
        });
        assert!(actions.is_empty());
        let _ = crate::ui::test_frame(&ctx, click(r_pos), |ui| {
            actions = vehicle_section(ui, &vehicle, t, false);
        });
        assert!(actions.is_empty());
        let _ = crate::ui::test_frame(&ctx, click(stop_pos), |ui| {
            actions = vehicle_section(ui, &vehicle, t, false);
        });
        assert_eq!(actions, [SidebarAction::Driving(DrivingCommand::Stop)]);
        let _ = crate::ui::test_frame(&ctx, click(center_pos), |ui| {
            actions = vehicle_section(ui, &vehicle, t, false);
        });
        assert_eq!(actions, [SidebarAction::Driving(DrivingCommand::Steering(0))]);

        // With ignition off, clicking "D" is disabled and emits nothing.
        vehicle.switch_ignition(false, t);
        let _ = crate::ui::test_frame(&ctx, click(d_pos), |ui| {
            actions = vehicle_section(ui, &vehicle, t, false);
        });
        assert!(actions.is_empty());
    }
}
