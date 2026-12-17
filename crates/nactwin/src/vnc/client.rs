//! A VNC viewer connection: a [`Line`] to the emulator's VNC server, keeping the framebuffer up
//! to date and sending pointer events.

use std::io::{BufReader, Write};
use std::net::{SocketAddr, TcpStream};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;

use super::framebuffer::Framebuffer;
use super::protocol::{self, ProtocolError, ServerMessage, client, encoding};
use crate::net::{self, Context, Line, Status};

/// How long the server may take to answer during the handshake.
const HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(5);

/// A running viewer connection to one address. Dropping it disconnects.
pub struct VncClient {
    line: Line,
    framebuffer: Arc<Mutex<Framebuffer>>,
}

impl VncClient {
    /// Starts connecting to `addr`. `notify` is called (from the connection thread) whenever the
    /// framebuffer or the status changed, e.g. to request a repaint.
    pub fn spawn(addr: SocketAddr, notify: impl Fn() + Send + Sync + 'static) -> Self {
        let framebuffer = Arc::new(Mutex::new(Framebuffer::default()));
        let line = Line::spawn("vnc", addr, None, notify, {
            let framebuffer = Arc::clone(&framebuffer);
            move |context: &Context<'_>, stream| session(context, stream, &framebuffer)
        });
        VncClient { line, framebuffer }
    }

    pub fn addr(&self) -> SocketAddr {
        self.line.addr()
    }

    /// The connection's status; once connected, the framebuffer has the server's size.
    pub fn status(&self) -> Status {
        self.line.status()
    }

    /// Gives access to the framebuffer, e.g. to take its damage and copy changed regions.
    pub fn framebuffer(&self) -> MutexGuard<'_, Framebuffer> {
        net::lock(&self.framebuffer)
    }

    /// Sends a pointer event in framebuffer coordinates (`buttons`: bit 0 = left). Dropped
    /// silently while disconnected.
    pub fn send_pointer(&self, buttons: u8, x: u16, y: u16) {
        self.line.send(&client::pointer_event(buttons, x, y));
    }
}

/// One connection, from handshake to error (or the end of the input once the client is gone).
fn session(
    context: &Context<'_>,
    mut stream: TcpStream,
    framebuffer: &Mutex<Framebuffer>,
) -> Result<(), ProtocolError> {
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

    net::lock(framebuffer).resize(init.width, init.height);
    context.connected(&stream)?;
    let mut reader = BufReader::with_capacity(1 << 18, context.reader(stream)?);
    loop {
        let ServerMessage::FramebufferUpdate(rects) =
            protocol::read_server_message(&mut reader, &pf)?
        else {
            continue;
        };
        let (width, height) = {
            let mut fb = net::lock(framebuffer);
            for rect in &rects {
                fb.apply(rect, &pf);
            }
            (fb.width(), fb.height())
        };
        context.notify();
        context.send(&client::update_request(true, 0, 0, width as u16, height as u16))?;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Read;
    use std::net::TcpListener;
    use std::sync::mpsc;
    use std::time::Instant;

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
            let _ = net::lock(&tx).send(());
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
