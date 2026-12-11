//! 企画の種類のタグを、画面に出す名前と CSS の色にする。
//!
//! 色の値は、サービスが返す [`deck_api::ProjectTone`] だけを使う。配色の切り替えは CSS の
//! `light-dark()` に任せ、下地への混ぜ方の割合は CSS の変数（`--kind-mix` など）が持つ。

use deck_api::{ProjectKind, ProjectSummary, ProjectTone, ThemeColor};

/// 種類のタグ1つ分の印。
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct KindMark {
    pub label: &'static str,
    /// CSS の色。
    pub color: String,
}

/// 配色に合わせて、明るい配色の色か暗い配色の色になる CSS の値。
fn css_color(color: &ThemeColor) -> String {
    format!("light-dark({}, {})", color.light, color.dark)
}

/// 企画の種類のタグの名前と色。定義の順に並ぶ。
pub fn kind_marks(project: &ProjectSummary) -> Vec<KindMark> {
    let Some(tone) = &project.tone else {
        return Vec::new();
    };
    project
        .kinds
        .iter()
        .zip(&tone.parts)
        .map(|(kind, color)| KindMark {
            label: kind.label(),
            color: css_color(color),
        })
        .collect()
}

/// 種類のタグを1つ付けるか外したあとの並び。
///
/// サービスの保存する形と同じにするため、[`ProjectKind::normalize`] を通す。基板実装があるあいだは
/// 「ハードを伴う」が付いたままになる。
pub fn with_kind(current: &[ProjectKind], kind: ProjectKind, on: bool) -> Vec<ProjectKind> {
    let mut next: Vec<ProjectKind> = current.iter().copied().filter(|k| *k != kind).collect();
    if on {
        next.push(kind);
    }
    ProjectKind::normalize(&next)
}

/// タグの色を左から順につなぐグラデーションの色の並びを、CSS の変数にする。
///
/// `--kind-line` は枠、`--kind-fill` は下地、`--kind-weak` は非アクティブの枠に使う。
pub fn tone_style(tone: &ProjectTone) -> String {
    let mut colors: Vec<String> = tone.parts.iter().map(css_color).collect();
    // グラデーションには色が2つ以上要るので、タグが1つなら同じ色を2つ並べる。
    if let [only] = colors.as_slice() {
        colors.push(only.clone());
    }
    let stops = |stop: fn(&str) -> String| {
        colors
            .iter()
            .map(|color| stop(color))
            .collect::<Vec<_>>()
            .join(", ")
    };
    format!(
        "--kind-line: {}; --kind-fill: {}; --kind-weak: {}",
        stops(|color| color.to_owned()),
        stops(|color| format!("color-mix(in srgb, {color} var(--kind-mix), var(--kind-base))")),
        stops(|color| format!(
            "color-mix(in srgb, {color} var(--kind-weak-mix), var(--surface-page))"
        )),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use deck_api::ProjectKind::{Hardware, Pcb, Personal, Research};
    use deck_api::project_tone;

    #[test]
    fn 基板実装を付けるとハードを伴うも付き外すまで残る() {
        let with_pcb = with_kind(&[Personal], Pcb, true);
        assert_eq!(with_pcb, [Personal, Hardware, Pcb]);
        assert_eq!(with_kind(&with_pcb, Hardware, false), with_pcb);
        assert_eq!(with_kind(&with_pcb, Pcb, false), [Personal, Hardware]);
        assert_eq!(with_kind(&[Research], Research, false), []);
    }

    #[test]
    fn タグが1つなら同じ色を2つ並べる() {
        let tone = project_tone(&[Personal]).unwrap();
        let style = tone_style(&tone);
        let color = "light-dark(#1364b0, #79b9ff)";
        assert!(style.starts_with(&format!("--kind-line: {color}, {color}; --kind-fill: ")));
    }

    #[test]
    fn 複数のタグは定義の順に左から並べる() {
        let tone = project_tone(&[Personal, Research]).unwrap();
        assert!(tone_style(&tone).starts_with(
            "--kind-line: light-dark(#1364b0, #79b9ff), light-dark(#7e479c, #cf9cee); "
        ));
    }
}
