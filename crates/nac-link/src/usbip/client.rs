//! A USB/IP client's conversation with its server: importing a device and receiving its replies
//! whole, over any byte stream. How long a read may block, and what cancels it, is the stream's
//! business (see [`crate::Deadline::io`]).

use std::io::{self, Read, Write};

use super::{
    ImportedDevice, OP_REP_HEADER_LEN, URB_HEADER_LEN, USBIP_DEVICE_LEN, UsbIpError, UsbIpReply,
    check_op_rep_import_header, decode_imported_device, decode_reply_header, encode_op_req_import,
    seqnum_is_in,
};

/// Why a conversation with a USB/IP server ended.
#[derive(Debug, thiserror::Error)]
pub enum ClientError {
    /// The server closed the connection between two replies or reset it: the device has left.
    #[error("the USB/IP server closed the connection")]
    Closed,
    #[error(transparent)]
    Protocol(#[from] UsbIpError),
    /// Anything else, such as a timeout or a connection that ended within a reply.
    #[error(transparent)]
    Io(io::Error),
}

impl From<io::Error> for ClientError {
    fn from(err: io::Error) -> Self {
        match err.kind() {
            // Which of them a write to a connection the server has closed gives depends on the
            // system and the moment.
            io::ErrorKind::ConnectionReset
            | io::ErrorKind::ConnectionAborted
            | io::ErrorKind::BrokenPipe => Self::Closed,
            _ => Self::Io(err),
        }
    }
}

/// Takes the device `bus_id` from the server at the other end of `stream`, which carries the
/// device's URBs from then on.
pub fn import(
    stream: &mut (impl Read + Write),
    bus_id: &str,
) -> Result<ImportedDevice, ClientError> {
    stream.write_all(&encode_op_req_import(bus_id)?)?;
    let mut header = [0; OP_REP_HEADER_LEN];
    stream.read_exact(&mut header)?;
    check_op_rep_import_header(&header)?;
    let mut body = [0; USBIP_DEVICE_LEN];
    stream.read_exact(&mut body)?;
    Ok(decode_imported_device(&body)?)
}

/// Reads one reply with the data it carries.
pub fn read_reply(reader: &mut impl Read) -> Result<UsbIpReply, ClientError> {
    let mut header = [0; URB_HEADER_LEN];
    let read = reader.read(&mut header)?;
    if read == 0 {
        return Err(ClientError::Closed);
    }
    reader.read_exact(&mut header[read..])?;
    let (mut reply, trailer) = decode_reply_header(&header)?;
    if let UsbIpReply::Submit { seqnum, actual_length, data, .. } = &mut reply {
        if seqnum_is_in(*seqnum) {
            data.resize(*actual_length as usize, 0);
            reader.read_exact(data)?;
        }
        if io::copy(&mut reader.take(trailer as u64), &mut io::sink())? < trailer as u64 {
            return Err(ClientError::Io(io::ErrorKind::UnexpectedEof.into()));
        }
    }
    Ok(reply)
}

#[cfg(test)]
mod tests {
    use super::super::{OP_REP_IMPORT, USBIP_RET_SUBMIT, USBIP_VERSION};
    use super::*;

    /// A connection on which the server has sent `answer`.
    struct Server<'a> {
        answer: &'a [u8],
        request: Vec<u8>,
    }

    impl Read for Server<'_> {
        fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
            self.answer.read(buffer)
        }
    }

    impl Write for Server<'_> {
        fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
            self.request.write(bytes)
        }

        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    fn submit_reply(seqnum: u32, length: u32, packets: i32) -> Vec<u8> {
        let mut reply = vec![0; URB_HEADER_LEN];
        reply[..4].copy_from_slice(&USBIP_RET_SUBMIT.to_be_bytes());
        reply[4..8].copy_from_slice(&seqnum.to_be_bytes());
        reply[24..28].copy_from_slice(&length.to_be_bytes());
        reply[32..36].copy_from_slice(&packets.to_be_bytes());
        reply
    }

    #[test]
    fn imports_a_device_or_says_that_the_server_refused() {
        let header = |status: u32| {
            let mut header = [USBIP_VERSION.to_be_bytes(), OP_REP_IMPORT.to_be_bytes()].concat();
            header.extend(status.to_be_bytes());
            header
        };
        let mut answer = header(0);
        answer.extend([0; USBIP_DEVICE_LEN]);
        answer[8 + 256..8 + 259].copy_from_slice(b"1-4");
        let mut server = Server { answer: &answer, request: Vec::new() };
        assert_eq!(import(&mut server, "1-4").unwrap().bus_id, "1-4");
        assert_eq!(server.request, encode_op_req_import("1-4").unwrap());

        let mut server = Server { answer: &header(4), request: Vec::new() };
        let refused = import(&mut server, "1-4");
        assert!(matches!(refused, Err(ClientError::Protocol(UsbIpError::ImportRefused(4)))));
    }

    #[test]
    fn replies_come_whole_and_only_an_end_between_them_is_a_close() {
        // An IN reply with a trailer, and an OUT one, whose length counts no data.
        let mut stream = submit_reply(1, 3, 1);
        stream.extend(b"abc");
        stream.extend([0; 16]);
        stream.extend(submit_reply(2, 3, 0));
        let mut reader = &stream[..];
        let mut next = || match read_reply(&mut reader) {
            Ok(UsbIpReply::Submit { seqnum, data, .. }) => Ok((seqnum, data)),
            Ok(reply) => panic!("{reply:?}"),
            Err(err) => Err(err),
        };
        assert_eq!(next().unwrap(), (1, b"abc".to_vec()));
        assert_eq!(next().unwrap(), (2, Vec::new()));
        assert!(matches!(next(), Err(ClientError::Closed)));

        for cut in [10, URB_HEADER_LEN + 1, URB_HEADER_LEN + 5] {
            let end = read_reply(&mut &stream[..cut]);
            assert!(matches!(end, Err(ClientError::Io(_))), "cut at {cut}: {end:?}");
        }
    }

    #[test]
    fn a_reset_is_a_close_and_a_timeout_is_not() {
        let error = |kind: io::ErrorKind| ClientError::from(io::Error::from(kind));
        assert!(matches!(error(io::ErrorKind::ConnectionReset), ClientError::Closed));
        assert!(matches!(error(io::ErrorKind::TimedOut), ClientError::Io(_)));
    }
}
