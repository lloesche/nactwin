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
        stream.set_write_timeout(Some(timeout))?;
        let mut qmp = Self { reader: BufReader::new(stream.try_clone()?), writer: stream };
        qmp.receive()?; // greeting
        qmp.execute("qmp_capabilities", None)?;
        Ok(qmp)
    }

    /// Changes the read and write timeouts on an established QMP session (useful when callers
    /// want a short connect timeout for shutdown responsiveness but a longer command timeout).
    pub fn set_timeout(&self, timeout: Duration) -> Result<(), QmpError> {
        self.reader.get_ref().set_read_timeout(Some(timeout))?;
        self.writer.set_write_timeout(Some(timeout))?;
        Ok(())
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

    /// Hot-plugs a `usb-redir` device named `id` onto the machine's USB controller
    /// ([`crate::usb::BUS`]), backed by a TCP socket chardev connected to `addr`.
    ///
    /// If adding the USB device fails after creating the chardev, the chardev is removed before
    /// returning the error so no orphaned backend remains in QEMU.
    pub fn attach_usb_redir(&mut self, id: &str, addr: SocketAddr) -> Result<(), QmpError> {
        self.execute(
            "chardev-add",
            Some(json!({
                "id": id,
                "backend": {
                    "type": "socket",
                    "data": {
                        "addr": {
                            "type": "inet",
                            "data": {
                                "host": addr.ip().to_string(),
                                "port": addr.port().to_string(),
                            }
                        },
                        "server": false
                    }
                }
            })),
        )?;
        let added = self.execute(
            "device_add",
            Some(json!({
                "driver": "usb-redir",
                "id": id,
                "bus": crate::usb::BUS,
                "chardev": id,
            })),
        );
        if let Err(err) = added {
            // Only remove the chardev when QEMU returned a clean QMP command error; on transport
            // or JSON errors the stream may already be desynced or closed.
            if matches!(err, QmpError::Command { .. }) {
                let _ = self.execute("chardev-remove", Some(json!({ "id": id })));
            }
            return Err(err);
        }
        Ok(())
    }

    /// Hot-unplugs a `usb-redir` device previously added with
    /// [`attach_usb_redir`](Self::attach_usb_redir).
    ///
    /// QEMU's `usb-redir` unrealize calls `qemu_chr_fe_deinit(&cs, true)`, which removes the
    /// backing socket chardev automatically once `device_del` completes.
    pub fn detach_usb_redir(&mut self, id: &str) -> Result<(), QmpError> {
        self.execute("device_del", Some(json!({ "id": id })))?;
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

    #[test]
    fn attaches_and_detaches_usb_redir_devices() {
        let (addr, server) = serve(&[
            r#"{"return": {}}"#, // qmp_capabilities
            r#"{"return": {}}"#, // chardev-add
            r#"{"return": {}}"#, // device_add
            r#"{"return": {}}"#, // device_del
        ]);
        let mut qmp = Qmp::connect(addr, Duration::from_secs(5)).unwrap();
        let target: SocketAddr = "127.0.0.1:41234".parse().unwrap();
        qmp.attach_usb_redir("nac-usb-1", target).unwrap();
        qmp.detach_usb_redir("nac-usb-1").unwrap();

        let requests = server.join().unwrap();
        let chardev: Value = serde_json::from_str(&requests[1]).unwrap();
        assert_eq!(chardev["execute"], "chardev-add");
        assert_eq!(chardev["arguments"]["id"], "nac-usb-1");
        assert_eq!(chardev["arguments"]["backend"]["data"]["addr"]["data"]["port"], "41234");
        assert_eq!(chardev["arguments"]["backend"]["data"]["server"], false);

        let device: Value = serde_json::from_str(&requests[2]).unwrap();
        assert_eq!(device["execute"], "device_add");
        assert_eq!(device["arguments"]["driver"], "usb-redir");
        assert_eq!(device["arguments"]["bus"], crate::usb::BUS);
        assert_eq!(device["arguments"]["chardev"], "nac-usb-1");

        let del: Value = serde_json::from_str(&requests[3]).unwrap();
        assert_eq!(del["execute"], "device_del");
        assert_eq!(del["arguments"]["id"], "nac-usb-1");
    }

    #[test]
    fn rolls_back_chardev_when_usb_device_add_fails() {
        let (addr, server) = serve(&[
            r#"{"return": {}}"#,
            r#"{"return": {}}"#,
            r#"{"error": {"class": "GenericError", "desc": "bus usb.0 full"}}"#,
            r#"{"return": {}}"#,
        ]);
        let mut qmp = Qmp::connect(addr, Duration::from_secs(5)).unwrap();
        let target: SocketAddr = "127.0.0.1:41235".parse().unwrap();
        let err = qmp.attach_usb_redir("nac-usb-2", target).unwrap_err();
        assert_eq!(err.to_string(), "device_add: bus usb.0 full");
        let requests = server.join().unwrap();
        let rm: Value = serde_json::from_str(&requests[3]).unwrap();
        assert_eq!(rm["execute"], "chardev-remove");
        assert_eq!(rm["arguments"]["id"], "nac-usb-2");
    }
}
