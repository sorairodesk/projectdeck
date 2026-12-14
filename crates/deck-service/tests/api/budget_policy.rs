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
fn busy_five_hours(h: &Harness) {
    let projects = h.home.path().join("claude/projects");
    let folder = projects.join("work");
    std::fs::create_dir_all(&folder).unwrap();
    let lines = [
        usage_line("2026-11-30T13:30:00Z", "m1", 50),
        usage_line("2026-11-30T13:40:00Z", "m2", 50),
        usage_line("2026-12-01T08:50:00Z", "m3", 500),
        usage_line("2026-12-01T09:20:00Z", "m4", 500),
    ];
    std::fs::write(folder.join("s.jsonl"), lines.join("\n") + "\n").unwrap();
    h.service
        .enable_host_monitor(
            HostMonitor::new(Box::new(OnlyDeck), None)
                .with_service_pid(42)
                .with_claude_usage_roots(vec![projects]),
        )
        .unwrap();
}

fn policy(h: &Harness, json: &str) {
    std::fs::write(h.home.path().join("budget-policy.json"), json).unwrap();
}

async fn budget_items(h: &Harness) -> Vec<AttentionItem> {
    h.state()
        .await
        .attention
        .into_iter()
        .filter(|item| item.id.0.starts_with("budget:"))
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
    })
}

fn choose(index: u32) -> AttentionAnswer {
    AttentionAnswer::Choice(ChoiceAnswer {
        indexes: vec![index],
        edits: Default::default(),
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

    // 知らせるだけの判断待ちは、決まりと期間ごとに1つ。
    let items = budget_items(&h).await;
    assert_eq!(items.len(), 1, "{items:?}");
    assert!(items[0].id.0.starts_with("budget:p:five:"));
    assert!(items[0].options.is_empty());
    assert!(
        items[0].ask.contains("opus から sonnet"),
        "{}",
        items[0].ask
    );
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
    let items = budget_items(&h).await;
    assert_eq!(items.len(), 1);
    assert!(items[0].ask.contains("下げずに"), "{}", items[0].ask);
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
    assert!(budget_items(&h).await.is_empty());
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

#[tokio::test]
async fn stop_refuses_new_work_with_one_ask() {
    let h = harness();
    over_week_budget(&h).await;
    let before = h.launched().len();
    let refused = error(start_work(&h, None, "w1").await, ApiErrorKind::Conflict).await;
    assert!(
        refused.message.contains("予算の決まり week"),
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

#[tokio::test]
async fn once_lets_exactly_one_start_through() {
    let h = harness();
    over_week_budget(&h).await;
    let _ = error(start_work(&h, None, "w1").await, ApiErrorKind::Conflict).await;
    let ask = budget_items(&h).await.remove(0);
    let _: AttentionItem = read(answer(&h, &ask.id, choose(1), "a1").await).await;

    let _: SessionResponse = read(start_work(&h, None, "w2").await).await;
    let _ = error(start_work(&h, None, "w3").await, ApiErrorKind::Conflict).await;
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
