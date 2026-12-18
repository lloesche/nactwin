//! What the emulator takes from a firmware update: the files decrypted from it, one
//! [`Artifact`] each, and the names they are kept under.

use std::ops::ControlFlow;
use std::path::Path;

use crate::error::Result;
use crate::extract::{Progress, extract_rootfs, extract_test_software};
use crate::key::DecryptionKey;
use crate::medium::{self, extract_medium};
use crate::package::UpdatePackage;
use crate::resources::extract_resources;
use crate::update_system::{self, extract_update_system};

/// A file the emulator takes from a firmware update.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Artifact {
    /// The production system's root filesystem image, `rootfs.fsn` (UBIFS).
    Rootfs,
    /// The test software's root filesystem image, `tsw.fsn` (UBIFS).
    TestSoftware,
    /// The update system seed: the update kernel's initramfs (see [`update_system`]).
    UpdateSystem,
    /// The update medium: the update's steps for the update system, with their files (see
    /// [`medium`]).
    Medium,
    /// The persistence's resource package, which the factory installs on a new unit (see
    /// [`crate::resources`]).
    Resources,
}

/// What is told about an artifact, in one place.
struct Facts {
    name: &'static str,
    description: &'static str,
    share: f32,
}

impl Artifact {
    pub const ALL: [Artifact; 5] = [
        Artifact::Rootfs,
        Artifact::TestSoftware,
        Artifact::UpdateSystem,
        Artifact::Medium,
        Artifact::Resources,
    ];

    fn facts(self) -> Facts {
        let (name, description, share) = match self {
            Artifact::Rootfs => ("rootfs", "the root filesystem", 0.24),
            Artifact::TestSoftware => ("tsw", "the test software", 0.03),
            Artifact::UpdateSystem => ("update-system", "the update system", 0.02),
            Artifact::Medium => ("medium", "the update medium", 0.71),
            Artifact::Resources => ("resources", "the persistence's resources", 0.01),
        };
        Facts { name, description, share }
    }

    /// A short name, as `nac-unpack` takes it, e.g. `update-system`.
    pub fn name(self) -> &'static str {
        self.facts().name
    }

    /// What it is, in words, e.g. "the update system".
    pub fn description(self) -> &'static str {
        self.facts().description
    }

    /// Its share of the work of extracting all of a firmware's artifacts, relative to the
    /// others': what there is to decrypt for it. The medium is about two thirds of it, the root
    /// filesystem most of the rest.
    pub fn share(self) -> f32 {
        self.facts().share
    }

    /// Its file name among a firmware's extracted artifacts. Those whose content depends on how
    /// the host makes them are named by that definition, so a file made another way is never
    /// taken for this one.
    pub fn file_name(self) -> String {
        match self {
            Artifact::Rootfs => "rootfs.ubifs".to_owned(),
            Artifact::TestSoftware => "tsw.ubifs".to_owned(),
            Artifact::UpdateSystem => update_system::seed_file_name(),
            Artifact::Medium => medium::image_file_name(),
            // By the name the factory server serves it under.
            Artifact::Resources => "ResourceInstallation.tar.gz".to_owned(),
        }
    }

    /// Extracts the artifact from the firmware update `package` to `out`, atomically, and says
    /// what was written (its size, entries or steps, or the resource package's name).
    /// `progress` reports the work done, and can cancel as in
    /// [`Payload::decrypt_into`](crate::Payload::decrypt_into).
    pub fn extract(
        self,
        package: &UpdatePackage,
        key: &DecryptionKey,
        out: &Path,
        progress: impl FnMut(Progress) -> ControlFlow<()>,
    ) -> Result<String> {
        Ok(match self {
            Artifact::Rootfs => format!("{} bytes", extract_rootfs(package, key, out, progress)?),
            Artifact::TestSoftware => {
                format!("{} bytes", extract_test_software(package, key, out, progress)?)
            }
            Artifact::UpdateSystem => {
                format!("{} entries", extract_update_system(package, key, out, progress)?)
            }
            Artifact::Medium => format!("{} steps", extract_medium(package, key, out, progress)?),
            Artifact::Resources => extract_resources(package, key, out, progress)?,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_and_shares() {
        let names: Vec<_> = Artifact::ALL.iter().map(|artifact| artifact.name()).collect();
        assert_eq!(names, ["rootfs", "tsw", "update-system", "medium", "resources"]);
        assert!(Artifact::ALL.iter().all(|artifact| artifact.share() > 0.0));
        let mut files: Vec<_> = Artifact::ALL.iter().map(|artifact| artifact.file_name()).collect();
        files.sort();
        files.dedup();
        assert_eq!(files.len(), Artifact::ALL.len());
    }
}
