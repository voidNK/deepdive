//! Renders `docs/logo/deepdive.svg` to `packaging/icon.png` (512 px) and `packaging/icon.ico`.
//!
//! Run from the workspace root: `cargo run -p deepdive --example make_icons`.

use image::codecs::ico::{IcoEncoder, IcoFrame};
use image::{ExtendedColorType, ImageEncoder, codecs::png::PngEncoder};
use resvg::{tiny_skia, usvg};
use std::path::Path;

const ICO_SIZES: [u32; 7] = [16, 24, 32, 48, 64, 128, 256];

/// The logo rasterised to a square RGBA buffer (straight alpha).
fn render(tree: &usvg::Tree, size: u32) -> Vec<u8> {
    let mut pixmap = tiny_skia::Pixmap::new(size, size).expect("non-zero size");
    let scale = size as f32 / tree.size().width().max(tree.size().height());
    resvg::render(
        tree,
        tiny_skia::Transform::from_scale(scale, scale),
        &mut pixmap.as_mut(),
    );
    pixmap
        .pixels()
        .iter()
        .flat_map(|p| {
            let c = p.demultiply();
            [c.red(), c.green(), c.blue(), c.alpha()]
        })
        .collect()
}

fn png_bytes(rgba: &[u8], size: u32) -> image::ImageResult<Vec<u8>> {
    let mut out = Vec::new();
    PngEncoder::new(&mut out).write_image(rgba, size, size, ExtendedColorType::Rgba8)?;
    Ok(out)
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let svg = std::fs::read(root.join("docs/logo/deepdive.svg"))?;
    let tree = usvg::Tree::from_data(&svg, &usvg::Options::default())?;
    std::fs::create_dir_all(root.join("packaging"))?;

    std::fs::write(root.join("packaging/icon.png"), png_bytes(&render(&tree, 512), 512)?)?;

    let frames = ICO_SIZES
        .iter()
        .map(|&s| IcoFrame::with_encoded(png_bytes(&render(&tree, s), s)?, s, s, ExtendedColorType::Rgba8))
        .collect::<image::ImageResult<Vec<_>>>()?;
    let file = std::fs::File::create(root.join("packaging/icon.ico"))?;
    IcoEncoder::new(file).encode_images(&frames)?;
    Ok(())
}
