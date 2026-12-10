use super::*;

impl FontCache {
    fn load(&mut self, path: &Path, index: u32) -> Option<Font> {
        let key = (path.to_path_buf(), index);
        if let Some(font) = self.get(&key) {
            return Some(font);
        }
        let bytes = self
            .files
            .get(path)
            .and_then(Weak::upgrade)
            .or_else(|| fs::read(path).ok().map(Arc::new))?;
        let font = parse_font(bytes, index)?;
        self.insert(key, font.clone());
        Some(font)
    }
}

// The project-created fixture contains two simple, different outline glyphs.
fn unique_font_copy() -> PathBuf {
    let path = std::env::temp_dir().join(format!(
        "elio-font-test-{}-{}.ttc",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    let fixture = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("src/terminal_images/tests/fixtures/font-rendering/test.ttc");
    std::fs::copy(fixture, &path).unwrap();
    path
}

#[test]
fn glyph_cache_evicts_incrementally_and_respects_both_limits() {
    let mut cache = GlyphCache::default();
    let metrics = Metrics::default();
    for id in 0..=GLYPH_CACHE_ENTRIES as u16 {
        cache.insert((id, 1), metrics, &[1]);
    }
    assert_eq!(cache.entries.len(), GLYPH_CACHE_ENTRIES);
    assert!(!cache.entries.contains_key(&(0, 1)));
    assert!(cache.entries.contains_key(&(1, 1)));
    cache.insert((500, 1), metrics, &vec![7; GLYPH_CACHE_BYTES]);
    assert_eq!(cache.bytes, GLYPH_CACHE_BYTES);
    assert_eq!(cache.entries.len(), 1);
    cache.insert((501, 1), metrics, &vec![7; GLYPH_CACHE_BYTES + 1]);
    assert_eq!(cache.entries.len(), 1);
}

#[test]
fn font_cache_bounds_retention_and_shares_an_evicted_live_font() {
    let root = std::env::temp_dir().join(format!(
        "elio-font-cache-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    std::fs::create_dir(&root).unwrap();
    let fixture = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("src/terminal_images/tests/fixtures/font-rendering/test.ttc");
    let mut bytes = std::fs::read(fixture).unwrap();
    bytes.resize(2200 * 1024, 0);
    let mut cache = FontCache::default();
    let mut first = None;
    let mut first_path = None;
    for index in 0..(FONT_CACHE_ENTRIES + 2) {
        let path = root.join(format!("{index}.ttc"));
        std::fs::write(&path, &bytes).unwrap();
        let font = cache.load(&path, 0).unwrap();
        if index == 0 {
            first = Some(font);
            first_path = Some(path);
        }
        assert!(cache.retained_bytes(None) <= FONT_CACHE_BYTES);
        assert!(cache.retained.len() <= FONT_CACHE_ENTRIES);
    }
    let first = first.unwrap();
    assert!(
        !cache
            .retained
            .iter()
            .any(|(_, font)| Arc::ptr_eq(&font.0, &first.0))
    );
    let reused = cache.load(&first_path.unwrap(), 0).unwrap();
    assert!(Arc::ptr_eq(&first.0, &reused.0));
    std::fs::remove_dir_all(root).unwrap();
}

#[test]
fn large_font_remains_available_after_the_first_use() {
    let path = unique_font_copy();
    std::fs::OpenOptions::new()
        .write(true)
        .open(&path)
        .unwrap()
        .set_len(32 * 1024 * 1024)
        .unwrap();
    let mut cache = FontCache::default();
    let first = cache.load(&path, 0).unwrap();
    let weak = Arc::downgrade(&first.0);
    drop(first);
    std::fs::remove_file(&path).unwrap();
    let cached = cache
        .load(&path, 0)
        .expect("32 MiB font should remain cached");
    assert!(Arc::ptr_eq(&cached.0, &weak.upgrade().unwrap()));
}

#[test]
fn missing_and_invalid_fonts_do_not_enter_cache() {
    let mut cache = FontCache::default();
    assert!(cache.load(Path::new("/no-such-elio-font"), 0).is_none());
    assert!(cache.fonts.is_empty());
    assert!(cache.retained.is_empty());
}

#[test]
fn concurrent_loads_share_font_and_glyph_results() {
    let path = unique_font_copy();
    let barrier = Arc::new(std::sync::Barrier::new(8));
    let threads: Vec<_> = (0..8)
        .map(|_| {
            let path = path.clone();
            let barrier = Arc::clone(&barrier);
            std::thread::spawn(move || {
                barrier.wait();
                let font = load(&path, 0).unwrap();
                let glyph = font.rasterize('.', 30.0);
                (font, glyph)
            })
        })
        .collect();
    let mut first: Option<(Font, Vec<u8>)> = None;
    for thread in threads {
        let (font, (_, pixels)) = thread.join().unwrap();
        assert!(pixels.iter().any(|&alpha| alpha != 0));
        if let Some((expected, previous)) = &first {
            assert!(Arc::ptr_eq(&expected.0, &font.0));
            assert_eq!(previous, &pixels);
        } else {
            first = Some((font, pixels));
        }
    }
    assert!(load(&path, u32::MAX).is_none());
    std::fs::remove_file(path).unwrap();
}

#[test]
fn unrelated_font_load_does_not_wait_for_a_locked_path() {
    let fixture_dir = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("src/terminal_images/tests/fixtures/font-rendering");
    let slow_path = fixture_dir.join("test.ttc");
    let other_path = unique_font_copy();
    let cleanup_path = other_path.clone();
    let load_lock = font_cache().lock().unwrap().load_lock(&slow_path);
    let load_guard = load_lock.lock().unwrap();
    let (sender, receiver) = std::sync::mpsc::channel();
    let thread = std::thread::spawn(move || {
        sender.send(load(&other_path, 0).is_some()).unwrap();
    });
    let result = receiver.recv_timeout(std::time::Duration::from_secs(2));
    drop(load_guard);
    thread.join().unwrap();
    std::fs::remove_file(cleanup_path).unwrap();
    assert_eq!(result, Ok(true), "unrelated lookup was blocked");
}

#[test]
fn concurrent_collection_faces_share_the_file_data() {
    let source = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("src/terminal_images/tests/fixtures/font-rendering/test.ttc");
    let path = std::env::temp_dir().join(format!(
        "elio-font-collection-{}-{}.ttc",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    std::fs::copy(source, &path).unwrap();
    let barrier = Arc::new(std::sync::Barrier::new(2));
    let threads: Vec<_> = (0..2)
        .map(|index| {
            let path = path.clone();
            let barrier = Arc::clone(&barrier);
            std::thread::spawn(move || {
                barrier.wait();
                load(&path, index).unwrap()
            })
        })
        .collect();
    let mut threads = threads.into_iter();
    let first = threads.next().unwrap().join().unwrap();
    let second = threads.next().unwrap().join().unwrap();
    assert!(!Arc::ptr_eq(&first.0, &second.0));
    assert!(Arc::ptr_eq(&first.0.bytes, &second.0.bytes));
    std::fs::remove_file(path).unwrap();
}

#[test]
fn large_collection_faces_remain_cached_together() {
    let source = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("src/terminal_images/tests/fixtures/font-rendering/test.ttc");
    let path = std::env::temp_dir().join(format!(
        "elio-font-large-collection-{}-{}.ttc",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    std::fs::copy(source, &path).unwrap();
    std::fs::OpenOptions::new()
        .write(true)
        .open(&path)
        .unwrap()
        .set_len(40 * 1024 * 1024)
        .unwrap();
    let mut cache = FontCache::default();
    let first = cache.load(&path, 0).unwrap();
    let second = cache.load(&path, 1).unwrap();
    assert!(Arc::ptr_eq(&first.0.bytes, &second.0.bytes));
    assert_eq!(cache.retained.len(), 2);
    assert!(cache.retained_bytes(None) <= FONT_CACHE_BYTES);
    drop(first);
    drop(second);
    std::fs::remove_file(&path).unwrap();
    assert!(cache.load(&path, 0).is_some());
    assert!(cache.load(&path, 1).is_some());
}

#[test]
fn collection_indices_are_distinct_cache_keys() {
    let path = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("src/terminal_images/tests/fixtures/font-rendering/test.ttc");
    let path = path.as_path();
    let first = load(path, 0).expect("collection first face");
    let second = load(path, 1).expect("collection second face");
    assert!(!Arc::ptr_eq(&first.0, &second.0));
    assert!(Arc::ptr_eq(&first.0.bytes, &second.0.bytes));
    assert!(Arc::ptr_eq(&first.0, &load(path, 0).unwrap().0));
    assert_ne!(first.lookup_glyph_index('.'), 0);
    assert_ne!(second.lookup_glyph_index('.'), 0);
    assert!(first.rasterize('.', 30.0).1.iter().any(|&alpha| alpha != 0));
    assert!(
        second
            .rasterize('.', 30.0)
            .1
            .iter()
            .any(|&alpha| alpha != 0)
    );
    assert_ne!(
        first.rasterize('.', 30.0).0.width,
        second.rasterize('.', 30.0).0.width
    );
}
