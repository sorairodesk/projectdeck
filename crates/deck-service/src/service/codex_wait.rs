//! Codex の取り込み待ち（#90）。終わった Codex の写しを調べ、変更があれば、利用者が取り込むか捨てるか7日たつまで、
//! 同じ作業を bot と Deck の自動の開始に始めさせず、作業フォルダを片付けない。利用者が始めるものと、前からある
//! Claude の会話は止めない。守りではないので、ほかの作業と新しい Codex も止めない。
//!
//! 印は `end.json`（[`crate::codex_workshop`]）に残し、起動のときに読んでメモリに持つ。守りを解くのと同じ `runtime` の
//! 鍵の中で「調べ中」を付けるので、守りが解けてから印が付くまでの間に始まるものはない。待機の起動では、調べず、
//! 期限切れにせず、書かない。
//!
//! 鍵の順は `codex_tidying` → `checkpoint_slot` → `runtime` → `codex_waits`。`codex_waits` を持ったまま、ほかの鍵を
//! 取らない。`end.json` を読んで書き直すのは、この鍵の中で行う。

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use deck_api::{
    ApiError, AttentionId, AttentionItem, AttentionKind, AttentionStatus, BindingTarget, DeckEvent,
    RepoRef, SessionId, TimeoutDefault, Timestamp, TrackId, TrackItem, WorkRef,
};
use deck_store::{ExecutorGuard, StoredState};
use serde_json::{Value, json};

use super::checkpoints::uses_dir;
use super::dot_writes::same_repo;
use super::{Service, conflict, internal, lock};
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

/// 会話が紐づく作業。
fn works_of<'a>(state: &'a StoredState, id: &'a SessionId) -> impl Iterator<Item = &'a WorkRef> {
    let own = state.bindings.iter().filter(move |b| &b.session == id);
    own.filter_map(|b| match &b.target {
        BindingTarget::Work(work) => Some(work),
        _ => None,
    })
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
        kept && workshop.end(id).is_ok_and(|end| end.outcome.is_none())
    }

    /// `targets` のどれかが、取り込み待ちの作業か。
    pub(super) fn targets_await_import(
        &self,
        state: &StoredState,
        targets: &[BindingTarget],
    ) -> bool {
        let waiting = self.waiting_ids();
        if waiting.is_empty() {
            return false;
        }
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
        if lock(&self.codex_waits).is_empty() {
            return BTreeSet::new();
        }
        let waits = |id: &&TrackId| {
            self.targets_await_import(state, &[BindingTarget::Track((*id).clone())])
        };
        let ids = state.tracks.iter().map(|track| &track.id);
        ids.filter(waits).cloned().collect()
    }

    /// 利用者がこの作業を始めると、取り込めなくなることがあるか（画面の確かめの窓が出す）。
    pub fn codex_import_waits(&self, target: &BindingTarget) -> Result<bool, ApiError> {
        let state = lock(&self.inner).store.state()?;
        Ok(self.targets_await_import(&state, std::slice::from_ref(target)))
    }

    /// `dir` が、取り込み待ちの作業フォルダか、それを含むか。
    pub(super) fn holds_for_import(&self, dir: &Path) -> bool {
        let waits = lock(&self.codex_waits);
        let mut folders = waits.values().filter_map(|wait| wait.dir.as_deref());
        folders.any(|folder| folder.to_str().is_some_and(|cwd| uses_dir(cwd, dir)))
    }

    /// `end.json` を読んで書き直す。`change` が `false` を返せば、書かない。
    pub(super) fn update_end(
        &self,
        workshop: &dyn CodexWorkshop,
        id: &SessionId,
        change: impl FnOnce(&mut End) -> bool,
    ) -> Result<End, String> {
        let _waits = lock(&self.codex_waits);
        let mut end = workshop.end(id).map_err(|error| error.to_string())?;
        if change(&mut end) {
            workshop
                .set_end(id, &end)
                .map_err(|error| error.to_string())?;
        }
        Ok(end)
    }

    /// 終わった Codex の会話に「調べ中」を付ける。守りを解いたのと同じ `runtime` の鍵の中で呼ぶ。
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
        let cwd = self.session_cwd(id);
        self.begin_wait(workshop.as_ref(), id, cwd);
    }

    fn session_cwd(&self, id: &SessionId) -> Option<PathBuf> {
        let state = lock(&self.inner).store.state().ok()?;
        let session = state.sessions.into_iter().find(|s| &s.id == id)?;
        session.cwd.map(PathBuf::from)
    }

    fn begin_wait(&self, workshop: &dyn CodexWorkshop, id: &SessionId, dir: Option<PathBuf>) {
        let now = self.clock.now();
        let standby = self.standby;
        let end = self.update_end(workshop, id, |end| {
            let first = end.outcome.is_none() && end.waiting.is_none() && !standby;
            if first {
                end.waiting = Some(Waiting {
                    since: now,
                    changes: None,
                });
            }
            first
        });
        match end {
            Ok(end) if end.outcome.is_some() => return,
            Ok(_) => {}
            // 読めなければ、待つ側に倒す。
            Err(error) => eprintln!("deck-service: {id} の Codex の終わり方を残せない: {error}"),
        }
        let wait = Wait {
            dir,
            unlookable: false,
        };
        lock(&self.codex_waits).insert(id.clone(), wait);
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
        lock(&self.codex_waits).remove(id);
        // 待たせていた開始を、見直す。
        self.queue_dirty
            .store(true, std::sync::atomic::Ordering::SeqCst);
        true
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
    }

    fn settle_codex_wait(&self, workshop: &dyn CodexWorkshop, id: &SessionId) {
        let Some(wait) = lock(&self.codex_waits).get(id).cloned() else {
            return;
        };
        // 読めない版には、書かない。
        let Ok(end) = workshop.end(id) else {
            return;
        };
        if end.outcome.is_some() {
            lock(&self.codex_waits).remove(id);
            return;
        }
        match workshop
            .copies()
            .map(|copies| codex_import::progress(copies, id))
        {
            Some(Ok(Some(import))) => {
                // 書き終えた後、終わり方を残す前に落ちた。途中のものは、期限で手放さない。
                if import.state == State::Done {
                    self.end_import_wait(workshop, id, Outcome::Applied);
                }
                return;
            }
            Some(Err(error)) => {
                return eprintln!("deck-service: {id} の取り込みの計画を読めない: {error}");
            }
            Some(Ok(None)) | None => {}
        }
        let Some(waiting) = end.waiting else {
            // 前に書けなかった。
            return self.begin_wait(workshop, id, wait.dir);
        };
        if waiting.since.secs_until(self.clock.now()) >= WAIT_SECS {
            if self.end_import_wait(workshop, id, Outcome::Expired) {
                self.tell_import_expired(id);
            }
        } else if waiting.changes.is_none()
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

    fn tell_import_expired(&self, id: &SessionId) {
        let ask = "Codex の変更を7日たっても取り込まなかったので、取り込み待ちをやめました。この作業は、また自動で始まります。\
                   写しは、あと7日残します。";
        self.tell_about_import(&format!("codex-import-expired:{id}"), id, ask);
    }

    /// 利用者に1回知らせる。
    fn tell_about_import(&self, key: &str, id: &SessionId, ask: &str) {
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
        if let Err(error) = self.record(&mut inner, now, DeckEvent::AttentionOpened(item)) {
            eprintln!("deck-service: {id} の取り込みのことを知らせられない: {error}");
        }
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
        let (workshop, _) = self.import_session(id)?;
        match self.end_import_wait(workshop.as_ref(), id, Outcome::Discarded) {
            true => Ok(()),
            false => Err(internal("捨てたことを記録できない")),
        }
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
