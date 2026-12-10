//! 作業セッションの権限の確認に、待つ上限を置く。
//!
//! 作業セッションの `claude` が分類器で通らなかったツールは、Deck の判断待ち（権限の確認）になり、
//! 答えられるのは利用者だけである。利用者がいないあいだは何時間でも止まるので、
//! [`PERMISSION_WAIT_SECS`] たっても答えがなければ、Deck が「許可しない」で答え、別のやり方で進めるか、
//! できないことを報告するように伝える。セッションは止まらずに先へ進む。
//!
//! dot の書き込みの承認待ち（`is_dot_write`）は CLI を待たせていないので、ここでは扱わない。

use deck_agent::{AgentRuntime, PermissionDecision};
use deck_api::*;

use super::{Service, is_dot_write, lock};

/// 権限の確認を待つ上限（秒）。
pub(crate) const PERMISSION_WAIT_SECS: i64 = 600;

/// 上限を過ぎた権限の確認に、Deck が返す断りの文。
pub(crate) const PERMISSION_TIMEOUT_MESSAGE: &str = "Deck: 10分たっても利用者の答えがなかったので、\
この操作は許可しませんでした。止まらずに、作業フォルダの中でできる別のやり方で進めてください。\
どうしてもこの操作が要るなら、何をなぜ実行したいかを最後の返答に書いて、ターンを終えてください。";

impl Service {
    /// 上限を過ぎた作業セッションの権限の確認を断る。定期整理から、`runtime` のロックを持ったまま呼ぶ。
    pub(crate) fn expire_permission_waits(&self, runtime: &mut dyn AgentRuntime) {
        let now = self.clock.now();
        let open = match lock(&self.inner).store.state() {
            Ok(state) => state.open_attention,
            Err(error) => {
                eprintln!("deck-service: 判断待ちを読めない: {error}");
                return;
            }
        };
        let mut answered = false;
        for item in open {
            if item.kind != AttentionKind::Permission
                || item.status != AttentionStatus::Open
                || is_dot_write(&item.id)
                || item.created_at.secs_until(now) < PERMISSION_WAIT_SECS
            {
                continue;
            }
            let (Some(session), Some(permission)) = (&item.session, &item.permission) else {
                continue;
            };
            let decision = PermissionDecision::Deny {
                message: PERMISSION_TIMEOUT_MESSAGE.into(),
            };
            // 閉じる出来事は deck-agent が出す。プロセスがもうなければ答えられないので、判断待ちだけを
            // 閉じる（次の整理でまた断ろうとしないように）。
            match runtime.answer_permission(session, &permission.request_id, decision) {
                Ok(()) => answered = true,
                Err(error) => {
                    eprintln!(
                        "deck-service: 上限を過ぎた権限の確認 {} を断れないので閉じる: {error}",
                        item.id
                    );
                    let resolved = AttentionResolved {
                        id: item.id.clone(),
                        status: AttentionStatus::Dismissed,
                        answer: None,
                        resolved_at: now,
                    };
                    let mut inner = lock(&self.inner);
                    if let Err(error) =
                        self.record(&mut inner, now, DeckEvent::AttentionResolved(resolved))
                    {
                        eprintln!("deck-service: 判断待ち {} を閉じられない: {error}", item.id);
                    }
                }
            }
        }
        if answered {
            self.pump_locked(runtime);
        }
    }
}
