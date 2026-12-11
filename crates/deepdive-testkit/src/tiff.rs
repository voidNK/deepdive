//! Synthetic TIFF/EXIF blob builder.

#[derive(Default, Clone)]
pub struct GpsSpec {
    pub lat: f64,
    pub lat_ref: char,
    pub lon: f64,
    pub lon_ref: char,
    pub alt: Option<f64>,
    pub dir: Option<f64>,
    pub status: Option<char>,
}

#[derive(Default, Clone)]
pub struct ExifSpec {
    pub big_endian: bool,
    pub make: Option<String>,
    pub model: Option<String>,
    pub lens: Option<String>,
    pub datetime_original: Option<String>,
    pub offset_time_original: Option<String>,
    pub iso: Option<u16>,
    pub f_number: Option<(u32, u32)>,
    pub exposure: Option<(u32, u32)>,
    pub focal: Option<(u32, u32)>,
    pub focal35: Option<u16>,
    pub flash: Option<u16>,
    pub orientation: Option<u16>,
    pub width: Option<u32>,
    pub height: Option<u32>,
    pub gps: Option<GpsSpec>,
    pub thumbnail: Option<Vec<u8>>,
    pub maker_note: Option<Vec<u8>>,
}

const T_BYTE: u16 = 1;
const T_ASCII: u16 = 2;
const T_SHORT: u16 = 3;
const T_LONG: u16 = 4;
const T_RATIONAL: u16 = 5;
const T_UNDEFINED: u16 = 7;

struct Entry {
    tag: u16,
    typ: u16,
    count: u32,
    val: Vec<u8>,
}

#[derive(Clone, Copy)]
struct Enc(bool);

impl Enc {
    fn u16(self, v: u16) -> [u8; 2] {
        if self.0 { v.to_be_bytes() } else { v.to_le_bytes() }
    }
    fn u32(self, v: u32) -> [u8; 4] {
        if self.0 { v.to_be_bytes() } else { v.to_le_bytes() }
    }
    fn short(self, tag: u16, v: u16) -> Entry {
        Entry {
            tag,
            typ: T_SHORT,
            count: 1,
            val: self.u16(v).to_vec(),
        }
    }
    fn long(self, tag: u16, v: u32) -> Entry {
        Entry {
            tag,
            typ: T_LONG,
            count: 1,
            val: self.u32(v).to_vec(),
        }
    }
    fn ascii(self, tag: u16, s: &str) -> Entry {
        let mut val = s.as_bytes().to_vec();
        val.push(0);
        Entry {
            tag,
            typ: T_ASCII,
            count: val.len() as u32,
            val,
        }
    }
    fn rationals(self, tag: u16, r: &[(u32, u32)]) -> Entry {
        let mut val = Vec::new();
        for &(n, d) in r {
            val.extend(self.u32(n));
            val.extend(self.u32(d));
        }
        Entry {
            tag,
            typ: T_RATIONAL,
            count: r.len() as u32,
            val,
        }
    }
}

fn raw(tag: u16, typ: u16, val: &[u8]) -> Entry {
    Entry {
        tag,
        typ,
        count: val.len() as u32,
        val: val.to_vec(),
    }
}

fn set_long(e: Enc, entries: &mut [Entry], tag: u16, v: u32) {
    for en in entries.iter_mut().filter(|x| x.tag == tag) {
        en.val = e.u32(v).to_vec();
    }
}

fn dms(e: Enc, tag: u16, v: f64) -> Entry {
    let a = v.abs();
    let d = a.floor();
    let m = ((a - d) * 60.0).floor();
    let s = ((a - d) * 60.0 - m) * 60.0;
    e.rationals(
        tag,
        &[
            (d as u32, 1),
            (m as u32, 1),
            (((s * 10000.0).round() as u32).min(599_999), 10000),
        ],
    )
}

fn ifd_size(n: usize) -> u32 {
    (2 + 12 * n + 4) as u32
}

fn serialize(e: Enc, mut entries: Vec<Entry>, next: u32, data_base: u32, data: &mut Vec<u8>) -> Vec<u8> {
    entries.sort_by_key(|x| x.tag);
    let mut out = Vec::new();
    out.extend(e.u16(entries.len() as u16));
    for en in &entries {
        out.extend(e.u16(en.tag));
        out.extend(e.u16(en.typ));
        out.extend(e.u32(en.count));
        if en.val.len() <= 4 {
            out.extend(&en.val);
            out.extend(std::iter::repeat_n(0u8, 4 - en.val.len()));
        } else {
            out.extend(e.u32(data_base + data.len() as u32));
            data.extend(&en.val);
            if data.len() % 2 == 1 {
                data.push(0);
            }
        }
    }
    out.extend(e.u32(next));
    out
}

/// IFD0, Exif and GPS entries derived from the spec (pointer tags hold placeholder 0 values).
fn spec_ifds(e: Enc, spec: &ExifSpec, strip: Option<(u32, u32)>) -> (Vec<Entry>, Vec<Entry>, Vec<Entry>, bool) {
    let mut ifd0 = Vec::new();
    let mut exif = Vec::new();
    let mut gps = Vec::new();

    if let Some(v) = &spec.make {
        ifd0.push(e.ascii(0x010F, v));
    }
    if let Some(v) = &spec.model {
        ifd0.push(e.ascii(0x0110, v));
    }
    if let Some(v) = spec.orientation {
        ifd0.push(e.short(0x0112, v));
    }
    if let Some(v) = spec.width {
        ifd0.push(e.long(0x0100, v));
        exif.push(e.long(0xA002, v));
    }
    if let Some(v) = spec.height {
        ifd0.push(e.long(0x0101, v));
        exif.push(e.long(0xA003, v));
    }
    if let Some((off, len)) = strip {
        ifd0.push(e.long(0x0111, off));
        ifd0.push(e.long(0x0117, len));
    }

    if let Some(v) = &spec.datetime_original {
        exif.push(e.ascii(0x9003, v));
    }
    if let Some(v) = &spec.offset_time_original {
        exif.push(e.ascii(0x9011, v));
    }
    if let Some(v) = spec.iso {
        exif.push(e.short(0x8827, v));
    }
    if let Some(v) = spec.f_number {
        exif.push(e.rationals(0x829D, &[v]));
    }
    if let Some(v) = spec.exposure {
        exif.push(e.rationals(0x829A, &[v]));
    }
    if let Some(v) = spec.focal {
        exif.push(e.rationals(0x920A, &[v]));
    }
    if let Some(v) = spec.focal35 {
        exif.push(e.short(0xA405, v));
    }
    if let Some(v) = spec.flash {
        exif.push(e.short(0x9209, v));
    }
    if let Some(v) = &spec.lens {
        exif.push(e.ascii(0xA434, v));
    }
    if let Some(v) = &spec.maker_note {
        exif.push(raw(0x927C, T_UNDEFINED, v));
    }
    let has_exif = !exif.is_empty();
    if has_exif {
        exif.push(raw(0x9000, T_UNDEFINED, b"0232"));
        ifd0.push(e.long(0x8769, 0));
    }

    if let Some(g) = &spec.gps {
        gps.push(raw(0x0000, T_BYTE, &[2, 3, 0, 0]));
        gps.push(e.ascii(0x0001, &g.lat_ref.to_string()));
        gps.push(dms(e, 0x0002, g.lat));
        gps.push(e.ascii(0x0003, &g.lon_ref.to_string()));
        gps.push(dms(e, 0x0004, g.lon));
        if let Some(a) = g.alt {
            gps.push(raw(0x0005, T_BYTE, &[u8::from(a < 0.0)]));
            gps.push(e.rationals(0x0006, &[((a.abs() * 100.0).round() as u32, 100)]));
        }
        if let Some(s) = g.status {
            gps.push(e.ascii(0x0009, &s.to_string()));
        }
        if let Some(d) = g.dir {
            gps.push(e.ascii(0x0010, "T"));
            gps.push(e.rationals(0x0011, &[((d * 100.0).round() as u32, 100)]));
        }
        ifd0.push(e.long(0x8825, 0));
    }
    (ifd0, exif, gps, has_exif)
}

fn build(spec: &ExifSpec, strip: Option<(u32, u32)>) -> Vec<u8> {
    let e = Enc(spec.big_endian);
    let (mut ifd0, exif, gps, has_exif) = spec_ifds(e, spec, strip);
    let mut ifd1 = Vec::new();

    let thumb = spec.thumbnail.as_deref();
    if let Some(t) = thumb {
        ifd1.push(e.short(0x0103, 6));
        ifd1.push(e.long(0x0201, 0));
        ifd1.push(e.long(0x0202, t.len() as u32));
    }

    // layout: header, IFD0, Exif IFD, GPS IFD, IFD1, data area
    let ifd0_off = 8u32;
    let mut cur = ifd0_off + ifd_size(ifd0.len());
    let exif_off = has_exif.then(|| {
        let o = cur;
        cur += ifd_size(exif.len());
        o
    });
    let gps_off = spec.gps.is_some().then(|| {
        let o = cur;
        cur += ifd_size(gps.len());
        o
    });
    let ifd1_off = thumb.is_some().then(|| {
        let o = cur;
        cur += ifd_size(ifd1.len());
        o
    });
    let data_base = cur;

    if let Some(o) = exif_off {
        set_long(e, &mut ifd0, 0x8769, o);
    }
    if let Some(o) = gps_off {
        set_long(e, &mut ifd0, 0x8825, o);
    }
    let mut data = Vec::new();
    if let Some(t) = thumb {
        set_long(e, &mut ifd1, 0x0201, data_base);
        data.extend(t);
        if data.len() % 2 == 1 {
            data.push(0);
        }
    }

    let mut out = Vec::new();
    out.extend(if spec.big_endian { b"MM\0*" } else { b"II*\0" });
    out.extend(e.u32(ifd0_off));
    out.extend(serialize(e, ifd0, ifd1_off.unwrap_or(0), data_base, &mut data));
    if has_exif {
        out.extend(serialize(e, exif, 0, data_base, &mut data));
    }
    if spec.gps.is_some() {
        out.extend(serialize(e, gps, 0, data_base, &mut data));
    }
    if thumb.is_some() {
        out.extend(serialize(e, ifd1, 0, data_base, &mut data));
    }
    debug_assert_eq!(out.len() as u32, data_base);
    out.extend(data);
    out
}

/// TIFF header, IFD0 -> Exif IFD, GPS IFD, IFD1 (thumbnail). Offsets are relative to the header start.
pub fn tiff_blob(spec: &ExifSpec) -> Vec<u8> {
    build(spec, None)
}

/// Like `tiff_blob`, plus StripOffsets/StripByteCounts pointing at `pixel_padding` zero bytes at the end.
pub fn tiff_file(spec: &ExifSpec, pixel_padding: usize) -> Vec<u8> {
    let len = build(spec, Some((0, pixel_padding as u32))).len() as u32;
    let mut out = build(spec, Some((len, pixel_padding as u32)));
    out.extend(std::iter::repeat_n(0u8, pixel_padding));
    out
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum RawKind {
    Nef,
    Cr2,
    Dng,
    Arw,
}

const PREVIEW_OFF: u32 = 0x20000;
const PREVIEW_LEN: u32 = 300_000;
const RAW_DATA_OFF: u32 = 0x100000;
const RAW_DATA_LEN: u32 = 500_000;

fn put(e: Enc, buf: &mut [u8], at: usize, mut entries: Vec<Entry>, next: u32) -> usize {
    entries.sort_by_key(|x| x.tag);
    let base = at as u32 + ifd_size(entries.len());
    let mut data = Vec::new();
    let table = serialize(e, entries, next, base, &mut data);
    buf[at..at + table.len()].copy_from_slice(&table);
    buf[base as usize..base as usize + data.len()].copy_from_slice(&data);
    base as usize + data.len()
}

fn set(entries: &mut Vec<Entry>, en: Entry) {
    entries.retain(|x| x.tag != en.tag);
    entries.push(en);
}

fn longs(e: Enc, tag: u16, v: &[u32]) -> Entry {
    Entry {
        tag,
        typ: T_LONG,
        count: v.len() as u32,
        val: v.iter().flat_map(|x| e.u32(*x)).collect(),
    }
}

fn jpeg_preview_entries(e: Enc, w: u32, h: u32, off: u32, len: u32) -> Vec<Entry> {
    vec![
        e.long(0x0100, w),
        e.long(0x0101, h),
        e.short(0x0103, 6),
        e.long(0x0201, off),
        e.long(0x0202, len),
    ]
}

fn raw_subifd(e: Enc, width: u32, height: u32, compression: u16) -> Vec<Entry> {
    vec![
        e.long(0x00FE, 0),
        e.long(0x0100, width),
        e.long(0x0101, height),
        e.short(0x0103, compression),
        e.long(0x0111, RAW_DATA_OFF),
        e.long(0x0117, RAW_DATA_LEN),
    ]
}

/// A synthetic TIFF-based RAW file of `file_len` bytes (>= 2 MiB). IFD0 and its siblings sit near the start, the
/// Exif IFD (with its out-of-line values) at the absolute offset `exif_ifd_at`; everything else is zero padding.
/// Previews reference `0x20000..+300000`, RAW data `0x100000..+500000`.
pub fn raw_file(kind: RawKind, spec: &ExifSpec, exif_ifd_at: u64, file_len: usize) -> Vec<u8> {
    assert!(file_len >= 0x200000, "raw_file needs at least 2 MiB");
    let e = Enc(spec.big_endian);
    let (mut ifd0, exif, gps, has_exif) = spec_ifds(e, spec, None);
    let mut buf = vec![0u8; file_len];
    let mut cur = if kind == RawKind::Cr2 { 16usize } else { 8 };

    if has_exif {
        let end = put(e, &mut buf, exif_ifd_at as usize, exif, 0);
        assert!(end <= file_len);
        set(&mut ifd0, e.long(0x8769, exif_ifd_at as u32));
    }
    if spec.gps.is_some() {
        let at = cur;
        cur = put(e, &mut buf, at, gps, 0);
        set(&mut ifd0, e.long(0x8825, at as u32));
    }

    // IFD1 with the (small) thumbnail
    let mut ifd1_next = 0u32;
    let mut ifd1 = None;
    if let Some(t) = &spec.thumbnail {
        let toff = cur;
        buf[toff..toff + t.len()].copy_from_slice(t);
        cur += t.len() + t.len() % 2;
        ifd1 = Some(jpeg_preview_entries(e, 160, 120, toff as u32, t.len() as u32));
    }
    let mut ifd0_next_is_raw = None;

    match kind {
        RawKind::Nef => {
            if spec.make.is_none() {
                set(&mut ifd0, e.ascii(0x010F, "NIKON CORPORATION"));
            }
            let raw_sub = raw_subifd(e, 4000, 3000, 34713);
            let mut prev_sub = jpeg_preview_entries(e, 1620, 1080, PREVIEW_OFF, PREVIEW_LEN);
            prev_sub.push(e.long(0x00FE, 1));
            let raw_at = cur;
            cur = put(e, &mut buf, raw_at, raw_sub, 0);
            let prev_at = cur;
            cur = put(e, &mut buf, prev_at, prev_sub, 0);
            set(&mut ifd0, longs(e, 0x014A, &[prev_at as u32, raw_at as u32]));
        }
        RawKind::Cr2 => {
            if spec.make.is_none() {
                set(&mut ifd0, e.ascii(0x010F, "Canon"));
            }
            let mut raw_ifd = raw_subifd(e, 5184, 3456, 6);
            // CR2Slices marks the RAW IFD (also uses Compression 6, like the preview)
            raw_ifd.push(Entry {
                tag: 0xC640,
                typ: T_SHORT,
                count: 3,
                val: [1u16, 2592, 2592].iter().flat_map(|x| e.u16(*x)).collect(),
            });
            let raw_at = cur;
            cur = put(e, &mut buf, raw_at, raw_ifd, 0);
            buf[8..10].copy_from_slice(b"CR");
            buf[10..12].copy_from_slice(&[2, 0]);
            buf[12..16].copy_from_slice(&e.u32(raw_at as u32));
            set(&mut ifd0, e.long(0x0100, 1620));
            set(&mut ifd0, e.long(0x0101, 1080));
            set(&mut ifd0, e.short(0x0103, 6));
            set(&mut ifd0, e.long(0x0111, PREVIEW_OFF));
            set(&mut ifd0, e.long(0x0117, PREVIEW_LEN));
            ifd1_next = raw_at as u32;
            ifd0_next_is_raw = Some(raw_at as u32);
        }
        RawKind::Dng => {
            let mut raw_sub = raw_subifd(e, 6000, 4000, 7);
            // DefaultCropSize (LONG[2], stored out of line): the visible image size
            raw_sub.push(longs(e, 0xC620, &[5976, 3984]));
            let mut prev_sub = raw_subifd(e, 1024, 683, 7);
            set(&mut prev_sub, e.long(0x00FE, 1));
            set(&mut prev_sub, e.long(0x0111, PREVIEW_OFF));
            set(&mut prev_sub, e.long(0x0117, PREVIEW_LEN));
            let raw_at = cur;
            cur = put(e, &mut buf, raw_at, raw_sub, 0);
            let prev_at = cur;
            cur = put(e, &mut buf, prev_at, prev_sub, 0);
            set(&mut ifd0, longs(e, 0x014A, &[raw_at as u32, prev_at as u32]));
            set(&mut ifd0, raw(0xC612, T_BYTE, &[1, 4, 0, 0]));
            set(
                &mut ifd0,
                e.ascii(0xC614, spec.model.as_deref().unwrap_or("Generic DNG Camera")),
            );
            set(&mut ifd0, e.long(0x00FE, 1));
            set(&mut ifd0, e.short(0x0103, 1));
        }
        RawKind::Arw => {
            if spec.make.is_none() {
                set(&mut ifd0, e.ascii(0x010F, "SONY"));
            }
            let raw_sub = raw_subifd(e, 6000, 4000, 32767);
            let raw_at = cur;
            cur = put(e, &mut buf, raw_at, raw_sub, 0);
            set(&mut ifd0, longs(e, 0x014A, &[raw_at as u32]));
            set(&mut ifd0, e.long(0x0201, PREVIEW_OFF));
            set(&mut ifd0, e.long(0x0202, PREVIEW_LEN));
        }
    }

    let mut ifd0_next = ifd0_next_is_raw.unwrap_or(0);
    if let Some(entries) = ifd1 {
        let at = cur;
        cur = put(e, &mut buf, at, entries, ifd1_next);
        ifd0_next = at as u32;
    }
    let ifd0_at = cur;
    assert!(cur + 4096 < PREVIEW_OFF as usize, "low region overflow");
    put(e, &mut buf, ifd0_at, ifd0, ifd0_next);
    buf[0..4].copy_from_slice(if spec.big_endian { b"MM\0*" } else { b"II*\0" });
    buf[4..8].copy_from_slice(&e.u32(ifd0_at as u32));
    buf
}

/// A synthetic TIFF-based RAW whose IFD0 lists one JPEG SubIFD per `(width, height)` in `previews`, each pointing
/// at a real, decodable JPEG of that size inside the file. `kind` only selects the Make.
pub fn raw_file_with_previews(kind: RawKind, previews: &[(u32, u32)]) -> Vec<u8> {
    const DATA_AT: usize = 0x2000;
    let e = Enc(false);
    let jpegs: Vec<Vec<u8>> = previews.iter().map(|&(w, h)| crate::jpeg_image(w, h)).collect();
    let total: usize = jpegs.iter().map(|j| j.len() + j.len() % 2).sum();
    let mut buf = vec![0u8; DATA_AT + total];
    let mut cur = 8usize;
    let mut sub_offsets = Vec::new();
    let mut data_at = DATA_AT;
    for (&(w, h), j) in previews.iter().zip(&jpegs) {
        buf[data_at..data_at + j.len()].copy_from_slice(j);
        let mut entries = jpeg_preview_entries(e, w, h, data_at as u32, j.len() as u32);
        entries.push(e.long(0x00FE, 1));
        data_at += j.len() + j.len() % 2;
        sub_offsets.push(cur as u32);
        cur = put(e, &mut buf, cur, entries, 0);
    }
    let make = match kind {
        RawKind::Nef => "NIKON CORPORATION",
        RawKind::Cr2 => "Canon",
        RawKind::Dng => "Generic DNG Camera",
        RawKind::Arw => "SONY",
    };
    let mut ifd0 = vec![e.ascii(0x010F, make)];
    if !sub_offsets.is_empty() {
        ifd0.push(longs(e, 0x014A, &sub_offsets));
    }
    assert!(cur + 1024 < DATA_AT, "low region overflow");
    let ifd0_at = cur;
    put(e, &mut buf, ifd0_at, ifd0, 0);
    buf[0..4].copy_from_slice(b"II*\0");
    buf[4..8].copy_from_slice(&e.u32(ifd0_at as u32));
    buf
}

/// A real, decodable uncompressed RGB TIFF of `w` x `h` pixels (colour gradient) whose IFD1 carries a decodable
/// JPEG thumbnail of `thumb` size (JPEGInterchangeFormat), like the EXIF thumbnail scanners and cameras write.
pub fn tiff_image_with_thumbnail(w: u32, h: u32, thumb: (u32, u32)) -> Vec<u8> {
    const PIXELS_AT: usize = 0x400;
    let e = Enc(false);
    let pixels = crate::gradient(w, h);
    let jpeg = crate::jpeg_image(thumb.0, thumb.1);
    let jpeg_at = PIXELS_AT + pixels.len() + pixels.len() % 2;
    let mut buf = vec![0u8; jpeg_at + jpeg.len()];
    buf[PIXELS_AT..PIXELS_AT + pixels.len()].copy_from_slice(&pixels);
    buf[jpeg_at..].copy_from_slice(&jpeg);
    let ifd1_at = 8usize;
    let ifd1 = jpeg_preview_entries(e, thumb.0, thumb.1, jpeg_at as u32, jpeg.len() as u32);
    let ifd0_at = put(e, &mut buf, ifd1_at, ifd1, 0);
    let ifd0 = vec![
        e.long(0x0100, w),
        e.long(0x0101, h),
        Entry {
            tag: 0x0102,
            typ: T_SHORT,
            count: 3,
            val: [8u16; 3].iter().flat_map(|v| e.u16(*v)).collect(),
        },
        e.short(0x0103, 1),
        e.short(0x0106, 2),
        e.long(0x0111, PIXELS_AT as u32),
        e.short(0x0115, 3),
        e.long(0x0116, h),
        e.long(0x0117, pixels.len() as u32),
        e.short(0x011C, 1),
    ];
    let end = put(e, &mut buf, ifd0_at, ifd0, ifd1_at as u32);
    assert!(end <= PIXELS_AT, "low region overflow");
    buf[0..4].copy_from_slice(b"II*\0");
    buf[4..8].copy_from_slice(&e.u32(ifd0_at as u32));
    buf
}
