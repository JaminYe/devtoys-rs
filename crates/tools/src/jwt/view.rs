use serde::{Deserialize, Serialize};

use crate::options::{PersistedOptions, ToolOptions};
#[cfg(feature = "gui")]
use crate::slot::ToolView;
#[cfg(feature = "gui")]
use crate::ui;

use super::{
    claims_table, decode_jwt, encode_jwt, JwtAlgorithm, JwtDecodeOptions, JwtEncodeOptions,
    JwtError,
};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
enum JwtMode {
    #[default]
    Decode,
    Encode,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
struct JwtOptions {
    mode: JwtMode,
    algorithm: JwtAlgorithm,
    secret_is_base64: bool,
    validate_token: bool,
    validate_signature: bool,
    validate_issuer: bool,
    validate_audience: bool,
    validate_lifetime: bool,
    validate_actor: bool,
    add_default_time_claims: bool,
}

impl ToolOptions for JwtOptions {}

pub struct JwtView {
    options: PersistedOptions<JwtOptions>,
    token: String,
    payload: String,
    secret: String,
    issuer: String,
    audience: String,
    actor: String,
    expiration: String,
    header_out: String,
    payload_out: String,
    signature_out: String,
    token_out: String,
    claims: Vec<(String, String)>,
    error: Option<String>,
    #[cfg(feature = "gui")]
    verification_failed: bool,
}

impl JwtView {
    pub fn new() -> Self {
        Self {
            options: PersistedOptions::new(),
            token: String::new(),
            payload: String::new(),
            secret: String::new(),
            issuer: String::new(),
            audience: String::new(),
            actor: String::new(),
            expiration: String::new(),
            header_out: String::new(),
            payload_out: String::new(),
            signature_out: String::new(),
            token_out: String::new(),
            claims: Vec::new(),
            error: None,
            #[cfg(feature = "gui")]
            verification_failed: false,
        }
    }

    fn clear_error(&mut self) {
        self.error = None;
        #[cfg(feature = "gui")]
        {
            self.verification_failed = false;
        }
    }

    fn set_error(&mut self, err: &JwtError) {
        self.error = Some(err.to_string());
        #[cfg(feature = "gui")]
        {
            self.verification_failed = matches!(err, JwtError::VerificationFailed);
        }
    }

    #[cfg(feature = "gui")]
    fn display_error(&self) -> Option<&str> {
        if self.verification_failed {
            Some("签名无效")
        } else {
            self.error.as_deref()
        }
    }

    /// GUI 粘贴入口：原样写入密钥，不把 CR/LF 折叠成空格。
    fn apply_pasted_key(&mut self, key: &str) {
        self.secret = key.to_string();
        self.recompute();
    }

    fn recompute(&mut self) {
        match self.options.mode {
            JwtMode::Decode => self.decode_now(),
            JwtMode::Encode => self.encode_now(),
        }
    }

    fn decode_now(&mut self) {
        if self.token.trim().is_empty() {
            self.clear_error();
            self.header_out.clear();
            self.payload_out.clear();
            self.signature_out.clear();
            self.claims.clear();
            return;
        }
        let opts = JwtDecodeOptions {
            secret: optional_text(&self.secret),
            secret_is_base64: self.options.secret_is_base64,
            issuer: optional_text(&self.issuer),
            audience: optional_text(&self.audience),
            actor: optional_text(&self.actor),
            validate_token: self.options.validate_token,
            validate_signature: self.options.validate_signature,
            validate_issuer: self.options.validate_issuer,
            validate_audience: self.options.validate_audience,
            validate_lifetime: self.options.validate_lifetime,
            validate_actor: self.options.validate_actor,
        };
        match decode_jwt(&self.token, &opts) {
            Ok(decoded) => {
                self.clear_error();
                self.apply_decoded(decoded);
            }
            Err(err) => {
                self.set_error(&err);
                if matches!(err, JwtError::VerificationFailed) {
                    let mut peek = opts.clone();
                    peek.validate_token = false;
                    if let Ok(decoded) = decode_jwt(&self.token, &peek) {
                        self.apply_decoded(decoded);
                        return;
                    }
                }
                self.header_out.clear();
                self.payload_out.clear();
                self.signature_out.clear();
                self.claims.clear();
            }
        }
    }

    fn apply_decoded(&mut self, decoded: super::JwtDecoded) {
        self.claims = claims_table(&decoded.payload);
        self.header_out = decoded.header;
        self.payload_out = decoded.payload;
        self.signature_out = decoded.signature;
    }

    fn encode_now(&mut self) {
        if self.payload.trim().is_empty() {
            self.clear_error();
            self.token_out.clear();
            return;
        }
        let opts = JwtEncodeOptions {
            algorithm: self.options.algorithm,
            secret: self.secret.clone(),
            secret_is_base64: self.options.secret_is_base64,
            issuer: optional_text(&self.issuer),
            audience: optional_text(&self.audience),
            add_default_time_claims: self.options.add_default_time_claims,
            expiration_secs: parse_expiration(&self.expiration),
        };
        match encode_jwt(&self.payload, &opts) {
            Ok(token) => {
                self.clear_error();
                self.token_out = token;
            }
            Err(err) => {
                self.set_error(&err);
                self.token_out.clear();
            }
        }
    }
}

fn optional_text(value: &str) -> Option<String> {
    let trimmed = value.trim();
    if trimmed.is_empty() {
        None
    } else {
        Some(trimmed.to_string())
    }
}

fn parse_expiration(value: &str) -> Option<u64> {
    let trimmed = value.trim();
    if trimmed.is_empty() {
        None
    } else {
        trimmed.parse().ok()
    }
}

#[cfg(feature = "gui")]
fn key_edit(ui: &mut egui::Ui, text: &mut String) -> bool {
    // PEM 含换行；TextEdit::singleline 会把 CR/LF 换成空格，严格 PEM 解码失败。
    ui.add(
        egui::TextEdit::multiline(text)
            .id_salt("jwt-secret")
            .hint_text("密钥")
            .desired_width(f32::INFINITY)
            .desired_rows(6)
            .font(egui::TextStyle::Monospace),
    )
    .changed()
}

#[cfg(feature = "gui")]
fn split_3(
    ui: &mut egui::Ui,
    a: impl FnOnce(&mut egui::Ui),
    b: impl FnOnce(&mut egui::Ui),
    c: impl FnOnce(&mut egui::Ui),
) {
    let spacing = 12.0;
    let total = ui.available_size();
    let w = ((total.x - spacing * 2.0) / 3.0).max(80.0);
    ui.horizontal(|ui| {
        ui.set_min_height(total.y);
        ui.allocate_ui(egui::vec2(w, total.y), a);
        ui.add_space(spacing);
        ui.allocate_ui(egui::vec2(w, total.y), b);
        ui.add_space(spacing);
        ui.allocate_ui(egui::vec2(w, total.y), c);
    });
}

#[cfg(feature = "gui")]
impl ToolView for JwtView {
    fn ui(&mut self, ui: &mut egui::Ui) {
        let mut dirty = false;
        ui.horizontal_wrapped(|ui| {
            dirty |= self.options.update(|opts| {
                if ui::toggle(ui, opts.mode == JwtMode::Decode, "解码").clicked() {
                    opts.mode = JwtMode::Decode;
                }
                if ui::toggle(ui, opts.mode == JwtMode::Encode, "编码").clicked() {
                    opts.mode = JwtMode::Encode;
                }
                ui.checkbox(&mut opts.secret_is_base64, "Base64 密钥");
            });
            ui::copy_button(
                ui,
                self.error.is_none().then_some(match self.options.mode {
                    JwtMode::Decode => self.token.as_str(),
                    JwtMode::Encode => self.token_out.as_str(),
                }),
            );
        });
        if let Some(err) = self.display_error() {
            ui::error_label(ui, Some(err));
        } else if self.options.validate_token && !self.token.trim().is_empty() {
            ui.colored_label(ui::success(ui), "签名有效");
        }
        dirty |= key_edit(ui, &mut self.secret);
        ui.columns(2, |cols| {
            dirty |= ui::singleline(&mut cols[0], "jwt-iss", &mut self.issuer, "签发者 iss");
            dirty |= ui::singleline(&mut cols[1], "jwt-aud", &mut self.audience, "受众 aud");
        });
        match self.options.mode {
            JwtMode::Decode => {
                dirty |= self.options.update(|opts| {
                    ui.checkbox(&mut opts.validate_token, "验证签名");
                    ui.add_enabled_ui(opts.validate_token, |ui| {
                        ui.horizontal_wrapped(|ui| {
                            ui.checkbox(&mut opts.validate_signature, "签名密钥");
                            ui.checkbox(&mut opts.validate_issuer, "签发者");
                            ui.checkbox(&mut opts.validate_audience, "受众");
                            ui.checkbox(&mut opts.validate_lifetime, "有效期");
                            ui.checkbox(&mut opts.validate_actor, "actor");
                        });
                    });
                });
                dirty |= ui::singleline(ui, "jwt-actor", &mut self.actor, "Actor");
                let avail = ui.available_size();
                let token_h = 120.0;
                ui.allocate_ui(egui::vec2(avail.x, token_h), |ui| {
                    dirty |= ui::labeled_code(
                        ui,
                        "Token",
                        "jwt-token",
                        &mut self.token,
                        "粘贴 Token",
                        true,
                    );
                });
                if dirty {
                    self.recompute();
                }
                split_3(
                    ui,
                    |ui| {
                        ui::labeled_code(
                            ui,
                            "头部 (Header)",
                            "jwt-header",
                            &mut self.header_out,
                            "头部",
                            false,
                        );
                    },
                    |ui| {
                        let avail = ui.available_size();
                        let json_h = (avail.y * 0.55).max(80.0);
                        ui.allocate_ui(egui::vec2(avail.x, json_h), |ui| {
                            ui::labeled_code(
                                ui,
                                "载荷 (Payload)",
                                "jwt-payload-out",
                                &mut self.payload_out,
                                "载荷",
                                false,
                            );
                        });
                        ui.label("声明");
                        egui::ScrollArea::vertical()
                            .id_salt("jwt-claims-scroll")
                            .show(ui, |ui| {
                                egui::Grid::new("jwt-claims")
                                    .num_columns(2)
                                    .striped(true)
                                    .min_col_width(48.0)
                                    .show(ui, |ui| {
                                        ui.strong("名称");
                                        ui.strong("值");
                                        ui.end_row();
                                        for (name, value) in &self.claims {
                                            ui.label(name);
                                            ui.monospace(value);
                                            ui.end_row();
                                        }
                                    });
                            });
                    },
                    |ui| {
                        ui::labeled_code(
                            ui,
                            "签名 (Signature)",
                            "jwt-sig",
                            &mut self.signature_out,
                            "签名",
                            false,
                        );
                    },
                );
            }
            JwtMode::Encode => {
                dirty |= self.options.update(|opts| {
                    ui.horizontal_wrapped(|ui| {
                        for alg in JwtAlgorithm::ALL {
                            if ui::toggle(ui, opts.algorithm == alg, alg.as_str()).clicked() {
                                opts.algorithm = alg;
                            }
                        }
                    });
                    ui.checkbox(&mut opts.add_default_time_claims, "默认时间声明");
                });
                dirty |= ui::singleline(ui, "jwt-exp", &mut self.expiration, "过期秒数");
                let avail = ui.available_size();
                let token_h = 100.0;
                ui.allocate_ui(egui::vec2(avail.x, (avail.y - token_h).max(80.0)), |ui| {
                    dirty |= ui::labeled_code(
                        ui,
                        "载荷 (Payload)",
                        "jwt-payload",
                        &mut self.payload,
                        "Payload JSON",
                        true,
                    );
                });
                if dirty {
                    self.recompute();
                }
                ui.allocate_ui(egui::vec2(avail.x, token_h), |ui| {
                    ui::labeled_code(
                        ui,
                        "Token",
                        "jwt-token-out",
                        &mut self.token_out,
                        "Token",
                        false,
                    );
                });
            }
        }
    }

    fn on_data_received(&mut self, _: &str) {}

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
    use super::super::helper::{
        ES512_INDEPENDENT_TOKEN, ES512_PRIVATE_PKCS8, ES512_PRIVATE_SEC1, ES512_PUBLIC,
        HS256_SECRET, HS256_TOKEN,
    };
    use super::*;
    #[cfg(feature = "gui")]
    use crate::slot::ToolView;

    fn pem_crlf(pem: &str) -> String {
        pem.replace('\n', "\r\n")
    }

    fn enable_signature_checks(view: &mut JwtView) {
        view.options.update(|opts| {
            opts.validate_token = true;
            opts.validate_signature = true;
        });
    }

    #[test]
    fn apply_pasted_key_keeps_lf_and_crlf() {
        let mut view = JwtView::new();
        view.apply_pasted_key(ES512_PRIVATE_SEC1);
        assert!(view.secret.contains('\n'), "pasted PEM must keep LF");
        assert!(
            !view.secret.contains("-----BEGIN EC PRIVATE KEY----- MIHc"),
            "must not collapse PEM newlines to spaces"
        );

        let crlf = pem_crlf(ES512_PUBLIC);
        view.apply_pasted_key(&crlf);
        assert!(view.secret.contains("\r\n"));
        assert!(view.secret.contains("-----BEGIN PUBLIC KEY-----"));
    }

    #[test]
    fn pasted_multiline_pem_signs_and_verifies() {
        let mut view = JwtView::new();
        view.options.update(|opts| {
            opts.mode = JwtMode::Encode;
            opts.algorithm = JwtAlgorithm::Es512;
        });
        view.payload = r#"{"sub":"1"}"#.into();
        view.apply_pasted_key(ES512_PRIVATE_SEC1);
        assert_eq!(view.error, None);
        assert!(!view.token_out.is_empty());
        let lf_token = view.token_out.clone();

        view.apply_pasted_key(&pem_crlf(ES512_PRIVATE_SEC1));
        assert_eq!(view.error, None);
        assert!(!view.token_out.is_empty());

        view.apply_pasted_key(&pem_crlf(ES512_PRIVATE_PKCS8));
        assert_eq!(view.error, None);
        let pkcs8_token = view.token_out.clone();

        view.options.update(|opts| {
            opts.mode = JwtMode::Decode;
        });
        view.token = lf_token;
        enable_signature_checks(&mut view);
        view.apply_pasted_key(&pem_crlf(ES512_PUBLIC));
        assert_eq!(view.error, None);
        assert!(view.header_out.contains("ES512"));
        assert!(view.payload_out.contains("\"sub\""));
        assert!(!view.error.as_deref().unwrap_or("").contains("BEGIN"));

        view.token = pkcs8_token;
        view.apply_pasted_key(ES512_PUBLIC);
        assert_eq!(view.error, None);
        assert!(view.header_out.contains("ES512"));

        view.token = ES512_INDEPENDENT_TOKEN.to_string();
        view.apply_pasted_key(&pem_crlf(ES512_PUBLIC));
        assert_eq!(view.error, None);
        assert!(view.payload_out.contains("es512-vector"));
    }

    #[test]
    fn hmac_text_and_base64_keys_still_work() {
        let mut view = JwtView::new();
        view.options.update(|opts| {
            opts.mode = JwtMode::Encode;
            opts.algorithm = JwtAlgorithm::Hs256;
        });
        view.payload = r#"{"sub":"1"}"#.into();
        view.apply_pasted_key("secret");
        assert_eq!(view.error, None);
        let token = view.token_out.clone();
        assert!(!token.is_empty());

        view.options.update(|opts| {
            opts.mode = JwtMode::Decode;
        });
        view.token = token.clone();
        enable_signature_checks(&mut view);
        view.apply_pasted_key("secret");
        assert_eq!(view.error, None);
        assert!(view.header_out.contains("HS256"));
        assert!(view.payload_out.contains("\"sub\""));

        view.options.update(|opts| {
            opts.mode = JwtMode::Encode;
            opts.secret_is_base64 = true;
        });
        view.apply_pasted_key("c2VjcmV0");
        assert_eq!(view.error, None);
        assert_eq!(
            view.token_out, token,
            "Base64 of 'secret' must match the text HMAC key"
        );

        view.options.update(|opts| {
            opts.mode = JwtMode::Decode;
        });
        view.token = token;
        enable_signature_checks(&mut view);
        view.apply_pasted_key("c2VjcmV0");
        assert_eq!(view.error, None);
        assert!(view.header_out.contains("HS256"));
    }

    #[test]
    fn decode_without_key_differs_from_verified_with_key() {
        let mut view = JwtView::new();
        view.options.update(|opts| {
            opts.mode = JwtMode::Encode;
            opts.algorithm = JwtAlgorithm::Es512;
        });
        view.payload = r#"{"sub":"1"}"#.into();
        view.apply_pasted_key(ES512_PRIVATE_SEC1);
        let token = view.token_out.clone();

        view.options.update(|opts| {
            opts.mode = JwtMode::Decode;
        });
        view.token = token;
        view.apply_pasted_key("");
        assert_eq!(view.error, None);
        assert!(view.header_out.contains("ES512"));
        let unverified = view.payload_out.clone();
        assert!(unverified.contains("\"sub\""));
        assert!(!view.claims.is_empty());

        enable_signature_checks(&mut view);
        view.apply_pasted_key(ES512_PUBLIC);
        assert_eq!(view.error, None);
        assert_eq!(view.payload_out, unverified);

        let bad = "-----BEGIN PUBLIC KEY-----\nnot-a-real-key\n-----END PUBLIC KEY-----";
        view.apply_pasted_key(bad);
        assert_eq!(view.error.as_deref(), Some("非法密钥"));
        let message = view.error.clone().unwrap();
        assert!(!message.contains(bad));
        assert!(!message.contains("not-a-real-key"));
        assert!(!message.contains("BEGIN"));
        assert!(view.payload_out.is_empty());
        assert!(view.claims.is_empty());
    }

    #[test]
    fn decode_fills_claims_table_from_fixed_token() {
        let mut view = JwtView::new();
        view.token = HS256_TOKEN.into();
        view.apply_pasted_key("wrong");
        assert_eq!(view.error, None);
        assert_eq!(
            view.claims,
            vec![
                ("sub".into(), "1234567890".into()),
                ("name".into(), "John Doe".into()),
                ("iat".into(), "1516239022".into()),
            ]
        );

        enable_signature_checks(&mut view);
        view.apply_pasted_key("wrong");
        assert_eq!(view.error.as_deref(), Some("校验失败"));
        #[cfg(feature = "gui")]
        assert_eq!(view.display_error(), Some("签名无效"));
        assert_eq!(
            view.claims,
            vec![
                ("sub".into(), "1234567890".into()),
                ("name".into(), "John Doe".into()),
                ("iat".into(), "1516239022".into()),
            ]
        );
        assert!(view.payload_out.contains("\"sub\""));

        view.apply_pasted_key(HS256_SECRET);
        assert_eq!(view.error, None);
        assert_eq!(view.claims[0], ("sub".into(), "1234567890".into()));
    }

    #[cfg(feature = "gui")]
    const SECRET: &str = "unit-test-secret";
    #[cfg(feature = "gui")]
    const PAYLOAD: &str = r#"{"sub":"persist-1"}"#;

    #[cfg(feature = "gui")]
    fn assert_no_sensitive(value: &serde_json::Value) {
        for key in [
            "secret",
            "token",
            "payload",
            "issuer",
            "audience",
            "actor",
            "expiration",
            "token_out",
            "header_out",
            "payload_out",
            "signature_out",
            "claims",
            "input",
            "output",
        ] {
            assert!(value.get(key).is_none(), "unexpected key {key}");
        }
    }

    #[cfg(feature = "gui")]
    #[test]
    fn dirty_options_emit_non_sensitive_switches_only() {
        let mut view = JwtView::new();
        assert!(view.take_dirty_options().is_none());
        view.secret = SECRET.into();
        view.token = "header.payload.sig".into();
        view.payload = PAYLOAD.into();
        view.issuer = "iss-claim".into();
        view.audience = "aud-claim".into();
        view.actor = "act-claim".into();
        view.expiration = "3600".into();
        view.token_out = "should-not-persist-token".into();
        assert!(view.options.update(|opts| {
            opts.mode = JwtMode::Encode;
            opts.algorithm = JwtAlgorithm::Hs384;
            opts.secret_is_base64 = true;
            opts.validate_token = true;
            opts.validate_signature = true;
            opts.validate_issuer = true;
            opts.validate_audience = true;
            opts.validate_lifetime = true;
            opts.validate_actor = true;
            opts.add_default_time_claims = true;
        }));
        let value = view.take_dirty_options().expect("dirty options exported");
        assert_eq!(
            value,
            serde_json::json!({
                "mode": "encode",
                "algorithm": "HS384",
                "secret_is_base64": true,
                "validate_token": true,
                "validate_signature": true,
                "validate_issuer": true,
                "validate_audience": true,
                "validate_lifetime": true,
                "validate_actor": true,
                "add_default_time_claims": true,
            })
        );
        assert_no_sensitive(&value);
        let dumped = value.to_string();
        assert!(!dumped.contains(SECRET));
        assert!(!dumped.contains("persist-1"));
        assert!(!dumped.contains("iss-claim"));
        assert!(!dumped.contains("should-not-persist"));
        assert!(view.take_dirty_options().is_none());
    }

    #[cfg(feature = "gui")]
    #[test]
    fn restore_legacy_encode_and_decode_options_then_executes() {
        let mut view = JwtView::new();
        view.restore_options(&serde_json::json!({
            "mode": "encode",
            "algorithm": "HS384",
            "secret_is_base64": false,
            "add_default_time_claims": false
        }));
        assert!(view.take_dirty_options().is_none());
        assert_eq!(view.options.mode, JwtMode::Encode);
        assert_eq!(view.options.algorithm, JwtAlgorithm::Hs384);
        view.payload = PAYLOAD.into();
        view.apply_pasted_key(SECRET);
        assert_eq!(view.error, None);
        let expected = encode_jwt(
            PAYLOAD,
            &JwtEncodeOptions {
                algorithm: JwtAlgorithm::Hs384,
                secret: SECRET.into(),
                ..JwtEncodeOptions::default()
            },
        )
        .unwrap();
        assert_eq!(view.token_out, expected);

        view.restore_options(&serde_json::json!({
            "mode": "encode",
            "add_default_time_claims": true
        }));
        assert!(view.options.add_default_time_claims);
        assert_eq!(view.error, None);
        let decoded = decode_jwt(&view.token_out, &JwtDecodeOptions::default()).unwrap();
        assert!(decoded.payload.contains("\"iat\""), "{}", decoded.payload);
        assert!(decoded.payload.contains("\"exp\""), "{}", decoded.payload);

        let token = encode_jwt(
            PAYLOAD,
            &JwtEncodeOptions {
                algorithm: JwtAlgorithm::Hs256,
                secret: SECRET.into(),
                ..JwtEncodeOptions::default()
            },
        )
        .unwrap();
        view.token = token;
        view.secret = SECRET.into();
        view.restore_options(&serde_json::json!({
            "mode": "decode",
            "algorithm": "HS256",
            "validate_token": true,
            "validate_lifetime": true
        }));
        assert_eq!(view.error.as_deref(), Some("校验失败"));
        assert!(view.payload_out.contains("persist-1"));

        view.restore_options(&serde_json::json!({
            "mode": "decode",
            "validate_token": true,
            "validate_signature": true,
            "validate_lifetime": false
        }));
        assert_eq!(view.error, None);
        assert!(view.payload_out.contains("persist-1"));
    }

    #[cfg(feature = "gui")]
    #[test]
    fn restore_ignores_sensitive_fields_and_falls_back_single_illegal_algorithm() {
        let mut view = JwtView::new();
        view.secret = "keep-secret".into();
        view.payload = "keep-payload".into();
        view.token = "keep.token.sig".into();
        view.issuer = "keep-iss".into();
        view.restore_options(&serde_json::json!({
            "mode": "encode",
            "algorithm": "HS1024",
            "secret_is_base64": true,
            "secret": "injected-secret",
            "token": "a.b.c",
            "payload": PAYLOAD,
            "issuer": "injected-iss",
            "audience": "injected-aud"
        }));
        assert!(view.take_dirty_options().is_none());
        assert_eq!(view.options.mode, JwtMode::Encode);
        assert_eq!(view.options.algorithm, JwtAlgorithm::Hs256);
        assert!(view.options.secret_is_base64);
        assert_eq!(view.secret, "keep-secret");
        assert_eq!(view.payload, "keep-payload");
        assert_eq!(view.token, "keep.token.sig");
        assert_eq!(view.issuer, "keep-iss");
        assert!(view.audience.is_empty());
    }
}
