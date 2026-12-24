use serde::{Deserialize, Serialize};

use crate::options::{PersistedOptions, ToolOptions};
use crate::slot::ToolView;
use crate::ui;

use super::helper::HashAlgorithm;
use super::session::HashChecksumSession;

/// Settings JSON `algorithm`: `"Md5"` | `"Sha1"` | `"Sha256"` | `"Sha384"` | `"Sha512"` (PascalCase).
/// Unknown / missing → [`HashAlgorithm::Md5`], `uppercase = false`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
struct HashChecksumOptions {
    algorithm: HashAlgorithm,
    uppercase: bool,
}

impl ToolOptions for HashChecksumOptions {}

pub struct HashChecksumView {
    options: PersistedOptions<HashChecksumOptions>,
    session: HashChecksumSession,
}

impl HashChecksumView {
    pub fn new() -> Self {
        Self {
            options: PersistedOptions::new(),
            session: HashChecksumSession::new(),
        }
    }

    fn pick_file(&mut self) {
        if let Some(path) = rfd::FileDialog::new().set_title("选择文件").pick_file() {
            self.session.select_file(path);
        }
    }
}

impl ToolView for HashChecksumView {
    fn ui(&mut self, ui: &mut egui::Ui) {
        self.session.poll();

        ui.horizontal_wrapped(|ui| {
            let options_changed = self.options.update(|opts| {
                for (label, value) in [
                    ("MD5", HashAlgorithm::Md5),
                    ("SHA1", HashAlgorithm::Sha1),
                    ("SHA256", HashAlgorithm::Sha256),
                    ("SHA384", HashAlgorithm::Sha384),
                    ("SHA512", HashAlgorithm::Sha512),
                ] {
                    if ui::toggle(ui, opts.algorithm == value, label).clicked() {
                        opts.algorithm = value;
                    }
                }
                ui.checkbox(&mut opts.uppercase, "大写");
            });
            if options_changed {
                self.session
                    .set_options(self.options.algorithm, self.options.uppercase);
            }
            if ui.button("选择文件").clicked() {
                self.pick_file();
            }
            ui::copy_button(ui, self.session.snapshot().copyable_digest());
        });

        let mut hmac = self.session.snapshot().hmac_key.to_owned();
        let mut expected = self.session.snapshot().expected.to_owned();
        let mut hmac_changed = false;
        let mut expected_changed = false;
        ui.columns(2, |cols| {
            cols[0].label("密钥");
            hmac_changed =
                ui::singleline(&mut cols[0], "hash-hmac", &mut hmac, "HMAC 密钥（可选）");
            cols[1].label("期望校验和");
            expected_changed = ui::singleline(
                &mut cols[1],
                "hash-expected",
                &mut expected,
                "期望校验和或文件路径",
            );
        });
        if hmac_changed {
            self.session.set_hmac_key(hmac);
        }
        if expected_changed {
            self.session.set_expected(expected);
        }

        let mut cancel_clicked = false;
        if let Some(progress) = self.session.snapshot().progress {
            let cancelling = self.session.snapshot().cancelling;
            ui.horizontal(|ui| {
                match (progress.fraction(), progress.total_bytes) {
                    (Some(fraction), Some(total)) => {
                        ui.add(
                            egui::ProgressBar::new(fraction)
                                .desired_width(240.0)
                                .text(format!("{} / {total} 字节", progress.bytes_read)),
                        );
                    }
                    _ => {
                        ui.add(
                            egui::ProgressBar::new(0.0)
                                .desired_width(240.0)
                                .animate(true)
                                .text(format!("计算中… {} 字节", progress.bytes_read)),
                        );
                    }
                }
                let cancel_label = if cancelling { "取消中…" } else { "取消" };
                if ui
                    .add_enabled(!cancelling, egui::Button::new(cancel_label))
                    .clicked()
                {
                    cancel_clicked = true;
                }
            });
        }
        if cancel_clicked {
            self.session.cancel();
        }

        let snap = self.session.snapshot();
        ui::error_label(ui, snap.error);
        if let Some(matched) = snap.match_state {
            if matched {
                ui.colored_label(ui::success(ui), "匹配");
            } else {
                ui.colored_label(ui::danger(ui), "不匹配");
            }
        }

        let mut input = snap.input.to_owned();
        let mut output = snap.digest.to_owned();
        let mut input_changed = false;
        ui::split_2(
            ui,
            |ui| {
                input_changed = ui::labeled_code(
                    ui,
                    ui::LABEL_INPUT,
                    "hash-in",
                    &mut input,
                    "输入文本或文件路径",
                    true,
                );
            },
            |ui| {
                ui::labeled_code(
                    ui,
                    ui::LABEL_OUTPUT,
                    "hash-out",
                    &mut output,
                    "哈希结果",
                    false,
                );
            },
        );
        if input_changed {
            self.session.set_input(input);
        }

        if self.session.snapshot().busy {
            ui.ctx().request_repaint();
        }
    }

    fn on_data_received(&mut self, payload: &str) {
        self.session.set_input(payload);
    }

    fn take_dirty_options(&mut self) -> Option<serde_json::Value> {
        self.options.take_dirty()
    }

    fn restore_options(&mut self, value: &serde_json::Value) {
        self.options.restore(value);
        self.session
            .restore_options(self.options.algorithm, self.options.uppercase);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::slot::ToolView;

    /// Independent NIST/RFC SHA-256("abc").
    const SHA256_ABC: &str = "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad";
    const MD5_ABC: &str = "900150983cd24fb0d6963f7d28e17f72";

    #[test]
    fn dirty_options_emit_algorithm_and_uppercase_only() {
        let mut view = HashChecksumView::new();
        assert!(view.take_dirty_options().is_none());
        view.session.set_input(r"C:\Users\secret\file.bin");
        view.session.set_hmac_key("super-secret-hmac-key");
        view.session.set_expected("deadbeef-checksum");
        assert!(view.options.update(|opts| {
            opts.algorithm = HashAlgorithm::Sha256;
            opts.uppercase = true;
        }));
        let value = view.take_dirty_options().expect("dirty options exported");
        assert_eq!(
            value,
            serde_json::json!({
                "algorithm": "Sha256",
                "uppercase": true,
            })
        );
        let dumped = value.to_string();
        assert!(!dumped.contains("secret"));
        assert!(!dumped.contains("deadbeef"));
        assert!(!dumped.contains(r"C:\\Users"));
        assert!(view.take_dirty_options().is_none());
    }

    #[test]
    fn restore_sha256_uppercase_and_ignore_sensitive_fields() {
        let mut view = HashChecksumView::new();
        view.session.set_hmac_key("keep-hmac");
        view.session.set_input("keep-input");
        view.restore_options(&serde_json::json!({
            "algorithm": "Sha256",
            "uppercase": true,
            "hmac": "injected-secret",
            "input": "abc",
            "output": "00"
        }));
        assert!(view.take_dirty_options().is_none());
        assert_eq!(view.options.algorithm, HashAlgorithm::Sha256);
        assert!(view.options.uppercase);
        let snap = view.session.snapshot();
        assert_eq!(snap.hmac_key, "keep-hmac");
        assert_eq!(snap.input, "keep-input");
        assert_ne!(snap.digest, "00");

        let mut fresh = HashChecksumView::new();
        fresh.restore_options(&serde_json::json!({
            "algorithm": "Sha256",
            "uppercase": true,
            "hmac": "key"
        }));
        assert!(fresh.take_dirty_options().is_none());
        fresh.on_data_received("abc");
        let fresh_snap = fresh.session.snapshot();
        assert!(fresh_snap.hmac_key.is_empty());
        assert_eq!(fresh_snap.digest, SHA256_ABC.to_ascii_uppercase());
    }

    #[test]
    fn restore_missing_and_illegal_algorithm_keeps_valid_uppercase() {
        let mut view = HashChecksumView::new();
        view.restore_options(&serde_json::json!({
            "algorithm": "Blake3",
            "uppercase": true
        }));
        assert!(view.take_dirty_options().is_none());
        assert_eq!(view.options.algorithm, HashAlgorithm::Md5);
        assert!(view.options.uppercase);
        view.on_data_received("abc");
        assert_eq!(view.session.snapshot().digest, MD5_ABC.to_ascii_uppercase());

        view.restore_options(&serde_json::json!({}));
        assert!(view.take_dirty_options().is_none());
        assert_eq!(view.options.algorithm, HashAlgorithm::Md5);
        assert!(!view.options.uppercase);
        view.on_data_received("abc");
        assert_eq!(view.session.snapshot().digest, MD5_ABC);
    }
}
