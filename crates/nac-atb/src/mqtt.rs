//! The MQTT client side the box needs, version 3.1 (`MQIsdp`), the one the head unit's broker
//! speaks (mosquitto 1.2): connect, subscribe, publish and receive at QoS 0, keep-alive.

/// A packet from the broker.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Incoming {
    /// The broker's answer to `CONNECT`: 0 is accepted.
    ConnAck {
        code: u8,
    },
    SubAck,
    Publish {
        topic: String,
        payload: Vec<u8>,
    },
    PingResp,
    /// A packet the client doesn't use, by its type.
    Other(u8),
}

/// Upper bound on one incoming MQTT packet (header + payload), keeping host buffers bounded
/// against a misbehaving broker.
pub const MAX_PACKET_SIZE: usize = 64 * 1024;

/// A packet the client can't read: the connection can't go on.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum MalformedPacket {
    #[error("MQTT remaining length doesn't end")]
    Length,
    #[error("MQTT packet exceeds {MAX_PACKET_SIZE} bytes")]
    TooLarge,
    #[error("MQTT packet of type {0} is truncated")]
    Truncated(u8),
}

/// `CONNECT` with a clean session, for `client_id`.
pub fn connect(client_id: &str, keep_alive_s: u16) -> Vec<u8> {
    let mut body = string(b"MQIsdp");
    body.push(3); // protocol version 3.1
    body.push(0x02); // clean session, no will, no credentials
    body.extend(keep_alive_s.to_be_bytes());
    body.extend(string(client_id.as_bytes()));
    packet(0x10, &body)
}

/// `SUBSCRIBE` to `filter` at QoS 0.
pub fn subscribe(packet_id: u16, filter: &str) -> Vec<u8> {
    let mut body = packet_id.to_be_bytes().to_vec();
    body.extend(string(filter.as_bytes()));
    body.push(0);
    packet(0x82, &body)
}

/// `PUBLISH` at QoS 0, not retained.
pub fn publish(topic: &str, payload: &[u8]) -> Vec<u8> {
    let mut body = string(topic.as_bytes());
    body.extend_from_slice(payload);
    packet(0x30, &body)
}

pub fn ping() -> Vec<u8> {
    vec![0xc0, 0]
}

pub fn disconnect() -> Vec<u8> {
    vec![0xe0, 0]
}

fn string(bytes: &[u8]) -> Vec<u8> {
    let mut out = (bytes.len() as u16).to_be_bytes().to_vec();
    out.extend_from_slice(bytes);
    out
}

fn packet(header: u8, body: &[u8]) -> Vec<u8> {
    let mut out = vec![header];
    let mut length = body.len();
    loop {
        let mut byte = (length % 128) as u8;
        length /= 128;
        if length > 0 {
            byte |= 0x80;
        }
        out.push(byte);
        if length == 0 {
            break;
        }
    }
    out.extend_from_slice(body);
    out
}

/// Takes the first complete packet off the front of `buffer`: `None` until one is there.
pub fn decode(buffer: &mut Vec<u8>) -> Result<Option<Incoming>, MalformedPacket> {
    let mut length = 0usize;
    let mut at = 1;
    loop {
        let Some(&byte) = buffer.get(at) else { return Ok(None) };
        length |= usize::from(byte & 0x7f) << (7 * (at - 1));
        at += 1;
        if byte & 0x80 == 0 {
            break;
        }
        if at > 4 {
            return Err(MalformedPacket::Length);
        }
    }
    if at.saturating_add(length) > MAX_PACKET_SIZE {
        return Err(MalformedPacket::TooLarge);
    }
    if buffer.len() < at + length {
        return Ok(None);
    }
    let header = buffer[0];
    let body: Vec<u8> = buffer.drain(..at + length).skip(at).collect();
    let kind = header >> 4;
    let truncated = MalformedPacket::Truncated(kind);
    Ok(Some(match kind {
        2 => Incoming::ConnAck { code: *body.get(1).ok_or(truncated)? },
        9 => Incoming::SubAck,
        3 => {
            let topic_length = usize::from(u16::from_be_bytes([
                *body.first().ok_or(truncated.clone())?,
                *body.get(1).ok_or(truncated.clone())?,
            ]));
            let qos = (header >> 1) & 0x03;
            // QoS 1 and 2 carry a packet id after the topic.
            let payload_at = 2 + topic_length + if qos > 0 { 2 } else { 0 };
            if body.len() < payload_at {
                return Err(truncated);
            }
            Incoming::Publish {
                topic: String::from_utf8_lossy(&body[2..2 + topic_length]).into_owned(),
                payload: body[payload_at..].to_vec(),
            }
        }
        13 => Incoming::PingResp,
        other => Incoming::Other(other),
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn connect_names_the_3_1_protocol() {
        let bytes = connect("atb", 60);
        assert_eq!(bytes[0], 0x10);
        assert_eq!(usize::from(bytes[1]), bytes.len() - 2);
        assert_eq!(&bytes[2..10], b"\0\x06MQIsdp");
        assert_eq!(&bytes[10..14], &[3, 0x02, 0, 60]);
        assert_eq!(&bytes[14..], b"\0\x03atb");
    }

    #[test]
    fn long_packets_use_a_multi_byte_length() {
        let bytes = publish("atb/hmi_req", &[b'x'; 300]);
        assert_eq!(bytes[1..3], [0xb9, 0x02]); // 13 + 300 = 313
        let mut buffer = bytes;
        let decoded = decode(&mut buffer).unwrap().unwrap();
        assert_eq!(
            decoded,
            Incoming::Publish { topic: "atb/hmi_req".into(), payload: vec![b'x'; 300] }
        );
    }

    #[test]
    fn decodes_the_brokers_packets_once_complete() {
        let mut buffer = vec![0x20, 0x02, 0x00];
        assert_eq!(decode(&mut buffer), Ok(None));
        buffer.push(0x00);
        buffer.extend([0x90, 0x03, 0, 1, 0]);
        buffer.extend([0xd0, 0x00]);
        assert_eq!(decode(&mut buffer), Ok(Some(Incoming::ConnAck { code: 0 })));
        assert_eq!(decode(&mut buffer), Ok(Some(Incoming::SubAck)));
        assert_eq!(decode(&mut buffer), Ok(Some(Incoming::PingResp)));
        assert!(buffer.is_empty());
    }

    #[test]
    fn publish_with_qos_skips_the_packet_id() {
        let mut buffer = vec![0x32, 0x09, 0, 4, b'b', b't', b'e', b'l', 0, 7, b'1'];
        assert_eq!(
            decode(&mut buffer),
            Ok(Some(Incoming::Publish { topic: "btel".into(), payload: vec![b'1'] }))
        );
    }

    #[test]
    fn refuses_endless_lengths_oversized_headers_and_truncated_packets() {
        assert_eq!(
            decode(&mut vec![0x30, 0xff, 0xff, 0xff, 0xff, 0x01]),
            Err(MalformedPacket::Length)
        );
        // Header declaring ~131 KiB remaining length is rejected immediately without buffering body.
        assert_eq!(decode(&mut vec![0x30, 0xff, 0xff, 0x07]), Err(MalformedPacket::TooLarge));
        assert_eq!(decode(&mut vec![0x30, 0x01, 0x00]), Err(MalformedPacket::Truncated(3)));
    }

    #[test]
    fn subscribe_asks_for_qos_0() {
        assert_eq!(
            subscribe(1, "btel/#"),
            [0x82, 0x0b, 0, 1, 0, 6, b'b', b't', b'e', b'l', b'/', b'#', 0]
        );
    }
}
