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
//! - ラベルの付いた PR は、head が変わったとき（同じ head なら [`super::catch_up::RESCAN_SECS`] ごと）に
//!   読み直し、衝突が解けていれば自動マージを付け直してからラベルを外す。人がラベルを外した PR には、
//!   もう手を出さない。保留（`hold`・`WIP:`）の PR と Draft は付け直さない。
//!
//! 自動マージの付け外しは GitHub の GraphQL（`enablePullRequestAutoMerge`・`disablePullRequestAutoMerge`）
//! で、方法は `.github/workflows/auto-merge.yml` と同じ squash にする。追いつかせ（`catch_up`）を止めると、
//! これも止まる。

use std::collections::HashMap;

use deck_sources::{AutoMerge, BranchState, QueuePr, SourceError};

use super::super::bot_control::{Tracked, Withdraw, WriteOp};
use super::notices::{NoticeTarget, PR_NOTICE, PrNotice, clip, data_block, repo_key};
use super::rules::declared_hold;
use super::withdraw::log_write;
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
    /// ラベルの付いた PR を最後に読んだ head と時刻。
    checked: HashMap<(String, u32), (String, Timestamp)>,
}

fn has_label(pr: &QueuePr, name: &str) -> bool {
    pr.labels.iter().any(|l| l.eq_ignore_ascii_case(name))
}

fn repo_name(config: &QueueRepo) -> String {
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

impl Service {
    /// 衝突している `pr`（head は `head`）にラベルを付け、自動マージを外して、知らせる衝突に足す。どれかを
    /// 確かめられなければそこでやめ、次の回に足りない分だけを行う。
    pub(super) fn withdraw_conflicted(
        &self,
        queue: &MergeQueue,
        config: &QueueRepo,
        pr: &QueuePr,
        head: &str,
    ) {
        if !has_label(pr, CONFLICT_LABEL)
            && self.write_conflict_label(queue, config, pr, true) != Tracked::Applied
        {
            return;
        }
        // 外す操作は停止中も通るが、ここで外すのは `Running` のときだけにする（続きは再開後に行う）。
        if !self.bot_repo_writable(&config.repo) {
            return;
        }
        if self.bot_withdraw_write(queue, config, Withdraw::AutoMergeOff, pr) != Tracked::Applied {
            return;
        }
        self.note_conflict(queue, config, pr, head);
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
    /// GitHub の失敗はログに出すだけにする。
    pub(super) fn restore_resolved(
        &self,
        queue: &MergeQueue,
        config: &QueueRepo,
        open: &[QueuePr],
    ) {
        let key = repo_name(config);
        let labelled: Vec<&QueuePr> = open
            .iter()
            .filter(|pr| has_label(pr, CONFLICT_LABEL) && pr.base == config.base)
            .collect();
        {
            let mut memory = lock(&queue.conflicts);
            let still = |(repo, number): &(String, u32)| {
                repo != &key || labelled.iter().any(|pr| pr.number == *number)
            };
            memory.found.retain(|k, _| still(k));
            memory.checked.retain(|k, _| still(k));
        }
        let now = self.clock.now();
        for pr in labelled {
            if pr.from_fork || pr.state != PrState::Open || declared_hold(pr).is_some() {
                continue;
            }
            let id = (key.clone(), pr.number);
            {
                let memory = lock(&queue.conflicts);
                if let Some((head, at)) = memory.checked.get(&id)
                    && head == &pr.head_sha
                    && now.unix_secs() - at.unix_secs() < super::catch_up::RESCAN_SECS
                {
                    continue;
                }
            }
            if let Err(error) = self.restore_one(queue, config, pr, &id, now) {
                eprintln!(
                    "deck-service: 衝突の解けた {}#{} の自動マージを戻せない: {error}",
                    key, pr.number
                );
            }
        }
    }

    fn restore_one(
        &self,
        queue: &MergeQueue,
        config: &QueueRepo,
        pr: &QueuePr,
        id: &(String, u32),
        now: Timestamp,
    ) -> Result<(), SourceError> {
        let branch = queue.github.branch(&config.repo, pr.number)?;
        let resolved = !matches!(branch.state, BranchState::Conflicted | BranchState::Unknown);
        if !resolved {
            // 外す操作の結果が分からず、実は外れていた（または記録の前に止まった）PR。
            let noted = lock(&queue.conflicts).found.contains_key(id);
            if branch.state == BranchState::Conflicted && !pr.auto_merge && !noted {
                self.auto_merge_seen_off(config, pr.number);
                self.note_conflict(queue, config, pr, &branch.head_sha);
            }
            lock(&queue.conflicts)
                .checked
                .insert(id.clone(), (branch.head_sha, now));
            return Ok(());
        }
        if !pr.auto_merge {
            let to = AutoMerge::On {
                expected_head: &branch.head_sha,
            };
            let target = queue.write_target(config, pr.number, &branch.head_sha);
            let result = self.bot_tracked_write(WriteOp::AutoMergeOn, &target, || {
                queue.github.set_auto_merge(&config.repo, pr.number, to)
            });
            log_write(config, pr.number, "自動マージの付け直し", &result);
            if result != Tracked::Applied {
                return Ok(());
            }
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
