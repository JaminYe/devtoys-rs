use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

use crate::options::{PersistedOptions, ToolOptions};
use crate::slot::ToolView;
use crate::ui;

use super::helper::{
    datetime_to_parts, dst_hint_at_datetime, now_values, parts_to_values, DateParts,
    COMMON_TIMEZONES,
};
use super::{datetime_to_timestamp, timestamp_to_datetime, DateConvertError, TimestampFormat};

/// Settings JSON `format` values: `ticks` | `seconds` | `milliseconds`.
/// Unknown / missing → [`TimestampFormat::Seconds`]. `timezone` missing → `""` (本机).
/// Epoch text is user content and is not persisted, so the custom-epoch
/// checkbox is also not persisted (it would restore checked with an empty epoch).
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
struct DateConverterOptions {
    format: TimestampFormat,
    timezone: String,
}

impl ToolOptions for DateConverterOptions {}

pub struct DateConverterView {
    timestamp: String,
    datetime: String,
    epoch: String,
    parts: DateParts,
    options: PersistedOptions<DateConverterOptions>,
    custom_epoch: bool,
    syncing: bool,
    error: Option<String>,
}

impl DateConverterView {
    pub fn new() -> Self {
        let initial_timestamp = "0".to_string();
        let initial_datetime =
            timestamp_to_datetime(&initial_timestamp, TimestampFormat::Seconds, None, None)
                .unwrap_or_default();
        let parts = datetime_to_parts(&initial_datetime, None).unwrap_or_default();
        Self {
            timestamp: initial_timestamp,
            datetime: initial_datetime,
            epoch: String::new(),
            parts,
            options: PersistedOptions::new(),
            custom_epoch: false,
            syncing: false,
            error: None,
        }
    }

    fn zone(&self) -> Option<&str> {
        let trimmed = self.options.timezone.trim();
        if trimmed.is_empty() {
            None
        } else {
            Some(trimmed)
        }
    }

    fn epoch_value(&self) -> Option<&str> {
        if !self.custom_epoch {
            return None;
        }
        let trimmed = self.epoch.trim();
        if trimmed.is_empty() {
            None
        } else {
            Some(trimmed)
        }
    }

    fn timezone_display(&self) -> &str {
        let trimmed = self.options.timezone.trim();
        if trimmed.is_empty() || trimmed.eq_ignore_ascii_case("local") || trimmed == "本机" {
            "本机"
        } else {
            trimmed
        }
    }

    fn refresh_parts(&mut self) {
        if let Ok(parts) = datetime_to_parts(&self.datetime, self.zone()) {
            self.parts = parts;
        }
    }

    fn sync_from_timestamp(&mut self) {
        if self.syncing {
            return;
        }
        if self.timestamp.trim().is_empty() {
            self.error = None;
            self.set_datetime(String::new());
            return;
        }
        match timestamp_to_datetime(
            &self.timestamp,
            self.options.format,
            self.zone(),
            self.epoch_value(),
        ) {
            Ok(text) => {
                self.error = None;
                self.set_datetime(text);
                self.refresh_parts();
            }
            Err(err) => {
                self.error = Some(error_message(err));
            }
        }
    }

    fn sync_from_datetime(&mut self) {
        if self.syncing {
            return;
        }
        if self.datetime.trim().is_empty() {
            self.error = None;
            self.set_timestamp(String::new());
            return;
        }
        match datetime_to_timestamp(
            &self.datetime,
            self.options.format,
            self.zone(),
            self.epoch_value(),
        ) {
            Ok(text) => {
                self.error = None;
                self.set_timestamp(text);
                self.refresh_parts();
            }
            Err(err) => {
                self.error = Some(error_message(err));
            }
        }
    }

    fn sync_from_parts(&mut self) {
        if self.syncing {
            return;
        }
        match parts_to_values(
            self.parts,
            self.options.format,
            self.zone(),
            self.epoch_value(),
        ) {
            Ok((timestamp, datetime)) => {
                self.error = None;
                self.set_timestamp(timestamp);
                self.set_datetime(datetime);
            }
            Err(err) => {
                self.error = Some(error_message(err));
            }
        }
    }

    fn apply_now(&mut self, now: DateTime<Utc>) {
        match now_values(now, self.options.format, self.zone(), self.epoch_value()) {
            Ok((timestamp, datetime)) => {
                self.error = None;
                self.set_timestamp(timestamp);
                self.set_datetime(datetime);
                self.refresh_parts();
            }
            Err(err) => {
                self.error = Some(error_message(err));
            }
        }
    }

    fn set_datetime(&mut self, value: String) {
        self.syncing = true;
        self.datetime = value;
        self.syncing = false;
    }

    fn set_timestamp(&mut self, value: String) {
        self.syncing = true;
        self.timestamp = value;
        self.syncing = false;
    }
}

impl ToolView for DateConverterView {
    fn ui(&mut self, ui: &mut egui::Ui) {
        ui.horizontal_wrapped(|ui| {
            ui.label("格式");
            let format_changed = self.options.update(|opts| {
                for (label, value) in [
                    ("Ticks", TimestampFormat::Ticks),
                    ("秒", TimestampFormat::Seconds),
                    ("毫秒", TimestampFormat::Milliseconds),
                ] {
                    if ui::toggle(ui, opts.format == value, label).clicked() {
                        opts.format = value;
                    }
                }
            });
            if format_changed {
                self.sync_from_datetime();
            }
            if ui.checkbox(&mut self.custom_epoch, "自定义纪元").changed() {
                self.sync_from_timestamp();
            }
            if ui.button("现在").clicked() {
                self.apply_now(Utc::now());
            }
            ui::copy_button(ui, self.error.is_none().then_some(self.datetime.as_str()));
        });
        ui.horizontal(|ui| {
            ui.label("时区");
            let tz_display = self.timezone_display().to_string();
            let tz_changed = self.options.update(|opts| {
                egui::ComboBox::from_id_salt("date-tz-combo")
                    .selected_text(tz_display)
                    .width(180.0)
                    .show_ui(ui, |ui| {
                        for &name in COMMON_TIMEZONES {
                            let selected = timezone_list_selected(&opts.timezone, name);
                            if ui.selectable_label(selected, name).clicked() {
                                opts.timezone = if name == "本机" {
                                    String::new()
                                } else {
                                    name.to_string()
                                };
                            }
                        }
                    });
                ui.add(
                    egui::TextEdit::singleline(&mut opts.timezone)
                        .id_salt("date-tz")
                        .hint_text("时区，默认本机")
                        .desired_width(180.0),
                );
            });
            if tz_changed {
                self.sync_from_timestamp();
            }
            if self.custom_epoch {
                ui.label("自定义纪元");
                if ui
                    .add(
                        egui::TextEdit::singleline(&mut self.epoch)
                            .id_salt("date-epoch")
                            .hint_text("自定义纪元")
                            .desired_width(220.0),
                    )
                    .changed()
                {
                    self.sync_from_timestamp();
                }
            }
        });
        if let Some(hint) = dst_hint_at_datetime(&self.datetime, self.zone()) {
            ui.label(hint);
        }
        ui::error_label(ui, self.error.as_deref());
        ui.label("时间戳");
        if ui::singleline(ui, "date-ts", &mut self.timestamp, "时间戳") {
            self.sync_from_timestamp();
        }
        ui.label("日期");
        if ui::singleline(ui, "date-dt", &mut self.datetime, "日期时间") {
            self.sync_from_datetime();
        }
        ui.horizontal(|ui| {
            if labeled_part(ui, "年", "date-year", &mut self.parts.year, 1..=9999) {
                self.sync_from_parts();
            }
            if labeled_part(ui, "月", "date-month", &mut self.parts.month, 1..=12) {
                self.sync_from_parts();
            }
            if labeled_part(ui, "日", "date-day", &mut self.parts.day, 1..=31) {
                self.sync_from_parts();
            }
            if labeled_part(ui, "时", "date-hour", &mut self.parts.hour, 0..=23) {
                self.sync_from_parts();
            }
            if labeled_part(ui, "分", "date-minute", &mut self.parts.minute, 0..=59) {
                self.sync_from_parts();
            }
            if labeled_part(ui, "秒", "date-second", &mut self.parts.second, 0..=59) {
                self.sync_from_parts();
            }
        });
    }

    fn on_data_received(&mut self, payload: &str) {
        let trimmed = payload.trim();
        let digits = trimmed.strip_prefix('-').unwrap_or(trimmed);
        if !digits.is_empty() && digits.chars().all(|c| c.is_ascii_digit()) {
            self.set_timestamp(trimmed.to_string());
            self.sync_from_timestamp();
        } else {
            self.set_datetime(trimmed.to_string());
            self.sync_from_datetime();
        }
    }

    fn take_dirty_options(&mut self) -> Option<serde_json::Value> {
        self.options.take_dirty()
    }

    fn restore_options(&mut self, value: &serde_json::Value) {
        self.options.restore(value);
        self.sync_from_timestamp();
    }
}

fn timezone_list_selected(timezone: &str, name: &str) -> bool {
    let trimmed = timezone.trim();
    if name == "本机" {
        trimmed.is_empty() || trimmed.eq_ignore_ascii_case("local") || trimmed == "本机"
    } else {
        trimmed == name
    }
}

fn labeled_part(
    ui: &mut egui::Ui,
    label: &str,
    id: &str,
    value: &mut i32,
    range: std::ops::RangeInclusive<i32>,
) -> bool {
    ui.push_id(id, |ui| {
        ui.horizontal(|ui| {
            ui.label(label);
            ui.add(egui::DragValue::new(value).range(range).speed(1.0))
                .changed()
        })
        .inner
    })
    .inner
}

fn error_message(err: DateConvertError) -> String {
    match err {
        DateConvertError::InvalidInput => "无效的日期或时间戳".to_string(),
        other => other.to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::slot::ToolView;

    #[test]
    fn opens_with_stable_initial_values() {
        let view = DateConverterView::new();
        assert_eq!(view.timestamp, "0");
        assert!(!view.datetime.is_empty());
    }

    #[test]
    fn display_and_copy_use_helper_fractional_seconds() {
        let mut view = DateConverterView::new();
        view.options.update(|opts| {
            opts.timezone = "UTC".into();
            opts.format = TimestampFormat::Milliseconds;
        });
        view.on_data_received("1");
        assert_eq!(view.datetime, "1970-01-01T00:00:00.0010000+00:00");
        assert!(view.error.is_none());

        view.options.update(|opts| {
            opts.format = TimestampFormat::Ticks;
        });
        view.on_data_received("0");
        assert_eq!(view.datetime, "0001-01-01T00:00:00.0000000+00:00");
        view.on_data_received("1");
        assert_eq!(view.datetime, "0001-01-01T00:00:00.0000001+00:00");
        assert!(view.error.is_none());
    }

    #[test]
    fn dirty_options_emit_format_and_timezone_only() {
        let mut view = DateConverterView::new();
        assert!(view.take_dirty_options().is_none());
        view.custom_epoch = true;
        view.epoch = "2000-01-01T00:00:00Z".into();
        view.timestamp = "123456".into();
        view.datetime = "secret-date".into();
        assert!(view.options.update(|opts| {
            opts.format = TimestampFormat::Milliseconds;
            opts.timezone = "UTC".into();
        }));
        let value = view.take_dirty_options().expect("dirty options exported");
        assert_eq!(
            value,
            serde_json::json!({
                "format": "milliseconds",
                "timezone": "UTC",
            })
        );
        let dumped = value.to_string();
        assert!(!dumped.contains("123456"));
        assert!(!dumped.contains("secret-date"));
        assert!(!dumped.contains("2000-01-01"));
        assert!(view.take_dirty_options().is_none());
    }

    #[test]
    fn restore_legacy_options_and_single_field_fallback_then_converts() {
        let mut view = DateConverterView::new();
        view.restore_options(&serde_json::json!({
            "format": "ticks",
            "timezone": "UTC",
            "custom_epoch": true
        }));
        assert!(view.take_dirty_options().is_none());
        assert_eq!(view.options.format, TimestampFormat::Ticks);
        assert_eq!(view.options.timezone, "UTC");
        assert!(
            !view.custom_epoch,
            "stale custom_epoch in old settings must not check the box without epoch text"
        );
        assert_eq!(view.datetime, "0001-01-01T00:00:00.0000000+00:00");
        assert!(view.error.is_none());
        view.on_data_received("1");
        assert_eq!(view.datetime, "0001-01-01T00:00:00.0000001+00:00");

        // Illegal format falls back while preserving valid timezone
        view.restore_options(&serde_json::json!({
            "format": "nanos",
            "timezone": "UTC"
        }));
        assert!(view.take_dirty_options().is_none());
        assert_eq!(view.options.format, TimestampFormat::Seconds);
        assert_eq!(view.options.timezone, "UTC");
        assert!(!view.custom_epoch);
    }

    #[test]
    fn now_uses_injected_clock_and_updates_parts() {
        let mut view = DateConverterView::new();
        view.options.update(|opts| {
            opts.timezone = "UTC".into();
        });
        let now = DateTime::from_timestamp(1_721_061_045, 123_000_000).unwrap();
        view.apply_now(now);
        assert_eq!(view.timestamp, "1721061045");
        assert_eq!(view.datetime, "2024-07-15T16:30:45.1230000+00:00");
        assert_eq!(view.parts.year, 2024);
        assert_eq!(view.parts.month, 7);
        assert_eq!(view.parts.day, 15);
        assert_eq!(view.parts.hour, 16);
        assert_eq!(view.parts.minute, 30);
        assert_eq!(view.parts.second, 45);
        assert!(view.error.is_none());
    }

    #[test]
    fn invalid_input_sets_expected_error_message() {
        let mut view = DateConverterView::new();
        view.on_data_received("not-a-valid-date");
        assert_eq!(view.error.as_deref(), Some("无效的日期或时间戳"));
    }
}
