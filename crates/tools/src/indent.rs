use serde::{Deserialize, Serialize};

/// Shared indentation for JSON / YAML / SQL / XML formatters.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Indentation {
    #[default]
    TwoSpaces,
    FourSpaces,
    OneTab,
    Minified,
}

impl Indentation {
    /// All four indentation modes (JSON / SQL / XML and YAML→JSON).
    pub const ALL: [Self; 4] = [
        Self::TwoSpaces,
        Self::FourSpaces,
        Self::OneTab,
        Self::Minified,
    ];

    /// Space-only indentation modes (JSON→YAML).
    pub const SPACES_ONLY: [Self; 2] = [Self::TwoSpaces, Self::FourSpaces];

    pub fn label(self) -> &'static str {
        match self {
            Self::TwoSpaces => "2 个空格",
            Self::FourSpaces => "4 个空格",
            Self::OneTab => "1 个制表符",
            Self::Minified => "压缩",
        }
    }

    /// Indent bytes for pretty printers. `None` means minify.
    pub fn as_bytes(self) -> Option<&'static [u8]> {
        match self {
            Self::TwoSpaces => Some(b"  "),
            Self::FourSpaces => Some(b"    "),
            Self::OneTab => Some(b"\t"),
            Self::Minified => None,
        }
    }

    /// 共享缩进按钮组：仅渲染 `choices` 指定的变体，切换至不同项时更新 `indent` 并返回 `true`。
    #[cfg(feature = "gui")]
    pub fn selector(ui: &mut egui::Ui, indent: &mut Self, choices: &[Self]) -> bool {
        let mut changed = false;
        for &choice in choices {
            if crate::ui::toggle(ui, *indent == choice, choice.label()).clicked()
                && *indent != choice
            {
                *indent = choice;
                changed = true;
            }
        }
        changed
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn snake_case_serde_roundtrip_matches_persisted_format() {
        let cases = [
            (Indentation::TwoSpaces, "two_spaces"),
            (Indentation::FourSpaces, "four_spaces"),
            (Indentation::OneTab, "one_tab"),
            (Indentation::Minified, "minified"),
        ];
        for (variant, expected) in cases {
            let encoded = serde_json::to_value(variant).unwrap();
            assert_eq!(encoded, serde_json::Value::String(expected.to_string()));
            let decoded: Indentation = serde_json::from_value(encoded).unwrap();
            assert_eq!(decoded, variant);
        }
    }

    #[test]
    fn serde_rejects_unknown_and_legacy_pascal_case_strings() {
        for invalid in [
            "TwoSpaces",
            "FourSpaces",
            "OneTab",
            "Minified",
            "eight_spaces",
            "",
        ] {
            let result = serde_json::from_value::<Indentation>(serde_json::json!(invalid));
            assert!(result.is_err(), "expected error for {invalid:?}");
        }
    }

    #[test]
    fn bytes_and_labels_cover_all_variants() {
        assert_eq!(Indentation::TwoSpaces.as_bytes(), Some(&b"  "[..]));
        assert_eq!(Indentation::FourSpaces.as_bytes(), Some(&b"    "[..]));
        assert_eq!(Indentation::OneTab.as_bytes(), Some(&b"\t"[..]));
        assert_eq!(Indentation::Minified.as_bytes(), None);

        assert_eq!(Indentation::TwoSpaces.label(), "2 个空格");
        assert_eq!(Indentation::FourSpaces.label(), "4 个空格");
        assert_eq!(Indentation::OneTab.label(), "1 个制表符");
        assert_eq!(Indentation::Minified.label(), "压缩");
    }
}

#[cfg(all(test, feature = "gui"))]
mod gui_tests {
    use super::*;

    fn click_events(pos: egui::Pos2) -> Vec<egui::Event> {
        vec![
            egui::Event::PointerMoved(pos),
            egui::Event::PointerButton {
                pos,
                button: egui::PointerButton::Primary,
                pressed: true,
                modifiers: egui::Modifiers::default(),
            },
            egui::Event::PointerButton {
                pos,
                button: egui::PointerButton::Primary,
                pressed: false,
                modifiers: egui::Modifiers::default(),
            },
        ]
    }

    fn label_center(out: &egui::FullOutput, label: &str) -> Option<egui::Pos2> {
        out.shapes.iter().find_map(|shape| match &shape.shape {
            egui::Shape::Text(text) if text.galley.text() == label => {
                Some(text.pos + text.galley.size() * 0.5)
            }
            _ => None,
        })
    }

    #[test]
    fn selector_updates_only_when_clicking_different_choice() {
        let ctx = egui::Context::default();
        let mut indent = Indentation::TwoSpaces;

        let mut changed = false;
        let mut out1 = ctx.run_ui(egui::RawInput::default(), |ui| {
            ui.horizontal(|ui| {
                changed = Indentation::selector(ui, &mut indent, &Indentation::ALL);
            });
        });
        out1.textures_delta.clear();
        assert!(!changed);
        let four_pos = label_center(&out1, "4 个空格").expect("4 个空格 button");

        let mut out2 = ctx.run_ui(
            egui::RawInput {
                events: click_events(four_pos),
                ..Default::default()
            },
            |ui| {
                ui.horizontal(|ui| {
                    changed = Indentation::selector(ui, &mut indent, &Indentation::ALL);
                });
            },
        );
        out2.textures_delta.clear();
        assert!(changed);
        assert_eq!(indent, Indentation::FourSpaces);

        // Clicking already-selected choice is a no-op
        let mut out3 = ctx.run_ui(
            egui::RawInput {
                events: click_events(four_pos),
                ..Default::default()
            },
            |ui| {
                ui.horizontal(|ui| {
                    changed = Indentation::selector(ui, &mut indent, &Indentation::ALL);
                });
            },
        );
        out3.textures_delta.clear();
        assert!(!changed);
        assert_eq!(indent, Indentation::FourSpaces);
    }

    #[test]
    fn selector_spaces_only_hides_tab_and_minified() {
        let ctx = egui::Context::default();
        let mut indent = Indentation::TwoSpaces;

        let mut out = ctx.run_ui(egui::RawInput::default(), |ui| {
            ui.horizontal(|ui| {
                Indentation::selector(ui, &mut indent, &Indentation::SPACES_ONLY);
            });
        });
        out.textures_delta.clear();

        assert!(label_center(&out, "2 个空格").is_some());
        assert!(label_center(&out, "4 个空格").is_some());
        assert!(label_center(&out, "1 个制表符").is_none());
        assert!(label_center(&out, "压缩").is_none());
    }
}
