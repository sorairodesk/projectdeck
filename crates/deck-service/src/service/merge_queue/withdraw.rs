//! 自動マージとキューのラベルを外す書き込み（#773 の決定5）と、停止中・保護中に外すところ。
//!
//! 外す操作は、遅れて届いても PR が merge されにくくなる向きにしか動かないので、bot の停止中も送る。停止中に
//! 送るのは次の2つだけで、ほかの書き込みはしない。
//!
//! - merge 先が変わったのに `queue` ラベルが残っている件のラベル。放っておくと、Actions のキューが、承認した
//!   ときと違う merge 先に入れてしまう。
//! - 停止の前に送って結果の分からない「自動マージを外す」の送り直し（まだ外れていないときだけ）。
//!
//! 件の記録と dot への知らせは変えない。再開したあとの `follow` が、同じ理由で件を終わらせる。
//!
//! 同じ件と同じ新しい merge 先につき、外すのは1度だけ（[`Service::label_settled`]）。利用者が新しい merge 先の
//! つもりで付け直したラベルを、外し続けないため。判定は台帳で行うので、再起動しても同じ。

use std::collections::{HashMap, HashSet};

use deck_sources::{AutoMerge, QueuePr};

use super::super::bot_control::{Tracked, Withdraw, WriteTarget};
use super::*;

/// 一覧にない件を読み直す間隔。GitHub の利用枠は、同じアカウントの `gh` と共有なので抑える。
pub(super) const REREAD_SECS: i64 = 300;

/// 停止中に外すときの覚え。
#[derive(Debug, Default)]
pub(super) struct Withdrawals {
    /// 下の時刻を覚えたときの世代。停止・再開で変わったら、1回目はすぐ読む。
    generation: Option<u64>,
    /// merge 済みと分かった件。もう読まない。
    merged: HashSet<MergeQueueEntryId>,
    /// 件を最後に読んだ時刻。
    read: HashMap<MergeQueueEntryId, Timestamp>,
    /// 自動マージを外し直すかを、最後に見た時刻（リポジトリと PR）。
    auto_merge: HashMap<(String, u32), Timestamp>,
    /// 外す前からラベルがなかった（件, merge 先）。あとで付いたラベルは利用者のものなので、外さない。
    unlabelled: HashSet<(MergeQueueEntryId, String)>,
}

impl Service {
    /// 外す操作を送る。送れるのは [`Withdraw`] の2つだけで、ラベルの名前は設定から取る。
    pub(super) fn bot_withdraw_write(
        &self,
        queue: &MergeQueue,
        config: &QueueRepo,
        what: Withdraw<'_>,
        pr: &QueuePr,
    ) -> Tracked {
        let target = queue.write_target(config, pr.number, &pr.head_sha);
        let result = self.bot_withdraw_begin(what, &target, || match what {
            Withdraw::AutoMergeOff => {
                queue
                    .github
                    .set_auto_merge(&config.repo, pr.number, AutoMerge::Off)
            }
            Withdraw::QueueLabelOff { .. } => {
                queue
                    .github
                    .remove_label(&config.repo, pr.number, &config.label)
            }
        });
        log_write(config, pr.number, "外す操作", &result);
        result
    }

    /// merge 先が変わった件 `entry` のキューのラベルを外し、もう触らなくてよくなったら `true`。
    ///
    /// 前に外してあるか、外す前から付いていなければ、今ラベルがあっても触らない。
    pub(super) fn label_settled(
        &self,
        queue: &MergeQueue,
        config: &QueueRepo,
        entry: &MergeQueueEntry,
        pr: &QueuePr,
    ) -> bool {
        let what = Withdraw::QueueLabelOff {
            entry: &entry.id.0,
            base: &pr.base,
        };
        let pair = (entry.id.clone(), pr.base.clone());
        if lock(&queue.withdrawals).unlabelled.contains(&pair) {
            return true;
        }
        let known = (|| {
            if self.bot_label_withdrawn(&config.repo, pr.number, &entry.id.0, &pr.base)? {
                return Ok(true);
            }
            if pr.labels.contains(&config.label) {
                return Ok(false);
            }
            if !self.bot_withdraw_seen_gone(what, &config.repo, pr.number)? {
                lock(&queue.withdrawals).unlabelled.insert(pair);
            }
            Ok(true)
        })();
        match known {
            Ok(true) => true,
            Ok(false) => self.bot_withdraw_write(queue, config, what, pr) == Tracked::Applied,
            Err(error) => {
                let error: ApiError = error;
                eprintln!(
                    "deck-service: 外したかを台帳で確かめられない: {}",
                    error.message
                );
                false
            }
        }
    }

    /// 停止中（途中と、再開の途中を含む）と保護中のリポジトリで、外す操作だけを行う。GitHub の失敗はログに
    /// 出し、間をあけて見直す。
    pub(super) fn withdraw_only(
        &self,
        queue: &MergeQueue,
        config: &QueueRepo,
    ) -> Result<(), QueueError> {
        if !self.bot_may_withdraw(&config.repo) {
            return Ok(());
        }
        let now = self.clock.now();
        {
            let mut memory = lock(&queue.withdrawals);
            let generation = Some(self.bot_generation());
            if memory.generation != generation {
                memory.generation = generation;
                memory.read.clear();
                memory.auto_merge.clear();
            }
        }
        let due = |at: Option<&Timestamp>| {
            at.is_none_or(|at| now.unix_secs() - at.unix_secs() >= REREAD_SECS)
        };
        self.resend_auto_merge_off(queue, config, now)?;
        let entries = self.queue_entries()?;
        let waiting: Vec<&MergeQueueEntry> = {
            let memory = lock(&queue.withdrawals);
            in_repo(&entries, config)
                .filter(|e| e.state == MergeQueueState::Waiting)
                .filter(|e| !memory.merged.contains(&e.id) && due(memory.read.get(&e.id)))
                .collect()
        };
        if waiting.is_empty() {
            return Ok(());
        }
        // 一覧は merge 先で絞ってあるので、merge 先の変わった PR は出てこない。
        let open = queue.github.open_prs(&config.repo, &config.base)?;
        for entry in waiting {
            let number = entry.pr.number().0;
            if open
                .iter()
                .any(|pr| pr.number == number && pr.base == entry.base)
            {
                continue;
            }
            lock(&queue.withdrawals).read.insert(entry.id.clone(), now);
            let pr = match queue.github.pr(&config.repo, number) {
                Ok(pr) => pr,
                Err(error) => {
                    eprintln!(
                        "deck-service: 停止中の見直しで {}/{}#{number} を読めない: {error}",
                        config.repo.owner, config.repo.name
                    );
                    continue;
                }
            };
            match pr.state {
                PrState::Merged => {
                    lock(&queue.withdrawals).merged.insert(entry.id.clone());
                }
                PrState::Open | PrState::Draft if pr.base != entry.base => {
                    self.label_settled(queue, config, entry, &pr);
                }
                _ => {}
            }
        }
        Ok(())
    }

    /// 結果の分からない「自動マージを外す」を、まだ外れていなければ送り直す。`Running` の間は、衝突の処理
    /// （[`super::conflicts`]）が今の様子から決め直すので、ここでは停止中と保護中だけを受け持つ。
    fn resend_auto_merge_off(
        &self,
        queue: &MergeQueue,
        config: &QueueRepo,
        now: Timestamp,
    ) -> Result<(), QueueError> {
        let pending = match self.bot_open_auto_merge_off(&config.repo) {
            Ok(pending) => pending,
            Err(error) => {
                eprintln!("deck-service: 外部発行台帳を読めない: {}", error.message);
                return Ok(());
            }
        };
        for (number, sent) in pending {
            let id = (
                format!("{}/{}", config.repo.owner, config.repo.name),
                number,
            );
            let wait = |at: Timestamp| now.unix_secs() - at.unix_secs() < REREAD_SECS;
            let read = lock(&queue.withdrawals).auto_merge.get(&id).copied();
            if wait(sent) || read.is_some_and(wait) {
                continue;
            }
            lock(&queue.withdrawals).auto_merge.insert(id, now);
            let pr = queue.github.pr(&config.repo, number)?;
            let open = matches!(pr.state, PrState::Open | PrState::Draft);
            if open && pr.auto_merge {
                self.bot_withdraw_write(queue, config, Withdraw::AutoMergeOff, &pr);
            } else {
                self.auto_merge_seen_off(config, number);
            }
        }
        Ok(())
    }

    /// 自動マージが外れているのを見た。結果の分からなかった「外す」の行があれば閉じる。
    pub(super) fn auto_merge_seen_off(&self, config: &QueueRepo, number: u32) {
        if let Err(error) =
            self.bot_withdraw_seen_gone(Withdraw::AutoMergeOff, &config.repo, number)
        {
            eprintln!(
                "deck-service: 外れているのを台帳に書けない: {}",
                error.message
            );
        }
    }
}

impl MergeQueue {
    /// この回に許された書き込みの対象。
    pub(super) fn write_target<'a>(
        &self,
        config: &'a QueueRepo,
        number: u32,
        head: &'a str,
    ) -> WriteTarget<'a> {
        WriteTarget {
            repo: &config.repo,
            pr: number,
            head,
            base: &config.base,
            permit: self.permit.load(Ordering::SeqCst),
        }
    }
}

/// 反映されなかったか、結果の分からない書き込みをログに残す。
pub(super) fn log_write(config: &QueueRepo, number: u32, what: &str, result: &Tracked) {
    let (kind, why) = match result {
        Tracked::NotSent(why) => ("反映されなかった", why),
        Tracked::Indeterminate(why) => ("結果が分からない", why),
        Tracked::Applied | Tracked::Accepted | Tracked::Held => return,
    };
    eprintln!(
        "deck-service: {what} {}/{}#{number}: {kind}: {why}",
        config.repo.owner, config.repo.name
    );
}
