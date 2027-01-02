//! Track の API、取得した Issue から Track を作る処理、看板のカードの計算。
//!
//! 保存するのは [`Track`] だけで、[`TrackCard`] のほかの欄は応答を作るたびに計算する。列を変える
//! 書き込みは、出来事と同じトランザクションで GitHub Projects へ書く待ち（outbox）に積む。

use std::collections::{HashMap, HashSet};
use std::hash::{BuildHasher, RandomState};

use crate::check_model;
use deck_api::*;
use deck_store::{BoardMove, DeckStore, IdempotentResponse, StoreWrite, StoredState, TrackRecord};

use super::stall_watch::STALL_PREFIX;
use super::start_waits::MarkedBy;
use super::{
    Inner, Service, batch, board_sync, check_doc_path, internal, invalid, lane_lock, lane_plan,
    lock, measurement, not_found, stall_watch::LEFT_NOTICE_SECS, stored_project, track_order,
};

mod done;
mod progress;
mod triage;

pub(super) use done::finish_tracks;
pub(in crate::service) use done::{kept_open, mark_manual_move};
pub(in crate::service) use progress::AUTHOR as MILESTONE_AUTHOR;
pub(super) use progress::ProgressMemory;
pub(in crate::service) use progress::column_name;

/// `sort_key` で、更新の新しい順に並べるために時刻を引く値。12桁の秒に収まる最大値。
const SORT_TIME_MAX: i64 = 999_999_999_999;

/// 1回の書き込みで変える Track。
pub(super) struct Change {
    track: Track,
    /// 変わらなければ出来事を記録しない。
    changed: bool,
    /// GitHub Projects へ列を書く項目。
    moved: Vec<GitHubItem>,
    /// 変える前の列（新しい Track なら `None`）。採用のラベルを決める（[`board_sync::adopted_label`]）。
    before: Option<Column>,
}

impl Change {
    /// 区画を書いた Track にする（dot が作る Track、`lane_lock.rs`）。
    pub(super) fn with_lanes(mut self, lanes: Vec<String>) -> Self {
        self.track.lanes = lanes;
        self
    }

    /// この変更で残す出所の記録（#319）。新しい Track なら作った人を、Idea から（新しい Track なら
    /// 作るときに）Todo・作業中・Preview へ上げたなら採用を、`by` の名で残す。変わらない変更は何も
    /// 残さない。
    pub(super) fn records(
        &self,
        by: &TrackActor,
        approval: Option<&str>,
        now: Timestamp,
    ) -> Vec<TrackRecord> {
        let mut records = Vec::new();
        if !self.changed {
            return records;
        }
        let track = self.track.id.clone();
        if self.before.is_none() {
            records.push(TrackRecord::Created {
                track: track.clone(),
                by: by.clone(),
            });
        }
        let from_idea = self.before.is_none_or(|column| column == Column::Idea);
        if from_idea && super::merge_queue::adopted_column(self.track.column) {
            records.push(TrackRecord::Adopted {
                track,
                adoption: TrackAdoption {
                    at: now,
                    by: by.clone(),
                    approval: approval.map(str::to_owned),
                },
            });
        }
        records
    }

    fn none(track: Track) -> Self {
        Change {
            before: Some(track.column),
            track,
            changed: false,
            moved: Vec::new(),
        }
    }
}

impl Service {
    pub fn create_track(&self, request: CreateTrackRequest) -> Result<Track, ApiError> {
        let print = Self::fingerprint(TrackRoute::CreateTrack, "", &request);
        self.write_track(&request.idempotency_key, print, |inner, _, now| {
            new_track(inner, &request, now)
        })
    }

    /// Track の出所（`GET /v2/track-provenance`）：作った人と採用の記録（#319）と、作業セッションの起動の
    /// 記録（#225）。しまった Track は、ない Track と同じ扱い。
    pub fn track_provenance(&self, id: &TrackId) -> Result<TrackProvenanceDetail, ApiError> {
        let inner = lock(&self.inner);
        let state = self.provenance_state(&inner)?;
        provenance_detail(&*inner.store, &state, stored_track(&state, id)?)
    }

    /// PR につながる Track の出所（#225、`GET /v2/pr-provenance`）。
    pub fn pr_provenance(&self, pr: GitHubItem) -> Result<PrProvenance, ApiError> {
        let inner = lock(&self.inner);
        let state = self.provenance_state(&inner)?;
        let tracks = tracks_with_pr(&state, &pr)
            .map(|track| provenance_detail(&*inner.store, &state, track))
            .collect::<Result<_, _>>()?;
        Ok(PrProvenance { pr, tracks })
    }

    /// 出さないセッションを除いた状態。
    fn provenance_state(&self, inner: &Inner) -> Result<StoredState, ApiError> {
        let mut state = inner.store.state()?;
        let hidden = self.hidden_ids(&state);
        state.sessions.retain(|s| !hidden.contains(&s.id));
        Ok(state)
    }

    pub fn update_track(
        &self,
        id: &TrackId,
        request: UpdateTrackRequest,
    ) -> Result<Track, ApiError> {
        let print = Self::fingerprint(TrackRoute::UpdateTrack, &id.0, &request);
        self.write_track(&request.idempotency_key, print, |_, state, now| {
            updated_track(state, id, &request, now)
        })
    }

    /// 手で付けた link にする。自動で付いた link を指定すると、手で付けたものに変わる。
    pub fn add_track_link(
        &self,
        id: &TrackId,
        request: TrackLinkRequest,
    ) -> Result<Track, ApiError> {
        let _writes = lock(&self.runtime);
        self.add_track_link_held(id, request)
    }

    /// [`Self::add_track_link`] を、`runtime` のロックを持ったまま呼ぶ（dot の書き込みから）。
    pub(super) fn add_track_link_held(
        &self,
        id: &TrackId,
        request: TrackLinkRequest,
    ) -> Result<Track, ApiError> {
        let print = Self::fingerprint(TrackRoute::AddTrackLink, &id.0, &request);
        self.write_track_held(&request.idempotency_key, print, |_, state, now| {
            if let TrackItem::Doc(doc) = &request.item {
                check_doc_path(&doc.path)?;
            }
            let mut track = stored_track(state, id)?.clone();
            let mut moved = Vec::new();
            match track.links.iter_mut().find(|l| l.item == request.item) {
                Some(link) if link.origin == LinkOrigin::Manual => {
                    return Ok(Change::none(track));
                }
                Some(link) => link.origin = LinkOrigin::Manual,
                None => {
                    // 足した項目にも、Track の今の列を書く。
                    moved.extend(request.item.github().cloned());
                    track.links.push(TrackLink {
                        item: request.item.clone(),
                        origin: LinkOrigin::Manual,
                    });
                }
            }
            track.updated_at = now;
            Ok(Change {
                before: Some(track.column),
                track,
                changed: true,
                moved,
            })
        })
    }

    pub fn remove_track_link(
        &self,
        id: &TrackId,
        request: TrackLinkRequest,
    ) -> Result<Track, ApiError> {
        let print = Self::fingerprint(TrackRoute::RemoveTrackLink, &id.0, &request);
        self.write_track(&request.idempotency_key, print, |_, state, now| {
            let mut track = stored_track(state, id)?.clone();
            let count = track.links.len();
            track.links.retain(|link| link.item != request.item);
            if track.links.len() == count {
                return Err(not_found("その link"));
            }
            track.updated_at = now;
            Ok(Change {
                before: Some(track.column),
                track,
                changed: true,
                moved: Vec::new(),
            })
        })
    }

    /// 前の Track と自動で始める設定を置き換える。自動で始めた結果は消え、条件がそろえばもう一度始める。
    pub fn set_track_after(
        &self,
        id: &TrackId,
        request: SetTrackAfterRequest,
    ) -> Result<Track, ApiError> {
        let print = Self::fingerprint(TrackRoute::SetTrackAfter, &id.0, &request);
        let _writes = lock(&self.runtime);
        let added = lock(&self.start_waits).all_added();
        let mut kept = None;
        let track = self.write_track_held(&request.idempotency_key, print, |_, state, now| {
            let before = stored_track(state, id)?;
            let mut track = track_order::with_after(state, before, &request, &added)?;
            lane_lock::unkept_order(state, before, &track)?;
            kept = Some(lane_lock::still_added(&added, before, &mut track, None));
            if &track == before {
                return Ok(Change::none(track));
            }
            track.updated_at = now;
            Ok(Change {
                before: Some(track.column),
                track,
                changed: true,
                moved: Vec::new(),
            })
        })?;
        if let Some(kept) = kept {
            lock(&self.start_waits).set_added(id, kept);
        }
        self.mark_start(&track, MarkedBy::UserSet, None);
        Ok(track)
    }

    /// merge でぶつかりそうな組の後の Track を、先の Track が終わるまで待たせる（#248、
    /// `overlap_watch.rs`）。前の Track に `earlier` を足し、終わったら `prompt` で自動で続ける印を付け、
    /// 作業中なら Todo に戻す。利用者が判断待ちで選んだ変更として記録する。`runtime` のロックを持ったまま
    /// 呼ぶ。
    pub(super) fn hold_track_after(
        &self,
        later: &TrackId,
        earlier: &TrackId,
        prompt: &str,
        key: &IdempotencyKey,
    ) -> Result<Track, ApiError> {
        let print = format!("hold-track-after:{}:{}", later.0, earlier.0);
        let added = lock(&self.start_waits).all_added();
        let mut kept = None;
        let track = self.write_track_held(key, print, |_, state, now| {
            let before = stored_track(state, later)?;
            if !matches!(
                before.column,
                Column::Todo | Column::InProgress | Column::Preview
            ) {
                return Err(invalid(format!(
                    "Track「{}」はもう Todo でも作業中でも Preview でもない",
                    before.title
                )));
            }
            let mut after = before.after.clone();
            if !after.contains(earlier) {
                after.push(earlier.clone());
            }
            let request = SetTrackAfterRequest {
                after,
                auto_start: true,
                prompt: Some(prompt.to_owned()),
                idempotency_key: key.clone(),
            };
            let mut track = track_order::with_after(state, before, &request, &added)?;
            kept = Some(lane_lock::still_added(
                &added,
                before,
                &mut track,
                Some(earlier),
            ));
            if track.column == Column::InProgress {
                track.column = Column::Todo;
            }
            mark_manual_move(before.column, &mut track);
            if &track == before {
                return Ok(Change::none(track));
            }
            let moved = if track.column == before.column {
                Vec::new()
            } else {
                github_items(&track)
            };
            track.updated_at = now;
            Ok(Change {
                before: Some(before.column),
                track,
                changed: true,
                moved,
            })
        })?;
        if let Some(kept) = kept {
            lock(&self.start_waits).set_added(later, kept);
        }
        self.mark_start(&track, MarkedBy::UserSet, None);
        Ok(track)
    }

    /// 再送の確認、読み取り、書き込みを、`inner` を持ったまま行う。取得（`fetch_works_locked`）も
    /// `inner` を持って Track を書くので、間に手放すと、どちらかの変更が消える。
    fn write_track(
        &self,
        key: &IdempotencyKey,
        request: String,
        run: impl FnOnce(&Inner, &StoredState, Timestamp) -> Result<Change, ApiError>,
    ) -> Result<Track, ApiError> {
        let _writes = lock(&self.runtime);
        self.write_track_held(key, request, run)
    }

    /// `runtime` のロックを持ったまま呼ぶ。
    fn write_track_held(
        &self,
        key: &IdempotencyKey,
        request: String,
        run: impl FnOnce(&Inner, &StoredState, Timestamp) -> Result<Change, ApiError>,
    ) -> Result<Track, ApiError> {
        let mut inner = lock(&self.inner);
        if let Some(response) = Self::replay(&inner, key, &request)? {
            return Ok(response);
        }
        let now = self.clock.now();
        let state = inner.store.state()?;
        let change = run(&inner, &state, now)?;
        // HTTP の Track の操作は利用者のもの（dot が Track に付けるのも、作らず列も変えないので残らない）。
        let records = change.records(&TrackActor::User, None, now);
        let (track, events, moves) = self.track_records(change);
        let response = Some(IdempotentResponse {
            key: key.clone(),
            response: Self::remembered(request, &track).map_err(internal)?,
        });
        let events = batch(&inner, now, events)?;
        let count = events.len();
        let rev = inner.store.write_with_records(
            now,
            StoreWrite {
                events,
                moves,
                response,

                ..StoreWrite::default()
            },
            &records,
            None,
        )?;
        self.publish(&inner, rev, count)?;
        Ok(track)
    }

    /// Track の変更から、記録する出来事と、GitHub Projects へ書く列を作る。呼ぶ側は、変更を作る
    /// ために読んだときから記録するまで `inner` を持つ。
    pub(super) fn track_records(&self, change: Change) -> (Track, Vec<DeckEvent>, Vec<BoardMove>) {
        let Change {
            track,
            changed,
            moved,
            before,
        } = change;
        let label = board_sync::adopted_label(before, track.column);
        let moves = match self.boards.get(&track.project) {
            Some(board) => moved
                .into_iter()
                .map(|item| BoardMove {
                    board: board.clone(),
                    item,
                    column: track.column,
                    label,
                })
                .collect(),
            None => Vec::new(),
        };
        let events = if changed {
            vec![DeckEvent::TrackUpdated(track.clone())]
        } else {
            Vec::new()
        };
        (track, events, moves)
    }
}

impl Service {
    /// 新しい Issue の作業と、その Issue の Track の変更を1つの書き込みで記録する。`link_to` を渡すと、
    /// Issue をその Track に付け（手で付けた扱い）、Track の今の列を GitHub Projects にも書く。
    /// 渡さなければ、取得と同じ決め方（[`tracks_from_works`]）で Issue の Track を作る。`link_to` が
    /// 使えない（ない、しまった、別の企画）ときは作業だけを記録し、付けるのは呼ぶ側に任せる。
    /// 呼ぶ側が `inner` を持つ。
    pub(super) fn record_new_issue(
        &self,
        inner: &mut Inner,
        state: &StoredState,
        work: WorkSummary,
        link_to: Option<&TrackId>,
        now: Timestamp,
    ) -> Result<(), ApiError> {
        let item = GitHubItem::new(work.work.repo.clone(), work.work.issue);
        let issue = TrackItem::Issue(item.clone());
        let (events, moves) =
            match link_to {
                None => {
                    // 保存に残る、Track のないほかの作業の Track は、次の取得に任せる。
                    let created = tracks_from_works(state, std::slice::from_ref(&work), now)
                        .into_iter()
                        .filter(|track| track.links.iter().any(|link| link.item == issue))
                        .map(DeckEvent::TrackUpdated);
                    (created.collect::<Vec<_>>(), Vec::new())
                }
                Some(id) => match state.tracks.iter().find(|t| {
                    &t.id == id && t.archived_at.is_none() && t.project == work.work.project
                }) {
                    Some(track) if !track.links.iter().any(|link| link.item == issue) => {
                        let mut track = track.clone();
                        track.links.push(TrackLink {
                            item: issue,
                            origin: LinkOrigin::Manual,
                        });
                        track.updated_at = now;
                        let (_, events, moves) = self.track_records(Change {
                            before: Some(track.column),
                            track,
                            changed: true,
                            moved: vec![item],
                        });
                        (events, moves)
                    }
                    _ => (Vec::new(), Vec::new()),
                },
            };
        let events: Vec<DeckEvent> = std::iter::once(DeckEvent::WorkUpdated(work))
            .chain(events)
            .collect();
        let events = batch(inner, now, events)?;
        let count = events.len();
        let rev = inner.store.write(
            now,
            StoreWrite {
                events,
                moves,
                response: None,

                ..StoreWrite::default()
            },
        )?;
        self.publish(inner, rev, count)?;
        Ok(())
    }
}

/// 新しく付ける優先度を確かめる。前の版が保存先を読めなくなる値（[`Priority::WRITABLE`] にない）は断る。
pub(super) fn check_priority(priority: Option<Priority>) -> Result<(), ApiError> {
    match priority.filter(|p| !p.is_writable()) {
        Some(refused) => Err(invalid(format!(
            "優先度 p{}（{}）はこの版ではまだ付けられない（p1〜p3 を使う）",
            refused.value(),
            refused.label()
        ))),
        None => Ok(()),
    }
}

pub(super) fn new_track(
    inner: &Inner,
    request: &CreateTrackRequest,
    now: Timestamp,
) -> Result<Change, ApiError> {
    let title = track_title(&request.title)?;
    stored_project(inner, &request.project)?;
    check_priority(request.priority)?;
    if let Some(model) = &request.model {
        check_model(model).map_err(invalid)?;
    }
    let mut links: Vec<TrackLink> = Vec::new();
    for item in &request.links {
        if let TrackItem::Doc(doc) = item {
            check_doc_path(&doc.path)?;
        }
        if !links.iter().any(|link| &link.item == item) {
            links.push(TrackLink {
                item: item.clone(),
                origin: LinkOrigin::Manual,
            });
        }
    }
    let track = Track {
        id: new_track_id(now),
        project: request.project.clone(),
        title,
        column: request.column,
        priority: request.priority,
        tags: request.tags.clone(),
        links,
        created_at: now,
        updated_at: now,
        archived_at: None,
        after: Vec::new(),
        auto_start: None,
        lanes: vec![],
        model: request.model.clone(),
    };
    Ok(Change {
        moved: github_items(&track),
        before: None,
        track,
        changed: true,
    })
}

pub(super) fn updated_track(
    state: &StoredState,
    id: &TrackId,
    request: &UpdateTrackRequest,
    now: Timestamp,
) -> Result<Change, ApiError> {
    if request.clear_priority && request.priority.is_some() {
        return Err(invalid("priority と clear_priority は一緒に指定できない"));
    }
    if request.clear_model && request.model.is_some() {
        return Err(invalid("model と clear_model は一緒に指定できない"));
    }
    if let Some(model) = &request.model {
        check_model(model).map_err(invalid)?;
    }
    let before = stored_track(state, id)?;
    let mut track = before.clone();
    if let Some(title) = &request.title {
        track.title = track_title(title)?;
    }
    if let Some(column) = request.column {
        track.column = column;
    }
    // 今の値と同じなら、付け直しではないので通す。
    if request.priority != before.priority {
        check_priority(request.priority)?;
    }
    if request.priority.is_some() || request.clear_priority {
        track.priority = request.priority;
    }
    if let Some(tags) = &request.tags {
        track.tags = tags.clone();
    }
    if request.model.is_some() || request.clear_model {
        track.model = request.model.clone();
    }
    mark_manual_move(before.column, &mut track);
    if &track == before {
        return Ok(Change::none(track));
    }
    let moved = if track.column == before.column {
        Vec::new()
    } else {
        github_items(&track)
    };
    track.updated_at = now;
    Ok(Change {
        before: Some(before.column),
        track,
        changed: true,
        moved,
    })
}

fn track_title(title: &str) -> Result<String, ApiError> {
    let title = title.trim();
    if title.is_empty() {
        return Err(invalid("Track の題名が空"));
    }
    Ok(title.to_owned())
}

pub(super) fn stored_track<'a>(
    state: &'a StoredState,
    id: &TrackId,
) -> Result<&'a Track, ApiError> {
    state
        .tracks
        .iter()
        .find(|track| &track.id == id)
        .ok_or_else(|| not_found(format!("Track {id}")))
}

/// PR につながる Track：PR をつないだものと、PR が今対応している作業の Issue をつないだもの。PR の link は
/// 1つの Track にしか付かないので、1つの PR が2つの Issue を閉じるときや、PR を手で別の Track に
/// つないだときは、Issue の側から見つかるものと合わせて2つ以上になる。
fn tracks_with_pr<'a>(
    state: &'a StoredState,
    pr: &'a GitHubItem,
) -> impl Iterator<Item = &'a Track> {
    let issues: HashSet<GitHubItem> = state
        .works
        .iter()
        .filter(|work| pr_of(work).as_ref() == Some(pr))
        .map(issue_of)
        .collect();
    state.tracks.iter().filter(move |track| {
        track.links.iter().any(|link| match &link.item {
            TrackItem::Pr(item) => item == pr,
            TrackItem::Issue(item) => issues.contains(item),
            TrackItem::Doc(_) => false,
        })
    })
}

/// Track の出所に、カードに出る作業セッションの起動の記録を足す（#225）。起動の記録を読めないときは、
/// 「記録なし」と取り違えないよう失敗にする。
fn provenance_detail(
    store: &dyn DeckStore,
    state: &StoredState,
    track: &Track,
) -> Result<TrackProvenanceDetail, ApiError> {
    let mut cards = card_sessions(track, state);
    cards.sort_by(|a, b| {
        (a.started_at.is_none(), a.started_at, &a.session.0).cmp(&(
            b.started_at.is_none(),
            b.started_at,
            &b.session.0,
        ))
    });
    let sessions = cards
        .into_iter()
        .map(|card| {
            let last_model = state
                .sessions
                .iter()
                .find(|session| session.id == card.session)
                .and_then(|session| session.model.clone());
            Ok(SessionProvenance {
                launches: store.launch_stamps(&card.session)?,
                session: card.session,
                started_at: card.started_at,
                last_model,
            })
        })
        .collect::<Result<_, ApiError>>()?;
    Ok(TrackProvenanceDetail {
        provenance: store.track_provenance(&track.id)?,
        sessions,
    })
}

fn new_track_id(now: Timestamp) -> TrackId {
    let random = RandomState::new().hash_one(now.unix_secs());
    TrackId(format!("tr{:x}-{random:016x}", now.unix_secs()))
}

fn github_items(track: &Track) -> Vec<GitHubItem> {
    links_of(track).cloned().collect()
}

/// 見送りのラベルが付いた作業か（#163）。
pub(super) fn declined(work: &WorkSummary) -> bool {
    work.tags.iter().any(|tag| tag.0 == IDEA_DECLINED_LABEL)
}

/// `fetched` が `stored` より新しい更新時刻か。どちらかが分からなければ新しくないとみなす。
fn newer(fetched: Option<Timestamp>, stored: Option<Timestamp>) -> bool {
    matches!((fetched, stored), (Some(fetched), Some(stored)) if fetched > stored)
}

fn issue_of(work: &WorkSummary) -> GitHubItem {
    GitHubItem::new(work.work.repo.clone(), work.work.issue)
}

pub(super) fn pr_of(work: &WorkSummary) -> Option<GitHubItem> {
    let pr = work.pr.as_ref()?;
    Some(GitHubItem::new(
        work.work.repo.clone(),
        IssueNumber(pr.number),
    ))
}

/// `work` が `item` の Issue の作業か。企画の全部の Track と作業を見比べる所で使うので、先に番号だけを比べる
/// （[`GitHubItem`] を作ると、名前の写しを毎回作る）。
pub(super) fn is_issue(work: &WorkRef, item: &GitHubItem) -> bool {
    work.issue == item.number() && GitHubItem::new(work.repo.clone(), work.issue) == *item
}

/// 作業を Issue と PR から引く表。Track 1つごとに全部の作業を見ると、件数の2乗で重くなる（#2451）。
/// 引いた作業は、一覧の順に並べる。
pub(super) struct WorkIndex<'a> {
    works: &'a [WorkSummary],
    issues: HashMap<GitHubItem, Vec<usize>>,
    prs: HashMap<GitHubItem, Vec<usize>>,
}

impl<'a> WorkIndex<'a> {
    pub(super) fn of(works: &'a [WorkSummary]) -> Self {
        let mut index = Self {
            works,
            issues: HashMap::with_capacity(works.len()),
            prs: HashMap::new(),
        };
        for (at, work) in works.iter().enumerate() {
            index.issues.entry(issue_of(work)).or_default().push(at);
            if let Some(pr) = pr_of(work) {
                index.prs.entry(pr).or_default().push(at);
            }
        }
        index
    }

    /// `item` の Issue の作業。
    fn issue(&self, item: &GitHubItem) -> impl Iterator<Item = &'a WorkSummary> {
        let found = self.issues.get(item).into_iter().flatten();
        found.map(|at| &self.works[*at])
    }

    /// Track につないだ PR を持つ作業。
    fn with_prs(&self, track: &Track) -> Vec<&'a WorkSummary> {
        let found = links_of(track).filter_map(|item| self.prs.get(item));
        self.pick(found.flatten().copied().collect())
    }

    /// Track につないだ Issue の作業と、つないだ PR を持つ作業。
    fn of_track(&self, track: &Track) -> Vec<&'a WorkSummary> {
        let found = links_of(track).flat_map(|item| [self.issues.get(item), self.prs.get(item)]);
        self.pick(found.flatten().flatten().copied().collect())
    }

    fn pick(&self, mut found: Vec<usize>) -> Vec<&'a WorkSummary> {
        found.sort_unstable();
        found.dedup();
        found.into_iter().map(|at| &self.works[at]).collect()
    }
}

/// Track につないだ Issue と PR。
fn links_of(track: &Track) -> impl Iterator<Item = &GitHubItem> {
    track.links.iter().filter_map(|link| link.item.github())
}

/// 取得した作業から、記録する Track の変更を作る。`works` は今回の取得、`state` は取得の前の保存。
///
/// - どの Track にも入っていない Issue は、1つずつ Track を作って入れる。取得に出なくなった作業も
///   保存に残っているので、一緒に調べる。
/// - 作業の PR が今回の取得で新しく結びついたら、Issue の Track に自動の link を足す。
///
/// 今ある link は外しも変えもしないので、手で付けた link は残る。手で外した自動の link は、PR の
/// 結びつきが変わらない限り付け直さない。新しい Track は Idea（Done の作業は Done）で始め、GitHub の
/// Status は使わない。外の人が書いた Issue（[`WorkSummary::outside_author`]）からは Track を作らない。
pub(super) fn tracks_from_works(
    state: &StoredState,
    works: &[WorkSummary],
    now: Timestamp,
) -> Vec<Track> {
    // Issue・PR を持っている Track。ここで作る・直す Track も足していく。
    let mut holders: HashMap<GitHubItem, usize> = HashMap::new();
    let mut tracks = state.tracks.clone();
    for (index, track) in tracks.iter().enumerate() {
        for item in github_items(track) {
            holders.insert(item, index);
        }
    }
    let mut changed: Vec<usize> = Vec::new();
    let stored: HashMap<&WorkRef, &WorkSummary> =
        state.works.iter().map(|work| (&work.work, work)).collect();

    for work in works {
        let Some(pr) = pr_of(work) else { continue };
        let before = stored.get(&work.work).copied();
        if before.and_then(pr_of).as_ref() == Some(&pr) || holders.contains_key(&pr) {
            continue;
        }
        let Some(&index) = holders.get(&issue_of(work)) else {
            continue;
        };
        tracks[index].links.push(TrackLink {
            item: TrackItem::Pr(pr.clone()),
            origin: LinkOrigin::Auto,
        });
        tracks[index].updated_at = now;
        holders.insert(pr, index);
        if !changed.contains(&index) {
            changed.push(index);
        }
    }

    let fetched: HashSet<&WorkRef> = works.iter().map(|w| &w.work).collect();
    let kept = state.works.iter().filter(|w| !fetched.contains(&w.work));
    for work in works.iter().chain(kept) {
        let issue = issue_of(work);
        // 2つの企画が同じリポジトリを持つときは、先の企画の Track だけを作る。
        if holders.contains_key(&issue) {
            continue;
        }
        // 外の人が書いた Issue からは作らない。Idea に入れば bot が読むので、利用者が取り込むまで
        // 作業のままにする（#319、`docs/security.md`）。
        if work.outside_author.is_some() {
            continue;
        }
        // 見送った Issue（ラベル付き）からは作らない。見送りで Track をしまうので、作り直すと Idea に
        // 戻ってしまう（#163）。ラベルを外せば、次の取得で新しい Track を Idea で作る（しまった Track は
        // 戻さない）。取得が見送りの前に読んだ古い値でも戻さないよう、Issue の更新時刻が記録より新しく
        // ない取得では記録の作業も見る（ラベルを外すと更新時刻が進む）。
        if declined(work)
            || stored.get(&work.work).is_some_and(|stored| {
                declined(stored) && !newer(work.updated_at, stored.updated_at)
            })
        {
            continue;
        }
        let index = tracks.len();
        holders.insert(issue.clone(), index);
        let mut links = vec![TrackLink {
            item: TrackItem::Issue(issue),
            origin: LinkOrigin::Auto,
        }];
        if let Some(pr) = pr_of(work).filter(|pr| !holders.contains_key(pr)) {
            holders.insert(pr.clone(), index);
            links.push(TrackLink {
                item: TrackItem::Pr(pr),
                origin: LinkOrigin::Auto,
            });
        }
        // リファクタの Issue は、ラベルの区画を取って自動で始める。
        let (lanes, auto_start) = lane_lock::from_labels(&work.tags);
        tracks.push(Track {
            id: new_track_id(now),
            project: work.work.project.clone(),
            title: work.title.clone(),
            // GitHub の Status（Todo など）は採用の許可にしない（#299）。Done の作業（閉じた Issue）だけ
            // Done で始める。
            column: if work.column == Column::Done {
                Column::Done
            } else {
                Column::Idea
            },
            priority: work.priority,
            tags: work.tags.clone(),
            links,
            created_at: now,
            // 取り込んだ順ではなく Issue の更新の順に並ぶように、GitHub の更新時刻を引き継ぐ。
            updated_at: work.updated_at.unwrap_or(now),
            archived_at: None,
            after: Vec::new(),
            auto_start,
            lanes,
            model: None,
        });
        changed.push(index);
    }

    changed.into_iter().map(|i| tracks[i].clone()).collect()
}

/// Track につないだ Issue。
fn linked_issues(track: &Track) -> HashSet<&GitHubItem> {
    track
        .links
        .iter()
        .filter_map(|link| match &link.item {
            TrackItem::Issue(item) => Some(item),
            TrackItem::Pr(_) | TrackItem::Doc(_) => None,
        })
        .collect()
}

/// Track に直接、またはつないだ Issue の作業に紐づいたセッション。
pub(crate) fn track_session_ids<'a>(
    track: &Track,
    bindings: &'a [WorkBinding],
) -> HashSet<&'a SessionId> {
    let issues = linked_issues(track);
    bindings
        .iter()
        .filter(|binding| match &binding.target {
            BindingTarget::Track(id) => id == &track.id,
            BindingTarget::Work(work) => issues.iter().any(|issue| is_issue(work, issue)),
            BindingTarget::Project(_) => false,
        })
        .map(|binding| &binding.session)
        .collect()
}

/// 看板のカードを作る。`state` は出さないセッションを除いたもの。
/// `queueable` は、企画のその PR をマージキューに入れられる（キューを設定してある）か。
/// `elsewhere` は、動いているセッションがなくてもよい Track か（クラウドで動かしている、始めるのが順番待ちにある）。
/// `moved` は、セッションが最後に動いた時刻（[`deck_store::DeckStore::session_moved_at`] を今の版で引いたもの）。
/// `left` は、止まりの見張り（`stall_watch.rs`）が取り残しと見た Track か。
/// `from_body` は、Issue の本文から出した区画の見込み（[`lane_plan`]、#309）。
pub(super) fn track_cards(
    state: &StoredState,
    now: Timestamp,
    queueable: &dyn Fn(&ProjectId, &GitHubItem) -> bool,
    elsewhere: &dyn Fn(&TrackId) -> bool,
    moved: &dyn Fn(&SessionId) -> Option<Timestamp>,
    left: &dyn Fn(&TrackId) -> bool,
    from_body: &HashMap<GitHubItem, Vec<String>>,
) -> Vec<TrackCard> {
    let holders = lane_lock::holders(state);
    let works = WorkIndex::of(&state.works);
    let mut cards: Vec<TrackCard> = state
        .tracks
        .iter()
        .map(|track| {
            let card = track_card(
                track, state, &works, &holders, now, queueable, elsewhere, moved,
            );
            // 一覧は見張りの回ごとにしか変わらないので、その後に動いたセッションがあれば赤くしない。
            let moved_lately = track_session_ids(track, &state.bindings)
                .into_iter()
                .filter_map(moved)
                .max()
                .is_some_and(|at| at.secs_until(now) < LEFT_NOTICE_SECS);
            mark_left(card, track, left(&track.id) && !moved_lately)
        })
        .collect();
    lane_plan::fill_cards(state, &mut cards, from_body);
    cards
}

/// 見張りが取り残しと見た、作業中の列の Track のカードは、Agent の札を赤くする（ほかの理由で赤い
/// とき、判断待ちがあるとき、作業中と見えているときはそのまま）。観測が古いときの札
/// （`stale_agent`）は、古い観測で言い切らない決まりなので変えない。
fn mark_left(mut card: TrackCard, track: &Track, left: bool) -> TrackCard {
    if !left || track.column != Column::InProgress {
        return card;
    }
    let agent = &mut card.display.agent;
    if !matches!(
        agent.tone,
        CardTone::Failed | CardTone::Waiting | CardTone::Working
    ) {
        *agent = badge(LEFT_BADGE, CardTone::Failed);
    }
    card
}

/// 取り残しの Track の札。
const LEFT_BADGE: &str = "作業中だが、作業が動いていない";

#[allow(clippy::too_many_arguments)]
fn track_card(
    track: &Track,
    state: &StoredState,
    works: &WorkIndex<'_>,
    holders: &lane_lock::Holders<'_>,
    now: Timestamp,
    queueable: &dyn Fn(&ProjectId, &GitHubItem) -> bool,
    elsewhere: &dyn Fn(&TrackId) -> bool,
    moved: &dyn Fn(&SessionId) -> Option<Timestamp>,
) -> TrackCard {
    let linked = |wanted: &GitHubItem| {
        track
            .links
            .iter()
            .any(|link| link.item.github() == Some(wanted))
    };
    let issues = linked_issues(track);
    let on_issue = |work: &WorkRef| issues.iter().any(|issue| is_issue(work, issue));
    let session_ids = track_session_ids(track, &state.bindings);
    let sessions: Vec<&AgentSession> = state
        .sessions
        .iter()
        .filter(|session| session_ids.contains(&session.id))
        .collect();
    let activity = TrackCard::pick_activity(sessions.iter().map(|session| session.state));
    let picked = || {
        sessions
            .iter()
            .filter(|session| Some(session.state) == activity)
    };
    let observed_at = picked()
        .filter_map(|session| session.observed.as_ref().map(|o| o.at))
        .max();
    // 観測できていても、状態や発言が長く変わらなければ「動きがない」として出す。
    let moved_at = picked().filter_map(|session| moved(&session.id)).max();

    let mine: Vec<&AttentionItem> = state
        .open_attention
        .iter()
        .filter(|item| {
            item.work.as_ref().is_some_and(on_issue)
                || item
                    .session
                    .as_ref()
                    .is_some_and(|id| session_ids.contains(id))
        })
        .collect();
    let open_attention = mine.len() as u32;

    let pr = pick_pr(works.with_prs(track).into_iter()).cloned();

    let updated = links_of(track)
        .flat_map(|item| works.issue(item))
        .filter_map(|work| work.updated_at)
        .fold(track.updated_at, Timestamp::max);

    let freshness = Freshness::classify(observed_at, now);
    // 計測の結果を採るかの問い（#205）は、答えなくても作業が進むので、作業が待っているとは言わない
    // （止まりの見張りと同じ）。待ちの色にすると、取り残しの赤い札が隠れる。件数と並びには入れたままにする。
    let waiting = mine
        .iter()
        .any(|item| !measurement::is_measurement_ask(&item.id));
    // 作業中の列なのに、動いているセッションがない（紐づくセッションがない、またはすべて終わった・失敗した）。
    // クラウドで動かす Track（Deck のセッションを持たない）、始めるのが順番待ちにある Track、PR が merge・close で済んだ
    // Track は除く。
    let work_done = pr
        .as_ref()
        .is_some_and(|pr| matches!(pr.state, PrState::Merged | PrState::Closed));
    let stalled = track.column == Column::InProgress
        && !work_done
        && !elsewhere(&track.id)
        && sessions
            .iter()
            .all(|s| matches!(s.state, SessionState::Done | SessionState::Failed));
    // Codex の `Interrupted` は、終わる途中だけ。続きを送れる Claude の中断と分ける。
    let ending = picked().all(|session| session.provider == Provider::Codex);
    let queue = super::merge_queue::card_badge(&state.merge_queue, linked);
    // 開いている（Draft でない）PR を、まだキューにないときだけ入れられる。
    let enqueue = pr
        .as_ref()
        .filter(|pr| pr.state == PrState::Open && queue.is_none())
        .and_then(|pr| {
            track.links.iter().find_map(|link| match &link.item {
                TrackItem::Pr(item) if item.number().0 == pr.number => Some(item.clone()),
                _ => None,
            })
        })
        .filter(|item| queueable(&track.project, item));
    // キューに入る前なら、独立レビューと bot の判断のようすを出す（キューに入れるボタンは残す）。
    let queue = queue.or_else(|| super::merge_queue::review_badge(&state.pr_reviews, linked));
    let proposed_by = proposer(track, works);
    let issues = card_issues(track, works);
    let display = CardDisplay {
        tags: card_tags(&track.tags, track.column, proposed_by.is_some()),
        issue: issues.first().cloned(),
        issues,
        pr: card_pr(track, pr.as_ref()),
        agent: agent_badge(activity, freshness.is_fresh(), waiting, stalled, ending),
        stale_agent: agent_badge(activity, false, waiting, stalled, ending),
        queue,
        enqueue,
        order: track_order::card_order(track, state, holders),
        // 区画の見込みと重なりは、全部の Track を見るので [`lane_plan::fill_cards`] で埋める。
        planned_lanes: Vec::new(),
        lane_overlaps: Vec::new(),
        proposed_by,
        idea: card_idea(track, works, now),
        run: None,
    };

    TrackCard {
        display,
        activity,
        freshness,
        observed_at,
        moved_at,
        // 版の履歴を読むので、看板を作ったあとに `moved.rs` で埋める。
        done_at: None,
        // 版の履歴を読むので、看板を作ったあとに `slow_run.rs` で埋める。
        running_since: None,
        slow_at: None,
        open_attention,
        pr,
        sort_key: sort_key(track, open_attention > 0, updated),
        lane_lock: lane_lock::card_lock(track, holders),
        sessions: card_sessions(track, state),
        track: track.clone(),
    }
}

/// `track` の作業が、利用者の許可か答えを待っているか。`sessions` は Track の会話。計測の結果を採るかの問いは、答えなくても
/// 作業が進むので数えない（[`track_card`] と同じ）。止まりの見張りの知らせも、答えを待つものではないので数えない。
pub(super) fn asks_user(track: &Track, state: &StoredState, sessions: &[&AgentSession]) -> bool {
    let issues = linked_issues(track);
    let on_issue =
        |work: &WorkRef| issues.contains(&GitHubItem::new(work.repo.clone(), work.issue));
    let mine = |item: &AttentionItem| {
        let ids = sessions.iter().map(|session| &session.id);
        item.work.as_ref().is_some_and(on_issue)
            || item
                .session
                .as_ref()
                .is_some_and(|id| ids.clone().any(|own| own == id))
    };
    let asks = |s: &&AgentSession| {
        matches!(
            s.state,
            SessionState::WaitingPermission | SessionState::WaitingInput
        )
    };
    let mut open = state.open_attention.iter();
    sessions.iter().any(asks)
        || open.any(|item| {
            !item.id.0.starts_with(STALL_PREFIX)
                && !measurement::is_measurement_ask(&item.id)
                && mine(item)
        })
}

/// つないだ PR のうち、開いているものか、いちばん新しいもの。PR の状態は作業の一覧が持つ分だけ
/// 分かる。どの作業にも出ない PR は選べない。
///
/// 1つの Track だけを見るときに使う。たくさんの Track を見る所は [`WorkIndex`] で引く。
pub(super) fn linked_pr<'a>(track: &Track, works: &'a [WorkSummary]) -> Option<&'a PrRef> {
    let linked = |work: &&WorkSummary| {
        let pr = work.pr.as_ref()?;
        let mut same = links_of(track).filter(|item| item.number().0 == pr.number);
        same.find(|item| pr_of(work).as_ref() == Some(*item))
    };
    pick_pr(works.iter().filter(|work| linked(work).is_some()))
}

/// 開いているものか、いちばん新しいもの。
fn pick_pr<'a>(works: impl Iterator<Item = &'a WorkSummary>) -> Option<&'a PrRef> {
    works.filter_map(|work| work.pr.as_ref()).max_by_key(|pr| {
        (
            matches!(pr.state, PrState::Open | PrState::Draft),
            pr.number,
        )
    })
}

/// カードのタグ（3つまで）。カードのある列と同じ状態を表すタグは、列を見れば分かるので省く。
/// 提案の札を出すカード（`proposed`）では、提案のエージェントのラベルも札に出るので省く。
fn card_tags(tags: &[Tag], column: Column, proposed: bool) -> Vec<String> {
    visible_tags(tags)
        .filter(|tag| !repeats_column(tag, column))
        // 順番を待たせたままにするための内部の印。
        .filter(|tag| *tag != lane_lock::LEFT_OUTSIDE_TAG)
        .filter(|tag| !(proposed && proposer_of_label(tag).is_some()))
        .take(3)
        .map(str::to_owned)
        .collect()
}

/// 提案を立てるエージェントの名前（#289）。Issue のラベル `AIagent: <名前>` のうち、これに入る名前の
/// ものだけを提案の札にする。Duet などほかのエージェントが立てた Issue は、利用者の頼みを書いたものなので
/// 札を出さない。
const PROPOSERS: &[&str] = &["Muse"];

/// 提案したエージェントを書く Issue のラベルの頭。
const PROPOSER_LABEL_PREFIX: &str = "AIagent:";

/// ラベルが提案のエージェントのものなら、その名前（[`PROPOSERS`] の書き方にそろえる）。
fn proposer_of_label(label: &str) -> Option<&'static str> {
    let name = label.strip_prefix(PROPOSER_LABEL_PREFIX)?.trim();
    PROPOSERS
        .iter()
        .copied()
        .find(|known| known.eq_ignore_ascii_case(name))
}

/// Track の提案のエージェント。つないだ Issue のラベルを、つないだ順に見て最初に見つかったもの。
fn proposer(track: &Track, works: &WorkIndex<'_>) -> Option<String> {
    track.links.iter().find_map(|link| {
        let TrackItem::Issue(item) = &link.item else {
            return None;
        };
        works
            .issue(item)
            .filter(|w| w.work.project == track.project)
            .flat_map(|w| w.tags.iter())
            .find_map(|tag| proposer_of_label(&tag.0))
            .map(str::to_owned)
    })
}

/// 取得元がコメントを読めなかった Idea の作業に、記録してある精査と保留を残す（#163）。
///
/// 取得元は、名義が読めないときや読み失敗、起動の直後の読み失敗では精査を空で返す。Issue の更新時刻が
/// 記録と同じなら、コメントも変わっていないので、記録の精査を使う。これで、読めなかっただけで記録を
/// 消さない。GitHub の列が Idea でない作業はコメントを読まないので、更新時刻によらず記録を使う。
pub(super) fn keep_known_triage(known: &[WorkSummary], works: &mut [WorkSummary]) {
    let known: HashMap<&WorkRef, &WorkSummary> = known
        .iter()
        .filter(|stored| stored.triage.is_some())
        .map(|stored| (&stored.work, stored))
        .collect();
    for work in works.iter_mut().filter(|work| work.triage.is_none()) {
        // 取得元がコメントを読むのは GitHub の列が Idea の作業だけ。Deck の Track が Idea でも、看板の
        // Status がずれている作業ではコメントを読まないので、記録を残す（カードに出すかは Track の列で決める）。
        let unread = work.column != Column::Idea;
        if let Some(stored) = known
            .get(&work.work)
            .filter(|stored| unread || stored.updated_at == work.updated_at)
        {
            work.triage = stored.triage.clone();
        }
    }
}

/// Idea の Track のカードに出す精査と保留（#163）。つないだ Issue のうち、いちばん新しい精査と、
/// `now` の時点で続いている、いちばん新しい保留。Idea の列でない Track と、どちらもない Track では `None`。
pub(super) fn card_idea(track: &Track, works: &WorkIndex<'_>, now: Timestamp) -> Option<CardIdea> {
    if track.column != Column::Idea {
        return None;
    }
    let review = newest_review(track, works);
    let held_until = idea_triages(track, works)
        .filter_map(|triage| triage.hold.as_ref())
        .max_by_key(|hold| hold.at)
        .filter(|hold| hold.is_active(now))
        .map(|hold| hold.until);
    (review.is_some() || held_until.is_some()).then_some(CardIdea {
        recommend: review.map(|review| review.recommend),
        held_until,
        confidence: review.and_then(|review| review.confidence),
        vetted: false,
    })
}

/// Track につないだ Issue の、精査と保留の写し。
fn idea_triages<'a>(
    track: &'a Track,
    works: &'a WorkIndex<'_>,
) -> impl Iterator<Item = &'a IdeaTriage> {
    track
        .links
        .iter()
        .filter_map(|link| match &link.item {
            TrackItem::Issue(item) => Some(item),
            _ => None,
        })
        .flat_map(|item| works.issue(item))
        .filter(|w| w.work.project == track.project)
        .filter_map(|w| w.triage.as_ref())
}

/// つないだ Issue のうち、いちばん新しい精査。
pub(super) fn newest_review<'a>(
    track: &'a Track,
    works: &'a WorkIndex<'_>,
) -> Option<&'a IdeaReview> {
    idea_triages(track, works)
        .filter_map(|triage| triage.review.as_ref())
        .max_by_key(|review| review.at)
}

/// タグが列の名前か。大文字・小文字と、空白・`-`・`_` の違いは見ない。
fn repeats_column(tag: &str, column: Column) -> bool {
    let plain = tag.replace([' ', '-', '_'], "").to_lowercase();
    match column {
        Column::Idea => plain == "idea",
        Column::Todo => plain == "todo",
        Column::InProgress => plain == "inprogress" || plain == "wip",
        Column::Preview => plain == "preview",
        Column::Done => plain == "done",
    }
}

fn github_url(item: &GitHubItem, kind: &str) -> String {
    format!(
        "https://github.com/{}/{}/{kind}/{}",
        percent_encode(&item.repo().owner),
        percent_encode(&item.repo().name),
        item.number().0
    )
}

/// つないだ最初の Issue と、開く先。
/// つないだ Issue すべて（つないだ順）。
fn card_issues(track: &Track, works: &WorkIndex<'_>) -> Vec<CardIssue> {
    track
        .links
        .iter()
        .filter_map(|link| match &link.item {
            TrackItem::Issue(item) => Some(item),
            TrackItem::Pr(_) | TrackItem::Doc(_) => None,
        })
        .map(|item| {
            let work = works.issue(item).find(|w| w.work.project == track.project);
            CardIssue {
                number: item.number(),
                work: work.map(|w| w.work.clone()),
                url: github_url(item, "issues"),
            }
        })
        .collect()
}

/// Track の作業セッションの履歴（[`TrackCard::sessions`]）。Track かつないだ Issue に紐づいた
/// セッションのうち、会話用と dot を除いたもの。始めた時刻は、そのセッションを Track か Issue に
/// 紐づけた出来事のうち最初の時刻。始めた時刻の新しい順に並べ、時刻が読めないものは後ろに置く。
fn card_sessions(track: &Track, state: &StoredState) -> Vec<CardSession> {
    let issues = linked_issues(track);
    let mut started: HashMap<&SessionId, Option<Timestamp>> = HashMap::new();
    for binding in &state.bindings {
        let ours = match &binding.target {
            BindingTarget::Track(id) => id == &track.id,
            BindingTarget::Work(work) => issues.iter().any(|issue| is_issue(work, issue)),
            BindingTarget::Project(_) => false,
        };
        if !ours {
            continue;
        }
        let at = state.bound_at.get(binding).copied();
        let first = started.entry(&binding.session).or_insert(at);
        *first = match (*first, at) {
            (Some(a), Some(b)) => Some(a.min(b)),
            (a, b) => a.or(b),
        };
    }
    let mut sessions: Vec<CardSession> = state
        .sessions
        .iter()
        .filter(|session| {
            !matches!(
                session.role,
                Some(SessionRole::Chat | SessionRole::Coordinator)
            )
        })
        .filter_map(|session| {
            let started_at = *started.get(&session.id)?;
            Some(CardSession {
                session: session.id.clone(),
                name: session.name.clone(),
                state: session.state,
                started_at,
            })
        })
        .collect();
    // 新しい順。時刻が読めないものは後ろ、同じ時刻は ID の順にして、毎回同じ並びにする。
    sessions.sort_by(|a, b| {
        // `None` は `Some` より小さいので、新しい順にすれば後ろに来る。
        b.started_at
            .cmp(&a.started_at)
            .then(a.session.0.cmp(&b.session.0))
    });
    sessions
}

/// 選んだ PR の表示。つないだ PR の状態を知らないときは、番号だけを出す。
fn card_pr(track: &Track, pr: Option<&PrRef>) -> Option<CardPr> {
    if let Some(pr) = pr {
        let number = pr.number;
        return Some(CardPr {
            label: match pr.state {
                PrState::Draft => format!("Draft #{number}"),
                PrState::Open => format!("PR #{number}"),
                PrState::Merged => format!("PR #{number} マージ済み"),
                PrState::Closed => format!("PR #{number} クローズ"),
            },
            url: pr.url.clone(),
            ci: ci_badge(pr),
        });
    }
    let item = track.links.iter().find_map(|link| match &link.item {
        TrackItem::Pr(item) => Some(item),
        TrackItem::Issue(_) | TrackItem::Doc(_) => None,
    })?;
    Some(CardPr {
        label: format!("PR #{}（状態は未取得）", item.number().0),
        url: github_url(item, "pull"),
        ci: None,
    })
}

fn badge(label: &str, tone: CardTone) -> CardBadge {
    CardBadge {
        label: label.into(),
        tone,
    }
}

/// PR の CI の札。読めなかったものと時間切れは、成功とも失敗とも別の文言にし、理由を付ける。
fn ci_badge(pr: &PrRef) -> Option<CardBadge> {
    if let Some(note) = &pr.ci_note {
        let reason = note.reason.as_deref().unwrap_or("理由は分からない");
        return Some(match note.kind {
            CiNoteKind::Unreadable => badge(&format!("CI 読めない（{reason}）"), CardTone::Waiting),
            CiNoteKind::TimedOut => badge(&format!("CI 時間切れ（{reason}）"), CardTone::Failed),
        });
    }
    pr.ci.map(|state| match state {
        CiState::Pending => badge("CI 実行中", CardTone::Idle),
        CiState::Passed => badge("CI 成功", CardTone::Working),
        CiState::Failed => badge("CI 失敗", CardTone::Failed),
    })
}

/// カードに出す Agent の状態。`activity` がなければ「Agent 未着手」。`fresh` が偽（観測がないか古い）の
/// ときは、状態を事実として出さない。判断待ちがあれば、状態によらず待ちの色にする。
///
/// 紐づいたセッションだけを見るので、Agent の一覧に同じ企画の別のセッションが動いていても出る。文でそれと
/// 分かるようにする（#334）。
///
/// `stalled` は、作業中の列なのに動いているセッションがないこと。セッションがない、または終わった・
/// 失敗したと分かっているときは、作業が止まっていると文と色で示す（観測が古い `Done`・`Failed` は未確認のまま）。
/// `ending` は、`Interrupted` が、終わる途中の Codex であること。
fn agent_badge(
    activity: Option<SessionState>,
    fresh: bool,
    waiting: bool,
    stalled: bool,
    ending: bool,
) -> CardBadge {
    use SessionState::*;
    if stalled && !waiting {
        match activity {
            None => {
                return badge(
                    "作業中だが、この作業に紐づいたセッションがない",
                    CardTone::Failed,
                );
            }
            Some(Done | Failed) if fresh => {
                return badge(
                    "作業中だが、紐づいたセッションが終わっている",
                    CardTone::Failed,
                );
            }
            _ => {}
        }
    }
    let (label, tone) = match activity.map(|state| if fresh { state } else { Unknown }) {
        None => ("Agent 未着手", CardTone::Unknown),
        Some(Unknown) => ("Agent・未確認", CardTone::Unknown),
        Some(Queued) => ("Agent・順番待ち", CardTone::Idle),
        Some(Working) => ("Agent・作業中", CardTone::Working),
        Some(WaitingPermission) => ("Agent・許可待ち", CardTone::Waiting),
        Some(WaitingInput) => ("Agent・回答待ち", CardTone::Waiting),
        Some(Idle) => ("Agent・次の送信待ち", CardTone::Idle),
        Some(Interrupted) if ending => ("Agent・終わらせている途中", CardTone::Idle),
        Some(Interrupted) => ("Agent・中断", CardTone::Idle),
        Some(Done) => ("Agent・終了", CardTone::Done),
        Some(Failed) => ("Agent・失敗", CardTone::Failed),
    };
    badge(label, if waiting { CardTone::Waiting } else { tone })
}

/// 列の中の並び。判断待ちがあるもの、優先度の高い順、更新の新しい順。
/// 優先度は 0 が最も高く、4 いつかが最後。優先度のない Track はそのあと。
pub(super) fn sort_key(track: &Track, waiting: bool, updated: Timestamp) -> String {
    let priority = track.priority.map_or(5, |p| p.value());
    let age = SORT_TIME_MAX - updated.unix_secs().clamp(0, SORT_TIME_MAX);
    format!("{}{priority}{age:012}{}", u8::from(!waiting), track.id)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at() -> Timestamp {
        Timestamp::from_unix_secs(1_796_117_400).unwrap()
    }

    fn repo() -> RepoRef {
        RepoRef {
            owner: "o".into(),
            name: "r".into(),
        }
    }

    fn work(issue: u32, pr: Option<u32>) -> WorkSummary {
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
            tags: Vec::new(),
            pr: pr.map(|number| PrRef {
                number,
                url: String::new(),
                state: PrState::Open,
                head_sha: None,
                ci: None,
                ci_note: None,
                origin: None,
            }),
            updated_at: None,
        }
    }

    fn pr_link(number: u32, origin: LinkOrigin) -> TrackLink {
        TrackLink {
            item: TrackItem::Pr(GitHubItem::new(repo(), IssueNumber(number))),
            origin,
        }
    }

    fn agent(id: &str, state: SessionState, role: Option<SessionRole>) -> AgentSession {
        AgentSession {
            id: SessionId(id.into()),
            provider: Provider::ClaudeCode,
            role,
            ownership: Ownership::Owned(OwnedProcess { pid: 0 }),
            state,
            observed: None,
            freshness: Freshness::Stale,
            host: HostId("h".into()),
            cwd: None,
            name: Some(format!("名前 {id}")),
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
        }
    }

    /// 表から引いても、全部の作業を見比べたときと同じ作業が、同じ順に出る（#2451）。
    #[test]
    fn the_index_finds_the_same_works_as_a_full_scan() {
        let mut works: Vec<WorkSummary> = (1..=6)
            .map(|n| work(n, (n % 2 == 0).then_some(10 + n / 4)))
            .collect();
        // 名前の大文字・小文字だけが違う作業、別のリポジトリの同じ番号、別の企画の同じ Issue。
        works[1].work.repo.owner = works[1].work.repo.owner.to_uppercase();
        works[2].work.repo.name = "other".into();
        works.push(work(1, Some(11)));
        works[6].work.project = ProjectId("q".into());
        works[5].pr.as_mut().unwrap().state = PrState::Merged;
        let issue = |number| TrackLink {
            item: TrackItem::Issue(GitHubItem::new(repo(), IssueNumber(number))),
            origin: LinkOrigin::Manual,
        };
        let pr = |number| pr_link(number, LinkOrigin::Auto);
        let index = WorkIndex::of(&works);
        let base = fetched(vec![work(1, None)]).tracks.remove(0);
        for links in [
            vec![],
            vec![issue(1)],
            vec![issue(3), issue(2)],
            vec![pr(11), issue(1), pr(10)],
            vec![pr(11), pr(11), issue(99), pr(99)],
        ] {
            let track = Track {
                links,
                ..base.clone()
            };
            let items = github_items(&track);
            let has_pr = |w: &&WorkSummary| pr_of(w).is_some_and(|pr| items.contains(&pr));
            let scanned = |keep: &dyn Fn(&&WorkSummary) -> bool| -> Vec<&WorkSummary> {
                works.iter().filter(|w| keep(w)).collect()
            };
            assert_eq!(index.with_prs(&track), scanned(&has_pr));
            let either = |w: &&WorkSummary| items.contains(&issue_of(w)) || has_pr(w);
            assert_eq!(index.of_track(&track), scanned(&either));
            for item in &items {
                let same = |w: &&WorkSummary| issue_of(w) == *item;
                assert_eq!(index.issue(item).collect::<Vec<_>>(), scanned(&same));
                let named = |w: &&WorkSummary| is_issue(&w.work, item);
                assert_eq!(scanned(&named), scanned(&same));
            }
            let picked = pick_pr(scanned(&has_pr).into_iter());
            assert_eq!(linked_pr(&track, &works), picked);
        }
    }

    /// 同じ Issue が別の企画の作業にもあるとき、カードには自分の企画の作業の値だけを出す。
    #[test]
    fn a_card_takes_nothing_from_the_same_issue_in_another_project() {
        let track = fetched(vec![work(1, None)]).tracks.remove(0);
        assert_eq!(track.column, Column::Idea);
        let mut other = work(1, None);
        other.work.project = ProjectId("q".into());
        other.tags = vec![Tag("AIagent: Muse".into())];
        other.triage = Some(IdeaTriage {
            review: Some(IdeaReview {
                recommend: IdeaRecommendation::Adopt,
                text_markdown: String::new(),
                by: None,
                at: at(),
                url: String::new(),
                confidence: None,
            }),
            hold: None,
        });
        let works = [other];
        let index = WorkIndex::of(&works);
        assert_eq!(proposer(&track, &index), None);
        assert_eq!(card_idea(&track, &index, at()), None);
        assert_eq!(card_issues(&track, &index)[0].work, None);
    }

    #[test]
    fn the_card_lists_every_issue_and_the_work_sessions_newest_first() {
        let mut state = fetched(vec![work(1, None)]);
        let track = state.tracks[0].clone();
        let mut second = track.clone();
        second.links.push(TrackLink {
            item: TrackItem::Issue(GitHubItem::new(repo(), IssueNumber(2))),
            origin: LinkOrigin::Manual,
        });
        state.tracks[0] = second.clone();
        let later = |secs: i64| Timestamp::from_unix_secs(1_796_117_400 + secs).unwrap();
        let to_track = |session: &str| WorkBinding {
            target: BindingTarget::Track(track.id.clone()),
            session: SessionId(session.into()),
        };
        let to_issue = |issue: u32, session: &str| WorkBinding {
            target: BindingTarget::Work(WorkRef {
                issue: IssueNumber(issue),
                ..work(1, None).work
            }),
            session: SessionId(session.into()),
        };
        let mut bind = |binding: WorkBinding, at: Option<Timestamp>| {
            if let Some(at) = at {
                state.bound_at.insert(binding.clone(), at);
            }
            state.bindings.push(binding);
        };
        // old は Issue に先に、Track にあとで紐づけた（始めたのは先の方）。
        bind(to_issue(1, "old"), Some(later(10)));
        bind(to_track("old"), Some(later(300)));
        bind(to_issue(2, "new"), Some(later(200)));
        bind(to_track("same"), Some(later(200)));
        bind(to_track("untimed"), None);
        // 会話用と dot は出さない。ほかの Issue に紐づいたセッションも出さない。
        bind(to_track("chat"), Some(later(500)));
        bind(to_track("dot"), Some(later(500)));
        bind(to_issue(3, "elsewhere"), Some(later(500)));
        state.sessions = vec![
            agent("old", SessionState::Done, Some(SessionRole::Work)),
            agent("new", SessionState::Working, Some(SessionRole::Work)),
            agent("same", SessionState::Idle, None),
            agent("untimed", SessionState::Failed, Some(SessionRole::Work)),
            agent("chat", SessionState::Working, Some(SessionRole::Chat)),
            agent("dot", SessionState::Working, Some(SessionRole::Coordinator)),
            agent("elsewhere", SessionState::Working, Some(SessionRole::Work)),
        ];

        let card = track_cards(
            &state,
            at(),
            &|_, _| false,
            &|_| false,
            &|_| None,
            &|_| false,
            &HashMap::new(),
        )
        .remove(0);
        let shown: Vec<(&str, Option<Timestamp>)> = card
            .sessions
            .iter()
            .map(|s| (s.session.0.as_str(), s.started_at))
            .collect();
        assert_eq!(
            shown,
            [
                ("new", Some(later(200))),
                ("same", Some(later(200))),
                ("old", Some(later(10))),
                ("untimed", None),
            ]
        );
        assert_eq!(card.sessions[0].state, SessionState::Working);
        assert_eq!(card.sessions[0].name.as_deref(), Some("名前 new"));
        let numbers: Vec<u32> = card.display.issues.iter().map(|i| i.number.0).collect();
        assert_eq!(numbers, [1, 2]);
        assert_eq!(card.display.issue.as_ref(), card.display.issues.first());
        assert_eq!(card.display.issues[0].work, Some(work(1, None).work));
        assert_eq!(card.display.issues[1].work, None);
    }

    /// 作業を1回取り込んだあとの保存。
    fn fetched(works: Vec<WorkSummary>) -> StoredState {
        let mut state = StoredState::default();
        state.tracks = tracks_from_works(&state, &works, at());
        state.works = works;
        state
    }

    #[test]
    fn an_issue_by_someone_outside_gets_no_track_until_one_takes_it_in() {
        let outside = |issue: u32, pr: Option<u32>| WorkSummary {
            outside_author: Some("someone".into()),
            triage: None,
            ..work(issue, pr)
        };
        let state = fetched(vec![work(1, None), outside(2, Some(7))]);
        let issues: Vec<_> = state
            .tracks
            .iter()
            .flat_map(|track| track.links.iter().map(|link| link.item.clone()))
            .collect();
        assert_eq!(
            issues,
            [TrackItem::Issue(GitHubItem::new(repo(), IssueNumber(1)))],
            "外の人の Issue とその PR には Track を作らない（保存に残っても同じ）"
        );
        assert!(tracks_from_works(&state, &state.works, at()).is_empty());

        // 利用者が取り込んだ（Track に Issue を手で付けた）あとは、PR の自動の link が付く。
        let mut taken = state.clone();
        let mut track = taken.tracks[0].clone();
        track.id = TrackId("taken".into());
        track.links = vec![TrackLink {
            item: TrackItem::Issue(GitHubItem::new(repo(), IssueNumber(2))),
            origin: LinkOrigin::Manual,
        }];
        taken.tracks.push(track);
        taken.works = vec![work(1, None), outside(2, None)];
        let changed = tracks_from_works(&taken, &[work(1, None), outside(2, Some(7))], at());
        assert_eq!(changed.len(), 1);
        assert!(changed[0].links.contains(&pr_link(7, LinkOrigin::Auto)));
    }

    #[test]
    fn card_takes_the_moved_time_of_the_sessions_it_shows() {
        let mut state = fetched(vec![work(1, None)]);
        let track = state.tracks[0].id.clone();
        let session = |id: &str, state: SessionState, observed: i64| AgentSession {
            id: SessionId(id.into()),
            provider: Provider::ClaudeCode,
            role: Some(SessionRole::Work),
            ownership: Ownership::Owned(OwnedProcess { pid: 1 }),
            state,
            observed: Some(SessionObservation {
                at: Timestamp::from_unix_secs(at().unix_secs() + observed).unwrap(),
                source: ObservationSource::StreamJson,
            }),
            freshness: Freshness::Fresh,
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
        };
        state.sessions = vec![
            session("working", SessionState::Working, 60),
            session("idle", SessionState::Idle, 120),
        ];
        state.bindings = ["working", "idle"]
            .map(|id| WorkBinding {
                target: BindingTarget::Track(track.clone()),
                session: SessionId(id.into()),
            })
            .to_vec();
        let moved_of = |id: &SessionId| match id.0.as_str() {
            "working" => Some(at()),
            _ => Some(Timestamp::from_unix_secs(at().unix_secs() + 100).unwrap()),
        };
        let now = Timestamp::from_unix_secs(at().unix_secs() + 130).unwrap();
        let cards = track_cards(
            &state,
            now,
            &|_, _| false,
            &|_| false,
            &moved_of,
            &|_| false,
            &HashMap::new(),
        );
        // 出す状態（作業中）のセッションの時刻だけを使う。
        assert_eq!(cards[0].activity, Some(SessionState::Working));
        assert_eq!(
            cards[0].observed_at,
            Some(Timestamp::from_unix_secs(at().unix_secs() + 60).unwrap())
        );
        assert_eq!(cards[0].moved_at, Some(at()));

        // 終わる途中の Codex を、続きを送れる Claude の「中断」と言わない。どちらもいれば、続けられるほうを言う。
        for (codex, label) in [
            ([true, true], "Agent・終わらせている途中"),
            ([true, false], "Agent・中断"),
            ([false, false], "Agent・中断"),
        ] {
            for (session, codex) in state.sessions.iter_mut().zip(codex) {
                session.state = SessionState::Interrupted;
                session.provider = if codex {
                    Provider::Codex
                } else {
                    Provider::ClaudeCode
                };
            }
            let cards = track_cards(
                &state,
                now,
                &|_, _| false,
                &|_| false,
                &moved_of,
                &|_| false,
                &HashMap::new(),
            );
            assert_eq!(cards[0].display.agent.label, label);
        }

        state.bindings.clear();
        let cards = track_cards(
            &state,
            now,
            &|_, _| false,
            &|_| false,
            &moved_of,
            &|_| false,
            &HashMap::new(),
        );
        assert_eq!(cards[0].moved_at, None, "セッションがなければ省く");
    }

    #[test]
    fn sort_key_orders_priority_0_first_held_4_last_and_unassigned_after() {
        let track = |priority: Option<Priority>| Track {
            id: TrackId("t".into()),
            project: ProjectId("p".into()),
            title: "T".into(),
            column: Column::Todo,
            priority,
            tags: Vec::new(),
            links: Vec::new(),
            created_at: at(),
            updated_at: at(),
            archived_at: None,
            after: Vec::new(),
            auto_start: None,
            lanes: vec![],
            model: None,
        };
        let key = |priority: Option<Priority>| sort_key(&track(priority), false, at());
        assert!(key(Some(Priority::P0)) < key(Some(Priority::P1)));
        assert!(key(Some(Priority::P1)) < key(Some(Priority::P2)));
        assert!(key(Some(Priority::P2)) < key(Some(Priority::P3)));
        assert!(key(Some(Priority::P3)) < key(Some(Priority::P4)));
        // 4 いつかは優先度つきの最後で、優先度なしはさらにあと。
        assert!(key(Some(Priority::P4)) < key(None));
    }

    #[test]
    fn card_hides_the_tag_that_repeats_its_column() {
        let tags = [
            "kanban:x",
            "Idea",
            "In-Progress",
            "wip",
            "priority:1",
            "research",
            "ui",
        ]
        .map(|tag| Tag(tag.into()));
        assert_eq!(
            card_tags(&tags, Column::Idea, false),
            ["In-Progress", "wip", "research"]
        );
        assert_eq!(
            card_tags(&tags, Column::InProgress, false),
            ["Idea", "research", "ui"]
        );
        let inner = [lane_lock::LEFT_OUTSIDE_TAG, "ui"].map(|tag| Tag(tag.into()));
        assert_eq!(card_tags(&inner, Column::Todo, false), ["ui"]);
    }

    #[test]
    fn a_track_from_a_muse_issue_carries_the_proposal_badge() {
        let labelled = |n, labels: &[&str]| WorkSummary {
            column: Column::Idea,
            tags: labels.iter().map(|l| Tag((*l).into())).collect(),
            ..work(n, None)
        };
        let works = vec![
            labelled(1, &["区画:推定", "AIagent: Muse", "調査", "ui"]),
            labelled(2, &["AIagent: Duet", "ui"]),
            labelled(3, &["ui"]),
        ];
        let state = fetched(works);
        let card = |n: u32| {
            let cards = track_cards(
                &state,
                at(),
                &|_, _| false,
                &|_| false,
                &|_| None,
                &|_| false,
                &HashMap::new(),
            );
            cards
                .into_iter()
                .find(|c| {
                    c.track.links.iter().any(|l| {
                        l.item == TrackItem::Issue(GitHubItem::new(repo(), IssueNumber(n)))
                    })
                })
                .unwrap()
                .display
        };
        let muse = card(1);
        assert_eq!(muse.proposed_by.as_deref(), Some("Muse"));
        // 札に出したラベルはタグに重ねず、空いた分はほかのタグを出す。
        assert_eq!(muse.tags, ["区画:推定", "調査", "ui"]);
        // 利用者の頼みを書いた Duet の Issue と、ラベルのない Issue には札を出さない。
        let duet = card(2);
        assert_eq!(duet.proposed_by, None);
        assert_eq!(duet.tags, ["AIagent: Duet", "ui"]);
        assert_eq!(card(3).proposed_by, None);
    }

    #[test]
    fn an_idea_card_shows_the_newest_review_and_a_standing_hold() {
        let secs = |offset: i64| Timestamp::from_unix_secs(at().unix_secs() + offset).unwrap();
        let review = |recommend, offset| IdeaReview {
            recommend,
            text_markdown: String::new(),
            by: None,
            at: secs(offset),
            url: String::new(),
            confidence: None,
        };
        let hold = |until, offset| IdeaHold {
            until: secs(until),
            reason: None,
            at: secs(offset),
            url: String::new(),
        };
        let idea = |n, triage| WorkSummary {
            column: Column::Idea,
            triage: Some(triage),
            ..work(n, None)
        };
        let works = vec![
            idea(
                1,
                IdeaTriage {
                    review: Some(IdeaReview {
                        confidence: Some(80),
                        ..review(IdeaRecommendation::Adopt, -100)
                    }),
                    hold: Some(hold(3600, -50)),
                },
            ),
            // 日付が過ぎた保留は出さない。精査だけ出す。
            idea(
                2,
                IdeaTriage {
                    review: Some(review(IdeaRecommendation::Decline, -100)),
                    hold: Some(hold(-1, -50)),
                },
            ),
            // 精査も保留もなければ出さない。
            WorkSummary {
                column: Column::Idea,
                ..work(3, None)
            },
        ];
        let state = fetched(works);
        let cards = track_cards(
            &state,
            at(),
            &|_, _| false,
            &|_| false,
            &|_| None,
            &|_| false,
            &HashMap::new(),
        );
        let card = |n: u32| {
            cards
                .iter()
                .find(|c| {
                    c.track.links.iter().any(|l| {
                        l.item == TrackItem::Issue(GitHubItem::new(repo(), IssueNumber(n)))
                    })
                })
                .unwrap()
                .display
                .idea
                .clone()
        };
        assert_eq!(
            card(1),
            Some(CardIdea {
                recommend: Some(IdeaRecommendation::Adopt),
                held_until: Some(secs(3600)),
                confidence: Some(80),
                vetted: false,
            })
        );
        assert_eq!(
            card(2),
            Some(CardIdea {
                recommend: Some(IdeaRecommendation::Decline),
                held_until: None,
                confidence: None,
                vetted: false,
            })
        );
        assert_eq!(card(3), None);
        // Idea の列でない Track には出さない。
        let mut todo = cards
            .iter()
            .find(|c| c.display.idea.is_some())
            .unwrap()
            .track
            .clone();
        todo.column = Column::Todo;
        assert_eq!(card_idea(&todo, &WorkIndex::of(&state.works), at()), None);
    }

    #[test]
    fn a_failed_comment_read_does_not_erase_the_stored_triage() {
        let triage = IdeaTriage {
            review: Some(IdeaReview {
                recommend: IdeaRecommendation::Adopt,
                text_markdown: String::new(),
                by: None,
                at: at(),
                url: String::new(),
                confidence: None,
            }),
            hold: None,
        };
        let idea = |n| WorkSummary {
            column: Column::Idea,
            ..work(n, None)
        };
        let known = vec![
            WorkSummary {
                triage: Some(triage.clone()),
                ..idea(1)
            },
            WorkSummary {
                triage: Some(triage.clone()),
                ..idea(2)
            },
        ];
        let mut changed = idea(2);
        changed.updated_at = Some(Timestamp::from_unix_secs(at().unix_secs() + 60).unwrap());
        let mut works = vec![idea(1), changed];
        keep_known_triage(&known, &mut works);
        // 更新時刻が同じなら記録を残す。変わっていれば、読んだとおり（空）にする。
        assert_eq!(works[0].triage, Some(triage));
        assert_eq!(works[1].triage, None);
    }

    #[test]
    fn proposer_labels_are_read_loosely_but_only_for_known_proposers() {
        assert_eq!(proposer_of_label("AIagent: Muse"), Some("Muse"));
        assert_eq!(proposer_of_label("AIagent:muse"), Some("Muse"));
        assert_eq!(proposer_of_label("AIagent: Duet"), None);
        assert_eq!(proposer_of_label("Muse"), None);
    }

    #[test]
    fn card_destinations_and_labels() {
        let item = |n| GitHubItem::new(repo(), IssueNumber(n));
        let mut track = Track {
            id: TrackId("t".into()),
            project: ProjectId("p".into()),
            title: "T".into(),
            column: Column::Todo,
            priority: None,
            tags: Vec::new(),
            links: [TrackItem::Issue(item(1)), TrackItem::Pr(item(5))]
                .map(|item| TrackLink {
                    item,
                    origin: LinkOrigin::Auto,
                })
                .to_vec(),
            created_at: at(),
            updated_at: at(),
            archived_at: None,
            after: Vec::new(),
            auto_start: None,
            lanes: vec![],
            model: None,
        };
        let issue = card_issues(&track, &WorkIndex::of(&[work(1, None)])).remove(0);
        assert_eq!(issue.work, Some(work(1, None).work));
        let issue = card_issues(&track, &WorkIndex::of(&[])).remove(0);
        assert_eq!(issue.work, None);
        assert_eq!(issue.url, "https://github.com/o/r/issues/1");

        let unknown = card_pr(&track, None).unwrap();
        assert_eq!(unknown.label, "PR #5（状態は未取得）");
        assert_eq!(unknown.url, "https://github.com/o/r/pull/5");
        let merged = PrRef {
            number: 9,
            url: "u".into(),
            state: PrState::Merged,
            head_sha: None,
            ci: Some(CiState::Failed),
            ci_note: None,
            origin: None,
        };
        let known = card_pr(&track, Some(&merged)).unwrap();
        assert_eq!(known.label, "PR #9 マージ済み");
        assert_eq!(known.ci, Some(badge("CI 失敗", CardTone::Failed)));
        // 読めなかったものと時間切れは、成功・失敗と別の文言にし、わけがなければそう書く。
        let noted = |kind, reason: Option<&str>| {
            let mut pr = merged.clone();
            pr.ci_note = Some(CiNote {
                kind,
                reason: reason.map(str::to_owned),
            });
            card_pr(&track, Some(&pr)).unwrap().ci.unwrap()
        };
        assert_eq!(
            noted(CiNoteKind::Unreadable, None),
            badge("CI 読めない（理由は分からない）", CardTone::Waiting)
        );
        assert_eq!(
            noted(CiNoteKind::TimedOut, Some("test")),
            badge("CI 時間切れ（test）", CardTone::Failed)
        );

        track.links.clear();
        assert!(card_issues(&track, &WorkIndex::of(&[])).is_empty());
        assert_eq!(card_pr(&track, None), None);
    }

    #[test]
    fn agent_badge_hides_stale_state_but_keeps_the_waiting_color() {
        let working = Some(SessionState::Working);
        assert_eq!(
            agent_badge(working, true, false, false, false),
            badge("Agent・作業中", CardTone::Working)
        );
        assert_eq!(
            agent_badge(working, false, false, false, false),
            badge("Agent・未確認", CardTone::Unknown)
        );
        assert_eq!(
            agent_badge(working, false, true, false, false),
            badge("Agent・未確認", CardTone::Waiting)
        );
        assert_eq!(
            agent_badge(None, false, false, false, false),
            badge("Agent 未着手", CardTone::Unknown)
        );
    }

    #[test]
    fn a_left_behind_track_is_shown_red_unless_it_waits_or_is_already_red() {
        let mut track = Track {
            id: TrackId("t".into()),
            project: ProjectId("p".into()),
            title: "t".into(),
            column: Column::InProgress,
            priority: None,
            tags: vec![],
            links: vec![],
            created_at: at(),
            updated_at: at(),
            archived_at: None,
            after: vec![],
            auto_start: None,
            lanes: vec![],
            model: None,
        };
        let state = StoredState {
            tracks: vec![track.clone()],
            ..StoredState::default()
        };
        let card = || {
            track_cards(
                &state,
                at(),
                &|_, _| false,
                &|_| false,
                &|_| None,
                &|_| true,
                &HashMap::new(),
            )
            .remove(0)
        };
        // セッションがないときは、もとの赤い札のまま。
        assert_eq!(
            card().display.agent.label,
            "作業中だが、この作業に紐づいたセッションがない"
        );
        let idle = badge("Agent・次の送信待ち", CardTone::Idle);
        let mut shown = card();
        shown.display.agent = idle.clone();
        shown.display.stale_agent = idle.clone();
        let marked = mark_left(shown.clone(), &track, true);
        assert_eq!(marked.display.agent, badge(LEFT_BADGE, CardTone::Failed));
        // 観測が古いときの札は、古い観測で言い切らないので変えない。
        assert_eq!(marked.display.stale_agent, idle);
        // 作業中と見えているなら、そのまま（一覧は見張りの回ごとにしか変わらない）。
        let mut working = shown.clone();
        working.display.agent = badge("Agent・作業中", CardTone::Working);
        assert_eq!(
            mark_left(working.clone(), &track, true).display.agent,
            working.display.agent
        );
        // 判断待ちがある（黄色）なら、そのまま。見張りが取り残しと見ていない、作業中の列でないときも。
        let mut waiting = shown.clone();
        waiting.display.agent = badge("Agent・次の送信待ち", CardTone::Waiting);
        assert_eq!(
            mark_left(waiting.clone(), &track, true).display.agent,
            waiting.display.agent
        );
        assert_eq!(mark_left(shown.clone(), &track, false).display.agent, idle);
        track.column = Column::Preview;
        assert_eq!(mark_left(shown, &track, true).display.agent, idle);
    }

    /// 計測の結果を採るかの問いは、答えなくても作業が進むので、取り残しの赤い札を隠さない（#971）。
    #[test]
    fn a_measurement_ask_does_not_hide_that_the_track_is_left_behind() {
        let mut state = fetched(vec![work(1, None)]);
        state.tracks[0].column = Column::InProgress;
        let mut stopped = agent("s", SessionState::Idle, Some(SessionRole::Work));
        stopped.observed = Some(SessionObservation {
            at: at(),
            source: ObservationSource::StreamJson,
        });
        state.sessions = vec![stopped];
        state.bindings = vec![WorkBinding {
            target: BindingTarget::Track(state.tracks[0].id.clone()),
            session: SessionId("s".into()),
        }];
        let agent_of = |id: &str| {
            let mut state = state.clone();
            state.open_attention = vec![AttentionItem {
                id: AttentionId(id.into()),
                kind: AttentionKind::Decision,
                status: AttentionStatus::Open,
                ask: "採りますか".into(),
                options: vec![],
                multi_select: false,
                recommended: None,
                work: Some(work(1, None).work),
                session: None,
                permission: None,
                answer: None,
                created_at: at(),
                resolved_at: None,
                deadline: None,
                on_timeout: TimeoutDefault::Hold,
                premise: None,
                replaces: None,
                resolution: None,
                risk: None,
                high_impact: None,
                touches_main: None,
                by_policy: None,
                reversal: None,
                display: None,
                suggestion: None,
            }];
            let card = track_cards(
                &state,
                at(),
                &|_, _| false,
                &|_| false,
                &|_| None,
                &|_| true,
                &HashMap::new(),
            )
            .remove(0);
            // 件数と並びは変わらない。
            assert_eq!(card.open_attention, 1);
            assert!(card.sort_key.starts_with('0'));
            card.display.agent
        };
        assert_eq!(
            agent_of("measurement:track:0a:t"),
            badge(LEFT_BADGE, CardTone::Failed)
        );
        assert_eq!(agent_of("dot-ask:project-p:1").tone, CardTone::Waiting);
    }

    #[test]
    fn agent_badge_warns_when_in_progress_has_no_live_session() {
        let warn = |label: &str| badge(label, CardTone::Failed);
        // セッションがない。
        assert_eq!(
            agent_badge(None, false, false, true, false),
            warn("作業中だが、この作業に紐づいたセッションがない")
        );
        // 終わった・失敗したセッションだけ（観測が新しいとき）。
        for ended in [SessionState::Done, SessionState::Failed] {
            assert_eq!(
                agent_badge(Some(ended), true, false, true, false),
                warn("作業中だが、紐づいたセッションが終わっている")
            );
        }
        // 観測が古ければ、終わったと言い切らない。判断待ちがあれば待ちの色を優先する。
        assert_eq!(
            agent_badge(Some(SessionState::Done), false, false, true, false),
            badge("Agent・未確認", CardTone::Unknown)
        );
        assert_eq!(
            agent_badge(None, false, true, true, false),
            badge("Agent 未着手", CardTone::Waiting)
        );
        // 作業中の列でなければ、これまでどおり。
        assert_eq!(
            agent_badge(None, false, false, false, false),
            badge("Agent 未着手", CardTone::Unknown)
        );
    }

    /// GitHub の Status が Todo などでも、新しい Track は Idea で始まる。Done の作業だけ Done（#299）。
    #[test]
    fn a_new_track_starts_as_an_idea_unless_the_work_is_done() {
        let mut done = work(3, None);
        done.column = Column::Done;
        let mut in_progress = work(2, None);
        in_progress.column = Column::InProgress;
        let state = fetched(vec![work(1, None), in_progress, done]);
        let columns: Vec<Column> = state.tracks.iter().map(|t| t.column).collect();
        assert_eq!(columns, [Column::Idea, Column::Idea, Column::Done]);
    }

    #[test]
    fn a_new_pr_is_linked_once_and_stays_removed() {
        let mut state = fetched(vec![work(1, None)]);
        let now_with_pr = [work(1, Some(7))];
        let changed = tracks_from_works(&state, &now_with_pr, at());
        assert_eq!(changed.len(), 1);
        assert_eq!(changed[0].id, state.tracks[0].id);
        assert_eq!(changed[0].links[1], pr_link(7, LinkOrigin::Auto));

        // 手で外したあとは、同じ結びつきの取得では付け直さない。
        state.works = now_with_pr.to_vec();
        assert!(tracks_from_works(&state, &now_with_pr, at()).is_empty());
    }

    #[test]
    fn a_pr_held_by_another_track_is_left_there() {
        let mut state = fetched(vec![work(1, None), work(2, None)]);
        state.tracks[1].links.push(pr_link(7, LinkOrigin::Manual));
        assert!(tracks_from_works(&state, &[work(1, Some(7))], at()).is_empty());
    }

    #[test]
    fn a_fetched_refactor_issue_gets_the_lanes_of_its_labels_and_starts_by_itself() {
        let mut refactor = work(1, None);
        refactor.tags = vec![Tag("refactor".into()), Tag("lane:dot".into())];
        let mut labelled = work(2, None);
        labelled.tags = vec![Tag("lane:web".into())];
        let state = fetched(vec![refactor, labelled, work(3, None)]);
        let [r, l, plain] = state.tracks.as_slice() else {
            panic!("3つの Track: {:?}", state.tracks);
        };
        assert_eq!(r.lanes, ["dot"]);
        assert!(r.auto_start.as_ref().is_some_and(|a| a.started.is_none()));
        assert_eq!(l.lanes, ["web"]);
        assert_eq!(l.auto_start, None);
        assert!(plain.lanes.is_empty() && plain.auto_start.is_none());
    }
}
