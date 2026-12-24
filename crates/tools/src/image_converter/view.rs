use serde::{Deserialize, Serialize};

use crate::options::{PersistedOptions, ToolOptions};
use crate::slot::ToolView;
use crate::ui;

use super::execute::SaveStatus;
use super::helper::{preview_rgba, ImageTargetFormat};
use super::session::{ImageConverterSession, ImageConverterSnapshot, PreviewSnapshot};

/// Settings JSON `format`: `"Bmp"` | `"Jpeg"` | `"Pbm"` | `"Png"` | `"Tga"` | `"Tiff"` | `"Webp"` (PascalCase).
/// Unknown / missing → [`ImageTargetFormat::Png`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
struct ImageConverterOptions {
    format: ImageTargetFormat,
}

impl ToolOptions for ImageConverterOptions {}

struct PreviewTextureCache {
    revision: u64,
    handle: Option<egui::TextureHandle>,
}

enum ItemAction {
    SaveOne(usize),
    Delete(usize),
}

pub struct ImageConverterView {
    options: PersistedOptions<ImageConverterOptions>,
    session: ImageConverterSession,
    preview_tex: Option<PreviewTextureCache>,
}

impl ImageConverterView {
    pub fn new() -> Self {
        Self {
            options: PersistedOptions::new(),
            session: ImageConverterSession::new(),
            preview_tex: None,
        }
    }

    fn pick_files(&mut self) {
        if let Some(files) = rfd::FileDialog::new().pick_files() {
            self.session.add_files(files);
        }
    }

    fn pick_and_save(&mut self) {
        let dir = rfd::FileDialog::new()
            .set_title("选择保存目录")
            .pick_folder();
        self.session.save_batch_to_dir(dir.as_deref());
    }

    fn pick_and_save_one(&mut self, index: usize) {
        let Some(suggested) = self.session.suggested_filename(index) else {
            return;
        };
        let dest = rfd::FileDialog::new()
            .set_title("另存为")
            .set_file_name(suggested.to_string_lossy().as_ref())
            .save_file();
        self.session.save_item_to(index, dest.as_deref());
    }
}

impl ToolView for ImageConverterView {
    fn ui(&mut self, ui: &mut egui::Ui) {
        let mut target_changed = false;
        ui.horizontal_wrapped(|ui| {
            ui.label("目标格式");
            target_changed = self.options.update(|opts| {
                for (label, value) in [
                    ("BMP", ImageTargetFormat::Bmp),
                    ("JPEG", ImageTargetFormat::Jpeg),
                    ("PBM", ImageTargetFormat::Pbm),
                    ("PNG", ImageTargetFormat::Png),
                    ("TGA", ImageTargetFormat::Tga),
                    ("TIFF", ImageTargetFormat::Tiff),
                    ("WEBP", ImageTargetFormat::Webp),
                ] {
                    if ui::toggle(ui, opts.format == value, label).clicked() {
                        opts.format = value;
                    }
                }
            });
        });
        if target_changed {
            self.session.set_target_format(self.options.format);
        }

        let mut pick_files = false;
        let mut save_batch = false;
        ui.horizontal(|ui| {
            if ui.button("选择图片").clicked() {
                pick_files = true;
            }
            let can_save = self.session.snapshot().can_save();
            if ui
                .add_enabled(can_save, egui::Button::new("保存到目录"))
                .clicked()
            {
                save_batch = true;
            }
        });
        if pick_files {
            self.pick_files();
        }
        if save_batch {
            self.pick_and_save();
        }

        let action = {
            let snap = self.session.snapshot();
            show_status(ui, &snap);
            show_items(ui, &snap)
        };
        if let Some(action) = action {
            match action {
                ItemAction::SaveOne(index) => self.pick_and_save_one(index),
                ItemAction::Delete(index) => {
                    self.session.delete_item(index);
                }
            }
        }

        let snap = self.session.snapshot();
        let mut path_text = snap.path_text.to_owned();
        let mut changed = false;
        ui::split_2(
            ui,
            |ui| {
                changed = ui::labeled_code(
                    ui,
                    ui::LABEL_INPUT,
                    "img-path",
                    &mut path_text,
                    "图像文件路径（每行一个）",
                    true,
                );
            },
            |ui| {
                show_preview(ui, snap.preview, &mut self.preview_tex);
            },
        );
        if changed {
            self.session.set_path_text(path_text);
        }
    }

    fn on_data_received(&mut self, payload: &str) {
        self.session.receive_paths_text(payload);
    }

    fn on_image_received(&mut self, bytes: &[u8], mime: Option<&str>) {
        self.session.receive_image(bytes, mime);
    }

    fn take_dirty_options(&mut self) -> Option<serde_json::Value> {
        self.options.take_dirty()
    }

    fn restore_options(&mut self, value: &serde_json::Value) {
        self.options.restore(value);
        self.session.set_target_format(self.options.format);
    }
}

fn show_status(ui: &mut egui::Ui, snap: &ImageConverterSnapshot<'_>) {
    let converted = snap.batch.succeeded();
    let convert_failed = snap.batch.failed();
    if converted == 0 && convert_failed == 0 {
        return;
    }

    let mut parts = vec![format!("已转换 {converted} → {}", snap.format.as_str())];
    if convert_failed > 0 {
        parts.push(format!("转换失败 {convert_failed}"));
    }
    if let Some(report) = snap.save_report {
        parts.push(format!("已保存 {}", report.saved()));
        if report.skipped() > 0 {
            parts.push(format!("跳过 {}", report.skipped()));
        }
        if report.failed() > 0 {
            parts.push(format!("保存失败 {}", report.failed()));
        }
    }
    let line = parts.join("，");
    let has_error = convert_failed > 0 || snap.save_report.is_some_and(|r| r.failed() > 0);
    if has_error {
        ui.colored_label(ui::danger(ui), line);
    } else {
        ui.colored_label(ui::success(ui), line);
    }
}

fn show_items(ui: &mut egui::Ui, snap: &ImageConverterSnapshot<'_>) -> Option<ItemAction> {
    let mut action = None;
    for (i, success) in snap.batch.successes.iter().enumerate() {
        ui.horizontal_wrapped(|ui| {
            ui.label(success.path.display().to_string());
            ui.colored_label(ui::success(ui), "转换成功");
            if ui.button("另存为").clicked() {
                action = Some(ItemAction::SaveOne(i));
            }
            if ui.button("删除").clicked() {
                action = Some(ItemAction::Delete(i));
            }
            if let Some(item) = snap.save_item_for(&success.path) {
                match item.status {
                    SaveStatus::Saved => {
                        let dest = item
                            .dest
                            .file_name()
                            .map(|n| n.to_string_lossy().into_owned())
                            .unwrap_or_else(|| item.dest.display().to_string());
                        ui.colored_label(ui::success(ui), format!("已保存 {dest}"));
                    }
                    SaveStatus::SkippedConflict => {
                        ui.label("跳过（同名冲突）");
                    }
                    SaveStatus::WriteFailed => {
                        let msg = item.message.as_deref().unwrap_or("无法写入文件");
                        ui.colored_label(ui::danger(ui), format!("保存失败：{msg}"));
                    }
                }
            }
        });
    }
    for failure in &snap.batch.failures {
        ui.horizontal_wrapped(|ui| {
            ui.label(failure.path.display().to_string());
            ui.colored_label(ui::danger(ui), format!("转换失败：{}", failure.error));
        });
    }
    action
}

fn show_preview(
    ui: &mut egui::Ui,
    preview: Option<PreviewSnapshot<'_>>,
    cache: &mut Option<PreviewTextureCache>,
) {
    let Some(preview) = preview else {
        *cache = None;
        return;
    };
    let needs_upload = cache
        .as_ref()
        .is_none_or(|cached| cached.revision != preview.revision);
    if needs_upload {
        let handle = preview_rgba(preview.bytes, preview.format)
            .ok()
            .map(|(w, h, rgba)| {
                let color =
                    egui::ColorImage::from_rgba_unmultiplied([w as usize, h as usize], &rgba);
                ui.ctx()
                    .load_texture("imgconv-preview", color, Default::default())
            });
        *cache = Some(PreviewTextureCache {
            revision: preview.revision,
            handle,
        });
    }
    if let Some(tex) = cache.as_ref().and_then(|c| c.handle.as_ref()) {
        ui.add(egui::Image::new(tex).max_size(ui.available_size()));
    }
}

#[cfg(test)]
mod tests {
    use std::io::Cursor;

    use devtoys_api::DetectedPayload;
    use image::{Rgba, RgbaImage};
    use tempfile::TempDir;

    use super::*;
    use crate::slot::ToolView;

    /// Distinct 2×2 pixels used to prove the converter received real image bytes.
    const PIXELS: [[u8; 4]; 4] = [
        [255, 0, 0, 255],
        [0, 255, 0, 255],
        [0, 0, 255, 255],
        [255, 255, 0, 255],
    ];

    fn known_png() -> Vec<u8> {
        let mut img = RgbaImage::new(2, 2);
        img.put_pixel(0, 0, Rgba(PIXELS[0]));
        img.put_pixel(1, 0, Rgba(PIXELS[1]));
        img.put_pixel(0, 1, Rgba(PIXELS[2]));
        img.put_pixel(1, 1, Rgba(PIXELS[3]));
        let mut buf = Vec::new();
        image::DynamicImage::ImageRgba8(img)
            .write_to(&mut Cursor::new(&mut buf), image::ImageFormat::Png)
            .unwrap();
        buf
    }

    fn assert_known_pixels(bytes: &[u8]) {
        let img = image::load_from_memory(bytes).unwrap().to_rgba8();
        assert_eq!(img.dimensions(), (2, 2));
        assert_eq!(img.get_pixel(0, 0).0, PIXELS[0]);
        assert_eq!(img.get_pixel(1, 0).0, PIXELS[1]);
        assert_eq!(img.get_pixel(0, 1).0, PIXELS[2]);
        assert_eq!(img.get_pixel(1, 1).0, PIXELS[3]);
    }

    #[test]
    fn mime_string_is_not_a_successful_conversion() {
        let mut view = ImageConverterView::new();
        view.on_data_received("image/png");
        let snap = view.session.snapshot();
        assert!(snap.batch.successes.is_empty());
        assert_eq!(snap.batch.failed(), 1);
        assert!(snap.preview.is_none());
    }

    #[test]
    fn on_data_received_normalizes_quoted_paths_via_unified_parser() {
        let dir = TempDir::new().unwrap();
        let file = dir.path().join("my photo.png");
        std::fs::write(&file, known_png()).unwrap();

        let mut view = ImageConverterView::new();
        view.on_data_received(&format!("  \"{}\"  \r\n\n", file.display()));

        let snap = view.session.snapshot();
        assert_eq!(snap.path_text, file.display().to_string());
        assert_eq!(snap.batch.succeeded(), 1);
        assert_known_pixels(snap.preview.expect("file preview").bytes);
    }

    #[test]
    fn detected_payload_bytes_do_not_use_mime_as_path() {
        let png = known_png();
        let mut view = ImageConverterView::new();
        view.on_detected_data(
            &DetectedPayload::new("image", "image/png").with_bytes(png, Some("image/png".into())),
        );
        let snap = view.session.snapshot();
        assert_eq!(snap.batch.succeeded(), 1);
        assert_known_pixels(snap.preview.expect("memory preview").bytes);
        assert!(snap.path_text.is_empty());
    }

    #[test]
    fn dirty_options_emit_format_only() {
        let mut view = ImageConverterView::new();
        assert!(view.take_dirty_options().is_none());
        view.session.set_path_text(r"C:\Users\secret\photo.png");
        view.on_image_received(&known_png(), Some("image/png"));
        assert!(view.options.update(|opts| {
            opts.format = ImageTargetFormat::Jpeg;
        }));
        let value = view.take_dirty_options().expect("dirty options exported");
        assert_eq!(value, serde_json::json!({ "format": "Jpeg" }));
        let dumped = value.to_string();
        assert!(!dumped.contains("secret"));
        assert!(!dumped.contains("photo.png"));
        assert!(!dumped.contains("clipboard"));
        assert!(!dumped.contains("255"));
        assert!(view.take_dirty_options().is_none());
    }

    #[test]
    fn restore_legacy_formats_and_ignore_sensitive_fields() {
        let png = known_png();
        let mut view = ImageConverterView::new();
        view.restore_options(&serde_json::json!({ "format": "Jpeg" }));
        assert!(view.take_dirty_options().is_none());
        assert_eq!(view.options.format, ImageTargetFormat::Jpeg);
        view.on_image_received(&png, Some("image/png"));
        {
            let snap = view.session.snapshot();
            assert_eq!(snap.batch.succeeded(), 1);
            let bytes = snap.preview.expect("jpeg preview").bytes;
            assert_eq!(
                image::guess_format(bytes).unwrap(),
                image::ImageFormat::Jpeg
            );
            let img = image::load_from_memory(bytes).unwrap().to_rgba8();
            assert_eq!(img.dimensions(), (2, 2));
            assert!(snap.path_text.is_empty());
        }

        view.restore_options(&serde_json::json!({ "format": "Tga" }));
        assert!(view.take_dirty_options().is_none());
        assert_eq!(view.options.format, ImageTargetFormat::Tga);
        {
            let snap = view.session.snapshot();
            assert_eq!(snap.batch.succeeded(), 1);
            let preview = snap.preview.expect("tga preview");
            assert!(image::guess_format(preview.bytes).is_err());
            let (w, h, rgba) = preview_rgba(preview.bytes, preview.format).unwrap();
            assert_eq!((w, h), (2, 2));
            assert_eq!(&rgba[0..4], &PIXELS[0]);
        }

        let mut isolated = ImageConverterView::new();
        isolated.session.set_path_text(r"C:\keep\in.png");
        isolated.restore_options(&serde_json::json!({
            "format": "jpg",
            "path": r"C:\injected\secret.png",
            "bytes": [1, 2, 3]
        }));
        assert!(isolated.take_dirty_options().is_none());
        assert_eq!(isolated.options.format, ImageTargetFormat::Jpeg);
        let snap = isolated.session.snapshot();
        assert_eq!(snap.format, ImageTargetFormat::Jpeg);
        assert_eq!(snap.path_text, r"C:\keep\in.png");
        assert!(snap.batch.successes.is_empty());
    }

    #[test]
    fn restore_missing_and_illegal_format_defaults_to_png() {
        let mut view = ImageConverterView::new();
        view.options.update(|opts| {
            opts.format = ImageTargetFormat::Tiff;
        });
        view.session.set_target_format(ImageTargetFormat::Tiff);
        view.restore_options(&serde_json::json!({ "format": "gif" }));
        assert!(view.take_dirty_options().is_none());
        assert_eq!(view.options.format, ImageTargetFormat::Png);
        assert_eq!(view.session.snapshot().format, ImageTargetFormat::Png);

        view.options.update(|opts| {
            opts.format = ImageTargetFormat::Tiff;
        });
        view.session.set_target_format(ImageTargetFormat::Tiff);
        view.restore_options(&serde_json::json!({}));
        assert!(view.take_dirty_options().is_none());
        assert_eq!(view.options.format, ImageTargetFormat::Png);
        assert_eq!(view.session.snapshot().format, ImageTargetFormat::Png);
    }

    #[test]
    fn preview_texture_cache_uploads_lazily_by_revision_and_clears_when_empty() {
        let ctx = egui::Context::default();
        let mut view = ImageConverterView::new();

        let render = |view: &mut ImageConverterView| {
            let mut out = ctx.run_ui(egui::RawInput::default(), |ui| {
                view.ui(ui);
            });
            let uploaded_count = out.textures_delta.set.len();
            out.textures_delta.clear();
            uploaded_count
        };

        // Empty session renders cleanly with no preview texture
        render(&mut view);
        assert!(view.preview_tex.is_none());

        // Receive image -> first render uploads texture for rev1
        view.on_image_received(&known_png(), Some("image/png"));
        let rev1 = view.session.snapshot().preview.unwrap().revision;
        render(&mut view);
        let tex_id_1 = view
            .preview_tex
            .as_ref()
            .and_then(|c| {
                assert_eq!(c.revision, rev1);
                c.handle.as_ref().map(|h| h.id())
            })
            .expect("texture uploaded for rev1");

        // Second render with unchanged revision reuses texture without re-uploading
        let uploaded_on_idle_frame = render(&mut view);
        assert_eq!(uploaded_on_idle_frame, 0);
        assert_eq!(
            view.preview_tex
                .as_ref()
                .and_then(|c| c.handle.as_ref())
                .map(|h| h.id()),
            Some(tex_id_1)
        );

        // Changing target format bumps revision -> next render refreshes texture cache
        view.restore_options(&serde_json::json!({ "format": "Bmp" }));
        let rev2 = view.session.snapshot().preview.unwrap().revision;
        assert!(rev2 > rev1);
        render(&mut view);
        assert_eq!(view.preview_tex.as_ref().unwrap().revision, rev2);
        assert!(view.preview_tex.as_ref().unwrap().handle.is_some());

        // Deleting item clears preview -> next render drops texture cache
        assert!(view.session.delete_item(0));
        render(&mut view);
        assert!(view.preview_tex.is_none());
    }
}
