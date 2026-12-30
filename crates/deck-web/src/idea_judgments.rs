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
    if run.uncosted > 0 {
        parts.push(format!("ほかに費用の分からない回が {} 回", run.uncosted));
    }
    Some(format!("前の1回：{}", parts.join("・")))
}

/// 答えの下書きの鍵：Track の ID と、見ている問い。読み直しで問いが替わったら、前の問いへの下書きは使わない。
pub type DraftKey = (String, String);

/// まだ答えていない要相談1つの、下書きの鍵と選択肢。
fn waiting_ask(row: &JudgedRow) -> Option<(DraftKey, &[String])> {
    let judgment = row.row.judgment.as_ref()?;
    let question = judgment.asked().filter(|_| row.row.answer.is_none())?;
    let key = (row.slide.id.clone(), question.to_owned());
    Some((key, &judgment.options))
}

/// 送る答え1つ。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReadyAnswer {
    pub key: DraftKey,
    /// Issue の番号（失敗の知らせに出す）。
    pub number: u32,
    pub text: String,
}

/// 今の問いへの下書きのうち、送れるもの。
pub fn ready_answers(
    rows: &[JudgedRow],
    drafts: &HashMap<DraftKey, AnswerDraft>,
) -> Vec<ReadyAnswer> {
    rows.iter()
        .filter_map(|row| {
            let (key, options) = waiting_ask(row)?;
            let text = drafts.get(&key)?.text(options)?;
            Some(ReadyAnswer {
                key,
                number: row.slide.number,
                text,
            })
        })
        .collect()
}

/// 答えを決めていない要相談に、おすすめ（先頭の選択肢）を選ぶ。選んだものと書いたものは変えない。
pub fn choose_recommended(rows: &[JudgedRow], drafts: &mut HashMap<DraftKey, AnswerDraft>) {
    for row in rows {
        let Some((key, options)) = waiting_ask(row) else {
            continue;
        };
        let Some(first) = options.first() else {
            continue;
        };
        let draft = drafts.entry(key).or_default();
        if draft.text(options).is_none() {
            draft.option = Some(first.clone());
        }
    }
}

/// 要相談への答えの下書き。選択肢と、自由に書いた文。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct AnswerDraft {
    pub option: Option<String>,
    pub note: String,
}

impl AnswerDraft {
    /// 送る文。選択肢と自由に書いた文の両方があれば続ける。どちらもなければ `None`。今の `options` にない
    /// 選択肢は、画面で選ばれて見えないので数えない。
    pub fn text(&self, options: &[String]) -> Option<String> {
        let note = self.note.trim();
        let option = self.option.as_ref().filter(|o| options.contains(o));
        match (option, note.is_empty()) {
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
                confidence: None,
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
            uncosted: 0,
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
        one.run.as_mut().unwrap().uncosted = 1;
        let line = run_line(&one).unwrap();
        assert!(line.ends_with("費用の目安 $1.20・ほかに費用の分からない回が 1 回"));
    }

    #[test]
    fn an_answer_joins_the_option_and_the_note() {
        let draft = |option: Option<&str>, note: &str| AnswerDraft {
            option: option.map(str::to_owned),
            note: note.to_owned(),
        };
        let options = ["する".to_owned()];
        let text = |option, note| draft(option, note).text(&options);
        assert_eq!(text(None, "  "), None);
        assert_eq!(text(Some("する"), "").unwrap(), "する");
        assert_eq!(text(None, " 感触だけ ").unwrap(), "感触だけ");
        assert_eq!(
            text(Some("する"), "月に1回まで").unwrap(),
            "する\n\n月に1回まで"
        );
        // 今の選択肢にないものは、選ばれて見えないので送らない。
        assert_eq!(text(Some("前の案"), ""), None);
        assert_eq!(text(Some("前の案"), "感触だけ").unwrap(), "感触だけ");
    }

    fn ask(id: &str, question: &str, options: &[&str]) -> JudgedRow {
        let mut row = row(id, Some(IdeaVerdict::Ask));
        let judgment = row.judgment.as_mut().unwrap();
        judgment.question = Some(question.into());
        judgment.options = options.iter().map(|o| (*o).to_owned()).collect();
        JudgedRow {
            row,
            slide: slide(id),
        }
    }

    #[test]
    fn a_draft_for_an_older_question_is_not_sent_to_the_new_one() {
        let before = [ask("a", "色は青でよい？", &["よい", "だめ"])];
        let mut drafts = HashMap::new();
        choose_recommended(&before, &mut drafts);
        let ready = ready_answers(&before, &drafts);
        assert_eq!(ready.len(), 1);
        assert_eq!(ready[0].key, ("a".into(), "色は青でよい？".into()));
        assert_eq!(ready[0].text, "よい");

        let after = [ask("a", "データを消してよい？", &["だめ", "よい"])];
        assert!(ready_answers(&after, &drafts).is_empty());
        // 同じ問いでも、選んだ選択肢がなくなれば送らない。
        let narrowed = [ask("a", "色は青でよい？", &["赤にする", "だめ"])];
        assert!(ready_answers(&narrowed, &drafts).is_empty());
    }

    #[test]
    fn the_recommended_answer_fills_only_what_is_still_open() {
        let mut answered = ask("b", "使う？", &["使う", "使わない"]);
        answered.row.answer = Some(deck_api::IdeaAnswer {
            text: "使う".into(),
            at: at(),
            url: String::new(),
        });
        let rows = [
            ask("a", "使う？", &["使う", "使わない"]),
            answered,
            ask("c", "どうする？", &[]),
            ask("d", "いつ？", &["今月", "来月"]),
        ];
        let mut drafts = HashMap::new();
        drafts.insert(
            ("a".to_owned(), "使う？".to_owned()),
            AnswerDraft {
                option: None,
                note: "条件つき".into(),
            },
        );
        choose_recommended(&rows, &mut drafts);
        let sent: Vec<_> = ready_answers(&rows, &drafts)
            .into_iter()
            .map(|r| (r.key.0, r.text))
            .collect();
        assert_eq!(
            sent,
            [
                ("a".to_owned(), "条件つき".to_owned()),
                ("d".to_owned(), "今月".to_owned())
            ]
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
