//! PR は merge されたのに Issue が開いたままで、Done に入らず残った Track を、企画の bot に知らせる（#808）。
//!
//! Track は、つないだ Issue がすべて閉じたときだけ Done に入る（`tracks/done.rs`）。`Refs` の PR だけを merge
//! すると Issue は開いたままなので、Track は残り、同じ区画の次の作業も始まらない（`lane_lock.rs`）。1つの
//! Issue を何段かに分ける使い方（#50）では残るのが正しいので、Deck は Done にせず、止まって
//! [`LEFTOVER_SECS`] 秒たったら、続きがあるか Done にするかを bot に1回だけ聞く。
//!
//! # 知らせる Track
//!
//! 次が全部そろい、[`LEFTOVER_SECS`] 秒続いたもの。
//!
//! - しまっていなくて、Todo・作業中・Preview の列にある。ただし作業中の列で、つないだ PR の状態がすべて分かる
//!   ものは、止まりの見張り（`stall_watch.rs` の「作業中の Track の取り残し」）が同じ長さで同じことを頼むので、
//!   重ねて知らせない。見張りは、状態の分からない PR（2段目より後の Track に残る、前の段の PR など）があると
//!   待っているものとして飛ばすので、その Track はここで知らせる。見張りは、作業の開始に承認が要る企画で Deck の
//!   セッションが1つもない Track も、人が外で次の段を進めているかもしれないので飛ばす。つないだ PR の状態が
//!   すべて分かるなら、ここでも知らせない（#1485）。Preview の列でも外で続けていることはあるが、続ける人は
//!   作業中に戻せるので、1回だけ聞く。
//! - Todo の列で作業の会話が残っていないものは、企画の bot が承認なしに始められるなら、Todo の知らせ
//!   （`todo_notice.rs`）が受け持つ。両方送ると「始めて」と「Done にするか」が別々に届くため（#1485）。
//! - つないだ Issue の作業の PR が1つ以上 merge 済みで、つないだ PR に開いたものがない。状態の分かる PR は
//!   Issue ごとに1つで、同じつなぎ方（`Refs` か、GitHub が閉じる対応と読む `Closes`）なら開いた PR が先に選ばれる
//!   ので、状態の分からない PR（前の段の PR など）は開いていないものとする。まれに外れるので、bot には PR も
//!   読んでから決めるよう頼む。
//! - つないだ Issue が1つ以上開いている。
//! - 動いているセッションがない（ターンの途中、起こす順番待ち、権限や入力の待ち、裏の作業、Deck の外で使って
//!   いるもの）。Deck がこれから始めるもの（自動の開始の前、ホストの空き待ち）と、クラウドで作業するものも除く。
//! - 作業の失敗が続いて止めていない（`track_attempts.rs`）。再開するかを利用者に聞いているので、Done に動かすと、
//!   答えの前に問いが閉じる（#1704）。再開したあと、また最初から数える。止めたときにまだ bot に渡っていない知らせは
//!   取り消し、知らせた印も戻す（#1747）。
//! - 手で Done から出した印（`done:manual`）がない。利用者が続けると決めたものなので、bot に Done を勧めない。
//!
//! # 1回だけ知らせる
//!
//! - 知らせた印は、dot の記憶のフォルダの `track_leftovers.json` に残す。知らせは先にデータベースへ書き、書けてから
//!   印を付けるので、サービスが落ちても失わない。
//! - 印は、Track に新しい PR か新しい作業のセッションが付いたら消す。同じ会話が動いて止まっただけでは消さない
//!   （bot が作業の会話に聞き返すたびに、また知らせることになるため）。
//! - 企画に bot がいない、bot を止めている、リポジトリを保護している、ドレインの間は、送らずに待つ。待つあいだも
//!   Track の動きは見続ける。
//! - 起動してから GitHub の取得が1回成功するまでも待つ。止まっていたあいだに Issue が閉じたり、次の PR が開いたり
//!   していることがあるため。一部のリポジトリだけ読めないままのこともあるので、[`FETCH_WAIT_SECS`] 秒たったら
//!   待つのをやめる。全部を読めないままなら、止まる前の古い状態で知らせることがある（知らせは、Issue と PR を
//!   読んでから決めるよう頼む）。
//! - 1つの企画に1回に送るのは [`MAX_TRACKS`] 件まで。前の分を bot が受け取ってから、残りを送る。

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use deck_api::{
    Column, CoordinatorId, GitHubItem, IssueNumber, Ownership, PrState, SessionId, SessionRole,
    SessionState, Timestamp, Track, TrackId, TrackItem, WorkSummary,
};
use deck_store::{BotMessage, QueueTarget, StoreError, StoredState};
use serde::{Deserialize, Serialize};

use super::bot_control::gate::BotTarget;
use super::bot_send::track_repos;
use super::dot_workers::WORKER_NOTICE;
use super::quoted::quoted;
use super::stall_watch::track_prs;
use super::{Service, is_ended, lane_lock, lock, tracks};
use crate::coordinator::coordinator_id;

/// 条件がそろってから知らせるまで（30分）。
pub(crate) const LEFTOVER_SECS: i64 = 30 * 60;
/// 起動してから、GitHub の取得の成功を待つ長さ（30分）。
const FETCH_WAIT_SECS: i64 = 30 * 60;
/// 1つの企画に、1回に知らせる Track の数の上限。
const MAX_TRACKS: usize = 5;
/// 覚えのファイルの形の版。
const FILE_VERSION: u32 = 1;

/// 残った Track の覚え1件。
#[derive(Debug, Default, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct Leftover {
    /// 条件が続けてそろい始めた時刻。そろっていなければ `None`。
    #[serde(default)]
    since: Option<Timestamp>,
    /// 見たことのある PR と作業のセッション。ここにないものが付いたら、新しく動いたとする。
    #[serde(default)]
    seen: BTreeSet<String>,
    /// bot に知らせた時刻。
    #[serde(default)]
    told: Option<Timestamp>,
}

#[derive(Debug, Default, Serialize, Deserialize)]
struct LeftoversFile {
    version: u32,
    #[serde(default)]
    tracks: BTreeMap<TrackId, Leftover>,
}

/// 残った Track の覚え。ほかのロックを持ったまま取ってよい（中でほかのロックを取らない）。
#[derive(Debug, Default)]
pub(crate) struct TrackLeftovers {
    path: Option<PathBuf>,
    tracks: BTreeMap<TrackId, Leftover>,
    /// 起動してから初めて見た時刻（メモリだけ）。
    started: Option<Timestamp>,
}

impl TrackLeftovers {
    /// `dir`（dot の記憶を置くフォルダ）の覚えを読む。空のパスなら保存しない。
    pub(crate) fn open(dir: &Path) -> Self {
        if dir.as_os_str().is_empty() {
            return Self::default();
        }
        let path = dir.join("track_leftovers.json");
        let read = match fs::read_to_string(&path) {
            Ok(text) => serde_json::from_str::<LeftoversFile>(&text).map_err(io::Error::other),
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(LeftoversFile::default()),
            Err(error) => Err(error),
        };
        let file = read.unwrap_or_else(|error| {
            eprintln!("deck-service: {} を読めない: {error}", path.display());
            LeftoversFile::default()
        });
        Self {
            path: Some(path),
            tracks: file.tracks,
            started: None,
        }
    }

    fn save(&self) {
        let Some(path) = &self.path else {
            return;
        };
        let file = LeftoversFile {
            version: FILE_VERSION,
            tracks: self.tracks.clone(),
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

    /// 今の状態に合わせ、知らせる時が来た Track を返す（Track の順）。
    fn update<'s>(
        &mut self,
        state: &'s StoredState,
        outside: &Outside<'_>,
        now: Timestamp,
    ) -> Vec<&'s Track> {
        self.started.get_or_insert(now);
        let before = self.tracks.clone();
        let mut kept = BTreeMap::new();
        let mut due = Vec::new();
        for track in state.tracks.iter().filter(|track| remembered(track)) {
            let left = is_left(track, state, outside);
            let mut entry = match self.tracks.remove(&track.id) {
                Some(entry) => entry,
                None if left => Leftover::default(),
                None => continue,
            };
            let seen = signs(track, state);
            if !seen.is_subset(&entry.seen) {
                entry = Leftover {
                    seen,
                    ..Leftover::default()
                };
            }
            entry.since = left.then(|| entry.since.unwrap_or(now));
            let waited = entry.since.map_or(0, |since| since.secs_until(now));
            if entry.told.is_none() && left && waited >= LEFTOVER_SECS {
                due.push(track);
            }
            kept.insert(track.id.clone(), entry);
        }
        self.tracks = kept;
        if self.tracks != before {
            self.save();
        }
        due
    }

    /// 知らせていなかったことにして、また最初から数える。
    fn unmark_told(&mut self, id: &TrackId) {
        if let Some(entry) = self.tracks.get_mut(id) {
            entry.told = None;
            entry.since = None;
            self.save();
        }
    }

    fn mark_told(&mut self, id: &TrackId, now: Timestamp) {
        if let Some(entry) = self.tracks.get_mut(id) {
            entry.told = Some(now);
            self.save();
        }
    }
}

/// 保存の外の条件。
struct Outside<'a> {
    /// ほかが受け持つ Track：ホストの空きを待って Deck がこれから始める、クラウドで作業する、Todo の知らせが
    /// 送る、失敗が続いて止め、再開するかを利用者が決める、企画を外した。
    elsewhere: &'a HashSet<TrackId>,
    /// 裏の作業が動いているセッション。
    background: &'a HashSet<SessionId>,
}

/// 覚えを残す Track か。Done に入るか Idea に戻るかしまえば、覚えを捨てる。
fn remembered(track: &Track) -> bool {
    track.archived_at.is_none()
        && matches!(
            track.column,
            Column::Todo | Column::InProgress | Column::Preview
        )
}

/// つないだ Issue の作業。
fn issue_works<'s>(track: &Track, state: &'s StoredState) -> Vec<&'s WorkSummary> {
    let issues: HashSet<GitHubItem> = track
        .links
        .iter()
        .filter_map(|link| match &link.item {
            TrackItem::Issue(item) => Some(item.clone()),
            TrackItem::Pr(_) | TrackItem::Doc(_) => None,
        })
        .collect();
    state
        .works
        .iter()
        .filter(|w| {
            w.work.project == track.project
                && issues.contains(&GitHubItem::new(w.work.repo.clone(), w.work.issue))
        })
        .collect()
}

/// PR は merge されたのに、Issue が開いたまま、何も動いていない Track か（モジュールの説明の「知らせる
/// Track」）。
fn is_left(track: &Track, state: &StoredState, outside: &Outside<'_>) -> bool {
    if !remembered(track)
        || seen_by_stall_watch(track, state)
        || tracks::kept_open(track)
        || outside.elsewhere.contains(&track.id)
        || track
            .auto_start
            .as_ref()
            .is_some_and(|auto| auto.started.is_none())
    {
        return false;
    }
    !merged_only(track, state).is_empty() && !has_live_session(track, state, outside.background)
}

/// PR は merge されたのに、つないだ Issue が開いたままで、開いた PR もない Track の、merge 済みの PR の番号。
/// そうでない Track なら空。
pub(super) fn merged_only(track: &Track, state: &StoredState) -> BTreeSet<u32> {
    let works = issue_works(track, state);
    // 閉じた Issue の作業だけが Done になる（`deck-sources`）。
    if works.iter().all(|w| w.column == Column::Done) || has_open_pr(track, state) {
        return BTreeSet::new();
    }
    works
        .iter()
        .filter_map(|w| w.pr.as_ref())
        .filter(|pr| pr.state == PrState::Merged)
        .map(|pr| pr.number)
        .collect()
}

/// 作業中の列の取り残しとして、止まりの見張りが見る Track か。見張りは、状態の分からない PR が1つでもあれば
/// 見ない（`stall_watch.rs` の `pr_look`）。
fn seen_by_stall_watch(track: &Track, state: &StoredState) -> bool {
    let known = known_prs(state);
    track.column == Column::InProgress
        && track_prs(track, state)
            .iter()
            .all(|item| known.contains_key(item))
}

/// 取得で状態の分かる PR。Issue ごとに、選ばれた1つだけが分かる。
fn known_prs(state: &StoredState) -> HashMap<GitHubItem, PrState> {
    state
        .works
        .iter()
        .filter_map(|w| {
            let pr = w.pr.as_ref()?;
            let item = GitHubItem::new(w.work.repo.clone(), IssueNumber(pr.number));
            Some((item, pr.state))
        })
        .collect()
}

pub(super) fn has_open_pr(track: &Track, state: &StoredState) -> bool {
    let known = known_prs(state);
    track_prs(track, state)
        .iter()
        .any(|item| matches!(known.get(item), Some(PrState::Open | PrState::Draft)))
}

fn has_live_session(track: &Track, state: &StoredState, background: &HashSet<SessionId>) -> bool {
    let bound = tracks::track_session_ids(track, &state.bindings);
    state
        .sessions
        .iter()
        .filter(|s| bound.contains(&s.id) && s.role != Some(SessionRole::Coordinator))
        .any(|s| {
            matches!(
                s.state,
                SessionState::Working
                    | SessionState::Queued
                    | SessionState::WaitingPermission
                    | SessionState::WaitingInput
            ) || (!is_ended(s.state)
                && (background.contains(&s.id) || !matches!(s.ownership, Ownership::Owned(_))))
        })
}

/// Track が新しく動いたかを見る印：PR、作業のセッション、自動の開始。
fn signs(track: &Track, state: &StoredState) -> BTreeSet<String> {
    let mut signs: BTreeSet<String> = track_prs(track, state)
        .iter()
        .map(|item| format!("pr:{item}"))
        .collect();
    let bound = tracks::track_session_ids(track, &state.bindings);
    signs.extend(
        state
            .sessions
            .iter()
            .filter(|s| bound.contains(&s.id) && s.role == Some(SessionRole::Work))
            .map(|s| format!("session:{}", s.id)),
    );
    // もう持っているセッションへ続きを頼んだときは、セッションが増えない。
    let started = track.auto_start.as_ref().and_then(|a| a.started.as_ref());
    signs.extend(started.map(|started| format!("auto:{}", started.at.unix_secs())));
    signs
}

/// 残った Track の知らせの頭。前の分が bot に届いたかを見るのにも使う。
fn notice_head() -> String {
    format!("{WORKER_NOTICE}PR が merge されたまま残っている Track があります。")
}

/// 知らせの文の中で、どの Track のものかを示す所。
fn track_mark(id: &TrackId) -> String {
    format!("（Track {id}）")
}

fn notice_text(track: &Track, state: &StoredState) -> String {
    let works = issue_works(track, state);
    let numbers = |list: BTreeSet<u32>| {
        let shown: Vec<String> = list.iter().map(|n| format!("#{n}")).collect();
        shown.join("・")
    };
    let merged = numbers(merged_only(track, state));
    let open = numbers(
        works
            .iter()
            .filter(|w| w.column != Column::Done)
            .map(|w| w.work.issue.0)
            .collect(),
    );
    let holders = lane_lock::holders(state);
    let held: Vec<&str> = track
        .lanes
        .iter()
        .map(String::as_str)
        .filter(|lane| {
            let holder = holders.first(&track.project, lane);
            holder.is_some_and(|holder| holder.id == track.id)
        })
        .collect();
    let lanes = if held.is_empty() {
        String::new()
    } else {
        format!(
            "Done に入るまで区画（{}）を持ち続けるので、同じ区画の次の作業は始まりません。",
            held.join("・")
        )
    };
    format!(
        "{}「{}」{}は、PR {merged} が merge されましたが、Issue {open} が開いたままで、\
         {} 分以上、開いた PR も動いている作業もありません。{lanes}\
         deck_work で Issue と PR を読み、続きがあるか、Done にするかを決めてください。\
         続きがあれば start_track_session で始めます。なければ move_track で Done に移します\
         （この知らせで決めたときは、利用者に頼まれていなくても動かしてかまいません。Issue を閉じるかは\
         利用者が決めます）。どちらか決められなければ ask_user で利用者に聞いてください。\
         この Track についての知らせは、次の PR か作業が始まるまで、この1回だけです。",
        notice_head(),
        quoted(&track.title),
        track_mark(&track.id),
        LEFTOVER_SECS / 60,
    )
}

impl Service {
    /// 終わったのか分からないまま残った Track を、企画の bot に知らせる。定期の処理から呼ぶ。
    pub fn watch_leftover_tracks(&self) -> Result<(), StoreError> {
        // 動きは、送れないあいだも見る（止めているあいだに動いた Track を、再開してすぐ知らせない）。
        let state = lock(&self.inner).store.state()?;
        if self.due_leftovers(&state).is_empty() || !self.may_tell_leftovers() {
            return Ok(());
        }
        let mut runtime = lock(&self.runtime);
        // `runtime` を待つ間に止まったか、Track が動いたかもしれないので、見直す。
        if !self.may_tell_leftovers() {
            return Ok(());
        }
        let state = lock(&self.inner).store.state()?;
        let mut by_dot: BTreeMap<CoordinatorId, Vec<&Track>> = BTreeMap::new();
        for track in self.due_leftovers(&state) {
            let dot = coordinator_id(&track.project);
            by_dot.entry(dot).or_default().push(track);
        }
        let dots: HashSet<CoordinatorId> = lock(&self.dots).keys().cloned().collect();
        for (dot, tracks) in by_dot {
            if !dots.contains(&dot) || self.has_pending_result(&dot, &notice_head()) {
                continue;
            }
            for track in tracks
                .into_iter()
                .filter(|t| self.bot.gate.allows(&BotTarget::of(&track_repos(t))))
                .take(MAX_TRACKS)
            {
                let text = notice_text(track, &state);
                self.put_bot_message(
                    QueueTarget::Coordinator(dot.clone()),
                    track_repos(track),
                    &text,
                )?;
                lock(&self.track_leftovers).mark_told(&track.id, self.clock.now());
            }
            self.send_dot_results(runtime.as_mut(), &dot);
        }
        Ok(())
    }

    /// 失敗が続いて止めた Track の、bot にまだ渡っていない知らせを取り消す（止めたあとに Done に動かすと、答えの前に
    /// 問いが閉じる。#1747）。再開したあと、また最初から数えて知らせる。もう渡ったものはそのまま。`inner` と
    /// `track_leftovers` を持たずに呼ぶ。
    pub(super) fn take_back_leftover_notice(&self, track: &Track) {
        let head = notice_head();
        let id = track_mark(&track.id);
        let unwanted = |bot: &BotMessage| {
            let text = &bot.message.text;
            text.starts_with(&head) && text.contains(&id)
        };
        match self.drop_dot_notices(&coordinator_id(&track.project), unwanted) {
            Ok(0) => {}
            Ok(_) => lock(&self.track_leftovers).unmark_told(&track.id),
            Err(error) => {
                eprintln!(
                    "deck-service: {} の残った Track の知らせを取り消せない: {error}",
                    track.id
                );
            }
        }
    }

    /// 今、残った Track を知らせてよいか。bot が動いていて、切り替えの途中でなく、起動してから GitHub の作業を
    /// 取得できているか、[`FETCH_WAIT_SECS`] 秒待ったとき。
    fn may_tell_leftovers(&self) -> bool {
        let fetched = lock(&self.inner).sources[0].last_success_at.is_some();
        let started = lock(&self.track_leftovers).started;
        let waited = started.is_some_and(|at| at.secs_until(self.clock.now()) >= FETCH_WAIT_SECS);
        (fetched || waited) && self.bot_running() && !self.draining()
    }

    /// 覚えを今の状態に合わせ、知らせる時が来た Track を返す。
    fn due_leftovers<'s>(&self, state: &'s StoredState) -> Vec<&'s Track> {
        // 覚えのロックを持ったまま、ほかのロックを取らないように、先に読む。
        let removed = self.unused_projects(state);
        let mut elsewhere: HashSet<TrackId> = state
            .tracks
            .iter()
            .filter(|track| {
                let id = &track.id;
                removed.contains(&track.project)
                    || self.cloud_thread(id).is_some()
                    || self.track_stopped(id)
                    || lock(&self.start_queue).contains(id)
            })
            .map(|track| track.id.clone())
            .collect();
        elsewhere.extend(self.startable_todo(state));
        let background = self.background_in_slots();
        let outside = Outside {
            elsewhere: &elsewhere,
            background: &background,
        };
        lock(&self.track_leftovers).update(state, &outside, self.clock.now())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::service::quoted::TRICKY;
    use deck_api::{
        AgentSession, AutoStart, BindingTarget, Freshness, HostId, LinkOrigin, OwnedProcess, PrRef,
        ProjectId, Provider, RepoRef, Tag, TrackLink, WorkBinding, WorkRef,
    };

    fn at(offset: i64) -> Timestamp {
        Timestamp::from_unix_secs(1_796_117_400 + offset).unwrap()
    }

    fn item(number: u32) -> GitHubItem {
        let repo = RepoRef {
            owner: "o".into(),
            name: "r".into(),
        };
        GitHubItem::new(repo, IssueNumber(number))
    }

    fn auto(item: TrackItem) -> TrackLink {
        TrackLink {
            item,
            origin: LinkOrigin::Auto,
        }
    }

    fn work(issue: u32, column: Column, pr: Option<(u32, PrState)>) -> WorkSummary {
        WorkSummary {
            outside_author: None,
            triage: None,
            work: WorkRef {
                project: ProjectId("p".into()),
                repo: item(issue).repo().clone(),
                issue: IssueNumber(issue),
            },
            title: "W".into(),
            column,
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

    fn session(state: SessionState) -> AgentSession {
        AgentSession {
            id: SessionId("s".into()),
            provider: Provider::ClaudeCode,
            role: Some(SessionRole::Work),
            ownership: Ownership::Owned(OwnedProcess { pid: 1 }),
            state,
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
        }
    }

    /// PR #10 を merge したあと、Issue #1 が開いたまま残った Track `t`。作業のセッションは待機。
    fn left() -> StoredState {
        let track = Track {
            id: TrackId("t".into()),
            project: ProjectId("p".into()),
            title: "段のある作業".into(),
            column: Column::Preview,
            priority: None,
            tags: vec![],
            links: vec![
                auto(TrackItem::Issue(item(1))),
                auto(TrackItem::Pr(item(10))),
            ],
            created_at: at(0),
            updated_at: at(0),
            archived_at: None,
            after: vec![],
            auto_start: None,
            lanes: vec!["tracks".into()],
            model: None,
        };
        StoredState {
            bindings: vec![WorkBinding {
                target: BindingTarget::Track(track.id.clone()),
                session: SessionId("s".into()),
            }],
            tracks: vec![track],
            works: vec![work(1, Column::Todo, Some((10, PrState::Merged)))],
            sessions: vec![session(SessionState::Idle)],
            ..StoredState::default()
        }
    }

    /// `secs` の時点の1回で、知らせる時が来た Track の数。
    fn due(memory: &mut TrackLeftovers, state: &StoredState, secs: i64) -> usize {
        let outside = Outside {
            elsewhere: &HashSet::new(),
            background: &HashSet::new(),
        };
        memory.update(state, &outside, at(secs)).len()
    }

    /// 30分続いたら知らせるか。
    fn told_after_half_an_hour(state: &StoredState) -> bool {
        let mut memory = TrackLeftovers::default();
        assert_eq!(due(&mut memory, state, 0), 0);
        due(&mut memory, state, LEFTOVER_SECS) == 1
    }

    #[test]
    fn only_a_quiet_track_with_a_merged_pr_and_an_open_issue_is_left() {
        assert!(told_after_half_an_hour(&left()));
        let with = |change: &dyn Fn(&mut StoredState)| {
            let mut state = left();
            change(&mut state);
            told_after_half_an_hour(&state)
        };
        assert!(with(&|s| s.tracks[0].column = Column::Todo));
        assert!(with(&|s| s.sessions[0].state = SessionState::Failed));
        // 前の段の PR は取得に出なくなり、状態が分からない。
        assert!(with(&|s| s.tracks[0]
            .links
            .push(auto(TrackItem::Pr(item(9))))));
        // 止まりの見張りは、状態の分からない PR があると作業中の Track を見ない。
        assert!(with(&|s| {
            s.tracks[0].column = Column::InProgress;
            s.tracks[0].links.push(auto(TrackItem::Pr(item(9))));
        }));
        // 閉じた Issue と開いた Issue をつないでいる。
        assert!(with(&|s| {
            s.works = vec![
                work(1, Column::Done, Some((10, PrState::Merged))),
                work(2, Column::Todo, None),
            ];
            s.tracks[0].links.push(auto(TrackItem::Issue(item(2))));
        }));

        for column in [Column::Idea, Column::InProgress, Column::Done] {
            assert!(!with(&|s| s.tracks[0].column = column), "{column:?}");
        }
        assert!(!with(&|s| s.tracks[0].archived_at = Some(at(0))));
        assert!(!with(
            &|s| s.tracks[0].tags = vec![Tag("done:manual".into())]
        ));
        assert!(!with(&|s| s.tracks[0].auto_start = Some(AutoStart {
            prompt: None,
            started: None,
        })));
        for pr in [PrState::Open, PrState::Draft, PrState::Closed] {
            assert!(!with(
                &|s| s.works[0] = work(1, Column::Todo, Some((10, pr)))
            ));
        }
        // 別の Issue の作業として、開いた PR がある。
        assert!(!with(&|s| {
            s.works
                .push(work(2, Column::Todo, Some((11, PrState::Open))));
            s.tracks[0].links.push(auto(TrackItem::Pr(item(11))));
        }));
        assert!(
            !with(&|s| s.works[0].column = Column::Done),
            "Issue が閉じた"
        );
        for state in [
            SessionState::Working,
            SessionState::Queued,
            SessionState::WaitingPermission,
            SessionState::WaitingInput,
        ] {
            assert!(!with(&|s| s.sessions[0].state = state), "{state:?}");
        }
    }

    #[test]
    fn work_outside_the_saved_state_keeps_the_track_waiting() {
        let state = left();
        let told = |elsewhere: &[&str], background: &[&str]| {
            let outside = Outside {
                elsewhere: &elsewhere.iter().map(|id| TrackId((*id).into())).collect(),
                background: &background
                    .iter()
                    .map(|id| SessionId((*id).into()))
                    .collect(),
            };
            let mut memory = TrackLeftovers::default();
            memory.update(&state, &outside, at(0));
            memory.update(&state, &outside, at(LEFTOVER_SECS)).len()
        };
        assert_eq!(told(&[], &[]), 1);
        assert_eq!(told(&["t"], &[]), 0, "ホストの空き待ちかクラウド");
        assert_eq!(told(&[], &["s"]), 0, "裏の作業");
    }

    #[test]
    fn the_half_hour_starts_over_when_the_work_moves() {
        let mut memory = TrackLeftovers::default();
        let quiet = left();
        let mut busy = left();
        busy.sessions[0].state = SessionState::Working;
        assert_eq!(due(&mut memory, &quiet, 0), 0);
        assert_eq!(due(&mut memory, &busy, 20 * 60), 0);
        assert_eq!(due(&mut memory, &quiet, 25 * 60), 0);
        assert_eq!(due(&mut memory, &quiet, 50 * 60), 0);
        assert_eq!(due(&mut memory, &quiet, 55 * 60), 1);
        // 送れないあいだ（bot がいない、停止中）は、次の回にも返す。
        assert_eq!(due(&mut memory, &quiet, 56 * 60), 1);
    }

    #[test]
    fn a_told_track_is_told_again_only_after_a_new_session_or_pr() {
        let dir = tempfile::tempdir().unwrap();
        let mut memory = TrackLeftovers::open(dir.path());
        let mut state = left();
        due(&mut memory, &state, 0);
        assert_eq!(due(&mut memory, &state, LEFTOVER_SECS), 1);
        memory.mark_told(&TrackId("t".into()), at(LEFTOVER_SECS));

        // 覚えはファイルに残り、起こし直しても、列を行き来しても繰り返さない。
        let mut memory = TrackLeftovers::open(dir.path());
        assert_eq!(due(&mut memory, &state, 2 * LEFTOVER_SECS), 0);
        state.tracks[0].column = Column::InProgress;
        assert_eq!(due(&mut memory, &state, 3 * LEFTOVER_SECS), 0);
        state.tracks[0].column = Column::Preview;
        assert_eq!(due(&mut memory, &state, 4 * LEFTOVER_SECS), 0);
        assert_eq!(due(&mut memory, &state, 9 * LEFTOVER_SECS), 0);

        // 次の段の作業が始まって終わった。
        let mut next = session(SessionState::Done);
        next.id = SessionId("s2".into());
        state.sessions.push(next);
        state.bindings.push(WorkBinding {
            target: BindingTarget::Track(TrackId("t".into())),
            session: SessionId("s2".into()),
        });
        assert_eq!(due(&mut memory, &state, 10 * LEFTOVER_SECS), 0);
        assert_eq!(due(&mut memory, &state, 11 * LEFTOVER_SECS), 1);
        memory.mark_told(&TrackId("t".into()), at(11 * LEFTOVER_SECS));

        // Done に入った Track の覚えは捨てる。
        state.tracks[0].column = Column::Done;
        due(&mut memory, &state, 12 * LEFTOVER_SECS);
        assert!(memory.tracks.is_empty());
    }

    #[test]
    fn the_notice_says_what_was_merged_and_which_lanes_are_held() {
        let state = left();
        let text = notice_text(&state.tracks[0], &state);
        for part in [
            "PR #10",
            "Issue #1",
            "Track t",
            "区画（tracks）",
            "move_track",
        ] {
            assert!(text.contains(part), "{part}: {text}");
        }
        // 作業を始めていない Track は、区画を持っていない。
        let mut unbound = left();
        unbound.bindings.clear();
        let text = notice_text(&unbound.tracks[0], &unbound);
        assert!(!text.contains("区画（"), "{text}");
        // 題の中のかっこと改行では、囲みを閉じられない（#1659）。
        let (tricky, shown) = TRICKY;
        unbound.tracks[0].title = tricky.into();
        let text = notice_text(&unbound.tracks[0], &unbound);
        assert!(
            text.contains(&format!("「{shown}」（Track t）は、")),
            "{text}"
        );
    }
}
