//! Renders the 12-inch panoramic instrument cluster's live lettering and head-unit overlays:
//!
//! - Ten `recipes.type` lettering fields anchored to `cluster-motion.json`'s `fields[*].inkBox`
//!   with horizontal growth bounds from `assets/fonts/Cluster-layout.json` (preserving crisp
//!   vector outlines when a reading equals its sample, otherwise pure-white text using
//!   `Cluster260-Regular.ttf` for figures/gear and `Questrial-Regular.ttf` for labels):
//!   - Car-owned readings from [`nac_vuc::can::Vehicle`]: outside temperature, speed scale
//!     (`20`/`10`/`0` around the current speed), gear, speed, trip and odometer.
//!   - CAN readings from [`nac_cluster::Cluster`]: active audio / radio / media /
//!     phone / projection source (`0x328`) and the BSI clock (`0x276`).
//! - Left fixed-instruments pane: circular road speed-limit sign (`0x1e9`, only when authorized).
//! - Right configurable pane ([`guidance`]): CAN turn-by-turn navigation guidance (on by default
//!   when no live LVDS2 picture is shown; disable with `--no-cluster-guidance`).
//!
//! This module (with [`guidance`]) is the single home for cluster display text formatting.
//! Placeholder strings (`Calculating...`, `[TA]`, `(MUTE)`, `ETA`, `...`, `Call`, `#n`) are
//! emulator wording rather than verified cluster strings (see `docs/cluster.md`). Nothing is
//! drawn for any head-unit field the firmware has not transmitted or has cleared.

mod acc;
mod dials;
mod guidance;
pub(super) mod labels;
mod regulation;

pub(super) use self::acc::{AccOverlayText, draw_acc_overlay};
use self::dials::{AnzeigenGeometry, FuelGeometry, check_dials_artwork};
pub(super) use self::dials::{draw_anzeigen, draw_fuel, draw_personal_widget, draw_speed_strip};
pub(super) use self::regulation::draw_regulation;

use std::ops::Range;

use eframe::egui::{
    Color32, CornerRadius, Painter, Pos2, Rect, Shape, Stroke, StrokeKind, pos2, vec2,
};
use nac_cluster::{
    AudioSource, Cluster, MediaInfo, MediaKind, PhoneCall, ProjectionInfo, ProjectionKind,
    RadioBand, RadioInfo,
};
use nac_vuc::can::{Gear, Vehicle as CarState};

use super::SpriteKey;
use super::art::Artwork;
use super::cluster_fonts::{ClusterLayout, ClusterText, FaceKey, FieldId, cluster_layout};
use super::fit::Fit;
use super::motion::ReadingGroup;
use super::raster::Sprites;
use super::theme::ClusterPalette;
use super::upper::UpperContext;

/// Palette lifted from the cluster's artwork (`assets/cockpit/cockpit.json`).
const ICE: Color32 = Color32::from_rgb(0xd4, 0xf8, 0xff);
const PHONE_GREEN: Color32 = Color32::from_rgb(0x52, 0xe8, 0x8a);
const SPEED_SIGN_RING: Color32 = Color32::from_rgb(0xff, 0x35, 0x3e);
const SPEED_SIGN_TEXT: Color32 = Color32::from_rgb(0x16, 0x26, 0x47);
const DEFAULT_SPEED_LIMIT_STROKE: f32 = 5.0;

/// Which vector paths from `cl-radio` to draw beside a broadcast radio station label.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(super) enum RadioArtwork {
    /// AM or DAB broadcast tuner: antenna waves only (`cl-radio[0..1]`, no `FM` letters).
    Antenna,
    /// FM broadcast tuner: antenna waves and `FM` emblem (`cl-radio[0..prefix]`).
    Fm,
}

impl RadioArtwork {
    /// Selects the vector emblem matching a broadcast tuner band.
    fn from_radio(radio: &RadioInfo) -> Self {
        if radio.band == RadioBand::Fm { RadioArtwork::Fm } else { RadioArtwork::Antenna }
    }

    /// Returns the `cl-radio` path slice to rasterise for this radio emblem.
    fn paths(self, layout: &ClusterLayout) -> Range<usize> {
        let prefix = layout.radio_icon_prefix();
        match self {
            // Path 0 of `cl-radio` is the antenna waves emblem; paths 1..prefix are "FM".
            RadioArtwork::Antenna => 0..prefix.min(1),
            RadioArtwork::Fm => 0..prefix,
        }
    }
}

/// Scene-space slots and recipe geometry anchored to the embedded cluster artwork.
#[derive(Clone, Copy, Debug)]
pub(super) struct ClusterSlots {
    audio_icon_center: Pos2,
    speed_limit_center: Pos2,
    speed_limit_radius: f32,
    speed_limit_stroke: f32,
    anzeigen: AnzeigenGeometry,
    fuel: FuelGeometry,
}

impl ClusterSlots {
    /// Computes each non-text cluster slot and recipe geometry from the embedded artwork layers.
    pub(super) fn from_artwork(art: &Artwork) -> Self {
        let header = art.layer_bounds("cl-header-art");
        let icon_paths = RadioArtwork::Fm.paths(cluster_layout());
        let icon_bounds = art
            .layer("cl-radio")
            .get(icon_paths)
            .into_iter()
            .flatten()
            .fold(Rect::NOTHING, |acc, shape| acc.union(shape.bounds()));
        let audio_icon_center = if icon_bounds.is_positive() {
            pos2(icon_bounds.center().x, header.center().y)
        } else {
            pos2(art.layer_bounds("cl-radio").min.x + header.height() * 0.25, header.center().y)
        };
        let speed_limit_shape = art.layer("cl-speed-limit").first();
        let (speed_limit_center, speed_limit_radius, speed_limit_stroke) = match speed_limit_shape {
            Some(shape) => {
                let path_bounds = shape.path.bounds();
                let radius = (path_bounds.width().min(path_bounds.height()) / 2.0).max(12.0);
                let stroke = shape.stroke.as_ref().map_or(DEFAULT_SPEED_LIMIT_STROKE, |s| s.width);
                (path_bounds.center(), radius, stroke)
            }
            None => {
                let fallback = art.layer_bounds("cl-speed-limit");
                (fallback.center(), 24.0, DEFAULT_SPEED_LIMIT_STROKE)
            }
        };
        let anzeigen = AnzeigenGeometry::from_artwork(art)
            .expect("the embedded Anzeigen artwork is valid (tested)");
        let fuel =
            FuelGeometry::from_artwork(art).expect("the embedded fuel artwork is valid (tested)");
        Self {
            audio_icon_center,
            speed_limit_center,
            speed_limit_radius,
            speed_limit_stroke,
            anzeigen,
            fuel,
        }
    }
}

/// Verifies all cluster artwork invariants (`Anzeigen`, fuel bar, `Personal` widgets, and
/// `recipes.type` dynamic fields) once at startup.
pub(in crate::dashboard) fn check_artwork(art: &Artwork) -> Result<(), String> {
    check_dials_artwork(art)?;
    let (min_kmh, max_kmh) = art.regulation.speed_range();
    if min_kmh > crate::bsi::LIMIT_MIN_KMH || max_kmh < crate::bsi::REGULATION_MAX_KMH {
        return Err(format!(
            "cluster-regulation.json: setSpeed range {min_kmh}..={max_kmh} does not cover \
             {}..={}",
            crate::bsi::LIMIT_MIN_KMH,
            crate::bsi::REGULATION_MAX_KMH
        ));
    }
    for id in FieldId::ALL {
        let layer = id.motion_layer();
        if art.layer(layer).is_empty() {
            return Err(format!(
                "cluster-motion.json: missing or empty recipes.type layer {layer}"
            ));
        }
        let Some(field) = art.motion_fields.get(layer) else {
            return Err(format!("cluster-motion.json: missing text box for {layer}"));
        };
        if !field.ink_box.is_positive() {
            return Err(format!("cluster-motion.json: invalid text box for {layer}"));
        }
    }
    Ok(())
}

fn draw_trip_and_odometer(
    art: &'static Artwork,
    sprites: &mut Sprites<SpriteKey>,
    text: &mut ClusterText<'_>,
    vehicle: &CarState,
) -> [Option<Rect>; 2] {
    [
        text.draw_type_field(art, sprites, FieldId::Trip, &format_trip(vehicle.trip)),
        text.draw_type_field(art, sprites, FieldId::Odometer, &(vehicle.odometer / 10).to_string()),
    ]
}

/// Returns whether `cluster` currently carries active CAN turn-by-turn guidance content.
pub(super) fn has_guidance(cluster: Option<&Cluster>) -> bool {
    cluster.is_some_and(|c| guidance::has_content(&c.nav))
}

/// Draws the CAN turn-by-turn guidance overlay in `rect`.
pub(super) fn draw_guidance(
    painter: &Painter,
    fit: &Fit,
    rect: Rect,
    cluster: Option<&Cluster>,
    palette: &ClusterPalette,
) {
    if let Some(cluster) = cluster {
        guidance::draw(painter, fit, &cluster.nav, rect, palette);
    }
}

/// Draws one logical [`ReadingGroup`] of live cluster readings into `painter` (inheriting its
/// clip rectangle and opacity factor).
pub(super) fn draw_group(
    painter: &Painter,
    fit: &Fit,
    sprites: &mut Sprites<SpriteKey>,
    ctx: &UpperContext<'_>,
    group: ReadingGroup,
) {
    let mut text = ClusterText::new(painter, fit);
    match group {
        ReadingGroup::Header => {
            text.draw_type_field(
                ctx.art,
                sprites,
                FieldId::Temperature,
                &ctx.vehicle.outside_temperature.to_string(),
            );
            if let Some(cluster) = ctx.cluster {
                if let Some(source) = &cluster.audio {
                    draw_source_icon(
                        painter,
                        fit,
                        sprites,
                        ctx.art,
                        source,
                        ctx.slots.audio_icon_center,
                        ctx.palette,
                    );
                    text.draw_type_field(
                        ctx.art,
                        sprites,
                        FieldId::Radio,
                        &header_audio_text(source),
                    );
                }
                if let Some(clock) = cluster.clock {
                    text.draw_type_field(
                        ctx.art,
                        sprites,
                        FieldId::Clock,
                        &format_hm(clock.hour, clock.minute),
                    );
                }
            }
        }
        ReadingGroup::Gear => {
            text.draw_type_field(ctx.art, sprites, FieldId::Gear, &format_gear(ctx.vehicle.gear));
        }
        ReadingGroup::Scale => {
            let [scale_top, scale_mid, scale_bottom] = speed_scale(ctx.vehicle.speed_kmh());
            text.draw_type_field(ctx.art, sprites, FieldId::ScaleTop, &scale_top.to_string());
            text.draw_type_field(ctx.art, sprites, FieldId::ScaleMiddle, &scale_mid.to_string());
            text.draw_type_field(ctx.art, sprites, FieldId::ScaleBottom, &scale_bottom.to_string());
        }
        ReadingGroup::Speed => {
            text.draw_type_field(
                ctx.art,
                sprites,
                FieldId::Speed,
                &ctx.vehicle.speed_kmh().to_string(),
            );
        }
        ReadingGroup::TripOdometer => {
            draw_trip_and_odometer(ctx.art, sprites, &mut text, ctx.vehicle);
        }
    }
}

/// Returns the three 10 km/h speed-tape labels `[top, middle, bottom]` around `speed_kmh`, with
/// `bottom` at the red pointer bar (`(speed_kmh / 10) * 10`).
fn speed_scale(speed_kmh: u16) -> [u16; 3] {
    let bottom = (speed_kmh / 10) * 10;
    [bottom.saturating_add(20), bottom.saturating_add(10), bottom]
}

fn draw_source_icon(
    painter: &Painter,
    fit: &Fit,
    sprites: &mut Sprites<SpriteKey>,
    art: &'static Artwork,
    source: &AudioSource,
    center: Pos2,
    palette: &ClusterPalette,
) {
    let s = fit.scale();
    let c = fit.pos(center);
    let stroke = Stroke::new(2.0 * s, Color32::WHITE);
    match source {
        AudioSource::Radio(radio) => {
            let emblem = RadioArtwork::from_radio(radio);
            let paths = emblem.paths(cluster_layout());
            if !paths.is_empty() {
                sprites.draw(painter, fit, SpriteKey::ClusterRadio(emblem), || {
                    art.layer("cl-radio").get(paths).into_iter().flatten().collect()
                });
            }
        }
        AudioSource::Phone(_) => {
            painter.circle_filled(c, 13.0 * s, palette.guidance_bg);
            let phone_stroke = Stroke::new(2.6 * s, PHONE_GREEN);
            draw_arc(painter, c + vec2(3.0 * s, 1.5 * s), 8.0 * s, 2.2, 4.1, 10, phone_stroke);
            painter.circle_filled(c + vec2(-2.5 * s, -5.5 * s), 2.1 * s, PHONE_GREEN);
            painter.circle_filled(c + vec2(-2.5 * s, 7.5 * s), 2.1 * s, PHONE_GREEN);
        }
        AudioSource::Media(_) => {
            painter.circle_filled(c + vec2(-4.5 * s, 6.5 * s), 3.6 * s, Color32::WHITE);
            painter
                .line_segment([c + vec2(-1.2 * s, 6.0 * s), c + vec2(-1.2 * s, -9.0 * s)], stroke);
            painter
                .line_segment([c + vec2(-1.2 * s, -9.0 * s), c + vec2(7.5 * s, -5.5 * s)], stroke);
        }
        AudioSource::Projection(_) => {
            let phone = Rect::from_center_size(c, vec2(14.0 * s, 22.0 * s));
            painter.rect_stroke(
                phone,
                CornerRadius::same((2.5 * s).clamp(0.0, 255.0) as u8),
                stroke,
                StrokeKind::Inside,
            );
            painter.circle_filled(c + vec2(0.0, 7.2 * s), 1.4 * s, Color32::WHITE);
        }
    }
}

/// Draws the circular road speed-limit sign with the authorized numeric `limit` from CAN `0x1e9`.
pub(super) fn draw_speed_limit(painter: &Painter, fit: &Fit, slots: &ClusterSlots, limit: u8) {
    let text = ClusterText::new(painter, fit);
    let s = fit.scale();
    let center = fit.pos(slots.speed_limit_center);
    let radius = slots.speed_limit_radius * s;
    painter.circle(
        center,
        radius,
        Color32::WHITE,
        Stroke::new(slots.speed_limit_stroke * s, SPEED_SIGN_RING),
    );
    let font_size_scene = if limit >= 100 {
        slots.speed_limit_radius * 0.78
    } else {
        slots.speed_limit_radius * 0.92
    };
    text.draw_unboxed(
        FaceKey::Figures,
        slots.speed_limit_center,
        eframe::egui::Align::Center,
        font_size_scene,
        SPEED_SIGN_TEXT,
        &limit.to_string(),
    );
}

fn draw_arc(
    painter: &Painter,
    center: Pos2,
    radius: f32,
    start_rad: f32,
    end_rad: f32,
    segments: u8,
    stroke: Stroke,
) {
    let segments = segments.max(1);
    let points: Vec<Pos2> = (0..=segments)
        .map(|i| {
            let t = f32::from(i) / f32::from(segments);
            let angle = start_rad + (end_rad - start_rad) * t;
            center + vec2(angle.cos() * radius, angle.sin() * radius)
        })
        .collect();
    painter.add(Shape::line(points, stroke));
}

/// Formats a cluster time as `H:MM` (no leading zero on single-digit hours, e.g. `0:05`, `3:40`,
/// `12:11`), shared by the header clock and CAN turn-by-turn guidance ETA.
fn format_hm(hour: u8, minute: u8) -> String {
    format!("{hour}:{minute:02}")
}

fn format_frequency(radio: &RadioInfo) -> Option<String> {
    let khz = radio.frequency_khz?;
    match radio.band {
        RadioBand::Fm => {
            let mhz = khz / 1000;
            let frac = (khz % 1000) / 10;
            if frac % 10 == 0 {
                Some(format!("{mhz}.{}", frac / 10))
            } else {
                Some(format!("{mhz}.{frac:02}"))
            }
        }
        RadioBand::Am => Some(format!("{khz} kHz")),
        RadioBand::Dab | RadioBand::Unknown(_) => None,
    }
}

fn band_label(band: RadioBand) -> Option<&'static str> {
    match band {
        RadioBand::Fm => None,
        RadioBand::Dab => Some("DAB"),
        RadioBand::Am => Some("AM"),
        RadioBand::Unknown(_) => Some("RADIO"),
    }
}

fn media_label(kind: MediaKind) -> &'static str {
    match kind {
        MediaKind::Cd => "CD",
        MediaKind::CdChanger => "CDC",
        MediaKind::Aux => "AUX",
        MediaKind::Usb => "USB",
        MediaKind::Jukebox => "JUKEBOX",
        MediaKind::Bluetooth => "BT",
        MediaKind::Unknown(_) => "MEDIA",
    }
}

fn projection_label(kind: ProjectionKind) -> &'static str {
    match kind {
        ProjectionKind::MirrorLink => "MirrorLink",
        ProjectionKind::CarPlay => "CarPlay",
        ProjectionKind::AndroidAuto => "Android Auto",
        ProjectionKind::Unknown(_) => "MEDIA",
    }
}

/// Formats the active audio/phone source for the cluster header bar.
fn header_audio_text(source: &AudioSource) -> String {
    match source {
        AudioSource::Radio(radio) => format_radio(radio),
        AudioSource::Phone(phone) => format_phone(phone),
        AudioSource::Media(media) => format_media(media),
        AudioSource::Projection(proj) => format_projection(proj),
    }
}

fn join_with_mute(mut parts: Vec<String>, muted: bool) -> String {
    if muted {
        parts.push("(MUTE)".to_owned());
    }
    parts.join("  ")
}

fn format_gear(gear: Gear) -> String {
    match gear {
        Gear::Park => "P".to_owned(),
        Gear::Reverse => "R".to_owned(),
        Gear::Neutral => "N".to_owned(),
        Gear::Drive(Some(n)) => format!("D{n}"),
        Gear::Drive(None) => "D".to_owned(),
        Gear::Manual(Some(n)) => format!("M{n}"),
        Gear::Manual(None) => "M".to_owned(),
    }
}

fn format_trip(trip_tenths_km: u32) -> String {
    format!("{}.{}", trip_tenths_km / 10, trip_tenths_km % 10)
}

fn format_radio(radio: &RadioInfo) -> String {
    let mut parts = Vec::new();
    // For FM radio, `cl-radio`'s prefix already renders the vector antenna and `FM` emblem.
    if let Some(band) = band_label(radio.band) {
        parts.push(band.to_owned());
    }
    // On the real cluster, an RDS PS or DAB station name replaces the frequency; the frequency
    // appears only as a fallback when no station name is present.
    let station = radio.station.trim();
    if !station.is_empty() {
        parts.push(station.to_owned());
    } else if let Some(freq) = format_frequency(radio) {
        parts.push(freq);
    }
    if radio.traffic_announcement {
        parts.push("[TA]".to_owned());
    }
    if radio.seeking {
        parts.push("...".to_owned());
    }
    join_with_mute(parts, radio.muted)
}

fn format_phone(phone: &PhoneCall) -> String {
    let base = if phone.caller.is_empty() { "Call".to_owned() } else { phone.caller.clone() };
    if phone.call_count > 1 && (1..=phone.call_count).contains(&phone.active_call) {
        format!("{base} ({}/{})", phone.active_call, phone.call_count)
    } else {
        base
    }
}

fn format_media(media: &MediaInfo) -> String {
    let mut parts = vec![media_label(media.kind).to_owned()];
    if !media.title.is_empty() {
        parts.push(media.title.clone());
    }
    if let Some(track) = media.track {
        match media.total_tracks {
            Some(total) => parts.push(format!("{track}/{total}")),
            None => parts.push(format!("#{track}")),
        }
    }
    join_with_mute(parts, media.muted)
}

fn format_projection(proj: &ProjectionInfo) -> String {
    let mut parts = vec![projection_label(proj.kind).to_owned()];
    if !proj.title.is_empty() {
        parts.push(proj.title.clone());
    }
    join_with_mute(parts, proj.muted)
}

#[cfg(test)]
mod tests {
    use std::num::NonZeroU8;

    use super::*;
    use crate::dashboard::art::artwork;

    #[test]
    fn slots_and_radio_paths_derive_from_embedded_cockpit_artwork() {
        let slots = ClusterSlots::from_artwork(artwork());
        assert!(slots.audio_icon_center.x > 1700.0 && slots.audio_icon_center.x < 1795.5);
        assert!((slots.speed_limit_radius - 27.7).abs() < 2.0);
        assert!((slots.speed_limit_stroke - 5.0).abs() < 1.0);

        let layout = cluster_layout();
        assert_eq!(RadioArtwork::Antenna.paths(layout), 0..1);
        assert_eq!(RadioArtwork::Fm.paths(layout), 0..3);
    }

    #[test]
    fn pre_start_trip_and_odometer_fit_within_boxes_without_colliding_with_units() {
        use crate::dashboard::cluster_fonts::register_fonts;
        use eframe::egui::{self, RawInput};

        let ctx = egui::Context::default();
        register_fonts(&ctx);
        let art = artwork();
        let brake_max_x = art.layer_bounds("pre-parking-brake").max.x;
        let pre_trip_unit = art.layer_bounds("pre-trip-unit");
        let pre_odo_unit = art.layer_bounds("pre-odometer-unit");
        let speed_trip_unit = art.layer_bounds("speed-trip-unit");
        let speed_odo_unit = art.layer_bounds("speed-odo-unit");

        for size in [vec2(1600.0, 900.0), vec2(960.0, 540.0)] {
            let screen = Rect::from_min_size(Pos2::ZERO, size);
            let fit = Fit::cockpit(screen, 1.0);
            let mut sprites = Sprites::default();
            for (trip, odometer) in [(0, 100_000), (7_310, 767_380), (99_999, 1_234_560)] {
                let vehicle = CarState { trip, odometer, ..CarState::default() };
                crate::ui::test_frame(
                    &ctx,
                    RawInput { screen_rect: Some(screen), ..Default::default() },
                    |ui| {
                        sprites.begin(&ctx, &fit);
                        let mut text = ClusterText::new(ui.painter(), &fit);
                        let [trip_bounds, odo_bounds] =
                            draw_trip_and_odometer(art, &mut sprites, &mut text, &vehicle);
                        let trip_bounds = trip_bounds.expect("trip must paint");
                        let odo_bounds = odo_bounds.expect("odometer must paint");
                        assert!(trip_bounds.min.x > fit.pos(pos2(brake_max_x, 0.0)).x);
                        assert!(trip_bounds.max.x < fit.pos(pre_trip_unit.min).x);
                        assert!(trip_bounds.max.x < fit.pos(speed_trip_unit.min).x);
                        assert!(odo_bounds.min.x > fit.pos(pre_trip_unit.max).x);
                        assert!(odo_bounds.min.x > fit.pos(speed_trip_unit.max).x);
                        assert!(odo_bounds.max.x < fit.pos(pre_odo_unit.min).x);
                        assert!(odo_bounds.max.x < fit.pos(speed_odo_unit.min).x);
                    },
                );
            }
        }
    }

    #[test]
    fn speed_scale_tracks_10_kmh_steps() {
        assert_eq!(speed_scale(0), [20, 10, 0]);
        assert_eq!(speed_scale(9), [20, 10, 0]);
        assert_eq!(speed_scale(10), [30, 20, 10]);
        assert_eq!(speed_scale(74), [90, 80, 70]);
        assert_eq!(speed_scale(128), [140, 130, 120]);
        assert_eq!(speed_scale(655), [670, 660, 650]);
    }

    #[test]
    fn formats_header_audio_frequencies_gear_trip_and_clock() {
        assert_eq!(format_hm(0, 5), "0:05");
        assert_eq!(format_hm(3, 40), "3:40");
        assert_eq!(format_hm(9, 5), "9:05");
        assert_eq!(format_hm(12, 11), "12:11");
        assert_eq!(format_gear(Gear::Park), "P");
        assert_eq!(format_gear(Gear::Reverse), "R");
        assert_eq!(format_gear(Gear::Neutral), "N");
        assert_eq!(format_gear(Gear::Drive(None)), "D");
        assert_eq!(format_gear(Gear::Drive(NonZeroU8::new(6))), "D6");
        assert_eq!(format_gear(Gear::Manual(None)), "M");
        assert_eq!(format_gear(Gear::Manual(NonZeroU8::new(4))), "M4");
        assert_eq!(format_trip(0), "0.0");
        assert_eq!(format_trip(7310), "731.0");
        assert_eq!(format_trip(99_999), "9999.9");

        let radio = |band, frequency_khz, station: &str| RadioInfo {
            band,
            frequency_khz,
            dab_channel: None,
            preset: None,
            station: station.into(),
            seeking: false,
            traffic_announcement: false,
            muted: false,
        };
        let fm = |freq, station| AudioSource::Radio(radio(RadioBand::Fm, freq, station));

        assert_eq!(header_audio_text(&fm(Some(103_600), "RADIO HH")), "RADIO HH");
        assert_eq!(header_audio_text(&fm(None, "RADIO HH")), "RADIO HH");
        assert_eq!(header_audio_text(&fm(Some(87_500), "")), "87.5");

        let fm_ta =
            RadioInfo { traffic_announcement: true, ..radio(RadioBand::Fm, Some(101_700), "hr3") };
        assert_eq!(header_audio_text(&AudioSource::Radio(fm_ta)), "hr3  [TA]");

        let fm_muted = RadioInfo { muted: true, ..radio(RadioBand::Fm, Some(88_100), "8090OAHH") };
        assert_eq!(header_audio_text(&AudioSource::Radio(fm_muted)), "8090OAHH  (MUTE)");

        let fm_seeking = RadioInfo { seeking: true, ..radio(RadioBand::Fm, None, "") };
        assert_eq!(header_audio_text(&AudioSource::Radio(fm_seeking)), "...");

        let quarter = radio(RadioBand::Fm, Some(98_750), "   ");
        assert_eq!(format_frequency(&quarter).as_deref(), Some("98.75"));
        assert_eq!(header_audio_text(&AudioSource::Radio(quarter)), "98.75");

        let am = radio(RadioBand::Am, Some(540), "");
        assert_eq!(format_frequency(&am).as_deref(), Some("540 kHz"));
        assert_eq!(header_audio_text(&AudioSource::Radio(am)), "AM  540 kHz");
        assert_eq!(
            header_audio_text(&AudioSource::Radio(radio(RadioBand::Am, Some(540), "DLF"))),
            "AM  DLF"
        );
        assert_eq!(
            header_audio_text(&AudioSource::Radio(radio(RadioBand::Dab, None, "NDR Blue"))),
            "DAB  NDR Blue"
        );
        assert_eq!(header_audio_text(&AudioSource::Radio(radio(RadioBand::Dab, None, ""))), "DAB");

        let phone =
            AudioSource::Phone(PhoneCall { call_count: 2, active_call: 1, caller: "Anna".into() });
        assert_eq!(header_audio_text(&phone), "Anna (1/2)");

        let inconsistent_phone =
            AudioSource::Phone(PhoneCall { call_count: 2, active_call: 3, caller: "Anna".into() });
        assert_eq!(header_audio_text(&inconsistent_phone), "Anna");

        let media = AudioSource::Media(MediaInfo {
            kind: MediaKind::Usb,
            track: Some(4),
            total_tracks: Some(12),
            title: "Track Four".into(),
            muted: false,
        });
        assert_eq!(header_audio_text(&media), "USB  Track Four  4/12");

        let proj = AudioSource::Projection(ProjectionInfo {
            kind: ProjectionKind::CarPlay,
            title: String::new(),
            muted: true,
        });
        assert_eq!(header_audio_text(&proj), "CarPlay  (MUTE)");
    }
}
