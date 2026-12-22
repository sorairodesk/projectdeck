//! 正式パック（#246）の対象の判断待ちを、提示版から描いて答えるときの、入力の持ち方と送る値。
//! ブラウザなしで試験できる。
//!
//! 対象の判断待ちでは、ライブの判断待ちの行（問い・選択肢・推奨・リスク）を表示に混ぜない。サービスが保存して
//! 返した提示版（[`DecisionPresentation`]）の選択肢・順序・推奨・リスク・材料だけを描き、その版の ID を
//! 答えに付けて送る。古い版・版 ID なしはサービスが断るので、提示し直して見せ直す。

use deck_api::{
    ApiErrorKind, DECISION_NOT_ENROLLED, DECISION_PRESENTATION_REQUIRED,
    DECISION_PRESENTATION_STALE, DecisionPresentation, DecisionReason, ExplainedAnswerRequest,
    IdempotencyKey,
};

use crate::base::ClientError;

/// 提示版の取得の結果。
#[derive(Debug, Clone, PartialEq)]
pub enum Presented {
    /// 正式パックの対象。この提示版を描いて答える。
    Strict(Box<DecisionPresentation>),
    /// 対象ではない（従来の回答欄を出す）。
    Ordinary,
    /// 取れなかった。理由を出して、もう一度提示する道を残す（従来の欄には落とさない）。
    Failed(String),
}

/// `POST /v2/attention/{id}/presentation` の結果を分ける。対象外は 409 の印（[`DECISION_NOT_ENROLLED`]）だけ。
pub fn classify(result: Result<DecisionPresentation, ClientError>) -> Presented {
    match result {
        Ok(presentation) => Presented::Strict(Box::new(presentation)),
        Err(error) if has_code(&error, DECISION_NOT_ENROLLED) => Presented::Ordinary,
        Err(error) => Presented::Failed(error.to_string()),
    }
}

fn has_code(error: &ClientError, code: &str) -> bool {
    matches!(error, ClientError::Api(api)
        if api.kind == ApiErrorKind::Conflict && api.message.starts_with(code))
}

/// 提示版が古い・版 ID がない・対象ではなくなったとして断られたか。提示し直して見せ直す（そのまま再送しない）。
/// 対象ではなくなったときは、取り直しで [`Presented::Ordinary`] になり、従来の回答欄が出る。
pub fn needs_re_presentation(error: &ClientError) -> bool {
    [
        DECISION_PRESENTATION_STALE,
        DECISION_PRESENTATION_REQUIRED,
        DECISION_NOT_ENROLLED,
    ]
    .iter()
    .any(|code| has_code(error, code))
}

/// 画面に描く選択肢1つ。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OptionRow {
    pub key: String,
    pub label: String,
    pub recommended: bool,
}

/// 画面に描く材料1つ。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MaterialRow {
    /// 発生元（例：`attention`）。
    pub origin: String,
    pub kind: String,
    /// 版。取れなかったときは、その理由（「版なし：…」）。出所と版を落とさない。
    pub version: String,
    pub status: String,
    pub excerpt: String,
}

/// 提示版から作る、画面の中身。ライブの判断待ちは引数に取らない（混ぜられない）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExplainedView {
    pub presentation_id: String,
    pub ask: String,
    /// 提示版の並びのまま。
    pub options: Vec<OptionRow>,
    pub multi_select: bool,
    pub recommendation_basis: Option<String>,
    pub risk: Option<String>,
    pub reversibility: Option<String>,
    pub premise: Option<String>,
    /// 提示した期限（提示版の値。ライブの期限は使わない）。
    pub deadline: Option<deck_api::Timestamp>,
    pub missing: Vec<String>,
    pub materials: Vec<MaterialRow>,
}

pub fn view_of(presentation: &DecisionPresentation) -> ExplainedView {
    let snapshot = &presentation.snapshot;
    ExplainedView {
        presentation_id: presentation.presentation_id.clone(),
        ask: snapshot.ask.clone(),
        options: snapshot
            .options
            .iter()
            .map(|option| OptionRow {
                key: option.key.clone(),
                label: option.label.clone(),
                recommended: snapshot.recommended_key.as_deref() == Some(option.key.as_str()),
            })
            .collect(),
        multi_select: snapshot.multi_select,
        recommendation_basis: snapshot.recommendation_basis.clone(),
        risk: snapshot.risk.clone(),
        reversibility: snapshot.reversibility.clone(),
        premise: snapshot.premise.clone(),
        deadline: snapshot.deadline,
        missing: snapshot.missing.clone(),
        materials: presentation
            .materials
            .iter()
            .map(|material| MaterialRow {
                origin: material.origin.clone(),
                version: material.version.clone().unwrap_or_else(|| {
                    format!(
                        "版なし：{}",
                        material
                            .version_absent_reason
                            .as_deref()
                            .unwrap_or("理由の記録なし")
                    )
                }),
                kind: material.kind.clone(),
                status: material.status.clone(),
                excerpt: material.excerpt.clone(),
            })
            .collect(),
    }
}

/// 選んだ案（キー）で答える要求。提示版の ID を付ける。キーが提示版にないときは作らない。
pub fn choice_request(
    presentation: &DecisionPresentation,
    keys: &[String],
    edits: Option<String>,
    key: IdempotencyKey,
) -> Option<ExplainedAnswerRequest> {
    let keys: Vec<&str> = keys.iter().map(String::as_str).collect();
    if keys.is_empty() {
        return None;
    }
    ExplainedAnswerRequest::choose(presentation, &keys, edits, key)
}

/// 文章で答える要求。空の文章は作らない。
pub fn text_request(
    presentation: &DecisionPresentation,
    text: &str,
    key: IdempotencyKey,
) -> Option<ExplainedAnswerRequest> {
    let text = text.trim();
    (!text.is_empty()).then(|| ExplainedAnswerRequest::text(presentation, text.to_owned(), key))
}

/// 却下・見送りの要求。意味のある理由がなければ作らない（人の却下・見送りは理由が要る）。
pub fn dismiss_request(
    presentation: &DecisionPresentation,
    reason: DecisionReason,
    key: IdempotencyKey,
) -> Option<ExplainedAnswerRequest> {
    reason
        .is_meaningful()
        .then(|| ExplainedAnswerRequest::dismiss(presentation, reason, key))
}

#[cfg(test)]
mod tests {
    use super::*;
    use deck_api::{
        ApiError, AttentionAnswer, AttentionId, DecisionReasonCode, DecisionScope,
        DecisionSnapshot, PresentedOption, ProjectId, RedactionRecord, Timestamp,
    };

    fn presentation() -> DecisionPresentation {
        DecisionPresentation {
            presentation_id: "pr-1".into(),
            judgment_id: AttentionId("a".into()),
            project_id: ProjectId("p".into()),
            scope: DecisionScope::OrdinaryAnswerAttention,
            presented_at: Timestamp::from_unix_secs(0).unwrap(),
            snapshot: DecisionSnapshot {
                model_version: 1,
                ask: "どちらにする？".into(),
                // ライブの判断待ちとは並びを変えておく（提示版の順を描くことの確認）。
                options: vec![
                    PresentedOption {
                        key: "opt-1".into(),
                        label: "B案".into(),
                    },
                    PresentedOption {
                        key: "opt-0".into(),
                        label: "A案".into(),
                    },
                ],
                multi_select: false,
                recommended_key: Some("opt-0".into()),
                recommendation_basis: Some("A のほうが安全".into()),
                risk: Some("high".into()),
                reversibility: None,
                deadline: Some(Timestamp::from_unix_secs(1_000).unwrap()),
                premise: Some("前提".into()),
                missing: vec![],
            },
            materials: vec![deck_api::DecisionMaterial {
                material_id: "m1".into(),
                origin: "attention".into(),
                kind: "premise".into(),
                stable_id: "a".into(),
                version: None,
                version_absent_reason: Some("版を取れない".into()),
                fetched_at: None,
                status: "not_fetched".into(),
                excerpt: "抜粋".into(),
                excerpt_hash: String::new(),
            }],
            session_refs: vec![],
            redaction: RedactionRecord {
                ruleset_id: "r".into(),
                ruleset_version: 1,
                replacements: vec![],
                missing: vec![],
                truncated: vec![],
            },
            presentation_hash: "h".into(),
        }
    }

    fn conflict(message: &str) -> ClientError {
        ClientError::Api(ApiError {
            kind: ApiErrorKind::Conflict,
            message: message.into(),
            hint: None,
        })
    }

    #[test]
    fn the_view_is_drawn_from_the_presentation_in_its_order_with_its_recommendation() {
        let view = view_of(&presentation());
        let labels: Vec<_> = view.options.iter().map(|o| o.label.as_str()).collect();
        assert_eq!(labels, ["B案", "A案"]);
        assert!(!view.options[0].recommended && view.options[1].recommended);
        assert_eq!(view.risk.as_deref(), Some("high"));
        assert_eq!(view.presentation_id, "pr-1");
    }

    #[test]
    fn the_view_keeps_the_presented_deadline_and_the_origin_and_version_of_each_material() {
        let view = view_of(&presentation());
        assert_eq!(view.deadline.map(|t| t.unix_secs()), Some(1_000));
        let material = &view.materials[0];
        assert_eq!(material.origin, "attention");
        assert_eq!(material.version, "版なし：版を取れない");
    }

    #[test]
    fn the_request_carries_the_presented_id_and_maps_the_key_to_the_presented_index() {
        let request = choice_request(
            &presentation(),
            &["opt-0".into()],
            None,
            IdempotencyKey("k".into()),
        )
        .unwrap();
        assert_eq!(request.presentation_id, "pr-1");
        // 提示版の並びでの添字（opt-0 は 2 番目）。
        let AttentionAnswer::Choice(choice) = request.answer.answer else {
            panic!("choice")
        };
        assert_eq!(choice.indexes, vec![1]);
        assert!(
            choice_request(
                &presentation(),
                &["nope".into()],
                None,
                IdempotencyKey("k".into())
            )
            .is_none()
        );
        assert!(choice_request(&presentation(), &[], None, IdempotencyKey("k".into())).is_none());
    }

    #[test]
    fn dismissals_need_a_meaningful_reason_and_text_needs_content() {
        let key = || IdempotencyKey("k".into());
        let other = DecisionReason {
            code: DecisionReasonCode::Other,
            text: None,
        };
        assert!(dismiss_request(&presentation(), other, key()).is_none());
        let ok = DecisionReason {
            code: DecisionReasonCode::RiskTooHigh,
            text: None,
        };
        let request = dismiss_request(&presentation(), ok, key()).unwrap();
        assert_eq!(request.presentation_id, "pr-1");
        assert!(text_request(&presentation(), "  ", key()).is_none());
        assert!(text_request(&presentation(), "進めて", key()).is_some());
    }

    #[test]
    fn classification_keeps_not_enrolled_apart_from_failures_and_flags_stale_versions() {
        assert!(matches!(classify(Ok(presentation())), Presented::Strict(_)));
        assert_eq!(
            classify(Err(conflict("decision_not_enrolled: 対象ではない"))),
            Presented::Ordinary
        );
        // 対象外以外の失敗は従来の欄に落とさない。
        assert!(matches!(
            classify(Err(ClientError::Offline("x".into()))),
            Presented::Failed(_)
        ));
        assert!(matches!(
            classify(Err(conflict("もう閉じている"))),
            Presented::Failed(_)
        ));
        assert!(needs_re_presentation(&conflict(
            "decision_presentation_stale: 古い"
        )));
        assert!(needs_re_presentation(&conflict(
            "decision_presentation_required: 版なし"
        )));
        // 答えているあいだに対象外になった。取り直すと対象外と分かり、従来の欄が出る。
        assert!(needs_re_presentation(&conflict(
            "decision_not_enrolled: 対象ではない"
        )));
        assert!(!needs_re_presentation(&conflict("別の競合")));
    }
}
