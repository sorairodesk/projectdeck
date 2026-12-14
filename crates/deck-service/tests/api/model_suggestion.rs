//! 振り分けの提案（`GET /v2/model-suggestion` と dot の道具、#247 の④）。

use crate::common::*;

/// 実績の台帳に、決着した作業セッションの行を1つ足す。
fn add_run(h: &Harness, project: &str, n: u32, kind: &str, model: &str, adopted: bool, cost: i64) {
    let line = serde_json::json!({
        "type": "run",
        "v": 1,
        "at": "2026-12-01T09:00:00Z",
        "project": project,
        "track": format!("tr-{model}-{n}"),
        "session": format!("s-{model}-{n}"),
        "kind": kind,
        "outcome": if adopted { "adopted" } else { "abandoned" },
        "track_outcome": if adopted { "adopted" } else { "abandoned" },
        "executor": "claude_code",
        "model": model,
        "effort": "high",
        "cost_micro_usd": cost,
        "active_ms": 60_000,
    });
    let path = h.home.path().join("run-outcomes.jsonl");
    let mut text = std::fs::read_to_string(&path).unwrap_or_default();
    text.push_str(&line.to_string());
    text.push('\n');
    std::fs::write(path, text).unwrap();
}

/// 企画 p の implement に、sonnet を 6 件中 5 件、opus を 4 件（少ない）残す。
fn some_runs(h: &Harness) {
    for n in 0..6 {
        add_run(h, "p", n, "implement", "sonnet", n != 0, 1_000_000);
    }
    for n in 0..4 {
        add_run(h, "p", n, "implement", "opus", true, 3_000_000);
    }
}

fn path(query: &str) -> String {
    format!("{MODEL_SUGGESTION_PATH}?{query}")
}

#[tokio::test]
async fn the_suggestion_needs_enough_runs_and_gives_its_evidence() {
    let h = harness();
    let none: ModelSuggestion = read(h.get(&path("kind=implement")).await).await;
    assert!(none.recording);
    assert_eq!(none.pick, None);
    assert!(none.note.contains("件数が足りない"), "{}", none.note);

    some_runs(&h);
    let answer: ModelSuggestion = read(h.get(&path("kind=implement&project=p")).await).await;
    let pick = answer.pick.unwrap();
    assert_eq!(pick.model, "sonnet", "4 件の opus は候補にしない");
    assert_eq!((pick.runs, pick.adopted), (6, 5));
    assert_eq!(
        pick.evidence,
        "この種類では sonnet（claude_code・high）が 6 件中 5 件採用"
    );
    assert_eq!(answer.explore, None);
    assert!(answer.note.contains("Track・企画の設定のモデルが優先"));

    // 種類と企画で絞る。
    let research: ModelSuggestion = read(h.get(&path("kind=research")).await).await;
    assert_eq!(research.pick, None);
    let other: ModelSuggestion = read(h.get(&path("kind=implement&project=q")).await).await;
    assert_eq!(other.pick, None);
    // 決まった5つ以外の種類と、種類のない問い合わせは断る。
    error(h.get(&path("kind=unknown")).await, ApiErrorKind::Invalid).await;
    error(h.get(MODEL_SUGGESTION_PATH).await, ApiErrorKind::Invalid).await;
    // 空の企画は省いたのと同じ。
    let blank: ModelSuggestion = read(h.get(&path("kind=implement&project=")).await).await;
    assert_eq!(blank.project, None);
    assert_eq!(blank.pick.unwrap().model, "sonnet");
}

#[tokio::test]
async fn the_dot_sees_suggestions_and_create_track_keeps_its_model() {
    let h = harness_built(MemoryStore::default(), None, true, None);
    h.service.poll_works().unwrap();
    let create = CreateCoordinatorRequest {
        project: ProjectId("p".into()),
    };
    let _: Coordinator = read(h.post("/v2/coordinators", &create).await).await;
    let app = mcp_router(h.service.clone());
    some_runs(&h);

    // deck_state の model_suggestions は、名指ししたときだけ返す。
    let (is_error, text) = tool(&app, "project-p", "deck_state", serde_json::json!({})).await;
    assert!(!is_error, "{text}");
    let all: serde_json::Value = serde_json::from_str(&text).unwrap();
    assert!(all.get("model_suggestions").is_none());
    let named = serde_json::json!({ "sections": ["model_suggestions"] });
    let (is_error, text) = tool(&app, "project-p", "deck_state", named).await;
    assert!(!is_error, "{text}");
    let state: serde_json::Value = serde_json::from_str(&text).unwrap();
    let list = state["model_suggestions"].as_array().unwrap();
    assert_eq!(list.len(), 5);
    let implement = list.iter().find(|s| s["kind"] == "implement").unwrap();
    assert_eq!(implement["pick"]["model"], "sonnet");
    assert_eq!(implement["project"], "p");
    // 受け持ちの外の企画は空。
    let other = serde_json::json!({ "sections": ["model_suggestions"], "project": "q" });
    let (_, text) = tool(&app, "project-p", "deck_state", other).await;
    let state: serde_json::Value = serde_json::from_str(&text).unwrap();
    assert_eq!(state["model_suggestions"], serde_json::json!([]));

    // create_track の答えに、種類の提案を添える。Track のモデルは変えない。
    let made = serde_json::json!({ "title": "実装", "kind": "implement" });
    let (is_error, text) = tool(&app, "project-p", "create_track", made).await;
    assert!(!is_error, "{text}");
    let created: serde_json::Value = serde_json::from_str(&text).unwrap();
    assert_eq!(created["model_suggestion"]["pick"]["model"], "sonnet");
    let id = TrackId(created["track"]["id"].as_str().unwrap().into());
    let state = h.state().await;
    let track = state.tracks.iter().find(|c| c.track.id == id).unwrap();
    assert_eq!(track.track.model, None);

    // 種類のない Track には添えない。
    let plain = serde_json::json!({ "title": "ふつう" });
    let (_, text) = tool(&app, "project-p", "create_track", plain).await;
    let created: serde_json::Value = serde_json::from_str(&text).unwrap();
    assert!(created.get("model_suggestion").is_none(), "{created}");
}
