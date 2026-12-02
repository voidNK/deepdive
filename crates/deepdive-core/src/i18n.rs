//! Translation catalogs for the 12 supported UI languages.

use std::collections::HashMap;
use std::sync::OnceLock;

/// Supported UI languages.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Lang {
    De,
    En,
    Es,
    Fr,
    Pt,
    It,
    Nl,
    Pl,
    Ru,
    Tr,
    Ja,
    Zh,
}

impl Lang {
    pub const ALL: [Lang; 12] = [
        Lang::De,
        Lang::En,
        Lang::Es,
        Lang::Fr,
        Lang::Pt,
        Lang::It,
        Lang::Nl,
        Lang::Pl,
        Lang::Ru,
        Lang::Tr,
        Lang::Ja,
        Lang::Zh,
    ];

    /// Two-letter language code (`de`, `en`, ...).
    pub fn code(self) -> &'static str {
        match self {
            Lang::De => "de",
            Lang::En => "en",
            Lang::Es => "es",
            Lang::Fr => "fr",
            Lang::Pt => "pt",
            Lang::It => "it",
            Lang::Nl => "nl",
            Lang::Pl => "pl",
            Lang::Ru => "ru",
            Lang::Tr => "tr",
            Lang::Ja => "ja",
            Lang::Zh => "zh",
        }
    }

    /// Name of the language in the language itself.
    pub fn native_name(self) -> &'static str {
        match self {
            Lang::De => "Deutsch",
            Lang::En => "English",
            Lang::Es => "Español",
            Lang::Fr => "Français",
            Lang::Pt => "Português",
            Lang::It => "Italiano",
            Lang::Nl => "Nederlands",
            Lang::Pl => "Polski",
            Lang::Ru => "Русский",
            Lang::Tr => "Türkçe",
            Lang::Ja => "日本語",
            Lang::Zh => "简体中文",
        }
    }

    /// Parses a language code; regions and scripts (`de-AT`, `pt_BR`, `zh-Hans-CN`) are ignored.
    pub fn from_code(code: &str) -> Option<Lang> {
        let primary = code.split(['-', '_']).next()?.to_ascii_lowercase();
        Lang::ALL.into_iter().find(|l| l.code() == primary)
    }

    /// Whether the language needs a CJK font.
    pub fn needs_cjk(self) -> bool {
        matches!(self, Lang::Ja | Lang::Zh)
    }

    fn raw(self) -> &'static str {
        match self {
            Lang::De => include_str!("../locales/de.json"),
            Lang::En => include_str!("../locales/en.json"),
            Lang::Es => include_str!("../locales/es.json"),
            Lang::Fr => include_str!("../locales/fr.json"),
            Lang::Pt => include_str!("../locales/pt.json"),
            Lang::It => include_str!("../locales/it.json"),
            Lang::Nl => include_str!("../locales/nl.json"),
            Lang::Pl => include_str!("../locales/pl.json"),
            Lang::Ru => include_str!("../locales/ru.json"),
            Lang::Tr => include_str!("../locales/tr.json"),
            Lang::Ja => include_str!("../locales/ja.json"),
            Lang::Zh => include_str!("../locales/zh.json"),
        }
    }
}

/// Picks the UI language from a system locale; unknown or missing falls back to English.
pub fn detect(system_locale: Option<&str>) -> Lang {
    system_locale.and_then(Lang::from_code).unwrap_or(Lang::En)
}

type Map = HashMap<String, String>;

static CATALOGS: [OnceLock<Map>; 12] = [const { OnceLock::new() }; 12];

fn parsed(lang: Lang) -> &'static Map {
    let idx = Lang::ALL.iter().position(|l| *l == lang).expect("lang is in ALL");
    CATALOGS[idx].get_or_init(|| {
        serde_json::from_str(lang.raw())
            .unwrap_or_else(|e| panic!("embedded catalog {}.json is invalid: {e}", lang.code()))
    })
}

/// Lookup table for one language with English fallback.
#[derive(Clone, Copy, Debug)]
pub struct Catalog {
    lang: &'static Map,
    en: &'static Map,
}

impl Catalog {
    /// Loads the catalog of `lang` (parsed once per process).
    pub fn load(lang: Lang) -> Catalog {
        Catalog {
            lang: parsed(lang),
            en: parsed(Lang::En),
        }
    }

    /// Text for `key`; falls back to English, then to the key itself.
    pub fn tr<'a>(&'a self, key: &'a str) -> &'a str {
        self.lang
            .get(key)
            .or_else(|| self.en.get(key))
            .map_or(key, String::as_str)
    }

    /// Like [`Catalog::tr`], replacing every `{name}` with the matching argument.
    pub fn trf(&self, key: &str, args: &[(&str, &str)]) -> String {
        let mut text = self.tr(key).to_string();
        for (name, value) in args {
            text = text.replace(&format!("{{{name}}}"), value);
        }
        text
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeSet;

    fn raw(lang: Lang) -> &'static str {
        lang.raw()
    }

    fn parse(lang: Lang) -> serde_json::Value {
        serde_json::from_str(raw(lang)).unwrap_or_else(|e| panic!("{}: {e}", lang.code()))
    }

    fn keys(lang: Lang) -> BTreeSet<String> {
        parse(lang)
            .as_object()
            .unwrap()
            .keys()
            .filter(|k| !k.starts_with('_'))
            .cloned()
            .collect()
    }

    fn placeholders(text: &str) -> BTreeSet<String> {
        let mut out = BTreeSet::new();
        let mut rest = text;
        while let Some(start) = rest.find('{') {
            let after = &rest[start + 1..];
            let Some(end) = after.find('}') else { break };
            let name = &after[..end];
            if !name.is_empty() && name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_') {
                out.insert(name.to_string());
            }
            rest = &after[end + 1..];
        }
        out
    }

    #[test]
    fn catalogs_are_valid_json_objects_of_strings() {
        for lang in Lang::ALL {
            let value = parse(lang);
            let obj = value
                .as_object()
                .unwrap_or_else(|| panic!("{} is not an object", lang.code()));
            for (k, v) in obj {
                assert!(v.is_string(), "{}: {k} is not a string", lang.code());
            }
        }
    }

    #[test]
    fn every_catalog_has_every_key_of_en() {
        let en = keys(Lang::En);
        for lang in Lang::ALL {
            let have = keys(lang);
            let missing: Vec<_> = en.difference(&have).collect();
            let extra: Vec<_> = have.difference(&en).collect();
            assert!(missing.is_empty(), "{} misses {missing:?}", lang.code());
            assert!(extra.is_empty(), "{} has keys not in en: {extra:?}", lang.code());
        }
    }

    #[test]
    fn placeholders_match_en() {
        let en = parse(Lang::En);
        for lang in Lang::ALL {
            let value = parse(lang);
            for (k, v) in en.as_object().unwrap().iter().filter(|(k, _)| !k.starts_with('_')) {
                let theirs = value[k].as_str().unwrap_or_default();
                assert_eq!(
                    placeholders(v.as_str().unwrap()),
                    placeholders(theirs),
                    "{}: placeholders of {k}",
                    lang.code()
                );
            }
        }
    }

    #[test]
    fn machine_translated_marker_only_outside_de_en() {
        for lang in Lang::ALL {
            let marker = parse(lang)
                .get("_machine_translated")
                .and_then(|v| v.as_str().map(str::to_string));
            if matches!(lang, Lang::De | Lang::En) {
                assert_eq!(marker, None, "{}", lang.code());
            } else {
                assert_eq!(marker.as_deref(), Some("true"), "{}", lang.code());
            }
        }
    }

    #[test]
    fn detect_handles_regions_and_fallback() {
        assert_eq!(detect(Some("de-AT")), Lang::De);
        assert_eq!(detect(Some("pt_BR")), Lang::Pt);
        assert_eq!(detect(Some("zh-Hans-CN")), Lang::Zh);
        assert_eq!(detect(Some("xx")), Lang::En);
        assert_eq!(detect(None), Lang::En);
    }

    #[test]
    fn lang_metadata() {
        for lang in Lang::ALL {
            assert_eq!(Lang::from_code(lang.code()), Some(lang));
        }
        assert_eq!(Lang::Ru.native_name(), "Русский");
        assert_eq!(Lang::Zh.native_name(), "简体中文");
        assert!(Lang::Ja.needs_cjk() && Lang::Zh.needs_cjk() && !Lang::De.needs_cjk());
    }

    #[test]
    fn real_catalog_loads() {
        assert_eq!(Catalog::load(Lang::De).tr("common.cancel"), "Abbrechen");
        assert_eq!(Catalog::load(Lang::En).tr("common.cancel"), "Cancel");
    }

    fn map(pairs: &[(&str, &str)]) -> &'static Map {
        Box::leak(Box::new(
            pairs.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect(),
        ))
    }

    #[test]
    fn trf_replaces_placeholders() {
        let en = map(&[("x", "Hello {name}, {name}! {n} items {unknown}")]);
        let c = Catalog { lang: en, en };
        assert_eq!(
            c.trf("x", &[("name", "Ann"), ("n", "3")]),
            "Hello Ann, Ann! 3 items {unknown}"
        );
    }

    #[test]
    fn missing_key_falls_back_to_en_then_key() {
        let en = map(&[("a", "en-a"), ("b", "en-b")]);
        let de = map(&[("a", "de-a")]);
        let c = Catalog { lang: de, en };
        assert_eq!(c.tr("a"), "de-a");
        assert_eq!(c.tr("b"), "en-b");
        assert_eq!(c.tr("nope"), "nope");
        assert_eq!(c.trf("nope", &[]), "nope");
    }
}
