use std::collections::HashMap;
use std::io::{Read, Seek};

use anyhow::{Result, bail};

use super::jpeg::JpegSegments;
use super::reader::read_exact_at;
use super::tiff::PreviewRef;

const EXIF_SIG: &[u8] = b"Exif\0\0";
const PNG_SIG: &[u8] = b"\x89PNG\r\n\x1a\n";
const PNG_XMP_KEY: &[u8] = b"XML:com.adobe.xmp";
const MAX_BOXES: usize = 10_000;
const MAX_DEPTH: usize = 8;
/// Largest metadata payload (Exif/XMP/CMT) loaded into memory.
const MAX_PAYLOAD: u64 = 1024 * 1024;
const MAX_ILOC: u64 = 256 * 1024;
const MAX_EXTENTS_PER_ITEM: usize = 64;
const MAX_EXTENTS_TOTAL: usize = 4096;
const CR3_UUID: [u8; 16] = [
    0x85, 0xc0, 0xb6, 0x87, 0x82, 0x0f, 0x11, 0xe0, 0x81, 0x11, 0xf4, 0xce, 0x46, 0x2b, 0x6a, 0x48,
];
const PRVW_UUID: [u8; 16] = [
    0xea, 0xf4, 0x2b, 0x5e, 0x1c, 0x98, 0x4b, 0x88, 0xb9, 0xfb, 0xb7, 0xdc, 0x40, 0x6e, 0x4d, 0x16,
];
/// u32, u16, u16 width, u16 height, u16, u32 JPEG length.
const PRVW_HEADER: usize = 16;
const XMP_UUID: [u8; 16] = [
    0xbe, 0x7a, 0xcf, 0xcb, 0x97, 0xa9, 0x42, 0xe8, 0x9c, 0x71, 0x99, 0x94, 0x91, 0xe3, 0xaf, 0xac,
];

fn found_any(o: &JpegSegments) -> bool {
    o.exif.is_some() || o.xmp.is_some() || o.irb.is_some() || !o.exif_extra.is_empty()
}

/// Like the JPEG reader: an error after something was found (e.g. read limit) keeps the findings.
fn finish(out: JpegSegments, res: Result<()>) -> Result<JpegSegments> {
    match res {
        Err(e) if !found_any(&out) => Err(e),
        _ => Ok(out),
    }
}

fn xmp_string(b: &[u8]) -> String {
    String::from_utf8_lossy(b).trim_end_matches('\0').to_string()
}

fn be_u32(b: &[u8]) -> u32 {
    u32::from_be_bytes([b[0], b[1], b[2], b[3]])
}

fn be_u64(b: &[u8]) -> u64 {
    let mut a = [0u8; 8];
    a.copy_from_slice(&b[..8]);
    u64::from_be_bytes(a)
}

fn read_capped<R: Read + Seek>(r: &mut R, off: u64, len: u64) -> Result<Vec<u8>> {
    if len > MAX_PAYLOAD {
        bail!("metadata payload too large ({len} bytes)");
    }
    Ok(read_exact_at(r, off, len as usize)?)
}

// ---------------------------------------------------------------- PNG

/// Walks PNG chunks up to IEND (seeking past IDAT); reads `eXIf` and uncompressed `iTXt` XMP.
pub fn read_png<R: Read + Seek>(r: &mut R) -> Result<JpegSegments> {
    let mut out = JpegSegments::default();
    let res = walk_png(r, &mut out);
    finish(out, res)
}

fn walk_png<R: Read + Seek>(r: &mut R, out: &mut JpegSegments) -> Result<()> {
    if read_exact_at(r, 0, 8)? != PNG_SIG {
        bail!("not a PNG (bad signature)");
    }
    let mut pos: u64 = 8;
    for _ in 0..MAX_BOXES {
        let h = read_exact_at(r, pos, 8)?;
        let len = u64::from(be_u32(&h));
        let kind = &h[4..8];
        let data = pos + 8;
        match kind {
            b"IEND" => return Ok(()),
            b"eXIf" if out.exif.is_none() => out.exif = Some(read_capped(r, data, len)?),
            b"iTXt" if out.xmp.is_none() && len <= MAX_PAYLOAD => {
                let d = read_capped(r, data, len)?;
                if let Some(x) = parse_itxt_xmp(&d) {
                    out.xmp = Some(x);
                }
            }
            _ => {}
        }
        pos = data + len + 4; // payload + CRC
    }
    bail!("too many PNG chunks");
}

fn parse_itxt_xmp(d: &[u8]) -> Option<String> {
    let rest = d.strip_prefix(PNG_XMP_KEY)?.strip_prefix(&[0])?;
    let (&compressed, rest) = rest.split_first()?;
    let rest = rest.get(1..)?; // compression method
    if compressed != 0 {
        return None; // zlib-compressed XMP is not supported
    }
    let lang_end = rest.iter().position(|&b| b == 0)?;
    let rest = &rest[lang_end + 1..];
    let tr_end = rest.iter().position(|&b| b == 0)?;
    Some(xmp_string(&rest[tr_end + 1..]))
}

// ---------------------------------------------------------------- WebP

/// Walks RIFF/WEBP chunks, seeking over the image data; reads `EXIF` and `XMP `.
pub fn read_webp<R: Read + Seek>(r: &mut R) -> Result<JpegSegments> {
    let mut out = JpegSegments::default();
    let res = walk_webp(r, &mut out);
    finish(out, res)
}

fn walk_webp<R: Read + Seek>(r: &mut R, out: &mut JpegSegments) -> Result<()> {
    let h = read_exact_at(r, 0, 12)?;
    if &h[0..4] != b"RIFF" || &h[8..12] != b"WEBP" {
        bail!("not a WebP file");
    }
    let end = 8 + u64::from(u32::from_le_bytes([h[4], h[5], h[6], h[7]]));
    let mut pos: u64 = 12;
    for _ in 0..MAX_BOXES {
        if pos + 8 > end || (out.exif.is_some() && out.xmp.is_some()) {
            return Ok(());
        }
        let c = read_exact_at(r, pos, 8)?;
        let len = u64::from(u32::from_le_bytes([c[4], c[5], c[6], c[7]]));
        let data = pos + 8;
        match &c[0..4] {
            b"EXIF" if out.exif.is_none() => {
                let d = read_capped(r, data, len)?;
                out.exif = Some(match d.strip_prefix(EXIF_SIG) {
                    Some(t) => t.to_vec(),
                    None => d,
                });
            }
            b"XMP " if out.xmp.is_none() => out.xmp = Some(xmp_string(&read_capped(r, data, len)?)),
            _ => {}
        }
        pos = data + len + (len & 1);
    }
    bail!("too many WebP chunks");
}

// ---------------------------------------------------------------- ISOBMFF

struct BoxHeader {
    kind: [u8; 4],
    /// Offset of the payload (after size/type/largesize).
    data: u64,
    /// Offset one past the end of the box.
    end: u64,
}

#[derive(Default)]
struct Walk {
    boxes: usize,
    items: Vec<Item>,
    /// item id -> (construction method, extents)
    locs: HashMap<u32, (u64, Vec<(u64, u64)>)>,
    idat: Option<(u64, u64)>,
}

impl Walk {
    fn count(&mut self) -> Result<()> {
        self.boxes += 1;
        if self.boxes > MAX_BOXES {
            bail!("too many boxes");
        }
        Ok(())
    }
}

struct Item {
    id: u32,
    kind: [u8; 4],
    content_type: Vec<u8>,
}

fn read_box_header<R: Read + Seek>(r: &mut R, pos: u64, parent_end: u64) -> Result<BoxHeader> {
    let h = read_exact_at(r, pos, 8)?;
    let size = u64::from(be_u32(&h));
    let kind = [h[4], h[5], h[6], h[7]];
    let (hdr, end) = match size {
        0 => (8, parent_end),
        1 => {
            let l = read_exact_at(r, pos + 8, 8)?;
            (16, pos.saturating_add(be_u64(&l)))
        }
        s => (8, pos + s),
    };
    if end < pos + hdr || end > parent_end {
        bail!(
            "invalid box size for '{}' at offset {pos}",
            String::from_utf8_lossy(&kind)
        );
    }
    Ok(BoxHeader {
        kind,
        data: pos + hdr,
        end,
    })
}

/// HEIC/AVIF (meta/iinf/iloc: Exif item + `mime` XMP item), CR3 (moov/uuid CMT1+CMT2) and MP4/MOV
/// (uuid XMP or moov/udta/XMP_). Large payloads (mdat) are skipped by seeking.
pub fn read_isobmff<R: Read + Seek>(r: &mut R, file_len: u64) -> Result<JpegSegments> {
    let mut out = JpegSegments::default();
    let mut w = Walk::default();
    let res = walk_boxes(r, 0, file_len, 0, &mut w, &mut out);
    finish(out, res)
}

/// Location of the JPEG preview of a CR3: top-level `uuid` box eaf42b5e-1c98-4b88-b9fb-b7dc406e4d16, 8 bytes
/// after the id the `PRVW` box (u32, u16, u16 width, u16 height, u16, u32 JPEG length, JPEG; big endian).
/// Only box headers and the 16 PRVW header bytes are read.
pub fn cr3_preview<R: Read + Seek>(r: &mut R, file_len: u64) -> Result<Option<PreviewRef>> {
    let mut w = Walk::default();
    let mut pos = 0u64;
    while pos + 8 <= file_len {
        w.count()?;
        let b = read_box_header(r, pos, file_len)?;
        if &b.kind == b"uuid"
            && b.end - b.data >= 16 + 8 + 8 + PRVW_HEADER as u64
            && read_exact_at(r, b.data, 16)? == PRVW_UUID
        {
            let inner = b.data + 16 + 8;
            let p = read_box_header(r, inner, b.end)?;
            if &p.kind == b"PRVW" && p.end - p.data >= PRVW_HEADER as u64 {
                let h = read_exact_at(r, p.data, PRVW_HEADER)?;
                let be16 = |at: usize| u32::from(u16::from_be_bytes([h[at], h[at + 1]]));
                let len = u64::from(be_u32(&h[12..]));
                let offset = p.data + PRVW_HEADER as u64;
                if len == 0 || offset + len > p.end {
                    return Ok(None);
                }
                return Ok(Some(PreviewRef {
                    offset,
                    len,
                    width: Some(be16(6)).filter(|&v| v > 0),
                    height: Some(be16(8)).filter(|&v| v > 0),
                }));
            }
        }
        pos = b.end;
    }
    Ok(None)
}

fn walk_boxes<R: Read + Seek>(
    r: &mut R,
    start: u64,
    end: u64,
    depth: usize,
    w: &mut Walk,
    out: &mut JpegSegments,
) -> Result<()> {
    if depth > MAX_DEPTH {
        bail!("box nesting too deep");
    }
    let mut pos = start;
    while pos + 8 <= end {
        w.count()?;
        let b = read_box_header(r, pos, end)?;
        match &b.kind {
            b"moov" | b"udta" => walk_boxes(r, b.data, b.end, depth + 1, w, out)?,
            b"meta" if depth == 0 && b.data + 4 <= b.end => {
                walk_boxes(r, b.data + 4, b.end, depth + 1, w, out)?;
                resolve_items(r, w, out);
            }
            b"iinf" if depth == 1 => parse_iinf(r, &b, w)?,
            b"iloc" if depth == 1 => parse_iloc(r, &b, w)?,
            b"XMP_" if out.xmp.is_none() => {
                if let Ok(d) = read_capped(r, b.data, b.end - b.data) {
                    out.xmp = Some(xmp_string(&d));
                }
            }
            b"idat" if depth == 1 => w.idat = Some((b.data, b.end)),
            b"uuid" if b.end - b.data >= 16 => {
                let id = read_exact_at(r, b.data, 16)?;
                if id == XMP_UUID && out.xmp.is_none() {
                    if let Ok(d) = read_capped(r, b.data + 16, b.end - b.data - 16) {
                        out.xmp = Some(xmp_string(&d));
                    }
                } else if id == CR3_UUID {
                    walk_cr3(r, b.data + 16, b.end, w, out)?;
                }
            }
            _ => {}
        }
        pos = b.end;
    }
    Ok(())
}

fn walk_cr3<R: Read + Seek>(r: &mut R, start: u64, end: u64, w: &mut Walk, out: &mut JpegSegments) -> Result<()> {
    let mut pos = start;
    while pos + 8 <= end {
        w.count()?;
        let b = read_box_header(r, pos, end)?;
        match &b.kind {
            b"CMT1" if out.exif.is_none() => out.exif = Some(read_capped(r, b.data, b.end - b.data)?),
            b"CMT2" => out.exif_extra.push(read_capped(r, b.data, b.end - b.data)?),
            _ => {}
        }
        pos = b.end;
    }
    Ok(())
}

fn parse_iinf<R: Read + Seek>(r: &mut R, b: &BoxHeader, w: &mut Walk) -> Result<()> {
    let head = read_exact_at(r, b.data, 1)?;
    let count_len = if head[0] == 0 { 2 } else { 4 };
    let mut pos = b.data + 4 + count_len;
    while pos + 8 <= b.end {
        w.count()?;
        let c = read_box_header(r, pos, b.end)?;
        if &c.kind == b"infe" && c.end - c.data <= 4096 {
            let d = read_exact_at(r, c.data, (c.end - c.data) as usize)?;
            if let Some(item) = parse_infe(&d) {
                w.items.push(item);
            }
        }
        pos = c.end;
    }
    Ok(())
}

fn parse_infe(d: &[u8]) -> Option<Item> {
    let version = *d.first()?;
    if version < 2 {
        return None;
    }
    let (id, rest) = if version == 2 {
        (u32::from(u16::from_be_bytes([*d.get(4)?, *d.get(5)?])), d.get(6..)?)
    } else {
        (be_u32(d.get(4..8)?), d.get(8..)?)
    };
    let rest = rest.get(2..)?; // protection index
    let kind: [u8; 4] = rest.get(0..4)?.try_into().ok()?;
    let rest = rest.get(4..)?;
    // item_name\0 [content_type\0 ...]
    let name_end = rest.iter().position(|&b| b == 0)?;
    let rest = &rest[name_end + 1..];
    let ct_end = rest.iter().position(|&b| b == 0).unwrap_or(rest.len());
    Some(Item {
        id,
        kind,
        content_type: rest[..ct_end].to_vec(),
    })
}

struct Be<'a>(&'a [u8]);

impl Be<'_> {
    /// Reads an `n`-byte big-endian unsigned integer (n = 0 yields 0).
    fn uint(&mut self, n: usize) -> Option<u64> {
        if n > 8 || self.0.len() < n {
            return None;
        }
        let (a, b) = self.0.split_at(n);
        self.0 = b;
        Some(a.iter().fold(0u64, |acc, &x| (acc << 8) | u64::from(x)))
    }
}

fn parse_iloc<R: Read + Seek>(r: &mut R, b: &BoxHeader, w: &mut Walk) -> Result<()> {
    let len = b.end - b.data;
    if len > MAX_ILOC {
        return Ok(()); // oversized iloc: skip the box
    }
    let d = read_exact_at(r, b.data, len as usize)?;
    // Unsupported/malformed iloc: keep what was parsed, continue walking.
    let _ = parse_iloc_data(&d, w);
    Ok(())
}

fn parse_iloc_data(d: &[u8], w: &mut Walk) -> Option<()> {
    let version = *d.first()?;
    if version > 2 {
        return None;
    }
    let mut c = Be(d.get(4..)?);
    let sizes = c.uint(2)?;
    let (off_sz, len_sz) = (((sizes >> 12) & 0xF) as usize, ((sizes >> 8) & 0xF) as usize);
    let base_sz = ((sizes >> 4) & 0xF) as usize;
    let idx_sz = if version >= 1 { (sizes & 0xF) as usize } else { 0 };
    let count = if version < 2 { c.uint(2)? } else { c.uint(4)? };
    let mut total_extents = 0usize;
    for _ in 0..count {
        let id = if version < 2 { c.uint(2)? } else { c.uint(4)? } as u32;
        let method = if version >= 1 { c.uint(2)? & 0xF } else { 0 };
        c.uint(2)?; // data_reference_index
        let base = c.uint(base_sz)?;
        let extents = c.uint(2)? as usize;
        // Zero-sized fields would let hostile extent counts consume no input; cap them hard.
        total_extents += extents;
        if extents > MAX_EXTENTS_PER_ITEM || total_extents > MAX_EXTENTS_TOTAL {
            return None;
        }
        let mut list = Vec::with_capacity(extents);
        for _ in 0..extents {
            c.uint(idx_sz)?;
            let off = c.uint(off_sz)?;
            let len = c.uint(len_sz)?;
            list.push((base.checked_add(off)?, len));
        }
        if method <= 1 {
            w.locs.entry(id).or_insert((method, list));
        }
    }
    Some(())
}

fn read_item<R: Read + Seek>(r: &mut R, extents: &[(u64, u64)]) -> Result<Vec<u8>> {
    let total = extents.iter().fold(0u64, |a, e| a.saturating_add(e.1));
    if total > MAX_PAYLOAD {
        bail!("item too large");
    }
    let mut buf = Vec::with_capacity(total as usize);
    for &(off, len) in extents {
        buf.extend(read_exact_at(r, off, len as usize)?);
    }
    Ok(buf)
}

/// Loads an item's bytes; method 1 extents are relative to the `idat` payload.
fn load_item<R: Read + Seek>(r: &mut R, w: &Walk, method: u64, extents: &[(u64, u64)]) -> Result<Vec<u8>> {
    if method == 0 {
        return read_item(r, extents);
    }
    let Some((start, end)) = w.idat else {
        bail!("item in idat but no idat box");
    };
    let mut abs = Vec::with_capacity(extents.len());
    for &(off, len) in extents {
        let s = start.saturating_add(off);
        if s.saturating_add(len) > end {
            bail!("idat extent out of range");
        }
        abs.push((s, len));
    }
    read_item(r, &abs)
}

fn resolve_items<R: Read + Seek>(r: &mut R, w: &mut Walk, out: &mut JpegSegments) {
    for item in std::mem::take(&mut w.items) {
        let Some((method, extents)) = w.locs.get(&item.id) else {
            continue;
        };
        // A broken item is skipped so later items (e.g. XMP) are still found.
        if &item.kind == b"Exif" && out.exif.is_none() {
            let Ok(d) = load_item(r, w, *method, extents) else {
                continue;
            };
            let skip = d.get(0..4).and_then(|b| 4usize.checked_add(be_u32(b) as usize));
            if let Some(t) = skip.and_then(|s| d.get(s..)).filter(|t| !t.is_empty()) {
                out.exif = Some(t.to_vec());
            }
        } else if &item.kind == b"mime"
            && item.content_type.starts_with(b"application/rdf+xml")
            && out.xmp.is_none()
            && let Ok(d) = load_item(r, w, *method, extents)
        {
            out.xmp = Some(xmp_string(&d));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::extract::reader::{BoundedReader, MAX_META_READ};
    use deepdive_testkit::{
        ExifSpec, cr3, heic_with_exif, mp4_with_xmp, mp4_with_xmp_in, png_with_exif, tiff_blob, webp, xmp_packet,
    };
    use std::io::Cursor;

    fn bounded(f: Vec<u8>) -> (BoundedReader<Cursor<Vec<u8>>>, u64) {
        let len = f.len() as u64;
        (BoundedReader::new(Cursor::new(f), MAX_META_READ), len)
    }

    #[test]
    fn png_exif_found_reading_little() {
        let t = tiff_blob(&ExifSpec {
            iso: Some(100),
            ..Default::default()
        });
        let f = png_with_exif(&t, 20_000_000);
        let mut r = BoundedReader::new(Cursor::new(f), MAX_META_READ);
        let seg = read_png(&mut r).unwrap();
        assert_eq!(seg.exif.as_deref(), Some(t.as_slice()));
        assert!(r.bytes_read() < 64 * 1024);
    }

    #[test]
    fn png_non_png_is_error() {
        assert!(read_png(&mut Cursor::new(b"GIF89a....".to_vec())).is_err());
    }

    #[test]
    fn png_itxt_xmp() {
        let xmp = xmp_packet("");
        let mut f = b"\x89PNG\r\n\x1a\n".to_vec();
        let mut d = b"XML:com.adobe.xmp\0\0\0\0\0".to_vec();
        d.extend(xmp.as_bytes());
        f.extend((d.len() as u32).to_be_bytes());
        f.extend(b"iTXt");
        f.extend(&d);
        f.extend([0u8; 4]);
        f.extend(0u32.to_be_bytes());
        f.extend(b"IDAT");
        f.extend([0u8; 4]);
        let seg = read_png(&mut Cursor::new(f)).unwrap();
        assert_eq!(seg.xmp.as_deref(), Some(xmp.as_str()));
    }

    #[test]
    fn webp_exif_and_xmp() {
        let t = tiff_blob(&ExifSpec {
            iso: Some(200),
            ..Default::default()
        });
        let xmp = xmp_packet("");
        let f = webp(Some(&t), Some(&xmp), 5_000_000);
        let mut r = BoundedReader::new(Cursor::new(f), MAX_META_READ);
        let seg = read_webp(&mut r).unwrap();
        assert_eq!(seg.exif.as_deref(), Some(t.as_slice()));
        assert!(seg.xmp.is_some());
        assert!(r.bytes_read() < 64 * 1024);
    }

    #[test]
    fn webp_exif_with_prefix_is_stripped() {
        let t = tiff_blob(&ExifSpec::default());
        let mut p = b"Exif\0\0".to_vec();
        p.extend(&t);
        let seg = read_webp(&mut Cursor::new(webp(Some(&p), None, 0))).unwrap();
        assert_eq!(seg.exif.as_deref(), Some(t.as_slice()));
    }

    #[test]
    fn webp_without_metadata_is_ok_empty() {
        let seg = read_webp(&mut Cursor::new(webp(None, None, 10))).unwrap();
        assert!(seg.exif.is_none() && seg.xmp.is_none());
    }

    #[test]
    fn heic_exif_via_iloc() {
        let t = tiff_blob(&ExifSpec {
            make: Some("Apple".into()),
            ..Default::default()
        });
        let (mut r, len) = bounded(heic_with_exif(&t, 5_000_000));
        let seg = read_isobmff(&mut r, len).unwrap();
        assert_eq!(seg.exif.as_deref(), Some(t.as_slice()));
        assert!(r.bytes_read() < MAX_META_READ);
    }

    #[test]
    fn cr3_cmt_boxes() {
        let a = tiff_blob(&ExifSpec {
            make: Some("Canon".into()),
            ..Default::default()
        });
        let b = tiff_blob(&ExifSpec {
            iso: Some(400),
            ..Default::default()
        });
        let (mut r, len) = bounded(cr3(&a, &b, 3_000_000));
        let seg = read_isobmff(&mut r, len).unwrap();
        assert_eq!(seg.exif.as_deref(), Some(a.as_slice()));
        assert_eq!(seg.exif_extra, vec![b]);
        assert!(r.bytes_read() < MAX_META_READ);
    }

    #[test]
    fn mp4_xmp_found_when_moov_at_end() {
        let x = xmp_packet("<dc:subject><rdf:Bag><rdf:li>Drohne</rdf:li></rdf:Bag></dc:subject>");
        let (mut r, len) = bounded(mp4_with_xmp(&x, 20_000_000, true));
        assert!(read_isobmff(&mut r, len).unwrap().xmp.unwrap().contains("Drohne"));
        assert!(r.bytes_read() < MAX_META_READ);
    }

    #[test]
    fn mp4_uuid_only_and_udta_only() {
        let x = xmp_packet("<dc:subject><rdf:Bag><rdf:li>Drohne</rdf:li></rdf:Bag></dc:subject>");
        for (uuid, udta, at_end) in [
            (true, false, true),
            (false, true, true),
            (true, false, false),
            (false, true, false),
        ] {
            let (mut r, len) = bounded(mp4_with_xmp_in(&x, 20_000_000, at_end, uuid, udta));
            let seg = read_isobmff(&mut r, len).unwrap();
            assert!(
                seg.xmp.unwrap().contains("Drohne"),
                "uuid={uuid} udta={udta} end={at_end}"
            );
            assert!(r.bytes_read() < MAX_META_READ);
        }
    }

    #[test]
    fn cr3_prvw_preview_is_located() {
        let f = deepdive_testkit::cr3_with_prvw(1620, 1080);
        let len = f.len() as u64;
        let p = cr3_preview(&mut Cursor::new(f.clone()), len).unwrap().unwrap();
        assert_eq!((p.width, p.height), (Some(1620), Some(1080)));
        assert_eq!(&f[p.offset as usize..][..2], [0xFF, 0xD8]);
        assert_eq!(p.offset + p.len, len);
        // no PRVW in a plain CR3
        let plain = cr3(&[1, 2], &[3, 4], 100);
        let n = plain.len() as u64;
        assert!(cr3_preview(&mut Cursor::new(plain), n).unwrap().is_none());
        // a JPEG length beyond the box is refused
        let mut bad = f.clone();
        let at = p.offset as usize - 4;
        bad[at..at + 4].copy_from_slice(&u32::MAX.to_be_bytes());
        assert!(cr3_preview(&mut Cursor::new(bad), len).unwrap().is_none());
    }

    #[test]
    fn box_size_overflow_is_error() {
        let mut f = 0xFFFF_FFFFu32.to_be_bytes().to_vec();
        f.extend(b"ftyp");
        f.extend(b"isom\0\0\0\0");
        let len = f.len() as u64;
        assert!(read_isobmff(&mut Cursor::new(f), len).is_err());
    }

    #[test]
    fn box_size_below_header_is_error() {
        let mut f = 4u32.to_be_bytes().to_vec();
        f.extend(b"ftyp");
        f.extend([0u8; 8]);
        let len = f.len() as u64;
        assert!(read_isobmff(&mut Cursor::new(f), len).is_err());
    }

    #[test]
    fn box_size_zero_means_to_eof_no_loop() {
        let mut f = mp4_with_xmp_in("<x/>", 0, false, true, false);
        // append a final mdat with size 0 (to EOF)
        f.extend(0u32.to_be_bytes());
        f.extend(b"mdat");
        f.extend([1u8; 100]);
        let len = f.len() as u64;
        let seg = read_isobmff(&mut Cursor::new(f), len).unwrap();
        assert!(seg.xmp.is_some());
    }

    #[test]
    fn largesize_box_is_skipped() {
        let mut f = mp4_with_xmp_in("<x/>", 0, false, true, false);
        f.extend(1u32.to_be_bytes());
        f.extend(b"free");
        f.extend((16u64 + 10).to_be_bytes());
        f.extend([0u8; 10]);
        let len = f.len() as u64;
        assert!(read_isobmff(&mut Cursor::new(f), len).unwrap().xmp.is_some());
    }

    #[test]
    fn too_many_boxes_is_error() {
        let mut f = Vec::new();
        for _ in 0..10_001 {
            f.extend(8u32.to_be_bytes());
            f.extend(b"free");
        }
        let len = f.len() as u64;
        assert!(read_isobmff(&mut Cursor::new(f), len).is_err());
    }

    fn mkbox(kind: &[u8; 4], payload: &[u8]) -> Vec<u8> {
        let mut o = ((payload.len() + 8) as u32).to_be_bytes().to_vec();
        o.extend(kind);
        o.extend(payload);
        o
    }

    fn png_chunk(kind: &[u8; 4], d: &[u8]) -> Vec<u8> {
        let mut o = (d.len() as u32).to_be_bytes().to_vec();
        o.extend(kind);
        o.extend(d);
        o.extend([0u8; 4]); // CRC is not verified
        o
    }

    #[test]
    fn png_exif_after_idat_is_found_by_seeking() {
        let t = tiff_blob(&ExifSpec {
            iso: Some(100),
            ..Default::default()
        });
        let mut f = b"\x89PNG\r\n\x1a\n".to_vec();
        f.extend(png_chunk(b"IHDR", &[0u8; 13]));
        f.extend(png_chunk(b"IDAT", &vec![0u8; 5_000_000]));
        f.extend(png_chunk(b"eXIf", &t));
        f.extend(png_chunk(b"IEND", &[]));
        let mut r = BoundedReader::new(Cursor::new(f), MAX_META_READ);
        let seg = read_png(&mut r).unwrap();
        assert_eq!(seg.exif.as_deref(), Some(t.as_slice()));
        assert!(r.bytes_read() < 64 * 1024);
    }

    #[test]
    fn hostile_iloc_is_bounded() {
        // iloc v0, all field sizes 0, many items each claiming 65535 zero-size extents
        let mut iloc = vec![0, 0, 0, 0, 0x00, 0x00];
        iloc.extend(60_000u16.to_be_bytes());
        for i in 0..40_000u32 {
            iloc.extend((i as u16).to_be_bytes());
            iloc.extend(0u16.to_be_bytes());
            iloc.extend(65_535u16.to_be_bytes());
        }
        let meta = mkbox(b"meta", &[&[0u8; 4][..], &mkbox(b"iloc", &iloc)].concat());
        let mut f = mkbox(b"ftyp", b"heic\0\0\0\0");
        f.extend(meta);
        let len = f.len() as u64;
        let t = std::time::Instant::now();
        let _ = read_isobmff(&mut Cursor::new(f), len);
        assert!(t.elapsed().as_secs() < 2);
    }

    #[test]
    fn broken_exif_item_does_not_hide_xmp() {
        let xmp = xmp_packet("");
        let mut infe1 = vec![2, 0, 0, 0, 0, 1, 0, 0];
        infe1.extend(b"Exif\0");
        let mut infe2 = vec![2, 0, 0, 0, 0, 2, 0, 0];
        infe2.extend(b"mime\0application/rdf+xml\0");
        let mut iinf = vec![0, 0, 0, 0, 0, 2];
        iinf.extend(mkbox(b"infe", &infe1));
        iinf.extend(mkbox(b"infe", &infe2));
        // iloc v0: off/len size 4, item 1 -> huge length, item 2 -> xmp at `xoff`
        let build = |xoff: u32| {
            let mut iloc = vec![0, 0, 0, 0, 0x44, 0x00, 0, 2];
            for (id, off, len) in [(1u16, 0u32, 50_000_000u32), (2, xoff, xmp.len() as u32)] {
                iloc.extend(id.to_be_bytes());
                iloc.extend([0, 0, 0, 1]);
                iloc.extend(off.to_be_bytes());
                iloc.extend(len.to_be_bytes());
            }
            let mut meta = vec![0u8; 4];
            meta.extend(mkbox(b"iinf", &iinf));
            meta.extend(mkbox(b"iloc", &iloc));
            let mut f = mkbox(b"ftyp", b"heic\0\0\0\0");
            f.extend(mkbox(b"meta", &meta));
            f
        };
        let xoff = build(0).len() as u32 + 8;
        let mut f = build(xoff);
        f.extend(mkbox(b"mdat", xmp.as_bytes()));
        let len = f.len() as u64;
        let seg = read_isobmff(&mut Cursor::new(f), len).unwrap();
        assert!(seg.exif.is_none());
        assert!(seg.xmp.is_some());
    }

    #[test]
    fn heic_exif_in_idat_construction_method_1() {
        let t = tiff_blob(&ExifSpec {
            make: Some("Google".into()),
            ..Default::default()
        });
        let mut item = 6u32.to_be_bytes().to_vec();
        item.extend(b"Exif\0\0");
        item.extend(&t);
        let mut infe = vec![2, 0, 0, 0, 0, 1, 0, 0];
        infe.extend(b"Exif\0");
        let mut iinf = vec![0, 0, 0, 0, 0, 1];
        iinf.extend(mkbox(b"infe", &infe));
        // iloc v1: sizes 4/4, base 0, index 0; method 1; offset 3 inside idat (3 junk bytes first)
        let mut iloc = vec![1, 0, 0, 0, 0x44, 0x00, 0, 1];
        iloc.extend(1u16.to_be_bytes());
        iloc.extend(1u16.to_be_bytes()); // construction_method
        iloc.extend(0u16.to_be_bytes());
        iloc.extend(1u16.to_be_bytes());
        iloc.extend(3u32.to_be_bytes());
        iloc.extend((item.len() as u32).to_be_bytes());
        let mut idat = vec![9u8; 3];
        idat.extend(&item);
        let mut meta = vec![0u8; 4];
        meta.extend(mkbox(b"iinf", &iinf));
        meta.extend(mkbox(b"iloc", &iloc));
        meta.extend(mkbox(b"idat", &idat));
        let mut f = mkbox(b"ftyp", b"heic\0\0\0\0");
        f.extend(mkbox(b"meta", &meta));
        let len = f.len() as u64;
        let seg = read_isobmff(&mut Cursor::new(f), len).unwrap();
        assert_eq!(seg.exif.as_deref(), Some(t.as_slice()));
    }
}
