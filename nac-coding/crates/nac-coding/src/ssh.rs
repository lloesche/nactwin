//! The connection to a unit: the system's `ssh`, and the agent at its other end.

use std::fmt;
use std::io::{self, Read, Write};
use std::process::{Child, ChildStdin, ChildStdout, Command, Stdio};
use std::thread::{self, JoinHandle};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use nac_coding_link::{Client, Error, Info, Unit, ZoneChange, Zones};

use crate::message::{Message, Result};

/// The program for the unit, if this one was built with it.
#[cfg(embedded_agent)]
const AGENT: Option<&[u8]> = Some(include_bytes!(concat!(env!("OUT_DIR"), "/agent")));
#[cfg(not(embedded_agent))]
const AGENT: Option<&[u8]> = None;

/// How long `ssh` gets to end by itself and say why.
const END_LIMIT: Duration = Duration::from_secs(2);

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Address {
    pub host: String,
    pub port: u16,
}

impl fmt::Display for Address {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}, port {}", self.host, self.port)
    }
}

/// `ssh` with the arguments that run `command` on the unit.
///
/// The unit's root has no password. Keys aren't offered: it refuses a login after a few wrong ones.
/// `ssh` never asks anything, since it would do so in the middle of the text interface. It shares no
/// connection: the process it would leave behind for that keeps its error output open.
fn arguments(address: &Address, command: &str) -> Vec<String> {
    let port = address.port.to_string();
    let mut arguments = vec!["-T", "-p", &port, "-l", "root"];
    for option in [
        "PubkeyAuthentication=no",
        "BatchMode=yes",
        "ControlMaster=no",
        "ControlPath=none",
        "StrictHostKeyChecking=accept-new",
        "ConnectTimeout=10",
        "ServerAliveInterval=5",
        "ServerAliveCountMax=6",
        "LogLevel=ERROR",
    ] {
        arguments.extend(["-o", option]);
    }
    arguments.extend([address.host.as_str(), command]);
    arguments.into_iter().map(str::to_owned).collect()
}

/// A running `ssh`, and what it says about problems.
struct Ssh {
    child: Child,
    messages: Option<JoinHandle<String>>,
}

impl Ssh {
    fn start(address: &Address, command: &str) -> Result<Self> {
        let mut ssh = Command::new("ssh");
        #[cfg(windows)]
        {
            // In a console of its own, unseen, it can't change the settings of the one that the text
            // interface draws in.
            const CREATE_NO_WINDOW: u32 = 0x0800_0000;
            std::os::windows::process::CommandExt::creation_flags(&mut ssh, CREATE_NO_WINDOW);
        }
        let mut child = ssh
            .args(arguments(address, command))
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .map_err(|err| Message::new(format!("couldn't start ssh, OpenSSH's client: {err}")))?;
        let mut stderr = child.stderr.take().expect("piped");
        let messages = thread::spawn(move || {
            let mut text = Vec::new();
            let _ = stderr.read_to_end(&mut text);
            String::from_utf8_lossy(&text).trim().to_owned()
        });
        Ok(Self { child, messages: Some(messages) })
    }

    /// Ends `ssh`, forcing it if it doesn't by itself; returns whether all went well, and what it
    /// said.
    fn end(&mut self) -> (bool, String) {
        let mut waited = Duration::ZERO;
        let succeeded = loop {
            match self.child.try_wait() {
                Ok(Some(status)) => break status.success(),
                Ok(None) if waited < END_LIMIT => {
                    let step = Duration::from_millis(20);
                    thread::sleep(step);
                    waited += step;
                }
                _ => {
                    let _ = self.child.kill();
                    let _ = self.child.wait();
                    break false;
                }
            }
        };
        let messages = self.messages.take().and_then(|thread| thread.join().ok());
        (succeeded, messages.unwrap_or_default())
    }
}

/// An agent running on a unit.
pub struct Connection {
    /// `None` once the connection has failed. It is dropped first, which ends the agent.
    client: Option<Client<ChildStdout, ChildStdin>>,
    ssh: Ssh,
}

/// Copies the agent to the unit's `/tmp`, which is in its memory, and starts it. The unit deletes
/// it when it ends, also if that is because the connection broke. Only if it can't be started
/// because the second login fails does it stay there.
pub fn connect(address: &Address) -> Result<Connection> {
    let agent = AGENT.ok_or_else(|| {
        Message::new(
            "this nac-coding was built without its program for the unit, so it can't connect; \
             build it with \"make\" in the folder nac-coding",
        )
    })?;
    let id = SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default().as_nanos();
    let path = format!("/tmp/nac-coding-agent-{id:x}");
    copy(address, agent, &path)?;

    let mut ssh = Ssh::start(address, &format!("{path}; status=$?; rm -f {path}; exit $status"))?;
    let output = ssh.child.stdin.take().expect("piped");
    let input = ssh.child.stdout.take().expect("piped");
    Ok(Connection { client: Some(Client::new(input, output)), ssh })
}

/// The command that stores its input, `len` bytes, as the program `path`. If the connection breaks,
/// the input just ends, so only the length tells that something is missing.
fn copy_command(path: &str, len: usize) -> String {
    format!(
        "cat >{path} && [ $(wc -c <{path}) -eq {len} ] && chmod 700 {path} || \
         {{ rm -f {path}; exit 1; }}"
    )
}

fn copy(address: &Address, agent: &[u8], path: &str) -> Result<()> {
    let mut ssh = Ssh::start(address, &copy_command(path, agent.len()))?;
    let mut input = ssh.child.stdin.take().expect("piped");
    let sent = input.write_all(agent);
    drop(input);
    // The unit may still have to take in what was sent, so this waits as long as it takes; ssh ends
    // by itself if the unit is gone.
    let _ = ssh.child.wait();
    match (sent, ssh.end()) {
        (Ok(()), (true, _)) => Ok(()),
        (sent, (_, said)) => {
            let sent = sent.err().map(|err| err.to_string()).unwrap_or_default();
            let reason = if said.is_empty() { sent } else { said };
            Err(Message::new(format!("couldn't connect to the unit at {address}: {reason}")))
        }
    }
}

impl Connection {
    fn request<T>(
        &mut self,
        request: impl FnOnce(&mut Client<ChildStdout, ChildStdin>) -> std::result::Result<T, Error>,
    ) -> std::result::Result<T, Error> {
        let client = self.client.as_mut().ok_or_else(|| {
            Error::Connection(io::Error::new(io::ErrorKind::NotConnected, "it is lost"))
        })?;
        match request(client) {
            Err(Error::Connection(err)) => {
                self.client = None;
                let (_, said) = self.ssh.end();
                let reason = if said.is_empty() { err.to_string() } else { said };
                Err(Error::Connection(io::Error::new(err.kind(), reason)))
            }
            result => result,
        }
    }
}

impl Unit for Connection {
    fn info(&mut self) -> std::result::Result<Info, Error> {
        self.request(Client::info)
    }

    fn read_zones(&mut self) -> std::result::Result<Zones, Error> {
        self.request(Client::read_zones)
    }

    fn write_zones(&mut self, changes: &[ZoneChange]) -> std::result::Result<(), Error> {
        self.request(|client| client.write_zones(changes))
    }

    fn read_flash(
        &mut self,
        output: &mut dyn FnMut(&[u8]) -> io::Result<()>,
    ) -> std::result::Result<(), Error> {
        self.request(|client| client.read_flash(output))
    }
}

impl Drop for Connection {
    fn drop(&mut self) {
        // The end of its input ends the agent, and with it ssh.
        self.client = None;
        self.ssh.end();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ssh_offers_no_keys_and_asks_nothing() {
        let address = Address { host: "127.0.0.1".to_owned(), port: 2222 };
        let arguments = arguments(&address, "true").join(" ");
        assert!(arguments.starts_with("-T -p 2222 -l root -o PubkeyAuthentication=no "));
        assert!(arguments.contains("-o BatchMode=yes"));
        assert!(arguments.contains("-o ControlMaster=no -o ControlPath=none"));
        assert!(arguments.ends_with(" 127.0.0.1 true"));
    }

    #[test]
    #[cfg(not(embedded_agent))]
    fn a_program_without_its_agent_says_so() {
        let address = Address { host: "127.0.0.1".to_owned(), port: 1 };
        let problem = connect(&address).err().unwrap().to_string();
        assert!(problem.contains("make"), "{problem}");
    }
}
