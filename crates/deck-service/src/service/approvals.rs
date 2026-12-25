//! 版を確かめて答える確認（Codex の、コマンドの実行やファイルの変更の許可の求め。#90）。
//!
//! 開くときに、会話の経路と期限を添えて保存する。答えの記録は、保存先の `approvals` の行を通すものだけにする。Claude の
//! 確認には行がなく、ここは通らない。

use std::collections::HashMap;

use deck_api::*;
use deck_store::{ApprovalOpening, StoreError, StoreWrite};

use super::attention_timeout::after;
use super::{Inner, Service, batch, invalid, lock};

impl Service {
    /// 見ていた版を確かめない道から答えるのを断る。窓口・おやすみモード・期限の答えが通る。
    pub(super) fn refuse_unchecked_answer(&self, id: &AttentionId) -> Result<(), ApiError> {
        match lock(&self.inner).store.approval(id)? {
            None => Ok(()),
            Some(_) => Err(invalid("この確認には、ここからは答えられない")
                .with_approval_kind(approval_kinds::RESPONSE_NOT_ALLOWED)),
        }
    }

    /// 版を確かめる確認が開いた出来事なら、記録して `true`。
    pub(super) fn open_approval(
        &self,
        inner: &mut Inner,
        now: Timestamp,
        event: &DeckEvent,
    ) -> bool {
        let DeckEvent::AttentionOpened(item) = event else {
            return false;
        };
        let Some(offer) = item.permission.as_ref().and_then(|p| p.approval.as_ref()) else {
            return false;
        };
        let route = item.session.as_ref();
        let route = route.and_then(|session| self.held_route(session, &offer.generation));
        let opened = match route {
            Some(route) => self.save_approval(inner, now, bounded(item.clone(), now), route),
            None => Err(StoreError::Conflict("今の Codex の確認ではない".into())),
        };
        if let Err(error) = opened {
            eprintln!("deck-service: 確認 {} を開けない: {error}", item.id);
        }
        true
    }

    /// 経路は、予約のときに保存した値を使う（相手の言うことではない）。
    fn save_approval(
        &self,
        inner: &mut Inner,
        now: Timestamp,
        item: AttentionItem,
        route: String,
    ) -> Result<(), StoreError> {
        let id = item.id.clone();
        let events = batch(inner, now, vec![DeckEvent::AttentionOpened(item)])?;
        let count = events.len();
        let write = StoreWrite {
            approvals: vec![ApprovalOpening {
                attention: id.clone(),
                route,
            }],
            ..self.decision_write(inner, events, None, None, &HashMap::new())?
        };
        let rev = inner.store.write(now, write)?;
        // 保存できていれば、配れなくても開いている。
        if let Err(error) = self.publish(inner, rev, count) {
            eprintln!("deck-service: 確認 {id} が開いたことを配れない: {error}");
        }
        Ok(())
    }
}

/// 保存する形にする。期限は、開いてから10分で頭打ちにする。秘密は、保存する前に伏せる（行う中身は Codex が持っていて、
/// 許可のときに Deck から渡すことはない）。
fn bounded(mut item: AttentionItem, now: Timestamp) -> AttentionItem {
    let limit = after(now, PERMISSION_WAIT_SECS);
    item.deadline = [item.deadline, limit].into_iter().flatten().min();
    crate::redact::redact_attention(&mut item);
    item
}

#[cfg(test)]
mod tests {
    use deck_agent::LaunchGeneration;

    use super::super::checkpoints::tests::service;
    use super::super::executor_guard::tests::started;
    use super::*;
    use crate::{Clock, SystemClock};

    /// `session` の `generation` が、`deadline` までに答えてほしいという確認。
    fn asked(session: &SessionId, generation: u128, deadline: Option<Timestamp>) -> AttentionItem {
        serde_json::from_value(serde_json::json!({
            "id": format!("permission:{session}:r"),
            "kind": "permission",
            "status": "open",
            "ask": "commandExecution を許可してよいですか",
            "options": [],
            "multi_select": false,
            "session": session,
            "permission": {
                "request_id": "r",
                "tool_name": "commandExecution",
                "input_preview": "ls",
                "approval": {
                    "generation": LaunchGeneration(generation).to_string(),
                    "fingerprint": "f",
                    "choices": ["allow_once", "deny", "cancel"],
                },
            },
            "created_at": SystemClock.now(),
            "deadline": deadline,
            "on_timeout": "cancel",
        }))
        .unwrap()
    }

    /// 期限は、いつも入れて、開いてから10分より遅くしない。
    #[test]
    fn a_card_never_waits_longer_than_ten_minutes() {
        for (given, kept) in [
            (Some(60), 60..=60),
            (Some(700), 600..=660),
            (None, 600..=660),
        ] {
            let home = tempfile::tempdir().unwrap();
            let service = service(home.path());
            let id = started(&service, home.path());
            let from = SystemClock.now();
            let item = asked(&id, 7, given.and_then(|secs| after(from, secs)));
            service.record_events(&[DeckEvent::AttentionOpened(item.clone())]);
            let stored = lock(&service.inner).store.attention(&item.id).unwrap();
            assert!(kept.contains(&from.secs_until(stored.deadline.unwrap())));
            let record = lock(&service.inner).store.approval(&item.id).unwrap();
            assert_eq!(record.unwrap().route, "codex");
        }
    }

    /// 今の世代のものと確かめられない確認は、開かない。
    #[test]
    fn a_card_of_another_generation_does_not_open() {
        let home = tempfile::tempdir().unwrap();
        let service = service(home.path());
        let id = started(&service, home.path());
        let other = SessionId("other".into());
        for item in [asked(&id, 8, None), asked(&other, 7, None)] {
            service.record_events(&[DeckEvent::AttentionOpened(item)]);
        }
        let state = lock(&service.inner).store.state().unwrap();
        assert!(state.open_attention.is_empty());
    }
}
