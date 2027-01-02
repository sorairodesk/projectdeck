//! 利用枠が切れて止まった作業を、次のアカウントの新しい会話で続ける（#683 の2段目）。

use std::sync::Arc;

use crate::common::*;
use crate::limit_resume::{asked, move_to, show_pr, start_issue, states, two_issues};
use crate::send_queue::marks::put;
use deck_agent::{
    ClaudeAccount, LimitSeen, LimitSignal, LoginCheck, LoginState, PauseView, RateLimit,
    RateLimitKind, RateLimitSource, StartedBy,
};
use deck_service::ClaudeAccounts;
use deck_store::{BotControlStore, MessageQueue, SendQueueStore};

/// 名前のあるアカウントは、フォルダがあってログイン済み（`team` だけは、答えを決められる）。
pub(crate) struct Login(pub(crate) LoginState);

impl LoginCheck for Login {
    fn check(&self, _: Option<&RemoteHost>, account: &ClaudeAccount) -> LoginState {
        match account.name.as_str() {
            "team" => LoginState::Ready,
            _ => self.0.clone(),
        }
    }
}

pub(crate) const HERE: &str = "server";
pub(crate) const FULL: &str = "You've hit your session limit · resets 3:45pm";
pub(crate) const TEAM_FIRST: &str = r#"["team", "default"]"#;

pub(crate) fn enable(h: &Harness, order: &str, others: LoginState) {
    let text = format!(
        r#"{{"accounts": {{"team": {{"config_dir": "~/.claude-team"}},
                          "personal": {{"config_dir": "~/.claude-personal"}}}},
            "order": {order}}}"#
    );
    let accounts = ClaudeAccounts::read(&text, &[HERE], &["p"]).unwrap();
    h.service
        .enable_claude_accounts(accounts, Arc::new(Login(others)))
        .unwrap();
}

/// 企画の dot と、順番（`order`）と、Todo の Track（#1・#2）がある Harness。
pub(crate) async fn deck_with(
    order: &str,
    slots: u32,
    dots: Option<std::path::PathBuf>,
) -> (Harness, Router) {
    deck_over(MemoryStore::default(), order, slots, dots).await
}

/// [`deck_with`] を、`store` の上で。
pub(crate) async fn deck_over(
    store: MemoryStore,
    order: &str,
    slots: u32,
    dots: Option<std::path::PathBuf>,
) -> (Harness, Router) {
    let devices = Devices::in_memory(Vec::new())
        .serving(HostId(HERE.into()), Vec::new())
        .limiting([(HostId(HERE.into()), slots)].into());
    let h = harness_full(store, dots, true, None, devices);
    h.service.poll_works().unwrap();
    let create = CreateCoordinatorRequest {
        project: ProjectId("p".into()),
    };
    let _: Coordinator = read(h.post("/v2/coordinators", &create).await).await;
    set_mode(&h, DotWriteKind::StartSession, ApprovalMode::Auto, "auto").await;
    for issue in [1, 2] {
        let id = track_id(&h, issue).await;
        adopt(&h, &id, &format!("adopt-{issue}")).await;
    }
    enable(&h, order, LoginState::Ready);
    let app = mcp_router(h.service.clone());
    (h, app)
}

pub(crate) async fn deck(order: &str) -> (Harness, Router) {
    deck_with(order, 4, None).await
}

pub(crate) async fn track_id(h: &Harness, issue: u32) -> String {
    card_of(&h.state().await, issue).track.id.0
}

/// dot が、Issue の作業を `model` で始める。
pub(crate) async fn ask_start(
    h: &Harness,
    app: &Router,
    issue: u32,
    model: &str,
) -> serde_json::Value {
    let arguments = serde_json::json!({
        "track": track_id(h, issue).await,
        "prompt": format!("#{issue} を実装する"),
        "model": model,
    });
    let (is_error, text) = tool(app, "project-p", "start_track_session", arguments).await;
    assert!(!is_error, "{text}");
    serde_json::from_str(&text).unwrap()
}

/// dot が始めて、動き出した作業。会話には最初の指示が残る。
pub(crate) async fn started(h: &Harness, app: &Router, issue: u32, model: &str) -> SessionId {
    let done = ask_start(h, app, issue, model).await;
    assert_eq!(done["status"], "done", "{done}");
    let id = SessionId(done["session"].as_str().unwrap().into());
    let first = last_start(h).prompt.unwrap();
    h.emit(vec![
        in_state(&id, SessionState::Working),
        // 偽の実行環境が送った発言に付ける番号（1から）と重ならないようにする。
        said(&id, 50, MessageRole::User, &first),
    ]);
    id
}

pub(crate) fn starts(h: &Harness) -> Vec<LaunchSpec> {
    let works = |spec: &LaunchSpec| spec.role == SessionRole::Work;
    h.launched().into_iter().filter(works).collect()
}

pub(crate) fn last_start(h: &Harness) -> LaunchSpec {
    starts(h).pop().expect("起動していない")
}

fn account_of(spec: &LaunchSpec) -> &str {
    let name = |account: &ClaudeAccount| account.name.clone();
    match spec.claude_account.as_ref().map(name).as_deref() {
        Some("team") => "team",
        Some("personal") => "personal",
        Some(_) => "ほか",
        None => "default",
    }
}

pub(crate) fn last_session(h: &Harness) -> SessionId {
    last_start(h).session_id.expect("bot の起動は ID を決める")
}

pub(crate) fn in_state(id: &SessionId, state: SessionState) -> DeckEvent {
    let mut moved = session(&id.0, state);
    moved.role = Some(SessionRole::Work);
    moved.ownership = Ownership::Owned(OwnedProcess { pid: 1 });
    moved.host = HostId(HERE.into());
    DeckEvent::SessionUpdated(moved)
}

pub(crate) fn said(id: &SessionId, seq: u32, role: MessageRole, text: &str) -> DeckEvent {
    DeckEvent::MessageAppended(ConversationMessage {
        role,
        ..message(&id.0, seq, vec![text_block(text)])
    })
}

pub(crate) fn finished(id: &SessionId, turn: &str, is_error: bool) -> DeckEvent {
    DeckEvent::TurnFinished(TurnFinished {
        session: id.clone(),
        turn_id: Some(TurnId(turn.into())),
        is_error,
        stop_reason: is_error.then(|| "stop_sequence".into()),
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

pub(crate) fn limit(h: &Harness, kind: RateLimitKind, secs: i64) -> RateLimit {
    RateLimit {
        kind,
        until: Timestamp::from_unix_secs(h.clock.now().unix_secs() + secs),
        source: RateLimitSource::Event,
        overage: false,
    }
}

/// `id` のターンに届いた利用枠の知らせ。
pub(crate) fn signal(h: &Harness, id: &SessionId, turn: &str, signal: LimitSignal) {
    let seen = LimitSeen {
        session: id.clone(),
        host: HostId(HERE.into()),
        model: Some("claude-opus-x".into()),
        turn: Some(TurnId(turn.into())),
        signal,
    };
    h.runtime.0.lock().unwrap().fake.pending_limits.push(seen);
}

/// `id` のターンが、1時間後に戻る利用枠切れで失敗する。
pub(crate) fn stop_by_limit(h: &Harness, id: &SessionId, turn: &str) {
    let limit = limit(h, RateLimitKind::Session, 3_600);
    signal(h, id, turn, LimitSignal::Hit(limit));
    fail(h, id, turn);
}

pub(crate) fn fail(h: &Harness, id: &SessionId, turn: &str) {
    h.emit(vec![
        finished(id, turn, true),
        in_state(id, SessionState::Idle),
    ]);
}

/// 定期の見回り。回るかを見るために、続けて2回。
pub(crate) fn look(h: &Harness) {
    for _ in 0..2 {
        h.service.start_ready_tracks().unwrap();
        h.service.pump_runtime();
    }
}

fn closes(h: &Harness) -> Vec<SessionId> {
    let calls = h.runtime.calls().into_iter();
    calls
        .filter_map(|call| match call {
            RuntimeCall::Close(id) => Some(id),
            _ => None,
        })
        .collect()
}

/// dot に送った知らせのうち、`text` を含むもの。
pub(crate) fn told(h: &Harness, text: &str) -> usize {
    let dots = |spec: &LaunchSpec| spec.role == SessionRole::Coordinator;
    let first = h
        .launched()
        .into_iter()
        .filter(dots)
        .filter_map(|spec| spec.prompt);
    let sent = h.sent().into_iter().map(|(_, text)| text);
    first.chain(sent).filter(|sent| sent.contains(text)).count()
}

/// dot への知らせのうち、送れずに順番待ちに残っていて `text` を含むものの件数。
pub(crate) async fn kept_for_dot(h: &Harness, text: &str) -> usize {
    let list = crate::waiting::dot_queue(h).await;
    let messages = list.messages.iter();
    messages.filter(|m| m.text.contains(text)).count()
}

pub(crate) async fn badge(h: &Harness, issue: u32) -> Option<String> {
    let order = card_of(&h.state().await, issue).display.order;
    order.and_then(|order| order.badge).map(|badge| badge.label)
}

pub(crate) async fn state_of(h: &Harness, id: &SessionId) -> SessionState {
    let sessions = h.state().await.sessions;
    sessions.into_iter().find(|s| &s.id == id).unwrap().state
}

/// 枠切れで止まった作業は、次のアカウントの新しい会話で1回だけ続ける。前の会話は閉じ、dot には失敗として
/// 知らせない。続きの会話がまた枠切れで止まったら、もう回さず、枠が戻るのを待つ。枠が戻れば、先頭で始まる。
#[tokio::test]
async fn work_stopped_by_a_limit_continues_once_on_the_next_account() {
    let (h, app) = deck(r#"["team", "default", "personal"]"#).await;
    let first = started(&h, &app, 1, "opus").await;
    assert_eq!(account_of(&last_start(&h)), "team");
    h.emit(vec![
        said(&first, 55, MessageRole::Assistant, "解析まで書きました"),
        said(&first, 56, MessageRole::User, "CI も直してください"),
        said(&first, 57, MessageRole::Assistant, FULL),
    ]);

    stop_by_limit(&h, &first, "t1");
    assert_eq!(told(&h, "失敗しました"), 0);
    look(&h);
    assert_eq!(starts(&h).len(), 2, "1回だけ始める");
    let spec = last_start(&h);
    assert_eq!(account_of(&spec), "default");
    assert_eq!(spec.model.as_deref(), Some("opus"), "頼まれたモデルのまま");
    assert_eq!(spec.started_by, StartedBy::Bot);
    let prompt = spec.prompt.as_deref().unwrap();
    for part in [
        "利用枠が切れて途中で止まりました",
        "git status",
        "Issue o/r#1",
        "［前の会話が受けた最初の指示］\n#1 を実装する",
        "CI も直してください",
        "解析まで書きました",
    ] {
        assert!(prompt.contains(part), "{part} がない: {prompt}");
    }
    assert!(!prompt.contains(FULL), "{prompt}");
    assert_eq!(
        prompt.matches("［Deck での進め方］").count(),
        1,
        "進め方は1回だけ: {prompt}"
    );
    assert_eq!(closes(&h), std::slice::from_ref(&first), "前の会話は閉じる");
    assert_eq!(state_of(&h, &first).await, SessionState::Done);
    let second = last_session(&h);
    let card = card_of(&h.state().await, 1);
    assert!(card.sessions.iter().any(|s| s.session == second));

    // 続きの会話の枠も切れた。3つ目のアカウントが空いていても、もう回さない。
    h.emit(vec![in_state(&second, SessionState::Working)]);
    stop_by_limit(&h, &second, "t2");
    look(&h);
    assert_eq!(starts(&h).len(), 2);
    assert_eq!(told(&h, "失敗しました"), 0, "待って続ける");

    // 枠が戻れば、次に始める作業は先頭から。
    h.advance(3_600);
    started(&h, &app, 2, "opus").await;
    assert_eq!(account_of(&last_start(&h)), "team");
}

/// 回さない場面。枠切れで止まったものは、枠が戻ったあとに続けるので（`limit_resume.rs`）、dot には知らせない。ほかは、
/// 今までどおり失敗を知らせる。
#[tokio::test]
async fn work_is_not_moved_when_there_is_no_reason_or_no_room() {
    let run = async |order: &str, stop: &dyn Fn(&Harness, &SessionId)| {
        let (h, app) = deck(order).await;
        let id = started(&h, &app, 1, "opus").await;
        stop(&h, &id);
        look(&h);
        (starts(&h).len(), told(&h, "失敗しました"), closes(&h).len())
    };
    let kept = (1, 1, 0);
    let waits = (1, 0, 0);
    let hit = |h: &Harness, id: &SessionId, limit: RateLimit| {
        signal(h, id, "t1", LimitSignal::Hit(limit));
    };

    let other_error = |h: &Harness, id: &SessionId| fail(h, id, "t1");
    assert_eq!(
        run(TEAM_FIRST, &other_error).await,
        kept,
        "枠切れでない失敗"
    );
    let no_next = |h: &Harness, id: &SessionId| {
        let here = HostId(HERE.into());
        let limit = limit(h, RateLimitKind::Weekly, 86_400);
        h.service.note_claude_account_limit(None, &here, limit);
        stop_by_limit(h, id, "t1");
    };
    assert_eq!(run(TEAM_FIRST, &no_next).await, waits, "次の枠も切れている");
    let alone = |h: &Harness, id: &SessionId| stop_by_limit(h, id, "t1");
    assert_eq!(run(r#"["team"]"#, &alone).await, waits, "次がない");
    let paying = |h: &Harness, id: &SessionId| {
        let overage = true;
        let limit = limit(h, RateLimitKind::Session, 3_600);
        hit(h, id, RateLimit { overage, ..limit });
        fail(h, id, "t1");
    };
    assert_eq!(run(TEAM_FIRST, &paying).await, kept, "従量課金で通っている");
    let subagent = |h: &Harness, id: &SessionId| {
        hit(h, id, limit(h, RateLimitKind::Sonnet, 3_600));
        fail(h, id, "t1");
    };
    assert_eq!(run(TEAM_FIRST, &subagent).await, kept, "別のモデルの枠");
    let passed = |h: &Harness, id: &SessionId| {
        hit(h, id, limit(h, RateLimitKind::Session, 3_600));
        signal(h, id, "t1", LimitSignal::Allowed);
        fail(h, id, "t1");
    };
    assert_eq!(run(TEAM_FIRST, &passed).await, kept, "そのあと通った");
    // 枠切れの知らせが届いても、ターンがふつうに終われば続いている。次のターンの別の失敗とも結び付けない。
    let went_on = |h: &Harness, id: &SessionId| {
        hit(h, id, limit(h, RateLimitKind::Session, 3_600));
        h.emit(vec![finished(id, "t1", false)]);
        fail(h, id, "t2");
    };
    assert_eq!(run(TEAM_FIRST, &went_on).await, kept, "続いた");

    // 比べるため、同じ形で回る場面。
    let moved = |h: &Harness, id: &SessionId| {
        hit(h, id, limit(h, RateLimitKind::Opus, 3_600));
        fail(h, id, "t1");
    };
    assert_eq!(run(TEAM_FIRST, &moved).await, (2, 0, 1), "回る");
}

/// 利用者が画面から始めた会話は、本人が見ているので動かさない。
#[tokio::test]
async fn sessions_the_user_started_are_left_alone() {
    let (h, _app) = deck(TEAM_FIRST).await;
    let request = StartSessionRequest {
        target: BindingTarget::Track(TrackId(track_id(&h, 1).await)),
        ..start_request(SessionRole::Work, "by-user")
    };
    let id = read::<SessionResponse>(h.post("/v2/sessions", &request).await)
        .await
        .session
        .id;
    h.emit(vec![in_state(&id, SessionState::Working)]);
    stop_by_limit(&h, &id, "t1");
    look(&h);
    assert_eq!(starts(&h).len(), 1);
    assert!(closes(&h).is_empty());
}

/// ホストの空きを待つ間に止まった会話が先に進んだら、回さない。動いている間は、結果が出るまで決めない。
#[tokio::test]
async fn a_conversation_that_goes_on_while_waiting_is_not_moved() {
    for outcome in ["終わった", "また枠切れ", "利用者が閉じた"] {
        let (h, app) = deck_with(TEAM_FIRST, 2, None).await;
        let first = started(&h, &app, 1, "opus").await;
        let other = started(&h, &app, 2, "opus").await;
        // 始めたばかりの作業で、枠が埋まって見えないようにする。
        h.advance(300);
        pause_bot(&h);
        stop_by_limit(&h, &first, "t1");
        look(&h);
        assert_eq!(starts(&h).len(), 2, "bot の停止中は始めない");
        assert!(badge(&h, 1).await.is_some(), "待っていることが見える");

        h.emit(vec![in_state(&first, SessionState::Working)]);
        resume_bot(&h);
        look(&h);
        assert_eq!(starts(&h).len(), 2, "続きの結果を待つ");
        let expected = match outcome {
            "終わった" => {
                h.emit(vec![
                    finished(&first, "t2", false),
                    in_state(&first, SessionState::Idle),
                ]);
                2
            }
            "また枠切れ" => {
                stop_by_limit(&h, &first, "t2");
                3
            }
            _ => {
                h.emit(vec![in_state(&first, SessionState::Idle)]);
                let path = format!("/v2/sessions/{first}/close");
                let closed = h.post(&path, &serde_json::json!({})).await;
                assert!(closed.status().is_success());
                2
            }
        };
        look(&h);
        assert_eq!(starts(&h).len(), expected, "{outcome}");
        assert_eq!(badge(&h, 1).await, None, "{outcome}");
        assert_eq!(state_of(&h, &other).await, SessionState::Working);
    }
}

/// 待つ間に次のアカウントも使えなくなったら、回すのをやめ、枠が戻ったあとに止まった会話を続ける。
#[tokio::test]
async fn the_move_is_dropped_when_the_next_account_is_gone() {
    let (h, app) = deck(TEAM_FIRST).await;
    let first = started(&h, &app, 1, "opus").await;
    stop_by_limit(&h, &first, "t1");
    let here = HostId(HERE.into());
    let weekly = limit(&h, RateLimitKind::Weekly, 86_400);
    h.service.note_claude_account_limit(None, &here, weekly);
    look(&h);
    assert_eq!(starts(&h).len(), 1);
    assert!(closes(&h).is_empty());
    // 枠が戻ったら Deck が続けるので、bot に頼み直させない（二重に続きが届く）。
    assert_eq!(told(&h, "次のアカウントでは続けられませんでした"), 0);
    let label = badge(&h, 1).await.unwrap();
    assert!(label.contains("戻ったら同じ会話で続ける"), "{label}");
    h.advance(3_600 + 60);
    h.advance(600);
    assert_eq!(sent_to(&h, &first, "Deck からの自動の知らせ"), 1);
    assert_eq!(starts(&h).len(), 1);
}

/// 続きを待つ間にサービスを起こし直しても、1回だけ始まり、前の会話は終わった扱いになる。前の段の PR が merge 済みでも
/// 変わらない。
#[tokio::test]
async fn a_waiting_move_survives_a_restart() {
    a_waiting_move_across_a_restart(true).await;
}

/// 担当の bot がいない企画で、Deck が自動で始めた作業も同じ。移した先の会話には、bot の代わりに「bot の仕事」と残す
/// （#1809）。
#[tokio::test]
async fn a_waiting_move_without_a_bot_survives_a_restart() {
    a_waiting_move_across_a_restart(false).await;
}

async fn a_waiting_move_across_a_restart(with_bot: bool) {
    let dir = tempfile::tempdir().unwrap();
    let location = deck_store::StoreLocation {
        database: dir.path().join("deck.sqlite3"),
        backup_dir: dir.path().join("backups"),
    };
    let dots = dir.path().join("dots");
    let open = || {
        let devices = Devices::in_memory(Vec::new()).serving(HostId(HERE.into()), Vec::new());
        let store = deck_store::SqliteStore::open(location.clone()).unwrap();
        let h = harness_full(store, Some(dots.clone()), true, None, devices);
        h.service.poll_works().unwrap();
        enable(&h, TEAM_FIRST, LoginState::Ready);
        h
    };
    let h = open();
    if with_bot {
        let create = CreateCoordinatorRequest {
            project: ProjectId("p".into()),
        };
        let _: Coordinator = read(h.post("/v2/coordinators", &create).await).await;
        set_mode(&h, DotWriteKind::StartSession, ApprovalMode::Auto, "auto").await;
    }
    let track = track_id(&h, 1).await;
    adopt(&h, &track, "adopt-1").await;
    show_pr(&h, 1, 7, PrState::Merged);
    let app = mcp_router(h.service.clone());
    let first = if with_bot {
        started(&h, &app, 1, "opus").await
    } else {
        crate::start_queue::wait_after_done(&h, 1).await;
        look(&h);
        assert_eq!(starts(&h).len(), 1);
        let first = last_session(&h);
        h.emit(vec![in_state(&first, SessionState::Working)]);
        first
    };
    stop_by_limit(&h, &first, "t1");
    h.service.shutdown();
    drop((h, app));

    let h = open();
    // 閉じるのを断られても、次のアカウントで続けるのはやめない（#1202）。
    let mut store = deck_store::SqliteStore::open(location.clone()).unwrap();
    let waiting = put(&mut store, &first, MessageQueue::User, "u");
    assert!(h.service.close_session(&first).is_err());
    assert!(store.remove_queued_message(&waiting.id).unwrap());
    show_pr(&h, 1, 7, PrState::Merged);
    // 枠切れの記録は、選んだ対応の隣に残す。この試験では残していないので入れ直す。
    let here = HostId(HERE.into());
    let session = limit(&h, RateLimitKind::Session, 3_600);
    h.service
        .note_claude_account_limit(Some("team"), &here, session);
    h.service.tick_coordinators();
    look(&h);
    assert_eq!(starts(&h).len(), 1);
    assert_eq!(account_of(&last_start(&h)), "default");
    // 移した先の会話も、bot の会話と分かるように、起動元を残す（#1455）。
    let table = deck_store::BotTable::SessionOrigins;
    let moved = last_session(&h);
    assert_ne!(moved, first);
    let row = store.bot_doc(table, &moved.0).unwrap().unwrap();
    let row: serde_json::Value = serde_json::from_str(&row).unwrap();
    assert_eq!(row["bot"].is_string(), with_bot, "{row}");
    assert_eq!(row["bot_work"] == true, !with_bot, "{row}");
    assert_eq!(state_of(&h, &first).await, SessionState::Done);
    assert_eq!(told(&h, "始め直さないで") + told(&h, "閉じました"), 0);
}

/// どのアカウントの枠も切れている間は、dot が頼んだ作業は順番待ちになり、いちばん早く戻った時刻のあとに始まる。
/// 待っていることは、Track のカードと `deck_state` に出る。
#[tokio::test]
async fn new_work_waits_for_the_earliest_reset() {
    let (h, app) = deck(TEAM_FIRST).await;
    // 試験を動かす機械のディスクの空きが少ないと、作業を始めるのを断られる（#1600）。
    crate::start_queue::monitor(&h, crate::start_queue::ROOMY);
    let here = HostId(HERE.into());
    for (account, secs) in [(Some("team"), 7_200), (None, 3_600)] {
        let limit = limit(&h, RateLimitKind::Session, secs);
        h.service.note_claude_account_limit(account, &here, limit);
    }
    let held = ask_start(&h, &app, 1, "opus").await;
    assert_eq!(held["status"], "waiting", "{held}");
    let back = Timestamp::from_unix_secs(h.clock.now().unix_secs() + 3_600).unwrap();
    assert!(
        held["message"]
            .as_str()
            .unwrap()
            .contains(&back.to_string()),
        "{held}"
    );
    look(&h);
    assert!(starts(&h).is_empty());
    assert_eq!(
        badge(&h, 1).await.as_deref(),
        Some("Claude の利用枠の戻り待ち（戻ったら自動で開始）")
    );
    let (_, text) = tool(&app, "project-p", "deck_state", serde_json::json!({})).await;
    assert!(text.contains("waiting_for_limit_until"), "{text}");

    h.advance(3_600);
    look(&h);
    assert_eq!(starts(&h).len(), 1);
    assert_eq!(account_of(&last_start(&h)), "default");
    assert_eq!(badge(&h, 1).await, None);
}

/// Opus だけの枠が切れたら、Opus で始める作業だけを次のアカウントに回す。
#[tokio::test]
async fn a_limit_of_one_model_moves_only_work_on_that_model() {
    let (h, app) = deck(TEAM_FIRST).await;
    let here = HostId(HERE.into());
    let opus = limit(&h, RateLimitKind::Opus, 3_600);
    h.service
        .note_claude_account_limit(Some("team"), &here, opus);
    started(&h, &app, 1, "opus").await;
    assert_eq!(account_of(&last_start(&h)), "default");
    started(&h, &app, 2, "sonnet").await;
    assert_eq!(account_of(&last_start(&h)), "team");
}

/// 予算の決まりでモデルを下げたら、下げたモデルの枠でアカウントを選び直す。
#[tokio::test]
async fn the_account_follows_the_model_lowered_by_the_budget() {
    let (h, app) = deck(r#"["team", "default", "personal"]"#).await;
    crate::budget_policy::downgrade_new_work(&h);
    let here = HostId(HERE.into());
    for (account, kind) in [
        (Some("team"), RateLimitKind::Sonnet),
        (None, RateLimitKind::Opus),
    ] {
        let limit = limit(&h, kind, 3_600);
        h.service.note_claude_account_limit(account, &here, limit);
    }
    h.set(project_target(), Some("opus"), None, "s1").await;
    let arguments = serde_json::json!({ "track": track_id(&h, 1).await, "prompt": "始める" });
    let (is_error, text) = tool(&app, "project-p", "start_track_session", arguments).await;
    assert!(!is_error, "{text}");
    let spec = last_start(&h);
    assert_eq!(spec.model.as_deref(), Some("sonnet"));
    assert_eq!(account_of(&spec), "default");
}

/// 前の Track を待って自動で始める Track も、枠が戻るまで待ち、待っていることがカードに出る。自動で始めた
/// 作業も、枠切れで止まれば次のアカウントで続ける。
#[tokio::test]
async fn an_automatic_start_waits_for_the_limit_and_moves_on() {
    let (h, _app) = deck(TEAM_FIRST).await;
    let create = CreateTrackRequest {
        column: Column::Done,
        ..new_track("先に終わるもの", vec![], "before")
    };
    let before: Track = read(h.post("/v2/tracks", &create).await).await;
    let here = HostId(HERE.into());
    for account in [Some("team"), None] {
        let limit = limit(&h, RateLimitKind::Session, 3_600);
        h.service.note_claude_account_limit(account, &here, limit);
    }
    let after = SetTrackAfterRequest {
        after: vec![before.id.clone()],
        auto_start: true,
        prompt: Some("続きの作業".into()),
        idempotency_key: key("after-1"),
    };
    let path = format!("/v2/tracks/{}/after", track_id(&h, 1).await);
    let _: Track = read(h.post(&path, &after).await).await;
    look(&h);
    assert!(starts(&h).is_empty());
    let waiting = Some("Claude の利用枠の戻り待ち（戻ったら自動で開始）");
    assert_eq!(badge(&h, 1).await.as_deref(), waiting);

    h.advance(3_600);
    look(&h);
    assert_eq!(starts(&h).len(), 1);
    assert_ne!(badge(&h, 1).await.as_deref(), waiting);
    let first = last_session(&h);
    h.emit(vec![in_state(&first, SessionState::Working)]);
    stop_by_limit(&h, &first, "t1");
    look(&h);
    assert_eq!(starts(&h).len(), 2);
    assert_eq!(account_of(&last_start(&h)), "default");
    assert_eq!(closes(&h), [first]);
}

/// 待つ間に dot が同じ Track を頼み直したら、dot の頼みで1回だけ始め、止まった会話は閉じる。
#[tokio::test]
async fn a_start_asked_while_waiting_replaces_the_move() {
    let (h, app) = deck(TEAM_FIRST).await;
    let first = started(&h, &app, 1, "opus").await;
    stop_by_limit(&h, &first, "t1");
    let done = ask_start(&h, &app, 1, "sonnet").await;
    assert_eq!(done["status"], "done", "{done}");
    look(&h);
    assert_eq!(starts(&h).len(), 2);
    let spec = last_start(&h);
    assert_eq!(spec.model.as_deref(), Some("sonnet"));
    assert_eq!(account_of(&spec), "default");
    assert_eq!(closes(&h), [first]);
}

/// 本当に起こした偽の `claude` が `rate_limit_event` と枠切れの `result` を出すと、次のアカウントで1回だけ
/// 始まる。戻る時刻を過ぎれば、次の作業は先頭で始まる。
#[tokio::test(flavor = "multi_thread")]
async fn a_real_process_that_hits_the_limit_is_continued_on_the_next_account() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::create_dir_all("/tmp/ws").unwrap();
    let log = dir.path().join("log");
    let program = dir.path().join("claude");
    let script = format!(
        r#"#!/bin/sh
while IFS= read -r line; do
  case "$line" in
    *'"type":"user"'*) ;;
    *) continue ;;
  esac
  printf '%s %s\n' "${{CLAUDE_CONFIG_DIR:-default}}" "$line" >> '{log}'
  printf '%s\n' '{{"type":"system","subtype":"init","model":"claude-opus-x"}}'
  case "${{CLAUDE_CONFIG_DIR:-default}}" in
    *team*)
      printf '{{"type":"rate_limit_event","rate_limit_info":{{"status":"rejected","rateLimitType":"five_hour","resetsAt":%s}}}}\n' "$(($(date +%s) + 3600))"
      printf '%s\n' '{{"type":"result","subtype":"success","is_error":true,"result":"{full}"}}'
      ;;
    *) printf '%s\n' '{{"type":"result","subtype":"success","is_error":false,"result":"ok"}}' ;;
  esac
  printf '%s\n' '{{"type":"system","subtype":"session_state_changed","state":"idle"}}'
done
"#,
        log = log.display(),
        // シェルの引用に入るように、`'` は別の字形で出す（どちらも読める）。
        full = FULL.replace('\'', "’"),
    );
    std::fs::write(&program, script).unwrap();
    let mode = std::os::unix::fs::PermissionsExt::from_mode(0o755);
    std::fs::set_permissions(&program, mode).unwrap();
    let host = || HostId("deck-server".into());
    let launcher = deck_agent::ProcessCliLauncher::default().with_program(&program);
    let runtime = deck_agent::ClaudeRuntime::new(launcher, host());
    let pool = deck_agent::ProcessPool::new(runtime, Default::default(), host());
    let h = harness_on_with_folders(Box::new(pool), true);
    let create = CreateCoordinatorRequest {
        project: ProjectId("p".into()),
    };
    let _: Coordinator = read(h.post("/v2/coordinators", &create).await).await;
    set_mode(&h, DotWriteKind::StartSession, ApprovalMode::Auto, "auto").await;
    let home = dir.path().join("team");
    std::fs::create_dir_all(&home).unwrap();
    let accounts = format!(
        r#"{{"accounts": {{"team": {{"config_dir": "{}"}}}}, "order": {TEAM_FIRST}}}"#,
        home.display()
    );
    let accounts = ClaudeAccounts::read(&accounts, &[], &["p"]).unwrap();
    h.service
        .enable_claude_accounts(accounts, Arc::new(Login(LoginState::Ready)))
        .unwrap();
    let app = mcp_router(h.service.clone());
    for issue in [1, 2] {
        let id = track_id(&h, issue).await;
        adopt(&h, &id, &format!("adopt-{issue}")).await;
    }

    let logged = || std::fs::read_to_string(&log).unwrap_or_default();
    let team = home.display().to_string();
    // `text` を頼まれた `claude` のアカウント。
    let asked = |text: &str| -> Vec<String> {
        let account = |line: &str| line.split(' ').next().unwrap().replace(&team, "team");
        let lines = logged();
        let lines = lines.lines().filter(|line| line.contains(text));
        lines.map(account).collect()
    };
    let settle = async || {
        for _ in 0..40 {
            h.service.pump_runtime();
            h.service.start_ready_tracks().unwrap();
            std::thread::sleep(std::time::Duration::from_millis(25));
        }
    };
    let done = ask_start(&h, &app, 1, "opus").await;
    let first = SessionId(done["session"].as_str().unwrap().into());
    settle().await;
    assert_eq!(asked("#1 を実装する"), ["team", "default"], "{}", logged());
    assert_eq!(state_of(&h, &first).await, SessionState::Done);
    let sessions = h.state().await.sessions;
    let idle =
        |s: &&AgentSession| s.role == Some(SessionRole::Work) && s.state == SessionState::Idle;
    let left = sessions.iter().filter(idle).count();
    assert_eq!(left, 1, "続きの会話だけが残る: {sessions:?}");
    assert_eq!(asked("利用枠が切れて途中で止まりました"), ["default"]);

    // `claude` の言った戻る時刻（本物の時計）まで、Deck の時計を進める。
    let real = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs() as i64;
    h.clock.0.store(real + 3_700, Ordering::SeqCst);
    let done = ask_start(&h, &app, 2, "opus").await;
    assert_eq!(done["status"], "done", "{done}");
    for _ in 0..200 {
        if !asked("#2 を実装する").is_empty() {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(25));
    }
    assert_eq!(asked("#2 を実装する"), ["team"], "{}", logged());
}

pub(crate) async fn say_to(h: &Harness, id: &SessionId, text: &str, k: &str) -> SendOutcome {
    let path = format!("/v2/sessions/{id}/messages");
    read(h.post(&path, &say(text, k)).await).await
}

/// 本物と同じく、送ると動き出す。
pub(crate) fn starts_on_send(h: &Harness, id: &SessionId) {
    let working = vec![in_state(id, SessionState::Working)];
    let mut runtime = h.runtime.0.lock().unwrap();
    runtime.on_send.insert(id.clone(), working);
}

pub(crate) fn sent_to(h: &Harness, id: &SessionId, text: &str) -> usize {
    let sent = h.sent().into_iter();
    sent.filter(|(to, sent)| to == id && sent.contains(text))
        .count()
}

/// 発言がたまったまま枠が切れたら、先に渡し、その結果で1回だけ決める。1回目の失敗も dot に知らせない。また枠
/// 切れなら、その発言も新しい会話に渡す。
#[tokio::test]
async fn messages_waiting_for_the_stopped_conversation_go_first() {
    let (h, app) = deck(TEAM_FIRST).await;
    let first = started(&h, &app, 1, "opus").await;
    assert!(say_to(&h, &first, "表も直して", "m1").await.queued);
    starts_on_send(&h, &first);
    let limit = limit(&h, RateLimitKind::Session, 3_600);
    signal(&h, &first, "t1", LimitSignal::Hit(limit));
    h.runtime.push(finished(&first, "t1", true));
    h.runtime.push(in_state(&first, SessionState::Idle));
    // 発言を渡すより先に見回りが来ても、始めない。
    h.runtime.0.lock().unwrap().no_room = true;
    h.service.start_ready_tracks().unwrap();
    h.service.pump_runtime();
    look(&h);
    assert_eq!(sent_to(&h, &first, "表も直して"), 1, "止まった会話に渡す");
    assert_eq!(told(&h, "失敗しました"), 0);

    assert_eq!(starts(&h).len(), 1, "動き出したので待つ");
    h.emit(vec![said(&first, 58, MessageRole::User, "表も直して")]);
    stop_by_limit(&h, &first, "t2");
    look(&h);
    assert_eq!(starts(&h).len(), 2, "1回だけ始める");
    let prompt = last_start(&h).prompt.unwrap();
    assert!(prompt.contains("--- 頼み 1 ---\n表も直して"), "{prompt}");
    assert!(!prompt.contains("--- 頼み 2 ---"), "{prompt}");
    assert_eq!(told(&h, "失敗しました"), 0);
    assert_eq!(closes(&h), [first]);
}

/// 待つ間に bot が止まった会話へ送り、枠がなくてためた発言は、消えずに渡るまで待つ。
#[tokio::test]
async fn a_message_held_for_the_stopped_conversation_is_not_lost() {
    let (h, app) = deck(TEAM_FIRST).await;
    set_mode(&h, DotWriteKind::SendMessage, ApprovalMode::Auto, "send").await;
    let first = started(&h, &app, 1, "opus").await;
    stop_by_limit(&h, &first, "t1");
    h.runtime.0.lock().unwrap().no_room = true;
    let arguments = serde_json::json!({ "session": first.0, "text": "続けて" });
    let (is_error, text) = tool(&app, "project-p", "send_to_session", arguments).await;
    assert!(!is_error && text.contains("queued"), "{text}");
    look(&h);
    assert_eq!(starts(&h).len(), 1, "渡すまで始めない");
    assert!(closes(&h).is_empty());

    h.runtime.0.lock().unwrap().no_room = false;
    starts_on_send(&h, &first);
    h.advance(10);
    assert_eq!(sent_to(&h, &first, "続けて"), 1);
    // 動き出した知らせを Deck がまだ取り出していなくても、閉じない。
    h.service.start_ready_tracks().unwrap();
    assert_eq!(starts(&h).len(), 1);
    stop_by_limit(&h, &first, "t2");
    look(&h);
    assert_eq!(starts(&h).len(), 2);
    assert_eq!(closes(&h), [first]);
}

/// 利用者が続きを頼んで動いている会話は、dot が同じ Track を頼み直しても閉じない。
#[tokio::test]
async fn a_start_asked_while_the_conversation_goes_on_is_refused() {
    let (h, app) = deck(TEAM_FIRST).await;
    let first = started(&h, &app, 1, "opus").await;
    stop_by_limit(&h, &first, "t1");
    say_to(&h, &first, "続けて", "m1").await;
    h.emit(vec![in_state(&first, SessionState::Working)]);
    let arguments = serde_json::json!({ "track": track_id(&h, 1).await, "prompt": "始め直す" });
    let (is_error, text) = tool(&app, "project-p", "start_track_session", arguments).await;
    assert!(is_error && text.contains("重ねて始めない"), "{text}");
    look(&h);
    assert_eq!(starts(&h).len(), 1);
    assert!(closes(&h).is_empty());
}

/// 待ちになった dot の頼み直しも、始まれば止まった会話を閉じる。どのアカウントも使えなくても待つ。止まった会話が
/// 先に進んだら、頼みはふつうの待ちに戻り、その会話の失敗はふつうに知らせる。
#[tokio::test]
async fn a_start_asked_again_waits_with_the_stopped_conversation() {
    for goes_on in [false, true] {
        let (h, app) = deck(TEAM_FIRST).await;
        let first = started(&h, &app, 1, "opus").await;
        stop_by_limit(&h, &first, "t1");
        let here = HostId(HERE.into());
        let session = limit(&h, RateLimitKind::Session, 3_600);
        h.service.note_claude_account_limit(None, &here, session);
        let held = ask_start(&h, &app, 1, "sonnet").await;
        assert_eq!(held["status"], "waiting", "{held}");
        look(&h);
        assert!(badge(&h, 1).await.is_some(), "待ち続ける");
        if goes_on {
            h.emit(vec![in_state(&first, SessionState::Working)]);
            h.advance(3_600);
            look(&h);
            assert_eq!(starts(&h).len(), 1, "動いている間は始めない");
            fail(&h, &first, "t2");
            // bot も既定のログインの枠が切れているので、知らせは戻るまで待つ。
            let kept = kept_for_dot(&h, "失敗しました").await;
            assert_eq!((told(&h, "失敗しました"), kept), (0, 1));
            assert!(!h.service.limit_moved(&first));
        }
        h.advance(3_600);
        look(&h);
        assert_eq!(starts(&h).len(), 2);
        assert_eq!(last_start(&h).model.as_deref(), Some("sonnet"));
        assert_eq!(closes(&h).len(), usize::from(!goes_on));
        assert_eq!(h.service.limit_moved(&first), !goes_on);
        assert_eq!(told(&h, "失敗しました"), usize::from(goes_on));
    }
}

/// 待つ間に、同じ Track の前からある会話が動き出したら、手が空くまで待つ。PR が終わったら、続けずに知らせる。
#[tokio::test]
async fn the_track_is_looked_at_again_before_the_move() {
    let (h, app) = deck(TEAM_FIRST).await;
    h.trick_titles();
    let request = StartSessionRequest {
        target: BindingTarget::Track(TrackId(track_id(&h, 1).await)),
        ..start_request(SessionRole::Work, "older")
    };
    let older = read::<SessionResponse>(h.post("/v2/sessions", &request).await).await;
    let older = older.session.id;
    h.emit(vec![in_state(&older, SessionState::Idle)]);
    let first = started(&h, &app, 1, "opus").await;
    stop_by_limit(&h, &first, "t1");
    h.emit(vec![in_state(&older, SessionState::Working)]);
    look(&h);
    assert_eq!(starts(&h).len(), 2, "同じ作業フォルダで2つ動かさない");
    assert!(badge(&h, 1).await.is_some());

    let mut work = work_summary(1, Column::InProgress);
    work.pr = Some(pr(PrState::Closed));
    h.emit(vec![
        in_state(&older, SessionState::Idle),
        DeckEvent::WorkUpdated(work),
    ]);
    look(&h);
    assert_eq!(starts(&h).len(), 2);
    assert_eq!(badge(&h, 1).await, None);
    assert_eq!(told(&h, "次のアカウントでは続けられませんでした"), 1);
    h.assert_told_titles_inside("次のアカウントでは続けられませんでした");
}

/// 同じ Track の別の Issue の作業を始めても、止まった作業の続きが始まったとはみなさない（#1719）。その作業の手が
/// 空いたら、止まった作業を次のアカウントで続ける。
#[tokio::test]
async fn work_on_another_issue_is_not_taken_for_the_continuation() {
    for by_bot in [false, true] {
        let (h, app) = deck(TEAM_FIRST).await;
        let track = two_issues(&h).await;
        h.trick_titles();
        let done = start_issue(&app, &track, 1, "opus").await;
        let first = SessionId(done["session"].as_str().unwrap().into());
        stop_by_limit(&h, &first, "t1");
        h.advance(1);
        let other = if by_bot {
            let done = start_issue(&app, &track, 3, "sonnet").await;
            SessionId(done["session"].as_str().unwrap().into())
        } else {
            let request = StartSessionRequest {
                target: BindingTarget::Work(work_ref(3)),
                ..start_request(SessionRole::Work, "by-hand")
            };
            let other: SessionResponse = read(h.post("/v2/sessions", &request).await).await;
            other.session.id
        };
        let prompt = last_start(&h).prompt.unwrap_or_default();
        assert!(!prompt.contains("前の会話"), "{prompt}");
        h.emit(vec![in_state(&other, SessionState::Working)]);
        look(&h);
        assert_eq!(
            (starts(&h).len(), closes(&h).len()),
            (2, 0),
            "手が空くまで待つ"
        );
        assert!(badge(&h, 1).await.is_some());

        h.emit(vec![
            finished(&other, "o1", false),
            in_state(&other, SessionState::Idle),
        ]);
        // 続けて始めたところでは、機械の重さが測れるまで待つ。
        h.advance(180);
        look(&h);
        assert_eq!(starts(&h).len(), 3);
        let prompt = last_start(&h).prompt.unwrap();
        assert!(
            prompt.contains("利用枠が切れて途中で止まりました"),
            "{prompt}"
        );
        h.assert_told_titles_inside("の作業の続きです");
        assert_eq!(closes(&h), [first]);
    }
}

/// 回すのを待つ間に、別の Issue の作業が順番待ちに入ったら、止まった会話は、枠が戻ってから続ける。続けない設定なら
/// dot に知らせる（#1719）。
#[tokio::test]
async fn another_issue_that_waits_sends_the_stopped_work_back_to_the_reset() {
    for goes_on in [true, false] {
        let (h, app) = deck(TEAM_FIRST).await;
        h.runtime.0.lock().unwrap().sends_as_user = true;
        let track = two_issues(&h).await;
        let done = start_issue(&app, &track, 1, "opus").await;
        let first = SessionId(done["session"].as_str().unwrap().into());
        let request = SetLimitResumeRequest { enabled: goes_on };
        let _: LimitResumeList = read(h.post(LIMIT_RESUME_PATH, &request).await).await;
        // Sonnet の枠は、どのアカウントも切れている。
        for account in [Some("team"), None] {
            let sonnet = limit(&h, RateLimitKind::Sonnet, 7_200);
            h.service
                .note_claude_account_limit(account, &HostId(HERE.into()), sonnet);
        }
        stop_by_limit(&h, &first, "t1");
        assert!(h.service.limit_moved(&first));
        let done = start_issue(&app, &track, 3, "sonnet").await;
        assert_eq!(done["status"], "waiting", "{done}");
        assert!(!h.service.limit_moved(&first));
        look(&h);
        assert_eq!((starts(&h).len(), closes(&h).len()), (1, 0));
        let told = told(&h, "次のアカウントでは続けられませんでした");
        assert_eq!(told, usize::from(!goes_on));

        h.advance(3_660);
        look(&h);
        let asked = sent_to(&h, &first, "枠が戻る時刻を過ぎたので、同じ会話で続けます");
        assert_eq!(asked, usize::from(goes_on));
        h.emit(vec![in_state(&first, SessionState::Idle)]);
        h.advance(3_600);
        look(&h);
        assert_eq!(starts(&h).len(), 2, "待っていた別の作業も始まる");
        assert_eq!(state_of(&h, &first).await, SessionState::Idle);
    }
}

/// CLI が裏の作業の知らせで自分で始めたターンが、枠切れで終わる。
pub(crate) fn own_turn_hits_the_limit(h: &Harness, id: &SessionId) {
    let hit = LimitSignal::Hit(limit(h, RateLimitKind::Session, 3_600));
    signal(h, id, "own", hit);
    h.runtime
        .0
        .lock()
        .unwrap()
        .fake
        .pending_limits
        .last_mut()
        .unwrap()
        .turn = None;
    let DeckEvent::TurnFinished(mut turn) = finished(id, "own", true) else {
        unreachable!()
    };
    turn.turn_id = None;
    h.emit(vec![
        in_state(id, SessionState::Working),
        DeckEvent::TurnFinished(turn),
        in_state(id, SessionState::Idle),
    ]);
    look(h);
}

/// 採用を外した作業は、枠切れで止まっても次のアカウントへ回さない（#1709）。`order` がない企画と同じく、枠が戻っても
/// 続けず、失敗として bot に知らせる。待つ間に外したときも続けない。
#[tokio::test]
async fn unadopted_work_is_not_moved() {
    for waits in [false, true] {
        let (h, app) = deck(TEAM_FIRST).await;
        h.runtime.0.lock().unwrap().sends_as_user = true;
        let first = started(&h, &app, 1, "opus").await;
        let track = TrackId(track_id(&h, 1).await);
        if waits {
            stop_by_limit(&h, &first, "t1");
            assert!(h.service.limit_moved(&first));
            move_to(&h, &track, Column::Idea).await;
        } else {
            move_to(&h, &track, Column::Idea).await;
            stop_by_limit(&h, &first, "t1");
            let list: LimitResumeList = read(h.get(LIMIT_RESUME_PATH).await).await;
            let states: Vec<_> = list.stops.iter().map(|stop| stop.state).collect();
            assert_eq!(states, [LimitStopState::NotAdopted]);
        }
        look(&h);
        assert!(!h.service.limit_moved(&first), "{waits}");
        for _ in 0..3 {
            h.advance(3_660);
            look(&h);
        }
        assert_eq!(starts(&h).len(), 1, "{waits}");
        assert!(h.sent_to(&first).is_empty(), "{waits}");
        if !waits {
            assert_eq!(told(&h, "失敗しました"), 1);
        }
    }
}

/// 回すのを待つ会話を利用者が中断したら、次のアカウントでも、枠が戻っても続けない（#1720）。プロセスがもうない
/// 会話でも、中断は成功として返る。
#[tokio::test]
async fn an_interrupt_cancels_the_move() {
    for case in ["裏の作業なし", "裏の作業あり", "プロセスなし"] {
        let (h, app) = deck(TEAM_FIRST).await;
        h.runtime.0.lock().unwrap().sends_as_user = true;
        let first = started(&h, &app, 1, "opus").await;
        if case == "裏の作業あり" {
            // 裏のサブエージェントが動いている間は、ターンが終わっても「作業中」。
            let hit = LimitSignal::Hit(limit(&h, RateLimitKind::Session, 3_600));
            signal(&h, &first, "t1", hit);
            h.emit(vec![finished(&first, "t1", true)]);
            look(&h);
            assert_eq!(starts(&h).len(), 1, "作業中の間は待つ");
        } else {
            stop_by_limit(&h, &first, "t1");
        }
        assert!(h.service.limit_moved(&first), "{case}");
        if case == "プロセスなし" {
            h.runtime
                .0
                .lock()
                .unwrap()
                .fake
                .owned
                .retain(|id| id != &first);
        }
        let path = format!("/v2/sessions/{first}/interrupt");
        let _: SessionResponse = read(h.post(&path, &serde_json::json!({})).await).await;
        assert!(!h.service.limit_moved(&first), "{case}");
        h.emit(vec![in_state(&first, SessionState::Idle)]);
        look(&h);
        // 残った裏のコマンドが終わり、CLI が自分で始めたターンも、枠切れで終わる。
        own_turn_hits_the_limit(&h, &first);
        assert!(!h.service.limit_moved(&first), "{case}");
        for _ in 0..3 {
            h.advance(3_660);
            look(&h);
        }
        assert_eq!(starts(&h).len(), 1, "{case}: 止めたのに始まった");
        assert!(h.sent().is_empty(), "{case}: {:?}", h.sent());
        assert_eq!(badge(&h, 1).await, None, "{case}");
    }
}

/// 利用者か bot が中断したのとすれ違いに、ターンが枠切れで終わったときも、次のアカウントへ回さず、枠が戻っても続けない
/// （#1797）。だれかが発言して進めたあとの枠切れは、今までどおり続ける。
#[tokio::test]
async fn an_interrupt_that_crosses_the_limit_stops_the_work() {
    for order in [TEAM_FIRST, r#"["default"]"#] {
        let (h, app) = deck(order).await;
        h.runtime.0.lock().unwrap().sends_as_user = true;
        let first = started(&h, &app, 1, "opus").await;
        let path = format!("/v2/sessions/{first}/interrupt");
        let _: SessionResponse = read(h.post(&path, &serde_json::json!({})).await).await;
        // 本物の実行環境は、中断を頼まれた会話に、次の発言まで残る印を付ける。
        let view = PauseView {
            stopped_by_other: true,
            ..PauseView::default()
        };
        let views = |view: Option<PauseView>| {
            let views = &mut h.runtime.0.lock().unwrap().fake.views;
            match view {
                Some(view) => views.insert(first.clone(), view),
                None => views.remove(&first),
            };
        };
        views(Some(view));
        stop_by_limit(&h, &first, "t1");
        assert!(!h.service.limit_moved(&first), "{order}");
        assert_eq!(badge(&h, 1).await, None, "{order}");
        own_turn_hits_the_limit(&h, &first);
        for _ in 0..3 {
            h.advance(3_660);
            look(&h);
        }
        assert_eq!(starts(&h).len(), 1, "{order}: 止めたのに始まった");
        assert!(h.sent().is_empty(), "{order}: {:?}", h.sent());
        assert_eq!(told(&h, "失敗しました"), 0, "{order}");

        say_to(&h, &first, "続けて", "m1").await;
        views(None);
        h.emit(vec![
            in_state(&first, SessionState::Working),
            said(&first, 58, MessageRole::User, "続けて"),
        ]);
        stop_by_limit(&h, &first, "t2");
        assert_eq!(h.service.limit_moved(&first), order == TEAM_FIRST);
        assert!(badge(&h, 1).await.is_some(), "{order}: 続きを待つ");
    }
}

/// 枠が戻って続きを頼んだターンが、中断とすれ違いに枠切れで終わったら、前の枠切れの記録も一覧に残さない（#2360）。
#[tokio::test]
async fn an_interrupt_that_crosses_a_continued_turn_clears_the_record() {
    let (h, app) = deck(r#"["default"]"#).await;
    h.runtime.0.lock().unwrap().sends_as_user = true;
    let first = started(&h, &app, 1, "opus").await;
    stop_by_limit(&h, &first, "t1");
    look(&h);
    h.advance(3_660);
    look(&h);
    assert_eq!(asked(&h, &first), 1);
    assert_eq!(states(&h).await, [LimitStopState::Asked]);
    h.emit(vec![in_state(&first, SessionState::Working)]);
    // bot の停止の強制の中断は、画面の中断と違い、記録を外さずに印だけが付く。
    let view = PauseView {
        stopped_by_other: true,
        ..PauseView::default()
    };
    {
        let views = &mut h.runtime.0.lock().unwrap().fake.views;
        views.insert(first.clone(), view);
    }
    stop_by_limit(&h, &first, "t2");
    assert_eq!(states(&h).await, []);
    assert_eq!(badge(&h, 1).await, None);
    h.advance(3_660);
    look(&h);
    assert_eq!(asked(&h, &first), 1, "止めたのに、また頼んだ");
}

/// 中断がすれ違わずに効いたあとでも、止めた印は次の発言まで残るので、CLI が自分で始めたターンの枠切れは続けない
/// （#2360）。
#[tokio::test]
async fn an_interrupt_also_covers_a_later_turn_of_the_cli() {
    for order in [TEAM_FIRST, r#"["default"]"#] {
        let (h, app) = deck(order).await;
        h.runtime.0.lock().unwrap().sends_as_user = true;
        let first = started(&h, &app, 1, "opus").await;
        let path = format!("/v2/sessions/{first}/interrupt");
        let _: SessionResponse = read(h.post(&path, &serde_json::json!({})).await).await;
        let view = PauseView {
            stopped_by_other: true,
            ..PauseView::default()
        };
        {
            let views = &mut h.runtime.0.lock().unwrap().fake.views;
            views.insert(first.clone(), view);
        }
        // 枠切れではなく、中断で終わる。
        let DeckEvent::TurnFinished(mut turn) = finished(&first, "t1", true) else {
            unreachable!()
        };
        turn.stop_reason = Some("interrupted".into());
        h.emit(vec![
            DeckEvent::TurnFinished(turn),
            in_state(&first, SessionState::Idle),
        ]);
        own_turn_hits_the_limit(&h, &first);
        assert!(!h.service.limit_moved(&first), "{order}");
        assert_eq!(states(&h).await, [], "{order}");
        for _ in 0..3 {
            h.advance(3_660);
            look(&h);
        }
        assert_eq!(starts(&h).len(), 1, "{order}: 止めたのに始まった");
        // 中断で終わったターンは bot に知らせるので、止めた会話あてだけを見る。
        let to_first = h.sent().into_iter().filter(|(id, _)| id == &first).count();
        assert_eq!(to_first, 0, "{order}: {:?}", h.sent());
    }
}

/// 中断しても、bot が頼み直して待っている分は、ふつうの頼みとして残る（#1720）。
#[tokio::test]
async fn an_interrupt_leaves_the_start_asked_again() {
    let (h, app) = deck(TEAM_FIRST).await;
    let first = started(&h, &app, 1, "opus").await;
    stop_by_limit(&h, &first, "t1");
    let session = limit(&h, RateLimitKind::Session, 3_600);
    h.service
        .note_claude_account_limit(None, &HostId(HERE.into()), session);
    let held = ask_start(&h, &app, 1, "sonnet").await;
    assert_eq!(held["status"], "waiting", "{held}");
    let path = format!("/v2/sessions/{first}/interrupt");
    let _: SessionResponse = read(h.post(&path, &serde_json::json!({})).await).await;
    h.advance(3_660);
    look(&h);
    assert_eq!(starts(&h).len(), 2);
    assert_eq!(last_start(&h).model.as_deref(), Some("sonnet"));
    assert!(closes(&h).is_empty(), "回したのではないので、閉じない");
}

/// 別の Issue の作業を始めている間に、作業が枠切れで止まっても、始まった作業を続きとはみなさない（#1719）。
#[tokio::test]
async fn work_that_stops_while_another_issue_starts_is_still_moved() {
    let (h, app) = deck(TEAM_FIRST).await;
    let track = two_issues(&h).await;
    let done = start_issue(&app, &track, 1, "opus").await;
    let first = SessionId(done["session"].as_str().unwrap().into());
    h.emit(vec![in_state(&first, SessionState::Working)]);
    // Deck がまだ取り出していない枠切れ。
    let session = limit(&h, RateLimitKind::Session, 3_600);
    signal(&h, &first, "t1", LimitSignal::Hit(session));
    h.runtime.push(finished(&first, "t1", true));
    h.runtime.push(in_state(&first, SessionState::Idle));
    let done = start_issue(&app, &track, 3, "sonnet").await;
    let other = SessionId(done["session"].as_str().unwrap().into());
    assert!(h.service.limit_moved(&first));
    assert!(closes(&h).is_empty(), "続きは始まっていない");
    assert!(badge(&h, 1).await.is_some());

    h.emit(vec![
        finished(&other, "o1", false),
        in_state(&other, SessionState::Idle),
    ]);
    h.advance(180);
    look(&h);
    assert_eq!(starts(&h).len(), 3);
    assert_eq!(closes(&h), [first]);
}

/// 別の Issue の作業を始められなくても、止まった作業は次のアカウントで続ける（#1719）。
#[tokio::test]
async fn another_issue_that_fails_to_start_leaves_the_move() {
    let (h, app) = deck(TEAM_FIRST).await;
    let track = two_issues(&h).await;
    let done = start_issue(&app, &track, 1, "opus").await;
    let first = SessionId(done["session"].as_str().unwrap().into());
    stop_by_limit(&h, &first, "t1");
    h.runtime.0.lock().unwrap().fake.fail_start = true;
    let arguments = serde_json::json!({ "track": track, "repo": "o/r", "issue": 3, "prompt": "x" });
    let (is_error, text) = tool(&app, "project-p", "start_track_session", arguments).await;
    assert!(is_error, "{text}");
    assert!(h.service.limit_moved(&first));
    h.runtime.0.lock().unwrap().fake.fail_start = false;
    h.advance(180);
    look(&h);
    assert!(
        last_start(&h)
            .prompt
            .unwrap()
            .contains("利用枠が切れて途中で止まりました")
    );
    assert_eq!(closes(&h), [first]);
}

/// 回すのを待つ間に、別の Issue の作業が区画の待ちに移っても、止まった作業は黙って消えない（#1719）。dot が頼み
/// 直していた指示は渡さないので、そのことを知らせる。
#[tokio::test]
async fn another_issue_that_waits_for_its_lane_does_not_drop_the_stopped_work() {
    for (goes_on, asked_again) in [(true, false), (false, false), (true, true), (false, true)] {
        let case = format!("続ける {goes_on}、頼み直し {asked_again}");
        let (h, app) = deck(TEAM_FIRST).await;
        h.runtime.0.lock().unwrap().sends_as_user = true;
        let track = two_issues(&h).await;
        h.trick_titles();
        // 別の Track が区画を持っている。
        let holder = track_id(&h, 2).await;
        let arguments = serde_json::json!({ "track": holder, "prompt": "x", "lanes": ["tracks"] });
        let (is_error, text) = tool(&app, "project-p", "start_track_session", arguments).await;
        assert!(!is_error, "{text}");
        let holder = last_session(&h);
        h.emit(vec![in_state(&holder, SessionState::Working)]);

        let done = start_issue(&app, &track, 1, "opus").await;
        let first = SessionId(done["session"].as_str().unwrap().into());
        let request = SetLimitResumeRequest { enabled: goes_on };
        let _: LimitResumeList = read(h.post(LIMIT_RESUME_PATH, &request).await).await;
        stop_by_limit(&h, &first, "t1");
        if asked_again {
            let session = limit(&h, RateLimitKind::Session, 3_600);
            let here = HostId(HERE.into());
            h.service.note_claude_account_limit(None, &here, session);
            let done = start_issue(&app, &track, 1, "opus").await;
            assert_eq!(done["status"], "waiting", "{case}: {done}");
        }
        assert!(h.service.limit_moved(&first), "{case}");

        let arguments = serde_json::json!({ "track": track, "repo": "o/r", "issue": 3,
                                            "prompt": "#3 を実装する", "lanes": ["tracks"] });
        let (is_error, text) = tool(&app, "project-p", "start_track_session", arguments).await;
        assert!(!is_error && text.contains("holders"), "{case}: {text}");
        assert!(!h.service.limit_moved(&first), "{case}");
        h.advance(10);
        look(&h);
        assert_eq!((starts(&h).len(), closes(&h).len()), (2, 0), "{case}");
        // 頼み直したときは bot の枠も切れているので、知らせは順番待ちに残る。
        let gave_up = [
            "次のアカウントでは続けられませんでした",
            "順番待ちをやめました",
        ];
        let unasked = "頼み直した指示は渡していません";
        let mut given_up = 0;
        for text in gave_up {
            given_up += told(&h, text) + kept_for_dot(&h, text).await;
        }
        assert_eq!(given_up, usize::from(!goes_on), "{case}");
        let not_passed = told(&h, unasked) + kept_for_dot(&h, unasked).await;
        assert_eq!(not_passed, usize::from(goes_on && asked_again), "{case}");

        // 続けるものは、枠の戻りを待つ一覧に残る。
        let list: LimitResumeList = read(h.get(LIMIT_RESUME_PATH).await).await;
        assert_eq!(list.stops.len(), usize::from(goes_on), "{case}");
        if asked_again {
            h.advance(3_660);
            look(&h);
            let given_up: usize = gave_up.iter().map(|text| told(&h, text)).sum();
            if !goes_on {
                assert_eq!(given_up, 1, "{case}: {:?}", h.sent());
            } else {
                assert_eq!(told(&h, unasked), 1, "{case}: {:?}", h.sent());
                h.assert_told_titles_inside(unasked);
            }
        }
    }
}

/// #3 が先に区画の待ちにいて、あとから #1 が枠切れで止まっても、#1 は黙って消えない。区画が空けば #3 は新しい会話で始まり、
/// #1 の会話には送らない（#1794 の1・2）。利用者が画面で付けた自動の開始か、#1 自身の次の段なら、bot に知らせない。
#[tokio::test]
async fn stopped_work_is_kept_or_told_when_another_issue_already_waits_for_its_lane() {
    for (case, goes_on) in [
        ("bot が頼んだ", true),
        ("bot が頼んだ", false),
        ("bot が頼み、利用者が許可した", false),
        ("利用者が付けた", false),
        ("#1 の次の段", false),
    ] {
        let (by_user, own) = (case.starts_with("利用者"), case.starts_with("#1"));
        let (h, app) = deck(TEAM_FIRST).await;
        h.runtime.0.lock().unwrap().sends_as_user = true;
        let request = SetLimitResumeRequest { enabled: goes_on };
        let _: LimitResumeList = read(h.post(LIMIT_RESUME_PATH, &request).await).await;
        let track = two_issues(&h).await;
        let holder = TrackId(track_id(&h, 2).await);
        let arguments = serde_json::json!({ "track": holder, "prompt": "x", "lanes": ["tracks"] });
        let (is_error, text) = tool(&app, "project-p", "start_track_session", arguments).await;
        assert!(!is_error, "{text}");
        let other = last_session(&h);
        h.emit(vec![in_state(&other, SessionState::Working)]);
        let done = start_issue(&app, &track, 1, "opus").await;
        let first = SessionId(done["session"].as_str().unwrap().into());
        h.emit(vec![in_state(&first, SessionState::Working)]);
        let prompt = "#3 を実装する";
        if by_user {
            let after = SetTrackAfterRequest {
                after: vec![holder.clone()],
                auto_start: true,
                prompt: Some(prompt.into()),
                idempotency_key: key("after"),
            };
            let path = format!("/v2/tracks/{track}/after");
            let _: Track = read(h.post(&path, &after).await).await;
        } else {
            let approved = case.contains("許可");
            if approved {
                set_mode(&h, DotWriteKind::StartSession, ApprovalMode::Manual, "ask").await;
            }
            let issue = if own { 1 } else { 3 };
            let arguments = serde_json::json!({ "track": track, "repo": "o/r", "issue": issue,
                                                "prompt": prompt, "lanes": ["tracks"] });
            let (is_error, text) = tool(&app, "project-p", "start_track_session", arguments).await;
            assert!(!is_error, "{case}: {text}");
            if approved {
                let asked: serde_json::Value = serde_json::from_str(&text).unwrap();
                let id = AttentionId(asked["attention"].as_str().unwrap().into());
                let given = answer(&h, &id, allow(), "allow").await;
                assert!(given.status().is_success(), "{case}");
            } else {
                assert!(text.contains("holders"), "{case}: {text}");
            }
        }
        stop_by_limit(&h, &first, "t1");
        look(&h);
        assert_eq!(starts(&h).len(), 2, "{case}");
        h.advance(10);
        look(&h);
        let given_up = told(&h, "次のアカウントでは続けられませんでした");
        assert_eq!(
            given_up,
            usize::from(!goes_on && !by_user && !own),
            "{case}"
        );
        if by_user {
            continue;
        }
        h.emit(vec![in_state(&other, SessionState::Idle)]);
        move_to(&h, &holder, Column::Done).await;
        h.advance(180);
        look(&h);
        if own {
            let sent = (starts(&h).len(), sent_to(&h, &first, prompt));
            assert_eq!(sent, (2, 1), "{case}");
            continue;
        }
        assert_eq!(starts(&h).len(), 3, "{case}");
        assert!(last_start(&h).prompt.unwrap().contains(prompt), "{case}");
        assert_eq!(sent_to(&h, &first, prompt), 0, "{case}");
        // #3 の手が空き、枠が戻れば、#1 は同じ会話で続く。
        h.emit(vec![in_state(&last_session(&h), SessionState::Idle)]);
        h.advance(3_700);
        look(&h);
        let resumed = sent_to(&h, &first, "同じ会話で続けます");
        assert_eq!(resumed, usize::from(goes_on), "{case}");
    }
}

/// 止まった会話が、続きを頼まれて進んでいるときに、別の Issue の作業が順番待ちに入っても、続けられないとは
/// 知らせない（#1719）。
#[tokio::test]
async fn another_issue_that_waits_does_not_report_work_that_goes_on() {
    let (h, app) = deck(TEAM_FIRST).await;
    let track = two_issues(&h).await;
    let done = start_issue(&app, &track, 1, "opus").await;
    let first = SessionId(done["session"].as_str().unwrap().into());
    stop_by_limit(&h, &first, "t1");
    for account in [Some("team"), None] {
        let sonnet = limit(&h, RateLimitKind::Sonnet, 7_200);
        h.service
            .note_claude_account_limit(account, &HostId(HERE.into()), sonnet);
    }
    say_to(&h, &first, "続けて", "m1").await;
    h.emit(vec![in_state(&first, SessionState::Working)]);
    assert!(h.service.limit_moved(&first));
    let done = start_issue(&app, &track, 3, "sonnet").await;
    assert_eq!(done["status"], "waiting", "{done}");
    look(&h);
    assert_eq!(told(&h, "次のアカウントでは続けられませんでした"), 0);
    assert_eq!((starts(&h).len(), closes(&h).len()), (1, 0));
    assert_eq!(state_of(&h, &first).await, SessionState::Working);
    // また枠切れで止まったら、枠が戻ってから続ける。
    stop_by_limit(&h, &first, "t2");
    look(&h);
    assert_eq!(told(&h, "次のアカウントでは続けられませんでした"), 0);
    let list: LimitResumeList = read(h.get(LIMIT_RESUME_PATH).await).await;
    assert_eq!(list.stops.len(), 1);
}

/// 前の段の PR が merge 済みで、この段の PR がまだない Track でも回す（#1702）。待つ間にこの段の PR が終わったら、
/// 続けずに知らせる。
#[tokio::test]
async fn an_earlier_merged_step_does_not_stop_the_move() {
    for ends in [false, true] {
        let (h, app) = deck(TEAM_FIRST).await;
        show_pr(&h, 1, 7, PrState::Merged);
        let first = started(&h, &app, 1, "opus").await;
        stop_by_limit(&h, &first, "t1");
        if ends {
            show_pr(&h, 1, 8, PrState::Merged);
        }
        look(&h);
        assert_eq!(starts(&h).len(), if ends { 1 } else { 2 });
        let told = told(&h, "次のアカウントでは続けられませんでした");
        assert_eq!(told, usize::from(ends));
    }
}

/// 枠切れで失敗したターンの頼みは、何件あっても、あとの発言がどれだけ多くても、古い順に渡す。
#[tokio::test]
async fn every_ask_that_was_cut_off_is_handed_over() {
    let (h, app) = deck(TEAM_FIRST).await;
    let first = started(&h, &app, 1, "opus").await;
    let mut seq = 100;
    let mut say = |role, text: &str| {
        seq += 1;
        said(&first, seq, role, text)
    };
    let mut events = vec![finished(&first, "t1", false)];
    events.push(say(MessageRole::User, "指摘Xを直して"));
    events.extend((0..450).map(|n| say(MessageRole::Assistant, &format!("作業 {n}"))));
    events.push(say(MessageRole::User, "CI が落ちました"));
    events.push(say(MessageRole::Assistant, FULL));
    events.push(say(MessageRole::User, "表も直して"));
    h.emit(events);
    stop_by_limit(&h, &first, "t2");
    look(&h);
    let prompt = last_start(&h).prompt.unwrap();
    let at = |text: &str| {
        prompt
            .find(text)
            .unwrap_or_else(|| panic!("{text}: {prompt}"))
    };
    assert!(at("#1 を実装する") < at("指摘Xを直して"));
    assert!(at("指摘Xを直して") < at("CI が落ちました"));
    assert!(at("CI が落ちました") < at("表も直して"));
    assert!(prompt.contains("作業 449"), "最後の返答");
    assert!(!prompt.contains("省きました"));
}

/// 頼みが長すぎるときは、新しいものを残し、省いたことを書く。
#[tokio::test]
async fn long_asks_keep_the_newest_and_say_what_was_left_out() {
    let (h, app) = deck(TEAM_FIRST).await;
    let first = started(&h, &app, 1, "opus").await;
    let long = |head: &str| format!("{head}{}", "長".repeat(15_000));
    h.emit(vec![
        said(&first, 101, MessageRole::User, &long("古い頼み")),
        said(&first, 102, MessageRole::User, &long("新しい頼み")),
    ]);
    stop_by_limit(&h, &first, "t1");
    look(&h);
    let prompt = last_start(&h).prompt.unwrap();
    assert!(prompt.contains("新しい頼み長") && !prompt.contains("古い頼み長"));
    assert!(prompt.contains("古い頼みは省きました"));
}

/// 止まった会話に渡せない発言が残り続けるか、その会話が終わったら、いつまでも待たず、残った発言も新しい会話に
/// 渡して始める。
#[tokio::test]
async fn messages_that_cannot_be_delivered_go_to_the_new_conversation() {
    for (ended, again) in [(false, false), (true, false), (true, true)] {
        let (h, app) = deck(TEAM_FIRST).await;
        set_mode(&h, DotWriteKind::SendMessage, ApprovalMode::Auto, "send").await;
        let first = started(&h, &app, 1, "opus").await;
        stop_by_limit(&h, &first, "t1");
        h.runtime.0.lock().unwrap().no_room = true;
        let arguments = serde_json::json!({ "session": first.0, "text": "表も直して" });
        let (is_error, text) = tool(&app, "project-p", "send_to_session", arguments).await;
        assert!(!is_error && text.contains("queued"), "{text}");
        look(&h);
        assert_eq!(starts(&h).len(), 1);
        if ended {
            h.emit(vec![in_state(&first, SessionState::Failed)]);
            if again {
                let done = ask_start(&h, &app, 1, "opus").await;
                assert_eq!(done["status"], "done", "{done}");
            }
        } else {
            // 見回りが空いた時間（bot の停止中など）は数えない。
            h.advance(700);
            for _ in 0..6 {
                look(&h);
                assert_eq!(starts(&h).len(), 1);
                h.advance(100);
            }
        }
        look(&h);
        assert_eq!(starts(&h).len(), 2, "{ended} {again}");
        let prompt = last_start(&h).prompt.unwrap();
        assert!(prompt.contains("表も直して"), "{prompt}");
        assert_eq!(sent_to(&h, &first, "表も直して"), 0, "二重に渡さない");
        let path = format!("/v2/sessions/{first}/queue");
        let left: QueuedMessageList = read(h.get(&path).await).await;
        assert!(left.messages.is_empty(), "{left:?}");
    }
}

/// 待ちが残ったまま続きがもう始まっていれば（始めたことを残す前に落ちたか、利用者が始めた）、重ねて始めず、
/// 前の会話を閉じる。
#[tokio::test]
async fn a_move_already_begun_only_closes_the_old_conversation() {
    let (h, app) = deck(TEAM_FIRST).await;
    let first = started(&h, &app, 1, "opus").await;
    stop_by_limit(&h, &first, "t1");
    let request = StartSessionRequest {
        target: BindingTarget::Track(TrackId(track_id(&h, 1).await)),
        ..start_request(SessionRole::Work, "by-user")
    };
    read::<SessionResponse>(h.post("/v2/sessions", &request).await).await;
    look(&h);
    assert_eq!(starts(&h).len(), 2);
    assert_eq!(closes(&h), std::slice::from_ref(&first));
    assert!(h.service.limit_moved(&first));
    assert_eq!(badge(&h, 1).await, None);
}

/// 利用者が、Issue #1 の作業で Codex の会話を開く。最初の文はない。
fn codex_opens(h: &Harness, state: SessionState) -> SessionId {
    let id = SessionId("by-codex".into());
    let DeckEvent::SessionUpdated(mut codex) = in_state(&id, state) else {
        unreachable!()
    };
    codex.provider = Provider::Codex;
    codex.role = Some(SessionRole::Work);
    codex.started_at = Some(h.clock.now());
    h.emit(vec![
        DeckEvent::SessionUpdated(codex),
        DeckEvent::BindingAdded(work_binding(1, &id)),
    ]);
    id
}

/// 手の空いた Codex が同じ作業を持っていれば、続きとはみなさず、重ねて始めもしない。枠が戻ったら、止まった会話で1回だけ
/// 続ける。dot が頼み直していれば、渡していないことを知らせる（#2171）。
#[tokio::test]
async fn an_idle_codex_sends_the_stopped_work_back_to_the_reset() {
    for case in ["待つ間", "前から", "頼み直したあと", "頼み直しの承認の前"] {
        let before = case == "前から";
        let asked_again = case == "頼み直したあと";
        let approved = case == "頼み直しの承認の前";
        let (h, app) = deck(TEAM_FIRST).await;
        h.runtime.0.lock().unwrap().sends_as_user = true;
        let first = started(&h, &app, 1, "opus").await;
        h.advance(60);
        if before {
            codex_opens(&h, SessionState::Idle);
            h.advance(60);
        }
        stop_by_limit(&h, &first, "t1");
        assert!(h.service.limit_moved(&first), "{case}");
        if asked_again {
            let session = limit(&h, RateLimitKind::Session, 3_600);
            let here = HostId(HERE.into());
            h.service.note_claude_account_limit(None, &here, session);
            let held = ask_start(&h, &app, 1, "sonnet").await;
            assert_eq!(held["status"], "waiting", "{held}");
        }
        let mut ask = None;
        if approved {
            set_mode(&h, DotWriteKind::StartSession, ApprovalMode::Manual, "ask").await;
            let held = ask_start(&h, &app, 1, "sonnet").await;
            assert_eq!(held["status"], "awaiting_approval", "{held}");
            let open = h.state().await.attention.into_iter();
            ask = open.map(|a| a.id).find(|id| id.0.starts_with("dot-write:"));
        }
        h.advance(1);
        if !before {
            codex_opens(&h, SessionState::Idle);
        }
        if approved {
            let refused = answer(&h, &ask.unwrap(), allow(), "yes").await;
            let error = error(refused, ApiErrorKind::Conflict).await;
            assert!(
                error.message.contains("Codex の会話が持っている"),
                "{error:?}"
            );
            assert!(h.service.limit_moved(&first), "待ちは残す");
        }
        look(&h);
        assert!(!h.service.limit_moved(&first), "{case}");
        assert_eq!((starts(&h).len(), closes(&h).len()), (1, 0), "{case}");
        assert_eq!(told(&h, "続けられませんでした"), 0, "{case}");
        let label = badge(&h, 1).await.unwrap();
        assert!(label.contains("戻ったら同じ会話で続ける"), "{case} {label}");
        let asked = || sent_to(&h, &first, "同じ会話で続けます");
        h.advance(3_600);
        assert_eq!(asked(), 0, "{case}");
        for _ in 0..4 {
            h.advance(600);
            look(&h);
        }
        assert_eq!((asked(), starts(&h).len()), (1, 1), "{case}");
        let undelivered = told(
            &h,
            "同じ作業を Codex の会話が持っているので、新しくは始めません",
        );
        assert_eq!(undelivered, usize::from(asked_again), "{case}");
        assert!(closes(&h).is_empty(), "{case}");
    }
}

/// Codex が動いている間は待ち、終われば次のアカウントで続ける。枠が戻ってからも、動いている間は続きを頼まない。
#[tokio::test]
async fn a_working_codex_only_delays_the_stopped_work() {
    for ends in [true, false] {
        let (h, app) = deck(TEAM_FIRST).await;
        h.runtime.0.lock().unwrap().sends_as_user = true;
        let first = started(&h, &app, 1, "opus").await;
        stop_by_limit(&h, &first, "t1");
        h.advance(1);
        let codex = codex_opens(&h, SessionState::Working);
        look(&h);
        assert!(h.service.limit_moved(&first));
        assert_eq!((starts(&h).len(), closes(&h).len()), (1, 0));
        let asked = || sent_to(&h, &first, "同じ会話で続けます");
        let mut now = h.state().await.sessions;
        let mut now = now.swap_remove(now.iter().position(|s| s.id == codex).unwrap());
        let mut turn = |state| {
            now.state = state;
            h.emit(vec![DeckEvent::SessionUpdated(now.clone())]);
        };
        if ends {
            turn(SessionState::Done);
            h.advance(180);
            look(&h);
            assert_eq!((starts(&h).len(), asked()), (2, 0));
            assert_eq!(closes(&h), [first]);
            continue;
        }
        turn(SessionState::Idle);
        look(&h);
        assert!(!h.service.limit_moved(&first));
        turn(SessionState::Working);
        h.advance(4_200);
        look(&h);
        assert_eq!(asked(), 0);
        turn(SessionState::Idle);
        for _ in 0..3 {
            h.advance(600);
            look(&h);
        }
        assert_eq!((starts(&h).len(), asked()), (1, 1));
    }
}

/// 待つ間に止まった会話へ届き、また枠切れで失敗した頼みは、次のアカウントも一時使えなかったときも、dot が
/// 頼み直したときも、新しい会話に渡る。
#[tokio::test]
async fn an_ask_that_failed_while_waiting_is_handed_over() {
    for again in [false, true] {
        let (h, app) = deck(TEAM_FIRST).await;
        let first = started(&h, &app, 1, "opus").await;
        h.emit(vec![said(&first, 101, MessageRole::User, "前からの頼み")]);
        h.advance(60);
        pause_bot(&h);
        stop_by_limit(&h, &first, "t1");
        look(&h);
        assert_eq!(starts(&h).len(), 1);
        h.advance(60);
        let asked = ConversationMessage {
            role: MessageRole::User,
            at: h.clock.now(),
            ..message(&first.0, 102, vec![text_block("待つ間の頼み")])
        };
        h.emit(vec![DeckEvent::MessageAppended(asked)]);
        // 続きの会話が使うはずのアカウントも、しばらく使えない。
        let here = HostId(HERE.into());
        let short = limit(&h, RateLimitKind::Session, 60);
        h.service.note_claude_account_limit(None, &here, short);
        fail_by_limit_again(&h, &first);
        h.advance(120);
        resume_bot(&h);
        if again {
            let done = ask_start(&h, &app, 1, "opus").await;
            assert_eq!(done["status"], "done", "{done}");
        }
        look(&h);
        assert_eq!(starts(&h).len(), 2);
        let prompt = last_start(&h).prompt.unwrap();
        assert_eq!(prompt.matches("待つ間の頼み").count(), 1, "{prompt}");
        // 枠切れを起こした頼みは、頼み直しにも添える（#1581）。
        assert_eq!(prompt.matches("前からの頼み").count(), 1, "{prompt}");
        assert_eq!(closes(&h), [first]);
    }
}

/// dot が頼み直した指示にも、枠切れを起こした、いちばん新しい頼みを添える（#1581）。済んだかは記録から分からない
/// ので、確かめるよう頼む。最初の指示しかなければ、何も添えない。
#[tokio::test]
async fn the_ask_that_hit_the_limit_goes_with_the_start_asked_again() {
    for (asked, waits) in [(false, false), (true, false), (true, true)] {
        let (h, app) = deck(TEAM_FIRST).await;
        let first = started(&h, &app, 1, "opus").await;
        if asked {
            h.emit(vec![
                said(&first, 101, MessageRole::User, "古い頼み"),
                said(&first, 102, MessageRole::User, "CI も直して"),
                said(&first, 103, MessageRole::Assistant, FULL),
            ]);
        }
        h.advance(60);
        stop_by_limit(&h, &first, "t1");
        if waits {
            let here = HostId(HERE.into());
            let short = limit(&h, RateLimitKind::Session, 60);
            h.service.note_claude_account_limit(None, &here, short);
        }
        let done = ask_start(&h, &app, 1, "sonnet").await;
        assert_eq!(done["status"], if waits { "waiting" } else { "done" });
        h.advance(180);
        look(&h);
        assert_eq!(starts(&h).len(), 2);
        let prompt = last_start(&h).prompt.unwrap();
        assert_eq!(prompt.contains("--- 頼み 1 ---\nCI も直して"), asked);
        assert_eq!(prompt.contains("済んだかを確かめて"), asked, "{prompt}");
        assert_eq!(prompt.contains("［前の会話"), asked, "{prompt}");
        assert!(!prompt.contains("古い頼み"), "{prompt}");
        assert_eq!(closes(&h), [first]);
    }
}

/// 控えたのが次のアカウントの会話に渡す全部の頼みでも、dot が頼み直した指示には、いちばん新しい頼みだけを添える
/// （#1581）。
#[tokio::test]
async fn what_was_read_for_the_move_is_not_used_for_the_start_asked_again() {
    let (h, app) = deck_with(TEAM_FIRST, 1, None).await;
    let first = started(&h, &app, 1, "opus").await;
    h.emit(vec![
        said(&first, 101, MessageRole::User, "古い頼み"),
        said(&first, 102, MessageRole::User, "CI も直して"),
    ]);
    h.advance(60);
    let other = SessionId("other".into());
    h.emit(vec![in_state(&other, SessionState::Working)]);
    stop_by_limit(&h, &first, "t1");
    look(&h);
    assert_eq!(starts(&h).len(), 1, "枠が空くまで始めない");
    h.emit(vec![in_state(&other, SessionState::Done)]);
    let done = ask_start(&h, &app, 1, "sonnet").await;
    assert_eq!(done["status"], "done", "{done}");
    let prompt = last_start(&h).prompt.unwrap();
    assert!(prompt.contains("--- 頼み 1 ---\nCI も直して"), "{prompt}");
    assert!(!prompt.contains("古い頼み"), "{prompt}");
}

/// 止まる直前の頼みが見つからないほど会話が長ければ、頼み直した指示に、そのことを書く（#1581）。
#[tokio::test]
async fn a_start_asked_again_says_when_the_last_ask_was_not_found() {
    let (h, app) = deck(TEAM_FIRST).await;
    let first = started(&h, &app, 1, "opus").await;
    let mut events = vec![said(&first, 100, MessageRole::User, "CI も直して")];
    events.extend((101..4_200).map(|seq| said(&first, seq, MessageRole::Assistant, "作業")));
    h.emit(events);
    h.advance(60);
    stop_by_limit(&h, &first, "t1");
    let done = ask_start(&h, &app, 1, "sonnet").await;
    assert_eq!(done["status"], "done", "{done}");
    let prompt = last_start(&h).prompt.unwrap();
    assert!(
        prompt.contains("止まる直前の頼みを見つけられませんでした"),
        "{prompt}"
    );
    assert!(!prompt.contains("CI も直して") && !prompt.contains("省きました"));
}

/// 始められずに待つ間は、見回りのたびに止まった会話の記録を読み直さない。Track の題は、変われば渡す指示も変わる。
/// 読めなかったときのものは控えない（#1581）。
#[tokio::test]
async fn the_record_is_not_read_again_while_the_move_waits() {
    for unreadable in [false, true] {
        let store = MemoryStore::default();
        let read_so_far = store.messages_read.clone();
        let fails = store.fail_message_reads.clone();
        let (h, app) = deck_over(store, TEAM_FIRST, 1, None).await;
        let first = started(&h, &app, 1, "opus").await;
        let mut events = vec![said(&first, 100, MessageRole::User, "表も直して")];
        events.extend((101..700).map(|seq| said(&first, seq, MessageRole::Assistant, "作業")));
        h.emit(events);
        // ほかの作業が、1つしかない枠を使っている。
        h.emit(vec![in_state(
            &SessionId("other".into()),
            SessionState::Working,
        )]);
        fails.store(unreadable, Ordering::SeqCst);
        stop_by_limit(&h, &first, "t1");
        look(&h);
        fails.store(false, Ordering::SeqCst);
        look(&h);
        let before = read_so_far.load(Ordering::SeqCst);
        look(&h);
        let read = read_so_far.load(Ordering::SeqCst) - before;
        assert!(read < 100, "{read}件を読み直した");
        assert_eq!(starts(&h).len(), 1, "枠が空くまで始めない");

        h.emit(vec![said(&first, 700, MessageRole::Assistant, "表の途中")]);
        h.emit(vec![in_state(
            &SessionId("other".into()),
            SessionState::Done,
        )]);
        look(&h);
        assert_eq!(starts(&h).len(), 2);
        let prompt = last_start(&h).prompt.unwrap();
        assert!(prompt.contains("--- 頼み 1 ---\n表も直して"), "{prompt}");
        assert!(
            prompt.contains("表の途中"),
            "控えたあとの返答も渡す: {prompt}"
        );
    }
}

fn fail_by_limit_again(h: &Harness, id: &SessionId) {
    h.emit(vec![in_state(id, SessionState::Working)]);
    stop_by_limit(h, id, "t2");
}

/// 待つ間に取り消した頼みは、新しい会話に渡さない。
#[tokio::test]
async fn a_cancelled_message_is_not_handed_over() {
    let (h, app) = deck(TEAM_FIRST).await;
    set_mode(&h, DotWriteKind::SendMessage, ApprovalMode::Auto, "send").await;
    let first = started(&h, &app, 1, "opus").await;
    stop_by_limit(&h, &first, "t1");
    h.runtime.0.lock().unwrap().no_room = true;
    let arguments = serde_json::json!({ "session": first.0, "text": "取り消す頼み" });
    let (is_error, text) = tool(&app, "project-p", "send_to_session", arguments).await;
    assert!(!is_error && text.contains("queued"), "{text}");
    // 並べ直した指示には、渡していない頼みも入る。
    fail_by_limit_again(&h, &first);
    let path = format!("/v2/sessions/{first}/queue");
    let left: QueuedMessageList = read(h.get(&path).await).await;
    assert_eq!(left.messages.len(), 1);
    for message in left.messages {
        h.service.cancel_queued_message(&message.id).unwrap();
    }
    h.runtime.0.lock().unwrap().no_room = false;
    look(&h);
    assert_eq!(starts(&h).len(), 2);
    let prompt = last_start(&h).prompt.unwrap();
    assert!(!prompt.contains("取り消す頼み"), "{prompt}");
}

/// 待つ間に、前からある会話が Track につながっただけでは、続きが始まったとみなさない。待ちをやめて dot に知らせ、
/// 止まった会話は閉じない。
#[tokio::test]
async fn an_older_conversation_is_not_taken_for_the_continuation() {
    let (h, app) = deck(TEAM_FIRST).await;
    let first = started(&h, &app, 1, "opus").await;
    let other = SessionId("other".into());
    h.emit(vec![in_state(&other, SessionState::Idle)]);
    h.advance(60);
    pause_bot(&h);
    stop_by_limit(&h, &first, "t1");
    look(&h);
    let bind = BindingRequest {
        binding: WorkBinding {
            target: BindingTarget::Track(TrackId(track_id(&h, 1).await)),
            session: other,
        },
        idempotency_key: key("bind"),
    };
    let _: WorkBinding = read(h.post("/v2/bindings", &bind).await).await;
    resume_bot(&h);
    look(&h);
    assert_eq!(starts(&h).len(), 1);
    assert!(closes(&h).is_empty());
    assert!(!h.service.limit_moved(&first));
    assert_eq!(told(&h, "Track に別の会話がつながった"), 1);
}

/// 止まった会話も落ちてから回すのをやめたら、そこへ送れとは言わず、渡せなかった頼みを dot に返す。
#[tokio::test]
async fn a_dropped_move_returns_the_undelivered_message() {
    let (h, app) = deck(TEAM_FIRST).await;
    set_mode(&h, DotWriteKind::SendMessage, ApprovalMode::Auto, "send").await;
    let first = started(&h, &app, 1, "opus").await;
    stop_by_limit(&h, &first, "t1");
    h.runtime.0.lock().unwrap().no_room = true;
    let arguments = serde_json::json!({ "session": first.0, "text": "表も直して" });
    let (is_error, text) = tool(&app, "project-p", "send_to_session", arguments).await;
    assert!(!is_error && text.contains("queued"), "{text}");
    h.emit(vec![in_state(&first, SessionState::Failed)]);
    let here = HostId(HERE.into());
    let weekly = limit(&h, RateLimitKind::Weekly, 86_400);
    h.service.note_claude_account_limit(None, &here, weekly);
    look(&h);
    assert_eq!(starts(&h).len(), 1);
    h.runtime.0.lock().unwrap().no_room = false;
    look(&h);
    h.advance(60);
    look(&h);
    // bot も同じ枠なので、知らせは戻るまで待つ。
    let returned = "渡せなかった頼み:\n表も直して";
    let kept = kept_for_dot(&h, returned).await;
    assert_eq!((told(&h, returned), kept), (0, 1));
    assert_eq!(kept_for_dot(&h, "止まった会話は残っています").await, 0);
    h.advance(86_460);
    look(&h);
    assert_eq!(told(&h, returned), 1);
    assert_eq!(told(&h, "止まった会話は残っています"), 0);
}

/// 回すのを待つ会話が、渡せない頼みを残したまま終わっている。
async fn ended_with_a_message(app: &Router, h: &Harness) -> SessionId {
    set_mode(h, DotWriteKind::SendMessage, ApprovalMode::Auto, "send").await;
    let first = started(h, app, 1, "opus").await;
    stop_by_limit(h, &first, "t1");
    h.runtime.0.lock().unwrap().no_room = true;
    let arguments = serde_json::json!({ "session": first.0, "text": "表も直して" });
    let (is_error, text) = tool(app, "project-p", "send_to_session", arguments).await;
    assert!(!is_error && text.contains("queued"), "{text}");
    h.emit(vec![in_state(&first, SessionState::Failed)]);
    h.runtime.0.lock().unwrap().no_room = false;
    first
}

/// 終わった会話に残った頼みは、始めるのをやめたわけによらず、頼んだ dot に1回だけ返す（#1581 の3・4）。
#[tokio::test]
async fn a_message_left_in_the_ended_conversation_is_returned_when_the_move_is_dropped() {
    for case in [
        "利用者が自動の開始に替えた",
        "利用者が別に始めた",
        "Track から外した",
        "別の Track に付け替えた",
        "別の Issue に付け替えた",
        "頼み直しが断られた",
        "頼み直したあと、別の会話がつながった",
        "頼み直したあと、利用者がやめた",
    ] {
        let (h, app) = deck(TEAM_FIRST).await;
        h.trick_titles();
        let track = TrackId(track_id(&h, 1).await);
        let other = SessionId("other".into());
        h.emit(vec![in_state(&other, SessionState::Idle)]);
        h.advance(60);
        let first = ended_with_a_message(&app, &h).await;
        if case.starts_with("頼み直したあと") {
            let session = limit(&h, RateLimitKind::Session, 3_600);
            h.service
                .note_claude_account_limit(None, &HostId(HERE.into()), session);
            let held = ask_start(&h, &app, 1, "opus").await;
            assert_eq!(held["status"], "waiting", "{case}: {held}");
        }
        match case {
            "利用者が自動の開始に替えた" => {
                let after = SetTrackAfterRequest {
                    after: vec![TrackId(track_id(&h, 2).await)],
                    auto_start: true,
                    prompt: Some("2 のあとで".into()),
                    idempotency_key: key("after"),
                };
                let path = format!("/v2/tracks/{track}/after");
                let _: Track = read(h.post(&path, &after).await).await;
            }
            "利用者が別に始めた" => {
                let request = StartSessionRequest {
                    target: BindingTarget::Track(track.clone()),
                    ..start_request(SessionRole::Work, "by-user")
                };
                let _: SessionResponse = read(h.post("/v2/sessions", &request).await).await;
            }
            "Track から外した" | "別の Track に付け替えた" => {
                h.emit(vec![DeckEvent::BindingRemoved(WorkBinding {
                    target: BindingTarget::Track(track.clone()),
                    session: first.clone(),
                })]);
                if case != "Track から外した" {
                    h.emit(vec![DeckEvent::BindingAdded(WorkBinding {
                        target: BindingTarget::Track(TrackId(track_id(&h, 2).await)),
                        session: first.clone(),
                    })]);
                }
            }
            "別の Issue に付け替えた" => {
                h.emit(vec![
                    DeckEvent::BindingRemoved(work_binding(1, &first)),
                    DeckEvent::BindingAdded(work_binding(2, &first)),
                ]);
            }
            "頼み直しが断られた" => {
                h.runtime.0.lock().unwrap().fake.fail_start = true;
                let arguments = serde_json::json!({ "track": track, "prompt": "始め直す" });
                let (is_error, text) =
                    tool(&app, "project-p", "start_track_session", arguments).await;
                assert!(is_error, "{case}: {text}");
                h.runtime.0.lock().unwrap().fake.fail_start = false;
            }
            "頼み直したあと、別の会話がつながった" => {
                h.emit(vec![DeckEvent::BindingAdded(WorkBinding {
                    target: BindingTarget::Track(track.clone()),
                    session: other,
                })]);
            }
            _ => {
                set_mode(&h, DotWriteKind::StartSession, ApprovalMode::Manual, "ask").await;
                look(&h);
                let open = h.state().await.attention;
                let ask = open.iter().find(|a| a.id.0.starts_with("start-wait:"));
                let no = AttentionAnswer::Choice(ChoiceAnswer {
                    indexes: vec![1],
                    edits: None,
                    reason: None,
                });
                let answered = answer(&h, &ask.unwrap().id, no, "no").await;
                assert!(answered.status().is_success(), "{case}");
            }
        }
        let before = starts(&h).len();
        for _ in 0..3 {
            look(&h);
            h.advance(60);
        }
        assert_eq!(starts(&h).len(), before, "{case}: 始めない");
        let mark = "渡せなかった頼み:\n表も直して";
        // 頼み直したときは bot の枠も切れているので、知らせは戻るまで待つ。
        if case.starts_with("頼み直したあと") {
            let kept = kept_for_dot(&h, mark).await;
            assert_eq!((told(&h, mark), kept), (0, 1), "{case}");
            h.advance(3_600);
            look(&h);
        }
        let returned = told(&h, mark);
        assert_eq!(returned, 1, "{case}: {:?}", h.sent());
        h.assert_told_titles_inside(mark);
    }
}

fn work_binding(issue: u32, session: &SessionId) -> WorkBinding {
    WorkBinding {
        target: BindingTarget::Work(work_ref(issue)),
        session: session.clone(),
    }
}

/// Done に入れるか採用を外したとき、残った頼みは、取り消したとも（#1709）返したとも、合わせて1回だけ知らせる。会話が
/// ほかの作業も持っていて #1709 が取り消さないときも、黙って消さない（#1581）。
#[tokio::test]
async fn a_message_left_when_the_work_is_done_is_told_once() {
    for column in [Column::Done, Column::Idea] {
        for shared in [false, true] {
            let (h, app) = deck(TEAM_FIRST).await;
            let first = ended_with_a_message(&app, &h).await;
            if shared {
                h.emit(vec![DeckEvent::BindingAdded(WorkBinding {
                    target: BindingTarget::Track(TrackId(track_id(&h, 2).await)),
                    session: first,
                })]);
            }
            let track = TrackId(track_id(&h, 1).await);
            crate::attention_stale::move_to(&h, &track, column, "away").await;
            for _ in 0..3 {
                look(&h);
                h.advance(60);
            }
            assert_eq!(starts(&h).len(), 1, "{column:?} {shared}");
            assert_eq!(told(&h, "表も直して"), 1, "{column:?} {shared}");
        }
    }
}

/// Deck が始めた続きには、残った頼みを入れてあるので、もう始まっていたと気付いても返さない。
#[tokio::test]
async fn a_message_given_to_the_begun_continuation_is_not_returned() {
    let (h, app) = deck(TEAM_FIRST).await;
    let first = ended_with_a_message(&app, &h).await;
    h.advance(1);
    let to = started(&h, &app, 2, "opus").await;
    let on = |issue: &str, session: &SessionId| WorkBinding {
        target: BindingTarget::Track(TrackId(issue.into())),
        session: session.clone(),
    };
    let (one, two) = (track_id(&h, 1).await, track_id(&h, 2).await);
    h.emit(vec![
        DeckEvent::BindingRemoved(on(&two, &to)),
        DeckEvent::BindingRemoved(work_binding(2, &to)),
        DeckEvent::BindingAdded(on(&one, &to)),
        DeckEvent::BindingAdded(work_binding(1, &to)),
    ]);
    for _ in 0..3 {
        look(&h);
        h.advance(60);
    }
    assert_eq!((starts(&h).len(), closes(&h)), (2, vec![first]));
    assert_eq!(told(&h, "渡せなかった頼み"), 0, "{:?}", h.sent());
}

/// 止まった会話が残っていれば、頼みはその会話の列に残るので、渡せなかったとは言わない。
#[tokio::test]
async fn a_message_that_stays_with_the_conversation_is_not_returned() {
    let (h, app) = deck(TEAM_FIRST).await;
    set_mode(&h, DotWriteKind::SendMessage, ApprovalMode::Auto, "send").await;
    let first = started(&h, &app, 1, "opus").await;
    stop_by_limit(&h, &first, "t1");
    h.runtime.0.lock().unwrap().no_room = true;
    let arguments = serde_json::json!({ "session": first.0, "text": "表も直して" });
    let (is_error, text) = tool(&app, "project-p", "send_to_session", arguments).await;
    assert!(!is_error && text.contains("queued"), "{text}");
    let after = SetTrackAfterRequest {
        after: vec![TrackId(track_id(&h, 2).await)],
        auto_start: true,
        prompt: Some("2 のあとで".into()),
        idempotency_key: key("after"),
    };
    let path = format!("/v2/tracks/{}/after", track_id(&h, 1).await);
    let _: Track = read(h.post(&path, &after).await).await;
    // 渡せないまま時間がたっても、待ちをやめたときに言わない。
    for _ in 0..12 {
        h.advance(60);
        look(&h);
    }
    let path = format!("/v2/sessions/{first}/queue");
    let left: QueuedMessageList = read(h.get(&path).await).await;
    assert_eq!(left.messages.len(), 1);
    // bot に送れるようになっても、届かない。
    h.runtime.0.lock().unwrap().no_room = false;
    for _ in 0..12 {
        h.advance(60);
        look(&h);
    }
    assert_eq!(told(&h, "渡せなかった頼み"), 0, "{:?}", h.sent());
}

/// 記録が長くて最初まで読まなかったときも、省いたことを書く。
#[tokio::test]
async fn a_long_record_says_that_older_asks_may_be_missing() {
    let (h, app) = deck(TEAM_FIRST).await;
    let first = started(&h, &app, 1, "opus").await;
    let mut events = vec![said(&first, 100, MessageRole::User, "古い頼み")];
    events.extend((101..4_200).map(|seq| said(&first, seq, MessageRole::Assistant, "作業")));
    events.push(said(&first, 4_200, MessageRole::User, "新しい頼み"));
    h.emit(events);
    stop_by_limit(&h, &first, "t1");
    look(&h);
    let prompt = last_start(&h).prompt.unwrap();
    assert!(prompt.contains("新しい頼み") && !prompt.contains("--- 頼み 2 ---"));
    assert!(prompt.contains("古い頼みは省きました"));
}

/// 枠が埋まって続きを始められない間、止まりの見張りは「作業が動いていない」と知らせない（#1581）。空けば始まる。
#[tokio::test]
async fn a_move_that_waits_is_not_told_as_a_stall() {
    let (h, app) = deck_with(TEAM_FIRST, 1, None).await;
    let first = started(&h, &app, 1, "opus").await;
    let track = TrackId(track_id(&h, 1).await);
    crate::attention_stale::move_to(&h, &track, Column::InProgress, "wip").await;
    h.advance(300);
    let request = StartSessionRequest {
        target: BindingTarget::Track(TrackId(track_id(&h, 2).await)),
        ..start_request(SessionRole::Work, "by-user")
    };
    pause_bot(&h);
    stop_by_limit(&h, &first, "t1");
    let other = read::<SessionResponse>(h.post("/v2/sessions", &request).await).await;
    let other = other.session.id;
    h.emit(vec![in_state(&other, SessionState::Working)]);
    resume_bot(&h);
    for _ in 0..30 {
        h.advance(300);
        h.service.watch_stalls().unwrap();
        look(&h);
    }
    assert_eq!(starts(&h).len(), 2, "空くまで待つ");
    assert!(badge(&h, 1).await.is_some(), "待っていることは見える");
    assert_eq!(told(&h, "作業が動いていません"), 0);
    let open = h.state().await.attention;
    assert!(open.is_empty(), "{open:?}");

    h.emit(vec![in_state(&other, SessionState::Done)]);
    look(&h);
    assert_eq!(starts(&h).len(), 3);
    assert_eq!(closes(&h), [first]);
}

/// 失敗が続いて止めている Track の作業は、次のアカウントにも回さず、利用者が再開したら回す（#1052）。枠切れは失敗に
/// 数えないが、サブエージェントの別のモデルの枠が切れたターンの失敗は数える。
#[tokio::test]
async fn work_of_a_stopped_track_is_moved_only_after_the_user_resumes_it() {
    let (h, app) = deck(TEAM_FIRST).await;
    let first = started(&h, &app, 1, "opus").await;
    fail(&h, &first, "t1");
    fail(&h, &first, "t2");
    let other = limit(&h, RateLimitKind::Sonnet, 3_600);
    signal(&h, &first, "t3", LimitSignal::Hit(other));
    fail(&h, &first, "t3");
    stop_by_limit(&h, &first, "t4");
    look(&h);
    assert_eq!(starts(&h).len(), 1);
    let asks = h.state().await.attention;
    let ask = asks.iter().find(|a| a.id.0.starts_with("track-attempts:"));
    let ask = ask.expect("止めて聞く");
    assert!(ask.ask.contains("3回続いた"), "{}", ask.ask);
    let resume = AttentionAnswer::Choice(ChoiceAnswer {
        indexes: vec![0],
        edits: None,
        reason: None,
    });
    let answered = answer(&h, &ask.id, resume, "resume").await;
    assert_eq!(answered.status(), StatusCode::OK);
    look(&h);
    assert_eq!(starts(&h).len(), 2);
    assert_eq!(account_of(&last_start(&h)), "default");
    // bot には、重ねて始めるよう頼まない（#1593）。
    let dots = h.service.coordinators().unwrap().coordinators;
    if let Some(dot) = dots.into_iter().find_map(|dot| dot.session) {
        h.owned_state(&dot, SessionState::Idle, SessionRole::Coordinator);
    }
    h.service.tick_coordinators();
    assert_eq!(told(&h, "進むもの: 順番を待っている開始。"), 1);
    assert_eq!(told(&h, "send_to_session で続けてください"), 0);
}

/// 枠切れの続きには、前の会話の中身をもう渡しているので、前の失敗のわけは重ねない。bot が新しく頼んだら添える（#1031）。
#[tokio::test]
async fn the_continuation_does_not_repeat_earlier_failures() {
    const PAST: &str = "前の会話が失敗したわけ";
    let (h, app) = deck(r#"["team", "default", "personal"]"#).await;
    let first = started(&h, &app, 1, "opus").await;
    fail(&h, &first, "t0");
    h.emit(vec![in_state(&first, SessionState::Working)]);
    stop_by_limit(&h, &first, "t1");
    look(&h);
    assert_eq!(starts(&h).len(), 2);
    let prompt = last_start(&h).prompt.unwrap();
    assert!(
        prompt.contains("途中で止まりました") && !prompt.contains(PAST),
        "{prompt}"
    );
    h.emit(vec![in_state(&last_session(&h), SessionState::Failed)]);
    h.advance(180);
    started(&h, &app, 1, "opus").await;
    assert!(last_start(&h).prompt.unwrap().contains(PAST));
}
