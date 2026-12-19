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

// ---- 修正ラウンド1（Astra 実装レビューの P1） ----

const TOKEN: &str = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";
const ALICE: &str = "alice@example.com";

/// トークンと Tailscale の利用者（alice）の両方を許す harness。
fn guarded() -> Harness {
    let h = harness();
    h.service
        .enable_api_token(deck_service::ApiToken::new(TOKEN).unwrap())
        .unwrap();
    h.service
        .enable_tailscale_identity(deck_service::TailscaleIdentity::new(&[ALICE.into()], false))
        .unwrap();
    h
}

/// `command` を POST する。`as_owner` ならトークン、そうでなければ Tailscale の見出し（Serve → 入口経由）。
async fn post_as(h: &Harness, command: &BotControlCommand, as_owner: bool) -> Response {
    let mut request = Request::post(PATH).header(header::CONTENT_TYPE, "application/json");
    if as_owner {
        request = request.header(header::AUTHORIZATION, format!("Bearer {TOKEN}"));
    } else {
        request = request.header("Tailscale-User-Login", ALICE);
    }
    let mut request = request
        .body(Body::from(serde_json::to_vec(command).unwrap()))
        .unwrap();
    if !as_owner {
        let client = deck_service::ClientAddr::relayed(
            "127.0.0.1:40000".parse().unwrap(),
            "127.0.0.1:50000".parse().unwrap(),
        );
        request
            .extensions_mut()
            .insert(axum::extract::ConnectInfo(client));
    }
    h.raw(request).await
}

/// HTTP は、認証した主体をそのまま渡す。トークンは所有者、Tailscale の見出しだけの要求は運用管理者で、
/// 所有者限定の操作（取消・承認や grant の発行）はできず、許された操作の監査には運用者が記録される。
#[tokio::test]
async fn http_passes_the_authenticated_principal_so_an_operator_is_not_the_owner() {
    let h = guarded();
    // 運用者（grant なし）は pause もできない。
    error(
        post_as(&h, &pause_none("p1", 0), false).await,
        ApiErrorKind::Forbidden,
    )
    .await;
    assert!(h.service.bot_running());

    // 所有者（トークン）が、alice に pause だけを許す。
    let grant = BotControlCommand {
        subject: Some(ALICE.into()),
        grant_operation: Some("pause".into()),
        ..command(BotOperation::IssueGrant, "g1", 0)
    };
    let granted: BotControlResponse = read(post_as(&h, &grant, true).await).await;
    assert!(granted.issued_id.is_some());

    // 運用者は grant の範囲（pause）だけでき、監査に運用者として残る（所有者にならない）。
    // 引き渡しを伴う停止にして、背景の進行で Paused に確定しないようにする（取消を試すため）。
    let registered = BotControlCommand {
        handoff_mode: Some(BotHandoffMode::Registered),
        scopes: vec![BotScope {
            kind: BotScopeKind::RepoAll,
            repo: Some("example/project-deck".into()),
            partition: None,
        }],
        ..command(BotOperation::Pause, "p2", 0)
    };
    let paused: BotControlResponse = read(post_as(&h, &registered, false).await).await;
    assert_eq!(paused.status.phase, BotPhase::Pausing);
    assert_eq!(
        paused.status.actor.as_deref(),
        Some("operator:alice@example.com")
    );
    // 背景の進行が Paused に確定するのを待つ（確定後は状態が動かない）。
    let deadline = std::time::Instant::now() + Duration::from_secs(10);
    while h.service.bot_status().unwrap().phase != BotPhase::Paused {
        assert!(std::time::Instant::now() < deadline, "Paused にならない");
        std::thread::sleep(Duration::from_millis(20));
    }
    let settled = h.service.bot_status().unwrap();
    let revision = settled.revision;

    // 所有者限定の操作（停止取消・承認／grant／委任の発行・回収）は、運用者では実行できず、状態も動かない。
    let cancel = BotControlCommand {
        confirm: true,
        stop_generation: Some(settled.generation),
        ..command(BotOperation::CancelPause, "c1", revision)
    };
    let issue_approval = BotControlCommand {
        approval_kind: Some(BotApprovalKind::ForceTerminate),
        execution_id: Some("exec".into()),
        execution_generation: Some(1),
        ..command(BotOperation::IssueApproval, "a1", revision)
    };
    let issue_grant = BotControlCommand {
        subject: Some(ALICE.into()),
        grant_operation: Some("force_terminate".into()),
        ..command(BotOperation::IssueGrant, "g2", revision)
    };
    let issue_delegation = command(BotOperation::IssueReadDelegation, "d1", revision);
    for denied in [cancel, issue_approval, issue_grant, issue_delegation] {
        error(post_as(&h, &denied, false).await, ApiErrorKind::Forbidden).await;
    }
    // 回収（強制終了）は、所有者が運用者へ force_terminate の grant を発行していない限り通らない。
    let force = BotControlCommand {
        approval_id: Some("approval-x".into()),
        execution_id: Some("exec".into()),
        execution_generation: Some(1),
        ..command(BotOperation::ForceTerminate, "f1", revision)
    };
    error(post_as(&h, &force, false).await, ApiErrorKind::Forbidden).await;
    let after = h.service.bot_status().unwrap();
    assert_eq!(after.phase, BotPhase::Paused);
    assert_eq!(after.revision, revision, "拒否された操作が状態を動かした");

    // 同じ委任の発行でも、所有者（トークン）は通る。
    let issued: BotControlResponse = read(
        post_as(
            &h,
            &command(BotOperation::IssueReadDelegation, "d2", revision),
            true,
        )
        .await,
    )
    .await;
    assert!(issued.issued_token.is_some());
}

/// 再起動で連番が 0 に戻っても、承認・grant・閲覧委任の ID は前の世代と重ならず、既存の行を上書きしない。
#[tokio::test]
async fn issued_ids_do_not_collide_across_a_restart_and_never_overwrite_rows() {
    let dir = tempfile::tempdir().unwrap();
    let location = StoreLocation {
        database: dir.path().join("deck.sqlite3"),
        backup_dir: dir.path().join("backups"),
    };
    let mut ids = Vec::new();
    let mut tokens = Vec::new();
    let mut revision = 0;
    for round in 0..3 {
        let h = harness_with(SqliteStore::open(location.clone()).unwrap());
        // 起動のたびに、カウンタ（プロセス内の連番）は 1 から数え直す。
        let grant = BotControlCommand {
            subject: Some("ops".into()),
            grant_operation: Some("pause".into()),
            ..command(BotOperation::IssueGrant, &format!("g{round}"), revision)
        };
        let grant = run(&h, grant).unwrap();
        let delegation = run(
            &h,
            command(
                BotOperation::IssueReadDelegation,
                &format!("d{round}"),
                revision,
            ),
        )
        .unwrap();
        revision = grant.status.revision;
        ids.push(grant.issued_id.clone().unwrap());
        ids.push(delegation.issued_id.clone().unwrap());
        tokens.push(delegation.issued_token.clone().unwrap());
        // 前の回までに発行した委任も、いまの回の発行のあとも読める（上書きされていない）。
        for token in &tokens {
            h.service.bot_verify_read_token(token).unwrap();
        }
    }
    let unique: std::collections::HashSet<_> = ids.iter().collect();
    assert_eq!(
        unique.len(),
        ids.len(),
        "ID が再起動をまたいで重なった: {ids:?}"
    );
}

/// 停止と再開が重なっても、デッドロックしない（ロックの取得順を「起動の門 → 直列化」にそろえてある）。
#[tokio::test]
async fn racing_pause_and_resume_from_two_terminals_never_deadlock() {
    let h = harness();
    let service = h.service.clone();
    let (done, finished) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let owner = BotActor::Owner("deck".into());
        let counter = std::sync::atomic::AtomicU32::new(0);
        let id = |prefix: &str| format!("{prefix}-{}", counter.fetch_add(1, Ordering::SeqCst));
        for _ in 0..150 {
            // Paused に整える。
            loop {
                let status = service.bot_status().unwrap();
                match status.phase {
                    BotPhase::Paused => break,
                    BotPhase::Pausing => {
                        service.bot_drive().unwrap();
                    }
                    _ => {
                        let _ = service.bot_command(
                            &owner,
                            "web",
                            pause_none(&id("setup"), status.revision),
                        );
                    }
                }
            }
            let revision = service.bot_status().unwrap().revision;
            // 端末 A は再開、端末 B は同時に停止を要求する。
            let a = {
                let service = service.clone();
                let request = BotControlCommand {
                    confirm: true,
                    ..command(BotOperation::Resume, &id("resume"), revision)
                };
                std::thread::spawn(move || {
                    let _ = service.bot_command(&BotActor::Owner("deck".into()), "web", request);
                })
            };
            let b = {
                let service = service.clone();
                let request = pause_none(&id("pause"), revision);
                std::thread::spawn(move || {
                    for _ in 0..20 {
                        let _ = service.bot_command(
                            &BotActor::Owner("deck".into()),
                            "cli",
                            request.clone(),
                        );
                    }
                })
            };
            a.join().unwrap();
            b.join().unwrap();
        }
        let _ = done.send(());
    });
    finished
        .recv_timeout(Duration::from_secs(60))
        .expect("停止と再開の競合でデッドロックした");
}
