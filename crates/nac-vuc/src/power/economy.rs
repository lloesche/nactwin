//! Energy Economy Mode pop-up handling while the head unit is in `UserOn`.
//!
//! When `ETAT_RESEAU_ELEC` enters economy mode, the VUC waits up to 30 s for `c1 0f 01`
//! (HMI ready), displays `MODE_ECO` (`01 0b 81`) for 7 s, closes it (`01 0b 01`), and asks
//! the SoC to enter `VisualOff`. Clearing economy mode cancels the wait or closes the pop-up.

use std::time::{Duration, Instant};

use crate::sys::Popup;

use super::PowerOutput;

/// Wait for `c1 0f 01` (HMI ready) before showing `MODE_ECO`.
pub const ECO_HMI_WAIT_TIMEOUT: Duration = Duration::from_secs(30);
/// Display duration of an `01 0b` system pop-up.
pub const POPUP_DURATION: Duration = Duration::from_secs(7);

/// Economy-mode sub-state while in `Phase::UserOn`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Economy {
    /// Not running economy handling.
    #[default]
    Inactive,
    /// Waiting up to 30 s for `c1 0f 01` before displaying `MODE_ECO`.
    WaitingHmi { deadline: Instant },
    /// `MODE_ECO` pop-up is currently open for 7 s.
    ShowingPopup { deadline: Instant },
}

impl Economy {
    /// Starts economy handling: opens `MODE_ECO` immediately if `hmi_ready`, or waits up to 30 s.
    pub(super) fn begin(&mut self, hmi_ready: bool, now: Instant, out: &mut Vec<PowerOutput>) {
        if *self != Self::Inactive {
            return;
        }
        if hmi_ready {
            self.open_popup(now, out);
        } else {
            *self = Self::WaitingHmi { deadline: now + ECO_HMI_WAIT_TIMEOUT };
        }
    }

    /// Opens `MODE_ECO` immediately if economy handling was waiting on `c1 0f 01`.
    pub(super) fn on_hmi_ready(&mut self, now: Instant, out: &mut Vec<PowerOutput>) {
        if matches!(self, Self::WaitingHmi { .. }) {
            self.open_popup(now, out);
        }
    }

    /// Cancels economy handling and closes `MODE_ECO` if it is currently shown.
    pub(super) fn cancel(&mut self, out: &mut Vec<PowerOutput>) {
        if matches!(self, Self::ShowingPopup { .. }) {
            out.push(PowerOutput::Popup { popup: Popup::ModeEco, open: false });
        }
        *self = Self::Inactive;
    }

    /// Advances economy timers at `now`; returns `true` when `MODE_ECO` closes and the caller
    /// should enter `VisualOff`.
    pub(super) fn tick(&mut self, now: Instant, out: &mut Vec<PowerOutput>) -> bool {
        match *self {
            Self::WaitingHmi { deadline } if now >= deadline => {
                self.open_popup(now, out);
                false
            }
            Self::ShowingPopup { deadline } if now >= deadline => {
                *self = Self::Inactive;
                out.push(PowerOutput::Popup { popup: Popup::ModeEco, open: false });
                true
            }
            _ => false,
        }
    }

    /// Active system pop-up, if `MODE_ECO` is currently open.
    pub const fn active_popup(self) -> Option<Popup> {
        match self {
            Self::ShowingPopup { .. } => Some(Popup::ModeEco),
            Self::Inactive | Self::WaitingHmi { .. } => None,
        }
    }

    /// Next timer deadline, if any.
    pub const fn deadline(self) -> Option<Instant> {
        match self {
            Self::Inactive => None,
            Self::WaitingHmi { deadline } | Self::ShowingPopup { deadline } => Some(deadline),
        }
    }

    fn open_popup(&mut self, now: Instant, out: &mut Vec<PowerOutput>) {
        *self = Self::ShowingPopup { deadline: now + POPUP_DURATION };
        out.push(PowerOutput::Popup { popup: Popup::ModeEco, open: true });
    }
}
