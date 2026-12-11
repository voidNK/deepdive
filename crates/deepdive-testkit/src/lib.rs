//! Deterministic builders for synthetic media files used in tests of bounded metadata readers.
//! Byte-level container structure is correct; pixel data is not (except `tiny_jpeg`).

mod tiff;

pub use tiff::{
    ExifSpec, GpsSpec, RawKind, raw_file, raw_file_with_previews, tiff_blob, tiff_file, tiff_image_with_thumbnail,
};

const XMP_APP1_SIG: &[u8] = b"http://ns.adobe.com/xap/1.0/\0";
const CR3_UUID: [u8; 16] = [
    0x85, 0xc0, 0xb6, 0x87, 0x82, 0x0f, 0x11, 0xe0, 0x81, 0x11, 0xf4, 0xce, 0x46, 0x2b, 0x6a, 0x48,
];
const XMP_UUID: [u8; 16] = [
    0xbe, 0x7a, 0xcf, 0xcb, 0x97, 0xa9, 0x42, 0xe8, 0x9c, 0x71, 0x99, 0x94, 0x91, 0xe3, 0xaf, 0xac,
];

fn zeros(n: usize) -> impl Iterator<Item = u8> {
    std::iter::repeat_n(0u8, n)
}

/// IPTC-IIM datasets: 0x1C record dataset len(u16 BE) value.
pub fn iptc_iim(records: &[(u8, u8, &[u8])]) -> Vec<u8> {
    let mut out = Vec::new();
    for &(rec, ds, val) in records {
        out.extend([0x1C, rec, ds]);
        out.extend((val.len() as u16).to_be_bytes());
        out.extend(val);
    }
    out
}

fn irb_resource(out: &mut Vec<u8>, id: u16, data: &[u8]) {
    out.extend(b"8BIM");
    out.extend(id.to_be_bytes());
    out.extend([0, 0]); // empty pascal name, padded to even
    out.extend((data.len() as u32).to_be_bytes());
    out.extend(data);
    if data.len() % 2 == 1 {
        out.push(0);
    }
}

/// "Photoshop 3.0\0" + 8BIM 0x0404 (IPTC-NAA) + optional 0x0425 (IPTC digest).
pub fn photoshop_irb(iim: &[u8], digest: Option<[u8; 16]>) -> Vec<u8> {
    let mut out = b"Photoshop 3.0\0".to_vec();
    irb_resource(&mut out, 0x0404, iim);
    if let Some(d) = digest {
        irb_resource(&mut out, 0x0425, &d);
    }
    out
}

pub fn xmp_packet(rdf_description_body: &str) -> String {
    format!(
        "<?xpacket begin=\"\u{feff}\" id=\"W5M0MpCehiHzreSzNTczkc9d\"?>\n\
<x:xmpmeta xmlns:x=\"adobe:ns:meta/\">\n\
<rdf:RDF xmlns:rdf=\"http://www.w3.org/1999/02/22-rdf-syntax-ns#\">\n\
<rdf:Description rdf:about=\"\" xmlns:dc=\"http://purl.org/dc/elements/1.1/\" \
xmlns:xmp=\"http://ns.adobe.com/xap/1.0/\" xmlns:exif=\"http://ns.adobe.com/exif/1.0/\" \
xmlns:tiff=\"http://ns.adobe.com/tiff/1.0/\" xmlns:photoshop=\"http://ns.adobe.com/photoshop/1.0/\" \
xmlns:Iptc4xmpCore=\"http://iptc.org/std/Iptc4xmpCore/1.0/xmlns/\" \
xmlns:xmpMM=\"http://ns.adobe.com/xap/1.0/mm/\">\n\
{rdf_description_body}\n\
</rdf:Description>\n\
</rdf:RDF>\n\
</x:xmpmeta>\n\
<?xpacket end=\"w\"?>"
    )
}

fn jpeg_segment(out: &mut Vec<u8>, marker: u8, payload: &[u8]) {
    assert!(payload.len() <= 65533, "JPEG segment payload too large");
    out.extend([0xFF, marker]);
    out.extend((payload.len() as u16 + 2).to_be_bytes());
    out.extend(payload);
}

/// SOI, APP1 Exif, APP13 IRB, APP1 XMP, DQT/SOF0 stubs, SOS header, `scan_padding` filler (no 0xFF), EOI.
pub fn jpeg(exif: Option<&[u8]>, irb: Option<&[u8]>, xmp: Option<&str>, scan_padding: usize) -> Vec<u8> {
    let mut out = vec![0xFF, 0xD8];
    if let Some(t) = exif {
        let mut p = b"Exif\0\0".to_vec();
        p.extend(t);
        jpeg_segment(&mut out, 0xE1, &p);
    }
    if let Some(i) = irb {
        jpeg_segment(&mut out, 0xED, i);
    }
    if let Some(x) = xmp {
        let mut p = XMP_APP1_SIG.to_vec();
        p.extend(x.as_bytes());
        jpeg_segment(&mut out, 0xE1, &p);
    }
    let mut dqt = vec![0u8];
    dqt.extend([1u8; 64]);
    jpeg_segment(&mut out, 0xDB, &dqt);
    // SOF0: precision 8, 8x8, one component (id 1, 1x1 sampling, quant table 0)
    jpeg_segment(&mut out, 0xC0, &[8, 0, 8, 0, 8, 1, 1, 0x11, 0]);
    // SOS: one component (id 1, tables 0/0), Ss=0 Se=63 AhAl=0
    jpeg_segment(&mut out, 0xDA, &[1, 1, 0, 0, 63, 0]);
    out.extend(zeros(scan_padding));
    out.extend([0xFF, 0xD9]);
    out
}

fn png_chunk(out: &mut Vec<u8>, kind: &[u8; 4], data: &[u8]) {
    out.extend((data.len() as u32).to_be_bytes());
    out.extend(kind);
    out.extend(data);
    let mut h = crc32fast::Hasher::new();
    h.update(kind);
    h.update(data);
    out.extend(h.finalize().to_be_bytes());
}

/// PNG signature, IHDR (1x1 gray), eXIf, IDAT (`padding` zero bytes, not a valid zlib stream), IEND.
pub fn png_with_exif(tiff: &[u8], padding: usize) -> Vec<u8> {
    let mut out = b"\x89PNG\r\n\x1a\n".to_vec();
    let mut ihdr = Vec::new();
    ihdr.extend(1u32.to_be_bytes());
    ihdr.extend(1u32.to_be_bytes());
    ihdr.extend([8, 0, 0, 0, 0]);
    png_chunk(&mut out, b"IHDR", &ihdr);
    png_chunk(&mut out, b"eXIf", tiff);
    png_chunk(&mut out, b"IDAT", &zeros(padding).collect::<Vec<_>>());
    png_chunk(&mut out, b"IEND", &[]);
    out
}

fn riff_chunk(out: &mut Vec<u8>, kind: &[u8; 4], data: &[u8]) {
    out.extend(kind);
    out.extend((data.len() as u32).to_le_bytes());
    out.extend(data);
    if data.len() % 2 == 1 {
        out.push(0);
    }
}

/// RIFF/WEBP with VP8X, a stub `VP8 ` chunk of `padding` zero bytes, then EXIF (raw TIFF) and XMP chunks.
pub fn webp(exif: Option<&[u8]>, xmp: Option<&str>, padding: usize) -> Vec<u8> {
    let mut body = b"WEBP".to_vec();
    let flags = if exif.is_some() { 0x08 } else { 0 } | if xmp.is_some() { 0x04 } else { 0 };
    // flags, 3 reserved, canvas width-1 (24 bit), canvas height-1 (24 bit): 1x1
    riff_chunk(&mut body, b"VP8X", &[flags, 0, 0, 0, 0, 0, 0, 0, 0, 0]);
    riff_chunk(&mut body, b"VP8 ", &zeros(padding).collect::<Vec<_>>());
    if let Some(e) = exif {
        riff_chunk(&mut body, b"EXIF", e);
    }
    if let Some(x) = xmp {
        riff_chunk(&mut body, b"XMP ", x.as_bytes());
    }
    let mut out = b"RIFF".to_vec();
    out.extend((body.len() as u32).to_le_bytes());
    out.extend(body);
    out
}

fn bx(kind: &[u8; 4], payload: &[u8]) -> Vec<u8> {
    let size = u32::try_from(payload.len() + 8).expect("box too large for 32-bit size");
    let mut out = size.to_be_bytes().to_vec();
    out.extend(kind);
    out.extend(payload);
    out
}

fn full_bx(kind: &[u8; 4], version: u8, payload: &[u8]) -> Vec<u8> {
    let mut p = vec![version, 0, 0, 0];
    p.extend(payload);
    bx(kind, &p)
}

fn heic_meta(exif_off: u32, exif_len: u32) -> Vec<u8> {
    let mut hdlr = vec![0, 0, 0, 0];
    hdlr.extend(b"pict");
    hdlr.extend([0u8; 12]);
    hdlr.push(0);

    let mut infe = vec![];
    infe.extend(1u16.to_be_bytes()); // item_ID
    infe.extend(0u16.to_be_bytes()); // protection index
    infe.extend(b"Exif");
    infe.push(0); // item_name
    let mut iinf = 1u16.to_be_bytes().to_vec();
    iinf.extend(full_bx(b"infe", 2, &infe));

    let mut iloc = vec![0x44, 0x00]; // offset/length size 4, base_offset size 0
    iloc.extend(1u16.to_be_bytes()); // item_count
    iloc.extend(1u16.to_be_bytes()); // item_ID
    iloc.extend(0u16.to_be_bytes()); // data_reference_index
    iloc.extend(1u16.to_be_bytes()); // extent_count
    iloc.extend(exif_off.to_be_bytes());
    iloc.extend(exif_len.to_be_bytes());

    let mut meta = full_bx(b"hdlr", 0, &hdlr);
    meta.extend(full_bx(b"iinf", 0, &iinf));
    meta.extend(full_bx(b"iloc", 0, &iloc));
    full_bx(b"meta", 0, &meta)
}

/// ftyp heic, meta(hdlr, iinf 'Exif', iloc), mdat. The Exif item is stored like real files:
/// u32 exif_tiff_header_offset (= 6), "Exif\0\0", TIFF data. iloc holds the absolute file offset.
pub fn heic_with_exif(tiff: &[u8], mdat_padding: usize) -> Vec<u8> {
    let mut ftyp = b"heic".to_vec();
    ftyp.extend(0u32.to_be_bytes());
    ftyp.extend(b"mif1heic");
    let ftyp = bx(b"ftyp", &ftyp);

    let mut item = 6u32.to_be_bytes().to_vec();
    item.extend(b"Exif\0\0");
    item.extend(tiff);
    let meta_len = heic_meta(0, 0).len();
    let off = (ftyp.len() + meta_len + 8) as u32;

    let mut out = ftyp;
    out.extend(heic_meta(off, item.len() as u32));
    let mut mdat = item;
    mdat.extend(zeros(mdat_padding));
    out.extend(bx(b"mdat", &mdat));
    out
}

/// ftyp crx, moov/uuid(85c0b687-...)/{CNCV, CMT1, CMT2}, mdat. CMT1/CMT2 carry full TIFF blobs.
pub fn cr3(cmt1_ifd0: &[u8], cmt2_exif: &[u8], mdat_padding: usize) -> Vec<u8> {
    let mut ftyp = b"crx ".to_vec();
    ftyp.extend(1u32.to_be_bytes());
    ftyp.extend(b"crx isom");
    let mut out = bx(b"ftyp", &ftyp);

    let mut uuid = CR3_UUID.to_vec();
    uuid.extend(bx(b"CNCV", b"CanonCR3_001/00.09.00/00.00.00"));
    uuid.extend(bx(b"CMT1", cmt1_ifd0));
    uuid.extend(bx(b"CMT2", cmt2_exif));
    out.extend(bx(b"moov", &bx(b"uuid", &uuid)));
    out.extend(bx(b"mdat", &zeros(mdat_padding).collect::<Vec<_>>()));
    out
}

fn mvhd() -> Vec<u8> {
    let mut p = Vec::new();
    p.extend([0u8; 8]); // creation, modification
    p.extend(1000u32.to_be_bytes()); // timescale
    p.extend(0u32.to_be_bytes()); // duration
    p.extend(0x0001_0000u32.to_be_bytes()); // rate
    p.extend(0x0100u16.to_be_bytes()); // volume
    p.extend([0u8; 10]);
    for v in [0x0001_0000u32, 0, 0, 0, 0x0001_0000, 0, 0, 0, 0x4000_0000] {
        p.extend(v.to_be_bytes());
    }
    p.extend([0u8; 24]);
    p.extend(1u32.to_be_bytes()); // next_track_ID
    full_bx(b"mvhd", 0, &p)
}

/// `mp4_with_xmp_in` with both the uuid box and moov/udta/XMP_ present.
pub fn mp4_with_xmp(xmp: &str, mdat_padding: usize, moov_at_end: bool) -> Vec<u8> {
    mp4_with_xmp_in(xmp, mdat_padding, moov_at_end, true, true)
}

/// ftyp isom, mdat, moov(mvhd, optional udta/XMP_) and an optional top-level uuid(be7acfcb-...) XMP box.
/// moov_at_end: ftyp, mdat, moov, uuid (no XMP-bearing box precedes mdat). Otherwise: ftyp, uuid, moov, mdat.
pub fn mp4_with_xmp_in(xmp: &str, mdat_padding: usize, moov_at_end: bool, uuid_box: bool, udta_box: bool) -> Vec<u8> {
    let mut ftyp = b"isom".to_vec();
    ftyp.extend(512u32.to_be_bytes());
    ftyp.extend(b"isommp41");
    let mut out = bx(b"ftyp", &ftyp);

    let uuid = uuid_box.then(|| {
        let mut u = XMP_UUID.to_vec();
        u.extend(xmp.as_bytes());
        bx(b"uuid", &u)
    });

    let mut moov = mvhd();
    if udta_box {
        moov.extend(bx(b"udta", &bx(b"XMP_", xmp.as_bytes())));
    }
    let moov = bx(b"moov", &moov);
    let mdat = bx(b"mdat", &zeros(mdat_padding).collect::<Vec<_>>());
    if moov_at_end {
        out.extend(mdat);
        out.extend(moov);
        out.extend(uuid.unwrap_or_default());
    } else {
        out.extend(uuid.unwrap_or_default());
        out.extend(moov);
        out.extend(mdat);
    }
    out
}

/// A real, decodable 8x8 JPEG (encoded via the `image` crate).
pub fn tiny_jpeg() -> Vec<u8> {
    let mut out = Vec::new();
    let pixels = vec![128u8; 8 * 8 * 3];
    image::codecs::jpeg::JpegEncoder::new(&mut out)
        .encode(&pixels, 8, 8, image::ExtendedColorType::Rgb8)
        .expect("encode tiny jpeg");
    out
}

const PRVW_UUID: [u8; 16] = [
    0xea, 0xf4, 0x2b, 0x5e, 0x1c, 0x98, 0x4b, 0x88, 0xb9, 0xfb, 0xb7, 0xdc, 0x40, 0x6e, 0x4d, 0x16,
];

pub(crate) fn gradient(w: u32, h: u32) -> Vec<u8> {
    let mut px = Vec::with_capacity((w * h * 3) as usize);
    for y in 0..h {
        for x in 0..w {
            px.extend([(x * 255 / w.max(1)) as u8, (y * 255 / h.max(1)) as u8, 128]);
        }
    }
    px
}

/// A real, decodable `w` x `h` JPEG (colour gradient).
pub fn jpeg_image(w: u32, h: u32) -> Vec<u8> {
    let mut out = Vec::new();
    image::codecs::jpeg::JpegEncoder::new(&mut out)
        .encode(&gradient(w, h), w, h, image::ExtendedColorType::Rgb8)
        .expect("encode jpeg");
    out
}

/// A real, decodable `w` x `h` PNG (colour gradient).
pub fn png_image(w: u32, h: u32) -> Vec<u8> {
    use image::ImageEncoder;
    let mut out = Vec::new();
    image::codecs::png::PngEncoder::new(&mut out)
        .write_image(&gradient(w, h), w, h, image::ExtendedColorType::Rgb8)
        .expect("encode png");
    out
}

/// Like `cr3` (Canon metadata) plus a top-level uuid(eaf42b5e-...) box holding a `PRVW` box with a real
/// `w` x `h` JPEG: PRVW = u32 0, u16 1, u16 width, u16 height, u16 1, u32 JPEG length, JPEG (big endian).
pub fn cr3_with_prvw(w: u16, h: u16) -> Vec<u8> {
    let a = tiff_blob(&ExifSpec {
        make: Some("Canon".into()),
        ..Default::default()
    });
    let mut out = cr3(&a, &a, 1000);
    let jpeg = jpeg_image(u32::from(w), u32::from(h));
    let mut prvw = 0u32.to_be_bytes().to_vec();
    prvw.extend(1u16.to_be_bytes());
    prvw.extend(w.to_be_bytes());
    prvw.extend(h.to_be_bytes());
    prvw.extend(1u16.to_be_bytes());
    prvw.extend((jpeg.len() as u32).to_be_bytes());
    prvw.extend(jpeg);
    let mut uuid = PRVW_UUID.to_vec();
    uuid.extend([0u8; 8]);
    uuid.extend(bx(b"PRVW", &prvw));
    out.extend(bx(b"uuid", &uuid));
    out
}

#[cfg(test)]
mod tests;
