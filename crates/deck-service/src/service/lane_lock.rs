//! 区画のロック。同じ区画を触る作業を、同時に1つだけ走らせる。
//!
//! - Track は作業で触る区画（[`Track::lanes`]、企画のリポジトリの区画の表にある名前）を持つ。
//!   統括の dot が `create_track` か `start_track_session` で書く。
//! - 作業を始めた Track（Deck が作業のセッションを紐づけたか、自動で始めた）は、終わるまで自分の区画を
//!   持つ。終わったとは、Track が Done の列に入ったか、しまったこと。PR の merge・close では外さない。
//!   型だけの契約 PR のように途中で1本目の PR を merge しても、実装が続くあいだは区画を持つ（#50）。
//!   Done へは Deck が Issue と PR の状態から動かす（`tracks/done.rs`）。手で Done から出した Track
//!   （`done:manual` の印）は Done の列にないので、また区画を持つ。
//! - 区画はどれも同時に1つの Track だけが持てる。共有の区画（`api`、`store.schema`、`docs`、`ci`）も同じ。
//!   同じ区画を2つの Track が持っているとき（区画を書く前に両方を始めた、など）は、先に作った Track を
//!   持ち主とする。
//! - リファクタの Track（`refactor` のラベル）は、始める前から区画を取っておく（予約）。取っておくのは、
//!   採用されていて自動の開始を待っている間と、作業中・Preview の列にある間（Deck の外で進めている）だけ
//!   （#845）。始めた Track があれば、予約より先に持ち主になる。
//! - 持ち主は、区画ごとではなく、企画の全部を1本の列に並べて決める（[`Holders`]）。予約どうしと、予約が前の Track に
//!   待つ Track との順番が食い違って、両方が止まらないようにする（#1668）。
//! - dot が作業を始めるとき、区画がほかの Track に持たれていれば始めない。持ち主の Track を前の Track
//!   （[`Track::after`]）にして、自動で始める設定（[`Track::auto_start`]）にする（[`Service::claim_lanes`]）。足した
//!   前の Track は控え（`start_waits.rs`）に残し、待たなくてよくなれば外す（[`Service::drop_stale_lane_waits`]）。
//!   持ち主と互いに待つ形になるときは、待っても両方が止まるので、待たせずに断る（[`mutual_waits`]、#1808）。利用者が
//!   置いた順番が逆になるときと、足した区画のせいで前の Track が自分を待つことになるとき（[`overtaken`]）も断る（#2205）。
//! - 自動で始めるときも、区画が空いているかを確かめる（`track_order.rs` の `pending_starts`）。区画を
//!   待っている前の Track は、Done の列に入れば終わったものとする（PR が merge されていなくても）。
//! - ロックは保存しない。読むたびに Track・紐づけ・作業から計算する。

use std::collections::{HashMap, HashSet};

use deck_api::*;
use deck_store::{StoreError, StoredState};
use serde_json::{Value, json};

use super::quoted::quoted;
use super::start_waits::Added;
use super::track_order::NotAdopted;
use super::{Service, conflict, invalid, lock, merge_queue, track_order};

/// 1つの Track に書ける区画の数の上限。
pub(super) const MAX_LANES: usize = 8;

/// 区画の名前の長さの上限（文字）。
const MAX_LANE_CHARS: usize = 40;

/// 区画の名前をそろえる（前後の空白を除き、小文字にし、重なりを除く）。名前に使えるのは英小文字・数字と
/// `_` `.` `-` だけ。
pub(super) fn checked_lanes(lanes: &[String]) -> Result<Vec<String>, ApiError> {
    let mut checked: Vec<String> = Vec::new();
    for lane in lanes {
        let lane = lane.trim().to_ascii_lowercase();
        let allowed = |c: char| c.is_ascii_alphanumeric() || matches!(c, '_' | '.' | '-');
        if lane.is_empty() || lane.chars().count() > MAX_LANE_CHARS || !lane.chars().all(allowed) {
            return Err(invalid(format!(
                "区画の名前「{lane}」は、英小文字・数字と _ . - の {MAX_LANE_CHARS} 文字までで書く"
            )));
        }
        if !checked.contains(&lane) {
            checked.push(lane);
        }
    }
    if checked.len() > MAX_LANES {
        return Err(invalid(format!("区画は {MAX_LANES} 個まで")));
    }
    Ok(checked)
}

/// Track が区画を手放したか。しまったか、Done の列にある。
pub(super) fn released(track: &Track) -> bool {
    track.archived_at.is_some() || track.column == Column::Done
}

/// 作業を始めたか。自動で始めたか、作業のセッションが紐づいている。一覧から消えたセッションの紐づけも
/// 始めたものとする（ロックを早く外して、同じ区画の作業を重ねないため）。
fn started(track: &Track, state: &StoredState) -> bool {
    let auto = track
        .auto_start
        .as_ref()
        .and_then(|auto| auto.started.as_ref())
        .is_some_and(|started| started.session.is_some());
    auto || state.bindings.iter().any(|binding| {
        matches!(&binding.target, BindingTarget::Track(id) if id == &track.id)
            && state
                .sessions
                .iter()
                .find(|s| s.id == binding.session)
                .is_none_or(|s| s.role == Some(SessionRole::Work))
    })
}

/// リファクタの Issue に付けるラベル。このラベルの Track は、採用されると、始める前から区画を取っておく。
pub(super) const REFACTOR_TAG: &str = "refactor";

/// Issue のラベルで区画を書くときの前置き（`lane:dot` なら区画 `dot`）。
const LANE_TAG_PREFIX: &str = "lane:";

/// リファクタの Track を自動で始めるときの指示。Issue の本文に、区画・理由・決まりが書いてある。
pub(super) const REFACTOR_PROMPT: &str = "この Track の Issue に書いた区画のリファクタをしてください。\
     決まり：動きを変えない。リポジトリの検査（CI と同じもの）が通る。区画の外のファイルは触らない。\
     区画のファイルを分けたり動かしたりしたときは、リポジトリの区画の表（`docs/lanes.md`）の、この区画の行も直してください（この行は区画の外でも直してよい）。";

/// リファクタの Track か。採用されている間は区画を取っておくので、ほかの Track はその区画で待つ。
fn refactor(track: &Track) -> bool {
    track.tags.iter().any(|tag| tag.0 == REFACTOR_TAG)
}

/// Issue のラベル（Track のタグ）に書いた区画。`lane:` で始まるラベルの残りを区画の名前とし、使えない
/// 名前は除く。
pub(super) fn lanes_from_tags(tags: &[Tag]) -> Vec<String> {
    let named: Vec<String> = tags
        .iter()
        .filter_map(|tag| tag.0.strip_prefix(LANE_TAG_PREFIX))
        .filter(|lane| checked_lanes(&[(*lane).to_owned()]).is_ok())
        .map(str::to_owned)
        .take(MAX_LANES)
        .collect();
    checked_lanes(&named).unwrap_or_default()
}

/// 取り込んだ Issue から作る Track の区画と自動の開始。リファクタの Issue（`refactor` と `lane:…` の
/// ラベル）なら、採用されたあと、区画が空きしだい自動で始める。
pub(super) fn from_labels(tags: &[Tag]) -> (Vec<String>, Option<AutoStart>) {
    let lanes = lanes_from_tags(tags);
    let auto_start =
        (!lanes.is_empty() && tags.iter().any(|tag| tag.0 == REFACTOR_TAG)).then(|| AutoStart {
            prompt: Some(REFACTOR_PROMPT.to_owned()),
            started: None,
        });
    (lanes, auto_start)
}

/// 「作業中」か Preview の列にあった、Deck が始めていない Track を、利用者が Todo に戻した印。前に置かれたこの Track を
/// 待っていた続きは、待たせたままにする（#2205）。列を書き換えるところ（`tracks/done.rs` の `mark_manual_move`）で付け外しする。
pub(super) const LEFT_OUTSIDE_TAG: &str = "outside:left";

/// 列を `before` から変えた `track` の、[`LEFT_OUTSIDE_TAG`] を直す。
pub(super) fn mark_left_outside(before: Column, track: &mut Track) {
    let was_outside = matches!(before, Column::InProgress | Column::Preview);
    if track.column != Column::Todo {
        track.tags.retain(|tag| tag.0 != LEFT_OUTSIDE_TAG);
    } else if was_outside
        && !track_order::pending_auto(track)
        && !track.tags.iter().any(|tag| tag.0 == LEFT_OUTSIDE_TAG)
    {
        track.tags.push(Tag(LEFT_OUTSIDE_TAG.to_owned()));
    }
}

/// 外で進めていたのを Todo に戻した Track か。自動の開始を付けたら、Deck が始める作業になるので数えない（数えると、
/// この Track は区画を、続きはこの Track を待って、両方が止まる）。
fn left_outside(track: &Track) -> bool {
    !track_order::pending_auto(track) && track.tags.iter().any(|tag| tag.0 == LEFT_OUTSIDE_TAG)
}

/// Deck がまだ始めていないリファクタの Track が、区画を取っておくか（#845）。
///
/// - 採用されていて、自動の開始を待っている間。始まらない Track が区画をふさがないように、始める条件
///   （`track_order.rs` の `pending_starts`）と同じ採用の判定で見る。
/// - 作業中か Preview の列にあり、自動の開始を待っていない間（[`outside`]）。Deck の外で進めているので、同じ区画の作業を重ねない。開いた PR では
///   見ない（公開のリポジトリでは、だれの PR でも Issue につながる）。
fn reserving(track: &Track, state: &StoredState) -> bool {
    refactor(track)
        && (outside(track)
            || (track_order::pending_auto(track) && track_order::adopted(track, state)))
}

/// Deck が始めていない Track を、外で進めているか。「作業中」か Preview の列にあっても、自動の開始を待つものは、Deck が
/// これから始めるので、まだ始まっていないものとして数える（#2205）。
///
/// Preview も同じにする。Preview の Track が Done に入るのは Issue が閉じたときなので、PR が merge されずに閉じた、`Refs` の
/// PR だけが merge された、などでは列に残る。外で進めていると数えると、後ろの作業はそれを、それは区画を待って止まる。
fn outside(track: &Track) -> bool {
    matches!(track.column, Column::InProgress | Column::Preview)
        && !track_order::pending_auto(track)
}

fn share_lane(a: &Track, b: &Track) -> bool {
    a.project == b.project && a.lanes.iter().any(|lane| b.lanes.contains(lane))
}

/// `before` が `track` と同じ区画のまだ始めていない Track で、`track` の前の Track になっていても待たなくて
/// よいか（#845）。`track` がもう作業を始めているとき、`before` は `track` が区画を手放すまで始まらないので、待つと
/// 両方が止まる。リファクタの予約のほか、利用者が前に置いたふつうの Track も同じで、`track` の PR が先に merge される
/// （#1808）。外で進めている `before`（[`outside`]）は `track` を待たずに終わるので、待つ。外で進めていたのを Todo に戻した
/// `before`（[`left_outside`]）も、`track` が続きを待っているなら、待たせたままにする（#2205）。
///
/// `track` をまだ始めていなければ、前に置いたものは待つ。区画がふさがっていて Deck が足した前の Track は、待たなくて
/// よくなれば `after` から外れる（[`Service::drop_stale_lane_waits`]）。残っているものは利用者が置いた順番なので、Idea の
/// リファクタでも待つ（#1668）。
pub(super) fn passes_reservation(track: &Track, before: &Track, state: &StoredState) -> bool {
    !released(before)
        && share_lane(before, track)
        && !started(before, state)
        && started(track, state)
        && !outside(before)
        && !(track_order::pending_auto(track) && left_outside(before))
}

/// Deck が足した前の Track `added` のうち、`track` がもう待たなくてよいもの（#1668）。
///
/// - 重なる区画を、今は持っていない（なくなった、手放した、Idea に戻った、区画かラベルが変わった）。
/// - `track` が作業を始めた。まだ始まっていない予約は、`track` のあとになる。
/// - 前の Track の順番が輪になっている（あとから利用者が置いた順番のほうを残す）。
fn stale_waits(state: &StoredState, track: &Track, added: &[TrackId]) -> Vec<TrackId> {
    let begun = started(track, state);
    let needed = |id: &TrackId| {
        state.tracks.iter().any(|other| {
            &other.id == id
                && holding(other, state)
                && share_lane(other, track)
                && (!begun || first_group(other, state))
        }) && !track_order::reaches(state, id, &track.id, &Added::new())
    };
    added.iter().filter(|id| !needed(id)).cloned().collect()
}

/// 利用者が前の Track を書き直した `track` の、Deck が足した分として残すもの。画面は保存のたびに全部を送り直すので、
/// `before`（書き直す前）との差で見る。新しく足したものと、名指しした `named` は、利用者が置いた順番になる。自動の開始を
/// 外したときは、足した分を `after` からも外す。
pub(super) fn still_added(
    added: &Added,
    before: &Track,
    track: &mut Track,
    named: Option<&TrackId>,
) -> Vec<TrackId> {
    let mut added = added.get(&track.id).cloned().unwrap_or_default();
    added.retain(|id| before.after.contains(id) && named != Some(id));
    if track.auto_start.is_none() {
        track.after.retain(|id| !added.contains(id));
    }
    added.retain(|id| track.after.contains(id));
    added
}

/// Track が今、自分の区画を持っているか。作業を始めた Track と、予約しているリファクタの Track。
fn holding(track: &Track, state: &StoredState) -> bool {
    !track.lanes.is_empty()
        && !released(track)
        && (started(track, state) || reserving(track, state))
}

/// もう進んでいるか。始めたものと、外で進めているもの。まだ始めていない予約より先に区画を使う。
fn first_group(track: &Track, state: &StoredState) -> bool {
    started(track, state) || outside(track)
}

/// 区画を持つ Track の列。前にあるものほど先に区画を使う。
///
/// 並びは、始めたもの、外で進めているもの（[`outside`]）、まだ始めていない予約の順で、組の中は作った順。古いリファクタを
/// あとから採用しても「作業中」に動かしても、もう動いている作業から区画を取らない（#845）。始めたあとで区画を足して待って
/// いるもの（自動の開始を待つもの）は、組の後ろに並べ、足した区画で動いている作業を追い越さない。
#[derive(Debug)]
pub(super) struct Holders<'a> {
    line: Vec<&'a Track>,
    /// 列の前のほうにある、もう進んでいるもの（[`first_group`]）の数。
    going: usize,
    /// Track の順番（列の何番目か）。どの区画でも、これより前の持ち主だけを待つ。予約が前の Track に（いくつか先まで
    /// たどって）待っている Track は、その予約と同じ番になる。そうしないと、予約はその Track を、その Track は予約した
    /// 区画を待って、両方が止まる（#1668）。もう進んでいるものが待っている Track は、どの予約よりも先になる。
    ranks: HashMap<&'a TrackId, usize>,
}

impl<'a> Holders<'a> {
    /// 企画の区画の、いちばん前の持ち主。
    pub(super) fn first(&self, project: &ProjectId, lane: &str) -> Option<&'a Track> {
        let mut line = self.line.iter().copied();
        line.find(|t| &t.project == project && t.lanes.iter().any(|l| l == lane))
    }

    /// `track` の区画 `lane` を、`track` より先に使う持ち主（列の順）。番で決めるのは、もう持っている区画だけ。
    /// 頼みで新しく足す区画は、そこで進んでいる作業があれば、番が前でも待つ。
    fn ahead(&self, track: &Track, lane: &str) -> Vec<&'a Track> {
        let own = self.line.iter().find(|holder| holder.id == track.id);
        let new = own.is_some_and(|own| !own.lanes.iter().any(|l| l == lane));
        let rank = self.ranks.get(&track.id).copied();
        let rank = rank.unwrap_or(self.line.len());
        let rank = if new { rank.max(self.going) } else { rank };
        let ahead = self.line.iter().copied().take(rank);
        ahead
            .filter(|t| t.project == track.project && t.lanes.iter().any(|l| l == lane))
            .take_while(|t| t.id != track.id)
            .collect()
    }
}

/// 今の持ち主の列を求める。
pub(super) fn holders(state: &StoredState) -> Holders<'_> {
    let mut line: Vec<&Track> = state.tracks.iter().filter(|t| holding(t, state)).collect();
    line.sort_by_cached_key(|t| {
        let group = (
            !started(t, state),
            !outside(t),
            track_order::pending_auto(t),
        );
        (group, t.created_at, t.id.0.clone())
    });
    let going = line.iter().take_while(|t| first_group(t, state)).count();
    let own = line.iter().take(going).enumerate();
    let mut ranks: HashMap<&TrackId, usize> = own.map(|(rank, t)| (&t.id, rank)).collect();
    for (place, holder) in line.iter().enumerate() {
        // 進んでいるものは飛ばさせないので、それが待つ Track も、進んでいるもののすぐ後ろまで。
        let rank = place.max(going);
        ranks.entry(&holder.id).or_insert(rank);
        // 前のものから順にたどるので、先に付いた番のほうが前。
        let mut seen: HashSet<&TrackId> = HashSet::new();
        let mut stack = vec![*holder];
        while let Some(track) = stack.pop() {
            for before in track_order::waited_tracks(track, state) {
                if seen.insert(&before.id) {
                    ranks.entry(&before.id).or_insert(rank);
                    stack.push(before);
                }
            }
        }
    }
    Holders { line, going, ranks }
}

/// `track` の区画のうち、先に使うほかの Track が持っているもの（区画の順。区画ごとに、いちばん前の1つ）。
pub(super) fn blockers(track: &Track, holders: &Holders<'_>) -> Vec<LaneHolder> {
    let first = |lane: &String| {
        let holder = *holders.ahead(track, lane).first()?;
        Some(LaneHolder {
            lane: lane.clone(),
            track: holder.id.clone(),
            title: holder.title.clone(),
        })
    };
    track.lanes.iter().filter_map(first).collect()
}

/// `track` の作業を始める頼みが、区画がふさがっていて待つことになるか。`lanes` は、頼みに書いた区画（書いていなければ、
/// Track の区画のまま）。
pub(super) fn busy(state: &StoredState, track: &Track, lanes: Option<&[String]>) -> bool {
    let mut asked = track.clone();
    if let Some(lanes) = lanes {
        asked.lanes = lanes.to_vec();
    }
    !blockers(&asked, &holders(state)).is_empty()
}

/// 利用者が `track` の前に置いた Track（`before` から書き直したもの）のうち、置いても待たないもの（[`passes_reservation`]）が
/// あれば、そのわけ。始めたあとに置いた順番や自動の開始は、待たないと、利用者が決めたことの逆に進む（#1808）。画面は全部を
/// 送り直すので、前からある順番だけなら断らない。
pub(super) fn unkept_order(
    state: &StoredState,
    before: &Track,
    track: &Track,
) -> Result<(), ApiError> {
    let starts = track_order::pending_auto(track) && !track_order::pending_auto(before);
    let new = |other: &&Track| {
        track.after.contains(&other.id) && (starts || !before.after.contains(&other.id))
    };
    let mut placed = state.tracks.iter().filter(new);
    match placed.find(|other| passes_reservation(track, other, state)) {
        None => Ok(()),
        Some(other) => Err(conflict(format!(
            "この Track はもう始めていて、同じ区画の「{title}」はまだ始まっていないので、後ろに置いても待たない（「{title}」は、この Track が区画を手放すまで自動では始まらない）。「{title}」を先に進めるなら、画面から始めてから置く。待たせなくてよければ、前の Track から外す",
            title = other.title
        ))),
    }
}

/// `track` の作業を始める頼みが、区画を使っている Track と互いに待つ形になる（[`mutual_waits`]）、利用者が置いた順番が
/// 逆になる、または前の Track が足した区画のせいで `track` を待つことになる（[`overtaken`]）なら断る。利用者に承認を聞く前
/// にも見る。
pub(super) fn refuse_mutual(
    state: &StoredState,
    track: &Track,
    lanes: Option<&[String]>,
) -> Result<(), ApiError> {
    claim(state, track, lanes, None).map(drop)
}

/// 頼みの区画を書いた Track。区画がふさがっていれば、持ち主を前の Track に足して自動の開始（指示は空）を付け、その持ち主と、
/// 足した前の Track も返す。互いに待つ形になるか、利用者が置いた順番を逆にするなら断る。区画がふさがっていなくても、足した
/// 区画のせいで前の Track が自分を待つことになるなら断る。
///
/// `added` は、Deck が足した前の Track の控え。手放す区画を待つためのものは、次の見回りで外れるので、確かめるときは数えない
/// （[`stale_waits`]）。返す Track からは外さない。ここで外すと、前から待っていた頼みの番が来たことになり、この開始で
/// 済んだものとして消える（`start_queue.rs`）。
///
/// `added` が `None`（承認を聞く前の確かめ）は控えを読まないので、手放す区画だけを共にする前の Track を、足した分とみなす。
/// 利用者が置いたものなら、待ちに入れるときに控えを見て断る。
fn claim(
    state: &StoredState,
    asked: &Track,
    lanes: Option<&[String]>,
    added: Option<&[TrackId]>,
) -> Result<(Track, Vec<LaneHolder>, Vec<TrackId>), ApiError> {
    let mut track = asked.clone();
    if let Some(lanes) = lanes {
        track.lanes = lanes.to_vec();
    }
    let dropped_only = |id: &&TrackId| {
        let found = state.tracks.iter().find(|before| &before.id == *id);
        found.is_some_and(|before| share_lane(before, asked) && !share_lane(before, &track))
    };
    let added: Vec<TrackId> = match added {
        Some(added) => added.to_vec(),
        None => asked.after.iter().filter(dropped_only).cloned().collect(),
    };
    let stale = stale_waits(&replaced(state, &track), &track, &added);
    // 確かめに使う、もう待たない前の Track を外したもの。
    let pruned = |track: &Track| {
        let mut track = track.clone();
        track.after.retain(|id| !stale.contains(id));
        track
    };
    let kept = pruned(asked);

    let blockers = blockers(&track, &holders(state));
    let new: Vec<TrackId> = blockers
        .iter()
        .map(|blocker| &blocker.track)
        .filter(|id| !track.after.contains(id))
        .filter(|id| !track_order::reaches(state, id, &track.id, &Added::new()))
        .cloned()
        .collect();
    if !blockers.is_empty() {
        track.after.extend(new.iter().cloned());
        track.auto_start = Some(AutoStart {
            prompt: None,
            started: None,
        });
    }
    let checked = pruned(&track);
    if let Some(before) = overtaken(&replaced(state, &kept), &kept, &checked) {
        let title = quoted(&before.title);
        return Err(conflict(format!(
            "区画を足すと、前の Track（順番）の「{title}」が、この Track が区画を手放すまで進めなくなる。置いた順番が逆になるか、互いに待って止まるので、この頼みは始めず、待ちにも入れていない。足した区画を外して頼み直すか、利用者が画面で前の Track（順番）を直すと進む"
        )));
    }
    if blockers.is_empty() {
        return Ok((track, blockers, new));
    }
    // 利用者が `track` のあとに置いた作業の区画を足すと、その作業は `track` を待たなくなり（[`passes_reservation`]）、
    // 続きがすぐ始まるか、PR が先に merge される。
    let let_go = |other: &&Track| {
        other.after.contains(&track.id)
            && !released(other)
            && (track_order::pending_auto(other) || !track_order::is_done(other, &state.works))
            && passes_reservation(other, &track, state)
            && !passes_reservation(other, asked, state)
    };
    if let Some(other) = state.tracks.iter().find(let_go) {
        let title = quoted(&other.title);
        return Err(conflict(format!(
            "作業中の「{title}」は、この Track のあとに置いてあり、足した区画を使っている。待ちに入れると「{title}」が先に進んで、置いた順番が逆になるので、この頼みは始めず、待ちにも入れていない。足した区画を外して頼み直すか、利用者がこの Track を画面から始めるか、「{title}」の前の Track（順番）を直すと進む"
        )));
    }
    let mutual = mutual_waits(state, &checked);
    if !mutual.is_empty() {
        return Err(conflict(format!(
            "区画 {} を使っている Track と、互いに終わるのを待つ形になる。待っても始まらないので、この頼みは始めず、待ちにも入れていない。足した区画があれば外して頼み直すか、利用者が画面で前の Track（順番）を直すと進む",
            mutual.join("、")
        )));
    }
    Ok((track, blockers, new))
}

/// `state` の同じ ID の Track を、`track` に置き換えたもの。
fn replaced(state: &StoredState, track: &Track) -> StoredState {
    let mut state = state.clone();
    for other in state.tracks.iter_mut().filter(|other| other.id == track.id) {
        *other = track.clone();
    }
    state
}

/// 作業中の `asked` が区画を足して `claimed` になると、`asked` が（いくつか先まで）待っていた前の Track のうち、足した区画の
/// せいで `asked` を待つことになるもの（#2205）。すぐ前に置いたものは `asked` が待たなくなって追い越し
/// （[`passes_reservation`]）、いくつか先のものは互いに待って止まる。
///
/// まだ始めていない `asked` は見ない。前に置いたものより先に始めてよい（#1808）。
fn overtaken<'a>(state: &'a StoredState, asked: &Track, claimed: &Track) -> Option<&'a Track> {
    if !started(asked, state) {
        return None;
    }
    let after = replaced(state, claimed);
    let old = [holders(state)];
    let new = [holders(state), holders(&after)];
    let mut seen: HashSet<&TrackId> = HashSet::new();
    let mut stack = waits_on(asked, state);
    while let Some(before) = stack.pop() {
        if !seen.insert(&before.id) {
            continue;
        }
        if waits_for(&before.id, &asked.id, &after, &new)
            && !waits_for(&before.id, &asked.id, state, &old)
        {
            return Some(before);
        }
        stack.extend(waits_on(before, state));
    }
    None
}

/// `track` が終わるのを待っている前の Track。まだ始めていないか、区画を足して続きを待つ Track なら、始めるのを待たせるもの。
/// もう始めた Track なら、PR の順番（`merge_queue/rules.rs`）で見るものだけ。
fn waits_on<'a>(track: &Track, state: &'a StoredState) -> Vec<&'a Track> {
    if track_order::pending_auto(track) || !first_group(track, state) {
        return track_order::waited_tracks(track, state);
    }
    let open = track_order::open_after(track, state).into_iter();
    open.filter(|before| !track_order::is_done(before, &state.works))
        .collect()
}

/// 採用されていないので始めないわけ（[`NotAdopted::alone`]）の、bot に返す形。カードのバッジは題のまま出す。
fn why_held(held: NotAdopted) -> String {
    match held {
        NotAdopted::Other(title, column) => NotAdopted::Other(quoted(&title), column),
        held => held,
    }
    .alone()
}

/// `track` を待ちに入れると、区画を使っているほうと互いに待つ形になって、どちらも進まなくなる相手（「区画（「題名」）」の
/// 形で返す。#1808）。`track` は、頼みの区画・前の Track・自動の開始を書いたあとのもの。
///
/// 相手は、待ちに入れたあとに `track` より先に区画を使うものと、頼みの前からそこで進んでいるもの。続きを待つものどうしは
/// 作った順に並ぶので、`track` を待っている作業より `track` のほうが前になることがあり、待たせると、進んでいる作業を
/// 追い越すか、両方が止まる。
fn mutual_waits(state: &StoredState, track: &Track) -> Vec<String> {
    let asked = replaced(state, track);
    let orders = [holders(state), holders(&asked)];
    let mut found: Vec<String> = Vec::new();
    for lane in &track.lanes {
        let mut ahead = orders[0].ahead(track, lane);
        ahead.retain(|holder| first_group(holder, state));
        ahead.extend(orders[1].ahead(track, lane));
        for holder in ahead {
            let shown = format!("{lane}（「{}」）", quoted(&holder.title));
            if !found.contains(&shown) && waits_for(&holder.id, &track.id, &asked, &orders) {
                found.push(shown);
            }
        }
    }
    found
}

/// `from` が、`target` の終わるのを（いくつか先までたどって）待っているか。待つのは、前の Track（[`waits_on`]）と、まだ
/// 始めていないか続きを待つ Track なら区画。`target` が頼みで手放す区画は、`target` を待っているとは数えない。
fn waits_for(
    from: &TrackId,
    target: &TrackId,
    state: &StoredState,
    orders: &[Holders<'_>],
) -> bool {
    let asked = state.tracks.iter().find(|track| &track.id == target);
    let keeps = |lane: &String| asked.is_some_and(|track| track.lanes.contains(lane));
    let mut seen: HashSet<TrackId> = HashSet::new();
    let mut stack = vec![from.clone()];
    while let Some(id) = stack.pop() {
        if &id == target {
            return true;
        }
        let found = state.tracks.iter().find(|track| track.id == id);
        let Some(track) = found.filter(|_| seen.insert(id)) else {
            continue;
        };
        stack.extend(
            waits_on(track, state)
                .iter()
                .map(|before| before.id.clone()),
        );
        if track_order::pending_auto(track) || !first_group(track, state) {
            for lane in &track.lanes {
                let ahead = orders.iter().flat_map(|order| order.ahead(track, lane));
                let ahead = ahead.filter(|holder| &holder.id != target || keeps(lane));
                stack.extend(ahead.map(|holder| holder.id.clone()));
            }
        }
    }
    false
}

/// 前の Track `before` が、`track` の区画を手放したか。同じ区画を持ち、Done の列に入ったかしまった。
pub(super) fn frees(before: &Track, track: &Track) -> bool {
    before.lanes.iter().any(|lane| track.lanes.contains(lane)) && released(before)
}

/// カードに出す区画のロックの状態。区画を持たず、待ってもいなければ `None`。
pub(super) fn card_lock(track: &Track, holders: &Holders<'_>) -> Option<LaneLock> {
    if track.lanes.is_empty() || released(track) {
        return None;
    }
    let held: Vec<String> = track
        .lanes
        .iter()
        .filter(|lane| {
            let first = holders.first(&track.project, lane);
            first.is_some_and(|holder| holder.id == track.id)
        })
        .cloned()
        .collect();
    let waiting = blockers(track, holders);
    if held.is_empty() && waiting.is_empty() {
        return None;
    }
    Some(LaneLock { held, waiting })
}

impl Service {
    /// 区画がふさがっていて Deck が足した前の Track のうち、もう待たなくてよいもの（[`stale_waits`]）を `after` から
    /// 外す。中身の変更ではないので、`updated_at` は変えない。`inner` を持たずに、`runtime` を持って呼ぶ。
    pub(super) fn drop_stale_lane_waits(&self) -> Result<(), StoreError> {
        let added = lock(&self.start_waits).all_added();
        if added.is_empty() {
            return Ok(());
        }
        let mut kept: Vec<(TrackId, Vec<TrackId>)> = Vec::new();
        let mut events = Vec::new();
        let mut inner = lock(&self.inner);
        let state = inner.store.state()?;
        for (id, added) in added {
            let found = state.tracks.iter().find(|track| track.id == id);
            let Some(track) = found.filter(|track| !released(track)) else {
                kept.push((id, Vec::new()));
                continue;
            };
            let stale = stale_waits(&state, track, &added);
            let left = |other: &TrackId| !stale.contains(other) && track.after.contains(other);
            let after = track.after.iter().filter(|other| !stale.contains(other));
            let after: Vec<TrackId> = after.cloned().collect();
            if after != track.after {
                let mut track = track.clone();
                track.after = after;
                events.push(DeckEvent::TrackUpdated(track));
            }
            kept.push((id, added.into_iter().filter(left).collect()));
        }
        // Track を先に、控えをあとに書く（逆だと、間で落ちたときに、外せない順番が残る）。
        let now = self.clock.now();
        self.record_all(&mut inner, now, events)?;
        drop(inner);
        lock(&self.start_waits).together(|waits| {
            for (id, added) in kept {
                waits.set_added(&id, added);
            }
        });
        Ok(())
    }

    /// この版より前に Deck が足した前の Track は、利用者が置いた順番と見分けられない。起動のときに1回だけ、前の版が「予約して
    /// いる間だけ待つ」と決めていたもの（同じ区画の、まだ始めていないリファクタ）を、Deck が足した分として控えに移し、何を
    /// 移したかを残す。もう待たなくてよいものは、次の見回りが外す（#1668）。自動の開始を付けた採用済みの Track だけを見て、
    /// ほかの Track の順番は触らない（利用者が1件だけ許可した Idea の Track の分は残る。カードに出るので、画面で外せる）。
    ///
    /// 待つものが何もないまま残っていた、もう始めた Track の自動の開始も外す。前の版では始まらなかったので、残すと、更新の
    /// 直後に古い指示が届く。
    pub(super) fn settle_old_lane_waits(&self) -> Result<(), StoreError> {
        {
            let mut waits = lock(&self.start_waits);
            if waits.lost() {
                waits.settle();
            }
            if waits.settled() {
                return Ok(());
            }
        }
        let mut inner = lock(&self.inner);
        let state = inner.store.state()?;
        let waiting = state.tracks.iter().filter(|track| {
            track_order::pending_auto(track)
                && track.archived_at.is_none()
                && merge_queue::adopted_column(track.column)
        });
        let mut old = Added::new();
        let mut events = Vec::new();
        for track in waiting {
            if track.after.is_empty() && track.lanes.is_empty() && started(track, &state) {
                eprintln!(
                    "deck-service: 待つものがなく、もう始めた {} の自動の開始を外した",
                    track.id
                );
                let mut track = track.clone();
                track.auto_start = None;
                events.push(DeckEvent::TrackUpdated(track));
                continue;
            }
            let reserved = |id: &&TrackId| {
                let found = state.tracks.iter().find(|before| &before.id == *id);
                found.is_some_and(|before| {
                    refactor(before)
                        && share_lane(before, track)
                        && !released(before)
                        && !started(before, &state)
                })
            };
            let moved: Vec<TrackId> = track.after.iter().filter(reserved).cloned().collect();
            if !moved.is_empty() {
                let names: Vec<&str> = moved.iter().map(|id| id.0.as_str()).collect();
                eprintln!(
                    "deck-service: {} の前の Track のうち、まだ始めていないリファクタは、区画を持つ間だけ待つ: {}",
                    track.id,
                    names.join("、")
                );
                old.insert(track.id.clone(), moved);
            }
        }
        let now = self.clock.now();
        self.record_all(&mut inner, now, events)?;
        drop(inner);
        lock(&self.start_waits).together(|waits| {
            for (id, moved) in old {
                let mut added = waits.added(&id).to_vec();
                added.extend(moved);
                waits.set_added(&id, added);
            }
            waits.settle();
        });
        Ok(())
    }

    /// dot が作業を始める前に、区画を決める。`lanes` があれば Track の区画を書き換える。区画がほかの
    /// Track に持たれていれば、持ち主を前の Track にし、`prompt` で自動で始める設定にして、待たせた結果を
    /// 返す（作業は始めない）。`approved` は、利用者が1件ずつ許可した頼みか。区画が空いていれば `None` を返す。bot の停止中と、
    /// 持ち主と互いに待つ形になるとき（[`mutual_waits`]）、利用者が置いた順番が逆になるとき、足した区画のせいで前の Track が
    /// 自分を待つことになるとき（[`overtaken`]。区画が空いていても）は、何も書かずに断る。`runtime` のロックを持ったまま呼ぶ。
    pub(super) fn claim_lanes(
        &self,
        id: &TrackId,
        lanes: Option<&[String]>,
        prompt: &str,
        approved: bool,
    ) -> Result<Option<Value>, ApiError> {
        let mut inner = lock(&self.inner);
        // 停止も `inner` の内側でフェンスを閉じるので、停止が先なら区画も待ちの設定も書かない（#877）。
        if !self.bot_running() {
            return Err(super::bot_control::fenced());
        }
        let state = inner.store.state()?;
        let before = state
            .tracks
            .iter()
            .find(|t| &t.id == id && t.archived_at.is_none())
            .ok_or_else(|| super::not_found(format!("Track {id}")))?;
        let added = lock(&self.start_waits).added(id).to_vec();
        let (mut track, blockers, new) = claim(&state, before, lanes, Some(&added))?;
        if !blockers.is_empty() {
            track.auto_start = Some(AutoStart {
                prompt: Some(prompt.to_string()),
                started: None,
            });
            // 控えを先に書く。書けなければ前の Track には足さず、区画が空くのを待つだけにする（足すと、利用者が置いた順番と
            // 見分けられない）。
            let mut waits = lock(&self.start_waits);
            let mut added = waits.added(id).to_vec();
            added.retain(|id| track.after.contains(id));
            added.extend(new.iter().cloned());
            if !new.is_empty() && !waits.set_added(id, added) {
                track.after.retain(|id| !new.contains(id));
            }
        }
        if !blockers.is_empty() || track.lanes != before.lanes {
            let now = self.clock.now();
            track.updated_at = now;
            self.record(&mut inner, now, DeckEvent::TrackUpdated(track.clone()))?;
        }
        if blockers.is_empty() {
            return Ok(None);
        }
        // 採用していない Track は、自動の開始も採用されてからになる（#845）。利用者が1件ずつ許可した頼みは、採用を見ない。
        let held = track_order::not_startable(&track, &state).filter(|_| !approved);
        let start = match held {
            None => "この指示で自動で始める".to_owned(),
            Some(held) => format!(
                "この指示を残して待つが、空いただけでは始まらない。{}",
                why_held(held)
            ),
        };
        let busy: Vec<String> = blockers
            .iter()
            .map(|b| format!("{}（「{}」）", b.lane, quoted(&b.title)))
            .collect();
        Ok(Some(json!({
            "status": "waiting",
            "track": track.id,
            "lanes": track.lanes,
            "holders": blockers,
            "message": format!(
                "区画 {} がほかの Track で使われているので、まだ始めていない。持っている Track が Done の列に入るかしまわれたら、{start}（モデル・推論の強さ・ホストは企画の設定か既定になる）",
                busy.join("、")
            ),
        })))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::service::quoted::TRICKY;

    fn at(secs: i64) -> Timestamp {
        Timestamp::from_unix_secs(1_796_117_400 + secs).unwrap()
    }

    fn repo() -> RepoRef {
        RepoRef {
            owner: "o".into(),
            name: "r".into(),
        }
    }

    fn track(id: &str, issue: u32, lanes: &[&str], created: i64) -> Track {
        Track {
            id: TrackId(id.into()),
            project: ProjectId("p".into()),
            title: format!("Track {id}"),
            column: Column::InProgress,
            priority: None,
            tags: vec![],
            links: vec![TrackLink {
                item: TrackItem::Issue(GitHubItem::new(repo(), IssueNumber(issue))),
                origin: LinkOrigin::Auto,
            }],
            created_at: at(created),
            updated_at: at(created),
            archived_at: None,
            after: vec![],
            auto_start: None,
            lanes: lanes.iter().map(|l| (*l).to_string()).collect(),
            model: None,
        }
    }

    fn work(issue: u32, pr: Option<PrState>) -> WorkSummary {
        WorkSummary {
            outside_author: None,
            triage: None,
            work: WorkRef {
                project: ProjectId("p".into()),
                repo: repo(),
                issue: IssueNumber(issue),
            },
            title: "W".into(),
            column: Column::InProgress,
            priority: None,
            tags: vec![],
            pr: pr.map(|state| PrRef {
                number: issue * 10,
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

    fn bound(track: &str, session: &str) -> WorkBinding {
        WorkBinding {
            target: BindingTarget::Track(TrackId(track.into())),
            session: SessionId(session.into()),
        }
    }

    fn state(
        tracks: Vec<Track>,
        works: Vec<WorkSummary>,
        bindings: Vec<WorkBinding>,
    ) -> StoredState {
        StoredState {
            tracks,
            works,
            bindings,
            ..StoredState::default()
        }
    }

    #[test]
    fn lane_names_are_normalized_and_checked() {
        let lanes = checked_lanes(&[
            " Tracks ".into(),
            "api".into(),
            "tracks".into(),
            "store.schema".into(),
        ])
        .unwrap();
        assert_eq!(lanes, ["tracks", "api", "store.schema"]);
        assert!(checked_lanes(&["".into()]).is_err());
        assert!(checked_lanes(&["a b".into()]).is_err());
        let many: Vec<String> = (0..=MAX_LANES).map(|n| format!("l{n}")).collect();
        assert!(checked_lanes(&many).is_err());
    }

    #[test]
    fn a_started_track_holds_its_lanes_until_it_enters_done() {
        let a = track("a", 1, &["tracks", "api"], 0);
        let b = track("b", 2, &["api"], 1);
        // 始めていない Track は持たない。
        let s = state(vec![a.clone(), b.clone()], vec![work(1, None)], vec![]);
        assert!(holders(&s).line.is_empty());

        // a を始めると、a が tracks と api を持ち、b は api を待つ。
        let s = state(
            vec![a.clone(), b.clone()],
            vec![work(1, Some(PrState::Draft))],
            vec![bound("a", "s1")],
        );
        let h = holders(&s);
        assert_eq!(h.line.len(), 1);
        let waits = blockers(&b, &h);
        assert_eq!(waits.len(), 1);
        assert_eq!(waits[0].lane, "api");
        assert_eq!(waits[0].track, a.id);
        assert_eq!(
            card_lock(&a, &h),
            Some(LaneLock {
                held: vec!["tracks".into(), "api".into()],
                waiting: vec![],
            })
        );
        assert_eq!(card_lock(&b, &h).unwrap().waiting, waits);

        // 契約 PR のように途中で PR を merge しても、close しても、Track が Done に入るまでは持つ（#50）。
        for pr in [PrState::Merged, PrState::Closed] {
            let s = state(
                vec![a.clone(), b.clone()],
                vec![work(1, Some(pr))],
                vec![bound("a", "s1")],
            );
            assert_eq!(holders(&s).line.len(), 1, "{pr:?}");
            assert!(!frees(&a, &b), "{pr:?}");
        }

        // Done の列に入るか、しまうと手放す。PR の状態によらない。
        let mut done = a.clone();
        done.column = Column::Done;
        let mut archived = a.clone();
        archived.archived_at = Some(at(9));
        for (ended, pr) in [
            (&done, Some(PrState::Open)),
            (&done, None),
            (&archived, Some(PrState::Draft)),
        ] {
            let s = state(
                vec![ended.clone(), b.clone()],
                vec![work(1, pr)],
                vec![bound("a", "s1")],
            );
            assert!(holders(&s).line.is_empty());
            assert!(frees(ended, &b));
            assert_eq!(card_lock(ended, &holders(&s)), None);
        }

        // 手で Done から出した Track（`done:manual` の印）は、Done の列にないので、また持つ。
        let mut reopened = done.clone();
        reopened.column = Column::InProgress;
        super::super::tracks::mark_manual_move(Column::Done, &mut reopened);
        assert!(reopened.tags.iter().any(|t| t.0 == "done:manual"));
        let s = state(
            vec![reopened, b.clone()],
            vec![work(1, Some(PrState::Merged))],
            vec![bound("a", "s1")],
        );
        assert_eq!(blockers(&b, &holders(&s))[0].track, a.id);
    }

    #[test]
    fn the_earlier_track_owns_a_lane_both_started_and_chat_sessions_do_not_hold() {
        let a = track("a", 1, &["api"], 5);
        let b = track("b", 2, &["api"], 1);
        let s = state(
            vec![a.clone(), b.clone()],
            vec![],
            vec![bound("a", "s1"), bound("b", "s2")],
        );
        let h = holders(&s);
        assert_eq!(h.first(&b.project, "api").unwrap().id, b.id);
        assert_eq!(blockers(&a, &h)[0].track, b.id);

        // 会話のセッションの紐づけは、作業を始めたことにしない。
        let mut chat = state(vec![a.clone()], vec![], vec![bound("a", "chat")]);
        chat.sessions.push(AgentSession {
            id: SessionId("chat".into()),
            provider: Provider::ClaudeCode,
            role: Some(SessionRole::Chat),
            ownership: Ownership::Owned(OwnedProcess { pid: 1 }),
            state: SessionState::Idle,
            observed: None,
            freshness: Freshness::Unobserved,
            host: HostId("h".into()),
            cwd: None,
            name: None,
            model: None,
            effort: None,
            permission_mode: None,
            cli_version: None,
            parent: None,
            usage: None,
            context_tokens: None,
            last_message_preview: None,
            started_at: None,
            restart_handling: None,
            paused_for_update: None,
            paused_hold: None,
        });
        assert!(holders(&chat).line.is_empty());
    }

    #[test]
    fn a_refactor_issue_takes_its_lanes_from_labels_and_reserves_them_before_starting() {
        let tags =
            |names: &[&str]| -> Vec<Tag> { names.iter().map(|n| Tag((*n).into())).collect() };
        assert_eq!(
            lanes_from_tags(&tags(&[
                "lane:Dot",
                "bug",
                "lane:a b",
                "lane:dot",
                "lane:store.schema"
            ])),
            ["dot", "store.schema"]
        );
        // ラベルに区画があっても、リファクタでなければ自動では始めない。
        let (lanes, auto) = from_labels(&tags(&["lane:dot"]));
        assert_eq!(lanes, ["dot"]);
        assert_eq!(auto, None);
        assert_eq!(from_labels(&tags(&["refactor"])), (vec![], None));
        let (lanes, auto) = from_labels(&tags(&["refactor", "lane:dot"]));
        assert_eq!(lanes, ["dot"]);
        let auto = auto.unwrap();
        assert_eq!(auto.prompt.as_deref(), Some(REFACTOR_PROMPT));
        assert_eq!(auto.started, None);

        // a が先に区画 dot を持っていれば、リファクタの r は a を待つ。a より後に作った b は、a が手放した
        // あと、始めていないリファクタの r を待つ。
        let a = track("a", 1, &["dot"], 0);
        let mut r = track("r", 2, &["dot"], 1);
        r.tags = tags(&["refactor", "lane:dot"]);
        (r.lanes, r.auto_start) = from_labels(&r.tags);
        let b = track("b", 3, &["dot"], 2);
        let tracks = vec![a.clone(), r.clone(), b.clone()];
        let s = state(tracks.clone(), vec![work(2, None)], vec![bound("a", "s1")]);
        let h = holders(&s);
        assert_eq!(blockers(&r, &h)[0].track, a.id);
        assert_eq!(blockers(&b, &h)[0].track, a.id);
        // a の PR が merge されただけでは、まだ a が持つ。Done に入ると r が持つ。
        let s = state(
            tracks.clone(),
            vec![work(1, Some(PrState::Merged)), work(2, None)],
            vec![bound("a", "s1")],
        );
        assert_eq!(blockers(&r, &holders(&s))[0].track, a.id);
        let mut a_done = a.clone();
        a_done.column = Column::Done;
        let s = state(
            vec![a_done.clone(), r.clone(), b.clone()],
            vec![work(1, Some(PrState::Merged)), work(2, None)],
            vec![bound("a", "s1")],
        );
        let h = holders(&s);
        assert!(blockers(&r, &h).is_empty(), "r は始められる");
        assert_eq!(blockers(&b, &h)[0].track, r.id);
        assert_eq!(card_lock(&r, &h).unwrap().held, ["dot"]);

        // リファクタの Track も、Done に入ると区画を手放す。
        let mut r_done = r;
        r_done.column = Column::Done;
        let s = state(
            vec![a_done, r_done, b],
            vec![
                work(1, Some(PrState::Merged)),
                work(2, Some(PrState::Merged)),
            ],
            vec![bound("a", "s1")],
        );
        assert!(holders(&s).line.is_empty());
    }

    /// 古いリファクタをあとから採用しても、もう動いている作業が Done に入るまで、区画の持ち主は変わらない（#845）。
    #[test]
    fn an_older_refactor_adopted_later_waits_for_the_work_that_already_started() {
        let mut r = track("r", 1, &["dot"], 0);
        r.tags = vec![Tag("refactor".into()), Tag("lane:dot".into())];
        (r.lanes, r.auto_start) = from_labels(&r.tags);
        r.column = Column::Idea;
        let mut a = track("a", 2, &["dot"], 1);
        let owner = |r: &Track, a: &Track, bindings: Vec<WorkBinding>| {
            let works = vec![work(1, None), work(2, None)];
            let s = state(vec![r.clone(), a.clone()], works, bindings);
            holders(&s).line.first().map(|t| t.id.0.clone())
        };
        let begun = || vec![bound("a", "s1")];
        assert_eq!(owner(&r, &a, vec![]), None, "Idea の間は取っておかない");
        assert_eq!(owner(&r, &a, begun()).as_deref(), Some("a"));
        r.column = Column::Todo;
        assert_eq!(owner(&r, &a, begun()).as_deref(), Some("a"));
        a.column = Column::Done;
        assert_eq!(owner(&r, &a, begun()).as_deref(), Some("r"));
    }

    fn reservation(id: &str, issue: u32, lanes: &[&str], created: i64) -> Track {
        let mut r = track(id, issue, lanes, created);
        r.column = Column::Todo;
        r.tags = vec![Tag(REFACTOR_TAG.into())];
        r.auto_start = Some(AutoStart {
            prompt: None,
            started: None,
        });
        r
    }

    fn after(mut track: Track, before: &[&str]) -> Track {
        track.after = before.iter().map(|id| TrackId((*id).into())).collect();
        track
    }

    /// 今始めてよいものを1つずつ始めて Done にしていき、始まった順を返す。どれも始められなければそこで止まる。
    fn play(mut s: StoredState) -> Vec<String> {
        let mut order = Vec::new();
        loop {
            let ready = track_order::pending_starts(&s, &|_| false);
            let ready = ready.into_iter().find(|(_, wait)| wait.is_none());
            let id = match ready {
                Some((track, _)) => track.id.clone(),
                // もう始めた作業は、待つものがなければ終わる。
                None => {
                    let begun = |t: &&Track| {
                        !released(t)
                            && started(t, &s)
                            && track_order::waited_tracks(t, &s).is_empty()
                    };
                    match s.tracks.iter().find(begun) {
                        Some(track) => track.id.clone(),
                        None => return order,
                    }
                }
            };
            order.push(id.0.clone());
            let track = s.tracks.iter_mut().find(|t| t.id == id).unwrap();
            track.column = Column::Done;
        }
    }

    /// 予約が前の Track に待つ Track は、その予約より先に区画を使う。両方が待ち合って止まらない（#1668）。
    #[test]
    fn a_reservation_and_the_track_it_waits_for_do_not_block_each_other() {
        let waiting = |id: &str, issue: u32, lanes: &[&str], created: i64| {
            let mut t = reservation(id, issue, lanes, created);
            t.tags = vec![];
            t
        };
        let works = || (1..6).map(|issue| work(issue, None)).collect::<Vec<_>>();
        // 同じ区画の、まだ始めていない y のうしろに、予約 r を置く。
        let r = after(reservation("r", 1, &["api"], 0), &["y"]);
        let y = waiting("y", 2, &["api"], 1);
        assert_eq!(play(state(vec![r, y], works(), vec![])), ["y", "r"]);

        // 始めている a → x → 予約 r（2つの区画）。x は r の予約した web を待たない。
        let a = track("a", 1, &["api"], 0);
        let x = after(waiting("x", 2, &["web"], 2), &["a"]);
        let r = after(reservation("r", 3, &["api", "web"], 1), &["x"]);
        let s = state(vec![a, x, r], works(), vec![bound("a", "s1")]);
        assert_eq!(play(s), ["a", "x", "r"]);

        // 予約が2つ。w は r の前なので、r より後ろの予約 q より先に、前の予約 q より後に始まる。
        for (created, first) in [(9, "w"), (-1, "q")] {
            let r = after(reservation("r", 1, &["a"], 0), &["w"]);
            let w = waiting("w", 2, &["b"], 1);
            let q = reservation("q", 3, &["b"], created);
            let y = waiting("y", 4, &["a"], 3);
            let played = play(state(vec![r, w, q, y], works(), vec![]));
            assert_eq!(played.len(), 4, "{created}: {played:?}");
            assert_eq!(played[0], first, "{created}: {played:?}");
            let place = |id: &str| played.iter().position(|p| p == id);
            assert!(
                place("w") < place("r") && place("r") < place("y"),
                "{played:?}"
            );
        }

        // 2つの区画を持つ予約を、いくつか先の Track が待つ。
        let t0 = reservation("t0", 1, &["a", "b"], 0);
        let t1 = after(waiting("t1", 2, &["a"], 1), &["t0"]);
        let t2 = after(reservation("t2", 3, &["b"], 2), &["t1"]);
        let played = play(state(vec![t0, t1, t2], works(), vec![]));
        assert_eq!(played, ["t0", "t1", "t2"]);
    }

    /// 外で進めているリファクタは、それより古い予約よりも先に区画を持つ。
    #[test]
    fn work_done_outside_comes_before_an_older_reservation() {
        let r = reservation("r", 1, &["api"], 0);
        let mut out = reservation("out", 2, &["api"], 5);
        (out.column, out.auto_start) = (Column::InProgress, None);
        let works = vec![work(1, None), work(2, None)];
        let s = state(vec![r.clone(), out.clone()], works, vec![]);
        assert_eq!(blockers(&r, &holders(&s))[0].track, out.id);
        assert!(blockers(&out, &holders(&s)).is_empty());
    }

    fn put(service: &Service, tracks: &[&Track]) {
        let events = tracks.iter().map(|t| DeckEvent::TrackUpdated((*t).clone()));
        let mut inner = lock(&service.inner);
        service
            .record_all(&mut inner, at(0), events.collect())
            .unwrap();
    }

    fn saved(service: &Service, id: &str) -> Track {
        let tracks = lock(&service.inner).store.state().unwrap().tracks;
        tracks.into_iter().find(|t| t.id.0 == id).unwrap()
    }

    /// 作業中のリファクタ `r`（外で進めている）と、その区画を待つ `b`。`x` は、利用者が前に置いたもの。
    fn waiting_for_a_lane(service: &Service) -> (Track, Track) {
        let mut r = reservation("r", 1, &["api"], 0);
        (r.column, r.auto_start) = (Column::InProgress, None);
        let x = track("x", 3, &["api"], 9);
        let b = after(track("b", 2, &["api"], 1), &["x"]);
        put(service, &[&r, &x, &b]);
        let claimed = service.claim_lanes(&b.id, None, "始める", false).unwrap();
        assert_eq!(claimed.unwrap()["status"], "waiting");
        let b = saved(service, "b");
        assert_eq!(b.after, [x.id, r.id.clone()]);
        let added = lock(&service.start_waits).added(&b.id).to_vec();
        assert_eq!(added, std::slice::from_ref(&r.id));
        (r, b)
    }

    /// Deck が足した前の Track は、相手がその区画を持たなくなれば外れる。利用者が置いたものは残る（#1668）。
    #[test]
    fn a_wait_deck_added_goes_away_when_the_other_no_longer_holds_the_lane() {
        type Change = fn(&mut Track);
        let changes: [(&str, Change); 4] = [
            ("Idea に戻した", |r| r.column = Column::Idea),
            ("ラベルを外した", |r| r.tags = vec![]),
            ("区画を変えた", |r| r.lanes = vec!["web".into()]),
            ("しまった", |r| r.archived_at = Some(at(5))),
        ];
        for (what, change) in changes {
            let h = super::super::board_sync::tests::harness();
            let service = &h.service;
            let (mut r, b) = waiting_for_a_lane(service);
            service.drop_stale_lane_waits().unwrap();
            assert_eq!(saved(service, "b").after, b.after, "まだ持っている");
            change(&mut r);
            put(service, &[&r]);
            service.drop_stale_lane_waits().unwrap();
            let now = saved(service, "b");
            assert_eq!(now.after, [TrackId("x".into())], "{what}");
            assert_eq!(now.updated_at, b.updated_at, "{what}");
            assert!(lock(&service.start_waits).all_added().is_empty(), "{what}");
        }
    }

    /// 利用者が書き直した順番は、足した分と見分ける。
    #[test]
    fn the_order_the_user_sets_is_told_from_what_deck_added() {
        let ids =
            |ids: &[&str]| -> Vec<TrackId> { ids.iter().map(|id| TrackId((*id).into())).collect() };
        let set = |service: &Service, after: &[&str], auto_start: bool, k: &str| {
            let request = SetTrackAfterRequest {
                after: ids(after),
                auto_start,
                prompt: Some("続ける".into()),
                idempotency_key: IdempotencyKey(k.into()),
            };
            service
                .set_track_after(&TrackId("b".into()), request)
                .unwrap()
        };
        let added = |service: &Service| {
            lock(&service.start_waits)
                .added(&TrackId("b".into()))
                .to_vec()
        };

        // 画面が全部を送り直しても、足した分は足した分のまま。
        let h = super::super::board_sync::tests::harness();
        let (r, _) = waiting_for_a_lane(&h.service);
        set(&h.service, &["x", "r"], true, "k1");
        assert_eq!(added(&h.service), ids(&["r"]));
        // 一度外して置き直せば、利用者の順番になり、相手が Idea に戻っても残る。
        set(&h.service, &["x"], true, "k2");
        assert_eq!(added(&h.service), ids(&[]));
        set(&h.service, &["x", "r"], true, "k3");
        assert_eq!(added(&h.service), ids(&[]));
        let mut idle = r.clone();
        idle.column = Column::Idea;
        put(&h.service, &[&idle]);
        h.service.drop_stale_lane_waits().unwrap();
        let b = saved(&h.service, "b");
        assert_eq!(b.after, ids(&["x", "r"]));
        let state = lock(&h.service.inner).store.state().unwrap();
        let waited = track_order::waited_tracks(&b, &state);
        assert!(
            waited.iter().any(|t| t.id == r.id),
            "Idea のリファクタでも待つ"
        );

        // 自動の開始を外すと、足した分も外れる。
        let h = super::super::board_sync::tests::harness();
        waiting_for_a_lane(&h.service);
        assert_eq!(set(&h.service, &["x", "r"], false, "k1").after, ids(&["x"]));
        assert_eq!(added(&h.service), ids(&[]));

        // 「待たせる」で名指しした相手は、足した分だったものも、利用者の順番になる。
        let h = super::super::board_sync::tests::harness();
        waiting_for_a_lane(&h.service);
        let (b, r) = (TrackId("b".into()), TrackId("r".into()));
        let k = IdempotencyKey("hold".into());
        h.service.hold_track_after(&b, &r, "続ける", &k).unwrap();
        assert_eq!(added(&h.service), ids(&[]));
        assert_eq!(saved(&h.service, "b").after, ids(&["x", "r"]));
    }

    /// ぶつかりの「待たせる」は、前から置いてある、もう待たない Track を理由に断らない（#1808）。
    #[test]
    fn holding_a_track_ignores_an_old_order_it_no_longer_waits_for() {
        let h = super::super::board_sync::tests::harness();
        let service = &h.service;
        let mut x = track("x", 1, &["api"], 0);
        x.column = Column::Todo;
        let t = after(track("t", 2, &["api"], 1), &["x"]);
        let y = track("y", 3, &["web"], 2);
        begin(service, &[&x, &t, &y], &["t", "y"]);
        let k = IdempotencyKey("hold".into());
        let held = service.hold_track_after(&t.id, &y.id, "続ける", &k);
        assert_eq!(held.unwrap().after, [x.id, y.id]);
    }

    /// Deck が足した分で、利用者の順番を「輪になる」と断らない。輪になった足した分は外す。
    #[test]
    fn what_deck_added_does_not_refuse_the_order_the_user_sets() {
        let h = super::super::board_sync::tests::harness();
        let service = &h.service;
        waiting_for_a_lane(service);
        let request = SetTrackAfterRequest {
            after: vec![TrackId("b".into())],
            auto_start: false,
            prompt: None,
            idempotency_key: IdempotencyKey("k".into()),
        };
        service
            .set_track_after(&TrackId("r".into()), request)
            .unwrap();
        service.drop_stale_lane_waits().unwrap();
        assert_eq!(saved(service, "b").after, [TrackId("x".into())]);
    }

    /// 控えを書けなければ、前の Track には足さずに待つ。
    #[test]
    fn a_wait_that_cannot_be_noted_is_not_added_to_the_order() {
        let h = super::super::board_sync::tests::harness();
        let service = &h.service;
        let mut r = reservation("r", 1, &["api"], 0);
        (r.column, r.auto_start) = (Column::InProgress, None);
        let b = track("b", 2, &["api"], 1);
        put(service, &[&r, &b]);
        *lock(&service.start_waits) =
            super::super::start_waits::StartWaits::open("/dev/null/x".into());
        let claimed = service.claim_lanes(&b.id, None, "始める", false).unwrap();
        assert_eq!(claimed.unwrap()["status"], "waiting");
        let b = saved(service, "b");
        assert!(b.after.is_empty() && b.auto_start.is_some());
    }

    /// bot に返すわけの中の題は、かっこの中に収まる。バッジの文は題のまま（#1659）。
    #[test]
    fn the_reason_told_to_the_bot_keeps_the_title_inside_its_quotes() {
        let (tricky, shown) = TRICKY;
        let held = || NotAdopted::Other(tricky.into(), Column::Idea);
        let text = why_held(held());
        assert!(
            text.starts_with(&format!("同じ Issue の「{shown}」が Idea にある")),
            "{text}"
        );
        assert!(held().alone().contains(tricky));
    }

    /// 前の版が足したかもしれない、まだ始めていないリファクタへの待ちは、起動のときに1回だけ、Deck が足した分に移す。控えが
    /// 壊れていれば移さない。
    #[test]
    fn what_the_last_version_added_is_settled_once() {
        for (what, column, auto, kept) in [
            ("Idea に戻っている", Column::Todo, true, false),
            ("壊れた控え", Column::Todo, true, true),
            ("待つ側が Idea", Column::Idea, true, true),
            ("自動の開始がない", Column::Todo, false, true),
        ] {
            let h = super::super::board_sync::tests::harness();
            let service = &h.service;
            let mut r = reservation("r", 1, &["api"], 0);
            r.column = Column::Idea;
            let x = track("x", 3, &["api"], 9);
            let mut b = after(track("b", 2, &["api"], 1), &["x", "r"]);
            b.column = column;
            b.auto_start = auto.then_some(AutoStart {
                prompt: None,
                started: None,
            });
            put(service, &[&r, &x, &b]);
            let dir = tempfile::tempdir().unwrap();
            let path = dir.path().join("start-waits.json");
            if what == "壊れた控え" {
                std::fs::write(&path, "{").unwrap();
            }
            let open = || super::super::start_waits::StartWaits::open(path.clone());
            let settle = || {
                *lock(&service.start_waits) = open();
                service.settle_old_lane_waits().unwrap();
                service.drop_stale_lane_waits().unwrap();
                saved(service, "b").after
            };
            let expected = if kept {
                b.after.clone()
            } else {
                vec![x.id.clone()]
            };
            assert_eq!(settle(), expected, "{what}");
            // 2回目からは、利用者が置いた順番として残す。
            put(service, &[&b]);
            assert_eq!(settle(), b.after, "{what}");
        }
    }

    /// 前の版で足した分も、相手が区画を取っている間は待ち、あとで Idea に戻れば外れる。
    #[test]
    fn an_old_wait_for_a_reservation_ends_when_it_goes_back_to_idea() {
        let h = super::super::board_sync::tests::harness();
        let service = &h.service;
        let mut r = reservation("r", 1, &["api"], 0);
        (r.column, r.auto_start) = (Column::InProgress, None);
        let mut b = after(reservation("b", 2, &["api"], 1), &["r"]);
        b.tags = vec![];
        // 待つものがないまま残っていた、もう始めた Track の自動の開始は外れる。
        let mut idle = reservation("idle", 3, &[], 2);
        idle.tags = vec![];
        put(service, &[&r, &b, &idle]);
        let event = DeckEvent::BindingAdded(bound("idle", "s1"));
        service
            .record(&mut lock(&service.inner), at(0), event)
            .unwrap();
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("start-waits.json");
        *lock(&service.start_waits) = super::super::start_waits::StartWaits::open(path);
        service.settle_old_lane_waits().unwrap();
        service.drop_stale_lane_waits().unwrap();
        assert_eq!(saved(service, "b").after, b.after);
        assert_eq!(saved(service, "idle").auto_start, None);
        r.column = Column::Idea;
        put(service, &[&r]);
        service.drop_stale_lane_waits().unwrap();
        assert!(saved(service, "b").after.is_empty());
    }

    /// 作業中の Track に区画を足して頼むと、その区画で動いている作業があれば、先に作った Track でも待つ。
    #[test]
    fn a_running_track_waits_for_a_lane_it_did_not_have() {
        let s = track("s", 1, &["api"], 0);
        let h = track("h", 2, &["web"], 1);
        // まだ始めていない予約は、足した区画でも待たない。
        let r = reservation("r", 3, &["docs"], -5);
        let begun = vec![bound("s", "s1"), bound("h", "s2")];
        let works = vec![work(1, None), work(2, None), work(3, None)];
        let state = state(vec![s.clone(), h.clone(), r], works, begun);
        let lanes = |names: &[&str]| names.iter().map(|n| (*n).to_owned()).collect::<Vec<_>>();
        assert!(!busy(&state, &s, None));
        assert!(!busy(&state, &s, Some(&lanes(&["api", "docs"]))));
        assert!(busy(&state, &s, Some(&lanes(&["api", "web"]))));
        let mut asked = s;
        asked.lanes = lanes(&["api", "web"]);
        assert_eq!(blockers(&asked, &holders(&state))[0].track, h.id);
    }

    /// `tracks` を保存し、`begun` は作業を始めたことにする。
    fn begin(service: &Service, tracks: &[&Track], begun: &[&str]) {
        put(service, tracks);
        for id in begun {
            let event = DeckEvent::BindingAdded(bound(id, &format!("s-{id}")));
            let mut inner = lock(&service.inner);
            service.record(&mut inner, at(0), event).unwrap();
        }
    }

    /// 区画を書いて頼む。待ちに入れば `Ok(true)`、始めてよければ `Ok(false)`、断られればそのわけ。
    fn ask(service: &Service, id: &str, lanes: &[&str]) -> Result<bool, String> {
        let lanes: Vec<String> = lanes.iter().map(|lane| (*lane).to_owned()).collect();
        let claimed = service.claim_lanes(&TrackId(id.into()), Some(&lanes), "続ける", false);
        claimed
            .map(|waiting| waiting.is_some())
            .map_err(|error| error.message)
    }

    /// 足した区画を待っている間に、どちらを頼み直しても、動いている作業と重ならない。
    #[test]
    fn a_running_track_that_waits_for_another_lane_does_not_overtake_or_block() {
        let h = super::super::board_sync::tests::harness();
        let service = &h.service;
        let s = track("s", 1, &["api"], 0);
        let held = track("h", 2, &["web"], 1);
        begin(service, &[&s, &held], &["s", "h"]);
        assert_eq!(ask(service, "s", &["api", "web"]), Ok(true));
        assert_eq!(ask(service, "s", &["api", "web"]), Ok(true), "頼み直し");
        let again = service.claim_lanes(&s.id, None, "続ける", false).unwrap();
        assert!(again.is_some());
        assert_eq!(ask(service, "h", &["web"]), Ok(false), "動いているほう");
        let state = lock(&service.inner).store.state().unwrap();
        let waits = track_order::pending_starts(&state, &|_| true);
        assert!(waits.iter().all(|(_, wait)| wait.is_some()));
    }

    /// 区画を使っているほうが自分を待っているなら、待ちに入れずに断り、何も書かない（#1808）。
    #[test]
    fn a_claim_that_would_wait_for_its_own_waiter_is_refused() {
        let waiting = |id: &str, issue: u32, lanes: &[&str]| {
            let mut t = reservation(id, issue, lanes, i64::from(issue));
            t.tags = vec![];
            t
        };
        let h = || super::super::board_sync::tests::harness();
        let refused = |service: &Service, id: &str, lanes: &[&str], by: &str| {
            let before = saved(service, id);
            let why = ask(service, id, lanes).unwrap_err();
            assert!(why.contains(&format!("「Track {by}」")), "{why}");
            assert_eq!(super::super::start_gate::wait_of_refusal(&why), None);
            assert_eq!(saved(service, id), before);
        };

        // 作業中の2つが、互いに相手の区画を足す。断られたほうは、今の区画だけなら続けられる。
        let deck = h();
        let (a, b) = (track("a", 1, &["api"], 0), track("b", 2, &["web"], 1));
        begin(&deck.service, &[&a, &b], &["a", "b"]);
        assert_eq!(ask(&deck.service, "a", &["api", "web"]), Ok(true));
        refused(&deck.service, "b", &["web", "api"], "a");
        assert_eq!(ask(&deck.service, "b", &["web"]), Ok(false));

        // 前の Track に残っていなくても（利用者が外した）、足した区画で待っていれば同じ。
        let mut a = saved(&deck.service, "a");
        a.after.clear();
        put(&deck.service, &[&a]);
        refused(&deck.service, "b", &["web", "api"], "a");

        // 作業中の h が s のあとに置いてある。間に別の Track があっても同じ。
        let deck = h();
        let s = track("s", 1, &["api"], 0);
        let held = after(track("h", 2, &["web"], 1), &["s"]);
        begin(&deck.service, &[&s, &held], &["s", "h"]);
        refused(&deck.service, "s", &["api", "web"], "h");
        let held = after(held, &["m"]);
        for m in [
            after(waiting("m", 3, &["docs"]), &["s"]),
            waiting("m", 3, &["api"]),
        ] {
            put(&deck.service, &[&held, &m]);
            refused(&deck.service, "s", &["api", "web"], "h");
        }

        // 区画を書く前にどちらも始めた s と h が、同じ web を持つ。s が a を待つと、h より後ろに並び直す。
        let deck = h();
        let a = track("a", 1, &["api"], 0);
        let s = track("s", 2, &["api", "web"], 1);
        let held = after(track("h", 3, &["web"], 2), &["s"]);
        begin(&deck.service, &[&a, &s, &held], &["a", "s", "h"]);
        refused(&deck.service, "s", &["api", "web"], "h");

        // 外で進めているリファクタの PR は、まだ始めていない s を待つ。
        let deck = h();
        let mut out = after(reservation("h", 2, &["web"], 1), &["s"]);
        (out.column, out.auto_start) = (Column::InProgress, None);
        let mut s = track("s", 1, &[], 0);
        s.column = Column::Todo;
        begin(&deck.service, &[&s, &out], &[]);
        refused(&deck.service, "s", &["web"], "h");
    }

    /// 使っているほうが自分を待たずに終わるなら、断らずに待たせる（#1808）。
    #[test]
    fn a_claim_waits_when_the_holder_can_finish_first() {
        // h の前に置いた s の途中の PR が、もう merge されている。h の PR は s を待たない。
        let deck = super::super::board_sync::tests::harness();
        let service = &deck.service;
        let mut s = track("s", 1, &["api"], 0);
        s.links.push(TrackLink {
            item: TrackItem::Pr(GitHubItem::new(repo(), IssueNumber(10))),
            origin: LinkOrigin::Auto,
        });
        let held = after(track("h", 2, &["web"], 1), &["s"]);
        begin(service, &[&s, &held], &["s", "h"]);
        let merged = DeckEvent::WorkUpdated(work(1, Some(PrState::Merged)));
        service
            .record(&mut lock(&service.inner), at(0), merged)
            .unwrap();
        assert_eq!(ask(service, "s", &["api", "web"]), Ok(true));

        // d は y を手放して z を頼む。y を待っていた c が先に進め、c のあとの a が終われば z が空く。
        let deck = super::super::board_sync::tests::harness();
        let service = &deck.service;
        let d = track("d", 1, &["y"], 0);
        let mut c = reservation("c", 2, &["y"], 1);
        c.tags = vec![];
        let a = after(track("a", 3, &["z"], 2), &["c"]);
        begin(service, &[&d, &c, &a], &["d", "a"]);
        assert_eq!(ask(service, "d", &["z"]), Ok(true));

        // h は別の区画の続きを待っている。あとから作った s は h のあとになる。先に作った s は、待たせると順番が h の前になり、
        // h が s を待つので断る。
        for (created, waits) in [(2, true), (0, false)] {
            let deck = super::super::board_sync::tests::harness();
            let service = &deck.service;
            let s = track("s", 1, &["api"], created);
            let (held, d) = (track("h", 2, &["web"], 1), track("d", 3, &["docs"], 3));
            begin(service, &[&s, &held, &d], &["s", "h", "d"]);
            assert_eq!(ask(service, "h", &["web", "docs"]), Ok(true));
            let asked = ask(service, "s", &["api", "web"]);
            assert_eq!(asked.is_ok(), waits, "{created}: {asked:?}");
        }

        // 区画を書かずに始めた s が、まだ始めていない予約 r の区画を足す。s が先になるので、断らない。
        let deck = super::super::board_sync::tests::harness();
        let service = &deck.service;
        let (s, r) = (track("s", 1, &[], 1), reservation("r", 2, &["web"], 0));
        begin(service, &[&s, &r], &["s"]);
        let issue = |n: u32| DeckEvent::WorkUpdated(work(n, None));
        service
            .record_all(&mut lock(&service.inner), at(0), vec![issue(1), issue(2)])
            .unwrap();
        assert_eq!(ask(service, "s", &["web"]), Ok(true));
        assert_eq!(ask(service, "s", &["web"]), Ok(false));
    }

    /// 同じ区画の、ふつうの未着手の作業のあとに置いた Track を先に始めたら、その作業を待たずに終わり、区画をゆずる
    /// （#1808）。まだ始めていなければ、置いた順のまま。
    #[test]
    fn a_track_begun_before_the_one_it_was_placed_after_does_not_wait_for_it() {
        let mut x = reservation("x", 1, &["api"], 0);
        x.tags = vec![];
        let mut t = after(track("t", 2, &["api"], 1), &["x"]);
        let works = || vec![work(1, None), work(2, None)];
        let begun = || vec![bound("t", "s1")];
        let s = state(vec![x.clone(), t.clone()], works(), begun());
        assert_eq!(play(s), ["t", "x"]);
        t.auto_start = x.auto_start.clone();
        let s = state(vec![x.clone(), t.clone()], works(), begun());
        assert_eq!(play(s), ["t", "x"], "続きを待っているとき");
        let s = state(vec![x, t], works(), vec![]);
        assert_eq!(play(s), ["x", "t"], "まだ始めていないとき");
    }

    /// 始めた作業が待つ Track も、同じ区画で動いている別の作業は待つ。
    #[test]
    fn a_track_a_running_work_waits_for_still_waits_for_running_work() {
        let s = after(track("s", 1, &["a"], 0), &["x"]);
        let h = track("h", 2, &["b"], 1);
        let x = track("x", 3, &["b"], 2);
        let begun = vec![bound("s", "s1"), bound("h", "s2")];
        let works = (1..4).map(|issue| work(issue, None)).collect();
        let state = state(vec![s, h.clone(), x.clone()], works, begun);
        assert_eq!(blockers(&x, &holders(&state))[0].track, h.id);
    }

    /// 古いリファクタを「作業中」に動かしても、同じ区画でもう動いている作業より先にはならない。
    #[test]
    fn an_older_refactor_moved_to_in_progress_waits_for_the_running_work() {
        let mut r = reservation("r", 1, &["api"], 0);
        r.column = Column::InProgress;
        let a = track("a", 2, &["api"], 1);
        let works = vec![work(1, None), work(2, None)];
        let s = state(vec![r.clone(), a.clone()], works, vec![bound("a", "s1")]);
        assert_eq!(blockers(&r, &holders(&s))[0].track, a.id);
        assert!(blockers(&a, &holders(&s)).is_empty());
    }

    /// もう始めた作業が待つ Track は、どの予約よりも先に始まる。3つで待ち合って止まらない。
    #[test]
    fn a_track_a_running_work_waits_for_comes_before_the_reservations() {
        let s0 = after(track("s", 1, &["a"], 5), &["x"]);
        let mut x = reservation("x", 2, &["b", "c"], 6);
        x.tags = vec![];
        let r = reservation("r", 3, &["a", "c"], 0);
        let works = (1..4).map(|issue| work(issue, None)).collect();
        let s = state(vec![s0, x, r], works, vec![bound("s", "s1")]);
        assert_eq!(play(s), ["x", "s", "r"]);
    }

    /// 断られて何も書かれず、わけに「Track {by}」が出る。
    fn assert_refused(service: &Service, id: &str, lanes: &[&str], by: &str) {
        let before = saved(service, id);
        let why = ask(service, id, lanes).unwrap_err();
        assert!(why.contains(&format!("「Track {by}」")), "{why}");
        assert_eq!(super::super::start_gate::wait_of_refusal(&why), None);
        assert_eq!(saved(service, id), before);
    }

    /// まだ始めていない、自動の開始もない Todo の Track。
    fn todo(id: &str, issue: u32, lanes: &[&str]) -> Track {
        let mut t = track(id, issue, lanes, i64::from(issue));
        t.column = Column::Todo;
        t
    }

    /// 足した区画のせいで、いくつか先の前の Track が自分を待つことになる頼みは、区画が空いていても、待ちに入るときも断る
    /// （#2205）。
    #[test]
    fn a_lane_that_makes_an_earlier_track_wait_is_refused() {
        let deck = super::super::board_sync::tests::harness();
        let service = &deck.service;
        let a = todo("a", 1, &["api"]);
        let b = after(todo("b", 2, &["docs"]), &["a"]);
        let c = after(track("c", 3, &["web"], 3), &["b"]);
        let d = track("d", 4, &["store"], 4);
        begin(service, &[&a, &b, &c, &d], &["c", "d"]);
        // c が足す api は a が使う。すぐ前の b は a を待つので、b も c を待つことになる。
        assert_refused(service, "c", &["web", "api"], "b");
        assert_refused(service, "c", &["web", "api", "store"], "b");
        // 前の Track が使わない区画は足せる。
        assert_eq!(ask(service, "c", &["web", "ci"]), Ok(false));
    }

    /// すぐ前に置いた Track の区画を足すのも断る。追い越さない。外で進めているものは、待てば終わるので断らない（#2205）。
    #[test]
    fn a_lane_of_the_track_right_before_is_refused() {
        let deck = super::super::board_sync::tests::harness();
        let service = &deck.service;
        let x = todo("x", 1, &["api"]);
        let t = after(track("t", 2, &["web"], 2), &["x"]);
        begin(service, &[&x, &t], &["t"]);
        assert_refused(service, "t", &["web", "api"], "x");
        let mut x = x;
        x.column = Column::InProgress;
        put(service, &[&x]);
        assert!(ask(service, "t", &["web", "api"]).is_ok());
    }

    /// 「作業中」の列で自動の開始を待つものは、まだ始まっていないものと数える（#2205）。
    #[test]
    fn a_track_waiting_to_start_in_progress_is_not_work_done_outside() {
        let mut x = reservation("x", 1, &["api"], 0);
        (x.tags, x.column) = (vec![], Column::InProgress);
        let t = after(track("t", 2, &["api"], 1), &["x"]);
        let works = vec![work(1, None), work(2, None)];
        let s = state(vec![x, t], works, vec![bound("t", "s1")]);
        assert_eq!(play(s), ["t", "x"]);
    }

    /// あとに置いた作業中の Track の区画を足すと順番が逆になるので断る。置いた順番がないか、前から追い越すと決まっていれば、
    /// 待たせる（#2205）。
    #[test]
    fn a_lane_of_a_running_track_placed_after_is_refused_only_when_it_reverses_the_order() {
        for (placed, before, refused) in [
            (true, &[][..], true),
            (false, &[][..], false),
            (true, &["web"][..], false),
        ] {
            let deck = super::super::board_sync::tests::harness();
            let service = &deck.service;
            let x = todo("x", 1, before);
            let mut t = track("t", 2, &["web"], 2);
            if placed {
                t = after(t, &["x"]);
            }
            begin(service, &[&x, &t], &["t"]);
            if refused {
                assert_refused(service, "x", &["web"], "t");
            } else {
                assert_eq!(ask(service, "x", &["web"]), Ok(true), "{placed} {before:?}");
            }
        }
    }

    /// Deck が足した前の Track は、待っていた区画を手放す頼みでは数えない（#2205）。
    #[test]
    fn a_wait_deck_added_does_not_refuse_the_request_that_drops_the_lane() {
        let deck = super::super::board_sync::tests::harness();
        let service = &deck.service;
        let a = todo("a", 1, &["docs"]);
        let held = after(track("h", 2, &["web"], 2), &["a"]);
        let s = track("s", 3, &["api"], 3);
        begin(service, &[&a, &held, &s], &["h", "s"]);
        assert_eq!(ask(service, "s", &["api", "web"]), Ok(true));
        assert_eq!(saved(service, "s").after, std::slice::from_ref(&held.id));

        let state = lock(&service.inner).store.state().unwrap();
        let asked = ["api".to_owned(), "docs".to_owned()];
        refuse_mutual(&state, &saved(service, "s"), Some(&asked)).unwrap();
        assert_eq!(ask(service, "s", &["api", "docs"]), Ok(false));
        // 頼みの時点では残し、見回りが外す。
        assert_eq!(saved(service, "s").after, std::slice::from_ref(&held.id));
        service.drop_stale_lane_waits().unwrap();
        assert!(saved(service, "s").after.is_empty());
    }

    /// Preview に残ったまま自動の開始を待つ Track は、PR が merge されずに閉じても、Issue を閉じない PR が merge されても、
    /// Done に入らない。外で進めていると数えると、後ろの作業はそれを、それは区画を待って、どちらも始まらない（#2205）。
    #[test]
    fn a_track_left_in_preview_and_waiting_to_start_does_not_block_the_one_after_it() {
        for (pr, continuation) in [(PrState::Closed, false), (PrState::Merged, true)] {
            let mut x = reservation("x", 1, &["api"], 0);
            (x.tags, x.column) = (vec![], Column::Preview);
            x.links.push(TrackLink {
                item: TrackItem::Pr(GitHubItem::new(repo(), IssueNumber(10))),
                origin: LinkOrigin::Auto,
            });
            let mut t = after(track("t", 2, &["api"], 1), &["x"]);
            t.auto_start = continuation.then_some(AutoStart {
                prompt: None,
                started: None,
            });
            let works = vec![work(1, Some(pr)), work(2, None)];
            let s = state(vec![x, t], works, vec![bound("t", "s1")]);
            assert_eq!(play(s), ["t", "x"], "{pr:?}");
        }
    }

    /// 外で進めていたのを Todo に戻しても、待っていた続きは待たせたままにする。Idea に戻せば待たない（#2205）。
    #[test]
    fn a_continuation_keeps_waiting_for_work_moved_back_to_todo() {
        let x = track("x", 1, &["api"], 0);
        let mut t = after(track("t", 2, &["api"], 1), &["x"]);
        t.auto_start = Some(AutoStart {
            prompt: None,
            started: None,
        });
        let moved = |x: &Track, column: Column| {
            let mut moved = x.clone();
            moved.column = column;
            super::super::tracks::mark_manual_move(x.column, &mut moved);
            moved
        };
        let waits = |x: &Track, t: &Track| {
            let works = vec![work(1, None), work(2, None)];
            let s = state(vec![x.clone(), t.clone()], works, vec![bound("t", "s1")]);
            !track_order::waited_tracks(t, &s).is_empty()
        };
        let back = moved(&x, Column::Todo);
        assert!(waits(&x, &t) && waits(&back, &t));
        assert!(!waits(&moved(&back, Column::Idea), &t));
        // はじめから Todo のものは待たない。
        assert!(!waits(&todo("x", 1, &["api"]), &t));
        // 続きを待っていない作業中の Track の PR の順番は、これまでどおり。
        let mut running = t.clone();
        running.auto_start = None;
        assert!(!waits(&back, &running));

        // x を始める頼みは、順番が逆になるので断る。
        let deck = super::super::board_sync::tests::harness();
        let service = &deck.service;
        begin(service, &[&back, &t], &["t"]);
        assert_refused(service, "x", &["api"], "t");
    }

    /// 停止のあとに届いた開始は、区画も待ちの設定も書かずに断る（#877）。
    #[test]
    fn a_paused_bot_claims_no_lanes() {
        let h = super::super::board_sync::tests::harness();
        let service = &h.service;
        let mine = track("t1", 1, &[], 0);
        {
            let mut inner = lock(&service.inner);
            let event = DeckEvent::TrackUpdated(mine.clone());
            service.record(&mut inner, at(0), event).unwrap();
        }
        let lanes = ["store".to_string()];
        let claim = || service.claim_lanes(&mine.id, Some(&lanes), "始める", false);
        let saved = || {
            let tracks = lock(&service.inner).store.state().unwrap().tracks;
            tracks.into_iter().find(|t| t.id == mine.id).unwrap().lanes
        };
        service.bot_test_pause_now();
        let refused = claim().unwrap_err().message;
        assert!(refused.starts_with("bot_pause_fenced"), "{refused}");
        assert!(saved().is_empty());
        service.bot_drive().unwrap();
        service.bot_test_command(BotOperation::Resume);
        assert_eq!(claim().unwrap(), None);
        assert_eq!(saved(), lanes);
    }
}
