use serde::{Deserialize, Serialize};

use crate::options::{PersistedOptions, ToolOptions};
use crate::slot::ToolView;
use crate::ui;

use super::{json_to_table, TableFormat};

/// Settings JSON `format` values: `csv` | `tsv` | `fsv`. Unknown / missing → [`TableFormat::Csv`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
struct JsonTableOptions {
    format: TableFormat,
}

impl ToolOptions for JsonTableOptions {}

pub struct JsonTableView {
    input: String,
    output: String,
    options: PersistedOptions<JsonTableOptions>,
    error: Option<String>,
}

impl JsonTableView {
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
        match json_to_table(&self.input, self.options.format) {
            Ok(table) => {
                self.error = None;
                self.output = table;
            }
            Err(err) => {
                self.error = Some(err.to_string());
                self.output.clear();
            }
        }
    }
}

impl ToolView for JsonTableView {
    fn ui(&mut self, ui: &mut egui::Ui) {
        ui.horizontal_wrapped(|ui| {
            let options_changed = self.options.update(|opts| {
                for (label, value) in [
                    ("CSV", TableFormat::Csv),
                    ("TSV", TableFormat::Tsv),
                    ("分号", TableFormat::Fsv),
                ] {
                    if ui::toggle(ui, opts.format == value, label).clicked() {
                        opts.format = value;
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
                    "json-table-in",
                    &mut self.input,
                    "粘贴 JSON 对象数组",
                    true,
                );
            },
            |ui| {
                ui::labeled_code(
                    ui,
                    ui::LABEL_OUTPUT,
                    "json-table-out",
                    &mut self.output,
                    "表格",
                    false,
                );
            },
        );
        if input_changed {
            self.reconvert();
        }
    }

    fn on_data_received(&mut self, payload: &str) {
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

    const SAMPLE: &str = r#"[{"name":"Ada","id":1},{"name":"Bob","id":2}]"#;

    #[test]
    fn dirty_options_emit_format_only() {
        let mut view = JsonTableView::new();
        assert!(view.take_dirty_options().is_none());
        view.on_data_received(SAMPLE);
        assert!(view.options.update(|opts| {
            opts.format = TableFormat::Tsv;
        }));
        let value = view.take_dirty_options().expect("dirty options exported");
        assert_eq!(value, serde_json::json!({ "format": "tsv" }));
        assert!(!value.to_string().contains("Ada"));
        assert!(view.take_dirty_options().is_none());
    }

    #[test]
    fn restore_legacy_format_and_fallback_then_converts() {
        let mut view = JsonTableView::new();
        view.restore_options(&serde_json::json!({ "format": "fsv" }));
        assert!(view.take_dirty_options().is_none());
        assert_eq!(view.options.format, TableFormat::Fsv);
        view.on_data_received(SAMPLE);
        assert_eq!(view.output, "name;id\nAda;1\nBob;2");

        view.restore_options(&serde_json::json!({ "format": "xlsx" }));
        assert!(view.take_dirty_options().is_none());
        assert_eq!(view.options.format, TableFormat::Csv);
        assert_eq!(view.output, "name,id\nAda,1\nBob,2");
    }
}
