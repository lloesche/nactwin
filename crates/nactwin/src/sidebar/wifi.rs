//! Sidebar controls for the emulated CSR9300 chip's single virtual Wi-Fi network.

use eframe::egui::{self, RichText, Ui};
use nac_csr::wifi::network::{
    DEFAULT_SSID, Network, NetworkError, Security, validate_passphrase, validate_ssid,
};

use crate::ui::{ERROR_TEXT, optional_row};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum SecurityMode {
    Open,
    Wpa2,
}

impl SecurityMode {
    fn of(security: &Security) -> Self {
        match security {
            Security::Open => Self::Open,
            Security::Wpa2 { .. } => Self::Wpa2,
        }
    }
}

/// Borrowed view of the sidebar's editable draft fields.
#[derive(Clone, Copy)]
struct Draft<'a> {
    ssid: &'a str,
    mode: SecurityMode,
    passphrase: &'a str,
}

impl Draft<'_> {
    fn validate(&self) -> Result<(), NetworkError> {
        validate_ssid(self.ssid)?;
        if self.mode == SecurityMode::Wpa2 {
            validate_passphrase(self.passphrase)?;
        }
        Ok(())
    }

    fn is_dirty(&self, saved: &Network) -> bool {
        if self.ssid != saved.ssid {
            return true;
        }
        match (self.mode, &saved.security) {
            (SecurityMode::Open, Security::Open) => false,
            (SecurityMode::Wpa2, Security::Wpa2 { passphrase }) => self.passphrase != passphrase,
            _ => true,
        }
    }

    fn to_network(self, enabled: bool) -> Network {
        let security = match self.mode {
            SecurityMode::Open => Security::Open,
            SecurityMode::Wpa2 => Security::Wpa2 { passphrase: self.passphrase.to_string() },
        };
        Network { enabled, ssid: self.ssid.to_string(), security }
    }
}

/// User actions captured from one frame of the Wi-Fi sidebar controls.
#[derive(Clone, Copy, Debug, Default)]
struct Interaction {
    enabled: bool,
    toggled: bool,
    security_changed: bool,
    submitted: bool,
    apply_clicked: bool,
}

/// Pure commit decision for one frame of sidebar input.
///
/// Never emits an invalid [`Network`]. If the AP is currently active and the user switches into an
/// invalid draft (for example Open -> WPA2 before typing a passphrase), disables the AP live while
/// keeping the last valid persisted parameters.
fn decide_commit(draft: Draft<'_>, saved: &Network, interaction: Interaction) -> Option<Network> {
    match draft.validate() {
        Err(_) => {
            if (interaction.toggled || interaction.security_changed) && saved.enabled {
                Some(Network { enabled: false, ..saved.clone() })
            } else {
                None
            }
        }
        Ok(()) if interaction.toggled => Some(draft.to_network(interaction.enabled)),
        Ok(())
            if draft.is_dirty(saved)
                && (interaction.security_changed
                    || interaction.submitted
                    || interaction.apply_clicked) =>
        {
            Some(draft.to_network(interaction.enabled))
        }
        Ok(()) => None,
    }
}

/// Sidebar editor state for the single emulated Wi-Fi access point.
pub(crate) struct Editor {
    last_saved: Network,
    ssid: String,
    mode: SecurityMode,
    passphrase: String,
    show_passphrase: bool,
}

impl Editor {
    pub(crate) fn new(saved: &Network) -> Self {
        Self {
            last_saved: saved.clone(),
            ssid: saved.ssid.clone(),
            mode: SecurityMode::of(&saved.security),
            passphrase: saved_passphrase(&saved.security).to_string(),
            show_passphrase: false,
        }
    }

    /// Renders the Wi-Fi network controls inside a compact collapsible section under Settings.
    ///
    /// Returns `Some(updated)` whenever the user commits a live change (toggling In range,
    /// switching Open/WPA2, pressing Enter in a text field, or clicking Apply). Hidden when
    /// attached to an external machine whose local CSR chip is not managed by this app.
    pub(crate) fn show(&mut self, ui: &mut Ui, saved: &Network, attached: bool) -> Option<Network> {
        if attached {
            return None;
        }
        // Resync draft fields if `settings.json` changed externally (e.g. Overwrite settings.json).
        if self.last_saved != *saved {
            self.last_saved = saved.clone();
            self.ssid = saved.ssid.clone();
            self.mode = SecurityMode::of(&saved.security);
            self.passphrase = saved_passphrase(&saved.security).to_string();
        }
        let mut commit: Option<Network> = None;
        let header = if saved.enabled {
            format!("Wi-Fi network ({})", saved.ssid)
        } else {
            "Wi-Fi network".into()
        };
        egui::CollapsingHeader::new(header)
            .id_salt("wifi_network")
            .default_open(saved.enabled)
            .show(ui, |ui| {
                commit = self.show_body(ui, saved);
            });
        // Remember our own commits so keeping an in-progress draft (e.g. disabling an active
        // Open AP while the user finishes entering a WPA2 passphrase) isn't treated as an
        // external `settings.json` change on the next frame.
        if let Some(updated) = &commit {
            self.last_saved = updated.clone();
        }
        commit
    }

    fn draft(&self) -> Draft<'_> {
        Draft { ssid: &self.ssid, mode: self.mode, passphrase: &self.passphrase }
    }

    fn show_body(&mut self, ui: &mut Ui, saved: &Network) -> Option<Network> {
        let mut interaction = Interaction { enabled: saved.enabled, ..Interaction::default() };

        let valid_before = self.draft().validate().is_ok();
        let toggle = ui
            .add_enabled(
                interaction.enabled || valid_before,
                egui::Checkbox::new(&mut interaction.enabled, "In range"),
            )
            .on_hover_text(
                "Emulate a single 2.4 GHz Wi-Fi access point for the unit's Wi-Fi client \
                 (off by default). Switching off while connected drops carrier immediately \
                 for dropout testing. Applies live.",
            )
            .on_disabled_hover_text("Enter a valid SSID and WPA2 passphrase before enabling.");
        if toggle.changed() {
            interaction.toggled = true;
        }

        ui.horizontal(|ui| {
            ui.label("SSID");
            let response = ui.add(
                egui::TextEdit::singleline(&mut self.ssid)
                    .desired_width(140.0)
                    .hint_text(DEFAULT_SSID),
            );
            if response.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter)) {
                interaction.submitted = true;
            }
        });

        ui.horizontal(|ui| {
            ui.label("Security");
            if ui.radio_value(&mut self.mode, SecurityMode::Open, "Open").clicked()
                || ui.radio_value(&mut self.mode, SecurityMode::Wpa2, "WPA2").clicked()
            {
                interaction.security_changed = true;
            }
        });

        optional_row(ui, (self.mode == SecurityMode::Wpa2).then_some(()), |ui, ()| {
            ui.horizontal(|ui| {
                ui.label("Passphrase");
                let response = ui.add(
                    egui::TextEdit::singleline(&mut self.passphrase)
                        .password(!self.show_passphrase)
                        .desired_width(110.0)
                        .hint_text("8–63 ASCII chars"),
                );
                if response.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter)) {
                    interaction.submitted = true;
                }
                let label = if self.show_passphrase { "Hide" } else { "Show" };
                if ui.button(label).clicked() {
                    self.show_passphrase = !self.show_passphrase;
                }
            });
        });

        let draft = self.draft();
        let validation = draft.validate();
        interaction.apply_clicked = ui
            .add_enabled(draft.is_dirty(saved) && validation.is_ok(), egui::Button::new("Apply"))
            .on_hover_text("Apply SSID and security changes live and save to settings.json")
            .clicked();

        optional_row(ui, validation.err(), |ui, err| {
            ui.label(RichText::new(err.to_string()).small().color(ERROR_TEXT));
        });
        decide_commit(draft, saved, interaction)
    }
}

fn saved_passphrase(security: &Security) -> &str {
    match security {
        Security::Open => "",
        Security::Wpa2 { passphrase } => passphrase,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn toggling_open_network_commits_immediately() {
        let saved = Network::default();
        let draft = Draft { ssid: DEFAULT_SSID, mode: SecurityMode::Open, passphrase: "" };
        let on = decide_commit(
            draft,
            &saved,
            Interaction { enabled: true, toggled: true, ..Interaction::default() },
        )
        .expect("enabling commits");
        assert!(on.enabled);
        assert_eq!(on.security, Security::Open);

        let off = decide_commit(
            draft,
            &on,
            Interaction { enabled: false, toggled: true, ..Interaction::default() },
        )
        .expect("disabling commits");
        assert!(!off.enabled);
    }

    #[test]
    fn switching_active_open_to_invalid_wpa2_turns_ap_off_without_persisting_invalid_draft() {
        let saved = Network { enabled: true, ..Network::default() };
        let invalid_wpa2 = Draft { ssid: DEFAULT_SSID, mode: SecurityMode::Wpa2, passphrase: "" };

        let commit = decide_commit(
            invalid_wpa2,
            &saved,
            Interaction { enabled: true, security_changed: true, ..Interaction::default() },
        )
        .expect("disables active AP");
        assert!(!commit.enabled);
        assert_eq!(commit.security, Security::Open, "must keep last valid security");

        // While already disabled, typing or clicking Show/Hide commits nothing.
        assert!(
            decide_commit(
                invalid_wpa2,
                &commit,
                Interaction { enabled: false, ..Interaction::default() },
            )
            .is_none()
        );
    }

    #[test]
    fn text_edits_commit_only_on_enter_or_apply_and_open_drops_passphrase() {
        let saved = Network::default();
        let valid_wpa2 =
            Draft { ssid: "Garage", mode: SecurityMode::Wpa2, passphrase: "correcthorse" };

        // Idle frame (e.g. clicking Show/Hide or typing without Enter/Apply) must not commit.
        assert!(decide_commit(valid_wpa2, &saved, Interaction::default()).is_none());

        // Clicking Apply commits the validated WPA2 network.
        let applied = decide_commit(
            valid_wpa2,
            &saved,
            Interaction { enabled: false, apply_clicked: true, ..Interaction::default() },
        )
        .expect("Apply commits");
        assert_eq!(applied.ssid, "Garage");
        assert_eq!(applied.security, Security::Wpa2 { passphrase: "correcthorse".into() });

        // Pressing Enter commits SSID changes too.
        let renamed =
            Draft { ssid: "Workshop", mode: SecurityMode::Wpa2, passphrase: "correcthorse" };
        let submitted = decide_commit(
            renamed,
            &applied,
            Interaction { enabled: false, submitted: true, ..Interaction::default() },
        )
        .expect("Enter commits");
        assert_eq!(submitted.ssid, "Workshop");

        // Switching back to Open drops the passphrase cleanly.
        let back_open =
            Draft { ssid: "Workshop", mode: SecurityMode::Open, passphrase: "correcthorse" };
        let open = decide_commit(
            back_open,
            &submitted,
            Interaction { enabled: false, security_changed: true, ..Interaction::default() },
        )
        .expect("switching to Open commits");
        assert_eq!(open.security, Security::Open);
    }
}
