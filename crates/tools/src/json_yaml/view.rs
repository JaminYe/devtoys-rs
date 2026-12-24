use serde::{Deserialize, Serialize};

use crate::indent::Indentation;
use crate::options::{PersistedOptions, ToolOptions};
use crate::slot::ToolView;
use crate::ui;

use super::helper::coerce_json_yaml_indent;
use super::{convert_json_yaml, looks_like_json, looks_like_yaml, Conversion};

/// Settings JSON `direction`: `json_to_yaml` | `yaml_to_json`.
/// `indent`: `two_spaces` | `four_spaces` | `one_tab` | `minified`.
/// Unknown / missing → JsonToYaml + TwoSpaces. JSON→YAML illegal indent is coerced.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
struct JsonYamlOptions {
    direction: Conversion,
    indent: Indentation,
}

impl JsonYamlOptions {
    fn allowed_indents(self) -> &'static [Indentation] {
        match self.direction {
            Conversion::JsonToYaml => &Indentation::SPACES_ONLY,
            Conversion::YamlToJson => &Indentation::ALL,
        }
    }
}

impl ToolOptions for JsonYamlOptions {
    fn normalize(&mut self) {
        self.indent = coerce_json_yaml_indent(self.direction, self.indent);
    }
}

pub struct JsonYamlView {
    input: String,
    output: String,
    options: PersistedOptions<JsonYamlOptions>,
    error: Option<String>,
}

impl JsonYamlView {
    pub fn new() -> Self {
        Self {
            input: String::new(),
            output: String::new(),
            options: PersistedOptions::new(),
            error: None,
        }
    }

    fn reconvert(&mut self) {
        if self.input.trim().is_empty() {
            self.error = None;
            self.output.clear();
            return;
        }
        match convert_json_yaml(&self.input, self.options.direction, self.options.indent) {
            Ok(text) => {
                self.error = None;
                self.output = text;
            }
            Err(err) => {
                self.error = Some(err.to_string());
                self.output.clear();
            }
        }
    }
}

impl ToolView for JsonYamlView {
    fn ui(&mut self, ui: &mut egui::Ui) {
        ui.horizontal_wrapped(|ui| {
            let options_changed = self.options.update(|opts| {
                for (label, value) in [
                    ("JSON 转 YAML", Conversion::JsonToYaml),
                    ("YAML 转 JSON", Conversion::YamlToJson),
                ] {
                    if ui::toggle(ui, opts.direction == value, label).clicked() {
                        opts.direction = value;
                        opts.normalize();
                    }
                }
                let allowed = opts.allowed_indents();
                Indentation::selector(ui, &mut opts.indent, allowed);
            });
            if options_changed {
                self.reconvert();
            }
            ui::copy_button(ui, self.error.is_none().then_some(self.output.as_str()));
        });
        ui::error_label(ui, self.error.as_deref());
        let mut input_changed = false;
        ui::split_2(
            ui,
            |ui| {
                input_changed = ui::labeled_code(
                    ui,
                    ui::LABEL_INPUT,
                    "json-yaml-in",
                    &mut self.input,
                    "粘贴 JSON 或 YAML",
                    true,
                );
            },
            |ui| {
                ui::labeled_code(
                    ui,
                    ui::LABEL_OUTPUT,
                    "json-yaml-out",
                    &mut self.output,
                    "转换结果",
                    false,
                );
            },
        );
        if input_changed {
            self.reconvert();
        }
    }

    fn on_data_received(&mut self, payload: &str) {
        self.options.update(|opts| {
            if looks_like_json(payload) {
                opts.direction = Conversion::JsonToYaml;
            } else if looks_like_yaml(payload) {
                opts.direction = Conversion::YamlToJson;
            }
        });
        self.input = payload.to_string();
        self.reconvert();
    }

    fn take_dirty_options(&mut self) -> Option<serde_json::Value> {
        self.options.take_dirty()
    }

    fn restore_options(&mut self, value: &serde_json::Value) {
        self.options.restore(value);
        self.reconvert();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::slot::ToolView;

    #[test]
    fn restore_legacy_direction_and_indent_then_converts() {
        let mut view = JsonYamlView::new();
        view.restore_options(&serde_json::json!({
            "direction": "yaml_to_json",
            "indent": "minified"
        }));
        assert!(view.take_dirty_options().is_none());
        assert_eq!(view.options.direction, Conversion::YamlToJson);
        assert_eq!(view.options.indent, Indentation::Minified);
        view.input = "a:\n  b: 1".into();
        view.reconvert();
        assert_eq!(view.output, r#"{"a":{"b":1}}"#);

        view.restore_options(&serde_json::json!({
            "direction": "json_to_yaml",
            "indent": "four_spaces"
        }));
        view.input = r#"{"a":{"b":1}}"#.into();
        view.reconvert();
        assert!(view.output.contains("\n    b:"), "{}", view.output);
        assert!(!view.output.contains('\t'));
    }

    #[test]
    fn json_to_yaml_coerces_illegal_indent_and_hides_unsupported_buttons() {
        let mut view = JsonYamlView::new();
        view.restore_options(&serde_json::json!({
            "direction": "json_to_yaml",
            "indent": "minified"
        }));
        assert_eq!(view.options.direction, Conversion::JsonToYaml);
        assert_eq!(view.options.indent, Indentation::TwoSpaces);

        let ctx = egui::Context::default();
        let mut out = ctx.run_ui(egui::RawInput::default(), |ui| {
            view.ui(ui);
        });
        out.textures_delta.clear();
        let labels: Vec<String> = out
            .shapes
            .iter()
            .filter_map(|s| match &s.shape {
                egui::Shape::Text(t) => Some(t.galley.text().to_string()),
                _ => None,
            })
            .collect();
        assert!(labels.iter().any(|l| l == "2 个空格"));
        assert!(labels.iter().any(|l| l == "4 个空格"));
        assert!(!labels.iter().any(|l| l == "1 个制表符"));
        assert!(!labels.iter().any(|l| l == "压缩"));
    }

    #[test]
    fn dirty_options_emit_direction_and_indent_only() {
        let mut view = JsonYamlView::new();
        assert!(view.take_dirty_options().is_none());
        view.input = "a: 1".into();
        view.output = r#"{"a":1}"#.into();
        assert!(view.options.update(|opts| {
            opts.direction = Conversion::YamlToJson;
            opts.indent = Indentation::Minified;
        }));
        let value = view.take_dirty_options().expect("dirty options exported");
        assert_eq!(
            value,
            serde_json::json!({
                "direction": "yaml_to_json",
                "indent": "minified",
            })
        );
        assert!(!value.to_string().contains("a: 1"));
        assert!(view.take_dirty_options().is_none());
    }
}
