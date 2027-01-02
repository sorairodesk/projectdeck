//! 始めるのを待っている作業に、今の決まりを当て直す（#236）。
//!
//! 作業を始める頼みは、待ちに入る前に承認を通っている。待つ間に「使っていいよ」が切れたり、企画の設定が「手動」に
//! 変わったりしたら、前の許しでは始めない。待たせたまま止めて、**1回だけ聞く**。
//!
//! - 始めてよい（[`Permit::By`]）のは、利用者が決めた待ち（画面で付けた自動の開始、1件ずつ許可した頼み）、企画の設定、
//!   「使っていいよ」、おやすみモードの夜のどれか。だれが通したかの記録がない待ち（前の版のもの、ラベルから付いた
//!   リファクタ）も同じに見る。採用していない作業は、利用者が許可したもののほかは、聞かずに待つ。
//! - 利用枠が切れて止まった作業の続き（`limit_move.rs`）は、新しく始めるものではないので当て直さない。bot が頼み直した
//!   ものは、ふつうの頼みとして見る。
//! - 聞くのは [`START_WAIT_PREFIX`] の判断待ち。前の Track や区画が空く前でも出す。同じ待ちの1件かは、ID の頭（Track・
//!   Issue・指示の指紋まで）で決める。「始めてよい」は許可の印を付けるだけで、始めるのは番が来た見回り。
//! - 許しが戻るか、待ちがなくなったら、Deck が閉じる。夜の間だけの許しでは閉じない（朝にまた聞くことになる）。
//!
//! 呼ぶのは見回り（`start_round.rs`）で、`runtime` を持って呼ぶ。

use std::collections::{BTreeMap, HashSet};

use deck_agent::AgentRuntime;
use deck_api::*;
use deck_store::{StoreError, StoredState};
use sha2::{Digest, Sha256};

use super::attention_stale::unneeded;
use super::dot_workers::WORKER_NOTICE;
use super::dot_writes::{Gate, adopted_work};
use super::quoted::quoted;
use super::start_queue::{one_line, started_meanwhile};
use super::start_round::waits_auto;
use super::start_waits::MarkedBy;
use super::{Service, charter, invalid, lock, track_order};

/// 待っていた作業を始めてよいかを聞く判断待ちの ID の頭。ID は `start-wait:<Track>:<Issue と指示の指紋>:<開いた時刻>`。
pub(crate) const START_WAIT_PREFIX: &str = "start-wait:";

const START_OPTION: &str = "始めてよい";
const DROP_OPTION: &str = "待ちをやめる";

/// 判断待ちに添える、指示の文字数の上限。
const PROMPT_CHARS: usize = 600;

pub(crate) fn is_start_wait_ask(id: &AttentionId) -> bool {
    id.0.starts_with(START_WAIT_PREFIX)
}

/// ID から、待っている作業の Track。
pub(super) fn track_of_ask(id: &AttentionId) -> Option<TrackId> {
    let rest = id.0.strip_prefix(START_WAIT_PREFIX)?;
    let mut parts = rest.rsplitn(3, ':').skip(2);
    parts.next().map(|track| TrackId(track.to_owned()))
}

/// 答えは2つのどちらか。閉じるだけでは、次の見回りでまた聞くことになる。
pub(super) fn check_start_wait_answer(
    item: &AttentionItem,
    answer: &AttentionAnswer,
) -> Result<(), ApiError> {
    match answer {
        AttentionAnswer::Text(_) | AttentionAnswer::Dismiss(_) if is_start_wait_ask(&item.id) => {
            Err(invalid(format!(
                "「{START_OPTION}」か「{DROP_OPTION}」から選ぶ"
            )))
        }
        _ => Ok(()),
    }
}

/// 待っている作業を、今始めてよいか。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Permit {
    By(ActBasis),
    /// 採用していない。聞かずに、採用されるのを待つ。
    NotAdopted,
    /// 許すものがない。利用者に聞く。
    Ask,
}

/// どこで待っているか。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Place {
    /// 前の Track か区画を待つ、自動の開始。
    Auto,
    /// 順番待ち（`start_queue.rs`）。
    Queue,
}

/// 待っている作業1件。
#[derive(Debug, Clone)]
pub(super) struct Held {
    pub(super) track: TrackId,
    title: String,
    pub(super) project: ProjectId,
    pub(super) work: WorkRef,
    prompt: Option<String>,
    pub(super) place: Place,
    pub(super) permit: Permit,
    /// 枠切れで止まった会話の続きも兼ねる。
    continues: bool,
}

impl Held {
    /// 判断待ちの ID の、開いた時刻の前まで。
    fn head(&self) -> String {
        ask_head(&self.track, &self.work, self.prompt.as_deref())
    }
}

fn ask_head(track: &TrackId, work: &WorkRef, prompt: Option<&str>) -> String {
    let repo = format!("{}/{}", work.repo.owner, work.repo.name).to_lowercase();
    let prompt = prompt.unwrap_or_default().trim();
    let digest = Sha256::digest(format!("{repo}#{}\n{prompt}", work.issue.0).as_bytes());
    let mark: String = digest[..8].iter().map(|b| format!("{b:02x}")).collect();
    format!("{START_WAIT_PREFIX}{}:{mark}:", track.0)
}

fn ask_item(held: &Held, now: Timestamp) -> AttentionItem {
    let prompt = held.prompt.as_deref().map(str::trim).unwrap_or_default();
    let mut shown: String = prompt.chars().take(PROMPT_CHARS).collect();
    if shown.len() < prompt.len() {
        shown.push('…');
    }
    let also = match held.continues {
        true => "「待ちをやめる」を選ぶと、利用枠が切れて止まった前の会話の続きも止まります。",
        false => "",
    };
    AttentionItem {
        id: AttentionId(format!("{}{:x}", held.head(), now.unix_secs())),
        kind: AttentionKind::Decision,
        status: AttentionStatus::Open,
        ask: format!(
            "待っていた Track「{}」の作業を、順番が来たら始めてよいですか。頼まれたときの許しが切れたか、企画の設定が「手動」なので、止めています。{also}",
            held.title
        ),
        options: vec![START_OPTION.into(), DROP_OPTION.into()],
        multi_select: false,
        recommended: None,
        work: Some(held.work.clone()),
        session: None,
        permission: None,
        answer: None,
        created_at: now,
        resolved_at: None,
        deadline: None,
        on_timeout: TimeoutDefault::Hold,
        premise: (!shown.is_empty()).then(|| format!("待っている指示: {shown}")),
        replaces: None,
        resolution: None,
        risk: Some(DotWriteKind::StartSession.risk()),
        high_impact: None,
        touches_main: None,
        by_policy: None,
        reversal: Some(ReversalPlan {
            reversibility: Reversibility::Instant,
            how: Some("始まった作業のセッションを止め、できた PR があれば閉じる".into()),
            until: None,
        }),
        display: None,
        suggestion: None,
    }
}

impl Service {
    /// `project` の `work` を待っている頼みを、今始めてよいか。`user` は、利用者が決めた待ちの印。
    pub(super) fn permit_start(
        &self,
        state: &StoredState,
        project: &ProjectId,
        work: &WorkRef,
        user: Option<MarkedBy>,
    ) -> Permit {
        if user == Some(MarkedBy::UserApproved) {
            return Permit::By(ActBasis::UserApproved);
        }
        if !adopted_work(state, work) {
            return Permit::NotAdopted;
        }
        if user == Some(MarkedBy::UserSet) {
            return Permit::By(ActBasis::UserSet);
        }
        let gate = Gate::Kind(DotWriteKind::StartSession);
        let projects = Some(std::slice::from_ref(project));
        let go_ahead = || self.devices.go_ahead();
        // おやすみモードが夜に代わって許すのは、採用した作業（`charter.rs` の `limit`）。
        match charter::unasked(gate, projects, state, go_ahead) {
            Some(basis) => Permit::By(basis),
            None if self.is_overnight() => Permit::By(ActBasis::Overnight),
            None => Permit::Ask,
        }
    }

    /// `track` の自動の開始が始める作業と、今始めてよいか。Issue がないか、まだ取り込んでいなければ `None`。
    pub(super) fn held_auto(&self, state: &StoredState, track: &Track) -> Option<Held> {
        let auto = track.auto_start.as_ref()?;
        let prompt = auto.prompt.clone();
        let (work, user) = {
            let waits = lock(&self.start_waits);
            let work = waits
                .own_work(track)
                .cloned()
                .or_else(|| track_order::work_of(track, state))?;
            let user = waits.marked(&track.id, &work, prompt.as_deref());
            (work, user)
        };
        Some(Held {
            track: track.id.clone(),
            title: track.title.clone(),
            project: track.project.clone(),
            permit: self.permit_start(state, &track.project, &work, user),
            work,
            prompt,
            place: Place::Auto,
            continues: false,
        })
    }

    /// 順番を待っている `track` の頼みと、今始めてよいか。待っていないか、枠切れで止まった作業の続きなら `None`。
    pub(super) fn held_queued(&self, state: &StoredState, track: &Track) -> Option<Held> {
        let (work, prompt, by_user) = lock(&self.start_queue).asked(&track.id)?;
        let user = by_user.then_some(MarkedBy::UserApproved);
        let continues = lock(&self.start_queue).continues(&track.id);
        Some(Held {
            track: track.id.clone(),
            title: track.title.clone(),
            project: track.project.clone(),
            permit: self.permit_start(state, &track.project, &work, user),
            work,
            prompt: Some(prompt),
            place: Place::Queue,
            continues,
        })
    }

    /// まだ始めていない待ちの全部。始められない企画（使っていないものと、手元の clone がないもの）の自動の開始は、
    /// 待っていないので除く。頼まれて順番を待つものは、clone がなくても残す（除くと、許しが切れたあと、だれにも聞かずに止まる）。
    pub(super) fn held_starts(&self, state: &StoredState) -> Vec<Held> {
        let unstartable = self.unstartable_projects(state);
        let tracks = state.tracks.iter().filter(|t| t.archived_at.is_none());
        tracks
            .flat_map(|track| {
                let waits = waits_auto(track) && !unstartable.contains(&track.project);
                let auto = waits.then(|| self.held_auto(state, track));
                [auto.flatten(), self.held_queued(state, track)]
            })
            .flatten()
            .collect()
    }

    /// `track` を始める直前の確かめ。始めないなら、待つわけ。
    pub(super) fn hold_unpermitted(&self, held: &Held) -> Option<StartWait> {
        match held.permit {
            Permit::By(_) => None,
            Permit::NotAdopted => Some(StartWait::NotAdopted),
            Permit::Ask if self.track_stopped(&held.track) => Some(StartWait::Failures),
            Permit::Ask => Some(StartWait::Approval),
        }
    }

    /// 聞かずに受けた `held` を始める決まりを、今のものにする（記録の根拠になる）。
    pub(super) fn rebase_held(&self, held: &Held) {
        let Permit::By(basis) = held.permit else {
            return;
        };
        match held.place {
            Place::Auto => lock(&self.start_waits).rebase_unasked(&held.track, basis),
            Place::Queue => lock(&self.start_queue).rebase_unasked(&held.track, basis),
        }
    }

    /// 待っている作業の一覧（`GET /v2/delegation`）。
    pub(super) fn shown_waits(
        &self,
        state: &StoredState,
        only: Option<&ProjectId>,
    ) -> Vec<WaitingStart> {
        let mut held = self.held_starts(state);
        held.retain(|held| only.is_none_or(|only| only == &held.project));
        let waits = lock(&self.start_waits);
        let ask = |held: &Held| {
            let head = held.head();
            let mut open = state.open_attention.iter();
            open.find(|item| item.id.0.starts_with(&head))
        };
        let of = |held: Held| {
            let wait = waits.wait(&held.track);
            WaitingStart {
                ask: ask(&held).map(|item| item.id.clone()),
                title: one_line(&held.title),
                issue: format!(
                    "{}/{}#{}",
                    held.work.repo.owner, held.work.repo.name, held.work.issue.0
                ),
                since: wait.map(|wait| wait.since),
                reason: wait.map(|wait| wait.reason),
                basis: match held.permit {
                    Permit::By(basis) => Some(basis),
                    Permit::NotAdopted | Permit::Ask => None,
                },
                unpermitted: held.permit == Permit::Ask,
                track: held.track,
                project: held.project,
            }
        };
        held.into_iter().map(of).collect()
    }

    /// 待っている作業に今の決まりを当て直し、許しのないものを聞き、要らなくなった問いを閉じる。許しのない自動の開始を
    /// 待つ Track を返す（順番待ちは `try_waiting` が見る）。
    pub(super) fn settle_start_asks(
        &self,
        state: &StoredState,
    ) -> Result<HashSet<TrackId>, StoreError> {
        let mut unpermitted = HashSet::new();
        // 聞くものと、開いていれば残すもの。
        let mut asks: BTreeMap<String, Option<Held>> = BTreeMap::new();
        for held in self.held_starts(state) {
            match held.permit {
                Permit::Ask => {}
                Permit::By(ActBasis::Overnight) => {
                    asks.entry(held.head()).or_insert(None);
                    continue;
                }
                Permit::By(_) | Permit::NotAdopted => continue,
            }
            // もう始めなくてよいものは聞かない。順番待ちは、番が来たときに `try_waiting` が外す。
            let over = match held.place {
                Place::Auto => self.settle_begun(state, &held)?,
                Place::Queue => lock(&self.start_queue).is_over(state, &held.track),
            };
            // 失敗が続いて止めている Track は、そちらの判断待ちがある（#1052）。
            if over || self.track_stopped(&held.track) {
                continue;
            }
            if held.place == Place::Auto {
                unpermitted.insert(held.track.clone());
            }
            asks.insert(held.head(), Some(held));
        }
        let now = self.clock.now();
        let mut inner = lock(&self.inner);
        // 停止も `inner` の内側でフェンスを閉じるので、停止が先なら開きも閉じもしない（#773）。
        if !self.bot_running() {
            return Ok(unpermitted);
        }
        let open = inner.store.state()?.open_attention;
        let mut events = Vec::new();
        for item in open.iter().filter(|item| is_start_wait_ask(&item.id)) {
            let head = item
                .id
                .0
                .rsplit_once(':')
                .map(|(head, _)| format!("{head}:"));
            match head.and_then(|head| asks.get_mut(&head)) {
                Some(ask) => *ask = None,
                None => {
                    let id = track_of_ask(&item.id);
                    let track = state.tracks.iter().find(|t| Some(&t.id) == id.as_ref());
                    let reason = match track.is_some_and(|t| self.is_project_removed(&t.project)) {
                        true => "企画を外した",
                        false => "聞かずに始めてよくなったか、もう待っていない",
                    };
                    events.push(unneeded(&item.id, reason, now));
                }
            }
        }
        for held in asks.into_values().flatten() {
            eprintln!(
                "deck-service: {} の待っている作業は、始めてよい許しがなくなったので聞く",
                held.track
            );
            events.push(DeckEvent::AttentionOpened(ask_item(&held, now)));
        }
        if !events.is_empty() {
            self.record_all(&mut inner, now, events)?;
        }
        Ok(unpermitted)
    }

    /// 許しのない自動の開始を待つ間に、同じ作業が別に始まっていれば（利用者が画面から始めたなど）、済んだことにする。
    fn settle_begun(&self, state: &StoredState, held: &Held) -> Result<bool, StoreError> {
        let since = lock(&self.start_waits).auto_since(&held.track);
        let Some(since) = since else {
            return Ok(false);
        };
        let Some(session) = begun_since(state, &held.work, since) else {
            return Ok(false);
        };
        let outcome = AutoStarted {
            at: self.clock.now(),
            session: Some(session.clone()),
            error: None,
        };
        self.record_auto_start(&held.track, outcome)?;
        Ok(true)
    }

    /// 夜の許しで `held` を始めた。昼に聞いて答えのないままなら、閉じて、朝のまとめに出す。
    pub(super) fn note_started_overnight(&self, held: &Held) {
        if held.permit != Permit::By(ActBasis::Overnight) {
            return;
        }
        let now = self.clock.now();
        let head = held.head();
        let closed = {
            let mut inner = lock(&self.inner);
            inner.store.state().and_then(|state| {
                let mut open = state.open_attention.into_iter();
                let Some(item) = open.find(|item| item.id.0.starts_with(&head)) else {
                    return Ok(None);
                };
                let event = unneeded(&item.id, "おやすみモードの夜に、Deck が始めた", now);
                self.record_all(&mut inner, now, vec![event])?;
                Ok(Some(item.id))
            })
        };
        match closed {
            Ok(Some(id)) => self.record_overnight_decision(&id, now),
            Ok(None) => {}
            Err(error) => eprintln!(
                "deck-service: {} の始めてよいかの判断待ちを閉じられない: {error}",
                held.track
            ),
        }
    }

    /// 「始めてよい」なら許可の印を付け、「待ちをやめる」なら待ちを外して bot に知らせる。`runtime` を持って呼ぶ。
    pub(super) fn deliver_start_wait_answer(
        &self,
        runtime: &mut dyn AgentRuntime,
        item: &AttentionItem,
    ) -> Result<(), ApiError> {
        let Some(AttentionAnswer::Choice(choice)) = &item.answer else {
            return Ok(());
        };
        let starts = choice.indexes == [0];
        let state = lock(&self.inner).store.state()?;
        let found =
            track_of_ask(&item.id).and_then(|id| state.tracks.iter().find(|track| track.id == id));
        let Some(track) = found else {
            return Ok(());
        };
        let auto = waits_auto(track).then(|| self.held_auto(&state, track));
        let held = [auto.flatten(), self.held_queued(&state, track)];
        // 聞いたあとで指示か Issue が変わっていれば、その待ちには効かない。
        let mut same = held
            .into_iter()
            .flatten()
            .filter(|held| item.id.0.starts_with(&held.head()))
            .peekable();
        let Some(first) = same.peek().cloned() else {
            return Ok(());
        };
        for held in same {
            // 答える間に採用をやめていれば、許可にしない。Todo に戻したときに、また聞く。
            if starts && held.permit == Permit::NotAdopted {
                continue;
            }
            match (starts, held.place) {
                (true, Place::Auto) => {
                    self.mark_start(track, MarkedBy::UserApproved, Some(&held.work));
                }
                (true, Place::Queue) => lock(&self.start_queue).approve(&track.id),
                (false, Place::Auto) => self.withdraw_auto_start(&track.id)?,
                (false, Place::Queue) => self.withdraw_waiting(runtime, &state, &track.id),
            }
        }
        if !starts && let Some(dot) = self.project_dot_origin(&first.project) {
            let text = format!(
                "{WORKER_NOTICE}\n利用者が、待っていた Track「{}」（{}）の Issue #{} の作業を始めるのをやめました。待ちは外してあります。頼み直さないでください。",
                quoted(&one_line(&track.title)),
                track.id,
                first.work.issue.0
            );
            self.queue_dot_answer(runtime, &dot, vec![first.work.repo.clone()], text);
        }
        Ok(())
    }

    /// 自動の開始の設定と、それを待つために Deck が足した前の Track を外す。
    fn withdraw_auto_start(&self, id: &TrackId) -> Result<(), StoreError> {
        let added = lock(&self.start_waits).added(id).to_vec();
        let now = self.clock.now();
        {
            let mut inner = lock(&self.inner);
            let mut tracks = inner.store.state()?.tracks.into_iter();
            let Some(mut track) = tracks.find(|t| &t.id == id && track_order::pending_auto(t))
            else {
                return Ok(());
            };
            track.auto_start = None;
            track.after.retain(|before| !added.contains(before));
            track.updated_at = now;
            self.record(&mut inner, now, DeckEvent::TrackUpdated(track))?;
        }
        let state = lock(&self.inner).store.state()?;
        let mut waits = lock(&self.start_waits);
        waits.set_added(id, Vec::new());
        waits.unmark(id);
        drop(waits);
        self.end_wait(&state, id, StartDrop::Cancelled);
        Ok(())
    }
}

/// `since` のあとに始まった、`work` の作業のセッション。始めてすぐ失敗したものは数えない。
pub(super) fn begun_since(
    state: &StoredState,
    work: &WorkRef,
    since: Timestamp,
) -> Option<SessionId> {
    let on_work = |s: &AgentSession| {
        state.bindings.iter().any(|b| {
            b.session == s.id && matches!(&b.target, BindingTarget::Work(own) if own == work)
        })
    };
    state
        .sessions
        .iter()
        .filter(|s| s.role == Some(SessionRole::Work))
        .filter(|s| s.started_at.is_some_and(|at| at > since) && started_meanwhile(s, since))
        .find(|s| on_work(s))
        .map(|s| s.id.clone())
}
