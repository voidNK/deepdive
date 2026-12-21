//! Splits a JPEG into its marker segments before the scan, so single metadata segments can be replaced while
//! every other byte stays the same.

use std::borrow::Cow;

use super::EditError;

const IRB_SIG: &[u8] = b"Photoshop 3.0\0";
const APP0: u8 = 0xE0;
const APP1: u8 = 0xE1;
const APP2: u8 = 0xE2;
const APP13: u8 = 0xED;
const COM: u8 = 0xFE;
const MPF_SIG: &[u8] = b"MPF\0";
/// Largest payload of a marker segment (the length field counts itself).
pub(crate) const MAX_PAYLOAD: usize = 65533;

/// One marker segment before the scan, with any fill bytes before its marker.
struct Segment<'a> {
    marker: u8,
    raw: Cow<'a, [u8]>,
    /// Offset of the payload in `raw` (`raw.len()` for markers without one).
    payload_at: usize,
}

impl Segment<'_> {
    fn payload(&self) -> &[u8] {
        &self.raw[self.payload_at..]
    }

    fn new(marker: u8, payload: &[u8]) -> Segment<'static> {
        assert!(payload.len() <= MAX_PAYLOAD, "JPEG segment payload too large");
        let mut raw = vec![0xFF, marker];
        raw.extend((payload.len() as u16 + 2).to_be_bytes());
        raw.extend(payload);
        Segment {
            marker,
            raw: Cow::Owned(raw),
            payload_at: 4,
        }
    }
}

/// A JPEG split into the marker segments between SOI and the scan, and the rest (SOS or EOI to the end).
pub(crate) struct JpegParts<'a> {
    segments: Vec<Segment<'a>>,
    rest: &'a [u8],
}

impl JpegParts<'_> {
    /// The payloads after `sig` of all segments with `marker` whose payload starts with `sig`, in file order.
    pub(crate) fn payloads(&self, marker: u8, sig: &[u8]) -> Vec<&[u8]> {
        self.segments
            .iter()
            .filter(|s| s.marker == marker)
            .filter_map(|s| s.payload().strip_prefix(sig))
            .collect()
    }

    /// Replaces all segments with `marker` whose payload starts with `sig` by new segments with `payloads`
    /// (each at most [`MAX_PAYLOAD`] bytes, signature included), at the place of the first one. Without such a
    /// segment the new ones go after the APP0/APP1 segments at the start.
    ///
    /// The offsets of an MPF segment (APP2 `MPF\0`, the further images of a multi-picture file such as a depth map
    /// or a preview) count from inside it to images after the scan, so nothing from it on may change in size: if a
    /// segment to replace comes after it, the new ones go before it, and an old one after it is not dropped but
    /// blanked into a comment segment of the same size.
    pub(crate) fn replace_segments(&mut self, marker: u8, sig: &[u8], payloads: &[Vec<u8>]) {
        let matches = |s: &Segment| s.marker == marker && s.payload().starts_with(sig);
        let first = self.segments.iter().position(matches);
        let mpf = self
            .segments
            .iter()
            .position(|s| s.marker == APP2 && s.payload().starts_with(MPF_SIG));
        let at = match (first, mpf) {
            (Some(f), Some(m)) if m < f => m,
            (Some(f), _) => f,
            (None, _) => self
                .segments
                .iter()
                .position(|s| s.marker != APP0 && s.marker != APP1)
                .unwrap_or(self.segments.len()),
        };
        // nothing before `at` matches
        let after = self.segments.split_off(at);
        let fixed_from = mpf.map(|m| m.max(at) - at);
        self.segments.extend(payloads.iter().map(|p| Segment::new(marker, p)));
        for (i, s) in after.into_iter().enumerate() {
            match (matches(&s), fixed_from) {
                (false, _) => self.segments.push(s),
                (true, Some(m)) if i > m => self.segments.push(blank(&s)),
                (true, _) => {}
            }
        }
    }

    /// The Photoshop image resource block (without signature), concatenated over all its APP13 segments.
    pub(crate) fn irb(&self) -> Option<Vec<u8>> {
        let parts = self.payloads(APP13, IRB_SIG);
        (!parts.is_empty()).then(|| parts.concat())
    }

    /// Writes `irb` (without signature) into as many APP13 segments as needed, replacing the old ones.
    pub(crate) fn set_irb(&mut self, irb: &[u8]) {
        let payloads: Vec<Vec<u8>> = irb
            .chunks(MAX_PAYLOAD - IRB_SIG.len())
            .map(|c| [IRB_SIG, c].concat())
            .collect();
        self.replace_segments(APP13, IRB_SIG, &payloads);
    }
}

/// A comment segment (COM) of exactly the size of `s`, fill bytes before the marker included, holding zeros.
fn blank(s: &Segment) -> Segment<'static> {
    let mut raw = s.raw.to_vec();
    raw[s.payload_at - 3] = COM;
    raw[s.payload_at..].fill(0);
    Segment {
        marker: COM,
        raw: Cow::Owned(raw),
        payload_at: s.payload_at,
    }
}

/// Splits `data` into the segments between SOI and the first SOS (or EOI) and the rest.
pub(crate) fn split_jpeg(data: &[u8]) -> Result<JpegParts<'_>, EditError> {
    if !data.starts_with(&[0xFF, 0xD8]) {
        return Err(EditError::NotJpeg);
    }
    let mut segments = Vec::new();
    let mut start = 2;
    let mut pos = 2;
    loop {
        if data.get(pos) != Some(&0xFF) {
            return Err(EditError::NotJpeg);
        }
        let Some(&marker) = data.get(pos + 1) else {
            return Err(EditError::NotJpeg);
        };
        match marker {
            // fill byte: the marker follows
            0xFF => {
                pos += 1;
                continue;
            }
            0xD9 | 0xDA => break,
            0x01 | 0xD0..=0xD8 => {
                pos += 2;
                segments.push(Segment {
                    marker,
                    raw: Cow::Borrowed(&data[start..pos]),
                    payload_at: pos - start,
                });
            }
            _ => {
                let Some(len) = data.get(pos + 2..pos + 4) else {
                    return Err(EditError::NotJpeg);
                };
                let len = usize::from(u16::from_be_bytes([len[0], len[1]]));
                if len < 2 || pos + 2 + len > data.len() {
                    return Err(EditError::NotJpeg);
                }
                let payload_at = pos + 4 - start;
                pos += 2 + len;
                segments.push(Segment {
                    marker,
                    raw: Cow::Borrowed(&data[start..pos]),
                    payload_at,
                });
            }
        }
        start = pos;
    }
    Ok(JpegParts {
        segments,
        rest: &data[start..],
    })
}

/// The JPEG bytes of `parts`: SOI, the segments, the rest.
pub(crate) fn join_jpeg(parts: &JpegParts) -> Vec<u8> {
    let len = 2 + parts.segments.iter().map(|s| s.raw.len()).sum::<usize>() + parts.rest.len();
    let mut out = Vec::with_capacity(len);
    out.extend([0xFF, 0xD8]);
    for s in &parts.segments {
        out.extend(s.raw.iter());
    }
    out.extend(parts.rest);
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::extract::jpeg::read_jpeg_segments;
    use deepdive_testkit::{ExifSpec, iptc_iim, jpeg, photoshop_irb, tiff_blob, xmp_packet};
    use std::io::Cursor;

    fn exif() -> Vec<u8> {
        tiff_blob(&ExifSpec {
            make: Some("Canon".into()),
            ..Default::default()
        })
    }

    fn irb(city: &[u8]) -> Vec<u8> {
        photoshop_irb(&iptc_iim(&[(2, 90, city)]), None)
    }

    fn segment(marker: u8, payload: &[u8]) -> Vec<u8> {
        let mut out = vec![0xFF, marker];
        out.extend((payload.len() as u16 + 2).to_be_bytes());
        out.extend(payload);
        out
    }

    /// Markers of the segments before the scan, read from the bytes.
    fn markers(data: &[u8]) -> Vec<u8> {
        let mut out = Vec::new();
        let mut p = 2;
        while data[p + 1] != 0xDA {
            out.push(data[p + 1]);
            p += 2 + usize::from(u16::from_be_bytes([data[p + 2], data[p + 3]]));
        }
        out
    }

    #[test]
    fn split_and_join_is_identity() {
        let xmp = xmp_packet("");
        for data in [
            jpeg(Some(&exif()), Some(&irb(b"Rom")), Some(&xmp), 100),
            jpeg(None, None, None, 0),
        ] {
            assert_eq!(join_jpeg(&split_jpeg(&data).unwrap()), data);
        }
    }

    #[test]
    fn fill_bytes_and_standalone_markers_are_kept() {
        let plain = jpeg(None, None, None, 10);
        let mut data = vec![0xFF, 0xD8, 0xFF, 0xFF];
        data.extend(segment(0xE0, b"JFIF\0\x01\x02"));
        data.extend([0xFF, 0x01]);
        data.extend(&plain[2..]);
        assert_eq!(join_jpeg(&split_jpeg(&data).unwrap()), data);
    }

    #[test]
    fn replacing_app13_keeps_every_other_byte() {
        let xmp = xmp_packet("<dc:format>image/jpeg</dc:format>");
        let data = jpeg(Some(&exif()), Some(&irb(b"Rom")), Some(&xmp), 100);
        let mut parts = split_jpeg(&data).unwrap();
        assert_eq!(parts.irb().as_deref(), Some(&irb(b"Rom")[14..]));
        let new = irb(b"Mailand");
        parts.set_irb(&new[14..]);
        assert_eq!(join_jpeg(&parts), jpeg(Some(&exif()), Some(&new), Some(&xmp), 100));
    }

    #[test]
    fn missing_app13_is_inserted_after_app0_and_app1() {
        let xmp = xmp_packet("");
        let data = jpeg(Some(&exif()), None, Some(&xmp), 50);
        let mut parts = split_jpeg(&data).unwrap();
        assert_eq!(parts.irb(), None);
        let new = irb(b"Rom");
        parts.set_irb(&new[14..]);
        let out = join_jpeg(&parts);
        assert_eq!(markers(&out), [0xE1, 0xE1, 0xED, 0xDB, 0xC0]);
        let seg = segment(0xED, &new);
        let at = out.windows(seg.len()).position(|w| w == seg.as_slice()).unwrap();
        let mut without = out[..at].to_vec();
        without.extend(&out[at + seg.len()..]);
        assert_eq!(without, data);
        let read = read_jpeg_segments(&mut Cursor::new(out)).unwrap();
        assert_eq!(read.irb.as_deref(), Some(&new[14..]));

        // only tables before the scan: inserted first
        let data = jpeg(None, None, None, 0);
        let mut parts = split_jpeg(&data).unwrap();
        parts.set_irb(&new[14..]);
        assert_eq!(markers(&join_jpeg(&parts)), [0xED, 0xDB, 0xC0]);
    }

    #[test]
    fn large_irb_spans_several_segments() {
        let big: Vec<u8> = (0..150_000u32).map(|i| (i % 251) as u8).collect();
        let data = jpeg(Some(&exif()), Some(&irb(b"Rom")), None, 10);
        let mut parts = split_jpeg(&data).unwrap();
        parts.set_irb(&big);
        let out = join_jpeg(&parts);
        assert_eq!(markers(&out), [0xE1, 0xED, 0xED, 0xED, 0xDB, 0xC0]);
        let again = split_jpeg(&out).unwrap();
        assert_eq!(again.irb().as_deref(), Some(big.as_slice()));
        // and back to one segment
        let mut parts = split_jpeg(&out).unwrap();
        parts.set_irb(&irb(b"Rom")[14..]);
        assert_eq!(join_jpeg(&parts), data);
    }

    #[test]
    fn other_app13_segments_are_not_touched() {
        let foreign = segment(0xED, b"Adobe_CM\0\x01");
        let plain = jpeg(None, None, None, 0);
        let mut data = plain[..2].to_vec();
        data.extend(&foreign);
        data.extend(&plain[2..]);
        let mut parts = split_jpeg(&data).unwrap();
        assert_eq!(parts.irb(), None);
        parts.set_irb(&irb(b"Rom")[14..]);
        let out = join_jpeg(&parts);
        assert!(out.windows(foreign.len()).any(|w| w == foreign.as_slice()));
        assert_eq!(markers(&out), [0xED, 0xED, 0xDB, 0xC0]);
    }

    #[test]
    fn not_a_jpeg_or_broken() {
        assert_eq!(split_jpeg(b"GIF89a").err(), Some(EditError::NotJpeg));
        let data = jpeg(Some(&exif()), None, None, 0);
        assert_eq!(split_jpeg(&data[..20]).err(), Some(EditError::NotJpeg));
        assert_eq!(split_jpeg(&[0xFF, 0xD8, 0x00, 0x00]).err(), Some(EditError::NotJpeg));
    }
}
