//! 開発の止まりの見張り（#386）。
//!
//! 開発が止まっても、だれも気づかないことがある（12/12 は 17:45 から翌 3:00 まで PR が1件も入らな
//! かった）。ここでは [`EVERY_SECS`] 秒おきに、止まった作業を見つけ、立て直せるものは立て直し、立て直せ
//! ないものは利用者の判断待ち（携帯にも通知が届く）で知らせる。Kubernetes のコントローラーの
//! reconcile のループのように、毎回いまの状態から決め直し、覚えるのは「いつ見つけたか・知らせたか」だけ
//! にする。覚えは dot の記憶のフォルダの `stall_watch.json` に残し、版の切り替えのあとも「1回まで」を
//! 守る（Deck の保存の形は変えない）。
//!
//! # 見つけるもの
//!
//! 1. **Todo の Track が始まらない**（作業の始まっていない Todo の Track、`todo_notice.rs`）。
//!    - dot が始められる企画：Todo の知らせから [`TODO_NUDGE_SECS`] 秒たっても始まらなければ、知らせを
//!      1回だけ送り直す。送り直してから [`TODO_STALL_SECS`] 秒たっても始まらなければ、利用者に知らせる。
//!      dot の作業が多い（`todo_notice::BUSY_LIMIT` 件以上動いている）間は、待っているだけなので数えない。
//!    - dot が始められない企画（dot がいない、作業の開始に承認が要り「使っていいよ」も OFF）：Track が
//!      最後に変わってから [`UNSTARTABLE_SECS`] 秒たったら、利用者に知らせる。
//! 2. **作業セッションが失敗で終わったまま**：Todo か作業中の列の Track で、終わっていない作業セッションが
//!    なく、紐づいた作業セッションが失敗（`Failed`）で終わっているもの。失敗で終わったセッションは
//!    続きから再開できない（`revive.rs`）ので、dot に新しく始め直すよう知らせる。失敗から
//!    [`FAILED_NOTICE_SECS`] 秒たっても始め直されていなければ dot に1回知らせ、知らせてから
//!    [`FAILED_STALL_SECS`] 秒たっても始め直されなければ、利用者に知らせる。dot のいない企画は、すぐ利用者
//!    に知らせる。失敗から [`FAILED_LOOKBACK_SECS`] 秒より前のものは見ない（昔の失敗をまとめて掘り
//!    起こさないため）。
//! 3. **PR が CI 緑のまま止まっている**：しまっていない、Done でない Track の PR（つないだ PR と、つないだ
//!    Issue の作業の PR）で、CI が通ったまま同じ head で Open なら [`PR_STALL_SECS`] 秒、Draft なら
//!    [`DRAFT_STALL_SECS`] 秒たったもの。merge は利用者か自動マージかキューの判断なので、Deck は書き込ま
//!    ずに利用者に知らせる。
//!
//! dot が止まっている（プロセスがない）ことは、別に見つけない。dot への知らせ（`queue_dot_result`）が
//! 止まった dot を起こすため。
//!
//! # 知らせ方と上限
//!
//! - 利用者への知らせは、企画と種類（上の 1〜3）ごとに1つの判断待ち（`Blocked`、期限なし、`hold`）に
//!   まとめる。同じ種類の判断待ちが開いている間は、新しく開かない。
//! - 1つの止まりを利用者に知らせるのは1回まで。止まりが解けて（始まった、merge された、など）また
//!   止まれば、また知らせる。
//! - 止まりがすべて解けたら、開いている判断待ちは失効させる（`superseded`）。dot の作業が多い間、
//!   失敗の時刻が読めない間、同じ head の CI が走り直している間は、数えないが解けたことにもしない
//!   （行ったり来たりで判断待ちを開き直さないため）。
//! - Todo の知らせ直しは、実際に送られて（知らせた時刻が進んで）から数える。Todo の止まりで見ている
//!   Track は、作業セッションの止まりでは見ない（2重に知らせない）。
//! - dot に送り直す・知らせるのも、1つの Track・セッションに1回まで。
//! - ドレインの間と、サービスを止める途中は何もしない。
//! - ハーネス（claude の起動・再開）には触らない。始め直しは dot が `start_track_session` で行う。

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use deck_api::{
    AttentionId, AttentionItem, AttentionKind, AttentionResolution, AttentionResolved,
    AttentionStatus, CiState, Column, DeckEvent, GitHubItem, IssueNumber, PrRef, PrState,
    ProjectId, SessionId, SessionRole, SessionState, TimeoutDefault, Timestamp, Track, TrackId,
    TrackItem, WorkRef,
};
use deck_store::{StoreError, StoredState};

use deck_api::WorkSummary;
use serde::{Deserialize, Serialize};

use super::dot_workers::WORKER_NOTICE;
use super::dot_writes::{same_repo, starts_without_approval};
use super::moved::MovedMemo;
use super::todo_notice::BUSY_LIMIT;
use super::{Service, is_ended, lock, tracks};
use crate::coordinator::coordinator_id;

/// 見張りの間隔（5分）。定期の処理（10秒おき）から呼び、この間隔より詰めない。
pub(crate) const EVERY_SECS: i64 = 5 * 60;
/// Todo の知らせから、知らせ直すまで（30分）。
pub(crate) const TODO_NUDGE_SECS: i64 = 30 * 60;
/// 知らせ直してから、利用者に知らせるまで（30分）。
pub(crate) const TODO_STALL_SECS: i64 = 30 * 60;
/// dot が始められない Todo の Track を、利用者に知らせるまで（1時間）。
pub(crate) const UNSTARTABLE_SECS: i64 = 60 * 60;
/// 作業セッションが失敗で終わってから、dot に知らせるまで（10分）。
pub(crate) const FAILED_NOTICE_SECS: i64 = 10 * 60;
/// dot に知らせてから、利用者に知らせるまで（30分）。
pub(crate) const FAILED_STALL_SECS: i64 = 30 * 60;
/// これより前に失敗で終わったセッションは見ない（3日）。
pub(crate) const FAILED_LOOKBACK_SECS: i64 = 3 * 24 * 60 * 60;
/// Open の PR が CI 緑のまま止まっていると見なすまで（1時間）。
pub(crate) const PR_STALL_SECS: i64 = 60 * 60;
/// Draft の PR が CI 緑のまま止まっていると見なすまで（3時間）。
pub(crate) const DRAFT_STALL_SECS: i64 = 3 * 60 * 60;
/// 1つの判断待ちに並べる止まりの数の上限。
const MAX_LINES: usize = 10;

/// 止まりの見張りの判断待ちの ID の頭。
pub(crate) const STALL_PREFIX: &str = "stall:";

/// 止まりの種類。判断待ちは企画と種類ごとに1つ。
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub(crate) enum StallKind {
    Todo,
    Session,
    Pr,
}

impl StallKind {
    const ALL: [StallKind; 3] = [StallKind::Todo, StallKind::Session, StallKind::Pr];

    fn name(self) -> &'static str {
        match self {
            StallKind::Todo => "todo",
            StallKind::Session => "session",
            StallKind::Pr => "pr",
        }
    }

    fn heading(self) -> &'static str {
        match self {
            StallKind::Todo => "Todo の Track が始まっていません。",
            StallKind::Session => {
                "作業セッションが失敗で終わったまま、Track の作業が止まっています。"
            }
            StallKind::Pr => "CI が通ったまま merge されずに止まっている PR があります。",
        }
    }

    /// 企画と種類の判断待ちの ID の頭（このあとに時刻が付く）。
    fn id_head(self, project: &ProjectId) -> String {
        format!("{STALL_PREFIX}{}:{}:", self.name(), project.0)
    }
}

/// 見つけた止まり1件。
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Stall {
    /// 同じ止まりを2回知らせないための鍵。
    key: String,
    project: ProjectId,
    kind: StallKind,
    /// 判断待ちに並べる1行。
    line: String,
    work: Option<WorkRef>,
    session: Option<SessionId>,
}

/// 見張りが見る、保存の外の条件。
pub(crate) struct Inputs<'a> {
    /// 企画ごとの、作業の始まっていない Todo の Track（`todo_notice.rs`）。
    pub(crate) todo: &'a BTreeMap<&'a ProjectId, Vec<&'a Track>>,
    /// Todo の知らせを送った Track と、その時刻。
    pub(crate) noticed: &'a BTreeMap<TrackId, Timestamp>,
    /// 企画に dot がいるか。
    pub(crate) has_dot: &'a dyn Fn(&ProjectId) -> bool,
    /// 企画の dot が、承認なしで Track を始められるか。
    pub(crate) startable: &'a dyn Fn(&ProjectId) -> bool,
    /// 企画の dot の作業が多く、新しく始めるのを待っているか。
    pub(crate) busy: &'a dyn Fn(&ProjectId) -> bool,
    /// セッションが最後に動いた（失敗で終わった）時刻。
    pub(crate) moved_at: &'a dyn Fn(&SessionId) -> Option<Timestamp>,
}

/// 1回の見張りで決めたこと。
#[derive(Debug, Default, PartialEq, Eq)]
pub(crate) struct Plan {
    /// Todo の知らせを送り直す Track。
    pub(crate) renotice: Vec<TrackId>,
    /// dot に送る知らせ（企画、本文）。
    pub(crate) dot_notices: Vec<(ProjectId, String)>,
    /// 今の止まりすべて（企画と種類で判断待ちにまとめる）。
    pub(crate) stalls: Vec<Stall>,
    /// 今は数えないが、解けてもいない止まり（dot の作業が多い、時刻が読めない、CI の走り直し）。
    /// 判断待ちの失効と、知らせた印の掃除から外す（行ったり来たりで知らせ直さないため）。
    pub(crate) held: Vec<(ProjectId, StallKind, String)>,
}

/// 覚えのファイルの中身。サービスの再起動をまたいで「1回まで」を守るため、dot の記憶のフォルダの
/// `stall_watch.json` に残す（Deck の保存の形は変えない）。
#[derive(Debug, Default, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct WatchFile {
    version: u32,
    /// Todo の知らせを送り直した Track と、その時刻。
    #[serde(default)]
    nudged: BTreeMap<TrackId, Timestamp>,
    /// 失敗で終わったことを dot に知らせたセッションと、その時刻。
    #[serde(default)]
    failed: BTreeMap<SessionId, Timestamp>,
    /// CI が通った PR を最初に見た時刻（`owner/repo#番号@head` ごと）。
    #[serde(default)]
    green: BTreeMap<String, Timestamp>,
    /// 利用者に知らせた止まりの鍵。
    #[serde(default)]
    reported: BTreeSet<String>,
}

/// 見張りの覚え。見張りだけが取る。
#[derive(Debug, Default)]
pub(crate) struct StallWatch {
    path: Option<PathBuf>,
    file: WatchFile,
    last_run: Option<Timestamp>,
    /// セッションの動いた時刻の覚え（メモリだけ）。
    moved: MovedMemo,
}

impl StallWatch {
    /// `dir`（dot の記憶を置くフォルダ）の `stall_watch.json` を読む。空のパスなら保存しない。
    pub(crate) fn open(dir: &Path) -> Self {
        if dir.as_os_str().is_empty() {
            return Self::default();
        }
        let path = dir.join("stall_watch.json");
        let file = match fs::read_to_string(&path) {
            Ok(text) => serde_json::from_str(&text).unwrap_or_else(|error| {
                eprintln!("deck-service: {} を読めない: {error}", path.display());
                WatchFile::default()
            }),
            Err(error) if error.kind() == io::ErrorKind::NotFound => WatchFile::default(),
            Err(error) => {
                eprintln!("deck-service: {} を読めない: {error}", path.display());
                WatchFile::default()
            }
        };
        Self {
            path: Some(path),
            file,
            ..Self::default()
        }
    }

    fn save(&self) {
        let Some(path) = &self.path else {
            return;
        };
        let file = WatchFile {
            version: 1,
            ..self.file.clone()
        };
        let result = serde_json::to_string_pretty(&file)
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

    /// 前の見張りから [`EVERY_SECS`] 秒たったか。たっていれば、今を見張った時刻にする。
    fn due(&mut self, now: Timestamp) -> bool {
        if self
            .last_run
            .is_some_and(|at| at.secs_until(now) < EVERY_SECS)
        {
            return false;
        }
        self.last_run = Some(now);
        true
    }

    /// 今の状態から、止まりと、することを決める。覚えが変われば保存する。
    pub(crate) fn plan(
        &mut self,
        state: &StoredState,
        now: Timestamp,
        inputs: &Inputs<'_>,
    ) -> Plan {
        let before = self.file.clone();
        let mut plan = Plan::default();
        self.todo_stalls(now, inputs, &mut plan);
        self.session_stalls(state, now, inputs, &mut plan);
        self.pr_stalls(state, now, &mut plan);
        if self.file != before {
            self.save();
        }
        plan
    }

    fn todo_stalls(&mut self, now: Timestamp, inputs: &Inputs<'_>, plan: &mut Plan) {
        let mut waiting: HashSet<&TrackId> = HashSet::new();
        for (project, list) in inputs.todo {
            waiting.extend(list.iter().map(|t| &t.id));
            if (inputs.busy)(project) {
                // 待っているだけなので数えないが、前の止まりは解けたことにしない。
                plan.held.extend(
                    list.iter()
                        .map(|t| ((*project).clone(), StallKind::Todo, todo_key(t))),
                );
                continue;
            }
            let startable = (inputs.has_dot)(project) && (inputs.startable)(project);
            for track in list {
                let noticed = inputs.noticed.get(&track.id);
                let reason = if startable {
                    match self.file.nudged.get(&track.id) {
                        // 知らせ直しが実際に送られて（知らせた時刻が進んで）から数える。
                        Some(nudged) => match noticed {
                            Some(at) if at >= nudged && at.secs_until(now) >= TODO_STALL_SECS => {
                                "dot に知らせ直しても始まらない"
                            }
                            _ => continue,
                        },
                        None => {
                            if noticed.is_some_and(|at| at.secs_until(now) >= TODO_NUDGE_SECS) {
                                self.file.nudged.insert(track.id.clone(), now);
                                plan.renotice.push(track.id.clone());
                            }
                            continue;
                        }
                    }
                } else if track.updated_at.secs_until(now) >= UNSTARTABLE_SECS {
                    if (inputs.has_dot)(project) {
                        "作業の開始に承認が要り、「使っていいよ」も OFF なので、dot が始められない"
                    } else {
                        "企画に dot がいないので、始める人がいない"
                    }
                } else {
                    continue;
                };
                plan.stalls.push(Stall {
                    key: todo_key(track),
                    project: track.project.clone(),
                    kind: StallKind::Todo,
                    line: format!("「{}」{}: {reason}", track.title, issues_text(track)),
                    work: None,
                    session: None,
                });
            }
        }
        // 始まったか Todo から出た Track は、また止まれば知らせ直す。
        self.file.nudged.retain(|id, _| waiting.contains(id));
    }

    fn session_stalls(
        &mut self,
        state: &StoredState,
        now: Timestamp,
        inputs: &Inputs<'_>,
        plan: &mut Plan,
    ) {
        // Todo の止まりで見ている Track は、ここでは見ない（2重に知らせない）。
        let todo: HashSet<&TrackId> = inputs.todo.values().flatten().map(|t| &t.id).collect();
        let mut seen: HashSet<SessionId> = HashSet::new();
        for track in stall_candidates(state).filter(|t| !todo.contains(&t.id)) {
            let ids = tracks::track_session_ids(track, &state.bindings);
            let work: Vec<_> = state
                .sessions
                .iter()
                .filter(|s| ids.contains(&s.id) && s.role == Some(SessionRole::Work))
                .collect();
            if work.iter().any(|s| !is_ended(s.state)) {
                continue;
            }
            let failed: Vec<_> = work
                .iter()
                .filter(|s| s.state == SessionState::Failed)
                .collect();
            // 時刻の読めない失敗があれば、今回は決めない（前の止まりは解けたことにしない）。
            if failed.iter().any(|s| (inputs.moved_at)(&s.id).is_none()) {
                for s in failed {
                    seen.insert(s.id.clone());
                    plan.held.push((
                        track.project.clone(),
                        StallKind::Session,
                        session_key(&s.id),
                    ));
                }
                continue;
            }
            // 失敗で終わったうち、いちばん新しいもの。
            let Some((session, failed_at)) = failed
                .iter()
                .filter_map(|s| (inputs.moved_at)(&s.id).map(|at| (**s, at)))
                .filter(|(_, at)| at.secs_until(now) < FAILED_LOOKBACK_SECS)
                .max_by_key(|(s, at)| (*at, s.id.clone()))
            else {
                continue;
            };
            // 失敗のあとに正常に終わったセッションがあれば、作業は続いて終わっている。
            let finished_later = work.iter().any(|s| {
                s.state == SessionState::Done
                    && (inputs.moved_at)(&s.id).is_some_and(|at| at > failed_at)
            });
            if finished_later {
                continue;
            }
            seen.insert(session.id.clone());
            let name = session.name.as_deref().unwrap_or("作業");
            let stall = |reason: &str| Stall {
                key: session_key(&session.id),
                project: track.project.clone(),
                kind: StallKind::Session,
                line: format!(
                    "「{}」{}（作業セッション「{name}」）: {reason}",
                    track.title,
                    issues_text(track)
                ),
                work: first_work(track, state),
                session: Some(session.id.clone()),
            };
            if !(inputs.has_dot)(&track.project) {
                if failed_at.secs_until(now) >= FAILED_NOTICE_SECS {
                    plan.stalls
                        .push(stall("企画に dot がいないので、始め直す人がいない"));
                }
                continue;
            }
            match self.file.failed.get(&session.id) {
                Some(at) if at.secs_until(now) >= FAILED_STALL_SECS => {
                    plan.stalls.push(stall("dot に知らせても始め直されない"));
                }
                Some(_) => {}
                None if failed_at.secs_until(now) >= FAILED_NOTICE_SECS => {
                    self.file.failed.insert(session.id.clone(), now);
                    plan.dot_notices.push((
                        track.project.clone(),
                        format!(
                            "{WORKER_NOTICE}作業セッション「{name}」（ID {}）が失敗で終わったまま、\
                             Track「{}」（Track {}）の作業が止まっています。失敗で終わったセッションは\
                             続きから再開できないので、続けるなら start_track_session でこの Track の作業を\
                             始め直してください。始め直せない理由があれば、ask_user で利用者に伝えてください。",
                            session.id, track.title, track.id
                        ),
                    ));
                }
                None => {}
            }
        }
        self.file.failed.retain(|id, _| seen.contains(id));
    }

    fn pr_stalls(&mut self, state: &StoredState, now: Timestamp, plan: &mut Plan) {
        let prs = pr_refs(state);
        let mut seen: HashSet<String> = HashSet::new();
        let mut listed: HashSet<GitHubItem> = HashSet::new();
        for track in state
            .tracks
            .iter()
            .filter(|t| t.archived_at.is_none() && t.column != Column::Done)
        {
            for item in track_prs(track, state) {
                let Some((pr, work)) = prs.get(&item) else {
                    continue;
                };
                let Some(head) = &pr.head_sha else {
                    continue;
                };
                let limit = match pr.state {
                    PrState::Open => PR_STALL_SECS,
                    PrState::Draft => DRAFT_STALL_SECS,
                    PrState::Merged | PrState::Closed => continue,
                };
                let name = format!(
                    "{}/{}#{}",
                    item.repo().owner,
                    item.repo().name,
                    item.number().0
                );
                let short: String = head.chars().take(7).collect();
                let key = format!("pr:{name}:{short}");
                let green_key = format!("{name}@{head}");
                match pr.ci {
                    Some(CiState::Passed) => {}
                    // 同じ head の CI の走り直し。時計は止めず、解けたことにもしない。
                    Some(CiState::Pending) if self.file.green.contains_key(&green_key) => {
                        seen.insert(green_key);
                        plan.held.push((track.project.clone(), StallKind::Pr, key));
                        continue;
                    }
                    _ => continue,
                }
                let first = *self.file.green.entry(green_key.clone()).or_insert(now);
                seen.insert(green_key);
                // 同じ PR を2つの Track がつないでいても、1回だけ並べる。
                if first.secs_until(now) < limit || !listed.insert(item.clone()) {
                    continue;
                }
                let what = match pr.state {
                    PrState::Draft => "Draft のまま",
                    _ => "merge されないまま",
                };
                plan.stalls.push(Stall {
                    key,
                    project: track.project.clone(),
                    kind: StallKind::Pr,
                    line: format!(
                        "PR {name}（「{}」、head {short}）: CI が通ってから{}分、{what}",
                        track.title,
                        first.secs_until(now) / 60,
                    ),
                    work: Some(work.clone()),
                    session: None,
                });
            }
        }
        self.file.green.retain(|key, _| seen.contains(key));
    }
}

fn todo_key(track: &Track) -> String {
    format!("todo:{}", track.id)
}

fn session_key(id: &SessionId) -> String {
    format!("session:{id}")
}

/// セッションの止まりを見る Track（しまっていない、Todo か作業中の列）。
fn stall_candidates(state: &StoredState) -> impl Iterator<Item = &Track> {
    state.tracks.iter().filter(|t| {
        t.archived_at.is_none() && matches!(t.column, Column::Todo | Column::InProgress)
    })
}

/// 保存の作業の PR を、PR から引けるようにする。
fn pr_refs(state: &StoredState) -> HashMap<GitHubItem, (&PrRef, WorkRef)> {
    let mut prs = HashMap::new();
    for work in &state.works {
        if let Some(pr) = &work.pr {
            prs.insert(
                GitHubItem::new(work.work.repo.clone(), IssueNumber(pr.number)),
                (pr, work.work.clone()),
            );
        }
    }
    prs
}

/// Track のつないだ Issue の作業（保存の作業。リポジトリの名前は大文字と小文字を区別しない）。
fn linked_works<'s>(track: &Track, state: &'s StoredState) -> Vec<&'s WorkSummary> {
    let mut works = Vec::new();
    for link in &track.links {
        if let TrackItem::Issue(issue) = &link.item {
            works.extend(state.works.iter().filter(|w| {
                w.work.project == track.project
                    && w.work.issue == issue.number()
                    && same_repo(&w.work.repo, issue.repo())
            }));
        }
    }
    works
}

/// Track の PR。つないだ PR と、つないだ Issue の作業の PR。
fn track_prs(track: &Track, state: &StoredState) -> Vec<GitHubItem> {
    let mut items: Vec<GitHubItem> = track
        .links
        .iter()
        .filter_map(|link| match &link.item {
            TrackItem::Pr(item) => Some(item.clone()),
            _ => None,
        })
        .collect();
    for work in linked_works(track, state) {
        if let Some(pr) = &work.pr {
            items.push(GitHubItem::new(
                work.work.repo.clone(),
                IssueNumber(pr.number),
            ));
        }
    }
    let mut seen = HashSet::new();
    items.retain(|item| seen.insert(item.clone()));
    items
}

/// Track のつないだ Issue（「（#12・#13）」）。なければ空。
fn issues_text(track: &Track) -> String {
    let issues: Vec<String> = track
        .links
        .iter()
        .filter_map(|link| match &link.item {
            TrackItem::Issue(item) => Some(format!("#{}", item.number().0)),
            _ => None,
        })
        .collect();
    if issues.is_empty() {
        String::new()
    } else {
        format!("（{}）", issues.join("・"))
    }
}

/// Track の最初の Issue の、保存の作業。
fn first_work(track: &Track, state: &StoredState) -> Option<WorkRef> {
    linked_works(track, state).first().map(|w| w.work.clone())
}

/// 止まりの判断待ちの ID から、種類と企画を読む（`stall:<種類>:<企画>:<時刻>`）。
fn parse_id(id: &AttentionId) -> Option<(StallKind, ProjectId)> {
    let rest = id.0.strip_prefix(STALL_PREFIX)?;
    let (kind, rest) = rest.split_once(':')?;
    let (project, _) = rest.rsplit_once(':')?;
    let kind = StallKind::ALL.into_iter().find(|k| k.name() == kind)?;
    Some((kind, ProjectId(project.to_owned())))
}

/// 判断待ちの問い。
fn ask_text(kind: StallKind, stalls: &[&Stall]) -> String {
    let mut lines = vec![kind.heading().to_owned()];
    for stall in stalls.iter().take(MAX_LINES) {
        lines.push(format!("- {}", stall.line));
    }
    if stalls.len() > MAX_LINES {
        lines.push(format!("- ほか {} 件", stalls.len() - MAX_LINES));
    }
    lines.join("\n")
}

impl Service {
    /// 開発の止まりを見張る。定期の処理から呼び、[`EVERY_SECS`] 秒より詰めない。
    pub fn watch_stalls(&self) -> Result<(), StoreError> {
        if self.draining() || self.stopping.load(std::sync::atomic::Ordering::SeqCst) {
            return Ok(());
        }
        let now = self.clock.now();
        if !lock(&self.stall_watch).due(now) {
            return Ok(());
        }
        let state = lock(&self.inner).store.state()?;
        let todo = self.waiting_todo(&state);
        let busy = self.busy_workers(&state);
        let go_ahead = self.devices.go_ahead();
        let dots: HashSet<_> = lock(&self.dots).keys().cloned().collect();
        let noticed = lock(&self.todo_notices).noticed().clone();
        // 止まりを見る Track の、失敗で終わった作業セッションの動いた時刻だけを読む（読むのは重い）。
        let failed: HashSet<&SessionId> = stall_candidates(&state)
            .flat_map(|t| tracks::track_session_ids(t, &state.bindings))
            .collect();
        let failed: Vec<&SessionId> = state
            .sessions
            .iter()
            .filter(|s| {
                s.role == Some(SessionRole::Work) && is_ended(s.state) && failed.contains(&s.id)
            })
            .map(|s| &s.id)
            .collect();
        let moved: HashMap<SessionId, Timestamp> = {
            let mut watch = lock(&self.stall_watch);
            let inner = lock(&self.inner);
            let mut round = watch.moved.round();
            let moved = failed
                .into_iter()
                .filter_map(|id| {
                    round
                        .get(inner.store.as_ref(), id)
                        .map(|at| (id.clone(), at))
                })
                .collect();
            round.finish(&mut watch.moved);
            moved
        };
        let has_dot = |project: &ProjectId| dots.contains(&coordinator_id(project));
        let startable = |project: &ProjectId| go_ahead || starts_without_approval(&state, project);
        let busy = |project: &ProjectId| {
            busy.get(&coordinator_id(project)).copied().unwrap_or(0) >= BUSY_LIMIT
        };
        let moved_at = |id: &SessionId| moved.get(id).copied();
        let inputs = Inputs {
            todo: &todo,
            noticed: &noticed,
            has_dot: &has_dot,
            startable: &startable,
            busy: &busy,
            moved_at: &moved_at,
        };
        let plan = lock(&self.stall_watch).plan(&state, now, &inputs);
        if !plan.renotice.is_empty() {
            eprintln!(
                "deck-service: 止まりの見張り: Todo の Track を知らせ直す: {:?}",
                plan.renotice
            );
            lock(&self.todo_notices).forget(&plan.renotice);
        }
        if !plan.dot_notices.is_empty() {
            let mut runtime = lock(&self.runtime);
            for (project, text) in &plan.dot_notices {
                eprintln!(
                    "deck-service: 止まりの見張り: {project} の dot に失敗の止まりを知らせる"
                );
                self.queue_dot_result(runtime.as_mut(), &coordinator_id(project), text.clone());
            }
        }
        self.report_stalls(&state, &plan, now);
        Ok(())
    }

    /// 止まりを企画と種類ごとの判断待ちで知らせ、解けた種類の判断待ちを失効させる。
    fn report_stalls(&self, state: &StoredState, plan: &Plan, now: Timestamp) {
        let mut groups: BTreeMap<(&ProjectId, StallKind), Vec<&Stall>> = BTreeMap::new();
        for stall in &plan.stalls {
            groups
                .entry((&stall.project, stall.kind))
                .or_default()
                .push(stall);
        }
        let held: HashSet<(&ProjectId, StallKind)> =
            plan.held.iter().map(|(p, kind, _)| (p, *kind)).collect();
        let current: HashSet<&str> = plan
            .stalls
            .iter()
            .map(|s| s.key.as_str())
            .chain(plan.held.iter().map(|(_, _, key)| key.as_str()))
            .collect();
        let mut watch = lock(&self.stall_watch);
        let before = watch.file.reported.len();
        watch
            .file
            .reported
            .retain(|key| current.contains(key.as_str()));
        let mut changed = watch.file.reported.len() != before;
        // 止まりがなくなった種類の、開いている判断待ちは失効させる。
        for open in state
            .open_attention
            .iter()
            .filter(|a| a.id.0.starts_with(STALL_PREFIX))
        {
            let still = parse_id(&open.id).is_some_and(|(kind, project)| {
                groups.contains_key(&(&project, kind)) || held.contains(&(&project, kind))
            });
            if !still {
                self.close_stall(&open.id, now);
            }
        }
        for ((project, kind), list) in groups {
            let head = kind.id_head(project);
            if state
                .open_attention
                .iter()
                .any(|a| a.id.0.starts_with(&head))
            {
                continue;
            }
            if list.iter().all(|s| watch.file.reported.contains(&s.key)) {
                continue;
            }
            let single = (list.len() == 1).then(|| list[0]);
            let item = AttentionItem {
                id: AttentionId(format!("{head}{:x}", now.unix_secs())),
                kind: AttentionKind::Blocked,
                status: AttentionStatus::Open,
                ask: ask_text(kind, &list),
                options: Vec::new(),
                multi_select: false,
                recommended: None,
                work: single.and_then(|s| s.work.clone()),
                session: single.and_then(|s| s.session.clone()),
                permission: None,
                answer: None,
                created_at: now,
                resolved_at: None,
                // 知らせるだけなので期限なしで待ち、止まりが解ければ Deck が失効させる。
                deadline: None,
                on_timeout: TimeoutDefault::Hold,
                premise: None,
                replaces: None,
                resolution: None,
                risk: None,
                by_policy: None,
                display: None,
            };
            let mut inner = lock(&self.inner);
            match self.record(&mut inner, now, DeckEvent::AttentionOpened(item)) {
                Ok(()) => {
                    eprintln!(
                        "deck-service: 止まりの見張り: {project} の止まり（{}）を {} 件知らせた",
                        kind.name(),
                        list.len()
                    );
                    watch
                        .file
                        .reported
                        .extend(list.iter().map(|s| s.key.clone()));
                    changed = true;
                }
                Err(error) => eprintln!(
                    "deck-service: 止まりの判断待ちを開けない（次の回に開き直す）: {error}"
                ),
            }
        }
        if changed {
            watch.save();
        }
    }

    /// 止まりが解けた判断待ちを失効させる。
    fn close_stall(&self, id: &AttentionId, now: Timestamp) {
        let resolved = AttentionResolved {
            id: id.clone(),
            status: AttentionStatus::Dismissed,
            answer: None,
            resolved_at: now,
            resolution: Some(AttentionResolution::Superseded),
        };
        let mut inner = lock(&self.inner);
        let open = inner
            .store
            .attention(id)
            .is_ok_and(|item| item.status == AttentionStatus::Open);
        if !open {
            return;
        }
        if let Err(error) = self.record(&mut inner, now, DeckEvent::AttentionResolved(resolved)) {
            eprintln!("deck-service: 解けた止まりの判断待ちを閉じられない: {error}");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use deck_api::{
        AgentSession, BindingTarget, Freshness, HostId, LinkOrigin, OwnedProcess, Ownership,
        Provider, RepoRef, TrackLink, WorkBinding, WorkSummary,
    };

    const T: i64 = 1_796_117_400;

    fn at(offset: i64) -> Timestamp {
        Timestamp::from_unix_secs(T + offset).unwrap()
    }

    fn repo() -> RepoRef {
        RepoRef {
            owner: "o".into(),
            name: "r".into(),
        }
    }

    fn project() -> ProjectId {
        ProjectId("p".into())
    }

    fn track(id: &str, column: Column, issue: u32) -> Track {
        Track {
            id: TrackId(id.into()),
            project: project(),
            title: id.into(),
            column,
            priority: None,
            tags: vec![],
            links: vec![TrackLink {
                item: TrackItem::Issue(GitHubItem::new(repo(), IssueNumber(issue))),
                origin: LinkOrigin::Auto,
            }],
            created_at: at(0),
            updated_at: at(0),
            archived_at: None,
            after: vec![],
            auto_start: None,
            lanes: vec![],
            model: None,
        }
    }

    fn work(issue: u32, pr: Option<(u32, PrState, Option<CiState>, &str)>) -> WorkSummary {
        WorkSummary {
            outside_author: None,
            work: WorkRef {
                project: project(),
                repo: repo(),
                issue: IssueNumber(issue),
            },
            title: format!("#{issue}"),
            column: Column::InProgress,
            priority: None,
            tags: vec![],
            pr: pr.map(|(number, state, ci, head)| PrRef {
                number,
                url: format!("https://github.com/o/r/pull/{number}"),
                state,
                head_sha: Some(head.into()),
                ci,
                origin: None,
            }),
            updated_at: None,
        }
    }

    fn session(id: &str, state: SessionState) -> AgentSession {
        AgentSession {
            id: SessionId(id.into()),
            provider: Provider::ClaudeCode,
            role: Some(SessionRole::Work),
            ownership: Ownership::Owned(OwnedProcess { pid: 1 }),
            state,
            observed: None,
            freshness: Freshness::Unobserved,
            host: HostId("h".into()),
            cwd: None,
            name: Some(id.into()),
            model: None,
            effort: None,
            permission_mode: None,
            cli_version: None,
            parent: None,
            usage: None,
            context_tokens: None,
            last_message_preview: None,
        }
    }

    fn bind(session: &str, track: &str) -> WorkBinding {
        WorkBinding {
            target: BindingTarget::Track(TrackId(track.into())),
            session: SessionId(session.into()),
        }
    }

    /// 見張りの外の条件。
    struct World {
        noticed: BTreeMap<TrackId, Timestamp>,
        has_dot: bool,
        startable: bool,
        busy: bool,
        moved: HashMap<SessionId, Timestamp>,
    }

    impl World {
        fn new() -> Self {
            Self {
                noticed: BTreeMap::new(),
                has_dot: true,
                startable: true,
                busy: false,
                moved: HashMap::new(),
            }
        }

        fn plan(&self, watch: &mut StallWatch, state: &StoredState, now: Timestamp) -> Plan {
            let mut todo: BTreeMap<&ProjectId, Vec<&Track>> = BTreeMap::new();
            for track in state.tracks.iter().filter(|t| t.column == Column::Todo) {
                todo.entry(&track.project).or_default().push(track);
            }
            let has_dot = |_: &ProjectId| self.has_dot;
            let startable = |_: &ProjectId| self.startable;
            let busy = |_: &ProjectId| self.busy;
            let moved_at = |id: &SessionId| self.moved.get(id).copied();
            watch.plan(
                state,
                now,
                &Inputs {
                    todo: &todo,
                    noticed: &self.noticed,
                    has_dot: &has_dot,
                    startable: &startable,
                    busy: &busy,
                    moved_at: &moved_at,
                },
            )
        }
    }

    fn keys(plan: &Plan) -> Vec<&str> {
        plan.stalls.iter().map(|s| s.key.as_str()).collect()
    }

    #[test]
    fn a_todo_track_is_noticed_again_once_then_reported() {
        let state = StoredState {
            tracks: vec![track("a", Column::Todo, 1)],
            ..StoredState::default()
        };
        let mut world = World::new();
        let mut watch = StallWatch::default();
        // 知らせる前は、Todo の知らせに任せる。
        assert_eq!(world.plan(&mut watch, &state, at(7200)), Plan::default());
        world.noticed.insert(TrackId("a".into()), at(0));
        assert_eq!(world.plan(&mut watch, &state, at(29 * 60)), Plan::default());
        let plan = world.plan(&mut watch, &state, at(30 * 60));
        assert_eq!(plan.renotice, [TrackId("a".into())]);
        assert!(plan.stalls.is_empty());
        // 知らせ直しが実際に送られるまでは数えない。
        assert_eq!(world.plan(&mut watch, &state, at(90 * 60)), Plan::default());
        // 送られてからは、もう知らせ直さず、30分で利用者に知らせる。
        world.noticed.insert(TrackId("a".into()), at(91 * 60));
        let plan = world.plan(&mut watch, &state, at(120 * 60));
        assert_eq!(plan, Plan::default());
        let plan = world.plan(&mut watch, &state, at(121 * 60));
        assert!(plan.renotice.is_empty());
        assert_eq!(keys(&plan), ["todo:a"]);
        assert!(
            plan.stalls[0].line.contains("「a」（#1）"),
            "{:?}",
            plan.stalls
        );
        // dot の作業が多い間は数えないが、解けたことにもしない。
        world.busy = true;
        let plan = world.plan(&mut watch, &state, at(130 * 60));
        assert!(plan.stalls.is_empty());
        assert_eq!(
            plan.held,
            [(project(), StallKind::Todo, "todo:a".to_owned())]
        );
        assert_eq!(watch.file.nudged.len(), 1);
    }

    #[test]
    fn a_busy_dot_is_not_a_stall_and_an_unstartable_project_is_reported_after_an_hour() {
        let state = StoredState {
            tracks: vec![track("a", Column::Todo, 1)],
            ..StoredState::default()
        };
        let mut world = World::new();
        world.noticed.insert(TrackId("a".into()), at(0));
        world.busy = true;
        let mut watch = StallWatch::default();
        let plan = world.plan(&mut watch, &state, at(5 * 3600));
        assert!(
            plan.stalls.is_empty() && plan.renotice.is_empty(),
            "{plan:?}"
        );
        world.busy = false;
        world.startable = false;
        let plan = world.plan(&mut watch, &state, at(59 * 60));
        assert!(plan.stalls.is_empty());
        let plan = world.plan(&mut watch, &state, at(60 * 60));
        assert_eq!(keys(&plan), ["todo:a"]);
        assert!(
            plan.stalls[0].line.contains("承認が要り"),
            "{:?}",
            plan.stalls
        );
        world.has_dot = false;
        let plan = world.plan(&mut watch, &state, at(60 * 60));
        assert!(
            plan.stalls[0].line.contains("dot がいない"),
            "{:?}",
            plan.stalls
        );
    }

    #[test]
    fn a_failed_session_is_told_to_the_dot_once_then_reported() {
        let mut state = StoredState {
            tracks: vec![
                track("a", Column::InProgress, 1),
                track("done", Column::Done, 2),
                track("alive", Column::InProgress, 3),
            ],
            sessions: vec![
                session("s1", SessionState::Failed),
                session("s2", SessionState::Failed),
                session("s3", SessionState::Failed),
                session("s4", SessionState::Idle),
            ],
            bindings: vec![
                bind("s1", "a"),
                bind("s2", "done"),
                bind("s3", "alive"),
                bind("s4", "alive"),
            ],
            ..StoredState::default()
        };
        let mut world = World::new();
        for id in ["s1", "s2", "s3"] {
            world.moved.insert(SessionId(id.into()), at(0));
        }
        let mut watch = StallWatch::default();
        assert_eq!(world.plan(&mut watch, &state, at(9 * 60)), Plan::default());
        let plan = world.plan(&mut watch, &state, at(10 * 60));
        assert_eq!(plan.dot_notices.len(), 1, "{plan:?}");
        let (to, text) = &plan.dot_notices[0];
        assert_eq!(to, &project());
        assert!(text.starts_with(WORKER_NOTICE), "{text}");
        assert!(
            text.contains("Track a") && text.contains("start_track_session"),
            "{text}"
        );
        assert!(plan.stalls.is_empty());
        assert!(
            world
                .plan(&mut watch, &state, at(39 * 60))
                .dot_notices
                .is_empty()
        );
        let plan = world.plan(&mut watch, &state, at(40 * 60));
        assert_eq!(keys(&plan), ["session:s1"]);
        assert_eq!(plan.stalls[0].session, Some(SessionId("s1".into())));
        // 始め直されたら止まりではなく、覚えも消える。
        state.sessions.push(session("s5", SessionState::Working));
        state.bindings.push(bind("s5", "a"));
        assert_eq!(world.plan(&mut watch, &state, at(50 * 60)), Plan::default());
        assert!(watch.file.failed.is_empty());
    }

    #[test]
    fn an_old_failure_or_one_followed_by_a_finished_session_is_left_alone() {
        let state = StoredState {
            tracks: vec![
                track("a", Column::InProgress, 1),
                track("b", Column::Todo, 2),
            ],
            sessions: vec![
                session("old", SessionState::Failed),
                session("failed", SessionState::Failed),
                session("finished", SessionState::Done),
            ],
            bindings: vec![bind("old", "a"), bind("failed", "b"), bind("finished", "b")],
            ..StoredState::default()
        };
        let mut world = World::new();
        world.noticed.clear();
        world.moved.insert(SessionId("old".into()), at(0));
        world
            .moved
            .insert(SessionId("failed".into()), at(FAILED_LOOKBACK_SECS));
        world
            .moved
            .insert(SessionId("finished".into()), at(FAILED_LOOKBACK_SECS + 60));
        let mut watch = StallWatch::default();
        let plan = world.plan(&mut watch, &state, at(FAILED_LOOKBACK_SECS + 3600));
        assert!(plan.dot_notices.is_empty(), "{plan:?}");
    }

    #[test]
    fn a_project_without_a_dot_reports_a_failed_session_without_telling_anyone_first() {
        let state = StoredState {
            tracks: vec![track("a", Column::InProgress, 1)],
            sessions: vec![session("s1", SessionState::Failed)],
            bindings: vec![bind("s1", "a")],
            ..StoredState::default()
        };
        let mut world = World::new();
        world.has_dot = false;
        world.moved.insert(SessionId("s1".into()), at(0));
        let mut watch = StallWatch::default();
        let plan = world.plan(&mut watch, &state, at(10 * 60));
        assert!(plan.dot_notices.is_empty());
        assert_eq!(keys(&plan), ["session:s1"]);
    }

    #[test]
    fn a_green_pr_that_stays_open_or_draft_is_reported_per_head() {
        let mut state = StoredState {
            tracks: vec![
                track("open", Column::InProgress, 1),
                track("draft", Column::InProgress, 2),
                track("red", Column::InProgress, 3),
                track("finished", Column::Done, 4),
            ],
            works: vec![
                work(
                    1,
                    Some((11, PrState::Open, Some(CiState::Passed), "aaaaaaaa1")),
                ),
                work(
                    2,
                    Some((12, PrState::Draft, Some(CiState::Passed), "bbbbbbbb1")),
                ),
                work(
                    3,
                    Some((13, PrState::Open, Some(CiState::Failed), "cccccccc1")),
                ),
                work(
                    4,
                    Some((14, PrState::Open, Some(CiState::Passed), "dddddddd1")),
                ),
            ],
            ..StoredState::default()
        };
        let world = World::new();
        let mut watch = StallWatch::default();
        assert_eq!(world.plan(&mut watch, &state, at(0)), Plan::default());
        assert_eq!(world.plan(&mut watch, &state, at(59 * 60)), Plan::default());
        let plan = world.plan(&mut watch, &state, at(60 * 60));
        assert_eq!(keys(&plan), ["pr:o/r#11:aaaaaaa"]);
        assert!(
            plan.stalls[0].line.contains("merge されないまま"),
            "{plan:?}"
        );
        let plan = world.plan(&mut watch, &state, at(3 * 3600));
        assert_eq!(keys(&plan), ["pr:o/r#11:aaaaaaa", "pr:o/r#12:bbbbbbb"]);
        assert!(plan.stalls[1].line.contains("Draft のまま"), "{plan:?}");
        // head が変われば数え直す。
        state.works[0] = work(
            1,
            Some((11, PrState::Open, Some(CiState::Passed), "aaaaaaaa2")),
        );
        let plan = world.plan(&mut watch, &state, at(3 * 3600 + 60));
        assert_eq!(keys(&plan), ["pr:o/r#12:bbbbbbb"]);
        assert_eq!(watch.file.green.len(), 2);
    }

    #[test]
    fn what_was_told_is_kept_across_a_restart() {
        let dir = tempfile::tempdir().unwrap();
        let mut watch = StallWatch::open(dir.path());
        watch.file.nudged.insert(TrackId("a".into()), at(1));
        watch.file.failed.insert(SessionId("s".into()), at(2));
        watch.file.green.insert("o/r#1@abc".into(), at(3));
        watch.file.reported.insert("todo:a".into());
        watch.save();
        let read = StallWatch::open(dir.path());
        assert_eq!(read.file.nudged, watch.file.nudged);
        assert_eq!(read.file.failed, watch.file.failed);
        assert_eq!(read.file.green, watch.file.green);
        assert_eq!(read.file.reported, watch.file.reported);
        assert_eq!(read.file.version, 1);
    }

    #[test]
    fn a_waiting_todo_track_or_an_unreadable_failure_is_not_a_session_stall() {
        let state = StoredState {
            tracks: vec![
                track("todo", Column::Todo, 1),
                track("a", Column::InProgress, 2),
            ],
            sessions: vec![
                session("s1", SessionState::Failed),
                session("s2", SessionState::Failed),
            ],
            bindings: vec![bind("s1", "todo"), bind("s2", "a")],
            ..StoredState::default()
        };
        let mut world = World::new();
        world.moved.insert(SessionId("s1".into()), at(0));
        let mut watch = StallWatch::default();
        let plan = world.plan(&mut watch, &state, at(3600));
        // todo は Todo の止まりで見る。a は失敗の時刻が読めないので、決めずに保留にする。
        assert!(plan.dot_notices.is_empty(), "{plan:?}");
        assert_eq!(
            plan.held,
            [(project(), StallKind::Session, "session:s2".to_owned())]
        );
    }

    #[test]
    fn the_ask_lists_the_stalls_up_to_the_limit() {
        let stalls: Vec<Stall> = (0..12)
            .map(|i| Stall {
                key: format!("todo:{i}"),
                project: project(),
                kind: StallKind::Todo,
                line: format!("行{i}"),
                work: None,
                session: None,
            })
            .collect();
        let refs: Vec<&Stall> = stalls.iter().collect();
        let ask = ask_text(StallKind::Todo, &refs);
        assert!(
            ask.starts_with("Todo の Track が始まっていません。"),
            "{ask}"
        );
        assert!(ask.contains("- 行9") && !ask.contains("- 行10"), "{ask}");
        assert!(ask.ends_with("- ほか 2 件"), "{ask}");
    }

    #[test]
    fn an_attention_id_names_its_kind_and_project() {
        let id = AttentionId(format!("{}{:x}", StallKind::Pr.id_head(&project()), 5));
        assert_eq!(parse_id(&id), Some((StallKind::Pr, project())));
        let colon = ProjectId("a:b".into());
        let id = AttentionId(format!("{}{:x}", StallKind::Todo.id_head(&colon), 5));
        assert_eq!(parse_id(&id), Some((StallKind::Todo, colon)));
        assert_eq!(parse_id(&AttentionId("stall:other:p:1".into())), None);
    }
}
