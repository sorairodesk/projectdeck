//! Track の前後のつながり（依存）と、前の Track が終わったら作業のセッションを自動で始める処理。
//!
//! - Track は前の Track（[`Track::after`]）を持つ。前の Track が終わるまで、カードは「待ち」を出す。
//! - 終わったとは、Track が Done の列にあるか、選んだ PR（[`linked_pr`]）が merge されたこと。Done に動かした
//!   のが利用者でも Deck でも同じ（#808）。しまった Track と見つからない Track は待たない。
//! - 手で Done から戻した Track は、PR が merge 済みでも、また Done に入るまで待つ。もう始めた後ろの作業は
//!   止めない（[`before_done`]）。
//! - [`Track::auto_start`] がある Track は、前の Track がすべて終わったら、Track の Issue の worktree で
//!   作業のセッションを1回だけ始める。Deck がもう同じ Track のセッションを持っていれば、新しく始めず、
//!   そのセッション（いくつもあれば、動いているか新しいもの）に指示を送る。結果は [`AutoStarted`] に残し、もう一度は始めない。
//! - 始めるのは、始める直前に採用されている（[`adopted`]）Track だけ（#845）。待つ間に利用者が Idea に
//!   戻したものは、待つ設定を残したまま始めず、Todo に戻した次の回に始める。
//!
//! 企画の開いている判断待ちが多いあいだ（`todo_notice.rs` の「判断待ちが多いときの止め」）は、その企画の
//! Track を自動では始めない。条件がそろったまま待ち、判断待ちが上限を下回った次の定期の処理で始める。
//!
//! merge を知るのは GitHub の取得（作業の PR の状態）である。マージキューや手で merge したときも、
//! 取得で PR が merge に変わったら、次の定期の処理で始める。

use std::collections::{BTreeMap, BTreeSet, HashSet};

use deck_agent::AgentRuntime;
use deck_api::*;
use deck_store::{StoreError, StoredState};

use super::bot_send::BotSent;
use super::dot_writes::adopted_work;
use super::executor_guard::{is_leaving, reads_only};
use super::overlap_watch::is_resume_prompt;
use super::quoted::quoted;
use super::stall_watch::{ci_unreadable, track_prs};
use super::start_gate::{is_passing_folder_refusal, start_order, wait_of_refusal};
use super::start_log::StartVia;
use super::start_queue::is_put_off;
use super::start_round::{Round, waits_auto};
use super::start_waits::Added;
use super::todo_notice::attention_held;
use super::track_leftover::has_open_pr;
use super::tracks::{asks_user, kept_open, linked_pr, stored_track, track_session_ids};
use super::{Chosen, Service, held_sessions, invalid, is_ended, lane_lock, lock, merge_queue};
use crate::devices::placement::AskedBy;

/// 前の Track の数の上限。
const MAX_AFTER: usize = 20;

/// 自動で始める指示の長さの上限（文字）。
const MAX_PROMPT_CHARS: usize = 4000;

/// 依存の設定を当てた Track を作る。`updated_at` は変えない。区画がふさがっていて Deck が足した前の Track（`added`）は、
/// 輪の確かめではたどらない（Deck が足した分で、利用者の順番を断らない。輪になった分は `lane_lock.rs` が外す）。
pub(super) fn with_after(
    state: &StoredState,
    before: &Track,
    request: &SetTrackAfterRequest,
    added: &Added,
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
    if let Some(id) = after
        .iter()
        .find(|id| reaches(state, id, &before.id, added))
    {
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

/// `from` から前の Track を辿って `target` に着くか。保存の値を辿るので、`target` の今の依存も含む。`skip` にあるつながりは
/// 辿らない。
pub(super) fn reaches(state: &StoredState, from: &TrackId, target: &TrackId, skip: &Added) -> bool {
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
            let skipped = skip.get(id);
            let follow = |next: &&TrackId| !skipped.is_some_and(|skipped| skipped.contains(next));
            stack.extend(track.after.iter().filter(follow));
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

/// `track` が今待っている前の Track（[`open_after`] のうち、終わっていないもの）。
pub(super) fn waited_tracks<'a>(track: &Track, state: &'a StoredState) -> Vec<&'a Track> {
    let open = open_after(track, state).into_iter();
    open.filter(|before| !before_done(before, track, &state.works))
        .collect()
}

/// 前の Track のうち、しまっていないもの（指定した順）。見つからない Track と、待たなくてよい同じ区画の Track
/// （[`lane_lock::passes_reservation`]）は除く。始めるときのほか、merge の順番（`merge_queue/rules.rs`）と
/// 止まりの見張り（`stall_watch.rs`）もこれで見る。別々に見ると、待たずに始めた作業の PR が予約の Track を
/// 待ち、予約の Track は区画を待って、両方が止まる（#845）。
pub(super) fn open_after<'a>(track: &Track, state: &'a StoredState) -> Vec<&'a Track> {
    track
        .after
        .iter()
        .filter_map(|id| state.tracks.iter().find(|t| &t.id == id))
        .filter(|t| t.archived_at.is_none())
        .filter(|before| !lane_lock::passes_reservation(track, before, state))
        .collect()
}

/// 作業を始める Issue（つないだ最初のもの）。
fn issue_of(track: &Track) -> Option<&GitHubItem> {
    track.links.iter().find_map(|link| match &link.item {
        TrackItem::Issue(item) => Some(item),
        TrackItem::Pr(_) | TrackItem::Doc(_) => None,
    })
}

/// 始める Issue を、利用者が採用しているか（[`adopted_work`]）。Issue がないか、まだ取り込んでいなければ
/// 採用していない。自動の開始と区画の予約（`lane_lock.rs`）は、どちらもこれで見る。
pub(super) fn adopted(track: &Track, state: &StoredState) -> bool {
    issue_of(track).is_some_and(|issue| {
        let work = WorkRef {
            project: track.project.clone(),
            repo: issue.repo().clone(),
            issue: issue.number(),
        };
        adopted_work(state, &work)
    })
}

/// 自動の開始を待っているか（まだ始めていない）。
pub(super) fn pending_auto(track: &Track) -> bool {
    track
        .auto_start
        .as_ref()
        .is_some_and(|auto| auto.started.is_none())
}

/// `wanted` の作業が（いくつか先までたどって）終わりを待っている Track。待つ相手は、前の Track と、自動の開始を待つなら
/// 区画の持ち主（[`not_yet`] と同じ）。採用も許可（`approved`）もしていない Track は、待つ相手が終わっても始まらないので、
/// そこから先はたどらない。
pub(super) fn awaited(
    state: &StoredState,
    approved: &dyn Fn(&Track) -> bool,
    wanted: &dyn Fn(&Track) -> bool,
) -> HashSet<TrackId> {
    let holders = lane_lock::holders(state);
    let goes_on = |t: &Track| !lane_lock::released(t) && (adopted(t, state) || approved(t));
    let mut from: Vec<&Track> = state
        .tracks
        .iter()
        // 採用は全部の Track と Issue を見るので、何かを待ちうるものだけに絞ってから見る。
        .filter(|t| pending_auto(t) || !t.after.is_empty())
        .filter(|t| wanted(t) && goes_on(t))
        .collect();
    let mut found = HashSet::new();
    while let Some(track) = from.pop() {
        let mut before = waited_tracks(track, state);
        if pending_auto(track) {
            let lanes = lane_lock::blockers(track, &holders);
            let held = |t: &&Track| lanes.iter().any(|holder| holder.track == t.id);
            before.extend(state.tracks.iter().filter(held));
        }
        for next in before {
            if found.insert(next.id.clone()) && goes_on(next) {
                from.push(next);
            }
        }
    }
    found
}

/// 自動の開始を待つ Track が、まだ始める番でないわけ。始めてよければ `None`。採用（[`adopted`]。`approved` は、利用者が
/// 1件ずつ許可した待ちで、採用を見ない）、前の Track（[`before_done`]）、区画（`lane_lock.rs`）の順に見る。Issue の
/// ない Track は、採用を見ない（[`plan`] が失敗を残す）。
fn not_yet(
    track: &Track,
    state: &StoredState,
    holders: &lane_lock::Holders<'_>,
    approved: bool,
) -> Option<StartWait> {
    if issue_of(track).is_some() && !approved && !adopted(track, state) {
        return Some(StartWait::NotAdopted);
    }
    let open = waited_tracks(track, state);
    let same_lane = |before: &&Track| before.lanes.iter().any(|lane| track.lanes.contains(lane));
    if !open.iter().all(same_lane) {
        return Some(StartWait::Before);
    }
    let lane = !open.is_empty() || !lane_lock::blockers(track, holders).is_empty();
    lane.then_some(StartWait::Lane)
}

/// 自動の開始を待つ `track` の、前の Track と区画が片付いて、始める番が来ているか。採用は見ない。
pub(super) fn turn_has_come(track: &Track, state: &StoredState) -> bool {
    pending_auto(track) && not_yet(track, state, &lane_lock::holders(state), true).is_none()
}

/// 自動の開始を待つ Track と、まだ始める番でないわけ（[`not_yet`]）。始める順に並べる。同じ区画を待つものが2つ以上あれば、どれも返す（先に始まったものが区画を取り、残りは待つ）。
pub(super) fn pending_starts<'a>(
    state: &'a StoredState,
    approved: &dyn Fn(&Track) -> bool,
) -> Vec<(&'a Track, Option<StartWait>)> {
    let holders = lane_lock::holders(state);
    let tracks = state.tracks.iter();
    let mut pending: Vec<&Track> = tracks.filter(|track| waits_auto(track)).collect();
    pending.sort_by_cached_key(|track| start_order(track));
    let reason = |track| not_yet(track, state, &holders, approved(track));
    pending
        .into_iter()
        .map(|track| (track, reason(track)))
        .collect()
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
    order_of(track, state, holders, false)
}

/// 利用者が1件ずつ許可した自動の開始を待つ Track の、[`card_order`]。採用されていなくても始まる。
pub(super) fn approved_card_order(track: &Track, state: &StoredState) -> Option<CardOrder> {
    order_of(track, state, &lane_lock::holders(state), true)
}

fn order_of(
    track: &Track,
    state: &StoredState,
    holders: &lane_lock::Holders<'_>,
    approved: bool,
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
    let badge = order_badge(
        track,
        &after,
        &lane_waits,
        not_startable(track, state).filter(|_| !approved).as_ref(),
    );
    if after.is_empty() && next.is_empty() && badge.is_none() {
        return None;
    }
    Some(CardOrder { after, next, badge })
}

/// 終わるのを待たれている前の Track に起きている、ほうっておくと進まない問題（#1450）。並びが、先に出す順。
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub(super) enum BeforeProblem {
    /// 失敗が続いて、自動のやり直しを止めた（#1052）。
    Stopped,
    /// 自動の開始に失敗し、そのあと始まっていない。
    StartFailed,
    /// 利用者の許可か答えを待っている。
    Asking,
    /// 作業中の列にあるのに、作業が動いていない（止まりの見張りが見つけたもの）。
    Left,
}

impl BeforeProblem {
    fn label(self) -> &'static str {
        match self {
            Self::Stopped => "失敗が続いて停止中",
            Self::StartFailed => "自動の開始に失敗",
            Self::Asking => "利用者の答え待ち",
            Self::Left => "作業が動いていない",
        }
    }
}

/// `track` に、CI の落ちていない（読めないものは数えない）開いた PR があるか。レビューか merge を待っているので、会話がなくても止まっていない。
fn passing_pr(track: &Track, state: &StoredState) -> bool {
    let linked = track_prs(track, state);
    state.works.iter().any(|work| {
        work.pr.as_ref().is_some_and(|pr| {
            let item = GitHubItem::new(work.work.repo.clone(), IssueNumber(pr.number));
            matches!(pr.state, PrState::Open | PrState::Draft)
                && pr.ci != Some(CiState::Failed)
                && !ci_unreadable(pr)
                && linked.contains(&item)
        })
    })
}

/// 前の Track を待つ Track ごとの、待っている前の Track のうち最初に見せるものと、その問題。
#[derive(Debug, Default, PartialEq, Eq)]
pub(super) struct BeforeProblems(BTreeMap<TrackId, (TrackId, BeforeProblem)>);

impl BeforeProblems {
    /// `now` に替え、変わった Track を返す。
    pub(super) fn replace(&mut self, now: Self) -> Vec<TrackId> {
        let ids: BTreeSet<&TrackId> = self.0.keys().chain(now.0.keys()).collect();
        let changed = ids
            .into_iter()
            .filter(|id| self.0.get(id) != now.0.get(id))
            .cloned()
            .collect();
        *self = now;
        changed
    }

    /// 前の Track を待つと出しているカードの札に、その Track の問題を書く。ほかのわけを出しているカードは変えない。
    pub(super) fn fill_cards(&self, cards: &mut [TrackCard]) {
        for card in cards {
            let (Some((before, problem)), Some(order)) =
                (self.0.get(&card.track.id), card.display.order.as_mut())
            else {
                continue;
            };
            let pending: Vec<&CardOrderTrack> = order.after.iter().filter(|t| !t.done).collect();
            let (Some(first), Some(found)) =
                (pending.first(), pending.iter().find(|t| &t.track == before))
            else {
                continue;
            };
            let plain = before_label(&first.title, "", pending.len() - 1);
            let Some(badge) = order.badge.as_mut() else {
                continue;
            };
            let Some(rest) = badge.label.strip_prefix(&plain) else {
                continue;
            };
            // 問題が片付くまでは「merge 後に自動で開始」と言わない。採用のことは残す。
            let rest = if rest == AFTER_MERGE { "" } else { rest };
            let problem = format!("（{}）", problem.label());
            badge.label = before_label(&found.title, &problem, pending.len() - 1) + rest;
            badge.tone = CardTone::Waiting;
        }
    }
}

const AFTER_MERGE: &str = "（merge 後に自動で開始）";

/// 自動の開始が失敗した札の頭。失敗の回数の札（`track_attempts.rs`）とまとめるときにも使う。
pub(super) const AUTO_FAILED: &str = "自動の開始に失敗";

/// 前の Track `title` のほか `rest` 件を待つと言う札の頭。
fn before_label(title: &str, problem: &str, rest: usize) -> String {
    let more = match rest {
        0 => String::new(),
        rest => format!("ほか{rest}件"),
    };
    format!("待ち：「{title}」{problem}{more}")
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

/// 自動の開始を待っているのに、採用されていないので始めないわけ。
pub(super) enum NotAdopted {
    /// Track が採用の列にない。Todo にすると始まる。
    Column,
    /// Track は採用の列にあるが、同じ Issue をつないだ、この題名の Track が Idea か Done にある。
    Other(String, Column),
}

impl NotAdopted {
    /// 空きか前の Track も待っているときの、言葉のあとに足すかっこ。`when` は待つものが済んだとき。
    fn after_wait(&self, when: &str) -> String {
        match self {
            Self::Column => format!("（Todo にすると、{when}自動で開始）"),
            Self::Other(..) => format!("（{}）", self.alone()),
        }
    }

    /// ほかに待つものがないときの言葉。
    pub(super) fn alone(&self) -> String {
        match self {
            Self::Column => "Todo にすると自動で開始".into(),
            Self::Other(title, Column::Done) => {
                format!("同じ Issue の「{title}」が Done にあるので始めない（しまうと自動で開始）")
            }
            Self::Other(title, _) => format!(
                "同じ Issue の「{title}」が Idea にあるので始めない（Todo にするか、しまうと自動で開始）"
            ),
        }
    }
}

/// 採用されていないので自動では始めないか。Issue がないもの、まだ取り込んでいないもの、終わった Track は
/// 別の話なので `None`。
pub(super) fn not_startable(track: &Track, state: &StoredState) -> Option<NotAdopted> {
    let issue = issue_of(track)?;
    if !pending_auto(track) || lane_lock::released(track) || adopted(track, state) {
        return None;
    }
    if !merge_queue::adopted_column(track.column) {
        return Some(NotAdopted::Column);
    }
    let links = |other: &Track| {
        other.links.iter().any(|link| {
            matches!(&link.item, TrackItem::Issue(item)
                if same_repo(item.repo(), issue.repo()) && item.number() == issue.number())
        })
    };
    let other = state.tracks.iter().find(|other| {
        other.archived_at.is_none()
            && other.project == track.project
            && !merge_queue::adopted_column(other.column)
            && links(other)
    })?;
    Some(NotAdopted::Other(other.title.clone(), other.column))
}

/// 前の Track か区画を待っているか、自動で始めたかのバッジ。`held` は、採用されていないので始めないわけ。
fn order_badge(
    track: &Track,
    after: &[CardOrderTrack],
    lane_waits: &[LaneHolder],
    held: Option<&NotAdopted>,
) -> Option<CardBadge> {
    if let Some(started) = track.auto_start.as_ref().and_then(|a| a.started.as_ref()) {
        return Some(match &started.error {
            Some(error) => badge(format!("{AUTO_FAILED}：{error}"), CardTone::Failed),
            None => badge("前の Track の merge 後に自動で開始", CardTone::Working),
        });
    }
    // Done に入った Track は、待っていても始めない。
    let auto = pending_auto(track) && !lane_lock::released(track);
    let pending: Vec<&CardOrderTrack> = after.iter().filter(|t| !t.done).collect();
    if let ([], [first, rest @ ..]) = (pending.as_slice(), lane_waits) {
        let mut label = format!(
            "区画 {} の空き待ち：「{}」が使用中",
            first.lane, first.title
        );
        if !rest.is_empty() {
            label.push_str(&format!("ほか{}件", rest.len()));
        }
        match held {
            Some(held) => label.push_str(&held.after_wait("空いたら")),
            None if auto => label.push_str("（空いたら自動で開始）"),
            None => {}
        }
        return Some(badge(label, CardTone::Idle));
    }
    if let (Some(held), []) = (held, pending.as_slice()) {
        return Some(badge(held.alone(), CardTone::Idle));
    }
    if after.is_empty() {
        return None;
    }
    Some(match (pending.as_slice(), auto) {
        ([], true) => badge(
            "前の Track が終わった・まもなく自動で開始",
            CardTone::Working,
        ),
        ([], false) => badge("前の Track は終わった", CardTone::Done),
        ([first, rest @ ..], auto) => {
            let mut label = before_label(&first.title, "", rest.len());
            match held {
                Some(held) => label.push_str(&held.after_wait("merge 後に")),
                None if auto => label.push_str(AFTER_MERGE),
                None => {}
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
        .map(|t| format!("「{}」", quoted(&t.title)))
        .collect();
    let body = track
        .auto_start
        .as_ref()
        .and_then(|auto| auto.prompt.clone())
        .or(harness_start)
        .unwrap_or_else(|| {
            format!(
                "{issue}（{}）を実装し、ブランチを push して Draft PR を作ってください。",
                quoted(&track.title)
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
        quoted(&track.title),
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

/// `asked` は、利用者が1件ずつ許可したか、bot が頼んだ Issue。なければ、つないだ最初の Issue で始める。
fn plan(track: &Track, state: &StoredState, asked: Option<WorkRef>) -> Option<Plan> {
    let Some(first) = issue_of(track) else {
        return Some(Plan::Fail(
            "Track に Issue がないので、作業フォルダを用意できない".into(),
        ));
    };
    let work = asked.or_else(|| work_of(track, state))?;
    let issue = match work.issue == first.number() && same_repo(&work.repo, first.repo()) {
        true => first.clone(),
        false => GitHubItem::new(work.repo.clone(), work.issue),
    };
    Some(Plan::Start { work, issue })
}

/// 作業を始める Issue の、保存の作業。まだ取り込んでいなければ `None`。
pub(super) fn work_of(track: &Track, state: &StoredState) -> Option<WorkRef> {
    let issue = issue_of(track)?;
    let work = state.works.iter().find(|w| {
        w.work.project == track.project
            && w.work.issue == issue.number()
            && same_repo(&w.work.repo, issue.repo())
    })?;
    Some(work.work.clone())
}

/// Deck がもう持っている、この Track の作業のセッション。あれば、新しく始めずにそこへ送る。
///
/// 待つ間に利用者が画面から始めて、いくつもあるときに前の会話を起こすと、同じ作業が2つ動く。動いているもの、新しいものの
/// 順に選ぶ（#1721）。許可や回答を待って止まったままのものは、動いているものに数えない。もう終わる Codex は選ばない。別の
/// Issue の作業の会話も選ばない（送ると、その作業の続きが頼まれなくなる。作業フォルダは Issue ごとなので、横で始めてよい。
/// #1794）。`only` に合わないものも選ばない。
fn live_work<'a>(
    runtime: &dyn AgentRuntime,
    state: &'a StoredState,
    track: &Track,
    work: &WorkRef,
    only: impl Fn(&AgentSession) -> bool,
) -> Option<&'a AgentSession> {
    let bound: HashSet<&SessionId> = state
        .bindings
        .iter()
        .filter(|b| match &b.target {
            BindingTarget::Track(id) => id == &track.id,
            BindingTarget::Work(w) => w == work,
            BindingTarget::Project(_) => false,
        })
        .map(|b| &b.session)
        .collect();
    let live = held_sessions(runtime);
    let other_issue = |s: &AgentSession| {
        let own = state.bindings.iter().filter(|b| b.session == s.id);
        let mut works = own.filter_map(|b| match &b.target {
            BindingTarget::Work(w) => Some(w),
            _ => None,
        });
        works.clone().next().is_some() && !works.any(|w| w == work)
    };
    let candidates = state.sessions.iter().filter(|s| {
        bound.contains(&s.id)
            && live.contains(&s.id)
            && s.role == Some(SessionRole::Work)
            && !is_ended(s.state)
            && !is_leaving(s)
            && !other_issue(s)
            && only(s)
    });
    candidates.max_by_key(|s| {
        let moving = matches!(s.state, SessionState::Queued | SessionState::Working);
        (moving, s.started_at)
    })
}

/// 自動の開始を1回試した結果。
enum Attempt {
    /// 始めたか、始められないと決まった。結果を Track に残す。
    Done(AutoStarted),
    /// 結果を残さずに待つ。次の回にもう一度見る。
    Wait(StartWait),
}

impl Service {
    /// 前の Track を待つ Track ごとの、前の Track の問題。`hidden` の会話は見ない。`inner` を持っていても呼べる。
    pub(super) fn before_problems(
        &self,
        state: &StoredState,
        hidden: &HashSet<SessionId>,
    ) -> BeforeProblems {
        let queued = lock(&self.start_queue).tracks();
        let left = lock(&self.left_tracks).clone();
        let failed_left = lock(&self.failed_left).clone();
        let problem = |before: &Track| {
            let ids = track_session_ids(before, &state.bindings);
            let shown = |s: &&AgentSession| ids.contains(&s.id) && !hidden.contains(&s.id);
            let sessions = state.sessions.iter().filter(shown);
            let sessions: Vec<&AgentSession> = sessions.collect();
            let moving = sessions
                .iter()
                .any(|s| matches!(s.state, SessionState::Working | SessionState::Queued));
            let idle = !moving && !queued.contains(&before.id);
            let open_pr = has_open_pr(before, state);
            let started = before.auto_start.as_ref().and_then(|a| a.started.as_ref());
            let failed = started.filter(|started| started.error.is_some());
            // 失敗のあとで、別に始めた会話があるか、PR が開いていれば、もう失敗ではない。
            let failed = failed.is_some_and(|failed| {
                let later = |s: &&AgentSession| s.started_at.is_some_and(|at| at >= failed.at);
                !sessions.iter().any(later) && !open_pr
            });
            let left = || {
                let listed = left.contains(&before.id) && before.column == Column::InProgress;
                // 別の会話が続いていれば、手が空いていても、失敗のままではない。
                let mut work = sessions
                    .iter()
                    .filter(|s| s.role == Some(SessionRole::Work));
                let failed = work.clone().any(|s| failed_left.contains(&s.id))
                    && work.all(|s| is_ended(s.state));
                // CI の落ちた PR は、直す会話がないので進まない。
                listed || (failed && !passing_pr(before, state))
            };
            if self.track_stopped(&before.id) {
                Some(BeforeProblem::Stopped)
            } else if failed && idle {
                Some(BeforeProblem::StartFailed)
            } else if asks_user(before, state, &sessions) {
                Some(BeforeProblem::Asking)
            } else if idle && left() {
                Some(BeforeProblem::Left)
            } else {
                None
            }
        };
        // 同じ前の Track を待つものが多くても、調べるのは1回。
        let mut known: BTreeMap<&TrackId, Option<BeforeProblem>> = BTreeMap::new();
        let tracks = state.tracks.iter();
        let waiting = tracks.filter(|t| !t.after.is_empty() && !lane_lock::released(t));
        let found = waiting.filter_map(|track| {
            let before = waited_tracks(track, state).into_iter();
            let problems = before.filter_map(|b| {
                let found = *known.entry(&b.id).or_insert_with(|| problem(b));
                Some((b.id.clone(), found?))
            });
            // 同じ問題なら、置いた順で先のもの。
            let worst = problems.min_by_key(|(_, problem)| *problem)?;
            Some((track.id.clone(), worst))
        });
        BeforeProblems(found.collect())
    }

    /// 前の Track がすべて終わった Track の作業のセッションを、自動で始める。定期の処理から呼ぶ。
    pub fn start_ready_tracks(&self) -> Result<(), StoreError> {
        self.settle_start_blocks()?;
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
        // ハーネスを読めない判断待ちのうち、もう当てはまらないものを閉じる（#296）。
        if let Err(error) = self.settle_harness_asks(&state) {
            eprintln!("deck-service: ハーネスを読めない判断待ちを見直せない: {error}");
        }
        // 企画の Claude のアカウントを使えない判断待ちのうち、直ったものを閉じる（#646）。
        if let Err(error) = self.settle_account_asks(&state) {
            eprintln!("deck-service: アカウントを使えない判断待ちを見直せない: {error}");
        }
        // 利用枠が戻ったかを1件ずつ試す間は、止まった会話の続きを、新しい作業より先に試す（#484）。
        self.deliver_queued(runtime.as_mut());
        self.start_round(runtime.as_mut())
    }

    /// 自動の開始を1件試す。待たせたら、わけを `round` に残す。`runtime` のロックを持ったまま呼ぶ。
    pub(super) fn try_auto_start(
        &self,
        runtime: &mut dyn AgentRuntime,
        round: &mut Round,
        id: &TrackId,
    ) -> Result<(), StoreError> {
        // 前の1件を始める間に、GitHub の取得が Done に動かしたり、同じ Issue の別の Track を作ったりすることが
        // ある（利用者の列の変更は `runtime` のロックを待つので、間に入らない）。
        let state = self.round_state(round)?;
        let pending = self.pending_starts(&state);
        let Some((track, wait)) = pending.into_iter().find(|(track, _)| &track.id == id) else {
            return Ok(());
        };
        if let Some(wait) = wait {
            round.wait(id, &track.project, wait);
            return Ok(());
        }
        let held = self.held_auto(&state, track);
        let asked = held.as_ref().map(|held| held.work.clone());
        let Some(plan) = plan(track, &state, asked) else {
            round.wait(id, &track.project, StartWait::NotAdopted);
            return Ok(());
        };
        // 待つ間に許しがなくなっていれば、始めずに聞く（`start_asks.rs`）。
        if let Some(held) = &held {
            if let Some(wait) = self.hold_unpermitted(held) {
                round.wait(id, &track.project, wait);
                return Ok(());
            }
            self.rebase_held(held);
        }
        let gate = match &plan {
            // 保護中のリポジトリの Track は始めず、解けたあとの回に見直す（#773）。
            Plan::Start { work, .. } => self.gate_wait(&work.repo),
            Plan::Fail(_) => None,
        };
        // 失敗が続いて止めている Track も始めない（#1052）。判断待ちが多い企画は、下回った次の回に始める。
        let attention = attention_held(&state).contains_key(&track.project)
            || self.held_by_pressure(round, &state, track)?;
        let hold = gate
            .or_else(|| self.track_stopped(id).then_some(StartWait::Failures))
            .or_else(|| attention.then_some(StartWait::Attention));
        let attempt = match hold {
            Some(wait) => Attempt::Wait(wait),
            None => self.auto_start(runtime, round, &state, track, plan)?,
        };
        match attempt {
            Attempt::Wait(wait) => round.wait(id, &track.project, wait),
            Attempt::Done(outcome) => {
                let session = outcome.session.clone();
                self.record_auto_start(id, outcome)?;
                if let Some(session) = session {
                    round.started += 1;
                    self.note_started(track, StartVia::Auto, &session);
                    self.note_unasked_auto(track, &session, ActState::Started);
                    if let Some(held) = &held {
                        self.note_started_overnight(held);
                    }
                }
            }
        }
        Ok(())
    }

    /// `runtime` のロックを持ったまま呼ぶ。企画が選んだハーネスを読めないときは始めず、判断待ちを出して待つ
    /// （組み込みに戻すか直したら、次の回に始める。#296）。
    fn auto_start(
        &self,
        runtime: &mut dyn AgentRuntime,
        round: &mut Round,
        state: &StoredState,
        track: &Track,
        plan: Plan,
    ) -> Result<Attempt, StoreError> {
        let now = self.clock.now();
        let (work, issue) = match plan {
            Plan::Start { work, issue } => (work, issue),
            Plan::Fail(error) => {
                return Ok(Attempt::Done(AutoStarted {
                    at: now,
                    session: None,
                    error: Some(error),
                }));
            }
        };
        // ぶつかりで待たせた作業の続きは、書ける会話がなければ、止まるように頼んだ Codex に渡す。
        let auto = track.auto_start.as_ref();
        let prompt = auto.and_then(|auto| auto.prompt.as_deref());
        let resumes = prompt.is_some_and(is_resume_prompt);
        let held = match resumes {
            true => self.held_by_overlap(&track.id),
            false => BTreeSet::new(),
        };
        let pick =
            |only: &dyn Fn(&AgentSession) -> bool| live_work(runtime, state, track, &work, only);
        let writer = resumes.then(|| pick(&|s| !reads_only(s))).flatten();
        let live = writer
            .or_else(|| pick(&|s| held.contains(&s.id)))
            .or_else(|| pick(&|_| true));
        // Codex は読むだけで、実装から PR までは任せられないので、その会話が終わるまで待つ（#2178）。止まるように頼んだ
        // Codex にも、並べただけで始めたと残すと、渡る前に終わったとき、もう始まらないので、すぐ渡せるまで待つ（#90）。
        if live.is_some_and(|s| {
            reads_only(s) && !(held.contains(&s.id) && self.codex_is_free(runtime, &s.id))
        }) {
            return Ok(Attempt::Wait(StartWait::SessionBusy));
        }
        // 上限は、時間のかかる確かめの前に見る。もうある会話へ送るものは止めない（#484）。
        if live.is_none() && self.over_cap(state, track) {
            lock(&self.start_queue).note_limit(&track.id, None);
            return Ok(Attempt::Wait(StartWait::ProjectCap));
        }
        // 端末に作業フォルダを用意できなかったら、少し待ってからやり直す（#877）。
        if lock(&self.start_queue).auto_folder_rests(&track.id, now) {
            return Ok(Attempt::Wait(StartWait::Folder));
        }
        let harness_start = match self.read_project_harness(&track.project)? {
            Ok(harness) => {
                harness.and_then(|h| h.harness.start_body(&issue.to_string(), &track.title))
            }
            Err(unreadable) => return Ok(self.hold_for_harness(&track.project, &unreadable)),
        };
        let attempt = self.start_track_work(
            runtime,
            round,
            state,
            track,
            (work, issue),
            harness_start,
            live,
        );
        let Attempt::Done(outcome) = attempt else {
            return Ok(attempt);
        };
        let error = outcome.error.as_deref();
        // 利用枠が戻る時刻を、bot の `deck_state` に出す（#683）。
        let back = error.and_then(super::claude_account::limit_refusal_until);
        lock(&self.start_queue).note_limit(&track.id, back);
        // 予算の決まり・アカウント・ホストの混雑など、待てば始められる断りなら、結果を残さずに待つ。
        if let Some((message, wait)) = error.and_then(|e| Some((e, wait_of_refusal(e)?))) {
            round.refused((track.project.clone(), None), wait, message);
            let retry = wait != StartWait::Folder
                || is_passing_folder_refusal(message)
                || lock(&self.start_queue).retry_auto_folder(&track.id, now);
            return Ok(match retry {
                true => Attempt::Wait(wait),
                false => Attempt::Done(outcome),
            });
        }
        // 起動のときに読み直したハーネスが、読んだあとに読めなくなっていたら、同じく待つ。
        if outcome.session.is_none()
            && let Err(unreadable) = self.read_project_harness(&track.project)?
        {
            return Ok(self.hold_for_harness(&track.project, &unreadable));
        }
        Ok(Attempt::Done(outcome))
    }

    /// ハーネスを読めないので始めずに待ち、判断待ちを出す。出せなくても Track は待ったままにする（次の
    /// 回に出し直す）。
    fn hold_for_harness(
        &self,
        project: &ProjectId,
        unreadable: &super::harness::Unreadable,
    ) -> Attempt {
        if let Err(error) = self.ask_harness_unreadable(project, unreadable) {
            eprintln!(
                "deck-service: 企画 {} のハーネスを読めない判断待ちを出せない: {error}",
                project.0
            );
        }
        Attempt::Wait(StartWait::Harness)
    }

    /// 自動で始める作業のセッションを始める（もう持っていれば、そこへ送る）。bot の停止か保護で始めなかったら待つ。
    #[allow(clippy::too_many_arguments)]
    fn start_track_work(
        &self,
        runtime: &mut dyn AgentRuntime,
        round: &Round,
        state: &StoredState,
        track: &Track,
        (work, issue): (WorkRef, GitHubItem),
        harness_start: Option<String>,
        live: Option<&AgentSession>,
    ) -> Attempt {
        let at = self.clock.now();
        let failed = |error: String| {
            Attempt::Done(AutoStarted {
                at,
                session: None,
                error: Some(error),
            })
        };
        let begun = |session: SessionId| {
            Attempt::Done(AutoStarted {
                at,
                session: Some(session),
                error: None,
            })
        };
        // bot の停止中か、リポジトリの保護中。始めていないので、解けたあとの回に見直す。
        let held = || Attempt::Wait(self.gate_wait(&work.repo).unwrap_or(StartWait::Paused));
        let prompt = start_prompt(track, state, &issue, harness_start);
        if let Some(session) = live {
            return match self.bot_send_to_session(
                runtime,
                &session.id,
                &prompt,
                std::slice::from_ref(&work.repo),
            ) {
                Ok(BotSent::Sent(_) | BotSent::Queued(_)) => {
                    self.assign_project_dot(&session.id, &track.project);
                    self.remember_decided(&session.id, &prompt, state, &work);
                    begun(session.id.clone())
                }
                Ok(BotSent::Held) => held(),
                // 届いていれば2回になるので、始め直さずに見てもらう。
                Ok(BotSent::Unconfirmed) => {
                    self.note_unasked_auto(track, &session.id, ActState::Unconfirmed);
                    failed(
                        "作業のセッションに頼んだが、届いたか分からない。会話を見て確かめる".into(),
                    )
                }
                // 終わり始めたか、戻している間。失敗と残すと、もう始まらない。
                Err(_) if session.provider == Provider::Codex => {
                    Attempt::Wait(StartWait::SessionBusy)
                }
                Err(error) => failed(format!("セッションに送れない: {}", error.message)),
            };
        }
        // 新しい会話は、混んでいるかつながらない端末には始めない。
        if let Some(wait) = round.full(&(track.project.clone(), None)) {
            return Attempt::Wait(wait);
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
                person: false,
                ahead: &[],
                continues: false,
            },
        ) {
            Ok(response) => {
                self.assign_project_dot(&response.session.id, &track.project);
                self.remember_decided(&response.session.id, &prompt, state, &work);
                begun(response.session.id)
            }
            // 始めようとしている間に止まったか、保護されたか、版の切り替えの準備に入った。
            Err(error) if is_put_off(&error.message) => {
                Attempt::Wait(wait_of_refusal(&error.message).unwrap_or(StartWait::Paused))
            }
            Err(_) if self.gate_wait(&work.repo).is_some() => held(),
            Err(error) => failed(error.message),
        }
    }

    /// 結果を Track に残す。読んだあとに設定が変わって、もう待っていなければ残さない。
    pub(super) fn record_auto_start(
        &self,
        id: &TrackId,
        outcome: AutoStarted,
    ) -> Result<(), StoreError> {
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
    use crate::service::quoted::TRICKY;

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
                ci_note: None,
                origin: None,
            }),
            updated_at: None,
        }
    }

    /// CI を読めない PR は、落ちていないとは数えない（#1346）。
    #[test]
    fn a_pr_with_unreadable_checks_is_not_passing() {
        let track = track("a", 1, Some(9));
        let mut state = StoredState {
            works: vec![work(1, Some((9, PrState::Open)))],
            ..StoredState::default()
        };
        assert!(passing_pr(&track, &state));
        state.works[0].pr.as_mut().unwrap().ci_note = Some(CiNote {
            kind: CiNoteKind::Unreadable,
            reason: None,
        });
        assert!(!passing_pr(&track, &state));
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

    fn ready_to_start(s: &StoredState) -> Vec<&Track> {
        let pending = pending_starts(s, &|_| false).into_iter();
        pending
            .filter(|(_, wait)| wait.is_none())
            .map(|(track, _)| track)
            .collect()
    }

    fn ids(s: &StoredState) -> Vec<String> {
        ready_to_start(s).iter().map(|t| t.id.0.clone()).collect()
    }

    /// 自動の開始を待つ設定。
    fn waiting() -> Option<AutoStart> {
        Some(AutoStart {
            prompt: None,
            started: None,
        })
    }

    /// 自動で始めた結果。
    fn begun() -> Option<AutoStart> {
        Some(AutoStart {
            prompt: None,
            started: Some(AutoStarted {
                at: at(),
                session: Some(SessionId("s".into())),
                error: None,
            }),
        })
    }

    /// 区画 `api` のリファクタの Issue から取り込んだ Track。
    fn refactor(id: &str, issue: u32) -> Track {
        let mut r = track(id, issue, None);
        r.tags = vec![Tag("refactor".into()), Tag("lane:api".into())];
        (r.lanes, r.auto_start) = lane_lock::from_labels(&r.tags);
        r
    }

    fn with_after_plain(
        state: &StoredState,
        before: &Track,
        request: &SetTrackAfterRequest,
    ) -> Result<Track, ApiError> {
        with_after(state, before, request, &Added::new())
    }

    fn badge_of(t: &Track, s: &StoredState) -> Option<String> {
        let order = card_order(t, s, &lane_lock::holders(s))?;
        order.badge.map(|b| b.label)
    }

    /// 採用していない Track は始めず、同じ区画の採用した Track を止めない（#845）。どちらも採用していれば、始める順に
    /// 試し、先に始まったほうが区画を取る（断られた Track は区画を取らない）。
    #[test]
    fn only_adopted_tracks_start_and_the_others_do_not_take_the_lane() {
        let works = || vec![work(1, None), work(2, None)];
        let mut a = track("a", 1, None);
        let mut b = track("b", 2, None);
        for t in [&mut a, &mut b] {
            t.lanes = vec!["api".into()];
            t.auto_start = waiting();
        }
        let both = state(vec![a.clone(), b.clone()], works());
        assert_eq!(ids(&both), ["a", "b"]);
        let mut begun = both;
        begun.bindings = vec![WorkBinding {
            target: BindingTarget::Track(a.id.clone()),
            session: SessionId("s".into()),
        }];
        let waits = pending_starts(&begun, &|_| false);
        assert_eq!(waits[1].1, Some(StartWait::Lane));
        for column in [Column::Idea, Column::Done] {
            a.column = column;
            let s = state(vec![a.clone(), b.clone()], works());
            assert_eq!(ids(&s), ["b"], "{column:?}");
        }
        // リファクタの Track も同じ。Idea の間は、区画も取っておかない。
        let mut r = refactor("r", 1);
        r.column = Column::Idea;
        let s = state(vec![r.clone(), b.clone()], works());
        assert!(lane_lock::holders(&s).first(&b.project, "api").is_none());
        assert_eq!(ids(&s), ["b"]);
        r.column = Column::Todo;
        let s = state(vec![r.clone(), b.clone()], works());
        assert_eq!(ids(&s), ["r"]);
        // まだ取り込んでいない Issue の Track も、区画を取らない。
        a.column = Column::Todo;
        assert_eq!(ids(&state(vec![a, b.clone()], vec![work(2, None)])), ["b"]);
        // Issue のない Track は、採用を見ずに失敗を残し、区画は取らない。
        let mut bare = track("n", 9, None);
        (bare.links, bare.column) = (vec![], Column::Idea);
        (bare.lanes, bare.auto_start) = (vec!["api".into()], waiting());
        assert_eq!(ids(&state(vec![bare, b], works())), ["b", "n"]);
    }

    /// 前の Track に置いたリファクタは、Idea にあっても待つ。利用者が置いた順番だから（Deck が足した分は、`lane_lock.rs` が
    /// `after` から外す。#1668）。
    #[test]
    fn a_refactor_placed_before_a_track_is_waited_for_even_in_idea() {
        let mut r = refactor("r", 1);
        let mut b = track("b", 2, None);
        b.lanes = vec!["api".into()];
        b.after = vec![r.id.clone()];
        b.auto_start = waiting();
        let works = || vec![work(1, None), work(2, None)];
        assert_eq!(ids(&state(vec![r.clone(), b.clone()], works())), ["r"]);

        r.column = Column::Idea;
        let s = state(vec![r.clone(), b.clone()], works());
        assert!(ids(&s).is_empty());
        let label = badge_of(&b, &s).unwrap();
        assert!(label.starts_with("待ち：「Track r」"), "{label}");
        // 順番に置いていなければ、Idea のリファクタは区画を取らないので、始める。
        let mut free = b.clone();
        free.after = vec![];
        assert_eq!(ids(&state(vec![r.clone(), free], works())), ["b"]);

        // 作業中か Preview のものは、Deck が始めていなくても、外で進めているので待つ。
        for (column, auto) in [
            (Column::InProgress, None),
            (Column::Preview, None),
            (Column::InProgress, waiting()),
        ] {
            let mut outside = r.clone();
            (outside.column, outside.auto_start) = (column, auto.clone());
            let s = state(vec![outside, b.clone()], works());
            assert!(!ids(&s).contains(&"b".to_string()), "{column:?} {auto:?}");
            let label = badge_of(&b, &s).unwrap();
            assert!(label.starts_with("待ち：「Track r」"), "{label}");
        }
        // 自動の開始を外したリファクタも同じ。
        r.column = Column::Todo;
        r.auto_start = None;
        assert!(ids(&state(vec![r.clone(), b.clone()], works())).is_empty());
        // もう始めたリファクタは、Idea に戻っても Done に入るまで待つ。
        r.column = Column::Idea;
        r.auto_start = begun();
        let s = state(vec![r.clone(), b.clone()], works());
        assert!(ids(&s).is_empty());
        let label = badge_of(&b, &s).unwrap();
        assert!(label.starts_with("待ち：「Track r」"), "{label}");
        r.column = Column::Done;
        assert_eq!(ids(&state(vec![r, b.clone()], works())), ["b"]);
        // Done に入った（区画を手放した）リファクタは、終わった前の Track として出す。
        let mut done = refactor("r", 1);
        done.column = Column::Done;
        let s = state(vec![done, b.clone()], works());
        let order = card_order(&b, &s, &lane_lock::holders(&s)).unwrap();
        assert!(order.after[0].done);
        // 別の区画のリファクタは予約と関係なく、利用者が前に置いたものなので、Idea でも待つ。
        let mut other = refactor("r", 1);
        (other.lanes, other.column) = (vec!["web".into()], Column::Idea);
        assert!(ids(&state(vec![other, b.clone()], works())).is_empty());

        // リファクタでない Track は、利用者が前に置いたものなので、Idea でも待つ。
        let mut plain = track("r", 1, None);
        plain.lanes = vec!["api".into()];
        plain.column = Column::Idea;
        assert!(ids(&state(vec![plain, b], works())).is_empty());
    }

    /// 一度始めた Track が、同じ区画の始めていないリファクタを前の Track に持っても、両方は止まらない（#845）。
    #[test]
    fn a_started_track_does_not_wait_for_a_reservation_of_its_own_lane() {
        let r = refactor("r", 1);
        let mut b = track("b", 2, None);
        b.lanes = vec!["api".into()];
        b.after = vec![r.id.clone()];
        b.auto_start = waiting();
        let mut s = state(vec![r, b], vec![work(1, None), work(2, None)]);
        s.bindings = vec![WorkBinding {
            target: BindingTarget::Track(TrackId("b".into())),
            session: SessionId("s".into()),
        }];
        assert_eq!(ids(&s), ["b"]);
        // 外で進めているリファクタは `b` を待たずに終わるので、待つ。
        (s.tracks[0].column, s.tracks[0].auto_start) = (Column::InProgress, None);
        assert!(ids(&s).is_empty());
        // 自動の開始を待つものは、作業中や Preview の列でも Deck がこれから始めるので、待たない（#2205）。
        for column in [Column::InProgress, Column::Preview] {
            (s.tracks[0].column, s.tracks[0].auto_start) = (column, waiting());
            assert_eq!(ids(&s), ["b"], "{column:?}");
        }
    }

    /// 採用していないので始めないことを、カードに出す（#845）。
    #[test]
    fn the_card_says_that_an_unadopted_track_does_not_start() {
        let works = || vec![work(1, None), work(2, None)];
        let mut a = track("a", 1, None);
        a.lanes = vec!["api".into()];
        a.auto_start = begun();
        let mut b = track("b", 2, None);
        b.lanes = vec!["api".into()];
        b.auto_start = waiting();
        b.column = Column::Idea;
        let s = state(vec![a.clone(), b.clone()], works());
        assert_eq!(
            badge_of(&b, &s).unwrap(),
            "区画 api の空き待ち：「Track a」が使用中（Todo にすると、空いたら自動で開始）"
        );
        b.after = vec![a.id.clone()];
        let s = state(vec![a.clone(), b.clone()], works());
        assert_eq!(
            badge_of(&b, &s).unwrap(),
            "待ち：「Track a」（Todo にすると、merge 後に自動で開始）"
        );
        a.column = Column::Done;
        for after in [vec![a.id.clone()], vec![]] {
            b.after = after;
            let s = state(vec![a.clone(), b.clone()], works());
            assert_eq!(badge_of(&b, &s).unwrap(), "Todo にすると自動で開始");
        }

        // 同じ Issue をつないだ別の Track が採用されていないとき。
        b.column = Column::Todo;
        let mut twin = track("twin", 2, None);
        twin.column = Column::Idea;
        let s = state(vec![b.clone(), twin.clone()], works());
        assert!(ids(&s).is_empty());
        assert_eq!(
            badge_of(&b, &s).unwrap(),
            "同じ Issue の「Track twin」が Idea にあるので始めない（Todo にするか、しまうと自動で開始）"
        );
        twin.column = Column::Done;
        let s = state(vec![b.clone(), twin], works());
        assert!(ids(&s).is_empty());
        assert_eq!(
            badge_of(&b, &s).unwrap(),
            "同じ Issue の「Track twin」が Done にあるので始めない（しまうと自動で開始）"
        );

        // Done に入った Track には、始めるとも始めないとも出さない。
        b.column = Column::Done;
        assert_eq!(badge_of(&b, &state(vec![b.clone()], works())), None);
        b.after = vec![a.id.clone()];
        let s = state(vec![a, b.clone()], works());
        assert_eq!(badge_of(&b, &s).unwrap(), "前の Track は終わった");
    }

    #[test]
    fn after_rejects_self_cycles_and_archived_tracks() {
        let a = track("a", 1, None);
        let mut b = track("b", 2, None);
        b.after = vec![a.id.clone()];
        let mut archived = track("x", 3, None);
        archived.archived_at = Some(at());
        let s = state(vec![a.clone(), b.clone(), archived], vec![]);

        assert!(with_after_plain(&s, &a, &request(&["a"], false)).is_err());
        // b は a の後なので、a を b の後に置くと輪になる。
        let cycle = with_after_plain(&s, &a, &request(&["b"], false)).unwrap_err();
        assert!(cycle.message.contains("輪"), "{}", cycle.message);
        assert!(with_after_plain(&s, &a, &request(&["x"], false)).is_err());
        assert_eq!(
            with_after_plain(&s, &a, &request(&["nope"], false))
                .unwrap_err()
                .kind,
            ApiErrorKind::NotFound
        );
        assert!(with_after_plain(&s, &a, &request(&[], true)).is_err());

        let set = with_after_plain(&s, &b, &request(&["a", "a"], true)).unwrap();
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
        let set = with_after_plain(&s, &b, &again).unwrap();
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
        let tracks = vec![a.clone(), b.clone(), c.clone(), plain];
        let c_work = || work(3, None);
        let half = state(tracks.clone(), vec![merged(1), open(2), c_work()]);
        assert!(ids(&half).is_empty());
        let both = state(tracks.clone(), vec![merged(1), merged(2), c_work()]);
        assert_eq!(ids(&both), ["c"]);

        // しまった前の Track は待たない。
        let mut archived_b = b.clone();
        archived_b.archived_at = Some(at());
        let tracks2 = vec![a.clone(), archived_b, c.clone()];
        assert_eq!(ids(&state(tracks2, vec![merged(1), c_work()])), ["c"]);

        // 始めたあとは、もう一度は始めない。
        let mut started = c.clone();
        started.auto_start.as_mut().unwrap().started = Some(AutoStarted {
            at: at(),
            session: Some(SessionId("s".into())),
            error: None,
        });
        let works = vec![merged(1), merged(2), c_work()];
        assert!(ids(&state(vec![a, b, started], works)).is_empty());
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
        let merged = || vec![work(1, Some((10, PrState::Merged))), work(2, None)];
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
        assert!(plan(&t, &state(vec![], vec![]), None).is_none());
        assert!(matches!(
            plan(&t, &state(vec![], vec![work(1, None)]), None),
            Some(Plan::Start { .. })
        ));
        let mut no_issue = t.clone();
        no_issue.links.clear();
        assert!(matches!(
            plan(&no_issue, &state(vec![], vec![]), None),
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

    /// 題の中のかっこと改行では、始めるときの指示の囲みを閉じられない（#1659）。
    #[test]
    fn titles_cannot_break_out_of_the_first_prompt() {
        let (tricky, shown) = TRICKY;
        let mut a = track("a", 1, None);
        a.title = tricky.into();
        let mut b = track("b", 2, None);
        b.title = tricky.into();
        b.after = vec![a.id.clone()];
        let s = state(vec![a, b.clone()], vec![]);
        let issue = GitHubItem::new(repo(), IssueNumber(2));
        let text = start_prompt(&b, &s, &issue, None);
        for part in [
            format!("前の Track 「{shown}」が終わった"),
            format!("、Track「{shown}」の作業を始めます"),
            format!("o/r#2（{shown}）を実装し"),
        ] {
            assert!(text.contains(&part), "{part}: {text}");
        }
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
        for pr in [PrState::Merged, PrState::Closed] {
            let works = vec![work(1, Some((10, pr))), work(2, None)];
            let s = state(vec![a.clone(), b.clone()], works);
            assert!(ids(&s).is_empty(), "PR の {pr:?} では始めない");
            let order = card_order(&b, &s, &lane_lock::holders(&s)).unwrap();
            assert!(
                !order.after[0].done,
                "区画を持つ前の Track はまだ終わっていない: {pr:?}"
            );
        }
        let closed = vec![work(1, Some((10, PrState::Closed))), work(2, None)];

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

        let busy = state(
            vec![a.clone(), r.clone()],
            vec![work(1, Some((10, PrState::Open))), work(2, None)],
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
            vec![work(1, Some((10, PrState::Merged))), work(2, None)],
        );
        assert!(ids(&merged).is_empty(), "Done に入るまで待つ");
        a.column = Column::Done;
        let free = state(
            vec![a, r.clone()],
            vec![work(1, Some((10, PrState::Merged))), work(2, None)],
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
