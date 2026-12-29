//! What the head unit tells the iPhone of itself, as it has to be for an iPhone that is the USB
//! device.
//!
//! The unit expects the iPhone to be the USB host. So the interface of its USB host transport whose
//! network CarPlay is to use is one of its own gadget. It has to be the iPhone's.
//!
//! Nothing else is changed. In particular, the messages by which a car can ask an iPhone to start
//! CarPlay (`CarPlayAvailability` and `CarPlayStartSession`) aren't declared, as the unit doesn't know
//! them: an iPhone that finds them declared waits to be asked, and one that is asked wants a pairing
//! this unit doesn't have.

use super::message::{Message, parameter, parameters};

pub const IDENTIFICATION_INFORMATION: u16 = 0x1d01;
pub const IDENTIFICATION_ACCEPTED: u16 = 0x1d02;
pub const IDENTIFICATION_REJECTED: u16 = 0x1d03;
pub const USB_HOST_TRANSPORT: u16 = 16;
/// The parameter within the transport's with the interface's number.
pub const CARPLAY_INTERFACE: u16 = 3;

/// The unit's identification for the iPhone, whose control interface of the network for CarPlay is
/// `interface`. One that can't be read passes unchanged.
pub fn translate(message: Message, interface: u8) -> Message {
    rewrite(&message, interface).unwrap_or_else(|| {
        log::warn!("iPhone: the head unit's identification can't be read");
        message
    })
}

fn rewrite(message: &Message, interface: u8) -> Option<Message> {
    let mut rewritten = Vec::new();
    for (identifier, data) in message.parameters()? {
        let data = match identifier {
            USB_HOST_TRANSPORT => transport(data, interface)?,
            _ => data.to_vec(),
        };
        rewritten.extend(parameter(identifier, &data));
    }
    Some(Message::new(IDENTIFICATION_INFORMATION, &rewritten))
}

/// The USB host transport with the iPhone's interface.
fn transport(transport: &[u8], interface: u8) -> Option<Vec<u8>> {
    let mut rewritten = Vec::new();
    for (identifier, data) in parameters(transport)? {
        let data = match data {
            [unit] if identifier == CARPLAY_INTERFACE => {
                log::info!(
                    "iPhone: CarPlay's USB interface is {interface}, where the head unit says {unit}"
                );
                &[interface]
            }
            _ => data,
        };
        rewritten.extend(parameter(identifier, data));
    }
    Some(rewritten)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::sim::iap2::identification;

    const UNIT: u8 = 1;
    const IPHONE: u8 = 3;

    #[test]
    fn only_the_interface_is_changed() {
        let translated = translate(identification(UNIT), IPHONE);
        assert_eq!(translated, identification(IPHONE));
    }

    #[test]
    fn what_cant_be_read_passes_unchanged() {
        let transport = |data: &[u8]| {
            Message::new(IDENTIFICATION_INFORMATION, &parameter(USB_HOST_TRANSPORT, data))
        };
        let longer = transport(&parameter(CARPLAY_INTERFACE, &[0, UNIT]));
        let elsewhere = Message::new(
            IDENTIFICATION_INFORMATION,
            &parameter(15, &parameter(CARPLAY_INTERFACE, &[UNIT])),
        );
        let broken = Message::new(IDENTIFICATION_INFORMATION, &[0; 9]);
        for message in [longer, elsewhere, transport(&[0, 9, 0, 3, UNIT]), broken] {
            assert_eq!(translate(message.clone(), IPHONE), message);
        }
    }
}
