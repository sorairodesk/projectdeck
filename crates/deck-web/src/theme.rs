//! 配色（#168）の、この端末の設定。ブラウザなしで試せる決め事。
//!
//! 色の値は tokens.css にあり、`<html data-theme="light">` でライトに切り替わる。どちらにするかは
//! index.html の先頭のスクリプトが、ここで保存した選択（localStorage、[`STORAGE_KEY`]）から決める
//! （WASM を読む前に決め、画面が一瞬ダークで出ないようにする）。値の名前と既定（[`DEFAULT`]）は
//! そのスクリプトと同じにする。保存は端末の中だけで、サービスには送らない。

/// 保存先（localStorage）の名前。index.html のスクリプトと同じ。
pub const STORAGE_KEY: &str = "deck-web.theme";

/// 配色の選び方。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ThemeChoice {
    /// 端末の設定（`prefers-color-scheme`）に合わせる。
    System,
    Dark,
    Light,
}

/// 保存がないときの選び方。ダークを既定にする（#168）。
pub const DEFAULT: ThemeChoice = ThemeChoice::Dark;

/// 設定の欄に並べる順。
pub const ALL: [ThemeChoice; 3] = [ThemeChoice::Dark, ThemeChoice::Light, ThemeChoice::System];

impl ThemeChoice {
    /// 保存する文字列。
    pub const fn to_stored(self) -> &'static str {
        match self {
            ThemeChoice::System => "system",
            ThemeChoice::Dark => "dark",
            ThemeChoice::Light => "light",
        }
    }

    /// 保存した文字列を読む。知らない値は無いものとして扱う。
    pub fn from_stored(value: &str) -> Option<Self> {
        ALL.into_iter().find(|choice| choice.to_stored() == value)
    }

    /// 設定の欄に出す名前。
    pub const fn label(self) -> &'static str {
        match self {
            ThemeChoice::System => "端末に合わせる",
            ThemeChoice::Dark => "ダーク",
            ThemeChoice::Light => "ライト",
        }
    }
}

/// 保存した値（無ければ `None`）から、今の選び方を決める。
pub fn from_storage(value: Option<&str>) -> ThemeChoice {
    value.and_then(ThemeChoice::from_stored).unwrap_or(DEFAULT)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn 保存した文字列から読み戻せる() {
        for choice in ALL {
            assert_eq!(ThemeChoice::from_stored(choice.to_stored()), Some(choice));
        }
    }

    #[test]
    fn 保存がないか知らない値ならダーク() {
        assert_eq!(from_storage(None), ThemeChoice::Dark);
        assert_eq!(from_storage(Some("sepia")), ThemeChoice::Dark);
        assert_eq!(from_storage(Some("")), ThemeChoice::Dark);
        assert_eq!(from_storage(Some("system")), ThemeChoice::System);
        assert_eq!(from_storage(Some("light")), ThemeChoice::Light);
    }

    #[test]
    fn index_html_のスクリプトと同じ名前を使う() {
        let html = include_str!("../index.html");
        assert!(html.contains(&format!("const key = \"{STORAGE_KEY}\";")));
        for choice in [ThemeChoice::System, ThemeChoice::Light] {
            assert!(html.contains(&format!("choice === \"{}\"", choice.to_stored())));
        }
    }

    /// tokens.css の `selector {` から最初の `}` までに書いた変数の名前と値。
    fn block<'a>(css: &'a str, selector: &str) -> Vec<(&'a str, &'a str)> {
        let start = css.find(&format!("{selector} {{")).expect("ブロックがない");
        let body = &css[start..];
        let body = &body[..body.find('}').expect("閉じがない")];
        body.lines()
            .filter_map(|line| line.trim().strip_prefix("--"))
            .filter_map(|line| line.split_once(':'))
            .map(|(name, value)| (name.trim(), value.trim().trim_end_matches(';')))
            .collect()
    }

    fn is_color(value: &str) -> bool {
        value.starts_with('#') || value.starts_with("rgb(")
    }

    #[test]
    fn ダークの色はすべてライトでも決めてある() {
        let css = include_str!("../tokens.css");
        let dark = block(css, ":root");
        let light = block(css, ":root[data-theme=\"light\"]");
        for (name, _) in &light {
            assert!(
                dark.iter().any(|(n, _)| n == name),
                "ライトだけにある: --{name}"
            );
        }
        for (name, value) in dark.iter().filter(|(_, value)| is_color(value)) {
            assert!(
                light.iter().any(|(n, _)| n == name),
                "ライトで決めていない: --{name}: {value}"
            );
        }
    }

    #[test]
    fn 面と文字とアクセントは_issue_の値() {
        let css = include_str!("../tokens.css");
        let dark = block(css, ":root");
        let light = block(css, ":root[data-theme=\"light\"]");
        let value = |list: &[(&str, &str)], name: &str| {
            list.iter()
                .find(|(n, _)| *n == name)
                .map(|(_, v)| v.to_string())
                .unwrap_or_default()
        };
        for (name, want_dark, want_light) in [
            ("surface-rail", "#101011", "#e8e8ea"),
            ("surface-side", "#161617", "#f1f1f2"),
            ("surface-center", "#1d1d1f", "#fafafa"),
            ("surface-card", "#27272a", "#ffffff"),
            ("surface-footer", "#232325", "#f3f3f4"),
            ("surface-control", "#303034", "#ebebed"),
            ("ink", "#f0f0f2", "#17181a"),
            ("ink-muted", "#c3c4c8", "#3f4045"),
            ("ink-subtle", "#999aa0", "#5d5e64"),
            ("accent", "#7c9cbf", "#6d90b5"),
            ("accent-ink", "#d4e4f4", "#3c5d80"),
        ] {
            assert_eq!(value(&dark, name), want_dark, "--{name}");
            assert_eq!(value(&light, name), want_light, "--{name}");
        }
        assert_eq!(value(&dark, "line"), "rgb(255 255 255 / 0.09)");
        assert_eq!(value(&dark, "line-strong"), "rgb(255 255 255 / 0.14)");
        assert_eq!(value(&dark, "accent-fill"), "rgb(124 156 191 / 0.16)");
        assert_eq!(value(&dark, "accent-line"), "rgb(124 156 191 / 0.42)");
    }
}
