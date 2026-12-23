//! TLS over a connection to an iPhone's service, used from both sides at once.

use std::collections::VecDeque;
use std::io::{self, Read, Write};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use rustls::client::danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier};
use rustls::crypto::{CryptoProvider, aws_lc_rs, verify_tls12_signature, verify_tls13_signature};
use rustls::pki_types::pem::PemObject;
use rustls::pki_types::{CertificateDer, PrivateKeyDer, ServerName, UnixTime};
use rustls::{
    CertificateError, ClientConfig, ClientConnection, DigitallySignedStruct, SignatureScheme,
};

use crate::host::lock;
use crate::pairing::Pairing;
use crate::usbmux::MuxStream;

const HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(10);
const POLL: Duration = Duration::from_millis(200);
/// How much [`TlsStream::receive`] returns at most.
const MAX_RECEIVED: usize = 16 * 1024;

/// An encrypted connection.
pub struct TlsStream {
    session: Mutex<Session>,
    stream: MuxStream,
}

/// The TLS session, without the connection that carries it.
struct Session {
    tls: ClientConnection,
    /// What the iPhone sent, decrypted, until it is asked for.
    received: VecDeque<u8>,
    /// The iPhone has closed the connection; `received` is the rest.
    ended: bool,
}

impl Session {
    fn new(pairing: &Pairing) -> io::Result<Self> {
        // TLS wants a name; the iPhone's certificate isn't checked against it.
        let name = ServerName::try_from("iphone").map_err(io::Error::other)?;
        let tls = ClientConnection::new(client(pairing)?, name).map_err(io::Error::other)?;
        Ok(Self { tls, received: VecDeque::new(), ended: false })
    }

    /// Takes in the iPhone's packets, `data`: whatever they carry is in `received` then. TLS keeps
    /// only so much of it itself, so it is taken out as it comes.
    fn take_in(&mut self, mut data: &[u8]) -> io::Result<()> {
        // What follows the end of the session is nobody's.
        while !data.is_empty() && !self.ended {
            if self.tls.read_tls(&mut data)? == 0 {
                self.ended = true;
                break;
            }
            let state = self.tls.process_new_packets().map_err(io::Error::other)?;
            let mut plain = vec![0; state.plaintext_bytes_to_read()];
            self.ended = state.peer_has_closed();
            self.tls.reader().read_exact(&mut plain)?;
            self.received.extend(plain);
        }
        Ok(())
    }

    /// The packets TLS has for the iPhone.
    fn packets(&mut self) -> io::Result<Vec<u8>> {
        let mut packets = Vec::new();
        while self.tls.wants_write() {
            self.tls.write_tls(&mut packets)?;
        }
        Ok(packets)
    }

    /// What the iPhone sent next, nothing at all at the end; `None` if that hasn't come yet.
    fn next(&mut self) -> Option<Vec<u8>> {
        if self.received.is_empty() && !self.ended {
            return None;
        }
        let length = self.received.len().min(MAX_RECEIVED);
        Some(self.received.drain(..length).collect())
    }
}

impl TlsStream {
    /// Agrees on keys with the iPhone at the other end of `stream`, as the host of `pairing`.
    pub fn open(stream: MuxStream, pairing: &Pairing) -> io::Result<Self> {
        let tls = Self { session: Mutex::new(Session::new(pairing)?), stream };
        tls.flush(&mut lock(&tls.session))?;
        let deadline = Instant::now() + HANDSHAKE_TIMEOUT;
        loop {
            {
                let session = lock(&tls.session);
                if !session.tls.is_handshaking() {
                    break;
                }
                if session.ended {
                    return Err(io::ErrorKind::UnexpectedEof.into());
                }
            }
            if Instant::now() >= deadline {
                return Err(io::ErrorKind::TimedOut.into());
            }
            tls.advance(POLL)?;
        }
        Ok(tls)
    }

    /// Sends `bytes`, waiting while the iPhone's window is full.
    pub fn send(&self, bytes: &[u8]) -> io::Result<()> {
        let mut session = lock(&self.session);
        // The session holds back what is more than its buffer until that is sent.
        let mut rest = bytes;
        while !rest.is_empty() {
            let taken = session.tls.writer().write(rest)?;
            rest = &rest[taken..];
            self.flush(&mut session)?;
        }
        Ok(())
    }

    /// What the iPhone sent next: `None` if nothing came within `timeout`, nothing at all once it
    /// has closed the connection.
    pub fn receive(&self, timeout: Duration) -> io::Result<Option<Vec<u8>>> {
        let deadline = Instant::now() + timeout;
        loop {
            if let Some(data) = lock(&self.session).next() {
                return Ok(Some(data));
            }
            if !self.advance(deadline.saturating_duration_since(Instant::now()))? {
                return Ok(None);
            }
        }
    }

    /// Takes in what the iPhone sent next, waiting for it without the session, so that sending
    /// goes on. Returns whether anything came.
    fn advance(&self, timeout: Duration) -> io::Result<bool> {
        let Some(data) = self.stream.receive(timeout)? else { return Ok(false) };
        let mut session = lock(&self.session);
        // The iPhone may close the connection without ending the session.
        session.ended |= data.is_empty();
        let taken = session.take_in(&data);
        // An alert for the iPhone goes out even if its packets were no good.
        let sent = self.flush(&mut session);
        taken.and(sent).map(|()| true)
    }

    fn flush(&self, session: &mut Session) -> io::Result<()> {
        self.stream.send(&session.packets()?)
    }
}

fn client(pairing: &Pairing) -> io::Result<Arc<ClientConfig>> {
    // The iPhone knows its host by the pairing's root certificate.
    let certificate = CertificateDer::from_pem_slice(pairing.root_certificate.as_ref())
        .map_err(io::Error::other)?;
    let key = PrivateKeyDer::from_pem_slice(pairing.root_private_key.as_ref())
        .map_err(io::Error::other)?;
    let iphone = CertificateDer::from_pem_slice(pairing.device_certificate.as_ref())
        .map_err(io::Error::other)?;
    let provider = Arc::new(aws_lc_rs::default_provider());
    let verifier = PairedIphone { certificate: iphone, provider: Arc::clone(&provider) };
    let config = ClientConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()
        .map_err(io::Error::other)?
        .dangerous()
        .with_custom_certificate_verifier(Arc::new(verifier))
        .with_client_auth_cert(vec![certificate], key)
        .map_err(io::Error::other)?;
    Ok(Arc::new(config))
}

/// Takes the certificate the pairing made for the iPhone and no other; that the iPhone has its key,
/// the signatures say.
#[derive(Debug)]
struct PairedIphone {
    certificate: CertificateDer<'static>,
    provider: Arc<CryptoProvider>,
}

impl ServerCertVerifier for PairedIphone {
    fn verify_server_cert(
        &self,
        shown: &CertificateDer<'_>,
        _: &[CertificateDer<'_>],
        _: &ServerName<'_>,
        _: &[u8],
        _: UnixTime,
    ) -> Result<ServerCertVerified, rustls::Error> {
        if *shown == self.certificate {
            Ok(ServerCertVerified::assertion())
        } else {
            Err(CertificateError::ApplicationVerificationFailure.into())
        }
    }

    fn verify_tls12_signature(
        &self,
        message: &[u8],
        certificate: &CertificateDer<'_>,
        signature: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        let algorithms = &self.provider.signature_verification_algorithms;
        verify_tls12_signature(message, certificate, signature, algorithms)
    }

    fn verify_tls13_signature(
        &self,
        message: &[u8],
        certificate: &CertificateDer<'_>,
        signature: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        let algorithms = &self.provider.signature_verification_algorithms;
        verify_tls13_signature(message, certificate, signature, algorithms)
    }

    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        self.provider.signature_verification_algorithms.supported_schemes()
    }
}

#[cfg(test)]
mod tests {
    use rand_core::OsRng;
    use rsa::RsaPrivateKey;
    use rsa::pkcs1::EncodeRsaPublicKey;
    use rsa::pkcs8::{EncodePrivateKey, LineEnding};
    use rustls::pki_types::PrivatePkcs8KeyDer;
    use rustls::{ServerConfig, ServerConnection};

    use super::*;

    /// A pairing with a new iPhone, and the iPhone's key.
    fn pair() -> (Pairing, RsaPrivateKey) {
        let key = RsaPrivateKey::new(&mut OsRng, 2048).unwrap();
        let public = key.to_public_key().to_pkcs1_pem(LineEnding::LF).unwrap();
        (Pairing::new(public.as_bytes()).unwrap(), key)
    }

    /// The iPhone with `key`, which shows the certificate `pairing` made for it.
    fn iphone(pairing: &Pairing, key: &RsaPrivateKey) -> ServerConnection {
        let certificate =
            CertificateDer::from_pem_slice(pairing.device_certificate.as_ref()).unwrap();
        let key = PrivatePkcs8KeyDer::from(key.to_pkcs8_der().unwrap().as_bytes().to_vec());
        let config = ServerConfig::builder_with_provider(Arc::new(aws_lc_rs::default_provider()))
            .with_safe_default_protocol_versions()
            .unwrap()
            .with_no_client_auth()
            .with_single_cert(vec![certificate], key.into())
            .unwrap();
        ServerConnection::new(Arc::new(config)).unwrap()
    }

    fn packets(iphone: &mut ServerConnection) -> Vec<u8> {
        let mut packets = Vec::new();
        while iphone.wants_write() {
            iphone.write_tls(&mut packets).unwrap();
        }
        packets
    }

    fn agree(session: &mut Session, iphone: &mut ServerConnection) -> io::Result<()> {
        while session.tls.is_handshaking() || iphone.is_handshaking() {
            let sent = session.packets()?;
            let mut rest = &sent[..];
            while !rest.is_empty() {
                iphone.read_tls(&mut rest)?;
                iphone.process_new_packets().map_err(io::Error::other)?;
            }
            session.take_in(&packets(iphone))?;
        }
        Ok(())
    }

    #[test]
    fn a_packet_may_carry_more_than_tls_keeps() {
        let (pairing, key) = pair();
        let (mut session, mut iphone) = (Session::new(&pairing).unwrap(), iphone(&pairing, &key));
        agree(&mut session, &mut iphone).unwrap();
        assert_eq!(session.next(), None);

        let long: Vec<_> = (0..60 * 1024u32).map(|at| (at % 251) as u8).collect();
        iphone.writer().write_all(&long).unwrap();
        session.take_in(&packets(&mut iphone)).unwrap();
        let mut received = Vec::new();
        while let Some(data) = session.next() {
            assert!(!data.is_empty(), "the session goes on");
            received.extend(data);
        }
        assert!(received == long);
    }

    #[test]
    fn the_session_ends_with_its_close_whatever_follows() {
        let (pairing, key) = pair();
        let (mut session, mut iphone) = (Session::new(&pairing).unwrap(), iphone(&pairing, &key));
        agree(&mut session, &mut iphone).unwrap();

        iphone.writer().write_all(b"last").unwrap();
        iphone.send_close_notify();
        let mut sent = packets(&mut iphone);
        // More than TLS reads at once, so that some of it is left after the close.
        sent.extend([0; 64 * 1024]);
        session.take_in(&sent).unwrap();
        session.take_in(b"more").unwrap();
        assert_eq!(session.next().as_deref(), Some(&b"last"[..]));
        assert_eq!(session.next().as_deref(), Some(&b""[..]));
    }

    #[test]
    fn only_the_paired_iphone_is_let_in() {
        let ((pairing, _), (other, key)) = (pair(), pair());
        let mut session = Session::new(&pairing).unwrap();
        assert!(agree(&mut session, &mut iphone(&other, &key)).is_err());
    }
}
