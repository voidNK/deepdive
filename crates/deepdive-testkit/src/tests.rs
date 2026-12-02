use super::*;

fn find(h: &[u8], n: &[u8]) -> usize {
    h.windows(n.len()).position(|w| w == n).expect("needle not found")
}

fn has(h: &[u8], n: &[u8]) -> bool {
    h.windows(n.len()).any(|w| w == n)
}

#[test]
fn tiff_blob_has_header() {
    let t = tiff_blob(&ExifSpec::default());
    assert_eq!(&t[..4], b"II*\0");
}

#[test]
fn tiff_blob_big_endian() {
    let t = tiff_blob(&ExifSpec {
        big_endian: true,
        ..Default::default()
    });
    assert_eq!(&t[..4], b"MM\0*");
}

#[test]
fn tiff_blob_parses_with_exif_crate() {
    let t = tiff_blob(&ExifSpec {
        make: Some("Canon".into()),
        iso: Some(200),
        ..Default::default()
    });
    let ex = exif::Reader::new().read_raw(t).unwrap();
    assert!(ex.get_field(exif::Tag::Make, exif::In::PRIMARY).is_some());
    assert!(
        ex.get_field(exif::Tag::PhotographicSensitivity, exif::In::PRIMARY)
            .is_some()
    );
}

fn full_spec(big_endian: bool) -> ExifSpec {
    ExifSpec {
        big_endian,
        make: Some("Canon".into()),
        model: Some("EOS R5".into()),
        lens: Some("RF24-70mm F2.8 L IS USM".into()),
        datetime_original: Some("2024:05:17 14:03:09".into()),
        offset_time_original: Some("+02:00".into()),
        iso: Some(400),
        f_number: Some((28, 10)),
        exposure: Some((1, 250)),
        focal: Some((500, 10)),
        focal35: Some(50),
        flash: Some(16),
        orientation: Some(6),
        width: Some(8192),
        height: Some(5464),
        gps: Some(GpsSpec {
            lat: 48.5,
            lat_ref: 'N',
            lon: 9.25,
            lon_ref: 'E',
            alt: Some(512.0),
            dir: Some(90.0),
            status: Some('A'),
        }),
        thumbnail: Some(vec![0xFF, 0xD8, 1, 2, 3, 4, 0xFF, 0xD9]),
        maker_note: Some(vec![9; 40]),
    }
}

#[test]
fn tiff_blob_full_spec_roundtrips_both_endians() {
    for be in [false, true] {
        let t = tiff_blob(&full_spec(be));
        let ex = exif::Reader::new().read_raw(t).unwrap();
        let s = |tag| {
            ex.get_field(tag, exif::In::PRIMARY)
                .unwrap()
                .display_value()
                .to_string()
        };
        assert_eq!(s(exif::Tag::Make), "\"Canon\"");
        assert_eq!(s(exif::Tag::Model), "\"EOS R5\"");
        assert_eq!(s(exif::Tag::DateTimeOriginal), "2024-05-17 14:03:09");
        assert_eq!(s(exif::Tag::OffsetTimeOriginal), "\"+02:00\"");
        assert_eq!(s(exif::Tag::LensModel), "\"RF24-70mm F2.8 L IS USM\"");
        assert_eq!(s(exif::Tag::PixelXDimension), "8192");
        assert_eq!(s(exif::Tag::PixelYDimension), "5464");
        assert_eq!(s(exif::Tag::GPSLatitudeRef), "N");
        assert_eq!(s(exif::Tag::GPSLatitude), "48 deg 30 min 0 sec");
        assert_eq!(s(exif::Tag::GPSLongitude), "9 deg 15 min 0 sec");
        let orient = ex.get_field(exif::Tag::Orientation, exif::In::PRIMARY).unwrap();
        assert_eq!(orient.value.get_uint(0), Some(6));
        let mn = ex.get_field(exif::Tag::MakerNote, exif::In::PRIMARY).unwrap();
        assert!(matches!(&mn.value, exif::Value::Undefined(v, _) if v == &vec![9u8; 40]));
        let off = ex
            .get_field(exif::Tag::JPEGInterchangeFormat, exif::In::THUMBNAIL)
            .unwrap();
        let off = off.value.get_uint(0).unwrap() as usize;
        let len = ex
            .get_field(exif::Tag::JPEGInterchangeFormatLength, exif::In::THUMBNAIL)
            .unwrap();
        let len = len.value.get_uint(0).unwrap() as usize;
        assert_eq!(&ex.buf()[off..off + len], &[0xFF, 0xD8, 1, 2, 3, 4, 0xFF, 0xD9]);
    }
}

#[test]
fn tiff_file_appends_pixel_padding() {
    let spec = ExifSpec {
        make: Some("X".into()),
        ..Default::default()
    };
    let f = tiff_file(&spec, 1000);
    // two extra inline IFD0 entries (StripOffsets, StripByteCounts), 12 bytes each
    assert_eq!(f.len(), tiff_blob(&spec).len() + 24 + 1000);
    assert!(f[f.len() - 1000..].iter().all(|&b| b == 0));
    let ex = exif::Reader::new().read_raw(f.clone()).unwrap();
    let off = ex
        .get_field(exif::Tag::StripOffsets, exif::In::PRIMARY)
        .unwrap()
        .value
        .get_uint(0)
        .unwrap();
    assert_eq!(off as usize, f.len() - 1000);
}

#[test]
fn iptc_and_irb_structure() {
    let iim = iptc_iim(&[(2, 5, b"Title"), (2, 25, b"kw")]);
    assert_eq!(&iim[..5], &[0x1C, 2, 5, 0, 5]);
    assert_eq!(iim.len(), 10 + 7);
    let irb = photoshop_irb(&iim, Some([7; 16]));
    assert!(irb.starts_with(b"Photoshop 3.0\08BIM\x04\x04"));
    assert!(has(&irb, b"8BIM\x04\x25"));
    assert!(photoshop_irb(&iim, None).len() < irb.len());
}

#[test]
fn xmp_packet_wraps_body() {
    let x = xmp_packet("<dc:title>t</dc:title>");
    assert!(x.contains("<x:xmpmeta"));
    assert!(x.contains("<rdf:Description"));
    assert!(x.contains("<dc:title>t</dc:title>"));
    assert!(x.contains("xmlns:dc="));
}

#[test]
fn jpeg_padding_makes_big_file() {
    assert!(jpeg(None, None, None, 20_000_000).len() > 20_000_000);
}

#[test]
fn jpeg_starts_and_ends() {
    let j = jpeg(None, None, None, 10);
    assert_eq!(&j[..2], &[0xFF, 0xD8]);
    assert_eq!(&j[j.len() - 2..], &[0xFF, 0xD9]);
}

#[test]
fn jpeg_segments() {
    let t = tiff_blob(&full_spec(false));
    let j = jpeg(Some(&t), Some(b"irb"), Some("<x/>"), 5);
    assert_eq!(&j[2..4], &[0xFF, 0xE1]);
    let len = u16::from_be_bytes([j[4], j[5]]) as usize;
    assert_eq!(len, t.len() + 6 + 2);
    assert_eq!(&j[6..12], b"Exif\0\0");
    assert!(has(&j, b"http://ns.adobe.com/xap/1.0/\0"));
    assert!(has(&j, &[0xFF, 0xED]));
    // padding contains no 0xFF between the SOS header and EOI
    let sos = find(&j, &[0xFF, 0xDA]);
    assert!(j[sos + 10..j.len() - 2].iter().all(|&b| b != 0xFF));
}

#[test]
fn tiny_jpeg_decodes() {
    assert_eq!(image::load_from_memory(&tiny_jpeg()).unwrap().width(), 8);
}

#[test]
fn png_chunks_and_crc() {
    let t = tiff_blob(&ExifSpec::default());
    let p = png_with_exif(&t, 50);
    assert_eq!(&p[..8], b"\x89PNG\r\n\x1a\n");
    let mut i = 8;
    let mut kinds = vec![];
    while i < p.len() {
        let len = u32::from_be_bytes(p[i..i + 4].try_into().unwrap()) as usize;
        let crc = u32::from_be_bytes(p[i + 8 + len..i + 12 + len].try_into().unwrap());
        assert_eq!(crc, crc32fast::hash(&p[i + 4..i + 8 + len]));
        kinds.push(p[i + 4..i + 8].to_vec());
        i += 12 + len;
    }
    assert_eq!(i, p.len());
    assert_eq!(kinds.first().unwrap(), b"IHDR");
    assert_eq!(kinds.last().unwrap(), b"IEND");
    assert!(kinds.iter().any(|k| k == b"eXIf"));
}

#[test]
fn webp_riff_sizes() {
    let t = tiff_blob(&ExifSpec::default());
    let w = webp(Some(&t), Some("<x/>"), 101);
    assert_eq!(&w[..4], b"RIFF");
    assert_eq!(&w[8..12], b"WEBP");
    assert_eq!(u32::from_le_bytes(w[4..8].try_into().unwrap()) as usize, w.len() - 8);
    assert_eq!(w.len() % 2, 0);
    assert!(has(&w, b"EXIF") && has(&w, b"XMP "));
}

fn top_boxes(b: &[u8]) -> Vec<String> {
    let (mut i, mut v) = (0, vec![]);
    while i < b.len() {
        let sz = u32::from_be_bytes(b[i..i + 4].try_into().unwrap()) as usize;
        v.push(String::from_utf8_lossy(&b[i + 4..i + 8]).into_owned());
        i += sz;
    }
    assert_eq!(i, b.len());
    v
}

#[test]
fn heic_boxes_and_iloc_points_at_exif() {
    let t = tiff_blob(&full_spec(true));
    let h = heic_with_exif(&t, 64);
    assert_eq!(top_boxes(&h), ["ftyp", "meta", "mdat"]);
    assert_eq!(&h[8..12], b"heic");
    assert!(has(&h, b"hdlr") && has(&h, b"iinf") && has(&h, b"infe"));
    // iloc: after fourcc: ver/flags(4) sizes(2) count(2) id(2) dref(2) extents(2) off(4) len(4)
    let p = find(&h, b"iloc") + 4;
    let off = u32::from_be_bytes(h[p + 14..p + 18].try_into().unwrap()) as usize;
    let len = u32::from_be_bytes(h[p + 18..p + 22].try_into().unwrap()) as usize;
    let hdr = u32::from_be_bytes(h[off..off + 4].try_into().unwrap()) as usize;
    assert_eq!(&h[off + 4 + hdr - 6..off + 4 + hdr], b"Exif\0\0");
    assert_eq!(&h[off + 4 + hdr..off + len], &t[..]);
}

#[test]
fn cr3_boxes() {
    let c1 = tiff_blob(&ExifSpec::default());
    let c2 = tiff_blob(&full_spec(false));
    let c = cr3(&c1, &c2, 32);
    assert_eq!(top_boxes(&c), ["ftyp", "moov", "mdat"]);
    assert_eq!(&c[8..12], b"crx ");
    let uuid = [
        0x85, 0xc0, 0xb6, 0x87, 0x82, 0x0f, 0x11, 0xe0, 0x81, 0x11, 0xf4, 0xce, 0x46, 0x2b, 0x6a, 0x48,
    ];
    assert!(has(&c, &uuid));
    assert!(has(&c, b"CMT1") && has(&c, b"CMT2"));
    assert!(has(&c, &c2));
}

#[test]
fn mp4_moov_at_end_puts_mdat_first() {
    let m = mp4_with_xmp("<x/>", 100, true);
    assert_eq!(&m[4..8], b"ftyp");
    assert!(find(&m, b"mdat") < find(&m, b"moov"));
    let n = mp4_with_xmp("<x/>", 100, false);
    assert!(find(&n, b"moov") < find(&n, b"mdat"));
    let u = [
        0xbe, 0x7a, 0xcf, 0xcb, 0x97, 0xa9, 0x42, 0xe8, 0x9c, 0x71, 0x99, 0x94, 0x91, 0xe3, 0xaf, 0xac,
    ];
    // at-end case: first occurrence of the XMP payload lies after the whole mdat box
    let mdat_end = find(&m, b"mdat") - 4 + 8 + 100;
    assert!(find(&m, b"<x/>") >= mdat_end);
    assert_eq!(top_boxes(&m), ["ftyp", "mdat", "moov", "uuid"]);
    let only_uuid = mp4_with_xmp_in("<x/>", 10, false, true, false);
    assert!(!has(&only_uuid, b"XMP_") && has(&only_uuid, &u));
    let only_udta = mp4_with_xmp_in("<x/>", 10, true, false, true);
    assert!(has(&only_udta, b"XMP_") && !has(&only_udta, &u));
    top_boxes(&only_udta);
    for f in [&m, &n] {
        top_boxes(f);
        assert!(has(f, b"XMP_"));
        assert!(has(f, &u));
    }
}
