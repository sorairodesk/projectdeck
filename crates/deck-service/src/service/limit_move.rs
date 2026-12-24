//! 利用枠が切れて止まった作業を、順番（`order`）の次のアカウントの新しい会話で続ける（#683 の2段目）。
//!
//! bot か Deck が始めた作業のターンが、利用枠切れで失敗したときだけ動く。会話はアカウントのフォルダごとなので
//! 引き継げない。代わりに、同じ作業フォルダで新しい会話を始め、前の会話が受けた指示と最後の返答を渡す。始める
//! のは空き待ちの行列（`start_queue.rs`）で、bot の停止・リポジトリの保護・版の切り替え・ホストの空き・区画の
//! 決まりは、ほかの作業と同じ。待ちは保存されるので、間に再起動しても1回だけ始まる。
//!
//! 次のときは回さない。止まったことは、今までどおり dot に知らせる。
//!
//! - 企画に順番を使っていないか、そのモデルの枠が残っているアカウントが順番にない。
//! - 利用者が画面から始めた会話。
//! - 前に枠切れで回して始めた会話。同じ作業のやり直しは1回だけにし、回り続けないようにする。
//! - 同じ Track の作業がほかで動いている、PR か Track が終わっている。
//!
//! 待つ間に、止まった会話へ続きが頼まれたら（発言がたまっているときも）、その結果を見てから決める。枠切れで
//! なく終わったら、回すのをやめる。また枠切れなら、届いた頼みも新しい会話に渡す。dot が同じ Track を頼み直した
//! ら、その指示で始める。新しい会話が始まったら、前の会話は閉じる。同じ作業フォルダで2つ動くことと、PR の知らせが前の会話へ
//! 届くことを防ぐため。

use std::collections::HashMap;

use deck_agent::{AgentError, AgentRuntime, LimitSeen, LimitSignal, is_limit_text};
use deck_api::{
    AgentSession, ApiError, BindingTarget, Column, DeckEvent, Detail, MessagePageQuery,
    MessageRole, Ownership, Rev, SessionId, SessionRole, SessionState, SettingsTarget,
    TimelineEntry, TimelineKind, Track, TrackId, TrackItem, TurnFinished, TurnId, WorkHostChoice,
    WorkRef,
};
use deck_store::{QueueTarget, StoredState};

use super::dot_workers::clip;
use super::merge_queue::notices::data_block;
use super::start_queue::{Moving, Waiting, work_sessions};
use super::{Chosen, MAX_PAGE, Service, dot_workers, is_ended, lock, merge_queue, tracks};

/// 新しい会話に渡す、前の会話が受けた最初の指示の文字数の上限。
const FIRST_CHARS: usize = 12_000;
/// 前の会話に最後に届いた頼みと、最後の返答の文字数の上限。
const LAST_CHARS: usize = 3_000;
/// 最初の指示を探す発言の数。
const FIRST_WINDOW: u32 = 10;

/// 会話ごとの、まだ終わっていないターンに届いた枠切れ。
#[derive(Debug, Default)]
pub(crate) struct LimitStops {
    hits: HashMap<SessionId, Vec<Option<TurnId>>>,
}

impl LimitStops {
    fn hear(&mut self, seen: &LimitSeen) {
        match seen.signal {
            // 従量課金で通っているなら要求は断られていない。別のモデルの枠は、サブエージェントのもの。
            LimitSignal::Hit(limit)
                if !limit.overage && limit.kind.applies_to(seen.model.as_deref()) =>
            {
                let hits = self.hits.entry(seen.session.clone()).or_default();
                hits.push(seen.turn.clone());
            }
            LimitSignal::Hit(_) => {}
            // そのあと要求が通った。
            LimitSignal::Allowed => {
                self.take(&seen.session, seen.turn.as_ref());
            }
        }
    }

    /// `turn` の枠切れを取り出す。あれば `true`。どのターンか分からないものは、当てはまるとみなす。
    fn take(&mut self, session: &SessionId, turn: Option<&TurnId>) -> bool {
        let Some(hits) = self.hits.get_mut(session) else {
            return false;
        };
        let before = hits.len();
        hits.retain(|hit| hit.is_some() && hit.as_ref() != turn);
        let taken = hits.len() != before;
        if hits.is_empty() {
            self.hits.remove(session);
        }
        taken
    }

    /// 終わったターンが、枠切れで失敗したか。
    fn stopped(&mut self, turn: &TurnFinished) -> bool {
        self.take(&turn.session, turn.turn_id.as_ref()) && turn.is_error
    }
}

/// 会話に紐づく Track と作業。
fn bound_to<'a>(state: &'a StoredState, session: &SessionId) -> Option<(&'a Track, WorkRef)> {
    let mut bound = state
        .bindings
        .iter()
        .filter(|b| &b.session == session)
        .map(|b| &b.target);
    let track = bound.clone().find_map(|target| match target {
        BindingTarget::Track(id) => state.tracks.iter().find(|t| &t.id == id),
        BindingTarget::Work(_) | BindingTarget::Project(_) => None,
    })?;
    let work = bound.find_map(|target| match target {
        BindingTarget::Work(work) => Some(work.clone()),
        BindingTarget::Track(_) | BindingTarget::Project(_) => None,
    })?;
    Some((track, work))
}

/// `from` の続きを、いま始めてよいか。同じ Track の作業がほかで動いていれば `Ok(false)`。もう続けなくてよければ、
/// そのわけを `Err` で返す。
pub(super) fn still_stopped(
    state: &StoredState,
    track: &TrackId,
    from: &SessionId,
) -> Result<bool, &'static str> {
    let Some(track) = state.tracks.iter().find(|t| &t.id == track) else {
        return Err("Track がなくなった");
    };
    if track.archived_at.is_some() || track.column == Column::Done {
        return Err("Track が終わっている");
    }
    if dot_workers::pr_finished(state, from) {
        return Err("PR が merge か close で終わっている");
    }
    let others = work_sessions(state, track)
        .into_iter()
        .any(|other| &other.id != from && in_motion(other));
    Ok(!others)
}

/// ターンの途中か、これから始まるか。
fn in_motion(session: &AgentSession) -> bool {
    matches!(
        session.state,
        SessionState::Working
            | SessionState::Queued
            | SessionState::WaitingPermission
            | SessionState::WaitingInput
    )
}

/// 前の会話から渡すもの。
#[derive(Default)]
struct Before {
    first: Option<String>,
    last: Option<String>,
    reply: Option<String>,
}

fn prompt(state: &StoredState, track: &Track, work: &WorkRef, before: &Before) -> String {
    let mut links: Vec<String> = track
        .links
        .iter()
        .filter_map(|link| match &link.item {
            TrackItem::Issue(item) => Some(format!("Issue {item}")),
            TrackItem::Pr(item) => Some(format!("PR {item}")),
            TrackItem::Doc(_) => None,
        })
        .collect();
    if let Some(pr) = tracks::linked_pr(track, &state.works) {
        let pr = format!("PR {}/{}#{}", work.repo.owner, work.repo.name, pr.number);
        if !links.contains(&pr) {
            links.push(pr);
        }
    }
    let mut text = format!(
        "Track「{}」（{}）の作業の続きです。前の会話は、Claude の利用枠が切れて途中で止まりました。\
         あなたは別のアカウントの新しい会話で、前の会話の中身は見えません。始める前に、次の順で今の状態を\
         確かめ、済んでいることはやり直さず、残りだけを進めてください。\n\
         1. 作業フォルダの `git status` と `git log`。push していないコミットと、コミットしていない変更も、\
         前の会話の仕事です。消さずに引き継いでください。\n\
         2. この Track につないだもの（{}）の本文・コメント・CI。前の会話が作った PR があれば、新しく作らず\
         それを続けます。\n\
         3. この下の、前の会話の最後の返答と、受けた指示。",
        track.title,
        track.id,
        links.join("、"),
    );
    if let Some(reply) = &before.reply {
        text.push_str("\n\n［前の会話の最後の返答。途中までのことがあります］\n");
        text.push_str(&data_block(&[("reply", &clip(reply, LAST_CHARS))]));
    }
    if let Some(first) = &before.first {
        text.push_str("\n\n［前の会話が受けた最初の指示］\n");
        text.push_str(&clip(first, FIRST_CHARS));
    }
    if let Some(last) = &before.last {
        text.push_str("\n\n［前の会話に最後に届いた頼み。まだ終わっていないかもしれません］\n");
        text.push_str(&clip(last, LAST_CHARS));
    }
    text
}

impl Service {
    /// 枠切れで止まった会話を見つけ、次のアカウントで続ける待ち行列に入れる。`pump_locked` の中から、枠切れを
    /// 残したあと、dot に節目を知らせる前に呼ぶ（回すものは、失敗として知らせない）。
    pub(super) fn note_limit_stops(&self, limits: &[LimitSeen], events: &[DeckEvent]) {
        {
            let mut stops = lock(&self.limit_stops);
            for seen in limits {
                stops.hear(seen);
            }
        }
        if self.stopping.load(std::sync::atomic::Ordering::SeqCst) {
            return;
        }
        for event in events {
            match event {
                DeckEvent::TurnFinished(turn) => {
                    let stopped = lock(&self.limit_stops).stopped(turn);
                    if !stopped {
                        // 止まった会話が先に進んだ。
                        self.cancel_limit_move(&turn.session);
                        continue;
                    }
                    if let Err(error) = self.queue_limit_move(&turn.session) {
                        eprintln!(
                            "deck-service: 利用枠が切れた {} を次のアカウントへ回せない: {}",
                            turn.session, error.message
                        );
                    }
                }
                DeckEvent::SessionUpdated(session) if is_ended(session.state) => {
                    lock(&self.limit_stops).hits.remove(&session.id);
                }
                _ => {}
            }
        }
    }

    /// 枠切れで止まった `session` を、次のアカウントで続ける待ち行列に入れる。回さないときは何もしない。もう
    /// 待っていれば（待つ間に続きを頼まれ、また枠切れで止まった）、渡す指示を新しくする。
    fn queue_limit_move(&self, id: &SessionId) -> Result<(), ApiError> {
        if !lock(&self.start_queue).may_move(id) {
            return Ok(());
        }
        // 版の切り替えで止めた作業は、Deck が同じ会話に続きを頼む（`update_pause.rs`）。
        if lock(&self.dot_workers).asks(id) {
            return Ok(());
        }
        let state = lock(&self.inner).store.state()?;
        let Some(session) = state.sessions.iter().find(|s| &s.id == id) else {
            return Ok(());
        };
        if session.role != Some(SessionRole::Work)
            || !matches!(session.ownership, Ownership::Owned(_))
        {
            return Ok(());
        }
        let Some((track, work)) = bound_to(&state, id) else {
            return Ok(());
        };
        if still_stopped(&state, &track.id, id) != Ok(true) {
            return Ok(());
        }
        if !self.started_by_bot(id)? && !dot_workers::auto_started(&state, id) {
            return Ok(());
        }
        let host = self.session_host(session);
        if !self.order_has_room(&track.project, &host, session.model.as_deref()) {
            return Ok(());
        }
        let own = Chosen::saved(&state.agent_settings, &SettingsTarget::Session(id.clone()));
        let dot = lock(&self.dot_workers).dot_of(id);
        let waiting = Waiting::to_move(
            &state,
            track,
            work.clone(),
            Moving {
                from: id.clone(),
                at: self.clock.now(),
                dot: dot.or_else(|| self.project_dot_origin(&track.project)),
                prompt: prompt(&state, track, &work, &self.before_of(id)),
                model: own.model,
                effort: own.effort,
                // 作業フォルダ（push していない変更がある）のあるホストで続ける。
                host: if &host == self.devices.service_host() {
                    WorkHostChoice::Service
                } else {
                    WorkHostChoice::Device(host)
                },
            },
        );
        if lock(&self.start_queue).push_move(waiting) {
            eprintln!(
                "deck-service: 利用枠が切れて止まった {id}（{}）を、次のアカウントで続ける",
                track.id
            );
        }
        Ok(())
    }

    /// 前の会話の、最初の指示・最後に届いた頼み・最後の返答。読めないものは省く。
    fn before_of(&self, id: &SessionId) -> Before {
        let page = |before, after, limit| {
            let query = MessagePageQuery {
                before,
                after,
                limit,
                detail: Detail::Full,
            };
            self.messages(id, query)
                .map(|page| page.messages)
                .unwrap_or_default()
        };
        // `after` はその番号を含まないので、0番だけは別に読む。
        let mut oldest = page(Some(1), None, 1);
        oldest.extend(page(None, Some(0), FIRST_WINDOW));
        let latest = page(None, None, MAX_PAGE);
        let said = |message: &deck_api::ConversationMessage, role| {
            let text = message.text();
            (message.role == role
                && message.parent_tool_use_id.is_none()
                && !text.trim().is_empty()
                && !is_limit_text(&text))
            .then(|| {
                // Deck での進め方は、始めるときにまた添える。
                let text = text.replace(merge_queue::WORK_GUIDE, "");
                (message.seq, text.trim().to_owned())
            })
        };
        let first = oldest.iter().find_map(|m| said(m, MessageRole::User));
        let last = latest.iter().rev().find_map(|m| said(m, MessageRole::User));
        Before {
            last: last
                .filter(|(seq, _)| first.as_ref().is_none_or(|(first, _)| first != seq))
                .map(|(_, text)| text),
            first: first.map(|(_, text)| text),
            reply: latest
                .iter()
                .rev()
                .find_map(|m| said(m, MessageRole::Assistant))
                .map(|(_, text)| text),
        }
    }

    /// `session` が枠切れで止まり、次のアカウントの会話に回した（か、回すのを待っている）か。`true` なら、枠が
    /// 戻っても、この会話には続きを頼まない（#1223）。
    pub fn limit_moved(&self, session: &SessionId) -> bool {
        lock(&self.start_queue).moved(session)
    }

    /// 止まった会話を次のアカウントへ回すのをやめる。待っていなければ何もしない。
    pub(super) fn cancel_limit_move(&self, session: &SessionId) {
        if lock(&self.start_queue).cancel_move(session) {
            eprintln!(
                "deck-service: 利用枠が切れて止まった {session} が先に進んだので、次のアカウントへ回さない"
            );
        }
    }

    /// 回すのを待つ会話に、だれかが続きを頼んでいて、まだ結果が出ていないか。渡すのを待っている発言（bot の停止や
    /// 版の切り替えの準備で、止まっているものも）があれば、閉じると届かなくなるので、結果を待つ。
    pub(super) fn limit_move_held(&self, state: &StoredState, from: &SessionId) -> bool {
        let target = QueueTarget::Session(from.clone());
        // 読めなければ、残っているものとして待つ。
        let queued = super::send_queue::queued_in(lock(&self.inner).store.as_ref(), &target);
        queued.unwrap_or(true)
            || lock(&self.dot_workers).is_interrupted(from)
            || state.sessions.iter().any(|s| &s.id == from && in_motion(s))
    }

    /// 次のアカウントで始まった（`to`。区画の待ちに移ったときは `None`）ので、前の会話を閉じる。`runtime` の
    /// ロックを持ったまま、`inner` を持たずに呼ぶ。
    pub(super) fn finish_limit_move(
        &self,
        runtime: &mut dyn AgentRuntime,
        track: &Track,
        work: &WorkRef,
        from: &SessionId,
        to: Option<SessionId>,
    ) {
        let now = self.clock.now();
        match runtime.close(from) {
            Ok(()) => {}
            // 前の版が持っていた会話は、プロセスがない。
            Err(AgentError::NotOwned(_)) => self.end_unowned(from),
            Err(error) => {
                eprintln!("deck-service: 次のアカウントへ回した {from} を閉じられない: {error}");
            }
        }
        lock(&self.dot_workers).drop_interrupted(from);
        if let Err(error) = self.close_restart_asks(from) {
            eprintln!("deck-service: {from} の再開の判断待ちを閉じられない: {error}");
        }
        let Some(to) = to else {
            return;
        };
        let entry = DeckEvent::TimelineAppended(TimelineEntry {
            rev: Rev(0),
            at: now,
            kind: TimelineKind::MessageSummary,
            summary: format!(
                "Claude の利用枠が切れたので、Track「{}」の作業を次のアカウントの新しい会話で続ける",
                track.title
            ),
            work: Some(work.clone()),
            session: Some(to),
        });
        if let Err(error) = self.record(&mut lock(&self.inner), now, entry) {
            eprintln!("deck-service: {from} を次のアカウントへ回したことを記録できない: {error}");
        }
    }

    /// プロセスのない会話を、終わった扱いにする。
    fn end_unowned(&self, id: &SessionId) {
        let mut inner = lock(&self.inner);
        let found = inner
            .store
            .state()
            .ok()
            .and_then(|state| state.sessions.into_iter().find(|s| &s.id == id));
        let Some(mut session) = found.filter(|s| !is_ended(s.state)) else {
            return;
        };
        session.state = SessionState::Done;
        session.observed = None;
        let now = self.clock.now();
        if let Err(error) = self.record(&mut inner, now, DeckEvent::SessionUpdated(session)) {
            eprintln!(
                "deck-service: 次のアカウントへ回した {id} を終わった扱いにできない: {error}"
            );
        }
    }
}
