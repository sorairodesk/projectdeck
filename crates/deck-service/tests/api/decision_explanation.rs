//! 判断の説明パック（#246、設計書 v2.9 §3・§10）のサービス越しの確かめ。
//!
//! 有効化が要る試験は、ビルド機能 `decision_explanation_ordinary_enrollment` を付けたときだけ走る。
//!
//! ```text
//! cargo test -p deck-service --test api decision_explanation
//! cargo test -p deck-service --test api --features decision_explanation_ordinary_enrollment decision_explanation
//! ```

use axum::Router;
use deck_service::mcp_router;
use deck_store::{SqliteStore, StoreLocation};

use crate::common::*;

struct Fixture {
    h: Harness,
    app: Router,
    dir: tempfile::TempDir,
}

/// 本物の SQLite で動く、企画 `p` の統括 dot つきの Harness。
async fn fixture() -> Fixture {
    let dir = tempfile::tempdir().unwrap();
    let location = StoreLocation {
        database: dir.path().join("deck.sqlite3"),
        backup_dir: dir.path().join("backups"),
    };
    let h = harness_built(SqliteStore::open(location).unwrap(), None, true, None);
    h.service.poll_works().unwrap();
    let create = CreateCoordinatorRequest {
        project: ProjectId("p".into()),
    };
    let _: Coordinator = read(h.post("/v2/coordinators", &create).await).await;
    let app = mcp_router(h.service.clone());
    Fixture { h, app, dir }
}

impl Fixture {
    fn raw(&self) -> rusqlite::Connection {
        rusqlite::Connection::open(self.dir.path().join("deck.sqlite3")).unwrap()
    }

    fn count(&self, table: &str) -> i64 {
        self.raw()
            .query_row(&format!("SELECT count(*) FROM {table}"), [], |r| r.get(0))
            .unwrap()
    }

    async fn ask(&self, question: &str) -> AttentionId {
        let arguments = serde_json::json!({
            "question": question, "options": ["A 案", "B 案"], "recommended": 0,
        });
        let (is_error, text) = tool(&self.app, "project-p", "ask_user", arguments).await;
        assert!(!is_error, "{text}");
        let reply: serde_json::Value = serde_json::from_str(&text).unwrap();
        AttentionId(reply["attention"].as_str().unwrap().into())
    }

    #[cfg(feature = "decision_explanation_ordinary_enrollment")]
    async fn ask_with(&self, arguments: serde_json::Value) -> AttentionId {
        let (is_error, text) = tool(&self.app, "project-p", "ask_user", arguments).await;
        assert!(!is_error, "{text}");
        let reply: serde_json::Value = serde_json::from_str(&text).unwrap();
        AttentionId(reply["attention"].as_str().unwrap().into())
    }

    async fn scopes(&self) -> DecisionScopeList {
        read(self.h.get("/v2/projects/p/decision-explanation").await).await
    }

    async fn put_scopes(&self, changes: Vec<(&str, bool, i64)>) -> axum::response::Response {
        let request = SetDecisionScopeRequest {
            changes: changes
                .into_iter()
                .map(|(scope, enabled, expected_revision)| DecisionScopeChange {
                    scope: scope.into(),
                    enabled,
                    expected_revision,
                })
                .collect(),
        };
        self.h
            .put("/v2/projects/p/decision-explanation", &request)
            .await
    }

    /// 断った回答が何も残さないことを比べるための、状態の版と記録の数。
    fn footprint(&self) -> (Rev, Vec<i64>) {
        let counts = [
            "events",
            "idempotency",
            "decision_explanation_packs",
            "decision_answer_deliveries",
        ];
        (
            self.h.service.rev(),
            counts.iter().map(|table| self.count(table)).collect(),
        )
    }

    fn jsonl_lines(&self) -> usize {
        std::fs::read_to_string(self.h.home.path().join("decision-packs.jsonl"))
            .map(|t| t.lines().count())
            .unwrap_or(0)
    }
}

/// 正式パックの対象ではないという 409（画面が従来の回答欄へ移る印つき）。
async fn not_enrolled(response: axum::response::Response) {
    assert_eq!(response.status(), StatusCode::CONFLICT);
    let error: ApiError = serde_json::from_slice(&bytes(response).await).unwrap();
    assert!(
        error.message.starts_with(DECISION_NOT_ENROLLED),
        "{error:?}"
    );
}

fn pick(index: u32) -> AttentionAnswer {
    AttentionAnswer::Choice(ChoiceAnswer {
        indexes: vec![index],
        edits: None,
        reason: None,
    })
}

#[tokio::test]
async fn scopes_start_off_and_unsupported_values_are_refused_with_422() {
    let f = fixture().await;
    let list = f.scopes().await;
    assert_eq!(list.items.len(), 1);
    assert!(!list.items[0].enabled);
    assert_eq!(list.items[0].state, DecisionScopeState::NotEnabled);

    // 許可リスト外（Permission・昇格・Dot書込み・夜間・期限・未知）は 422。設定・版は変わらない。
    for scope in [
        "permission",
        "promote",
        "dot_write",
        "overnight",
        "timeout",
        "unknown",
        "",
    ] {
        let response = f.put_scopes(vec![(scope, true, 0)]).await;
        assert_eq!(response.status().as_u16(), 422, "{scope}");
        let error: ApiError = serde_json::from_slice(&bytes(response).await).unwrap();
        assert!(
            error.message.starts_with("decision_scope_not_supported"),
            "{error:?}"
        );
    }
    // 許可された区分と混ぜても、設定全体を変えない。
    let mixed = f
        .put_scopes(vec![
            ("ordinary_answer_attention", true, 0),
            ("permission", true, 0),
        ])
        .await;
    assert_eq!(mixed.status().as_u16(), 422);
    let after = f.scopes().await;
    assert_eq!(after, list);
    assert_eq!(f.count("decision_explanation_scopes"), 0);
    // 知らない企画は 404。
    let missing = f.h.get("/v2/projects/nope/decision-explanation").await;
    error(missing, ApiErrorKind::NotFound).await;
}

#[tokio::test]
async fn ordinary_questions_and_answers_are_untouched_while_the_scope_is_off() {
    let f = fixture().await;
    let id = f.ask("どちらにしますか").await;
    assert_eq!(
        f.count("decision_scope_enrollments"),
        0,
        "OFF では登録しない"
    );
    // 従来の回答の道でそのまま閉じ、旧控え（JSONL）が残る。
    let closed: AttentionItem = read(answer(&f.h, &id, pick(1), "k1").await).await;
    assert_eq!(closed.status, AttentionStatus::Answered);
    assert_eq!(f.jsonl_lines(), 1);
    assert_eq!(f.count("decision_explanation_packs"), 0);
    // 説明の照会は、旧控えありと表示する（提示内容の整合性は未検証）。
    let explained: DecisionExplanation = read(
        f.h.get(&format!("/v2/attention/{}/explanation", id.0))
            .await,
    )
    .await;
    assert_eq!(explained.class, DecisionRecordClass::LegacyReceipt);
    assert!(explained.notes.iter().any(|n| n.contains("整合性は未検証")));
    // 提示版は、対象外の判断には作らない。
    let q = f.ask("別の問い").await;
    let response =
        f.h.post(
            &format!("/v2/attention/{}/presentation", q.0),
            &serde_json::json!({}),
        )
        .await;
    error(response, ApiErrorKind::Conflict).await;
}

/// 正式対象の印（`display.explained`）は、OFF のあいだは一覧にも閉じた一覧にも出ない（欄ごと省く）。
/// 前提の印で失効させた判断待ちの理由の文は、機能が OFF の既定のビルドでも、明示の失効と同じ（develop と同じ）。
#[tokio::test]
async fn a_premise_supersede_keeps_the_reason_text_of_an_ordinary_replacement() {
    let f = fixture().await;
    let ask = |premise: &'static str| {
        let app = f.app.clone();
        async move {
            let arguments = serde_json::json!({
                "question": "この PR を merge しますか", "options": ["はい", "いいえ"],
                "recommended": 0, "premise": premise,
            });
            let (is_error, text) = tool(&app, "project-p", "ask_user", arguments).await;
            assert!(!is_error, "{text}");
            let reply: serde_json::Value = serde_json::from_str(&text).unwrap();
            AttentionId(reply["attention"].as_str().unwrap().into())
        }
    };
    let by_premise = ask("pr/1=aaa").await;
    let (is_error, text) = tool(
        &f.app,
        "project-p",
        "supersede_asks",
        serde_json::json!({ "premise": "pr/1=bbb" }),
    )
    .await;
    assert!(!is_error, "{text}");
    let by_id = ask("pr/2=aaa").await;
    let (is_error, text) = tool(
        &f.app,
        "project-p",
        "supersede_asks",
        serde_json::json!({ "attention": [by_id.0.clone()] }),
    )
    .await;
    assert!(!is_error, "{text}");
    let closed: ResolvedAttentionList = read(f.h.get("/v2/attention/resolved").await).await;
    for id in [&by_premise, &by_id] {
        let item = closed.items.iter().find(|item| &item.id == id).unwrap();
        assert_eq!(
            item.answer,
            Some(AttentionAnswer::Dismiss(DismissAnswer {
                reason: Some("前提が変わったので失効させました。".into())
            })),
            "{id:?}"
        );
    }
}

#[tokio::test]
async fn the_explained_mark_is_absent_while_the_scope_is_off() {
    let f = fixture().await;
    let open = f.ask("まだ開いている問い").await;
    let closed = f.ask("閉じる問い").await;
    let _: AttentionItem = read(answer(&f.h, &closed, pick(0), "k-off").await).await;
    let state: serde_json::Value = read(f.h.get("/v2/state").await).await;
    let shown = state["attention"]
        .as_array()
        .unwrap()
        .iter()
        .find(|item| item["id"] == open.0)
        .unwrap();
    assert!(shown["display"].get("explained").is_none(), "{shown}");
    let resolved: serde_json::Value = read(f.h.get("/v2/attention/resolved").await).await;
    for item in resolved["items"].as_array().unwrap() {
        assert!(item["display"].get("explained").is_none(), "{item}");
    }
}

#[cfg(not(feature = "decision_explanation_ordinary_enrollment"))]
#[tokio::test]
async fn turning_the_scope_on_is_refused_without_the_build_feature() {
    let f = fixture().await;
    let response = f
        .put_scopes(vec![("ordinary_answer_attention", true, 0)])
        .await;
    assert_eq!(response.status().as_u16(), 422);
    const { assert!(!deck_service::DECISION_EXPLANATION_BUILD) };
    assert_eq!(f.count("decision_explanation_scopes"), 0);
}

/// 対象外の判断（一度も ON にしていない企画）への正式回答は、従来の回答として確定せずに断る。
#[tokio::test]
async fn an_explained_answer_to_a_question_outside_the_scope_is_refused() {
    let f = fixture().await;
    let id = f.ask("対象外の問い").await;
    let before = f.footprint();
    let request = ExplainedAnswerRequest {
        answer: AnswerRequest {
            answer: pick(1),
            idempotency_key: key("k-outside"),
            approval: None,
        },
        presentation_id: "pr-unknown".into(),
        reason: None,
    };
    let refused =
        f.h.post(
            &format!("/v2/attention/{}/explained-answer", id.0),
            &request,
        )
        .await;
    not_enrolled(refused).await;
    assert_eq!(f.footprint(), before);
    let open = f.h.state().await.attention;
    assert!(open.iter().any(|item| item.id == id), "判断は開いたまま");
    // 従来の口では、そのまま答えられる。
    let closed: AttentionItem = read(answer(&f.h, &id, pick(1), "k-plain").await).await;
    assert_eq!(closed.status, AttentionStatus::Answered);
}

#[tokio::test]
async fn export_adds_packs_only_when_asked() {
    let f = fixture().await;
    let id = f.ask("どちら").await;
    let _: AttentionItem = read(answer(&f.h, &id, pick(0), "k").await).await;
    let plain: serde_json::Value = read(f.h.get("/v2/export").await).await;
    assert!(plain.get("decision_explanation_packs").is_none());
    let asked: serde_json::Value = read(f.h.get("/v2/export?decision_packs=true").await).await;
    // 正式パックのない判断は、追加型に入らない（空は省く）。既存の decisions の解釈は変わらない。
    assert!(asked.get("decision_explanation_packs").is_none());
    assert_eq!(asked["decisions"].as_array().unwrap().len(), 1);
}

#[cfg(feature = "decision_explanation_ordinary_enrollment")]
mod strict {
    use super::*;

    async fn enable(f: &Fixture) -> DecisionScopeSetting {
        let response = f
            .put_scopes(vec![("ordinary_answer_attention", true, 0)])
            .await;
        let list: DecisionScopeList = read(response).await;
        let setting = list.items.into_iter().next().unwrap();
        assert!(setting.enabled);
        assert_eq!(setting.state, DecisionScopeState::Enabled);
        setting
    }

    async fn presentation(f: &Fixture, id: &AttentionId) -> DecisionPresentation {
        read(
            f.h.post(
                &format!("/v2/attention/{}/presentation", id.0),
                &serde_json::json!({}),
            )
            .await,
        )
        .await
    }

    async fn explained(
        f: &Fixture,
        id: &AttentionId,
        answer: AttentionAnswer,
        presentation_id: &str,
        reason: Option<DecisionReason>,
        k: &str,
    ) -> axum::response::Response {
        let request = ExplainedAnswerRequest {
            answer: AnswerRequest {
                answer,
                idempotency_key: key(k),
                approval: None,
            },
            presentation_id: presentation_id.into(),
            reason,
        };
        f.h.post(
            &format!("/v2/attention/{}/explained-answer", id.0),
            &request,
        )
        .await
    }

    fn explained_in(items: &[AttentionItem], id: &AttentionId) -> Option<bool> {
        items
            .iter()
            .find(|item| &item.id == id)
            .unwrap_or_else(|| panic!("{id:?} が一覧にない"))
            .display
            .as_ref()
            .unwrap()
            .explained
    }

    async fn opened_with_mark(body: &mut Body, id: &AttentionId) -> Option<bool> {
        loop {
            if let DeckEvent::AttentionOpened(item) = envelope(&chunk(body).await).event
                && &item.id == id
            {
                return item.display.unwrap().explained;
            }
        }
    }

    /// 印は、ON の新しい質問にだけ付く。ON の前からの質問・閉じた対象外の質問には付かず、OFF にすると
    /// 開いている質問からは消える（閉じたときに対象だったものは残る）。
    #[tokio::test]
    async fn the_explained_mark_follows_the_scope_and_the_enrollment() {
        let f = fixture().await;
        let before = f.ask("OFF のうちに出した問い").await;
        enable(&f).await;
        let enrolled = f.ask("ON にしてから出した問い").await;
        let open = f.h.state().await.attention;
        assert_eq!(explained_in(&open, &enrolled), Some(true));
        assert_eq!(explained_in(&open, &before), None, "ON の前からの質問");

        // 対象外の質問を従来の道で閉じても、閉じた一覧に印は付かない。
        let _: AttentionItem = read(answer(&f.h, &before, pick(0), "k-old").await).await;
        // 対象の質問を正式に答えると、閉じた一覧では対象（パックがある）。
        let shown = presentation(&f, &enrolled).await;
        let done: AttentionItem = read(
            explained(
                &f,
                &enrolled,
                pick(1),
                &shown.presentation_id,
                None,
                "k-new",
            )
            .await,
        )
        .await;
        assert_eq!(done.display.unwrap().explained, Some(true));
        let closed: ResolvedAttentionList = read(f.h.get("/v2/attention/resolved").await).await;
        assert_eq!(explained_in(&closed.items, &enrolled), Some(true));
        assert_eq!(explained_in(&closed.items, &before), None);

        // OFF にすると、開いている登録済みの質問からは印が消える。
        let still_open = f.ask("OFF にする前の、別の問い").await;
        assert_eq!(
            explained_in(&f.h.state().await.attention, &still_open),
            Some(true)
        );
        let response = f
            .put_scopes(vec![("ordinary_answer_attention", false, 1)])
            .await;
        assert!(response.status().is_success());
        assert_eq!(
            explained_in(&f.h.state().await.attention, &still_open),
            None
        );
        let closed: ResolvedAttentionList = read(f.h.get("/v2/attention/resolved").await).await;
        assert_eq!(
            explained_in(&closed.items, &enrolled),
            Some(true),
            "閉じたときに対象だったものは残る"
        );
    }

    /// おやすみのまとめ・企画の進捗・統括 dot の報告に載る質問にも、一覧と同じ印が付く。まとめでは、答えを
    /// 待つものにも、夜に期限で Deck が閉じたものにも付く。
    #[tokio::test]
    async fn the_summaries_and_reports_carry_the_same_explained_mark_as_the_list() {
        let f = fixture().await;
        // 進捗と報告に載るのは、企画に紐づいたセッションの質問なので、先に統括 dot の会話を始める。
        f.h.say("/v2/coordinators/project-p/messages", "相談", "s1")
            .await;
        let night = SetOvernightRequest {
            on: true,
            until: Some(at(T0 + 8 * 3600)),
        };
        let _: OvernightMode = read(f.h.post("/v2/overnight", &night).await).await;
        let before = f.ask("OFF のうちに出した問い").await;
        enable(&f).await;
        let enrolled = f.ask("ON にしてから出した問い").await;
        let expiring = f
            .ask_with(serde_json::json!({
                "question": "期限で閉じる問い", "options": ["A 案", "B 案"], "recommended": 0,
                "deadline_minutes": 30, "on_timeout": "cancel",
            }))
            .await;

        let progress: ProgressPage = read(f.h.get("/v2/projects/p/progress").await).await;
        let progress: Vec<AttentionItem> = progress
            .items
            .into_iter()
            .filter_map(|item| match item.content {
                ProgressContent::Attention(item) => Some(item),
                _ => None,
            })
            .collect();
        let report: DotReport = read(f.h.get("/v2/projects/p/dot-report").await).await;
        for items in [&progress, &report.attention] {
            assert_eq!(explained_in(items, &enrolled), Some(true));
            assert_eq!(explained_in(items, &before), None, "ON の前からの質問");
        }

        f.h.advance(31 * 60);
        f.h.advance(8 * 3600);
        let summary: OvernightSummary = read(f.h.get("/v2/overnight/summary").await).await;
        assert_eq!(explained_in(&summary.waiting, &enrolled), Some(true));
        assert_eq!(explained_in(&summary.waiting, &before), None);
        assert_eq!(explained_in(&summary.timed_out, &expiring), Some(true));
    }

    /// 区分を変えると状態の版が進み、前の ETag の条件つき取得が 200 になって古い印が消える。変化のない更新では
    /// 版が進まない。
    #[tokio::test]
    async fn changing_a_scope_advances_the_state_revision_so_a_stale_etag_is_not_reused() {
        let f = fixture().await;
        let start = f.h.service.rev();
        enable(&f).await;
        let on_rev = f.h.service.rev();
        assert!(on_rev.0 > start.0, "ON でも版が進む");
        let id = f.ask("ON のあとの問い").await;
        let response = f.h.get("/v2/state").await;
        let etag = response.headers()[header::ETAG].clone();
        let state: StateSnapshot = read(response).await;
        assert_eq!(explained_in(&state.attention, &id), Some(true));

        // 条件つき取得は、何も変わらなければ 304。
        let conditional = |etag: &axum::http::HeaderValue| {
            Request::get("/v2/state")
                .header(header::IF_NONE_MATCH, etag.clone())
                .body(Body::empty())
                .unwrap()
        };
        assert_eq!(
            f.h.raw(conditional(&etag)).await.status(),
            StatusCode::NOT_MODIFIED
        );

        // OFF にすると、ほかの出来事がなくても、前の ETag は 200 になり、印が消える。
        let before_off = f.h.service.rev();
        let response = f
            .put_scopes(vec![("ordinary_answer_attention", false, 1)])
            .await;
        assert!(response.status().is_success());
        assert!(f.h.service.rev().0 > before_off.0, "OFF で版が進む");
        let response = f.h.raw(conditional(&etag)).await;
        assert_eq!(response.status(), StatusCode::OK);
        let state: StateSnapshot = read(response).await;
        assert_eq!(explained_in(&state.attention, &id), None);

        // 変化のない更新（OFF のまま OFF）では版を進めない。
        let settled = f.h.service.rev();
        let response = f
            .put_scopes(vec![("ordinary_answer_attention", false, 2)])
            .await;
        assert!(response.status().is_success());
        assert_eq!(f.h.service.rev(), settled);
    }

    /// 区分を変えると、生の購読者に Gap、企画の更新の順に届き、画面が状態を取り直せる。Gap には id を付けない。
    #[tokio::test(flavor = "multi_thread")]
    async fn changing_a_scope_sends_a_gap_to_live_subscribers() {
        let f = fixture().await;
        let since = f.h.service.rev().0;
        let mut events =
            f.h.get(&format!("/v2/events?since={since}"))
                .await
                .into_body();
        // 購読が済んだことを、最初の出来事が届くことで確かめる（生の Gap は流すだけで、記録されない）。
        let signal = f.ask("購読の合図").await;
        let _ = opened_with_mark(&mut events, &signal).await;
        enable(&f).await;
        let mut saw_gap = false;
        loop {
            let text = chunk(&mut events).await;
            match envelope(&text).event {
                DeckEvent::ProjectUpdated(project) if project.id.0 == "p" => {
                    assert!(saw_gap, "Gap のあとに企画の更新");
                    break;
                }
                DeckEvent::Gap(gap) => {
                    assert!(
                        !text.lines().any(|line| line.starts_with("id:")),
                        "Gap には id を付けない: {text}"
                    );
                    assert!(!gap.reason.is_empty());
                    saw_gap = true;
                }
                _ => {}
            }
        }
    }

    fn replayed(f: &Fixture, since: Rev) -> Vec<DeckEvent> {
        f.h.service
            .subscribe(Some(since))
            .unwrap()
            .backlog
            .into_iter()
            .map(|envelope| envelope.event)
            .collect()
    }

    /// 購読を切っている間に区分が変わったら、古い版からの再購読には Gap だけを返す（企画の更新だけを
    /// 受けて版が進み、古い印が残ることがない）。変更のあとに取り直した状態からなら、Gap は来ない。
    #[tokio::test]
    async fn a_resubscription_from_before_a_scope_change_gets_only_a_gap() {
        let f = fixture().await;
        for (enabled, revision) in [(true, 0), (false, 1), (true, 2)] {
            let since = f.h.state().await.rev;
            let response = f
                .put_scopes(vec![("ordinary_answer_attention", enabled, revision)])
                .await;
            assert!(response.status().is_success());
            let refetched = f.h.state().await.rev;
            f.ask(&format!("変更 {revision} のあとの問い")).await;

            let events = replayed(&f, since);
            assert!(
                matches!(events.as_slice(), [DeckEvent::Gap(gap)] if gap.since == since),
                "{enabled} にしたあと、古い版から: {events:?}"
            );
            let events = replayed(&f, refetched);
            assert!(
                events
                    .iter()
                    .any(|e| matches!(e, DeckEvent::AttentionOpened(_)))
                    && !events.iter().any(|e| matches!(e, DeckEvent::Gap(_))),
                "{enabled} にしたあと、取り直した版から: {events:?}"
            );
        }
    }

    /// 変化のない更新のあとでは、古い版からの再購読にも Gap は来ない。
    #[tokio::test]
    async fn a_resubscription_after_an_unchanged_update_gets_the_events() {
        let f = fixture().await;
        enable(&f).await;
        let since = f.h.state().await.rev;
        f.ask("変化のない更新の前の問い").await;
        let response = f
            .put_scopes(vec![("ordinary_answer_attention", true, 1)])
            .await;
        assert!(response.status().is_success());
        let events = replayed(&f, since);
        assert!(
            events
                .iter()
                .any(|e| matches!(e, DeckEvent::AttentionOpened(_)))
                && !events.iter().any(|e| matches!(e, DeckEvent::Gap(_))),
            "{events:?}"
        );
    }

    /// 同じことを HTTP（SSE）で確かめる。再購読の最初の1件が Gap で、id は付かない。
    #[tokio::test(flavor = "multi_thread")]
    async fn a_stream_reopened_after_a_scope_change_starts_with_a_gap_without_an_id() {
        let f = fixture().await;
        enable(&f).await;
        let id = f.ask("切れる前に見えていた問い").await;
        let state = f.h.state().await;
        assert_eq!(explained_in(&state.attention, &id), Some(true));
        let response = f
            .put_scopes(vec![("ordinary_answer_attention", false, 1)])
            .await;
        assert!(response.status().is_success());

        let mut events =
            f.h.get(&format!("/v2/events?since={}", state.rev.0))
                .await
                .into_body();
        let text = chunk(&mut events).await;
        assert!(
            matches!(envelope(&text).event, DeckEvent::Gap(_)),
            "最初の1件は Gap: {text}"
        );
        assert!(
            !text.lines().any(|line| line.starts_with("id:")),
            "Gap には id を付けない: {text}"
        );
    }

    /// 出来事で届いた新しい質問にも、一覧と同じ印が付く。
    #[tokio::test(flavor = "multi_thread")]
    async fn an_opened_event_carries_the_same_explained_mark_as_the_list() {
        let f = fixture().await;
        let since = f.h.service.rev().0;
        let mut events =
            f.h.get(&format!("/v2/events?since={since}"))
                .await
                .into_body();
        // 区分を変える前に購読が済んでいることを、出来事が届くことで確かめる（変更より前の版から購読すると Gap になる）。
        let before = f.ask("OFF のうちの問い").await;
        assert_eq!(opened_with_mark(&mut events, &before).await, None);
        enable(&f).await;
        let enrolled = f.ask("ON にしてからの問い").await;
        assert_eq!(opened_with_mark(&mut events, &enrolled).await, Some(true));
        let open = f.h.state().await.attention;
        assert_eq!(explained_in(&open, &enrolled), Some(true));
    }

    /// 印を付けられない出来事は、普通の質問として配信しない。代わりに Gap（id なし）を送り、
    /// 画面に状態を取り直させる（印は一覧の道で付く）。
    #[tokio::test(flavor = "multi_thread")]
    async fn an_opened_event_whose_mark_cannot_be_decided_is_replaced_by_a_gap() {
        // パックの表が欠けたときと、登録の表が欠けたとき（対象外と見なさない）。
        for table in ["decision_explanation_packs", "decision_scope_enrollments"] {
            the_opened_event_becomes_a_gap_without(table).await;
        }
    }

    async fn the_opened_event_becomes_a_gap_without(table: &str) {
        let f = fixture().await;
        enable(&f).await;
        let since = f.h.service.rev().0;
        let id = f.ask("印を確かめられない問い").await;
        // 印の照会が失敗するように、表を壊す（製品コードには仕掛けを足さない）。
        f.raw()
            .execute_batch(&format!("DROP TABLE {table}"))
            .unwrap();
        let mut events =
            f.h.get(&format!("/v2/events?since={since}"))
                .await
                .into_body();
        let gap = loop {
            let text = chunk(&mut events).await;
            let envelope = envelope(&text);
            match envelope.event {
                DeckEvent::AttentionOpened(item) if item.id == id => {
                    panic!("{table}: 印を付けられない質問が、普通の質問として届いた")
                }
                DeckEvent::Gap(gap) => {
                    assert!(
                        !text.lines().any(|line| line.starts_with("id:")),
                        "Gap には id を付けない: {text}"
                    );
                    break (envelope.rev, gap);
                }
                _ => {}
            }
        };
        assert_eq!(gap.1.since.0, gap.0.0 - 1, "since は1つ前の rev");
        assert!(!gap.1.reason.is_empty());
    }

    #[tokio::test]
    async fn a_new_question_is_enrolled_and_an_answer_leaves_one_atomic_pack() {
        let f = fixture().await;
        let before = f.ask("OFF のうちに出した問い").await;
        enable(&f).await;
        assert_eq!(
            f.count("decision_scope_enrollments"),
            0,
            "既存の Open は登録しない"
        );
        let id = f.ask("どちらの案にしますか").await;
        assert_eq!(f.count("decision_scope_enrollments"), 1);
        // 同じ質問をもう一度出しても、既存の Open を再利用するので登録は増えない。
        assert_eq!(f.ask("どちらの案にしますか").await, id);
        assert_eq!(f.count("decision_scope_enrollments"), 1);

        // 従来の回答の道は断る（提示版なし）。共有の deciding も入れず、何も確定しない。
        let refused = answer(&f.h, &id, pick(1), "old").await;
        let error = error(refused, ApiErrorKind::Conflict).await;
        assert!(
            error.message.starts_with("decision_presentation_required"),
            "{error:?}"
        );
        assert_eq!(f.count("decision_explanation_packs"), 0);
        assert_eq!(f.jsonl_lines(), 0);

        let shown = presentation(&f, &id).await;
        assert_eq!(shown.snapshot.options[1].key, "opt-1");
        assert_ne!(shown.presentation_hash, "");
        // 同じ内容なら同じ提示版。
        assert_eq!(
            presentation(&f, &id).await.presentation_id,
            shown.presentation_id
        );

        let done: AttentionItem =
            read(explained(&f, &id, pick(1), &shown.presentation_id, None, "k1").await).await;
        assert_eq!(done.status, AttentionStatus::Answered);
        // 再送：同じ結果、パック・原因は増えない。dot への知らせも1回だけ。
        let again: AttentionItem =
            read(explained(&f, &id, pick(1), &shown.presentation_id, None, "k1").await).await;
        assert_eq!(again.id, done.id);
        assert_eq!(f.count("decision_explanation_packs"), 1);
        assert_eq!(f.count("decision_closure_causes"), 1);
        assert_eq!(f.count("decision_explanation_receipts"), 1);
        // 正式パックがあるので、旧控え（JSONL）は書かない。
        assert_eq!(f.jsonl_lines(), 0);

        let explanation: DecisionExplanation = read(
            f.h.get(&format!("/v2/attention/{}/explanation", id.0))
                .await,
        )
        .await;
        assert_eq!(explanation.class, DecisionRecordClass::FormalPack);
        let pack = explanation.pack.unwrap();
        assert_eq!(pack.resolution.chosen_keys, vec!["opt-1".to_string()]);
        assert_eq!(pack.resolution.operation, "approve");
        assert_eq!(pack.snapshot.ask, "どちらの案にしますか");
        // 判断後に表示が変わっても、パックだけで当時の内容を出せる（読み出しはライブを読まない）。
        let export: serde_json::Value = read(f.h.get("/v2/export?decision_packs=true").await).await;
        let packs = export["decision_explanation_packs"].as_array().unwrap();
        assert_eq!(packs.len(), 1);
        assert_eq!(packs[0]["kind"], "decision_explanation");
        assert_eq!(packs[0]["judgment_id"], id.0);

        // ON にする前から Open だった質問は、タグなしの従来経路でそのまま閉じる。
        let old: AttentionItem = read(answer(&f.h, &before, pick(0), "old-open").await).await;
        assert_eq!(old.status, AttentionStatus::Answered);
        assert_eq!(f.jsonl_lines(), 1);
    }

    #[tokio::test]
    async fn a_dismiss_needs_a_reason_and_a_stale_presentation_is_refused() {
        let f = fixture().await;
        enable(&f).await;
        let id = f.ask("見送りますか").await;
        let shown = presentation(&f, &id).await;
        let dismiss = || AttentionAnswer::Dismiss(DismissAnswer { reason: None });
        // 理由なし・「その他」だけは確定しない。
        let refused = explained(&f, &id, dismiss(), &shown.presentation_id, None, "k1").await;
        error(refused, ApiErrorKind::Invalid).await;
        let other = Some(DecisionReason {
            code: DecisionReasonCode::Other,
            text: None,
        });
        let refused = explained(&f, &id, dismiss(), &shown.presentation_id, other, "k2").await;
        error(refused, ApiErrorKind::Invalid).await;
        // 存在しない・現行でない提示版は、再表示を求めて断る。
        let reason = Some(DecisionReason {
            code: DecisionReasonCode::RiskTooHigh,
            text: None,
        });
        let stale = explained(&f, &id, dismiss(), "pres-0000", reason.clone(), "k3").await;
        error(stale, ApiErrorKind::Conflict).await;
        assert_eq!(f.count("decision_explanation_packs"), 0);
        let done: AttentionItem =
            read(explained(&f, &id, dismiss(), &shown.presentation_id, reason, "k4").await).await;
        assert_eq!(done.status, AttentionStatus::Dismissed);
        let explanation: DecisionExplanation = read(
            f.h.get(&format!("/v2/attention/{}/explanation", id.0))
                .await,
        )
        .await;
        let pack = explanation.pack.unwrap();
        assert_eq!(pack.resolution.operation, "dismiss");
        assert_eq!(
            pack.resolution.reason.unwrap().code,
            DecisionReasonCode::RiskTooHigh
        );
    }

    /// 問い・選択肢・前提・戻し方・答え・理由に別々の秘密を入れ、どの保存先にも原文が残らないこと。
    /// 再送の応答は、初回の応答と同じになる。
    #[tokio::test]
    async fn secrets_in_the_reason_and_the_question_never_reach_the_store() {
        let f = fixture().await;
        enable(&f).await;
        let ask_secret = "ghp_abcdefghijklmnopqrstuvwxyz0123456789ABCD";
        let option_secret = "ghp_BCDEFGHIJKLMNOPQRSTUVWXYZ0123456789abcd";
        let premise_secret = "ghp_CDEFGHIJKLMNOPQRSTUVWXYZ0123456789abcde";
        let how_secret = "ghp_DEFGHIJKLMNOPQRSTUVWXYZ0123456789abcdef";
        let answer_secret = "ghp_QWERTYUIOPASDFGHJKLZXCVBNM1234567890qwer";
        let reason_secret = "ghp_ZYXWVUTSRQPONMLKJIHGFEDCBA9876543210zyxw";
        let id = f
            .ask_with(serde_json::json!({
                "question": format!("鍵 {ask_secret} を使いますか"),
                "options": [format!("A 案 {option_secret}"), "B 案"],
                "recommended": 0,
                "premise": format!("doc/plan={premise_secret}"),
                "reversibility": "instant",
                "rollback": format!("戻すには {how_secret} を失効させる"),
            }))
            .await;
        let shown = presentation(&f, &id).await;
        assert!(!shown.snapshot.ask.contains(ask_secret));
        assert!(!shown.redaction.replacements.is_empty());
        let reason = || {
            Some(DecisionReason {
                code: DecisionReasonCode::Other,
                text: Some(format!("{reason_secret} が漏れた")),
            })
        };
        let dismiss = || {
            AttentionAnswer::Dismiss(DismissAnswer {
                reason: Some(format!("{answer_secret} は使えない")),
            })
        };
        let first = explained(&f, &id, dismiss(), &shown.presentation_id, reason(), "k").await;
        let first: AttentionItem = read(first).await;
        // 冪等記録（再送の鍵の応答）にも、伏字前の問い・選択肢・前提・戻し方・答え・理由は残さない。
        for table in [
            "decision_presentations",
            "decision_explanation_packs",
            "idempotency",
        ] {
            let column = if table == "idempotency" {
                "response"
            } else {
                "body"
            };
            let body: String = f
                .raw()
                .query_row(
                    &format!("SELECT group_concat({column}) FROM {table}"),
                    [],
                    |r| r.get(0),
                )
                .unwrap();
            for (what, secret) in [
                ("問い", ask_secret),
                ("選択肢", option_secret),
                ("前提", premise_secret),
                ("戻し方", how_secret),
                ("答え", answer_secret),
                ("理由", reason_secret),
            ] {
                assert!(!body.contains(secret), "{table}: {what}の原文");
            }
        }
        // 同じ原文の再送は、初回と同じ応答を返す（再送の照合は伏字後の指紋で行う）。
        let again: AttentionItem =
            read(explained(&f, &id, dismiss(), &shown.presentation_id, reason(), "k").await).await;
        assert_eq!(again.status, AttentionStatus::Dismissed);
        assert_eq!(
            serde_json::to_value(&again).unwrap(),
            serde_json::to_value(&first).unwrap(),
            "再送の応答は初回の応答と同じ"
        );
        assert_eq!(f.count("decision_explanation_packs"), 1);
    }

    /// P1: 答えの本文（却下の理由の内側・自由記述）の秘密も、冪等記録・確定イベントに原文で残らない。
    #[tokio::test]
    async fn secrets_inside_the_answer_body_never_reach_the_idempotency_record() {
        let f = fixture().await;
        enable(&f).await;
        let inner_secret = "ghp_QWERTYUIOPASDFGHJKLZXCVBNM1234567890qwer";
        let id = f.ask("内側の理由を確かめる問い").await;
        let shown = presentation(&f, &id).await;
        let reason = Some(DecisionReason {
            code: DecisionReasonCode::Other,
            text: Some("理由は別".into()),
        });
        let dismiss = AttentionAnswer::Dismiss(DismissAnswer {
            reason: Some(format!("{inner_secret} は使えない")),
        });
        let _: AttentionItem =
            read(explained(&f, &id, dismiss, &shown.presentation_id, reason, "k").await).await;
        let body: String = f
            .raw()
            .query_row("SELECT group_concat(response) FROM idempotency", [], |r| {
                r.get(0)
            })
            .unwrap();
        assert!(!body.contains(inner_secret), "冪等記録に内側の原文");
        let events: String = f
            .raw()
            .query_row(
                "SELECT group_concat(body) FROM decision_explanation_packs",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert!(!events.contains(inner_secret), "パックに原文");
    }

    /// 空・空白だけ・長すぎる修正指示は、従来の回答と同じ種類のエラーで断る。通常の承認に変えて確定しない。
    /// 断ったあとも、判断は開いたまま、パック・冪等記録・配信待ちは増えない。
    #[tokio::test]
    async fn an_empty_or_oversized_edit_is_refused_instead_of_becoming_a_plain_approval() {
        let f = fixture().await;
        enable(&f).await;
        let id = f.ask("修正して承認する問い").await;
        let shown = presentation(&f, &id).await;
        let with_edits = |edits: String| {
            AttentionAnswer::Choice(ChoiceAnswer {
                indexes: vec![0],
                edits: Some(edits),
                reason: None,
            })
        };
        let before = (
            f.count("decision_explanation_packs"),
            f.count("idempotency"),
            f.count("decision_answer_deliveries"),
        );
        for (n, edits) in ["".to_string(), "  \n\t ".to_string(), "あ".repeat(4001)]
            .into_iter()
            .enumerate()
        {
            let refused = explained(
                &f,
                &id,
                with_edits(edits),
                &shown.presentation_id,
                None,
                &format!("bad-{n}"),
            )
            .await;
            error(refused, ApiErrorKind::Invalid).await;
            let after = (
                f.count("decision_explanation_packs"),
                f.count("idempotency"),
                f.count("decision_answer_deliveries"),
            );
            assert_eq!(after, before, "{n} 番目の断りのあと");
            let open = f.h.state().await.attention;
            assert!(open.iter().any(|item| item.id == id), "判断は開いたまま");
        }
        // 従来の回答でも同じ種類で断る（同じ検査を通る）。
        let plain =
            f.h.post(
                &format!("/v2/attention/{}/answer", id.0),
                &AnswerRequest {
                    answer: with_edits("   ".into()),
                    idempotency_key: key("plain-bad"),
                    approval: None,
                },
            )
            .await;
        assert_ne!(plain.status(), axum::http::StatusCode::OK);
        // 有効な修正指示は、修正して承認として通る。
        let done: AttentionItem = read(
            explained(
                &f,
                &id,
                with_edits("  ここを直す  ".into()),
                &shown.presentation_id,
                None,
                "good",
            )
            .await,
        )
        .await;
        assert_eq!(done.status, AttentionStatus::Answered);
        assert_eq!(f.count("decision_explanation_packs"), 1);
    }

    #[tokio::test]
    async fn a_conditional_approval_and_a_free_text_answer_are_reproduced_as_decided() {
        let f = fixture().await;
        enable(&f).await;
        let secret = "ghp_abcdefghijklmnopqrstuvwxyz0123456789ABCD";
        let id = f.ask("どちらの案にしますか").await;
        let shown = presentation(&f, &id).await;
        let conditional = AttentionAnswer::Choice(ChoiceAnswer {
            indexes: vec![1],
            edits: Some(format!("見出しを直して進める（{secret}）")),
            reason: None,
        });
        let done: AttentionItem =
            read(explained(&f, &id, conditional, &shown.presentation_id, None, "k1").await).await;
        assert_eq!(done.status, AttentionStatus::Answered);
        let explanation: DecisionExplanation = read(
            f.h.get(&format!("/v2/attention/{}/explanation", id.0))
                .await,
        )
        .await;
        let pack = explanation.pack.unwrap();
        assert_eq!(pack.resolution.operation, "approve_with_edits");
        assert_eq!(pack.resolution.chosen_keys, vec!["opt-1".to_string()]);
        let edits = pack.resolution.edits.unwrap();
        assert!(edits.starts_with("見出しを直して進める"), "{edits}");
        assert!(!edits.contains(secret), "修正指示は伏字をかけて保存する");

        let q = f.ask("自由記述で答える問い").await;
        let shown = presentation(&f, &q).await;
        let text = AttentionAnswer::Text(TextAnswer {
            text: "A で、ただし来週".into(),
        });
        let _: AttentionItem =
            read(explained(&f, &q, text, &shown.presentation_id, None, "k2").await).await;
        let explanation: DecisionExplanation =
            read(f.h.get(&format!("/v2/attention/{}/explanation", q.0)).await).await;
        let pack = explanation.pack.unwrap();
        assert_eq!(pack.resolution.operation, "text");
        assert_eq!(
            pack.resolution.answer_text.as_deref(),
            Some("A で、ただし来週")
        );
    }

    #[tokio::test]
    async fn a_stale_premise_is_reproduced_apart_from_an_ordinary_replacement() {
        let f = fixture().await;
        enable(&f).await;
        let arguments = serde_json::json!({
            "question": "この PR を merge しますか", "options": ["はい", "いいえ"], "recommended": 0,
            "deadline_minutes": 30, "on_timeout": "proceed", "premise": "pr/1=aaa",
            "high_impact": false, "reversibility": "instant",
        });
        let (is_error, text) = tool(&f.app, "project-p", "ask_user", arguments).await;
        assert!(!is_error, "{text}");
        let reply: serde_json::Value = serde_json::from_str(&text).unwrap();
        let id = AttentionId(reply["attention"].as_str().unwrap().into());
        // 前提の印の value が変わったので、dot が失効させる。
        let (is_error, text) = tool(
            &f.app,
            "project-p",
            "supersede_asks",
            serde_json::json!({ "premise": "pr/1=bbb" }),
        )
        .await;
        assert!(!is_error, "{text}");
        let cause: String = f
            .raw()
            .query_row(
                "SELECT cause FROM decision_closure_causes WHERE judgment_id = ?1",
                [&id.0],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(cause, "stale_premise");
        let explanation: DecisionExplanation = read(
            f.h.get(&format!("/v2/attention/{}/explanation", id.0))
                .await,
        )
        .await;
        assert_eq!(explanation.closure_cause.as_deref(), Some("stale_premise"));
        assert!(
            explanation
                .notes
                .iter()
                .any(|n| n.contains("前提の期限切れ")),
            "{:?}",
            explanation.notes
        );
        assert_eq!(f.count("decision_explanation_packs"), 0);
    }

    #[tokio::test]
    async fn an_answer_whose_delivery_was_lost_is_resent_after_restart() {
        let f = fixture().await;
        enable(&f).await;
        let id = f.ask("配信を確かめる問い").await;
        let shown = presentation(&f, &id).await;
        let _: AttentionItem =
            read(explained(&f, &id, pick(1), &shown.presentation_id, None, "k1").await).await;
        let delivered = |f: &Fixture| -> Option<i64> {
            f.raw()
                .query_row(
                    "SELECT delivered_at FROM decision_answer_deliveries WHERE judgment_id = ?1",
                    [&id.0],
                    |r| r.get(0),
                )
                .unwrap()
        };
        // 確定と同じトランザクションで記録され、配信できたら済みになる。
        assert_eq!(f.count("decision_answer_deliveries"), 1);
        assert!(delivered(&f).is_some());
        // 確定の直後・配信の前に落ちた状態（未配信の印だけが残る）。
        f.raw()
            .execute(
                "UPDATE decision_answer_deliveries SET delivered_at = NULL",
                [],
            )
            .unwrap();
        assert!(delivered(&f).is_none());
        // 起動後の定期整理が、未配信分を再送して済みにする。
        f.h.service.tick_coordinators();
        assert!(delivered(&f).is_some(), "再送されて配信済みになる");
        // もう一度の整理で、同じ答えを再送しない。
        let at = delivered(&f);
        f.h.service.tick_coordinators();
        assert_eq!(delivered(&f), at);
    }

    #[tokio::test]
    async fn a_replaced_question_is_closed_with_a_server_side_cause_and_no_pack() {
        let f = fixture().await;
        enable(&f).await;
        let first = f.ask("最初の問い").await;
        // 同じ dot が `replaces` で出し直すと、前の質問は置換で失効する（厳格範囲の閉鎖にタグが要る）。
        let arguments = serde_json::json!({
            "question": "出し直した問い", "options": ["A", "B"], "recommended": 0, "replaces": first.0,
        });
        let (is_error, text) = tool(&f.app, "project-p", "ask_user", arguments).await;
        assert!(!is_error, "{text}");
        let closed: ResolvedAttentionList = read(f.h.get("/v2/attention/resolved").await).await;
        let old = closed.items.iter().find(|a| a.id == first).unwrap();
        assert_eq!(old.resolution, Some(AttentionResolution::Superseded));
        let cause: String = f
            .raw()
            .query_row(
                "SELECT cause FROM decision_closure_causes WHERE judgment_id = ?1",
                [&first.0],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(cause, "superseded");
        assert_eq!(
            f.count("decision_explanation_packs"),
            0,
            "システム閉鎖にパックは作らない"
        );
        // 新しい問いは登録されている。
        assert_eq!(f.count("decision_scope_enrollments"), 2);
    }

    #[tokio::test]
    async fn turning_the_scope_off_stops_enforcement_without_stopping_decisions() {
        let f = fixture().await;
        let on = enable(&f).await;
        let id = f.ask("OFF にする前の問い").await;
        let off: DecisionScopeList = read(
            f.put_scopes(vec![("ordinary_answer_attention", false, on.revision)])
                .await,
        )
        .await;
        assert_eq!(off.items[0].state, DecisionScopeState::NotEnabled);
        // OFF 後は、登録済みの Open も従来の道で閉じる（既存の判断は止まらない）。
        let closed: AttentionItem = read(answer(&f.h, &id, pick(0), "k").await).await;
        assert_eq!(closed.status, AttentionStatus::Answered);
        assert_eq!(f.count("decision_explanation_packs"), 0);
        // 古い revision での変更は 409。
        let stale = f
            .put_scopes(vec![("ordinary_answer_attention", true, on.revision)])
            .await;
        error(stale, ApiErrorKind::Conflict).await;
    }

    /// 画面（deck-web）が使うのと同じ組み立て（`ExplainedAnswerRequest::choose`）で、提示版の ID を渡して答える。
    #[tokio::test]
    async fn the_screen_answers_with_the_presented_version_and_the_pack_matches_what_was_shown() {
        let f = fixture().await;
        enable(&f).await;
        let id = f.ask("どちらの案にしますか").await;
        let shown = presentation(&f, &id).await;
        // 版 ID なし・知らない版 ID は、再提示の印つきで断る（確定しない）。
        for stale in ["", "nope"] {
            let response = explained(&f, &id, pick(0), stale, None, "bad").await;
            let error = error(response, ApiErrorKind::Conflict).await;
            assert!(
                error
                    .message
                    .starts_with(deck_api::DECISION_PRESENTATION_STALE),
                "{error:?}"
            );
        }
        assert_eq!(f.count("decision_explanation_packs"), 0);
        // 対象外の判断待ちは、提示版を作らず「対象外」の印で断る（画面は従来の欄を出す）。
        // 提示版のキーで答える（添字は提示版の並びから引く）。
        let request = ExplainedAnswerRequest::choose(&shown, &["opt-1"], None, key("screen"))
            .expect("key in presentation");
        assert_eq!(request.presentation_id, shown.presentation_id);
        let done: AttentionItem = read(
            f.h.post(
                &format!("/v2/attention/{}/explained-answer", id.0),
                &request,
            )
            .await,
        )
        .await;
        assert_eq!(done.status, AttentionStatus::Answered);
        let explanation: DecisionExplanation = read(
            f.h.get(&format!("/v2/attention/{}/explanation", id.0))
                .await,
        )
        .await;
        let pack = explanation.pack.unwrap();
        // 画面が描いた提示版 = 保存したパックの提示版。選択肢・順序・推奨・ハッシュが一致する。
        assert_eq!(pack.presentation_id, shown.presentation_id);
        assert_eq!(pack.presentation_hash, shown.presentation_hash);
        assert_eq!(pack.snapshot, shown.snapshot);
        assert_eq!(pack.resolution.chosen_keys, vec!["opt-1".to_string()]);
    }

    /// 正式対象のライブの値（問い・推奨）だけが後から変わっても、画面に見せた提示版と保存するパックがずれない。
    /// 見せた提示版の ID で答えると、パックはライブの値でなく見せた提示版のとおりに残る。
    #[tokio::test]
    async fn a_live_value_changed_after_presenting_never_drifts_from_the_stored_pack() {
        let f = fixture().await;
        enable(&f).await;
        let id = f.ask("最初の問い").await;
        let shown = presentation(&f, &id).await;
        assert_eq!(shown.snapshot.ask, "最初の問い");
        // 提示のあとで、ライブの問いと推奨だけを書き換える（一覧のライブ表示が変わる状況）。
        f.raw()
            .execute(
                "UPDATE attention SET ask = '書き換えた問い', recommended = 1 WHERE id = ?1",
                [&id.0],
            )
            .unwrap();
        let request = ExplainedAnswerRequest::choose(&shown, &["opt-0"], None, key("shown"))
            .expect("key in presentation");
        let done =
            f.h.post(
                &format!("/v2/attention/{}/explained-answer", id.0),
                &request,
            )
            .await;
        assert!(done.status().is_success(), "{:?}", done.status());
        let explanation: DecisionExplanation = read(
            f.h.get(&format!("/v2/attention/{}/explanation", id.0))
                .await,
        )
        .await;
        let pack = explanation.pack.unwrap();
        // 保存したパックは、見せた提示版のまま。書き換えたライブの値は入らない。
        assert_eq!(pack.snapshot, shown.snapshot);
        assert_eq!(pack.presentation_hash, shown.presentation_hash);
        assert!(
            !serde_json::to_string(&pack)
                .unwrap()
                .contains("書き換えた問い")
        );
    }

    /// 実際の HTTP 応答の JSON から、export・読み出しのハッシュを再計算できる。
    #[tokio::test]
    async fn the_returned_json_recomputes_to_the_export_and_projection_hashes() {
        let f = fixture().await;
        enable(&f).await;
        let id = f.ask("どちらの案にしますか").await;
        let shown = presentation(&f, &id).await;
        let _: AttentionItem =
            read(explained(&f, &id, pick(0), &shown.presentation_id, None, "k").await).await;

        let rehash = |mut value: serde_json::Value, path: &[&str]| -> String {
            let (last, parents) = path.split_last().unwrap();
            let mut at = &mut value;
            for part in parents {
                at = at.get_mut(*part).unwrap();
            }
            at.as_object_mut().unwrap().remove(*last);
            deck_store::sha256_hex(deck_store::canonical_json(&value).as_bytes())
        };
        let export: serde_json::Value = read(f.h.get("/v2/export?decision_packs=true").await).await;
        let dto = export["decision_explanation_packs"][0].clone();
        // export DTO は欄を落とし・改名している（kind など）。それでも返した JSON そのものから再計算できる。
        assert!(dto.get("record_kind").is_none() && dto.get("presentation_hash").is_none());
        let claimed = dto["export_hash"].as_str().unwrap().to_string();
        assert_eq!(claimed, rehash(dto.clone(), &["export_hash"]));
        // 書き出しは原本の content_hash を返さない（保存側の値は上書きもしない）。
        assert!(dto["integrity"].get("content_hash").is_none());
        // 読み出し用の projection_hash も返さない（別の本文の値）。検証は export_hash だけ。
        assert!(dto["integrity"].get("projection_hash").is_none(), "{dto}");

        let raw: serde_json::Value = read(
            f.h.get(&format!("/v2/attention/{}/explanation", id.0))
                .await,
        )
        .await;
        let pack = raw["pack"].clone();
        assert_eq!(
            pack["integrity"]["projection_hash"].as_str().unwrap(),
            rehash(pack.clone(), &["integrity", "projection_hash"])
        );
        // 追加伏字がなければ、原本の content_hash でも検証できる。
        let typed: DecisionExplanationPack = serde_json::from_value(pack).unwrap();
        assert_eq!(
            typed.integrity.content_hash,
            deck_store::pack_content_hash(&typed).unwrap()
        );
        assert_eq!(typed.presentation_hash, shown.presentation_hash);
    }

    /// 追加伏字をかけた読み出し・書き出しは、原本の `content_hash`・`presentation_hash` を返さない。返した本文は
    /// `projection_hash`・`export_hash` で検証できる。
    #[tokio::test]
    async fn an_extra_redaction_never_returns_the_original_hashes() {
        let f = fixture().await;
        enable(&f).await;
        let id = f.ask("どちらの案にしますか").await;
        let shown = presentation(&f, &id).await;
        let _: AttentionItem =
            read(explained(&f, &id, pick(0), &shown.presentation_id, None, "k").await).await;

        // 保存した本文を、のちの伏字方針で新たに伏字になる秘密つきに差し替える（原本のハッシュは付け直す）。
        let secret = "ghp_QWERTYUIOPASDFGHJKLZXCVBNM1234567890qwer";
        let conn = f.raw();
        let (body, closure_rev): (String, i64) = conn
            .query_row(
                "SELECT body, closure_rev FROM decision_explanation_packs WHERE judgment_id = ?1",
                [&id.0],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .unwrap();
        let mut stored: DecisionExplanationPack = serde_json::from_str(&body).unwrap();
        stored.snapshot.ask = format!("鍵 {secret} を使いますか");
        let original = deck_store::pack_content_hash(&stored).unwrap();
        stored.integrity.content_hash = original.clone();
        conn.execute(
            "UPDATE decision_explanation_packs SET body = ?1, content_hash = ?2 WHERE judgment_id = ?3 AND closure_rev = ?4",
            rusqlite::params![serde_json::to_string(&stored).unwrap(), original, id.0, closure_rev],
        )
        .unwrap();

        let rehash = |mut value: serde_json::Value, path: &[&str]| -> String {
            let (last, parents) = path.split_last().unwrap();
            let mut at = &mut value;
            for part in parents {
                at = at.get_mut(*part).unwrap();
            }
            at.as_object_mut().unwrap().remove(*last);
            deck_store::sha256_hex(deck_store::canonical_json(&value).as_bytes())
        };

        // 読み出し：追加伏字あり。原本のハッシュ2つを返さず、projection_hash で検証できる。
        let raw: serde_json::Value = read(
            f.h.get(&format!("/v2/attention/{}/explanation", id.0))
                .await,
        )
        .await;
        let text = raw.to_string();
        assert!(!text.contains(secret), "{text}");
        assert!(!text.contains(&original), "原本の content_hash を返さない");
        assert!(
            !text.contains(&shown.presentation_hash),
            "原本の presentation_hash を返さない"
        );
        let pack = raw["pack"].clone();
        assert!(pack.get("presentation_hash").is_none(), "{pack}");
        assert!(pack["integrity"].get("content_hash").is_none(), "{pack}");
        assert_eq!(
            pack["integrity"]["projection_hash"].as_str().unwrap(),
            rehash(pack.clone(), &["integrity", "projection_hash"])
        );

        // 書き出し：同じく原本のハッシュを返さず、export_hash で検証できる。
        let export: serde_json::Value = read(f.h.get("/v2/export?decision_packs=true").await).await;
        let etext = export.to_string();
        assert!(
            !etext.contains(secret) && !etext.contains(&original),
            "{etext}"
        );
        let dto = export["decision_explanation_packs"][0].clone();
        assert!(dto["integrity"].get("content_hash").is_none(), "{dto}");
        assert!(dto["integrity"].get("projection_hash").is_none(), "{dto}");
        assert_eq!(
            dto["export_hash"].as_str().unwrap(),
            rehash(dto.clone(), &["export_hash"])
        );
    }

    /// OFF にしたあとの正式回答の再送は、現行の設定と分けて保存済みの応答を返す（副作用なし）。
    #[tokio::test]
    async fn an_authorised_resend_after_turning_the_scope_off_replays_the_stored_response() {
        let f = fixture().await;
        let on = enable(&f).await;
        let id = f.ask("OFF の前に答える問い").await;
        let shown = presentation(&f, &id).await;
        let first: AttentionItem =
            read(explained(&f, &id, pick(1), &shown.presentation_id, None, "same").await).await;
        let _: DecisionScopeList = read(
            f.put_scopes(vec![("ordinary_answer_attention", false, on.revision)])
                .await,
        )
        .await;
        let again: AttentionItem =
            read(explained(&f, &id, pick(1), &shown.presentation_id, None, "same").await).await;
        assert_eq!(again, first);
        assert_eq!(f.count("decision_explanation_packs"), 1);
        assert_eq!(f.count("decision_explanation_receipts"), 1);
        assert_eq!(f.jsonl_lines(), 0, "旧回答の経路に落ちて旧控えを書かない");
        // 別の要求（別の答え）を同じ鍵で送っても、他の応答は返さない。
        let other = explained(&f, &id, pick(0), &shown.presentation_id, None, "same").await;
        assert!(!other.status().is_success());
    }

    async fn disable(f: &Fixture, on: &DecisionScopeSetting) {
        let off: DecisionScopeList = read(
            f.put_scopes(vec![("ordinary_answer_attention", false, on.revision)])
                .await,
        )
        .await;
        assert_eq!(off.items[0].state, DecisionScopeState::NotEnabled);
    }

    /// 提示版を取ったあとに OFF になったら、新しい鍵の正式回答は従来の回答として確定しない。判断は開いたままで、
    /// 出来事・冪等記録・パックは増えない。そのあと従来の口で答えると確定する。
    #[tokio::test]
    async fn an_explained_answer_after_turning_the_scope_off_is_refused_and_leaves_nothing() {
        let f = fixture().await;
        let on = enable(&f).await;
        let id = f.ask("提示のあとに OFF になる問い").await;
        let shown = presentation(&f, &id).await;
        disable(&f, &on).await;
        let before = f.footprint();
        let text = AttentionAnswer::Text(TextAnswer {
            text: "A で進める".into(),
        });
        let dismiss = AttentionAnswer::Dismiss(DismissAnswer { reason: None });
        let reason = DecisionReason {
            code: DecisionReasonCode::RiskTooHigh,
            text: None,
        };
        for (k, answer, reason) in [
            ("k-choice", pick(1), None),
            ("k-text", text, None),
            ("k-dismiss", dismiss, Some(reason)),
        ] {
            let refused = explained(&f, &id, answer, &shown.presentation_id, reason, k).await;
            not_enrolled(refused).await;
            assert_eq!(f.footprint(), before, "{k}");
            let open = f.h.state().await.attention;
            assert!(open.iter().any(|item| item.id == id), "{k}: 開いたまま");
        }
        let closed: AttentionItem = read(answer(&f.h, &id, pick(0), "k-plain").await).await;
        assert_eq!(closed.status, AttentionStatus::Answered);
        assert_eq!(closed.answer, Some(pick(0)));
        assert_eq!(f.count("decision_explanation_packs"), 0);
    }

    /// 保存先のすべての表の、すべての列を1つの文字列にする。
    fn dump(f: &Fixture) -> String {
        let raw = f.raw();
        let mut names = raw
            .prepare("SELECT name FROM sqlite_master WHERE type = 'table'")
            .unwrap();
        let tables: Vec<String> = names
            .query_map([], |r| r.get(0))
            .unwrap()
            .collect::<Result<_, _>>()
            .unwrap();
        let mut out = String::new();
        for table in tables {
            let mut statement = raw.prepare(&format!("SELECT * FROM \"{table}\"")).unwrap();
            let columns = statement.column_count();
            let mut rows = statement.query([]).unwrap();
            while let Some(row) = rows.next().unwrap() {
                for column in 0..columns {
                    match row.get_ref(column).unwrap() {
                        rusqlite::types::ValueRef::Text(bytes)
                        | rusqlite::types::ValueRef::Blob(bytes) => {
                            out.push_str(&String::from_utf8_lossy(bytes));
                            out.push('\n');
                        }
                        _ => {}
                    }
                }
            }
        }
        out
    }

    /// OFF になったあとの正式回答に入っていた秘密は、断ったあとの保存先のどの表にも残らない。
    #[tokio::test]
    async fn secrets_in_an_explained_answer_refused_after_turning_the_scope_off_are_not_stored() {
        let f = fixture().await;
        let on = enable(&f).await;
        let id = f.ask("秘密つきで答える問い").await;
        let shown = presentation(&f, &id).await;
        disable(&f, &on).await;
        let text_secret = "ghp_abcdefghijklmnopqrstuvwxyz0123456789ABCD";
        let edits_secret = "ghp_BCDEFGHIJKLMNOPQRSTUVWXYZ0123456789abcd";
        let text = AttentionAnswer::Text(TextAnswer {
            text: format!("{text_secret} で進める"),
        });
        let edited = AttentionAnswer::Choice(ChoiceAnswer {
            indexes: vec![0],
            edits: Some(format!("{edits_secret} に直す")),
            reason: None,
        });
        for (k, answer, secret) in [
            ("k-text", text, text_secret),
            ("k-edits", edited, edits_secret),
        ] {
            let response = explained(&f, &id, answer, &shown.presentation_id, None, k).await;
            let stored = dump(&f);
            assert!(stored.contains("秘密つきで答える問い"), "表を読めている");
            assert!(!stored.contains(secret), "{k}: 保存先に原文が残っている");
            not_enrolled(response).await;
        }
    }
}
