//! bot の起動・送信の門（#773）。
//!
//! bot の起動と送信は読み側で取り、停止のフェンス切替と保護の追加は書き側で取る。起動・送信の「確認から渡し終える
//! まで」と「Running → Pausing」が直列になるので、送信は「閉じる前に済んだ」か「行われない」のどちらかになる。
//! 局面と保護範囲は、`inner` のロックの内側や `ProcessPool` からも確かめられるように、ここに写しを持つ（確かな源は
//! 永続した制御状態）。

use std::sync::atomic::{AtomicU8, Ordering};
use std::sync::{Mutex, RwLock, RwLockReadGuard, RwLockWriteGuard};

use deck_agent::{Fence, Permit, StartPermit};
use deck_api::{BotPhase, BotScope, BotScopeKind, RepoRef, SessionId};

use super::scope;
use crate::service::lock;

pub(super) const PHASE_UNKNOWN: u8 = 255;

pub(super) fn phase_code(phase: BotPhase) -> u8 {
    match phase {
        BotPhase::Running => 0,
        BotPhase::Pausing => 1,
        BotPhase::Paused => 2,
        BotPhase::Resuming => 3,
    }
}

/// bot の文や起動の対象。
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum BotTarget {
    /// これらのリポジトリ。1つでも保護中なら渡さない。
    Repos(Vec<RepoRef>),
    /// リポジトリに属さない。全体の排他（`instance_all`）がなければ渡す。
    NoRepo,
    /// 決まらない。有効な排他が1つでもあれば渡さない。
    Unknown,
}

impl BotTarget {
    pub(crate) fn repo(repo: &RepoRef) -> Self {
        Self::Repos(vec![repo.clone()])
    }

    /// `repos` が空なら、リポジトリに属さないものとして扱う。
    pub(crate) fn of(repos: &[RepoRef]) -> Self {
        if repos.is_empty() {
            Self::NoRepo
        } else {
            Self::Repos(repos.to_vec())
        }
    }

    fn held_by(&self, held: &BotScope) -> bool {
        match self {
            Self::Repos(repos) => repos.iter().any(|repo| {
                let target = scope::repo_all(&format!("{}/{}", repo.owner, repo.name));
                scope::conflicts(held, &target)
            }),
            Self::NoRepo => held.kind == BotScopeKind::InstanceAll,
            Self::Unknown => scope::conflicts(held, &scope::instance_all()),
        }
    }
}

/// 起動・送信の門と、局面・保護範囲の写し。
pub(crate) struct BotGate {
    gate: RwLock<()>,
    pub(super) phase: AtomicU8,
    /// 有効な保護範囲（個別排他）。コミットのたびに更新する。
    pub(super) exclusions: Mutex<Vec<BotScope>>,
}

impl Default for BotGate {
    fn default() -> Self {
        Self {
            gate: RwLock::new(()),
            // 状態を読み込むまでは、フェンスを閉じたままにする。
            phase: AtomicU8::new(PHASE_UNKNOWN),
            exclusions: Mutex::new(Vec::new()),
        }
    }
}

impl BotGate {
    pub(crate) fn running(&self) -> bool {
        self.phase.load(Ordering::SeqCst) == phase_code(BotPhase::Running)
    }

    /// 停止ポートに渡すフェンス。状態を復元するまでは、だれの起動も通さない。
    pub(super) fn fence(&self) -> Fence {
        if self.running() {
            Fence::Open
        } else if self.phase.load(Ordering::SeqCst) == PHASE_UNKNOWN {
            Fence::Unknown
        } else {
            Fence::Paused
        }
    }

    /// 起動・送信の側で取る。
    pub(super) fn enter(&self) -> RwLockReadGuard<'_, ()> {
        self.gate
            .read()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    /// 停止・保護の側で取る。渡している途中の起動・送信が済むのを待つ。
    pub(super) fn close(&self) -> RwLockWriteGuard<'_, ()> {
        self.gate
            .write()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    /// 今の写しでは `target` に渡してよいか。門は取らない。渡してよいかは [`Self::permit`] で決める。
    pub(crate) fn allows(&self, target: &BotTarget) -> bool {
        self.running()
            && !lock(&self.exclusions)
                .iter()
                .any(|held| target.held_by(held))
    }

    /// 止まっていなければ、門を取った許可を返す。保護は、続けて [`Self::allows`] で1件ずつ確かめる。
    pub(crate) fn open(&self) -> Option<BotPermit<'_>> {
        let guard = self.enter();
        self.running().then_some(BotPermit { _guard: guard })
    }

    /// `target` に渡してよければ、門を取った許可を返す。
    pub(crate) fn permit(&self, target: &BotTarget) -> Option<BotPermit<'_>> {
        let guard = self.enter();
        self.allows(target).then_some(BotPermit { _guard: guard })
    }
}

/// bot の文を渡す許可。渡し終えたら放す。`bot_deliver` はこれを求める。
pub(crate) struct BotPermit<'a> {
    _guard: RwLockReadGuard<'a, ()>,
}

impl StartPermit for BotGate {
    fn allowed(&self, repos: &[RepoRef]) -> bool {
        self.allows(&BotTarget::of(repos))
    }

    fn acquire<'a>(&'a self, repos: &[RepoRef]) -> Option<Permit<'a>> {
        let permit = self.permit(&BotTarget::of(repos))?;
        Some(Box::new(permit))
    }

    fn acquire_open(&self) -> Option<Permit<'_>> {
        Some(Box::new(self.open()?))
    }

    /// 会話のことは知らない。停止ポートをつなぐときに、知っているもの（`user_run.rs` の `RunPermit`）に替える。
    fn user_may_run(&self, _: &SessionId) -> bool {
        false
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn repo(name: &str) -> RepoRef {
        RepoRef {
            owner: "Example".into(),
            name: name.into(),
        }
    }

    #[test]
    fn what_a_target_may_pass_depends_on_the_phase_and_the_held_scopes() {
        let gate = BotGate::default();
        let (a, b) = (BotTarget::repo(&repo("a")), BotTarget::repo(&repo("b")));
        let both = BotTarget::of(&[repo("a"), repo("b")]);
        // 復元する前と停止中は、何も渡さない。
        for phase in [
            PHASE_UNKNOWN,
            phase_code(BotPhase::Pausing),
            phase_code(BotPhase::Paused),
            phase_code(BotPhase::Resuming),
        ] {
            gate.phase.store(phase, Ordering::SeqCst);
            // 利用者が画面から始める起動も、状態を復元するまでは通さない（#1455）。
            let fence = match phase {
                PHASE_UNKNOWN => Fence::Unknown,
                _ => Fence::Paused,
            };
            assert_eq!(gate.fence(), fence);
            for target in [&a, &both, &BotTarget::NoRepo, &BotTarget::Unknown] {
                assert!(!gate.allows(target) && gate.permit(target).is_none());
            }
        }
        gate.phase
            .store(phase_code(BotPhase::Running), Ordering::SeqCst);
        let verdict = |held: Vec<BotScope>| {
            *lock(&gate.exclusions) = held;
            [&a, &b, &both, &BotTarget::NoRepo, &BotTarget::Unknown]
                .map(|target| gate.permit(target).is_some())
        };
        assert_eq!(verdict(vec![]), [true; 5]);
        // 大文字と小文字は区別しない。
        assert_eq!(
            verdict(vec![scope::repo_all("example/a")]),
            [false, true, false, true, false]
        );
        assert_eq!(verdict(vec![scope::instance_all()]), [false; 5]);
    }
}
