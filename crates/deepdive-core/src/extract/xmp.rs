use anyhow::{Result, bail};
use quick_xml::events::{BytesStart, Event};
use quick_xml::name::ResolveResult;
use quick_xml::reader::NsReader;

use super::tiff::truncate_utf8;
use crate::model::{RawTag, TagNs};

const MAX_TEXT: usize = 1024;
const MAX_DEPTH: usize = 64;
const RDF_NS: &str = "http://www.w3.org/1999/02/22-rdf-syntax-ns#";
const XML_NS: &str = "http://www.w3.org/XML/1998/namespace";

/// Well-known namespace URIs mapped to canonical prefixes (real files use varying prefixes).
const KNOWN_NS: &[(&str, &str)] = &[
    ("http://purl.org/dc/elements/1.1/", "dc"),
    ("http://ns.adobe.com/xap/1.0/", "xmp"),
    ("http://ns.adobe.com/photoshop/1.0/", "photoshop"),
    ("http://iptc.org/std/Iptc4xmpCore/1.0/xmlns/", "Iptc4xmpCore"),
    ("http://iptc.org/std/Iptc4xmpExt/2008-02-29/", "Iptc4xmpExt"),
    ("http://ns.adobe.com/lightroom/1.0/", "lr"),
    ("http://ns.adobe.com/exif/1.0/", "exif"),
    ("http://ns.adobe.com/tiff/1.0/", "tiff"),
    ("http://ns.adobe.com/xap/1.0/mm/", "xmpMM"),
    (RDF_NS, "rdf"),
];

#[derive(Default)]
struct Node {
    uri: String,
    local: String,
    key: String,                                  // canonical "prefix:local"
    attrs: Vec<(String, String, String, String)>, // (uri, local, key, value)
    children: Vec<Node>,
    text: String,
}

impl Node {
    fn is_rdf(&self, local: &str) -> bool {
        self.uri == RDF_NS && self.local == local
    }
}

fn canonical_key(uri: &str, fallback_prefix: Option<&str>, local: &str) -> String {
    let prefix = KNOWN_NS
        .iter()
        .find(|(u, _)| *u == uri)
        .map(|(_, p)| *p)
        .or(fallback_prefix)
        .unwrap_or("");
    if prefix.is_empty() {
        local.to_string()
    } else {
        format!("{prefix}:{local}")
    }
}

fn uri_of(r: &ResolveResult<'_>) -> String {
    match r {
        ResolveResult::Bound(ns) => ns.as_ref().to_string(),
        _ => String::new(),
    }
}

fn open_node(reader: &NsReader<&[u8]>, uri: String, e: &BytesStart<'_>) -> Result<Node> {
    let local = e.local_name().as_ref().to_string();
    let prefix = e.name().prefix().map(|p| p.as_ref().to_string());
    let mut node = Node {
        key: canonical_key(&uri, prefix.as_deref(), &local),
        uri,
        local,
        ..Node::default()
    };
    for a in e.attributes() {
        let a = a?;
        if a.key.as_ref() == "xmlns" || a.key.as_ref().starts_with("xmlns:") {
            continue;
        }
        let (ares, alocal) = reader.resolver().resolve_attribute(a.key);
        let auri = uri_of(&ares);
        let alocal = alocal.as_ref().to_string();
        let aprefix = a.key.prefix().map(|p| p.as_ref().to_string());
        let value = a.normalized_value(quick_xml::XmlVersion::Implicit1_0)?.into_owned();
        let key = canonical_key(&auri, aprefix.as_deref(), &alocal);
        node.attrs.push((auri, alocal, key, value));
    }
    Ok(node)
}

fn parse_tree(xml: &str) -> Result<Vec<Node>> {
    let xml = xml.trim_start_matches('\u{feff}');
    let mut reader = NsReader::from_str(xml);
    let mut stack: Vec<Node> = Vec::new();
    let mut roots: Vec<Node> = Vec::new();
    loop {
        let (res, ev) = reader.read_resolved_event()?;
        let uri = uri_of(&res);
        match ev {
            Event::Start(e) => {
                if stack.len() >= MAX_DEPTH {
                    bail!("XMP nesting too deep");
                }
                let n = open_node(&reader, uri, &e)?;
                stack.push(n);
            }
            Event::Empty(e) => {
                let n = open_node(&reader, uri, &e)?;
                match stack.last_mut() {
                    Some(p) => p.children.push(n),
                    None => roots.push(n),
                }
            }
            Event::End(_) => {
                let Some(n) = stack.pop() else {
                    bail!("unbalanced XMP end tag")
                };
                match stack.last_mut() {
                    Some(p) => p.children.push(n),
                    None => roots.push(n),
                }
            }
            Event::Text(t) => {
                if let Some(n) = stack.last_mut() {
                    n.text.push_str(&t.xml10_content());
                }
            }
            Event::CData(t) => {
                if let Some(n) = stack.last_mut() {
                    n.text.push_str(&t.xml10_content());
                }
            }
            Event::GeneralRef(r) => {
                let ch = match r.resolve_char_ref()? {
                    Some(c) => Some(c),
                    None => match &*r {
                        "amp" => Some('&'),
                        "lt" => Some('<'),
                        "gt" => Some('>'),
                        "quot" => Some('"'),
                        "apos" => Some('\''),
                        _ => None,
                    },
                };
                if let (Some(c), Some(n)) = (ch, stack.last_mut()) {
                    n.text.push(c);
                }
            }
            Event::Eof => break,
            _ => {}
        }
    }
    if !stack.is_empty() {
        bail!("unclosed element in XMP");
    }
    Ok(roots)
}

fn push_tag(out: &mut Vec<RawTag>, key: &str, value: &str) {
    let mut s = value.trim().to_string();
    if s.is_empty() {
        return;
    }
    truncate_utf8(&mut s, MAX_TEXT);
    out.push(RawTag {
        ns: TagNs::Xmp,
        key: key.to_string(),
        val_text: s,
        val_num: None,
    });
}

fn is_plain_attr(uri: &str) -> bool {
    uri != RDF_NS && uri != XML_NS
}

/// Emits tags for the property element `node`, whose full key path is `key`.
fn walk_property(node: &Node, key: &str, out: &mut Vec<RawTag>) {
    let container = node
        .children
        .iter()
        .find(|c| c.is_rdf("Bag") || c.is_rdf("Seq") || c.is_rdf("Alt"));
    if let Some(c) = container {
        let mut items: Vec<&Node> = c.children.iter().filter(|i| i.is_rdf("li")).collect();
        if c.is_rdf("Alt") {
            // default language first, so single-valued fields pick it
            items.sort_by_key(|i| {
                !i.attrs
                    .iter()
                    .any(|a| a.0 == XML_NS && a.1 == "lang" && a.3 == "x-default")
            });
        }
        for li in items {
            walk_value(li, key, out);
        }
        return;
    }
    walk_value(node, key, out);
}

/// Value of a property or `rdf:li`: either a struct (fields below it) or plain text.
fn walk_value(node: &Node, key: &str, out: &mut Vec<RawTag>) {
    let mut fields: Vec<&Node> = Vec::new();
    let mut field_attrs: Vec<&(String, String, String, String)> = Vec::new();
    for c in &node.children {
        if c.is_rdf("Description") {
            fields.extend(c.children.iter());
            field_attrs.extend(c.attrs.iter().filter(|a| is_plain_attr(&a.0)));
        } else {
            fields.push(c);
        }
    }
    // rdf:parseType="Resource": the node's own plain attributes are fields too
    field_attrs.extend(node.attrs.iter().filter(|a| is_plain_attr(&a.0)));
    if fields.is_empty() && field_attrs.is_empty() {
        push_tag(out, key, &node.text);
        return;
    }
    for a in field_attrs {
        push_tag(out, &format!("{key}/{}", a.2), &a.3);
    }
    for f in fields {
        walk_property(f, &format!("{key}/{}", f.key), out);
    }
}

fn collect_descriptions<'a>(node: &'a Node, out: &mut Vec<&'a Node>) {
    if node.is_rdf("Description") {
        out.push(node);
    } else {
        for c in &node.children {
            collect_descriptions(c, out);
        }
    }
}

/// Parses an XMP packet into raw tags (`prefix:Name`, structs as `prefix:Struct/prefix:Field`).
/// Array items (`rdf:Bag/Seq/Alt`) become one tag each. Malformed XML is an error.
pub fn parse_xmp(xml: &str) -> Result<Vec<RawTag>> {
    let roots = parse_tree(xml)?;
    let mut descs = Vec::new();
    for r in &roots {
        collect_descriptions(r, &mut descs);
    }
    let mut out = Vec::new();
    for d in descs {
        for a in d.attrs.iter().filter(|a| is_plain_attr(&a.0)) {
            push_tag(&mut out, &a.2, &a.3);
        }
        for c in &d.children {
            walk_property(c, &c.key, &mut out);
        }
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::extract::iptc::{Iim, parse_iim};
    use crate::extract::normalize::apply_iptc_xmp;
    use crate::model::{Extracted, TagNs};
    use deepdive_testkit::{iptc_iim, xmp_packet};

    const EXT: &str = "xmlns:Iptc4xmpExt=\"http://iptc.org/std/Iptc4xmpExt/2008-02-29/\"";

    fn with_desc_attrs(x: String, attrs: &str) -> String {
        x.replace(
            "<rdf:Description rdf:about=\"\"",
            &format!("<rdf:Description rdf:about=\"\" {attrs}"),
        )
    }

    #[test]
    fn xmp_bag_and_alt() {
        let x = xmp_packet(
            r#"<dc:subject><rdf:Bag><rdf:li>Urlaub</rdf:li><rdf:li>Italien</rdf:li></rdf:Bag></dc:subject>
       <dc:description><rdf:Alt><rdf:li xml:lang="x-default">Am Kolosseum</rdf:li></rdf:Alt></dc:description>
       <Iptc4xmpExt:PersonInImage><rdf:Bag><rdf:li>Anna</rdf:li></rdf:Bag></Iptc4xmpExt:PersonInImage>"#,
        );
        let x = with_desc_attrs(x, EXT);
        let tags = parse_xmp(&x).unwrap();
        let mut ex = Extracted::default();
        apply_iptc_xmp(None, &tags, &mut ex);
        assert_eq!(ex.keywords, vec!["Urlaub", "Italien"]);
        assert_eq!(ex.persons, vec!["Anna"]);
        assert_eq!(ex.meta.description.as_deref(), Some("Am Kolosseum"));
        assert!(tags.iter().all(|t| t.ns == TagNs::Xmp));
    }

    #[test]
    fn xmp_attributes_form() {
        let x = with_desc_attrs(xmp_packet(""), "photoshop:City=\"Rom\" xmp:Rating=\"4\"");
        let tags = parse_xmp(&x).unwrap();
        let mut ex = Extracted::default();
        apply_iptc_xmp(None, &tags, &mut ex);
        assert_eq!(ex.meta.city.as_deref(), Some("Rom"));
        assert_eq!(ex.meta.rating, Some(4));
    }

    #[test]
    fn xmp_wins_when_digest_matches_else_iim() {
        let iim = Iim {
            tags: parse_iim(&iptc_iim(&[(2, 90, b"Alt")])),
            digest_matches: Some(true),
        };
        let tags = parse_xmp(&xmp_packet("<photoshop:City>Neu</photoshop:City>")).unwrap();
        let city = |iim: Option<&Iim>| {
            let mut ex = Extracted::default();
            apply_iptc_xmp(iim, &tags, &mut ex);
            ex.meta.city
        };
        assert_eq!(city(Some(&iim)).as_deref(), Some("Neu"));
        let stale = Iim {
            digest_matches: Some(false),
            ..iim.clone()
        };
        assert_eq!(city(Some(&stale)).as_deref(), Some("Alt"));
        let nodigest = Iim {
            digest_matches: None,
            ..iim
        };
        assert_eq!(city(Some(&nodigest)).as_deref(), Some("Neu"));
        assert_eq!(city(None).as_deref(), Some("Neu"));
    }

    #[test]
    fn field_only_in_one_source_is_used_and_iim_fields_map() {
        let iim = Iim {
            tags: parse_iim(&iptc_iim(&[
                (2, 25, b"A"),
                (2, 25, b"B"),
                (2, 80, b"Anna"),
                (2, 10, b"3"),
                (2, 55, b"20200102"),
                (2, 60, b"030405+0100"),
                (2, 20, b"Sport"),
            ])),
            digest_matches: Some(false),
        };
        let x = xmp_packet(
            "<dc:subject><rdf:Bag><rdf:li>B</rdf:li><rdf:li>B</rdf:li></rdf:Bag></dc:subject><photoshop:City>Rom</photoshop:City>",
        );
        let tags = parse_xmp(&x).unwrap();
        let mut ex = Extracted::default();
        apply_iptc_xmp(Some(&iim), &tags, &mut ex);
        assert_eq!(ex.keywords, vec!["A", "B"]);
        assert_eq!(ex.meta.creator.as_deref(), Some("Anna"));
        assert_eq!(ex.meta.urgency, Some(3));
        assert_eq!(ex.meta.iptc_created.as_deref(), Some("2020-01-02T03:04:05"));
        assert_eq!(ex.meta.city.as_deref(), Some("Rom"));
        assert_eq!(ex.categories, vec!["Sport"]);
    }

    #[test]
    fn prefix_is_resolved_by_namespace_uri() {
        let x = "<x:xmpmeta xmlns:x=\"adobe:ns:meta/\"><rdf:RDF xmlns:rdf=\"http://www.w3.org/1999/02/22-rdf-syntax-ns#\">\
<rdf:Description xmlns:p=\"http://ns.adobe.com/photoshop/1.0/\" p:Country=\"Italien\"/></rdf:RDF></x:xmpmeta>";
        let tags = parse_xmp(x).unwrap();
        assert!(
            tags.iter()
                .any(|t| t.key == "photoshop:Country" && t.val_text == "Italien")
        );
    }

    #[test]
    fn struct_and_hierarchical_subject() {
        let x = xmp_packet(
            r#"<Iptc4xmpCore:CreatorContactInfo><rdf:Description><Iptc4xmpCore:CiAdrCity>Bonn</Iptc4xmpCore:CiAdrCity></rdf:Description></Iptc4xmpCore:CreatorContactInfo>
<lr:hierarchicalSubject xmlns:lr="http://ns.adobe.com/lightroom/1.0/"><rdf:Bag><rdf:li>Reise|Italien</rdf:li></rdf:Bag></lr:hierarchicalSubject>"#,
        );
        let tags = parse_xmp(&x).unwrap();
        assert!(
            tags.iter()
                .any(|t| t.key == "Iptc4xmpCore:CreatorContactInfo/Iptc4xmpCore:CiAdrCity" && t.val_text == "Bonn")
        );
        assert!(
            tags.iter()
                .any(|t| t.key == "lr:hierarchicalSubject" && t.val_text == "Reise|Italien")
        );
        let mut ex = Extracted::default();
        apply_iptc_xmp(None, &tags, &mut ex);
        assert!(ex.keywords.is_empty());
    }

    #[test]
    fn entities_and_long_text() {
        let long = "x".repeat(3000);
        let x = xmp_packet(&format!(
            "<photoshop:City>M&amp;M &#xFC;</photoshop:City><photoshop:Source>{long}</photoshop:Source>"
        ));
        let tags = parse_xmp(&x).unwrap();
        assert_eq!(
            tags.iter().find(|t| t.key == "photoshop:City").unwrap().val_text,
            "M&M ü"
        );
        assert_eq!(
            tags.iter()
                .find(|t| t.key == "photoshop:Source")
                .unwrap()
                .val_text
                .len(),
            1024
        );
    }

    #[test]
    fn attribute_entities_are_unescaped() {
        let x = with_desc_attrs(xmp_packet(""), "photoshop:Credit=\"A&amp;B\"");
        let tags = parse_xmp(&x).unwrap();
        assert_eq!(
            tags.iter().find(|t| t.key == "photoshop:Credit").unwrap().val_text,
            "A&B"
        );
    }

    #[test]
    fn malformed_xmp_is_error() {
        assert!(parse_xmp("<x:xmpmeta><rdf:RDF><unclosed").is_err());
        assert!(parse_xmp("<a><b></a>").is_err());
    }
}
