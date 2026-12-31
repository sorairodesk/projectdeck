//! MCP の道具の範囲（`GET`/`PUT /v2/mcp-scopes`、#244）。

use crate::common::*;

fn scope_asks(state: &StateSnapshot) -> Vec<&AttentionItem> {
    state
        .attention
        .iter()
        .filter(|a| a.id.0.starts_with(MCP_SCOPE_ASK_PREFIX) && a.status == AttentionStatus::Open)
        .collect()
}

#[tokio::test]
async fn scopes_hold_calls_outside_and_an_answer_widens_them() {
    let h = harness();
    let app = mcp_router(h.service.clone());

    // 設定ファイルがなければ全部通す。道具の一覧には種類が付く。
    let view: McpScopesView = read(h.get(mcp_scope_paths::MCP_SCOPES).await).await;
    assert!(!view.exists);
    assert!(view.error.is_none());
    let kind_of = |tool: &str| {
        view.tools
            .iter()
            .find(|t| t.server == McpCallServer::Dot && t.tool == tool)
            .map(|t| t.kind)
    };
    assert_eq!(kind_of("deck_state"), Some(McpToolKind::Read));
    assert_eq!(kind_of("create_track"), Some(McpToolKind::Write));
    assert_eq!(kind_of("enqueue_pr"), Some(McpToolKind::Send));
    let (is_error, text) = tool(&app, "global", "create_track", serde_json::json!({})).await;
    assert!(!text.contains("範囲の外"), "{is_error} {text}");

    // dot の窓口は読むだけにする。
    let mut dot = McpServerScope::open(McpCallServer::Dot);
    dot.allow = vec![McpToolKind::Read];
    let scopes = McpScopes {
        servers: vec![dot.clone()],
    };
    let saved: McpScopesView = read(h.put(mcp_scope_paths::MCP_SCOPES, &scopes).await).await;
    assert!(saved.exists);
    assert_eq!(saved.scopes, scopes);
    // 同じ窓口が2回あれば断る。
    let twice = McpScopes {
        servers: vec![dot.clone(), dot],
    };
    error(
        h.put(mcp_scope_paths::MCP_SCOPES, &twice).await,
        ApiErrorKind::Invalid,
    )
    .await;

    // 読む道具は通り、書く道具は実行せずに判断待ちに回る。
    let (is_error, state) = tool(&app, "global", "deck_state", serde_json::json!({})).await;
    assert!(!is_error, "{state}");
    let (is_error, text) = tool(&app, "global", "create_track", serde_json::json!({})).await;
    assert!(is_error);
    assert!(text.contains("範囲の外"), "{text}");
    let asks = h.state().await;
    let asks = scope_asks(&asks);
    assert_eq!(asks.len(), 1, "{asks:?}");
    let first = asks[0].id.clone();

    // 同じ秒にもう一度呼んでも、判断待ちは1つのまま。
    let (is_error, _) = tool(&app, "global", "create_track", serde_json::json!({})).await;
    assert!(is_error);
    assert_eq!(scope_asks(&h.state().await).len(), 1);
    // あとで呼べば、前のを置き換えて1つのまま。
    h.advance(5);
    let (is_error, _) = tool(&app, "global", "create_track", serde_json::json!({})).await;
    assert!(is_error);
    let state = h.state().await;
    let asks = scope_asks(&state);
    assert_eq!(asks.len(), 1, "{asks:?}");
    assert_ne!(asks[0].id, first);
    let ask = asks[0].clone();
    assert_eq!(ask.recommended, Some(0));

    // 範囲の外の呼び出しは履歴に印が付き、絞り込める。
    let outside: McpCallPage = read(h.get("/v2/mcp-calls?out_of_scope=true").await).await;
    assert_eq!(outside.calls.len(), 3);
    assert!(outside.calls.iter().all(|c| c.out_of_scope && c.failed));

    // 「この道具をこの範囲に足す」と答えると、次からは通る。
    let answer = AnswerRequest {
        answer: AttentionAnswer::Choice(ChoiceAnswer {
            indexes: vec![1],
            edits: None,
            reason: None,
        }),
        idempotency_key: key("widen"),
        approval: None,
    };
    let answered: AttentionItem = read(
        h.post(&format!("/v2/attention/{}/answer", ask.id.0), &answer)
            .await,
    )
    .await;
    assert_eq!(answered.status, AttentionStatus::Answered);
    let view: McpScopesView = read(h.get(mcp_scope_paths::MCP_SCOPES).await).await;
    let dot = view.scopes.server(McpCallServer::Dot).unwrap();
    assert_eq!(dot.allow, [McpToolKind::Read]);
    assert!(
        dot.tools
            .iter()
            .any(|t| t.tool == "create_track" && t.allow)
    );
    let (_, text) = tool(&app, "global", "create_track", serde_json::json!({})).await;
    assert!(!text.contains("範囲の外"), "{text}");
    // ほかの書く道具はまだ外。
    let (is_error, text) = tool(&app, "global", "move_track", serde_json::json!({})).await;
    assert!(is_error);
    assert!(text.contains("範囲の外"), "{text}");
}
