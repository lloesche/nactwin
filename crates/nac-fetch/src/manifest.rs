//! What there is to fetch: `manifest.json`, the one place that pins external files.

use std::error::Error;

use serde::Deserialize;

/// One pinned external file.
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Entry {
    pub name: String,
    pub version: String,
    /// The upstream licence, for whoever redistributes a build.
    pub licence: String,
    pub url: String,
    /// SHA-256 of the file at `url`, in lower-case hex.
    pub sha256: String,
    /// What needs it: the make target of the same name fetches it (`qemu`: `make runtime`).
    pub group: String,
    /// The build hosts that need it (`<os>-<arch>`, as Rust names them); every host if absent.
    pub hosts: Option<Vec<String>>,
    /// Its name in the vendor folder: of the file, or of the folder it is unpacked into. Without
    /// the version, so that nothing outside the manifest changes with it.
    pub path: String,
    /// How to unpack it; without this the file is kept as it is.
    pub unpack: Option<Unpack>,
}

/// How an archive becomes a folder.
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Unpack {
    pub format: Format,
    /// The files to unpack, by path in the archive; `*` stands for any characters.
    pub only: Vec<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Format {
    /// A Windows installer made with NSIS: read, never run.
    Nsis,
}

/// The tracked manifest.
pub fn load() -> Result<Vec<Entry>, serde_json::Error> {
    serde_json::from_str(include_str!("../manifest.json"))
}

/// This build host, as the manifest names it.
pub fn host() -> String {
    format!("{}-{}", std::env::consts::OS, std::env::consts::ARCH)
}

/// The entries of `groups` (all groups if empty) that `host` needs.
pub fn select<'a>(
    entries: &'a [Entry],
    groups: &[String],
    host: &str,
) -> Result<Vec<&'a Entry>, Box<dyn Error>> {
    if let Some(unknown) = groups.iter().find(|group| entries.iter().all(|e| e.group != **group)) {
        return Err(format!("the manifest has no group {unknown:?}").into());
    }
    Ok(entries
        .iter()
        .filter(|entry| groups.is_empty() || groups.contains(&entry.group))
        .filter(|entry| entry.hosts.as_ref().is_none_or(|hosts| hosts.iter().any(|h| h == host)))
        .collect())
}

#[cfg(test)]
mod tests {
    use std::collections::HashSet;

    use super::*;

    #[test]
    fn the_manifest_pins_every_entry() {
        let entries = load().unwrap();
        let mut paths = HashSet::new();
        for entry in &entries {
            let name = &entry.name;
            assert!(entry.url.starts_with("https://"), "{name}");
            assert_eq!(entry.sha256.len(), 64, "{name}");
            assert!(entry.sha256.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f')), "{name}");
            assert!(!entry.path.contains(['/', '\\']) && !entry.path.starts_with('.'), "{name}");
            assert!(paths.insert(&entry.path), "{name}: two entries at {}", entry.path);
        }
    }

    #[test]
    fn a_host_gets_only_what_it_needs() {
        let entries = load().unwrap();
        let paths = |groups: &[&str], host| -> Vec<&str> {
            let groups: Vec<String> = groups.iter().map(ToString::to_string).collect();
            select(&entries, &groups, host).unwrap().iter().map(|e| e.path.as_str()).collect()
        };
        assert_eq!(paths(&["qemu"], "windows-x86_64"), ["qemu-windows", "angle-LICENSE"]);
        assert!(paths(&["qemu"], "linux-x86_64").is_empty());
        assert!(paths(&["qemu-macos"], "macos-aarch64").contains(&"glib.tar.xz"));
        assert!(paths(&["qemu-macos"], "windows-x86_64").is_empty());
        assert_eq!(paths(&["kernel"], "macos-aarch64"), ["linux.tar.xz", "cryptodev-linux.tar.gz"]);
        assert!(select(&entries, &["kernle".into()], "linux-x86_64").is_err());
    }
}
