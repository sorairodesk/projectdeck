//! #90 設計 v2.9 §8.1：偽 app-server を**実プロセス**として、既存の `ProcessCliLauncher`（実行役の差し替え）・
//! `CliRuntime`・`ExecutorSession` を通して動かす。外部通信なし。
//! Codex は上限を付けられる cgroup がないと起きないので、偽の cgroupfs を使う。

#![cfg(target_os = "linux")]

mod codex_support;
/// crate の中の試験と同じ偽の cgroupfs。中の `crate::` は、下の `use` が受ける。
#[allow(dead_code)]
#[path = "../src/testing.rs"]
mod testing;

use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};

use codex_support::{DEADLINE, Place, T0, settings_result, start_ready, ts, verified};
use deck_agent::{
    AgentError, AgentRuntime, AnswerCause as C, AnswerDelivery as D, ApprovalAnswer,
    ApprovalChoice, ApprovalRecovery as R, CliChild, CliLauncher, CliRuntime,
    CodexAppServerExecutor, Executor, ExecutorRoute, HeldChild, LaunchSpec, PreparedLaunch,
    ProcessCliLauncher, ProcessCliReader, ProcessCliWriter, Supervision,
};
use deck_agent::{ExecCgroup, ExecPaths, FakeKernel};
use deck_api::{DeckEvent, HostId, SessionState};
use serde_json::Value;

/// 偽 app-server の実行ファイル（`[[bin]] fake_app_server`。`cargo test` がビルドする）。
fn fake_server() -> PathBuf {
    PathBuf::from(env!("CARGO_BIN_EXE_fake_app_server"))
}

/// 本物の起動役に、実行ごとの cgroup で動くと名乗らせる（試験の機械にはない）。
struct InUnit(ProcessCliLauncher);

impl CliLauncher for InUnit {
    type Writer = ProcessCliWriter;
    type Reader = ProcessCliReader;

    fn executor(&self) -> &dyn Executor {
        self.0.executor()
    }
    fn launch(
        &self,
        spec: &LaunchSpec,
    ) -> Result<CliChild<Self::Writer, Self::Reader>, AgentError> {
        self.0.launch(spec)
    }
    fn launch_held(&self, spec: &LaunchSpec) -> HeldChild<Self::Writer, Self::Reader> {
        self.0.launch_held(spec)
    }
    fn launch_prepared(
        &self,
        spec: &LaunchSpec,
        prepared: &PreparedLaunch,
    ) -> HeldChild<Self::Writer, Self::Reader> {
        self.0.launch_prepared(spec, prepared)
    }
    fn can_hold(&self, spec: &LaunchSpec) -> bool {
        self.0.can_hold(spec)
    }
    fn supervision(&self, _spec: &LaunchSpec) -> Supervision {
        Supervision::ExecutionUnit
    }
}

/// `env` は、設定に書いて子に渡す環境変数。
fn runtime(clock: i64, place: &Place, env: Vec<(String, String)>) -> CliRuntime<InUnit> {
    let mut profile = place.profile();
    profile.binary = Some(verified(&fake_server()));
    profile.env = env;
    let cwd = place.work().to_str().unwrap().to_string();
    let replies: serde_json::Map<_, _> = ["config/read", "configRequirements/read", "hooks/list"]
        .into_iter()
        .map(|method| (method.to_string(), settings_result(method, &cwd).unwrap()))
        .collect();
    let replies = Value::from(replies).to_string();
    profile
        .env
        .push(("FAKE_APP_SERVER_REPLIES".into(), replies));
    let fake = testing::FakeCgroup::new();
    fake.move_below_unit();
    fake.empties
        .store(true, std::sync::atomic::Ordering::SeqCst);
    let launcher =
        ProcessCliLauncher::with_executor(Arc::new(CodexAppServerExecutor::new(profile)))
            .with_exec_cgroup(&fake.ready());
    CliRuntime::new(InUnit(launcher), HostId("host".into()))
        .with_stop_port(deck_agent::StopPort::new(1))
        .with_close_grace(Duration::from_secs(2))
        .with_init_timeouts(Duration::from_secs(10), Duration::from_secs(10))
        .with_clock(move || ts(clock))
}

fn spec(place: &Place) -> LaunchSpec {
    let mut spec = place.spec();
    spec.prompt = Some("go".into());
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
    let place = Place::new("roundtrip");
    let log = place.0.join("frames.log");
    let env = vec![
        ("FAKE_APP_SERVER_LOG".into(), log.display().to_string()),
        ("FAKE_APP_SERVER_REQUEST_ID".into(), "\"req-1\"".into()),
    ];
    let mut runtime = runtime(T0, &place, env);
    let (started, mut events) = start_ready(&mut runtime, spec(&place)).expect("起動できる");
    assert_eq!(started.cli_version.as_deref(), Some("0.177.4"));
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
        stamp: None,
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
            .filter(|method| settings_result(method, "").is_none())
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
    let place = Place::new("crash");
    let log = place.0.join("frames.log");
    let env = vec![
        ("FAKE_APP_SERVER_LOG".into(), log.display().to_string()),
        ("FAKE_APP_SERVER_MODE".into(), "crash_after_request".into()),
    ];
    let mut runtime = runtime(T0, &place, env);
    let (started, mut events) = start_ready(&mut runtime, spec(&place)).expect("起動できる");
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
    let place = Place::new("badpolicy");
    let log = place.0.join("frames.log");
    let env = vec![
        ("FAKE_APP_SERVER_LOG".into(), log.display().to_string()),
        ("FAKE_APP_SERVER_MODE".into(), "bad_policy".into()),
    ];
    let mut runtime = runtime(T0, &place, env);
    let error = start_ready(&mut runtime, spec(&place)).expect_err("起動を断る");
    assert!(format!("{error}").contains("起動を断った"), "{error}");
    std::thread::sleep(Duration::from_millis(100));
    assert!(
        log_frames(&log).iter().all(|f| f["method"] != "turn/start"),
        "初回発話なし"
    );
}
