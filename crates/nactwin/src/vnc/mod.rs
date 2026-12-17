//! A minimal VNC viewer for the emulator's display.
//!
//! QEMU shows the guest's virtio-gpu framebuffer, 1600×480 holding both of the head unit's
//! 800×480 outputs side by side: the touchscreen on the left, the cluster feed on the right.

pub mod client;
pub mod framebuffer;
pub mod protocol;

pub use client::VncClient;
pub use framebuffer::{Area, Framebuffer};

/// Size of each of the head unit's outputs.
pub const OUTPUT_WIDTH: u32 = 800;
pub const OUTPUT_HEIGHT: u32 = 480;

/// Where the head unit's outputs are in the framebuffer.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct OutputAreas {
    /// The touchscreen (first output).
    pub touchscreen: Area,
    /// The cluster feed (second output).
    pub cluster: Area,
}

impl OutputAreas {
    /// The two outputs, once the guest has set the framebuffer up as the unit's display. Before
    /// that, QEMU shows a notice of its own in some other size, and the unit's panels are dark.
    pub fn for_size(width: u32, height: u32) -> Option<Self> {
        (width >= 2 * OUTPUT_WIDTH && height >= OUTPUT_HEIGHT).then(|| OutputAreas {
            touchscreen: Area::new(0, 0, OUTPUT_WIDTH, OUTPUT_HEIGHT),
            cluster: Area::new(OUTPUT_WIDTH, 0, OUTPUT_WIDTH, OUTPUT_HEIGHT),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn output_split() {
        let dual = OutputAreas::for_size(1600, 480).unwrap();
        assert_eq!(dual.touchscreen, Area::new(0, 0, 800, 480));
        assert_eq!(dual.cluster, Area::new(800, 0, 800, 480));

        // QEMU's "display output is not active" notice, before the guest sets its mode.
        assert_eq!(OutputAreas::for_size(640, 480), None);
        assert_eq!(OutputAreas::for_size(0, 0), None);
    }
}
