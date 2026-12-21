//! What the box tells the head unit over MQTT, and what it does with the head unit's requests:
//! its state, its mobile network, its location, and the calls its overhead buttons start.
//!
//! The head unit runs the broker; its telematics box manager (`TelematicBoxManagerSvc`)
//! subscribes to the box's topics and publishes its own:
//!
//! | Topic | From | Payload |
//! |---|---|---|
//! | `atb/location` | box | XML `<xs:schema>` carrying `<location>$GPRMC,…</location>` from the emulated GPS fix, published every second |
//! | `atb/telco/status` | box | XML `<xs:schema>` carrying `<registration>`, `<data_chan_avail>`, `<access_type>` (`GPRS`, `EDGE`, `UMTS`, `HSPA`, `HSPA_PLUS`), `<data_chan_speed>`, `<voice_chan_avail>`, `<signal_strength>`, `<con_mode>` |
//! | `atb/state` | box | decimal: 0 the box is available, anything else busy (in a call): the head unit's connection manager then leaves the box's data channel alone |
//! | `atb/hmi_req` | box | a pop-up for the head unit's screen, an XML `HmiRequest` |
//! | `atb/btel_sms` | box | an SMS to show (not used here) |
//! | `btel/telco/con_req` | head unit | one byte, `1` or `0` (as a digit or a binary value, by box variant): open or close the data channel |
//! | `btel/hmi_ack` | head unit | the pop-up's fate, an XML `HmiResponse` |
//!
//! The manager counts the box as present once its messages keep coming, and as gone when they
//! stop: as in the car, the box publishes `atb/telco/status` followed by `atb/state` every
//! [`STATUS_INTERVAL`] (500 ms), prepending `atb/location` on every second tick (1 Hz).
//!
//! ## Calls
//!
//! The SOS and assistance buttons in the car's roof are wired to the box, not to the head unit:
//! the box places the call through its own modem and SIM, and only tells the head unit, which
//! shows what the box sends. A call makes the box busy and puts up an alert pop-up whose fields
//! the firmware's pop-up reader names (`ATBev_1000_Label_*`: nature of the call, type of eCall,
//! operator, whether the call is established, …), updated as the call proceeds and deleted at
//! its end. Nothing leaves the PC: the call is simulated, its texts say so.

use std::fmt::Write as _;
use std::time::{Duration, Instant, SystemTime};

use nac_gnss::fix::Fix;

use crate::location;

/// How often the box repeats its network status and state (2 Hz, matching the car's recording;
/// `atb/location` goes out on every second tick, at 1 Hz).
pub const STATUS_INTERVAL: Duration = Duration::from_millis(500);
/// How long an overhead SOS or assistance button must be held before the box starts a call
/// (matching the Citroën Connect Box manual; a brief press ends an active call).
pub const HOLD_TO_CALL: Duration = Duration::from_secs(2);
/// How long a simulated call takes to connect.
pub const CONNECT_DELAY: Duration = Duration::from_secs(4);
/// How long a simulated call lasts unless its button ends it first.
pub const CALL_DURATION: Duration = Duration::from_secs(90);

/// The box's MQTT client id, matching the real box's broker session.
pub const CLIENT_ID: &str = "client-id";
/// The head unit's topics, all below `btel/`.
pub const SUBSCRIPTION: &str = "btel/#";

pub const TOPIC_LOCATION: &str = "atb/location";
pub const TOPIC_STATE: &str = "atb/state";
pub const TOPIC_TELCO_STATUS: &str = "atb/telco/status";
pub const TOPIC_HMI_REQUEST: &str = "atb/hmi_req";
pub const TOPIC_CONNECTION_REQUEST: &str = "btel/telco/con_req";
pub const TOPIC_HMI_ACK: &str = "btel/hmi_ack";

/// The mobile network as the box reports it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Network {
    pub registered: bool,
    /// One of the access types the head unit knows: `GPRS`, `EDGE`, `UMTS`, `HSPA`,
    /// `HSPA_PLUS`.
    pub access_type: &'static str,
    /// The data channel's speed in bit/s, formatted in kbit/s to three decimal places as in the
    /// car (e.g. `13_672` → `"13.672"`).
    pub speed_bps: u32,
    /// The reported signal strength (13–14 in the car's recording).
    pub signal_strength: u8,
    /// The box's `<con_mode>` value (`1` in the car's recording).
    pub con_mode: u8,
}

impl Default for Network {
    /// The car's steady-state GPRS modem status (`signal_strength` 14, speed 13.672 kbit/s).
    fn default() -> Self {
        Self {
            registered: true,
            access_type: "GPRS",
            speed_bps: 13_672,
            signal_strength: 14,
            con_mode: 1,
        }
    }
}

/// The box's overhead buttons.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Button {
    /// The red SOS button: an emergency call (eCall), placed manually.
    Sos,
    /// The assistance button: a call to the brand's breakdown assistance.
    Assistance,
}

impl Button {
    pub fn label(self) -> &'static str {
        match self {
            Button::Sos => "SOS",
            Button::Assistance => "assistance",
        }
    }
}

/// A message for the broker.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Publication {
    pub topic: &'static str,
    pub payload: Vec<u8>,
}

/// Something the box did, for its log and its owner.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Event {
    DataChannel {
        open: bool,
    },
    CallStarted(Button),
    CallConnected(Button),
    CallEnded(Button),
    /// The head unit's answer to a pop-up: its id and status (`DISPLAYED`, `TIMEOUT`, …).
    PopupAcknowledged {
        id: u32,
        status: String,
    },
    /// A message from the head unit the box doesn't understand.
    Unknown {
        topic: String,
    },
}

#[derive(Clone, Copy, Debug)]
struct Call {
    button: Button,
    started: Instant,
    connected: bool,
    popup: u32,
}

/// The box's behaviour.
#[derive(Debug)]
pub struct Telematics {
    pub network: Network,
    fix: Fix,
    data_channel: bool,
    call: Option<Call>,
    /// Overhead button currently held while waiting for [`HOLD_TO_CALL`].
    held: Option<(Button, Instant)>,
    /// The head unit may still show this alert if the call ended during an outage.
    published_popup: Option<(u32, Button, bool)>,
    online: bool,
    last_status: Option<Instant>,
    /// Counts periodic status ticks so `atb/location` goes out on every second tick (1 Hz).
    status_ticks: u64,
    /// The next pop-up id; the head unit accepts 1 to 100.
    next_popup: u32,
}

impl Telematics {
    /// Creates the box's state machine for `network` and `fix`; falls back to [`Fix::PARKED`] if
    /// `fix` fails [`Fix::is_valid`].
    pub fn new(network: Network, fix: Fix) -> Self {
        Self {
            network,
            fix: if fix.is_valid() { fix } else { Fix::PARKED },
            data_channel: false,
            call: None,
            held: None,
            published_popup: None,
            online: false,
            last_status: None,
            status_ticks: 0,
            next_popup: 1,
        }
    }

    /// Keep the last published alert while calls continue without the broker.
    pub fn disconnected(&mut self) {
        self.online = false;
    }

    /// Catch up before showing the current call. A surviving head unit may still display an
    /// old alert, while a restarted one needs the current alert in full.
    pub fn connected(&mut self, now: Instant) -> (Vec<Publication>, Vec<Event>) {
        let (_, events) = self.advance_call(now);
        self.online = true;
        self.last_status = None;
        self.status_ticks = 0;
        let mut messages = Vec::new();
        if let Some((id, button, connected)) = self.published_popup.take()
            && self.call.is_none_or(|call| call.popup != id)
        {
            messages.push(popup(id, "Delete", button, connected));
        }
        if let Some(call) = self.call {
            self.published_popup = Some((call.popup, call.button, call.connected));
            messages.push(popup(call.popup, "New", call.button, call.connected));
        }
        (messages, events)
    }

    /// The head unit needs a registered, idle modem to use the channel it requested.
    pub fn data_channel(&self) -> bool {
        self.data_channel && self.network.registered && self.call.is_none()
    }

    /// The call in progress.
    pub fn call(&self) -> Option<Button> {
        self.call.map(|call| call.button)
    }

    /// Whether an overhead button is currently held down waiting for [`HOLD_TO_CALL`].
    pub fn is_button_held(&self) -> bool {
        self.held.is_some()
    }

    /// Aborts any pending overhead button hold without affecting an already-active call (e.g.
    /// when cutting vehicle power, stopping the machine, or restarting the box).
    pub fn cancel_hold(&mut self) {
        self.held = None;
    }

    /// Advances any active call while disconnected from the broker, returning events without
    /// formatting periodic MQTT payloads.
    pub fn advance_calls(&mut self, now: Instant) -> Vec<Event> {
        self.advance_call(now).1
    }

    /// What to publish now: the call's progress, then the periodic location (every second tick),
    /// network status, and state when due.
    pub fn tick(&mut self, now: Instant, utc: SystemTime) -> (Vec<Publication>, Vec<Event>) {
        let (mut publications, events) = self.advance_call(now);
        if self
            .last_status
            .is_none_or(|last| now.saturating_duration_since(last) >= STATUS_INTERVAL)
        {
            if self.status_ticks.is_multiple_of(2) {
                publications.push(Publication {
                    topic: TOPIC_LOCATION,
                    payload: schema_xml(&format!(
                        "<location>{}</location>",
                        location::gprmc(self.fix, utc)
                    )),
                });
            }
            publications.extend(self.status());
            self.status_ticks = self.status_ticks.wrapping_add(1);
            // Step forward by STATUS_INTERVAL when on schedule so timer jitter does not drift the
            // 1 Hz location cadence; clamp to `now` if we fell more than one interval behind.
            self.last_status = Some(match self.last_status {
                Some(last) if now.saturating_duration_since(last) < STATUS_INTERVAL * 2 => {
                    last + STATUS_INTERVAL
                }
                _ => now,
            });
        }
        (publications, events)
    }

    fn advance_call(&mut self, now: Instant) -> (Vec<Publication>, Vec<Event>) {
        let mut publications = Vec::new();
        let mut events = Vec::new();
        if self.call.is_none()
            && let Some((button, since)) = self.held
            && now.saturating_duration_since(since) >= HOLD_TO_CALL
        {
            self.held = None;
            let (started_pubs, event) = self.start_call(button, now);
            publications.extend(started_pubs);
            events.push(event);
            return (publications, events);
        }
        if let Some(mut call) = self.call {
            let elapsed = now.saturating_duration_since(call.started);
            if elapsed >= CALL_DURATION {
                let (ended_pubs, event) = self.end_call(call, now);
                publications.extend(ended_pubs);
                events.push(event);
            } else if !call.connected && elapsed >= CONNECT_DELAY {
                call.connected = true;
                self.call = Some(call);
                if self.online {
                    self.published_popup = Some((call.popup, call.button, true));
                }
                publications.push(popup(call.popup, "Update", call.button, true));
                events.push(Event::CallConnected(call.button));
            }
        }
        (publications, events)
    }

    /// The network status followed by the box's state, matching the car's publication order;
    /// published periodically and immediately after a change.
    pub fn status(&self) -> Vec<Publication> {
        let busy = u8::from(self.call.is_some());
        let network = &self.network;
        let voice_avail = u8::from(network.registered && self.call.is_none());
        let mut body = String::new();
        let _ = write!(
            body,
            "<registration>{}</registration>\r\n\
             <data_chan_avail>{}</data_chan_avail>\r\n\
             <access_type>{}</access_type>\r\n\
             <data_chan_speed>{}.{:03}</data_chan_speed>\r\n\
             <voice_chan_avail>{voice_avail}</voice_chan_avail>\r\n\
             <signal_strength>{}</signal_strength>\r\n\
             <con_mode>{}</con_mode>",
            u8::from(network.registered),
            u8::from(self.data_channel()),
            network.access_type,
            network.speed_bps / 1000,
            network.speed_bps % 1000,
            network.signal_strength,
            network.con_mode,
        );
        vec![
            Publication { topic: TOPIC_TELCO_STATUS, payload: schema_xml(&body) },
            Publication { topic: TOPIC_STATE, payload: busy.to_string().into_bytes() },
        ]
    }

    /// Handles a message from the head unit.
    pub fn message(&mut self, topic: &str, payload: &[u8]) -> (Vec<Publication>, Option<Event>) {
        match (topic, payload) {
            (TOPIC_CONNECTION_REQUEST, [value @ (0 | 1 | b'0' | b'1')]) => {
                let was_open = self.data_channel();
                self.data_channel = matches!(value, b'1' | 1);
                let open = self.data_channel();
                // A request that changes nothing is answered by the next periodic status.
                if open == was_open {
                    return (Vec::new(), None);
                }
                (self.status(), Some(Event::DataChannel { open }))
            }
            (TOPIC_HMI_ACK, _) => {
                let text = String::from_utf8_lossy(payload);
                let id = element(&text, "Id").and_then(|id| id.trim().parse().ok()).unwrap_or(0);
                let status = element(&text, "PopupStatus").unwrap_or_default().to_owned();
                (Vec::new(), Some(Event::PopupAcknowledged { id, status }))
            }
            _ => (Vec::new(), Some(Event::Unknown { topic: topic.to_owned() })),
        }
    }

    /// Handles a raw overhead button edge (`down == true` on press, `false` on release).
    ///
    /// Pressing the active call's button ends the call at once; when idle, holding a button for
    /// [`HOLD_TO_CALL`] starts its call live while still held (releasing sooner cancels, while a
    /// release at or after [`HOLD_TO_CALL`] still commits the completed hold even if no tick ran
    /// in between).
    pub fn button(
        &mut self,
        button: Button,
        down: bool,
        now: Instant,
    ) -> (Vec<Publication>, Option<Event>) {
        if !down {
            if let Some((held, since)) = self.held
                && held == button
            {
                self.held = None;
                if self.call.is_none() && now.saturating_duration_since(since) >= HOLD_TO_CALL {
                    let (publications, event) = self.start_call(button, since + HOLD_TO_CALL);
                    return (publications, Some(event));
                }
            }
            return (Vec::new(), None);
        }
        match self.call {
            Some(call) if call.button == button => {
                self.held = None;
                let (publications, event) = self.end_call(call, now);
                (publications, Some(event))
            }
            // One call at a time, as the box has one modem.
            Some(_) => (Vec::new(), None),
            None => {
                if self.held.is_none() {
                    self.held = Some((button, now));
                }
                (Vec::new(), None)
            }
        }
    }

    fn start_call(&mut self, button: Button, now: Instant) -> (Vec<Publication>, Event) {
        let popup_id = self.next_popup;
        self.next_popup = self.next_popup % 100 + 1;
        self.call = Some(Call { button, started: now, connected: false, popup: popup_id });
        if self.online {
            self.published_popup = Some((popup_id, button, false));
        }
        let mut publications = vec![popup(popup_id, "New", button, false)];
        publications.extend(self.status());
        // Avoid duplicating `status()` if `tick()` runs at the same timestamp while keeping the
        // initial `atb/location` publication when `last_status` is still `None`.
        if self.last_status.is_some() {
            self.last_status = Some(now);
        }
        (publications, Event::CallStarted(button))
    }

    fn end_call(&mut self, call: Call, now: Instant) -> (Vec<Publication>, Event) {
        self.call = None;
        if self.online {
            self.published_popup = None;
        }
        let mut publications = vec![popup(call.popup, "Delete", call.button, call.connected)];
        publications.extend(self.status());
        // Push immediate status/state without incrementing `status_ticks` so the next periodic
        // tick (`STATUS_INTERVAL` later) preserves its 1 Hz `atb/location` parity.
        self.last_status = Some(now);
        (publications, Event::CallEnded(call.button))
    }
}

/// Wraps `body` in the car's `<xs:schema>` XML envelope with CRLF line endings (used by both
/// `atb/telco/status` and `atb/location`).
fn schema_xml(body: &str) -> Vec<u8> {
    format!(
        "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\r\n\
         <xs:schema xmlns:xs=\"http://www.w3.org/2001/XMLSchema\">\r\n\
         {body}\r\n\
         </xs:schema>\r\n"
    )
    .into_bytes()
}

/// An alert pop-up about a call: `order` is `New`, `Update` or `Delete`.
fn popup(id: u32, order: &str, button: Button, connected: bool) -> Publication {
    let (nature, kind, operator) = match button {
        Button::Sos => ("Emergency call", "Manual eCall", "Emergency services (simulated)"),
        Button::Assistance => ("Assistance call", "Assistance", "Brand assistance (simulated)"),
    };
    let (state, progress) =
        if connected { ("Call established", "In call") } else { ("Connecting", "Call started") };
    let fields = [
        ("NatureOfCall", nature),
        ("ContentInformation", "Simulated by the emulator: no call is placed"),
        ("AdviceSituation", "Stay calm and wait for the operator"),
        ("AddInformation", "Press the button again to end"),
        ("OperatorName", operator),
        ("TypeOfEcall", kind),
        ("RestrictionUse", "Vehicle data is not sent"),
        ("CallEstablishedStatus", state),
        ("StartEndCall", progress),
    ];
    let mut xml = format!(
        "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\
         <HmiRequest><Type>Alert</Type><Id>{id}</Id><Order>{order}</Order><HmiContent>"
    );
    for (name, value) in fields {
        let _ = write!(xml, "<ATBev_1000_Label_{name}>{value}</ATBev_1000_Label_{name}>");
    }
    xml.push_str("</HmiContent></HmiRequest>");
    Publication { topic: TOPIC_HMI_REQUEST, payload: xml.into_bytes() }
}

/// The text of the first `<name>` element.
fn element<'a>(xml: &'a str, name: &str) -> Option<&'a str> {
    let start = xml.find(&format!("<{name}>"))? + name.len() + 2;
    let end = start + xml[start..].find(&format!("</{name}>"))?;
    Some(&xml[start..end])
}

#[cfg(test)]
mod tests {
    use std::time::UNIX_EPOCH;

    use super::*;

    fn utc() -> SystemTime {
        UNIX_EPOCH + Duration::from_secs(1_797_770_096)
    }

    fn payload_of(publications: &[Publication], topic: &str) -> Option<String> {
        publications
            .iter()
            .find(|p| p.topic == topic)
            .map(|p| String::from_utf8(p.payload.clone()).unwrap())
    }

    fn topics_of(publications: &[Publication]) -> Vec<&'static str> {
        publications.iter().map(|p| p.topic).collect()
    }

    #[test]
    fn repeats_status_before_state_every_interval_and_location_every_second_tick() {
        let mut atb = Telematics::new(Network::default(), Fix::PARKED);
        let start = Instant::now();
        let (first, _) = atb.tick(start, utc());
        assert_eq!(topics_of(&first), [TOPIC_LOCATION, TOPIC_TELCO_STATUS, TOPIC_STATE]);
        assert_eq!(payload_of(&first, TOPIC_STATE).as_deref(), Some("0"));
        assert_eq!(
            payload_of(&first, TOPIC_TELCO_STATUS).as_deref(),
            Some(
                "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\r\n\
                 <xs:schema xmlns:xs=\"http://www.w3.org/2001/XMLSchema\">\r\n\
                 <registration>1</registration>\r\n\
                 <data_chan_avail>0</data_chan_avail>\r\n\
                 <access_type>GPRS</access_type>\r\n\
                 <data_chan_speed>13.672</data_chan_speed>\r\n\
                 <voice_chan_avail>1</voice_chan_avail>\r\n\
                 <signal_strength>14</signal_strength>\r\n\
                 <con_mode>1</con_mode>\r\n\
                 </xs:schema>\r\n"
            )
        );
        let loc = payload_of(&first, TOPIC_LOCATION).unwrap();
        assert!(loc.contains("<location>$GPRMC,123456.000,A,5333.18600,N,00959.55000,E,"));

        // Before the next interval: nothing due.
        assert!(atb.tick(start + Duration::from_millis(200), utc()).0.is_empty());

        // Odd tick (500 ms): status before state, no location.
        let (second, _) = atb.tick(start + STATUS_INTERVAL, utc());
        assert_eq!(topics_of(&second), [TOPIC_TELCO_STATUS, TOPIC_STATE]);

        // Even tick (1000 ms): location again, then status before state.
        let (third, _) = atb.tick(start + STATUS_INTERVAL * 2, utc());
        assert_eq!(topics_of(&third), [TOPIC_LOCATION, TOPIC_TELCO_STATUS, TOPIC_STATE]);
    }

    #[test]
    fn jitter_stays_on_schedule_and_late_ticks_catch_up_without_bursting() {
        let mut atb = Telematics::new(Network::default(), Fix::PARKED);
        let start = Instant::now();
        assert_eq!(
            topics_of(&atb.tick(start, utc()).0),
            [TOPIC_LOCATION, TOPIC_TELCO_STATUS, TOPIC_STATE]
        );

        // 1.5× interval late (750 ms): publishes the odd tick and steps last_status to +500 ms so
        // the next even tick still fires on schedule at +1000 ms instead of drifting to +1250 ms.
        let t_jitter = start + Duration::from_millis(750);
        assert_eq!(topics_of(&atb.tick(t_jitter, utc()).0), [TOPIC_TELCO_STATUS, TOPIC_STATE]);
        assert!(atb.tick(start + Duration::from_millis(950), utc()).0.is_empty());
        assert_eq!(
            topics_of(&atb.tick(start + STATUS_INTERVAL * 2, utc()).0),
            [TOPIC_LOCATION, TOPIC_TELCO_STATUS, TOPIC_STATE]
        );

        // >= 2× interval late (+2200 ms, 1200 ms after +1000 ms): publishes once and clamps
        // last_status to `now` so it does not burst back-to-back catch-up ticks.
        let t_late = start + Duration::from_millis(2200);
        assert_eq!(topics_of(&atb.tick(t_late, utc()).0), [TOPIC_TELCO_STATUS, TOPIC_STATE]);
        assert!(atb.tick(t_late + Duration::from_millis(400), utc()).0.is_empty());
        assert_eq!(
            topics_of(&atb.tick(t_late + STATUS_INTERVAL, utc()).0),
            [TOPIC_LOCATION, TOPIC_TELCO_STATUS, TOPIC_STATE]
        );
    }

    #[test]
    fn invalid_fix_falls_back_to_parked() {
        let bad = Fix { latitude: f64::NAN, ..Fix::PARKED };
        let mut atb = Telematics::new(Network::default(), bad);
        let (first, _) = atb.tick(Instant::now(), utc());
        let loc = payload_of(&first, TOPIC_LOCATION).unwrap();
        assert!(loc.contains(",5333.18600,N,00959.55000,E,"), "{loc}");
    }

    #[test]
    fn the_head_unit_opens_and_closes_the_data_channel() {
        let mut atb = Telematics::new(Network::default(), Fix::PARKED);
        for (payload, open) in [(&b"1"[..], true), (&[0u8][..], false), (&[1u8][..], true)] {
            let (publications, event) = atb.message(TOPIC_CONNECTION_REQUEST, payload);
            assert_eq!(event, Some(Event::DataChannel { open }));
            assert!(atb.data_channel() == open);
            assert_eq!(topics_of(&publications), [TOPIC_TELCO_STATUS, TOPIC_STATE]);
            let status = payload_of(&publications, TOPIC_TELCO_STATUS).unwrap();
            assert!(status.contains(&format!("<data_chan_avail>{}<", u8::from(open))));
        }
        // Repeating a request changes nothing, and says nothing.
        assert_eq!(atb.message(TOPIC_CONNECTION_REQUEST, b"1"), (vec![], None));
        atb.message(TOPIC_CONNECTION_REQUEST, b"0");
        assert_eq!(atb.message(TOPIC_CONNECTION_REQUEST, b"0"), (vec![], None));
    }

    #[test]
    fn malformed_requests_neither_open_nor_close_the_channel() {
        let mut atb = Telematics::new(Network::default(), Fix::PARKED);
        for open in [false, true] {
            atb.message(TOPIC_CONNECTION_REQUEST, &[u8::from(open)]);
            for payload in [&b""[..], b"10", b"0\0", &[1, 0], &[0, 1], &[2], &[255]] {
                let (answer, event) = atb.message(TOPIC_CONNECTION_REQUEST, payload);
                assert!(answer.is_empty());
                assert!(matches!(event, Some(Event::Unknown { .. })));
                assert_eq!(atb.data_channel(), open);
            }
        }
    }

    #[test]
    fn the_gate_and_advertised_availability_both_require_registration() {
        let mut atb =
            Telematics::new(Network { registered: false, ..Network::default() }, Fix::PARKED);
        assert_eq!(atb.message(TOPIC_CONNECTION_REQUEST, b"1"), (vec![], None));
        for registered in [false, true, false] {
            atb.network.registered = registered;
            assert_eq!(atb.data_channel(), registered);
            let status = payload_of(&atb.status(), TOPIC_TELCO_STATUS).unwrap();
            let bit = u8::from(registered);
            assert!(status.contains(&format!("<registration>{bit}<")));
            assert!(status.contains(&format!("<data_chan_avail>{bit}<")));
            assert!(status.contains(&format!("<voice_chan_avail>{bit}<")));
        }
    }

    /// Holds `button` for [`HOLD_TO_CALL`] starting at `down_at` and returns the publications and
    /// events emitted when the call begins live while held.
    fn hold_to_start(
        atb: &mut Telematics,
        button: Button,
        down_at: Instant,
    ) -> (Vec<Publication>, Vec<Event>) {
        assert_eq!(atb.button(button, true, down_at), (vec![], None));
        let result = atb.tick(down_at + HOLD_TO_CALL, utc());
        atb.button(button, false, down_at + HOLD_TO_CALL);
        result
    }

    #[test]
    fn overhead_button_requires_hold_to_call_and_short_tap_cancels_active_call() {
        let mut atb = Telematics::new(Network::default(), Fix::PARKED);
        let t0 = Instant::now();

        // Short release at HOLD_TO_CALL - 1 ms cancels without starting a call.
        assert_eq!(atb.button(Button::Sos, true, t0), (vec![], None));
        assert!(atb.is_button_held());
        let (_, events) = atb.tick(t0 + HOLD_TO_CALL - Duration::from_millis(1), utc());
        assert!(events.is_empty());
        assert_eq!(atb.call(), None);
        assert_eq!(
            atb.button(Button::Sos, false, t0 + HOLD_TO_CALL - Duration::from_millis(1)),
            (vec![], None)
        );
        assert!(!atb.is_button_held());
        assert!(atb.tick(t0 + HOLD_TO_CALL * 2, utc()).1.is_empty());

        // Holding to exact HOLD_TO_CALL starts the call live while still held.
        let t1 = t0 + Duration::from_secs(5);
        assert_eq!(atb.button(Button::Sos, true, t1), (vec![], None));
        let (_, events) = atb.tick(t1 + HOLD_TO_CALL - Duration::from_millis(1), utc());
        assert!(events.is_empty());
        let (_, events) = atb.tick(t1 + HOLD_TO_CALL, utc());
        assert_eq!(events, [Event::CallStarted(Button::Sos)]);
        assert_eq!(atb.call(), Some(Button::Sos));
        assert!(!atb.is_button_held());
        // Releasing the same button after the call started does not end it.
        assert_eq!(
            atb.button(Button::Sos, false, t1 + HOLD_TO_CALL + Duration::from_millis(50)),
            (vec![], None)
        );
        assert_eq!(atb.call(), Some(Button::Sos));
        // A brief tap while active ends the call immediately.
        let (_, event) = atb.button(Button::Sos, true, t1 + Duration::from_secs(3));
        assert_eq!(event, Some(Event::CallEnded(Button::Sos)));
        assert_eq!(atb.call(), None);

        // Release at HOLD_TO_CALL without an intervening tick still starts the call cleanly.
        let t2 = t1 + Duration::from_secs(10);
        assert_eq!(atb.button(Button::Assistance, true, t2), (vec![], None));
        // Pressing the other button while Assistance is held does not overwrite Assistance.
        assert_eq!(atb.button(Button::Sos, true, t2 + Duration::from_millis(500)), (vec![], None));
        let (pubs, event) = atb.button(Button::Assistance, false, t2 + HOLD_TO_CALL);
        assert_eq!(event, Some(Event::CallStarted(Button::Assistance)));
        assert_eq!(topics_of(&pubs), [TOPIC_HMI_REQUEST, TOPIC_TELCO_STATUS, TOPIC_STATE]);
        assert_eq!(atb.call(), Some(Button::Assistance));

        // Live start during a status-due tick does not duplicate status/state in the same tick.
        let t3 = t2 + Duration::from_secs(10);
        atb.button(Button::Assistance, true, t3);
        atb.button(Button::Assistance, false, t3);
        atb.tick(t3, utc());
        atb.button(Button::Sos, true, t3);
        let (pubs, events) = atb.tick(t3 + HOLD_TO_CALL, utc());
        assert_eq!(events, [Event::CallStarted(Button::Sos)]);
        assert_eq!(topics_of(&pubs), [TOPIC_HMI_REQUEST, TOPIC_TELCO_STATUS, TOPIC_STATE]);
    }

    #[test]
    fn cancel_hold_aborts_pending_hold_without_starting_call() {
        let mut atb = Telematics::new(Network::default(), Fix::PARKED);
        let t0 = Instant::now();
        assert_eq!(atb.button(Button::Sos, true, t0), (vec![], None));
        assert!(atb.is_button_held());
        atb.cancel_hold();
        assert!(!atb.is_button_held());
        // Neither ticking past HOLD_TO_CALL nor a late release starts a call.
        assert!(atb.tick(t0 + HOLD_TO_CALL, utc()).1.is_empty());
        assert_eq!(
            atb.button(Button::Sos, false, t0 + HOLD_TO_CALL + Duration::from_secs(1)),
            (vec![], None)
        );
        assert_eq!(atb.call(), None);
    }

    #[test]
    fn a_call_makes_the_box_busy_and_shows_its_progress() {
        let mut atb = Telematics::new(Network::default(), Fix::PARKED);
        atb.message(TOPIC_CONNECTION_REQUEST, b"1");
        let down_at = Instant::now();
        let (publications, events) = hold_to_start(&mut atb, Button::Sos, down_at);
        let start = down_at + HOLD_TO_CALL;
        assert_eq!(events, [Event::CallStarted(Button::Sos)]);
        assert_eq!(payload_of(&publications, TOPIC_STATE).as_deref(), Some("1"));
        assert!(
            payload_of(&publications, TOPIC_TELCO_STATUS).unwrap().contains("<voice_chan_avail>0<")
        );
        let popup = payload_of(&publications, TOPIC_HMI_REQUEST).unwrap();
        assert!(popup.starts_with("<?xml version=\"1.0\""));
        assert!(popup.contains("<Type>Alert</Type><Id>1</Id><Order>New</Order>"));
        assert!(popup.contains("<ATBev_1000_Label_NatureOfCall>Emergency call<"));
        assert!(!atb.data_channel(), "busy with the call");

        // The other button does nothing during the call.
        assert_eq!(atb.button(Button::Assistance, true, start), (vec![], None));

        let (publications, events) = atb.tick(start + CONNECT_DELAY, utc());
        assert_eq!(events, vec![Event::CallConnected(Button::Sos)]);
        let update = payload_of(&publications, TOPIC_HMI_REQUEST).unwrap();
        assert!(update.contains("<Order>Update</Order>") && update.contains("Call established"));

        let (publications, event) = atb.button(Button::Sos, true, start + CONNECT_DELAY);
        assert_eq!(event, Some(Event::CallEnded(Button::Sos)));
        assert!(payload_of(&publications, TOPIC_HMI_REQUEST).unwrap().contains("<Order>Delete<"));
        assert_eq!(payload_of(&publications, TOPIC_STATE).as_deref(), Some("0"));
        assert!(atb.data_channel());
    }

    #[test]
    fn a_call_ends_by_itself_and_popup_ids_stay_in_range() {
        let mut atb = Telematics::new(Network::default(), Fix::PARKED);
        let mut t = Instant::now();
        for _ in 0..100 {
            hold_to_start(&mut atb, Button::Assistance, t);
            t += HOLD_TO_CALL;
            atb.button(Button::Assistance, true, t);
            atb.button(Button::Assistance, false, t);
        }
        assert_eq!(atb.next_popup, 1);
        hold_to_start(&mut atb, Button::Assistance, t);
        let start = t + HOLD_TO_CALL;
        atb.tick(start + CONNECT_DELAY, utc());
        let (_, events) = atb.tick(start + CALL_DURATION, utc());
        assert_eq!(events, vec![Event::CallEnded(Button::Assistance)]);
        assert_eq!(atb.call(), None);
    }

    #[test]
    fn a_tick_after_both_deadlines_ends_the_call_without_replaying_it() {
        let mut atb = Telematics::new(Network::default(), Fix::PARKED);
        let down_at = Instant::now();
        atb.message(TOPIC_CONNECTION_REQUEST, b"1");
        atb.button(Button::Sos, true, down_at);
        let start = down_at + HOLD_TO_CALL;
        assert_eq!(atb.advance_calls(start), [Event::CallStarted(Button::Sos)]);
        atb.button(Button::Sos, false, start);
        let (messages, events) = atb.tick(start + CALL_DURATION, utc());
        assert_eq!(events, [Event::CallEnded(Button::Sos)]);
        assert!(payload_of(&messages, TOPIC_HMI_REQUEST).unwrap().contains("<Order>Delete<"));
        assert_eq!(topics_of(&messages), [TOPIC_HMI_REQUEST, TOPIC_TELCO_STATUS, TOPIC_STATE]);
        // Ending the call did not increment status_ticks, so the next periodic tick still carries
        // `atb/location` (even parity preserved).
        let (next, _) = atb.tick(start + CALL_DURATION + STATUS_INTERVAL, utc());
        assert_eq!(topics_of(&next), [TOPIC_LOCATION, TOPIC_TELCO_STATUS, TOPIC_STATE]);
        assert!(atb.data_channel());
        assert!(atb.connected(start + CALL_DURATION + STATUS_INTERVAL).0.is_empty());
        let (messages, _) = atb.tick(start + CALL_DURATION + STATUS_INTERVAL, utc());
        assert_eq!(payload_of(&messages, TOPIC_STATE).as_deref(), Some("0"));
    }

    #[test]
    fn reconnect_clears_an_alert_that_expired_while_the_broker_was_away() {
        let mut atb = Telematics::new(Network::default(), Fix::PARKED);
        let down_at = Instant::now();
        atb.connected(down_at);
        hold_to_start(&mut atb, Button::Sos, down_at);
        let start = down_at + HOLD_TO_CALL;
        atb.disconnected();
        let (messages, events) = atb.connected(start + CALL_DURATION);
        assert_eq!(events, [Event::CallEnded(Button::Sos)]);
        assert_eq!(messages.len(), 1);
        let alert = payload_of(&messages, TOPIC_HMI_REQUEST).unwrap();
        assert!(alert.contains("<Id>1</Id><Order>Delete</Order>"));
        atb.disconnected();
        assert!(atb.connected(start + CALL_DURATION).0.is_empty());
    }

    #[test]
    fn reconnect_replaces_the_old_alert_when_the_call_changed_offline() {
        let mut atb = Telematics::new(Network::default(), Fix::PARKED);
        let t0 = Instant::now();
        atb.connected(t0);
        hold_to_start(&mut atb, Button::Sos, t0);
        let t1 = t0 + HOLD_TO_CALL;
        atb.disconnected();
        atb.button(Button::Sos, true, t1);
        atb.button(Button::Sos, false, t1);
        atb.button(Button::Assistance, true, t1);
        let t2 = t1 + HOLD_TO_CALL;
        assert_eq!(atb.advance_calls(t2), [Event::CallStarted(Button::Assistance)]);
        atb.button(Button::Assistance, false, t2);
        let (alerts, _) = atb.connected(t2);
        assert_eq!(alerts.len(), 2);
        assert!(String::from_utf8_lossy(&alerts[0].payload).contains("<Id>1</Id><Order>Delete<"));
        assert!(String::from_utf8_lossy(&alerts[1].payload).contains("<Id>2</Id><Order>New<"));
    }

    #[test]
    fn a_reconnected_box_shows_its_call_again() {
        let mut atb = Telematics::new(Network::default(), Fix::PARKED);
        let down_at = Instant::now();
        assert!(atb.connected(down_at).0.is_empty(), "no call, nothing to show");
        hold_to_start(&mut atb, Button::Sos, down_at);
        let start = down_at + HOLD_TO_CALL;
        atb.disconnected();
        let (shown, events) = atb.connected(start + CONNECT_DELAY);
        assert_eq!(events, [Event::CallConnected(Button::Sos)]);
        assert_eq!(shown.len(), 1);
        let popup = payload_of(&shown, TOPIC_HMI_REQUEST).unwrap();
        assert!(popup.contains("<Order>New</Order>") && popup.contains("Call established"));
        assert_eq!(
            topics_of(&atb.tick(start + CONNECT_DELAY, utc()).0),
            [TOPIC_LOCATION, TOPIC_TELCO_STATUS, TOPIC_STATE],
            "and location plus status at once"
        );
    }

    #[test]
    fn reads_the_head_units_popup_answers() {
        let mut atb = Telematics::new(Network::default(), Fix::PARKED);
        let ack = b"<?xml version=\"1.0\"?><HmiResponse><Type>Alert</Type><Id>3</Id>\
                    <PopupStatus>DISPLAYED</PopupStatus></HmiResponse>";
        assert_eq!(
            atb.message(TOPIC_HMI_ACK, ack).1,
            Some(Event::PopupAcknowledged { id: 3, status: "DISPLAYED".into() })
        );
        assert_eq!(
            atb.message("btel/other", b"").1,
            Some(Event::Unknown { topic: "btel/other".into() })
        );
    }
}
