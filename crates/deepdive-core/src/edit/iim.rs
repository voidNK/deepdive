//! Rewrites the IPTC-IIM block (8BIM resource 0x0404) of a Photoshop image resource block.

use std::collections::BTreeMap;

use md5::{Digest, Md5};

use super::{ListField, Resolved, TextField, is_full_date};

const IRB_SIG: &[u8] = b"Photoshop 3.0\0";
const RES_IPTC: u16 = 0x0404;
const RES_IPTC_DIGEST: u16 = 0x0425;
/// 1:90 coded character set "ESC % G" = UTF-8.
const UTF8_CHARSET: &[u8] = b"\x1b%G";
/// 2:0 record version 4.
const RECORD_VERSION: [u8; 2] = [0, 4];
const DS_DATE: u8 = 55;
const DS_TIME: u8 = 60;
/// Record-2 datasets with binary values (never re-encoded).
const BINARY_DATASETS: [u8; 5] = [0, 125, 200, 201, 202];

fn text_dataset(f: TextField) -> Option<u8> {
    Some(match f {
        TextField::Title => 5,
        TextField::Headline => 105,
        TextField::Description => 120,
        TextField::DescriptionWriter => 122,
        TextField::Creator => 80,
        TextField::CreatorTitle => 85,
        TextField::Credit => 110,
        TextField::Source => 115,
        TextField::Copyright => 116,
        TextField::Instructions => 40,
        TextField::JobId => 103,
        TextField::Category => 15,
        TextField::Genre => 4,
        TextField::Sublocation => 92,
        TextField::City => 90,
        TextField::Region => 95,
        TextField::Country => 101,
        TextField::CountryCode => 100,
        TextField::Urgency => 10,
        TextField::IptcCreated => DS_DATE,
        TextField::UsageTerms
        | TextField::Event
        | TextField::DigitalSourceType
        | TextField::ModelRelease
        | TextField::PropertyRelease => return None,
    })
}

/// Lists are written as one dataset per item.
fn list_dataset(f: ListField) -> Option<u8> {
    match f {
        ListField::Keywords => Some(25),
        ListField::Categories => Some(20),
        ListField::SubjectCodes => Some(12),
        ListField::Persons | ListField::SceneCodes | ListField::Organisations => None,
    }
}

/// Maximum value length in bytes per the IIM specification.
fn max_len(ds: u8) -> usize {
    match ds {
        4 => 68,
        5 | 25 | 101 => 64,
        12 => 236,
        15 | 100 => 3,
        20 | 80 | 85 | 90 | 92 | 95 | 103 | 110 | 115 | 122 => 32,
        40 | 105 => 256,
        116 => 128,
        120 => 2000,
        _ => usize::MAX,
    }
}

/// `s` cut to at most `max` bytes at a UTF-8 boundary.
fn cut(s: &str, max: usize) -> &str {
    let mut end = s.len().min(max);
    while !s.is_char_boundary(end) {
        end -= 1;
    }
    &s[..end]
}

/// New record-2 datasets per dataset number; an empty list removes the dataset. Later entries win.
fn new_datasets(r: &Resolved) -> BTreeMap<u8, Vec<String>> {
    let mut out = BTreeMap::new();
    for (f, v) in &r.texts {
        let Some(ds) = text_dataset(*f) else { continue };
        if *f == TextField::IptcCreated {
            let date = v.as_deref().filter(|d| is_full_date(d)).map(|d| d.replace('-', ""));
            out.insert(DS_DATE, date.into_iter().collect());
            out.insert(DS_TIME, vec![]);
        } else {
            out.insert(ds, v.iter().cloned().collect());
        }
    }
    for (f, items) in &r.lists {
        if let Some(ds) = list_dataset(*f) {
            out.insert(ds, items.clone());
        }
    }
    out
}

/// True when `r` puts a value into at least one IIM dataset (then a missing IIM block has to be created).
pub(crate) fn writes_iim(r: &Resolved) -> bool {
    new_datasets(r).values().any(|v| !v.is_empty())
}

/// True when `r` sets or clears at least one IIM dataset.
pub(crate) fn touches_iim(r: &Resolved) -> bool {
    !new_datasets(r).is_empty()
}

/// One 8BIM resource: id, raw pascal name (length byte, name, padding), data and the raw resource bytes.
struct Resource<'a> {
    id: u16,
    name: &'a [u8],
    data: &'a [u8],
    raw: &'a [u8],
}

/// The 8BIM resources and the bytes after the last one that could be parsed.
fn split_resources(irb: &[u8]) -> (Vec<Resource<'_>>, &[u8]) {
    let mut out = Vec::new();
    let mut p = irb.strip_prefix(IRB_SIG).unwrap_or(irb);
    while p.len() >= 12 && &p[..4] == b"8BIM" {
        let name_total = (1 + usize::from(p[6])).div_ceil(2) * 2;
        let size_at = 6 + name_total;
        let Some(size) = p.get(size_at..size_at + 4) else { break };
        let size = u32::from_be_bytes([size[0], size[1], size[2], size[3]]) as usize;
        let data_at = size_at + 4;
        let Some(data) = data_at.checked_add(size).and_then(|end| p.get(data_at..end)) else {
            break;
        };
        let end = (data_at + size + size % 2).min(p.len());
        out.push(Resource {
            id: u16::from_be_bytes([p[4], p[5]]),
            name: &p[6..size_at],
            data,
            raw: &p[..end],
        });
        p = &p[end..];
    }
    (out, p)
}

fn push_resource(out: &mut Vec<u8>, id: u16, name: &[u8], data: &[u8]) {
    out.extend(b"8BIM");
    out.extend(id.to_be_bytes());
    out.extend(name);
    out.extend((data.len() as u32).to_be_bytes());
    out.extend(data);
    if data.len() % 2 == 1 {
        out.push(0);
    }
}

/// One IIM dataset: record, dataset number, value and its raw bytes (marker, numbers, length, value).
struct Dataset {
    rec: u8,
    ds: u8,
    value: Vec<u8>,
    raw: Vec<u8>,
}

impl Dataset {
    fn new(rec: u8, ds: u8, value: &[u8]) -> Dataset {
        let mut raw = vec![0x1C, rec, ds];
        match u16::try_from(value.len()) {
            Ok(len) if len < 0x8000 => raw.extend(len.to_be_bytes()),
            // extended dataset (only re-encoded Latin-1 values can get this long): 4-byte length field
            _ => {
                raw.extend(0x8004u16.to_be_bytes());
                raw.extend((value.len() as u32).to_be_bytes());
            }
        }
        raw.extend(value);
        Dataset {
            rec,
            ds,
            value: value.to_vec(),
            raw,
        }
    }
}

/// The datasets of an IIM block and the bytes after the last one that could be parsed.
fn split_datasets(iim: &[u8]) -> (Vec<Dataset>, &[u8]) {
    let mut out = Vec::new();
    let mut p = iim;
    while p.len() >= 5 && p[0] == 0x1C {
        let len = u16::from_be_bytes([p[3], p[4]]);
        let (value_at, size) = if len & 0x8000 != 0 {
            // extended dataset: the low 15 bits give the size of the length field
            let n = usize::from(len & 0x7FFF);
            let Some(field) = p.get(5..5 + n).filter(|_| n <= 8) else {
                break;
            };
            (5 + n, field.iter().fold(0usize, |acc, &b| (acc << 8) | usize::from(b)))
        } else {
            (5, usize::from(len))
        };
        let Some(end) = value_at.checked_add(size).filter(|&e| e <= p.len()) else {
            break;
        };
        out.push(Dataset {
            rec: p[1],
            ds: p[2],
            value: p[value_at..end].to_vec(),
            raw: p[..end].to_vec(),
        });
        p = &p[end..];
    }
    (out, p)
}

/// The new IIM block: record 1 with charset UTF-8, record 2 with the changed datasets replaced (ascending by
/// dataset number, version 2:0 present), other records and unparsable trailing bytes as they were.
fn rewrite_datasets(old: &[u8], r: &Resolved) -> Vec<u8> {
    let (mut sets, tail) = split_datasets(old);
    let utf8 = sets
        .iter()
        .any(|d| d.rec == 1 && d.ds == 90 && d.value.starts_with(UTF8_CHARSET));
    if !utf8 {
        for d in sets
            .iter_mut()
            .filter(|d| d.rec == 2 && !BINARY_DATASETS.contains(&d.ds))
        {
            if !d.value.is_ascii() {
                let text: String = d.value.iter().map(|&b| char::from(b)).collect();
                *d = Dataset::new(2, d.ds, text.as_bytes());
            }
        }
        sets.retain(|d| !(d.rec == 1 && d.ds == 90));
        sets.push(Dataset::new(1, 90, UTF8_CHARSET));
    }
    if !sets.iter().any(|d| d.rec == 2 && d.ds == 0) {
        sets.push(Dataset::new(2, 0, &RECORD_VERSION));
    }
    let changes = new_datasets(r);
    sets.retain(|d| !(d.rec == 2 && changes.contains_key(&d.ds)));
    for (&ds, values) in &changes {
        for v in values {
            sets.push(Dataset::new(2, ds, cut(v, max_len(ds)).as_bytes()));
        }
    }
    // stable: repeated datasets keep their order
    sets.sort_by_key(|d| (d.rec, if d.rec <= 2 { d.ds } else { 0 }));
    let mut out: Vec<u8> = sets.into_iter().flat_map(|d| d.raw).collect();
    out.extend(tail);
    out
}

/// Builds the full new image resource block (without the `Photoshop 3.0\0` signature): the IIM resource 0x0404
/// rewritten for `r`, the digest 0x0425 set to the MD5 of the new IIM, all other resources byte-identical.
pub(crate) fn rewrite_iim(old_irb: Option<&[u8]>, r: &Resolved) -> Vec<u8> {
    let (resources, tail) = old_irb.map(split_resources).unwrap_or_default();
    let old_iim = resources
        .iter()
        .find(|res| res.id == RES_IPTC)
        .map_or(&[][..], |res| res.data);
    let iim = rewrite_datasets(old_iim, r);
    let digest = Md5::digest(&iim);
    let empty_name: &[u8] = &[0, 0];
    let (mut iim_done, mut digest_done) = (false, false);
    let mut out = Vec::new();
    for res in &resources {
        match res.id {
            RES_IPTC if !iim_done => {
                push_resource(&mut out, RES_IPTC, res.name, &iim);
                iim_done = true;
            }
            RES_IPTC_DIGEST if !digest_done => {
                push_resource(&mut out, RES_IPTC_DIGEST, res.name, &digest);
                digest_done = true;
            }
            _ => out.extend(res.raw),
        }
    }
    if !iim_done {
        push_resource(&mut out, RES_IPTC, empty_name, &iim);
    }
    if !digest_done {
        push_resource(&mut out, RES_IPTC_DIGEST, empty_name, &digest);
    }
    out.extend(tail);
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::edit::{ListField, TextField};
    use crate::extract::iptc::{parse_iim, parse_irb};
    use deepdive_testkit::{iptc_iim, photoshop_irb};
    use md5::{Digest, Md5};

    /// (id, raw bytes of the whole resource) of every 8BIM resource.
    fn resources(irb: &[u8]) -> Vec<(u16, Vec<u8>)> {
        let mut out = Vec::new();
        let mut p = irb;
        while p.len() >= 12 && &p[..4] == b"8BIM" {
            let id = u16::from_be_bytes([p[4], p[5]]);
            let name_total = (1 + usize::from(p[6])).div_ceil(2) * 2;
            let at = 6 + name_total;
            let size = u32::from_be_bytes(p[at..at + 4].try_into().unwrap()) as usize;
            let end = at + 4 + size + size % 2;
            out.push((id, p[..end].to_vec()));
            p = &p[end..];
        }
        assert!(p.is_empty(), "trailing bytes");
        out
    }

    fn data_of(res: &[u8]) -> &[u8] {
        let name_total = (1 + usize::from(res[6])).div_ceil(2) * 2;
        let at = 6 + name_total;
        let size = u32::from_be_bytes(res[at..at + 4].try_into().unwrap()) as usize;
        &res[at + 4..at + 4 + size]
    }

    fn iim_of(irb: &[u8]) -> Vec<u8> {
        let r = resources(irb);
        let (_, res) = r.iter().find(|(id, _)| *id == 0x0404).expect("IIM resource");
        data_of(res).to_vec()
    }

    /// (record, dataset, value) of every dataset.
    fn datasets(iim: &[u8]) -> Vec<(u8, u8, Vec<u8>)> {
        let mut out = Vec::new();
        let mut p = iim;
        while !p.is_empty() {
            assert_eq!(p[0], 0x1C);
            let len = usize::from(u16::from_be_bytes([p[3], p[4]]));
            out.push((p[1], p[2], p[5..5 + len].to_vec()));
            p = &p[5 + len..];
        }
        out
    }

    fn values(iim: &[u8], rec: u8, ds: u8) -> Vec<String> {
        datasets(iim)
            .into_iter()
            .filter(|d| d.0 == rec && d.1 == ds)
            .map(|d| String::from_utf8(d.2).unwrap())
            .collect()
    }

    fn named_resource(id: u16, name: &[u8], data: &[u8]) -> Vec<u8> {
        let mut out = b"8BIM".to_vec();
        out.extend(id.to_be_bytes());
        out.push(name.len() as u8);
        out.extend(name);
        if name.len().is_multiple_of(2) {
            out.push(0);
        }
        out.extend((data.len() as u32).to_be_bytes());
        out.extend(data);
        if data.len() % 2 == 1 {
            out.push(0);
        }
        out
    }

    fn texts(t: &[(TextField, Option<&str>)]) -> Resolved {
        Resolved {
            texts: t.iter().map(|(f, v)| (*f, v.map(str::to_string))).collect(),
            lists: vec![],
        }
    }

    fn md5(b: &[u8]) -> Vec<u8> {
        Md5::digest(b).to_vec()
    }

    #[test]
    fn changed_datasets_replaced_others_kept() {
        let old_iim = iptc_iim(&[
            (1, 90, b"\x1b%G"),
            (2, 0, &[0, 4]),
            (2, 5, b"Alt"),
            (2, 25, b"a"),
            (2, 25, b"b"),
            (2, 90, b"Rom"),
            (2, 120, b"Caption"),
            (7, 10, &[1, 2, 3]),
        ]);
        let thumb = named_resource(0x040C, b"thumb", &[9; 7]);
        let after = named_resource(0x03ED, b"", &[1; 16]);
        let mut old = thumb.clone();
        old.extend(&photoshop_irb(&old_iim, Some([0; 16]))[14..]);
        old.extend(&after);
        let r = Resolved {
            texts: vec![(TextField::Title, Some("Neu".into())), (TextField::City, None)],
            lists: vec![(ListField::Keywords, vec!["x".into(), "y".into()])],
        };
        let new = rewrite_iim(Some(&old), &r);

        let res = resources(&new);
        let ids: Vec<u16> = res.iter().map(|r| r.0).collect();
        assert_eq!(ids, [0x040C, 0x0404, 0x0425, 0x03ED]);
        assert_eq!(res[0].1, thumb);
        assert_eq!(res[3].1, after);

        let iim = iim_of(&new);
        assert_eq!(data_of(&res[2].1), md5(&iim));
        let parsed = parse_irb(&new).unwrap();
        assert_eq!(parsed.digest_matches, Some(true));
        assert_eq!(values(&iim, 2, 5), ["Neu"]);
        assert_eq!(values(&iim, 2, 25), ["x", "y"]);
        assert!(values(&iim, 2, 90).is_empty());
        assert_eq!(values(&iim, 2, 120), ["Caption"]);
        let order: Vec<(u8, u8)> = datasets(&iim).iter().map(|d| (d.0, d.1)).collect();
        assert_eq!(order, [(1, 90), (2, 0), (2, 5), (2, 25), (2, 25), (2, 120), (7, 10)]);
        // untouched datasets are byte-identical
        for raw in [
            iptc_iim(&[(2, 0, &[0, 4])]),
            iptc_iim(&[(2, 120, b"Caption")]),
            iptc_iim(&[(7, 10, &[1, 2, 3])]),
        ] {
            assert!(iim.windows(raw.len()).any(|w| w == raw.as_slice()));
        }
    }

    #[test]
    fn latin1_is_reencoded_to_utf8_and_digest_added() {
        let old_iim = iptc_iim(&[(2, 90, b"M\xfcnchen"), (2, 5, b"Alt")]);
        let old = &photoshop_irb(&old_iim, None)[14..];
        let new = rewrite_iim(Some(old), &texts(&[(TextField::Title, Some("Größe"))]));
        let iim = iim_of(&new);
        assert_eq!(values(&iim, 1, 90), ["\x1b%G"]);
        assert_eq!(values(&iim, 2, 90), ["München"]);
        assert_eq!(values(&iim, 2, 5), ["Größe"]);
        assert_eq!(datasets(&iim)[1], (2, 0, vec![0, 4]));
        let parsed = parse_irb(&new).unwrap();
        assert_eq!(parsed.digest_matches, Some(true));
        assert!(parsed.tags.iter().any(|t| t.val_text == "München"));
    }

    #[test]
    fn missing_irb_gets_iim_version_charset_and_digest() {
        let new = rewrite_iim(None, &texts(&[(TextField::City, Some("Rom"))]));
        let ids: Vec<u16> = resources(&new).iter().map(|r| r.0).collect();
        assert_eq!(ids, [0x0404, 0x0425]);
        let iim = iim_of(&new);
        assert_eq!(
            datasets(&iim),
            [
                (1, 90, b"\x1b%G".to_vec()),
                (2, 0, vec![0, 4]),
                (2, 90, b"Rom".to_vec())
            ]
        );
        assert_eq!(parse_irb(&new).unwrap().digest_matches, Some(true));
    }

    #[test]
    fn irb_without_iim_keeps_its_resources() {
        let other = named_resource(0x03ED, b"", &[1; 16]);
        let new = rewrite_iim(Some(&other), &texts(&[(TextField::City, Some("Rom"))]));
        let res = resources(&new);
        assert_eq!(res[0].1, other);
        assert_eq!(res.iter().map(|r| r.0).collect::<Vec<_>>(), [0x03ED, 0x0404, 0x0425]);
    }

    #[test]
    fn values_are_cut_at_the_iim_maximum() {
        let long = "ä".repeat(70);
        let r = Resolved {
            texts: vec![
                (
                    TextField::Creator,
                    Some("Anna Muster, Ben Beispiel, Carla Probe".into()),
                ),
                (TextField::Category, Some("ABCDE".into())),
                (TextField::Description, Some("d".repeat(2500))),
            ],
            lists: vec![(ListField::Keywords, vec![long.clone(), "kurz".into()])],
        };
        let iim = iim_of(&rewrite_iim(None, &r));
        assert_eq!(values(&iim, 2, 25), ["ä".repeat(32), "kurz".into()]);
        assert_eq!(values(&iim, 2, 80), ["Anna Muster, Ben Beispiel, Carla"]);
        assert_eq!(values(&iim, 2, 15), ["ABC"]);
        assert_eq!(values(&iim, 2, 120)[0].len(), 2000);
    }

    #[test]
    fn mapping_of_fields_to_datasets() {
        let r = Resolved {
            texts: vec![
                (TextField::Headline, Some("H".into())),
                (TextField::Urgency, Some("3".into())),
                (TextField::Genre, Some("G".into())),
                (TextField::DescriptionWriter, Some("W".into())),
                (TextField::CreatorTitle, Some("CT".into())),
                (TextField::Credit, Some("Cr".into())),
                (TextField::Source, Some("S".into())),
                (TextField::Copyright, Some("C".into())),
                (TextField::Instructions, Some("I".into())),
                (TextField::JobId, Some("J".into())),
                (TextField::Sublocation, Some("SL".into())),
                (TextField::Region, Some("R".into())),
                (TextField::Country, Some("Co".into())),
                (TextField::CountryCode, Some("DEU".into())),
            ],
            lists: vec![
                (ListField::Categories, vec!["k1".into(), "k2".into()]),
                (ListField::SubjectCodes, vec!["IPTC:1".into(), "IPTC:2".into()]),
            ],
        };
        let iim = iim_of(&rewrite_iim(None, &r));
        let got: Vec<(u8, String)> = datasets(&iim)
            .into_iter()
            .filter(|d| d.0 == 2 && d.1 != 0)
            .map(|d| (d.1, String::from_utf8(d.2).unwrap()))
            .collect();
        let want: Vec<(u8, String)> = [
            (4, "G"),
            (10, "3"),
            (12, "IPTC:1"),
            (12, "IPTC:2"),
            (20, "k1"),
            (20, "k2"),
            (40, "I"),
            (85, "CT"),
            (92, "SL"),
            (95, "R"),
            (100, "DEU"),
            (101, "Co"),
            (103, "J"),
            (105, "H"),
            (110, "Cr"),
            (115, "S"),
            (116, "C"),
            (122, "W"),
        ]
        .into_iter()
        .map(|(d, v)| (d, v.to_string()))
        .collect();
        assert_eq!(got, want);
    }

    #[test]
    fn creation_date_full_partial_and_cleared() {
        let old_iim = iptc_iim(&[
            (1, 90, b"\x1b%G"),
            (2, 0, &[0, 4]),
            (2, 55, b"20200101"),
            (2, 60, b"101010+0000"),
        ]);
        let old = photoshop_irb(&old_iim, None)[14..].to_vec();
        let iim = iim_of(&rewrite_iim(
            Some(&old),
            &texts(&[(TextField::IptcCreated, Some("2024-05-12"))]),
        ));
        assert_eq!(values(&iim, 2, 55), ["20240512"]);
        assert!(values(&iim, 2, 60).is_empty());
        for partial in [Some("2024"), Some("2024-05"), None] {
            let iim = iim_of(&rewrite_iim(Some(&old), &texts(&[(TextField::IptcCreated, partial)])));
            assert!(values(&iim, 2, 55).is_empty(), "{partial:?}");
            assert!(values(&iim, 2, 60).is_empty(), "{partial:?}");
        }
    }

    #[test]
    fn fields_without_iim_dataset_leave_iim_untouched() {
        let old_iim = iptc_iim(&[(1, 90, b"\x1b%G"), (2, 0, &[0, 4]), (2, 90, b"Rom")]);
        let old = photoshop_irb(&old_iim, Some(Md5::digest(&old_iim).into()))[14..].to_vec();
        let r = Resolved {
            texts: vec![
                (TextField::Event, Some("E".into())),
                (TextField::UsageTerms, Some("U".into())),
                (TextField::DigitalSourceType, Some("D".into())),
                (TextField::ModelRelease, Some("M".into())),
                (TextField::PropertyRelease, Some("P".into())),
            ],
            lists: vec![
                (ListField::Persons, vec!["Anna".into()]),
                (ListField::SceneCodes, vec!["011900".into()]),
                (ListField::Organisations, vec!["ACME".into()]),
            ],
        };
        assert_eq!(rewrite_iim(Some(&old), &r), old);
        assert!(!writes_iim(&r));
    }

    #[test]
    fn writes_iim_only_for_values_in_iim_fields() {
        assert!(writes_iim(&texts(&[(TextField::City, Some("Rom"))])));
        assert!(!writes_iim(&texts(&[(TextField::City, None)])));
        assert!(!writes_iim(&texts(&[(TextField::IptcCreated, Some("2024"))])));
        assert!(writes_iim(&texts(&[(TextField::IptcCreated, Some("2024-05-12"))])));
        assert!(writes_iim(&Resolved {
            texts: vec![],
            lists: vec![(ListField::Keywords, vec!["k".into()])],
        }));
        assert!(!writes_iim(&Resolved {
            texts: vec![],
            lists: vec![(ListField::Keywords, vec![])],
        }));
    }

    #[test]
    fn written_values_read_back() {
        let r = Resolved {
            texts: vec![(TextField::Title, Some("Größe".into()))],
            lists: vec![(ListField::Keywords, vec!["Rom".into(), "Café".into()])],
        };
        let tags = parse_iim(&iim_of(&rewrite_iim(None, &r)));
        let kw: Vec<&str> = tags
            .iter()
            .filter(|t| t.key == "2:25 Keywords")
            .map(|t| t.val_text.as_str())
            .collect();
        assert_eq!(kw, ["Rom", "Café"]);
        assert!(tags.iter().any(|t| t.key == "2:5 ObjectName" && t.val_text == "Größe"));
    }
}
