use serde::{Deserialize, Serialize};

use crate::options::{PersistedOptions, ToolOptions};
use crate::slot::ToolView;
use crate::ui;

use super::{compare_lists, ListMode};

/// Settings JSON `mode`: `a_inter_b` | `a_union_b` | `a_only` | `b_only`.
/// Unknown / missing → [`ListMode::AInterB`]. Booleans missing → `false`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
struct ListCompareOptions {
    mode: ListMode,
    case_sensitive: bool,
    ignore_surrounding_whitespace: bool,
}

impl ToolOptions for ListCompareOptions {}

pub struct ListCompareView {
    list_a: String,
    list_b: String,
    output: String,
    options: PersistedOptions<ListCompareOptions>,
}

impl ListCompareView {
    pub fn new() -> Self {
        Self {
            list_a: String::new(),
            list_b: String::new(),
            output: String::new(),
            options: PersistedOptions::new(),
        }
    }

    fn recompute(&mut self) {
        self.output = compare_lists(
            &self.list_a,
            &self.list_b,
            self.options.mode,
            self.options.case_sensitive,
            self.options.ignore_surrounding_whitespace,
        );
    }
}

impl ToolView for ListCompareView {
    fn ui(&mut self, ui: &mut egui::Ui) {
        ui.horizontal_wrapped(|ui| {
            let options_changed = self.options.update(|opts| {
                for (label, value) in [
                    ("交集 (A ∩ B)", ListMode::AInterB),
                    ("并集", ListMode::AUnionB),
                    ("A 独有 (A - B)", ListMode::AOnly),
                    ("B 独有 (B - A)", ListMode::BOnly),
                ] {
                    if ui::toggle(ui, opts.mode == value, label).clicked() {
                        opts.mode = value;
                    }
                }
                ui.checkbox(&mut opts.case_sensitive, "大小写敏感");
                ui.checkbox(&mut opts.ignore_surrounding_whitespace, "忽略首尾空白");
            });
            if options_changed {
                self.recompute();
            }
            ui::copy_button(ui, Some(self.output.as_str()));
        });
        let spacing = 12.0;
        let total = ui.available_size();
        let w = ((total.x - spacing * 2.0) / 3.0).max(80.0);
        ui.horizontal(|ui| {
            ui.set_min_height(total.y);
            ui.allocate_ui(egui::vec2(w, total.y), |ui| {
                if ui::labeled_code(ui, "列表 A", "list-a", &mut self.list_a, "列表 A", true) {
                    self.recompute();
                }
            });
            ui.add_space(spacing);
            ui.allocate_ui(egui::vec2(w, total.y), |ui| {
                if ui::labeled_code(ui, "列表 B", "list-b", &mut self.list_b, "列表 B", true) {
                    self.recompute();
                }
            });
            ui.add_space(spacing);
            ui.allocate_ui(egui::vec2(w, total.y), |ui| {
                ui::labeled_code(
                    ui,
                    ui::LABEL_OUTPUT,
                    "list-out",
                    &mut self.output,
                    ui::LABEL_OUTPUT,
                    false,
                );
            });
        });
    }

    fn on_data_received(&mut self, _payload: &str) {}

    fn take_dirty_options(&mut self) -> Option<serde_json::Value> {
        self.options.take_dirty()
    }

    fn restore_options(&mut self, value: &serde_json::Value) {
        self.options.restore(value);
        self.recompute();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::slot::ToolView;

    #[test]
    fn dirty_options_emit_mode_and_flags_only() {
        let mut view = ListCompareView::new();
        assert!(view.take_dirty_options().is_none());
        view.list_a = "alpha".into();
        view.list_b = "beta".into();
        view.output = "alpha".into();
        assert!(view.options.update(|opts| {
            opts.mode = ListMode::AOnly;
            opts.case_sensitive = true;
            opts.ignore_surrounding_whitespace = true;
        }));
        let value = view.take_dirty_options().expect("dirty options exported");
        assert_eq!(
            value,
            serde_json::json!({
                "mode": "a_only",
                "case_sensitive": true,
                "ignore_surrounding_whitespace": true,
            })
        );
        assert!(!value.to_string().contains("alpha"));
        assert!(view.take_dirty_options().is_none());
    }

    #[test]
    fn restore_a_only_case_sensitive_ignore_ws_then_compares() {
        let mut view = ListCompareView::new();
        view.restore_options(&serde_json::json!({
            "mode": "a_only",
            "case_sensitive": true,
            "ignore_surrounding_whitespace": true
        }));
        assert!(view.take_dirty_options().is_none());
        assert_eq!(view.options.mode, ListMode::AOnly);
        assert!(view.options.case_sensitive);
        assert!(view.options.ignore_surrounding_whitespace);
        view.list_a = " A \nB\nb".into();
        view.list_b = "A\nB".into();
        view.recompute();
        assert_eq!(view.output, "b");
    }

    #[test]
    fn restore_illegal_mode_and_missing_fields_use_defaults() {
        let mut view = ListCompareView::new();
        view.restore_options(&serde_json::json!({
            "mode": "xor",
            "case_sensitive": true
        }));
        assert!(view.take_dirty_options().is_none());
        assert_eq!(view.options.mode, ListMode::AInterB);
        assert!(view.options.case_sensitive);
        assert!(!view.options.ignore_surrounding_whitespace);

        view.restore_options(&serde_json::json!({}));
        assert!(view.take_dirty_options().is_none());
        assert_eq!(view.options.mode, ListMode::AInterB);
        assert!(!view.options.case_sensitive);
        assert!(!view.options.ignore_surrounding_whitespace);
        view.list_a = "A\nB".into();
        view.list_b = "a".into();
        view.recompute();
        assert_eq!(view.output, "A");
    }
}
