//! 動いている Codex のディスクの見張りと、終わった会話の写しの片付け（#90）。どれも待機の起動では動かない。
//!
//! 写しを消してよいのは、Codex を始めている途中でなく、守りがなく、次のどれかのときだけ：予約の行がない（作った後、
//! 予約の前に落ちた）、起こせなかった、調べて変更がなかった、取り込み・破棄・期限切れから7日たった。分からないときは
//! 消さない。

use std::sync::Arc;

use deck_agent::{AgentError, AgentRuntime};
use deck_api::SessionId;
use deck_store::ExecutorGuard;

use super::{Service, lock};
use crate::codex_copy::CopyError;
use crate::codex_workshop::{CodexWorkshop, End, Outcome};

/// 写しか `CODEX_HOME` のディスクの空きがこれを切ったら、Codex の会話を終わらせる（MiB）。
const LOW_MIB: u64 = 20 * 1024;
/// 取り込み・破棄・期限切れの後、写しを残す長さ（ミリ秒）。
const KEEP_SECS: i64 = 7 * 24 * 60 * 60;

impl Service {
    /// 写しを扱う口を入れる。起動のときに1回だけ呼ぶ。呼ばなければ、Codex は始められない。
    pub fn enable_codex_workshop(&self, workshop: Arc<dyn CodexWorkshop>) {
        let _ = self.codex_workshop.set(workshop);
        self.load_codex_waits();
    }

    /// 空きが足りなければ、動いている Codex の会話を終わらせて、わけを会話に出す。
    pub fn watch_codex_disk(&self) {
        let Some(workshop) = self.codex_workshop.get().filter(|_| !self.standby) else {
            return;
        };
        let running = self.running_executors();
        for (id, codex_home) in running {
            let why = match workshop.free_mib(&codex_home) {
                Ok(free) if free >= LOW_MIB => continue,
                Ok(free) => format!(
                    "ディスクの空きが {:.1} GiB になった（20 GiB が要る）ので、Codex を終わらせました。",
                    free as f64 / 1024.0
                ),
                Err(error) => {
                    format!("ディスクの空きを測れない（{error}）ので、Codex を終わらせました。")
                }
            };
            let mut runtime = lock(&self.runtime);
            self.end_codex(runtime.as_mut(), &id, why);
        }
    }

    fn end_codex(&self, runtime: &mut dyn AgentRuntime, id: &SessionId, why: String) {
        // `NotReaped` は、終わらせると決まって、消えるのを待っている。
        match runtime.close(id) {
            Ok(()) | Err(AgentError::NotReaped) => self.executor_ends_because(id, why),
            // 次の回に、もう一度頼む。
            Err(error) => eprintln!("deck-service: {id} の Codex を終わらせられない: {error}"),
        }
        self.pump_locked(runtime);
    }

    /// 終わった会話の写しから、無視されるもの（`target/` など）を、数えてから消す。
    pub fn prune_codex_copies(&self) {
        let Some(workshop) = self.codex_workshop.get().filter(|_| !self.standby) else {
            return;
        };
        // 中身は、消せなかった会話。短い間隔で繰り返さないように、起動し直すまで飛ばす。
        let mut failed = lock(&self.codex_tidying);
        let kept = match workshop.kept() {
            Ok(kept) => kept,
            Err(error) => return eprintln!("deck-service: Codex の写しの一覧を読めない: {error}"),
        };
        for id in kept {
            if failed.contains(&id) || !self.codex_is_gone(&id) {
                continue;
            }
            let pruned = workshop.end(&id).and_then(|end| {
                // 起こせなかったものは、丸ごと消すので、先に中を見ない。
                if end.ignored.is_some() || matches!(end.outcome, Some((Outcome::NotStarted, _))) {
                    return Ok(());
                }
                let ignored = workshop.prune_ignored(&id)?;
                // 消している間に、終わり方が書かれることがある。
                self.update_end(workshop.as_ref(), &id, |end| {
                    end.ignored = Some(ignored);
                    true
                })
                .map(drop)
                .map_err(CopyError::Failed)
            });
            if let Err(error) = pruned {
                eprintln!("deck-service: {id} の写しの無視されるものを消せない: {error}");
                failed.insert(id);
            }
        }
    }

    /// 予約のある会話で、Codex がもういないと確かめたか。
    fn codex_is_gone(&self, id: &SessionId) -> bool {
        if self.guards_session(id) {
            return false;
        }
        let row = lock(&self.inner).store.executor_binding(id);
        matches!(row, Ok(Some(row)) if row.guard != ExecutorGuard::Live)
    }

    /// 使い終わった写しを消す。
    pub fn tidy_codex_copies(&self) {
        let Some(workshop) = self.codex_workshop.get().filter(|_| !self.standby) else {
            return;
        };
        // 始めている途中の写しは、まだ予約の行がない。
        let Ok(_starting) = self.codex_starting.try_lock() else {
            return;
        };
        // 無視されるものを消している間は、次の回にする。待つと、その間の開始が止まる。
        let Ok(_tidying) = self.codex_tidying.try_lock() else {
            return;
        };
        if let Err(error) = workshop.remove_unfinished() {
            eprintln!("deck-service: Codex の作りかけの写しを消せない: {error}");
        }
        let kept = match workshop.kept() {
            Ok(kept) => kept,
            Err(error) => return eprintln!("deck-service: Codex の写しの一覧を読めない: {error}"),
        };
        for id in kept {
            if self.may_remove(workshop.as_ref(), &id)
                && let Err(error) = workshop.remove(&id)
            {
                eprintln!("deck-service: {id} の Codex の写しを消せない: {error}");
            }
        }
    }

    fn may_remove(&self, workshop: &dyn CodexWorkshop, id: &SessionId) -> bool {
        if self.guards_session(id) {
            return false;
        }
        let row = lock(&self.inner).store.executor_binding(id);
        match row {
            Ok(None) => true,
            Ok(Some(row)) if row.guard != ExecutorGuard::Live => {
                let now = self.clock.now();
                let done = |end: End| match end.outcome {
                    None => false,
                    Some((Outcome::NotStarted | Outcome::Unchanged, _)) => true,
                    Some((_, at)) => at.secs_until(now) >= KEEP_SECS,
                };
                workshop.end(id).is_ok_and(done)
            }
            Ok(Some(_)) => false,
            Err(error) => {
                eprintln!("deck-service: {id} の Codex の予約を読めない: {error}");
                false
            }
        }
    }
}
