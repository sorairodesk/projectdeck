//! 版を切り替える前に作業を一時停止し、切り替えたあとに続きを頼む（#1237、docs/release-switch.md）。
//!
//! 一時停止のドレイン（`POST /v2/drain` の `pause`）の間、動いている作業の全部に印を付ける。印の付いた作業は、
//! いま動いている操作が終わったところで自分から止まる（`deck-agent` の `pause.rs`）。止まったものは
//! `interrupted.json` に記録し（`pause_record.rs`）、ドレインが終わったら続きを頼む。切り替えたあとの版でも、
//! 見送ったときでも、途中でサービスが落ちたあとでも、頼む道は同じ（[`Service::continue_paused`]）。
//!
//! - 記録は、渡した時でなく、Claude の最初の返事が来た時に外す。渡した直後に版を戻したり落ちたりしても、続きと
//!   失った裏の作業の一覧が消えないようにするため。返事が一度も来ていなければ、頼み直しても仕事は重ならない。
//! - bot の作業は起動の門（#773）を通す。手動の作業は、利用者の発言と同じ道で渡す。
//! - 続きは、プールや `bot_outbox` の順番待ちに入れず、すぐ渡せるときだけ渡す。待っている間に版を戻すと消えるため。
//! - 利用者の発言が先にあれば、知らせと1つにまとめて渡す（[`Service::send_noting`]）。

use std::collections::{HashMap, HashSet};

use deck_agent::{
    AgentError, AgentRuntime, FencedWhy, ImageInput, PauseKind, PauseStop, PauseView, StartedBy,
};
use deck_api::*;
use deck_store::{QueueTarget, StoredState};
use serde_json::{Value, json};

use super::dot_workers::{Milestone, auto_started};
use super::pause_record::{Asked, Blocked, Paused, PausedKind, Task};
use super::restart_record::reason;
use super::revive::previous_process_running;
use super::send_queue::{Next, session_busy};
use super::settle::tracks_finished;
use super::{Service, agent_error, is_ended, lock};

/// 1回に起こし直す数。起こす間は `runtime` のロックを持つので、ほかの操作を長く待たせない。
const WAKE_AT_ONCE: usize = 2;

/// 渡してからこれだけ返事がなければ、届いたか分からないとする。前のプロセスが消えるのを待つ長さも同じ。
const GIVE_UP_SECS: i64 = 10 * 60;

/// 続きや発言がこれだけ続けて枠を待ったら、置き忘れの裏の作業を持つプロセスを止める。プールの順番待ち（#807）と
/// 同じ長さ。続きはそこに入れない（上の説明）ので、ここで数える。
const ROOM_WAIT_SECS: i64 = 5 * 60;

/// ターンの外で裏の作業だけが動いていた会話を起こすのは、最後のターンからこれまで（2時間）。開発サーバーだけが
/// 残る会話を、更新のたびに起こさないため。
const BACKGROUND_ASK_SECS: i64 = 2 * 60 * 60;

/// 一時停止のドレインの様子。
#[derive(Debug, Default)]
pub(super) struct UpdatePause {
    /// 今のドレインは、一時停止もする。
    wanted: bool,
    /// 印を合わせたセッションと、作業用か（作業用だけに印を付ける）。
    marked: HashMap<SessionId, bool>,
    /// 前の見回りで、bot が動いていたか（[`Service::show_paused_again`]）。
    bot_ran: Option<bool>,
    /// 起動のあと、止まった作業に続きを頼む回が、もう一度は回った。
    pub reported: bool,
    /// 今の回に、枠がなくて渡せないものがあったか。
    wants_room: bool,
    /// 枠がなくて渡せないものが、続けて残っている始まり。
    no_room_since: Option<Timestamp>,
    /// 枠切れで止まったまま続けないと決めた会話（#1698）。止める時に、続きを頼まない
    /// ものとして残すためのもので、閉じれば裏の作業もなくなるので、メモリだけに持つ。
    declined: HashMap<SessionId, Declined>,
    /// 終わらせると決めて、まだ終わった記録が出ていない会話。そこで止まった知らせは、続きにしない（#1722）。
    closing: HashSet<SessionId>,
    /// 止まる前にためた発言を、起動のあとに渡せるのに渡せていない会話と、その始まり。
    unsent: HashMap<SessionId, Timestamp>,
}

/// 枠切れで止まったまま続けないと決めたこと。
#[derive(Debug, Clone, Copy)]
struct Declined {
    /// 決めたときの、最後の発言の番号。
    seq: u32,
    /// 利用者が自分でやめたか、続けないことを bot に知らせてある。
    known: bool,
}

impl UpdatePause {
    /// ドレインに入る。その間は渡さないので、枠を待った長さは数え直す。
    pub fn begin(&mut self, pause: bool) {
        self.wanted = pause;
        self.no_room_since = None;
    }
}

/// 画面に出す、続きをまだ頼めないわけ。利用者が解けるものだけを出す。
fn hold_of(entry: &Paused) -> Option<PausedHold> {
    match entry.blocked.filter(|_| entry.asked.is_none())? {
        Blocked::BotStopped => Some(PausedHold::BotStopped),
        Blocked::RepoProtected => Some(PausedHold::RepoProtected),
        Blocked::Busy | Blocked::Process | Blocked::Held => None,
    }
}

/// 続きを頼もうとした結果。
enum Outcome {
    /// 渡した。
    Asked,
    /// 今は渡せない。次の回にもう一度見る。
    Later(Option<Blocked>),
    /// やり直しても直らない。
    Failed(String),
    /// 届いたか分からない。
    Unconfirmed,
    /// もう頼まなくてよい。
    Done,
}

impl Service {
    /// 一時停止のドレインの間か。bot の停止中は、止めた作業を起こし直せない（#773）ので、一時停止しない。
    pub(super) fn pausing(&self) -> bool {
        lock(&self.update_pause).wanted && self.draining() && self.bot_running()
    }

    /// 動いている作業に一時停止の印を付ける。ドレインの間でなければ、付けた印を外す。
    pub(super) fn mark_pausing(&self, runtime: &mut dyn AgentRuntime) {
        if !self.pausing() {
            let marked = std::mem::take(&mut lock(&self.update_pause).marked);
            for (id, _) in marked.into_iter().filter(|(_, work)| *work) {
                // 止まったか終わった会話なら、印ごと消えている。
                let _ = runtime.set_pausing(&id, false);
            }
            return;
        }
        let live = runtime.live_sessions();
        let mut marked = lock(&self.update_pause).marked.clone();
        if live.iter().any(|id| !marked.contains_key(id)) {
            let Ok(state) = lock(&self.inner).store.state() else {
                return;
            };
            for session in &state.sessions {
                if live.contains(&session.id) {
                    let work = session.role == Some(SessionRole::Work);
                    marked.insert(session.id.clone(), work);
                }
            }
            lock(&self.update_pause).marked = marked.clone();
        }
        // 途中で起きたプロセスにも付くように、毎回付け直す。
        for id in live.iter().filter(|id| marked.get(*id) == Some(&true)) {
            let _ = runtime.set_pausing(id, true);
        }
    }

    /// ドレインの様子に、一時停止のことを足す。
    pub(super) fn pause_status(&self, runtime: &dyn AgentRuntime, state: &StoredState) -> Value {
        let now = self.clock.now();
        let secs = |since: Option<Timestamp>| since.map(|at| at.secs_until(now).max(0));
        let live = runtime.live_sessions();
        let mut waiting_on = Vec::new();
        let mut background = Vec::new();
        for session in state.sessions.iter().filter(|s| live.contains(&s.id)) {
            let view = runtime.pause_view(&session.id);
            if blocks(session.state, view.as_ref()) {
                let tool = view.as_ref().and_then(|view| view.tools.first());
                waiting_on.push(json!({
                    "session": session.id,
                    "tool": tool.map(|tool| &tool.name),
                    "secs": secs(tool.map(|tool| tool.since)),
                }));
            }
            for task in view.iter().flat_map(|view| &view.background) {
                if !task.ambient {
                    background.push(json!({
                        "kind": task.kind, "secs": secs(task.since), "stopped": false,
                    }));
                }
            }
        }
        let workers = lock(&self.dot_workers);
        let paused = workers.all_paused();
        for task in paused.iter().flat_map(|p| p.stopped_tasks()) {
            background.push(json!({
                "kind": task.kind, "secs": secs(task.since), "stopped": true,
            }));
        }
        json!({
            "blocking": waiting_on.len(),
            "waiting_on": waiting_on,
            "paused": paused.iter().filter(|p| p.ask).count(),
            "background": background,
            "unstarted": runtime.unstarted_sessions().len(),
        })
    }

    /// 一時停止で止まった作業と、続きへの返事を記録する。`pump_locked` が、出来事を記録したあとに呼ぶ。返すのは、
    /// 続きをあきらめて、もう失敗を見た会話（`count_turn` が、同じ終わりをもう一度数えないため）。
    pub(super) fn note_pauses(
        &self,
        runtime: &mut dyn AgentRuntime,
        events: &[DeckEvent],
    ) -> HashSet<SessionId> {
        let mut given_up = HashSet::new();
        let mut stops = runtime.take_stops();
        self.drop_stops_of_closing(&mut stops, events);
        if stops.is_empty() && lock(&self.dot_workers).all_paused().is_empty() {
            return given_up;
        }
        // 返事が来たものを先に外す。同じ回でまた止まっていれば、新しい記録になる。
        for event in events {
            if let DeckEvent::MessageAppended(message) = event
                && message.role == MessageRole::Assistant
                && message.parent_tool_use_id.is_none()
                && self.is_answer(&message.session, message.turn_id.as_ref())
            {
                self.forget_paused(&message.session);
            }
        }
        for stop in stops {
            let id = &stop.session;
            let work = self
                .owned_session(id)
                .is_ok_and(|s| s.role == Some(SessionRole::Work));
            if !work {
                continue;
            }
            let kind = match (stop.kind, stop.own_turn) {
                (PauseKind::AgentsOnly, _) => PausedKind::Background,
                (PauseKind::Turn, true) => PausedKind::OwnTurn,
                (PauseKind::Turn, false) => PausedKind::Turn,
            };
            let mut entry = Paused::new(id.clone(), stop.at, self.bot_boot_generation(), kind);
            entry.ask = !stop.stopped_by_other;
            entry.open = stop.tools;
            let agents = &stop.agents;
            let stopped = |task| Task::stopped(task, entry.boot);
            entry.background = agents.iter().map(stopped).collect();
            self.keep_paused(runtime, entry, stop.stopped_by_other);
        }
        if self.stopping.load(std::sync::atomic::Ordering::SeqCst) {
            return given_up;
        }
        for event in events {
            match event {
                DeckEvent::TurnFinished(done)
                    if self.is_answer(&done.session, done.turn_id.as_ref()) =>
                {
                    match done.stop_reason.as_deref() {
                        // ドレインで止まったか、だれかが止めた。残っていれば、また頼む。
                        Some("interrupted") => {
                            lock(&self.dot_workers).change_paused(&done.session, |entry| {
                                entry.asked = None;
                                true
                            });
                            self.drop_if_stopped(runtime, &done.session);
                        }
                        // すぐあとに、終わった記録が続く。
                        Some("process_exited") => {}
                        // 利用者が「今すぐ伝える」で先へ進めた（#487）。続きの知らせはもう会話に入っているので、
                        // 頼み直して前の作業へ引き戻さない。
                        Some(deck_agent::OVERTAKEN) => self.forget_paused(&done.session),
                        // 利用枠が切れて止まった。枠が戻ったあとに続ける（`limit_resume.rs`、#1223）。
                        _ if lock(&self.track_attempts).is_limited(&done.session) => {
                            self.forget_paused(&done.session);
                        }
                        // フックが断ったなど。頼み直しても同じになる。
                        _ => {
                            let why = "返事のないまま終わった";
                            if self.give_up(runtime, &done.session, why, true) {
                                given_up.insert(done.session.clone());
                            }
                        }
                    }
                }
                DeckEvent::SessionUpdated(session)
                    if is_ended(session.state) && lock(&self.dot_workers).asks(&session.id) =>
                {
                    // 自分で終わったプロセス。終わった記録のままだと、二度と起こせない。
                    self.keep_resumable(std::slice::from_ref(&session.id));
                    let gone = runtime.left_nothing(&session.id);
                    let mut over = false;
                    lock(&self.dot_workers).change_paused(&session.id, |entry| {
                        entry.process_gone(gone);
                        over = entry.exited();
                        true
                    });
                    let why = "続きの返事の前に、続けて終わった";
                    if over && self.give_up(runtime, &session.id, why, true) {
                        given_up.insert(session.id.clone());
                    }
                }
                _ => {}
            }
        }
        given_up
    }

    /// 会話を終わらせると決めた。`runtime` に閉じるよう頼む前に呼ぶ。
    pub(super) fn closing(&self, id: &SessionId) {
        lock(&self.update_pause).closing.insert(id.clone());
    }

    /// 終わらせるのをやめたか、終わったか、起こし直した。
    pub(super) fn not_closing(&self, id: &SessionId) {
        lock(&self.update_pause).closing.remove(id);
    }

    /// 終わらせると決めた会話の、止まった知らせを外す。続きにすると、終わったものが「不明」に戻り、次の版が起こす
    /// （#1722）。プロセスがあとから消えたときは、終わった記録と一緒に来る。
    fn drop_stops_of_closing(&self, stops: &mut Vec<PauseStop>, events: &[DeckEvent]) {
        let mut pause = lock(&self.update_pause);
        if pause.closing.is_empty() {
            return;
        }
        stops.retain(|stop| !pause.closing.contains(&stop.session));
        for event in events {
            if let DeckEvent::SessionUpdated(session) = event
                && is_ended(session.state)
            {
                pause.closing.remove(&session.id);
            }
        }
    }

    /// `turn` は、続きか知らせを渡したターンか。プールの順番待ちに入った発言は、ターンの ID が後で決まる。起こした
    /// プロセスの最初の発言になるので、最初に見えた Deck の発言のターンをそれとみなす。
    fn is_answer(&self, id: &SessionId, turn: Option<&TurnId>) -> bool {
        let workers = lock(&self.dot_workers);
        let asked = workers.paused(id).and_then(|entry| entry.asked.as_ref());
        turn.is_some()
            && asked.is_some_and(|asked| asked.turn.is_none() || asked.turn.as_ref() == turn)
    }

    /// 利用者か bot が、この会話を止めていれば、続きを頼まない（停止の強制の中断は、画面の「止める」を通らない）。
    fn drop_if_stopped(&self, runtime: &dyn AgentRuntime, id: &SessionId) -> bool {
        runtime.pause_view(id).is_some_and(|v| v.stopped_by_other)
            && self.drop_continuation(runtime, id)
    }

    /// 枠切れで止まったまま続けないと決めた会話に、更新のあとの続きも頼まない（#1698）。失った裏の作業の知らせは、
    /// 次の発言に添えるために残す。これから更新するときのために、だれかが進めるまで覚えておく。`known` は、利用者が
    /// 自分でやめたか、続けないことを bot に知らせるか。
    pub(super) fn decline_continuation(
        &self,
        runtime: &dyn AgentRuntime,
        id: &SessionId,
        known: bool,
    ) {
        self.drop_continuation(runtime, id);
        match self.last_seq(id) {
            Ok(seq) => {
                let seq = seq.unwrap_or(0);
                let declined = Declined { seq, known };
                lock(&self.update_pause)
                    .declined
                    .insert(id.clone(), declined);
            }
            Err(error) => eprintln!("deck-service: {id} の発言を読めない: {}", error.message),
        }
    }

    /// 続けないと決めてから、だれも進めていない会話か。
    pub(super) fn is_declined(&self, id: &SessionId) -> bool {
        self.declined(id).is_some()
    }

    /// 続けないと決めてから、だれも進めておらず、bot に知らせ直さなくてよい会話か。
    pub(super) fn is_known_declined(&self, id: &SessionId) -> bool {
        self.declined(id).is_some_and(|declined| declined.known)
    }

    fn declined(&self, id: &SessionId) -> Option<Declined> {
        let declined = lock(&self.update_pause).declined.get(id).copied()?;
        // 読めなければ、決めたとおり頼まない。
        let moved = self.moved_on_after(id, declined.seq).unwrap_or(false);
        if moved {
            lock(&self.update_pause).declined.remove(id);
            return None;
        }
        Some(declined)
    }

    /// 止まる前にためた発言が残っていて、これから渡るか。止めた bot や保護が解けるのを待つ間は、いつまでも待つ。渡せる
    /// はずなのに [`GIVE_UP_SECS`] 秒渡らなければ（会話を起こし直せないなど）、もう待たない。
    pub(super) fn kept_message_waits(&self, id: &SessionId) -> bool {
        let deliverable = self.has_deliverable(&QueueTarget::Session(id.clone()));
        if !matches!(deliverable, Ok(true)) {
            lock(&self.update_pause).unsent.remove(id);
            return self.limit_move_unsent(id);
        }
        let now = self.clock.now();
        let since = *lock(&self.update_pause)
            .unsent
            .entry(id.clone())
            .or_insert(now);
        since.secs_until(now) < GIVE_UP_SECS
    }

    /// 枠切れの側に任せた会話が、枠切れの記録が外れたあとも頼まれないまま残っているか。CLI が自分で始めたターンで
    /// 進んだときで、止まった裏の作業のことは、ふつうの作業と同じく、こちらから知らせる。
    fn left_behind(&self, id: &SessionId) -> bool {
        let left = lock(&self.dot_workers)
            .paused(id)
            .is_some_and(|entry| entry.left_to_limit && entry.asked.is_none());
        left && !self.limit_decides(id) && !self.is_declined(id)
    }

    /// 止まった記録を足す。裏の作業の一覧は、今の様子に合わせる。
    fn keep_paused(&self, runtime: &dyn AgentRuntime, mut entry: Paused, stopped_by_other: bool) {
        let (id, boot) = (entry.session.clone(), self.bot_boot_generation());
        // 枠切れで止まった会話を続けるかは、枠切れの側だけが決める。ターンの途中だったなら、CLI が自分で進めている。
        let limited = entry.kind == PausedKind::Background && self.limit_decides(&id);
        if self.is_declined(&id) {
            entry.ask = false;
        } else if limited {
            entry.left_to_limit = entry.ask;
            entry.ask = false;
        }
        let view = runtime.pause_view(&id);
        let gone = runtime.left_nothing(&id);
        {
            let mut workers = lock(&self.dot_workers);
            workers.add_paused(entry);
            workers.change_paused(&id, |entry| {
                match &view {
                    Some(view) => entry.refresh(&view.background, boot),
                    None => entry.process_gone(gone),
                }
                if stopped_by_other {
                    entry.stopped_by_other();
                }
                entry.ask || entry.worth_keeping()
            });
        }
        self.show_again(&id);
    }

    /// サービスを止める直前に、止めると失われるものを記録する。閉じたあとの版が、続きを頼むか、次の発言に知らせを
    /// 添える。ドレインの途中で記録すると、見送ったときに事実と違う文が届く。
    pub(super) fn record_paused_on_stop(&self, runtime: &dyn AgentRuntime, held: &[SessionId]) {
        let Ok(state) = lock(&self.inner).store.state() else {
            return;
        };
        let now = self.clock.now();
        let boot = self.bot_boot_generation();
        let recent = |view: &PauseView| {
            view.turn_ended
                .is_none_or(|at| at.secs_until(now) < BACKGROUND_ASK_SECS)
        };
        for session in &state.sessions {
            let id = &session.id;
            if session.role != Some(SessionRole::Work) || !held.contains(id) {
                continue;
            }
            // Codex の会話は起こし直せないので、続きを頼まない（#90）。
            if session.provider == Provider::Codex {
                continue;
            }
            let view = runtime.pause_view(id);
            let known = view.is_some();
            let view = view.unwrap_or_default();
            let running: Vec<_> = view.background.iter().filter(|t| !t.ambient).collect();
            let new = |kind| Paused::new(id.clone(), now, boot, kind);
            let tools = || view.tools.iter().map(|tool| tool.name.clone()).collect();
            let entry = match session.state {
                SessionState::WaitingPermission | SessionState::WaitingInput => {
                    // 答えを待っている操作そのものは、再開の判断待ちが知らせる（#331）。
                    let mut open: Vec<String> = tools();
                    let asked = state.open_attention.iter().find_map(|a| {
                        let permission = a.permission.as_ref()?;
                        // 保留の確認（#841）は、この会話が今待っている操作ではない。
                        if is_held_permission(&a.id) {
                            return None;
                        }
                        (a.session.as_ref() == Some(id)).then_some(&permission.tool_name)
                    });
                    let asked = asked.and_then(|name| open.iter().position(|tool| tool == name));
                    if let Some(at) = asked.or((!open.is_empty()).then_some(0)) {
                        open.remove(at);
                    }
                    let mut entry = new(PausedKind::Waiting);
                    entry.ask = false;
                    entry.open = open;
                    Some(entry).filter(|e| !e.open.is_empty() || !running.is_empty())
                }
                _ if view.in_turn || (!known && session.state == SessionState::Working) => {
                    let mut entry = new(match view.own_turn {
                        true => PausedKind::OwnTurn,
                        false => PausedKind::Turn,
                    });
                    entry.ask = !view.stopped_by_other;
                    entry.open = tools();
                    Some(entry)
                }
                _ if lock(&self.dot_workers).paused(id).is_some() => {
                    let back = recent(&view) && self.left_behind(id);
                    lock(&self.dot_workers).change_paused(id, |entry| {
                        entry.ask |= back;
                        if known {
                            entry.refresh(&view.background, boot);
                        }
                        if view.stopped_by_other {
                            entry.stopped_by_other();
                        }
                        entry.ask || entry.worth_keeping()
                    });
                    None
                }
                _ if !running.is_empty() && !tracks_finished(&state, id) => {
                    let mut entry = new(PausedKind::Background);
                    entry.ask = recent(&view) && !view.stopped_by_other;
                    Some(entry)
                }
                _ => None,
            };
            if let Some(entry) = entry {
                let stopped = view.stopped_by_other;
                self.keep_paused(runtime, entry, stopped);
            }
        }
    }

    /// 閉じ終えた会話の裏の作業を、確かめた分だけ「止まった」にする。残りは次の版が確かめる。
    pub(super) fn settle_closed_on_stop(&self, runtime: &dyn AgentRuntime, held: &[SessionId]) {
        for id in held {
            let gone = !self.is_remote(id) && runtime.left_nothing(id);
            lock(&self.dot_workers).change_paused(id, |entry| {
                entry.process_gone(gone);
                true
            });
        }
    }

    /// 止めた会話に渡そうとして、メモリで順番を待っている発言を、保存先の順番待ちに移す。
    pub(super) fn keep_waiting_messages(&self, runtime: &mut dyn AgentRuntime) {
        for waiting in runtime.take_waiting() {
            let id = &waiting.session;
            let dot = lock(&self.dots)
                .iter()
                .find(|(_, entry)| entry.session().as_ref() == Some(id))
                .map(|(dot, _)| dot.clone());
            let target = dot.map_or_else(
                || QueueTarget::Session(id.clone()),
                QueueTarget::Coordinator,
            );
            let mut kept = true;
            for (text, images) in &waiting.messages {
                if !images.is_empty() {
                    eprintln!("deck-service: {id} への発言の画像は、順番待ちに残せない");
                }
                if let Err(error) = self.hold_while_draining(target.clone(), text) {
                    kept = false;
                    eprintln!(
                        "deck-service: {id} への発言を順番待ちに残せない: {}",
                        error.message
                    );
                }
            }
            // 知らせは、もうこの発言に付いている。残すと二重に付く。
            let noted = |entry: &Paused| entry.asked.is_some();
            let noted = lock(&self.dot_workers).paused(id).is_some_and(noted);
            if kept && noted {
                self.forget_paused(id);
            }
            // 枠切れの続きの文も、いっしょに移った。残すと、次の版が「途切れた」と知らせる（#1718）。
            if kept && self.limit_asked(id) {
                self.drop_limit_stop(id);
            }
        }
    }

    /// 裏の作業が止まったかを、確かめられるところまで確かめる。会話を起こす前と、知らせを渡す前に呼ぶ。`runtime` の
    /// ほかのロックを持たずに呼ぶ。
    pub(super) fn settle_lost(&self, runtime: &dyn AgentRuntime, id: &SessionId) {
        let Some(entry) = lock(&self.dot_workers).paused(id).cloned() else {
            return;
        };
        let remote = self.is_remote(id);
        let ended = |boot: &u64| !remote && self.earlier_run_ended(id, *boot);
        let ended: Vec<u64> = entry.unconfirmed().into_iter().filter(ended).collect();
        let alive = runtime.pause_view(id).is_some();
        let gone = !remote && runtime.left_nothing(id);
        lock(&self.dot_workers).change_paused(id, |entry| {
            if !alive {
                entry.process_gone(gone);
            }
            ended.iter().for_each(|boot| entry.confirm_stopped(*boot));
            true
        });
    }

    /// 別の端末で動かす会話か。接続先に残ったものは、ここからは分からない。
    pub(super) fn is_remote(&self, id: &SessionId) -> bool {
        self.owned_session(id)
            .is_ok_and(|session| self.devices.find(&session.host).is_some())
    }

    /// 会話に発言を渡す。版の切り替えで止めた記録があれば、知らせを1つにまとめて渡し、返事を待つ。
    pub(super) fn send_noting(
        &self,
        runtime: &mut dyn AgentRuntime,
        id: &SessionId,
        text: &str,
        images: &[ImageInput],
    ) -> Result<SendOutcome, AgentError> {
        self.send_noting_by(runtime, id, text, |runtime, text| match images {
            [] => runtime.send(id, text),
            images => runtime.send_with_images(id, text, images),
        })
    }

    /// [`Self::send_noting`] の、渡し方を決める形。
    pub(super) fn send_noting_by(
        &self,
        runtime: &mut dyn AgentRuntime,
        id: &SessionId,
        text: &str,
        send: impl FnOnce(&mut dyn AgentRuntime, &str) -> Result<SendOutcome, AgentError>,
    ) -> Result<SendOutcome, AgentError> {
        self.refuse_unsendable(id)?;
        self.settle_lost(runtime, id);
        // コマンドに知らせを足すと、コマンドの引数になる。
        let noted = !text.starts_with('/') && {
            let workers = lock(&self.dot_workers);
            workers.paused(id).is_some_and(|e| e.asked.is_none())
        };
        if !noted {
            return send(runtime, text);
        }
        let text = lock(&self.dot_workers)
            .paused(id)
            .map_or_else(|| text.to_string(), |entry| entry.attach(text));
        let sent = send(runtime, &text);
        match &sent {
            Ok(outcome) => self.note_sent(id, outcome),
            // その実行には二度と書けないので、残すと永久に待つ。
            Err(AgentError::DeliveryUnknown) => self.forget_paused(id),
            Err(_) => {}
        }
        sent
    }

    /// 知らせを渡したことを覚える。
    fn note_sent(&self, id: &SessionId, outcome: &SendOutcome) {
        let asked = Asked {
            turn: outcome.turn_id.clone(),
            at: self.clock.now(),
        };
        lock(&self.dot_workers).change_paused(id, |entry| {
            entry.asked = Some(asked);
            entry.blocked = None;
            true
        });
    }

    /// 今の回に、枠がなくて渡せないものがあった。
    pub(super) fn want_room(&self) {
        lock(&self.update_pause).wants_room = true;
    }

    /// 枠を待った長さを数え直す。ドレインに入る（[`UpdatePause::begin`]）のと入れ違いで終わった回が、始まりを
    /// 書き直すことがあるので、ドレインの間の回ごとに呼ぶ（#1550）。
    pub(super) fn forget_room_wait(&self) {
        lock(&self.update_pause).no_room_since = None;
    }

    /// 枠待ちが長く続いていれば、置き忘れの裏の作業を持つプロセスを1つ止める。渡す回の終わりに呼ぶ。
    pub(super) fn free_room(&self, runtime: &mut dyn AgentRuntime) {
        let now = self.clock.now();
        // bot の停止中は止めないので、待った長さにも数えない。数えると、再開したとたんに止める（#1722）。
        let running = self.bot_running();
        let since = {
            let mut pause = lock(&self.update_pause);
            let wanted = std::mem::take(&mut pause.wants_room) && running;
            pause.no_room_since = wanted.then(|| pause.no_room_since.unwrap_or(now));
            pause.no_room_since
        };
        let long = since.is_some_and(|since| since.secs_until(now) >= ROOM_WAIT_SECS);
        if long && runtime.stop_leftover() {
            self.pump_locked(runtime);
        }
    }

    /// 続きをまだ頼んでいない会話か。ためた発言は、続きと一緒に渡す。
    pub(super) fn awaits_continuation(&self, id: &SessionId) -> bool {
        lock(&self.dot_workers)
            .paused(id)
            .is_some_and(|entry| entry.ask && entry.asked.is_none())
    }

    /// 続きを頼む相手が残っていて、新しい作業を待たせるか。返事を待つだけのものと、わけがあって頼めないものは、
    /// 1件のためにほかを止めないよう数えない。起動の直後は、止まった作業を見る回が先に回るまで待たせる（#877）。
    pub(super) fn continuations_wait(&self) -> bool {
        let reported = lock(&self.update_pause).reported;
        let workers = lock(&self.dot_workers);
        (!reported && workers.has_interrupted()) || workers.all_paused().iter().any(Paused::waits)
    }

    /// 続きを頼むまでの作業を、見張りには動いているものとして見せる。相手がターンの途中なら、そのまま見せる。
    /// 利用枠が戻るのを待つ作業（#1223）も同じ。
    pub(super) fn show_paused_as_moving(&self, state: &mut StoredState) {
        for session in &mut state.sessions {
            if self.limit_waits(&session.id) {
                session.state = SessionState::Queued;
            }
        }
        let workers = lock(&self.dot_workers);
        for session in &mut state.sessions {
            let hidden = workers
                .paused(&session.id)
                .is_some_and(|entry| entry.ask && entry.blocked != Some(Blocked::Busy));
            if hidden {
                session.state = SessionState::Queued;
            }
        }
    }

    /// 返すセッションに、更新のため一時停止した時刻と、続きをまだ頼めないわけを入れる。
    pub(super) fn show_paused(&self, session: &mut AgentSession) {
        let workers = lock(&self.dot_workers);
        let entry = workers.paused(&session.id).filter(|entry| entry.ask);
        session.paused_for_update = entry.map(|entry| entry.since);
        // 再開したあと、次に頼むまで（ドレインの間は、頼まない）は、前の「bot を停止している」が残っている。
        let running = self.bot_running();
        session.paused_hold = entry
            .and_then(hold_of)
            .filter(|hold| *hold != PausedHold::BotStopped || !running);
    }

    /// bot を停止したか再開したら、止めている会話を配り直す。ドレインの間は続きを頼まないので、開いたままの画面に前の
    /// わけが残る（#1690）。
    pub(super) fn show_paused_again(&self) {
        let running = self.bot_running();
        let before = lock(&self.update_pause).bot_ran.replace(running);
        if before.is_none_or(|before| before == running) {
            return;
        }
        let told = |entry: &&Paused| hold_of(entry) == Some(PausedHold::BotStopped);
        let entries = lock(&self.dot_workers).all_paused().to_vec();
        for entry in entries.iter().filter(|entry| entry.ask).filter(told) {
            self.show_again(&entry.session);
        }
    }

    pub(super) fn show_paused_in(&self, event: &mut DeckEvent) {
        if let DeckEvent::SessionUpdated(session) = event {
            self.show_paused(session);
        }
    }

    /// 一時停止の出入りを画面に出すため、会話の今の版をもう一度配る。
    pub(super) fn show_again(&self, id: &SessionId) {
        let now = self.clock.now();
        let mut inner = lock(&self.inner);
        let Ok(session) = self.find_session(&inner, id) else {
            return;
        };
        if let Err(error) = self.record(&mut inner, now, DeckEvent::SessionUpdated(session)) {
            eprintln!("deck-service: {id} の一時停止を配れない: {error}");
        }
    }

    /// 記録を外す。
    pub(super) fn forget_paused(&self, id: &SessionId) {
        let mut shown = false;
        lock(&self.dot_workers).change_paused(id, |entry| {
            shown = entry.ask;
            false
        });
        if shown {
            self.show_again(id);
        }
    }

    /// 利用者か bot が会話を止めたので、続きを頼まない。伝えることがあれば、次の発言に添えるために残す。続きを待って
    /// いた会話なら `true`。
    pub(super) fn drop_continuation(&self, runtime: &dyn AgentRuntime, id: &SessionId) -> bool {
        if !lock(&self.dot_workers).asks(id) {
            // 知らせを添えた発言も止まったので、次の発言に添え直す。
            lock(&self.dot_workers).change_paused(id, |entry| {
                entry.stopped_by_other();
                true
            });
            return false;
        }
        self.settle_lost(runtime, id);
        lock(&self.dot_workers).change_paused(id, |entry| {
            entry.stopped_by_other();
            entry.worth_keeping()
        });
        self.show_again(id);
        true
    }

    /// 版の切り替えで止めた作業に、続きを頼む。`runtime` のロックを持ったまま、`deliver_queued` から呼ぶ
    /// （ドレインの間は呼ばれない）。bot の停止中も、手動の作業には頼む。
    pub(super) fn continue_paused(&self, runtime: &mut dyn AgentRuntime) {
        if lock(&self.dot_workers).all_paused().is_empty()
            || self.stopping.load(std::sync::atomic::Ordering::SeqCst)
        {
            return;
        }
        let entries = lock(&self.dot_workers).all_paused().to_vec();
        let mut woken = 0;
        for mut entry in entries {
            let id = &entry.session.clone();
            if !entry.ask && self.left_behind(id) {
                entry.ask = true;
                lock(&self.dot_workers).change_paused(id, |entry| {
                    entry.ask = true;
                    entry.left_to_limit = false;
                    true
                });
                self.show_again(id);
            }
            if !entry.ask {
                // 知らせを添える相手がもういない。
                if self.owned_session(id).map_or(true, |s| is_ended(s.state)) {
                    self.forget_paused(id);
                }
                continue;
            }
            let outcome = self.continue_one(runtime, &entry, &mut woken);
            match outcome {
                Outcome::Asked | Outcome::Done => {}
                Outcome::Later(blocked) => {
                    let now = self.clock.now();
                    let mut changed = false;
                    lock(&self.dot_workers).change_paused(id, |entry| {
                        let before = hold_of(entry);
                        entry.blocked = blocked;
                        changed = hold_of(entry) != before;
                        if blocked == Some(Blocked::Process) {
                            entry.process_seen.get_or_insert(now);
                        }
                        true
                    });
                    if changed {
                        self.show_again(id);
                    }
                }
                Outcome::Failed(why) => {
                    self.give_up(runtime, id, &why, false);
                }
                Outcome::Unconfirmed => {
                    self.tell_unconfirmed_resume(id);
                    self.close_continuation(runtime, id, &Milestone::Unconfirmed);
                }
            }
        }
    }

    /// 止めた会話1つに、続きを頼む。
    fn continue_one(
        &self,
        runtime: &mut dyn AgentRuntime,
        entry: &Paused,
        woken: &mut usize,
    ) -> Outcome {
        let id = &entry.session;
        let now = self.clock.now();
        if let Some(asked) = &entry.asked {
            return match asked.at.secs_until(now) >= GIVE_UP_SECS {
                true => Outcome::Unconfirmed,
                false => Outcome::Asked,
            };
        }
        let state = match lock(&self.inner).store.state() {
            Ok(state) => state,
            Err(error) => {
                eprintln!("deck-service: 続きを頼む作業の状態を読めない: {error}");
                return Outcome::Later(None);
            }
        };
        let session = state.sessions.iter().find(|s| &s.id == id);
        let Some(session) = session.filter(|s| !is_ended(s.state)) else {
            self.forget_paused(id);
            return Outcome::Done;
        };
        if tracks_finished(&state, id) {
            self.forget_paused(id);
            self.record_restart_handling(id, RestartAction::Left, reason::WORK_FINISHED);
            return Outcome::Done;
        }
        // 止めたあとに採用を外した（#1709）か、止まったターンの間に取り消していた（#2162）。
        let withdrawn = self
            .withdrawn_since(&state, id, entry.since)
            .and_then(|after| Ok(after || self.cancelled_in_turn(&state, id)?));
        match withdrawn {
            Ok(false) => {}
            Ok(true) => {
                self.drop_continuation(runtime, id);
                self.record_restart_handling(id, RestartAction::Left, reason::WITHDRAWN);
                return Outcome::Done;
            }
            Err(error) => {
                eprintln!("deck-service: {id} の作業を今も採用しているか分からない: {error}");
                return Outcome::Later(None);
            }
        }
        if self.drop_if_stopped(runtime, id) {
            return Outcome::Done;
        }
        if runtime.write_unknown(id) {
            self.tell_resume(
                id,
                "続きを頼めていない。この会話のプロセスは、前の書き込みが届いたか分からないので、閉じてから送る",
            );
            self.forget_paused(id);
            self.record_restart_handling(id, RestartAction::Left, reason::RESUME_STUCK);
            return Outcome::Done;
        }
        // ためた発言があれば、先頭の1つと一緒に渡す。だれの発言かで、渡す道が決まる。
        let target = QueueTarget::Session(id.clone());
        let next = match self.next_waiting(&target) {
            Ok(next) => next,
            Err(error) => {
                eprintln!("deck-service: 順番待ちを読めない: {error}");
                return Outcome::Later(None);
            }
        };
        // 利用枠が切れて止まった会話を続けるかは、枠切れの側が決める。続けるなら、枠が戻ってから、知らせを添えて1回だけ
        // 頼む（`limit_resume.rs`、#1223）。続けないと決めたあとに、こちらから頼まない（#1698）。
        if next.is_none() && self.limit_decides(id) {
            self.drop_continuation(runtime, id);
            lock(&self.dot_workers).change_paused(id, |entry| {
                entry.left_to_limit = true;
                true
            });
            return Outcome::Done;
        }
        let by_bot = match &next {
            Some(Next::User(_)) => false,
            Some(Next::Old(_) | Next::Bot(_)) => true,
            None => match self.is_bot_work(&state, id) {
                Ok(bot) => bot,
                Err(error) => return Outcome::Failed(error.message),
            },
        };
        // 画面の人の発言が待っていれば、停止中も、その発言と一緒に続ける（#1455）。
        let person = matches!(next, Some(Next::User(_)))
            && self.person_row_waits(&target)
            && (self.bot_running() || self.user_may_run(id));
        let stopped = !self.bot_running() && !person;
        let live = runtime.live_sessions().contains(id) || runtime.parked_sessions().contains(id);
        let gate = match self.bot_target_of(id, &[]) {
            Ok(gate) => gate,
            Err(error) => return Outcome::Failed(error.to_string()),
        };
        if (by_bot && !self.bot.gate.allows(&gate)) || (!live && stopped) {
            return Outcome::Later(Some(self.held_by_bot()));
        }
        // 枠のために止めた会話も、続けるにはプロセスを起こすので、停止中は待つ。枠を待った長さには数えない（#1722）。
        if stopped && !runtime.live_sessions().contains(id) {
            return Outcome::Later(Some(Blocked::BotStopped));
        }
        // 失敗が続いて止めている Track の作業には、だれが始めたものでも、利用者が再開するまで頼まない（#1052）。
        // 利用者の発言が待っていれば渡す。その発言が続きの代わりになる。
        if !matches!(next, Some(Next::User(_))) && self.session_stopped(id) {
            return Outcome::Later(Some(Blocked::Held));
        }
        if self.ensure_not_restoring(id).is_err() {
            return Outcome::Later(Some(Blocked::Held));
        }
        // 前の Codex が残っているかもしれないフォルダでは起こせない（#90）。起こす数に入れると、ほかの作業まで待つ。
        if self.waits_for_folder(runtime, session) {
            return Outcome::Later(Some(Blocked::Held));
        }
        if !live && !self.is_remote(id) && previous_process_running(session) {
            let waited = entry
                .process_seen
                .is_some_and(|at| at.secs_until(now) >= GIVE_UP_SECS);
            return match waited {
                true => Outcome::Failed("前のプロセスが終わらない".into()),
                false => Outcome::Later(Some(Blocked::Process)),
            };
        }
        // 裏のサブエージェントだけが動く会話は「作業中」に見えるが、渡せる。
        let busy = match runtime.pause_view(id) {
            Some(view) => {
                view.in_turn
                    || (session_busy(session.state) && session.state != SessionState::Working)
            }
            None => session_busy(session.state),
        };
        if busy {
            return Outcome::Later(Some(Blocked::Busy));
        }
        let wakes = runtime.pause_view(id).is_none();
        if !runtime.can_run_now(id) {
            self.want_room();
            return Outcome::Later(None);
        }
        if wakes && *woken >= WAKE_AT_ONCE {
            return Outcome::Later(None);
        }
        *woken += usize::from(wakes);
        let by = if by_bot {
            StartedBy::Bot
        } else {
            StartedBy::Manual
        };
        if let Err(error) = self.revive_if_unknown(runtime, id, by, person) {
            return match error.hint {
                _ if !self.bot_running() => Outcome::Later(Some(Blocked::BotStopped)),
                Some(ApiErrorHint::RetryLater) => Outcome::Later(Some(Blocked::Held)),
                _ => Outcome::Failed(error.message),
            };
        }
        // 起こす間に枠が埋まった。プールの順番待ちには入れない。
        if !runtime.can_run_now(id) {
            return Outcome::Later(None);
        }
        let outcome = match next {
            Some(next) => {
                self.hand_with_continuation(runtime, id, next, person);
                // 渡せなければ、発言は順番待ちに、続きは記録に残っている。
                let asked = |entry: &Paused| entry.asked.is_some();
                let asked = lock(&self.dot_workers).paused(id).map(asked);
                match asked {
                    Some(true) => Outcome::Asked,
                    Some(false) => Outcome::Later(None),
                    // 届いたか分からない。順番待ちの側が、そのことを残している。
                    None => Outcome::Done,
                }
            }
            None => self.ask_to_continue(runtime, id, by_bot, &gate),
        };
        if matches!(outcome, Outcome::Asked) {
            self.record_restart_handling(id, RestartAction::Resumed, reason::RESUMED_PAUSED);
        }
        outcome
    }

    /// 起きている会話に、続きを頼む文だけを渡す。
    fn ask_to_continue(
        &self,
        runtime: &mut dyn AgentRuntime,
        id: &SessionId,
        by_bot: bool,
        gate: &super::bot_control::gate::BotTarget,
    ) -> Outcome {
        self.settle_lost(runtime, id);
        let current = self.bot_boot_generation();
        let text = lock(&self.dot_workers)
            .paused(id)
            .map(|entry| entry.text(entry.boot < current));
        let Some(Some(text)) = text else {
            // 裏の作業は、止める前に終わっていた。
            self.forget_paused(id);
            return Outcome::Done;
        };
        let sent = if by_bot {
            self.bot_boundary("continue_paused");
            let Some(permit) = self.bot.gate.permit(gate) else {
                return Outcome::Later(Some(self.held_by_bot()));
            };
            let marked = self.mark_for_bot(runtime, id);
            let sent = marked.and_then(|()| runtime.send(id, &text));
            drop(permit);
            sent
        } else {
            runtime.send(id, &text)
        };
        if let Ok(outcome) = &sent {
            self.note_sent(id, outcome);
        }
        self.pump_locked(runtime);
        match sent {
            Ok(_) => Outcome::Asked,
            Err(AgentError::Fenced(why)) if why != FencedWhy::Reclaiming && !self.bot_running() => {
                Outcome::Later(Some(Blocked::BotStopped))
            }
            Err(AgentError::Fenced(_) | AgentError::BotWorkUnrecorded(_)) => {
                Outcome::Later(Some(Blocked::Held))
            }
            Err(AgentError::DeliveryUnknown) => Outcome::Unconfirmed,
            // 起こした直後に終わった。終わった記録が来て、回数を数える。
            Err(AgentError::Exited { .. } | AgentError::NotOwned(_)) => Outcome::Later(None),
            Err(error) => Outcome::Failed(agent_error(error).message),
        }
    }

    /// bot の停止か保護で頼めないとき、そのどちらか。
    fn held_by_bot(&self) -> Blocked {
        match self.bot_running() {
            true => Blocked::RepoProtected,
            false => Blocked::BotStopped,
        }
    }

    /// bot が始めたか、担当の bot がいるか、Deck が自動で始めた作業か。
    pub(super) fn is_bot_work(
        &self,
        state: &StoredState,
        id: &SessionId,
    ) -> Result<bool, ApiError> {
        let has_dot = lock(&self.dot_workers).dot_of(id).is_some();
        Ok(has_dot || auto_started(state, id) || self.started_by_bot(id)?)
    }

    /// 続きを頼めない作業を、失敗に数え（#1052）、一覧から外して知らせる。`ended` は、頼んだ続きの終わり方を見て
    /// あきらめるとき。続きを待つ会話でなければ `false`。
    fn give_up(
        &self,
        runtime: &mut dyn AgentRuntime,
        id: &SessionId,
        why: &str,
        ended: bool,
    ) -> bool {
        eprintln!("deck-service: 版の切り替えで止めた {id} に続きを頼めない: {why}");
        // 発言に添えただけの知らせなら、もう渡してある。
        if !lock(&self.dot_workers).asks(id) {
            self.forget_paused(id);
            return false;
        }
        // 止めたことを知らせに載せるので、先に数える。
        match ended {
            true => self.count_ended_continuation(id),
            false => self.count_failed_resume(id),
        }
        self.close_continuation(runtime, id, &Milestone::Interrupted { resumed: false });
        true
    }

    /// 続きを頼めなかった（届いたか分からない）作業の記録を外し、担当の dot に知らせる。いなければ、扱いに残す。
    fn close_continuation(
        &self,
        runtime: &mut dyn AgentRuntime,
        id: &SessionId,
        milestone: &Milestone,
    ) {
        self.forget_paused(id);
        let unconfirmed = matches!(milestone, Milestone::Unconfirmed);
        let dot = lock(&self.dot_workers).dot_of(id);
        let (action, why) = match (&dot, unconfirmed) {
            (Some(_), true) => (RestartAction::DotNotified, reason::RESUME_UNCONFIRMED_DOT),
            (Some(_), false) => (RestartAction::DotNotified, reason::RESUME_FAILED_DOT),
            (None, true) => (RestartAction::Left, reason::RESUME_UNCONFIRMED_ALONE),
            (None, false) => (RestartAction::Left, reason::RESUME_FAILED_ALONE),
        };
        self.record_restart_handling(id, action, why);
        if let Some(dot) = dot {
            let text = self.worker_notice(id, milestone);
            self.push_dot_result(&dot, self.repos_of_session(id), text);
            self.send_dot_results(runtime, &dot);
        }
    }
}

/// 切り替えるとターンの途中で止まる会話か。質問の答え待ちは、いつ答えが来るか分からないので待たない。
fn blocks(state: SessionState, view: Option<&PauseView>) -> bool {
    match state {
        SessionState::WaitingPermission | SessionState::Queued => true,
        SessionState::WaitingInput => false,
        SessionState::Working => view.is_none_or(|view| view.in_turn),
        _ => view.is_some_and(|view| view.in_turn),
    }
}
