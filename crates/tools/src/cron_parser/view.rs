use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

use crate::options::{PersistedOptions, ToolOptions};
use crate::slot::ToolView;
use crate::ui;

use super::{
    parse_cron, CronParseError, DEFAULT_DATE_FORMAT, DEFAULT_EXPR_WITHOUT_SECONDS,
    DEFAULT_EXPR_WITH_SECONDS,
};

/// Settings JSON: `include_seconds` (bool), `count` (5|10|25|50|100), `date_format` (string).
/// Unknown / missing → include_seconds=true, count=5, date_format=`DEFAULT_DATE_FORMAT`.
const DEFAULT_INCLUDE_SECONDS: bool = true;
const DEFAULT_COUNT: usize = 5;
const ALLOWED_COUNTS: [usize; 5] = [5, 10, 25, 50, 100];

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
struct CronParserOptions {
    include_seconds: bool,
    count: usize,
    date_format: String,
}

impl Default for CronParserOptions {
    fn default() -> Self {
        Self {
            include_seconds: DEFAULT_INCLUDE_SECONDS,
            count: DEFAULT_COUNT,
            date_format: DEFAULT_DATE_FORMAT.to_string(),
        }
    }
}

impl ToolOptions for CronParserOptions {
    fn normalize(&mut self) {
        if !ALLOWED_COUNTS.contains(&self.count) {
            self.count = DEFAULT_COUNT;
        }
        if self.date_format.trim().is_empty() {
            self.date_format = DEFAULT_DATE_FORMAT.to_string();
        }
    }
}

pub struct CronParserView {
    expression: String,
    date_format_input: String,
    output: String,
    refresh_at: Option<DateTime<Utc>>,
    options: PersistedOptions<CronParserOptions>,
    error: Option<String>,
}

impl CronParserView {
    pub fn new() -> Self {
        let mut view = Self {
            expression: DEFAULT_EXPR_WITH_SECONDS.to_string(),
            date_format_input: DEFAULT_DATE_FORMAT.to_string(),
            output: String::new(),
            refresh_at: None,
            options: PersistedOptions::new(),
            error: None,
        };
        view.reparse();
        view
    }

    fn reparse(&mut self) {
        self.refresh_at = None;
        if self.expression.trim().is_empty() {
            self.error = None;
            self.output.clear();
            return;
        }
        match parse_cron(
            &self.expression,
            self.options.include_seconds,
            self.options.count,
            &self.options.date_format,
        ) {
            Ok(result) => {
                self.error = None;
                self.refresh_at = result.first_run;
                self.output = result.display_text();
            }
            Err(err) => {
                self.error = Some(match err {
                    CronParseError::InvalidExpression => "无效的 Cron 表达式".to_string(),
                    other => other.to_string(),
                });
                self.output.clear();
            }
        }
    }
}

impl ToolView for CronParserView {
    fn ui(&mut self, ui: &mut egui::Ui) {
        // A hidden tool may have missed several runs. Refresh before offering a copy.
        if self.refresh_at.is_some_and(|next| next <= Utc::now()) {
            self.reparse();
        }
        ui.horizontal_wrapped(|ui| {
            let prev_include_seconds = self.options.include_seconds;
            let options_changed = self.options.update(|opts| {
                ui.checkbox(&mut opts.include_seconds, "包含秒字段");
                ui.label("预览条数");
                for (label, count) in [("5", 5), ("10", 10), ("25", 25), ("50", 50), ("100", 100)] {
                    if ui::toggle(ui, opts.count == count, label).clicked() {
                        opts.count = count;
                    }
                }
            });
            if self.options.include_seconds != prev_include_seconds {
                sync_default_expression(&mut self.expression, self.options.include_seconds);
            }
            if options_changed {
                self.reparse();
            }
            ui::copy_button(ui, self.error.is_none().then_some(self.output.as_str()));
        });
        ui.horizontal(|ui| {
            ui.label("日期格式");
            if ui::singleline(
                ui,
                "cron-date-fmt",
                &mut self.date_format_input,
                DEFAULT_DATE_FORMAT,
            ) {
                let next_format = self.date_format_input.clone();
                self.options.update(|opts| {
                    opts.date_format = next_format;
                });
                self.reparse();
            }
        });
        ui::error_label(ui, self.error.as_deref());
        ui.label("Cron 表达式");
        if ui::singleline(
            ui,
            "cron-expr",
            &mut self.expression,
            DEFAULT_EXPR_WITH_SECONDS,
        ) {
            self.reparse();
        }
        ui.label(ui::LABEL_OUTPUT);
        ui::fill_code(ui, "cron-out", &mut self.output, "解析结果", false);
        if let Some(next) = self.refresh_at {
            ui.ctx()
                .request_repaint_after((next - Utc::now()).to_std().unwrap_or_default());
        }
    }

    fn on_data_received(&mut self, _payload: &str) {}

    fn take_dirty_options(&mut self) -> Option<serde_json::Value> {
        self.options.take_dirty()
    }

    fn restore_options(&mut self, value: &serde_json::Value) {
        self.options.restore(value);
        self.date_format_input = self.options.date_format.clone();
        sync_default_expression(&mut self.expression, self.options.include_seconds);
        self.reparse();
    }
}

fn sync_default_expression(expression: &mut String, include_seconds: bool) {
    if include_seconds {
        if expression.trim() == DEFAULT_EXPR_WITHOUT_SECONDS {
            *expression = DEFAULT_EXPR_WITH_SECONDS.to_string();
        }
    } else if expression.trim() == DEFAULT_EXPR_WITH_SECONDS {
        *expression = DEFAULT_EXPR_WITHOUT_SECONDS.to_string();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::slot::ToolView;

    #[test]
    fn every_second_preview_requests_a_repaint_while_idle() {
        let ctx = egui::Context::default();
        let mut view = CronParserView::new();
        let mut delay = std::time::Duration::MAX;
        // Let the first layout and font initialization frames settle.
        for _ in 0..4 {
            let mut frame = ctx.run_ui(Default::default(), |ui| view.ui(ui));
            frame.textures_delta.clear();
            delay = frame.viewport_output[&egui::ViewportId::ROOT].repaint_delay;
        }
        assert!(delay <= std::time::Duration::from_secs(1), "{delay:?}");
    }

    #[test]
    fn expired_preview_refreshes_on_the_first_frame_back() {
        let ctx = egui::Context::default();
        let mut view = CronParserView::new();
        view.restore_options(&serde_json::json!({"count": 10, "date_format": "HH:mm:ss"}));
        for elapsed in [1, 60] {
            let now = Utc::now();
            view.refresh_at = Some(now - chrono::Duration::seconds(elapsed));
            view.output = "过期预览".to_owned();
            let mut frame = ctx.run_ui(Default::default(), |ui| view.ui(ui));
            frame.textures_delta.clear();
            assert!(view.refresh_at.is_some_and(|at| at > now));
            let runs = view.output.split_once("下次执行：\n").unwrap().1;
            assert_eq!(runs.lines().count(), 10);
            assert!(runs.lines().all(|line| line.len() == 8));
        }
    }

    #[test]
    fn dirty_options_emit_non_content_only() {
        let mut view = CronParserView::new();
        assert!(view.take_dirty_options().is_none());
        view.expression = "0 0 * * *".into();
        view.output = "secret-cron".into();
        assert!(view.options.update(|opts| {
            opts.include_seconds = false;
            opts.count = 25;
            opts.date_format = "yyyy".into();
        }));
        let value = view.take_dirty_options().expect("dirty options exported");
        assert_eq!(
            value,
            serde_json::json!({
                "include_seconds": false,
                "count": 25,
                "date_format": "yyyy",
            })
        );
        let dumped = value.to_string();
        assert!(!dumped.contains("0 0 * * *"));
        assert!(!dumped.contains("secret-cron"));
        assert!(view.take_dirty_options().is_none());
    }

    #[test]
    fn restore_legacy_options_and_normalize_illegal_values_then_parses() {
        let mut view = CronParserView::new();
        view.restore_options(&serde_json::json!({
            "include_seconds": false,
            "count": 10,
            "date_format": "yyyy"
        }));
        assert!(view.take_dirty_options().is_none());
        assert!(!view.options.include_seconds);
        assert_eq!(view.options.count, 10);
        assert_eq!(view.options.date_format, "yyyy");
        assert_eq!(view.date_format_input, "yyyy");
        assert_eq!(view.expression, DEFAULT_EXPR_WITHOUT_SECONDS);
        assert!(view.error.is_none());
        let next = view
            .output
            .split("下次执行：\n")
            .nth(1)
            .expect("preview list");
        let years: Vec<&str> = next.lines().collect();
        assert_eq!(years.len(), 10);
        assert!(years
            .iter()
            .all(|y| y.len() == 4 && y.chars().all(|c| c.is_ascii_digit())));

        // Illegal count (not in allowed list) and blank date_format normalize to defaults
        // while preserving valid include_seconds=false.
        view.restore_options(&serde_json::json!({
            "include_seconds": false,
            "count": 7,
            "date_format": "   "
        }));
        assert!(view.take_dirty_options().is_none());
        assert!(!view.options.include_seconds);
        assert_eq!(view.options.count, 5);
        assert_eq!(view.options.date_format, DEFAULT_DATE_FORMAT);
        assert_eq!(view.date_format_input, DEFAULT_DATE_FORMAT);
        assert_eq!(view.expression, DEFAULT_EXPR_WITHOUT_SECONDS);
    }

    #[test]
    fn invalid_expression_sets_expected_error_message() {
        let mut view = CronParserView::new();
        view.expression = "not a cron".into();
        view.reparse();
        assert_eq!(view.error.as_deref(), Some("无效的 Cron 表达式"));
        assert!(view.output.is_empty());
        assert!(view.refresh_at.is_none());

        view.expression.clear();
        view.reparse();
        assert!(view.error.is_none());
        assert!(view.output.is_empty());
        assert!(view.refresh_at.is_none());
    }
}
