//! 画面のアクセシビリティの機械検査（#220）。ブラウザを使わず、ソースから見つけられる欠けを見る。
//!
//! 1. 文字の色の差（WCAG 2.2 の達成基準 1.4.3、4.5:1）。`tokens.css` の配色の組（文字のトークンを、
//!    約束した面に置いたとき）と、`style/*.css` の同じ規則に文字の色と背景を書いた組。ダークとライトの
//!    両方で測る。
//! 2. 名前の付け忘れ（達成基準 4.1.2・1.1.1。axe-core の `button-name`・`label`・`select-name`・
//!    `image-alt` に倣う）。`src/**/*.rs` の `view!` の中の `<button>`・`<input>`・`<textarea>`・
//!    `<select>`・`<img>`。記号だけのボタン（「×」など）も、読み上げで意味が通らないので数える。
//!
//! 前からある欠けは `a11y-baseline.txt` に並べ、表にない欠けが増えたら落とす。直って表の行が
//! 要らなくなったときも落とす（表を今に合わせる）。表は `DECK_A11Y_UPDATE=1 cargo test -p deck-web
//! --test a11y` で書き直せる。書き直すのは、欠けを直したときだけにする（新しい欠けは表に足さずに直す）。
//!
//! ソースから読むので、描いたあとの画面の欠け（重なった面の上の文字、動きで変わる名前）は見えない。
//! それは、ブラウザで axe-core を回す検査を次の段で足して見る（docs は `style/README.md`）。

use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::path::{Path, PathBuf};

const MIN_TEXT_CONTRAST: f64 = 4.5;

fn crate_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
}

// ---------------------------------------------------------------------------------------------
// 色

#[derive(Debug, Clone, Copy, PartialEq)]
struct Rgba {
    r: f64,
    g: f64,
    b: f64,
    a: f64,
}

impl Rgba {
    /// 下の色（不透明）に重ねた色。
    fn over(self, below: Rgba) -> Rgba {
        let mix = |top: f64, bottom: f64| top * self.a + bottom * (1.0 - self.a);
        Rgba {
            r: mix(self.r, below.r),
            g: mix(self.g, below.g),
            b: mix(self.b, below.b),
            a: 1.0,
        }
    }

    fn opaque(self) -> bool {
        self.a >= 0.999
    }

    /// WCAG 2.2 の相対輝度（sRGB、閾値 0.04045）。
    fn luminance(self) -> f64 {
        let channel = |c: f64| {
            let c = c / 255.0;
            if c <= 0.04045 {
                c / 12.92
            } else {
                ((c + 0.055) / 1.055).powf(2.4)
            }
        };
        0.2126 * channel(self.r) + 0.7152 * channel(self.g) + 0.0722 * channel(self.b)
    }
}

/// コントラスト比 (L1 + 0.05) / (L2 + 0.05)。
fn contrast(a: Rgba, b: Rgba) -> f64 {
    let (la, lb) = (a.luminance(), b.luminance());
    let (hi, lo) = if la >= lb { (la, lb) } else { (lb, la) };
    (hi + 0.05) / (lo + 0.05)
}

fn parse_hex(text: &str) -> Option<Rgba> {
    let hex = text.strip_prefix('#')?;
    let digits: Vec<u32> = hex.chars().map(|c| c.to_digit(16)).collect::<Option<_>>()?;
    let (r, g, b) = match digits.as_slice() {
        [r, g, b] => (r * 17, g * 17, b * 17),
        [r1, r2, g1, g2, b1, b2] => (r1 * 16 + r2, g1 * 16 + g2, b1 * 16 + b2),
        _ => return None,
    };
    Some(Rgba {
        r: f64::from(r),
        g: f64::from(g),
        b: f64::from(b),
        a: 1.0,
    })
}

/// `rgb(1 2 3 / 0.5)`・`rgb(1, 2, 3)`・`rgba(1, 2, 3, 0.5)`。
fn parse_rgb(text: &str) -> Option<Rgba> {
    let inner = text
        .strip_prefix("rgba(")
        .or_else(|| text.strip_prefix("rgb("))?
        .strip_suffix(')')?;
    let parts: Vec<f64> = inner
        .split(|c: char| c == ',' || c == '/' || c.is_whitespace())
        .filter(|part| !part.is_empty())
        .map(|part| part.parse().ok())
        .collect::<Option<_>>()?;
    match parts.as_slice() {
        [r, g, b] => Some(Rgba {
            r: *r,
            g: *g,
            b: *b,
            a: 1.0,
        }),
        [r, g, b, a] => Some(Rgba {
            r: *r,
            g: *g,
            b: *b,
            a: *a,
        }),
        _ => None,
    }
}

/// 配色のトークン（`--名前` → 値の文字）。
type Tokens = BTreeMap<String, String>;

/// 色の値を読む。`var(--x)` はトークンをたどる。読めない形（色相の計算など）は `None`。
fn resolve(tokens: &Tokens, value: &str) -> Option<Rgba> {
    let value = value.trim();
    if let Some(name) = value
        .strip_prefix("var(")
        .and_then(|rest| rest.strip_suffix(')'))
    {
        let name = name.split(',').next()?.trim().trim_start_matches("--");
        return resolve(tokens, tokens.get(name)?);
    }
    parse_hex(value).or_else(|| parse_rgb(value))
}

fn strip_css_comments(css: &str) -> String {
    let mut out = String::with_capacity(css.len());
    let mut rest = css;
    while let Some(start) = rest.find("/*") {
        out.push_str(&rest[..start]);
        match rest[start + 2..].find("*/") {
            Some(end) => rest = &rest[start + 2 + end + 2..],
            None => return out,
        }
    }
    out.push_str(rest);
    out
}

/// `selector { 宣言 }` の宣言を読む。
fn declarations(body: &str) -> Vec<(String, String)> {
    body.split(';')
        .filter_map(|decl| {
            let (name, value) = decl.split_once(':')?;
            Some((name.trim().to_string(), value.trim().to_string()))
        })
        .collect()
}

/// 一番内側の規則（`{` と `}` の間に `{` がないもの）を、選び方と宣言の組で返す。
/// CSS の規則：選び方と、宣言（名前と値）の並び。
type Rule = (String, Vec<(String, String)>);

fn rules(css: &str) -> Vec<Rule> {
    let css = strip_css_comments(css);
    let mut out = Vec::new();
    let mut open: Option<usize> = None;
    let mut head_start = 0;
    for (i, c) in css.char_indices() {
        match c {
            '{' => {
                open = Some(i);
            }
            '}' => {
                if let Some(start) = open.take() {
                    let selector = css[head_start..start].trim().to_string();
                    out.push((selector, declarations(&css[start + 1..i])));
                }
                head_start = i + 1;
            }
            _ => {}
        }
        // 外側の `@media … {` は選び方に入れない。
        if c == '{' {
            let before = &css[head_start..i];
            if before.trim_start().starts_with('@') {
                head_start = i + 1;
            }
        }
    }
    out
}

/// 配色ごとのトークン。ライトと高いコントラスト（#265）は、ダークの上に `:root[data-theme="…"]` を
/// 重ねたもの。
fn themes() -> Vec<(&'static str, Tokens)> {
    let css = std::fs::read_to_string(crate_dir().join("tokens.css")).unwrap();
    let mut dark = Tokens::new();
    let mut light_only = Tokens::new();
    let mut contrast_only = Tokens::new();
    for (selector, decls) in rules(&css) {
        let target = match selector.as_str() {
            ":root" => &mut dark,
            r#":root[data-theme="light"]"# => &mut light_only,
            r#":root[data-theme="contrast"]"# => &mut contrast_only,
            _ => continue,
        };
        for (name, value) in decls {
            if let Some(name) = name.strip_prefix("--") {
                target.insert(name.to_string(), value);
            }
        }
    }
    assert!(!dark.is_empty(), "tokens.css の :root が読めない");
    assert!(
        !light_only.is_empty(),
        "tokens.css のライトの配色が読めない"
    );
    assert!(
        !contrast_only.is_empty(),
        "tokens.css の高いコントラストの配色が読めない"
    );
    let mut light = dark.clone();
    light.extend(light_only);
    let mut contrast = dark.clone();
    contrast.extend(contrast_only);
    vec![
        ("ダーク", dark),
        ("ライト", light),
        (CONTRAST_THEME, contrast),
    ]
}

/// 高いコントラストの配色の名前。この配色のトークンの組は、WCAG 1.4.6（強化）の 7:1 で測る。
const CONTRAST_THEME: &str = "高いコントラスト";
const MIN_ENHANCED_CONTRAST: f64 = 7.0;

/// 文字を置く面。外から内へ。
const SURFACES: &[&str] = &[
    "surface-rail",
    "surface-side",
    "surface-center",
    "surface-card",
    "surface-footer",
    "surface-control",
    "surface-hover",
];

/// どの面にも置く文字（style/README.md の「配色のトークン」）。
const TEXT_ON_EVERY_SURFACE: &[&str] = &["ink", "ink-muted", "ink-subtle", "link", "accent-ink"];

/// 状態の色。カード・中央・左右の欄の面と、自分の `-fill` の上で 4.5:1 以上と約束している。
const STATE_COLORS: &[&str] = &[
    "info", "violet", "warn", "ok", "danger", "idle", "teal", "orange",
];
const STATE_SURFACES: &[&str] = &["surface-side", "surface-center", "surface-card"];

/// 配色の組の約束。見つけた欠けを「場所 → 説明」で返す。
fn token_contrast_gaps() -> Vec<Gap> {
    let mut gaps = Vec::new();
    for (theme, tokens) in themes() {
        let color = |name: &str| {
            resolve(&tokens, &format!("var(--{name})"))
                .unwrap_or_else(|| panic!("--{name} が {theme} で色として読めない"))
        };
        let min = if theme == CONTRAST_THEME {
            MIN_ENHANCED_CONTRAST
        } else {
            MIN_TEXT_CONTRAST
        };
        let mut check = |fg: &str, bg_name: String, bg: Rgba| {
            let fg_color = color(fg);
            let ratio = contrast(fg_color.over(bg), bg);
            if ratio + 1e-9 < min {
                gaps.push(Gap {
                    kind: "contrast",
                    file: "tokens.css".into(),
                    key: format!("--{fg} on {bg_name} ({theme})"),
                    detail: format!("{ratio:.2}:1"),
                });
            }
        };
        for fg in TEXT_ON_EVERY_SURFACE {
            for surface in SURFACES {
                check(fg, format!("--{surface}"), color(surface));
            }
        }
        // 選んでいるもの・主ボタン：操作面に --accent-fill を重ねた面の上の --accent-ink。
        for surface in ["surface-control", "surface-hover"] {
            let bg = color("accent-fill").over(color(surface));
            check("accent-ink", format!("--accent-fill over --{surface}"), bg);
        }
        for fg in STATE_COLORS {
            for surface in STATE_SURFACES {
                check(fg, format!("--{surface}"), color(surface));
            }
            let fill = format!("{fg}-fill");
            if tokens.contains_key(&fill) {
                let bg = color(&fill);
                let bg = if bg.opaque() {
                    bg
                } else {
                    bg.over(color("surface-card"))
                };
                check(fg, format!("--{fill}"), bg);
            }
        }
    }
    gaps
}

/// `background` の値を、いちばん下の色に上の層を重ねた1色にする。単色の `linear-gradient` だけ読む。
/// 一番下が透けるときは `None`（下に何が来るか、ソースからは分からない）。
fn background_color(tokens: &Tokens, value: &str) -> Option<Rgba> {
    let layers = split_top_level(value, ',');
    let mut layers = layers.iter().rev();
    let mut color = resolve(tokens, layers.next()?.trim())?;
    if !color.opaque() {
        return None;
    }
    for layer in layers {
        let layer = layer.trim();
        let inner = layer
            .strip_prefix("linear-gradient(")
            .and_then(|rest| rest.strip_suffix(')'))?;
        let stops: Vec<Rgba> = split_top_level(inner, ',')
            .iter()
            .map(|stop| resolve(tokens, stop.trim()))
            .collect::<Option<_>>()?;
        let first = *stops.first()?;
        if stops.iter().any(|stop| *stop != first) {
            return None;
        }
        color = first.over(color);
    }
    Some(color)
}

fn split_top_level(text: &str, sep: char) -> Vec<String> {
    let mut parts = Vec::new();
    let mut depth = 0i32;
    let mut current = String::new();
    for c in text.chars() {
        match c {
            '(' => depth += 1,
            ')' => depth -= 1,
            _ => {}
        }
        if c == sep && depth == 0 {
            parts.push(std::mem::take(&mut current));
        } else {
            current.push(c);
        }
    }
    parts.push(current);
    parts
}

/// 値が参照する変数の名前（`var(--x)` の `x`）。
fn var_names(value: &str) -> Vec<String> {
    value
        .split("var(--")
        .skip(1)
        .filter_map(|rest| {
            let end = rest.find([')', ','])?;
            Some(rest[..end].trim().to_string())
        })
        .collect()
}

/// 同じ規則に文字の色と背景の両方を書いたものを測る。
///
/// 配色のトークンにない変数（`--tone`・`--tone-fill`・`--entry` など、区画のファイルで状態ごとに置く
/// もの）を使う規則は、その変数をすべて置いている規則ごとに入れて測る。透ける文字の色（枠に使う
/// `--line-strong` など）を置く規則は、文字の色の組から外す。
fn rule_contrast_gaps() -> (Vec<Gap>, usize) {
    let mut gaps = Vec::new();
    let mut checked = 0;
    let themes = themes();
    let sheets: Vec<(String, Vec<Rule>)> = css_files()
        .iter()
        .map(|path| {
            (
                relative(path),
                rules(&std::fs::read_to_string(path).unwrap()),
            )
        })
        .collect();
    // 区画のファイルで変数を置く規則：選び方と、置いた変数。
    let definers: Vec<(String, Tokens)> = sheets
        .iter()
        .flat_map(|(_, rules)| rules)
        .filter_map(|(selector, decls)| {
            let vars: Tokens = decls
                .iter()
                .filter_map(|(name, value)| {
                    Some((name.strip_prefix("--")?.to_string(), value.clone()))
                })
                .collect();
            (!vars.is_empty()).then(|| (one_line(selector), vars))
        })
        .collect();
    for (file, rules) in &sheets {
        for (selector, decls) in rules {
            let find = |names: &[&str]| {
                decls
                    .iter()
                    .rev()
                    .find(|(name, _)| names.contains(&name.as_str()))
                    .map(|(_, value)| value.trim_end_matches("!important").trim().to_string())
            };
            let (Some(fg), Some(bg)) =
                (find(&["color"]), find(&["background", "background-color"]))
            else {
                continue;
            };
            for (theme, tokens) in &themes {
                let missing: Vec<String> = var_names(&fg)
                    .into_iter()
                    .chain(var_names(&bg))
                    .filter(|name| !tokens.contains_key(name))
                    .collect();
                // 入れて測る組：足りない変数がなければトークンだけ、あれば置いている規則ごと。
                let mut cases: Vec<(Option<&str>, Tokens)> = Vec::new();
                if missing.is_empty() {
                    cases.push((None, tokens.clone()));
                } else {
                    for (definer, vars) in &definers {
                        if missing.iter().all(|name| vars.contains_key(name)) {
                            let mut merged = tokens.clone();
                            merged.extend(vars.clone());
                            cases.push((Some(definer.as_str()), merged));
                        }
                    }
                }
                for (definer, tokens) in cases {
                    let (Some(fg_color), Some(bg_color)) =
                        (resolve(&tokens, &fg), background_color(&tokens, &bg))
                    else {
                        continue;
                    };
                    if definer.is_some() && !fg_color.opaque() {
                        continue;
                    }
                    checked += 1;
                    let ratio = contrast(fg_color.over(bg_color), bg_color);
                    if ratio + 1e-9 < MIN_TEXT_CONTRAST {
                        let with = definer.map(|d| format!(" with {d}")).unwrap_or_default();
                        gaps.push(Gap {
                            kind: "contrast",
                            file: file.clone(),
                            key: format!("{}{with} ({theme})", one_line(selector)),
                            detail: format!("{fg} on {bg}: {ratio:.2}:1"),
                        });
                    }
                }
            }
        }
    }
    (gaps, checked)
}

fn one_line(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn css_files() -> Vec<PathBuf> {
    let mut files: Vec<PathBuf> = std::fs::read_dir(crate_dir().join("style"))
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .filter(|path| path.extension().is_some_and(|ext| ext == "css"))
        .collect();
    files.sort();
    files
}

fn relative(path: &Path) -> String {
    path.strip_prefix(crate_dir())
        .unwrap_or(path)
        .to_string_lossy()
        .replace('\\', "/")
}

// ---------------------------------------------------------------------------------------------
// 名前

/// Rust のソースのコメントを空白にする（位置は変えない）。文字列の中はそのまま。
fn blank_comments(src: &str) -> String {
    let bytes = src.as_bytes();
    let mut out = bytes.to_vec();
    let mut i = 0;
    while i < bytes.len() {
        match bytes[i] {
            b'"' => i = skip_string(bytes, i),
            b'/' if bytes.get(i + 1) == Some(&b'/') => {
                while i < bytes.len() && bytes[i] != b'\n' {
                    out[i] = b' ';
                    i += 1;
                }
            }
            b'/' if bytes.get(i + 1) == Some(&b'*') => {
                let mut depth = 0;
                while i < bytes.len() {
                    if bytes[i] == b'/' && bytes.get(i + 1) == Some(&b'*') {
                        depth += 1;
                        out[i] = b' ';
                        out[i + 1] = b' ';
                        i += 2;
                    } else if bytes[i] == b'*' && bytes.get(i + 1) == Some(&b'/') {
                        depth -= 1;
                        out[i] = b' ';
                        out[i + 1] = b' ';
                        i += 2;
                        if depth == 0 {
                            break;
                        }
                    } else {
                        if bytes[i] != b'\n' {
                            out[i] = b' ';
                        }
                        i += 1;
                    }
                }
            }
            _ => i += 1,
        }
    }
    String::from_utf8(out).unwrap_or_else(|_| src.to_string())
}

/// `"` から、閉じの `"` の次まで進める。
fn skip_string(bytes: &[u8], start: usize) -> usize {
    let mut i = start + 1;
    while i < bytes.len() {
        match bytes[i] {
            b'\\' => i += 2,
            b'"' => return i + 1,
            _ => i += 1,
        }
    }
    i
}

/// 文字の字句（`'a'`・`'\n'`）なら、その次の位置。生存期間（`'a`）なら `None`。
fn skip_char_literal(bytes: &[u8], start: usize) -> Option<usize> {
    let rest = &bytes[start + 1..];
    if rest.first() == Some(&b'\\') {
        let close = rest.iter().skip(1).position(|b| *b == b'\'')?;
        return Some(start + 1 + 1 + close + 1);
    }
    let text = std::str::from_utf8(rest).ok()?;
    let mut chars = text.char_indices();
    let (_, _) = chars.next()?;
    let (at, next) = chars.next()?;
    (next == '\'').then_some(start + 1 + at + 1)
}

/// 開きの札（`<name 属性…>`）。
#[derive(Debug)]
struct Tag {
    name: String,
    /// 属性の名前と、文字の値（式の値は `None`）。
    attrs: Vec<(String, Option<String>)>,
    start: usize,
    end: usize,
    self_closing: bool,
}

impl Tag {
    fn attr(&self, name: &str) -> Option<&Option<String>> {
        self.attrs
            .iter()
            .find(|(attr, _)| attr == name)
            .map(|(_, value)| value)
    }

    /// 属性があり、値が空の文字でない。
    fn has(&self, name: &str) -> bool {
        matches!(self.attr(name), Some(value) if value.as_deref() != Some(""))
    }

    /// 結果の表で場所を見分ける鍵。`data-ui`、なければ `class`、なければ `id` の値。
    fn key(&self) -> String {
        for name in ["data-ui", "class", "id", "type", "placeholder"] {
            if let Some(Some(value)) = self.attr(name) {
                return format!("<{} {name}=\"{value}\">", self.name);
            }
        }
        format!("<{}>", self.name)
    }
}

/// `at` の `<` から開きの札を読む。札でなければ `None`。
fn read_tag(src: &str, at: usize) -> Option<Tag> {
    let bytes = src.as_bytes();
    let name_start = at + 1;
    let mut i = name_start;
    while i < bytes.len() && (bytes[i].is_ascii_alphanumeric() || bytes[i] == b'_') {
        i += 1;
    }
    if i == name_start || !bytes[name_start].is_ascii_alphabetic() {
        return None;
    }
    let name = src[name_start..i].to_string();
    // 札の名前の次は空白・`>`・`/` のどれか（`Vec<String>` などの型を札と取り違えない）。
    if !matches!(
        bytes.get(i),
        Some(b' ' | b'\n' | b'\t' | b'\r' | b'>' | b'/')
    ) {
        return None;
    }
    let mut attrs = Vec::new();
    let mut depth = 0i32;
    let mut angle = 0i32;
    while i < bytes.len() {
        let b = bytes[i];
        match b {
            b'"' => {
                i = skip_string(bytes, i);
                continue;
            }
            b'\'' => {
                if let Some(next) = skip_char_literal(bytes, i) {
                    i = next;
                    continue;
                }
            }
            b'(' | b'{' | b'[' => depth += 1,
            b')' | b'}' | b']' => depth -= 1,
            b'<' if depth == 0 && i >= 2 && &bytes[i - 2..i] == b"::" => angle += 1,
            b'>' if depth == 0 => {
                let prev = bytes[..i].iter().rev().find(|b| !b.is_ascii_whitespace());
                if i > 0 && matches!(bytes[i - 1], b'=' | b'-') {
                    // `=>`・`->`
                } else if angle > 0 {
                    angle -= 1;
                } else {
                    let self_closing = prev == Some(&b'/');
                    return Some(Tag {
                        name,
                        attrs,
                        start: at,
                        end: i + 1,
                        self_closing,
                    });
                }
            }
            _ => {}
        }
        // 深さ 0 で、空白の次に始まる `名前=` を属性として読む。
        if depth == 0
            && angle == 0
            && i > 0
            && bytes[i - 1].is_ascii_whitespace()
            && (b.is_ascii_alphabetic() || b == b'_')
        {
            let mut j = i;
            while j < bytes.len()
                && (bytes[j].is_ascii_alphanumeric() || matches!(bytes[j], b'_' | b'-' | b':'))
            {
                j += 1;
            }
            let attr = src[i..j].to_string();
            let is_assign =
                bytes.get(j) == Some(&b'=') && !matches!(bytes.get(j + 1), Some(b'=' | b'>'));
            let next = bytes[j..].iter().find(|b| !b.is_ascii_whitespace());
            if is_assign {
                let value = (bytes.get(j + 1) == Some(&b'"')).then(|| {
                    let close = skip_string(bytes, j + 1);
                    src[j + 2..close - 1].to_string()
                });
                attrs.push((attr, value));
                i = j + 1;
                continue;
            } else if matches!(next, Some(b'>' | b'/'))
                || bytes.get(j).is_some_and(u8::is_ascii_whitespace)
            {
                // 値のない属性（`disabled` など）。式の途中の語もここに来るが、名前を見る属性には影響しない。
                if !attr.contains(':') {
                    attrs.push((attr, Some(String::new())));
                }
            }
            i = j;
            continue;
        }
        i += 1;
    }
    None
}

/// `at` から、文字列と括弧の外で `needle` が現れる位置。
fn find_outside_strings(src: &str, from: usize, needle: &str) -> Option<usize> {
    let bytes = src.as_bytes();
    let mut i = from;
    while i < bytes.len() {
        if bytes[i] == b'"' {
            i = skip_string(bytes, i);
            continue;
        }
        if src[i..].starts_with(needle) {
            return Some(i);
        }
        i += 1;
    }
    None
}

/// ボタンの中身から名前になりそうなもの。
#[derive(Debug, PartialEq)]
enum Content {
    /// 文字・式・部品があり、名前になる（式の中身は分からないので、名前になるとみなす）。
    Named,
    /// 記号だけの文字（「×」「›」など）。
    SymbolOnly,
    /// 名前になるものがない（記号の絵だけなど）。
    Empty,
}

fn button_content(body: &str) -> Content {
    let bytes = body.as_bytes();
    let mut symbols = false;
    let mut i = 0;
    while i < bytes.len() {
        match bytes[i] {
            b'"' => {
                let end = skip_string(bytes, i);
                let text = &body[i + 1..end.saturating_sub(1)];
                if text.chars().any(char::is_alphanumeric) {
                    return Content::Named;
                }
                if !text.trim().is_empty() {
                    symbols = true;
                }
                i = end;
            }
            b'<' => {
                if bytes.get(i + 1) == Some(&b'/') {
                    i = body[i..].find('>').map_or(bytes.len(), |end| i + end + 1);
                    continue;
                }
                match read_tag(body, i) {
                    Some(tag) => {
                        // 部品（大文字で始まる）の中は分からない。名前のある子も名前になる。
                        if tag.name.starts_with(|c: char| c.is_ascii_uppercase())
                            || tag.has("aria-label")
                            || (tag.name == "img" && tag.has("alt"))
                        {
                            return Content::Named;
                        }
                        i = tag.end;
                    }
                    None => i += 1,
                }
            }
            b'{' => {
                let mut depth = 0;
                let start = i;
                while i < bytes.len() {
                    match bytes[i] {
                        b'"' => {
                            i = skip_string(bytes, i);
                            continue;
                        }
                        b'{' => depth += 1,
                        b'}' => {
                            depth -= 1;
                            if depth == 0 {
                                break;
                            }
                        }
                        _ => {}
                    }
                    i += 1;
                }
                let expr = body[start + 1..i.min(bytes.len())].trim();
                // 記号の絵を出すだけの呼び出し（`close_icon()` など）は名前にならない。
                let icon_only = expr.ends_with("_icon()") && !expr.contains(char::is_whitespace);
                if !icon_only {
                    return Content::Named;
                }
                i += 1;
            }
            _ => i += 1,
        }
    }
    if symbols {
        Content::SymbolOnly
    } else {
        Content::Empty
    }
}

/// `<label>` の中か（最後に開いた `<label` が、最後の `</label>` より後ろ）。
fn inside_label(src: &str, at: usize) -> bool {
    let before = &src[..at];
    let open = before
        .rfind("<label ")
        .into_iter()
        .chain(before.rfind("<label>"))
        .max();
    let close = before.rfind("</label>");
    match (open, close) {
        (Some(open), Some(close)) => open > close,
        (Some(_), None) => true,
        _ => false,
    }
}

fn rust_files(dir: &Path, out: &mut Vec<PathBuf>) {
    let mut entries: Vec<PathBuf> = std::fs::read_dir(dir)
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .collect();
    entries.sort();
    for path in entries {
        if path.is_dir() {
            rust_files(&path, out);
        } else if path.extension().is_some_and(|ext| ext == "rs") {
            out.push(path);
        }
    }
}

fn line_of(src: &str, at: usize) -> usize {
    src[..at].matches('\n').count() + 1
}

/// 1つのソースの名前の欠け。
fn name_gaps_in(file: &str, raw: &str) -> Vec<Gap> {
    let src = blank_comments(raw);
    let mut gaps = Vec::new();
    let mut push = |tag: &Tag, what: &str| {
        gaps.push(Gap {
            kind: "name",
            file: file.to_string(),
            key: tag.key(),
            detail: format!("{}行目: {what}", line_of(&src, tag.start)),
        });
    };
    let named_by_attr =
        |tag: &Tag| tag.has("aria-label") || tag.has("aria-labelledby") || tag.has("title");
    let hidden = |tag: &Tag| {
        matches!(tag.attr("aria-hidden"), Some(Some(v)) if v == "true")
            || matches!(tag.attr("role"), Some(Some(v)) if v == "none" || v == "presentation")
    };
    let bytes = src.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        match bytes[i] {
            b'"' => {
                i = skip_string(bytes, i);
                continue;
            }
            b'<' => {}
            _ => {
                i += 1;
                continue;
            }
        }
        let Some(tag) = read_tag(&src, i) else {
            i += 1;
            continue;
        };
        match tag.name.as_str() {
            "button" if !hidden(&tag) && !named_by_attr(&tag) => {
                let body = if tag.self_closing {
                    ""
                } else {
                    let close = find_outside_strings(&src, tag.end, "</button>").unwrap_or(tag.end);
                    &src[tag.end..close]
                };
                match button_content(body) {
                    Content::Named => {}
                    Content::SymbolOnly => push(
                        &tag,
                        "ボタンの名前が記号だけ（aria-label か title で言葉の名前を付ける）",
                    ),
                    Content::Empty => push(
                        &tag,
                        "ボタンに名前がない（文字、aria-label、title のどれかを付ける）",
                    ),
                }
            }
            "input" | "textarea" | "select" => {
                let kind = tag.attr("type").cloned().flatten().unwrap_or_default();
                let exempt = matches!(
                    kind.as_str(),
                    "hidden" | "submit" | "button" | "reset" | "image"
                );
                let labeled = named_by_attr(&tag)
                    || (tag.name != "select" && tag.has("placeholder"))
                    || inside_label(&src, tag.start)
                    || matches!(tag.attr("id"), Some(Some(id)) if src.contains(&format!("for=\"{id}\"")));
                if !exempt && !hidden(&tag) && !labeled {
                    push(
                        &tag,
                        "入力欄に名前がない（<label> で囲む、aria-label、placeholder のどれかを付ける）",
                    );
                }
            }
            "img" if !hidden(&tag) && tag.attr("alt").is_none() && !named_by_attr(&tag) => {
                push(&tag, "画像に alt がない（飾りなら alt=\"\"）");
            }
            _ => {}
        }
        i = tag.end;
    }
    gaps
}

fn name_gaps() -> Vec<Gap> {
    let mut files = Vec::new();
    rust_files(&crate_dir().join("src"), &mut files);
    files
        .iter()
        .flat_map(|path| {
            let raw = std::fs::read_to_string(path).unwrap();
            name_gaps_in(&relative(path), &raw)
        })
        .collect()
}

// ---------------------------------------------------------------------------------------------
// 前からある欠けの表

// ---------------------------------------------------------------------------------------------
// キーボード：押せる要素に Tab で届き、キーで動かせるか（axe-core の scrollable-region-focusable や
// eslint-plugin-jsx-a11y の click-events-have-key-events・no-static-element-interactions・
// no-positive-tabindex に合わせた）。

/// 生まれつき Tab で届き、キーで押せる札。
const NATIVE_INTERACTIVE: &[&str] = &[
    "a", "button", "input", "select", "textarea", "summary", "option", "label", "details", "form",
];

/// 押すと動く出来事。キーで同じことができないと、マウスや指だけの操作になる。
const POINTER_EVENTS: &[&str] = &["on:click", "on:dblclick", "on:mousedown", "on:mouseup"];

/// 部品の役割。付けたら Tab で届き（tabindex）、キーで動く（on:keydown など）ことが要る。
const WIDGET_ROLES: &[&str] = &[
    "button",
    "link",
    "checkbox",
    "menuitem",
    "menuitemcheckbox",
    "menuitemradio",
    "option",
    "radio",
    "switch",
    "tab",
    "treeitem",
    "gridcell",
    "slider",
    "spinbutton",
    "combobox",
    "textbox",
    "searchbox",
];

/// 開きの札から、それに対応する閉じの札の前までの中身。自分で閉じる札は空。
fn element_body<'a>(src: &'a str, tag: &Tag) -> &'a str {
    if tag.self_closing {
        return "";
    }
    let close = format!("</{}>", tag.name);
    let bytes = src.as_bytes();
    let mut depth = 1;
    let mut i = tag.end;
    while i < bytes.len() {
        if bytes[i] == b'"' {
            i = skip_string(bytes, i);
            continue;
        }
        if src[i..].starts_with(&close) {
            depth -= 1;
            if depth == 0 {
                return &src[tag.end..i];
            }
            i += close.len();
            continue;
        }
        if bytes[i] == b'<'
            && let Some(inner) = read_tag(src, i)
        {
            if inner.name == tag.name && !inner.self_closing {
                depth += 1;
            }
            i = inner.end;
            continue;
        }
        i += 1;
    }
    &src[tag.end..]
}

fn attr_is(tag: &Tag, name: &str, values: &[&str]) -> bool {
    matches!(tag.attr(name), Some(Some(v)) if values.contains(&v.as_str()))
}

fn has_event(tag: &Tag, names: &[&str]) -> bool {
    tag.attrs
        .iter()
        .any(|(attr, _)| names.contains(&attr.as_str()))
}

fn keyboard_gaps_in(file: &str, raw: &str) -> Vec<Gap> {
    let src = blank_comments(raw);
    let mut gaps = Vec::new();
    let mut push = |tag: &Tag, kind: &'static str, what: &str| {
        gaps.push(Gap {
            kind,
            file: file.to_string(),
            key: tag.key(),
            detail: format!("{}行目: {what}", line_of(&src, tag.start)),
        });
    };
    let handles_escape = src.contains("\"Escape\"");
    let bytes = src.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        match bytes[i] {
            b'"' => {
                i = skip_string(bytes, i);
                continue;
            }
            b'<' => {}
            _ => {
                i += 1;
                continue;
            }
        }
        let Some(tag) = read_tag(&src, i) else {
            i += 1;
            continue;
        };
        // 部品（大文字で始まる名前）は中で札を書くので、ここでは見ない。
        let element = tag.name.starts_with(|c: char| c.is_ascii_lowercase());
        let hidden = attr_is(&tag, "aria-hidden", &["true"]);
        if let Some(Some(value)) = tag.attr("tabindex")
            && value.trim().parse::<i32>().is_ok_and(|n| n > 0)
        {
            push(
                &tag,
                "keyboard",
                "tabindex が正の数（焦点の順が画面の順とずれる。0 か -1 にする）",
            );
        }
        if element
            && !hidden
            && !NATIVE_INTERACTIVE.contains(&tag.name.as_str())
            && has_event(&tag, POINTER_EVENTS)
        {
            let widget = matches!(tag.attr("role"), Some(Some(role)) if WIDGET_ROLES.contains(&role.as_str()));
            if widget {
                if !tag.attrs.iter().any(|(attr, _)| attr == "tabindex")
                    || !has_event(&tag, &["on:keydown", "on:keyup", "on:keypress"])
                {
                    push(
                        &tag,
                        "keyboard",
                        "役割は部品だが、Tab で届かないかキーで動かない（tabindex と on:keydown を付ける）",
                    );
                }
            } else {
                // 中身のない幕（背景を押して閉じる）と、中に押せる部品がある囲みは、キーで同じことが
                // できる（閉じるボタン・中の部品）。それ以外はマウスや指だけになる。
                let body = element_body(&src, &tag);
                let reachable = body.trim().is_empty()
                    || body.contains("<button")
                    || body.contains("<a ")
                    || body.contains("<a\n");
                if !reachable {
                    push(
                        &tag,
                        "keyboard",
                        "押せるが、キーボードでは届かない（<button> にするか、role・tabindex・on:keydown を付ける）",
                    );
                }
            }
        }
        if element && attr_is(&tag, "role", &["dialog", "alertdialog"]) {
            if !(tag.has("aria-label") || tag.has("aria-labelledby")) {
                push(
                    &tag,
                    "dialog",
                    "対話の窓に名前がない（aria-label か aria-labelledby を付ける）",
                );
            }
            if !handles_escape {
                push(
                    &tag,
                    "dialog",
                    "対話の窓を Esc で閉じられない（同じファイルで \"Escape\" のキーを受ける）",
                );
            }
        }
        i = tag.end;
    }
    gaps
}

fn source_files() -> Vec<(String, String)> {
    let mut files = Vec::new();
    rust_files(&crate_dir().join("src"), &mut files);
    files
        .iter()
        .map(|path| (relative(path), std::fs::read_to_string(path).unwrap()))
        .collect()
}

fn keyboard_gaps() -> Vec<Gap> {
    source_files()
        .iter()
        .flat_map(|(file, raw)| keyboard_gaps_in(file, raw))
        .collect()
}

// ---------------------------------------------------------------------------------------------
// 焦点の枠：消したら、代わりの見た目を付ける（WCAG 2.4.7）。

/// 焦点の枠の代わりになる見た目。
const FOCUS_REPLACEMENTS: &[&str] = &[
    "border",
    "border-color",
    "border-bottom",
    "border-bottom-color",
    "box-shadow",
    "background",
    "background-color",
    "text-decoration",
];

/// 焦点の枠を消す宣言か。
fn removes_outline(name: &str, value: &str) -> bool {
    let value = value.trim_end_matches("!important").trim();
    match name {
        "outline" => matches!(value, "none" | "0" | "0px") || value.starts_with("none "),
        "outline-style" => value == "none",
        "outline-width" => matches!(value, "0" | "0px"),
        _ => false,
    }
}

/// 選び方の最後の組の、いちばん後ろの class（`.a .b:focus` なら `b`）。
fn last_class(selector: &str) -> Option<&str> {
    let last = selector.split_whitespace().last()?;
    let dot = last.rfind('.')?;
    let rest = &last[dot + 1..];
    let end = rest
        .find(|c: char| !(c.is_ascii_alphanumeric() || c == '-' || c == '_'))
        .unwrap_or(rest.len());
    Some(&rest[..end])
}

/// `tabindex="-1"` を付けた札の class。プログラムで焦点を移す囲み（対話の窓など）で、
/// 枠を出さないのが普通なもの。
fn programmatic_focus_classes(sources: &[(String, String)]) -> Vec<String> {
    let mut out = Vec::new();
    for (_, raw) in sources {
        let src = blank_comments(raw);
        let bytes = src.as_bytes();
        let mut i = 0;
        while i < bytes.len() {
            if bytes[i] == b'"' {
                i = skip_string(bytes, i);
                continue;
            }
            if bytes[i] == b'<'
                && let Some(tag) = read_tag(&src, i)
            {
                if attr_is(&tag, "tabindex", &["-1"])
                    && let Some(Some(class)) = tag.attr("class")
                {
                    out.extend(class.split_whitespace().map(str::to_string));
                }
                i = tag.end;
                continue;
            }
            i += 1;
        }
    }
    out
}

fn focus_gaps_in(css: &[(String, String)], sources: &[(String, String)]) -> Vec<Gap> {
    let quiet = programmatic_focus_classes(sources);
    let mut gaps = Vec::new();
    for (file, text) in css {
        for (selector, decls) in rules(text) {
            if !decls
                .iter()
                .any(|(name, value)| removes_outline(name, value))
            {
                continue;
            }
            if decls
                .iter()
                .any(|(name, _)| FOCUS_REPLACEMENTS.contains(&name.as_str()))
            {
                continue;
            }
            let all_quiet = split_top_level(&selector, ',')
                .iter()
                .all(|part| last_class(part).is_some_and(|class| quiet.iter().any(|q| q == class)));
            if all_quiet {
                continue;
            }
            gaps.push(Gap {
                kind: "focus",
                file: file.clone(),
                key: one_line(&selector),
                detail: "焦点の枠を消したが、代わりの見た目がない（border・box-shadow・background のどれかを変える）"
                    .to_string(),
            });
        }
    }
    gaps
}

fn css_texts() -> Vec<(String, String)> {
    css_files()
        .iter()
        .map(|path| (relative(path), std::fs::read_to_string(path).unwrap()))
        .collect()
}

// ---------------------------------------------------------------------------------------------
// 動き：動きを減らす設定（prefers-reduced-motion: reduce）で止まるか（WCAG 2.3.3）。

/// `prefers-reduced-motion: reduce` の中の規則。
fn reduced_motion_rules(css: &str) -> Vec<Rule> {
    let css = strip_css_comments(css);
    let bytes = css.as_bytes();
    let mut out = Vec::new();
    let mut from = 0;
    while let Some(at) = css[from..].find("@media") {
        let start = from + at;
        let Some(open) = css[start..].find('{').map(|o| start + o) else {
            break;
        };
        let head: String = css[start..open].split_whitespace().collect();
        let mut depth = 0;
        let mut close = open;
        for (k, b) in bytes.iter().enumerate().skip(open) {
            match b {
                b'{' => depth += 1,
                b'}' => {
                    depth -= 1;
                    if depth == 0 {
                        close = k;
                        break;
                    }
                }
                _ => {}
            }
        }
        if head.contains("prefers-reduced-motion:reduce") {
            out.extend(rules(&css[open + 1..close]));
        }
        from = close.max(open) + 1;
    }
    out
}

fn moves(name: &str, value: &str) -> bool {
    let value = value.trim_end_matches("!important").trim();
    match name {
        "animation" | "animation-name" => value != "none",
        "transition" => !matches!(value, "none" | "0s" | "0" | "none 0s"),
        "transition-property" => value != "none",
        _ => false,
    }
}

fn stops(name: &str, value: &str) -> bool {
    let value = value.trim_end_matches("!important").trim();
    match name {
        "animation" | "animation-name" | "transition" | "transition-property" => {
            value == "none" || value.starts_with("none ")
        }
        "animation-duration" | "transition-duration" => value
            .trim_end_matches('s')
            .trim_end_matches('m')
            .parse::<f64>()
            .is_ok_and(|n| n <= 0.01),
        "display" => value == "none",
        _ => false,
    }
}

fn motion_gaps_in(css: &[(String, String)], sources: &[(String, String)]) -> Vec<Gap> {
    let mut reduced: Vec<Rule> = Vec::new();
    for (_, text) in css {
        reduced.extend(reduced_motion_rules(text));
    }
    let stopped = |selector: &str| {
        reduced.iter().any(|(sel, decls)| {
            let covers = split_top_level(sel, ',')
                .iter()
                .any(|part| one_line(part) == "*" || one_line(part) == selector);
            covers && decls.iter().any(|(name, value)| stops(name, value))
        })
    };
    let mut gaps = Vec::new();
    for (file, text) in css {
        let inside: Vec<String> = reduced_motion_rules(text)
            .iter()
            .map(|(sel, _)| one_line(sel))
            .collect();
        for (selector, decls) in rules(text) {
            let flat = one_line(&selector);
            if inside.contains(&flat) || !decls.iter().any(|(name, value)| moves(name, value)) {
                continue;
            }
            for part in split_top_level(&selector, ',') {
                let part = one_line(&part);
                if !stopped(&part) {
                    gaps.push(Gap {
                        kind: "motion",
                        file: file.clone(),
                        key: part,
                        detail: "動きを減らす設定で止まらない（@media (prefers-reduced-motion: reduce) で animation: none などを付ける）"
                            .to_string(),
                    });
                }
            }
        }
        if text.contains("scroll-behavior: smooth") && !text.contains("prefers-reduced-motion") {
            gaps.push(Gap {
                kind: "motion",
                file: file.clone(),
                key: "scroll-behavior: smooth".to_string(),
                detail: "滑らかなスクロールが、動きを減らす設定でも止まらない".to_string(),
            });
        }
    }
    for (file, raw) in sources {
        let src = blank_comments(raw);
        if src.contains("ScrollBehavior::Smooth") && !src.contains("prefers-reduced-motion") {
            gaps.push(Gap {
                kind: "motion",
                file: file.clone(),
                key: "ScrollBehavior::Smooth".to_string(),
                detail:
                    "滑らかなスクロールが、動きを減らす設定でも止まらない（matchMedia で確かめる）"
                        .to_string(),
            });
        }
    }
    gaps
}

#[derive(Debug, Clone)]
struct Gap {
    kind: &'static str,
    file: String,
    key: String,
    detail: String,
}

impl Gap {
    fn id(&self) -> String {
        format!("{}\t{}\t{}", self.kind, self.file, self.key)
    }
}

const BASELINE: &str = "a11y-baseline.txt";
const BASELINE_HEAD: &str = "\
# 前からあるアクセシビリティの欠け（#220）。tests/a11y.rs が見る。1行に1件、種類・ファイル・場所をタブで区切る。
# 欠けを直したら、その行を消す（DECK_A11Y_UPDATE=1 cargo test -p deck-web --test a11y で書き直せる）。
# 新しい欠けは、ここに足さずに直す。
";

fn counts<'a>(ids: impl Iterator<Item = &'a str>) -> BTreeMap<&'a str, usize> {
    let mut map = BTreeMap::new();
    for id in ids {
        *map.entry(id).or_insert(0) += 1;
    }
    map
}

#[test]
fn accessibility_gaps_do_not_grow() {
    let mut gaps = token_contrast_gaps();
    let (rule_gaps, rule_pairs) = rule_contrast_gaps();
    gaps.extend(rule_gaps);
    // 検査が何も読まずに通ってしまわないように、読んだ数の下限を見る。
    assert!(
        rule_pairs >= 200,
        "CSS の文字と背景の組を {rule_pairs} 組しか測れていない"
    );
    gaps.extend(name_gaps());
    gaps.extend(keyboard_gaps());
    let (css, sources) = (css_texts(), source_files());
    gaps.extend(focus_gaps_in(&css, &sources));
    gaps.extend(motion_gaps_in(&css, &sources));
    let ids: Vec<String> = gaps.iter().map(Gap::id).collect();

    let path = crate_dir().join(BASELINE);
    if std::env::var_os("DECK_A11Y_UPDATE").is_some() {
        let mut sorted = ids.clone();
        sorted.sort();
        let mut text = BASELINE_HEAD.to_string();
        for id in sorted {
            text.push_str(&id);
            text.push('\n');
        }
        std::fs::write(&path, text).unwrap();
        return;
    }
    let baseline = std::fs::read_to_string(&path).unwrap_or_default();
    let known = counts(
        baseline
            .lines()
            .filter(|line| !line.trim().is_empty() && !line.starts_with('#')),
    );
    let found = counts(ids.iter().map(String::as_str));

    let mut message = String::new();
    for (id, n) in &found {
        let before = known.get(id).copied().unwrap_or(0);
        if *n > before {
            let _ = writeln!(
                message,
                "新しい欠け（{} 件増えた）: {}",
                n - before,
                id.replace('\t', " ")
            );
            for gap in gaps.iter().filter(|gap| gap.id() == *id) {
                let _ = writeln!(message, "    {}", gap.detail);
            }
        }
    }
    for (id, n) in &known {
        let now = found.get(id).copied().unwrap_or(0);
        if *n > now {
            let _ = writeln!(
                message,
                "直った欠け（{} 件）: {} — {BASELINE} から消す",
                n - now,
                id.replace('\t', " ")
            );
        }
    }
    assert!(
        message.is_empty(),
        "アクセシビリティの欠けが表（{BASELINE}）と合わない:\n{message}"
    );
}

// ---------------------------------------------------------------------------------------------
// 検査そのものの試験

#[test]
fn contrast_matches_known_values() {
    let black = parse_hex("#000").unwrap();
    let white = parse_hex("#ffffff").unwrap();
    assert!((contrast(black, white) - 21.0).abs() < 1e-9);
    // WebAIM などで知られた値：#767676 は白の上で 4.54:1。
    let grey = parse_hex("#767676").unwrap();
    assert!((contrast(grey, white) - 4.54).abs() < 0.01);
    let half = parse_rgb("rgb(0 0 0 / 0.5)").unwrap();
    let mixed = half.over(white);
    assert!((mixed.r - 127.5).abs() < 1e-9);
    assert_eq!(parse_rgb("rgba(1, 2, 3, 0.4)").unwrap().a, 0.4);
}

#[test]
fn backgrounds_stack_single_colour_gradients() {
    let mut tokens = Tokens::new();
    tokens.insert("fill".into(), "rgb(0 0 0 / 0.5)".into());
    tokens.insert("base".into(), "#ffffff".into());
    let bg = background_color(
        &tokens,
        "linear-gradient(var(--fill), var(--fill)), var(--base)",
    )
    .unwrap();
    assert!((bg.r - 127.5).abs() < 1e-9);
    assert_eq!(
        background_color(&tokens, "var(--fill)"),
        None,
        "下が透けると分からない"
    );
    assert_eq!(background_color(&tokens, "none"), None);
}

#[test]
fn finds_buttons_and_fields_without_names() {
    let src = r#"
        view! {
            <button type="button" class="ok" on:click=move |_| x.update(|n| *n += 1)>"閉じる"</button>
            <button type="button" class="titled" title="閉じる">{close_icon()}</button>
            <button type="button" class="icon-only" on:click=move |_| go()>{close_icon()}</button>
            <button class="symbol">"×"</button>
            <button class="dynamic">{move || label.get()}</button>
            <button class="part"><Count n=3 /></button>
            // <button class="in-comment"></button>
            <input type="text" class="bare" prop:value=move || v.get() />
            <input type="text" class="hinted" placeholder="名前" />
            <input type="hidden" class="hidden" />
            <label>"題" <input type="text" class="wrapped" /></label>
            <textarea class="area" aria-label="本文"></textarea>
            <select class="pick"><option>"a"</option></select>
            <img src="a.png" class="pic" />
            <img src="b.png" class="deco" alt="" />
            <div title=format!("{}", if a > b { 1 } else { 2 }) class="gt">"x"</div>
        }
    "#;
    let gaps = name_gaps_in("x.rs", src);
    let keys: Vec<&str> = gaps.iter().map(|gap| gap.key.as_str()).collect();
    assert_eq!(
        keys,
        [
            r#"<button class="icon-only">"#,
            r#"<button class="symbol">"#,
            r#"<input class="bare">"#,
            r#"<select class="pick">"#,
            r#"<img class="pic">"#,
        ],
        "{gaps:#?}"
    );
    assert!(gaps[1].detail.contains("記号だけ"));
    assert!(gaps[0].detail.starts_with("5行目"));
}

#[test]
fn reads_innermost_css_rules_inside_media() {
    let css = "/* c { } */ .a { color: var(--x); }\n@media (max-width: 10px) { .b .c { background: #fff; color: #000 } }";
    let rules = rules(css);
    assert_eq!(rules.len(), 2);
    assert_eq!(rules[0].0, ".a");
    assert_eq!(rules[1].0, ".b .c");
    assert_eq!(rules[1].1.len(), 2);
}

#[test]
fn finds_click_only_elements_and_dialogs_without_escape() {
    let src = r#"
view! {
    <div class="row" on:click=open>"本文"</div>
    <div class="backdrop" on:click=close></div>
    <div class="wrap" on:click=close><button>"閉じる"</button></div>
    <div class="widget" role="button" tabindex="0" on:click=go on:keydown=key>"行く"</div>
    <div class="half" role="button" on:click=go>"行く"</div>
    <span class="shortcut" aria-hidden="true" on:click=go>"→"</span>
    <a class="jump" tabindex="3" href="/x">"跳ぶ"</a>
    <Item on:click=go />
    <section class="box" role="dialog">"中身"</section>
}
"#;
    let gaps = keyboard_gaps_in("x.rs", src);
    let keys: Vec<(&str, &str)> = gaps.iter().map(|g| (g.kind, g.key.as_str())).collect();
    assert_eq!(
        keys,
        [
            ("keyboard", "<div class=\"row\">"),
            ("keyboard", "<div class=\"half\">"),
            ("keyboard", "<a class=\"jump\">"),
            ("dialog", "<section class=\"box\">"),
            ("dialog", "<section class=\"box\">"),
        ]
    );
    // Esc を受けるファイルなら、対話の窓の欠けは名前だけ。
    let with_escape = format!("{src}\nif key == \"Escape\" {{}}");
    let dialogs = keyboard_gaps_in("x.rs", &with_escape)
        .into_iter()
        .filter(|g| g.kind == "dialog")
        .count();
    assert_eq!(dialogs, 1);
}

#[test]
fn finds_removed_focus_outlines_without_a_replacement() {
    let css = vec![(
        "a.css".to_string(),
        ".bare:focus { outline: none; }\n\
         .ring:focus-visible { outline: 0; box-shadow: 0 0 0 2px var(--link); }\n\
         .panel:focus { outline: none; }"
            .to_string(),
    )];
    let sources = vec![(
        "p.rs".to_string(),
        r#"view! { <div class="panel" tabindex="-1">"x"</div> }"#.to_string(),
    )];
    let gaps = focus_gaps_in(&css, &sources);
    let keys: Vec<&str> = gaps.iter().map(|g| g.key.as_str()).collect();
    assert_eq!(keys, [".bare:focus"]);
}

#[test]
fn finds_motion_that_reduced_motion_does_not_stop() {
    let css = |text: &str| vec![("m.css".to_string(), text.to_string())];
    let moving =
        ".spin { animation: spin 1s linear infinite; }\n.fade { transition: opacity 0.2s; }";
    let keys = |text: &str| -> Vec<String> {
        motion_gaps_in(&css(text), &[])
            .into_iter()
            .map(|g| g.key)
            .collect()
    };
    assert_eq!(keys(moving), [".spin", ".fade"]);
    let one_stopped = format!(
        "{moving}\n@media (prefers-reduced-motion: reduce) {{ .spin {{ animation: none; }} }}"
    );
    assert_eq!(keys(&one_stopped), [".fade"]);
    let all_stopped = format!(
        "{moving}\n@media (prefers-reduced-motion: reduce) {{ * {{ animation-duration: 0.01ms !important; transition: none !important; }} }}"
    );
    assert!(keys(&all_stopped).is_empty());
    let smooth = vec![(
        "s.rs".to_string(),
        "options.set_behavior(web_sys::ScrollBehavior::Smooth);".to_string(),
    )];
    assert_eq!(motion_gaps_in(&[], &smooth).len(), 1);
}
