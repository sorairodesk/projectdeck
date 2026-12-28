//! 自動マージを待つ PR が merge 先と衝突したら、自動マージを外して書いているセッションに知らせ、衝突が
//! 解けたら自動マージを付け直す（#93。Kodiak の `notify_on_conflict` と同じ考え方）。
//!
//! - 見つけるのは、追いつかせ（[`super::catch_up`]）が自動マージを待つ PR を順に読むとき。衝突している
//!   （`dirty`）PR は、[`CONFLICT_LABEL`] を付けてから自動マージを外す。ラベルが「Deck が外した」印で、
//!   人にも見える。この順にするのは、途中で止まっても続きから行えるようにするため（ラベルだけなら自動マージ
//!   がまだ有効なので、次の回もここの対象になる。外れていれば、ラベルがあるので復帰の対象になる）。
//! - 外したと確かめられないまま外れていた PR は、復帰を見るときに衝突を記録して知らせる。
//! - 知らせは、CI の失敗と同じ仕組み（[`super::notices`]）で、その PR を書いている作業セッションに送る。
//!   見つからなければ企画の dot に回す。知らせたことはその仕組みがファイルに残すので、再起動しても、ふつうは
//!   同じ head について送り直さない。
//! - ラベルの付いた PR は、head が変わったとき（同じ head なら [`Retry`] の間隔ごと）に読み直し、衝突が
//!   解けていれば自動マージを付け直してからラベルを外す。人がラベルを外した PR には、もう手を出さない。
//!   保留（`hold`・`WIP:`）の PR、Draft、引き戻した PR（[`super::withdraw`]）は付け直さない。
//! - もう merge できる PR では、`merge:held` を付け外しして `auto-merge.yml` に任せる
//!   （[`Service::turn_on`]）。外すのに失敗するか停止したら、あとの回に外し直す。自分が付けた印であることは
//!   台帳に残すので、再起動しても分かる。
//!
//! 自動マージの付け外しは GitHub の GraphQL（`enablePullRequestAutoMerge`・`disablePullRequestAutoMerge`）
//! で、方法は `.github/workflows/auto-merge.yml` と同じ squash にする。追いつかせ（`catch_up`）を止めると、
//! これも止まる。

use std::collections::{HashMap, HashSet};

use deck_sources::{BranchState, QueuePr, SourceError};

use super::super::bot_control::{FollowUp, Tracked, Withdraw, WriteOp};
use super::notices::{NoticeTarget, PR_NOTICE, PrNotice, clip, data_block, repo_key};
use super::rules::declared_hold;
use super::take_off::log_write;
use super::withdraw::{Retry, held, log_refused};
use super::*;

/// Deck が衝突で自動マージを外した PR に付けるラベル。
pub(crate) const CONFLICT_LABEL: &str = "merge:conflict";

/// 知らせる衝突の1件。
#[derive(Debug, Clone)]
struct Conflict {
    project: ProjectId,
    pr: GitHubItem,
    title: String,
    head: String,
    base: String,
    /// 結果の分からない自動マージの有効化が残り、遅れて入り得る。「外した」とは言えない。
    late: bool,
}

/// 衝突の覚え。
#[derive(Debug, Default)]
pub(super) struct Conflicts {
    /// 自動マージを外した PR（リポジトリと番号）ごとの、知らせる衝突。
    found: HashMap<(String, u32), Conflict>,
    /// ラベルの付いた PR を最後に読んだ head と、次に読む・頼むまでの間隔。
    checked: HashMap<(String, u32), (String, Retry)>,
    /// 衝突が解けて `merge:held` を付け外ししている途中の PR。付いたまま残っていれば、外し直す。
    letting_go: HashSet<(String, u32)>,
}

pub(super) fn has_label(pr: &QueuePr, name: &str) -> bool {
    pr.labels.iter().any(|l| l.eq_ignore_ascii_case(name))
}

pub(super) fn repo_name(config: &QueueRepo) -> String {
    format!("{}/{}", config.repo.owner, config.repo.name).to_ascii_lowercase()
}

/// 衝突のときに Deck がしたことの文。
fn done(late: bool) -> String {
    match late {
        false => format!("Deck が自動マージを外し、`{CONFLICT_LABEL}` ラベルを付けました。"),
        true => format!(
            "Deck が `{CONFLICT_LABEL}` ラベルを付け、自動マージを外す操作をしました。ただし、前に送った\
             自動マージの有効化の結果が分からないので、遅れて自動マージが入り得ます（確実に止めるには、PR を \
             Draft に戻します）。"
        ),
    }
}

impl MergeQueue {
    /// 衝突のラベルの付いた PR を、間隔を待たずに読み直す。断られた回数は残す。
    pub(super) fn check_conflict_now(&self, config: &QueueRepo, number: u32) {
        let id = (repo_name(config), number);
        if let Some((_, retry)) = lock(&self.conflicts).checked.get_mut(&id) {
            *retry = retry.read_now();
        }
    }
}

impl Service {
    /// 衝突している `pr`（head は `head`）にラベルを付け、自動マージを外して、知らせる衝突に足す。どれかを
    /// 確かめられなければ `false` を返してやめ、次の回に足りない分だけを行う。
    pub(super) fn withdraw_conflicted(
        &self,
        queue: &MergeQueue,
        config: &QueueRepo,
        pr: &QueuePr,
        head: &str,
    ) -> bool {
        queue.forget_asked(config, pr.number);
        // 印を先に付ける。逆だと、あいだで失敗したときに、直っても自動マージを付け直せない。
        if !has_label(pr, CONFLICT_LABEL)
            && self.write_conflict_label(queue, config, pr, true) != Tracked::Applied
        {
            return false;
        }
        // 外す操作は停止中も通るが、ここで外すのは `Running` のときだけにする（続きは再開後に行う）。
        if !self.bot_repo_writable(&config.repo) {
            return false;
        }
        if pr.auto_merge
            && self.bot_withdraw_write(queue, config, Withdraw::AutoMergeOff, pr, false)
                != Tracked::Applied
        {
            return false;
        }
        self.note_conflict(queue, config, pr, head);
        true
    }

    fn write_conflict_label(
        &self,
        queue: &MergeQueue,
        config: &QueueRepo,
        pr: &QueuePr,
        add: bool,
    ) -> Tracked {
        let target = queue.write_target(config, pr.number, &pr.head_sha);
        let result = self.bot_tracked_write(WriteOp::ConflictLabel { add }, &target, || {
            let github = &queue.github;
            match add {
                true => github.add_label(&config.repo, pr.number, CONFLICT_LABEL),
                false => github.remove_label(&config.repo, pr.number, CONFLICT_LABEL),
            }
        });
        log_write(config, pr.number, "衝突のラベル", &result);
        result
    }

    /// `number` の PR に残っている `merge:held` を、付け外しの途中のものとして外さない（止めるために使う）。
    pub(super) fn keep_held(&self, queue: &MergeQueue, config: &QueueRepo, number: u32) {
        lock(&queue.conflicts)
            .letting_go
            .remove(&(repo_name(config), number));
        self.bot_follow_up_done(&config.repo, number, FollowUp::LetGo);
    }

    /// 知らせる衝突に足す。
    fn note_conflict(&self, queue: &MergeQueue, config: &QueueRepo, pr: &QueuePr, head: &str) {
        let conflict = Conflict {
            project: config.project.clone(),
            pr: GitHubItem::new(config.repo.clone(), IssueNumber(pr.number)),
            title: pr.title.clone(),
            head: head.to_owned(),
            base: config.base.clone(),
            late: self.bot_auto_merge_may_arrive(&config.repo, pr.number),
        };
        lock(&queue.conflicts)
            .found
            .insert((repo_name(config), pr.number), conflict);
    }

    /// [`CONFLICT_LABEL`] の付いた PR のうち、衝突が解けたものの自動マージを付け直し、ラベルを外す。
    /// `unfinished` は、この回に引き戻しか入れ直しを終えられなかった PR。まだ入れてはいけない PR
    /// （[`super::withdraw::not_yet`]）は、衝突が解けても付け直さない。GitHub の失敗はログに出すだけにする。
    pub(super) fn restore_resolved(
        &self,
        queue: &MergeQueue,
        config: &QueueRepo,
        open: &[QueuePr],
        unfinished: &[u32],
    ) -> Result<(), StoreError> {
        let key = repo_name(config);
        let labelled: Vec<&QueuePr> = open
            .iter()
            .filter(|pr| has_label(pr, CONFLICT_LABEL) && pr.base == config.base)
            .collect();
        // 付け外しの途中で起動し直した PR も、台帳から思い出す。
        let going = match self.bot_follow_ups(&config.repo, FollowUp::LetGo) {
            Ok(going) => going,
            Err(error) => {
                eprintln!("deck-service: 外部発行台帳を読めない: {}", error.message);
                return Ok(());
            }
        };
        {
            let mut memory = lock(&queue.conflicts);
            memory
                .letting_go
                .extend(going.iter().map(|number| (key.clone(), *number)));
            let still = |(repo, number): &(String, u32)| {
                repo != &key || labelled.iter().any(|pr| pr.number == *number)
            };
            memory.found.retain(|k, _| still(k));
            memory.checked.retain(|k, _| still(k));
            // Draft に戻った PR の印は、読み直して入れるときに要る（[`super::review`]）。
            memory.letting_go.retain(|k| {
                let draft = |pr: &&QueuePr| pr.number == k.1 && pr.state == PrState::Draft;
                still(k) && !(k.0 == key && labelled.iter().any(draft))
            });
        }
        for number in going {
            let still = lock(&queue.conflicts)
                .letting_go
                .contains(&(key.clone(), number));
            if !still {
                self.bot_follow_up_done(&config.repo, number, FollowUp::LetGo);
            }
        }
        if labelled.is_empty() {
            return Ok(());
        }
        let now = self.clock.now();
        let state = lock(&self.inner).store.state()?;
        for pr in labelled {
            if pr.from_fork || pr.state != PrState::Open || declared_hold(pr).is_some() {
                continue;
            }
            // 引き戻しか入れ直しを終えられなかった PR の自動マージは、ここで決めない。
            if unfinished.contains(&pr.number) {
                continue;
            }
            let id = (key.clone(), pr.number);
            // Deck が止めている PR は、付け直すかを決めず、衝突しているかだけを見る。
            let stopped;
            {
                let memory = lock(&queue.conflicts);
                stopped = held(pr) && !memory.letting_go.contains(&id);
                // 入れ直した件は [`Service::release_returned`] が見る。利用者が入れて外した PR は知らせない。
                if stopped && super::withdraw::not_ours(&state, config, pr) {
                    continue;
                }
                if let Some((head, retry)) = memory.checked.get(&id)
                    && head == &pr.head_sha
                    && !retry.due(now)
                {
                    continue;
                }
            }
            let not_yet = stopped || super::withdraw::not_yet(queue, &state, config, pr, open);
            if let Err(error) = self.restore_one(queue, config, pr, &id, not_yet, now) {
                eprintln!(
                    "deck-service: 衝突の解けた {}#{} の自動マージを戻せない: {error}",
                    key, pr.number
                );
            }
        }
        Ok(())
    }

    /// 1つの PR を [`Self::restore_resolved`] のとおりに進める。今の head が、この回に読んだ一覧の head と
    /// 違えば、何もしない（次の回に、その head で決める）。`not_yet` なら、まだ衝突しているかだけを見る。
    fn restore_one(
        &self,
        queue: &MergeQueue,
        config: &QueueRepo,
        pr: &QueuePr,
        id: &(String, u32),
        not_yet: bool,
        now: Timestamp,
    ) -> Result<(), SourceError> {
        let branch = queue.github.branch(&config.repo, pr.number)?;
        if branch.head_sha != pr.head_sha {
            return Ok(());
        }
        let before = lock(&queue.conflicts)
            .checked
            .get(id)
            .filter(|(head, _)| head == &branch.head_sha)
            .map(|(_, retry)| *retry);
        let conflicted = matches!(branch.state, BranchState::Conflicted | BranchState::Unknown);
        if not_yet && !conflicted {
            // もう衝突していないので、知らせる衝突から外す。また衝突したら、知らせ直す。
            let again = (branch.head_sha, Retry::read(before, now));
            let mut memory = lock(&queue.conflicts);
            memory.checked.insert(id.clone(), again);
            memory.found.remove(id);
            return Ok(());
        }
        match branch.state {
            BranchState::Conflicted | BranchState::Unknown if pr.auto_merge => {}
            // 外れていたか、衝突が解けて外す理由がなくなった。
            _ if !self.auto_merge_off_over(config, pr) => return Ok(()),
            _ => {}
        }
        // 外す操作の結果が分からず、実は外れていた（または記録の前に止まった）PR。
        let noted = lock(&queue.conflicts).found.contains_key(id);
        if branch.state == BranchState::Conflicted && !pr.auto_merge && !noted {
            self.note_conflict(queue, config, pr, &branch.head_sha);
        }
        let again = match branch.state {
            BranchState::Conflicted | BranchState::Unknown => Some(Retry::read(before, now)),
            // 外したつもりで、まだ有効なまま（外す前に止まった）。
            _ if pr.auto_merge && !held(pr) => None,
            BranchState::Mergeable => {
                lock(&queue.conflicts).letting_go.insert(id.clone());
                if self.turn_on(queue, config, pr, branch.state, true) != Tracked::Applied {
                    return Ok(());
                }
                self.keep_held(queue, config, pr.number);
                None
            }
            BranchState::Blocked | BranchState::Behind => {
                // 前の回に外せなかった印。
                if held(pr) {
                    if self.write_held(queue, config, pr, false, false) != Tracked::Applied {
                        return Ok(());
                    }
                    self.keep_held(queue, config, pr.number);
                }
                match before.is_none_or(|retry| retry.may_ask(now)) {
                    false => Some(Retry::read(before, now)),
                    true => match self.turn_on(queue, config, pr, branch.state, false) {
                        Tracked::Applied => None,
                        // 断られたと分かったときだけ、頼む間隔を延ばす。
                        Tracked::NotSent(why) => {
                            log_refused(config, pr, &why);
                            Some(Retry::refused(before, now))
                        }
                        _ => Some(Retry::read(before, now)),
                    },
                }
            }
        };
        if let Some(retry) = again {
            let mut memory = lock(&queue.conflicts);
            memory.checked.insert(id.clone(), (branch.head_sha, retry));
            return Ok(());
        }
        if self.write_conflict_label(queue, config, pr, false) != Tracked::Applied {
            return Ok(());
        }
        let mut memory = lock(&queue.conflicts);
        memory.found.remove(id);
        memory.checked.remove(id);
        Ok(())
    }

    /// 知らせる衝突の（企画, PR, 題, head, merge 先）。失敗の記録（[`super::incidents`]）が読む。
    pub(super) fn found_conflicts(&self) -> Vec<(ProjectId, GitHubItem, String, String, String)> {
        let Some(queue) = self.merge_queue.get() else {
            return Vec::new();
        };
        let memory = lock(&queue.conflicts);
        memory
            .found
            .values()
            .map(|c| {
                (
                    c.project.clone(),
                    c.pr.clone(),
                    c.title.clone(),
                    c.head.clone(),
                    c.base.clone(),
                )
            })
            .collect()
    }

    /// 知らせる衝突を、PR の知らせ（[`super::notices`]）の形にする。
    pub(super) fn merge_conflict_notices(&self) -> Vec<PrNotice> {
        let Some(queue) = self.merge_queue.get() else {
            return Vec::new();
        };
        let memory = lock(&queue.conflicts);
        let mut notices: Vec<PrNotice> = memory
            .found
            .values()
            .map(|c| PrNotice {
                key: format!("merge-conflict:{}:{}", repo_key(&c.pr), c.head),
                project: c.project.clone(),
                target: NoticeTarget::Pr(c.pr.clone()),
                text: format!(
                    "{PR_NOTICE}PR #{}（head {}）は {base} と衝突しているので、{what}\
                     最新の origin/{base} を取り込んで衝突を直し、\
                     push してください。衝突が解けたら、Deck が自動マージを付け直します（ラベルは外さないで\
                     ください）。\n\n{}",
                    c.pr.number().0,
                    c.head.get(..7).unwrap_or(&c.head),
                    data_block(&[("title", &clip(&c.title, 300))]),
                    what = done(c.late),
                    base = c.base,
                ),
                tell_dot: true,
                to_worker_dot: false,
                fix: None,
            })
            .collect();
        notices.sort_by(|a, b| a.key.cmp(&b.key));
        notices
    }
}
