//! Frames on their way to the compositor: `wl_shm` buffers attached to a window's surface.
//!
//! A [`Connection`] is this library's own view of a client's Wayland connection: its own event
//! queue, so it never dispatches the client's events, and the `wl_shm` global. A [`Swapchain`]
//! holds one window's buffers; a buffer is reused once the compositor has released it.
//!
//! Everything here runs under the display's Wayland lock (see [`state`](crate::state)): the
//! queue is shared by the display's windows, and a buffer may only be destroyed while no other
//! thread can be dispatching its release.

use alloc::boxed::Box;
use alloc::vec::Vec;
use core::ffi::{CStr, c_char, c_int, c_void};
use core::ptr::null_mut;
use core::sync::atomic::{AtomicBool, Ordering};

use crate::ffi::libc::{self, MAP_FAILED, MAP_SHARED, POLLIN, PROT_READ, PROT_WRITE, PollFd};
use crate::ffi::log;
use crate::ffi::wayland::*;

/// Buffers per window before a new frame waits for the compositor to release one.
const MAX_BUFFERS: usize = 3;

/// How long a frame waits for a free buffer before it is dropped: a compositor that holds on to
/// a window's buffers (a hidden window) mustn't stall the client's render thread.
const FRAME_WAIT_MS: c_int = 100;

/// How long opening a connection waits for the compositor to answer.
const OPEN_WAIT_MS: c_int = 2000;

/// This library's queue and `wl_shm` on a client's connection.
pub struct Connection {
    display: *mut WlDisplay,
    queue: *mut WlEventQueue,
    shm: *mut WlProxy,
}

// SAFETY: used under its display's lock only; libwayland-client is thread-safe per queue.
unsafe impl Send for Connection {}

/// What waiting for events came to.
enum Wait {
    /// Events were dispatched.
    Dispatched,
    TimedOut,
    /// The connection failed.
    Failed,
}

impl Connection {
    /// Finds the compositor's `wl_shm`; `None` (logged) if the connection fails or has none.
    ///
    /// # Safety
    /// `display` must be the client's live connection.
    pub unsafe fn open(display: *mut WlDisplay) -> Option<Connection> {
        // SAFETY: a live display per the caller.
        let queue = unsafe { wl_display_create_queue(display) };
        if queue.is_null() {
            return None;
        }
        let mut connection = Connection { display, queue, shm: null_mut() };
        // SAFETY: objects of this connection, on its queue, with listeners that outlive them.
        let answered = unsafe {
            let registry = new_object(display.cast(), &wl_registry_interface, queue);
            if registry.is_null() {
                return None;
            }
            wl_proxy_add_listener(
                registry,
                (&REGISTRY_LISTENER as *const RegistryListener).cast(),
                (&mut connection as *mut Connection).cast(),
            );
            wl_proxy_marshal(display.cast(), WL_DISPLAY_GET_REGISTRY, registry);
            let answered = connection.roundtrip();
            wl_proxy_destroy(registry);
            answered
        };
        if answered && !connection.shm.is_null() {
            Some(connection)
        } else {
            log!("the compositor offers no wl_shm");
            None
        }
    }

    /// Waits until the compositor has handled every request sent so far, dispatching this
    /// library's events meanwhile; false if it doesn't answer in time or the connection fails.
    unsafe fn roundtrip(&self) -> bool {
        let done = AtomicBool::new(false);
        // SAFETY: the callback lives until `done`, which outlives it.
        unsafe {
            let callback = new_object(self.display.cast(), &wl_callback_interface, self.queue);
            if callback.is_null() {
                return false;
            }
            wl_proxy_add_listener(
                callback,
                (&DONE_LISTENER as *const CallbackListener).cast(),
                (&done as *const AtomicBool).cast_mut().cast(),
            );
            wl_proxy_marshal(self.display.cast(), WL_DISPLAY_SYNC, callback);
            let deadline = Deadline::after(OPEN_WAIT_MS);
            while !done.load(Ordering::Acquire) {
                let Some(left) = deadline.left() else { break };
                if let Wait::Failed = self.wait(left) {
                    break;
                }
            }
            wl_proxy_destroy(callback);
        }
        done.load(Ordering::Acquire)
    }

    /// Dispatches this library's queued events, waiting up to `timeout_ms` (0: not at all) for
    /// some to arrive from the socket if none are queued.
    unsafe fn wait(&self, timeout_ms: c_int) -> Wait {
        let (display, queue) = (self.display, self.queue);
        // SAFETY: this connection's display and queue; prepare_read and read_events/cancel_read
        // pair up as libwayland requires.
        unsafe {
            if wl_display_prepare_read_queue(display, queue) != 0 {
                // Events are queued already.
                return dispatched(wl_display_dispatch_queue_pending(display, queue));
            }
            wl_display_flush(display);
            let mut fd = PollFd { fd: wl_display_get_fd(display), events: POLLIN, revents: 0 };
            match libc::poll(&mut fd, 1, timeout_ms) {
                n if n > 0 => {
                    if wl_display_read_events(display) < 0 {
                        return Wait::Failed;
                    }
                    dispatched(wl_display_dispatch_queue_pending(display, queue))
                }
                n => {
                    wl_display_cancel_read(display);
                    // Interrupted counts as a timeout: the caller just tries again later.
                    if n == 0 || libc::errno() == libc::EINTR {
                        Wait::TimedOut
                    } else {
                        Wait::Failed
                    }
                }
            }
        }
    }
}

fn dispatched(result: c_int) -> Wait {
    if result < 0 { Wait::Failed } else { Wait::Dispatched }
}

impl Drop for Connection {
    fn drop(&mut self) {
        // SAFETY: objects of this connection, destroyed once.
        unsafe {
            if !self.shm.is_null() {
                wl_proxy_destroy(self.shm);
            }
            wl_event_queue_destroy(self.queue);
        }
    }
}

static REGISTRY_LISTENER: RegistryListener = RegistryListener { global, global_remove };

unsafe extern "C" fn global(
    data: *mut c_void,
    registry: *mut WlProxy,
    name: u32,
    interface: *const c_char,
    _version: u32,
) {
    // SAFETY: `data` is the Connection being opened; `interface` a NUL-terminated name.
    unsafe {
        let connection = &mut *data.cast::<Connection>();
        if connection.shm.is_null() && CStr::from_ptr(interface) == c"wl_shm" {
            let shm = new_object(registry, &wl_shm_interface, connection.queue);
            if !shm.is_null() {
                wl_proxy_marshal(registry, WL_REGISTRY_BIND, name, c"wl_shm".as_ptr(), 1u32, shm);
                connection.shm = shm;
            }
        }
    }
}

unsafe extern "C" fn global_remove(_: *mut c_void, _: *mut WlProxy, _: u32) {}

static DONE_LISTENER: CallbackListener = CallbackListener { done };

unsafe extern "C" fn done(data: *mut c_void, _: *mut WlProxy, _: u32) {
    // SAFETY: `data` is the roundtrip's flag.
    unsafe { (*data.cast::<AtomicBool>()).store(true, Ordering::Release) };
}

/// A window's buffers. Dropped only under the display's Wayland lock (see the module doc).
#[derive(Default)]
pub struct Swapchain {
    #[expect(clippy::vec_box, reason = "release events point at the buffers: they must not move")]
    buffers: Vec<Box<ShmBuffer>>,
    /// A frame was dropped for want of a buffer: until the compositor releases one, frames
    /// don't wait again (a hidden window would otherwise cost every frame of the display's
    /// other windows a wait under the shared lock).
    starved: bool,
}

/// Where a frame goes: the client's surface and the attach offset.
pub struct Frame {
    pub surface: *mut WlProxy,
    pub dx: i32,
    pub dy: i32,
}

/// Why no buffer could be had for a frame.
pub enum Unavailable {
    /// Every buffer is still with the compositor: the frame is dropped, a later one tries again.
    Busy,
    /// The connection failed or no buffer could be made (logged).
    Failed,
}

/// A released buffer, to draw a frame into and attach.
pub struct Buffer<'a> {
    buffer: &'a mut ShmBuffer,
}

impl Buffer<'_> {
    /// The buffer's `width × height × 4` bytes, to be left in ARGB8888 layout.
    pub fn pixels(&mut self) -> &mut [u8] {
        self.buffer.pixels()
    }

    /// Attaches the buffer to the frame's surface, damaged whole, and commits.
    ///
    /// # Safety
    /// The frame's surface must be live and belong to `connection`.
    pub unsafe fn attach(self, connection: &Connection, frame: &Frame) {
        let buffer = self.buffer;
        buffer.busy.store(true, Ordering::Release);
        let (surface, width, height) = (frame.surface, buffer.width, buffer.height);
        // SAFETY: proxies of this connection, per the caller.
        unsafe {
            wl_proxy_marshal(surface, WL_SURFACE_ATTACH, buffer.proxy, frame.dx, frame.dy);
            wl_proxy_marshal(surface, WL_SURFACE_DAMAGE, 0, 0, width, height);
            wl_proxy_marshal(surface, WL_SURFACE_COMMIT);
            wl_display_flush(connection.display);
        }
    }
}

impl Swapchain {
    /// A released buffer of `size`, made, or waited for a short while if all are with the
    /// compositor.
    ///
    /// # Safety
    /// `connection` must be live.
    pub unsafe fn acquire(
        &mut self,
        connection: &Connection,
        size: (i32, i32),
    ) -> Result<Buffer<'_>, Unavailable> {
        // SAFETY: the connection is live per the caller.
        let index = unsafe { self.free_buffer(connection, size) }?;
        self.starved = false;
        Ok(Buffer { buffer: &mut self.buffers[index] })
    }

    /// The index of a released buffer of `size`, made or waited for.
    unsafe fn free_buffer(
        &mut self,
        connection: &Connection,
        size: (i32, i32),
    ) -> Result<usize, Unavailable> {
        self.buffers.retain(|buffer| buffer.busy() || (buffer.width, buffer.height) == size);
        // Takes in the releases that have arrived, without waiting: nothing else may read them
        // from the socket (the client's own thread doesn't have to dispatch).
        // SAFETY: the connection is live per the caller.
        if let Wait::Failed = unsafe { connection.wait(0) } {
            log!("the Wayland connection failed");
            return Err(Unavailable::Failed);
        }
        let deadline = Deadline::after(FRAME_WAIT_MS);
        loop {
            if let Some(index) =
                self.buffers.iter().position(|b| !b.busy() && (b.width, b.height) == size)
            {
                return Ok(index);
            }
            if self.buffers.len() < MAX_BUFFERS {
                // SAFETY: the connection is live per the caller.
                let buffer = unsafe { ShmBuffer::new(connection, size.0, size.1) };
                self.buffers.push(buffer.ok_or(Unavailable::Failed)?);
                return Ok(self.buffers.len() - 1);
            }
            let left = if self.starved { None } else { deadline.left() };
            let Some(left) = left else {
                self.starved = true;
                return Err(Unavailable::Busy);
            };
            // SAFETY: the connection is live per the caller.
            if let Wait::Failed = unsafe { connection.wait(left) } {
                log!("the Wayland connection failed");
                return Err(Unavailable::Failed);
            }
        }
    }
}

/// A point in time some milliseconds ahead, on the monotonic clock.
struct Deadline(i64);

impl Deadline {
    fn after(ms: c_int) -> Deadline {
        Deadline(libc::monotonic_ms() + i64::from(ms))
    }

    /// The milliseconds left, `None` once it has passed.
    fn left(&self) -> Option<c_int> {
        let left = self.0 - libc::monotonic_ms();
        (left > 0).then(|| left.min(i64::from(c_int::MAX)) as c_int)
    }
}

/// A `wl_buffer` over a file mapped in this process.
struct ShmBuffer {
    proxy: *mut WlProxy,
    map: *mut u8,
    len: usize,
    width: i32,
    height: i32,
    /// Attached and not yet released by the compositor.
    busy: AtomicBool,
}

// SAFETY: owned by its swapchain, used under its display's lock.
unsafe impl Send for ShmBuffer {}

static BUFFER_LISTENER: BufferListener = BufferListener { release };

unsafe extern "C" fn release(data: *mut c_void, _: *mut WlProxy) {
    // SAFETY: `data` is the buffer, which outlives its proxy.
    unsafe { (*data.cast::<ShmBuffer>()).busy.store(false, Ordering::Release) };
}

impl ShmBuffer {
    unsafe fn new(connection: &Connection, width: i32, height: i32) -> Option<Box<ShmBuffer>> {
        let stride = width.checked_mul(4)?;
        let len = usize::try_from(stride.checked_mul(height)?).ok()?;
        let fd = anonymous_file(len)?;
        let prot = PROT_READ | PROT_WRITE;
        // SAFETY: maps the file just sized; checked below.
        let map = unsafe { libc::mmap(null_mut(), len, prot, MAP_SHARED, fd, 0) };
        if map == MAP_FAILED {
            // SAFETY: our descriptor.
            unsafe { libc::close(fd) };
            log!("can't map a {width}×{height} frame buffer");
            return None;
        }
        let mut buffer = Box::new(ShmBuffer {
            proxy: null_mut(),
            map: map.cast(),
            len,
            width,
            height,
            busy: AtomicBool::new(false),
        });
        // SAFETY: objects of this connection, on its queue; the listener's data is the boxed
        // buffer, whose address stays put and which destroys the proxy before it goes. The
        // pool only lives for the request that makes the buffer; the file stays mapped here.
        unsafe {
            let queue = connection.queue;
            let pool = new_object(connection.shm, &wl_shm_pool_interface, queue);
            if !pool.is_null() {
                wl_proxy_marshal(connection.shm, WL_SHM_CREATE_POOL, pool, fd, len as i32);
                let proxy = new_object(pool, &wl_buffer_interface, queue);
                if !proxy.is_null() {
                    wl_proxy_marshal(
                        pool,
                        WL_SHM_POOL_CREATE_BUFFER,
                        proxy,
                        0i32,
                        width,
                        height,
                        stride,
                        WL_SHM_FORMAT_ARGB8888,
                    );
                    wl_proxy_add_listener(
                        proxy,
                        (&BUFFER_LISTENER as *const BufferListener).cast(),
                        (&mut *buffer as *mut ShmBuffer).cast(),
                    );
                    buffer.proxy = proxy;
                }
                wl_proxy_marshal(pool, WL_SHM_POOL_DESTROY);
                wl_proxy_destroy(pool);
            }
            libc::close(fd);
        }
        if buffer.proxy.is_null() {
            log!("can't make a {width}×{height} frame buffer");
            return None;
        }
        Some(buffer)
    }

    fn busy(&self) -> bool {
        self.busy.load(Ordering::Acquire)
    }

    fn pixels(&mut self) -> &mut [u8] {
        // SAFETY: the mapping is `len` bytes, owned by this buffer, written by this process only
        // while the compositor doesn't hold it (not busy).
        unsafe { core::slice::from_raw_parts_mut(self.map, self.len) }
    }
}

impl Drop for ShmBuffer {
    fn drop(&mut self) {
        // SAFETY: this buffer's proxy (if it was made) and mapping, released once.
        unsafe {
            if !self.proxy.is_null() {
                wl_proxy_marshal(self.proxy, WL_BUFFER_DESTROY);
                wl_proxy_destroy(self.proxy);
            }
            libc::munmap(self.map.cast(), self.len);
        }
    }
}

/// A file of `len` bytes that exists only as an open descriptor, in the runtime directory
/// (tmpfs) or /tmp.
fn anonymous_file(len: usize) -> Option<i32> {
    // SAFETY: NUL-terminated names; getenv's result is read before anything changes it.
    let runtime_dir = unsafe { libc::getenv(c"XDG_RUNTIME_DIR".as_ptr()) };
    let dir = if runtime_dir.is_null() {
        "/tmp"
    } else {
        // SAFETY: see above.
        unsafe { CStr::from_ptr(runtime_dir) }.to_str().unwrap_or("/tmp")
    };
    let mut template = alloc::format!("{dir}/soft-gpu-XXXXXX\0").into_bytes();
    // SAFETY: a writable NUL-terminated template.
    let fd = unsafe { libc::mkstemp(template.as_mut_ptr().cast()) };
    if fd < 0 {
        log!("can't create a frame buffer file in {dir}");
        return None;
    }
    // SAFETY: the name mkstemp filled in; our descriptor.
    unsafe {
        libc::unlink(template.as_ptr().cast());
        if libc::ftruncate(fd, len as i32) != 0 {
            libc::close(fd);
            log!("can't size a frame buffer file to {len} bytes");
            return None;
        }
    }
    Some(fd)
}
