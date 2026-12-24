use serde::{Deserialize, Serialize};

use crate::options::{PersistedOptions, ToolOptions};
use crate::slot::ToolView;
use crate::ui;

use super::{format_json, Indentation};

/// Settings JSON `indent`: `two_spaces` | `four_spaces` | `one_tab` | `minified`.
/// Unknown / missing → [`Indentation::TwoSpaces`]. `sort_properties` missing → `false`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
struct JsonFormatterOptions {
    indent: Indentation,
    sort_properties: bool,
}

impl ToolOptions for JsonFormatterOptions {}

pub struct JsonFormatterView {
    input: String,
    output: String,
    options: PersistedOptions<JsonFormatterOptions>,
    error: Option<String>,
}

impl JsonFormatterView {
    pub fn new() -> Self {
        Self {
            input: String::new(),
            output: String::new(),
            options: PersistedOptions::new(),
            error: None,
        }
    }

    fn reformat(&mut self) {
        if self.input.trim().is_empty() {
            self.error = None;
            self.output.clear();
            return;
        }
        match format_json(
            &self.input,
            self.options.indent,
            self.options.sort_properties,
        ) {
            Ok(formatted) => {
                self.error = None;
                self.output = formatted;
            }
            Err(_) => {
                self.error = Some("非法 JSON".into());
                self.output.clear();
            }
        }
    }
}

impl ToolView for JsonFormatterView {
    fn ui(&mut self, ui: &mut egui::Ui) {
        ui.horizontal_wrapped(|ui| {
            let options_changed = self.options.update(|opts| {
                Indentation::selector(ui, &mut opts.indent, &Indentation::ALL);
                ui.checkbox(&mut opts.sort_properties, "属性排序");
            });
            if options_changed {
                self.reformat();
            }
            ui::copy_button(ui, self.error.is_none().then_some(self.output.as_str()));
        });
        ui::error_label(ui, self.error.as_deref());
        let mut input_changed = false;
        ui::split_2(
            ui,
            |ui| {
                input_changed = ui::labeled_code_editor(
                    ui,
                    ui::LABEL_INPUT,
                    "json-in",
                    &mut self.input,
                    "粘贴 JSON",
                    true,
                    Some("json"),
                );
            },
            |ui| {
                ui::labeled_code_editor(
                    ui,
                    ui::LABEL_OUTPUT,
                    "json-out",
                    &mut self.output,
                    "格式化结果",
                    false,
                    Some("json"),
                );
            },
        );
        if input_changed {
            self.reformat();
        }
    }

    fn on_data_received(&mut self, payload: &str) {
        self.input = payload.to_string();
        self.reformat();
    }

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

    const SAMPLE: &str = r#"{"z":1,"a":2}"#;

    #[test]
    fn restore_legacy_settings_and_format_independently() {
        let cases = [
            (
                serde_json::json!({ "indent": "four_spaces", "sort_properties": true }),
                Indentation::FourSpaces,
                true,
                "{\n    \"a\": 2,\n    \"z\": 1\n}",
            ),
            (
                serde_json::json!({ "indent": "minified", "sort_properties": true }),
                Indentation::Minified,
                true,
                r#"{"a":2,"z":1}"#,
            ),
            (
                serde_json::json!({ "indent": "one_tab", "sort_properties": false }),
                Indentation::OneTab,
                false,
                "{\n\t\"z\": 1,\n\t\"a\": 2\n}",
            ),
            (
                serde_json::json!({ "indent": "eight_spaces", "sort_properties": true }),
                Indentation::TwoSpaces,
                true,
                "{\n  \"a\": 2,\n  \"z\": 1\n}",
            ),
        ];

        for (stored, expected_indent, expected_sort, expected_output) in cases {
            let mut view = JsonFormatterView::new();
            view.restore_options(&stored);
            assert!(
                view.take_dirty_options().is_none(),
                "restore must not mark dirty"
            );
            assert_eq!(view.options.indent, expected_indent);
            assert_eq!(view.options.sort_properties, expected_sort);
            view.on_data_received(SAMPLE);
            assert_eq!(view.output, expected_output);
        }
    }

    #[test]
    fn dirty_options_emit_non_sensitive_json_only_after_change() {
        let mut view = JsonFormatterView::new();
        view.on_data_received(SAMPLE);
        assert!(view.take_dirty_options().is_none());

        assert!(view.options.update(|opts| {
            opts.indent = Indentation::FourSpaces;
            opts.sort_properties = true;
        }));
        let value = view.take_dirty_options().expect("dirty options exported");
        assert_eq!(
            value,
            serde_json::json!({
                "indent": "four_spaces",
                "sort_properties": true,
            })
        );
        assert!(!value.to_string().contains(SAMPLE));
        assert!(view.take_dirty_options().is_none());
    }

    #[test]
    fn test_json_formatter_view_ui_localization() {
        let mut view = JsonFormatterView::new();
        view.input = "{invalid json}".into();
        view.reformat();
        assert!(view.error.is_some());

        // ZhCn UI
        let ctx_zh = egui::Context::default();
        let mut out_zh = ctx_zh.run_ui(egui::RawInput::default(), |ui| {
            view.ui(ui);
        });
        out_zh.textures_delta.clear();
        let zh_texts: Vec<String> = out_zh
            .shapes
            .iter()
            .filter_map(|s| match &s.shape {
                egui::Shape::Text(t) => Some(t.galley.text().to_string()),
                _ => None,
            })
            .collect();
        assert!(
            zh_texts.iter().any(|t| t == "非法 JSON"),
            "ZhCn should contain '非法 JSON'"
        );
    }
}
