//! `--screenshot`: save a picture of the window after a while, then quit. For checking the
//! layout without anyone looking at the screen. Other windows open at the time (the serial
//! console) are saved next to it, as `<name>-<window>.png`.

use std::collections::BTreeMap;
use std::fs::File;
use std::io::BufWriter;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use eframe::egui::{ColorImage, Context, ViewportCommand, ViewportId};

type Slot = Arc<Mutex<Option<Arc<ColorImage>>>>;

/// How long to wait for the pictures asked for: a window that isn't drawn (a minimised one)
/// never delivers its picture.
const PICTURE_TIMEOUT: f64 = 5.0;

pub struct Screenshot {
    path: PathBuf,
    after_secs: f64,
    /// Pictures asked for, by window, and whether each is done with (saved, or given up on).
    shots: BTreeMap<ViewportId, (Slot, bool)>,
}

impl Screenshot {
    pub fn new(path: PathBuf, after_secs: f32) -> Self {
        Screenshot { path, after_secs: f64::from(after_secs), shots: BTreeMap::new() }
    }

    /// Call every frame from the main window: asks for its picture once it is time, saves it
    /// and closes the program once every window's picture is saved, or the rest have taken too
    /// long.
    pub fn update(&mut self, ctx: &Context) {
        self.capture(ctx, None);
        let timed_out = ctx.input(|i| i.time) >= self.after_secs + PICTURE_TIMEOUT;
        if timed_out && self.shots.values().any(|(_, done)| !*done) {
            log::warn!("a window didn't deliver its picture (minimised?); saving the others");
            self.shots.values_mut().for_each(|(_, done)| *done = true);
        }
        if !self.shots.is_empty() && self.shots.values().all(|(_, done)| *done) {
            ctx.send_viewport_cmd_to(ViewportId::ROOT, ViewportCommand::Close);
        }
        ctx.request_repaint_after(Duration::from_millis(50));
    }

    /// Call every frame from another window, named `name` in the file name, while it is open.
    pub fn update_window(&mut self, ctx: &Context, name: &str) {
        self.capture(ctx, Some(name));
    }

    fn capture(&mut self, ctx: &Context, name: Option<&str>) {
        let viewport = ctx.viewport_id();
        if name.is_some() && viewport == ViewportId::ROOT {
            // A window shown inside the main one is in its picture.
            return;
        }
        match self.shots.get_mut(&viewport) {
            None if ctx.input(|i| i.time) >= self.after_secs => {
                let slot: Slot = Arc::default();
                let filled = Arc::clone(&slot);
                ctx.request_screenshot(move |image| {
                    *filled.lock().unwrap_or_else(|e| e.into_inner()) = Some(image);
                });
                self.shots.insert(viewport, (slot, false));
            }
            None => {}
            Some((_, true)) => {}
            Some((slot, saved)) => {
                let image = slot.lock().unwrap_or_else(|e| e.into_inner()).take();
                if let Some(image) = image {
                    let path = match name {
                        Some(name) => window_path(&self.path, name),
                        None => self.path.clone(),
                    };
                    match save_png(&path, &image) {
                        Ok(()) => log::info!("saved {}", path.display()),
                        Err(error) => log::error!("saving {}: {error}", path.display()),
                    }
                    *saved = true;
                }
            }
        }
    }
}

/// `shot.png` → `shot-<name>.png`, beside it.
fn window_path(path: &Path, name: &str) -> PathBuf {
    let stem = path.file_stem().unwrap_or_default().to_string_lossy();
    let extension =
        path.extension().map(|e| format!(".{}", e.to_string_lossy())).unwrap_or_default();
    path.with_file_name(format!("{stem}-{name}{extension}"))
}

pub fn save_png(path: &Path, image: &ColorImage) -> Result<(), Box<dyn std::error::Error>> {
    let [width, height] = image.resolution();
    let mut encoder =
        png::Encoder::new(BufWriter::new(File::create(path)?), width as u32, height as u32);
    encoder.set_color(png::ColorType::Rgba);
    encoder.set_depth(png::BitDepth::Eight);
    let rgba: Vec<u8> = image.pixels().iter().flat_map(|p| p.to_srgba_unmultiplied()).collect();
    encoder.write_header()?.write_image_data(&rgba)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn other_windows_are_saved_beside_the_main_one() {
        let path = window_path(Path::new("out/shot.png"), "console");
        assert_eq!(path, Path::new("out/shot-console.png"));
    }
}
