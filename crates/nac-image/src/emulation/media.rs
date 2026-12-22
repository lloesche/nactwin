//! The media engine's software video path: Cinemo NME's class registry
//! (`/usr/lib/cinemo/cinemo_classes.xml`) edited from the pristine firmware file so the phone's
//! picture in CarPlay and Android Auto decodes and renders in software without Vivante 2D, IPU, or
//! VPU hardware. CarPlay itself is also created through a shim of ours, for the authentication
//! chip's newer generation.

use std::ops::Range;

use super::EmulationError;

/// Cinemo's class registry in the firmware root filesystem.
pub(super) const CINEMO_CLASSES: &str = "usr/lib/cinemo/cinemo_classes.xml";

/// Rewrites the pristine Cinemo class registry `xml` to route `NmeDeviceVIV` to our
/// `NmeVideoSoftShm` shim (`NmeCreateDeviceSoftVideoShm`, which forces `swap-chain=Wayland-SHM`
/// on `NmeCreateDeviceSoftVideo`) and drop `NmeCodecVPU` so `libNmeVideo` selects
/// `NmeCodecNvdecSW`.
pub(super) fn software_video(xml: &str) -> Result<String, EmulationError> {
    let unexpected = |problem| EmulationError::Unexpected { path: CINEMO_CLASSES, problem };
    let doc = roxmltree::Document::parse(xml).map_err(|_| unexpected("malformed XML"))?;
    let mut viv_create = None;
    let mut viv_dll = None;
    let mut vpu_class = None;
    let mut has_sw_codec = false;

    for (id, class) in classes(&doc) {
        match id {
            "NmeDeviceVIV" => {
                viv_create = entry(class, "create", "NmeCreateDeviceVIV");
                viv_dll = entry(class, "create_dll", "NmeVideoDevice");
            }
            "NmeCodecVPU" => vpu_class = Some(line_span(xml, class.range())),
            "NmeCodecNvdecSW" => has_sw_codec = true,
            _ => {}
        }
    }

    let viv_create = viv_create
        .ok_or_else(|| unexpected("no NmeDeviceVIV entry creating NmeCreateDeviceVIV"))?;
    let viv_dll = viv_dll.ok_or_else(|| unexpected("no NmeDeviceVIV entry in NmeVideoDevice"))?;
    let vpu = vpu_class.ok_or_else(|| unexpected("no NmeCodecVPU class entry"))?;
    if !has_sw_codec {
        return Err(unexpected("no NmeCodecNvdecSW software codec entry"));
    }

    let mut edits =
        [(viv_create, "NmeCreateDeviceSoftVideoShm"), (viv_dll, "NmeVideoSoftShm"), (vpu, "")];
    edits.sort_by_key(|(range, _)| range.start);
    let mut edited = String::with_capacity(xml.len());
    let mut cursor = 0;
    for (range, replacement) in edits {
        edited.push_str(&xml[cursor..range.start]);
        edited.push_str(replacement);
        cursor = range.end;
    }
    edited.push_str(&xml[cursor..]);
    Ok(edited)
}

/// Rewrites the class registry `xml` to create `CinemoCarPlay` from our `NmeCarPlaySha256` shim
/// (`guest/crates/carplay-hash`), which goes on to the firmware's `NmeCarPlay`: with an
/// authentication chip of the newer generation, CarPlay signs SHA-256 digests (see
/// `docs/carplay-chip.md`).
pub(super) fn sha256_carplay(xml: &str) -> Result<String, EmulationError> {
    let unexpected = |problem| EmulationError::Unexpected { path: CINEMO_CLASSES, problem };
    let doc = roxmltree::Document::parse(xml).map_err(|_| unexpected("malformed XML"))?;
    let library = classes(&doc)
        .find(|(id, _)| *id == "CinemoCarPlay")
        .filter(|(_, class)| entry(*class, "create", "NmeCreateCinemoCarPlay").is_some())
        .and_then(|(_, class)| entry(class, "create_dll", "NmeCarPlay"))
        .ok_or_else(|| unexpected("no CinemoCarPlay entry in NmeCarPlay"))?;
    Ok([&xml[..library.start], "NmeCarPlaySha256", &xml[library.end..]].concat())
}

/// The registry's classes with their names.
fn classes<'a, 'input>(
    doc: &'a roxmltree::Document<'input>,
) -> impl Iterator<Item = (&'a str, roxmltree::Node<'a, 'input>)> {
    doc.root_element().children().filter(|n| n.has_tag_name("class")).filter_map(|class| {
        let id = class.children().find(|n| n.has_tag_name("class_id"))?.text()?.trim();
        Some((id, class))
    })
}

/// Where the text of the entry `tag` of `class` is, if it is `expected`.
fn entry(class: roxmltree::Node<'_, '_>, tag: &str, expected: &str) -> Option<Range<usize>> {
    class
        .children()
        .find(|n| n.has_tag_name(tag))
        .and_then(|n| n.first_child())
        .filter(|n| n.is_text() && n.text().map(str::trim) == Some(expected))
        .map(|n| n.range())
}

/// Extends `range` to cover leading line indentation and its trailing newline when it owns its line.
fn line_span(xml: &str, range: Range<usize>) -> Range<usize> {
    let line_start = xml[..range.start].rfind('\n').map_or(0, |n| n + 1);
    let after_end = xml[range.end..].trim_start_matches([' ', '\t']);
    let line_end = after_end
        .strip_prefix("\r\n")
        .or_else(|| after_end.strip_prefix('\n'))
        .map(|rest| xml.len() - rest.len())
        .or_else(|| after_end.is_empty().then_some(xml.len()));
    match (xml[line_start..range.start].bytes().all(|b| b == b' ' || b == b'\t'), line_end) {
        (true, Some(end)) => line_start..end,
        _ => range,
    }
}

#[cfg(test)]
pub(super) const SAMPLE_CLASSES: &str = "\
<?xml version=\"1.0\"?>
<!-- header comment with <class><class_id>NmeCodecVPU</class_id></class> -->
<cinemo_classes>
\t<class>
\t\t<class_id>NmeDeviceVIV</class_id>
\t\t<interface_id>INmeVideoDevice</interface_id>
\t\t<create>NmeCreateDeviceVIV</create>
\t\t<create_dll>NmeVideoDevice</create_dll>
\t</class>
\t<class>
\t\t<class_id>NmeCodecNvdecSW</class_id>
\t\t<interface_id>INmeVideoCodec</interface_id>
\t\t<create>NmeCreateCodecNvdecSW</create>
\t\t<create_dll>NmeVideoSW</create_dll>
\t</class>
\t<class>
\t\t<class_id>NmeCodecVPU</class_id>
\t\t<interface_id>INmeVideoCodec</interface_id>
\t\t<create>NmeCreateCodecVPU</create>
\t\t<create_dll>NmeVideoVPU</create_dll>
\t</class>
\t<class>
\t\t<class_id>CinemoCarPlay</class_id>
\t\t<interface_id>ICinemoCarPlay</interface_id>
\t\t<create>NmeCreateCinemoCarPlay</create>
\t\t<create_dll>NmeCarPlay</create_dll>
\t\t<detect>NmeCreateCinemoCarPlay</detect>
\t\t<detect_dll>NmeCarPlay</detect_dll>
\t</class>
</cinemo_classes>
";

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn remaps_viv_video_device_to_soft_video_and_removes_vpu_codec() {
        let edited = software_video(SAMPLE_CLASSES).unwrap();
        let expected = "\
<?xml version=\"1.0\"?>
<!-- header comment with <class><class_id>NmeCodecVPU</class_id></class> -->
<cinemo_classes>
\t<class>
\t\t<class_id>NmeDeviceVIV</class_id>
\t\t<interface_id>INmeVideoDevice</interface_id>
\t\t<create>NmeCreateDeviceSoftVideoShm</create>
\t\t<create_dll>NmeVideoSoftShm</create_dll>
\t</class>
\t<class>
\t\t<class_id>NmeCodecNvdecSW</class_id>
\t\t<interface_id>INmeVideoCodec</interface_id>
\t\t<create>NmeCreateCodecNvdecSW</create>
\t\t<create_dll>NmeVideoSW</create_dll>
\t</class>
\t<class>
\t\t<class_id>CinemoCarPlay</class_id>
\t\t<interface_id>ICinemoCarPlay</interface_id>
\t\t<create>NmeCreateCinemoCarPlay</create>
\t\t<create_dll>NmeCarPlay</create_dll>
\t\t<detect>NmeCreateCinemoCarPlay</detect>
\t\t<detect_dll>NmeCarPlay</detect_dll>
\t</class>
</cinemo_classes>
";
        assert_eq!(edited, expected);
    }

    #[test]
    fn rejects_missing_or_malformed_entries() {
        for xml in [
            SAMPLE_CLASSES.replace("NmeDeviceVIV", "NmeDeviceOther"),
            SAMPLE_CLASSES.replace("NmeCreateDeviceVIV", "NmeCreateDeviceOther"),
            SAMPLE_CLASSES.replace("NmeVideoDevice", "NmeVideoOther"),
            SAMPLE_CLASSES.replace("NmeCodecVPU", "NmeCodecOther"),
            SAMPLE_CLASSES.replace("NmeCodecNvdecSW", "NmeCodecOther"),
            format!("{SAMPLE_CLASSES}<broken"),
        ] {
            assert!(
                matches!(
                    software_video(&xml),
                    Err(EmulationError::Unexpected { path: CINEMO_CLASSES, .. })
                ),
                "expected Unexpected for:\n{xml}"
            );
        }
    }

    #[test]
    fn carplay_is_created_by_our_shim() {
        assert_eq!(
            sha256_carplay(SAMPLE_CLASSES).unwrap(),
            SAMPLE_CLASSES.replace(
                "<create_dll>NmeCarPlay</create_dll>",
                "<create_dll>NmeCarPlaySha256</create_dll>"
            )
        );
        for xml in [
            SAMPLE_CLASSES.replace("CinemoCarPlay</class_id>", "CinemoOther</class_id>"),
            SAMPLE_CLASSES.replace("NmeCreateCinemoCarPlay", "NmeCreateOther"),
            SAMPLE_CLASSES.replace("<create_dll>NmeCarPlay<", "<create_dll>NmeOther<"),
            format!("{SAMPLE_CLASSES}<broken"),
        ] {
            assert!(matches!(
                sha256_carplay(&xml),
                Err(EmulationError::Unexpected { path: CINEMO_CLASSES, .. })
            ));
        }
    }
}
