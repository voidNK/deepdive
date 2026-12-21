//! CJK fonts: a bundled subset for the ja/zh UI and a system font for CJK text in results.

use eframe::egui::{self, FontData, FontFamily, FontInsert, FontPriority, InsertFontFamily};

const SUBSET: &[u8] = include_bytes!("../assets/fonts/NotoSansCJK-subset.otf");

const SYSTEM_FONTS: &[&str] = &[
    r"C:\Windows\Fonts\msyh.ttc",
    r"C:\Windows\Fonts\YuGothM.ttc",
    r"C:\Windows\Fonts\meiryo.ttc",
    "/System/Library/Fonts/PingFang.ttc",
    "/System/Library/Fonts/Hiragino Sans GB.ttc",
    "/usr/share/fonts/opentype/noto/NotoSansCJK-Regular.ttc",
    "/usr/share/fonts/noto-cjk/NotoSansCJK-Regular.ttc",
];

fn append_fallback(ctx: &egui::Context, name: &str, data: FontData) {
    let families = [FontFamily::Proportional, FontFamily::Monospace]
        .into_iter()
        .map(|family| InsertFontFamily {
            family,
            priority: FontPriority::Lowest,
        })
        .collect();
    ctx.add_font(FontInsert::new(name, data, families));
}

/// Adds the bundled CJK subset as fallback; call only when the UI language is ja or zh.
pub fn install_ui_cjk(ctx: &egui::Context) {
    append_fallback(ctx, "cjk-subset", FontData::from_static(SUBSET));
}

/// Reads the first available system CJK font (about 20 MB: call from a background thread, never from the UI).
pub fn find_system_cjk() -> Option<Vec<u8>> {
    SYSTEM_FONTS.iter().find_map(|path| std::fs::read(path).ok())
}

/// Appends the font bytes from [`find_system_cjk`] as last fallback (cheap; on the UI thread).
pub fn add_system_cjk(ctx: &egui::Context, bytes: Vec<u8>) {
    append_fallback(ctx, "cjk-system", FontData::from_owned(bytes));
}

/// Whether a text shown in the details column (name, path, metadata, keywords, raw tags) has CJK in it.
pub fn detail_has_cjk(d: &deepdive_core::store::FileDetail) -> bool {
    let m = &d.meta;
    let meta = [
        &m.make,
        &m.model,
        &m.lens,
        &m.video_codec,
        &m.title,
        &m.headline,
        &m.description,
        &m.creator,
        &m.creator_title,
        &m.copyright,
        &m.credit,
        &m.source,
        &m.category,
        &m.instructions,
        &m.job_id,
        &m.sublocation,
        &m.city,
        &m.region,
        &m.country,
        &m.event,
        &m.description_writer,
        &m.usage_terms,
        &m.copyright_owner,
        &m.creator_contact,
        &m.genre,
        &m.scene_codes,
        &m.subject_codes,
        &m.organisations,
        &m.location_shown,
        &m.location_created,
        &m.digital_source_type,
        &m.model_release,
        &m.property_release,
    ];
    [&d.name, &d.rel_path].into_iter().any(|s| contains_cjk(s))
        || meta.into_iter().flatten().any(|s| contains_cjk(s))
        || [&d.keywords, &d.persons, &d.categories]
            .into_iter()
            .flatten()
            .any(|s| contains_cjk(s))
        || d.tags.iter().any(|t| contains_cjk(&t.key) || contains_cjk(&t.val_text))
}

pub fn contains_cjk(s: &str) -> bool {
    s.chars().any(|c| {
        matches!(c as u32,
            0x3040..=0x30FF | 0x3400..=0x4DBF | 0x4E00..=0x9FFF | 0xAC00..=0xD7AF | 0xF900..=0xFAFF | 0xFF00..=0xFFEF)
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use ab_glyph::{Font, FontRef};

    #[test]
    fn contains_cjk_detects_japanese_and_chinese() {
        assert!(contains_cjk("東京"));
        assert!(contains_cjk("ひらがな"));
        assert!(!contains_cjk("Müller"));
    }

    fn detail_with(meta: deepdive_core::model::MediaMeta) -> deepdive_core::store::FileDetail {
        deepdive_core::store::FileDetail {
            id: 1,
            root_id: 1,
            rel_path: "a.jpg".into(),
            name: "a.jpg".into(),
            kind: deepdive_core::model::FileKind::Image,
            size: 1,
            mtime: 0,
            meta,
            keywords: vec![],
            persons: vec![],
            categories: vec![],
            tags: vec![],
            error: None,
            extracted: true,
        }
    }

    #[test]
    fn detail_has_cjk_looks_at_the_new_iptc_fields() {
        use deepdive_core::model::MediaMeta;
        assert!(!detail_has_cjk(&detail_with(MediaMeta::default())));
        let org = MediaMeta {
            organisations: Some("東京".into()),
            ..Default::default()
        };
        assert!(detail_has_cjk(&detail_with(org)));
        let loc = MediaMeta {
            location_shown: Some("上海".into()),
            ..Default::default()
        };
        assert!(detail_has_cjk(&detail_with(loc)));
    }

    #[test]
    fn subset_covers_ja_and_zh_catalogs() {
        let font = FontRef::try_from_slice(SUBSET).expect("subset parses");
        for lang in ["ja", "zh"] {
            let path = format!("{}/../deepdive-core/locales/{lang}.json", env!("CARGO_MANIFEST_DIR"));
            let map: std::collections::BTreeMap<String, String> =
                serde_json::from_str(&std::fs::read_to_string(path).unwrap()).unwrap();
            for (k, v) in map.iter().filter(|(k, _)| !k.starts_with('_')) {
                for ch in v.chars().filter(|c| !c.is_control()) {
                    assert_ne!(font.glyph_id(ch).0, 0, "{lang}: missing {ch:?} in {k}");
                }
            }
        }
        // the language list of the settings shows all native names, in every UI language
        for lang in deepdive_core::i18n::Lang::ALL {
            for ch in lang.native_name().chars().filter(|c| contains_cjk(&c.to_string())) {
                assert_ne!(font.glyph_id(ch).0, 0, "missing {ch:?} of {}", lang.native_name());
            }
        }
    }

    #[test]
    fn narrow_nbsp_is_drawn_without_a_font_glyph() {
        // U+202F (the French thousands separator) is in none of the stock fonts, but egui draws it itself as a narrow
        // blank (epaint `font_face`): no tofu, and no panic under the strict glyph policy of the test harness
        let ctx = egui::Context::default();
        let mut out = ctx.run_ui(Default::default(), |_| {});
        out.textures_delta.clear();
        assert!(ctx.fonts_mut(|f| f.has_glyph(&egui::FontId::proportional(14.0), '\u{202f}')));
    }

    #[test]
    fn install_ui_cjk_adds_fallback() {
        let ctx = egui::Context::default();
        install_ui_cjk(&ctx);
        // adding the system font must work before the first frame and be repeatable
        add_system_cjk(&ctx, SUBSET.to_vec());
        if let Some(bytes) = find_system_cjk() {
            assert!(!bytes.is_empty());
        }
    }
}
