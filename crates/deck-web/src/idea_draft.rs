//! Idea の下書きと自動の設定について、画面に出す値の計算。ブラウザなしで試験できる。
//! Issue にするかどうかの判断と、題と本文の確かめはサービスが行う。

use deck_api::{ApprovalMode, Idea, IdeaDraft, IdeaIssueSetting, IdeaState, IssueText, ProjectId};

/// 画面で直した下書き。`base` はそのとき直し始めた下書きで、下書きが作り直されたら捨てる。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DraftEdit {
    pub base: IssueText,
    pub text: IssueText,
}

/// 欄に出す題と本文。直していなければ下書きのまま。
pub fn shown_text(draft: &IssueText, edit: Option<&DraftEdit>) -> IssueText {
    match edit {
        Some(edit) if edit.base == *draft => edit.text.clone(),
        _ => draft.clone(),
    }
}

/// 下書きから作れるなら、その下書き。Issue ができたあとは出さない。
pub fn usable_draft(idea: &Idea) -> Option<&IssueText> {
    match (idea.state, &idea.draft) {
        (IdeaState::Saved | IdeaState::Creating, Some(IdeaDraft::Ready(text))) => Some(text),
        _ => None,
    }
}

/// 下書きを作る（作り直す）ことができるか。サービスは、作成を始めた Idea では受けない。
pub fn can_draft(idea: &Idea) -> bool {
    idea.state == IdeaState::Saved && idea.draft != Some(IdeaDraft::Pending)
}

/// サービスの処理が続いていて、一覧を取り直すと変わる見込みがあるか。
pub fn in_progress(idea: &Idea) -> bool {
    idea.draft == Some(IdeaDraft::Pending)
        || (matches!(idea.state, IdeaState::Creating | IdeaState::ColumnPending)
            && idea.error.is_none())
}

/// 企画が自動の設定か。スナップショットに無い企画は手動。
pub fn is_auto(settings: &[IdeaIssueSetting], project: &ProjectId) -> bool {
    settings
        .iter()
        .any(|s| &s.project == project && s.mode == ApprovalMode::Auto)
}

#[cfg(test)]
mod tests {
    use deck_api::{IdeaId, Timestamp};

    use super::*;

    fn text(title: &str) -> IssueText {
        IssueText {
            title: title.into(),
            body: "本文".into(),
        }
    }

    fn idea(state: IdeaState, draft: Option<IdeaDraft>, error: Option<&str>) -> Idea {
        Idea {
            id: IdeaId("20261203-000000-1".into()),
            text: "一言".into(),
            created_at: Timestamp::from_unix_secs(0).unwrap(),
            state,
            target: None,
            issue: None,
            error: error.map(Into::into),
            draft,
        }
    }

    #[test]
    fn an_edit_is_dropped_when_the_draft_changes() {
        let edit = DraftEdit {
            base: text("下書き"),
            text: text("直した題"),
        };
        assert_eq!(shown_text(&text("下書き"), None), text("下書き"));
        assert_eq!(shown_text(&text("下書き"), Some(&edit)), text("直した題"));
        assert_eq!(shown_text(&text("作り直し"), Some(&edit)), text("作り直し"));
    }

    #[test]
    fn the_draft_is_offered_until_the_issue_exists() {
        let ready = Some(IdeaDraft::Ready(text("下書き")));
        for state in [IdeaState::Saved, IdeaState::Creating] {
            assert!(usable_draft(&idea(state, ready.clone(), None)).is_some());
        }
        for state in [IdeaState::ColumnPending, IdeaState::Promoted] {
            assert!(usable_draft(&idea(state, ready.clone(), None)).is_none());
        }
        assert!(can_draft(&idea(IdeaState::Saved, None, None)));
        assert!(can_draft(&idea(IdeaState::Saved, ready.clone(), None)));
        assert!(!can_draft(&idea(IdeaState::Creating, ready, None)));
        assert!(!can_draft(&idea(
            IdeaState::Saved,
            Some(IdeaDraft::Pending),
            None
        )));
    }

    #[test]
    fn the_list_is_refetched_while_the_service_is_working() {
        let pending = Some(IdeaDraft::Pending);
        assert!(in_progress(&idea(IdeaState::Saved, pending, None)));
        assert!(in_progress(&idea(IdeaState::Creating, None, None)));
        assert!(!in_progress(&idea(IdeaState::Creating, None, Some("失敗"))));
        assert!(!in_progress(&idea(IdeaState::Saved, None, None)));
        assert!(!in_progress(&idea(IdeaState::Promoted, None, None)));
    }

    #[test]
    fn a_project_without_a_setting_is_manual() {
        let settings = [IdeaIssueSetting {
            project: ProjectId("a".into()),
            mode: ApprovalMode::Auto,
        }];
        assert!(is_auto(&settings, &ProjectId("a".into())));
        assert!(!is_auto(&settings, &ProjectId("b".into())));
    }
}
