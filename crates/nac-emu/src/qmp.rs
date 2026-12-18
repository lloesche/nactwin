//! A small client for QMP, QEMU's JSON control protocol.

use std::io::{self, BufRead, BufReader, Write};
use std::net::{SocketAddr, TcpStream};
use std::time::Duration;

use serde_json::{Value, json};

#[derive(Debug, thiserror::Error)]
pub enum QmpError {
    #[error("QMP connection failed")]
    Io(#[from] io::Error),
    #[error("QMP sent something that isn't JSON")]
    Json(#[from] serde_json::Error),
    #[error("QMP closed the connection")]
    Closed,
    #[error("{command}: {description}")]
    Command { command: String, description: String },
}

/// A drive's input and output, counted by QEMU since it started.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BlockStats {
    /// The drive's id (`-drive id=…`), e.g. `nand`.
    pub drive: String,
    pub read: BlockTotal,
    pub written: BlockTotal,
}

/// Requests and their bytes, one way.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct BlockTotal {
    pub operations: u64,
    pub bytes: u64,
}

impl BlockStats {
    /// A drive of `query-blockstats`' reply; `None` for one without a name (a backing file's
    /// node).
    fn parse(drive: &Value) -> Option<Self> {
        let name = drive.get("device").and_then(Value::as_str).filter(|name| !name.is_empty())?;
        let stats = drive.get("stats")?;
        let count = |key: &str| stats.get(key).and_then(Value::as_u64).unwrap_or(0);
        Some(Self {
            drive: name.to_owned(),
            read: BlockTotal { operations: count("rd_operations"), bytes: count("rd_bytes") },
            written: BlockTotal { operations: count("wr_operations"), bytes: count("wr_bytes") },
        })
    }
}

/// A QMP session, past the capabilities negotiation.
pub struct Qmp {
    reader: BufReader<TcpStream>,
    writer: TcpStream,
}

impl Qmp {
    /// Connects and negotiates. `timeout` bounds the connection attempt and every reply.
    pub fn connect(addr: SocketAddr, timeout: Duration) -> Result<Self, QmpError> {
        let stream = TcpStream::connect_timeout(&addr, timeout)?;
        stream.set_read_timeout(Some(timeout))?;
        let mut qmp = Self { reader: BufReader::new(stream.try_clone()?), writer: stream };
        qmp.receive()?; // greeting
        qmp.execute("qmp_capabilities", None)?;
        Ok(qmp)
    }

    /// Runs `command` with optional arguments and returns its `return` value.
    pub fn execute(&mut self, command: &str, arguments: Option<Value>) -> Result<Value, QmpError> {
        let mut request = json!({ "execute": command });
        if let Some(arguments) = arguments {
            request["arguments"] = arguments;
        }
        self.writer.write_all(format!("{request}\n").as_bytes())?;
        let mut reply = self.receive()?;
        if let Some(error) = reply.get("error") {
            let description = error.get("desc").and_then(Value::as_str).unwrap_or("failed");
            return Err(QmpError::Command {
                command: command.into(),
                description: description.into(),
            });
        }
        Ok(reply["return"].take())
    }

    /// Saves the display as a PNG. The path is resolved by the QEMU process (see
    /// [`crate::QemuBackend::qemu_path`]).
    pub fn screendump(&mut self, qemu_path: &str) -> Result<(), QmpError> {
        self.execute("screendump", Some(json!({ "filename": qemu_path, "format": "png" })))?;
        Ok(())
    }

    /// Starts the CPUs, e.g. of a QEMU started with `-S`. Nothing happens if they run.
    pub fn resume(&mut self) -> Result<(), QmpError> {
        self.execute("cont", None)?;
        Ok(())
    }

    /// What each drive has read and written since QEMU started (`query-blockstats`).
    pub fn block_stats(&mut self) -> Result<Vec<BlockStats>, QmpError> {
        let reply = self.execute("query-blockstats", None)?;
        Ok(reply
            .as_array()
            .map(|drives| drives.iter().filter_map(BlockStats::parse).collect())
            .unwrap_or_default())
    }

    /// Stops QEMU at once.
    pub fn quit(&mut self) -> Result<(), QmpError> {
        self.execute("quit", None)?;
        Ok(())
    }

    /// The next message that isn't an asynchronous event.
    fn receive(&mut self) -> Result<Value, QmpError> {
        loop {
            let mut line = String::new();
            if self.reader.read_line(&mut line)? == 0 {
                return Err(QmpError::Closed);
            }
            let message: Value = serde_json::from_str(&line)?;
            if message.get("event").is_none() {
                return Ok(message);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use std::net::TcpListener;
    use std::thread;

    use super::*;

    /// A fake QEMU that answers each request with the next scripted reply, interleaving an event.
    fn serve(replies: &'static [&'static str]) -> (SocketAddr, thread::JoinHandle<Vec<String>>) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let server = thread::spawn(move || {
            let (stream, _) = listener.accept().unwrap();
            let mut reader = BufReader::new(stream.try_clone().unwrap());
            let mut writer = stream;
            writer.write_all(b"{\"QMP\": {\"version\": {}}}\n").unwrap();
            let mut requests = Vec::new();
            for reply in replies {
                let mut line = String::new();
                reader.read_line(&mut line).unwrap();
                requests.push(line.trim().to_owned());
                writer.write_all(b"{\"event\": \"RESUME\"}\n").unwrap();
                writer.write_all(format!("{reply}\n").as_bytes()).unwrap();
            }
            requests
        });
        (addr, server)
    }

    #[test]
    fn negotiates_skips_events_and_returns_results() {
        let (addr, server) = serve(&[
            r#"{"return": {}}"#,
            r#"{"return": {"running": true, "status": "running"}}"#,
            r#"{"error": {"class": "GenericError", "desc": "no such file"}}"#,
        ]);
        let mut qmp = Qmp::connect(addr, Duration::from_secs(5)).unwrap();
        assert_eq!(qmp.execute("query-status", None).unwrap()["running"], true);
        let err = qmp.screendump("/x.png").unwrap_err();
        assert_eq!(err.to_string(), "screendump: no such file");

        let requests = server.join().unwrap();
        assert_eq!(requests[0], r#"{"execute":"qmp_capabilities"}"#);
        assert_eq!(requests[1], r#"{"execute":"query-status"}"#);
        let screendump: Value = serde_json::from_str(&requests[2]).unwrap();
        assert_eq!(screendump["arguments"]["filename"], "/x.png");
    }

    #[test]
    fn reads_the_drives_block_statistics() {
        let (addr, server) = serve(&[
            r#"{"return": {}}"#,
            // One line, as QMP sends it.
            concat!(
                r#"{"return": ["#,
                r#"{"device": "nand", "qdev": "/machine/peripheral-anon/device[3]/virtio-backend","#,
                r#" "stats": {"rd_bytes": 4096, "wr_bytes": 512, "rd_operations": 2,"#,
                r#" "wr_operations": 1, "flush_operations": 9}},"#,
                r#"{"device": "", "node-name": "block123", "stats": {"rd_bytes": 1}},"#,
                r#"{"device": "emmc", "stats": {}}]}"#,
            ),
        ]);
        let mut qmp = Qmp::connect(addr, Duration::from_secs(5)).unwrap();
        let stats = qmp.block_stats().unwrap();
        assert_eq!(
            stats,
            [
                BlockStats {
                    drive: "nand".into(),
                    read: BlockTotal { operations: 2, bytes: 4096 },
                    written: BlockTotal { operations: 1, bytes: 512 },
                },
                BlockStats {
                    drive: "emmc".into(),
                    read: BlockTotal::default(),
                    written: BlockTotal::default(),
                },
            ]
        );
        assert_eq!(server.join().unwrap()[1], r#"{"execute":"query-blockstats"}"#);
    }
}
