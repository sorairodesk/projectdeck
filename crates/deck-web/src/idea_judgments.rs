//! Idea の一括の判定（#163）の、画面に出す文と並べ方。描くのは `view::idea_judge`。

use std::collections::HashMap;

use deck_api::{
    IdeaJudgmentList, IdeaJudgmentRow, IdeaVerdict, ProjectId, idea_judgment_paths, percent_encode,
};

use crate::cards::IdeaSlide;
use crate::claude_usage::usd;

/// 企画の判定の一覧を読むパス。
pub fn api_path(project: &ProjectId) -> String {
    format!(
        "{}?project={}",
        idea_judgment_paths::IDEA_JUDGMENTS,
        percent_encode(&project.0)
    )
}

/// 一覧の1行。判定と、看板のカードから取った開き先。
#[derive(Debug, Clone, PartialEq)]
pub struct JudgedRow {
    pub row: IdeaJudgmentRow,
    pub slide: IdeaSlide,
}

/// 勧めごとの行。看板から消えた（上げた・見送った・保留にした）Idea は、一覧を取り直す前でも出さない。
/// `slides` は看板の Idea の列（[`crate::cards::idea_slides`]）で、並びもこれに合わせる。
pub fn rows_of(
    list: &IdeaJudgmentList,
    slides: &[IdeaSlide],
    verdict: IdeaVerdict,
) -> Vec<JudgedRow> {
    let rows: HashMap<&str, &IdeaJudgmentRow> = list
        .rows
        .iter()
        .filter(|row| row.judgment.as_ref().is_some_and(|j| j.verdict == verdict))
        .map(|row| (row.track.0.as_str(), row))
        .collect();
    slides
        .iter()
        .filter_map(|slide| {
            Some(JudgedRow {
                row: (*rows.get(slide.id.as_str())?).clone(),
                slide: slide.clone(),
            })
        })
        .collect()
}

/// 進み具合の1行。
pub fn status_line(list: &IdeaJudgmentList) -> String {
    match &list.run {
        Some(run) if run.running() && run.total == 0 => "Issue を読んでいます".to_owned(),
        Some(run) if run.running() => {
            format!("判定しています：{} / {} 件", run.done, run.total)
        }
        _ if list.rows.is_empty() => "判定する Idea はありません".to_owned(),
        _ if list.waiting == 0 => format!("{} 件とも判定してあります", list.rows.len()),
        _ => format!(
            "{} 件のうち {} 件が、まだ判定していないか、判定のあとに動いています",
            list.rows.len(),
            list.waiting
        ),
    }
}

/// 最後の1回の結果と費用。まだなければ `None`。
pub fn run_line(list: &IdeaJudgmentList) -> Option<String> {
    let run = list.run.as_ref().filter(|run| !run.running())?;
    let mut parts = vec![format!("{} 件を判定", run.done)];
    if run.unchanged > 0 {
        parts.push(format!("{} 件は前と同じ", run.unchanged));
    }
    parts.push(format!("費用の目安 {}", usd(run.cost_micro_usd)));
    Some(format!("前の1回：{}", parts.join("・")))
}

/// 要相談への答えの下書き。選択肢と、自由に書いた文。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct AnswerDraft {
    pub option: Option<String>,
    pub note: String,
}

impl AnswerDraft {
    /// 送る文。選択肢と自由に書いた文の両方があれば続ける。どちらもなければ `None`。
    pub fn text(&self) -> Option<String> {
        let note = self.note.trim();
        match (&self.option, note.is_empty()) {
            (None, true) => None,
            (None, false) => Some(note.to_owned()),
            (Some(option), true) => Some(option.clone()),
            (Some(option), false) => Some(format!("{option}\n\n{note}")),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use deck_api::{
        GitHubItem, IdeaJudgment, IdeaJudgmentRun, IssueNumber, RepoRef, Timestamp, TrackId,
    };

    fn at() -> Timestamp {
        Timestamp::parse_rfc3339("2026-12-22T00:00:00Z").unwrap()
    }

    fn row(id: &str, verdict: Option<IdeaVerdict>) -> IdeaJudgmentRow {
        IdeaJudgmentRow {
            track: TrackId(id.into()),
            title: id.into(),
            issue: GitHubItem::new(
                RepoRef {
                    owner: "o".into(),
                    name: "r".into(),
                },
                IssueNumber(1),
            ),
            judgment: verdict.map(|verdict| IdeaJudgment {
                verdict,
                reason: "理由".into(),
                question: None,
                options: vec![],
                at: at(),
                model: None,
            }),
            answer: None,
            moved: false,
        }
    }

    fn slide(id: &str) -> IdeaSlide {
        IdeaSlide {
            id: id.into(),
            title: id.into(),
            number: 1,
            href: String::new(),
            external: false,
            review: None,
            review_text: None,
            review_by: None,
            proposed_by: None,
        }
    }

    fn list(rows: Vec<IdeaJudgmentRow>, waiting: u32) -> IdeaJudgmentList {
        IdeaJudgmentList {
            project: ProjectId("p".into()),
            rows,
            waiting,
            run: None,
        }
    }

    fn run(done: u32, total: u32, finished: bool) -> IdeaJudgmentRun {
        IdeaJudgmentRun {
            started_at: at(),
            finished_at: finished.then(at),
            total,
            done,
            unchanged: 0,
            cost_micro_usd: 1_200_000,
            error: None,
        }
    }

    #[test]
    fn rows_follow_the_board_and_leave_out_cards_that_are_gone() {
        let list = list(
            vec![
                row("a", Some(IdeaVerdict::Adopt)),
                row("b", Some(IdeaVerdict::Later)),
                row("c", Some(IdeaVerdict::Adopt)),
                row("d", Some(IdeaVerdict::Adopt)),
                row("e", None),
            ],
            1,
        );
        let slides = [slide("d"), slide("b"), slide("a"), slide("e")];
        let ids = |verdict| -> Vec<String> {
            rows_of(&list, &slides, verdict)
                .into_iter()
                .map(|r| r.slide.id)
                .collect()
        };
        assert_eq!(ids(IdeaVerdict::Adopt), ["d", "a"]);
        assert_eq!(ids(IdeaVerdict::Later), ["b"]);
        assert!(ids(IdeaVerdict::Ask).is_empty());
    }

    #[test]
    fn the_status_says_what_is_left_and_how_far_it_went() {
        assert_eq!(status_line(&list(vec![], 0)), "判定する Idea はありません");
        let mut one = list(vec![row("a", None)], 1);
        assert_eq!(
            status_line(&one),
            "1 件のうち 1 件が、まだ判定していないか、判定のあとに動いています"
        );
        one.run = Some(run(0, 0, false));
        assert_eq!(status_line(&one), "Issue を読んでいます");
        assert_eq!(run_line(&one), None);
        one.run = Some(run(15, 40, false));
        assert_eq!(status_line(&one), "判定しています：15 / 40 件");
        one.waiting = 0;
        let mut done = run(40, 40, true);
        done.unchanged = 3;
        one.run = Some(done);
        assert_eq!(status_line(&one), "1 件とも判定してあります");
        assert_eq!(
            run_line(&one).unwrap(),
            "前の1回：40 件を判定・3 件は前と同じ・費用の目安 $1.20"
        );
    }

    #[test]
    fn an_answer_joins_the_option_and_the_note() {
        let draft = |option: Option<&str>, note: &str| AnswerDraft {
            option: option.map(str::to_owned),
            note: note.to_owned(),
        };
        assert_eq!(draft(None, "  ").text(), None);
        assert_eq!(draft(Some("する"), "").text().unwrap(), "する");
        assert_eq!(draft(None, " 感触だけ ").text().unwrap(), "感触だけ");
        assert_eq!(
            draft(Some("する"), "月に1回まで").text().unwrap(),
            "する\n\n月に1回まで"
        );
    }

    #[test]
    fn the_path_names_the_project() {
        assert_eq!(
            api_path(&ProjectId("a b".into())),
            "/v2/idea-judgments?project=a%20b"
        );
    }
}
