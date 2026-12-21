//! The single emulated Wi-Fi access point's configuration and live host control handle.
//!
//! By default the virtual network is off (empty air, matching a car parked out of Wi-Fi range).
//! When enabled, the chip exposes one 2.4 GHz access point (either Open or WPA2-PSK) at a fixed
//! strong signal level. Toggling it off or changing its parameters while the unit is associated
//! takes effect immediately, dropping carrier and association as if the network went out of range.

use std::fmt;
use std::sync::{Arc, Mutex, mpsc};

/// Default SSID offered in the sidebar before the user edits it.
pub const DEFAULT_SSID: &str = "nactwin";
/// Deterministic locally administered unicast BSSID for the emulated access point.
pub const AP_BSSID: [u8; 6] = [0x02, 0x4E, 0x41, 0x43, 0x57, 0x01];
/// 2.4 GHz channel 6 (2437 MHz).
pub const CHANNEL: u8 = 6;
pub const FREQUENCY_MHZ: u32 = 2437;
/// Maximum SSID length in bytes (IEEE 802.11).
pub const MAX_SSID_BYTES: usize = 32;
/// Inclusive IEEE 802.11i WPA2-PSK ASCII passphrase length bounds.
pub const MIN_PASSPHRASE_BYTES: usize = 8;
pub const MAX_PASSPHRASE_BYTES: usize = 63;

/// Security mode of the emulated Wi-Fi network.
#[derive(Clone, Default, PartialEq, Eq)]
pub enum Security {
    #[default]
    Open,
    Wpa2 {
        passphrase: String,
    },
}

impl fmt::Debug for Security {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Security::Open => f.write_str("Open"),
            Security::Wpa2 { .. } => {
                f.debug_struct("Wpa2").field("passphrase", &"<redacted>").finish()
            }
        }
    }
}

/// Configuration of the single emulated Wi-Fi network.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Network {
    /// Whether the virtual access point is currently in range.
    pub enabled: bool,
    /// Network name (1..=32 UTF-8 bytes, no control characters).
    pub ssid: String,
    /// Open or WPA2-PSK security.
    pub security: Security,
}

impl Default for Network {
    fn default() -> Self {
        Self { enabled: false, ssid: DEFAULT_SSID.to_string(), security: Security::Open }
    }
}

/// A validated, in-range access point ready to advertise in scan results and accept associations.
#[derive(Clone, PartialEq, Eq)]
pub struct ActiveAp<'a> {
    pub bssid: [u8; 6],
    pub ssid: &'a str,
    pub passphrase: Option<&'a str>,
}

impl fmt::Debug for ActiveAp<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ActiveAp")
            .field("bssid", &self.bssid)
            .field("ssid", &self.ssid)
            .field("passphrase", &self.passphrase.map(|_| "<redacted>"))
            .finish()
    }
}

impl ActiveAp<'_> {
    pub fn is_wpa2(&self) -> bool {
        self.passphrase.is_some()
    }
}

/// Why a [`Network`] configuration is not valid for IEEE 802.11 / WPA2-PSK.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NetworkError {
    EmptySsid,
    SsidTooLong,
    SsidControlChar,
    PassphraseLength,
    PassphraseNonAscii,
}

impl fmt::Display for NetworkError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            NetworkError::EmptySsid => f.write_str("SSID must not be empty"),
            NetworkError::SsidTooLong => write!(f, "SSID must be at most {MAX_SSID_BYTES} bytes"),
            NetworkError::SsidControlChar => {
                f.write_str("SSID must not contain control characters")
            }
            NetworkError::PassphraseLength => write!(
                f,
                "WPA2 passphrase must be {MIN_PASSPHRASE_BYTES} to {MAX_PASSPHRASE_BYTES} characters"
            ),
            NetworkError::PassphraseNonAscii => {
                f.write_str("WPA2 passphrase must use printable ASCII characters")
            }
        }
    }
}

impl std::error::Error for NetworkError {}

/// Validates an IEEE 802.11 SSID (1..=32 UTF-8 bytes, no control characters).
pub fn validate_ssid(ssid: &str) -> Result<(), NetworkError> {
    if ssid.is_empty() {
        return Err(NetworkError::EmptySsid);
    }
    if ssid.len() > MAX_SSID_BYTES {
        return Err(NetworkError::SsidTooLong);
    }
    if ssid.chars().any(char::is_control) {
        return Err(NetworkError::SsidControlChar);
    }
    Ok(())
}

/// Validates an IEEE 802.11i WPA2-PSK passphrase (8..=63 printable ASCII bytes).
pub fn validate_passphrase(passphrase: &str) -> Result<(), NetworkError> {
    if !(MIN_PASSPHRASE_BYTES..=MAX_PASSPHRASE_BYTES).contains(&passphrase.len()) {
        return Err(NetworkError::PassphraseLength);
    }
    if !passphrase.bytes().all(|b| (0x20..=0x7E).contains(&b)) {
        return Err(NetworkError::PassphraseNonAscii);
    }
    Ok(())
}

impl Network {
    /// Returns whether this network matches [`Network::default`] (off, `"nactwin"`, Open).
    pub fn is_default(&self) -> bool {
        *self == Self::default()
    }

    /// Checks whether the SSID (and passphrase when WPA2) satisfy IEEE 802.11i rules.
    pub fn validate(&self) -> Result<(), NetworkError> {
        validate_ssid(&self.ssid)?;
        if let Security::Wpa2 { passphrase } = &self.security {
            validate_passphrase(passphrase)?;
        }
        Ok(())
    }

    /// The active access point when `enabled` and valid; `None` when off or invalid.
    pub fn active_ap(&self) -> Option<ActiveAp<'_>> {
        if !self.enabled || self.validate().is_err() {
            return None;
        }
        let passphrase = match &self.security {
            Security::Open => None,
            Security::Wpa2 { passphrase } => Some(passphrase.as_str()),
        };
        Some(ActiveAp { bssid: AP_BSSID, ssid: &self.ssid, passphrase })
    }
}

type Wake = Box<dyn Fn(&Network) -> bool + Send>;

struct ControlInner {
    network: Network,
    listener: Option<Wake>,
}

/// Live handle to the emulated chip's virtual Wi-Fi network, shared across UI and restarts.
#[derive(Clone)]
pub struct Control {
    inner: Arc<Mutex<ControlInner>>,
}

impl fmt::Debug for Control {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let network = self.get();
        f.debug_struct("Control").field("network", &network).finish()
    }
}

impl Default for Control {
    fn default() -> Self {
        Self::new(Network::default())
    }
}

impl Control {
    pub fn new(network: Network) -> Self {
        Self { inner: Arc::new(Mutex::new(ControlInner { network, listener: None })) }
    }

    /// Returns the currently configured virtual Wi-Fi network.
    pub fn get(&self) -> Network {
        self.inner.lock().expect("wifi control lock").network.clone()
    }

    /// Replaces the virtual Wi-Fi network configuration and notifies the live runner, if any.
    pub fn set(&self, network: Network) {
        let mut inner = self.inner.lock().expect("wifi control lock");
        if inner.network == network {
            return;
        }
        inner.network = network.clone();
        if let Some(wake) = &inner.listener
            && !wake(&network)
        {
            inner.listener = None;
        }
    }

    /// Registers the running chip loop's inbox sender and returns the current network snapshot.
    pub(crate) fn attach<E: Send + 'static>(
        &self,
        sender: mpsc::Sender<E>,
        map: fn(Network) -> E,
    ) -> Network {
        let mut inner = self.inner.lock().expect("wifi control lock");
        inner.listener = Some(Box::new(move |network| sender.send(map(network.clone())).is_ok()));
        inner.network.clone()
    }

    /// Clears the running chip loop's inbox sender on exit so no dead sender is retained.
    pub(crate) fn detach(&self) {
        self.inner.lock().expect("wifi control lock").listener = None;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_network_is_off_and_valid() {
        let network = Network::default();
        assert!(!network.enabled);
        assert_eq!(network.ssid, DEFAULT_SSID);
        assert_eq!(network.security, Security::Open);
        assert_eq!(network.validate(), Ok(()));
        assert!(network.active_ap().is_none());
    }

    #[test]
    fn validation_enforces_ieee_80211_bounds() {
        assert_eq!(validate_ssid(""), Err(NetworkError::EmptySsid));
        assert_eq!(validate_ssid(&"a".repeat(33)), Err(NetworkError::SsidTooLong));
        assert_eq!(validate_ssid("bad\nssid"), Err(NetworkError::SsidControlChar));
        assert_eq!(validate_ssid(&"a".repeat(32)), Ok(()));

        assert_eq!(validate_passphrase("short77"), Err(NetworkError::PassphraseLength));
        assert_eq!(validate_passphrase(&"x".repeat(64)), Err(NetworkError::PassphraseLength));
        assert_eq!(validate_passphrase("pass\tword"), Err(NetworkError::PassphraseNonAscii));
        assert_eq!(validate_passphrase("correcthorse"), Ok(()));
    }

    #[test]
    fn invalid_wpa2_passphrase_stays_out_of_range() {
        let bad = Network {
            enabled: true,
            ssid: "nactwin".into(),
            security: Security::Wpa2 { passphrase: "short".into() },
        };
        assert!(bad.active_ap().is_none());

        let good = Network {
            enabled: true,
            ssid: "nactwin".into(),
            security: Security::Wpa2 { passphrase: "example-pass".into() },
        };
        let ap = good.active_ap().expect("active AP");
        assert_eq!(ap.ssid, "nactwin");
        assert_eq!(ap.passphrase, Some("example-pass"));
    }

    #[test]
    fn control_notifies_attached_runner_on_change() {
        let control = Control::default();
        let (tx, rx) = mpsc::channel();
        let initial = control.attach(tx, |n| n);
        assert!(!initial.enabled);

        let on = Network { enabled: true, ..Network::default() };
        control.set(on.clone());
        assert_eq!(rx.try_recv().unwrap(), on);

        // Setting the exact same network is a no-op.
        control.set(on);
        assert!(rx.try_recv().is_err());
    }

    #[test]
    fn debug_redacts_passphrase_on_network_control_and_active_ap() {
        let secret = "super-secret-passphrase";
        let network = Network {
            enabled: true,
            ssid: "nactwin".into(),
            security: Security::Wpa2 { passphrase: secret.into() },
        };
        let control = Control::new(network.clone());
        let ap = network.active_ap().expect("active AP");

        for rendered in [format!("{network:?}"), format!("{control:?}"), format!("{ap:?}")] {
            assert!(!rendered.contains(secret), "passphrase leaked in Debug: {rendered}");
            assert!(rendered.contains("<redacted>"), "expected redaction marker in: {rendered}");
        }
    }
}
