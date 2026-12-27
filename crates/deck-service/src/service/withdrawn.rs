//! 採用を外したか終えた作業に、その前に頼んでいたことを渡さない（#1709）。
//!
//! 作業中や保護中の会話へ bot と窓口が送った発言は、渡せるようになるまで順番を待つ（`send_queue.rs`）。版の切り替えで
//! 止めた作業への続きも待つ（`update_pause.rs`）。頼んだときの採用（`dot_writes.rs`・`charter.rs`）を、待つ間に
//! 利用者が取り消したら、渡さずに外す。
//!
//! 見るのは、待っている間に外れたかどうか。採用していない作業へあとから頼んだもの（利用者が承認した送信など）は、
//! 今までどおり渡す。利用者の発言も渡す。
//!
//! 外れたあとで bot が新しく頼むときは、[`Service::adoption_withdrawn`] で見て、承認の設定が「自動」でも聞く。夜の
//! 再開も選ばない（#1636）。再起動・更新で止まったターンの続きも、そのターンの間に取り消されていれば頼まない
//! （[`Service::cancelled_in_turn`]、#2162）。

use std::sync::atomic::Ordering;

use deck_api::*;
use deck_store::{
    BotMessage, BotMessageState, QueueTarget, StoreError, StoredState, TrackColumnAt,
};

use super::bot_send::session_repos;
use super::dot_workers::{WORKER_NOTICE, clip, tracks_of};
use super::merge_queue::adopted_column;
use super::quoted::quoted;
use super::send_queue::drop_unmarked_bots;
use super::settle::tracks_finished;
use super::tracks::declined;
use super::{MAX_PAGE, Service, lock};

/// 取り消したことの知らせに載せる、発言の数と、1つの長さ（文字）。
const SHOWN: usize = 5;
const HEAD_CHARS: usize = 80;

/// 作業を今は続けないわけになっているもの。
#[derive(Default)]
struct Holding {
    /// 採用していないか、終わった Track。しまった Track（Idea で見送ったもの）も入る。
    tracks: Vec<TrackId>,
    /// Track に紐づかず、見送った Issue に紐づくとき、その企画。しまった Track は状態に入っておらず、どれだったか
    /// 分からない。
    declined: Option<ProjectId>,
}

impl Holding {
    /// 採用していないものがあるか、全部終わっていれば、それを入れる。前の段の Track だけが終わっていて、次の Track が
    /// 採用されていれば、続けるので入れない。
    fn of(state: &StoredState, session: &SessionId) -> Self {
        let ids = tracks_of(state, session);
        let mine: Vec<&Track> = state
            .tracks
            .iter()
            .filter(|t| ids.contains(&t.id))
            .collect();
        let mut held = Self::default();
        if tracks_finished(state, session) {
            held.tracks = ids;
        } else {
            let left = |t: &&&Track| t.column != Column::Done && !adopted_column(t.column);
            held.tracks = mine.iter().filter(left).map(|t| t.id.clone()).collect();
        }
        if mine.iter().any(|t| t.column != Column::Done) {
            return held;
        }
        let bound = || state.bindings.iter().filter(|b| &b.session == session);
        let has_track = bound().any(|b| matches!(b.target, BindingTarget::Track(_)));
        for binding in bound() {
            match &binding.target {
                BindingTarget::Track(id) if !state.tracks.iter().any(|t| &t.id == id) => {
                    held.tracks.push(id.clone());
                }
                BindingTarget::Work(work)
                    if !has_track && state.works.iter().any(|w| &w.work == work && declined(w)) =>
                {
                    held.declined = Some(work.project.clone());
                }
                _ => {}
            }
        }
        held
    }

    fn is_empty(&self) -> bool {
        self.tracks.is_empty() && self.declined.is_none()
    }

    /// `since` からあとに採用の列（Todo・作業中・Preview）にいて外れたか、見送った Track の、今の列。`columns` は
    /// `since` かその前からの記録で、古い順。
    fn withdrawn<'a>(
        &self,
        columns: &'a [TrackColumnAt],
        since: Timestamp,
    ) -> Option<&'a TrackColumnAt> {
        let left = self.left(columns, since).next();
        left.or_else(|| self.newly_declined(columns, since))
    }

    /// [`Holding::withdrawn`] のうち、利用者が取り消したもの（Idea に戻したか見送った）があるか。Done は、終わっただけなので
    /// 数えない。
    fn cancelled(&self, columns: &[TrackColumnAt], since: Timestamp) -> bool {
        let mut left = self.left(columns, since);
        left.any(|at| at.column != Column::Done) || self.newly_declined(columns, since).is_some()
    }

    fn left<'a>(
        &self,
        columns: &'a [TrackColumnAt],
        since: Timestamp,
    ) -> impl Iterator<Item = &'a TrackColumnAt> {
        self.tracks.iter().filter_map(move |id| {
            let mine = || columns.iter().filter(|at| &at.track == id);
            // `since` のときの列は、その前の最後の版。
            let before = mine().rfind(|at| at.at < since);
            let mut during = mine().filter(|at| at.at >= since).chain(before);
            let adopted = during.any(|at| !at.archived && adopted_column(at.column));
            adopted.then(|| mine().next_back()).flatten()
        })
    }

    fn newly_declined<'a>(
        &self,
        columns: &'a [TrackColumnAt],
        since: Timestamp,
    ) -> Option<&'a TrackColumnAt> {
        let project = self.declined.as_ref()?;
        columns.iter().enumerate().rev().find_map(|(index, at)| {
            // 前からしまってあったものは、待つ間に見送ったのではない。
            let before = || columns[..index].iter().rfind(|b| b.track == at.track);
            (at.archived
                && &at.project == project
                && at.at >= since
                && before().is_some_and(|before| !before.archived))
            .then_some(at)
        })
    }
}

/// 知らせに載せる発言の頭。1行にし、秘密の形を伏せてから切る。
pub(super) fn head(text: &str) -> String {
    let words: Vec<&str> = text.split_whitespace().collect();
    clip(&crate::redact::redacted(&words.join(" ")), HEAD_CHARS)
}

impl Service {
    /// Track の列の記録を、`since` から今まで読む。
    fn columns_since(&self, since: Timestamp) -> Result<Vec<TrackColumnAt>, StoreError> {
        let now = self.clock.now();
        let until = Timestamp::from_unix_secs(now.unix_secs() + 1).unwrap_or(now);
        lock(&self.inner).store.track_columns(since, until)
    }

    /// `session` の作業が、`since` からあとに採用の列から外れたか終わったままか。
    pub(super) fn withdrawn_since(
        &self,
        state: &StoredState,
        session: &SessionId,
        since: Timestamp,
    ) -> Result<bool, StoreError> {
        let holding = Holding::of(state, session);
        if holding.is_empty() {
            return Ok(false);
        }
        let columns = self.columns_since(since)?;
        Ok(holding.withdrawn(&columns, since).is_some())
    }

    /// 作業（Work）のセッション `session` を始めたあとで、その作業の採用を利用者が取り消したか（Idea に戻したか見送った）。
    /// Done にした作業と、採用しないまま利用者が始めたか許可した作業は、当たらない。記録を読めなければ、取り消したと
    /// 見て利用者に聞く。
    pub(super) fn adoption_withdrawn(&self, state: &StoredState, session: &SessionId) -> bool {
        let mut sessions = state.sessions.iter();
        let Some(found) = sessions.find(|s| &s.id == session) else {
            return false;
        };
        if found.role != Some(SessionRole::Work) {
            return false;
        }
        // 始めた時刻がなければ、残っている記録の全部を見る。
        let since = found.started_at.or_else(|| Timestamp::from_unix_secs(0));
        let Some(since) = since else {
            return true;
        };
        let holding = Holding::of(state, session);
        if holding.is_empty() {
            return false;
        }
        let columns = self.columns_since(since);
        columns
            .map(|columns| holding.cancelled(&columns, since))
            .unwrap_or_else(|error| {
                eprintln!("deck-service: {session} の作業の採用の記録を読めない: {error}");
                true
            })
    }

    /// 会話 `session` の今のターンを始めた頼みのあとで、利用者が作業の採用を取り消したか（Idea に戻したか見送った）。
    /// 取り消したあとに届いた頼み（利用者の発言、許可した送信など）で進めていたものと、Done の作業は当たらない。頼みと同じ秒に
    /// 取り消したものは当たる。
    pub(super) fn cancelled_in_turn(
        &self,
        state: &StoredState,
        session: &SessionId,
    ) -> Result<bool, StoreError> {
        let holding = Holding::of(state, session);
        if holding.is_empty() {
            return Ok(false);
        }
        // 頼みが残っていなければ、始めてから今までを見る。
        let started = || {
            let mut sessions = state.sessions.iter();
            sessions.find(|s| &s.id == session)?.started_at
        };
        let since = self.last_prompt_at(session)?.or_else(started);
        let Some(since) = since.or_else(|| Timestamp::from_unix_secs(0)) else {
            return Ok(true);
        };
        Ok(holding.cancelled(&self.columns_since(since)?, since))
    }

    /// `session` に最後に届いた頼み（利用者・bot・Deck のどれでも）の時刻。
    fn last_prompt_at(&self, session: &SessionId) -> Result<Option<Timestamp>, StoreError> {
        let mut before = None;
        loop {
            let query = MessagePageQuery {
                before,
                after: None,
                limit: MAX_PAGE,
                detail: Detail::Summary,
            };
            let page = lock(&self.inner).store.messages(session, &query)?;
            let mut newest = page.messages.iter().rev();
            if let Some(prompt) = newest.find(|message| message.said_kind().is_boundary()) {
                return Ok(Some(prompt.at));
            }
            before = page.messages.first().map(|message| message.seq);
            if !page.has_more || before.is_none() {
                return Ok(None);
            }
        }
    }

    /// 待っている間に採用を外したか終えた作業への、bot と窓口の発言を外し、企画の bot に知らせる。配送の前に呼ぶ。
    pub(super) fn drop_withdrawn_messages(&self) -> Result<(), StoreError> {
        if self.stopping.load(Ordering::SeqCst) {
            return Ok(());
        }
        let (waiting, state) = {
            let inner = lock(&self.inner);
            let mut waiting = inner.store.bot_messages()?;
            waiting.retain(|bot| {
                bot.state == BotMessageState::Waiting
                    && matches!(bot.message.target, QueueTarget::Session(_))
            });
            if waiting.is_empty() {
                return Ok(());
            }
            (waiting, inner.store.state()?)
        };
        // 送り先ごとに、今は続けない作業のものだけ。ふだんはここで終わり、列の記録は読まない。
        let mut held: Vec<(SessionId, Holding, Vec<BotMessage>)> = Vec::new();
        for bot in waiting {
            let QueueTarget::Session(id) = &bot.message.target else {
                continue;
            };
            match held.iter_mut().find(|(session, ..)| session == id) {
                Some((.., bots)) => bots.push(bot),
                None => held.push((id.clone(), Holding::of(&state, id), vec![bot])),
            }
        }
        held.retain(|(_, holding, _)| !holding.is_empty());
        let queued = held.iter().flat_map(|(.., bots)| bots);
        let Some(oldest) = queued.map(|bot| bot.message.queued_at).min() else {
            return Ok(());
        };
        let columns = self.columns_since(oldest)?;
        for (id, holding, bots) in held {
            let gone = |bot: &BotMessage| holding.withdrawn(&columns, bot.message.queued_at);
            let bots = bots.into_iter().filter(|bot| gone(bot).is_some()).collect();
            let dropped = drop_unmarked_bots(lock(&self.inner).store.as_mut(), bots)?;
            // 渡したかもしれない発言（#90）だけなら、「渡さずに取り消した」とは伝えない。
            if let Some(track) = dropped.iter().find_map(gone) {
                self.tell_withdrawn(&state, &id, track, &dropped);
            }
        }
        Ok(())
    }

    fn tell_withdrawn(
        &self,
        state: &StoredState,
        id: &SessionId,
        track: &TrackColumnAt,
        bots: &[BotMessage],
    ) {
        let count = bots.len();
        let why = match track.column {
            Column::Done => "終わった",
            _ if track.archived => "見送られた",
            _ => "採用（Todo・作業中・Preview）から外れた",
        };
        eprintln!(
            "deck-service: {} が{why}ので、{id} に渡すのを待っていた bot の発言 {count} 件を外す",
            track.track
        );
        let Some(dot) = self.project_dot_origin(&track.project) else {
            return;
        };
        let found = state.tracks.iter().find(|t| t.id == track.track);
        let name = found.map_or_else(String::new, |t| format!("「{}」", quoted(&t.title)));
        let mut text = format!(
            "{WORKER_NOTICE}\nTrack{name}（ID {}）が{why}ので、作業セッション（ID {id}）に渡すのを待っていた発言 {count} 件は、渡さずに取り消しました。\n採用し直されるまで、この作業を続けないでください。採用し直しても、取り消した発言は届きません。\n取り消した発言:",
            track.track
        );
        for bot in bots.iter().take(SHOWN) {
            text.push_str(&format!("\n- {}", head(&bot.message.text)));
        }
        if count > SHOWN {
            text.push_str(&format!("\n- ほか {} 件", count - SHOWN));
        }
        self.push_dot_result(&dot, session_repos(state, id), text);
    }
}
