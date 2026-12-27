//! 利用枠が切れて止まった会話を、枠が戻ったあとに、同じ会話のまま続ける（#1223）。
//!
//! 作業と bot のターンが利用枠切れで失敗したら（見つけるのは `limit_move.rs`）、会話ごとに残し、戻る時刻を
//! 過ぎてから、続きを頼む文を1回だけ送る。順番（`order`）の次のアカウントへ回した会話（#683）には送らない。
//!
//! - **いつ：** アカウントとモデルの枠の様子（[`LimitPhase`]）で決める。戻る時刻を過ぎて、戻ったかがまだ分から
//!   ない間は、アカウントごとに5分に1件。戻ったと分かれば、10秒に1件（止まって5分は待つ）。bot、Track の優先度、止まった順に頼む。
//! - **送らずに外す：** だれかが先に進めた・止めた・閉じた、止まったあとに作業が終わった（止まる前から終わっていた
//!   PR は、前の段のものかもしれないので見ない）、Track の採用が外れた、同じ Issue の新しい会話か頼みがある
//!   （同じ Track の別の Issue のものは、この作業の続きではないので見ない）。bot にも知らせない（知らせると、さらに
//!   始め直すため）。
//! - **送らずに待つ：** bot の停止・保護、失敗が続いて止めた Track（#1052）、自動の開始を待つ Track、前のプロセスが
//!   残っている、ほかの会話が同じ Track で動いている、起動の枠がない。版の切り替えの準備の間は、そもそも呼ばれない。
//!   待つ間に、続きの頼みを添えずに PR の知らせか写真の頼みを渡したときは、その返事が終わるのも待つ（#1793）。
//! - **自動では続けず、一覧に残す：** 止まってから24時間を過ぎた、続きが3回続けて枠切れで止まった、全体の設定が
//!   切、採用していない Track。
//!
//! 枠切れで止まったターンは、続けるつもりの間は bot に失敗と知らせない。続けないと決めたら、そのとき知らせ、あとから
//! 続けることはしない（知らせを受けた bot と、二重に続けないため）。
//!
//! 二重に送らないよう、送る前に「頼む」と書き、書けなければ送らない。書いてから送り終えるまでにサービスが
//! 落ちたら、届いたか分からないので、送り直さずに知らせる。
//!
//! 版の切り替えで止めた作業の続き（`update_pause.rs`、#1237）とは、次のように分ける。ターンの途中で止めたものは
//! あちらが頼む。枠切れで止まって待つ会話には、こちらだけが頼み、更新で失った裏の作業の知らせも、その文に添える。
//!
//! 記録は `<data_dir>/limit-stops.json`、全体の入・切は `<data_dir>/limit-resume.json` に置く。どちらも、知らない
//! 前の版に戻すと、続けないだけになる。

use std::borrow::Cow;
use std::collections::BTreeSet;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use deck_agent::{AgentError, AgentRuntime, StartedBy, is_limit_text};
use deck_api::*;
use deck_store::{QueueTarget, StoredState};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use super::attention_stale::may_continue;
use super::claude_account::limits::{LimitPhase, TRY_EVERY_SECS};
use super::dot_workers::{Milestone, ended_prs, finished_since, tracks_of};
use super::merge_queue::notices::PR_NOTICE;
use super::revive::previous_process_running;
use super::screen::ASK_FOR_PHOTOS;
use super::send_queue::session_busy;
use super::start_queue::{StartQueue, work_sessions};
use super::{Service, agent_error, is_ended, limit_move, lock, merge_queue, not_found};

/// 止まった会話の記録（`<data_dir>` の下）。
pub(crate) const LIMIT_STOPS_FILE: &str = "limit-stops.json";
/// 全体の入・切（`<data_dir>` の下）。
pub(crate) const LIMIT_RESUME_FILE: &str = "limit-resume.json";

/// 止まってからこの秒数（24時間）を過ぎたら、自動では続けない。
const RESUME_WITHIN_SECS: i64 = 24 * 3600;
/// 自動では続けない会話を、一覧に残す秒数（止まってから7日）。
const LISTED_SECS: i64 = 7 * 24 * 3600;
/// 戻ったと分かってから、続きを頼む間隔（秒）。
const SEND_EVERY_SECS: i64 = 10;
/// 続きがこれだけ続けて枠切れで止まったら、やめる。
const MAX_TRIES: u32 = 3;

/// 止まった作業に送る文。
pub(crate) const LIMIT_RESUME_TEXT: &str = "［Deck からの自動の知らせ］Claude の利用枠が切れて、前のターンが途中で\
止まっていました（利用者が止めたのではありません）。枠が戻る時刻を過ぎたので、同じ会話で続けます。途中までの作業\
（作業フォルダの変更、コミット、PR）を確かめてから、続きを進めてください。";
/// 止まった bot に送る文。
pub(crate) const LIMIT_RESUME_DOT_TEXT: &str = "［Deck からの自動の知らせ］Claude の利用枠が切れて、前のターンが途中で\
止まっていました。枠が戻る時刻を過ぎたので、deck_state で今の様子を見直してから、途中だったことの続きを進めてください。\
済んでいることは、やり直さないでください。";

/// 待つ間に渡る Deck の知らせに添える文（作業）。
const LIMIT_NOTE: &str = "（この会話は、Claude の利用枠が切れて、前のターンが途中で止まっていました。利用者が止めたのではありません。\
上の知らせのことだけで終わらせず、途中までの作業を確かめて、続きも進めてください。）";
/// 待つ間に写真の頼みが渡るときの文。頼みの中の「コードは直さないで」を、途中だった作業にも当てはめないようにする。
const LIMIT_PHOTO_NOTE: &str = "（この会話は、Claude の利用枠が切れて、前のターンが途中で止まっていました。利用者が止めたのでは\
ありません。写真のことだけで終わらせず、途中までの作業を確かめて、続きも進めてください。「コードは直さないで」は写真のための\
断りで、途中だった作業には当たりません。）";
/// 待つ間に渡る Deck の知らせに添える文（bot）。
const LIMIT_DOT_NOTE: &str = "（この会話は、Claude の利用枠が切れて、前のターンが途中で止まっていました。上の知らせを見たあと、\
deck_state で今の様子を見直して、途中だったことの続きも進めてください。済んでいることは、やり直さないでください。）";

/// 止まった会話に、途中だった作業の続きを頼む文か（ほかの知らせに添えたものも）。
pub(super) fn asks_to_go_on(text: &str) -> bool {
    [LIMIT_RESUME_TEXT, LIMIT_NOTE, LIMIT_PHOTO_NOTE]
        .iter()
        .any(|note| text.contains(note))
}

const WHY_EXPIRED: &str = "止まってから24時間を過ぎたので、自動では続けません";
const WHY_TOO_FAR: &str = "枠が戻るのが、止まってから24時間より先になるので、自動では続けません";
const WHY_OFF: &str = "枠が戻ったあとに自動で続ける設定が切なので、続けません";
const WHY_ENDED: &str = "会話が終わっているので、続けられません";
const WHY_STUCK: &str = "この会話のプロセスは、前の書き込みが届いたか分からないので、続きを送れません。閉じてから、\
                         send_to_session で頼んでください";
const WHY_CUT: &str = "続きを送りましたが、返事の前にサービスが止まりました。続いていないことがあります。read_session で会話を\
                       見て確かめてください";
const WHY_UNKNOWN: &str = "続きを送りましたが、届いたか分かりません。二重に届くのを避けるため、送り直していません。\
                           read_session で会話を見て、続いているかを確かめてください";

/// 続きを頼んだこと。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct Asked {
    at: Timestamp,
    /// 送り終えた。`false` のままサービスが落ちたら、届いたか分からない。
    #[serde(default)]
    sent: bool,
    /// 頼む前の、会話の最後の発言の番号。これより後に返事があれば、続きは進んだ（この記録を知らない前の版に戻した
    /// 間に進んだことも、これで分かる）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    seq: Option<u32>,
}

/// 続きの頼みを添えずに渡した Deck の知らせ（[`Service::begin_aside`]）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct Aside {
    text: String,
    at: Timestamp,
    /// 知らせに答えるターン。渡し終えるまでと、分からないときは `None`。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    turn: Option<TurnId>,
}

fn yes() -> bool {
    true
}

/// 枠切れで止まった会話1つ。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct Stop {
    session: SessionId,
    /// bot 自身の会話なら、その bot。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    dot: Option<CoordinatorId>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    tracks: Vec<TrackId>,
    /// 止まった時刻。続きが進まないまま、また止まったときは、初めの時刻のまま。
    since: Timestamp,
    /// いちばん新しく止まった時刻。記録になければ `since`。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    again: Option<Timestamp>,
    /// 続きが、戻る時刻の分かっている枠切れで続けて止まった回数。
    #[serde(default)]
    tries: u32,
    /// 止まったときの、会話の最後の発言の番号。これより後の発言があれば、だれかが進めている（この記録を知らない
    /// 前の版に戻した間に進んだことも、これで分かる）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    seq: Option<u32>,
    /// 止まったときに、もう終わっていた PR（[`ended_prs`]）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    ended: Option<BTreeSet<String>>,
    /// 自動では続けないと決めたわけ（[`LimitStopState`] の「続けない」もの）。決めたときに知らせるので、あとから
    /// 続けることはない。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    left: Option<LimitStopState>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    asked: Option<Asked>,
    /// 会話が今答えている、続きの頼みを添えずに渡した知らせ。その知らせと返事では、だれかが先に進めたとみなさない。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    aside: Option<Aside>,
    /// 前の実行が残した記録か。
    #[serde(skip)]
    reopened: bool,
}

impl Stop {
    /// `at` には、もう続けないか。
    fn too_late(&self, at: Timestamp) -> bool {
        self.since.secs_until(at) >= RESUME_WITHIN_SECS
    }

    /// 枠の様子が `phase` のとき、24時間のうちには続けられないと分かるか。戻る時刻が分からなければ、先のことは言わない。
    fn expires(&self, phase: LimitPhase, now: Timestamp) -> bool {
        let back = match phase {
            LimitPhase::Open { until, known: true } => self.too_late(until),
            _ => false,
        };
        back || self.too_late(now)
    }

    /// 続きの頼みを添えずに渡した知らせか、その返事か。
    fn answers_aside(&self, message: &ConversationMessage) -> bool {
        self.aside.as_ref().is_some_and(|aside| match message.role {
            MessageRole::User => message.text().contains(&aside.text),
            _ => true,
        })
    }

    /// 枠が戻ったら続けるつもりで、bot に知らせずに待っているか。知らせに答えている間は、ふつうに動いている会話とみなす。
    fn waits(&self) -> bool {
        let answering = self.aside.is_some() && !self.reopened;
        self.asked.is_none() && self.left.is_none() && !answering
    }
}

#[derive(Debug, Default, Serialize, Deserialize)]
struct StopsFile {
    version: u32,
    #[serde(default)]
    stops: Vec<Stop>,
}

#[derive(Debug, Serialize, Deserialize)]
struct SettingFile {
    #[serde(default = "yes")]
    enabled: bool,
}

/// 枠切れで止まった会話の記録と、全体の設定。ほかのロックを持ったまま取ってよい（中でほかのロックを取らない）。
#[derive(Debug)]
pub(crate) struct LimitResumes {
    path: PathBuf,
    setting: PathBuf,
    enabled: bool,
    stops: Vec<Stop>,
    /// 最後に続きを頼んだ時刻。
    last: Option<Timestamp>,
}

/// JSON のファイルを読む。なければ `None`。壊れていれば、次の保存で上書きしないよう、別の名前で残して `None`。
fn read<T: serde::de::DeserializeOwned>(path: &Path) -> Option<T> {
    let bytes = match fs::read(path) {
        Ok(bytes) => bytes,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return None,
        Err(error) => {
            eprintln!("deck-service: {} を読めない: {error}", path.display());
            return None;
        }
    };
    serde_json::from_slice(&bytes)
        .inspect_err(|error| {
            let kept = path.with_extension("json.broken");
            eprintln!(
                "deck-service: {} を読めないので {} に移す: {error}",
                path.display(),
                kept.display()
            );
            if let Err(error) = fs::rename(path, &kept) {
                eprintln!("deck-service: {} を移せない: {error}", path.display());
            }
        })
        .ok()
}

fn write(path: &Path, value: &impl Serialize) -> io::Result<()> {
    let text = serde_json::to_string_pretty(value).map_err(io::Error::other)?;
    super::claude_account::write_durable(path, &text).map_err(io::Error::other)
}

impl LimitResumes {
    pub(crate) fn open(path: PathBuf, setting: PathBuf) -> Self {
        let mut stops = read::<StopsFile>(&path).unwrap_or_default().stops;
        for stop in &mut stops {
            stop.reopened = true;
        }
        let enabled = read::<SettingFile>(&setting).is_none_or(|setting| setting.enabled);
        Self {
            path,
            setting,
            enabled,
            stops,
            last: None,
        }
    }

    /// `track` の作業が、枠が戻るのを待っていて、今の設定と列なら続けるか（次のアカウントへ回すものを除く）。
    fn holds(&self, queue: &StartQueue, state: &StoredState, track: &str) -> bool {
        self.stops.iter().any(|stop| {
            stop.tracks.iter().any(|t| t.0 == track)
                && self.will_resume(state, stop)
                && !queue.moving(&stop.session)
        })
    }

    /// 枠が戻るのを待っていて、今の設定と列なら続けるか。待つ間に設定を切にしたか、採用を外したものは、記録が残っていても
    /// `false`（#1660）。
    fn will_resume(&self, state: &StoredState, stop: &Stop) -> bool {
        self.enabled && stop.waits() && (stop.dot.is_some() || still_adopted(state, &stop.session))
    }

    fn get(&self, session: &SessionId) -> Option<&Stop> {
        self.stops.iter().find(|stop| &stop.session == session)
    }

    fn save(&self) -> bool {
        let file = StopsFile {
            version: 1,
            stops: self.stops.clone(),
        };
        write(&self.path, &file)
            .inspect_err(|error| {
                eprintln!(
                    "deck-service: {} を保存できない: {error}",
                    self.path.display()
                );
            })
            .is_ok()
    }

    fn put(&mut self, stop: Stop) {
        self.stops.retain(|old| old.session != stop.session);
        self.stops.push(stop);
        self.save();
    }

    fn take(&mut self, session: &SessionId) -> Option<Stop> {
        let at = self.stops.iter().position(|s| &s.session == session)?;
        let stop = self.stops.remove(at);
        self.save();
        Some(stop)
    }

    /// 書き換えて残す。残せなければ `false`。
    fn change(&mut self, session: &SessionId, change: impl FnOnce(&mut Stop)) -> bool {
        let Some(stop) = self.stops.iter_mut().find(|s| &s.session == session) else {
            return false;
        };
        change(stop);
        self.save()
    }
}

/// 枠が戻るのを待って自動で続ける Track のカードに、そのことを出す。`queue` は `resumes` より先に取る。
pub(super) fn fill_cards(
    queue: &StartQueue,
    resumes: &LimitResumes,
    state: &StoredState,
    cards: &mut [TrackCard],
) {
    for card in cards {
        if !resumes.holds(queue, state, &card.track.id.0) {
            continue;
        }
        let order = card.display.order.get_or_insert_with(|| CardOrder {
            after: Vec::new(),
            next: Vec::new(),
            badge: None,
        });
        order.badge = Some(CardBadge {
            label: "Claude の利用枠の戻り待ち（戻ったら同じ会話で続ける）".into(),
            tone: CardTone::Idle,
        });
    }
}

/// 会話の作業を止めない Deck の知らせか（PR の知らせと写真の頼み）。止まるよう頼む知らせや、bot の発言は `false`。
fn leaves_the_work_going(text: &str) -> bool {
    text.starts_with(PR_NOTICE) || text == ASK_FOR_PHOTOS
}

/// 止まった会話を、この回にどうするか。
enum Verdict {
    /// もう続けなくてよい。知らせずに外す。
    Drop,
    /// 残して、次の回に見る。
    Wait,
    /// 自動では続けない。bot に知らせて、一覧には残す。
    Tell(LimitStopState, &'static str),
    /// 続けられない。bot に知らせて外す。
    Abandon(&'static str),
    /// 続きを頼む。`account` は枠切れの記録での名前。
    Send { account: String },
}

/// `session` の Track のうち、終わっていないもの。Track があって全部終わっていれば `None`。
fn open_tracks<'a>(state: &'a StoredState, session: &SessionId) -> Option<Vec<&'a Track>> {
    let ids = tracks_of(state, session);
    let open: Vec<&Track> = state
        .tracks
        .iter()
        .filter(|t| ids.contains(&t.id) && t.archived_at.is_none() && t.column != Column::Done)
        .collect();
    (ids.is_empty() || !open.is_empty()).then_some(open)
}

/// 利用者が採用した作業か。Track のない作業は、採用したか分からないので `false`。
fn adopted(tracks: &[&Track]) -> bool {
    !tracks.is_empty() && tracks.iter().all(|t| merge_queue::adopted_column(t.column))
}

/// [`adopted`]。次のアカウントで続けるか（`limit_move.rs`）も、同じ見方で決める（#1709）。
pub(super) fn still_adopted(state: &StoredState, session: &SessionId) -> bool {
    open_tracks(state, session).is_some_and(|tracks| adopted(&tracks))
}

/// 会話が進んだとみなす発言か。裏のサブエージェントの発言と、CLI が返事として出す枠切れの文は数えない。
fn moves_on(message: &ConversationMessage) -> bool {
    message.parent_tool_use_id.is_none()
        && !(message.role == MessageRole::Assistant && is_limit_text(&message.text()))
}

impl Service {
    /// ターンが終わった。`stopped` は、利用枠切れで失敗したか。`note_limit_stops` が、次のアカウントへ回すかを決めた
    /// あとに呼ぶ。
    pub(super) fn note_limit_turn(&self, turn: &TurnFinished, stopped: bool) {
        let id = &turn.session;
        // 利用者か bot が止めたターンは、枠切れの知らせがあっても続けない。
        let interrupted = turn.stop_reason.as_deref() == Some("interrupted");
        let aside = lock(&self.limit_resumes)
            .get(id)
            .and_then(|stop| stop.aside.clone());
        if let Some(aside) = aside
            && !stopped
        {
            let own = aside.turn.is_none() || aside.turn == turn.turn_id;
            // 版の切り替えの一時停止で止めたなら、更新のあとも、枠が戻るのを待つ。
            let paused = interrupted && lock(&self.dot_workers).asks(id);
            if paused || (own && !interrupted && !turn.is_error) {
                self.end_aside(id);
                return;
            }
            // 裏の作業のあとに CLI が自分で始めたターン。
            if !own && !interrupted && !turn.is_error {
                return;
            }
        }
        if !stopped || interrupted {
            self.drop_limit_stop(id);
            return;
        }
        // 版の切り替えで止めた作業は、あちらが続きを頼む。続けないと決めたあとに、CLI が自分で始めたターンがまた枠切れに
        // なっても、待つものに戻さない（#1698）。
        if lock(&self.dot_workers).asks(id) || self.is_declined(id) {
            return;
        }
        match self.limit_stop_of(id) {
            Ok(Some(stop)) => {
                lock(&self.limit_resumes).put(stop);
                self.show_again(id);
            }
            Ok(None) => {
                self.drop_limit_stop(id);
            }
            Err(error) => eprintln!(
                "deck-service: 利用枠が切れて止まった {id} を残せない: {}",
                error.message
            ),
        }
    }

    /// 枠切れで止まった会話の記録を作る。続ける相手でなければ `None`。
    fn limit_stop_of(&self, id: &SessionId) -> Result<Option<Stop>, ApiError> {
        let state = lock(&self.inner).store.state()?;
        let Some(session) = state.sessions.iter().find(|s| &s.id == id) else {
            return Ok(None);
        };
        if !matches!(session.ownership, Ownership::Owned(_)) {
            return Ok(None);
        }
        let dot = match session.role {
            Some(SessionRole::Work) => None,
            Some(SessionRole::Coordinator) => match self.dot_with(id) {
                Some(dot) => Some(dot),
                None => return Ok(None),
            },
            _ => return Ok(None),
        };
        let Some(tracks) = open_tracks(&state, id) else {
            return Ok(None);
        };
        let now = self.clock.now();
        let (_, phase) = self.limit_phase(session)?;
        let known = matches!(phase, LimitPhase::Open { known: true, .. });
        // 発言がまだなければ0（記録に番号のない `None` と分ける）。
        let seq = Some(self.last_seq(id)?.unwrap_or(0));
        // 続きを頼んだあとに、ほかの発言が来ていれば、その発言が止まったものとして数え直す（#1660）。
        let anew = self.said_after_asking(id)?;
        let resumes = lock(&self.limit_resumes);
        // 記録が残っていれば、だれも進めないまま、また止まった。頼んだ続きか、裏の作業のあとに CLI が始めたターン。
        let again = resumes.get(id).filter(|_| !anew);
        let mut stop = Stop {
            session: id.clone(),
            tracks: tracks.iter().map(|t| t.id.clone()).collect(),
            since: again.map_or(now, |stop| stop.since),
            again: again.map(|_| now),
            tries: again.map_or(0, |stop| {
                stop.tries + u32::from(known && stop.asked.is_some())
            }),
            seq,
            ended: again.map_or_else(|| Some(ended_prs(&state, id)), |stop| stop.ended.clone()),
            left: None,
            asked: None,
            aside: None,
            reopened: false,
            dot,
        };
        // 続けないと分かっているものは、今までどおり失敗として知らせる。
        stop.left = if let Some(left) = again.and_then(|stop| stop.left) {
            // もう知らせて、bot に任せた。
            Some(left)
        } else if stop.tries >= MAX_TRIES {
            Some(LimitStopState::GaveUp)
        } else if stop.expires(phase, now) {
            Some(LimitStopState::Expired)
        } else if !resumes.enabled {
            Some(LimitStopState::Off)
        } else if stop.dot.is_none() && !adopted(&tracks) {
            Some(LimitStopState::NotAdopted)
        } else {
            None
        };
        Ok(Some(stop))
    }

    /// 会話の最後の発言の番号。
    pub(super) fn last_seq(&self, id: &SessionId) -> Result<Option<u32>, ApiError> {
        let latest = lock(&self.inner)
            .store
            .latest_messages(std::slice::from_ref(id))?;
        Ok(latest.into_values().next().map(|(seq, _)| seq))
    }

    /// 会話の `seq` 番よりあとに、だれかが進めた発言があるか。
    pub(super) fn moved_on_after(&self, id: &SessionId, seq: u32) -> Result<bool, ApiError> {
        self.said_after(id, seq, moves_on)
    }

    /// 会話の `seq` 番よりあとに、`wanted` の発言があるか。
    fn said_after(
        &self,
        id: &SessionId,
        seq: u32,
        wanted: impl Fn(&ConversationMessage) -> bool,
    ) -> Result<bool, ApiError> {
        let mut after = seq;
        loop {
            let query = MessagePageQuery {
                before: None,
                after: Some(after),
                limit: 200,
                detail: Detail::Summary,
            };
            let page = lock(&self.inner).store.messages(id, &query)?;
            if page.messages.iter().any(&wanted) {
                return Ok(true);
            }
            match page.messages.last() {
                Some(last) if page.has_more => after = last.seq,
                _ => return Ok(false),
            }
        }
    }

    /// 続きを頼んで返事を待つ会話に、続きの文のほかの発言が来たか。
    fn said_after_asking(&self, id: &SessionId) -> Result<bool, ApiError> {
        let asked = lock(&self.limit_resumes)
            .get(id)
            .and_then(|stop| stop.asked.as_ref()?.seq);
        let Some(seq) = asked else {
            return Ok(false);
        };
        self.said_after(id, seq, |message| {
            let text = message.text();
            message.role == MessageRole::User
                && moves_on(message)
                && !text.contains(LIMIT_RESUME_TEXT)
                && !text.contains(LIMIT_RESUME_DOT_TEXT)
        })
    }

    /// `session` で動いている bot。
    fn dot_with(&self, session: &SessionId) -> Option<CoordinatorId> {
        let dots = lock(&self.dots);
        let mut found = dots
            .iter()
            .filter(|(_, dot)| dot.session().as_ref() == Some(session));
        found.next().map(|(id, _)| id.clone())
    }

    /// 止まった会話に、発言か返事が増えた。頼む前なら、だれかが先に進めている（続きの頼みを添えずに渡した Deck の知らせと、
    /// その返事は除く）。頼んだあとの返事なら、続きが進み出した。
    pub(super) fn note_limit_message(&self, message: &ConversationMessage) {
        if !moves_on(message) {
            return;
        }
        let asked = match lock(&self.limit_resumes).get(&message.session) {
            None => return,
            Some(stop) if stop.answers_aside(message) => return,
            Some(stop) => stop.asked.is_some(),
        };
        if !asked || message.role == MessageRole::Assistant {
            self.drop_limit_stop(&message.session);
        }
    }

    /// 枠が戻るのを待つ会話に、続きの頼みを添えずに Deck の知らせ `text` を渡す。添えないわけが、続きを別の会話が先に進めて
    /// いるなど、今は頼まないだけ（[`Self::limited_elsewhere`]）なら、知らせのあとも待たせる（#1793）。待たせるなら
    /// `true`。渡した結果は [`Self::note_aside_sent`] に伝える。
    pub(super) fn begin_aside(&self, session: &SessionId, text: &str) -> bool {
        if !leaves_the_work_going(text) {
            return false;
        }
        // 前の知らせに答えている途中でサービスが入れ直ったか、返事の終わりを取り逃した。この知らせにも、続きの頼みは
        // 添わっていない。
        let again = self.end_aside(session);
        if !self.limit_waits(session) || !lock(&self.limit_resumes).enabled {
            return false;
        }
        let Ok(state) = lock(&self.inner).store.state() else {
            return false;
        };
        let later = open_tracks(&state, session).is_some_and(|tracks| {
            adopted(&tracks) && (again || self.limited_elsewhere(&state, &tracks, session))
        });
        let aside = Aside {
            text: text.trim().to_string(),
            at: self.clock.now(),
            turn: None,
        };
        later
            && lock(&self.limit_resumes).change(session, |stop| {
                stop.aside = Some(aside);
                stop.reopened = false;
            })
    }

    /// [`Self::begin_aside`] の知らせを渡した結果。渡せなければ、印を外す。
    pub(super) fn note_aside_sent(
        &self,
        session: &SessionId,
        sent: &Result<SendOutcome, AgentError>,
    ) {
        lock(&self.limit_resumes).change(session, |stop| match sent {
            Ok(outcome) => {
                if let Some(aside) = &mut stop.aside {
                    aside.turn = outcome.turn_id.clone();
                }
            }
            Err(_) => stop.aside = None,
        });
    }

    /// 続きの頼みを添えずに渡した知らせへの返事が終わった。枠が戻るのを待つほうへ戻す。知らせに答えていたのでなければ
    /// `false`。待つ間にほかの発言が来ていれば（前の版に戻していた間など）、だれかが先に進めたので外す。
    fn end_aside(&self, id: &SessionId) -> bool {
        let Some(stop) = lock(&self.limit_resumes).get(id).cloned() else {
            return false;
        };
        let Some(aside) = &stop.aside else {
            return false;
        };
        let others = |m: &ConversationMessage| {
            m.role == MessageRole::User && moves_on(m) && !m.text().contains(&aside.text)
        };
        let read = self
            .said_after(id, stop.seq.unwrap_or(0), others)
            .and_then(|moved| Ok((moved, self.last_seq(id)?.unwrap_or(0))));
        match read {
            Ok((false, seq)) => {
                lock(&self.limit_resumes).change(id, |stop| {
                    stop.seq = Some(seq);
                    stop.aside = None;
                });
                self.show_again(id);
            }
            Ok((true, _)) => {
                self.drop_limit_stop(id);
            }
            Err(error) => {
                eprintln!("deck-service: {id} の発言を読めない: {}", error.message);
                self.drop_limit_stop(id);
            }
        }
        true
    }

    /// 止まった会話の記録を、知らせずに外す。あれば `true`。
    pub(super) fn drop_limit_stop(&self, session: &SessionId) -> bool {
        let dropped = lock(&self.limit_resumes).take(session).is_some();
        if dropped {
            self.show_again(session);
        }
        dropped
    }

    /// 続けないと決めた会話の記録を外す。更新のあとの続き（`update_pause.rs`）も頼まない（#1698）。あれば `true`。
    /// `known` は、利用者が自分でやめたか、続けないことを bot に知らせるか。
    pub(super) fn give_up_limit_stop(
        &self,
        runtime: &dyn AgentRuntime,
        session: &SessionId,
        known: bool,
    ) -> bool {
        let dropped = self.drop_limit_stop(session);
        if dropped {
            self.decline_continuation(runtime, session, known);
        }
        dropped
    }

    /// 枠切れで止まったままで、続きをまだ頼んでいない会話か（続けないと決めたもの、次のアカウントへ回すものも）。
    pub(super) fn limit_decides(&self, session: &SessionId) -> bool {
        lock(&self.start_queue).moving(session)
            || lock(&self.limit_resumes)
                .get(session)
                .is_some_and(|stop| stop.asked.is_none())
    }

    /// 枠が戻るのを待つ会話に Deck の知らせ `text` を渡すとき、途中だった作業の続きも頼む文を添える。知らせが先に渡ると、
    /// だれかが先に進めたとみなして、続きを頼まないため（#1706）。作業には、PR の知らせと写真の頼みにだけ添える（止まるよう
    /// 頼む知らせもあるため）。続きを頼まない会話にも添えない。`dot` は、bot 自身の会話か。
    pub(crate) fn with_limit_note<'a>(
        &self,
        session: &SessionId,
        dot: bool,
        text: &'a str,
    ) -> Cow<'a, str> {
        let note = match text {
            _ if dot => LIMIT_DOT_NOTE,
            ASK_FOR_PHOTOS => LIMIT_PHOTO_NOTE,
            _ if text.starts_with(PR_NOTICE) => LIMIT_NOTE,
            _ => return Cow::Borrowed(text),
        };
        let goes_on = self.limit_waits(session)
            && lock(&self.limit_resumes).enabled
            && (dot || self.limited_work_wanted(session));
        match goes_on {
            true => Cow::Owned(format!("{text}\n\n{note}")),
            false => Cow::Borrowed(text),
        }
    }

    /// 枠切れで止まった作業の会話に、続きを頼む気があるか（採用した Track で、続きを別の形で頼まないもの）。`inner` を
    /// 持たずに呼ぶ。
    fn limited_work_wanted(&self, session: &SessionId) -> bool {
        let Ok(state) = lock(&self.inner).store.state() else {
            return false;
        };
        open_tracks(&state, session).is_some_and(|tracks| {
            adopted(&tracks) && !self.limited_elsewhere(&state, &tracks, session)
        })
    }

    /// 続きを、この会話には頼まないか：順が来れば自動の開始が送るか、同じ Track のほかの会話が動いているか、失敗が続いて
    /// 止めている。
    fn limited_elsewhere(&self, state: &StoredState, tracks: &[&Track], id: &SessionId) -> bool {
        // 順が来れば、自動の開始がこの会話へ送る（`track_order.rs`）。
        let auto = |t: &&Track| t.auto_start.as_ref().is_some_and(|a| a.started.is_none());
        let elsewhere = |t: &&Track| limit_move::busy_elsewhere(state, t, id);
        tracks.iter().any(auto) || tracks.iter().any(elsewhere) || self.session_stopped(id)
    }

    /// 枠が戻ったので続きを頼み、返事を待っている会話か。
    pub(super) fn limit_asked(&self, session: &SessionId) -> bool {
        let resumes = lock(&self.limit_resumes);
        resumes
            .get(session)
            .is_some_and(|stop| stop.asked.is_some())
    }

    /// 自動では続けないと決めて、もう知らせた会話か。
    pub(super) fn limit_left(&self, session: &SessionId) -> bool {
        let resumes = lock(&self.limit_resumes);
        resumes.get(session).is_some_and(|stop| stop.left.is_some())
    }

    /// 枠切れで止まり、枠が戻ったら同じ会話で続けるのを待っているか。bot には失敗と知らせない。
    pub(super) fn limit_waits(&self, session: &SessionId) -> bool {
        let moving = lock(&self.start_queue).moving(session);
        !moving && self.limit_goes_on(session)
    }

    /// 止まったまま記録が残っている会話の、止まったときに終わっていた PR。
    pub(super) fn limit_ended(&self, session: &SessionId) -> Option<BTreeSet<String>> {
        let resumes = lock(&self.limit_resumes);
        resumes.get(session).and_then(|stop| stop.ended.clone())
    }

    /// 次のアカウントへ回さなければ、枠が戻ったら同じ会話で続けるか。
    pub(super) fn limit_goes_on(&self, session: &SessionId) -> bool {
        lock(&self.limit_resumes)
            .get(session)
            .is_some_and(Stop::waits)
    }

    /// [`Self::limit_waits`] のうち、今の設定と列なら続けるもの。画面と bot に「続ける」と言うときに見る。設定を切にしても
    /// 枠が戻るまでは記録を残すので、続きを別の形で頼まないための判断には [`Self::limit_waits`] を使う。
    pub(super) fn limit_will_resume(&self, state: &StoredState, session: &SessionId) -> bool {
        let moving = lock(&self.start_queue).moving(session);
        let resumes = lock(&self.limit_resumes);
        !moving && (resumes.get(session)).is_some_and(|stop| resumes.will_resume(state, stop))
    }

    /// `deck_state` の Track のうち、枠が戻るのを待って続けるものに `waiting_for_usage_limit` を添える。
    pub(super) fn mark_limited_tracks(
        &self,
        queue: &StartQueue,
        state: &StoredState,
        tracks: &mut [Value],
    ) {
        let resumes = lock(&self.limit_resumes);
        for track in tracks {
            let holds = track["id"]
                .as_str()
                .is_some_and(|id| resumes.holds(queue, state, id));
            if holds {
                track["waiting_for_usage_limit"] = json!(true);
            }
        }
    }

    /// 枠が戻った会話に、続きを頼む。`runtime` のロックを持ったまま、`deliver_queued` から呼ぶ（版の切り替えの準備の
    /// 間は呼ばれない）。1回に1件だけ頼む。
    pub(super) fn resume_limited(&self, runtime: &mut dyn AgentRuntime) {
        if self.stopping.load(std::sync::atomic::Ordering::SeqCst) {
            return;
        }
        let mut stops = lock(&self.limit_resumes).stops.clone();
        if stops.is_empty() {
            return;
        }
        let mut state = match lock(&self.inner).store.state() {
            Ok(state) => state,
            Err(error) => {
                eprintln!("deck-service: 枠切れで止まった作業の状態を読めない: {error}");
                return;
            }
        };
        stops.sort_by_key(|stop| {
            let mine = |t: &&Track| stop.tracks.contains(&t.id);
            let priority = state.tracks.iter().filter(mine).filter_map(|t| t.priority);
            let priority = priority.min();
            (stop.dot.is_none(), priority.is_none(), priority, stop.since)
        });
        let mut sent = false;
        for stop in stops {
            // 前の1件を扱う間に、だれかが進めた。
            if lock(&self.limit_resumes).get(&stop.session) != Some(&stop) {
                continue;
            }
            let id = &stop.session;
            match self.limit_verdict(runtime, &state, &stop) {
                Ok(Verdict::Wait) => {}
                // 頼んだあとなら、続きは版の切り替えの側が持っていることがある。
                Ok(Verdict::Drop) if stop.asked.is_some() => {
                    self.drop_limit_stop(id);
                }
                Ok(Verdict::Drop) => {
                    // まだ知らせていなければ、bot は続くと聞いたままなので、更新で閉じたら知らせる。
                    self.give_up_limit_stop(runtime, id, stop.left.is_some());
                }
                Ok(Verdict::Tell(left, why)) => {
                    self.tell_limit_left(runtime, &stop, why, Some(left));
                }
                Ok(Verdict::Abandon(why)) => self.tell_limit_left(runtime, &stop, why, None),
                Ok(Verdict::Send { account }) if !sent => {
                    sent = self.send_limited(runtime, &stop, &account);
                    // 頼むと、ほかの会話の様子も変わることがある。
                    match lock(&self.inner).store.state() {
                        Ok(now) => state = now,
                        Err(_) => return,
                    }
                }
                Ok(Verdict::Send { .. }) => {}
                Err(error) => eprintln!(
                    "deck-service: 枠切れで止まった {id} を続けられるか分からない: {}",
                    error.message
                ),
            }
        }
    }

    fn limit_verdict(
        &self,
        runtime: &mut dyn AgentRuntime,
        state: &StoredState,
        stop: &Stop,
    ) -> Result<Verdict, ApiError> {
        let id = &stop.session;
        let now = self.clock.now();
        // 頼んだあとの返事が、前の実行（記録を知らない前の版も）のうちに残っていれば、もう進んでいる。
        if stop.reopened
            && let Some(seq) = stop.asked.as_ref().and_then(|asked| asked.seq)
        {
            let answer = |m: &ConversationMessage| m.role == MessageRole::Assistant && moves_on(m);
            if self.said_after(id, seq, answer)? {
                return Ok(Verdict::Drop);
            }
        }
        match &stop.asked {
            Some(asked) if !asked.sent => return Ok(Verdict::Abandon(WHY_UNKNOWN)),
            Some(_) if stop.reopened => {
                // ふつうに止めたなら、版の切り替えの側が、ターンの途中だったことを残している（`update_pause.rs`）。
                // bot の会話は、サービスが再開する。
                let workers = lock(&self.dot_workers);
                let kept = workers.is_recorded(id) || workers.paused(id).is_some();
                return Ok(match kept || stop.dot.is_some() {
                    true => Verdict::Drop,
                    false => Verdict::Abandon(WHY_CUT),
                });
            }
            Some(_) => {
                // 返事か、ターンの終わりを待つ。プロセスごと終わったら、もう来ない。
                let live = |s: &AgentSession| &s.id == id && !is_ended(s.state);
                return Ok(match state.sessions.iter().any(live) {
                    true => Verdict::Wait,
                    false => Verdict::Drop,
                });
            }
            None => {}
        }
        // 知らせに答えている途中で、サービスが止まった。
        if stop.reopened && self.end_aside(id) {
            return Ok(Verdict::Wait);
        }
        let Some(tracks) = open_tracks(state, id) else {
            return Ok(Verdict::Drop);
        };
        {
            let queue = lock(&self.start_queue);
            if queue.moving(id) {
                return Ok(Verdict::Wait);
            }
            // 次のアカウントの会話に回したか、dot が始め直しを頼んで待っている。
            if queue.moved(id) || tracks.iter().any(|t| queue.restarts(state, &t.id, id)) {
                return Ok(Verdict::Drop);
            }
        }
        // 止まったあとに、同じ作業の別の会話が始まった。
        let newer = |t: &&Track| {
            work_sessions(state, t).into_iter().any(|other| {
                &other.id != id
                    // 渡すものを受け取っていないので、続きではない（#2171）。動いている間は、`limited_elsewhere` で待つ。
                    && other.provider != Provider::Codex
                    && other.started_at.is_some_and(|at| at >= stop.since)
                    && (!is_ended(other.state) || other.state == SessionState::Done)
                    && may_continue(state, id, &other.id)
            })
        };
        if stop.dot.is_none()
            && (finished_since(state, id, stop.ended.as_ref()) || tracks.iter().any(newer))
        {
            return Ok(Verdict::Drop);
        }
        let found = state.sessions.iter().find(|s| &s.id == id);
        let Some(session) = found.filter(|s| !is_ended(s.state)) else {
            return Ok(Verdict::Abandon(WHY_ENDED));
        };
        if stop.left.is_some() {
            return Ok(match stop.since.secs_until(now) >= LISTED_SECS {
                true => Verdict::Drop,
                false => Verdict::Wait,
            });
        }
        let (account, phase) = self.limit_phase(session)?;
        if stop.expires(phase, now) {
            let why = match stop.too_late(now) {
                true => WHY_EXPIRED,
                false => WHY_TOO_FAR,
            };
            return Ok(Verdict::Tell(LimitStopState::Expired, why));
        }
        if matches!(phase, LimitPhase::Open { .. }) {
            return Ok(Verdict::Wait);
        }
        if !lock(&self.limit_resumes).enabled {
            return Ok(Verdict::Tell(LimitStopState::Off, WHY_OFF));
        }
        // 採用を外したなら、続けない意思とみなす。
        if stop.dot.is_none() && !adopted(&tracks) {
            return Ok(Verdict::Drop);
        }
        // 枠の記録が失われても、すぐに送っては断られるのを繰り返さない。
        let stopped = stop.again.unwrap_or(stop.since);
        let last = lock(&self.limit_resumes).last;
        let soon = |at: Option<Timestamp>, secs| at.is_some_and(|at| at.secs_until(now) < secs);
        let paced = match phase {
            LimitPhase::HalfOpen { let_at } => soon(let_at, TRY_EVERY_SECS),
            _ => false,
        };
        if paced
            || soon(Some(stopped), TRY_EVERY_SECS)
            || soon(last, SEND_EVERY_SECS)
            || !self.bot_running()
        {
            return Ok(Verdict::Wait);
        }
        let ready = match &stop.dot {
            Some(dot) => match lock(&self.dots).get(dot) {
                Some(entry) if entry.session().as_ref() == Some(id) => entry.ready_for_queue(),
                // 別の会話に引き継いだ。
                _ => return Ok(Verdict::Drop),
            },
            None => {
                if runtime.write_unknown(id) {
                    return Ok(Verdict::Abandon(WHY_STUCK));
                }
                self.limited_work_ready(runtime, state, session, &tracks)?
            }
        };
        Ok(match ready {
            true => Verdict::Send { account },
            false => Verdict::Wait,
        })
    }

    /// 止まった作業の会話に、いま続きを頼めるか。
    fn limited_work_ready(
        &self,
        runtime: &mut dyn AgentRuntime,
        state: &StoredState,
        session: &AgentSession,
        tracks: &[&Track],
    ) -> Result<bool, ApiError> {
        let id = &session.id;
        if self.limited_elsewhere(state, tracks, id) {
            return Ok(false);
        }
        // 版の切り替えの続きを、もう頼んであるか、止まったことを見る回がまだ来ていない。
        {
            let workers = lock(&self.dot_workers);
            let asked = workers.paused(id).is_some_and(|p| p.asked.is_some());
            if asked || (workers.is_recorded(id) && !workers.asks(id)) {
                return Ok(false);
            }
        }
        // ためた発言があれば、そちらが先に渡り、続きの代わりになる。
        if self.has_deliverable(&QueueTarget::Session(id.clone()))?
            || !self.bot.gate.allows(&self.bot_target_of(id, &[])?)
            || self.ensure_not_restoring(id).is_err()
        {
            return Ok(false);
        }
        let live = runtime.live_sessions().contains(id) || runtime.parked_sessions().contains(id);
        if !live && !self.is_remote(id) && previous_process_running(session) {
            return Ok(false);
        }
        // 前の Codex が残っているかもしれないフォルダでは起こせない（#90）。場所を頼むと、ほかの会話の裏の作業を無駄に
        // 止める。
        if self.waits_for_folder(runtime, session) {
            return Ok(false);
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
            return Ok(false);
        }
        let answering = lock(&self.limit_resumes)
            .get(id)
            .and_then(|stop| stop.aside.as_ref().map(|aside| aside.at));
        if let Some(at) = answering {
            // 渡した直後は、まだ待機中に見えることがある。返事の終わりを取り逃していたら、ここで待つほうへ戻す。
            let missed = at.secs_until(self.clock.now()) >= TRY_EVERY_SECS;
            if missed && !session_busy(session.state) {
                self.end_aside(id);
            }
            return Ok(false);
        }
        if !runtime.can_run_now(id) {
            self.want_room();
            return Ok(false);
        }
        Ok(true)
    }

    /// 続きを頼む。送ったら（届いたか分からないときも）`true`。
    fn send_limited(&self, runtime: &mut dyn AgentRuntime, stop: &Stop, account: &str) -> bool {
        let id = &stop.session;
        // 見てから今までに、だれかが進めたか止めたことを、先に知る。
        self.pump_locked(runtime);
        if lock(&self.limit_resumes).get(id) != Some(stop) {
            return false;
        }
        match stop
            .seq
            .map_or(Ok(false), |seq| self.moved_on_after(id, seq))
        {
            Ok(false) => {}
            Ok(true) => {
                self.drop_limit_stop(id);
                return false;
            }
            Err(error) => {
                eprintln!("deck-service: {id} の発言を読めない: {}", error.message);
                return false;
            }
        }
        let Ok(session) = self.owned_session(id) else {
            return false;
        };
        let sent = match &stop.dot {
            Some(dot) => {
                if !self.mark_limit_asked(id) {
                    return false;
                }
                // 渡せなければ、ほかの知らせと同じ列に残り、あとで1回だけ渡る。外した企画の bot でも、
                // 外したときに待っていた分は取り消してあり、残るのは話している途中の返事なので、続ける（#419）。
                self.queue_dot_answer(runtime, dot, Vec::new(), LIMIT_RESUME_DOT_TEXT.into());
                Ok(())
            }
            None => match self.send_limited_work(runtime, stop) {
                Some(sent) => sent,
                None => return false,
            },
        };
        match sent {
            Ok(()) => {
                let now = self.clock.now();
                self.note_let_through(account, &session);
                let mut resumes = lock(&self.limit_resumes);
                resumes.last = Some(now);
                resumes.change(id, |stop| {
                    if let Some(asked) = &mut stop.asked {
                        asked.sent = true;
                    }
                });
                eprintln!(
                    "deck-service: 枠が戻る時刻を過ぎたので、止まっていた {id} に続きを頼んだ"
                );
            }
            Err(AgentError::DeliveryUnknown) => {
                self.tell_limit_left(runtime, stop, WHY_UNKNOWN, None);
            }
            // 送る前に bot が止まったなら、次の回に見直す。起こした直後に終わったなら、取り出すターンの終わりが失敗として
            // 記録を外し、bot へのふつうの失敗の知らせになる。
            Err(
                AgentError::Fenced(_)
                | AgentError::BotWorkUnrecorded(_)
                | AgentError::Exited { .. }
                | AgentError::NotOwned(_),
            ) => {
                // 送りかけた発言の出来事を、だれかが進めたと取り違えないよう、印を戻す前に取り出す。
                self.pump_locked(runtime);
                self.unmark_limit_asked(id);
                return false;
            }
            Err(error) => {
                let why = agent_error(error).message;
                self.tell_limit_left(runtime, stop, &format!("続きを送れません（{why}）"), None);
            }
        }
        self.pump_locked(runtime);
        true
    }

    /// 作業の会話を（要れば起こし直して）続きを送る。今は送れなければ `None`。
    fn send_limited_work(
        &self,
        runtime: &mut dyn AgentRuntime,
        stop: &Stop,
    ) -> Option<Result<(), AgentError>> {
        let id = &stop.session;
        // `inner` を放してから見る。
        let state = lock(&self.inner).store.state().ok()?;
        let by_bot = self.is_bot_work(&state, id).ok()?;
        let by = match by_bot {
            true => StartedBy::Bot,
            false => StartedBy::Manual,
        };
        if let Err(error) = self.revive_if_unknown(runtime, id, by, false) {
            let later = !self.bot_running() || error.hint == Some(ApiErrorHint::RetryLater);
            if !later {
                self.tell_limit_left(runtime, stop, &error.message, None);
            }
            return None;
        }
        if !runtime.can_run_now(id) {
            return None;
        }
        let gate = self.bot_target_of(id, &[]).ok()?;
        self.bot_boundary("limit_resume");
        let permit = self.bot.gate.permit(&gate)?;
        if !self.mark_limit_asked(id) {
            return None;
        }
        Some(
            self.bot_deliver(&permit, runtime, id, LIMIT_RESUME_TEXT)
                .map(|_| ()),
        )
    }

    /// 頼むことを、送る前に残す。残せなければ `false`（送ると、再起動のあとに二重に送り得る）。
    fn mark_limit_asked(&self, id: &SessionId) -> bool {
        let at = self.clock.now();
        // 読めなければ、番号なしで残す（返事で見分けられないだけ）。
        let seq = self.last_seq(id).ok().map(|seq| seq.unwrap_or(0));
        let mut resumes = lock(&self.limit_resumes);
        let kept = resumes.change(id, |stop| {
            stop.asked = Some(Asked {
                at,
                sent: false,
                seq,
            });
            // 頼んだのは、今の実行。
            stop.reopened = false;
        });
        if !kept && let Some(stop) = resumes.stops.iter_mut().find(|s| &s.session == id) {
            stop.asked = None;
        }
        kept
    }

    fn unmark_limit_asked(&self, id: &SessionId) {
        lock(&self.limit_resumes).change(id, |stop| stop.asked = None);
    }

    /// 自動では続けないことを、止めていた知らせの代わりに、作業の bot に知らせる。bot がいなければ、全体の流れに
    /// 1行出す。`left` がなければ一覧からも外す。もう知らせたものは、2度は知らせない。
    fn tell_limit_left(
        &self,
        runtime: &mut dyn AgentRuntime,
        stop: &Stop,
        why: &str,
        left: Option<LimitStopState>,
    ) {
        let id = &stop.session;
        // 知らせてから落ちて2度知らせるより、書いてから知らせる。
        match left {
            Some(left) => {
                lock(&self.limit_resumes).change(id, |stop| stop.left = Some(left));
            }
            None => {
                lock(&self.limit_resumes).take(id);
                self.decline_continuation(runtime, id, true);
            }
        }
        if stop.left.is_some() {
            return;
        }
        self.show_again(id);
        eprintln!("deck-service: 枠切れで止まった {id} を自動では続けない: {why}");
        let dot = lock(&self.dot_workers).dot_of(id);
        match dot.filter(|_| stop.dot.is_none()) {
            Some(dot) => {
                let milestone = Milestone::LimitLeft { why: why.into() };
                let text = self.worker_notice(id, &milestone);
                self.push_dot_result(&dot, self.repos_of_session(id), text);
                self.send_dot_results(runtime, &dot);
            }
            None => self.tell_resume(
                id,
                &format!("Claude の利用枠が切れて止まった会話を、自動では続けていない。{why}"),
            ),
        }
    }

    /// 枠切れで止まった会話の一覧と、全体の設定。
    pub fn limit_resumes(&self) -> Result<LimitResumeList, ApiError> {
        let (enabled, mut stops) = {
            let resumes = lock(&self.limit_resumes);
            (resumes.enabled, resumes.stops.clone())
        };
        let state = lock(&self.inner).store.state()?;
        stops.sort_by_key(|stop| stop.since);
        let mut list = Vec::new();
        for stop in stops {
            let id = &stop.session;
            // 次のアカウントで続けるものは、ここでは続けない。
            if self.limit_moved(id) {
                continue;
            }
            let Some(session) = state.sessions.iter().find(|s| &s.id == id) else {
                continue;
            };
            let until = match self.limit_phase(session)?.1 {
                LimitPhase::Open { until, known } => Some((until, known)),
                _ => None,
            };
            let stop_state = if stop.asked.is_some() {
                LimitStopState::Asked
            } else if let Some(left) = stop.left {
                left
            } else if !enabled {
                LimitStopState::Off
            } else if stop.dot.is_none() && !still_adopted(&state, id) {
                LimitStopState::NotAdopted
            } else if self.stopped_in(&state, id).is_some() {
                LimitStopState::TrackStopped
            } else {
                LimitStopState::Waiting
            };
            let tracks = open_tracks(&state, id).unwrap_or_default();
            let track = tracks.first();
            list.push(LimitStopped {
                session: id.clone(),
                coordinator: stop.dot.clone(),
                name: session.name.clone(),
                track: track.map(|t| t.id.clone()),
                track_title: track.map(|t| t.title.clone()),
                stopped_at: stop.since,
                back_at: until.filter(|(_, known)| *known).map(|(at, _)| at),
                state: stop_state,
            });
        }
        Ok(LimitResumeList {
            enabled,
            stops: list,
        })
    }

    /// 枠が戻ったら自動で続けるかを、全体で決める。切にしても、止まった会話は一覧に残る。
    pub fn set_limit_resume(
        &self,
        request: SetLimitResumeRequest,
    ) -> Result<LimitResumeList, ApiError> {
        {
            // 送っている途中と重ならないようにする。
            let _runtime = lock(&self.runtime);
            let mut resumes = lock(&self.limit_resumes);
            let enabled = request.enabled;
            write(&resumes.setting, &SettingFile { enabled })
                .map_err(|error| super::internal(format!("設定を保存できない: {error}")))?;
            resumes.enabled = enabled;
        }
        self.limit_resumes()
    }

    /// 1つの会話の、自動の続きをやめる。会話はそのまま残る。
    pub fn cancel_limit_resume(
        &self,
        request: &CancelLimitResumeRequest,
    ) -> Result<LimitResumeList, ApiError> {
        {
            let mut runtime = lock(&self.runtime);
            self.pump_locked(runtime.as_mut());
            let waiting = lock(&self.limit_resumes)
                .get(&request.session)
                .is_some_and(|stop| stop.asked.is_none());
            if !waiting || !self.give_up_limit_stop(runtime.as_ref(), &request.session, true) {
                return Err(not_found(
                    "枠が戻るのを待っている会話ではない（もう続いたか、だれかが進めた）",
                ));
            }
        }
        self.limit_resumes()
    }
}
