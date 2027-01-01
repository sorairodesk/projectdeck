//! 作業と PR の状態から、Track の列（作業中・Preview）を進め、Track のスレッドに節目を書く。
//!
//! 前は統括 bot が作業の知らせのたびに `move_track` で列を動かし、クラウドのエージェントが
//! `report_progress` で節目を書いていた。どちらも Deck が知っている状態の写しなので、ここで書く。
//!
//! - 節目は、Deck の記録から決まる出来事に鍵を付けて見つける（[`milestones`]）。作業のセッションを
//!   始めた、前の Track が終わって自動で作業を始めた（もう持っているセッションへ続きを送ったときも）、
//!   PR を作った、Ready にした、マージキューに入った・外れた、merge された・閉じた。
//! - 定期の処理のたびに鍵の集まりを作り、前の回になかった鍵だけを新しい節目として扱う。起動して最初の
//!   回は今ある鍵を覚えるだけにする（止まっていたあいだの節目は書かない。`merge_queue/notices.rs` と同じ）。
//! - 列は前へ進む向きだけで、新しい節目が出たときに1回だけ動かす。作業のセッションを始めたか、Issue を
//!   閉じる PR ができたか、自動で作業を始めたら Todo から作業中へ。PR が Ready になったか、マージキューに入ったら、Todo か作業中
//!   から Preview へ。Idea は動かさない（Idea → Todo はやると決める判断なので bot が動かす）。Done への
//!   移動は `done.rs`が受け持つ。利用者が手で戻した列は、次の節目まで戻さない。
//! - GitHub Projects へは、ほかの列の変更と同じ outbox で書く。Project でもう同じか先の列にある項目には
//!   書かない。
//! - 節目は Track のスレッドに1行ずつ積む。クラウドで動かす Track は「クラウドの作業：…」のスレッド、
//!   それ以外は「作業の節目：…」のスレッド（なければ作る）。
//! - bot が添えた、列を動かした理由も、同じスレッドに書く。利用者などが承認した移動は `runtime` を持ったまま
//!   記録するので、理由を控え（[`ProgressMemory`]）に積み、ロックを持たない次の回に書く（#1210）。

use std::collections::{BTreeMap, HashMap, HashSet};

use deck_api::*;
use deck_store::{BoardMove, StoreError, StoreWrite, StoredState};

use super::super::dot_writes::DotWrite;
use super::super::{Service, batch, internal, lock};
use super::{WorkIndex, github_items, pr_of};

/// 節目を書くスレッドの題の頭（クラウドで動かさない Track）。
pub(in crate::service) const THREAD_PREFIX: &str = "作業の節目：";
/// クラウドで動かす Track のスレッドの題の頭（`service/cloud.rs` と同じ）。
const CLOUD_THREAD_PREFIX: &str = "クラウドの作業：";
/// 節目の投稿の書き手。
pub(in crate::service) const AUTHOR: &str = "Deck";

/// 1つの節目。
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Milestone {
    /// 同じ節目を2回書かないための鍵。
    pub key: String,
    pub track: TrackId,
    /// スレッドに書く1行。`None` なら書かない（同じ回の別の節目の行にまとめたとき）。
    pub text: Option<String>,
    /// この節目で進める先の列。
    pub advance: Option<Column>,
    /// 同じ回に `key` も新しければ、この節目の行は書かない（PR を作った行に Ready をまとめる）。
    pub merged_into: Option<String>,
}

/// 覚えた節目の鍵と、まだスレッドに書いていない移動の理由。
#[derive(Debug, Default)]
pub(crate) struct ProgressMemory {
    seeded: bool,
    seen: HashSet<String>,
    reasons: Vec<MoveReason>,
}

/// bot が添えた、列を動かした理由。動かした記録と一緒に決まり、あとからスレッドに書く。
#[derive(Debug, Clone, PartialEq, Eq)]
struct MoveReason {
    track: TrackId,
    text: String,
    /// 動かした記録の番号から作る鍵。書き直しても、投稿は1件になる。
    key: String,
}

impl MoveReason {
    /// `rev` で記録した書き込みが、理由のある移動なら、その理由。
    fn of(write: &DotWrite, rev: Rev) -> Option<Self> {
        let DotWrite::MoveTrack {
            track,
            from,
            to,
            reason: Some(reason),
            ..
        } = write
        else {
            return None;
        };
        Some(Self {
            track: track.clone(),
            text: format!(
                "bot が列を「{}」から「{}」に動かした：{reason}",
                column_name(*from),
                column_name(*to)
            ),
            // 時刻だと、同じ秒に2度動かしたときに鍵が重なり、2度目の理由が書けない。
            key: format!("move:{}", rev.0),
        })
    }
}

impl ProgressMemory {
    /// 前の回になかった節目を返して覚える。最初の回は覚えるだけで何も返さない。
    fn take_new(&mut self, found: Vec<Milestone>) -> Vec<Milestone> {
        let fresh: Vec<Milestone> = found
            .into_iter()
            .filter(|m| !self.seen.contains(&m.key))
            .collect();
        self.seen.extend(fresh.iter().map(|m| m.key.clone()));
        if !self.seeded {
            self.seeded = true;
            return Vec::new();
        }
        let keys: HashSet<String> = fresh.iter().map(|m| m.key.clone()).collect();
        fresh
            .into_iter()
            .map(|mut m| {
                if m.merged_into.as_ref().is_some_and(|k| keys.contains(k)) {
                    m.text = None;
                }
                m
            })
            .collect()
    }
}

/// 列の進み具合の順。Idea を進める節目はないので、Idea は進めない。
fn rank(column: Column) -> u8 {
    match column {
        Column::Idea => 0,
        Column::Todo => 1,
        Column::InProgress => 2,
        Column::Preview => 3,
        Column::Done => 4,
    }
}

pub(in crate::service) fn column_name(column: Column) -> &'static str {
    match column {
        Column::Idea => "Idea",
        Column::Todo => "Todo",
        Column::InProgress => "WIP",
        Column::Preview => "Preview",
        Column::Done => "Done",
    }
}

/// 今の記録から決まる、すべての Track の節目。しまった Track は見ない。
pub(crate) fn milestones(state: &StoredState) -> Vec<Milestone> {
    let mut found = Vec::new();
    let index = WorkIndex::of(&state.works);
    for track in state.tracks.iter().filter(|t| t.archived_at.is_none()) {
        let id = &track.id;
        // Track の Issue の作業と、Track につないだ PR を持つ作業。
        let works: Vec<&WorkSummary> = index
            .of_track(track)
            .into_iter()
            .filter(|w| w.work.project == track.project)
            .collect();
        // 作業のセッションを始めた。
        let work_refs: HashSet<&WorkRef> = works.iter().map(|w| &w.work).collect();
        let mut sessions: Vec<&SessionId> = state
            .bindings
            .iter()
            .filter(|b| match &b.target {
                BindingTarget::Track(t) => t == id,
                BindingTarget::Work(w) => work_refs.contains(w),
                BindingTarget::Project(_) => false,
            })
            .map(|b| &b.session)
            .filter(|s| {
                state
                    .sessions
                    .iter()
                    .any(|session| &session.id == *s && session.role == Some(SessionRole::Work))
            })
            .collect();
        sessions.sort();
        sessions.dedup();
        for session in &sessions {
            found.push(Milestone {
                key: format!("start:{}:{}", id.0, session.0),
                track: id.clone(),
                text: Some("作業のセッションを始めた".into()),
                advance: Some(Column::InProgress),
                merged_into: None,
            });
        }
        // 前の Track が終わって、自動で作業を始めた。もう持っているセッションへ続きを送ったときは、
        // セッションを始めた節目が出ないので、これで作業中へ進める（#715）。新しいセッションを始めた
        // ときは、その行にまとめる。
        if let Some(AutoStart {
            started:
                Some(AutoStarted {
                    at,
                    session: Some(session),
                    error: None,
                }),
            ..
        }) = &track.auto_start
        {
            found.push(Milestone {
                key: format!("auto-start:{}:{}:{}", id.0, session.0, at.unix_secs()),
                track: id.clone(),
                text: Some("前の Track が終わったので、作業を続けた".into()),
                advance: Some(Column::InProgress),
                merged_into: Some(format!("start:{}:{}", id.0, session.0)),
            });
        }
        // PR の節目。
        let mut prs: Vec<(GitHubItem, &PrRef)> = works
            .iter()
            .filter_map(|w| Some((pr_of(w)?, w.pr.as_ref()?)))
            .collect();
        prs.sort_by_key(|(item, _)| item.to_string());
        prs.dedup_by(|a, b| a.0 == b.0);
        for (item, pr) in &prs {
            let n = pr.number;
            let pr_key = format!("pr:{}:{item}", id.0);
            let draft = pr.state == PrState::Draft;
            let made = if draft {
                format!("PR #{n} を Draft で作った")
            } else {
                format!("PR #{n} を作った")
            };
            found.push(Milestone {
                key: pr_key.clone(),
                track: id.clone(),
                text: Some(made),
                // Draft なら作業中へ、Ready なら Preview へ。閉じた PR では列を動かさない（Done は `done.rs`）。
                advance: match pr.state {
                    PrState::Draft => Some(Column::InProgress),
                    PrState::Open => Some(Column::Preview),
                    PrState::Merged | PrState::Closed => None,
                },
                merged_into: None,
            });
            match pr.state {
                PrState::Open => found.push(Milestone {
                    key: format!("ready:{}:{item}", id.0),
                    track: id.clone(),
                    text: Some(format!("PR #{n} を Ready にした")),
                    advance: Some(Column::Preview),
                    merged_into: Some(pr_key),
                }),
                PrState::Merged => found.push(Milestone {
                    key: format!("merged:{}:{item}", id.0),
                    track: id.clone(),
                    text: Some(format!("PR #{n} が merge された")),
                    advance: None,
                    merged_into: None,
                }),
                PrState::Closed => found.push(Milestone {
                    key: format!("closed:{}:{item}", id.0),
                    track: id.clone(),
                    text: Some(format!("PR #{n} が merge されずに閉じた")),
                    advance: None,
                    merged_into: None,
                }),
                PrState::Draft => {}
            }
        }
        // マージキュー。
        let items: HashSet<&GitHubItem> = prs.iter().map(|(item, _)| item).collect();
        for entry in state.merge_queue.iter().filter(|e| items.contains(&e.pr)) {
            let n = entry.pr.number().0;
            if entry.state != MergeQueueState::Removed {
                found.push(Milestone {
                    key: format!("queue:{}:{}", id.0, entry.id.0),
                    track: id.clone(),
                    text: Some(format!("PR #{n} がマージキューに入った")),
                    advance: Some(Column::Preview),
                    merged_into: None,
                });
            }
            if entry.state == MergeQueueState::Failed {
                let why = entry
                    .message
                    .as_deref()
                    .map(|m| format!("：{}", m.chars().take(200).collect::<String>()))
                    .unwrap_or_default();
                found.push(Milestone {
                    key: format!("queue-failed:{}:{}", id.0, entry.id.0),
                    track: id.clone(),
                    text: Some(format!("PR #{n} がマージキューから外れた{why}")),
                    advance: None,
                    merged_into: None,
                });
            }
        }
    }
    found
}

/// 新しい節目で Track を進めた先の列。進めないなら `None`。
fn advanced(track: &Track, fresh: &[&Milestone]) -> Option<Column> {
    if track.archived_at.is_some() || track.column == Column::Idea {
        return None;
    }
    let target = fresh
        .iter()
        .filter_map(|m| m.advance)
        .max_by_key(|c| rank(*c))?;
    (rank(target) > rank(track.column)).then_some(target)
}

impl Service {
    /// 新しい節目で Track の列を進め、Track のスレッドに書く。定期の処理から呼ぶ。
    pub fn advance_track_progress(&self) -> Result<(), StoreError> {
        // もう動かした記録の続きで、bot の新しい仕事ではないので、停止中でも書く。
        self.write_move_reasons();
        // 実行の「遅い」の記録（#1769）も観測の記録なので、停止中でも残す。失敗しても列は進める。
        if let Err(error) = self.record_slow_runs() {
            eprintln!("deck-service: 遅かった実行を記録できない: {error}");
        }
        // bot 一時停止（#773）：停止中は、統括 bot の新規の起動・指示・判断・書き込みを始めない。
        if !self.bot_running() {
            return Ok(());
        }
        let state = lock(&self.inner).store.state()?;
        let fresh = lock(&self.track_progress).take_new(milestones(&state));
        if fresh.is_empty() {
            return Ok(());
        }
        let mut by_track: BTreeMap<TrackId, Vec<&Milestone>> = BTreeMap::new();
        for milestone in &fresh {
            by_track
                .entry(milestone.track.clone())
                .or_default()
                .push(milestone);
        }
        let moved = self.advance_columns(&by_track)?;
        let state = lock(&self.inner).store.state()?;
        for (id, items) in &by_track {
            let Some(track) = state.tracks.iter().find(|t| &t.id == id) else {
                continue;
            };
            let mut lines: Vec<String> = items.iter().filter_map(|m| m.text.clone()).collect();
            if let Some(column) = moved.get(id) {
                lines.push(format!("列を「{}」に動かした", column_name(*column)));
            }
            if lines.is_empty() {
                continue;
            }
            let key = items
                .iter()
                .map(|m| m.key.as_str())
                .collect::<Vec<_>>()
                .join(",");
            if let Err(error) = self.post_milestone(track, &lines.join("\n"), &key) {
                eprintln!(
                    "deck-service: Track {} の節目を書けない: {}",
                    track.id, error.message
                );
            }
        }
        // git を動かして調べるので、節目を書き終えてから。
        for (id, _) in moved.iter().filter(|(_, to)| **to == Column::Preview) {
            self.ask_for_photos(id);
        }
        Ok(())
    }

    /// 新しい節目のあった Track を前へ進め、GitHub Projects へ書く待ちを積む。進めた Track の列を返す。
    fn advance_columns(
        &self,
        by_track: &BTreeMap<TrackId, Vec<&Milestone>>,
    ) -> Result<HashMap<TrackId, Column>, StoreError> {
        let now = self.clock.now();
        let mut inner = lock(&self.inner);
        let state = inner.store.state()?;
        let mut tracks = Vec::new();
        let mut moved = HashMap::new();
        for track in &state.tracks {
            let Some(target) = by_track.get(&track.id).and_then(|f| advanced(track, f)) else {
                continue;
            };
            let mut track = track.clone();
            track.column = target;
            track.updated_at = now;
            moved.insert(track.id.clone(), target);
            tracks.push(track);
        }
        if tracks.is_empty() {
            return Ok(moved);
        }
        let on_board: HashMap<(deck_store::BoardRef, GitHubItem), Column> = inner
            .store
            .board_items()?
            .into_iter()
            .filter_map(|row| Some(((row.board, row.item), row.status?)))
            .collect();
        let mut moves = Vec::new();
        for track in &tracks {
            let Some(board) = self.boards.get(&track.project) else {
                continue;
            };
            for item in github_items(track) {
                let ahead = on_board
                    .get(&(board.clone(), item.clone()))
                    .is_some_and(|c| rank(*c) >= rank(track.column));
                if !ahead {
                    moves.push(BoardMove {
                        board: board.clone(),
                        item,
                        column: track.column,
                        label: None,
                    });
                }
            }
        }
        let events = tracks.into_iter().map(DeckEvent::TrackUpdated).collect();
        let events = batch(&inner, now, events)?;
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
        self.publish(&inner, rev, count)?;
        Ok(moved)
    }

    /// `rev` で記録した bot の書き込みが理由のある移動なら、理由を控えに積む。書くのは
    /// [`Self::write_move_reasons`]。`runtime` や `inner` のロックを持ったまま呼んでよい。
    pub(in crate::service) fn keep_move_reason(&self, write: &DotWrite, rev: Rev) {
        if let Some(reason) = MoveReason::of(write, rev) {
            lock(&self.track_progress).reasons.push(reason);
        }
    }

    /// 控えに積んだ理由を、Track のスレッドに1行ずつ書く。書けなくても、動かしたことは取り消さない。
    /// `runtime` と `inner` のロックを持たずに呼ぶ。
    pub(in crate::service) fn write_move_reasons(&self) {
        let reasons = std::mem::take(&mut lock(&self.track_progress).reasons);
        if reasons.is_empty() {
            return;
        }
        let state = lock(&self.inner).store.state();
        let mut left = Vec::new();
        for reason in reasons {
            let written = match &state {
                Ok(state) => match state.tracks.iter().find(|t| t.id == reason.track) {
                    Some(track) => self.post_milestone(track, &reason.text, &reason.key),
                    None => continue,
                },
                Err(error) => Err(internal(error)),
            };
            let Err(error) = written else {
                continue;
            };
            eprintln!(
                "deck-service: Track {} の理由を書けない: {}",
                reason.track, error.message
            );
            // 保存先の失敗だけ、次の回に書き直す。鍵が使われている（もう書いた）ものや、書く先の企画が
            // ないものは、やり直しても変わらない。
            if error.kind == ApiErrorKind::Internal {
                left.push(reason);
            }
        }
        if !left.is_empty() {
            let mut memory = lock(&self.track_progress);
            // 書いている間に積まれたものより先に動かしたので、前に戻す。
            left.append(&mut memory.reasons);
            memory.reasons = left;
        }
    }

    /// Track のスレッドに節目を書く。スレッドがなければ作る。投稿が `runtime` と `inner` のロックを取るので、
    /// どちらも持たずに呼ぶ。
    pub(in crate::service) fn post_milestone(
        &self,
        track: &Track,
        text: &str,
        key: &str,
    ) -> Result<(), ApiError> {
        let key = IdempotencyKey(format!("milestone:{}:{key}", track.id.0));
        self.post_on_track_thread(track, text, AUTHOR, key)?;
        Ok(())
    }

    /// Track のスレッドに1件書き、書いたスレッドと投稿を返す。スレッドがなければ作る。節目とクラウドの
    /// 作業の報告（`service/cloud.rs`）が使う。`runtime` と `inner` のロックを持たずに呼ぶ。
    pub(in crate::service) fn post_on_track_thread(
        &self,
        track: &Track,
        text: &str,
        author: &str,
        idempotency_key: IdempotencyKey,
    ) -> Result<(ThreadId, ThreadPostId), ApiError> {
        // スレッドがあるかを読んでから作るまでを、ほかの投稿と重ねない（重なると2本できる。#1210、#2405）。
        let _posting = lock(&self.milestone_posting);
        let state = lock(&self.inner).store.state()?;
        let cloud = self.cloud_thread(&track.id);
        let prefix = if cloud.is_some() {
            CLOUD_THREAD_PREFIX
        } else {
            THREAD_PREFIX
        };
        let known = cloud.clone().flatten().or_else(|| {
            state
                .threads
                .iter()
                .filter(|t| {
                    t.anchor.channel == ChannelRef::Track(track.id.clone())
                        && t.title.starts_with(prefix)
                })
                .max_by_key(|t| t.created_at)
                .map(|t| t.id.clone())
        });
        if let Some(thread) = known {
            let posted = self.add_text_post(
                &thread,
                &AddTextPostRequest {
                    idempotency_key: idempotency_key.clone(),
                    body: text.into(),
                    author: Some(author.into()),
                },
            );
            match posted {
                Ok(post) => return Ok((thread, post.id)),
                // スレッドが消えていれば、作り直す。
                Err(error) if error.kind == ApiErrorKind::NotFound => {}
                Err(error) => return Err(error),
            }
        }
        self.bot_boundary("milestone_thread");
        let created = self.create_text_thread(
            &track.project,
            &CreateTextThreadRequest {
                idempotency_key,
                title: format!("{prefix}{}", track.title),
                body: text.into(),
                author: Some(author.into()),
                anchor: Some(ThreadAnchor {
                    channel: ChannelRef::Track(track.id.clone()),
                    message: None,
                }),
            },
        )?;
        if cloud.is_some() {
            self.set_cloud_thread(&track.id, created.thread.clone())?;
        }
        Ok((created.thread, created.first_post.id))
    }
}

#[cfg(test)]
mod tests;
