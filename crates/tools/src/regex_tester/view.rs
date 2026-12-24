use crate::options::PersistedOptions;
use crate::slot::ToolView;
use crate::ui;

use super::helper::{
    evaluate_gui_pattern, match_table_rows, substitute, MatchRowKind, RegexMatch, RegexOptions,
    CHEAT_SHEET, ENGINE_NOTE,
};

/// Settings JSON booleans: `all_matches` | `ignore_case` | `ignore_whitespace` | `singleline` | `multiline`.
/// Unknown / missing → `all_matches=true`, others `false`. Pattern/sample/replacement are not persisted.
pub struct RegexTesterView {
    pattern: String,
    sample: String,
    replacement: String,
    matches: Vec<RegexMatch>,
    replaced: String,
    options: PersistedOptions<RegexOptions>,
    error: Option<String>,
}

impl RegexTesterView {
    pub fn new() -> Self {
        Self {
            pattern: String::new(),
            sample: String::new(),
            replacement: String::new(),
            matches: Vec::new(),
            replaced: String::new(),
            options: PersistedOptions::new(),
            error: None,
        }
    }

    fn rematch(&mut self) {
        match evaluate_gui_pattern(&self.pattern, &self.sample, &self.options) {
            Ok(None) => {
                self.error = None;
                self.matches.clear();
                self.replaced.clear();
            }
            Ok(Some(matches)) => {
                self.matches = matches;
                match substitute(
                    &self.pattern,
                    &self.sample,
                    &self.replacement,
                    &self.options,
                ) {
                    Ok(replaced) => {
                        self.error = None;
                        self.replaced = replaced;
                    }
                    Err(err) => {
                        self.error = Some(err.to_string());
                        self.replaced.clear();
                    }
                }
            }
            Err(err) => {
                self.error = Some(err.to_string());
                self.matches.clear();
                self.replaced.clear();
            }
        }
    }
}

fn draw_match_table(ui: &mut egui::Ui, matches: &[RegexMatch]) {
    egui::ScrollArea::vertical()
        .id_salt("re-match-table-scroll")
        .show(ui, |ui| {
            egui::Grid::new("re-match-table")
                .num_columns(4)
                .striped(true)
                .min_col_width(40.0)
                .show(ui, |ui| {
                    ui.strong("名称");
                    ui.strong("起始");
                    ui.strong("结束");
                    ui.strong("文本");
                    ui.end_row();
                    if matches.is_empty() {
                        ui.label("无匹配");
                        ui.label("");
                        ui.label("");
                        ui.label("");
                        ui.end_row();
                    } else {
                        for row in match_table_rows(matches) {
                            match row.kind {
                                MatchRowKind::Match => {
                                    ui.strong(&row.label);
                                }
                                MatchRowKind::Group => {
                                    ui.label(&row.label);
                                }
                            }
                            ui.monospace(row.start.to_string());
                            ui.monospace(row.end.to_string());
                            ui.monospace(&row.text);
                            ui.end_row();
                        }
                    }
                });
        });
}

impl ToolView for RegexTesterView {
    fn ui(&mut self, ui: &mut egui::Ui) {
        ui.horizontal_wrapped(|ui| {
            let rematch = self.options.update(|opts| {
                ui.checkbox(&mut opts.all_matches, "全部匹配");
                ui.checkbox(&mut opts.ignore_case, "忽略大小写");
                ui.checkbox(&mut opts.ignore_whitespace, "忽略空白");
                ui.checkbox(&mut opts.singleline, "单行模式");
                ui.checkbox(&mut opts.multiline, "多行模式");
            });
            if rematch {
                self.rematch();
            }
        });
        ui.label(ENGINE_NOTE);
        ui::error_label(ui, self.error.as_deref());
        let spacing = 12.0;
        let total = ui.available_size();
        let w = ((total.x - spacing) / 2.0).max(80.0);
        ui.horizontal(|ui| {
            ui.set_min_height(total.y);
            ui.allocate_ui(egui::vec2(w, total.y), |ui| {
                ui.vertical(|ui| {
                    ui.label("正则表达式");
                    if ui::singleline(ui, "re-pat", &mut self.pattern, "正则表达式") {
                        self.rematch();
                    }
                    let replacement_reserve = 52.0;
                    let sample_h = (ui.available_height() - replacement_reserve).max(80.0);
                    ui.allocate_ui(egui::vec2(ui.available_width(), sample_h), |ui| {
                        if ui::labeled_code(
                            ui,
                            "测试文本",
                            "re-sample",
                            &mut self.sample,
                            "测试文本",
                            true,
                        ) {
                            self.rematch();
                        }
                    });
                    ui.label("替换式");
                    if ui::singleline(ui, "re-repl", &mut self.replacement, r"$0 $1 ${name} \n \t")
                    {
                        self.rematch();
                    }
                });
            });
            ui.add_space(spacing);
            ui.allocate_ui(egui::vec2(w, total.y), |ui| {
                ui.vertical(|ui| {
                    let cheat_reserve = 88.0;
                    let rest = (ui.available_height() - cheat_reserve).max(80.0);
                    let table_h = (rest * 0.55).max(80.0);
                    let result_h = (rest - table_h).max(80.0);
                    ui.allocate_ui(egui::vec2(ui.available_width(), table_h), |ui| {
                        ui.vertical(|ui| {
                            ui.label("匹配项");
                            draw_match_table(ui, &self.matches);
                        });
                    });
                    ui.allocate_ui(egui::vec2(ui.available_width(), result_h), |ui| {
                        ui.vertical(|ui| {
                            ui.horizontal(|ui| {
                                ui.label(ui::LABEL_OUTPUT);
                                ui::copy_button(
                                    ui,
                                    self.error.is_none().then_some(self.replaced.as_str()),
                                );
                            });
                            ui::fill_code(
                                ui,
                                "re-replaced",
                                &mut self.replaced,
                                ui::LABEL_OUTPUT,
                                false,
                            );
                        });
                    });
                    ui.label("速查表");
                    ui.horizontal_wrapped(|ui| {
                        for (syntax, desc) in CHEAT_SHEET {
                            ui.label(format!("{syntax}  {desc}"));
                        }
                    });
                });
            });
        });
    }

    fn on_data_received(&mut self, payload: &str) {
        self.sample = payload.to_string();
        self.rematch();
    }

    fn take_dirty_options(&mut self) -> Option<serde_json::Value> {
        self.options.take_dirty()
    }

    fn restore_options(&mut self, value: &serde_json::Value) {
        self.options.restore(value);
        self.rematch();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::slot::ToolView;

    #[test]
    fn dirty_options_emit_flags_only() {
        let mut view = RegexTesterView::new();
        assert!(view.take_dirty_options().is_none());
        view.pattern = "a+".into();
        view.sample = "aaa".into();
        view.replacement = "$0".into();
        view.replaced = "secret-re".into();
        assert!(view.options.update(|opts| {
            opts.ignore_case = true;
            opts.all_matches = false;
            opts.ignore_whitespace = true;
        }));
        let value = view.take_dirty_options().expect("dirty options exported");
        assert_eq!(
            value,
            serde_json::json!({
                "all_matches": false,
                "ignore_case": true,
                "ignore_whitespace": true,
                "singleline": false,
                "multiline": false,
            })
        );
        let dumped = value.to_string();
        assert!(!dumped.contains("a+"));
        assert!(!dumped.contains("secret-re"));
        assert!(!dumped.contains("$0"));
        assert!(view.take_dirty_options().is_none());
    }

    #[test]
    fn restore_ignore_case_first_match_then_evaluates() {
        let mut view = RegexTesterView::new();
        view.restore_options(&serde_json::json!({
            "all_matches": false,
            "ignore_case": true
        }));
        assert!(view.take_dirty_options().is_none());
        assert!(!view.options.all_matches);
        assert!(view.options.ignore_case);
        view.pattern = "a".into();
        view.sample = "aA".into();
        view.rematch();
        assert!(view.error.is_none());
        assert_eq!(view.matches.len(), 1);
        assert_eq!(view.matches[0].start, 0);
        assert_eq!(view.matches[0].end, 1);
        assert_eq!(view.matches[0].value, "a");
        assert_eq!(view.replaced, "A");
    }

    #[test]
    fn empty_replacement_removes_all_or_first_match_and_preserves_spaces() {
        let mut view = RegexTesterView::new();
        view.pattern = r"\d+".into();
        view.on_data_received("中12 A34");
        assert_eq!(view.matches.len(), 2);
        assert_eq!(view.replaced, "中 A");

        view.restore_options(&serde_json::json!({"all_matches": false}));
        assert_eq!(view.matches.len(), 1);
        assert_eq!(view.replaced, "中 A34");

        view.replacement = " ".into();
        view.rematch();
        assert_eq!(view.replaced, "中  A34");
        view.replacement.clear();
        view.rematch();
        assert_eq!(view.replaced, "中 A34");
        assert!(view.error.is_none());
    }

    #[test]
    fn restore_ignore_whitespace_then_matches_without_spaces() {
        let mut view = RegexTesterView::new();
        view.restore_options(&serde_json::json!({
            "ignore_whitespace": true
        }));
        assert!(view.take_dirty_options().is_none());
        assert!(view.options.ignore_whitespace);
        assert!(view.options.all_matches);
        view.pattern = "a b".into();
        view.sample = "ab".into();
        view.rematch();
        assert!(view.error.is_none());
        assert_eq!(view.matches.len(), 1);
        assert_eq!(view.matches[0].value, "ab");
    }

    #[test]
    fn missing_and_invalid_fields_use_documented_defaults() {
        let mut view = RegexTesterView::new();
        view.restore_options(&serde_json::json!({
            "all_matches": "not-a-bool",
            "ignore_case": true,
            "multiline": 1
        }));
        assert!(view.take_dirty_options().is_none());
        assert!(view.options.all_matches);
        assert!(view.options.ignore_case);
        assert!(!view.options.ignore_whitespace);
        assert!(!view.options.singleline);
        assert!(!view.options.multiline);

        view.restore_options(&serde_json::json!({}));
        assert!(view.take_dirty_options().is_none());
        assert!(view.options.all_matches);
        assert!(!view.options.ignore_case);
        assert!(!view.options.ignore_whitespace);
        assert!(!view.options.singleline);
        assert!(!view.options.multiline);
    }

    #[test]
    fn illegal_replacement_clears_stale_output_keeps_matches() {
        let mut view = RegexTesterView::new();
        view.pattern = r"(\w+)@(\w+)".into();
        view.sample = "a@b".into();
        view.replacement = "$2/$1".into();
        view.rematch();
        assert!(view.error.is_none());
        assert_eq!(view.matches.len(), 1);
        assert_eq!(view.replaced, "b/a");
        view.replacement = r"\x".into();
        view.rematch();
        assert_eq!(view.error.as_deref(), Some("非法替换式"));
        assert!(view.replaced.is_empty(), "must not keep stale replacement");
        assert_eq!(view.matches.len(), 1);
        assert_eq!(view.matches[0].value, "a@b");
    }

    #[test]
    fn no_match_keeps_original_text_until_pattern_is_invalid_or_empty() {
        let mut view = RegexTesterView::new();
        view.pattern = r"(\w+)@(\w+)".into();
        view.sample = "a@b".into();
        view.rematch();
        assert_eq!(view.matches.len(), 1);
        view.pattern = "xyz".into();
        view.rematch();
        assert!(view.error.is_none());
        assert!(view.matches.is_empty());
        assert_eq!(view.replaced, "a@b");

        view.pattern = "(".into();
        view.rematch();
        assert!(view.error.is_some());
        assert!(view.replaced.is_empty());

        view.pattern = "@".into();
        view.rematch();
        assert_eq!(view.replaced, "ab");
        view.pattern.clear();
        view.rematch();
        assert!(view.error.is_none());
        assert!(view.matches.is_empty());
        assert!(view.replaced.is_empty());
    }
}
