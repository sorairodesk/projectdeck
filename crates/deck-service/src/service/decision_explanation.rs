//! 判断の説明パック（#246、設計書 v2.9）の、サービス側の入口。
//!
//! - 設定：区分の有効化は許可リスト（初版は `ordinary_answer_attention` だけ）とビルド機能を確かめる。
//! - 提示：登録済みの判断待ちから、伏字済みの提示版を組み立てて deck-store に保存する。
//! - 確定：`explained_answer` が、提示版・選択・理由を現在の判断と照合し、閉鎖・パック・応答キーを
//!   deck-store の1つのトランザクション（[`deck_store::DeckStore::write_with_records`]）で確定する。
//!   `deciding`（共有メモリの帰属印）と `once()`（コールバックが子プロセス操作を先行できる）は使わない。
//! - 閉鎖のタグ：厳格範囲の Open を閉じる出来事（期限・置換・夜間）に、サーバー側の発行元として原因を付ける。
//! - 読み出し：パックの照合は deck-store、ここは権限の確認と現在の伏字方針の投影だけ。

use std::collections::HashMap;

use deck_api::*;
use deck_store::{
    AttentionClosureTag, AttentionEnrollment, ClosureCause, DecisionEnrollment, DecisionPackCommit,
    DecisionScopeUpdate, ENROLLMENT_BUILD, EnrollmentIssuer, PackLookup, StoreError, StoreWrite,
};

use super::decision_packs::DecidedBy;
use super::{Inner, Service, api_error, conflict, invalid, lock, merge_queue, not_found};
use crate::redact;

/// 許可リスト外・未対応ビルドの有効化を断る印（HTTP では 422）。
pub const SCOPE_NOT_SUPPORTED: &str = "decision_scope_not_supported";
/// 厳格な登録済みの判断待ちが、専用の回答経路に入ろうとした印（HTTP では 409）。
pub const SCOPE_ROUTE_CONFLICT: &str = "decision_scope_route_conflict";
/// 提示版IDのない（旧クライアントの）回答を断る印（HTTP では 409）。
pub const PRESENTATION_REQUIRED: &str = deck_api::DECISION_PRESENTATION_REQUIRED;

/// 伏字のルールセット（`redact.rs`）の名前と版。ルールを変えるときは版を上げる。
const RULESET_ID: &str = "deck-redact";
const RULESET_VERSION: u32 = 1;

/// 422 で返すべき失敗か。
pub fn is_unprocessable(error: &ApiError) -> bool {
    error.kind == ApiErrorKind::Invalid && error.message.starts_with(SCOPE_NOT_SUPPORTED)
}

fn unsupported(message: impl std::fmt::Display) -> ApiError {
    api_error(
        ApiErrorKind::Invalid,
        format!("{SCOPE_NOT_SUPPORTED}: {message}"),
    )
}

/// 正式パックの対象でない判断待ちへの、提示・正式回答を断る 409。画面は印を見て従来の回答欄を出す。
fn not_enrolled() -> ApiError {
    conflict(format!(
        "{DECISION_NOT_ENROLLED}: この判断待ちは正式パックの対象ではない"
    ))
}

/// 新規 Open の登録の依頼（`dot_ask` が渡す）。
pub(crate) struct EnrollRequest {
    pub id: AttentionId,
    pub project: ProjectId,
}

fn setting(row: &deck_store::DecisionScopeRow) -> DecisionScopeSetting {
    DecisionScopeSetting {
        project: row.project.clone(),
        scope: row.scope,
        enabled: row.enabled,
        revision: row.revision,
        generation: row.generation,
        state: match (row.enabled, ENROLLMENT_BUILD) {
            (true, true) => DecisionScopeState::Enabled,
            (true, false) => DecisionScopeState::BuildUnavailable,
            (false, _) => DecisionScopeState::NotEnabled,
        },
    }
}

fn operation_of(answer: &AttentionAnswer) -> Option<&'static str> {
    match answer {
        AttentionAnswer::Choice(choice) => Some(
            if choice
                .edits
                .as_deref()
                .is_some_and(|e| !e.trim().is_empty())
            {
                "approve_with_edits"
            } else {
                "approve"
            },
        ),
        AttentionAnswer::Text(_) => Some("text"),
        AttentionAnswer::Dismiss(_) => Some("dismiss"),
        AttentionAnswer::Allow(_) | AttentionAnswer::Deny(_) => None,
    }
}

impl Service {
    // ---- 設定 ----

    /// 企画の区分の設定。まだ設定のない区分も、OFF として並べる。
    pub fn decision_scopes(&self, project: &ProjectId) -> Result<DecisionScopeList, ApiError> {
        let inner = lock(&self.inner);
        self.check_project(&inner, project)?;
        let rows = inner.store.decision_scopes(project)?;
        let mut items: Vec<DecisionScopeSetting> = rows.iter().map(setting).collect();
        let scope = DecisionScope::OrdinaryAnswerAttention;
        if !items.iter().any(|s| s.scope == scope) {
            items.push(DecisionScopeSetting {
                project: project.clone(),
                scope,
                enabled: false,
                revision: 0,
                generation: 0,
                state: DecisionScopeState::NotEnabled,
            });
        }
        Ok(DecisionScopeList { items })
    }

    /// 区分を有効化・無効化する。許可リスト外・未知の区分が1つでもあれば、変更全体を断る。
    pub fn set_decision_scopes(
        &self,
        project: &ProjectId,
        request: SetDecisionScopeRequest,
    ) -> Result<DecisionScopeList, ApiError> {
        if request.changes.is_empty() {
            return Err(invalid("changes が空"));
        }
        let mut updates = Vec::new();
        for change in &request.changes {
            let Some(scope) = DecisionScope::parse(&change.scope) else {
                return Err(unsupported(format!(
                    "区分 {:?} は初版で有効化できない（許可は {} だけ）",
                    change.scope, SCOPE_ORDINARY_ANSWER
                )));
            };
            if change.enabled && !ENROLLMENT_BUILD {
                return Err(unsupported(
                    "このビルドは判断の説明パックの有効化に対応していない",
                ));
            }
            updates.push(DecisionScopeUpdate {
                scope,
                enabled: change.enabled,
                expected_revision: change.expected_revision,
            });
        }
        {
            let mut inner = lock(&self.inner);
            self.check_project(&inner, project)?;
            let now = self.clock.now();
            // 変わった区分があれば、ストアが同じ取引で企画の出来事を1件記録して版を進めている。開いている
            // 画面には Gap を流して状態を取り直させる（印が変わるため）。購読者は SSE の窓口と ntfy の
            // 見張りだけで、Gap は SSE の窓口が id なしで送り、ntfy は読み飛ばす。
            //
            // Gap は必ず企画の更新より先に流す。逆にすると、企画の更新だけを受けて切れた画面の版が変更の版に
            // 追いつき、再購読（[`Service::subscribe`]）でも Gap が返らず、古い印が残る。
            if let Some(rev) = inner.store.set_decision_scopes(project, &updates, now)? {
                let gap = EventEnvelope {
                    rev,
                    at: now,
                    event: DeckEvent::Gap(Gap {
                        since: Rev((rev.0 - 1).max(0)),
                        reason: "判断の説明パックの区分が変わったので、状態を取り直してください"
                            .into(),
                    }),
                };
                let _ = self.live.send(std::sync::Arc::new(gap));
                if let Err(error) = self.publish(&inner, rev, 1) {
                    eprintln!("deck-service: 区分の変更の配信に失敗した（保存済み）: {error}");
                }
            }
        }
        self.decision_scopes(project)
    }

    fn check_project(&self, inner: &Inner, project: &ProjectId) -> Result<(), ApiError> {
        if inner
            .store
            .state()?
            .projects
            .iter()
            .any(|p| &p.id == project)
        {
            Ok(())
        } else {
            Err(not_found(format!("企画 {}", project.0)))
        }
    }

    /// 厳格範囲の登録（今 ON・同じ世代・対応ビルド）。範囲外なら `None`。
    pub(crate) fn strict_enrollment(
        &self,
        inner: &Inner,
        id: &AttentionId,
    ) -> Result<Option<DecisionEnrollment>, ApiError> {
        Ok(inner
            .store
            .decision_enrollment(id)?
            .filter(|enrollment| enrollment.strict))
    }

    /// 従来の回答の入口（`answer_attention`）で、厳格範囲の Open を検査する。認可の後、`deciding` を入れる
    /// 前に呼ぶ。専用経路に入るものは 409、通常の回答経路でも提示版のない回答は断る。
    pub(super) fn guard_strict_route(&self, id: &AttentionId) -> Result<(), ApiError> {
        let inner = lock(&self.inner);
        let Some(_) = self.strict_enrollment(&inner, id)? else {
            return Ok(());
        };
        let item = inner.store.attention(id)?;
        if item.status != AttentionStatus::Open {
            // 閉じたものの再送などは、従来の応答（もう閉じている）に任せる。
            return Ok(());
        }
        if merge_queue::is_promote(id)
            || super::is_dot_write(id)
            || item.kind == AttentionKind::Permission
        {
            return Err(conflict(format!(
                "{SCOPE_ROUTE_CONFLICT}: 登録済みの判断待ちが専用の回答経路に入ろうとした。再表示して通常の経路で答える"
            )));
        }
        Err(conflict(format!(
            "{PRESENTATION_REQUIRED}: この判断待ちは正式パックの対象。提示版（presentation）を見せて explained-answer で答える（対応クライアントで再確認）"
        )))
    }

    // ---- 提示 ----

    /// 判断待ちの提示版（伏字済み）を保存して返す。同じ内容なら同じ版、内容が変われば別の版。
    pub fn decision_presentation(
        &self,
        id: &AttentionId,
    ) -> Result<DecisionPresentation, ApiError> {
        let mut inner = lock(&self.inner);
        let state = inner.store.state()?;
        let hidden = self.hidden_ids(&state);
        let item = inner.store.attention(id)?;
        if item.session.as_ref().is_some_and(|s| hidden.contains(s)) {
            return Err(not_found(format!("判断待ち {id}")));
        }
        let Some(enrollment) = self.strict_enrollment(&inner, id)? else {
            return Err(not_enrolled());
        };
        if item.status != AttentionStatus::Open {
            return Err(conflict("この判断待ちはもう閉じている"));
        }
        let draft = build_presentation(&item, &enrollment);
        let now = self.clock.now();
        Ok(inner.store.save_presentation(draft, now)?)
    }

    // ---- 確定 ----

    /// 正式パックの対象の判断待ちに、提示版つきで答える。対象外なら [`DECISION_NOT_ENROLLED`] の 409 で断り、
    /// 従来の回答としては確定しない（提示版の照合・理由・伏字を通らずに閉じてしまうため）。対象外になる前に
    /// 確定した答えの再送だけは、保存済みの同じ応答を返す。
    pub fn explained_answer(
        &self,
        id: &AttentionId,
        request: ExplainedAnswerRequest,
        principal: Option<String>,
    ) -> Result<AttentionItem, ApiError> {
        let ExplainedAnswerRequest {
            answer: original,
            presentation_id,
            reason,
        } = request;
        // 理由・答えの本文（修正指示・自由記述・却下の理由）は、冪等記録の指紋にもパックにも入る前に伏字・
        // trim する（原文はどこにも保存しない）。同じ原文の再送は同じ伏字になるので、再送の照合は変わらない。
        // 確定イベントが決める本文は、この伏字済みの版だけ。
        let masked_reason = reason.clone().map(redact_reason);
        let mut masked_plain = original.clone();
        masked_plain.answer = redact_answer(masked_plain.answer);
        let print = Self::explained_print(
            id,
            &masked_plain,
            &presentation_id,
            &masked_reason,
            &principal,
        );
        let reason = masked_reason;
        let plain = masked_plain;
        let _runtime = lock(&self.runtime);
        // 再送の照合は現行の設定に依らない。区分を OFF にしたあとでも、同じ鍵・同じ要求・同じ主体なら、
        // 副作用なしで同じ応答を返す。
        let replayed =
            Self::replay::<AttentionItem>(&lock(&self.inner), &plain.idempotency_key, &print)?;
        if let Some(mut item) = replayed {
            crate::attention::decorate(&mut item);
            self.mark_explained(std::slice::from_mut(&mut item))?;
            return Ok(item);
        }
        let item = {
            let mut inner = lock(&self.inner);
            let mut item = inner.store.attention(id)?;
            // 対象かどうかは、確定まで持ち続けるこのロックの中で読む（読んだあとに OFF になる隙間を作らない）。
            let Some(enrollment) = self.strict_enrollment(&inner, id)? else {
                return Err(not_enrolled());
            };
            if item.status != AttentionStatus::Open {
                return Err(conflict("この判断待ちはもう閉じている"));
            }
            if merge_queue::is_promote(id)
                || super::is_dot_write(id)
                || item.kind == AttentionKind::Permission
            {
                return Err(conflict(format!(
                    "{SCOPE_ROUTE_CONFLICT}: 専用の回答経路に入る判断待ちは正式パックにできない"
                )));
            }
            let Some(operation) = operation_of(&plain.answer) else {
                return Err(invalid("通常の判断待ちには allow・deny で答えられない"));
            };
            // 検査は、伏字と trim の前の原文の答えで行う（空白だけ・長すぎる修正指示を、伏字のあとの
            // 形で通常の承認に変えない）。冪等の再送の照合は上で済んでいる。
            super::check_answer(&item, &original.answer)?;
            // 理由は人の却下・見送りに必須（伏字は上で済んでいる）。
            let answer = match plain.answer.clone() {
                AttentionAnswer::Dismiss(_) => {
                    let Some(reason) = reason.as_ref().filter(|r| r.is_meaningful()) else {
                        return Err(invalid(
                            "却下・見送りには理由が要る（reason に、根拠不足・リスク過大・優先度不足・\
                             理由は非開示のどれか、または「その他」と短い説明を付けて出し直す）",
                        ));
                    };
                    AttentionAnswer::Dismiss(DismissAnswer {
                        reason: Some(reason.summary()),
                    })
                }
                other => other,
            };
            let now = self.clock.now();
            item.status = match answer {
                AttentionAnswer::Dismiss(_) => AttentionStatus::Dismissed,
                _ => AttentionStatus::Answered,
            };
            item.answer = Some(answer.clone());
            item.resolved_at = Some(now);
            item.resolution = None;
            let event = DeckEvent::AttentionResolved(AttentionResolved {
                id: id.clone(),
                status: item.status,
                answer: Some(answer),
                resolved_at: now,
                resolution: None,
            });
            let batch = super::batch(&inner, now, vec![event])?;
            let count = batch.len();
            let index = batch
                .iter()
                .position(|e| matches!(e, DeckEvent::AttentionResolved(_)))
                .ok_or_else(|| super::internal("閉鎖の出来事がバッチにない"))?;
            let cause = if operation == "dismiss" {
                ClosureCause::UserDismiss
            } else {
                ClosureCause::UserAnswer
            };
            let revision = inner
                .store
                .decision_scopes(&enrollment.project)?
                .into_iter()
                .find(|row| row.scope == enrollment.scope)
                .map_or(0, |row| row.revision);
            let key = plain.idempotency_key.clone();
            // 冪等記録には、画面に返すのと同じ伏字をかけた写しを残す（問い・選択肢・前提・戻し方の原文を
            // 再送用に複製しない）。確定・配信・dot への知らせに使う `item` は変えない。再送では
            // `decorate` と印をもう一度掛けるが、伏字は掛け直しても変わらない。
            let mut redacted_item = item.clone();
            crate::redact::redact_attention(&mut redacted_item);
            let stored = Self::remembered(print, &redacted_item).map_err(super::internal)?;
            let commit = DecisionPackCommit {
                judgment_id: id.clone(),
                pack_id: format!("pk-{}", &deck_store::sha256_hex(id.0.as_bytes())[..16]),
                presentation_id,
                expected_scope_revision: revision,
                project: enrollment.project.clone(),
                scope: enrollment.scope,
                principal_ref: principal,
                operation: operation.to_string(),
                // 修正指示・自由記述は伏字をかけて保存する（再現で同じ内容が戻る）。
                edits: match &plain.answer {
                    AttentionAnswer::Choice(c) if operation == "approve_with_edits" => {
                        c.edits.clone()
                    }
                    _ => None,
                },
                answer_text: match &plain.answer {
                    AttentionAnswer::Text(t) if !t.text.trim().is_empty() => Some(t.text.clone()),
                    _ => None,
                },
                reason,
                response_key: key.clone(),
            };
            let write = StoreWrite {
                events: batch,
                response: Some(deck_store::IdempotentResponse {
                    key,
                    response: stored,
                }),
                attention_closures: vec![AttentionClosureTag {
                    event_index: index,
                    judgment_id: id.clone(),
                    cause,
                }],
                ..StoreWrite::default()
            };
            // ここまで、共有メモリ・runtime・待機者・外部には何も触れていない。
            let rev = inner
                .store
                .write_with_records(now, write, &[], Some(commit))
                .map_err(|error| match error {
                    StoreError::Conflict(message) => conflict(message),
                    other => other.into(),
                })?;
            // コミット後。publish の失敗は保存済みの結果を返す（再送で再発行しない）。
            if let Err(error) = self.publish(&inner, rev, count) {
                eprintln!("deck-service: 確定後の配信に失敗した（保存済み）: {error}");
            }
            item
        };
        // 頼んだ dot の永続の順番待ちが受け付けたときだけ、配信済みの印を付ける（受付と印は同じ
        // トランザクション）。宛先不在などで受け付けられなければ未配信のまま残り、定期整理が再試行する。
        self.accept_dot_answer(id, &item);
        let mut item = item;
        crate::attention::decorate(&mut item);
        self.mark_explained(std::slice::from_mut(&mut item))?;
        Ok(item)
    }

    /// 正式回答の要求指紋。伏字済みの答え・理由で作る（再送の照合は現行の設定に依らない）。
    fn explained_print(
        id: &AttentionId,
        plain: &AnswerRequest,
        presentation_id: &str,
        reason: &Option<DecisionReason>,
        principal: &Option<String>,
    ) -> String {
        Self::fingerprint(
            AttentionRoute::AnswerAttention,
            &id.0,
            &(plain, presentation_id, reason, principal),
        )
    }

    /// 配信先のない答え（知らせが要らないもの）を配信済みにする。記録できたら true。
    pub(super) fn mark_delivered(&self, id: &AttentionId) -> bool {
        let mut inner = lock(&self.inner);
        match inner.store.mark_answer_delivered(id, self.clock.now()) {
            Ok(()) => true,
            Err(error) => {
                eprintln!("deck-service: 答えの配信済みを記録できない {id}: {error}");
                false
            }
        }
    }

    /// 確定と同じトランザクションで「未配信」と記録した答えの知らせを、頼んだ dot へ再送する。定期整理
    /// （起動後の最初の回を含む）から呼ぶ。受け付けさせられなかった
    /// もの（宛先が保存先にいない・保存の失敗）は未配信のまま残し、次の回でやり直す。
    pub(crate) fn resend_pending_answers(&self) {
        let pending = match lock(&self.inner).store.pending_answer_deliveries() {
            Ok(pending) => pending,
            Err(error) => {
                eprintln!("deck-service: 未配信の答えを読めない: {error}");
                return;
            }
        };
        for id in pending {
            let item = match lock(&self.inner).store.attention(&id) {
                Ok(item) => item,
                Err(error) => {
                    eprintln!("deck-service: 未配信の答え {id} を読めない: {error}");
                    continue;
                }
            };
            // dot の質問でないもの（届け先がない）は、配信済みとして閉じる。dot の質問は、頼んだ dot が
            // 戻っているときだけ送る（戻っていなければ知らせを置く先がないので、次の回に回す）。
            // 宛先の永続の順番待ちが受け付けたときだけ印を付ける（受け付けられなければ次の回に回す）。
            self.accept_dot_answer(&id, &item);
        }
    }

    // ---- 画面に返す判断待ちの「正式対象」の印 ----

    /// 画面に返す判断待ち（`attention::decorate` のあと）に、正式パックの対象の印（`display.explained`）を付ける。
    /// 登録の照会はまとめて1回。有効化に対応しないビルド（既定）では、照会せず何も付けない。
    /// `inner` のロックを持っているときに使う。
    pub(crate) fn mark_explained_in(
        &self,
        inner: &Inner,
        items: &mut [AttentionItem],
    ) -> Result<(), StoreError> {
        if !ENROLLMENT_BUILD {
            return Ok(());
        }
        let ids: Vec<AttentionId> = items
            .iter()
            .filter(|item| item.display.is_some())
            .map(|item| item.id.clone())
            .collect();
        if ids.is_empty() {
            return Ok(());
        }
        let explained = inner.store.decision_explained(&ids)?;
        for item in items {
            if let Some(display) = item.display.as_mut() {
                display.explained = explained.contains(&item.id).then_some(true);
            }
        }
        Ok(())
    }

    /// [`Service::mark_explained_in`] を、ロックを持たずに呼ぶ版。有効化に対応しないビルド（既定）では
    /// 付ける印がないので、共有のロックも取らずに戻る（新しい判断待ちを画面へ送るたびに待たせない）。
    pub(crate) fn mark_explained(&self, items: &mut [AttentionItem]) -> Result<(), StoreError> {
        if !ENROLLMENT_BUILD {
            return Ok(());
        }
        self.mark_explained_in(&lock(&self.inner), items)
    }

    // ---- 厳格範囲の閉鎖のタグと登録 ----

    /// 最終バッチから、書込みを組み立てる。厳格範囲の Open を閉じる出来事に、サーバー側の発行元として
    /// 原因を付ける（期限・置換・夜間。`closing` に判断の ID があれば、その閉鎖にはその原因）。`enroll` があれば、新規 Open の登録を添える。人の回答は
    /// [`Service::explained_answer`] が自分で付けるので、ここでは付けない（付かなければ store が断る）。
    pub(crate) fn decision_write(
        &self,
        inner: &Inner,
        events: Vec<DeckEvent>,
        enroll: Option<&EnrollRequest>,
        response: Option<deck_store::IdempotentResponse>,
        closing: &HashMap<AttentionId, ClosureCause>,
    ) -> Result<StoreWrite, StoreError> {
        let mut closures = Vec::new();
        for (index, event) in events.iter().enumerate() {
            let DeckEvent::AttentionResolved(resolved) = event else {
                continue;
            };
            let strict = inner
                .store
                .decision_enrollment(&resolved.id)?
                .is_some_and(|e| e.strict);
            if !strict {
                continue;
            }
            let cause = match (closing.get(&resolved.id), resolved.resolution) {
                // 呼ぶ側が原因を決めた閉鎖（整合性の監査の修復、前提の印での失効）は、出来事の形や
                // 答えの文から推さない。
                (Some(cause), _) => Some(*cause),
                (None, Some(AttentionResolution::Expired)) => Some(ClosureCause::JudgmentTimeout),
                (None, Some(AttentionResolution::Superseded)) => Some(ClosureCause::Superseded),
                (None, None) => (lock(&self.decision_packs).deciding_by(&resolved.id)
                    == Some(DecidedBy::Overnight))
                .then_some(ClosureCause::Overnight),
            };
            if let Some(cause) = cause {
                closures.push(AttentionClosureTag {
                    event_index: index,
                    judgment_id: resolved.id.clone(),
                    cause,
                });
            }
        }
        let mut enrollments = Vec::new();
        if let Some(request) = enroll
            && let Some(index) = events.iter().position(
                |e| matches!(e, DeckEvent::AttentionOpened(item) if item.id == request.id),
            )
            && let Some(row) = inner
                .store
                .decision_scopes(&request.project)?
                .into_iter()
                .find(|row| row.scope == DecisionScope::OrdinaryAnswerAttention)
            && row.enabled
            && ENROLLMENT_BUILD
        {
            enrollments.push(AttentionEnrollment {
                event_index: index,
                judgment_id: request.id.clone(),
                issuer: EnrollmentIssuer::DotAsk,
                project: request.project.clone(),
                scope: row.scope,
                generation: row.generation,
            });
        }
        Ok(StoreWrite {
            events,
            response,
            attention_closures: closures,
            attention_enrollments: enrollments,
            ..StoreWrite::default()
        })
    }

    // ---- 読み出し ----

    /// 判断の説明（照合済みのパック、または旧控えの区分）。権限外・出さないセッションの判断待ちは
    /// 「ない」と同じ応答にする。
    pub fn decision_explanation(&self, id: &AttentionId) -> Result<DecisionExplanation, ApiError> {
        let inner = lock(&self.inner);
        let state = inner.store.state()?;
        let hidden = self.hidden_ids(&state);
        let item = inner.store.attention(id)?;
        if item.session.as_ref().is_some_and(|s| hidden.contains(s)) {
            return Err(not_found(format!("判断待ち {id}")));
        }
        let mut explanation = DecisionExplanation {
            judgment_id: id.clone(),
            class: DecisionRecordClass::NoRecord,
            pack: None,
            unreproducible: false,
            closure_cause: inner
                .store
                .decision_closure_cause_of(id)?
                .map(|cause| cause.as_str().to_string()),
            notes: Vec::new(),
        };
        match inner.store.decision_pack(id)? {
            PackLookup::Verified(pack) => {
                explanation.class = DecisionRecordClass::FormalPack;
                explanation.pack = Some(project_pack(*pack, &mut explanation.notes));
            }
            PackLookup::Unreproducible(reason) => {
                // 本文は返さず、再現不能として隔離する。現在の資料で補わない。
                explanation.class = DecisionRecordClass::FormalPack;
                explanation.unreproducible = true;
                explanation.notes.push(format!("再現不能: {reason}"));
            }
            PackLookup::Missing => {
                if lock(&self.decision_packs).has_receipt(id) {
                    explanation.class = DecisionRecordClass::LegacyReceipt;
                    explanation
                        .notes
                        .push("旧控え: 提示版・承認版の一致は未確認".into());
                    explanation
                        .notes
                        .push("当時の提示内容の整合性は未検証".into());
                } else if item.status != AttentionStatus::Open
                    && (item.is_by_policy()
                        || item.resolution == Some(AttentionResolution::Superseded))
                {
                    // 初版で③になるのは、既存フィールド（`by_policy`、Superseded）から確認できる場合だけ。
                    // セッション終了などの原因は保存していないので、確認できず④になる。
                    explanation.class = DecisionRecordClass::NotEligibleForLegacy;
                    if explanation.closure_cause.as_deref() == Some("stale_premise") {
                        explanation
                            .notes
                            .push("前提の期限切れで失効（通常の置換ではない）".into());
                    }
                } else {
                    explanation.notes.push("記録なし・対象性未確認".into());
                }
            }
        }
        Ok(explanation)
    }

    /// 書き出し用のパック（#207）。企画を絞れる。照合に失敗したもの・出さないセッションの判断は入れない。
    pub(super) fn export_decision_packs(
        &self,
        project: Option<&ProjectId>,
    ) -> Result<Vec<ExportedDecisionPack>, ApiError> {
        let inner = lock(&self.inner);
        let state = inner.store.state()?;
        let hidden = self.hidden_ids(&state);
        let mut out = Vec::new();
        for lookup in inner
            .store
            .decision_packs(project, super::export::DECISIONS_SCAN)?
        {
            let PackLookup::Verified(pack) = lookup else {
                continue;
            };
            let visible = inner
                .store
                .attention(&pack.judgment_id)
                .ok()
                .is_some_and(|item| item.session.as_ref().is_none_or(|s| !hidden.contains(s)));
            if visible {
                let mut notes = Vec::new();
                let mut exported: ExportedDecisionPack = project_pack(*pack, &mut notes).into();
                // 書き出しでは、原本の `content_hash` を返さない。この DTO の検証は `export_hash` だけで行う。
                exported.integrity.content_hash.clear();
                // 読み出し用の `projection_hash` も返さない（読み出しの本文を対象にした値で、この DTO とは別の本文）。
                exported.integrity.projection_hash = None;
                // 返す DTO そのものに専用のハッシュを付ける（欄の落とし・改名のあとの形で計算する）。
                exported.export_hash = deck_store::export_pack_hash(&exported)
                    .map_err(|error| super::internal(error.to_string()))?;
                out.push(exported);
            }
        }
        Ok(out)
    }
}

// ---- 純粋な組み立て ----

/// 答えの本文に伏字・正規化（trim）をかける。
fn redact_answer(answer: AttentionAnswer) -> AttentionAnswer {
    match answer {
        AttentionAnswer::Choice(mut c) => {
            // 空になった修正指示も `Some("")` のまま残す（原文の検査で断られるので保存はされない）。
            c.edits = c.edits.map(|e| redact::redacted(e.trim()));
            c.reason = c.reason.map(|r| redact::redacted(r.trim()));
            AttentionAnswer::Choice(c)
        }
        AttentionAnswer::Text(mut t) => {
            t.text = redact::redacted(t.text.trim());
            AttentionAnswer::Text(t)
        }
        AttentionAnswer::Dismiss(mut d) => {
            d.reason = d.reason.map(|r| redact::redacted(r.trim()));
            AttentionAnswer::Dismiss(d)
        }
        other => other,
    }
}

fn redact_reason(mut reason: DecisionReason) -> DecisionReason {
    if let Some(text) = reason.text.take() {
        let text = redact::redacted(text.trim());
        reason.text = (!text.is_empty()).then_some(text);
    }
    reason
}

/// 伏字済みの文を、置換箇所の記録つきで作る。
fn masked(path: &str, text: &str, replacements: &mut Vec<Replacement>) -> String {
    match redact::redact(text) {
        None => text.to_string(),
        Some((out, found)) => {
            for (kind, count) in found.kinds() {
                for _ in 0..count {
                    replacements.push(Replacement {
                        path: path.to_string(),
                        kind: kind.to_string(),
                        marker: redact::mask_text(kind),
                    });
                }
            }
            out
        }
    }
}

/// 判断待ちから提示版（ID とハッシュは store が決める）を組み立てる。ライブの状態は読まない。
pub(crate) fn build_presentation(
    item: &AttentionItem,
    enrollment: &DecisionEnrollment,
) -> DecisionPresentation {
    let mut replacements = Vec::new();
    let ask = masked("ask", &item.ask, &mut replacements);
    let options = item
        .options
        .iter()
        .enumerate()
        .map(|(index, label)| PresentedOption {
            // 表示順と独立した安定キー。同じ判断待ちの中で、並びを変えても同じ案は同じキー。
            key: format!("opt-{index}"),
            label: masked(&format!("options[{index}]"), label, &mut replacements),
        })
        .collect();
    let premise = item
        .premise
        .as_deref()
        .map(|p| masked("premise", p, &mut replacements));
    let how = item
        .reversal
        .as_ref()
        .and_then(|plan| plan.how.as_deref())
        .map(|h| masked("reversal.how", h, &mut replacements));
    let missing: Vec<String> = crate::attention::packet_gaps(&{
        let mut open = item.clone();
        open.status = AttentionStatus::Open;
        open
    })
    .into_iter()
    .map(|gap| format!("{gap:?}").to_lowercase())
    .collect();
    let mut materials = Vec::new();
    if let Some(premise) = &premise {
        materials.push(DecisionMaterial {
            material_id: "premise".into(),
            origin: "attention".into(),
            kind: "premise".into(),
            stable_id: item.id.0.clone(),
            version: None,
            version_absent_reason: Some(
                "判断待ちの前提は版を持たない（提示した要約を固定した）".into(),
            ),
            fetched_at: None,
            status: "presented".into(),
            excerpt: premise.clone(),
            excerpt_hash: String::new(),
        });
    }
    DecisionPresentation {
        presentation_id: String::new(),
        judgment_id: item.id.clone(),
        project_id: enrollment.project.clone(),
        scope: enrollment.scope,
        presented_at: item.created_at,
        snapshot: DecisionSnapshot {
            model_version: PRESENTATION_MODEL_VERSION,
            ask,
            options,
            multi_select: item.multi_select,
            recommended_key: item.recommended.map(|index| format!("opt-{index}")),
            recommendation_basis: item
                .display
                .as_ref()
                .and_then(|d| d.recommendation.as_deref())
                .map(|r| masked("recommendation", r, &mut replacements)),
            risk: where_text(&item.risk),
            reversibility: how.or_else(|| item.reversal.as_ref().map(|plan| format!("{plan:?}"))),
            deadline: item.deadline,
            premise,
            missing,
        },
        materials,
        session_refs: item
            .session
            .iter()
            .map(|s| SessionRef {
                session: s.0.clone(),
                seq: None,
            })
            .collect(),
        redaction: RedactionRecord {
            ruleset_id: RULESET_ID.into(),
            ruleset_version: RULESET_VERSION,
            replacements,
            missing: Vec::new(),
            truncated: Vec::new(),
        },
        presentation_hash: String::new(),
    }
}

/// enum を API と同じ snake_case の文字列にする。
fn where_text<T: serde::Serialize>(value: &Option<T>) -> Option<String> {
    match serde_json::to_value(value.as_ref()?) {
        Ok(serde_json::Value::String(text)) => Some(text),
        _ => None,
    }
}

/// 読み取り・書き出しの投影：保存時の版を保ったまま、現在の伏字方針で再検査して、追加の伏字に印を付ける。
/// 追加の伏字は原本の更新ではない（正本は変えない）。
fn project_pack(
    mut pack: DecisionExplanationPack,
    notes: &mut Vec<String>,
) -> DecisionExplanationPack {
    let mut extra: Vec<Replacement> = Vec::new();
    let mut paths: Vec<String> = Vec::new();
    let mut fix = |path: &str, text: &mut String| -> bool {
        if let Some((out, found)) = redact::redact(text) {
            paths.push(path.to_string());
            for (kind, count) in found.kinds() {
                for _ in 0..count {
                    extra.push(Replacement {
                        path: path.to_string(),
                        kind: kind.to_string(),
                        marker: redact::mask_text(kind),
                    });
                }
            }
            *text = out;
            true
        } else {
            false
        }
    };
    fix("snapshot.ask", &mut pack.snapshot.ask);
    for (index, option) in pack.snapshot.options.iter_mut().enumerate() {
        fix(&format!("snapshot.options[{index}]"), &mut option.label);
    }
    if let Some(basis) = &mut pack.snapshot.recommendation_basis {
        fix("snapshot.recommendation_basis", basis);
    }
    if let Some(reversibility) = &mut pack.snapshot.reversibility {
        fix("snapshot.reversibility", reversibility);
    }
    if let Some(premise) = &mut pack.snapshot.premise {
        fix("snapshot.premise", premise);
    }
    // 追加伏字をかけた抜粋は、返す抜粋のハッシュに付け替える（保存した原本の抜粋のハッシュは、秘密を含む
    // 本文の照合に使えてしまうので返さない。保存側の値は store の原本に残る）。
    for (index, material) in pack.materials.iter_mut().enumerate() {
        if fix(&format!("materials[{index}]"), &mut material.excerpt) {
            material.excerpt_hash = deck_store::excerpt_hash(&material.excerpt);
        }
    }
    if let Some(edits) = &mut pack.resolution.edits {
        fix("resolution.edits", edits);
    }
    if let Some(text) = &mut pack.resolution.answer_text {
        fix("resolution.answer_text", text);
    }
    if let Some(reason) = pack
        .resolution
        .reason
        .as_mut()
        .and_then(|r| r.text.as_mut())
    {
        fix("resolution.reason", reason);
    }
    if !paths.is_empty() {
        // 注記には場所だけを書く（原本のハッシュは載せない）。
        notes.push(format!(
            "現在の伏字方針で追加の伏字を当てた（原本は更新していない）: {}",
            paths.join(", ")
        ));
        pack.redaction.replacements.extend(extra);
        // 原本のハッシュは、追加伏字で隠した本文の照合に使えてしまうので返さない（保存側の値は store に残る）。
        pack.integrity.content_hash.clear();
        pack.presentation_hash.clear();
    }
    // 追加伏字がなければ、`content_hash` と `presentation_hash` は保存した原本のまま。返した本文の検証には
    // `projection_hash` を使う（追加伏字がなくても付ける）。
    pack.integrity.projection_hash = deck_store::pack_projection_hash(&pack).ok();
    pack
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 有効化に対応しないビルド（既定）では、ほかの処理が共有のロックを持っていても、印を付ける道は待たずに
    /// 戻り、何も付けない。
    #[cfg(not(feature = "decision_explanation_ordinary_enrollment"))]
    #[test]
    fn marking_does_not_wait_for_the_shared_lock_without_the_build_feature() {
        let home = tempfile::tempdir().unwrap();
        let service = super::super::checkpoints::tests::service(home.path());
        let mut item = item();
        crate::attention::decorate(&mut item);
        let held = lock(&service.inner);
        let (done, marked) = std::sync::mpsc::channel();
        std::thread::scope(|scope| {
            scope.spawn(|| {
                let result = service.mark_explained(std::slice::from_mut(&mut item));
                done.send(result.is_ok()).unwrap();
            });
            let returned = marked.recv_timeout(std::time::Duration::from_secs(5));
            // 待たせたままだと scope が終わらないので、確かめる前に放す。
            drop(held);
            assert_eq!(returned, Ok(true), "共有のロックを待っている");
        });
        assert_eq!(item.display.unwrap().explained, None);
    }

    #[test]
    fn the_stored_answer_hides_a_key_in_the_reason_of_a_choice() {
        let secret = format!("ghp_{}", "a".repeat(36));
        let answer = AttentionAnswer::Choice(ChoiceAnswer {
            indexes: vec![0],
            edits: None,
            reason: Some(format!("{secret} を使うから")),
        });
        let text = serde_json::to_string(&redact_answer(answer)).unwrap();
        assert!(!text.contains(&secret), "{text}");
        assert!(text.contains("を使うから"), "{text}");
    }

    fn enrollment() -> DecisionEnrollment {
        DecisionEnrollment {
            judgment_id: AttentionId("a".into()),
            project: ProjectId("p".into()),
            scope: DecisionScope::OrdinaryAnswerAttention,
            generation: 1,
            strict: true,
        }
    }

    fn item() -> AttentionItem {
        AttentionItem {
            id: AttentionId("a".into()),
            kind: AttentionKind::Decision,
            status: AttentionStatus::Open,
            ask: "どれにするか".into(),
            options: vec!["A".into(), "B".into()],
            multi_select: false,
            recommended: Some(1),
            work: None,
            session: None,
            permission: None,
            answer: None,
            created_at: Timestamp::from_unix_secs(1_796_117_400).unwrap(),
            resolved_at: None,
            deadline: None,
            on_timeout: TimeoutDefault::Hold,
            premise: Some("前提".into()),
            replaces: None,
            resolution: None,
            risk: Some(RiskTier::Irreversible),
            high_impact: None,
            touches_main: None,
            by_policy: None,
            reversal: None,
            display: None,
            suggestion: None,
        }
    }

    #[test]
    fn the_presentation_keeps_keys_order_and_redacts_before_storing() {
        let mut item = item();
        item.ask = "鍵 ghp_abcdefghijklmnopqrstuvwxyz0123456789ABCD で聞く".into();
        let draft = build_presentation(&item, &enrollment());
        assert_eq!(draft.snapshot.options[0].key, "opt-0");
        assert_eq!(draft.snapshot.recommended_key.as_deref(), Some("opt-1"));
        assert!(
            !draft.snapshot.ask.contains("ghp_"),
            "{}",
            draft.snapshot.ask
        );
        // 置換箇所は、パス・種類・マーカーだけ（元の値・位置・長さを持たない）。
        let replacement = &draft.redaction.replacements[0];
        assert_eq!(replacement.path, "ask");
        assert!(!replacement.marker.contains("ghp_"));
        assert_eq!(draft.materials[0].kind, "premise");
        // 取得時刻を捏造しない。
        assert!(draft.materials[0].fetched_at.is_none());
        assert_eq!(draft.snapshot.risk.as_deref(), Some("irreversible"));
    }

    #[test]
    fn projection_masks_new_fields_and_reports_the_projected_hash() {
        let secret = "ghp_QWERTYUIOPASDFGHJKLZXCVBNM1234567890qwer";
        let pack: DecisionExplanationPack = serde_json::from_value(serde_json::json!({
            "schema_version": 1, "record_kind": "decision_explanation_pack", "pack_id": "p",
            "judgment_id": "a", "project_id": "p", "scope": "ordinary_answer_attention",
            "presentation_id": "x", "presentation_hash": "h",
            "snapshot": {"model_version": 1, "ask": "問い",
                "recommendation_basis": format!("根拠 {secret}"),
                "reversibility": format!("戻し方 {secret}")},
            "resolution": {"resolved_at": "2026-12-19T00:00:00Z", "event_rev": 2, "actor_kind": "user",
                "operation": "approve_with_edits", "edits": format!("直す {secret}"),
                "answer_text": format!("答え {secret}")},
            "materials": [], "session_refs": [],
            "redaction": {"ruleset_id": "r", "ruleset_version": 1},
            "integrity": {"canonical_version": 1, "hash_algorithm": "sha256", "content_hash": "old"}
        }))
        .unwrap();
        let mut notes = Vec::new();
        let out = project_pack(pack, &mut notes);
        let all = serde_json::to_string(&out).unwrap();
        assert!(!all.contains(secret), "{all}");
        assert_eq!(out.redaction.replacements.len(), 4);
        // 追加伏字をかけたので、原本のハッシュは返さず（空で JSON にも出ない）、返した本文は
        // projection_hash で検証する。
        assert_eq!(out.integrity.content_hash, "");
        assert_eq!(out.presentation_hash, "");
        assert!(
            !all.contains("content_hash") && !all.contains("presentation_hash"),
            "{all}"
        );
        assert_eq!(
            out.integrity.projection_hash,
            Some(deck_store::pack_projection_hash(&out).unwrap())
        );
        assert!(notes[0].contains("resolution.edits"));
        assert!(!notes[0].contains("old"), "原本のハッシュは注記に載せない");
    }

    #[test]
    fn unsupported_errors_are_recognised_for_422() {
        assert!(is_unprocessable(&unsupported("x")));
        assert!(!is_unprocessable(&conflict("x")));
    }
}
