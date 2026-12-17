//! The cockpit's materials and lights, sampled from photos of the car (a 2017 C4 Grand Picasso
//! with the black interior), darkened a little where the photos are brightly lit. Pairs are
//! gradients, top to bottom (or light to dark around a ring); [`ByLook`] holds a key's colours
//! for each of its states.

use eframe::egui::Color32;

use super::controls::KeyLook;

/// A value for each state of a key: held, hovered, at rest.
#[derive(Clone, Copy, Debug)]
pub struct ByLook<T> {
    pub held: T,
    pub hovered: T,
    pub rest: T,
}

impl<T: Copy> ByLook<T> {
    pub fn get(&self, look: KeyLook) -> T {
        look.pick(self.held, self.hovered, self.rest)
    }
}

/// White at `alpha` (premultiplied; `Color32::from_white_alpha` isn't usable in constants).
const fn white_alpha(alpha: u8) -> Color32 {
    Color32::from_rgba_premultiplied(alpha, alpha, alpha, alpha)
}

// Light and shadow.
/// Shadows cast onto the surface below: under the round controls, under keys, pods and trim,
/// under the wheel's hub, under the whole wheel.
pub const SHADOW_DEEP: Color32 = Color32::from_black_alpha(170);
pub const SHADOW: Color32 = Color32::from_black_alpha(150);
pub const SHADOW_LIGHT: Color32 = Color32::from_black_alpha(120);
pub const RIM_SHADOW: Color32 = Color32::from_black_alpha(90);
/// Faint reflections across glass and gloss.
pub const GLARE: Color32 = white_alpha(4);
pub const SHEEN: Color32 = white_alpha(6);

/// The glow behind a console key's symbol while touched or hovered.
pub const TOUCH_GLOW: ByLook<Color32> =
    ByLook { held: white_alpha(34), hovered: white_alpha(12), rest: Color32::TRANSPARENT };
/// The tint of a picture that has gone stale (its display connection is down).
pub const STALE_TINT: Color32 = Color32::from_gray(110);

// Dashboard surfaces.
/// The upper dash and the cluster's hood: dark, soft-touch grey.
pub const DASH_UPPER: Color32 = Color32::from_rgb(30, 31, 34);
pub const DASH_UPPER_LIT: Color32 = Color32::from_rgb(46, 47, 51);
/// The lower dash and the passenger side: a lighter, grained grey.
pub const DASH_LOWER: Color32 = Color32::from_rgb(98, 99, 102);
pub const DASH_LOWER_SHADE: Color32 = Color32::from_rgb(74, 75, 78);
/// The hood's inside, around the cluster's glass, and its ceiling, faintly lit by the display.
pub const COWL: Color32 = Color32::from_rgb(8, 9, 12);
pub const COWL_CEILING: Color32 = Color32::from_rgb(22, 27, 35);
/// The centre console's glossy face.
pub const PIANO_BLACK: Color32 = Color32::from_rgb(15, 16, 19);
pub const PIANO_BLACK_DEEP: Color32 = Color32::from_rgb(5, 6, 8);
pub const GLASS: Color32 = Color32::from_rgb(3, 4, 6);
pub const SEAM: Color32 = Color32::from_rgb(52, 53, 58);

// Vents.
/// The vent band's satin plastic, and the dark strip below the outlets.
pub const VENT_FRAME: Color32 = Color32::from_rgb(34, 34, 38);
pub const VENT_FOOT: Color32 = Color32::from_rgb(22, 22, 25);
pub const VENT_DEPTH: Color32 = Color32::from_rgb(4, 4, 6);
/// The light on a slot's lower lip, the rim around an outlet, the vanes deep inside it.
pub const VENT_LIP: Color32 = Color32::from_gray(70);
pub const VENT_RIM: Color32 = Color32::from_rgb(48, 48, 53);
pub const VENT_VANE: Color32 = Color32::from_rgb(10, 10, 12);
pub const VENT_BLADE: (Color32, Color32) =
    (Color32::from_rgb(54, 54, 59), Color32::from_rgb(24, 24, 27));
/// The plastic centre piece set into the chrome eyebrow.
pub const VENT_CENTRE: (Color32, Color32) =
    (Color32::from_rgb(40, 40, 44), Color32::from_rgb(16, 16, 18));
pub const VENT_TAB: Color32 = Color32::from_rgb(20, 20, 23);
/// The shut-off thumbwheels: recess, body, knurling dots, marks.
pub const THUMBWHEEL_RECESS: Color32 = Color32::from_rgb(14, 14, 16);
pub const THUMBWHEEL: (Color32, Color32) =
    (Color32::from_rgb(64, 64, 70), Color32::from_rgb(22, 22, 25));
pub const THUMBWHEEL_KNURL: Color32 = Color32::from_rgb(12, 12, 14);
pub const THUMBWHEEL_MARK: Color32 = Color32::from_gray(225);
/// The hazard switch: its recess, its face (a gradient per state), the triangle.
pub const HAZARD_RECESS: Color32 = Color32::from_rgb(10, 10, 12);
pub const HAZARD_KEY: ByLook<(Color32, Color32)> = ByLook {
    held: (Color32::from_rgb(85, 85, 89), Color32::from_rgb(72, 72, 75)),
    hovered: (Color32::from_rgb(77, 77, 81), Color32::from_rgb(62, 62, 66)),
    rest: (Color32::from_rgb(62, 62, 66), Color32::from_rgb(40, 40, 44)),
};
pub const HAZARD_RED: Color32 = Color32::from_rgb(222, 40, 34);
pub const HAZARD_LIT: Color32 = Color32::from_rgb(255, 92, 64);
pub const HAZARD_WHITE: Color32 = Color32::from_gray(236);
pub const HAZARD_WHITE_LIT: Color32 = Color32::from_rgb(255, 236, 228);
pub const HAZARD_GLOW: Color32 = Color32::from_rgba_unmultiplied_const(255, 60, 40, 30);

// Console.
/// The key dividers: their heavier outer part and their thin inner part.
pub const DIVIDER_HEAVY: Color32 = Color32::from_gray(200);
pub const DIVIDER_LIGHT: Color32 = Color32::from_gray(170);
/// The touchscreen's frame and its lower lip catching light.
pub const SCREEN_FRAME: Color32 = Color32::from_rgb(2, 2, 3);
pub const SCREEN_LIP: (Color32, Color32) = (Color32::from_gray(96), Color32::from_gray(60));
/// The dark bevel inside a chrome ring, dark to light.
pub const BEVEL: (Color32, Color32) =
    (Color32::from_rgb(12, 12, 14), Color32::from_rgb(70, 72, 78));
/// The START/STOP button's domed cap and the knob's dished cap: (middle, rim).
pub const START_CAP: ByLook<(Color32, Color32)> = ByLook {
    held: (Color32::from_rgb(52, 54, 60), Color32::from_rgb(26, 27, 30)),
    hovered: (Color32::from_rgb(40, 41, 46), Color32::from_rgb(16, 16, 18)),
    rest: (Color32::from_rgb(32, 33, 37), Color32::from_rgb(11, 11, 13)),
};
pub const KNOB_CAP: ByLook<(Color32, Color32)> = ByLook {
    held: (Color32::from_rgb(64, 66, 72), Color32::from_rgb(30, 31, 34)),
    hovered: (Color32::from_rgb(56, 57, 62), Color32::from_rgb(22, 22, 25)),
    rest: (Color32::from_rgb(48, 49, 54), Color32::from_rgb(16, 16, 18)),
};
/// The knob's knurled ring and its ridges (dark side, lit side), and its outer edge.
pub const KNURL: (Color32, Color32) = (Color32::from_gray(10), Color32::from_gray(44));
pub const KNURL_RIDGE: (Color32, Color32) = (Color32::from_gray(4), Color32::from_gray(22));
pub const KNURL_EDGE: Color32 = Color32::from_gray(60);

// Steering wheel.
pub const LEATHER: Color32 = Color32::from_rgb(27, 27, 29);
pub const LEATHER_LIT: Color32 = Color32::from_rgb(58, 58, 62);
pub const LEATHER_SHADE: Color32 = Color32::from_rgb(12, 12, 13);
/// The rim's inner and outer edge.
pub const RIM_INNER_EDGE: Color32 = Color32::from_gray(8);
pub const RIM_OUTER_EDGE: Color32 = Color32::from_gray(44);
pub const STITCH: Color32 = Color32::from_rgb(70, 70, 74);
/// The side spokes behind the pods.
pub const SPOKE: Color32 = Color32::from_rgb(40, 40, 43);
pub const SPOKE_SHADE: Color32 = Color32::from_rgb(18, 18, 20);
/// The rim's lower insert (smoother, a touch lighter) and the grey 12-o'clock marker, the joints
/// between the rim's sections.
pub const RIM_INSERT: Color32 = Color32::from_rgb(34, 34, 37);
pub const RIM_MARKER: Color32 = Color32::from_rgb(92, 92, 96);
pub const RIM_JOINT: Color32 = Color32::from_gray(6);

/// The airbag cover, its edge and its lettering.
pub const HUB: (Color32, Color32) = (Color32::from_rgb(58, 58, 62), Color32::from_rgb(38, 38, 42));
pub const HUB_EDGE: Color32 = Color32::from_rgb(72, 72, 77);
pub const HUB_LETTERING: Color32 = Color32::from_rgb(88, 88, 94);
/// The control pods' raised surrounds and their edge.
pub const BEZEL: (Color32, Color32) =
    (Color32::from_rgb(50, 50, 54), Color32::from_rgb(34, 34, 37));
pub const BEZEL_EDGE: Color32 = Color32::from_gray(14);
/// The wheel's keys (matte plastic, a gradient per state) and the bright seams around them.
pub const WHEEL_KEY: ByLook<(Color32, Color32)> = ByLook {
    held: (Color32::from_rgb(74, 76, 82), Color32::from_rgb(56, 58, 63)),
    hovered: (Color32::from_rgb(54, 55, 60), Color32::from_rgb(36, 36, 40)),
    rest: (Color32::from_rgb(40, 40, 44), Color32::from_rgb(26, 26, 29)),
};
pub const WHEEL_SEAM: Color32 = Color32::from_rgb(112, 113, 118);
/// The thumb rollers: their recess, the cylinder's dark top and bottom, its lit middle (hovered
/// or not), the ridges.
pub const ROLLER_RECESS: Color32 = Color32::from_gray(4);
pub const ROLLER_TOP: Color32 = Color32::from_gray(16);
pub const ROLLER_BOTTOM: Color32 = Color32::from_gray(12);
pub const ROLLER_LIT: Color32 = Color32::from_rgb(70, 72, 78);
pub const ROLLER_LIT_HOVERED: Color32 = Color32::from_rgb(92, 94, 100);
pub const ROLLER_RIDGE: Color32 = Color32::from_gray(10);

// Metal.
pub const CHROME_LIGHT: Color32 = Color32::from_rgb(236, 238, 242);
pub const CHROME_MID: Color32 = Color32::from_rgb(168, 172, 178);
pub const CHROME_DARK: Color32 = Color32::from_rgb(88, 91, 97);
/// Satin aluminium: the console's passenger-side and lower trim (`SATIN`, `SATIN_DARK`) and the
/// wheel's side spokes (`SATIN_LIGHT` on their inside, `SATIN_DARK` on their outside).
pub const SATIN: Color32 = Color32::from_rgb(178, 181, 185);
pub const SATIN_LIGHT: Color32 = Color32::from_rgb(198, 200, 204);
pub const SATIN_DARK: Color32 = Color32::from_rgb(104, 107, 112);

// Lettering and lights.
/// The printed key symbols: white, lit while the key is held.
pub const KEY_SYMBOL: Color32 = Color32::from_rgb(222, 224, 228);
pub const KEY_SYMBOL_DIM: Color32 = Color32::from_rgb(150, 153, 158);
pub const SYMBOL: ByLook<Color32> =
    ByLook { held: Color32::from_rgb(120, 214, 232), hovered: KEY_SYMBOL, rest: KEY_SYMBOL };
pub const TEXT_MUTED: Color32 = Color32::from_rgb(130, 136, 146);
pub const WARNING_RED: Color32 = Color32::from_rgb(232, 52, 44);
pub const INDICATOR_GREEN: Color32 = Color32::from_rgb(70, 210, 90);

// The cluster's own look: its teal status bar and dark blue background.
pub const CLUSTER_BAR: Color32 = Color32::from_rgb(25, 137, 174);
pub const CLUSTER_BAR_LIT: Color32 = Color32::from_rgb(58, 172, 204);
pub const CLUSTER_BACKGROUND: Color32 = Color32::from_rgb(4, 8, 14);
pub const CLUSTER_TEXT: Color32 = Color32::from_rgb(236, 240, 244);
/// The light on the edges of the display's glass wings.
pub const CLUSTER_WING_EDGE: Color32 = Color32::from_gray(58);
pub const REV_TRACK: Color32 = Color32::from_gray(70);
/// The map area without a picture: background gradient and grid.
pub const NO_MAP: (Color32, Color32) = (Color32::from_rgb(12, 18, 30), Color32::from_rgb(6, 9, 15));
pub const NO_MAP_GRID: Color32 = Color32::from_rgb(22, 32, 48);
