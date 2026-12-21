//! IEEE 802.11i WPA2-PSK (RSN CCMP / AKM PSK) 4-way handshake authenticator.
//!
//! All cryptographic primitives come from RustCrypto (`pbkdf2`, `hmac`, `sha1`, `aes-kw`,
//! `subtle`). Once the supplicant (`wpa_supplicant`) completes M1–M4 and proves knowledge of the
//! passphrase-derived PMK, the controlled data port opens. A wrong passphrase fails M2/4 MIC
//! verification and causes the authenticator to tear down the association, matching a real AP.

use std::fmt;
use std::time::{Duration, Instant};

use aes_kw::KekAes128;
use hmac::{Hmac, Mac};
use pbkdf2::pbkdf2_hmac;
use sha1::Sha1;
use subtle::ConstantTimeEq;

/// Ethernet EtherType for IEEE 802.1X / EAPOL frames.
pub const ETHERTYPE_EAPOL: u16 = 0x888E;

/// RSN Information Element advertised by the virtual WPA2-PSK AP (CCMP group & pairwise, PSK AKM).
pub const RSN_IE: [u8; 22] = [
    0x30, 0x14, // Element ID 48 (RSN), length 20
    0x01, 0x00, // Version 1
    0x00, 0x0F, 0xAC, 0x04, // Group cipher: CCMP-128
    0x01, 0x00, // Pairwise cipher count: 1
    0x00, 0x0F, 0xAC, 0x04, // Pairwise cipher: CCMP-128
    0x01, 0x00, // AKM suite count: 1
    0x00, 0x0F, 0xAC, 0x02, // AKM suite: PSK
    0x00, 0x00, // RSN capabilities
];

const ETH_HEADER: usize = 14;
const EAPOL_HEADER: usize = 4;
const EAPOL_KEY_BODY: usize = 95;
const EAPOL_VERSION_2: u8 = 2;
const EAPOL_TYPE_KEY: u8 = 3;
const KEY_DESCRIPTOR_RSN: u8 = 2;

/// Key Information flags (IEEE 802.11-2012 Figure 11-24).
const KEY_INFO_VERSION_HMAC_SHA1_AES: u16 = 0x0002;
const KEY_INFO_PAIRWISE: u16 = 0x0008;
const KEY_INFO_INSTALL: u16 = 0x0040;
const KEY_INFO_ACK: u16 = 0x0080;
const KEY_INFO_MIC: u16 = 0x0100;
const KEY_INFO_SECURE: u16 = 0x0200;
const KEY_INFO_ENCRYPTED_KEY_DATA: u16 = 0x1000;

const KEY_INFO_M1: u16 = KEY_INFO_VERSION_HMAC_SHA1_AES | KEY_INFO_PAIRWISE | KEY_INFO_ACK;
const KEY_INFO_M2_REQUIRED: u16 = KEY_INFO_VERSION_HMAC_SHA1_AES | KEY_INFO_PAIRWISE | KEY_INFO_MIC;
const KEY_INFO_M3: u16 = KEY_INFO_VERSION_HMAC_SHA1_AES
    | KEY_INFO_PAIRWISE
    | KEY_INFO_INSTALL
    | KEY_INFO_ACK
    | KEY_INFO_MIC
    | KEY_INFO_SECURE
    | KEY_INFO_ENCRYPTED_KEY_DATA;
const KEY_INFO_M4_REQUIRED: u16 =
    KEY_INFO_VERSION_HMAC_SHA1_AES | KEY_INFO_PAIRWISE | KEY_INFO_MIC | KEY_INFO_SECURE;

/// Short delay before sending M1/4 so `wpa_supplicant` finishes processing `SIOCGIWAP`.
const INITIAL_DELAY: Duration = Duration::from_millis(50);
/// Retransmit interval for unanswered M1/4 or M3/4 frames.
const RETRY_INTERVAL: Duration = Duration::from_millis(600);
/// Maximum transmission attempts per message (matching IEEE 802.11i dot11RSNAConfigPairwiseUpdateCount).
const MAX_ATTEMPTS: u8 = 3;

/// Derives the 32-byte Pairwise Master Key (`PBKDF2-HMAC-SHA1`, 4096 iterations).
pub fn pmk(passphrase: &str, ssid: &[u8]) -> [u8; 32] {
    let mut out = [0u8; 32];
    pbkdf2_hmac::<Sha1>(passphrase.as_bytes(), ssid, 4096, &mut out);
    out
}

/// IEEE 802.11i PRF-X (`HMAC-SHA1`), writing `out.len()` pseudorandom bytes.
pub fn prf(key: &[u8], label: &[u8], data: &[u8], out: &mut [u8]) {
    let mut offset = 0usize;
    let mut counter = 0u8;
    while offset < out.len() {
        let mut mac = Hmac::<Sha1>::new_from_slice(key).expect("HMAC accepts any key length");
        mac.update(label);
        mac.update(&[0]);
        mac.update(data);
        mac.update(&[counter]);
        let block = mac.finalize().into_bytes();
        let take = (out.len() - offset).min(block.len());
        out[offset..offset + take].copy_from_slice(&block[..take]);
        offset += take;
        counter = counter.wrapping_add(1);
    }
}

/// Derived Pairwise Transient Key components for CCMP-128 (48 bytes total).
#[derive(Clone, Copy, PartialEq, Eq)]
pub struct Ptk {
    /// EAPOL-Key Confirmation Key (16 bytes, MIC).
    pub kck: [u8; 16],
    /// EAPOL-Key Encryption Key (16 bytes, AES Key Wrap).
    pub kek: [u8; 16],
    /// Temporal Key (16 bytes, CCMP).
    pub tk: [u8; 16],
}

impl fmt::Debug for Ptk {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Ptk")
            .field("kck", &"<redacted>")
            .field("kek", &"<redacted>")
            .field("tk", &"<redacted>")
            .finish()
    }
}

/// Derives the 48-byte CCMP-128 PTK via IEEE 802.11i PRF-384.
pub fn derive_ptk(
    pmk: &[u8; 32],
    aa: [u8; 6],
    spa: [u8; 6],
    anonce: [u8; 32],
    snonce: [u8; 32],
) -> Ptk {
    let (mac_lo, mac_hi) = if aa <= spa { (aa, spa) } else { (spa, aa) };
    let (nonce_lo, nonce_hi) = if anonce <= snonce { (anonce, snonce) } else { (snonce, anonce) };
    let mut data = [0u8; 76];
    data[0..6].copy_from_slice(&mac_lo);
    data[6..12].copy_from_slice(&mac_hi);
    data[12..44].copy_from_slice(&nonce_lo);
    data[44..76].copy_from_slice(&nonce_hi);
    let mut raw = [0u8; 48];
    prf(pmk, b"Pairwise key expansion", &data, &mut raw);
    Ptk {
        kck: raw[0..16].try_into().expect("16 bytes"),
        kek: raw[16..32].try_into().expect("16 bytes"),
        tk: raw[32..48].try_into().expect("16 bytes"),
    }
}

/// Computes the 16-byte EAPOL-Key MIC (`HMAC-SHA1-128`, key descriptor version 2).
pub fn eapol_mic(kck: &[u8; 16], eapol_with_zero_mic: &[u8]) -> [u8; 16] {
    let mut mac = Hmac::<Sha1>::new_from_slice(kck).expect("HMAC accepts any key length");
    mac.update(eapol_with_zero_mic);
    let digest = mac.finalize().into_bytes();
    digest[..16].try_into().expect("16 bytes")
}

/// Wraps EAPOL Key Data with RFC 3394 AES-128 Key Wrap (applying IEEE 802.11i 0xDD padding).
pub fn wrap_key_data(kek: &[u8; 16], plaintext: &[u8]) -> Vec<u8> {
    let mut padded = plaintext.to_vec();
    let rem = padded.len() % 8;
    if padded.len() < 16 || rem != 0 {
        padded.push(0xDD);
        while padded.len() < 16 || !padded.len().is_multiple_of(8) {
            padded.push(0x00);
        }
    }
    let mut out = vec![0u8; padded.len() + 8];
    KekAes128::from(*kek)
        .wrap(&padded, &mut out)
        .expect("padded length is >= 16 and multiple of 8");
    out
}

/// Builds the M3/4 Key Data payload: RSN IE followed by the GTK KDE (Key ID 1).
fn m3_key_data(kek: &[u8; 16], gtk: &[u8; 16]) -> Vec<u8> {
    let mut plain = Vec::with_capacity(RSN_IE.len() + 24);
    plain.extend_from_slice(&RSN_IE);
    // GTK KDE: type 0xDD, len 22, OUI 00-0F-AC, data type 1 (GTK), key_id=1, reserved=0, GTK[16].
    plain.extend_from_slice(&[0xDD, 22, 0x00, 0x0F, 0xAC, 0x01, 0x01, 0x00]);
    plain.extend_from_slice(gtk);
    wrap_key_data(kek, &plain)
}

/// Fields for building an Ethernet-encapsulated EAPOL-Key frame.
struct EapolFrame<'a> {
    dst: [u8; 6],
    src: [u8; 6],
    key_info: u16,
    key_length: u16,
    replay_counter: u64,
    nonce: &'a [u8; 32],
    key_data: &'a [u8],
    kck: Option<&'a [u8; 16]>,
}

/// Builds a complete Ethernet frame carrying an EAPOL-Key packet, signing it if `kck` is given.
fn build_eapol_frame(params: EapolFrame<'_>) -> Vec<u8> {
    let body_len = EAPOL_KEY_BODY + params.key_data.len();
    let mut frame = vec![0u8; ETH_HEADER + EAPOL_HEADER + body_len];
    frame[0..6].copy_from_slice(&params.dst);
    frame[6..12].copy_from_slice(&params.src);
    frame[12..14].copy_from_slice(&ETHERTYPE_EAPOL.to_be_bytes());
    let eapol = &mut frame[ETH_HEADER..];
    eapol[0] = EAPOL_VERSION_2;
    eapol[1] = EAPOL_TYPE_KEY;
    eapol[2..4].copy_from_slice(&(body_len as u16).to_be_bytes());
    eapol[4] = KEY_DESCRIPTOR_RSN;
    eapol[5..7].copy_from_slice(&params.key_info.to_be_bytes());
    eapol[7..9].copy_from_slice(&params.key_length.to_be_bytes());
    eapol[9..17].copy_from_slice(&params.replay_counter.to_be_bytes());
    eapol[17..49].copy_from_slice(params.nonce);
    // key_iv (49..65), key_rsc (65..73), key_id (73..81), key_mic (81..97) start zeroed.
    eapol[97..99].copy_from_slice(&(params.key_data.len() as u16).to_be_bytes());
    eapol[99..99 + params.key_data.len()].copy_from_slice(params.key_data);
    if let Some(kck) = params.kck {
        let mic = eapol_mic(kck, eapol);
        eapol[81..97].copy_from_slice(&mic);
    }
    frame
}

/// Parsed fields of a station-sent EAPOL-Key frame (M2/4 or M4/4).
struct ParsedEapolKey<'a> {
    key_info: u16,
    replay_counter: u64,
    nonce: [u8; 32],
    mic: [u8; 16],
    key_data_len: usize,
    eapol_bytes: &'a [u8],
}

fn parse_eapol_key(eth_frame: &[u8]) -> Option<ParsedEapolKey<'_>> {
    if eth_frame.len() < ETH_HEADER + EAPOL_HEADER + EAPOL_KEY_BODY {
        return None;
    }
    let ethertype = u16::from_be_bytes([eth_frame[12], eth_frame[13]]);
    if ethertype != ETHERTYPE_EAPOL {
        return None;
    }
    let eapol = &eth_frame[ETH_HEADER..];
    if (eapol[0] != 1 && eapol[0] != 2) || eapol[1] != EAPOL_TYPE_KEY {
        return None;
    }
    let body_len = u16::from_be_bytes([eapol[2], eapol[3]]) as usize;
    if body_len < EAPOL_KEY_BODY || eapol.len() < EAPOL_HEADER + body_len {
        return None;
    }
    let eapol_bytes = &eapol[..EAPOL_HEADER + body_len];
    if eapol_bytes[4] != KEY_DESCRIPTOR_RSN {
        return None;
    }
    let key_info = u16::from_be_bytes([eapol_bytes[5], eapol_bytes[6]]);
    let replay_counter = u64::from_be_bytes(eapol_bytes[9..17].try_into().ok()?);
    let nonce: [u8; 32] = eapol_bytes[17..49].try_into().ok()?;
    let mic: [u8; 16] = eapol_bytes[81..97].try_into().ok()?;
    let key_data_len = u16::from_be_bytes([eapol_bytes[97], eapol_bytes[98]]) as usize;
    if EAPOL_HEADER + EAPOL_KEY_BODY + key_data_len > eapol_bytes.len() {
        return None;
    }
    Some(ParsedEapolKey { key_info, replay_counter, nonce, mic, key_data_len, eapol_bytes })
}

fn verify_mic(kck: &[u8; 16], parsed: &ParsedEapolKey<'_>) -> bool {
    let mut zeroed = parsed.eapol_bytes.to_vec();
    zeroed[81..97].fill(0);
    let expected = eapol_mic(kck, &zeroed);
    bool::from(expected.ct_eq(&parsed.mic))
}

/// Output of one step of the 4-way handshake authenticator.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Step {
    /// EAPOL-Key Ethernet frame to deliver to the station (`unifi0`), if any.
    pub send: Option<Vec<u8>>,
    /// Handshake succeeded: open the controlled data port.
    pub authorized: bool,
    /// Handshake failed (wrong passphrase or timeout): deauthenticate the station.
    pub failed: bool,
    /// Diagnostic notice for the CSR log.
    pub notice: Option<String>,
}

#[derive(Clone, Debug)]
enum Phase {
    WaitingStart { due: Instant },
    WaitingM2 { attempt: u8, min_replay: u64, due: Instant, mic_mismatch: bool },
    WaitingM4 { ptk: Ptk, attempt: u8, min_replay: u64, due: Instant },
    Authorized,
    Failed,
}

/// Stateful WPA2-PSK 4-way handshake authenticator for one station association.
#[derive(Clone)]
pub struct Handshake {
    aa: [u8; 6],
    spa: [u8; 6],
    pmk: [u8; 32],
    anonce: [u8; 32],
    gtk: [u8; 16],
    replay_counter: u64,
    phase: Phase,
}

impl fmt::Debug for Handshake {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Handshake")
            .field("aa", &self.aa)
            .field("spa", &self.spa)
            .field("pmk", &"<redacted>")
            .field("gtk", &"<redacted>")
            .field("replay_counter", &self.replay_counter)
            .field("phase", &self.phase)
            .finish()
    }
}

impl Handshake {
    /// Starts a new 4-way handshake using fresh OS randomness for ANonce and GTK.
    pub fn start(aa: [u8; 6], spa: [u8; 6], pmk: [u8; 32], now: Instant) -> Self {
        let mut anonce = [0u8; 32];
        let mut gtk = [0u8; 16];
        getrandom::fill(&mut anonce).expect("OS random source");
        getrandom::fill(&mut gtk).expect("OS random source");
        Self::with_material(aa, spa, pmk, anonce, gtk, now)
    }

    /// Starts a handshake with explicit ANonce and GTK (for deterministic tests).
    pub fn with_material(
        aa: [u8; 6],
        spa: [u8; 6],
        pmk: [u8; 32],
        anonce: [u8; 32],
        gtk: [u8; 16],
        now: Instant,
    ) -> Self {
        Self {
            aa,
            spa,
            pmk,
            anonce,
            gtk,
            replay_counter: 0,
            phase: Phase::WaitingStart { due: now + INITIAL_DELAY },
        }
    }

    pub fn deadline(&self) -> Option<Instant> {
        match self.phase {
            Phase::WaitingStart { due }
            | Phase::WaitingM2 { due, .. }
            | Phase::WaitingM4 { due, .. } => Some(due),
            Phase::Authorized | Phase::Failed => None,
        }
    }

    pub fn is_authorized(&self) -> bool {
        matches!(self.phase, Phase::Authorized)
    }

    /// Runs the handshake timer when `now` reaches [`Self::deadline`].
    pub fn timer(&mut self, now: Instant) -> Step {
        match self.phase {
            Phase::WaitingStart { due } if now >= due => {
                let frame = self.next_m1_frame();
                self.phase = Phase::WaitingM2 {
                    attempt: 1,
                    min_replay: self.replay_counter,
                    due: now + RETRY_INTERVAL,
                    mic_mismatch: false,
                };
                Step {
                    send: Some(frame),
                    notice: Some("WPA2: sent EAPOL-Key M1/4".into()),
                    ..Step::default()
                }
            }
            Phase::WaitingM2 { attempt, min_replay, due, mic_mismatch } if now >= due => {
                if attempt >= MAX_ATTEMPTS {
                    self.phase = Phase::Failed;
                    let reason = if mic_mismatch {
                        "WPA2: 4-way handshake failed (wrong passphrase / MIC mismatch)"
                    } else {
                        "WPA2: 4-way handshake timed out waiting for M2/4"
                    };
                    Step { failed: true, notice: Some(reason.into()), ..Step::default() }
                } else {
                    let frame = self.next_m1_frame();
                    self.phase = Phase::WaitingM2 {
                        attempt: attempt + 1,
                        min_replay,
                        due: now + RETRY_INTERVAL,
                        mic_mismatch,
                    };
                    Step {
                        send: Some(frame),
                        notice: Some(format!(
                            "WPA2: resent EAPOL-Key M1/4 (attempt {})",
                            attempt + 1
                        )),
                        ..Step::default()
                    }
                }
            }
            Phase::WaitingM4 { ptk, attempt, min_replay, due } if now >= due => {
                if attempt >= MAX_ATTEMPTS {
                    self.phase = Phase::Failed;
                    Step {
                        failed: true,
                        notice: Some("WPA2: 4-way handshake timed out waiting for M4/4".into()),
                        ..Step::default()
                    }
                } else {
                    let frame = self.next_m3_frame(&ptk);
                    self.phase = Phase::WaitingM4 {
                        ptk,
                        attempt: attempt + 1,
                        min_replay,
                        due: now + RETRY_INTERVAL,
                    };
                    Step {
                        send: Some(frame),
                        notice: Some(format!(
                            "WPA2: resent EAPOL-Key M3/4 (attempt {})",
                            attempt + 1
                        )),
                        ..Step::default()
                    }
                }
            }
            _ => Step::default(),
        }
    }

    /// Processes an incoming EAPOL Ethernet frame from the station.
    pub fn receive(&mut self, eth_frame: &[u8], now: Instant) -> Step {
        let Some(parsed) = parse_eapol_key(eth_frame) else {
            return Step::default();
        };
        match self.phase {
            Phase::WaitingM2 { attempt, min_replay, due, .. } => {
                let version = parsed.key_info & 0x0007;
                let has_req = (parsed.key_info & KEY_INFO_M2_REQUIRED) == KEY_INFO_M2_REQUIRED;
                let forbidden = KEY_INFO_ACK | KEY_INFO_INSTALL | KEY_INFO_SECURE;
                if version != KEY_INFO_VERSION_HMAC_SHA1_AES
                    || !has_req
                    || (parsed.key_info & forbidden) != 0
                    || !(min_replay..=self.replay_counter).contains(&parsed.replay_counter)
                    || parsed.key_data_len == 0
                {
                    return Step::default();
                }
                let ptk = derive_ptk(&self.pmk, self.aa, self.spa, self.anonce, parsed.nonce);
                if !verify_mic(&ptk.kck, &parsed) {
                    self.phase = Phase::WaitingM2 { attempt, min_replay, due, mic_mismatch: true };
                    return Step {
                        notice: Some("WPA2: rejected M2/4 (MIC mismatch: wrong passphrase)".into()),
                        ..Step::default()
                    };
                }
                let m3 = self.next_m3_frame(&ptk);
                self.phase = Phase::WaitingM4 {
                    ptk,
                    attempt: 1,
                    min_replay: self.replay_counter,
                    due: now + RETRY_INTERVAL,
                };
                Step {
                    send: Some(m3),
                    notice: Some("WPA2: verified M2/4, sent EAPOL-Key M3/4".into()),
                    ..Step::default()
                }
            }
            Phase::WaitingM4 { ptk, min_replay, .. } => {
                let version = parsed.key_info & 0x0007;
                let has_req = (parsed.key_info & KEY_INFO_M4_REQUIRED) == KEY_INFO_M4_REQUIRED;
                let forbidden = KEY_INFO_ACK | KEY_INFO_INSTALL;
                if version != KEY_INFO_VERSION_HMAC_SHA1_AES
                    || !has_req
                    || (parsed.key_info & forbidden) != 0
                    || !(min_replay..=self.replay_counter).contains(&parsed.replay_counter)
                {
                    return Step::default();
                }
                if !verify_mic(&ptk.kck, &parsed) {
                    return Step {
                        notice: Some("WPA2: rejected M4/4 (MIC mismatch)".into()),
                        ..Step::default()
                    };
                }
                self.phase = Phase::Authorized;
                Step {
                    authorized: true,
                    notice: Some("WPA2: 4-way handshake complete, port authorized".into()),
                    ..Step::default()
                }
            }
            _ => Step::default(),
        }
    }

    fn next_m1_frame(&mut self) -> Vec<u8> {
        self.replay_counter += 1;
        build_eapol_frame(EapolFrame {
            dst: self.spa,
            src: self.aa,
            key_info: KEY_INFO_M1,
            key_length: 16,
            replay_counter: self.replay_counter,
            nonce: &self.anonce,
            key_data: &[],
            kck: None,
        })
    }

    fn next_m3_frame(&mut self, ptk: &Ptk) -> Vec<u8> {
        self.replay_counter += 1;
        let wrapped = m3_key_data(&ptk.kek, &self.gtk);
        build_eapol_frame(EapolFrame {
            dst: self.spa,
            src: self.aa,
            key_info: KEY_INFO_M3,
            key_length: 16,
            replay_counter: self.replay_counter,
            nonce: &self.anonce,
            key_data: &wrapped,
            kck: Some(&ptk.kck),
        })
    }
}

#[cfg(test)]
pub(crate) fn supplicant_m2(
    m1_frame: &[u8],
    aa: [u8; 6],
    spa: [u8; 6],
    passphrase: &str,
    ssid: &[u8],
    snonce: [u8; 32],
) -> (Vec<u8>, Ptk) {
    let m1 = parse_eapol_key(m1_frame).expect("valid M1/4");
    let sta_pmk = pmk(passphrase, ssid);
    let sta_ptk = derive_ptk(&sta_pmk, aa, spa, m1.nonce, snonce);
    let m2 = build_eapol_frame(EapolFrame {
        dst: aa,
        src: spa,
        key_info: KEY_INFO_M2_REQUIRED,
        key_length: 0,
        replay_counter: m1.replay_counter,
        nonce: &snonce,
        key_data: &RSN_IE,
        kck: Some(&sta_ptk.kck),
    });
    (m2, sta_ptk)
}

#[cfg(test)]
pub(crate) fn supplicant_m4(m3_frame: &[u8], aa: [u8; 6], spa: [u8; 6], ptk: &Ptk) -> Vec<u8> {
    let m3 = parse_eapol_key(m3_frame).expect("valid M3/4");
    assert!(verify_mic(&ptk.kck, &m3), "M3/4 MIC must verify under station KCK");
    build_eapol_frame(EapolFrame {
        dst: aa,
        src: spa,
        key_info: KEY_INFO_M4_REQUIRED,
        key_length: 0,
        replay_counter: m3.replay_counter,
        nonce: &[0; 32],
        key_data: &[],
        kck: Some(&ptk.kck),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn hex(bytes: &[u8]) -> String {
        bytes.iter().map(|b| format!("{b:02x}")).collect()
    }

    /// Official IEEE 802.11-2012 Annex M.4.2 / RFC 6070 PBKDF2-HMAC-SHA1 PSK test vectors.
    #[test]
    fn pmk_matches_ieee_80211_annex_m_vectors() {
        assert_eq!(
            hex(&pmk("password", b"IEEE")),
            "f42c6fc52df0ebef9ebb4b90b38a5f902e83fe1b135a70e23aed762e9710a12e"
        );
        assert_eq!(
            hex(&pmk("ThisIsAPassword", b"ThisIsASSID")),
            "0dc0d6eb90555ed6419756b9a15ec3e3209b63df707dd508d14581f8982721af"
        );
    }

    /// Official IEEE 802.11-2012 Annex M.4.1 PRF-384 full 48-byte test vector.
    #[test]
    fn prf_matches_ieee_80211_annex_m_vector() {
        let key = [0x0Bu8; 20];
        let mut out = [0u8; 48];
        prf(&key, b"prefix", b"Hi There", &mut out);
        assert_eq!(
            hex(&out),
            "bcd4c650b30b9684951829e0d75f9d54b862175ed9f00606e17d8da35402ffee75df78c3d31e0f889f012120c0862beb"
        );
    }

    /// Known-answer CCMP-128 PTK (KCK / KEK / TK) from IEEE 802.11-2012 Annex M.4.2 PMK,
    /// plus MAC/nonce ordering symmetry.
    #[test]
    fn ptk_matches_known_answer_vector() {
        let key = pmk("ThisIsAPassword", b"ThisIsASSID");
        let aa = [0xA0, 0xA1, 0xA1, 0xA2, 0xA3, 0xA4];
        let spa = [0xB0, 0xB1, 0xB2, 0xB3, 0xB4, 0xB5];
        let anonce: [u8; 32] = [
            0xE0, 0xE1, 0xE2, 0xE3, 0xE4, 0xE5, 0xE6, 0xE7, 0xE8, 0xE9, 0xF0, 0xF1, 0xF2, 0xF3,
            0xF4, 0xF5, 0xF6, 0xF7, 0xF8, 0xF9, 0xFA, 0xFB, 0xFC, 0xFD, 0xFE, 0xFF, 0x00, 0x01,
            0x02, 0x03, 0x04, 0x05,
        ];
        let snonce: [u8; 32] = [
            0xC0, 0xC1, 0xC2, 0xC3, 0xC4, 0xC5, 0xC6, 0xC7, 0xC8, 0xC9, 0xD0, 0xD1, 0xD2, 0xD3,
            0xD4, 0xD5, 0xD6, 0xD7, 0xD8, 0xD9, 0xDA, 0xDB, 0xDC, 0xDD, 0xDE, 0xDF, 0xE0, 0xE1,
            0xE2, 0xE3, 0xE4, 0xE5,
        ];
        let ptk = derive_ptk(&key, aa, spa, anonce, snonce);
        assert_eq!(hex(&ptk.kck), "2ac77a74ddfdfd60c5398c0d4dfa78c0");
        assert_eq!(hex(&ptk.kek), "43c5adf908c933acf959729623230ea1");
        assert_eq!(hex(&ptk.tk), "b1d3b38f755dba5e7f22f0cd7f43fbd2");
        assert_eq!(ptk, derive_ptk(&key, spa, aa, snonce, anonce));
    }

    /// Fixed EAPOL-Key M2/4 HMAC-SHA1-128 MIC known-answer vector and 1-bit tamper rejection.
    #[test]
    fn eapol_mic_matches_known_answer_vector() {
        let key = pmk("ThisIsAPassword", b"ThisIsASSID");
        let aa = [0xA0, 0xA1, 0xA1, 0xA2, 0xA3, 0xA4];
        let spa = [0xB0, 0xB1, 0xB2, 0xB3, 0xB4, 0xB5];
        let anonce: [u8; 32] = [
            0xE0, 0xE1, 0xE2, 0xE3, 0xE4, 0xE5, 0xE6, 0xE7, 0xE8, 0xE9, 0xF0, 0xF1, 0xF2, 0xF3,
            0xF4, 0xF5, 0xF6, 0xF7, 0xF8, 0xF9, 0xFA, 0xFB, 0xFC, 0xFD, 0xFE, 0xFF, 0x00, 0x01,
            0x02, 0x03, 0x04, 0x05,
        ];
        let snonce: [u8; 32] = [
            0xC0, 0xC1, 0xC2, 0xC3, 0xC4, 0xC5, 0xC6, 0xC7, 0xC8, 0xC9, 0xD0, 0xD1, 0xD2, 0xD3,
            0xD4, 0xD5, 0xD6, 0xD7, 0xD8, 0xD9, 0xDA, 0xDB, 0xDC, 0xDD, 0xDE, 0xDF, 0xE0, 0xE1,
            0xE2, 0xE3, 0xE4, 0xE5,
        ];
        let ptk = derive_ptk(&key, aa, spa, anonce, snonce);
        let mut frame = build_eapol_frame(EapolFrame {
            dst: aa,
            src: spa,
            key_info: KEY_INFO_M2_REQUIRED,
            key_length: 0,
            replay_counter: 1,
            nonce: &snonce,
            key_data: &RSN_IE,
            kck: Some(&ptk.kck),
        });
        let parsed = parse_eapol_key(&frame).expect("valid M2/4");
        assert_eq!(hex(&parsed.mic), "b9fd976067861e6c42f6eb63c0579930");
        assert!(verify_mic(&ptk.kck, &parsed));

        // Flipping one bit in the signed payload must fail MIC verification.
        frame[ETH_HEADER + 16] ^= 0x01;
        let tampered = parse_eapol_key(&frame).expect("still parses");
        assert!(!verify_mic(&ptk.kck, &tampered));
    }

    /// Official RFC 3394 Section 4.1 AES-128 Key Wrap vector.
    #[test]
    fn aes_key_wrap_matches_rfc_3394_vector() {
        let kek: [u8; 16] = [
            0x00, 0x01, 0x02, 0x03, 0x04, 0x05, 0x06, 0x07, 0x08, 0x09, 0x0A, 0x0B, 0x0C, 0x0D,
            0x0E, 0x0F,
        ];
        let plain: [u8; 16] = [
            0x00, 0x11, 0x22, 0x33, 0x44, 0x55, 0x66, 0x77, 0x88, 0x99, 0xAA, 0xBB, 0xCC, 0xDD,
            0xEE, 0xFF,
        ];
        assert_eq!(
            hex(&wrap_key_data(&kek, &plain)),
            "1fa68b0a8112b447aef34bd8fb5a7b829d3e862371d2cfe5"
        );
    }

    /// Simulated supplicant completes M1–M4 with the right passphrase and unwraps the GTK.
    #[test]
    fn four_way_handshake_succeeds_with_matching_passphrase() {
        let aa = [0x02, 0x4E, 0x41, 0x43, 0x57, 0x01];
        let spa = [0x10, 0x53, 0x00, 0x5E, 0x00, 0x00];
        let ap_pmk = pmk("correcthorse", b"nactwin");
        let anonce = [0x33; 32];
        let snonce = [0x44; 32];
        let gtk = [0x77; 16];
        let t0 = Instant::now();

        let mut hs = Handshake::with_material(aa, spa, ap_pmk, anonce, gtk, t0);
        let t1 = hs.deadline().unwrap();
        let s1 = hs.timer(t1);
        let m1 = s1.send.expect("M1");
        let parsed_m1 = parse_eapol_key(&m1).unwrap();
        assert_eq!(parsed_m1.nonce, anonce);
        assert_eq!(parsed_m1.replay_counter, 1);

        let sta_ptk = derive_ptk(&ap_pmk, aa, spa, parsed_m1.nonce, snonce);
        let m2 = build_eapol_frame(EapolFrame {
            dst: aa,
            src: spa,
            key_info: KEY_INFO_M2_REQUIRED,
            key_length: 0,
            replay_counter: 1,
            nonce: &snonce,
            key_data: &RSN_IE,
            kck: Some(&sta_ptk.kck),
        });
        let s2 = hs.receive(&m2, t1);
        let m3 = s2.send.expect("M3");
        let parsed_m3 = parse_eapol_key(&m3).unwrap();
        assert!(verify_mic(&sta_ptk.kck, &parsed_m3));
        // Unwrap M3 key data and confirm RSN IE + GTK match.
        let encrypted = &parsed_m3.eapol_bytes[99..99 + parsed_m3.key_data_len];
        let mut unwrapped = vec![0u8; encrypted.len() - 8];
        KekAes128::from(sta_ptk.kek).unwrap(encrypted, &mut unwrapped).unwrap();
        assert_eq!(&unwrapped[..RSN_IE.len()], &RSN_IE);
        assert_eq!(&unwrapped[RSN_IE.len() + 8..RSN_IE.len() + 24], &gtk);

        let m4 = build_eapol_frame(EapolFrame {
            dst: aa,
            src: spa,
            key_info: KEY_INFO_M4_REQUIRED,
            key_length: 0,
            replay_counter: 2,
            nonce: &[0; 32],
            key_data: &[],
            kck: Some(&sta_ptk.kck),
        });
        let s4 = hs.receive(&m4, t1);
        assert!(s4.authorized);
        assert!(!s4.failed);
        assert!(hs.is_authorized());
        assert!(hs.deadline().is_none());
    }

    /// A wrong passphrase fails M2/4 MIC verification and ends the handshake cleanly.
    #[test]
    fn wrong_passphrase_fails_mic_and_deauthenticates() {
        let aa = [0x02, 0x4E, 0x41, 0x43, 0x57, 0x01];
        let spa = [0x10, 0x53, 0x00, 0x5E, 0x00, 0x00];
        let ap_pmk = pmk("right-passphrase", b"nactwin");
        let wrong_pmk = pmk("wrong-passphrase", b"nactwin");
        let anonce = [0x33; 32];
        let snonce = [0x44; 32];
        let t0 = Instant::now();

        let mut hs = Handshake::with_material(aa, spa, ap_pmk, anonce, [0x77; 16], t0);
        let t1 = hs.deadline().unwrap();
        let m1 = hs.timer(t1).send.unwrap();
        let parsed_m1 = parse_eapol_key(&m1).unwrap();
        let wrong_ptk = derive_ptk(&wrong_pmk, aa, spa, parsed_m1.nonce, snonce);
        let bad_m2 = build_eapol_frame(EapolFrame {
            dst: aa,
            src: spa,
            key_info: KEY_INFO_M2_REQUIRED,
            key_length: 0,
            replay_counter: 1,
            nonce: &snonce,
            key_data: &RSN_IE,
            kck: Some(&wrong_ptk.kck),
        });
        let reply = hs.receive(&bad_m2, t1);
        assert!(reply.send.is_none());
        assert!(!reply.authorized);
        assert!(!hs.is_authorized());

        // Exhaust retries -> handshake fails with wrong-passphrase notice.
        let mut last = Step::default();
        for _ in 0..MAX_ATTEMPTS {
            let now = hs.deadline().unwrap();
            last = hs.timer(now);
        }
        assert!(last.failed);
        assert!(last.notice.as_deref().unwrap_or("").contains("wrong passphrase"));
    }

    /// Retransmitted M3/4 increments KeyReplayCounter per IEEE 802.11i §11.6.6.3 and accepts M4/4.
    #[test]
    fn m3_retransmission_increments_replay_counter() {
        let aa = [0x02, 0x4E, 0x41, 0x43, 0x57, 0x01];
        let spa = [0x10, 0x53, 0x00, 0x5E, 0x00, 0x00];
        let ap_pmk = pmk("correcthorse", b"nactwin");
        let anonce = [0x33; 32];
        let snonce = [0x44; 32];
        let t0 = Instant::now();

        let mut hs = Handshake::with_material(aa, spa, ap_pmk, anonce, [0x77; 16], t0);
        let t1 = hs.deadline().unwrap();
        let m1_a_frame = hs.timer(t1).send.unwrap();
        let m1_a = parse_eapol_key(&m1_a_frame).unwrap();
        assert_eq!(m1_a.replay_counter, 1);
        let t2 = hs.deadline().unwrap();
        let m1_b_frame = hs.timer(t2).send.unwrap();
        let m1_b = parse_eapol_key(&m1_b_frame).unwrap();
        assert_eq!(m1_b.replay_counter, 2);

        let sta_ptk = derive_ptk(&ap_pmk, aa, spa, anonce, snonce);
        let m2 = build_eapol_frame(EapolFrame {
            dst: aa,
            src: spa,
            key_info: KEY_INFO_M2_REQUIRED,
            key_length: 0,
            replay_counter: 2,
            nonce: &snonce,
            key_data: &RSN_IE,
            kck: Some(&sta_ptk.kck),
        });
        let m3_a_frame = hs.receive(&m2, t2).send.unwrap();
        let m3_a = parse_eapol_key(&m3_a_frame).unwrap();
        assert_eq!(m3_a.replay_counter, 3);

        // Simulate lost M4/4 -> M3/4 retry must carry incremented replay counter 4.
        let t3 = hs.deadline().unwrap();
        let m3_b_frame = hs.timer(t3).send.unwrap();
        let m3_b = parse_eapol_key(&m3_b_frame).unwrap();
        assert_eq!(m3_b.replay_counter, 4);

        let m4 = build_eapol_frame(EapolFrame {
            dst: aa,
            src: spa,
            key_info: KEY_INFO_M4_REQUIRED,
            key_length: 0,
            replay_counter: 4,
            nonce: &[0; 32],
            key_data: &[],
            kck: Some(&sta_ptk.kck),
        });
        assert!(hs.receive(&m4, t3).authorized);
    }

    /// Arbitrary truncated or garbage EAPOL frames never panic.
    #[test]
    fn malformed_frames_are_ignored_safely() {
        let t0 = Instant::now();
        let mut hs = Handshake::with_material([1; 6], [2; 6], [3; 32], [4; 32], [5; 16], t0);
        let t1 = hs.deadline().unwrap();
        let _ = hs.timer(t1);
        for len in 0..160 {
            let mut frame = vec![0xFFu8; len];
            if len >= 14 {
                frame[12] = 0x88;
                frame[13] = 0x8E;
            }
            let step = hs.receive(&frame, t1);
            assert!(!step.authorized);
        }
    }
}
