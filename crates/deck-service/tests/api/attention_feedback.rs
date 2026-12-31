//! 答えたあとの判断待ちに付ける「材料が足りなかった」の印（`/v2/attention-feedback`、#226）と、出し手ごとの
//! 材料の質（`GET /v2/attention-stats` の `material`）。

use deck_api::{
    ATTENTION_FEEDBACK_PATH, AskSenderKind, MaterialMarks, MaterialStats, SetMaterialMarkRequest,
};
use serde_json::{Value, json};

use crate::common::*;
use crate::gateway::{agent_token, enable_cloud, gateway_request, gateway_tool};

const FILE: &str = "attention-feedback.json";

/// 企画 `p` の bot をつないだ MCP。
async fn bot(h: &Harness) -> Router {
    let create = CreateCoordinatorRequest {
        project: ProjectId("p".into()),
    };
    let _: Coordinator = read(h.post("/v2/coordinators", &create).await).await;
    mcp_router(h.service.clone())
}

async fn ask(app: &Router, question: &str) -> AttentionId {
    let arguments = json!({
        "question": question, "options": ["A", "B"], "recommended": 0, "premise": "x=1",
    });
    let (is_error, text) = tool(app, "project-p", "ask_user", arguments).await;
    assert!(!is_error, "{text}");
    let asked: Value = serde_json::from_str(&text).unwrap();
    AttentionId(asked["attention"].as_str().unwrap().into())
}

fn choose() -> AttentionAnswer {
    AttentionAnswer::Choice(ChoiceAnswer {
        indexes: vec![0],
        edits: None,
        reason: None,
    })
}

async fn mark(h: &Harness, id: &AttentionId, short: bool) -> Response {
    let request = SetMaterialMarkRequest {
        attention: id.clone(),
        short,
    };
    h.put(ATTENTION_FEEDBACK_PATH, &request).await
}

async fn marks(h: &Harness) -> MaterialMarks {
    read(h.get(ATTENTION_FEEDBACK_PATH).await).await
}

async fn material(h: &Harness) -> MaterialStats {
    let stats: AttentionStats = read(h.get(ATTENTION_STATS_PATH).await).await;
    stats.material.expect("材料の質")
}

#[tokio::test]
async fn an_answered_or_dismissed_ask_is_marked_and_unmarked() {
    let h = harness();
    let app = bot(&h).await;
    let answered = ask(&app, "どちらにする").await;
    let dismissed = ask(&app, "どれを消す").await;

    // 開いているうちは付けられない。
    error(mark(&h, &answered, true).await, ApiErrorKind::Conflict).await;
    let response = answer(&h, &answered, choose(), "a1").await;
    assert_eq!(response.status(), StatusCode::OK);
    let dismiss = AttentionAnswer::Dismiss(DismissAnswer { reason: None });
    let response = answer(&h, &dismissed, dismiss, "a2").await;
    assert_eq!(response.status(), StatusCode::OK);

    assert_eq!(
        mark(&h, &answered, true).await.status(),
        StatusCode::NO_CONTENT
    );
    let first = marks(&h).await;
    assert_eq!(first.items.len(), 1);
    // 二重に付けても1つで、付けた時刻も変わらない。
    h.advance(60);
    mark(&h, &answered, true).await;
    assert_eq!(marks(&h).await, first);
    mark(&h, &dismissed, true).await;
    let both = marks(&h).await;
    assert_eq!((both.items.len(), both.markable.len()), (2, 2));
    let total = material(&h).await.total;
    assert_eq!((total.decided, total.short), (2, 2));

    // 外す。外したものをもう一度外しても同じ。
    for _ in 0..2 {
        mark(&h, &answered, false).await;
        let left = marks(&h).await;
        assert_eq!(left.items.len(), 1);
        assert_eq!(left.items[0].attention, dismissed);
    }
    assert_eq!(material(&h).await.total.short, 1);

    // ない判断待ちは見つからない。
    let missing = AttentionId("dot-ask:project-p:none".into());
    error(mark(&h, &missing, true).await, ApiErrorKind::NotFound).await;
}

#[tokio::test]
async fn asks_that_no_person_answered_are_refused() {
    let h = harness();
    // 権限の確認など、bot とクラウドのエージェントの質問でないものは、答えたあとでも付けられない。
    h.emit(vec![DeckEvent::AttentionOpened(attention(
        "other",
        AttentionKind::Decision,
    ))]);
    let other = AttentionId("other".into());
    let dismiss = AttentionAnswer::Dismiss(DismissAnswer { reason: None });
    let response = answer(&h, &other, dismiss, "a1").await;
    assert_eq!(response.status(), StatusCode::OK);
    error(mark(&h, &other, true).await, ApiErrorKind::Conflict).await;
    // 失効させた質問。
    let app = bot(&h).await;
    let old = ask(&app, "どちらにする").await;
    let (is_error, text) = tool(
        &app,
        "project-p",
        "supersede_asks",
        json!({ "attention": [old.0] }),
    )
    .await;
    assert!(!is_error, "{text}");
    error(mark(&h, &old, true).await, ApiErrorKind::Conflict).await;
    let read = marks(&h).await;
    assert!(read.items.is_empty() && read.markable.is_empty());
}

/// おやすみモードの夜に Deck が推す案で答えた質問は、人の判断ではない。
#[tokio::test]
async fn what_the_deck_answered_at_night_is_neither_markable_nor_counted() {
    let h = harness();
    let app = bot(&h).await;
    let day = ask(&app, "昼に答える").await;
    answer(&h, &day, choose(), "a1").await;
    let arguments = json!({
        "question": "夜に答える", "options": ["A", "B"], "recommended": 0, "premise": "x=1",
        "reversible": true, "high_impact": false,
    });
    let (is_error, text) = tool(&app, "project-p", "ask_user", arguments).await;
    assert!(!is_error, "{text}");
    let asked: Value = serde_json::from_str(&text).unwrap();
    let night = AttentionId(asked["attention"].as_str().unwrap().into());
    let on = SetOvernightRequest {
        on: true,
        until: Some(at(T0 + 8 * 3600)),
    };
    h.service.set_overnight(on).unwrap();
    h.advance(60);
    let resolved: ResolvedAttentionList = read(h.get("/v2/attention/resolved").await).await;
    assert!(
        resolved.items.iter().any(|item| item.id == night),
        "夜に Deck が答える"
    );

    error(mark(&h, &night, true).await, ApiErrorKind::Conflict).await;
    assert_eq!(marks(&h).await.markable, [day]);
    let total = material(&h).await.total;
    assert_eq!((total.asked, total.decided), (2, 1));
}

#[tokio::test]
async fn each_sender_has_its_own_counts_with_what_was_sent_back() {
    let h = harness();
    let app = bot(&h).await;
    for _ in 0..2 {
        let arguments = json!({ "question": "秘密の問い", "options": ["A", "B"] });
        let (is_error, text) = tool(&app, "project-p", "ask_user", arguments).await;
        assert!(is_error, "{text}");
    }
    for n in 0..5 {
        let id = ask(&app, &format!("問い {n}")).await;
        answer(&h, &id, choose(), &format!("a{n}")).await;
        if n == 0 {
            assert_eq!(mark(&h, &id, true).await.status(), StatusCode::NO_CONTENT);
        }
    }
    let stats = material(&h).await;
    assert_eq!(stats.senders.len(), 1);
    let sender = &stats.senders[0];
    assert_eq!(sender.sender.kind, AskSenderKind::Bot);
    assert_eq!(sender.sender.id, "project-p");
    assert!(sender.name.is_some());
    assert_eq!((sender.counts.asked, sender.counts.decided), (5, 5));
    assert_eq!(sender.counts.incomplete_percent, Some(0));
    assert_eq!(sender.counts.short_percent, Some(20));
    assert_eq!(sender.counts.sent_back, 2);
    assert_eq!(sender.counts.sent_back_percent, Some(28));
    assert_eq!(stats.total, sender.counts);

    // 残すのは出し手・時刻・欠けた欄の名前だけで、問いの文は残さない。
    let saved = std::fs::read_to_string(h.home.path().join(FILE)).unwrap();
    assert!(saved.contains("recommended"), "{saved}");
    assert!(!saved.contains("秘密の問い"), "{saved}");
}

#[tokio::test]
async fn bots_and_cloud_agents_and_gateways_cannot_mark() {
    let h = harness();
    let bot_app = bot(&h).await;
    let id = ask(&bot_app, "どちらにする").await;
    answer(&h, &id, choose(), "a1").await;
    let _dir = enable_cloud(&h);
    let cloud = cloud_router(h.service.clone());
    let gateway = agent_token(&h, "duet").await;
    let made: Value = read(h.post("/v2/cloud/token", &json!({})).await).await;
    let track = made["token"].as_str().unwrap().to_owned();

    // どの道具の一覧にも、印の道具はない。
    let mut lists = vec![mcp(&bot_app, "project-p", "tools/list", json!({})).await];
    for token in [&gateway, &track] {
        lists.push(read(gateway_request(&cloud, token, "tools/list", json!({})).await).await);
    }
    for list in lists {
        assert!(list["result"]["tools"].is_array(), "{list}");
        for name in ["material_mark", "attention_feedback", "材料が足りなかった"] {
            assert!(!list.to_string().contains(name), "{name}");
        }
    }
    let arguments = json!({ "attention": id.0, "short": true });
    // クラウドの道具は受け持つ Track を渡してから呼ぶ（渡さないと、道具がないことより先に断られる）。
    let made: Track = read(h.post("/v2/tracks", &new_track("地", vec![], "t1")).await).await;
    let path = format!("/v2/cloud/tracks/{}", made.id.0);
    assert_eq!(h.put(&path, &json!({})).await.status(), StatusCode::OK);
    let on_track = json!({ "track": made.id.0, "attention": id.0, "short": true });
    for name in ["set_material_mark", "attention_feedback"] {
        let missing = format!("{name} というツール");
        let (is_error, text) = tool(&bot_app, "project-p", name, arguments.clone()).await;
        assert!(is_error && text.contains(&missing), "{text}");
        for (token, arguments) in [(&gateway, &arguments), (&track, &on_track)] {
            let (is_error, reply) = gateway_tool(&cloud, token, name, arguments.clone()).await;
            assert!(is_error && reply.to_string().contains(&missing), "{reply}");
        }
    }
    // bot とクラウドの口（MCP のルーター）には、API のパスそのものがない。
    for (app, token) in [
        (&bot_app, None),
        (&cloud, Some(&gateway)),
        (&cloud, Some(&track)),
    ] {
        let mut request = Request::put(ATTENTION_FEEDBACK_PATH)
            .header(header::HOST, "127.0.0.1:5000")
            .header(header::CONTENT_TYPE, "application/json");
        if let Some(token) = token {
            request = request.header(header::AUTHORIZATION, format!("Bearer {token}"));
        }
        let request = request.body(Body::from(arguments.to_string())).unwrap();
        let response = app.clone().oneshot(request).await.unwrap();
        assert!(response.status().is_client_error(), "{}", response.status());
    }
    assert!(marks(&h).await.items.is_empty());
}

#[tokio::test]
async fn the_queue_and_the_packet_counts_do_not_need_the_file() {
    let h = harness();
    let app = bot(&h).await;
    let id = ask(&app, "どちらにする").await;
    answer(&h, &id, choose(), "a1").await;
    assert_eq!(mark(&h, &id, true).await.status(), StatusCode::NO_CONTENT);
    // 前の版はこのファイルを読まない。なくても、判断待ちと集計は今までどおり読める。
    std::fs::remove_file(h.home.path().join(FILE)).unwrap();
    let resolved: ResolvedAttentionList = read(h.get("/v2/attention/resolved").await).await;
    assert!(resolved.items.iter().any(|item| item.id == id));
    let stats: Value = read(h.get(ATTENTION_STATS_PATH).await).await;
    assert_eq!(stats["packets"]["checked"], 1);
}
