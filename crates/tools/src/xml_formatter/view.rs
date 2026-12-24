use serde::{Deserialize, Serialize};

use crate::options::{PersistedOptions, ToolOptions};
use crate::slot::ToolView;
use crate::ui;

use super::{format_xml, Indentation};

/// Settings JSON `indent`: `two_spaces` | `four_spaces` | `one_tab` | `minified`.
/// Unknown / missing → TwoSpaces. `new_line_on_attributes` missing → `false`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
struct XmlFormatterOptions {
    indent: Indentation,
    new_line_on_attributes: bool,
}

impl ToolOptions for XmlFormatterOptions {}

pub struct XmlFormatterView {
    input: String,
    output: String,
    options: PersistedOptions<XmlFormatterOptions>,
    error: Option<String>,
}

impl XmlFormatterView {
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
        match format_xml(
            &self.input,
            self.options.indent,
            self.options.new_line_on_attributes,
        ) {
            Ok(formatted) => {
                self.error = None;
                self.output = formatted;
            }
            Err(_) => {
                self.error = Some("非法 XML".into());
                self.output.clear();
            }
        }
    }
}

impl ToolView for XmlFormatterView {
    fn ui(&mut self, ui: &mut egui::Ui) {
        ui.horizontal_wrapped(|ui| {
            let options_changed = self.options.update(|opts| {
                Indentation::selector(ui, &mut opts.indent, &Indentation::ALL);
                ui.checkbox(&mut opts.new_line_on_attributes, "属性换行");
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
                    "xml-in",
                    &mut self.input,
                    "粘贴 XML",
                    true,
                    Some("xml"),
                );
            },
            |ui| {
                ui::labeled_code_editor(
                    ui,
                    ui::LABEL_OUTPUT,
                    "xml-out",
                    &mut self.output,
                    "格式化结果",
                    false,
                    Some("xml"),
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

    #[test]
    fn restore_legacy_options_then_formats() {
        let mut view = XmlFormatterView::new();
        view.restore_options(&serde_json::json!({
            "indent": "two_spaces",
            "new_line_on_attributes": true
        }));
        assert!(view.take_dirty_options().is_none());
        assert!(view.options.new_line_on_attributes);
        view.on_data_received(r#"<root a="1" b="2"/>"#);
        assert_eq!(view.output, "<root\n  a=\"1\"\n  b=\"2\"/>");

        // Single illegal indent falls back while preserving valid new_line_on_attributes
        view.restore_options(&serde_json::json!({
            "indent": "eight_spaces",
            "new_line_on_attributes": true
        }));
        assert_eq!(view.options.indent, Indentation::TwoSpaces);
        assert!(view.options.new_line_on_attributes);
        assert_eq!(view.output, "<root\n  a=\"1\"\n  b=\"2\"/>");
    }

    #[test]
    fn dirty_options_emit_indent_and_attr_wrap_only() {
        let mut view = XmlFormatterView::new();
        assert!(view.take_dirty_options().is_none());
        view.input = r#"<root a="1"/>"#.into();
        view.output = "<root/>".into();
        assert!(view.options.update(|opts| {
            opts.indent = Indentation::FourSpaces;
            opts.new_line_on_attributes = true;
        }));
        let value = view.take_dirty_options().expect("dirty options exported");
        assert_eq!(
            value,
            serde_json::json!({
                "indent": "four_spaces",
                "new_line_on_attributes": true,
            })
        );
        assert!(!value.to_string().contains("<root"));
        assert!(view.take_dirty_options().is_none());
    }
}
