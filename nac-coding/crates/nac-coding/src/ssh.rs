//! The connection to a unit: the system's `ssh`, and the agent at its other end.

use std::io::{self, Write};
use std::process::{ChildStdin, ChildStdout};
use std::time::{SystemTime, UNIX_EPOCH};

use nac_coding_link::{Client, Error, Info, Unit, ZoneChange, Zones};
pub use nac_ssh::Address;
use nac_ssh::Ssh;

use crate::message::{Message, Result};

/// The program for the unit, if this one was built with it.
#[cfg(embedded_agent)]
const AGENT: Option<&[u8]> = Some(include_bytes!(concat!(env!("OUT_DIR"), "/agent")));
#[cfg(not(embedded_agent))]
const AGENT: Option<&[u8]> = None;

/// An agent running on a unit.
pub struct Connection {
    /// `None` once the connection has failed. It is dropped first, which ends the agent.
    client: Option<Client<ChildStdout, ChildStdin>>,
    ssh: Ssh,
}

fn start_ssh(address: &Address, command: &str) -> Result<(Ssh, ChildStdin, ChildStdout)> {
    Ssh::start(address, command)
        .map_err(|err| Message::new(format!("couldn't start ssh, OpenSSH's client: {err}")))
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

    let (ssh, output, input) =
        start_ssh(address, &format!("{path}; status=$?; rm -f {path}; exit $status"))?;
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
    let (mut ssh, mut input, _stdout) = start_ssh(address, &copy_command(path, agent.len()))?;
    let sent = input.write_all(agent);
    drop(input);
    // The unit may still have to take in what was sent, so this waits as long as it takes; ssh ends
    // by itself if the unit is gone.
    let _ = ssh.wait();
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
    #[cfg(not(embedded_agent))]
    fn a_program_without_its_agent_says_so() {
        let address = Address { host: "127.0.0.1".to_owned(), port: 1 };
        let problem = connect(&address).err().unwrap().to_string();
        assert!(problem.contains("make"), "{problem}");
    }
}
