//! 作業の終わりの報告（`service/worker_report.rs`、#1224）。

use crate::common::*;
use crate::dot::{dot_harness, written};

const NOTICE: &str = "［Deck からの作業の知らせ］";

fn notices(h: &Harness) -> Vec<String> {
    let mut sent = h
        .sent()
        .into_iter()
        .map(|(_, text)| text)
        .collect::<Vec<_>>();
    sent.retain(|text| text.starts_with(NOTICE));
    sent
}

fn records(h: &Harness) -> Vec<serde_json::Value> {
    std::fs::read_to_string(h.home.path().join("worker-reports.jsonl"))
        .unwrap_or_default()
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect()
}

/// `id` のターンが終わった。`stop` は止まった理由。
fn finished(session: &SessionId, id: &str, stop: Option<&str>, is_error: bool) -> DeckEvent {
    DeckEvent::TurnFinished(TurnFinished {
        session: session.clone(),
        turn_id: Some(TurnId(id.into())),
        is_error,
        stop_reason: stop.map(String::from),
        duration_ms: 1,
        usage: Usage {
            input_tokens: 1,
            output_tokens: 1,
            cache_read_tokens: 0,
            cost_usd: 0.0,
        },
        models: Vec::new(),
    })
}

fn said(session: &SessionId, seq: u32, text: &str) -> DeckEvent {
    DeckEvent::MessageAppended(message(&session.0, seq, vec![text_block(text)]))
}

/// 本文のあとに、決まった形の報告を付けた返答。
fn reply(json: &serde_json::Value) -> String {
    format!("長い説明です。\n\n```deck-report\n{json}\n```\n")
}

fn question() -> String {
    reply(&serde_json::json!({
        "result": "question", "did": "画面を2案作りました", "checks": ["cargo test → exit 0"],
        "left": "どちらの案にするか",
        "question": { "ask": "どちらにしますか？", "options": ["案A", "案B"], "recommended": "案A" },
    }))
}

/// bot が始めた作業と、その Track。`pr` があれば、作業に開いた PR を付ける。
async fn worker(pr_state: Option<PrState>) -> (Harness, SessionId, String) {
    let (h, app) = dot_harness(MemoryStore::default()).await;
    let track = card_of(&h.state().await, 1).track.id.0;
    let start = serde_json::json!({ "track": track, "prompt": "実装して" });
    let started = written(&app, "start_track_session", start).await;
    let worker = SessionId(started["session"].as_str().unwrap().into());
    if let Some(state) = pr_state {
        let mut work = work_summary(1, Column::InProgress);
        work.pr = Some(pr(state));
        h.works.lock().unwrap().works[0] = work;
        h.service.poll_works().unwrap();
    }
    (h, worker, track)
}

#[tokio::test]
async fn a_question_reaches_the_bot_even_while_a_pr_is_open() {
    let (h, worker, track) = worker(Some(PrState::Draft)).await;

    // PR の結果を待つための終わりは、今までどおり知らせない。
    let done = reply(&serde_json::json!({ "result": "done", "did": "PR を出しました" }));
    h.emit(vec![
        said(&worker, 100, &done),
        finished(&worker, "t1", None, false),
    ]);
    assert!(notices(&h).is_empty());

    h.emit(vec![
        said(&worker, 101, &question()),
        finished(&worker, "t2", None, false),
    ]);
    let sent = notices(&h);
    assert_eq!(sent.len(), 1, "{sent:?}");
    for part in [
        "質問",
        "どちらにしますか？",
        "案A",
        "案B",
        "画面を2案作りました",
        "exit 0",
    ] {
        assert!(sent[0].contains(part), "{part} がない: {}", sent[0]);
    }
    assert!(
        !sent[0].contains("長い説明"),
        "形どおりなら要点だけ: {}",
        sent[0]
    );

    // 前のターンの質問を、本文のない次のターンのものとは読まない。
    h.emit(vec![finished(&worker, "t3", None, false)]);
    assert_eq!(notices(&h).len(), 1);

    let records = records(&h);
    let turns: Vec<_> = records
        .iter()
        .map(|r| (r["turn"].as_str().unwrap(), r["format"].as_str().unwrap()))
        .collect();
    assert_eq!(turns, [("t1", "ok"), ("t2", "ok"), ("t3", "missing")]);
    assert_eq!(records[1]["session"], worker.0);
    assert_eq!(records[1]["asked"], true);
    assert_eq!(records[1]["tracks"], serde_json::json!([track]));
    assert_eq!(records[1]["report"]["result"], "question");
    assert!(records[0].get("notice").is_none(), "知らせていない");
    // 前の形なら、開いた PR があるので送らなかった。
    assert_eq!(records[1]["notice"]["before"], 0);
    // 送った文から、後ろに添えた「送らなかった動き」の行を除いた長さ。
    let own = sent[0]
        .split("\n\n［Deck が bot に送らなかった")
        .next()
        .unwrap();
    assert_eq!(
        records[1]["notice"]["chars"],
        own.trim_end().chars().count()
    );

    // 報告の「できた」では、列は動かない。
    let card = card_by_track(&h, &track).await;
    assert_ne!(card.track.column, Column::Done);
}

async fn card_by_track(h: &Harness, track: &str) -> TrackCard {
    let state = h.state().await;
    state
        .tracks
        .into_iter()
        .find(|c| c.track.id.0 == track)
        .unwrap()
}

#[tokio::test]
async fn a_worker_that_could_not_do_it_is_told_even_while_a_pr_is_open() {
    let (h, worker, _) = worker(Some(PrState::Draft)).await;
    let failed = reply(&serde_json::json!({
        "result": "failed", "did": "CI の失敗を調べました", "left": "直し方が分かりません",
    }));
    h.emit(vec![
        said(&worker, 100, &failed),
        finished(&worker, "t1", None, false),
    ]);
    let sent = notices(&h);
    assert_eq!(sent.len(), 1, "{sent:?}");
    assert!(sent[0].contains("できなかった") && sent[0].contains("直し方が分かりません"));
}

#[tokio::test]
async fn a_reply_without_the_form_is_passed_on_as_before() {
    let (h, worker, _) = worker(None).await;
    let broken = "```deck-report\n{\"result\": \"done\",\n```";
    let unknown = reply(&serde_json::json!({ "result": "perfect", "did": "x" }));
    let replies = [
        ("PR を作りました", "missing"),
        (broken, "broken"),
        (&unknown, "broken"),
    ];
    for (n, (text, _)) in replies.iter().enumerate() {
        let seq = 100 + u32::try_from(n).unwrap();
        h.emit(vec![
            said(&worker, seq, text),
            finished(&worker, &format!("t{n}"), None, false),
        ]);
        // bot が次の知らせを受け取れるように、ターンを終わらせる。
        let dots = h.service.coordinators().unwrap().coordinators;
        let dot = dots.into_iter().find(|d| d.id.0 == "project-p").unwrap();
        let dot = dot.session.unwrap();
        h.owned_state(&dot, SessionState::Idle, SessionRole::Coordinator);
        h.service.tick_coordinators();
    }
    let sent = notices(&h);
    assert_eq!(sent.len(), 3, "{sent:?}");
    for ((text, format), (sent, record)) in replies.iter().zip(sent.iter().zip(records(&h))) {
        assert!(
            sent.contains("最後の返答（先頭の1500文字まで）:\n"),
            "{sent}"
        );
        assert!(sent.contains(text.trim()), "{sent}");
        assert_eq!(record["format"], *format);
        assert_eq!(record["notice"]["chars"], record["notice"]["before"]);
    }
}

#[tokio::test]
async fn a_formatted_notice_is_shorter_than_before_and_says_so_in_the_record() {
    let (h, worker, _) = worker(None).await;
    let long = format!(
        "{}{}",
        "調べたことの説明。".repeat(100),
        reply(&serde_json::json!({
            "result": "done", "did": "調べました", "checks": "cargo test → exit 0", "left": "",
        }))
    );
    h.emit(vec![
        said(&worker, 100, &long),
        finished(&worker, "t1", None, false),
    ]);
    let record = &records(&h)[0]["notice"];
    let (chars, before) = (
        record["chars"].as_u64().unwrap(),
        record["before"].as_u64().unwrap(),
    );
    assert!(chars + 500 < before, "{chars} / {before}");
    assert!(notices(&h)[0].contains("結果: できた"));
}

#[tokio::test]
async fn stopped_and_failed_turns_do_not_use_a_report() {
    let (h, worker, _) = worker(Some(PrState::Draft)).await;
    // 中断したターン。途中まで書いた質問で bot を起こさない。
    h.emit(vec![
        said(&worker, 100, &question()),
        finished(&worker, "t1", Some("interrupted"), false),
    ]);
    assert!(notices(&h).is_empty());
    // 失敗したターンは、失敗として知らせる。
    h.emit(vec![
        said(&worker, 101, &question()),
        finished(&worker, "t2", Some("error_during_execution"), true),
    ]);
    let sent = notices(&h);
    assert_eq!(sent.len(), 1);
    assert!(sent[0].contains("失敗しました（error_during_execution）"));
    assert!(sent[0].contains("最後の返答（先頭の"));
    assert!(
        records(&h).is_empty(),
        "形を守ったかは、ふつうに終わったターンだけで数える"
    );
}

/// 利用者が「今すぐ伝える」で途中で止めたターン（#487）は、会話がすぐ続くので bot に知らせない。続きは知らせる。
#[tokio::test]
async fn a_turn_the_user_overtook_is_not_told_as_an_end() {
    let (h, worker, _) = worker(None).await;
    h.emit(vec![
        said(&worker, 100, &question()),
        finished(&worker, "t1", Some(deck_agent::OVERTAKEN), false),
    ]);
    assert!(notices(&h).is_empty() && records(&h).is_empty());
    h.emit(vec![
        said(&worker, 101, &question()),
        finished(&worker, "t2", None, false),
    ]);
    assert_eq!((notices(&h).len(), records(&h).len()), (1, 1));
}

#[tokio::test]
async fn a_subagents_words_are_not_the_workers_report() {
    let (h, worker, _) = worker(Some(PrState::Draft)).await;
    let mut inner = message(&worker.0, 100, vec![text_block(&question())]);
    inner.parent_tool_use_id = Some("toolu_1".into());
    h.emit(vec![
        DeckEvent::MessageAppended(inner),
        finished(&worker, "t1", None, false),
    ]);
    assert!(notices(&h).is_empty());
    assert_eq!(records(&h)[0]["format"], "missing");
}

#[tokio::test]
async fn turns_that_end_together_keep_their_own_reports() {
    let (h, worker, _) = worker(Some(PrState::Draft)).await;
    let done = reply(&serde_json::json!({ "result": "done", "did": "直しました" }));
    h.emit(vec![
        said(&worker, 100, &question()),
        finished(&worker, "t1", None, false),
        said(&worker, 101, &done),
        finished(&worker, "t2", None, false),
    ]);
    let results: Vec<_> = records(&h)
        .iter()
        .map(|r| r["report"]["result"].clone())
        .collect();
    assert_eq!(results, ["question", "done"]);
}

#[tokio::test]
async fn work_without_a_bot_is_recorded_only_when_it_reports() {
    let (h, _, _) = worker(None).await;
    // 利用者が画面から始めた作業には、報告の形を頼んでいないので、付いていなくても数えない。
    let own = h.start(SessionRole::Work, "own").await.session.id;
    h.emit(vec![
        said(&own, 100, "できました"),
        finished(&own, "t1", None, false),
        said(&own, 101, &question()),
        finished(&own, "t2", None, false),
    ]);
    assert!(notices(&h).is_empty());
    let records = records(&h);
    assert_eq!(records.len(), 1);
    assert_eq!(records[0]["turn"], "t2");
    assert_eq!(records[0]["asked"], false);
}

#[tokio::test]
async fn a_question_in_another_shape_still_reaches_the_bot_whole() {
    let (h, worker, _) = worker(Some(PrState::Draft)).await;
    let odd = reply(&serde_json::json!({
        "result": "done", "did": "PR を出しました", "question": [{ "ask": "どちらにしますか？" }],
    }));
    h.emit(vec![
        said(&worker, 100, &odd),
        finished(&worker, "t1", None, false),
    ]);
    let sent = notices(&h);
    assert_eq!(sent.len(), 1, "{sent:?}");
    assert!(
        sent[0].contains("最後の返答（先頭の1500文字まで）")
            && sent[0].contains("どちらにしますか？")
    );
    assert_eq!(records(&h)[0]["format"], "broken");
}

#[tokio::test]
async fn a_reply_left_by_a_dead_process_is_not_the_next_turns_report() {
    let (h, worker, _) = worker(Some(PrState::Draft)).await;
    h.emit(vec![said(&worker, 100, &question())]);
    h.owned_state(&worker, SessionState::Failed, SessionRole::Work);
    h.emit(vec![finished(&worker, "t1", None, false)]);
    assert!(notices(&h).is_empty());
}
