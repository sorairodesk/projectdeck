//! Idea の一括の判定（#163）：頼まれたときだけ、まだ判定していないか中身の変わった Idea だけを読み、
//! 勧めを残す。列・ラベル・Issue は変えない。判定役と材料は偽物で、`claude` も GitHub も呼ばない。

use deck_agent::FakeIdeaJudge;
use deck_service::IdeaJudging;
use deck_sources::IdeaMaterial;
use deck_sources::fake::FakeIdeaMaterials;

use crate::common::*;

struct Judged {
    h: Harness,
    judge: FakeIdeaJudge,
    materials: FakeIdeaMaterials,
}

/// Idea の列に `titles` の Issue（#1 から）を置く。
fn ideas(titles: &[&str]) -> Judged {
    let h = harness_with(MemoryStore::default());
    let judge = FakeIdeaJudge::default();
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

impl Judged {
    async fn list(&self) -> IdeaJudgmentList {
        let path = format!("{}?project=p", idea_judgment_paths::IDEA_JUDGMENTS);
        read(self.h.get(&path).await).await
    }

    /// 始めて、終わるまで待つ。
    async fn run(&self) -> IdeaJudgmentList {
        read::<IdeaJudgmentList>(self.start().await).await;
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

    async fn answer(&self, track: &TrackId, text: &str, k: &str) -> Response {
        let request = AnswerIdeaRequest {
            track: track.clone(),
            answer: text.into(),
            idempotency_key: key(k),
        };
        self.h
            .post(idea_judgment_paths::IDEA_JUDGMENT_ANSWERS, &request)
            .await
    }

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
    let ask = row(&list, "費用の案").track.clone();
    let plain = row(&list, "ふつうの案").track.clone();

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
