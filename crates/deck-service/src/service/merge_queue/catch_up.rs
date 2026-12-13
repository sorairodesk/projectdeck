//! GitHub の自動マージ（auto-merge）を待つ PR を、merge 先に1本ずつ追いつかせる。
//!
//! merge 先のブランチ保護が「merge 前に最新に追いつく」を求めると、1本 merge されるたびにほかの PR は
//! 古く（`behind`）なり、自動マージは誰かが追いつかせるまで止まる。GitHub のマージキューは個人の
//! アカウントのリポジトリでは使えないので、Deck が「Update branch」を代わりに押す。
//!
//! 一度に追いつかせるのは1本だけにする（Kodiak と同じ考え方。全部を一度に追いつかせると、1本が merge
//! された時点で残りはまた古くなり、CI を無駄に回す）。古い番号から順に見て、
//!
//! - merge できる（`clean` など）か、チェックが走っている PR があれば、それが merge されるのを待つ。
//! - なければ、いちばん古い番号の古くなった PR を1本だけ追いつかせる。チェックが落ちている PR と、
//!   衝突している PR と、`hold` ラベルの PR は飛ばす。
//!
//! 追いつかせた直後はチェックがまだ登録されていないことがあるので、[`GRACE_SECS`] のあいだはその PR を
//! 待つ。失敗した PR は head が変わるまで試さない。設定（`merge_queue` の `catch_up`）を `false` に
//! すれば止まり、GitHub の設定は何も変えていないので元どおりになる。

use std::collections::{HashMap, HashSet};

use deck_sources::{BranchState, QueuePr};

use super::rules::HOLD_LABEL;
use super::*;

/// 追いつかせた PR を、チェックが見えなくても待つ時間。
pub(super) const GRACE_SECS: i64 = 300;

/// 追いつかせの覚え。リポジトリは `owner/name` を小文字にしたもので持つ。
#[derive(Debug, Default)]
pub(super) struct CatchUp {
    /// リポジトリごとの、最後に追いつかせた PR と時刻。
    last: HashMap<String, (u32, Timestamp)>,
    /// 追いつかせに失敗した（リポジトリ, PR, head）。head が変わるまで試さない。
    failed: HashSet<(String, u32, String)>,
}

impl Service {
    /// 自動マージを待つ PR を、merge 先に1本だけ追いつかせる。`open` はこの回に読んだ開いている PR。
    /// GitHub の失敗はログに出すだけにする（キューのほかの処理を止めない）。
    pub(super) fn catch_up(&self, queue: &MergeQueue, config: &QueueRepo, open: &[QueuePr]) {
        if let Err(error) = self.try_catch_up(queue, config, open) {
            eprintln!(
                "deck-service: 追いつかせ {}/{}: {error}",
                config.repo.owner, config.repo.name
            );
        }
    }

    fn try_catch_up(
        &self,
        queue: &MergeQueue,
        config: &QueueRepo,
        open: &[QueuePr],
    ) -> Result<(), SourceError> {
        let key = format!("{}/{}", config.repo.owner, config.repo.name).to_ascii_lowercase();
        let mut waiting: Vec<&QueuePr> = open
            .iter()
            .filter(|pr| {
                pr.auto_merge
                    && pr.state == PrState::Open
                    && !pr.from_fork
                    && pr.base == config.base
                    && !pr.labels.iter().any(|l| l.eq_ignore_ascii_case(HOLD_LABEL))
            })
            .collect();
        waiting.sort_by_key(|pr| pr.number);
        let now = self.clock.now();
        let failed = {
            let mut memory = lock(&queue.catch_up);
            memory.failed.retain(|(repo, number, head)| {
                repo != &key
                    || waiting
                        .iter()
                        .any(|pr| pr.number == *number && &pr.head_sha == head)
            });
            if let Some((number, at)) = memory.last.get(&key)
                && waiting.iter().any(|pr| pr.number == *number)
                && now.unix_secs() - at.unix_secs() < GRACE_SECS
            {
                return Ok(());
            }
            memory.failed.clone()
        };
        let mut next: Option<(u32, String)> = None;
        for pr in waiting {
            let branch = queue.github.branch(&config.repo, pr.number)?;
            match branch.state {
                // merge されるのを待つ。GitHub がまだ計算していない PR も、次の回に見直す。
                BranchState::Mergeable | BranchState::Unknown => return Ok(()),
                BranchState::Blocked => {
                    if queue.github.checks(&config.repo, &branch.head_sha)?.running {
                        return Ok(());
                    }
                }
                BranchState::Behind if next.is_none() => {
                    let tried = failed.contains(&(key.clone(), pr.number, branch.head_sha.clone()));
                    if !tried && !queue.github.checks(&config.repo, &branch.head_sha)?.failed {
                        next = Some((pr.number, branch.head_sha));
                    }
                }
                BranchState::Behind | BranchState::Conflicted => {}
            }
        }
        let Some((number, head)) = next else {
            return Ok(());
        };
        let result = queue.github.update_branch(&config.repo, number, &head);
        let mut memory = lock(&queue.catch_up);
        match result {
            Ok(()) => {
                memory.last.insert(key, (number, now));
                Ok(())
            }
            Err(error) => {
                memory.failed.insert((key, number, head));
                Err(error)
            }
        }
    }
}
