//! 企画の種類のタグと、タグから決める色。
//!
//! 色は OKLCH（知覚的に均等な色空間の OKLab を、明るさ L・彩度 C・色相 h で表したもの）で決める。
//! 明るさと彩度は配色ごとに固定し、タグは色相だけが違う。色の計算は [`project_tone`] にまとめ、
//! クライアントは受け取った `#rrggbb` で描くだけにする。

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use typeshare::typeshare;

use crate::ProjectSummary;

/// 企画の種類。定義の順が、画面に並べる順になる。
#[typeshare]
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize, JsonSchema,
)]
#[serde(rename_all = "snake_case")]
pub enum ProjectKind {
    /// 個人開発
    Personal,
    /// 研究
    Research,
    /// ハードを伴う
    Hardware,
    /// 基板実装。付けた企画には [`ProjectKind::Hardware`] も付く。
    Pcb,
}

impl ProjectKind {
    /// 定義の順に並べた全部の種類。
    pub const ALL: [ProjectKind; 4] = [
        ProjectKind::Personal,
        ProjectKind::Research,
        ProjectKind::Hardware,
        ProjectKind::Pcb,
    ];

    /// 画面に出す名前。
    pub const fn label(self) -> &'static str {
        match self {
            ProjectKind::Personal => "個人開発",
            ProjectKind::Research => "研究",
            ProjectKind::Hardware => "ハードを伴う",
            ProjectKind::Pcb => "基板実装",
        }
    }

    /// OKLCH の色相（度）。琥珀色と赤は、判断待ちと優先度に使うので避けている。
    const fn hue(self) -> f64 {
        match self {
            ProjectKind::Personal => 252.0,
            ProjectKind::Research => 312.0,
            ProjectKind::Hardware => 200.0,
            ProjectKind::Pcb => 152.0,
        }
    }

    /// 保存する形にそろえる。定義の順に並べて重複を除き、基板実装があれば「ハードを伴う」を足す。
    pub fn normalize(kinds: &[ProjectKind]) -> Vec<ProjectKind> {
        let pcb = kinds.contains(&ProjectKind::Pcb);
        ProjectKind::ALL
            .into_iter()
            .filter(|kind| kinds.contains(kind) || (pcb && *kind == ProjectKind::Hardware))
            .collect()
    }
}

/// 配色ごとの色。どちらも `#rrggbb`。
#[typeshare]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ThemeColor {
    pub dark: String,
    pub light: String,
}

/// 企画の種類から決めた色。
#[typeshare]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ProjectTone {
    /// タグを混ぜた1色。
    pub mix: ThemeColor,
    /// タグごとの色。[`ProjectSummary::kinds`] と同じ順。
    pub parts: Vec<ThemeColor>,
}

/// `POST /v2/projects/{project}/kinds` の本文。いまの種類をこの値に置き換える（空なら全部外す）。
#[typeshare]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct SetProjectKindsRequest {
    pub kinds: Vec<ProjectKind>,
}

impl ProjectSummary {
    /// 種類を [`ProjectKind::normalize`] した値に置き換え、色を作り直す。
    pub fn set_kinds(&mut self, kinds: &[ProjectKind]) {
        self.kinds = ProjectKind::normalize(kinds);
        self.tone = project_tone(&self.kinds);
    }
}

/// 種類の並びから色を決める。空なら `None`（クライアントは中立の色で描く）。
///
/// 渡した種類をそのまま使う。そろえる処理は [`ProjectKind::normalize`] が受け持つ。
pub fn project_tone(kinds: &[ProjectKind]) -> Option<ProjectTone> {
    if kinds.is_empty() {
        return None;
    }
    Some(ProjectTone {
        mix: theme_color(kinds),
        parts: kinds.iter().map(|kind| theme_color(&[*kind])).collect(),
    })
}

/// 配色の固定の明るさ L と彩度 C。
const DARK: (f64, f64) = (0.77, 0.125);
const LIGHT: (f64, f64) = (0.50, 0.14);

fn theme_color(kinds: &[ProjectKind]) -> ThemeColor {
    ThemeColor {
        dark: mixed_hex(kinds, DARK),
        light: mixed_hex(kinds, LIGHT),
    }
}

/// OKLab の a と b を平均し、明るさは固定のまま `#rrggbb` にする。
///
/// 平均してから sRGB の範囲に収める。タグごとに収めてから平均すると、色がずれる。
fn mixed_hex(kinds: &[ProjectKind], (lightness, chroma): (f64, f64)) -> String {
    let (mut a, mut b) = (0.0, 0.0);
    for kind in kinds {
        let (sin, cos) = kind.hue().to_radians().sin_cos();
        a += chroma * cos;
        b += chroma * sin;
    }
    let count = kinds.len() as f64;
    hex(lightness, a / count, b / count)
}

/// sRGB で表せない色は、明るさと色相を保って彩度を下げる。
fn hex(lightness: f64, a: f64, b: f64) -> String {
    let mut rgb = linear_srgb(lightness, a, b);
    if !in_gamut(rgb) {
        // 表せる範囲に収まる最大の彩度の割合を二分探索で求める。
        let (mut low, mut high) = (0.0, 1.0);
        for _ in 0..40 {
            let mid = (low + high) / 2.0;
            if in_gamut(linear_srgb(lightness, a * mid, b * mid)) {
                low = mid;
            } else {
                high = mid;
            }
        }
        rgb = linear_srgb(lightness, a * low, b * low);
    }
    let [r, g, bl] = rgb.map(encode);
    format!("#{r:02x}{g:02x}{bl:02x}")
}

/// OKLab から線形の sRGB へ（Björn Ottosson の定義の係数）。
fn linear_srgb(lightness: f64, a: f64, b: f64) -> [f64; 3] {
    let l = (lightness + 0.396_337_777_4 * a + 0.215_803_757_3 * b).powi(3);
    let m = (lightness - 0.105_561_345_8 * a - 0.063_854_172_8 * b).powi(3);
    let s = (lightness - 0.089_484_177_5 * a - 1.291_485_548_0 * b).powi(3);
    [
        4.076_741_662_1 * l - 3.307_711_591_3 * m + 0.230_969_929_2 * s,
        -1.268_438_004_6 * l + 2.609_757_401_1 * m - 0.341_319_396_5 * s,
        -0.004_196_086_3 * l - 0.703_418_614_7 * m + 1.707_614_701_0 * s,
    ]
}

fn in_gamut(rgb: [f64; 3]) -> bool {
    rgb.iter().all(|v| (-1e-9..=1.0 + 1e-9).contains(v))
}

/// 線形の値を sRGB の 0〜255 にする。
fn encode(linear: f64) -> u8 {
    let v = linear.clamp(0.0, 1.0);
    let encoded = if v <= 0.003_130_8 {
        12.92 * v
    } else {
        1.055 * v.powf(1.0 / 2.4) - 0.055
    };
    (encoded * 255.0).round() as u8
}

#[cfg(test)]
mod tests {
    use super::ProjectKind::{Hardware, Pcb, Personal, Research};
    use super::*;

    /// 企画の種類ごとの色の表。(種類, ダーク, ライト)
    const EXPECTED: [(&[ProjectKind], &str, &str); 15] = [
        (&[Personal], "#79b9ff", "#1364b0"),
        (&[Research], "#cf9cee", "#7e479c"),
        (&[Hardware], "#26ccd3", "#007176"),
        (&[Pcb], "#72cb8c", "#00773b"),
        (&[Personal, Research], "#a9acf8", "#5a58a6"),
        (&[Personal, Hardware], "#59c3eb", "#006e8d"),
        (&[Personal, Pcb], "#72c4ca", "#007178"),
        (&[Research, Hardware], "#97b7e1", "#45658f"),
        (&[Research, Pcb], "#a7b7c0", "#56666f"),
        (&[Hardware, Pcb], "#55ccb1", "#007461"),
        (&[Personal, Research, Hardware], "#8db7ec", "#39659a"),
        (&[Personal, Research, Pcb], "#98b8d6", "#456785"),
        (&[Personal, Hardware, Pcb], "#60c7cd", "#007177"),
        (&[Research, Hardware, Pcb], "#8bbec6", "#346d75"),
        (&[Personal, Research, Hardware, Pcb], "#86bdd6", "#2c6c84"),
    ];

    fn color(dark: &str, light: &str) -> ThemeColor {
        ThemeColor {
            dark: dark.into(),
            light: light.into(),
        }
    }

    #[test]
    fn 十五通りの組み合わせの色が表の値になる() {
        for (kinds, dark, light) in EXPECTED {
            let tone = project_tone(kinds).unwrap();
            assert_eq!(tone.mix, color(dark, light), "{kinds:?}");
        }
    }

    #[test]
    fn parts_はタグごとの色を同じ順で持つ() {
        let tone = project_tone(&[Personal, Hardware, Pcb]).unwrap();
        assert_eq!(
            tone.parts,
            vec![
                color("#79b9ff", "#1364b0"),
                color("#26ccd3", "#007176"),
                color("#72cb8c", "#00773b"),
            ]
        );
        assert_eq!(project_tone(&[]), None);
    }

    #[test]
    fn 定義の順にそろえて重複を除き基板実装にはハードを足す() {
        assert_eq!(
            ProjectKind::normalize(&[Research, Personal, Research]),
            vec![Personal, Research]
        );
        assert_eq!(ProjectKind::normalize(&[Pcb]), vec![Hardware, Pcb]);
        assert_eq!(
            ProjectKind::normalize(&[Pcb, Personal, Hardware]),
            vec![Personal, Hardware, Pcb]
        );
        assert_eq!(ProjectKind::normalize(&[Hardware]), vec![Hardware]);
        assert_eq!(ProjectKind::normalize(&[]), Vec::<ProjectKind>::new());
    }
}
