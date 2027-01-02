//! マージキュー（[`deck_api::MergeQueueEntry`]）。merge は対象のリポジトリの GitHub Actions のキューの
//! ワークフロー（キューのラベル `QUEUE_LABEL` を見るもの。このリポジトリには置かない）が行い、Deck は
//! PR にキューのラベルを付けるだけにする（Deck の中で merge の順番を持たない）。
//!
//! キューに入れるのは利用者（カードの「キューに入れる」）、統括 dot の `enqueue_pr`、または
//! `auto_enqueue` の前の段（[`review`]：独立レビュー → 統括 bot の判断）。どれも PR にラベルを付けて
//! 件を記録する。ラベルを付けた順に、CI が通り次第 merge するのはワークフローで、本番へ入れるのは
//! キューの外（Deck 自身なら `deploy/deckctl` での版の切り替え）。
//!
//! 定期の処理（[`Service::advance_merge_queue`]）は、リポジトリごとに件を PR の様子に合わせるだけにする：
//! merge されたら merge 済み、動いているサービスの版がそれを含んだら本番に投入済み、閉じたら・ラベルが
//! 外れたら・merge 先が変わったら外れた。レビューを通して入れた件は、待たせる・中身の変わる push・Draft に
//! 戻す、があれば引き戻す（[`withdraw`]）。GitHub に聞くのは1回の処理で開いている PR の一覧の1回と、
//! 一覧にない件（merge されたか閉じた件）だけにする。
//!
//! GitHub の操作は時間がかかるので、`inner` のロックは持たずに行う。キューの書き込みと定期の処理は
//! `queue_lock` で1つずつにする。

use std::collections::HashSet;
use std::hash::{BuildHasher, RandomState};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use deck_agent::PrReviewer;
use deck_sources::{MergeQueueGitHub, QueuePr, SourceError};

use super::*;

/// 前の版（Deck が merge していたころ）の、`promote_branch` を進めるかを聞く判断待ちの ID の頭。
/// 新しくは作らない。残っていれば、答えると閉じるだけにする。
pub(super) const PROMOTE_PREFIX: &str = "merge-queue-promote:";

/// `promote_branch` を進めるかを聞く判断待ちか。
pub(crate) fn is_promote(id: &AttentionId) -> bool {
    id.0.starts_with(PROMOTE_PREFIX)
}

/// マージキューを使うリポジトリ1つの設定。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct QueueRepo {
    pub project: ProjectId,
    pub repo: RepoRef,
    /// merge する先のブランチ。
    pub base: String,
    /// キューに入れるときに PR に付けるラベル。ワークフローの `QUEUE_LABEL` と同じにする。
    pub label: String,
    /// `true` なら、統括 dot の `enqueue_pr` を承認を挟まずに行う。
    pub dot_enqueue_auto: bool,
    /// `true` なら、開いている PR を自動でキューに入れる。`agent_review` なら、独立レビューを通し、
    /// 決まり（順番・二重・`hold` ラベル）に当たらないものだけ。CI はワークフローが待つ。
    pub auto_enqueue: bool,
    /// `true` なら、`auto_enqueue` で入れる前に独立したレビュー担当が本文と差分を読み（[`review`]）、
    /// 通したものを決まり（順番・二重・`hold` ラベル）で確かめてから入れる。
    pub agent_review: bool,
    /// `true` なら、`agent_review` で Draft の PR も読む（head が [`review::DRAFT_QUIET_SECS`] 変わって
    /// いないものだけ）。入れるときに Ready にする。
    pub review_drafts: bool,
    /// 同時に動かす独立レビューの数。
    pub review_parallel: usize,
    /// `true` なら、GitHub の自動マージを待つ PR を、merge 先に1本ずつ追いつかせる（[`catch_up`]）。
    pub catch_up: bool,
    /// `true` なら、Dependabot の PR に更新の大きさのラベルを付ける（[`deps`]）。
    pub dependency_labels: bool,
}

/// 動いているサービスの版を調べる。本物は [`SystemDeployer`]。本番投入そのものはキューの外で行うので、
/// Deck は版を読むだけにする。
pub trait Deployer: Send + Sync {
    /// 動いているサービスの版。分からなければ `None`。
    fn running(&self) -> Option<RunningRelease>;
}

/// 動いているサービスの版。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RunningRelease {
    /// 版のコミット。
    pub commit: String,
    /// 版を作ったソースのリポジトリ（`owner/name`）。分からなければ `None`。
    /// 本番に入ったかを見るのは、このリポジトリのキューの件だけにする（ほかのリポジトリの件を Deck
    /// 自身のコミットと比べない）。分からない版では、どのリポジトリの件も見ない。
    pub repo: Option<String>,
}

impl RunningRelease {
    /// 版を作ったソースのリポジトリが `repo` か（大文字小文字は区別しない）。
    pub fn is_from(&self, repo: &RepoRef) -> bool {
        let Some((owner, name)) = self.repo.as_deref().and_then(|r| r.split_once('/')) else {
            return false;
        };
        same_repo(
            &RepoRef {
                owner: owner.to_string(),
                name: name.to_string(),
            },
            repo,
        )
    }
}

/// 動いている版を、実行ファイルのある版のフォルダ（`releases/<版>/bin/deck-service`）から読む
/// （[`release_of`]）。
#[derive(Debug, Default)]
pub struct SystemDeployer;

impl Deployer for SystemDeployer {
    fn running(&self) -> Option<RunningRelease> {
        release_of(&std::env::current_exe().ok()?)
    }
}

/// `…/releases/<版>/bin/deck-service` の版。`deploy/deckctl install` が版のフォルダに書く
/// `release.json` の `commit` と `repo`（`owner/name`）を読む。`repo` は前の版の `release.json` には
/// ないので、なくても読む（そのときは `repo` を `None` にし、本番に入ったかは見ない）。
/// `release.json` がないか `commit` がなければ、版の名前がコミットの形（16進）のときだけ、その名前を
/// コミットとみなす（リポジトリは分からない）。
pub(crate) fn release_of(path: &std::path::Path) -> Option<RunningRelease> {
    let bin = path.parent()?;
    let release = bin.parent()?;
    if bin.file_name()? != "bin" || release.parent()?.file_name()? != "releases" {
        return None;
    }
    let is_commit = |text: &str| !text.is_empty() && text.chars().all(|c| c.is_ascii_hexdigit());
    let info = std::fs::read_to_string(release.join("release.json"))
        .ok()
        .and_then(|text| serde_json::from_str::<serde_json::Value>(&text).ok());
    let recorded = info.as_ref().and_then(|info| {
        let commit = info["commit"].as_str().filter(|c| is_commit(c))?;
        let repo = info["repo"]
            .as_str()
            .map(str::trim)
            .filter(|r| {
                r.split_once('/')
                    .is_some_and(|(o, n)| !o.is_empty() && !n.is_empty())
            })
            .map(str::to_string);
        Some(RunningRelease {
            commit: commit.to_string(),
            repo,
        })
    });
    recorded.or_else(|| {
        let name = release.file_name()?.to_str()?;
        is_commit(name).then(|| RunningRelease {
            commit: name.to_string(),
            repo: None,
        })
    })
}

/// Ready にするのを断られた PR の覚え。
struct ReadyRefused {
    head: String,
    retry: withdraw::Retry,
    /// 断られたわけ（カードに出す）。
    why: String,
}

/// マージキューに要るもの。[`MergeQueue::new`] で作り、サービスを作ったあとに
/// [`Service::enable_merge_queue`] で渡す。
pub struct MergeQueue {
    pub repos: Vec<QueueRepo>,
    pub github: Arc<dyn MergeQueueGitHub>,
    pub deployer: Arc<dyn Deployer>,
    /// `auto_enqueue` で入れる前に PR を読む、独立したレビュー担当。
    pub reviewer: Arc<dyn PrReviewer>,
    jobs: Arc<std::sync::Mutex<review::Jobs>>,
    /// `true` ならレビューを別のスレッドでなくその場で動かす（テスト用）。
    review_inline: bool,
    /// 本番の版がまだ含まないと分かった（件, 本番の版）。同じ版のあいだは GitHub に聞き直さない。
    not_deployed: Mutex<HashSet<(MergeQueueEntryId, String)>>,
    /// 起動してから、前の版の件の引き継ぎ（[`Service::take_over_old_entries`]）を済ませたリポジトリ。
    taken_over: Mutex<HashSet<String>>,
    /// 自動の流れ（独立レビュー・`auto_enqueue`・承認なしの dot の `enqueue_pr`）に入れてよい PR か
    /// （[`gate`]）。
    pr_gate: gate::PrGate,
    /// 自動マージを待つ PR の追いつかせの覚え（[`catch_up`]）。
    catch_up: Mutex<catch_up::CatchUp>,
    /// 衝突で自動マージを外した PR の覚え（[`conflicts`]）。
    conflicts: Mutex<conflicts::Conflicts>,
    /// 停止中と保護中に外すときの覚え（[`take_off`]）。
    take_offs: Mutex<take_off::TakeOffs>,
    /// 定期の処理のこの回を始めたときの世代。書くと決めたあとに停止をまたいだら、送らない（#773）。
    permit: AtomicU64,
    /// 引き戻したあとキューに戻し、自動マージが有効になるのを待っている PR（リポジトリと番号）の、head と待つ
    /// 覚え（[`withdraw`]）。
    released: Mutex<HashMap<(String, u32), (String, withdraw::Retry)>>,
    /// Ready にするのを断られた PR（リポジトリと番号）の、head と頼み直す間隔の覚え（#2208）。
    ready_refused: Mutex<HashMap<(String, u32), ReadyRefused>>,
    /// 独立レビューが終わらずに止まっている PR の一覧（[`stuck`]）。
    stuck: Mutex<stuck::StuckLists>,
    /// Track を Todo に上げれば読み始める PR の一覧（[`adoption`]）。
    unadopted: Mutex<adoption::UnadoptedLists>,
    /// テストの案の判断待ちの覚え（[`test_ideas`]）。
    test_ideas: Mutex<test_ideas::Pending>,
    /// 2人目のレビュー担当（#685）。なければ1人目だけで読む。
    second_review: Option<SecondReview>,
    /// 外部 PR を出すために読んだ、開いている PR の一覧の覚え（[`external`]）。
    open_lists: external::OpenLists,
}

impl MergeQueue {
    pub fn new(
        repos: Vec<QueueRepo>,
        github: Arc<dyn MergeQueueGitHub>,
        deployer: Arc<dyn Deployer>,
        reviewer: Arc<dyn PrReviewer>,
    ) -> Self {
        Self {
            repos,
            github,
            deployer,
            reviewer,
            jobs: Default::default(),
            review_inline: false,
            not_deployed: Default::default(),
            taken_over: Default::default(),
            pr_gate: gate::default_gate(),
            catch_up: Default::default(),
            conflicts: Default::default(),
            take_offs: Default::default(),
            permit: Default::default(),
            released: Default::default(),
            ready_refused: Default::default(),
            stuck: Default::default(),
            unadopted: Default::default(),
            test_ideas: Default::default(),
            second_review: None,
            open_lists: Default::default(),
        }
    }

    /// 2人目のレビュー担当を足す（[`SecondReview`]、#685）。
    pub fn with_second_review(mut self, second: SecondReview) -> Self {
        self.second_review = Some(second);
        self
    }
}

fn same_repo(a: &RepoRef, b: &RepoRef) -> bool {
    a.owner.eq_ignore_ascii_case(&b.owner) && a.name.eq_ignore_ascii_case(&b.name)
}

fn short(sha: &str) -> &str {
    sha.get(..7).unwrap_or(sha)
}

fn entry_id(now: Timestamp, pr: &GitHubItem) -> MergeQueueEntryId {
    let random = RandomState::new().hash_one((pr, now.unix_secs()));
    MergeQueueEntryId(format!("mq{:x}-{random:016x}", now.unix_secs()))
}

fn in_repo<'a>(
    entries: &'a [MergeQueueEntry],
    config: &'a QueueRepo,
) -> impl Iterator<Item = &'a MergeQueueEntry> {
    entries
        .iter()
        .filter(|e| same_repo(e.pr.repo(), &config.repo) && e.base == config.base)
}

/// 看板のカードに出すバッジ。キューで処理が続いている件だけ。
pub(super) fn card_badge(
    entries: &[MergeQueueEntry],
    linked: impl Fn(&GitHubItem) -> bool,
) -> Option<CardBadge> {
    let entry = entries
        .iter()
        .filter(|e| e.state == MergeQueueState::Waiting && linked(&e.pr))
        .max_by_key(|e| e.enqueued_at)?;
    let rank = entries
        .iter()
        .filter(|e| {
            e.state == MergeQueueState::Waiting
                && e.pr.repo() == entry.pr.repo()
                && e.base == entry.base
                && e.position < entry.position
        })
        .count();
    let label = match rank {
        0 => "キュー 先頭".to_string(),
        n => format!("キュー {}番目", n + 1),
    };
    Some(CardBadge {
        label,
        tone: CardTone::Working,
    })
}

impl Service {
    /// マージキューを使えるようにする。1回だけ呼べる。
    pub fn enable_merge_queue(&self, queue: MergeQueue) -> Result<(), String> {
        self.merge_queue
            .set(queue)
            .map_err(|_| "マージキューはもう設定してある".to_string())
    }

    fn queue(&self) -> Result<&MergeQueue, ApiError> {
        self.merge_queue
            .get()
            .ok_or_else(|| invalid("マージキューを設定していない（config.json の merge_queue）"))
    }

    /// 処理が続いている件か。merge したあとはワークフローと deploy に任せるので、待っている件だけ。
    fn queue_active(&self, entry: &MergeQueueEntry) -> bool {
        entry.state == MergeQueueState::Waiting
    }

    /// 応答に出す件：処理が続いている件と、終わった件のうち新しいもの。
    pub(super) fn visible_queue(
        &self,
        entries: Vec<MergeQueueEntry>,
    ) -> (Vec<MergeQueueEntry>, Vec<MergeQueueEntry>) {
        let (active, mut finished): (Vec<_>, Vec<_>) =
            entries.into_iter().partition(|e| self.queue_active(e));
        finished.sort_by_key(|e| std::cmp::Reverse(e.updated_at));
        finished.truncate(MERGE_QUEUE_RECENT);
        (active, finished)
    }

    pub(super) fn queue_config(
        &self,
        project: &ProjectId,
        pr: &GitHubItem,
    ) -> Result<&QueueRepo, ApiError> {
        self.queue()?
            .repos
            .iter()
            .find(|c| &c.project == project && same_repo(&c.repo, pr.repo()))
            .ok_or_else(|| {
                invalid(format!(
                    "{} は企画 {project} のマージキューのリポジトリではない",
                    pr.repo().owner.clone() + "/" + &pr.repo().name
                ))
            })
    }

    fn queue_entries(&self) -> Result<Vec<MergeQueueEntry>, StoreError> {
        Ok(lock(&self.inner).store.state()?.merge_queue)
    }

    /// 1件を記録する。
    fn save_entry(&self, entry: &MergeQueueEntry) -> Result<(), StoreError> {
        let mut inner = lock(&self.inner);
        self.record(
            &mut inner,
            entry.updated_at,
            DeckEvent::MergeQueueUpdated(entry.clone()),
        )
    }

    /// PR をキューに入れる。キューに入れることが、merge 先への merge の承認になる。本番へ入れるのはキューの外。
    pub fn enqueue_pr(&self, request: EnqueuePrRequest) -> Result<MergeQueueEntry, ApiError> {
        let print = Self::fingerprint(MergeQueueRoute::EnqueuePr, "", &request);
        let _queue = lock(&self.queue_lock);
        let (entry, _) = self.once(&request.idempotency_key, print, || {
            // 保護中の範囲（#773 の個別排他）への書込みは、利用者の操作でも断る。
            self.bot_repo_exclusion_gate(&self.queue_config(&request.project, &request.pr)?.repo)?;
            // 利用者がカードから入れるのは、外部 PR を取り込む承認でもあるので、判定（[`gate`]）を通さない。
            let mut entry = self.new_entry(&request.project, &request.pr, None, false)?;
            self.hand_over(&mut entry)?;
            Ok((entry.clone(), vec![DeckEvent::MergeQueueUpdated(entry)]))
        })?;
        Ok(entry)
    }

    /// dot が頼み、利用者が許可した PR をキューに入れる。`dot_enqueue` が `auto`（利用者の許可を
    /// 挟まない）なら、Deck の作業セッションのブランチから出た PR（[`gate`]）だけを入れる。
    pub(super) fn enqueue_for_dot(
        &self,
        project: &ProjectId,
        pr: &GitHubItem,
        dot: &CoordinatorId,
    ) -> Result<MergeQueueEntry, ApiError> {
        let _queue = lock(&self.queue_lock);
        let unapproved = self.queue_config(project, pr)?.dot_enqueue_auto;
        let mut entry = self.new_entry(project, pr, Some(dot.clone()), unapproved)?;
        // 統括 bot の頼みによる外部発行は、停止のフェンスと台帳（#773）を通す。
        let ticket = self.hand_over_tracked(&mut entry)?;
        self.save_entry(&entry)?;
        self.bot_issue_settle(&ticket);
        Ok(entry)
    }

    /// PR にキューのラベルを付ける（記録はしない）。付けられなければ入れない。
    fn hand_over(&self, entry: &mut MergeQueueEntry) -> Result<(), ApiError> {
        let config = self.queue_config(&entry.project, &entry.pr)?;
        self.queue()?
            .github
            .add_label(&config.repo, entry.pr.number().0, &config.label)
            .map_err(upstream)?;
        entry.message = Some(format!(
            "Actions のキューに渡した（{} ラベル）",
            config.label
        ));
        Ok(())
    }

    /// [`Self::hand_over`] の、統括 bot 所有の外部発行用（#773）。送信の前に外部発行台帳へ着手を記録し
    /// （停止中・保護範囲なら送らずに断る）、結果を台帳に残す。前に送った結果が分からなければ、今の PR を読み、
    /// 付いていなければ間隔をあけて送り直す。entry を保存できたら呼ぶ側が
    /// [`Self::bot_issue_settle`] で追跡を終える。利用者が押した [`Self::enqueue_pr`] は bot の発行では
    /// ないので、これを通さない。
    fn hand_over_tracked(
        &self,
        entry: &mut MergeQueueEntry,
    ) -> Result<super::bot_control::IssueTicket, ApiError> {
        let config = self.queue_config(&entry.project, &entry.pr)?;
        let repo_id = format!("{}/{}", config.repo.owner, config.repo.name);
        let github = &self.queue()?.github;
        let number = entry.pr.number().0;
        let target = super::bot_control::IssueTarget {
            kind: super::bot_control::ledger::IssuanceKind::LabelAdd,
            repo: Some(&repo_id),
            pr: number,
            head_sha: &entry.head_sha,
            label: Some(&config.label),
            entry_id: Some(&entry.id.0),
        };
        let done = Some(format!(
            "Actions のキューに渡した（{} ラベル）",
            config.label
        ));
        // 前に送った結果が分からない。もう付いていれば、送らずに件だけを進める。
        if let Some(ticket) = self.bot_issue_unknown(&target)?
            && github
                .pr(&config.repo, number)
                .map_err(upstream)?
                .labels
                .contains(&config.label)
        {
            if !self.bot_repo_writable(&config.repo) {
                return Err(conflict("bot は停止中か、このリポジトリは保護中"));
            }
            entry.message = done;
            return Ok(ticket);
        }
        let ticket = self.bot_issue_begin(&target)?;
        match github.add_label(&config.repo, number, &config.label) {
            Ok(()) => {
                self.bot_issue_finish(&ticket, super::bot_control::IssueResult::Applied);
                entry.message = done;
                Ok(ticket)
            }
            Err(error) => {
                self.bot_issue_finish(&ticket, super::bot_control::IssueResult::of(&error));
                Err(upstream(error))
            }
        }
    }

    /// 入れる件を作る（記録はしない）。PR が開いていて Draft でなく、merge 先が設定のとおりで、
    /// まだキューにないことを確かめる。`gated` なら、利用者の承認を挟まないので、自動の流れに入れて
    /// よい PR（[`gate`]）かも確かめる。
    fn new_entry(
        &self,
        project: &ProjectId,
        pr: &GitHubItem,
        requested_by: Option<CoordinatorId>,
        gated: bool,
    ) -> Result<MergeQueueEntry, ApiError> {
        let config = self.queue_config(project, pr)?.clone();
        let entries = self.queue_entries()?;
        if entries.iter().any(|e| self.queue_active(e) && &e.pr == pr) {
            return Err(conflict(format!("{pr} はもうキューにある")));
        }
        let github = &self.queue()?.github;
        let found = github.pr(&config.repo, pr.number().0).map_err(upstream)?;
        if found.from_fork {
            return Err(conflict(
                "fork からの PR はキューに入れられない（人が確かめて GitHub で merge する）",
            ));
        }
        if gated {
            let state = lock(&self.inner).store.state()?;
            if let Err(reason) = (self.queue()?.pr_gate)(&state, &config.repo, &found) {
                return Err(conflict(format!(
                    "{reason}なので、承認なしにはキューに入れない（利用者がカードから入れる）"
                )));
            }
        }
        match found.state {
            PrState::Open => {}
            PrState::Draft => return Err(conflict("Draft の PR はキューに入れられない")),
            PrState::Merged | PrState::Closed => {
                return Err(conflict("閉じた PR はキューに入れられない"));
            }
        }
        if found.base != config.base {
            return Err(conflict(format!(
                "この PR の merge 先は {} で、キューの merge 先（{}）ではない",
                found.base, config.base
            )));
        }
        let now = self.clock.now();
        let position = in_repo(&entries, &config)
            .map(|e| e.position + 1)
            .max()
            .unwrap_or(0);
        Ok(MergeQueueEntry {
            id: entry_id(now, pr),
            project: project.clone(),
            pr: pr.clone(),
            title: found.title,
            url: found.url,
            base: config.base,
            head_sha: found.head_sha,
            state: MergeQueueState::Waiting,
            position,
            enqueued_at: now,
            updated_at: now,
            requested_by,
            updating_from: None,
            merge_sha: None,
            message: Some("キューに入れた".into()),
        })
    }

    /// 待っている件をキューから外す（PR の自動マージとラベルも外す）。merge したあとの件は外せない。
    pub fn remove_merge_queue_entry(
        &self,
        id: &MergeQueueEntryId,
        request: MergeQueueEntryRequest,
    ) -> Result<MergeQueueEntry, ApiError> {
        let print = Self::fingerprint(MergeQueueRoute::RemoveMergeQueueEntry, &id.0, &request);
        let _queue = lock(&self.queue_lock);
        let (entry, _) = self.once(&request.idempotency_key, print, || {
            let mut entry = self
                .queue_entries()?
                .into_iter()
                .find(|e| &e.id == id)
                .ok_or_else(|| not_found(format!("キューの {id}")))?;
            if entry.state != MergeQueueState::Waiting {
                return Err(conflict(format!("{}ので外せない", entry.state_label())));
            }
            let config = self.queue_config(&entry.project, &entry.pr)?;
            self.bot_repo_exclusion_gate(&config.repo)?;
            let queue = self.queue()?;
            // ラベルを外すだけでは、有効になった GitHub の自動マージが残り、チェックが通ると merge される。
            // これから動くワークフローも有効にしないよう、引き戻すときと同じように止める。
            let pr = queue
                .github
                .pr(&config.repo, entry.pr.number().0)
                .map_err(upstream)?;
            // 衝突の解けた PR に付け外ししている途中の印でも、ここからは止めるための印になる。
            self.keep_held(queue, config, pr.number);
            withdraw::stop_for_user(queue, config, &pr).map_err(upstream)?;
            entry.state = MergeQueueState::Removed;
            entry.updating_from = None;
            entry.updated_at = self.clock.now();
            entry.message = Some("キューから外した".into());
            Ok((entry.clone(), vec![DeckEvent::MergeQueueUpdated(entry)]))
        })?;
        Ok(entry)
    }

    /// 並びを変える。並びは Actions のキューがラベルを付けた順に決めるので、いつも断る。
    pub fn move_merge_queue_entry(
        &self,
        id: &MergeQueueEntryId,
        request: MoveMergeQueueEntryRequest,
    ) -> Result<MergeQueueEntry, ApiError> {
        let print = Self::fingerprint(MergeQueueRoute::MoveMergeQueueEntry, &id.0, &request);
        let _queue = lock(&self.queue_lock);
        let (entry, _) = self.once(&request.idempotency_key, print, || {
            let target = self
                .queue_entries()?
                .into_iter()
                .find(|e| &e.id == id)
                .ok_or_else(|| not_found(format!("キューの {id}")))?;
            Err::<(MergeQueueEntry, Vec<DeckEvent>), _>(conflict(format!(
                "{} の並びは Actions のキューがラベルを付けた順に決めるので、変えられない",
                target.pr
            )))
        })?;
        Ok(entry)
    }

    /// 定期の処理。設定のリポジトリごとに、件を PR の様子に合わせ、レビューを進める。GitHub の失敗は
    /// 次の回にやり直すので、ログに残すだけにする。
    pub fn advance_merge_queue(&self) -> Result<(), StoreError> {
        // 書いてよいかは、この世代の間だけ有効。停止をまたいだら、書く直前の確認で断る。
        let permit = self.bot_generation();
        // bot 一時停止（#773）：停止中は、統括 bot の新規の起動・指示・判断・書き込みを始めない。行うのは、
        // 自動レビューの実行と結果の保存、テストの案の行の照合（Deck の中の保存だけ）と、2つの外す操作
        // （[`take_off`]）だけ。
        if !self.bot_running() {
            self.keep_notices_fresh();
            let Some(queue) = self.merge_queue.get() else {
                return Ok(());
            };
            let result = {
                let _queue = lock(&self.queue_lock);
                queue
                    .repos
                    .iter()
                    .try_for_each(|config| self.advance_fenced_repo(queue, config))
            };
            self.reconcile_test_ideas(queue);
            return result;
        }
        // PR の節目は、マージキューを設定していなくても（CI の失敗など）書いているセッションに知らせる。
        self.send_pr_notices();
        let Some(queue) = self.merge_queue.get() else {
            return Ok(());
        };
        queue.permit.store(permit, Ordering::SeqCst);
        if let Err(error) = self.bot_settle_ledger() {
            eprintln!(
                "deck-service: 外部発行台帳を照合できない: {}",
                error.message
            );
        }
        let result = {
            let _queue = lock(&self.queue_lock);
            queue
                .repos
                .iter()
                .try_for_each(|config| report(config, self.advance_repo(queue, config)))
        };
        self.settle_test_ideas(queue);
        self.send_queue_notes();
        result
    }

    /// 停止中か保護中のリポジトリで行うこと：自動レビューの実行と結果の保存、2つの外す操作。片方の GitHub の
    /// 失敗で、もう片方を飛ばさない。`queue_lock` を持って呼ぶ。
    fn advance_fenced_repo(
        &self,
        queue: &MergeQueue,
        config: &QueueRepo,
    ) -> Result<(), StoreError> {
        self.forget_stuck(queue, config);
        self.forget_unadopted(queue, config);
        let mut open = take_off::OpenList::new(queue, config);
        report(config, self.take_off_only(queue, config, &mut open))?;
        report(config, self.review_only_repo(queue, config, &mut open))
    }

    /// 1つのリポジトリを進める。開いている PR の一覧を1回だけ読み、件を合わせてから、レビューを進める
    /// （この回に入れた件は次の回から合わせる）。
    fn advance_repo(&self, queue: &MergeQueue, config: &QueueRepo) -> Result<(), QueueError> {
        // bot 一時停止（#773）：保護中の範囲（個別排他）に重なる repo は、Running でも停止中と同じに扱う。件の
        // 更新・ラベル・キューへの投入は、排他が解けるまで始めない。
        if !self.bot_repo_writable(&config.repo) {
            return Ok(self.advance_fenced_repo(queue, config)?);
        }
        let entries = self.queue_entries()?;
        self.observe_deployed(queue, config, &entries)?;
        let mut open: Vec<QueuePr> = queue
            .github
            .open_prs(&config.repo, &config.base)?
            .into_iter()
            .filter(|pr| pr.base == config.base)
            .collect();
        let key = format!("{}/{}", config.repo.owner, config.repo.name).to_ascii_lowercase();
        let mut left = HashSet::new();
        if !lock(&queue.taken_over).contains(&key) {
            left = self.take_over_old_entries(queue, config, &mut open)?;
            if left.is_empty() {
                lock(&queue.taken_over).insert(key);
            }
        }
        let unfinished = self.withdraw_unfit(queue, config, &mut open)?;
        self.hold_left_behind(queue, config, &open)?;
        let advanced = self.advance_open(queue, config, &mut open, &unfinished, &left);
        self.note_unadopted(queue, config, &open)?;
        // ほかの PR の失敗で途中で終わっても、止めている PR は見る。
        self.keep_withheld(queue, config, &open, &unfinished)?;
        advanced
    }

    fn advance_open(
        &self,
        queue: &MergeQueue,
        config: &QueueRepo,
        open: &mut [QueuePr],
        unfinished: &[u32],
        left: &HashSet<MergeQueueEntryId>,
    ) -> Result<(), QueueError> {
        let entries = self.queue_entries()?;
        // ラベルを付け終えていない前の版の件と、引き戻しを終えていない件は、「ラベルがないので外れた」とみなさ
        // ない。
        let mut waiting: Vec<MergeQueueEntry> = in_repo(&entries, config)
            .filter(|e| e.state == MergeQueueState::Waiting && !left.contains(&e.id))
            .filter(|e| !unfinished.contains(&e.pr.number().0))
            .cloned()
            .collect();
        waiting.sort_by_key(|e| e.position);
        for entry in waiting {
            let found = open.iter().find(|pr| pr.number == entry.pr.number().0);
            self.follow(queue, config, entry, found)?;
        }
        if config.dependency_labels {
            self.label_dependency_updates(queue, config, open);
        }
        self.release_returned(queue, config, open, unfinished)?;
        if config.catch_up {
            self.restore_resolved(queue, config, open, unfinished)?;
            self.catch_up(queue, config, open);
        }
        if config.auto_enqueue {
            self.advance_reviews(queue, config, open.to_vec())?;
        }
        Ok(())
    }

    /// 起動して最初の回に1度だけ、前の版（Deck が merge していたころ）の件を引き継ぐ。
    ///
    /// - 本番に投入中だった件は、merge 済みに戻す（本番に入ったかは [`Self::observe_deployed`] が見る）。
    /// - 待っていた件で、PR にラベルがなく、一度も付けたことがないものは、キューに入れたことが merge の
    ///   承認だったので、ラベルを付けて Actions のキューに渡す。付けたことがあって外れたもの（ワークフローが
    ///   外した件）は、ふつうの処理で外れたことにする。
    ///
    /// ラベルを付けたと確かめられなかった件を返す。1つでもあれば、次の回に続きを行う。
    fn take_over_old_entries(
        &self,
        queue: &MergeQueue,
        config: &QueueRepo,
        open: &mut [QueuePr],
    ) -> Result<HashSet<MergeQueueEntryId>, QueueError> {
        let mut left = HashSet::new();
        let entries = self.queue_entries()?;
        for entry in in_repo(&entries, config) {
            match entry.state {
                MergeQueueState::Deploying => {
                    let mut entry = entry.clone();
                    entry.state = MergeQueueState::Merged;
                    entry.updated_at = self.clock.now();
                    entry.message = Some(format!(
                        "{} に merge 済み。本番に入ったかは動いている版で確かめる",
                        entry.base
                    ));
                    self.save_entry(&entry)?;
                }
                MergeQueueState::Waiting => {
                    let number = entry.pr.number().0;
                    let Some(pr) = open.iter_mut().find(|pr| pr.number == number) else {
                        continue;
                    };
                    let labeled = pr.labels.iter().any(|l| l == &config.label);
                    if labeled || pr.state != PrState::Open {
                        continue;
                    }
                    if queue
                        .github
                        .ever_labeled(&config.repo, number, &config.label)?
                    {
                        continue;
                    }
                    let mut entry = entry.clone();
                    entry.updating_from = None;
                    entry.head_sha = pr.head_sha.clone();
                    // Actions の実行を起こすラベルなので、キューに入れるときと同じ台帳の行にする。
                    self.bot_boundary("write:queue-label:+");
                    let ticket = match self.hand_over_tracked(&mut entry) {
                        Ok(ticket) => ticket,
                        Err(error) => {
                            eprintln!(
                                "deck-service: 前の版の件 {} をまだ引き継げない: {}",
                                entry.pr, error.message
                            );
                            left.insert(entry.id);
                            continue;
                        }
                    };
                    pr.labels.push(config.label.clone());
                    entry.updated_at = self.clock.now();
                    entry.message = Some(format!(
                        "Deck のキューがなくなったので、Actions のキューに渡した（{} ラベル）",
                        config.label
                    ));
                    self.save_entry(&entry)?;
                    self.bot_issue_settle(&ticket);
                }
                _ => {}
            }
        }
        Ok(left)
    }

    /// 待っている件を、PR の様子に合わせる。`found` は開いている PR の一覧にあった PR で、なければ
    /// merge されたか閉じたので、その PR だけを読む。外したときの理由はワークフローが PR に書く。
    fn follow(
        &self,
        queue: &MergeQueue,
        config: &QueueRepo,
        mut entry: MergeQueueEntry,
        found: Option<&QueuePr>,
    ) -> Result<(), QueueError> {
        let github = &*queue.github;
        let number = entry.pr.number().0;
        let label = config.label.as_str();
        let pr = match found {
            Some(pr) => pr.clone(),
            None => github.pr(&config.repo, number)?,
        };
        let labeled = pr.labels.iter().any(|l| l == label);
        let stop = match pr.state {
            PrState::Merged => {
                let sha = pr.merge_sha.clone().unwrap_or_default();
                let entries = self.queue_entries()?;
                entry.position = in_repo(&entries, config)
                    .map(|e| e.position + 1)
                    .max()
                    .unwrap_or(0);
                entry.state = MergeQueueState::Merged;
                entry.updating_from = None;
                entry.merge_sha = pr.merge_sha;
                entry.head_sha = pr.head_sha;
                entry.updated_at = self.clock.now();
                entry.message = Some(match labeled {
                    true => format!(
                        "Actions のキューが {} に merge した（{}）",
                        entry.base,
                        short(&sha)
                    ),
                    false => format!("{} に merge された（{}）", entry.base, short(&sha)),
                });
                self.save_entry(&entry)?;
                self.tell_dot(&entry);
                // ほかの PR を戻す PR なら、戻された PR のレビューの記録に「後で問題になった」を足す（#249）。
                self.note_revert(&config.repo, number, &pr.title, &pr.body);
                return Ok(());
            }
            PrState::Closed => {
                self.close_entered_review(&mut entry)?;
                Some("PR が閉じられたので外した".to_string())
            }
            PrState::Open | PrState::Draft if pr.base != entry.base => {
                // 外せたと確かめるまで、件は終わらせない。
                if !self.label_settled(queue, config, &entry, &pr) {
                    return Ok(());
                }
                Some(format!("merge 先が {} に変わったので外した", pr.base))
            }
            PrState::Draft | PrState::Open if !labeled => Some(format!(
                "Actions のキューから外れた（{label} ラベルがない。理由は PR のコメント）"
            )),
            PrState::Draft | PrState::Open => None,
        };
        if let Some(message) = stop {
            self.finish(entry, MergeQueueState::Failed, message)?;
            return Ok(());
        }
        let message = match stuck::not_turned_on(config, &pr) {
            true => {
                "キューにあり、自動マージが有効になるのを待っている（GitHub Actions が動いていないと進まない）"
            }
            false => "Actions のキューで順番を待っている",
        };
        if entry.head_sha != pr.head_sha
            || entry.updating_from.is_some()
            || entry.message.as_deref() != Some(message)
        {
            entry.head_sha = pr.head_sha;
            entry.updating_from = None;
            entry.updated_at = self.clock.now();
            entry.message = Some(message.into());
            self.save_entry(&entry)?;
        }
        Ok(())
    }

    /// 自動でキューに入れ、入れた件と台帳の控えを返す。件の記録は呼ぶ側がし、記録したら
    /// [`Self::bot_issue_settle`] で追跡を終える。調べている間に head が変わっていたら入れず、次の回にもう一度
    /// 見る。
    fn auto_add(
        &self,
        config: &QueueRepo,
        item: &GitHubItem,
        pr: &QueuePr,
        message: String,
    ) -> Option<(MergeQueueEntry, super::bot_control::IssueTicket)> {
        let mut entry = match self.new_entry(&config.project, item, None, true) {
            Ok(entry) => entry,
            Err(error) => {
                eprintln!(
                    "deck-service: マージキュー {}/{} の #{} を自動で入れられなかった: {}",
                    config.repo.owner, config.repo.name, pr.number, error.message
                );
                return None;
            }
        };
        if entry.head_sha != pr.head_sha {
            eprintln!(
                "deck-service: マージキュー {}/{} の #{} は調べている間に push があったので、次の回に見直す",
                config.repo.owner, config.repo.name, pr.number
            );
            return None;
        }
        entry.message = Some(message);
        // ラベルを付ける直前に、停止のフェンス・保護範囲を台帳の取引の内側で再照合する（#773）。
        // 停止が先なら送らず、次の回に見直す。
        match self.hand_over_tracked(&mut entry) {
            Ok(ticket) => {
                if let Some(queue) = self.merge_queue.get().filter(|_| config.agent_review) {
                    self.hold_if_moved(queue, config, pr);
                }
                Some((entry, ticket))
            }
            Err(error) => {
                eprintln!(
                    "deck-service: マージキュー {}/{} の #{} に Actions のラベルを付けられなかった: {}",
                    config.repo.owner, config.repo.name, pr.number, error.message
                );
                None
            }
        }
    }

    /// merge 済みの件のうち、動いているサービスの版が merge のコミットを含むようになったものを「本番に
    /// 投入済み」にする。本番投入はキューの外で行う。動いている版が分からないとき、版を作ったリポジトリが
    /// `config` のものでないか分からないときは何もしない（「本番待ち」とも言わない）。同じ版で含まないと
    /// 分かった件は、版が変わるまで聞き直さない。
    fn observe_deployed(
        &self,
        queue: &MergeQueue,
        config: &QueueRepo,
        entries: &[MergeQueueEntry],
    ) -> Result<(), QueueError> {
        let merged: Vec<&MergeQueueEntry> = in_repo(entries, config)
            .filter(|e| e.state == MergeQueueState::Merged && e.merge_sha.is_some())
            .collect();
        if merged.is_empty() {
            return Ok(());
        }
        let Some(release) = queue.deployer.running() else {
            return Ok(());
        };
        // 動いている版は1つのリポジトリ（Deck 自身）のもの。ほかのリポジトリの件をそのコミットと比べると
        // 毎回 404 になるので、版を作ったリポジトリのキューだけを見る。分からない版（前の版の
        // release.json）では見ない。
        if !release.is_from(&config.repo) {
            return Ok(());
        }
        let running = release.commit;
        for entry in merged {
            let seen = (entry.id.clone(), running.clone());
            if lock(&queue.not_deployed).contains(&seen) {
                continue;
            }
            let sha = entry.merge_sha.as_deref().unwrap_or_default();
            // 判定の失敗でこのリポジトリのキュー全体を止めない。ログに出して次の tick でやり直す。
            match queue.github.contains(&config.repo, sha, &running) {
                Ok(true) => {
                    let message = format!("本番に入った（{}）", short(&running));
                    self.finish(entry.clone(), MergeQueueState::Deployed, message)?;
                }
                Ok(false) => {
                    lock(&queue.not_deployed).insert(seen);
                }
                Err(error) => {
                    eprintln!(
                        "deck-service: マージキュー {}/{}: 本番の版の判定に失敗: {error}",
                        config.repo.owner, config.repo.name
                    );
                    return Ok(());
                }
            }
        }
        Ok(())
    }

    /// 前の版が出した、`promote_branch`（main）を進めるかの判断待ちに答える。Deck はもう main を進め
    /// ないので、閉じるだけにする（main は利用者が確かめて進める）。
    pub(super) fn answer_promote(
        &self,
        id: &AttentionId,
        request: &AnswerRequest,
        print: String,
    ) -> Result<AttentionItem, ApiError> {
        let (item, _) = self.once(&request.idempotency_key, print, || {
            let mut item = lock(&self.inner).store.attention(id)?;
            if item.status != AttentionStatus::Open {
                return Err(conflict("この判断待ちはもう閉じている"));
            }
            check_answer(&item, &request.answer)?;
            let now = self.clock.now();
            item.status = AttentionStatus::Dismissed;
            item.answer = Some(request.answer.clone());
            item.resolved_at = Some(now);
            let events = vec![DeckEvent::AttentionResolved(AttentionResolved {
                id: id.clone(),
                status: item.status,
                answer: item.answer.clone(),
                resolved_at: now,
                resolution: None,
            })];
            Ok((item, events))
        })?;
        Ok(item)
    }

    /// 件を終わりの状態にして記録し、頼んだ dot に知らせる。
    fn finish(
        &self,
        mut entry: MergeQueueEntry,
        state: MergeQueueState,
        message: String,
    ) -> Result<(), StoreError> {
        entry.state = state;
        entry.updating_from = None;
        entry.updated_at = self.clock.now();
        entry.message = Some(message);
        self.save_entry(&entry)?;
        self.tell_dot(&entry);
        Ok(())
    }

    /// dot が頼んだ件の結果を、その dot に知らせる。merge と本番投入は判断が要らないので送らず、数だけ
    /// 覚えて次の発言に添える（分け方は `dot_workers::needs_dot`）。
    fn tell_dot(&self, entry: &MergeQueueEntry) {
        let Some(dot) = &entry.requested_by else {
            return;
        };
        if let Err(kind) =
            super::dot_workers::needs_dot(&super::dot_workers::DotNotice::Queue(entry.state))
        {
            lock(&self.dot_workers).count_quiet(dot, kind);
            return;
        }
        let text = format!(
            "［Deck からの自動の知らせ］マージキューに入れた PR の結果です。\nPR: {} {}\n状態: {}\n{}",
            entry.pr,
            entry.title,
            entry.state_label(),
            entry.message.as_deref().unwrap_or("")
        );
        lock(&self.queue_notes).push((dot.clone(), entry.pr.repo().clone(), text));
    }

    /// たまった dot への知らせを送る。`queue_lock` を持たずに呼ぶ（`runtime` を取るので）。
    fn send_queue_notes(&self) {
        let notes = std::mem::take(&mut *lock(&self.queue_notes));
        if notes.is_empty() {
            return;
        }
        let mut runtime = lock(&self.runtime);
        for (dot, repo, text) in notes {
            self.queue_dot_result(runtime.as_mut(), &dot, vec![repo], text);
        }
    }
}

/// 1つのリポジトリの GitHub の失敗をログに出し、次のリポジトリへ進む。
fn report(config: &QueueRepo, result: Result<(), QueueError>) -> Result<(), StoreError> {
    match result {
        Ok(()) => Ok(()),
        Err(QueueError::Store(error)) => Err(error),
        Err(QueueError::Source(error)) => {
            eprintln!(
                "deck-service: マージキュー {}/{}: {error}",
                config.repo.owner, config.repo.name
            );
            Ok(())
        }
    }
}

/// 定期の処理の失敗。GitHub の失敗は次の回にやり直す。
#[derive(Debug)]
enum QueueError {
    Store(StoreError),
    Source(SourceError),
}

impl From<StoreError> for QueueError {
    fn from(error: StoreError) -> Self {
        QueueError::Store(error)
    }
}

impl From<SourceError> for QueueError {
    fn from(error: SourceError) -> Self {
        QueueError::Source(error)
    }
}

pub(super) mod notices;
pub(crate) use notices::{NOTICES_FILE, NoticeMemory, WORK_GUIDE};
pub(super) mod adoption;
mod catch_up;
mod conflicts;
mod deps;
mod done_checks;
mod external;
mod gate;
mod incidents;
pub(super) use gate::adopted as adopted_column;
pub(crate) use incidents::{INCIDENTS_FILE, Incidents};
mod prechecks;
mod reread;
mod review;
pub use review::SecondReview;
pub(super) mod review_costs;
mod review_findings;
mod review_scores;
pub(crate) use review_findings::{REVIEW_FINDINGS_FILE, ReviewFindings};
mod rules;
pub(super) mod stuck;
mod take_off;
mod test_ideas;
mod test_map;
mod withdraw;
pub(super) use review::{card_badge as review_badge, visible_reviews};
pub(super) use take_off::NotWithdrawn;
#[cfg(test)]
mod tests;
