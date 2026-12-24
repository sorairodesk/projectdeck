//! Track の前後のつながり（依存）と、前の Track が終わったら作業のセッションを自動で始める処理。
//!
//! - Track は前の Track（[`Track::after`]）を持つ。前の Track が終わるまで、カードは「待ち」を出す。
//! - 終わったとは、Track が Done の列にあるか、選んだ PR（[`linked_pr`]）が merge されたこと。Done に動かした
//!   のが利用者でも Deck でも同じ（#808）。しまった Track と見つからない Track は待たない。
//! - 手で Done から戻した Track は、PR が merge 済みでも、また Done に入るまで待つ。もう始めた後ろの作業は
//!   止めない（[`before_done`]）。
//! - [`Track::auto_start`] がある Track は、前の Track がすべて終わったら、Track の Issue の worktree で
//!   作業のセッションを1回だけ始める。Deck がもう同じ Track のセッションを持っていれば、新しく始めず、
//!   そのセッションに指示を送る。結果は [`AutoStarted`] に残し、もう一度は始めない。
//!
//! 企画の開いている判断待ちが多いあいだ（`todo_notice.rs` の「判断待ちが多いときの止め」）は、その企画の
//! Track を自動では始めない。条件がそろったまま待ち、判断待ちが上限を下回った次の定期の処理で始める。
//!
//! merge を知るのは GitHub の取得（作業の PR の状態）である。マージキューや手で merge したときも、
//! 取得で PR が merge に変わったら、次の定期の処理で始める。

use std::collections::HashSet;

use deck_agent::AgentRuntime;
use deck_api::*;
use deck_store::{StoreError, StoredState};

use super::bot_control::gate::BotTarget;
use super::bot_send::BotSent;
use super::start_queue::{START_AT_ONCE, is_put_off};
use super::tracks::{kept_open, linked_pr, stored_track};
use super::{Chosen, Service, held_sessions, invalid, is_ended, lane_lock, lock};
use crate::devices::placement::AskedBy;

/// 前の Track の数の上限。
const MAX_AFTER: usize = 20;

/// 自動で始める指示の長さの上限（文字）。
const MAX_PROMPT_CHARS: usize = 4000;

/// 依存の設定を当てた Track を作る。`updated_at` は変えない。
pub(super) fn with_after(
    state: &StoredState,
    before: &Track,
    request: &SetTrackAfterRequest,
) -> Result<Track, ApiError> {
    if before.archived_at.is_some() {
        return Err(invalid("しまった Track の依存は変えられない"));
    }
    let mut after: Vec<TrackId> = Vec::new();
    for id in &request.after {
        if after.contains(id) {
            continue;
        }
        if id == &before.id {
            return Err(invalid("自分自身を前の Track にはできない"));
        }
        let other = stored_track(state, id)?;
        if other.archived_at.is_some() {
            return Err(invalid(format!("Track {id} はしまってある")));
        }
        after.push(id.clone());
    }
    if after.len() > MAX_AFTER {
        return Err(invalid(format!("前の Track は {MAX_AFTER} 個まで")));
    }
    if let Some(id) = after.iter().find(|id| reaches(state, id, &before.id)) {
        return Err(invalid(format!(
            "Track {id} はこの Track の後にあるので、前に置くと輪になる"
        )));
    }
    let prompt = request
        .prompt
        .as_deref()
        .map(str::trim)
        .filter(|prompt| !prompt.is_empty())
        .map(str::to_owned);
    if prompt
        .as_ref()
        .is_some_and(|p| p.chars().count() > MAX_PROMPT_CHARS)
    {
        return Err(invalid(format!("指示は {MAX_PROMPT_CHARS} 文字まで")));
    }
    if request.auto_start && after.is_empty() {
        return Err(invalid("前の Track がないので、自動では始められない"));
    }
    let mut track = before.clone();
    track.after = after;
    track.auto_start = request.auto_start.then_some(AutoStart {
        prompt,
        started: None,
    });
    Ok(track)
}

/// `from` から前の Track を辿って `target` に着くか。保存の値を辿るので、`target` の今の依存も含む。
pub(super) fn reaches(state: &StoredState, from: &TrackId, target: &TrackId) -> bool {
    let mut seen: HashSet<&TrackId> = HashSet::new();
    let mut stack = vec![from];
    while let Some(id) = stack.pop() {
        if id == target {
            return true;
        }
        if !seen.insert(id) {
            continue;
        }
        if let Some(track) = state.tracks.iter().find(|t| &t.id == id) {
            stack.extend(track.after.iter());
        }
    }
    false
}

/// Track が終わったか。Done の列にあるか、選んだ PR が merge されていれば終わり。
pub(super) fn is_done(track: &Track, works: &[WorkSummary]) -> bool {
    track.column == Column::Done
        || linked_pr(track, works).is_some_and(|pr| pr.state == PrState::Merged)
}

/// `track` から見て、前の Track `before` が終わったか。同じ区画を持つ前の Track は、区画を手放した
/// とき（Done の列に入るかしまったとき）に終わる。契約 PR のように途中で PR を merge しても、区画を
/// 持っているあいだは終わっていない（#50）。ほかの前の Track は [`is_done`]。ただし利用者が手で Done から
/// 戻したものは、また Done に入るまで終わりにしない。後ろの作業を始めるかだけに使い、もう始めた作業の
/// PR の順番（`merge_queue/rules.rs`）は変えない（#808）。
fn before_done(before: &Track, track: &Track, works: &[WorkSummary]) -> bool {
    match before.lanes.iter().any(|lane| track.lanes.contains(lane)) {
        true => lane_lock::frees(before, track),
        false => is_done(before, works) && !kept_open(before),
    }
}

/// 前の Track のうち、しまっていないもの（指定した順）。見つからない Track は除く。
fn open_after<'a>(track: &Track, state: &'a StoredState) -> Vec<&'a Track> {
    track
        .after
        .iter()
        .filter_map(|id| state.tracks.iter().find(|t| &t.id == id))
        .filter(|t| t.archived_at.is_none())
        .collect()
}

/// 自動で始める条件がそろった Track。まだ始めておらず、前の Track がすべて終わり（[`before_done`]）、
/// 区画が空いているもの（`lane_lock.rs`）。同じ区画を待つ Track が2つ以上あれば、先に並ぶ1つだけを
/// 返す（残りは、その Track が終わるまで待つ）。
pub(super) fn ready_to_start(state: &StoredState) -> Vec<&Track> {
    let holders = lane_lock::holders(state);
    let mut taken: HashSet<(&ProjectId, &str)> = HashSet::new();
    let mut ready = Vec::new();
    for track in state.tracks.iter().filter(|track| {
        track.archived_at.is_none() && !(track.after.is_empty() && track.lanes.is_empty())
    }) {
        let pending = track
            .auto_start
            .as_ref()
            .is_some_and(|auto| auto.started.is_none());
        if !pending {
            continue;
        }
        let after_done = open_after(track, state)
            .iter()
            .all(|before| before_done(before, track, &state.works));
        if !after_done {
            continue;
        }
        let free = track.lanes.iter().all(|lane| {
            let key = (&track.project, lane.as_str());
            !taken.contains(&key) && holders.get(&key).is_none_or(|h| h.id == track.id)
        });
        if !free {
            continue;
        }
        taken.extend(
            track
                .lanes
                .iter()
                .map(|lane| (&track.project, lane.as_str())),
        );
        ready.push(track);
    }
    ready
}

fn order_track(track: &Track, works: &[WorkSummary]) -> CardOrderTrack {
    CardOrderTrack {
        track: track.id.clone(),
        title: track.title.clone(),
        done: is_done(track, works),
    }
}

/// カードに描く前後のつながり。前も後もなく、区画も待っていなければ `None`。
pub(super) fn card_order(
    track: &Track,
    state: &StoredState,
    holders: &lane_lock::Holders<'_>,
) -> Option<CardOrder> {
    let after: Vec<CardOrderTrack> = open_after(track, state)
        .into_iter()
        .map(|before| {
            let mut order = order_track(before, &state.works);
            order.done = before_done(before, track, &state.works);
            order
        })
        .collect();
    let next: Vec<CardOrderTrack> = state
        .tracks
        .iter()
        .filter(|other| other.archived_at.is_none() && other.after.contains(&track.id))
        .map(|other| order_track(other, &state.works))
        .collect();
    let lane_waits = match lane_lock::released(track) || started_auto(track) {
        true => Vec::new(),
        false => lane_lock::blockers(track, holders),
    };
    let badge = order_badge(track, &after, &lane_waits);
    if after.is_empty() && next.is_empty() && badge.is_none() {
        return None;
    }
    Some(CardOrder { after, next, badge })
}

fn badge(label: impl Into<String>, tone: CardTone) -> CardBadge {
    CardBadge {
        label: label.into(),
        tone,
    }
}

/// 自動で始めたか（始めようとしたか）。
fn started_auto(track: &Track) -> bool {
    track
        .auto_start
        .as_ref()
        .is_some_and(|auto| auto.started.is_some())
}

/// 前の Track か区画を待っているか、自動で始めたかのバッジ。
fn order_badge(
    track: &Track,
    after: &[CardOrderTrack],
    lane_waits: &[LaneHolder],
) -> Option<CardBadge> {
    let auto = track.auto_start.as_ref();
    if let Some(started) = auto.and_then(|auto| auto.started.as_ref()) {
        return Some(match &started.error {
            Some(error) => badge(format!("自動の開始に失敗：{error}"), CardTone::Failed),
            None => badge("前の Track の merge 後に自動で開始", CardTone::Working),
        });
    }
    let pending: Vec<&CardOrderTrack> = after.iter().filter(|t| !t.done).collect();
    if let ([], [first, rest @ ..]) = (pending.as_slice(), lane_waits) {
        let mut label = format!(
            "区画 {} の空き待ち：「{}」が使用中",
            first.lane, first.title
        );
        if !rest.is_empty() {
            label.push_str(&format!("ほか{}件", rest.len()));
        }
        if auto.is_some() {
            label.push_str("（空いたら自動で開始）");
        }
        return Some(badge(label, CardTone::Idle));
    }
    if after.is_empty() {
        return None;
    }
    Some(match (pending.as_slice(), auto.is_some()) {
        ([], true) => badge(
            "前の Track が終わった・まもなく自動で開始",
            CardTone::Working,
        ),
        ([], false) => badge("前の Track は終わった", CardTone::Done),
        ([first, rest @ ..], auto) => {
            let mut label = format!("待ち：「{}」", first.title);
            if !rest.is_empty() {
                label.push_str(&format!("ほか{}件", rest.len()));
            }
            if auto {
                label.push_str("（merge 後に自動で開始）");
            }
            badge(label, CardTone::Idle)
        }
    })
}

/// 自動で始めるセッションに送る指示。本文は Track に書いた指示、企画が選んだハーネスの雛形
/// （`harness_start`）、Deck の既定の順に使う。Deck の進め方（`WORK_GUIDE`）は、どれでも後ろに足す。
fn start_prompt(
    track: &Track,
    state: &StoredState,
    issue: &GitHubItem,
    harness_start: Option<String>,
) -> String {
    let before: String = open_after(track, state)
        .iter()
        .map(|t| format!("「{}」", t.title))
        .collect();
    let body = track
        .auto_start
        .as_ref()
        .and_then(|auto| auto.prompt.clone())
        .or(harness_start)
        .unwrap_or_else(|| {
            format!(
                "{issue}（{}）を実装し、ブランチを push して Draft PR を作ってください。",
                track.title
            )
        });
    // 前の Track がなく区画だけを待っていた Track（リファクタの Track）は、区画が空いたので始める。
    let lead = if before.is_empty() {
        "区画が空いたので".to_owned()
    } else {
        format!("前の Track {before}が終わった（PR が merge された、または区画を手放した）ので")
    };
    format!(
        "{lead}、Track「{}」の作業を始めます。\
         作業フォルダが前からあるときは、merge 先のブランチの最新（origin の）を取り込んでから始めてください。\n\n{body}\n\n{}",
        track.title,
        super::merge_queue::WORK_GUIDE
    )
}

fn same_repo(a: &RepoRef, b: &RepoRef) -> bool {
    a.owner.eq_ignore_ascii_case(&b.owner) && a.name.eq_ignore_ascii_case(&b.name)
}

/// 自動で始める先。まだ作業が取り込まれていないときは `None`（次の取得のあとにもう一度見る）。
enum Plan {
    Start {
        work: WorkRef,
        issue: GitHubItem,
    },
    /// 始められない。理由を結果に残す。
    Fail(String),
}

fn plan(track: &Track, state: &StoredState) -> Option<Plan> {
    let Some(issue) = track.links.iter().find_map(|link| match &link.item {
        TrackItem::Issue(item) => Some(item),
        TrackItem::Pr(_) | TrackItem::Doc(_) => None,
    }) else {
        return Some(Plan::Fail(
            "Track に Issue がないので、作業フォルダを用意できない".into(),
        ));
    };
    let work = state.works.iter().find(|w| {
        w.work.project == track.project
            && w.work.issue == issue.number()
            && same_repo(&w.work.repo, issue.repo())
    })?;
    Some(Plan::Start {
        work: work.work.clone(),
        issue: issue.clone(),
    })
}

impl Service {
    /// 前の Track がすべて終わった Track の作業のセッションを、自動で始める。定期の処理から呼ぶ。
    pub fn start_ready_tracks(&self) -> Result<(), StoreError> {
        // bot 一時停止（#773）：停止中は、統括 bot の新規の起動・指示・判断・書き込みを始めない。
        if !self.bot_running() {
            return Ok(());
        }
        // ドレインの間は始めない（切り替えたあとの版が始める）。
        if self.draining() {
            return Ok(());
        }
        let mut runtime = lock(&self.runtime);
        // `runtime` を待つ間に停止していれば、始める前の判断待ち（ハーネスを読めないなど）も出さない（#773）。
        if !self.bot_running() {
            return Ok(());
        }
        let state = lock(&self.inner).store.state()?;
        // 失敗が続いて止めた Track の、判断待ちと答え（#1052）。
        self.sweep_track_attempts(&state);
        // 作業の終わった会話のプロセスを止めて、メモリを空けてから始める（#807）。
        self.park_finished_sessions(runtime.as_mut(), &state);
        // 版の切り替えで止めた作業に続きを頼み終えるまで、新しい作業を始めない（#1237）。
        if self.continuations_wait() {
            return Ok(());
        }
        // 判断待ちが多い企画は、始めずに待つ（下回ったら次の回に始める）。
        let held = super::todo_notice::attention_held(&state);
        // ハーネスを読めない判断待ちのうち、もう当てはまらないものを閉じる（#296）。
        if let Err(error) = self.settle_harness_asks(&state) {
            eprintln!("deck-service: ハーネスを読めない判断待ちを見直せない: {error}");
        }
        // 企画の Claude のアカウントを使えない判断待ちのうち、直ったものを閉じる（#646）。
        if let Err(error) = self.settle_account_asks(&state) {
            eprintln!("deck-service: アカウントを使えない判断待ちを見直せない: {error}");
        }
        let mut started = 0;
        for track in ready_to_start(&state) {
            if started >= START_AT_ONCE || self.draining() {
                break;
            }
            // 失敗が続いて止めている Track も始めない（#1052）。
            if held.contains_key(&track.project) || self.track_stopped(&track.id) {
                continue;
            }
            let Some(plan) = plan(track, &state) else {
                continue;
            };
            // 始めないまま待つ（ハーネスを読めない）ときは結果を残さず、次の回にもう一度見る。
            if let Some(outcome) = self.auto_start(runtime.as_mut(), &state, track, plan)? {
                started += usize::from(outcome.session.is_some());
                self.record_auto_start(&track.id, outcome)?;
            }
        }
        // 続けて、ホストの空きを待っている作業（#807）。
        self.start_waiting_tracks(runtime.as_mut(), started)
    }

    /// `runtime` のロックを持ったまま呼ぶ。企画が選んだハーネスを読めないときは始めず、判断待ちを出して
    /// `None`（Track は待ったままにし、組み込みに戻すか直したら、次の回に始める。#296）。
    fn auto_start(
        &self,
        runtime: &mut dyn AgentRuntime,
        state: &StoredState,
        track: &Track,
        plan: Plan,
    ) -> Result<Option<AutoStarted>, StoreError> {
        let (work, issue) = match plan {
            Plan::Start { work, issue } => (work, issue),
            Plan::Fail(error) => {
                return Ok(Some(AutoStarted {
                    at: self.clock.now(),
                    session: None,
                    error: Some(error),
                }));
            }
        };
        let harness_start = match self.read_project_harness(&track.project)? {
            Ok(harness) => {
                harness.and_then(|h| h.harness.start_body(&issue.to_string(), &track.title))
            }
            Err(unreadable) => return self.hold_for_harness(&track.project, &unreadable),
        };
        let started = self.start_track_work(runtime, state, track, work, issue, harness_start);
        let Some(outcome) = started else {
            return Ok(None);
        };
        // 利用枠が戻るのを待つことを、Track に出す（#683）。
        let back = outcome.error.as_deref();
        let back = back.and_then(super::claude_account::limit_refusal_until);
        lock(&self.start_queue).note_limit(&track.id, back);
        // 予算の決まりで止めたときは、結果を残さずに待つ（答えか期間の切り替わりのあと、次の回に始める。#223）。
        if outcome.error.as_deref().is_some_and(|error| {
            super::budget_policy::is_budget_refusal(error)
                || super::claude_account::is_account_refusal(error)
                || super::devices::is_busy_refusal(error)
                || super::devices::is_unreachable_refusal(error)
        }) {
            // 企画のアカウントを使えないとき（#646）と、ホストが混んでいるか端末につながらないとき（#807）も
            // 同じく待つ。
            return Ok(None);
        }
        // 起動のときに読み直したハーネスが、読んだあとに読めなくなっていたら、同じく待つ。
        if outcome.session.is_none()
            && let Err(unreadable) = self.read_project_harness(&track.project)?
        {
            return self.hold_for_harness(&track.project, &unreadable);
        }
        Ok(Some(outcome))
    }

    /// ハーネスを読めないので始めずに待ち、判断待ちを出す。出せなくても Track は待ったままにする（次の
    /// 回に出し直す）。
    fn hold_for_harness(
        &self,
        project: &ProjectId,
        unreadable: &super::harness::Unreadable,
    ) -> Result<Option<AutoStarted>, StoreError> {
        if let Err(error) = self.ask_harness_unreadable(project, unreadable) {
            eprintln!(
                "deck-service: 企画 {} のハーネスを読めない判断待ちを出せない: {error}",
                project.0
            );
        }
        Ok(None)
    }

    /// 自動で始める作業のセッションを始める（もう持っていれば、そこへ送る）。bot の停止か保護で始めなかったら
    /// `None`。
    fn start_track_work(
        &self,
        runtime: &mut dyn AgentRuntime,
        state: &StoredState,
        track: &Track,
        work: WorkRef,
        issue: GitHubItem,
        harness_start: Option<String>,
    ) -> Option<AutoStarted> {
        let at = self.clock.now();
        let failed = |error: String| {
            Some(AutoStarted {
                at,
                session: None,
                error: Some(error),
            })
        };
        // 保護中のリポジトリの Track は始めず、解けたあとの回に見直す（#773）。
        let target = BotTarget::repo(&work.repo);
        if !self.bot.gate.allows(&target) {
            return None;
        }
        let prompt = start_prompt(track, state, &issue, harness_start);
        // Deck がもう持っている、この Track の作業のセッションがあれば、そこへ送る。
        let bound: HashSet<&SessionId> = state
            .bindings
            .iter()
            .filter(|b| match &b.target {
                BindingTarget::Track(id) => id == &track.id,
                BindingTarget::Work(w) => w == &work,
                BindingTarget::Project(_) => false,
            })
            .map(|b| &b.session)
            .collect();
        let held = held_sessions(runtime);
        let running = state.sessions.iter().find(|s| {
            bound.contains(&s.id)
                && held.contains(&s.id)
                && s.role == Some(SessionRole::Work)
                && !is_ended(s.state)
        });
        if let Some(session) = running {
            return match self.bot_send_to_session(
                runtime,
                &session.id,
                &prompt,
                std::slice::from_ref(&work.repo),
            ) {
                Ok(BotSent::Sent(_) | BotSent::Queued(_)) => {
                    self.assign_project_dot(&session.id, &track.project);
                    self.remember_decided(&session.id, &prompt, state, &work);
                    Some(AutoStarted {
                        at,
                        session: Some(session.id.clone()),
                        error: None,
                    })
                }
                // bot の停止中か、リポジトリの保護中。始めていないので、解けたあとの回に見直す。
                Ok(BotSent::Held) => None,
                // 届いていれば2回になるので、始め直さずに見てもらう。
                Ok(BotSent::Unconfirmed) => failed(
                    "作業のセッションに頼んだが、届いたか分からない。会話を見て確かめる".into(),
                ),
                Err(error) => failed(format!("セッションに送れない: {}", error.message)),
            };
        }
        let targets = vec![
            BindingTarget::Work(work.clone()),
            BindingTarget::Track(track.id.clone()),
        ];
        let origin = self.project_dot_origin(&track.project);
        match self.start_new_on(
            runtime,
            SessionRole::Work,
            targets,
            Some(prompt.clone()),
            Chosen::default(),
            super::sessions::StartOptions {
                asked: AskedBy::Bot(None),
                bot_origin: origin.as_ref(),
            },
        ) {
            Ok(response) => {
                self.assign_project_dot(&response.session.id, &track.project);
                self.remember_decided(&response.session.id, &prompt, state, &work);
                Some(AutoStarted {
                    at,
                    session: Some(response.session.id),
                    error: None,
                })
            }
            // 始めようとしている間に止まったか、保護されたか、版の切り替えの準備に入った。
            Err(error) if is_put_off(&error.message) || !self.bot.gate.allows(&target) => None,
            Err(error) => failed(error.message),
        }
    }

    /// 結果を Track に残す。読んだあとに設定が変わって、もう待っていなければ残さない。
    fn record_auto_start(&self, id: &TrackId, outcome: AutoStarted) -> Result<(), StoreError> {
        let mut inner = lock(&self.inner);
        let state = inner.store.state()?;
        let Some(mut track) = state.tracks.into_iter().find(|t| &t.id == id) else {
            return Ok(());
        };
        let Some(auto) = track.auto_start.as_mut().filter(|a| a.started.is_none()) else {
            return Ok(());
        };
        if track.archived_at.is_some() {
            return Ok(());
        }
        auto.started = Some(outcome);
        let now = self.clock.now();
        track.updated_at = now;
        self.record(&mut inner, now, DeckEvent::TrackUpdated(track))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// `runtime` を待つ間に停止した回は、判断待ちを閉じも開きもせず、再開したあとの回に残す（#773）。
    #[test]
    fn a_round_that_waited_through_a_pause_leaves_the_asks_alone() {
        use super::super::harness::Unreadable;
        let h = super::super::board_sync::tests::harness();
        let service = &h.service;
        let project = ProjectId("deck".into());
        let unreadable = |name: &str| Unreadable {
            pick: HarnessRef {
                repo: "skills".into(),
                name: name.into(),
            },
            reason: "読めない".into(),
        };
        let open = || {
            let asks = lock(&service.inner).store.state().unwrap().open_attention;
            asks.into_iter().map(|a| a.id.0).collect::<Vec<_>>()
        };
        // 企画はもうこのハーネスを選んでいないので、次の回に閉じる判断待ち。
        service
            .ask_harness_unreadable(&project, &unreadable("loop"))
            .unwrap();
        let before = open();
        assert_eq!(before.len(), 1);
        let held = lock(&service.runtime);
        std::thread::scope(|scope| {
            let round = scope.spawn(|| service.start_ready_tracks().unwrap());
            // 入口の確かめを過ぎて、ロックを待つまで置く。先に停止しても、何もしないことは同じ。
            std::thread::sleep(std::time::Duration::from_millis(100));
            service.bot_test_pause_now();
            drop(held);
            round.join().unwrap();
        });
        assert_eq!(open(), before);
        service
            .ask_harness_unreadable(&project, &unreadable("other"))
            .unwrap();
        assert_eq!(open(), before, "停止中は新しく聞かない");

        service.bot_drive().unwrap();
        service.bot_test_command(BotOperation::Resume);
        service.start_ready_tracks().unwrap();
        assert!(open().is_empty(), "再開した回に閉じる");
    }

    fn at() -> Timestamp {
        Timestamp::from_unix_secs(1_796_117_400).unwrap()
    }

    fn repo() -> RepoRef {
        RepoRef {
            owner: "o".into(),
            name: "r".into(),
        }
    }

    fn track(id: &str, issue: u32, pr: Option<u32>) -> Track {
        let item = |n| GitHubItem::new(repo(), IssueNumber(n));
        let mut links = vec![TrackLink {
            item: TrackItem::Issue(item(issue)),
            origin: LinkOrigin::Auto,
        }];
        if let Some(pr) = pr {
            links.push(TrackLink {
                item: TrackItem::Pr(item(pr)),
                origin: LinkOrigin::Auto,
            });
        }
        Track {
            id: TrackId(id.into()),
            project: ProjectId("p".into()),
            title: format!("Track {id}"),
            column: Column::Todo,
            priority: None,
            tags: vec![],
            links,
            created_at: at(),
            updated_at: at(),
            archived_at: None,
            after: vec![],
            auto_start: None,
            lanes: vec![],
            model: None,
        }
    }

    fn work(issue: u32, pr: Option<(u32, PrState)>) -> WorkSummary {
        WorkSummary {
            outside_author: None,
            triage: None,
            work: WorkRef {
                project: ProjectId("p".into()),
                repo: repo(),
                issue: IssueNumber(issue),
            },
            title: "W".into(),
            column: Column::Todo,
            priority: None,
            tags: vec![],
            pr: pr.map(|(number, state)| PrRef {
                number,
                url: String::new(),
                state,
                head_sha: None,
                ci: None,
                origin: None,
            }),
            updated_at: None,
        }
    }

    fn request(after: &[&str], auto_start: bool) -> SetTrackAfterRequest {
        SetTrackAfterRequest {
            after: after.iter().map(|id| TrackId((*id).into())).collect(),
            auto_start,
            prompt: None,
            idempotency_key: IdempotencyKey("k".into()),
        }
    }

    fn state(tracks: Vec<Track>, works: Vec<WorkSummary>) -> StoredState {
        StoredState {
            tracks,
            works,
            ..StoredState::default()
        }
    }

    #[test]
    fn after_rejects_self_cycles_and_archived_tracks() {
        let a = track("a", 1, None);
        let mut b = track("b", 2, None);
        b.after = vec![a.id.clone()];
        let mut archived = track("x", 3, None);
        archived.archived_at = Some(at());
        let s = state(vec![a.clone(), b.clone(), archived], vec![]);

        assert!(with_after(&s, &a, &request(&["a"], false)).is_err());
        // b は a の後なので、a を b の後に置くと輪になる。
        let cycle = with_after(&s, &a, &request(&["b"], false)).unwrap_err();
        assert!(cycle.message.contains("輪"), "{}", cycle.message);
        assert!(with_after(&s, &a, &request(&["x"], false)).is_err());
        assert_eq!(
            with_after(&s, &a, &request(&["nope"], false))
                .unwrap_err()
                .kind,
            ApiErrorKind::NotFound
        );
        assert!(with_after(&s, &a, &request(&[], true)).is_err());

        let set = with_after(&s, &b, &request(&["a", "a"], true)).unwrap();
        assert_eq!(set.after, vec![a.id.clone()]);
        assert_eq!(
            set.auto_start,
            Some(AutoStart {
                prompt: None,
                started: None
            })
        );
    }

    #[test]
    fn setting_again_clears_the_started_result() {
        let a = track("a", 1, None);
        let mut b = track("b", 2, None);
        b.after = vec![a.id.clone()];
        b.auto_start = Some(AutoStart {
            prompt: None,
            started: Some(AutoStarted {
                at: at(),
                session: None,
                error: Some("x".into()),
            }),
        });
        let s = state(vec![a, b.clone()], vec![]);
        let mut again = request(&["a"], true);
        again.prompt = Some("  続きを実装する  ".into());
        let set = with_after(&s, &b, &again).unwrap();
        let auto = set.auto_start.unwrap();
        assert_eq!(auto.started, None);
        assert_eq!(auto.prompt.as_deref(), Some("続きを実装する"));
    }

    #[test]
    fn a_track_is_done_when_its_pr_is_merged_or_it_is_in_done() {
        let with_pr = track("a", 1, Some(10));
        assert!(!is_done(&with_pr, &[work(1, Some((10, PrState::Open)))]));
        assert!(!is_done(&with_pr, &[work(1, Some((10, PrState::Closed)))]));
        assert!(is_done(&with_pr, &[work(1, Some((10, PrState::Merged)))]));
        // Done の列にあれば、つないだ PR の状態によらず終わり（#808）。
        let mut in_done = with_pr;
        in_done.column = Column::Done;
        for pr in [PrState::Open, PrState::Draft, PrState::Closed] {
            assert!(is_done(&in_done, &[work(1, Some((10, pr)))]), "{pr:?}");
        }

        let mut no_pr = track("b", 2, None);
        assert!(!is_done(&no_pr, &[]));
        no_pr.column = Column::Done;
        assert!(is_done(&no_pr, &[]));
    }

    #[test]
    fn ready_waits_for_every_track_before_it() {
        let a = track("a", 1, Some(10));
        let b = track("b", 2, Some(20));
        let mut c = track("c", 3, None);
        c.after = vec![a.id.clone(), b.id.clone()];
        c.auto_start = Some(AutoStart {
            prompt: None,
            started: None,
        });
        let mut plain = track("d", 4, None);
        plain.after = vec![a.id.clone()];

        let merged = |n| work(n, Some((n * 10, PrState::Merged)));
        let open = |n| work(n, Some((n * 10, PrState::Open)));
        let ids = |s: &StoredState| -> Vec<String> {
            ready_to_start(s).iter().map(|t| t.id.0.clone()).collect()
        };
        let tracks = vec![a.clone(), b.clone(), c.clone(), plain];
        assert!(ids(&state(tracks.clone(), vec![merged(1), open(2)])).is_empty());
        assert_eq!(
            ids(&state(tracks.clone(), vec![merged(1), merged(2)])),
            ["c"]
        );

        // しまった前の Track は待たない。
        let mut archived_b = b.clone();
        archived_b.archived_at = Some(at());
        let tracks2 = vec![a.clone(), archived_b, c.clone()];
        assert_eq!(ids(&state(tracks2, vec![merged(1)])), ["c"]);

        // 始めたあとは、もう一度は始めない。
        let mut started = c.clone();
        started.auto_start.as_mut().unwrap().started = Some(AutoStarted {
            at: at(),
            session: Some(SessionId("s".into())),
            error: None,
        });
        assert!(ids(&state(vec![a, b, started], vec![merged(1), merged(2)])).is_empty());
    }

    /// 手で Done から戻した前の Track は、PR が merge 済みでも、また Done に入るまで終わりにしない（#808）。
    #[test]
    fn a_track_taken_out_of_done_by_hand_is_waited_for_again() {
        let mut a = track("a", 1, Some(10));
        a.column = Column::Done;
        let mut b = track("b", 2, None);
        b.after = vec![a.id.clone()];
        b.auto_start = Some(AutoStart {
            prompt: None,
            started: None,
        });
        let merged = || vec![work(1, Some((10, PrState::Merged)))];
        let ready = |a: &Track| ready_to_start(&state(vec![a.clone(), b.clone()], merged())).len();
        assert_eq!(ready(&a), 1);

        let before = a.column;
        a.column = Column::InProgress;
        super::super::tracks::mark_manual_move(before, &mut a);
        assert_eq!(ready(&a), 0);
        let s = state(vec![a.clone(), b.clone()], merged());
        let order = card_order(&b, &s, &lane_lock::holders(&s)).unwrap();
        assert!(!order.after[0].done);

        let before = a.column;
        a.column = Column::Done;
        super::super::tracks::mark_manual_move(before, &mut a);
        assert_eq!(ready(&a), 1);
    }

    #[test]
    fn card_order_shows_what_the_track_waits_for() {
        let a = track("a", 1, Some(10));
        let b = track("b", 2, None);
        let mut c = track("c", 3, None);
        c.after = vec![a.id.clone(), b.id.clone()];
        c.auto_start = Some(AutoStart {
            prompt: None,
            started: None,
        });
        let s = state(
            vec![a.clone(), b.clone(), c.clone()],
            vec![work(1, Some((10, PrState::Open)))],
        );

        let order = card_order(&c, &s, &lane_lock::holders(&s)).unwrap();
        assert_eq!(order.after.len(), 2);
        assert!(order.next.is_empty());
        let label = order.badge.unwrap().label;
        assert_eq!(label, "待ち：「Track a」ほか1件（merge 後に自動で開始）");

        let a_order = card_order(&a, &s, &lane_lock::holders(&s)).unwrap();
        assert_eq!(a_order.next[0].track, c.id);
        assert_eq!(a_order.badge, None);

        let lone = track("z", 9, None);
        let lone_state = state(vec![lone.clone()], vec![]);
        assert_eq!(
            card_order(&lone, &lone_state, &lane_lock::holders(&lone_state)),
            None
        );

        let mut failed = c.clone();
        failed.auto_start.as_mut().unwrap().started = Some(AutoStarted {
            at: at(),
            session: None,
            error: Some("作業フォルダを用意できない".into()),
        });
        let order = card_order(&failed, &s, &lane_lock::holders(&s)).unwrap();
        assert_eq!(order.badge.unwrap().tone, CardTone::Failed);
    }

    #[test]
    fn plan_waits_until_the_issue_is_fetched() {
        let t = track("a", 1, None);
        assert!(plan(&t, &state(vec![], vec![])).is_none());
        assert!(matches!(
            plan(&t, &state(vec![], vec![work(1, None)])),
            Some(Plan::Start { .. })
        ));
        let mut no_issue = t.clone();
        no_issue.links.clear();
        assert!(matches!(
            plan(&no_issue, &state(vec![], vec![])),
            Some(Plan::Fail(_))
        ));
    }

    #[test]
    fn prompt_names_the_tracks_before_and_uses_the_given_instruction() {
        let a = track("a", 1, None);
        let mut b = track("b", 2, None);
        b.after = vec![a.id.clone()];
        b.auto_start = Some(AutoStart {
            prompt: None,
            started: None,
        });
        let s = state(vec![a, b.clone()], vec![]);
        let issue = GitHubItem::new(repo(), IssueNumber(2));
        let text = start_prompt(&b, &s, &issue, None);
        assert!(
            text.starts_with("前の Track 「Track a」が終わった（PR が merge された"),
            "{text}"
        );
        assert!(text.contains("o/r#2（Track b）を実装し"), "{text}");
        // 企画が選んだハーネスの雛形は、Deck の既定の本文の代わりに入る。進め方は後ろに残る。
        let text = start_prompt(&b, &s, &issue, Some("o/r#2 を回す".into()));
        assert!(text.contains("\n\no/r#2 を回す\n\n"), "{text}");
        assert!(!text.contains("を実装し"), "{text}");
        assert!(text.ends_with(super::super::merge_queue::WORK_GUIDE));

        // Track に書いた指示は、ハーネスの雛形より先。
        b.auto_start.as_mut().unwrap().prompt = Some("テストを足す".into());
        let text = start_prompt(&b, &s, &issue, Some("o/r#2 を回す".into()));
        assert!(text.contains("\n\nテストを足す\n\n"), "{text}");
        assert!(!text.contains("を回す"), "{text}");
        assert!(
            text.ends_with(super::super::merge_queue::WORK_GUIDE),
            "{text}"
        );
    }

    /// 区画を待って前の Track にした Track は、前の Track の PR が merge か close されただけでは始めない。
    /// 前の Track が Done に入ると始める（#50）。
    #[test]
    fn a_track_waiting_for_a_lane_starts_when_the_holder_enters_done_not_when_its_pr_ends() {
        let mut a = track("a", 1, Some(10));
        a.lanes = vec!["tracks".into()];
        a.auto_start = Some(AutoStart {
            prompt: None,
            started: Some(AutoStarted {
                at: at(),
                session: Some(SessionId("s".into())),
                error: None,
            }),
        });
        let mut b = track("b", 2, None);
        b.lanes = vec!["tracks".into()];
        b.after = vec![a.id.clone()];
        b.auto_start = Some(AutoStart {
            prompt: Some("実装して".into()),
            started: None,
        });
        let ids = |s: &StoredState| -> Vec<String> {
            ready_to_start(s).iter().map(|t| t.id.0.clone()).collect()
        };
        for pr in [PrState::Merged, PrState::Closed] {
            let s = state(vec![a.clone(), b.clone()], vec![work(1, Some((10, pr)))]);
            assert!(ids(&s).is_empty(), "PR の {pr:?} では始めない");
            let order = card_order(&b, &s, &lane_lock::holders(&s)).unwrap();
            assert!(
                !order.after[0].done,
                "区画を持つ前の Track はまだ終わっていない: {pr:?}"
            );
        }
        let closed = vec![work(1, Some((10, PrState::Closed)))];

        a.column = Column::Done;
        let s = state(vec![a, b.clone()], closed);
        assert_eq!(ids(&s), ["b"]);
        let order = card_order(&b, &s, &lane_lock::holders(&s)).unwrap();
        assert!(order.after[0].done);
    }

    #[test]
    fn a_refactor_track_starts_by_itself_once_its_lane_is_free() {
        let mut a = track("a", 1, None);
        a.lanes = vec!["dot".into()];
        a.auto_start = Some(AutoStart {
            prompt: None,
            started: Some(AutoStarted {
                at: at(),
                session: Some(SessionId("s".into())),
                error: None,
            }),
        });
        // 取り込んだリファクタの Issue は、ラベルの区画を取り、自動で始める設定になる。
        let mut r = track("r", 2, None);
        r.tags = vec![Tag("refactor".into()), Tag("lane:dot".into())];
        (r.lanes, r.auto_start) = lane_lock::from_labels(&r.tags);
        assert_eq!(r.lanes, ["dot"]);

        let ids = |s: &StoredState| -> Vec<String> {
            ready_to_start(s).iter().map(|t| t.id.0.clone()).collect()
        };
        let busy = state(
            vec![a.clone(), r.clone()],
            vec![work(1, Some((10, PrState::Open)))],
        );
        assert!(ids(&busy).is_empty(), "a が区画を持っている");
        let badge = card_order(&r, &busy, &lane_lock::holders(&busy))
            .unwrap()
            .badge
            .unwrap();
        assert!(
            badge.label.contains("区画 dot の空き待ち"),
            "{}",
            badge.label
        );

        // a の PR が merge されただけでは、区画はまだ a のもの。a が Done に入ると始める（#50）。
        let merged = state(
            vec![a.clone(), r.clone()],
            vec![work(1, Some((10, PrState::Merged)))],
        );
        assert!(ids(&merged).is_empty(), "Done に入るまで待つ");
        a.column = Column::Done;
        let free = state(
            vec![a, r.clone()],
            vec![work(1, Some((10, PrState::Merged)))],
        );
        assert_eq!(ids(&free), ["r"]);
        let issue = GitHubItem::new(repo(), IssueNumber(2));
        let text = start_prompt(&r, &free, &issue, None);
        assert!(
            text.starts_with("区画が空いたので、Track「Track r」"),
            "{text}"
        );
        assert!(text.contains(lane_lock::REFACTOR_PROMPT), "{text}");
    }
}
