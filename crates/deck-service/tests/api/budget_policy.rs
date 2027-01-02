//! 予算に届いたときの振る舞い（#223、`<data_dir>/budget-policy.json`）。

use crate::common::*;
use crate::dot::MESSAGES;

/// 稼働状況を測る代わり（プロセスは Deck だけ）。
struct OnlyDeck;

impl HostProbe for OnlyDeck {
    fn sample(&mut self, _fresh_cpu: bool) -> HostSample {
        HostSample {
            cores: 8,
            processes: vec![ProcRow {
                pid: 42,
                parent: Some(1),
                name: "deck-service".into(),
                cpu_permille: 10,
                memory_bytes: 1024,
                start_unix: 1_765_000_000,
            }],
            ..HostSample::default()
        }
    }
}

fn usage_line(time: &str, id: &str, input: u64) -> String {
    format!(
        r#"{{"type":"assistant","timestamp":"{time}","requestId":"r-{id}","message":{{"id":"{id}","model":"claude-opus","usage":{{"input_tokens":{input},"output_tokens":0}}}}}}"#
    )
}

/// Claude Code の記録を書き、稼働状況から5時間の枠を読めるようにする。終わったブロックは 100 トークン、
/// いまのブロックは 30 分で 1,000 トークン（見込みは上限の目安を大きく超える）。
pub(crate) fn busy_five_hours(h: &Harness) {
    five_hours(
        h,
        &[
            usage_line("2026-11-30T13:30:00Z", "m1", 50),
            usage_line("2026-11-30T13:40:00Z", "m2", 50),
            usage_line("2026-12-01T08:50:00Z", "m3", 500),
            usage_line("2026-12-01T09:20:00Z", "m4", 500),
        ],
    );
}

fn five_hours(h: &Harness, lines: &[String]) {
    let projects = h.home.path().join("claude/projects");
    let folder = projects.join("work");
    std::fs::create_dir_all(&folder).unwrap();
    std::fs::write(folder.join("s.jsonl"), lines.join("\n") + "\n").unwrap();
    h.service
        .enable_host_monitor(
            HostMonitor::new(Box::new(OnlyDeck), None)
                .with_service_pid(42)
                .with_claude_usage_roots(vec![projects]),
        )
        .unwrap();
}

pub(crate) fn policy(h: &Harness, json: &str) {
    std::fs::write(h.home.path().join("budget-policy.json"), json).unwrap();
}

/// 新しく始める作業のモデルを1つ下げる決まりに、もう届いている状態にする。
pub fn downgrade_new_work(h: &Harness) {
    busy_five_hours(h);
    policy(
        h,
        r#"{"rules":[{"id":"five","five_hour_percent":80,"action":"downgrade"}]}"#,
    );
}

/// 止めたときの判断待ち（答えを受け取るもの）。
async fn budget_items(h: &Harness) -> Vec<AttentionItem> {
    items_with(h, "budget:").await
}

/// 知らせるだけの判断待ち。
async fn budget_notes(h: &Harness) -> Vec<AttentionItem> {
    items_with(h, "budget-note:").await
}

async fn items_with(h: &Harness, head: &str) -> Vec<AttentionItem> {
    h.state()
        .await
        .attention
        .into_iter()
        .filter(|item| item.id.0.starts_with(head))
        .collect()
}

fn last_model(h: &Harness) -> Option<String> {
    h.launched().pop().and_then(|spec| spec.model)
}

async fn start_work(h: &Harness, model: Option<&str>, k: &str) -> Response {
    let mut request = start_request(SessionRole::Work, k);
    request.model = model.map(str::to_owned);
    h.post("/v2/sessions", &request).await
}

fn finished(session: &SessionId, cost_usd: f64) -> DeckEvent {
    DeckEvent::TurnFinished(TurnFinished {
        session: session.clone(),
        turn_id: None,
        is_error: false,
        stop_reason: None,
        duration_ms: 1_000,
        usage: Usage {
            input_tokens: 10,
            output_tokens: 2,
            cache_read_tokens: 0,
            cost_usd,
        },
        models: Vec::new(),
    })
}

fn choose(index: u32) -> AttentionAnswer {
    AttentionAnswer::Choice(ChoiceAnswer {
        indexes: vec![index],
        edits: Default::default(),
        reason: None,
    })
}

#[tokio::test]
async fn without_a_policy_file_nothing_changes() {
    let h = harness();
    busy_five_hours(&h);
    h.set(project_target(), Some("opus"), None, "s1").await;
    let _: SessionResponse = read(start_work(&h, None, "w1").await).await;
    assert_eq!(last_model(&h).as_deref(), Some("opus"));
    assert!(budget_items(&h).await.is_empty());
    assert!(budget_notes(&h).await.is_empty());
}

#[tokio::test]
async fn an_unreadable_policy_file_is_ignored() {
    let h = harness();
    busy_five_hours(&h);
    policy(&h, r#"{"rules":[{"id":"five","five_hour_percent":80}]}"#);
    h.set(project_target(), Some("opus"), None, "s1").await;
    let _: SessionResponse = read(start_work(&h, None, "w1").await).await;
    assert_eq!(last_model(&h).as_deref(), Some("opus"));
    assert!(budget_items(&h).await.is_empty());
}

#[tokio::test]
async fn the_five_hour_projection_downgrades_new_work_and_tells_once() {
    let h = harness();
    busy_five_hours(&h);
    policy(
        &h,
        r#"{"rules":[{"id":"five","five_hour_percent":80,"action":"downgrade"}]}"#,
    );
    h.set(project_target(), Some("opus"), None, "s1").await;
    let _: SessionResponse = read(start_work(&h, None, "w1").await).await;
    assert_eq!(last_model(&h).as_deref(), Some("sonnet"));
    let _: SessionResponse = read(start_work(&h, None, "w2").await).await;
    assert_eq!(last_model(&h).as_deref(), Some("sonnet"));

    // 知らせるだけの判断待ちは、決まりと期間ごとに1つ。文面は最初の1回の結果によらない。
    let notes = budget_notes(&h).await;
    assert_eq!(notes.len(), 1, "{notes:?}");
    assert!(notes[0].id.0.starts_with("budget-note:p:five:"));
    assert!(notes[0].options.is_empty());
    assert!(notes[0].ask.contains("1つ下げて"), "{}", notes[0].ask);
    assert!(budget_items(&h).await.is_empty(), "止めてはいない");
}

/// 予算で下げた起動は、決めた層（企画）を変えずに、下げる前のモデルを記録に残す（#721）。起こし直しても残り、
/// 下げていない起動には欄が出ない。
#[tokio::test]
async fn a_downgraded_launch_keeps_the_model_it_was_lowered_from() {
    let h = harness();
    let folder = tempfile::tempdir().unwrap();
    h.set(project_target(), Some("opus"), None, "s1").await;
    let last = |shown: serde_json::Value| shown["launches"].as_array().unwrap().last().cloned();
    let plain = last(read(start_work(&h, None, "w1").await).await).unwrap();
    assert_eq!(plain["model"], "opus");
    assert!(plain.get("budget_downgraded_from").is_none(), "{plain}");

    downgrade_new_work(&h);
    let started: serde_json::Value = read(start_work(&h, None, "w2").await).await;
    let id = SessionId(started["session"]["id"].as_str().unwrap().into());
    let lowered = last(started).unwrap();
    assert_eq!(lowered["model"], "sonnet");
    assert_eq!(lowered["model_source"], "project");
    assert_eq!(lowered["budget_downgraded_from"], "opus", "{lowered}");

    // 起こし直しは前の実行のモデルの続きなので、印も引き継ぐ。
    let ended = |state| {
        let mut kept = session(&id.0, state);
        kept.ownership = Ownership::Owned(OwnedProcess { pid: 1 });
        kept.role = Some(SessionRole::Work);
        kept.cwd = Some(folder.path().display().to_string());
        kept.model = Some("claude-sonnet-x".into());
        DeckEvent::SessionUpdated(kept)
    };
    h.emit(vec![ended(SessionState::Idle)]);
    h.service.shutdown();
    h.emit(vec![ended(SessionState::Unknown)]);
    let path = format!("/v2/sessions/{id}/messages");
    read::<SendOutcome>(h.post(&path, &say("続き", "r1")).await).await;
    let resumed = last(read(h.get(&format!("/v2/sessions/{id}")).await).await).unwrap();
    assert_eq!(resumed["model"], "claude-sonnet-x");
    assert_eq!(resumed["model_source"], "project");
    assert_eq!(resumed["budget_downgraded_from"], "opus", "{resumed}");

    // 作業の結果の記録にも残る（#2393）。
    let track = card_of(&h.state().await, 1).track.id;
    h.emit(vec![DeckEvent::BindingAdded(WorkBinding {
        target: BindingTarget::Track(track.clone()),
        session: id,
    })]);
    let done = UpdateTrackRequest {
        column: Some(Column::Done),
        ..track_change("done")
    };
    let _: Track = read(h.post(&format!("/v2/tracks/{track}"), &done).await).await;
    let lines = std::fs::read_to_string(h.home.path().join("run-outcomes.jsonl")).unwrap();
    let mut runs = lines
        .lines()
        .map(|line| serde_json::from_str::<serde_json::Value>(line).unwrap())
        .filter(|line| line["type"] == "run");
    let run = runs.next().unwrap();
    assert_eq!(run["model_source"], "project");
    assert_eq!(run["budget_downgraded_from"], "opus", "{run}");
}

#[tokio::test]
async fn warn_only_tells_and_starts_as_is() {
    let h = harness();
    busy_five_hours(&h);
    policy(
        &h,
        r#"{"rules":[{"id":"five","five_hour_percent":80,"action":"warn"}]}"#,
    );
    h.set(project_target(), Some("opus"), None, "s1").await;
    let _: SessionResponse = read(start_work(&h, None, "w1").await).await;
    assert_eq!(last_model(&h).as_deref(), Some("opus"));
    let notes = budget_notes(&h).await;
    assert_eq!(notes.len(), 1, "{notes:?}");
    assert!(
        notes[0].ask.contains("そのまま始めます"),
        "{}",
        notes[0].ask
    );
}

#[tokio::test]
async fn rules_are_read_top_down_within_their_project_and_model() {
    let h = harness();
    busy_five_hours(&h);
    // 1つ目は別の企画、2つ目は sonnet だけなので当たらず、3つ目で下げる。
    policy(
        &h,
        r#"{"rules":[
            {"id":"other","project":"q","five_hour_percent":80,"action":"stop"},
            {"id":"sonnet-only","model":"sonnet","five_hour_percent":80,"action":"stop"},
            {"id":"five","five_hour_percent":80,"action":"downgrade"},
            {"id":"later","five_hour_percent":10,"action":"stop"}
        ]}"#,
    );
    h.set(project_target(), Some("opus"), None, "s1").await;
    let _: SessionResponse = read(start_work(&h, None, "w1").await).await;
    assert_eq!(last_model(&h).as_deref(), Some("sonnet"));
    let notes = budget_notes(&h).await;
    assert_eq!(notes.len(), 1, "{notes:?}");
    assert!(notes[0].id.0.starts_with("budget-note:p:five:"));
    assert!(budget_items(&h).await.is_empty());
}

#[tokio::test]
async fn a_fork_keeps_its_parents_model() {
    let h = harness();
    h.set(project_target(), Some("opus"), None, "s1").await;
    let first = h.start(SessionRole::Work, "w1").await.session.id;
    let state = h.state().await;
    let mut known = state
        .sessions
        .iter()
        .find(|s| s.id == first)
        .unwrap()
        .clone();
    known.model = Some("opus".into());
    known.cwd = Some(std::env::temp_dir().display().to_string());
    h.emit(vec![DeckEvent::SessionUpdated(known)]);
    busy_five_hours(&h);
    policy(
        &h,
        r#"{"rules":[{"id":"five","five_hour_percent":80,"action":"downgrade"}]}"#,
    );
    let _ = h.fork(&first, "f1").await;
    assert_eq!(last_model(&h).as_deref(), Some("opus"));
    assert_eq!(budget_notes(&h).await.len(), 1);
}

#[tokio::test]
async fn a_model_chosen_in_the_request_is_not_downgraded() {
    let h = harness();
    busy_five_hours(&h);
    policy(
        &h,
        r#"{"rules":[{"id":"five","five_hour_percent":80,"action":"downgrade"}]}"#,
    );
    let _: SessionResponse = read(start_work(&h, Some("opus"), "w1").await).await;
    assert_eq!(last_model(&h).as_deref(), Some("opus"));
    let notes = budget_notes(&h).await;
    assert_eq!(notes.len(), 1);
    assert!(
        notes[0].ask.contains("要求で選んだモデル"),
        "{}",
        notes[0].ask
    );
}

#[tokio::test]
async fn the_dot_is_not_downgraded() {
    let h = harness();
    busy_five_hours(&h);
    policy(
        &h,
        r#"{"rules":[{"id":"five","five_hour_percent":80,"action":"downgrade"}]}"#,
    );
    h.say(MESSAGES, "今の状況は？", "d1").await;
    assert_eq!(last_model(&h).as_deref(), Some("opus"));
    assert!(budget_notes(&h).await.is_empty());
}

/// 企画 p で $60 使った作業セッションを1つ残してから、7日で $50 の止める決まりを置く。
async fn over_week_budget(h: &Harness) {
    let work: SessionResponse = read(start_work(h, None, "spent").await).await;
    h.emit(vec![finished(&work.session.id, 60.0)]);
    policy(
        h,
        r#"{"rules":[{"id":"week","project":"p","week_cost_usd":50,"action":"stop"}]}"#,
    );
}

/// 終わったブロックは 1,000 トークン（上限の目安）。いまのブロックは `first` と `second` の2回の使用。
fn stop_at_ninety(h: &Harness, first: (&str, u64), second: (&str, u64)) {
    five_hours(
        h,
        &[
            usage_line("2026-11-30T13:30:00Z", "m1", 500),
            usage_line("2026-11-30T13:40:00Z", "m2", 500),
            usage_line(first.0, "m3", first.1),
            usage_line(second.0, "m4", second.1),
        ],
    );
    policy(
        h,
        r#"{"rules":[{"id":"five","five_hour_percent":90,"action":"stop"}]}"#,
    );
}

/// 使い始めの直後は、見込みが上限を超えても始められる（#3130）。
#[tokio::test]
async fn an_early_five_hour_projection_does_not_stop_new_work() {
    let h = harness();
    stop_at_ninety(
        &h,
        ("2026-12-01T09:20:00Z", 100),
        ("2026-12-01T09:25:00Z", 100),
    );
    let _: SessionResponse = read(start_work(&h, None, "w1").await).await;
    assert!(budget_items(&h).await.is_empty());
}

#[tokio::test]
async fn a_settled_five_hour_projection_stops_new_work() {
    let h = harness();
    stop_at_ninety(
        &h,
        ("2026-12-01T08:50:00Z", 100),
        ("2026-12-01T09:20:00Z", 100),
    );
    let refused = error(start_work(&h, None, "w1").await, ApiErrorKind::Conflict).await;
    assert!(refused.message.contains("見込み"), "{}", refused.message);
    assert_eq!(budget_items(&h).await.len(), 1);
}

#[tokio::test]
async fn early_actual_usage_over_the_limit_still_stops_new_work() {
    let h = harness();
    stop_at_ninety(
        &h,
        ("2026-12-01T09:20:00Z", 600),
        ("2026-12-01T09:25:00Z", 600),
    );
    let refused = error(start_work(&h, None, "w1").await, ApiErrorKind::Conflict).await;
    assert!(
        refused.message.contains("使った量") && refused.message.contains("120%"),
        "{}",
        refused.message
    );
    assert_eq!(budget_items(&h).await.len(), 1);
}

#[tokio::test]
async fn stop_refuses_new_work_with_one_ask() {
    let h = harness();
    over_week_budget(&h).await;
    let before = h.launched().len();
    let refused = error(start_work(&h, None, "w1").await, ApiErrorKind::Conflict).await;
    assert!(
        refused.message.contains("予算の決まり") && refused.message.contains("week"),
        "{}",
        refused.message
    );
    let _ = error(start_work(&h, None, "w2").await, ApiErrorKind::Conflict).await;
    assert_eq!(h.launched().len(), before, "始めない");

    let items = budget_items(&h).await;
    assert_eq!(items.len(), 1, "{items:?}");
    let ask = &items[0];
    assert!(ask.id.0.starts_with("budget:p:week:"));
    assert_eq!(ask.options.len(), 3);
    assert_eq!(ask.recommended, Some(0));

    // 会話用は止めない。
    h.start(SessionRole::Chat, "c1").await;
}

/// 今の時刻に終わった、企画 p の $`cost_usd` の独立レビューを1件残す。
fn reviewed(h: &Harness, cost_usd: f64) {
    let line = serde_json::json!({
        "v": 1, "kind": "review", "at": h.clock.now(), "project": "p", "repo": "o/r", "pr": 1,
        "head": "h1", "reviewer": "claude", "ok": true, "cost_usd": cost_usd,
    });
    std::fs::write(
        h.home.path().join("review-costs.jsonl"),
        format!("{line}\n"),
    )
    .unwrap();
}

/// ntfy へ送った本文（標準入力）を覚える。
#[derive(Default)]
struct Sent(std::sync::Mutex<Vec<String>>);

impl CommandRunner for Sent {
    fn run(&self, _: &str, _: &[&str]) -> Result<CommandOutput, SourceError> {
        panic!("ntfy の本文は標準入力で渡す");
    }

    fn run_input(&self, _: &str, _: &[&str], input: &[u8]) -> Result<CommandOutput, SourceError> {
        let body = String::from_utf8(input.to_vec()).unwrap();
        self.0.lock().unwrap().push(body);
        Ok(CommandOutput {
            code: Some(0),
            ..CommandOutput::default()
        })
    }
}

/// #2832: 費用の見張りは、独立レビューの費用を急に増えた実行役に数えない。
#[tokio::test]
async fn review_costs_are_not_told_by_the_cost_watch() {
    use deck_service::{Notifications, NtfySettings};
    let h = harness();
    let sent = Arc::new(Sent::default());
    let settings = NtfySettings {
        server: "https://ntfy.sh".into(),
        topic: "deck-test".into(),
        token_file: None,
        detail: true,
        click: None,
        delay: Duration::from_secs(10),
    };
    h.service
        .enable_notifications(Arc::new(Notifications::in_memory(
            Some(settings),
            sent.clone(),
        )))
        .unwrap();
    let work: SessionResponse = read(start_work(&h, None, "spent").await).await;
    h.emit(vec![finished(&work.session.id, 40.0)]);
    reviewed(&h, 30.0);

    h.service.cost_watch_tick();

    let bodies = sent.0.lock().unwrap().clone();
    assert_eq!(bodies.len(), 1, "{bodies:?}");
    assert!(bodies[0].contains("作業 / "), "{}", bodies[0]);
    assert!(!bodies[0].contains("独立レビュー"), "{}", bodies[0]);
}

/// #2832: 独立レビューの費用は台帳に出るが、予算の決まりには数えない。
#[tokio::test]
async fn review_costs_do_not_count_toward_the_week_budget() {
    let h = harness();
    let work: SessionResponse = read(start_work(&h, None, "spent").await).await;
    h.emit(vec![finished(&work.session.id, 40.0)]);
    reviewed(&h, 30.0);
    policy(
        &h,
        r#"{"rules":[{"id":"week","project":"p","week_cost_usd":50,"action":"stop"}]}"#,
    );

    let ledger = h
        .service
        .cost_ledger(CostLedgerQuery {
            since: None,
            until: None,
        })
        .unwrap();
    assert_eq!(ledger.total.cost_micro_usd, 70_000_000);

    let _: SessionResponse = read(start_work(&h, None, "w1").await).await;
    assert!(budget_items(&h).await.is_empty());
}

/// 利用者が画面から始める作業は、bot の停止中でも、断ったら判断待ちを出す（#877）。
#[tokio::test]
async fn the_user_is_asked_even_while_the_bot_is_paused() {
    let h = harness();
    over_week_budget(&h).await;
    pause_bot(&h);
    let refused = start_work(&h, None, "k1").await;
    assert_eq!(refused.status(), StatusCode::CONFLICT);
    assert_eq!(budget_items(&h).await.len(), 1);
}

#[tokio::test]
async fn once_lets_exactly_one_start_through() {
    let h = harness();
    over_week_budget(&h).await;
    let _ = error(start_work(&h, None, "w1").await, ApiErrorKind::Conflict).await;
    let ask = budget_items(&h).await.remove(0);
    let _: AttentionItem = read(answer(&h, &ask.id, choose(1), "a1").await).await;

    let before = h.launched().len();
    let _: SessionResponse = read(start_work(&h, None, "w2").await).await;
    assert_eq!(h.launched().len(), before + 1);
    let _ = error(start_work(&h, None, "w3").await, ApiErrorKind::Conflict).await;
    assert_eq!(h.launched().len(), before + 1, "使い切ったら止める");
}

/// 自動で始める Track は、止められても結果を残さずに待ち、「今回だけ」の答えのあと次の回に始める。
#[tokio::test]
async fn an_auto_started_track_waits_and_starts_after_the_answer() {
    let h = harness_built(MemoryStore::default(), None, true, None);
    h.service.poll_works().unwrap();
    let state = h.state().await;
    let first = card_of(&state, 1).track.id;
    let second = card_of(&state, 2).track.id;
    let work: SessionResponse = read(start_work(&h, None, "spent").await).await;
    h.emit(vec![finished(&work.session.id, 60.0)]);
    policy(
        &h,
        r#"{"rules":[{"id":"week","week_cost_usd":50,"action":"stop"}]}"#,
    );

    let after = SetTrackAfterRequest {
        after: vec![first.clone()],
        auto_start: true,
        prompt: None,
        idempotency_key: key("a1"),
    };
    let _: Track = read(h.post(&format!("/v2/tracks/{second}/after"), &after).await).await;
    // 始めるのは、利用者が採用した Track だけ（#845）。
    adopt(&h, &second.0, "adopt-2").await;
    let link = link_request(TrackItem::Pr(item(7)), "l1");
    let _: Track = read(h.post(&format!("/v2/tracks/{first}/links"), &link).await).await;
    let mut merged = work_summary(1, Column::Todo);
    merged.updated_at = Some(at(T0));
    merged.pr = Some(pr(PrState::Merged));
    h.emit(vec![DeckEvent::WorkUpdated(merged)]);

    let calls = h.runtime.calls().len();
    h.service.start_ready_tracks().unwrap();
    h.service.start_ready_tracks().unwrap();
    assert_eq!(h.runtime.calls().len(), calls, "止めたまま");
    let state = h.state().await;
    assert_eq!(card_of(&state, 2).track.auto_start.unwrap().started, None);
    let asks = budget_items(&h).await;
    assert_eq!(asks.len(), 1, "{asks:?}");

    let _: AttentionItem = read(answer(&h, &asks[0].id, choose(1), "q1").await).await;
    h.service.start_ready_tracks().unwrap();
    let started: Vec<_> = h.runtime.calls().split_off(calls);
    assert!(
        matches!(started.as_slice(), [RuntimeCall::Start(_)]),
        "{started:?}"
    );
    let state = h.state().await;
    let result = card_of(&state, 2)
        .track
        .auto_start
        .unwrap()
        .started
        .unwrap();
    assert!(result.session.is_some());
}

#[tokio::test]
async fn skipping_for_a_day_lets_work_start_until_it_runs_out() {
    let h = harness();
    over_week_budget(&h).await;
    let _ = error(start_work(&h, None, "w1").await, ApiErrorKind::Conflict).await;
    let ask = budget_items(&h).await.remove(0);
    let _: AttentionItem = read(answer(&h, &ask.id, choose(2), "a1").await).await;

    let _: SessionResponse = read(start_work(&h, None, "w2").await).await;
    let _: SessionResponse = read(start_work(&h, None, "w3").await).await;

    h.clock
        .0
        .fetch_add(24 * 3_600 + 1, std::sync::atomic::Ordering::SeqCst);
    let _ = error(start_work(&h, None, "w4").await, ApiErrorKind::Conflict).await;
}
