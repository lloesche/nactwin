//! The server's end of a USB/IP conversation: a request to import a device, then the client's
//! commands and the replies to them.
//!
//! Errors of kind `InvalidData` are a client that breaks the protocol.

use std::io::{self, Read};

use super::{
    CmdSubmit, CmdUnlink, Direction, ImportedDevice, MAX_TRANSFER_DATA, OP_REP_IMPORT,
    OP_REQ_IMPORT, URB_HEADER_LEN, USBIP_CMD_SUBMIT, USBIP_CMD_UNLINK, USBIP_DEVICE_LEN,
    USBIP_RET_SUBMIT, USBIP_RET_UNLINK, USBIP_VERSION, c_string, encode_speed, u16_be, u32_be,
};

/// What a client asks for once it has a device.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Command {
    Submit(CmdSubmit),
    Unlink(CmdUnlink),
}

fn invalid(what: &str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, what)
}

/// Reads the request to import a device: its bus id.
pub fn read_import(reader: &mut impl Read) -> io::Result<String> {
    let mut request = [0; 40];
    reader.read_exact(&mut request)?;
    if u16_be(&request, 0) != USBIP_VERSION || u16_be(&request, 2) != OP_REQ_IMPORT {
        return Err(invalid("not a request to import a device"));
    }
    Ok(c_string(&request[8..]))
}

fn import_reply(status: u32) -> Vec<u8> {
    let mut reply = [USBIP_VERSION.to_be_bytes(), OP_REP_IMPORT.to_be_bytes()].concat();
    reply.extend(status.to_be_bytes());
    reply
}

/// The reply that refuses an import, with a status such as [`super::NO_DEVICE`].
pub fn encode_refusal(status: u32) -> Vec<u8> {
    import_reply(status)
}

/// The reply that hands over `device`.
pub fn encode_import(device: &ImportedDevice) -> Vec<u8> {
    let mut body = [0; USBIP_DEVICE_LEN];
    let id = device.bus_id.as_bytes();
    let length = id.len().min(31);
    body[256..256 + length].copy_from_slice(&id[..length]);
    body[288..292].copy_from_slice(&device.busnum.to_be_bytes());
    body[292..296].copy_from_slice(&device.devnum.to_be_bytes());
    body[296..300].copy_from_slice(&encode_speed(device.speed).to_be_bytes());
    body[300..302].copy_from_slice(&device.vendor_id.to_be_bytes());
    body[302..304].copy_from_slice(&device.product_id.to_be_bytes());
    body[304..306].copy_from_slice(&device.device_version.to_be_bytes());
    body[306..311].copy_from_slice(&[
        device.class,
        device.subclass,
        device.protocol,
        device.configuration,
        device.num_configurations,
    ]);
    let mut reply = import_reply(0);
    reply.extend(body);
    reply
}

/// Reads the next command, whole.
pub fn read_command(reader: &mut impl Read) -> io::Result<Command> {
    let mut header = [0; URB_HEADER_LEN];
    reader.read_exact(&mut header)?;
    let (seqnum, devid) = (u32_be(&header, 4), u32_be(&header, 8));
    match u32_be(&header, 0) {
        USBIP_CMD_SUBMIT => {
            let is_in = u32_be(&header, 12) == Direction::In as u32;
            let length = u32_be(&header, 24);
            if length > MAX_TRANSFER_DATA {
                return Err(invalid("a transfer that is too long"));
            }
            let mut data = vec![0; if is_in { 0 } else { length as usize }];
            reader.read_exact(&mut data)?;
            let mut setup = [0; 8];
            setup.copy_from_slice(&header[40..48]);
            Ok(Command::Submit(CmdSubmit {
                seqnum,
                devid,
                direction: if is_in { Direction::In } else { Direction::Out },
                endpoint: (u32_be(&header, 16) & 0x0f) as u8,
                transfer_flags: u32_be(&header, 20),
                transfer_buffer_length: length,
                interval: u32_be(&header, 36) as i32,
                setup,
                data,
            }))
        }
        USBIP_CMD_UNLINK => {
            Ok(Command::Unlink(CmdUnlink { seqnum, devid, unlink_seqnum: u32_be(&header, 20) }))
        }
        _ => Err(invalid("an unknown command")),
    }
}

/// The reply to a submission: `length` bytes were transferred, which `data` has if the device sent
/// them.
pub fn encode_ret_submit(seqnum: u32, status: i32, length: usize, data: &[u8]) -> Vec<u8> {
    let mut reply = urb_reply(USBIP_RET_SUBMIT, seqnum, status).to_vec();
    reply[24..28].copy_from_slice(&(length as u32).to_be_bytes());
    reply.extend_from_slice(data);
    reply
}

/// The reply to an unlink; status 0 says that there was nothing left to cancel.
pub fn encode_ret_unlink(seqnum: u32, status: i32) -> [u8; URB_HEADER_LEN] {
    urb_reply(USBIP_RET_UNLINK, seqnum, status)
}

fn urb_reply(command: u32, seqnum: u32, status: i32) -> [u8; URB_HEADER_LEN] {
    let mut reply = [0; URB_HEADER_LEN];
    reply[..4].copy_from_slice(&command.to_be_bytes());
    reply[4..8].copy_from_slice(&seqnum.to_be_bytes());
    reply[20..24].copy_from_slice(&status.to_be_bytes());
    reply
}

#[cfg(test)]
mod tests {
    use super::super::{
        UsbIpReply, check_op_rep_import_header, decode_imported_device, encode_cmd_submit,
        encode_cmd_unlink, encode_op_req_import, read_reply,
    };
    use super::*;
    use crate::usbredir::Speed;

    #[test]
    fn the_client_understands_the_server_and_the_server_the_client() {
        let request = encode_op_req_import("2-4").unwrap();
        assert_eq!(read_import(&mut &request[..]).unwrap(), "2-4");
        let device = ImportedDevice {
            bus_id: "2-4".into(),
            busnum: 2,
            devnum: 7,
            speed: Speed::High,
            vendor_id: 0x1209,
            product_id: 1,
            device_version: 0x0100,
            class: 1,
            subclass: 2,
            protocol: 3,
            configuration: 4,
            num_configurations: 6,
        };
        let reply = encode_import(&device);
        assert_eq!(check_op_rep_import_header(reply[..8].try_into().unwrap()), Ok(()));
        assert_eq!(decode_imported_device(&reply[8..]).unwrap(), device);

        let mut submit = CmdSubmit {
            seqnum: 42,
            devid: device.devid(),
            direction: Direction::Out,
            endpoint: 2,
            transfer_flags: 0,
            transfer_buffer_length: 3,
            interval: 5,
            setup: [1, 2, 3, 4, 5, 6, 7, 8],
            data: vec![1, 2, 3],
        };
        let unlink = CmdUnlink { seqnum: 44, devid: device.devid(), unlink_seqnum: 42 };
        let mut stream = encode_cmd_submit(&submit).unwrap();
        (submit.seqnum, submit.direction, submit.data) = (43, Direction::In, Vec::new());
        stream.extend(encode_cmd_submit(&submit).unwrap());
        stream.extend(encode_cmd_unlink(&unlink));
        let mut stream = &stream[..];
        let Command::Submit(first) = read_command(&mut stream).unwrap() else { panic!() };
        assert_eq!((first.seqnum, first.data), (42, vec![1, 2, 3]));
        assert_eq!(read_command(&mut stream).unwrap(), Command::Submit(submit));
        assert_eq!(read_command(&mut stream).unwrap(), Command::Unlink(unlink));

        let mut replies = encode_ret_submit(43, 0, 2, b"ab");
        replies.extend(encode_ret_unlink(44, -104));
        let mut replies = &replies[..];
        let answer =
            UsbIpReply::Submit { seqnum: 43, status: 0, actual_length: 2, data: b"ab".to_vec() };
        assert_eq!(read_reply(&mut replies).unwrap(), answer);
        let unlinked = UsbIpReply::Unlink { seqnum: 44, status: -104 };
        assert_eq!(read_reply(&mut replies).unwrap(), unlinked);
    }

    #[test]
    fn a_client_that_breaks_the_protocol_is_refused() {
        let kind = |result: io::Result<Command>| result.unwrap_err().kind();
        assert_eq!(kind(read_command(&mut &[9; 48][..])), io::ErrorKind::InvalidData);
        let mut endless = [0; 48];
        (endless[3], endless[24]) = (1, 0xff);
        assert_eq!(kind(read_command(&mut &endless[..])), io::ErrorKind::InvalidData);
        assert!(read_import(&mut &[0; 40][..]).is_err());
    }
}
