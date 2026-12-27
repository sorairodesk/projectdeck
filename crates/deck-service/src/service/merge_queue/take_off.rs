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
//!
//! 一覧を読めない、外すのを断られたなどで済まなかったことは、済むまで覚えて停止の状態に出す
//! （[`Service::queue_not_withdrawn`]）。覚えはメモリだけに持つので、再起動のあとは、最初の見直しが済むまで
//! 「まだ確かめていない」になる。

use std::collections::{BTreeMap, HashMap, HashSet};

use deck_api::BotNotWithdrawnView;
use deck_sources::{AutoMerge, BranchState, QueuePr};

use super::super::bot_control::{Tracked, Withdraw, WriteTarget};
use super::catch_up::rate_limited;
use super::conflicts::repo_name;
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
    /// リポジトリごとの、最後の見直しで済まなかったこと。この世代でまだ見直していなければ、ない。
    left: HashMap<String, Round>,
    /// 今の見直しで済まなかったこと。見直しの外では `None`。
    round: Option<Round>,
}

/// 1回の見直しで済まなかったこと。鍵は PR の番号で、PR の一覧を確かめられなかったことは `None`。
type Round = BTreeMap<Option<u32>, Left>;

/// 済まなかったこと1件。自動マージもラベルも外し残していなければ、読めなかった。
#[derive(Debug, Clone)]
struct Left {
    since: Timestamp,
    /// 何のせいか（[`cause`]）。前に送った操作の結果を待っているだけなら `None`。
    why: Option<String>,
    auto_merge: bool,
    label: bool,
    draft: bool,
}

impl Left {
    fn new(since: Timestamp, why: Option<String>) -> Self {
        Self {
            since,
            why,
            auto_merge: false,
            label: false,
            draft: false,
        }
    }

    fn view(&self, repo: &str, pr: Option<u32>) -> BotNotWithdrawnView {
        let still_on = match (self.auto_merge, self.label) {
            (true, true) => "自動マージは有効なままで、キューのラベルも残っている",
            (true, false) => "自動マージは有効なまま",
            (false, _) => "キューのラベルが残っている",
        };
        let detail = match &self.why {
            None => format!("外す操作の結果を待っていて、最後に見たときは、{still_on}"),
            Some(why) if pr.is_none() => format!("{why}で、キューの PR を確かめられない"),
            Some(why) if self.auto_merge || self.label => format!("{why}で外せず、{still_on}"),
            Some(why) => format!("{why}で、今の様子を確かめられない"),
        };
        let risk = match pr {
            None => "引き戻すはずの PR が merge されることがある",
            Some(_) if self.auto_merge => "検査が通ると merge されることがある",
            Some(_) => "merge されることがある",
        };
        let note = match self.draft {
            true => "Draft の間は merge されない。外せるまで、Ready に戻さない".into(),
            false => format!("{risk}。確実に止めるには、GitHub で Draft に戻す"),
        };
        BotNotWithdrawnView {
            repo: repo.into(),
            pr,
            detail,
            note,
            since: Some(self.since),
        }
    }
}

/// 止めているリポジトリの、merge を止められたと確かめられていないもの。
pub(in crate::service) struct NotWithdrawn {
    pub view: BotNotWithdrawnView,
    /// 外す操作が済んでいないもの：自動マージと、キューのラベル。
    pub auto_merge: bool,
    pub label: bool,
}

/// GitHub の失敗 `why` を、見せる文にする。GraphQL の利用制限には HTTP の番号が付かない。
fn cause(why: &str) -> String {
    let graphql = !why.contains("HTTP ") && why.to_ascii_lowercase().contains("rate limit");
    match rate_limited(why) || graphql {
        true => "GitHub の利用制限".into(),
        false => format!("GitHub のエラー（{why}）"),
    }
}

impl TakeOffs {
    /// 外す操作 `what` の結果を、今の見直しに入れる。
    fn note_write(
        &mut self,
        repo: &str,
        pr: &QueuePr,
        what: Withdraw<'_>,
        result: &Tracked,
        now: Timestamp,
    ) {
        let Some(round) = &mut self.round else {
            return;
        };
        let number = Some(pr.number);
        let auto_merge = matches!(what, Withdraw::AutoMergeOff);
        let why = match result {
            Tracked::NotSent(why) | Tracked::Unreached(why) => Some(cause(why)),
            // 前の送信の結果を待つ間は送り直さない。`pr` は今読んだ様子なので、まだ外れていない。送り直しを
            // 断られていれば、そのわけを残す。
            Tracked::Held => {
                let before = self.left.get(repo).and_then(|round| round.get(&number));
                before
                    .filter(|b| if auto_merge { b.auto_merge } else { b.label })
                    .and_then(|b| b.why.clone())
            }
            // 外れていれば、次の見直しで消える。
            Tracked::Indeterminate(_) => None,
            Tracked::Applied | Tracked::Accepted => return,
        };
        let left = round.entry(number).or_insert_with(|| Left::new(now, why));
        left.auto_merge |= auto_merge;
        left.label |= !auto_merge;
        left.draft = pr.state == PrState::Draft;
    }

    /// 今の見直しで、`number` を読めなかった。
    fn note_unread(&mut self, number: u32, why: &str, now: Timestamp) {
        if let Some(round) = &mut self.round {
            let left = round.entry(Some(number));
            left.or_insert_with(|| Left::new(now, Some(cause(why))));
        }
    }

    /// 今の見直しでは、`number` をまだ読み直さない。前に済まなかったことは残す。
    fn keep_left(&mut self, repo: &str, number: u32) {
        let before = self.left.get(repo).and_then(|r| r.get(&Some(number)));
        if let (Some(before), Some(round)) = (before, &mut self.round) {
            let left = round.entry(Some(number));
            left.or_insert_with(|| before.clone());
        }
    }

    /// 見直しを終える。`failed` は、途中で終わったわけ。前から続いていることは、始まりの時刻を引き継ぐ。
    fn finish_round(&mut self, repo: String, failed: Option<String>, now: Timestamp) {
        let mut round = self.round.take().unwrap_or_default();
        let before = self.left.remove(&repo).unwrap_or_default();
        if let Some(why) = failed {
            round.insert(None, Left::new(now, Some(why)));
            // 片付いたかを確かめられていないので、前に分かった PR も残す。
            for (pr, left) in &before {
                round.entry(*pr).or_insert_with(|| left.clone());
            }
        }
        for (pr, left) in &mut round {
            if let Some(before) = before.get(pr) {
                left.since = before.since;
            }
        }
        self.left.insert(repo, round);
    }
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
        let now = self.clock.now();
        lock(&queue.take_offs).note_write(&repo_name(config), pr, what, &result, now);
        result
    }

    /// 止めている（`fenced`）リポジトリで、merge を止められたと確かめられていないもの。`generation` は今の世代。
    /// 停止の操作の途中でも呼ばれるので、`queue_lock` は取らない。
    pub(in crate::service) fn queue_not_withdrawn(
        &self,
        generation: u64,
        fenced: impl Fn(&RepoRef) -> bool,
    ) -> Vec<NotWithdrawn> {
        let Some(queue) = self.merge_queue.get() else {
            return Vec::new();
        };
        let memory = lock(&queue.take_offs);
        let mut views = Vec::new();
        for config in queue.repos.iter().filter(|config| fenced(&config.repo)) {
            let repo = repo_name(config);
            match memory.left.get(&repo) {
                Some(round) if memory.generation == Some(generation) => {
                    views.extend(round.iter().map(|(pr, left)| NotWithdrawn {
                        view: left.view(&repo, *pr),
                        auto_merge: left.auto_merge,
                        label: left.label,
                    }));
                }
                _ => views.push(NotWithdrawn {
                    view: BotNotWithdrawnView {
                        repo,
                        pr: None,
                        detail: "止めたか Deck を起動した直後で、まだ PR を確かめていない".into(),
                        note: "次の見直し（30秒ごと）で確かめる。急ぐなら、止めたい PR を GitHub で Draft に戻す"
                            .into(),
                        since: None,
                    },
                    auto_merge: false,
                    label: false,
                }),
            }
        }
        views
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

    /// 停止中（途中と、再開の途中を含む）と保護中のリポジトリで、外す操作だけを行う。GitHub の失敗はログと停止の
    /// 状態に出し、間をあけて見直す。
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
                memory.left.clear();
            }
            memory.round = Some(Round::new());
        }
        let result = self.take_off_round(queue, config, open, now);
        let failed = result.as_ref().err().map(|error| match error {
            QueueError::Source(error) => cause(&error.to_string()),
            QueueError::Store(error) => format!("Deck の保存先のエラー（{error}）"),
        });
        lock(&queue.take_offs).finish_round(repo_name(config), failed, now);
        result
    }

    /// [`Self::take_off_only`] の1回の見直し。
    fn take_off_round(
        &self,
        queue: &MergeQueue,
        config: &QueueRepo,
        open: &mut OpenList<'_>,
        now: Timestamp,
    ) -> Result<(), QueueError> {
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
            let number = entry.pr.number().0;
            if open
                .iter()
                .any(|pr| pr.number == number && pr.base == entry.base)
            {
                continue;
            }
            if !due(lock(&queue.take_offs).read.get(&entry.id)) {
                lock(&queue.take_offs).keep_left(&repo_name(config), number);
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
                    lock(&queue.take_offs).note_unread(number, &error.to_string(), now);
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
