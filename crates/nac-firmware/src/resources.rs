//! The persistence's resources a firmware update carries: the package of every application's
//! resource configuration table and default data, `<…>_ResourceInstallation.tar.gz`, which the
//! update's registry package installs with `persadmin_tool -c install` and the factory installs
//! the same way on a new unit (see `nac-factory`).
//!
//! It is a file of one of the packages the update's script installs; the extraction finds it by
//! its name's ending in their files, each package decrypted and verified first.

use std::io::{Read, Write};
use std::ops::ControlFlow;
use std::path::Path;

use nac_image::medium::Step;

use crate::atomic::write_atomically;
use crate::error::{Error, Result};
use crate::extract::Progress;
use crate::ipk;
use crate::key::DecryptionKey;
use crate::package::UpdatePackage;
use crate::script::{Named, is_package_file};

/// How the package's name ends.
const SUFFIX: &str = "_ResourceInstallation.tar.gz";

/// Writes the persistence's resource package of a firmware update to `out`, atomically, and
/// returns its name in the update. `progress` reports the packages read.
pub fn extract_resources(
    package: &UpdatePackage,
    key: &DecryptionKey,
    out: &Path,
    mut progress: impl FnMut(Progress) -> ControlFlow<()>,
) -> Result<String> {
    let installed: Vec<Named> = package
        .unit_steps()?
        .into_iter()
        .filter_map(|step| match step {
            Step::Install(named) => Some(named),
            _ => None,
        })
        .collect();
    let total = installed.len() as u64;
    for (done, Named { repository, name }) in installed.iter().enumerate() {
        if progress(Progress { done: done as u64, total }).is_break() {
            return Err(Error::Cancelled);
        }
        let Some(path) = package.repository_file(repository, |file| is_package_file(file, name))
        else {
            continue;
        };
        let ipk = package.payload(path)?.decrypt_to_vec(Some(key))?;
        let mut archive = ipk::data_archive(&ipk)?;
        for entry in archive.entries()? {
            let mut entry = entry?;
            let entry_path = String::from_utf8_lossy(&entry.path_bytes()).into_owned();
            let Some(name) = entry_path.rsplit('/').next().filter(|name| name.ends_with(SUFFIX))
            else {
                continue;
            };
            let name = name.to_owned();
            let mut content = Vec::new();
            entry.read_to_end(&mut content)?;
            write_atomically(out, |file| Ok(file.write_all(&content)?))?;
            return Ok(name);
        }
    }
    Err(Error::MissingMember(format!("*{SUFFIX} in the update's packages")))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ipk::tests::named_package;
    use crate::testutil::{self, TempDir, TestPackage};

    const ROOT: &str = TestPackage::MEDIA_ROOT;

    fn package_with(files: &[(&str, &[u8])]) -> TestPackage {
        let script = format!(
            "[OrderingScript]\nCommands = \\\n101010f\n[101010f/*/*/UpdateScript]\nCommands = \\\n\
             CREATE_LOCAL_REPO $(MEDIA_ROOT)/{ROOT}/Firmware/AUTO/packages \\\n\
             INSTALL_PACKAGE 0x0 registry \\\nDROP_LOCAL_REPO \\\nFINISHED_ECU\n"
        );
        let mut package = TestPackage::firmware(b"fs", 1);
        package.add("Firmware/FirmwareList.ini", script.as_bytes(), false);
        let registry = named_package("registry", "1.0", files);
        package.add("Firmware/AUTO/packages/registry_1.0_armv7a.ipk", &registry, true);
        package
    }

    #[test]
    fn finds_the_resource_package_in_the_updates_packages() {
        let dir = TempDir::new("resources");
        let test_package = package_with(&[
            ("./tmp/", b""),
            ("./tmp/persistence/", b""),
            ("./tmp/persistence/PSA_X_ResourceInstallation.tar.gz", b"resources"),
        ]);
        let package = UpdatePackage::open(test_package.write(dir.path())).unwrap();
        let out = dir.path().join("resources.tar.gz");
        let name =
            extract_resources(&package, testutil::key(), &out, |_| ControlFlow::Continue(()))
                .unwrap();
        assert_eq!(name, "PSA_X_ResourceInstallation.tar.gz");
        assert_eq!(std::fs::read(out).unwrap(), b"resources");

        let dir = TempDir::new("resources-none");
        let package =
            UpdatePackage::open(package_with(&[("./etc/x", b"x")]).write(dir.path())).unwrap();
        let out = dir.path().join("resources.tar.gz");
        let result =
            extract_resources(&package, testutil::key(), &out, |_| ControlFlow::Continue(()));
        assert!(matches!(result, Err(Error::MissingMember(_))), "{result:?}");
    }
}
