//! 注意予算と生成側の背圧（#272、設計 v2.7）の HTTP 契約と service の試験（§5.2 の受け入れ条件）。
//!
//! 3 クライアント（Web・MCP・CLI）の画面・E2E は別件。ここは service/store と HTTP の契約。

use axum::body::Body;
use axum::http::{Request, header};
use deck_service::{
    AdmissionBasis, AdmissionEffect, EmergencyCandidate, EmergencyOutcome, EmergencySource,
    NotEmergency, Principal, PriorityState,
};
use deck_store::{AttentionPressureStore, SqliteStore, StoreLocation};

use crate::common::*;

const POLICY: &str = "/v2/attention-pressure/p/policy";
const MEASURE: &str = "/v2/attention-pressure?project=p";
const LIMITS: &str = "/v2/attention-limits";

fn project() -> ProjectId {
    ProjectId("p".into())
}

/// HTTP の入口が認証した人（トークン未設定のローカル）と同じ主体。
fn me() -> Principal {
    Principal::human("local")
}

fn request(mode: Mode, k: &str) -> SetPressurePolicyRequest {
    SetPressurePolicyRequest::new(mode, k)
}

async fn put_raw(h: &Harness, if_match: Option<&str>, body: Vec<u8>) -> Response {
    let mut builder = Request::put(POLICY).header(header::CONTENT_TYPE, "application/json");
    if let Some(tag) = if_match {
        builder = builder.header(header::IF_MATCH, tag);
    }
    h.raw(builder.body(Body::from(body)).unwrap()).await
}

async fn put(h: &Harness, if_match: Option<&str>, body: &SetPressurePolicyRequest) -> Response {
    put_raw(h, if_match, serde_json::to_vec(body).unwrap()).await
}

fn etag_of(response: &Response) -> String {
    response
        .headers()
        .get(header::ETAG)
        .expect("ETag")
        .to_str()
        .unwrap()
        .to_owned()
}

/// 設定の GET：保存状態と、その強い `ETag`。
async fn snapshot(h: &Harness) -> (AttentionPressurePolicySnapshot, String) {
    let response = h.get(POLICY).await;
    let tag = etag_of(&response);
    (read(response).await, tag)
}

/// 最新の `ETag` で PUT し、成功の応答を返す。
async fn apply(h: &Harness, body: &SetPressurePolicyRequest) -> AttentionPressureResponse {
    let (_, tag) = snapshot(h).await;
    read(put(h, Some(&tag), body).await).await
}

/// 失敗の応答で、状態と識別子が `code` であることを確かめて返す。
async fn refuse(response: Response, code: PressureErrorCode) -> PressureErrorBody {
    assert_eq!(response.status().as_u16(), code.http_status());
    let body: PressureErrorBody = serde_json::from_slice(&bytes(response).await).unwrap();
    assert_eq!(body.code, code, "{}", body.message);
    assert_eq!(body.kind, code.kind());
    body
}

async fn generation(h: &Harness) -> u64 {
    snapshot(h).await.0.config_generation
}

async fn pressure(h: &Harness) -> AttentionPressureResponse {
    read(h.get(MEASURE).await).await
}

fn ask_id(prefix: &str, n: usize) -> AttentionId {
    AttentionId(format!("dot-ask:project-p:{prefix}{n}"))
}

/// 企画 p の開いている判断待ちを n 件足す（既存の開始ゲートが数える dot の質問）。
fn open_asks(h: &Harness, prefix: &str, n: usize) -> Vec<AttentionId> {
    let items: Vec<AttentionItem> = (0..n)
        .map(|i| {
            let mut item = attention(&ask_id(prefix, i).0, AttentionKind::Question);
            item.created_at = at(T0);
            item
        })
        .collect();
    let ids = items.iter().map(|item| item.id.clone()).collect();
    h.emit(items.into_iter().map(DeckEvent::AttentionOpened).collect());
    ids
}

fn close(h: &Harness, id: &AttentionId, resolved_at: i64) {
    h.emit(vec![DeckEvent::AttentionResolved(AttentionResolved {
        id: id.clone(),
        status: AttentionStatus::Dismissed,
        answer: Some(AttentionAnswer::Dismiss(DismissAnswer { reason: None })),
        resolved_at: at(resolved_at),
        resolution: None,
    })]);
}

/// 定期の処理（段の入った時刻を保存する）。
fn tick(h: &Harness) {
    h.service.notify_todo_tracks().unwrap();
}

fn limit(hold: Option<u32>, daily: Option<u32>, k: &str) -> SetAttentionLimitRequest {
    SetAttentionLimitRequest {
        project: project(),
        hold_limit: hold,
        daily_target: daily,
        idempotency_key: key(k),
    }
}

async fn legacy(h: &Harness, hold: Option<u32>, daily: Option<u32>, k: &str) -> AttentionLimits {
    read(h.post(LIMITS, &limit(hold, daily, k)).await).await
}

fn reason(response: &AttentionPressureResponse, code: ReasonCode) -> Vec<&PressureReason> {
    response
        .reasons
        .iter()
        .filter(|r| r.reason_code == code)
        .collect()
}

fn with(
    mode: Mode,
    k: &str,
    edit: impl FnOnce(&mut SetPressurePolicyRequest),
) -> SetPressurePolicyRequest {
    let mut body = request(mode, k);
    edit(&mut body);
    body
}

// ---- 受け入れ条件 1 ----

#[tokio::test]
async fn nothing_is_held_by_default_and_the_legacy_gate_alone_holds_at_ten_and_releases_at_nine() {
    let h = harness();
    let (snap, tag) = snapshot(&h).await;
    assert!(
        tag.starts_with('"') && tag.ends_with('"') && !tag.starts_with("W/"),
        "強い ETag"
    );
    assert_eq!(snap.config_generation, 0);
    assert_eq!(snap.policy.mode, Mode::Observe, "新規制御の既定は observe");
    assert!(snap.policy.l1.is_none() && snap.policy.l2.is_none());
    assert_eq!(
        snap.policy.l3,
        StagePolicy {
            trigger: 10,
            release_below_or_at: None,
            release_source: None
        }
    );
    assert_eq!(snap.policy.effective_hold_limit, 10);
    assert_eq!(
        snap.policy.max_concurrent_auto_generations, None,
        "同時 3 は暗黙で入らない"
    );
    assert!(snap.blocked_stages.is_empty() && !snap.needs_hold_limit_confirmation);

    let p = pressure(&h).await;
    assert_eq!(p.schema_version, 1);
    assert_eq!(
        (p.active_stage, p.would_stage),
        (Stage::L0, Some(Stage::L0))
    );
    assert_eq!(p.metrics.open_count.value, Some(0));
    assert_eq!(p.metrics.reserved_count.value, Some(0));
    assert_eq!(p.metrics.admission_count.value, Some(0));
    // 空集合の最古の古さは null だが、欠測ではない。
    let oldest = &p.metrics.oldest_open_age_s;
    assert_eq!(
        (oldest.value, oldest.quality, oldest.data_issue),
        (None, MetricQuality::Complete, None)
    );
    // 初回生成の件数と同時稼働数は、接続点が未確認なので欠測（0 にしない）。
    for metric in [
        &p.metrics.generated_today,
        &p.metrics.active_auto_generations,
    ] {
        assert_eq!(
            (metric.value, metric.quality),
            (None, MetricQuality::Unavailable)
        );
    }
    assert_eq!(p.next_check_at, None);
    assert_eq!(
        p.research,
        ResearchStatus {
            requested: None,
            effective: ResearchEffect::NotSupported
        }
    );
    assert!(
        p.generators
            .iter()
            .all(|g| g.effect == GeneratorEffect::NotSupported)
    );

    // 旧ゲートは 9→10 で止め、9 で戻す。新ポリシーは何も止めない。
    let ids = open_asks(&h, "a", 9);
    let p = pressure(&h).await;
    assert_eq!(p.legacy_start_hold.active, Some(false));
    assert_eq!(p.metrics.open_count.value, Some(9));
    open_asks(&h, "b", 1);
    let p = pressure(&h).await;
    assert_eq!(p.legacy_start_hold.active, Some(true));
    let held = reason(&p, ReasonCode::LegacyStartHold);
    assert_eq!(held.len(), 1);
    let held = held[0];
    assert_eq!(
        (held.scope, held.effect),
        (ReasonScope::Legacy, ReasonEffect::Hold)
    );
    assert_eq!(held.observed, Some(10));
    assert_eq!(
        held.threshold,
        Some(MetricThreshold {
            op: CompareOp::Gte,
            value: 10
        })
    );
    assert_eq!(held.release.kind, ReleaseKind::Metric);
    assert_eq!(held.release.metric, Some(MetricName::OpenCount));
    assert_eq!(
        held.release.threshold,
        Some(MetricThreshold {
            op: CompareOp::Lt,
            value: 10
        })
    );
    assert_eq!(p.active_stage, Stage::L0, "新しい段は入らない");
    assert_eq!(
        snapshot(&h).await.0.config_generation,
        0,
        "読むだけで世代は進まない"
    );

    close(&h, &ids[0], T0);
    let p = pressure(&h).await;
    assert_eq!(p.legacy_start_hold.active, Some(false), "9 で戻す");
}

#[tokio::test]
async fn an_unknown_project_is_404_project_not_found_for_every_new_route() {
    let h = harness();
    for path in [
        "/v2/attention-pressure?project=ghost",
        "/v2/attention-pressure/ghost/policy",
    ] {
        refuse(h.get(path).await, PressureErrorCode::ProjectNotFound).await;
    }
    let response = h
        .raw(
            Request::put("/v2/attention-pressure/ghost/policy")
                .header(header::CONTENT_TYPE, "application/json")
                .header(header::IF_MATCH, "\"x\"")
                .body(Body::from(
                    serde_json::to_vec(&request(Mode::Observe, "g")).unwrap(),
                ))
                .unwrap(),
        )
        .await;
    refuse(response, PressureErrorCode::ProjectNotFound).await;
    // 存在確認は冪等性検索・If-Match より先。If-Match なしでも 428 ではなく 404。
    let response = h
        .raw(
            Request::put("/v2/attention-pressure/ghost/policy")
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(
                    serde_json::to_vec(&request(Mode::Observe, "g")).unwrap(),
                ))
                .unwrap(),
        )
        .await;
    refuse(response, PressureErrorCode::ProjectNotFound).await;
    // クエリの project がない・別名 project_id は、最小限の復号の失敗（400）。
    refuse(
        h.get("/v2/attention-pressure").await,
        PressureErrorCode::InvalidRequest,
    )
    .await;
    refuse(
        h.get("/v2/attention-pressure?project_id=p").await,
        PressureErrorCode::InvalidRequest,
    )
    .await;
}

// ---- 受け入れ条件 9（PUT の If-Match・冪等・復号） ----

#[tokio::test]
async fn put_needs_if_match_replays_the_same_answer_and_refuses_changed_retries() {
    let h = harness();
    let (_, tag0) = snapshot(&h).await;
    let body = with(Mode::Observe, "k1", |r| r.l1_trigger = Patch::Value(5));

    refuse(
        put(&h, None, &body).await,
        PressureErrorCode::IfMatchRequired,
    )
    .await;
    refuse(
        put(&h, Some("\"nope\""), &body).await,
        PressureErrorCode::ConfigGenerationConflict,
    )
    .await;
    assert_eq!(
        snapshot(&h).await.0.config_generation,
        0,
        "失敗は何も変えない"
    );

    let first = put(&h, Some(&tag0), &body).await;
    assert_eq!(first.status().as_u16(), 200);
    let tag1 = etag_of(&first);
    assert_ne!(tag0, tag1);
    let first_body = bytes(first).await;
    let parsed: AttentionPressureResponse = serde_json::from_slice(&first_body).unwrap();
    assert_eq!(parsed.config_generation, 1);
    assert_eq!(snapshot(&h).await.1, tag1);

    // 同じキー・同じ本文・同じ（古い）If-Match の再送は、同じ状態・本文・ヘッダーで、追加の変更なし。
    let again = put(&h, Some(&tag0), &body).await;
    assert_eq!(again.status().as_u16(), 200);
    assert_eq!(etag_of(&again), tag1);
    assert_eq!(bytes(again).await, first_body);
    assert_eq!(snapshot(&h).await.0.config_generation, 1);
    // 別のキーで古い If-Match は 412。
    let other = with(Mode::Observe, "k2", |r| r.l1_trigger = Patch::Value(6));
    refuse(
        put(&h, Some(&tag0), &other).await,
        PressureErrorCode::ConfigGenerationConflict,
    )
    .await;
    // 同じキーで If-Match が違う、または本文が違うと 409。
    refuse(
        put(&h, Some(&tag1), &body).await,
        PressureErrorCode::IdempotencyConflict,
    )
    .await;
    let changed = with(Mode::Observe, "k1", |r| r.l1_trigger = Patch::Value(7));
    refuse(
        put(&h, Some(&tag0), &changed).await,
        PressureErrorCode::IdempotencyConflict,
    )
    .await;
    assert_eq!(snapshot(&h).await.0.config_generation, 1);
}

#[tokio::test]
async fn a_replay_distinguishes_an_omitted_field_from_an_explicit_null() {
    let h = harness();
    let (_, tag) = snapshot(&h).await;
    let omitted = with(Mode::Observe, "k", |r| r.l1_trigger = Patch::Value(5));
    let nulled = with(Mode::Observe, "k", |r| {
        r.l1_trigger = Patch::Value(5);
        r.l1_release_below_or_at = Patch::Null;
    });
    assert_eq!(put(&h, Some(&tag), &omitted).await.status().as_u16(), 200);
    // 省略と null は別の指紋（保存状態の補完前の本文で作る）。同じキーなら 409。
    refuse(
        put(&h, Some(&tag), &nulled).await,
        PressureErrorCode::IdempotencyConflict,
    )
    .await;
}

#[tokio::test]
async fn undecodable_bodies_are_400_invalid_request_before_any_meaning_check() {
    let h = harness();
    let (_, tag) = snapshot(&h).await;
    let cases: Vec<(&str, Vec<u8>)> = vec![
        ("壊れた JSON", b"{".to_vec()),
        (
            "必須キー mode の欠落",
            br#"{"idempotency_key":"k"}"#.to_vec(),
        ),
        (
            "必須キー idempotency_key の欠落",
            br#"{"mode":"observe"}"#.to_vec(),
        ),
        (
            "型違い（文字列）",
            br#"{"mode":"observe","idempotency_key":"k","l1_trigger":"5"}"#.to_vec(),
        ),
        (
            "型違い（負数）",
            br#"{"mode":"observe","idempotency_key":"k","l1_trigger":-1}"#.to_vec(),
        ),
        (
            "accept_adjacent_threshold の null は型エラー",
            br#"{"mode":"observe","idempotency_key":"k","accept_adjacent_threshold":null}"#
                .to_vec(),
        ),
        (
            "project_id という別名は受けない",
            br#"{"mode":"observe","idempotency_key":"k","project_id":"p"}"#.to_vec(),
        ),
        (
            "本文に project も受けない",
            br#"{"mode":"observe","idempotency_key":"k","project":"p"}"#.to_vec(),
        ),
        (
            "未知の mode",
            br#"{"mode":"audit","idempotency_key":"k"}"#.to_vec(),
        ),
    ];
    for (name, body) in cases {
        let response = put_raw(&h, Some(&tag), body).await;
        let error = refuse(response, PressureErrorCode::InvalidRequest).await;
        assert!(!error.message.is_empty(), "{name}");
    }
    assert_eq!(snapshot(&h).await.0.config_generation, 0);
}

// ---- 受け入れ条件 7 ----

#[tokio::test]
async fn trigger_zero_is_422_in_both_modes_and_changes_nothing() {
    let h = harness();
    let (before, tag) = snapshot(&h).await;
    for (i, mode) in [Mode::Observe, Mode::Enforce].into_iter().enumerate() {
        for stage in [1, 2] {
            let body = with(mode, &format!("z{i}{stage}"), |r| {
                r.confirmed_hold_limit = Patch::Value(10);
                if stage == 1 {
                    r.l1_trigger = Patch::Value(0);
                } else {
                    r.l2_trigger = Patch::Value(0);
                }
            });
            refuse(
                put(&h, Some(&tag), &body).await,
                PressureErrorCode::InvalidPressurePolicy,
            )
            .await;
        }
    }
    let (after, tag_after) = snapshot(&h).await;
    assert_eq!(
        (after, tag_after),
        (before, tag),
        "設定・世代（ETag）は不変"
    );
}

#[tokio::test]
async fn a_changed_trigger_needs_the_release_field_and_a_new_observe_stage_gets_a_default() {
    let h = harness();
    // 発火値 10・保存済み解除値 8（由来 explicit）。L3 が先に来ないよう旧上限を 20 にする。
    legacy(&h, Some(20), None, "lim").await;
    let made = with(Mode::Observe, "a", |r| {
        r.l1_trigger = Patch::Value(10);
        r.l1_release_below_or_at = Patch::Value(8);
    });
    let p = apply(&h, &made).await;
    assert_eq!(
        p.policy.l1.unwrap().release_source,
        Some(ReleaseSource::Explicit)
    );

    let (before, tag) = snapshot(&h).await;
    for (n, trigger) in [12, 6].into_iter().enumerate() {
        let body = with(Mode::Observe, &format!("omit{n}"), |r| {
            r.l1_trigger = Patch::Value(trigger)
        });
        refuse(
            put(&h, Some(&tag), &body).await,
            PressureErrorCode::InvalidPressurePolicy,
        )
        .await;
    }
    assert_eq!(
        snapshot(&h).await,
        (before.clone(), tag.clone()),
        "422 のあとも ETag・設定は不変"
    );
    // 12 で明示 8 は有効、6 で明示 8 は数値範囲外で 422。
    let six = with(Mode::Observe, "six", |r| {
        r.l1_trigger = Patch::Value(6);
        r.l1_release_below_or_at = Patch::Value(8);
    });
    refuse(
        put(&h, Some(&tag), &six).await,
        PressureErrorCode::InvalidPressurePolicy,
    )
    .await;
    let twelve = with(Mode::Observe, "twelve", |r| {
        r.l1_trigger = Patch::Value(12);
        r.l1_release_below_or_at = Patch::Value(8);
    });
    let p: AttentionPressureResponse = read(put(&h, Some(&tag), &twelve).await).await;
    assert_eq!(p.policy.l1.unwrap().trigger, 12);
    // 6 で enforce の明示 null は既定 4（由来 default）。
    let enforce = with(Mode::Enforce, "enf", |r| {
        r.confirmed_hold_limit = Patch::Value(20);
        r.l1_trigger = Patch::Value(6);
        r.l1_release_below_or_at = Patch::Null;
    });
    let p = apply(&h, &enforce).await;
    let l1 = p.policy.l1.unwrap();
    assert_eq!(
        (l1.release_below_or_at, l1.release_source),
        (Some(4), Some(ReleaseSource::Default))
    );
}

#[tokio::test]
async fn an_observe_stage_warns_with_its_default_release_and_an_explicit_null_contributes_nothing()
{
    let h = harness();
    let body = with(Mode::Observe, "o", |r| r.l1_trigger = Patch::Value(5));
    let p = apply(&h, &body).await;
    let l1 = p.policy.l1.unwrap();
    assert_eq!(
        (l1.release_below_or_at, l1.release_source),
        (Some(3), Some(ReleaseSource::Default))
    );

    open_asks(&h, "w", 5);
    tick(&h);
    let p = pressure(&h).await;
    assert_eq!(
        (p.active_stage, p.would_stage),
        (Stage::L0, Some(Stage::L1)),
        "実効 hold はなく、would だけ"
    );
    let warn = reason(&p, ReasonCode::QueuePressure);
    assert_eq!(warn.len(), 1);
    let warn = warn[0];
    assert_eq!(
        (warn.scope, warn.effect, warn.stage),
        (ReasonScope::NewPolicy, ReasonEffect::Warn, Some(Stage::L1))
    );
    assert_eq!(warn.metric, Some(MetricName::AdmissionCount));
    assert_eq!(warn.observed, Some(5));
    assert_eq!(
        warn.threshold,
        Some(MetricThreshold {
            op: CompareOp::Gte,
            value: 5
        })
    );
    assert!(warn.since.is_some());
    assert_eq!(warn.release.kind, ReleaseKind::Metric);
    assert_eq!(
        warn.release.threshold,
        Some(MetricThreshold {
            op: CompareOp::Lte,
            value: 3
        })
    );
    assert!(warn.release.action.is_none() && warn.release.expires_at.is_none());

    // 明示 null：解除値・由来を空にし、段警告も would への寄与もない。
    let nulled = with(Mode::Observe, "n", |r| {
        r.l1_trigger = Patch::Value(5);
        r.l1_release_below_or_at = Patch::Null;
    });
    let p = apply(&h, &nulled).await;
    let l1 = p.policy.l1.unwrap();
    assert_eq!((l1.release_below_or_at, l1.release_source), (None, None));
    assert!(reason(&p, ReasonCode::QueuePressure).is_empty());
    assert_eq!(p.would_stage, Some(Stage::L0));
    // 既に null なら、次の省略でも null（補完しない）。
    let kept = apply(&h, &request(Mode::Observe, "kept")).await;
    assert_eq!(kept.policy.l1.unwrap().release_below_or_at, None);
}

#[tokio::test]
async fn switching_enforce_to_observe_alone_keeps_values_and_the_stage_warning() {
    let h = harness();
    let enforce = with(Mode::Enforce, "e", |r| {
        r.confirmed_hold_limit = Patch::Value(10);
        r.l1_trigger = Patch::Value(5);
    });
    let p = apply(&h, &enforce).await;
    assert_eq!(p.policy.mode, Mode::Enforce);
    assert_eq!(p.policy.l3.release_below_or_at, Some(8));
    open_asks(&h, "x", 5);
    tick(&h);
    let p = pressure(&h).await;
    assert_eq!(p.active_stage, Stage::L1);
    assert_eq!(
        reason(&p, ReasonCode::QueuePressure)[0].effect,
        ReasonEffect::Hold
    );
    let since = reason(&p, ReasonCode::QueuePressure)[0].since;

    let p = apply(&h, &request(Mode::Observe, "o")).await;
    assert_eq!(p.policy.mode, Mode::Observe);
    assert_eq!(
        p.policy.l1.unwrap().release_below_or_at,
        Some(3),
        "値・由来を維持"
    );
    assert_eq!(p.policy.l3.release_below_or_at, Some(8));
    assert_eq!(p.active_stage, Stage::L0, "実効 hold だけ解除");
    assert_eq!(p.would_stage, Some(Stage::L1));
    let warn = reason(&p, ReasonCode::QueuePressure);
    assert_eq!(
        (warn[0].effect, warn[0].since),
        (ReasonEffect::Warn, since),
        "同じ条件なら since を保持"
    );
}

// ---- 受け入れ条件 2・3 ----

#[tokio::test]
async fn stages_fire_hold_and_release_by_the_admission_count_and_independently_of_the_legacy_gate()
{
    let h = harness();
    let enforce = with(Mode::Enforce, "e", |r| {
        r.confirmed_hold_limit = Patch::Value(10)
    });
    apply(&h, &enforce).await; // L3 = 10、解除 8（既定）
    let mut ids = open_asks(&h, "s", 9);
    tick(&h);
    assert_eq!(pressure(&h).await.active_stage, Stage::L0, "9 では入らない");
    ids.extend(open_asks(&h, "t", 1));
    tick(&h);
    let p = pressure(&h).await;
    assert_eq!(p.active_stage, Stage::L3, "10 で入る");
    assert_eq!(p.legacy_start_hold.active, Some(true));
    close(&h, &ids[0], T0);
    tick(&h);
    let p = pressure(&h).await;
    assert_eq!(p.metrics.open_count.value, Some(9));
    assert_eq!(p.active_stage, Stage::L3, "9 は維持域");
    assert_eq!(
        p.legacy_start_hold.active,
        Some(false),
        "旧ゲートは 9 で戻す（新旧の解除境界は独立）"
    );
    close(&h, &ids[1], T0);
    tick(&h);
    let p = pressure(&h).await;
    assert_eq!(p.metrics.open_count.value, Some(8));
    assert_eq!(p.active_stage, Stage::L0, "8 で解除");
    assert!(reason(&p, ReasonCode::QueuePressure).is_empty());
}

#[tokio::test]
async fn a_jump_in_the_count_skips_stages_and_the_state_survives_a_restart() {
    let dir = tempfile::tempdir().unwrap();
    let location = StoreLocation {
        database: dir.path().join("deck.sqlite3"),
        backup_dir: dir.path().join("backups"),
    };
    {
        let h = harness_with(SqliteStore::open(location.clone()).unwrap());
        h.service.poll_works().unwrap();
        let body = with(Mode::Enforce, "e", |r| {
            r.confirmed_hold_limit = Patch::Value(10);
            r.l1_trigger = Patch::Value(5);
            r.l2_trigger = Patch::Value(8);
        });
        apply(&h, &body).await;
        open_asks(&h, "j", 10);
        tick(&h);
        let p = pressure(&h).await;
        assert_eq!(p.active_stage, Stage::L3, "段を飛んで上がる");
        assert_eq!(
            reason(&p, ReasonCode::QueuePressure).len(),
            3,
            "低い段も入っている"
        );
    }
    // 再起動：保存した設定・世代・段の入った時刻が残る。
    let h = harness_with(SqliteStore::open(location.clone()).unwrap());
    h.service.poll_works().unwrap();
    let (snap, _) = snapshot(&h).await;
    assert_eq!(
        (snap.config_generation, snap.policy.mode),
        (1, Mode::Enforce)
    );
    let p = pressure(&h).await;
    assert_eq!(p.active_stage, Stage::L3);
    let store = SqliteStore::open(location).unwrap();
    let record = store.pressure_record(&project()).unwrap().unwrap();
    assert!(record.since.iter().all(Option::is_some));
    let audit = store.pressure_audit(&project()).unwrap();
    let operations: Vec<&str> = audit.iter().map(|a| a.operation.as_str()).collect();
    assert_eq!(
        operations,
        ["set_policy", "stage_change"],
        "設定変更と段遷移を監査に残す"
    );
    // 主体は実際の認証主体（ハーネスはトークン未設定のローカル）と、定期の処理（段遷移）。
    let principals: Vec<&str> = audit.iter().map(|a| a.principal.as_str()).collect();
    assert_eq!(principals, ["local", "service"]);
}

#[tokio::test]
async fn the_day_window_counts_the_answers_of_the_service_day_and_never_backfills() {
    let h = harness();
    // T0 は UTC の 9:30。日の区切りは UTC。
    h.service.set_attention_digest_utc_offset(Some(0));
    legacy(&h, None, Some(2), "t").await;
    let ids = open_asks(&h, "d", 3);
    close(&h, &ids[0], T0);
    close(&h, &ids[1], T0 + 60);
    let p = pressure(&h).await;
    let day = T0 - T0.rem_euclid(86_400);
    assert_eq!(p.metrics.day_start, at(day));
    assert_eq!(p.metrics.day_end, at(day + 86_400));
    assert_eq!(p.metrics.offset_secs, 0);
    assert_eq!(p.metrics.resolved_by_user_today.value, Some(2));
    assert_eq!(
        p.metrics.resolved_by_user_today.coverage_start,
        Some(at(day))
    );
    let daily = reason(&p, ReasonCode::DailyGuideReached);
    assert_eq!(daily.len(), 1, "目安に届いた警告");
    assert_eq!(daily[0].effect, ReasonEffect::Warn);
    assert_eq!(
        daily[0].release.action,
        Some(ReleaseAction::DailyResetOrEdit)
    );
    assert_eq!(p.active_stage, Stage::L0, "目安は何も止めない");

    // 前日に作成され、翌日に回答した判断待ちは、解決の日に数える。翌日の窓に入って、前日分は戻らない。
    h.advance(86_400);
    let p = pressure(&h).await;
    assert_eq!(p.metrics.day_start, at(day + 86_400));
    assert_eq!(
        p.metrics.resolved_by_user_today.value,
        Some(0),
        "旧日分を埋め戻さず、日替わりで窓が替わる"
    );
    assert!(reason(&p, ReasonCode::DailyGuideReached).is_empty());
    assert_eq!(
        p.metrics.open_count.value,
        Some(1),
        "日替わりは開いている判断を消さない"
    );
    close(&h, &ids[2], T0 + 86_400);
    let p = pressure(&h).await;
    assert_eq!(p.metrics.resolved_by_user_today.value, Some(1));
    // 将来時刻の解決は窓の外なので数えない。
    let more = open_asks(&h, "f", 1);
    close(&h, &more[0], T0 + 3 * 86_400);
    assert_eq!(
        pressure(&h).await.metrics.resolved_by_user_today.value,
        Some(1)
    );
}

#[tokio::test]
async fn a_future_created_at_makes_the_age_unavailable_instead_of_rounding_to_zero() {
    let h = harness();
    let mut item = attention(&ask_id("fut", 0).0, AttentionKind::Question);
    item.created_at = at(T0 + 10_000);
    h.emit(vec![DeckEvent::AttentionOpened(item)]);
    let p = pressure(&h).await;
    let age = &p.metrics.oldest_open_age_s;
    assert_eq!(
        (age.value, age.quality, age.data_issue),
        (
            None,
            MetricQuality::Unavailable,
            Some(MetricDataIssue::FutureCreatedAt)
        )
    );
    assert_eq!(p.metrics.open_count.value, Some(1), "件数は数える");
    let warn = reason(&p, ReasonCode::MeasurementUnavailable);
    assert_eq!(warn.len(), 1);
    assert_eq!(
        (warn[0].effect, warn[0].metric),
        (ReasonEffect::Warn, Some(MetricName::OldestOpenAgeS))
    );
    // 古さは観測と警告だけで、停止の理由にはならない。
    assert_eq!(p.active_stage, Stage::L0);
}

// ---- 受け入れ条件 6・8（旧 POST との互換） ----

#[tokio::test]
async fn a_legacy_limit_change_sends_the_new_policy_back_to_observe_and_blocks_the_stages() {
    let h = harness();
    let body = with(Mode::Enforce, "e", |r| {
        r.confirmed_hold_limit = Patch::Value(10);
        r.l1_trigger = Patch::Value(5);
        r.l2_trigger = Patch::Value(8);
    });
    apply(&h, &body).await;
    open_asks(&h, "c", 6);
    tick(&h);
    assert_eq!(pressure(&h).await.active_stage, Stage::L1);
    let generation = snapshot(&h).await.0.config_generation;

    // 旧上限 10→6：新ポリシーは observe に戻り、実効 hold が解除され、L3 は再確認待ち、L2 に無効印。
    legacy(&h, Some(6), None, "l6").await;
    let (snap, _) = snapshot(&h).await;
    assert_eq!(snap.config_generation, generation + 1);
    assert_eq!(snap.policy.mode, Mode::Observe);
    assert_eq!(snap.policy.effective_hold_limit, 6);
    assert_eq!(snap.policy.l3.release_below_or_at, None);
    assert!(snap.needs_hold_limit_confirmation);
    assert_eq!(snap.blocked_stages, [Stage::L2]);
    assert_eq!(
        snap.policy.l2.unwrap().trigger,
        8,
        "L2 の数値は復帰の参照用に残す"
    );
    let p = pressure(&h).await;
    assert_eq!(p.active_stage, Stage::L0);
    assert_eq!(p.blocked_stages, [Stage::L2]);
    assert_eq!(reason(&p, ReasonCode::HoldLimitChangedReconfirm).len(), 1);
    assert_eq!(
        reason(&p, ReasonCode::HoldLimitChangedReconfirm)[0]
            .release
            .action,
        Some(ReleaseAction::ReconfirmPolicy)
    );
    // 無効段・解除値 null の L3 には queue_pressure も would の寄与もない（L1 の警告だけ）。
    assert!(
        reason(&p, ReasonCode::QueuePressure)
            .iter()
            .all(|r| r.stage == Some(Stage::L1))
    );
    // 旧ゲートとその理由は独立（open 6 ≥ 6）。
    assert_eq!(p.legacy_start_hold.active, Some(true));

    // 6→10 に戻しても、無効印・再確認待ちは残る。
    legacy(&h, Some(10), None, "l10").await;
    let (snap, _) = snapshot(&h).await;
    assert_eq!(snap.blocked_stages, [Stage::L2]);
    assert!(snap.needs_hold_limit_confirmation);
    assert_eq!(snap.policy.mode, Mode::Observe);
    assert_eq!(snap.policy.l3.release_below_or_at, None);
}

#[tokio::test]
async fn legacy_changes_that_keep_the_effective_limit_leave_the_new_policy_and_the_generation_alone()
 {
    let h = harness();
    let first = with(Mode::Observe, "o", |r| r.l1_trigger = Patch::Value(5));
    apply(&h, &first).await;
    let g0 = generation(&h).await;
    let observe_snapshot = snapshot(&h).await.0;

    // 行なしで日次だけ（実効 10→10）、明示 10 の挿入、削除：実効上限は 10 のままで、無効化しない。
    legacy(&h, None, Some(5), "d").await;
    assert_eq!(generation(&h).await, g0 + 1, "日次の変更で世代を一度進める");
    legacy(&h, Some(10), Some(5), "ten").await;
    assert_eq!(
        generation(&h).await,
        g0 + 1,
        "日次の変更で (10,5) の行ができているので、明示 10 の送り直しは同値で世代を進めない"
    );
    legacy(&h, None, None, "del").await;
    assert_eq!(generation(&h).await, g0 + 2, "旧行がなくなる");
    legacy(&h, None, None, "del2").await;
    assert_eq!(
        generation(&h).await,
        g0 + 2,
        "同値の更新（新しいキー）は世代を進めない"
    );
    let (snap, _) = snapshot(&h).await;
    assert!(snap.blocked_stages.is_empty() && !snap.needs_hold_limit_confirmation);
    assert_eq!(snap.policy.l1, observe_snapshot.policy.l1);

    // 旧上限 6 の行に日次だけ（hold_limit 省略）を送ると 10 が保存され、実効 6→10 で互換処理。
    let enforce = with(Mode::Enforce, "e", |r| {
        r.confirmed_hold_limit = Patch::Value(10)
    });
    apply(&h, &enforce).await;
    legacy(&h, Some(6), None, "six").await;
    // 同じ日次変更でも hold_limit:6 を併記すれば、実効上限は不変で互換処理なし。
    let (snap, tag) = snapshot(&h).await;
    assert!(snap.needs_hold_limit_confirmation, "10→6 の互換処理");
    let reconfirm = with(Mode::Observe, "r", |r| {
        r.confirmed_hold_limit = Patch::Value(6);
        r.l3_release_below_or_at = Patch::Value(4);
        // L1=5 は新 L3=6 より小さいので有効のまま。
    });
    let ok: AttentionPressureResponse = read(put(&h, Some(&tag), &reconfirm).await).await;
    assert!(ok.blocked_stages.is_empty());
    assert!(!snapshot(&h).await.0.needs_hold_limit_confirmation);
    let g = generation(&h).await;
    legacy(&h, Some(6), Some(9), "keep6").await;
    assert_eq!(snapshot(&h).await.0.policy.mode, Mode::Observe);
    let (snap, _) = snapshot(&h).await;
    assert!(
        !snap.needs_hold_limit_confirmation,
        "hold_limit:6 を併記すれば互換処理なし"
    );
    assert_eq!(generation(&h).await, g + 1, "日次の変更は世代を進める");
    legacy(&h, None, Some(9), "to10").await;
    assert!(
        snapshot(&h).await.0.needs_hold_limit_confirmation,
        "hold_limit を省略した日次だけの POST は 6→10"
    );
}

#[tokio::test]
async fn deleting_an_explicit_twelve_returns_to_ten_and_applies_the_same_compat_step() {
    let h = harness();
    legacy(&h, Some(12), None, "twelve").await;
    let body = with(Mode::Enforce, "e", |r| {
        r.confirmed_hold_limit = Patch::Value(12)
    });
    apply(&h, &body).await;
    assert!(!snapshot(&h).await.0.needs_hold_limit_confirmation);
    legacy(&h, None, None, "delete").await; // 12 → 既定 10
    let (snap, _) = snapshot(&h).await;
    assert_eq!(snap.policy.effective_hold_limit, 10);
    assert!(snap.needs_hold_limit_confirmation);
    assert_eq!(snap.policy.mode, Mode::Observe);
}

#[tokio::test]
async fn a_new_policy_that_was_never_made_gets_no_blocks_or_reconfirmation_from_a_legacy_change() {
    let h = harness();
    legacy(&h, Some(6), None, "six").await;
    legacy(&h, Some(10), None, "ten").await;
    let (snap, _) = snapshot(&h).await;
    assert!(snap.blocked_stages.is_empty() && !snap.needs_hold_limit_confirmation);
    assert_eq!(snap.policy.mode, Mode::Observe);
    assert!(
        snap.config_generation > 0,
        "ETag 用の世代と応答の控えだけは残る"
    );
}

#[tokio::test]
async fn the_first_enforce_needs_the_confirmed_limit_even_without_a_legacy_row() {
    let h = harness();
    let (_, tag) = snapshot(&h).await;
    let bare = request(Mode::Enforce, "bare");
    refuse(
        put(&h, Some(&tag), &bare).await,
        PressureErrorCode::InvalidPressurePolicy,
    )
    .await;
    let wrong = with(Mode::Enforce, "wrong", |r| {
        r.confirmed_hold_limit = Patch::Value(9)
    });
    refuse(
        put(&h, Some(&tag), &wrong).await,
        PressureErrorCode::InvalidPressurePolicy,
    )
    .await;
    let null = with(Mode::Enforce, "null", |r| {
        r.confirmed_hold_limit = Patch::Null
    });
    refuse(
        put(&h, Some(&tag), &null).await,
        PressureErrorCode::InvalidPressurePolicy,
    )
    .await;
    let ok = with(Mode::Enforce, "ok", |r| {
        r.confirmed_hold_limit = Patch::Value(10)
    });
    let p: AttentionPressureResponse = read(put(&h, Some(&tag), &ok).await).await;
    assert_eq!(p.policy.mode, Mode::Enforce);
    assert_eq!(
        p.policy.max_concurrent_auto_generations, None,
        "同時枠は暗黙で入らない"
    );
    // enforce のままの編集は確認値を省ける（送るなら一致が必要）。
    let edit = with(Mode::Enforce, "edit", |r| {
        r.max_concurrent_auto_generations = Patch::Value(3)
    });
    let p = apply(&h, &edit).await;
    assert_eq!(p.policy.max_concurrent_auto_generations, Some(3));
    let stale = with(Mode::Enforce, "stale", |r| {
        r.confirmed_hold_limit = Patch::Value(9)
    });
    let (_, tag) = snapshot(&h).await;
    refuse(
        put(&h, Some(&tag), &stale).await,
        PressureErrorCode::InvalidPressurePolicy,
    )
    .await;
    let zero = with(Mode::Enforce, "zero", |r| {
        r.max_concurrent_auto_generations = Patch::Value(0)
    });
    refuse(
        put(&h, Some(&tag), &zero).await,
        PressureErrorCode::InvalidPressurePolicy,
    )
    .await;
    // 同時枠を外す（明示 null）。
    let none = with(Mode::Enforce, "none", |r| {
        r.max_concurrent_auto_generations = Patch::Null
    });
    assert_eq!(
        apply(&h, &none)
            .await
            .policy
            .max_concurrent_auto_generations,
        None
    );
}

/// L1=5、L2=8 を enforce で作り、旧上限 10→6→10 にして、L2 に無効印がある再確認待ちの状態にする。
async fn blocked_l2_harness() -> Harness {
    let h = harness();
    let body = with(Mode::Enforce, "e", |r| {
        r.confirmed_hold_limit = Patch::Value(10);
        r.l1_trigger = Patch::Value(5);
        r.l2_trigger = Patch::Value(8);
    });
    apply(&h, &body).await;
    legacy(&h, Some(6), None, "l6").await;
    legacy(&h, Some(10), None, "l10").await;
    h
}

#[tokio::test]
async fn incomplete_restore_inputs_are_422_and_leave_everything_unchanged_under_the_same_etag() {
    let h = blocked_l2_harness().await;
    let (before, tag) = snapshot(&h).await;
    assert_eq!(before.blocked_stages, [Stage::L2]);
    assert_eq!(before.policy.mode, Mode::Observe);
    assert!(before.needs_hold_limit_confirmation && before.policy.l3.release_below_or_at.is_none());

    type Edit = fn(&mut SetPressurePolicyRequest);
    let attempts: Vec<(&str, Edit)> = vec![
        ("解除欄だけ", |r| {
            r.l2_release_below_or_at = Patch::Value(6)
        }),
        ("解除欄だけ＋確認値", |r| {
            r.l2_release_below_or_at = Patch::Value(6);
            r.confirmed_hold_limit = Patch::Value(10);
        }),
        ("同じ l2_trigger だけ", |r| {
            r.l2_trigger = Patch::Value(8)
        }),
        ("同じ l2_trigger だけ＋確認値", |r| {
            r.l2_trigger = Patch::Value(8);
            r.confirmed_hold_limit = Patch::Value(10);
        }),
        ("trigger と解除値、確認値の省略", |r| {
            r.l2_trigger = Patch::Value(8);
            r.l2_release_below_or_at = Patch::Value(6);
        }),
        ("trigger と解除値、確認値 null", |r| {
            r.l2_trigger = Patch::Value(8);
            r.l2_release_below_or_at = Patch::Value(6);
            r.confirmed_hold_limit = Patch::Null;
        }),
        ("trigger と解除値、確認値の不一致", |r| {
            r.l2_trigger = Patch::Value(8);
            r.l2_release_below_or_at = Patch::Value(6);
            r.confirmed_hold_limit = Patch::Value(9);
        }),
        ("trigger null＋解除欄（明示 null も 422）", |r| {
            r.l2_trigger = Patch::Null;
            r.l2_release_below_or_at = Patch::Null;
        }),
        ("trigger null＋解除値", |r| {
            r.l2_trigger = Patch::Null;
            r.l2_release_below_or_at = Patch::Value(6);
        }),
        // 他の変更（L1 の発火値・同時枠）を含めても、部分保存しない。
        ("他の変更つきの不完全な復帰", |r| {
            r.l1_trigger = Patch::Value(4);
            r.l1_release_below_or_at = Patch::Value(2);
            r.max_concurrent_auto_generations = Patch::Value(2);
            r.l2_release_below_or_at = Patch::Value(6);
        }),
    ];
    for (n, (name, edit)) in attempts.into_iter().enumerate() {
        let body = with(Mode::Observe, &format!("bad{n}"), edit);
        refuse(
            put(&h, Some(&tag), &body).await,
            PressureErrorCode::InvalidPressurePolicy,
        )
        .await;
        // 同じ ETag のまま何も変わらない（設定・値の由来・無効印・再確認フラグ・世代）。
        assert_eq!(snapshot(&h).await, (before.clone(), tag.clone()), "{name}");
    }
    // 確認値だけで復帰しない。両欄省略の通常 observe は無効 L2 を保持する（同値更新なら世代も不変）。
    let only_confirm = with(Mode::Observe, "confirm", |r| {
        r.confirmed_hold_limit = Patch::Value(10)
    });
    let p: AttentionPressureResponse = read(put(&h, Some(&tag), &only_confirm).await).await;
    assert_eq!(p.blocked_stages, [Stage::L2]);
    assert_eq!(snapshot(&h).await, (before.clone(), tag.clone()));
    let plain = request(Mode::Observe, "plain");
    let p: AttentionPressureResponse = read(put(&h, Some(&tag), &plain).await).await;
    assert_eq!(p.blocked_stages, [Stage::L2]);
    assert_eq!(p.config_generation, before.config_generation);
}

#[tokio::test]
async fn a_blocked_stage_can_be_deleted_by_a_null_trigger_without_a_confirmation_and_stays_pending()
{
    let h = blocked_l2_harness().await;
    let del = with(Mode::Observe, "del", |r| r.l2_trigger = Patch::Null);
    let p = apply(&h, &del).await;
    assert!(p.policy.l2.is_none() && p.blocked_stages.is_empty());
    let (snap, _) = snapshot(&h).await;
    assert!(snap.needs_hold_limit_confirmation, "L3 の再確認待ちは維持");
    assert_eq!(snap.policy.l3.release_below_or_at, None);
}

#[tokio::test]
async fn observe_can_restore_a_stage_and_leave_l3_pending_but_enforce_needs_the_full_reconfirmation()
 {
    let h = blocked_l2_harness().await;
    let restore = |mode, k: &str, l3: Patch<u32>, confirmed: Patch<u32>| {
        with(mode, k, move |r| {
            r.l2_trigger = Patch::Value(8);
            r.l2_release_below_or_at = Patch::Value(6);
            r.confirmed_hold_limit = confirmed;
            r.l3_release_below_or_at = l3;
        })
    };
    let (before, tag) = snapshot(&h).await;
    // enforce への切替（または明示再確認）を伴う PUT：L3 解除欄の省略／null（既定が 8 でも）・確認値なし／不一致・
    // 候補に無効段が残る場合は、いずれも 422 で設定不変。
    let bad = [
        restore(Mode::Enforce, "b1", Patch::Absent, Patch::Value(10)),
        restore(Mode::Enforce, "b2", Patch::Null, Patch::Value(10)),
        restore(Mode::Enforce, "b3", Patch::Value(8), Patch::Absent),
        restore(Mode::Enforce, "b4", Patch::Value(8), Patch::Value(9)),
        restore(Mode::Observe, "b5", Patch::Value(8), Patch::Absent), // observe の明示再確認も同じ条件
        restore(Mode::Observe, "b6", Patch::Value(8), Patch::Value(9)),
        with(Mode::Enforce, "b7", |r| {
            // L2 を復帰せず（無効段が残る）enforce にする。
            r.confirmed_hold_limit = Patch::Value(10);
            r.l3_release_below_or_at = Patch::Value(8);
        }),
        with(Mode::Observe, "b8", |r| {
            r.confirmed_hold_limit = Patch::Value(10);
            r.l3_release_below_or_at = Patch::Value(8);
        }),
    ];
    for (n, body) in bad.iter().enumerate() {
        refuse(
            put(&h, Some(&tag), body).await,
            PressureErrorCode::InvalidPressurePolicy,
        )
        .await;
        assert_eq!(snapshot(&h).await, (before.clone(), tag.clone()), "bad{n}");
    }
    // observe で必要な欄をすべて明示して L2 を復帰し、L3 解除欄を省略：L2 の無効印だけが消える。
    let p: AttentionPressureResponse = read(
        put(
            &h,
            Some(&tag),
            &restore(Mode::Observe, "ok1", Patch::Absent, Patch::Value(10)),
        )
        .await,
    )
    .await;
    assert!(p.blocked_stages.is_empty());
    let (snap, tag2) = snapshot(&h).await;
    assert!(
        snap.needs_hold_limit_confirmation,
        "L3 は null のまま再確認待ち"
    );
    assert_eq!(snap.policy.l3.release_below_or_at, None);
    assert_eq!(
        snap.policy.l2.unwrap(),
        StagePolicy {
            trigger: 8,
            release_below_or_at: Some(6),
            release_source: Some(ReleaseSource::Explicit)
        }
    );
    // 再確認待ち中の通常の observe 編集は、L3 を補完せず待ちを維持する。
    let plain: AttentionPressureResponse =
        read(put(&h, Some(&tag2), &request(Mode::Observe, "plain")).await).await;
    assert_eq!(plain.policy.l3.release_below_or_at, None);
    assert!(snapshot(&h).await.0.needs_hold_limit_confirmation);
}

#[tokio::test]
async fn restoring_l2_reconfirming_l3_and_enforcing_succeed_in_one_put() {
    let h = blocked_l2_harness().await;
    let body = with(Mode::Enforce, "all", |r| {
        r.l2_trigger = Patch::Value(8);
        r.l2_release_below_or_at = Patch::Value(6);
        r.confirmed_hold_limit = Patch::Value(10);
        r.l3_release_below_or_at = Patch::Value(8);
    });
    let p = apply(&h, &body).await;
    assert_eq!(p.policy.mode, Mode::Enforce);
    assert!(p.blocked_stages.is_empty());
    let (snap, _) = snapshot(&h).await;
    assert!(
        !snap.needs_hold_limit_confirmation,
        "無効印と再確認フラグが同時に消える"
    );
    assert_eq!(
        snap.policy.l3,
        StagePolicy {
            trigger: 10,
            release_below_or_at: Some(8),
            release_source: Some(ReleaseSource::Explicit)
        }
    );
    assert_eq!(
        snap.policy.l1.unwrap().release_below_or_at,
        Some(3),
        "L1 解除 3 を前提"
    );
    // その後の enforce 内の編集は確認値を省ける。
    let p = apply(
        &h,
        &with(Mode::Enforce, "later", |r| {
            r.max_concurrent_auto_generations = Patch::Value(2)
        }),
    )
    .await;
    assert_eq!(p.policy.max_concurrent_auto_generations, Some(2));
}

#[tokio::test]
async fn deleting_the_blocked_stage_can_reconfirm_in_the_same_put() {
    let h = blocked_l2_harness().await;
    let body = with(Mode::Enforce, "del", |r| {
        r.l2_trigger = Patch::Null;
        r.confirmed_hold_limit = Patch::Value(10);
        r.l3_release_below_or_at = Patch::Value(8);
    });
    let p = apply(&h, &body).await;
    assert!(p.blocked_stages.is_empty() && p.policy.l2.is_none());
    assert!(!snapshot(&h).await.0.needs_hold_limit_confirmation);
    assert_eq!(p.policy.mode, Mode::Enforce);
}

#[tokio::test]
async fn trigger_one_needs_the_adjacent_acceptance_for_enforce_only() {
    let h = harness();
    // observe：承認不要。新設 L1 の解除欄省略は既定 0、明示 0 は explicit、明示 null は未確定。
    let p = apply(
        &h,
        &with(Mode::Observe, "a", |r| r.l1_trigger = Patch::Value(1)),
    )
    .await;
    let l1 = p.policy.l1.unwrap();
    assert_eq!(
        (l1.release_below_or_at, l1.release_source),
        (Some(0), Some(ReleaseSource::Default))
    );
    let p = apply(
        &h,
        &with(Mode::Observe, "b", |r| {
            r.l1_trigger = Patch::Value(1);
            r.l1_release_below_or_at = Patch::Value(0);
        }),
    )
    .await;
    assert_eq!(
        p.policy.l1.unwrap().release_source,
        Some(ReleaseSource::Explicit)
    );
    let p = apply(
        &h,
        &with(Mode::Observe, "c", |r| {
            r.l1_trigger = Patch::Value(1);
            r.l1_release_below_or_at = Patch::Null;
        }),
    )
    .await;
    assert_eq!(p.policy.l1.unwrap().release_below_or_at, None);
    // enforce：解除欄の null・明示 0・省略のいずれでも、承認なしは 422。承認ありは通る。
    let (_, tag) = snapshot(&h).await;
    for (n, release) in [Patch::Null, Patch::Value(0), Patch::Absent]
        .into_iter()
        .enumerate()
    {
        let body = with(Mode::Enforce, &format!("e{n}"), |r| {
            r.confirmed_hold_limit = Patch::Value(10);
            r.l1_trigger = Patch::Value(1);
            r.l1_release_below_or_at = release;
        });
        refuse(
            put(&h, Some(&tag), &body).await,
            PressureErrorCode::InvalidPressurePolicy,
        )
        .await;
    }
    let ok = with(Mode::Enforce, "ok", |r| {
        r.confirmed_hold_limit = Patch::Value(10);
        r.l1_trigger = Patch::Value(1);
        r.accept_adjacent_threshold = true;
    });
    let p: AttentionPressureResponse = read(put(&h, Some(&tag), &ok).await).await;
    assert_eq!(p.policy.mode, Mode::Enforce);
    // 実効旧上限 1 の L3 でも同じ（enforce は承認が必須、observe は不要）。
    let h = harness();
    legacy(&h, Some(1), None, "one").await;
    let (_, tag) = snapshot(&h).await;
    let bare = with(Mode::Enforce, "bare", |r| {
        r.confirmed_hold_limit = Patch::Value(1)
    });
    refuse(
        put(&h, Some(&tag), &bare).await,
        PressureErrorCode::InvalidPressurePolicy,
    )
    .await;
    assert_eq!(
        apply(&h, &request(Mode::Observe, "obs"))
            .await
            .policy
            .l3
            .trigger,
        1
    );
    let accepted = with(Mode::Enforce, "acc", |r| {
        r.confirmed_hold_limit = Patch::Value(1);
        r.accept_adjacent_threshold = true;
    });
    assert_eq!(
        apply(&h, &accepted).await.policy.l3.release_below_or_at,
        Some(0)
    );
}

#[tokio::test]
async fn order_and_non_decreasing_checks_run_after_the_defaults_are_filled() {
    let h = harness();
    let (_, tag) = snapshot(&h).await;
    // L1=4（既定 2）、L2=6 の明示解除値 1：単段の範囲は満たすが 2 > 1 で 422。
    let body = with(Mode::Observe, "o", |r| {
        r.l1_trigger = Patch::Value(4);
        r.l2_trigger = Patch::Value(6);
        r.l2_release_below_or_at = Patch::Value(1);
    });
    refuse(
        put(&h, Some(&tag), &body).await,
        PressureErrorCode::InvalidPressurePolicy,
    )
    .await;
    // 厳密な昇順：L1 >= L2、L2 >= L3(10) は 422。
    for (n, (l1, l2)) in [(6, 6), (7, 6), (5, 10), (5, 11)].into_iter().enumerate() {
        let body = with(Mode::Observe, &format!("ord{n}"), |r| {
            r.l1_trigger = Patch::Value(l1);
            r.l2_trigger = Patch::Value(l2);
        });
        refuse(
            put(&h, Some(&tag), &body).await,
            PressureErrorCode::InvalidPressurePolicy,
        )
        .await;
    }
    // 解除値の単段の範囲：発火値 5 の解除値は 3 以下。
    let wide = with(Mode::Observe, "wide", |r| {
        r.l1_trigger = Patch::Value(5);
        r.l1_release_below_or_at = Patch::Value(4);
    });
    refuse(
        put(&h, Some(&tag), &wide).await,
        PressureErrorCode::InvalidPressurePolicy,
    )
    .await;
    // 未設定段に解除値だけ、削除する段に解除欄は、null でも 422。
    let lone = with(Mode::Observe, "lone", |r| {
        r.l2_release_below_or_at = Patch::Null
    });
    refuse(
        put(&h, Some(&tag), &lone).await,
        PressureErrorCode::InvalidPressurePolicy,
    )
    .await;
    let (snap, tag_after) = snapshot(&h).await;
    assert_eq!((snap.config_generation, tag_after), (0, tag));
    // 解除値が同じなら 0 が並んでもよい（非減少）。
    let zeros = with(Mode::Observe, "z", |r| {
        r.l1_trigger = Patch::Value(1);
        r.l2_trigger = Patch::Value(2);
    });
    let p = apply(&h, &zeros).await;
    assert_eq!(
        (
            p.policy.l1.unwrap().release_below_or_at,
            p.policy.l2.unwrap().release_below_or_at
        ),
        (Some(0), Some(0))
    );
}

// ---- 受け入れ条件 9（旧 POST・原子性・同時実行） ----

#[tokio::test]
async fn the_legacy_post_replays_a_success_and_refuses_unattributable_old_keys_with_409() {
    let h = harness();
    let first = legacy(&h, Some(4), Some(20), "same").await;
    // 二重更新なし：同じキーの再送は最初の結果のまま、世代も進まない。
    let g = h
        .service
        .attention_pressure(&me(), &project())
        .unwrap()
        .config_generation;
    assert_eq!(legacy(&h, Some(4), Some(20), "same").await, first);
    assert_eq!(
        h.service
            .attention_pressure(&me(), &project())
            .unwrap()
            .config_generation,
        g
    );
    // 同じキーで別の要求は 409。
    let response = h.post(LIMITS, &limit(Some(5), Some(20), "same")).await;
    refuse(response, PressureErrorCode::IdempotencyConflict).await;
    // 順序：企画の存在 → 冪等性 → 本文検証。
    let mut ghost = limit(Some(3), None, "ghost");
    ghost.project = ProjectId("ghost".into());
    refuse(
        h.post(LIMITS, &ghost).await,
        PressureErrorCode::ProjectNotFound,
    )
    .await;
    refuse(
        h.post(LIMITS, &limit(Some(0), None, "zero")).await,
        PressureErrorCode::InvalidRequest,
    )
    .await;
    refuse(
        h.post(LIMITS, &limit(None, Some(0), "zero2")).await,
        PressureErrorCode::InvalidRequest,
    )
    .await;
    assert_eq!(read::<AttentionLimits>(h.get(LIMITS).await).await, first);

    // 移行前の旧キー（一般の冪等の表にだけある）は、主体・応答範囲の記録がないので 409。再実行も開示もしない。
    let seeded = SetAgentSettingsRequest {
        target: SettingsTarget::Project(project()),
        model: Some("haiku".into()),
        effort: None,
        idempotency_key: key("old"),
    };
    let _: AgentSettings = read(h.post("/v2/agent-settings", &seeded).await).await;
    let response = h.post(LIMITS, &limit(Some(9), None, "old")).await;
    let error = refuse(response, PressureErrorCode::IdempotencyConflict).await;
    assert!(
        !error.message.contains("hold_limit"),
        "過去の応答を開示しない"
    );
    assert_eq!(
        read::<AttentionLimits>(h.get(LIMITS).await).await,
        first,
        "再実行しない"
    );
}

#[tokio::test]
async fn a_failed_commit_changes_nothing_on_either_side_and_is_not_remembered() {
    let store = MemoryStore::default();
    let fault = store.pressure_fault();
    let h = harness_with(store);
    h.service.poll_works().unwrap();
    apply(
        &h,
        &with(Mode::Observe, "seed", |r| r.l1_trigger = Patch::Value(5)),
    )
    .await;
    let (before, tag) = snapshot(&h).await;
    let limits_before: AttentionLimits = read(h.get(LIMITS).await).await;

    fault.store(true, std::sync::atomic::Ordering::SeqCst);
    // 新 PUT：503 pressure_store_unavailable。設定・世代・応答の控えのどれも片側だけ確定しない。
    let body = with(Mode::Observe, "put", |r| {
        r.l1_trigger = Patch::Value(6);
        r.l1_release_below_or_at = Patch::Value(1);
    });
    refuse(
        put(&h, Some(&tag), &body).await,
        PressureErrorCode::PressureStoreUnavailable,
    )
    .await;
    // 旧 POST：旧設定だけを保存するフォールバックは禁止。
    let response = h.post(LIMITS, &limit(Some(6), Some(3), "legacy")).await;
    refuse(response, PressureErrorCode::PressureStoreUnavailable).await;
    fault.store(false, std::sync::atomic::Ordering::SeqCst);
    assert_eq!(snapshot(&h).await, (before.clone(), tag.clone()));
    assert_eq!(
        read::<AttentionLimits>(h.get(LIMITS).await).await,
        limits_before
    );

    // 失敗は覚えないので、同じキーでやり直せる。
    let p: AttentionPressureResponse = read(put(&h, Some(&tag), &body).await).await;
    assert_eq!(p.policy.l1.unwrap().trigger, 6);
    let again = legacy(&h, Some(6), Some(3), "legacy").await;
    assert_eq!(again.limits[0].hold_limit, 6);
}

#[tokio::test]
async fn an_older_etag_fails_with_412_after_a_legacy_change_that_came_first() {
    let h = harness();
    apply(
        &h,
        &with(Mode::Observe, "seed", |r| r.l1_trigger = Patch::Value(5)),
    )
    .await;
    let (_, stale) = snapshot(&h).await;
    legacy(&h, Some(7), None, "first").await;
    let body = with(Mode::Observe, "late", |r| {
        r.l1_trigger = Patch::Value(4);
        r.l1_release_below_or_at = Patch::Value(1);
    });
    refuse(
        put(&h, Some(&stale), &body).await,
        PressureErrorCode::ConfigGenerationConflict,
    )
    .await;
    let (_, fresh) = snapshot(&h).await;
    assert_eq!(put(&h, Some(&fresh), &body).await.status().as_u16(), 200);
}

#[tokio::test(flavor = "multi_thread")]
async fn concurrent_puts_with_one_key_change_the_state_once_and_agree_on_the_answer() {
    let h = harness();
    let (_, tag) = snapshot(&h).await;
    let body = with(Mode::Observe, "same", |r| r.l1_trigger = Patch::Value(5));
    let (a, b) = tokio::join!(put(&h, Some(&tag), &body), put(&h, Some(&tag), &body));
    assert_eq!((a.status().as_u16(), b.status().as_u16()), (200, 200));
    assert_eq!(bytes(a).await, bytes(b).await);
    assert_eq!(snapshot(&h).await.0.config_generation, 1, "更新は一度だけ");
    // 別のキーの同時要求は、一方だけが更新し、もう一方は 412。
    let (_, tag) = snapshot(&h).await;
    let x = with(Mode::Observe, "x", |r| {
        r.l1_trigger = Patch::Value(6);
        r.l1_release_below_or_at = Patch::Value(1);
    });
    let y = with(Mode::Observe, "y", |r| {
        r.l1_trigger = Patch::Value(7);
        r.l1_release_below_or_at = Patch::Value(1);
    });
    let (rx, ry) = tokio::join!(put(&h, Some(&tag), &x), put(&h, Some(&tag), &y));
    let mut statuses = [rx.status().as_u16(), ry.status().as_u16()];
    statuses.sort_unstable();
    assert_eq!(statuses, [200, 412]);
    assert_eq!(snapshot(&h).await.0.config_generation, 2);
}

#[tokio::test]
async fn config_generation_moves_only_when_the_stored_state_changes() {
    let h = harness();
    let body = with(Mode::Observe, "a", |r| r.l1_trigger = Patch::Value(5));
    assert_eq!(apply(&h, &body).await.config_generation, 1);
    // 新しいキー・同じ値と由来の同値更新では世代を進めない。
    let same = with(Mode::Observe, "b", |r| r.l1_trigger = Patch::Value(5));
    assert_eq!(apply(&h, &same).await.config_generation, 1);
    // A→B→A はそれぞれ進める。
    let b = with(Mode::Observe, "c", |r| {
        r.l1_trigger = Patch::Value(6);
        r.l1_release_below_or_at = Patch::Value(1);
    });
    assert_eq!(apply(&h, &b).await.config_generation, 2);
    let a = with(Mode::Observe, "d", |r| {
        r.l1_trigger = Patch::Value(5);
        r.l1_release_below_or_at = Patch::Value(1);
    });
    assert_eq!(apply(&h, &a).await.config_generation, 3);
    // 設定の削除後も世代は保持する。
    let del = with(Mode::Observe, "e", |r| r.l1_trigger = Patch::Null);
    assert_eq!(apply(&h, &del).await.config_generation, 4);
    assert_eq!(snapshot(&h).await.0.config_generation, 4);
    // 段の入退場（ランタイム）は世代を進めない。
    let enforce = with(Mode::Enforce, "f", |r| {
        r.confirmed_hold_limit = Patch::Value(10)
    });
    assert_eq!(apply(&h, &enforce).await.config_generation, 5);
    open_asks(&h, "g", 10);
    tick(&h);
    assert_eq!(snapshot(&h).await.0.config_generation, 5);
    assert_eq!(
        h.service
            .attention_pressure(&me(), &project())
            .unwrap()
            .active_stage,
        Stage::L3
    );
}

// ---- 受け入れ条件 10・4（入場の判定・調査） ----

#[tokio::test]
async fn l2_holds_p3_and_p4_and_an_unknown_priority_only_for_the_governed_generation() {
    let h = harness();
    let body = with(Mode::Enforce, "e", |r| {
        r.confirmed_hold_limit = Patch::Value(10);
        r.l1_trigger = Patch::Value(2);
        r.l2_trigger = Patch::Value(3);
    });
    apply(&h, &body).await;
    open_asks(&h, "q", 3);
    tick(&h);
    let admit = |kind, priority| {
        h.service
            .pressure_admission(&project(), kind, priority)
            .unwrap()
    };
    use GeneratorKind::{LowPriority, NewWork, Survey};
    for held in [Priority::P3, Priority::P4] {
        let d = admit(LowPriority, PriorityState::Known(held));
        assert_eq!(
            (d.effect, d.bases),
            (
                AdmissionEffect::Held,
                vec![AdmissionBasis::Stage(Stage::L2)]
            )
        );
    }
    for free in [Priority::P0, Priority::P1, Priority::P2] {
        assert_eq!(
            admit(LowPriority, PriorityState::Known(free)).effect,
            AdmissionEffect::Allow,
            "{free:?}"
        );
    }
    let unknown = admit(LowPriority, PriorityState::Unknown);
    assert_eq!(
        (unknown.effect, unknown.bases),
        (AdmissionEffect::Held, vec![AdmissionBasis::PriorityUnknown])
    );
    assert_eq!(
        admit(Survey, PriorityState::Unknown).effect,
        AdmissionEffect::Held,
        "L1 以上で調査は保留"
    );
    assert_eq!(
        admit(NewWork, PriorityState::Unknown).effect,
        AdmissionEffect::Allow,
        "L3 でなければ新規作業は通る"
    );

    // observe では警告だけ（保留を作らない）。
    apply(&h, &request(Mode::Observe, "o")).await;
    let warn = admit(LowPriority, PriorityState::Unknown);
    assert_eq!(
        (warn.effect, warn.bases),
        (AdmissionEffect::Warn, vec![AdmissionBasis::PriorityUnknown])
    );
    assert_eq!(
        admit(LowPriority, PriorityState::Known(Priority::P3)).effect,
        AdmissionEffect::Warn
    );
    assert_eq!(
        admit(LowPriority, PriorityState::Known(Priority::P1)).effect,
        AdmissionEffect::Allow
    );
    // GET の経路の状態：接続した生成経路（Dot への Todo の Track の知らせ＝低優先度の新規 Track と新規作業）は
    // 実際の効果（observe は警告だけ）を返し、未接続の調査・探索は `not_supported`（停止したと報告しない）。
    let p = pressure(&h).await;
    let kinds: Vec<_> = p
        .generators
        .iter()
        .map(|g| (g.kind, g.effect, g.would_hold))
        .collect();
    assert_eq!(
        kinds,
        [
            (Survey, GeneratorEffect::NotSupported, Some(true)),
            (LowPriority, GeneratorEffect::Warn, Some(true)),
            (NewWork, GeneratorEffect::Allow, Some(false)),
        ]
    );
    assert_eq!(
        p.generators[0]
            .reasons
            .iter()
            .map(|r| r.reason_code)
            .collect::<Vec<_>>(),
        [ReasonCode::GeneratorNotSupported]
    );
    assert!(
        p.generators[1]
            .reasons
            .iter()
            .all(|r| r.reason_code == ReasonCode::QueuePressure),
        "接続した経路の理由は件数の段"
    );
    assert!(p.generators[2].reasons.is_empty());
    assert_eq!(p.next_check_at, None);
    // 調査トグルの希望は変えない（保存済みの ON を勝手に OFF にしない）：希望は未確認で、実効は not_supported。
    assert_eq!(p.research.requested, None);
    assert_eq!(p.research.effective, ResearchEffect::NotSupported);
}

#[tokio::test]
async fn pressure_is_per_project_and_not_leaked_between_projects() {
    let h = harness();
    // 企画 p の背圧が、他の企画の設定・応答に波及しない（別企画の ETag は別）。
    let (_, tag_p) = snapshot(&h).await;
    apply(
        &h,
        &with(Mode::Observe, "a", |r| r.l1_trigger = Patch::Value(5)),
    )
    .await;
    let other = h
        .raw(
            Request::put("/v2/attention-pressure/ghost/policy")
                .header(header::CONTENT_TYPE, "application/json")
                .header(header::IF_MATCH, tag_p)
                .body(Body::from(
                    serde_json::to_vec(&request(Mode::Observe, "x")).unwrap(),
                ))
                .unwrap(),
        )
        .await;
    refuse(other, PressureErrorCode::ProjectNotFound).await;
}
