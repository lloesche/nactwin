//! ICY metadata: what an Icecast or SHOUTcast stream says between its audio.
//!
//! A client that asks for it (`Icy-MetaData: 1`) gets, every `icy-metaint` bytes of audio, a
//! length byte (in units of 16 bytes) and that much metadata, `StreamTitle='…';` among it: the
//! title playing. [`IcyReader`] gives the audio alone and hands each new title on.

use std::io::{self, Read};

/// A stream's audio, its metadata taken out.
pub struct IcyReader<R> {
    inner: R,
    /// Audio bytes between two metadata blocks.
    interval: usize,
    /// Audio bytes left before the next block.
    left: usize,
    /// Takes each title as it changes.
    title: Box<dyn FnMut(String) + Send>,
    last: Option<String>,
}

impl<R: Read> IcyReader<R> {
    /// The audio of `inner`, which carries metadata every `interval` bytes (0: none).
    pub fn new(inner: R, interval: usize, title: impl FnMut(String) + Send + 'static) -> Self {
        IcyReader { inner, interval, left: interval, title: Box::new(title), last: None }
    }

    /// Reads and handles the metadata block that comes now.
    fn metadata(&mut self) -> io::Result<()> {
        let mut length = [0];
        self.inner.read_exact(&mut length)?;
        let mut block = vec![0; usize::from(length[0]) * 16];
        self.inner.read_exact(&mut block)?;
        if let Some(title) = stream_title(&block)
            && self.last.as_ref() != Some(&title)
        {
            self.last = Some(title.clone());
            (self.title)(title);
        }
        self.left = self.interval;
        Ok(())
    }
}

impl<R: Read> Read for IcyReader<R> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if self.interval == 0 {
            return self.inner.read(buf);
        }
        if self.left == 0 {
            self.metadata()?;
        }
        let wanted = buf.len().min(self.left);
        let read = self.inner.read(&mut buf[..wanted])?;
        self.left -= read;
        Ok(read)
    }
}

/// The title in a metadata block: `StreamTitle='Artist - Title';` (Latin-1 or UTF-8).
fn stream_title(block: &[u8]) -> Option<String> {
    let text = match std::str::from_utf8(block) {
        Ok(text) => text.to_owned(),
        Err(_) => block.iter().map(|&b| char::from(b)).collect(),
    };
    let start = text.find("StreamTitle='")? + "StreamTitle='".len();
    let rest = &text[start..];
    let end = rest.find("';").unwrap_or(rest.trim_end_matches('\0').len());
    let title = rest[..end].trim();
    (!title.is_empty()).then(|| title.to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::{Arc, Mutex};

    /// `audio` with a metadata block carrying `title` (or an empty one) every `interval` bytes.
    fn stream(audio: &[u8], interval: usize, titles: &[Option<&str>]) -> Vec<u8> {
        let mut out = Vec::new();
        for (chunk, title) in audio.chunks(interval).zip(titles.iter().cycle()) {
            out.extend_from_slice(chunk);
            if chunk.len() == interval {
                let text = title.map(|t| format!("StreamTitle='{t}';")).unwrap_or_default();
                let blocks = text.len().div_ceil(16);
                out.push(blocks as u8);
                let mut block = text.into_bytes();
                block.resize(blocks * 16, 0);
                out.extend(block);
            }
        }
        out
    }

    #[test]
    fn audio_comes_through_and_titles_are_told_once() {
        let audio: Vec<u8> = (0..70u8).collect();
        let titles = [Some("A - One"), None, Some("A - One"), Some("B - Two")];
        let raw = stream(&audio, 16, &titles);
        let heard = Arc::new(Mutex::new(Vec::new()));
        let told = Arc::clone(&heard);
        let mut reader =
            IcyReader::new(&raw[..], 16, move |title| told.lock().unwrap().push(title));
        let mut out = Vec::new();
        let mut buf = [0; 7];
        loop {
            match reader.read(&mut buf).unwrap() {
                0 => break,
                n => out.extend_from_slice(&buf[..n]),
            }
        }
        assert_eq!(out, audio);
        assert_eq!(*heard.lock().unwrap(), ["A - One", "B - Two"]);
    }

    #[test]
    fn without_metadata_the_stream_passes_unchanged() {
        let audio = b"plain audio".to_vec();
        let mut reader = IcyReader::new(&audio[..], 0, |_| panic!("no titles"));
        let mut out = Vec::new();
        reader.read_to_end(&mut out).unwrap();
        assert_eq!(out, audio);
        assert_eq!(stream_title(b"StreamTitle='Caf\xe9';\0\0"), Some("Café".into()));
        assert_eq!(stream_title(b"StreamUrl='x';"), None);
    }
}
