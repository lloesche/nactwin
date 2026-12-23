//! The vendor requests by which a car and an iPhone agree on CarPlay over USB.

use nac_link::usbredir::Setup;

const APPLE: u16 = 0x05ac;

/// `bRequest` of the request to become the USB host.
pub const ROLE_SWITCH: u8 = 0x51;
/// The request for the configurations of a phone in a car (mode 4), with which the iPhone leaves
/// the bus and comes back; one byte comes back.
pub const CARPLAY_MODE: Setup =
    Setup { request_type: 0xc0, request: 0x52, value: 0, index: 4, length: 1 };
/// `bRequest` of the question what the iPhone can do in a car.
pub const CAPABILITIES: u8 = 0x53;

/// The bits of a request's type that say who defines it, and their value for the vendor.
const DEFINED_BY: u8 = 0x60;
const VENDOR: u8 = 0x40;

/// Whether `setup`, a control request to a device of `vendor`, asks an iPhone to become the USB
/// host.
pub fn is_role_switch(vendor: u16, setup: &Setup) -> bool {
    vendor == APPLE && setup.request_type == 0x40 && setup.request == ROLE_SWITCH
}

/// Whether `setup`, a control request to a device of `vendor`, may have an iPhone change its
/// configurations: [`CARPLAY_MODE`], or the same request for another mode or in another form.
pub fn changes_configurations(vendor: u16, setup: &Setup) -> bool {
    vendor == APPLE
        && setup.request_type & DEFINED_BY == VENDOR
        && setup.request == CARPLAY_MODE.request
}

/// Whether `setup`, a control request to a device of `vendor`, asks an iPhone what it can do in a
/// car. One that doesn't answer has no CarPlay.
pub fn asks_for_carplay(vendor: u16, setup: &Setup) -> bool {
    vendor == APPLE && setup.request_type == 0xc0 && setup.request == CAPABILITIES
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_an_iphones_vendor_requests_are_about_carplay() {
        let switch =
            Setup { request_type: 0x40, request: ROLE_SWITCH, value: 1, index: 0, length: 0 };
        let question = Setup { request_type: 0xc0, request: CAPABILITIES, ..switch };
        let other_mode = Setup { request_type: 0x40, index: 3, length: 0, ..CARPLAY_MODE };
        let standard = Setup { request_type: 0x80, ..CARPLAY_MODE };
        let tests = [is_role_switch, changes_configurations, asks_for_carplay];
        for (setup, expected) in [
            (switch, [true, false, false]),
            (CARPLAY_MODE, [false, true, false]),
            (other_mode, [false, true, false]),
            (question, [false, false, true]),
            (standard, [false; 3]),
        ] {
            assert_eq!(tests.map(|test| test(0x05ac, &setup)), expected, "{setup:?}");
            assert_eq!(tests.map(|test| test(0x18d1, &setup)), [false; 3], "{setup:?}");
        }
    }
}
