//! 状態に入れる、エージェントが書いた手順の一覧（#1226）。

use crate::common::*;

fn call(id: &str, name: &str, input: serde_json::Value) -> ContentBlock {
    ContentBlock::ToolUse(ToolUseBlock {
        block_id: BlockId(id.into()),
        tool_use_id: id.into(),
        name: name.into(),
        input_preview: input.to_string(),
        truncation: None,
    })
}

fn result(call: &str, text: &str) -> ContentBlock {
    ContentBlock::ToolResult(ToolResultBlock {
        block_id: BlockId(format!("{call}:result")),
        tool_use_id: call.into(),
        is_error: false,
        preview: text.into(),
        truncation: None,
    })
}

/// 手順を2つ書いて1つ目を始めた会話。2つ目の文に鍵の形が入っている。
fn written(session: &str) -> Vec<DeckEvent> {
    let key = format!("ghp_{}", "a1B2".repeat(9));
    let create = |subject: &str| serde_json::json!({ "subject": subject, "description": "x" });
    let start = serde_json::json!({ "taskId": "1", "status": "in_progress" });
    [
        vec![call("t1", "TaskCreate", create("試験を直す"))],
        vec![result("t1", "Task #1 created successfully: 試験を直す")],
        vec![call("t2", "TaskCreate", create(&format!("{key} を消す")))],
        vec![result("t2", "Task #2 created successfully: x")],
        vec![call("t3", "TaskUpdate", start)],
        vec![result("t3", "Updated task #1 status")],
    ]
    .into_iter()
    .zip(10..)
    .map(|(blocks, seq)| DeckEvent::MessageAppended(message(session, seq, blocks)))
    .collect()
}

fn check(steps: &[SessionSteps], session: &str) {
    let [steps] = steps else {
        panic!("一覧は1つ: {steps:?}");
    };
    assert_eq!(steps.session.0, session);
    assert_eq!((steps.done, steps.total), (0, 2));
    assert_eq!(steps.current().unwrap().text, "試験を直す");
    assert_eq!(steps.steps[0].state, StepState::InProgress);
    assert!(!steps.steps[1].text.contains("ghp_"), "{steps:?}");
}

#[tokio::test]
async fn the_state_carries_the_steps_a_session_wrote() {
    let h = harness();
    let id = h.start(SessionRole::Work, "k").await.session.id;
    assert!(h.state().await.steps.is_empty());
    h.emit(written(&id.0));
    check(&h.state().await.steps, &id.0);
}

/// 起こし直したサービスは、保存した会話から同じ一覧を作る。
#[tokio::test]
async fn the_steps_stay_after_a_restart() {
    let mut store = MemoryStore::default();
    let mut owned = session("old", SessionState::Working);
    owned.ownership = Ownership::Owned(OwnedProcess { pid: 1 });
    let mut events = vec![DeckEvent::SessionUpdated(owned)];
    events.extend(written("old"));
    store.commit(at(T0), events).unwrap();
    let h = harness_with(store);
    let state = h.state().await;
    assert_eq!(state.sessions[0].state, SessionState::Unknown);
    check(&state.steps, "old");
}
