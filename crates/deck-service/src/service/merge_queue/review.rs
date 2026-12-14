//! マージキューの前の段：独立レビューと、キューに入れるかの判断（[`deck_api::PrReview`]）。
//!
//! 定期の処理（[`Service::advance_reviews`]）が、`auto_enqueue` のリポジトリの開いている PR ごとに次を行う。
//!
//! 1. 独立レビュー：まだ読んでいない head の PR を、独立したレビュー担当（[`deck_agent::PrReviewer`]）に
//!    読ませる。CI は待たず、別のスレッドで並列に（`review_parallel` 件まで）読む。Draft は head が
//!    [`DRAFT_QUIET_SECS`] 変わっていないものだけ（作業セッションが書いている途中の PR を読まないため）。
//!    書いている Deck の作業セッションがどれも手を止めていれば、待つのは
//!    [`super::notices::DRAFT_IDLE_QUIET_SECS`] でよい。
//!    通さなければ「差し戻し」で止め、新しい push があれば読み直す。AI を呼ぶ前に決まった検査
//!    （[`super::prechecks`]）を通し、書きかけの印と秘密の形はその場で差し戻す。差分の変えた行と
//!    題・本文が前に通した head と同じなら（develop の取り込みだけ）、読み直さずに前の判断を引き継ぐ。
//! 2. キューに入れるかの判断：レビューを通した PR を、決まり（[`super::rules`]）で「今キューに
//!    入れてよいか」を決める。入れてよければキューに入れ（Draft なら先に Ready にする）、見送ったら定期の
//!    処理のたびに決め直す（GitHub を読み直さず AI も使わないので軽い）。理由が変わったときだけ記録を書く。
//! 3. ここから先はマージキュー（入った順に、CI が通り次第 merge する）。
//!
//! レビューは `claude` を動かして時間がかかるので、キューのロック（`queue_lock`）を持ったまま
//! 待たない。別のスレッドの結果を [`Jobs`] に残し、次の回の定期の処理が受け取って記録する。記録は
//! 保存するので、サービスを入れ替えても同じ head を読み直さない（途中だった件だけやり直す）。

use std::collections::{HashMap, HashSet};

use deck_agent::{
    MAX_REVIEW_DIFF_CHARS, PrReviewRequest, PrReviewer, PrVerdict, escaped_review_len,
};
use deck_api::{PrReview, PrReviewId, PrReviewState};
use deck_sources::{MergeQueueGitHub, QueuePr};

use super::*;

/// レビューに失敗したら、この長さ待ってからやり直す。
const RETRY_SECS: i64 = 600;

/// Draft の PR は、head がこの長さ変わらなかったらレビューする（作業セッションが書いている途中の
/// PR を読まないため）。
pub(crate) const DRAFT_QUIET_SECS: i64 = 30 * 60;

/// fork からの PR を読まずに止めたときの理由。
pub(crate) const FORK_REASON: &str =
    "fork からの PR は自動では読まない。人が中身を確かめて GitHub で merge してください";

/// 1つのレビューの鍵：`owner/name`（小文字）、PR の番号、読んだ head。
type JobKey = (String, u32, String);

/// レビューの結果と、そのときの変更の指紋（差分を読めたときだけ）。
struct Outcome {
    verdict: PrVerdict,
    print: Option<u64>,
    /// 変えたファイルとテストの対応表（[`super::test_map`]）。作らなかったときは `None`。
    tests: Option<String>,
    /// レビュー担当（モデルと指示の版、足した AI の構成）。担当を呼んだときだけ（#249）。
    reviewer: Option<String>,
    /// 差分の変えた行だけの指紋（[`super::prechecks::diff_print`]）。差分を読めたときだけ（#249）。
    diff: Option<String>,
}

enum Slot {
    Running,
    Done(Result<Outcome, String>),
    /// この時刻（Unix 秒）までやり直さない。
    RetryAt(i64),
}

/// 動いているレビューと判断と、その結果。サービスを止めると消える（記録が途中の件はやり直す）。
#[derive(Default)]
pub(crate) struct Jobs {
    slots: HashMap<JobKey, Slot>,
    /// Draft の PR ごとの、今の head とそれを最初に見た時刻。
    draft_heads: HashMap<(String, u32), (String, Timestamp)>,
    /// PR ごとの、最後に通した head の変更の指紋（[`super::prechecks::change_print`]）。メモリだけに持つ
    /// ので、サービスを入れ替えたあとの最初の新しい head は読み直す。
    passed: HashMap<(String, u32), u64>,
    /// リポジトリごとの、GitHub から読んだ開いている PR（Draft を含む）の番号。定期の処理が読むたびに
    /// 置き換える。応答に出す終わったレビューを、PR が開いているかで分けるのに使う。まだ読んでいない
    /// リポジトリは、開いている PR がないものとして扱う。
    open_prs: HashMap<String, HashSet<u32>>,
}

/// 仕事を受け取った結果。
enum Taken {
    /// まだ動いているか、やり直しを待っている。
    Busy,
    /// 動いていない（サービスを入れ替えた、など）。始めてよい。
    Idle,
    Done(Result<Outcome, String>),
}

fn repo_key(repo: &RepoRef) -> String {
    format!("{}/{}", repo.owner, repo.name).to_lowercase()
}

fn review_id(now: Timestamp, pr: &GitHubItem, head: &str) -> PrReviewId {
    let random = RandomState::new().hash_one((pr, head, now.unix_secs()));
    PrReviewId(format!("rv{:x}-{random:016x}", now.unix_secs()))
}

/// 前の版の bot のレビューが通さなかった件（キューの「キューで停止」として残っている）。今は差し戻しを
/// キューの外に記録するので、この件があっても同じ head をもう一度読み、入れてよい。
fn legacy_declined(entry: &MergeQueueEntry) -> bool {
    entry.state == MergeQueueState::Failed
        && entry
            .message
            .as_deref()
            .is_some_and(|m| m.starts_with("bot がレビューで通さなかった"))
}

/// 独立レビューをして判断を返す。差分が大きすぎて読めない PR は読ませずに通さない。決まった検査に
/// 当たれば AI を呼ばずに差し戻し、変更が前に通した head（`passed`）と同じなら前の判断を引き継ぐ。
fn run_review(
    github: &dyn MergeQueueGitHub,
    reviewer: &dyn PrReviewer,
    repo: &RepoRef,
    pr: &QueuePr,
    passed: Option<u64>,
    (guide_files, who): (Vec<std::path::PathBuf>, String),
    issues: Vec<u32>,
) -> Result<Outcome, String> {
    if pr.from_fork {
        // 公開のリポジトリでは誰でも fork から PR を出せる。本文や差分に指示を書いて自動の merge まで
        // 進められないよう、GitHub も AI も読まずに止める（読み直した head でも下でもう一度確かめる）。
        return Ok(Outcome {
            verdict: PrVerdict {
                pass: false,
                reason: FORK_REASON.into(),
                test_ideas: None,
                kind: None,
            },
            print: None,
            tests: None,
            reviewer: None,
            diff: None,
        });
    }
    let material = github
        .review_material(repo, pr.number)
        .map_err(|error| error.to_string())?;
    if material.from_fork {
        return Ok(Outcome {
            verdict: PrVerdict {
                pass: false,
                reason: FORK_REASON.into(),
                test_ideas: None,
                kind: None,
            },
            print: None,
            tests: None,
            reviewer: None,
            diff: None,
        });
    }
    // 差分を読めたら、変えたファイルとテストの対応表を作る（判断には使わず、記録に足すだけ。#251）。
    let tests = material
        .diff
        .as_deref()
        .and_then(|diff| super::test_map::table(github, repo, &pr.head_sha, diff));
    let diff_print = material.diff.as_deref().map(super::prechecks::diff_print);
    let done = |pass: bool, reason: String, print: Option<u64>| {
        Ok(Outcome {
            verdict: PrVerdict {
                pass,
                reason,
                test_ideas: None,
                kind: None,
            },
            print,
            tests: tests.clone(),
            reviewer: None,
            diff: diff_print.clone(),
        })
    };
    let too_large =
        |what: String| format!("{what}ので、読まずに止めた。人が見てキューに入れてください");
    let diff = match material.diff {
        None => {
            return done(
                false,
                too_large("差分が GitHub の出せる大きさを超えている".into()),
                None,
            );
        }
        Some(diff) if escaped_review_len(&diff) > MAX_REVIEW_DIFF_CHARS => {
            let size = escaped_review_len(&diff);
            return done(
                false,
                too_large(format!("差分が大きすぎる（{size} 文字）")),
                None,
            );
        }
        Some(diff) => diff,
    };
    if let Some(reason) = super::prechecks::decline_reason(&pr.title, &material.body, &diff) {
        return done(false, reason, None);
    }
    // 作業の Issue に書いた完了の条件の結果が本文にそろっていなければ、AI を呼ばずに差し戻す（#146）。
    let checks = super::done_checks::of_issues(github, repo, &issues);
    if let Some(reason) = super::done_checks::decline_reason(&checks, &material.body) {
        return done(false, reason, None);
    }
    let print = super::prechecks::change_print(&pr.title, &material.body, &diff);
    if passed == Some(print) {
        let reason = "変えた行と題・本文が前に通した head と同じ（develop の取り込みだけ）なので、\
                      読み直さずに前のレビューを引き継いだ";
        return done(true, reason.into(), Some(print));
    }
    let request = PrReviewRequest {
        repo: format!("{}/{}", repo.owner, repo.name),
        number: pr.number,
        title: pr.title.clone(),
        body: material.body,
        draft: pr.state == PrState::Draft,
        diff,
        guide_files,
        tests: tests.clone(),
    };
    let verdict = reviewer
        .review(&request)
        .map_err(|error| error.to_string())?;
    Ok(Outcome {
        verdict,
        print: Some(print),
        tests,
        reviewer: Some(who),
        diff: diff_print,
    })
}

impl MergeQueue {
    fn jobs(&self) -> std::sync::MutexGuard<'_, Jobs> {
        self.jobs.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Draft の PR の head が [`DRAFT_QUIET_SECS`] 変わっていないか。書いている作業セッションが
    /// どれも手を止めていれば（`writers_idle`）、[`super::notices::DRAFT_IDLE_QUIET_SECS`] で足りる。
    fn draft_is_quiet(
        &self,
        repo: &RepoRef,
        pr: &QueuePr,
        now: Timestamp,
        writers_idle: Option<bool>,
    ) -> bool {
        let mut jobs = self.jobs();
        let seen = jobs
            .draft_heads
            .entry((repo_key(repo), pr.number))
            .or_insert_with(|| (pr.head_sha.clone(), now));
        if seen.0 != pr.head_sha {
            *seen = (pr.head_sha.clone(), now);
        }
        let quiet = match writers_idle {
            Some(true) => super::notices::DRAFT_IDLE_QUIET_SECS,
            Some(false) | None => DRAFT_QUIET_SECS,
        };
        seen.1.secs_until(now) >= quiet
    }

    /// 仕事の結果を受け取る。終わっていれば消す。失敗はやり直しの時刻を置く。
    fn take(&self, key: &JobKey, now: Timestamp) -> Taken {
        let mut jobs = self.jobs();
        match jobs.slots.remove(key) {
            Some(Slot::Running) => {
                jobs.slots.insert(key.clone(), Slot::Running);
                Taken::Busy
            }
            Some(Slot::RetryAt(at)) if now.unix_secs() < at => {
                jobs.slots.insert(key.clone(), Slot::RetryAt(at));
                Taken::Busy
            }
            Some(Slot::RetryAt(_)) | None => Taken::Idle,
            Some(Slot::Done(Err(error))) => {
                jobs.slots
                    .insert(key.clone(), Slot::RetryAt(now.unix_secs() + RETRY_SECS));
                Taken::Done(Err(error))
            }
            Some(Slot::Done(done)) => Taken::Done(done),
        }
    }

    /// 上限より少なければ仕事を始める。始めたら `true`。テストではその場で動かす。
    fn spawn(
        &self,
        key: JobKey,
        limit: usize,
        job: impl FnOnce() -> Result<Outcome, String> + Send + 'static,
    ) -> bool {
        {
            let mut jobs = self.jobs();
            let running = jobs
                .slots
                .iter()
                .filter(|((repo, _, _), slot)| *repo == key.0 && matches!(slot, Slot::Running))
                .count();
            if running >= limit {
                return false;
            }
            jobs.slots.insert(key.clone(), Slot::Running);
        }
        let jobs = self.jobs.clone();
        let run = move || {
            let result = job();
            let mut jobs = jobs.lock().unwrap_or_else(|e| e.into_inner());
            jobs.slots.insert(key, Slot::Done(result));
        };
        if self.review_inline {
            run();
        } else {
            std::thread::spawn(run);
        }
        true
    }

    /// `guide` は企画のレビューの決まり（[`Service::review_guide`]）。始めたときだけ、使った AI の構成の
    /// commit をログに残す。
    fn start_review(
        &self,
        config: &QueueRepo,
        pr: &QueuePr,
        guide: crate::ResolvedReview,
        issues: Vec<u32>,
    ) -> bool {
        let name = repo_key(&config.repo);
        let passed = self.jobs().passed.get(&(name.clone(), pr.number)).copied();
        let key = (name, pr.number, pr.head_sha.clone());
        let (github, reviewer) = (self.github.clone(), self.reviewer.clone());
        let (repo, pr) = (config.repo.clone(), pr.clone());
        let crate::ResolvedReview { files, used } = guide;
        let number = pr.number;
        let names: Vec<String> = used.iter().map(crate::UsedAgentConfig::short).collect();
        let who = match names.is_empty() {
            true => reviewer.name(),
            false => format!("{}・構成 {}", reviewer.name(), names.join(", ")),
        };
        let started = self.spawn(key, config.review_parallel.max(1), move || {
            run_review(
                &*github,
                &*reviewer,
                &repo,
                &pr,
                passed,
                (files, who),
                issues,
            )
        });
        if started && !names.is_empty() {
            eprintln!(
                "deck-service: {} の #{number} のレビューに AI の構成 {} の決まりを足す",
                repo_key(&config.repo),
                names.join(", ")
            );
        }
        started
    }

    /// 通した head の変更の指紋を覚える。
    fn remember_passed(&self, repo: &RepoRef, number: u32, print: u64) {
        self.jobs().passed.insert((repo_key(repo), number), print);
    }

    /// 開いている PR の番号を覚え直す（Merged と Closed は含めない）。
    fn remember_open(&self, repo: &RepoRef, open: &[QueuePr]) {
        let numbers = open
            .iter()
            .filter(|pr| matches!(pr.state, PrState::Open | PrState::Draft))
            .map(|pr| pr.number)
            .collect();
        self.jobs().open_prs.insert(repo_key(repo), numbers);
    }

    /// 覚えている開いている PR に `pr` があるか。
    pub(in crate::service) fn is_open_pr(&self, pr: &GitHubItem) -> bool {
        let jobs = self.jobs();
        jobs.open_prs
            .get(&repo_key(pr.repo()))
            .is_some_and(|open| open.contains(&pr.number().0))
    }

    /// 開いている PR の今の head でなくなった結果と Draft の記録を捨てる（動いているものは残す）。
    fn forget_stale_jobs(&self, repo: &RepoRef, open: &[QueuePr]) {
        let name = repo_key(repo);
        let current = |number: u32, sha: &str| {
            open.iter()
                .any(|pr| pr.number == number && pr.head_sha == sha)
        };
        let mut jobs = self.jobs();
        jobs.slots.retain(|(r, number, sha), slot| {
            *r != name || matches!(slot, Slot::Running) || current(*number, sha)
        });
        jobs.draft_heads
            .retain(|(r, number), (sha, _)| *r != name || current(*number, sha));
        jobs.passed
            .retain(|(r, number), _| *r != name || open.iter().any(|pr| pr.number == *number));
    }
}

/// PR ごとに一番新しい件だけにする。
fn latest_reviews(reviews: Vec<PrReview>) -> Vec<PrReview> {
    let mut latest: Vec<PrReview> = Vec::new();
    for review in reviews {
        match latest
            .iter_mut()
            .find(|r| r.pr == review.pr && r.base == review.base)
        {
            Some(slot) => *slot = review,
            None => latest.push(review),
        }
    }
    latest
}

/// 応答に出すレビュー：PR ごとに一番新しい件のうち、続いている件と差し戻した件のすべてと、開いている PR
/// （`is_open`）の件のすべて、それ以外（merge・close 済み）の終わった件の企画ごとに新しいもの
/// （[`deck_api::PR_REVIEW_RECENT`] 件まで）。長く待つ PR の件が、ほかの PR の件に押し出されて消えない。
pub(in crate::service) fn visible_reviews(
    reviews: Vec<PrReview>,
    is_open: impl Fn(&GitHubItem) -> bool,
) -> Vec<PrReview> {
    let (mut shown, mut finished): (Vec<_>, Vec<_>) = latest_reviews(reviews)
        .into_iter()
        .partition(|r| r.state.is_active() || r.state == PrReviewState::Declined || is_open(&r.pr));
    finished.sort_by_key(|r| std::cmp::Reverse(r.updated_at));
    let mut per_project: HashMap<ProjectId, usize> = HashMap::new();
    finished.retain(|r| {
        let count = per_project.entry(r.project.clone()).or_default();
        *count += 1;
        *count <= deck_api::PR_REVIEW_RECENT
    });
    shown.extend(finished);
    shown
}

/// 看板のカードに出すバッジ。キューに入る前の、続いている件と差し戻した件だけ。
pub(in crate::service) fn card_badge(
    reviews: &[PrReview],
    linked: impl Fn(&GitHubItem) -> bool,
) -> Option<CardBadge> {
    let review = reviews
        .iter()
        .filter(|r| linked(&r.pr))
        .max_by_key(|r| r.started_at)?;
    let tone = match review.state {
        PrReviewState::Reviewing | PrReviewState::Judging => CardTone::Working,
        PrReviewState::Declined | PrReviewState::Held => CardTone::Waiting,
        PrReviewState::Enqueued | PrReviewState::Closed => return None,
    };
    Some(CardBadge {
        label: review.state_label().to_string(),
        tone,
    })
}

impl Service {
    pub(super) fn review_records(&self) -> Result<Vec<PrReview>, StoreError> {
        Ok(lock(&self.inner).store.state()?.pr_reviews)
    }

    pub(super) fn save_review(&self, review: &PrReview) -> Result<(), StoreError> {
        let mut inner = lock(&self.inner);
        self.record(
            &mut inner,
            review.updated_at,
            DeckEvent::PrReviewUpdated(review.clone()),
        )
    }

    /// `auto_enqueue` のリポジトリで、開いている PR（`open`、その回に1度だけ読んだ一覧）を独立レビューにかけ、通したものを決まりで判断して
    /// キューに入れる。`review` が `off` なら、Draft でない PR をそのままキューに入れる（CI はキューが待つ）。
    ///
    /// 同じ PR を同じ head でキューに入れたことがあれば（利用者が外した件、CI が落ちた件も）入れないので、
    /// 新しい push があるまで戻らない。
    /// PR の作業の Issue（同じリポジトリのもの）。作業の Issue と、PR が入っている Track につないだ Issue。
    fn pr_issues(&self, config: &QueueRepo, pr: &QueuePr) -> Result<Vec<u32>, QueueError> {
        let state = lock(&self.inner).store.state()?;
        let item = GitHubItem::new(config.repo.clone(), IssueNumber(pr.number));
        let mut issues: Vec<u32> = super::notices::works_of_pr(&state, &item)
            .map(|w| w.issue.0)
            .collect();
        if let Some(track) = super::notices::track_of(&state, &item) {
            for link in &track.links {
                if let deck_api::TrackItem::Issue(issue) = &link.item
                    && super::notices::same_repo(issue.repo(), &config.repo)
                {
                    issues.push(issue.number().0);
                }
            }
        }
        issues.sort_unstable();
        issues.dedup();
        Ok(issues)
    }

    pub(super) fn advance_reviews(
        &self,
        queue: &MergeQueue,
        config: &QueueRepo,
        open: Vec<QueuePr>,
    ) -> Result<(), QueueError> {
        queue.forget_stale_jobs(&config.repo, &open);
        queue.remember_open(&config.repo, &open);
        let now = self.clock.now();
        if config.agent_review {
            self.close_stale_reviews(config, &open, now)?;
            self.close_findings(config, &open, now);
        }
        // 外部 PR（Deck の作業セッションのブランチから出ていない PR。[`super::gate`]）はレビュー担当に
        // 読ませず、自動でも入れない。取り込むかは利用者がカードから決める。
        let state = lock(&self.inner).store.state()?;
        let mut ours: Vec<&QueuePr> = open
            .iter()
            .filter(|pr| (queue.pr_gate)(&state, &config.repo, pr).is_ok())
            .collect();
        drop(state);
        // `merge:priority` の PR を先に読み、先に入れる（#93）。
        ours.sort_by_key(|pr| super::rules::queue_order(pr));
        for pr in ours {
            let draft = pr.state == PrState::Draft;
            let readable =
                pr.state == PrState::Open || (draft && config.agent_review && config.review_drafts);
            if !readable {
                continue;
            }
            let item = GitHubItem::new(config.repo.clone(), IssueNumber(pr.number));
            let entries = self.queue_entries()?;
            if entries.iter().any(|e| e.pr == item && self.queue_active(e)) {
                continue;
            }
            let queued_before = entries
                .iter()
                .any(|e| e.pr == item && e.head_sha == pr.head_sha && !legacy_declined(e));
            if !config.agent_review {
                // レビューを挟まないときも、作者の「まだ入れない」（`hold`・`WIP:`）は守る（#93）。
                if !queued_before && super::rules::declared_hold(pr).is_none() {
                    let message =
                        "Draft でない PR なので、自動でキューに入れた（CI はキューが待つ）";
                    self.auto_add(config, &item, pr, message.into())?;
                }
                continue;
            }
            let current = self
                .review_records()?
                .into_iter()
                .rev()
                .find(|r| r.pr == item && r.base == config.base && r.head_sha == pr.head_sha);
            match current {
                None if queued_before => {}
                None => {
                    let writers_idle = match draft {
                        true => {
                            super::notices::writers_idle(&lock(&self.inner).store.state()?, &item)
                        }
                        false => None,
                    };
                    if draft && !queue.draft_is_quiet(&config.repo, pr, now, writers_idle) {
                        continue;
                    }
                    let issues = self.pr_issues(config, pr)?;
                    if queue.start_review(config, pr, self.review_guide(&config.project), issues) {
                        let review = PrReview {
                            id: review_id(now, &item, &pr.head_sha),
                            project: config.project.clone(),
                            pr: item.clone(),
                            title: pr.title.clone(),
                            url: pr.url.clone(),
                            base: config.base.clone(),
                            head_sha: pr.head_sha.clone(),
                            state: PrReviewState::Reviewing,
                            review: None,
                            judgment: None,
                            entry: None,
                            message: Some("独立したレビュー担当が読んでいる".into()),
                            started_at: now,
                            updated_at: now,
                        };
                        self.save_review(&review)?;
                        // テストでその場で動かしたときは、同じ回で結果を受け取る。
                        if queue.review_inline {
                            self.step_review(queue, config, &open, pr, review, now)?;
                        }
                    }
                }
                Some(review) => self.step_review(queue, config, &open, pr, review, now)?,
            }
        }
        Ok(())
    }

    /// 企画のレビューの決まり：AI の構成（`agent_repos` の `skills` の `review`）の今の `current` の、
    /// skill の本文のファイル。用意がなければ空（組み込みの指示だけで読む）。
    /// 独立レビューの指示の後ろに足すもの：AI の構成の決まり（設定の `skills` の `review`）と、企画が
    /// 選んだハーネスの `review.append`。ハーネスを読めないときは、組み込みと設定の決まりだけで
    /// レビューを続ける（マージキューを止めない。作業セッションはその企画では始まらない）。
    fn review_guide(&self, project: &ProjectId) -> crate::ResolvedReview {
        let mut guide = self
            .agent_plugins
            .get()
            .map(|plugins| plugins.resolve_review(&project.0))
            .unwrap_or_default();
        match self.project_harness(project) {
            Ok(Some(harness)) => {
                if let Some(append) = harness.harness.review_append {
                    guide.files.push(append);
                    guide.used.push(harness.used);
                }
            }
            Ok(None) => {}
            Err(error) => eprintln!(
                "deck-service: レビューにハーネスの決まりを足さない: {}",
                error.message
            ),
        }
        guide
    }

    /// 記録が途中の件を1つ進める。
    fn step_review(
        &self,
        queue: &MergeQueue,
        config: &QueueRepo,
        open: &[QueuePr],
        pr: &QueuePr,
        mut review: PrReview,
        now: Timestamp,
    ) -> Result<(), QueueError> {
        let repo = repo_key(&config.repo);
        if review.state == PrReviewState::Reviewing {
            let key = (repo.clone(), pr.number, pr.head_sha.clone());
            match queue.take(&key, now) {
                Taken::Busy => return Ok(()),
                Taken::Idle => {
                    let issues = self.pr_issues(config, pr)?;
                    if queue.start_review(config, pr, self.review_guide(&config.project), issues)
                        && queue.review_inline
                    {
                        return self.step_review(queue, config, open, pr, review, now);
                    }
                    return Ok(());
                }
                Taken::Done(Err(error)) => {
                    eprintln!(
                        "deck-service: マージキュー {repo} の #{} をレビューできなかった: {error}",
                        pr.number
                    );
                    review.updated_at = now;
                    review.message = Some(format!(
                        "レビューできなかったので、少しして読み直す（{}）",
                        error.chars().take(200).collect::<String>()
                    ));
                    self.save_review(&review)?;
                    return Ok(());
                }
                Taken::Done(Ok(Outcome {
                    verdict,
                    print,
                    tests,
                    reviewer,
                    diff,
                })) => {
                    review.updated_at = now;
                    // 指摘ごとの当たり外れを残す（#249）。
                    self.note_review_finding(
                        super::review_findings::Judged {
                            review: &review,
                            reviewer: reviewer.as_deref(),
                            verdict: &verdict,
                            diff: diff.as_deref(),
                        },
                        now,
                    );
                    // テストの案は、対応が見つからない本体のファイルがあるときだけ使う（#251）。
                    let ideas = verdict
                        .test_ideas
                        .filter(|_| tests.as_deref().is_some_and(super::test_map::has_missing));
                    review.review = Some(match (&tests, &ideas) {
                        (Some(table), Some(ideas)) => format!(
                            "{}\n\n{table}\n\n{}\n{ideas}",
                            verdict.reason,
                            super::test_ideas::SECTION
                        ),
                        (Some(table), None) => format!("{}\n\n{table}", verdict.reason),
                        (None, _) => verdict.reason,
                    });
                    if !verdict.pass {
                        review.state = PrReviewState::Declined;
                        review.message = Some("差し戻した。新しい push があれば読み直す".into());
                        self.save_review(&review)?;
                        return Ok(());
                    }
                    if let Some(print) = print {
                        queue.remember_passed(&config.repo, pr.number, print);
                    }
                    review.state = PrReviewState::Judging;
                    review.message =
                        Some("レビューを通した。決まりでキューに入れるかを確かめている".into());
                    self.save_review(&review)?;
                    if let Some(ideas) = ideas {
                        self.ask_test_ideas(queue, config, pr, &ideas, now);
                    }
                }
            }
        }
        if !matches!(review.state, PrReviewState::Judging | PrReviewState::Held) {
            return Ok(());
        }
        let state = lock(&self.inner).store.state()?;
        let mut waiting: Vec<&MergeQueueEntry> = in_repo(&state.merge_queue, config)
            .filter(|e| e.state == MergeQueueState::Waiting)
            .collect();
        waiting.sort_by_key(|e| e.position);
        let waiting: Vec<GitHubItem> = waiting.iter().map(|e| e.pr.clone()).collect();
        if let Some(reason) = super::rules::hold_reason(&state, &config.repo, pr, open, &waiting) {
            // 理由が変わったときだけ記録を書く（決まりは毎回見直すので、同じ理由では書かない）。
            if review.state != PrReviewState::Held || review.judgment.as_deref() != Some(&reason) {
                review.state = PrReviewState::Held;
                review.updated_at = now;
                review.judgment = Some(reason);
                review.message =
                    Some("決まりに当たるので、今はキューに入れない。外れたら入れる".into());
                self.save_review(&review)?;
            }
            return Ok(());
        }
        drop(state);
        if pr.state == PrState::Draft {
            queue.github.mark_ready(&config.repo, pr.number)?;
        }
        let reason = "独立レビューを通り、キューに入れるのを止める決まりにも当たらなかった";
        let message = format!("{reason}ので、キューに入れた");
        review.updated_at = now;
        review.judgment = Some(reason.into());
        match self.auto_add(config, &review.pr, pr, message)? {
            Some(entry) => {
                review.state = PrReviewState::Enqueued;
                review.entry = Some(entry);
                review.message = Some("キューに入れた".into());
            }
            None => {
                review.message = Some("キューに入れられなかったので、次の回に入れ直す".into());
            }
        }
        self.save_review(&review)?;
        Ok(())
    }

    /// 開いている PR の今の head でなくなった、途中と差し戻しの件を閉じる。
    fn close_stale_reviews(
        &self,
        config: &QueueRepo,
        open: &[QueuePr],
        now: Timestamp,
    ) -> Result<(), StoreError> {
        let reviews = self.review_records()?;
        // 閉じる対象は続いている件と差し戻しだけなので、終わった件の絞り込みは要らない。
        let latest = latest_reviews(reviews);
        for mut review in latest {
            if !same_repo(review.pr.repo(), &config.repo) || review.base != config.base {
                continue;
            }
            let found = open.iter().find(|pr| pr.number == review.pr.number().0);
            let message = match found {
                None if review.state.is_active() || review.state == PrReviewState::Declined => {
                    "PR が閉じられたので、読むのをやめた"
                }
                Some(pr) if pr.head_sha != review.head_sha && review.state.is_active() => {
                    "新しい push があったので、新しい head を読み直す"
                }
                _ => continue,
            };
            review.state = PrReviewState::Closed;
            review.updated_at = now;
            review.message = Some(message.into());
            self.save_review(&review)?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn review(project: &str, number: u32, state: PrReviewState, at: i64) -> PrReview {
        let time = Timestamp::from_unix_secs(at).unwrap();
        PrReview {
            id: PrReviewId(format!("rv-{project}-{number}")),
            project: ProjectId(project.into()),
            pr: GitHubItem::new(
                RepoRef {
                    owner: "o".into(),
                    name: project.into(),
                },
                IssueNumber(number),
            ),
            title: String::new(),
            url: String::new(),
            base: "develop".into(),
            head_sha: "h".into(),
            state,
            review: None,
            judgment: None,
            entry: None,
            message: None,
            started_at: time,
            updated_at: time,
        }
    }

    fn numbers(reviews: &[PrReview], project: &str) -> Vec<u32> {
        let mut found: Vec<u32> = reviews
            .iter()
            .filter(|r| r.project.0 == project)
            .map(|r| r.pr.number().0)
            .collect();
        found.sort();
        found
    }

    #[test]
    fn open_prs_are_always_shown_and_closed_ones_are_capped_per_project() {
        let limit = deck_api::PR_REVIEW_RECENT as u32;
        let mut reviews = Vec::new();
        // 企画 a：#1 は古いが開いている。#2〜 は終わって閉じた PR。
        reviews.push(review("a", 1, PrReviewState::Enqueued, 0));
        for n in 2..(limit + 4) {
            reviews.push(review("a", n, PrReviewState::Enqueued, i64::from(n)));
        }
        // 企画 b：閉じた PR が少しだけ。企画 a が多くても押し出されない。
        reviews.push(review("b", 1, PrReviewState::Closed, 1));
        reviews.push(review("b", 2, PrReviewState::Enqueued, 2));
        let shown = visible_reviews(reviews, |pr| pr.number().0 == 1 && pr.repo().name == "a");
        let a = numbers(&shown, "a");
        // 開いている #1 と、閉じた PR の新しい `limit` 件。
        assert_eq!(a.len(), limit as usize + 1);
        assert!(a.contains(&1));
        assert!(!a.contains(&2), "古い閉じた件は切る: {a:?}");
        assert!(a.contains(&(limit + 3)));
        assert_eq!(numbers(&shown, "b"), [1, 2]);
    }

    #[test]
    fn active_and_declined_reviews_are_never_cut() {
        let limit = deck_api::PR_REVIEW_RECENT as u32;
        let mut reviews: Vec<PrReview> = (1..=limit * 2)
            .map(|n| review("a", n, PrReviewState::Declined, 0))
            .collect();
        reviews.extend((1..=3).map(|n| review("a", 100 + n, PrReviewState::Held, 0)));
        let shown = visible_reviews(reviews, |_| false);
        assert_eq!(shown.len(), limit as usize * 2 + 3);
    }

    #[test]
    fn only_the_latest_review_of_a_pr_is_kept() {
        let reviews = vec![
            review("a", 1, PrReviewState::Closed, 1),
            review("a", 1, PrReviewState::Reviewing, 2),
        ];
        let shown = visible_reviews(reviews, |_| false);
        assert_eq!(shown.len(), 1);
        assert_eq!(shown[0].state, PrReviewState::Reviewing);
    }
}
