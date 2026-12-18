//! Deck 内 bot の一時停止（#773、設計書 v3.2 §7）の確認。サービスの入口（`Service::bot_command`）と HTTP を通す。

use deck_service::BotActor;

use crate::common::*;

const PATH: &str = "/v2/bot-control";

fn owner() -> BotActor {
    BotActor::Owner("deck".into())
}

fn command(op: BotOperation, request_id: &str, revision: i64) -> BotControlCommand {
    BotControlCommand {
        op,
        request_id: request_id.into(),
        expected_revision: revision,
        stop_generation: None,
        reason: None,
        note: None,
        handoff_mode: None,
        scopes: Vec::new(),
        handoff_id: None,
        operation_id: None,
        hold_id: None,
        execution_id: None,
        execution_generation: None,
        run_id: None,
        run_attempt: None,
        approval_id: None,
        approval_kind: None,
        evidence_ref: None,
        link: None,
        confirm: false,
        grant_operation: None,
        subject: None,
    }
}

fn pause_none(request_id: &str, revision: i64) -> BotControlCommand {
    BotControlCommand {
        handoff_mode: Some(BotHandoffMode::Without),
        ..command(BotOperation::Pause, request_id, revision)
    }
}

fn run(h: &Harness, c: BotControlCommand) -> Result<BotControlResponse, ApiError> {
    h.service.bot_command(&owner(), "web", c)
}

/// 停止を受け付けたあと、確認対象がなければ進行で Paused に確定する。
fn pause_to_paused(h: &Harness) -> BotControlStatus {
    let status = run(h, pause_none("p1", 0)).unwrap().status;
    assert_eq!(status.phase, BotPhase::Pausing);
    h.service.bot_drive().unwrap();
    h.service.bot_status().unwrap()
}

#[tokio::test]
async fn a_fresh_service_is_running_and_the_status_is_readable() {
    let h = harness();
    let status: BotControlStatus = read(h.get(PATH).await).await;
    assert_eq!(status.phase, BotPhase::Running);
    assert!(!status.external_work_ready);
    assert!(h.service.bot_running());
}

#[tokio::test]
async fn http_mutation_needs_an_authenticated_owner() {
    // 試験の harness はトークンを設定しない構成なので、変更操作は受けない（認証のない要求を所有者にしない）。
    let h = harness();
    error(
        h.post(PATH, &pause_none("p1", 0)).await,
        ApiErrorKind::Forbidden,
    )
    .await;
    assert!(h.service.bot_running());
}

#[tokio::test]
async fn pause_requires_an_explicit_mode_and_registered_needs_scopes() {
    let h = harness();
    // 省略は none に解釈しない。
    let missing = command(BotOperation::Pause, "p1", 0);
    assert_eq!(run(&h, missing).unwrap_err().kind, ApiErrorKind::Invalid);
    // registered で範囲が空なら断る。
    let empty = BotControlCommand {
        handoff_mode: Some(BotHandoffMode::Registered),
        ..command(BotOperation::Pause, "p2", 0)
    };
    assert_eq!(run(&h, empty).unwrap_err().kind, ApiErrorKind::Invalid);
    // 断ったあとも、フェンス・世代は変わらない。
    assert!(h.service.bot_running());
    assert_eq!(h.service.bot_status().unwrap().generation, 0);
}

#[tokio::test]
async fn pause_closes_the_fence_and_reaches_paused_without_live_work() {
    let h = harness();
    let status = pause_to_paused(&h);
    assert_eq!(status.phase, BotPhase::Paused);
    assert!(!h.service.bot_running());
    // none は外部作業開始可を出さない。
    assert!(!status.external_work_ready);
    assert_eq!(status.reason.as_deref(), Some(BOT_PAUSE_DEFAULT_REASON));
    // 停止中も閲覧はできる。
    let shown: BotControlStatus = read(h.get(PATH).await).await;
    assert_eq!(shown.phase, BotPhase::Paused);
}

#[tokio::test]
async fn a_stale_revision_is_a_conflict_and_the_same_request_returns_the_same_result() {
    let h = harness();
    let first = run(&h, pause_none("p1", 0)).unwrap();
    // 同じ要求 ID・同じ内容の再送は、最初の結果を返すだけ。
    let again = run(&h, pause_none("p1", 0)).unwrap();
    assert_eq!(first, again);
    // 別の内容を同じ要求 ID に載せ替えない。
    let other = BotControlCommand {
        reason: Some("別の理由".into()),
        ..pause_none("p1", 0)
    };
    assert_eq!(run(&h, other).unwrap_err().kind, ApiErrorKind::Invalid);
    // 古い版の別操作は競合として断る。
    let stale = run(&h, command(BotOperation::CancelPause, "c1", 0)).unwrap_err();
    assert_eq!(stale.kind, ApiErrorKind::Conflict);
}

#[tokio::test]
async fn none_resume_needs_an_explicit_confirmation_and_opens_a_new_generation() {
    let h = harness();
    let paused = pause_to_paused(&h);
    let generation = paused.generation;
    let revision = paused.revision;
    // 外部作業・引き渡しがないことの明示確認がなければ再開しない。
    let unconfirmed = command(BotOperation::Resume, "r1", revision);
    assert_eq!(
        run(&h, unconfirmed).unwrap_err().kind,
        ApiErrorKind::Invalid
    );
    assert!(!h.service.bot_running());
    let confirmed = BotControlCommand {
        confirm: true,
        ..command(BotOperation::Resume, "r2", revision)
    };
    let status = run(&h, confirmed).unwrap().status;
    assert_eq!(status.phase, BotPhase::Running);
    assert!(status.generation > generation);
    assert!(h.service.bot_running());
}

#[tokio::test]
async fn cancel_pause_returns_to_running_with_a_new_generation_and_an_audit() {
    let h = harness();
    let pausing = run(&h, pause_none("p1", 0)).unwrap().status;
    assert_eq!(pausing.phase, BotPhase::Pausing);
    // 引き渡しを始めていないという確認と、停止世代が要る。
    let unconfirmed = BotControlCommand {
        stop_generation: Some(pausing.generation),
        ..command(BotOperation::CancelPause, "c1", pausing.revision)
    };
    assert_eq!(
        run(&h, unconfirmed).unwrap_err().kind,
        ApiErrorKind::Invalid
    );
    let wrong_generation = BotControlCommand {
        confirm: true,
        stop_generation: Some(pausing.generation + 7),
        ..command(BotOperation::CancelPause, "c2", pausing.revision)
    };
    assert_eq!(
        run(&h, wrong_generation).unwrap_err().kind,
        ApiErrorKind::Conflict
    );
    let cancel = BotControlCommand {
        confirm: true,
        stop_generation: Some(pausing.generation),
        ..command(BotOperation::CancelPause, "c3", pausing.revision)
    };
    let status = run(&h, cancel).unwrap().status;
    assert_eq!(status.phase, BotPhase::Running);
    assert!(status.generation > pausing.generation);
    assert!(h.service.bot_running());
}

#[tokio::test]
async fn an_operator_without_a_grant_cannot_pause_and_never_cancels() {
    let h = harness();
    let operator = BotActor::Operator("ops".into());
    let denied = h
        .service
        .bot_command(&operator, "cli", pause_none("p1", 0))
        .unwrap_err();
    assert_eq!(denied.kind, ApiErrorKind::Forbidden);
    assert!(h.service.bot_running());
    // 所有者が pause だけを許可しても、取消・回収承認の発行は運用管理者にはできない。
    let pausing = run(&h, pause_none("p2", 0)).unwrap().status;
    let cancel = BotControlCommand {
        confirm: true,
        stop_generation: Some(pausing.generation),
        ..command(BotOperation::CancelPause, "c1", pausing.revision)
    };
    assert_eq!(
        h.service
            .bot_command(&operator, "cli", cancel)
            .unwrap_err()
            .kind,
        ApiErrorKind::Forbidden
    );
}

/// 停止中は、利用者の発言でも統括 bot（Coordinator）のプロセスを新しく起こさない。
async fn assert_no_coordinator_launch(h: &Harness) {
    let _ = h
        .post("/v2/coordinators/global/messages", &say("相談", "c1"))
        .await;
    assert!(
        h.launched()
            .iter()
            .all(|spec| spec.role != SessionRole::Coordinator),
        "停止中に統括 bot が起動された"
    );
}

#[tokio::test]
async fn the_fence_refuses_new_coordinator_launches_and_a_resume_reopens_it() {
    let h = harness();
    let status = pause_to_paused(&h);
    // 停止中は統括 bot を新しく起動しない。
    assert_no_coordinator_launch(&h).await;
    // 作業用・会話用のセッション（利用者起点）は止めない。
    h.start(SessionRole::Work, "w").await;
    let resume = BotControlCommand {
        confirm: true,
        ..command(BotOperation::Resume, "r1", status.revision)
    };
    run(&h, resume).unwrap();
    assert!(h.service.bot_running());
}

#[tokio::test]
async fn read_only_status_is_not_a_mutation_and_the_audit_keeps_the_reason() {
    let h = harness();
    let pause = BotControlCommand {
        reason: Some("外部エージェント作業".into()),
        note: Some("Codex が実装する".into()),
        ..pause_none("p1", 0)
    };
    let status = run(&h, pause).unwrap().status;
    assert_eq!(status.reason.as_deref(), Some("外部エージェント作業"));
    assert_eq!(status.note.as_deref(), Some("Codex が実装する"));
    assert_eq!(status.origin.as_deref(), Some("web"));
    assert_eq!(status.actor.as_deref(), Some("owner:deck"));
    // GET を繰り返しても状態は変わらない。
    let a: BotControlStatus = read(h.get(PATH).await).await;
    let b: BotControlStatus = read(h.get(PATH).await).await;
    assert_eq!(a.revision, b.revision);
}

/// `/mcp-duet` の `bot_control_status` を呼ぶ。`bearer` は `Authorization: Bearer` に載せる。
async fn mcp_status(h: &Harness, bearer: Option<&str>) -> (bool, String) {
    let app = mcp_router(h.service.clone());
    let body = serde_json::json!({
        "jsonrpc": "2.0", "id": 1, "method": "tools/call",
        "params": { "name": "bot_control_status", "arguments": {} },
    });
    let mut request = Request::post(DUET_MCP_PATH)
        .header(header::HOST, "127.0.0.1:5000")
        .header(header::CONTENT_TYPE, "application/json");
    if let Some(token) = bearer {
        request = request.header(header::AUTHORIZATION, format!("Bearer {token}"));
    }
    let reply: serde_json::Value = read(
        app.oneshot(request.body(Body::from(body.to_string())).unwrap())
            .await
            .unwrap(),
    )
    .await;
    let result = &reply["result"];
    (
        result["isError"].as_bool().unwrap(),
        result["content"][0]["text"].as_str().unwrap().to_string(),
    )
}

#[tokio::test]
async fn the_mcp_status_read_needs_an_owner_issued_delegation() {
    let h = harness();
    // 委任なし・でたらめなトークンは断り、判断待ちも起票しない。
    let (denied, _) = mcp_status(&h, None).await;
    assert!(denied);
    let (denied, _) = mcp_status(&h, Some("nope")).await;
    assert!(denied);
    assert!(h.state().await.attention.is_empty());

    let issued = run(&h, command(BotOperation::IssueReadDelegation, "d1", 0)).unwrap();
    let token = issued.issued_token.clone().unwrap();
    let (is_error, text) = mcp_status(&h, Some(&token)).await;
    assert!(!is_error, "{text}");
    assert!(text.contains("running"), "{text}");
    // 読むだけで、状態の版は動かない。
    assert_eq!(
        h.service.bot_status().unwrap().revision,
        issued.status.revision
    );

    // 15 分ちょうどで失効（更新なし）。
    h.clock
        .0
        .fetch_add(15 * 60 - 1, std::sync::atomic::Ordering::SeqCst);
    assert!(!mcp_status(&h, Some(&token)).await.0);
    h.clock.0.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
    assert!(
        mcp_status(&h, Some(&token)).await.0,
        "now >= expires_at は拒否"
    );
}

#[tokio::test]
async fn a_revoked_delegation_and_a_non_owner_issue_are_refused() {
    let h = harness();
    let issued = run(&h, command(BotOperation::IssueReadDelegation, "d1", 0)).unwrap();
    let token = issued.issued_token.clone().unwrap();
    assert!(!mcp_status(&h, Some(&token)).await.0);
    let revoke = BotControlCommand {
        approval_id: issued.issued_id.clone(),
        ..command(BotOperation::RevokeReadDelegation, "d2", 0)
    };
    run(&h, revoke).unwrap();
    assert!(mcp_status(&h, Some(&token)).await.0);
    // 運用管理者は委任を発行できない。
    let operator = BotActor::Operator("ops".into());
    let denied = h
        .service
        .bot_command(
            &operator,
            "web",
            command(BotOperation::IssueReadDelegation, "d3", 0),
        )
        .unwrap_err();
    assert_eq!(denied.kind, ApiErrorKind::Forbidden);
}

#[tokio::test]
async fn paused_survives_a_real_restart_and_an_active_fence_is_not_overwritten() {
    let dir = tempfile::tempdir().unwrap();
    let location = StoreLocation {
        database: dir.path().join("deck.sqlite3"),
        backup_dir: dir.path().join("backups"),
    };
    let generation = {
        let h = harness_with(SqliteStore::open(location.clone()).unwrap());
        let status = pause_to_paused(&h);
        assert_eq!(status.phase, BotPhase::Paused);
        status.generation
    };
    // サービスを作り直しても Paused のまま（Running で上書きしない）。
    let h = harness_with(SqliteStore::open(location).unwrap());
    let status = h.service.bot_status().unwrap();
    assert_eq!(status.phase, BotPhase::Paused);
    assert_eq!(status.generation, generation);
    assert!(!h.service.bot_running());
    assert_no_coordinator_launch(&h).await;
}
