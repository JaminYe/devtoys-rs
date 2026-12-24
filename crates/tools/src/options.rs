//! Typed non-sensitive tool option persistence and dirty tracking.

use std::ops::Deref;

use serde::de::DeserializeOwned;
use serde::Serialize;

/// 非敏感工具选项契约。
///
/// 实现此 trait 的类型只能包含非敏感配置字段，从类型层面隔离用户输入、密钥、令牌、
/// 文件路径和生成结果等敏感数据。
pub trait ToolOptions: Clone + Default + PartialEq + Serialize + DeserializeOwned {
    /// 反序列化或变更后执行跨字段/取值边界归一化；默认无额外约束。
    fn normalize(&mut self) {}
}

/// 将选项归一化后编码为 JSON 对象值。
pub fn encode<T: ToolOptions>(options: &T) -> serde_json::Value {
    let mut normalized = options.clone();
    normalized.normalize();
    serde_json::to_value(&normalized).unwrap_or_else(|_| serde_json::json!({}))
}

/// 单字段宽容反序列化：
/// - 顶层非 JSON 对象 → 回退归一化后的默认值
/// - 缺失字段 → 回退该字段默认值
/// - 单个字段类型错误、枚举非法或为 `null` → 仅该字段回退默认值，其余合法字段正常恢复
/// - 未知字段 → 静默忽略
/// - 最终执行 [`ToolOptions::normalize`]
pub fn decode_tolerant<T: ToolOptions>(value: &serde_json::Value) -> T {
    let Some(input_map) = value.as_object() else {
        let mut defaults = T::default();
        defaults.normalize();
        return defaults;
    };

    if let Ok(mut parsed) = serde_json::from_value::<T>(value.clone()) {
        parsed.normalize();
        return parsed;
    }

    let mut defaults = T::default();
    defaults.normalize();
    let Ok(serde_json::Value::Object(default_map)) = serde_json::to_value(&defaults) else {
        return defaults;
    };

    let mut merged = default_map.clone();
    for (key, default_field) in &default_map {
        let Some(candidate) = input_map.get(key) else {
            continue;
        };
        if candidate == default_field {
            continue;
        }
        let mut probe = default_map.clone();
        probe.insert(key.clone(), candidate.clone());
        if serde_json::from_value::<T>(serde_json::Value::Object(probe)).is_ok() {
            merged.insert(key.clone(), candidate.clone());
        }
    }

    let mut parsed =
        serde_json::from_value::<T>(serde_json::Value::Object(merged)).unwrap_or(defaults);
    parsed.normalize();
    parsed
}

/// 带脏变更追踪的非敏感工具选项容器。
///
/// 只提供只读 `Deref` 与受控修改入口（[`Self::update`] / [`Self::restore`]），
/// 防止绕过脏追踪的修改，并保证非脏渲染帧不重复序列化 JSON。
#[derive(Clone, Debug)]
pub struct PersistedOptions<T: ToolOptions> {
    value: T,
    dirty: bool,
}

impl<T: ToolOptions> Default for PersistedOptions<T> {
    fn default() -> Self {
        Self::new()
    }
}

impl<T: ToolOptions> Deref for PersistedOptions<T> {
    type Target = T;

    fn deref(&self) -> &Self::Target {
        &self.value
    }
}

impl<T: ToolOptions> PersistedOptions<T> {
    pub fn new() -> Self {
        let mut value = T::default();
        value.normalize();
        Self {
            value,
            dirty: false,
        }
    }

    pub fn get(&self) -> &T {
        &self.value
    }

    pub fn is_dirty(&self) -> bool {
        self.dirty
    }

    /// 受控更新选项：自动归一化，仅在实际值变更时置脏并返回 `true`。
    pub fn update(&mut self, f: impl FnOnce(&mut T)) -> bool {
        let mut next = self.value.clone();
        f(&mut next);
        next.normalize();
        if next == self.value {
            return false;
        }
        self.value = next;
        self.dirty = true;
        true
    }

    /// 宽容恢复已落盘选项，并清除脏标记（恢复本身不触发回写）。
    pub fn restore(&mut self, value: &serde_json::Value) {
        self.value = decode_tolerant(value);
        self.dirty = false;
    }

    /// 若存在未落盘变更则消费脏标记并编码为 JSON；否则返回 `None`（不构建 JSON）。
    pub fn take_dirty(&mut self) -> Option<serde_json::Value> {
        if !self.dirty {
            return None;
        }
        self.dirty = false;
        Some(encode(&self.value))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Indentation;
    use serde::{Deserialize, Serialize};

    #[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
    #[serde(default)]
    struct SampleOptions {
        indent: Indentation,
        enabled: bool,
        count: usize,
        label: String,
    }

    impl Default for SampleOptions {
        fn default() -> Self {
            Self {
                indent: Indentation::TwoSpaces,
                enabled: true,
                count: 5,
                label: "default".into(),
            }
        }
    }

    impl ToolOptions for SampleOptions {
        fn normalize(&mut self) {
            if self.count == 0 {
                self.count = 1;
            }
            if self.label.trim().is_empty() {
                self.label = "default".into();
            }
        }
    }

    /// Struct intentionally missing `#[serde(default)]` to prove tolerant decode still works.
    #[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
    struct StrictStructOptions {
        indent: Indentation,
        sort: bool,
    }

    impl ToolOptions for StrictStructOptions {}

    #[test]
    fn roundtrip_valid_options() {
        let original = SampleOptions {
            indent: Indentation::FourSpaces,
            enabled: false,
            count: 12,
            label: "custom".into(),
        };
        let json = encode(&original);
        assert_eq!(
            json,
            serde_json::json!({
                "indent": "four_spaces",
                "enabled": false,
                "count": 12,
                "label": "custom",
            })
        );
        let decoded: SampleOptions = decode_tolerant(&json);
        assert_eq!(decoded, original);
    }

    #[test]
    fn missing_fields_fall_back_to_struct_defaults() {
        let decoded: SampleOptions = decode_tolerant(&serde_json::json!({
            "indent": "one_tab"
        }));
        assert_eq!(decoded.indent, Indentation::OneTab);
        assert!(decoded.enabled, "non-false default must be preserved");
        assert_eq!(decoded.count, 5);
        assert_eq!(decoded.label, "default");

        // Even without #[serde(default)] on the struct, missing fields fall back cleanly.
        let strict: StrictStructOptions = decode_tolerant(&serde_json::json!({
            "sort": true
        }));
        assert_eq!(strict.indent, Indentation::TwoSpaces);
        assert!(strict.sort);
    }

    #[test]
    fn single_invalid_enum_field_falls_back_without_breaking_other_fields() {
        let decoded: SampleOptions = decode_tolerant(&serde_json::json!({
            "indent": "eight_spaces",
            "enabled": false,
            "count": 9,
            "label": "kept"
        }));
        assert_eq!(decoded.indent, Indentation::TwoSpaces);
        assert!(!decoded.enabled);
        assert_eq!(decoded.count, 9);
        assert_eq!(decoded.label, "kept");
    }

    #[test]
    fn single_wrong_type_or_null_field_falls_back_without_breaking_other_fields() {
        let decoded: SampleOptions = decode_tolerant(&serde_json::json!({
            "indent": 42,
            "enabled": "not-a-bool",
            "count": -3,
            "label": "survives"
        }));
        assert_eq!(decoded.indent, Indentation::TwoSpaces);
        assert!(decoded.enabled);
        assert_eq!(decoded.count, 5);
        assert_eq!(decoded.label, "survives");

        let null_field: SampleOptions = decode_tolerant(&serde_json::json!({
            "indent": null,
            "enabled": false,
            "count": 7,
            "label": null
        }));
        assert_eq!(null_field.indent, Indentation::TwoSpaces);
        assert!(!null_field.enabled);
        assert_eq!(null_field.count, 7);
        assert_eq!(null_field.label, "default");
    }

    #[test]
    fn unknown_and_sensitive_fields_are_silently_ignored() {
        let decoded: SampleOptions = decode_tolerant(&serde_json::json!({
            "indent": "minified",
            "enabled": false,
            "input": "super-secret-payload",
            "hmac": "private-key",
            "path": "C:\\Users\\secret\\file.txt",
            "legacy_flag": true
        }));
        assert_eq!(decoded.indent, Indentation::Minified);
        assert!(!decoded.enabled);
        let reencoded = encode(&decoded);
        assert!(reencoded.get("input").is_none());
        assert!(reencoded.get("hmac").is_none());
        assert!(reencoded.get("path").is_none());
        assert!(reencoded.get("legacy_flag").is_none());
    }

    #[test]
    fn non_object_json_falls_back_to_defaults() {
        for bad in [
            serde_json::Value::Null,
            serde_json::json!(123),
            serde_json::json!("bad"),
            serde_json::json!([1, 2, 3]),
            serde_json::json!(true),
        ] {
            let decoded: SampleOptions = decode_tolerant(&bad);
            assert_eq!(decoded, SampleOptions::default());
        }
    }

    #[test]
    fn normalize_applies_after_decode_encode_and_update() {
        let decoded: SampleOptions = decode_tolerant(&serde_json::json!({
            "count": 0,
            "label": "   "
        }));
        assert_eq!(decoded.count, 1);
        assert_eq!(decoded.label, "default");

        let unnormalized = SampleOptions {
            count: 0,
            label: "".into(),
            ..SampleOptions::default()
        };
        let encoded = encode(&unnormalized);
        assert_eq!(encoded["count"], 1);
        assert_eq!(encoded["label"], "default");
    }

    #[test]
    fn persisted_options_only_emits_json_when_dirty() {
        let mut state = PersistedOptions::<SampleOptions>::new();
        assert!(!state.is_dirty());
        assert!(state.take_dirty().is_none());

        // No-op update does not mark dirty
        assert!(!state.update(|opts| {
            opts.indent = Indentation::TwoSpaces;
        }));
        assert!(!state.is_dirty());
        assert!(state.take_dirty().is_none());

        // Real change marks dirty and emits once
        assert!(state.update(|opts| {
            opts.indent = Indentation::OneTab;
            opts.count = 0; // normalized to 1
        }));
        assert!(state.is_dirty());
        assert_eq!(state.indent, Indentation::OneTab);
        assert_eq!(state.count, 1);

        let exported = state.take_dirty().expect("dirty options exported");
        assert_eq!(exported["indent"], "one_tab");
        assert_eq!(exported["count"], 1);
        assert!(!state.is_dirty());
        assert!(state.take_dirty().is_none());
    }

    #[test]
    fn restore_updates_value_tolerantly_and_clears_dirty() {
        let mut state = PersistedOptions::<SampleOptions>::new();
        state.update(|opts| opts.enabled = false);
        assert!(state.is_dirty());

        state.restore(&serde_json::json!({
            "indent": "eight_spaces",
            "enabled": false,
            "count": 42
        }));
        assert!(!state.is_dirty());
        assert!(state.take_dirty().is_none());
        assert_eq!(state.indent, Indentation::TwoSpaces);
        assert!(!state.enabled);
        assert_eq!(state.count, 42);

        // Restoring empty object resets to defaults and remains clean
        state.restore(&serde_json::json!({}));
        assert!(!state.is_dirty());
        assert_eq!(*state, SampleOptions::default());
    }
}
