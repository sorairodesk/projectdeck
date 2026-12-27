//! Deck 内 bot の一時停止（#773、設計書 v3.2 §7）の確認。サービスの入口（`Service::bot_command`）と HTTP を通す。

use deck_service::BotActor;

use crate::bot_boots::run_outside;
use crate::codex_messages::as_codex;
use crate::common::*;
use crate::limit_move::in_state;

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

fn instance_scope() -> BotScope {
    BotScope {
        kind: BotScopeKind::InstanceAll,
        repo: None,
        partition: None,
    }
}

fn repo_scope(repo: &str) -> BotScope {
    BotScope {
        kind: BotScopeKind::RepoAll,
        repo: Some(repo.into()),
        partition: None,
    }
}

fn run_as(
    h: &Harness,
    actor: &BotActor,
    c: BotControlCommand,
) -> Result<BotControlResponse, ApiError> {
    h.service.bot_command(actor, "web", c)
}

fn run(h: &Harness, c: BotControlCommand) -> Result<BotControlResponse, ApiError> {
    h.service.bot_command(&owner(), "web", c)
}

/// 停止を受け付けたあと、確認対象がなければ進行で Paused に確定する。
pub(crate) fn pause_to_paused(h: &Harness) -> BotControlStatus {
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
        scopes: vec![instance_scope()],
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
    let look = BotControlCommand {
        operation_id: Some("op".into()),
        ..command(BotOperation::ResolveHandoff, "h1", revision)
    };
    let close = BotControlCommand {
        confirm: true,
        evidence_ref: Some("見た".into()),
        request_id: "h2".into(),
        ..look.clone()
    };
    for denied in [
        cancel,
        issue_approval,
        issue_grant,
        issue_delegation,
        look,
        close,
    ] {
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
            scopes: vec![instance_scope()],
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

/// 運用者の grant は対象範囲にも結び付く。範囲のない発行は断り、範囲の外・範囲を言わない停止は通さない。
#[tokio::test]
async fn an_operator_grant_is_bound_to_its_scope() {
    let h = harness();
    // 範囲のない grant は発行できない（暗黙に全体へ広げない）。
    let none = BotControlCommand {
        subject: Some("ops".into()),
        grant_operation: Some("pause".into()),
        ..command(BotOperation::IssueGrant, "g0", 0)
    };
    assert_eq!(run(&h, none).unwrap_err().kind, ApiErrorKind::Invalid);
    let grant = BotControlCommand {
        subject: Some("ops".into()),
        grant_operation: Some("pause".into()),
        scopes: vec![repo_scope("example/a")],
        ..command(BotOperation::IssueGrant, "g1", 0)
    };
    let revision = run(&h, grant).unwrap().status.revision;
    let ops = BotActor::Operator("ops".into());
    let pause = |id: &str, scopes: Vec<BotScope>| BotControlCommand {
        handoff_mode: Some(BotHandoffMode::Registered),
        scopes,
        ..command(BotOperation::Pause, id, revision)
    };
    // 別の repo・全体（範囲を言わない）は断る。
    for (id, scopes) in [
        ("p-other", vec![repo_scope("example/b")]),
        (
            "p-mixed",
            vec![repo_scope("example/a"), repo_scope("example/b")],
        ),
        ("p-all", vec![]),
        ("p-inst", vec![instance_scope()]),
    ] {
        let denied = run_as(&h, &ops, pause(id, scopes)).unwrap_err();
        assert_eq!(denied.kind, ApiErrorKind::Forbidden, "{id}");
    }
    assert!(h.service.bot_running());
    // 範囲の内は通る。
    let ok = run_as(&h, &ops, pause("p-ok", vec![repo_scope("Example/A")])).unwrap();
    assert_eq!(ok.status.phase, BotPhase::Pausing);
}

/// 再送は、保存した応答を返す前に、元の主体と今の権限を確かめる。
#[tokio::test]
async fn a_resend_checks_the_original_principal_and_the_current_grant_first() {
    let h = harness();
    let grant = BotControlCommand {
        subject: Some("ops".into()),
        grant_operation: Some("pause".into()),
        scopes: vec![instance_scope()],
        ..command(BotOperation::IssueGrant, "g1", 0)
    };
    let issued = run(&h, grant).unwrap();
    let revision = issued.status.revision;
    let ops = BotActor::Operator("ops".into());
    let pause = BotControlCommand {
        handoff_mode: Some(BotHandoffMode::Registered),
        scopes: vec![repo_scope("example/a")],
        ..command(BotOperation::Pause, "p1", revision)
    };
    let first = run_as(&h, &ops, pause.clone()).unwrap();
    // 同じ主体・同じ権限の再送は、最初の応答を返す。
    assert_eq!(run_as(&h, &ops, pause.clone()).unwrap(), first);
    // 別の主体（別の運用者・所有者）は、保存した応答を受け取れない。
    for other in [
        BotActor::Operator("mallory".into()),
        BotActor::Owner("deck".into()),
    ] {
        let err = run_as(&h, &other, pause.clone()).unwrap_err();
        assert_eq!(err.kind, ApiErrorKind::Forbidden, "{other:?}");
    }
    // grant が取り消されたあとの再送は、保存した応答を返さない。
    let revoke = BotControlCommand {
        approval_id: issued.issued_id.clone(),
        ..command(BotOperation::RevokeGrant, "r1", first.status.revision)
    };
    run(&h, revoke).unwrap();
    let err = run_as(&h, &ops, pause).unwrap_err();
    assert_eq!(err.kind, ApiErrorKind::Forbidden);
}

// ---- 修正ラウンド3：#331 の実再起動（同じ DB でサービスを作り直す） ----

/// 前の実行が残した、動いていた作業セッションと開いた権限の確認を、DB に直接置く（落ちたあとの状態）。
fn leave_a_lost_permission(location: &StoreLocation, role: deck_api::SessionRole) {
    let mut store = SqliteStore::open(location.clone()).unwrap();
    let mut owned = session("old", SessionState::Working);
    owned.ownership = Ownership::Owned(OwnedProcess { pid: 1 });
    owned.role = Some(role);
    store
        .commit(
            at(T0),
            vec![
                DeckEvent::SessionUpdated(owned),
                DeckEvent::AttentionOpened(permission("1", "old")),
            ],
        )
        .unwrap();
}

fn attention_ids(h: &Harness) -> Vec<String> {
    h.service
        .snapshot()
        .unwrap()
        .attention
        .iter()
        .map(|a| a.id.0.clone())
        .collect()
}

/// 停止中にサービスが実際に再起動したら、OFF のまま。古い権限の確認は取り下げ、新しい「作業を再開するか」
/// の判断待ちは bot 所有（統括 bot の役割）のセッションには出さない。利用者の手動セッション（作業）には、停止中でも
/// 出す。同じ再起動を Running で迎えたときは、これまでどおり判断待ちが出る（対照）。
#[tokio::test]
async fn a_real_restart_while_paused_stays_off_withdraws_old_permissions_and_asks_nothing() {
    let location = |dir: &tempfile::TempDir| StoreLocation {
        database: dir.path().join("deck.sqlite3"),
        backup_dir: dir.path().join("backups"),
    };

    // 対照：Running のまま落ちて起動し直すと、#331 の再開の判断待ちが出る。
    let control = tempfile::tempdir().unwrap();
    {
        let h = harness_with(SqliteStore::open(location(&control)).unwrap());
        assert!(h.service.bot_running());
    }
    leave_a_lost_permission(&location(&control), deck_api::SessionRole::Work);
    let h = harness_with(SqliteStore::open(location(&control)).unwrap());
    assert!(h.service.bot_running());
    assert_eq!(attention_ids(&h), ["restart-perm:a-1"]);
    drop(h);

    // 本題：Paused にして落とし、そのあいだに残った権限の確認がある状態で起動し直す。
    let dir = tempfile::tempdir().unwrap();
    let generation = {
        let h = harness_with(SqliteStore::open(location(&dir)).unwrap());
        let status = pause_to_paused(&h);
        assert_eq!(status.phase, BotPhase::Paused);
        status.generation
    };
    leave_a_lost_permission(&location(&dir), deck_api::SessionRole::Coordinator);
    let h = harness_with(SqliteStore::open(location(&dir)).unwrap());
    // OFF のまま（復元した停止を Running で上書きしない）。
    let status = h.service.bot_status().unwrap();
    assert_eq!(status.phase, BotPhase::Paused);
    assert_eq!(status.generation, generation);
    assert!(!h.service.bot_running());
    // 古い権限の確認は取り下げられ（失効）、再開の判断待ちは出ない。
    assert!(
        attention_ids(&h).is_empty(),
        "OFF 中に再開の判断待ちが出た: {:?}",
        attention_ids(&h)
    );
    // 統括 bot も起動しない。
    assert_no_coordinator_launch(&h).await;
    // 再起動を重ねても OFF のまま。
    drop(h);
    let h = harness_with(SqliteStore::open(location(&dir)).unwrap());
    assert_eq!(h.service.bot_status().unwrap().phase, BotPhase::Paused);
    assert!(attention_ids(&h).is_empty());
}

/// 停止中の再起動でも、利用者の手動セッションの再開の判断待ちは抑えない（bot 所有のものだけ抑える）。
#[tokio::test]
async fn a_restart_while_paused_still_asks_about_a_manual_session() {
    let location = |dir: &tempfile::TempDir| StoreLocation {
        database: dir.path().join("deck.sqlite3"),
        backup_dir: dir.path().join("backups"),
    };
    let dir = tempfile::tempdir().unwrap();
    {
        let h = harness_with(SqliteStore::open(location(&dir)).unwrap());
        assert_eq!(pause_to_paused(&h).phase, BotPhase::Paused);
    }
    leave_a_lost_permission(&location(&dir), deck_api::SessionRole::Work);
    let h = harness_with(SqliteStore::open(location(&dir)).unwrap());
    assert_eq!(h.service.bot_status().unwrap().phase, BotPhase::Paused);
    assert_eq!(attention_ids(&h), ["restart-perm:a-1"]);
}

/// 全体の再開は所有者だけ。pause の grant（全体を覆うものでも）では再開できない。
#[tokio::test]
async fn an_operator_with_a_whole_instance_pause_grant_cannot_resume() {
    let h = harness();
    let grant = BotControlCommand {
        subject: Some("ops".into()),
        grant_operation: Some("pause".into()),
        scopes: vec![instance_scope()],
        ..command(BotOperation::IssueGrant, "g1", 0)
    };
    run(&h, grant).unwrap();
    let ops = BotActor::Operator("ops".into());
    let revision = h.service.bot_status().unwrap().revision;
    // 運用者は全体を停止できる（pause の grant）。
    let paused = run_as(&h, &ops, pause_none("p1", revision)).unwrap();
    assert_eq!(paused.status.phase, BotPhase::Pausing);
    h.service.bot_drive().unwrap();
    let status = h.service.bot_status().unwrap();
    assert_eq!(status.phase, BotPhase::Paused);
    // 再開は断る。状態は Paused のまま。
    let resume = BotControlCommand {
        confirm: true,
        ..command(BotOperation::Resume, "r1", status.revision)
    };
    let denied = run_as(&h, &ops, resume.clone()).unwrap_err();
    assert_eq!(denied.kind, ApiErrorKind::Forbidden);
    assert_eq!(h.service.bot_status().unwrap().phase, BotPhase::Paused);
    // 所有者は再開できる。
    run(&h, resume).unwrap();
}

/// 同じプロバイダー（claude_code）・同じ役割（作業）でも、起動元が bot のセッションだけを停止中の再提示抑制の
/// 対象にする。bot の起動元は DotWorkers 起点の作業（統括の役割ではない）を含み、保存して再起動のあとも残る。
/// 起動元が手動（保存なし）のセッションには、停止中でも再開の判断待ちを出す。
#[tokio::test]
async fn a_restart_while_paused_separates_bot_and_manual_sessions_of_the_same_provider() {
    use deck_store::{BotControlCommit, BotControlStore, BotTable};
    let location = |dir: &tempfile::TempDir| StoreLocation {
        database: dir.path().join("deck.sqlite3"),
        backup_dir: dir.path().join("backups"),
    };
    let dir = tempfile::tempdir().unwrap();
    {
        let h = harness_with(SqliteStore::open(location(&dir)).unwrap());
        assert_eq!(pause_to_paused(&h).phase, BotPhase::Paused);
    }
    {
        let mut store = SqliteStore::open(location(&dir)).unwrap();
        let mut events = Vec::new();
        for name in ["old-bot", "old-manual"] {
            let mut owned = session(name, SessionState::Working);
            owned.ownership = Ownership::Owned(OwnedProcess { pid: 1 });
            // どちらも同じ役割・同じプロバイダー。違うのは起動元だけ。
            owned.role = Some(deck_api::SessionRole::Work);
            events.push(DeckEvent::SessionUpdated(owned));
            events.push(DeckEvent::AttentionOpened(permission(name, name)));
        }
        store.commit(at(T0), events).unwrap();
        // bot が起こした作業（DotWorkers 起点）の起動元だけを保存する。
        store
            .bot_control_commit(&BotControlCommit {
                at: at(T0),
                expected_revision: 0,
                control: None,
                audit: vec![],
                docs: vec![(
                    BotTable::SessionOrigins,
                    "old-bot".into(),
                    r#"{"session":"old-bot","bot":"dot-project-1","provider":"claude_code"}"#
                        .into(),
                )],
                remove: vec![],
                boots: vec![],
            })
            .unwrap();
    }
    let h = harness_with(SqliteStore::open(location(&dir)).unwrap());
    assert_eq!(h.service.bot_status().unwrap().phase, BotPhase::Paused);
    // 手動のほうだけ再開の判断待ちが出る。bot 起点のほうは出ない。
    assert_eq!(attention_ids(&h), ["restart-perm:a-old-manual"]);
}

/// 実行単位の監督能力がない配備では、実終了と子孫の消滅を観測しても Paused に確定しない（書込み可能な
/// 引き渡しを許さない）。能力のある配備（同じ観測に実行単位の証拠が付く）なら確定する。
#[tokio::test]
async fn a_deployment_without_execution_unit_supervision_never_reaches_paused() {
    use deck_agent::{FakeSupervisor, Registration, StopPort, Supervision, scope_digest};
    // `ProcessWide` は、実行ごとの cgroup を使わない配備と同じ：子孫の確認はプロセス全体の走査だけ。
    for supervision in [Supervision::ProcessWide, Supervision::ExecutionUnit] {
        let dir = tempfile::tempdir().unwrap();
        let location = StoreLocation {
            database: dir.path().join("deck.sqlite3"),
            backup_dir: dir.path().join("backups"),
        };
        let mut store = SqliteStore::open(location).unwrap();
        let mut coordinator = session("coord-1", SessionState::Working);
        coordinator.ownership = Ownership::Owned(OwnedProcess { pid: 1 });
        coordinator.role = Some(SessionRole::Coordinator);
        store
            .commit(at(T0), vec![DeckEvent::SessionUpdated(coordinator)])
            .unwrap();
        let h = harness_with(store);
        let port = StopPort::new(0);
        let supervisor = FakeSupervisor::exited();
        port.register(Registration {
            execution_id: "coord-1".into(),
            role: "coordinator".into(),
            started_by: deck_agent::StartedBy::Bot,
            bot_work: false,
            scope_digest: scope_digest(&["/work", "coord-1"]),
            supervision,
            supervisor: supervisor.clone(),
        })
        .unwrap();
        h.service.set_bot_stop_port(port);

        run(&h, pause_none("p1", 0)).unwrap();
        h.service.bot_drive().unwrap();
        if supervision == Supervision::ExecutionUnit {
            // 実行単位で確かめる配備なら、同じ観測で確定する。
            assert_eq!(h.service.bot_status().unwrap().phase, BotPhase::Paused);
            continue;
        }
        let after = h.service.bot_status().unwrap();
        assert_eq!(after.phase, BotPhase::Pausing, "{after:?}");
        assert!(!after.external_work_ready);
        let reasons = serde_json::to_string(&after).unwrap();
        assert!(
            reasons.contains("bot_pause_supervision_unsupported"),
            "{reasons}"
        );
        assert_eq!(
            after.unresolved[0].sessions,
            [SessionId("coord-1".into())],
            "どの会話かが分かる"
        );
        assert!(after.unresolved[0].explain().contains("PC を再起動"));
        // 取り消して残った保護は、終わっていても確かめられないので解けない。断る文で、次にすることが分かる。
        cancel_bot_pause(&h);
        let refused = resolve_bot_holds(&h).unwrap_err().message;
        assert!(refused.contains("PC を再起動してから解く"), "{refused}");
        assert_eq!(refused.matches("bot_pause_").count(), 1, "{refused}");
    }
}

/// 初回の照会より前に実終了で登録を外した実行（実行単位の監督能力は未確認）が、確認対象から落ちて、
/// registered の引き渡しが確定しない。外部作業の準備完了・外部リース（handoff）は出ない。
/// なお none（引き渡しなし）でも、同じ未確認の証拠は Pausing に留める。
#[tokio::test]
async fn a_run_retired_before_the_first_probe_without_supervision_never_hands_off() {
    use deck_agent::{
        ExitProof, FakeSupervisor, Registration, StopPort, Supervision, scope_digest,
    };
    for registered_mode in [true, false] {
        let h = harness();
        let port = StopPort::new(0);
        let supervisor = FakeSupervisor::exited();
        let first = port
            .register(Registration {
                execution_id: "gone-1".into(),
                role: "worker".into(),
                started_by: deck_agent::StartedBy::Bot,
                bot_work: false,
                scope_digest: scope_digest(&["/work", "gone-1"]),
                supervision: Supervision::ProcessWide,
                supervisor: supervisor.clone(),
            })
            .unwrap();
        // 初回の照会の前に、終了を観測して登録を外す（ストアには動いている bot 所有の実行はない）。
        assert!(port.retire(
            "gone-1",
            first.execution_generation,
            ExitProof {
                process_group: 4242,
                descendants_gone: true,
                never_launched: false,
            },
        ));
        assert!(port.registered().is_empty());
        h.service.set_bot_stop_port(port);

        let command = if registered_mode {
            BotControlCommand {
                handoff_mode: Some(BotHandoffMode::Registered),
                scopes: vec![instance_scope()],
                ..command(BotOperation::Pause, "p1", 0)
            }
        } else {
            pause_none("p1", 0)
        };
        assert_eq!(run(&h, command).unwrap().status.phase, BotPhase::Pausing);
        h.service.bot_drive().unwrap();
        let after = h.service.bot_status().unwrap();
        assert_eq!(after.phase, BotPhase::Pausing, "{after:?}");
        assert!(!after.external_work_ready, "{after:?}");
        // 要求のまま（requested）で、外部リースへ進んだ引き渡しはない。
        assert!(
            after
                .handoffs
                .iter()
                .all(|handoff| handoff.state == "requested"),
            "{after:?}"
        );
        let reasons = serde_json::to_string(&after).unwrap();
        assert!(
            reasons.contains("bot_pause_supervision_unsupported"),
            "{reasons}"
        );
    }
}

/// 旧世代が未証明のまま終了したあと、同じ実行IDで再起動した新世代が起動前に失敗して登録解除（NeverStarted）
/// されても、旧世代の未確認記録は消えない。pause(registered) は Pausing のまま、要求が1件残り、
/// external_work_ready=false、外部リース（requested 以外の引き渡し）は0件。
#[tokio::test]
async fn a_restart_with_the_same_id_does_not_erase_the_unverified_prior_generation() {
    use deck_agent::{
        ExitProof, FakeSupervisor, Registration, StopPort, Supervision, scope_digest,
    };
    let h = harness();
    let port = StopPort::new(0);
    let old = FakeSupervisor::exited();
    let reg = |supervisor| Registration {
        execution_id: "resume-1".into(),
        role: "worker".into(),
        started_by: deck_agent::StartedBy::Bot,
        bot_work: false,
        scope_digest: scope_digest(&["/work", "resume-1"]),
        supervision: Supervision::ProcessWide,
        supervisor,
    };
    let first = port.register(reg(old)).unwrap();
    assert!(port.retire(
        "resume-1",
        first.execution_generation,
        ExitProof {
            process_group: 4242,
            descendants_gone: true,
            never_launched: false,
        },
    ));
    // 同じIDで再起動。新世代は起動前に失敗し、NeverStarted で登録解除される。
    let second = port.register(reg(FakeSupervisor::exited())).unwrap();
    assert!(port.retire(
        "resume-1",
        second.execution_generation,
        ExitProof {
            process_group: 0,
            descendants_gone: true,
            never_launched: true,
        },
    ));
    assert!(port.registered().is_empty());
    assert_eq!(port.unverified_executions(), vec!["resume-1".to_string()]);
    h.service.set_bot_stop_port(port);

    let pause = BotControlCommand {
        handoff_mode: Some(BotHandoffMode::Registered),
        scopes: vec![instance_scope()],
        ..command(BotOperation::Pause, "p1", 0)
    };
    assert_eq!(run(&h, pause).unwrap().status.phase, BotPhase::Pausing);
    h.service.bot_drive().unwrap();
    let after = h.service.bot_status().unwrap();
    assert_eq!(after.phase, BotPhase::Pausing, "{after:?}");
    assert!(!after.external_work_ready, "{after:?}");
    assert_eq!(after.handoffs.len(), 1, "要求が1件残る: {after:?}");
    assert_eq!(after.handoffs[0].state, "requested", "{after:?}");
    assert_eq!(
        after
            .handoffs
            .iter()
            .filter(|handoff| handoff.state != "requested")
            .count(),
        0,
        "外部リースは0件: {after:?}"
    );
    let reasons = serde_json::to_string(&after).unwrap();
    assert!(
        reasons.contains("bot_pause_supervision_unsupported"),
        "{reasons}"
    );
}

/// 自然に終わっただけで retire されていない旧世代（ProcessWide）が、同じIDの reserve → activate で上書き
/// されて消えない。新世代が NeverStarted で外れたあとも、旧世代が照会対象に残る。
#[tokio::test]
async fn a_restart_over_a_run_that_was_never_retired_keeps_the_prior_generation() {
    use deck_agent::{
        ExitProof, FakeSupervisor, Registration, StopPort, Supervision, scope_digest,
    };
    let h = harness();
    let port = StopPort::new(0);
    let old = FakeSupervisor::exited();
    let reg = |supervisor| Registration {
        execution_id: "resume-2".into(),
        role: "worker".into(),
        started_by: deck_agent::StartedBy::Bot,
        bot_work: false,
        scope_digest: scope_digest(&["/work", "resume-2"]),
        supervision: Supervision::ProcessWide,
        supervisor,
    };
    port.reserve(
        "resume-2",
        &scope_digest(&["/work", "resume-2"]),
        deck_agent::StartedBy::Bot,
    )
    .unwrap()
    .activate(reg(old))
    .unwrap();
    // 直接の子は終了したが、retire は呼ばれない。同じIDで再開する。
    let fresh = port
        .reserve(
            "resume-2",
            &scope_digest(&["/work", "resume-2"]),
            deck_agent::StartedBy::Bot,
        )
        .unwrap()
        .activate(reg(FakeSupervisor::exited()))
        .unwrap();
    assert!(port.retire(
        "resume-2",
        fresh.execution_generation,
        ExitProof {
            process_group: 0,
            descendants_gone: true,
            never_launched: true,
        },
    ));
    assert!(port.registered().is_empty());
    assert!(
        port.known()
            .iter()
            .any(|(r, _, _)| r.execution_generation == 1),
        "旧世代が照会対象に残る: {:?}",
        port.known().iter().map(|k| k.0.clone()).collect::<Vec<_>>()
    );
    h.service.set_bot_stop_port(port);

    let pause = BotControlCommand {
        handoff_mode: Some(BotHandoffMode::Registered),
        scopes: vec![instance_scope()],
        ..command(BotOperation::Pause, "p1", 0)
    };
    assert_eq!(run(&h, pause).unwrap().status.phase, BotPhase::Pausing);
    h.service.bot_drive().unwrap();
    let after = h.service.bot_status().unwrap();
    assert_eq!(after.phase, BotPhase::Pausing, "{after:?}");
    assert!(!after.external_work_ready, "{after:?}");
    assert_eq!(after.handoffs.len(), 1, "要求が1件残る: {after:?}");
    assert_eq!(
        after
            .handoffs
            .iter()
            .filter(|handoff| handoff.state != "requested")
            .count(),
        0,
        "外部リースは0件: {after:?}"
    );
}

// ---- 停止の確認対象の選び方（設計 §3.3、F19） ----

/// 企画の dot と、採用した Track #1・#2 のある状態。dot は作業を承認なしに始められる。
async fn executions_harness() -> (Harness, Router) {
    let h = harness_built(MemoryStore::default(), None, true, None);
    h.service.poll_works().unwrap();
    let create = CreateCoordinatorRequest {
        project: ProjectId("p".into()),
    };
    let _: Coordinator = read(h.post("/v2/coordinators", &create).await).await;
    for kind in [DotWriteKind::StartSession, DotWriteKind::SendMessage] {
        set_mode(&h, kind, ApprovalMode::Auto, &format!("auto-{kind:?}")).await;
    }
    for issue in [1, 2] {
        let track = card_of(&h.state().await, issue).track.id.0;
        adopt(&h, &track, &format!("adopt-{issue}")).await;
    }
    let app = mcp_router(h.service.clone());
    (h, app)
}

/// dot の MCP のツールで始めた作業のセッション。
async fn started_by_the_dot(h: &Harness, app: &Router) -> SessionId {
    let track = card_of(&h.state().await, 1).track.id.0;
    let start = serde_json::json!({ "track": track, "prompt": "実装して" });
    let (failed, text) = tool(app, "project-p", "start_track_session", start).await;
    assert!(!failed, "{text}");
    let started: serde_json::Value = serde_json::from_str(&text).unwrap();
    SessionId(started["session"].as_str().unwrap().into())
}

/// 利用者が画面から始めた作業のセッション。
async fn started_by_hand(h: &Harness, issue: u32, k: &str) -> SessionId {
    let request = StartSessionRequest {
        target: BindingTarget::Work(work_ref(issue)),
        ..start_request(SessionRole::Work, k)
    };
    let started: SessionResponse = read(h.post("/v2/sessions", &request).await).await;
    started.session.id
}

/// 前の Track の PR が merge されて、Deck が自動で始めた作業のセッション。
async fn started_in_order(h: &Harness) -> SessionId {
    let state = h.state().await;
    let first = card_of(&state, 1).track.id;
    let second = card_of(&state, 2).track.id;
    let after = SetTrackAfterRequest {
        after: vec![first.clone()],
        auto_start: true,
        prompt: None,
        idempotency_key: key("after"),
    };
    let _: Track = read(h.post(&format!("/v2/tracks/{second}/after"), &after).await).await;
    // 始めるのは、利用者が採用した Track だけ（#845）。
    adopt(h, &second.0, "adopt-2").await;
    let link = link_request(TrackItem::Pr(item(7)), "link");
    let _: Track = read(h.post(&format!("/v2/tracks/{first}/links"), &link).await).await;
    let mut work = work_summary(1, Column::Todo);
    work.updated_at = Some(at(T0));
    work.pr = Some(pr(PrState::Merged));
    h.emit(vec![DeckEvent::WorkUpdated(work)]);
    h.service.start_ready_tracks().unwrap();
    let auto = card_of(&h.state().await, 2).track.auto_start.unwrap();
    auto.started.unwrap().session.expect("始めたセッション")
}

/// 停止ポートに、動いている監督者を `session` の実行として登録する。起動元は、サービスが最後に起こした
/// 作業の設定から取る。
fn supervise(
    h: &Harness,
    port: &deck_agent::StopPort,
    session: &SessionId,
) -> Arc<deck_agent::FakeSupervisor> {
    let started = h.runtime.calls().into_iter().rev().find_map(|c| match c {
        RuntimeCall::Start(spec) if spec.role == SessionRole::Work => Some(spec.started_by),
        _ => None,
    });
    let supervisor = deck_agent::FakeSupervisor::alive();
    port.register(deck_agent::Registration {
        execution_id: session.0.clone(),
        role: "work".into(),
        started_by: started.expect("作業を起こした"),
        bot_work: false,
        scope_digest: deck_agent::scope_digest(&["/tmp/ws-work", &session.0]),
        supervision: deck_agent::Supervision::ExecutionUnit,
        supervisor: supervisor.clone(),
    })
    .unwrap();
    supervisor
}

/// 停止の状態と、確認対象として残っている実行。
fn pausing_on(h: &Harness) -> (BotPhase, Vec<String>) {
    let status = h.service.bot_status().unwrap();
    let left = status.unresolved.into_iter().map(|u| u.target).collect();
    (status.phase, left)
}

/// `session` が動いている間は停止の確認対象に残り、実終了を観測して初めて停止済みになることを確かめる。
fn the_pause_waits_for(h: &Harness, session: &SessionId) {
    let port = deck_agent::StopPort::new(0);
    let supervisor = supervise(h, &port, session);
    h.service.set_bot_stop_port(port);
    run(h, pause_none("p1", 0)).unwrap();
    h.service.bot_drive().unwrap();
    assert_eq!(
        pausing_on(h),
        (BotPhase::Pausing, vec![session.0.clone()]),
        "動いている作業が停止の確認対象にない"
    );
    supervisor.set_observation(deck_agent::Observation::ExitedAndReaped(
        deck_agent::FAKE_PROOF,
    ));
    h.service.bot_drive().unwrap();
    assert_eq!(pausing_on(h), (BotPhase::Paused, vec![]));
}

#[tokio::test]
async fn work_started_by_the_dot_keeps_the_pause_open_until_it_ends() {
    let (h, app) = executions_harness().await;
    let session = started_by_the_dot(&h, &app).await;
    the_pause_waits_for(&h, &session);
}

/// 手動で始めた作業でも、あとから dot に割り当てれば確認対象になる。
#[tokio::test]
async fn manual_work_assigned_to_the_dot_later_keeps_the_pause_open_until_it_ends() {
    let (h, app) = executions_harness().await;
    let session = started_by_hand(&h, 1, "hand").await;
    let send = serde_json::json!({ "session": session, "text": "続けて" });
    let (failed, text) = tool(&app, "project-p", "send_to_session", send).await;
    assert!(!failed, "{text}");
    the_pause_waits_for(&h, &session);
}

#[tokio::test]
async fn work_started_in_order_keeps_the_pause_open_until_it_ends() {
    let (h, _app) = executions_harness().await;
    let session = started_in_order(&h).await;
    the_pause_waits_for(&h, &session);
}

/// 企画に dot がないときに自動で始めた作業は、割り当てがなくても、起動元が Deck なので確認対象に入る。
#[tokio::test]
async fn work_started_in_order_without_a_dot_keeps_the_pause_open_until_it_ends() {
    let h = harness_built(MemoryStore::default(), None, true, None);
    h.service.poll_works().unwrap();
    let session = started_in_order(&h).await;
    the_pause_waits_for(&h, &session);
}

/// 停止の途中に、待機中の bot のプロセスだけを終える。ターン中・待機が60秒未満・手動のセッションは終えない。
/// 終わったことは停止ポートで確かめ、再開後の発言で同じ会話の続きから起きる。
#[tokio::test]
async fn an_idle_bot_process_is_ended_while_pausing_and_continues_after_the_resume() {
    let limits = PoolLimits {
        max_live_processes: None,
        idle_stop_secs: None,
    };
    let h = harness_with_limits(
        MemoryStore::default(),
        None,
        true,
        Some(limits),
        Devices::none(),
        GhAccounts::default(),
        DefaultModels::default(),
    );
    h.service.poll_works().unwrap();
    // 企画に dot はない。
    let auto = started_in_order(&h).await;
    let port = deck_agent::StopPort::new(0);
    let supervisor = supervise(&h, &port, &auto);
    let hand = started_by_hand(&h, 1, "hand").await;
    supervise(&h, &port, &hand);
    h.service.set_bot_stop_port(port);
    let closed = |h: &Harness| -> Vec<SessionId> {
        let calls = h.runtime.calls().into_iter();
        calls
            .filter_map(|call| match call {
                RuntimeCall::Close(id) => Some(id),
                _ => None,
            })
            .collect()
    };
    let show = |id: &SessionId, state: SessionState| {
        let mut shown = h.service.snapshot().unwrap().sessions;
        let mut shown = shown.swap_remove(shown.iter().position(|s| s.id == *id).unwrap());
        shown.state = state;
        h.emit(vec![DeckEvent::SessionUpdated(shown)]);
    };
    let wait = |secs: i64| {
        h.clock.0.fetch_add(secs, Ordering::SeqCst);
        h.service.tick_coordinators();
    };
    show(&auto, SessionState::Idle);
    show(&hand, SessionState::Idle);
    wait(600);
    assert!(closed(&h).is_empty(), "停止していない間は終えない");
    show(&auto, SessionState::Working);
    run(&h, pause_none("p1", 0)).unwrap();
    wait(600);
    assert!(closed(&h).is_empty(), "ターン中は終えない");
    show(&auto, SessionState::Idle);
    wait(59);
    assert!(closed(&h).is_empty(), "待機が60秒に足りない");
    wait(1);
    assert_eq!(closed(&h), std::slice::from_ref(&auto));
    h.service.bot_drive().unwrap();
    assert_eq!(
        h.service.bot_status().unwrap().phase,
        BotPhase::Pausing,
        "終えたことは証拠にしない"
    );
    supervisor.set_observation(deck_agent::Observation::ExitedAndReaped(
        deck_agent::FAKE_PROOF,
    ));
    h.service.bot_drive().unwrap();
    assert_eq!(pausing_on(&h), (BotPhase::Paused, vec![]));
    wait(600);
    assert_eq!(closed(&h).len(), 1, "手動のセッションは終えない");

    resume_bot(&h);
    let _: SendOutcome = read(
        h.post(
            &format!("/v2/sessions/{}/messages", auto.0),
            &say("続けて", "again"),
        )
        .await,
    )
    .await;
    let last = h.runtime.calls().into_iter().rev();
    let resumed = last.filter_map(|call| match call {
        RuntimeCall::Start(spec) => Some(spec.start),
        _ => None,
    });
    assert_eq!(
        resumed.take(1).collect::<Vec<_>>(),
        [deck_agent::StartFrom::Resume(auto)]
    );
}

/// 利用者が直接始めただけの作業は、動いていても確認対象にならず、停止を妨げない。
#[tokio::test]
async fn work_started_by_hand_alone_does_not_hold_the_pause() {
    let (h, _app) = executions_harness().await;
    let session = started_by_hand(&h, 1, "hand").await;
    let port = deck_agent::StopPort::new(0);
    let supervisor = supervise(&h, &port, &session);
    h.service.set_bot_stop_port(port);
    run(&h, pause_none("p1", 0)).unwrap();
    h.service.bot_drive().unwrap();
    assert_eq!(pausing_on(&h), (BotPhase::Paused, vec![]));
    assert_eq!(supervisor.terminations(), 0);
}

/// 起動の設定の起動元は、利用者が直接始める入口（新しい作業、fork、送信での起こし直し）だけが手動になる。
/// bot が起こした会話は、利用者の発言で起こし直しても bot のまま。
#[tokio::test]
async fn only_the_users_own_entries_start_work_as_manual() {
    use deck_agent::StartedBy;
    let last = |h: &Harness| match h.runtime.calls().into_iter().rev().find_map(|c| match c {
        RuntimeCall::Start(spec) => Some(spec.started_by),
        _ => None,
    }) {
        Some(by) => by,
        None => panic!("起こしていない"),
    };
    let dir = tempfile::tempdir().unwrap();
    let location = StoreLocation {
        database: dir.path().join("deck.sqlite3"),
        backup_dir: dir.path().join("backups"),
    };
    let say = |k: &str| SendRequest {
        text: "続けて".into(),
        interrupt: false,
        idempotency_key: key(k),
        attachments: Vec::new(),
    };
    let (hand, bots) = {
        let h = harness_built(
            SqliteStore::open(location.clone()).unwrap(),
            None,
            true,
            None,
        );
        h.service.poll_works().unwrap();
        let create = CreateCoordinatorRequest {
            project: ProjectId("p".into()),
        };
        let _: Coordinator = read(h.post("/v2/coordinators", &create).await).await;
        set_mode(&h, DotWriteKind::StartSession, ApprovalMode::Auto, "auto").await;
        let track = card_of(&h.state().await, 1).track.id.0;
        adopt(&h, &track, "adopt").await;
        let bots = started_by_the_dot(&h, &mcp_router(h.service.clone())).await;
        assert_eq!(last(&h), StartedBy::Bot);
        let hand = started_by_hand(&h, 1, "hand").await;
        assert_eq!(last(&h), StartedBy::Manual);
        let fork = ForkSessionRequest {
            prompt: None,
            idempotency_key: key("fork"),
        };
        let path = format!("/v2/sessions/{}/fork", hand.0);
        let _: SessionResponse = read(h.post(&path, &fork).await).await;
        assert_eq!(last(&h), StartedBy::Manual);
        // 起こし直しは作業フォルダの実在を確かめるので、実在する場所で動いていたことにする。
        for id in [&hand, &bots] {
            let mut idle = session(&id.0, SessionState::Idle);
            idle.ownership = Ownership::Owned(OwnedProcess { pid: 1 });
            idle.role = Some(SessionRole::Work);
            h.emit(vec![DeckEvent::SessionUpdated(idle)]);
        }
        (hand, bots)
    };
    // サービスの再起動のあと、利用者の発言で同じ会話を起こし直す。
    let h = harness_built(SqliteStore::open(location).unwrap(), None, true, None);
    for (session, by) in [(&hand, StartedBy::Manual), (&bots, StartedBy::Bot)] {
        let path = format!("/v2/sessions/{}/messages", session.0);
        let _: SendOutcome = read(h.post(&path, &say(&session.0)).await).await;
        assert_eq!(last(&h), by, "{session}");
    }
}

fn execution(
    id: &str,
    started_by: deck_agent::StartedBy,
    supervisor: Arc<deck_agent::FakeSupervisor>,
) -> deck_agent::Registration {
    deck_agent::Registration {
        execution_id: id.into(),
        role: "work".into(),
        started_by,
        bot_work: false,
        scope_digest: deck_agent::scope_digest(&["/work", id]),
        supervision: deck_agent::Supervision::ExecutionUnit,
        supervisor,
    }
}

/// セッションを保存する前に失敗し、回収を確かめられずに残った登録は、保存にセッションがなくても確認対象に
/// なる。利用者が直接始めたものは残さない。
#[tokio::test]
async fn a_registration_without_a_saved_session_holds_the_pause_unless_it_was_manual() {
    use deck_agent::{FakeSupervisor, StartedBy, StopPort};
    for (by, expected) in [
        (StartedBy::Bot, (BotPhase::Pausing, vec!["lost-1".into()])),
        (StartedBy::Manual, (BotPhase::Paused, vec![])),
    ] {
        let h = harness();
        let port = StopPort::new(0);
        port.register(execution("lost-1", by, FakeSupervisor::alive()))
            .unwrap();
        h.service.set_bot_stop_port(port);
        run(&h, pause_none("p1", 0)).unwrap();
        h.service.bot_drive().unwrap();
        assert_eq!(pausing_on(&h), expected, "{by:?}");
    }
}

/// 手動で始めた実行でも、bot が仕事を渡した世代は、終わるまで停止済みにならない（企画に dot がなくても）。
#[tokio::test]
async fn a_manual_run_that_received_bot_work_holds_the_pause_until_it_ends() {
    use deck_agent::{FAKE_PROOF, FakeSupervisor, Observation, StartedBy, StopPort};
    let h = harness();
    let port = StopPort::new(0);
    let supervisor = FakeSupervisor::alive();
    port.register(deck_agent::Registration {
        bot_work: true,
        ..execution("hand-1", StartedBy::Manual, supervisor.clone())
    })
    .unwrap();
    h.service.set_bot_stop_port(port);
    run(&h, pause_none("p1", 0)).unwrap();
    h.service.bot_drive().unwrap();
    assert_eq!(pausing_on(&h), (BotPhase::Pausing, vec!["hand-1".into()]));
    supervisor.set_observation(Observation::ExitedAndReaped(FAKE_PROOF));
    h.service.bot_drive().unwrap();
    assert_eq!(pausing_on(&h), (BotPhase::Paused, vec![]));
}

/// 利用者の Codex の会話は、bot に割り当てただけでは停止を待たせない（まだ何も渡っていない）。bot の仕事を受けていれば
/// 待たせ、どの会話を終わらせるかを伝える。確かめられない形と Claude は、割り当てだけでも、前と同じ項目で待つ（#90）。
#[tokio::test]
async fn a_codex_of_the_user_holds_the_pause_once_it_has_bot_work() {
    use deck_agent::{FakeSupervisor, StartedBy, StopPort};
    const ALIVE: Option<&str> = Some("bot_pause_stop_evidence_timeout");
    const NO_RUN: Option<&str> = Some("bot_pause_stop_registration_missing");
    let (idle, done) = (SessionState::Idle, SessionState::Done);
    let (user, worked) = ((StartedBy::Manual, false), (StartedBy::Manual, true));
    let (codex, claude): (fn(&SessionId, SessionState) -> DeckEvent, _) = (as_codex, in_state);
    for (what, session, state, runs, expected) in [
        ("割り当てだけ", codex, idle, &[user][..], None),
        (
            "bot の仕事",
            codex,
            idle,
            &[worked],
            Some(BOT_PAUSE_CODEX_OPEN),
        ),
        ("Claude", claude, idle, &[user], ALIVE),
        ("Claude に bot の仕事", claude, idle, &[worked], ALIVE),
        (
            "bot が始めた",
            codex,
            idle,
            &[(StartedBy::Bot, false)],
            ALIVE,
        ),
        ("前の世代に bot の仕事", codex, idle, &[worked, user], ALIVE),
        ("後の世代に bot の仕事", codex, idle, &[user, worked], ALIVE),
        ("登録がない", codex, idle, &[], NO_RUN),
        ("会話だけ終わった", codex, done, &[worked], ALIVE),
    ] {
        let (h, app) = executions_harness().await;
        let id = started_by_hand(&h, 1, "hand").await;
        let send = serde_json::json!({ "session": id, "text": "続けて" });
        let (failed, text) = tool(&app, "project-p", "send_to_session", send).await;
        assert!(!failed, "{text}");
        h.emit(vec![session(&id, state)]);
        let port = StopPort::new(0);
        for (by, bot_work) in runs {
            port.register(deck_agent::Registration {
                bot_work: *bot_work,
                ..execution(&id.0, *by, FakeSupervisor::alive())
            })
            .unwrap();
        }
        h.service.set_bot_stop_port(port);
        pause(&h.service);
        h.service.bot_drive().unwrap();
        let status = h.service.bot_status().unwrap();
        let codes: Vec<&str> = status.unresolved.iter().map(|u| u.code.as_str()).collect();
        assert_eq!(codes, Vec::from_iter(expected), "{what}");
        let phase = expected.map_or(BotPhase::Paused, |_| BotPhase::Pausing);
        assert_eq!(status.phase, phase, "{what}");
        if expected == Some(BOT_PAUSE_CODEX_OPEN) {
            let shown = &status.unresolved[0];
            assert_eq!(shown.sessions, std::slice::from_ref(&id));
            assert!(shown.detail.contains(&id.0), "{}", shown.detail);
        }
        if expected.is_some() {
            // 取り消すと、保護が残る。Codex の文になるのは、利用者が開いたままのものだけ。
            carry_on(&h.service);
            let held = h.service.bot_status().unwrap().unresolved;
            assert!(held.len() == 1 && held[0].is_hold(), "{held:?}");
            let code = match expected {
                Some(BOT_PAUSE_CODEX_OPEN) => BOT_PAUSE_HOLD_CODEX_OPEN,
                _ => "bot_pause_manual_hold_required",
            };
            assert_eq!(held[0].code, code, "{what}");
        }
    }
}

/// 停止ポートがつながっていなければ、割り当てただけの Codex も待つ。別の端末で動かした分は、前と同じ項目で待つ。
#[tokio::test]
async fn a_codex_that_cannot_be_checked_holds_the_pause_as_before() {
    for far in [false, true] {
        let (h, app) = executions_harness().await;
        let id = started_by_hand(&h, 1, "hand").await;
        let send = serde_json::json!({ "session": id, "text": "続けて" });
        assert!(!tool(&app, "project-p", "send_to_session", send).await.0);
        h.emit(vec![as_codex(&id, SessionState::Idle)]);
        if far {
            let port = deck_agent::StopPort::new(0);
            run_outside(&port, &id.0, deck_agent::StartedBy::Manual);
            assert!(port.mark_bot_work(&id.0, 1));
            h.service.set_bot_stop_port(port);
        }
        pause(&h.service);
        h.service.bot_drive().unwrap();
        let status = h.service.bot_status().unwrap();
        let expected = match far {
            true => "bot_pause_supervision_unsupported",
            false => "bot_pause_stop_registration_missing",
        };
        assert_eq!(status.phase, BotPhase::Pausing);
        assert_eq!(status.unresolved[0].code, expected);
        carry_on(&h.service);
        let held = h.service.bot_status().unwrap().unresolved;
        assert_eq!(held[0].code, "bot_pause_manual_hold_required", "{far}");
    }
}

/// 予約中に停止の確認が走っても、フェンスで登録を断れば、次の確認で項目が解消する。
#[tokio::test]
async fn an_item_opened_while_reserving_is_resolved_once_the_registration_is_refused() {
    use deck_agent::{FakeSupervisor, StartedBy, StopError, StopPort, scope_digest};
    let h = harness();
    let port = StopPort::new(0);
    h.service.set_bot_stop_port(port.clone());
    let digest = scope_digest(&["/work", "res-1"]);
    let reservation = port.reserve("res-1", &digest, StartedBy::Bot).unwrap();
    run(&h, pause_none("p1", 0)).unwrap();
    h.service.bot_drive().unwrap();
    assert_eq!(pausing_on(&h), (BotPhase::Pausing, vec!["res-1".into()]));
    let refused = reservation.activate(execution("res-1", StartedBy::Bot, FakeSupervisor::alive()));
    assert_eq!(refused, Err(StopError::Fenced));
    h.service.bot_drive().unwrap();
    assert_eq!(pausing_on(&h), (BotPhase::Paused, vec![]));
}

/// 起こす順番を待っているだけの bot の実行は、停止ポートに何も残っていなければ項目を作らない。前の世代が
/// 未証明で残っていれば、これまでどおり確かめる。
#[tokio::test]
async fn a_queued_bot_run_is_an_item_only_when_an_earlier_generation_is_unproven() {
    use deck_agent::{FakeSupervisor, StartedBy, StopPort};
    for (earlier, expected) in [
        (false, (BotPhase::Paused, vec![])),
        (true, (BotPhase::Pausing, vec!["coord-q".into()])),
    ] {
        let h = harness();
        let port = StopPort::new(0);
        if earlier {
            port.register(execution(
                "coord-q",
                StartedBy::Bot,
                FakeSupervisor::alive(),
            ))
            .unwrap();
        }
        h.service.set_bot_stop_port(port);
        let mut queued = session("coord-q", SessionState::Queued);
        queued.ownership = Ownership::Owned(OwnedProcess { pid: 0 });
        queued.role = Some(SessionRole::Coordinator);
        h.emit(vec![DeckEvent::SessionUpdated(queued)]);
        run(&h, pause_none("p1", 0)).unwrap();
        h.service.bot_drive().unwrap();
        assert_eq!(pausing_on(&h), expected, "{earlier}");
    }
}

/// 旧世代の置き場に移った実行にも別承認を発行でき、強制終了は旧世代の監督者だけに届く。外した世代と、
/// 登録のない世代には発行しない（設計 §4）。
#[tokio::test]
async fn an_approval_reaches_a_displaced_generation_and_no_other() {
    use deck_agent::{ExitProof, FakeSupervisor, StartedBy, StopPort};
    let h = harness();
    let port = StopPort::new(0);
    let supervisors = [
        FakeSupervisor::exited(),
        FakeSupervisor::alive(),
        FakeSupervisor::alive(),
    ];
    let generations: Vec<u64> = supervisors
        .iter()
        .map(|s| {
            let registration = execution("exec-1", StartedBy::Bot, s.clone());
            port.register(registration).unwrap().execution_generation
        })
        .collect();
    // 世代1は終わりを確かめて外した。世代2は旧世代の置き場、世代3は現行の登録。
    assert!(port.retire(
        "exec-1",
        generations[0],
        ExitProof {
            process_group: 4242,
            descendants_gone: true,
            never_launched: false,
        }
    ));
    h.service.set_bot_stop_port(port);
    let paused = run(&h, pause_none("p1", 0)).unwrap().status;
    let issue = |generation: u64, id: &str| BotControlCommand {
        stop_generation: Some(paused.generation),
        execution_id: Some("exec-1".into()),
        execution_generation: Some(generation),
        approval_kind: Some(BotApprovalKind::ForceTerminate),
        ..command(BotOperation::IssueApproval, id, paused.revision)
    };
    for (generation, id) in [(generations[0], "a-retired"), (99, "a-missing")] {
        let refused = run(&h, issue(generation, id)).unwrap_err();
        assert!(
            refused
                .message
                .starts_with("bot_pause_stop_registration_missing"),
            "{refused:?}"
        );
    }
    let approval = run(&h, issue(generations[1], "a-old"))
        .unwrap()
        .issued_id
        .expect("承認の ID");
    let force = BotControlCommand {
        stop_generation: Some(paused.generation),
        execution_id: Some("exec-1".into()),
        execution_generation: Some(generations[1]),
        approval_id: Some(approval),
        ..command(
            BotOperation::ForceTerminate,
            "f1",
            h.service.bot_status().unwrap().revision,
        )
    };
    run(&h, force).unwrap();
    let reached: Vec<u32> = supervisors.iter().map(|s| s.terminations()).collect();
    assert_eq!(reached, [0, 1, 0]);
}

// ---- 停止中の bot の質問 ----

/// 停止の前から続いているターンの中の dot は、停止中に新しい判断待ちを開けない。自分の質問を取り下げることは
/// できる。停止を取り消せば、また聞ける。
#[tokio::test]
async fn a_dot_in_a_running_turn_opens_no_ask_while_pausing() {
    let (h, app) = executions_harness().await;
    let session = started_by_the_dot(&h, &app).await;
    let ask = |question: &str| {
        serde_json::json!({ "question": question, "options": ["A", "B"], "recommended": 0,
            "premise": "pr/1=abc" })
    };
    let (failed, text) = tool(&app, "project-p", "ask_user", ask("前の問い")).await;
    assert!(!failed, "{text}");
    let first: serde_json::Value = serde_json::from_str(&text).unwrap();

    let port = deck_agent::StopPort::new(0);
    let _supervisor = supervise(&h, &port, &session);
    h.service.set_bot_stop_port(port);
    let revision = h.service.bot_status().unwrap().revision;
    let status = run(&h, pause_none("p1", revision)).unwrap().status;
    h.service.bot_drive().unwrap();
    assert_eq!(h.service.bot_status().unwrap().phase, BotPhase::Pausing);

    let before = attention_ids(&h);
    let refused = [
        ("ask_user", ask("停止中の問い")),
        // 前の質問を出し直す形でも断り、前の質問は失効させない。
        (
            "ask_user",
            serde_json::json!({ "question": "出し直し", "options": ["A", "B"], "recommended": 0,
                "replaces": first["attention"] }),
        ),
        (
            "create_track",
            serde_json::json!({ "title": "停止中の Track" }),
        ),
    ];
    for (name, arguments) in refused {
        let (failed, text) = tool(&app, "project-p", name, arguments).await;
        assert!(failed && text.contains("停止中"), "{name}: {text}");
    }
    assert_eq!(attention_ids(&h), before);

    let withdraw = serde_json::json!({ "attention": [first["attention"]] });
    let (failed, text) = tool(&app, "project-p", "supersede_asks", withdraw).await;
    assert!(!failed, "{text}");
    assert_eq!(attention_ids(&h).len(), before.len() - 1);

    let cancel = BotControlCommand {
        confirm: true,
        stop_generation: Some(status.generation),
        ..command(
            BotOperation::CancelPause,
            "c1",
            h.service.bot_status().unwrap().revision,
        )
    };
    run(&h, cancel).unwrap();
    let (failed, text) = tool(&app, "project-p", "ask_user", ask("取り消しのあとの問い")).await;
    assert!(!failed, "{text}");
}

/// 「使っていいよ」の頼みも、停止中は開けない。
#[tokio::test]
async fn a_dot_cannot_ask_for_the_go_ahead_while_paused() {
    let h = harness_full(MemoryStore::default(), None, true, None, devices());
    h.service.poll_works().unwrap();
    let create = CreateCoordinatorRequest {
        project: ProjectId("p".into()),
    };
    let _: Coordinator = read(h.post("/v2/coordinators", &create).await).await;
    let app = mcp_router(h.service.clone());
    pause_to_paused(&h);
    let reason = serde_json::json!({ "reason": "夜のうちに進めたい" });
    let (failed, text) = tool(&app, "project-p", "request_go_ahead", reason).await;
    assert!(failed && text.contains("停止中"), "{text}");
    assert!(attention_ids(&h).is_empty());
}

/// 道具の範囲を絞った dot が範囲の外の道具を呼んでも、停止中は判断待ちを出さない。
#[tokio::test]
async fn a_tool_outside_the_scope_opens_no_ask_while_paused() {
    let (h, app) = executions_harness().await;
    let mut dot = McpServerScope::open(McpCallServer::Dot);
    dot.allow = vec![McpToolKind::Read];
    let scopes = McpScopes { servers: vec![dot] };
    let _: McpScopesView = read(h.put(mcp_scope_paths::MCP_SCOPES, &scopes).await).await;
    let status = pause_to_paused(&h);
    let before = attention_ids(&h);
    let title = serde_json::json!({ "title": "範囲の外" });
    let (failed, text) = tool(&app, "project-p", "create_track", title.clone()).await;
    assert!(failed && text.contains("停止中"), "{text}");
    assert_eq!(attention_ids(&h), before);

    let resume = BotControlCommand {
        confirm: true,
        ..command(BotOperation::Resume, "r1", status.revision)
    };
    run(&h, resume).unwrap();
    let (failed, text) = tool(&app, "project-p", "create_track", title).await;
    assert!(failed && text.contains("判断待ちに回した"), "{text}");
    assert_eq!(attention_ids(&h).len(), before.len() + 1);
}

/// PR の出どころを GitHub で調べる間（`runtime` を持ったまま）に停止したら、Track も承認の判断待ちも作らない。
#[tokio::test]
async fn a_pause_while_the_pr_origin_is_read_writes_nothing() {
    for mode in [ApprovalMode::Auto, ApprovalMode::Manual] {
        let (h, app) = executions_harness().await;
        set_mode(&h, DotWriteKind::CreateTrack, mode, "create").await;
        let mut found = pr(PrState::Open);
        found.number = 42;
        found.origin = Some(PrOrigin {
            cross_repository: false,
            author: "a".into(),
            head_branch: "b".into(),
        });
        let repo = RepoRef {
            owner: "o".into(),
            name: "r".into(),
        };
        h.works.lock().unwrap().prs.push((repo, found));
        let service = h.service.clone();
        *h.before_pr_read.lock().unwrap() = Some(Box::new(move || {
            service
                .bot_command(&owner(), "web", pause_none("p1", 0))
                .unwrap();
        }));
        let before = h.state().await.tracks.len();
        let links = serde_json::json!([{ "kind": "pr", "repo": "o/r", "number": 42 }]);
        let args = serde_json::json!({ "title": "t", "links": links });
        let (failed, text) = tool(&app, "project-p", "create_track", args).await;
        assert!(h.before_pr_read.lock().unwrap().is_none(), "読んでいない");
        assert!(failed && text.contains("bot_pause_fenced"), "{text}");
        assert_eq!(h.state().await.tracks.len(), before);
        assert!(attention_ids(&h).is_empty());
    }
}

/// 引き渡しなしで停止する。
pub(crate) fn pause(service: &deck_service::Service) {
    let revision = service.bot_status().unwrap().revision;
    let request = pause_none(&format!("pause-{revision}"), revision);
    service.bot_command(&owner(), "web", request).unwrap();
}

/// 停止を取り消して、bot を続ける。
pub(crate) fn carry_on(service: &deck_service::Service) {
    let status = service.bot_status().unwrap();
    let cancel = BotControlCommand {
        confirm: true,
        stop_generation: Some(status.generation),
        ..command(
            BotOperation::CancelPause,
            &format!("cancel-{}", status.revision),
            status.revision,
        )
    };
    service.bot_command(&owner(), "web", cancel).unwrap();
}
