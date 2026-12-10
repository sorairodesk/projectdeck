//! Agent の一覧に出す文字と色。ブラウザなしで試験できる。
//!
//! 区分、並び、状態はサービス（`GET /v2/agents`）が決めた値をそのまま描く。ここでは並べ替えも、
//! 観測の時刻から鮮度を判定することもしない。

use deck_api::{
    AgentList, AgentRow, AgentSectionKind, Effort, ExternalSource, SessionRole, SessionState,
    Timestamp,
};

use crate::cards::{clock, session_class};
use crate::chat::state_label;
use crate::route;

/// 区分1つの表示。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SectionView {
    pub name: &'static str,
    /// 見出しの色を選ぶクラス。
    pub class: &'static str,
    pub rows: Vec<RowView>,
}

/// 行1つの表示。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RowView {
    /// セッションの識別子。画面の部品の印（`data-ui-key`）に使う。
    pub key: String,
    /// 会話の画面への `href`。
    pub href: String,
    /// 行とバッジの色を選ぶクラス。
    pub class: &'static str,
    /// 「企画名：作業名」。
    pub title: String,
    /// 状態のバッジの文字。
    pub badge: &'static str,
    pub preview: Option<String>,
    /// 作業の番号、用途、モデル、出どころ、観測の時刻を「・」でつないだもの。
    pub meta: String,
}

/// サービスの一覧を、受け取った順のまま表示の値にする。サービスに届かないあいだ（`offline`）は、
/// 手元に残った前回の状態を事実として出さず、すべて未確認にする。
pub fn sections(list: &AgentList, offline: bool, now: Timestamp, offset: i64) -> Vec<SectionView> {
    list.sections
        .iter()
        .map(|section| {
            let (name, class) = section_name(section.kind);
            SectionView {
                name,
                class,
                rows: section
                    .rows
                    .iter()
                    .map(|row| row_view(row, offline, now, offset))
                    .collect(),
            }
        })
        .collect()
}

fn section_name(kind: AgentSectionKind) -> (&'static str, &'static str) {
    match kind {
        AgentSectionKind::NeedsAction => ("対応が必要", "ses-waiting"),
        AgentSectionKind::Active => ("動いている", "ses-working"),
        AgentSectionKind::Others => ("そのほか", "ses-unknown"),
        AgentSectionKind::Outside => ("Deck の外で開いたもの（読むだけ）", "ses-idle"),
        AgentSectionKind::Finished => ("終了", "ses-done"),
    }
}

fn row_view(row: &AgentRow, offline: bool, now: Timestamp, offset: i64) -> RowView {
    let state = if offline {
        SessionState::Unknown
    } else {
        row.state
    };
    RowView {
        key: row.session.0.clone(),
        href: route::session_href(&row.session),
        class: session_class(Some(state)),
        title: match &row.project {
            Some(project) => format!("{project}：{}", row.title),
            None => row.title.clone(),
        },
        badge: state_label(state),
        preview: row.preview.clone(),
        meta: meta(row, now, offset),
    }
}

fn meta(row: &AgentRow, now: Timestamp, offset: i64) -> String {
    let role = row.role.map(|role| match role {
        SessionRole::Chat => "会話用",
        SessionRole::Work => "作業用",
        SessionRole::Coordinator => "bot",
    });
    let effort = row.effort.map(Effort::as_str);
    let outside = row.outside.map(|source| match source {
        ExternalSource::AgentsCli => "Deck の外（agents の一覧）",
        ExternalSource::Hook => "Deck の外（hooks）",
        ExternalSource::Transcript => "Deck の外（会話の記録）",
    });
    let observed = match row.observed_at {
        Some(at) => format!("最後の観測 {}", clock(at, now, offset)),
        None => "観測なし".to_owned(),
    };
    [
        row.work.as_ref().map(|work| format!("#{}", work.issue.0)),
        role.map(str::to_owned),
        row.model.clone(),
        effort.map(str::to_owned),
        outside.map(str::to_owned),
        Some(observed),
    ]
    .into_iter()
    .flatten()
    .collect::<Vec<_>>()
    .join("・")
}

#[cfg(test)]
mod tests {
    use deck_api::{AgentSection, IssueNumber, ProjectId, RepoRef, SessionId, WorkRef};

    use super::*;

    const NOW: i64 = 1_000_000_000;

    fn at(secs: i64) -> Timestamp {
        Timestamp::from_unix_secs(secs).unwrap()
    }

    fn row(id: &str, state: SessionState, observed_at: Option<i64>) -> AgentRow {
        AgentRow {
            session: SessionId(id.into()),
            project: None,
            work: None,
            title: id.into(),
            preview: None,
            state,
            observed_at: observed_at.map(at),
            model: None,
            effort: None,
            role: None,
            outside: None,
        }
    }

    /// わざと、サービスが返さない並びと、時刻から見れば古い状態を渡す。画面は直さずにそのまま描く。
    #[test]
    fn draws_the_sections_order_and_state_the_service_returned() {
        let list = AgentList {
            sections: vec![
                AgentSection {
                    kind: AgentSectionKind::Finished,
                    rows: vec![
                        row("old", SessionState::Working, Some(NOW - 86_400)),
                        row("new", SessionState::Done, Some(NOW)),
                    ],
                },
                AgentSection {
                    kind: AgentSectionKind::NeedsAction,
                    rows: vec![row("none", SessionState::Unknown, None)],
                },
            ],
        };
        let shown = sections(&list, false, at(NOW), 0);
        assert_eq!(
            shown.iter().map(|s| s.name).collect::<Vec<_>>(),
            vec!["終了", "対応が必要"]
        );
        assert_eq!(
            shown
                .iter()
                .flat_map(|s| &s.rows)
                .map(|r| (r.title.as_str(), r.badge))
                .collect::<Vec<_>>(),
            vec![("old", "作業中"), ("new", "終了"), ("none", "未確認")]
        );
        assert_eq!(shown[1].rows[0].meta, "観測なし");
    }

    #[test]
    fn an_offline_list_shows_no_state_as_fact() {
        let list = AgentList {
            sections: vec![AgentSection {
                kind: AgentSectionKind::Finished,
                rows: vec![row("a", SessionState::Done, Some(NOW))],
            }],
        };
        let shown = sections(&list, true, at(NOW), 0);
        assert_eq!(
            (shown[0].rows[0].badge, shown[0].rows[0].class),
            ("未確認", "ses-unknown")
        );
    }

    #[test]
    fn a_row_shows_the_project_work_model_and_source() {
        let mut full = row("s 1", SessionState::WaitingInput, Some(NOW));
        full.project = Some("企画".into());
        full.title = "作業名".into();
        full.work = Some(WorkRef {
            project: ProjectId("p".into()),
            repo: RepoRef {
                owner: "o".into(),
                name: "r".into(),
            },
            issue: IssueNumber(139),
        });
        full.role = Some(SessionRole::Work);
        full.model = Some("sonnet".into());
        full.effort = Some(Effort::High);
        full.outside = Some(ExternalSource::Hook);
        let view = row_view(&full, false, at(NOW), 0);
        assert_eq!(view.title, "企画：作業名");
        assert_eq!(view.href, "#/sessions/s%201");
        assert_eq!(view.key, "s 1");
        assert_eq!(view.class, "ses-waiting");
        assert_eq!(
            view.meta,
            format!(
                "#139・作業用・sonnet・high・Deck の外（hooks）・最後の観測 {}",
                clock(at(NOW), at(NOW), 0)
            )
        );
    }
}
