//! 自動マージを待つ PR が merge 先と衝突したら、自動マージを外して書いているセッションに知らせ、衝突が
//! 解けたら自動マージを付け直す（#93。Kodiak の `notify_on_conflict` と同じ考え方）。
//!
//! - 見つけるのは、追いつかせ（[`super::catch_up`]）が自動マージを待つ PR を順に読むとき。衝突している
//!   （`dirty`）PR は、自動マージを外し、[`CONFLICT_LABEL`] を付ける。ラベルが「Deck が外した」印で、
//!   人にも見える。
//! - 知らせは、CI の失敗と同じ仕組み（[`super::notices`]）で、その PR を書いている作業セッションに送る。
//!   見つからなければ企画の dot に回す。何を知らせたかはメモリだけに持つので、再起動のあとは送り直さない
//!   （ラベルは残る）。
//! - ラベルの付いた PR は、head が変わったとき（同じ head なら [`super::catch_up::RESCAN_SECS`] ごと）に
//!   読み直し、衝突が解けていれば自動マージを付け直してからラベルを外す。人がラベルを外した PR には、
//!   もう手を出さない。保留（`hold`・`WIP:`）の PR と Draft は付け直さない。
//!
//! 自動マージの付け外しは GitHub の GraphQL（`enablePullRequestAutoMerge`・`disablePullRequestAutoMerge`）
//! で、方法は `.github/workflows/auto-merge.yml` と同じ squash にする。追いつかせ（`catch_up`）を止めると、
//! これも止まる。

use std::collections::HashMap;

use deck_sources::{BranchState, QueuePr, SourceError};

use super::notices::{NoticeTarget, PR_NOTICE, PrNotice, clip, data_block, repo_key};
use super::rules::declared_hold;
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

impl Service {
    /// 衝突している `pr`（head は `head`）の自動マージを外し、ラベルを付けて、知らせる衝突に足す。
    pub(super) fn withdraw_conflicted(
        &self,
        queue: &MergeQueue,
        config: &QueueRepo,
        pr: &QueuePr,
        head: &str,
    ) -> Result<(), SourceError> {
        queue
            .github
            .set_auto_merge(&config.repo, pr.number, false)?;
        if !has_label(pr, CONFLICT_LABEL) {
            queue
                .github
                .add_label(&config.repo, pr.number, CONFLICT_LABEL)?;
        }
        let conflict = Conflict {
            project: config.project.clone(),
            pr: GitHubItem::new(config.repo.clone(), IssueNumber(pr.number)),
            title: pr.title.clone(),
            head: head.to_owned(),
            base: config.base.clone(),
        };
        lock(&queue.conflicts)
            .found
            .insert((repo_name(config), pr.number), conflict);
        Ok(())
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
        let state = match lock(&self.inner).store.state() {
            Ok(state) => state,
            Err(error) => {
                eprintln!("deck-service: 衝突の解けた PR を確かめられない: {error}");
                return;
            }
        };
        for pr in labelled {
            // Deck が待たせているか読み直している PR は、キューに戻るまで付け直さない。
            if super::withdraw::withheld(&state, config, pr) {
                continue;
            }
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
            lock(&queue.conflicts)
                .checked
                .insert(id.clone(), (branch.head_sha, now));
            return Ok(());
        }
        // キューに入れ直したときにワークフローが先に有効にしていることがある。
        if !pr.auto_merge {
            queue.github.set_auto_merge(&config.repo, pr.number, true)?;
        }
        queue
            .github
            .remove_label(&config.repo, pr.number, CONFLICT_LABEL)?;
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
                    "{PR_NOTICE}PR #{}（head {}）は {base} と衝突しているので、Deck が自動マージを外し、\
                     `{CONFLICT_LABEL}` ラベルを付けました。最新の origin/{base} を取り込んで衝突を直し、\
                     push してください。衝突が解けたら、Deck が自動マージを付け直します（ラベルは外さないで\
                     ください）。\n\n{}",
                    c.pr.number().0,
                    c.head.get(..7).unwrap_or(&c.head),
                    data_block(&[("title", &clip(&c.title, 300))]),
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
