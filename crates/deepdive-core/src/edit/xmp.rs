//! Rewrites an XMP packet: the properties of the changed fields are replaced, every other byte stays.
//!
//! The packet is streamed with quick-xml and copied event by event from the original text. Only three things
//! change: property elements of the changed fields directly below a top-level `rdf:Description` are dropped (with
//! the whitespace before them), attribute-form properties of these fields are cut out of the description start
//! tags, and the new properties (plus missing namespace declarations) go into the first description. The
//! whitespace padding before `<?xpacket end=...?>` is then resized to keep the packet size where possible.

use quick_xml::events::Event;
use quick_xml::name::{PrefixDeclaration, QName, ResolveResult};
use quick_xml::reader::NsReader;

use super::{EditError, ListField, Resolved, TextField};
use crate::extract::xmp::{KNOWN_NS, RDF_NS};

/// Largest XMP packet that fits into one APP1 segment.
pub(crate) const MAX_PACKET: usize = 65502;

const NEW_PACKET: &str = "<?xpacket begin=\"\u{feff}\" id=\"W5M0MpCehiHzreSzNTczkc9d\"?>\n\
<x:xmpmeta xmlns:x=\"adobe:ns:meta/\">\n \
<rdf:RDF xmlns:rdf=\"http://www.w3.org/1999/02/22-rdf-syntax-ns#\">\n  \
<rdf:Description rdf:about=\"\">\n  \
</rdf:Description>\n \
</rdf:RDF>\n\
</x:xmpmeta>\n\
<?xpacket end=\"w\"?>";

#[derive(Clone, Copy, PartialEq, Eq)]
enum Kind {
    Simple,
    /// `rdf:Alt` with one `x-default` item.
    Alt,
    Seq,
    Bag,
}

/// An XMP property: canonical prefix (see `KNOWN_NS`), local name, container type.
#[derive(Clone, Copy, PartialEq, Eq)]
struct Prop {
    prefix: &'static str,
    local: &'static str,
    kind: Kind,
}

const fn prop(prefix: &'static str, local: &'static str, kind: Kind) -> Prop {
    Prop { prefix, local, kind }
}

/// The XMP property of a field: the source `fields_from_xmp` reads it from.
fn text_prop(f: TextField) -> Prop {
    use Kind::*;
    match f {
        TextField::Title => prop("dc", "title", Alt),
        TextField::Headline => prop("photoshop", "Headline", Simple),
        TextField::Description => prop("dc", "description", Alt),
        TextField::DescriptionWriter => prop("photoshop", "CaptionWriter", Simple),
        TextField::Creator => prop("dc", "creator", Seq),
        TextField::CreatorTitle => prop("photoshop", "AuthorsPosition", Simple),
        TextField::Credit => prop("photoshop", "Credit", Simple),
        TextField::Source => prop("photoshop", "Source", Simple),
        TextField::Copyright => prop("dc", "rights", Alt),
        TextField::UsageTerms => prop("xmpRights", "UsageTerms", Alt),
        TextField::Instructions => prop("photoshop", "Instructions", Simple),
        TextField::JobId => prop("photoshop", "TransmissionReference", Simple),
        TextField::Category => prop("photoshop", "Category", Simple),
        TextField::Genre => prop("Iptc4xmpCore", "IntellectualGenre", Simple),
        TextField::Event => prop("Iptc4xmpExt", "Event", Simple),
        TextField::Sublocation => prop("Iptc4xmpCore", "Location", Simple),
        TextField::City => prop("photoshop", "City", Simple),
        TextField::Region => prop("photoshop", "State", Simple),
        TextField::Country => prop("photoshop", "Country", Simple),
        TextField::CountryCode => prop("Iptc4xmpCore", "CountryCode", Simple),
        TextField::DigitalSourceType => prop("Iptc4xmpExt", "DigitalSourceType", Simple),
        TextField::ModelRelease => prop("plus", "ModelReleaseStatus", Simple),
        TextField::PropertyRelease => prop("plus", "PropertyReleaseStatus", Simple),
        TextField::Urgency => prop("photoshop", "Urgency", Simple),
        TextField::IptcCreated => prop("photoshop", "DateCreated", Simple),
    }
}

fn list_prop(f: ListField) -> Prop {
    use Kind::Bag;
    match f {
        ListField::Keywords => prop("dc", "subject", Bag),
        ListField::Persons => prop("Iptc4xmpExt", "PersonInImage", Bag),
        ListField::Categories => prop("photoshop", "SupplementalCategories", Bag),
        ListField::SceneCodes => prop("Iptc4xmpCore", "Scene", Bag),
        ListField::SubjectCodes => prop("Iptc4xmpCore", "SubjectCode", Bag),
        ListField::Organisations => prop("Iptc4xmpExt", "OrganisationInImageName", Bag),
    }
}

fn uri(prefix: &str) -> &'static str {
    KNOWN_NS
        .iter()
        .find(|(_, p)| *p == prefix)
        .map(|(u, _)| *u)
        .expect("every written property has a known namespace")
}

/// The properties to replace with their new values (none = only remove); a later entry for a field wins.
fn changes(r: &Resolved) -> Vec<(Prop, Vec<String>)> {
    let all = r
        .texts
        .iter()
        .map(|(f, v)| (text_prop(*f), v.iter().cloned().collect()))
        .chain(r.lists.iter().map(|(f, v)| (list_prop(*f), v.clone())));
    let mut out: Vec<(Prop, Vec<String>)> = Vec::new();
    for (p, v) in all {
        out.retain(|(q, _)| *q != p);
        out.push((p, v));
    }
    out
}

fn invalid(e: impl std::fmt::Display) -> EditError {
    EditError::Invalid(format!("XMP: {e}"))
}

/// The packet `old` (a new one if `None`) with the properties of the fields in `r` replaced by their values.
/// Errors: `Invalid` for a packet that cannot be parsed, `XmpTooLarge` if the result exceeds [`MAX_PACKET`].
pub(crate) fn rewrite_xmp(old: Option<&str>, r: &Resolved) -> Result<String, EditError> {
    let changes = changes(r);
    let rewritten = match old {
        Some(x) => rewrite(x, &changes)?,
        None => None,
    };
    let out = match rewritten {
        Some(new) => fit_padding(old.unwrap_or_default(), new),
        // no packet, or one without any rdf:Description (it carries no properties): start a new one
        None => rewrite(NEW_PACKET, &changes)?.ok_or_else(|| invalid("no rdf:Description"))?,
    };
    if out.len() > MAX_PACKET {
        return Err(EditError::XmpTooLarge);
    }
    Ok(out)
}

fn is_ws(b: u8) -> bool {
    matches!(b, b' ' | b'\t' | b'\r' | b'\n')
}

/// The whitespace run before the last `<?xpacket end`: (start, end).
fn padding(s: &str) -> Option<(usize, usize)> {
    let end = s.rfind("<?xpacket end")?;
    Some((s[..end].trim_end_matches(|c| is_ws(c as u8)).len(), end))
}

/// Resizes the padding of `new` so the packet keeps the size of `old` where possible (at least one byte of
/// padding stays if there was some) and never exceeds [`MAX_PACKET`] because of the padding.
fn fit_padding(old: &str, new: String) -> String {
    let (Some((os, oe)), Some((ns, ne))) = (padding(old), padding(&new)) else {
        return new;
    };
    if new.len() == old.len() {
        return new;
    }
    let base = new.len() - (ne - ns);
    let min = usize::from(oe > os);
    let want = old.len().saturating_sub(base).max(min);
    let want = want.min(MAX_PACKET.saturating_sub(base).max(min));
    let pad: String = (0..want).map(|i| if i % 100 == 0 { '\n' } else { ' ' }).collect();
    format!("{}{pad}{}", &new[..ns], &new[ne..])
}

/// An attribute in a start tag: byte range (including the whitespace before it) and name.
struct AttrSpan<'a> {
    start: usize,
    end: usize,
    name: &'a str,
}

/// The attributes of the start tag `tag` (`<name a="v" ...>` or `.../>`) and the end of the element name.
fn attr_spans(tag: &str) -> Result<(usize, Vec<AttrSpan<'_>>), EditError> {
    let b = tag.as_bytes();
    let bad = || invalid("malformed start tag");
    let stop = |c: u8| is_ws(c) || c == b'/' || c == b'>';
    let mut i = 1;
    while i < b.len() && !stop(b[i]) {
        i += 1;
    }
    let name_end = i;
    let mut out = Vec::new();
    loop {
        let start = i;
        while i < b.len() && is_ws(b[i]) {
            i += 1;
        }
        if i >= b.len() || b[i] == b'/' || b[i] == b'>' {
            break;
        }
        let name_at = i;
        while i < b.len() && !is_ws(b[i]) && b[i] != b'=' {
            i += 1;
        }
        let name = &tag[name_at..i];
        while i < b.len() && is_ws(b[i]) {
            i += 1;
        }
        if b.get(i) != Some(&b'=') {
            return Err(bad());
        }
        i += 1;
        while i < b.len() && is_ws(b[i]) {
            i += 1;
        }
        let quote = *b.get(i).filter(|q| matches!(q, b'"' | b'\'')).ok_or_else(bad)?;
        let close = tag[i + 1..].find(quote as char).ok_or_else(bad)?;
        i += close + 2;
        out.push(AttrSpan { start, end: i, name });
    }
    Ok((name_end, out))
}

/// Prefixes to use in the first description: one per change, the one of `rdf`, and the declarations to add.
struct Names {
    props: Vec<String>,
    rdf: String,
    decls: String,
}

fn names(reader: &NsReader<&[u8]>, changes: &[(Prop, Vec<String>)]) -> Names {
    let mut bound: Vec<(Option<String>, String)> = reader
        .resolver()
        .bindings()
        .map(|(p, ns)| {
            let p = match p {
                PrefixDeclaration::Named(p) => Some(p.to_string()),
                PrefixDeclaration::Default => None,
            };
            (p, ns.as_ref().to_string())
        })
        .collect();
    let mut decls = String::new();
    let mut prefix_for = |uri: &str, canonical: &str, default_ok: bool| -> String {
        if let Some((p, _)) = bound.iter().find(|(p, u)| u == uri && (p.is_some() || default_ok)) {
            return p.clone().unwrap_or_default();
        }
        let free = |p: &str| !bound.iter().any(|(q, _)| q.as_deref() == Some(p));
        let p = (1..)
            .map(|n| {
                if n == 1 {
                    canonical.to_string()
                } else {
                    format!("{canonical}{n}")
                }
            })
            .find(|p| free(p))
            .expect("some prefix is free");
        decls.push_str(&format!(" xmlns:{p}=\"{uri}\""));
        bound.push((Some(p.clone()), uri.to_string()));
        p
    };
    let rdf = prefix_for(RDF_NS, "rdf", true);
    let props = changes
        .iter()
        .map(|(p, _)| prefix_for(uri(p.prefix), p.prefix, false))
        .collect();
    Names { props, rdf, decls }
}

/// Text content: `&`, `<`, `>` escaped, and CR as a character reference (a raw CR would be read back as LF).
fn escape(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('\r', "&#13;")
}

/// The new property elements for the first description.
fn new_props(changes: &[(Prop, Vec<String>)], names: &Names) -> String {
    let rdf = |local: &str| {
        if names.rdf.is_empty() {
            local.to_string()
        } else {
            format!("{}:{local}", names.rdf)
        }
    };
    let mut out = String::new();
    for ((p, values), prefix) in changes.iter().zip(&names.props) {
        if values.is_empty() {
            continue;
        }
        let name = format!("{prefix}:{}", p.local);
        let (container, lang) = match p.kind {
            Kind::Simple => {
                out.push_str(&format!("\n   <{name}>{}</{name}>", escape(&values[0])));
                continue;
            }
            Kind::Alt => ("Alt", " xml:lang=\"x-default\""),
            Kind::Seq => ("Seq", ""),
            Kind::Bag => ("Bag", ""),
        };
        let values = if p.kind == Kind::Alt { &values[..1] } else { &values[..] };
        out.push_str(&format!("\n   <{name}>\n    <{}>", rdf(container)));
        for v in values {
            out.push_str(&format!("\n     <{li}{lang}>{}</{li}>", escape(v), li = rdf("li")));
        }
        out.push_str(&format!("\n    </{}>\n   </{name}>", rdf(container)));
    }
    out
}

/// The namespace URI of a resolved name (`None` if unbound).
fn bound(res: &ResolveResult<'_>) -> Option<String> {
    match res {
        ResolveResult::Bound(ns) => Some(ns.as_ref().to_string()),
        _ => None,
    }
}

fn is_rdf_description(ns: Option<&str>, local: &str) -> bool {
    ns == Some(RDF_NS) && local == "Description"
}

fn is_changed(changes: &[(Prop, Vec<String>)], ns: Option<&str>, local: &str) -> bool {
    changes
        .iter()
        .any(|(p, _)| p.local == local && Some(uri(p.prefix)) == ns)
}

/// The start tag `raw` of a top-level description without the attribute-form properties of the changes, with
/// `decls` added after the last attribute.
fn description_tag(
    raw: &str,
    reader: &NsReader<&[u8]>,
    changes: &[(Prop, Vec<String>)],
    decls: &str,
) -> Result<String, EditError> {
    let (name_end, spans) = attr_spans(raw)?;
    let mut out = raw[..name_end].to_string();
    for &AttrSpan { start, end, name } in &spans {
        let is_decl = name == "xmlns" || name.starts_with("xmlns:");
        let (res, local) = reader.resolver().resolve_attribute(QName(name));
        if is_decl || !is_changed(changes, bound(&res).as_deref(), local.as_ref()) {
            out.push_str(&raw[start..end]);
        }
    }
    out.push_str(decls);
    out.push_str(&raw[spans.last().map_or(name_end, |s| s.end)..]);
    Ok(out)
}

/// Rewrites `xml`; `None` if it has no top-level `rdf:Description`.
fn rewrite(xml: &str, changes: &[(Prop, Vec<String>)]) -> Result<Option<String>, EditError> {
    let body = xml.trim_start_matches('\u{feff}');
    let mut out = String::with_capacity(xml.len() + 1024);
    out.push_str(&xml[..xml.len() - body.len()]);
    let mut reader = NsReader::from_str(body);
    // open elements before the current event
    let mut depth = 0usize;
    // depth of the children of the open top-level description, and whether it is the first one
    let mut desc: Option<(usize, bool)> = None;
    let mut seen_desc = false;
    // the new properties, until written into the first description
    let mut insert: Option<String> = None;
    // whitespace directly in a description, held back until it is clear whether the next element is dropped
    let mut held: Option<&str> = None;
    // dropping a property element: the depth its end tag returns to
    let mut skip: Option<usize> = None;
    loop {
        let start = reader.buffer_position() as usize;
        let (res, ev) = reader.read_resolved_event().map_err(invalid)?;
        let ns = bound(&res);
        let raw = &body[start..reader.buffer_position() as usize];
        if let Some(d) = skip {
            match ev {
                Event::Start(_) => depth += 1,
                Event::End(_) => {
                    depth -= 1;
                    if depth == d {
                        skip = None;
                    }
                }
                Event::Eof => return Err(invalid("unclosed element")),
                _ => {}
            }
            continue;
        }
        let in_desc = desc.is_some_and(|(d, _)| d == depth);
        match &ev {
            Event::Text(_) if in_desc && raw.bytes().all(is_ws) => {
                out.extend(held.replace(raw));
                continue;
            }
            Event::Start(e) | Event::Empty(e)
                if in_desc && is_changed(changes, ns.as_deref(), e.local_name().as_ref()) =>
            {
                held = None;
                if matches!(ev, Event::Start(_)) {
                    skip = Some(depth);
                    depth += 1;
                }
                continue;
            }
            _ => {}
        }
        if matches!(ev, Event::End(_)) && desc == Some((depth, true)) {
            // end of the first description: the new properties go before the whitespace that indents the end tag
            out.extend(insert.take());
        }
        out.extend(held.take());
        match &ev {
            Event::Start(e) | Event::Empty(e)
                if desc.is_none() && is_rdf_description(ns.as_deref(), e.local_name().as_ref()) =>
            {
                let first = !seen_desc;
                seen_desc = true;
                let decls = if first {
                    let names = names(&reader, changes);
                    insert = Some(new_props(changes, &names));
                    names.decls
                } else {
                    String::new()
                };
                let tag = description_tag(raw, &reader, changes, &decls)?;
                if matches!(ev, Event::Start(_)) {
                    out.push_str(&tag);
                    depth += 1;
                    desc = Some((depth, first));
                } else if let Some(props) = insert.take().filter(|_| first) {
                    // `<rdf:Description .../>` becomes `<rdf:Description ...>props</rdf:Description>`
                    let open = tag.strip_suffix("/>").ok_or_else(|| invalid("malformed empty tag"))?;
                    let name = &tag[1..attr_spans(&tag)?.0];
                    out.push_str(&format!("{}>{props}\n  </{name}>", open.trim_end()));
                } else {
                    out.push_str(&tag);
                }
            }
            Event::Start(_) => {
                out.push_str(raw);
                depth += 1;
            }
            Event::End(_) => {
                if desc.is_some_and(|(d, _)| d == depth) {
                    desc = None;
                }
                out.push_str(raw);
                depth = depth.checked_sub(1).ok_or_else(|| invalid("unbalanced end tag"))?;
            }
            Event::Eof => break,
            _ => out.push_str(raw),
        }
    }
    if depth != 0 {
        return Err(invalid("unclosed element"));
    }
    Ok(seen_desc.then_some(out))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::edit::{ListField, TextField};
    use crate::extract::normalize::apply_iptc_xmp_items;
    use crate::extract::xmp::parse_xmp_items;
    use crate::model::{Extracted, RawTag};
    use deepdive_testkit::xmp_packet;

    fn texts(v: &[(TextField, Option<&str>)]) -> Resolved {
        Resolved {
            texts: v.iter().map(|(f, s)| (*f, s.map(str::to_string))).collect(),
            lists: vec![],
        }
    }

    fn lists(v: &[(ListField, &[&str])]) -> Resolved {
        Resolved {
            texts: vec![],
            lists: v
                .iter()
                .map(|(f, s)| (*f, s.iter().map(|x| x.to_string()).collect()))
                .collect(),
        }
    }

    fn tags(xml: &str) -> Vec<RawTag> {
        parse_xmp_items(xml).unwrap().0
    }

    fn values(xml: &str, key: &str) -> Vec<String> {
        tags(xml)
            .into_iter()
            .filter(|t| t.key == key)
            .map(|t| t.val_text)
            .collect()
    }

    fn extracted(xml: &str) -> Extracted {
        let (t, s) = parse_xmp_items(xml).unwrap();
        let mut ex = Extracted::default();
        apply_iptc_xmp_items(None, &t, &s, &mut ex);
        ex
    }

    const LR_ATTRS: &str = "xmlns:crs=\"http://ns.adobe.com/camera-raw-settings/1.0/\"\n    \
        crs:Version=\"15.0\"\n    crs:Exposure2012=\"+0.35\"\n    crs:Look=\"A &amp; B\"\n    \
        photoshop:City='Alt \"Stadt\"'\n    xmp:Rating=\"3\"";

    const FOREIGN_BODY: &str = "<!-- a comment -->\n<crs:ToneCurvePV2012>\n <rdf:Seq>\n  <rdf:li>0, 0</rdf:li>\n  \
        <rdf:li>255, 255</rdf:li>\n </rdf:Seq>\n</crs:ToneCurvePV2012>\n\
        <foo:Bar xmlns:foo=\"http://example.com/foo/\" foo:attr=\"v\">x &lt; y</foo:Bar>\n\
        <xmpMM:History><rdf:Seq><rdf:li rdf:parseType=\"Resource\"><xmpMM:action>saved</xmpMM:action></rdf:li>\
        </rdf:Seq></xmpMM:History>\n\
        <dc:title><rdf:Alt><rdf:li xml:lang=\"x-default\">Alter Titel</rdf:li><rdf:li xml:lang=\"de\">Alt</rdf:li>\
        </rdf:Alt></dc:title>";

    fn lightroom_packet() -> String {
        xmp_packet(FOREIGN_BODY).replace(
            "<rdf:Description rdf:about=\"\"",
            &format!("<rdf:Description rdf:about=\"\" {LR_ATTRS}"),
        )
    }

    #[test]
    fn foreign_content_survives_byte_for_byte() {
        let old = lightroom_packet();
        let r = texts(&[(TextField::Title, Some("Neuer Titel")), (TextField::City, Some("Rom"))]);
        let new = rewrite_xmp(Some(&old), &r).unwrap();
        for kept in [
            "<?xpacket begin=\"\u{feff}\" id=\"W5M0MpCehiHzreSzNTczkc9d\"?>",
            "xmlns:crs=\"http://ns.adobe.com/camera-raw-settings/1.0/\"\n    crs:Version=\"15.0\"\n    \
             crs:Exposure2012=\"+0.35\"\n    crs:Look=\"A &amp; B\"",
            "xmp:Rating=\"3\"",
            "<!-- a comment -->",
            "<crs:ToneCurvePV2012>\n <rdf:Seq>\n  <rdf:li>0, 0</rdf:li>\n  <rdf:li>255, 255</rdf:li>\n </rdf:Seq>\n\
             </crs:ToneCurvePV2012>",
            "<foo:Bar xmlns:foo=\"http://example.com/foo/\" foo:attr=\"v\">x &lt; y</foo:Bar>",
            "<xmpMM:History><rdf:Seq><rdf:li rdf:parseType=\"Resource\"><xmpMM:action>saved</xmpMM:action>\
             </rdf:li></rdf:Seq></xmpMM:History>",
            "<?xpacket end=\"w\"?>",
        ] {
            assert!(new.contains(kept), "lost {kept:?} in\n{new}");
        }
        // the old title (with all its languages) and the attribute-form city are gone
        assert!(
            !new.contains("Alter Titel") && !new.contains("xml:lang=\"de\""),
            "{new}"
        );
        assert!(!new.contains("photoshop:City='"), "{new}");
        let ex = extracted(&new);
        assert_eq!(ex.meta.title.as_deref(), Some("Neuer Titel"));
        assert_eq!(ex.meta.city.as_deref(), Some("Rom"));
        assert_eq!(ex.meta.rating, Some(3));
        assert_eq!(values(&new, "photoshop:City"), ["Rom"]);
        assert_eq!(values(&new, "dc:title"), ["Neuer Titel"]);
        assert_eq!(values(&new, "crs:Look"), ["A & B"]);
        assert_eq!(values(&new, "foo:Bar/foo:attr"), ["v"]);
    }

    #[test]
    fn attribute_form_property_is_replaced() {
        let old = xmp_packet("").replace(
            "<rdf:Description rdf:about=\"\"",
            "<rdf:Description rdf:about=\"\" photoshop:City=\"X\"",
        );
        let new = rewrite_xmp(Some(&old), &texts(&[(TextField::City, Some("Rom"))])).unwrap();
        assert!(!new.contains("photoshop:City=\"X\""), "{new}");
        assert_eq!(values(&new, "photoshop:City"), ["Rom"]);
    }

    #[test]
    fn properties_are_removed_from_every_description() {
        let old = "<x:xmpmeta xmlns:x=\"adobe:ns:meta/\">\n<rdf:RDF xmlns:rdf=\"http://www.w3.org/1999/02/22-rdf-syntax-ns#\">\n\
            <rdf:Description rdf:about=\"\" xmlns:p=\"http://ns.adobe.com/photoshop/1.0/\" p:City=\"A\"/>\n\
            <rdf:Description rdf:about=\"\" xmlns:dc=\"http://purl.org/dc/elements/1.1/\" \
            xmlns:ps=\"http://ns.adobe.com/photoshop/1.0/\">\n <ps:City>B</ps:City>\n \
            <dc:subject><rdf:Bag><rdf:li>k1</rdf:li></rdf:Bag></dc:subject>\n <ps:Credit>keep</ps:Credit>\n\
            </rdf:Description>\n</rdf:RDF>\n</x:xmpmeta>";
        let mut r = texts(&[(TextField::City, Some("C"))]);
        r.lists.push((ListField::Keywords, vec!["k2".into(), "k3".into()]));
        let new = rewrite_xmp(Some(old), &r).unwrap();
        assert_eq!(values(&new, "photoshop:City"), ["C"]);
        assert_eq!(values(&new, "dc:subject"), ["k2", "k3"]);
        assert_eq!(values(&new, "photoshop:Credit"), ["keep"]);
        // the first description was empty-element form; the existing prefix `p` is reused there
        assert!(new.contains("<p:City>C</p:City>"), "{new}");
        assert!(
            new.contains("\n <ps:Credit>keep</ps:Credit>\n</rdf:Description>"),
            "{new}"
        );
    }

    #[test]
    fn missing_namespaces_are_declared_and_clashing_prefixes_avoided() {
        let old = xmp_packet("<dc:format>image/jpeg</dc:format>").replace(
            "xmlns:dc=\"http://purl.org/dc/elements/1.1/\"",
            "xmlns:dc=\"http://example.com/notdc/\"",
        );
        let mut r = texts(&[
            (TextField::Title, Some("T")),
            (TextField::Event, Some("Fest")),
            (TextField::UsageTerms, Some("Nur Web")),
            (TextField::ModelRelease, Some("MR")),
        ]);
        r.lists.push((ListField::Persons, vec!["Anna".into(), "Ben".into()]));
        r.lists.push((ListField::Organisations, vec!["ACME".into()]));
        let new = rewrite_xmp(Some(&old), &r).unwrap();
        for decl in [
            "xmlns:Iptc4xmpExt=\"http://iptc.org/std/Iptc4xmpExt/2008-02-29/\"",
            "xmlns:xmpRights=\"http://ns.adobe.com/xap/1.0/rights/\"",
            "xmlns:plus=\"http://ns.useplus.org/ldf/xmp/1.0/\"",
        ] {
            assert!(new.contains(decl), "{decl} missing in\n{new}");
        }
        // `dc` is taken by another namespace: dc:title goes under a fresh prefix
        assert!(!new.contains("<dc:title>"), "{new}");
        let ex = extracted(&new);
        assert_eq!(ex.meta.title.as_deref(), Some("T"));
        assert_eq!(ex.meta.event.as_deref(), Some("Fest"));
        assert_eq!(ex.meta.usage_terms.as_deref(), Some("Nur Web"));
        assert_eq!(ex.meta.model_release.as_deref(), Some("MR"));
        assert_eq!(ex.persons, ["Anna", "Ben"]);
        assert_eq!(ex.meta.organisations.as_deref(), Some("ACME"));
        assert!(new.contains("<dc:format>image/jpeg</dc:format>"));
    }

    #[test]
    fn every_field_round_trips() {
        let all_texts: Vec<(TextField, Option<&str>)> = vec![
            (TextField::Title, Some("Titel")),
            (TextField::Headline, Some("Head")),
            (TextField::Description, Some("Desc")),
            (TextField::DescriptionWriter, Some("Eva")),
            (TextField::Creator, Some("Anna A")),
            (TextField::CreatorTitle, Some("Fotografin")),
            (TextField::Credit, Some("Agentur")),
            (TextField::Source, Some("Quelle")),
            (TextField::Copyright, Some("(c) A")),
            (TextField::UsageTerms, Some("Nur Web")),
            (TextField::Instructions, Some("Sperrfrist")),
            (TextField::JobId, Some("J1")),
            (TextField::Category, Some("SPO")),
            (TextField::Genre, Some("Feature")),
            (TextField::Event, Some("Fest")),
            (TextField::Sublocation, Some("Forum")),
            (TextField::City, Some("Rom")),
            (TextField::Region, Some("Latium")),
            (TextField::Country, Some("Italien")),
            (TextField::CountryCode, Some("ITA")),
            (TextField::DigitalSourceType, Some("dst")),
            (TextField::ModelRelease, Some("MR")),
            (TextField::PropertyRelease, Some("PR")),
            (TextField::Urgency, Some("4")),
            (TextField::IptcCreated, Some("2024-05")),
        ];
        let mut r = texts(&all_texts);
        r.lists = lists(&[
            (ListField::Keywords, &["k1", "k2"]),
            (ListField::Persons, &["P"]),
            (ListField::Categories, &["C1", "C2"]),
            (ListField::SceneCodes, &["010100", "011200"]),
            (ListField::SubjectCodes, &["15000000"]),
            (ListField::Organisations, &["ACME", "UN"]),
        ])
        .lists;
        let new = rewrite_xmp(None, &r).unwrap();
        let ex = extracted(&new);
        let m = &ex.meta;
        assert_eq!(
            [
                &m.title,
                &m.headline,
                &m.description,
                &m.description_writer,
                &m.creator,
                &m.creator_title,
                &m.credit,
                &m.source,
                &m.copyright,
                &m.usage_terms,
                &m.instructions,
                &m.job_id,
                &m.category,
                &m.genre,
                &m.event,
                &m.sublocation,
                &m.city,
                &m.region,
                &m.country,
                &m.country_code,
                &m.digital_source_type,
                &m.model_release,
                &m.property_release,
            ]
            .map(|v| v.clone().unwrap_or_default()),
            [
                "Titel",
                "Head",
                "Desc",
                "Eva",
                "Anna A",
                "Fotografin",
                "Agentur",
                "Quelle",
                "(c) A",
                "Nur Web",
                "Sperrfrist",
                "J1",
                "SPO",
                "Feature",
                "Fest",
                "Forum",
                "Rom",
                "Latium",
                "Italien",
                "ITA",
                "dst",
                "MR",
                "PR",
            ]
        );
        assert_eq!(m.urgency, Some(4));
        assert_eq!(m.iptc_created.as_deref(), Some("2024-05"));
        assert_eq!(ex.keywords, ["k1", "k2"]);
        assert_eq!(ex.persons, ["P"]);
        assert_eq!(ex.categories, ["C1", "C2"]);
        assert_eq!(m.scene_codes.as_deref(), Some("010100, 011200"));
        assert_eq!(m.subject_codes.as_deref(), Some("15000000"));
        assert_eq!(m.organisations.as_deref(), Some("ACME, UN"));
        // the container types of the XMP mapping
        assert!(new.contains("<dc:title>\n    <rdf:Alt>\n     <rdf:li xml:lang=\"x-default\">Titel</rdf:li>"));
        assert!(new.contains("<dc:creator>\n    <rdf:Seq>"));
        assert!(new.contains("<dc:subject>\n    <rdf:Bag>"));
        assert!(new.contains("<photoshop:City>Rom</photoshop:City>"));
    }

    #[test]
    fn none_removes_and_empty_list_removes() {
        let old = xmp_packet(
            "<dc:title><rdf:Alt><rdf:li xml:lang=\"x-default\">T</rdf:li></rdf:Alt></dc:title>\n\
             <dc:subject><rdf:Bag><rdf:li>k</rdf:li></rdf:Bag></dc:subject>\n<photoshop:Credit>c</photoshop:Credit>",
        );
        let mut r = texts(&[(TextField::Title, None)]);
        r.lists.push((ListField::Keywords, vec![]));
        let new = rewrite_xmp(Some(&old), &r).unwrap();
        assert!(!new.contains("dc:title") && !new.contains("dc:subject"), "{new}");
        assert_eq!(values(&new, "photoshop:Credit"), ["c"]);
        // the whitespace before a removed property goes with it
        assert!(
            new.contains("xmlns:xmpMM=\"http://ns.adobe.com/xap/1.0/mm/\">\n<photoshop:Credit>"),
            "{new}"
        );
    }

    #[test]
    fn new_packet_when_there_is_none() {
        let new = rewrite_xmp(None, &texts(&[(TextField::City, Some("Rom"))])).unwrap();
        assert!(
            new.starts_with("<?xpacket begin=\"\u{feff}\" id=\"W5M0MpCehiHzreSzNTczkc9d\"?>"),
            "{new}"
        );
        assert!(new.trim_end().ends_with("<?xpacket end=\"w\"?>"), "{new}");
        assert_eq!(values(&new, "photoshop:City"), ["Rom"]);
        // a packet without any rdf:Description carries no properties: replaced by a new one
        let empty = "<x:xmpmeta xmlns:x=\"adobe:ns:meta/\"><rdf:RDF xmlns:rdf=\"http://www.w3.org/1999/02/22-rdf-syntax-ns#\">\
            </rdf:RDF></x:xmpmeta>";
        let new = rewrite_xmp(Some(empty), &texts(&[(TextField::City, Some("Rom"))])).unwrap();
        assert_eq!(values(&new, "photoshop:City"), ["Rom"]);
    }

    #[test]
    fn special_characters_round_trip() {
        let v = "A & B <c> \"d\" 'e'\r\nzwei\tZeilen ü 漢";
        let new = rewrite_xmp(None, &texts(&[(TextField::Description, Some(v))])).unwrap();
        assert_eq!(values(&new, "dc:description"), [v]);
    }

    #[test]
    fn padding_is_recomputed_and_the_size_limited() {
        let pad = format!("{}\n", " ".repeat(2000));
        let old = xmp_packet("<photoshop:City>Alt</photoshop:City>")
            .replace("</x:xmpmeta>\n<?xpacket", &format!("</x:xmpmeta>\n{pad}<?xpacket"));
        let new = rewrite_xmp(Some(&old), &texts(&[(TextField::City, Some("Neue lange Stadt"))])).unwrap();
        assert_eq!(new.len(), old.len(), "padding absorbs the growth");
        assert!(new.ends_with("<?xpacket end=\"w\"?>"));
        assert_eq!(values(&new, "photoshop:City"), ["Neue lange Stadt"]);
        // growth beyond the padding: no padding left, still valid
        let long = "x".repeat(5000);
        let new = rewrite_xmp(Some(&old), &texts(&[(TextField::Description, Some(&long))])).unwrap();
        assert!(new.len() > old.len());
        assert!(
            new.contains("</x:xmpmeta>\n<?xpacket end=\"w\"?>"),
            "{}",
            &new[new.len() - 60..]
        );
        // a packet that cannot fit into one APP1 segment
        let huge = "x".repeat(MAX_PACKET);
        assert_eq!(
            rewrite_xmp(Some(&old), &texts(&[(TextField::Description, Some(&huge))])),
            Err(EditError::XmpTooLarge)
        );
        let near = "x".repeat(MAX_PACKET - 1000);
        let new = rewrite_xmp(Some(&old), &texts(&[(TextField::Description, Some(&near))])).unwrap();
        assert!(new.len() <= MAX_PACKET);
    }

    #[test]
    fn broken_xmp_is_invalid() {
        let r = texts(&[(TextField::City, Some("Rom"))]);
        assert!(matches!(
            rewrite_xmp(Some("<x:xmpmeta><rdf:RDF><unclosed"), &r),
            Err(EditError::Invalid(_))
        ));
    }
}
