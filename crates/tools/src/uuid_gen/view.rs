use serde::{Deserialize, Serialize};

use crate::options::{PersistedOptions, ToolOptions};
use crate::slot::ToolView;
use crate::ui;

use super::{generate_uuid, UuidOptions, UuidVersion};

const DEFAULT_VERSION: UuidVersion = UuidVersion::Four;
const DEFAULT_HYPHENS: bool = true;
const DEFAULT_UPPERCASE: bool = false;
const DEFAULT_COUNT: usize = 1;

/// Settings JSON `version`: `"One"` | `"Four"` | `"Seven"` (PascalCase).
/// `count == 0` normalizes to `1`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
struct UuidGenOptions {
    version: UuidVersion,
    hyphens: bool,
    uppercase: bool,
    count: usize,
}

impl Default for UuidGenOptions {
    fn default() -> Self {
        Self {
            version: DEFAULT_VERSION,
            hyphens: DEFAULT_HYPHENS,
            uppercase: DEFAULT_UPPERCASE,
            count: DEFAULT_COUNT,
        }
    }
}

impl ToolOptions for UuidGenOptions {
    fn normalize(&mut self) {
        if self.count == 0 {
            self.count = DEFAULT_COUNT;
        }
    }
}

pub struct UuidGenView {
    count: String,
    output: String,
    options: PersistedOptions<UuidGenOptions>,
    error: Option<String>,
}

impl UuidGenView {
    pub fn new() -> Self {
        let mut this = Self {
            count: DEFAULT_COUNT.to_string(),
            output: String::new(),
            options: PersistedOptions::new(),
            error: None,
        };
        this.regenerate();
        this
    }

    fn build_options(&self) -> UuidOptions {
        UuidOptions {
            version: self.options.version,
            hyphens: self.options.hyphens,
            uppercase: self.options.uppercase,
            count: self.options.count,
        }
    }

    fn regenerate(&mut self) {
        match generate_uuid(&self.build_options()) {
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

impl ToolView for UuidGenView {
    fn ui(&mut self, ui: &mut egui::Ui) {
        let mut regenerate = false;
        ui.horizontal_wrapped(|ui| {
            regenerate |= self.options.update(|opts| {
                for (label, value) in [
                    ("v1", UuidVersion::One),
                    ("v4", UuidVersion::Four),
                    ("v7", UuidVersion::Seven),
                ] {
                    if ui::toggle(ui, opts.version == value, label).clicked() {
                        opts.version = value;
                    }
                }
                ui.checkbox(&mut opts.hyphens, "连字符");
                ui.checkbox(&mut opts.uppercase, "大写");
            });
            ui.label("生成数量");
            ui.allocate_ui(egui::vec2(72.0, ui.spacing().interact_size.y), |ui| {
                if ui::singleline(ui, "uuid-count", &mut self.count, "数量") {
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
        if regenerate {
            self.regenerate();
        }
        ui::error_label(ui, self.error.as_deref());
        ui::labeled_code(
            ui,
            ui::LABEL_OUTPUT,
            "uuid-out",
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
        self.count = self.options.count.to_string();
        self.regenerate();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::slot::ToolView;

    #[test]
    fn dirty_options_emit_version_format_and_count_only() {
        let mut view = UuidGenView::new();
        assert!(view.take_dirty_options().is_none());
        view.output = "should-not-persist-uuid".into();
        assert!(view.options.update(|opts| {
            opts.version = UuidVersion::Seven;
            opts.hyphens = false;
            opts.uppercase = true;
            opts.count = 3;
        }));
        let value = view.take_dirty_options().expect("dirty options exported");
        assert_eq!(
            value,
            serde_json::json!({
                "version": "Seven",
                "hyphens": false,
                "uppercase": true,
                "count": 3,
            })
        );
        let dumped = value.to_string();
        assert!(!dumped.contains("should-not-persist"));
        assert!(!dumped.contains('-'));
        assert!(view.take_dirty_options().is_none());
    }

    #[test]
    fn restore_legacy_options_then_generates_and_ignores_output() {
        let mut view = UuidGenView::new();
        view.restore_options(&serde_json::json!({
            "version": "Seven",
            "hyphens": false,
            "uppercase": true,
            "count": 3,
            "output": "00000000-0000-4000-8000-000000000000"
        }));
        assert!(view.take_dirty_options().is_none());
        assert_eq!(view.options.version, UuidVersion::Seven);
        assert!(!view.options.hyphens);
        assert!(view.options.uppercase);
        assert_eq!(view.count, "3");
        assert_ne!(view.output, "00000000-0000-4000-8000-000000000000");
        let lines: Vec<&str> = view.output.lines().collect();
        assert_eq!(lines.len(), 3);
        for line in &lines {
            assert_eq!(line.len(), 32);
            assert!(!line.contains('-'));
            assert_eq!(line.as_bytes()[12], b'7');
            assert!(line
                .chars()
                .filter(|c| c.is_ascii_alphabetic())
                .all(|c| c.is_ascii_uppercase()));
            assert!(!line.chars().any(|c| c.is_ascii_lowercase()));
        }
    }

    #[test]
    fn restore_falls_back_illegal_version_and_normalizes_zero_count() {
        let mut view = UuidGenView::new();
        view.restore_options(&serde_json::json!({
            "version": "Five",
            "hyphens": false,
            "uppercase": false,
            "count": 2
        }));
        assert!(view.take_dirty_options().is_none());
        assert_eq!(view.options.version, UuidVersion::Four);
        assert!(!view.options.hyphens);
        assert_eq!(view.count, "2");
        let lines: Vec<&str> = view.output.lines().collect();
        assert_eq!(lines.len(), 2);
        for line in lines {
            assert_eq!(line.len(), 32);
            assert_eq!(line.as_bytes()[12], b'4');
        }

        view.restore_options(&serde_json::json!({
            "version": "One",
            "count": 0
        }));
        assert_eq!(view.options.version, UuidVersion::One);
        assert!(view.options.hyphens);
        assert_eq!(view.count, "1");
        assert_eq!(view.output.lines().count(), 1);
    }
}
