//! ホストが混んでいて始められなかった作業の、待ち行列（#807）。
//!
//! dot の `start_track_session` が、枠か機械の重さ（`devices/placement.rs`）で断られたら、頼みをそのまま
//! ここに残し、定期の処理（10秒ごと）で始め直す。前は断るだけで、枠が空いてもだれも始めず、次の Todo の
//! 知らせか止まりの見張りまで待っていた。
//!
//! - 始める順は、前の Track を待って自動で始める Track（`track_order.rs`）と合わせて、`start_round.rs` が決める。
//! - 企画ごとの上限（`start_gate.rs`、#484）に届いて断られた頼みと、同じ企画で先に並ぶ作業が上限かホストの空きを
//!   待っている間に届いた頼みも、ここで待つ。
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
    ActBasis, AgentSession, ApiError, AutoStarted, BindingTarget, CardBadge, CardOrder, CardTone,
    Column, CoordinatorId, DeckEvent, Detail, Effort, MessagePageQuery, MessageRole, ProjectId,
    Provider, Rev, SessionId, SessionRole, SessionState, StartDrop, StartWait, TimelineEntry,
    TimelineKind, Timestamp, Track, TrackCard, TrackId, WorkHostChoice, WorkRef,
};
use deck_store::{StoreError, StoredState};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use super::attention_stale::works_on;
use super::bot_control::{fenced, held, is_pause_refusal};
use super::claude_account::{UsageSeat, limit_refusal_until};
use super::dot_workers::WORKER_NOTICE;
use super::dot_writes::{CODEX_AT_WORK, DotWrite};
use super::drain::is_drain_refusal;
use super::executor_guard::{is_leaving, reads_only};
use super::quoted::quoted;
use super::start_gate::{is_passing_folder_refusal, wait_of_refusal};
use super::start_log::StartVia;
use super::start_round::{Round, StartBlock, StartBlocks, waits_auto};
use super::start_waits::{MarkedBy, StartWaits, Unasked, Wait, known as known_or_none};
use super::todo_notice::attention_held;
use super::track_order::BeforeProblems;
use super::{
    MAX_PAGE, Service, claude_account, conflict, is_ended, lane_lock, limit_move, limit_resume,
    lock, merge_queue, track_order, tracks,
};

const FILE: &str = "start_queue.json";

/// 1回に始める件数。前の Track を待つ自動の開始も合わせて数える。残りは次の回（10秒後）に見る。使うのは
/// `start_round.rs`。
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
/// 待ちをやめて返した頼みを、bot にどうしてほしいか。
const PASS_AGAIN: &str =
    "要るなら、いま作業している会話に渡すか、始め直すときの指示に入れてください";

/// 止まった会話を次のアカウントへ回すのをやめるわけ。
const OTHER_ISSUE_WAITS: &str = "同じ Track の別の Issue の作業が、先に待ちに入った";

/// 同じく、[`Service::codex_at_work`] のとき。
const CODEX_HOLDS: &str = "同じ作業を Codex の会話が持っている";

/// 渡せない発言を続けて見ているとみなす、見回りの間の秒数（見回りは10秒ごと）。
const UNSENT_GAP_SECS: i64 = 120;

/// 覚えておく、利用枠が切れて次のアカウントへ回した会話の数。
const MOVED_KEPT: usize = 200;

/// 枠切れで止まった会話 `from` に続きが頼まれていて、まだ終わっていないので断る。
fn limit_goes_on(from: &SessionId) -> ApiError {
    conflict(format!(
        "利用枠が切れて止まった作業セッション（ID {from}）に続きが頼まれているので、\
         その結果が出るまで、この Track の作業を重ねて始めない"
    ))
}

/// 頼みを、だれが許したか。待つ間に決まりが変わったときの当て直し（`start_asks.rs`）で、[`Self::User`] のほかは今の決まりを
/// 見る。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum AllowedBy {
    /// 企画の承認の設定で、聞かずに通った。
    Settings,
    /// 利用者が1件ずつ許可した。
    User,
    /// 利用者のほか（おやすみモードなど）が、判断待ちに答えた。
    Deck,
}

/// 待っている作業1件。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub(super) struct Waiting {
    track: TrackId,
    /// 待ち始めた時刻。
    at: Timestamp,
    /// 頼んだ dot。始めた作業の節目を知らせる。
    #[serde(default)]
    dot: Option<CoordinatorId>,
    /// 頼んだときか、待つ間に、Track が採用の列（Todo・作業中・Preview）にあった。そのあとで出たら、待ちをやめる。
    adopted: bool,
    /// 頼んだとき、Track はもう自動の開始を待っていた。頼みのほうが新しいので、自動の開始があっても待ちをやめない。
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    over_auto: bool,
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
    /// だれが許したか。前の版が並べたものと、枠切れで止まった会話の続きは `None`。
    #[serde(
        default,
        deserialize_with = "known_or_none",
        skip_serializing_if = "Option::is_none"
    )]
    allowed: Option<AllowedBy>,
    /// 利用者に聞かずに受けた頼みなら、記録（`delegated_acts.rs`）と結ぶ印。
    #[serde(
        default,
        deserialize_with = "known_or_none",
        skip_serializing_if = "Option::is_none"
    )]
    unasked: Option<Unasked>,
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

    /// `session` が、待っている作業のものか。同じ Track の別の Issue の作業は違う（#1719・#1848）。Issue に紐づかない会話は、
    /// どの Issue も進め得るので `true`。
    fn is_for(&self, state: &StoredState, session: &SessionId) -> bool {
        self.work()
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
            // 利用者が「前の Track を待つ」と決めた作業は、枠切れの続きも待たせる（`limit_resume.rs` と同じ）。
            over_auto: false,
            known: known_sessions(state, track),
            folder_failed: None,
            moved_from: Some(moving.from),
            ended: Some(moving.ended),
            asked_again: false,
            allowed: None,
            unasked: None,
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

/// 利用枠の戻り待ちの作業が待つもの。どれか1つで始められる。
#[derive(Debug, Clone, Default)]
pub(super) struct WaitedSeats {
    /// 端末を選び直しながら断られた枠の、アカウント（枠切れの記録での名前）とモデル。
    pub(super) seats: Vec<(String, String)>,
    /// ほかの端末に置ければ始められる（混んでいたか、この回はもうつなぎに行かなかった）。
    pub(super) host: bool,
}

/// 待ち行列。ほかのロックを持ったまま取ってよい（中でほかのロックを取らない）。
#[derive(Debug, Default)]
pub(crate) struct StartQueue {
    path: Option<PathBuf>,
    file: QueueFile,
    /// 順番のアカウントがどれも利用枠切れで始められない Track と、いちばん早く戻る時刻（#683）。自動で始める
    /// Track も入る。始めようとするたびに入れ直すので、残さない。
    limited: BTreeMap<TrackId, Timestamp>,
    /// 利用枠の戻り待ちの Track が、最後に断られたときに待つことになった枠（#1823）。[`Self::limited`] と同じく残さない。
    seats: BTreeMap<TrackId, WaitedSeats>,
    /// 番が来ても始まらないわけのうち、カードに出したもの。
    blocks: StartBlocks,
    /// 前の Track の問題のうち、待っているカードに出したもの（#1450）。
    problems: BeforeProblems,
    /// 枠切れで止まった会話に渡せない発言が残っているのを、初めて見た時刻と、最後に見た時刻。
    unsent: BTreeMap<SessionId, (Timestamp, Timestamp)>,
    /// 自動で始める Track の、端末に作業フォルダを用意できなかった時刻（[`Waiting::folder_failed`] と同じ）。行列には
    /// 入らないので、ここで覚える。残さないので、起こし直すと1回目から数える。
    folders: BTreeMap<TrackId, Timestamp>,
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
            seats: BTreeMap::new(),
            blocks: StartBlocks::default(),
            problems: BeforeProblems::default(),
            unsent: BTreeMap::new(),
            folders: BTreeMap::new(),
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

    /// 待っている Track と、枠切れで止まった会話の続きか。並びは [`super::start_round`] が決める。
    pub(super) fn turns(&self) -> Vec<(TrackId, bool)> {
        let turn = |w: &Waiting| (w.track.clone(), w.moved_from.is_some());
        self.file.waiting.iter().map(turn).collect()
    }

    /// 枠切れで止まった会話の続きが待っているか。
    pub(super) fn has_moves(&self) -> bool {
        self.file.waiting.iter().any(|w| w.moved_from.is_some())
    }

    /// `track` で、枠切れで止まった会話の代わりに始める作業（dot が頼み直したものも）が待っているか。
    pub(super) fn moves_track(&self, track: &TrackId) -> bool {
        self.get(track).is_some_and(|w| w.moved_from.is_some())
    }

    /// `track` の今の列を伝える。待つ間に採用の列へ入ったものが、Idea に戻れば待ちをやめるように覚える。Done に入るか
    /// しまったあとで Idea に戻したものも、同じに扱う。1件ずつの許可が切れるときは、自動の開始の分（`start_waits.rs`）と同じ。
    pub(super) fn note_column(&mut self, track: &Track) {
        let mut waiting = self.file.waiting.iter_mut();
        let Some(waiting) = waiting.find(|w| w.track == track.id) else {
            return;
        };
        let before = (waiting.adopted, waiting.allowed);
        let left = waiting.adopted && !merge_queue::adopted_column(track.column);
        if lane_lock::released(track) || left {
            waiting.allowed.take_if(|by| *by == AllowedBy::User);
        }
        waiting.adopted |= track.column != Column::Idea || track.archived_at.is_some();
        if (waiting.adopted, waiting.allowed) != before {
            self.save();
        }
    }

    /// 利用者が、待っている `track` に、`work` を始める自動の開始を付け直した。同じ作業なら、そちらが新しいので、頼みは次の
    /// 見回りで外れる。別の Issue の頼みは、別に待つ（#1848）。枠切れで止まった会話の続きは頼みではないので、別の Issue の
    /// ものでも、利用者が待たせたら次のアカウントで始めない。
    pub(super) fn auto_set(&mut self, track: &TrackId, work: Option<&WorkRef>) {
        let found = self.get(track);
        let moves = found.is_some_and(|w| w.moved_from.is_some() && !w.asked_again);
        let other = !moves && work.is_some_and(|work| self.waits_other(track, work));
        self.set_over_auto(track, other);
    }

    /// 待っている `track` の、聞かずに受けた頼みの印を代え、前の印を返す。待っていなければ何もしない。
    pub(super) fn set_unasked(
        &mut self,
        track: &TrackId,
        unasked: Option<Unasked>,
    ) -> Option<Unasked> {
        let mut waiting = self.file.waiting.iter_mut();
        let waiting = waiting.find(|w| &w.track == track && w.unasked != unasked)?;
        let before = std::mem::replace(&mut waiting.unasked, unasked);
        self.save();
        before
    }

    /// 聞かずに受けた頼みを始める決まりが、`basis` に変わった。
    pub(super) fn rebase_unasked(&mut self, track: &TrackId, basis: ActBasis) {
        let unasked = self.get(track).and_then(|waiting| waiting.unasked.clone());
        if let Some(unasked) = unasked {
            self.set_unasked(track, Some(Unasked { basis, ..unasked }));
        }
    }

    /// 待っている `track` の頼みの、Issue と指示と、利用者が1件ずつ許可したか。待っていないか、枠切れで止まった会話の
    /// 続き（dot が頼み直していないもの）なら `None`。
    pub(super) fn asked(&self, track: &TrackId) -> Option<(WorkRef, String, bool)> {
        let waiting = self.get(track)?;
        if waiting.moved_from.is_some() && !waiting.asked_again {
            return None;
        }
        let DotWrite::StartSession { work, prompt, .. } = &waiting.write else {
            return None;
        };
        let by_user = waiting.allowed == Some(AllowedBy::User);
        Some((work.clone(), prompt.clone(), by_user))
    }

    /// 待っている `track` の頼みが、枠切れで止まった会話の続きも兼ねるか。
    pub(super) fn continues(&self, track: &TrackId) -> bool {
        self.get(track).is_some_and(|w| w.moved_from.is_some())
    }

    /// 待っている `track` の頼みを、もう始めなくてよいか。
    pub(super) fn is_over(&self, state: &StoredState, track: &TrackId) -> bool {
        let waiting = self.get(track);
        waiting.is_some_and(|waiting| no_longer_wanted(state, waiting).is_some())
    }

    /// 待っている `track` の頼みを、利用者が許可した。
    pub(super) fn approve(&mut self, track: &TrackId) {
        let mut waiting = self.file.waiting.iter_mut();
        if let Some(waiting) = waiting.find(|w| &w.track == track) {
            waiting.allowed = Some(AllowedBy::User);
            waiting.unasked = None;
            self.save();
        }
    }

    /// 待っている、聞かずに受けた頼みの印。
    pub(super) fn unasked(&self) -> impl Iterator<Item = &Unasked> {
        self.file.waiting.iter().filter_map(|w| w.unasked.as_ref())
    }

    /// 自動の開始を待つところへ、あとから「今始める」と頼まれて並んでいる `track` の作業。
    pub(super) fn asked_over_auto(&self, track: &TrackId) -> Option<WorkRef> {
        let waiting = self.get(track).filter(|w| w.over_auto)?;
        waiting.work().cloned()
    }

    /// `track` が待つ利用枠の、戻る時刻。
    pub(super) fn back_at(&self, track: &TrackId) -> Option<Timestamp> {
        self.limited.get(track).copied()
    }

    /// `track` の順番待ちで始める Issue。
    pub(super) fn work_of(&self, track: &TrackId) -> Option<WorkRef> {
        self.get(track)?.work().cloned()
    }

    /// 番が来ても始まらないわけを覚え直し、変わった Track を返す。
    pub(super) fn note_blocks(&mut self, blocks: StartBlocks) -> Vec<TrackId> {
        self.blocks.replace(blocks)
    }

    /// 前の Track の問題を覚え直し、札の変わった Track を返す。
    pub(super) fn note_problems(&mut self, problems: BeforeProblems) -> Vec<TrackId> {
        self.problems.replace(problems)
    }

    /// `track` が戻りを待つ利用枠。端末を選び直した作業は、断られた端末の数だけある。
    pub(super) fn usage_seats(&self, track: &TrackId) -> Vec<UsageSeat> {
        let back_at = self.back_at(track);
        let waited = self.seats.get(track).cloned().unwrap_or_default();
        let seat = |(login, model)| UsageSeat {
            login,
            model,
            back_at,
        };
        waited.seats.into_iter().map(seat).collect()
    }

    /// 利用枠の戻りを待つ `track` が、枠のあるほかの端末に置けるのも待っているか。
    pub(super) fn waits_for_host_too(&self, track: &TrackId) -> bool {
        self.seats.get(track).is_some_and(|waited| waited.host)
    }

    /// 自動で始める `track` の作業フォルダを用意できなかったので、まだやり直さない間か。
    pub(super) fn auto_folder_rests(&self, track: &TrackId, now: Timestamp) -> bool {
        let failed = self.folders.get(track);
        failed.is_some_and(|at| at.secs_until(now) < FOLDER_RETRY_SECS)
    }

    /// 自動で始める `track` の作業フォルダを用意できなかった。もう一度やり直してよければ `true`。
    pub(super) fn retry_auto_folder(&mut self, track: &TrackId, now: Timestamp) -> bool {
        self.folders
            .retain(|_, at| at.secs_until(now) < FOLDER_FORGET_SECS);
        match self.folders.remove(track) {
            Some(_) => false,
            None => {
                self.folders.insert(track.clone(), now);
                true
            }
        }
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
            // 別の Issue の頼みなら、前の頼みは外れる（知らせるのは呼ぶ側。#1794）。
            Some(old) if old.moved_from.is_none() && old.work() != waiting.work() => *old = waiting,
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
    pub(super) fn moves_other(&self, track: &TrackId, work: &WorkRef) -> bool {
        self.get(track)
            .is_some_and(|waiting| waiting.moved_from.is_some() && waiting.work() != Some(work))
    }

    /// `track` で、`work` とは別の作業が待っているか。
    pub(super) fn waits_other(&self, track: &TrackId, work: &WorkRef) -> bool {
        self.get(track)
            .is_some_and(|waiting| waiting.work() != Some(work))
    }

    /// 待っている `track` の頼みを、自動の開始があっても続けるか。
    fn set_over_auto(&mut self, track: &TrackId, over: bool) {
        let mut waiting = self.file.waiting.iter_mut();
        if let Some(waiting) = waiting.find(|w| &w.track == track && w.over_auto != over) {
            waiting.over_auto = over;
            self.save();
        }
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
        self.note_limit(track, None);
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
            None => {
                self.seats.remove(track);
                self.limited.remove(track)
            }
        };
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
pub(super) fn started_meanwhile(session: &AgentSession, since: Timestamp) -> bool {
    !is_ended(session.state)
        || (session.state == SessionState::Done && session.started_at.is_some_and(|at| at >= since))
}

/// もう始めなくてよいわけ。
fn no_longer_wanted(state: &StoredState, waiting: &Waiting) -> Option<(StartDrop, &'static str)> {
    let Some(track) = track_of(state, &waiting.track) else {
        return Some((StartDrop::Gone, "Track がなくなった"));
    };
    if track.archived_at.is_some() {
        return Some((StartDrop::Gone, "Track がしまわれた"));
    }
    if track.column == Column::Done {
        return Some((StartDrop::Done, "Track が Done に入った"));
    }
    if track_order::pending_auto(track) && !waiting.over_auto {
        let reason = "前の Track か区画を待って、自動で始める設定に変わった";
        return Some((StartDrop::Cancelled, reason));
    }
    // 枠切れで止まった会話の続きは、採用した作業だけ（前の版は、採用していないものも待たせた。#1709）。
    let adopted = waiting.adopted || waiting.moved_from.is_some() && !waiting.asked_again;
    if adopted && !merge_queue::adopted_column(track.column) {
        let reason = "Track が採用の列（Todo・作業中・Preview）から外れた";
        return Some((StartDrop::Unadopted, reason));
    }
    begun(state, waiting).map(|_| (StartDrop::AlreadyStarted, "Track の作業がもう始まっている"))
}

/// 待つ間に、別に始まった作業（[`Waiting::is_for`]）。
fn begun(state: &StoredState, waiting: &Waiting) -> Option<SessionId> {
    let track = track_of(state, &waiting.track)?;
    work_sessions(state, track)
        .into_iter()
        .filter(|s| waiting.is_for(state, &s.id) && !beside_the_stopped(waiting, s))
        .find(|s| !waiting.known.contains(&s.id) && started_meanwhile(s, waiting.at))
        .map(|s| s.id.clone())
}

/// 枠切れで止まった Claude の会話の横で動く Codex の会話か。渡すものを受け取っていないので、続きとはみなさない（#2171）。
fn beside_the_stopped(waiting: &Waiting, session: &AgentSession) -> bool {
    waiting.moved_from.is_some() && session.provider == Provider::Codex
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
            && !beside_the_stopped(waiting, s)
    };
    let mut found = work_sessions(state, track).into_iter().filter(meanwhile);
    found.next().map(|s| s.id.clone())
}

/// 企画の動きに出すわけ。`git` や SSH の出力が入り得るので、秘密を伏せて、1行にして切る。途中で切ると秘密の
/// 形が分からなくなるので、伏せるのが先。
pub(super) fn one_line(reason: &str) -> String {
    let redacted = crate::redact::redacted(reason);
    let words: Vec<&str> = redacted.split_whitespace().collect();
    words.join(" ").chars().take(REASON_CHARS).collect()
}

/// 作業そのものとは関係なく、いまは始めないだけの断りか（bot の停止・リポジトリの保護・版の切り替えの準備）。
pub(super) fn is_put_off(message: &str) -> bool {
    is_pause_refusal(message) || is_drain_refusal(message)
}

/// 始めるのを待っているわけの、カードの言葉。`cap` は企画の上限。前の Track と区画の待ちは、`track_order.rs` が出す。
fn wait_label(reason: StartWait, cap: Option<u32>) -> String {
    let label = match reason {
        StartWait::ProjectCap => match cap {
            Some(0) => "この企画は自動で始めない設定（上限0件）",
            Some(cap) => {
                return format!("この企画の上限（{cap}件）で順番待ち（空いたら自動で開始）");
            }
            None => "この企画の上限で順番待ち（空いたら自動で開始）",
        },
        StartWait::Paused => "bot の停止中（再開したら自動で開始）",
        StartWait::Protected => "リポジトリの保護中（解けたら自動で開始）",
        StartWait::Update => "更新で止めた作業の続きが先（済んだら自動で開始）",
        StartWait::Failures => "失敗が続いたので停止中（再開は利用者）",
        StartWait::Attention => "判断待ちが多いので待っている（減ったら自動で開始）",
        StartWait::SessionBusy => {
            "前の会話の手が空くか、終わるのを待っている（そのあと自動で開始）"
        }
        StartWait::Harness => "ハーネスを読めないので待っている（判断待ちで答えられる）",
        StartWait::Unreachable => "端末につながらない（つながったら自動で開始）",
        StartWait::Folder => FOLDER_WAIT,
        StartWait::Account => "企画の Claude アカウントを使えない（使えたら自動で開始）",
        StartWait::Usage => "Claude の利用枠の戻り待ち（戻ったら自動で開始）",
        StartWait::Budget => "予算の決まりで待っている（判断待ちで答えられる）",
        StartWait::Approval => "承認を待っています（判断待ちで答えられる）",
        StartWait::NotAdopted => "採用待ち（Todo にすると自動で開始）",
        StartWait::Before | StartWait::Lane | StartWait::Host => {
            "ホストの空き待ち（空いたら自動で開始）"
        }
    };
    label.to_owned()
}

/// Codex の会話が開いているので、自動で始めずに待つ Track の札（#2178）。
const CODEX_WAIT: &str = "開いている Codex の会話が終わるのを待っている（終わったら自動で開始）";

/// `track` の作業を、まだ終わっていない Codex の会話が受け持つか。
fn has_codex(state: &StoredState, track: &Track) -> bool {
    let sessions = work_sessions(state, track).into_iter();
    let mut open = sessions.filter(|s| !is_ended(s.state) && !is_leaving(s));
    open.any(reads_only)
}

/// 作業フォルダを用意できない Track の札。残っている Codex のせいなら、`codex_view.rs` が書き換える。
pub(super) const FOLDER_WAIT: &str = "まだ作業フォルダを用意できない（できしだい自動で開始）";

fn no_order() -> CardOrder {
    CardOrder {
        after: Vec::new(),
        next: Vec::new(),
        badge: None,
    }
}

/// 番が来ても始まらない Track の札。まだ番でないわけ（前の Track・区画・採用・承認）が出ていれば、そちらを残す。
fn blocked_label(
    block: Option<StartBlock>,
    order: &Option<CardOrder>,
    wait: Option<&Wait>,
    queued: bool,
) -> Option<String> {
    let badge = order.as_ref().and_then(|order| order.badge.as_ref());
    // `track_order.rs` は、始める番のものだけを「まもなく」にする。
    let preparing = !queued && badge.is_some_and(|badge| badge.tone == CardTone::Idle);
    let label = match block? {
        StartBlock::Gate(_) if wait.is_some_and(|wait| wait.reason == StartWait::Approval) => {
            return None;
        }
        StartBlock::Gate(_) if preparing => return None,
        // 再開しても始まらない。
        StartBlock::Gate(_) if wait.is_some_and(|wait| wait.cap == Some(0)) => return None,
        StartBlock::Gate(reason) => return Some(wait_label(reason, None)),
        StartBlock::Unused => "今使っていない企画なので、始めない（使うようにすると自動で開始）",
        StartBlock::Unknown => "企画の一覧を読めないので待っている（直ると自動で開始）",
        StartBlock::Preparing => FOLDER_WAIT,
        StartBlock::NoClone => "手元の clone がないので、始められない（用意すると自動で開始）",
    };
    Some(label.into())
}

/// 始めるのを待っている Track のカードに、わけを出す。前の Track や区画を待っていれば、そのバッジを残す（控えは最後の
/// 見回りのものなので、今の様子から作ったバッジのほうが新しい）。
pub(super) fn fill_cards(
    queue: &StartQueue,
    waits: &StartWaits,
    blocks: &StartBlocks,
    state: &StoredState,
    cards: &mut [TrackCard],
) {
    for card in cards.iter_mut() {
        if waits.approved(&card.track).is_some() {
            card.display.order = track_order::approved_card_order(&card.track, state);
        }
        let queued = queue.contains(&card.track.id);
        let auto = waits_auto(&card.track);
        let wait = waits.wait(&card.track.id).filter(|_| queued || auto);
        if let Some(label) = blocked_label(
            blocks.get(&card.track.id),
            &card.display.order,
            wait,
            queued,
        ) {
            let order = card.display.order.get_or_insert_with(no_order);
            order.badge = Some(CardBadge {
                label,
                tone: CardTone::Idle,
            });
            continue;
        }
        let reason = match wait {
            Some(wait) if !wait.reason.preparing() => wait.reason,
            Some(wait) if wait.reason == StartWait::Approval => wait.reason,
            // 前の Track と区画の待ちは、`track_order.rs` が出している。
            Some(wait) if auto && wait.reason != StartWait::NotAdopted => continue,
            Some(wait) if queued && !auto && wait.reason == StartWait::NotAdopted => wait.reason,
            _ if queued => StartWait::Host,
            _ => continue,
        };
        let order = card.display.order.get_or_insert_with(no_order);
        let waits_now = order
            .badge
            .as_ref()
            .is_some_and(|b| b.tone == CardTone::Idle);
        // 自動の開始を待つ Track に「今始める」頼みが届いて並んでいれば、待っているのは前の Track ではない。
        let over = matches!(reason, StartWait::Usage | StartWait::Approval);
        if !waits_now || over || (queued && auto) {
            let codex =
                reason == StartWait::SessionBusy && !queued && has_codex(state, &card.track);
            order.badge = Some(CardBadge {
                label: match codex {
                    true => CODEX_WAIT.into(),
                    false => wait_label(reason, wait.and_then(|wait| wait.cap)),
                },
                tone: CardTone::Idle,
            });
        }
    }
}

impl Service {
    /// `deck_state` の Track のうち、順番待ちにあるものに `waiting_for_host` を、始めるのを待っているものにわけ
    /// （`start_wait`）を添える。
    pub(crate) fn mark_waiting_tracks(&self, summary: &mut Value) {
        // bot の停止中は見回らないので、その間に待つのをやめたものが控えに残っている。
        let state = lock(&self.inner).store.state().unwrap_or_else(|error| {
            eprintln!("deck-service: 待っている作業を読めない: {error}");
            StoredState::default()
        });
        let auto = state.tracks.iter().filter(|track| waits_auto(track));
        let auto: HashSet<&TrackId> = auto.map(|track| &track.id).collect();
        let blocks = self.start_blocks(&state);
        let queue = lock(&self.start_queue);
        let waits = lock(&self.start_waits);
        let Some(tracks) = summary.get_mut("tracks").and_then(Value::as_array_mut) else {
            return;
        };
        self.mark_stopped_tracks(tracks);
        self.mark_limited_tracks(&queue, &state, tracks);
        for track in tracks {
            let Some(id) = track["id"].as_str().map(|id| TrackId(id.to_owned())) else {
                continue;
            };
            let waiting = queue.contains(&id) || auto.contains(&id);
            if let Some(wait) = waits.wait(&id).filter(|_| waiting) {
                track["start_wait"] = json!(wait.reason);
            }
            match blocks.get(&id) {
                // 停止中は見回らないので、控えは止める前のもの。
                Some(StartBlock::Gate(reason)) => {
                    let kept = waits.wait(&id).is_some_and(|wait| {
                        wait.reason == StartWait::Approval || wait.cap == Some(0)
                    });
                    if !kept {
                        track["start_wait"] = json!(reason);
                    }
                }
                Some(StartBlock::Unused) => {
                    track["not_starting"] = json!("今使っていない企画なので始めない");
                }
                Some(StartBlock::Unknown) => {
                    track["not_starting"] = json!("企画の一覧を読めないので待っている");
                }
                Some(StartBlock::Preparing) => {
                    track["not_starting"] = json!("手元の clone を用意している途中");
                }
                Some(StartBlock::NoClone) => {
                    track["not_starting"] = json!("手元の clone がないので始められない");
                }
                None => {}
            }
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
        allowed: Option<AllowedBy>,
    ) -> Result<Value, ApiError> {
        // 失敗が続いて止めている Track（#1052）。前から待っていれば、並びは残す。
        self.refuse_stopped_write(write)?;
        let DotWrite::StartSession {
            track, work, lanes, ..
        } = write
        else {
            return self.process_dot_write(runtime, write, requester, allowed);
        };
        // bot の停止中と保護中（#773）は、始めず、待ち行列にも足さない（停止中に利用者が承認した頼みは、
        // 判断待ちが開いたまま残る）。前から待っている分は、そのまま残す。
        if !self.bot_running() {
            return Err(fenced());
        }
        if self.gate_wait(&work.repo).is_some() {
            return Err(held());
        }
        let resumed = self.resumed_after_limit(track, work)?;
        if resumed.is_some() {
            // 続きがもう終わっていれば、断らない。
            self.pump_locked(runtime);
        }
        if resumed.is_some()
            && let Some(from) = self.resumed_after_limit(track, work)?
        {
            return Err(limit_goes_on(&from));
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
        let state = lock(&self.inner).store.state()?;
        // 区画の待ちは Track に1つなので、この頼みが入ると、待っていた別の Issue の自動の開始は外れる。
        let lane_other = track_of(&state, track)
            .filter(|t| waits_auto(t))
            .and_then(|t| self.auto_work(&state, t))
            .filter(|own| own != work);
        // 区画がふさがっていれば、順番より先に、区画の待ちにする。
        let in_line = track_of(&state, track)
            .filter(|t| moved_from.is_none() && !lane_lock::busy(&state, t, lanes.as_deref()));
        // 判断待ちの段階で止める企画（#783）。利用者がその場で許可した頼みは、画面から始めるのと同じに扱う。
        let pressed = match in_line.filter(|_| allowed != Some(AllowedBy::User)) {
            Some(t) => self.pressure_holds(&state)?.held(t),
            None => None,
        };
        let ahead = match pressed {
            Some(message) => Some((StartWait::Attention, message)),
            None => in_line
                .and_then(|t| self.ahead_of(&state, t))
                .map(|reason| (reason, "同じ企画で、先に並んでいる作業が空きを待っている")),
        };
        let usage_ahead = in_line.map_or_else(Vec::new, |t| self.usage_ahead(&state, t));
        let mut unsent = None;
        let mut asked = write.clone();
        if let Some((from, since)) = moved_from {
            // 送ったばかりの続きで動き出したことも見る。
            self.pump_locked(runtime);
            let state = lock(&self.inner).store.state()?;
            if self.limit_move_held(&state, &from) {
                return Err(limit_goes_on(&from));
            }
            if let DotWrite::StartSession { prompt, .. } = &mut asked {
                *prompt = self.with_limit_undone(prompt, &from, since);
            }
            unsent = Some(from).filter(|from| self.limit_move_unsent(from));
        }
        let (result, reason) = match ahead {
            Some((reason, message)) => (Err(conflict(message)), Some(reason)),
            None => {
                let result = self.process_dot_write_after(
                    runtime,
                    &asked,
                    requester,
                    allowed,
                    &usage_ahead,
                    false,
                );
                let refused = result.as_ref().err();
                let reason = refused.and_then(|error| wait_of_refusal(&error.message));
                (result, reason)
            }
        };
        match result {
            // 始めようとしている間に止まったか、保護されたか、版の切り替えの準備に入った。前からの待ちは残す。
            Err(error) if is_put_off(&error.message) => Err(error),
            // 列は Track に1つなので、段階で止めた頼みを入れると、枠切れで止まった別の Issue の会話の続きが外れる。続きは
            // 段階では止めないので、新しい頼みのほうを断る（#783）。
            Err(mut error) if pressed.is_some() && beside() => {
                error.message.push_str(
                    "。この Track では、枠切れで止まった別の Issue の会話の続きが待っているので、順番待ちにも入れていない。続きが終わってから頼み直すこと",
                );
                Err(error)
            }
            Err(error)
                if let Some(
                    reason @ (StartWait::Host
                    | StartWait::ProjectCap
                    | StartWait::Usage
                    | StartWait::Attention),
                ) = reason =>
            {
                let state = lock(&self.inner).store.state()?;
                let found = track_of(&state, track);
                let back = limit_refusal_until(&error.message);
                if beside() {
                    self.yield_move(runtime, &state, track, OTHER_ISSUE_WAITS);
                }
                let replaced = {
                    let mut queue = lock(&self.start_queue);
                    let other = queue.waits_other(track, work);
                    other.then(|| queue.remove(track)).flatten()
                };
                if let Some(old) = &replaced {
                    self.end_wait(&state, track, StartDrop::Cancelled);
                    // 同じ Issue の自動の開始が残っていれば、そちらで始まる。
                    if let Some(old_work) = old.work()
                        && lane_other.as_ref() != Some(old_work)
                    {
                        self.tell_replaced(&state, track, old_work, work, old.dot.clone());
                    }
                }
                let waiting = Waiting {
                    track: track.clone(),
                    at: self.clock.now(),
                    dot: requester.cloned(),
                    adopted: found.is_some_and(|t| merge_queue::adopted_column(t.column)),
                    over_auto: found.is_some_and(track_order::pending_auto),
                    known: found.map_or_else(Vec::new, |t| known_sessions(&state, t)),
                    folder_failed: None,
                    moved_from: None,
                    ended: None,
                    asked_again: false,
                    allowed,
                    unasked: None,
                    write: write.clone(),
                };
                {
                    let mut queue = lock(&self.start_queue);
                    queue.note_limit(track, back);
                    queue.push(waiting);
                }
                self.note_waits(&state, vec![(track.clone(), work.project.clone(), reason)]);
                let never = matches!(reason, StartWait::ProjectCap | StartWait::Attention)
                    && self.start_policy(&state).cap(&work.project) == Some(0);
                let then = if never {
                    "順番待ちに入れたが、この企画は自動で始めない設定（上限0件）なので、待っても始まらない。利用者に、上限を上げるか、画面の「作業用を始める」で始めるかを伝えること。同じ Track を重ねて始めないこと"
                } else {
                    "順番待ちに入れたので、始められるようになりしだい Deck がこの指示で自動で始める。同じ Track を重ねて始めないこと"
                };
                Ok(json!({
                    "status": "waiting",
                    "track": track,
                    "reason": reason,
                    "message": format!("{}。{then}", error.message),
                }))
            }
            // 待っている別の Issue の作業とは別なので、断られても、その待ちは消さない。
            Err(error) if lock(&self.start_queue).waits_other(track, work) => Err(error),
            // 枠切れで止まった会話の待ちは、次の見回りが [`CODEX_HOLDS`] で扱う。
            Err(error)
                if error.message == CODEX_AT_WORK && lock(&self.start_queue).continues(track) =>
            {
                Err(error)
            }
            // 前から待っていれば、待てば始められる断りでは消さない。端末に作業フォルダを用意できないときも、
            // 待ち行列がやり直すので残す。
            Err(mut error) if reason.is_some() && lock(&self.start_queue).contains(track) => {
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
                if done["status"] == "waiting" {
                    let state = lock(&self.inner).store.state()?;
                    if beside() {
                        self.yield_move(runtime, &state, track, OTHER_ISSUE_WAITS);
                    }
                    // 同じ Issue の頼みが順番待ちに残っていれば、そちらで始まる。
                    let kept = |old: &WorkRef| {
                        let queue = lock(&self.start_queue);
                        queue.contains(track) && !queue.waits_other(track, old)
                    };
                    if let Some(old) = lane_other.as_ref().filter(|old| !kept(old)) {
                        self.tell_replaced(&state, track, old, work, requester.cloned());
                    }
                }
                self.end_waiting(runtime, track, work, &done, allowed, true)?;
                Ok(done)
            }
            Err(error) => {
                // わけは頼んだ dot に返る。前から待っていれば、待ちをやめたことも残す。
                let dropped = lock(&self.start_queue).remove(track);
                if let Some(waiting) = dropped {
                    let state = lock(&self.inner).store.state()?;
                    eprintln!(
                        "deck-service: {track} を頼み直して始められないので、順番待ちをやめる: {}",
                        error.message
                    );
                    self.end_wait(&state, track, StartDrop::Refused);
                    self.tell_dropped(&state, &waiting, &error.message);
                    self.tell_unsent(&state, &waiting, &error.message);
                    if let Some(from) = &waiting.moved_from {
                        self.give_up_limit_stop(runtime, from, true);
                    }
                }
                Err(error)
            }
        }
    }

    /// `track` で `work` を進める会話のうち、枠切れで止まったあとに Deck が続きを頼み、その続きがまだ終わっていないもの。
    /// 横で同じ作業を始めないように見る（#1823）。次のアカウントへ回すのを待つものは、[`Self::limit_move_held`] が見る。
    fn resumed_after_limit(
        &self,
        track: &TrackId,
        work: &WorkRef,
    ) -> Result<Option<SessionId>, ApiError> {
        let state = lock(&self.inner).store.state()?;
        let sessions =
            track_of(&state, track).map_or_else(Vec::new, |track| work_sessions(&state, track));
        for session in sessions {
            let id = &session.id;
            if is_ended(session.state) || !works_on(&state, id, work) {
                continue;
            }
            // 返事が始まると、頼んだことの控え（`limit_asked`）は消える。そのあとは、答えているのがその頼みかを見る。
            if self.limit_asked(id)
                || (limit_move::in_motion(session) && self.answers_limit_resume(id)?)
            {
                return Ok(Some(id.clone()));
            }
        }
        Ok(None)
    }

    /// `session` に最後に届いた頼みが、枠が戻ったあとの続きの頼みか。
    fn answers_limit_resume(&self, session: &SessionId) -> Result<bool, ApiError> {
        let mut before = None;
        loop {
            let query = MessagePageQuery {
                before,
                after: None,
                limit: MAX_PAGE,
                detail: Detail::Summary,
            };
            let page = self.messages(session, query)?;
            // 道具の結果も利用者の側の発言なので、文のあるものだけを見る。
            let asked = page.messages.iter().rev().find_map(|message| {
                let text = message.text();
                let ask = message.role == MessageRole::User
                    && message.parent_tool_use_id.is_none()
                    && !text.trim().is_empty();
                ask.then_some(text)
            });
            if let Some(text) = asked {
                return Ok(limit_resume::asks_to_go_on(&text));
            }
            match page.messages.first() {
                Some(first) if page.has_more => before = Some(first.seq),
                _ => return Ok(false),
            }
        }
    }

    /// `targets` の Track を利用枠切れで断ったときの、待つ枠を覚える（#1823）。
    pub(super) fn note_usage_seats(&self, targets: &[BindingTarget], waited: &WaitedSeats) {
        let mut queue = lock(&self.start_queue);
        for target in targets {
            if let BindingTarget::Track(id) = target {
                queue.seats.insert(id.clone(), waited.clone());
            }
        }
    }

    /// 待っている作業を1件試す。待たせたら、わけを `round` に残す。`runtime` のロックを持ったまま呼ぶ。
    pub(super) fn try_waiting(
        &self,
        runtime: &mut dyn AgentRuntime,
        round: &mut Round,
        id: &TrackId,
    ) -> Result<(), StoreError> {
        let found = lock(&self.start_queue).get(id).cloned();
        let Some(waiting) = found else {
            return Ok(());
        };
        let DotWrite::StartSession { work, host, .. } = &waiting.write else {
            lock(&self.start_queue).remove(id);
            return Ok(());
        };
        let state = self.round_state(round)?;
        let project = track_of(&state, id).map_or(&work.project, |track| &track.project);
        // 止まった会話に続きを頼まれていれば、その結果を見てから決める（`limit_move.rs`）。
        let from = waiting.moved_from.as_ref();
        if from.is_some_and(|from| self.limit_move_held(&state, from)) {
            round.wait(id, project, StartWait::SessionBusy);
            return Ok(());
        }
        // 続きがもう始まっている（始めたことを残す前にサービスが落ちたか、利用者が始めた）。
        if let Some(from) = from
            && let Some(to) = continued(&state, &waiting)
        {
            eprintln!("deck-service: {from} の続きは、もう {to} で始まっている");
            // 利用者が始めた会話を、聞かずに受けた頼みが始まったものと取り違えない（#236）。止まった会話はこのあと閉じるので、
            // 渡せなかった頼みは残らない（Deck が始めた会話なら、始めるときの指示に入れてある）。
            if !self.started_by_bot(&to).unwrap_or(false) {
                lock(&self.start_queue).set_unasked(id, None);
                if let Some(unsent) = self.limit_unsent_text(from, UNSENT_SHOWN) {
                    let reason = format!("別の会話（ID {to}）で作業が始まった");
                    self.push_unsent(&state, &waiting, &reason, &unsent, PASS_AGAIN);
                }
            }
            let done = json!({ "session": to });
            return self.end_waiting(
                runtime,
                id,
                work,
                &done,
                waiting.allowed,
                waiting.asked_again,
            );
        }
        // 前からある会話が Track につながった。続きを進めているとは限らないので、頼んだ dot に知らせる。
        if from.is_some() && begun(&state, &waiting).is_some() {
            let reason = "Track に別の会話がつながった";
            self.drop_waiting(runtime, &state, &waiting, StartDrop::AlreadyStarted, reason);
            return Ok(());
        }
        if let Some((drop, reason)) = no_longer_wanted(&state, &waiting) {
            // 別の Issue の自動の開始に替わり、それが利用者の設定でなければ（bot の別の頼みか、ラベルから付いたもの）、
            // 外したことを bot は知らない（#1794）。同じ Issue なら、その自動の開始が作業を続ける。
            let other = track_of(&state, id).filter(|track| waits_auto(track));
            let other = other.filter(|track| {
                let own = self.auto_work(&state, track);
                own.is_some_and(|own| own != *work) && !lock(&self.start_waits).set_by_user(track)
            });
            if drop == StartDrop::Cancelled && other.is_some() {
                if from.is_some() {
                    self.yield_move(runtime, &state, id, reason);
                } else {
                    self.drop_waiting(runtime, &state, &waiting, drop, reason);
                }
                return Ok(());
            }
            eprintln!("deck-service: {id} の順番待ちをやめる: {reason}");
            lock(&self.start_queue).remove(id);
            self.end_wait(&state, id, drop);
            self.tell_dropped(&state, &waiting, reason);
            // Done に入れたか採用を外したものは、先に #1709 が列から外して知らせる。開いた PR があるなどで残ったものだけを返す。
            self.drop_withdrawn_messages()?;
            self.tell_unsent(&state, &waiting, reason);
            return Ok(());
        }
        // 待つ間に許しがなくなっていれば、始めずに聞く（`start_asks.rs`）。
        let held = track_of(&state, id).and_then(|track| self.held_queued(&state, track));
        if let Some(held) = &held {
            if let Some(wait) = self.hold_unpermitted(held) {
                round.wait(id, project, wait);
                return Ok(());
            }
            self.rebase_held(held);
        }
        // bot が停止しているか（1件ごとに時間がかかるので、途中で停止し得る）、リポジトリが保護中なら、解ける
        // まで飛ばす（#773）。
        if let Some(reason) = self.gate_wait(&work.repo) {
            round.wait(id, project, reason);
            return Ok(());
        }
        // 失敗が続いて止めている Track は、利用者が再開を選ぶまで飛ばす（#1052）。
        if self.track_stopped(id) {
            round.wait(id, project, StartWait::Failures);
            return Ok(());
        }
        // 段階（#783）は新しい作業だけを止め、枠切れで止まった会話の続きは止めない。
        let new_work = track_of(&state, id).filter(|_| from.is_none());
        let pressed = match new_work {
            Some(track) => self.held_by_pressure(round, &state, track)?,
            None => false,
        };
        if pressed || attention_held(&state).contains_key(project) {
            round.wait(id, project, StartWait::Attention);
            return Ok(());
        }
        let pure_move = from.filter(|_| !waiting.asked_again);
        if let Some(from) = pure_move {
            match limit_move::still_stopped(&state, id, from, waiting.ended.as_ref()) {
                Ok(true) => {}
                // 同じ Track の作業がほかで動いている。手が空くまで待つ。
                Ok(false) => {
                    round.wait(id, project, StartWait::SessionBusy);
                    return Ok(());
                }
                Err(reason) => {
                    self.drop_waiting(runtime, &state, &waiting, StartDrop::Cancelled, reason);
                    return Ok(());
                }
            }
        }
        // 始めても断られる。待ちを消すと、枠が戻ったら続ける予定もなくなるので、先に見てそちらへ渡す（#2171）。
        if from.is_some() && self.codex_at_work(&state, id, work) {
            self.yield_move(runtime, &state, id, CODEX_HOLDS);
            return Ok(());
        }
        // 上限は、時間のかかる確かめの前に見る。
        if track_of(&state, id).is_some_and(|track| self.over_cap(&state, track)) {
            lock(&self.start_queue).note_limit(id, None);
            round.wait(id, project, StartWait::ProjectCap);
            return Ok(());
        }
        let now = self.clock.now();
        let resting = |at: Timestamp| at.secs_until(now) < FOLDER_RETRY_SECS;
        if waiting.folder_failed.is_some_and(resting) {
            round.wait(id, project, StartWait::Folder);
            return Ok(());
        }
        let place = (project.clone(), host.clone());
        if let Some(reason) = round.full(&place) {
            round.wait(id, project, reason);
            return Ok(());
        }
        // 区画の待ちに移ると、自動の開始が書き換わる。そこに同じ Track の別の Issue の作業が待っていれば、空くまでここで待つ。
        if track_of(&state, id).is_some_and(|track| self.lane_wait_taken(&state, track, &waiting)) {
            round.wait(id, project, StartWait::Lane);
            return Ok(());
        }
        let repos = vec![work.repo.clone()];
        let dot = waiting.dot.as_ref();
        // 並べたあとに、止まった会話へ頼みが届いたり、取り消されたりしている。始める直前の中身で作り直す。
        let mut write = waiting.write.clone();
        let unsent = from.filter(|from| self.limit_move_unsent(from));
        if let DotWrite::StartSession { prompt, .. } = &mut write
            && let Some(from) = from
        {
            if waiting.asked_again {
                *prompt = self.with_limit_undone(prompt, from, waiting.at);
            } else if works_on(&state, from, work)
                && let Some(new) = self.limit_move_prompt(&state, from, id)
            {
                *prompt = new;
            } else {
                // 並べたときの指示で始めると、そのあとに届いた頼みが抜ける。
                let reason = "止まった会話が Track か Issue から外れた";
                self.drop_waiting(runtime, &state, &waiting, StartDrop::Cancelled, reason);
                return Ok(());
            }
        }
        let continues = pure_move.is_some();
        let result =
            self.process_dot_write_after(runtime, &write, dot, waiting.allowed, &[], continues);
        let refused = result.as_ref().err().map(|error| error.message.as_str());
        let back = refused.and_then(limit_refusal_until);
        lock(&self.start_queue).note_limit(id, back);
        let reason = refused.and_then(wait_of_refusal);
        // 次のアカウントも使えなくなったら、回すのをやめる。枠が戻れば、止まった会話をそのまま続けられる。
        let no_next =
            pure_move.is_some() && refused.is_some_and(claude_account::is_account_refusal);
        match (result, reason) {
            (Ok(done), _) => {
                if let Some(from) = unsent {
                    self.drop_limit_unsent(from);
                }
                self.end_waiting(
                    runtime,
                    id,
                    work,
                    &done,
                    waiting.allowed,
                    pure_move.is_none(),
                )?;
                if done["status"] == "waiting" {
                    // 区画の待ちに移った。待ち方と、引き継がないもの（モデルなど）を dot に伝える。
                    if let Some((dot, message)) = dot.zip(done["message"].as_str()) {
                        self.queue_dot_result(
                            runtime,
                            dot,
                            repos,
                            format!("{WORKER_NOTICE}\n順番を待っていた作業（{id}）は、区画の待ちに移りました。\n{message}"),
                        );
                    }
                } else {
                    round.started += 1;
                    if let Some(held) = &held {
                        self.note_started_overnight(held);
                    }
                }
            }
            // 枠が戻ったら、Deck が止まった会話をそのまま続ける（`limit_resume.rs`）。
            (Err(error), _) if no_next && self.leave_to_reset(&state, &waiting) => {
                eprintln!(
                    "deck-service: {id} は次のアカウントでも続けられないので、枠が戻るのを待つ: {}",
                    error.message
                );
            }
            (Err(error), Some(reason)) if !no_next => {
                // 端末のわけなら、同じ端末の残りは次の回に見る（1件ごとに SSH の時間切れを待たない）。
                round.refused(place, reason, &error.message);
                // 続けて作業フォルダを用意できなければ、待ちをやめる。clone を用意している間（#419）などは待ち続ける。
                if reason != StartWait::Folder
                    || is_passing_folder_refusal(&error.message)
                    || lock(&self.start_queue).retry_folder(id, self.clock.now())
                {
                    round.wait(id, project, reason);
                } else {
                    let why = &error.message;
                    self.drop_waiting(runtime, &state, &waiting, StartDrop::Refused, why);
                }
            }
            (Err(error), _) => {
                let why = &error.message;
                self.drop_waiting(runtime, &state, &waiting, StartDrop::Refused, why);
            }
        }
        Ok(())
    }

    /// `waiting` の区画がふさがっていて、区画の待ち（自動の開始。Track に1つ）には、同じ Track の別の Issue の作業がもう
    /// 待っているか。
    fn lane_wait_taken(&self, state: &StoredState, track: &Track, waiting: &Waiting) -> bool {
        let DotWrite::StartSession { work, lanes, .. } = &waiting.write else {
            return false;
        };
        waits_auto(track)
            && self.auto_work(state, track).is_some_and(|own| &own != work)
            && lane_lock::busy(state, track, lanes.as_deref())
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

    /// `reason` のわけ（同じ Track の別の Issue の作業が、Track に1つの待ちに入ったか、同じ作業を Codex の会話が持っている）で、
    /// 止まった会話を次のアカウントへ回すのをやめる。続きを頼まれて進んでいるならその結果に任せ、そうでなければ枠が戻ったら
    /// 同じ会話で続ける。続けないことと、dot が頼み直した指示を渡さないことは、dot に知らせる。
    fn yield_move(
        &self,
        runtime: &mut dyn AgentRuntime,
        state: &StoredState,
        track: &TrackId,
        reason: &str,
    ) {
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
            self.drop_waiting(runtime, state, &waiting, StartDrop::Cancelled, reason);
            return;
        };
        self.end_wait(state, track, StartDrop::Cancelled);
        eprintln!(
            "deck-service: {track} の {from} は次のアカウントへ回さない（{reason}。{goes_on}）"
        );
        let (Some(dot), Some(work), true) = (&waiting.dot, waiting.work(), waiting.asked_again)
        else {
            return;
        };
        let title = track_of(state, track).map_or_else(String::new, |t| quoted(&t.title));
        let why = match reason {
            CODEX_HOLDS => CODEX_HOLDS,
            _ => "同じ Track の別の Issue の作業が先に待ちに入った",
        };
        let text = format!(
            "{WORKER_NOTICE}\nTrack「{title}」（{track}）で頼み直した Issue #{} の作業は、{why}ので、新しくは始めません。利用枠が切れて止まった会話（ID {from}）は、{goes_on}。\n頼み直した指示は渡していません。要るなら send_to_session で渡してください。",
            work.issue.0
        );
        // 送ると出来事を取り出し、止まった会話の待ちが入り直すことがあるので、送るのは次の定期の処理に任せる。
        self.push_dot_result(dot, vec![work.repo.clone()], text);
    }

    /// 同じ Track の別の Issue（`new`）の頼みが待ちに入ったので、待っていた `old` の頼みが外れた。頼んだ dot（分からなければ
    /// 企画の dot）と、企画の動きに知らせる。
    fn tell_replaced(
        &self,
        state: &StoredState,
        track: &TrackId,
        old: &WorkRef,
        new: &WorkRef,
        dot: Option<CoordinatorId>,
    ) {
        let title = track_of(state, track).map_or("", |t| t.title.as_str());
        let (gone, came) = (old.issue.0, new.issue.0);
        self.note_dropped(
            track,
            title,
            old,
            &format!("Issue #{gone} の代わりに、Issue #{came} の作業が待ちに入った"),
        );
        let Some(dot) = dot.or_else(|| self.project_dot_origin(&old.project)) else {
            return;
        };
        let title = quoted(title);
        let text = format!(
            "{WORKER_NOTICE}\nTrack「{title}」（{track}）で始めるのを待っていた Issue #{gone} の作業は、同じ Track の Issue #{came} の頼みが同じ待ちに入ったので、外れました（待ちは Track に1つです）。Issue #{gone} は自動では始まりません。\n要るなら、Issue #{came} の作業が始まってから、もう一度 start_track_session で頼んでください。"
        );
        self.push_dot_result(&dot, vec![old.repo.clone()], text);
    }

    /// 外した企画の順番待ちを、すべてやめる（#419）。
    pub(super) fn drop_project_waits(
        &self,
        runtime: &mut dyn AgentRuntime,
        state: &StoredState,
        project: &ProjectId,
    ) {
        let waiting = lock(&self.start_queue).tracks();
        for id in waiting {
            if track_of(state, &id).is_none_or(|track| &track.project != project) {
                continue;
            }
            let found = lock(&self.start_queue).get(&id).cloned();
            if let Some(waiting) = found {
                let reason = "企画を外した";
                self.drop_waiting(runtime, state, &waiting, StartDrop::Cancelled, reason);
            }
        }
    }

    /// 始められないので待ちをやめ、頼んだ dot にわけを知らせる。
    fn drop_waiting(
        &self,
        runtime: &mut dyn AgentRuntime,
        state: &StoredState,
        waiting: &Waiting,
        drop: StartDrop,
        reason: &str,
    ) {
        let id = &waiting.track;
        lock(&self.start_queue).remove(id);
        self.end_wait(state, id, drop);
        // 続きは bot に任せるので、枠が戻っても Deck からは頼まない（#1223）。
        if let Some(from) = &waiting.moved_from {
            self.give_up_limit_stop(runtime, from, true);
        }
        eprintln!("deck-service: 順番を待っていた {id} を始められない: {reason}");
        self.tell_dropped(state, waiting, reason);
        let (Some(dot), DotWrite::StartSession { work, .. }) = (&waiting.dot, &waiting.write)
        else {
            return;
        };
        let title = track_of(state, id).map_or_else(String::new, |t| quoted(&t.title));
        let unsent = self
            .unsent_lost(state, waiting)
            .map(|text| format!("\n渡せなかった頼み:\n{text}"))
            .unwrap_or_default();
        let text = match &waiting.moved_from {
            Some(from) if !waiting.asked_again => {
                let found = state.sessions.iter().find(|s| &s.id == from);
                let next = if found.is_some_and(|s| !is_ended(s.state)) {
                    "止まった会話は残っています。続きが要るなら、枠が戻ってから send_to_session で頼むか、直せるなら直して始め直してください。".to_owned()
                } else {
                    format!(
                        "止まった会話も終わっています。続きが要るなら、直せるなら直して始め直してください。{unsent}"
                    )
                };
                format!(
                    "{WORKER_NOTICE}\nTrack「{title}」（{id}）の作業セッション（ID {from}）が Claude の利用枠切れで止まり、次のアカウントでは続けられませんでした。\n理由: {reason}\n{next}"
                )
            }
            _ => format!(
                "{WORKER_NOTICE}\n始める順番を待っていた Track「{title}」（{id}）を始められず、順番待ちをやめました。\n理由: {reason}\n直せるなら直して、もう一度始めてください。{unsent}"
            ),
        };
        self.queue_dot_result(runtime, dot, vec![work.repo.clone()], text);
    }

    /// 待ちをやめると消える頼み。枠切れで止まった会話が終わっていて、そこへ渡せずに残っているもの。終わっていなければ、
    /// その会話に残るので `None`。
    fn unsent_lost(&self, state: &StoredState, waiting: &Waiting) -> Option<String> {
        let from = waiting.moved_from.as_ref()?;
        let live = |s: &AgentSession| &s.id == from && !is_ended(s.state);
        if state.sessions.iter().any(live) {
            return None;
        }
        self.limit_unsent_text(from, UNSENT_SHOWN)
    }

    /// 待ちをやめたので、これで消える頼み（[`Self::unsent_lost`]）があれば、頼んだ dot に返す。
    fn tell_unsent(&self, state: &StoredState, waiting: &Waiting, reason: &str) {
        if let Some(unsent) = self.unsent_lost(state, waiting) {
            self.push_unsent(state, waiting, reason, &unsent, PASS_AGAIN);
        }
    }

    /// `hint` は、返した頼みをどうすればよいか。
    fn push_unsent(
        &self,
        state: &StoredState,
        waiting: &Waiting,
        reason: &str,
        unsent: &str,
        hint: &str,
    ) {
        let (Some(dot), Some(work), Some(from)) =
            (&waiting.dot, waiting.work(), &waiting.moved_from)
        else {
            return;
        };
        let id = &waiting.track;
        let title = track_of(state, id).map_or_else(String::new, |t| quoted(&t.title));
        let text = format!(
            "{WORKER_NOTICE}\nTrack「{title}」（{id}）の順番待ちをやめました。\n理由: {reason}\n利用枠が切れて止まった会話（ID {from}）に渡せずに残っていた頼みは、どの会話にも渡っていません。{hint}。\n渡せなかった頼み:\n{unsent}"
        );
        self.push_dot_result(dot, vec![work.repo.clone()], text);
    }

    /// 始まったか、区画の待ちに移った（`done` に会話がない）ので待ちを消し、枠切れで止まった会話の続きなら、前の会話を
    /// 片付ける。待たずに始まったものも、記録に残す。`asked` は、bot の頼みか（止まった会話の続きだけなら `false`）。
    fn end_waiting(
        &self,
        runtime: &mut dyn AgentRuntime,
        track: &TrackId,
        work: &WorkRef,
        done: &Value,
        allowed: Option<AllowedBy>,
        asked: bool,
    ) -> Result<(), StoreError> {
        let to = done["session"].as_str().map(|id| SessionId(id.to_owned()));
        let now = self.clock.now();
        // 別の Issue の作業の待ちは、これで始まったのではないので残す（#1719・#1848）。
        let waited = {
            let mut queue = lock(&self.start_queue);
            if queue.waits_other(track, work) {
                if to.is_none() {
                    queue.set_over_auto(track, true);
                }
                None
            } else {
                queue.started(track, to.clone(), now)
            }
        };
        let unasked = waited.as_ref().and_then(|w| w.unasked.clone());
        let state = lock(&self.inner).store.state()?;
        if let Some(track) = track_of(&state, track) {
            let moved = waited.as_ref().is_some_and(|w| w.moved_from.is_some());
            let via = if moved { StartVia::Move } else { StartVia::Bot };
            match &to {
                Some(session) => {
                    // 始める番の来ていた自動の開始は、この頼みで済んだ。残すと、次の見回りで古い指示も届く。採用だけを
                    // 待っていたものも、利用者が許可したこの頼みで済む。止まった会話の続きは頼みではないので、自動の開始の
                    // 指示はそのあとに送る。別の Issue を始める自動の開始は、この頼みでは済まない。
                    let own = self.auto_work(&state, track);
                    let same = own.is_none_or(|own| &own == work);
                    if asked && same && track_order::turn_has_come(track, &state) {
                        let outcome = AutoStarted {
                            at: now,
                            session: Some(session.clone()),
                            error: None,
                        };
                        self.record_auto_start(&track.id, outcome)?;
                    }
                    self.note_started(track, via, session);
                    if let Some(unasked) = unasked {
                        self.note_unasked_started(
                            track,
                            unasked,
                            session,
                            deck_api::ActState::Started,
                        );
                    }
                }
                None => {
                    let wait = (track.id.clone(), track.project.clone(), StartWait::Lane);
                    self.note_waits(&state, vec![wait]);
                    // この頼みが、自動の開始の指示になった。
                    lock(&self.start_waits).set_asked(track, work, unasked, now);
                    // 採用していない作業でも、許可した指示のままなら、空いたら始める。
                    if allowed == Some(AllowedBy::User) {
                        self.mark_start(track, MarkedBy::UserApproved, Some(work));
                    }
                }
            }
        }
        let Some(waiting) = waited else {
            return Ok(());
        };
        let Some(from) = &waiting.moved_from else {
            return Ok(());
        };
        if let Some(track) = track_of(&state, track) {
            self.finish_limit_move(runtime, track, work, from, to);
        }
        Ok(())
    }

    /// 利用者が、`id` の順番待ちをやめると答えた。
    pub(super) fn withdraw_waiting(
        &self,
        runtime: &mut dyn AgentRuntime,
        state: &StoredState,
        id: &TrackId,
    ) {
        let Some(waiting) = lock(&self.start_queue).remove(id) else {
            return;
        };
        self.end_wait(state, id, StartDrop::Cancelled);
        if let Some(from) = &waiting.moved_from {
            self.give_up_limit_stop(runtime, from, true);
        }
        let reason = "利用者が待ちをやめた";
        self.tell_dropped(state, &waiting, reason);
        if let Some(unsent) = self.unsent_lost(state, &waiting) {
            let hint = "利用者がまた頼んだら、始めるときの指示に入れてください";
            self.push_unsent(state, &waiting, reason, &unsent, hint);
        }
    }

    /// 待ちをやめたことを、企画の動き（全体の流れ）に1行出す。全文はログにある。`inner` を持たずに呼ぶ。
    fn tell_dropped(&self, state: &StoredState, waiting: &Waiting, reason: &str) {
        let DotWrite::StartSession { work, .. } = &waiting.write else {
            return;
        };
        let title = track_of(state, &waiting.track).map_or(waiting.track.0.as_str(), |t| &t.title);
        self.note_dropped(&waiting.track, title, work, reason);
    }

    fn note_dropped(&self, track: &TrackId, title: &str, work: &WorkRef, reason: &str) {
        let reason = one_line(reason);
        let now = self.clock.now();
        let entry = DeckEvent::TimelineAppended(TimelineEntry {
            rev: Rev(0),
            at: now,
            kind: TimelineKind::MessageSummary,
            summary: format!("Track「{title}」の順番待ちをやめた：{reason}"),
            work: Some(work.clone()),
            session: None,
        });
        if let Err(error) = self.record(&mut lock(&self.inner), now, entry) {
            eprintln!("deck-service: {track} の順番待ちをやめたことを記録できない: {error}");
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
            over_auto: false,
            known: Vec::new(),
            folder_failed: None,
            moved_from: None,
            ended: None,
            asked_again: false,
            allowed: Some(AllowedBy::User),
            unasked: None,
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

        // 別の Issue の頼みは、前の頼みの続きではないので、待ち始めから数え直す（#1794）。
        let mut queue = again;
        let mut other = waiting("a", 20, "別の Issue");
        if let DotWrite::StartSession { work, .. } = &mut other.write {
            work.issue = IssueNumber(3);
        }
        queue.push(other);
        assert_eq!(queue.get(&TrackId("a".into())).unwrap().at, at(20));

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
        service.start_round(runtime.as_mut()).unwrap();
        assert!(lock(&service.start_queue).contains(&id));
        let refused = service
            .run_dot_write(runtime.as_mut(), &item.write, None, None)
            .unwrap_err();
        assert!(refused.message.contains("保護中"), "{refused:?}");
        assert!(lock(&service.start_queue).contains(&id));

        service.bot_test_clear_exclusions();
        service.start_round(runtime.as_mut()).unwrap();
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
        service.start_round(runtime.as_mut()).unwrap();
        let refused = service
            .run_dot_write(runtime.as_mut(), &item.write, None, None)
            .unwrap_err();
        assert!(refused.message.contains("止めている"), "{refused:?}");
        assert!(lock(&service.start_queue).contains(&id));

        lock(&service.track_attempts).test_stop(&id, false);
        service.start_round(runtime.as_mut()).unwrap();
        assert!(!lock(&service.start_queue).contains(&id), "解けたら見る");
    }

    /// 失敗が続いて止めている Track の待ちは、許しがなくなっても聞かない。再開したら聞く（#236）。
    #[test]
    fn a_stopped_track_is_not_asked_about_until_the_user_resumes_it() {
        let h = super::super::board_sync::tests::harness();
        let service = &h.service;
        let id = TrackId("t".into());
        let mut item = waiting("t", 0, "始める");
        item.allowed = None;
        let DotWrite::StartSession { work, .. } = &item.write else {
            unreachable!()
        };
        let mut own = track("t", None);
        own.links = vec![deck_api::TrackLink {
            item: deck_api::TrackItem::Issue(deck_api::GitHubItem::new(
                work.repo.clone(),
                work.issue,
            )),
            origin: deck_api::LinkOrigin::Auto,
        }];
        {
            let mut inner = lock(&service.inner);
            let imported = deck_api::WorkSummary {
                work: work.clone(),
                title: "W".into(),
                column: Column::Todo,
                priority: None,
                tags: vec![],
                pr: None,
                updated_at: None,
                outside_author: None,
                triage: None,
            };
            let manual = deck_api::DotApproval::for_new_project(ProjectId("p".into()));
            let events = [
                DeckEvent::WorkUpdated(imported),
                DeckEvent::TrackUpdated(own),
                DeckEvent::DotApprovalUpdated(manual),
            ];
            service
                .record_all(&mut inner, at(0), events.into())
                .unwrap();
        }
        lock(&service.start_queue).push(item);
        lock(&service.track_attempts).test_stop(&id, true);
        let asked = || {
            let mut runtime = lock(&service.runtime);
            service.start_round(runtime.as_mut()).unwrap();
            let open = lock(&service.inner).store.state().unwrap().open_attention;
            let asks = open
                .iter()
                .filter(|item| super::super::start_asks::is_start_wait_ask(&item.id));
            let reason = lock(&service.start_waits).wait(&id).map(|wait| wait.reason);
            (asks.count(), reason)
        };
        assert_eq!(asked(), (0, Some(StartWait::Failures)));
        lock(&service.track_attempts).test_stop(&id, false);
        assert_eq!(asked(), (1, Some(StartWait::Approval)));
        assert!(lock(&service.start_queue).contains(&id));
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
}
