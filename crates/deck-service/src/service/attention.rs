//! 判断待ちへの回答と、閉じた判断待ちの一覧。

use deck_agent::{AgentRuntime, PermissionDecision};
use deck_api::*;

use super::{
    MAX_PAGE, Service, agent_error, check_answer, conflict, dot_go_ahead, dot_questions, internal,
    invalid, is_dot_write, lock, merge_queue,
};
use crate::attention;

impl Service {
    pub fn answer_attention(
        &self,
        id: &AttentionId,
        request: AnswerRequest,
    ) -> Result<AttentionItem, ApiError> {
        // 正式パックの対象（#246）の判断待ちは、共有の `deciding` や専用経路に入る前に断る。
        self.guard_strict_route(id)?;
        let user = super::decision_packs::DecidedBy::User;
        let print = Self::fingerprint(AttentionRoute::AnswerAttention, &id.0, &request);
        if merge_queue::is_promote(id) {
            let _deciding = self.deciding(id, user);
            let mut item = self.answer_promote(id, &request, print)?;
            attention::decorate(&mut item);
            self.mark_explained(std::slice::from_mut(&mut item))?;
            return Ok(item);
        }
        let mut runtime = lock(&self.runtime);
        let versioned = lock(&self.inner).store.approval(id)?;
        if let Some(row) = versioned {
            return self.answer_approval(runtime.as_mut(), id, row, request);
        }
        // この答えで閉じたら、利用者が決めた判断として控えを残す（#246）。印は判断待ちごとに1つなので、
        // `runtime` を取ってから入れる（画面・窓口・おやすみモードの答えが重なっても、互いの印を消さない）。
        let _deciding = self.deciding(id, user);
        self.answer_attention_locked(runtime.as_mut(), id, request, None)
    }

    /// 判断待ちに答える。`runtime` のロックを持ったまま呼ぶ。利用者の答えと、期限が来たときの Deck の
    /// 答え（`resolution` が `expired`、`attention_timeout.rs`）が同じ道を通るので、どちらかが先に閉じれば、
    /// 後のほうは「もう閉じている」になる。版を確かめる確認は、ここからは答えられない（[`Self::answer_approval`]）。
    pub(super) fn answer_attention_locked(
        &self,
        runtime: &mut dyn AgentRuntime,
        id: &AttentionId,
        request: AnswerRequest,
        resolution: Option<AttentionResolution>,
    ) -> Result<AttentionItem, ApiError> {
        self.refuse_unchecked_answer(id)?;
        let print = Self::fingerprint(AttentionRoute::AnswerAttention, &id.0, &request);
        if is_dot_write(id) {
            let mut item = self.answer_dot_write(runtime, id, &request, print)?;
            attention::decorate(&mut item);
            self.mark_explained(std::slice::from_mut(&mut item))?;
            return Ok(item);
        }
        if is_held_permission(id) {
            return self.answer_held(runtime, id, &request, print);
        }
        let (item, duplicate) = self.once(&request.idempotency_key, print, || {
            let mut item = lock(&self.inner).store.attention(id)?;
            if item.status != AttentionStatus::Open {
                return Err(conflict("この判断待ちはもう閉じている"));
            }
            check_answer(&item, &request.answer)?;
            if let Some(suggestion) = &item.suggestion {
                self.keep_idea_decision(suggestion, &request.answer)?;
            }
            if item.kind == AttentionKind::Permission {
                let (Some(session), Some(permission)) = (&item.session, &item.permission) else {
                    return Err(internal("権限の確認にセッションがない"));
                };
                let decision = match &request.answer {
                    // 修正して許可したときは、直した入力を CLI に返して行わせる（`check_answer` で
                    // JSON のオブジェクトだと確かめてある）。
                    AttentionAnswer::Allow(allow) => PermissionDecision::Allow {
                        remember: allow.remember,
                        updated_input: allow
                            .edited_input
                            .as_deref()
                            .map(serde_json::from_str)
                            .transpose()
                            .map_err(|_| invalid("edited_input は JSON のオブジェクトにする"))?,
                    },
                    AttentionAnswer::Deny(deny) => PermissionDecision::Deny {
                        message: deny.message.clone(),
                    },
                    _ => return Err(invalid("権限の確認には allow か deny で答える")),
                };
                // Deck が許可するときは、渡し終えるまで停止と保護を待たせる（#773）。利用者の答えは妨げない。
                let permit = match super::overnight_decide::answers_overnight(&request) {
                    true => Some(self.deck_answer_permit(&item)?),
                    false => None,
                };
                let answered = runtime
                    .answer_permission(session, &permission.request_id, decision)
                    .map_err(agent_error);
                // `pump_locked` は順番待ちを起こすときに門を取るので、呼ぶ前に放す。
                drop(permit);
                answered?;
                // 同じ操作の、前の許可が残っていれば、あとで通らないように終わらせる（#841）。
                let allowed = matches!(request.answer, AttentionAnswer::Allow(_));
                self.settle_same_held(&item, allowed);
                // 閉じる出来事は deck-agent が出す。
                self.pump_locked(runtime);
                let closed = lock(&self.inner).store.attention(id)?;
                return Ok((closed, Vec::new()));
            }
            item.status = match request.answer {
                AttentionAnswer::Dismiss(_) => AttentionStatus::Dismissed,
                _ => AttentionStatus::Answered,
            };
            item.answer = Some(request.answer.clone());
            let now = self.clock.now();
            item.resolved_at = Some(now);
            item.resolution = resolution;
            let resolved = AttentionResolved {
                id: id.clone(),
                status: item.status,
                answer: item.answer.clone(),
                resolved_at: now,
                resolution,
            };
            Ok((item, vec![DeckEvent::AttentionResolved(resolved)]))
        })?;
        // dot の質問の答えは、頼んだ dot に送る（同じ要求の繰り返しでは送り直さない）。
        if !duplicate && dot_questions::is_dot_ask(id) {
            self.deliver_dot_answer(runtime, &item);
        }
        if !duplicate && dot_go_ahead::is_dot_go(id) {
            self.deliver_go_ahead_answer(runtime, &item)?;
        }
        if !duplicate && super::restart_permission::is_restart_ask(id) {
            self.deliver_restart_answer(runtime, &item)?;
        }
        if !duplicate && super::worktree_hooks::is_hook_ask(id) {
            self.deliver_hook_answer(&item);
        }
        if !duplicate && super::harness::is_harness_unreadable_ask(id) {
            self.deliver_harness_answer(&item);
        }
        if !duplicate && super::start_asks::is_start_wait_ask(id) {
            self.deliver_start_wait_answer(runtime, &item)?;
        }
        if !duplicate && super::overlap_watch::is_pair_ask(id) {
            self.deliver_overlap_answer(runtime, &item);
        }
        if !duplicate && super::cloud::is_mcp_scope_ask(id) {
            self.deliver_mcp_scope_answer(&item);
        }
        if !duplicate && super::budget_policy::is_budget_ask(id) {
            self.deliver_budget_answer(&item);
        }
        if !duplicate && super::integrity_watch::is_integrity_ask(id) {
            self.deliver_integrity_answer(&item);
        }
        if !duplicate && let Some(suggestion) = &item.suggestion {
            self.follow_idea_suggestion(suggestion);
        }
        if !duplicate {
            self.follow_answer_groups(runtime, &item);
        }
        let mut item = item;
        attention::decorate(&mut item);
        self.mark_explained(std::slice::from_mut(&mut item))?;
        Ok(item)
    }

    /// 閉じた判断待ち。閉じたのが新しいものから [`MAX_PAGE`] 件まで。出さないセッションのものは除く。
    pub fn resolved_attention(&self) -> Result<ResolvedAttentionList, ApiError> {
        let inner = lock(&self.inner);
        let hidden = self.hidden_ids(&inner.store.state()?);
        let mut items = inner.store.closed_attention(MAX_PAGE)?;
        items.retain(|a| a.session.as_ref().is_none_or(|id| !hidden.contains(id)));
        items.iter_mut().for_each(attention::decorate);
        // 窓口のエージェントが届けた答えは、利用者が画面から直接答えたものと見分けられるようにする（#791）。
        items
            .iter_mut()
            .for_each(|item| self.show_answered_via(item));
        self.mark_explained_in(&inner, &mut items)?;
        Ok(ResolvedAttentionList { items })
    }
}
