//! One output: a rectangle of a framebuffer shown at a position of the global compositor space.
//!
//! Frames are composited into a private shadow image and only the damaged rects are copied
//! to the framebuffer, so the screen never shows a half-drawn frame for long and the fbdev needs
//! no panning or vsync support. Repaints follow the original plugin's state machine (ABI doc
//! §5), with a timer standing in for the vsync interrupt:
//!
//! ```text
//!  Idle ──trigger_update──▶ Scheduled ──repaint (idle callback)──▶ WaitForFrame
//!   ▲                                                                  │  ▲
//!   └───────────────timer, no update requested──────────────────────────┘  │ trigger_update
//!   Scheduled ◀──timer: trigger_update again── Pending ◀───────────────────┘
//! ```

use alloc::boxed::Box;
use alloc::rc::Rc;
use core::cell::{Cell, Ref, RefCell, RefMut, UnsafeCell};
use core::ffi::{CStr, c_int, c_uint, c_void};
use core::ptr::NonNull;

use blit::{Image, PixelFormat, Rect, Region, tile};

use crate::config::OutputConfig;
use crate::draw;
use crate::fbdev::Framebuffer;
use crate::ffi::log;
use crate::ffi::wayland::{self, EventLoop, Idle, Timer, WlResource, wl_output};
use crate::ffi::winston;
use crate::implementation::IMPLEMENTATION;

/// An image tiled behind everything, with one copy's top-left corner at `anchor` (global).
pub struct Background {
    pub image: Rc<Image>,
    pub anchor: (i32, i32),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum RepaintState {
    /// Nothing to do.
    Idle,
    /// A repaint is queued on the event loop.
    Scheduled,
    /// A frame was just presented; the next may start when the frame timer fires.
    WaitForFrame,
    /// As `WaitForFrame`, and another repaint is wanted.
    Pending,
}

/// The plugin's per-output object. winston knows it by its leading `wlxs_output`.
#[repr(C)]
pub struct Output {
    /// winston's part. winston links it into lists and changes it at will, hence the cell.
    base: UnsafeCell<winston::Output>,
    compositor: *mut winston::Compositor,
    event_loop: EventLoop,
    framebuffer: RefCell<Framebuffer>,
    /// The part of the framebuffer this output shows.
    viewport: Rect,
    /// Where the viewport lies in the global compositor space.
    origin: (i32, i32),
    physical_size: (i32, i32),
    refresh_mhz: i32,
    frame_interval_ms: u32,
    background: Background,
    /// The frame as composited, in output coordinates.
    shadow: RefCell<Image>,
    /// What needs repainting, in global coordinates, within the output.
    damage: RefCell<Region>,
    state: Cell<RepaintState>,
    repaint: Cell<Option<Idle>>,
    frame_timer: Option<Timer>,
    /// Whether `wlxs_output_init` was called, so `wlxs_output_fini` is due.
    registered: bool,
}

/// Owns an [`Output`] that winston also points to.
pub struct OutputHandle(NonNull<Output>);

impl Drop for OutputHandle {
    fn drop(&mut self) {
        // SAFETY: the handle owns the allocation made in `Output::create`.
        drop(unsafe { Box::from_raw(self.0.as_ptr()) });
    }
}

impl Output {
    /// Sets up output `id` on the framebuffer at `path` and registers it with winston. Without
    /// a `background`, the framebuffer's current content becomes the output's background.
    /// Failures are logged.
    ///
    /// # Safety
    /// `compositor` must be winston's compositor, and it and `event_loop` must outlive the
    /// returned output.
    pub unsafe fn create(
        compositor: *mut winston::Compositor,
        event_loop: EventLoop,
        id: u32,
        path: &CStr,
        config: OutputConfig,
        background: Option<&Rc<Image>>,
    ) -> Option<OutputHandle> {
        let framebuffer = Framebuffer::open(path)?;
        let viewport = config.viewport.unwrap_or(framebuffer.visible());
        if viewport.is_empty() || !framebuffer.bounds().contains(&viewport) {
            log!(Error, "output %u: viewport outside of %s", id as c_uint, path.as_ptr());
            return None;
        }
        let origin = config.origin;
        let (width, height) = (viewport.width() as usize, viewport.height() as usize);
        let background = match background {
            Some(image) => Background { image: Rc::clone(image), anchor: (0, 0) },
            None => {
                let mut snapshot = Image::new(width, height, PixelFormat::XRGB);
                snapshot.load((0, 0), &framebuffer.pixels(), viewport);
                Background { image: Rc::new(snapshot), anchor: origin }
            }
        };
        // Without data from the config or the fbdev, assume about 85 dpi like the original.
        let physical_size = config
            .physical_size
            .or_else(|| framebuffer.physical_size(&viewport))
            .unwrap_or((viewport.width() / 3, viewport.height() / 3));
        let refresh_mhz = framebuffer.refresh_mhz();
        let frame_interval_ms =
            config.vsync_interval.saturating_mul(1_000_000) / refresh_mhz.max(1) as u32;

        let mut output = Box::new(Output {
            base: UnsafeCell::new(winston::Output::new(origin.0, origin.1, &IMPLEMENTATION, id)),
            compositor,
            event_loop,
            framebuffer: RefCell::new(framebuffer),
            viewport,
            origin,
            physical_size,
            refresh_mhz,
            frame_interval_ms,
            background,
            shadow: RefCell::new(Image::new(width, height, PixelFormat::XRGB)),
            damage: RefCell::new(Region::new()),
            state: Cell::new(RepaintState::Idle),
            repaint: Cell::new(None),
            frame_timer: None,
            registered: false,
        });
        let data = (&raw mut *output).cast::<c_void>();
        // SAFETY: the timer is a field of the output it points to, so it goes first.
        output.frame_timer = Some(unsafe { Timer::add(event_loop, on_frame_timer, data) }?);
        output.registered = true;
        let output = OutputHandle(NonNull::from(Box::leak(output)));

        // SAFETY: the base is set up as `wlxs_output_init` requires; the output stays at this
        // address until `wlxs_output_fini` in `drop`.
        let this = unsafe { output.0.as_ref() };
        if unsafe { winston::wlxs_output_init(this.base(), compositor, bind) } == 0 {
            log!(Error, "output %u: cannot create the wl_output global", id as c_uint);
            return None;
        }
        log!(
            Info,
            "output %u: %dx%d at (%d, %d), from (%d, %d) of %s",
            id as c_uint,
            viewport.width(),
            viewport.height(),
            origin.0,
            origin.1,
            viewport.x1,
            viewport.y1,
            path.as_ptr(),
        );
        this.damage(this.rect());
        this.trigger_update();
        Some(output)
    }

    /// The output behind a `wlxs_output` pointer from winston.
    ///
    /// # Safety
    /// `base` must belong to a live output of this plugin.
    pub unsafe fn from_base<'a>(base: *mut winston::Output) -> &'a Output {
        // SAFETY: `base` is the first field of the repr(C) `Output`.
        unsafe { &*base.cast::<Output>() }
    }

    fn base(&self) -> *mut winston::Output {
        self.base.get()
    }

    /// Global position of the top-left corner.
    pub fn origin(&self) -> (i32, i32) {
        self.origin
    }

    /// The output's area in global coordinates.
    pub fn rect(&self) -> Rect {
        Rect::new(self.origin.0, self.origin.1, self.viewport.width(), self.viewport.height())
    }

    pub fn damaged(&self) -> Ref<'_, Region> {
        self.damage.borrow()
    }

    /// The frame being composited, in output coordinates.
    pub fn shadow_mut(&self) -> RefMut<'_, Image> {
        self.shadow.borrow_mut()
    }

    /// Marks the part of global `rect` that lies on this output for repainting.
    pub fn damage(&self, rect: Rect) {
        if let Some(rect) = rect.intersect(&self.rect()) {
            self.damage.borrow_mut().union_rect(rect);
        }
    }

    /// Makes sure a repaint happens soon, but not before the current frame's time is up.
    pub fn trigger_update(&self) {
        match self.state.get() {
            RepaintState::Idle => {
                let data = (self as *const Output).cast_mut().cast();
                // SAFETY: the idle source is owned by `self` (or consumed by `on_repaint`).
                match unsafe { Idle::add(self.event_loop, on_repaint, data) } {
                    Some(idle) => {
                        self.repaint.set(Some(idle));
                        self.state.set(RepaintState::Scheduled);
                    }
                    None => {
                        log!(Error, "output %u: cannot schedule a repaint", self.id() as c_uint)
                    }
                }
            }
            RepaintState::WaitForFrame => self.state.set(RepaintState::Pending),
            RepaintState::Scheduled | RepaintState::Pending => {}
        }
    }

    /// Whether a repaint is scheduled or waiting for the frame timer.
    pub fn update_pending(&self) -> bool {
        matches!(self.state.get(), RepaintState::Scheduled | RepaintState::Pending)
    }

    /// Copies part of the last frame, in output coordinates, to `dst`.
    pub fn read_pixels(&self, rect: Rect, dst: &mut blit::PixelsMut) {
        self.shadow.borrow().store(rect, dst, (0, 0));
    }

    fn id(&self) -> u32 {
        // SAFETY: winston never changes the id the plugin assigned.
        unsafe { (*self.base()).id }
    }

    /// Draws one frame and presents it. winston calls back into this output from here
    /// (`draw_view`, and `damage` or `read_pixels` from frame listeners), so no borrow of the
    /// output's cells is held across the calls into winston.
    fn repaint(&self) {
        debug_assert_eq!(self.state.get(), RepaintState::Scheduled);
        // SAFETY: the compositor and the registered output are live.
        unsafe { winston::wlxs_compositor_frame_update(self.compositor, self.base()) };
        if !self.damage.borrow().is_empty() {
            self.paint_background();
            // SAFETY: as above; `draw_view` matches the callback contract.
            unsafe { winston::wlxs_output_repaint(self.base(), draw::draw_view) };
            self.present();
            self.damage.borrow_mut().clear();
        }
        // SAFETY: as above.
        unsafe { winston::wlxs_output_post_frames(self.base()) };
        self.state.set(RepaintState::WaitForFrame);
        if let Some(timer) = &self.frame_timer {
            timer.arm(self.frame_interval_ms);
        }
    }

    fn paint_background(&self) {
        let (ox, oy) = self.origin;
        let Background { image, anchor } = &self.background;
        let mut shadow = self.shadow.borrow_mut();
        for rect in self.damage.borrow().rects() {
            tile(&mut shadow, rect.translate(-ox, -oy), image, (anchor.0 - ox, anchor.1 - oy));
        }
    }

    /// Copies the damaged part of the shadow image to the framebuffer.
    fn present(&self) {
        let (ox, oy) = self.origin;
        let shadow = self.shadow.borrow();
        let mut framebuffer = self.framebuffer.borrow_mut();
        let mut pixels = framebuffer.pixels_mut();
        for rect in self.damage.borrow().rects() {
            let local = rect.translate(-ox, -oy);
            shadow.store(
                local,
                &mut pixels,
                (self.viewport.x1 + local.x1, self.viewport.y1 + local.y1),
            );
        }
    }

    fn on_frame_timer(&self) {
        let pending = self.state.get() == RepaintState::Pending;
        self.state.set(RepaintState::Idle);
        if pending {
            self.trigger_update();
        }
    }

    /// Describes the output to a client that bound `wl_output`.
    fn describe(&self, resource: *mut WlResource) {
        let geometry = wl_output::Geometry {
            x: self.origin.0,
            y: self.origin.1,
            physical_width: self.physical_size.0,
            physical_height: self.physical_size.1,
            make: c"unknown",
            model: c"unknown",
        };
        let size = (self.viewport.width(), self.viewport.height());
        // SAFETY: winston passes the freshly created wl_output resource.
        unsafe { wl_output::send_description(resource, &geometry, size, self.refresh_mhz) };
    }
}

impl Drop for Output {
    fn drop(&mut self) {
        if self.registered {
            // SAFETY: the output was registered with `wlxs_output_init`.
            unsafe { winston::wlxs_output_fini(self.base()) };
        }
    }
}

/// Idle callback: the scheduled repaint.
unsafe extern "C" fn on_repaint(data: *mut c_void) {
    // SAFETY: `data` is the output owning the idle source, see `trigger_update`.
    let output = unsafe { &*data.cast::<Output>() };
    if let Some(idle) = output.repaint.take() {
        idle.ran();
    }
    output.repaint();
}

/// Timer callback: the frame time is over.
unsafe extern "C" fn on_frame_timer(data: *mut c_void) -> c_int {
    // SAFETY: `data` is the output owning the timer, see `create`.
    unsafe { &*data.cast::<Output>() }.on_frame_timer();
    0
}

/// `bind_cb` of `wlxs_output_init`.
unsafe extern "C" fn bind(resource: *mut WlResource) {
    // SAFETY: winston creates wl_output resources with the output as user data.
    let output = unsafe { Output::from_base(wayland::wl_resource_get_user_data(resource).cast()) };
    output.describe(resource);
}

/// Callbacks of the implementation table that concern the output itself. winston always
/// passes a live output of this plugin.
pub mod callbacks {
    use super::*;
    use crate::buffer::pixels_mut;

    pub unsafe extern "C" fn get_width(output: *mut winston::Output) -> c_int {
        // SAFETY: see the module documentation.
        unsafe { Output::from_base(output) }.viewport.width()
    }

    pub unsafe extern "C" fn get_height(output: *mut winston::Output) -> c_int {
        // SAFETY: see the module documentation.
        unsafe { Output::from_base(output) }.viewport.height()
    }

    pub unsafe extern "C" fn damage(
        output: *mut winston::Output,
        x: c_int,
        y: c_int,
        width: c_int,
        height: c_int,
    ) {
        // SAFETY: see the module documentation.
        unsafe { Output::from_base(output) }.damage(Rect::new(x, y, width, height));
    }

    pub unsafe extern "C" fn trigger_update(output: *mut winston::Output) {
        // SAFETY: see the module documentation.
        unsafe { Output::from_base(output) }.trigger_update();
    }

    pub unsafe extern "C" fn update_pending(output: *mut winston::Output) -> c_int {
        // SAFETY: see the module documentation.
        unsafe { Output::from_base(output) }.update_pending().into()
    }

    /// `read_pixels`: copies `width × height` pixels at `(x, y)` of the last frame to `dst`,
    /// rows `stride` bytes apart. Also serves screenshots: winston falls back to it with the
    /// screenshooter's shm buffer.
    pub unsafe extern "C" fn read_pixels(
        output: *mut winston::Output,
        x: c_int,
        y: c_int,
        width: c_int,
        height: c_int,
        stride: c_int,
        dst: *mut c_void,
    ) {
        // SAFETY: the caller provides `height` rows of `width` pixels at `dst`.
        let Some(mut dst) = (unsafe { pixels_mut(dst, width, height, stride) }) else { return };
        // SAFETY: see the module documentation.
        unsafe { Output::from_base(output) }.read_pixels(Rect::new(x, y, width, height), &mut dst);
    }
}
