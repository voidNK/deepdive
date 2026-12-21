use anyhow::Result;
use md5::{Digest, Md5};

use super::tiff::truncate_utf8;
use crate::model::{RawTag, TagNs};

const MAX_TEXT: usize = 1024;
const IRB_SIG: &[u8] = b"Photoshop 3.0\0";
const RES_IPTC: u16 = 0x0404;
const RES_IPTC_DIGEST: u16 = 0x0425;

#[derive(Debug, Default, Clone)]
pub struct Iim {
    pub tags: Vec<RawTag>,
    pub digest_matches: Option<bool>,
}

/// Parses a Photoshop image resource block. The `Photoshop 3.0\0` signature is optional
/// (the JPEG reader strips it). Malformed trailing data ends parsing without an error.
pub fn parse_irb(irb: &[u8]) -> Result<Iim> {
    let mut p = irb.strip_prefix(IRB_SIG).unwrap_or(irb);
    let mut iim: Option<&[u8]> = None;
    let mut digest: Option<&[u8]> = None;
    while p.len() >= 12 && &p[..4] == b"8BIM" {
        let id = u16::from_be_bytes([p[4], p[5]]);
        let name_len = usize::from(p[6]);
        // pascal string (length byte + name) padded to even total length
        let name_total = (1 + name_len).div_ceil(2) * 2;
        let Some(size_at) = 6usize.checked_add(name_total) else {
            break;
        };
        let Some(size_bytes) = p.get(size_at..size_at + 4) else {
            break;
        };
        let size = u32::from_be_bytes([size_bytes[0], size_bytes[1], size_bytes[2], size_bytes[3]]) as usize;
        let data_at = size_at + 4;
        let Some(data) = data_at.checked_add(size).and_then(|end| p.get(data_at..end)) else {
            break;
        };
        match id {
            RES_IPTC if iim.is_none() => iim = Some(data),
            RES_IPTC_DIGEST if digest.is_none() => digest = Some(data),
            _ => {}
        }
        let next = data_at + size + (size % 2);
        p = p.get(next..).unwrap_or(&[]);
    }
    let digest_matches = match (iim, digest) {
        (Some(i), Some(d)) => Some(Md5::digest(i).as_slice() == d),
        _ => None,
    };
    Ok(Iim {
        tags: iim.map(parse_iim).unwrap_or_default(),
        digest_matches,
    })
}

fn dataset_name(rec: u8, ds: u8) -> Option<&'static str> {
    Some(match (rec, ds) {
        (2, 4) => "ObjectAttributeReference",
        (2, 5) => "ObjectName",
        (2, 10) => "Urgency",
        (2, 12) => "SubjectReference",
        (2, 15) => "Category",
        (2, 20) => "SupplementalCategories",
        (2, 25) => "Keywords",
        (2, 40) => "SpecialInstructions",
        (2, 55) => "DateCreated",
        (2, 60) => "TimeCreated",
        (2, 80) => "By-line",
        (2, 85) => "By-lineTitle",
        (2, 90) => "City",
        (2, 92) => "Sub-location",
        (2, 95) => "Province-State",
        (2, 100) => "CountryCode",
        (2, 101) => "CountryName",
        (2, 103) => "OriginalTransmissionReference",
        (2, 105) => "Headline",
        (2, 110) => "Credit",
        (2, 115) => "Source",
        (2, 116) => "CopyrightNotice",
        (2, 120) => "Caption-Abstract",
        (2, 122) => "Writer-Editor",
        _ => return None,
    })
}

/// Parses raw IIM datasets. Only record 2 (application record) is kept as tags.
/// Charset 1:90 `ESC % G` means UTF-8, everything else is read as Latin-1.
pub fn parse_iim(iim: &[u8]) -> Vec<RawTag> {
    let mut records: Vec<(u8, u8, &[u8])> = Vec::new();
    let mut p = iim;
    while p.len() >= 5 && p[0] == 0x1C {
        let len = u16::from_be_bytes([p[3], p[4]]);
        if len & 0x8000 != 0 {
            break; // extended dataset, not supported
        }
        let Some(val) = p.get(5..5 + usize::from(len)) else {
            break;
        };
        records.push((p[1], p[2], val));
        p = &p[5 + usize::from(len)..];
    }
    let utf8 = records
        .iter()
        .any(|&(r, d, v)| r == 1 && d == 90 && v.starts_with(b"\x1b%G"));
    records
        .into_iter()
        .filter(|&(r, ..)| r == 2)
        .map(|(rec, ds, val)| {
            let mut s = if utf8 {
                String::from_utf8_lossy(val).into_owned()
            } else {
                val.iter().map(|&b| char::from(b)).collect()
            };
            truncate_utf8(&mut s, MAX_TEXT);
            let key = match dataset_name(rec, ds) {
                Some(n) => format!("{rec}:{ds} {n}"),
                None => format!("{rec}:{ds}"),
            };
            let val_num = (rec == 2 && ds == 10).then(|| s.trim().parse::<f64>().ok()).flatten();
            RawTag {
                ns: TagNs::Iptc,
                key,
                val_text: s,
                val_num,
            }
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use deepdive_testkit::{iptc_iim, photoshop_irb};
    use md5::{Digest, Md5};

    fn md5(b: &[u8]) -> [u8; 16] {
        Md5::digest(b).into()
    }

    #[test]
    fn iim_keywords_and_city() {
        let t = parse_iim(&iptc_iim(&[(2, 25, b"Urlaub"), (2, 25, b"Italien"), (2, 90, b"Rom")]));
        assert_eq!(t.iter().filter(|t| t.key == "2:25 Keywords").count(), 2);
    }

    #[test]
    fn iim_latin1_vs_utf8() {
        assert_eq!(
            parse_iim(&iptc_iim(&[(2, 90, &[0x4D, 0xFC, 0x6E, 0x63, 0x68, 0x65, 0x6E])]))[0].val_text,
            "München"
        );
        assert_eq!(
            parse_iim(&iptc_iim(&[(1, 90, b"\x1b%G"), (2, 90, "München".as_bytes())]))
                .last()
                .unwrap()
                .val_text,
            "München"
        );
    }

    #[test]
    fn iim_truncated_is_safe_and_text_is_capped() {
        let mut b = iptc_iim(&[(2, 90, b"Rom")]);
        b.extend([0x1C, 2, 25, 0x00, 0x10, b'x']); // declares 16 bytes, only 1 present
        assert_eq!(parse_iim(&b).len(), 1);
        let long = vec![b'a'; 3000];
        assert_eq!(parse_iim(&iptc_iim(&[(2, 120, &long)]))[0].val_text.len(), 1024);
    }

    #[test]
    fn irb_digest_detects_match() {
        let iim = iptc_iim(&[(2, 90, b"Rom")]);
        let d = md5(&iim);
        let r = parse_irb(&photoshop_irb(&iim, Some(d))).unwrap();
        assert_eq!(r.digest_matches, Some(true));
        assert_eq!(r.tags[0].val_text, "Rom");
        let r = parse_irb(&photoshop_irb(&iim, Some([0; 16]))).unwrap();
        assert_eq!(r.digest_matches, Some(false));
        assert_eq!(parse_irb(&photoshop_irb(&iim, None)).unwrap().digest_matches, None);
    }

    #[test]
    fn irb_without_photoshop_header_is_accepted() {
        // jpeg.rs strips the "Photoshop 3.0\0" signature
        let iim = iptc_iim(&[(2, 90, b"Rom")]);
        let irb = photoshop_irb(&iim, Some(md5(&iim)));
        let r = parse_irb(&irb[14..]).unwrap();
        assert_eq!(r.digest_matches, Some(true));
        assert_eq!(r.tags.len(), 1);
    }

    #[test]
    fn irb_garbage_does_not_panic() {
        assert!(parse_irb(b"8BIM\x04\x04\x00\x00\xff\xff\xff\xff").is_ok());
        assert!(parse_irb(b"").is_ok());
    }
}
