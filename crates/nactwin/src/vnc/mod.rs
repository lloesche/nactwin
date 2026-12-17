//! A minimal VNC viewer for the emulator's display.
//!
//! QEMU shows the guest's virtio-gpu framebuffer, 1600×480 holding both of the head unit's
//! 800×480 outputs side by side: the touchscreen on the left, the cluster feed on the right.

pub mod client;
pub mod framebuffer;
pub mod protocol;

pub use client::{Status, VncClient};
pub use framebuffer::{Area, Framebuffer};

/// Size of each of the head unit's outputs.
pub const OUTPUT_WIDTH: u32 = 800;
pub const OUTPUT_HEIGHT: u32 = 480;

/// Where the head unit's outputs are in a framebuffer of the given size.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct OutputAreas {
    /// The touchscreen (first output).
    pub touchscreen: Area,
    /// The cluster feed (second output), if the framebuffer has one.
    pub cluster: Option<Area>,
}

impl OutputAreas {
    /// The dual-output layout when the framebuffer is wide enough; anything else (the boot
    /// console, QEMU's "display not initialised" notice) is shown whole on the touchscreen.
    pub fn for_size(width: u32, height: u32) -> Self {
        if width >= 2 * OUTPUT_WIDTH && height >= OUTPUT_HEIGHT {
            OutputAreas {
                touchscreen: Area::new(0, 0, OUTPUT_WIDTH, OUTPUT_HEIGHT),
                cluster: Some(Area::new(OUTPUT_WIDTH, 0, OUTPUT_WIDTH, OUTPUT_HEIGHT)),
            }
        } else {
            OutputAreas { touchscreen: Area::new(0, 0, width, height), cluster: None }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn output_split() {
        let dual = OutputAreas::for_size(1600, 480);
        assert_eq!(dual.touchscreen, Area::new(0, 0, 800, 480));
        assert_eq!(dual.cluster, Some(Area::new(800, 0, 800, 480)));

        let console = OutputAreas::for_size(1024, 768);
        assert_eq!(console.touchscreen, Area::new(0, 0, 1024, 768));
        assert_eq!(console.cluster, None);
    }
}
