//! 企画のアイコンの提案（#169）。AI は画像を描かず、ここに並べた「線画の図柄 × 地の色」から選ぶだけに
//! する。図柄はこの Deck のために線と円だけで描いたもので、ほかの製品やキャラクターの絵は入れない。
//!
//! 提案は利用者が押したときだけ作り、企画には何も書かない。決めたら、画面が図柄を PNG に描いて、今ある
//! アイコンの登録（`POST /v2/projects/{project}/icon`）に送る。写真の登録と削除も今までどおり。
//!
//! 今は Web 版だけが使うので、Swift に書き出さず（typeshare なし）、ルートも [`crate::Route`] に入れない。

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::ProjectId;

/// アイコンの提案を作る口（`POST`、本文は [`SuggestIconsRequest`]、応答は [`IconSuggestions`]）。
/// 終わるまで返らない（README の取得と AI の呼び出しで、長いと2分ほど）。
pub const ICON_SUGGESTIONS_PATH: &str = "/v2/project-icon-suggestions";
/// 1回に出す候補の数。
pub const ICON_SUGGESTIONS: usize = 3;
/// 図柄を描く升目の1辺。[`IconStroke`] の座標はこの中に収める。
pub const ICON_GRID: f32 = 24.0;

/// [`ICON_SUGGESTIONS_PATH`] の本文。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct SuggestIconsRequest {
    pub project: ProjectId,
}

/// 提案の候補1つ。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct IconSuggestion {
    pub glyph: IconGlyph,
    pub color: IconColor,
    /// 選んだ理由（1文）。
    pub reason: String,
}

/// [`ICON_SUGGESTIONS_PATH`] の応答。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct IconSuggestions {
    /// 候補。合いそうな順で、[`ICON_SUGGESTIONS`] 件まで。同じ図柄は2つ入れない。
    pub items: Vec<IconSuggestion>,
    /// README を読んで選んだか。偽なら、名前や種類などの概要だけから選んだ。
    pub readme: bool,
}

/// 図柄の線の1本。座標は左上が (0, 0)、右下が ([`ICON_GRID`], [`ICON_GRID`])。塗らずに線だけを引く。
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum IconStroke {
    /// 点を順につなぐ。
    Line(&'static [(f32, f32)]),
    /// 点を順につないで閉じる。
    Shape(&'static [(f32, f32)]),
    /// 角の丸い四角（左、上、幅、高さ、角の半径）。
    Rect(f32, f32, f32, f32, f32),
    /// 円（中心の x と y、半径）。
    Circle(f32, f32, f32),
    /// 楕円の弧（中心の x と y、横と縦の半径、始まりと終わりの角度）。角度は度で、右が 0、下が 90。
    /// 始まりから時計回りに引く。
    Arc(f32, f32, f32, f32, f32, f32),
}

use IconStroke::{Arc, Circle, Line, Rect, Shape};

/// 図柄と、AI と画面に見せる名前、線画。
macro_rules! glyphs {
    ($($(#[$doc:meta])* $name:ident = $id:literal, $label:literal, $hint:literal, [$($stroke:expr),+ $(,)?];)+) => {
        /// アイコンの図柄。
        #[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
        #[serde(rename_all = "snake_case")]
        pub enum IconGlyph { $($(#[$doc])* $name,)+ }

        impl IconGlyph {
            pub const ALL: &'static [IconGlyph] = &[$(IconGlyph::$name),+];

            /// AI とのやり取りに使う名前（JSON の値と同じ）。
            pub const fn id(self) -> &'static str {
                match self { $(IconGlyph::$name => $id,)+ }
            }

            /// 画面に出す名前。
            pub const fn label(self) -> &'static str {
                match self { $(IconGlyph::$name => $label,)+ }
            }

            /// どんな企画に合うか。AI に渡す。
            pub const fn hint(self) -> &'static str {
                match self { $(IconGlyph::$name => $hint,)+ }
            }

            /// 線画。
            pub const fn strokes(self) -> &'static [IconStroke] {
                match self { $(IconGlyph::$name => &[$($stroke),+],)+ }
            }
        }
    };
}

glyphs! {
    Terminal = "terminal", "端末", "コマンドラインの道具、自動化、サーバーの運用", [
        Rect(3.5, 5.0, 17.0, 14.0, 2.0),
        Line(&[(7.0, 9.5), (9.75, 12.0), (7.0, 14.5)]),
        Line(&[(12.0, 14.5), (16.5, 14.5)]),
    ];
    Code = "code", "コード", "ライブラリ、開発の道具、プログラミング全般", [
        Line(&[(8.0, 7.5), (3.5, 12.0), (8.0, 16.5)]),
        Line(&[(16.0, 7.5), (20.5, 12.0), (16.0, 16.5)]),
        Line(&[(13.5, 5.5), (10.5, 18.5)]),
    ];
    Board = "board", "看板", "進み具合の管理、タスク、ダッシュボード", [
        Rect(3.5, 4.5, 17.0, 15.0, 2.0),
        Line(&[(9.2, 8.5), (9.2, 15.5)]),
        Line(&[(14.8, 8.5), (14.8, 12.0)]),
    ];
    Monitor = "monitor", "画面", "Web サイト、デスクトップのアプリ、表示", [
        Rect(3.5, 4.5, 17.0, 11.5, 2.0),
        Line(&[(12.0, 16.0), (12.0, 19.5)]),
        Line(&[(8.0, 19.5), (16.0, 19.5)]),
    ];
    Phone = "phone", "スマートフォン", "スマホのアプリ、モバイル", [
        Rect(7.0, 3.0, 10.0, 18.0, 2.5),
        Line(&[(10.75, 17.75), (13.25, 17.75)]),
    ];
    Globe = "globe", "地球", "公開のサービス、ネットワーク、多言語", [
        Circle(12.0, 12.0, 8.5),
        Arc(12.0, 12.0, 3.75, 8.5, 0.0, 360.0),
        Line(&[(3.5, 12.0), (20.5, 12.0)]),
    ];
    Chart = "chart", "グラフ", "分析、統計、計測、お金の見える化", [
        Line(&[(4.0, 4.0), (4.0, 20.0), (20.5, 20.0)]),
        Line(&[(8.5, 16.5), (8.5, 12.0)]),
        Line(&[(13.0, 16.5), (13.0, 6.5)]),
        Line(&[(17.5, 16.5), (17.5, 9.5)]),
    ];
    Storage = "storage", "保管", "データベース、保存、バックアップ、記録", [
        Arc(12.0, 6.0, 7.5, 2.75, 0.0, 360.0),
        Line(&[(4.5, 6.0), (4.5, 18.0)]),
        Line(&[(19.5, 6.0), (19.5, 18.0)]),
        Arc(12.0, 12.0, 7.5, 2.75, 0.0, 180.0),
        Arc(12.0, 18.0, 7.5, 2.75, 0.0, 180.0),
    ];
    Chip = "chip", "チップ", "電子回路、基板、マイコン、組み込み", [
        Rect(6.5, 6.5, 11.0, 11.0, 1.5),
        Rect(10.0, 10.0, 4.0, 4.0, 0.5),
        Line(&[(9.5, 3.5), (9.5, 6.5)]),
        Line(&[(14.5, 3.5), (14.5, 6.5)]),
        Line(&[(9.5, 17.5), (9.5, 20.5)]),
        Line(&[(14.5, 17.5), (14.5, 20.5)]),
        Line(&[(3.5, 9.5), (6.5, 9.5)]),
        Line(&[(3.5, 14.5), (6.5, 14.5)]),
        Line(&[(17.5, 9.5), (20.5, 9.5)]),
        Line(&[(17.5, 14.5), (20.5, 14.5)]),
    ];
    RobotArm = "robot_arm", "ロボットアーム", "ロボット、制御、機構、製造", [
        Line(&[(4.0, 20.0), (12.0, 20.0)]),
        Line(&[(8.0, 20.0), (8.0, 16.0)]),
        Circle(8.0, 14.0, 2.0),
        Line(&[(8.9, 12.2), (11.6, 7.3)]),
        Circle(12.5, 5.5, 2.0),
        Line(&[(14.2, 6.6), (17.5, 9.0)]),
        Line(&[(15.25, 12.0), (17.5, 9.0), (20.75, 10.5)]),
    ];
    Assistant = "assistant", "助手", "AI の助手、bot、自動の応答", [
        Rect(4.5, 8.0, 15.0, 11.5, 3.0),
        Line(&[(12.0, 8.0), (12.0, 4.5)]),
        Line(&[(9.0, 12.25), (9.0, 14.25)]),
        Line(&[(15.0, 12.25), (15.0, 14.25)]),
        Line(&[(2.25, 12.5), (2.25, 15.0)]),
        Line(&[(21.75, 12.5), (21.75, 15.0)]),
    ];
    Chat = "chat", "会話", "チャット、連絡、コミュニティ", [
        Shape(&[(4.0, 5.0), (20.0, 5.0), (20.0, 16.0), (12.0, 16.0), (7.5, 20.0), (7.5, 16.0), (4.0, 16.0)]),
        Line(&[(8.0, 9.0), (16.0, 9.0)]),
        Line(&[(8.0, 12.25), (13.0, 12.25)]),
    ];
    Book = "book", "本", "文書、ノート、知識の整理、読書", [
        Shape(&[(12.0, 7.0), (4.0, 5.0), (4.0, 17.5), (12.0, 19.5), (20.0, 17.5), (20.0, 5.0)]),
        Line(&[(12.0, 7.0), (12.0, 19.5)]),
    ];
    Pencil = "pencil", "鉛筆", "執筆、編集、デザイン、絵", [
        Shape(&[(4.0, 20.0), (5.0, 15.5), (16.0, 4.5), (19.5, 8.0), (8.5, 19.0)]),
        Line(&[(13.5, 7.0), (17.0, 10.5)]),
    ];
    Flask = "flask", "フラスコ", "研究、実験、試作", [
        Line(&[(8.5, 3.5), (15.5, 3.5)]),
        Shape(&[(10.0, 3.5), (10.0, 9.5), (4.75, 18.5), (6.0, 20.5), (18.0, 20.5), (19.25, 18.5), (14.0, 9.5), (14.0, 3.5)]),
        Line(&[(7.4, 14.5), (16.6, 14.5)]),
    ];
    Wave = "wave", "波", "音、信号、水、流れ、シミュレーション", [
        Arc(5.75, 9.0, 2.25, 2.25, 180.0, 360.0),
        Arc(10.25, 9.0, 2.25, 2.25, 0.0, 180.0),
        Arc(14.75, 9.0, 2.25, 2.25, 180.0, 360.0),
        Arc(19.25, 9.0, 2.25, 2.25, 90.0, 180.0),
        Arc(5.75, 15.5, 2.25, 2.25, 180.0, 360.0),
        Arc(10.25, 15.5, 2.25, 2.25, 0.0, 180.0),
        Arc(14.75, 15.5, 2.25, 2.25, 180.0, 360.0),
        Arc(19.25, 15.5, 2.25, 2.25, 90.0, 180.0),
    ];
    Gamepad = "gamepad", "コントローラー", "ゲーム、遊び", [
        Rect(2.5, 7.0, 19.0, 10.5, 5.0),
        Line(&[(8.0, 10.25), (8.0, 14.25)]),
        Line(&[(6.0, 12.25), (10.0, 12.25)]),
        Circle(15.0, 13.5, 0.6),
        Circle(17.5, 11.0, 0.6),
    ];
    Camera = "camera", "カメラ", "写真、映像、画像の処理", [
        Shape(&[(3.5, 7.5), (8.0, 7.5), (9.5, 5.0), (14.5, 5.0), (16.0, 7.5), (20.5, 7.5), (20.5, 19.0), (3.5, 19.0)]),
        Circle(12.0, 13.0, 3.5),
    ];
    Calendar = "calendar", "予定表", "予定、日程、習慣", [
        Rect(4.0, 5.5, 16.0, 14.5, 2.0),
        Line(&[(4.0, 10.0), (20.0, 10.0)]),
        Line(&[(8.5, 3.5), (8.5, 7.0)]),
        Line(&[(15.5, 3.5), (15.5, 7.0)]),
        Line(&[(9.0, 14.75), (11.25, 17.0), (15.25, 12.75)]),
    ];
    House = "house", "家", "生活、家事、家計、スマートホーム", [
        Line(&[(3.5, 11.5), (12.0, 4.0), (20.5, 11.5)]),
        Line(&[(6.0, 9.5), (6.0, 20.0), (18.0, 20.0), (18.0, 9.5)]),
        Line(&[(10.0, 20.0), (10.0, 14.5), (14.0, 14.5), (14.0, 20.0)]),
    ];
    Cube = "cube", "立体", "3D、ものづくり、部品、パッケージ", [
        Shape(&[(12.0, 3.5), (19.5, 7.75), (19.5, 16.25), (12.0, 20.5), (4.5, 16.25), (4.5, 7.75)]),
        Line(&[(4.5, 7.75), (12.0, 12.0), (19.5, 7.75)]),
        Line(&[(12.0, 12.0), (12.0, 20.5)]),
    ];
    Links = "links", "つながり", "連携、API、ワークフロー、グラフ構造", [
        Circle(12.0, 5.75, 2.25),
        Circle(5.75, 17.5, 2.25),
        Circle(18.25, 17.5, 2.25),
        Line(&[(10.9, 7.75), (6.8, 15.5)]),
        Line(&[(13.1, 7.75), (17.2, 15.5)]),
        Line(&[(8.0, 17.5), (16.0, 17.5)]),
    ];
    Shield = "shield", "盾", "安全、認証、監視、守り", [
        Shape(&[(12.0, 3.5), (19.0, 6.0), (19.0, 12.0), (16.75, 16.75), (12.0, 20.5), (7.25, 16.75), (5.0, 12.0), (5.0, 6.0)]),
        Line(&[(8.75, 11.75), (11.25, 14.25), (15.5, 9.5)]),
    ];
    Cap = "cap", "学帽", "学習、授業、卒業研究、教材", [
        Shape(&[(12.0, 5.0), (21.5, 9.5), (12.0, 14.0), (2.5, 9.5)]),
        Line(&[(6.5, 11.5), (6.5, 16.0), (9.0, 18.0), (15.0, 18.0), (17.5, 16.0), (17.5, 11.5)]),
        Line(&[(21.5, 9.5), (21.5, 15.0)]),
    ];
}

/// 地の色と、名前、値（`#rrggbb`）。
macro_rules! colors {
    ($($name:ident = $id:literal, $label:literal, $hex:literal;)+) => {
        /// アイコンの地の色。線は [`IconColor::INK`] で引く。
        #[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
        #[serde(rename_all = "snake_case")]
        pub enum IconColor { $($name,)+ }

        impl IconColor {
            pub const ALL: &'static [IconColor] = &[$(IconColor::$name),+];
            /// 線の色。どの地の上でも読める（コントラスト比 4.5 以上）。
            pub const INK: &'static str = "#ffffff";

            /// AI とのやり取りに使う名前（JSON の値と同じ）。
            pub const fn id(self) -> &'static str {
                match self { $(IconColor::$name => $id,)+ }
            }

            /// 画面に出す名前。
            pub const fn label(self) -> &'static str {
                match self { $(IconColor::$name => $label,)+ }
            }

            /// 値。
            pub const fn hex(self) -> &'static str {
                match self { $(IconColor::$name => $hex,)+ }
            }
        }
    };
}

// 看板の無彩色の中で浮かないように、どれも彩度を落とした中くらいの明るさにそろえる。
colors! {
    Slate = "slate", "鼠", "#5a6472";
    Indigo = "indigo", "藍", "#525c94";
    Blue = "blue", "青", "#3f6c96";
    Teal = "teal", "青緑", "#38736f";
    Green = "green", "緑", "#4c7350";
    Olive = "olive", "黄土", "#7a6a35";
    Terracotta = "terracotta", "橙", "#9a5c3c";
    Rose = "rose", "赤", "#96505a";
    Purple = "purple", "紫", "#785786";
}

#[cfg(test)]
mod tests {
    use std::collections::HashSet;

    use super::*;

    #[test]
    fn ids_are_the_json_values_and_do_not_repeat() {
        for glyph in IconGlyph::ALL {
            assert_eq!(serde_json::to_value(glyph).unwrap(), glyph.id());
        }
        for color in IconColor::ALL {
            assert_eq!(serde_json::to_value(color).unwrap(), color.id());
        }
        let ids: HashSet<_> = IconGlyph::ALL.iter().map(|g| g.id()).collect();
        let labels: HashSet<_> = IconGlyph::ALL.iter().map(|g| g.label()).collect();
        assert_eq!(ids.len(), IconGlyph::ALL.len());
        assert_eq!(labels.len(), IconGlyph::ALL.len());
        assert!(serde_json::from_str::<IconGlyph>("\"rocket\"").is_err());
    }

    #[test]
    fn strokes_stay_inside_the_grid() {
        let inside = |x: f32, y: f32| {
            let range = 1.5..=ICON_GRID - 1.5;
            range.contains(&x) && range.contains(&y)
        };
        for glyph in IconGlyph::ALL {
            for stroke in glyph.strokes() {
                let ok = match *stroke {
                    Line(points) | Shape(points) => {
                        points.len() >= 2 && points.iter().all(|&(x, y)| inside(x, y))
                    }
                    Rect(x, y, w, h, r) => {
                        inside(x, y) && inside(x + w, y + h) && r * 2.0 <= w.min(h)
                    }
                    Circle(x, y, r) => inside(x - r, y - r) && inside(x + r, y + r),
                    Arc(x, y, rx, ry, from, to) => {
                        inside(x - rx, y - ry) && inside(x + rx, y + ry) && from < to
                    }
                };
                assert!(ok, "{glyph:?}: {stroke:?}");
            }
        }
    }

    #[test]
    fn the_ink_is_readable_on_every_color() {
        let luminance = |hex: &str| {
            let channel = |at: usize| {
                let v = f64::from(u8::from_str_radix(&hex[at..at + 2], 16).unwrap()) / 255.0;
                if v <= 0.04045 {
                    v / 12.92
                } else {
                    ((v + 0.055) / 1.055).powf(2.4)
                }
            };
            0.2126 * channel(1) + 0.7152 * channel(3) + 0.0722 * channel(5)
        };
        for color in IconColor::ALL {
            let ratio = (luminance(IconColor::INK) + 0.05) / (luminance(color.hex()) + 0.05);
            assert!(ratio >= 4.5, "{color:?}: {ratio:.2}");
        }
    }
}
