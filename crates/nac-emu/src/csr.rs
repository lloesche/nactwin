//! The Bluetooth and Wi-Fi chip in the machine: where QEMU and the chip ([`nac_csr`]) meet.
//!
//! The chip is a host-side program, like the telematics box. Its driver in the guest (our
//! `hydra_core` and `unifi_sdio` kernel modules) reaches it through a virtio serial port named
//! [`CSR_PORT_NAME`], which QEMU serves on a loopback port only the chip uses. A second loopback
//! `stream` netdev joined by hub 1 to a user-mode (slirp) network on `192.168.194.0/24` carries
//! authorized `unifi0` station Ethernet frames to the internet, with zero wildcard host binds.

use std::fs::File;
use std::io::{self, Read, Write};
use std::net::{Ipv4Addr, Shutdown, SocketAddr, TcpStream};
use std::panic::{self, AssertUnwindSafe};
use std::sync::{Arc, Mutex, mpsc};
use std::thread::{self, JoinHandle};
use std::time::Duration;

use nac_csr::runner::{Events, NetSink};
use nac_csr::wifi::Control;
use nac_iio::hwinfo::key;
use nac_image::boot::CSR_PORT_NAME;
use nac_link::deadline::{Deadline, Stop};
use nac_link::gate::Policy;
use nac_link::netdev::{FrameBuffer, stream_frame};

/// How long QEMU may take to listen on the chip's port, and to listen again after a link broke
/// (unless stopped).
const CONNECT_TIMEOUT: Duration = Duration::from_secs(60);
const RECONNECT_TIMEOUT: Duration = Duration::from_secs(2);

/// QEMU hub and subnet for the emulated Wi-Fi station (`unifi0`), disjoint from ATB
/// (`192.168.193.0/24`, hub 0) and the car's `unifi1` hotspot (`172.31.254.0/24`).
pub const WIFI_NETDEV_ID: &str = "wifi-net";
const WIFI_HUB_ID: u32 = 1;
pub const WIFI_SUBNET: &str = "192.168.194.0/24";
pub const WIFI_GATEWAY: &str = "192.168.194.1";
pub const WIFI_DHCP_START: &str = "192.168.194.2";
pub const WIFI_DNS: &str = "192.168.194.3";

/// Traffic gate on the Wi-Fi slirp link: permits ARP, DHCP, DNS, gateway ping, and public
/// internet while refusing private/loopback/link-local addresses (including host ports exposed via
/// slirp's `192.168.194.1` gateway).
const WIFI_GATE: Policy = Policy {
    subnet: Ipv4Addr::new(192, 168, 194, 0),
    prefix: 24,
    gateway: Ipv4Addr::new(192, 168, 194, 1),
    dns: Ipv4Addr::new(192, 168, 194, 3),
    forwarded_ports: &[],
};

/// Bounded channel capacity for outgoing Ethernet frames to QEMU's `wifi-link` stream.
const NET_TX_CAPACITY: usize = 64;

/// The loopback ports of the chip link and its Wi-Fi station slirp stream, picked free per start.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct CsrPorts {
    pub link: u16,
    pub wifi_net: u16,
}

/// Owned handle to a running CSR9300 chip thread; stopping or dropping it ends the link and joins
/// every thread before returning so `csr.log` is closed cleanly before restart or teardown.
pub(crate) struct CsrChip {
    stop: Stop,
    active_link: Arc<Mutex<Option<TcpStream>>>,
    thread: Option<JoinHandle<()>>,
}

impl CsrChip {
    pub(crate) fn stop(&mut self) {
        self.stop.stop();
        clear_active_link(&self.active_link);
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

fn clear_active_link(active_link: &Mutex<Option<TcpStream>>) {
    if let Some(stream) = active_link.lock().unwrap_or_else(|e| e.into_inner()).take() {
        let _ = stream.shutdown(Shutdown::Both);
    }
}

impl Drop for CsrChip {
    fn drop(&mut self) {
        self.stop();
    }
}

/// The QEMU arguments giving the chip its virtio serial link and loopback-only slirp Wi-Fi hub.
pub(crate) fn qemu_args(ports: CsrPorts) -> Vec<String> {
    let user = format!(
        "user,id={WIFI_NETDEV_ID},ipv6=off,net={WIFI_SUBNET},\
         host={WIFI_GATEWAY},dhcpstart={WIFI_DHCP_START},dns={WIFI_DNS}"
    );
    [
        "-chardev",
        &format!("socket,id=csr,host=127.0.0.1,port={},server=on,wait=off", ports.link),
        "-device",
        &format!("virtserialport,chardev=csr,name={CSR_PORT_NAME}"),
        "-netdev",
        &user,
        "-netdev",
        &format!(
            "stream,id=wifi-link,server=on,addr.type=inet,addr.host=127.0.0.1,addr.port={}",
            ports.wifi_net
        ),
        "-netdev",
        &format!("hubport,id=wifi-hub-net,hubid={WIFI_HUB_ID},netdev={WIFI_NETDEV_ID}"),
        "-netdev",
        &format!("hubport,id=wifi-hub-link,hubid={WIFI_HUB_ID},netdev=wifi-link"),
    ]
    .map(str::to_owned)
    .into()
}

enum SessionOutcome {
    Stopped,
    Closed,
    Broken(io::Error),
    Panicked,
}

/// Runs one connected CSR9300 chip link session and tears down its sockets/threads cleanly.
fn run_session(
    wifi_net_port: u16,
    address: [u8; 6],
    wifi_control: &Control,
    stop: &Stop,
    active_link: &Mutex<Option<TcpStream>>,
    link: TcpStream,
    line: &mut impl FnMut(String),
) -> SessionOutcome {
    *active_link.lock().unwrap_or_else(|e| e.into_inner()) = link.try_clone().ok();
    if stop.is_stopped() {
        clear_active_link(active_link);
        return SessionOutcome::Stopped;
    }

    let events = Events::new();
    let net_session = match connect(wifi_net_port, RECONNECT_TIMEOUT, stop) {
        Ok(stream) => match WifiNetSession::spawn(stream, events.net_sink()) {
            Ok(session) => Some(session),
            Err(err) => {
                line(format!("Wi-Fi slirp bridge could not start: {err}"));
                None
            }
        },
        Err(err) if !stop.is_stopped() => {
            line(format!("Wi-Fi slirp stream unavailable: {err}"));
            None
        }
        Err(_) => None,
    };
    let (net_tx, mut net_guard) = match net_session {
        Some((tx, guard)) => (Some(tx), Some(guard)),
        None => (None, None),
    };

    let outcome = if stop.is_stopped() {
        drop(net_tx);
        SessionOutcome::Stopped
    } else {
        let served = panic::catch_unwind(AssertUnwindSafe(|| {
            let reader = link.try_clone()?;
            nac_csr::runner::run_with_wifi(
                reader,
                link,
                address,
                wifi_control,
                events,
                net_tx,
                line,
            )
        }));
        if stop.is_stopped() {
            SessionOutcome::Stopped
        } else {
            match served {
                Ok(Ok(())) => SessionOutcome::Closed,
                Ok(Err(err)) => SessionOutcome::Broken(err),
                Err(_) => SessionOutcome::Panicked,
            }
        }
    };

    // Always shut down the active link and stop the slirp threads before returning.
    clear_active_link(active_link);
    if let Some(guard) = net_guard.take() {
        guard.stop();
    }
    outcome
}

/// Runs the chip on its link, driven live by `wifi_control` and bridged to QEMU's loopback slirp
/// stream on `ports.wifi_net`, logging to `log`.
pub(crate) fn start(ports: CsrPorts, wifi_control: Control, mut log: File) -> io::Result<CsrChip> {
    let address = bluetooth_address();
    let stop = Stop::default();
    let active_link: Arc<Mutex<Option<TcpStream>>> = Arc::new(Mutex::new(None));
    let thread_stop = stop.clone();
    let thread_link = Arc::clone(&active_link);

    let thread = thread::Builder::new().name("CSR9300".into()).spawn(move || {
        let mut line = |text: String| {
            let _ = writeln!(log, "{text}");
        };
        let mut broken: Option<io::Error> = None;
        let ended = loop {
            if thread_stop.is_stopped() {
                break "the chip stopped".to_string();
            }
            let timeout = if broken.is_some() { RECONNECT_TIMEOUT } else { CONNECT_TIMEOUT };
            let link = match (connect(ports.link, timeout, &thread_stop), broken.take()) {
                (Ok(link), None) => link,
                (Ok(link), Some(err)) => {
                    line(format!("the chip link broke ({err}): the chip starts afresh"));
                    link
                }
                (Err(_), _) if thread_stop.is_stopped() => break "the chip stopped".to_string(),
                (Err(_), Some(err)) => break format!("the chip link closed ({err})"),
                (Err(err), None) => break format!("the chip link failed: {err}"),
            };
            match run_session(
                ports.wifi_net,
                address,
                &wifi_control,
                &thread_stop,
                &thread_link,
                link,
                &mut line,
            ) {
                SessionOutcome::Stopped => break "the chip stopped".to_string(),
                SessionOutcome::Closed => break "the chip link closed".to_string(),
                SessionOutcome::Broken(err) => broken = Some(err),
                SessionOutcome::Panicked => break "the chip failed".to_string(),
            }
        };
        line(ended);
    })?;
    Ok(CsrChip { stop, active_link, thread: Some(thread) })
}

/// Owns the reader and writer threads for QEMU's `wifi-link` stream and joins them cleanly.
struct WifiNetSession {
    stream: TcpStream,
    reader: Option<JoinHandle<()>>,
    writer: Option<JoinHandle<()>>,
}

impl WifiNetSession {
    fn spawn(
        stream: TcpStream,
        net_sink: NetSink,
    ) -> io::Result<(mpsc::SyncSender<Vec<u8>>, Self)> {
        let _ = stream.set_nodelay(true);
        let mut rx_stream = stream.try_clone()?;
        let mut tx_stream = stream.try_clone()?;

        let (tx, tx_rx) = mpsc::sync_channel::<Vec<u8>>(NET_TX_CAPACITY);

        let reader = thread::Builder::new().name("wifi-slirp-rx".into()).spawn(move || {
            let mut frames = FrameBuffer::default();
            let mut buf = vec![0u8; 16 * 1024];
            loop {
                let n = match rx_stream.read(&mut buf) {
                    Ok(0) => break,
                    Ok(n) => n,
                    Err(err) if err.kind() == io::ErrorKind::Interrupted => continue,
                    Err(_) => break,
                };
                frames.extend(&buf[..n]);
                loop {
                    match frames.next_frame() {
                        Ok(Some(frame)) => {
                            if !net_sink.send(frame) {
                                return;
                            }
                        }
                        Ok(None) => break,
                        Err(_) => return,
                    }
                }
            }
        })?;

        let writer = match thread::Builder::new().name("wifi-slirp-tx".into()).spawn(move || {
            for frame in tx_rx {
                if !WIFI_GATE.passes(&frame, true) {
                    continue;
                }
                let encoded = stream_frame(&frame);
                if tx_stream.write_all(&encoded).is_err() {
                    break;
                }
            }
        }) {
            Ok(writer) => writer,
            Err(err) => {
                let _ = stream.shutdown(Shutdown::Both);
                let _ = reader.join();
                return Err(err);
            }
        };

        Ok((tx, Self { stream, reader: Some(reader), writer: Some(writer) }))
    }

    fn stop(mut self) {
        let _ = self.stream.shutdown(Shutdown::Both);
        if let Some(reader) = self.reader.take() {
            let _ = reader.join();
        }
        if let Some(writer) = self.writer.take() {
            let _ = writer.join();
        }
    }
}

/// The chip's Bluetooth address, most significant byte first, as the hardware info holds it.
fn bluetooth_address() -> [u8; 6] {
    let info = nac_image::factory::hwinfo();
    let stored = info.get(key::BT_MACADDR).and_then(|address| <[u8; 6]>::try_from(address).ok());
    stored.expect("the hardware info has a Bluetooth address")
}

/// Connects to QEMU's end of a loopback port using canonical [`Deadline`], retrying
/// `ConnectionRefused` while QEMU is still binding the port unless `stop` is signalled.
fn connect(port: u16, timeout: Duration, stop: &Stop) -> io::Result<TcpStream> {
    let addr = SocketAddr::from((Ipv4Addr::LOCALHOST, port));
    let deadline = Deadline::after(timeout).with_stop(stop);
    loop {
        match deadline.connect(addr) {
            Ok(stream) => return Ok(stream),
            Err(err) if err.kind() == io::ErrorKind::ConnectionRefused => {
                if let Err(wait_err) = deadline.sleep(Duration::from_millis(200)) {
                    return Err(if nac_link::deadline::stopped(&wait_err) {
                        wait_err
                    } else {
                        err
                    });
                }
            }
            Err(err) => return Err(err),
        }
    }
}

#[cfg(test)]
mod tests {
    use std::net::TcpListener;

    use super::*;

    /// One source for the unit's Bluetooth address: its hardware info.
    #[test]
    fn the_chip_has_the_units_bluetooth_address() {
        let info = nac_image::factory::hwinfo();
        assert_eq!(info.get(key::BT_MACADDR), Some(&bluetooth_address()[..]));
    }

    #[test]
    fn connect_retries_refused_port_until_listener_appears_or_stopped() {
        // Reserve and immediately release an ephemeral loopback port so the initial attempt hits
        // ConnectionRefused, then stop before timeout to prove Stop wakes the retry promptly.
        let port =
            TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap().local_addr().unwrap().port();
        let stop = Stop::default();
        let stopper = stop.clone();
        let trigger = thread::spawn(move || {
            thread::sleep(Duration::from_millis(80));
            stopper.stop();
        });
        let err = connect(port, Duration::from_secs(5), &stop).unwrap_err();
        trigger.join().unwrap();
        assert!(nac_link::deadline::stopped(&err), "expected stop error, got {err:?}");
    }

    #[test]
    fn the_chip_has_a_named_port_and_loopback_only_wifi_slirp_hub() {
        let args = qemu_args(CsrPorts { link: 4611, wifi_net: 4612 });
        assert!(
            args.iter().all(|arg| !arg.contains("0.0.0.0") && !arg.contains("hostfwd")),
            "Wi-Fi QEMU args must never bind wildcards or expose host ports: {args:?}"
        );
        assert_eq!(
            args,
            [
                "-chardev",
                "socket,id=csr,host=127.0.0.1,port=4611,server=on,wait=off",
                "-device",
                "virtserialport,chardev=csr,name=nac-csr",
                "-netdev",
                "user,id=wifi-net,ipv6=off,net=192.168.194.0/24,host=192.168.194.1,dhcpstart=192.168.194.2,dns=192.168.194.3",
                "-netdev",
                "stream,id=wifi-link,server=on,addr.type=inet,addr.host=127.0.0.1,addr.port=4612",
                "-netdev",
                "hubport,id=wifi-hub-net,hubid=1,netdev=wifi-net",
                "-netdev",
                "hubport,id=wifi-hub-link,hubid=1,netdev=wifi-link",
            ]
        );
    }

    #[test]
    fn wifi_gate_allows_dhcp_dns_internet_and_refuses_host_loopback_and_private_ranges() {
        let ipv4 = |protocol: u8, dst: Ipv4Addr, ports: (u16, u16), flags: u8| {
            let mut frame = vec![0u8; 14 + 20 + 20];
            frame[12..14].copy_from_slice(&[0x08, 0x00]);
            frame[14] = 0x45;
            frame[14 + 9] = protocol;
            frame[14 + 12..14 + 16].copy_from_slice(&[192, 168, 194, 2]);
            frame[14 + 16..14 + 20].copy_from_slice(&dst.octets());
            frame[34..36].copy_from_slice(&ports.0.to_be_bytes());
            frame[36..38].copy_from_slice(&ports.1.to_be_bytes());
            frame[34 + 13] = flags;
            frame
        };
        let mut arp = vec![0u8; 42];
        arp[12..14].copy_from_slice(&[0x08, 0x06]);

        // Allowed link services + public internet.
        assert!(WIFI_GATE.passes(&arp, true));
        assert!(WIFI_GATE.passes(&ipv4(17, Ipv4Addr::BROADCAST, (68, 67), 0), true));
        assert!(WIFI_GATE.passes(&ipv4(17, Ipv4Addr::new(192, 168, 194, 1), (68, 67), 0), true));
        assert!(WIFI_GATE.passes(&ipv4(17, Ipv4Addr::new(192, 168, 194, 3), (40000, 53), 0), true));
        assert!(WIFI_GATE.passes(&ipv4(1, Ipv4Addr::new(192, 168, 194, 1), (0, 0), 0), true));
        assert!(
            WIFI_GATE.passes(&ipv4(6, Ipv4Addr::new(93, 184, 216, 34), (40000, 443), 0x02), true)
        );

        // Refused: host loopback via slirp gateway .1, other subnet hosts, ATB subnet, private LANs.
        for dst in [
            Ipv4Addr::new(192, 168, 194, 1),
            Ipv4Addr::new(192, 168, 194, 3),
            Ipv4Addr::new(192, 168, 194, 10),
            Ipv4Addr::new(192, 168, 193, 1),
            Ipv4Addr::LOCALHOST,
            Ipv4Addr::new(10, 0, 0, 1),
            Ipv4Addr::new(172, 16, 0, 1),
            Ipv4Addr::new(192, 168, 1, 1),
            Ipv4Addr::new(169, 254, 1, 1),
        ] {
            assert!(
                !WIFI_GATE.passes(&ipv4(6, dst, (40000, 4444), 0x02), true),
                "TCP SYN to {dst}"
            );
            assert!(!WIFI_GATE.passes(&ipv4(6, dst, (22, 50000), 0x10), true), "TCP ACK to {dst}");
            assert!(!WIFI_GATE.passes(&ipv4(17, dst, (40000, 4444), 0), true), "UDP to {dst}");
        }
    }
}
