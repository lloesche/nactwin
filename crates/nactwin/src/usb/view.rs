//! Platform-neutral sidebar view for physical USB device passthrough.

use eframe::egui::{self, Align, AsIdSalt, Color32, Layout, RichText, Ui, UiBuilder};
use nac_usb::{BackendStatus, BridgeStatus, DeviceSetup, HostDevice, SecurityNotice, ShareState};

use super::{AttachedSummary, Feedback, Snapshot, UsbPassthrough};
use crate::ui::{ERROR_TEXT, Mark, optional_row};

/// Warning amber for security notices, what the user has to do, why a device isn't attached yet, or
/// devices whose host driver was forcefully replaced.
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
            row(ui, item.id, |ui| {
                show_attached_row(usb, ui, item);
                optional_row(ui, item.hint.as_ref(), |ui, hint| {
                    ui.label(RichText::new(hint).color(WARN_TEXT).small())
                });
            });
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
        BackendStatus::SetupRequired { action, devices } => {
            ui.label(RichText::new(&action.message).weak().small());
            if ui.add_enabled(!snap.busy, egui::Button::new(&action.button_label).small()).clicked()
            {
                usb.install();
            }
            show_available(usb, ui, devices, snap, machine_running);
        }
        BackendStatus::Error { message, devices } => {
            ui.label(RichText::new(message).color(ERROR_TEXT).small());
            show_available(usb, ui, devices, snap, machine_running);
        }
        BackendStatus::Ready { devices, notice } => {
            optional_row(ui, notice.as_ref(), |ui, notice| {
                let sharing = !snap.attached.is_empty()
                    || devices.iter().any(|device| device.share.is_shared());
                show_security_notice(usb, ui, notice, snap.busy, sharing);
            });
            let has_any = show_available(usb, ui, devices, snap, machine_running);
            if !has_any && snap.attached.is_empty() {
                ui.weak(if snap.busy {
                    "Checking USB devices…"
                } else {
                    "No physical USB devices found."
                });
            }
        }
    }
}

/// The rows of the devices that aren't attached; whether there are any.
fn show_available(
    usb: &UsbPassthrough,
    ui: &mut Ui,
    devices: &[HostDevice],
    snap: &Snapshot,
    machine_running: bool,
) -> bool {
    let available: Vec<_> =
        devices.iter().filter(|d| !snap.attached.iter().any(|a| a.is(d))).collect();
    if available.is_empty() {
        return false;
    }
    egui::ScrollArea::vertical().id_salt("usb").max_height(140.0).show(ui, |ui| {
        for device in available {
            row(ui, &device.id, |ui| {
                show_available_row(usb, ui, device, machine_running, snap.busy);
                optional_row(ui, device.setup.as_ref(), |ui, setup| {
                    show_device_setup(usb, ui, &device.id, setup, snap.busy);
                });
            });
        }
    });
    true
}

/// What a device's setup changes, or its undoing, and the button that starts it.
fn show_device_setup(usb: &UsbPassthrough, ui: &mut Ui, id: &str, setup: &DeviceSetup, busy: bool) {
    let (DeviceSetup::Offered(action) | DeviceSetup::Done(action)) = setup;
    ui.label(RichText::new(&action.message).weak().small());
    let button = egui::Button::new(&action.button_label).small();
    let hint = "Prompts once for permission. The device disconnects a few times.";
    if ui.add_enabled(!busy, button).on_hover_text(hint).clicked() {
        match setup {
            DeviceSetup::Offered(_) => usb.set_up(id),
            DeviceSetup::Done(_) => usb.undo_setup(id),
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

fn show_attached_row(usb: &UsbPassthrough, ui: &mut Ui, item: &AttachedSummary) {
    // Place the right-aligned action button first so long device names never push it off the
    // sidebar edge.
    ui.horizontal(|ui| {
        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
            // Also while something else is going on: it is never lost.
            if ui.small_button("Detach").clicked() {
                usb.detach(item.id);
            }
            ui.with_layout(Layout::left_to_right(Align::Center), |ui| {
                let mark = match item.status {
                    BridgeStatus::Attached => Mark::Done,
                    BridgeStatus::Connecting
                    | BridgeStatus::WaitingForUser(_)
                    | BridgeStatus::Unplugged(_)
                    | BridgeStatus::Interrupted(_) => Mark::Info,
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
                ShareState::NotApplicable => {}
                ShareState::NotShared => {
                    let hint = "Share this device once so it can be attached on demand (prompts \
                                once for permission; keeps working normally on this PC while \
                                detached).";
                    let button = egui::Button::new("Share").small();
                    if ui.add_enabled(!busy, button).on_hover_text(hint).clicked() {
                        usb.share(&device.id);
                    }
                }
                ShareState::Shared { .. } => {
                    let hint = "Stop sharing this device for passthrough (prompts once for \
                                permission).";
                    let button = egui::Button::new("Stop sharing").small();
                    if ui.add_enabled(!busy, button).on_hover_text(hint).clicked() {
                        usb.unshare(&device.id);
                    }
                }
                ShareState::Attached { by, .. } => {
                    let text =
                        if by.is_empty() { "in use".into() } else { format!("in use ({by})") };
                    ui.label(RichText::new(text).weak().small());
                }
            }
            if device.can_attach {
                let hint = if !machine_running {
                    "Start the head unit to attach a USB device."
                } else {
                    "USB operation in progress."
                };
                let button = egui::Button::new("Attach").small();
                let button = ui.add_enabled(machine_running && !busy, button);
                if button.on_disabled_hover_text(hint).clicked() {
                    usb.attach(device);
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
