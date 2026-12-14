//! 見た目の、この端末の設定（配色 #168、高いコントラスト・文字の大きさ・コードのフォント #265）。
//! ブラウザなしで試せる決め事。
//!
//! 値は tokens.css にあり、`<html>` の `data-theme`（`light`・`contrast`）、`data-text-size`
//! （`small`・`large`）、`data-code-font`（`coding`・`japanese`）で切り替わる。どれにするかは
//! index.html の先頭のスクリプトが、ここで保存した選択（localStorage）から決める（WASM を読む前に決め、
//! 画面が一瞬ちがう見た目で出ないようにする）。保存の名前・値・既定はそのスクリプトと同じにする。
//! 保存は端末の中だけで、サービスには送らない。自由な色や大きさは選ばせない（トークンの上の決まった組だけ）。

/// 保存先（localStorage）の名前。index.html のスクリプトと同じ。
pub const STORAGE_KEY: &str = "deck-web.theme";

/// 配色の選び方。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ThemeChoice {
    /// 端末の設定（`prefers-color-scheme`）に合わせる。
    System,
    Dark,
    Light,
    /// 高いコントラスト（黒の面に白の文字）。文字は WCAG 1.4.6 の 7:1 以上にしてある。
    Contrast,
}

/// 保存がないときの選び方。ダークを既定にする（#168）。
pub const DEFAULT: ThemeChoice = ThemeChoice::Dark;

/// 設定の欄に並べる順。
pub const ALL: [ThemeChoice; 4] = [
    ThemeChoice::Dark,
    ThemeChoice::Light,
    ThemeChoice::Contrast,
    ThemeChoice::System,
];

impl ThemeChoice {
    /// 保存する文字列。
    pub const fn to_stored(self) -> &'static str {
        match self {
            ThemeChoice::System => "system",
            ThemeChoice::Dark => "dark",
            ThemeChoice::Light => "light",
            ThemeChoice::Contrast => "contrast",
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
            ThemeChoice::Contrast => "高いコントラスト",
        }
    }
}

/// 保存した値（無ければ `None`）から、今の選び方を決める。
pub fn from_storage(value: Option<&str>) -> ThemeChoice {
    value.and_then(ThemeChoice::from_stored).unwrap_or(DEFAULT)
}

/// 文字の大きさの保存先。
pub const TEXT_SIZE_KEY: &str = "deck-web.text-size";

/// 文字の大きさ。tokens.css の `--text-*` をまとめて変える（入力欄は iOS が拡大しない 16px 以上のまま）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TextSize {
    Small,
    Standard,
    Large,
}

impl TextSize {
    pub const ALL: [TextSize; 3] = [TextSize::Small, TextSize::Standard, TextSize::Large];

    pub const fn to_stored(self) -> &'static str {
        match self {
            TextSize::Small => "small",
            TextSize::Standard => "standard",
            TextSize::Large => "large",
        }
    }

    pub const fn label(self) -> &'static str {
        match self {
            TextSize::Small => "小さめ",
            TextSize::Standard => "標準",
            TextSize::Large => "大きめ",
        }
    }

    /// 保存した値から読む。無いか知らない値なら標準。
    pub fn from_storage(value: Option<&str>) -> Self {
        value
            .and_then(|value| Self::ALL.into_iter().find(|size| size.to_stored() == value))
            .unwrap_or(TextSize::Standard)
    }
}

/// 表示の密度の保存先（#238）。
pub const DENSITY_KEY: &str = "deck-web.density";

/// 表示の密度（#238）。一覧のカードの余白と、補足の項目（`data-detail="more"`）の出し方を変える。
/// 押す場所の大きさと文字の大きさは変えない。選んで開いている行と、判断待ちの右の欄はいつも全部出す。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Density {
    /// 余白を詰め、補足の項目を畳む。たくさんを見渡すとき。
    Compact,
    /// 今までどおり。
    Standard,
    /// 余白を広げ、長い本文も最初から開く。1件ずつ読んで決めるとき。
    Focus,
}

impl Density {
    pub const ALL: [Density; 3] = [Density::Compact, Density::Standard, Density::Focus];

    pub const fn to_stored(self) -> &'static str {
        match self {
            Density::Compact => "compact",
            Density::Standard => "standard",
            Density::Focus => "focus",
        }
    }

    pub const fn label(self) -> &'static str {
        match self {
            Density::Compact => "詰める（補足は畳む）",
            Density::Standard => "標準",
            Density::Focus => "集中（ゆったり・全部開く）",
        }
    }

    /// 保存した値から読む。無いか知らない値なら標準。
    pub fn from_storage(value: Option<&str>) -> Self {
        value
            .and_then(|value| Self::ALL.into_iter().find(|d| d.to_stored() == value))
            .unwrap_or(Density::Standard)
    }
}

/// コードのフォントの保存先。
pub const CODE_FONT_KEY: &str = "deck-web.code-font";

/// コード（差分・ログ・パスなど `--font-mono` のところ）のフォント。どれも端末に入っているものを使い、
/// フォントを外から読みに行かない。入っていなければ次の候補、最後は端末の標準の等幅になる。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CodeFont {
    /// 端末の標準の等幅（SF Mono・Menlo など）。
    System,
    /// プログラミング用のフォント（JetBrains Mono・Fira Code・Cascadia Code）。
    Coding,
    /// 日本語の等幅（BIZ UDゴシック・Osaka−等幅・Noto Sans Mono CJK）。
    Japanese,
}

impl CodeFont {
    pub const ALL: [CodeFont; 3] = [CodeFont::System, CodeFont::Coding, CodeFont::Japanese];

    pub const fn to_stored(self) -> &'static str {
        match self {
            CodeFont::System => "system",
            CodeFont::Coding => "coding",
            CodeFont::Japanese => "japanese",
        }
    }

    pub const fn label(self) -> &'static str {
        match self {
            CodeFont::System => "端末の標準",
            CodeFont::Coding => "プログラミング用（入っていれば）",
            CodeFont::Japanese => "日本語の等幅（入っていれば）",
        }
    }

    /// 保存した値から読む。無いか知らない値なら端末の標準。
    pub fn from_storage(value: Option<&str>) -> Self {
        value
            .and_then(|value| Self::ALL.into_iter().find(|font| font.to_stored() == value))
            .unwrap_or(CodeFont::System)
    }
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
        assert_eq!(from_storage(Some("contrast")), ThemeChoice::Contrast);
    }

    #[test]
    fn 文字の大きさとコードのフォントは保存がなければ標準() {
        assert_eq!(TextSize::from_storage(None), TextSize::Standard);
        assert_eq!(TextSize::from_storage(Some("huge")), TextSize::Standard);
        assert_eq!(CodeFont::from_storage(None), CodeFont::System);
        assert_eq!(CodeFont::from_storage(Some("comic")), CodeFont::System);
        for size in TextSize::ALL {
            assert_eq!(TextSize::from_storage(Some(size.to_stored())), size);
        }
        for font in CodeFont::ALL {
            assert_eq!(CodeFont::from_storage(Some(font.to_stored())), font);
        }
        assert_eq!(Density::from_storage(None), Density::Standard);
        assert_eq!(Density::from_storage(Some("dense")), Density::Standard);
        for density in Density::ALL {
            assert_eq!(Density::from_storage(Some(density.to_stored())), density);
        }
    }

    #[test]
    fn 密度は余白だけを変え押す場所と文字の大きさは変えない() {
        let css = include_str!("../tokens.css");
        let standard = block(css, ":root");
        for density in ["compact", "focus"] {
            let list = block(css, &format!(":root[data-density=\"{density}\"]"));
            assert!(!list.is_empty());
            for (name, _) in &list {
                assert!(
                    DENSITY_TOKENS.contains(name),
                    "密度で余白のほかを変えている: --{name}"
                );
            }
        }
        for name in DENSITY_TOKENS {
            assert!(
                standard.iter().any(|(n, _)| *n == name),
                "標準に --{name} がない"
            );
        }
    }

    #[test]
    fn 判断待ちの右の欄は密度に関わらず全部出す() {
        // 詰める密度で畳む印（data-detail="more"）は一覧の行にだけ付け、答える欄には付けない
        assert!(!include_str!("view/answer.rs").contains("data-detail"));
        let css = include_str!("../style/020-parts.css");
        assert!(css.contains(
            r#":root[data-density="compact"] [data-detail="more"]:not(.on [data-detail="more"])"#
        ));
    }

    /// 密度で変えてよい変数。カードの内側の余白、行の上下の余白、一覧の間隔の倍率だけ。
    const DENSITY_TOKENS: [&str; 3] = ["card-pad", "row-pad", "list-scale"];

    #[test]
    fn index_html_のスクリプトと同じ名前を使う() {
        let html = include_str!("../index.html");
        assert!(html.contains(&format!("const key = \"{STORAGE_KEY}\";")));
        for choice in [
            ThemeChoice::System,
            ThemeChoice::Light,
            ThemeChoice::Contrast,
        ] {
            assert!(html.contains(&format!("choice === \"{}\"", choice.to_stored())));
        }
        assert!(html.contains(&format!("const sizeKey = \"{TEXT_SIZE_KEY}\";")));
        assert!(html.contains(&format!("const fontKey = \"{CODE_FONT_KEY}\";")));
        assert!(html.contains(&format!("const densityKey = \"{DENSITY_KEY}\";")));
        let css = include_str!("../tokens.css");
        // 標準・端末の標準のほかは、tokens.css に同じ名前の切り替えがある
        for size in [TextSize::Small, TextSize::Large] {
            let selector = format!(":root[data-text-size=\"{}\"] {{", size.to_stored());
            assert!(css.contains(&selector), "{selector}");
            assert!(html.contains(&format!("\"{}\"", size.to_stored())));
        }
        for density in [Density::Compact, Density::Focus] {
            let selector = format!(":root[data-density=\"{}\"] {{", density.to_stored());
            assert!(css.contains(&selector), "{selector}");
            assert!(html.contains(&format!("\"{}\"", density.to_stored())));
        }
        for font in [CodeFont::Coding, CodeFont::Japanese] {
            let selector = format!(":root[data-code-font=\"{}\"] {{", font.to_stored());
            assert!(css.contains(&selector), "{selector}");
            assert!(html.contains(&format!("\"{}\"", font.to_stored())));
        }
    }

    #[test]
    fn 文字の大きさを変えても入力欄は16px以上() {
        let css = include_str!("../tokens.css");
        for size in ["small", "large"] {
            let list = block(css, &format!(":root[data-text-size=\"{size}\"]"));
            for (name, value) in &list {
                assert!(
                    name.starts_with("text-"),
                    "文字の大きさのほかを変えている: --{name}"
                );
                if *name == "text-input" {
                    let px: f64 = value.trim_end_matches("px").parse().unwrap();
                    assert!(px >= 16.0, "{size} の --text-input が {value}");
                }
            }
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
    fn ダークの色はすべてライトと高いコントラストでも決めてある() {
        let css = include_str!("../tokens.css");
        let dark = block(css, ":root");
        for theme in ["light", "contrast"] {
            let other = block(css, &format!(":root[data-theme=\"{theme}\"]"));
            for (name, _) in &other {
                assert!(
                    dark.iter().any(|(n, _)| n == name),
                    "{theme} だけにある: --{name}"
                );
            }
            for (name, value) in dark.iter().filter(|(_, value)| is_color(value)) {
                assert!(
                    other.iter().any(|(n, _)| n == name),
                    "{theme} で決めていない: --{name}: {value}"
                );
            }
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
