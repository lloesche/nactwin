//! Read-only inspection of the `usbipd-win` Windows Firewall rule.
//!
//! `usbipd-win`'s installer opens inbound TCP port 3240 to `LocalSubnet` (`DisplayName: usbipd`),
//! which exposes shared USB devices to other hosts on the local network. This module checks that
//! rule read-only without elevation and surfaces a [`SecurityNotice`] when any enabled inbound
//! allow rule accepts non-loopback remote addresses.

use std::net::{IpAddr, Ipv4Addr};
use std::sync::atomic::AtomicBool;
use std::time::Duration;

use serde::Deserialize;

use crate::backend::SecurityNotice;

use super::process::run_command_capture;
use super::resolve_powershell_exe;

/// Timeout for the read-only PowerShell firewall query.
const FIREWALL_QUERY_TIMEOUT: Duration = Duration::from_secs(5);
/// Maximum stdout size accepted from the firewall query (64 KiB).
const MAX_FIREWALL_OUTPUT: usize = 64 * 1024;

const FIREWALL_QUERY_SCRIPT: &str = "Get-NetFirewallRule -DisplayName usbipd \
    -ErrorAction SilentlyContinue | ForEach-Object { \
        $f = $_ | Get-NetFirewallAddressFilter; \
        [PSCustomObject]@{ \
            Enabled = $_.Enabled.ToString(); \
            Direction = $_.Direction.ToString(); \
            Action = $_.Action.ToString(); \
            RemoteAddress = @($f.RemoteAddress) \
        } \
    } | ConvertTo-Json -Compress";

#[derive(Deserialize)]
struct RawRule {
    #[serde(rename = "Enabled", default)]
    enabled: String,
    #[serde(rename = "Direction", default)]
    direction: String,
    #[serde(rename = "Action", default)]
    action: String,
    #[serde(rename = "RemoteAddress", default)]
    remote_address: RemoteAddresses,
}

#[derive(Default, Deserialize)]
#[serde(untagged)]
enum RemoteAddresses {
    #[default]
    Empty,
    One(String),
    Many(Vec<Option<String>>),
}

impl RemoteAddresses {
    /// Returns true only when at least one remote address is specified and every entry is a
    /// loopback address. Empty or `null` entries mean "any address" in Windows Firewall.
    fn is_loopback_only(&self) -> bool {
        match self {
            Self::Empty => false,
            Self::One(single) => is_loopback_spec(single),
            Self::Many(many) => {
                !many.is_empty() && many.iter().all(|a| a.as_deref().is_some_and(is_loopback_spec))
            }
        }
    }
}

/// Parses the JSON output of [`FIREWALL_QUERY_SCRIPT`] and reports whether any enabled inbound
/// allow rule for `usbipd` accepts connections from outside loopback (`127.0.0.1` / `::1`).
pub(super) fn is_firewall_rule_exposed(json: &str) -> Result<bool, serde_json::Error> {
    let trimmed = json.trim_start_matches('\u{feff}').trim();
    if trimmed.is_empty() {
        return Ok(false);
    }
    let value: serde_json::Value = serde_json::from_str(trimmed)?;
    let rules: Vec<RawRule> = match value {
        serde_json::Value::Null => return Ok(false),
        serde_json::Value::Array(_) => serde_json::from_value(value)?,
        other => vec![serde_json::from_value(other)?],
    };
    Ok(rules.iter().any(rule_allows_non_loopback))
}

fn rule_allows_non_loopback(rule: &RawRule) -> bool {
    rule.enabled.eq_ignore_ascii_case("true")
        && rule.direction.eq_ignore_ascii_case("inbound")
        && rule.action.eq_ignore_ascii_case("allow")
        && !rule.remote_address.is_loopback_only()
}

fn is_loopback_spec(raw: &str) -> bool {
    let spec = raw.trim();
    if spec.is_empty() {
        return false;
    }
    if let Ok(ip) = spec.parse::<IpAddr>() {
        return ip.is_loopback();
    }
    let Some((addr, mask)) = spec.split_once('/') else {
        return false;
    };
    let Ok(ip) = addr.parse::<IpAddr>() else {
        return false;
    };
    if !ip.is_loopback() {
        return false;
    }
    match ip {
        IpAddr::V4(_) => {
            mask.parse::<u8>().is_ok_and(|prefix| (8..=32).contains(&prefix))
                || mask.parse::<Ipv4Addr>().is_ok_and(|netmask| {
                    let bits = netmask.to_bits();
                    bits.leading_ones() >= 8 && bits.leading_ones() + bits.trailing_zeros() == 32
                })
        }
        IpAddr::V6(_) => mask.parse::<u8>().is_ok_and(|prefix| prefix == 128),
    }
}

/// Checks the Windows Firewall rule for `usbipd` read-only.
///
/// Returns `Ok(Some(notice))` when the rule is confirmed open beyond loopback, `Ok(None)` when
/// confirmed restricted or absent, and `Err(())` on transient query/parse failures so callers do
/// not cache an unknown state as safe.
pub(super) fn check_usbipd_firewall(shutdown: &AtomicBool) -> Result<Option<SecurityNotice>, ()> {
    let Some(ps) = resolve_powershell_exe() else {
        log::debug!("usb: Windows PowerShell not found; skipping firewall exposure check");
        return Err(());
    };
    let args = ["-NoProfile", "-NonInteractive", "-Command", FIREWALL_QUERY_SCRIPT];
    let output = match run_command_capture(
        ps.as_os_str(),
        &args,
        FIREWALL_QUERY_TIMEOUT,
        MAX_FIREWALL_OUTPUT,
        shutdown,
    ) {
        Ok(out) => out,
        Err(err) => {
            log::debug!("usb: skipping firewall exposure check: {err}");
            return Err(());
        }
    };
    match is_firewall_rule_exposed(&output) {
        Ok(true) => Ok(Some(SecurityNotice {
            message: "The usbipd firewall rule allows local-network connections on TCP 3240. \
                      Restrict it so only this PC can attach shared USB devices."
                .into(),
            action_label: "Restrict to this PC".into(),
        })),
        Ok(false) => Ok(None),
        Err(err) => {
            log::debug!("usb: unreadable firewall rule JSON: {err}");
            Err(())
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn detects_local_subnet_any_empty_and_null_as_exposed() {
        let local_subnet = r#"{"Enabled":"True","Direction":"Inbound","Action":"Allow","RemoteAddress":["LocalSubnet"]}"#;
        assert!(is_firewall_rule_exposed(local_subnet).unwrap());

        let any_single =
            r#"{"Enabled":"True","Direction":"Inbound","Action":"Allow","RemoteAddress":"Any"}"#;
        assert!(is_firewall_rule_exposed(any_single).unwrap());

        let empty_addr =
            r#"{"Enabled":"True","Direction":"Inbound","Action":"Allow","RemoteAddress":[]}"#;
        assert!(is_firewall_rule_exposed(empty_addr).unwrap());

        let null_array =
            r#"{"Enabled":"True","Direction":"Inbound","Action":"Allow","RemoteAddress":[null]}"#;
        assert!(is_firewall_rule_exposed(null_array).unwrap());

        let with_bom = format!("\u{feff}{local_subnet}");
        assert!(is_firewall_rule_exposed(&with_bom).unwrap());
    }

    #[test]
    fn accepts_loopback_only_rules_and_ignores_disabled_or_block_rules() {
        let loopback = r#"{"Enabled":"True","Direction":"Inbound","Action":"Allow","RemoteAddress":["127.0.0.1","::1"]}"#;
        assert!(!is_firewall_rule_exposed(loopback).unwrap());

        let loopback_cidr = r#"{"Enabled":"True","Direction":"Inbound","Action":"Allow","RemoteAddress":["127.0.0.1/32","::1/128","127.0.0.1/255.255.255.255","127.0.0.1/255.0.0.0"]}"#;
        assert!(!is_firewall_rule_exposed(loopback_cidr).unwrap());

        let disabled = r#"{"Enabled":"False","Direction":"Inbound","Action":"Allow","RemoteAddress":["LocalSubnet"]}"#;
        assert!(!is_firewall_rule_exposed(disabled).unwrap());

        let block =
            r#"{"Enabled":"True","Direction":"Inbound","Action":"Block","RemoteAddress":["Any"]}"#;
        assert!(!is_firewall_rule_exposed(block).unwrap());

        let outbound =
            r#"{"Enabled":"True","Direction":"Outbound","Action":"Allow","RemoteAddress":["Any"]}"#;
        assert!(!is_firewall_rule_exposed(outbound).unwrap());
    }

    #[test]
    fn handles_multiple_rules_empty_output_and_malformed_json() {
        let multi = r#"[
            {"Enabled":"True","Direction":"Inbound","Action":"Allow","RemoteAddress":["127.0.0.1"]},
            {"Enabled":"True","Direction":"Inbound","Action":"Allow","RemoteAddress":["LocalSubnet"]}
        ]"#;
        assert!(is_firewall_rule_exposed(multi).unwrap());

        assert!(!is_firewall_rule_exposed("").unwrap());
        assert!(!is_firewall_rule_exposed("   \r\n").unwrap());
        assert!(!is_firewall_rule_exposed("null").unwrap());
        assert!(is_firewall_rule_exposed("{not valid json").is_err());
        assert!(is_firewall_rule_exposed("true").is_err());
        assert!(is_firewall_rule_exposed("123").is_err());
        assert!(is_firewall_rule_exposed("\"unexpected\"").is_err());
    }
}
