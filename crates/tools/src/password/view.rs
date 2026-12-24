use serde::{Deserialize, Serialize};

use crate::options::{PersistedOptions, ToolOptions};
use crate::slot::ToolView;
use crate::ui;

use super::{generate_password, PasswordOptions};

const DEFAULT_LENGTH: usize = 16;
const DEFAULT_COUNT: usize = 1;
const DEFAULT_UPPERCASE: bool = true;
const DEFAULT_LOWERCASE: bool = true;
const DEFAULT_DIGITS: bool = true;
const DEFAULT_SPECIAL: bool = true;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
struct PasswordGeneratorOptions {
    length: usize,
    count: usize,
    uppercase: bool,
    lowercase: bool,
    digits: bool,
    special: bool,
}

impl Default for PasswordGeneratorOptions {
    fn default() -> Self {
        Self {
            length: DEFAULT_LENGTH,
            count: DEFAULT_COUNT,
            uppercase: DEFAULT_UPPERCASE,
            lowercase: DEFAULT_LOWERCASE,
            digits: DEFAULT_DIGITS,
            special: DEFAULT_SPECIAL,
        }
    }
}

impl ToolOptions for PasswordGeneratorOptions {
    fn normalize(&mut self) {
        if self.count == 0 {
            self.count = DEFAULT_COUNT;
        }
    }
}

pub struct PasswordView {
    length: String,
    count: String,
    exclude: String,
    output: String,
    options: PersistedOptions<PasswordGeneratorOptions>,
    error: Option<String>,
}

impl PasswordView {
    pub fn new() -> Self {
        let mut this = Self {
            length: DEFAULT_LENGTH.to_string(),
            count: DEFAULT_COUNT.to_string(),
            exclude: String::new(),
            output: String::new(),
            options: PersistedOptions::new(),
            error: None,
        };
        this.regenerate();
        this
    }

    fn build_options(&self) -> PasswordOptions {
        PasswordOptions {
            length: self.options.length,
            uppercase: self.options.uppercase,
            lowercase: self.options.lowercase,
            digits: self.options.digits,
            special: self.options.special,
            exclude: self.exclude.clone(),
            count: self.options.count,
        }
    }

    fn regenerate(&mut self) {
        match generate_password(&self.build_options(), &mut rand::thread_rng()) {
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

impl ToolView for PasswordView {
    fn ui(&mut self, ui: &mut egui::Ui) {
        let mut regenerate = false;
        ui.horizontal_wrapped(|ui| {
            regenerate |= self.options.update(|opts| {
                ui.checkbox(&mut opts.uppercase, "包含大写字母");
                ui.checkbox(&mut opts.lowercase, "包含小写字母");
                ui.checkbox(&mut opts.digits, "包含数字");
                ui.checkbox(&mut opts.special, "包含特殊字符");
            });
            ui.label("长度");
            ui.allocate_ui(egui::vec2(72.0, ui.spacing().interact_size.y), |ui| {
                if ui::singleline(ui, "pwd-len", &mut self.length, "长度") {
                    let parsed = self.length.parse::<usize>().unwrap_or(DEFAULT_LENGTH);
                    self.options.update(|opts| {
                        opts.length = parsed;
                    });
                    regenerate = true;
                }
            });
            ui.label("数量");
            ui.allocate_ui(egui::vec2(72.0, ui.spacing().interact_size.y), |ui| {
                if ui::singleline(ui, "pwd-count", &mut self.count, "数量") {
                    let parsed = self.count.parse::<usize>().unwrap_or(DEFAULT_COUNT);
                    self.options.update(|opts| {
                        opts.count = parsed;
                    });
                    regenerate = true;
                }
            });
            if ui.button("重新生成").clicked() {
                regenerate = true;
            }
            ui::copy_button(ui, self.error.is_none().then_some(self.output.as_str()));
        });
        ui.label("排除字符");
        regenerate |= ui::singleline(ui, "pwd-exclude", &mut self.exclude, "排除字符");
        if regenerate {
            self.regenerate();
        }
        ui::error_label(ui, self.error.as_deref());
        ui::labeled_code(
            ui,
            ui::LABEL_OUTPUT,
            "pwd-out",
            &mut self.output,
            "生成结果",
            false,
        );
    }

    fn on_data_received(&mut self, _: &str) {}

    fn take_dirty_options(&mut self) -> Option<serde_json::Value> {
        self.options.take_dirty()
    }

    fn restore_options(&mut self, value: &serde_json::Value) {
        self.options.restore(value);
        self.length = self.options.length.to_string();
        self.count = self.options.count.to_string();
        self.regenerate();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::slot::ToolView;

    #[test]
    fn dirty_options_emit_length_count_and_classes_only() {
        let mut view = PasswordView::new();
        assert!(view.take_dirty_options().is_none());
        view.exclude = "abc".into();
        view.output = "hunter2-should-not-persist".into();
        assert!(view.options.update(|opts| {
            opts.length = 32;
            opts.count = 3;
            opts.uppercase = false;
            opts.lowercase = false;
            opts.digits = true;
            opts.special = false;
        }));
        let value = view.take_dirty_options().expect("dirty options exported");
        assert_eq!(
            value,
            serde_json::json!({
                "length": 32,
                "count": 3,
                "uppercase": false,
                "lowercase": false,
                "digits": true,
                "special": false,
            })
        );
        let dumped = value.to_string();
        assert!(!dumped.contains("hunter2"));
        assert!(!dumped.contains("abc"));
        assert!(view.take_dirty_options().is_none());
    }

    #[test]
    fn restore_legacy_options_then_generates_and_ignores_sensitive_fields() {
        let mut view = PasswordView::new();
        view.exclude = "keep-x".into();
        view.restore_options(&serde_json::json!({
            "length": 8,
            "count": 2,
            "uppercase": false,
            "lowercase": false,
            "digits": true,
            "special": false,
            "exclude": "injected",
            "output": "hunter2"
        }));
        assert!(view.take_dirty_options().is_none());
        assert_eq!(view.length, "8");
        assert_eq!(view.count, "2");
        assert_eq!(view.exclude, "keep-x");
        assert_ne!(view.output, "hunter2");
        let lines: Vec<&str> = view.output.lines().collect();
        assert_eq!(lines.len(), 2);
        for line in &lines {
            assert_eq!(line.chars().count(), 8);
            assert!(line.chars().all(|c| c.is_ascii_digit()), "{line}");
        }
    }

    #[test]
    fn restore_normalizes_zero_count_and_preserves_valid_fields() {
        let mut view = PasswordView::new();
        view.restore_options(&serde_json::json!({
            "length": 12,
            "count": 0,
            "uppercase": false,
            "lowercase": true,
            "digits": false,
            "special": false
        }));
        assert!(view.take_dirty_options().is_none());
        assert_eq!(view.length, "12");
        assert_eq!(view.count, "1");
        assert_eq!(view.output.chars().count(), 12);
        assert!(view.output.chars().all(|c| c.is_ascii_lowercase()));

        view.restore_options(&serde_json::json!({}));
        assert_eq!(view.length, "16");
        assert_eq!(view.count, "1");
        assert!(view.options.uppercase);
        assert!(view.options.lowercase);
        assert!(view.options.digits);
        assert!(view.options.special);
    }
}
