//! Shared font data and on-demand glyph rasterization for terminal images.
use std::{
    collections::{HashMap, HashSet, VecDeque},
    fs,
    path::{Path, PathBuf},
    sync::{Arc, Mutex, OnceLock, Weak},
};
use swash::{
    CacheKey, FontRef,
    scale::{Render, ScaleContext, Source},
};

// Limits apply to cache-owned data. Fonts currently in use can outlive eviction.
pub(crate) const FONT_CACHE_BYTES: usize = 64 * 1024 * 1024;
const FONT_CACHE_ENTRIES: usize = 32;
const GLYPH_CACHE_BYTES: usize = 256 * 1024;
const GLYPH_CACHE_ENTRIES: usize = 256;

#[derive(Clone, Copy, Default)]
pub(crate) struct Metrics {
    pub(crate) xmin: i32,
    #[cfg_attr(not(unix), allow(dead_code))]
    pub(crate) ymin: i32,
    pub(crate) width: usize,
    pub(crate) height: usize,
    pub(crate) advance_width: f32,
}

#[derive(Clone)]
pub(crate) struct Font(Arc<FontData>);

struct FontData {
    bytes: Arc<Vec<u8>>,
    offset: u32,
    key: CacheKey,
    characters: HashMap<char, u16>,
    glyphs: Mutex<GlyphCache>,
}

impl FontData {
    fn mapping_size(&self) -> usize {
        self.characters.capacity().saturating_mul(16)
    }

    fn retained_size(&self) -> usize {
        self.bytes.capacity().saturating_add(self.mapping_size())
    }
}

type GlyphKey = (u16, u32);
type CachedGlyph = (Metrics, Arc<[u8]>);

#[derive(Default)]
struct GlyphCache {
    entries: HashMap<GlyphKey, CachedGlyph>,
    order: VecDeque<GlyphKey>,
    bytes: usize,
}

impl GlyphCache {
    fn insert(&mut self, key: GlyphKey, metrics: Metrics, bitmap: &[u8]) {
        if bitmap.len() > GLYPH_CACHE_BYTES || self.entries.contains_key(&key) {
            return;
        }
        while self.entries.len() >= GLYPH_CACHE_ENTRIES
            || self.bytes.saturating_add(bitmap.len()) > GLYPH_CACHE_BYTES
        {
            let Some(oldest) = self.order.pop_front() else {
                break;
            };
            if let Some((_, data)) = self.entries.remove(&oldest) {
                self.bytes -= data.len();
            }
        }
        self.bytes += bitmap.len();
        self.entries.insert(key, (metrics, Arc::from(bitmap)));
        self.order.push_back(key);
    }
}

impl Font {
    fn font_ref(&self) -> FontRef<'_> {
        FontRef {
            data: &self.0.bytes,
            offset: self.0.offset,
            key: self.0.key,
        }
    }

    #[cfg(unix)]
    pub(crate) fn cache_identity_and_size(&self) -> (usize, usize) {
        (
            Arc::as_ptr(&self.0) as usize,
            self.0.retained_size().saturating_add(GLYPH_CACHE_BYTES),
        )
    }

    pub(crate) fn lookup_glyph_index(&self, ch: char) -> u16 {
        self.0.characters.get(&ch).copied().unwrap_or(0)
    }

    #[cfg(unix)]
    pub(crate) fn metrics(&self, ch: char, px: f32) -> Metrics {
        let font = self.font_ref();
        let id = self.lookup_glyph_index(ch);
        Metrics {
            advance_width: font.glyph_metrics(&[]).scale(px).advance_width(id),
            ..Metrics::default()
        }
    }

    pub(crate) fn rasterize(&self, ch: char, px: f32) -> (Metrics, Vec<u8>) {
        if !px.is_finite() || px <= 0.0 {
            return (Metrics::default(), Vec::new());
        }
        let font = self.font_ref();
        let id = self.lookup_glyph_index(ch);
        let key = (id, px.to_bits());
        if let Some((metrics, bitmap)) = self
            .0
            .glyphs
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .entries
            .get(&key)
        {
            return (*metrics, bitmap.to_vec());
        }
        let advance = font.glyph_metrics(&[]).scale(px).advance_width(id);
        let mut context = ScaleContext::new();
        let image = Render::new(&[Source::Outline])
            .render(&mut context.builder(font).size(px).hint(false).build(), id);
        let (metrics, bitmap) = match image {
            Some(image) => (
                Metrics {
                    xmin: image.placement.left,
                    ymin: image.placement.top - image.placement.height as i32,
                    width: image.placement.width as usize,
                    height: image.placement.height as usize,
                    advance_width: advance,
                },
                image.data,
            ),
            None => (
                Metrics {
                    advance_width: advance,
                    ..Metrics::default()
                },
                Vec::new(),
            ),
        };
        self.0
            .glyphs
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(key, metrics, &bitmap);
        (metrics, bitmap)
    }
}

type FontKey = (PathBuf, u32);
#[derive(Default)]
struct FontCache {
    // Weak entries allow evicted fonts still used by a renderer to be shared.
    fonts: HashMap<FontKey, Weak<FontData>>,
    files: HashMap<PathBuf, Weak<Vec<u8>>>,
    loading: HashMap<PathBuf, Weak<Mutex<()>>>,
    retained: VecDeque<(FontKey, Font)>,
}

impl FontCache {
    fn load_lock(&mut self, path: &Path) -> Arc<Mutex<()>> {
        if let Some(lock) = self.loading.get(path).and_then(Weak::upgrade) {
            return lock;
        }
        self.loading.retain(|_, lock| lock.strong_count() != 0);
        let lock = Arc::new(Mutex::new(()));
        self.loading
            .insert(path.to_path_buf(), Arc::downgrade(&lock));
        lock
    }

    fn get(&self, key: &FontKey) -> Option<Font> {
        self.fonts.get(key).and_then(Weak::upgrade).map(Font)
    }

    // Several collection faces may share one allocation of file bytes.
    fn retained_bytes(&self, extra: Option<&Font>) -> usize {
        let mut files = HashSet::new();
        self.retained
            .iter()
            .map(|(_, font)| font)
            .chain(extra)
            .fold(0usize, |total, font| {
                let mut size = font.0.mapping_size();
                if files.insert(Arc::as_ptr(&font.0.bytes)) {
                    size = size.saturating_add(font.0.bytes.capacity());
                }
                total.saturating_add(size)
            })
    }

    fn insert(&mut self, key: FontKey, font: Font) {
        self.fonts.retain(|_, font| font.strong_count() != 0);
        self.files.retain(|_, bytes| bytes.strong_count() != 0);
        self.files
            .insert(key.0.clone(), Arc::downgrade(&font.0.bytes));
        self.fonts.insert(key.clone(), Arc::downgrade(&font.0));
        if font.0.retained_size() > FONT_CACHE_BYTES {
            return;
        }
        while self.retained.len() >= FONT_CACHE_ENTRIES
            || self.retained_bytes(Some(&font)) > FONT_CACHE_BYTES
        {
            if self.retained.pop_front().is_none() {
                break;
            }
        }
        self.retained.push_back((key, font));
    }
}

fn parse_font(bytes: Arc<Vec<u8>>, index: u32) -> Option<Font> {
    let face = ttf_parser::Face::parse(&bytes, index).ok()?;
    let mut characters = HashMap::new();
    if let Some(cmap) = face.tables().cmap {
        for subtable in cmap.subtables {
            subtable.codepoints(|codepoint| {
                if let (Some(ch), Some(glyph)) =
                    (char::from_u32(codepoint), subtable.glyph_index(codepoint))
                    && glyph.0 != 0
                {
                    characters.insert(ch, glyph.0);
                }
            });
        }
    }
    let font_ref = FontRef::from_index(&bytes, index as usize)?;
    let (offset, key) = (font_ref.offset, font_ref.key);
    Some(Font(Arc::new(FontData {
        bytes,
        offset,
        key,
        characters,
        glyphs: Mutex::new(GlyphCache::default()),
    })))
}

fn font_cache() -> &'static Mutex<FontCache> {
    static CACHE: OnceLock<Mutex<FontCache>> = OnceLock::new();
    CACHE.get_or_init(|| Mutex::new(FontCache::default()))
}

pub(crate) fn load(path: &Path, index: u32) -> Option<Font> {
    let cache = font_cache();
    let key = (path.to_path_buf(), index);
    let load_lock = {
        let mut cache = cache.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(font) = cache.get(&key) {
            return Some(font);
        }
        cache.load_lock(path)
    };
    // Loads from the same file share one read, including distinct collection
    // faces. Unrelated paths and warm lookups never wait for the file I/O.
    let _loading = load_lock.lock().unwrap_or_else(|e| e.into_inner());
    let bytes = {
        let cache = cache.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(font) = cache.get(&key) {
            return Some(font);
        }
        cache.files.get(path).and_then(Weak::upgrade)
    };
    let bytes = bytes.or_else(|| fs::read(path).ok().map(Arc::new))?;
    let font = parse_font(bytes, index)?;
    cache
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .insert(key, font.clone());
    Some(font)
}

#[cfg(test)]
#[path = "tests/font_render.rs"]
mod tests;
