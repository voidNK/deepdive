//! The hits of the current search, appended page by page, and the pure logic around them (paging, selection
//! movement, number formatting). Nothing here draws or touches the index.

use deepdive_core::query::{Hit, Page};

use crate::engine::Reply;
use crate::fonts;

/// Hits fetched per page.
pub const PAGE_SIZE: u64 = 200;
/// The next page is asked for when the last visible hit is this close to the end of the loaded ones.
pub const PREFETCH: usize = 50;

#[derive(Debug, Default)]
pub struct Results {
    /// Generation of the search these hits belong to (or the newest one asked for).
    pub gen_no: u64,
    /// Number of hits of the whole search.
    pub total: u64,
    pub hits: Vec<Hit>,
    /// A page is on its way.
    pub loading: bool,
    /// The last page failed; the hits already loaded stay.
    pub error: Option<String>,
    /// The first page of some search arrived.
    pub answered: bool,
    /// Some loaded hit has CJK in its name or path (the app then loads a system font).
    pub has_cjk: bool,
    /// Generation of the first page the `hits` start with (later pages must belong to it).
    hits_gen: u64,
}

impl Results {
    /// Forgets every hit (they belong to an index that is gone); the generation counter keeps counting.
    pub fn clear(&mut self) {
        *self = Results {
            gen_no: self.gen_no,
            ..Results::default()
        };
    }

    /// A new search (generation `gen_no`) was sent: the old hits stay until its first page arrives.
    pub fn begin(&mut self, gen_no: u64) {
        self.gen_no = gen_no;
        self.loading = true;
        self.error = None;
    }

    /// Takes a `Reply::Search`; returns whether it changed the results. A page of an older generation, or one that
    /// does not continue the loaded hits, is dropped.
    pub fn apply(&mut self, reply: Reply) -> bool {
        let Reply::Search { r#gen, page, result } = reply else {
            return false;
        };
        if r#gen < self.gen_no {
            return false;
        }
        let first = page.offset == 0;
        let continues = r#gen == self.hits_gen && page.offset == self.hits.len() as u64;
        if !first && !continues {
            return false;
        }
        if first && r#gen == self.hits_gen && !self.hits.is_empty() && !self.loading {
            // The same first page again (nothing was asked for): ignore.
            return false;
        }
        self.gen_no = r#gen;
        self.loading = false;
        match result {
            Ok(p) => {
                self.error = None;
                self.total = p.total;
                if first {
                    self.hits.clear();
                    self.hits_gen = r#gen;
                    self.answered = true;
                }
                self.has_cjk |= p
                    .hits
                    .iter()
                    .any(|h| fonts::contains_cjk(&h.name) || fonts::contains_cjk(&h.rel_path));
                self.hits.extend(p.hits);
            }
            Err(e) => self.error = Some(e),
        }
        true
    }

    /// The next page, when the last visible index is near the end of the loaded hits, hits are missing and no
    /// page is on its way.
    pub fn wants_more(&self, last_visible: usize) -> Option<Page> {
        let loaded = self.hits.len();
        let near_end = last_visible + PREFETCH >= loaded;
        (self.answered && !self.loading && self.error.is_none() && (loaded as u64) < self.total && near_end).then_some(
            Page {
                offset: loaded as u64,
                limit: PAGE_SIZE,
            },
        )
    }

    /// The caller sent the page `wants_more` named.
    pub fn mark_requested(&mut self) {
        self.loading = true;
    }

    pub fn index_of(&self, id: i64) -> Option<usize> {
        self.hits.iter().position(|h| h.id == id)
    }
}

/// Edge length of a grid tile in pixels: smallest and largest.
pub const TILE_MIN: u32 = 96;
pub const TILE_MAX: u32 = 320;

/// The configured tile size kept in range (the config file may hold anything).
pub fn clamp_tile(px: u32) -> u32 {
    px.clamp(TILE_MIN, TILE_MAX)
}

/// Keys that move the selection.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Step {
    Left,
    Right,
    Up,
    Down,
}

/// The index selected after `step`; `cols` is the number of tiles per row (1 in the list). Nothing selected yet:
/// the first hit. Stays in range.
pub fn move_selection(current: Option<usize>, step: Step, cols: usize, len: usize) -> Option<usize> {
    if len == 0 {
        return None;
    }
    let Some(i) = current.filter(|i| *i < len) else {
        return Some(0);
    };
    let cols = cols.max(1);
    Some(match step {
        Step::Left => i.saturating_sub(1),
        Step::Right => (i + 1).min(len - 1),
        Step::Up => i.checked_sub(cols).unwrap_or(i),
        Step::Down if i + cols < len => i + cols,
        Step::Down => i,
    })
}

/// `1234567` -> "1,234,567" with the language's separator.
pub fn group_thousands(n: u64, sep: &str) -> String {
    let digits = n.to_string();
    let mut out = String::with_capacity(digits.len() + digits.len() / 3 * sep.len());
    for (i, c) in digits.chars().enumerate() {
        if i > 0 && (digits.len() - i).is_multiple_of(3) {
            out.push_str(sep);
        }
        out.push(c);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::engine::Reply;
    use deepdive_core::model::FileKind;
    use deepdive_core::query::SearchPage;

    fn hit(id: i64, name: &str) -> Hit {
        Hit {
            id,
            name: name.into(),
            rel_path: format!("a/{name}"),
            root_id: 1,
            kind: FileKind::Image,
            taken_at: None,
            make: None,
            model: None,
            lat: None,
            lon: None,
            has_thumb: false,
            mark: Default::default(),
        }
    }

    fn page(r#gen: u64, offset: u64, ids: std::ops::Range<i64>, total: u64) -> Reply {
        Reply::Search {
            r#gen,
            page: Page {
                offset,
                limit: PAGE_SIZE,
            },
            result: Ok(SearchPage {
                total,
                hits: ids.map(|i| hit(i, &format!("f{i}.jpg"))).collect(),
            }),
        }
    }

    #[test]
    fn results_append_pages_in_order() {
        let mut r = Results::default();
        r.begin(1);
        assert!(r.apply(page(1, 0, 0..200, 450)));
        assert!(r.apply(page(1, 200, 200..400, 450)));
        assert!(r.apply(page(1, 400, 400..450, 450)));
        assert_eq!(r.hits.len(), 450);
        assert_eq!(r.total, 450);
        assert!(r.hits.iter().enumerate().all(|(i, h)| h.id == i as i64));
        assert!(!r.loading && r.answered);
    }

    #[test]
    fn results_drop_stale_gen_and_gaps() {
        let mut r = Results::default();
        r.begin(2);
        assert!(r.apply(page(2, 0, 0..200, 900)));
        assert!(!r.apply(page(1, 200, 200..400, 900)), "older generation");
        assert!(!r.apply(page(2, 400, 400..600, 900)), "gap");
        assert!(
            !r.apply(page(2, 0, 0..200, 900)),
            "a repeated first page changes nothing"
        );
        assert_eq!(r.hits.len(), 200);
        // A new search keeps the old hits until its first page arrives; a late page of the old one is dropped.
        r.begin(3);
        assert_eq!(r.hits.len(), 200);
        assert!(!r.apply(page(2, 200, 200..400, 900)));
        assert!(r.apply(page(3, 0, 1000..1010, 10)));
        assert_eq!(r.hits.len(), 10);
        assert_eq!(r.hits[0].id, 1000);
        // A follow-up page of a search whose first page never arrived is dropped.
        r.begin(4);
        assert!(!r.apply(page(4, 10, 0..5, 20)));
    }

    #[test]
    fn failed_page_keeps_hits_and_shows_error() {
        let mut r = Results::default();
        r.begin(1);
        r.apply(page(1, 0, 0..200, 900));
        r.mark_requested();
        let failed = Reply::Search {
            r#gen: 1,
            page: Page {
                offset: 200,
                limit: PAGE_SIZE,
            },
            result: Err("boom".into()),
        };
        assert!(r.apply(failed));
        assert_eq!(r.hits.len(), 200);
        assert_eq!(r.error.as_deref(), Some("boom"));
        assert!(!r.loading);
        assert!(r.wants_more(199).is_none(), "no retry loop after an error");
    }

    #[test]
    fn wants_more_only_near_end_and_once() {
        let mut r = Results::default();
        r.begin(1);
        assert!(r.wants_more(0).is_none(), "first page on its way");
        r.apply(page(1, 0, 0..200, 450));
        assert!(r.wants_more(100).is_none(), "far from the end");
        assert!(r.wants_more(149).is_none());
        let p = r.wants_more(150).expect("near the end");
        assert_eq!((p.offset, p.limit), (200, PAGE_SIZE));
        r.mark_requested();
        assert!(r.wants_more(199).is_none(), "once while a page is on its way");
        r.apply(page(1, 200, 200..400, 450));
        assert_eq!(r.wants_more(399).map(|p| p.offset), Some(400));
        r.apply(page(1, 400, 400..450, 450));
        assert!(r.wants_more(449).is_none(), "everything loaded");
    }

    #[test]
    fn cjk_names_are_noticed() {
        let mut r = Results::default();
        r.begin(1);
        r.apply(page(1, 0, 0..3, 4));
        assert!(!r.has_cjk);
        let reply = Reply::Search {
            r#gen: 1,
            page: Page {
                offset: 3,
                limit: PAGE_SIZE,
            },
            result: Ok(SearchPage {
                total: 4,
                hits: vec![hit(9, "東京.jpg")],
            }),
        };
        r.apply(reply);
        assert!(r.has_cjk);
    }

    #[test]
    fn selection_moves_and_stays_in_range() {
        use Step::*;
        assert_eq!(move_selection(None, Down, 5, 10), Some(0));
        assert_eq!(move_selection(Some(0), Right, 5, 10), Some(1));
        assert_eq!(move_selection(Some(0), Left, 5, 10), Some(0));
        assert_eq!(move_selection(Some(2), Down, 5, 10), Some(7));
        assert_eq!(move_selection(Some(7), Down, 5, 10), Some(7), "no row below");
        assert_eq!(move_selection(Some(7), Up, 5, 10), Some(2));
        assert_eq!(move_selection(Some(2), Up, 5, 10), Some(2));
        assert_eq!(move_selection(Some(9), Right, 5, 10), Some(9));
        assert_eq!(move_selection(Some(0), Down, 1, 3), Some(1), "list");
        assert_eq!(move_selection(Some(0), Down, 3, 0), None);
    }

    #[test]
    fn tile_size_is_clamped() {
        assert_eq!((clamp_tile(0), clamp_tile(160), clamp_tile(5000)), (96, 160, 320));
    }

    #[test]
    fn thousands_are_grouped_per_language() {
        assert_eq!(group_thousands(0, ","), "0");
        assert_eq!(group_thousands(999, ","), "999");
        assert_eq!(group_thousands(1234, " "), "1 234");
        assert_eq!(group_thousands(1_234_567, "."), "1.234.567");
        assert_eq!(group_thousands(1000, ""), "1000");
    }

    #[test]
    fn thousands_fr_uses_narrow_nbsp() {
        let cat = deepdive_core::i18n::Catalog::load(deepdive_core::i18n::Lang::Fr);
        assert_eq!(cat.tr("num.thousands_sep"), "\u{202f}");
        assert_eq!(group_thousands(12_345, cat.tr("num.thousands_sep")), "12\u{202f}345");
    }
}
