//! The parts of RFB 3.8 (RFC 6143) a viewer of QEMU's display needs: the handshake without
//! authentication, raw and CopyRect updates, desktop resizes, and pointer events.
//!
//! Everything works on `Read`/`Write`, so the protocol is tested against byte buffers.

use std::io::{self, Read, Write};

use thiserror::Error;

/// Encoding numbers (RFC 6143 §7.7).
pub mod encoding {
    pub const RAW: i32 = 0;
    pub const COPY_RECT: i32 = 1;
    /// Pseudo-encoding: the server announces a new framebuffer size.
    pub const DESKTOP_SIZE: i32 = -223;
}

const VERSION: &[u8; 12] = b"RFB 003.008\n";
const SECURITY_NONE: u8 = 1;

#[derive(Debug, Error)]
pub enum ProtocolError {
    #[error("{0}")]
    Io(#[from] io::Error),
    #[error("not an RFB server (greeting {0:?})")]
    NotRfb(String),
    #[error("server refused the connection: {0}")]
    Refused(String),
    #[error("server requires authentication (offers security types {0:?})")]
    AuthRequired(Vec<u8>),
    #[error("unsupported pixel format: {0}")]
    PixelFormat(String),
    #[error("unsupported encoding {0}")]
    Encoding(i32),
    #[error("unknown server message type {0}")]
    MessageType(u8),
}

/// How the server encodes a pixel (RFC 6143 §7.4).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PixelFormat {
    pub bits_per_pixel: u8,
    pub depth: u8,
    pub big_endian: bool,
    pub true_colour: bool,
    pub red_max: u16,
    pub green_max: u16,
    pub blue_max: u16,
    pub red_shift: u8,
    pub green_shift: u8,
    pub blue_shift: u8,
}

impl PixelFormat {
    /// 32-bit little-endian true colour, 8 bits per channel: bytes arrive as B, G, R, unused.
    pub const BGRX: PixelFormat = PixelFormat {
        bits_per_pixel: 32,
        depth: 24,
        big_endian: false,
        true_colour: true,
        red_max: 255,
        green_max: 255,
        blue_max: 255,
        red_shift: 16,
        green_shift: 8,
        blue_shift: 0,
    };

    pub fn bytes_per_pixel(&self) -> usize {
        usize::from(self.bits_per_pixel / 8)
    }

    pub fn to_bytes(self) -> [u8; 16] {
        let mut b = [0u8; 16];
        b[0] = self.bits_per_pixel;
        b[1] = self.depth;
        b[2] = u8::from(self.big_endian);
        b[3] = u8::from(self.true_colour);
        b[4..6].copy_from_slice(&self.red_max.to_be_bytes());
        b[6..8].copy_from_slice(&self.green_max.to_be_bytes());
        b[8..10].copy_from_slice(&self.blue_max.to_be_bytes());
        b[10] = self.red_shift;
        b[11] = self.green_shift;
        b[12] = self.blue_shift;
        b
    }

    pub fn from_bytes(b: &[u8; 16]) -> Self {
        PixelFormat {
            bits_per_pixel: b[0],
            depth: b[1],
            big_endian: b[2] != 0,
            true_colour: b[3] != 0,
            red_max: u16::from_be_bytes([b[4], b[5]]),
            green_max: u16::from_be_bytes([b[6], b[7]]),
            blue_max: u16::from_be_bytes([b[8], b[9]]),
            red_shift: b[10],
            green_shift: b[11],
            blue_shift: b[12],
        }
    }

    /// Checks that pixels in this format can be decoded by [`PixelFormat::decode`].
    pub fn validate(&self) -> Result<(), ProtocolError> {
        let supported = self.true_colour
            && matches!(self.bits_per_pixel, 8 | 16 | 32)
            && [self.red_max, self.green_max, self.blue_max].iter().all(|&m| m > 0);
        if supported { Ok(()) } else { Err(ProtocolError::PixelFormat(format!("{self:?}"))) }
    }

    /// Decodes one pixel (`bytes_per_pixel` bytes) to RGBA.
    pub fn decode(&self, px: &[u8]) -> [u8; 4] {
        let value = match (self.bits_per_pixel, self.big_endian) {
            (32, false) => u32::from_le_bytes([px[0], px[1], px[2], px[3]]),
            (32, true) => u32::from_be_bytes([px[0], px[1], px[2], px[3]]),
            (16, false) => u32::from(u16::from_le_bytes([px[0], px[1]])),
            (16, true) => u32::from(u16::from_be_bytes([px[0], px[1]])),
            _ => u32::from(px[0]),
        };
        let channel = |shift: u8, max: u16| {
            let v = (value >> shift) & u32::from(max);
            (v * 255 / u32::from(max)) as u8
        };
        [
            channel(self.red_shift, self.red_max),
            channel(self.green_shift, self.green_max),
            channel(self.blue_shift, self.blue_max),
            255,
        ]
    }
}

/// The server's description of its framebuffer, sent once after the handshake.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ServerInit {
    pub width: u16,
    pub height: u16,
    pub pixel_format: PixelFormat,
    pub name: String,
}

/// A rectangle of a framebuffer update.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Rect {
    pub x: u16,
    pub y: u16,
    pub width: u16,
    pub height: u16,
    pub content: RectContent,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RectContent {
    /// Pixels in the negotiated pixel format, row by row.
    Raw(Vec<u8>),
    /// Copy of the same-sized area at `(src_x, src_y)`.
    CopyRect { src_x: u16, src_y: u16 },
    /// The framebuffer now has the rectangle's width and height.
    DesktopSize,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ServerMessage {
    FramebufferUpdate(Vec<Rect>),
    Bell,
    CutText(String),
    /// Colour map entries; irrelevant in true-colour formats.
    ColourMap,
}

/// Runs the version and security handshake (security type None) and the initialisation.
pub fn handshake<S: Read + Write>(stream: &mut S) -> Result<ServerInit, ProtocolError> {
    let mut greeting = [0u8; 12];
    stream.read_exact(&mut greeting)?;
    if !greeting.starts_with(b"RFB ") || greeting[11] != b'\n' {
        return Err(ProtocolError::NotRfb(String::from_utf8_lossy(&greeting).into_owned()));
    }
    // 3.8 is what QEMU and every current server speak; older servers would differ below.
    stream.write_all(VERSION)?;

    let count = read_u8(stream)?;
    if count == 0 {
        return Err(ProtocolError::Refused(read_string(stream)?));
    }
    let mut types = vec![0u8; usize::from(count)];
    stream.read_exact(&mut types)?;
    if !types.contains(&SECURITY_NONE) {
        return Err(ProtocolError::AuthRequired(types));
    }
    stream.write_all(&[SECURITY_NONE])?;
    if read_u32(stream)? != 0 {
        return Err(ProtocolError::Refused(read_string(stream)?));
    }

    // Shared: other viewers (e.g. a developer's VNC client) stay connected.
    stream.write_all(&[1])?;
    stream.flush()?;

    let width = read_u16(stream)?;
    let height = read_u16(stream)?;
    let mut pf = [0u8; 16];
    stream.read_exact(&mut pf)?;
    let name = read_string(stream)?;
    Ok(ServerInit { width, height, pixel_format: PixelFormat::from_bytes(&pf), name })
}

/// Reads one server-to-client message. Raw pixels are read in the format `pf`.
pub fn read_server_message<R: Read>(
    r: &mut R,
    pf: &PixelFormat,
) -> Result<ServerMessage, ProtocolError> {
    match read_u8(r)? {
        0 => {
            read_u8(r)?; // padding
            let count = read_u16(r)?;
            let mut rects = Vec::with_capacity(usize::from(count));
            for _ in 0..count {
                rects.push(read_rect(r, pf)?);
            }
            Ok(ServerMessage::FramebufferUpdate(rects))
        }
        1 => {
            read_u8(r)?;
            let _first = read_u16(r)?;
            let count = read_u16(r)?;
            skip(r, u64::from(count) * 6)?;
            Ok(ServerMessage::ColourMap)
        }
        2 => Ok(ServerMessage::Bell),
        3 => {
            skip(r, 3)?;
            Ok(ServerMessage::CutText(read_string(r)?))
        }
        other => Err(ProtocolError::MessageType(other)),
    }
}

fn read_rect<R: Read>(r: &mut R, pf: &PixelFormat) -> Result<Rect, ProtocolError> {
    let x = read_u16(r)?;
    let y = read_u16(r)?;
    let width = read_u16(r)?;
    let height = read_u16(r)?;
    let content = match read_i32(r)? {
        encoding::RAW => {
            let len = usize::from(width) * usize::from(height) * pf.bytes_per_pixel();
            let mut pixels = vec![0u8; len];
            r.read_exact(&mut pixels)?;
            RectContent::Raw(pixels)
        }
        encoding::COPY_RECT => RectContent::CopyRect { src_x: read_u16(r)?, src_y: read_u16(r)? },
        encoding::DESKTOP_SIZE => RectContent::DesktopSize,
        other => return Err(ProtocolError::Encoding(other)),
    };
    Ok(Rect { x, y, width, height, content })
}

/// Client-to-server messages.
pub mod client {
    use super::PixelFormat;

    pub fn set_pixel_format(pf: PixelFormat) -> Vec<u8> {
        let mut m = vec![0, 0, 0, 0];
        m.extend_from_slice(&pf.to_bytes());
        m
    }

    pub fn set_encodings(encodings: &[i32]) -> Vec<u8> {
        let count = u16::try_from(encodings.len()).expect("a handful of encodings");
        let mut m = vec![2, 0];
        m.extend_from_slice(&count.to_be_bytes());
        for e in encodings {
            m.extend_from_slice(&e.to_be_bytes());
        }
        m
    }

    pub fn update_request(incremental: bool, x: u16, y: u16, width: u16, height: u16) -> Vec<u8> {
        let mut m = vec![3, u8::from(incremental)];
        for v in [x, y, width, height] {
            m.extend_from_slice(&v.to_be_bytes());
        }
        m
    }

    /// `buttons`: bit 0 left, bit 1 middle, bit 2 right.
    pub fn pointer_event(buttons: u8, x: u16, y: u16) -> Vec<u8> {
        let mut m = vec![5, buttons];
        m.extend_from_slice(&x.to_be_bytes());
        m.extend_from_slice(&y.to_be_bytes());
        m
    }
}

fn read_u8<R: Read>(r: &mut R) -> io::Result<u8> {
    let mut b = [0u8; 1];
    r.read_exact(&mut b)?;
    Ok(b[0])
}

fn read_u16<R: Read>(r: &mut R) -> io::Result<u16> {
    let mut b = [0u8; 2];
    r.read_exact(&mut b)?;
    Ok(u16::from_be_bytes(b))
}

fn read_u32<R: Read>(r: &mut R) -> io::Result<u32> {
    let mut b = [0u8; 4];
    r.read_exact(&mut b)?;
    Ok(u32::from_be_bytes(b))
}

fn read_i32<R: Read>(r: &mut R) -> io::Result<i32> {
    let mut b = [0u8; 4];
    r.read_exact(&mut b)?;
    Ok(i32::from_be_bytes(b))
}

/// A length-prefixed string; servers send short ones, longer ones are cut off.
fn read_string<R: Read>(r: &mut R) -> io::Result<String> {
    const LIMIT: u32 = 64 * 1024;
    let len = read_u32(r)?;
    let mut bytes = vec![0u8; len.min(LIMIT) as usize];
    r.read_exact(&mut bytes)?;
    skip(r, u64::from(len.saturating_sub(LIMIT)))?;
    Ok(String::from_utf8_lossy(&bytes).into_owned())
}

fn skip<R: Read>(r: &mut R, n: u64) -> io::Result<()> {
    let copied = io::copy(&mut r.take(n), &mut io::sink())?;
    if copied < n {
        return Err(io::ErrorKind::UnexpectedEof.into());
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;

    /// A scripted peer: reads come from `input`, writes are collected.
    struct Peer {
        input: Cursor<Vec<u8>>,
        written: Vec<u8>,
    }

    impl Read for Peer {
        fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
            self.input.read(buf)
        }
    }

    impl Write for Peer {
        fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
            self.written.extend_from_slice(buf);
            Ok(buf.len())
        }
        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    fn peer(input: Vec<u8>) -> Peer {
        Peer { input: Cursor::new(input), written: Vec::new() }
    }

    fn server_init(width: u16, height: u16, name: &str) -> Vec<u8> {
        let mut b = Vec::new();
        b.extend_from_slice(&width.to_be_bytes());
        b.extend_from_slice(&height.to_be_bytes());
        b.extend_from_slice(&PixelFormat::BGRX.to_bytes());
        b.extend_from_slice(&(name.len() as u32).to_be_bytes());
        b.extend_from_slice(name.as_bytes());
        b
    }

    #[test]
    fn handshake_without_authentication() {
        let mut input = b"RFB 003.008\n".to_vec();
        input.extend_from_slice(&[2, 2, 1]); // VNC auth and None offered
        input.extend_from_slice(&0u32.to_be_bytes());
        input.extend(server_init(1600, 480, "QEMU (nac)"));
        let mut p = peer(input);

        let init = handshake(&mut p).unwrap();

        assert_eq!(init.width, 1600);
        assert_eq!(init.height, 480);
        assert_eq!(init.name, "QEMU (nac)");
        assert_eq!(init.pixel_format, PixelFormat::BGRX);
        let mut expected = b"RFB 003.008\n".to_vec();
        expected.extend_from_slice(&[SECURITY_NONE, 1]);
        assert_eq!(p.written, expected);
    }

    #[test]
    fn handshake_reports_refusal_and_auth() {
        let mut input = b"RFB 003.008\n".to_vec();
        input.push(0);
        input.extend_from_slice(&4u32.to_be_bytes());
        input.extend_from_slice(b"busy");
        let err = handshake(&mut peer(input)).unwrap_err();
        assert!(matches!(err, ProtocolError::Refused(ref m) if m == "busy"), "{err}");

        let mut input = b"RFB 003.008\n".to_vec();
        input.extend_from_slice(&[1, 2]);
        let err = handshake(&mut peer(input)).unwrap_err();
        assert!(matches!(err, ProtocolError::AuthRequired(ref t) if t == &[2]), "{err}");

        let err = handshake(&mut peer(b"HTTP/1.1 400".to_vec())).unwrap_err();
        assert!(matches!(err, ProtocolError::NotRfb(_)), "{err}");
    }

    fn rect_header(x: u16, y: u16, w: u16, h: u16, enc: i32) -> Vec<u8> {
        let mut b = Vec::new();
        for v in [x, y, w, h] {
            b.extend_from_slice(&v.to_be_bytes());
        }
        b.extend_from_slice(&enc.to_be_bytes());
        b
    }

    #[test]
    fn framebuffer_update_with_all_encodings() {
        let mut msg = vec![0, 0];
        msg.extend_from_slice(&3u16.to_be_bytes());
        msg.extend(rect_header(1, 2, 2, 1, encoding::RAW));
        msg.extend_from_slice(&[10, 20, 30, 0, 40, 50, 60, 0]);
        msg.extend(rect_header(5, 6, 7, 8, encoding::COPY_RECT));
        msg.extend_from_slice(&[0, 1, 0, 2]);
        msg.extend(rect_header(0, 0, 1600, 480, encoding::DESKTOP_SIZE));

        let parsed = read_server_message(&mut Cursor::new(msg), &PixelFormat::BGRX).unwrap();

        let ServerMessage::FramebufferUpdate(rects) = parsed else { panic!("{parsed:?}") };
        assert_eq!(rects.len(), 3);
        assert_eq!(rects[0].content, RectContent::Raw(vec![10, 20, 30, 0, 40, 50, 60, 0]));
        assert_eq!((rects[0].x, rects[0].y, rects[0].width), (1, 2, 2));
        assert_eq!(rects[1].content, RectContent::CopyRect { src_x: 1, src_y: 2 });
        assert_eq!(rects[2].content, RectContent::DesktopSize);
        assert_eq!((rects[2].width, rects[2].height), (1600, 480));
    }

    #[test]
    fn other_server_messages() {
        let pf = PixelFormat::BGRX;
        let msg = read_server_message(&mut Cursor::new(vec![2]), &pf).unwrap();
        assert_eq!(msg, ServerMessage::Bell);

        let mut cut = vec![3, 0, 0, 0];
        cut.extend_from_slice(&2u32.to_be_bytes());
        cut.extend_from_slice(b"hi");
        let msg = read_server_message(&mut Cursor::new(cut), &pf).unwrap();
        assert_eq!(msg, ServerMessage::CutText("hi".into()));

        let mut map = vec![1, 0, 0, 0, 0, 1];
        map.extend_from_slice(&[0; 6]);
        let msg = read_server_message(&mut Cursor::new(map), &pf).unwrap();
        assert_eq!(msg, ServerMessage::ColourMap);

        let err = read_server_message(&mut Cursor::new(vec![9]), &pf).unwrap_err();
        assert!(matches!(err, ProtocolError::MessageType(9)));
    }

    #[test]
    fn unknown_encoding_and_truncation_are_errors() {
        let mut msg = vec![0, 0, 0, 1];
        msg.extend(rect_header(0, 0, 1, 1, 16));
        let err = read_server_message(&mut Cursor::new(msg), &PixelFormat::BGRX).unwrap_err();
        assert!(matches!(err, ProtocolError::Encoding(16)));

        let mut msg = vec![0, 0, 0, 1];
        msg.extend(rect_header(0, 0, 4, 4, encoding::RAW));
        msg.extend_from_slice(&[0; 10]);
        let err = read_server_message(&mut Cursor::new(msg), &PixelFormat::BGRX).unwrap_err();
        assert!(matches!(err, ProtocolError::Io(_)));
    }

    #[test]
    fn client_messages() {
        assert_eq!(
            client::update_request(true, 0, 0, 1600, 480),
            [3, 1, 0, 0, 0, 0, 6, 64, 1, 224]
        );
        assert_eq!(client::pointer_event(1, 800, 2), [5, 1, 3, 32, 0, 2]);
        assert_eq!(client::set_encodings(&[0, -223]), [2, 0, 0, 2, 0, 0, 0, 0, 255, 255, 255, 33]);
        let m = client::set_pixel_format(PixelFormat::BGRX);
        assert_eq!(m.len(), 20);
        assert_eq!(PixelFormat::from_bytes(m[4..].try_into().unwrap()), PixelFormat::BGRX);
    }

    #[test]
    fn pixel_decoding() {
        assert_eq!(PixelFormat::BGRX.decode(&[1, 2, 3, 0]), [3, 2, 1, 255]);
        let rgb565 = PixelFormat {
            bits_per_pixel: 16,
            depth: 16,
            big_endian: false,
            true_colour: true,
            red_max: 31,
            green_max: 63,
            blue_max: 31,
            red_shift: 11,
            green_shift: 5,
            blue_shift: 0,
        };
        rgb565.validate().unwrap();
        assert_eq!(rgb565.decode(&0xF800u16.to_le_bytes()), [255, 0, 0, 255]);
        assert_eq!(rgb565.decode(&0x07E0u16.to_le_bytes()), [0, 255, 0, 255]);
        let palette = PixelFormat { true_colour: false, ..PixelFormat::BGRX };
        assert!(palette.validate().is_err());
    }
}
