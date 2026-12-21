//! Rooted SSH and SFTP access in the emulator, matching the rooted state of the car.
//!
//! Static x86-64 musl OpenSSH binaries (`/usr/bin/sshd`, `/usr/bin/sftp-server`,
//! `/usr/bin/ssh-keygen` and `/usr/lib/nac-emu/ssh/sshd-session`, built by `emu/openssh/build.sh`)
//! arrive in the initramfs payload. This module supplies the configuration, systemd unit,
//! privilege-separation account, terminal environment and ConnMan interface filter:
//!
//! - `/etc/ssh/sshd_config` listens on port 22 with root login and empty password enabled (the
//!   emulation overlay already points `/etc/passwd` at `/etc/passwd-user-access-rights-inactive`,
//!   where root has an empty password) and serves SFTP via `/usr/bin/sftp-server`;
//! - `/usr/lib/nac-emu/ssh-prepare` ensures `/var/empty` (`0755`) and `/var/lib/ssh` (`0700`)
//!   exist and generates a persistent Ed25519 host key on the writable `RW_DATA` volume once,
//!   atomically, so warm reboots and firmware updates keep the same host identity;
//! - `ssh.service` (aliased as `sshd.service`) starts under `multi-user.target` after
//!   `network.target` whenever the OpenSSH binaries are present in the payload;
//! - an unprivileged `sshd` user and group are added to the inactive account database so OpenSSH's
//!   privilege separation can drop privileges into `/var/empty`;
//! - `/etc/profile` exports `TERMINFO=/etc/terminfo` and defaults `TERM` to `xterm`, paired with
//!   `/usr/share/terminfo -> /etc/terminfo`, so interactive SSH sessions have working terminal
//!   definitions;
//! - `connman.service` drops `usb_eth0` and `eth0` from its `--nodevice=` list so ConnMan manages
//!   attached USB Ethernet adapters as on the rooted unit.

use std::path::Path;

use super::{EmulationError, UNITS, read_pristine};
use crate::accounts::{Accounts, GROUP_INACTIVE, PASSWD_INACTIVE};
use crate::layout::{Attr, Layout};

/// OpenSSH daemon configuration.
pub(super) const SSHD_CONFIG: &str = "etc/ssh/sshd_config";
/// Preparation script run before `sshd` starts (privsep dir + persistent host key).
pub(super) const SSH_PREPARE: &str = "usr/lib/nac-emu/ssh-prepare";
/// systemd unit for OpenSSH (`sshd.service` is installed as an alias symlink).
pub(super) const SSH_UNIT: &str = "ssh.service";
/// ConnMan's systemd unit in the firmware root filesystem.
pub(super) const CONNMAN_SERVICE: &str = "etc/systemd/system/connman.service";
/// Login shell profile edited to point interactive sessions at `/etc/terminfo`.
pub(super) const PROFILE: &str = "etc/profile";

/// First candidate UID/GID for the unprivileged `sshd` privilege-separation account.
const SSHD_DEFAULT_ID: u32 = 74;

const SSHD_CONFIG_TEXT: &str = "\
Port 22
ListenAddress 0.0.0.0
HostKey /var/lib/ssh/ssh_host_ed25519_key
PermitRootLogin yes
AuthorizedKeysFile .ssh/authorized_keys
PermitEmptyPasswords yes
KbdInteractiveAuthentication no
UseDNS no
Subsystem sftp /usr/bin/sftp-server
";

const SSH_PREPARE_SCRIPT: &str = "\
#!/bin/sh
set -eu
mkdir -p /var/empty /var/lib/ssh
chown root:root /var/empty /var/lib/ssh
chmod 755 /var/empty
chmod 700 /var/lib/ssh
KEY=/var/lib/ssh/ssh_host_ed25519_key
if [ ! -s \"$KEY\" ]; then
    rm -f \"$KEY\" \"$KEY.pub\" \"$KEY.tmp\" \"$KEY.tmp.pub\"
    /usr/bin/ssh-keygen -q -t ed25519 -N \"\" -f \"$KEY.tmp\"
    chmod 600 \"$KEY.tmp\"
    chmod 644 \"$KEY.tmp.pub\"
    mv \"$KEY.tmp.pub\" \"$KEY.pub\"
    mv \"$KEY.tmp\" \"$KEY\"
fi
";

const SSH_SERVICE: &str = "\
[Unit]
Description=OpenBSD Secure Shell server
After=network.target
ConditionFileIsExecutable=/usr/bin/sshd
ConditionFileIsExecutable=/usr/bin/ssh-keygen

[Service]
ExecStartPre=/usr/lib/nac-emu/ssh-prepare
ExecStart=/usr/bin/sshd -f /etc/ssh/sshd_config -D
ExecReload=/bin/kill -HUP $MAINPID
Restart=on-failure
RestartSec=2

[Install]
WantedBy=multi-user.target
Alias=sshd.service
";

/// Adds rooted SSH/SFTP configuration, systemd enablement, `sshd` account, terminfo setup and
/// ConnMan `--nodevice` edits to `layout`, starting from the pristine firmware tree at `rootfs`.
pub(super) fn overlay(layout: Layout, rootfs: &Path) -> Result<Layout, EmulationError> {
    let connman = connman_allow_usb_ethernet(&read_pristine(rootfs, CONNMAN_SERVICE)?)?;
    let (passwd, group) = with_sshd_account(
        &read_pristine(rootfs, PASSWD_INACTIVE)?,
        &read_pristine(rootfs, GROUP_INACTIVE)?,
    )?;
    let profile = with_terminfo(&read_pristine(rootfs, PROFILE)?);

    let file = Attr::root(0o644);
    Ok(layout
        .file(SSHD_CONFIG, SSHD_CONFIG_TEXT, file.clone())
        .file(SSH_PREPARE, SSH_PREPARE_SCRIPT, Attr::root(0o755))
        .file(format!("{UNITS}/{SSH_UNIT}"), SSH_SERVICE, file.clone())
        .symlink(
            format!("{UNITS}/multi-user.target.wants/{SSH_UNIT}"),
            format!("/{UNITS}/{SSH_UNIT}"),
        )
        .symlink(format!("{UNITS}/sshd.service"), format!("/{UNITS}/{SSH_UNIT}"))
        .file(CONNMAN_SERVICE, connman, file.clone())
        .file(PASSWD_INACTIVE, passwd, file.clone())
        .file(GROUP_INACTIVE, group, file.clone())
        .file(PROFILE, profile, file)
        .symlink("usr/share/terminfo", "/etc/terminfo"))
}

/// Drops `usb_eth0` and `eth0` from ConnMan's `--nodevice=` list in `connman.service` so ConnMan
/// manages attached USB Ethernet adapters.
fn connman_allow_usb_ethernet(unit: &str) -> Result<String, EmulationError> {
    let mut edited = String::new();
    let mut changed = false;
    for line in unit.lines() {
        if let Some(rest) = line.strip_prefix("ExecStart=") {
            let mut tokens = Vec::new();
            for token in rest.split_whitespace() {
                match strip_ethernet_nodevice(token) {
                    Some(Some(updated)) => {
                        changed = true;
                        tokens.push(updated);
                    }
                    Some(None) => changed = true,
                    None => tokens.push(token.to_owned()),
                }
            }
            edited.push_str("ExecStart=");
            edited.push_str(&tokens.join(" "));
        } else {
            edited.push_str(line);
        }
        edited.push('\n');
    }
    if !changed {
        return Err(EmulationError::Unexpected {
            path: CONNMAN_SERVICE,
            problem: "no ExecStart --nodevice= list containing eth0 or usb_eth0",
        });
    }
    Ok(edited)
}

/// Rewrites a `--nodevice=...` token without `eth0`/`usb_eth0`. Returns `None` if `token` does
/// not exclude either interface, `Some(None)` if no excluded interfaces remain, or
/// `Some(Some(updated))` with the remaining interfaces.
fn strip_ethernet_nodevice(token: &str) -> Option<Option<String>> {
    let list = token.strip_prefix("--nodevice=")?;
    let mut removed = false;
    let mut kept = Vec::new();
    for iface in list.split(',').filter(|s| !s.is_empty()) {
        if matches!(iface, "usb_eth0" | "eth0") {
            removed = true;
        } else {
            kept.push(iface);
        }
    }
    removed.then(|| (!kept.is_empty()).then(|| format!("--nodevice={}", kept.join(","))))
}

/// Appends an unprivileged `sshd` account to `passwd` and `group` if missing, picking an unused
/// numeric ID so privilege separation does not share an ID with any firmware service.
fn with_sshd_account(passwd: &str, group: &str) -> Result<(String, String), EmulationError> {
    let accounts = Accounts::parse(passwd, group);
    match (accounts.has_user("sshd"), accounts.has_group("sshd")) {
        (true, true) => return Ok((passwd.to_owned(), group.to_owned())),
        (false, false) => {}
        _ => {
            return Err(EmulationError::Unexpected {
                path: PASSWD_INACTIVE,
                problem: "sshd exists in only one of passwd and group",
            });
        }
    }
    let used = Accounts::used_ids(passwd, group);
    let id = (SSHD_DEFAULT_ID..65_534).find(|candidate| !used.contains(candidate)).ok_or(
        EmulationError::Unexpected {
            path: PASSWD_INACTIVE,
            problem: "no unused numeric id available for sshd",
        },
    )?;

    let new_passwd = append_lines(
        passwd,
        &format!("sshd:x:{id}:{id}:Privilege-separated SSH:/var/empty:/bin/false\n"),
    );
    let new_group = append_lines(group, &format!("sshd:x:{id}:\n"));
    Ok((new_passwd, new_group))
}

/// Ensures `/etc/profile` exports `TERMINFO=/etc/terminfo` and defaults `TERM` to `xterm` for
/// interactive SSH sessions.
fn with_terminfo(profile: &str) -> String {
    let already_set = profile.lines().any(|line| {
        let trimmed = line.trim_start();
        !trimmed.starts_with('#') && trimmed.contains("TERMINFO=")
    });
    if already_set {
        return profile.to_owned();
    }
    append_lines(profile, "export TERMINFO=/etc/terminfo\nexport TERM=\"${TERM:-xterm}\"\n")
}

/// Appends `addition` to `base`, inserting a newline separator when `base` is non-empty and lacks
/// a trailing newline.
fn append_lines(base: &str, addition: &str) -> String {
    let mut out = base.to_owned();
    if !out.is_empty() && !out.ends_with('\n') {
        out.push('\n');
    }
    out.push_str(addition);
    out
}

#[cfg(test)]
pub(super) const SAMPLE_CONNMAN: &str = "\
[Unit]
Description=Connection service

[Service]
ExecStart=/usr/sbin/connmand -n --nodevice=eth0,eth1,usb_eth0
";

#[cfg(test)]
pub(super) const SAMPLE_PASSWD: &str = "root::0:0:root:/home/root:/bin/sh\n";

#[cfg(test)]
pub(super) const SAMPLE_GROUP: &str = "root:x:0:\n";

#[cfg(test)]
pub(super) const SAMPLE_PROFILE: &str = "export PATH=/usr/bin:/bin\n";

#[cfg(test)]
mod tests {
    use super::*;
    use crate::layout::Node;

    #[test]
    fn connman_drops_eth0_and_usb_eth0_while_keeping_other_excluded_devices() {
        let edited = connman_allow_usb_ethernet(SAMPLE_CONNMAN).unwrap();
        assert!(edited.contains("ExecStart=/usr/sbin/connmand -n --nodevice=eth1\n"), "{edited}");
        assert!(!edited.contains("eth0"));
        assert!(!edited.contains("usb_eth0"));
    }

    #[test]
    fn connman_drops_the_nodevice_flag_when_nothing_remains() {
        let unit = "[Service]\nExecStart=/usr/sbin/connmand -n --nodevice=eth0,usb_eth0 --debug\n";
        let edited = connman_allow_usb_ethernet(unit).unwrap();
        assert_eq!(edited, "[Service]\nExecStart=/usr/sbin/connmand -n --debug\n");
    }

    #[test]
    fn connman_reports_unexpected_unit_without_excluded_ethernet_devices() {
        let unit = "[Service]\nExecStart=/usr/sbin/connmand -n --nodevice=eth1\n";
        assert!(matches!(
            connman_allow_usb_ethernet(unit),
            Err(EmulationError::Unexpected { path: CONNMAN_SERVICE, .. })
        ));
    }

    #[test]
    fn sshd_account_picks_an_unused_id_and_is_idempotent() {
        let (passwd, group) = with_sshd_account(SAMPLE_PASSWD, SAMPLE_GROUP).unwrap();
        assert!(passwd.contains("sshd:x:74:74:Privilege-separated SSH:/var/empty:/bin/false\n"));
        assert!(group.contains("sshd:x:74:\n"));
        let (again_p, again_g) = with_sshd_account(&passwd, &group).unwrap();
        assert_eq!((again_p, again_g), (passwd, group));

        // Primary GID in passwd also blocks reuse.
        let busy = format!("{SAMPLE_PASSWD}other:x:1000:74::/:/bin/false\n");
        let (passwd, group) = with_sshd_account(&busy, SAMPLE_GROUP).unwrap();
        assert!(passwd.contains("sshd:x:75:75:"));
        assert!(group.contains("sshd:x:75:\n"));

        assert!(matches!(
            with_sshd_account(&passwd, SAMPLE_GROUP),
            Err(EmulationError::Unexpected { path: PASSWD_INACTIVE, .. })
        ));
    }

    #[test]
    fn profile_adds_terminfo_once_and_ignores_comments() {
        let commented = format!("# TERMINFO=/old\n{SAMPLE_PROFILE}");
        let edited = with_terminfo(&commented);
        assert!(edited.contains("export TERMINFO=/etc/terminfo\n"));
        assert!(edited.contains("export TERM=\"${TERM:-xterm}\"\n"));
        assert_eq!(with_terminfo(&edited), edited);
    }

    #[test]
    fn overlay_installs_unit_conditions_script_and_symlinks() {
        let dir = std::env::temp_dir().join(format!("nac-ssh-overlay-{}", std::process::id()));
        for (path, text) in [
            (CONNMAN_SERVICE, SAMPLE_CONNMAN),
            (PASSWD_INACTIVE, SAMPLE_PASSWD),
            (GROUP_INACTIVE, SAMPLE_GROUP),
            (PROFILE, SAMPLE_PROFILE),
        ] {
            let full = dir.join(path);
            std::fs::create_dir_all(full.parent().unwrap()).unwrap();
            std::fs::write(full, text).unwrap();
        }
        let layout = overlay(Layout::new(), &dir).unwrap();
        std::fs::remove_dir_all(&dir).unwrap();

        let entry = |path: &str| layout.iter().find(|(p, ..)| *p == Path::new(path));
        let (_, Node::File(unit), _) = entry(&format!("{UNITS}/{SSH_UNIT}")).unwrap() else {
            panic!("missing {SSH_UNIT}");
        };
        let unit = String::from_utf8(unit.clone()).unwrap();
        assert!(unit.contains("ConditionFileIsExecutable=/usr/bin/sshd\n"));
        assert!(unit.contains("ConditionFileIsExecutable=/usr/bin/ssh-keygen\n"));

        let (_, _, attr) = entry(SSH_PREPARE).unwrap();
        assert_eq!(attr.mode, 0o755);

        assert!(matches!(
            entry(&format!("{UNITS}/multi-user.target.wants/{SSH_UNIT}")),
            Some((_, Node::Symlink(target), _)) if target == Path::new(&format!("/{UNITS}/{SSH_UNIT}"))
        ));
        assert!(matches!(
            entry(&format!("{UNITS}/sshd.service")),
            Some((_, Node::Symlink(target), _)) if target == Path::new(&format!("/{UNITS}/{SSH_UNIT}"))
        ));
        assert!(matches!(
            entry("usr/share/terminfo"),
            Some((_, Node::Symlink(target), _)) if target == Path::new("/etc/terminfo")
        ));
    }
}
