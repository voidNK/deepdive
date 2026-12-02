use std::collections::{HashSet, VecDeque};
use std::io::{Read, Seek};

use anyhow::{Context as _, Result, anyhow};
use exif::{Context, In, Tag, Value};

use super::reader::{MAX_XMP_READ, read_exact_at};
use crate::model::{RawTag, TagNs};

const MAX_TEXT: usize = 1024;
const MAX_BINARY: usize = 64;
const TAG_XMP: Tag = Tag(Context::Tiff, 700);
const TAG_IPTC: Tag = Tag(Context::Tiff, 33723);
const TAG_ICC: Tag = Tag(Context::Tiff, 34675);

#[derive(Debug, Default, Clone)]
pub struct TiffResult {
    pub tags: Vec<RawTag>,
    pub thumb: Option<Vec<u8>>,
    pub xmp: Option<String>,
    pub iptc: Option<Vec<u8>>,
    /// Size of the full-resolution image of TIFF-based RAWs: the largest IFD with NewSubfileType 0 (its DNG
    /// DefaultCropSize when present). IFD0 of NEF/ARW/DNG is often only a reduced preview.
    pub raw_dims: Option<(u32, u32)>,
    /// Largest embedded JPEG preview (location in the file only; not read).
    pub preview: Option<PreviewRef>,
    /// Every JPEG preview found (any order); `preview` is the largest of them.
    pub previews: Vec<PreviewRef>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PreviewRef {
    pub offset: u64,
    pub len: u64,
    pub width: Option<u32>,
    pub height: Option<u32>,
}

pub(super) fn truncate_utf8(s: &mut String, max: usize) {
    if s.len() > max {
        let mut end = max;
        while !s.is_char_boundary(end) {
            end -= 1;
        }
        s.truncate(end);
    }
}

fn first_num(v: &Value) -> Option<f64> {
    match v {
        Value::Byte(a) => a.first().map(|&x| f64::from(x)),
        Value::Short(a) => a.first().map(|&x| f64::from(x)),
        Value::Long(a) => a.first().map(|&x| f64::from(x)),
        Value::SByte(a) => a.first().map(|&x| f64::from(x)),
        Value::SShort(a) => a.first().map(|&x| f64::from(x)),
        Value::SLong(a) => a.first().map(|&x| f64::from(x)),
        Value::Float(a) => a.first().map(|&x| f64::from(x)),
        Value::Double(a) => a.first().copied(),
        Value::Rational(a) => a.first().map(|x| x.to_f64()),
        Value::SRational(a) => a.first().map(|x| x.to_f64()),
        _ => None,
    }
    .filter(|x| x.is_finite())
}

fn raw_bytes(v: &Value, little_endian: bool) -> Option<Vec<u8>> {
    match v {
        Value::Byte(b) | Value::Undefined(b, _) => Some(b.clone()),
        // IPTC-NAA is commonly stored as LONG: restore the original byte stream.
        Value::Long(l) => Some(
            l.iter()
                .flat_map(|x| {
                    if little_endian {
                        x.to_le_bytes()
                    } else {
                        x.to_be_bytes()
                    }
                })
                .collect(),
        ),
        _ => None,
    }
}

fn is_binary(tag: Tag, v: &Value) -> bool {
    if matches!(
        tag,
        Tag::MakerNote | Tag::JPEGInterchangeFormat | Tag::JPEGInterchangeFormatLength | Tag::StripOffsets
    ) || tag == TAG_ICC
    {
        return true;
    }
    matches!(v, Value::Undefined(b, _) if b.len() > MAX_BINARY)
}

/// Tag name; DNG tags unknown to kamadak-exif get their DNG spec names.
fn tag_key(tag: Tag) -> String {
    if tag.0 == Context::Tiff {
        match tag.1 {
            0xC612 => return "DNGVersion".into(),
            0xC613 => return "DNGBackwardVersion".into(),
            0xC614 => return "UniqueCameraModel".into(),
            0xC615 => return "LocalizedCameraModel".into(),
            _ => {}
        }
    }
    tag.to_string()
}

fn text_of(f: &exif::Field) -> String {
    let mut s = match &f.value {
        Value::Ascii(parts) => parts
            .iter()
            .map(|p| String::from_utf8_lossy(p).trim_end_matches('\0').trim().to_string())
            .collect::<Vec<_>>()
            .join(", "),
        _ => f.display_value().to_string(),
    };
    truncate_utf8(&mut s, MAX_TEXT);
    s
}

/// Parses a TIFF blob (as found in JPEG Exif APP1 or at the start of a TIFF file).
pub fn parse_tiff_blob(blob: Vec<u8>) -> Result<TiffResult> {
    let exif = exif::Reader::new().read_raw(blob).map_err(|e| anyhow!("exif: {e}"))?;
    let mut res = TiffResult::default();
    for f in exif.fields() {
        if f.ifd_num != In::PRIMARY {
            continue;
        }
        if f.tag == TAG_XMP {
            if let Some(b) = raw_bytes(&f.value, exif.little_endian()) {
                res.xmp = Some(String::from_utf8_lossy(&b).into_owned());
            }
            continue;
        }
        if f.tag == TAG_IPTC {
            if let Some(b) = raw_bytes(&f.value, exif.little_endian()) {
                res.iptc = Some(b);
            }
            continue;
        }
        if is_binary(f.tag, &f.value) {
            continue;
        }
        res.tags.push(RawTag {
            ns: TagNs::Exif,
            key: tag_key(f.tag),
            val_text: text_of(f),
            val_num: first_num(&f.value),
        });
    }
    let uint = |t: Tag| exif.get_field(t, In::THUMBNAIL).and_then(|f| f.value.get_uint(0));
    if let (Some(off), Some(len)) = (uint(Tag::JPEGInterchangeFormat), uint(Tag::JPEGInterchangeFormatLength)) {
        let (off, len) = (off as usize, len as usize);
        res.thumb = off
            .checked_add(len)
            .and_then(|end| exif.buf().get(off..end))
            .map(<[u8]>::to_vec);
    }
    Ok(res)
}

const MAX_IFDS: usize = 32;
const MAX_ENTRIES: usize = 1000;
const MAX_VALUE: u64 = 64 * 1024;
/// Total bytes (IFD tables + out-of-line values + thumbnail) one walk may read; keeps us below `MAX_META_READ`.
const WALK_BUDGET: u64 = 200 * 1024;

const T_SHORT: u16 = 3;
const T_LONG: u16 = 4;
const T_IFD: u16 = 13;

const TAG_NEW_SUBFILE: u16 = 0x00FE;
const TAG_WIDTH: u16 = 0x0100;
const TAG_HEIGHT: u16 = 0x0101;
const TAG_COMPRESSION: u16 = 0x0103;
const TAG_PHOTOMETRIC: u16 = 0x0106;
const TAG_STRIP_OFFSETS: u16 = 0x0111;
const TAG_STRIP_COUNTS: u16 = 0x0117;
const TAG_SUBIFDS: u16 = 0x014A;
const TAG_JIF: u16 = 0x0201;
const TAG_JIF_LEN: u16 = 0x0202;
const TAG_CFA_PATTERN: u16 = 0x828E;
const TAG_MAKER_NOTE: u16 = 0x927C;
const TAG_ICC_PROFILE: u16 = 0x8773;
const TAG_XMP_NUM: u16 = 700;
const TAG_IPTC_NUM: u16 = 33723;
const TAG_EXIF_IFD: u16 = 0x8769;
const TAG_GPS_IFD: u16 = 0x8825;
const TAG_INTEROP_IFD: u16 = 0xA005;
const TAG_CR2_SLICES: u16 = 0xC640;
const TAG_DEFAULT_CROP: u16 = 0xC620;

#[derive(Clone, Copy)]
struct Order(bool);

impl Order {
    fn u16(self, b: &[u8]) -> u16 {
        let a = [b.first().copied().unwrap_or(0), b.get(1).copied().unwrap_or(0)];
        if self.0 {
            u16::from_le_bytes(a)
        } else {
            u16::from_be_bytes(a)
        }
    }
    fn u32(self, b: &[u8]) -> u32 {
        let mut a = [0u8; 4];
        for (d, s) in a.iter_mut().zip(b) {
            *d = *s;
        }
        if self.0 {
            u32::from_le_bytes(a)
        } else {
            u32::from_be_bytes(a)
        }
    }
    fn w16(self, v: u16) -> [u8; 2] {
        if self.0 { v.to_le_bytes() } else { v.to_be_bytes() }
    }
    fn w32(self, v: u32) -> [u8; 4] {
        if self.0 { v.to_le_bytes() } else { v.to_be_bytes() }
    }
}

fn type_size(typ: u16) -> Option<u64> {
    match typ {
        1 | 2 | 6 | 7 => Some(1),
        3 | 8 => Some(2),
        4 | 9 | 11 | T_IFD => Some(4),
        5 | 10 | 12 => Some(8),
        _ => None,
    }
}

#[derive(Clone)]
struct Ent {
    tag: u16,
    typ: u16,
    count: u32,
    /// Value bytes in file byte order, exactly `count * size(typ)` long.
    data: Vec<u8>,
}

impl Ent {
    fn num(&self, o: Order) -> Option<u32> {
        match self.typ {
            T_SHORT if self.data.len() >= 2 => Some(u32::from(o.u16(&self.data))),
            T_LONG if self.data.len() >= 4 => Some(o.u32(&self.data)),
            _ => None,
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Role {
    Ifd0,
    Exif,
    Gps,
    Interop,
    Ifd1,
    Sub,
    Other,
}

struct Ifd {
    role: Role,
    entries: Vec<Ent>,
    next: u32,
}

struct Walker<'a, R: Read + Seek> {
    r: &'a mut R,
    file_len: u64,
    o: Order,
    budget: u64,
}

impl<R: Read + Seek> Walker<'_, R> {
    fn take(&mut self, n: u64) -> bool {
        if n > self.budget {
            return false;
        }
        self.budget -= n;
        true
    }

    /// `Ok(None)`: unreadable or out of range (skipped by the caller); `Err`: hostile structure (limits exceeded).
    fn read_ifd(&mut self, off: u32, role: Role) -> Result<Option<Ifd>> {
        let off = u64::from(off);
        if off < 8 || off + 2 > self.file_len || !self.take(2) {
            return Ok(None);
        }
        let Ok(head) = read_exact_at(self.r, off, 2) else {
            return Ok(None);
        };
        let n = usize::from(self.o.u16(&head));
        if n > MAX_ENTRIES {
            return if role == Role::Ifd0 {
                Err(anyhow!("IFD with {n} entries"))
            } else {
                Ok(None)
            };
        }
        let slim = matches!(role, Role::Sub | Role::Other);
        let table_len = n * 12 + 4;
        if off + 2 + table_len as u64 > self.file_len || !self.take(table_len as u64) {
            return Ok(None);
        }
        let Ok(table) = read_exact_at(self.r, off + 2, table_len) else {
            return Ok(None);
        };
        let mut entries = Vec::with_capacity(n);
        for c in table.chunks(12).take(n).filter(|c| c.len() == 12) {
            let (tag, typ, count) = (self.o.u16(c), self.o.u16(&c[2..]), self.o.u32(&c[4..]));
            if tag == TAG_SUBIFDS && role == Role::Ifd0 && count as usize > MAX_IFDS {
                return Err(anyhow!("{count} SubIFDs"));
            }
            let Some(size) = type_size(typ) else { continue };
            let total = size * u64::from(count);
            if total == 0 {
                continue;
            }
            let data = if total <= 4 {
                c[8..8 + total as usize].to_vec()
            } else {
                let voff = u64::from(self.o.u32(&c[8..]));
                if slim {
                    // DefaultCropSize (2 LONG/RATIONAL) is the only small value needed from these IFDs
                    if tag == TAG_DEFAULT_CROP
                        && total <= 16
                        && voff + total <= self.file_len
                        && self.take(total)
                        && let Ok(d) = read_exact_at(self.r, voff, total as usize)
                    {
                        entries.push(Ent {
                            tag,
                            typ,
                            count,
                            data: d,
                        });
                        continue;
                    }
                    // never emitted: only presence of the RAW markers matters for the preview decision
                    if matches!(tag, TAG_CR2_SLICES | TAG_CFA_PATTERN) {
                        entries.push(Ent {
                            tag,
                            typ,
                            count,
                            data: Vec::new(),
                        });
                    }
                    continue;
                }
                let big = matches!(tag, TAG_XMP_NUM | TAG_IPTC_NUM);
                if matches!(tag, TAG_MAKER_NOTE | TAG_ICC_PROFILE)
                    || total > if big { MAX_XMP_READ } else { MAX_VALUE }
                    || voff + total > self.file_len
                    || (!big && !self.take(total))
                {
                    continue;
                }
                match read_exact_at(self.r, voff, total as usize) {
                    Ok(d) => d,
                    Err(_) => continue,
                }
            };
            entries.push(Ent { tag, typ, count, data });
        }
        let next = self.o.u32(&table[n * 12..]);
        Ok(Some(Ifd { role, entries, next }))
    }
}

/// Larger by pixel area when both are known, otherwise by byte length.
fn preview_larger(a: &PreviewRef, b: &PreviewRef) -> bool {
    let area = |p: &PreviewRef| p.width.zip(p.height).map(|(w, h)| u64::from(w) * u64::from(h));
    match (area(a), area(b)) {
        (Some(x), Some(y)) if x != y => x > y,
        _ => a.len > b.len,
    }
}

/// The largest preview (see `preview_larger`); the first one wins a tie.
fn largest_preview(previews: &[PreviewRef]) -> Option<PreviewRef> {
    previews
        .iter()
        .fold(None, |best: Option<&PreviewRef>, p| match best {
            Some(b) if !preview_larger(p, b) => Some(b),
            _ => Some(p),
        })
        .cloned()
}

fn find(ifd: &Ifd, tag: u16) -> Option<&Ent> {
    ifd.entries.iter().find(|e| e.tag == tag)
}

fn pointer(ifd: &Ifd, tag: u16, o: Order) -> Option<u32> {
    find(ifd, tag)
        .filter(|e| e.count == 1 && matches!(e.typ, T_LONG | T_IFD))
        .map(|e| o.u32(&e.data))
}

/// JPEG preview described by this IFD (JPEGInterchangeFormat, or a single JPEG strip), if any.
fn preview_of(ifd: &Ifd, o: Order, file_len: u64) -> Option<PreviewRef> {
    let num = |t: u16| find(ifd, t).and_then(|e| e.num(o));
    let (off, len) = if let (Some(off), Some(len)) = (num(TAG_JIF), num(TAG_JIF_LEN)) {
        (off, len)
    } else {
        // Strip based: only plain JPEG compression, never the RAW data (CFA / linear raw / CR2 slices).
        let compression = num(TAG_COMPRESSION)?;
        let reduced = num(TAG_NEW_SUBFILE).is_some_and(|v| v & 1 == 1);
        let is_jpeg = compression == 6 || (compression == 7 && reduced);
        let raw_marker = find(ifd, TAG_CR2_SLICES).is_some()
            || find(ifd, TAG_CFA_PATTERN).is_some()
            || matches!(num(TAG_PHOTOMETRIC), Some(32803 | 34892));
        let single = |t: u16| find(ifd, t).is_some_and(|e| e.count == 1);
        if !is_jpeg || raw_marker || !single(TAG_STRIP_OFFSETS) || !single(TAG_STRIP_COUNTS) {
            return None;
        }
        (num(TAG_STRIP_OFFSETS)?, num(TAG_STRIP_COUNTS)?)
    };
    let (offset, len) = (u64::from(off), u64::from(len));
    if len == 0 || offset + len > file_len {
        return None;
    }
    Some(PreviewRef {
        offset,
        len,
        width: num(TAG_WIDTH),
        height: num(TAG_HEIGHT),
    })
}

/// First two values of a SHORT/LONG/RATIONAL entry as (width, height).
fn pair_of(e: &Ent, o: Order) -> Option<(u32, u32)> {
    let d = &e.data;
    let (w, h) = match e.typ {
        T_SHORT if d.len() >= 4 => (u32::from(o.u16(d)), u32::from(o.u16(&d[2..]))),
        T_LONG if d.len() >= 8 => (o.u32(d), o.u32(&d[4..])),
        5 if d.len() >= 16 => {
            let r = |at: usize| {
                let (n, den) = (o.u32(&d[at..]), o.u32(&d[at + 4..]));
                (den != 0).then(|| (f64::from(n) / f64::from(den)).round() as u32)
            };
            (r(0)?, r(8)?)
        }
        _ => return None,
    };
    (w > 0 && h > 0).then_some((w, h))
}

/// Size of the largest full-resolution (NewSubfileType 0) image IFD; DefaultCropSize wins within an IFD.
fn full_res_dims(ifds: &[Ifd], o: Order) -> Option<(u32, u32)> {
    ifds.iter()
        .filter(|i| matches!(i.role, Role::Ifd0 | Role::Ifd1 | Role::Sub | Role::Other))
        .filter(|i| find(i, TAG_NEW_SUBFILE).and_then(|e| e.num(o)) == Some(0))
        .filter_map(|i| {
            let num = |t: u16| find(i, t).and_then(|e| e.num(o)).filter(|v| *v > 0);
            find(i, TAG_DEFAULT_CROP)
                .and_then(|e| pair_of(e, o))
                .or_else(|| num(TAG_WIDTH).zip(num(TAG_HEIGHT)))
        })
        .max_by_key(|(w, h)| u64::from(*w) * u64::from(*h))
}

struct OutEnt {
    tag: u16,
    typ: u16,
    count: u32,
    data: Vec<u8>,
}

fn out_ifd(ifd: &Ifd, drop: &[u16]) -> Vec<OutEnt> {
    let mut v: Vec<OutEnt> = ifd
        .entries
        .iter()
        .filter(|e| !drop.contains(&e.tag))
        .map(|e| OutEnt {
            tag: e.tag,
            typ: e.typ,
            count: e.count,
            data: e.data.clone(),
        })
        .collect();
    v.sort_by_key(|e| e.tag);
    v
}

fn ptr_ent(tag: u16) -> OutEnt {
    OutEnt {
        tag,
        typ: T_LONG,
        count: 1,
        data: vec![0; 4],
    }
}

fn patch_ptr(v: &mut [OutEnt], tag: u16, val: u32, o: Order) {
    if let Some(e) = v.iter_mut().find(|e| e.tag == tag) {
        e.data = o.w32(val).to_vec();
    }
}

fn table_len(n: usize) -> u32 {
    (2 + 12 * n + 4) as u32
}

/// Follows the IFD pointers by seeking and returns a compact TIFF blob plus the largest JPEG preview reference.
type Walked = (Vec<u8>, Vec<PreviewRef>, Option<(u32, u32)>);

fn walk<R: Read + Seek>(r: &mut R, file_len: u64) -> Result<Walked> {
    let head = read_exact_at(r, 0, 8).context("reading TIFF header")?;
    let le = match &head[..4] {
        b"II*\0" => true,
        b"MM\0*" => false,
        _ => return Err(anyhow!("not a TIFF header")),
    };
    let o = Order(le);
    let mut w = Walker {
        r,
        file_len,
        o,
        budget: WALK_BUDGET,
    };

    let mut queue: VecDeque<(u32, Role)> = VecDeque::new();
    let mut visited: HashSet<u32> = HashSet::new();
    let mut ifds: Vec<Ifd> = Vec::new();
    queue.push_back((o.u32(&head[4..]), Role::Ifd0));
    while let Some((off, role)) = queue.pop_front() {
        if off == 0 || !visited.insert(off) {
            continue;
        }
        if ifds.len() >= MAX_IFDS {
            break; // keep what was found so far
        }
        let Some(ifd) = w.read_ifd(off, role)? else {
            if role == Role::Ifd0 {
                return Err(anyhow!("IFD0 unreadable"));
            }
            continue;
        };
        match role {
            Role::Ifd0 => {
                for (tag, role) in [(TAG_EXIF_IFD, Role::Exif), (TAG_GPS_IFD, Role::Gps)] {
                    if let Some(p) = pointer(&ifd, tag, o) {
                        queue.push_back((p, role));
                    }
                }
            }
            Role::Exif => {
                if let Some(p) = pointer(&ifd, TAG_INTEROP_IFD, o) {
                    queue.push_back((p, Role::Interop));
                }
            }
            _ => {}
        }
        if matches!(role, Role::Ifd0 | Role::Ifd1 | Role::Sub | Role::Other) {
            let next_role = if role == Role::Ifd0 { Role::Ifd1 } else { Role::Other };
            queue.push_back((ifd.next, next_role)); // IFD1 before the SubIFDs
            if role == Role::Ifd0
                && let Some(s) = find(&ifd, TAG_SUBIFDS)
            {
                for c in s.data.chunks(4).filter(|c| c.len() == 4) {
                    queue.push_back((o.u32(c), Role::Sub));
                }
            }
        }
        ifds.push(ifd);
    }

    let raw_dims = full_res_dims(&ifds, o);
    let previews: Vec<PreviewRef> = ifds
        .iter()
        .filter(|i| matches!(i.role, Role::Ifd0 | Role::Ifd1 | Role::Sub | Role::Other))
        .filter_map(|i| preview_of(i, o, file_len))
        .collect();

    let by_role = |role: Role| ifds.iter().find(|i| i.role == role);
    let ifd0 = by_role(Role::Ifd0).ok_or_else(|| anyhow!("no IFD0"))?;
    let (exif, gps, interop, ifd1) = (
        by_role(Role::Exif),
        by_role(Role::Gps),
        by_role(Role::Interop),
        by_role(Role::Ifd1),
    );

    let mut o0 = out_ifd(ifd0, &[TAG_EXIF_IFD, TAG_GPS_IFD, TAG_SUBIFDS]);
    if exif.is_some() {
        o0.push(ptr_ent(TAG_EXIF_IFD));
    }
    if gps.is_some() {
        o0.push(ptr_ent(TAG_GPS_IFD));
    }
    let mut oe = exif.map(|i| out_ifd(i, &[TAG_INTEROP_IFD]));
    if let (Some(v), Some(_)) = (oe.as_mut(), interop) {
        v.push(ptr_ent(TAG_INTEROP_IFD));
    }
    let og = gps.map(|i| out_ifd(i, &[]));
    let oi = interop.map(|i| out_ifd(i, &[]));
    let mut o1 = ifd1.map(|i| out_ifd(i, &[]));

    // thumbnail bytes of IFD1 are copied into the compact blob
    let mut thumb: Vec<u8> = Vec::new();
    if let Some(v) = o1.as_mut() {
        let val = |t: u16| {
            v.iter()
                .find(|e| e.tag == t)
                .and_then(|e| (e.data.len() >= 4).then(|| o.u32(&e.data)))
        };
        let src = val(TAG_JIF).zip(val(TAG_JIF_LEN));
        let mut ok = false;
        if let Some((off, len)) = src {
            let (off, len) = (u64::from(off), u64::from(len));
            if len > 0
                && len <= MAX_VALUE
                && off + len <= file_len
                && w.take(len)
                && let Ok(b) = read_exact_at(w.r, off, len as usize)
            {
                thumb = b;
                ok = true;
            }
        }
        if !ok {
            v.retain(|e| e.tag != TAG_JIF && e.tag != TAG_JIF_LEN);
        }
    }

    // layout: header, IFD0, Exif, GPS, Interop, IFD1, data (thumbnail first, then out-of-line values)
    let mut cur = 8u32;
    let off0 = cur;
    cur += table_len(o0.len());
    let mut place = |v: &Option<Vec<OutEnt>>| {
        v.as_ref().map(|v| {
            let at = cur;
            cur += table_len(v.len());
            at
        })
    };
    let (off_e, off_g, off_i, off_1) = (place(&oe), place(&og), place(&oi), place(&o1));
    let data_base = cur;
    let mut data: Vec<u8> = thumb;
    if data.len() % 2 == 1 {
        data.push(0);
    }
    if let Some(v) = o1.as_mut() {
        patch_ptr(v, TAG_JIF, data_base, o);
    }
    if let Some(a) = off_e {
        patch_ptr(&mut o0, TAG_EXIF_IFD, a, o);
    }
    if let Some(a) = off_g {
        patch_ptr(&mut o0, TAG_GPS_IFD, a, o);
    }
    if let (Some(v), Some(a)) = (oe.as_mut(), off_i) {
        patch_ptr(v, TAG_INTEROP_IFD, a, o);
    }

    let mut out = Vec::new();
    out.extend(if le { b"II*\0" } else { b"MM\0*" });
    out.extend(o.w32(off0));
    let mut emit = |v: &[OutEnt], next: u32, out: &mut Vec<u8>| {
        out.extend(o.w16(v.len() as u16));
        for e in v {
            out.extend(o.w16(e.tag));
            out.extend(o.w16(e.typ));
            out.extend(o.w32(e.count));
            if e.data.len() <= 4 {
                out.extend(&e.data);
                out.extend(std::iter::repeat_n(0u8, 4 - e.data.len()));
            } else {
                out.extend(o.w32(data_base + data.len() as u32));
                data.extend(&e.data);
                if data.len() % 2 == 1 {
                    data.push(0);
                }
            }
        }
        out.extend(o.w32(next));
    };
    emit(&o0, off_1.unwrap_or(0), &mut out);
    for v in [&oe, &og, &oi, &o1].into_iter().flatten() {
        emit(v, 0, &mut out);
    }
    out.extend(data);
    Ok((out, previews, raw_dims))
}

/// Follows IFD0 -> Exif/GPS/Interop -> IFD1 (and SubIFDs) by seeking and returns a compact TIFF blob with rewritten
/// offsets that `parse_tiff_blob` understands. Reads only IFD tables and small out-of-line values (MakerNote, ICC,
/// pixel data and values above 64 KiB are skipped), at most 32 IFDs with 1000 entries each.
pub fn compact_tiff<R: Read + Seek>(r: &mut R, file_len: u64) -> Result<Vec<u8>> {
    walk(r, file_len).map(|(blob, _, _)| blob)
}

/// Reads a TIFF-based file (TIFF/DNG/NEF/ARW/CR2/...) by following IFD pointers with `seek` (see `compact_tiff`).
pub fn read_tiff_file<R: Read + Seek>(r: &mut R, file_len: u64) -> Result<TiffResult> {
    let (blob, previews, raw_dims) = walk(r, file_len)?;
    let mut res = parse_tiff_blob(blob)?;
    res.preview = largest_preview(&previews);
    res.previews = previews;
    res.raw_dims = raw_dims;
    Ok(res)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::extract::reader::{BoundedReader, MAX_META_READ};
    use deepdive_testkit::{ExifSpec, RawKind, raw_file, tiff_blob, tiff_file, tiny_jpeg};
    use std::io::Cursor;

    #[test]
    fn tiff_tags_are_namespaced_exif() {
        let r = parse_tiff_blob(tiff_blob(&ExifSpec {
            model: Some("EOS R5".into()),
            iso: Some(400),
            ..Default::default()
        }))
        .unwrap();
        let iso = r.tags.iter().find(|t| t.key == "PhotographicSensitivity").unwrap();
        assert_eq!(iso.ns, TagNs::Exif);
        assert_eq!(iso.val_num, Some(400.0));
        let model = r.tags.iter().find(|t| t.key == "Model").unwrap();
        assert_eq!(model.val_text, "EOS R5");
    }

    #[test]
    fn maker_note_not_stored_and_long_text_truncated() {
        let r = parse_tiff_blob(tiff_blob(&ExifSpec {
            maker_note: Some(vec![7; 5000]),
            model: Some("x".repeat(3000)),
            ..Default::default()
        }))
        .unwrap();
        assert!(r.tags.iter().all(|t| t.key != "MakerNote"));
        assert!(r.tags.iter().all(|t| t.val_text.len() <= 1024));
    }

    #[test]
    fn truncation_respects_utf8_boundary() {
        let mut s = "\u{e4}".repeat(600);
        truncate_utf8(&mut s, 1023);
        assert_eq!(s.len(), 1022);
    }

    #[test]
    fn ifd1_thumbnail_extracted() {
        let r = parse_tiff_blob(tiff_blob(&ExifSpec {
            thumbnail: Some(tiny_jpeg()),
            ..Default::default()
        }))
        .unwrap();
        assert_eq!(r.thumb.as_deref(), Some(tiny_jpeg().as_slice()));
    }

    #[test]
    fn raw_tiff_reads_little() {
        let f = tiff_file(
            &ExifSpec {
                make: Some("NIKON CORPORATION".into()),
                ..Default::default()
            },
            20_000_000,
        );
        let len = f.len() as u64;
        let mut r = BoundedReader::new(Cursor::new(f), MAX_META_READ);
        read_tiff_file(&mut r, len).unwrap();
        assert!(r.bytes_read() < MAX_META_READ);
    }

    fn tiff_with_long_iptc(le: bool, payload: &[u8]) -> Vec<u8> {
        let w16 = |v: u16| if le { v.to_le_bytes() } else { v.to_be_bytes() };
        let w32 = |v: u32| if le { v.to_le_bytes() } else { v.to_be_bytes() };
        let mut t = Vec::new();
        t.extend(if le { b"II*\0" } else { b"MM\0*" });
        t.extend(w32(8));
        t.extend(w16(1));
        t.extend(w16(33723));
        t.extend(w16(4)); // LONG
        t.extend(w32((payload.len() / 4) as u32));
        t.extend(w32(26)); // data after IFD (8 + 2 + 12 + 4)
        t.extend(w32(0));
        for c in payload.chunks(4) {
            t.extend(c);
        }
        t
    }

    #[test]
    fn long_typed_iptc_is_restored_in_both_byte_orders() {
        let payload = b"\x1c\x02\x19\x00\x06Urlaub\x1c\x02\x00\x00";
        let payload = &payload[..payload.len() / 4 * 4];
        for le in [true, false] {
            let r = parse_tiff_blob(tiff_with_long_iptc(le, payload)).unwrap();
            assert_eq!(r.iptc.as_deref(), Some(payload), "le={le}");
        }
    }

    #[test]
    fn ifd_offset_beyond_eof_is_error() {
        let mut t = tiff_blob(&ExifSpec::default());
        t[4..8].copy_from_slice(&0xFFFF_FF00u32.to_le_bytes());
        assert!(parse_tiff_blob(t).is_err());
    }

    fn rawf(kind: RawKind, spec: &ExifSpec, exif_at: u64) -> Vec<u8> {
        raw_file(kind, spec, exif_at, 20_000_000)
    }

    fn read_raw(f: Vec<u8>) -> (Result<TiffResult>, u64) {
        let len = f.len() as u64;
        let mut r = BoundedReader::new(Cursor::new(f), MAX_META_READ);
        let res = read_tiff_file(&mut r, len);
        (res, r.bytes_read())
    }

    fn tag<'a>(r: &'a TiffResult, key: &str) -> Option<&'a RawTag> {
        r.tags.iter().find(|t| t.key == key)
    }

    #[test]
    fn exif_ifd_far_behind_start_is_found_reading_little() {
        for kind in [RawKind::Nef, RawKind::Cr2, RawKind::Dng, RawKind::Arw] {
            let f = rawf(
                kind,
                &ExifSpec {
                    iso: Some(800),
                    ..Default::default()
                },
                15_000_000,
            );
            let (res, read) = read_raw(f);
            let res = res.unwrap_or_else(|e| panic!("{kind:?}: {e}"));
            assert!(
                res.tags
                    .iter()
                    .any(|t| t.key == "PhotographicSensitivity" && t.val_num == Some(800.0)),
                "{kind:?}"
            );
            assert!(read < 64 * 1024, "{kind:?} read {read}");
        }
    }

    #[test]
    fn cr2_header_and_make() {
        let f = rawf(
            RawKind::Cr2,
            &ExifSpec {
                model: Some("Canon EOS R6".into()),
                datetime_original: Some("2024:05:06 07:08:09".into()),
                ..Default::default()
            },
            15_000_000,
        );
        assert_eq!(&f[8..10], b"CR");
        let (res, _) = read_raw(f);
        let res = res.unwrap();
        assert_eq!(tag(&res, "Make").unwrap().val_text, "Canon");
        assert_eq!(tag(&res, "Model").unwrap().val_text, "Canon EOS R6");
        assert!(tag(&res, "DateTimeOriginal").is_some());
    }

    #[test]
    fn dng_version_tag_present() {
        let (res, _) = read_raw(rawf(RawKind::Dng, &ExifSpec::default(), 15_000_000));
        let res = res.unwrap();
        assert!(tag(&res, "DNGVersion").is_some());
        assert!(tag(&res, "UniqueCameraModel").is_some());
    }

    #[test]
    fn arw_sony_make_normalized_later() {
        let (res, _) = read_raw(rawf(RawKind::Arw, &ExifSpec::default(), 15_000_000));
        assert_eq!(tag(&res.unwrap(), "Make").unwrap().val_text, "SONY");
    }

    #[test]
    fn nef_make_is_nikon() {
        let (res, _) = read_raw(rawf(RawKind::Nef, &ExifSpec::default(), 15_000_000));
        assert_eq!(tag(&res.unwrap(), "Make").unwrap().val_text, "NIKON CORPORATION");
    }

    #[test]
    fn largest_preview_is_referenced_not_read() {
        let f = rawf(
            RawKind::Nef,
            &ExifSpec {
                thumbnail: Some(tiny_jpeg()),
                ..Default::default()
            },
            15_000_000,
        );
        let (res, read) = read_raw(f);
        let res = res.unwrap();
        let p = res.preview.expect("preview");
        assert_eq!(p.width, Some(1620));
        assert_eq!(p.height, Some(1080));
        assert_eq!((p.offset, p.len), (0x20000, 300_000));
        assert_eq!(res.thumb.as_deref(), Some(tiny_jpeg().as_slice()));
        assert!(read < 64 * 1024, "read {read}");
    }

    #[test]
    fn previews_found_for_every_kind() {
        // CR2: strip based IFD0 preview (the RAW IFD with CR2Slices is not a preview); DNG: JPEG SubIFD
        // (compression 7, NewSubfileType 1; the RAW SubIFD is not); ARW: JPEGInterchangeFormat in IFD0.
        for (kind, w) in [
            (RawKind::Cr2, Some(1620)),
            (RawKind::Dng, Some(1024)),
            (RawKind::Arw, None),
        ] {
            let (res, _) = read_raw(rawf(kind, &ExifSpec::default(), 15_000_000));
            let p = res.unwrap().preview.unwrap_or_else(|| panic!("{kind:?}: no preview"));
            assert_eq!((p.offset, p.len, p.width), (0x20000, 300_000, w), "{kind:?}");
        }
    }

    #[test]
    fn raw_dims_from_full_resolution_ifd_for_every_kind() {
        for (kind, dims) in [
            (RawKind::Nef, (4000, 3000)),
            (RawKind::Cr2, (5184, 3456)),
            (RawKind::Dng, (5976, 3984)), // DefaultCropSize, not the 6000x4000 sensor area
            (RawKind::Arw, (6000, 4000)),
        ] {
            let (res, read) = read_raw(rawf(kind, &ExifSpec::default(), 15_000_000));
            assert_eq!(res.unwrap().raw_dims, Some(dims), "{kind:?}");
            assert!(read < 64 * 1024, "{kind:?} read {read}");
        }
        let (res, _) = read_raw(tiff_file(&ExifSpec::default(), 1000));
        assert_eq!(res.unwrap().raw_dims, None);
    }

    #[test]
    fn ifd_cycle_is_error_not_hang() {
        let mut f = rawf(
            RawKind::Nef,
            &ExifSpec {
                thumbnail: Some(tiny_jpeg()),
                ..Default::default()
            },
            15_000_000,
        );
        let u32at = |f: &[u8], o: usize| u32::from_le_bytes(f[o..o + 4].try_into().unwrap()) as usize;
        let ifd0 = u32at(&f, 4);
        let n0 = u16::from_le_bytes([f[ifd0], f[ifd0 + 1]]) as usize;
        let ifd1 = u32at(&f, ifd0 + 2 + 12 * n0);
        let n1 = u16::from_le_bytes([f[ifd1], f[ifd1 + 1]]) as usize;
        f[ifd1 + 2 + 12 * n1..ifd1 + 6 + 12 * n1].copy_from_slice(&(ifd0 as u32).to_le_bytes());
        let t = std::time::Instant::now();
        let (res, _) = read_raw(f);
        assert!(t.elapsed().as_secs() < 1);
        if let Ok(r) = res {
            assert!(tag(&r, "Make").is_some());
        }
    }

    #[test]
    fn subifd_count_and_ifd_entry_count_are_capped() {
        let f = rawf(RawKind::Nef, &ExifSpec::default(), 15_000_000);
        let ifd0 = u32::from_le_bytes(f[4..8].try_into().unwrap()) as usize;
        let n0 = u16::from_le_bytes([f[ifd0], f[ifd0 + 1]]) as usize;

        let mut a = f.clone();
        a[ifd0..ifd0 + 2].copy_from_slice(&0xFFFFu16.to_le_bytes());
        let (res, read) = read_raw(a);
        assert!(res.is_err());
        assert!(read < 64 * 1024);

        let mut b = f.clone();
        let sub = (0..n0)
            .map(|i| ifd0 + 2 + 12 * i)
            .find(|&o| u16::from_le_bytes([b[o], b[o + 1]]) == 0x014A)
            .unwrap();
        b[sub + 4..sub + 8].copy_from_slice(&10_000u32.to_le_bytes());
        let (res, read) = read_raw(b);
        assert!(res.is_err());
        assert!(read < 64 * 1024);
    }

    #[test]
    fn garbage_pointers_do_not_fail_the_whole_file() {
        // Exif pointer far beyond EOF: IFD0 tags survive.
        let mut f = rawf(
            RawKind::Arw,
            &ExifSpec {
                iso: Some(100),
                ..Default::default()
            },
            15_000_000,
        );
        let n = f.len();
        let ifd0 = u32::from_le_bytes(f[4..8].try_into().unwrap()) as usize;
        let cnt = u16::from_le_bytes([f[ifd0], f[ifd0 + 1]]) as usize;
        let e = (0..cnt)
            .map(|i| ifd0 + 2 + 12 * i)
            .find(|&o| u16::from_le_bytes([f[o], f[o + 1]]) == 0x8769)
            .unwrap();
        f[e + 8..e + 12].copy_from_slice(&((n as u32) + 100).to_le_bytes());
        let (res, _) = read_raw(f);
        assert_eq!(tag(&res.unwrap(), "Make").unwrap().val_text, "SONY");
    }

    #[test]
    fn big_endian_raw_is_read() {
        let (res, _) = read_raw(rawf(
            RawKind::Nef,
            &ExifSpec {
                big_endian: true,
                iso: Some(1600),
                ..Default::default()
            },
            15_000_000,
        ));
        assert!(res.unwrap().tags.iter().any(|t| t.val_num == Some(1600.0)));
    }

    /// Writes a little-endian IFD (entries as (tag, type, count, raw 4-byte value field)) into `b` at `at`.
    fn put_ifd(b: &mut [u8], at: usize, es: &[(u16, u16, u32, u32)], next: u32) {
        b[at..at + 2].copy_from_slice(&(es.len() as u16).to_le_bytes());
        for (i, &(tag, typ, count, val)) in es.iter().enumerate() {
            let p = at + 2 + 12 * i;
            b[p..p + 2].copy_from_slice(&tag.to_le_bytes());
            b[p + 2..p + 4].copy_from_slice(&typ.to_le_bytes());
            b[p + 4..p + 8].copy_from_slice(&count.to_le_bytes());
            b[p + 8..p + 12].copy_from_slice(&val.to_le_bytes());
        }
        let p = at + 2 + 12 * es.len();
        b[p..p + 4].copy_from_slice(&next.to_le_bytes());
    }

    fn header(b: &mut [u8], ifd0: u32) {
        b[..4].copy_from_slice(b"II*\0");
        b[4..8].copy_from_slice(&ifd0.to_le_bytes());
    }

    #[test]
    fn large_xmp_far_in_file_is_read_with_its_own_allowance() {
        let mut b = vec![0u8; 1_000_000];
        header(&mut b, 8);
        put_ifd(&mut b, 8, &[(0x0112, 3, 1, 1), (700, 1, 300_000, 600_000)], 0);
        b[600_000..900_000].fill(b' ');
        b[600_000..600_011].copy_from_slice(b"<x:xmpmeta>");
        let len = b.len() as u64;
        let mut r = BoundedReader::new(Cursor::new(b), MAX_META_READ + crate::extract::reader::MAX_XMP_READ);
        let res = read_tiff_file(&mut r, len).unwrap();
        assert_eq!(res.xmp.as_deref().map(str::len), Some(300_000));
        assert!(r.bytes_read() < 300_000 + 64 * 1024, "read {}", r.bytes_read());
    }

    #[test]
    fn junk_secondary_ifd_does_not_fail_the_file() {
        let mut f = rawf(
            RawKind::Nef,
            &ExifSpec {
                thumbnail: Some(tiny_jpeg()),
                iso: Some(200),
                ..Default::default()
            },
            15_000_000,
        );
        let ifd0 = u32::from_le_bytes(f[4..8].try_into().unwrap()) as usize;
        let n0 = u16::from_le_bytes([f[ifd0], f[ifd0 + 1]]) as usize;
        let ifd1 = u32::from_le_bytes(f[ifd0 + 2 + 12 * n0..ifd0 + 6 + 12 * n0].try_into().unwrap()) as usize;
        f[ifd1..ifd1 + 2].copy_from_slice(&0xFFFFu16.to_le_bytes());
        let (res, _) = read_raw(f);
        let res = res.unwrap();
        assert!(tag(&res, "PhotographicSensitivity").is_some());
        assert!(tag(&res, "Make").is_some());
    }

    #[test]
    fn sub_ifd_value_arrays_do_not_evict_the_ifd1_thumbnail() {
        let thumb = tiny_jpeg();
        let mut b = vec![0u8; 1_000_000];
        header(&mut b, 8);
        // IFD0: Orientation, SubIFDs[4] at 200; next = IFD1 at 300
        put_ifd(&mut b, 8, &[(0x0112, 3, 1, 1), (0x014A, 4, 4, 200)], 300);
        for i in 0..4usize {
            let at = 1000 + i * 100;
            b[200 + 4 * i..204 + 4 * i].copy_from_slice(&(at as u32).to_le_bytes());
            // 15000 LONG strip offsets = 60 KB each, out of line
            put_ifd(&mut b, at, &[(0x0111, 4, 15_000, (400_000 + i * 60_000) as u32)], 0);
        }
        put_ifd(
            &mut b,
            300,
            &[
                (0x0103, 3, 1, 6),
                (0x0201, 4, 1, 100_000),
                (0x0202, 4, 1, thumb.len() as u32),
            ],
            0,
        );
        b[100_000..100_000 + thumb.len()].copy_from_slice(&thumb);
        let (res, read) = read_raw(b);
        assert_eq!(res.unwrap().thumb.as_deref(), Some(thumb.as_slice()));
        assert!(read < 64 * 1024, "read {read}");
    }

    #[test]
    fn all_previews_are_listed_and_preview_is_the_largest() {
        let f = deepdive_testkit::raw_file_with_previews(RawKind::Nef, &[(160, 120), (6000, 4000), (640, 424)]);
        let len = f.len() as u64;
        let res = read_tiff_file(&mut Cursor::new(f), len).unwrap();
        let mut sizes: Vec<_> = res.previews.iter().map(|p| p.width.unwrap()).collect();
        sizes.sort_unstable();
        assert_eq!(sizes, [160, 640, 6000]);
        assert_eq!(res.preview.unwrap().width, Some(6000));
    }

    #[test]
    fn preview_prefers_pixel_area_over_length() {
        let p = |w, h, len| PreviewRef {
            offset: 0,
            len,
            width: Some(w),
            height: Some(h),
        };
        assert!(preview_larger(&p(1620, 1080, 100), &p(160, 120, 9999)));
        assert!(!preview_larger(&p(160, 120, 9999), &p(1620, 1080, 100)));
    }

    #[test]
    fn sr2_and_srf_are_images() {
        use crate::model::{FileKind, kind_for_ext};
        let c = crate::config::Config::default();
        assert_eq!(kind_for_ext("srf", &c), Some(FileKind::Image));
        assert_eq!(kind_for_ext("SR2", &c), Some(FileKind::Image));
    }

    #[test]
    fn plain_tiff_with_gps_and_thumb_still_works() {
        let f = tiff_file(
            &ExifSpec {
                thumbnail: Some(tiny_jpeg()),
                gps: Some(deepdive_testkit::GpsSpec {
                    lat: 48.5,
                    lat_ref: 'N',
                    lon: 9.25,
                    lon_ref: 'E',
                    ..Default::default()
                }),
                iso: Some(100),
                ..Default::default()
            },
            1000,
        );
        let (res, _) = read_raw(f);
        let res = res.unwrap();
        assert!(tag(&res, "GPSLatitude").is_some());
        assert_eq!(res.thumb.as_deref(), Some(tiny_jpeg().as_slice()));
    }
}
