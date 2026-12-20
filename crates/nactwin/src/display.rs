//! Host-side display outputs and visibility gating for the dual-output VNC framebuffer.
//!
//! Splits the emulated 1600×480 dual-output framebuffer into the 7" touchscreen (left half) and
//! the 12" instrument-cluster map feed (right half), gating the touchscreen on LVDS1's reported
//! display state and the VUC's reported mode, and gating the cluster feed on CAN `0x2d7`.

use eframe::egui::{ColorImage, Context, TextureHandle, TextureOptions};
use nac_vuc::can::ClusterDisplayMode;
use nac_vuc::sys::AppMode;

use crate::vnc::{self, Area, OutputAreas, VncClient};

/// Whether the cockpit touchscreen should be visible, from three sources in order:
/// 1. LVDS1's explicit display state, if the firmware has set one;
/// 2. else the VUC's reported application mode (`UserOn` / `SoftwareLoading` visible,
///    `VisualOff` / `Shutdown` dark), if a VUC link has reported one;
/// 3. else visible (early boot before any link reports, update/factory boots, `--vnc` attach).
pub(crate) fn touchscreen_on(lvds: Option<bool>, vuc_mode: Option<AppMode>) -> bool {
    match (lvds, vuc_mode) {
        (Some(on), _) => on,
        (None, Some(mode)) => matches!(mode, AppMode::UserOn | AppMode::SoftwareLoading),
        (None, None) => true,
    }
}

/// The textures made from the machine's dual-output framebuffer.
pub(crate) struct Outputs {
    /// The outputs' pictures, while the guest has them switched on.
    pub(crate) touchscreen: Option<TextureHandle>,
    pub(crate) cluster: Option<TextureHandle>,
    /// Last cluster display mode sent to the unit; any mode transition drops `cluster` until the
    /// right half receives fresh damage in an active video mode.
    cluster_mode: ClusterDisplayMode,
}

impl Outputs {
    pub(crate) fn new(cluster_mode: ClusterDisplayMode) -> Self {
        Self { touchscreen: None, cluster: None, cluster_mode }
    }

    /// Active cluster LVDS2 texture paired with the display mode under which it was uploaded.
    pub(crate) fn cluster_feed(&self) -> Option<(&TextureHandle, ClusterDisplayMode)> {
        self.cluster.as_ref().map(|tex| (tex, self.cluster_mode))
    }

    /// Tracks the cluster display mode requested over `0x2d7`; any mode transition drops the
    /// cluster texture until the right half receives fresh damage in an active video mode.
    pub(crate) fn set_cluster_mode(&mut self, mode: ClusterDisplayMode) {
        if self.cluster_mode != mode {
            self.cluster_mode = mode;
            self.cluster = None;
        }
    }

    /// Updates both output textures from `fb` and optional `damage`, gated by `touchscreen_on`
    /// and the current `cluster_mode` (set once per frame by `sync_cluster_display`). Turning
    /// `touchscreen_on` from off to on uploads the cached framebuffer once even with no fresh
    /// damage, without double-uploading when damage arrives on the same frame.
    pub(crate) fn update(
        &mut self,
        ctx: &Context,
        fb: &vnc::Framebuffer,
        damage: Option<Area>,
        touchscreen_on: bool,
    ) {
        let Some(areas) = OutputAreas::for_size(fb.width(), fb.height()) else {
            self.touchscreen = None;
            self.cluster = None;
            return;
        };
        if !touchscreen_on {
            self.touchscreen = None;
        } else if self.touchscreen.is_none()
            || damage.is_some_and(|d| areas.touchscreen.intersects(&d))
        {
            let (area, rgba) = fb.region(areas.touchscreen);
            upload(ctx, &mut self.touchscreen, "touchscreen", area, &rgba);
        }
        if self.cluster_mode.video_width_fraction().is_some()
            && damage.is_some_and(|d| areas.cluster.intersects(&d))
        {
            let (area, rgba) = fb.region(areas.cluster);
            upload(ctx, &mut self.cluster, "cluster", area, &rgba);
        }
    }
}

/// The connection to the machine's display and the textures made from it.
pub(crate) struct Display {
    pub(crate) client: VncClient,
    pub(crate) outputs: Outputs,
}

impl Display {
    pub(crate) fn new(client: VncClient, cluster_mode: ClusterDisplayMode) -> Self {
        Display { client, outputs: Outputs::new(cluster_mode) }
    }

    /// Uploads the outputs whose part of the framebuffer changed, gated by LVDS1 and cluster mode.
    pub(crate) fn refresh(&mut self, ctx: &Context, touchscreen_on: bool) {
        let mut fb = self.client.framebuffer();
        let damage = fb.take_damage();
        self.outputs.update(ctx, &fb, damage, touchscreen_on);
    }
}

/// Puts pixels into a texture, creating it the first time.
fn upload(ctx: &Context, slot: &mut Option<TextureHandle>, name: &str, area: Area, rgba: &[u8]) {
    let image =
        ColorImage::from_rgba_unmultiplied([area.width as usize, area.height as usize], rgba);
    match slot {
        Some(texture) => texture.set(image, TextureOptions::LINEAR),
        None => *slot = Some(ctx.load_texture(name, image, TextureOptions::LINEAR)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn touchscreen_on_follows_lvds_then_vuc_mode_else_visible() {
        // 1. Explicit LVDS1 state always wins over VUC mode.
        assert!(!touchscreen_on(Some(false), Some(AppMode::UserOn)));
        assert!(!touchscreen_on(Some(false), None));
        assert!(touchscreen_on(Some(true), Some(AppMode::VisualOff)));
        assert!(touchscreen_on(Some(true), Some(AppMode::Shutdown)));
        assert!(touchscreen_on(Some(true), None));

        // 2. When LVDS1 is unset, VUC reported mode decides visibility.
        assert!(touchscreen_on(None, Some(AppMode::UserOn)));
        assert!(touchscreen_on(None, Some(AppMode::SoftwareLoading)));
        assert!(!touchscreen_on(None, Some(AppMode::VisualOff)));
        assert!(!touchscreen_on(None, Some(AppMode::Shutdown)));

        // 3. When neither link has reported a state (early boot, economy boot, `--vnc` attach),
        //    the touchscreen stays visible.
        assert!(touchscreen_on(None, None));
    }

    #[test]
    fn cluster_feed_tracks_display_mode_and_right_half_damage() {
        let ctx = Context::default();
        let fb = vnc::Framebuffer::new(1600, 480);
        let mut outputs = Outputs::new(ClusterDisplayMode::NoVideo);

        // Damage on both halves while NoVideo uploads only the touchscreen.
        let full = Some(Area::new(0, 0, 1600, 480));
        outputs.update(&ctx, &fb, full, true);
        assert!(outputs.touchscreen.is_some());
        assert!(outputs.cluster.is_none());

        // Switching to FullScreen keeps cluster absent until fresh right-half damage arrives.
        outputs.set_cluster_mode(ClusterDisplayMode::FullScreen);
        assert!(outputs.cluster.is_none());
        // Touchscreen-only damage must not enable the cluster feed.
        outputs.update(&ctx, &fb, Some(Area::new(0, 0, 800, 480)), true);
        assert!(outputs.cluster.is_none());

        // Fresh right-half damage in FullScreen enables cluster even if the frame is all-black.
        outputs.update(&ctx, &fb, Some(Area::new(800, 0, 800, 480)), true);
        assert!(outputs.cluster.is_some());

        // Redundant FullScreen update preserves the active cluster texture.
        outputs.set_cluster_mode(ClusterDisplayMode::FullScreen);
        assert!(outputs.cluster.is_some());

        // Switching FullScreen -> Window drops the stale 800-wide texture until fresh damage.
        outputs.set_cluster_mode(ClusterDisplayMode::Window);
        assert!(outputs.cluster.is_none());
        outputs.update(&ctx, &fb, Some(Area::new(800, 0, 800, 480)), true);
        assert!(outputs.cluster.is_some());

        // Leaving Window clears cluster immediately.
        outputs.set_cluster_mode(ClusterDisplayMode::NoVideo);
        assert!(outputs.cluster.is_none());
    }

    #[test]
    fn touchscreen_feed_stays_dark_while_lvds_is_off_and_uploads_cached_fb_when_on() {
        let ctx = Context::default();
        let fb = vnc::Framebuffer::new(1600, 480);
        let mut outputs = Outputs::new(ClusterDisplayMode::NoVideo);

        // Early framebuffer writes while LVDS1 is off must not leak onto the touchscreen.
        outputs.update(&ctx, &fb, Some(Area::new(0, 0, 800, 480)), false);
        assert!(outputs.touchscreen.is_none());

        // Turning LVDS1 on uploads the cached framebuffer immediately without new damage.
        outputs.update(&ctx, &fb, None, true);
        assert!(outputs.touchscreen.is_some());

        // Turning LVDS1 off drops the texture immediately and ignores further damage.
        outputs.update(&ctx, &fb, Some(Area::new(0, 0, 800, 480)), false);
        assert!(outputs.touchscreen.is_none());
    }
}
