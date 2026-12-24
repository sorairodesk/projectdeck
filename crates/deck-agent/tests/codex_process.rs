//! #90 設計 v2.9 §8.1：偽 app-server を**実プロセス**として、既存の `ProcessCliLauncher`（実行役の差し替え）・
//! `CliRuntime`・`ExecutorSession` を通して動かす。外部通信なし。

mod codex_support;

use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};

use codex_support::{DEADLINE, T0, test_profile, ts};
use deck_agent::{
    AgentRuntime, AnswerCause as C, AnswerDelivery as D, ApprovalAnswer, ApprovalChoice,
    ApprovalRecovery as R, CliRuntime, CodexAppServerExecutor, ExecutorRoute, LaunchSpec,
    ProcessCliLauncher,
};
use deck_api::{DeckEvent, HostId, SessionState};
use serde_json::Value;

/// 偽 app-server の実行ファイル（`[[bin]] fake_app_server`。`cargo test` がビルドする）。
fn fake_server() -> PathBuf {
    PathBuf::from(env!("CARGO_BIN_EXE_fake_app_server"))
}

/// 専用の一時ディレクトリ（`target/tmp`）に、作業フォルダとログを作る。
fn scratch(name: &str) -> PathBuf {
    let dir = PathBuf::from(env!("CARGO_TARGET_TMPDIR"))
        .join(format!("codex-{name}-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

fn runtime(clock: i64) -> CliRuntime<ProcessCliLauncher> {
    let launcher =
        ProcessCliLauncher::with_executor(Arc::new(CodexAppServerExecutor::new(test_profile())))
            .with_program(fake_server());
    CliRuntime::new(launcher, HostId("host".into()))
        .with_close_grace(Duration::from_secs(2))
        .with_init_timeouts(Duration::from_secs(10), Duration::from_secs(10))
        .with_clock(move || ts(clock))
}

fn spec(cwd: &PathBuf, env: Vec<(String, String)>) -> LaunchSpec {
    let mut spec = LaunchSpec::work(cwd);
    spec.prompt = Some("go".into());
    spec.env = env;
    spec.generation = Some(codex_support::new_generation());
    spec
}

fn log_frames(log: &PathBuf) -> Vec<Value> {
    std::fs::read_to_string(log)
        .unwrap_or_default()
        .lines()
        .map(|l| serde_json::from_str(l).unwrap())
        .collect()
}

fn wait_for(what: &str, mut cond: impl FnMut() -> bool) {
    let deadline = Instant::now() + Duration::from_secs(20);
    while !cond() {
        assert!(Instant::now() < deadline, "待ちきれなかった: {what}");
        std::thread::sleep(Duration::from_millis(10));
    }
}

#[test]
fn real_child_process_round_trip_answers_the_original_request_id_once() {
    let dir = scratch("roundtrip");
    let log = dir.join("frames.log");
    let mut runtime = runtime(T0);
    let started = runtime
        .start(spec(
            &dir,
            vec![
                ("FAKE_APP_SERVER_LOG".into(), log.display().to_string()),
                ("FAKE_APP_SERVER_REQUEST_ID".into(), "\"req-1\"".into()),
            ],
        ))
        .expect("起動できる");
    assert_eq!(started.cli_version.as_deref(), Some("0.177.4"));
    let mut events = Vec::new();
    wait_for("判断待ち", || {
        events.extend(runtime.drain_events());
        events
            .iter()
            .any(|e| matches!(e, DeckEvent::AttentionOpened(_)))
    });
    let id = events
        .iter()
        .find_map(|e| match e {
            DeckEvent::AttentionOpened(item) => {
                item.permission.as_ref().map(|p| p.request_id.clone())
            }
            _ => None,
        })
        .unwrap();
    // cwd が作業フォルダの外（/）なので、許可はできない。拒否は元の文字列 ID に返る。
    let fp = runtime.approval_fingerprint(&started.id, &id).unwrap();
    let generation = runtime.generation(&started.id).unwrap();
    let answer = |choice| ApprovalAnswer {
        route: ExecutorRoute::CodexAppServer,
        session: started.id.clone(),
        generation,
        request_id: id.clone(),
        fingerprint: fp.clone(),
        decided_by: "user".into(),
        decided_at: ts(T0),
        choice,
        deadline: ts(DEADLINE),
    };
    let out = runtime
        .answer_approval(answer(ApprovalChoice::Deny))
        .unwrap();
    assert_eq!(
        (out.delivery, out.cause, out.recovery),
        (D::Written, C::None, R::NotNeeded)
    );
    wait_for("子が返信を受けた", || {
        log_frames(&log)
            .iter()
            .any(|f| f["result"]["decision"] == "decline")
    });
    let frames = log_frames(&log);
    let decisions: Vec<_> = frames
        .iter()
        .filter(|f| f.pointer("/result/decision").is_some())
        .collect();
    assert_eq!(decisions.len(), 1);
    assert_eq!(decisions[0]["id"], "req-1", "元の要求 ID（文字列）");
    assert_eq!(
        frames
            .iter()
            .filter_map(|f| f["method"].as_str())
            .collect::<Vec<_>>(),
        [
            "initialize",
            "initialized",
            "account/read",
            "thread/start",
            "turn/start"
        ]
    );
    runtime.close(&started.id).unwrap();
}

#[test]
fn real_child_crash_with_pending_approval_fails_the_session_and_sends_no_accept() {
    let dir = scratch("crash");
    let log = dir.join("frames.log");
    let mut runtime = runtime(T0);
    let started = runtime
        .start(spec(
            &dir,
            vec![
                ("FAKE_APP_SERVER_LOG".into(), log.display().to_string()),
                ("FAKE_APP_SERVER_MODE".into(), "crash_after_request".into()),
            ],
        ))
        .expect("起動できる");
    let mut events = Vec::new();
    wait_for("失敗", || {
        events.extend(runtime.drain_events());
        events
            .iter()
            .any(|e| matches!(e, DeckEvent::SessionUpdated(s) if s.state == SessionState::Failed))
    });
    // 保留承認は全て失効し、WaitingPermission は残らない。承認フレームは0件。
    let opened = events
        .iter()
        .filter(|e| matches!(e, DeckEvent::AttentionOpened(_)))
        .count();
    let closed = events
        .iter()
        .filter(|e| matches!(e, DeckEvent::AttentionResolved(r) if r.status == deck_api::AttentionStatus::Dismissed))
        .count();
    assert_eq!(opened, closed);
    assert!(
        log_frames(&log)
            .iter()
            .all(|f| f.pointer("/result/decision").is_none())
    );
    let _ = runtime.close(&started.id);
}

#[test]
fn real_child_with_missing_policy_in_the_thread_response_is_refused() {
    let dir = scratch("badpolicy");
    let log = dir.join("frames.log");
    let mut runtime = runtime(T0);
    let error = runtime
        .start(spec(
            &dir,
            vec![
                ("FAKE_APP_SERVER_LOG".into(), log.display().to_string()),
                ("FAKE_APP_SERVER_MODE".into(), "bad_policy".into()),
            ],
        ))
        .expect_err("起動を断る");
    assert!(format!("{error}").contains("起動を断った"), "{error}");
    std::thread::sleep(Duration::from_millis(100));
    assert!(
        log_frames(&log).iter().all(|f| f["method"] != "turn/start"),
        "初回発話なし"
    );
}
