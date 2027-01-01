//! ideas の見本。値はすべて架空。

use deck_api::*;
use serde_json::Value;

use super::{Case, NOW, at, case, envelope, idea_issue_setting, schema};

fn issue_text() -> IssueText {
    IssueText {
        title: "一言の入力から Issue を作れるようにする".into(),
        body: "## 目的\n思いつきをすぐ Issue にする".into(),
    }
}

fn idea() -> Idea {
    Idea {
        id: IdeaId("20261201-090000-1".into()),
        text: "一言の入力から Issue を作る\n詳しい条件はあとで書く".into(),
        created_at: at("2026-12-01T09:00:00Z"),
        state: IdeaState::ColumnPending,
        target: Some(IdeaTarget {
            project: ProjectId("project-deck".into()),
            repo: RepoRef {
                owner: "example".into(),
                name: "project-deck".into(),
            },
        }),
        issue: Some(IdeaIssue {
            number: IssueNumber(120),
            url: "https://github.com/example/sample-app/issues/120".into(),
        }),
        error: Some("Idea 列に入れられなかった".into()),
        draft: Some(IdeaDraft::Ready(issue_text())),
    }
}

fn idea_confidence_setting() -> IdeaConfidenceSetting {
    IdeaConfidenceSetting {
        project: ProjectId("project-deck".into()),
        threshold: Some(80),
    }
}

pub fn cases() -> Vec<Case> {
    vec![
        case("idea", idea()),
        case(
            "idea_list",
            IdeaList {
                ideas: vec![
                    idea(),
                    Idea {
                        id: IdeaId("20261201-093000-1".into()),
                        text: "通勤中の思いつきを残したい".into(),
                        created_at: at(NOW),
                        state: IdeaState::Saved,
                        target: None,
                        issue: None,
                        error: None,
                        draft: Some(IdeaDraft::Pending),
                    },
                    Idea {
                        id: IdeaId("20261201-092000-1".into()),
                        text: "下書きが作れなかった一言".into(),
                        created_at: at("2026-12-01T09:20:00Z"),
                        state: IdeaState::Saved,
                        target: None,
                        issue: None,
                        error: None,
                        draft: Some(IdeaDraft::Failed("claude が時間内に応答しなかった".into())),
                    },
                ],
            },
        ),
        case(
            "create_idea_request",
            CreateIdeaRequest {
                text: "思いつきを一言で残す".into(),
                idempotency_key: IdempotencyKey("9b2d6c1e-idea-0001".into()),
                project: Some(ProjectId("project-deck".into())),
                repo: None,
            },
        ),
        case(
            "update_idea_request",
            UpdateIdeaRequest {
                text: "思いつきを一言で残す（誤字を直した）".into(),
            },
        ),
        case(
            "promote_idea_request",
            PromoteIdeaRequest {
                project: ProjectId("project-deck".into()),
                repo: Some(RepoRef {
                    owner: "example".into(),
                    name: "project-deck".into(),
                }),
                content: Some(issue_text()),
            },
        ),
        case(
            "event_idea_issue_setting_updated",
            envelope(
                1219,
                DeckEvent::IdeaIssueSettingUpdated(idea_issue_setting()),
            ),
        ),
        case(
            "set_idea_issue_setting_request",
            SetIdeaIssueSettingRequest {
                project: ProjectId("project-deck".into()),
                mode: ApprovalMode::Auto,
                idempotency_key: IdempotencyKey("9b2d6c1e-idea-setting-0001".into()),
            },
        ),
        case("idea_issue_setting", idea_issue_setting()),
        case("idea_confidence_setting", idea_confidence_setting()),
        case(
            "idea_confidence_setting_list",
            IdeaConfidenceSettingList {
                settings: vec![
                    idea_confidence_setting(),
                    IdeaConfidenceSetting {
                        project: ProjectId("sample-app".into()),
                        threshold: None,
                    },
                ],
            },
        ),
        case(
            "set_idea_confidence_setting_request",
            SetIdeaConfidenceSettingRequest {
                project: ProjectId("project-deck".into()),
                threshold: Some(80),
                idempotency_key: IdempotencyKey("9b2d6c1e-idea-confidence-0001".into()),
            },
        ),
    ]
}

pub fn root_schemas() -> Vec<(String, Value)> {
    vec![
        schema::<Idea>(),
        schema::<IdeaList>(),
        schema::<CreateIdeaRequest>(),
        schema::<UpdateIdeaRequest>(),
        schema::<PromoteIdeaRequest>(),
        schema::<SetIdeaIssueSettingRequest>(),
        schema::<IdeaIssueSetting>(),
        schema::<IdeaConfidenceSetting>(),
        schema::<IdeaConfidenceSettingList>(),
        schema::<SetIdeaConfidenceSettingRequest>(),
    ]
}
