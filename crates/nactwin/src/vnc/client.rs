//! A VNC viewer connection on a background thread that keeps reconnecting: the emulator's VNC
//! server appears only once QEMU runs, and goes away whenever the guest is restarted.

use std::io::{BufReader, Write};
use std::net::{Shutdown, SocketAddr, TcpStream};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use super::framebuffer::Framebuffer;
use super::protocol::{self, ProtocolError, ServerMessage, client, encoding};

const CONNECT_TIMEOUT: Duration = Duration::from_secs(2);
const HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(5);
const RETRY_DELAY: Duration = Duration::from_millis(750);

/// Where the connection stands.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Status {
    /// Trying to connect; `last_error` says why the previous attempt failed.
    Connecting { attempt: u32, last_error: Option<String> },
    /// Receiving the display. Width and height are those of the server's framebuffer.
    Connected { name: String, width: u32, height: u32 },
}

struct Shared {
    stop: AtomicBool,
    status: Mutex<Status>,
    framebuffer: Mutex<Framebuffer>,
    /// The socket for client-to-server messages, while connected.
    writer: Mutex<Option<TcpStream>>,
    notify: Box<dyn Fn() + Send + Sync>,
}

/// A running viewer connection to one address. Dropping it disconnects.
pub struct VncClient {
    addr: SocketAddr,
    shared: Arc<Shared>,
    thread: Option<JoinHandle<()>>,
}

impl VncClient {
    /// Starts connecting to `addr`. `notify` is called (from the connection thread) whenever the
    /// framebuffer or the status changed, e.g. to request a repaint.
    pub fn spawn(addr: SocketAddr, notify: impl Fn() + Send + Sync + 'static) -> Self {
        let shared = Arc::new(Shared {
            stop: AtomicBool::new(false),
            status: Mutex::new(Status::Connecting { attempt: 1, last_error: None }),
            framebuffer: Mutex::new(Framebuffer::default()),
            writer: Mutex::new(None),
            notify: Box::new(notify),
        });
        let thread = thread::Builder::new()
            .name(format!("vnc {addr}"))
            .spawn({
                let shared = Arc::clone(&shared);
                move || run(&shared, addr)
            })
            .expect("spawning the VNC thread");
        VncClient { addr, shared, thread: Some(thread) }
    }

    pub fn addr(&self) -> SocketAddr {
        self.addr
    }

    pub fn status(&self) -> Status {
        lock(&self.shared.status).clone()
    }

    /// Gives access to the framebuffer, e.g. to take its damage and copy changed regions.
    pub fn framebuffer(&self) -> MutexGuard<'_, Framebuffer> {
        lock(&self.shared.framebuffer)
    }

    /// Sends a pointer event in framebuffer coordinates (`buttons`: bit 0 = left). Dropped
    /// silently while disconnected.
    pub fn send_pointer(&self, buttons: u8, x: u16, y: u16) {
        if let Some(stream) = lock(&self.shared.writer).as_mut() {
            // A failed write also fails the reader, which then reconnects.
            let _ = stream.write_all(&client::pointer_event(buttons, x, y));
        }
    }
}

impl Drop for VncClient {
    fn drop(&mut self) {
        self.shared.stop.store(true, Ordering::SeqCst);
        if let Some(stream) = lock(&self.shared.writer).take() {
            // Unblocks the reader.
            let _ = stream.shutdown(Shutdown::Both);
        }
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    // The connection thread never panics while holding a lock; recover anyway.
    mutex.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
}

fn run(shared: &Shared, addr: SocketAddr) {
    let mut attempt = 1;
    while !shared.stop.load(Ordering::SeqCst) {
        let started = Instant::now();
        let error = match session(shared, addr) {
            Ok(()) => break,
            Err(error) => error,
        };
        *lock(&shared.writer) = None;
        // A session that got going counts as a fresh start for the attempt counter.
        attempt = if started.elapsed() > Duration::from_secs(5) { 1 } else { attempt + 1 };
        log::debug!("vnc {addr}: {error}");
        *lock(&shared.status) = Status::Connecting { attempt, last_error: Some(error.to_string()) };
        (shared.notify)();
        sleep_unless_stopped(shared, RETRY_DELAY);
    }
}

fn sleep_unless_stopped(shared: &Shared, total: Duration) {
    let step = Duration::from_millis(50);
    let mut slept = Duration::ZERO;
    while slept < total && !shared.stop.load(Ordering::SeqCst) {
        thread::sleep(step);
        slept += step;
    }
}

/// One connection, from handshake to error. Returns `Ok` only when asked to stop.
fn session(shared: &Shared, addr: SocketAddr) -> Result<(), ProtocolError> {
    let mut stream = TcpStream::connect_timeout(&addr, CONNECT_TIMEOUT)?;
    stream.set_nodelay(true)?;
    stream.set_read_timeout(Some(HANDSHAKE_TIMEOUT))?;
    let init = protocol::handshake(&mut stream)?;

    let pf = protocol::PixelFormat::BGRX;
    stream.write_all(&client::set_pixel_format(pf))?;
    stream.write_all(&client::set_encodings(&[
        encoding::COPY_RECT,
        encoding::RAW,
        encoding::DESKTOP_SIZE,
    ]))?;
    stream.write_all(&client::update_request(false, 0, 0, init.width, init.height))?;
    stream.set_read_timeout(None)?;

    lock(&shared.framebuffer).resize(init.width, init.height);
    *lock(&shared.writer) = Some(stream.try_clone()?);
    if shared.stop.load(Ordering::SeqCst) {
        return Ok(());
    }
    *lock(&shared.status) = Status::Connected {
        name: init.name,
        width: u32::from(init.width),
        height: u32::from(init.height),
    };
    (shared.notify)();

    let mut reader = BufReader::with_capacity(1 << 18, stream);
    loop {
        let message = match protocol::read_server_message(&mut reader, &pf) {
            Ok(message) => message,
            Err(_) if shared.stop.load(Ordering::SeqCst) => return Ok(()),
            Err(error) => return Err(error),
        };
        let ServerMessage::FramebufferUpdate(rects) = message else { continue };

        let (width, height) = {
            let mut fb = lock(&shared.framebuffer);
            for rect in &rects {
                fb.apply(rect, &pf);
            }
            (fb.width(), fb.height())
        };
        let mut status = lock(&shared.status);
        if let Status::Connected { width: w, height: h, .. } = &mut *status {
            (*w, *h) = (width, height);
        }
        drop(status);
        (shared.notify)();

        let request = client::update_request(true, 0, 0, width as u16, height as u16);
        match lock(&shared.writer).as_mut() {
            Some(writer) => writer.write_all(&request)?,
            None => return Ok(()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Read;
    use std::net::TcpListener;
    use std::sync::mpsc;

    /// A tiny RFB server: handshake, then one 2×1 raw update.
    fn serve_once(listener: &TcpListener) {
        let (mut s, _) = listener.accept().unwrap();
        s.write_all(b"RFB 003.008\n").unwrap();
        let mut buf = [0u8; 12];
        s.read_exact(&mut buf).unwrap();
        s.write_all(&[1, 1]).unwrap();
        let mut choice = [0u8; 2]; // security type + shared flag
        s.read_exact(&mut choice[..1]).unwrap();
        s.write_all(&0u32.to_be_bytes()).unwrap();
        s.read_exact(&mut choice[1..]).unwrap();
        let mut init = vec![0, 2, 0, 1];
        init.extend_from_slice(&protocol::PixelFormat::BGRX.to_bytes());
        init.extend_from_slice(&4u32.to_be_bytes());
        init.extend_from_slice(b"test");
        s.write_all(&init).unwrap();
        // set pixel format (20) + set encodings (4 + 3×4) + update request (10)
        let mut requests = [0u8; 20 + 16 + 10];
        s.read_exact(&mut requests).unwrap();
        let mut update = vec![0, 0, 0, 1, 0, 0, 0, 0, 0, 2, 0, 1, 0, 0, 0, 0];
        update.extend_from_slice(&[0, 0, 255, 0, 255, 0, 0, 0]);
        s.write_all(&update).unwrap();
        // Wait for the incremental request, then hang up.
        let mut request = [0u8; 10];
        s.read_exact(&mut request).unwrap();
        assert_eq!(request[..2], [3, 1]);
    }

    #[test]
    fn connects_receives_and_reconnects() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let (tx, rx) = mpsc::channel();
        let tx = Mutex::new(tx);
        let client = VncClient::spawn(addr, move || {
            let _ = lock(&tx).send(());
        });

        serve_once(&listener);
        let deadline = Instant::now() + Duration::from_secs(5);
        let mut saw_frame = false;
        while Instant::now() < deadline && !saw_frame {
            let _ = rx.recv_timeout(Duration::from_millis(100));
            let mut fb = client.framebuffer();
            if fb.width() == 2 && fb.take_damage().is_some() {
                let (_, px) = fb.region(fb.full());
                saw_frame = px == [255, 0, 0, 255, 0, 0, 255, 255];
            }
        }
        assert!(saw_frame, "no frame received");

        // The server hung up: the client comes back.
        serve_once(&listener);
        drop(client);
    }
}
