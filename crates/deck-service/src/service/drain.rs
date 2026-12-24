//! 版の切り替えの前のドレイン（docs/release-switch.md の「ターンの切れ目で切り替える」）。
//!
//! 版を止めると、ターンの途中の `claude` は割り込んで止め、次の版が同じ会話を再開する
//! （[`Service::shutdown`]）。それを避けるため、`deckctl` は切り替えの前にこの版をドレインに入れ、
//! ターンの途中のセッションが0件になってから切り替える。ドレインの間は、新しいターンを始めない。
//!
//! - 作業のセッションと統括 dot への発言は、CLI に渡さず保存先の順番待ちにためる（[`crate::service`] の
//!   `send_queue`）。ためた発言は、切り替えたあとの版が、ターンの終わった相手に古い順に渡す（前の
//!   実行のセッションは、同じ会話を `--resume` で起こし直してから渡す）。
//! - 新しいセッションは始めない（[`DRAINING`] で断る）。順番待ちの発言は渡さず、統括 dot の定期整理
//!   （引き継ぎ・起こし直し）と Track の自動の開始も止める。
//! - スレッドの会話（`chat`）は止めない。読むだけのツールで短く終わり、ドレインの待ちに数えても長く
//!   ならないため。
//!
//! ドレインは期限つきで、期限を過ぎると自然に解ける（`deckctl` が途中で止まっても、この版が新しい
//! ターンを止めたままにならない）。版を止めれば終わるので、保存先には残さない。

use std::sync::atomic::Ordering;

use deck_api::*;
use deck_store::QueueTarget;
use serde_json::{Value, json};

use super::{Service, conflict, invalid, lock};

/// ドレインの API。`POST`（本文 `{"secs": 秒}`）で入れ、`DELETE` で解き、`GET` で今の様子を返す。
pub const DRAIN_PATH: &str = "/v2/drain";

/// 1回のドレインの長さの上限（秒）。
pub const DRAIN_MAX_SECS: u32 = 6 * 60 * 60;

/// ドレインの間に新しいセッションを始めようとしたときの断りの文。
pub(crate) const DRAINING: &str = "版の切り替えの準備中（ドレイン）なので、新しいセッションは始めない。\
     切り替えのあと（作業中のターンが終わって数秒）にやり直す。発言は順番待ちにためて、切り替えのあとに渡す";

/// 版の切り替えの準備中なので断られただけか。切り替えたあとの版で始められる。
pub(super) fn is_drain_refusal(message: &str) -> bool {
    message.starts_with(DRAINING)
}

impl Service {
    /// ドレインの期限の中にいる。
    pub(crate) fn draining(&self) -> bool {
        let until = self.drain_until.load(Ordering::SeqCst);
        until > 0 && self.clock.now().unix_secs() < until
    }

    /// ドレインの間なら、新しいセッションを始めずに断る。
    pub(crate) fn refuse_while_draining(&self) -> Result<(), ApiError> {
        if self.draining() {
            return Err(draining_refusal());
        }
        Ok(())
    }

    /// ドレインの間に、相手へ渡さずに順番待ちへためる。ためた知らせの形で返す。
    pub(crate) fn hold_while_draining(
        &self,
        target: QueueTarget,
        text: &str,
    ) -> Result<SendOutcome, ApiError> {
        let now = self.clock.now();
        let key = IdempotencyKey(format!(
            "drain-{}-{}",
            now.unix_secs(),
            self.drain_held.fetch_add(1, Ordering::SeqCst)
        ));
        self.enqueue_message(target, text, &key)
    }

    /// `POST /v2/drain`。今から `secs` 秒のドレインに入る（入っていれば期限を置き換える）。
    pub fn start_drain(&self, secs: u32) -> Result<Value, ApiError> {
        if secs == 0 || secs > DRAIN_MAX_SECS {
            return Err(invalid(format!(
                "secs は 1 から {DRAIN_MAX_SECS} までにする"
            )));
        }
        let until = self.clock.now().unix_secs() + i64::from(secs);
        self.drain_until.store(until, Ordering::SeqCst);
        eprintln!("deck-service: ドレインに入った（{secs} 秒まで。新しいターンを始めない）");
        self.drain_status()
    }

    /// `DELETE /v2/drain`。ドレインを解き、ためた発言を渡し始める。
    pub fn stop_drain(&self) -> Result<Value, ApiError> {
        if self.drain_until.swap(0, Ordering::SeqCst) != 0 {
            eprintln!("deck-service: ドレインを解いた");
        }
        // 次の定期の取り出しで、ためた発言を渡す。
        self.queue_dirty.store(true, Ordering::SeqCst);
        self.drain_status()
    }

    /// `GET /v2/drain`。`busy` は、この版を止めると割り込まれるターンの途中のセッション。
    pub fn drain_status(&self) -> Result<Value, ApiError> {
        let draining = self.draining();
        let until = self.drain_until.load(Ordering::SeqCst);
        let (state, held) = {
            let inner = lock(&self.inner);
            let mut held = 0;
            for target in inner.store.queue_targets()? {
                held += inner.store.queued_messages(&target)?.len();
            }
            held += inner
                .store
                .bot_messages()?
                .iter()
                .filter(|bot| bot.state == deck_store::BotMessageState::Waiting)
                .count();
            (inner.store.state()?, held)
        };
        let busy: Vec<&SessionId> = state
            .sessions
            .iter()
            .filter(|s| matches!(s.ownership, Ownership::Owned(_)) && turn_running(s.state))
            .map(|s| &s.id)
            .collect();
        Ok(json!({
            "draining": draining,
            "until": (draining).then(|| Timestamp::from_unix_secs(until)).flatten(),
            "busy": busy,
            "queued_messages": held,
        }))
    }
}

/// 版を止めると割り込まれる状態（`deckctl auto` が待つものと同じ）。
fn turn_running(state: SessionState) -> bool {
    matches!(
        state,
        SessionState::Working | SessionState::Queued | SessionState::WaitingPermission
    )
}

/// ドレインの間に断るときの誤り（[`DRAINING`]）。
pub(crate) fn draining_refusal() -> ApiError {
    conflict(DRAINING)
}
