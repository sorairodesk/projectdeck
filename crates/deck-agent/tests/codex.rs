//! #90 設計 v2.9 §8.1：Codex app-server の偽プロセス試験（その1：起動・準備・承認の基本）。
//! 外部通信はしない。時刻は注入式の試験時計。

mod codex_support;

use codex_support::*;

use std::sync::atomic::Ordering;
use std::time::Duration;

use deck_agent::{
    AgentError, AgentRuntime, AnswerCause as C, AnswerDelivery as D, ApprovalAnswerErrorKind as K,
    ApprovalAnswerOutcome, ApprovalChoice, ApprovalPolicy, ApprovalRecovery as R, CliLauncher,
    CliRuntime, CodexProfile, Executor, KnownVersion, LaunchKind, LaunchPreparationError as E,
    LaunchPreparationRequest, ProcessCliLauncher, ResumeBinding, SandboxMode, StartFrom, StopPort,
    Supervision,
};
use deck_api::{HostId, SessionId, SessionState};
use serde_json::json;

fn spawn_err(opts: Opts) -> (String, usize) {
    let launcher = launcher(&opts);
    let clock = std::sync::Arc::new(std::sync::atomic::AtomicI64::new(T0));
    let hook = std::sync::Arc::default();
    let mut runtime = runtime_for(&launcher, &clock, &hook, &opts);
    let error = start_ready(&mut runtime, spec(opts.prompt)).expect_err("起動できない");
    let AgentError::Spawn(message) = error else {
        panic!("Spawn 以外: {error:?}");
    };
    (message, launcher.launches.load(Ordering::SeqCst))
}

// ---- 1. initialize → initialized → 認証 → thread → Ready → 初回発話 -------------------------

#[test]
fn handshake_orders_frames_and_sends_first_prompt_only_after_ready() {
    let h = Harness::new();
    let world = h.world();
    h.wait_until_frames(&world, 11);
    // 効いている設定は、thread を始める前と、始めた後の2回読む。
    let read = ["config/read", "configRequirements/read", "hooks/list"];
    let mut expected = vec!["initialize", "initialized", "account/read"];
    expected.extend(read);
    expected.push("thread/start");
    expected.extend(read);
    expected.push("turn/start");
    assert_eq!(world.methods(), expected);
    let frames = world.sent();
    let thread = &frames[6]["params"];
    // 方針と sandbox は thread 要求で明示する（argv ではない）。
    assert_eq!(thread["approvalPolicy"], "on-request");
    assert_eq!(thread["sandbox"], "read-only");
    // 承認の送り先は人に固定して要求する。
    assert_eq!(thread["approvalsReviewer"], "user");
    assert_eq!(frames[10]["params"]["input"][0]["text"], "go");
    assert_eq!(frames[10]["params"]["threadId"], "th1");
}

impl Harness {
    fn wait_until_frames(&self, world: &World, n: usize) {
        let deadline = std::time::Instant::now() + Duration::from_secs(5);
        while world.total_frames() < n {
            assert!(std::time::Instant::now() < deadline, "フレームが足りない");
            std::thread::sleep(Duration::from_millis(5));
        }
    }
}

/// (policy, sandbox type, sandbox 生JSON, reviewer)
type Case<'a> = (
    Option<&'a str>,
    Option<&'a str>,
    Option<serde_json::Value>,
    Option<&'a str>,
);

#[test]
fn mismatched_or_missing_effective_cwd_rejects_start_and_sends_no_prompt() {
    use serde_json::{Value, json};
    // 応答の実効 cwd が、欠落・型違い・相対・別の場所なら、起動を断る。
    for cwd in [
        Value::Null,
        json!(5),
        json!("work"),
        json!("/other"),
        json!("/work/sub"),
    ] {
        let mut opts = Opts::default();
        opts.script.cwd = Some(cwd.clone());
        let launcher = launcher(&opts);
        let clock = std::sync::Arc::new(std::sync::atomic::AtomicI64::new(T0));
        let mut runtime = runtime_for(&launcher, &clock, &std::sync::Arc::default(), &opts);
        assert!(
            start_ready(&mut runtime, spec(Some("go"))).is_err(),
            "{cwd}"
        );
        let world = launcher.worlds.lock().unwrap()[0].clone();
        assert_eq!(world.count_method("turn/start"), 0, "初回発話なし {cwd}");
    }
}

#[test]
fn missing_or_mismatched_policy_sandbox_rejects_and_sends_no_prompt() {
    use serde_json::json;
    // (policy, sandbox type, sandbox 生JSON, reviewer)
    let cases: Vec<Case> = vec![
        (None, Some("readOnly"), None, Some("user")),
        (Some("on-request"), None, None, Some("user")),
        (Some("never"), Some("readOnly"), None, Some("user")),
        (
            Some("on-request"),
            Some("dangerFullAccess"),
            None,
            Some("user"),
        ),
        // 旧形（文字列）は固定版の応答の形ではない。
        (
            Some("on-request"),
            None,
            Some(json!("read-only")),
            Some("user"),
        ),
        (Some("on-request"), None, Some(json!({})), Some("user")),
        // 実効範囲：networkAccess の有効・欠落・型違い、writableRoots の範囲外は拒否（read-only でも network は偽）。
        (
            Some("on-request"),
            None,
            Some(json!({ "type": "readOnly", "networkAccess": true })),
            Some("user"),
        ),
        (
            Some("on-request"),
            None,
            Some(json!({ "type": "readOnly" })),
            Some("user"),
        ),
        (
            Some("on-request"),
            None,
            Some(json!({ "type": "readOnly", "networkAccess": "false" })),
            Some("user"),
        ),
        // 承認の送り先：欠落・自動レビュー・旧名は拒否。
        (Some("on-request"), Some("readOnly"), None, None),
        (
            Some("on-request"),
            Some("readOnly"),
            None,
            Some("auto_review"),
        ),
        (
            Some("on-request"),
            Some("readOnly"),
            None,
            Some("guardian_subagent"),
        ),
    ];
    for (policy, sandbox, raw, reviewer) in cases {
        let mut opts = Opts::default();
        opts.script.policy = policy.map(String::from);
        opts.script.sandbox = sandbox.map(String::from);
        opts.script.sandbox_raw = raw.clone();
        opts.script.reviewer = reviewer.map(String::from);
        let launcher = launcher(&opts);
        let clock = std::sync::Arc::new(std::sync::atomic::AtomicI64::new(T0));
        let mut runtime = runtime_for(&launcher, &clock, &std::sync::Arc::default(), &opts);
        assert!(
            start_ready(&mut runtime, spec(Some("go"))).is_err(),
            "{policy:?} {sandbox:?} {raw:?} {reviewer:?}"
        );
        let world = launcher.worlds.lock().unwrap()[0].clone();
        assert_eq!(world.count_method("turn/start"), 0, "初回発話なし");
    }
}

#[test]
fn bad_init_shape_or_unauthenticated_sends_no_prompt() {
    let mut no_agent = Opts::default();
    no_agent.script.user_agent = None;
    let mut unauth = Opts::default();
    unauth.script.account = serde_json::Value::Null;
    let mut mismatch = Opts::default();
    mismatch.script.user_agent = Some("codex/0.178.0".into());
    let mut no_version = Opts::default();
    no_version.script.user_agent = Some("codex".into());
    for opts in [no_agent, unauth, mismatch, no_version] {
        let (message, launches) = spawn_err(opts);
        assert!(message.contains("起動を断った"), "{message}");
        assert_eq!(launches, 1, "子は起動したが、発話は送らない");
    }
}

#[test]
fn init_timeout_is_a_failed_start_with_no_prompt() {
    let mut opts = Opts::default();
    opts.script.no_init_reply = true;
    let (message, _) = spawn_err(opts);
    assert!(message.contains("初期化の期限切れ"), "{message}");
}

// ---- prepare_launch：版・方針・sandbox・能力・再開束縛 ------------------------------------

/// 起動の入力を読んで検査する。`change` で、頼む内容を変える。
fn prepare_with(
    profile: CodexProfile,
    change: impl FnOnce(&mut LaunchPreparationRequest),
) -> Result<deck_agent::PreparedLaunch, E> {
    let executor = deck_agent::CodexAppServerExecutor::new(profile);
    let spec = spec(None);
    let mut request = LaunchPreparationRequest {
        spec: &spec,
        kind: LaunchKind::Start,
        supervision: Supervision::ExecutionUnit,
        inputs: executor.inspect_launch(&spec),
        resume: None,
    };
    change(&mut request);
    executor.prepare_launch(&request)
}

fn prepare(profile: CodexProfile) -> Result<deck_agent::PreparedLaunch, E> {
    prepare_with(profile, |_| {})
}

#[test]
fn prepare_launch_fails_closed() {
    let ok = || test_profile();
    let mut with_path = ok();
    with_path.env = vec![("PATH".into(), "/usr/bin".into())];
    let prepared = prepare(with_path).expect("通る");
    let binary = ok().binary.unwrap();
    assert_eq!(prepared.program, Some(binary.path));
    assert_eq!(prepared.version.as_deref(), Some("0.177.4"));
    assert_eq!(prepared.argv, ["app-server"]);
    assert_eq!(prepared.approval_policy, Some(ApprovalPolicy::OnRequest));
    assert_eq!(prepared.sandbox, Some(SandboxMode::ReadOnly));
    // 渡す環境は、Deck が決める2つと、設定に書いた値だけ。
    let dirs = ok().dirs.unwrap();
    let path = |path: &std::path::Path| path.to_str().unwrap().to_string();
    assert_eq!(
        prepared.env,
        [
            ("CODEX_HOME".to_string(), path(&dirs.codex_home)),
            ("HOME".to_string(), path(&dirs.home)),
            ("PATH".to_string(), "/usr/bin".to_string()),
        ]
    );
    // その2つは、設定では決められない（検査した場所と違う所を読ませない）。
    for key in ["HOME", "CODEX_HOME"] {
        let mut profile = ok();
        profile.env = vec![(key.into(), "/elsewhere".into())];
        assert_eq!(prepare(profile).unwrap_err(), E::InvalidLaunchSpec);
    }

    // 相対パスは、検査する側と子とで別の場所になる。
    let mut profile = ok();
    profile.dirs.as_mut().unwrap().home = "home".into();
    assert_eq!(prepare(profile).unwrap_err(), E::InvalidLaunchSpec);

    // 子孫の終わりを確かめられない起動（実行ごとの cgroup がない）は断る。
    let plain = |request: &mut LaunchPreparationRequest| {
        request.supervision = Supervision::ProcessWide;
    };
    assert_eq!(
        prepare_with(ok(), plain).unwrap_err(),
        E::SupervisionUnavailable
    );

    // 入力を読めていない。Deck が書く予定の config.toml と違う。
    let unread = |request: &mut LaunchPreparationRequest| request.inputs = None;
    assert_eq!(
        prepare_with(ok(), unread).unwrap_err(),
        E::ApprovalPolicyRejected
    );
    let mut nowhere = ok();
    nowhere.dirs = None;
    assert_eq!(prepare(nowhere).unwrap_err(), E::ApprovalPolicyRejected);
    let place = Place::new("other-config");
    place.put("codex-home/config.toml", "approval_policy = \"never\"\n");
    let mut other = ok();
    other.dirs = place.profile().dirs;
    assert_eq!(prepare(other).unwrap_err(), E::ApprovalPolicyRejected);

    // 隔離を確認できないホスト（未設定・確認が false）では起動しない。
    let mut none = ok();
    none.host_isolation = None;
    assert_eq!(prepare(none).unwrap_err(), E::HostIsolationUnverified);
    let mut denied = ok();
    denied.host_isolation = Some(std::sync::Arc::new(codex_support::StubIsolation(false)));
    assert_eq!(prepare(denied).unwrap_err(), E::HostIsolationUnverified);

    // 版の表は既定で空：どの実行ファイルも通さない。調べていないものも、表にないものも断る。
    let mut empty = ok();
    empty.known_versions = CodexProfile::default().known_versions;
    assert!(empty.known_versions.is_empty());
    let mut unread = ok();
    unread.binary = None;
    let mut unknown = ok();
    unknown.binary.as_mut().unwrap().sha256 = "other".into();
    for profile in [CodexProfile::default(), empty, unread, unknown] {
        assert_eq!(prepare(profile).unwrap_err(), E::BinaryUnverified);
    }
    // 最低版未満は、表にあっても不可。
    static OLD: [KnownVersion; 1] = [KnownVersion {
        version: "0.177.3",
        ..KNOWN[0]
    }];
    let mut old = ok();
    old.known_versions = &OLD;
    assert_eq!(prepare(old).unwrap_err(), E::UnsupportedVersion);

    for policy in [
        ApprovalPolicy::Never,
        ApprovalPolicy::OnFailure,
        ApprovalPolicy::Untrusted,
    ] {
        let mut profile = ok();
        profile.approval_policy = policy;
        assert_eq!(
            prepare(profile).unwrap_err(),
            E::ApprovalPolicyRejected,
            "{policy:?}"
        );
    }
    let mut danger = ok();
    danger.sandbox = SandboxMode::DangerFullAccess;
    assert_eq!(prepare(danger).unwrap_err(), E::SandboxRejected);
    let mut write = ok();
    write.sandbox = SandboxMode::WorkspaceWrite;
    assert_eq!(prepare(write.clone()).unwrap_err(), E::SandboxRejected);
    write.workspace_write_approved = true;
    assert_eq!(
        prepare(write).unwrap().sandbox,
        Some(SandboxMode::WorkspaceWrite)
    );
    let mut auto_review = ok();
    auto_review.review_by_user = false;
    assert_eq!(prepare(auto_review).unwrap_err(), E::ReviewTargetMissing);
    let mut no_cap = ok();
    no_cap.verified_capabilities.pop();
    assert_eq!(prepare(no_cap).unwrap_err(), E::CapabilityUnavailable);

    // 相対パスの作業フォルダと、世代のない・UUID でない起動は不可。
    let executor = deck_agent::CodexAppServerExecutor::new(ok());
    let mut bad = [spec(None), spec(None), spec(None)];
    bad[0].cwd = "relative".into();
    bad[1].generation = None;
    bad[2].generation = Some("1".into());
    for spec in &bad {
        let request = LaunchPreparationRequest {
            spec,
            kind: LaunchKind::Start,
            supervision: Supervision::ExecutionUnit,
            inputs: executor.inspect_launch(spec),
            resume: None,
        };
        assert_eq!(
            executor.prepare_launch(&request).unwrap_err(),
            E::InvalidLaunchSpec
        );
    }
}

#[test]
fn prepare_failure_never_launches_a_process() {
    let mut unknown = test_profile();
    unknown.binary.as_mut().unwrap().sha256 = "other".into();
    for profile in [CodexProfile::default(), unknown] {
        let opts = Opts {
            profile,
            ..Opts::default()
        };
        let (message, launches) = spawn_err(opts);
        assert!(message.contains("binary_unverified"), "{message}");
        assert_eq!(launches, 0, "起動前の検査で断り、プロセスを起動しない");
    }
    let mut launcher = launcher(&Opts::default());
    launcher.supervision = Supervision::ProcessWide;
    let mut runtime =
        CliRuntime::new(launcher.clone(), HostId("h".into())).with_stop_port(StopPort::new(1));
    let error = runtime.start(spec(None)).unwrap_err();
    assert!(error.to_string().contains("supervision_unavailable"));
    assert_eq!(launcher.launches.load(Ordering::SeqCst), 0);

    // `spec` から引数を組み立てる道でも、`--version` を聞く道でも、実行ファイルは動かない。
    let executor = deck_agent::CodexAppServerExecutor::new(test_profile());
    assert_eq!(executor.version_args(), None);
    let plain = ProcessCliLauncher::with_executor(std::sync::Arc::new(executor));
    let plain = plain.with_program("/bin/sh");
    assert!(plain.launch(&spec(None)).is_err());
    assert!(plain.launch_held(&spec(None)).is_err());
}

/// 確認なしの許可が入り得るものがあれば、子を起こさずに断る。
#[test]
fn anything_that_could_allow_without_asking_refuses_the_start() {
    for name in [
        "codex-home/rules/default.rules",
        "codex-home/hooks.json",
        "codex-home/unknown",
        "work/.codex/rules/default.rules",
        "work/.codex/config.toml",
        ".codex/config.toml",
        "etc/codex/rules/default.rules",
        "home/.codex/config.toml",
        "home/.agents/skills",
    ] {
        let place = Place::new("inputs");
        place.put(name, "");
        assert_eq!(start_in(&place, |_| {}), (REFUSED.into(), 0), "{name}");
    }
}

/// 検査のあと、起こす直前までに入力か実行ファイルが変わったら、子は一度もできない。停止ポートにも何も残らない。
#[test]
fn a_change_between_the_check_and_the_launch_never_starts_a_child() {
    for (name, reason) in [
        ("work/.codex/config.toml", REFUSED),
        ("codex-home/rules/default.rules", REFUSED),
        ("codex-home/config.toml", REFUSED),
        ("codex", "起動を断った: binary_unverified"),
    ] {
        let place = Place::new("between");
        let port = StopPort::new(1);
        let seen = std::sync::Arc::new(std::sync::Mutex::new(0));
        let result = start_in(&place, |runtime| {
            runtime.0.before_launch = Some(std::sync::Arc::new({
                let (place, port, seen) = (place.clone(), port.clone(), seen.clone());
                move || {
                    *seen.lock().unwrap() += port.registered().len();
                    place.put(name, "changed");
                }
            }));
            runtime.1 = Some(port.clone());
        });
        assert_eq!(result, (reason.into(), 0), "{name}");
        assert_eq!(*seen.lock().unwrap(), 1, "登録のあとに変えた");
        assert!(port.registered().is_empty() && port.unproven().is_empty());
    }
}

/// 効いている設定が決めた値と違えば、違うと分かった所で止める：thread を始める前なら `thread/start` を、始めた後でも
/// 最初の発言を送らず、子を回収する。
#[test]
fn settings_that_differ_when_read_back_stop_the_start() {
    use serde_json::Value;
    type Case = (&'static str, &'static str, Value);
    let config = |at, value| ("config/read", at, value);
    let cases: Vec<Case> = vec![
        config("/config/approval_policy", json!("never")),
        config("/config/approval_policy", Value::Null),
        config("/config/features/hooks", json!(true)),
        config("/config/features/hooks", json!("false")),
        // 表にない機能を、組織の設定が有効にした。
        config("/config/features/new_thing", json!(true)),
        config("/config/mcp_servers", json!({ "x": { "command": "y" } })),
        config("/config/notify", json!(["cmd"])),
        // 表に書いていなくても断る。
        config("/config/plugins", json!({ "x": {} })),
        config("/config/projects", json!({})),
        config("/config", json!({})),
        (
            "configRequirements/read",
            "/requirements",
            json!({ "hooks": { "x": 1 } }),
        ),
        ("configRequirements/read", "/requirements", json!([])),
        ("configRequirements/read", "", json!({})),
        ("hooks/list", "/data/0/hooks", json!([{ "command": "x" }])),
        ("hooks/list", "/data/0/errors", json!(["読めない"])),
        ("hooks/list", "/data", json!([])),
        ("hooks/list", "", json!({})),
    ];
    let place = Place::new("readback");
    let trusted = json!({ place.work().to_str().unwrap(): { "trust_level": "trusted" } });
    let trusted = config("/config/projects", trusted);
    for (method, at, value) in cases.into_iter().chain([trusted]) {
        for nth in [0, 1] {
            let shown = format!("{method} {at} {value} {nth}回目");
            let mut opts = Opts {
                profile: place.profile(),
                ..Opts::default()
            };
            let value = value.clone();
            opts.script.settings = std::sync::Arc::new(move |called, seen, result| {
                if (called, seen) == (method, nth) {
                    let (parent, name) = at.rsplit_once('/').unwrap_or(("", ""));
                    match name {
                        "" => *result = value.clone(),
                        _ => match result.pointer_mut(parent).unwrap() {
                            Value::Array(list) => {
                                list[name.parse::<usize>().unwrap()] = value.clone()
                            }
                            table => table[name] = value.clone(),
                        },
                    }
                }
            });
            let launcher = launcher(&opts);
            let mut runtime = CliRuntime::new(launcher.clone(), HostId("h".into()))
                .with_stop_port(StopPort::new(1));
            let mut spec = place.spec();
            spec.prompt = Some("go".into());
            let error = start_ready(&mut runtime, spec).expect_err(&shown);
            assert!(
                error.to_string().contains("起動を断った"),
                "{shown}: {error}"
            );
            let world = launcher.worlds.lock().unwrap()[0].clone();
            assert_eq!(world.count_method("thread/start"), nth, "{shown}");
            assert_eq!(world.count_method("turn/start"), 0, "{shown}");
            assert!(world.gone.load(Ordering::SeqCst), "{shown}");
        }
    }
}

/// 起こした後（`initialize` の応答より後）に入力が変わったら、最初の発言を渡さずに回収する。
#[test]
fn a_change_after_the_launch_stops_before_the_first_prompt() {
    for (name, refused) in [
        ("work/.codex/config.toml", true),
        ("codex-home/hooks.json", true),
        ("home/.agents/skills", true),
        // Codex が動くと増えるもの。
        ("codex-home/sessions/one.jsonl", false),
        ("home/.cache/thing", false),
        ("work/new.rs", false),
    ] {
        let place = Place::new("after");
        let mut opts = Opts {
            profile: place.profile(),
            ..Opts::default()
        };
        let put = place.clone();
        opts.script.settings = std::sync::Arc::new(move |_, _, _| put.put(name, ""));
        let launcher = launcher(&opts);
        let mut runtime =
            CliRuntime::new(launcher.clone(), HostId("h".into())).with_stop_port(StopPort::new(1));
        let mut spec = place.spec();
        spec.prompt = Some("go".into());
        let started = start_ready(&mut runtime, spec).map(drop);
        let world = launcher.worlds.lock().unwrap()[0].clone();
        if refused {
            assert_eq!(started, Err(AgentError::Spawn(REFUSED.into())), "{name}");
            assert_eq!(world.count_method("turn/start"), 0, "{name}");
            assert!(world.gone.load(Ordering::SeqCst), "{name}");
        } else {
            started.unwrap_or_else(|error| panic!("{name}: {error}"));
        }
    }
}

const REFUSED: &str = "起動を断った: approval_policy_rejected";

/// `place` で起こし、断った理由と、起こした子の数を返す。
fn start_in(
    place: &Place,
    change: impl FnOnce(&mut (Launcher, Option<StopPort>)),
) -> (String, usize) {
    let opts = Opts {
        profile: place.profile(),
        ..Opts::default()
    };
    let mut parts = (launcher(&opts), None);
    change(&mut parts);
    let (launcher, port) = parts;
    let mut runtime =
        CliRuntime::new(launcher.clone(), HostId("h".into())).with_stop_port(StopPort::new(1));
    if let Some(port) = port {
        runtime = runtime.with_stop_port(port);
    }
    let AgentError::Spawn(message) = start_ready(&mut runtime, place.spec()).unwrap_err() else {
        panic!("Spawn 以外");
    };
    (message, launcher.launches.load(Ordering::SeqCst))
}

/// 世代は起動ごとに違う。同じ設定で起こし直しても、前の起動の判断待ちと ID が重ならず、前の答えは届かない。
#[test]
fn each_launch_needs_its_own_generation() {
    let opts = Opts::default();
    let launcher = launcher(&opts);
    let clock = std::sync::Arc::new(std::sync::atomic::AtomicI64::new(T0));
    let mut h = Harness {
        runtime: runtime_for(&launcher, &clock, &std::sync::Arc::default(), &opts),
        launcher,
        clock,
        hook: std::sync::Arc::default(),
        events: Vec::new(),
        session: SessionId("s1".into()),
        generation: deck_agent::LaunchGeneration(0),
    };
    let mut asked = Vec::new();
    for turn in 0..2 {
        let mut spec = spec(Some("go"));
        spec.session_id = Some(h.session.clone());
        let id = spec.generation.clone().unwrap();
        h.events
            .extend(start_ready(&mut h.runtime, spec.clone()).unwrap().1);
        h.world().settle("turn/start");
        h.generation = h.runtime.generation(&h.session).unwrap();
        assert_eq!(h.generation.to_string(), id);
        h.command_request(json!(7), "ls", work(), None);
        let (request, fingerprint) = h.card(turn);
        assert_eq!(request, format!("cx-{id}-1"));
        asked.push(h.answer(&request, &fingerprint, ApprovalChoice::AllowOnce));
        if turn == 0 {
            h.runtime.close(&h.session).unwrap();
            // 終わったあとでも、同じ世代では起こさない。
            let error = h.runtime.start(spec).unwrap_err();
            assert!(error.to_string().contains("invalid_launch_spec"), "{error}");
            assert_eq!(h.launcher.launches.load(Ordering::SeqCst), 1);
        }
    }
    assert_ne!(asked[0].request_id, asked[1].request_id);
    let stale = h.runtime.answer_approval(asked[0].clone());
    assert_eq!(stale.unwrap_err().kind, K::StaleGeneration);
    assert!(h.world().decisions().is_empty());
    h.runtime.answer_approval(asked[1].clone()).unwrap();
    assert_eq!(h.world().decisions().len(), 1);
}

#[test]
fn resume_requires_the_stored_binding() {
    let binding = ResumeBinding {
        thread_id: "th1".into(),
        cwd: work().into(),
        profile_revision: 0,
    };
    let id = SessionId("s-resume".into());
    let mut spec = spec(None);
    spec.start = StartFrom::Resume(id.clone());
    let executor =
        deck_agent::CodexAppServerExecutor::new(test_profile()).with_resume(binding.clone());
    let request = |resume: Option<ResumeBinding>| LaunchPreparationRequest {
        spec: &spec,
        kind: LaunchKind::Resume,
        supervision: Supervision::ExecutionUnit,
        inputs: executor.inspect_launch(&spec),
        resume,
    };
    assert!(
        executor
            .prepare_launch(&request(Some(binding.clone())))
            .is_ok()
    );
    assert_eq!(
        executor.prepare_launch(&request(None)).unwrap_err(),
        E::ResumeBindingMismatch
    );
    let mut other_cwd = binding.clone();
    other_cwd.cwd = "/other".into();
    assert_eq!(
        executor
            .prepare_launch(&request(Some(other_cwd)))
            .unwrap_err(),
        E::ResumeBindingMismatch
    );
    let mut other_rev = binding.clone();
    other_rev.profile_revision = 9;
    assert_eq!(
        executor
            .prepare_launch(&request(Some(other_rev)))
            .unwrap_err(),
        E::ResumeBindingMismatch
    );

    // 実際の再開：thread/resume に保存済みの thread ID を渡し、応答の thread ID が違えば拒否する。
    let opts = Opts::default();
    let mut l = codex_support::launcher(&opts);
    l.executor = std::sync::Arc::new(
        deck_agent::CodexAppServerExecutor::new(test_profile()).with_resume(binding.clone()),
    );
    let clock = std::sync::Arc::new(std::sync::atomic::AtomicI64::new(T0));
    let mut runtime: CliRuntime<Launcher> =
        runtime_for(&l, &clock, &std::sync::Arc::default(), &opts)
            .with_resume_binding(binding.clone());
    let mut resume = spec.clone();
    resume.generation = Some(new_generation());
    start_ready(&mut runtime, resume.clone()).expect("再開できる");
    let world = l.worlds.lock().unwrap()[0].clone();
    let frames = world.sent();
    let resumed = frames
        .iter()
        .find(|f| f["method"] == "thread/resume")
        .expect("thread/resume");
    assert_eq!(resumed["params"]["threadId"], "th1");
    // 再開でも、方針・sandbox・承認先（人）を明示する。
    assert_eq!(resumed["params"]["approvalPolicy"], "on-request");
    assert_eq!(resumed["params"]["sandbox"], "read-only");
    assert_eq!(resumed["params"]["approvalsReviewer"], "user");

    // 再開の応答が承認先を自動レビュー・欠落・旧形 sandbox で返したら、作業開始前に拒否する。
    for (reviewer, raw, cwd) in [
        (Some("auto_review"), None, None),
        (None, None, None),
        (Some("user"), Some(json!("read-only")), None),
        // 実効 cwd が別の場所（再開でも起動と同じに断る）。
        (Some("user"), None, Some(json!("/other"))),
    ] {
        let mut bad = Opts::default();
        bad.script.reviewer = reviewer.map(String::from);
        bad.script.sandbox_raw = raw;
        bad.script.cwd = cwd;
        let mut lb = codex_support::launcher(&bad);
        lb.executor = std::sync::Arc::new(
            deck_agent::CodexAppServerExecutor::new(test_profile()).with_resume(binding.clone()),
        );
        let mut rb: CliRuntime<Launcher> =
            runtime_for(&lb, &clock, &std::sync::Arc::default(), &bad)
                .with_resume_binding(binding.clone());
        assert!(start_ready(&mut rb, resume.clone()).is_err());
        let w = lb.worlds.lock().unwrap()[0].clone();
        assert_eq!(w.count_method("turn/start"), 0);
    }

    // 応答の thread ID が違う（履歴が見えない・別の履歴）なら拒否。
    let mut wrong = Opts::default();
    wrong.script.thread_id = "other-thread".into();
    let mut l2 = codex_support::launcher(&wrong);
    l2.executor = std::sync::Arc::new(
        deck_agent::CodexAppServerExecutor::new(test_profile()).with_resume(binding.clone()),
    );
    let mut runtime2: CliRuntime<Launcher> =
        runtime_for(&l2, &clock, &std::sync::Arc::default(), &wrong).with_resume_binding(binding);
    assert!(start_ready(&mut runtime2, resume).is_err());
}

// ---- 2. command／file の server 要求・ID の型・元 ID への一回の応答 --------------------------

#[test]
fn command_approval_replies_once_to_the_original_numeric_or_string_id() {
    for rpc in [json!(7), json!("7"), json!("req-abc")] {
        let (mut h, id, fp) = with_command_card(rpc.clone());
        assert_eq!(h.last_state(), Some(SessionState::WaitingPermission));
        let outcome = h
            .runtime
            .answer_approval(h.answer(&id, &fp, ApprovalChoice::AllowOnce))
            .expect("承認できる");
        assert_eq!(
            outcome,
            ApprovalAnswerOutcome::new(D::Written, C::None, R::NotNeeded).unwrap()
        );
        let world = h.world();
        // 元の要求 ID（数値か文字列かも含めて）に accept を一回だけ返す。
        assert_eq!(world.decisions(), vec![(rpc.clone(), "accept".to_string())]);
        // 二度目は、元の送達を変えずに already_consumed。
        let again = h
            .runtime
            .answer_approval(h.answer(&id, &fp, ApprovalChoice::AllowOnce));
        assert_eq!(again.unwrap_err().kind, K::AlreadyConsumed);
        assert_eq!(world.decisions().len(), 1);
        h.assert_closed(&id);
    }
}

/// 子の終わりを知ったあと、子孫を待つ間の発言は、列に入れずに断る（#1550）。
#[test]
fn a_message_after_a_noticed_end_is_refused_while_descendants_remain() {
    let mut h = Harness::try_new(Opts {
        prompt: None,
        ..Opts::default()
    })
    .unwrap();
    let world = h.world();
    world.descendants_alive.store(true, Ordering::SeqCst);
    // 子孫が標準出力を持っているので、読み取りのスレッドは終わりに気づかない。
    world.gone.store(true, Ordering::SeqCst);
    for text in ["a", "b"] {
        let refused = h.runtime.send(&h.session, text).unwrap_err();
        assert_eq!(refused, AgentError::Exited { code: Some(0) }, "{text}");
    }
    assert_eq!(h.runtime.unreaped(), std::slice::from_ref(&h.session));
}

/// パッチの要求を4件（範囲内・範囲外・結合できない・`grantRoot` が境界の外）出した会話。
fn with_file_changes() -> Harness {
    let h = Harness::new();
    let world = h.world();
    let item = |id: &str, path: &str| {
        json!({
            "method": "item/started",
            "params": { "threadId": "th1", "item": { "type": "fileChange", "id": id, "changes": [{ "path": path, "kind": { "type": "update", "move_path": null }, "diff": "@@ -1 +1 @@\n-a\n+b" }] } },
        })
    };
    world.push_json(item("f1", "src/a.rs"));
    world.push_json(item("f2", "../escape.rs"));
    let request = |rpc: i64, item: &str, extra: serde_json::Value| {
        let mut params = json!({ "threadId": "th1", "turnId": "tu1", "itemId": item });
        if let (Some(p), Some(e)) = (params.as_object_mut(), extra.as_object()) {
            p.extend(e.clone());
        }
        json!({ "id": rpc, "method": "item/fileChange/requestApproval", "params": params })
    };
    world.push_json(request(1, "f1", json!({})));
    world.push_json(request(2, "f2", json!({})));
    world.push_json(request(3, "missing", json!({})));
    world.push_json(request(4, "f1", json!({ "grantRoot": "/etc" })));
    h
}

/// 確定したあとの許可が範囲の外なら、返信を作らず、元のターンを止める（A7）。
#[track_caller]
fn assert_out_of_scope(
    result: Result<ApprovalAnswerOutcome, deck_agent::ApprovalAnswerError>,
    shown: &str,
) {
    let want =
        ApprovalAnswerOutcome::new(D::NotSent, C::ScopeRevokedAtAssembly, R::InterruptRequested);
    assert_eq!(result.ok(), want, "{shown}");
}

#[test]
fn file_change_approval_joins_the_item_paths_and_checks_the_scope() {
    // 0.177.4 ではパッチの Allow は出さない：範囲内でも、範囲外・結合不可・grantRoot が境界外でも、許可の返信を作れない。
    for n in 0..4 {
        // 断ると裏で回収が始まり、残りの要求の結び付きも消えるので、1件ごとに起こし直す。
        let mut h = with_file_changes();
        let (id, fp) = h.card(n);
        let answer = h.answer(&id, &fp, ApprovalChoice::AllowOnce);
        assert_out_of_scope(h.runtime.answer_approval(answer), &n.to_string());
        assert!(h.world().decisions().is_empty(), "accept は書かれない");
    }
}

/// コマンドの要求を5件（許可できるのは最初の1件だけ）出した会話。
fn with_commands() -> Harness {
    let h = Harness::new();
    h.command_request(json!(1), "ls", &format!("{}/sub", work()), None);
    h.command_request(json!(2), "rm -rf x", "/elsewhere", None);
    h.command_request(json!(3), "ls", work(), Some(json!(["decline", "cancel"])));
    h.command_request(
        json!(4),
        "ls",
        work(),
        Some(json!([{ "acceptWithExecpolicyAmendment": {} }])),
    );
    h.world().push_json(json!({
        "id": 5, "method": "item/commandExecution/requestApproval",
        "params": { "threadId": "th1", "turnId": "tu1", "itemId": "i", "command": "curl x", "cwd": work(),
                    "networkApprovalContext": { "host": "example.com" } },
    }));
    h
}

#[test]
fn command_scope_rejects_outside_cwd_network_and_missing_accept() {
    // 断ると裏で回収が始まり、残りの要求の結び付きも消えるので、1件ごとに起こし直す。
    let answer = |n: usize, choice| {
        let mut h = with_commands();
        let (id, fp) = h.card(n);
        let answered = h.runtime.answer_approval(h.answer(&id, &fp, choice));
        (answered.map_err(|error| error.kind), h.world().decisions())
    };
    let (allowed, decisions) = answer(0, ApprovalChoice::AllowOnce);
    assert!(allowed.is_ok());
    assert_eq!(decisions, vec![(json!(1), "accept".to_string())]);
    for n in 1..5 {
        let (refused, decisions) = answer(n, ApprovalChoice::AllowOnce);
        let refused = refused.unwrap();
        assert_eq!(refused.cause, C::ScopeRevokedAtAssembly, "{n}");
        assert!(decisions.iter().all(|(_, d)| d != "accept"), "{n}");
    }
    // 許可できなくても、拒否は返せる（acceptForSession・amendment は割り当てない）。
    let (denied, decisions) = answer(2, ApprovalChoice::Deny);
    assert!(denied.is_ok());
    assert!(decisions.iter().all(|(_, d)| d != "accept"));
}

#[test]
fn unsupported_and_unknown_requests_get_no_card_no_accept_and_interrupt_the_turn() {
    let mut h = Harness::new();
    // 初回発話の turn が始まるまで待つ。
    h.command_request(json!(1), "ls", work(), None);
    h.card(0);
    let world = h.world();
    for (n, method) in [
        "item/permissions/requestApproval",
        "mcpServer/elicitation/request",
        "item/network/managedApproval",
        "totally/unknown",
    ]
    .into_iter()
    .enumerate()
    {
        world
            .push_json(json!({ "id": 100 + n, "method": method, "params": { "threadId": "th1" } }));
    }
    let errors = || {
        let sent = world.sent();
        let errors = sent.iter().filter(|f| f["error"]["code"] == -32601);
        errors.count()
    };
    let deadline = std::time::Instant::now() + Duration::from_secs(5);
    while errors() < 4 {
        assert!(std::time::Instant::now() < deadline);
        std::thread::sleep(Duration::from_millis(5));
    }
    // 止めるのは、4件に対して1回だけ。
    assert_eq!(world.count_method("turn/interrupt"), 1);
    h.drain();
    assert_eq!(h.cards().len(), 1, "未対応の要求はカードにしない");
    assert!(world.decisions().is_empty(), "許可を一件も返さない");
    assert_eq!(errors(), 4);
}

#[test]
fn resent_wire_request_does_not_add_a_card_and_conflicting_content_is_refused() {
    let mut h = Harness::new();
    h.command_request(json!(9), "ls", work(), None);
    h.card(0);
    h.command_request(json!(9), "ls", work(), None); // 同じ内容の再送
    h.command_request(json!(9), "rm -rf x", work(), None); // 同じ ID で別内容
    // 別内容の拒否が返るのを待ってから数える（後続の行は順に処理される）。
    let world = h.world();
    let deadline = std::time::Instant::now() + Duration::from_secs(5);
    while !world
        .sent()
        .iter()
        .any(|f| f["error"]["message"] == "conflicting request id")
    {
        assert!(std::time::Instant::now() < deadline);
        std::thread::sleep(Duration::from_millis(5));
    }
    h.drain();
    assert_eq!(h.cards().len(), 1);
    assert!(world.decisions().is_empty());
}

#[test]
fn requests_for_another_thread_are_not_forwarded() {
    let mut h = Harness::new();
    h.world().push_json(json!({
        "id": 1, "method": "item/commandExecution/requestApproval",
        "params": { "threadId": "other", "turnId": "t", "itemId": "i", "command": "ls", "cwd": work() },
    }));
    let world = h.world();
    let deadline = std::time::Instant::now() + Duration::from_secs(5);
    while !world
        .sent()
        .iter()
        .any(|f| f["error"]["message"] == "unexpected request")
    {
        assert!(std::time::Instant::now() < deadline);
        std::thread::sleep(Duration::from_millis(5));
    }
    h.drain();
    assert!(h.cards().is_empty());
}

#[test]
fn answer_with_old_generation_wrong_fingerprint_or_wrong_route_is_refused_with_zero_frames() {
    let (mut h, id, fp) = with_command_card(json!(1));
    let world = h.world();
    let before = world.total_frames();
    let mut stale = h.answer(&id, &fp, ApprovalChoice::AllowOnce);
    stale.generation = deck_agent::LaunchGeneration(h.generation.0 + 1);
    assert_eq!(
        h.runtime.answer_approval(stale).unwrap_err().kind,
        K::StaleGeneration
    );
    let bad_fp = h.answer(&id, "not-the-fingerprint", ApprovalChoice::AllowOnce);
    assert_eq!(
        h.runtime.answer_approval(bad_fp).unwrap_err().kind,
        K::FingerprintMismatch
    );
    let mut claude = h.answer(&id, &fp, ApprovalChoice::AllowOnce);
    claude.route = deck_agent::ExecutorRoute::ClaudeCode;
    assert_eq!(
        h.runtime.answer_approval(claude).unwrap_err().kind,
        K::WrongRoute
    );
    let unknown = h.answer("no-such-request", &fp, ApprovalChoice::AllowOnce);
    assert_eq!(
        h.runtime.answer_approval(unknown).unwrap_err().kind,
        K::RpcBindingMissing
    );
    // Claude 互換の経路を Codex に呼んでも、何も消費せず何も書かない。
    assert!(
        h.runtime
            .answer_permission(
                &h.session,
                &id,
                deck_agent::PermissionDecision::Allow {
                    remember: false,
                    updated_input: None
                }
            )
            .is_err()
    );
    assert_eq!(world.total_frames(), before);
    // 拒否された呼出しは何も消費していないので、正しい回答はまだ通る。
    assert!(
        h.runtime
            .answer_approval(h.answer(&id, &fp, ApprovalChoice::AllowOnce))
            .is_ok()
    );
}

#[test]
fn eof_with_pending_approval_expires_everything_and_never_accepts() {
    let (mut h, id, fp) = with_command_card(json!(1));
    let world = h.world();
    world.crash();
    h.wait_until("失敗", |h| h.last_state() == Some(SessionState::Failed));
    assert_eq!(h.resolved().len(), 1, "保留承認は失効する");
    assert_eq!(h.resolved()[0].status, deck_api::AttentionStatus::Dismissed);
    assert!(world.decisions().is_empty());
    // 失効後の回答は束縛がなく、監督記録にも開いた要求がないので回収は始めない。
    let late = h
        .runtime
        .answer_approval(h.answer(&id, &fp, ApprovalChoice::AllowOnce));
    let error = late.unwrap_err();
    assert_eq!(error.kind, K::RpcBindingMissing);
    assert_eq!(error.recovery, R::NotNeeded);
    assert!(world.decisions().is_empty());
}

#[test]
fn corrupt_required_frame_stops_the_child_and_expires_pending() {
    let (mut h, _id, _fp) = with_command_card(json!(1));
    let world = h.world();
    world.push("{ this is not json");
    h.wait_until("失敗", |h| h.last_state() == Some(SessionState::Failed));
    h.wait_until("子を止める", |_| {
        world.kills.load(Ordering::SeqCst) == 1
    });
    assert!(world.decisions().is_empty());
}

/// 同じパスへのパッチの要求を3件（変更の内容が違う2件と、内容のない1件）出した会話。
fn with_patches_of_one_path() -> Harness {
    let h = Harness::new();
    let world = h.world();
    let item = |id: &str, diff: Option<&str>| {
        let mut change =
            json!({ "path": "src/a.rs", "kind": { "type": "update", "move_path": null } });
        if let Some(d) = diff {
            change["diff"] = json!(d);
        }
        json!({
            "method": "item/started",
            "params": { "threadId": "th1", "item": { "type": "fileChange", "id": id, "changes": [change] } },
        })
    };
    world.push_json(item("f1", Some("-a\n+b")));
    world.push_json(item("f2", Some("-a\n+DIFFERENT")));
    world.push_json(item("f3", None));
    for (rpc, id) in [(1, "f1"), (2, "f2"), (3, "f3")] {
        world.push_json(json!({
            "id": rpc, "method": "item/fileChange/requestApproval",
            "params": { "threadId": "th1", "turnId": "tu1", "itemId": id },
        }));
    }
    h
}

#[test]
fn file_change_fingerprint_binds_the_patch_content_not_only_the_path() {
    let mut h = with_patches_of_one_path();
    let (first, second) = (h.card(0).1, h.card(1).1);
    assert_ne!(first, second, "同じパスでも変更内容が違えば指紋が違う");
    // パッチの Allow は出さない（内容を照合できるものも、できないものも）。断ると裏で回収が始まり、残りの要求の
    // 結び付きも消えるので、1件ごとに起こし直す。
    for n in [0, 2] {
        let mut h = with_patches_of_one_path();
        let (id, fp) = h.card(n);
        let answer = h.answer(&id, &fp, ApprovalChoice::AllowOnce);
        assert_out_of_scope(h.runtime.answer_approval(answer), &n.to_string());
        assert!(h.world().decisions().is_empty());
    }
}

fn started_item(id: &str, changes: serde_json::Value) -> serde_json::Value {
    json!({ "method": "item/started", "params": { "threadId": "th1", "item": { "type": "fileChange", "id": id, "changes": changes } } })
}

fn patch_request(rpc: i64, item: &str) -> serde_json::Value {
    json!({ "id": rpc, "method": "item/fileChange/requestApproval",
        "params": { "threadId": "th1", "turnId": "tu1", "itemId": item } })
}

#[test]
fn patch_allow_is_refused_for_every_change_shape_and_no_accept_is_written() {
    let ok = json!({ "path": "src/a.rs", "kind": { "type": "update", "move_path": null }, "diff": "-a\n+b" });
    let cases = [
        // 範囲内の1件だけ → 許可できる。
        ("good", json!([ok])),
        // 移動先が範囲外。
        (
            "move_out",
            json!([{ "path": "src/a.rs", "kind": { "type": "update", "move_path": "../x.rs" }, "diff": "-a\n+b" }]),
        ),
        // 移動先が文字列ではない。
        (
            "move_type",
            json!([{ "path": "src/a.rs", "kind": { "type": "update", "move_path": 5 }, "diff": "-a\n+b" }]),
        ),
        // 空 diff。
        (
            "empty",
            json!([{ "path": "src/a.rs", "kind": { "type": "update", "move_path": null }, "diff": "" }]),
        ),
        // 種別欠落・未知の種別。
        ("no_kind", json!([{ "path": "src/a.rs", "diff": "-a" }])),
        (
            "bad_kind",
            json!([{ "path": "src/a.rs", "kind": { "type": "weird" }, "diff": "-a" }]),
        ),
        // 良い1件と欠落した1件：欠落を飛ばして許可してはならない。
        ("one_missing", json!([ok, { "diff": "-a" }])),
        ("one_not_object", json!([ok, 7])),
    ];
    for (name, changes) in cases {
        // 断ると裏で回収が始まるので、1件ごとに起こし直す。
        let mut h = Harness::new();
        let world = h.world();
        world.push_json(started_item(name, changes));
        world.push_json(patch_request(1, name));
        let (id, fp) = h.card(0);
        let answer = h.answer(&id, &fp, ApprovalChoice::AllowOnce);
        let result = h.runtime.answer_approval(answer);
        // 検査を通る "good" も含めて、パッチの Allow は出さない（検査そのものは codex.rs の単体試験）。
        assert_out_of_scope(result, name);
        assert!(world.decisions().is_empty());
    }
}

#[test]
fn patch_update_revokes_the_old_approval_and_represents_the_latest_patch() {
    let mut h = Harness::new();
    let world = h.world();
    let change = |diff: &str| json!([{ "path": "src/a.rs", "kind": { "type": "update", "move_path": null }, "diff": diff }]);
    world.push_json(started_item("p1", change("-a\n+b")));
    world.push_json(patch_request(1, "p1"));
    let (old_id, old_fp) = h.card(0);
    // 同じ内容の更新は旧承認のまま。
    world.push_json(json!({ "method": "item/fileChange/patchUpdated",
        "params": { "threadId": "th1", "turnId": "tu1", "itemId": "p1", "changes": change("-a\n+b") } }));
    // 別スレッドの更新は読まない。
    world.push_json(json!({ "method": "item/fileChange/patchUpdated",
        "params": { "threadId": "other", "turnId": "tu1", "itemId": "p1", "changes": change("-a\n+OTHER") } }));
    // 内容が変わった更新：旧承認は失効し、最新で出し直す。
    world.push_json(json!({ "method": "item/fileChange/patchUpdated",
        "params": { "threadId": "th1", "turnId": "tu1", "itemId": "p1", "changes": change("-a\n+DIFFERENT") } }));
    let (new_id, new_fp) = h.card(1);
    assert_eq!(h.cards().len(), 2, "同一内容・別スレッドでは出し直さない");
    assert_ne!(old_id, new_id);
    assert_ne!(old_fp, new_fp);
    // 旧承認への回答は拒否され、元の要求には何も返さない。
    assert!(
        h.runtime
            .answer_approval(h.answer(&old_id, &old_fp, ApprovalChoice::AllowOnce))
            .is_err()
    );
    assert!(world.decisions().is_empty());
    // 最新のパッチにも Allow は出さない（拒否が通ることは patch_decline_is_still_written_… で確かめる）。
    let answer = h.answer(&new_id, &new_fp, ApprovalChoice::AllowOnce);
    assert_out_of_scope(h.runtime.answer_approval(answer), "最新");
    assert!(world.decisions().is_empty());
}

// ---- 差分の更新と writer 直前の送信判定（同じ排他） ---------------------------------------------

fn patch_changes(diff: &str) -> serde_json::Value {
    json!([{ "path": "src/a.rs", "kind": { "type": "update", "move_path": null }, "diff": diff }])
}

fn patch_updated_line(diff: &str) -> String {
    json!({ "method": "item/fileChange/patchUpdated",
        "params": { "threadId": "th1", "turnId": "tu1", "itemId": "p1", "changes": patch_changes(diff) } })
    .to_string()
}

/// 回答を組み立てた後、writer の検査の直前に `line` を受信させて、`choice` で答える。
/// Allow は返信を組み立てる前に止まるので、writer の検査には届かない（フックは使われない）。
fn answer_with_line_before_writer(
    line: &str,
    choice: ApprovalChoice,
) -> (
    World,
    Result<ApprovalAnswerOutcome, deck_agent::ApprovalAnswerError>,
) {
    let mut h = Harness::new();
    let world = h.world();
    world.push_json(started_item("p1", patch_changes("-a\n+b")));
    world.push_json(patch_request(1, "p1"));
    let (id, fp) = h.card(0);
    *h.hook.lock().unwrap() = Hook::Line(line.to_string());
    let result = h.runtime.answer_approval(h.answer(&id, &fp, choice));
    (world, result)
}

// パッチの Allow は 0.177.4 では出さない（承認の返信に版を載せる欄が無く、旧版への accept を
// 送信側の排他だけでは防げないため）。更新が届く時点ごとに、accept が書かれないことを確かめる。

#[test]
fn patch_allow_is_refused_when_the_update_arrives_before_the_check() {
    // 検査の前（回答の前）に更新：最新の版でも Allow は出せず、何も書かれない。
    let mut h = Harness::new();
    let world = h.world();
    world.push_json(started_item("p1", patch_changes("-a\n+b")));
    world.push_json(patch_request(1, "p1"));
    world.push(patch_updated_line("-a\n+CHANGED"));
    let (id, fp) = h.card(1);
    let result = h
        .runtime
        .answer_approval(h.answer(&id, &fp, ApprovalChoice::AllowOnce));
    assert_out_of_scope(result, "更新");
    assert!(world.decisions().is_empty());
}

#[test]
fn patch_allow_is_refused_when_the_update_arrives_just_after_the_check() {
    // 検査の直後（writer の直前）に更新：Allow は返信を組み立てる前に止まり、accept は書かれない。
    let (world, result) = answer_with_line_before_writer(
        &patch_updated_line("-a\n+CHANGED"),
        ApprovalChoice::AllowOnce,
    );
    assert_out_of_scope(result, "更新");
    assert!(world.decisions().is_empty(), "旧版への許可は書かれない");
}

#[test]
fn patch_allow_is_refused_even_when_the_update_changes_nothing() {
    let (world, result) =
        answer_with_line_before_writer(&patch_updated_line("-a\n+b"), ApprovalChoice::AllowOnce);
    assert_out_of_scope(result, "更新");
    assert!(world.decisions().is_empty());
}

#[test]
fn patch_decline_is_still_written_when_an_update_arrives_at_the_writer() {
    // 拒否は版に依らず安全：writer 直前に更新が届いても、元の RPC ID に decline が1回返る。
    let (world, result) =
        answer_with_line_before_writer(&patch_updated_line("-a\n+CHANGED"), ApprovalChoice::Deny);
    assert_eq!(result.expect("結果の行").delivery, D::Written);
    assert_eq!(world.decisions(), vec![(json!(1), "decline".to_string())]);
}

#[test]
fn switching_to_another_turn_before_the_writer_stops_the_command_accept() {
    // コマンド承認：承認の束縛した turn（tu1）と今の turn が違えば、許可は書かない。
    let (mut h, id, fp) = with_command_card(json!(1));
    let world = h.world();
    let line = json!({ "method": "turn/started", "params": { "threadId": "th1", "turn": { "id": "tu2" } } }).to_string();
    *h.hook.lock().unwrap() = Hook::Line(line);
    let result = h
        .runtime
        .answer_approval(h.answer(&id, &fp, ApprovalChoice::AllowOnce));
    assert_eq!(result.expect("結果の行").delivery, D::NotSent);
    assert!(world.decisions().is_empty());
}
