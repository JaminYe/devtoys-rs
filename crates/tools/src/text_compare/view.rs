use serde::{Deserialize, Serialize};

use crate::options::{PersistedOptions, ToolOptions};
use crate::slot::ToolView;
use crate::ui;

use super::{diff_lines, diff_rows, DiffLine, DiffMode, DiffRow, DiffSpan, DiffTag};

/// Settings JSON `mode`: `side_by_side` | `inline`. Unknown / missing → [`DiffMode::SideBySide`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
struct TextCompareOptions {
    mode: DiffMode,
}

impl ToolOptions for TextCompareOptions {}

pub struct TextCompareView {
    left: String,
    right: String,
    options: PersistedOptions<TextCompareOptions>,
}

impl TextCompareView {
    pub fn new() -> Self {
        Self {
            left: String::new(),
            right: String::new(),
            options: PersistedOptions::new(),
        }
    }
}

fn side_color(
    tag: DiffTag,
    danger: egui::Color32,
    success: egui::Color32,
) -> Option<egui::Color32> {
    match tag {
        DiffTag::Delete => Some(danger),
        DiffTag::Insert => Some(success),
        DiffTag::Equal => None,
    }
}

fn span_label(ui: &mut egui::Ui, text: &str, color: Option<egui::Color32>) {
    let shown = if text.is_empty() { " " } else { text };
    let mut rt = egui::RichText::new(shown).monospace();
    if let Some(c) = color {
        rt = rt.color(c);
    }
    ui.add(egui::Label::new(rt).wrap_mode(egui::TextWrapMode::Extend));
}

/// Render intra-line spans. Concatenated label text is still the plain line.
fn paint_spans(
    ui: &mut egui::Ui,
    prefix: &str,
    spans: &[DiffSpan],
    danger: egui::Color32,
    success: egui::Color32,
) {
    ui.horizontal(|ui| {
        ui.spacing_mut().item_spacing.x = 0.0;
        if !prefix.is_empty() {
            span_label(ui, prefix, None);
        }
        let empty = spans.is_empty() || spans.iter().all(|s| s.text.is_empty());
        if empty {
            let color = spans
                .first()
                .and_then(|s| side_color(s.tag, danger, success));
            span_label(ui, " ", color);
            return;
        }
        for span in spans {
            if span.text.is_empty() {
                continue;
            }
            span_label(ui, &span.text, side_color(span.tag, danger, success));
        }
    });
}

fn side_cell(
    ui: &mut egui::Ui,
    cell: Option<&DiffLine>,
    danger: egui::Color32,
    success: egui::Color32,
) {
    match cell {
        Some(line) => paint_spans(ui, "", &line.spans, danger, success),
        None => paint_spans(ui, "", &[], danger, success),
    }
}

impl ToolView for TextCompareView {
    fn ui(&mut self, ui: &mut egui::Ui) {
        ui.horizontal_wrapped(|ui| {
            self.options.update(|opts| {
                if ui::toggle(ui, opts.mode == DiffMode::SideBySide, "并排").clicked() {
                    opts.mode = DiffMode::SideBySide;
                }
                if ui::toggle(ui, opts.mode == DiffMode::Inline, "行内").clicked() {
                    opts.mode = DiffMode::Inline;
                }
            });
        });
        let editor_h = 200.0;
        ui.allocate_ui(egui::vec2(ui.available_width(), editor_h), |ui| {
            ui::split_2(
                ui,
                |ui| {
                    ui::labeled_code(
                        ui,
                        "原始内容",
                        "diff-left",
                        &mut self.left,
                        "原始内容",
                        true,
                    );
                },
                |ui| {
                    ui::labeled_code(
                        ui,
                        "修改后内容",
                        "diff-right",
                        &mut self.right,
                        "修改后内容",
                        true,
                    );
                },
            );
        });
        ui.label("差异");
        let danger = ui::danger(ui);
        let success = ui::success(ui);
        let inline = self.options.mode == DiffMode::Inline;
        egui::ScrollArea::both()
            .auto_shrink([false, false])
            .show(ui, |ui| {
                if inline {
                    for hunk in diff_lines(&self.left, &self.right) {
                        let prefix = match hunk.tag {
                            DiffTag::Delete => "- ",
                            DiffTag::Insert => "+ ",
                            DiffTag::Equal => "  ",
                        };
                        paint_spans(ui, prefix, &hunk.spans, danger, success);
                    }
                } else {
                    let rows: Vec<DiffRow> = diff_rows(&self.left, &self.right);
                    ui.columns(2, |cols| {
                        for row in &rows {
                            side_cell(&mut cols[0], row.left.as_ref(), danger, success);
                        }
                        for row in &rows {
                            side_cell(&mut cols[1], row.right.as_ref(), danger, success);
                        }
                    });
                }
            });
    }

    fn on_data_received(&mut self, _payload: &str) {}

    fn take_dirty_options(&mut self) -> Option<serde_json::Value> {
        self.options.take_dirty()
    }

    fn restore_options(&mut self, value: &serde_json::Value) {
        self.options.restore(value);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::slot::ToolView;

    #[test]
    fn dirty_options_emit_mode_only() {
        let mut view = TextCompareView::new();
        assert!(view.take_dirty_options().is_none());
        view.left = "abc".into();
        view.right = "abd".into();
        assert!(view.options.update(|opts| {
            opts.mode = DiffMode::Inline;
        }));
        let value = view.take_dirty_options().expect("dirty options exported");
        assert_eq!(value, serde_json::json!({ "mode": "inline" }));
        assert!(!value.to_string().contains("abc"));
        assert!(view.take_dirty_options().is_none());
    }

    #[test]
    fn restore_inline_then_diff_uses_inline_hunks() {
        let mut view = TextCompareView::new();
        view.restore_options(&serde_json::json!({ "mode": "inline" }));
        assert!(view.take_dirty_options().is_none());
        assert_eq!(view.options.mode, DiffMode::Inline);
        view.left = "a\nb".into();
        view.right = "a\nc".into();
        let hunks = diff_lines(&view.left, &view.right);
        assert!(hunks
            .iter()
            .any(|h| h.tag == DiffTag::Delete && h.text.contains('b')));
        assert!(hunks
            .iter()
            .any(|h| h.tag == DiffTag::Insert && h.text.contains('c')));
    }

    #[test]
    fn missing_and_illegal_mode_use_side_by_side() {
        let mut view = TextCompareView::new();
        view.options.update(|opts| {
            opts.mode = DiffMode::Inline;
        });
        view.restore_options(&serde_json::json!({ "mode": "unified" }));
        assert!(view.take_dirty_options().is_none());
        assert_eq!(view.options.mode, DiffMode::SideBySide);
        view.restore_options(&serde_json::json!({}));
        assert!(view.take_dirty_options().is_none());
        assert_eq!(view.options.mode, DiffMode::SideBySide);
        view.left = "a\nb".into();
        view.right = "a\nc".into();
        let rows = diff_rows(&view.left, &view.right);
        assert!(rows
            .iter()
            .any(|r| r.left.as_ref().is_some_and(|l| l.tag == DiffTag::Delete)));
        assert!(rows
            .iter()
            .any(|r| r.right.as_ref().is_some_and(|l| l.tag == DiffTag::Insert)));
    }
}
