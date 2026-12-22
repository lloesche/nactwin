//! The Windows program carries every size of its icon.
#![cfg(windows)]

#[test]
fn the_program_contains_its_icon() {
    let program = std::fs::read(env!("CARGO_BIN_EXE_nactwin")).unwrap();
    let icon = include_bytes!("../assets/icon/nactwin.ico");
    let count = usize::from(icon[4]);
    assert!(count >= 7, "{count} sizes");
    for entry in icon[6..].chunks(16).take(count) {
        let number = |at: usize| u32::from_le_bytes(entry[at..at + 4].try_into().unwrap()) as usize;
        let picture = &icon[number(12)..][..number(8)];
        assert!(program.windows(picture.len()).any(|part| part == picture), "{} px", entry[0]);
    }
}
