//! The firmware's CRC16 (`libssw-crc16`'s `CRC16Calculate`): polynomial 0x1021, most
//! significant bit first, initial value 0, no final XOR (CRC-16/XMODEM).

const POLY: u16 = 0x1021;

/// The checksum of `data`.
pub fn crc16(data: &[u8]) -> u16 {
    data.iter().fold(0, |crc, &byte| {
        (0..8).fold(crc ^ (u16::from(byte) << 8), |crc, _| {
            if crc & 0x8000 != 0 { (crc << 1) ^ POLY } else { crc << 1 }
        })
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn matches_the_check_value() {
        // The catalogue's check value of CRC-16/XMODEM, and what the firmware's table gives.
        assert_eq!(crc16(b"123456789"), 0x31c3);
        assert_eq!(crc16(b""), 0);
    }
}
