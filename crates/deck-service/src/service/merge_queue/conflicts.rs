//! 自動マージを待つ PR が merge 先と衝突したら、自動マージを外して書いているセッションに知らせ、衝突が
//! 解けたら自動マージを付け直す（#93。Kodiak の `notify_on_conflict` と同じ考え方）。
//!
//! - 見つけるのは、追いつかせ（[`super::catch_up`]）が自動マージを待つ PR を順に読むとき。衝突している
//!   （`dirty`）PR は、自動マージを外し、[`CONFLICT_LABEL`] を付ける。ラベルが「Deck が外した」印で、
//!   人にも見える。
//! - 知らせは、CI の失敗と同じ仕組み（[`super::notices`]）で、その PR を書いている作業セッションに送る。
//!   見つからなければ企画の dot に回す。何を知らせたかはメモリだけに持つので、再起動のあとは送り直さない
//!   （ラベルは残る）。
//! - ラベルの付いた PR は、head が変わったとき（同じ head なら [`Retry`] の間隔ごと）に読み直し、衝突が
//!   解けていれば自動マージを付け直してからラベルを外す。人がラベルを外した PR には、もう手を出さない。
//!   保留（`hold`・`WIP:`）の PR、Draft、引き戻した PR（[`super::withdraw`]）は付け直さない。
//! - もう merge できる PR では、`merge:held` を付け外しして `auto-merge.yml` に任せる
//!   （[`super::withdraw::turn_on`]）。外すのに失敗したら、次の回に外し直す。自分が付けた印だと分かるのは
//!   メモリの覚えによるので、そのあいだに再起動したら、人が外す。
//!
//! 自動マージの付け外しは GitHub の GraphQL（`enablePullRequestAutoMerge`・`disablePullRequestAutoMerge`）
//! で、方法は `.github/workflows/auto-merge.yml` と同じ squash にする。追いつかせ（`catch_up`）を止めると、
//! これも止まる。

use std::collections::{HashMap, HashSet};

use deck_sources::{BranchState, QueuePr, SourceError};

use super::notices::{NoticeTarget, PR_NOTICE, PrNotice, clip, data_block, repo_key};
use super::rules::declared_hold;
use super::withdraw::{HELD_LABEL, Retry, held, log_refused, turn_on};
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
    /// ラベルの付いた PR を最後に読んだ head と、次に読む・頼むまでの間隔。
    checked: HashMap<(String, u32), (String, Retry)>,
    /// 衝突が解けて `merge:held` を付け外ししている途中の PR。付いたまま残っていれば、外し直す。
    letting_go: HashSet<(String, u32)>,
}

/// `number` の PR に残っている `merge:held` を、付け外しの途中のものとして外さない（止めるために使う）。
pub(super) fn keep_held(queue: &MergeQueue, config: &QueueRepo, number: u32) {
    lock(&queue.conflicts)
        .letting_go
        .remove(&(repo_name(config), number));
}

fn has_label(pr: &QueuePr, name: &str) -> bool {
    pr.labels.iter().any(|l| l.eq_ignore_ascii_case(name))
}

pub(super) fn repo_name(config: &QueueRepo) -> String {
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
        // 印を先に付ける。逆だと、あいだで失敗したときに、直っても自動マージを付け直せない。
        if !has_label(pr, CONFLICT_LABEL) {
            queue
                .github
                .add_label(&config.repo, pr.number, CONFLICT_LABEL)?;
        }
        if pr.auto_merge {
            queue
                .github
                .set_auto_merge(&config.repo, pr.number, false)?;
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
            // Draft に戻った PR の印は、読み直して入れるときに要る（[`super::review`]）。
            memory.letting_go.retain(|k| {
                let draft = |pr: &&QueuePr| pr.number == k.1 && pr.state == PrState::Draft;
                still(k) && !(k.0 == key && labelled.iter().any(draft))
            });
        }
        let now = self.clock.now();
        for pr in labelled {
            if pr.from_fork || pr.state != PrState::Open || declared_hold(pr).is_some() {
                continue;
            }
            let id = (key.clone(), pr.number);
            {
                let memory = lock(&queue.conflicts);
                if held(pr) && !memory.letting_go.contains(&id) {
                    continue;
                }
                if let Some((head, retry)) = memory.checked.get(&id)
                    && head == &pr.head_sha
                    && !retry.due(now)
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

    /// 1つの PR を [`Self::restore_resolved`] のとおりに進める。今の head が、この回に読んだ一覧の head と
    /// 違えば、何もしない（次の回に、その head で決める）。
    fn restore_one(
        &self,
        queue: &MergeQueue,
        config: &QueueRepo,
        pr: &QueuePr,
        id: &(String, u32),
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
        let again = match branch.state {
            BranchState::Conflicted | BranchState::Unknown => Some(Retry::read(before, now)),
            BranchState::Mergeable => {
                lock(&queue.conflicts).letting_go.insert(id.clone());
                turn_on(queue, config, pr, branch.state)?;
                lock(&queue.conflicts).letting_go.remove(id);
                None
            }
            _ => {
                // 前の回に外せなかった印。
                if held(pr) {
                    let github = &queue.github;
                    github.remove_label(&config.repo, pr.number, HELD_LABEL)?;
                    lock(&queue.conflicts).letting_go.remove(id);
                }
                match before.is_none_or(|retry| retry.may_ask(now)) {
                    false => Some(Retry::read(before, now)),
                    true => match turn_on(queue, config, pr, branch.state) {
                        Ok(()) => None,
                        Err(error) => {
                            log_refused(config, pr, &error);
                            Some(Retry::refused(before, now))
                        }
                    },
                }
            }
        };
        if let Some(retry) = again {
            let mut memory = lock(&queue.conflicts);
            memory.checked.insert(id.clone(), (branch.head_sha, retry));
            return Ok(());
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
