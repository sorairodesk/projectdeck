//! 正式パック（#246）の対象の判断待ちを、提示版から描いて答えるときの、入力の持ち方と送る値。
//! ブラウザなしで試験できる。
//!
//! 対象の判断待ちでは、ライブの判断待ちの行（問い・選択肢・推奨・リスク）を表示に混ぜない。サービスが保存して
//! 返した提示版（[`DecisionPresentation`]）の選択肢・順序・推奨・リスク・材料だけを描き、その版の ID を
//! 答えに付けて送る。古い版・版 ID なしはサービスが断るので、提示し直して見せ直す。
//!
//! 書きかけの答えと直前のエラーの文は、回答の欄ではなく [`Drafts`] が判断待ちごとに持つ。提示を取り直すと
//! 欄は作り直されるが、書いた文は消えない。

use deck_api::{
    ApiErrorKind, AttentionId, AttentionItem, DECISION_NOT_ENROLLED,
    DECISION_PRESENTATION_REQUIRED, DECISION_PRESENTATION_STALE, DecisionPresentation,
    DecisionReason, DecisionReasonCode, ExplainedAnswerRequest, IdempotencyKey,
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

/// 「修正して承認」を出すか。従来の回答欄と同じ条件（サービスが `display.can_edit` を付けた、1つ選択の質問）
/// で、案は提示版のものを使う。戻し方がなく選んで進められない判断（[`crate::answer::refuses_choice`]）では、
/// サービスが断るので出さない。
pub fn offers_edit(item: &AttentionItem, view: &ExplainedView) -> bool {
    item.display.as_ref().is_some_and(|d| d.can_edit)
        && !view.options.is_empty()
        && !view.multi_select
        && !crate::answer::refuses_choice(item)
}

/// 選んだ案。提示を取り直して同じキーが別の案を指すようになったら選び直してもらうため、名前も持つ。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Picked {
    pub key: String,
    pub label: String,
}

impl Picked {
    pub fn of(option: &OptionRow) -> Self {
        Self {
            key: option.key.clone(),
            label: option.label.clone(),
        }
    }

    fn is(&self, option: &OptionRow) -> bool {
        self.key == option.key && self.label == option.label
    }
}

/// 判断待ち1件の、書きかけの答え・送信の状態・直前のエラーの文。
#[derive(Debug, Clone, PartialEq)]
pub struct Draft {
    /// 「この案で回答する」で送る案。
    pub selected: Vec<Picked>,
    /// 文章で答える欄。
    pub text: String,
    /// 「修正して承認」で直す案。選ぶか書くまでは `None`（推奨の案、なければ先頭を出す）。
    pub edit_pick: Option<Picked>,
    /// 「修正して承認」の、直してほしいこと。
    pub edits: String,
    pub reason_code: DecisionReasonCode,
    pub reason_text: String,
    /// 直前のエラーの文。次に送るまで残す。
    pub error: Option<String>,
    /// 送っている最中か。
    pub sending: bool,
    /// 最後に送った内容と鍵。同じ版への同じ内容の再送には、同じ鍵を使う（二重に答えない）。
    sent: Option<(String, IdempotencyKey)>,
}

impl Default for Draft {
    fn default() -> Self {
        Self {
            selected: Vec::new(),
            text: String::new(),
            edit_pick: None,
            edits: String::new(),
            reason_code: DecisionReasonCode::InsufficientEvidence,
            reason_text: String::new(),
            error: None,
            sending: false,
            sent: None,
        }
    }
}

impl Draft {
    /// 選んだ案のキー。今の提示版にない案（取り直して中身が変わった）は除く。
    pub fn selected_keys(&self, view: &ExplainedView) -> Vec<String> {
        self.selected
            .iter()
            .filter(|picked| view.options.iter().any(|option| picked.is(option)))
            .map(|picked| picked.key.clone())
            .collect()
    }

    /// 案を押した。もう一度押すと外す。1つ選択なら入れ替え、複数選択なら足す。
    pub fn toggle(&mut self, option: &OptionRow, view: &ExplainedView) {
        let on = self.selected.iter().any(|picked| picked.is(option));
        self.selected
            .retain(|picked| view.options.iter().any(|option| picked.is(option)));
        if on {
            self.selected.retain(|picked| !picked.is(option));
        } else if view.multi_select {
            self.selected.push(Picked::of(option));
        } else {
            self.selected = vec![Picked::of(option)];
        }
    }

    /// 「修正して承認」で直す案。選んだ案が今の提示版になければ `None`（選び直してもらう）。
    pub fn edit_target<'a>(&self, view: &'a ExplainedView) -> Option<&'a OptionRow> {
        match &self.edit_pick {
            Some(picked) => view.options.iter().find(|option| picked.is(option)),
            None => view
                .options
                .iter()
                .find(|option| option.recommended)
                .or(view.options.first()),
        }
    }

    /// 直してほしいことを書いた。書き始めたときに見えていた案に決める（取り直して推奨が変わっても、
    /// 書いた文が別の案に付かないように）。
    pub fn write_edits(&mut self, text: String, view: &ExplainedView) {
        if self.edit_pick.is_none() {
            self.edit_pick = self.edit_target(view).map(Picked::of);
        }
        self.edits = text;
    }

    /// 送る内容の鍵。直前と同じ版への同じ内容なら同じ鍵、違えば新しい鍵。
    pub fn key_for(
        &mut self,
        presentation_id: &str,
        content: &str,
        new_key: impl FnOnce() -> IdempotencyKey,
    ) -> IdempotencyKey {
        let content = format!("{presentation_id}:{content}");
        if let Some((_, key)) = self.sent.as_ref().filter(|(sent, _)| *sent == content) {
            return key.clone();
        }
        let key = new_key();
        self.sent = Some((content, key.clone()));
        key
    }
}

/// 判断待ちごとの書きかけの答え。回答の欄より長く持つ。
#[derive(Debug, Clone, Default)]
pub struct Drafts(Vec<(AttentionId, Draft)>);

impl Drafts {
    /// 書きかけを読む。なければ空のもの。
    pub fn read<T>(&self, id: &AttentionId, read: impl FnOnce(&Draft) -> T) -> T {
        match self.0.iter().find(|(other, _)| other == id).map(|(_, d)| d) {
            Some(draft) => read(draft),
            None => read(&Draft::default()),
        }
    }

    fn find(&mut self, id: &AttentionId) -> Option<&mut Draft> {
        self.0
            .iter_mut()
            .find(|(other, _)| other == id)
            .map(|(_, draft)| draft)
    }

    /// 書き換える。なければ空のものを作る。
    pub fn edit(&mut self, id: &AttentionId) -> &mut Draft {
        let at = self
            .0
            .iter()
            .position(|(other, _)| other == id)
            .unwrap_or_else(|| {
                self.0.push((id.clone(), Draft::default()));
                self.0.len() - 1
            });
        &mut self.0[at].1
    }

    /// 対象から外れて従来の回答欄に替わるときに、書いた文を引き渡す。書きかけがなければ `None`。
    /// 印が届き直すと従来の欄も作り直されるので、渡しても答え終えるまで（[`Self::forget`]）手放さない。
    /// 従来の欄は、書き足した文を [`Self::keep_text`] で書き戻す。
    pub fn hand_over(&mut self, id: &AttentionId) -> Option<String> {
        let draft = self.find(id)?;
        // 従来の欄に案や見送りの理由の欄までは移せないので、書いた文は全部文章の欄へまとめる。
        draft.text = [
            std::mem::take(&mut draft.text),
            std::mem::take(&mut draft.edits),
            std::mem::take(&mut draft.reason_text),
        ]
        .into_iter()
        .filter(|text| !text.trim().is_empty())
        .collect::<Vec<_>>()
        .join("\n\n");
        Some(draft.text.clone())
    }

    /// 引き渡したあとに、従来の欄で書き足した文。書きかけがなければ何もせず `false`。
    pub fn keep_text(&mut self, id: &AttentionId, text: String) -> bool {
        let Some(draft) = self.find(id) else {
            return false;
        };
        draft.text = text;
        true
    }

    /// 送った答えが届かなかった。書きかけがなければ（替わった欄から先に答え終えた）何もせず `false`。
    pub fn fail(&mut self, id: &AttentionId, message: String) -> bool {
        let Some(draft) = self.find(id) else {
            return false;
        };
        draft.sending = false;
        draft.error = Some(message);
        true
    }

    /// 送り直した。直前のエラーの文を消す。
    pub fn clear_error(&mut self, id: &AttentionId) -> bool {
        self.find(id).is_some_and(|d| d.error.take().is_some())
    }

    /// 答え終えた。書きかけを捨てる。
    pub fn forget(&mut self, id: &AttentionId) -> bool {
        let before = self.0.len();
        self.0.retain(|(other, _)| other != id);
        self.0.len() < before
    }
}

/// 案を選び、直してほしいことを添えて答える要求（修正して承認）。空の文では作らない（通常の承認に
/// 変えない）。
pub fn edited_request(
    presentation: &DecisionPresentation,
    option_key: &str,
    edits: &str,
    key: IdempotencyKey,
) -> Option<ExplainedAnswerRequest> {
    let edits = edits.trim();
    if edits.is_empty() {
        return None;
    }
    choice_request(
        presentation,
        &[option_key.to_owned()],
        Some(edits.to_owned()),
        key,
    )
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
        ApiError, AttentionAnswer, AttentionDisplay, AttentionKind, AttentionStatus,
        DecisionReasonCode, DecisionScope, DecisionSnapshot, PresentedOption, ProjectId,
        RedactionRecord, TimeoutDefault, Timestamp,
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
            approval_kind: None,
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

    /// 直せる判断待ち。`explained` は正式パックの印。
    fn editable(can_edit: bool, explained: Option<bool>) -> AttentionItem {
        AttentionItem {
            id: AttentionId("a".into()),
            kind: AttentionKind::Question,
            status: AttentionStatus::Open,
            ask: "今の問い".into(),
            options: vec!["A案".into(), "B案".into()],
            multi_select: false,
            recommended: Some(0),
            work: None,
            session: None,
            permission: None,
            answer: None,
            created_at: Timestamp::from_unix_secs(0).unwrap(),
            resolved_at: None,
            deadline: None,
            on_timeout: TimeoutDefault::Hold,
            premise: None,
            replaces: None,
            resolution: None,
            risk: None,
            high_impact: None,
            touches_main: None,
            by_policy: None,
            reversal: None,
            display: Some(AttentionDisplay {
                kind_label: "質問".into(),
                title: "今の問い".into(),
                recommendation: None,
                permission_input: None,
                answer_summary: None,
                can_remember: false,
                one_tap: true,
                can_edit,
                impact: None,
                missing: Vec::new(),
                explained,
            }),
            suggestion: None,
        }
    }

    #[test]
    fn approving_with_edits_is_offered_like_the_ordinary_panel() {
        let view = view_of(&presentation());
        assert!(offers_edit(&editable(true, Some(true)), &view));
        // サービスが「直せる」と言わない質問、`display` のない前の版の応答では出さない。
        assert!(!offers_edit(&editable(false, Some(true)), &view));
        let mut old = editable(true, None);
        old.display = None;
        assert!(!offers_edit(&old, &view));
        // 案がない・複数選択のときも、従来の欄と同じく出さない。
        let mut none = view.clone();
        none.options.clear();
        assert!(!offers_edit(&editable(true, Some(true)), &none));
        let mut many = view.clone();
        many.multi_select = true;
        assert!(!offers_edit(&editable(true, Some(true)), &many));
        // 戻せないのに戻し方がない判断は、選んで進められない。
        let mut stuck = editable(true, Some(true));
        stuck.risk = Some(deck_api::RiskTier::Irreversible);
        assert!(!offers_edit(&stuck, &view));
    }

    #[test]
    fn an_approval_with_edits_carries_the_presented_version_the_option_and_the_edits() {
        let key = || IdempotencyKey("k".into());
        let request = edited_request(&presentation(), "opt-0", " 題を短く ", key()).unwrap();
        assert_eq!(request.presentation_id, "pr-1");
        let AttentionAnswer::Choice(choice) = request.answer.answer else {
            panic!("choice")
        };
        assert_eq!(choice.indexes, vec![1]);
        assert_eq!(choice.edits.as_deref(), Some("題を短く"));
        // 直してほしいことがなければ送らない（通常の承認に変えない）。
        assert!(edited_request(&presentation(), "opt-0", "  ", key()).is_none());
        assert!(edited_request(&presentation(), "nope", "題を短く", key()).is_none());
    }

    #[test]
    fn a_new_presentation_keeps_the_written_text_and_the_last_error() {
        let id = AttentionId("a".into());
        let mut drafts = Drafts::default();
        let first = view_of(&presentation());
        {
            let d = drafts.edit(&id);
            d.text = "書きかけ".into();
            d.reason_text = "理由".into();
            d.write_edits("題を短く".into(), &first);
            d.toggle(&first.options[0], &first);
            d.error = Some("提示が更新されました".into());
        }
        // 取り直した版でも、書いた文・選んだ案・エラーの文はそのまま。
        let mut again = presentation();
        again.presentation_id = "pr-2".into();
        let second = view_of(&again);
        drafts.read(&id, |d| {
            assert_eq!(d.text, "書きかけ");
            assert_eq!(d.reason_text, "理由");
            assert_eq!(d.edits, "題を短く");
            assert_eq!(d.error.as_deref(), Some("提示が更新されました"));
            assert_eq!(d.selected_keys(&second), ["opt-1"]);
            assert_eq!(d.edit_target(&second).unwrap().key, "opt-0");
        });
        // ほかの判断待ちには混ざらない。答え終えたら捨てる。
        drafts.read(&AttentionId("b".into()), |d| {
            assert_eq!(*d, Draft::default());
        });
        drafts.forget(&id);
        drafts.read(&id, |d| assert_eq!(*d, Draft::default()));
    }

    #[test]
    fn leaving_the_scope_hands_everything_written_to_the_ordinary_panel_until_it_is_answered() {
        let id = AttentionId("a".into());
        let mut drafts = Drafts::default();
        assert_eq!(drafts.hand_over(&id), None);
        assert!(!drafts.keep_text(&id, "x".into()));
        let view = view_of(&presentation());
        {
            let d = drafts.edit(&id);
            d.text = "書きかけ".into();
            d.write_edits("題を短く".into(), &view);
            d.reason_text = "費用が合わない".into();
            d.error = Some("提示が更新されました".into());
        }
        let handed = "書きかけ\n\n題を短く\n\n費用が合わない";
        assert_eq!(drafts.hand_over(&id).as_deref(), Some(handed));
        // 印が届き直して従来の欄が作り直されても、同じ文とエラーが残る。書き足した文も残る。
        assert_eq!(drafts.hand_over(&id).as_deref(), Some(handed));
        let error = |drafts: &Drafts| drafts.read(&id, |d| d.error.clone());
        assert_eq!(error(&drafts).as_deref(), Some("提示が更新されました"));
        assert!(drafts.keep_text(&id, "書き足した".into()));
        assert!(drafts.clear_error(&id));
        assert_eq!(drafts.hand_over(&id).as_deref(), Some("書き足した"));
        assert_eq!(error(&drafts), None);
        // 答え終えたら残らない。
        assert!(drafts.forget(&id));
        assert_eq!(drafts.hand_over(&id), None);
        // 案を選んで送っている間に外れても引き継ぐ（あとから分かった失敗を、従来の欄が出せるように）。
        {
            let d = drafts.edit(&id);
            d.toggle(&view.options[0], &view);
            d.sending = true;
        }
        assert_eq!(drafts.hand_over(&id).as_deref(), Some(""));
        assert!(drafts.fail(&id, "届きませんでした".into()));
        assert_eq!(error(&drafts).as_deref(), Some("届きませんでした"));
        assert!(!drafts.read(&id, |d| d.sending));
        // 替わった欄から答え終えたあとに前の失敗が届いても、書きかけを作り直さない。
        assert!(drafts.forget(&id));
        assert!(!drafts.fail(&id, "届きませんでした".into()));
        assert_eq!(drafts.hand_over(&id), None);
    }

    #[test]
    fn a_choice_whose_option_changed_must_be_picked_again() {
        let first = view_of(&presentation());
        let mut draft = Draft::default();
        draft.toggle(&first.options[1], &first);
        draft.write_edits("題を短く".into(), &first);
        // 同じキーが別の案を指すようになった版では、選んだことにしない（書いた文は残す）。
        let mut changed = presentation();
        changed.snapshot.options[1].label = "C案".into();
        let second = view_of(&changed);
        assert!(draft.selected_keys(&second).is_empty());
        assert_eq!(draft.edit_target(&second), None);
        assert_eq!(draft.edits, "題を短く");
        // 推奨だけが変わったときは、書いたときの案のまま。
        let mut moved = presentation();
        moved.snapshot.recommended_key = Some("opt-1".into());
        assert_eq!(draft.edit_target(&view_of(&moved)).unwrap().key, "opt-0");
        // まだ何も書いていなければ、新しい推奨に合わせる。
        let fresh = Draft::default();
        assert_eq!(fresh.edit_target(&view_of(&moved)).unwrap().key, "opt-1");
    }

    #[test]
    fn toggling_replaces_a_single_choice_and_adds_to_a_multiple_one() {
        let mut view = view_of(&presentation());
        let (b, a) = (view.options[0].clone(), view.options[1].clone());
        let mut draft = Draft::default();
        draft.toggle(&b, &view);
        draft.toggle(&a, &view);
        assert_eq!(draft.selected_keys(&view), ["opt-0"]);
        draft.toggle(&a, &view);
        assert!(draft.selected_keys(&view).is_empty());
        view.multi_select = true;
        draft.toggle(&b, &view);
        draft.toggle(&a, &view);
        assert_eq!(draft.selected_keys(&view), ["opt-1", "opt-0"]);
    }

    #[test]
    fn a_resend_reuses_its_key_only_for_the_same_content_and_version() {
        let mut count = 0;
        let mut new_key = || {
            count += 1;
            IdempotencyKey(format!("k{count}"))
        };
        let mut draft = Draft::default();
        let first = draft.key_for("pr-1", "text:はい", &mut new_key);
        assert_eq!(draft.key_for("pr-1", "text:はい", &mut new_key), first);
        let other = draft.key_for("pr-1", "text:いいえ", &mut new_key);
        assert_ne!(other, first);
        assert_ne!(draft.key_for("pr-2", "text:いいえ", &mut new_key), other);
    }
}
