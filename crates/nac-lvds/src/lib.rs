//! The emulated LVDS back-channel of the Continental NAC head unit.
//!
//! The touchscreen hangs on the head unit's first LVDS output. Besides the picture, the cable
//! carries a UART link both ways: the head unit sends the display its settings (brightness,
//! mode, lifecycle phase), the display answers with its state and defects and, every 10 ms, the
//! fingers on its panel. The kernel module `lvds_ts.ko` runs the link: it gives the firmware
//! `/dev/lvds_ts` to drive the display and three input devices for the touches.
//!
//! In the emulator a guest daemon (`nac-lvdsd`) stands in for the module and the display, and
//! the host's finger reaches the panel over the *touch link*, a virtio serial port:
//!
//! - [`device`]: `/dev/lvds_ts`, as the driver answers for a connected, healthy display;
//! - [`panel`]: the display's touch panel, scanned into the frames it sends;
//! - [`touch`]: what the driver makes of those frames: the events of each input device;
//! - [`input`]: the input devices, as Linux's input layer describes them;
//! - [`protocol`], [`host`]: the touch link's messages, and the host's end of it.
//!
//! Everything here is pure logic, tested on the host; `nac-lvdsd` does the guest's I/O. See
//! `docs/lvds.md` for what is known of the driver.

pub mod device;
pub mod host;
pub mod input;
pub mod panel;
pub mod protocol;
pub mod touch;
