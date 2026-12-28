//! `nac-coding-agent`: answers the requests of `nac-coding` on its standard input and output.

use std::process::ExitCode;

#[cfg(target_os = "linux")]
fn main() -> ExitCode {
    match nac_coding_link::serve(&mut unit::Nac, std::io::stdin(), std::io::stdout()) {
        Ok(()) => ExitCode::SUCCESS,
        Err(err) => {
            eprintln!("nac-coding-agent: {err}");
            ExitCode::FAILURE
        }
    }
}

#[cfg(not(target_os = "linux"))]
fn main() -> ExitCode {
    eprintln!("nac-coding-agent runs on a NAC unit, started by nac-coding");
    ExitCode::FAILURE
}

#[cfg(target_os = "linux")]
mod unit {
    use std::fs::{self, File};
    use std::io::{self, Read};
    use std::os::unix::net::UnixStream;
    use std::process::{Command, Stdio};
    use std::time::Duration;
    use std::{mem, ptr, thread};

    use nac_coding_agent::coding::{self, Coding};
    use nac_coding_agent::dbus::{self, Bus};
    use nac_coding_agent::{firmware, web_portal};
    use nac_coding_link::{Error, Info, SUPPORTED_FIRMWARE, Unit, ZoneChange, Zones, zones};

    const SYSTEM_BUS: &str = "/var/run/dbus/system_bus_socket";
    /// The coding service itself waits for others, so this is generous.
    const ANSWER_LIMIT: Duration = Duration::from_secs(15);
    /// How long the unit surely needs to write the coding to its flash after a change.
    const FLASH_TIME: Duration = Duration::from_secs(5);
    const CODING_TABLE: &str = "/etc/SysCfg/CodingCstCodingFile.xml";
    const RESOURCE_TABLE: &str = "/etc/SysCfg/SysCfgMapCodingFile.xml";
    /// The flash partition with the unit's persistent state, read-only.
    const FLASH: &str = "/dev/mtd0ro";

    /// The unit the program runs on.
    pub struct Nac;

    impl Unit for Nac {
        fn info(&mut self) -> Result<Info, Error> {
            Ok(Info {
                firmware: known_firmware()?,
                coding_table: read_text(CODING_TABLE)?,
                resource_table: read_text(RESOURCE_TABLE)?,
            })
        }

        fn read_zones(&mut self) -> Result<Zones, Error> {
            let mut coding = connect()?;
            zones::ALL
                .into_iter()
                .map(|zone| match coding.read(zone) {
                    Ok(bytes) => Ok((zone.id, bytes)),
                    Err(err) => Err(Error::Refused(format!("reading zone {:04X}: {err}", zone.id))),
                })
                .collect()
        }

        fn write_zones(&mut self, changes: &[ZoneChange]) -> Result<(), Error> {
            let mut coding = connect()?;
            with_signals_held_back(|| {
                let result = coding.change(changes);
                if matches!(result, Ok(()) | Err(coding::Error::Incomplete { .. })) {
                    thread::sleep(FLASH_TIME);
                }
                result.map_err(refused)?;
                if web_portal::is_changed(changes) {
                    restart(web_portal::SERVICE);
                }
                Ok(())
            })
        }

        fn read_flash(
            &mut self,
            output: &mut dyn FnMut(&[u8]) -> io::Result<()>,
        ) -> Result<(), Error> {
            let failed = |err| Error::Refused(format!("{FLASH}: {err}"));
            let mut flash = File::open(FLASH).map_err(failed)?;
            let mut piece = vec![0; 64 << 10];
            loop {
                match flash.read(&mut piece).map_err(failed)? {
                    0 => return Ok(()),
                    len => output(&piece[..len]).map_err(Error::Output)?,
                }
            }
        }
    }

    fn refused(err: impl std::error::Error) -> Error {
        Error::Refused(err.to_string())
    }

    fn read_text(path: &str) -> Result<String, Error> {
        fs::read_to_string(path).map_err(|err| Error::Refused(format!("{path}: {err}")))
    }

    /// The firmware's version, if it is the one whose tables and coding service are known.
    fn known_firmware() -> Result<String, Error> {
        let os_release = fs::read_to_string("/etc/os-release").unwrap_or_default();
        match firmware::version(&os_release) {
            Some(version) if version == SUPPORTED_FIRMWARE => Ok(version.to_owned()),
            Some(version) => Err(Error::Refused(format!(
                "the unit has firmware {version}, and only {SUPPORTED_FIRMWARE} is known"
            ))),
            None => Err(Error::Refused("this isn't a NAC".to_owned())),
        }
    }

    type Connect = fn() -> Result<Bus<UnixStream>, dbus::Error>;

    fn connect() -> Result<Coding<UnixStream, Connect>, Error> {
        known_firmware()?;
        Coding::connect(system_bus as Connect).map_err(refused)
    }

    fn system_bus() -> Result<Bus<UnixStream>, dbus::Error> {
        let stream = UnixStream::connect(SYSTEM_BUS)?;
        stream.set_read_timeout(Some(ANSWER_LIMIT))?;
        stream.set_write_timeout(Some(ANSWER_LIMIT))?;
        // SAFETY: always succeeds and touches no memory.
        let uid = unsafe { libc::geteuid() };
        Bus::connect(stream, uid)
    }

    /// Has the unit restart a service. That it doesn't work is no failure of the change, which is
    /// made by then: the unit starts the service anew at its next real start anyway.
    fn restart(service: &str) {
        // Not with this program's input and output, which belong to the PC.
        let status = Command::new("systemctl")
            .args(["--no-block", "restart", service])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status();
        if !status.as_ref().is_ok_and(|status| status.success()) {
            eprintln!("nac-coding-agent: couldn't restart {service}: {status:?}");
        }
    }

    /// Runs `work` with the signals held back that would end the program, such as when the SSH
    /// connection drops.
    fn with_signals_held_back<T>(work: impl FnOnce() -> T) -> T {
        // SAFETY: both sets are plain data, valid when zeroed, and live through the calls, which
        // change only them and this thread's signal mask.
        let before = unsafe {
            let mut set: libc::sigset_t = mem::zeroed();
            let mut before: libc::sigset_t = mem::zeroed();
            libc::sigemptyset(&mut set);
            for signal in [libc::SIGHUP, libc::SIGINT, libc::SIGQUIT, libc::SIGTERM] {
                libc::sigaddset(&mut set, signal);
            }
            libc::sigprocmask(libc::SIG_BLOCK, &set, &mut before);
            before
        };
        let result = work();
        // SAFETY: `before` is the mask from above.
        unsafe { libc::sigprocmask(libc::SIG_SETMASK, &before, ptr::null_mut()) };
        result
    }
}
