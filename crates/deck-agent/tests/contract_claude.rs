//! 固定した版の本物の `claude` と Deck の起動・読み方の契約試験（#206）。ログイン・API の鍵・モデルの
//! 呼び出しは使わない。道具の呼び出しと usage は、手元の偽の API（`contract_support`）から返す。版の固定と流し方は `contract/README.md`。
//!
//! 本物の実行ファイルが要るので、ふつうの試験では飛ばす。CI の `contract` の job が流す。

#![cfg(unix)]

mod contract_support;

use std::io::{BufRead, BufReader, Write};
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::mpsc;
use std::time::{Duration, Instant};

use contract_support::{FakeApi, Reply, Tokens};
use deck_agent::{
    AgentRuntime, ClaudeRuntime, LaunchSpec, PermissionDecision, ProcessCliLauncher, StartFrom,
    claude_args,
};
use deck_api::{
    AgentSession, AttentionAnswer, AttentionResolved, AttentionStatus, ContentBlock, DeckEvent,
    HostId, PermissionRequest, SessionId, SessionState, ToolResultBlock, TurnFinished,
};
use serde_json::{Value, json};

const TIMEOUT: Duration = Duration::from_secs(60);

/// 承認の試験で CLI に動かさせるコマンド。試験の作業フォルダに空のファイルを作るだけ。
const COMMAND: &str = "touch contract-marker";

fn pinned_version() -> String {
    let pin: Value = serde_json::from_str(include_str!("../contract/claude-code.json")).unwrap();
    pin["version"].as_str().unwrap().to_string()
}

/// 1つの試験の場所。CLI は、手元のログインや設定を見ないように、空の環境で起こす。
struct Sandbox {
    root: PathBuf,
    claude: PathBuf,
}

impl Sandbox {
    /// `api_key` がなければ未ログイン。あれば偽の鍵で、誰も待っていない口へつなぎに行く。
    fn new(name: &str, api_key: bool) -> Self {
        Self::at(name, api_key, "http://127.0.0.1:9")
    }

    /// 偽の鍵で、`api` の偽の API につなぐ。
    fn with_api(name: &str, api: &FakeApi) -> Self {
        Self::at(name, true, &api.url())
    }

    fn at(name: &str, api_key: bool, base_url: &str) -> Self {
        let real = std::env::var("DECK_CONTRACT_CLAUDE")
            .expect("DECK_CONTRACT_CLAUDE に固定した版の claude の道のりを入れる");
        let root =
            std::env::temp_dir().join(format!("deck-contract-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(root.join("work")).unwrap();
        let key = if api_key {
            "ANTHROPIC_API_KEY=sk-ant-contract-dummy "
        } else {
            ""
        };
        // Deck が起動に付ける変数（executor.rs）だけは通す。
        let script = format!(
            "#!/bin/sh\nexec env -i PATH=/usr/bin:/bin HOME='{home}' CLAUDE_CONFIG_DIR='{home}/.claude' \
             DISABLE_AUTOUPDATER=1 CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC=1 \
             ANTHROPIC_BASE_URL={base_url} {key}\
             CLAUDE_CODE_ENTRYPOINT=\"$CLAUDE_CODE_ENTRYPOINT\" \
             CLAUDE_CODE_EMIT_SESSION_STATE_EVENTS=\"$CLAUDE_CODE_EMIT_SESSION_STATE_EVENTS\" \
             CLAUDE_CODE_BG_TASKS_REPORT_RUNNING=\"$CLAUDE_CODE_BG_TASKS_REPORT_RUNNING\" \
             '{real}' \"$@\"\n",
            home = root.display(),
        );
        let claude = root.join("claude");
        std::fs::write(&claude, script).unwrap();
        std::fs::set_permissions(&claude, std::fs::Permissions::from_mode(0o755)).unwrap();
        Self { root, claude }
    }

    fn runtime(&self) -> ClaudeRuntime {
        ClaudeRuntime::new(
            ProcessCliLauncher::default().with_program(&self.claude),
            HostId("contract".into()),
        )
    }

    fn work(&self, prompt: &str) -> LaunchSpec {
        let mut spec = LaunchSpec::work(self.root.join("work"));
        spec.prompt = Some(prompt.into());
        spec
    }

    fn marker(&self) -> PathBuf {
        self.root.join("work/contract-marker")
    }

    /// CLI が残した会話の記録。
    fn transcript(&self, session: &SessionId) -> String {
        let name = format!("{}.jsonl", session.0);
        let projects = self.root.join(".claude/projects");
        for dir in std::fs::read_dir(&projects).expect("会話の記録がない") {
            let path = dir.unwrap().path().join(&name);
            if path.is_file() {
                return std::fs::read_to_string(path).unwrap();
            }
        }
        panic!("{name} が {} にない", projects.display());
    }
}

impl Drop for Sandbox {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.root);
    }
}

fn until(runtime: &mut ClaudeRuntime, done: impl Fn(&[DeckEvent]) -> bool) -> Vec<DeckEvent> {
    let deadline = Instant::now() + TIMEOUT;
    let mut events = Vec::new();
    while Instant::now() < deadline {
        events.extend(runtime.drain_events());
        if done(&events) {
            return events;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    panic!("出来事が届かない: {events:?}");
}

fn finished(events: &[DeckEvent]) -> Option<&TurnFinished> {
    events.iter().find_map(|event| match event {
        DeckEvent::TurnFinished(turn) => Some(turn),
        _ => None,
    })
}

/// ターンが終わり、セッションが `state` になるまで。
fn turn_until(runtime: &mut ClaudeRuntime, state: SessionState) -> Vec<DeckEvent> {
    until(runtime, |events| {
        finished(events).is_some()
            && events
                .iter()
                .any(|event| matches!(event, DeckEvent::SessionUpdated(s) if s.state == state))
    })
}

/// ターンが終わり、CLI が手の空いたことを知らせるまで。
fn turn(runtime: &mut ClaudeRuntime) -> Vec<DeckEvent> {
    turn_until(runtime, SessionState::Idle)
}

/// 未ログインの CLI が返したエラーの終わり。
fn assert_not_logged_in(events: &[DeckEvent]) {
    let turn = finished(events).unwrap();
    assert!(turn.is_error, "エラーが成功扱いになっている: {turn:?}");
    assert_ne!(
        turn.stop_reason.as_deref(),
        Some("process_exited"),
        "CLI が結果を返さずに終わった"
    );
    assert!(format!("{events:?}").contains("Not logged in"));
}

#[test]
#[ignore = "固定した版の claude が要る"]
fn pinned_version_answers_initialize() {
    let sandbox = Sandbox::new("initialize", false);
    let version = Command::new(&sandbox.claude)
        .arg("--version")
        .output()
        .unwrap();
    let version = String::from_utf8(version.stdout).unwrap();
    assert_eq!(
        version.split_whitespace().next(),
        Some(pinned_version().as_str())
    );

    let mut spec = LaunchSpec::work(sandbox.root.join("work"));
    spec.session_id = Some(SessionId("11111111-1111-4111-8111-111111111111".into()));
    let mut child = Command::new(&sandbox.claude)
        .args(claude_args(&spec).unwrap())
        .current_dir(&spec.cwd)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let mut stdin = child.stdin.take().unwrap();
    let request = json!({ "type": "control_request", "request_id": "contract-init",
        "request": { "subtype": "initialize" } });
    writeln!(stdin, "{request}").unwrap();
    let stdout = child.stdout.take().unwrap();
    let (sender, lines) = mpsc::channel();
    std::thread::spawn(move || {
        for line in BufReader::new(stdout).lines().map_while(Result::ok) {
            if sender.send(line).is_err() {
                break;
            }
        }
    });
    let response = loop {
        let line = lines.recv_timeout(TIMEOUT);
        let Ok(line) = line else {
            let _ = child.kill();
            panic!("initialize の答えがない");
        };
        let value: Value = serde_json::from_str(&line).unwrap();
        if value["type"] == "control_response" {
            break value["response"].clone();
        }
    };
    drop(stdin);
    child.wait().unwrap();
    assert_eq!(response["subtype"], "success");
    assert_eq!(response["request_id"], "contract-init");
    let commands = response["response"]["commands"].as_array().unwrap();
    assert!(commands.iter().any(|command| command["name"] == "compact"));
}

/// 作業の会話の技能の一覧（#2431）：固定した版の `initialize` の答えを読め、組み込みには `builtin` の印が
/// 付き、作業フォルダの技能には付かない。
#[test]
#[ignore = "固定した版の claude が要る"]
fn pinned_version_lists_skills_without_builtin_commands() {
    let sandbox = Sandbox::new("skills", false);
    let skill = sandbox.root.join("work/.claude/skills/deck-probe");
    std::fs::create_dir_all(&skill).unwrap();
    std::fs::write(
        skill.join("SKILL.md"),
        "---\nname: deck-probe\ndescription: contract probe\n---\nbody\n",
    )
    .unwrap();
    let mut runtime = sandbox.runtime();
    let spec = LaunchSpec::work(sandbox.root.join("work"));
    let session = runtime.start(spec).unwrap().id;
    let deadline = Instant::now() + TIMEOUT;
    let skills = loop {
        if let Some(skills) = runtime.skills(&session) {
            break skills;
        }
        assert!(Instant::now() < deadline, "技能の一覧が届かない");
        std::thread::sleep(Duration::from_millis(50));
    };
    let probe = skills.iter().find(|skill| skill.name == "deck-probe");
    assert!(
        probe.is_some_and(|skill| skill.description.contains("contract probe")),
        "{skills:?}"
    );
    assert!(
        !skills.iter().any(|skill| skill.name == "compact"),
        "{skills:?}"
    );
    runtime.close(&session).unwrap();
}

#[test]
#[ignore = "固定した版の claude が要る"]
fn not_logged_in_ends_the_turn_as_an_error() {
    let sandbox = Sandbox::new("error", false);
    let mut runtime = sandbox.runtime();
    let session = runtime.start(sandbox.work("hi")).unwrap().id;
    let events = turn(&mut runtime);
    assert_not_logged_in(&events);
    let version = pinned_version();
    assert!(events.iter().any(|event| matches!(event,
        DeckEvent::SessionUpdated(s) if s.cli_version.as_deref() == Some(version.as_str()))));
    runtime.close(&session).unwrap();
}

#[test]
#[ignore = "固定した版の claude が要る"]
fn interrupt_ends_the_turn_as_interrupted() {
    let sandbox = Sandbox::new("interrupt", true);
    let mut runtime = sandbox.runtime();
    let session = runtime.start(sandbox.work("hi")).unwrap().id;
    // CLI が始まったことを知らせるまで待つ。API にはつながらないので、ターンは再試行のまま続く。
    let version = pinned_version();
    until(&mut runtime, |events| {
        events.iter().any(|event| {
            matches!(event, DeckEvent::SessionUpdated(s)
                if s.cli_version.as_deref() == Some(version.as_str()))
        })
    });
    std::thread::sleep(Duration::from_secs(2));
    assert!(finished(&runtime.drain_events()).is_none());
    runtime.interrupt(&session).unwrap();
    let events = turn_until(&mut runtime, SessionState::Interrupted);
    let ended = finished(&events).unwrap();
    assert!(!ended.is_error, "中断がエラーになっている: {ended:?}");
    assert_eq!(ended.stop_reason.as_deref(), Some("interrupted"));
    runtime.close(&session).unwrap();
}

#[test]
#[ignore = "固定した版の claude が要る"]
fn resume_and_fork_keep_the_history() {
    let sandbox = Sandbox::new("resume", false);
    let mut runtime = sandbox.runtime();
    let first = runtime.start(sandbox.work("contract-first")).unwrap().id;
    turn(&mut runtime);
    runtime.close(&first).unwrap();
    runtime.drain_events();

    let mut spec = sandbox.work("contract-second");
    spec.start = StartFrom::Resume(first.clone());
    spec.first_seq = 100;
    let resumed = runtime.start(spec).unwrap().id;
    assert_eq!(resumed, first);
    assert_not_logged_in(&turn(&mut runtime));
    runtime.close(&resumed).unwrap();
    runtime.drain_events();
    let history = sandbox.transcript(&first);
    assert!(history.contains("contract-first") && history.contains("contract-second"));

    let mut spec = sandbox.work("contract-forked");
    spec.start = StartFrom::Fork(first.clone());
    let forked = runtime.start(spec).unwrap().id;
    assert_ne!(forked, first);
    assert_not_logged_in(&turn(&mut runtime));
    runtime.close(&forked).unwrap();
    let branch = sandbox.transcript(&forked);
    assert!(branch.contains("contract-first") && branch.contains("contract-forked"));
    assert!(!sandbox.transcript(&first).contains("contract-forked"));
}

#[test]
#[ignore = "固定した版の claude が要る"]
fn resuming_a_missing_session_is_an_error() {
    let sandbox = Sandbox::new("missing", false);
    let mut runtime = sandbox.runtime();
    let mut spec = sandbox.work("hi");
    spec.start = StartFrom::Resume(SessionId("22222222-2222-4222-8222-222222222222".into()));
    runtime.start(spec).unwrap();
    let events = until(&mut runtime, |events| finished(events).is_some());
    let ended = finished(&events).unwrap();
    assert!(ended.is_error, "エラーが成功扱いになっている: {ended:?}");
}

/// 権限の確認を求められるまで進める。
fn ask(runtime: &mut ClaudeRuntime) -> PermissionRequest {
    let events = until(runtime, |events| {
        events
            .iter()
            .any(|event| matches!(event, DeckEvent::AttentionOpened(_)))
    });
    let item = events
        .iter()
        .find_map(|event| match event {
            DeckEvent::AttentionOpened(item) => Some(item),
            _ => None,
        })
        .unwrap();
    assert_eq!(item.status, AttentionStatus::Open);
    let permission = item.permission.clone().unwrap();
    assert_eq!(permission.tool_name, "Bash");
    assert_eq!(permission.tool_use_id.as_deref(), Some("toolu_contract_1"));
    assert!(permission.input_preview.contains(COMMAND));
    permission
}

fn resolutions(events: &[DeckEvent]) -> Vec<&AttentionResolved> {
    events
        .iter()
        .filter_map(|event| match event {
            DeckEvent::AttentionResolved(resolved) => Some(resolved),
            _ => None,
        })
        .collect()
}

fn tool_result(events: &[DeckEvent]) -> &ToolResultBlock {
    events
        .iter()
        .filter_map(|event| match event {
            DeckEvent::MessageAppended(message) => Some(&message.blocks),
            _ => None,
        })
        .flatten()
        .find_map(|block| match block {
            ContentBlock::ToolResult(result) => Some(result),
            _ => None,
        })
        .expect("道具の結果がない")
}

fn last_session(events: &[DeckEvent]) -> &AgentSession {
    events
        .iter()
        .rev()
        .find_map(|event| match event {
            DeckEvent::SessionUpdated(session) => Some(session),
            _ => None,
        })
        .unwrap()
}

fn tool_call() -> Reply {
    Reply::bash("toolu_contract_1", COMMAND, Tokens::new(101, 13, 7, 23))
}

fn text() -> Reply {
    Reply::text("contract-done", Tokens::new(211, 17, 31, 41))
}

#[test]
#[ignore = "固定した版の claude が要る"]
fn allowing_a_permission_runs_the_tool() {
    let api = FakeApi::start(vec![tool_call(), text()]);
    let sandbox = Sandbox::with_api("allow", &api);
    let mut runtime = sandbox.runtime();
    let session = runtime.start(sandbox.work("contract-allow")).unwrap().id;
    let permission = ask(&mut runtime);
    assert!(!sandbox.marker().exists(), "答える前に動いている");
    runtime
        .answer_permission(
            &session,
            &permission.request_id,
            PermissionDecision::Allow {
                remember: false,
                updated_input: None,
            },
        )
        .unwrap();
    let events = turn(&mut runtime);
    let resolved = resolutions(&events);
    assert_eq!(resolved.len(), 1);
    assert_eq!(resolved[0].status, AttentionStatus::Answered);
    assert!(matches!(
        resolved[0].answer,
        Some(AttentionAnswer::Allow(_))
    ));
    assert!(!tool_result(&events).is_error);
    assert!(sandbox.marker().exists());
    let ended = finished(&events).unwrap();
    assert!(!ended.is_error);
    assert_eq!(ended.stop_reason.as_deref(), Some("end_turn"));
    let requests = api.requests();
    assert_eq!(requests.len(), 2);
    assert!(requests[1].contains("\"tool_result\""));
    runtime.close(&session).unwrap();
}

#[test]
#[ignore = "固定した版の claude が要る"]
fn denying_a_permission_does_not_run_the_tool() {
    let api = FakeApi::start(vec![tool_call(), text()]);
    let sandbox = Sandbox::with_api("deny", &api);
    let mut runtime = sandbox.runtime();
    let session = runtime.start(sandbox.work("contract-deny")).unwrap().id;
    let permission = ask(&mut runtime);
    runtime
        .answer_permission(
            &session,
            &permission.request_id,
            PermissionDecision::Deny {
                message: "contract-denied".into(),
            },
        )
        .unwrap();
    let events = turn(&mut runtime);
    let resolved = resolutions(&events);
    assert_eq!(resolved.len(), 1);
    assert!(matches!(resolved[0].answer, Some(AttentionAnswer::Deny(_))));
    let result = tool_result(&events);
    assert!(result.is_error, "断った道具が成功扱いになっている");
    assert!(result.preview.contains("contract-denied"));
    assert!(!sandbox.marker().exists());
    // 断っても、ターンは CLI の返事まで進んで終わる。
    assert!(!finished(&events).unwrap().is_error);
    let requests = api.requests();
    assert_eq!(requests.len(), 2);
    assert!(
        requests[1].contains("contract-denied"),
        "断った理由が届かない"
    );
    runtime.close(&session).unwrap();
}

#[test]
#[ignore = "固定した版の claude が要る"]
fn interrupting_before_the_answer_dismisses_the_permission() {
    let api = FakeApi::start(vec![tool_call(), text()]);
    let sandbox = Sandbox::with_api("cancel", &api);
    let mut runtime = sandbox.runtime();
    let session = runtime.start(sandbox.work("contract-cancel")).unwrap().id;
    let permission = ask(&mut runtime);
    runtime.interrupt(&session).unwrap();
    let mut events = turn_until(&mut runtime, SessionState::Interrupted);
    // CLI の取り下げの行が後から来ても、二重には閉じない。
    std::thread::sleep(Duration::from_secs(1));
    events.extend(runtime.drain_events());
    let resolved = resolutions(&events);
    assert_eq!(resolved.len(), 1);
    assert_eq!(resolved[0].status, AttentionStatus::Dismissed);
    assert!(resolved[0].answer.is_none());
    let ended = finished(&events).unwrap();
    assert!(!ended.is_error, "中断がエラーになっている: {ended:?}");
    assert_eq!(ended.stop_reason.as_deref(), Some("interrupted"));
    let late = runtime.answer_permission(
        &session,
        &permission.request_id,
        PermissionDecision::Allow {
            remember: false,
            updated_input: None,
        },
    );
    assert!(late.is_err(), "取り下げた確認に答えられる");
    assert!(!sandbox.marker().exists());
    assert_eq!(api.requests().len(), 1);

    // 会話は続けられる。
    runtime.send(&session, "contract-after").unwrap();
    let events = turn(&mut runtime);
    assert!(!finished(&events).unwrap().is_error);
    assert!(!sandbox.marker().exists());
    runtime.close(&session).unwrap();
}

#[test]
#[ignore = "固定した版の claude が要る"]
fn usage_is_counted_per_turn_and_in_total() {
    let api = FakeApi::start(vec![
        tool_call(),
        text(),
        Reply::text("contract-again", Tokens::new(307, 19, 43, 59)),
    ]);
    let sandbox = Sandbox::with_api("usage", &api);
    let mut runtime = sandbox.runtime();
    let session = runtime.start(sandbox.work("contract-usage")).unwrap().id;
    let permission = ask(&mut runtime);
    runtime
        .answer_permission(
            &session,
            &permission.request_id,
            PermissionDecision::Allow {
                remember: false,
                updated_input: None,
            },
        )
        .unwrap();
    // 1ターンで API を2回呼ぶので、足した数になる。入力には、キャッシュに書いた分も入る。
    let events = turn(&mut runtime);
    let first = finished(&events).unwrap().usage.clone();
    assert_eq!(first.input_tokens, 101 + 13 + 211 + 17);
    assert_eq!(first.output_tokens, 23 + 41);
    assert_eq!(first.cache_read_tokens, 7 + 31);
    assert!(first.cost_usd > 0.0);
    // コンテキストの大きさは、最後の呼び出し1回の分。
    assert_eq!(
        last_session(&events).context_tokens,
        Some(211 + 17 + 31 + 41)
    );

    runtime.send(&session, "contract-usage-again").unwrap();
    let events = turn(&mut runtime);
    let second = finished(&events).unwrap().usage.clone();
    assert_eq!(second.input_tokens, 307 + 19);
    assert_eq!(second.output_tokens, 59);
    assert_eq!(second.cache_read_tokens, 43);
    assert!(second.cost_usd > 0.0);
    let session_now = last_session(&events);
    let total = session_now.usage.clone().unwrap();
    assert_eq!(total.input_tokens, 101 + 13 + 211 + 17 + 307 + 19);
    assert_eq!(total.output_tokens, 23 + 41 + 59);
    assert_eq!(total.cache_read_tokens, 7 + 31 + 43);
    // CLI の累計の費用から、ターンごとの分を取り出せている。
    assert!((total.cost_usd - first.cost_usd - second.cost_usd).abs() < 1e-9);
    assert_eq!(session_now.context_tokens, Some(307 + 19 + 43 + 59));
    assert_eq!(api.requests().len(), 3);
    runtime.close(&session).unwrap();
}

/// 上の試験が使う道のりが、ふつうの試験でも読めることを確かめる。
#[test]
fn the_pin_names_a_version() {
    assert!(pinned_version().split('.').count() == 3);
    assert!(
        Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("contract/README.md")
            .is_file()
    );
}

/// Deck は CLI の申告した権限のモードで、自動の許可を切り替える。起動のときと、ターンの途中で変わった
/// ときの両方で、申告が届くことを確かめる。
#[test]
#[ignore = "固定した版の claude が要る"]
fn the_permission_mode_is_declared_at_start_and_when_it_changes() {
    let enter = Reply::tool(
        "toolu_contract_plan",
        "EnterPlanMode",
        &json!({}),
        Tokens::new(101, 13, 7, 23),
    );
    let api = FakeApi::start(vec![enter, text()]);
    let sandbox = Sandbox::with_api("mode", &api);
    let mut runtime = sandbox.runtime();
    let session = runtime.start(sandbox.work("contract-mode")).unwrap().id;
    let events = turn(&mut runtime);
    let mut modes: Vec<&str> = events
        .iter()
        .filter_map(|event| match event {
            DeckEvent::SessionUpdated(session) => session.permission_mode.as_deref(),
            _ => None,
        })
        .collect();
    modes.dedup();
    assert_eq!(modes, ["default", "plan"]);
    assert_eq!(api.requests().len(), 2);
    runtime.close(&session).unwrap();
}
