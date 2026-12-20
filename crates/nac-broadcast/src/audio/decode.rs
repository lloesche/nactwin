//! A live stream fetched and decoded: HTTP (with its ICY metadata taken out), MP3 or AAC in
//! ADTS frames, to stereo frames.
//!
//! The body is read on a thread of its own ([`Feed`]), the decoder reading from it: a server
//! that stops sending ends the stream after [`IDLE`], and a stream the player no longer wants
//! ends at once, never left waiting on the network. (A feeding thread stuck in a stalled read
//! ends when the server closes the connection; it holds nothing else.)

use std::io::{self, Read};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use symphonia::core::codecs::CodecParameters;
use symphonia::core::codecs::audio::AudioDecoderOptions;
use symphonia::core::errors::Error as DecodeError;
use symphonia::core::formats::{FormatOptions, FormatReader};
use symphonia::core::io::{MediaSourceStream, MediaSourceStreamOptions, ReadOnlySource};
use symphonia::default::formats::{AdtsReader, MpaReader};

use super::icy::IcyReader;
use crate::streams::{Codec, Stream};

/// How long a stream may send nothing before it counts as ended.
pub const IDLE: Duration = Duration::from_secs(10);
/// How often a waiting read looks whether the stream is still wanted.
const CHECK: Duration = Duration::from_millis(100);
/// How much of the body the feeding thread reads ahead (chunks of [`CHUNK`]).
const AHEAD: usize = 32;
const CHUNK: usize = 16 * 1024;

/// Whether the stream is no longer wanted.
pub type Cancelled = Arc<dyn Fn() -> bool + Send + Sync>;

/// What ended a stream.
#[derive(Debug, thiserror::Error)]
pub enum StreamError {
    #[error("fetching the stream: {0}")]
    Http(#[from] ureq::Error),
    #[error("starting the stream's reader: {0}")]
    Thread(io::Error),
    #[error("decoding the stream: {0}")]
    Decode(#[from] DecodeError),
    #[error("the stream has no audio track")]
    NoAudio,
}

/// Plays `stream`: passes its sound, as stereo frames (interleaved) with their rate, to
/// `deliver` until that returns false, the stream ends or stalls, or `cancelled` says it is no
/// longer wanted; each title the stream announces goes to `title`.
pub fn play(
    agent: &ureq::Agent,
    stream: &Stream,
    title: impl FnMut(String) + Send + 'static,
    cancelled: Cancelled,
    deliver: impl FnMut(&[f32], u32) -> bool,
) -> Result<(), StreamError> {
    let still_cancelled = Arc::clone(&cancelled);
    match decode_stream(agent, stream, title, cancelled, deliver) {
        Err(_) if still_cancelled() => Ok(()),
        other => other,
    }
}

fn decode_stream(
    agent: &ureq::Agent,
    stream: &Stream,
    title: impl FnMut(String) + Send + 'static,
    cancelled: Cancelled,
    mut deliver: impl FnMut(&[f32], u32) -> bool,
) -> Result<(), StreamError> {
    let response = agent.get(&stream.url).header("Icy-MetaData", "1").call()?;
    let interval = response
        .headers()
        .get("icy-metaint")
        .and_then(|value| value.to_str().ok()?.trim().parse().ok())
        .unwrap_or(0);
    let audio = IcyReader::new(response.into_body().into_reader(), interval, title);
    let feed = Feed::start(audio, cancelled).map_err(StreamError::Thread)?;
    let source = MediaSourceStream::new(
        Box::new(ReadOnlySource::new(Shared(Mutex::new(feed)))),
        MediaSourceStreamOptions::default(),
    );
    let mut format: Box<dyn FormatReader> = match stream.codec {
        Codec::Mp3 => Box::new(MpaReader::try_new(source, FormatOptions::default())?),
        Codec::Aac => Box::new(AdtsReader::try_new(source, FormatOptions::default())?),
    };
    let track = format.tracks().first().ok_or(StreamError::NoAudio)?;
    let Some(CodecParameters::Audio(parameters)) = &track.codec_params else {
        return Err(StreamError::NoAudio);
    };
    let mut decoder = symphonia::default::get_codecs()
        .make_audio_decoder(parameters, &AudioDecoderOptions::default())?;
    let mut samples: Vec<f32> = Vec::new();
    let mut stereo: Vec<f32> = Vec::new();
    while let Some(packet) = format.next_packet()? {
        let decoded = match decoder.decode(&packet) {
            Ok(decoded) => decoded,
            // a damaged frame is skipped, as players do
            Err(DecodeError::DecodeError(_)) => continue,
            Err(err) => return Err(err.into()),
        };
        let (rate, channels) = (decoded.spec().rate(), decoded.spec().channels().count());
        decoded.copy_to_vec_interleaved(&mut samples);
        to_stereo(&samples, channels, &mut stereo);
        if !deliver(&stereo, rate) {
            break;
        }
    }
    Ok(())
}

/// Interleaved frames of `channels` channels as stereo: mono doubled, more than two cut to the
/// first two.
fn to_stereo(samples: &[f32], channels: usize, stereo: &mut Vec<f32>) {
    stereo.clear();
    match channels {
        0 => {}
        1 => stereo.extend(samples.iter().flat_map(|&s| [s, s])),
        n => stereo.extend(samples.chunks_exact(n).flat_map(|frame| [frame[0], frame[1]])),
    }
}

/// A body read ahead on a thread of its own, read with a deadline.
struct Feed {
    chunks: Receiver<io::Result<Vec<u8>>>,
    chunk: Vec<u8>,
    at: usize,
    cancelled: Cancelled,
}

impl Feed {
    fn start(mut body: impl Read + Send + 'static, cancelled: Cancelled) -> io::Result<Self> {
        let (chunks, received) = mpsc::sync_channel(AHEAD);
        thread::Builder::new().name("radio stream".into()).spawn(move || {
            loop {
                let mut chunk = vec![0; CHUNK];
                let read = body.read(&mut chunk).map(|read| {
                    chunk.truncate(read);
                    chunk
                });
                let end = !matches!(&read, Ok(chunk) if !chunk.is_empty());
                // the reader gone: nobody wants the stream any more
                if chunks.send(read).is_err() || end {
                    return;
                }
            }
        })?;
        Ok(Feed { chunks: received, chunk: Vec::new(), at: 0, cancelled })
    }
}

impl Read for Feed {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let waiting = Instant::now();
        loop {
            if (self.cancelled)() {
                // Not ErrorKind::Interrupted: Read::read_exact and symphonia's
                // MediaSourceStream::read_buf_exact retry Interrupted in a loop.
                return Err(io::Error::new(
                    io::ErrorKind::ConnectionAborted,
                    "the stream is not wanted",
                ));
            }
            if self.at < self.chunk.len() {
                break;
            }
            match self.chunks.recv_timeout(CHECK) {
                Ok(chunk) => {
                    self.chunk = chunk?;
                    self.at = 0;
                    if self.chunk.is_empty() {
                        return Ok(0);
                    }
                }
                Err(RecvTimeoutError::Timeout) if waiting.elapsed() < IDLE => {}
                Err(RecvTimeoutError::Timeout) => {
                    return Err(io::Error::new(io::ErrorKind::TimedOut, "the stream stalled"));
                }
                Err(RecvTimeoutError::Disconnected) => return Ok(0),
            }
        }
        let n = buf.len().min(self.chunk.len() - self.at);
        buf[..n].copy_from_slice(&self.chunk[self.at..self.at + n]);
        self.at += n;
        Ok(n)
    }
}

/// A reader shared between threads as the decoder's source requires (it is only ever read
/// from one).
struct Shared<R>(Mutex<R>);

impl<R: Read> Read for Shared<R> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        self.0.get_mut().unwrap_or_else(std::sync::PoisonError::into_inner).read(buf)
    }
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicUsize, Ordering};

    use symphonia::core::io::ReadBytes;

    use super::*;

    fn wanted() -> Cancelled {
        Arc::new(|| false)
    }

    #[test]
    fn a_feed_passes_the_body_on() {
        let body: Vec<u8> = (0..100_000u32).map(|i| i as u8).collect();
        let mut feed = Feed::start(io::Cursor::new(body.clone()), wanted()).unwrap();
        let mut read = Vec::new();
        feed.read_to_end(&mut read).unwrap();
        assert_eq!(read, body);
    }

    #[test]
    fn a_feed_ends_when_unwanted_or_stalled() {
        /// A server that sends nothing until the test releases it.
        struct Silent(Receiver<()>);
        impl Read for Silent {
            fn read(&mut self, _: &mut [u8]) -> io::Result<usize> {
                let _ = self.0.recv();
                Ok(0)
            }
        }
        let (_release, wait) = mpsc::channel();
        let mut feed = Feed::start(Silent(wait), Arc::new(|| true)).unwrap();
        let started = Instant::now();
        let err = feed.read(&mut [0; 16]).unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::ConnectionAborted);
        assert!(started.elapsed() < Duration::from_secs(1), "at once");
    }

    #[test]
    fn cancelling_during_read_buf_exact_ends_promptly() {
        /// Delivers a short prefix so `read_buf_exact` loops for the rest, then ends cleanly.
        struct ShortPrefix(bool);
        impl Read for ShortPrefix {
            fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
                if !self.0 {
                    self.0 = true;
                    let prefix = [0xff, 0xfb, 0x90, 0x00];
                    let n = buf.len().min(prefix.len());
                    buf[..n].copy_from_slice(&prefix[..n]);
                    return Ok(n);
                }
                Ok(0)
            }
        }

        let checks = Arc::new(AtomicUsize::new(0));
        let count = Arc::clone(&checks);
        // Check 0 lets the 4-byte prefix through; checks 1..100 cancel the follow-up read
        // (capped at 100 so a regression to retryable Interrupted fails immediately instead
        // of spinning forever).
        let cancelled: Cancelled = Arc::new(move || {
            let n = count.fetch_add(1, Ordering::Relaxed);
            (1..100).contains(&n)
        });
        let feed = Feed::start(ShortPrefix(false), cancelled).unwrap();
        let mut source = MediaSourceStream::new(
            Box::new(ReadOnlySource::new(Shared(Mutex::new(feed)))),
            MediaSourceStreamOptions::default(),
        );

        let mut buf = [0u8; 16];
        let err = ReadBytes::read_buf_exact(&mut source, &mut buf).unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::ConnectionAborted);
        assert_eq!(checks.load(Ordering::Relaxed), 2);
    }

    #[test]
    fn any_channel_layout_becomes_stereo() {
        let mut stereo = Vec::new();
        to_stereo(&[0.1, 0.2], 1, &mut stereo);
        assert_eq!(stereo, [0.1, 0.1, 0.2, 0.2]);
        to_stereo(&[1.0, 2.0, 3.0, 4.0, 5.0, 6.0], 3, &mut stereo);
        assert_eq!(stereo, [1.0, 2.0, 4.0, 5.0]);
        to_stereo(&[1.0, 2.0], 2, &mut stereo);
        assert_eq!(stereo, [1.0, 2.0]);
    }
}
