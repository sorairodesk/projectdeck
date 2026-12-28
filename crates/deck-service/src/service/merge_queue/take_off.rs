//! 自動マージとキューのラベルを外す書き込み（#773 の決定5）と、停止中・保護中に外すところ。
//!
//! 外す操作は、遅れて届いても PR が merge されにくくなる向きにしか動かないので、bot の停止中も送る。送れるのは
//! 自動マージとキューのラベルを外すことだけで、ほかの書き込みはしない。外すのは次のとき。
//!
//! - 引き戻す理由（待たせた、読んでいない push、Draft に戻した）ができた件の、自動マージとラベル
//!   （[`super::withdraw`] の `take_off_unfit`）。続きは再開したあとに行う。
//! - merge 先が変わったのに `queue` ラベルが残っている件のラベル。放っておくと、Actions のキューが、承認した
//!   ときと違う merge 先に入れてしまう。
//! - 結果の分からない「自動マージを外す」の送り直し（まだ外れておらず、外す理由が今もあるときだけ）。
//!
//! 件の記録と dot への知らせは変えない。再開したあとの `follow` が、同じ理由で件を終わらせる。
//!
//! merge 先が変わった件では、同じ件と同じ新しい merge 先につき、外すのは1度だけ（[`Service::label_settled`]）。利用者が新しい merge 先の
//! つもりで付け直したラベルを、外し続けないため。判定は台帳で行うので、再起動しても同じ。

use std::collections::{HashMap, HashSet};

use deck_sources::{AutoMerge, BranchState, QueuePr};

use super::super::bot_control::{Tracked, Withdraw, WriteTarget};
use super::*;

/// 一覧にない件を読み直す間隔。GitHub の利用枠は、同じアカウントの `gh` と共有なので抑える。
pub(super) const REREAD_SECS: i64 = 300;

/// 停止中に外すときの覚え。
#[derive(Debug, Default)]
pub(super) struct TakeOffs {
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
    /// 外す操作を送る。送れるのは [`Withdraw`] の2つだけで、ラベルの名前は設定から取る。`follow_up` なら、引き
    /// 戻しの続きがあることを台帳に残す（[`FollowUp::Withdraw`](super::super::bot_control::FollowUp::Withdraw)）。
    pub(super) fn bot_withdraw_write(
        &self,
        queue: &MergeQueue,
        config: &QueueRepo,
        what: Withdraw<'_>,
        pr: &QueuePr,
        follow_up: bool,
    ) -> Tracked {
        let target = WriteTarget {
            follow_up,
            ..queue.write_target(config, pr.number, &pr.head_sha)
        };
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
        if lock(&queue.take_offs).unlabelled.contains(&pair) {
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
                lock(&queue.take_offs).unlabelled.insert(pair);
            }
            Ok(true)
        })();
        match known {
            Ok(true) => true,
            Ok(false) => {
                self.bot_withdraw_write(queue, config, what, pr, false) == Tracked::Applied
            }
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
    pub(super) fn take_off_only(
        &self,
        queue: &MergeQueue,
        config: &QueueRepo,
        open: &mut OpenList<'_>,
    ) -> Result<(), QueueError> {
        if !self.bot_may_withdraw(&config.repo) {
            return Ok(());
        }
        let now = self.clock.now();
        {
            let mut memory = lock(&queue.take_offs);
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
        self.resend_auto_merge_off(queue, config, open, now)?;
        let entries = self.queue_entries()?;
        let waiting: Vec<&MergeQueueEntry> = {
            let memory = lock(&queue.take_offs);
            in_repo(&entries, config)
                .filter(|e| e.state == MergeQueueState::Waiting)
                .filter(|e| !memory.merged.contains(&e.id))
                .collect()
        };
        if waiting.is_empty() && !config.agent_review {
            return Ok(());
        }
        // 一覧は merge 先で絞ってあるので、merge 先の変わった PR は出てこない。
        let open = open.read()?;
        self.take_off_unfit(queue, config, open)?;
        for entry in waiting {
            if !due(lock(&queue.take_offs).read.get(&entry.id)) {
                continue;
            }
            let number = entry.pr.number().0;
            if open
                .iter()
                .any(|pr| pr.number == number && pr.base == entry.base)
            {
                continue;
            }
            lock(&queue.take_offs).read.insert(entry.id.clone(), now);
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
                    lock(&queue.take_offs).merged.insert(entry.id.clone());
                }
                PrState::Open | PrState::Draft if pr.base != entry.base => {
                    self.label_settled(queue, config, entry, &pr);
                }
                _ => {}
            }
        }
        Ok(())
    }

    /// 結果の分からない「自動マージを外す」を、まだ外れておらず、今も外す理由があれば送り直す。理由がなくなって
    /// いれば、送らずに行を閉じる。`Running` の間は、衝突の処理（[`super::conflicts`]）と引き戻し
    /// （[`super::withdraw`]）が今の様子から決め直すので、ここでは停止中と保護中だけを受け持つ。
    fn resend_auto_merge_off(
        &self,
        queue: &MergeQueue,
        config: &QueueRepo,
        open: &mut OpenList<'_>,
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
            let read = lock(&queue.take_offs).auto_merge.get(&id).copied();
            if wait(sent) || read.is_some_and(wait) {
                continue;
            }
            lock(&queue.take_offs).auto_merge.insert(id, now);
            let pr = queue.github.pr(&config.repo, number)?;
            if !matches!(pr.state, PrState::Open | PrState::Draft) || !pr.auto_merge {
                self.auto_merge_seen_off(config, number);
                continue;
            }
            match self.should_be_off(queue, config, &pr, open.read()?)? {
                Some(true) => {
                    let what = Withdraw::AutoMergeOff;
                    if self.bot_withdraw_write(queue, config, what, &pr, false) == Tracked::Applied
                    {
                        open.took_off(number);
                    }
                }
                // 最後に送ってから間隔があいているので、待たずに閉じる。
                Some(false) => {
                    let _ = self.auto_merge_off_over(config, &pr);
                }
                None => {}
            }
        }
        Ok(())
    }

    /// 自動マージの有効な `pr` を、Deck が今も外すべきか。引き戻す理由があるか、衝突していれば外す。GitHub が衝突を
    /// まだ計算していなければ `None`。
    fn should_be_off(
        &self,
        queue: &MergeQueue,
        config: &QueueRepo,
        pr: &QueuePr,
        open: &[QueuePr],
    ) -> Result<Option<bool>, QueueError> {
        let state = lock(&self.inner).store.state()?;
        let waiting = in_repo(&state.merge_queue, config)
            .find(|e| e.state == MergeQueueState::Waiting && e.pr.number().0 == pr.number);
        let withdrawn = match waiting {
            Some(entry) => {
                let review =
                    super::withdraw::entered_by(&state, entry).filter(|_| config.agent_review);
                self.unfit(queue, config, &state, review, pr, open)?
                    .is_some()
            }
            None => {
                config.agent_review && super::withdraw::withheld(queue, &state, config, pr, open)
            }
        };
        if withdrawn {
            return Ok(Some(true));
        }
        if !super::conflicts::has_label(pr, super::conflicts::CONFLICT_LABEL) {
            return Ok(Some(false));
        }
        Ok(match queue.github.branch(&config.repo, pr.number)?.state {
            BranchState::Conflicted => Some(true),
            BranchState::Unknown => None,
            _ => Some(false),
        })
    }

    /// `pr` の自動マージを外すのをやめた（外す理由がなくなったか、もう外れている）。結果の分からない「外す」の行を
    /// 閉じて `true`。閉じないと、停止中に送り直してしまう。
    ///
    /// まだ有効で、最後に送ってから [`REREAD_SECS`] たっていなければ、閉じずに `false` を返す。前の要求が遅れて
    /// 届くと外れるので、呼ぶ側は続きを残して待ち、外れたら付け直す。それより遅く届いた分には気づけない。
    #[must_use]
    pub(super) fn auto_merge_off_over(&self, config: &QueueRepo, pr: &QueuePr) -> bool {
        if !pr.auto_merge {
            self.auto_merge_seen_off(config, pr.number);
            return true;
        }
        if self.auto_merge_off_may_land(config, pr.number) {
            return false;
        }
        if let Err(error) = self.bot_withdraw_drop(&config.repo, pr.number) {
            eprintln!(
                "deck-service: 外すのをやめたのを台帳に書けない: {}",
                error.message
            );
        }
        true
    }

    /// 結果の分からない「自動マージを外す」を最後に送ってから、[`REREAD_SECS`] たっていないか。台帳を読めなければ、
    /// 待つ側にする。
    pub(super) fn auto_merge_off_may_land(&self, config: &QueueRepo, number: u32) -> bool {
        let now = self.clock.now().unix_secs();
        self.bot_open_auto_merge_off(&config.repo)
            .map_or(true, |open| {
                open.iter()
                    .any(|(pr, sent)| *pr == number && now - sent.unix_secs() < REREAD_SECS)
            })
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

/// 停止中と保護中の1回分の、開いている PR の一覧。要るときに1度だけ読む。
pub(super) struct OpenList<'a> {
    queue: &'a MergeQueue,
    config: &'a QueueRepo,
    read: Option<Vec<QueuePr>>,
}

impl<'a> OpenList<'a> {
    pub(super) fn new(queue: &'a MergeQueue, config: &'a QueueRepo) -> Self {
        Self {
            queue,
            config,
            read: None,
        }
    }

    pub(super) fn read(&mut self) -> Result<&[QueuePr], SourceError> {
        if self.read.is_none() {
            let config = self.config;
            let mut open = self.queue.github.open_prs(&config.repo, &config.base)?;
            open.retain(|pr| pr.base == config.base);
            self.read = Some(open);
        }
        Ok(self.read.as_deref().unwrap_or_default())
    }

    /// `number` の自動マージを外した。読んだ一覧にも反映し、この回にもう1度外さない。
    fn took_off(&mut self, number: u32) {
        for pr in self.read.iter_mut().flatten() {
            pr.auto_merge &= pr.number != number;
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
            follow_up: false,
        }
    }
}

/// 反映されなかったか、結果の分からない書き込みをログに残す。
pub(super) fn log_write(config: &QueueRepo, number: u32, what: &str, result: &Tracked) {
    let (kind, why) = match result {
        Tracked::NotSent(why) | Tracked::Unreached(why) => ("反映されなかった", why),
        Tracked::Indeterminate(why) => ("結果が分からない", why),
        Tracked::Applied | Tracked::Accepted | Tracked::Held => return,
    };
    eprintln!(
        "deck-service: {what} {}/{}#{number}: {kind}: {why}",
        config.repo.owner, config.repo.name
    );
}
