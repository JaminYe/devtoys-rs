use serde::{Deserialize, Serialize};

use crate::options::{PersistedOptions, ToolOptions};
use crate::slot::ToolView;
use crate::ui;

use super::{format_sql, Indentation, SqlLanguage};

/// Settings JSON `indent`: `two_spaces` | `four_spaces` | `one_tab` | `minified`.
/// `language`: PascalCase [`SqlLanguage`]. `leading_comma` missing → `false`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
struct SqlFormatterOptions {
    indent: Indentation,
    language: SqlLanguage,
    leading_comma: bool,
}

impl ToolOptions for SqlFormatterOptions {}

pub struct SqlFormatterView {
    input: String,
    output: String,
    options: PersistedOptions<SqlFormatterOptions>,
}

impl SqlFormatterView {
    pub fn new() -> Self {
        Self {
            input: String::new(),
            output: String::new(),
            options: PersistedOptions::new(),
        }
    }

    fn reformat(&mut self) {
        if self.input.trim().is_empty() {
            self.output.clear();
            return;
        }
        self.output = format_sql(
            &self.input,
            self.options.indent,
            self.options.language,
            self.options.leading_comma,
        );
    }
}

impl ToolView for SqlFormatterView {
    fn ui(&mut self, ui: &mut egui::Ui) {
        ui.horizontal_wrapped(|ui| {
            let options_changed = self.options.update(|opts| {
                Indentation::selector(ui, &mut opts.indent, &Indentation::ALL);
                ui.checkbox(&mut opts.leading_comma, "前导逗号");
                ui.label("方言");
                egui::ComboBox::from_id_salt("sql-lang")
                    .selected_text(opts.language.display_name())
                    .show_ui(ui, |ui| {
                        for lang in SqlLanguage::ALL {
                            ui.selectable_value(&mut opts.language, lang, lang.display_name());
                        }
                    });
            });
            if options_changed {
                self.reformat();
            }
            ui::copy_button(ui, Some(self.output.as_str()));
        });
        let mut input_changed = false;
        ui::split_2(
            ui,
            |ui| {
                input_changed = ui::labeled_code_editor(
                    ui,
                    ui::LABEL_INPUT,
                    "sql-in",
                    &mut self.input,
                    "粘贴 SQL",
                    true,
                    Some("sql"),
                );
            },
            |ui| {
                ui::labeled_code_editor(
                    ui,
                    ui::LABEL_OUTPUT,
                    "sql-out",
                    &mut self.output,
                    "格式化结果",
                    false,
                    Some("sql"),
                );
            },
        );
        if input_changed {
            self.reformat();
        }
    }

    fn on_data_received(&mut self, _payload: &str) {}

    fn take_dirty_options(&mut self) -> Option<serde_json::Value> {
        self.options.take_dirty()
    }

    fn restore_options(&mut self, value: &serde_json::Value) {
        self.options.restore(value);
        self.reformat();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::slot::ToolView;

    #[test]
    fn restore_legacy_options_then_formats() {
        let mut view = SqlFormatterView::new();
        view.restore_options(&serde_json::json!({
            "indent": "four_spaces",
            "language": "PostgreSql",
            "leading_comma": true
        }));
        assert!(view.take_dirty_options().is_none());
        assert_eq!(view.options.indent, Indentation::FourSpaces);
        assert_eq!(view.options.language, SqlLanguage::PostgreSql);
        assert!(view.options.leading_comma);
        view.input = "select a, b, c from t".into();
        view.reformat();
        let lines: Vec<_> = view.output.lines().map(str::trim).collect();
        assert!(lines.contains(&", b"), "{}", view.output);
        assert!(lines.contains(&", c"), "{}", view.output);
        assert!(view.output.contains("    "), "{}", view.output);

        // Single illegal indent defaults while preserving valid language + leading_comma
        view.restore_options(&serde_json::json!({
            "indent": "eight_spaces",
            "language": "Tsql",
            "leading_comma": false
        }));
        assert_eq!(view.options.indent, Indentation::TwoSpaces);
        assert_eq!(view.options.language, SqlLanguage::Tsql);
        assert!(!view.options.leading_comma);
    }

    #[test]
    fn dirty_options_emit_indent_language_and_leading_comma_only() {
        let mut view = SqlFormatterView::new();
        assert!(view.take_dirty_options().is_none());
        view.input = "select a, b from t".into();
        view.output = "SELECT".into();
        assert!(view.options.update(|opts| {
            opts.indent = Indentation::FourSpaces;
            opts.language = SqlLanguage::Tsql;
            opts.leading_comma = true;
        }));
        let value = view.take_dirty_options().expect("dirty options exported");
        assert_eq!(
            value,
            serde_json::json!({
                "indent": "four_spaces",
                "language": "Tsql",
                "leading_comma": true,
            })
        );
        assert!(!value.to_string().contains("select"));
        assert!(view.take_dirty_options().is_none());
    }
}
