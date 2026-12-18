//! The factory server's FTP, as much of it as `ups-loader` (libcurl) uses to fetch a file:
//! anonymous login, the working folder, binary transfers, the size of a file and its download
//! over a passive data connection (`EPSV`, or `PASV`). Every file is read-only and in one
//! folder.
//!
//! [`Session`] is the protocol on the control connection, without I/O: a command line in, the
//! reply out, and what to send on the data connection.

use std::net::Ipv4Addr;

/// A file the server serves: its name and its content.
pub trait Folder {
    /// The content of the file `name`, if the server has it.
    fn get(&self, name: &str) -> Option<&[u8]>;
}

/// What a command asks of the data connection.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Transfer {
    /// Send the content, then close the connection and reply [`Reply::TRANSFERRED`].
    Send(Vec<u8>),
}

/// A reply on the control connection, and the transfer it starts.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Reply {
    pub line: String,
    pub transfer: Option<Transfer>,
    /// The client is done: close the control connection after the reply.
    pub close: bool,
}

impl Reply {
    /// The reply once a transfer's data is sent.
    pub const TRANSFERRED: &str = "226 Transfer complete\r\n";
    /// The reply to a command line longer than the server reads.
    pub const LINE_TOO_LONG: &str = "500 Line too long\r\n";

    fn line(code: u16, text: &str) -> Self {
        Self { line: format!("{code} {text}\r\n"), transfer: None, close: false }
    }
}

/// An FTP control connection's state.
#[derive(Debug)]
pub struct Session {
    server: Ipv4Addr,
    passive_port: u16,
}

impl Session {
    /// A session of the server at `server`, whose passive data connections go to
    /// `passive_port`.
    pub fn new(server: Ipv4Addr, passive_port: u16) -> Self {
        Self { server, passive_port }
    }

    /// The server's greeting.
    pub fn greeting(&self) -> String {
        "220 nac-emu factory server\r\n".into()
    }

    /// The reply to the command `line`.
    pub fn handle(&mut self, line: &str, files: &dyn Folder) -> Reply {
        let line = line.trim_end_matches(['\r', '\n']);
        let (command, argument) = line.split_once(' ').unwrap_or((line, ""));
        let name = argument.trim_start_matches('/');
        match command.to_ascii_uppercase().as_str() {
            "USER" => Reply::line(331, "Any password"),
            "PASS" => Reply::line(230, "Logged in"),
            "SYST" => Reply::line(215, "UNIX Type: L8"),
            "PWD" => Reply::line(257, "\"/\" is the folder"),
            "CWD" => Reply::line(250, "Folder changed"),
            "TYPE" => Reply::line(200, "Type set"),
            "MODE" | "STRU" | "OPTS" | "NOOP" => Reply::line(200, "OK"),
            "EPSV" => {
                Reply::line(229, &format!("Extended passive mode (|||{}|)", self.passive_port))
            }
            "PASV" => {
                let [a, b, c, d] = self.server.octets();
                let (high, low) = (self.passive_port >> 8, self.passive_port & 0xFF);
                Reply::line(227, &format!("Passive mode ({a},{b},{c},{d},{high},{low})"))
            }
            "SIZE" => match files.get(name) {
                Some(content) => Reply::line(213, &content.len().to_string()),
                None => Reply::line(550, "No such file"),
            },
            "RETR" => match files.get(name) {
                Some(content) => Reply {
                    transfer: Some(Transfer::Send(content.to_vec())),
                    ..Reply::line(150, "Sending")
                },
                None => Reply::line(550, "No such file"),
            },
            "QUIT" => Reply { close: true, ..Reply::line(221, "Goodbye") },
            _ => Reply::line(502, "Not implemented"),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct One;

    impl Folder for One {
        fn get(&self, name: &str) -> Option<&[u8]> {
            (name == "install.txt").then_some(b"UPSLoader-1.0\n")
        }
    }

    #[test]
    fn serves_a_file_as_libcurl_fetches_it() {
        let mut session = Session::new(Ipv4Addr::new(192, 168, 2, 1), 20021);
        let mut reply = |line: &str| session.handle(line, &One);
        assert!(reply("USER anonymous\r\n").line.starts_with("331 "));
        assert!(reply("PASS ftp@example.com\r\n").line.starts_with("230 "));
        assert!(reply("PWD\r\n").line.starts_with("257 \"/\""));
        assert_eq!(reply("EPSV\r\n").line, "229 Extended passive mode (|||20021|)\r\n");
        assert_eq!(reply("PASV\r\n").line, "227 Passive mode (192,168,2,1,78,53)\r\n");
        assert_eq!(reply("TYPE I\r\n").line, "200 Type set\r\n");
        assert_eq!(reply("SIZE install.txt\r\n").line, "213 14\r\n");
        let retr = reply("RETR /install.txt\r\n");
        assert!(retr.line.starts_with("150 "));
        assert_eq!(retr.transfer, Some(Transfer::Send(b"UPSLoader-1.0\n".to_vec())));
        assert!(reply("RETR missing\r\n").line.starts_with("550 "));
        assert!(reply("QUIT\r\n").close);
        assert!(reply("MKD x\r\n").line.starts_with("502 "));
    }
}
