//! 添える画像への注釈（#263）の、ブラウザなしで試せる決め事。画面は `view/annotate.rs`。
//!
//! 注釈は、枠・矢印・メモの3種類。どれも元の画像の画素の座標（左上が (0, 0)、右と下へ増える）で
//! 持ち、元の画像は書き換えない。決めると、番号を描き込んだ画像を別に作って添え直し、入力欄には
//! 番号ごとの座標と文を書いた1段落を入れる。
//!
//! 番号を描き込むのは、画像の中に印と番号を置くと、モデルがその場所を指して話しやすくなるため
//! （Set-of-Mark prompting、<https://arxiv.org/abs/2310.11441>）。座標は画素で書く。Claude は
//! 画素の座標をいちばん正しく扱い、0〜1000 のような割合の座標は苦手（Anthropic の
//! 「Coordinates and bounding boxes」、
//! <https://platform.claude.com/docs/en/build-with-claude/vision-coordinates>）。Claude は大きい画像を
//! 縮めて見るので、段落には画像の大きさも書いて、縮めた先の座標へ直せるようにする。

use crate::composer::{self, InsertAt, InsertShape, Inserted};

/// 1枚に付けられる注釈の数の上限（番号が読めなくなる前に止める）。
pub const MAX_MARKS: usize = 20;
/// メモの文の長さの上限（文字）。
pub const MAX_NOTE_CHARS: usize = 200;
/// 枠と矢印として残す、引いた長さの下限（画素）。これより短いのは押し間違いとして捨てる。
const MIN_DRAG: f64 = 6.0;
/// 段落の見出し。描き直したときに、前の段落を見つけて置き換えるのにも使う。
const HEADING: &str = "［画像への注釈］";

/// 注釈の種類。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Tool {
    /// 四角い枠。`from` と `to` が向かい合う角。
    Frame,
    /// 矢印。`from` が根元、`to` が先。
    Arrow,
    /// 1点に付けるメモ。`from` と `to` は同じ点。
    Note,
}

impl Tool {
    pub const ALL: [Tool; 3] = [Tool::Frame, Tool::Arrow, Tool::Note];

    pub fn label(self) -> &'static str {
        match self {
            Tool::Frame => "枠",
            Tool::Arrow => "矢印",
            Tool::Note => "メモ",
        }
    }
}

/// 画像の中の1点（画素）。
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Point {
    pub x: f64,
    pub y: f64,
}

/// 注釈1つ。
#[derive(Debug, Clone, PartialEq)]
pub struct Mark {
    pub tool: Tool,
    pub from: Point,
    pub to: Point,
    /// 添える文。空でもよい（枠と矢印は場所だけでも意味がある）。
    pub text: String,
}

impl Mark {
    /// 引き始めた点で作る。
    pub fn start(tool: Tool, at: Point) -> Self {
        Self {
            tool,
            from: at,
            to: at,
            text: String::new(),
        }
    }

    /// 残す値打ちがあるか。枠と矢印は短すぎる（押しただけ）ものを捨てる。メモは点なので残す。
    pub fn is_drawn(&self) -> bool {
        match self.tool {
            Tool::Note => true,
            Tool::Frame | Tool::Arrow => {
                (self.to.x - self.from.x).hypot(self.to.y - self.from.y) >= MIN_DRAG
            }
        }
    }

    /// 番号を置く所。枠は左上の角、矢印は根元、メモはその点。
    pub fn badge(&self) -> Point {
        match self.tool {
            Tool::Frame => Point {
                x: self.from.x.min(self.to.x),
                y: self.from.y.min(self.to.y),
            },
            Tool::Arrow | Tool::Note => self.from,
        }
    }

    /// 枠の左上と右下。
    pub fn frame(&self) -> (Point, Point) {
        (
            Point {
                x: self.from.x.min(self.to.x),
                y: self.from.y.min(self.to.y),
            },
            Point {
                x: self.from.x.max(self.to.x),
                y: self.from.y.max(self.to.y),
            },
        )
    }
}

/// 表示している画像の上の点（画面の画素、表示の左上から）を、元の画像の画素へ直す。
/// 画像の外は端へ寄せる。表示の大きさが 0 なら `None`。
pub fn to_image(
    shown_x: f64,
    shown_y: f64,
    shown_w: f64,
    shown_h: f64,
    width: u32,
    height: u32,
) -> Option<Point> {
    if shown_w <= 0.0 || shown_h <= 0.0 {
        return None;
    }
    let clamp = |v: f64, max: u32| v.clamp(0.0, f64::from(max));
    Some(Point {
        x: clamp(shown_x / shown_w * f64::from(width), width),
        y: clamp(shown_y / shown_h * f64::from(height), height),
    })
}

/// 線の太さ（画素）。画像が大きいほど太くして、縮めて見ても消えないようにする。
pub fn stroke_width(width: u32, height: u32) -> f64 {
    (f64::from(width.max(height)) / 320.0).max(3.0)
}

/// 番号の丸の半径（画素）。
pub fn badge_radius(width: u32, height: u32) -> f64 {
    stroke_width(width, height) * 3.5
}

/// 矢印の先の両側の点（先からの2点）。長さは線の太さに比べて決める。
pub fn arrow_wings(from: Point, to: Point, stroke: f64) -> (Point, Point) {
    let angle = (to.y - from.y).atan2(to.x - from.x);
    let length = stroke * 5.0;
    let spread = std::f64::consts::PI / 7.0;
    let wing = |turn: f64| Point {
        x: to.x - length * (angle + turn).cos(),
        y: to.y - length * (angle + turn).sin(),
    };
    (wing(spread), wing(-spread))
}

/// 入力欄に入れる段落。`image_no` は添えた画像の何枚目か（1から）。注釈がなければ `None`。
pub fn describe(marks: &[Mark], width: u32, height: u32, image_no: usize) -> Option<String> {
    if marks.is_empty() {
        return None;
    }
    let px = |v: f64| v.round() as i64;
    let mut out = format!(
        "{HEADING}添えた画像の {image_no} 枚目に、番号を描き込みました。画像は {width}×{height} px、座標は左上を (0, 0) とした px です。"
    );
    for (index, mark) in marks.iter().enumerate() {
        let place = match mark.tool {
            Tool::Frame => {
                let (a, b) = mark.frame();
                format!("枠 ({}, {})〜({}, {})", px(a.x), px(a.y), px(b.x), px(b.y))
            }
            Tool::Arrow => format!(
                "矢印 ({}, {}) → ({}, {})",
                px(mark.from.x),
                px(mark.from.y),
                px(mark.to.x),
                px(mark.to.y)
            ),
            Tool::Note => format!("メモ ({}, {})", px(mark.from.x), px(mark.from.y)),
        };
        let text = one_line(&mark.text);
        out.push('\n');
        if text.is_empty() {
            out.push_str(&format!("{}. {place}", index + 1));
        } else {
            out.push_str(&format!("{}. {place}：{text}", index + 1));
        }
    }
    Some(out)
}

/// メモの文を1行にそろえ、長すぎれば切る。
pub fn one_line(text: &str) -> String {
    let joined = text.split_whitespace().collect::<Vec<_>>().join(" ");
    if joined.chars().count() > MAX_NOTE_CHARS {
        let mut cut: String = joined.chars().take(MAX_NOTE_CHARS).collect();
        cut.push('…');
        cut
    } else {
        joined
    }
}

/// 入力欄へ段落を置く。前に入れた段落 `old` が欄にそのまま1つだけ残っていれば置き換え、なければ
/// 末尾に足す。`new` が `None`（注釈を全部消した）なら、前の段落を消すだけ。
pub fn place(current: &str, old: Option<&str>, new: Option<&str>) -> Inserted {
    if let Some(old) = old.filter(|old| !old.is_empty())
        && current.matches(old).count() == 1
        && let Some(pos) = current.find(old)
    {
        let replacement = new.unwrap_or("");
        let mut text = String::with_capacity(current.len() + replacement.len());
        text.push_str(&current[..pos]);
        text.push_str(replacement);
        text.push_str(&current[pos + old.len()..]);
        if new.is_none() {
            // 消したあとに残る空行を詰める。
            let tidy = text.trim().to_owned();
            let caret = tidy.len();
            return Inserted { text: tidy, caret };
        }
        return Inserted {
            caret: pos + replacement.len(),
            text,
        };
    }
    match new {
        Some(new) => composer::insert(current, None, InsertAt::End, InsertShape::Block, new),
        None => Inserted {
            text: current.to_owned(),
            caret: current.len(),
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn p(x: f64, y: f64) -> Point {
        Point { x, y }
    }

    fn mark(tool: Tool, from: Point, to: Point, text: &str) -> Mark {
        Mark {
            tool,
            from,
            to,
            text: text.into(),
        }
    }

    #[test]
    fn short_drags_are_dropped_but_notes_stay() {
        assert!(!mark(Tool::Frame, p(10.0, 10.0), p(12.0, 13.0), "").is_drawn());
        assert!(!mark(Tool::Arrow, p(10.0, 10.0), p(10.0, 10.0), "").is_drawn());
        assert!(mark(Tool::Frame, p(10.0, 10.0), p(40.0, 10.0), "").is_drawn());
        assert!(mark(Tool::Note, p(10.0, 10.0), p(10.0, 10.0), "").is_drawn());
    }

    #[test]
    fn a_frame_drawn_backwards_still_has_its_badge_top_left() {
        let frame = mark(Tool::Frame, p(300.0, 200.0), p(100.0, 50.0), "");
        assert_eq!(frame.badge(), p(100.0, 50.0));
        assert_eq!(frame.frame(), (p(100.0, 50.0), p(300.0, 200.0)));
        let arrow = mark(Tool::Arrow, p(300.0, 200.0), p(100.0, 50.0), "");
        assert_eq!(arrow.badge(), p(300.0, 200.0));
    }

    #[test]
    fn shown_points_map_onto_the_original_pixels() {
        // 1600×900 の画像を 400×225 で出している。
        assert_eq!(
            to_image(100.0, 50.0, 400.0, 225.0, 1600, 900),
            Some(p(400.0, 200.0))
        );
        // 外は端へ寄せる。
        assert_eq!(
            to_image(-5.0, 300.0, 400.0, 225.0, 1600, 900),
            Some(p(0.0, 900.0))
        );
        assert_eq!(to_image(1.0, 1.0, 0.0, 225.0, 1600, 900), None);
    }

    #[test]
    fn strokes_grow_with_the_image() {
        assert_eq!(stroke_width(400, 300), 3.0);
        assert_eq!(stroke_width(1600, 900), 5.0);
        assert!(badge_radius(1600, 900) > stroke_width(1600, 900));
    }

    #[test]
    fn arrow_wings_sit_behind_the_tip() {
        let (a, b) = arrow_wings(p(0.0, 0.0), p(100.0, 0.0), 4.0);
        assert!(a.x < 100.0 && b.x < 100.0);
        assert!((a.y + b.y).abs() < 1e-9, "左右に同じだけ開く");
    }

    #[test]
    fn the_paragraph_numbers_each_mark_with_pixels() {
        let marks = vec![
            mark(Tool::Frame, p(420.4, 120.0), p(120.0, 40.0), "ここが崩れる"),
            mark(Tool::Arrow, p(300.0, 200.0), p(420.0, 260.6), ""),
            mark(Tool::Note, p(500.0, 80.0), p(500.0, 80.0), "色が\n薄い"),
        ];
        let text = describe(&marks, 1600, 900, 2).unwrap();
        assert_eq!(
            text,
            "［画像への注釈］添えた画像の 2 枚目に、番号を描き込みました。画像は 1600×900 px、座標は左上を (0, 0) とした px です。\n\
             1. 枠 (120, 40)〜(420, 120)：ここが崩れる\n\
             2. 矢印 (300, 200) → (420, 261)\n\
             3. メモ (500, 80)：色が 薄い"
        );
        assert_eq!(describe(&[], 1600, 900, 1), None);
    }

    #[test]
    fn long_notes_are_cut() {
        let long = "あ".repeat(MAX_NOTE_CHARS + 5);
        let cut = one_line(&long);
        assert_eq!(cut.chars().count(), MAX_NOTE_CHARS + 1);
        assert!(cut.ends_with('…'));
    }

    #[test]
    fn a_redrawn_paragraph_replaces_the_old_one() {
        let old = "［画像への注釈］古い\n1. 枠";
        let current = format!("直してほしい点です。\n\n{old}\n\nよろしく");
        let placed = place(&current, Some(old), Some("［画像への注釈］新しい"));
        assert_eq!(
            placed.text,
            "直してほしい点です。\n\n［画像への注釈］新しい\n\nよろしく"
        );
    }

    #[test]
    fn an_edited_paragraph_is_left_and_the_new_one_goes_last() {
        let current = "［画像への注釈］書き換えた";
        let placed = place(
            current,
            Some("［画像への注釈］古い"),
            Some("［画像への注釈］新しい"),
        );
        assert_eq!(
            placed.text,
            "［画像への注釈］書き換えた\n\n［画像への注釈］新しい\n\n"
        );
    }

    #[test]
    fn clearing_every_mark_removes_the_paragraph() {
        let old = "［画像への注釈］古い";
        let placed = place(&format!("本文\n\n{old}\n\n"), Some(old), None);
        assert_eq!(placed.text, "本文");
        assert_eq!(place("本文", None, None).text, "本文");
    }
}
