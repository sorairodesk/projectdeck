//! 呼び出しと結果の文の形は、Claude Code 2.1.357 で `TaskCreate`・`TaskUpdate` を動かして確かめたもの。

use std::cell::Cell;

use deck_api::{
    BlockId, ContentBlock, ConversationMessage, DeckEvent, ExternalSession, ExternalSource,
    Freshness, HostId, MessageRole, OwnedProcess, Ownership, Provider, SessionState,
    ToolResultBlock, ToolUseBlock,
};
use deck_store::fake::MemoryStore;
use serde_json::json;

use super::*;
use crate::{Clock, SystemClock};

const NOW: i64 = 100 * 24 * 60 * 60;

fn at(secs: i64) -> Timestamp {
    Timestamp::from_unix_secs(secs).unwrap()
}

fn session(id: &str, state: SessionState) -> AgentSession {
    AgentSession {
        id: SessionId(id.into()),
        provider: Provider::ClaudeCode,
        role: None,
        ownership: Ownership::Owned(OwnedProcess { pid: 1 }),
        state,
        observed: None,
        freshness: Freshness::Unobserved,
        host: HostId("h".into()),
        cwd: None,
        name: None,
        model: None,
        effort: None,
        permission_mode: None,
        cli_version: None,
        parent: None,
        usage: None,
        context_tokens: None,
        last_message_preview: None,
        started_at: None,
        restart_handling: None,
        paused_for_update: None,
        paused_hold: None,
    }
}

/// 保存と、次に足す発言の `seq`。
#[derive(Default)]
struct Chat {
    store: MemoryStore,
    seq: u32,
    turn: Option<TurnId>,
    parent: Option<String>,
}

impl Chat {
    fn append(&mut self, role: MessageRole, block: ContentBlock) {
        self.seq += 1;
        let message = ConversationMessage {
            session: SessionId("s".into()),
            seq: self.seq,
            role,
            blocks: vec![block],
            at: at(NOW),
            turn_id: self.turn.clone(),
            uuid: None,
            parent_uuid: None,
            parent_tool_use_id: self.parent.clone(),
            attachments: Vec::new(),
        };
        self.store
            .commit(at(NOW), vec![DeckEvent::MessageAppended(message)])
            .unwrap();
    }

    /// ツールを呼び、その ID を返す。
    fn call(&mut self, name: &str, input: Value) -> String {
        let id = format!("toolu_{}", self.seq + 1);
        self.append(
            MessageRole::Assistant,
            ContentBlock::ToolUse(ToolUseBlock {
                block_id: BlockId(id.clone()),
                tool_use_id: id.clone(),
                name: name.into(),
                input_preview: input.to_string(),
                truncation: None,
            }),
        );
        id
    }

    fn result(&mut self, call: &str, is_error: bool, text: &str) {
        self.append(
            MessageRole::System,
            ContentBlock::ToolResult(ToolResultBlock {
                block_id: BlockId(format!("{call}:result")),
                tool_use_id: call.into(),
                is_error,
                preview: text.into(),
                truncation: None,
            }),
        );
    }

    /// ツールを呼び、成功した結果まで届ける。
    fn run(&mut self, name: &str, input: Value) {
        let call = self.call(name, input);
        let text = match name {
            "TaskUpdate" => "Updated task #1 status",
            _ => "Todos have been modified successfully.",
        };
        self.result(&call, false, text);
    }

    fn create(&mut self, task: u32, subject: &str) {
        let call = self.call(
            "TaskCreate",
            json!({ "subject": subject, "description": "やること" }),
        );
        let text = format!("Task #{task} created successfully: {subject}");
        self.result(&call, false, &text);
    }

    fn update(&mut self, task: u32, input: Value) {
        let mut input = input;
        input["taskId"] = json!(task.to_string());
        let call = self.call("TaskUpdate", input);
        self.result(&call, false, &format!("Updated task #{task} status"));
    }

    fn turn(&mut self, id: &str) {
        self.turn = Some(TurnId(id.into()));
    }

    fn read(&self, memo: &mut StepsMemo) -> Option<SessionSteps> {
        let sessions = [session("s", SessionState::Working)];
        let store: &dyn DeckStore = &self.store;
        let mut found = memo.steps(store, &sessions, at(NOW));
        assert!(found.len() <= 1);
        found.pop()
    }

    /// 起こし直したサービスのように、何も覚えていない所から読む。
    fn shown(&self) -> String {
        show(self.read(&mut StepsMemo::default()))
    }
}

fn show(steps: Option<SessionSteps>) -> String {
    let Some(steps) = steps else {
        return "なし".into();
    };
    let marks = steps.steps.iter().map(|step| {
        let mark = match step.state {
            StepState::Completed => "済",
            StepState::InProgress => "今",
            StepState::Pending => "未",
        };
        format!(" {mark}:{}", step.text)
    });
    format!(
        "{}/{}{}",
        steps.done,
        steps.total,
        marks.collect::<String>()
    )
}

#[test]
fn follows_task_create_and_update() {
    let mut chat = Chat::default();
    let mut memo = StepsMemo::default();
    assert_eq!(show(chat.read(&mut memo)), "なし");
    chat.create(1, "形を確かめる");
    chat.create(2, "画面を作る");
    assert_eq!(
        show(chat.read(&mut memo)),
        "0/2 未:形を確かめる 未:画面を作る"
    );
    chat.update(1, json!({ "status": "completed" }));
    chat.update(
        2,
        json!({ "status": "in_progress", "activeForm": "作っている" }),
    );
    assert_eq!(
        show(chat.read(&mut memo)),
        "1/2 済:形を確かめる 今:画面を作る"
    );
    chat.update(2, json!({ "subject": "一覧を作る" }));
    chat.create(3, "試験を書く");
    chat.update(1, json!({ "status": "deleted" }));
    let expected = "0/2 今:一覧を作る 未:試験を書く";
    assert_eq!(show(chat.read(&mut memo)), expected);
    // 覚えを使って足しても、初めから読み直しても、同じになる。
    assert_eq!(chat.shown(), expected);
}

/// 1回の応答に並べた呼び出しは、全部届いてから結果が届く（Claude Code 2.1.357 で確かめた順）。
#[test]
fn applies_calls_made_side_by_side_when_their_results_come() {
    let mut chat = Chat::default();
    let mut memo = StepsMemo::default();
    let create = chat.call("TaskCreate", json!({ "subject": "A" }));
    let other = chat.call("TaskCreate", json!({ "subject": "B" }));
    let start = json!({ "taskId": "1", "status": "in_progress" });
    let update = chat.call("TaskUpdate", start);
    assert_eq!(show(chat.read(&mut memo)), "なし");
    chat.result(&create, false, "Task #1 created successfully: A");
    assert_eq!(show(chat.read(&mut memo)), "0/1 未:A");
    chat.result(&other, false, "Task #2 created successfully: B");
    chat.result(&update, false, "Updated task #1 status");
    assert_eq!(show(chat.read(&mut memo)), "0/2 今:A 未:B");
    assert_eq!(chat.shown(), "0/2 今:A 未:B");
}

/// `/clear` のあと、Claude Code は番号を1から付け直す。
#[test]
fn numbers_that_start_over_drop_the_list_before_them() {
    let mut chat = Chat::default();
    chat.turn("t1");
    chat.create(1, "P");
    chat.create(2, "Q");
    chat.update(1, json!({ "status": "deleted" }));
    chat.turn("t2");
    chat.create(1, "R");
    assert_eq!(chat.shown(), "0/1 未:R");
    chat.create(2, "S");
    chat.update(1, json!({ "status": "in_progress" }));
    assert_eq!(chat.shown(), "0/2 今:R 未:S");
    // 並べた呼び出しの番号が前後しても、前のターンの残りは続きのまま。
    chat.turn("t3");
    chat.create(4, "U");
    chat.create(3, "T");
    assert_eq!(chat.shown(), "0/4 今:R 未:S 未:U 未:T");
}

#[test]
fn leaves_out_calls_that_failed_or_never_finished() {
    let mut chat = Chat::default();
    chat.create(1, "直す");
    let failed = chat.call("TaskCreate", json!({ "subject": "失敗" }));
    chat.result(&failed, true, "Task #2 created successfully: 失敗");
    let unknown = chat.call("TaskCreate", json!({ "subject": "知らない形" }));
    chat.result(&unknown, false, "作りました");
    let todo = json!({ "todos": [{ "content": "x", "status": "completed" }] });
    let refused = chat.call("TodoWrite", todo);
    chat.result(&refused, true, "No such tool available: TodoWrite");
    let done = json!({ "taskId": "1", "status": "completed" });
    let blocked = chat.call("TaskUpdate", done);
    chat.result(
        &blocked,
        false,
        "TaskCompleted hook feedback: 試験が落ちています",
    );
    chat.call("TaskCreate", json!({ "subject": "結果が届かない" }));
    assert_eq!(chat.shown(), "0/1 未:直す");
}

#[test]
fn todo_write_replaces_the_whole_list() {
    let mut chat = Chat::default();
    chat.run(
        "TodoWrite",
        json!({ "todos": [
            { "content": "調べる", "status": "in_progress", "activeForm": "調べている" },
            { "content": "直す", "status": "pending", "activeForm": "直している" },
        ] }),
    );
    assert_eq!(chat.shown(), "0/2 今:調べる 未:直す");
    chat.run(
        "TodoWrite",
        json!({ "todos": [
            { "content": "調べる", "status": "completed" },
            { "content": "直す", "status": "in_progress" },
            { "content": "試す", "status": "pending" },
        ] }),
    );
    assert_eq!(chat.shown(), "1/3 済:調べる 今:直す 未:試す");
    // 形が替わったら、前の一覧は残さない。
    chat.create(1, "新しい形");
    assert_eq!(chat.shown(), "0/1 未:新しい形");
    chat.run("TodoWrite", json!({ "todos": [] }));
    assert_eq!(chat.shown(), "なし");
}

#[test]
fn a_new_turn_after_everything_is_done_starts_a_new_list() {
    let mut chat = Chat::default();
    chat.turn("t1");
    chat.create(1, "調べる");
    chat.update(1, json!({ "status": "completed" }));
    // 同じターンで見つけた続きは、同じ一覧に足す。
    chat.create(2, "直す");
    assert_eq!(chat.shown(), "1/2 済:調べる 未:直す");
    // 残りがあれば、ターンが替わっても続きとして足す。
    chat.turn("t2");
    chat.create(3, "試す");
    chat.update(2, json!({ "status": "completed" }));
    chat.update(3, json!({ "status": "completed" }));
    assert_eq!(chat.shown(), "3/3 済:調べる 済:直す 済:試す");
    chat.turn("t3");
    chat.create(4, "次の仕事");
    assert_eq!(chat.shown(), "0/1 未:次の仕事");
}

#[test]
fn skips_shapes_it_does_not_know() {
    let mut chat = Chat::default();
    chat.create(1, "直す");
    chat.run("TaskCreate", json!({ "title": "文がない" }));
    chat.run("TaskCreate", json!("文字だけ"));
    chat.run("TaskUpdate", json!({ "status": "completed" }));
    chat.run(
        "TaskUpdate",
        json!({ "taskId": "99", "status": "completed" }),
    );
    chat.run("TaskUpdate", json!({ "taskId": 1, "status": "blocked" }));
    chat.run("TodoWrite", json!({ "todos": "なし" }));
    chat.run("Bash", json!({ "command": "ls" }));
    assert_eq!(chat.shown(), "0/1 未:直す");
    // 番号が数で来ても読む。
    chat.run("TaskUpdate", json!({ "taskId": 1, "status": "completed" }));
    assert_eq!(chat.shown(), "1/1 済:直す");
}

#[test]
fn ignores_subagents() {
    let mut chat = Chat::default();
    chat.create(1, "直す");
    chat.parent = Some("toolu_task".into());
    chat.create(2, "中の手順");
    chat.run("TodoWrite", json!({ "todos": [] }));
    assert_eq!(chat.shown(), "0/1 未:直す");
}

#[test]
fn hides_secrets_before_cutting_the_text() {
    let mut chat = Chat::default();
    let key = format!("ghp_{}", "a1B2".repeat(9));
    let subject = format!("{}\n{key} を消す", "あ".repeat(TEXT_CHARS - 10));
    chat.run(
        "TodoWrite",
        json!({ "todos": [{ "content": subject, "status": "pending" }] }),
    );
    let text = &chat.read(&mut StepsMemo::default()).unwrap().steps[0].text;
    assert!(!text.contains("ghp_"), "{text}");
    assert!(!text.contains('\n'));
    assert!(text.ends_with('…'));
    assert_eq!(text.chars().count(), TEXT_CHARS + 1);
}

#[test]
fn a_long_list_omits_done_steps_first_but_counts_them() {
    let mut chat = Chat::default();
    let todos: Vec<Value> = (0..MAX_STEPS + 5)
        .map(|i| {
            let status = if i < 10 { "completed" } else { "pending" };
            json!({ "content": i.to_string(), "status": status })
        })
        .collect();
    chat.run("TodoWrite", json!({ "todos": todos }));
    let steps = chat.read(&mut StepsMemo::default()).unwrap();
    assert_eq!((steps.done, steps.total), (10, MAX_STEPS as u32 + 5));
    assert_eq!(steps.steps.len(), MAX_STEPS);
    assert_eq!(steps.steps[0].text, "5");
    assert_eq!(steps.current().unwrap().text, "10");
}

#[test]
fn a_long_list_keeps_the_running_step() {
    let mut chat = Chat::default();
    let todos: Vec<Value> = (0..MAX_STEPS + 5)
        .map(|i| {
            let status = match i {
                0 | 1 => "completed",
                52 => "in_progress",
                _ => "pending",
            };
            json!({ "content": i.to_string(), "status": status })
        })
        .collect();
    chat.run("TodoWrite", json!({ "todos": todos }));
    let steps = chat.read(&mut StepsMemo::default()).unwrap();
    assert_eq!(steps.steps.len(), MAX_STEPS);
    assert_eq!(steps.steps[0].text, "2");
    assert_eq!(steps.current().unwrap().text, "52");
}

#[test]
fn leaves_out_old_and_observed_only_sessions() {
    let mut chat = Chat::default();
    chat.create(1, "直す");
    let store: &dyn DeckStore = &chat.store;
    let mut external = session("s", SessionState::Working);
    external.ownership = Ownership::External(ExternalSession {
        source: ExternalSource::Transcript,
    });
    let count = |session: AgentSession, now: i64| {
        let mut memo = StepsMemo::default();
        memo.steps(store, &[session], at(now)).len()
    };
    assert_eq!(count(external, NOW), 0);
    // 起こし直したあとのセッション（観測がなく、状態が分からない）でも出す。
    let unknown = || session("s", SessionState::Unknown);
    assert_eq!(count(unknown(), NOW + RECENT_SECS - 1), 1);
    assert_eq!(count(unknown(), NOW + RECENT_SECS), 0);
    // 順番待ちや許可待ちのまま長くたっても、動いているセッションは出す。
    let waiting = session("s", SessionState::WaitingPermission);
    assert_eq!(count(waiting, NOW + RECENT_SECS), 1);
}

/// 読んだ回数を数え、`fail` なら失敗する。`broken` のセッションは、呼び出しを読めない。
struct Counted<'a> {
    store: &'a MemoryStore,
    calls: Cell<u32>,
    fail: Cell<bool>,
    broken: &'a [&'a str],
}

impl Counted<'_> {
    fn store(&self) -> &(dyn DeckStore + 'static) {
        self.store
    }
}

impl StepSource for Counted<'_> {
    fn latest(&self, sessions: &[SessionId]) -> Result<Latest, StoreError> {
        if self.fail.get() {
            return Err(StoreError::Io("読めない".into()));
        }
        self.store().latest(sessions)
    }

    fn calls(&self, session: &SessionId, after: Option<u32>) -> Result<Vec<ToolCall>, StoreError> {
        self.calls.set(self.calls.get() + 1);
        if self.broken.contains(&session.0.as_str()) {
            return Err(StoreError::Io("読めない".into()));
        }
        self.store().calls(session, after)
    }

    fn outputs(
        &self,
        session: &SessionId,
        calls: &[String],
        after: Option<u32>,
    ) -> Result<Vec<ToolOutput>, StoreError> {
        self.store().outputs(session, calls, after)
    }
}

#[test]
fn reads_only_when_a_message_arrived_and_keeps_the_list_when_it_cannot_read() {
    let mut chat = Chat::default();
    chat.create(1, "直す");
    let source = Counted {
        store: &chat.store,
        calls: Cell::new(0),
        fail: Cell::new(false),
        broken: &[],
    };
    let sessions = [session("s", SessionState::Working)];
    let mut memo = StepsMemo::default();
    for fail in [false, false, true, false] {
        source.fail.set(fail);
        assert_eq!(memo.steps(&source, &sessions, at(NOW)).len(), 1);
    }
    assert_eq!(source.calls.get(), 1);
    // 一覧に出なくなったセッションの覚えは捨てる。
    assert!(memo.steps(&source, &[], at(NOW)).is_empty());
    assert!(memo.known.is_empty());
}

/// 手順を1つずつ書いた、`new`・`middle`・`old`（最後の発言が新しい順）の3つのセッション。
fn three_sessions(now: i64) -> (MemoryStore, Vec<AgentSession>) {
    let mut store = MemoryStore::default();
    let mut sessions = Vec::new();
    for (id, before) in [("old", 3), ("new", 1), ("middle", 2)] {
        let mut chat = Chat::default();
        chat.create(1, id);
        let page = chat.store.messages(
            &SessionId("s".into()),
            &deck_api::MessagePageQuery {
                before: None,
                after: None,
                limit: 10,
                detail: deck_api::Detail::Full,
            },
        );
        let session = session(id, SessionState::Idle);
        let mut events = vec![DeckEvent::SessionUpdated(session.clone())];
        events.extend(page.unwrap().messages.into_iter().map(|mut message| {
            message.session = session.id.clone();
            message.at = at(now - before);
            DeckEvent::MessageAppended(message)
        }));
        store.commit(at(now), events).unwrap();
        sessions.push(session);
    }
    (store, sessions)
}

/// 初めて引くセッションを、1回に1つしか読めない覚え。
fn short_of_time() -> StepsMemo {
    StepsMemo {
        budget: Duration::ZERO,
        ..StepsMemo::default()
    }
}

/// 1回引いて、手順が出たセッションと、読み残しがあるかを返す。
fn read<S: StepSource + ?Sized>(
    memo: &mut StepsMemo,
    source: &S,
    sessions: &[AgentSession],
) -> (String, bool) {
    let found = memo.steps(source, sessions, at(NOW));
    let ids: Vec<_> = found.into_iter().map(|s| s.session.0).collect();
    (ids.join(" "), memo.unread)
}

/// 起こし直した直後に多くのセッションがあっても、1回に読み始めるのは決めた時間まで。残りは次に読む。
#[test]
fn reads_the_newest_sessions_first_and_the_rest_next_time() {
    let (store, sessions) = three_sessions(NOW);
    let store: &dyn DeckStore = &store;
    let mut memo = short_of_time();
    for expected in [
        ("new", true),
        ("new middle", true),
        ("new middle old", false),
    ] {
        let (ids, unread) = read(&mut memo, store, &sessions);
        assert_eq!((ids.as_str(), unread), expected);
    }
    let all = StepsMemo::default().steps(store, &sessions, at(NOW));
    assert_eq!(all.len(), 3);
}

/// 読めないセッションがあっても、残りを全部読んで終わる。読めないものは、次に引くときに読み直す。
#[test]
fn sessions_that_cannot_be_read_do_not_keep_it_reading() {
    let (store, sessions) = three_sessions(NOW);
    let mut source = Counted {
        store: &store,
        calls: Cell::new(0),
        fail: Cell::new(false),
        broken: &["new", "middle"],
    };
    let mut memo = short_of_time();
    for expected in [("", true), ("", true), ("old", false), ("old", false)] {
        let (ids, unread) = read(&mut memo, &source, &sessions);
        assert_eq!((ids.as_str(), unread), expected);
    }
    assert_eq!(source.calls.get(), 4);
    source.broken = &[];
    let mut read_again = || read(&mut memo, &source, &sessions).0;
    assert_eq!(read_again(), "old new");
    assert_eq!(read_again(), "new old middle");
}

/// 起こし直した直後の1回目の状態にも、時間切れで切らずに全部のセッションの手順が入る。
#[test]
fn the_first_state_has_every_session() {
    let home = tempfile::tempdir().unwrap();
    let (store, _) = three_sessions(SystemClock.now().unix_secs());
    let service = super::super::checkpoints::tests::service_over(home.path(), Box::new(store));
    lock(&service.inner).steps = short_of_time();
    assert_eq!(service.snapshot().unwrap().steps.len(), 3);
}
