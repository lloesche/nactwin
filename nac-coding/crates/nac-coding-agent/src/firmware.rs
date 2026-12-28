//! Which firmware the unit has.

/// The firmware's version from the contents of its `/etc/os-release`, e.g. `21.08.90.52`.
pub fn version(os_release: &str) -> Option<&str> {
    let id = os_release.lines().find_map(|line| line.strip_prefix("VERSION_ID="))?;
    id.trim().trim_matches('"').strip_prefix("NAC_SOC_SYS_")?.strip_suffix("_NAC")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_the_units_version_and_no_other_systems() {
        let unit = "NAME=\"x\"\nVERSION_ID=\"NAC_SOC_SYS_21.08.90.52_NAC\"\nBUILD_ID=\"y\"\n";
        assert_eq!(version(unit), Some("21.08.90.52"));
        assert_eq!(version("VERSION_ID=\"42\"\n"), None);
        assert_eq!(version(""), None);
    }
}
