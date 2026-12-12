//! 企画の色相（#172）。
//!
//! 企画ごとに色相環の角度（0〜359 度）を1つ持たせ、カードの左端の棒・アイコン・種類の札の淡い色と、
//! 一覧の並び（色相環の順）に使う。明るさと彩度はクライアントが配色ごとに決め、ここでは角度だけを決める。
//!
//! 今は保存せず、企画の ID から決める（[`derived_hue`]）。どのクライアントも同じ値を出せるよう、
//! 決め方は固定する（FNV-1a の32ビットを 360 で割った余り。style/README.md の「企画の色相」と同じ）。
//! 利用者や AI（#169）が選んだ色相を持たせるときは、[`ProjectSummary::hue`] にその値を入れ、
//! 読む側は [`project_hue`] を通すだけにする。

use crate::{ProjectId, ProjectSummary};

/// 色相環の1周（度）。色相はこれより小さい。
pub const HUE_TURN: u32 = 360;

const FNV_OFFSET: u32 = 0x811c_9dc5;
const FNV_PRIME: u32 = 0x0100_0193;

/// 企画の ID から決める色相（0〜359）。ID の UTF-8 のバイト列の FNV-1a（32ビット）を 360 で割った余り。
/// 同じ ID ならいつも同じ値になる。
pub fn derived_hue(id: &ProjectId) -> u32 {
    let hash = id.0.bytes().fold(FNV_OFFSET, |hash, byte| {
        (hash ^ u32::from(byte)).wrapping_mul(FNV_PRIME)
    });
    hash % HUE_TURN
}

/// 企画の色相（0〜359）。[`ProjectSummary::hue`] があればそれ、なければ（古いサービス、範囲の外の値）
/// ID から決める。
pub fn project_hue(project: &ProjectSummary) -> u32 {
    project
        .hue
        .filter(|hue| *hue < HUE_TURN)
        .unwrap_or_else(|| derived_hue(&project.id))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn id(text: &str) -> ProjectId {
        ProjectId(text.into())
    }

    #[test]
    fn 決め方は_fnv_1a_の余りで固定する() {
        // FNV-1a の32ビットの既知の値（空文字 0x811c9dc5、"a" 0xe40c292c）。Swift の側も同じ値を出す。
        assert_eq!(derived_hue(&id("")), 0x811c_9dc5 % 360);
        assert_eq!(derived_hue(&id("a")), 0xe40c_292c % 360);
        assert_eq!(
            derived_hue(&id("projectdeck")),
            derived_hue(&id("projectdeck"))
        );
        assert!(derived_hue(&id("企画")) < HUE_TURN);
    }

    #[test]
    fn 持たせた色相を先に使い_範囲の外なら_id_から決める() {
        let mut project = ProjectSummary {
            id: id("p"),
            name: "P".into(),
            column: crate::Column::Idea,
            active: true,
            icon_version: None,
            priority: None,
            tags: vec![],
            kinds: vec![],
            tone: None,
            hue: None,
            repos: vec![],
            updated_at: None,
        };
        assert_eq!(project_hue(&project), derived_hue(&id("p")));
        project.hue = Some(42);
        assert_eq!(project_hue(&project), 42);
        project.hue = Some(360);
        assert_eq!(project_hue(&project), derived_hue(&id("p")));
    }
}
