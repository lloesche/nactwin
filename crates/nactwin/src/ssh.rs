//! Runtime SSH port forwarding for the running local emulator.
//!
//! Nothing is forwarded automatically when the head unit starts. When the user clicks
//! `"Start SSH forwarding"` in the sidebar, a short background worker picks an unused loopback
//! port and asks QEMU over QMP (`human-monitor-command` → `hostfwd_add` on `atb-net`) to forward
//! that port to the rooted guest's SSH server, binding `127.0.0.1` by default or `0.0.0.0` when
//! `"Expose SSH on LAN"` is checked. Clicking `"Stop SSH forwarding"` removes the rule via
//! `hostfwd_remove`, and stopping the machine clears the state immediately.
//!
//! The UI thread never blocks on TCP connections or QMP retries, and local port selection only
//! ever binds `127.0.0.1:0` (never `0.0.0.0`) so probes and tests never trigger host firewall
//! prompts.

use std::io;
use std::net::{Ipv4Addr, SocketAddr, SocketAddrV4, TcpListener};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, TryRecvError};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use eframe::egui::{self, RichText, Ui};
use nac_emu::qmp::{Qmp, QmpError};
use nac_link::Deadline;

use crate::error_chain;
use crate::ui::{ERROR_TEXT, optional_row};

/// How long we retry connecting to QEMU's single-client QMP port when it is momentarily busy with
/// the activity monitor or USB passthrough.
const QMP_RETRY_WINDOW: Duration = Duration::from_secs(3);
/// Per-attempt QMP connect timeout (kept short so cancellation and app drop never stall).
const QMP_CONNECT_TIMEOUT: Duration = Duration::from_millis(250);
/// Command timeout once a QMP session is open.
const QMP_COMMAND_TIMEOUT: Duration = Duration::from_secs(2);
/// Pause between QMP connection retries.
const QMP_RETRY_PAUSE: Duration = Duration::from_millis(100);

/// A single runtime SSH forwarding command sent to QEMU's monitor.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SshOp {
    Add(SocketAddr),
    Remove(SocketAddr),
}

impl SshOp {
    fn addr(self) -> SocketAddr {
        match self {
            Self::Add(addr) | Self::Remove(addr) => addr,
        }
    }
}

/// Current state of runtime SSH port forwarding for the running machine.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum SshForwardState {
    #[default]
    Stopped,
    Starting,
    Active(SocketAddr),
    Stopping(SocketAddr),
}

impl SshForwardState {
    /// The host address currently forwarded to the guest's SSH server, if active.
    pub fn active(self) -> Option<SocketAddr> {
        match self {
            Self::Active(addr) => Some(addr),
            Self::Stopped | Self::Starting | Self::Stopping(_) => None,
        }
    }

    /// Whether a QMP add/remove request is currently in flight.
    pub fn is_busy(self) -> bool {
        matches!(self, Self::Starting | Self::Stopping(_))
    }
}

/// UI interaction emitted by [`SshForward::show_controls`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum SshUiEvent {
    SetExposeLan(bool),
    Start,
    Stop,
}
/// Callback that executes a single QMP SSH forward add/remove operation on a background thread.
pub type SshExecutor =
    Arc<dyn Fn(SocketAddr, SshOp, &AtomicBool) -> Result<(), String> + Send + Sync>;

struct OpOutcome {
    op: SshOp,
    result: Result<(), String>,
}

struct PendingOp {
    generation: u64,
    cancel: Arc<AtomicBool>,
    rx: Receiver<OpOutcome>,
    handle: JoinHandle<()>,
}

/// Non-blocking controller for runtime QEMU SSH forwarding (`hostfwd_add` / `hostfwd_remove`).
pub struct SshForward {
    target: Option<SocketAddr>,
    state: SshForwardState,
    error: Option<String>,
    generation: u64,
    pending: Option<PendingOp>,
    wake: Arc<dyn Fn() + Send + Sync>,
    exec: SshExecutor,
}

impl SshForward {
    /// Creates a controller that talks to QEMU over QMP and calls `wake` when a background
    /// add/remove finishes so the UI repaints.
    pub fn new(wake: impl Fn() + Send + Sync + 'static) -> Self {
        Self::with_executor(wake, Arc::new(run_qmp_ssh))
    }

    /// Creates a controller with a custom executor (for headless tests without a real QEMU).
    pub fn with_executor(wake: impl Fn() + Send + Sync + 'static, exec: SshExecutor) -> Self {
        Self {
            target: None,
            state: SshForwardState::Stopped,
            error: None,
            generation: 0,
            pending: None,
            wake: Arc::new(wake),
            exec,
        }
    }

    pub fn state(&self) -> SshForwardState {
        self.state
    }

    pub fn error(&self) -> Option<&str> {
        self.error.as_deref()
    }

    /// Replaces the QMP executor (for headless tests without a real QEMU).
    pub(crate) fn set_executor(&mut self, exec: SshExecutor) {
        self.exec = exec;
    }

    /// Syncs the controller with the running machine's QMP endpoint (`None` when stopped,
    /// switching off, attached externally, or running without a telematics box) and polls any
    /// in-flight background worker without blocking.
    pub fn sync(&mut self, qmp: Option<SocketAddr>) {
        if self.target != qmp {
            self.target = qmp;
            self.generation = self.generation.wrapping_add(1);
            self.state = SshForwardState::Stopped;
            self.error = None;
            if let Some(pending) = self.pending.take() {
                // Signal cancellation and let the short-lived QMP thread finish without blocking
                // the UI frame.
                pending.cancel.store(true, Ordering::SeqCst);
            }
            return;
        }
        let outcome = match self.pending.as_ref().map(|p| p.rx.try_recv()) {
            None | Some(Err(TryRecvError::Empty)) => return,
            Some(Ok(outcome)) => Ok(outcome),
            Some(Err(TryRecvError::Disconnected)) => Err(()),
        };
        let Some(pending) = self.pending.take() else {
            return;
        };
        let _ = pending.handle.join();
        if pending.generation != self.generation {
            return;
        }
        match outcome {
            Ok(OpOutcome { op: SshOp::Add(addr), result: Ok(()) }) => {
                log::info!(
                    "ssh: forwarding {addr} to head unit port {}",
                    nac_atb::network::SSH_PORT
                );
                self.state = SshForwardState::Active(addr);
                self.error = None;
            }
            Ok(OpOutcome { op: SshOp::Add(addr), result: Err(err) }) => {
                log::warn!("ssh: failed to start forwarding on {addr}: {err}");
                self.state = SshForwardState::Stopped;
                self.error = Some(format!("Could not start SSH forwarding: {err}"));
            }
            Ok(OpOutcome { op: SshOp::Remove(addr), result: Ok(()) }) => {
                log::info!("ssh: stopped forwarding on {addr}");
                self.state = SshForwardState::Stopped;
                self.error = None;
            }
            Ok(OpOutcome { op: SshOp::Remove(addr), result: Err(err) }) => {
                log::warn!("ssh: failed to stop forwarding on {addr}: {err}");
                self.state = SshForwardState::Active(addr);
                self.error = Some(format!("Could not stop SSH forwarding: {err}"));
            }
            Err(()) => {
                self.state = SshForwardState::Stopped;
                self.error = Some("SSH forwarding worker exited unexpectedly.".into());
            }
        }
    }

    /// Starts forwarding a fresh host port to the head unit's SSH server, binding `127.0.0.1`
    /// unless `expose_lan` is true (`0.0.0.0`).
    pub fn start(&mut self, expose_lan: bool) {
        if self.state != SshForwardState::Stopped {
            return;
        }
        let Some(qmp) = self.target else {
            self.error = Some("Start the head unit before starting SSH forwarding.".into());
            return;
        };
        let port = match pick_free_loopback_port() {
            Ok(port) => port,
            Err(err) => {
                self.error = Some(format!("Could not pick a free SSH port: {err}"));
                return;
            }
        };
        let bind = if expose_lan { Ipv4Addr::UNSPECIFIED } else { Ipv4Addr::LOCALHOST };
        let listen = SocketAddr::V4(SocketAddrV4::new(bind, port));
        self.state = SshForwardState::Starting;
        self.error = None;
        self.spawn_op(qmp, SshOp::Add(listen));
    }

    /// Stops the active SSH forward on the running machine.
    pub fn stop(&mut self) {
        let SshForwardState::Active(listen) = self.state else {
            return;
        };
        let Some(qmp) = self.target else {
            self.state = SshForwardState::Stopped;
            return;
        };
        self.state = SshForwardState::Stopping(listen);
        self.error = None;
        self.spawn_op(qmp, SshOp::Remove(listen));
    }

    /// Renders the sidebar SSH controls (`Expose SSH on LAN` checkbox + `Start/Stop SSH
    /// forwarding` button, plus the active port, copyable command, or last error).
    pub(crate) fn show_controls(
        &self,
        ui: &mut Ui,
        expose_lan: bool,
        attached: bool,
        telematics_box: bool,
        machine_running: bool,
    ) -> Vec<SshUiEvent> {
        let mut events = Vec::new();
        let state = self.state;
        let lan_disabled = if !telematics_box {
            Some(
                "Unavailable without a telematics box (--no-atb): SSH is forwarded over the \
                 telematics box's link.",
            )
        } else if state != SshForwardState::Stopped {
            Some("Stop SSH forwarding to change whether it listens on the LAN.")
        } else {
            None
        };
        let (button_label, button_hover, button_disabled) = match state {
            SshForwardState::Stopped => (
                "Start SSH forwarding",
                "Forward a local port to the rooted head unit's SSH/SFTP server (port 22) without \
                 restarting.",
                if !telematics_box {
                    Some(
                        "Unavailable without a telematics box (--no-atb): SSH is forwarded over \
                         the telematics box's link.",
                    )
                } else if attached {
                    Some("Unavailable when attached to an external emulator.")
                } else if !machine_running {
                    Some("Start the head unit before starting SSH forwarding.")
                } else {
                    None
                },
            ),
            SshForwardState::Starting => (
                "Starting SSH...",
                "Starting SSH forwarding...",
                Some("Starting SSH forwarding..."),
            ),
            SshForwardState::Active(_) => {
                ("Stop SSH forwarding", "Close the forwarded SSH port on this PC.", None)
            }
            SshForwardState::Stopping(_) => (
                "Stopping SSH...",
                "Stopping SSH forwarding...",
                Some("Stopping SSH forwarding..."),
            ),
        };

        ui.horizontal_wrapped(|ui| {
            let mut lan = expose_lan;
            let lan_tooltip = lan_disabled.unwrap_or(
                "Off (default): SSH listens on this PC only (127.0.0.1). On: listens on all \
                 network interfaces (0.0.0.0). Warning: root has no password, so anyone on the \
                 local network can log in as root.",
            );
            if ui
                .add_enabled(
                    lan_disabled.is_none(),
                    egui::Checkbox::new(&mut lan, "Expose SSH on LAN"),
                )
                .on_hover_text(lan_tooltip)
                .on_disabled_hover_text(lan_tooltip)
                .changed()
            {
                events.push(SshUiEvent::SetExposeLan(lan));
            }

            let tooltip = button_disabled.unwrap_or(button_hover);
            let button = ui
                .add_enabled(button_disabled.is_none(), egui::Button::new(button_label))
                .on_hover_text(tooltip)
                .on_disabled_hover_text(tooltip);
            if button.clicked() {
                match state {
                    SshForwardState::Stopped => events.push(SshUiEvent::Start),
                    SshForwardState::Active(_) => events.push(SshUiEvent::Stop),
                    SshForwardState::Starting | SshForwardState::Stopping(_) => {}
                }
            }
        });

        if !telematics_box && !attached {
            ui.label(RichText::new("SSH requires a telematics box (--no-atb).").small().weak());
        }
        optional_row(ui, state.active(), show_ssh_active);
        optional_row(ui, self.error(), |ui, err| {
            ui.label(RichText::new(err).small().color(ERROR_TEXT));
        });
        events
    }

    fn spawn_op(&mut self, qmp: SocketAddr, op: SshOp) {
        let generation = self.generation;
        let cancel = Arc::new(AtomicBool::new(false));
        let worker_cancel = Arc::clone(&cancel);
        let wake = Arc::clone(&self.wake);
        let exec = Arc::clone(&self.exec);
        let (tx, rx) = mpsc::channel();
        let handle = thread::Builder::new()
            .name(format!("ssh-fwd-{}", op.addr().port()))
            .spawn(move || {
                let result = exec(qmp, op, &worker_cancel);
                let _ = tx.send(OpOutcome { op, result });
                wake();
            })
            .expect("spawn ssh forwarding worker");
        self.pending = Some(PendingOp { generation, cancel, rx, handle });
    }
}

impl Drop for SshForward {
    fn drop(&mut self) {
        if let Some(pending) = self.pending.take() {
            pending.cancel.store(true, Ordering::SeqCst);
            let _ = pending.handle.join();
        }
    }
}

/// Ready-to-paste SSH command for connecting to the unit on this PC.
fn ssh_command(ssh: SocketAddr) -> String {
    format!("ssh root@127.0.0.1 -p {}", ssh.port())
}

fn ssh_address_label(addr: SocketAddr) -> String {
    if addr.ip().is_unspecified() { format!("SSH {addr} (LAN)") } else { format!("SSH {addr}") }
}

/// Renders the active forwarded SSH port and copyable command beneath the SSH controls.
fn show_ssh_active(ui: &mut Ui, addr: SocketAddr) {
    let command = ssh_command(addr);
    ui.horizontal_wrapped(|ui| {
        ui.label(ssh_address_label(addr));
        if ui.small_button("Copy").on_hover_text(format!("Copy {command}")).clicked() {
            ui.ctx().copy_text(command.clone());
        }
    });
    ui.label(RichText::new(command).monospace().small().weak());
}

/// Renders the running machine's active SSH port (or explains why SSH is unavailable without a
/// telematics box) in the Machine details section.
pub(crate) fn show_machine_ssh(
    ui: &mut Ui,
    ssh: Option<SocketAddr>,
    telematics_box: bool,
    attached: bool,
) {
    if let Some(addr) = ssh {
        ui.label(ssh_address_label(addr));
    } else if !attached && !telematics_box {
        ui.label(RichText::new("SSH unavailable (no telematics box)").weak());
    }
}

/// Picks an unused TCP port by probing `127.0.0.1:0` only (never `0.0.0.0`).
///
/// A loopback probe avoids triggering Windows Firewall prompts; it cannot detect a conflict held
/// exclusively on a non-loopback LAN address, in which case QEMU reports the bind failure through
/// QMP.
fn pick_free_loopback_port() -> io::Result<u16> {
    TcpListener::bind((Ipv4Addr::LOCALHOST, 0))?.local_addr().map(|addr| addr.port())
}

/// Runs `op` against QEMU's single-client QMP port, retrying briefly if another client (such as
/// the activity monitor) holds the socket.
fn run_qmp_ssh(qmp_addr: SocketAddr, op: SshOp, cancel: &AtomicBool) -> Result<(), String> {
    let deadline = Instant::now() + QMP_RETRY_WINDOW;
    loop {
        if cancel.load(Ordering::SeqCst) {
            return Err("cancelled".into());
        }
        match Qmp::connect(qmp_addr, Deadline::after(QMP_CONNECT_TIMEOUT)) {
            Ok(mut qmp) => {
                let cmd_deadline = Deadline::after(QMP_COMMAND_TIMEOUT);
                let res = match op {
                    SshOp::Add(addr) => qmp.add_ssh_forward(addr, cmd_deadline),
                    SshOp::Remove(addr) => qmp.remove_ssh_forward(addr, cmd_deadline),
                };
                return res.map_err(|err| error_chain(&err));
            }
            // ConnectionRefused means QEMU is gone; retrying would only stall.
            Err(QmpError::Io(err)) if err.kind() == io::ErrorKind::ConnectionRefused => {
                return Err(error_chain(&QmpError::Io(err)));
            }
            Err(err) if cancel.load(Ordering::SeqCst) || Instant::now() >= deadline => {
                return Err(error_chain(&err));
            }
            Err(_) => thread::sleep(QMP_RETRY_PAUSE),
        }
    }
}

#[cfg(test)]
mod tests {
    use std::io::{BufRead, BufReader, Write};
    use std::sync::Mutex;

    use nac_emu::qmp::{ssh_hostfwd_add_command, ssh_hostfwd_remove_command};
    use nac_link::testing::accept;
    use serde_json::Value;

    use super::*;

    fn wait_idle(fwd: &mut SshForward, target: Option<SocketAddr>) {
        let deadline = Instant::now() + Duration::from_secs(2);
        while fwd.state().is_busy() && Instant::now() < deadline {
            fwd.sync(target);
            thread::sleep(Duration::from_millis(5));
        }
        fwd.sync(target);
    }

    #[test]
    fn starts_stops_and_clears_when_machine_stops_for_loopback_and_lan() {
        let seen = Arc::new(Mutex::new(Vec::<(SocketAddr, SshOp)>::new()));
        let seen_exec = Arc::clone(&seen);
        let qmp: SocketAddr = "127.0.0.1:4545".parse().unwrap();
        let mut fwd = SshForward::with_executor(
            || {},
            Arc::new(move |addr, op, _| {
                seen_exec.lock().unwrap().push((addr, op));
                Ok(())
            }),
        );

        // Starting while the machine is stopped fails cleanly without spawning QMP work.
        fwd.start(false);
        assert_eq!(fwd.state(), SshForwardState::Stopped);
        assert!(fwd.error().is_some());

        // Machine starts: forwarding remains off until explicitly requested.
        fwd.sync(Some(qmp));
        assert_eq!(fwd.state(), SshForwardState::Stopped);
        assert!(fwd.error().is_none());

        // Loopback start + stop.
        fwd.start(false);
        wait_idle(&mut fwd, Some(qmp));
        let local = fwd.state().active().expect("active loopback forward");
        assert_eq!(local.ip(), Ipv4Addr::LOCALHOST);
        assert_ne!(local.port(), 0);

        fwd.stop();
        wait_idle(&mut fwd, Some(qmp));
        assert_eq!(fwd.state(), SshForwardState::Stopped);

        // LAN start builds a 0.0.0.0 listen address without ever binding a wildcard socket here.
        fwd.start(true);
        wait_idle(&mut fwd, Some(qmp));
        let lan = fwd.state().active().expect("active LAN forward");
        assert_eq!(lan.ip(), Ipv4Addr::UNSPECIFIED);

        // Machine stops: active state clears immediately.
        fwd.sync(None);
        assert_eq!(fwd.state(), SshForwardState::Stopped);
        assert!(fwd.error().is_none());

        let ops = seen.lock().unwrap();
        assert_eq!(
            ops.as_slice(),
            &[(qmp, SshOp::Add(local)), (qmp, SshOp::Remove(local)), (qmp, SshOp::Add(lan))]
        );
    }

    #[test]
    fn qmp_executor_sends_hostfwd_add_and_remove_to_loopback_qmp_server() {
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let qmp_addr = listener.local_addr().unwrap();
        let server = thread::spawn(move || {
            let mut commands = Vec::new();
            for step in 0..2 {
                let stream = accept(&listener);
                let mut reader = BufReader::new(stream.try_clone().unwrap());
                let mut writer = stream;
                writer.write_all(b"{\"QMP\": {\"version\": {}}}\n").unwrap();
                let mut line = String::new();
                reader.read_line(&mut line).unwrap(); // qmp_capabilities
                writer.write_all(b"{\"return\": {}}\n").unwrap();
                line.clear();
                reader.read_line(&mut line).unwrap();
                let req: Value = serde_json::from_str(&line).unwrap();
                assert_eq!(req["execute"], "human-monitor-command");
                let cmd = req["arguments"]["command-line"].as_str().unwrap().to_owned();
                let reply = if step == 0 {
                    r#"{"return": ""}"#.to_owned()
                } else {
                    let target = cmd.split_whitespace().last().unwrap();
                    format!(r#"{{"return": "host forwarding rule for {target} removed\r\n"}}"#)
                };
                commands.push(cmd);
                writer.write_all(format!("{reply}\n").as_bytes()).unwrap();
            }
            commands
        });

        let mut fwd = SshForward::new(|| {});
        fwd.sync(Some(qmp_addr));
        fwd.start(false);
        wait_idle(&mut fwd, Some(qmp_addr));
        let active = fwd.state().active().expect("active forward");
        fwd.stop();
        wait_idle(&mut fwd, Some(qmp_addr));
        assert_eq!(fwd.state(), SshForwardState::Stopped);

        let commands = server.join().unwrap();
        assert_eq!(commands, [ssh_hostfwd_add_command(active), ssh_hostfwd_remove_command(active)]);
    }

    #[test]
    fn the_rows_below_the_controls_leave_the_numbering_alone() {
        let mut fwd = SshForward::new(|| {});
        let mut after = |state, error: Option<&str>| {
            fwd.state = state;
            fwd.error = error.map(str::to_owned);
            crate::ui::next_id_after(|ui| {
                fwd.show_controls(ui, false, false, true, true);
            })
        };
        let stopped = after(SshForwardState::Stopped, None);
        let active = SshForwardState::Active("127.0.0.1:4551".parse().unwrap());
        assert_eq!(after(active, None), stopped);
        assert_eq!(after(active, Some("failed")), stopped);
    }

    #[test]
    fn ssh_endpoint_shows_port_command_or_unavailable_reason() {
        let ctx = egui::Context::default();
        let active_texts = |addr| {
            let frame = crate::ui::test_frame(&ctx, Default::default(), |ui| {
                show_ssh_active(ui, addr);
            });
            frame
                .shapes
                .into_iter()
                .filter_map(|s| match s.shape {
                    egui::Shape::Text(t) => Some(t.galley.text().to_owned()),
                    _ => None,
                })
                .collect::<Vec<_>>()
        };

        let local = active_texts("127.0.0.1:4551".parse().unwrap());
        assert!(local.iter().any(|t| t == "SSH 127.0.0.1:4551"), "{local:?}");
        assert!(local.iter().any(|t| t == "ssh root@127.0.0.1 -p 4551"), "{local:?}");
        assert!(local.iter().any(|t| t == "Copy"), "{local:?}");

        let lan = active_texts("0.0.0.0:4551".parse().unwrap());
        assert!(lan.iter().any(|t| t == "SSH 0.0.0.0:4551 (LAN)"), "{lan:?}");
        assert!(lan.iter().any(|t| t == "ssh root@127.0.0.1 -p 4551"), "{lan:?}");

        let machine_texts = |ssh, telematics_box, attached| {
            let frame = crate::ui::test_frame(&ctx, Default::default(), |ui| {
                show_machine_ssh(ui, ssh, telematics_box, attached);
            });
            frame
                .shapes
                .into_iter()
                .filter_map(|s| match s.shape {
                    egui::Shape::Text(t) => Some(t.galley.text().to_owned()),
                    _ => None,
                })
                .collect::<Vec<_>>()
        };

        assert!(machine_texts(None, true, false).is_empty());
        assert_eq!(
            machine_texts(Some("127.0.0.1:4551".parse().unwrap()), true, false),
            ["SSH 127.0.0.1:4551"]
        );
        assert!(
            machine_texts(None, false, false)
                .iter()
                .any(|t| t.contains("SSH unavailable (no telematics box)"))
        );
        assert!(machine_texts(None, false, true).is_empty());
    }
}
