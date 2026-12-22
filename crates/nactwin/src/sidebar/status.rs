//! Head-unit status summary shown at the top of the sidebar: current phase, display connection,
//! VUC lifecycle state, and installed/pending firmware media lines.

use std::net::SocketAddr;

use eframe::egui::{self, RichText, Ui};
use nac_vuc::sys::{AppMode, Popup};

use crate::bsi::Bsi;
use crate::firmware::FileKind;
use crate::installed::Plan;
use crate::machine;
use crate::net::Status;
use crate::session::{Phase, Session};
use crate::ui::{ChipState, Mark, chip_state, optional_row};
use crate::vuc::VucStatus;

/// Snapshot of the VNC display connection, for describing a running head unit in the sidebar.
pub(crate) struct DisplayInfo {
    pub addr: SocketAddr,
    pub status: Status,
    pub has_picture: bool,
}

/// The head unit's state in words: a title, details, and progress.
#[derive(Default)]
pub(super) struct UnitStatus {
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
    pub(super) fn show(&self, ui: &mut Ui) {
        ui.horizontal(|ui| {
            if self.busy {
                ui.spinner();
            }
            ui.add(egui::Label::new(RichText::new(&self.title).strong()).wrap());
        });
        optional_row(ui, self.progress, |ui, fraction| {
            ui.add(egui::ProgressBar::new(fraction).show_percentage());
        });
        optional_row(ui, (!self.lines.is_empty()).then_some(&self.lines), |ui, lines| {
            for StatusLine { text, mark } in lines {
                ui.horizontal_wrapped(|ui| {
                    mark.show(ui);
                    ui.label(text);
                });
            }
        });
    }
}

/// What a unit that isn't running waits for.
pub(crate) fn idle_title(session: &Session, ignition: bool) -> &'static str {
    match (session.plan(), ignition) {
        (Plan::NoFirmware, true) => {
            "Ignition on. Head unit off. Drop a firmware update onto the window."
        }
        (Plan::NoFirmware, false) => "Off: drop a firmware update onto the window",
        (Plan::PackagesNeeded(_), _) => {
            "The prepared firmware is gone: drop its update package again"
        }
        (Plan::Boot { .. }, true) => "On",
        (Plan::Boot { .. }, false) => "Off: press the brake and START to power it on",
    }
}

/// The head unit's state in words, for the sidebar.
pub(super) fn unit_status(
    session: &Session,
    vehicle: &Bsi,
    attached: bool,
    display: Option<DisplayInfo>,
    vuc_status: VucStatus,
) -> UnitStatus {
    let ignition = vehicle.can().is_ignition_on();
    let power_save = vehicle.can().electrical_network.is_economy();
    let restart = || {
        line(
            "Press START/STOP, then the brake and START/STOP, to start it again".into(),
            Mark::Info,
        )
    };
    let mut status = UnitStatus::default();
    match session.phase() {
        _ if session.is_inspecting() => {
            status.title = "Reading files…".into();
            status.busy = true;
        }
        Phase::Collecting if attached => {
            display_status(display, vuc_status, power_save, &mut status)
        }
        Phase::Failed { error } => {
            status.title = "Could not start the head unit".into();
            status.lines = vec![line(error.clone(), Mark::Error)];
            status.lines.extend(ignition.then(restart));
            status.lines.extend(media_lines(session));
        }
        _ if !vehicle.battery_connected() => {
            status.title = "Battery disconnected".into();
            status.busy = session.has_machine_work();
            status.lines.push(line(
                "Click Reconnect battery in Vehicle to restore power.".into(),
                Mark::Missing,
            ));
            status.lines.extend(media_lines(session));
        }
        Phase::Collecting => {
            status.title = idle_title(session, ignition).into();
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
    }
    if let Some(notice) = session.notices().last().filter(|n| n.is_error) {
        status.lines.push(line(notice.text.clone(), Mark::Error));
    }
    status
}

fn stage_title(stage: machine::Stage) -> String {
    let mut title = stage.label().to_owned();
    if let Some(first) = title.get_mut(..1) {
        first.make_ascii_uppercase();
    }
    title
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
            ChipState::Installed(_) | ChipState::Given => {}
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
                "Power save is on. Press the brake and START/STOP to wake the touchscreen."
            } else {
                "Press the volume knob, or the brake and START/STOP, to wake the touchscreen."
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

fn line(text: String, mark: Mark) -> StatusLine {
    StatusLine { text, mark }
}

#[cfg(test)]
mod tests {
    use super::*;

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
