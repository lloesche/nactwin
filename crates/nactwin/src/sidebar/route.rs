//! Unified Place / Start + optional Destination + Hamburg loop sidebar editor.

use std::sync::Arc;

use eframe::egui::{self, RichText, Ui};

use crate::bsi::Bsi;
use crate::location;
use crate::route::Route;
use crate::route::online::{DEFAULT_GEOCODE_URL, DEFAULT_ROUTE_URL, LookupOutcome, RouteLookup};
use crate::settings::{Place, UserSettings};
use crate::ui::{ERROR_TEXT, optional_row};

/// Completed route or start-place change emitted by the sidebar for [`crate::app::NactwinApp`].
#[derive(Clone, Debug)]
pub(crate) enum RouteCommand {
    /// Place the car at `place` and leave driving purely to the user.
    FreeDriving(Place),
    /// Place the car at the route's start immediately and follow it.
    Route(Arc<Route>),
    /// Let the autopilot drive the route from where the car is, or the user.
    Autopilot(bool),
}

/// Sidebar state for the unified Place / Start, optional Destination, and IP location lookup.
pub(crate) struct Editor {
    place_input: String,
    destination_input: String,
    /// What was in the two fields when they last chose where to drive.
    applied: (String, String),
    route_label: String,
    error: Option<String>,
    ip_lookup: location::Lookup,
    route_lookup: RouteLookup,
}

impl Editor {
    pub(crate) fn new(settings: &UserSettings) -> Self {
        let has_custom_place = settings.has_custom_place();
        let (geocode_url, route_url) = service_urls(settings);
        let place_input = if has_custom_place {
            settings.effective().place.format_input()
        } else {
            String::new()
        };
        Self {
            applied: (place_input.clone(), String::new()),
            place_input,
            destination_input: String::new(),
            route_label: if has_custom_place {
                "Free driving".into()
            } else {
                "Hamburg loop".into()
            },
            error: None,
            ip_lookup: location::Lookup::default(),
            route_lookup: RouteLookup::new(geocode_url, route_url),
        }
    }

    /// Renders the Place / Start, Destination, autopilot, Hamburg loop reset, and IP location
    /// controls.
    /// Returns `(settings_changed, immediate_route_command)`.
    pub(crate) fn show(
        &mut self,
        ui: &mut Ui,
        settings: &mut UserSettings,
        vehicle: &Bsi,
    ) -> (bool, Option<RouteCommand>) {
        let place_overridden = settings.overrides().place.is_some();
        let busy = self.ip_lookup.is_running() || self.route_lookup.is_running();
        let editable = !place_overridden && !busy;
        let place_hover = if place_overridden {
            "Overridden by --place for this run."
        } else if self.route_lookup.is_running() {
            "Looking up route…"
        } else if self.ip_lookup.is_running() {
            "Looking up your approximate location…"
        } else {
            "Address, place name, or lat, lon. Empty uses the Hamburg loop start."
        };
        ui.horizontal(|ui| {
            ui.label("Place / Start").on_hover_text(place_hover);
            if self.route_lookup.is_running() {
                ui.small("Looking up…");
            }
        });
        let mut submit = false;
        ui.horizontal(|ui| {
            let edit = ui
                .add_enabled(
                    editable,
                    egui::TextEdit::singleline(&mut self.place_input)
                        .desired_width(185.0)
                        .hint_text("Hamburg loop start (or address / lat, lon)"),
                )
                .on_hover_text(place_hover)
                .on_disabled_hover_text(place_hover);
            if edit.changed() {
                self.error = None;
            }
            if edit.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter)) {
                submit = true;
            }
        });
        let (geocode_url, route_url) = service_urls(settings);
        ui.horizontal(|ui| {
            let dest = ui
                .add_enabled(
                    editable,
                    egui::TextEdit::singleline(&mut self.destination_input)
                        .desired_width(145.0)
                        .hint_text("Destination (optional)"),
                )
                .on_hover_text(format!(
                    "Optional destination address or lat, lon. Leave empty to park at Start and \
                     drive freely. Press Enter to go there. Sends entered address text to \
                     {geocode_url} and start/destination coordinates to {route_url}."
                ))
                .on_disabled_hover_text(place_hover);
            if dest.changed() {
                self.error = None;
            }
            if dest.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter)) {
                submit = true;
            }
        });
        let mut changed = false;
        let mut command = None;
        let on = vehicle.autopilot();
        let refusal = if busy { Some(place_hover) } else { vehicle.autopilot_refusal() };
        let edited = self.edited() && editable;
        let label = if on { "Autopilot on" } else { "Autopilot off" };
        if ui
            .add_enabled(on || edited || refusal.is_none(), egui::Button::new(label).selected(on))
            .on_hover_text(
                "On: drives the route from where the car is. Off: you drive. While it is on, you \
                 can still use the pedals and the steering wheel, and P or N stops it.",
            )
            .on_disabled_hover_text(refusal.unwrap_or_default())
            .clicked()
        {
            // A new destination that wasn't confirmed with Enter is meant, too.
            if !on && edited {
                submit = true;
            } else {
                command = Some(RouteCommand::Autopilot(!on));
            }
        }
        if editable && submit {
            let (c, cmd) = self.submit(settings);
            changed |= c;
            command = cmd;
        }
        ui.horizontal(|ui| {
            ui.label(RichText::new(format!("Route: {}", self.route_label)).small().weak());
            if ui
                .add_enabled(editable, egui::Button::new("Hamburg loop"))
                .on_hover_text("Drive the default 70.5 km Hamburg loop from its start")
                .on_disabled_hover_text(place_hover)
                .clicked()
            {
                let (c, cmd) = self.reset_hamburg_loop(settings);
                changed |= c;
                command = Some(cmd);
            }
        });
        self.location_button(ui, editable);
        let city = settings.saved().place_city.as_ref().filter(|_| !place_overridden);
        optional_row(ui, city, |ui, city| ui.label(format!("≈ {city} (from IP)")));
        optional_row(ui, self.error.as_ref(), |ui, error| {
            ui.label(RichText::new(error).small().color(ERROR_TEXT));
        });
        (changed, command)
    }

    /// Polls both background lookups (IP location and address/route) in one pass; returns
    /// `(completed_command, settings_changed)`.
    pub(crate) fn poll(&mut self, settings: &mut UserSettings) -> (Option<RouteCommand>, bool) {
        let mut command = None;
        let mut changed = false;
        if let Some(result) = self.ip_lookup.poll() {
            match result {
                Ok(estimate) => {
                    self.route_label = format!("Free driving ({})", estimate.city);
                    command = Some(RouteCommand::FreeDriving(estimate.place));
                    changed |=
                        self.update_place(settings, Some(estimate.place), Some(estimate.city));
                    self.destination_input.clear();
                    self.apply_fields();
                }
                Err(message) => {
                    log::warn!("{message}");
                    self.error = Some(message.into());
                }
            }
        }
        if let Some(result) = self.route_lookup.poll() {
            match result {
                Ok(LookupOutcome::PlaceOnly { label, place }) => {
                    self.error = None;
                    self.route_label = format!("Free driving ({label})");
                    changed |= settings.set_place(Some(place), None);
                    command = Some(RouteCommand::FreeDriving(place));
                    self.apply_fields();
                }
                Ok(LookupOutcome::Route { label, route, start }) => {
                    self.error = None;
                    self.route_label = label;
                    changed |= settings.set_place(Some(start), None);
                    command = Some(RouteCommand::Route(route));
                    self.apply_fields();
                }
                Err(err) => {
                    // On error, the car stays where it is and keeps its old route.
                    self.error = Some(err.to_string());
                }
            }
        }
        (command, changed)
    }

    fn location_button(&mut self, ui: &mut Ui, editable: bool) {
        if self.ip_lookup.is_running() {
            ui.label("Looking up your approximate location…");
        } else if ui
            .add_enabled(editable, egui::Button::new("Use my IP-based location"))
            .on_hover_text("Asks ipwho.is for your approximate location from your IP address.")
            .clicked()
        {
            self.error = None;
            if let Err(message) = self.ip_lookup.start() {
                self.error = Some(message.into());
            }
        }
    }

    /// Whether the fields name another place or destination than the last one chosen.
    fn edited(&self) -> bool {
        self.place_input.trim() != self.applied.0 || self.destination_input.trim() != self.applied.1
    }

    fn apply_fields(&mut self) {
        self.applied = (self.place_input.trim().into(), self.destination_input.trim().into());
    }

    fn submit(&mut self, settings: &mut UserSettings) -> (bool, Option<RouteCommand>) {
        self.error = None;

        let start = self.place_input.trim().to_owned();
        let dest = self.destination_input.trim().to_owned();
        if dest.is_empty() {
            if start.is_empty() {
                let (changed, cmd) = self.reset_hamburg_loop(settings);
                return (changed, Some(cmd));
            }
            if let Ok(place) = Place::parse_input(&start) {
                self.route_label = "Free driving".into();
                let changed = self.update_place(settings, Some(place), None);
                self.apply_fields();
                return (changed, Some(RouteCommand::FreeDriving(place)));
            }
            self.route_lookup.start_place(start);
            return (false, None);
        }
        let start_query = if start.is_empty() {
            let start_fix = Route::hamburg_loop().start_fix();
            format!("{}, {}", start_fix.latitude, start_fix.longitude)
        } else {
            start
        };
        self.route_lookup.start_route(start_query, dest);
        (false, None)
    }

    fn reset_hamburg_loop(&mut self, settings: &mut UserSettings) -> (bool, RouteCommand) {
        self.destination_input.clear();
        self.error = None;
        self.route_label = "Hamburg loop".into();
        self.place_input.clear();
        self.apply_fields();
        (settings.set_place(None, None), RouteCommand::Route(Route::hamburg_loop()))
    }

    fn update_place(
        &mut self,
        settings: &mut UserSettings,
        place: Option<Place>,
        city: Option<String>,
    ) -> bool {
        self.error = None;
        let changed = settings.set_place(place, city);
        self.place_input = settings.effective().place.format_input();
        changed
    }
}

fn service_urls(settings: &UserSettings) -> (&str, &str) {
    let saved = settings.saved();
    (
        saved.geocode_url.as_deref().unwrap_or(DEFAULT_GEOCODE_URL),
        saved.route_url.as_deref().unwrap_or(DEFAULT_ROUTE_URL),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_failed_lookup_keeps_the_saved_position_city_and_edit_buffer() {
        let mut settings = UserSettings::default();
        let place = Place::new(48.1, 11.6, 0.0).unwrap();
        settings.set_place(Some(place), Some("Munich".into()));
        let mut editor = Editor::new(&settings);
        editor.place_input = "48.15,".into();
        editor.error = Some("Invalid location response.".into());
        assert_eq!(settings.saved().place_city.as_deref(), Some("Munich"));
        assert_eq!(settings.effective().place, place);
        assert_eq!(editor.place_input, "48.15,");
        assert!(editor.error.is_some());
    }

    #[test]
    fn the_fields_count_as_edited_until_they_chose_a_place() {
        let mut settings = UserSettings::default();
        let mut editor = Editor::new(&settings);
        assert!(!editor.edited());
        editor.place_input = "x".into();
        assert!(editor.edited());
        editor.place_input = " ".into();
        assert!(!editor.edited(), "typed and deleted");
        editor.place_input = "48.1, 11.6".into();
        assert!(matches!(editor.submit(&mut settings).1, Some(RouteCommand::FreeDriving(_))));
        assert!(!editor.edited());
        editor.destination_input = "Berlin".into();
        editor.error = Some("No route.".into());
        assert!(editor.edited(), "a failed lookup chose nothing");
        editor.reset_hamburg_loop(&mut settings);
        assert!(!editor.edited());
    }

    #[test]
    fn showing_the_location_button_does_not_start_a_request() {
        let settings = UserSettings::default();
        let mut editor = Editor::new(&settings);
        let ctx = egui::Context::default();
        for _ in 0..2 {
            let _ = crate::ui::test_frame(&ctx, Default::default(), |ui| {
                editor.location_button(ui, true);
            });
            assert!(!editor.ip_lookup.is_running());
        }
    }
}
