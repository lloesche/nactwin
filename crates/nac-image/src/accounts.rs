//! User and group databases of the target firmware.
//!
//! Layouts name owners symbolically (`persist`, `conbt`, …). The numeric ids are taken from the
//! firmware's own `passwd`/`group` files, so generated images carry exactly the ids the
//! services on the head unit run as.

use std::collections::{HashMap, HashSet};
use std::io;
use std::path::Path;

/// The account files inside an extracted production root filesystem. `/etc/passwd` itself is a
/// symlink that the unit flips between "access rights" variants; all variants agree on the ids,
/// so the regular files are read directly (an absolute symlink can't be followed from the host).
pub(crate) const PASSWD_INACTIVE: &str = "etc/passwd-user-access-rights-inactive";
pub(crate) const GROUP_INACTIVE: &str = "etc/group-user-access-rights-inactive";
/// The plain account files of a system without variants, such as the update system.
const PLAIN_PASSWD: &str = "etc/passwd";
const PLAIN_GROUP: &str = "etc/group";

/// Name → id lookup for the firmware's users and groups.
#[derive(Debug, Clone, Default)]
pub struct Accounts {
    users: HashMap<String, u32>,
    groups: HashMap<String, u32>,
}

/// A user or group name that the firmware doesn't define.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum UnknownAccount {
    #[error("user {0:?} is not defined in the firmware's passwd file")]
    User(String),
    #[error("group {0:?} is not defined in the firmware's group file")]
    Group(String),
}

impl Accounts {
    /// Parses `passwd(5)` and `group(5)` text. Comments and malformed lines are ignored.
    pub fn parse(passwd: &str, group: &str) -> Self {
        Self { users: ids(passwd), groups: ids(group) }
    }

    /// Reads the account files of an extracted firmware root filesystem: its "access rights"
    /// variants where it has them, its plain files otherwise.
    pub fn from_rootfs(rootfs: impl AsRef<Path>) -> io::Result<Self> {
        let rootfs = rootfs.as_ref();
        let (passwd, group) = if rootfs.join(PASSWD_INACTIVE).is_file() {
            (PASSWD_INACTIVE, GROUP_INACTIVE)
        } else {
            (PLAIN_PASSWD, PLAIN_GROUP)
        };
        let read = |file| std::fs::read_to_string(rootfs.join(file));
        Ok(Self::parse(&read(passwd)?, &read(group)?))
    }

    pub fn uid(&self, user: &str) -> Result<u32, UnknownAccount> {
        self.users.get(user).copied().ok_or_else(|| UnknownAccount::User(user.into()))
    }

    pub fn gid(&self, group: &str) -> Result<u32, UnknownAccount> {
        self.groups.get(group).copied().ok_or_else(|| UnknownAccount::Group(group.into()))
    }

    pub(crate) fn has_user(&self, user: &str) -> bool {
        self.users.contains_key(user)
    }

    pub(crate) fn has_group(&self, group: &str) -> bool {
        self.groups.contains_key(group)
    }

    /// Every numeric UID and GID present in `passwd` (fields 2 and 3) and `group` (field 2).
    pub(crate) fn used_ids(passwd: &str, group: &str) -> HashSet<u32> {
        let mut used: HashSet<u32> =
            ids(passwd).into_values().chain(ids(group).into_values()).collect();
        for line in passwd.lines().filter(|line| !line.trim_start().starts_with('#')) {
            if let Some(gid) = line.split(':').nth(3).and_then(|s| s.trim().parse().ok()) {
                used.insert(gid);
            }
        }
        used
    }
}

/// Collects `name:password:ID:…` lines into a name → ID map.
fn ids(text: &str) -> HashMap<String, u32> {
    text.lines()
        .filter(|line| !line.trim_start().starts_with('#'))
        .filter_map(|line| {
            let mut fields = line.split(':');
            let name = fields.next()?.trim();
            let id = fields.nth(1)?.trim().parse().ok()?;
            (!name.is_empty()).then(|| (name.to_owned(), id))
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    const PASSWD: &str = "root::0:0:root:/home/root:/bin/sh\n\
                          persist:x:0:0:pas-daemon:/:/bin/false\n\
                          conbt:x:1007:1007::/:/bin/false\n";
    const GROUP: &str = "root:x:0:\npersistency:x:1050:pas,lcnhm\n# comment\nbroken line\n";

    #[test]
    fn resolves_names_from_firmware_files() {
        let accounts = Accounts::parse(PASSWD, GROUP);
        assert_eq!(accounts.uid("persist"), Ok(0));
        assert_eq!(accounts.uid("conbt"), Ok(1007));
        assert_eq!(accounts.gid("persistency"), Ok(1050));
    }

    #[test]
    fn reports_unknown_names() {
        let accounts = Accounts::parse(PASSWD, GROUP);
        assert_eq!(accounts.uid("ghost"), Err(UnknownAccount::User("ghost".into())));
        assert_eq!(accounts.gid("broken line"), Err(UnknownAccount::Group("broken line".into())));
    }

    #[test]
    fn reads_the_variants_or_else_the_plain_files() {
        let dir = std::env::temp_dir().join(format!("nac-accounts-{}", std::process::id()));
        std::fs::create_dir_all(dir.join("etc")).unwrap();
        std::fs::write(dir.join(super::PLAIN_PASSWD), "root::0:0::/:/bin/sh\n").unwrap();
        std::fs::write(dir.join(super::PLAIN_GROUP), "swlman:x:1200:\n").unwrap();
        assert_eq!(Accounts::from_rootfs(&dir).unwrap().gid("swlman"), Ok(1200));
        std::fs::write(dir.join(super::PASSWD_INACTIVE), PASSWD).unwrap();
        std::fs::write(dir.join(super::GROUP_INACTIVE), GROUP).unwrap();
        assert_eq!(Accounts::from_rootfs(&dir).unwrap().gid("persistency"), Ok(1050));
        std::fs::remove_dir_all(dir).unwrap();
    }
}
