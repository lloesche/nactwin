//! What the box tells the head unit over MQTT, and what it does with the head unit's requests:
//! its state, its mobile network, and the calls its overhead buttons start.
//!
//! The head unit runs the broker; its telematics box manager (`TelematicBoxManagerSvc`)
//! subscribes to the box's topics and publishes its own:
//!
//! | Topic | From | Payload |
//! |---|---|---|
//! | `atb/state` | box | decimal: 0 the box is available, anything else busy (in a call): the head unit's connection manager then leaves the box's data channel alone |
//! | `atb/telco/status` | box | the mobile network, as tagged values: `<registration>`, `<data_chan_avail>`, `<access_type>` (`GPRS`, `EDGE`, `UMTS`, `HSPA`, `HSPA_PLUS`), `<data_chan_speed>`, `<signal_strength>` |
//! | `atb/hmi_req` | box | a pop-up for the head unit's screen, an XML `HmiRequest` |
//! | `atb/btel_sms` | box | an SMS to show (not used here) |
//! | `btel/telco/con_req` | head unit | one byte, `1` or `0` (as a digit or a binary value, by box variant): open or close the data channel |
//! | `btel/hmi_ack` | head unit | the pop-up's fate, an XML `HmiResponse` |
//!
//! The manager counts the box as present once its messages keep coming, and as gone when they
//! stop: the box repeats its state and network status every [`STATUS_INTERVAL`].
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
use std::time::{Duration, Instant};

/// How often the box repeats its state and network status.
pub const STATUS_INTERVAL: Duration = Duration::from_secs(5);
/// How long a simulated call takes to connect.
pub const CONNECT_DELAY: Duration = Duration::from_secs(4);
/// How long a simulated call lasts unless its button ends it first.
pub const CALL_DURATION: Duration = Duration::from_secs(90);

/// The box's MQTT client id.
pub const CLIENT_ID: &str = "atb";
/// The head unit's topics, all below `btel/`.
pub const SUBSCRIPTION: &str = "btel/#";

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
    /// The data channel's speed in kbit/s.
    pub speed_kbps: u32,
    /// The signal strength in percent.
    pub signal_percent: u8,
}

impl Default for Network {
    /// A 3G box (the ATB2 has a UMTS modem) with good reception.
    fn default() -> Self {
        Self { registered: true, access_type: "HSPA", speed_kbps: 7200, signal_percent: 80 }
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
    data_channel: bool,
    call: Option<Call>,
    /// The head unit may still show this alert if the call ended during an outage.
    published_popup: Option<(u32, Button, bool)>,
    online: bool,
    last_status: Option<Instant>,
    /// The next pop-up id; the head unit accepts 1 to 100.
    next_popup: u32,
}

impl Telematics {
    pub fn new(network: Network) -> Self {
        Self {
            network,
            data_channel: false,
            call: None,
            published_popup: None,
            online: false,
            last_status: None,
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
        let (_, events) = self.tick(now);
        self.online = true;
        self.last_status = None;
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

    /// What to publish now: the periodic status when it is due, the call's progress.
    pub fn tick(&mut self, now: Instant) -> (Vec<Publication>, Vec<Event>) {
        let mut publications = Vec::new();
        let mut events = Vec::new();
        if let Some(mut call) = self.call {
            let elapsed = now.saturating_duration_since(call.started);
            if elapsed >= CALL_DURATION {
                let (delete, event) = self.end_call(call);
                publications.push(delete);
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
        if self
            .last_status
            .is_none_or(|last| now.saturating_duration_since(last) >= STATUS_INTERVAL)
        {
            publications.extend(self.status());
            self.last_status = Some(now);
        }
        (publications, events)
    }

    /// The state and network status, as published periodically; also at once after a change.
    pub fn status(&self) -> Vec<Publication> {
        let busy = u8::from(self.call.is_some());
        let network = &self.network;
        let mut status = String::new();
        let _ = write!(
            status,
            "<registration>{}</registration><data_chan_avail>{}</data_chan_avail>\
             <access_type>{}</access_type><data_chan_speed>{}</data_chan_speed>\
             <signal_strength>{}</signal_strength>",
            u8::from(network.registered),
            u8::from(self.data_channel()),
            network.access_type,
            network.speed_kbps,
            network.signal_percent,
        );
        vec![
            Publication { topic: TOPIC_STATE, payload: busy.to_string().into_bytes() },
            Publication { topic: TOPIC_TELCO_STATUS, payload: status.into_bytes() },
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

    /// A press of an overhead button: starts its call, or ends the call it started.
    pub fn press(&mut self, button: Button, now: Instant) -> (Vec<Publication>, Option<Event>) {
        match self.call {
            Some(call) if call.button == button => {
                let (delete, event) = self.end_call(call);
                let mut publications = vec![delete];
                publications.extend(self.status());
                self.last_status = Some(now);
                (publications, Some(event))
            }
            // One call at a time, as the box has one modem.
            Some(_) => (Vec::new(), None),
            None => {
                let popup_id = self.next_popup;
                self.next_popup = self.next_popup % 100 + 1;
                self.call = Some(Call { button, started: now, connected: false, popup: popup_id });
                if self.online {
                    self.published_popup = Some((popup_id, button, false));
                }
                let mut publications = vec![popup(popup_id, "New", button, false)];
                publications.extend(self.status());
                (publications, Some(Event::CallStarted(button)))
            }
        }
    }

    fn end_call(&mut self, call: Call) -> (Publication, Event) {
        self.call = None;
        self.last_status = None;
        if self.online {
            self.published_popup = None;
        }
        (popup(call.popup, "Delete", call.button, call.connected), Event::CallEnded(call.button))
    }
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
    use super::*;

    fn payload_of(publications: &[Publication], topic: &str) -> Option<String> {
        publications
            .iter()
            .find(|p| p.topic == topic)
            .map(|p| String::from_utf8(p.payload.clone()).unwrap())
    }

    #[test]
    fn repeats_its_status_every_interval() {
        let mut atb = Telematics::new(Network::default());
        let start = Instant::now();
        let (first, _) = atb.tick(start);
        assert_eq!(payload_of(&first, TOPIC_STATE).as_deref(), Some("0"));
        assert_eq!(
            payload_of(&first, TOPIC_TELCO_STATUS).as_deref(),
            Some(
                "<registration>1</registration><data_chan_avail>0</data_chan_avail>\
                 <access_type>HSPA</access_type><data_chan_speed>7200</data_chan_speed>\
                 <signal_strength>80</signal_strength>"
            )
        );
        assert!(atb.tick(start + Duration::from_secs(1)).0.is_empty());
        assert_eq!(atb.tick(start + STATUS_INTERVAL).0.len(), 2);
    }

    #[test]
    fn the_head_unit_opens_and_closes_the_data_channel() {
        let mut atb = Telematics::new(Network::default());
        for (payload, open) in [(&b"1"[..], true), (&[0u8][..], false), (&[1u8][..], true)] {
            let (publications, event) = atb.message(TOPIC_CONNECTION_REQUEST, payload);
            assert_eq!(event, Some(Event::DataChannel { open }));
            assert!(atb.data_channel() == open);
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
        let mut atb = Telematics::new(Network::default());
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
        let mut atb = Telematics::new(Network { registered: false, ..Network::default() });
        assert_eq!(atb.message(TOPIC_CONNECTION_REQUEST, b"1"), (vec![], None));
        for registered in [false, true, false] {
            atb.network.registered = registered;
            assert_eq!(atb.data_channel(), registered);
            let status = payload_of(&atb.status(), TOPIC_TELCO_STATUS).unwrap();
            let bit = u8::from(registered);
            assert!(status.contains(&format!("<registration>{bit}<")));
            assert!(status.contains(&format!("<data_chan_avail>{bit}<")));
        }
    }

    #[test]
    fn a_call_makes_the_box_busy_and_shows_its_progress() {
        let mut atb = Telematics::new(Network::default());
        atb.message(TOPIC_CONNECTION_REQUEST, b"1");
        let start = Instant::now();
        let (publications, event) = atb.press(Button::Sos, start);
        assert_eq!(event, Some(Event::CallStarted(Button::Sos)));
        assert_eq!(payload_of(&publications, TOPIC_STATE).as_deref(), Some("1"));
        let popup = payload_of(&publications, TOPIC_HMI_REQUEST).unwrap();
        assert!(popup.starts_with("<?xml version=\"1.0\""));
        assert!(popup.contains("<Type>Alert</Type><Id>1</Id><Order>New</Order>"));
        assert!(popup.contains("<ATBev_1000_Label_NatureOfCall>Emergency call<"));
        assert!(!atb.data_channel(), "busy with the call");

        // The other button does nothing during the call.
        assert_eq!(atb.press(Button::Assistance, start), (vec![], None));

        let (publications, events) = atb.tick(start + CONNECT_DELAY);
        assert_eq!(events, vec![Event::CallConnected(Button::Sos)]);
        let update = payload_of(&publications, TOPIC_HMI_REQUEST).unwrap();
        assert!(update.contains("<Order>Update</Order>") && update.contains("Call established"));

        let (publications, event) = atb.press(Button::Sos, start + CONNECT_DELAY);
        assert_eq!(event, Some(Event::CallEnded(Button::Sos)));
        assert!(payload_of(&publications, TOPIC_HMI_REQUEST).unwrap().contains("<Order>Delete<"));
        assert_eq!(payload_of(&publications, TOPIC_STATE).as_deref(), Some("0"));
        assert!(atb.data_channel());
    }

    #[test]
    fn a_call_ends_by_itself_and_popup_ids_stay_in_range() {
        let mut atb = Telematics::new(Network::default());
        let start = Instant::now();
        for _ in 0..100 {
            atb.press(Button::Assistance, start);
            atb.press(Button::Assistance, start);
        }
        assert_eq!(atb.next_popup, 1);
        atb.press(Button::Assistance, start);
        atb.tick(start + CONNECT_DELAY);
        let (_, events) = atb.tick(start + CALL_DURATION);
        assert_eq!(events, vec![Event::CallEnded(Button::Assistance)]);
        assert_eq!(atb.call(), None);
    }

    #[test]
    fn a_tick_after_both_deadlines_ends_the_call_without_replaying_it() {
        let mut atb = Telematics::new(Network::default());
        let start = Instant::now();
        atb.message(TOPIC_CONNECTION_REQUEST, b"1");
        atb.press(Button::Sos, start);
        let (messages, events) = atb.tick(start + CALL_DURATION);
        assert_eq!(events, [Event::CallEnded(Button::Sos)]);
        assert!(payload_of(&messages, TOPIC_HMI_REQUEST).unwrap().contains("<Order>Delete<"));
        assert_eq!(messages.len(), 3, "one deletion and one pair of status messages");
        assert!(atb.data_channel());
        assert!(atb.connected(start + CALL_DURATION).0.is_empty());
        let (messages, _) = atb.tick(start + CALL_DURATION);
        assert_eq!(payload_of(&messages, TOPIC_STATE).as_deref(), Some("0"));
    }

    #[test]
    fn reconnect_clears_an_alert_that_expired_while_the_broker_was_away() {
        let mut atb = Telematics::new(Network::default());
        let start = Instant::now();
        atb.connected(start);
        atb.press(Button::Sos, start);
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
        let mut atb = Telematics::new(Network::default());
        let start = Instant::now();
        atb.connected(start);
        atb.press(Button::Sos, start);
        atb.disconnected();
        atb.press(Button::Sos, start);
        atb.press(Button::Assistance, start);
        let (alerts, _) = atb.connected(start);
        assert_eq!(alerts.len(), 2);
        assert!(String::from_utf8_lossy(&alerts[0].payload).contains("<Id>1</Id><Order>Delete<"));
        assert!(String::from_utf8_lossy(&alerts[1].payload).contains("<Id>2</Id><Order>New<"));
    }

    #[test]
    fn a_reconnected_box_shows_its_call_again() {
        let mut atb = Telematics::new(Network::default());
        let start = Instant::now();
        assert!(atb.connected(start).0.is_empty(), "no call, nothing to show");
        atb.press(Button::Sos, start);
        atb.disconnected();
        let (shown, events) = atb.connected(start + CONNECT_DELAY);
        assert_eq!(events, [Event::CallConnected(Button::Sos)]);
        assert_eq!(shown.len(), 1);
        let popup = payload_of(&shown, TOPIC_HMI_REQUEST).unwrap();
        assert!(popup.contains("<Order>New</Order>") && popup.contains("Call established"));
        assert_eq!(atb.tick(start + CONNECT_DELAY).0.len(), 2, "and the status at once");
    }

    #[test]
    fn reads_the_head_units_popup_answers() {
        let mut atb = Telematics::new(Network::default());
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
