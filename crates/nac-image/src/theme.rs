//! Runtime extraction and caching of UI colour-theme defining colours from the prepared firmware
//! update medium (`medium.img`).
//!
//! Reads the Essentiel UI asset archive directly from the ext2 medium image without shipping any
//! firmware colour tables or assets in the repository. Extracted defining triples (`header_fill`,
//! `accent`, `background`) are cached once per prepared firmware medium as a tiny versioned text
//! file beside `medium.img` so subsequent starts skip scanning the archive.

use std::collections::{BTreeMap, HashMap};
use std::fs::{self, File, OpenOptions};
use std::io::{self, BufReader, Read, Write};
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};

use flate2::read::GzDecoder;
use nac_vuc::can::ClusterTheme;
use tar::{Archive, EntryType};

use crate::ext2::{Ext2Error, Ext2Reader};
use crate::stamp::versioned_file_name;

/// Path of the Essentiel UI asset archive inside the prepared update medium ext2 image.
const ESSENTIEL_TARBALL: &str = "files/ui-essentiel-app-data.tar.gz";

/// Cache schema version folded into [`cache_file_name`] so changes to the extraction rules
/// automatically invalidate older cache files.
const CACHE_FORMAT: u32 = 1;

/// Upper bounds for untrusted archive / PNG decoding so malformed media can never OOM or hang.
const MAX_TAR_ENTRIES: usize = 100_000;
const MAX_PNG_BYTES: u64 = 2 * 1024 * 1024;
const MAX_PNG_PIXELS: usize = 1024 * 1024;
const MAX_LINK_HOPS: usize = 8;

/// Three defining touchscreen sRGB colours of one head-unit colour theme.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct ThemeColors {
    /// Touchscreen top status bar fill (opaque upper rows; black on dark-header themes).
    pub header_fill: [u8; 3],
    /// Touchscreen primary accent / header bottom underline colour.
    pub accent: [u8; 3],
    /// Touchscreen main mosaic canvas colour (chromatic on full-colour themes, near-black on dark
    /// themes).
    pub background: [u8; 3],
}

/// Runtime-extracted touchscreen defining colours keyed by validated [`ClusterTheme`] (`1..=8`).
pub type ThemeTable = BTreeMap<ClusterTheme, ThemeColors>;

/// Versioned cache filename kept beside `medium` in the firmware cache directory, keyed by both
/// [`CACHE_FORMAT`] and `medium`'s file name so a regenerated medium image automatically
/// invalidates stale theme caches.
pub fn cache_file_name(medium: &Path) -> String {
    let medium_name = medium.file_name().and_then(|n| n.to_str()).unwrap_or("");
    let definition: [&[u8]; 3] = [b"themes", &CACHE_FORMAT.to_le_bytes(), medium_name.as_bytes()];
    versioned_file_name("themes", &definition, "txt")
}

/// Loads extracted theme colours from `cache_file` if present and valid; otherwise streams them
/// once from `medium` and writes `cache_file` atomically for subsequent boots.
pub fn load_or_extract(
    medium: &Path,
    cache_file: &Path,
    mut cancelled: impl FnMut() -> bool,
) -> io::Result<ThemeTable> {
    if cancelled() {
        return Err(io::Error::new(io::ErrorKind::Interrupted, "cancelled"));
    }
    if let Ok(text) = fs::read_to_string(cache_file)
        && let Some(table) = parse_cache(&text)
    {
        return Ok(table);
    }
    let table = load_from_medium(medium, cancelled)?;
    // Best-effort atomic cache write; an unwritable cache directory must not block booting.
    let _ = write_cache_atomically(cache_file, &table);
    Ok(table)
}

/// Reads the Essentiel UI theme defining colours from the prepared firmware update medium
/// (`medium.img`). Returns an empty table when the medium does not contain an Essentiel UI
/// archive, and aborts promptly with [`io::ErrorKind::Interrupted`] if `cancelled` returns `true`.
pub fn load_from_medium(
    medium: &Path,
    mut cancelled: impl FnMut() -> bool,
) -> io::Result<ThemeTable> {
    if cancelled() {
        return Err(io::Error::new(io::ErrorKind::Interrupted, "cancelled"));
    }
    let file = File::open(medium)?;
    let mut reader = Ext2Reader::open(file).map_err(ext2_to_io)?;
    let stream = match reader.open_file(ESSENTIEL_TARBALL) {
        Ok(stream) => stream,
        Err(Ext2Error::NotFound(_)) => return Ok(ThemeTable::new()),
        Err(err) => return Err(ext2_to_io(err)),
    };
    parse_theme_archive(BufReader::new(stream), cancelled)
}

fn ext2_to_io(err: Ext2Error) -> io::Error {
    match err {
        Ext2Error::Io(io_err) => io_err,
        other => io::Error::new(io::ErrorKind::InvalidData, other.to_string()),
    }
}

/// Which PNG asset inside one `ambiance_<N>` directory an archive entry represents.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
enum ThemeAsset {
    HeaderBar,
    ClickedAccent,
    Background,
}

type AssetKey = (ClusterTheme, ThemeAsset);

/// Parsed pixel summary for one theme PNG asset.
#[derive(Clone, Copy, Debug)]
enum AssetValue {
    /// `(header_fill, header_bottom_stripe)` from the top bar image.
    Header([u8; 3], [u8; 3]),
    /// Single representative sRGB colour from the accent or background image.
    Color([u8; 3]),
}

/// Latest tar entry recorded for one `(theme, asset)` slot (last entry wins, matching tar).
#[derive(Clone, Copy, Debug)]
enum AssetEntry {
    Decoded(AssetValue),
    Link(AssetKey),
}

/// Streams a gzip-compressed Essentiel UI tar archive and extracts `(header_fill, accent,
/// background)` for every theme (`1..=8`) present.
pub fn parse_theme_archive(
    reader: impl Read,
    mut cancelled: impl FnMut() -> bool,
) -> io::Result<ThemeTable> {
    let mut archive = Archive::new(GzDecoder::new(reader));
    let mut entries: HashMap<AssetKey, AssetEntry> = HashMap::new();

    for (count, entry) in archive.entries()?.enumerate() {
        if count >= MAX_TAR_ENTRIES {
            break;
        }
        if cancelled() {
            return Err(io::Error::new(io::ErrorKind::Interrupted, "cancelled"));
        }
        let mut entry = entry?;
        let path = entry.path()?;
        let Some(key) = classify_theme_path(&path) else {
            continue;
        };
        let kind = entry.header().entry_type();
        if kind == EntryType::Link || kind == EntryType::Symlink {
            if let Ok(Some(target)) = entry.link_name()
                && let Some(target_key) = classify_theme_path(&target)
            {
                entries.insert(key, AssetEntry::Link(target_key));
            }
            continue;
        }
        if kind != EntryType::Regular || entry.size() > MAX_PNG_BYTES {
            continue;
        }
        let mut bytes = Vec::with_capacity(entry.size() as usize);
        if (&mut entry).take(MAX_PNG_BYTES + 1).read_to_end(&mut bytes).is_err()
            || bytes.len() as u64 > MAX_PNG_BYTES
        {
            continue;
        }
        if let Some(value) = decode_asset(key.1, &bytes) {
            entries.insert(key, AssetEntry::Decoded(value));
        }
    }

    Ok(assemble_theme_table(&entries))
}

fn assemble_theme_table(entries: &HashMap<AssetKey, AssetEntry>) -> ThemeTable {
    let mut table = ThemeTable::new();
    for id in 1..=8 {
        let Some(theme) = ClusterTheme::new(id) else { continue };
        let Some(AssetValue::Header(header_fill, header_stripe)) =
            resolve_asset((theme, ThemeAsset::HeaderBar), entries)
        else {
            continue;
        };
        let Some(AssetValue::Color(background)) =
            resolve_asset((theme, ThemeAsset::Background), entries)
        else {
            continue;
        };
        let clicked = match resolve_asset((theme, ThemeAsset::ClickedAccent), entries) {
            Some(AssetValue::Color(rgb)) => Some(rgb),
            _ => None,
        };
        let accent = if header_stripe != header_fill {
            header_stripe
        } else {
            clicked.unwrap_or(header_stripe)
        };
        table.insert(theme, ThemeColors { header_fill, accent, background });
    }
    table
}

fn resolve_asset(mut key: AssetKey, entries: &HashMap<AssetKey, AssetEntry>) -> Option<AssetValue> {
    for _ in 0..=MAX_LINK_HOPS {
        match entries.get(&key)? {
            AssetEntry::Decoded(val) => return Some(*val),
            AssetEntry::Link(target) => key = *target,
        }
    }
    None
}

fn classify_theme_path(path: &Path) -> Option<AssetKey> {
    let file_name = path.file_name()?.to_str()?;
    let asset = match file_name {
        "fond_Bandeau_Haut.png" => ThemeAsset::HeaderBar,
        "fond_clicked.png" => ThemeAsset::ClickedAccent,
        "trameAbiance_Drive.png" => ThemeAsset::Background,
        _ => return None,
    };
    let parent = path.parent()?.file_name()?.to_str()?;
    let index: u8 = parent.strip_prefix("ambiance_")?.parse().ok()?;
    let theme = ClusterTheme::new(index)?;
    Some((theme, asset))
}

fn decode_asset(asset: ThemeAsset, bytes: &[u8]) -> Option<AssetValue> {
    let (width, height, rgba) = decode_png_rgba(bytes)?;
    match asset {
        ThemeAsset::HeaderBar => {
            let x = width / 2;
            let mut top = None;
            let mut bottom = None;
            for y in 0..height {
                let off = (y * width + x) * 4;
                if rgba[off + 3] > 128 {
                    let rgb = [rgba[off], rgba[off + 1], rgba[off + 2]];
                    if top.is_none() {
                        top = Some(rgb);
                    }
                    bottom = Some(rgb);
                }
            }
            Some(AssetValue::Header(top?, bottom?))
        }
        ThemeAsset::ClickedAccent => {
            let center = ((height / 2) * width + (width / 2)) * 4;
            if rgba[center + 3] > 128 {
                return Some(AssetValue::Color([rgba[center], rgba[center + 1], rgba[center + 2]]));
            }
            rgba.as_chunks::<4>()
                .0
                .iter()
                .find(|px| px[3] > 128)
                .map(|&[r, g, b, _]| AssetValue::Color([r, g, b]))
        }
        ThemeAsset::Background => {
            let step = if width * height > 16_384 { 4 } else { 1 };
            let mut rs = Vec::new();
            let mut gs = Vec::new();
            let mut bs = Vec::new();
            for y in (0..height).step_by(step) {
                for x in (0..width).step_by(step) {
                    let off = (y * width + x) * 4;
                    if rgba[off + 3] > 128 {
                        rs.push(rgba[off]);
                        gs.push(rgba[off + 1]);
                        bs.push(rgba[off + 2]);
                    }
                }
            }
            if rs.is_empty() {
                return None;
            }
            Some(AssetValue::Color([median(&mut rs), median(&mut gs), median(&mut bs)]))
        }
    }
}

fn decode_png_rgba(bytes: &[u8]) -> Option<(usize, usize, Vec<u8>)> {
    let mut decoder = png::Decoder::new(io::Cursor::new(bytes));
    decoder.set_transformations(
        png::Transformations::EXPAND | png::Transformations::STRIP_16 | png::Transformations::ALPHA,
    );
    let mut reader = decoder.read_info().ok()?;
    let info = reader.info();
    let width = usize::try_from(info.width).ok()?;
    let height = usize::try_from(info.height).ok()?;
    let pixels = width.checked_mul(height)?;
    if pixels == 0 || pixels > MAX_PNG_PIXELS {
        return None;
    }
    let out_size = reader.output_buffer_size()?;
    if out_size > MAX_PNG_PIXELS * 4 {
        return None;
    }
    let mut buf = vec![0u8; out_size];
    let frame = reader.next_frame(&mut buf).ok()?;
    let data = &buf[..frame.buffer_size()];
    // `EXPAND | ALPHA` turns indexed/RGB/RGBA into RGBA and grayscale into GrayscaleAlpha.
    let rgba = match frame.color_type {
        png::ColorType::Rgba => data.to_vec(),
        png::ColorType::Rgb => {
            data.as_chunks::<3>().0.iter().flat_map(|&[r, g, b]| [r, g, b, 255]).collect()
        }
        png::ColorType::GrayscaleAlpha => {
            data.as_chunks::<2>().0.iter().flat_map(|&[g, a]| [g, g, g, a]).collect()
        }
        png::ColorType::Grayscale => data.iter().flat_map(|&g| [g, g, g, 255]).collect(),
        png::ColorType::Indexed => return None,
    };
    (rgba.len() == pixels * 4).then_some((width, height, rgba))
}

fn median(values: &mut [u8]) -> u8 {
    let mid = values.len() / 2;
    *values.select_nth_unstable(mid).1
}

fn format_cache(table: &ThemeTable) -> String {
    use std::fmt::Write as _;
    let mut out = String::new();
    for (theme, colors) in table {
        let [hr, hg, hb] = colors.header_fill;
        let [ar, ag, ab] = colors.accent;
        let [br, bg, bb] = colors.background;
        let _ = writeln!(
            out,
            "{}={hr:02x}{hg:02x}{hb:02x},{ar:02x}{ag:02x}{ab:02x},{br:02x}{bg:02x}{bb:02x}",
            theme.index(),
        );
    }
    out
}

fn parse_cache(text: &str) -> Option<ThemeTable> {
    let mut table = ThemeTable::new();
    for line in text.lines() {
        let line = line.trim();
        if line.is_empty() {
            continue;
        }
        let (id_str, cols) = line.split_once('=')?;
        let theme = ClusterTheme::new(id_str.parse().ok()?)?;
        let mut parts = cols.split(',');
        let header_fill = parse_hex_rgb(parts.next()?)?;
        let accent = parse_hex_rgb(parts.next()?)?;
        let background = parse_hex_rgb(parts.next()?)?;
        if parts.next().is_some() {
            return None;
        }
        table.insert(theme, ThemeColors { header_fill, accent, background });
    }
    Some(table)
}

fn parse_hex_rgb(s: &str) -> Option<[u8; 3]> {
    if s.len() != 6 || !s.is_ascii() {
        return None;
    }
    Some([
        u8::from_str_radix(&s[0..2], 16).ok()?,
        u8::from_str_radix(&s[2..4], 16).ok()?,
        u8::from_str_radix(&s[4..6], 16).ok()?,
    ])
}

fn write_cache_atomically(path: &Path, table: &ThemeTable) -> io::Result<()> {
    static NEXT_TMP: AtomicU64 = AtomicU64::new(0);
    let parent = path.parent().unwrap_or_else(|| Path::new("."));
    fs::create_dir_all(parent)?;
    let name = path.file_name().and_then(|n| n.to_str()).unwrap_or("themes.txt");
    let pid = std::process::id();
    let (tmp, mut file) = loop {
        let seq = NEXT_TMP.fetch_add(1, Ordering::Relaxed);
        let candidate = parent.join(format!(".{name}.{pid}.{seq}.tmp"));
        match OpenOptions::new().write(true).create_new(true).open(&candidate) {
            Ok(file) => break (candidate, file),
            Err(err) if err.kind() == io::ErrorKind::AlreadyExists => continue,
            Err(err) => return Err(err),
        }
    };
    let write_res = file.write_all(format_cache(table).as_bytes()).and_then(|()| file.sync_all());
    drop(file);
    if let Err(err) = write_res {
        let _ = fs::remove_file(&tmp);
        return Err(err);
    }
    if let Err(err) = fs::rename(&tmp, path) {
        let _ = fs::remove_file(&tmp);
        return Err(err);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use flate2::Compression;
    use flate2::write::GzEncoder;
    use tar::{Builder, Header};

    fn encode_rgba_png(width: u32, height: u32, pixels: &[u8]) -> Vec<u8> {
        let mut out = Vec::new();
        let mut encoder = png::Encoder::new(&mut out, width, height);
        encoder.set_color(png::ColorType::Rgba);
        encoder.set_depth(png::BitDepth::Eight);
        let mut writer = encoder.write_header().unwrap();
        writer.write_image_data(pixels).unwrap();
        drop(writer);
        out
    }

    fn header_png(top: [u8; 3], bottom_stripe: [u8; 3]) -> Vec<u8> {
        let (w, h) = (8u32, 16u32);
        let mut px = vec![0u8; (w * h * 4) as usize];
        for y in 0..h {
            let (rgb, a) = if y < 10 {
                (top, 255)
            } else if y < 12 {
                (bottom_stripe, 255)
            } else {
                ([255, 255, 255], 0)
            };
            for x in 0..w {
                let i = ((y * w + x) * 4) as usize;
                px[i..i + 3].copy_from_slice(&rgb);
                px[i + 3] = a;
            }
        }
        encode_rgba_png(w, h, &px)
    }

    fn solid_png(rgb: [u8; 3]) -> Vec<u8> {
        let mut px = Vec::with_capacity(4 * 4 * 4);
        for _ in 0..16 {
            px.extend_from_slice(&[rgb[0], rgb[1], rgb[2], 255]);
        }
        encode_rgba_png(4, 4, &px)
    }

    fn append_file(tar: &mut Builder<GzEncoder<Vec<u8>>>, path: &str, data: &[u8]) {
        let mut h = Header::new_gnu();
        h.set_size(data.len() as u64);
        tar.append_data(&mut h, path, data).unwrap();
    }

    #[test]
    fn archive_parser_extracts_regular_and_hardlinked_themes_and_skips_corrupt_entries() {
        let mut tar = Builder::new(GzEncoder::new(Vec::new(), Compression::fast()));
        // Synthetic solid violet header + lavender clicked accent + emerald chromatic background.
        append_file(
            &mut tar,
            "media/ambiance_1/fond_Bandeau_Haut.png",
            &header_png([120, 40, 200], [120, 40, 200]),
        );
        append_file(&mut tar, "media/ambiance_1/fond_clicked.png", &solid_png([155, 65, 235]));
        append_file(&mut tar, "media/ambiance_1/trameAbiance_Drive.png", &solid_png([28, 164, 82]));
        // Synthetic black header + magenta bottom stripe + neutral dark background.
        append_file(
            &mut tar,
            "media/ambiance_2/fond_Bandeau_Haut.png",
            &header_png([0, 0, 0], [220, 32, 168]),
        );
        append_file(&mut tar, "media/ambiance_2/trameAbiance_Drive.png", &solid_png([12, 12, 12]));
        // Synthetic solid green header + hardlink to theme 2's dark background.
        append_file(
            &mut tar,
            "media/ambiance_3/fond_Bandeau_Haut.png",
            &header_png([24, 152, 92], [24, 152, 92]),
        );
        let mut link = Header::new_gnu();
        link.set_entry_type(EntryType::Link);
        link.set_size(0);
        tar.append_link(
            &mut link,
            "media/ambiance_3/trameAbiance_Drive.png",
            "media/ambiance_2/trameAbiance_Drive.png",
        )
        .unwrap();
        // Corrupt PNG is skipped cleanly without failing valid themes.
        append_file(&mut tar, "media/ambiance_4/fond_Bandeau_Haut.png", b"not a png");
        append_file(&mut tar, "media/ambiance_4/trameAbiance_Drive.png", &solid_png([12, 12, 12]));

        let gz = tar.into_inner().unwrap().finish().unwrap();
        let table = parse_theme_archive(gz.as_slice(), || false).unwrap();

        assert_eq!(
            table[&ClusterTheme::new(1).unwrap()],
            ThemeColors {
                header_fill: [120, 40, 200],
                accent: [155, 65, 235],
                background: [28, 164, 82],
            }
        );
        assert_eq!(
            table[&ClusterTheme::new(2).unwrap()],
            ThemeColors {
                header_fill: [0, 0, 0],
                accent: [220, 32, 168],
                background: [12, 12, 12]
            }
        );
        assert_eq!(
            table[&ClusterTheme::new(3).unwrap()],
            ThemeColors {
                header_fill: [24, 152, 92],
                accent: [24, 152, 92],
                background: [12, 12, 12],
            }
        );
        assert!(!table.contains_key(&ClusterTheme::new(4).unwrap()));
    }

    #[test]
    fn archive_parser_respects_cancel_and_link_cycles() {
        let gz = {
            let mut tar = Builder::new(GzEncoder::new(Vec::new(), Compression::fast()));
            append_file(
                &mut tar,
                "media/ambiance_1/fond_Bandeau_Haut.png",
                &solid_png([120, 40, 200]),
            );
            tar.into_inner().unwrap().finish().unwrap()
        };
        let err = parse_theme_archive(gz.as_slice(), || true).unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::Interrupted);

        // Cyclic hardlinks terminate cleanly via MAX_LINK_HOPS without hanging.
        let cyclic_gz = {
            let mut tar = Builder::new(GzEncoder::new(Vec::new(), Compression::fast()));
            let mut l1 = Header::new_gnu();
            l1.set_entry_type(EntryType::Link);
            l1.set_size(0);
            tar.append_link(
                &mut l1,
                "media/ambiance_1/trameAbiance_Drive.png",
                "media/ambiance_2/trameAbiance_Drive.png",
            )
            .unwrap();
            let mut l2 = Header::new_gnu();
            l2.set_entry_type(EntryType::Link);
            l2.set_size(0);
            tar.append_link(
                &mut l2,
                "media/ambiance_2/trameAbiance_Drive.png",
                "media/ambiance_1/trameAbiance_Drive.png",
            )
            .unwrap();
            tar.into_inner().unwrap().finish().unwrap()
        };
        let table = parse_theme_archive(cyclic_gz.as_slice(), || false).unwrap();
        assert!(table.is_empty());
    }

    #[test]
    fn load_or_extract_reads_ext2_caches_and_reuses_cache_without_rescanning_medium() {
        use crate::ext2::{Ext2Builder, Metadata, Options};

        let gz = {
            let mut tar = Builder::new(GzEncoder::new(Vec::new(), Compression::fast()));
            append_file(
                &mut tar,
                "media/ambiance_2/fond_Bandeau_Haut.png",
                &header_png([0, 0, 0], [220, 32, 168]),
            );
            append_file(&mut tar, "media/ambiance_2/trameAbiance_Drive.png", &solid_png([12; 3]));
            tar.into_inner().unwrap().finish().unwrap()
        };

        struct TempDir(std::path::PathBuf);
        impl Drop for TempDir {
            fn drop(&mut self) {
                let _ = fs::remove_dir_all(&self.0);
            }
        }
        let dir = TempDir(std::env::temp_dir().join(format!(
            "nac-image-theme-test-{}-{:?}",
            std::process::id(),
            std::thread::current().id()
        )));
        fs::create_dir_all(&dir.0).unwrap();
        let meta = Metadata { uid: 0, gid: 0, mode: 0o644, mtime: 0 };
        let dir_meta = Metadata { uid: 0, gid: 0, mode: 0o755, mtime: 0 };
        let opts = Options {
            size: 4 << 20,
            inodes_per_group: 64,
            uuid: [1; 16],
            label: "test".into(),
            created: 0,
        };

        let with_archive = dir.0.join("with-themes.img");
        {
            let f = fs::OpenOptions::new()
                .create(true)
                .truncate(true)
                .read(true)
                .write(true)
                .open(&with_archive)
                .unwrap();
            let mut builder = Ext2Builder::new(f, opts.clone(), dir_meta).unwrap();
            builder.add_dir("files", dir_meta).unwrap();
            builder.add_file(ESSENTIEL_TARBALL, meta, gz.len() as u64, &mut gz.as_slice()).unwrap();
            builder.finish().unwrap();
        }
        let cache = dir.0.join(cache_file_name(&with_archive));
        assert_ne!(cache_file_name(&with_archive), cache_file_name(Path::new("other-medium.img")));
        let expected =
            ThemeColors { header_fill: [0, 0, 0], accent: [220, 32, 168], background: [12; 3] };

        // First call extracts from medium and writes the cache file.
        let extracted = load_or_extract(&with_archive, &cache, || false).unwrap();
        assert_eq!(extracted[&ClusterTheme::new(2).unwrap()], expected);
        assert!(cache.is_file());

        // Second call serves straight from the cache even if the medium is gone.
        fs::remove_file(&with_archive).unwrap();
        let cached = load_or_extract(&with_archive, &cache, || false).unwrap();
        assert_eq!(cached, extracted);

        // Medium without the archive returns an empty table cleanly.
        let without_archive = dir.0.join("empty.img");
        {
            let f = fs::OpenOptions::new()
                .create(true)
                .truncate(true)
                .read(true)
                .write(true)
                .open(&without_archive)
                .unwrap();
            let builder = Ext2Builder::new(f, opts, dir_meta).unwrap();
            builder.finish().unwrap();
        }
        assert!(load_from_medium(&without_archive, || false).unwrap().is_empty());
    }
}
