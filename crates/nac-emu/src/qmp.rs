//! A small client for QMP, QEMU's JSON control protocol.

use std::io::{self, BufRead, BufReader, Read, Write};
use std::net::{SocketAddr, TcpStream};

use nac_link::deadline::{Deadline, DeadlineIo};
use serde_json::{Value, json};

/// Maximum length of a single QMP JSON line (newline included). Even a large `query-blockstats`
/// reply with many drives is a few kilobytes; 1 MiB leaves ample headroom while bounding memory.
const MAX_LINE: usize = 1024 * 1024;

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
    reader: BufReader<DeadlineIo<TcpStream>>,
}

impl Qmp {
    /// Connects and negotiates within `deadline`.
    pub fn connect(addr: SocketAddr, deadline: Deadline<'_>) -> Result<Self, QmpError> {
        let stream = deadline.connect(addr)?;
        let mut qmp = Self { reader: BufReader::new(deadline.io(stream)) };
        qmp.receive()?; // greeting
        qmp.execute("qmp_capabilities", None, deadline)?;
        Ok(qmp)
    }

    /// Runs `command` with optional arguments within `deadline` and returns its `return` value.
    pub fn execute(
        &mut self,
        command: &str,
        arguments: Option<Value>,
        deadline: Deadline<'_>,
    ) -> Result<Value, QmpError> {
        let mut request = json!({ "execute": command });
        if let Some(arguments) = arguments {
            request["arguments"] = arguments;
        }
        self.reader.get_mut().set_deadline(deadline);
        self.reader.get_mut().write_all(format!("{request}\n").as_bytes())?;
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

    /// Saves the display as a PNG at the absolute host path `path`.
    pub fn screendump(&mut self, path: &str, deadline: Deadline<'_>) -> Result<(), QmpError> {
        self.execute("screendump", Some(json!({ "filename": path, "format": "png" })), deadline)?;
        Ok(())
    }

    /// Starts the CPUs, e.g. of a QEMU started with `-S`. Nothing happens if they run.
    pub fn resume(&mut self, deadline: Deadline<'_>) -> Result<(), QmpError> {
        self.execute("cont", None, deadline)?;
        Ok(())
    }

    /// What each drive has read and written since QEMU started (`query-blockstats`).
    pub fn block_stats(&mut self, deadline: Deadline<'_>) -> Result<Vec<BlockStats>, QmpError> {
        let reply = self.execute("query-blockstats", None, deadline)?;
        Ok(reply
            .as_array()
            .map(|drives| drives.iter().filter_map(BlockStats::parse).collect())
            .unwrap_or_default())
    }

    /// Stops QEMU at once.
    pub fn quit(&mut self, deadline: Deadline<'_>) -> Result<(), QmpError> {
        self.execute("quit", None, deadline)?;
        Ok(())
    }

    /// Hot-plugs a `usb-redir` device named `id` onto the machine's USB controller
    /// ([`crate::usb::BUS`]), backed by a TCP socket chardev connected to `addr`.
    ///
    /// If adding the USB device fails after creating the chardev, the chardev is removed before
    /// returning the error so no orphaned backend remains in QEMU.
    pub fn attach_usb_redir(
        &mut self,
        id: &str,
        addr: SocketAddr,
        deadline: Deadline<'_>,
    ) -> Result<(), QmpError> {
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
            deadline,
        )?;
        let added = self.execute(
            "device_add",
            Some(json!({
                "driver": "usb-redir",
                "id": id,
                "bus": crate::usb::BUS,
                "chardev": id,
            })),
            deadline,
        );
        if let Err(err) = added {
            // Only remove the chardev when QEMU returned a clean QMP command error; on transport
            // or JSON errors the stream may already be desynced or closed.
            if matches!(err, QmpError::Command { .. }) {
                let _ = self.execute("chardev-remove", Some(json!({ "id": id })), deadline);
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
    pub fn detach_usb_redir(&mut self, id: &str, deadline: Deadline<'_>) -> Result<(), QmpError> {
        self.execute("device_del", Some(json!({ "id": id })), deadline)?;
        Ok(())
    }

    /// Forwards `listen` on the host to the head unit's SSH port over the telematics box's
    /// user-mode network (`atb-net`) at runtime.
    pub fn add_ssh_forward(
        &mut self,
        listen: SocketAddr,
        deadline: Deadline<'_>,
    ) -> Result<(), QmpError> {
        let reply = self.hmp_command(ssh_hostfwd_add_command(listen), deadline)?;
        if !reply.is_empty() {
            return Err(QmpError::Command {
                command: "human-monitor-command".into(),
                description: reply,
            });
        }
        Ok(())
    }

    /// Stops a runtime SSH forward previously added with [`add_ssh_forward`](Self::add_ssh_forward).
    pub fn remove_ssh_forward(
        &mut self,
        listen: SocketAddr,
        deadline: Deadline<'_>,
    ) -> Result<(), QmpError> {
        let reply = self.hmp_command(ssh_hostfwd_remove_command(listen), deadline)?;
        // QEMU prints `host forwarding rule for tcp:<listen> removed` on success.
        let expected = format!("host forwarding rule for tcp:{listen} removed");
        if !reply.is_empty() && reply != expected {
            return Err(QmpError::Command {
                command: "human-monitor-command".into(),
                description: reply,
            });
        }
        Ok(())
    }

    /// Runs a QEMU monitor command through `human-monitor-command` and returns its trimmed text
    /// output (empty when the command printed nothing).
    fn hmp_command(
        &mut self,
        command_line: String,
        deadline: Deadline<'_>,
    ) -> Result<String, QmpError> {
        let reply = self.execute(
            "human-monitor-command",
            Some(json!({ "command-line": command_line })),
            deadline,
        )?;
        Ok(reply.as_str().map(str::trim).unwrap_or_default().to_owned())
    }

    /// The next message that isn't an asynchronous event, within the reader's active deadline.
    fn receive(&mut self) -> Result<Value, QmpError> {
        loop {
            self.reader.get_ref().deadline().check()?;
            let mut line = String::new();
            let read = (&mut self.reader).take(MAX_LINE as u64 + 1).read_line(&mut line)?;
            if read == 0 {
                return Err(QmpError::Closed);
            }
            if line.len() > MAX_LINE {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    format!("QMP reply exceeded {MAX_LINE} bytes"),
                )
                .into());
            }
            let message: Value = serde_json::from_str(&line)?;
            if message.get("event").is_none() {
                return Ok(message);
            }
        }
    }
}

/// Builds the QEMU monitor command line adding a TCP forward on the telematics box's user-mode
/// network from `listen` on the host to the head unit's SSH port.
pub fn ssh_hostfwd_add_command(listen: SocketAddr) -> String {
    format!(
        "hostfwd_add {} tcp:{listen}-{}:{}",
        crate::atb::NETDEV_ID,
        nac_atb::network::HEAD_UNIT_ADDRESS,
        nac_atb::network::SSH_PORT,
    )
}

/// Builds the QEMU monitor command line removing a TCP forward previously added by
/// [`ssh_hostfwd_add_command`].
pub fn ssh_hostfwd_remove_command(listen: SocketAddr) -> String {
    format!("hostfwd_remove {} tcp:{listen}", crate::atb::NETDEV_ID)
}

#[cfg(test)]
mod tests {
    use std::net::TcpListener;
    use std::thread;
    use std::time::{Duration, Instant};

    use nac_link::deadline::{Stop, stopped};
    use nac_link::testing::{accept, accept_within};

    use super::*;

    /// A fake QEMU that answers each request with the next scripted reply, interleaving an event.
    fn serve(replies: &'static [&'static str]) -> (SocketAddr, thread::JoinHandle<Vec<String>>) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let server = thread::spawn(move || {
            let stream = accept(&listener);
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
        let d = Deadline::after(Duration::from_secs(5));
        let mut qmp = Qmp::connect(addr, d).unwrap();
        assert_eq!(qmp.execute("query-status", None, d).unwrap()["running"], true);
        let err = qmp.screendump("/x.png", d).unwrap_err();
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
        let d = Deadline::after(Duration::from_secs(5));
        let mut qmp = Qmp::connect(addr, d).unwrap();
        let stats = qmp.block_stats(d).unwrap();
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
        let d = Deadline::after(Duration::from_secs(5));
        let mut qmp = Qmp::connect(addr, d).unwrap();
        let target: SocketAddr = "127.0.0.1:41234".parse().unwrap();
        qmp.attach_usb_redir("nac-usb-1", target, d).unwrap();
        qmp.detach_usb_redir("nac-usb-1", d).unwrap();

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
        let d = Deadline::after(Duration::from_secs(5));
        let mut qmp = Qmp::connect(addr, d).unwrap();
        let target: SocketAddr = "127.0.0.1:41235".parse().unwrap();
        let err = qmp.attach_usb_redir("nac-usb-2", target, d).unwrap_err();
        assert_eq!(err.to_string(), "device_add: bus usb.0 full");
        let requests = server.join().unwrap();
        let rm: Value = serde_json::from_str(&requests[3]).unwrap();
        assert_eq!(rm["execute"], "chardev-remove");
        assert_eq!(rm["arguments"]["id"], "nac-usb-2");
    }

    #[test]
    fn a_silent_server_times_out_and_stops_promptly() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let server = thread::spawn(move || {
            // Kept open; a client that gives up while it connects may never arrive.
            [(); 2].map(|()| accept_within(&listener, Duration::from_secs(5)))
        });

        let start = Instant::now();
        let err = Qmp::connect(addr, Deadline::after(Duration::from_millis(250))).err().unwrap();
        let QmpError::Io(io_err) = err else { panic!("expected Io, got {err:?}") };
        assert_eq!(io_err.kind(), io::ErrorKind::TimedOut);
        assert!(!stopped(&io_err));
        assert!(start.elapsed() < Duration::from_secs(2), "{:?}", start.elapsed());

        let stop = Stop::default();
        let stopper = stop.clone();
        let trigger = thread::spawn(move || {
            thread::sleep(Duration::from_millis(50));
            stopper.stop();
        });
        let start = Instant::now();
        let err = Qmp::connect(addr, Deadline::after(Duration::from_secs(30)).with_stop(&stop))
            .err()
            .unwrap();
        let QmpError::Io(io_err) = err else { panic!("expected Io, got {err:?}") };
        assert!(stopped(&io_err), "expected stopped error, got {io_err:?}");
        assert!(start.elapsed() < Duration::from_secs(2), "{:?}", start.elapsed());
        trigger.join().unwrap();
        drop(server.join().unwrap());
    }

    #[test]
    fn continuous_events_cannot_extend_a_qmp_deadline() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let done = Stop::default();
        let server_done = done.clone();
        let server = thread::spawn(move || {
            let stream = accept(&listener);
            let mut reader = BufReader::new(stream.try_clone().unwrap());
            let mut writer = stream;
            writer.write_all(b"{\"QMP\": {\"version\": {}}}\n").unwrap();
            let mut line = String::new();
            reader.read_line(&mut line).unwrap();
            writer.write_all(b"{\"return\": {}}\n").unwrap();
            // After negotiation, spam events forever without ever replying to the command.
            line.clear();
            let _ = reader.read_line(&mut line);
            while !server_done.is_stopped() {
                if writer.write_all(b"{\"event\": \"RESUME\"}\n").is_err() {
                    break;
                }
                thread::sleep(Duration::from_millis(25));
            }
        });

        let mut qmp = Qmp::connect(addr, Deadline::after(Duration::from_secs(5))).unwrap();
        let start = Instant::now();
        let err = qmp
            .execute("query-status", None, Deadline::after(Duration::from_millis(250)))
            .unwrap_err();
        let QmpError::Io(io_err) = err else { panic!("expected Io, got {err:?}") };
        assert_eq!(io_err.kind(), io::ErrorKind::TimedOut);
        assert!(start.elapsed() < Duration::from_secs(2), "{:?}", start.elapsed());
        done.stop();
        server.join().unwrap();
    }

    #[test]
    fn an_oversized_qmp_reply_is_rejected() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let server = thread::spawn(move || {
            // 1. Unterminated stream exceeding MAX_LINE.
            let mut writer = accept(&listener);
            let chunk = vec![b'x'; 64 * 1024];
            for _ in 0..((MAX_LINE / chunk.len()) + 2) {
                if writer.write_all(&chunk).is_err() {
                    break;
                }
            }
            drop(writer);
            // 2. Single newline-terminated line whose length exceeds MAX_LINE by 1 byte.
            let mut writer = accept(&listener);
            let mut line = vec![b'y'; MAX_LINE];
            line.push(b'\n');
            let _ = writer.write_all(&line);
        });

        let err = Qmp::connect(addr, Deadline::after(Duration::from_secs(5))).err().unwrap();
        let QmpError::Io(io_err) = err else { panic!("expected Io, got {err:?}") };
        assert_eq!(io_err.kind(), io::ErrorKind::InvalidData);

        let err = Qmp::connect(addr, Deadline::after(Duration::from_secs(5))).err().unwrap();
        let QmpError::Io(io_err) = err else { panic!("expected Io, got {err:?}") };
        assert_eq!(io_err.kind(), io::ErrorKind::InvalidData);
        server.join().unwrap();
    }

    #[test]
    fn formats_ssh_hostfwd_commands_for_loopback_and_lan() {
        let local: SocketAddr = "127.0.0.1:2222".parse().unwrap();
        let lan: SocketAddr = "0.0.0.0:2222".parse().unwrap();
        let guest = nac_atb::network::HEAD_UNIT_ADDRESS;
        let ssh = nac_atb::network::SSH_PORT;

        assert_eq!(
            ssh_hostfwd_add_command(local),
            format!("hostfwd_add atb-net tcp:127.0.0.1:2222-{guest}:{ssh}")
        );
        assert_eq!(ssh_hostfwd_remove_command(local), "hostfwd_remove atb-net tcp:127.0.0.1:2222");
        assert_eq!(
            ssh_hostfwd_add_command(lan),
            format!("hostfwd_add atb-net tcp:0.0.0.0:2222-{guest}:{ssh}")
        );
        assert_eq!(ssh_hostfwd_remove_command(lan), "hostfwd_remove atb-net tcp:0.0.0.0:2222");
    }

    #[test]
    fn adds_and_removes_ssh_forwards_over_hmp_and_surfaces_hmp_errors() {
        let (addr, server) = serve(&[
            r#"{"return": {}}"#,
            r#"{"return": ""}"#,
            r#"{"return": "host forwarding rule for tcp:127.0.0.1:2222 removed\r\n"}"#,
            r#"{"return": ""}"#,
            r#"{"return": "Could not set up host forwarding rule\r\n"}"#,
            r#"{"return": "Rule 'tcp:127.0.0.1:2222' not found\r\n"}"#,
        ]);
        let d = Deadline::after(Duration::from_secs(5));
        let mut qmp = Qmp::connect(addr, d).unwrap();
        let local: SocketAddr = "127.0.0.1:2222".parse().unwrap();
        let lan: SocketAddr = "0.0.0.0:2223".parse().unwrap();

        qmp.add_ssh_forward(local, d).unwrap();
        qmp.remove_ssh_forward(local, d).unwrap();
        qmp.add_ssh_forward(lan, d).unwrap();
        let err = qmp.add_ssh_forward(local, d).unwrap_err();
        assert_eq!(err.to_string(), "human-monitor-command: Could not set up host forwarding rule");
        let rm_err = qmp.remove_ssh_forward(local, d).unwrap_err();
        assert_eq!(
            rm_err.to_string(),
            "human-monitor-command: Rule 'tcp:127.0.0.1:2222' not found"
        );

        let requests = server.join().unwrap();
        let cmd = |req: &str| {
            let v: Value = serde_json::from_str(req).unwrap();
            assert_eq!(v["execute"], "human-monitor-command");
            v["arguments"]["command-line"].as_str().unwrap().to_owned()
        };
        assert_eq!(cmd(&requests[1]), ssh_hostfwd_add_command(local));
        assert_eq!(cmd(&requests[2]), ssh_hostfwd_remove_command(local));
        assert_eq!(cmd(&requests[3]), ssh_hostfwd_add_command(lan));
        assert_eq!(cmd(&requests[4]), ssh_hostfwd_add_command(local));
        assert_eq!(cmd(&requests[5]), ssh_hostfwd_remove_command(local));
    }
}
