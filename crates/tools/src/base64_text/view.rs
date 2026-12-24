use serde::{Deserialize, Serialize};

use crate::options::{PersistedOptions, ToolOptions};
use crate::slot::ToolView;
use crate::ui;

use super::{convert, looks_like_base64, Charset, Conversion};

/// Settings JSON `conversion`: `encode` | `decode`. `charset`: `utf8` | `ascii`.
/// Unknown / missing → Encode, Utf8, multiline=false.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
struct Base64TextOptions {
    conversion: Conversion,
    charset: Charset,
    multiline: bool,
}

impl ToolOptions for Base64TextOptions {}

pub struct Base64TextView {
    input: String,
    output: String,
    options: PersistedOptions<Base64TextOptions>,
    error: Option<String>,
}

impl Base64TextView {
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
        match convert(
            &self.input,
            self.options.conversion,
            self.options.charset,
            self.options.multiline,
        ) {
            Ok(result) => {
                self.error = None;
                self.output = result;
            }
            Err(err) => {
                self.error = Some(err.to_string());
                self.output.clear();
            }
        }
    }
}

impl ToolView for Base64TextView {
    fn ui(&mut self, ui: &mut egui::Ui) {
        ui.horizontal_wrapped(|ui| {
            let options_changed = self.options.update(|opts| {
                for (label, value) in [("编码", Conversion::Encode), ("解码", Conversion::Decode)]
                {
                    if ui::toggle(ui, opts.conversion == value, label).clicked() {
                        opts.conversion = value;
                    }
                }
                for (label, value) in [("UTF-8", Charset::Utf8), ("ASCII", Charset::Ascii)] {
                    if ui::toggle(ui, opts.charset == value, label).clicked() {
                        opts.charset = value;
                    }
                }
                ui.checkbox(&mut opts.multiline, "多行");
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
                    "b64-in",
                    &mut self.input,
                    "粘贴文本或 Base64",
                    true,
                );
            },
            |ui| {
                ui::labeled_code(
                    ui,
                    ui::LABEL_OUTPUT,
                    "b64-out",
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
            opts.conversion = if looks_like_base64(payload) {
                Conversion::Decode
            } else {
                Conversion::Encode
            };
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
    fn dirty_options_emit_non_sensitive_mode_only() {
        let mut view = Base64TextView::new();
        assert!(view.take_dirty_options().is_none());
        view.input = "hello".into();
        view.output = "aGVsbG8=".into();
        assert!(view.options.update(|opts| {
            opts.conversion = Conversion::Decode;
            opts.charset = Charset::Ascii;
            opts.multiline = true;
        }));
        let value = view.take_dirty_options().expect("dirty options exported");
        assert_eq!(
            value,
            serde_json::json!({
                "conversion": "decode",
                "charset": "ascii",
                "multiline": true,
            })
        );
        assert!(!value.to_string().contains("hello"));
        assert!(view.take_dirty_options().is_none());
    }

    #[test]
    fn restore_legacy_options_and_single_field_fallback_then_converts() {
        let mut view = Base64TextView::new();
        view.restore_options(&serde_json::json!({
            "conversion": "decode",
            "charset": "utf8",
            "multiline": true
        }));
        assert!(view.take_dirty_options().is_none());
        assert_eq!(view.options.conversion, Conversion::Decode);
        assert_eq!(view.options.charset, Charset::Utf8);
        assert!(view.options.multiline);
        view.input = "aGk=\nYQ==".into();
        view.reconvert();
        assert_eq!(view.output, "hi\na");
        assert!(view.error.is_none());

        // Illegal conversion falls back while preserving valid charset & multiline
        view.restore_options(&serde_json::json!({
            "conversion": "rot13",
            "charset": "ascii",
            "multiline": true
        }));
        assert!(view.take_dirty_options().is_none());
        assert_eq!(view.options.conversion, Conversion::Encode);
        assert_eq!(view.options.charset, Charset::Ascii);
        assert!(view.options.multiline);
        view.input = "hi".into();
        view.reconvert();
        assert_eq!(view.output, "aGk=");
    }

    #[test]
    fn test_base64_text_view_ui_localization() {
        let mut view = Base64TextView::new();
        view.options.update(|opts| {
            opts.conversion = Conversion::Decode;
        });
        view.input = "invalid base64!!!".into();
        view.reconvert();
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
            zh_texts.iter().any(|t| t == "多行"),
            "ZhCn should contain '多行'"
        );
        assert!(
            zh_texts.iter().any(|t| t == "非法 Base64"),
            "ZhCn should contain '非法 Base64'"
        );
    }
}
