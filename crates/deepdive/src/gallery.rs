//! Thumbnail textures for the visible tiles: asks the [`ThumbLoader`] for what is on screen, turns finished images
//! into textures (a few per frame) and keeps them in a byte-bounded LRU cache. The UI only calls [`Gallery::thumb`].

use std::collections::{HashSet, VecDeque};
use std::sync::Arc;

use deepdive_core::model::FileId;
use deepdive_core::query::Hit;
use deepdive_core::store::Store;
use eframe::egui::{self, ColorImage, TextureHandle, TextureOptions};

use crate::engine::thumbs::{FetchThumb, MAX_TEXTURES_PER_FRAME, THUMB_CACHE_BYTES, ThumbCache, ThumbLoader};

/// What a tile shows.
pub enum Thumb {
    Ready(TextureHandle),
    /// Asked for, not there yet: a neutral surface.
    Loading,
    /// The file has no thumbnail: a placeholder symbol.
    Missing,
}

pub struct Gallery {
    loader: Option<ThumbLoader>,
    cache: ThumbCache<TextureHandle>,
    /// Ids the loader answered with "no thumbnail" (it forgets them itself), so they are not asked for again.
    missing: HashSet<FileId>,
    /// Decoded images waiting for a texture (at most `MAX_TEXTURES_PER_FRAME` are made per frame).
    ready: VecDeque<(FileId, ColorImage)>,
    /// Generation of the search the `missing` set belongs to.
    gen_no: u64,
}

impl Default for Gallery {
    fn default() -> Self {
        Gallery::with_budget(THUMB_CACHE_BYTES)
    }
}

impl Gallery {
    pub fn with_budget(bytes: usize) -> Gallery {
        Gallery {
            loader: None,
            cache: ThumbCache::new(bytes),
            missing: HashSet::new(),
            ready: VecDeque::new(),
            gen_no: 0,
        }
    }

    /// The index opened: thumbnails come from its store. `notify` repaints when one is decoded.
    pub fn attach(&mut self, store: Arc<dyn Store>, notify: Arc<dyn Fn() + Send + Sync>) {
        let fetch: FetchThumb = Arc::new(move |id| store.thumbnail(id));
        self.attach_fetch(fetch, notify);
    }

    pub fn attach_fetch(&mut self, fetch: FetchThumb, notify: Arc<dyn Fn() + Send + Sync>) {
        self.loader = Some(ThumbLoader::new(fetch, notify));
        self.cache = ThumbCache::new(THUMB_CACHE_BYTES);
        self.missing.clear();
        self.ready.clear();
    }

    pub fn detach(&mut self) {
        self.loader = None;
    }

    /// Once per frame before drawing: collects finished thumbnails and makes at most `MAX_TEXTURES_PER_FRAME`
    /// textures; asks for another frame while images wait. `gen_no` is the generation of the shown results (a new
    /// search forgets which files had no thumbnail, they may have got one meanwhile).
    pub fn pump(&mut self, ctx: &egui::Context, gen_no: u64) {
        if gen_no != self.gen_no {
            self.gen_no = gen_no;
            self.missing.clear();
        }
        let Some(loader) = &self.loader else { return };
        for (id, image) in loader.poll() {
            match image {
                Some(image) => self.ready.push_back((id, image)),
                None => {
                    self.missing.insert(id);
                }
            }
        }
        for _ in 0..MAX_TEXTURES_PER_FRAME {
            let Some((id, image)) = self.ready.pop_front() else {
                break;
            };
            let texture = ctx.load_texture(format!("thumb-{id}"), image, TextureOptions::LINEAR);
            self.cache.insert(id, texture);
        }
        if !self.ready.is_empty() {
            ctx.request_repaint();
        }
    }

    /// The thumbnail of a visible hit; asks the loader when it is neither cached nor known to be missing.
    pub fn thumb(&mut self, hit: &Hit) -> Thumb {
        if !hit.has_thumb || self.missing.contains(&hit.id) {
            return Thumb::Missing;
        }
        if let Some(texture) = self.cache.get(hit.id) {
            return Thumb::Ready(texture.clone());
        }
        if let Some(loader) = &self.loader {
            if !self.ready.iter().any(|(id, _)| *id == hit.id) {
                loader.request(hit.id);
            }
            return Thumb::Loading;
        }
        Thumb::Missing
    }

    pub fn cached(&self) -> usize {
        self.cache.len()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use deepdive_core::model::{FileKind, Thumb as StoredThumb, ThumbSource};
    use std::time::{Duration, Instant};

    fn hit(id: FileId, has_thumb: bool) -> Hit {
        Hit {
            id,
            name: format!("f{id}.jpg"),
            rel_path: format!("f{id}.jpg"),
            root_id: 1,
            kind: FileKind::Image,
            taken_at: None,
            make: None,
            model: None,
            lat: None,
            lon: None,
            has_thumb,
            mark: Default::default(),
        }
    }

    fn stored() -> StoredThumb {
        let img = image::RgbImage::from_pixel(8, 8, image::Rgb([200, 10, 10]));
        let mut out = std::io::Cursor::new(Vec::new());
        img.write_to(&mut out, image::ImageFormat::Jpeg).unwrap();
        StoredThumb {
            jpeg: out.into_inner(),
            width: 8,
            height: 8,
            source: ThumbSource::Decoded,
        }
    }

    /// A gallery whose files with an id above 1000 have no thumbnail; counts the fetches.
    fn gallery() -> (Gallery, Arc<std::sync::atomic::AtomicUsize>) {
        let fetched = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let counter = fetched.clone();
        let fetch: FetchThumb = Arc::new(move |id| {
            counter.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            Ok((id <= 1000).then(stored))
        });
        let mut g = Gallery::default();
        g.attach_fetch(fetch, Arc::new(|| {}));
        (g, fetched)
    }

    #[test]
    fn makes_at_most_32_textures_per_frame() {
        let ctx = egui::Context::default();
        let (mut g, _) = gallery();
        for id in 1..=40 {
            assert!(matches!(g.thumb(&hit(id, true)), Thumb::Loading));
        }
        let start = Instant::now();
        while g.cached() < 40 {
            let before = g.cached();
            g.pump(&ctx, 1);
            assert!(
                g.cached() - before <= MAX_TEXTURES_PER_FRAME,
                "too many textures in one frame"
            );
            assert!(start.elapsed() < Duration::from_secs(30), "timed out");
            std::thread::sleep(Duration::from_millis(10));
        }
        assert!(matches!(g.thumb(&hit(7, true)), Thumb::Ready(_)));
    }

    #[test]
    fn files_without_thumbnail_are_asked_once() {
        let ctx = egui::Context::default();
        let (mut g, fetched) = gallery();
        assert!(matches!(g.thumb(&hit(2000, true)), Thumb::Loading));
        let start = Instant::now();
        while !matches!(g.thumb(&hit(2000, true)), Thumb::Missing) {
            g.pump(&ctx, 1);
            assert!(start.elapsed() < Duration::from_secs(30), "timed out");
            std::thread::sleep(Duration::from_millis(10));
        }
        for _ in 0..20 {
            g.pump(&ctx, 1);
            assert!(matches!(g.thumb(&hit(2000, true)), Thumb::Missing));
        }
        assert_eq!(fetched.load(std::sync::atomic::Ordering::SeqCst), 1);
        // A hit that says it has no thumbnail is never asked for.
        assert!(matches!(g.thumb(&hit(5, false)), Thumb::Missing));
        assert_eq!(fetched.load(std::sync::atomic::Ordering::SeqCst), 1);
    }
}
