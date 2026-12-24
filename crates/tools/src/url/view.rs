use serde::{Deserialize, Serialize};

use crate::options::{PersistedOptions, ToolOptions};
use crate::slot::ToolView;
use crate::ui;

use super::{convert, Conversion};

/// Settings JSON `conversion`: `encode` | `decode`. Unknown / missing → Encode, multiline=false.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
struct UrlOptions {
    conversion: Conversion,
    multiline: bool,
}

impl ToolOptions for UrlOptions {}

pub struct UrlView {
    input: String,
    output: String,
    options: PersistedOptions<UrlOptions>,
    error: Option<String>,
}

impl UrlView {
    pub fn new() -> Self {
        Self {
            input: String::new(),
            output: String::new(),
            options: PersistedOptions::new(),
            error: None,
        }
    }

    fn recompute(&mut self) {
        if self.input.is_empty() {
            self.error = None;
            self.output.clear();
            return;
        }
        match convert(&self.input, self.options.conversion, self.options.multiline) {
            Ok(formatted) => {
                self.error = None;
                self.output = formatted;
            }
            Err(err) => {
                self.error = Some(err.to_string());
                self.output.clear();
            }
        }
    }
}

impl ToolView for UrlView {
    fn ui(&mut self, ui: &mut egui::Ui) {
        ui.horizontal_wrapped(|ui| {
            let options_changed = self.options.update(|opts| {
                for (label, value) in [("编码", Conversion::Encode), ("解码", Conversion::Decode)]
                {
                    if ui::toggle(ui, opts.conversion == value, label).clicked() {
                        opts.conversion = value;
                    }
                }
                ui.checkbox(&mut opts.multiline, "多行");
            });
            if options_changed {
                self.recompute();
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
                    "url-in",
                    &mut self.input,
                    "粘贴文本",
                    true,
                );
            },
            |ui| {
                ui::labeled_code(
                    ui,
                    ui::LABEL_OUTPUT,
                    "url-out",
                    &mut self.output,
                    "编解码结果",
                    false,
                );
            },
        );
        if input_changed {
            self.recompute();
        }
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
    fn dirty_options_emit_non_sensitive_mode_only() {
        let mut view = UrlView::new();
        assert!(view.take_dirty_options().is_none());
        view.input = "a b".into();
        view.output = "a%20b".into();
        assert!(view.options.update(|opts| {
            opts.conversion = Conversion::Decode;
            opts.multiline = true;
        }));
        let value = view.take_dirty_options().expect("dirty options exported");
        assert_eq!(
            value,
            serde_json::json!({
                "conversion": "decode",
                "multiline": true,
            })
        );
        assert!(!value.to_string().contains("a b"));
        assert!(view.take_dirty_options().is_none());
    }

    #[test]
    fn restore_legacy_options_and_single_field_fallback_then_converts() {
        let mut view = UrlView::new();
        view.restore_options(&serde_json::json!({
            "conversion": "decode",
            "multiline": true
        }));
        assert!(view.take_dirty_options().is_none());
        assert_eq!(view.options.conversion, Conversion::Decode);
        assert!(view.options.multiline);
        view.input = "a%20b\nc%20d".into();
        view.recompute();
        assert_eq!(view.output, "a b\nc d");
        assert!(view.error.is_none());

        // Illegal conversion defaults while preserving valid multiline
        view.restore_options(&serde_json::json!({
            "conversion": "rot13",
            "multiline": true
        }));
        assert!(view.take_dirty_options().is_none());
        assert_eq!(view.options.conversion, Conversion::Encode);
        assert!(view.options.multiline);
        view.input = "a b\nc d".into();
        view.recompute();
        assert_eq!(view.output, "a%20b\nc%20d");
    }
}
