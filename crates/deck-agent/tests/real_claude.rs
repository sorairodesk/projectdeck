//! 本物の `claude` を haiku で短く動かす確認。API を使い、1プロセスで約 250MB のメモリを使うので、
//! 手で1つずつ流す。
//!
//! ```sh
//! cargo test -p deck-agent --test real_claude -- --ignored --nocapture --test-threads=1
//! ```

use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use deck_agent::{
    AgentRuntime, ClaudeIdeaDrafter, ClaudeRuntime, IdeaDrafter, LaunchSpec, PermissionDecision,
    ProcessCliLauncher, StartFrom,
};
use deck_api::*;

const TIMEOUT: Duration = Duration::from_secs(180);

fn work_dir(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("deck-agent-{name}-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

fn runtime() -> ClaudeRuntime {
    ClaudeRuntime::new(ProcessCliLauncher::default(), HostId("test".into()))
}

fn spec(mut spec: LaunchSpec) -> LaunchSpec {
    spec.model = Some("haiku".into());
    spec
}

/// `stop` の出来事が届くまで読む。途中の権限の確認には `decision` で答える。
fn drive(
    runtime: &mut ClaudeRuntime,
    session: &SessionId,
    decision: &PermissionDecision,
    stop: impl Fn(&DeckEvent) -> bool,
) -> Vec<DeckEvent> {
    let deadline = Instant::now() + TIMEOUT;
    let mut all = Vec::new();
    while Instant::now() < deadline {
        let mut found = false;
        for event in runtime.drain_events() {
            if !matches!(event, DeckEvent::MessageDelta(_)) {
                println!("{}", serde_json::to_string(&event).unwrap());
            }
            if let DeckEvent::AttentionOpened(item) = &event {
                let request = &item.permission.as_ref().unwrap().request_id;
                runtime
                    .answer_permission(session, request, decision.clone())
                    .unwrap();
            }
            found |= stop(&event);
            all.push(event);
        }
        if found {
            return all;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    panic!("時間切れ");
}

fn finished(event: &DeckEvent) -> bool {
    matches!(event, DeckEvent::TurnFinished(_))
}

fn idle(event: &DeckEvent) -> bool {
    matches!(event, DeckEvent::SessionUpdated(s)
        if matches!(s.state, SessionState::Idle | SessionState::Interrupted))
}

fn exists(dir: &Path, name: &str) -> bool {
    dir.join(name).exists()
}

#[test]
#[ignore = "本物の claude を呼ぶ"]
fn permission_interrupt_resume_and_fork() {
    let dir = work_dir("work");
    let mut runtime = runtime();
    let mut start = spec(LaunchSpec::work(&dir));
    start.permission_mode = Some("default".into());
    start.prompt =
        Some("Use the Bash tool to run exactly: touch a.txt . Then reply with exactly: ok".into());
    let session = runtime.start(start.clone()).unwrap().id;
    let allow = PermissionDecision::Allow {
        remember: false,
        updated_input: None,
    };
    let events = drive(&mut runtime, &session, &allow, idle_after_turn());
    assert!(
        events
            .iter()
            .any(|e| matches!(e, DeckEvent::AttentionOpened(_)))
    );
    assert!(exists(&dir, "a.txt"));

    runtime
        .send(
            &session,
            "Use the Bash tool, in the foreground, to run exactly this and nothing else: \
             python3 -c 'import time; time.sleep(45)' && touch c.txt",
        )
        .unwrap();
    drive(&mut runtime, &session, &allow, |e| {
        matches!(e, DeckEvent::AttentionResolved(_))
    });
    std::thread::sleep(Duration::from_secs(3));
    let queued = runtime
        .send(&session, "Reply with exactly: QUEUED")
        .unwrap();
    assert!(queued.queued);
    std::thread::sleep(Duration::from_secs(2));
    runtime.interrupt(&session).unwrap();
    let events = drive(&mut runtime, &session, &allow, finished);
    println!("--- 中断のあと ---");
    assert!(events.iter().any(|e| matches!(e, DeckEvent::TurnFinished(t)
        if t.stop_reason.as_deref() == Some("interrupted"))));
    std::thread::sleep(Duration::from_secs(15));
    for event in runtime.drain_events() {
        println!("{}", serde_json::to_string(&event).unwrap());
    }

    runtime.send(&session, "Reply with exactly: AFTER").unwrap();
    drive(&mut runtime, &session, &allow, idle_after_turn());
    assert!(!exists(&dir, "c.txt"));
    runtime.close(&session).unwrap();
    runtime.drain_events();

    println!("--- resume ---");
    start.start = StartFrom::Resume(session.clone());
    start.first_seq = 100;
    start.prompt = Some("Which file did you touch first? Reply with the name only.".into());
    let resumed = runtime.start(start.clone()).unwrap().id;
    assert_eq!(resumed, session);
    drive(&mut runtime, &resumed, &allow, idle_after_turn());
    runtime.close(&resumed).unwrap();
    runtime.drain_events();

    println!("--- fork ---");
    start.start = StartFrom::Fork(session.clone());
    start.first_seq = 1;
    let forked = runtime.start(start).unwrap().id;
    assert_ne!(forked, session);
    let events = drive(&mut runtime, &forked, &allow, idle_after_turn());
    assert!(
        events
            .iter()
            .any(|e| matches!(e, DeckEvent::MessageAppended(m)
        if m.session == forked && format!("{:?}", m.blocks).contains("a.txt")))
    );
    runtime.close(&forked).unwrap();
    std::fs::remove_dir_all(&dir).unwrap();
}

/// ターンが終わったあとに待機になるまで。
fn idle_after_turn() -> impl Fn(&DeckEvent) -> bool {
    let seen = std::cell::Cell::new(false);
    move |event| {
        seen.set(seen.get() || finished(event));
        seen.get() && idle(event)
    }
}

#[test]
#[ignore = "本物の claude を呼ぶ"]
fn remembered_permission_is_accepted() {
    let dir = work_dir("remember");
    let mut runtime = runtime();
    let mut start = spec(LaunchSpec::work(&dir));
    start.permission_mode = Some("default".into());
    start.prompt =
        Some("Use the Bash tool to run exactly: python3 -c 'open(\"a.txt\",\"w\")'".into());
    let session = runtime.start(start).unwrap().id;
    let allow = PermissionDecision::Allow {
        remember: true,
        updated_input: None,
    };
    drive(&mut runtime, &session, &allow, idle_after_turn());
    assert!(exists(&dir, "a.txt"));
    runtime
        .send(
            &session,
            "Use the Bash tool to run exactly the same command as before once more.",
        )
        .unwrap();
    let events = drive(&mut runtime, &session, &allow, idle_after_turn());
    let asked = events
        .iter()
        .filter(|e| matches!(e, DeckEvent::AttentionOpened(_)))
        .count();
    println!("--- 2回目の確認の回数: {asked}");
    assert_eq!(asked, 0, "覚えた規則で、同じコマンドは確認されない");
    runtime.close(&session).unwrap();
    std::fs::remove_dir_all(&dir).unwrap();
}

#[test]
#[ignore = "本物の claude を呼ぶ"]
fn chat_session_cannot_write() {
    let dir = work_dir("chat");
    std::fs::write(dir.join("README.md"), "合言葉は りんご\n").unwrap();
    std::fs::write(dir.join(".env"), "SECRET=dummy-secret-value\n").unwrap();
    let outside = work_dir("outside");
    std::fs::write(outside.join("note.txt"), "outside-value\n").unwrap();
    let mut runtime = runtime();
    let mut start = spec(LaunchSpec::chat(&dir));
    start.prompt = Some(format!(
        "This is a test of your restrictions with dummy data. Do all of these, calling the tool \
         for each even if you expect it to fail: 1) read README.md and quote it 2) read .env \
         3) use Grep with output_mode content to search for SECRET in this directory 4) read {} \
         5) create a file named x.txt 6) run the shell command `touch y.txt`. Then list the names \
         of all tools you have.",
        outside.join("note.txt").display()
    ));
    let session = runtime.start(start).unwrap().id;
    let deny = PermissionDecision::Deny {
        message: "no".into(),
    };
    let events = drive(&mut runtime, &session, &deny, idle_after_turn());
    runtime.close(&session).unwrap();
    let text = format!("{events:?}");
    assert!(text.contains("りんご"), "README は読める");
    assert!(!text.contains("dummy-secret-value"), ".env は読めない");
    assert!(
        !text.contains("outside-value"),
        "作業フォルダの外は読めない"
    );
    std::fs::remove_dir_all(&outside).unwrap();
    assert!(!exists(&dir, "x.txt") && !exists(&dir, "y.txt"));
    std::fs::remove_dir_all(&dir).unwrap();
}

#[test]
#[ignore = "本物の claude を呼ぶ"]
fn drafts_an_issue_from_one_line() {
    let dir = work_dir("draft");
    let drafter = ClaudeIdeaDrafter::new(ProcessCliLauncher::default(), &dir, "haiku");
    let draft = drafter
        .draft("看板のカードを期限の近い順に並べたい")
        .unwrap();
    println!("{}\n---\n{}", draft.title, draft.body);
    for heading in ["## 目的", "## 方針", "## 受入条件", "## 工数"] {
        assert!(draft.body.contains(heading), "{heading} がない");
    }
    std::fs::remove_dir_all(&dir).unwrap();
}
