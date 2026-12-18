//! The update system seed: the update system's root, for the emulated unit's update boots
//! (see `nac_image::update`).
//!
//! The update system is the initramfs of the update's kernel image
//! [`UPDATE_SYSTEM_IMAGE`](nac_image::update::UPDATE_SYSTEM_IMAGE) (`swl-kernel.nbx`), which a
//! fragment of the update carries (see [`crate::nbx`]): an lzop-compressed cpio archive in the
//! kernel's "new ASCII" format. The seed is that archive as a tar archive, which `nac-init`
//! unpacks: the same entries, owners, permissions and dates.

use std::io::Write;
use std::ops::ControlFlow;
use std::path::Path;

use lzo1x::lzop;
use nac_image::update::UPDATE_SYSTEM_IMAGE;

use crate::atomic::write_atomically;
use crate::error::{Error, Result};
use crate::extract::Progress;
use crate::key::DecryptionKey;
use crate::nbx;
use crate::package::UpdatePackage;

/// The seed's file name, which changes with what goes into it.
pub use nac_image::update::seed_file_name;

const WHAT: &str = "update system";

/// Writes the update system seed of a firmware update to `out`, atomically. Returns the number
/// of entries. `progress` reports the bytes of the package read (the fragments searched for
/// the update system's kernel), and can cancel as in
/// [`Payload::decrypt_into`](crate::Payload::decrypt_into).
pub fn extract_update_system(
    package: &UpdatePackage,
    key: &DecryptionKey,
    out: &Path,
    mut progress: impl FnMut(Progress) -> ControlFlow<()>,
) -> Result<u64> {
    let fragments: Vec<_> = package
        .payloads()
        .filter(|payload| payload.as_ref().map_or(true, |p| p.path().ends_with(".FRG")))
        .collect::<Result<_>>()?;
    let total = fragments.iter().map(|payload| payload.stored_size()).sum();
    let mut read = 0;
    for payload in fragments {
        let mut fragment = Vec::new();
        payload.decrypt_into(Some(key), &mut fragment, |p| {
            progress(Progress { done: read + p.done, total })
        })?;
        read += payload.stored_size();
        let Some(image) = nbx::images(&fragment).into_iter().find(|i| i.id == UPDATE_SYSTEM_IMAGE)
        else {
            continue;
        };
        let ramfs = image.ramfs()?;
        let cpio = decompress(ramfs.data)?;
        return write_atomically(out, |file| cpio_to_tar(&cpio, file));
    }
    Err(Error::MissingMember(format!(
        "the update system's kernel image {UPDATE_SYSTEM_IMAGE:#06x}"
    )))
}

/// The content of the lzop file `lzo`, its checksums verified.
fn decompress(mut lzo: &[u8]) -> Result<Vec<u8>> {
    let malformed = |err: lzop::FileError| Error::malformed(WHAT, format!("its initramfs: {err}"));
    let header = lzop::read_header(&mut lzo).map_err(malformed)?;
    let mut content = Vec::new();
    lzop::decompress(&mut lzo, &mut content, &header).map_err(malformed)?;
    Ok(content)
}

/// The entry kinds of a cpio archive the update system is made of.
const S_IFMT: u32 = 0o170000;
const S_IFDIR: u32 = 0o040000;
const S_IFREG: u32 = 0o100000;
const S_IFLNK: u32 = 0o120000;
const NEWC_MAGIC: &[u8] = b"070701";
const NEWC_HEADER: usize = 110;
const TRAILER: &str = "TRAILER!!!";

/// Writes the entries of the "new ASCII" cpio archive `cpio` as a tar archive to `out`, and
/// returns their number. Folders, files and symbolic links; anything else (device nodes, hard
/// links), which the update system has none of, is refused rather than dropped.
fn cpio_to_tar(cpio: &[u8], out: impl Write) -> Result<u64> {
    let malformed = |reason: String| Error::malformed("update system initramfs", reason);
    let mut tar = tar::Builder::new(out);
    let mut at = 0;
    let mut entries = 0;
    loop {
        let header = cpio
            .get(at..at + NEWC_HEADER)
            .filter(|header| header.starts_with(NEWC_MAGIC))
            .ok_or_else(|| malformed(format!("no cpio entry at {at}")))?;
        let field = |index: usize| {
            let text = std::str::from_utf8(&header[6 + 8 * index..14 + 8 * index]).ok();
            text.and_then(|text| u32::from_str_radix(text, 16).ok())
                .ok_or_else(|| malformed(format!("a header field at {at}")))
        };
        let (mode, uid, gid, links, mtime, size, name_len) =
            (field(1)?, field(2)?, field(3)?, field(4)?, field(5)?, field(6)?, field(11)?);
        let name_start = at + NEWC_HEADER;
        let name = cpio
            .get(name_start..name_start + (name_len as usize).saturating_sub(1))
            .and_then(|name| std::str::from_utf8(name).ok())
            .ok_or_else(|| malformed(format!("an entry name at {at}")))?;
        let data_start = (name_start + name_len as usize).next_multiple_of(4);
        let data = cpio
            .get(data_start..data_start + size as usize)
            .ok_or_else(|| malformed(format!("{name} is cut short")))?;
        at = (data_start + size as usize).next_multiple_of(4);
        if name == TRAILER {
            break;
        }
        let path = name.trim_start_matches("./");
        if path.is_empty() || path == "." {
            continue; // the root itself
        }
        let mut entry = tar::Header::new_gnu();
        entry.set_mode(mode & 0o7777);
        entry.set_uid(uid.into());
        entry.set_gid(gid.into());
        entry.set_mtime(mtime.into());
        match mode & S_IFMT {
            S_IFDIR => {
                entry.set_entry_type(tar::EntryType::Directory);
                entry.set_size(0);
                append(&mut tar, entry, path, None, std::io::empty())?;
            }
            S_IFREG if links <= 1 => {
                entry.set_entry_type(tar::EntryType::Regular);
                entry.set_size(size.into());
                append(&mut tar, entry, path, None, data)?;
            }
            S_IFLNK => {
                let target = std::str::from_utf8(data)
                    .map_err(|_| malformed(format!("{name}'s target is no text")))?;
                entry.set_entry_type(tar::EntryType::Symlink);
                entry.set_size(0);
                append(&mut tar, entry, path, Some(target), std::io::empty())?;
            }
            _ => return Err(malformed(format!("{name} is of a kind the seed doesn't hold"))),
        }
        entries += 1;
    }
    tar.into_inner()?.flush()?;
    Ok(entries)
}

/// Appends the entry `header` named `name`, a symbolic link to `link` if given, byte for byte:
/// the tar crate's own appending takes names as host paths, which on Windows would split the
/// `\` of names such as systemd's `Data-mnt\x2dwt.mount`. Names and link targets longer than a
/// header holds go before it in GNU long name entries.
fn append<W: Write>(
    tar: &mut tar::Builder<W>,
    mut header: tar::Header,
    name: &str,
    link: Option<&str>,
    data: impl std::io::Read,
) -> std::io::Result<()> {
    fn field(field: &mut [u8], value: &str) {
        let len = value.len().min(field.len());
        field[..len].copy_from_slice(&value.as_bytes()[..len]);
    }
    let mut long = |kind: tar::EntryType, value: &str| -> std::io::Result<()> {
        let mut entry = tar::Header::new_gnu();
        field(&mut entry.as_old_mut().name, "././@LongLink");
        entry.set_mode(0o644);
        entry.set_entry_type(kind);
        entry.set_size(value.len() as u64 + 1);
        entry.set_cksum();
        tar.append(&entry, [value.as_bytes(), b"\0"].concat().as_slice())
    };
    if name.len() > 100 {
        long(tar::EntryType::GNULongName, name)?;
    }
    if let Some(link) = link.filter(|link| link.len() > 100) {
        long(tar::EntryType::GNULongLink, link)?;
    }
    field(&mut header.as_old_mut().name, name);
    if let Some(link) = link {
        field(&mut header.as_old_mut().linkname, link);
    }
    header.set_cksum();
    tar.append(&header, data)
}

#[cfg(test)]
mod tests {
    use std::io::Read;

    use super::*;
    use crate::media::Sha256Digest;
    use crate::nbx::tests::{fragment, kernel_image};
    use crate::testutil::{self, LengthForm, TempDir, TestPackage};

    /// A name with a `\`, which is no separator on the unit.
    const UNIT: &str = "lib/systemd/system/Data-mnt\\x2dwt.mount";
    /// A name longer than a tar header holds.
    static LONG: std::sync::LazyLock<String> =
        std::sync::LazyLock::new(|| format!("usr/{}/file", "long".repeat(40)));

    /// A cpio entry in the "new ASCII" format.
    fn newc(name: &str, mode: u32, links: u32, data: &[u8]) -> Vec<u8> {
        let fields = [1, mode, 0, 5, links, 1_700_000_000, data.len() as u32, 0, 0, 0, 0];
        let mut entry = NEWC_MAGIC.to_vec();
        for value in fields.into_iter().chain([name.len() as u32 + 1, 0]) {
            entry.extend(format!("{value:08X}").bytes());
        }
        entry.extend(name.bytes().chain([0]));
        entry.resize(entry.len().next_multiple_of(4), 0);
        entry.extend(data);
        entry.resize(entry.len().next_multiple_of(4), 0);
        entry
    }

    fn system() -> Vec<u8> {
        [
            newc(".", S_IFDIR | 0o755, 2, b""),
            newc("usr", S_IFDIR | 0o755, 2, b""),
            newc("usr/bin/swl", S_IFREG | 0o755, 1, b"\x7fELF"),
            newc("init", S_IFLNK | 0o777, 1, b"/bin/systemd"),
            newc(UNIT, S_IFREG | 0o644, 1, b"[Mount]"),
            newc(&LONG, S_IFREG | 0o644, 1, b"long"),
            newc(TRAILER, 0, 1, b""),
        ]
        .concat()
    }

    fn lzop(content: &[u8]) -> Vec<u8> {
        let mut lzo = Vec::new();
        let header = lzop::Header::new(b"ramfs.cpio", 0o644, 0, 5);
        lzop::compress(&mut &content[..], &mut lzo, &header).unwrap();
        lzo
    }

    fn entries(path: &Path) -> Vec<(String, tar::EntryType, u64, Vec<u8>)> {
        let mut archive = tar::Archive::new(std::fs::File::open(path).unwrap());
        archive
            .entries()
            .unwrap()
            .map(|entry| {
                let mut entry = entry.unwrap();
                let header = entry.header().clone();
                let mut data = Vec::new();
                entry.read_to_end(&mut data).unwrap();
                if let Some(link) = entry.link_name().unwrap() {
                    data = link.to_string_lossy().into_owned().into_bytes();
                }
                let path = String::from_utf8(entry.path_bytes().into_owned()).unwrap();
                (path, header.entry_type(), header.gid().unwrap(), data)
            })
            .collect()
    }

    /// A firmware package whose first fragment holds the normal kernel and the update system's.
    fn package_with(ramfs: Vec<u8>) -> TestPackage {
        let normal = kernel_image(0x630, &[("early", 0x20, b"x"), ("kernel", 0x10, b"z")]);
        let update = kernel_image(UPDATE_SYSTEM_IMAGE, &[("core-image-swl", 0x20, &ramfs)]);
        let fragment = fragment(&[normal, update]);
        let mut package = TestPackage::firmware(b"fs", 1);
        let path =
            format!("{}/Firmware/AUTO/1010101/NAC_B2/OVIP/1010101.FRG", TestPackage::MEDIA_ROOT);
        package.hashes.push((path.clone(), Sha256Digest::of(&fragment)));
        package.files.push((path, testutil::envelope(&fragment, LengthForm::FourBytes)));
        package
    }

    #[test]
    fn the_seed_is_the_update_systems_initramfs() {
        let dir = TempDir::new("update-system");
        let package = UpdatePackage::open(package_with(lzop(&system())).write(dir.path())).unwrap();
        let out = dir.path().join("update-system.tar");
        let count =
            extract_update_system(&package, testutil::key(), &out, |_| ControlFlow::Continue(()))
                .unwrap();
        assert_eq!(count, 5);
        let entries = entries(&out);
        assert_eq!(entries[0].0, "usr");
        assert_eq!(
            entries[1],
            ("usr/bin/swl".into(), tar::EntryType::Regular, 5, b"\x7fELF".to_vec())
        );
        assert_eq!(
            entries[2],
            ("init".into(), tar::EntryType::Symlink, 5, b"/bin/systemd".to_vec())
        );
        assert_eq!(entries[3].0, UNIT, "byte for byte");
        assert_eq!((entries[4].0.as_str(), entries[4].3.as_slice()), (LONG.as_str(), &b"long"[..]));
    }

    #[test]
    fn refuses_what_it_cant_hold() {
        let device = [newc("dev/console", 0o020600, 1, b""), newc(TRAILER, 0, 1, b"")].concat();
        assert!(cpio_to_tar(&device, Vec::new()).is_err());
        let linked = [newc("a", S_IFREG | 0o644, 2, b"x"), newc(TRAILER, 0, 1, b"")].concat();
        assert!(cpio_to_tar(&linked, Vec::new()).is_err());
        assert!(cpio_to_tar(&system()[..200], Vec::new()).is_err(), "cut short");

        let dir = TempDir::new("update-system-corrupt");
        let mut lzo = lzop(&system());
        let last = lzo.len() - 10;
        lzo[last] ^= 0xFF;
        let package = UpdatePackage::open(package_with(lzo).write(dir.path())).unwrap();
        let out = dir.path().join("update-system.tar");
        let result =
            extract_update_system(&package, testutil::key(), &out, |_| ControlFlow::Continue(()));
        assert!(matches!(result, Err(Error::Malformed { .. })), "{result:?}");
        assert!(!out.exists());
    }

    #[test]
    fn a_firmware_without_the_update_systems_kernel_has_no_seed() {
        let dir = TempDir::new("update-system-none");
        let package =
            UpdatePackage::open(TestPackage::firmware(b"fs", 1).write(dir.path())).unwrap();
        let out = dir.path().join("update-system.tar");
        let result =
            extract_update_system(&package, testutil::key(), &out, |_| ControlFlow::Continue(()));
        assert!(matches!(result, Err(Error::MissingMember(_))), "{result:?}");
    }
}
