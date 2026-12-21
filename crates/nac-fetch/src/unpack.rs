//! Unpacks archives into folders.

use std::{
    error::Error,
    fs,
    path::{Component, Path},
};

use nsis::NsisInstaller;

use crate::manifest::{Format, Unpack};

/// The most an installer may unpack to in memory: QEMU's is 1.2 GB, a single compressed stream.
const NSIS_LIMIT: usize = 3 << 30;

/// Unpacks the files of `archive` that `how` selects into the folder `out`. Each of its patterns
/// has to match a file, so a new release that moved one is noticed here.
pub fn unpack(how: &Unpack, archive: &Path, out: &Path) -> Result<(), Box<dyn Error>> {
    match how.format {
        Format::Nsis => nsis(&how.only, archive, out),
    }
}

fn nsis(only: &[String], archive: &Path, out: &Path) -> Result<(), Box<dyn Error>> {
    let data = fs::read(archive)?;
    let installer = NsisInstaller::builder(&data).max_decompressed_size(NSIS_LIMIT).parse()?;
    let mut matched = vec![false; only.len()];
    for file in installer.files() {
        let file = file?;
        let path = file.dest_path()?.to_path();
        let mut wanted = false;
        for (pattern, matched) in only.iter().zip(&mut matched) {
            if matches(pattern, &path) {
                wanted = true;
                *matched = true;
            }
        }
        if !wanted {
            continue;
        }
        if !Path::new(&path).components().all(|part| matches!(part, Component::Normal(_))) {
            return Err(format!("the archive has a file outside its folder: {path}").into());
        }
        let target = out.join(&path);
        fs::create_dir_all(target.parent().unwrap_or(out))?;
        fs::write(target, file.decompress()?)?;
    }
    match only.iter().zip(matched).find(|(_, matched)| !matched) {
        Some((pattern, _)) => Err(format!("the archive has no {pattern}").into()),
        None => Ok(()),
    }
}

/// Whether `path` is what `pattern` describes; `*` stands for any characters but `/`.
fn matches(pattern: &str, path: &str) -> bool {
    match pattern.split_once('*') {
        None => pattern == path,
        Some((start, rest)) => path.strip_prefix(start).is_some_and(|tail| {
            let name = tail.find('/').unwrap_or(tail.len());
            (0..=name).any(|end| tail.is_char_boundary(end) && matches(rest, &tail[end..]))
        }),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_star_stays_within_a_folder() {
        assert!(matches("*.dll", "zlib1.dll"));
        assert!(!matches("*.dll", "$PLUGINSDIR/System.dll"));
        assert!(!matches("*.dll", "zlib1.dll.txt"));
        assert!(matches("COPYING*", "COPYING"));
        assert!(matches("share/keymaps/*", "share/keymaps/de"));
        assert!(!matches("share/keymaps/*", "share/keymaps.txt"));
        assert!(!matches("VERSION", "share/VERSION"));
    }
}
