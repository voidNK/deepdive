use std::io::{Read, Seek, SeekFrom};

use anyhow::{Result, bail};

use super::reader::read_exact_at;

const EXIF_SIG: &[u8] = b"Exif\0\0";
const XMP_SIG: &[u8] = b"http://ns.adobe.com/xap/1.0/\0";
const IRB_SIG: &[u8] = b"Photoshop 3.0\0";

#[derive(Debug, Default, Clone)]
pub struct JpegSegments {
    /// TIFF bytes of the Exif APP1 segment, without the `Exif\0\0` prefix.
    pub exif: Option<Vec<u8>>,
    pub xmp: Option<String>,
    /// Photoshop image resource blocks (APP13 payload without the signature).
    pub irb: Option<Vec<u8>>,
    /// Additional TIFF blobs (e.g. CR3 CMT2 = Exif IFD).
    pub exif_extra: Vec<Vec<u8>>,
}

/// Walks the marker segments up to SOS and loads only Exif/XMP/IRB payloads; everything else is skipped by seeking.
///
/// If reading fails mid-walk (e.g. the read limit is hit) after something was found, the findings are returned.
pub fn read_jpeg_segments<R: Read + Seek>(r: &mut R) -> Result<JpegSegments> {
    let mut out = JpegSegments::default();
    match walk_segments(r, &mut out) {
        Err(e) if out.exif.is_none() && out.xmp.is_none() && out.irb.is_none() => Err(e),
        _ => Ok(out),
    }
}

fn walk_segments<R: Read + Seek>(r: &mut R, out: &mut JpegSegments) -> Result<()> {
    let soi = read_exact_at(r, 0, 2)?;
    if soi != [0xFF, 0xD8] {
        bail!("not a JPEG (missing SOI)");
    }
    let mut pos: u64 = 2;
    loop {
        let head = read_exact_at(r, pos, 2)?;
        if head[0] != 0xFF {
            bail!("invalid JPEG marker at offset {pos}");
        }
        let marker = head[1];
        pos += 2;
        match marker {
            0xFF => {
                // fill byte: re-sync on the next byte
                pos -= 1;
                continue;
            }
            0x01 | 0xD0..=0xD8 => continue,
            0xD9 | 0xDA => break,
            _ => {}
        }
        let lb = read_exact_at(r, pos, 2)?;
        let len = u16::from_be_bytes([lb[0], lb[1]]) as usize;
        if len < 2 {
            bail!("invalid JPEG segment length at offset {pos}");
        }
        let payload_len = len - 2;
        let payload_start = pos + 2;
        if marker == 0xE1 || marker == 0xED {
            let sig_len = payload_len.min(XMP_SIG.len());
            let sig = read_exact_at(r, payload_start, sig_len)?;
            if marker == 0xE1 && sig.starts_with(EXIF_SIG) && out.exif.is_none() {
                out.exif = Some(read_exact_at(
                    r,
                    payload_start + EXIF_SIG.len() as u64,
                    payload_len - EXIF_SIG.len(),
                )?);
            } else if marker == 0xE1 && sig.starts_with(XMP_SIG) && out.xmp.is_none() {
                let b = read_exact_at(r, payload_start + XMP_SIG.len() as u64, payload_len - XMP_SIG.len())?;
                out.xmp = Some(String::from_utf8_lossy(&b).into_owned());
            } else if marker == 0xED && sig.starts_with(IRB_SIG) && out.irb.is_none() {
                out.irb = Some(read_exact_at(
                    r,
                    payload_start + IRB_SIG.len() as u64,
                    payload_len - IRB_SIG.len(),
                )?);
            }
        }
        pos = payload_start + payload_len as u64;
        r.seek(SeekFrom::Start(pos))?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::extract::reader::{BoundedReader, MAX_META_READ};
    use deepdive_testkit::{ExifSpec, iptc_iim, jpeg, photoshop_irb, tiff_blob, xmp_packet};
    use std::io::Cursor;

    #[test]
    fn jpeg_reads_little_of_20mb_file() {
        let exif = tiff_blob(&ExifSpec {
            make: Some("Canon".into()),
            ..Default::default()
        });
        let data = jpeg(Some(&exif), None, None, 20_000_000);
        let mut r = BoundedReader::new(Cursor::new(data), MAX_META_READ);
        let seg = read_jpeg_segments(&mut r).unwrap();
        assert!(seg.exif.is_some());
        assert_eq!(seg.exif.as_deref(), Some(exif.as_slice()));
        assert!(r.bytes_read() < 64 * 1024);
    }

    #[test]
    fn jpeg_finds_xmp_and_irb() {
        let irb = photoshop_irb(&iptc_iim(&[(2, 25, b"Urlaub")]), None);
        let xmp = xmp_packet("");
        let j = jpeg(None, Some(&irb), Some(&xmp), 0);
        let seg = read_jpeg_segments(&mut Cursor::new(j)).unwrap();
        assert!(seg.irb.is_some());
        assert!(seg.xmp.is_some());
        assert!(seg.exif.is_none());
    }

    #[test]
    fn truncated_jpeg_is_error_not_panic() {
        let j = jpeg(Some(&tiff_blob(&ExifSpec::default())), None, None, 0);
        assert!(read_jpeg_segments(&mut Cursor::new(j[..20].to_vec())).is_err());
    }

    #[test]
    fn limit_hit_after_exif_returns_found_segments() {
        let exif = tiff_blob(&ExifSpec::default());
        let xmp = xmp_packet("");
        let j = jpeg(Some(&exif), None, Some(&xmp), 0);
        let limit = (exif.len() + 40) as u64;
        let mut r = BoundedReader::new(Cursor::new(j), limit);
        let seg = read_jpeg_segments(&mut r).unwrap();
        assert!(seg.exif.is_some());
        assert!(seg.xmp.is_none());
    }

    #[test]
    fn non_jpeg_is_error() {
        assert!(read_jpeg_segments(&mut Cursor::new(b"GIF89a".to_vec())).is_err());
    }
}
