//! Checks against the original update packages, which are not part of the repository.
//!
//! Set `NACTWIN_FIRMWARE_DIR` to a directory holding update tarballs (`*.tar`) to run it;
//! without it the test passes without checking anything. Decryption keys are taken from
//! `NACTWIN_KEY_DIR` (laid out like the upstream `Firmware_Keys`) or, by default, downloaded into
//! a cache below the build directory.

use std::fs::File;
use std::io;
use std::ops::ControlFlow;
use std::path::{Path, PathBuf};

use nac_firmware::{
    DecryptionKey, KeySource, PackageKind, Sha256Digest, UpdatePackage, extract_datastore,
    extract_rootfs,
};
use sha2::{Digest, Sha256};

#[test]
fn real_packages() {
    let Some(dir) = std::env::var_os("NACTWIN_FIRMWARE_DIR").map(PathBuf::from) else {
        eprintln!("skipped: NACTWIN_FIRMWARE_DIR is not set");
        return;
    };
    let packages: Vec<PathBuf> = std::fs::read_dir(&dir)
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .filter(|path| path.extension().is_some_and(|ext| ext == "tar"))
        .collect();
    assert!(!packages.is_empty(), "no *.tar in {}", dir.display());

    for path in packages {
        let package = UpdatePackage::open(&path).unwrap();
        match package.kind() {
            PackageKind::Firmware => {
                // Its install script reads.
                package.allows_downgrades().unwrap();
                let key = key(&package);
                check_rootfs(&package, &key);
                check_datastore(&package, &key);
            }
            PackageKind::Map => check_maps(&package),
            PackageKind::Other => {}
        }
    }
}

fn tmp() -> &'static Path {
    Path::new(env!("CARGO_TARGET_TMPDIR"))
}

/// The package's decryption key.
fn key(package: &UpdatePackage) -> DecryptionKey {
    let cache_dir =
        std::env::var_os("NACTWIN_KEY_DIR").map_or_else(|| tmp().join("keys"), PathBuf::from);
    KeySource::Upstream { cache_dir }.load(package.info()).unwrap()
}

/// The rootfs decrypts, and its SHA-256 — computed here independently — is the listed one.
fn check_rootfs(package: &UpdatePackage, key: &DecryptionKey) {
    let out = tmp().join("rootfs.ubifs");
    let len = extract_rootfs(package, key, &out, |_| ControlFlow::Continue(())).unwrap();
    let mut hasher = Sha256::new();
    let copied = io::copy(&mut File::open(&out).unwrap(), &mut hasher).unwrap();
    std::fs::remove_file(&out).unwrap();

    assert_eq!(copied, len);
    assert_eq!(Sha256Digest::from(hasher), package.rootfs().unwrap().digest());
}

/// The datastore seed lists as many entries as it was made of, among them the HMI's default
/// language, a link to the English translation.
fn check_datastore(package: &UpdatePackage, key: &DecryptionKey) {
    const DEFAULT_LANGUAGE: &[u8] = b"mnt/mmc_ovip/media/datastore/ui/HMILanguages/default.qm";
    let out = tmp().join("datastore.tar");
    let count = extract_datastore(package, key, &out, |_| ControlFlow::Continue(())).unwrap();
    let mut archive = tar::Archive::new(File::open(&out).unwrap());
    let (mut listed, mut default_language) = (0, None);
    for entry in archive.entries().unwrap() {
        let entry = entry.unwrap();
        listed += 1;
        if entry.path_bytes().as_ref() == DEFAULT_LANGUAGE {
            default_language = entry.link_name_bytes().map(|target| target.into_owned());
        }
    }
    std::fs::remove_file(&out).unwrap();

    assert_eq!(listed, count);
    let target = default_language.expect("the datastore has the default language");
    assert!(target.ends_with(b"/en-EN.qm"), "{}", String::from_utf8_lossy(&target));
}

/// Every map database is listed in the hash list.
fn check_maps(package: &UpdatePackage) {
    let maps: Vec<_> = package.map_packages().collect();
    assert!(!maps.is_empty());
    for map in maps {
        assert!(package.hash_list().get(map.path()).is_some(), "{} has no hash", map.path());
        assert!(map.size() > 0);
    }
}
