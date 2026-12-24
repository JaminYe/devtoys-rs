use serde::{Deserialize, Serialize};

use crate::options::{PersistedOptions, ToolOptions};
use crate::slot::ToolView;
use crate::ui;

use super::{convert, Conversion};

/// Settings JSON `conversion`: `encode` | `decode`. Unknown / missing → Encode.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
struct EscapeUnescapeOptions {
    conversion: Conversion,
}

impl ToolOptions for EscapeUnescapeOptions {}

pub struct EscapeUnescapeView {
    input: String,
    output: String,
    options: PersistedOptions<EscapeUnescapeOptions>,
    error: Option<String>,
}

impl EscapeUnescapeView {
    pub fn new() -> Self {
        Self {
            input: String::new(),
            output: String::new(),
            options: PersistedOptions::new(),
            error: None,
        }
    }

    fn reconvert(&mut self) {
        match convert(&self.input, self.options.conversion) {
            Ok(result) => {
                self.error = None;
                self.output = result;
            }
            Err(_) => {
                self.error = Some("非法转义序列".into());
                self.output.clear();
            }
        }
    }
}

impl ToolView for EscapeUnescapeView {
    fn ui(&mut self, ui: &mut egui::Ui) {
        ui.horizontal_wrapped(|ui| {
            let options_changed = self.options.update(|opts| {
                for (label, value) in [("转义", Conversion::Encode), ("反转义", Conversion::Decode)]
                {
                    if ui::toggle(ui, opts.conversion == value, label).clicked() {
                        opts.conversion = value;
                    }
                }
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
                    "escape-in",
                    &mut self.input,
                    ui::LABEL_PASTE,
                    true,
                );
            },
            |ui| {
                ui::labeled_code(
                    ui,
                    ui::LABEL_OUTPUT,
                    "escape-out",
                    &mut self.output,
                    ui::LABEL_OUTPUT,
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
            opts.conversion = Conversion::Decode;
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
    fn dirty_options_emit_conversion_only() {
        let mut view = EscapeUnescapeView::new();
        assert!(view.take_dirty_options().is_none());
        view.input = "a\\nb".into();
        view.output = "a\nb".into();
        assert!(view.options.update(|opts| {
            opts.conversion = Conversion::Decode;
        }));
        let value = view.take_dirty_options().expect("dirty options exported");
        assert_eq!(value, serde_json::json!({ "conversion": "decode" }));
        assert!(!value.to_string().contains("a\\nb"));
        assert!(view.take_dirty_options().is_none());
    }

    #[test]
    fn restore_legacy_options_and_fallback_then_converts() {
        let mut view = EscapeUnescapeView::new();
        view.restore_options(&serde_json::json!({ "conversion": "decode" }));
        assert!(view.take_dirty_options().is_none());
        assert_eq!(view.options.conversion, Conversion::Decode);
        view.input = "a\\nb\\tc\\\\d\\b\\f".into();
        view.reconvert();
        assert_eq!(view.output, "a\nb\tc\\d\u{8}\u{c}");
        assert!(view.error.is_none());

        view.restore_options(&serde_json::json!({ "conversion": "html" }));
        assert!(view.take_dirty_options().is_none());
        assert_eq!(view.options.conversion, Conversion::Encode);
        view.input = "a\nb".into();
        view.reconvert();
        assert_eq!(view.output, "a\\nb");
    }

    #[test]
    fn on_data_received_switches_to_decode_and_unescapes() {
        let mut view = EscapeUnescapeView::new();
        assert_eq!(view.options.conversion, Conversion::Encode);
        view.on_data_received("hello\\r\\n\\t\\b\\f\\\"\\'\\\\\\u0041");
        assert_eq!(view.options.conversion, Conversion::Decode);
        assert!(view.error.is_none());
        assert_eq!(view.output, "hello\r\n\t\u{8}\u{c}\"'\\A");
    }

    #[test]
    fn on_data_received_preserves_unknown_sequence_and_trailing_backslash() {
        let mut view = EscapeUnescapeView::new();
        view.on_data_received("hello\\qworld\\");
        assert_eq!(view.options.conversion, Conversion::Decode);
        assert!(view.error.is_none());
        assert_eq!(view.output, "hello\\qworld\\");
    }

    #[test]
    fn on_data_received_invalid_u_shows_error() {
        let mut view = EscapeUnescapeView::new();
        view.on_data_received("hello\\uZZZZ");
        assert_eq!(view.options.conversion, Conversion::Decode);
        assert_eq!(view.error.as_deref(), Some("非法转义序列"));
        assert!(view.output.is_empty());
    }
}
