//! 同時に動かすプロセスの数を抑え、無操作のプロセスを止める [`AgentRuntime`]。
//!
//! [`ProcessPool`] は別の [`AgentRuntime`] を包む。呼ぶ側から見たセッションは、次の5つのどれかになる。
//!
//! - 動いている：中の runtime がプロセスを持つ。
//! - 止めた：無操作か上限で、プロセスだけを終わらせた。状態は止める前のまま見せ、次の送信で
//!   `--resume` する。
//! - 順番待ち：上限に達していて止められるプロセスがない。発言をためておき、空いたら起こして送る。
//! - 止めている途中：止めたか起動に失敗したが、プロセスが終わったと確かめられない（#90）。まだ動いているものとして
//!   枠に数え、確かめられたら、止めたものにするか消す。
//! - 終わらせている途中：Codex だけ。終わりを頼んだか自分で落ちたが、全部消えたという証明をまだ受け取っていない（#90）。
//!   枠に数え、終わりの出来事（`Done`・`Failed`）で消す。起こし直さない。
//!
//! Codex は、枠が空いていなければ起動を断り、順番待ちにしない。枠を空けるために Deck が止めることも、無操作で止めることも
//! ない（#90 設計 v2.9l 6.3）。
//!
//! 処理中と、権限の確認を待っているプロセスは止めない。ターンが終わっていても、裏の作業（コマンド、
//! サブエージェント）が動いているプロセスは止めない（#807。止めると裏の作業が失われる。上限に届いて
//! 順番待ちが5分続いたときだけ、最後のターンから30分を過ぎたものを止める。bot の停止だけは、裏の作業を待たずに
//! 終える）。無操作の時間は、
//! 裏の作業が終わってから数える。止めたセッションと順番待ちはメモリにだけ持つので、サービスを再起動すると、
//! 順番待ちの発言は失われる。

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};

use deck_api::{
    AgentSession, DeckEvent, Freshness, HostId, ObservationSource, OwnedProcess, Ownership,
    RepoRef, SendOutcome, SessionId, SessionObservation, SessionRole, SessionSkill, SessionState,
    Timestamp, TurnFinished,
};

use crate::input::WRITE_LIMIT;
use crate::permit::AlwaysPermit;
use crate::runtime::{new_uuid, now};
use crate::{
    AgentError, AgentRuntime, ApprovalAnswerErrorKind, ApprovalSender, ClaudeCodeExecutor,
    CodexAppServerExecutor, Executor, ExecutorRoute, Fence, FencedWhy, ImageInput,
    LaunchGeneration, LaunchSpec, PauseStop, PauseView, PermissionDecision, Permit, StartFrom,
    StartPermit, StartedBy, StartedSession, WaitingMessages, both_paths, overlaps,
};

/// まだ起こしていないプロセスの pid。
const NO_PID: u32 = 0;

/// 1回に止める、無操作のプロセスの数。終わりを待つ間は呼ぶ側も待つので、残りは次の回に止める。
const STOP_AT_ONCE: usize = 1;

/// [`AgentRuntime::park`] が、待機になってから止めるまで待つ秒数。CLI は `result` のあとに待機を知らせる
/// ので、その間に渡した発言や、裏の作業の終わりで始まる続きのターンを、止めて失わないようにする。
const PARK_GRACE_SECS: i64 = 30;

/// 枠を空けるために止めるのを、手が空いてから待つ秒数。待機の知らせは `result` より 1〜2 ミリ秒遅れるので、
/// その間に渡した発言を、止めて失わないようにする（#877）。
const IDLE_SETTLE_SECS: i64 = 5;

/// 裏の作業を置き忘れと見るまでの、最後のターンからの秒数（30分）。[`PoolLimits::max_live_processes`] に
/// 届いて、順番待ちが [`LEFTOVER_WAIT_SECS`] 秒続いたときだけ使う。
const LEFTOVER_SECS: i64 = 30 * 60;

/// 置き忘れの裏の作業を止めるまでに、順番待ちが続いた秒数（5分）。ほかのターンがすぐ終わって場所が空く
/// ときに、長いビルドを止めないようにするため。
const LEFTOVER_WAIT_SECS: i64 = 5 * 60;

/// プロセスの制限。既定はどちらもなし。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct PoolLimits {
    /// 同時に動かすプロセスの上限。`None` は上限なし。
    pub max_live_processes: Option<u32>,
    /// 無操作でプロセスを止めるまでの秒数。`None` は止めない。
    pub idle_stop_secs: Option<u32>,
}

struct Tracked {
    /// 起こし直すときの設定。`first_seq` と `prior_usage` は出来事に合わせて進める。
    spec: LaunchSpec,
    /// 最後に出した記録。
    record: AgentSession,
    /// CLI に発言を渡したことがある。ないセッションは CLI に会話が残らず `--resume` できないので、
    /// 起こし直すときは最初と同じ始め方にする。
    has_input: bool,
    /// 今のプロセスに、まだ何も渡していない（発言なしで起こし直した。渡すものはサービスが持っている）。
    unused: bool,
    /// 最後のターンの終わりか、発言・答えを渡した時刻。裏の作業では進めない。
    last_activity: Timestamp,
    /// 裏の作業が動いているのを最後に見た時刻。
    background_seen: Option<Timestamp>,
    slot: Slot,
    /// 順番待ちから起こしたときに、時間の上限で渡しきれなかった発言（元の順）。次の回に渡す（#773）。
    held: Vec<Pending>,
}

impl Tracked {
    /// 無操作の時間を数え始める時刻。裏の作業があったときは、終わってから数える。
    fn idle_from(&self) -> Timestamp {
        self.background_seen
            .map_or(self.last_activity, |seen| seen.max(self.last_activity))
    }

    fn is_codex(&self) -> bool {
        self.spec.route == ExecutorRoute::CodexAppServer
    }

    /// 枠に数えるプロセス。止めている途中と、終わらせている途中のものも、まだ動いている。
    fn runs(&self) -> bool {
        match self.slot {
            Slot::Running { .. } | Slot::Stopping { .. } | Slot::Ending => true,
            Slot::Stopped | Slot::Queued { .. } => false,
        }
    }
}

enum Slot {
    Running {
        busy: bool,
    },
    Stopped,
    Queued {
        order: u64,
        /// 待ち始めた時刻。停止か保護で起こせない間は、待った長さに数えない（[`ProcessPool::run_queued`]）。
        since: Timestamp,
        messages: Vec<Pending>,
        person: Person,
    },
    Stopping {
        then: After,
        messages: Vec<Pending>,
        person: Person,
    },
    /// Codex を終わらせている途中。中の runtime が終わりの出来事を出すまで続く。
    Ending,
}

/// Deck の画面を開いている人が、この会話が起きるのを待っているか（#1455）。待っていれば、bot の停止中も順番が来たら
/// 起こす。枠と一緒に消えるので、起こしたあとの起動には残らない。
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Person {
    No,
    /// 発言が待っている。発言は呼ぶ側が持っていて（[`AgentRuntime::note_person_waits`]）、取り消されることがある。
    Row,
    /// 発言が待っている。発言はこのプールが持っている。
    Message,
    /// 始めた作業が待っている。
    Start,
}

/// 止めている途中のプロセスが消えたあと、どうするか。
#[derive(Clone, Copy, PartialEq)]
enum After {
    /// 止めたものにする（ためた発言があれば起こし直す）。終わりは見せず、この状態のまま続けられるようにする。
    Stopped(SessionState),
    /// 利用者が終わらせた。終わりを見せて、消す。
    Closed,
    /// 起動の失敗。終わりはもう見せたので、何も見せずに消す。
    Forget,
}

/// 場所を空けようとした結果。
#[derive(PartialEq)]
enum Room {
    Free,
    /// 少し待てば空く。止めたがまだ消えないか、手が空いたばかりのものしかない。この回は、ほかを止めずに待つ。
    Soon,
    Full,
}

/// 順番を待つあいだためておく発言。
struct Pending {
    text: String,
    images: Vec<ImageInput>,
    needs: Needs,
}

/// 渡すのに要る許可（#773）。
#[derive(Debug, Clone, PartialEq, Eq)]
enum Needs {
    /// 利用者の発言。いつでも渡す。
    Nothing,
    /// 利用者から統括 dot への発言。bot のターンが始まるので、止まっている間は渡さない。すぐに渡せるときと同じく、
    /// リポジトリの保護は見ない。
    Open,
    /// bot の発言。止まっている間と、対象のリポジトリ（属さないものは空）の保護中は渡さない。
    Repos(Vec<RepoRef>),
}

impl Needs {
    /// 今の停止と保護の写しでは渡してよいか。止まっているかは、呼ぶ側がフェンスで見る。
    fn allowed(&self, permits: &dyn StartPermit) -> bool {
        match self {
            Self::Nothing | Self::Open => true,
            Self::Repos(repos) => permits.allowed(repos),
        }
    }

    /// 渡し終えるまで持つ許可。取れなければ `None`、要らなければ `Some(None)`。
    fn acquire<'a>(&self, permits: &'a dyn StartPermit) -> Option<Option<Permit<'a>>> {
        match self {
            Self::Nothing => Some(None),
            Self::Open => permits.acquire_open().map(Some),
            Self::Repos(repos) => permits.acquire(repos).map(Some),
        }
    }
}

/// ためた発言を続けて渡すのに要る許可。bot の発言があれば、その対象。bot の発言が順番待ちに入るのは、bot が起こした
/// 実行の最初の発言だけなので、対象は1組に決まる。
fn needs_of(messages: &[Pending]) -> Needs {
    let bot = messages
        .iter()
        .find(|message| matches!(message.needs, Needs::Repos(_)));
    let dot = messages.iter().find(|message| message.needs == Needs::Open);
    bot.or(dot)
        .map_or(Needs::Nothing, |message| message.needs.clone())
}

pub struct ProcessPool<R> {
    inner: R,
    limits: PoolLimits,
    /// 同時に動かす Codex の上限（[`Self::with_codex_max_live`]）。
    codex_max_live: u32,
    host: HostId,
    clock: Box<dyn Fn() -> Timestamp + Send>,
    sessions: HashMap<SessionId, Tracked>,
    /// 次の [`AgentRuntime::drain_events`] で渡す出来事。
    events: Vec<DeckEvent>,
    /// [`Self::events`] と一緒に取り込んだ合図と、そのうち、出来事を渡し終えたもの。
    signals: Vec<crate::ExecutorSignal>,
    told: Vec<crate::ExecutorSignal>,
    next_order: u64,
    /// bot の発言を渡してよいかを聞く先（#773）。
    permit: Arc<dyn StartPermit>,
}

impl<R: AgentRuntime> ProcessPool<R> {
    pub fn new(inner: R, limits: PoolLimits, host: HostId) -> Self {
        Self {
            inner,
            limits,
            codex_max_live: 0,
            host,
            clock: Box::new(now),
            sessions: HashMap::new(),
            events: Vec::new(),
            signals: Vec::new(),
            told: Vec::new(),
            next_order: 0,
            permit: Arc::new(AlwaysPermit),
        }
    }

    /// 無操作の時間を測る時計を差し替える。
    pub fn with_clock(mut self, clock: impl Fn() -> Timestamp + Send + 'static) -> Self {
        self.clock = Box::new(clock);
        self
    }

    /// 同時に動かす Codex の上限。既定は0で、Codex は起こせない。[`PoolLimits::max_live_processes`] があれば、Claude の枠を
    /// 1つ残すように、それより1つ少ない数までにする。
    pub fn with_codex_max_live(mut self, max: u32) -> Self {
        self.codex_max_live = max;
        self
    }

    /// 中の runtime の出来事を取り込み、状態を合わせる。
    fn sync(&mut self) {
        for event in self.inner.drain_events() {
            self.observe(event);
        }
        self.signals.extend(self.inner.drain_signals());
        self.release_gone();
        // 裏の作業が動いている間は、無操作の時間を進めない。終わった知らせで続きのターンが始まる前に、
        // 止めないようにするため。
        let now = (self.clock)();
        for id in self.inner.background_sessions() {
            if let Some(tracked) = self.sessions.get_mut(&id) {
                tracked.background_seen = Some(now);
            }
        }
    }

    fn observe(&mut self, mut event: DeckEvent) {
        if let DeckEvent::SessionUpdated(AgentSession { id, .. })
        | DeckEvent::TurnFinished(TurnFinished { session: id, .. }) = &event
            && let Some(Slot::Stopping { then, .. }) = self.sessions.get(id).map(|t| &t.slot)
            && *then == After::Forget
        {
            // 起動の失敗は、もう知らせてある。
            return;
        }
        let now = (self.clock)();
        match &mut event {
            DeckEvent::SessionUpdated(session) => {
                if let Some(tracked) = self.sessions.get_mut(&session.id)
                    && let Slot::Stopping { then, .. } = tracked.slot
                {
                    if let After::Stopped(state) = then
                        && session.state == SessionState::Done
                    {
                        session.state = state;
                    }
                    if session.parent.is_none() {
                        session.parent = tracked.record.parent.clone();
                    }
                    tracked.record = session.clone();
                }
                if let Some(tracked) = self.sessions.get_mut(&session.id)
                    && let Slot::Running { busy } = &mut tracked.slot
                {
                    // `--resume` した記録には fork 元がないので、引き継ぐ。
                    if session.parent.is_none() {
                        session.parent = tracked.record.parent.clone();
                    }
                    let working = matches!(
                        session.state,
                        SessionState::Working
                            | SessionState::WaitingPermission
                            | SessionState::WaitingInput
                    );
                    if *busy && !working {
                        tracked.last_activity = now;
                    }
                    *busy = working;
                    if session.usage.is_some() {
                        tracked.spec.prior_usage = session.usage.clone();
                    }
                    tracked.record = session.clone();
                    // Codex の「中断」は、もう続けられない。消えたと証明されるまで枠を持つ。
                    if tracked.is_codex() && session.state == SessionState::Interrupted {
                        tracked.slot = Slot::Ending;
                    }
                    // 自分で終わったプロセスは、もう持たない。
                    if matches!(session.state, SessionState::Done | SessionState::Failed)
                        && let Some(ended) = self.sessions.remove(&session.id)
                        && !ended.held.is_empty()
                    {
                        eprintln!(
                            "deck-agent: 終わった {} に渡しきれなかった発言が {} 件ある",
                            session.id,
                            ended.held.len()
                        );
                    }
                } else if let Some(tracked) = self.sessions.get_mut(&session.id)
                    && matches!(tracked.slot, Slot::Ending)
                {
                    tracked.record = session.clone();
                    if matches!(session.state, SessionState::Done | SessionState::Failed) {
                        self.sessions.remove(&session.id);
                    }
                }
            }
            DeckEvent::MessageAppended(message) => {
                if let Some(tracked) = self.sessions.get_mut(&message.session) {
                    tracked.spec.first_seq = message.seq.saturating_add(1);
                }
            }
            DeckEvent::TurnFinished(done) => {
                if let Some(tracked) = self.sessions.get_mut(&done.session) {
                    tracked.last_activity = now;
                }
            }
            _ => {}
        }
        self.events.push(event);
    }

    /// 記録の状態を変えて、出来事にする。
    fn announce(&mut self, id: &SessionId, state: SessionState) {
        let now = (self.clock)();
        if let Some(tracked) = self.sessions.get_mut(id) {
            tracked.record.state = state;
            tracked.record.observed = Some(SessionObservation {
                at: now,
                source: ObservationSource::StreamJson,
            });
            tracked.record.freshness = Freshness::Fresh;
            self.events
                .push(DeckEvent::SessionUpdated(tracked.record.clone()));
        }
    }

    /// 枠に数えるプロセスの数。
    fn running(&self) -> usize {
        self.sessions.values().filter(|t| t.runs()).count()
    }

    /// 止めている途中のセッション。
    fn stopping(&self) -> Vec<SessionId> {
        self.sessions
            .iter()
            .filter(|(_, tracked)| matches!(tracked.slot, Slot::Stopping { .. }))
            .map(|(id, _)| id.clone())
            .collect()
    }

    /// 止めたか起動に失敗したプロセスが残っていれば、枠を「止めている途中」にする。残っていなければ何もしない。
    fn keep_if_left(&mut self, id: &SessionId, then: After) {
        if self.inner.unreaped().contains(id)
            && let Some(tracked) = self.sessions.get_mut(id)
        {
            let (messages, person) = match &mut tracked.slot {
                Slot::Queued {
                    messages, person, ..
                } => (std::mem::take(messages), *person),
                _ => (Vec::new(), Person::No),
            };
            tracked.slot = Slot::Stopping {
                then,
                messages,
                person,
            };
        }
    }

    /// 止めている途中のうち、プロセスが消えたものの枠を空ける。終わりの出来事は、もう取り込んである。
    fn release_gone(&mut self) {
        let stopping = self.stopping();
        if stopping.is_empty() {
            return;
        }
        let left = self.inner.unreaped();
        for id in stopping.iter().filter(|id| !left.contains(id)) {
            let Some(tracked) = self.sessions.get_mut(id) else {
                continue;
            };
            let Slot::Stopping {
                then,
                messages,
                person,
            } = &mut tracked.slot
            else {
                continue;
            };
            let (messages, person) = (std::mem::take(messages), *person);
            match *then {
                After::Stopped(_) if messages.is_empty() => tracked.slot = Slot::Stopped,
                After::Stopped(_) => {
                    // 前に渡しきれなかった発言を、追い越さない。
                    let mut all = std::mem::take(&mut tracked.held);
                    all.extend(messages);
                    self.wait_in_line(id, all, person);
                }
                After::Closed => {
                    // 持つ前に失敗した子は、終わりの出来事を出さない。
                    if tracked.record.state != SessionState::Done {
                        self.announce(id, SessionState::Done);
                    }
                    self.sessions.remove(id);
                }
                After::Forget => {
                    self.sessions.remove(id);
                }
            }
        }
    }

    /// 止めた会話を起こす順番を待つ。
    fn wait_in_line(&mut self, id: &SessionId, messages: Vec<Pending>, person: Person) {
        let slot = Slot::Queued {
            order: self.order(),
            since: (self.clock)(),
            messages,
            person,
        };
        if let Some(tracked) = self.sessions.get_mut(id) {
            tracked.slot = slot;
        }
        self.announce(id, SessionState::Queued);
    }

    /// 利用者が終わらせるので、止めている途中のものも、消えたら起こし直さない。
    fn give_up_waiting(&mut self, id: &SessionId) {
        if let Some(tracked) = self.sessions.get_mut(id)
            && let Slot::Stopping { then, messages, .. } = &mut tracked.slot
        {
            if *then != After::Forget {
                *then = After::Closed;
            }
            messages.clear();
            tracked.held.clear();
        }
    }

    /// 利用者が終わらせようとしたが、終わりを確かめられなかった。
    fn close_failed(&mut self, id: &SessionId) {
        if !self.stopping().contains(id) {
            self.keep_if_left(id, After::Closed);
        }
        self.give_up_waiting(id);
    }

    /// 止めてよいプロセス。ターンの途中でなく、裏の作業も動いていないもの。届いたか分からない書き込みが残る
    /// 実行と、渡しきれずに残した発言を持つ実行も止めない（#773。残した発言は、動いている実行にだけ渡す）。Codex は、手が
    /// 空いていても止めない（#90）。
    fn stoppable(&self) -> impl Iterator<Item = (&SessionId, &Tracked)> {
        let background = self.inner.background_sessions();
        self.sessions.iter().filter(move |(id, tracked)| {
            matches!(tracked.slot, Slot::Running { busy: false })
                && !tracked.is_codex()
                && tracked.held.is_empty()
                && !background.contains(id)
                && !self.inner.write_unknown(id)
        })
    }

    /// 止めてよいプロセスのうち、無操作がいちばん長いもの。
    fn longest_idle(&self) -> Option<SessionId> {
        self.stoppable()
            .min_by_key(|(id, tracked)| (tracked.idle_from().unix_secs(), &id.0))
            .map(|(id, _)| id.clone())
    }

    /// 枠を空けるために止めてよいほど、手が空いてから時間がたったか。
    fn settled(&self, id: &SessionId) -> bool {
        let now = (self.clock)();
        self.sessions
            .get(id)
            .is_some_and(|tracked| tracked.idle_from().secs_until(now) >= IDLE_SETTLE_SECS)
    }

    /// 手が空いて5秒たてば、先に並んでいる会話へ枠を譲るもの。その前に次の発言を渡すと、譲る時が来ない（#877）。
    /// 順番が来て起きたばかりの会話は、待っていた発言を受け取ってから譲る。
    fn gives_way(&self, id: &SessionId) -> bool {
        self.sessions.get(id).is_some_and(|tracked| !tracked.unused)
            && self.next_runnable().is_some()
            && self
                .limits
                .max_live_processes
                .is_some_and(|max| self.running() >= max as usize)
            && self.longest_idle().as_ref() == Some(id)
    }

    /// `waiting` が [`LEFTOVER_WAIT_SECS`] 秒待っても場所が空かないとき、置き忘れの裏の作業を持つプロセスを
    /// 1つ止める。止めたら `true`。
    fn stop_leftover_for(&mut self, waiting: &SessionId) -> bool {
        let now = (self.clock)();
        let waited = self.sessions.get(waiting).is_some_and(|tracked| {
            matches!(tracked.slot, Slot::Queued { since, .. }
                if since.secs_until(now) >= LEFTOVER_WAIT_SECS)
        });
        waited && self.stop_oldest_leftover()
    }

    /// 置き忘れの裏の作業を持つプロセスのうち、最後のターンから [`LEFTOVER_SECS`] 秒を過ぎた、いちばん古いものを
    /// 止める。裏の作業が失われたことが分かるよう、その会話は「中断」にして見せる。
    fn stop_oldest_leftover(&mut self) -> bool {
        let now = (self.clock)();
        let oldest = self
            .sessions
            .iter()
            .filter(|(id, tracked)| {
                matches!(tracked.slot, Slot::Running { busy: false })
                    && !tracked.is_codex()
                    && tracked.last_activity.secs_until(now) >= LEFTOVER_SECS
                    && !self.inner.write_unknown(id)
            })
            .min_by_key(|(id, tracked)| (tracked.last_activity.unix_secs(), &id.0))
            .map(|(id, _)| id.clone());
        let Some(id) = oldest else {
            return false;
        };
        eprintln!(
            "deck-agent: 上限に届いて待っているものがあるので、裏の作業が残ったままの {id} を止める"
        );
        if !self.stop(&id) {
            if let Some(tracked) = self.sessions.get_mut(&id)
                && let Slot::Stopping { then, .. } = &mut tracked.slot
            {
                *then = After::Stopped(SessionState::Interrupted);
            }
            return false;
        }
        self.announce(&id, SessionState::Interrupted);
        true
    }

    /// 順番を待っているセッションを、順番どおりに並べる。
    fn queued(&self) -> Vec<SessionId> {
        let mut waiting: Vec<(u64, &SessionId)> = self
            .sessions
            .iter()
            .filter_map(|(id, tracked)| match tracked.slot {
                Slot::Queued { order, .. } => Some((order, id)),
                _ => None,
            })
            .collect();
        waiting.sort_by_key(|(order, _)| *order);
        waiting.into_iter().map(|(_, id)| id.clone()).collect()
    }

    /// 送るものがあって順番を待っているうち、今の停止と保護で起こせるものがあるか。
    fn message_waits(&self) -> bool {
        self.sessions.iter().any(|(id, tracked)| {
            matches!(&tracked.slot, Slot::Queued { messages, .. } if !messages.is_empty())
                && self.runnable(id)
        })
    }

    /// 順番待ちのうち、今の停止と保護で起こせる先頭。起こせない実行は先客に数えない。保護や停止が続く間、関係の
    /// ないリポジトリの起動や、利用者が画面から始める作業まで後ろに並び続けるのを防ぐ（#773・#1455）。
    fn next_runnable(&self) -> Option<SessionId> {
        self.queued().into_iter().find(|id| self.runnable(id))
    }

    /// 順番待ちの `id` を、今の停止と保護で起こせるか。
    fn runnable(&self, id: &SessionId) -> bool {
        matches!(self.sessions.get(id).map(|t| &t.slot), Some(Slot::Queued { messages, .. })
            if needs_of(messages).allowed(self.permit.as_ref()))
            && self.passes_fence(id)
    }

    /// 順番待ちの `id` を起こすのを、今のフェンスが断らないか。
    fn passes_fence(&self, id: &SessionId) -> bool {
        self.sessions.get(id).is_some_and(|tracked| {
            matches!(tracked.slot, Slot::Queued { person, .. }
                if self.refusal(id, &tracked.spec, person != Person::No).is_none())
        })
    }

    /// `spec` の会話を起こすのを、今のフェンスか、終わる途中の Codex が断るなら、その理由。`person` は、画面の人の要求か（#1455）。
    fn refusal(&self, id: &SessionId, spec: &LaunchSpec, person: bool) -> Option<FencedWhy> {
        if self.is_reclaiming(spec) {
            return Some(FencedWhy::Reclaiming);
        }
        match self.inner.fence() {
            Fence::Open => None,
            Fence::Unknown => Some(FencedWhy::Restoring),
            Fence::Paused if !spec.is_users() => Some(match person {
                true => FencedWhy::BotSession,
                false => FencedWhy::Paused,
            }),
            Fence::Paused if !person => Some(FencedWhy::NotScreen),
            Fence::Paused if self.permit.user_may_run(id) => None,
            Fence::Paused => Some(FencedWhy::BotSession),
        }
    }

    /// Claude の `spec` の作業フォルダを、まだ消えたと確かめていない Codex が使っているか。動いている Codex とは、Claude
    /// どうしと同じく、同じフォルダを使える。
    fn is_reclaiming(&self, spec: &LaunchSpec) -> bool {
        if spec.route == ExecutorRoute::CodexAppServer || spec.remote.is_some() {
            return false;
        }
        let leaving = self.sessions.values().filter(|tracked| {
            tracked.is_codex() && matches!(tracked.slot, Slot::Ending | Slot::Stopping { .. })
        });
        let dirs: Vec<PathBuf> = leaving
            .flat_map(|tracked| both_paths(tracked.spec.run_dir()))
            .collect();
        overlaps(&dirs, &spec.cwd)
    }

    /// 中の runtime でプロセスを起こす。起こすのは、ここからだけにする。
    ///
    /// 画面の人の要求（`person`）でも、起こす直前に、bot の会話になっていないかをもう一度聞く。フェンスが開いていても
    /// 聞く。枠を空けるのを待つ間に bot が停止すると、bot の会話がそのまま通ってしまうため（#1455）。
    fn start_inner(
        &mut self,
        id: &SessionId,
        mut spec: LaunchSpec,
        person: bool,
    ) -> Result<StartedSession, AgentError> {
        let users = spec.is_users();
        spec.by_person = person && users && self.permit.user_may_run(id);
        // 枠を空けるのを待つ間に、Codex が落ちることがある。
        if self.is_reclaiming(&spec) {
            return Err(AgentError::Fenced(FencedWhy::Reclaiming));
        }
        let passes = spec.by_person;
        // 中の runtime が分かるのは、断ったことだけ。利用者の会話に「bot の作業は始められない」と言わない。
        self.inner.start(spec).map_err(|error| match error {
            AgentError::Fenced(FencedWhy::Paused) if users && !passes => {
                AgentError::Fenced(match person {
                    true => FencedWhy::BotSession,
                    false => FencedWhy::NotScreen,
                })
            }
            error => error,
        })
    }

    /// もう1つ起こせるように、必要なら無操作のプロセスを止める。起こせない実行のために待機中のプロセスを止めない
    /// よう、今のフェンスが断らないと確かめてから呼ぶ（#773）。
    fn make_room(&mut self) -> Room {
        let Some(max) = self.limits.max_live_processes else {
            return Room::Free;
        };
        while self.running() >= max as usize {
            let Some(id) = self.longest_idle() else {
                return Room::Full;
            };
            if !self.settled(&id) || !self.stop(&id) {
                return Room::Soon;
            }
        }
        Room::Free
    }

    /// Codex をもう1つ起こせるか。空いていなければ断り、順番待ちにはしない（#90 設計 v2.9l 6.3）。
    ///
    /// Codex の枠を先に見る。どうせ断る Codex のために、Claude を止めない。
    fn make_codex_room(&mut self) -> Result<(), AgentError> {
        let spared = self
            .limits
            .max_live_processes
            .map(|max| max.saturating_sub(1));
        let max = spared.map_or(self.codex_max_live, |spared| {
            spared.min(self.codex_max_live)
        });
        if max == 0 {
            return Err(AgentError::CodexDisabled);
        }
        let codex = |t: &&Tracked| t.is_codex() && t.runs();
        let live: Vec<&Tracked> = self.sessions.values().filter(codex).collect();
        if live.len() >= max as usize {
            // 次の発言か、本人の答えを待っている。準備の途中は作業中なので、入らない。終わらせている途中は、記録がまだ「手が
            // 空いた」のことがある。
            let waits = |tracked: &&Tracked| {
                matches!(tracked.slot, Slot::Running { .. })
                    && matches!(
                        tracked.record.state,
                        SessionState::Idle
                            | SessionState::WaitingPermission
                            | SessionState::WaitingInput
                    )
            };
            if !live.iter().all(waits) {
                return Err(AgentError::NoSlot);
            }
            let mut held: Vec<_> = live.iter().map(|t| t.record.id.clone()).collect();
            held.sort_by(|a, b| a.0.cmp(&b.0));
            return Err(AgentError::SlotHeldIdle(held));
        }
        // 先に待っている Claude を追い越さない。
        if self.next_runnable().is_some() || self.make_room() != Room::Free {
            return Err(AgentError::NoSlot);
        }
        Ok(())
    }

    /// 動いている Codex に終わりを頼む。消えるのは待たない。
    fn begin_end(&mut self, id: &SessionId) -> Result<(), AgentError> {
        self.inner.begin_close(id)?;
        if let Some(tracked) = self.sessions.get_mut(id) {
            tracked.slot = Slot::Ending;
        }
        self.sync();
        Ok(())
    }

    /// 動いている Codex か。
    fn runs_codex(&self, id: &SessionId) -> bool {
        self.sessions
            .get(id)
            .is_some_and(|t| t.is_codex() && matches!(t.slot, Slot::Running { .. }))
    }

    /// プロセスだけを終わらせる。セッションの状態は、止める前のまま見せる。実行枠が空いたら `true`。
    fn stop(&mut self, id: &SessionId) -> bool {
        let Some(tracked) = self.sessions.get_mut(id) else {
            return false;
        };
        tracked.slot = Slot::Stopping {
            then: After::Stopped(tracked.record.state),
            messages: Vec::new(),
            person: Person::No,
        };
        if let Err(error) = self.inner.close(id) {
            eprintln!("deck-agent: {id} を止められない: {error}");
        }
        // 中の runtime がプロセスを手放していれば、ここで止めたものになる。
        self.sync();
        !self.stopping().contains(id)
    }

    /// 委譲の前に、保存済みの経路・実行枠・世代を確かめる。どれかが合わなければ委譲も回収もしない。
    /// 経路の不一致は `wrong_route`、経路が一致しても実行枠・生きた委譲先がない、または世代が
    /// 一致しなければ `stale_generation`（v2.9 §3.1）。
    fn approval_gate(
        &self,
        route: ExecutorRoute,
        session: &SessionId,
        generation: LaunchGeneration,
    ) -> Result<(), ApprovalAnswerErrorKind> {
        let Some(tracked) = self.sessions.get(session) else {
            return Err(ApprovalAnswerErrorKind::StaleGeneration);
        };
        if route != tracked.spec.route {
            return Err(ApprovalAnswerErrorKind::WrongRoute);
        }
        let running = matches!(tracked.slot, Slot::Running { .. });
        if !running || self.inner.generation(session) != Some(generation) {
            return Err(ApprovalAnswerErrorKind::StaleGeneration);
        }
        Ok(())
    }

    fn stop_idle(&mut self) {
        let Some(limit) = self.limits.idle_stop_secs else {
            return;
        };
        let now = (self.clock)();
        // bot の停止中は、止めた会話を起こし直せないことがある（画面の外からの発言）。利用者が始めた会話は、停止中も
        // 続けられるように残す（#773）。
        let fenced = self.inner.fence() != Fence::Open;
        let idle: Vec<SessionId> = self
            .stoppable()
            .filter(|(_, tracked)| !fenced || tracked.spec.started_by != StartedBy::Manual)
            .filter(|(_, tracked)| tracked.idle_from().secs_until(now) >= i64::from(limit))
            .map(|(id, _)| id.clone())
            .take(STOP_AT_ONCE)
            .collect();
        for id in idle {
            self.stop(&id);
        }
    }

    /// 起こした（か順番待ちにした）セッションを持つ。
    fn track(&mut self, id: SessionId, pid: u32, mut spec: LaunchSpec, slot: Slot) {
        // 画面の人の要求は、この1回の起動だけのもの（#1455）。
        spec.by_person = false;
        // 記録の形は、実行役で違う。
        let codex;
        let executor: &dyn Executor = match spec.route {
            ExecutorRoute::ClaudeCode => &ClaudeCodeExecutor,
            ExecutorRoute::CodexAppServer => {
                codex = CodexAppServerExecutor::default();
                &codex
            }
        };
        let mut record = executor
            .session(&spec, id.clone(), spec.host_or(&self.host), pid)
            .snapshot();
        let previous = self.sessions.get(&id);
        if record.parent.is_none() {
            record.parent = previous.and_then(|tracked| tracked.record.parent.clone());
        }
        let has_input = spec.prompt.is_some() || matches!(spec.start, StartFrom::Resume(_));
        let tracked = Tracked {
            unused: spec.prompt.is_none(),
            spec,
            record,
            has_input,
            last_activity: (self.clock)(),
            background_seen: None,
            slot,
            held: Vec::new(),
        };
        self.sessions.insert(id, tracked);
    }

    fn enqueue(
        &mut self,
        id: SessionId,
        mut spec: LaunchSpec,
    ) -> Result<StartedSession, AgentError> {
        let needs = match spec.started_by {
            StartedBy::Bot => Needs::Repos(spec.bot_repos.clone()),
            StartedBy::Manual => Needs::Nothing,
        };
        let messages: Vec<Pending> = spec
            .prompt
            .take()
            .map(|text| Pending {
                text,
                images: Vec::new(),
                needs,
            })
            .into_iter()
            .collect();
        let person = match &spec.start {
            _ if !spec.by_person => Person::No,
            StartFrom::Resume(_) if messages.is_empty() => Person::Row,
            StartFrom::Resume(_) => Person::Message,
            StartFrom::New | StartFrom::Fork(_) => Person::Start,
        };
        let slot = Slot::Queued {
            order: self.order(),
            since: (self.clock)(),
            messages,
            person,
        };
        self.track(id.clone(), NO_PID, spec, slot);
        self.announce(&id, SessionState::Queued);
        Ok(StartedSession {
            id,
            pid: NO_PID,
            cli_version: None,
        })
    }

    /// 起こせなかったプロセスが残っていれば、枠に数え続ける。中の runtime がこのセッションの出来事をもう出して
    /// いれば、画面に出ているので、終わりもここで見せる。
    fn start_failed(&mut self, id: SessionId, spec: LaunchSpec) {
        if !self.inner.unreaped().contains(&id) {
            return;
        }
        if let Some(tracked) = self.sessions.get(&id) {
            // 止めてあった会話は、止めたままに戻す。
            let state = tracked.record.state;
            self.keep_if_left(&id, After::Stopped(state));
            return;
        }
        let before = self.events.len();
        self.sync();
        let shown = self.events[before..].iter().rev().find_map(|e| match e {
            DeckEvent::SessionUpdated(session) if session.id == id => Some(session.clone()),
            _ => None,
        });
        let slot = Slot::Stopping {
            then: After::Forget,
            messages: Vec::new(),
            person: Person::No,
        };
        self.track(id.clone(), NO_PID, spec, slot);
        if let Some(record) = shown
            && let Some(tracked) = self.sessions.get_mut(&id)
        {
            tracked.record = record;
            self.announce(&id, SessionState::Failed);
        }
    }

    /// 新しく起こす前に見ること。Codex なら、枠も空ける。
    fn admit(&mut self, id: &SessionId, spec: &LaunchSpec) -> Result<(), AgentError> {
        let codex = spec.route == ExecutorRoute::CodexAppServer;
        if let Some(why) = self.refusal(id, spec, spec.by_person) {
            return Err(AgentError::Fenced(why));
        }
        match self.sessions.get(id) {
            Some(Tracked {
                slot: Slot::Stopping { .. } | Slot::Ending,
                ..
            }) => Err(AgentError::NotReaped),
            // 枠を入れ替えると、動いている Codex が数から漏れる。
            Some(held) if codex || held.is_codex() => {
                Err(AgentError::Spawn(format!("{id} はもう持っている")))
            }
            _ if codex => self.make_codex_room(),
            _ => Ok(()),
        }
    }

    fn order(&mut self) -> u64 {
        self.next_order += 1;
        self.next_order
    }

    /// 止めたセッションか順番待ちのセッションのプロセスを起こす。`person` は、画面の人の要求か。
    fn launch(&mut self, id: &SessionId, person: bool) -> Result<(), AgentError> {
        let Some(tracked) = self.sessions.get(id) else {
            return Err(AgentError::NotOwned(id.clone()));
        };
        let mut spec = tracked.spec.clone();
        spec.prompt = None;
        if tracked.has_input {
            spec.start = StartFrom::Resume(id.clone());
        } else if !matches!(spec.start, StartFrom::Resume(_)) {
            spec.session_id = Some(id.clone());
        }
        let started = self.start_inner(id, spec, person)?;
        let now = (self.clock)();
        if let Some(tracked) = self.sessions.get_mut(id) {
            tracked.slot = Slot::Running { busy: false };
            tracked.unused = true;
            tracked.last_activity = now;
            tracked.record.state = SessionState::Idle;
            tracked.record.ownership = Ownership::Owned(OwnedProcess { pid: started.pid });
            // 起こした世代の登録に付いた。次に起こす実行には、また仕事を渡すときに付ける。
            tracked.spec.bot_work = false;
        }
        self.sync();
        Ok(())
    }

    /// 動いているプロセスに発言を渡す。
    fn deliver(
        &mut self,
        id: &SessionId,
        text: &str,
        images: &[ImageInput],
        limit: Duration,
    ) -> Result<SendOutcome, AgentError> {
        let sent = self.inner.send_within(id, text, images, limit);
        self.note_delivery(id, sent)
    }

    /// 発言を渡した結果を覚える。
    fn note_delivery(
        &mut self,
        id: &SessionId,
        sent: Result<SendOutcome, AgentError>,
    ) -> Result<SendOutcome, AgentError> {
        // 届いたか分からないときも、届いていれば会話は残り、ターンが動いている。
        let outcome = match sent {
            Ok(outcome) => Ok(outcome),
            Err(AgentError::DeliveryUnknown) => Err(AgentError::DeliveryUnknown),
            Err(error) => return Err(error),
        };
        let now = (self.clock)();
        if let Some(tracked) = self.sessions.get_mut(id) {
            tracked.has_input = true;
            tracked.unused = false;
            tracked.last_activity = now;
            tracked.slot = Slot::Running { busy: true };
        }
        self.sync();
        outcome
    }

    /// 順番待ちを、起こせるだけ起こす。同じ候補は1回の処理で1度だけ試す。bot の一時停止中（#773）は、画面の人が
    /// 待っている利用者の会話だけを起こし（#1455）、ほかは発言も順番もそのまま残して、再開したあとの回に任せる。
    ///
    /// bot の発言を持つ候補は、許可を取ってから起こし、ためた発言を渡し終えるまで持つ。取れなければ、枠を空けず、
    /// 起こさずに、次の候補へ進む（個別の保護は候補ごとに違うため）。
    fn run_queued(&mut self) {
        self.restart_held_waits();
        let permits = Arc::clone(&self.permit);
        for id in self.queued() {
            if !self.passes_fence(&id) {
                continue;
            }
            let (needs, silent, person) = match self.sessions.get(&id).map(|t| &t.slot) {
                Some(Slot::Queued {
                    messages, person, ..
                }) => (
                    needs_of(messages),
                    messages.is_empty(),
                    *person != Person::No,
                ),
                _ => continue,
            };
            let Some(_permit) = needs.acquire(permits.as_ref()) else {
                continue;
            };
            let free = match self.make_room() {
                Room::Free => true,
                Room::Soon => false,
                // 送るものがないのに、ほかの会話の裏の作業を失わせない。後ろの発言は待たせない（#877）。
                Room::Full if silent => continue,
                Room::Full => self.stop_leftover_for(&id) && self.make_room() == Room::Free,
            };
            if !free {
                break;
            }
            let messages = match self.sessions.get_mut(&id).map(|tracked| &mut tracked.slot) {
                Some(Slot::Queued { messages, .. }) => std::mem::take(messages),
                _ => continue,
            };
            match self.launch(&id, person) {
                Ok(()) => {}
                // 確かめたあとにフェンスが閉じた。起こしていないので、発言を元の並びで戻して待たせておく
                // （枠は順番待ちのままなので、順番の値は変わっていない）。
                Err(AgentError::Fenced(why)) => {
                    if let Some(Tracked {
                        slot: Slot::Queued { messages: held, .. },
                        ..
                    }) = self.sessions.get_mut(&id)
                    {
                        *held = messages;
                    }
                    // 停止中なら、後ろで待つ利用者の会話は起こせる。フォルダのせいなら、後ろは別のフォルダ。
                    if self.inner.fence() == Fence::Open && why != FencedWhy::Reclaiming {
                        break;
                    }
                    continue;
                }
                Err(error) => {
                    eprintln!("deck-agent: 順番を待っていた {id} を起こせない: {error}");
                    self.announce(&id, SessionState::Failed);
                    self.keep_if_left(&id, After::Forget);
                    if !self.stopping().contains(&id) {
                        self.sessions.remove(&id);
                    }
                    continue;
                }
            }
            // 起こしただけで発言がないときも、順番待ちでなくなったことを知らせる。
            if messages.is_empty() {
                self.announce(&id, SessionState::Idle);
            }
            self.deliver_all(&id, messages);
        }
    }

    /// 今の停止と保護で起こせないものは、枠を待った長さを数え直す。止めていた時間も数えると、解けたとたんに、ほかの
    /// 会話の裏の作業を止める（[`Self::stop_leftover_for`]、#1722）。
    fn restart_held_waits(&mut self) {
        let now = (self.clock)();
        for id in self.queued() {
            if !self.runnable(&id)
                && let Some(tracked) = self.sessions.get_mut(&id)
                && let Slot::Queued { since, .. } = &mut tracked.slot
            {
                *since = now;
            }
        }
    }

    /// 前の回に時間の上限で渡しきれなかった発言を、元の順で渡す。
    fn run_held(&mut self) {
        let permits = Arc::clone(&self.permit);
        let waiting: Vec<SessionId> = self
            .sessions
            .iter()
            .filter(|(id, tracked)| {
                !tracked.held.is_empty()
                    && matches!(tracked.slot, Slot::Running { .. })
                    && !self.inner.write_unknown(id)
            })
            .map(|(id, _)| id.clone())
            .collect();
        for id in waiting {
            let Some(tracked) = self.sessions.get_mut(&id) else {
                continue;
            };
            let Some(_permit) = needs_of(&tracked.held).acquire(permits.as_ref()) else {
                continue;
            };
            let messages = std::mem::take(&mut tracked.held);
            self.deliver_all(&id, messages);
        }
    }

    /// ためた発言を続けて渡す。書き込みを待つのは合計で [`WRITE_LIMIT`] までにする（許可を持ったまま停止を
    /// 待たせないため）。上限を過ぎた残りは、元の順で残す。
    fn deliver_all(&mut self, id: &SessionId, messages: Vec<Pending>) {
        let until = Instant::now() + WRITE_LIMIT;
        let mut messages = messages.into_iter();
        while let Some(message) = messages.next() {
            let left = until.saturating_duration_since(Instant::now());
            if left.is_zero() {
                self.hold(id, std::iter::once(message).chain(messages));
                return;
            }
            match self.deliver(id, &message.text, &message.images, left) {
                Ok(_) => {}
                // 届いたか分からない発言は渡し直さない。後ろは、この実行にはもう書かないので残しておく。
                Err(AgentError::DeliveryUnknown) => {
                    eprintln!(
                        "deck-agent: 順番を待っていた {id} への発言が届いたか分からない（渡し直さない）"
                    );
                    let at = (self.clock)();
                    self.events
                        .push(crate::unconfirmed_delivery(Some(id), None, at));
                    self.hold(id, messages);
                    return;
                }
                Err(AgentError::InputStuck) => {
                    self.hold(id, std::iter::once(message).chain(messages));
                    return;
                }
                Err(error) => {
                    eprintln!("deck-agent: 順番を待っていた {id} に送れない: {error}");
                    return;
                }
            }
        }
    }

    fn hold(&mut self, id: &SessionId, messages: impl Iterator<Item = Pending>) {
        if let Some(tracked) = self.sessions.get_mut(id) {
            tracked.held.extend(messages);
        }
    }

    /// [`AgentRuntime::send_within`] の中身。`person` は、画面の人が何を待っているか（#1455）。
    fn send_from(
        &mut self,
        session: &SessionId,
        text: &str,
        images: &[ImageInput],
        limit: Duration,
        person: Person,
    ) -> Result<SendOutcome, AgentError> {
        self.sync();
        self.refuse_codex(session)?;
        // 統括 dot のターンは、利用者の発言で始まるものも bot のターンなので、止まっている間は渡さない（#773）。
        let dot = self
            .sessions
            .get(session)
            .is_some_and(|tracked| tracked.spec.role == SessionRole::Coordinator);
        let pending = || Pending {
            text: text.to_string(),
            images: images.to_vec(),
            needs: if dot { Needs::Open } else { Needs::Nothing },
        };
        let others_waiting = self.next_runnable().is_some();
        let refused = self
            .sessions
            .get(session)
            .filter(|tracked| matches!(tracked.slot, Slot::Stopped))
            .and_then(|tracked| self.refusal(session, &tracked.spec, person != Person::No));
        match self
            .sessions
            .get_mut(session)
            .map(|tracked| &mut tracked.slot)
        {
            Some(Slot::Queued {
                messages,
                person: waits,
                ..
            }) => {
                messages.push(pending());
                *waits = (*waits).max(person);
                return Ok(waiting());
            }
            Some(Slot::Stopping {
                then: After::Stopped(_),
                messages,
                person: waits,
            }) => {
                messages.push(pending());
                *waits = (*waits).max(person);
                return Ok(waiting());
            }
            Some(Slot::Stopping { .. } | Slot::Ending) => return Err(AgentError::NotReaped),
            Some(Slot::Stopped) => {
                if let Some(why) = refused {
                    return Err(AgentError::Fenced(why));
                }
                if others_waiting || self.make_room() != Room::Free {
                    self.wait_in_line(session, vec![pending()], person);
                    return Ok(waiting());
                }
                if let Err(error) = self.launch(session, person != Person::No) {
                    if let Some(tracked) = self.sessions.get(session) {
                        let state = tracked.record.state;
                        self.keep_if_left(session, After::Stopped(state));
                    }
                    return Err(error);
                }
            }
            Some(Slot::Running { .. }) | None => {}
        }
        // 前の発言が渡しきれずに残っていれば、追い越さない。
        if let Some(tracked) = self.sessions.get_mut(session)
            && !tracked.held.is_empty()
        {
            tracked.held.push(pending());
            return Ok(waiting());
        }
        self.deliver(session, text, images, limit)
    }

    /// Codex へは [`AgentRuntime::start_turn`] だけで渡す。`Ok` で「渡した」と読む道に入れると、断られた発言が消える。
    fn refuse_codex(&self, session: &SessionId) -> Result<(), AgentError> {
        match self.sessions.get(session).is_some_and(Tracked::is_codex) {
            true => Err(AgentError::NotOwned(session.clone())),
            false => Ok(()),
        }
    }

    /// [`AgentRuntime::send_now`] の中身。
    fn send_now_from(
        &mut self,
        session: &SessionId,
        text: &str,
        images: &[ImageInput],
        person: Person,
    ) -> Result<SendOutcome, AgentError> {
        self.sync();
        self.refuse_codex(session)?;
        match self.sessions.get(session).map(|tracked| &tracked.slot) {
            Some(Slot::Queued { .. } | Slot::Stopping { .. } | Slot::Stopped | Slot::Ending) => {
                self.send_from(session, text, images, WRITE_LIMIT, person)
            }
            Some(Slot::Running { .. }) | None => {
                let sent = self.inner.send_now(session, text, images);
                self.note_delivery(session, sent)
            }
        }
    }
}

fn waiting() -> SendOutcome {
    SendOutcome {
        turn_id: None,
        queued: true,
        duplicate: false,
    }
}

impl<R: AgentRuntime> AgentRuntime for ProcessPool<R> {
    /// 順番待ちにしたときの `pid` は 0。
    fn start(&mut self, mut spec: LaunchSpec) -> Result<StartedSession, AgentError> {
        self.sync();
        let codex = spec.route == ExecutorRoute::CodexAppServer;
        // 起こす前に記録と紐づけを作るのと、失敗したときに残った子を引けるように、ID を先に決める。呼び出し側が
        // 先に決めていれば（起動元を起動前に保存するため、#773）それを使う。
        let id = match (&spec.start, &spec.session_id) {
            (StartFrom::Resume(id), _) | (_, Some(id)) => id.clone(),
            (_, None) if codex => {
                return Err(AgentError::Spawn("Codex のセッションの ID がない".into()));
            }
            (_, None) => SessionId(new_uuid()?),
        };
        // 最初の発言も、準備ができてから [`AgentRuntime::start_turn`] で渡す。
        if codex && spec.prompt.is_some() {
            return Err(AgentError::Spawn(
                "Codex は、最初の発言を付けて起こせない".into(),
            ));
        }
        if !matches!(spec.start, StartFrom::Resume(_)) {
            spec.session_id = Some(id.clone());
        }
        let person = spec.by_person;
        self.admit(&id, &spec)?;
        if !codex && (self.next_runnable().is_some() || self.make_room() != Room::Free) {
            // 先に待っているものがあれば、追い越さない。
            return self.enqueue(id, spec);
        }
        let started = match self.start_inner(&id, spec.clone(), person) {
            Ok(started) => started,
            Err(error) => {
                self.start_failed(id, spec);
                return Err(error);
            }
        };
        let busy = spec.prompt.is_some();
        self.track(
            started.id.clone(),
            started.pid,
            LaunchSpec {
                bot_work: false,
                ..spec
            },
            Slot::Running { busy },
        );
        self.sync();
        Ok(started)
    }

    fn send(&mut self, session: &SessionId, text: &str) -> Result<SendOutcome, AgentError> {
        self.send_with_images(session, text, &[])
    }

    fn send_with_images(
        &mut self,
        session: &SessionId,
        text: &str,
        images: &[ImageInput],
    ) -> Result<SendOutcome, AgentError> {
        self.send_within(session, text, images, WRITE_LIMIT)
    }

    fn start_turn(
        &mut self,
        session: &SessionId,
        text: &str,
        attempt: &str,
    ) -> Result<(), AgentError> {
        self.sync();
        let tracked = self.sessions.get(session).filter(|t| t.is_codex());
        match tracked.map(|tracked| &tracked.slot) {
            Some(Slot::Running { .. }) => {}
            Some(_) => return Err(AgentError::NotReaped),
            None => return Err(AgentError::NotOwned(session.clone())),
        }
        self.inner.start_turn(session, text, attempt)?;
        let now = (self.clock)();
        if let Some(tracked) = self.sessions.get_mut(session) {
            tracked.has_input = true;
            tracked.unused = false;
            tracked.last_activity = now;
            tracked.slot = Slot::Running { busy: true };
        }
        self.sync();
        Ok(())
    }

    fn can_start_turn(&self, session: &SessionId) -> bool {
        let running = |tracked: &Tracked| matches!(tracked.slot, Slot::Running { .. });
        self.sessions.get(session).is_some_and(running) && self.inner.can_start_turn(session)
    }

    /// 順番待ちにしたときは、`turn_id` がなく `queued` になる。画像は発言と一緒にためる。
    fn send_within(
        &mut self,
        session: &SessionId,
        text: &str,
        images: &[ImageInput],
        limit: Duration,
    ) -> Result<SendOutcome, AgentError> {
        self.send_from(session, text, images, limit, Person::No)
    }

    /// 動いているプロセスには、渡しきれずに残っている発言も追い越して渡す。プロセスがなければ、ふつうに送る。
    fn send_now(
        &mut self,
        session: &SessionId,
        text: &str,
        images: &[ImageInput],
    ) -> Result<SendOutcome, AgentError> {
        self.send_now_from(session, text, images, Person::No)
    }

    fn send_by_person(
        &mut self,
        session: &SessionId,
        text: &str,
        now: bool,
    ) -> Result<SendOutcome, AgentError> {
        match now {
            true => self.send_now_from(session, text, &[], Person::Message),
            false => self.send_from(session, text, &[], WRITE_LIMIT, Person::Message),
        }
    }

    fn send_before_person(
        &mut self,
        session: &SessionId,
        text: &str,
    ) -> Result<SendOutcome, AgentError> {
        self.send_from(session, text, &[], WRITE_LIMIT, Person::Row)
    }

    fn note_person_waits(&mut self, session: &SessionId, waits: bool) {
        if let Some(tracked) = self.sessions.get_mut(session)
            && let Slot::Queued { person, .. } | Slot::Stopping { person, .. } = &mut tracked.slot
        {
            match person {
                Person::No if waits => *person = Person::Row,
                Person::Row if !waits => *person = Person::No,
                Person::No | Person::Row | Person::Message | Person::Start => {}
            }
        }
    }

    fn mark_bot_work(&mut self, session: &SessionId) -> Result<(), AgentError> {
        self.sync();
        match self.sessions.get_mut(session) {
            // 次に起こす実行はない。
            Some(Tracked {
                slot: Slot::Ending, ..
            }) => Err(AgentError::NotReaped),
            // プロセスがないので、次に起こす実行に先に付けておく。
            Some(tracked) if !matches!(tracked.slot, Slot::Running { .. }) => {
                tracked.spec.bot_work = true;
                Ok(())
            }
            _ => self.inner.mark_bot_work(session),
        }
    }

    fn codex_room(&mut self, spec: &LaunchSpec) -> Result<(), AgentError> {
        self.sync();
        match &spec.session_id {
            Some(id) if spec.route == ExecutorRoute::CodexAppServer => self.admit(id, spec),
            _ => Err(AgentError::Spawn("Codex のセッションの ID がない".into())),
        }
    }

    fn stop_if_idle(
        &mut self,
        session: &SessionId,
        min_idle_secs: u32,
    ) -> Result<bool, AgentError> {
        self.sync();
        let now = (self.clock)();
        let idle = self.sessions.get(session).is_some_and(|tracked| {
            matches!(tracked.slot, Slot::Running { busy: false })
                && tracked.last_activity.secs_until(now) >= i64::from(min_idle_secs)
        }) && !self.inner.write_unknown(session);
        if self.runs_codex(session) {
            // Codex は続きから起こせないので、終わらせてよいのは bot が始めたものだけ。
            let users = |tracked: &Tracked| tracked.spec.started_by == StartedBy::Manual;
            if idle && !self.sessions.get(session).is_some_and(users) {
                self.begin_end(session)?;
            }
            return Ok(false);
        }
        Ok(idle && self.stop(session))
    }

    fn set_start_permit(&mut self, permit: Arc<dyn StartPermit>) {
        self.permit = permit;
    }

    fn answer_permission(
        &mut self,
        session: &SessionId,
        request_id: &str,
        decision: PermissionDecision,
    ) -> Result<(), AgentError> {
        self.inner
            .answer_permission(session, request_id, decision)?;
        let now = (self.clock)();
        if let Some(tracked) = self.sessions.get_mut(session) {
            tracked.last_activity = now;
        }
        Ok(())
    }

    fn may_hold(&self, session: &SessionId, request_id: &str) -> bool {
        self.inner.may_hold(session, request_id)
    }

    fn approval_sender(
        &mut self,
        route: ExecutorRoute,
        session: &SessionId,
        generation: LaunchGeneration,
    ) -> Result<Box<dyn ApprovalSender>, ApprovalAnswerErrorKind> {
        self.approval_gate(route, session, generation)?;
        let sender = self.inner.approval_sender(route, session, generation)?;
        if let Some(tracked) = self.sessions.get_mut(session) {
            tracked.last_activity = (self.clock)();
        }
        Ok(sender)
    }

    fn generation(&self, session: &SessionId) -> Option<LaunchGeneration> {
        self.inner.generation(session)
    }

    fn approval_fingerprint(&self, session: &SessionId, request_id: &str) -> Option<String> {
        self.inner.approval_fingerprint(session, request_id)
    }

    /// 順番待ちでは、ためた発言を取り消す。止めたセッションには、止めるターンがない。
    ///
    /// bot が始めて一度も動いていない作業は、終わらせる。残すと、あとで指示のないまま起きて、だれも進めない（#1722）。
    fn interrupt(&mut self, session: &SessionId) -> Result<(), AgentError> {
        let never_ran = self.sessions.get(session).is_some_and(|tracked| {
            matches!(tracked.slot, Slot::Queued { .. })
                && !tracked.has_input
                && tracked.spec.role == SessionRole::Work
                && tracked.spec.started_by == StartedBy::Bot
        });
        if never_ran {
            return self.close(session);
        }
        match self
            .sessions
            .get_mut(session)
            .map(|tracked| &mut tracked.slot)
        {
            Some(Slot::Queued {
                messages, person, ..
            }) => {
                messages.clear();
                *person = Person::No;
                Ok(())
            }
            Some(Slot::Stopping {
                messages, person, ..
            }) => {
                messages.clear();
                *person = Person::No;
                if let Some(tracked) = self.sessions.get_mut(session) {
                    tracked.held.clear();
                }
                Ok(())
            }
            Some(Slot::Stopped | Slot::Ending) => Ok(()),
            Some(Slot::Running { .. }) | None => {
                if let Some(tracked) = self.sessions.get_mut(session) {
                    tracked.held.clear();
                }
                self.inner.interrupt(session)
            }
        }
    }

    /// Codex では、`Ok` は「終わりを頼んだ」。終わったことは、出来事（`Done`・`Failed`）で知らせる。
    fn close(&mut self, session: &SessionId) -> Result<(), AgentError> {
        self.sync();
        if self.runs_codex(session) {
            return self.begin_end(session);
        }
        match self.sessions.get(session).map(|tracked| &tracked.slot) {
            Some(Slot::Stopped | Slot::Queued { .. }) => {
                self.announce(session, SessionState::Done);
                self.sessions.remove(session);
                Ok(())
            }
            // 自分で落ちたものも、終わったら中の runtime が手放すように伝える。
            Some(Slot::Ending) => self.inner.begin_close(session),
            Some(Slot::Running { .. } | Slot::Stopping { .. }) | None => {
                self.give_up_waiting(session);
                if let Err(error) = self.inner.close(session) {
                    self.close_failed(session);
                    return Err(error);
                }
                self.sync();
                self.sessions.remove(session);
                Ok(())
            }
        }
    }

    fn close_all(&mut self, sessions: &[SessionId]) -> Vec<Result<(), AgentError>> {
        self.sync();
        // 中の runtime がプロセスを持つものだけを、まとめて頼む。
        let running: Vec<SessionId> = sessions
            .iter()
            .filter(|id| {
                !matches!(
                    self.sessions.get(*id).map(|tracked| &tracked.slot),
                    Some(Slot::Stopped | Slot::Queued { .. })
                )
            })
            .cloned()
            .collect();
        for id in &running {
            self.give_up_waiting(id);
        }
        let mut closed: HashMap<SessionId, Result<(), AgentError>> = running
            .iter()
            .cloned()
            .zip(self.inner.close_all(&running))
            .collect();
        for (id, _) in closed.iter().filter(|(_, result)| result.is_err()) {
            match self.sessions.get_mut(id) {
                // 消えていないので、終わったとは言わない。
                Some(tracked)
                    if tracked.is_codex() && !matches!(tracked.slot, Slot::Stopping { .. }) =>
                {
                    tracked.slot = Slot::Ending;
                }
                _ => self.close_failed(id),
            }
        }
        self.sync();
        sessions
            .iter()
            .map(|id| match closed.remove(id) {
                Some(result) => {
                    if result.is_ok() {
                        self.sessions.remove(id);
                    }
                    result
                }
                None => self.close(id),
            })
            .collect()
    }

    fn set_pausing(&mut self, session: &SessionId, pausing: bool) -> Result<(), AgentError> {
        match self.sessions.get(session).map(|tracked| &tracked.slot) {
            Some(Slot::Stopped | Slot::Queued { .. } | Slot::Stopping { .. } | Slot::Ending) => {
                Ok(())
            }
            Some(Slot::Running { .. }) | None => self.inner.set_pausing(session, pausing),
        }
    }

    fn skills(&self, session: &SessionId) -> Option<Vec<SessionSkill>> {
        self.inner.skills(session)
    }

    fn pause_view(&self, session: &SessionId) -> Option<PauseView> {
        self.inner.pause_view(session)
    }

    /// 枠を空けるために終わらせたプロセスの分も、中の runtime が持っている。
    fn take_stops(&mut self) -> Vec<PauseStop> {
        self.inner.take_stops()
    }

    fn left_nothing(&self, session: &SessionId) -> bool {
        self.inner.left_nothing(session)
    }

    fn unstarted_sessions(&self) -> Vec<SessionId> {
        self.sessions
            .iter()
            .filter(|(_, tracked)| match &tracked.slot {
                Slot::Queued { messages, .. } => !messages.is_empty(),
                Slot::Stopping { messages, .. } => !messages.is_empty() || !tracked.held.is_empty(),
                Slot::Running { .. } | Slot::Stopped => !tracked.held.is_empty(),
                Slot::Ending => false,
            })
            .map(|(id, _)| id.clone())
            .collect()
    }

    fn take_waiting(&mut self) -> Vec<WaitingMessages> {
        let mut taken = Vec::new();
        for id in self.queued().into_iter().chain(self.stopping()) {
            let Some(tracked) = self.sessions.get_mut(&id) else {
                continue;
            };
            let (Slot::Queued {
                messages, person, ..
            }
            | Slot::Stopping {
                messages, person, ..
            }) = &mut tracked.slot
            else {
                continue;
            };
            // 起こしたことのない会話は、`--resume` で続けられない。bot の最初の指示は、許可と一緒に持つ。
            if !tracked.has_input || matches!(needs_of(messages), Needs::Repos(_)) {
                continue;
            }
            *person = Person::No;
            let messages = std::mem::take(messages);
            if matches!(tracked.slot, Slot::Queued { .. }) {
                tracked.slot = Slot::Stopped;
            }
            // 起こし直す順番だけを待っていて、発言はないものもある。
            if !messages.is_empty() {
                taken.push(WaitingMessages {
                    session: id,
                    messages: messages
                        .into_iter()
                        .map(|message| (message.text, message.images))
                        .collect(),
                });
            }
        }
        taken
    }

    fn finish_closing(&mut self) {
        // 最後のターンの終わりなどを先に取り込む。
        self.sync();
        for id in self.stopping() {
            let Some(tracked) = self.sessions.get_mut(&id) else {
                continue;
            };
            if let Slot::Stopping { then, .. } = &mut tracked.slot
                && *then == After::Closed
            {
                *then = After::Forget;
                self.announce(&id, SessionState::Done);
            }
        }
    }

    /// 無操作のプロセスを止め、順番待ちを起こすのも、ここで行う。
    fn drain_events(&mut self) -> Vec<DeckEvent> {
        self.sync();
        self.stop_idle();
        self.run_held();
        self.run_queued();
        self.told.append(&mut self.signals);
        std::mem::take(&mut self.events)
    }

    fn drain_spans(&mut self) -> Vec<deck_api::TraceSpan> {
        self.inner.drain_spans()
    }

    fn drain_limits(&mut self) -> Vec<crate::LimitSeen> {
        self.inner.drain_limits()
    }

    fn drain_signals(&mut self) -> Vec<crate::ExecutorSignal> {
        std::mem::take(&mut self.told)
    }

    /// 動いているセッションと、順番を待っているセッション。
    fn live_sessions(&self) -> Vec<SessionId> {
        let mut live = self.inner.live_sessions();
        // 起動の失敗を知らせた会話は、プロセスが残っていても、続けられるものとして見せない。
        live.retain(|id| {
            let slot = self.sessions.get(id).map(|tracked| &tracked.slot);
            !matches!(slot, Some(Slot::Stopping { then, .. }) if *then == After::Forget)
        });
        live.extend(
            self.sessions
                .iter()
                .filter(|(_, tracked)| matches!(tracked.slot, Slot::Queued { .. }))
                .map(|(id, _)| id.clone()),
        );
        live
    }

    fn background_sessions(&self) -> Vec<SessionId> {
        self.inner.background_sessions()
    }

    /// 待機しているプロセスを、[`PoolLimits::idle_stop_secs`] を待たずに止める。待機になって
    /// [`PARK_GRACE_SECS`] 秒の間は止めない。
    fn park(&mut self, session: &SessionId) -> bool {
        self.sync();
        let now = (self.clock)();
        let stoppable = self.stoppable().any(|(id, tracked)| {
            id == session && tracked.idle_from().secs_until(now) >= PARK_GRACE_SECS
        });
        stoppable && self.stop(session)
    }

    fn unreaped(&self) -> Vec<SessionId> {
        self.inner.unreaped()
    }

    fn executor_name(&self) -> &'static str {
        self.inner.executor_name()
    }

    fn can_send_now(&self, session: &SessionId) -> bool {
        self.inner.can_send_now(session)
    }

    fn write_unknown(&self, session: &SessionId) -> bool {
        self.inner.write_unknown(session)
    }

    fn fence(&self) -> Fence {
        self.inner.fence()
    }

    /// 止めている途中のものも、消えたら同じように起こせるので入れる。
    fn parked_sessions(&self) -> Vec<SessionId> {
        let parked = |slot: &Slot| match slot {
            Slot::Stopped => true,
            Slot::Stopping { then, .. } => *then != After::Forget,
            Slot::Running { .. } | Slot::Queued { .. } | Slot::Ending => false,
        };
        self.sessions
            .iter()
            .filter(|(_, tracked)| parked(&tracked.slot))
            .map(|(id, _)| id.clone())
            .collect()
    }

    fn stop_leftover(&mut self) -> bool {
        self.limits
            .max_live_processes
            .is_some_and(|max| self.running() >= max as usize)
            && self.longest_idle().is_none()
            // 止めても起こせない（#773）か、先に待つ発言が枠を取るなら、止めない。送るもののない順番待ちは、
            // 自分では場所を空けないので、数えると続きの頼みがずっと待つ。
            && self.inner.fence() == Fence::Open
            && !self.message_waits()
            && self.stop_oldest_leftover()
    }

    fn can_run_now(&self, session: &SessionId) -> bool {
        let tracked = self.sessions.get(session);
        match tracked.map(|tracked| &tracked.slot) {
            Some(Slot::Running { .. }) => {
                !self.inner.write_unknown(session)
                    && tracked.is_some_and(|t| {
                        t.held.is_empty() && (!t.is_codex() || self.inner.can_start_turn(session))
                    })
                    && !self.gives_way(session)
            }
            Some(Slot::Queued { .. } | Slot::Stopping { .. } | Slot::Ending) => false,
            Some(Slot::Stopped) | None => {
                self.next_runnable().is_none()
                    && self.limits.max_live_processes.is_none_or(|max| {
                        self.running() < max as usize
                            || self.longest_idle().is_some_and(|id| self.settled(&id))
                    })
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use std::sync::mpsc::{Receiver, Sender, channel};
    use std::sync::{Arc, Mutex};
    use std::time::{Duration, Instant};

    use super::*;
    use crate::fake::{FakeCliLauncher, FakeCliWriter};
    use crate::{
        BotStopRequest, ClaudeRuntime, CliChild, CliLauncher, CliReader, StopOp, StopPort,
    };

    /// 起こした子が、手放すまで終わらず何も出さない起動役。
    #[derive(Clone, Default)]
    struct Quiet(Arc<(FakeCliLauncher, Mutex<Vec<Sender<()>>>)>);

    struct Silent(Receiver<()>);

    impl CliReader for Silent {
        fn read_line(&mut self) -> Result<Option<String>, AgentError> {
            let _ = self.0.recv();
            Ok(None)
        }
    }

    impl CliLauncher for Quiet {
        type Writer = FakeCliWriter;
        type Reader = Silent;

        fn executor(&self) -> &dyn Executor {
            &ClaudeCodeExecutor
        }

        fn launch(&self, spec: &LaunchSpec) -> Result<CliChild<FakeCliWriter, Silent>, AgentError> {
            let (launcher, open) = &*self.0;
            launcher.scripts.lock().unwrap().push_back(Vec::new());
            let child = launcher.launch(spec)?;
            let (sender, receiver) = channel();
            open.lock().unwrap().push(sender);
            Ok(CliChild {
                pid: child.pid,
                stdin: child.stdin,
                stdout: Silent(receiver),
            })
        }
    }

    impl Quiet {
        /// 起こした子ごとの、受け取った発言。
        fn said(&self) -> Vec<Vec<String>> {
            let written = self.0.0.written.lock().unwrap();
            let lines = |w: &Arc<Mutex<Vec<String>>>| {
                w.lock()
                    .unwrap()
                    .iter()
                    .filter_map(|line| {
                        let line: serde_json::Value = serde_json::from_str(line).unwrap();
                        line["message"]["content"].as_str().map(str::to_owned)
                    })
                    .collect()
            };
            written.iter().map(lines).collect()
        }
    }

    fn chat(prompt: &str) -> LaunchSpec {
        let mut spec = LaunchSpec::chat("/work");
        spec.prompt = Some(prompt.into());
        spec
    }

    fn states(pool: &ProcessPool<ClaudeRuntime<Quiet>>, id: &SessionId) -> SessionState {
        pool.sessions[id].record.state
    }

    /// 監督者を登録してから子を起こすまでの間に停止が届いても（フェンスが閉じる、停止の要求が先に取り消す、の
    /// どちらでも）、待たせていた発言は失われず、元の順番のまま待つ。再開したあとに、元の順で1回だけ届く。
    #[test]
    fn a_stop_between_the_registration_and_the_child_keeps_the_queued_messages_in_order() {
        type Stop = fn(&StopPort);
        let fence: Stop = |port| port.set_fence(Fence::Paused);
        let cancel: Stop = |port| {
            let (registered, _, digest) = port
                .registered()
                .into_iter()
                .max_by_key(|(r, _, _)| r.execution_id == "b")
                .unwrap();
            assert_eq!(registered.execution_id, "b");
            port.request(
                BotStopRequest {
                    request_id: "r1".into(),
                    stop_generation: 1,
                    execution_id: registered.execution_id,
                    execution_generation: registered.execution_generation,
                    service_boot: registered.service_boot,
                    scope_digest: digest,
                    op: StopOp::Terminate,
                },
                Instant::now() + Duration::from_secs(10),
            )
            .unwrap();
        };
        for stop in [fence, cancel] {
            let launcher = Quiet::default();
            let port = StopPort::new(1);
            let runtime = ClaudeRuntime::new(launcher.clone(), HostId("host".into()))
                .with_stop_port(port.clone())
                .with_close_grace(Duration::from_millis(10));
            let limits = PoolLimits {
                max_live_processes: Some(1),
                idle_stop_secs: None,
            };
            let mut pool = ProcessPool::new(runtime, limits, HostId("host".into()));
            let first = pool.start(chat("a1")).unwrap().id;
            let mut second = chat("b1");
            second.session_id = Some(SessionId("b".into()));
            let second = pool.start(second).unwrap().id;
            let third = pool.start(chat("c1")).unwrap().id;
            pool.send(&second, "b2").unwrap();
            assert_eq!(launcher.said(), [["a1"]]);

            // 枠が空いて、順番の先頭を起こす途中で停止が届く。
            let hit = Arc::new(Mutex::new(0));
            pool.inner.before_gate = Some({
                let (port, hit) = (port.clone(), Arc::clone(&hit));
                Arc::new(move || {
                    *hit.lock().unwrap() += 1;
                    stop(&port);
                })
            });
            pool.close(&first).unwrap();
            let events = pool.drain_events();
            assert_eq!(*hit.lock().unwrap(), 1, "同じ回で何度も試した");
            assert_eq!(launcher.said().len(), 1, "子を起こした");
            for id in [&second, &third] {
                assert_eq!(states(&pool, id), SessionState::Queued);
            }
            assert_eq!(pool.queued(), [second.clone(), third.clone()]);
            assert!(
                !events.iter().any(|event| matches!(
                    event,
                    DeckEvent::SessionUpdated(s) if s.state == SessionState::Failed
                )),
                "{events:?}"
            );

            // 再開したあとの回で、元の順に1回だけ届く。
            pool.inner.before_gate = None;
            port.set_fence(Fence::Open);
            pool.drain_events();
            pool.drain_events();
            assert_eq!(launcher.said(), [vec!["a1"], vec!["b1", "b2"]]);
            pool.close(&second).unwrap();
            pool.drain_events();
            assert_eq!(launcher.said(), [vec!["a1"], vec!["b1", "b2"], vec!["c1"]]);
        }
    }

    /// 名前が一覧にあるリポジトリの bot の実行を断る許可。取った回数を数える。
    #[derive(Default)]
    struct Deny {
        held: Mutex<Vec<String>>,
        asked: Mutex<usize>,
        /// 全体の保護。リポジトリに属さない bot の実行も断る。
        all: Mutex<bool>,
        stopped: Mutex<bool>,
    }

    impl StartPermit for Deny {
        fn allowed(&self, repos: &[RepoRef]) -> bool {
            let held = self.held.lock().unwrap();
            !*self.all.lock().unwrap() && !repos.iter().any(|repo| held.contains(&repo.name))
        }
        fn acquire<'a>(&'a self, repos: &[RepoRef]) -> Option<crate::Permit<'a>> {
            *self.asked.lock().unwrap() += 1;
            self.allowed(repos).then(|| Box::new(()) as _)
        }
        fn acquire_open(&self) -> Option<crate::Permit<'_>> {
            (!*self.stopped.lock().unwrap()).then(|| Box::new(()) as _)
        }
        fn user_may_run(&self, _: &SessionId) -> bool {
            true
        }
    }

    fn about(repo: &str, prompt: &str) -> LaunchSpec {
        let mut spec = chat(prompt);
        spec.started_by = StartedBy::Bot;
        spec.bot_repos = vec![RepoRef {
            owner: "o".into(),
            name: repo.into(),
        }];
        spec
    }

    fn one_slot(launcher: &Quiet, max: u32) -> (ProcessPool<ClaudeRuntime<Quiet>>, Arc<Deny>) {
        let runtime = ClaudeRuntime::new(launcher.clone(), HostId("host".into()))
            .with_close_grace(Duration::from_millis(10));
        let limits = PoolLimits {
            max_live_processes: Some(max),
            idle_stop_secs: None,
        };
        let mut pool = ProcessPool::new(runtime, limits, HostId("host".into()));
        let deny = Arc::new(Deny::default());
        pool.set_start_permit(deny.clone());
        (pool, deny)
    }

    /// 保護中のリポジトリの bot の実行は、順番が先でも起こさず、枠も空けない。後ろの実行と、新しい実行を妨げない。
    /// 保護が解けたら、最初の発言が1回だけ届く。
    #[test]
    fn a_queued_bot_run_of_a_held_repository_neither_starts_nor_blocks_the_others() {
        let launcher = Quiet::default();
        let (mut pool, deny) = one_slot(&launcher, 1);
        let first = pool.start(chat("first")).unwrap().id;
        let held = pool.start(about("a", "held")).unwrap().id;
        let next = pool.start(about("b", "next")).unwrap().id;
        deny.held.lock().unwrap().push("a".into());
        pool.close(&first).unwrap();
        pool.drain_events();
        assert_eq!(launcher.said(), [["first"], ["next"]]);
        assert_eq!(states(&pool, &held), SessionState::Queued);

        // 枠が空いていて、待っているのが保護中の実行だけなら、新しい実行は後ろに並ばない。
        pool.close(&next).unwrap();
        pool.drain_events();
        assert_eq!(states(&pool, &held), SessionState::Queued);
        assert!(!pool.can_run_now(&held));
        assert!(pool.can_run_now(&SessionId("new".into())));
        let mut by_user = chat("user");
        by_user.started_by = StartedBy::Manual;
        let by_user = pool.start(by_user).unwrap().id;
        assert_eq!(launcher.said().len(), 3);

        deny.held.lock().unwrap().clear();
        pool.close(&by_user).unwrap();
        pool.drain_events();
        pool.drain_events();
        assert_eq!(launcher.said()[3], ["held"]);
        assert_eq!(launcher.said().len(), 4);
    }

    /// 起こせない間は、枠を待った長さに数えない（#1722）。
    #[test]
    fn the_time_a_run_is_held_does_not_count_as_waiting_for_a_slot() {
        let (mut pool, deny) = one_slot(&Quiet::default(), 1);
        let clock = Arc::new(std::sync::atomic::AtomicI64::new(1_000));
        let read = clock.clone();
        pool = pool.with_clock(move || {
            Timestamp::from_unix_secs(read.load(std::sync::atomic::Ordering::SeqCst)).unwrap()
        });
        pool.start(chat("first")).unwrap();
        let held = pool.start(about("a", "held")).unwrap().id;
        let next = pool.start(about("b", "next")).unwrap().id;
        let mut later = |hold: bool| {
            *deny.held.lock().unwrap() = hold.then(|| "a".to_string()).into_iter().collect();
            clock.fetch_add(100, std::sync::atomic::Ordering::SeqCst);
            pool.drain_events();
            [&held, &next].map(|id| match &pool.sessions[id].slot {
                Slot::Queued { since, .. } => since.unix_secs(),
                _ => panic!("順番待ちでない"),
            })
        };
        assert_eq!(later(false), [1_000, 1_000]);
        assert_eq!(later(true), [1_200, 1_000]);
        assert_eq!(later(true), [1_300, 1_000]);
        assert_eq!(later(false), [1_300, 1_000]);
    }

    /// bot が始めて一度も動いていない作業は、中断すると終わる。利用者が始めたものと、前の会話を起こし直すものは、
    /// ためた発言だけを取り消して順番に残す（#1722）。
    #[test]
    fn an_interrupt_ends_only_a_bot_run_that_never_ran() {
        let (mut pool, _) = one_slot(&Quiet::default(), 1);
        pool.start(chat("first")).unwrap();
        let mut work = about("a", "bot");
        work.role = SessionRole::Work;
        let mut again = work.clone();
        let bot = pool.start(work.clone()).unwrap().id;
        let mut by_user = work;
        by_user.started_by = StartedBy::Manual;
        let by_user = pool.start(by_user).unwrap().id;
        again.start = StartFrom::Resume(SessionId("old".into()));
        let again = pool.start(again).unwrap().id;
        pool.drain_events();
        for id in [&bot, &by_user, &again] {
            pool.interrupt(id).unwrap();
        }
        let ended: Vec<SessionId> = pool
            .drain_events()
            .into_iter()
            .filter_map(|event| match event {
                DeckEvent::SessionUpdated(s) if s.state == SessionState::Done => Some(s.id),
                _ => None,
            })
            .collect();
        assert_eq!(ended, [bot]);
        assert_eq!(pool.queued(), [by_user, again]);
    }

    /// 枠が一杯で待った、利用者から統括 dot への発言は、全体の保護では待たせない（枠が空いていればすぐ渡るのと
    /// 同じ）。止まっている間は渡さない。bot の発言は、保護が解けるまで待つ。
    #[test]
    fn what_the_user_says_to_the_dot_waits_for_a_slot_but_not_for_a_protection() {
        let launcher = Quiet::default();
        let (mut pool, deny) = one_slot(&launcher, 1);
        let first = pool.start(chat("first")).unwrap().id;
        let mut dot = LaunchSpec::coordinator("/tmp");
        dot.started_by = StartedBy::Bot;
        let dot = pool.start(dot).unwrap().id;
        assert!(pool.send(&dot, "相談").unwrap().queued);
        let mut bot = chat("bot");
        bot.started_by = StartedBy::Bot;
        pool.start(bot).unwrap();
        *deny.all.lock().unwrap() = true;
        *deny.stopped.lock().unwrap() = true;
        pool.close(&first).unwrap();
        pool.drain_events();
        assert_eq!(launcher.said(), [["first"]], "止まっている間に渡した");
        *deny.stopped.lock().unwrap() = false;
        pool.drain_events();
        assert_eq!(launcher.said(), [["first"], ["相談"]]);
        pool.close(&dot).unwrap();
        pool.drain_events();
        assert_eq!(launcher.said().len(), 2, "保護中に bot の発言を渡した");
        *deny.all.lock().unwrap() = false;
        pool.drain_events();
        assert_eq!(launcher.said()[2], ["bot"]);
    }

    /// 順番を待っていた発言が届いたか分からなければ、全体の流れの1行で知らせ、渡し直さない。後ろは残す。
    #[test]
    fn an_unconfirmed_queued_message_is_told_and_not_resent() {
        let launcher = Quiet::default();
        let (mut pool, _) = one_slot(&launcher, 1);
        let id = pool.start(chat("first")).unwrap().id;
        pool.drain_events();
        let waiting = ["second", "third"].map(|text| Pending {
            text: text.into(),
            images: vec![],
            needs: Needs::Nothing,
        });
        pool.hold(&id, waiting.into_iter());
        // 子が標準入力を読まない間、書き込みは戻らない。
        let stdin = launcher.0.0.written.lock().unwrap()[0].clone();
        let stuck = stdin.lock().unwrap();
        pool.run_held();
        let told: Vec<_> = pool
            .drain_events()
            .into_iter()
            .filter_map(|event| match event {
                DeckEvent::TimelineAppended(entry) => Some(entry),
                _ => None,
            })
            .collect();
        assert_eq!(told.len(), 1, "{told:?}");
        assert_eq!(told[0].session.as_ref(), Some(&id));
        assert!(told[0].summary.contains("届いたか分からない"));
        drop(stuck);
        pool.run_held();
        assert!(pool.write_unknown(&id));
        assert_eq!(pool.sessions[&id].held.len(), 1);
        assert!(pool.drain_events().is_empty());
        drop(stdin);
        // 古い出来事で待機に見えても、停止中の「待機なら終える」の対象にしない。
        if let Some(tracked) = pool.sessions.get_mut(&id) {
            tracked.slot = Slot::Running { busy: false };
        }
        assert_eq!(pool.stop_if_idle(&id, 0), Ok(false));
        assert_eq!(pool.inner.live_sessions(), [id]);
    }

    /// 保護で起こせない bot の発言だけが待っている間は、続きの頼みのための場所空けを妨げない。
    #[test]
    fn a_message_that_may_not_run_does_not_count_as_waiting() {
        let launcher = Quiet::default();
        let (mut pool, deny) = one_slot(&launcher, 1);
        pool.start(chat("first")).unwrap();
        pool.start(about("a", "held")).unwrap();
        assert!(pool.message_waits());
        deny.held.lock().unwrap().push("a".into());
        assert!(!pool.message_waits());
    }

    /// 許可の取れない実行のために、待機中のプロセスを止めない。
    #[test]
    fn an_idle_process_is_not_stopped_for_a_run_that_may_not_start() {
        let launcher = Quiet::default();
        let (pool, deny) = one_slot(&launcher, 1);
        let time = Arc::new(std::sync::atomic::AtomicI64::new(1_796_117_400));
        let clock = Arc::clone(&time);
        let mut pool = pool.with_clock(move || {
            Timestamp::from_unix_secs(clock.load(std::sync::atomic::Ordering::SeqCst)).unwrap()
        });
        let first = pool.start(chat("first")).unwrap().id;
        let held = pool.start(about("a", "held")).unwrap().id;
        time.fetch_add(IDLE_SETTLE_SECS, std::sync::atomic::Ordering::SeqCst);
        deny.held.lock().unwrap().push("a".into());
        if let Some(tracked) = pool.sessions.get_mut(&first) {
            tracked.slot = Slot::Running { busy: false };
        }
        pool.run_queued();
        assert_eq!(pool.inner.live_sessions(), std::slice::from_ref(&first));
        assert_eq!(states(&pool, &held), SessionState::Queued);
        assert_eq!(*deny.asked.lock().unwrap(), 1);
        deny.held.lock().unwrap().clear();
        pool.run_queued();
        assert_eq!(launcher.said()[1], ["held"]);
    }

    /// bot の仕事の印は、動いている実行にも、止まっていて次に起きる実行にも、起動元と別に付く。利用者の発言で
    /// 起きた世代には付かない。
    #[test]
    fn bot_work_is_recorded_on_the_generation_that_receives_it() {
        let launcher = Quiet::default();
        let port = StopPort::new(1);
        let runtime = ClaudeRuntime::new(launcher.clone(), HostId("host".into()))
            .with_stop_port(port.clone())
            .with_close_grace(Duration::from_millis(10));
        let limits = PoolLimits {
            max_live_processes: None,
            idle_stop_secs: None,
        };
        let mut pool = ProcessPool::new(runtime, limits, HostId("host".into()));
        let mut by_hand = chat("first");
        by_hand.started_by = StartedBy::Manual;
        let id = pool.start(by_hand).unwrap().id;
        let marks = |port: &StopPort| -> Vec<(StartedBy, bool)> {
            port.unproven()
                .iter()
                .map(|e| (e.started_by, e.bot_work))
                .collect()
        };
        assert_eq!(marks(&port), [(StartedBy::Manual, false)]);
        pool.mark_bot_work(&id).unwrap();
        assert_eq!(marks(&port), [(StartedBy::Manual, true)]);

        // 止めて、利用者の発言で起きた世代には付かない。
        pool.stop(&id);
        let live = |port: &StopPort| marks(port).pop().unwrap();
        let ended = marks(&port).len();
        pool.send(&id, "by hand").unwrap();
        assert_eq!(marks(&port).len(), ended + 1);
        assert_eq!(port.registered().len(), 1);
        assert!(marks(&port).contains(&(StartedBy::Manual, false)));
        // 止まっている間に bot が送ると、起きた世代に付いている。
        pool.stop(&id);
        pool.mark_bot_work(&id).unwrap();
        pool.send(&id, "by bot").unwrap();
        assert!(live(&port).1 || marks(&port).iter().filter(|(_, bot)| *bot).count() == 2);
    }

    /// 届いたか分からない書き込みが残る実行は、枠を空けるためのどの道でも止めない。
    #[test]
    fn a_run_with_an_unknown_write_is_never_stopped_for_room() {
        let launcher = Quiet::default();
        let (mut pool, _) = one_slot(&launcher, 1);
        let time = Arc::new(std::sync::atomic::AtomicI64::new(1_796_117_400));
        let clock = Arc::clone(&time);
        pool = pool.with_clock(move || {
            Timestamp::from_unix_secs(clock.load(std::sync::atomic::Ordering::SeqCst)).unwrap()
        });
        pool.limits.idle_stop_secs = Some(60);
        let id = pool.start(chat("first")).unwrap().id;
        pool.drain_events();
        let message = Pending {
            text: "second".into(),
            images: vec![],
            needs: Needs::Nothing,
        };
        pool.hold(&id, std::iter::once(message));
        let stdin = launcher.0.0.written.lock().unwrap()[0].clone();
        let stuck = stdin.lock().unwrap();
        pool.run_held();
        assert!(pool.write_unknown(&id));
        if let Some(tracked) = pool.sessions.get_mut(&id) {
            tracked.slot = Slot::Running { busy: false };
        }
        let waiting = pool.start(chat("other")).unwrap().id;
        // 無操作、merge 後、件数の上限、置き忘れ。
        time.fetch_add(LEFTOVER_SECS * 2, std::sync::atomic::Ordering::SeqCst);
        pool.drain_events();
        assert!(!pool.park(&id));
        assert!(!pool.stop_leftover_for(&waiting));
        assert_eq!(pool.inner.live_sessions(), [id]);
        assert_eq!(states(&pool, &waiting), SessionState::Queued);
        drop(stuck);
    }

    /// 保護で渡せずに残っている発言がある実行は、無操作でも止めず、解ければ渡す。
    #[test]
    fn a_held_message_is_delivered_after_a_long_idle() {
        let launcher = Quiet::default();
        let (mut pool, deny) = one_slot(&launcher, 4);
        pool.limits.idle_stop_secs = Some(1);
        let time = Arc::new(std::sync::atomic::AtomicI64::new(1_796_117_400));
        let clock = Arc::clone(&time);
        pool = pool.with_clock(move || {
            Timestamp::from_unix_secs(clock.load(std::sync::atomic::Ordering::SeqCst)).unwrap()
        });
        let id = pool.start(chat("first")).unwrap().id;
        let message = Pending {
            text: "held".into(),
            images: vec![],
            needs: Needs::Repos(vec![]),
        };
        pool.hold(&id, std::iter::once(message));
        *deny.all.lock().unwrap() = true;
        pool.drain_events();
        if let Some(tracked) = pool.sessions.get_mut(&id) {
            tracked.slot = Slot::Running { busy: false };
        }
        time.fetch_add(60, std::sync::atomic::Ordering::SeqCst);
        pool.drain_events();
        *deny.all.lock().unwrap() = false;
        pool.drain_events();
        let said: Vec<String> = launcher.said().into_iter().flatten().collect();
        assert_eq!(said, ["first", "held"]);
    }

    /// 「今すぐ」の発言は、渡しきれずに残っている発言を追い越し、残りは消えない。プロセスがなければ、ふつうに起こす。
    #[test]
    fn a_message_sent_at_once_overtakes_what_the_pool_holds() {
        let launcher = Quiet::default();
        let (mut pool, deny) = one_slot(&launcher, 4);
        let id = pool.start(chat("first")).unwrap().id;
        let message = Pending {
            text: "held".into(),
            images: vec![],
            needs: Needs::Repos(vec![]),
        };
        pool.hold(&id, std::iter::once(message));
        *deny.all.lock().unwrap() = true;
        pool.send_now(&id, "now", &[]).unwrap();
        assert_eq!(launcher.said(), [["first", "now"]]);
        assert!(matches!(
            pool.sessions[&id].slot,
            Slot::Running { busy: true }
        ));
        *deny.all.lock().unwrap() = false;
        pool.drain_events();
        assert_eq!(launcher.said(), [["first", "now", "held"]]);

        if let Some(tracked) = pool.sessions.get_mut(&id) {
            tracked.slot = Slot::Running { busy: false };
        }
        pool.stop(&id);
        pool.send_now(&id, "again", &[]).unwrap();
        assert_eq!(launcher.said()[1], ["again"]);
    }
}
