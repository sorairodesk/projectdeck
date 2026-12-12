//! 企画の種類のタグを、画面に出す名前にする。
//!
//! 企画のプレートでは、種類のタグは企画の色相（#172）の淡い色で描き、種類ごとの色
//! （[`deck_api::ProjectTone`]）は使わない（色は企画ごとの色相1つだけにする）。

use deck_api::{ProjectKind, ProjectSummary};

/// 企画の種類のタグの名前。定義の順に並ぶ。
pub fn kind_labels(project: &ProjectSummary) -> Vec<&'static str> {
    project.kinds.iter().map(|kind| kind.label()).collect()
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

#[cfg(test)]
mod tests {
    use super::*;
    use deck_api::ProjectKind::{Hardware, Pcb, Personal, Research};

    #[test]
    fn 基板実装を付けるとハードを伴うも付き外すまで残る() {
        let with_pcb = with_kind(&[Personal], Pcb, true);
        assert_eq!(with_pcb, [Personal, Hardware, Pcb]);
        assert_eq!(with_kind(&with_pcb, Hardware, false), with_pcb);
        assert_eq!(with_kind(&with_pcb, Pcb, false), [Personal, Hardware]);
        assert_eq!(with_kind(&[Research], Research, false), []);
    }
}
