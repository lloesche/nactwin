//! Pure state machine bridging `usb-redir` packets and USB/IP URBs.
//!
//! No I/O lives here: given an incoming [`GuestPacket`] from QEMU or a [`UsbIpReply`] from the
//! USB/IP server, [`BridgeState`] updates its bounded in-flight tables and returns the exact
//! [`BridgeAction`]s to transmit on either socket.

use std::collections::btree_map::Entry;
use std::collections::{BTreeMap, HashMap};

use nac_iphone::{asks_for_carplay, changes_configurations, is_role_switch};
use nac_link::usbredir::{
    DeviceConnect, EndpointInfo, GuestPacket, HostPacket, InterfaceInfo, MAX_TRANSFER_DATA, Setup,
    Status,
};

use nac_link::usb_descriptor::{Configuration, control_endpoints};
use nac_link::usbip::{
    CmdSubmit, CmdUnlink, Direction, ImportedDevice, UsbIpReply, errno_to_status,
};

/// Upper bound on concurrent in-flight USB/IP submissions so a misbehaving guest cannot grow host
/// memory without limit.
pub const MAX_IN_FLIGHT: usize = 64;
/// Upper bound on total payload bytes across all concurrent in-flight USB/IP submissions (4 MiB).
pub const MAX_IN_FLIGHT_BYTES: usize = 4 * 1024 * 1024;
/// Upper bound on tracked `USBIP_CMD_UNLINK` requests awaiting `USBIP_RET_UNLINK` (headroom over
/// [`MAX_IN_FLIGHT`] because unlink replies can arrive after their target submission completed).
const MAX_UNLINKS: usize = MAX_IN_FLIGHT * 2;

/// USB/IP device-reset setup packet (`USB_RT_PORT` / `USB_REQ_SET_FEATURE` / `USB_PORT_FEAT_RESET`),
/// recognized by Linux `stub_rx.c` (`is_reset_device_cmd`) and `usbipd-win`.
const RESET_DEVICE_SETUP: Setup =
    Setup { request_type: 0x23, request: 0x03, value: 0x0004, index: 0, length: 0 };

/// Output action produced by [`BridgeState`] for the I/O layer to execute in order.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum BridgeAction {
    /// Send a packet to QEMU over the `usb-redir` socket.
    Qemu(HostPacket),
    /// Submit a URB to the USB/IP server.
    Submit(CmdSubmit),
    /// Cancel a previously submitted URB on the USB/IP server.
    Unlink(CmdUnlink),
    /// The unit asked the iPhone to become the USB host, and the iPhone has left the unit's bus.
    SwitchRoles,
}

/// Wire parameters for a USB/IP submission before assigning `seqnum` and `devid`.
struct TransferSpec {
    direction: Direction,
    endpoint: u8,
    transfer_buffer_length: u32,
    interval: i32,
    setup: [u8; 8],
    data: Vec<u8>,
}

impl TransferSpec {
    /// Derives direction, wire buffer length, and retained OUT payload from a USB endpoint address
    /// (bit 7 = IN).
    fn new(endpoint: u8, in_len: u32, data: Vec<u8>, setup: [u8; 8], interval: i32) -> Self {
        let direction = if endpoint & 0x80 != 0 { Direction::In } else { Direction::Out };
        let (transfer_buffer_length, data) = match direction {
            Direction::In => (in_len, Vec::new()),
            Direction::Out => (data.len() as u32, data),
        };
        Self { direction, endpoint: endpoint & 0x0f, transfer_buffer_length, interval, setup, data }
    }
}

/// Normalizes a completed URB's `(length, payload)` for `usb-redir`: IN transfers carry up to
/// `max_len` bytes of received data; OUT transfers carry `actual_length` (clamped to `max_len`)
/// with an empty payload.
fn completion(is_in: bool, actual_length: u32, max_len: u32, mut data: Vec<u8>) -> (u32, Vec<u8>) {
    if is_in {
        let len = data.len().min(max_len as usize);
        data.truncate(len);
        (len as u32, data)
    } else {
        (actual_length.min(max_len), Vec::new())
    }
}

/// What a pending USB/IP submission corresponds to on the `usb-redir` side.
#[derive(Clone, Debug)]
enum PendingKind {
    Control { id: u64, endpoint: u8, setup: Setup },
    Bulk { id: u64, endpoint: u8 },
    InterruptOnce { id: u64, endpoint: u8 },
    InterruptPoll { endpoint: u8 },
    Reset,
    SetConfiguration { id: u64, configuration: u8 },
    GetConfiguration { id: u64 },
    SetAltSetting { id: u64, interface: u8, alt: u8 },
    GetAltSetting { id: u64, interface: u8 },
}

impl PendingKind {
    /// Packet id eligible for `CancelDataPacket`. Only data transfers (Control, Bulk, one-shot
    /// Interrupt) may be cancelled by QEMU; config/alt-setting control messages must always emit
    /// their status reply.
    fn cancellable_redir_id(&self) -> Option<u64> {
        match *self {
            Self::Control { id, .. } | Self::Bulk { id, .. } | Self::InterruptOnce { id, .. } => {
                Some(id)
            }
            Self::InterruptPoll { .. }
            | Self::Reset
            | Self::SetConfiguration { .. }
            | Self::GetConfiguration { .. }
            | Self::SetAltSetting { .. }
            | Self::GetAltSetting { .. } => None,
        }
    }

    /// Builds an immediate error or cancellation reply for QEMU.
    fn error_reply(
        &self,
        status: Status,
        active_config: u8,
        alt_settings: &BTreeMap<u8, u8>,
    ) -> Option<HostPacket> {
        Some(match *self {
            Self::Control { id, endpoint, setup } => {
                HostPacket::Control { id, endpoint, setup, status, length: 0, data: Vec::new() }
            }
            Self::Bulk { id, endpoint } => {
                HostPacket::Bulk { id, endpoint, status, length: 0, data: Vec::new() }
            }
            Self::InterruptOnce { id, endpoint } => {
                HostPacket::Interrupt { id, endpoint, status, length: 0, data: Vec::new() }
            }
            Self::InterruptPoll { .. } | Self::Reset => return None,
            Self::SetConfiguration { id, .. } | Self::GetConfiguration { id } => {
                HostPacket::ConfigurationStatus { id, status, configuration: active_config }
            }
            Self::SetAltSetting { id, interface, .. } | Self::GetAltSetting { id, interface } => {
                HostPacket::AltSettingStatus {
                    id,
                    status,
                    interface,
                    alt: alt_settings.get(&interface).copied().unwrap_or(0),
                }
            }
        })
    }
}

#[derive(Clone, Debug)]
struct Pending {
    kind: PendingKind,
    /// Transfer buffer size accounted against [`MAX_IN_FLIGHT_BYTES`].
    bytes: usize,
    /// True once QEMU asked to cancel this transfer (or reset the device). Kept in `in_flight`
    /// until either `USBIP_RET_SUBMIT` or a cancelling `USBIP_RET_UNLINK` arrives.
    cancelled: bool,
}

/// What becomes of the unit's requests to an iPhone that are about CarPlay.
///
/// Only a [`Self::Bridged`] iPhone gets the request that changes its configurations. Any other is
/// held by `usbipd-win`, whose driver writes past a table in kernel memory when a device comes back
/// with more than four (see `docs/usb.md`): the request is refused whatever else is passed on.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CarPlayRequests {
    /// The iPhone gets the others, as it gets those that aren't about CarPlay.
    PassedOn,
    /// The question whether it can do CarPlay is refused, as by an iPhone that can't. For a unit
    /// that would have it switch roles, when that can't be carried out.
    Refused,
    /// The role switch is the bridge's to carry out ([`BridgeAction::SwitchRoles`]).
    Bridged,
}

/// Pure protocol state for one attached physical USB device.
#[derive(Debug)]
pub struct BridgeState {
    device: ImportedDevice,
    carplay: CarPlayRequests,
    configurations: BTreeMap<u8, Configuration>,
    active_config: u8,
    alt_settings: BTreeMap<u8, u8>,
    /// Monotonic counter shifted left by 1 so bit 0 encodes transfer direction (odd = IN, even =
    /// OUT; see [`nac_link::usbip::seqnum_is_in`]).
    next_seq_counter: u32,
    in_flight: HashMap<u32, Pending>,
    in_flight_bytes: usize,
    /// Maps a cancellable data transfer's `usb-redir` id to its USB/IP `seqnum`.
    by_redir_id: HashMap<u64, u32>,
    /// Maps an unlink command's `seqnum` to the target submission's `seqnum`.
    unlinks: HashMap<u32, u32>,
    /// Interrupt IN endpoints currently streaming (`StartInterruptReceiving`), mapped to the
    /// currently active polling URB's `seqnum` (`None` if stalled waiting for an in-flight slot).
    interrupt_streams: BTreeMap<u8, Option<u32>>,
}

impl BridgeState {
    /// Creates initial state for an imported device and its parsed configuration descriptors.
    pub fn new(device: ImportedDevice, configurations: Vec<Configuration>) -> Self {
        let mut by_value = BTreeMap::new();
        for cfg in configurations {
            by_value.insert(cfg.value, cfg);
        }
        let active_config = if by_value.contains_key(&device.configuration) {
            device.configuration
        } else {
            by_value.keys().next().copied().unwrap_or(device.configuration)
        };
        Self {
            device,
            carplay: CarPlayRequests::PassedOn,
            configurations: by_value,
            active_config,
            alt_settings: BTreeMap::new(),
            next_seq_counter: 1,
            in_flight: HashMap::new(),
            in_flight_bytes: 0,
            by_redir_id: HashMap::new(),
            unlinks: HashMap::new(),
            interrupt_streams: BTreeMap::new(),
        }
    }

    /// The same with an iPhone's requests about CarPlay treated as `carplay` says.
    pub fn with_carplay(self, carplay: CarPlayRequests) -> Self {
        Self { carplay, ..self }
    }

    /// Number of currently tracked in-flight submissions.
    #[cfg(test)]
    pub fn in_flight_count(&self) -> usize {
        self.in_flight.len()
    }

    /// Total transfer buffer bytes currently accounted across in-flight submissions.
    #[cfg(test)]
    pub fn in_flight_bytes(&self) -> usize {
        self.in_flight_bytes
    }

    /// Initial packets announcing the physical device to QEMU right after `hello` completes.
    pub fn connect_packets(&self) -> Vec<HostPacket> {
        let (ifaces, eps) = self.current_redir_info();
        vec![
            HostPacket::EpInfo(eps),
            HostPacket::InterfaceInfo(ifaces),
            HostPacket::DeviceConnect(DeviceConnect {
                speed: self.device.speed,
                class: self.device.class,
                subclass: self.device.subclass,
                protocol: self.device.protocol,
                vendor_id: self.device.vendor_id,
                product_id: self.device.product_id,
                device_version: self.device.device_version,
            }),
        ]
    }

    /// Processes a packet from QEMU (`usb-guest`) and returns actions to transmit in order.
    pub fn on_guest_packet(&mut self, packet: GuestPacket) -> Vec<BridgeAction> {
        match packet {
            GuestPacket::Hello { .. } => {
                self.connect_packets().into_iter().map(BridgeAction::Qemu).collect()
            }
            GuestPacket::Reset => self.reset_device(),
            GuestPacket::SetConfiguration { id, configuration } => self.submit_control(
                Setup {
                    request_type: 0x00,
                    request: 0x09,
                    value: u16::from(configuration),
                    index: 0,
                    length: 0,
                },
                Vec::new(),
                PendingKind::SetConfiguration { id, configuration },
            ),
            GuestPacket::GetConfiguration { id } => self.submit_control(
                Setup { request_type: 0x80, request: 0x08, value: 0, index: 0, length: 1 },
                Vec::new(),
                PendingKind::GetConfiguration { id },
            ),
            GuestPacket::SetAltSetting { id, interface, alt } => self.submit_control(
                Setup {
                    request_type: 0x01,
                    request: 0x0b,
                    value: u16::from(alt),
                    index: u16::from(interface),
                    length: 0,
                },
                Vec::new(),
                PendingKind::SetAltSetting { id, interface, alt },
            ),
            GuestPacket::GetAltSetting { id, interface } => self.submit_control(
                Setup {
                    request_type: 0x81,
                    request: 0x0a,
                    value: 0,
                    index: u16::from(interface),
                    length: 1,
                },
                Vec::new(),
                PendingKind::GetAltSetting { id, interface },
            ),
            GuestPacket::StartIsoStream { id, endpoint }
            | GuestPacket::StopIsoStream { id, endpoint } => {
                // nac-usb does not bridge isochronous transfers; report Invalid cleanly so the
                // guest falls back rather than wedging.
                vec![BridgeAction::Qemu(HostPacket::IsoStreamStatus {
                    id,
                    status: Status::Invalid,
                    endpoint,
                })]
            }
            GuestPacket::StartInterruptReceiving { id, endpoint } => {
                self.start_interrupt_stream(id, endpoint)
            }
            GuestPacket::StopInterruptReceiving { id, endpoint } => {
                self.stop_interrupt_stream(id, endpoint)
            }
            GuestPacket::CancelDataPacket { id } => self.cancel_by_redir_id(id),
            GuestPacket::Control { id, endpoint, setup, data } => {
                let vendor = self.device.vendor_id;
                let is_refused = match self.carplay {
                    CarPlayRequests::PassedOn => changes_configurations(vendor, &setup),
                    CarPlayRequests::Refused => {
                        changes_configurations(vendor, &setup) || asks_for_carplay(vendor, &setup)
                    }
                    CarPlayRequests::Bridged => false,
                };
                if is_refused {
                    let kind = PendingKind::Control { id, endpoint, setup };
                    return self.reject(&kind, Status::Stall);
                }
                if self.carplay == CarPlayRequests::Bridged && is_role_switch(vendor, &setup) {
                    let (status, data) = (Status::Success, Vec::new());
                    let answer =
                        HostPacket::Control { id, endpoint, setup, status, length: 0, data };
                    return vec![
                        BridgeAction::Qemu(answer),
                        BridgeAction::Qemu(HostPacket::DeviceDisconnect),
                        BridgeAction::SwitchRoles,
                    ];
                }
                let kind = PendingKind::Control { id, endpoint, setup };
                if !setup.is_in() && data.len() != usize::from(setup.length) {
                    return self.reject(&kind, Status::Invalid);
                }
                self.submit_control(setup, data, kind)
            }
            GuestPacket::Bulk { id, endpoint, length, data } => {
                let kind = PendingKind::Bulk { id, endpoint };
                let invalid = if endpoint & 0x80 != 0 {
                    length > MAX_TRANSFER_DATA
                } else {
                    data.len() != length as usize || data.len() > MAX_TRANSFER_DATA as usize
                };
                if invalid {
                    return self.reject(&kind, Status::Invalid);
                }
                self.submit(TransferSpec::new(endpoint, length, data, [0; 8], 0), kind)
            }
            GuestPacket::Interrupt { id, endpoint, length, data } => {
                let kind = PendingKind::InterruptOnce { id, endpoint };
                if endpoint & 0x80 == 0 && data.len() != usize::from(length) {
                    return self.reject(&kind, Status::Invalid);
                }
                let interval = self.endpoint_interval(endpoint);
                self.submit(
                    TransferSpec::new(endpoint, u32::from(length), data, [0; 8], interval),
                    kind,
                )
            }
            GuestPacket::Other { kind, id } => {
                log::debug!("usb-redir: ignoring unsupported packet type {kind} (id {id})");
                Vec::new()
            }
        }
    }

    /// Processes a decoded reply from the USB/IP server and returns actions to transmit in order.
    pub fn on_usbip_reply(&mut self, reply: UsbIpReply) -> Vec<BridgeAction> {
        match reply {
            UsbIpReply::Unlink { seqnum, status } => self.handle_unlink_reply(seqnum, status),
            UsbIpReply::Submit { seqnum, status, actual_length, data } => {
                self.handle_submit_reply(seqnum, status, actual_length, data)
            }
        }
    }

    fn reset_device(&mut self) -> Vec<BridgeAction> {
        self.alt_settings.clear();
        self.interrupt_streams.clear();
        let mut actions = Vec::new();
        let mut reset_in_flight = false;
        let mut targets: Vec<u32> = self
            .in_flight
            .iter()
            .filter_map(|(&seq, pending)| {
                if matches!(pending.kind, PendingKind::Reset) {
                    reset_in_flight = true;
                    None
                } else {
                    Some(seq)
                }
            })
            .collect();
        targets.sort_unstable();
        for target in targets {
            if let Some(unlink) = self.cancel_seqnum(target) {
                actions.push(BridgeAction::Unlink(unlink));
            }
        }
        // Forward a standard USB/IP port-reset control URB unless one is already in flight.
        if !reset_in_flight {
            actions.push(BridgeAction::Submit(self.enqueue_reset_urb()));
        }
        let (ifaces, eps) = self.current_redir_info();
        actions.push(BridgeAction::Qemu(HostPacket::EpInfo(eps)));
        actions.push(BridgeAction::Qemu(HostPacket::InterfaceInfo(ifaces)));
        actions
    }

    fn enqueue_reset_urb(&mut self) -> CmdSubmit {
        // At most one `PendingKind::Reset` can be in flight at a time and it carries 0 payload
        // bytes, so inserting it directly keeps `in_flight` bounded at `MAX_IN_FLIGHT + 1` while
        // guaranteeing the port-reset URB immediately follows the unlink batch even if the table
        // was full.
        let seqnum = self.next_seq(Direction::Out);
        self.in_flight
            .insert(seqnum, Pending { kind: PendingKind::Reset, bytes: 0, cancelled: false });
        CmdSubmit {
            seqnum,
            devid: self.device.devid(),
            direction: Direction::Out,
            endpoint: 0,
            transfer_flags: 0,
            transfer_buffer_length: 0,
            interval: 0,
            setup: RESET_DEVICE_SETUP.to_wire(),
            data: Vec::new(),
        }
    }

    fn handle_unlink_reply(&mut self, unlink_seqnum: u32, status: i32) -> Vec<BridgeAction> {
        let Some(target) = self.unlinks.remove(&unlink_seqnum) else {
            return Vec::new();
        };
        // Non-zero status (typically -ECONNRESET = -104) confirms the server cancelled the URB
        // before completion, so no USBIP_RET_SUBMIT will arrive for `target`.
        if status != 0
            && let Some(pending) = self.in_flight.remove(&target)
        {
            self.cleanup_pending(&pending, target);
            let mut actions = self.reject(&pending.kind, Status::Cancelled);
            self.resume_stalled_interrupt_streams(&mut actions);
            return actions;
        }
        Vec::new()
    }

    fn handle_submit_reply(
        &mut self,
        seqnum: u32,
        raw_status: i32,
        actual_length: u32,
        data: Vec<u8>,
    ) -> Vec<BridgeAction> {
        let Some(pending) = self.in_flight.remove(&seqnum) else {
            log::warn!("usbip: unexpected reply for unknown seqnum {seqnum}");
            return Vec::new();
        };
        let poll_still_active = match pending.kind {
            PendingKind::InterruptPoll { endpoint } => {
                self.interrupt_streams.get(&endpoint) == Some(&Some(seqnum))
            }
            _ => false,
        };
        self.cleanup_pending(&pending, seqnum);
        if pending.cancelled {
            let mut actions = self.reject(&pending.kind, Status::Cancelled);
            self.resume_stalled_interrupt_streams(&mut actions);
            return actions;
        }
        let max_len = pending.bytes as u32;
        let status = errno_to_status(raw_status);
        let mut actions = match pending.kind {
            PendingKind::Control { id, endpoint, setup } => {
                let (length, payload) = completion(setup.is_in(), actual_length, max_len, data);
                vec![BridgeAction::Qemu(HostPacket::Control {
                    id,
                    endpoint,
                    setup,
                    status,
                    length: length as u16,
                    data: payload,
                })]
            }
            PendingKind::Bulk { id, endpoint } => {
                let (length, payload) =
                    completion(endpoint & 0x80 != 0, actual_length, max_len, data);
                vec![BridgeAction::Qemu(HostPacket::Bulk {
                    id,
                    endpoint,
                    status,
                    length,
                    data: payload,
                })]
            }
            PendingKind::InterruptOnce { id, endpoint } => {
                let (length, payload) =
                    completion(endpoint & 0x80 != 0, actual_length, max_len, data);
                vec![BridgeAction::Qemu(HostPacket::Interrupt {
                    id,
                    endpoint,
                    status,
                    length: length as u16,
                    data: payload,
                })]
            }
            PendingKind::InterruptPoll { endpoint } => {
                if !poll_still_active {
                    Vec::new()
                } else if status == Status::Timeout && data.is_empty() {
                    // An idle poll timeout is normal for interrupt IN endpoints; simply re-arm
                    // without delivering a spurious error packet to QEMU.
                    Vec::new()
                } else if status == Status::Success || status == Status::Timeout {
                    let (length, payload) = completion(true, actual_length, max_len, data);
                    vec![BridgeAction::Qemu(HostPacket::Interrupt {
                        id: 0,
                        endpoint,
                        status,
                        length: length as u16,
                        data: payload,
                    })]
                } else {
                    // QEMU's `usb-redir` only stops (and later restarts) interrupt receiving via
                    // `InterruptReceivingStatus`. Remove the stream on Stall so a subsequent
                    // `StartInterruptReceiving` restarts it; keep and re-arm on transient errors.
                    if status == Status::Stall {
                        self.interrupt_streams.remove(&endpoint);
                    }
                    vec![BridgeAction::Qemu(HostPacket::InterruptReceivingStatus {
                        id: 0,
                        status,
                        endpoint,
                    })]
                }
            }
            PendingKind::Reset => {
                if raw_status != 0 {
                    log::debug!("usb: device reset URB returned status {raw_status}");
                }
                Vec::new()
            }
            PendingKind::SetConfiguration { id, configuration } => {
                let mut actions = Vec::new();
                if status == Status::Success {
                    actions.extend(self.cancel_all_interrupt_streams());
                    self.active_config = configuration;
                    self.alt_settings.clear();
                    let (ifaces, eps) = self.current_redir_info();
                    actions.push(BridgeAction::Qemu(HostPacket::EpInfo(eps)));
                    actions.push(BridgeAction::Qemu(HostPacket::InterfaceInfo(ifaces)));
                }
                actions.push(BridgeAction::Qemu(HostPacket::ConfigurationStatus {
                    id,
                    status,
                    configuration: self.active_config,
                }));
                actions
            }
            PendingKind::GetConfiguration { id } => {
                let configuration = if status == Status::Success && !data.is_empty() {
                    self.active_config = data[0];
                    data[0]
                } else {
                    self.active_config
                };
                vec![BridgeAction::Qemu(HostPacket::ConfigurationStatus {
                    id,
                    status,
                    configuration,
                })]
            }
            PendingKind::SetAltSetting { id, interface, alt } => {
                let mut actions = Vec::new();
                if status == Status::Success {
                    actions.extend(self.cancel_interface_interrupt_streams(interface));
                    self.alt_settings.insert(interface, alt);
                    let (ifaces, eps) = self.current_redir_info();
                    actions.push(BridgeAction::Qemu(HostPacket::EpInfo(eps)));
                    actions.push(BridgeAction::Qemu(HostPacket::InterfaceInfo(ifaces)));
                }
                let active_alt = self.alt_settings.get(&interface).copied().unwrap_or(0);
                actions.push(BridgeAction::Qemu(HostPacket::AltSettingStatus {
                    id,
                    status,
                    interface,
                    alt: active_alt,
                }));
                actions
            }
            PendingKind::GetAltSetting { id, interface } => {
                let alt = if status == Status::Success && !data.is_empty() {
                    self.alt_settings.insert(interface, data[0]);
                    data[0]
                } else {
                    self.alt_settings.get(&interface).copied().unwrap_or(0)
                };
                vec![BridgeAction::Qemu(HostPacket::AltSettingStatus {
                    id,
                    status,
                    interface,
                    alt,
                })]
            }
        };
        self.resume_stalled_interrupt_streams(&mut actions);
        actions
    }

    fn cleanup_pending(&mut self, pending: &Pending, seqnum: u32) {
        self.in_flight_bytes = self.in_flight_bytes.saturating_sub(pending.bytes);
        if let Some(id) = pending.kind.cancellable_redir_id()
            && self.by_redir_id.get(&id) == Some(&seqnum)
        {
            self.by_redir_id.remove(&id);
        }
        if let PendingKind::InterruptPoll { endpoint } = pending.kind
            && self.interrupt_streams.get(&endpoint) == Some(&Some(seqnum))
        {
            self.interrupt_streams.insert(endpoint, None);
        }
    }

    /// Re-arms any active interrupt IN stream that currently has no in-flight poll (either because
    /// its previous poll just completed or because the in-flight cap had been reached earlier).
    fn resume_stalled_interrupt_streams(&mut self, actions: &mut Vec<BridgeAction>) {
        let stalled: Vec<u8> = self
            .interrupt_streams
            .iter()
            .filter_map(|(&ep, seq)| seq.is_none().then_some(ep))
            .collect();
        for endpoint in stalled {
            if let Some(cmd) = self.enqueue_interrupt_poll(endpoint) {
                actions.push(BridgeAction::Submit(cmd));
            } else {
                break;
            }
        }
    }

    fn submit_control(
        &mut self,
        setup: Setup,
        data: Vec<u8>,
        kind: PendingKind,
    ) -> Vec<BridgeAction> {
        let ep = if setup.is_in() { 0x80 } else { 0x00 };
        self.submit(TransferSpec::new(ep, u32::from(setup.length), data, setup.to_wire(), 0), kind)
    }

    fn submit(&mut self, spec: TransferSpec, kind: PendingKind) -> Vec<BridgeAction> {
        let Some(seqnum) = self.alloc_in_flight(
            kind.clone(),
            spec.direction,
            spec.transfer_buffer_length as usize,
        ) else {
            return self.reject(&kind, Status::IoError);
        };
        vec![BridgeAction::Submit(CmdSubmit {
            seqnum,
            devid: self.device.devid(),
            direction: spec.direction,
            endpoint: spec.endpoint,
            transfer_flags: 0,
            transfer_buffer_length: spec.transfer_buffer_length,
            interval: spec.interval,
            setup: spec.setup,
            data: spec.data,
        })]
    }

    fn reject(&self, kind: &PendingKind, status: Status) -> Vec<BridgeAction> {
        kind.error_reply(status, self.active_config, &self.alt_settings)
            .into_iter()
            .map(BridgeAction::Qemu)
            .collect()
    }

    fn start_interrupt_stream(&mut self, id: u64, endpoint: u8) -> Vec<BridgeAction> {
        if endpoint & 0x80 == 0 {
            return vec![BridgeAction::Qemu(HostPacket::InterruptReceivingStatus {
                id,
                status: Status::Invalid,
                endpoint,
            })];
        }
        let mut actions = vec![BridgeAction::Qemu(HostPacket::InterruptReceivingStatus {
            id,
            status: Status::Success,
            endpoint,
        })];
        if let Entry::Vacant(slot) = self.interrupt_streams.entry(endpoint) {
            slot.insert(None);
            if let Some(cmd) = self.enqueue_interrupt_poll(endpoint) {
                actions.push(BridgeAction::Submit(cmd));
            }
        }
        actions
    }

    fn stop_interrupt_stream(&mut self, id: u64, endpoint: u8) -> Vec<BridgeAction> {
        let mut actions = Vec::new();
        if let Some(Some(target)) = self.interrupt_streams.remove(&endpoint)
            && let Some(unlink) = self.cancel_seqnum(target)
        {
            actions.push(BridgeAction::Unlink(unlink));
        }
        actions.push(BridgeAction::Qemu(HostPacket::InterruptReceivingStatus {
            id,
            status: Status::Success,
            endpoint,
        }));
        actions
    }

    fn cancel_all_interrupt_streams(&mut self) -> Vec<BridgeAction> {
        let endpoints: Vec<u8> = self.interrupt_streams.keys().copied().collect();
        self.cancel_interrupt_endpoints(&endpoints)
    }

    fn cancel_interface_interrupt_streams(&mut self, interface: u8) -> Vec<BridgeAction> {
        let alt = self.alt_settings.get(&interface).copied().unwrap_or(0);
        let endpoints = self
            .configurations
            .get(&self.active_config)
            .map(|cfg| cfg.interface_endpoints(interface, alt))
            .unwrap_or_default();
        self.cancel_interrupt_endpoints(&endpoints)
    }

    fn cancel_interrupt_endpoints(&mut self, endpoints: &[u8]) -> Vec<BridgeAction> {
        let mut actions = Vec::new();
        for &endpoint in endpoints {
            if let Some(Some(target)) = self.interrupt_streams.remove(&endpoint)
                && let Some(unlink) = self.cancel_seqnum(target)
            {
                actions.push(BridgeAction::Unlink(unlink));
            }
        }
        actions
    }

    fn enqueue_interrupt_poll(&mut self, endpoint: u8) -> Option<CmdSubmit> {
        let (max_packet, interval) = self.interrupt_params(endpoint);
        let seqnum = self.alloc_in_flight(
            PendingKind::InterruptPoll { endpoint },
            Direction::In,
            usize::from(max_packet),
        )?;
        self.interrupt_streams.insert(endpoint, Some(seqnum));
        Some(CmdSubmit {
            seqnum,
            devid: self.device.devid(),
            direction: Direction::In,
            endpoint: endpoint & 0x0f,
            transfer_flags: 0,
            transfer_buffer_length: u32::from(max_packet),
            interval,
            setup: [0; 8],
            data: Vec::new(),
        })
    }

    fn cancel_by_redir_id(&mut self, redir_id: u64) -> Vec<BridgeAction> {
        let Some(&target) = self.by_redir_id.get(&redir_id) else {
            return Vec::new();
        };
        self.cancel_seqnum(target).into_iter().map(BridgeAction::Unlink).collect()
    }

    fn cancel_seqnum(&mut self, target: u32) -> Option<CmdUnlink> {
        let pending = self.in_flight.get_mut(&target)?;
        if pending.cancelled {
            return None;
        }
        pending.cancelled = true;
        if self.unlinks.len() >= MAX_UNLINKS {
            log::warn!(
                "usb: in-flight unlink table full ({MAX_UNLINKS}), cancelling transfer locally"
            );
            return None;
        }
        let seqnum = self.next_seq(Direction::Out);
        self.unlinks.insert(seqnum, target);
        Some(CmdUnlink { seqnum, devid: self.device.devid(), unlink_seqnum: target })
    }

    fn alloc_in_flight(
        &mut self,
        kind: PendingKind,
        direction: Direction,
        bytes: usize,
    ) -> Option<u32> {
        if self.in_flight.len() >= MAX_IN_FLIGHT
            || self.in_flight_bytes.saturating_add(bytes) > MAX_IN_FLIGHT_BYTES
        {
            log::warn!(
                "usb: in-flight URB budget full ({}/{MAX_IN_FLIGHT} URBs, {}/{MAX_IN_FLIGHT_BYTES} B), refusing transfer",
                self.in_flight.len(),
                self.in_flight_bytes,
            );
            return None;
        }
        let seqnum = self.next_seq(direction);
        if let Some(id) = kind.cancellable_redir_id() {
            self.by_redir_id.insert(id, seqnum);
        }
        self.in_flight_bytes = self.in_flight_bytes.saturating_add(bytes);
        self.in_flight.insert(seqnum, Pending { kind, bytes, cancelled: false });
        Some(seqnum)
    }

    fn next_seq(&mut self, direction: Direction) -> u32 {
        let bit = u32::from(direction == Direction::In);
        loop {
            let counter = self.next_seq_counter;
            self.next_seq_counter = if counter >= 0x3fff_ffff { 1 } else { counter + 1 };
            let seq = (counter << 1) | bit;
            if !self.in_flight.contains_key(&seq) && !self.unlinks.contains_key(&seq) {
                return seq;
            }
        }
    }

    fn current_redir_info(&self) -> (InterfaceInfo, EndpointInfo) {
        let speed = self.device.speed;
        if let Some(cfg) = self.configurations.get(&self.active_config) {
            cfg.redir_info(speed, &self.alt_settings)
        } else {
            (
                InterfaceInfo { interfaces: Vec::new() },
                EndpointInfo { endpoints: control_endpoints(speed) },
            )
        }
    }

    fn endpoint_interval(&self, endpoint: u8) -> i32 {
        self.configurations
            .get(&self.active_config)
            .and_then(|cfg| cfg.find_endpoint(&self.alt_settings, endpoint))
            .map(|ep| i32::from(ep.interval))
            .unwrap_or(0)
    }

    fn interrupt_params(&self, endpoint: u8) -> (u16, i32) {
        self.configurations
            .get(&self.active_config)
            .and_then(|cfg| cfg.find_endpoint(&self.alt_settings, endpoint))
            .map(|ep| (ep.effective_max_packet_size().max(8), i32::from(ep.interval)))
            .unwrap_or((64, 1))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use nac_iphone::{CAPABILITIES, CARPLAY_MODE};
    use nac_link::usb_descriptor::parse_configuration;
    use nac_link::usbip::seqnum_is_in;
    use nac_link::usbredir::{Capabilities, Speed};

    fn sample_device() -> (ImportedDevice, Vec<Configuration>) {
        let dev = ImportedDevice {
            bus_id: "1-4".into(),
            busnum: 1,
            devnum: 4,
            speed: Speed::High,
            vendor_id: 0x1209,
            product_id: 0x0001,
            device_version: 0x0100,
            class: 0,
            subclass: 0,
            protocol: 0,
            configuration: 1,
            num_configurations: 1,
        };
        let mut raw = Vec::new();
        raw.extend_from_slice(&[9, 0x02, 39, 0, 1, 1, 0, 0x80, 50]);
        raw.extend_from_slice(&[9, 0x04, 0, 0, 3, 0x08, 0x06, 0x50, 0]);
        raw.extend_from_slice(&[7, 0x05, 0x81, 0x02, 0x00, 0x02, 0]);
        raw.extend_from_slice(&[7, 0x05, 0x02, 0x02, 0x00, 0x02, 0]);
        raw.extend_from_slice(&[7, 0x05, 0x83, 0x03, 16, 0, 4]);
        let cfg = parse_configuration(&raw).unwrap();
        (dev, vec![cfg])
    }

    #[test]
    fn hello_announces_endpoints_interfaces_and_device_connect() {
        let (dev, cfgs) = sample_device();
        let mut state = BridgeState::new(dev, cfgs);
        let actions = state.on_guest_packet(GuestPacket::Hello {
            version: "qemu".into(),
            capabilities: Capabilities::default(),
        });
        assert_eq!(actions.len(), 3);
        assert!(matches!(actions[0], BridgeAction::Qemu(HostPacket::EpInfo(_))));
        assert!(matches!(actions[1], BridgeAction::Qemu(HostPacket::InterfaceInfo(_))));
        assert!(matches!(
            actions[2],
            BridgeAction::Qemu(HostPacket::DeviceConnect(dc))
            if dc.vendor_id == 0x1209 && dc.product_id == 0x0001
        ));
    }

    #[test]
    fn an_iphones_requests_for_carplay_are_refused_where_they_have_to_be() {
        use CarPlayRequests::{Bridged, PassedOn, Refused};

        const IPHONE: u16 = 0x05ac;
        const OTHER: u16 = 0x1209;
        let question = Setup { request: CAPABILITIES, index: 0, length: 4, ..CARPLAY_MODE };
        let other_mode = Setup { request_type: 0x40, value: 1, length: 0, ..CARPLAY_MODE };
        for (vendor, setup, carplay, is_refused) in [
            (IPHONE, question, Refused, true),
            (IPHONE, question, PassedOn, false),
            (IPHONE, question, Bridged, false),
            (OTHER, question, Refused, false),
            (IPHONE, CARPLAY_MODE, Refused, true),
            (IPHONE, CARPLAY_MODE, PassedOn, true),
            (IPHONE, CARPLAY_MODE, Bridged, false),
            (OTHER, CARPLAY_MODE, PassedOn, false),
            (IPHONE, other_mode, Refused, true),
            (IPHONE, other_mode, PassedOn, true),
        ] {
            let (device, configurations) = sample_device();
            let device = ImportedDevice { vendor_id: vendor, ..device };
            let mut state = BridgeState::new(device, configurations).with_carplay(carplay);
            let endpoint = if setup.is_in() { 0x80 } else { 0 };
            let request = GuestPacket::Control { id: 1, endpoint, setup, data: Vec::new() };
            let actions = state.on_guest_packet(request);
            let context = format!("{vendor:#x}, {setup:?}, {carplay:?}");
            if is_refused {
                let (status, data) = (Status::Stall, Vec::new());
                let stall = HostPacket::Control { id: 1, endpoint, setup, status, length: 0, data };
                assert_eq!(actions, [BridgeAction::Qemu(stall)], "{context}");
            } else {
                assert!(matches!(actions[..], [BridgeAction::Submit(_)]), "{context}");
            }
        }
    }

    #[test]
    fn bridges_bulk_in_and_out_transfers_and_encodes_direction_in_seqnum() {
        let (dev, cfgs) = sample_device();
        let mut state = BridgeState::new(dev, cfgs);

        let too_big = state.on_guest_packet(GuestPacket::Bulk {
            id: 9,
            endpoint: 0x81,
            length: MAX_TRANSFER_DATA + 1,
            data: Vec::new(),
        });
        assert_eq!(
            too_big,
            vec![BridgeAction::Qemu(HostPacket::Bulk {
                id: 9,
                endpoint: 0x81,
                status: Status::Invalid,
                length: 0,
                data: Vec::new(),
            })]
        );

        let out_actions = state.on_guest_packet(GuestPacket::Bulk {
            id: 10,
            endpoint: 0x02,
            length: 4,
            data: vec![1, 2, 3, 4],
        });
        let seq_out = match &out_actions[0] {
            BridgeAction::Submit(cmd) => {
                assert_eq!(cmd.direction, Direction::Out);
                assert!(!seqnum_is_in(cmd.seqnum));
                assert_eq!(cmd.endpoint, 2);
                assert_eq!(cmd.data, vec![1, 2, 3, 4]);
                cmd.seqnum
            }
            other => panic!("unexpected {other:?}"),
        };

        let reply = state.on_usbip_reply(UsbIpReply::Submit {
            seqnum: seq_out,
            status: 0,
            actual_length: 4,
            data: Vec::new(),
        });
        assert_eq!(
            reply,
            vec![BridgeAction::Qemu(HostPacket::Bulk {
                id: 10,
                endpoint: 0x02,
                status: Status::Success,
                length: 4,
                data: Vec::new(),
            })]
        );

        let in_actions = state.on_guest_packet(GuestPacket::Bulk {
            id: 11,
            endpoint: 0x81,
            length: 512,
            data: Vec::new(),
        });
        let seq_in = match &in_actions[0] {
            BridgeAction::Submit(cmd) => {
                assert!(seqnum_is_in(cmd.seqnum));
                cmd.seqnum
            }
            other => panic!("unexpected {other:?}"),
        };
        let reply = state.on_usbip_reply(UsbIpReply::Submit {
            seqnum: seq_in,
            status: 0,
            actual_length: 3,
            data: vec![9, 8, 7],
        });
        assert_eq!(
            reply,
            vec![BridgeAction::Qemu(HostPacket::Bulk {
                id: 11,
                endpoint: 0x81,
                status: Status::Success,
                length: 3,
                data: vec![9, 8, 7],
            })]
        );
    }

    #[test]
    fn streams_interrupt_in_packets_and_unlinks_on_stop_or_config_change() {
        let (dev, cfgs) = sample_device();
        let mut state = BridgeState::new(dev, cfgs);

        let started =
            state.on_guest_packet(GuestPacket::StartInterruptReceiving { id: 1, endpoint: 0x83 });
        let first_seq = match &started[1] {
            BridgeAction::Submit(cmd) => cmd.seqnum,
            other => panic!("unexpected {other:?}"),
        };

        let next = state.on_usbip_reply(UsbIpReply::Submit {
            seqnum: first_seq,
            status: 0,
            actual_length: 2,
            data: vec![0xaa, 0xbb],
        });
        assert!(matches!(
            &next[0],
            BridgeAction::Qemu(HostPacket::Interrupt { id: 0, endpoint: 0x83, data, .. })
            if data == &[0xaa, 0xbb]
        ));
        let second_seq = match &next[1] {
            BridgeAction::Submit(cmd) => cmd.seqnum,
            other => panic!("unexpected {other:?}"),
        };

        // Stopping unlinks the in-flight poll; cancelling it must not emit a spurious Interrupt
        // packet to QEMU.
        let stopped =
            state.on_guest_packet(GuestPacket::StopInterruptReceiving { id: 2, endpoint: 0x83 });
        let unlink_seq = match &stopped[0] {
            BridgeAction::Unlink(u) => {
                assert_eq!(u.unlink_seqnum, second_seq);
                u.seqnum
            }
            other => panic!("unexpected {other:?}"),
        };
        let actions = state.on_usbip_reply(UsbIpReply::Unlink { seqnum: unlink_seq, status: -104 });
        assert!(actions.is_empty());
        assert_eq!(state.in_flight_count(), 0);
        assert_eq!(state.in_flight_bytes(), 0);
    }

    #[test]
    fn cancelled_transfers_reply_cancelled_once_on_unlink_or_late_submit() {
        let (dev, cfgs) = sample_device();
        let mut state = BridgeState::new(dev, cfgs);

        // Case 1: server cancels URB via USBIP_RET_UNLINK with -ECONNRESET.
        let req1 = state.on_guest_packet(GuestPacket::Bulk {
            id: 21,
            endpoint: 0x81,
            length: 512,
            data: Vec::new(),
        });
        let seq1 = match &req1[0] {
            BridgeAction::Submit(cmd) => cmd.seqnum,
            other => panic!("unexpected {other:?}"),
        };
        let cancel1 = state.on_guest_packet(GuestPacket::CancelDataPacket { id: 21 });
        let unlink1 = match &cancel1[0] {
            BridgeAction::Unlink(u) => {
                assert_eq!(u.unlink_seqnum, seq1);
                u.seqnum
            }
            other => panic!("unexpected {other:?}"),
        };
        let reply1 = state.on_usbip_reply(UsbIpReply::Unlink { seqnum: unlink1, status: -104 });
        assert_eq!(
            reply1,
            vec![BridgeAction::Qemu(HostPacket::Bulk {
                id: 21,
                endpoint: 0x81,
                status: Status::Cancelled,
                length: 0,
                data: Vec::new(),
            })]
        );

        // Case 2: URB finished before unlink arrived; USBIP_RET_SUBMIT arrives while cancelled.
        let req2 = state.on_guest_packet(GuestPacket::Bulk {
            id: 22,
            endpoint: 0x81,
            length: 512,
            data: Vec::new(),
        });
        let seq2 = match &req2[0] {
            BridgeAction::Submit(cmd) => cmd.seqnum,
            other => panic!("unexpected {other:?}"),
        };
        let cancel2 = state.on_guest_packet(GuestPacket::CancelDataPacket { id: 22 });
        let unlink2 = match &cancel2[0] {
            BridgeAction::Unlink(u) => u.seqnum,
            other => panic!("unexpected {other:?}"),
        };
        let reply2 = state.on_usbip_reply(UsbIpReply::Submit {
            seqnum: seq2,
            status: 0,
            actual_length: 4,
            data: vec![1, 2, 3, 4],
        });
        assert_eq!(
            reply2,
            vec![BridgeAction::Qemu(HostPacket::Bulk {
                id: 22,
                endpoint: 0x81,
                status: Status::Cancelled,
                length: 0,
                data: Vec::new(),
            })]
        );
        // Subsequent status=0 unlink ack does not duplicate the reply.
        assert!(state.on_usbip_reply(UsbIpReply::Unlink { seqnum: unlink2, status: 0 }).is_empty());
    }

    #[test]
    fn guest_reset_cancels_in_flight_urbs_and_forwards_port_reset() {
        let (dev, cfgs) = sample_device();
        let mut state = BridgeState::new(dev, cfgs);

        let req = state.on_guest_packet(GuestPacket::Bulk {
            id: 30,
            endpoint: 0x81,
            length: 64,
            data: Vec::new(),
        });
        let bulk_seq = match &req[0] {
            BridgeAction::Submit(cmd) => cmd.seqnum,
            other => panic!("unexpected {other:?}"),
        };

        let reset = state.on_guest_packet(GuestPacket::Reset);
        assert!(matches!(
            &reset[0],
            BridgeAction::Unlink(u) if u.unlink_seqnum == bulk_seq
        ));
        let reset_seq = match &reset[1] {
            BridgeAction::Submit(cmd) => {
                assert_eq!(cmd.direction, Direction::Out);
                assert_eq!(cmd.endpoint, 0);
                assert_eq!(cmd.setup, RESET_DEVICE_SETUP.to_wire());
                cmd.seqnum
            }
            other => panic!("expected reset submit, got {other:?}"),
        };
        assert!(matches!(&reset[2], BridgeAction::Qemu(HostPacket::EpInfo(_))));
        assert!(matches!(&reset[3], BridgeAction::Qemu(HostPacket::InterfaceInfo(_))));

        // Completing the reset URB emits nothing extra and frees its slot.
        assert!(
            state
                .on_usbip_reply(UsbIpReply::Submit {
                    seqnum: reset_seq,
                    status: 0,
                    actual_length: 0,
                    data: Vec::new(),
                })
                .is_empty()
        );
        assert_eq!(state.in_flight_count(), 1); // only the cancelled bulk URB remains
    }

    #[test]
    fn stalled_interrupt_stream_recovers_when_in_flight_slot_frees() {
        let (dev, cfgs) = sample_device();
        let mut state = BridgeState::new(dev, cfgs);

        let mut first_bulk_seq = 0;
        for i in 0..MAX_IN_FLIGHT {
            let actions = state.on_guest_packet(GuestPacket::Bulk {
                id: i as u64,
                endpoint: 0x81,
                length: 64,
                data: Vec::new(),
            });
            if i == 0 {
                first_bulk_seq = match &actions[0] {
                    BridgeAction::Submit(cmd) => cmd.seqnum,
                    other => panic!("unexpected {other:?}"),
                };
            }
        }

        // Starting an interrupt stream while full acknowledges the stream but cannot submit yet.
        let started =
            state.on_guest_packet(GuestPacket::StartInterruptReceiving { id: 99, endpoint: 0x83 });
        assert_eq!(started.len(), 1);
        assert!(matches!(
            started[0],
            BridgeAction::Qemu(HostPacket::InterruptReceivingStatus {
                id: 99,
                status: Status::Success,
                endpoint: 0x83
            })
        ));

        // Completing one bulk URB frees a slot and automatically kicks off the stalled interrupt
        // poll.
        let actions = state.on_usbip_reply(UsbIpReply::Submit {
            seqnum: first_bulk_seq,
            status: 0,
            actual_length: 0,
            data: Vec::new(),
        });
        assert!(matches!(actions[0], BridgeAction::Qemu(HostPacket::Bulk { id: 0, .. })));
        assert!(matches!(
            actions[1],
            BridgeAction::Submit(ref cmd) if cmd.endpoint == 3 && cmd.direction == Direction::In
        ));
    }

    #[test]
    fn cancel_data_packet_cannot_suppress_set_configuration_status() {
        let (dev, cfgs) = sample_device();
        let mut state = BridgeState::new(dev, cfgs);

        let set_cfg =
            state.on_guest_packet(GuestPacket::SetConfiguration { id: 77, configuration: 1 });
        let seq = match &set_cfg[0] {
            BridgeAction::Submit(cmd) => cmd.seqnum,
            other => panic!("unexpected {other:?}"),
        };
        // CancelDataPacket with the same id must not cancel SetConfiguration.
        assert!(state.on_guest_packet(GuestPacket::CancelDataPacket { id: 77 }).is_empty());

        let reply = state.on_usbip_reply(UsbIpReply::Submit {
            seqnum: seq,
            status: 0,
            actual_length: 0,
            data: Vec::new(),
        });
        assert!(reply.iter().any(|a| matches!(
            a,
            BridgeAction::Qemu(HostPacket::ConfigurationStatus {
                id: 77,
                status: Status::Success,
                configuration: 1
            })
        )));
    }

    #[test]
    fn truncates_oversized_control_in_replies_and_rejects_mismatched_control_out() {
        let (dev, _) = sample_device();
        let mut state = BridgeState::new(dev, Vec::new());
        let connect = state.connect_packets();
        assert!(matches!(
            &connect[0],
            HostPacket::EpInfo(info) if info.endpoints.len() == 2
                && info.endpoints[0].address == 0x00
                && info.endpoints[1].address == 0x80
        ));

        let setup_out = Setup { request_type: 0x00, request: 0x01, value: 0, index: 0, length: 4 };
        let bad = state.on_guest_packet(GuestPacket::Control {
            id: 55,
            endpoint: 0,
            setup: setup_out,
            data: vec![1, 2],
        });
        assert_eq!(
            bad,
            vec![BridgeAction::Qemu(HostPacket::Control {
                id: 55,
                endpoint: 0,
                setup: setup_out,
                status: Status::Invalid,
                length: 0,
                data: Vec::new(),
            })]
        );

        let bad_bulk = state.on_guest_packet(GuestPacket::Bulk {
            id: 57,
            endpoint: 0x02,
            length: 4,
            data: vec![1, 2],
        });
        assert_eq!(
            bad_bulk,
            vec![BridgeAction::Qemu(HostPacket::Bulk {
                id: 57,
                endpoint: 0x02,
                status: Status::Invalid,
                length: 0,
                data: Vec::new(),
            })]
        );

        let bad_int = state.on_guest_packet(GuestPacket::Interrupt {
            id: 58,
            endpoint: 0x03,
            length: 4,
            data: vec![1, 2],
        });
        assert_eq!(
            bad_int,
            vec![BridgeAction::Qemu(HostPacket::Interrupt {
                id: 58,
                endpoint: 0x03,
                status: Status::Invalid,
                length: 0,
                data: Vec::new(),
            })]
        );

        let setup_in = Setup { request_type: 0x80, request: 0x06, value: 0, index: 0, length: 64 };
        let req = state.on_guest_packet(GuestPacket::Control {
            id: 56,
            endpoint: 0,
            setup: setup_in,
            data: Vec::new(),
        });
        let seq = match &req[0] {
            BridgeAction::Submit(cmd) => cmd.seqnum,
            other => panic!("unexpected {other:?}"),
        };
        let reply = state.on_usbip_reply(UsbIpReply::Submit {
            seqnum: seq,
            status: 0,
            actual_length: 70_000,
            data: vec![0xab; 70_000],
        });
        match &reply[0] {
            BridgeAction::Qemu(HostPacket::Control { length, data, .. }) => {
                assert_eq!(*length, 64);
                assert_eq!(data.len(), 64);
            }
            other => panic!("unexpected {other:?}"),
        }
    }

    #[test]
    fn enforces_in_flight_count_and_byte_caps_and_ignores_unknown_replies() {
        let (dev, cfgs) = sample_device();
        let mut state = BridgeState::new(dev.clone(), cfgs.clone());

        // Byte cap: four 1 MiB bulk transfers fill the 4 MiB budget; a fifth is rejected.
        for i in 0..4 {
            let actions = state.on_guest_packet(GuestPacket::Bulk {
                id: i,
                endpoint: 0x81,
                length: MAX_TRANSFER_DATA,
                data: Vec::new(),
            });
            assert!(matches!(actions[0], BridgeAction::Submit(_)));
        }
        assert_eq!(state.in_flight_bytes(), MAX_IN_FLIGHT_BYTES);
        let over_bytes = state.on_guest_packet(GuestPacket::Bulk {
            id: 4,
            endpoint: 0x81,
            length: 512,
            data: Vec::new(),
        });
        assert!(matches!(
            over_bytes[0],
            BridgeAction::Qemu(HostPacket::Bulk { id: 4, status: Status::IoError, .. })
        ));

        // Count cap: MAX_IN_FLIGHT small transfers fill the slot budget.
        let mut state = BridgeState::new(dev, cfgs);
        for i in 0..MAX_IN_FLIGHT {
            let actions = state.on_guest_packet(GuestPacket::Bulk {
                id: i as u64,
                endpoint: 0x81,
                length: 64,
                data: Vec::new(),
            });
            assert!(matches!(actions[0], BridgeAction::Submit(_)));
        }
        let overflow = state.on_guest_packet(GuestPacket::Bulk {
            id: 9999,
            endpoint: 0x81,
            length: 64,
            data: Vec::new(),
        });
        assert!(matches!(
            overflow[0],
            BridgeAction::Qemu(HostPacket::Bulk { id: 9999, status: Status::IoError, .. })
        ));
        assert_eq!(state.in_flight_count(), MAX_IN_FLIGHT);

        let actions = state.on_usbip_reply(UsbIpReply::Submit {
            seqnum: 123_456,
            status: 0,
            actual_length: 0,
            data: Vec::new(),
        });
        assert!(actions.is_empty());
    }

    #[test]
    fn failed_set_alt_setting_reports_active_alt_and_idle_interrupt_timeout_rearms_silently() {
        let (dev, cfgs) = sample_device();
        let mut state = BridgeState::new(dev, cfgs);

        let set_alt =
            state.on_guest_packet(GuestPacket::SetAltSetting { id: 40, interface: 0, alt: 2 });
        let alt_seq = match &set_alt[0] {
            BridgeAction::Submit(cmd) => cmd.seqnum,
            other => panic!("unexpected {other:?}"),
        };
        let reply = state.on_usbip_reply(UsbIpReply::Submit {
            seqnum: alt_seq,
            status: -32, // -EPIPE (Stall)
            actual_length: 0,
            data: Vec::new(),
        });
        assert_eq!(
            reply,
            vec![BridgeAction::Qemu(HostPacket::AltSettingStatus {
                id: 40,
                status: Status::Stall,
                interface: 0,
                alt: 0,
            })]
        );

        let started =
            state.on_guest_packet(GuestPacket::StartInterruptReceiving { id: 41, endpoint: 0x83 });
        let poll_seq = match &started[1] {
            BridgeAction::Submit(cmd) => cmd.seqnum,
            other => panic!("unexpected {other:?}"),
        };
        // Empty timeout reply (-ETIMEDOUT = -110) must re-arm without sending an error packet.
        let timed_out = state.on_usbip_reply(UsbIpReply::Submit {
            seqnum: poll_seq,
            status: -110,
            actual_length: 0,
            data: Vec::new(),
        });
        assert_eq!(timed_out.len(), 1);
        assert!(matches!(
            &timed_out[0],
            BridgeAction::Submit(cmd) if cmd.endpoint == 3 && cmd.direction == Direction::In
        ));
    }

    #[test]
    fn interrupt_poll_stall_stops_stream_for_restart_and_other_errors_rearm() {
        let (dev, cfgs) = sample_device();
        let mut state = BridgeState::new(dev, cfgs);

        let started =
            state.on_guest_packet(GuestPacket::StartInterruptReceiving { id: 1, endpoint: 0x83 });
        let first_seq = match &started[1] {
            BridgeAction::Submit(cmd) => cmd.seqnum,
            other => panic!("unexpected {other:?}"),
        };

        // Transient error (-EIO = -5): report via InterruptReceivingStatus and keep polling.
        let io_err = state.on_usbip_reply(UsbIpReply::Submit {
            seqnum: first_seq,
            status: -5,
            actual_length: 0,
            data: Vec::new(),
        });
        assert_eq!(io_err.len(), 2);
        assert_eq!(
            io_err[0],
            BridgeAction::Qemu(HostPacket::InterruptReceivingStatus {
                id: 0,
                status: Status::IoError,
                endpoint: 0x83,
            })
        );
        let second_seq = match &io_err[1] {
            BridgeAction::Submit(cmd) => cmd.seqnum,
            other => panic!("expected re-arm submit, got {other:?}"),
        };

        // Stall (-EPIPE = -32): report via InterruptReceivingStatus and stop the stream so QEMU
        // can restart it with a fresh StartInterruptReceiving.
        let stalled = state.on_usbip_reply(UsbIpReply::Submit {
            seqnum: second_seq,
            status: -32,
            actual_length: 0,
            data: Vec::new(),
        });
        assert_eq!(
            stalled,
            vec![BridgeAction::Qemu(HostPacket::InterruptReceivingStatus {
                id: 0,
                status: Status::Stall,
                endpoint: 0x83,
            })]
        );

        // QEMU restarts the interrupt stream cleanly.
        let restarted =
            state.on_guest_packet(GuestPacket::StartInterruptReceiving { id: 2, endpoint: 0x83 });
        assert_eq!(restarted.len(), 2);
        assert_eq!(
            restarted[0],
            BridgeAction::Qemu(HostPacket::InterruptReceivingStatus {
                id: 2,
                status: Status::Success,
                endpoint: 0x83,
            })
        );
        assert!(matches!(
            &restarted[1],
            BridgeAction::Submit(cmd) if cmd.endpoint == 3 && cmd.direction == Direction::In
        ));
    }
}
