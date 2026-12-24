//! おやすみモード（#412）の ON・OFF と終わる時刻。

use crate::common::*;
use crate::gateway::{agent_token, enable_cloud, gateway_tool};

#[tokio::test]
async fn the_overnight_mode_ends_at_its_time_and_is_kept_as_the_last_night() {
    let h = harness();
    let mode: OvernightMode = read(h.get("/v2/overnight").await).await;
    assert_eq!(mode, OvernightMode::default(), "初めは OFF");

    let on = |until: i64| SetOvernightRequest {
        on: true,
        until: Some(at(until)),
    };
    let mode: OvernightMode = read(h.post("/v2/overnight", &on(T0 + 8 * 3600)).await).await;
    let night = OvernightSpan {
        since: at(T0),
        until: at(T0 + 8 * 3600),
    };
    assert_eq!(mode.active, Some(night));
    assert!(h.service.is_overnight());

    // ON の間に送り直すと、始めた時刻はそのままで終わる時刻だけ変わる。
    h.advance(3600);
    let mode: OvernightMode = read(h.post("/v2/overnight", &on(T0 + 9 * 3600)).await).await;
    assert_eq!(mode.active.unwrap().since, at(T0));
    assert_eq!(mode.active.unwrap().until, at(T0 + 9 * 3600));

    // 終わる時刻が来たら、最後に終わった夜になる。
    h.advance(8 * 3600);
    assert!(!h.service.is_overnight());
    let mode: OvernightMode = read(h.get("/v2/overnight").await).await;
    let ended = OvernightSpan {
        since: at(T0),
        until: at(T0 + 9 * 3600),
    };
    assert_eq!(mode.active, None);
    assert_eq!(mode.last, Some(ended));
}

#[tokio::test]
async fn turning_the_overnight_mode_off_ends_the_night_now() {
    let h = harness();
    let on = SetOvernightRequest {
        on: true,
        until: Some(at(T0 + 8 * 3600)),
    };
    read::<OvernightMode>(h.post("/v2/overnight", &on).await).await;
    h.advance(600);
    let off = SetOvernightRequest {
        on: false,
        until: None,
    };
    let mode: OvernightMode = read(h.post("/v2/overnight", &off).await).await;
    assert_eq!(mode.active, None);
    assert_eq!(
        mode.last,
        Some(OvernightSpan {
            since: at(T0),
            until: at(T0 + 600),
        })
    );
    // OFF の間に OFF を送っても、最後の夜は変わらない。
    let again: OvernightMode = read(h.post("/v2/overnight", &off).await).await;
    assert_eq!(again, mode);
}

#[tokio::test]
async fn the_end_of_the_night_must_be_within_a_day() {
    let h = harness();
    for until in [
        None,
        Some(at(T0)),
        Some(at(T0 - 60)),
        Some(at(T0 + MAX_OVERNIGHT_HOURS * 3600 + 1)),
    ] {
        let request = SetOvernightRequest { on: true, until };
        error(
            h.post("/v2/overnight", &request).await,
            ApiErrorKind::Invalid,
        )
        .await;
    }
    let off_with_time = SetOvernightRequest {
        on: false,
        until: Some(at(T0 + 3600)),
    };
    error(
        h.post("/v2/overnight", &off_with_time).await,
        ApiErrorKind::Invalid,
    )
    .await;
    let ok = SetOvernightRequest {
        on: true,
        until: Some(at(T0 + MAX_OVERNIGHT_HOURS * 3600)),
    };
    read::<OvernightMode>(h.post("/v2/overnight", &ok).await).await;
}

#[tokio::test]
async fn the_overnight_mode_is_kept_across_a_restart() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("overnight.json");
    let h = harness();
    h.service.load_overnight(file.clone()).unwrap();
    let on = SetOvernightRequest {
        on: true,
        until: Some(at(T0 + 8 * 3600)),
    };
    let before: OvernightMode = read(h.post("/v2/overnight", &on).await).await;

    let next = harness();
    assert!(!next.service.is_overnight(), "読み込む前は OFF");
    next.service.load_overnight(file.clone()).unwrap();
    assert_eq!(next.service.overnight(), before);

    // 止まっている間に終わる時刻を過ぎていたら、読み直したときに終わった夜になる。
    let later = harness();
    later.advance(9 * 3600);
    later.service.load_overnight(file).unwrap();
    let mode = later.service.overnight();
    assert_eq!(mode.active, None);
    assert_eq!(mode.last, before.active);
}

#[tokio::test]
async fn turning_off_when_it_was_never_on_changes_nothing() {
    let h = harness();
    let off = SetOvernightRequest {
        on: false,
        until: None,
    };
    let mode: OvernightMode = read(h.post("/v2/overnight", &off).await).await;
    assert_eq!(mode, OvernightMode::default());
}

#[tokio::test]
async fn a_broken_overnight_file_stops_the_start_and_a_failed_save_changes_nothing() {
    let dir = tempfile::tempdir().unwrap();
    let broken = dir.path().join("broken.json");
    std::fs::write(&broken, "{").unwrap();
    let h = harness();
    assert!(h.service.load_overnight(broken).is_err());

    // 残す先のフォルダがなければ保存に失敗し、状態は OFF のまま。
    h.service
        .load_overnight(dir.path().join("missing").join("overnight.json"))
        .unwrap();
    let on = SetOvernightRequest {
        on: true,
        until: Some(at(T0 + 3600)),
    };
    error(h.post("/v2/overnight", &on).await, ApiErrorKind::Invalid).await;
    assert!(!h.service.is_overnight());
}

/// ntfy へ送った本文（標準入力）を覚える。`fail` なら送れなかったことにする。
#[derive(Default)]
pub(crate) struct Sent(
    pub(crate) std::sync::Mutex<Vec<String>>,
    pub(crate) std::sync::atomic::AtomicBool,
);

impl CommandRunner for Sent {
    fn run(&self, _: &str, _: &[&str]) -> Result<CommandOutput, SourceError> {
        panic!("ntfy の本文は標準入力で渡す");
    }

    fn run_input(&self, _: &str, _: &[&str], input: &[u8]) -> Result<CommandOutput, SourceError> {
        self.0
            .lock()
            .unwrap()
            .push(String::from_utf8(input.to_vec()).unwrap());
        let failed = self.1.load(std::sync::atomic::Ordering::SeqCst);
        Ok(CommandOutput {
            code: Some(if failed { 7 } else { 0 }),
            ..CommandOutput::default()
        })
    }
}

pub(crate) fn notify(h: &Harness) -> Arc<Sent> {
    use deck_service::{Notifications, NtfySettings};
    let sent = Arc::new(Sent::default());
    h.service
        .enable_notifications(Arc::new(Notifications::in_memory(
            Some(NtfySettings {
                server: "https://ntfy.sh".into(),
                topic: "deck-test".into(),
                token_file: None,
                detail: true,
                click: None,
                delay: Duration::from_secs(10),
            }),
            sent.clone(),
        )))
        .unwrap();
    sent
}

pub(crate) fn night_until(h: &Harness, until: i64) {
    let on = SetOvernightRequest {
        on: true,
        until: Some(at(until)),
    };
    h.service.set_overnight(on).unwrap();
}

fn opened(id: &str, kind: AttentionKind, created: i64) -> DeckEvent {
    let mut item = attention(id, kind);
    item.created_at = at(created);
    DeckEvent::AttentionOpened(item)
}

fn closed(id: &str, resolved: i64, resolution: Option<AttentionResolution>) -> DeckEvent {
    DeckEvent::AttentionResolved(AttentionResolved {
        id: AttentionId(id.into()),
        status: AttentionStatus::Dismissed,
        answer: None,
        resolved_at: at(resolved),
        resolution,
    })
}

#[tokio::test]
async fn the_morning_summary_lists_what_happened_during_the_last_night() {
    let h = harness();
    error(h.get("/v2/overnight/summary").await, ApiErrorKind::NotFound).await;

    night_until(&h, T0 + 8 * 3600);
    let hour = 3600;
    h.emit(vec![
        // 夜より前に開いたものは入れない。
        opened("before", AttentionKind::Decision, T0 - 60),
        // 夜に開いて、今も待っているもの。
        opened("waiting", AttentionKind::Decision, T0 + hour),
        // 夜に答えがないまま期限で断った権限の確認。
        opened("declined", AttentionKind::Permission, T0 + hour),
        closed(
            "declined",
            T0 + hour + 600,
            Some(AttentionResolution::Expired),
        ),
        // 利用者が閉じた権限の確認は入れない。
        opened("answered", AttentionKind::Permission, T0 + hour),
        closed("answered", T0 + hour + 60, None),
        // 夜に期限が来て、決めておいた扱いで Deck が閉じた判断待ち。
        opened("timed_out", AttentionKind::Decision, T0 + hour),
        closed(
            "timed_out",
            T0 + 2 * hour,
            Some(AttentionResolution::Expired),
        ),
        // 夜に開いても、夜が終わってから期限で閉じたものは入れない。
        opened("late", AttentionKind::Permission, T0 + 7 * hour),
        closed("late", T0 + 9 * hour, Some(AttentionResolution::Expired)),
        // 止まりとぶつかりの知らせは、開いていても閉じていても知らせに分ける。
        opened("stall:pr:deck:5", AttentionKind::Blocked, T0 + 2 * hour),
        opened("overlap:deck:6", AttentionKind::Blocked, T0 + 3 * hour),
        closed("overlap:deck:6", T0 + 4 * hour, None),
        // 夜が終わってから開いたものは入れない。
        opened("after", AttentionKind::Decision, T0 + 9 * hour),
    ]);
    h.advance(10 * hour);

    let summary: OvernightSummary = read(h.get("/v2/overnight/summary").await).await;
    let ids = |items: &[AttentionItem]| items.iter().map(|a| a.id.0.clone()).collect::<Vec<_>>();
    assert_eq!(
        summary.night,
        OvernightSpan {
            since: at(T0),
            until: at(T0 + 8 * hour),
        }
    );
    assert_eq!(ids(&summary.waiting), ["waiting"]);
    assert_eq!(ids(&summary.declined), ["declined"]);
    assert_eq!(ids(&summary.timed_out), ["timed_out"]);
    assert_eq!(ids(&summary.notices), ["stall:pr:deck:5", "overlap:deck:6"]);
    assert!(summary.waiting[0].display.is_some(), "画面に出す形に整える");
}

/// 夜より前に開いた、期限で進める質問は、期限が夜の終わりより前に来て待たせたものだけを入れる（#829・#920）。
#[tokio::test]
async fn the_morning_summary_leaves_out_proceeds_not_due_before_the_night_ends() {
    let h = harness();
    let hour = 3600;
    let asked = |id: &str, deadline: i64| {
        let mut item = attention(id, AttentionKind::Decision);
        item.created_at = at(T0 - 60);
        item.on_timeout = TimeoutDefault::Proceed;
        item.deadline = Some(at(deadline));
        DeckEvent::AttentionOpened(item)
    };
    h.emit(vec![
        asked("due", T0 + 8 * hour - 1),
        asked("at_the_end", T0 + 8 * hour),
        asked("later", T0 + 9 * hour),
    ]);
    night_until(&h, T0 + 8 * hour);
    h.advance(8 * hour);
    let summary: OvernightSummary = read(h.get("/v2/overnight/summary").await).await;
    let ids: Vec<_> = summary.waiting.iter().map(|a| a.id.0.as_str()).collect();
    assert_eq!(ids, ["due"]);
}

#[tokio::test]
async fn the_morning_summary_is_pushed_once_when_the_night_ends() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("overnight.json");
    let h = harness();
    h.service.load_overnight(file.clone()).unwrap();
    let sent = notify(&h);

    night_until(&h, T0 + 3600);
    h.emit(vec![opened("waiting", AttentionKind::Decision, T0 + 60)]);
    h.service.overnight_tick();
    assert!(sent.0.lock().unwrap().is_empty(), "夜の間は送らない");

    h.advance(3600);
    h.service.overnight_tick();
    h.service.overnight_tick();
    let bodies = sent.0.lock().unwrap().clone();
    assert_eq!(bodies.len(), 1, "{bodies:?}");
    assert!(
        bodies[0].contains("おやすみモードのまとめ"),
        "{}",
        bodies[0]
    );
    assert!(bodies[0].contains("答えを待つ判断 1 件"), "{}", bodies[0]);
    assert!(
        !bodies[0].contains("どうする"),
        "中身は送らない: {}",
        bodies[0]
    );

    // 入れ替えたあとも、同じ夜を二度送らない。
    let next = harness();
    next.advance(3600);
    next.service.load_overnight(file).unwrap();
    let again = notify(&next);
    next.service.overnight_tick();
    assert!(again.0.lock().unwrap().is_empty());
}

#[tokio::test]
async fn an_old_night_found_late_is_not_pushed() {
    let h = harness();
    let sent = notify(&h);
    night_until(&h, T0 + 3600);
    h.advance(3600 + 13 * 3600);
    h.service.overnight_tick();
    assert!(sent.0.lock().unwrap().is_empty());
    // まとめは画面でいつでも読める。
    read::<OvernightSummary>(h.get("/v2/overnight/summary").await).await;
}

#[tokio::test]
async fn a_failed_summary_push_is_tried_again_a_few_times() {
    let h = harness();
    let sent = notify(&h);
    sent.1.store(true, std::sync::atomic::Ordering::SeqCst);
    night_until(&h, T0 + 3600);
    h.advance(3600);
    h.service.overnight_tick();
    h.service.overnight_tick();
    assert_eq!(sent.0.lock().unwrap().len(), 2, "送れなければ送り直す");
    // 送れたら、そこで済ませる。
    sent.1.store(false, std::sync::atomic::Ordering::SeqCst);
    h.service.overnight_tick();
    h.service.overnight_tick();
    assert_eq!(sent.0.lock().unwrap().len(), 3);

    // ずっと送れなければ、5回で諦める。
    let h = harness();
    let sent = notify(&h);
    sent.1.store(true, std::sync::atomic::Ordering::SeqCst);
    night_until(&h, T0 + 3600);
    h.advance(3600);
    for _ in 0..8 {
        h.service.overnight_tick();
    }
    assert_eq!(sent.0.lock().unwrap().len(), 5);
}

#[tokio::test]
async fn with_notifications_off_the_night_is_marked_done_without_a_push() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("overnight.json");
    let h = harness();
    h.service.load_overnight(file.clone()).unwrap();
    night_until(&h, T0 + 3600);
    h.advance(3600);
    h.service.overnight_tick();

    // 通知を入れて起動し直しても、済ませた夜は送らない。
    let next = harness();
    next.advance(3600);
    next.service.load_overnight(file).unwrap();
    let sent = notify(&next);
    next.service.overnight_tick();
    assert!(sent.0.lock().unwrap().is_empty());
}

#[tokio::test]
async fn a_file_written_before_the_summary_existed_still_loads() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("overnight.json");
    let old = OvernightMode {
        active: None,
        last: Some(OvernightSpan {
            since: at(T0 - 8 * 3600),
            until: at(T0 - 60),
        }),
    };
    std::fs::write(&file, serde_json::to_string(&old).unwrap()).unwrap();
    let h = harness();
    h.service.load_overnight(file).unwrap();
    assert_eq!(h.service.overnight(), old);
    // まだまとめを送っていない夜として扱う。
    let sent = notify(&h);
    h.service.overnight_tick();
    assert_eq!(sent.0.lock().unwrap().len(), 1);
}

fn cli_permission(session: &SessionId, request: &str, risk: RiskTier) -> AttentionItem {
    let mut item = permission(request, &session.0);
    item.id = AttentionId(format!("permission:{}:{request}", session.0));
    item.risk = Some(risk);
    item
}

#[tokio::test]
async fn at_night_reversible_permissions_are_allowed_once_and_listed_in_the_morning() {
    let h = harness();
    let work = h.start(SessionRole::Work, "k").await.session.id;
    // 夜の前は答えない。
    h.emit(vec![DeckEvent::AttentionOpened(cli_permission(
        &work,
        "day",
        RiskTier::Read,
    ))]);
    h.advance(1);
    assert!(
        !h.runtime
            .calls()
            .iter()
            .any(|c| matches!(c, RuntimeCall::AnswerPermission { .. })),
        "夜の前は答えない"
    );

    night_until(&h, T0 + 8 * 3600);
    h.emit(vec![
        DeckEvent::AttentionOpened(cli_permission(&work, "read", RiskTier::ReversibleWrite)),
        DeckEvent::AttentionOpened(cli_permission(&work, "push", RiskTier::Irreversible)),
    ]);
    h.advance(60);
    let allowed = |request: &str| {
        h.runtime.calls().contains(&RuntimeCall::AnswerPermission {
            session: work.clone(),
            request_id: request.into(),
            decision: PermissionDecision::Allow {
                remember: false,
                updated_input: None,
            },
        })
    };
    assert!(allowed("day"), "夜になれば、前から開いているものにも答える");
    assert!(allowed("read"));
    assert!(!allowed("push"), "元に戻せない操作は許可しない");

    // 偽の実行環境は `a-…` の判断待ちしか閉じないので、deck-agent の代わりに閉じる出来事を出す。
    let closed_by_agent = |request: &str| {
        DeckEvent::AttentionResolved(AttentionResolved {
            id: AttentionId(format!("permission:{}:{request}", work.0)),
            status: AttentionStatus::Answered,
            answer: None,
            resolved_at: at(T0 + 61),
            resolution: None,
        })
    };
    h.emit(vec![closed_by_agent("day"), closed_by_agent("read")]);
    h.advance(60);
    let answers = h
        .runtime
        .calls()
        .iter()
        .filter(|c| matches!(c, RuntimeCall::AnswerPermission { .. }))
        .count();
    assert_eq!(answers, 2, "同じ判断待ちに二度は答えない");
    let off = SetOvernightRequest {
        on: false,
        until: None,
    };
    h.service.set_overnight(off).unwrap();
    let summary: OvernightSummary = read(h.get("/v2/overnight/summary").await).await;
    let mut decided: Vec<_> = summary.decided.iter().map(|a| a.id.0.clone()).collect();
    decided.sort();
    assert_eq!(
        decided,
        [
            format!("permission:{}:day", work.0),
            format!("permission:{}:read", work.0)
        ]
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn at_night_only_the_gateway_connect_ask_is_pushed() {
    use deck_service::{Notifications, NtfySettings, spawn_push};

    let h = harness();
    let sent = Arc::new(Sent::default());
    let notifications = Notifications::in_memory(
        Some(NtfySettings {
            server: "https://ntfy.sh".into(),
            topic: "deck-test".into(),
            token_file: None,
            detail: false,
            click: None,
            delay: Duration::from_millis(200),
        }),
        sent.clone(),
    );
    let push = spawn_push(h.service.clone(), Arc::new(notifications));
    tokio::time::sleep(Duration::from_millis(100)).await;
    night_until(&h, T0 + 3600);
    h.emit(vec![
        DeckEvent::AttentionOpened(attention("decision", AttentionKind::Decision)),
        DeckEvent::AttentionOpened(attention("gateway-connect:abc", AttentionKind::Permission)),
    ]);
    tokio::time::sleep(Duration::from_millis(700)).await;
    push.abort();
    assert_eq!(sent.0.lock().unwrap().len(), 1, "窓口の接続の許可だけ");
}

#[tokio::test]
async fn at_night_a_session_stopped_by_a_restart_is_resumed_and_told_why() {
    let dir = tempfile::tempdir().unwrap();
    let mut store = MemoryStore::default();
    let mut owned = session("asked", SessionState::WaitingPermission);
    owned.ownership = Ownership::Owned(OwnedProcess { pid: 0 });
    owned.role = Some(SessionRole::Work);
    owned.cwd = Some(dir.path().display().to_string());
    store
        .commit(
            at(T0),
            vec![
                DeckEvent::SessionUpdated(owned),
                DeckEvent::AttentionOpened(permission("p1", "asked")),
            ],
        )
        .unwrap();
    let h = harness_with(store);
    night_until(&h, T0 + 8 * 3600);
    h.advance(60);

    let asked = SessionId("asked".into());
    let sent = h.sent_to(&asked);
    assert_eq!(sent.len(), 1, "{sent:?}");
    assert!(sent[0].contains("おやすみモード"), "{}", sent[0]);
    assert!(!sent[0].contains("利用者が再開を選んだ"), "{}", sent[0]);
    assert!(h.state().await.attention.is_empty());
}

#[tokio::test]
async fn an_answer_that_fails_is_not_tried_again_the_same_night() {
    let h = harness();
    let first = h.start(SessionRole::Work, "k").await.session.id;
    // まだいないセッションへの権限の確認。答えは届かない。
    let later = SessionId(first.0.replace("-1", "-2"));
    assert_ne!(later, first);
    night_until(&h, T0 + 8 * 3600);
    h.emit(vec![DeckEvent::AttentionOpened(cli_permission(
        &later,
        "read",
        RiskTier::Read,
    ))]);
    h.advance(60);
    // セッションが来ても、同じ夜には答え直さない（見回りのたびに答え直し続けないように）。
    let started = h.start(SessionRole::Work, "k2").await.session.id;
    assert_eq!(started, later);
    h.advance(60);
    h.advance(60);
    assert!(
        !h.runtime
            .calls()
            .iter()
            .any(|c| matches!(c, RuntimeCall::AnswerPermission { .. })),
        "答えられなかったものに答え直さない"
    );
    let off = SetOvernightRequest {
        on: false,
        until: None,
    };
    h.service.set_overnight(off).unwrap();
    let summary: OvernightSummary = read(h.get("/v2/overnight/summary").await).await;
    assert!(summary.decided.is_empty(), "{:?}", summary.decided);
    assert_eq!(summary.waiting.len(), 1, "答えを待つものに残る");
}

#[tokio::test]
async fn an_answer_whose_close_is_late_is_listed_by_how_it_closed() {
    let h = harness();
    let work = h.start(SessionRole::Work, "k").await.session.id;
    night_until(&h, T0 + 8 * 3600);
    h.emit(vec![
        DeckEvent::AttentionOpened(cli_permission(&work, "open", RiskTier::Read)),
        DeckEvent::AttentionOpened(cli_permission(&work, "late", RiskTier::Read)),
    ]);
    h.advance(60);
    h.advance(1);
    let off = SetOvernightRequest {
        on: false,
        until: None,
    };
    h.service.set_overnight(off).unwrap();
    // 閉じる出来事が届かないまま朝になり、利用者が1時間後に答えた。
    h.emit(vec![DeckEvent::AttentionResolved(AttentionResolved {
        id: AttentionId(format!("permission:{}:late", work.0)),
        status: AttentionStatus::Answered,
        answer: None,
        resolved_at: at(T0 + 61 + 3600),
        resolution: None,
    })]);
    let summary: OvernightSummary = read(h.get("/v2/overnight/summary").await).await;
    let ids = |list: &[AttentionItem]| list.iter().map(|a| a.id.0.clone()).collect::<Vec<_>>();
    assert_eq!(
        ids(&summary.decided),
        [format!("permission:{}:open", work.0)],
        "答えて閉じる前のものは、Deck が決めたものに載せる。朝に利用者が答えたものは載せない"
    );
    assert!(summary.waiting.is_empty(), "{:?}", ids(&summary.waiting));
}

#[tokio::test]
async fn a_restart_that_cannot_resume_is_decided_once_and_the_new_ask_waits() {
    let dir = tempfile::tempdir().unwrap();
    let mut store = MemoryStore::default();
    let mut owned = session("asked", SessionState::WaitingPermission);
    owned.ownership = Ownership::Owned(OwnedProcess { pid: 0 });
    owned.role = Some(SessionRole::Work);
    owned.cwd = Some(dir.path().display().to_string());
    store
        .commit(
            at(T0),
            vec![
                DeckEvent::SessionUpdated(owned),
                DeckEvent::AttentionOpened(permission("p1", "asked")),
            ],
        )
        .unwrap();
    let h = harness_with(store);
    h.runtime.0.lock().unwrap().fake.fail_start = true;
    night_until(&h, T0 + 8 * 3600);
    h.advance(60);
    h.runtime.0.lock().unwrap().fake.fail_start = false;
    h.advance(60);
    h.advance(60);

    let asked = SessionId("asked".into());
    assert!(h.sent_to(&asked).is_empty(), "出し直した問いには答えない");
    let off = SetOvernightRequest {
        on: false,
        until: None,
    };
    h.service.set_overnight(off).unwrap();
    let summary: OvernightSummary = read(h.get("/v2/overnight/summary").await).await;
    assert_eq!(summary.decided.len(), 1, "{:?}", summary.decided);
    assert_eq!(summary.waiting.len(), 1, "{:?}", summary.waiting);
    assert_eq!(
        summary.waiting[0].replaces.as_ref(),
        Some(&summary.decided[0].id)
    );
}

/// 夜の見回りの途中で状態が変わったら、変わったあとの状態で決め直す（#829）。1件目に答えたことで送り先が
/// 作業のセッションでなくなったら、同じ見回りの中でも、そこへ送る承認には答えない。
#[tokio::test]
async fn at_night_each_answer_looks_again_just_before_it_is_given() {
    for changes in [false, true] {
        let h = harness();
        let create = CreateCoordinatorRequest {
            project: ProjectId("p".into()),
        };
        let _: Coordinator = read(h.post("/v2/coordinators", &create).await).await;
        let track = card_of(&h.state().await, 1).track.id;
        adopt(&h, &track.0, "adopt").await;
        let start = StartSessionRequest {
            target: BindingTarget::Track(track),
            ..start_request(SessionRole::Work, "k")
        };
        let started: SessionResponse = read(h.post("/v2/sessions", &start).await).await;
        let work = started.session;
        if changes {
            let mut chat = work.clone();
            chat.role = Some(SessionRole::Chat);
            let mut runtime = h.runtime.0.lock().unwrap();
            runtime.on_permission = vec![DeckEvent::SessionUpdated(chat)];
        }
        let mut send = permission("send", "");
        send.id = AttentionId("dot-write:1".into());
        send.session = None;
        let write = send.permission.as_mut().unwrap();
        write.request_id = "project-p".into();
        write.input_preview = serde_json::json!({
            "op": "send_message", "session": work.id, "text": "続けて",
        })
        .to_string();
        send.created_at = at(T0 + 1);
        h.emit(vec![
            DeckEvent::AttentionOpened(cli_permission(&work.id, "read", RiskTier::Read)),
            DeckEvent::AttentionOpened(send.clone()),
        ]);
        night_until(&h, T0 + 8 * 3600);
        h.advance(20);
        let answered = h
            .runtime
            .calls()
            .iter()
            .any(|c| matches!(c, RuntimeCall::AnswerPermission { .. }));
        assert!(answered, "1件目には答える");
        let waits = h.state().await.attention.iter().any(|a| a.id == send.id);
        assert_eq!(waits, changes, "送り先が変わった: {changes}");
    }
}

/// 採用を取り消した作業には、夜に Deck が続きを頼まない（#852）。送り先のセッションは、採用していた間に
/// 始めたもの。結んだ先の Track か作業が今も採用の列にあるかを、答える直前の状態で見る。どの作業かを
/// 決められない企画だけの結びつきと、1つでも採用していない結びつきがあるものも、利用者を待つ。
#[tokio::test]
async fn at_night_messages_go_only_to_sessions_whose_work_is_still_adopted() {
    /// 夜になる前に、利用者が Track をどうしたか。
    enum Then {
        Kept,
        BackToIdea,
        Archived,
    }
    // 始めるときの結び先（最初の1つ）、あとから足す結びつき、Track をどうしたか、夜に答えるか。
    let project = || BindingTarget::Project(ProjectId("p".into()));
    let work = || BindingTarget::Work(work_ref(1));
    let track = |id: &TrackId| BindingTarget::Track(id.clone());
    type Targets<'a> = &'a dyn Fn(&TrackId) -> Vec<BindingTarget>;
    let cases: [(&str, Targets, Then, bool); 9] = [
        ("採用した Track", &|t| vec![track(t)], Then::Kept, true),
        ("採用した作業", &|_| vec![work()], Then::Kept, true),
        (
            "作業と Track の両方（bot が始めるときの形）",
            &|t| vec![work(), track(t)],
            Then::Kept,
            true,
        ),
        (
            "Idea に戻した Track",
            &|t| vec![track(t)],
            Then::BackToIdea,
            false,
        ),
        (
            "Idea に戻した作業",
            &|_| vec![work()],
            Then::BackToIdea,
            false,
        ),
        ("しまった Track", &|t| vec![track(t)], Then::Archived, false),
        (
            "しまった Track の作業",
            &|_| vec![work()],
            Then::Archived,
            false,
        ),
        ("企画だけ", &|_| vec![project()], Then::Kept, false),
        (
            "採用した Track と、企画だけ",
            &|t| vec![track(t), project()],
            Then::Kept,
            false,
        ),
    ];
    for (name, targets, then, decides) in cases {
        // 作業に結んで始められるよう、作業のフォルダがある Deck にする。
        let h = harness_built(MemoryStore::default(), None, true, None);
        h.service.poll_works().unwrap();
        let create = CreateCoordinatorRequest {
            project: ProjectId("p".into()),
        };
        let _: Coordinator = read(h.post("/v2/coordinators", &create).await).await;
        let mcp = mcp_router(h.service.clone());
        set_mode(&h, DotWriteKind::SendMessage, ApprovalMode::Manual, "m").await;
        let id = card_of(&h.state().await, 1).track.id;
        adopt(&h, &id.0, "adopt").await;
        let mut targets = targets(&id).into_iter();
        let start = StartSessionRequest {
            target: targets.next().unwrap(),
            ..start_request(SessionRole::Work, "start")
        };
        let started: SessionResponse = read(h.post("/v2/sessions", &start).await).await;
        let session = started.session.id;
        for (n, target) in targets.enumerate() {
            let request = BindingRequest {
                binding: WorkBinding {
                    target,
                    session: session.clone(),
                },
                idempotency_key: key(&format!("bind-{n}")),
            };
            let _: WorkBinding = read(h.post("/v2/bindings", &request).await).await;
        }
        let send = serde_json::json!({ "session": session, "text": "続けて" });
        let (is_error, text) = tool(&mcp, "project-p", "send_to_session", send).await;
        assert!(!is_error, "{name}: {text}");
        let reply: serde_json::Value = serde_json::from_str(&text).unwrap();
        assert_eq!(reply["status"], "awaiting_approval", "{name}: {reply}");
        let ask = AttentionId(reply["attention"].as_str().unwrap().into());
        match then {
            Then::Kept => {}
            Then::BackToIdea => {
                let back = UpdateTrackRequest {
                    column: Some(Column::Idea),
                    ..track_change("back")
                };
                let _: Track = read(h.post(&format!("/v2/tracks/{}", id.0), &back).await).await;
            }
            Then::Archived => {
                let mut gone = card_of(&h.state().await, 1).track;
                gone.archived_at = Some(at(T0 + 1));
                h.emit(vec![DeckEvent::TrackUpdated(gone)]);
            }
        }

        night_until(&h, T0 + 8 * 3600);
        h.advance(20);
        let reached = |h: &Harness| h.sent_to(&session).iter().any(|t| t.contains("続けて"));
        let waits = h.state().await.attention.iter().any(|a| a.id == ask);
        assert_eq!(reached(&h), decides, "{name}: 届いたか");
        assert_eq!(waits, !decides, "{name}: 判断待ちが残るか");
        if decides {
            continue;
        }
        // 窓口からも答えられない。利用者本人の答えには、この確かめを足さない。
        let _dir = enable_cloud(&h);
        let app = cloud_router(h.service.clone());
        let duet = agent_token(&h, "duet").await;
        let read_ask = serde_json::json!({ "attention": ask });
        let (is_error, seen) = gateway_tool(&app, &duet, "read_attention", read_ask).await;
        assert!(!is_error, "{name}: {seen}");
        assert_eq!(seen["can_answer"], false, "{name}: {seen}");
        let allowed = serde_json::json!({
            "attention": ask, "version": seen["version"], "action": "allow",
            "approval": "Duet のチャット 2026-12-24 20:30 JST、利用者が許可した",
        });
        let (is_error, refused) = gateway_tool(&app, &duet, "answer_attention", allowed).await;
        assert!(is_error, "{name}: {refused}");
        assert!(!reached(&h), "{name}: 窓口から届いた");
        let answered = answer(&h, &ask, allow(), "mine").await;
        assert_eq!(answered.status(), StatusCode::OK, "{name}");
        assert!(reached(&h), "{name}: 利用者の答えでは届く");
    }
}
