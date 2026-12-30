//! 似た質問の組（#270）：答えの食い違いの判断待ちと、まとめて送った答えの記録。

use deck_api::attention_groups::{
    ANSWER_CONFLICT_PREFIX, AnswerConflictState, AttentionGroupLog, GroupAnswer,
    RecordGroupAnswerRequest,
};
use deck_store::{SqliteStore, StoreLocation};
use serde_json::{Value, json};

use crate::cloud::cloud_tool;
use crate::common::*;
use crate::dot::{dot_harness, written};
use crate::gateway::{agent_token, enable_cloud, gateway_tool};

const QUESTION: &str = "設定ファイルは YAML と TOML のどちらにしますか？";
const DAY: i64 = 24 * 60 * 60;

/// 企画 `p` の bot がいる Deck。
async fn deck() -> Harness {
    let h = harness();
    with_dot(&h).await;
    h
}

async fn with_dot(h: &Harness) {
    let create = CreateCoordinatorRequest {
        project: ProjectId("p".into()),
    };
    let _: Coordinator = read(h.post("/v2/coordinators", &create).await).await;
}

/// 企画 `p` の bot の質問。選択肢は「YAML」「TOML」。どの答えよりも前に聞いたもの（同時に開いていた質問）。
fn ask(name: &str, question: &str) -> AttentionItem {
    let mut item = attention(
        &format!("dot-ask:project-p:{name}"),
        AttentionKind::Decision,
    );
    item.ask = question.into();
    item.options = vec!["YAML".into(), "TOML".into()];
    item.recommended = Some(0);
    item.created_at = at(T0 - 3600);
    item
}

/// Track `track` のクラウドの質問。ほかは [`ask`] と同じ。
fn cloud_ask(track: &TrackId, name: &str, question: &str) -> AttentionItem {
    let mut item = ask(name, &format!("［クラウド：見出し］\n\n{question}"));
    item.id = AttentionId(format!("cloud-ask:{}:{name}", track.0));
    item
}

/// 企画 `project` の、Issue の付いていない新しい Track。
async fn track(h: &Harness, title: &str, project: &str) -> Track {
    let mut request = new_track(title, vec![], title);
    request.project = ProjectId(project.into());
    read(h.post("/v2/tracks", &request).await).await
}

fn pick(index: u32) -> AttentionAnswer {
    AttentionAnswer::Choice(ChoiceAnswer {
        indexes: vec![index],
        edits: None,
        reason: None,
    })
}

fn id(name: &str) -> AttentionId {
    AttentionId(format!("dot-ask:project-p:{name}"))
}

fn conflict_id(name: &str) -> AttentionId {
    AttentionId(format!("{ANSWER_CONFLICT_PREFIX}dot-ask:project-p:{name}"))
}

/// 質問を開いて、すぐ答える。
async fn answered(h: &Harness, item: AttentionItem, given: AttentionAnswer) {
    let id = item.id.clone();
    h.emit(vec![DeckEvent::AttentionOpened(item)]);
    reply(h, &id, given).await;
}

async fn reply(h: &Harness, id: &AttentionId, given: AttentionAnswer) {
    let response = answer(h, id, given, &format!("k-{}", id.0)).await;
    assert_eq!(response.status(), StatusCode::OK, "{id}");
}

/// 開いている、食い違いの判断待ち。
async fn conflicts(h: &Harness) -> Vec<AttentionItem> {
    let open = h.state().await.attention;
    open.into_iter()
        .filter(|item| item.id.0.starts_with(ANSWER_CONFLICT_PREFIX))
        .collect()
}

async fn log(h: &Harness) -> AttentionGroupLog {
    read(h.get("/v2/attention/groups").await).await
}

/// bot のターンを終わらせて、たまった知らせを受け取らせる。bot に届いた、そろえると決めた知らせ
/// （1通に何件かまとまって届くので、知らせごとに分ける）。
async fn settled_notices(h: &Harness) -> Vec<String> {
    let session_id = h.dot("project-p").await.coordinator.session;
    if let Some(session_id) = session_id {
        for state in [SessionState::Working, SessionState::Idle] {
            let mut dot = session(&session_id.0, state);
            dot.ownership = Ownership::Owned(OwnedProcess { pid: 1 });
            dot.role = Some(SessionRole::Coordinator);
            h.emit(vec![DeckEvent::SessionUpdated(dot)]);
        }
        h.advance(1);
    }
    h.sent()
        .iter()
        .flat_map(|(_, text)| text.split("［Deck からの答えの知らせ］"))
        .filter(|text| text.contains("決まった答え: "))
        .map(str::to_owned)
        .collect()
}

#[tokio::test]
async fn different_answers_to_the_same_question_open_one_ask() {
    let h = deck().await;
    // クラウドの作業と、同じ企画の bot が、同じことを聞く。
    let first = cloud_ask(&track(&h, "設定の読み込み", "p").await.id, "1", QUESTION);
    let first_id = first.id.clone();
    answered(&h, first, pick(0)).await;
    assert!(conflicts(&h).await.is_empty());
    h.advance(600);
    let mut second = ask("2", "設定ファイルは **YAML** と TOML のどちらにしますか");
    second.options.reverse();
    answered(&h, second, pick(0)).await;

    let open = conflicts(&h).await;
    assert_eq!(open.len(), 1);
    let item = &open[0];
    assert_eq!(item.id, conflict_id("2"));
    assert_eq!(item.kind, AttentionKind::Decision);
    assert_eq!(
        item.options,
        [
            "前の答え「YAML」にそろえる",
            "後の答え「TOML」にそろえる",
            "別の問いなのでこのまま",
        ]
    );
    assert_eq!(item.recommended, None);
    // 両方の問い・答え・だれが答えたか・頼んだ先が並ぶ。
    for part in [
        "前の答え：**「YAML」",
        "後の答え：**「TOML」",
        "のクラウドの作業「設定の読み込み」 の質問",
        "利用者が答えた",
        "の bot の質問",
        QUESTION,
    ] {
        assert!(item.ask.contains(part), "{part}: {}", item.ask);
    }
    // 期限がなく、企画の判断待ちの数（作業を止める上限）にも入らない。
    assert_eq!(item.deadline, None);
    assert_eq!(item.on_timeout, TimeoutDefault::Hold);
    assert_eq!((&item.session, &item.work), (&None, &None));

    // 前の答えにそろえると、後の質問の答えが変わることを bot に知らせ、閉じた答えは書き換えない。
    reply(&h, &item.id, pick(0)).await;
    let told = settled_notices(&h).await;
    assert_eq!(told.len(), 1, "{told:?}");
    for part in [
        "受け取った答え: 「TOML」",
        "決まった答え: 「YAML」",
        "自分の判断で戻さない",
    ] {
        assert!(told[0].contains(part), "{part}: {}", told[0]);
    }
    let closed: ResolvedAttentionList = read(h.get("/v2/attention/resolved").await).await;
    let second = closed.items.iter().find(|item| item.id == id("2")).unwrap();
    assert_eq!(second.answer, Some(pick(0)));
    let log = log(&h).await;
    assert_eq!(log.conflicts.len(), 1);
    assert_eq!(log.conflicts[0].state, AnswerConflictState::KeepEarlier);
    assert_eq!(log.conflicts[0].earlier, [first_id]);
    assert_eq!(log.conflicts[0].later, [id("2")]);
    assert_eq!(log.conflicts[0].project, Some(ProjectId("p".into())));
    // 定期の整理が回っても、知らせは1回だけ。
    h.advance(60);
    answered(&h, ask("9", "ログの保存期間は？"), pick(0)).await;
    assert_eq!(settled_notices(&h).await.len(), 1);
}

/// bot の停止中（#773）に決めた答えは、bot に渡さずにためて、再開したあとに1回だけ知らせる。
#[tokio::test]
async fn a_conflict_settled_while_the_bot_is_paused_is_told_after_the_resume() {
    let h = deck().await;
    answered(&h, ask("1", QUESTION), pick(0)).await;
    h.advance(600);
    answered(&h, ask("2", QUESTION), pick(1)).await;
    pause_bot(&h);
    let open = conflicts(&h).await;
    assert_eq!(open.len(), 1);
    reply(&h, &open[0].id, pick(0)).await;
    h.advance(60);
    h.service.tick_coordinators();
    assert!(settled_notices(&h).await.is_empty());
    let queued = h.coordinator_queue("project-p").await.concat();
    assert!(queued.contains("決まった答え: 「YAML」"), "{queued}");

    resume_bot(&h);
    h.service.tick_coordinators();
    assert_eq!(settled_notices(&h).await.len(), 1);
}

#[tokio::test]
async fn the_same_answer_opens_nothing_even_in_another_order() {
    let h = deck().await;
    answered(&h, ask("1", QUESTION), pick(1)).await;
    let mut second = ask("2", QUESTION);
    second.options = vec!["toml".into(), "yaml".into()];
    answered(&h, second, pick(0)).await;
    assert!(conflicts(&h).await.is_empty());
    assert!(log(&h).await.conflicts.is_empty());
}

#[tokio::test]
async fn asking_again_after_the_answer_is_not_a_conflict() {
    let h = deck().await;
    answered(&h, ask("1", QUESTION), pick(0)).await;
    h.advance(3 * 3600);
    // 同じ bot が、前の答えを受け取ったあとで聞き直した。
    let mut again = ask("2", QUESTION);
    again.created_at = at(T0 + 3 * 3600);
    answered(&h, again, pick(1)).await;
    assert!(conflicts(&h).await.is_empty());
    // ほかの相手の質問とは、新しいほうの答えだけを比べる。
    let other = track(&h, "ほか", "p").await.id;
    answered(&h, cloud_ask(&other, "1", QUESTION), pick(1)).await;
    assert!(conflicts(&h).await.is_empty());
    answered(&h, cloud_ask(&other, "2", QUESTION), pick(0)).await;
    assert_eq!(conflicts(&h).await.len(), 1);
    // 前の答えのあとで聞いても、ほかの相手なら比べる。
    let h = deck().await;
    let other = track(&h, "ほか", "p").await.id;
    answered(&h, ask("1", QUESTION), pick(0)).await;
    h.advance(3 * 3600);
    let mut late = cloud_ask(&other, "1", QUESTION);
    late.created_at = at(T0 + 3 * 3600);
    answered(&h, late, pick(1)).await;
    assert_eq!(conflicts(&h).await.len(), 1);
}

#[tokio::test]
async fn questions_of_another_or_an_unknown_project_are_not_compared() {
    let h = harness();
    let mut other = project();
    other.id = ProjectId("q".into());
    h.emit(vec![DeckEvent::ProjectUpdated(other)]);
    let open = async |title: &str, project: &str| track(&h, title, project).await;
    let (p, q) = (open("P の作業", "p").await, open("Q の作業", "q").await);
    answered(&h, cloud_ask(&p.id, "1", QUESTION), pick(0)).await;
    answered(&h, cloud_ask(&q.id, "1", QUESTION), pick(1)).await;
    assert!(conflicts(&h).await.is_empty());
    // しまった Track は、企画が分からない。全体の bot とも、ほかのしまった Track とも比べない。
    for mut track in [p, q] {
        track.archived_at = Some(at(T0));
        h.emit(vec![DeckEvent::TrackUpdated(track)]);
    }
    h.say("/v2/coordinators/global/messages", "相談", "g").await;
    let global = |name: &str| {
        let mut item = ask(name, QUESTION);
        item.id = AttentionId(format!("dot-ask:global:{name}"));
        item
    };
    for (name, index) in [("1", 0), ("2", 0)] {
        answered(&h, global(name), pick(index)).await;
    }
    let late = cloud_ask(&TrackId("none".into()), "1", QUESTION);
    answered(&h, late, pick(1)).await;
    assert!(conflicts(&h).await.is_empty());
    // 全体の bot どうしなら比べる。
    answered(&h, global("3"), pick(1)).await;
    assert_eq!(conflicts(&h).await.len(), 1);
}

/// 企画 `p`・`q` に Track が2つずつある Deck。
async fn two_projects() -> (Harness, [TrackId; 2], [TrackId; 2]) {
    let h = deck().await;
    let mut other = project();
    other.id = ProjectId("q".into());
    h.emit(vec![DeckEvent::ProjectUpdated(other)]);
    let p = [track(&h, "P1", "p").await.id, track(&h, "P2", "p").await.id];
    let q = [track(&h, "Q1", "q").await.id, track(&h, "Q2", "q").await.id];
    (h, p, q)
}

#[tokio::test]
async fn a_conflict_never_joins_the_record_of_another_project() {
    let (h, p, q) = two_projects().await;
    for (index, track) in [(0, &p[0]), (1, &p[1]), (0, &q[0]), (1, &q[1])] {
        answered(&h, cloud_ask(track, "1", QUESTION), pick(index)).await;
    }
    assert_eq!(conflicts(&h).await.len(), 2);
    let records = log(&h).await.conflicts;
    let projects: Vec<_> = records
        .iter()
        .map(|r| r.project.clone().unwrap().0)
        .collect();
    assert_eq!(projects, ["q", "p"]);
    assert!(
        records
            .iter()
            .all(|r| r.earlier.len() == 1 && r.later.len() == 1)
    );
    // 片方の企画で「別の問い」と答えても、もう片方では聞く。
    let (h, p, q) = two_projects().await;
    answered(&h, cloud_ask(&p[0], "1", QUESTION), pick(0)).await;
    answered(&h, cloud_ask(&p[1], "1", QUESTION), pick(1)).await;
    let first = conflicts(&h).await.remove(0).id;
    reply(&h, &first, pick(2)).await;
    answered(&h, cloud_ask(&q[0], "1", QUESTION), pick(0)).await;
    answered(&h, cloud_ask(&q[1], "1", QUESTION), pick(1)).await;
    assert_eq!(conflicts(&h).await.len(), 1);
}

#[tokio::test]
async fn an_answer_joins_an_open_ask_even_after_a_day() {
    let h = deck().await;
    answered(&h, ask("1", QUESTION), pick(0)).await;
    answered(&h, ask("2", QUESTION), pick(1)).await;
    h.advance(DAY + 60);
    // 前の答えが24時間より古くても、開いている判断待ちの組には入る。同じ bot の聞き直しも同じ。
    let mut late = ask("3", QUESTION);
    late.created_at = at(T0 + DAY);
    answered(&h, late, pick(1)).await;
    assert_eq!(log(&h).await.conflicts[0].later, [id("2"), id("3")]);
}

#[tokio::test]
async fn permissions_decks_own_asks_and_dismissals_are_not_compared() {
    let h = deck().await;
    // 権限の確認。
    let work = h.start(SessionRole::Work, "w").await.session.id;
    for (k, given) in [
        ("1", allow()),
        (
            "2",
            AttentionAnswer::Deny(DenyAnswer {
                message: "だめ".into(),
            }),
        ),
    ] {
        answered(&h, permission(k, &work.0), given).await;
    }
    // Deck が自分で出した問いは、同じ文で別の相手のことを聞く。
    for (k, index) in [("1", 0), ("2", 1)] {
        let mut item = ask(k, QUESTION);
        item.id = AttentionId(format!("fix-loop:o:r:{k}:abc"));
        answered(&h, item, pick(index)).await;
    }
    // 取り下げは答えではない。
    answered(&h, ask("1", QUESTION), pick(0)).await;
    let dismiss = AttentionAnswer::Dismiss(DismissAnswer { reason: None });
    answered(&h, ask("2", QUESTION), dismiss).await;
    assert!(conflicts(&h).await.is_empty());
}

#[tokio::test]
async fn answers_older_than_a_day_are_not_compared() {
    let h = deck().await;
    answered(&h, ask("1", QUESTION), pick(0)).await;
    h.advance(DAY + 1);
    answered(&h, ask("2", QUESTION), pick(1)).await;
    assert!(conflicts(&h).await.is_empty());
    // ちょうど24時間までは比べる。
    h.advance(DAY);
    answered(&h, ask("3", QUESTION), pick(0)).await;
    assert_eq!(conflicts(&h).await.len(), 1);
}

#[tokio::test]
async fn a_group_is_asked_once_and_later_answers_join_it() {
    let h = deck().await;
    answered(&h, ask("1", QUESTION), pick(0)).await;
    answered(&h, ask("2", QUESTION), pick(1)).await;
    answered(&h, ask("3", QUESTION), pick(1)).await;
    answered(&h, ask("4", QUESTION), pick(0)).await;
    let open = conflicts(&h).await;
    assert_eq!(open.len(), 1);
    let record = &log(&h).await.conflicts[0];
    assert_eq!(record.earlier, [id("1"), id("4")]);
    assert_eq!(record.later, [id("2"), id("3")]);

    // 後の答えにそろえると、前の答えだった質問の分だけ知らせる。
    reply(&h, &open[0].id, pick(1)).await;
    assert_eq!(settled_notices(&h).await.len(), 2);
    // 決まったあとの違う答えも、同じ組では聞かず、どちらの側にも入れない。
    answered(&h, ask("5", QUESTION), pick(0)).await;
    assert!(conflicts(&h).await.is_empty());
    let log = log(&h).await;
    assert_eq!(log.conflicts.len(), 1);
    assert_eq!(log.conflicts[0].state, AnswerConflictState::KeepLater);
    assert!(log.conflicts[0].others.is_empty());
    assert_eq!(log.conflicts[0].after, [id("5")]);
    assert_eq!(settled_notices(&h).await.len(), 2);
}

#[tokio::test]
async fn a_third_answer_is_told_too_when_it_came_before_the_decision() {
    let h = deck().await;
    for (name, index) in [("1", 0), ("2", 1), ("3", 2)] {
        let mut item = ask(name, QUESTION);
        item.options.push("JSON".into());
        answered(&h, item, pick(index)).await;
    }
    assert_eq!(log(&h).await.conflicts[0].others, [id("3")]);
    reply(&h, &conflict_id("2"), pick(0)).await;
    let told = settled_notices(&h).await;
    assert_eq!(told.len(), 2, "{told:?}");
    for part in ["受け取った答え: 「TOML」", "受け取った答え: 「JSON」"] {
        assert!(told.iter().any(|text| text.contains(part)), "{told:?}");
    }
}

#[tokio::test]
async fn a_written_decision_reaches_both_sides() {
    let h = deck().await;
    answered(&h, ask("1", QUESTION), pick(0)).await;
    answered(&h, ask("2", QUESTION), pick(1)).await;
    let given = AttentionAnswer::Text(TextAnswer {
        text: "どちらでもなく JSON に".into(),
    });
    reply(&h, &conflict_id("2"), given).await;
    let told = settled_notices(&h).await;
    assert_eq!(told.len(), 2, "{told:?}");
    let decided = "決まった答え: 「どちらでもなく JSON に」";
    assert!(told.iter().all(|text| text.contains(decided)), "{told:?}");
    let record = &log(&h).await.conflicts[0];
    assert_eq!(record.state, AnswerConflictState::Written);
}

#[tokio::test]
async fn long_answers_and_their_edits_arrive_whole() {
    let h = deck().await;
    let head = "古い形式の設定ファイルを読み込む処理は残す。".repeat(6);
    let options = [format!("{head}両方読む"), format!("{head}移行だけする")];
    for (name, index) in [("1", 0), ("2", 1)] {
        let mut item = ask(name, QUESTION);
        item.options = options.to_vec();
        let given = AttentionAnswer::Choice(ChoiceAnswer {
            indexes: vec![index],
            edits: Some(format!("字下げは{index}つ")),
            reason: None,
        });
        answered(&h, item, given).await;
    }
    let card = conflicts(&h).await.remove(0);
    for part in [
        &options[0],
        &options[1],
        "添えた直し：字下げは0つ",
        "添えた直し：字下げは1つ",
    ] {
        assert!(card.ask.contains(part), "{part}: {}", card.ask);
    }
    assert!(card.options[0].contains("両方読む"), "{:?}", card.options);
    assert!(
        card.options[1].contains("移行だけする"),
        "{:?}",
        card.options
    );
    reply(&h, &card.id, pick(0)).await;
    let told = settled_notices(&h).await;
    assert_eq!(told.len(), 1);
    assert!(told[0].contains(&format!("受け取った答え: 「{}」", options[1])));
    assert!(told[0].contains(&format!("決まった答え: 「{}」", options[0])));
    assert!(told[0].contains("字下げは0つ"));
}

#[tokio::test]
async fn a_more_specific_question_is_not_told_the_decision() {
    let h = deck().await;
    answered(&h, ask("1", QUESTION), pick(0)).await;
    answered(&h, ask("2", QUESTION), pick(1)).await;
    let specific = format!("ログの{QUESTION}");
    answered(&h, ask("3", &specific), pick(1)).await;
    assert_eq!(conflicts(&h).await.len(), 1);
    assert_eq!(log(&h).await.conflicts[0].after, [id("3")]);
    reply(&h, &conflict_id("2"), pick(0)).await;
    assert_eq!(settled_notices(&h).await.len(), 1);
}

#[tokio::test]
async fn an_ask_settled_late_is_not_asked_again_right_away() {
    let h = deck().await;
    answered(&h, ask("1", QUESTION), pick(0)).await;
    answered(&h, ask("2", QUESTION), pick(1)).await;
    h.advance(20 * 3600);
    answered(&h, ask("3", QUESTION), pick(1)).await;
    h.advance(8 * 3600);
    reply(&h, &conflict_id("2"), pick(0)).await;
    h.advance(600);
    // 決めたとおりの答えを返しても、3番目の答えとの食い違いとして聞かない。
    answered(&h, ask("4", QUESTION), pick(0)).await;
    assert!(conflicts(&h).await.is_empty());
}

#[tokio::test]
async fn a_separate_question_is_never_asked_again() {
    let h = deck().await;
    answered(&h, ask("1", QUESTION), pick(0)).await;
    answered(&h, ask("2", QUESTION), pick(1)).await;
    reply(&h, &conflict_id("2"), pick(2)).await;
    assert!(settled_notices(&h).await.is_empty());
    // 日がたって、同じ問いがまた2つ来ても聞かない。
    h.advance(3 * DAY);
    answered(&h, ask("3", QUESTION), pick(0)).await;
    answered(&h, ask("4", QUESTION), pick(1)).await;
    assert!(conflicts(&h).await.is_empty());
    assert_eq!(
        log(&h).await.conflicts[0].state,
        AnswerConflictState::Separate
    );
}

#[tokio::test]
async fn an_aligned_group_can_be_asked_again_on_another_day() {
    let h = deck().await;
    answered(&h, ask("1", QUESTION), pick(0)).await;
    answered(&h, ask("2", QUESTION), pick(1)).await;
    reply(&h, &conflict_id("2"), pick(0)).await;
    h.advance(3 * DAY);
    answered(&h, ask("3", QUESTION), pick(0)).await;
    answered(&h, ask("4", QUESTION), pick(1)).await;
    assert_eq!(conflicts(&h).await[0].id, conflict_id("4"));
}

#[tokio::test]
async fn a_restart_keeps_the_group_asked() {
    let dir = tempfile::tempdir().unwrap();
    let location = StoreLocation {
        database: dir.path().join("deck.sqlite3"),
        backup_dir: dir.path().join("backups"),
    };
    let dots = dir.path().join("coordinators");
    let open = || {
        let store = SqliteStore::open(location.clone()).unwrap();
        let h = harness_in(store, Some(dots.clone()));
        h.service.poll_works().unwrap();
        h
    };
    {
        let h = open();
        with_dot(&h).await;
        answered(&h, ask("1", QUESTION), pick(0)).await;
        answered(&h, ask("2", QUESTION), pick(1)).await;
        assert_eq!(conflicts(&h).await.len(), 1);
        h.service.shutdown();
    }
    let h = open();
    assert_eq!(conflicts(&h).await.len(), 1);
    answered(&h, ask("3", QUESTION), pick(0)).await;
    assert_eq!(conflicts(&h).await.len(), 1);
    // 再起動のあとに答えても、知らせる先が分かる。
    reply(&h, &conflict_id("2"), pick(1)).await;
    assert_eq!(settled_notices(&h).await.len(), 2);
    answered(&h, ask("4", QUESTION), pick(0)).await;
    assert!(conflicts(&h).await.is_empty());
}

#[tokio::test]
async fn at_most_five_are_opened_in_a_day_for_a_project() {
    let h = deck().await;
    let topics = ["目次", "索引", "見出し", "脚注", "余白", "表紙", "奥付"];
    let question = |topic: &str| format!("「{topic}」の書き方はどうしますか");
    for (n, topic) in topics.iter().enumerate() {
        answered(&h, ask(&format!("a{n}"), &question(topic)), pick(0)).await;
        answered(&h, ask(&format!("b{n}"), &question(topic)), pick(1)).await;
    }
    assert_eq!(conflicts(&h).await.len(), 5);
    let records = log(&h).await.conflicts;
    assert_eq!(records.len(), 7, "超えた分も記録は残す");
    let over = |c: &&deck_api::attention_groups::AnswerConflict| {
        c.state == AnswerConflictState::OverLimit && c.attention.is_none()
    };
    assert_eq!(records.iter().filter(over).count(), 2);
    // 次の日には、また開く。
    h.advance(DAY);
    answered(&h, ask("c", &question("題字")), pick(0)).await;
    answered(&h, ask("d", &question("題字")), pick(1)).await;
    assert_eq!(conflicts(&h).await.len(), 6);
}

#[tokio::test]
async fn neither_the_night_nor_the_gateway_answers_a_conflict() {
    let h = deck().await;
    answered(&h, ask("1", QUESTION), pick(0)).await;
    answered(&h, ask("2", QUESTION), pick(1)).await;
    let conflict = conflict_id("2");

    let _dir = enable_cloud(&h);
    let app = cloud_router(h.service.clone());
    let duet = agent_token(&h, "duet").await;
    let (failed, item) = gateway_tool(
        &app,
        &duet,
        "read_attention",
        json!({ "attention": conflict.0 }),
    )
    .await;
    assert!(!failed, "{item}");
    assert_eq!(item["can_answer"], false, "{item}");
    let arguments = json!({
        "attention": conflict.0, "version": "x", "action": "choose",
        "choices": ["別の問いなのでこのまま"], "approval": "チャットで聞いた",
    });
    let (failed, _) = gateway_tool(&app, &duet, "answer_attention", arguments).await;
    assert!(failed);

    let night = SetOvernightRequest {
        on: true,
        until: Some(at(T0 + 8 * 3600)),
    };
    read::<OvernightMode>(h.post("/v2/overnight", &night).await).await;
    for _ in 0..8 {
        h.advance(3600);
    }
    // 期限もないので、何日たっても開いたまま。
    h.advance(10 * DAY);
    assert_eq!(conflicts(&h).await[0].id, conflict);
}

#[tokio::test]
async fn an_answer_deck_gave_at_night_is_compared_too() {
    let h = deck().await;
    answered(&h, ask("1", QUESTION), pick(1)).await;
    let night = SetOvernightRequest {
        on: true,
        until: Some(at(T0 + 8 * 3600)),
    };
    read::<OvernightMode>(h.post("/v2/overnight", &night).await).await;
    let mut item = ask("2", QUESTION);
    item.risk = Some(RiskTier::ReversibleWrite);
    item.high_impact = Some(false);
    h.emit(vec![DeckEvent::AttentionOpened(item)]);
    h.advance(60);
    let open = conflicts(&h).await;
    assert_eq!(open.len(), 1);
    assert!(
        open[0].ask.contains("おやすみモードで Deck が"),
        "{}",
        open[0].ask
    );
}

#[tokio::test]
async fn a_cloud_agent_reads_the_settled_answer() {
    let h = deck().await;
    let _dir = enable_cloud(&h);
    let app = cloud_router(h.service.clone());
    let made: Value = read(h.post("/v2/cloud/token", &json!({})).await).await;
    let token = made["token"].as_str().unwrap().to_string();
    let track = h.state().await.tracks[0].track.id.0.clone();
    read::<Value>(
        h.put(&format!("/v2/cloud/tracks/{track}"), &json!({}))
            .await,
    )
    .await;
    let arguments = json!({
        "track": track, "question": QUESTION, "options": ["YAML", "TOML"], "recommended": 0,
        "impacts": [{ "files": ["config.yaml"] }, null],
    });
    let (failed, asked) = cloud_tool(&app, &token, "ask_user", arguments).await;
    assert!(!failed, "{asked}");
    let cloud = AttentionId(asked["attention"].as_str().unwrap().into());
    reply(&h, &cloud, pick(0)).await;
    let settled = async || {
        let (_, answers) = cloud_tool(&app, &token, "get_answers", json!({ "track": track })).await;
        answers["answers"][0].clone()
    };
    assert_eq!(settled().await["settled"], Value::Null);

    answered(&h, ask("2", QUESTION), pick(1)).await;
    let open = conflicts(&h).await;
    assert_eq!(open.len(), 1);
    assert!(open[0].ask.contains("クラウドの作業「"), "{}", open[0].ask);
    assert_eq!(
        settled().await["settled"],
        Value::Null,
        "決まるまでは返さない"
    );
    reply(&h, &open[0].id, pick(1)).await;
    let row = settled().await;
    assert_eq!(row["answer"], json!({ "chosen": ["YAML"] }));
    assert_eq!(row["settled"]["answer"], "TOML");
    // bot の答えは変わらないので、知らせない。
    assert!(settled_notices(&h).await.is_empty());
}

/// 一段詳しい質問。食い違いを聞いているあいだに答えても、決まったことは伝えない。
const DETAILED: &str = "ログの設定ファイルは YAML と TOML のどちらにしますか？";

/// 質問「1」に YAML、「2」に TOML、一段詳しい「3」に TOML と答え、食い違いの判断待ちに `decision` と答えたあとで（`None` なら
/// 開いたまま）、質問 `name` を `clarify.asked` に渡して作業を始める。指示の「決めたこと」の行。
async fn decided_line_after(decision: Option<AttentionAnswer>, name: &str) -> String {
    let (h, app) = dot_harness(MemoryStore::default()).await;
    answered(&h, ask("1", QUESTION), pick(0)).await;
    h.advance(600);
    answered(&h, ask("2", QUESTION), pick(1)).await;
    answered(&h, ask("3", DETAILED), pick(1)).await;
    let open = conflicts(&h).await;
    assert_eq!(open.len(), 1);
    if let Some(decision) = decision {
        reply(&h, &open[0].id, decision).await;
    }
    let start = json!({
        "track": card_of(&h.state().await, 1).track.id, "prompt": "実装して",
        "clarify": { "asked": [id(name)] },
    });
    written(&app, "start_track_session", start).await;
    let prompt = h.runtime.calls().into_iter().rev().find_map(|call| {
        let RuntimeCall::Start(spec) = call else {
            return None;
        };
        spec.prompt.filter(|prompt| prompt.starts_with("実装して"))
    });
    let prompt = prompt.expect("作業が始まる");
    let line = prompt.lines().find_map(|line| line.strip_prefix("- "));
    let (_, answer) = line.unwrap().split_once('？').unwrap();
    answer.to_owned()
}

/// 閉じた質問で作業を始めると、似た質問とそろえて決まった答えが指示に入る（#993）。
#[tokio::test]
async fn work_started_after_the_decision_gets_the_settled_answer() {
    let yaml = " → YAML（利用者が、似た質問とそろえて決めた。はじめの答えは TOML）";
    assert_eq!(decided_line_after(Some(pick(0)), "2").await, yaml);
    // 答えの変わらない側は、今までどおり。
    let kept = " → YAML（利用者が選んだ）";
    assert_eq!(decided_line_after(Some(pick(0)), "1").await, kept);
    // 文章で決めたときは、どちらの質問にもその文。改行は1行に収める。
    let text = AttentionAnswer::Text(TextAnswer {
        text: "JSON にして、\n- コメントは別の書類へ".into(),
    });
    for (name, first) in [("1", "YAML"), ("2", "TOML")] {
        let line = decided_line_after(Some(text.clone()), name).await;
        let json = format!(
            " → JSON にして、 - コメントは別の書類へ（利用者が、似た質問とそろえて決めた。はじめの答えは {first}）"
        );
        assert_eq!(line, json);
    }
}

/// 「別の問い」と答えたときは元の答えのまま。まだ決まっていなければ、待たせずに元の答えで始めて、聞いて
/// いるところだと添える（#993）。
#[tokio::test]
async fn work_started_without_an_alignment_keeps_the_first_answer() {
    let kept = " → TOML（利用者が選んだ）";
    assert_eq!(decided_line_after(Some(pick(2)), "2").await, kept);
    // 決まっても伝えない質問には、聞いているところだとも書かない。
    assert_eq!(decided_line_after(Some(pick(0)), "3").await, kept);
    assert_eq!(decided_line_after(None, "3").await, kept);
    let asking = "。似た質問に違う答えが出ていて、どちらにそろえるかを利用者に聞いているところ）";
    for (name, first) in [("1", "YAML"), ("2", "TOML")] {
        let line = decided_line_after(None, name).await;
        assert_eq!(line, format!(" → {first}（利用者が選んだ{asking}"));
    }
}

#[tokio::test]
async fn sending_an_answer_to_a_group_leaves_one_record() {
    let h = deck().await;
    for name in ["1", "2", "3", "4"] {
        h.emit(vec![DeckEvent::AttentionOpened(ask(name, QUESTION))]);
    }
    let request = |k: &str| RecordGroupAnswerRequest {
        idempotency_key: key(k),
        first: id("1"),
        sent: vec![id("2")],
        failed: Vec::new(),
        skipped: vec![id("3")],
        excluded: vec![id("4")],
    };
    let post =
        async |request: &RecordGroupAnswerRequest| h.post("/v2/attention/groups", request).await;
    error(post(&request("early")).await, ApiErrorKind::Conflict).await;
    reply(&h, &id("1"), pick(0)).await;
    reply(&h, &id("2"), pick(0)).await;
    let made: GroupAnswer = read(post(&request("g")).await).await;
    assert_eq!(made.answer, pick(0));
    assert_eq!(made.excluded, [id("4")]);
    // 同じ鍵の再送で2件にならない。
    let again: GroupAnswer = read(post(&request("g")).await).await;
    assert_eq!(again, made);
    assert_eq!(log(&h).await.answers, [made]);
    // 同時に届いても1件。
    let sends = (0..8).map(|_| {
        let (service, request) = (h.service.clone(), request("same"));
        std::thread::spawn(move || service.record_group_answer(request).unwrap())
    });
    for send in sends.collect::<Vec<_>>() {
        send.join().unwrap();
    }
    assert_eq!(log(&h).await.answers.len(), 2);

    let mut bad = request("empty");
    bad.sent.clear();
    error(post(&bad).await, ApiErrorKind::Invalid).await;
    let mut bad = request("twice");
    bad.skipped = vec![id("2")];
    error(post(&bad).await, ApiErrorKind::Invalid).await;
    let mut bad = request("missing");
    bad.sent = vec![id("none")];
    error(post(&bad).await, ApiErrorKind::NotFound).await;

    // 組から外して違う答えを選んだものは、別の問いなので聞かない。
    reply(&h, &id("4"), pick(1)).await;
    assert!(conflicts(&h).await.is_empty());
    // 外していないものは聞く。
    reply(&h, &id("3"), pick(1)).await;
    assert_eq!(conflicts(&h).await.len(), 1);
}
