//! Synthetic test inputs: throwaway RSA keys, envelopes, signed messages and whole packages in
//! the media format.

use std::path::{Path, PathBuf};
use std::sync::OnceLock;

use aes::Aes256;
use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use cbc::cipher::block_padding::Pkcs7;
use cbc::cipher::{BlockEncryptMut, KeyIvInit};
use cms::cert::IssuerAndSerialNumber;
use cms::cert::x509::serial_number::SerialNumber;
use cms::cert::x509::spki::AlgorithmIdentifierOwned;
use cms::content_info::CmsVersion;
use cms::enveloped_data::{KeyTransRecipientInfo, RecipientIdentifier, RecipientInfo};
use der::asn1::{ObjectIdentifier, OctetString};
use der::{Any, Encode};
use rand::RngCore;
use rsa::pkcs1::{EncodeRsaPrivateKey, LineEnding};
use rsa::{Pkcs1v15Encrypt, RsaPrivateKey};

use crate::key::DecryptionKey;
use crate::media::Sha256Digest;

struct TestKey {
    rsa: RsaPrivateKey,
    key: DecryptionKey,
}

fn test_key(slot: &'static OnceLock<TestKey>) -> &'static TestKey {
    slot.get_or_init(|| {
        let rsa = RsaPrivateKey::new(&mut rand::thread_rng(), 1024).unwrap();
        TestKey { key: rsa.clone().into(), rsa }
    })
}

fn recipient() -> &'static TestKey {
    static KEY: OnceLock<TestKey> = OnceLock::new();
    test_key(&KEY)
}

/// The key that [`envelope`] encrypts to.
pub fn key() -> &'static DecryptionKey {
    &recipient().key
}

/// [`key`] as a PKCS #1 PEM file.
pub fn key_pem() -> String {
    recipient().rsa.to_pkcs1_pem(LineEnding::LF).unwrap().to_string()
}

/// Another key, which doesn't open [`envelope`]s.
pub fn other_key() -> &'static DecryptionKey {
    &other_recipient().key
}

/// [`other_key`] as a PKCS #1 PEM file.
pub fn other_key_pem() -> String {
    other_recipient().rsa.to_pkcs1_pem(LineEnding::LF).unwrap().to_string()
}

fn other_recipient() -> &'static TestKey {
    static KEY: OnceLock<TestKey> = OnceLock::new();
    test_key(&KEY)
}

fn device_recipient() -> &'static TestKey {
    static KEY: OnceLock<TestKey> = OnceLock::new();
    test_key(&KEY)
}

/// A synthetic unit device key that opens [`license`]s (distinct from [`key`] and [`other_key`]).
pub fn device_key() -> &'static DecryptionKey {
    &device_recipient().key
}

/// [`device_key`] as a PKCS #1 PEM file.
pub fn device_key_pem() -> String {
    device_recipient().rsa.to_pkcs1_pem(LineEnding::LF).unwrap().to_string()
}

/// How the outer elements of an envelope encode their lengths.
#[derive(Debug, Clone, Copy)]
pub enum LengthForm {
    /// DER.
    Minimal,
    /// Always four bytes, as on the update media.
    FourBytes,
}

/// An S/MIME envelope of `plaintext`, encrypted to [`key`] like the update media's payloads.
pub fn envelope(plaintext: &[u8], form: LengthForm) -> Vec<u8> {
    envelope_to(plaintext, &recipient().rsa, form)
}

/// A synthetic signed unit license wrapping `enc_key_pem` for [`device_key`].
pub fn license(enc_key_pem: &str, form: LengthForm) -> Vec<u8> {
    let inner = envelope_to(enc_key_pem.as_bytes(), &device_recipient().rsa, form);
    signed_message(std::str::from_utf8(&inner).unwrap())
}

fn envelope_to(plaintext: &[u8], target: &RsaPrivateKey, form: LengthForm) -> Vec<u8> {
    let mut rng = rand::thread_rng();
    let (mut content_key, mut iv) = ([0; 32], [0; 16]);
    rng.fill_bytes(&mut content_key);
    rng.fill_bytes(&mut iv);
    let ciphertext = cbc::Encryptor::<Aes256>::new(&content_key.into(), &iv.into())
        .encrypt_padded_vec_mut::<Pkcs7>(plaintext);
    let wrapped_key =
        target.to_public_key().encrypt(&mut rng, Pkcs1v15Encrypt, &content_key).unwrap();

    let recipient = RecipientInfo::Ktri(KeyTransRecipientInfo {
        version: CmsVersion::V0,
        rid: RecipientIdentifier::IssuerAndSerialNumber(IssuerAndSerialNumber {
            issuer: Default::default(),
            serial_number: SerialNumber::new(&[1]).unwrap(),
        }),
        key_enc_alg: AlgorithmIdentifierOwned {
            oid: oid("1.2.840.113549.1.1.1"),
            parameters: Some(Any::null()),
        },
        enc_key: OctetString::new(wrapped_key).unwrap(),
    });
    let algorithm = tlv(
        0x30,
        &[
            oid("2.16.840.1.101.3.4.1.42").to_der().unwrap(),
            tlv(0x04, &[iv.to_vec()], LengthForm::Minimal),
        ],
        LengthForm::Minimal,
    );
    let content_info =
        [oid("1.2.840.113549.1.7.1").to_der().unwrap(), algorithm, tlv(0x80, &[ciphertext], form)]
            .concat();
    let enveloped = [
        tlv(0x02, &[vec![0]], LengthForm::Minimal),
        tlv(0x31, &[recipient.to_der().unwrap()], LengthForm::Minimal),
        tlv(0x30, &[content_info], form),
    ]
    .concat();
    let der = tlv(
        0x30,
        &[
            oid("1.2.840.113549.1.7.3").to_der().unwrap(),
            tlv(0xa0, &[tlv(0x30, &[enveloped], form)], form),
        ],
        form,
    );

    let mut message = String::from(
        "MIME-Version: 1.0\nContent-Disposition: attachment; filename=\"smime.p7m\"\n\
         Content-Type: application/x-pkcs7-mime; smime-type=enveloped-data; name=\"smime.p7m\"\n\
         Content-Transfer-Encoding: base64\n\n",
    );
    for line in STANDARD.encode(der).as_bytes().chunks(64) {
        message.push_str(std::str::from_utf8(line).unwrap());
        message.push('\n');
    }
    message.push('\n');
    message.into_bytes()
}

fn oid(dotted: &str) -> ObjectIdentifier {
    ObjectIdentifier::new_unwrap(dotted)
}

fn tlv(tag: u8, contents: &[Vec<u8>], form: LengthForm) -> Vec<u8> {
    let contents = contents.concat();
    let len = contents.len();
    let mut encoded = vec![tag];
    match form {
        LengthForm::Minimal if len < 0x80 => encoded.push(len as u8),
        LengthForm::Minimal => {
            let bytes = (len as u64).to_be_bytes();
            let significant = &bytes[bytes.iter().position(|&b| b != 0).unwrap()..];
            encoded.push(0x80 | significant.len() as u8);
            encoded.extend_from_slice(significant);
        }
        LengthForm::FourBytes => {
            encoded.push(0x84);
            encoded.extend_from_slice(&(len as u32).to_be_bytes());
        }
    }
    encoded.extend(contents);
    encoded
}

/// A `multipart/signed` message with `content` as the signed part and a dummy signature.
pub fn signed_message(content: &str) -> Vec<u8> {
    format!(
        "MIME-Version: 1.0\r\nContent-Type: multipart/signed; protocol=\"application/x-pkcs7-signature\"; \
         micalg=sha1; boundary=\"----B0UNDARY\"\r\n\r\nThis is an S/MIME signed message\r\n\r\n\
         ------B0UNDARY\r\n{content}\r\n------B0UNDARY\r\nContent-Type: application/x-pkcs7-signature; \
         name=\"smime.p7s\"\r\nContent-Transfer-Encoding: base64\r\n\r\nAAAA\r\n\r\n------B0UNDARY--\r\n\r\n"
    )
    .into_bytes()
}

/// A temporary directory, removed when dropped.
pub struct TempDir(PathBuf);

impl TempDir {
    pub fn new(name: &str) -> Self {
        let path =
            std::env::temp_dir().join(format!("nac-firmware-test-{}-{name}", std::process::id()));
        let _ = std::fs::remove_dir_all(&path);
        std::fs::create_dir_all(&path).unwrap();
        TempDir(path)
    }

    pub fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// An update package in the media format, built in memory.
pub struct TestPackage {
    pub update_info: String,
    /// The payload files, in archive order.
    pub files: Vec<(String, Vec<u8>)>,
    /// The `HashList.ini` entries.
    pub hashes: Vec<(String, Sha256Digest)>,
}

impl TestPackage {
    pub const MEDIA_ROOT: &str = "SWL/0001";
    pub const ROOTFS: &str = "SWL/0001/Firmware/AUTO/1010103/NAC_B2/OVIP/rootfs.fsn";
    pub const PLAIN_PAYLOAD: &str = "SWL/0001/Firmware/AUTO/packages/installList.inst";
    pub const PLAIN_CONTENT: &[u8] = b"INSTALL_PACKAGE 0x0 example\n";

    /// A firmware package whose `rootfs` is split into `parts` envelopes, stored out of order like
    /// on the real media, plus an unencrypted payload.
    pub fn firmware(rootfs: &[u8], parts: usize) -> Self {
        Self::firmware_version("1.2.3.4_NAC-r0", rootfs, parts)
    }

    /// Like [`firmware`](Self::firmware), with an explicit `UpdateVersion` string.
    pub fn firmware_version(version: &str, rootfs: &[u8], parts: usize) -> Self {
        let mut files: Vec<(String, Vec<u8>)> = rootfs
            .chunks(rootfs.len().div_ceil(parts).max(1))
            .enumerate()
            .map(|(i, chunk)| {
                let name = if i == 0 {
                    Self::ROOTFS.to_owned()
                } else {
                    format!("{}{i:02}", Self::ROOTFS)
                };
                (name, envelope(chunk, LengthForm::FourBytes))
            })
            .collect();
        files.reverse();
        files.push((Self::PLAIN_PAYLOAD.to_owned(), Self::PLAIN_CONTENT.to_vec()));
        TestPackage {
            update_info: Self::update_info("ovip-int-firmware-version", version),
            files,
            hashes: vec![
                (Self::ROOTFS.to_owned(), Sha256Digest::of(rootfs)),
                (Self::PLAIN_PAYLOAD.to_owned(), Sha256Digest::of(Self::PLAIN_CONTENT)),
            ],
        }
    }

    /// A map package with two map databases.
    pub fn map() -> Self {
        let files: Vec<(String, Vec<u8>)> = ["MAP_1.ttpkg", "MAP_0.ttpkg"]
            .iter()
            .map(|name| {
                (
                    format!("{}/Data/data-pkg/NAV/MAP/{name}", Self::MEDIA_ROOT),
                    name.as_bytes().to_vec(),
                )
            })
            .collect();
        TestPackage {
            update_info: Self::update_info("map-eur", "28.0.0-r0"),
            hashes: files
                .iter()
                .map(|(path, data)| (path.clone(), Sha256Digest::of(data)))
                .collect(),
            files,
        }
    }

    fn update_info(update_type: &str, version: &str) -> String {
        format!(
            "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n<UpdateInfo>\n\t<UpdateType>{update_type}</UpdateType>\n\
             \t<UpdateVersion>{version}</UpdateVersion>\n\t<UpdateSize>1</UpdateSize>\n\
             \t<UpdateProvider>TEST</UpdateProvider>\n\t<EcuCompatibilityList>\n\
             \t\t<EcuType>NAC_EUR_WAVE2</EcuType>\n\t</EcuCompatibilityList>\n<UpdateID>0001</UpdateID>\n</UpdateInfo>\n"
        )
    }

    /// All archive members: the payloads, then the metadata.
    pub fn members(&self) -> Vec<(String, Vec<u8>)> {
        let hash_list: String = self
            .hashes
            .iter()
            .map(|(path, digest)| format!("[$(MEDIA_ROOT)/{path}]\nHash = {digest}\n\n"))
            .collect();
        let media_version = format!(
            "[MediaHeader]\r\nMediaVersion=0001\r\nMediaCreationDate=20240101000000\r\nDescription=test\r\n\
             LocalEncryptionKeyLocation=\r\nServerEncryptionKeyURL=\r\nHashListChecksum={}\r\n",
            Sha256Digest::of(hash_list.as_bytes())
        );
        let mut members = self.files.clone();
        members.push((format!("{}/HashList.ini", Self::MEDIA_ROOT), hash_list.into_bytes()));
        members.push((
            format!("{}/MediaHeader/MediaVersion.ini", Self::MEDIA_ROOT),
            signed_message(&media_version),
        ));
        members.push(("UpdateInfo.xml".to_owned(), self.update_info.clone().into_bytes()));
        members
    }

    /// Adds the payload `path` (below the media root) of `content`, listed in `HashList.ini` and
    /// stored as on the media: enveloped if `encrypted`, else plain.
    pub fn add(&mut self, path: &str, content: &[u8], encrypted: bool) {
        let path = format!("{}/{path}", Self::MEDIA_ROOT);
        self.hashes.push((path.clone(), Sha256Digest::of(content)));
        let stored =
            if encrypted { envelope(content, LengthForm::FourBytes) } else { content.to_vec() };
        self.files.push((path, stored));
    }

    /// Writes the package to `<dir>/update.tar`.
    pub fn write(&self, dir: &Path) -> PathBuf {
        write_tar(&dir.join("update.tar"), &self.members())
    }
}

/// Writes a tar archive of `members`, preceded by their parent directories as on the media.
pub fn write_tar(path: &Path, members: &[(String, Vec<u8>)]) -> PathBuf {
    let mut builder = tar::Builder::new(std::fs::File::create(path).unwrap());
    let mut directories = std::collections::HashSet::new();
    for (name, data) in members {
        for (end, _) in name.match_indices('/') {
            let directory = &name[..=end];
            if directories.insert(directory.to_owned()) {
                let mut header = tar::Header::new_gnu();
                header.set_entry_type(tar::EntryType::Directory);
                header.set_size(0);
                header.set_mode(0o755);
                builder.append_data(&mut header, directory, std::io::empty()).unwrap();
            }
        }
        let mut header = tar::Header::new_gnu();
        header.set_size(data.len() as u64);
        header.set_mode(0o644);
        builder.append_data(&mut header, name, data.as_slice()).unwrap();
    }
    builder.into_inner().unwrap();
    path.to_owned()
}
