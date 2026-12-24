use serde::{Deserialize, Serialize};

use crate::options::{PersistedOptions, ToolOptions};
use crate::slot::ToolView;
use crate::ui;

use super::{
    convert_custom, convert_rfc4648, BasicBaseFields, NumberBase, Rfc4648Encoding, Signedness,
};

/// Settings JSON encodings: `base16` | `base32` | `base32_hex` | `base64` | `base64_url`.
/// Unknown / missing → advanced=false, thousands=false, signedness=signed, from=base64, to=base16.
/// Custom alphabet is a dictionary; `use_custom` is also not persisted (would restore checked with an empty table).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
struct NumberBaseOptions {
    advanced: bool,
    thousands: bool,
    signedness: Signedness,
    from_encoding: Rfc4648Encoding,
    to_encoding: Rfc4648Encoding,
}

impl Default for NumberBaseOptions {
    fn default() -> Self {
        Self {
            advanced: false,
            thousands: false,
            signedness: Signedness::Signed,
            from_encoding: Rfc4648Encoding::Base64,
            to_encoding: Rfc4648Encoding::Base16,
        }
    }
}

impl ToolOptions for NumberBaseOptions {}

pub struct NumberBaseView {
    basic: BasicBaseFields,
    advanced_input: String,
    advanced_output: String,
    custom_alphabet: String,
    options: PersistedOptions<NumberBaseOptions>,
    last_from: NumberBase,
    use_custom: bool,
    syncing: bool,
}

impl NumberBaseView {
    pub fn new() -> Self {
        Self {
            basic: BasicBaseFields::default(),
            advanced_input: String::new(),
            advanced_output: String::new(),
            custom_alphabet: String::new(),
            options: PersistedOptions::new(),
            last_from: NumberBase::Decimal,
            use_custom: false,
            syncing: false,
        }
    }

    fn field_mut(&mut self, base: NumberBase) -> &mut String {
        self.basic.field_mut(base)
    }

    fn sync_from(&mut self, from: NumberBase) {
        if self.syncing || self.options.advanced {
            return;
        }
        self.last_from = from;
        self.basic
            .apply_input(from, self.options.thousands, self.options.signedness);
    }

    fn reconvert_advanced(&mut self) {
        if !self.options.advanced {
            return;
        }
        if self.advanced_input.trim().is_empty() {
            self.basic.error = None;
            self.advanced_output.clear();
            return;
        }
        let result = if self.use_custom {
            convert_custom(
                &self.advanced_input,
                &self.custom_alphabet,
                self.options.to_encoding.dictionary(),
            )
        } else {
            convert_rfc4648(
                &self.advanced_input,
                self.options.from_encoding,
                self.options.to_encoding,
            )
        };
        match result {
            Ok(text) => {
                self.basic.error = None;
                self.advanced_output = text;
            }
            Err(err) => {
                self.basic.error = Some(err.to_string());
                self.advanced_output.clear();
            }
        }
    }

    fn encoding_row(&mut self, ui: &mut egui::Ui, is_from: bool) {
        let mut clicked_encoding = false;
        self.options.update(|opts| {
            for (label, encoding) in [
                ("Base16", Rfc4648Encoding::Base16),
                ("Base32", Rfc4648Encoding::Base32),
                ("Base32Hex", Rfc4648Encoding::Base32Hex),
                ("Base64", Rfc4648Encoding::Base64),
                ("Base64URL", Rfc4648Encoding::Base64Url),
            ] {
                let selected = if is_from {
                    opts.from_encoding == encoding
                } else {
                    opts.to_encoding == encoding
                };
                if ui::toggle(ui, selected, label).clicked() {
                    if is_from {
                        opts.from_encoding = encoding;
                    } else {
                        opts.to_encoding = encoding;
                    }
                    clicked_encoding = true;
                }
            }
        });
        if clicked_encoding {
            if is_from {
                self.use_custom = false;
            }
            self.reconvert_advanced();
        }
    }

    fn ui_basic(&mut self, ui: &mut egui::Ui) {
        let hint = match self.options.signedness {
            Signedness::Signed => {
                "有符号：64 位补码（与原版一致）；超出 Int64 的正整数仍按无符号大整数转换。"
            }
            Signedness::Unsigned => "无符号：64 位无符号整数（0 至 18446744073709551615）。",
        };
        ui.label(egui::RichText::new(hint).small().weak());
        ui.label("十进制");
        if ui::singleline(ui, "nb-dec", &mut self.basic.decimal, "十进制") {
            self.sync_from(NumberBase::Decimal);
        }
        ui.label("十六进制");
        if ui::singleline(ui, "nb-hex", &mut self.basic.hexadecimal, "十六进制") {
            self.sync_from(NumberBase::Hexadecimal);
        }
        ui.label("八进制");
        if ui::singleline(ui, "nb-oct", &mut self.basic.octal, "八进制") {
            self.sync_from(NumberBase::Octal);
        }
        ui.label("二进制");
        if ui::singleline(ui, "nb-bin", &mut self.basic.binary, "二进制") {
            self.sync_from(NumberBase::Binary);
        }
    }

    fn ui_advanced(&mut self, ui: &mut egui::Ui) {
        ui.label(
            egui::RichText::new("高级模式按无符号 64 位整数换基，不是字节编码。")
                .small()
                .weak(),
        );
        ui.label("输入进制");
        ui.horizontal_wrapped(|ui| {
            self.encoding_row(ui, true);
        });
        ui.label("输出进制");
        ui.horizontal_wrapped(|ui| {
            self.encoding_row(ui, false);
            if ui.checkbox(&mut self.use_custom, "自定义字符表").changed() {
                self.reconvert_advanced();
            }
        });
        if self.use_custom
            && ui::singleline(ui, "nb-alpha", &mut self.custom_alphabet, "自定义字符表")
        {
            self.reconvert_advanced();
        }
        let spacing = 12.0;
        let total = ui.available_size();
        let w = ((total.x - spacing) / 2.0).max(80.0);
        ui.horizontal(|ui| {
            ui.set_min_height(total.y);
            ui.allocate_ui(egui::vec2(w, total.y), |ui| {
                if ui::labeled_code(
                    ui,
                    ui::LABEL_INPUT,
                    "nb-adv-in",
                    &mut self.advanced_input,
                    "高级输入",
                    true,
                ) {
                    self.reconvert_advanced();
                }
            });
            ui.add_space(spacing);
            ui.allocate_ui(egui::vec2(w, total.y), |ui| {
                ui::labeled_code(
                    ui,
                    ui::LABEL_OUTPUT,
                    "nb-adv-out",
                    &mut self.advanced_output,
                    "高级输出",
                    false,
                );
            });
        });
    }
}

impl ToolView for NumberBaseView {
    fn ui(&mut self, ui: &mut egui::Ui) {
        ui.horizontal_wrapped(|ui| {
            let mut mode_switched_to_basic = false;
            let mut mode_switched_to_advanced = false;
            let mut signedness_changed = false;
            let mut thousands_changed = false;
            self.options.update(|opts| {
                if ui::toggle(ui, !opts.advanced, "基础").clicked() {
                    opts.advanced = false;
                    mode_switched_to_basic = true;
                }
                if ui::toggle(ui, opts.advanced, "高级").clicked() {
                    opts.advanced = true;
                    mode_switched_to_advanced = true;
                }
                if !opts.advanced {
                    if ui::toggle(ui, opts.signedness == Signedness::Signed, "有符号").clicked()
                    {
                        opts.signedness = Signedness::Signed;
                        signedness_changed = true;
                    }
                    if ui::toggle(ui, opts.signedness == Signedness::Unsigned, "无符号").clicked()
                    {
                        opts.signedness = Signedness::Unsigned;
                        signedness_changed = true;
                    }
                }
                if ui.checkbox(&mut opts.thousands, "千分位").changed() {
                    thousands_changed = true;
                }
            });
            if mode_switched_to_basic {
                self.basic.error = None;
            }
            if mode_switched_to_advanced {
                self.reconvert_advanced();
            }
            if signedness_changed {
                self.sync_from(self.last_from);
            }
            if thousands_changed {
                self.sync_from(NumberBase::Decimal);
            }
            ui::copy_button(
                ui,
                self.basic
                    .error
                    .is_none()
                    .then_some(if self.options.advanced {
                        self.advanced_output.as_str()
                    } else {
                        self.basic.hexadecimal.as_str()
                    }),
            );
        });
        ui::error_label(ui, self.basic.error.as_deref());
        if self.options.advanced {
            self.ui_advanced(ui);
        } else {
            self.ui_basic(ui);
        }
    }

    fn on_data_received(&mut self, payload: &str) {
        self.options.update(|opts| {
            opts.advanced = false;
        });
        let trimmed = payload.trim();
        let (base, value) = if let Some(rest) = strip_prefix_ci(trimmed, "0x") {
            (NumberBase::Hexadecimal, rest)
        } else if let Some(rest) = strip_prefix_ci(trimmed, "0b") {
            (NumberBase::Binary, rest)
        } else if let Some(rest) = strip_prefix_ci(trimmed, "0o") {
            (NumberBase::Octal, rest)
        } else {
            (NumberBase::Decimal, trimmed)
        };
        self.syncing = true;
        *self.field_mut(base) = value.to_string();
        self.syncing = false;
        self.sync_from(base);
    }

    fn take_dirty_options(&mut self) -> Option<serde_json::Value> {
        self.options.take_dirty()
    }

    fn restore_options(&mut self, value: &serde_json::Value) {
        self.options.restore(value);
        if self.options.advanced {
            self.reconvert_advanced();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::slot::ToolView;

    #[test]
    fn dirty_options_exclude_content_and_alphabet() {
        let mut view = NumberBaseView::new();
        assert!(view.take_dirty_options().is_none());
        view.use_custom = true;
        view.custom_alphabet = "01".into();
        view.advanced_input = "secret-nb".into();
        view.basic.decimal = "1000".into();
        assert!(view.options.update(|opts| {
            opts.advanced = true;
            opts.thousands = true;
            opts.from_encoding = Rfc4648Encoding::Base32;
            opts.to_encoding = Rfc4648Encoding::Base64Url;
        }));
        let value = view.take_dirty_options().expect("dirty options exported");
        assert_eq!(
            value,
            serde_json::json!({
                "advanced": true,
                "thousands": true,
                "signedness": "signed",
                "from_encoding": "base32",
                "to_encoding": "base64_url",
            })
        );
        let dumped = value.to_string();
        assert!(!dumped.contains("secret-nb"));
        assert!(!dumped.contains("1000"));
        assert!(!dumped.contains("use_custom"));
        assert!(view.take_dirty_options().is_none());
    }

    #[test]
    fn restore_thousands_and_advanced_encodings_then_converts() {
        let mut view = NumberBaseView::new();
        view.restore_options(&serde_json::json!({ "thousands": true }));
        assert!(view.take_dirty_options().is_none());
        assert!(view.options.thousands);
        assert!(!view.options.advanced);
        view.basic.decimal = "1000000".into();
        view.sync_from(NumberBase::Decimal);
        assert_eq!(view.basic.hexadecimal, "F4,240");
        assert!(view.basic.binary.contains(','), "{}", view.basic.binary);

        view.restore_options(&serde_json::json!({
            "advanced": true,
            "from_encoding": "base64",
            "to_encoding": "base16"
        }));
        assert!(view.options.advanced);
        assert_eq!(view.options.from_encoding, Rfc4648Encoding::Base64);
        assert_eq!(view.options.to_encoding, Rfc4648Encoding::Base16);
        view.advanced_input = "D/".into();
        view.reconvert_advanced();
        assert_eq!(view.advanced_output, "FF");
        assert!(view.basic.error.is_none());

        view.options.update(|opts| {
            opts.from_encoding = Rfc4648Encoding::Base16;
            opts.to_encoding = Rfc4648Encoding::Base64;
        });
        view.advanced_input = "FF".into();
        view.reconvert_advanced();
        assert_eq!(view.advanced_output, "D/");
        assert!(view.basic.error.is_none());
    }

    #[test]
    fn advanced_custom_binary_alphabet_to_hex() {
        let mut view = NumberBaseView::new();
        view.options.update(|opts| {
            opts.advanced = true;
            opts.to_encoding = Rfc4648Encoding::Base16;
        });
        view.use_custom = true;
        view.custom_alphabet = "01".into();
        view.advanced_input = "1111".into();
        view.reconvert_advanced();
        assert_eq!(view.advanced_output, "F");
        assert!(view.basic.error.is_none());
    }

    #[test]
    fn restore_single_illegal_encoding_falls_back_preserving_valid_fields() {
        let mut view = NumberBaseView::new();
        view.restore_options(&serde_json::json!({
            "advanced": true,
            "from_encoding": "base85",
            "to_encoding": "base32_hex",
            "use_custom": true
        }));
        assert!(view.take_dirty_options().is_none());
        assert!(view.options.advanced);
        assert_eq!(view.options.from_encoding, Rfc4648Encoding::Base64);
        assert_eq!(view.options.to_encoding, Rfc4648Encoding::Base32Hex);
        assert!(
            !view.use_custom,
            "stale use_custom in old settings must not enable custom mode without an alphabet"
        );
    }

    #[test]
    fn unsigned_hex_all_f_is_u64_max_not_minus_one() {
        let mut view = NumberBaseView::new();
        view.options.update(|opts| {
            opts.signedness = Signedness::Unsigned;
        });
        view.basic.hexadecimal = "FFFFFFFFFFFFFFFF".into();
        view.sync_from(NumberBase::Hexadecimal);
        assert_eq!(view.basic.decimal, "18446744073709551615");
        assert_eq!(view.basic.hexadecimal, "FFFFFFFFFFFFFFFF");
        assert!(!view.basic.decimal.contains('-'));
        assert!(!view.basic.hexadecimal.contains('-'));
        assert!(view.basic.error.is_none());

        view.basic.decimal = "18446744073709551615".into();
        view.sync_from(NumberBase::Decimal);
        assert_eq!(view.basic.hexadecimal, "FFFFFFFFFFFFFFFF");
        assert!(!view.basic.hexadecimal.contains('-'));

        view.options.update(|opts| {
            opts.signedness = Signedness::Signed;
        });
        view.basic.decimal = "-1".into();
        view.sync_from(NumberBase::Decimal);
        assert_eq!(view.basic.hexadecimal, "FFFFFFFFFFFFFFFF");
        assert_eq!(view.basic.decimal, "-1");
    }

    #[test]
    fn restore_unsigned_then_converts_and_rfc_path_ignores_switch() {
        let mut view = NumberBaseView::new();
        view.restore_options(&serde_json::json!({ "signedness": "unsigned" }));
        assert_eq!(view.options.signedness, Signedness::Unsigned);
        assert!(!view.options.advanced);
        view.basic.hexadecimal = "FFFFFFFFFFFFFFFF".into();
        view.sync_from(NumberBase::Hexadecimal);
        assert_eq!(view.basic.decimal, "18446744073709551615");

        view.restore_options(&serde_json::json!({ "signedness": "twos" }));
        assert_eq!(view.options.signedness, Signedness::Signed);

        view.options.update(|opts| {
            opts.advanced = true;
            opts.signedness = Signedness::Unsigned;
            opts.from_encoding = Rfc4648Encoding::Base16;
            opts.to_encoding = Rfc4648Encoding::Base64;
        });
        view.advanced_input = "FF".into();
        view.reconvert_advanced();
        assert_eq!(view.advanced_output, "D/");
        assert!(view.basic.error.is_none());
    }
}

fn strip_prefix_ci<'a>(text: &'a str, prefix: &str) -> Option<&'a str> {
    let head = text.get(..prefix.len())?;
    if head.eq_ignore_ascii_case(prefix) {
        text.get(prefix.len()..)
    } else {
        None
    }
}
