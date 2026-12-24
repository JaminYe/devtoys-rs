//! Headless async image loading and cache coordination module for Markdown preview.
//!
//! Collects and deduplicates image destinations from a parsed [`MarkdownDocument`],
//! prunes unreferenced entries, fences stale worker results with document generations,
//! and caches decoded RGBA pixel buffers with no GUI framework dependency.

use std::collections::{HashMap, HashSet};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::Arc;

use super::helper::{
    load_preview_image_with, Block, ImageFetcher, ImagePreviewError, Inline, MarkdownDocument,
    UreqFetcher,
};

/// Decoded RGBA8 pixel buffer ready for any presentation layer to upload.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DecodedImage {
    pub width: u32,
    pub height: u32,
    pub rgba: Vec<u8>,
}

/// Read-only status of a tracked image destination.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ImageStatus<'a> {
    Loading,
    Ready(&'a DecodedImage),
    Failed(&'a str),
}

/// Summary returned by [`MarkdownImageLoader::poll`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct PollStatus {
    pub changed: bool,
    pub has_pending: bool,
}

trait TaskSpawner: Send + Sync {
    fn spawn(&self, task: Box<dyn FnOnce() + Send>) -> std::io::Result<()>;
}

struct ThreadSpawner;

impl TaskSpawner for ThreadSpawner {
    fn spawn(&self, task: Box<dyn FnOnce() + Send>) -> std::io::Result<()> {
        std::thread::Builder::new()
            .name("devtoys-md-image".into())
            .spawn(task)
            .map(|_| ())
    }
}

enum Entry {
    Loading { generation: u64 },
    Ready(DecodedImage),
    Failed(String),
}

struct LoadOutcome {
    dest: String,
    generation: u64,
    result: Result<DecodedImage, String>,
}

/// Ensures a spawned worker closure always delivers a terminal outcome even if
/// it panics or is dropped before finishing, so entries never hang in `Loading`.
struct WorkerGuard {
    dest: String,
    generation: u64,
    tx: Sender<LoadOutcome>,
    finished: bool,
}

impl WorkerGuard {
    fn new(dest: String, generation: u64, tx: Sender<LoadOutcome>) -> Self {
        Self {
            dest,
            generation,
            tx,
            finished: false,
        }
    }

    fn finish(mut self, result: Result<DecodedImage, String>) {
        self.finished = true;
        let _ = self.tx.send(LoadOutcome {
            dest: std::mem::take(&mut self.dest),
            generation: self.generation,
            result,
        });
    }
}

impl Drop for WorkerGuard {
    fn drop(&mut self) {
        if !self.finished {
            let _ = self.tx.send(LoadOutcome {
                dest: std::mem::take(&mut self.dest),
                generation: self.generation,
                result: Err(ImagePreviewError::Unreadable.to_string()),
            });
        }
    }
}

pub struct MarkdownImageLoader {
    fetcher: Arc<dyn ImageFetcher>,
    spawner: Arc<dyn TaskSpawner>,
    doc_generation: u64,
    entries: HashMap<String, Entry>,
    tx: Sender<LoadOutcome>,
    rx: Receiver<LoadOutcome>,
}

impl Default for MarkdownImageLoader {
    fn default() -> Self {
        Self::new()
    }
}

impl MarkdownImageLoader {
    pub fn new() -> Self {
        Self::with_fetcher(Arc::new(UreqFetcher))
    }

    pub fn with_fetcher(fetcher: Arc<dyn ImageFetcher>) -> Self {
        Self::with_parts(fetcher, Arc::new(ThreadSpawner))
    }

    fn with_parts(fetcher: Arc<dyn ImageFetcher>, spawner: Arc<dyn TaskSpawner>) -> Self {
        let (tx, rx) = mpsc::channel();
        Self {
            fetcher,
            spawner,
            doc_generation: 0,
            entries: HashMap::new(),
            tx,
            rx,
        }
    }

    /// Synchronizes tracked images against `document`:
    /// advances document generation, prunes unreferenced destinations,
    /// deduplicates repeated destinations, and dispatches loads for newly seen ones.
    pub fn sync_document(&mut self, document: &MarkdownDocument) {
        self.doc_generation += 1;
        let generation = self.doc_generation;

        let (ordered, used) = collect_unique_image_dests(document);
        self.entries.retain(|dest, _| used.contains(dest));

        for dest in ordered {
            if self.entries.contains_key(&dest) {
                continue;
            }
            self.entries
                .insert(dest.clone(), Entry::Loading { generation });
            self.spawn_load(dest, generation);
        }
    }

    /// Drains all completed background image results without blocking.
    pub fn poll(&mut self) -> PollStatus {
        let mut changed = false;
        while let Ok(outcome) = self.rx.try_recv() {
            if self.apply_outcome(outcome) {
                changed = true;
            }
        }
        PollStatus {
            changed,
            has_pending: self.has_pending(),
        }
    }

    /// Returns the read-only status for `dest`, if tracked in the current document.
    pub fn status(&self, dest: &str) -> Option<ImageStatus<'_>> {
        self.entries.get(dest).map(|entry| match entry {
            Entry::Loading { .. } => ImageStatus::Loading,
            Entry::Ready(image) => ImageStatus::Ready(image),
            Entry::Failed(err) => ImageStatus::Failed(err.as_str()),
        })
    }

    /// Whether any tracked destination is still loading in the background.
    pub fn has_pending(&self) -> bool {
        self.entries
            .values()
            .any(|entry| matches!(entry, Entry::Loading { .. }))
    }

    fn spawn_load(&mut self, dest: String, generation: u64) {
        let fetcher = Arc::clone(&self.fetcher);
        let guard = WorkerGuard::new(dest.clone(), generation, self.tx.clone());
        let target = dest.clone();
        let spawned = self.spawner.spawn(Box::new(move || {
            let result = load_preview_image_with(&target, Some(&*fetcher))
                .map(|(width, height, rgba)| DecodedImage {
                    width,
                    height,
                    rgba,
                })
                .map_err(|err| err.to_string());
            guard.finish(result);
        }));
        if spawned.is_err() {
            self.entries.insert(
                dest,
                Entry::Failed(ImagePreviewError::Unreadable.to_string()),
            );
        }
    }

    fn apply_outcome(&mut self, outcome: LoadOutcome) -> bool {
        match self.entries.get(&outcome.dest) {
            Some(Entry::Loading { generation }) if *generation == outcome.generation => {
                let next = match outcome.result {
                    Ok(image) => Entry::Ready(image),
                    Err(err) => Entry::Failed(err),
                };
                self.entries.insert(outcome.dest, next);
                true
            }
            _ => false,
        }
    }
}

fn collect_unique_image_dests(document: &MarkdownDocument) -> (Vec<String>, HashSet<String>) {
    let mut ordered = Vec::new();
    let mut seen = HashSet::new();
    collect_block_images(&document.blocks, &mut ordered, &mut seen);
    (ordered, seen)
}

fn collect_block_images(blocks: &[Block], ordered: &mut Vec<String>, seen: &mut HashSet<String>) {
    for block in blocks {
        match block {
            Block::Heading { children, .. } | Block::Paragraph { children } => {
                collect_inline_images(children, ordered, seen);
            }
            Block::List { items, .. } => {
                for item in items {
                    collect_block_images(&item.children, ordered, seen);
                }
            }
            Block::Table { header, rows, .. } => {
                for cell in header.iter().chain(rows.iter().flatten()) {
                    collect_inline_images(cell, ordered, seen);
                }
            }
            Block::BlockQuote { children } | Block::FootnoteDefinition { children, .. } => {
                collect_block_images(children, ordered, seen);
            }
            Block::CodeBlock { .. } | Block::ThematicBreak | Block::Html { .. } => {}
        }
    }
}

fn collect_inline_images(
    inlines: &[Inline],
    ordered: &mut Vec<String>,
    seen: &mut HashSet<String>,
) {
    for inline in inlines {
        match inline {
            Inline::Image { dest, .. } => {
                if seen.insert(dest.clone()) {
                    ordered.push(dest.clone());
                }
            }
            Inline::Strong(children)
            | Inline::Emphasis(children)
            | Inline::Strikethrough(children)
            | Inline::Link { children, .. } => collect_inline_images(children, ordered, seen),
            Inline::Text(_)
            | Inline::Code(_)
            | Inline::SoftBreak
            | Inline::HardBreak
            | Inline::Html(_)
            | Inline::FootnoteReference(_) => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use std::collections::VecDeque;
    use std::sync::Mutex;

    use super::*;
    use crate::markdown_preview::helper::parse_markdown;

    struct ManualSpawner {
        tasks: Mutex<VecDeque<Box<dyn FnOnce() + Send>>>,
    }

    impl ManualSpawner {
        fn new() -> Self {
            Self {
                tasks: Mutex::new(VecDeque::new()),
            }
        }

        fn run_all(&self) -> usize {
            let mut ran = 0;
            while let Some(task) = self.tasks.lock().unwrap().pop_front() {
                task();
                ran += 1;
            }
            ran
        }
    }

    impl TaskSpawner for ManualSpawner {
        fn spawn(&self, task: Box<dyn FnOnce() + Send>) -> std::io::Result<()> {
            self.tasks.lock().unwrap().push_back(task);
            Ok(())
        }
    }

    struct PanicFetcher;

    impl ImageFetcher for PanicFetcher {
        fn fetch(&self, url: &str) -> Result<Vec<u8>, String> {
            panic!("local image must not invoke remote fetcher: {url}");
        }
    }

    fn path_to_file_url(path: &std::path::Path) -> String {
        let mut unix = path.to_string_lossy().replace('\\', "/");
        if !unix.starts_with('/') {
            unix.insert(0, '/');
        }
        format!("file://{unix}")
    }

    #[test]
    fn sync_loads_local_temp_png_path_and_file_url_without_remote_fetcher() {
        let dir = tempfile::Builder::new()
            .prefix("devtoys-md-image-")
            .tempdir()
            .unwrap();
        let path = dir.path().join("sample.png");
        let img = image::RgbaImage::from_pixel(2, 1, image::Rgba([11, 22, 33, 255]));
        img.save(&path).unwrap();

        let local_path = path.to_string_lossy().replace('\\', "/");
        let file_url = path_to_file_url(&path);
        let doc = parse_markdown(&format!("![local]({local_path})\n\n![url]({file_url})"));

        let spawner = Arc::new(ManualSpawner::new());
        let mut loader = MarkdownImageLoader::with_parts(Arc::new(PanicFetcher), spawner.clone());

        loader.sync_document(&doc);
        assert!(loader.has_pending());
        assert_eq!(loader.status(&local_path), Some(ImageStatus::Loading));
        assert_eq!(loader.status(&file_url), Some(ImageStatus::Loading));

        assert_eq!(spawner.run_all(), 2);

        let poll = loader.poll();
        assert_eq!(
            poll,
            PollStatus {
                changed: true,
                has_pending: false,
            }
        );
        assert!(!loader.has_pending());

        let expected = DecodedImage {
            width: 2,
            height: 1,
            rgba: vec![11, 22, 33, 255, 11, 22, 33, 255],
        };
        assert_eq!(
            loader.status(&local_path),
            Some(ImageStatus::Ready(&expected))
        );
        assert_eq!(
            loader.status(&file_url),
            Some(ImageStatus::Ready(&expected))
        );
    }
}
