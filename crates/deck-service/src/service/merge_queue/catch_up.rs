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
//!   衝突している PR と、作者が「まだ入れない」と宣言した PR（`hold` ラベル・`WIP:` の題、#93）は飛ばす。
//! - `merge:priority` ラベルの PR は、番号に関わらず先に見る（#93）。今 merge できる PR やチェックの
//!   走っている PR を追い越して止めることはせず、次に追いつかせる1本になる。
//! - 衝突している PR は、自動マージを外して書いているセッションに知らせ、解けたら付け直す
//!   （[`super::conflicts`]）。
//!
//! 追いつかせた直後はチェックがまだ登録されていないことがあるので、[`GRACE_SECS`] のあいだはその PR を
//! 待つ。待つ PR が [`STUCK_SECS`] たっても同じ head のまま動かなければ（自動マージが動かない、チェックが
//! 始まらないなど）、その PR は飛ばして次へ進む。追いつかせた PR（結果の分からない PR も）は、head が変わる
//! まで押し直さない。GitHub が断ったなど、反映されないと分かっている PR だけは、断られるたびに倍に延ばす間隔
//! （[`refused_wait`]）をあけて押し直す。断られた回数の少ない PR を先にするので、断られ続ける PR が何本あっても、
//! まだ断られていない PR に順番が回る。利用制限と、つながらない・認証切れで送れなかった分は、その PR のせいでは
//! ないので数えない（#1186）。それらと、利用制限かもしれない断り（403）のあとは、[`RESCAN_SECS`] のあいだ、その
//! リポジトリの PR を読みも押しもしない。
//!
//! 押した相手の head は [`CatchUp::asked`] に覚える。取り込みで差分の位置がずれても、その結果だと確かめられれば
//! レビューを引き継ぐ（[`MergeQueue::caught_up_by_deck`]、#855）。
//!
//! GitHub に聞く回数を抑えるため、候補の PR とその head が前の回と同じなら、[`RESCAN_SECS`] たつまで
//! 読み直さない（merge されれば候補が変わるので、すぐ読み直す）。覚えはメモリだけに持つので、再起動の
//! あとは初めから見直す。
//!
//! 設定（`merge_queue` の `catch_up`）を `false` にすれば止まり、GitHub の設定は何も変えていないので
//! 元どおりになる。

use std::collections::{HashMap, HashSet};

use deck_sources::{BranchState, QueuePr, WEB_FLOW};

use super::super::bot_control::{Tracked, WriteOp};
use super::rules::{declared_hold, queue_order};
use super::take_off::log_write;
use super::withdraw::refused_wait;
use super::*;

/// 追いつかせた PR を、チェックが見えなくても待つ時間。
pub(super) const GRACE_SECS: i64 = 300;
/// 1本の PR が merge されるのを待つ上限。過ぎたら、その PR は飛ばす。
pub(super) const STUCK_SECS: i64 = 1800;
/// 候補が変わらないときに、GitHub を読み直す間隔。
pub(super) const RESCAN_SECS: i64 = 120;
/// 「Update branch」を頼んでから、結果のコミットができるまでの上限（GitHub との時計のずれも、この中とみなす）。
/// ふつうは数秒で、過ぎたものは読み直す。
const MERGED_WITHIN_SECS: i64 = 60;

/// PR の1つの head（リポジトリ, 番号, head）。リポジトリは `owner/name` を小文字にしたもの。
type Head = (String, u32, String);

/// 追いつかせの覚え。
#[derive(Debug, Default)]
pub(super) struct CatchUp {
    /// リポジトリごとの、最後に追いつかせた PR と時刻。
    last: HashMap<String, (u32, Timestamp)>,
    /// 追いつかせた（結果の分からないものも含む）head。head が変わるまで押し直さない。
    tried: HashSet<Head>,
    /// PR ごとの、最後に「Update branch」を頼んだ head と時刻。送っていないと分かった分と、衝突を見た分
    /// （[`MergeQueue::forget_asked`]）は消す。
    asked: HashMap<(String, u32), (String, Timestamp)>,
    /// 断られた head と、最後の時刻、続けて断られた回数（1から）。間隔があくまで候補にせず、次の PR に進む。
    refused: HashMap<Head, (Timestamp, u32)>,
    /// リポジトリごとの、最後に 403 か 429 で断られたか、つながらなかった時刻。
    limited: HashMap<String, Timestamp>,
    /// merge されるのを待ち始めた時刻。
    waiting: HashMap<Head, Timestamp>,
    /// リポジトリごとの、最後に読んだ候補（番号と head）と時刻。
    scanned: HashMap<String, (Vec<(u32, String)>, Timestamp)>,
}

/// 候補を見た結果。
enum Scan {
    /// 待つ PR がある。`fresh` なら GitHub がまだ計算していないので、次の回にも読み直す。
    Wait { fresh: bool },
    /// 追いつかせる PR（番号と head）。なければ `None`。
    Update(Option<(u32, String)>),
}

/// 断られた文 `why` が、GitHub の利用制限か。403 は権限の断りにも使われるので、文でも見分ける。
pub(super) fn rate_limited(why: &str) -> bool {
    let text = why.to_ascii_lowercase();
    let limit = text.contains("rate limit") || text.contains("abuse detection");
    why.contains("HTTP 429") || (why.contains("HTTP 403") && limit)
}

impl MergeQueue {
    /// `pr` の今の head が、Deck が `before` に頼んだ「Update branch」の結果のコミットか：親が `before` と
    /// merge 先にあるコミットの2つで、GitHub が、頼んでから [`MERGED_WITHIN_SECS`] のうちに作っている。
    /// 確かめられなければ `false`。
    ///
    /// GitHub の画面で衝突を直したコミットも、親と作り手は同じ形になる。衝突していれば「Update branch」は
    /// 断られるので、頼んだすぐあとにできたものだけを結果とみなす。
    pub(super) fn caught_up_by_deck(&self, config: &QueueRepo, pr: &QueuePr, before: &str) -> bool {
        let key = (super::conflicts::repo_name(config), pr.number);
        let asked = lock(&self.catch_up).asked.get(&key).cloned();
        let Some((_, at)) = asked.filter(|(head, _)| head == before) else {
            return false;
        };
        let found = || -> Result<bool, SourceError> {
            let commits = self.github.pr_commits(&config.repo, pr.number)?;
            let Some(commit) = commits.iter().find(|c| c.sha == pr.head_sha) else {
                return Ok(false);
            };
            let [first, second] = commit.parents.as_slice() else {
                return Ok(false);
            };
            let after = commit.committed_at.unix_secs() - at.unix_secs();
            Ok(first == before
                && after.abs() <= MERGED_WITHIN_SECS
                && commit.committer.as_deref() == Some(WEB_FLOW)
                && self.github.contains(&config.repo, second, &config.base)?)
        };
        found().unwrap_or_else(|error| {
            eprintln!(
                "deck-service: {}#{} の追いつかせの結果を確かめられないので、読み直す: {error}",
                key.0, key.1
            );
            false
        })
    }

    /// `number` の PR が衝突した。このあとにできる取り込みのコミットは、人が衝突を直したものかもしれないので、
    /// 頼んだ覚えを消す。
    pub(super) fn forget_asked(&self, config: &QueueRepo, number: u32) {
        let key = (super::conflicts::repo_name(config), number);
        lock(&self.catch_up).asked.remove(&key);
    }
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
        let mut candidates: Vec<&QueuePr> = open
            .iter()
            .filter(|pr| {
                pr.auto_merge
                    && pr.state == PrState::Open
                    && !pr.from_fork
                    && pr.base == config.base
                    && declared_hold(pr).is_none()
                    && !super::withdraw::held(pr)
            })
            .collect();
        candidates.sort_by_key(|pr| queue_order(pr));
        let heads: Vec<(u32, String)> = candidates
            .iter()
            .map(|pr| (pr.number, pr.head_sha.clone()))
            .collect();
        let now = self.clock.now();
        let elapsed = |since: &Timestamp| now.unix_secs() - since.unix_secs();
        {
            let mut memory = lock(&queue.catch_up);
            let current = |(repo, number, head): &Head| {
                repo != &key || heads.iter().any(|(n, h)| n == number && h == head)
            };
            memory.tried.retain(current);
            memory.refused.retain(|head, _| current(head));
            memory.waiting.retain(|head, _| current(head));
            memory
                .asked
                .retain(|(repo, n), _| repo != &key || open.iter().any(|pr| pr.number == *n));
            if memory
                .limited
                .get(&key)
                .is_some_and(|at| elapsed(at) < RESCAN_SECS)
            {
                return Ok(());
            }
            if let Some((number, at)) = memory.last.get(&key)
                && heads.iter().any(|(n, _)| n == number)
                && elapsed(at) < GRACE_SECS
            {
                return Ok(());
            }
            if let Some((seen, at)) = memory.scanned.get(&key)
                && seen == &heads
                && elapsed(at) < RESCAN_SECS
            {
                return Ok(());
            }
        }
        let scan = self.scan(queue, config, &key, &candidates, now)?;
        let mut memory = lock(&queue.catch_up);
        match scan {
            Scan::Wait { fresh: true } => {
                memory.scanned.remove(&key);
                Ok(())
            }
            Scan::Wait { fresh: false } | Scan::Update(None) => {
                memory.scanned.insert(key, (heads, now));
                Ok(())
            }
            Scan::Update(Some((number, head))) => {
                memory.scanned.remove(&key);
                memory.tried.insert((key.clone(), number, head.clone()));
                // PR を読むのに時間がかかることがあるので、送る直前の時刻を覚える。
                let asked = (head.clone(), self.clock.now());
                memory.asked.insert((key.clone(), number), asked);
                drop(memory);
                let target = queue.write_target(config, number, &head);
                let result = self.bot_tracked_write(WriteOp::UpdateBranch, &target, || {
                    queue.github.update_branch(&config.repo, number, &head)
                });
                log_write(config, number, "追いつかせ", &result);
                let mut memory = lock(&queue.catch_up);
                match result {
                    Tracked::Applied | Tracked::Accepted => {
                        memory.last.insert(key, (number, now));
                    }
                    Tracked::Indeterminate(_) => {}
                    // 送っていないので、押した印を外してやり直す。
                    Tracked::Held => {
                        memory.asked.remove(&(key.clone(), number));
                        memory.tried.remove(&(key, number, head));
                    }
                    Tracked::Unreached(_) => {
                        memory.asked.remove(&(key.clone(), number));
                        memory.limited.insert(key.clone(), now);
                        memory.tried.remove(&(key, number, head));
                    }
                    Tracked::NotSent(why) => {
                        memory.asked.remove(&(key.clone(), number));
                        if why.contains("HTTP 403") || why.contains("HTTP 429") {
                            memory.limited.insert(key.clone(), now);
                        }
                        let head = (key, number, head);
                        memory.tried.remove(&head);
                        if !rate_limited(&why) {
                            // 断られ続ける PR を毎回は押さず、その間はほかの PR を進める。
                            let times = memory.refused.get(&head).map_or(0, |(_, times)| *times);
                            memory.refused.insert(head, (now, times.saturating_add(1)));
                        }
                    }
                }
                Ok(())
            }
        }
    }

    /// 候補を優先の PR から、その中は古い番号から見て、待つ PR があるか、追いつかせる PR を決める。
    fn scan(
        &self,
        queue: &MergeQueue,
        config: &QueueRepo,
        key: &str,
        candidates: &[&QueuePr],
        now: Timestamp,
    ) -> Result<Scan, SourceError> {
        // 待つ PR。待ち始めてから上限を過ぎていれば、飛ばして `None`。
        let wait = |number: u32, head: &str| {
            let mut memory = lock(&queue.catch_up);
            let since = *memory
                .waiting
                .entry((key.to_owned(), number, head.to_owned()))
                .or_insert(now);
            now.unix_secs() - since.unix_secs() < STUCK_SECS
        };
        let mut next = None;
        // 前に断られ、また押してよい PR（断られた回数, 番号, head）。
        let mut again = Vec::new();
        for pr in candidates {
            let branch = queue.github.branch(&config.repo, pr.number)?;
            let head = branch.head_sha;
            match branch.state {
                // merge されるのを待つ。GitHub がまだ計算していない PR も、次の回に見直す。
                BranchState::Mergeable if wait(pr.number, &head) => {
                    return Ok(Scan::Wait { fresh: false });
                }
                BranchState::Unknown if wait(pr.number, &head) => {
                    return Ok(Scan::Wait { fresh: true });
                }
                BranchState::Blocked
                    if queue.github.checks(&config.repo, &head)?.running
                        && wait(pr.number, &head) =>
                {
                    return Ok(Scan::Wait { fresh: false });
                }
                // 衝突は直すまで追いつかせられない。自動マージを外して知らせる（#93）。
                BranchState::Conflicted => {
                    self.withdraw_conflicted(queue, config, pr, &head);
                }
                BranchState::Behind if next.is_none() => {
                    // 覚えはメモリだけなので、再起動の前に送って結果の分からない head は台帳で見分ける。
                    let (tried, refused) = {
                        let memory = lock(&queue.catch_up);
                        let head = (key.to_owned(), pr.number, head.clone());
                        (
                            memory.tried.contains(&head),
                            memory.refused.get(&head).copied(),
                        )
                    };
                    if tried || self.bot_update_pending(&config.repo, pr.number, &head) {
                        continue;
                    }
                    if let Some((at, times)) = refused {
                        if now.unix_secs() - at.unix_secs() >= refused_wait(times - 1) {
                            again.push((times, pr.number, head));
                        }
                        continue;
                    }
                    if !queue.github.checks(&config.repo, &head)?.failed {
                        next = Some((pr.number, head));
                    }
                }
                _ => {}
            }
        }
        // まだ断られていない PR がなければ、断られた回数の少ない順（同じなら候補の順）に押し直す。
        again.sort_by_key(|(times, ..)| *times);
        for (_, number, head) in again {
            if next.is_none() && !queue.github.checks(&config.repo, &head)?.failed {
                next = Some((number, head));
            }
        }
        Ok(Scan::Update(next))
    }
}
