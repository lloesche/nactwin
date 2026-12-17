//! Guest files shipped in the initramfs by the host (`/payload/usr/lib/…` → `/usr/lib/…`).
//!
//! The payload is how the emulator's own guest components (the compositor's display output
//! plugin, for instance) reach the firmware without a shared folder. It is installed into the
//! writable layer at every boot, so the files always match what the host provided.

use std::fs;
use std::io;
use std::os::unix::fs::PermissionsExt;
use std::path::Path;

use nac_image::{Attr, Layout};

/// The payload below `dir` as a layout of root-owned files and symlinks. Directories aren't
/// declared: existing ones in the firmware keep their owner and mode, missing ones are created.
pub fn layout(dir: &Path) -> io::Result<Layout> {
    if dir.exists() { collect(dir, Path::new(""), Layout::new()) } else { Ok(Layout::new()) }
}

fn collect(dir: &Path, relative: &Path, mut layout: Layout) -> io::Result<Layout> {
    for entry in fs::read_dir(dir.join(relative))? {
        let entry = entry?;
        let path = relative.join(entry.file_name());
        let kind = entry.file_type()?;
        layout = if kind.is_dir() {
            collect(dir, &path, layout)?
        } else if kind.is_symlink() {
            layout.symlink(path, fs::read_link(entry.path())?)
        } else {
            let mode = entry.metadata()?.permissions().mode() & 0o7777;
            layout.file(path, fs::read(entry.path())?, Attr::root(mode))
        };
    }
    Ok(layout)
}
