//! ホストが混んでいて始められなかった作業の、待ち行列（#807）。
//!
//! dot の `start_track_session` が、枠か機械の重さ（`devices/placement.rs`）で断られたら、頼みをそのまま
//! ここに残し、定期の処理（10秒ごと）で始め直す。前は断るだけで、枠が空いてもだれも始めず、次の Todo の
//! 知らせか止まりの見張りまで待っていた。
//!
//! - 始める順は、Track の優先度の高い順、同じなら待ち始めた順。前の Track を待って自動で始める Track
//!   （`track_order.rs`）は、先に始める。
//! - 頼んだときの確かめ（承認、採用した Issue か）は済んでいるので、もう聞かない。待つ間に Track が
//!   しまわれた・採用の列から出た・Done に入ったときと、別に作業が始まったときは、待ちをやめる。
//! - 1回に始めるのは [`START_AT_ONCE`] 件まで。始めている間は `runtime` のロックを持つので、ほかの操作を
//!   長く待たせない。
//! - 判断待ちが上限に届いて止めている企画（#272②）の Track は、消さずに飛ばす。
//! - bot の停止中（#773）は1件も始めず、並びを残して、再開したあとの回に同じ順で続ける。リポジトリの保護中は
//!   その Track だけを飛ばす。ここから始める作業の起動元は、頼んだ dot（bot の起動）のまま。
//! - 待つ間に区画がふさがったら、区画の待ち（`lane_lock.rs`）に移り、頼んだ dot に知らせる。予算と
//!   アカウントの決まりで断られたとき、選んだ端末につながらないときは待ち続ける。ほかのわけで始められ
//!   なければ、待ちをやめて、頼んだ dot にわけを知らせる。
//! - 順番（`order`）のアカウントがどれも利用枠切れで断られた頼みも、ここで待つ（#683）。利用枠が切れて止まった
//!   作業の続き（`limit_move.rs`）も、ここから始める。
//! - 待ちをやめたら、わけを企画の動きに1行出す。
//! - `<data_dir>/coordinators/start_queue.json` に残し、サービスを再起動しても続ける。Track には何も
//!   書かないので、このファイルを知らない前の版に戻すと、ふつうの Todo の Track に戻る。dot にまた知らせが
//!   届くのは、前の知らせから `todo_notice` の間隔（6時間）が過ぎてから。

use std::collections::{BTreeMap, BTreeSet, HashSet};
use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use deck_agent::AgentRuntime;
use deck_api::{
    AgentSession, ApiError, CardBadge, CardOrder, CardTone, Column, CoordinatorId, DeckEvent,
    Effort, ProjectId, Rev, SessionId, SessionRole, SessionState, TimelineEntry, TimelineKind,
    Timestamp, Track, TrackCard, TrackId, WorkHostChoice, WorkRef,
};
use deck_store::{StoreError, StoredState};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use super::attention_stale::works_on;
use super::bot_control::gate::BotTarget;
use super::bot_control::{fenced, held, is_pause_refusal};
use super::claude_account::limit_refusal_until;
use super::dot_workers::WORKER_NOTICE;
use super::dot_writes::DotWrite;
use super::drain::is_drain_refusal;
use super::sessions::DEVICE_FOLDER;
use super::todo_notice::attention_held;
use super::{
    Service, budget_policy, claude_account, conflict, devices, is_ended, limit_move, lock,
    merge_queue, tracks,
};

const FILE: &str = "start_queue.json";

/// 1回に始める件数。前の Track を待つ自動の開始も合わせて数える。残りは次の回（10秒後）に見る。
pub(super) const START_AT_ONCE: usize = 2;

/// 端末に作業フォルダを用意できなかった作業を、やり直すまでの秒数。空きは約1分ごとに測るので、その間に
/// つながらないことが分かり、つながるまで待つようになる。
const FOLDER_RETRY_SECS: i64 = 120;

/// 前の失敗からこれだけ過ぎた失敗は、続いていないと見て、また1回目から数える秒数（10分）。
const FOLDER_FORGET_SECS: i64 = 10 * 60;

/// 企画の動きに出す、待ちをやめたわけの文字数の上限。
const REASON_CHARS: usize = 300;

/// 回すのをやめたとき、dot への知らせに載せる、渡せなかった頼みの文字数の上限。
const UNSENT_SHOWN: usize = 1_000;

/// 渡せない発言を続けて見ているとみなす、見回りの間の秒数（見回りは10秒ごと）。
const UNSENT_GAP_SECS: i64 = 120;

/// 覚えておく、利用枠が切れて次のアカウントへ回した会話の数。
const MOVED_KEPT: usize = 200;

/// 待っている作業1件。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub(super) struct Waiting {
    track: TrackId,
    /// 待ち始めた時刻。
    at: Timestamp,
    /// 頼んだ dot。始めた作業の節目を知らせる。
    #[serde(default)]
    dot: Option<CoordinatorId>,
    /// 頼んだとき、Track が採用の列にあった。待つ間に出たら、待ちをやめる。
    adopted: bool,
    /// 頼んだとき、Track にもうあった作業のセッション。これ以外が始まっていれば、別に始まったと見る
    /// （[`started_meanwhile`]）。bot の停止中は見回らないので、その間に終わったものも見る。
    #[serde(default)]
    known: Vec<SessionId>,
    /// 端末に作業フォルダを用意できなかった時刻。測る前に SSH が切れたのかもしれないので、
    /// [`FOLDER_RETRY_SECS`] 秒あとにやり直す。続けて2回なら待ちをやめる。
    #[serde(default)]
    folder_failed: Option<Timestamp>,
    /// 利用枠が切れて止まり、次のアカウントで続ける会話（`limit_move.rs`）。始めたら閉じる。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    moved_from: Option<SessionId>,
    /// `moved_from` が止まったときに、もう終わっていた PR（`dot_workers.rs` の `ended_prs`）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    ended: Option<BTreeSet<String>>,
    /// `moved_from` の続きを、dot が自分の指示で頼み直した。ふつうの頼みとして待ち、始めたら `moved_from` を閉じる。
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    asked_again: bool,
    /// 頼みの中身（[`DotWrite::StartSession`]）。
    write: DotWrite,
}

/// [`Waiting::to_move`] に渡すもの。
pub(super) struct Moving {
    /// 止まった会話。
    pub(super) from: SessionId,
    pub(super) ended: BTreeSet<String>,
    pub(super) at: Timestamp,
    pub(super) dot: Option<CoordinatorId>,
    pub(super) prompt: String,
    pub(super) model: Option<String>,
    pub(super) effort: Option<Effort>,
    pub(super) host: WorkHostChoice,
}

impl Waiting {
    /// 始める作業。
    fn work(&self) -> Option<&WorkRef> {
        match &self.write {
            DotWrite::StartSession { work, .. } => Some(work),
            _ => None,
        }
    }

    /// `session` が、待っている作業のものか。枠切れで止まった会話の続きを待つときだけ、同じ Track の別の Issue の
    /// 作業と分ける。
    fn is_for(&self, state: &StoredState, session: &SessionId) -> bool {
        self.moved_from.is_none()
            || self
                .work()
                .is_none_or(|work| works_on(state, session, work))
    }

    /// 利用枠が切れて止まった会話の続き。
    pub(super) fn to_move(
        state: &StoredState,
        track: &Track,
        work: WorkRef,
        moving: Moving,
    ) -> Self {
        Self {
            track: track.id.clone(),
            at: moving.at,
            dot: moving.dot,
            adopted: merge_queue::adopted_column(track.column),
            known: known_sessions(state, track),
            folder_failed: None,
            moved_from: Some(moving.from),
            ended: Some(moving.ended),
            asked_again: false,
            write: DotWrite::StartSession {
                track: track.id.clone(),
                work,
                prompt: moving.prompt,
                model: moving.model,
                effort: moving.effort,
                lanes: None,
                host: Some(moving.host),
            },
        }
    }
}

/// 利用枠が切れて、次のアカウントへ回した会話。
#[derive(Debug, Clone, Serialize, Deserialize)]
struct Moved {
    from: SessionId,
    /// 続きの会話。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    to: Option<SessionId>,
    at: Timestamp,
}

#[derive(Debug, Default, Serialize, Deserialize)]
struct QueueFile {
    version: u32,
    #[serde(default)]
    waiting: Vec<Waiting>,
    /// 回した会話の新しいもの [`MOVED_KEPT`] 件。
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    moved: Vec<Moved>,
}

/// 待ち行列。ほかのロックを持ったまま取ってよい（中でほかのロックを取らない）。
#[derive(Debug, Default)]
pub(crate) struct StartQueue {
    path: Option<PathBuf>,
    file: QueueFile,
    /// 順番のアカウントがどれも利用枠切れで始められない Track と、いちばん早く戻る時刻（#683）。自動で始める
    /// Track も入る。始めようとするたびに入れ直すので、残さない。
    limited: BTreeMap<TrackId, Timestamp>,
    /// 枠切れで止まった会話に渡せない発言が残っているのを、初めて見た時刻と、最後に見た時刻。
    unsent: BTreeMap<SessionId, (Timestamp, Timestamp)>,
}

impl StartQueue {
    /// `dir`（dot の記憶を置くフォルダ）の待ち行列を読む。空のパスなら保存しない。
    pub(crate) fn open(dir: &Path) -> Self {
        if dir.as_os_str().is_empty() {
            return Self::default();
        }
        let path = dir.join(FILE);
        let file = match fs::read(&path) {
            Ok(bytes) => serde_json::from_slice(&bytes).unwrap_or_else(|error| {
                // 次の保存で上書きしないよう、別の名前で残す。
                let kept = path.with_extension("json.broken");
                eprintln!(
                    "deck-service: {} を読めないので {} に移す: {error}",
                    path.display(),
                    kept.display()
                );
                if let Err(error) = fs::rename(&path, &kept) {
                    eprintln!("deck-service: {} を移せない: {error}", path.display());
                }
                QueueFile::default()
            }),
            Err(error) if error.kind() == io::ErrorKind::NotFound => QueueFile::default(),
            Err(error) => {
                eprintln!("deck-service: {} を読めない: {error}", path.display());
                QueueFile::default()
            }
        };
        Self {
            path: Some(path),
            file,
            limited: BTreeMap::new(),
            unsent: BTreeMap::new(),
        }
    }

    fn get(&self, track: &TrackId) -> Option<&Waiting> {
        self.file.waiting.iter().find(|w| &w.track == track)
    }

    pub(super) fn contains(&self, track: &TrackId) -> bool {
        self.get(track).is_some()
    }

    /// 待っている Track。
    pub(super) fn tracks(&self) -> HashSet<TrackId> {
        let tracks = self.file.waiting.iter().map(|w| w.track.clone());
        tracks.collect()
    }

    /// dot ごとの、待っている作業の数。
    pub(super) fn count_by_dot(&self) -> BTreeMap<CoordinatorId, usize> {
        let mut counts = BTreeMap::new();
        for dot in self.file.waiting.iter().filter_map(|w| w.dot.clone()) {
            *counts.entry(dot).or_insert(0) += 1;
        }
        counts
    }

    /// 後ろに並べる。同じ Track がもう待っていれば、順番はそのままで、頼みを新しいものに替える。
    fn push(&mut self, mut waiting: Waiting) {
        match self
            .file
            .waiting
            .iter_mut()
            .find(|w| w.track == waiting.track)
        {
            Some(old) => {
                waiting.at = old.at;
                // 枠切れで止まった会話の続きを、dot の頼みに替える。止まった会話は、始めたら閉じる。
                waiting.moved_from = old.moved_from.take();
                waiting.asked_again = waiting.moved_from.is_some();
                *old = waiting;
            }
            None => self.file.waiting.push(waiting),
        }
        self.save();
    }

    /// 枠切れで止まった会話の続きを並べ、並べたら `true`。同じ会話の続きがもう待っていれば、順番はそのままで、
    /// 渡す指示だけを新しくする。同じ Track に dot の頼みが待っていれば、そちらが始まるので変えない。
    pub(super) fn push_move(&mut self, waiting: Waiting) -> bool {
        let same = |w: &&mut Waiting| w.track == waiting.track;
        match self.file.waiting.iter_mut().find(same) {
            None => {
                self.push(waiting);
                true
            }
            Some(old) if old.moved_from == waiting.moved_from && !old.asked_again => {
                old.write = waiting.write;
                self.save();
                false
            }
            Some(_) => false,
        }
    }

    /// 枠切れで止まった `session` を回してよいか。回した会話と、回して始めた会話は、もう回さない。
    pub(super) fn may_move(&self, session: &SessionId) -> bool {
        let seen = |moved: &Moved| &moved.from == session || moved.to.as_ref() == Some(session);
        !self.file.moved.iter().any(seen)
    }

    /// `session` の続きを、次のアカウントで始めるのを待っているか。
    pub(super) fn moving(&self, session: &SessionId) -> bool {
        let waits = |waiting: &Waiting| waiting.moved_from.as_ref() == Some(session);
        self.file.waiting.iter().any(waits)
    }

    /// `session` を次のアカウントへ回したか、回すのを待っているか。
    pub(super) fn moved(&self, session: &SessionId) -> bool {
        self.moving(session) || self.file.moved.iter().any(|moved| &moved.from == session)
    }

    /// `session` があることを知ったうえで、同じ作業を新しい会話で始める頼みが `track` で待っているか。`session` より
    /// 前からの頼みは、`session` が始まったことで外れるので数えない（[`begun`]）。
    pub(super) fn restarts(
        &self,
        state: &StoredState,
        track: &TrackId,
        session: &SessionId,
    ) -> bool {
        self.get(track).is_some_and(|waiting| {
            waiting.known.contains(session)
                && waiting
                    .work()
                    .is_none_or(|work| works_on(state, session, work))
        })
    }

    /// `track` で、`work` とは別の作業の会話を次のアカウントへ回すのを待っているか。
    fn moves_other(&self, track: &TrackId, work: &WorkRef) -> bool {
        self.get(track)
            .is_some_and(|waiting| waiting.moved_from.is_some() && waiting.work() != Some(work))
    }

    /// `session` の続きの待ちを消す。待っていれば `true`。dot が頼み直した分は、ふつうの頼みとして残す。
    pub(super) fn cancel_move(&mut self, session: &SessionId) -> bool {
        if !self.moving(session) {
            return false;
        }
        self.file.waiting.retain_mut(|waiting| {
            if waiting.moved_from.as_ref() != Some(session) {
                return true;
            }
            waiting.moved_from = None;
            std::mem::take(&mut waiting.asked_again)
        });
        self.save();
        true
    }

    /// 始まった（`to`。区画の待ちに移ったときは `None`）ので待ちを消す。枠切れで止まった会話の続きなら、回した
    /// ことも同じ保存で残す。待っていれば、消したものを返す。
    fn started(
        &mut self,
        track: &TrackId,
        to: Option<SessionId>,
        at: Timestamp,
    ) -> Option<Waiting> {
        let index = self.file.waiting.iter().position(|w| &w.track == track)?;
        let done = self.file.waiting.remove(index);
        self.limited.remove(track);
        if let Some(from) = done.moved_from.clone() {
            self.unsent.remove(&from);
            self.file.moved.push(Moved { from, to, at });
            let extra = self.file.moved.len().saturating_sub(MOVED_KEPT);
            self.file.moved.drain(..extra);
        }
        self.save();
        Some(done)
    }

    /// `session` に渡せない発言が残っているかを覚え、続けて見ている秒数を返す。見回りが [`UNSENT_GAP_SECS`] 秒より
    /// 空いた（bot の停止中など）ら、数え直す。
    pub(super) fn note_unsent(&mut self, session: &SessionId, unsent: bool, now: Timestamp) -> i64 {
        if !unsent {
            self.unsent.remove(session);
            return 0;
        }
        let seen = self.unsent.entry(session.clone()).or_insert((now, now));
        if seen.1.secs_until(now) > UNSENT_GAP_SECS {
            seen.0 = now;
        }
        seen.1 = now;
        seen.0.secs_until(now)
    }

    /// 利用枠が戻るのを待っている時刻を入れ直す。待っていなければ `None` で消す。
    pub(super) fn note_limit(&mut self, track: &TrackId, back: Option<Timestamp>) {
        match back {
            Some(back) => self.limited.insert(track.clone(), back),
            None => self.limited.remove(track),
        };
    }

    /// `track` が利用枠の戻りを待っていれば、その時刻。
    fn limited(&self, track: &Track) -> Option<Timestamp> {
        let auto = track.auto_start.as_ref();
        let starts = auto.is_some_and(|auto| auto.started.is_none()) || self.contains(&track.id);
        self.limited.get(&track.id).copied().filter(|_| starts)
    }

    /// 作業フォルダを用意できなかったことを覚える。もう一度やり直してよければ `true`。
    fn retry_folder(&mut self, track: &TrackId, now: Timestamp) -> bool {
        let found = self.file.waiting.iter_mut().find(|w| &w.track == track);
        let Some(waiting) = found.filter(|w| {
            w.folder_failed
                .is_none_or(|at| at.secs_until(now) >= FOLDER_FORGET_SECS)
        }) else {
            return false;
        };
        waiting.folder_failed = Some(now);
        self.save();
        true
    }

    /// 待ちを消す。待っていれば、消したものを返す。
    fn remove(&mut self, track: &TrackId) -> Option<Waiting> {
        let index = self.file.waiting.iter().position(|w| &w.track == track)?;
        let removed = self.file.waiting.remove(index);
        self.limited.remove(track);
        self.save();
        Some(removed)
    }

    /// 始める順の Track。優先度のない Track は後ろ。
    fn order(&self, state: &StoredState) -> Vec<TrackId> {
        let mut order: Vec<_> = self
            .file
            .waiting
            .iter()
            .map(|w| {
                let priority = track_of(state, &w.track).and_then(|t| t.priority);
                (priority.is_none(), priority, w.at, &w.track)
            })
            .collect();
        order.sort();
        order.into_iter().map(|(.., id)| id.clone()).collect()
    }

    fn save(&mut self) {
        let Some(path) = &self.path else {
            return;
        };
        self.file.version = 1;
        let result = serde_json::to_string_pretty(&self.file)
            .map_err(io::Error::other)
            .and_then(|text| {
                if let Some(dir) = path.parent() {
                    fs::create_dir_all(dir)?;
                }
                let temp = path.with_extension("json.tmp");
                fs::write(&temp, text)?;
                fs::rename(&temp, path)
            });
        if let Err(error) = result {
            eprintln!("deck-service: {} を保存できない: {error}", path.display());
        }
    }
}

fn track_of<'a>(state: &'a StoredState, id: &TrackId) -> Option<&'a Track> {
    state.tracks.iter().find(|t| &t.id == id)
}

/// Track の作業のセッションの ID（[`Waiting::known`]）。
fn known_sessions(state: &StoredState, track: &Track) -> Vec<SessionId> {
    let sessions = work_sessions(state, track);
    sessions.into_iter().map(|s| s.id.clone()).collect()
}

/// Track の作業のセッション（終わったものも含む）。
pub(super) fn work_sessions<'a>(state: &'a StoredState, track: &Track) -> Vec<&'a AgentSession> {
    let bound = tracks::track_session_ids(track, &state.bindings);
    state
        .sessions
        .iter()
        .filter(|s| bound.contains(&s.id) && s.role == Some(SessionRole::Work))
        .collect()
}

/// 待つ間に始まった作業か。もう終わったものは、待ち始めたあとに始まって最後まで進んだものだけを数える（前に
/// 終わった作業のある Issue をつないだときと、始めてすぐ失敗したときに、待ちを消さない）。
fn started_meanwhile(session: &AgentSession, since: Timestamp) -> bool {
    !is_ended(session.state)
        || (session.state == SessionState::Done && session.started_at.is_some_and(|at| at >= since))
}

/// もう始めなくてよいわけ。
fn no_longer_wanted(state: &StoredState, waiting: &Waiting) -> Option<&'static str> {
    let Some(track) = track_of(state, &waiting.track) else {
        return Some("Track がなくなった");
    };
    if track.archived_at.is_some() {
        return Some("Track がしまわれた");
    }
    if track.column == Column::Done {
        return Some("Track が Done に入った");
    }
    if track
        .auto_start
        .as_ref()
        .is_some_and(|auto| auto.started.is_none())
    {
        return Some("前の Track か区画を待って、自動で始める設定になった");
    }
    if waiting.adopted && !merge_queue::adopted_column(track.column) {
        return Some("Track が採用の列（Todo・作業中・Preview）から外れた");
    }
    begun(state, waiting).map(|_| "Track の作業がもう始まっている")
}

/// 待つ間に、別に始まった作業（[`Waiting::is_for`]）。
fn begun(state: &StoredState, waiting: &Waiting) -> Option<SessionId> {
    let track = track_of(state, &waiting.track)?;
    work_sessions(state, track)
        .into_iter()
        .filter(|s| waiting.is_for(state, &s.id))
        .find(|s| !waiting.known.contains(&s.id) && started_meanwhile(s, waiting.at))
        .map(|s| s.id.clone())
}

/// 枠切れで止まった会話の続きとして、もう始まった作業。待つ間につながった前からある会話と、同じ Track の別の Issue の
/// 作業は続きではない。
fn continued(state: &StoredState, waiting: &Waiting) -> Option<SessionId> {
    let track = track_of(state, &waiting.track)?;
    let meanwhile = |s: &&AgentSession| {
        !waiting.known.contains(&s.id)
            && started_meanwhile(s, waiting.at)
            && s.started_at.is_some_and(|at| at >= waiting.at)
            && waiting.is_for(state, &s.id)
    };
    let mut found = work_sessions(state, track).into_iter().filter(meanwhile);
    found.next().map(|s| s.id.clone())
}

/// 企画の動きに出すわけ。`git` や SSH の出力が入り得るので、秘密を伏せて、1行にして切る。途中で切ると秘密の
/// 形が分からなくなるので、伏せるのが先。
fn one_line(reason: &str) -> String {
    let redacted = crate::redact::redacted(reason);
    let words: Vec<&str> = redacted.split_whitespace().collect();
    words.join(" ").chars().take(REASON_CHARS).collect()
}

/// 作業そのものとは関係なく、いまは始めないだけの断りか（bot の停止・リポジトリの保護・版の切り替えの準備）。
pub(super) fn is_put_off(message: &str) -> bool {
    is_pause_refusal(message) || is_drain_refusal(message)
}

/// 待っていれば、そのうち始められる断りか。
fn keeps_waiting(message: &str) -> bool {
    devices::is_busy_refusal(message)
        || budget_policy::is_budget_refusal(message)
        || claude_account::is_account_refusal(message)
        || devices::is_unreachable_refusal(message)
}

/// 空きを待っている Track のカードに、待っていることを出す。前の Track や区画を待つバッジがあれば残す。
pub(super) fn fill_cards(queue: &StartQueue, cards: &mut [TrackCard]) {
    for card in cards.iter_mut() {
        let limited = queue.limited(&card.track).is_some();
        if !limited && !queue.contains(&card.track.id) {
            continue;
        }
        let order = card.display.order.get_or_insert_with(|| CardOrder {
            after: Vec::new(),
            next: Vec::new(),
            badge: None,
        });
        if limited {
            order.badge = Some(CardBadge {
                label: "Claude の利用枠の戻り待ち（戻ったら自動で開始）".into(),
                tone: CardTone::Idle,
            });
        }
        order.badge.get_or_insert_with(|| CardBadge {
            label: "ホストの空き待ち（空いたら自動で開始）".into(),
            tone: CardTone::Idle,
        });
    }
}

impl Service {
    /// `deck_state` の Track のうち、ホストの空きを待っているものに `waiting_for_host` を添える。
    pub(crate) fn mark_waiting_tracks(&self, summary: &mut Value) {
        let queue = lock(&self.start_queue);
        let Some(tracks) = summary.get_mut("tracks").and_then(Value::as_array_mut) else {
            return;
        };
        self.mark_stopped_tracks(tracks);
        self.mark_limited_tracks(&queue, tracks);
        for track in tracks {
            let Some(id) = track["id"].as_str().map(|id| TrackId(id.to_owned())) else {
                continue;
            };
            if queue.contains(&id) {
                track["waiting_for_host"] = json!(true);
                if let Some(back) = queue.limited.get(&id) {
                    track["waiting_for_limit_until"] = json!(back);
                }
            }
        }
    }

    /// dot の書き込みを行う。作業を始める頼みが、ホストが混んでいて断られたら、待ち行列に入れて、待って
    /// いる結果（`status` が `waiting`）を返す。`runtime` のロックを持ったまま呼ぶ。
    pub(super) fn run_dot_write(
        &self,
        runtime: &mut dyn AgentRuntime,
        write: &DotWrite,
        requester: Option<&CoordinatorId>,
    ) -> Result<Value, ApiError> {
        // 失敗が続いて止めている Track（#1052）。前から待っていれば、並びは残す。
        self.refuse_stopped_write(write)?;
        let DotWrite::StartSession { track, work, .. } = write else {
            return self.process_dot_write(runtime, write, requester);
        };
        // bot の停止中と保護中（#773）は、始めず、待ち行列にも足さない（停止中に利用者が承認した頼みは、
        // 判断待ちが開いたまま残る）。前から待っている分は、そのまま残す。
        if !self.bot_running() {
            return Err(fenced());
        }
        if !self.bot.gate.allows(&BotTarget::repo(&work.repo)) {
            return Err(held());
        }
        // 利用枠が切れて止まった会話が、続きを頼まれて動いているか、これから動く。始めると閉じることになるので、
        // 結果が出るまで重ねて始めない（`limit_move.rs`）。同じ Track の別の Issue の作業なら、続きではないので、そのまま
        // 始める。止まった会話の待ちは残す。
        // 始めている間にも、枠切れで止まった会話の待ちが足されることがあるので、そのつど見る。
        let beside = || lock(&self.start_queue).moves_other(track, work);
        let same_work = !beside();
        let moved_from = lock(&self.start_queue)
            .get(track)
            .filter(|_| same_work)
            .and_then(|waiting| Some((waiting.moved_from.clone()?, waiting.at)));
        let mut unsent = None;
        let mut asked = write.clone();
        if let Some((from, since)) = moved_from {
            // 送ったばかりの続きで動き出したことも見る。
            self.pump_locked(runtime);
            let state = lock(&self.inner).store.state()?;
            if self.limit_move_held(&state, &from) {
                return Err(conflict(format!(
                    "利用枠が切れて止まった作業セッション（ID {from}）に続きが頼まれているので、\
                     その結果が出るまで、この Track の作業を重ねて始めない"
                )));
            }
            if let DotWrite::StartSession { prompt, .. } = &mut asked {
                *prompt = self.with_limit_undone(prompt, &from, since);
            }
            unsent = Some(from).filter(|from| self.limit_move_unsent(from));
        }
        match self.process_dot_write(runtime, &asked, requester) {
            // 始めようとしている間に止まったか、保護されたか、版の切り替えの準備に入った。前からの待ちは残す。
            Err(error) if is_put_off(&error.message) => Err(error),
            Err(error)
                if devices::is_busy_refusal(&error.message)
                    || limit_refusal_until(&error.message).is_some() =>
            {
                let state = lock(&self.inner).store.state()?;
                let found = track_of(&state, track);
                let back = limit_refusal_until(&error.message);
                if beside() {
                    self.yield_move(runtime, &state, track);
                }
                let mut queue = lock(&self.start_queue);
                queue.note_limit(track, back);
                queue.push(Waiting {
                    track: track.clone(),
                    at: self.clock.now(),
                    dot: requester.cloned(),
                    adopted: found.is_some_and(|t| merge_queue::adopted_column(t.column)),
                    known: found.map_or_else(Vec::new, |t| known_sessions(&state, t)),
                    folder_failed: None,
                    moved_from: None,
                    ended: None,
                    asked_again: false,
                    write: write.clone(),
                });
                Ok(json!({
                    "status": "waiting",
                    "track": track,
                    "message": format!(
                        "{}。順番待ちに入れたので、始められるようになりしだい Deck がこの指示で自動で始める。同じ Track を重ねて始めないこと",
                        error.message
                    ),
                }))
            }
            // 止まった会話の待ちとは別の作業なので、断られても、その待ちは消さない。
            Err(error) if beside() => Err(error),
            // 前から待っていれば、待てば始められる断りでは消さない。端末に作業フォルダを用意できないときも、
            // 待ち行列がやり直すので残す。
            Err(mut error)
                if (keeps_waiting(&error.message) || error.message.starts_with(DEVICE_FOLDER))
                    && lock(&self.start_queue).contains(track) =>
            {
                error.message.push_str(
                    "。前に頼んだ分は順番待ちに残っていて、始められるようになれば自動で始める",
                );
                Err(error)
            }
            Ok(done) => {
                // 始まったか、区画の待ちに移った。
                if let Some(from) = &unsent {
                    self.drop_limit_unsent(from);
                }
                if !beside() {
                    self.end_waiting(runtime, track, &done)?;
                } else if done["status"] == "waiting" {
                    let state = lock(&self.inner).store.state()?;
                    self.yield_move(runtime, &state, track);
                }
                Ok(done)
            }
            Err(error) => {
                // わけは頼んだ dot に返る。前から待っていれば、待ちをやめたことも残す。
                let dropped = lock(&self.start_queue).remove(track);
                if let Some(waiting) = dropped {
                    let state = lock(&self.inner).store.state()?;
                    eprintln!(
                        "deck-service: {track} を頼み直して始められないので、空き待ちをやめる: {}",
                        error.message
                    );
                    self.tell_dropped(&state, &waiting, &error.message);
                    if let Some(from) = &waiting.moved_from {
                        self.give_up_limit_stop(runtime, from);
                    }
                }
                Err(error)
            }
        }
    }

    /// 待っている作業を、空いているだけ始める。`started` はこの回にもう始めた数。`runtime` のロックを持ったまま呼ぶ。
    pub(super) fn start_waiting_tracks(
        &self,
        runtime: &mut dyn AgentRuntime,
        mut started: usize,
    ) -> Result<(), StoreError> {
        let (none, moves) = {
            let waiting = &lock(&self.start_queue).file.waiting;
            let moves = waiting.iter().any(|w| w.moved_from.is_some());
            (waiting.is_empty(), moves)
        };
        if none {
            return Ok(());
        }
        // 止まった会話が、送ったばかりの続きで動き出していれば、閉じないように先に知る（`limit_move.rs`）。
        if moves {
            self.pump_locked(runtime);
        }
        let mut state = lock(&self.inner).store.state()?;
        let order = lock(&self.start_queue).order(&state);
        // 混んでいるかつながらなくて断られた、企画とホストの組。同じ組の残りは、この回はもう見ない。
        let mut full: Vec<(ProjectId, Option<WorkHostChoice>)> = Vec::new();
        for id in order {
            // 1件ごとに時間がかかるので、途中で版の切り替えの準備に入ることがある。残りは次の版が始める。
            if started >= START_AT_ONCE || self.draining() {
                break;
            }
            let found = lock(&self.start_queue).get(&id).cloned();
            let Some(waiting) = found else {
                continue;
            };
            // 止まった会話に続きを頼まれていれば、その結果を見てから決める（`limit_move.rs`）。
            let from = waiting.moved_from.as_ref();
            if from.is_some_and(|from| self.limit_move_held(&state, from)) {
                continue;
            }
            // 続きがもう始まっている（始めたことを残す前にサービスが落ちたか、利用者が始めた）。
            if let Some(from) = from
                && let Some(to) = continued(&state, &waiting)
            {
                eprintln!("deck-service: {from} の続きは、もう {to} で始まっている");
                self.end_waiting(runtime, &id, &json!({ "session": to }))?;
                continue;
            }
            // 前からある会話が Track につながった。続きを進めているとは限らないので、頼んだ dot に知らせる。
            if from.is_some() && begun(&state, &waiting).is_some() {
                self.drop_waiting(runtime, &state, &waiting, "Track に別の会話がつながった");
                continue;
            }
            if let Some(reason) = no_longer_wanted(&state, &waiting) {
                eprintln!("deck-service: {id} の空き待ちをやめる: {reason}");
                lock(&self.start_queue).remove(&id);
                self.tell_dropped(&state, &waiting, reason);
                continue;
            }
            // 失敗が続いて止めている Track は、利用者が再開を選ぶまで飛ばす（#1052）。
            if self.track_stopped(&id) {
                continue;
            }
            let pure_move = from.filter(|_| !waiting.asked_again);
            if let Some(from) = pure_move {
                match limit_move::still_stopped(&state, &id, from, waiting.ended.as_ref()) {
                    Ok(true) => {}
                    // 同じ Track の作業がほかで動いている。手が空くまで待つ。
                    Ok(false) => continue,
                    Err(reason) => {
                        self.drop_waiting(runtime, &state, &waiting, reason);
                        continue;
                    }
                }
            }
            if let Some(at) = waiting.folder_failed
                && at.secs_until(self.clock.now()) < FOLDER_RETRY_SECS
            {
                continue;
            }
            let DotWrite::StartSession { work, host, .. } = &waiting.write else {
                lock(&self.start_queue).remove(&id);
                continue;
            };
            // bot が停止しているか（1件ごとに時間がかかるので、途中で停止し得る）、リポジトリが保護中なら、解ける
            // まで飛ばす（#773）。
            if !self.bot.gate.allows(&BotTarget::repo(&work.repo)) {
                continue;
            }
            let repos = vec![work.repo.clone()];
            let project = track_of(&state, &id).map(|t| t.project.clone());
            let place = project.map(|project| (project, host.clone()));
            if let Some((project, _)) = &place
                && attention_held(&state).contains_key(project)
            {
                continue;
            }
            if place.as_ref().is_some_and(|place| full.contains(place)) {
                continue;
            }
            let dot = waiting.dot.as_ref();
            // 並べたあとに、止まった会話へ頼みが届いたり、取り消されたりしている。始める直前の中身で作り直す。
            let mut write = waiting.write.clone();
            let unsent = from.filter(|from| self.limit_move_unsent(from));
            if let DotWrite::StartSession { prompt, .. } = &mut write
                && let Some(from) = from
            {
                if waiting.asked_again {
                    *prompt = self.with_limit_undone(prompt, from, waiting.at);
                } else if let Some(new) = self.limit_move_prompt(&state, from) {
                    *prompt = new;
                }
            }
            let result = self.process_dot_write(runtime, &write, dot);
            let refused = result.as_ref().err().map(|error| error.message.as_str());
            let back = refused.and_then(limit_refusal_until);
            lock(&self.start_queue).note_limit(&id, back);
            // 次のアカウントも使えなくなったら、回すのをやめる。枠が戻れば、止まった会話をそのまま続けられる。
            let no_next =
                pure_move.is_some() && refused.is_some_and(claude_account::is_account_refusal);
            match result {
                // 確かめたあとに、同じわけで断られた。並びは残す。
                Err(error) if is_put_off(&error.message) => {}
                Err(error) if keeps_waiting(&error.message) && !no_next => {
                    if devices::is_busy_refusal(&error.message)
                        || devices::is_unreachable_refusal(&error.message)
                    {
                        full.extend(place);
                    }
                }
                Err(error)
                    if error.message.starts_with(DEVICE_FOLDER)
                        && lock(&self.start_queue).retry_folder(&id, self.clock.now()) =>
                {
                    eprintln!(
                        "deck-service: {id} はあとでもう一度始める: {}",
                        error.message
                    );
                    // 1件ごとに SSH の時間切れを待たないよう、同じ端末の残りは次の回に見る。
                    full.extend(place);
                }
                Ok(done) => {
                    if let Some(from) = unsent {
                        self.drop_limit_unsent(from);
                    }
                    self.end_waiting(runtime, &id, &done)?;
                    if done["status"] == "waiting" {
                        // 区画の待ちに移った。待ち方と、引き継がないもの（モデルなど）を dot に伝える。
                        if let Some((dot, message)) = dot.zip(done["message"].as_str()) {
                            self.queue_dot_result(
                                runtime,
                                dot,
                                repos,
                                format!("{WORKER_NOTICE}\nホストの空きを待っていた作業（{id}）は、区画の待ちに移りました。\n{message}"),
                            );
                        }
                    } else {
                        started += 1;
                    }
                    // 始めると枠と区画が変わるので、読み直す。
                    state = lock(&self.inner).store.state()?;
                }
                // 枠が戻ったら、Deck が止まった会話をそのまま続ける（`limit_resume.rs`）。
                Err(error) if no_next && self.leave_to_reset(&state, &waiting) => {
                    eprintln!(
                        "deck-service: {id} は次のアカウントでも続けられないので、枠が戻るのを待つ: {}",
                        error.message
                    );
                }
                Err(error) => self.drop_waiting(runtime, &state, &waiting, &error.message),
            }
        }
        Ok(())
    }

    /// 次のアカウントへ回すのをやめ、止まった会話を、枠が戻ったあとに続けるほうへ渡す。続けるつもりのない会話か、
    /// もう終わった会話なら、何もせずに `false`。
    fn leave_to_reset(&self, state: &StoredState, waiting: &Waiting) -> bool {
        let Some(from) = &waiting.moved_from else {
            return false;
        };
        let live = |s: &AgentSession| &s.id == from && !is_ended(s.state);
        let goes_on = state.sessions.iter().any(live) && self.limit_goes_on(from);
        if goes_on {
            lock(&self.start_queue).remove(&waiting.track);
        }
        goes_on
    }

    /// 同じ Track の別の Issue の作業が、順番待ちか区画の待ちに入る（どちらも Track に1つ）ので、止まった会話を次の
    /// アカウントへ回すのをやめる。続きを頼まれて進んでいるならその結果に任せ、そうでなければ枠が戻ったら同じ会話で
    /// 続ける。続けないことと、dot が頼み直した指示を渡さないことは、dot に知らせる。
    fn yield_move(&self, runtime: &mut dyn AgentRuntime, state: &StoredState, track: &TrackId) {
        let found = lock(&self.start_queue).get(track).cloned();
        let Some(waiting) = found else {
            return;
        };
        let Some(from) = &waiting.moved_from else {
            return;
        };
        let goes_on = if self.limit_move_held(state, from) {
            lock(&self.start_queue).remove(track);
            "続きを頼まれて進んでいます"
        } else if self.leave_to_reset(state, &waiting) {
            "枠が戻ったら、Deck が同じ会話で続けます"
        } else {
            let reason = "同じ Track の別の Issue の作業が、先に待ちに入った";
            self.drop_waiting(runtime, state, &waiting, reason);
            return;
        };
        eprintln!(
            "deck-service: {track} の別の Issue の作業が待つので、{from} は次のアカウントへ回さない（{goes_on}）"
        );
        let (Some(dot), Some(work), true) = (&waiting.dot, waiting.work(), waiting.asked_again)
        else {
            return;
        };
        let title = track_of(state, track).map_or("", |t| t.title.as_str());
        let text = format!(
            "{WORKER_NOTICE}\nTrack「{title}」（{track}）で頼み直した Issue #{} の作業は、同じ Track の別の Issue の作業が先に待ちに入ったので、新しくは始めません。利用枠が切れて止まった会話（ID {from}）は、{goes_on}。\n頼み直した指示は渡していません。要るなら send_to_session で渡してください。",
            work.issue.0
        );
        self.queue_dot_result(runtime, dot, vec![work.repo.clone()], text);
    }

    /// 始められないので待ちをやめ、頼んだ dot にわけを知らせる。
    fn drop_waiting(
        &self,
        runtime: &mut dyn AgentRuntime,
        state: &StoredState,
        waiting: &Waiting,
        reason: &str,
    ) {
        let id = &waiting.track;
        lock(&self.start_queue).remove(id);
        // 続きは bot に任せるので、枠が戻っても Deck からは頼まない（#1223）。
        if let Some(from) = &waiting.moved_from {
            self.give_up_limit_stop(runtime, from);
        }
        eprintln!("deck-service: 空きを待っていた {id} を始められない: {reason}");
        self.tell_dropped(state, waiting, reason);
        let (Some(dot), DotWrite::StartSession { work, .. }) = (&waiting.dot, &waiting.write)
        else {
            return;
        };
        let title = track_of(state, id).map_or("", |t| t.title.as_str());
        let text = match &waiting.moved_from {
            Some(from) if !waiting.asked_again => {
                let found = state.sessions.iter().find(|s| &s.id == from);
                let next = if found.is_some_and(|s| !is_ended(s.state)) {
                    "止まった会話は残っています。続きが要るなら、枠が戻ってから send_to_session で頼むか、直せるなら直して始め直してください。".to_owned()
                } else {
                    // 終わった会話に渡せなかった頼みは、待ちがなくなると消える。
                    let unsent = self.limit_unsent_text(from, UNSENT_SHOWN);
                    let unsent = unsent
                        .map(|text| format!("\n渡せなかった頼み:\n{text}"))
                        .unwrap_or_default();
                    format!(
                        "止まった会話も終わっています。続きが要るなら、直せるなら直して始め直してください。{unsent}"
                    )
                };
                format!(
                    "{WORKER_NOTICE}\nTrack「{title}」（{id}）の作業セッション（ID {from}）が Claude の利用枠切れで止まり、次のアカウントでは続けられませんでした。\n理由: {reason}\n{next}"
                )
            }
            _ => format!(
                "{WORKER_NOTICE}\nホストの空きを待っていた Track「{title}」（{id}）を始められず、順番待ちをやめました。\n理由: {reason}\n直せるなら直して、もう一度始めてください。"
            ),
        };
        self.queue_dot_result(runtime, dot, vec![work.repo.clone()], text);
    }

    /// 始まったので待ちを消し、枠切れで止まった会話の続きなら、前の会話を片付ける。
    fn end_waiting(
        &self,
        runtime: &mut dyn AgentRuntime,
        track: &TrackId,
        done: &Value,
    ) -> Result<(), StoreError> {
        let to = done["session"].as_str().map(|id| SessionId(id.to_owned()));
        let now = self.clock.now();
        let waited = lock(&self.start_queue).started(track, to.clone(), now);
        let Some(waiting) = waited else {
            return Ok(());
        };
        let (Some(from), DotWrite::StartSession { work, .. }) =
            (&waiting.moved_from, &waiting.write)
        else {
            return Ok(());
        };
        let state = lock(&self.inner).store.state()?;
        if let Some(track) = track_of(&state, track) {
            self.finish_limit_move(runtime, track, work, from, to);
        }
        Ok(())
    }

    /// 待ちをやめたことを、企画の動き（全体の流れ）に1行出す。全文はログにある。`inner` を持たずに呼ぶ。
    fn tell_dropped(&self, state: &StoredState, waiting: &Waiting, reason: &str) {
        let DotWrite::StartSession { work, .. } = &waiting.write else {
            return;
        };
        let title = track_of(state, &waiting.track).map_or(waiting.track.0.as_str(), |t| &t.title);
        let reason = one_line(reason);
        let now = self.clock.now();
        let entry = DeckEvent::TimelineAppended(TimelineEntry {
            rev: Rev(0),
            at: now,
            kind: TimelineKind::MessageSummary,
            summary: format!("Track「{title}」のホストの空き待ちをやめた：{reason}"),
            work: Some(work.clone()),
            session: None,
        });
        if let Err(error) = self.record(&mut lock(&self.inner), now, entry) {
            eprintln!(
                "deck-service: {} の空き待ちをやめたことを記録できない: {error}",
                waiting.track
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use deck_api::{IssueNumber, Priority, ProjectId, RepoRef, WorkRef};

    use super::*;

    fn at(secs: i64) -> Timestamp {
        Timestamp::from_unix_secs(1_796_117_400 + secs).unwrap()
    }

    fn waiting(track: &str, secs: i64, prompt: &str) -> Waiting {
        Waiting {
            track: TrackId(track.into()),
            at: at(secs),
            dot: Some(CoordinatorId("project-p".into())),
            adopted: true,
            known: Vec::new(),
            folder_failed: None,
            moved_from: None,
            ended: None,
            asked_again: false,
            write: DotWrite::StartSession {
                track: TrackId(track.into()),
                work: WorkRef {
                    project: ProjectId("p".into()),
                    repo: RepoRef {
                        owner: "o".into(),
                        name: "r".into(),
                    },
                    issue: IssueNumber(1),
                },
                prompt: prompt.into(),
                model: Some("opus".into()),
                effort: None,
                lanes: Some(vec!["tracks".into()]),
                host: None,
            },
        }
    }

    fn track(id: &str, priority: Option<Priority>) -> Track {
        Track {
            id: TrackId(id.into()),
            project: ProjectId("p".into()),
            title: "T".into(),
            column: Column::Todo,
            priority,
            tags: vec![],
            links: vec![],
            created_at: at(0),
            updated_at: at(0),
            archived_at: None,
            after: vec![],
            auto_start: None,
            lanes: vec![],
            model: None,
        }
    }

    #[test]
    fn the_queue_survives_a_restart_with_the_request_as_it_was() {
        let dir = tempfile::tempdir().unwrap();
        let mut queue = StartQueue::open(dir.path());
        queue.push(waiting("a", 0, "始める"));
        queue.push(waiting("b", 1, "始める"));
        // 同じ Track をもう一度頼むと、順番はそのままで中身だけ替わる。
        queue.push(waiting("a", 9, "直した指示"));
        queue.remove(&TrackId("b".into()));

        let again = StartQueue::open(dir.path());
        assert_eq!(again.file.waiting.len(), 1);
        let kept = again.get(&TrackId("a".into())).unwrap();
        assert_eq!(kept.at, at(0));
        assert!(matches!(
            &kept.write,
            DotWrite::StartSession { prompt, model, lanes, .. }
                if prompt == "直した指示"
                    && model.as_deref() == Some("opus")
                    && lanes.as_deref() == Some(&["tracks".to_owned()][..])
        ));
        assert_eq!(again.count_by_dot()[&CoordinatorId("project-p".into())], 1);

        // 壊れたファイルは、空として始める。
        fs::write(dir.path().join(FILE), "{").unwrap();
        assert!(StartQueue::open(dir.path()).file.waiting.is_empty());
        let kept = fs::read_to_string(dir.path().join("start_queue.json.broken")).unwrap();
        assert_eq!(kept, "{", "中身は残しておく");
    }

    /// 保護中のリポジトリの作業は、始めも消しもせずに飛ばす。dot が頼み直しても断るだけで、前の待ちは残る。
    #[test]
    fn work_in_a_protected_repository_is_skipped_until_it_is_released() {
        let h = super::super::board_sync::tests::harness();
        let service = &h.service;
        let (item, id) = (waiting("t", 0, "始める"), TrackId("t".into()));
        {
            let mut inner = lock(&service.inner);
            let event = deck_api::DeckEvent::TrackUpdated(track("t", None));
            service.record(&mut inner, at(0), event).unwrap();
        }
        lock(&service.start_queue).push(item.clone());
        let scope = deck_api::BotScope {
            kind: deck_api::BotScopeKind::RepoAll,
            repo: Some("o/r".into()),
            partition: None,
        };
        service.bot_test_exclusion(scope, true);
        let mut runtime = lock(&service.runtime);
        service.start_waiting_tracks(runtime.as_mut(), 0).unwrap();
        assert!(lock(&service.start_queue).contains(&id));
        let refused = service
            .run_dot_write(runtime.as_mut(), &item.write, None)
            .unwrap_err();
        assert!(refused.message.contains("保護中"), "{refused:?}");
        assert!(lock(&service.start_queue).contains(&id));

        service.bot_test_clear_exclusions();
        service.start_waiting_tracks(runtime.as_mut(), 0).unwrap();
        assert!(!lock(&service.start_queue).contains(&id), "解けたら見る");
    }

    /// 失敗が続いて止めている Track も、始めも消しもせずに飛ばす（#1052）。
    #[test]
    fn work_of_a_stopped_track_is_skipped_until_the_user_resumes_it() {
        let h = super::super::board_sync::tests::harness();
        let service = &h.service;
        let (item, id) = (waiting("t", 0, "始める"), TrackId("t".into()));
        {
            let mut inner = lock(&service.inner);
            let event = deck_api::DeckEvent::TrackUpdated(track("t", None));
            service.record(&mut inner, at(0), event).unwrap();
        }
        lock(&service.start_queue).push(item.clone());
        lock(&service.track_attempts).test_stop(&id, true);
        let mut runtime = lock(&service.runtime);
        service.start_waiting_tracks(runtime.as_mut(), 0).unwrap();
        let refused = service
            .run_dot_write(runtime.as_mut(), &item.write, None)
            .unwrap_err();
        assert!(refused.message.contains("止めている"), "{refused:?}");
        assert!(lock(&service.start_queue).contains(&id));

        lock(&service.track_attempts).test_stop(&id, false);
        service.start_waiting_tracks(runtime.as_mut(), 0).unwrap();
        assert!(!lock(&service.start_queue).contains(&id), "解けたら見る");
    }

    #[test]
    fn the_told_reason_is_one_short_line_without_secrets() {
        let token = format!("ghp_{}", "a1B2".repeat(9));
        let long = format!("fatal: 断られた\n  {token}\n{}", "行\n".repeat(3_000));
        let line = one_line(&long);
        assert!(line.starts_with("fatal: 断られた "), "{line}");
        assert!(!line.contains(&token) && !line.contains('\n'), "{line}");
        assert_eq!(line.chars().count(), REASON_CHARS);
    }

    #[test]
    fn higher_priority_starts_first_then_the_longest_waiting() {
        let mut queue = StartQueue::default();
        for (id, secs) in [("none", 0), ("late", 9), ("early", 1), ("high", 5)] {
            queue.push(waiting(id, secs, "x"));
        }
        let state = StoredState {
            tracks: vec![
                track("none", None),
                track("late", Some(Priority::P2)),
                track("early", Some(Priority::P2)),
                track("high", Some(Priority::P1)),
            ],
            ..StoredState::default()
        };
        let order: Vec<String> = queue.order(&state).into_iter().map(|id| id.0).collect();
        assert_eq!(order, ["high", "early", "late", "none"]);
    }
}
