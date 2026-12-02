//! The generated icon files in `packaging/`.

use std::path::PathBuf;

fn packaging(name: &str) -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../packaging")
        .join(name)
}

#[test]
fn icon_png_is_512_square_with_alpha() {
    let img = image::open(packaging("icon.png")).expect("icon.png exists and decodes");
    assert_eq!((img.width(), img.height()), (512, 512));
    assert!(img.color().has_alpha(), "png keeps its alpha channel");
    let rgba = img.to_rgba8();
    assert!(rgba.pixels().any(|p| p[3] == 0), "rounded corners are transparent");
    assert!(rgba.pixels().any(|p| p[3] == 255), "has opaque pixels");
}

#[test]
fn icon_ico_has_all_sizes() {
    let bytes = std::fs::read(packaging("icon.ico")).expect("icon.ico exists");
    // ICONDIR: reserved 0, type 1, count; then 16-byte entries with width/height (0 means 256).
    assert_eq!(&bytes[..4], &[0, 0, 1, 0]);
    let count = u16::from_le_bytes([bytes[4], bytes[5]]) as usize;
    let mut sizes: Vec<u32> = (0..count)
        .map(|i| match bytes[6 + i * 16] {
            0 => 256,
            w => u32::from(w),
        })
        .collect();
    sizes.sort_unstable();
    assert_eq!(sizes, [16, 24, 32, 48, 64, 128, 256]);
}
