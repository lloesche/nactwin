//! `--screenshot`: save a picture of the window after a while, then quit. For checking the
//! layout without anyone looking at the screen.

use std::fs::File;
use std::io::BufWriter;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use eframe::egui::{ColorImage, Context, ViewportCommand};

type Slot = Arc<Mutex<Option<Arc<ColorImage>>>>;

pub struct Screenshot {
    path: PathBuf,
    after_secs: f64,
    requested: Option<Slot>,
}

impl Screenshot {
    pub fn new(path: PathBuf, after_secs: f32) -> Self {
        Screenshot { path, after_secs: f64::from(after_secs), requested: None }
    }

    /// Call every frame: asks for the picture once it is time, saves it and closes the window
    /// once it arrives.
    pub fn update(&mut self, ctx: &Context) {
        match &self.requested {
            None if ctx.input(|i| i.time) >= self.after_secs => {
                let slot: Slot = Arc::default();
                let filled = Arc::clone(&slot);
                ctx.request_screenshot(move |image| {
                    *filled.lock().unwrap_or_else(|e| e.into_inner()) = Some(image);
                });
                self.requested = Some(slot);
            }
            None => {}
            Some(slot) => {
                let image = slot.lock().unwrap_or_else(|e| e.into_inner()).take();
                if let Some(image) = image {
                    match save_png(&self.path, &image) {
                        Ok(()) => log::info!("saved {}", self.path.display()),
                        Err(error) => log::error!("saving {}: {error}", self.path.display()),
                    }
                    ctx.send_viewport_cmd(ViewportCommand::Close);
                }
            }
        }
        ctx.request_repaint_after(Duration::from_millis(50));
    }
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
