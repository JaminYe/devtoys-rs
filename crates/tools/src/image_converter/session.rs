//! Headless batch image conversion session module.
//!
//! Coordinates input source exclusivity (file paths vs. in-memory clipboard image),
//! target format reconversion, item deletion with synchronized path/preview/report updates,
//! batch directory saving, single-item save-as with report recording, and monotonic
//! preview revisions with no GUI framework or file-dialog dependency.

use std::path::{Path, PathBuf};

use super::execute::{
    convert_memory, convert_paths, output_filename, parse_paths, save_batch, save_one,
    ConversionBatch, SaveReport, SaveStatus, SavedItem,
};
use super::helper::{clipboard_source_name, ImageTargetFormat};

/// Pure-data preview snapshot with a monotonic revision for lazy GPU texture upload.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PreviewSnapshot<'a> {
    pub revision: u64,
    pub source: &'a Path,
    pub format: ImageTargetFormat,
    pub bytes: &'a [u8],
}

/// Read-only projection of an [`ImageConverterSession`] for rendering and testing.
#[derive(Clone, Copy, Debug)]
pub struct ImageConverterSnapshot<'a> {
    pub format: ImageTargetFormat,
    pub path_text: &'a str,
    pub batch: &'a ConversionBatch,
    pub save_report: Option<&'a SaveReport>,
    pub preview: Option<PreviewSnapshot<'a>>,
}

impl<'a> ImageConverterSnapshot<'a> {
    pub fn can_save(&self) -> bool {
        !self.batch.successes.is_empty()
    }

    pub fn save_item_for(&self, source: &Path) -> Option<&'a SavedItem> {
        self.save_report?
            .items
            .iter()
            .find(|item| item.source == source)
    }
}

struct MemoryImage {
    bytes: Vec<u8>,
    mime: Option<String>,
}

pub struct ImageConverterSession {
    format: ImageTargetFormat,
    path_text: String,
    memory: Option<MemoryImage>,
    batch: ConversionBatch,
    save_report: Option<SaveReport>,
    preview_revision: u64,
}

impl Default for ImageConverterSession {
    fn default() -> Self {
        Self::new()
    }
}

impl ImageConverterSession {
    pub fn new() -> Self {
        Self {
            format: ImageTargetFormat::default(),
            path_text: String::new(),
            memory: None,
            batch: ConversionBatch::default(),
            save_report: None,
            preview_revision: 0,
        }
    }

    pub fn snapshot(&self) -> ImageConverterSnapshot<'_> {
        let preview = self.batch.successes.first().map(|item| PreviewSnapshot {
            revision: self.preview_revision,
            source: item.path.as_path(),
            format: self.format,
            bytes: item.bytes.as_slice(),
        });
        ImageConverterSnapshot {
            format: self.format,
            path_text: &self.path_text,
            batch: &self.batch,
            save_report: self.save_report.as_ref(),
            preview,
        }
    }

    pub fn set_target_format(&mut self, format: ImageTargetFormat) {
        if self.format == format {
            return;
        }
        self.format = format;
        self.reconvert();
    }

    pub fn set_path_text(&mut self, text: impl Into<String>) {
        let next = text.into();
        if self.memory.is_none() && self.path_text == next {
            return;
        }
        self.memory = None;
        self.path_text = next;
        self.reconvert();
    }

    pub fn receive_paths_text(&mut self, payload: &str) {
        let paths = parse_paths(payload);
        if paths.is_empty() {
            return;
        }
        self.memory = None;
        self.path_text = paths.join("\n");
        self.reconvert();
    }

    pub fn add_files<I, P>(&mut self, files: I)
    where
        I: IntoIterator<Item = P>,
        P: AsRef<Path>,
    {
        let added: Vec<String> = files
            .into_iter()
            .map(|p| p.as_ref().to_string_lossy().into_owned())
            .filter(|p| !p.trim().is_empty())
            .collect();
        if added.is_empty() {
            return;
        }
        self.memory = None;
        let mut all: Vec<String> = parse_paths(&self.path_text)
            .into_iter()
            .map(str::to_owned)
            .collect();
        all.extend(added);
        self.path_text = all.join("\n");
        self.reconvert();
    }

    pub fn receive_image(&mut self, bytes: &[u8], mime: Option<&str>) {
        if bytes.is_empty() {
            return;
        }
        self.path_text.clear();
        self.memory = Some(MemoryImage {
            bytes: bytes.to_vec(),
            mime: mime.map(str::to_owned),
        });
        self.reconvert();
    }

    fn reconvert(&mut self) {
        let had_preview = !self.batch.successes.is_empty();
        self.save_report = None;
        if let Some(memory) = &self.memory {
            self.batch = convert_memory(
                &memory.bytes,
                self.format,
                clipboard_source_name(memory.mime.as_deref()),
            );
        } else {
            let paths = parse_paths(&self.path_text);
            self.batch = if paths.is_empty() {
                ConversionBatch::default()
            } else {
                convert_paths(&paths, self.format)
            };
        }
        if had_preview || !self.batch.successes.is_empty() {
            self.preview_revision = self.preview_revision.wrapping_add(1);
        }
    }

    pub fn delete_item(&mut self, index: usize) -> bool {
        let Some(target_path) = self.batch.successes.get(index).map(|s| s.path.clone()) else {
            return false;
        };
        let occurrence_rank = self.batch.successes[..index]
            .iter()
            .filter(|s| s.path == target_path)
            .count();

        let removed = self
            .batch
            .remove_success(index)
            .expect("index already checked");

        if self.memory.is_some() {
            self.memory = None;
        } else {
            let mut seen = 0usize;
            self.path_text = parse_paths(&self.path_text)
                .into_iter()
                .filter(|p| {
                    if Path::new(p) == removed.path.as_path() {
                        let drop_this = seen == occurrence_rank;
                        seen += 1;
                        !drop_this
                    } else {
                        true
                    }
                })
                .collect::<Vec<_>>()
                .join("\n");
        }

        if let Some(report) = self.save_report.as_mut() {
            let still_present = self.batch.successes.iter().any(|s| s.path == removed.path);
            if still_present {
                let mut seen = 0usize;
                report.items.retain(|item| {
                    if item.source == removed.path {
                        let drop_this = seen == occurrence_rank;
                        seen += 1;
                        !drop_this
                    } else {
                        true
                    }
                });
            } else {
                report.items.retain(|item| item.source != removed.path);
            }
            if report.items.is_empty() {
                self.save_report = None;
            }
        }

        if index == 0 {
            self.preview_revision = self.preview_revision.wrapping_add(1);
        }
        true
    }

    pub fn suggested_filename(&self, index: usize) -> Option<PathBuf> {
        self.batch
            .successes
            .get(index)
            .map(|item| output_filename(&item.path, self.format))
    }

    pub fn save_batch_to_dir(&mut self, dir: Option<&Path>) -> Option<&SaveReport> {
        let dir = dir?;
        if self.batch.successes.is_empty() {
            return None;
        }
        self.save_report = Some(save_batch(&self.batch.successes, dir, self.format));
        self.save_report.as_ref()
    }

    pub fn save_item_to(&mut self, index: usize, dest: Option<&Path>) -> Option<&SavedItem> {
        let dest = dest?;
        let item = self.batch.successes.get(index)?;
        let source = item.path.clone();
        let (status, message) = match save_one(item, dest) {
            Ok(()) => (SaveStatus::Saved, None),
            Err(err) => (SaveStatus::WriteFailed, Some(err.to_string())),
        };
        Some(self.record_save(SavedItem {
            source,
            dest: dest.to_path_buf(),
            status,
            message,
        }))
    }

    fn record_save(&mut self, item: SavedItem) -> &SavedItem {
        let report = self.save_report.get_or_insert_with(SaveReport::default);
        if let Some(pos) = report.items.iter().position(|i| i.source == item.source) {
            report.items[pos] = item;
            &report.items[pos]
        } else {
            report.items.push(item);
            report.items.last().expect("just pushed SavedItem")
        }
    }
}

#[cfg(test)]
mod tests {
    use std::io::Cursor;
    use std::path::Path;

    use image::{DynamicImage, ImageFormat, Rgba, RgbaImage};
    use tempfile::TempDir;

    use super::*;
    use crate::image_converter::preview_rgba;

    const PIXELS_A: [[u8; 4]; 4] = [
        [255, 0, 0, 255],
        [0, 255, 0, 255],
        [0, 0, 255, 255],
        [255, 255, 0, 255],
    ];

    const PIXELS_B: [[u8; 4]; 4] = [
        [10, 20, 30, 255],
        [40, 50, 60, 255],
        [70, 80, 90, 255],
        [100, 110, 120, 255],
    ];

    fn png_with_pixels(pixels: [[u8; 4]; 4]) -> Vec<u8> {
        let mut img = RgbaImage::new(2, 2);
        img.put_pixel(0, 0, Rgba(pixels[0]));
        img.put_pixel(1, 0, Rgba(pixels[1]));
        img.put_pixel(0, 1, Rgba(pixels[2]));
        img.put_pixel(1, 1, Rgba(pixels[3]));
        let mut buf = Vec::new();
        DynamicImage::ImageRgba8(img)
            .write_to(&mut Cursor::new(&mut buf), ImageFormat::Png)
            .unwrap();
        buf
    }

    fn write_png(dir: &Path, name: &str, pixels: [[u8; 4]; 4]) -> PathBuf {
        let path = dir.join(name);
        std::fs::write(&path, png_with_pixels(pixels)).unwrap();
        path
    }

    fn assert_pixels(bytes: &[u8], expected: [[u8; 4]; 4]) {
        let img = image::load_from_memory(bytes).unwrap().to_rgba8();
        assert_eq!(img.dimensions(), (2, 2));
        assert_eq!(img.get_pixel(0, 0).0, expected[0]);
        assert_eq!(img.get_pixel(1, 0).0, expected[1]);
        assert_eq!(img.get_pixel(0, 1).0, expected[2]);
        assert_eq!(img.get_pixel(1, 1).0, expected[3]);
    }

    #[test]
    fn initial_state_is_empty_and_cannot_save() {
        let session = ImageConverterSession::new();
        let snap = session.snapshot();
        assert_eq!(snap.format, ImageTargetFormat::Png);
        assert!(snap.path_text.is_empty());
        assert_eq!(snap.batch.succeeded(), 0);
        assert_eq!(snap.batch.failed(), 0);
        assert!(snap.save_report.is_none());
        assert!(snap.preview.is_none());
        assert!(!snap.can_save());
    }

    #[test]
    fn switching_between_file_list_and_memory_image_is_mutually_exclusive() {
        let src = TempDir::new().unwrap();
        let a = write_png(src.path(), "a.png", PIXELS_A);
        let b = write_png(src.path(), "b.png", PIXELS_B);

        let mut session = ImageConverterSession::new();

        // 1. Start with quoted multi-line file paths via smart paste
        let quoted_payload = format!("  \"{}\" \r\n\n '{}' \n\"\"", a.display(), b.display());
        session.receive_paths_text(&quoted_payload);
        let rev_files = {
            let snap = session.snapshot();
            assert_eq!(snap.path_text, format!("{}\n{}", a.display(), b.display()));
            assert_eq!(snap.batch.succeeded(), 2);
            assert_eq!(snap.batch.failed(), 0);
            let preview = snap.preview.expect("first file preview");
            assert_eq!(preview.source, a.as_path());
            assert_pixels(preview.bytes, PIXELS_A);
            assert!(preview.revision > 0);
            preview.revision
        };

        // 2. Switch to in-memory clipboard image -> clears path_text and replaces batch
        session.receive_image(&png_with_pixels(PIXELS_B), Some("image/jpeg"));
        let rev_memory = {
            let snap = session.snapshot();
            assert!(snap.path_text.is_empty());
            assert_eq!(snap.batch.succeeded(), 1);
            assert_eq!(snap.batch.failed(), 0);
            let preview = snap.preview.expect("memory preview");
            assert_eq!(preview.source, Path::new("clipboard.jpg"));
            assert_pixels(preview.bytes, PIXELS_B);
            assert!(preview.revision > rev_files);
            preview.revision
        };

        // 3. Empty inputs are no-ops and preserve memory state & revision
        session.receive_image(&[], Some("image/png"));
        session.receive_paths_text("   \n\"\"\n''");
        session.add_files(Vec::<PathBuf>::new());
        {
            let snap = session.snapshot();
            assert!(snap.path_text.is_empty());
            assert_eq!(snap.batch.succeeded(), 1);
            assert_eq!(snap.preview.unwrap().source, Path::new("clipboard.jpg"));
            assert_eq!(snap.preview.unwrap().revision, rev_memory);
        }

        // 4. Switch back to files via add_files -> clears memory source
        session.add_files([&a]);
        let rev_added = {
            let snap = session.snapshot();
            assert_eq!(snap.path_text, a.display().to_string());
            assert_eq!(snap.batch.succeeded(), 1);
            let preview = snap.preview.expect("file preview");
            assert_eq!(preview.source, a.as_path());
            assert_pixels(preview.bytes, PIXELS_A);
            assert!(preview.revision > rev_memory);
            preview.revision
        };

        // 5. Append another file while in file mode
        session.add_files([&b]);
        {
            let snap = session.snapshot();
            assert_eq!(snap.path_text, format!("{}\n{}", a.display(), b.display()));
            assert_eq!(snap.batch.succeeded(), 2);
            assert!(snap.preview.unwrap().revision > rev_added);
        }

        // 6. Switch to memory, then edit path text directly -> clears memory
        session.receive_image(&png_with_pixels(PIXELS_B), Some("image/png"));
        assert_eq!(
            session.snapshot().preview.unwrap().source,
            Path::new("clipboard.png")
        );
        let raw_quoted = format!("\"{}\"", a.display());
        session.set_path_text(raw_quoted.clone());
        let rev_edited = {
            let snap = session.snapshot();
            assert_eq!(snap.path_text, raw_quoted);
            assert_eq!(snap.batch.succeeded(), 1);
            let preview = snap.preview.unwrap();
            assert_eq!(preview.source, a.as_path());
            assert_pixels(preview.bytes, PIXELS_A);
            preview.revision
        };

        // 7. Clearing path text resets to empty; reloading afterward gets a strictly higher revision
        session.set_path_text("");
        {
            let snap = session.snapshot();
            assert!(snap.path_text.is_empty());
            assert_eq!(snap.batch.succeeded(), 0);
            assert!(snap.preview.is_none());
        }
        session.add_files([&a]);
        assert!(session.snapshot().preview.unwrap().revision > rev_edited);
    }

    #[test]
    fn changing_target_format_reconverts_both_memory_and_files_and_bumps_revision() {
        let src = TempDir::new().unwrap();
        let a = write_png(src.path(), "a.png", PIXELS_A);

        let mut session = ImageConverterSession::new();
        session.receive_image(&png_with_pixels(PIXELS_A), Some("image/png"));
        let rev_png = session.snapshot().preview.unwrap().revision;

        // Same format is a no-op
        session.set_target_format(ImageTargetFormat::Png);
        assert_eq!(session.snapshot().preview.unwrap().revision, rev_png);

        // Memory PNG -> BMP
        session.set_target_format(ImageTargetFormat::Bmp);
        let rev_bmp = {
            let snap = session.snapshot();
            assert_eq!(snap.format, ImageTargetFormat::Bmp);
            assert_eq!(snap.batch.succeeded(), 1);
            let preview = snap.preview.unwrap();
            assert_eq!(preview.format, ImageTargetFormat::Bmp);
            assert_eq!(
                image::guess_format(preview.bytes).unwrap(),
                ImageFormat::Bmp
            );
            assert_pixels(preview.bytes, PIXELS_A);
            assert!(preview.revision > rev_png);
            preview.revision
        };

        // Memory BMP -> TGA (no magic number, decoded via preview.format)
        session.set_target_format(ImageTargetFormat::Tga);
        let rev_tga = {
            let snap = session.snapshot();
            let preview = snap.preview.unwrap();
            assert_eq!(preview.format, ImageTargetFormat::Tga);
            assert!(image::guess_format(preview.bytes).is_err());
            let (w, h, rgba) = preview_rgba(preview.bytes, preview.format).unwrap();
            assert_eq!((w, h), (2, 2));
            assert_eq!(&rgba[0..4], &PIXELS_A[0]);
            assert!(preview.revision > rev_bmp);
            preview.revision
        };

        // File path -> JPEG
        session.set_path_text(a.display().to_string());
        session.set_target_format(ImageTargetFormat::Jpeg);
        {
            let snap = session.snapshot();
            assert_eq!(snap.format, ImageTargetFormat::Jpeg);
            let preview = snap.preview.unwrap();
            assert_eq!(preview.format, ImageTargetFormat::Jpeg);
            assert_eq!(
                image::guess_format(preview.bytes).unwrap(),
                ImageFormat::Jpeg
            );
            assert!(preview.revision > rev_tga);
        }
    }

    #[test]
    fn save_batch_to_dir_writes_files_handles_conflicts_and_empty_is_noop() {
        let src = TempDir::new().unwrap();
        let dest = TempDir::new().unwrap();

        let mut session = ImageConverterSession::new();
        assert!(session.save_batch_to_dir(Some(dest.path())).is_none());
        assert!(session.snapshot().save_report.is_none());
        assert!(std::fs::read_dir(dest.path()).unwrap().next().is_none());

        let a = write_png(src.path(), "a.png", PIXELS_A);
        let b = write_png(src.path(), "b.png", PIXELS_B);
        std::fs::write(dest.path().join("b.jpg"), b"keep-existing").unwrap();

        session.set_target_format(ImageTargetFormat::Jpeg);
        session.add_files([&a, &b]);
        let rev_before_save = session.snapshot().preview.unwrap().revision;

        let report = session
            .save_batch_to_dir(Some(dest.path()))
            .expect("batch save report");
        assert_eq!(report.saved(), 1);
        assert_eq!(report.skipped(), 1);
        assert_eq!(report.failed(), 0);

        let snap = session.snapshot();
        assert_eq!(snap.preview.unwrap().revision, rev_before_save);
        assert_eq!(snap.save_item_for(&a).unwrap().status, SaveStatus::Saved);
        assert_eq!(
            snap.save_item_for(&b).unwrap().status,
            SaveStatus::SkippedConflict
        );
        assert_eq!(
            image::guess_format(&std::fs::read(dest.path().join("a.jpg")).unwrap()).unwrap(),
            ImageFormat::Jpeg
        );
        assert_eq!(
            std::fs::read(dest.path().join("b.jpg")).unwrap(),
            b"keep-existing"
        );
    }

    #[test]
    fn save_item_to_records_success_replaces_existing_record_and_reports_write_failure() {
        let src = TempDir::new().unwrap();
        let dest = TempDir::new().unwrap();
        let a = write_png(src.path(), "alpha.png", PIXELS_A);
        let b = write_png(src.path(), "beta.png", PIXELS_B);

        let mut session = ImageConverterSession::new();
        session.set_target_format(ImageTargetFormat::Bmp);
        session.add_files([&a, &b]);

        assert_eq!(
            session.suggested_filename(0),
            Some(PathBuf::from("alpha.bmp"))
        );
        assert_eq!(
            session.suggested_filename(1),
            Some(PathBuf::from("beta.bmp"))
        );
        assert_eq!(session.suggested_filename(2), None);

        // Save item 1 only to a custom path (overwriting an existing file)
        let custom_dest = dest.path().join("picked-beta.bmp");
        std::fs::write(&custom_dest, b"old-data").unwrap();
        let saved = session
            .save_item_to(1, Some(&custom_dest))
            .expect("saved item");
        assert_eq!(saved.source, b);
        assert_eq!(saved.dest, custom_dest);
        assert_eq!(saved.status, SaveStatus::Saved);
        assert!(saved.message.is_none());

        assert_pixels(&std::fs::read(&custom_dest).unwrap(), PIXELS_B);
        assert!(!dest.path().join("alpha.bmp").exists());
        assert!(!dest.path().join("beta.bmp").exists());

        let snap = session.snapshot();
        let report = snap.save_report.expect("save_report populated");
        assert_eq!(report.saved(), 1);
        assert_eq!(report.failed(), 0);
        assert_eq!(snap.save_item_for(&b).unwrap().status, SaveStatus::Saved);
        assert!(snap.save_item_for(&a).is_none());

        // Saving item 1 again to an unwritable path (directory) updates the existing record to WriteFailed
        let unwritable = dest.path().join("missing-parent").join("fail.bmp");
        let failed = session
            .save_item_to(1, Some(&unwritable))
            .expect("failed save record");
        assert_eq!(failed.source, b);
        assert_eq!(failed.dest, unwritable);
        assert_eq!(failed.status, SaveStatus::WriteFailed);
        assert_eq!(failed.message.as_deref(), Some("无法写入文件"));

        let snap = session.snapshot();
        let report = snap.save_report.expect("save_report still present");
        assert_eq!(report.items.len(), 1);
        assert_eq!(report.saved(), 0);
        assert_eq!(report.failed(), 1);
        assert!(!snap.batch.successes[1].bytes.is_empty());

        // Out-of-range save_item_to is a no-op
        assert!(session
            .save_item_to(99, Some(&dest.path().join("nope.bmp")))
            .is_none());
        assert!(!dest.path().join("nope.bmp").exists());
        assert_eq!(session.snapshot().save_report.unwrap().items.len(), 1);
    }

    #[test]
    fn cancelling_batch_or_single_save_writes_nothing_and_does_not_pollute_report() {
        let src = TempDir::new().unwrap();
        let dest = TempDir::new().unwrap();
        let a = write_png(src.path(), "a.png", PIXELS_A);
        let b = write_png(src.path(), "b.png", PIXELS_B);

        let mut session = ImageConverterSession::new();
        session.add_files([&a, &b]);

        // Cancel before any save -> no files written, save_report stays None
        assert!(session.save_batch_to_dir(None).is_none());
        assert!(session.save_item_to(0, None).is_none());
        assert!(session.snapshot().save_report.is_none());
        assert!(std::fs::read_dir(dest.path()).unwrap().next().is_none());

        // Perform one real save, then cancel both batch and single saves -> existing report preserved
        let target_a = dest.path().join("saved-a.png");
        assert_eq!(
            session.save_item_to(0, Some(&target_a)).unwrap().status,
            SaveStatus::Saved
        );
        assert!(session.save_batch_to_dir(None).is_none());
        assert!(session.save_item_to(0, None).is_none());
        assert!(session.save_item_to(1, None).is_none());

        let snap = session.snapshot();
        let report = snap.save_report.expect("previous report preserved");
        assert_eq!(report.items.len(), 1);
        assert_eq!(report.saved(), 1);
        assert_eq!(snap.save_item_for(&a).unwrap().dest, target_a);
        assert_eq!(std::fs::read_dir(dest.path()).unwrap().count(), 1);

        // Changing target format clears the stale save_report
        session.set_target_format(ImageTargetFormat::Webp);
        assert!(session.snapshot().save_report.is_none());
    }

    #[test]
    fn tga_memory_save_reload_roundtrip_and_corrupt_tga_error() {
        let dest = TempDir::new().unwrap();

        let mut session = ImageConverterSession::new();
        session.receive_image(&png_with_pixels(PIXELS_A), Some("image/png"));
        session.set_target_format(ImageTargetFormat::Tga);
        assert_eq!(session.snapshot().batch.succeeded(), 1);

        let report = session
            .save_batch_to_dir(Some(dest.path()))
            .expect("save tga");
        assert_eq!(report.saved(), 1);
        let saved_tga = dest.path().join("clipboard.tga");
        assert!(saved_tga.is_file());

        let mut reload = ImageConverterSession::new();
        reload.receive_paths_text(&saved_tga.display().to_string());
        assert_eq!(reload.snapshot().batch.succeeded(), 1);
        assert_pixels(reload.snapshot().preview.unwrap().bytes, PIXELS_A);

        reload.set_target_format(ImageTargetFormat::Bmp);
        assert_eq!(
            image::guess_format(reload.snapshot().preview.unwrap().bytes).unwrap(),
            ImageFormat::Bmp
        );

        let corrupt_path = dest.path().join("corrupt.tga");
        std::fs::write(&corrupt_path, b"not a targa").unwrap();
        reload.receive_paths_text(&corrupt_path.display().to_string());
        let snap = reload.snapshot();
        assert_eq!(snap.batch.succeeded(), 0);
        assert_eq!(snap.batch.failed(), 1);
        assert!(snap.preview.is_none());
        assert!(snap.batch.failures[0].error.contains("无法解码图像"));
    }

    #[test]
    fn deleting_file_items_syncs_batch_paths_report_preview_and_subsequent_save() {
        let src = TempDir::new().unwrap();
        let dest1 = TempDir::new().unwrap();
        let dest2 = TempDir::new().unwrap();
        let pixels_c = [
            [200, 10, 10, 255],
            [10, 200, 10, 255],
            [10, 10, 200, 255],
            [200, 200, 200, 255],
        ];
        let a = write_png(src.path(), "a.png", PIXELS_A);
        let b = write_png(src.path(), "b.png", PIXELS_B);
        let c = write_png(src.path(), "c.png", pixels_c);

        let mut session = ImageConverterSession::new();
        session.set_path_text(format!(
            "\"{}\"\n{}\n'{}'",
            a.display(),
            b.display(),
            c.display()
        ));
        assert_eq!(session.snapshot().batch.succeeded(), 3);
        assert_eq!(
            session
                .save_batch_to_dir(Some(dest1.path()))
                .unwrap()
                .saved(),
            3
        );
        let rev_initial = session.snapshot().preview.unwrap().revision;

        // 1. Delete middle item (index 1: b) -> preview stays at a, revision unchanged
        assert!(session.delete_item(1));
        {
            let snap = session.snapshot();
            assert_eq!(snap.batch.succeeded(), 2);
            assert_eq!(snap.batch.successes[0].path, a);
            assert_eq!(snap.batch.successes[1].path, c);
            assert_eq!(snap.path_text, format!("{}\n{}", a.display(), c.display()));
            let preview = snap.preview.expect("a remains preview");
            assert_eq!(preview.revision, rev_initial);
            assert_eq!(preview.source, a.as_path());
            let report = snap.save_report.expect("a and c remain in report");
            assert_eq!(report.items.len(), 2);
            assert!(snap.save_item_for(&a).is_some());
            assert!(snap.save_item_for(&b).is_none());
            assert!(snap.save_item_for(&c).is_some());
        }

        // Subsequent batch save only writes remaining a and c
        let report2 = session
            .save_batch_to_dir(Some(dest2.path()))
            .expect("second save");
        assert_eq!(report2.saved(), 2);
        assert!(dest2.path().join("a.png").is_file());
        assert!(!dest2.path().join("b.png").exists());
        assert!(dest2.path().join("c.png").is_file());

        // 2. Delete first item (index 0: a) -> preview promotes to c, revision increments
        assert!(session.delete_item(0));
        let rev_after_first = {
            let snap = session.snapshot();
            assert_eq!(snap.batch.succeeded(), 1);
            assert_eq!(snap.path_text, c.display().to_string());
            let preview = snap.preview.expect("c promoted to preview");
            assert_eq!(preview.source, c.as_path());
            assert_pixels(preview.bytes, pixels_c);
            assert!(preview.revision > rev_initial);
            let report = snap.save_report.expect("c still in report");
            assert_eq!(report.items.len(), 1);
            assert!(snap.save_item_for(&c).is_some());
            preview.revision
        };

        // 3. Delete last remaining item (index 0: c) -> everything cleared cleanly
        assert!(session.delete_item(0));
        {
            let snap = session.snapshot();
            assert!(snap.path_text.is_empty());
            assert_eq!(snap.batch.succeeded(), 0);
            assert!(!snap.can_save());
            assert!(snap.save_report.is_none());
            assert!(snap.preview.is_none());
        }

        // 4. Out-of-range delete returns false; reloading produces a higher revision
        assert!(!session.delete_item(0));
        assert!(!session.delete_item(99));
        session.add_files([&a]);
        assert!(session.snapshot().preview.unwrap().revision > rev_after_first);
    }

    #[test]
    fn deleting_memory_item_clears_memory_source_and_does_not_resurrect_on_reconvert() {
        let dest = TempDir::new().unwrap();
        let mut session = ImageConverterSession::new();
        session.receive_image(&png_with_pixels(PIXELS_A), Some("image/png"));
        assert_eq!(
            session
                .save_batch_to_dir(Some(dest.path()))
                .unwrap()
                .saved(),
            1
        );
        let rev_before = session.snapshot().preview.unwrap().revision;

        assert!(session.delete_item(0));
        {
            let snap = session.snapshot();
            assert!(snap.path_text.is_empty());
            assert_eq!(snap.batch.succeeded(), 0);
            assert!(snap.save_report.is_none());
            assert!(snap.preview.is_none());
        }

        // Changing format after deletion must NOT resurrect the deleted memory image
        session.set_target_format(ImageTargetFormat::Bmp);
        let snap = session.snapshot();
        assert_eq!(snap.batch.succeeded(), 0);
        assert!(snap.preview.is_none());

        // Receiving a new memory image gets a strictly higher revision
        session.receive_image(&png_with_pixels(PIXELS_B), Some("image/png"));
        assert!(session.snapshot().preview.unwrap().revision > rev_before);
    }

    #[test]
    fn deleting_one_duplicate_path_keeps_other_occurrence_for_reconvert() {
        let src = TempDir::new().unwrap();
        let a = write_png(src.path(), "a.png", PIXELS_A);
        let b = write_png(src.path(), "b.png", PIXELS_B);

        let mut session = ImageConverterSession::new();
        session.set_path_text(format!("{}\n{}\n{}", a.display(), a.display(), b.display()));
        assert_eq!(session.snapshot().batch.succeeded(), 3);

        assert!(session.delete_item(0));
        {
            let snap = session.snapshot();
            assert_eq!(snap.batch.succeeded(), 2);
            assert_eq!(snap.path_text, format!("{}\n{}", a.display(), b.display()));
        }

        session.set_target_format(ImageTargetFormat::Bmp);
        assert_eq!(session.snapshot().batch.succeeded(), 2);
    }
}
