//! 状態の一覧に出す、Codex を使えないわけと、残っているかもしれない Codex（#90）。

use std::time::Duration;

use deck_agent::{BinaryRefusal, CodexRefusal, PoolLimits, Supervision};
use deck_service::{CODEX_FILE, CodexPort, load_codex};
use deck_store::{MessageQueue, SendQueueStore};

use crate::codex_start::{Disk, on_codex, ready};
use crate::common::*;
use crate::executor_guards::Guarded;
use crate::send_queue::marks::put;

const WORK_DIR: &str = "/tmp/ws-work";
const NO_SETTING: &str = "この Deck には Codex の設定がない";

fn refused(why: impl Into<String>) -> CodexPort {
    CodexPort::Refused {
        why: why.into(),
        kind: approval_kinds::APPROVAL_POLICY_REJECTED,
    }
}

async fn shown(h: &Harness) -> Option<CodexView> {
    h.state().await.codex
}

fn guards(id: &str, ending: bool) -> Vec<CodexGuard> {
    vec![CodexGuard {
        session: SessionId(id.into()),
        ending,
    }]
}

/// 見回りを1回して、配り直した会話を返す。
async fn look(h: &Harness) -> Vec<String> {
    let before = h.state().await.rev;
    h.service.show_waits_again().unwrap();
    let events = h.service.subscribe(Some(before)).unwrap().backlog;
    let told = events.into_iter().filter_map(|event| match event.event {
        DeckEvent::SessionUpdated(session) => Some(session.id.0),
        _ => None,
    });
    told.collect()
}

/// 設定も残りもない Deck の応答には、欄ごとない。
#[tokio::test]
async fn a_deck_without_codex_says_nothing() {
    for port in [None, Some(CodexPort::Off)] {
        let h = harness();
        if let Some(port) = port {
            h.service.enable_codex(port);
        }
        assert!(look(&h).await.is_empty());
        let state: serde_json::Value = read(h.get("/v2/state").await).await;
        assert!(state["rev"].is_number());
        assert!(state.get("codex").is_none(), "{state}");
    }
}

/// 起動のときのわけは、ファイルは名前だけにし、フォルダのパスと OS のエラーを画面に出さない。パスに空白や日本語があっても
/// 同じ。
#[tokio::test]
async fn the_reason_carries_no_path_or_os_error() {
    let home = tempfile::tempdir().unwrap();
    for name in ["deck", "with space/deck", "日本語/deck"] {
        let dir = home.path().join(name);
        let file = dir.join(CODEX_FILE);
        let open = || {
            let settings = load_codex(&dir.join("config.json"));
            assert!(settings.is_err());
            let limits = PoolLimits::default();
            CodexPort::open(&settings, false, limits, Supervision::ExecutionUnit, &dir).gate()
        };
        // フォルダなので、ファイルとして読めない。
        std::fs::create_dir_all(&file).unwrap();
        let unread = open();
        std::fs::remove_dir(&file).unwrap();
        std::fs::write(&file, "{").unwrap();
        let broken = open();
        let folder = CodexRefusal::Folder(dir.join("codex-home/default"));
        let binary = CodexRefusal::Binary(BinaryRefusal::Unreadable(dir.join("codex")));
        for (port, told) in [
            (unread, "codex.json: Is a directory"),
            (
                broken,
                "codex.json: 1行1文字目が、決まった形でない（program は文字列、projects は企画の ID の列、env は名前と文字列の表）",
            ),
            (
                refused(folder.to_string()),
                "Codex 用のフォルダを、本人だけが使えるフォルダとして用意できない",
            ),
            (
                refused(binary.to_string()),
                "実行ファイルを確かめられない（Unreadable）",
            ),
        ] {
            let h = harness();
            h.service.enable_codex(port);
            let why = shown(&h).await.unwrap().refused;
            assert_eq!(why.as_deref(), Some(told), "{name}");
        }
    }
}

/// 終わらせている途中の Codex は、消えるまで出す。動いている間は出さない。
#[tokio::test]
async fn an_ending_codex_is_shown_until_it_is_gone() {
    let disk = Disk::new("view-ending");
    let d = disk.open();
    let shown_ready = Some(ready());
    assert_eq!(shown(&d.h).await, shown_ready);
    let (id, world) = d.codex("k").await;
    assert!(look(&d.h).await.is_empty());
    assert_eq!(shown(&d.h).await, shown_ready);
    world.descendants_alive.store(true, Ordering::SeqCst);
    let _ = d.h.service.close_session(&id);
    let ending = Some(CodexView {
        guards: guards(&id.0, true),
        ..ready()
    });
    assert_eq!(shown(&d.h).await, ending);
    assert_eq!(look(&d.h).await, [id.0.as_str()]);
    assert!(look(&d.h).await.is_empty(), "変わらなければ、配り直さない");
    world.descendants_alive.store(false, Ordering::SeqCst);
    d.until_free(&disk, &id);
    assert_eq!(shown(&d.h).await, shown_ready);
    assert_eq!(look(&d.h).await, [id.0.as_str()]);
}

/// 起こすのに失敗して残った子も、前の起動が残したものも出す。
#[tokio::test]
async fn a_leftover_of_codex_is_shown_where_codex_can_start() {
    let disk = Disk::new("view-left");
    let d = disk.open_with(None, |codex| {
        codex.fails_after_launch = true;
        codex.script.lock().unwrap().leaves = true;
    });
    let id = d.start(on_codex("k")).unwrap().id;
    assert_eq!(shown(&d.h).await.unwrap().guards, guards(&id.0, true));
    d.h.service.shutdown();
    drop(d);
    let d = disk.open();
    let left = CodexView {
        guards: guards(&id.0, false),
        ..ready()
    };
    assert_eq!(shown(&d.h).await, Some(left));
}

/// 設定を外しても、検査に落ちても、守りが残っている間は、残りとわけを出す。
#[tokio::test]
async fn leftovers_are_shown_whatever_the_setting() {
    let untested = "隔離の確認がない";
    for (port, why, after) in [
        (None, NO_SETTING, None),
        (Some(CodexPort::Off), NO_SETTING, None),
        (Some(refused(untested)), untested, Some(untested)),
    ] {
        let (guard, h) = Guarded::on(WORK_DIR);
        if let Some(port) = port {
            h.service.enable_codex(port);
        }
        let view = |why: &str, guards| CodexView {
            refused: Some(why.into()),
            guards,
            ..CodexView::default()
        };
        assert_eq!(shown(&h).await, Some(view(why, guards("c", false))));
        look(&h).await;
        guard.lift(&h);
        assert_eq!(shown(&h).await, after.map(|why| view(why, Vec::new())));
        assert_eq!(look(&h).await, ["c"]);
        assert!(look(&h).await.is_empty());
    }
}

/// 守りのせいで待っている会話には、続きか発言が待っているものだけを入れる。止めてあるだけの会話は、守りが解けても何も
/// 続けない。
#[tokio::test]
async fn only_conversations_with_something_waiting_are_held() {
    let (dir, other) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let folder = |dir: &tempfile::TempDir| dir.path().to_string_lossy().into_owned();
    let (guard, h) = Guarded::on(&folder(&dir));
    // 守りが解けた後も、欄を残す。
    h.service.enable_codex(refused("まだ"));
    let mut store = guard.place.store();
    for (id, state, waits) in [
        ("user", SessionState::Unknown, Some(MessageQueue::User)),
        ("bot", SessionState::Idle, Some(MessageQueue::Bot)),
        ("parked", SessionState::Idle, None),
        ("lost", SessionState::Unknown, None),
        ("done", SessionState::Done, Some(MessageQueue::User)),
        ("busy", SessionState::Working, Some(MessageQueue::User)),
        ("free", SessionState::Idle, Some(MessageQueue::User)),
        ("seen", SessionState::Idle, None),
    ] {
        let mut claude = session(id, state);
        claude.role = Some(SessionRole::Work);
        claude.cwd = Some(folder(if id == "free" { &other } else { &dir }));
        if id != "seen" {
            claude.ownership = Ownership::Owned(OwnedProcess { pid: 1 });
        }
        h.emit(vec![DeckEvent::SessionUpdated(claude)]);
        if let Some(queue) = waits {
            put(&mut store, &SessionId(id.into()), queue, id);
        }
    }
    // 残っている Codex 自身に残った発言は、守りが解けても渡らない。
    put(&mut store, &SessionId("c".into()), MessageQueue::User, "c");
    let running = SessionId("busy".into());
    let view = deck_agent::PauseView::default();
    let runtime = || h.runtime.0.lock().unwrap();
    runtime().fake.owned.push(running.clone());
    runtime().fake.views.insert(running, view);

    let held = async || -> Vec<String> {
        let held = shown(&h).await.unwrap().held;
        held.into_iter().map(|id| id.0).collect()
    };
    // 起動して最初の回でも配る。
    let told = look(&h).await;
    assert!(
        ["bot", "user"]
            .iter()
            .all(|id| told.contains(&(*id).into()))
    );
    assert_eq!(held().await, ["bot", "user"]);
    assert!(look(&h).await.is_empty());
    store
        .remove_queued_message(&QueuedMessageId("user".into()))
        .unwrap();
    assert_eq!(look(&h).await, ["user"]);
    assert_eq!(held().await, ["bot"]);
    guard.lift(&h);
    assert_eq!(look(&h).await, ["bot", "c"]);
    assert!(held().await.is_empty());
}

/// 守りがある間に、状態の取得・見回り・発言・「止める」が重なっても、どれも返る。
#[tokio::test]
async fn nothing_blocks_beside_a_guard() {
    let dir = tempfile::tempdir().unwrap();
    let (guard, h) = Guarded::on(&dir.path().to_string_lossy());
    let id = SessionId("claude".into());
    let mut claude = session(&id.0, SessionState::Unknown);
    claude.role = Some(SessionRole::Work);
    claude.ownership = Ownership::Owned(OwnedProcess { pid: 1 });
    claude.cwd = Some(dir.path().to_string_lossy().into_owned());
    h.emit(vec![DeckEvent::SessionUpdated(claude)]);
    put(&mut guard.place.store(), &id, MessageQueue::User, "待つ");
    type Call = fn(&deck_service::Service, &SessionId, u32);
    let calls: [Call; 4] = [
        |service, _, _| drop(service.snapshot().unwrap()),
        |service, _, _| service.show_waits_again().unwrap(),
        |service, id, n| drop(service.send_message(id, say("続き", &format!("k{n}")), true)),
        |service, id, _| drop(service.interrupt_session(id)),
    ];
    let (done, wait) = std::sync::mpsc::channel();
    for call in calls {
        let (service, id, done) = (h.service.clone(), id.clone(), done.clone());
        std::thread::spawn(move || {
            (0..30).for_each(|n| call(&service, &id, n));
            done.send(()).unwrap();
        });
    }
    for _ in calls {
        wait.recv_timeout(Duration::from_secs(60))
            .expect("止まった");
    }
}
