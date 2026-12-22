//! Idea の一括の判定（#163）：頼まれたときだけ、まだ判定していないか中身の変わった Idea だけを読み、
//! 勧めを残す。列・ラベル・Issue は変えない。判定役と材料は偽物で、`claude` も GitHub も呼ばない。

use std::sync::mpsc;

use deck_agent::{FakeIdeaJudge, IdeaJudge, IdeaJudgeReply, IdeaToJudge, JudgedIdea};
use deck_service::IdeaJudging;
use deck_sources::IdeaMaterial;
use deck_sources::fake::FakeIdeaMaterials;

use crate::common::*;

struct Judged<J = FakeIdeaJudge> {
    h: Harness,
    judge: J,
    materials: FakeIdeaMaterials,
}

/// Idea の列に `titles` の Issue（#1 から）を置く。
fn ideas(titles: &[&str]) -> Judged {
    ideas_with(titles, FakeIdeaJudge::default())
}

/// 判定役を差し替えた [`ideas`]。
fn ideas_with<J: IdeaJudge + Clone + 'static>(titles: &[&str], judge: J) -> Judged<J> {
    let h = harness_with(MemoryStore::default());
    let materials = FakeIdeaMaterials::default();
    {
        let mut works = h.works.lock().unwrap();
        let mut held = materials.0.lock().unwrap();
        works.works.clear();
        for (n, title) in (1..).zip(titles) {
            works.works.push(WorkSummary {
                title: title.to_string(),
                tags: vec![Tag("area:web".into())],
                updated_at: Some(at(T0 - 100)),
                ..work_summary(n, Column::Idea)
            });
            held.materials.insert(
                n,
                IdeaMaterial {
                    body: format!("{title} の本文"),
                    ..IdeaMaterial::default()
                },
            );
        }
    }
    h.service.poll_works().unwrap();
    h.service
        .enable_idea_judge(IdeaJudging {
            judge: Arc::new(judge.clone()),
            materials: Arc::new(materials.clone()),
        })
        .unwrap();
    Judged {
        h,
        judge,
        materials,
    }
}

impl<J> Judged<J> {
    async fn list(&self) -> IdeaJudgmentList {
        let path = format!("{}?project=p", idea_judgment_paths::IDEA_JUDGMENTS);
        read(self.h.get(&path).await).await
    }

    /// 始めて、終わるまで待つ。
    async fn run(&self) -> IdeaJudgmentList {
        read::<IdeaJudgmentList>(self.start().await).await;
        self.wait().await
    }

    async fn wait(&self) -> IdeaJudgmentList {
        for _ in 0..500 {
            let list = self.list().await;
            if list.run.as_ref().is_some_and(|run| !run.running()) {
                return list;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        panic!("判定が終わらない");
    }

    async fn start(&self) -> Response {
        let request = StartIdeaJudgmentRequest {
            project: ProjectId("p".into()),
        };
        self.h
            .post(idea_judgment_paths::IDEA_JUDGMENTS, &request)
            .await
    }

    /// 一覧で見た行の問いに答える。
    async fn answer(&self, row: &IdeaJudgmentRow, text: &str, k: &str) -> Response {
        let question = row.judgment.as_ref().and_then(|j| j.asked());
        let request = AnswerIdeaRequest {
            track: row.track.clone(),
            question: question.unwrap_or_default().into(),
            answer: text.into(),
            idempotency_key: key(k),
        };
        self.h
            .post(idea_judgment_paths::IDEA_JUDGMENT_ANSWERS, &request)
            .await
    }

    /// Issue の本文を書き直す。
    fn rewrite(&self, number: u32, body: &str) {
        let mut state = self.materials.0.lock().unwrap();
        state.materials.get_mut(&number).unwrap().body = body.into();
    }

    fn comments(&self) -> Vec<String> {
        let github = self.h.github.state();
        github.comments.iter().map(|(_, b)| b.clone()).collect()
    }
}

impl Judged {
    /// 前の `calls` 回より後に渡した Idea の題。
    fn sent_after(&self, calls: usize) -> Vec<String> {
        self.judge.calls()[calls..]
            .iter()
            .flat_map(|(ideas, _)| ideas.iter().map(|idea| idea.title.clone()))
            .collect()
    }
}

fn row<'a>(list: &'a IdeaJudgmentList, title: &str) -> &'a IdeaJudgmentRow {
    list.rows
        .iter()
        .find(|row| row.title == title)
        .unwrap_or_else(|| panic!("{title} の行がない"))
}

fn verdict(list: &IdeaJudgmentList, title: &str) -> Option<IdeaVerdict> {
    row(list, title).judgment.as_ref().map(|j| j.verdict)
}

#[tokio::test]
async fn ideas_are_judged_together_without_changing_the_board_or_github() {
    let j = ideas(&["直す案", "費用の案", "古い案", "いつかの案"]);
    j.judge.answer("直す", IdeaVerdict::Adopt);
    j.judge.answer("費用", IdeaVerdict::Ask);
    j.judge.answer("古い", IdeaVerdict::Decline);
    // 開いただけでは判定しない。
    let before = j.list().await;
    assert_eq!((before.rows.len(), before.waiting), (4, 4));
    assert_eq!(before.run, None);
    assert!(j.judge.calls().is_empty());
    let tracks = j.h.state().await.tracks;

    let list = j.run().await;

    let run = list.run.clone().unwrap();
    assert_eq!((run.total, run.done, run.unchanged), (4, 4, 0));
    assert_eq!(run.error, None);
    assert_eq!(run.cost_micro_usd, 500_000);
    assert_eq!(list.waiting, 0);
    assert_eq!(verdict(&list, "直す案"), Some(IdeaVerdict::Adopt));
    assert_eq!(verdict(&list, "古い案"), Some(IdeaVerdict::Decline));
    assert_eq!(verdict(&list, "いつかの案"), Some(IdeaVerdict::Later));
    let ask = row(&list, "費用の案").judgment.clone().unwrap();
    assert_eq!(ask.question.as_deref(), Some("費用の案 をどうする？"));
    assert_eq!(ask.options, ["する", "しない"]);
    assert_eq!(ask.model.as_deref(), Some("fake-model"));
    // 材料は Issue の本文とラベル。
    let sent = &j.judge.calls()[0].0;
    assert!(sent.iter().any(|i| i.body == "直す案 の本文"));
    assert_eq!(sent[0].labels, ["area:web"]);
    // 看板も GitHub も変わらない。
    assert_eq!(j.h.state().await.tracks, tracks);
    {
        let github = j.h.github.state();
        assert!(github.comments.is_empty() && github.labels.is_empty());
    }

    // 使った費用は、費用の台帳の企画と実行役の行に入る。
    let ledger: CostLedger = read(j.h.get(DeviceRoute::GetCostLedger.path()).await).await;
    assert_eq!(ledger.total.cost_micro_usd, 500_000);
    assert_eq!(ledger.by_project[0].project, Some(ProjectId("p".into())));
    assert_eq!(ledger.by_executor[0].label, "Idea の判定 / fake-model");
}

#[tokio::test]
async fn only_new_and_changed_ideas_are_read_again() {
    let j = ideas(&["案その1", "案その2", "案その3"]);
    j.run().await;
    assert_eq!(j.judge.calls().len(), 1);

    // 何も変わっていなければ、材料だけを見て、AI は呼ばない。
    let again = j.run().await;
    assert_eq!(j.judge.calls().len(), 1);
    let run = again.run.unwrap();
    assert_eq!((run.total, run.unchanged, run.cost_micro_usd), (0, 3, 0));

    // 更新時刻だけが進んだ Issue は「動いた」と出し、中身が同じなら読ませずに印を消す。
    j.h.works.lock().unwrap().works[0].updated_at = Some(at(T0));
    j.h.service.poll_works().unwrap();
    let moved = j.list().await;
    assert_eq!(moved.waiting, 1);
    assert!(row(&moved, "案その1").moved);
    assert_eq!(j.run().await.waiting, 0);
    assert_eq!(j.judge.calls().len(), 1);

    // PR のマージは Issue の更新時刻を進めないことがある。材料の中身で気づく。
    j.materials
        .0
        .lock()
        .unwrap()
        .materials
        .get_mut(&2)
        .unwrap()
        .merged_prs
        .push((9, "直した".into()));
    // 新しい Idea も足す。
    {
        let mut works = j.h.works.lock().unwrap();
        works.works.push(WorkSummary {
            title: "案その4".into(),
            ..work_summary(4, Column::Idea)
        });
        let mut materials = j.materials.0.lock().unwrap();
        materials.materials.insert(4, IdeaMaterial::default());
    }
    j.h.service.poll_works().unwrap();
    j.run().await;
    let mut sent = j.sent_after(1);
    sent.sort();
    assert_eq!(sent, ["案その2", "案その4"]);
    let (ideas, others) = j.judge.calls().pop().unwrap();
    assert!(ideas.iter().any(|i| i.merged_prs == ["#9 直した"]));
    assert!(others.contains(&"#1 案その1（Idea）".to_string()));
}

#[tokio::test]
async fn held_ideas_and_other_columns_are_not_judged() {
    let j = ideas(&["寝かせる案", "上げた案", "残る案"]);
    let state = j.h.state().await;
    let hold = TriageTrackRequest {
        decision: TriageDecision::Hold(TriageHold {
            until: at(T0 + 86_400),
            reason: None,
        }),
        idempotency_key: key("hold"),
    };
    let held = card_of(&state, 1).track.id;
    read::<Track>(
        j.h.post(&format!("/v2/tracks/{}/triage", held.0), &hold)
            .await,
    )
    .await;
    adopt(&j.h, &card_of(&state, 2).track.id.0, "adopt").await;
    let memo = new_track("メモだけの案", vec![], "memo");
    read::<Track>(j.h.post("/v2/tracks", &memo).await).await;

    let list = j.run().await;

    // Issue のない Idea は、読むものがないので一覧にも入れない。
    let titles: Vec<&str> = list.rows.iter().map(|r| r.title.as_str()).collect();
    assert_eq!(titles, ["残る案"]);
    assert_eq!(j.sent_after(0), ["残る案"]);
    // 上げた作業は、重なりを見るための題としてだけ渡す。
    assert_eq!(j.judge.calls()[0].1, ["#2 上げた案（Todo）"]);
}

#[tokio::test]
async fn a_failure_keeps_what_was_judged_and_the_next_run_reads_the_rest() {
    let titles: Vec<String> = (1..=20).map(|n| format!("案{n:02}")).collect();
    let titles: Vec<&str> = titles.iter().map(String::as_str).collect();
    let j = ideas(&titles);
    j.judge.skip("案03");
    let list = j.run().await;
    // 15件ずつ2回。答えの返らなかった1件は、残りとして知らせる。
    assert_eq!(j.judge.calls().len(), 2);
    assert_eq!(list.waiting, 1);
    let run = list.run.unwrap();
    assert_eq!((run.total, run.done), (20, 19));
    assert!(run.error.unwrap().contains("1 件は答えが返らなかった"));

    j.judge.fail(Some("利用の枠が切れた"));
    let list = j.run().await;
    assert_eq!(j.sent_after(2), ["案03"]);
    assert_eq!(list.waiting, 1);
    let run = list.run.unwrap();
    assert!(run.error.unwrap().contains("利用の枠が切れた"));
    // 失敗した回にも費用はかかっている。
    assert_eq!(run.cost_micro_usd, 500_000);
}

#[tokio::test]
async fn an_unreadable_issue_is_not_judged_on_its_title_alone() {
    let j = ideas(&["読める案", "読めない案"]);
    j.materials.0.lock().unwrap().materials.remove(&2);
    let list = j.run().await;
    assert_eq!(j.sent_after(0), ["読める案"]);
    assert_eq!(verdict(&list, "読めない案"), None);
    let error = list.run.unwrap().error.unwrap();
    assert!(error.contains("1 件は Issue を読めなかった"));

    j.materials.0.lock().unwrap().fail_with = Some(SourceError::Failed("落ちている".into()));
    let error = j.run().await.run.unwrap().error.unwrap();
    assert!(error.contains("落ちている"));
    assert_eq!(j.judge.calls().len(), 1);
}

#[tokio::test]
async fn an_answer_is_written_to_the_issue_once_and_read_by_the_next_run() {
    let j = ideas(&["費用の案", "ふつうの案"]);
    j.judge.answer("費用", IdeaVerdict::Ask);
    let list = j.run().await;
    let ask = row(&list, "費用の案").clone();
    let plain = row(&list, "ふつうの案").clone();

    let written: IdeaAnswer = read(j.answer(&ask, " 使う。月に1回まで ", "a1").await).await;
    assert_eq!(written.text, "使う。月に1回まで");
    // 二度押しでは書き直さない。
    let again: IdeaAnswer = read(j.answer(&ask, " 使う。月に1回まで ", "a1").await).await;
    assert_eq!(again, written);
    {
        let github = j.h.github.state();
        assert_eq!(
            github.comments,
            [(
                "repos/o/r/issues/1/comments".to_string(),
                "要相談への答え（利用者が Deck で記入）\n\n> 費用の案 をどうする？\n\n使う。月に1回まで"
                    .to_string()
            )]
        );
        assert!(github.labels.is_empty());
    }
    let list = j.list().await;
    assert_eq!(row(&list, "費用の案").answer, Some(written));
    assert_eq!(list.waiting, 1);
    // 答えても列は変わらない。
    let card = card_of(&j.h.state().await, 1);
    assert_eq!(card.track.column, Column::Idea);

    // 空の答えと、要相談でない Idea への答えは断る。
    error(j.answer(&ask, " ", "a2").await, ApiErrorKind::Invalid).await;
    error(j.answer(&plain, "する", "a3").await, ApiErrorKind::Conflict).await;
    assert_eq!(j.h.github.state().comments.len(), 1);

    // コメントが増えたので、次の判定は答えを読んだものになる。
    j.materials
        .0
        .lock()
        .unwrap()
        .materials
        .get_mut(&1)
        .unwrap()
        .comments
        .push("要相談への答え：使う".into());
    let list = j.run().await;
    assert_eq!(j.sent_after(1), ["費用の案"]);
    assert_eq!(row(&list, "費用の案").answer, None);
}

#[tokio::test]
async fn judging_is_refused_without_a_judge_or_for_an_unknown_project() {
    let h = harness();
    let request = |project: &str| StartIdeaJudgmentRequest {
        project: ProjectId(project.into()),
    };
    let path = idea_judgment_paths::IDEA_JUDGMENTS;
    error(h.post(path, &request("p")).await, ApiErrorKind::Conflict).await;
    let j = ideas(&["案"]);
    error(
        j.h.post(path, &request("nope")).await,
        ApiErrorKind::NotFound,
    )
    .await;
    let unknown = format!("{path}?project=nope");
    error(j.h.get(&unknown).await, ApiErrorKind::NotFound).await;
}

type Reply = Result<Vec<JudgedIdea>, AgentError>;
type Answer = dyn Fn(&[IdeaToJudge]) -> Option<Reply> + Send + Sync;

/// 渡した関数で答える判定役。`None` を返すと、費用も分からない失敗（時間切れ）にする。
#[derive(Clone)]
struct Script(Arc<Answer>, Arc<Mutex<usize>>);

fn script(answer: impl Fn(&[IdeaToJudge]) -> Option<Reply> + Send + Sync + 'static) -> Script {
    Script(Arc::new(answer), Arc::default())
}

impl IdeaJudge for Script {
    fn judge(&self, ideas: &[IdeaToJudge], _: &[String]) -> IdeaJudgeReply {
        *self.1.lock().unwrap() += 1;
        let reply = (self.0)(ideas);
        IdeaJudgeReply {
            usage: reply.is_some().then_some(Usage {
                input_tokens: 1,
                output_tokens: 1,
                cache_read_tokens: 0,
                cost_usd: 0.5,
            }),
            judged: reply.unwrap_or_else(|| Err(AgentError::Draft("時間切れ".into()))),
            model: None,
        }
    }
}

fn asking(idea: &IdeaToJudge, question: &str, options: &[&str]) -> JudgedIdea {
    JudgedIdea {
        reference: idea.reference.clone(),
        verdict: IdeaVerdict::Ask,
        reason: "理由".into(),
        question: Some(question.into()),
        options: options.iter().map(|o| (*o).to_string()).collect(),
    }
}

fn later(idea: &IdeaToJudge) -> JudgedIdea {
    JudgedIdea {
        verdict: IdeaVerdict::Later,
        question: None,
        ..asking(idea, "", &[])
    }
}

#[tokio::test]
async fn an_answer_to_a_question_that_was_replaced_is_refused() {
    let j = ideas_with(
        &["案"],
        script(|ideas| {
            let (question, options) = if ideas[0].body == "直した" {
                ("データを消してよい？", ["だめ", "よい"])
            } else {
                ("色は青でよい？", ["よい", "だめ"])
            };
            Some(Ok(vec![asking(&ideas[0], question, &options)]))
        }),
    );
    let seen = j.run().await.rows[0].clone();
    j.rewrite(1, "直した");
    let now = j.run().await.rows[0].clone();

    error(j.answer(&seen, "よい", "a1").await, ApiErrorKind::Conflict).await;
    assert!(j.comments().is_empty());

    read::<IdeaAnswer>(j.answer(&now, "だめ", "a2").await).await;
    assert_eq!(
        j.comments(),
        ["要相談への答え（利用者が Deck で記入）\n\n> データを消してよい？\n\nだめ"]
    );
}

#[tokio::test]
async fn a_question_is_answered_once_and_not_after_it_left_the_ideas() {
    let j = ideas(&["案1", "案2", "案3"]);
    j.judge.answer("案", IdeaVerdict::Ask);
    let list = j.run().await;
    let first = row(&list, "案1");
    read::<IdeaAnswer>(j.answer(first, "する", "a1").await).await;
    // 開いたままの別の端末から、別の鍵で送った2つ目。
    error(
        j.answer(first, "しない", "a2").await,
        ApiErrorKind::Conflict,
    )
    .await;

    // Todo に上げた Idea と、保留にした Idea にも書かない。
    let adopted = row(&list, "案2");
    adopt(&j.h, &adopted.track.0, "adopt").await;
    error(
        j.answer(adopted, "する", "a3").await,
        ApiErrorKind::Conflict,
    )
    .await;
    let held = row(&list, "案3");
    let hold = TriageTrackRequest {
        decision: TriageDecision::Hold(TriageHold {
            until: at(T0 + 86_400),
            reason: None,
        }),
        idempotency_key: key("hold"),
    };
    let path = format!("/v2/tracks/{}/triage", held.track.0);
    read::<Track>(j.h.post(&path, &hold).await).await;
    let before = j.comments().len();
    error(j.answer(held, "する", "a4").await, ApiErrorKind::Conflict).await;
    assert_eq!(j.comments().len(), before);
    let answers = j.comments();
    let answers = answers.iter().filter(|c| c.starts_with("要相談への答え"));
    assert_eq!(answers.count(), 1);
}

#[tokio::test]
async fn text_written_by_the_judge_calls_no_one_when_it_is_posted() {
    let j = ideas_with(
        &["案"],
        script(|ideas| {
            let options = ["@someone に\n[頼む](https://example.com)", "やめる"];
            let mut found = asking(&ideas[0], "@x に聞く？", &options);
            found.reason = "@y が言った".into();
            Some(Ok(vec![found]))
        }),
    );
    let row = j.run().await.rows[0].clone();
    let judgment = row.judgment.clone().unwrap();
    assert_eq!(judgment.reason, "＠y が言った");
    read::<IdeaAnswer>(j.answer(&row, &judgment.options[0], "a1").await).await;
    assert_eq!(
        j.comments(),
        [
            "要相談への答え（利用者が Deck で記入）\n\n> ＠x に聞く？\n\n＠someone に [頼む] (https://example.com)"
        ]
    );
}

#[tokio::test]
async fn one_failed_batch_does_not_block_the_rest_but_two_in_a_row_stop() {
    let titles: Vec<String> = (1..=50).map(|n| format!("案{n:02}")).collect();
    let titles: Vec<&str> = titles.iter().map(String::as_str).collect();
    let judge = script(|ideas| {
        if ideas.iter().any(|idea| idea.body == "時間切れ") {
            return None;
        }
        if ideas.iter().any(|idea| idea.body == "読めない") {
            return Some(Err(AgentError::Draft("JSON でなかった".into())));
        }
        Some(Ok(ideas.iter().map(later).collect()))
    });
    let j = ideas_with(&titles, judge);
    // 看板の並びで、1回目に入る Idea。
    let order: Vec<u32> = j
        .list()
        .await
        .rows
        .iter()
        .map(|r| r.issue.number().0)
        .collect();
    j.rewrite(order[0], "読めない");
    let list = j.run().await;
    assert_eq!(*j.judge.1.lock().unwrap(), 4);
    assert_eq!(list.waiting, 15);
    let run = list.run.unwrap();
    assert_eq!((run.total, run.done, run.uncosted), (50, 35, 0));
    let error = run.error.unwrap();
    assert!(error.contains("15 件は答えが返らなかった（JSON でなかった）"));

    // 続けて2回失敗したら、残りは読ませない。費用の分からない回も数える。
    for number in &order {
        j.rewrite(*number, "時間切れ");
    }
    let run = j.run().await.run.unwrap();
    assert_eq!(*j.judge.1.lock().unwrap(), 6);
    assert_eq!((run.total, run.done, run.uncosted), (50, 0, 2));
    assert_eq!(run.cost_micro_usd, 0);
    assert!(run.error.unwrap().contains("時間切れ"));
}

/// 合図を1つ受けるたびに1回答える判定役。
fn gated(answer: fn(&[IdeaToJudge]) -> Reply) -> (mpsc::Sender<()>, Script) {
    let (go, wait) = mpsc::channel::<()>();
    let wait = Mutex::new(wait);
    let judge = script(move |ideas| {
        wait.lock().unwrap().recv().unwrap();
        Some(answer(ideas))
    });
    (go, judge)
}

#[tokio::test]
async fn an_answer_sent_while_judging_is_kept_and_read_next_time() {
    let (go, judge) = gated(|ideas| {
        let options = ["使う", "使わない"];
        Ok(vec![asking(&ideas[0], "使う？", &options)])
    });
    let j = ideas_with(&["案"], judge);
    go.send(()).unwrap();
    let row = j.run().await.rows[0].clone();
    j.rewrite(1, "直した");
    read::<IdeaJudgmentList>(j.start().await).await;
    while *j.judge.1.lock().unwrap() < 2 {
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    let answer: IdeaAnswer = read(j.answer(&row, "使う", "a1").await).await;
    go.send(()).unwrap();
    let list = j.wait().await;
    assert_eq!(list.rows[0].answer, Some(answer));
    assert_eq!(list.waiting, 1);

    // 次の判定は、前から付いていた答えを読んだものとして置き換える。
    go.send(()).unwrap();
    let list = j.run().await;
    assert_eq!((list.rows[0].answer.clone(), list.waiting), (None, 0));
}

#[tokio::test]
async fn a_crash_ends_the_run_and_a_second_run_or_a_drain_is_refused() {
    let (go, judge) = gated(|_| panic!("落ちた"));
    let j = ideas_with(&["案"], judge);
    read::<IdeaJudgmentList>(j.start().await).await;
    error(j.start().await, ApiErrorKind::Conflict).await;
    go.send(()).unwrap();
    let run = j.wait().await.run.unwrap();
    assert_eq!(run.error.as_deref(), Some("判定の途中で処理が落ちた"));
    j.h.service.start_drain(60).unwrap();
    error(j.start().await, ApiErrorKind::Conflict).await;
}

#[tokio::test]
async fn an_idea_crowded_by_outside_comments_keeps_its_judgment() {
    let j = ideas(&["案"]);
    {
        let mut state = j.materials.0.lock().unwrap();
        let material = state.materials.get_mut(&1).unwrap();
        material.comments.push("要相談への答え".into());
    }
    j.run().await;
    {
        let mut state = j.materials.0.lock().unwrap();
        let material = state.materials.get_mut(&1).unwrap();
        material.comments.clear();
        material.crowded = true;
    }
    let list = j.run().await;
    assert_eq!(j.judge.calls().len(), 1);
    assert_eq!((list.run.unwrap().unchanged, list.waiting), (1, 0));

    // コメントのほかが変われば読み直す。
    j.rewrite(1, "前提が変わった");
    j.run().await;
    assert_eq!(j.judge.calls().len(), 2);

    // 前の判定がなければ、見える範囲で判定する。
    let j = ideas(&["案"]);
    j.materials
        .0
        .lock()
        .unwrap()
        .materials
        .get_mut(&1)
        .unwrap()
        .crowded = true;
    j.run().await;
    assert_eq!(j.sent_after(0), ["案"]);
}

#[tokio::test]
async fn the_same_question_asked_again_takes_a_new_answer_but_a_replay_does_not_mark_a_new_one() {
    let j = ideas_with(
        &["案"],
        script(|ideas| {
            let question = if ideas[0].body == "直した" {
                "いつ？"
            } else {
                "使う？"
            };
            Some(Ok(vec![asking(&ideas[0], question, &["よい", "だめ"])]))
        }),
    );
    let first = j.run().await.rows[0].clone();
    read::<IdeaAnswer>(j.answer(&first, "まだ", "a1").await).await;
    j.rewrite(1, "少し足した");
    let again = j.run().await.rows[0].clone();
    assert_eq!(again.answer, None);
    read::<IdeaAnswer>(j.answer(&again, "まだ", "a2").await).await;
    assert_eq!(j.comments().len(), 2);

    // 問いが替わったあとに、前の要求（同じ鍵）が届き直しても、書き足さず、新しい問いにも付けない。
    j.rewrite(1, "直した");
    j.run().await;
    read::<IdeaAnswer>(j.answer(&again, "まだ", "a2").await).await;
    assert_eq!(j.comments().len(), 2);
    assert_eq!(j.list().await.rows[0].answer, None);
}
