//! Shared UI palette and small status widgets used by both the window status bar (`app`) and
//! the `sidebar`.

use eframe::egui::{self, Color32, Ui};

use crate::firmware::{FileKind, MediaFile, MediaSet};
use crate::installed;

/// Colours of the app's own text (the cockpit's come from its artwork).
pub(crate) const GOOD: Color32 = Color32::from_rgb(70, 200, 90);
pub(crate) const ERROR_TEXT: Color32 = Color32::from_rgb(240, 120, 100);
pub(crate) const MUTED: Color32 = Color32::from_gray(120);

/// Where a file of one kind stands on the head unit.
pub(crate) enum ChipState<'a> {
    Absent,
    Installed(&'a MediaFile),
    /// Dropped, and not what is installed: installed at the next start.
    Pending(&'a MediaFile),
    /// A key: given for preparing packages, never installed.
    Given(&'a MediaFile),
}

pub(crate) fn chip_state<'a>(
    installed: &'a MediaSet,
    dropped: &'a MediaSet,
    kind: FileKind,
) -> ChipState<'a> {
    match (dropped.get(kind), installed.get(kind)) {
        (Some(key), _) if kind == FileKind::Key => ChipState::Given(key),
        (Some(file), _) if installed::is_update(installed, file) => ChipState::Pending(file),
        (_, Some(file)) => ChipState::Installed(file),
        _ => ChipState::Absent,
    }
}

/// Enlarges the laptop's serial console over the cockpit, and back; `available` while there is
/// a console.
pub(crate) fn console_toggle(ui: &mut Ui, enlarged: &mut bool, available: bool) {
    let toggle = ui.add_enabled(available, egui::Button::selectable(*enlarged, "Serial console"));
    if toggle
        .on_hover_text(
            "The head unit's debug UART (ttymxc0), as over a serial cable: enlarge the laptop's \
             terminal over the cockpit",
        )
        .clicked()
    {
        *enlarged = !*enlarged;
    }
}
