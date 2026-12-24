//! Framework-agnostic syntax highlighting deep module.
//!
//! Process-wide syntect assets (`SyntaxSet` and dark/light `Theme`s) are loaded
//! lazily once and shared by all callers (code editors, Markdown preview, tests).

use std::sync::LazyLock;

use syntect::easy::HighlightLines;
use syntect::highlighting::{Theme, ThemeSet};
use syntect::parsing::{SyntaxReference, SyntaxSet};
use syntect::util::LinesWithEndings;

struct ThemePair {
    dark: Theme,
    light: Theme,
}

static SYNTAX_SET: LazyLock<SyntaxSet> = LazyLock::new(SyntaxSet::load_defaults_newlines);

static THEMES: LazyLock<ThemePair> = LazyLock::new(|| {
    let mut themes = ThemeSet::load_defaults().themes;
    let dark = themes
        .remove("base16-ocean.dark")
        .or_else(|| themes.remove("Solarized (dark)"))
        .or_else(|| themes.values().next().cloned())
        .expect("syntect default theme");
    let light = themes
        .remove("InspiredGitHub")
        .or_else(|| themes.remove("Solarized (light)"))
        .or_else(|| themes.values().next().cloned())
        .unwrap_or_else(|| dark.clone());
    ThemePair { dark, light }
});

fn theme_for(dark: bool) -> &'static Theme {
    if dark {
        &THEMES.dark
    } else {
        &THEMES.light
    }
}

fn resolve_syntax(lang: &str) -> Option<&'static SyntaxReference> {
    let trimmed = lang.trim();
    if trimmed.is_empty() {
        return None;
    }
    let token = trimmed.split_whitespace().next().unwrap_or(trimmed);
    let lower = token.to_ascii_lowercase();
    let ss = &*SYNTAX_SET;
    ss.find_syntax_by_token(token)
        .or_else(|| ss.find_syntax_by_token(&lower))
        .or_else(|| ss.find_syntax_by_extension(token))
        .or_else(|| ss.find_syntax_by_extension(&lower))
        .or_else(|| ss.find_syntax_by_name(token))
        .or_else(|| {
            (trimmed != token)
                .then(|| ss.find_syntax_by_name(trimmed))
                .flatten()
        })
        .or_else(|| {
            lower
                .contains("sql")
                .then(|| ss.find_syntax_by_token("sql"))
                .flatten()
        })
}

/// 24-bit sRGB color independent of any GUI framework.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Rgb {
    pub r: u8,
    pub g: u8,
    pub b: u8,
}

impl Rgb {
    pub const fn new(r: u8, g: u8, b: u8) -> Self {
        Self { r, g, b }
    }
}

/// A highlighted slice of the original source text.
///
/// - `color: Some(rgb)` carries the foreground color chosen by the active syntax theme.
/// - `color: None` signals plain fallback (no language, unknown language, or line parse
///   fallback), letting callers apply their own default foreground or [`default_text_color`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct HighlightSpan<'a> {
    pub text: &'a str,
    pub color: Option<Rgb>,
}

impl HighlightSpan<'_> {
    pub const fn color_or(self, fallback: Rgb) -> Rgb {
        match self.color {
            Some(rgb) => rgb,
            None => fallback,
        }
    }

    pub const fn color_or_default(self, dark: bool) -> Rgb {
        self.color_or(default_text_color(dark))
    }
}

/// Default foreground color used when a span falls back to plain text (`color: None`)
/// and the caller has no host-provided text color.
pub const fn default_text_color(dark: bool) -> Rgb {
    if dark {
        Rgb::new(0xe8, 0xe8, 0xe8)
    } else {
        Rgb::new(0x24, 0x29, 0x2f)
    }
}

/// Highlights `src` for the optional `language` using either the dark or light theme.
///
/// Guarantees:
/// - Concatenating all returned `span.text` values reproduces `src` verbatim.
/// - Empty `src` yields an empty `Vec`.
/// - Missing, blank, or unknown languages yield a single `color: None` span.
/// - Malformed or incomplete source code never panics.
pub fn highlight<'a>(src: &'a str, language: Option<&str>, dark: bool) -> Vec<HighlightSpan<'a>> {
    if src.is_empty() {
        return Vec::new();
    }

    let plain = || {
        vec![HighlightSpan {
            text: src,
            color: None,
        }]
    };

    let Some(lang) = language.map(str::trim).filter(|s| !s.is_empty()) else {
        return plain();
    };

    let Some(syntax) = resolve_syntax(lang) else {
        return plain();
    };

    let ss = &*SYNTAX_SET;
    let mut highlighter = HighlightLines::new(syntax, theme_for(dark));
    let mut spans = Vec::new();

    for line in LinesWithEndings::from(src) {
        match highlighter.highlight_line(line, ss) {
            Ok(ranges) => {
                let before = spans.len();
                for (style, slice) in ranges {
                    if slice.is_empty() {
                        continue;
                    }
                    spans.push(HighlightSpan {
                        text: slice,
                        color: Some(Rgb::new(
                            style.foreground.r,
                            style.foreground.g,
                            style.foreground.b,
                        )),
                    });
                }
                if spans.len() == before && !line.is_empty() {
                    spans.push(HighlightSpan {
                        text: line,
                        color: None,
                    });
                }
            }
            Err(_) => {
                spans.push(HighlightSpan {
                    text: line,
                    color: None,
                });
            }
        }
    }

    if spans.is_empty() {
        plain()
    } else {
        spans
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashSet;

    fn reconstruct(spans: &[HighlightSpan<'_>]) -> String {
        spans.iter().map(|s| s.text).collect()
    }

    #[test]
    fn empty_and_plain_fallbacks_preserve_text_with_none_color() {
        assert!(highlight("", Some("json"), true).is_empty());
        assert!(highlight("", None, false).is_empty());

        let src = "plain { text }\nsecond line";
        let custom = Rgb::new(0x11, 0x22, 0x33);
        for lang in [None, Some(""), Some("   "), Some("nonexistent-lang-xyz")] {
            for dark in [true, false] {
                let spans = highlight(src, lang, dark);
                assert_eq!(spans.len(), 1, "lang={lang:?}, dark={dark}");
                assert_eq!(spans[0].text, src);
                assert_eq!(spans[0].color, None);
                assert_eq!(spans[0].color_or(custom), custom);
                assert_eq!(spans[0].color_or_default(dark), default_text_color(dark));
            }
        }
        assert_ne!(default_text_color(true), default_text_color(false));
    }

    #[test]
    fn highlights_known_languages_with_multiple_colors_and_exact_text() {
        let cases = [
            ("json", r#"{"name": "DevToys", "count": 42, "ok": true}"#),
            (
                "xml",
                r#"<config version="1.0"><item>hello</item></config>"#,
            ),
            (
                "sql",
                "SELECT id, name FROM users WHERE active = 1 ORDER BY id DESC;",
            ),
            ("rust", "fn main() { let x: i32 = 42; println!(\"{x}\"); }"),
        ];

        for (lang, src) in cases {
            for dark in [true, false] {
                let spans = highlight(src, Some(lang), dark);
                assert_eq!(reconstruct(&spans), src, "lang={lang}, dark={dark}");
                assert!(
                    spans.iter().all(|s| s.color.is_some()),
                    "lang={lang}, dark={dark} should produce colored spans"
                );
                let colors: HashSet<Rgb> = spans.iter().filter_map(|s| s.color).collect();
                assert!(
                    colors.len() > 1,
                    "lang={lang}, dark={dark} should have multiple distinct colors: {spans:?}"
                );
            }
        }
    }

    #[test]
    fn resolves_language_aliases_case_extensions_names_and_sql_dialects() {
        let json = r#"{"key": 123, "ok": true}"#;
        for alias in ["json", "JSON", "Json", "  json title=demo  "] {
            let spans = highlight(json, Some(alias), true);
            assert_eq!(reconstruct(&spans), json);
            let colors: HashSet<Rgb> = spans.iter().filter_map(|s| s.color).collect();
            assert!(
                colors.len() > 1,
                "JSON alias {alias:?} should highlight: {spans:?}"
            );
        }

        let rust = "fn add(a: i32, b: i32) -> i32 { a + b }";
        for alias in ["rs", "RS", "Rust", "RUST", "rust linenos"] {
            let spans = highlight(rust, Some(alias), false);
            assert_eq!(reconstruct(&spans), rust);
            let colors: HashSet<Rgb> = spans.iter().filter_map(|s| s.color).collect();
            assert!(
                colors.len() > 1,
                "Rust alias {alias:?} should highlight: {spans:?}"
            );
        }

        let sql = "SELECT id, name FROM users WHERE active = 1;";
        for dialect in [
            "sql",
            "SQL",
            "mysql",
            "MySQL",
            "postgresql",
            "PostgreSQL",
            "tsql",
            "sqlite",
            "PL/SQL",
        ] {
            let spans = highlight(sql, Some(dialect), true);
            assert_eq!(reconstruct(&spans), sql);
            let colors: HashSet<Rgb> = spans.iter().filter_map(|s| s.color).collect();
            assert!(
                colors.len() > 1,
                "SQL dialect {dialect:?} should fall back to SQL highlighting: {spans:?}"
            );
        }

        let py = "def greet(name: str) -> str:\n    return f'hi {name}'";
        for alias in ["py", "PY", "python", "Python"] {
            let spans = highlight(py, Some(alias), true);
            assert_eq!(reconstruct(&spans), py);
            let colors: HashSet<Rgb> = spans.iter().filter_map(|s| s.color).collect();
            assert!(
                colors.len() > 1,
                "Python alias {alias:?} should highlight: {spans:?}"
            );
        }

        let sh = "if [ \"$x\" = \"1\" ]; then echo \"ok\"; fi";
        let sh_spans = highlight(sh, Some("Bourne Again Shell (bash)"), false);
        assert_eq!(reconstruct(&sh_spans), sh);
        let sh_colors: HashSet<Rgb> = sh_spans.iter().filter_map(|s| s.color).collect();
        assert!(
            sh_colors.len() > 1,
            "multi-word syntax name should highlight: {sh_spans:?}"
        );
    }

    #[test]
    fn dark_and_light_themes_produce_distinct_contrasting_palettes() {
        let src = r#"{"name": "DevToys", "count": 42, "enabled": true}"#;
        let dark_spans = highlight(src, Some("json"), true);
        let light_spans = highlight(src, Some("json"), false);

        assert_eq!(reconstruct(&dark_spans), src);
        assert_eq!(reconstruct(&light_spans), src);

        let dark_colors: HashSet<Rgb> = dark_spans.iter().filter_map(|s| s.color).collect();
        let light_colors: HashSet<Rgb> = light_spans.iter().filter_map(|s| s.color).collect();
        assert_ne!(
            dark_colors, light_colors,
            "dark and light themes should produce distinct color palettes"
        );

        let avg_luma = |colors: &HashSet<Rgb>| -> f32 {
            let sum: f32 = colors
                .iter()
                .map(|c| 0.299 * c.r as f32 + 0.587 * c.g as f32 + 0.114 * c.b as f32)
                .sum();
            sum / colors.len().max(1) as f32
        };
        assert!(
            avg_luma(&dark_colors) > avg_luma(&light_colors),
            "dark theme foregrounds ({:.1}) should be brighter than light theme foregrounds ({:.1})",
            avg_luma(&dark_colors),
            avg_luma(&light_colors)
        );
    }

    #[test]
    fn malformed_multiline_and_unicode_inputs_preserve_exact_text_without_panicking() {
        let cases = [
            ("json", "{\"unclosed\": \"中文字符串\", [1, 2,"),
            ("xml", "<root attr=\"未闭合\"><broken <<>>\n</root"),
            ("sql", "SELEC * FORM 'unterminated\r\n-- 注释"),
            (
                "rust",
                "fn 破损(x: &str) { let s = \"unclosed;\n  // 结尾无换行",
            ),
        ];

        for (lang, src) in cases {
            for dark in [true, false] {
                let spans = highlight(src, Some(lang), dark);
                assert_eq!(reconstruct(&spans), src, "lang={lang}, dark={dark}");
            }
        }
    }
}
