//! Codex の取り込み待ち（#90）。終わった Codex の写しを調べ、変更があれば、利用者が取り込むか捨てるか7日たつまで、
//! 同じ作業を bot と Deck の自動の開始に始めさせず、作業フォルダを片付けない。利用者が始めるものと、前からある
//! Claude の会話は止めない。守りではないので、ほかの作業と新しい Codex も止めない。
//!
//! 印は `end.json`（[`crate::codex_workshop`]）に残し、起動のときに読んでメモリに持つ。守りを解くのと同じ `runtime` の
//! 鍵の中で「調べ中」を付けるので、守りが解けてから印が付くまでの間に始まるものはない。待機の起動では、調べず、
//! 期限切れにせず、書かない。
//!
//! 終わる途中の Codex と、前の起動の守りのある Codex には、まだ印がない。始めるのと片付けるのを決める所では、
//! これも待っているものに数える（[`Service::codex_to_import`]）。
//!
//! `runtime` の鍵の中では、メモリの印だけを付ける。`end.json` は後で書き、書く前に落ちたものは起動のときに拾う。
//!
//! 鍵の順は `codex_tidying` → `checkpoint_slot` → `runtime` → `codex_ends` → `codex_waits`。`codex_waits` はメモリの
//! 読み書きの間だけ持ち、持ったまま、ほかの鍵を取らない。`end.json` を読んで書き直すのは、`codex_ends` の中で行う。

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use deck_api::{
    AgentSession, ApiError, AttentionId, AttentionItem, AttentionKind, AttentionStatus,
    BindingTarget, DeckEvent, Provider, RepoRef, SessionId, SessionRole, SessionState,
    TimeoutDefault, Timestamp, TrackId, TrackItem, WorkRef,
};
use deck_store::{ExecutorGuard, StoredState};
use serde_json::{Value, json};

use super::checkpoints::uses_dir;
use super::dot_writes::same_repo;
use super::executor_guard::GUARDED;
use super::moved::MovedMemo;
use super::{Service, conflict, internal, lock, tracks};
use crate::codex_copy::CodexCopies;
use crate::codex_import::{self, Import, Look, State};
use crate::codex_workshop::{CodexWorkshop, End, Outcome, Waiting};

/// 取り込み待ちの作業を、bot か Deck が始めようとしたときの断り。
pub(super) const CODEX_IMPORT_WAIT: &str = "この作業は Codex の取り込み待ちで、利用者が変更の差分を見ているので、始め直さない。\
     利用者が取り込むか捨てるか、7日たつまで待つ";
/// bot への知らせに添える文。
pub(super) const CODEX_IMPORT_NOTE: &str =
    "利用者が Codex の変更の差分を見ています。この作業は始め直さないでください。";
/// 取り込みを待つ長さ（秒）。
const WAIT_SECS: i64 = 7 * 24 * 60 * 60;
/// 利用者への知らせを閉じるまで（秒）。
const NOTICE_SECS: i64 = 7 * 24 * 60 * 60;
const NOT_WAITING: &str = "この会話は、Codex の取り込み待ちではない";

/// 取り込みを待っている会話。
#[derive(Debug, Clone)]
pub(super) struct Wait {
    /// Issue の作業フォルダ。
    dir: Option<PathBuf>,
    /// 調べるのに失敗した。起動し直すまで、定期の調べは繰り返さない。
    unlookable: bool,
}

/// 作業の会話が、取り込み待ちの Codex のほかに、見張るものを持たないか：最後に始めたものが取り込み待ちで、
/// ほかの会話は Codex か、正常に終わったものか、その Codex より前に止まったもの（`stopped_before`）。
fn only_waits_for_import(
    work: &[&AgentSession],
    waiting: &[SessionId],
    mut stopped_before: impl FnMut(&AgentSession) -> bool,
) -> bool {
    let last = work.iter().max_by_key(|s| (s.started_at, &s.id));
    let quiet = |s: &&AgentSession| {
        s.provider == Provider::Codex || s.state == SessionState::Done || stopped_before(s)
    };
    last.is_some_and(|last| waiting.contains(&last.id)) && work.iter().all(quiet)
}

/// 取り込みを、もう待たないと決まっているか（終わり方があるか、読めないまま捨てた）。
fn import_closed(workshop: &dyn CodexWorkshop, id: &SessionId) -> bool {
    workshop.is_dropped(id) || workshop.end(id).is_ok_and(|end| end.outcome.is_some())
}

/// 書き終えていない取り込みの計画と、仮のファイルを消す。
fn abandon_plan(copies: &CodexCopies, id: &SessionId) {
    if let Err(error) = codex_import::abandon(copies, id) {
        eprintln!("deck-service: {id} の取り込みの計画を消せない: {error}");
    }
}

/// 会話が紐づく作業。
fn works_of<'a>(state: &'a StoredState, id: &'a SessionId) -> impl Iterator<Item = &'a WorkRef> {
    let own = state.bindings.iter().filter(move |b| &b.session == id);
    own.filter_map(|b| match &b.target {
        BindingTarget::Work(work) => Some(work),
        _ => None,
    })
}

/// 2つの会話が、別の Issue のものか。紐づく Issue のない会話は、別とは言わない。
fn on_other_issues(state: &StoredState, one: &SessionId, other: &SessionId) -> bool {
    let mut own = works_of(state, one).peekable();
    let shared = |a: &WorkRef| {
        works_of(state, other).any(|b| a.issue.0 == b.issue.0 && same_repo(&a.repo, &b.repo))
    };
    own.peek().is_some() && !own.any(shared)
}

/// Track がつないでいる Issue の番号とリポジトリ。
fn issues_of<'a>(state: &'a StoredState, id: &'a TrackId) -> Vec<(&'a RepoRef, u32)> {
    let track = state.tracks.iter().find(|track| &track.id == id);
    let links = track.into_iter().flat_map(|track| &track.links);
    links
        .filter_map(|link| match &link.item {
            TrackItem::Issue(item) => Some((item.repo(), item.number().0)),
            _ => None,
        })
        .collect()
}

impl Service {
    fn waiting_ids(&self) -> Vec<SessionId> {
        lock(&self.codex_waits).keys().cloned().collect()
    }

    /// この会話が、取り込みを待っているか（調べ中も入る）。
    pub(super) fn awaits_import(&self, id: &SessionId) -> bool {
        lock(&self.codex_waits).contains_key(id)
    }

    /// 取り込み待ちになるかもしれないか。終わる途中の Codex には、まだ印がない。
    pub(super) fn may_await_import(&self, id: &SessionId) -> bool {
        if self.awaits_import(id) {
            return true;
        }
        let Some(workshop) = self.codex_workshop.get() else {
            return false;
        };
        let kept = workshop.kept().is_ok_and(|kept| kept.contains(id));
        kept && !import_closed(workshop.as_ref(), id)
    }

    /// 取り込みを待っている会話と、これから待つかもしれない会話（終わる途中と、前の起動の守りのある Codex）。
    fn codex_to_import(&self) -> Vec<SessionId> {
        // 印は、守りや Codex の控えから外す前に付く。先にそちらを読めば、取りこぼさない。
        let mut ids = self.unreleased_codex();
        ids.retain(|id| self.may_await_import(id));
        ids.extend(self.waiting_ids());
        ids.sort();
        ids.dedup();
        ids
    }

    /// 印の付いた会話と、今の起動の終わる途中の Codex。前の起動の守りだけのものは入らない（期限がないので）。
    fn codex_marked_or_ending(&self) -> Vec<SessionId> {
        // [`Self::codex_to_import`] と同じく、印の付く前のものを先に読む。
        let mut ids = self.ending_codex();
        ids.retain(|id| self.may_await_import(id));
        ids.extend(self.waiting_ids());
        ids
    }

    /// bot と Deck の自動の開始への断り。取り込み待ちでなければ `None`。
    pub(super) fn import_refusal(
        &self,
        state: &StoredState,
        targets: &[BindingTarget],
    ) -> Option<&'static str> {
        if !self.targets_await_import(state, targets) {
            return None;
        }
        let known = self.codex_marked_or_ending();
        // 前の起動の守りだけなら、7日の期限も捨てる操作もないので、そう言わない。
        Some(match self.works_among(state, &known, targets) {
            true => CODEX_IMPORT_WAIT,
            false => GUARDED,
        })
    }

    /// 取り込みを、もう待たないと決まっている会話か。
    pub(super) fn codex_import_closed(&self, id: &SessionId) -> bool {
        let workshop = self.codex_workshop.get();
        workshop.is_some_and(|workshop| import_closed(workshop.as_ref(), id))
    }

    /// `targets` のどれかが、取り込み待ちの作業か。
    pub(super) fn targets_await_import(
        &self,
        state: &StoredState,
        targets: &[BindingTarget],
    ) -> bool {
        let waiting = self.codex_to_import();
        !waiting.is_empty() && self.works_among(state, &waiting, targets)
    }

    fn works_among(
        &self,
        state: &StoredState,
        waiting: &[SessionId],
        targets: &[BindingTarget],
    ) -> bool {
        let named: Vec<(&RepoRef, u32)> = targets
            .iter()
            .filter_map(|target| match target {
                BindingTarget::Work(work) => Some((&work.repo, work.issue.0)),
                _ => None,
            })
            .collect();
        // 作業を名指ししていなければ、Track の Issue の全部を見る。
        let wanted = match named.is_empty() {
            false => named,
            true => targets
                .iter()
                .filter_map(|target| match target {
                    BindingTarget::Track(id) => Some(issues_of(state, id)),
                    _ => None,
                })
                .flatten()
                .collect(),
        };
        waiting.iter().any(|id| {
            works_of(state, id).any(|work| {
                let same = |(repo, issue): &(&RepoRef, u32)| {
                    work.issue.0 == *issue && same_repo(&work.repo, repo)
                };
                wanted.iter().any(same)
            })
        })
    }

    /// 取り込み待ちの作業を持つ Track。
    pub(super) fn tracks_awaiting_import(&self, state: &StoredState) -> BTreeSet<TrackId> {
        self.tracks_among(state, &self.codex_to_import())
    }

    /// 取り込み待ちの Codex を持つ Track。前の起動の守りだけのものは入らない。止まりの知らせの文が使う。
    pub(super) fn tracks_with_import(&self, state: &StoredState) -> BTreeSet<TrackId> {
        self.tracks_among(state, &self.codex_marked_or_ending())
    }

    fn tracks_among(&self, state: &StoredState, waiting: &[SessionId]) -> BTreeSet<TrackId> {
        if waiting.is_empty() {
            return BTreeSet::new();
        }
        let waits = |id: &&TrackId| {
            self.works_among(state, waiting, &[BindingTarget::Track((*id).clone())])
        };
        let ids = state.tracks.iter().map(|track| &track.id);
        ids.filter(waits).cloned().collect()
    }

    /// 止まりの見張りから外す Track。取り込み待ちの Codex が始まった後に動いて失敗したか止まった会話と、別の
    /// Issue の会話があれば、外さない。
    pub(super) fn tracks_quiet_for_import(&self, state: &StoredState) -> BTreeSet<TrackId> {
        let waiting = self.codex_marked_or_ending();
        if waiting.is_empty() {
            return BTreeSet::new();
        }
        let mut memo = MovedMemo::default();
        let mut moved = memo.round();
        let quiet = |track: &&deck_api::Track| {
            let ids = tracks::track_session_ids(track, &state.bindings);
            let work: Vec<_> = state
                .sessions
                .iter()
                .filter(|s| ids.contains(&s.id) && s.role == Some(SessionRole::Work))
                .collect();
            let codex: Vec<_> = work.iter().filter(|s| waiting.contains(&s.id)).collect();
            only_waits_for_import(&work, &waiting, |session| {
                let at = moved.get(lock(&self.inner).store.as_ref(), &session.id);
                at.is_some_and(|at| {
                    codex.iter().any(|codex| {
                        codex.started_at.is_some_and(|started| at <= started)
                            && !on_other_issues(state, &session.id, &codex.id)
                    })
                })
            })
        };
        let quiet = state.tracks.iter().filter(quiet);
        quiet.map(|track| track.id.clone()).collect()
    }

    /// 利用者がこの作業を始めると、取り込めなくなることがあるか（画面の確かめの窓が出す）。
    pub fn codex_import_waits(&self, target: &BindingTarget) -> Result<bool, ApiError> {
        let state = lock(&self.inner).store.state()?;
        Ok(self.targets_await_import(&state, std::slice::from_ref(target)))
    }

    /// `dir` が、取り込み待ちの作業フォルダか、それを含むか。
    pub(super) fn holds_for_import(&self, dir: &Path) -> bool {
        // [`Self::codex_to_import`] と同じく、印の付く前のものを先に読む。
        let mut ids = self.unreleased_codex();
        ids.retain(|id| !self.awaits_import(id) && self.may_await_import(id));
        let mut folders: Vec<PathBuf> = ids.iter().filter_map(|id| self.session_cwd(id)).collect();
        let waits = lock(&self.codex_waits);
        folders.extend(waits.values().filter_map(|wait| wait.dir.clone()));
        let mut folders = folders.iter();
        folders.any(|folder| folder.to_str().is_some_and(|cwd| uses_dir(cwd, dir)))
    }

    /// `end.json` を読んで書き直す。`change` が `false` を返せば、書かない。
    pub(super) fn update_end(
        &self,
        workshop: &dyn CodexWorkshop,
        id: &SessionId,
        change: impl FnOnce(&mut End) -> bool,
    ) -> Result<End, String> {
        let _ends = lock(&self.codex_ends);
        let mut end = workshop.end(id).map_err(|error| error.to_string())?;
        if change(&mut end) {
            workshop
                .set_end(id, &end)
                .map_err(|error| error.to_string())?;
        }
        Ok(end)
    }

    /// 終わった Codex の会話に「調べ中」を付ける。守りを解いたのと同じ `runtime` の鍵の中で呼ぶので、メモリに
    /// 付けるだけで、`end.json` は [`Service::settle_codex_waits`] が書く。
    pub(super) fn note_codex_ended(&self, id: &SessionId) {
        let Some(workshop) = self.codex_workshop.get() else {
            return;
        };
        // 写しのない会話（起こせなくて、もう消したもの）は、待つものがない。
        match workshop.kept() {
            Ok(kept) if !kept.contains(id) => return,
            Ok(_) => {}
            Err(error) => eprintln!("deck-service: Codex の写しの一覧を読めない: {error}"),
        }
        if !import_closed(workshop.as_ref(), id) {
            self.mark_waiting(id, self.session_cwd(id));
        }
    }

    fn mark_waiting(&self, id: &SessionId, dir: Option<PathBuf>) {
        let wait = Wait {
            dir,
            unlookable: false,
        };
        lock(&self.codex_waits).entry(id.clone()).or_insert(wait);
    }

    fn session_cwd(&self, id: &SessionId) -> Option<PathBuf> {
        let state = lock(&self.inner).store.state().ok()?;
        let session = state.sessions.into_iter().find(|s| &s.id == id)?;
        session.cwd.map(PathBuf::from)
    }

    fn begin_wait(&self, workshop: &dyn CodexWorkshop, id: &SessionId, dir: Option<PathBuf>) {
        if workshop.is_dropped(id) {
            return;
        }
        let now = self.clock.now();
        let standby = self.standby;
        let end = self.update_end(workshop, id, |end| {
            let first = end.outcome.is_none() && end.waiting.is_none() && !standby;
            if first {
                end.waiting = Some(Waiting {
                    since: now,
                    changes: None,
                    overdue_told: false,
                });
            }
            first
        });
        match end {
            Ok(end) if end.outcome.is_some() => {
                // 期限切れを残した後、知らせる前に落ちた。
                if matches!(end.outcome, Some((Outcome::Expired, _))) && !end.told {
                    lock(&self.codex_untold).insert(id.clone());
                }
                return;
            }
            Ok(_) => {}
            // 読めなければ、待つ側に倒す。
            Err(error) => eprintln!("deck-service: {id} の Codex の終わり方を残せない: {error}"),
        }
        self.mark_waiting(id, dir);
    }

    /// 起動のときに、記録から印を読む。調べている途中で落ちたもの、守りを解いた後に印を付ける前に落ちたものも拾う。
    pub(super) fn load_codex_waits(&self) {
        let Some(workshop) = self.codex_workshop.get() else {
            return;
        };
        let kept = match workshop.kept() {
            Ok(kept) => kept,
            Err(error) => return eprintln!("deck-service: Codex の写しの一覧を読めない: {error}"),
        };
        for id in kept {
            let row = lock(&self.inner).store.executor_binding(&id);
            let row = match row {
                Ok(Some(row)) => row,
                Ok(None) => continue,
                Err(error) => {
                    eprintln!("deck-service: {id} の Codex の予約を読めない: {error}");
                    continue;
                }
            };
            // まだ守っているものは、解くときに付ける。
            if row.guard == ExecutorGuard::Live {
                continue;
            }
            let cwd = self.session_cwd(&id);
            self.begin_wait(workshop.as_ref(), &id, cwd);
        }
    }

    /// 取り込み待ちを終える。
    fn end_import_wait(
        &self,
        workshop: &dyn CodexWorkshop,
        id: &SessionId,
        outcome: Outcome,
    ) -> bool {
        let now = self.clock.now();
        let written = self.update_end(workshop, id, |end| {
            end.outcome = Some((outcome, now));
            end.waiting = None;
            true
        });
        if let Err(error) = written {
            eprintln!("deck-service: {id} の Codex の終わり方を残せない: {error}");
            return false;
        }
        self.release_wait(id);
        true
    }

    fn release_wait(&self, id: &SessionId) {
        lock(&self.codex_waits).remove(id);
        // 待たせていた開始を、見直す。
        self.queue_dirty
            .store(true, std::sync::atomic::Ordering::SeqCst);
    }

    /// 定期の処理：調べ中のものを調べ、7日たったものを期限切れにする。待機の起動では何もしない。
    pub fn settle_codex_waits(&self) {
        let Some(workshop) = self.codex_workshop.get().filter(|_| !self.standby) else {
            return;
        };
        for id in self.waiting_ids() {
            // 写しを読んでいる間に、無視されるものを消したり、利用者の操作が重なったりしないように。
            let _reading = lock(&self.codex_tidying);
            self.settle_codex_wait(workshop.as_ref(), &id);
        }
        let untold: Vec<_> = lock(&self.codex_untold).iter().cloned().collect();
        for id in untold {
            self.tell_import_expired(workshop.as_ref(), &id);
        }
    }

    fn settle_codex_wait(&self, workshop: &dyn CodexWorkshop, id: &SessionId) {
        let Some(wait) = lock(&self.codex_waits).get(id).cloned() else {
            return;
        };
        if workshop.is_dropped(id) {
            lock(&self.codex_waits).remove(id);
            return;
        }
        // 読めない版には、書かない。いつから待つかも分からないので、すぐに知らせる。
        let Ok(end) = workshop.end(id) else {
            let ask = "Codex の終わり方の記録を読めないので、変更を取り込めません。捨てるまで、この作業は自動で始まりません。";
            self.tell_about_import(&format!("codex-import-unreadable:{id}"), id, ask);
            return;
        };
        if end.outcome.is_some() {
            lock(&self.codex_waits).remove(id);
            return;
        }
        if end.waiting.is_none() {
            // 終わったときは、メモリに印を付けただけ。
            self.begin_wait(workshop, id, wait.dir);
        }
        let Some(waiting) = workshop.end(id).ok().and_then(|end| end.waiting) else {
            return;
        };
        let overdue = waiting.since.secs_until(self.clock.now()) >= WAIT_SECS;
        match workshop
            .copies()
            .map(|copies| codex_import::progress(copies, id))
        {
            // 書き終えた後、終わり方を残す前に落ちた。
            Some(Ok(Some(import))) if import.state == State::Done => {
                self.end_import_wait(workshop, id, Outcome::Applied);
            }
            // 途中のものは、期限で手放さない。
            Some(Ok(Some(_))) => {
                if overdue && !waiting.overdue_told {
                    self.tell_import_overdue(workshop, id);
                }
            }
            Some(Err(error)) => {
                eprintln!("deck-service: {id} の取り込みの計画を読めない: {error}");
                if overdue && !waiting.overdue_told {
                    self.tell_import_overdue(workshop, id);
                }
            }
            Some(Ok(None)) | None if overdue => {
                if self.end_import_wait(workshop, id, Outcome::Expired) {
                    self.tell_import_expired(workshop, id);
                }
            }
            Some(Ok(None)) | None => {
                if waiting.changes.is_none()
                    && !wait.unlookable
                    && let Err(error) = self.look_at_waiting(workshop, id)
                {
                    let why = error.message;
                    eprintln!("deck-service: {id} の Codex の変更を調べられない: {why}");
                    if let Some(wait) = lock(&self.codex_waits).get_mut(id) {
                        wait.unlookable = true;
                    }
                }
            }
        }
    }

    /// 写しを調べて、変更の数を残す。変更がなければ、待つのをやめる。`codex_tidying` を持って呼ぶ。
    fn look_at_waiting(
        &self,
        workshop: &dyn CodexWorkshop,
        id: &SessionId,
    ) -> Result<(), ApiError> {
        let session = self.owned_session(id)?;
        let state = lock(&self.inner).store.state()?;
        let row = lock(&self.inner).store.executor_binding(id)?;
        let repo = works_of(&state, id).next().map(|work| work.repo.clone());
        let (Some(dir), Some(repo), Some(row)) = (session.cwd, repo, row) else {
            return Err(internal("作業フォルダ、Issue、予約のどれかが分からない"));
        };
        let login = Path::new(&row.binding.codex_home).join("auth.json");
        let slot = self.checkpoint_slot(id);
        let _writes = slot.as_deref().map(lock);
        let changes = workshop
            .look(id, Path::new(&dir), &repo, &login)
            .map_err(internal)?;
        if changes == 0 {
            self.end_import_wait(workshop, id, Outcome::Unchanged);
            return Ok(());
        }
        self.update_end(workshop, id, |end| {
            let waiting = end.waiting.as_mut().filter(|_| end.outcome.is_none());
            waiting.map(|w| w.changes = Some(changes)).is_some()
        })
        .map_err(internal)?;
        Ok(())
    }

    /// 期限切れを知らせ、知らせたことを残す。知らせられなければ、次の回にやり直す。
    fn tell_import_expired(&self, workshop: &dyn CodexWorkshop, id: &SessionId) {
        let ask = "Codex の変更を7日たっても取り込まなかったので、取り込み待ちをやめました。この作業は、また自動で始まります。\
                   写しは、あと7日残します。";
        if !self.tell_about_import(&format!("codex-import-expired:{id}"), id, ask) {
            lock(&self.codex_untold).insert(id.clone());
            return;
        }
        lock(&self.codex_untold).remove(id);
        let written = self.update_end(workshop, id, |end| {
            end.told = true;
            true
        });
        if let Err(error) = written {
            eprintln!("deck-service: {id} の知らせたことを残せない: {error}");
        }
    }

    /// 途中で止まったまま7日たったことを、1回だけ知らせる。
    fn tell_import_overdue(&self, workshop: &dyn CodexWorkshop, id: &SessionId) {
        let ask = "Codex の変更の取り込みが途中で止まったまま、7日たちました。続けるか捨てるまで、この作業は自動で始まりません。";
        if !self.tell_about_import(&format!("codex-import-overdue:{id}"), id, ask) {
            return;
        }
        let written = self.update_end(workshop, id, |end| {
            let waiting = end.waiting.as_mut();
            waiting.map(|waiting| waiting.overdue_told = true).is_some()
        });
        if let Err(error) = written {
            eprintln!("deck-service: {id} の知らせたことを残せない: {error}");
        }
    }

    /// 利用者に1回知らせる。知らせてあるか、知らせられれば `true`。
    fn tell_about_import(&self, key: &str, id: &SessionId, ask: &str) -> bool {
        let now = self.clock.now();
        let item = AttentionItem {
            id: AttentionId(key.into()),
            kind: AttentionKind::Blocked,
            status: AttentionStatus::Open,
            ask: ask.into(),
            options: Vec::new(),
            multi_select: false,
            recommended: None,
            work: None,
            session: Some(id.clone()),
            permission: None,
            answer: None,
            created_at: now,
            resolved_at: None,
            deadline: Timestamp::from_unix_secs(now.unix_secs() + NOTICE_SECS),
            on_timeout: TimeoutDefault::Cancel,
            premise: None,
            replaces: None,
            resolution: None,
            risk: None,
            high_impact: None,
            by_policy: None,
            reversal: None,
            display: None,
        };
        let mut inner = lock(&self.inner);
        if inner.store.attention(&AttentionId(key.into())).is_ok() {
            return true;
        }
        let recorded = self.record(&mut inner, now, DeckEvent::AttentionOpened(item));
        if let Err(error) = &recorded {
            eprintln!("deck-service: {id} の取り込みのことを知らせられない: {error}");
        }
        recorded.is_ok()
    }

    /// 起動のとき、公開の前に、書いている途中で落ちた取り込みを続ける。作業フォルダの場所が決まった後に呼ぶ。
    pub fn recover_codex_imports(&self) {
        let workshop = self.codex_workshop.get();
        let Some(workshop) = workshop.filter(|_| !self.standby) else {
            return;
        };
        let Some(copies) = workshop.copies() else {
            return;
        };
        // 終わり方を残した後、計画を消す前に落ちたもの。続けずに、仮のファイルごと消す。
        for (id, _) in codex_import::unfinished(copies).unwrap_or_default() {
            if self.codex_import_closed(&id) {
                abandon_plan(copies, &id);
            }
        }
        self.mark_unfinished_codex_imports(copies);
        for (id, import) in self.resume_codex_imports(copies) {
            let why = match import {
                Ok(import) => match import.state {
                    State::Done => {
                        self.end_import_wait(workshop.as_ref(), &id, Outcome::Applied);
                        continue;
                    }
                    State::Stopped(halt) => halt.to_string(),
                    State::Writing => continue,
                },
                Err(error) => error.to_string(),
            };
            let ask = format!("Codex の変更の取り込みを、続けられませんでした。{why}");
            self.tell_about_import(&format!("codex-import-stopped:{id}"), &id, &ask);
        }
    }

    /// 利用者の操作（見る・取り込む・捨てる）の前の確かめ。
    fn import_session(&self, id: &SessionId) -> Result<(Arc<dyn CodexWorkshop>, End), ApiError> {
        if self.standby {
            return Err(conflict("待機の起動では、Codex の変更を扱わない"));
        }
        let workshop = self.codex_workshop.get().cloned();
        let workshop = workshop.ok_or_else(|| conflict(NOT_WAITING))?;
        if !self.awaits_import(id) {
            return Err(conflict(NOT_WAITING));
        }
        let end = workshop.end(id).map_err(internal)?;
        Ok((workshop, end))
    }

    /// 取り込みを待つ会話の変更（見る）。まだ調べていなければ、調べる。写しの大きさに応じて、数分かかることがある。
    pub fn codex_changes(&self, id: &SessionId) -> Result<Look, ApiError> {
        let _reading = lock(&self.codex_tidying);
        let (workshop, _) = self.import_session(id)?;
        let copies = workshop.copies().ok_or_else(|| conflict(NOT_WAITING))?;
        let looked = || codex_import::looked(copies, id).map_err(internal);
        if let Some(look) = looked()? {
            return Ok(look);
        }
        self.look_at_waiting(workshop.as_ref(), id)?;
        looked()?.ok_or_else(|| conflict(NOT_WAITING))
    }

    /// 見せた変更（`version`）を取り込み、書き終えれば、待つのをやめる。
    pub fn take_codex_changes(
        &self,
        id: &SessionId,
        version: &str,
        picked: &BTreeSet<String>,
    ) -> Result<Import, ApiError> {
        let _reading = lock(&self.codex_tidying);
        let (workshop, _) = self.import_session(id)?;
        let copies = workshop.copies().ok_or_else(|| conflict(NOT_WAITING))?;
        let import = self.import_codex_changes(copies, id, version, picked)?;
        self.note_import(workshop.as_ref(), id, &import);
        Ok(import)
    }

    /// 途中で止まった取り込みを続ける。
    pub fn continue_codex_changes(&self, id: &SessionId) -> Result<Import, ApiError> {
        let _reading = lock(&self.codex_tidying);
        let (workshop, _) = self.import_session(id)?;
        let copies = workshop.copies().ok_or_else(|| conflict(NOT_WAITING))?;
        let import = self.continue_codex_import(copies, id)?;
        self.note_import(workshop.as_ref(), id, &import);
        Ok(import)
    }

    fn note_import(&self, workshop: &dyn CodexWorkshop, id: &SessionId, import: &Import) {
        if import.state == State::Done {
            self.end_import_wait(workshop, id, Outcome::Applied);
        }
    }

    /// 取り込まずに捨てる。途中まで書いて止まったものは、書いた分が作業フォルダに残る。
    pub fn drop_codex_changes(&self, id: &SessionId) -> Result<(), ApiError> {
        let _reading = lock(&self.codex_tidying);
        let slot = self.checkpoint_slot(id);
        let _writes = slot.as_deref().map(lock);
        if self.standby {
            return Err(conflict("待機の起動では、Codex の変更を扱わない"));
        }
        let workshop = self.codex_workshop.get().cloned();
        let workshop = workshop.filter(|_| self.awaits_import(id));
        let workshop = workshop.ok_or_else(|| conflict(NOT_WAITING))?;
        if workshop.end(id).is_ok() {
            if !self.end_import_wait(workshop.as_ref(), id, Outcome::Discarded) {
                return Err(internal("捨てたことを記録できない"));
            }
        } else {
            // 読めない `end.json` は書き換えない（知らない版の写しは消さない）。捨てた印を隣に置く。
            workshop.set_dropped(id).map_err(internal)?;
            self.release_wait(id);
        }
        // 書いている途中の計画が残ると、次の起動が続けてしまう。
        if let Some(copies) = workshop.copies() {
            abandon_plan(copies, id);
        }
        Ok(())
    }

    /// `deck_state` の、取り込み待ちの Codex の会話の行に、始め直さないように添える。
    pub(crate) fn mark_codex_waits(&self, summary: &mut Value) {
        let sessions = summary.get_mut("sessions").and_then(Value::as_array_mut);
        for session in sessions.into_iter().flatten() {
            if let Some(id) = session["id"].as_str()
                && self.awaits_import(&SessionId(id.into()))
            {
                session["note"] = json!(CODEX_IMPORT_NOTE);
            }
        }
    }
}

#[cfg(test)]
mod tests;
mod view;
