//! Platform-neutral sidebar view for physical USB device passthrough.

use eframe::egui::{self, Align, AsIdSalt, Color32, Layout, RichText, Ui, UiBuilder};
use nac_usb::{BackendStatus, BridgeStatus, HostDevice, SecurityNotice, ShareState};

use super::{AttachedSummary, Feedback, Snapshot, UsbPassthrough};
use crate::ui::{ERROR_TEXT, Mark, optional_row};

/// Warning amber for security notices or devices whose host driver was forcefully replaced.
const WARN_TEXT: Color32 = Color32::from_rgb(240, 175, 70);

pub(super) fn show_sidebar(usb: &UsbPassthrough, ui: &mut Ui, machine_running: bool) {
    let snap = usb.snapshot();
    ui.horizontal(|ui| {
        ui.heading("USB");
        optional_row(ui, snap.busy.then_some(()), |ui, ()| ui.spinner());
        if snap.status != BackendStatus::Unsupported {
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                if ui.add_enabled(!snap.busy, egui::Button::new("Refresh").small()).clicked() {
                    usb.refresh();
                }
            });
        }
    });

    optional_row(ui, snap.feedback.as_ref(), |ui, feedback| match feedback {
        Feedback::Note(note) => ui.label(RichText::new(note).weak().small()),
        Feedback::Error(error) => ui.label(RichText::new(error).color(ERROR_TEXT).small()),
    });

    optional_row(ui, (!snap.attached.is_empty()).then_some(&snap.attached), |ui, attached| {
        for item in attached {
            row(ui, item.id, |ui| show_attached_row(usb, ui, item, snap.busy));
        }
    });

    // The backend's state replaces all of this at once.
    ui.scope(|ui| show_status(usb, ui, &snap, machine_running));
}

/// Draws the row of a device or an attachment under an id of its own: other rows coming and going
/// above it must not hand a click on its buttons to another one, and an attachment keeps its row
/// when its device comes back at another port.
fn row(ui: &mut Ui, of: impl AsIdSalt, add: impl FnOnce(&mut Ui)) {
    let id = ui.make_persistent_id(of);
    ui.scope_builder(UiBuilder::new().scope_id(id), add);
}

fn show_status(usb: &UsbPassthrough, ui: &mut Ui, snap: &Snapshot, machine_running: bool) {
    match &snap.status {
        BackendStatus::Unsupported => {
            ui.label(RichText::new("No USB backend on this platform yet.").weak());
        }
        BackendStatus::SetupRequired(setup) => {
            ui.label(RichText::new(&setup.message).weak().small());
            if ui.add_enabled(!snap.busy, egui::Button::new(&setup.button_label).small()).clicked()
            {
                usb.install();
            }
        }
        BackendStatus::Error(err) => {
            ui.label(RichText::new(err).color(ERROR_TEXT).small());
        }
        BackendStatus::Ready { devices, notice } => {
            optional_row(ui, notice.as_ref(), |ui, notice| {
                let sharing = !snap.attached.is_empty()
                    || devices.iter().any(|device| !matches!(device.share, ShareState::NotShared));
                show_security_notice(usb, ui, notice, snap.busy, sharing);
            });
            let available: Vec<_> =
                devices.iter().filter(|d| !snap.attached.iter().any(|a| a.is(d))).collect();
            if available.is_empty() {
                if snap.attached.is_empty() {
                    ui.weak(if snap.busy {
                        "Checking USB devices…"
                    } else {
                        "No physical USB devices found."
                    });
                }
                return;
            }
            egui::ScrollArea::vertical().id_salt("usb").max_height(140.0).show(ui, |ui| {
                for device in available {
                    row(ui, &device.id, |ui| {
                        show_available_row(usb, ui, device, machine_running, snap.busy);
                    });
                }
            });
        }
    }
}

fn show_security_notice(
    usb: &UsbPassthrough,
    ui: &mut Ui,
    notice: &SecurityNotice,
    busy: bool,
    sharing: bool,
) {
    let message = RichText::new(&notice.message).small();
    ui.label(if sharing { message.color(WARN_TEXT) } else { message.weak() });
    if ui.add_enabled(!busy, egui::Button::new(&notice.action_label).small()).clicked() {
        usb.resolve_notice();
    }
    ui.add_space(4.0);
}

fn show_attached_row(usb: &UsbPassthrough, ui: &mut Ui, item: &AttachedSummary, busy: bool) {
    // Place the right-aligned action button first so long device names never push it off the
    // sidebar edge.
    ui.horizontal(|ui| {
        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
            if ui.add_enabled(!busy, egui::Button::new("Detach").small()).clicked() {
                usb.detach(item.id);
            }
            ui.with_layout(Layout::left_to_right(Align::Center), |ui| {
                let mark = match item.status {
                    BridgeStatus::Attached => Mark::Done,
                    BridgeStatus::Connecting | BridgeStatus::Unplugged(_) => Mark::Info,
                    BridgeStatus::Detached(_) => Mark::Error,
                };
                mark.show(ui);
                ui.add(
                    egui::Label::new(RichText::new(&item.device.description).strong()).truncate(),
                )
                .on_hover_text(format!(
                    "{} [{}]",
                    item.device.vid_pid(),
                    item.device.id
                ));
            });
        });
    });
}

fn show_available_row(
    usb: &UsbPassthrough,
    ui: &mut Ui,
    device: &HostDevice,
    machine_running: bool,
    busy: bool,
) {
    let can_attach = machine_running && !busy;
    let driver_replaced = matches!(
        device.share,
        ShareState::Shared { driver_replaced: true }
            | ShareState::Attached { driver_replaced: true, .. }
    );
    let hover = if driver_replaced {
        format!(
            "{} [{}]\nHost driver was forcefully replaced; click Stop sharing to restore normal \
             host use.",
            device.vid_pid(),
            device.id
        )
    } else {
        format!("{} [{}]", device.vid_pid(), device.id)
    };

    ui.horizontal(|ui| {
        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
            match &device.share {
                ShareState::Shared { .. } => {
                    if ui
                    .add_enabled(!busy, egui::Button::new("Stop sharing").small())
                    .on_hover_text(
                        "Stop sharing this device for passthrough (prompts once for permission).",
                    )
                    .clicked()
                {
                    usb.unshare(&device.id);
                }
                    let disabled_hint = if !machine_running {
                        "Start the head unit to attach a USB device."
                    } else {
                        "USB operation in progress."
                    };
                    if ui
                        .add_enabled(can_attach, egui::Button::new("Attach").small())
                        .on_disabled_hover_text(disabled_hint)
                        .clicked()
                    {
                        usb.attach(device);
                    }
                }
                ShareState::NotShared => {
                    if ui
                    .add_enabled(!busy, egui::Button::new("Share").small())
                    .on_hover_text(
                        "Share this device once so it can be attached on demand (prompts once for \
                         permission; keeps working normally on this PC while detached).",
                    )
                    .clicked()
                {
                    usb.share(&device.id);
                }
                }
                ShareState::Attached { by, .. } => {
                    let text =
                        if by.is_empty() { "in use".into() } else { format!("in use ({by})") };
                    ui.label(RichText::new(text).weak().small());
                }
            }
            if driver_replaced {
                ui.label(RichText::new("driver replaced").color(WARN_TEXT).small()).on_hover_text(
                    "Host driver replaced; stop sharing to restore normal host use.",
                );
            }
            ui.with_layout(Layout::left_to_right(Align::Center), |ui| {
                ui.add(egui::Label::new(&device.description).truncate()).on_hover_text(hover);
            });
        });
    });
}
