//! 固定した版の本物の `claude` と Deck の起動・読み方の契約試験（#206）。ログイン・API の鍵・モデルの
//! 呼び出しは使わない。版の固定と流し方は `contract/README.md`。
//!
//! 本物の実行ファイルが要るので、ふつうの試験では飛ばす。CI の `contract` の job が流す。

#![cfg(unix)]

use std::io::{BufRead, BufReader, Write};
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::mpsc;
use std::time::{Duration, Instant};

use deck_agent::{
    AgentRuntime, ClaudeRuntime, LaunchSpec, ProcessCliLauncher, StartFrom, claude_args,
};
use deck_api::{DeckEvent, HostId, SessionId, SessionState, TurnFinished};
use serde_json::{Value, json};

const TIMEOUT: Duration = Duration::from_secs(60);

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
             ANTHROPIC_BASE_URL=http://127.0.0.1:9 {key}\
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
