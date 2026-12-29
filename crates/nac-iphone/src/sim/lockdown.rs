//! The services behind a simulated iPhone's multiplexor: lockdown, and the way to carkit.

use std::collections::VecDeque;
use std::io::{Read, Write};
use std::sync::{Arc, OnceLock};

use plist::{Dictionary, Value};
use rand_core::OsRng;
use rsa::RsaPrivateKey;
use rsa::pkcs1::EncodeRsaPublicKey;
use rsa::pkcs8::{EncodePrivateKey, LineEnding};
use rustls::client::danger::HandshakeSignatureValid;
use rustls::crypto::{aws_lc_rs, verify_tls12_signature, verify_tls13_signature};
use rustls::pki_types::pem::PemObject;
use rustls::pki_types::{CertificateDer, PrivatePkcs8KeyDer, UnixTime};
use rustls::server::danger::{ClientCertVerified, ClientCertVerifier};
use rustls::{
    DigitallySignedStruct, DistinguishedName, ServerConfig, ServerConnection, SignatureScheme,
};

use crate::pairing::Pairing;

const LOCKDOWN_PORT: u16 = 62078;
const CARKIT_PORT: u16 = 50001;

/// What the iPhone remembers: its key, and the host it is paired with.
pub(super) struct Trust {
    key: RsaPrivateKey,
    /// How often it still has to be asked until its user has tapped Trust.
    pub asks: u32,
    host: Option<Host>,
    /// Whether its user has tapped Don't Trust.
    pub is_denied: bool,
    /// The errors with which the next requests for its key or a session are refused.
    pub refusals: VecDeque<&'static str>,
}

struct Host {
    id: String,
    root: CertificateDer<'static>,
    device: CertificateDer<'static>,
}

impl Host {
    /// Its certificates are in PEM.
    fn new(id: &str, root: &[u8], device: &[u8]) -> Self {
        let certificate = |pem| CertificateDer::from_pem_slice(pem).expect("a certificate in PEM");
        Self { id: id.to_owned(), root: certificate(root), device: certificate(device) }
    }
}

impl Trust {
    /// All simulated iPhones have the same key: making one takes long.
    pub fn new() -> Self {
        static KEY: OnceLock<RsaPrivateKey> = OnceLock::new();
        let key = KEY.get_or_init(|| RsaPrivateKey::new(&mut OsRng, 2048).expect("a key")).clone();
        Self { key, asks: 1, host: None, is_denied: false, refusals: VecDeque::new() }
    }

    /// Pairs with a host without asking anybody; it is the same one each time.
    pub fn pair(&mut self) -> &'static Pairing {
        static PAIRING: OnceLock<Pairing> = OnceLock::new();
        let pairing =
            PAIRING.get_or_init(|| Pairing::new(&self.public_key()).expect("the host's keys"));
        self.host = Some(Host::new(
            &pairing.host_id,
            pairing.root_certificate.as_ref(),
            pairing.device_certificate.as_ref(),
        ));
        pairing
    }

    fn public_key(&self) -> Vec<u8> {
        self.key.to_public_key().to_pkcs1_pem(LineEnding::LF).expect("a key").into_bytes()
    }

    /// The iPhone's end of TLS with its host, which has to show the root certificate it paired
    /// with.
    fn server(&self) -> ServerConnection {
        let host = self.host.as_ref().expect("TLS starts after pairing");
        let key = self.key.to_pkcs8_der().expect("an encodable key");
        let config = ServerConfig::builder_with_provider(Arc::new(aws_lc_rs::default_provider()))
            .with_safe_default_protocol_versions()
            .expect("the provider's versions")
            .with_client_cert_verifier(Arc::new(PairedHost(host.root.clone())))
            .with_single_cert(
                vec![host.device.clone()],
                PrivatePkcs8KeyDer::from(key.as_bytes().to_vec()).into(),
            )
            .expect("the pairing's certificate is for the iPhone's key");
        ServerConnection::new(Arc::new(config)).expect("a good configuration")
    }

    fn answer(&mut self, request: &Dictionary) -> Dictionary {
        let text = |name: &str| request.get(name).and_then(Value::as_string).unwrap_or_default();
        let error = |error: &str| Dictionary::from_iter([("Error", error)]);
        match text("Request") {
            "GetValue" | "StartSession" if !self.refusals.is_empty() => {
                error(self.refusals.pop_front().expect("a refusal"))
            }
            "GetValue" if text("Key") == "DevicePublicKey" => {
                Dictionary::from_iter([("Value", Value::Data(self.public_key()))])
            }
            "SetValue" if text("Key") == "UntrustedHostBUID" => Dictionary::new(),
            "Pair" if self.is_denied => error("UserDeniedPairing"),
            "Pair" if self.asks > 0 => {
                self.asks -= 1;
                error("PairingDialogResponsePending")
            }
            "Pair" => {
                let record = request
                    .get("PairRecord")
                    .and_then(Value::as_dictionary)
                    .expect("a pair record");
                let certificate =
                    |name: &str| record.get(name).and_then(Value::as_data).expect("a certificate");
                let id = record.get("HostID").and_then(Value::as_string).expect("a host");
                self.host = Some(Host::new(
                    id,
                    certificate("RootCertificate"),
                    certificate("DeviceCertificate"),
                ));
                Dictionary::new()
            }
            "StartSession" if self.host.as_ref().is_some_and(|host| host.id == text("HostID")) => {
                Dictionary::from_iter([("EnableSessionSSL", true)])
            }
            "StartSession" => error("InvalidHostID"),
            "StartService" if text("Service") == "com.apple.carkit.service" => {
                Dictionary::from_iter([
                    ("Port", Value::from(CARKIT_PORT)),
                    ("EnableServiceSSL", true.into()),
                ])
            }
            _ => error("InvalidRequest"),
        }
    }
}

/// One connection to a service.
pub(super) struct Service {
    tls: Option<ServerConnection>,
    received: Vec<u8>,
    pub is_carkit: bool,
}

impl Service {
    pub fn new(port: u16, trust: &Trust) -> Option<Self> {
        let is_carkit = match port {
            LOCKDOWN_PORT => false,
            CARKIT_PORT => true,
            _ => return None,
        };
        Some(Self { tls: is_carkit.then(|| trust.server()), received: Vec::new(), is_carkit })
    }

    /// Takes what the host sent; returns what the service sends. What carkit is sent, `answer`
    /// answers.
    pub fn feed(
        &mut self,
        mut bytes: &[u8],
        trust: &mut Trust,
        answer: impl FnOnce(&[u8]) -> Vec<u8>,
    ) -> Vec<u8> {
        let mut replies = Vec::new();
        match &mut self.tls {
            None => self.received.extend_from_slice(bytes),
            Some(tls) => {
                while !bytes.is_empty() {
                    tls.read_tls(&mut bytes).expect("reading from memory");
                    let state = tls.process_new_packets().expect("the host is the paired one");
                    let mut plain = vec![0; state.plaintext_bytes_to_read()];
                    tls.reader().read_exact(&mut plain).expect("the data that is there");
                    self.received.extend(plain);
                }
            }
        }
        if self.is_carkit {
            let data = std::mem::take(&mut self.received);
            self.send(&answer(&data), &mut replies);
        } else {
            // Also what TLS itself has to say.
            self.send(&[], &mut replies);
            while let Some(request) = self.request() {
                let answer = trust.answer(&request);
                let secure = answer.contains_key("EnableSessionSSL");
                let mut xml = Vec::new();
                Value::from(answer).to_writer_xml(&mut xml).expect("a property list");
                self.send(&[&(xml.len() as u32).to_be_bytes()[..], &xml].concat(), &mut replies);
                if secure {
                    self.tls = Some(trust.server());
                }
            }
        }
        replies
    }

    fn request(&mut self) -> Option<Dictionary> {
        let (length, rest) = self.received.split_first_chunk::<4>()?;
        let length = u32::from_be_bytes(*length) as usize;
        let request = Value::from_reader_xml(rest.get(..length)?).expect("a property list");
        self.received.drain(..4 + length);
        request.into_dictionary()
    }

    fn send(&mut self, data: &[u8], replies: &mut Vec<u8>) {
        let Some(tls) = &mut self.tls else {
            replies.extend_from_slice(data);
            return;
        };
        tls.writer().write_all(data).expect("writing to memory");
        while tls.wants_write() {
            tls.write_tls(replies).expect("writing to memory");
        }
    }
}

/// Lets in the host with this root certificate.
#[derive(Debug)]
struct PairedHost(CertificateDer<'static>);

impl ClientCertVerifier for PairedHost {
    fn root_hint_subjects(&self) -> &[DistinguishedName] {
        &[]
    }

    fn verify_client_cert(
        &self,
        certificate: &CertificateDer<'_>,
        _: &[CertificateDer<'_>],
        _: UnixTime,
    ) -> Result<ClientCertVerified, rustls::Error> {
        assert_eq!(*certificate, self.0, "the host shows the pairing's root certificate");
        Ok(ClientCertVerified::assertion())
    }

    fn verify_tls12_signature(
        &self,
        message: &[u8],
        certificate: &CertificateDer<'_>,
        signature: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        let algorithms = aws_lc_rs::default_provider().signature_verification_algorithms;
        verify_tls12_signature(message, certificate, signature, &algorithms)
    }

    fn verify_tls13_signature(
        &self,
        message: &[u8],
        certificate: &CertificateDer<'_>,
        signature: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        let algorithms = aws_lc_rs::default_provider().signature_verification_algorithms;
        verify_tls13_signature(message, certificate, signature, &algorithms)
    }

    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        aws_lc_rs::default_provider().signature_verification_algorithms.supported_schemes()
    }
}
