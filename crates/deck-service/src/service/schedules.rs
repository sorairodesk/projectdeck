//! 決めた時刻や出来事（[`events`]）で、Idea の Track を1つ作る「予定」（#843）。使い方と決まりは `docs/schedules.md`。
//!
//! - 予定の時刻が来ると、止める条件を見て、前の回の Track が終わっているかを見て、確かめのコマンドを
//!   動かし（[`check`]）、何か出れば Track を1つ作って、スレッドに頼みの文と出力を書く。ここまで AI は
//!   使わない。そのあと、頼んであれば（`wake_bot`）bot に下調べを1通頼む（[`Service::wake_bot`]）。Todo に
//!   上げるのは利用者だけ。
//! - 残す先は `<data_dir>/schedules.json`（[`file`]）。読むのは起動のときだけで、あとはメモリが正。
//! - **先に保存し、それから行う。** 回の途中の段（[`Stage`]）を残し、作るものは段と一緒に丸ごと持つので、
//!   途中で落ちても、同じ鍵と中身でやり直して二度作らない。bot への1通だけは、入れたか分からなければ
//!   送り直さない（AI を二度使わないため）。
//! - 予定を書けるのは、Deck の画面を開いている人だけ（`http/schedules.rs`）。bot の道具（`mcp.rs`）と
//!   クラウドの窓口には、予定もコマンドも出さない。
//!
//! # ロック
//!
//! 予定は自分だけの `Mutex` で持ち、持ったままほかのロックを取らない（ほかを持ったまま取るのはよい）。
//! コマンドを待つ間と、Track や投稿を作る間も持たない。

mod check;
mod clock;
mod events;
mod file;

use std::collections::{HashMap, HashSet};
use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::sync::atomic::Ordering;
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

use deck_api::*;
use deck_sources::BranchCi;
use deck_store::{QueueTarget, StoreError, StoredState};

use super::attention_stale::unneeded;
use super::merge_queue::notices::{clip, data_block};
use super::quoted::quoted;
use super::tracks::MILESTONE_AUTHOR;
use super::{
    Service, api_error, conflict, draining_refusal, internal, invalid, lock, new_id, not_found,
    shown_message,
};
use crate::coordinator::coordinator_id;
use check::{Checked, End};
use clock::LocalMinute;
use events::Event;
pub(super) use file::SCHEDULES_FILE;
use file::{Current, Entry, Home, Item, Saved, Stage, VERSION, Wake};

/// 失敗が続いていることを知らせる判断待ちの ID の頭（`schedule-failed:<予定>:<時刻>`）。
pub(super) const FAILED_PREFIX: &str = "schedule-failed:";
/// 続けて何回失敗したら知らせるか。週に1回の予定で気づくのが遅れないよう、少なくする。
const FAILURES_TO_TELL: u32 = 2;
/// 済んだ回がこれより先にあれば、時計が狂っていた跡とみなす（時間帯の変更では起きない長さ）。
const SKEW_HOURS: i64 = 48;
/// 時計の跡を直すまでと、一時の失敗をあきらめるまでの長さ。
const PATIENCE: Duration = Duration::from_secs(10 * 60);
/// 記録に残す説明の長さ（文字）。
const NOTE_CHARS: usize = 300;
/// そのうち、標準エラーの終わりに使う長さ。わけの文と合わせて [`NOTE_CHARS`] に収める。
const STDERR_NOTE_CHARS: usize = 220;

const NO_TOKEN: &str =
    "この Deck には API のトークンがないので、予定は使えない（設定の api_token_file）";

/// bot への知らせの頭。dot の指示（`deck-agent` の `dot.rs`）と同じ言葉にする。
const SCHEDULE_NOTICE: &str = "［Deck からの予定の知らせ］";
/// 既定のログインの今のブロックで、使った量が、直近でいちばん使ったブロックのこの割合に届いたら、
/// bot を起こすのを待つ。
const BLOCK_USED_PERCENT: i64 = 90;
/// 利用枠を測った結果を使い回す長さ。測るには、費用の台帳と会話の記録を数える。
const ROOM_KEPT: Duration = Duration::from_secs(5 * 60);

/// 続いている長さを、時計の狂いに引きずられないよう `Instant` で測る。
#[derive(Debug, Default)]
struct Patience(HashMap<String, Instant>);

impl Patience {
    /// `key` のことが [`PATIENCE`] より長く続いているか。
    fn over(&mut self, key: &str, now: Instant) -> bool {
        let since = *self.0.entry(key.to_owned()).or_insert(now);
        now.saturating_duration_since(since) >= PATIENCE
    }

    fn forget(&mut self, key: &str) {
        self.0.remove(key);
    }
}

struct State {
    saved: Saved,
    /// ファイルを読めなかった理由。あれば書き込みを断る。
    broken: Option<String>,
    /// 最後の書き込みに失敗した理由。
    error: Option<String>,
    /// 確かめのコマンドが動いている（全部の予定を通して1つだけ）。
    checking: bool,
    /// 確かめを始めてから終わりを書くまでの、このプロセスが進めている回。
    alive: HashSet<String>,
    /// bot への1通を順番待ちに入れている回。
    waking: HashSet<String>,
    /// 出来事の予定のために CI を読んだブランチ。
    branches: HashMap<events::Branch, events::Read>,
    /// 企画の bot を起こすのを待つ理由（[`Service::wake_waits`]）と、測った時。
    room: HashMap<ProjectId, (Instant, Option<String>)>,
    skewed: Patience,
    stuck: Patience,
}

/// 予定の一覧と、その置き場所。
pub(crate) struct Schedules {
    path: PathBuf,
    here: Home,
    /// ブランチの CI を読む相手（[`Service::enable_branch_ci`]）。
    ci: OnceLock<Arc<dyn BranchCi>>,
    state: Mutex<State>,
}

impl Schedules {
    pub(super) fn open(path: PathBuf, host_id: HostId) -> Self {
        let dir = path.parent().unwrap_or(Path::new("."));
        let data_dir = dir.canonicalize().unwrap_or_else(|_| dir.to_path_buf());
        let (saved, broken) = match file::read(&path) {
            Ok(saved) => (saved, None),
            Err(why) => {
                eprintln!("deck-service: {why}");
                (Saved::default(), Some(why))
            }
        };
        let schedules = Self {
            path,
            here: Home {
                data_dir: data_dir.display().to_string(),
                host_id,
            },
            ci: OnceLock::new(),
            state: Mutex::new(State {
                saved,
                broken,
                error: None,
                checking: false,
                alive: HashSet::new(),
                waking: HashSet::new(),
                branches: HashMap::new(),
                room: HashMap::new(),
                skewed: Patience::default(),
                stuck: Patience::default(),
            }),
        };
        if schedules.moved(&schedules.saved()) {
            eprintln!(
                "deck-service: 予定は別の場所の Deck から写したものなので、画面で認めるまで動かさない"
            );
        }
        schedules
    }

    fn saved(&self) -> Saved {
        lock(&self.state).saved.clone()
    }

    fn moved(&self, saved: &Saved) -> bool {
        saved.home.as_ref().is_some_and(|home| *home != self.here)
    }

    /// 変えて保存する。保存できなければ、メモリも変えない。
    fn update<T>(
        &self,
        change: impl FnOnce(&mut Saved) -> Result<T, ApiError>,
    ) -> Result<T, ApiError> {
        let mut state = lock(&self.state);
        if let Some(broken) = &state.broken {
            return Err(conflict(broken.clone()));
        }
        let mut next = state.saved.clone();
        let value = change(&mut next)?;
        if next == state.saved {
            return Ok(value);
        }
        next.version = next.version.max(VERSION);
        next.home.get_or_insert_with(|| self.here.clone());
        match file::write(&self.path, &next) {
            Ok(()) => {
                state.saved = next;
                state.error = None;
                Ok(value)
            }
            Err(why) => {
                eprintln!("deck-service: {why}");
                state.error = Some(why.clone());
                Err(internal(why))
            }
        }
    }

    /// 動いている回が `run` のままなら変える。利用者が予定を変えて回がなくなっていれば `false`。
    fn update_run(&self, id: &str, run: &str, change: impl FnOnce(&mut Entry)) -> bool {
        self.update(|saved| {
            let entry = saved.entry_mut(id).filter(|entry| running(entry, run));
            change(entry.ok_or_else(|| not_found("動いている回"))?);
            Ok(())
        })
        .is_ok()
    }

    fn is_running(&self, id: &str, run: &str) -> bool {
        lock(&self.state)
            .saved
            .entry(id)
            .is_some_and(|entry| running(entry, run))
    }
}

/// 写しを取ってから、利用者が変えても、ほかのスレッドが回を始めてもいないか。
fn unchanged(copy: &Entry, now: &Entry) -> bool {
    now.generation == copy.generation && now.current.is_none()
}

fn running(entry: &Entry, run: &str) -> bool {
    entry
        .current
        .as_ref()
        .is_some_and(|current| current.run == run)
}

/// 確かめのコマンドを動かす枠。放すと空く。
struct CheckSlot(Arc<Service>);

impl CheckSlot {
    fn take(service: &Arc<Service>) -> Option<Self> {
        let mut state = lock(&service.schedules.state);
        let free = !std::mem::replace(&mut state.checking, true);
        free.then(|| Self(service.clone()))
    }
}

impl Drop for CheckSlot {
    fn drop(&mut self) {
        lock(&self.0.schedules.state).checking = false;
    }
}

/// 進めている回の印。終わりを書けずに放したら、次の10秒の回が、その回を捨てて最初から始める。
struct Alive(Arc<Service>, String);

impl Alive {
    fn new(service: &Arc<Service>, run: &str) -> Self {
        lock(&service.schedules.state).alive.insert(run.to_owned());
        Self(service.clone(), run.to_owned())
    }
}

impl Drop for Alive {
    fn drop(&mut self) {
        lock(&self.0.schedules.state).alive.remove(&self.1);
    }
}

/// bot への1通を順番待ちに入れている印。10秒の回と確かめのスレッドが同時に進めても、片方だけが入れる。
struct Waking<'a>(&'a Schedules, &'a str);

impl<'a> Waking<'a> {
    fn take(schedules: &'a Schedules, run: &'a str) -> Option<Self> {
        let first = lock(&schedules.state).waking.insert(run.to_owned());
        // `then_some` だと、取れなかったときも作って捨て、ほかのスレッドの印を消す。
        first.then(|| Self(schedules, run))
    }
}

impl Drop for Waking<'_> {
    fn drop(&mut self) {
        lock(&self.0.state).waking.remove(self.1);
    }
}

/// 1回の終わり。
struct Ended {
    outcome: ScheduleOutcome,
    note: Option<String>,
    /// bot に下調べを頼んだか。
    asked_bot: bool,
}

impl Ended {
    fn new(outcome: ScheduleOutcome, note: Option<String>) -> Self {
        Self {
            outcome,
            note,
            asked_bot: false,
        }
    }
}

// ---- 画面からの操作 ----

impl Service {
    /// 企画の予定の一覧。`read_only` は、この要求の相手が予定を書けない理由（人の画面なら `None`）。
    /// 人の画面でなければ、秘密を含みうるコマンドを返さない。
    pub(crate) fn schedules(
        &self,
        project: &ProjectId,
        read_only: Option<String>,
    ) -> Result<ScheduleList, ApiError> {
        let state = lock(&self.inner).store.state()?;
        let projects = self.schedule_projects(&state);
        let (saved, error) = {
            let kept = lock(&self.schedules.state);
            let error = kept.broken.clone().or_else(|| kept.error.clone());
            (kept.saved.clone(), error)
        };
        // 設定から外した企画に残った予定も、見て消せるようにする。
        let known = projects
            .iter()
            .chain(&state.projects)
            .any(|p| &p.id == project)
            || saved.entries().any(|entry| &entry.project == project);
        if !known {
            return Err(not_found(format!("企画 {project}")));
        }
        let (now, zone) = clock::local(self.clock.now());
        let schedules = saved
            .entries()
            .filter(|entry| &entry.project == project)
            .map(|entry| Schedule {
                id: entry.id.clone(),
                generation: entry.generation,
                name: entry.name.clone(),
                enabled: entry.enabled,
                trigger: entry.trigger.clone(),
                title: entry.title.clone(),
                body: entry.body.clone(),
                repo: entry.repo.clone(),
                check: entry.check.clone().filter(|_| read_only.is_none()),
                has_check: entry.check.is_some(),
                check_changed_at: entry.check_changed_at,
                wake_bot: entry.wake_bot,
                next: clock::next(&entry.trigger, now)
                    .filter(|_| entry.enabled)
                    .map(|slot| slot.to_string()),
                waiting: self.schedule_waits(entry, &saved, &state, &projects),
                running: entry.current.is_some(),
                last_track: entry.last_track.clone(),
                runs: entry.runs.iter().rev().cloned().collect(),
            })
            .collect();
        let unknown = saved
            .schedules
            .iter()
            .filter_map(|item| match item {
                Item::Unknown(value) if value["project"] == project.0.as_str() => {
                    Some(UnknownSchedule {
                        id: value["id"].as_str().map(Into::into),
                        name: value["name"].as_str().map(Into::into),
                    })
                }
                _ => None,
            })
            .collect();
        Ok(ScheduleList {
            project: project.clone(),
            schedules,
            unknown,
            stopped: saved.stopped(project),
            moved: self.schedules.moved(&saved),
            now: now.to_string(),
            zone,
            branch: self.queue_branch(project, &projects),
            read_only,
            error: error.map(|why| shown_message(&why)),
        })
    }

    /// 企画のリポジトリのうち、マージキューが merge する先のブランチ。画面が、CI を見るブランチの最初の値にする。
    fn queue_branch(&self, project: &ProjectId, projects: &[ProjectSummary]) -> Option<String> {
        let project = projects.iter().find(|p| &p.id == project)?;
        let queue = self.merge_queue.get()?;
        let found = queue
            .repos
            .iter()
            .find(|queue| has_repo(project, &queue.repo));
        found.map(|queue| queue.base.clone())
    }

    /// 作る・直す。
    pub(crate) fn set_schedule(&self, request: SetScheduleRequest) -> Result<(), ApiError> {
        let request = self.checked_schedule(request)?;
        let now = self.clock.now();
        let (local, _) = clock::local(now);
        self.schedules.update(|saved| {
            let same_name = saved.entries().any(|entry| {
                entry.project == request.project
                    && entry.name == request.name
                    && Some(&entry.id) != request.id.as_ref()
            });
            if same_name {
                return Err(conflict(format!(
                    "「{}」という予定がもうある",
                    request.name
                )));
            }
            match &request.id {
                Some(id) => change_entry(saved, id, &request, now, local),
                None => add_entry(saved, &request, now, local),
            }
        })
    }

    /// 要求の形を確かめ、前後の空白を除く。
    fn checked_schedule(
        &self,
        mut request: SetScheduleRequest,
    ) -> Result<SetScheduleRequest, ApiError> {
        request.name = one_line(&request.name, "名前", SCHEDULE_NAME_CHARS)?;
        request.title = one_line(&request.title, "Track の題", SCHEDULE_TITLE_CHARS)?;
        request.body = request.body.trim().to_owned();
        if request.body.chars().count() > SCHEDULE_BODY_CHARS {
            return Err(invalid(format!(
                "頼みの文は {SCHEDULE_BODY_CHARS} 字までにする"
            )));
        }
        clock::check(&request.trigger).map_err(invalid)?;
        if let ScheduleTrigger::BranchRed { branch, ignore } = &mut request.trigger {
            *branch = branch.trim().to_owned();
            for name in ignore {
                *name = name.trim().to_owned();
            }
        }
        events::check(&request.trigger, request.repo.as_ref()).map_err(invalid)?;
        // リポジトリが企画から外れた予定も、止めることはできるようにする。
        let stops = request.id.is_some() && !request.enabled;
        if let Some(check) = &mut request.check {
            check.command = check.command.trim().to_owned();
            if check.command.is_empty() || check.command.contains('\0') {
                return Err(invalid("確かめのコマンドが空か、使えない文字がある"));
            }
            if check.command.chars().count() > SCHEDULE_COMMAND_CHARS {
                return Err(invalid(format!(
                    "確かめのコマンドは {SCHEDULE_COMMAND_CHARS} 字までにする"
                )));
            }
            if !SCHEDULE_CHECK_SECS.contains(&check.timeout_secs) {
                return Err(invalid(format!(
                    "確かめの上限の時間は {}〜{} 秒にする",
                    SCHEDULE_CHECK_SECS.start(),
                    SCHEDULE_CHECK_SECS.end()
                )));
            }
        }
        let state = lock(&self.inner).store.state()?;
        let projects = self.schedule_projects(&state);
        let project = projects
            .iter()
            .find(|p| p.id == request.project)
            .ok_or_else(|| not_found(format!("企画 {}", request.project)))?;
        if let Some(repo) = &request.repo
            && !has_repo(project, repo)
            && !stops
        {
            return Err(invalid(format!(
                "{}/{} はこの企画のリポジトリではない",
                repo.owner, repo.name
            )));
        }
        Ok(request)
    }

    /// 消す。作った Track は残す。
    pub(crate) fn remove_schedule(&self, target: &ScheduleRef) -> Result<(), ApiError> {
        self.schedules.update(|saved| {
            let before = saved.schedules.len();
            saved.schedules.retain(|item| match item {
                Item::Known(entry) => entry.id != target.id || entry.project != target.project,
                Item::Unknown(value) => {
                    value["id"] != target.id.as_str()
                        || value["project"] != target.project.0.as_str()
                }
            });
            if saved.schedules.len() == before {
                return Err(not_found("予定"));
            }
            Ok(())
        })?;
        self.settle_schedule_alerts();
        Ok(())
    }

    /// 企画の予定を全部止める・解く。止めていた間の回は、解いても動かさない。
    pub(crate) fn stop_schedules(&self, request: &StopSchedulesRequest) -> Result<(), ApiError> {
        let now = self.clock.now();
        let (local, _) = clock::local(now);
        self.schedules.update(|saved| {
            if saved.stopped(&request.project) == request.stopped {
                return Ok(());
            }
            if request.stopped {
                saved.stopped_projects.push(request.project.clone());
            } else {
                saved.stopped_projects.retain(|id| id != &request.project);
            }
            for entry in saved.entries_mut().filter(|e| e.project == request.project) {
                cancel(entry, now);
                if !request.stopped {
                    entry.base = local;
                    events::start_over(entry);
                }
            }
            Ok(())
        })
    }

    /// 別の場所から写した予定を、この Deck で動かす。写す前の回と、途中だった回は動かさない。
    pub(crate) fn accept_schedules(&self) -> Result<(), ApiError> {
        let (local, _) = clock::local(self.clock.now());
        self.schedules.update(|saved| {
            // 古い画面からもう一度押されても、動いている回と待っている回を捨てない。
            if !self.schedules.moved(saved) {
                return Ok(());
            }
            saved.home = Some(self.schedules.here.clone());
            for entry in saved.entries_mut() {
                entry.base = local;
                entry.watch = None;
                entry.current = None;
            }
            Ok(())
        })
    }

    /// 保存した予定のコマンドを、その場で1回動かす。利用者が押すものなので、bot の停止中とおやすみの間も
    /// 使える。Track も記録も作らない。
    pub(crate) fn try_schedule(
        self: &Arc<Self>,
        target: &ScheduleRef,
    ) -> Result<ScheduleTest, ApiError> {
        let saved = self.schedules.saved();
        let entry = saved
            .entry(&target.id)
            .filter(|entry| entry.project == target.project)
            .ok_or_else(|| not_found("予定"))?;
        let check = entry
            .check
            .as_ref()
            .ok_or_else(|| invalid("この予定には確かめのコマンドがない"))?;
        if self.schedules_halted() {
            return Err(draining_refusal());
        }
        let _slot = CheckSlot::take(self)
            .ok_or_else(|| conflict("ほかの確かめのコマンドが動いている。終わってから試す"))?;
        let waiting = entry.watch.as_ref().map(|watch| watch.pending.clone());
        let events = waiting.unwrap_or_default();
        let checked = self.run_check(entry, check, &events, &|| self.schedules_halted());
        let (result, note) = match checked.end {
            End::Found => (ScheduleTestResult::Found, None),
            End::Nothing => (ScheduleTestResult::Nothing, None),
            End::Failed(why) => (ScheduleTestResult::Failed, Some(why)),
            End::Stopped => return Err(draining_refusal()),
        };
        if result != ScheduleTestResult::Failed {
            // 直ったので、失敗した出来事をすぐやり直す。
            let _ = self.schedules.update(|saved| {
                let now = saved.entry_mut(&entry.id);
                if let Some(watch) = now
                    .filter(|now| now.generation == entry.generation)
                    .and_then(|now| now.watch.as_mut())
                {
                    watch.retry_at = None;
                }
                Ok(())
            });
        }
        Ok(ScheduleTest {
            result,
            note,
            stdout: checked.stdout,
            stderr: checked.stderr,
            secs: checked.secs,
        })
    }
}

fn one_line(text: &str, what: &str, max: usize) -> Result<String, ApiError> {
    let text = text.trim();
    if text.is_empty() || text.chars().any(char::is_control) {
        return Err(invalid(format!(
            "{what}が空か、改行などの使えない文字がある"
        )));
    }
    if text.chars().count() > max {
        return Err(invalid(format!("{what}は {max} 字までにする")));
    }
    Ok(text.to_owned())
}

fn timed(trigger: &ScheduleTrigger) -> bool {
    matches!(
        trigger,
        ScheduleTrigger::Daily { .. }
            | ScheduleTrigger::Weekly { .. }
            | ScheduleTrigger::Monthly { .. }
    )
}

fn has_repo(project: &ProjectSummary, repo: &RepoRef) -> bool {
    project.repos.iter().any(|known| {
        known.owner.eq_ignore_ascii_case(&repo.owner) && known.name.eq_ignore_ascii_case(&repo.name)
    })
}

/// 確かめの途中の回をやめる。Track を作り始めた回は、最後まで進める。
fn cancel(entry: &mut Entry, now: Timestamp) {
    let checking = |current: &mut Current| current.stage == Stage::Checking;
    if let Some(current) = entry.current.take_if(checking) {
        entry.log(ScheduleRun {
            at: now,
            slot: current.slot.map(|slot| slot.to_string()),
            merged: current.merged,
            outcome: ScheduleOutcome::Cancelled,
            note: Some("動いている間に、予定が変わった".into()),
            track: None,
            check_secs: None,
            asked_bot: false,
        });
    }
}

fn add_entry(
    saved: &mut Saved,
    request: &SetScheduleRequest,
    now: Timestamp,
    local: LocalMinute,
) -> Result<(), ApiError> {
    let of_project = saved.entries().filter(|e| e.project == request.project);
    if of_project.count() >= SCHEDULES_PER_PROJECT || saved.schedules.len() >= SCHEDULES_MAX {
        return Err(conflict(format!(
            "予定は企画ごとに {SCHEDULES_PER_PROJECT} 件、全部で {SCHEDULES_MAX} 件まで"
        )));
    }
    saved.schedules.push(Item::Known(Box::new(Entry {
        id: random_id("sc", now),
        project: request.project.clone(),
        name: request.name.clone(),
        enabled: request.enabled,
        trigger: request.trigger.clone(),
        title: request.title.clone(),
        body: request.body.clone(),
        repo: request.repo.clone(),
        check: request.check.clone(),
        check_changed_at: request.check.is_some().then_some(now),
        wake_bot: request.wake_bot,
        generation: 1,
        created_at: now,
        updated_at: now,
        base: local,
        current: None,
        last_track: None,
        watch: None,
        failures: 0,
        alert: None,
        runs: Vec::new(),
        extra: Default::default(),
    })));
    Ok(())
}

fn change_entry(
    saved: &mut Saved,
    id: &str,
    request: &SetScheduleRequest,
    now: Timestamp,
    local: LocalMinute,
) -> Result<(), ApiError> {
    let entry = saved
        .entry_mut(id)
        .filter(|entry| entry.project == request.project)
        .ok_or_else(|| not_found("予定"))?;
    if request.generation != Some(entry.generation) {
        return Err(conflict("ほかの画面で予定が変わった。読み直してから直す"));
    }
    cancel(entry, now);
    // 自分で止めていた間と、前の時刻の回は動かさない。
    if entry.trigger != request.trigger || (request.enabled && !entry.enabled) {
        entry.base = local;
        events::start_over(entry);
    }
    if entry.repo != request.repo {
        events::start_over(entry);
    }
    if let Some(watch) = &mut entry.watch {
        watch.retry_at = None;
    }
    if entry.check != request.check {
        entry.check_changed_at = Some(now);
    }
    if entry.check != request.check || !request.enabled {
        entry.failures = 0;
        entry.alert = None;
    }
    entry.name.clone_from(&request.name);
    entry.enabled = request.enabled;
    entry.trigger = request.trigger.clone();
    entry.title.clone_from(&request.title);
    entry.body.clone_from(&request.body);
    entry.repo.clone_from(&request.repo);
    entry.check.clone_from(&request.check);
    entry.wake_bot = request.wake_bot;
    entry.generation += 1;
    entry.updated_at = now;
    Ok(())
}

fn random_id(prefix: &str, now: Timestamp) -> String {
    use std::hash::{BuildHasher, RandomState};
    new_id(prefix, now, RandomState::new().hash_one(prefix))
}

// ---- 定期の処理 ----

impl Service {
    /// 終わる途中か、版の切り替えのドレインの間。新しいことを始めない。
    fn schedules_halted(&self) -> bool {
        self.stopping.load(Ordering::SeqCst) || self.draining()
    }

    /// 今、回を進めてよいか。だめなら段を残して待つ。
    fn schedules_may_run(&self) -> bool {
        !self.schedules_halted() && self.bot_running() && !self.is_overnight()
    }

    /// 今の設定の企画。保存の企画には設定から外したものも残るので、設定を読めないときだけ使う。
    fn schedule_projects(&self, state: &StoredState) -> Vec<ProjectSummary> {
        match self.work_source.fetch_projects() {
            Ok(fetched) if fetched.problem.is_none() && !fetched.items.is_empty() => fetched.items,
            _ => {
                let removed = self.removed_projects();
                let known = state.projects.iter();
                known
                    .filter(|p| !removed.contains(&p.id))
                    .cloned()
                    .collect()
            }
        }
    }

    /// 時刻の来た予定を動かす。10秒ごとに呼ぶ。確かめのコマンドは別のスレッドで動かし、待たない。
    pub fn tick_schedules(self: &Arc<Self>) -> Result<(), StoreError> {
        let saved = self.schedules.saved();
        if saved.entries().next().is_none()
            || self.schedules.moved(&saved)
            || self.api_token().is_none()
        {
            return Ok(());
        }
        self.settle_schedule_alerts();
        self.forget_branches(&saved);
        if self.schedules_halted() {
            return Ok(());
        }
        let state = lock(&self.inner).store.state()?;
        let projects = self.schedule_projects(&state);
        // 待っている間に来た出来事も、ためておく。
        self.see_opened_prs(&state, &projects);
        if !self.schedules_may_run() {
            return Ok(());
        }
        for entry in saved.entries() {
            match &entry.current {
                Some(current) if current.stage == Stage::Checking => {
                    self.drop_lost_check(&entry.id, &current.run);
                }
                Some(_) => self.advance_schedule(&entry.id),
                None => {}
            }
        }
        // 途中の回を進めたので読み直す。予定が先（あとだと、覚えている Track が、読んだ Track の中にないことがある）。
        let saved = self.schedules.saved();
        let state = lock(&self.inner).store.state()?;
        let (now, _) = clock::local(self.clock.now());
        let mut due: Vec<(Option<LocalMinute>, &Entry)> = Vec::new();
        for entry in saved.entries().filter(|entry| entry.current.is_none()) {
            let mending = timed(&entry.trigger) && self.mend_schedule_clock(entry, now);
            if mending
                || !entry.enabled
                || saved.stopped(&entry.project)
                || left_out(entry, &projects).is_some()
            {
                continue;
            }
            if let Some(slot) = clock::latest(&entry.trigger, now).filter(|at| *at > entry.base) {
                due.push((Some(slot), entry));
            } else if !timed(&entry.trigger)
                && (entry.watch.as_ref()).is_some_and(|watch| watch.ready(self.clock.now()))
            {
                due.push((None, entry));
            }
        }
        due.sort_by_key(|(slot, _)| *slot);
        for (slot, entry) in due {
            match slot {
                Some(slot) => self.start_schedule(entry, slot, &state),
                // 前の Track が終わるまで、ためたまま待つ。
                None if unfinished_track(entry, &state).is_some() => {}
                None if self.wake_waits(entry).is_some() => {}
                None => {
                    let events = (entry.watch.as_ref()).map(|watch| watch.pending.clone());
                    let events = events.unwrap_or_default();
                    let merged = u32::try_from(events.len()).unwrap_or(u32::MAX);
                    self.begin_schedule(entry, None, merged, events);
                }
            }
        }
        Ok(())
    }

    /// 終わりを書けなかった（ディスクがいっぱいなど）か、スレッドがなくなった確かめを捨てる。済んだことに
    /// していないので、また来た回として最初から始まる。
    fn drop_lost_check(&self, id: &str, run: &str) {
        if !lock(&self.schedules.state).alive.contains(run) {
            self.schedules.update_run(id, run, |entry| {
                if entry
                    .current
                    .as_ref()
                    .is_some_and(|now| now.stage == Stage::Checking)
                {
                    entry.current = None;
                }
            });
        }
    }

    /// 済んだ回が先の方にあれば、時計が狂っていた跡なので、続くようなら今に直す。直すかを待っている間は
    /// `true`。
    fn mend_schedule_clock(&self, entry: &Entry, now: LocalMinute) -> bool {
        let skewed = entry.base.ahead_of(now, SKEW_HOURS);
        let over = {
            let mut state = lock(&self.schedules.state);
            if skewed {
                state.skewed.over(&entry.id, Instant::now())
            } else {
                state.skewed.forget(&entry.id);
                false
            }
        };
        if over {
            eprintln!(
                "deck-service: 予定 {} の済んだ回が {} と先にあるので、時計の狂いとみて今に直す",
                entry.id, entry.base
            );
            let _ = self.schedules.update(|saved| {
                if let Some(entry) = saved.entry_mut(&entry.id) {
                    entry.base = entry.base.min(now);
                }
                Ok(())
            });
        }
        skewed
    }

    /// 来た回を始める。`entry` は一覧の写しなので、書くときに変わっていないかを確かめる。
    fn start_schedule(self: &Arc<Self>, entry: &Entry, slot: LocalMinute, state: &StoredState) {
        let merged = clock::count(&entry.trigger, entry.base, slot);
        let settled = |log: Option<ScheduleRun>| {
            let _ = self.schedules.update(|saved| {
                if let Some(entry) = saved
                    .entry_mut(&entry.id)
                    .filter(|now| unchanged(entry, now))
                {
                    entry.base = slot;
                    if let Some(log) = log {
                        entry.log(log);
                    }
                }
                Ok(())
            });
        };
        if entry.finished(slot) {
            return settled(None);
        }
        if self.wake_waits(entry).is_some() {
            return;
        }
        if let Some(track) = unfinished_track(entry, state) {
            return settled(Some(ScheduleRun {
                at: self.clock.now(),
                slot: Some(slot.to_string()),
                merged,
                outcome: ScheduleOutcome::Skipped,
                note: Some(format!("前の回の Track「{}」が終わっていない", track.title)),
                track: Some(track.id.clone()),
                check_secs: None,
                asked_bot: false,
            }));
        }
        self.begin_schedule(entry, Some(slot), merged, Vec::new());
    }

    /// 回を始める。確かめがあれば別のスレッドで動かし、なければすぐに Track を作る。
    fn begin_schedule(
        self: &Arc<Self>,
        entry: &Entry,
        slot: Option<LocalMinute>,
        merged: u32,
        events: Vec<Event>,
    ) {
        let run = random_id("sr", self.clock.now());
        let current = Current {
            run: run.clone(),
            stage: Stage::Checking,
            slot,
            merged,
            check_secs: None,
            title: String::new(),
            tag: String::new(),
            post: String::new(),
            track: None,
            events: events.clone(),
            wake: None,
        };
        let begin = || {
            let begun = self.schedules.update(|saved| {
                // 一覧の写しを取ったあとに、利用者が企画を止めたかもしれない。
                let stopped = saved.stopped(&entry.project);
                let entry = saved
                    .entry_mut(&entry.id)
                    .filter(|now| unchanged(entry, now) && !stopped);
                entry.ok_or_else(|| not_found("予定"))?.current = Some(current);
                Ok(())
            });
            begun.is_ok()
        };
        let alive = Alive::new(self, &run);
        let Some(check) = entry.check.clone() else {
            if begin() {
                self.make_schedule(&entry.id, &run, None);
            }
            return;
        };
        // ほかのコマンドが動いていれば、次の回に回す。
        let Some(held) = CheckSlot::take(self) else {
            return;
        };
        if !begin() {
            return;
        }
        let service = self.clone();
        let entry = entry.clone();
        let spawned = std::thread::Builder::new().spawn(move || {
            let _alive = alive;
            let stop = || {
                service.schedules_halted()
                    || !service.bot_running()
                    || !service.schedules.is_running(&entry.id, &run)
            };
            let checked = service.run_check(&entry, &check, &events, &stop);
            drop(held);
            service.finish_check(&entry.id, &run, checked);
        });
        if let Err(error) = spawned {
            eprintln!("deck-service: 予定の確かめを始められない（次の回にやり直す）: {error}");
        }
    }

    fn run_check(
        &self,
        entry: &Entry,
        check: &ScheduleCheck,
        events: &[Event],
        stop: &dyn Fn() -> bool,
    ) -> Checked {
        let mut env: Vec<(&str, OsString)> = vec![
            ("GH_PROMPT_DISABLED", "1".into()),
            ("GIT_TERMINAL_PROMPT", "0".into()),
            ("DECK_PROJECT", entry.project.0.clone().into()),
        ];
        env.extend(events::env(&entry.trigger, events));
        let accounts = self.gh_accounts.accounts();
        let repos = self.repos_of_project(&entry.project);
        let dir = match &entry.repo {
            Some(repo) => {
                env.push(("DECK_REPO", format!("{}/{}", repo.owner, repo.name).into()));
                accounts.config_dir(&repo.owner)
            }
            None => accounts.common_dir(repos.iter().map(|repo| repo.owner.as_str())),
        };
        if let Some(dir) = dir {
            env.push(("GH_CONFIG_DIR", dir.into()));
        }
        let timeout = Duration::from_secs(check.timeout_secs.into());
        check::run(&check.command, timeout, &env, stop)
    }

    /// コマンドの終わり方で、次に進める。
    fn finish_check(&self, id: &str, run: &str, checked: Checked) {
        let secs = Some(checked.secs);
        self.schedules.update_run(id, run, |entry| {
            if let Some(current) = &mut entry.current {
                current.check_secs = secs;
            }
        });
        match checked.end {
            // 済んだことにしないので、また動かせるようになったら最初から始まる。
            End::Stopped => {
                self.schedules
                    .update_run(id, run, |entry| entry.current = None);
            }
            End::Nothing => {
                self.end_schedule(id, run, Ended::new(ScheduleOutcome::Nothing, None));
            }
            End::Failed(why) => {
                let note = match checked.stderr.is_empty() {
                    true => why,
                    false => format!("{why}\n{}", check::tail(&checked.stderr, STDERR_NOTE_CHARS)),
                };
                self.fail_schedule(id, run, note);
            }
            End::Found => self.make_schedule(id, run, Some(&checked.stdout)),
        }
    }

    /// 作ると決めて、作るものを丸ごと保存し、進める。ここから後は、利用者が予定を直しても変えない。
    fn make_schedule(&self, id: &str, run: &str, output: Option<&str>) {
        let saved = self.schedules.saved();
        let Some(entry) = saved.entry(id) else {
            return;
        };
        // 確かめの間に止まったかもしれないので、もう一度見る。出力は古くなるので捨てる。
        if !self.schedules_may_run() || self.wake_waits(entry).is_some() {
            self.schedules
                .update_run(id, run, |entry| entry.current = None);
            return;
        }
        let repos = match &entry.repo {
            Some(repo) => vec![repo.clone()],
            None => self.repos_of_project(&entry.project),
        };
        let (now, _) = clock::local(self.clock.now());
        let mut gone = false;
        let made = self.schedules.update_run(id, run, |entry| {
            // 確かめの間に閉じた PR と、緑に戻った CI は外す。
            if let (Some(watch), Some(current)) = (&entry.watch, &mut entry.current)
                && !current.events.is_empty()
            {
                current.events = watch.still(&current.events);
                current.merged = u32::try_from(current.events.len()).unwrap_or(u32::MAX);
                gone = current.events.is_empty();
            }
            if gone {
                return;
            }
            let post = first_post(entry, output);
            let wake = entry.wake_bot.then(|| Wake {
                text: wake_text(entry, output),
                repos,
                message: None,
            });
            let Some(current) = &mut entry.current else {
                return;
            };
            if let Some(watch) = &mut entry.watch {
                watch.done(&current.events);
            }
            let slot = current.slot.unwrap_or(now);
            if current.slot.is_some() {
                entry.base = entry.base.max(slot);
            }
            current.stage = Stage::Making;
            current.title = format!("{}（{}）", entry.title, slot.month_day());
            current.tag = format!("定期：{}", entry.name);
            current.post = post;
            current.wake = wake;
        });
        if gone {
            let why = "作る前に、PR が閉じたか、CI が緑に戻った".to_owned();
            self.end_schedule(id, run, Ended::new(ScheduleOutcome::Nothing, Some(why)));
        } else if made {
            self.advance_schedule(id);
        }
    }

    /// 作り始めた回を、進められる所まで進める。途中で落ちたあとも、同じ鍵と中身でここを通る。
    fn advance_schedule(&self, id: &str) {
        while self.schedules_may_run() {
            let saved = self.schedules.saved();
            let Some((entry, current)) = saved
                .entry(id)
                .and_then(|entry| Some((entry, entry.current.as_ref()?)))
            else {
                return;
            };
            let run = current.run.as_str();
            let went_on = match current.stage {
                Stage::Checking => false,
                Stage::Making => match self.make_track(entry, current) {
                    Ok(track) => self.schedules.update_run(id, run, |entry| {
                        entry.last_track = Some(track.clone());
                        if let Some(current) = &mut entry.current {
                            current.stage = Stage::Posting;
                            current.track = Some(track);
                        }
                    }),
                    Err(error) => {
                        if self.schedule_gives_up(run, &error) {
                            let why = format!("Track を作れなかった: {}", error.message);
                            self.fail_schedule(id, run, why);
                        }
                        false
                    }
                },
                Stage::Posting => {
                    let note = match self.post_to_track(current) {
                        Ok(()) => None,
                        Err(error) if self.schedule_gives_up(run, &error) => {
                            Some(format!("スレッドに書けなかった: {}", error.message))
                        }
                        Err(_) => return,
                    };
                    self.wake_bot(entry, current, note);
                    false
                }
                // 前の実行が、1通を入れる前か後に落ちた。
                Stage::Waking => {
                    if let Some(_waking) = Waking::take(&self.schedules, run) {
                        self.settle_wake(id, current);
                    }
                    false
                }
            };
            if !went_on {
                return;
            }
        }
    }

    /// やり直しても直らない失敗か、[`PATIENCE`] より長く続いた失敗か。
    fn schedule_gives_up(&self, run: &str, error: &ApiError) -> bool {
        let lasting = matches!(
            error.kind,
            ApiErrorKind::NotFound | ApiErrorKind::Invalid | ApiErrorKind::Conflict
        );
        lasting || lock(&self.schedules.state).stuck.over(run, Instant::now())
    }

    fn make_track(&self, entry: &Entry, current: &Current) -> Result<TrackId, ApiError> {
        let state = lock(&self.inner).store.state()?;
        if let Some(why) = left_out(entry, &self.schedule_projects(&state)) {
            return Err(api_error(ApiErrorKind::NotFound, why));
        }
        let track = self.create_track(CreateTrackRequest {
            project: entry.project.clone(),
            title: current.title.clone(),
            column: Column::Idea,
            priority: None,
            tags: vec![Tag(current.tag.clone())],
            links: Vec::new(),
            model: None,
            idempotency_key: IdempotencyKey(format!("schedule-run:{}", current.run)),
        })?;
        Ok(track.id)
    }

    /// 頼みの文と確かめの出力を、Track のスレッドに書く。節目が先にスレッドを作っていれば、そこに書き足す。
    fn post_to_track(&self, current: &Current) -> Result<(), ApiError> {
        let id = current.track.as_ref().ok_or_else(|| not_found("Track"))?;
        let state = lock(&self.inner).store.state()?;
        let track = state.tracks.iter().find(|track| &track.id == id);
        let track = track.ok_or_else(|| not_found("Track"))?;
        // Track を作る鍵と同じにすると、別の要求として断られる。
        let key = IdempotencyKey(format!("schedule-run:{}:post", current.run));
        let posted = self.post_on_track_thread(track, &current.post, MILESTONE_AUTHOR, key.clone());
        match posted {
            Ok(_) => Ok(()),
            // やり直しでは、1回目がスレッドの作成、2回目が投稿の追加になり、同じ鍵が別の要求として
            // 断られる。この鍵が記録にあれば、この回の投稿はもう書けている。記録がなければ、ほかの失敗。
            Err(error)
                if error.kind == ApiErrorKind::Conflict
                    && lock(&self.inner).store.idempotent_response(&key)?.is_some() =>
            {
                Ok(())
            }
            Err(error) => Err(error),
        }
    }

    /// 作った Track の下調べを、企画の bot に1通頼んで、回を終える。頼まない予定なら、そのまま終える。
    /// `note` は、ここまでで記録に残すこと。
    ///
    /// 入れる ID を先に残してから入れる。順番待ちに入れれば、渡すのと、停止や保護の確かめは
    /// `send_queue.rs` が受け持つ。
    fn wake_bot(&self, entry: &Entry, current: &Current, note: Option<String>) {
        let (id, run) = (entry.id.as_str(), current.run.as_str());
        let end = |why: Option<&str>, asked_bot: bool| {
            let notes: Vec<&str> = note.as_deref().into_iter().chain(why).collect();
            let ended = Ended {
                outcome: ScheduleOutcome::Made,
                note: (!notes.is_empty()).then(|| notes.join("\n")),
                asked_bot,
            };
            self.end_schedule(id, run, ended);
        };
        let Some(wake) = &current.wake else {
            return end(None, false);
        };
        let Some(_waking) = Waking::take(&self.schedules, run) else {
            return;
        };
        let dot = coordinator_id(&entry.project);
        if !lock(&self.dots).contains_key(&dot) {
            return end(Some("この企画に bot がいないので、頼んでいない"), false);
        }
        let text = format!("{SCHEDULE_NOTICE}{}\n{}", wake_head(current), wake.text);
        let target = QueueTarget::Coordinator(dot);
        let message = self.new_bot_message(target, wake.repos.clone(), text);
        // 止めたのを取りこぼさないよう、段を進めるのと同じ書き込みの中で見る。
        let begun = self.schedules.update(|saved| {
            let stops = saved.stopped(&entry.project);
            let now = saved.entry_mut(id).filter(|entry| running(entry, run));
            let now = now.ok_or_else(|| not_found("動いている回"))?;
            let stops = stops || !now.enabled;
            // ほかのスレッドが先に進めていたら、触らない。
            let current = now.current.as_mut().filter(|c| c.stage == Stage::Posting);
            let current = current.ok_or_else(|| conflict("ほかのスレッドが進めた"))?;
            if stops {
                return Ok(false);
            }
            current.stage = Stage::Waking;
            if let Some(wake) = &mut current.wake {
                wake.message = Some(message.id.0.clone());
            }
            Ok(true)
        });
        match begun {
            Ok(true) => {}
            Ok(false) => return end(Some("予定を止めたので、bot には頼んでいない"), false),
            Err(_) => return,
        }
        let put = lock(&self.inner).store.put_bot_messages(&[message]);
        match put {
            Ok(()) => end(None, true),
            // 入らなかったことが分かっているので、あとでやり直してよい。
            Err(error) => {
                let error = ApiError::from(error);
                if self.schedule_gives_up(run, &error) {
                    let why = format!("bot に頼めなかった: {}", error.message);
                    end(Some(&why), false);
                } else {
                    self.schedules.update_run(id, run, |entry| {
                        if let Some(current) = &mut entry.current {
                            current.stage = Stage::Posting;
                        }
                    });
                }
            }
        }
    }

    /// 1通を入れている途中で落ちた回を終える。順番待ちに残っていれば頼んである。なければ、もう渡したのか、
    /// 入れる前に落ちたのかが分からないので、送り直さずにそう記録する。
    fn settle_wake(&self, id: &str, current: &Current) {
        let message = current.wake.as_ref().and_then(|wake| wake.message.as_ref());
        let waiting = match lock(&self.inner).store.bot_messages() {
            Ok(waiting) => waiting,
            Err(error) => {
                eprintln!("deck-service: 予定 {id} の bot への1通を確かめられない: {error}");
                return;
            }
        };
        let asked_bot = waiting.iter().any(|bot| Some(&bot.message.id.0) == message);
        let note = "途中で Deck が止まったか保存に失敗したので、bot に頼んだか分からない（送り直していない）";
        let ended = Ended {
            outcome: ScheduleOutcome::Made,
            note: (!asked_bot).then(|| note.to_owned()),
            asked_bot,
        };
        self.end_schedule(id, &current.run, ended);
    }

    /// bot に頼む予定が、利用枠が空くのを待っているなら、その理由。測れないときは待たない。
    fn wake_waits(&self, entry: &Entry) -> Option<String> {
        if !entry.wake_bot {
            return None;
        }
        let project = &entry.project;
        // 切れたことも戻ったことも、すぐ分かる。測った結果のようには使い回さない。モデルを読めないときの
        // 知らせは、下で測るときに出る。
        if let Ok(Some((until, known))) = self.bot_limit(project) {
            let at = clock::local(until).0.month_day_time();
            return Some(if known {
                format!(
                    "bot の Claude の利用枠が切れているので、{at} に戻るまで bot を起こすのを待つ"
                )
            } else {
                format!(
                    "bot の Claude の利用枠が切れているので、{at} まで bot を起こすのを待つ（戻る時刻は分からないので、Deck が決めた時刻）"
                )
            });
        }
        let now = Instant::now();
        let kept = lock(&self.schedules.state).room.get(project).cloned();
        if let Some((at, waits)) = kept
            && now.saturating_duration_since(at) < ROOM_KEPT
        {
            return waits;
        }
        let waits = self.usage_is_short(project).unwrap_or_else(|error| {
            eprintln!(
                "deck-service: 予定の前に利用枠を測れないので、待たない: {}",
                error.message
            );
            None
        });
        let room = (now, waits.clone());
        lock(&self.schedules.state)
            .room
            .insert(project.clone(), room);
        waits
    }

    fn usage_is_short(&self, project: &ProjectId) -> Result<Option<String>, ApiError> {
        // bot がいなければ、Track を作るだけなので枠は要らない。
        let Some(model) = self.project_dot_model(project)? else {
            return Ok(None);
        };
        if let Some(reading) = self.budget_stop(project, &model)? {
            return Ok(Some(format!(
                "予算の決まりに届いているので、bot を起こすのを待つ（{reading}）"
            )));
        }
        // 稼働状況を測るものを決めていない Deck では、会話の記録を読みに行かない。
        if self.host_monitor.get().is_none() {
            return Ok(None);
        }
        // bot は既定のログインで動く。
        let Some(block) = self.claude_block_left(None)? else {
            return Ok(None);
        };
        let used = block
            .reference_tokens
            .map(|most| block.used_tokens.saturating_mul(100) / most);
        Ok(used
            .filter(|used| *used >= BLOCK_USED_PERCENT && block.secs_left > 0)
            .map(|used| {
                format!(
                    "今の5時間の枠で、直近3日でいちばん使った枠の {used}% を使ったので、枠が変わるまで bot を起こすのを待つ（本当の残りは分からないので、多めに待つ）"
                )
            }))
    }

    fn fail_schedule(&self, id: &str, run: &str, why: String) {
        self.end_schedule(id, run, Ended::new(ScheduleOutcome::Failed, Some(why)));
        self.settle_schedule_alerts();
    }

    /// 回を終える。済んだ回・失敗の数・記録は、1回の保存で一緒に書く。
    fn end_schedule(&self, id: &str, run: &str, ended: Ended) {
        let now = self.clock.now();
        self.schedules.update_run(id, run, |entry| {
            let Some(current) = entry.current.take() else {
                return;
            };
            if let Some(slot) = current.slot {
                entry.base = entry.base.max(slot);
            }
            if ended.outcome == ScheduleOutcome::Failed {
                entry.failures += 1;
                if let Some(watch) = &mut entry.watch
                    && !current.events.is_empty()
                {
                    // 確かめの途中なら、まだためたまま。その間に閉じた PR や直った CI は、戻さない。
                    let lost = match current.stage {
                        Stage::Checking => Vec::new(),
                        _ => current.events,
                    };
                    watch.failed(lost, entry.failures, now);
                }
                if entry.failures >= FAILURES_TO_TELL && entry.alert.is_none() {
                    let id = format!("{FAILED_PREFIX}{id}:{:x}", now.unix_secs());
                    entry.alert = Some(AttentionId(id));
                }
            } else {
                entry.failures = 0;
                entry.alert = None;
                if let Some(watch) = &mut entry.watch {
                    watch.done(&current.events);
                }
            }
            entry.log(ScheduleRun {
                at: now,
                slot: current.slot.map(|slot| slot.to_string()),
                merged: current.merged,
                outcome: ended.outcome,
                note: ended.note.map(|note| clip(&note, NOTE_CHARS)),
                track: current.track,
                check_secs: current.check_secs,
                asked_bot: ended.asked_bot,
            });
        });
        lock(&self.schedules.state).stuck.forget(run);
    }

    /// 失敗が続く知らせを、予定が覚えているとおりにそろえる：まだ開いていなければ開き、もう要らなければ閉じる。
    /// 利用者が閉じたものは、また続けて失敗するまで開かない。
    fn settle_schedule_alerts(&self) {
        let now = self.clock.now();
        let mut answered = Vec::new();
        {
            let mut inner = lock(&self.inner);
            // 知らせは、予定に ID を残してから開く。`inner` を取ったあとに予定を読めば、開いたばかりの知らせを
            // 要らないものと見誤らない。
            let saved = self.schedules.saved();
            for entry in saved.entries() {
                let Some(alert) = &entry.alert else {
                    continue;
                };
                match inner.store.attention(alert) {
                    Ok(item) if item.status == AttentionStatus::Open => {}
                    Ok(_) => answered.push((entry.id.clone(), alert.clone())),
                    Err(StoreError::NotFound) if self.bot_running() => {
                        let name = inner.store.state().ok().and_then(|state| {
                            let found = state.projects.into_iter().find(|p| p.id == entry.project);
                            found.map(|project| project.name)
                        });
                        let ask = failed_ask(entry, name.as_deref().unwrap_or(&entry.project.0));
                        let opened = DeckEvent::AttentionOpened(notice(alert, ask, now));
                        if let Err(error) = self.record(&mut inner, now, opened) {
                            eprintln!("deck-service: 予定の失敗の知らせを開けない: {error}");
                        }
                    }
                    Err(StoreError::NotFound) => {}
                    Err(error) => {
                        eprintln!("deck-service: 予定の失敗の知らせを読めない: {error}");
                    }
                }
            }
            let open = inner.store.state().map(|state| state.open_attention);
            for item in open.unwrap_or_default() {
                let ours = item.id.0.starts_with(FAILED_PREFIX);
                if ours && !saved.entries().any(|e| e.alert.as_ref() == Some(&item.id)) {
                    let closed = unneeded(&item.id, "予定が直ったか、変わった", now);
                    if let Err(error) = self.record(&mut inner, now, closed) {
                        eprintln!("deck-service: 予定の失敗の知らせを閉じられない: {error}");
                    }
                }
            }
        }
        if answered.is_empty() {
            return;
        }
        let _ = self.schedules.update(|saved| {
            for (id, alert) in &answered {
                let entry = saved.entry_mut(id);
                if let Some(entry) = entry.filter(|entry| entry.alert.as_ref() == Some(alert)) {
                    entry.alert = None;
                    entry.failures = 0;
                }
            }
            Ok(())
        });
    }

    /// 一覧に出す、今動かさない理由。
    fn schedule_waits(
        &self,
        entry: &Entry,
        saved: &Saved,
        state: &StoredState,
        projects: &[ProjectSummary],
    ) -> Option<String> {
        if self.api_token().is_none() {
            return Some(NO_TOKEN.into());
        }
        if self.schedules.moved(saved) {
            return Some("別の場所の Deck から写した予定なので、認めるまで動かさない".into());
        }
        if !entry.enabled {
            return Some("この予定を止めてある".into());
        }
        if saved.stopped(&entry.project) {
            return Some("この企画の予定を全部止めてある".into());
        }
        if let Some(why) = left_out(entry, projects) {
            return Some(why);
        }
        if self.schedules_halted() {
            return Some("Deck の版を切り替えている".into());
        }
        if !self.bot_running() {
            return Some("bot を止めてある。再開すると、待った分をまとめて1回動く".into());
        }
        if self.is_overnight() {
            return Some("おやすみモードの間は待つ。朝に、待った分をまとめて1回動く".into());
        }
        if let Some(why) = self.wake_waits(entry) {
            return Some(why);
        }
        if let Some(why) = self.branch_problem(entry) {
            return Some(why);
        }
        let track = unfinished_track(entry, state).map(|track| {
            format!(
                "前の回の Track「{}」が終わるまで、次を作らない",
                track.title
            )
        });
        let Some(watch) = entry
            .watch
            .as_ref()
            .filter(|watch| !watch.pending.is_empty())
        else {
            return track;
        };
        let found = watch.pending.len();
        match track {
            Some(why) => Some(format!("{why}（ためた出来事 {found} 件）")),
            None if watch.ready(self.clock.now()) => None,
            None => Some(format!(
                "失敗したので、間をあけてやり直す（ためた出来事 {found} 件）"
            )),
        }
    }
}

/// 企画かリポジトリが設定から外れていて動かせないなら、その理由。
fn left_out(entry: &Entry, projects: &[ProjectSummary]) -> Option<String> {
    let Some(project) = projects.iter().find(|p| p.id == entry.project) else {
        return Some("企画が Deck の設定にない".into());
    };
    let repo = entry
        .repo
        .as_ref()
        .filter(|repo| !has_repo(project, repo))?;
    Some(format!(
        "{}/{} が企画のリポジトリから外れた",
        repo.owner, repo.name
    ))
}

/// 前の回の Track のうち、まだ終わっていないもの。しまった Track と消えた Track は終わったものとみなす。
fn unfinished_track<'a>(entry: &Entry, state: &'a StoredState) -> Option<&'a Track> {
    let last = entry.last_track.as_ref()?;
    state.tracks.iter().find(|track| {
        &track.id == last && track.archived_at.is_none() && track.column != Column::Done
    })
}

/// 「毎週 月・木 09:00」のような、いつ動くかの書き方。
fn when(trigger: &ScheduleTrigger) -> String {
    match trigger {
        ScheduleTrigger::Daily { time } => format!("毎日 {time}"),
        ScheduleTrigger::Weekly { days, time } => {
            let mut days = days.clone();
            days.sort_unstable();
            days.dedup();
            let days: Vec<&str> = days
                .iter()
                .map(|day| match day {
                    ScheduleDay::Mon => "月",
                    ScheduleDay::Tue => "火",
                    ScheduleDay::Wed => "水",
                    ScheduleDay::Thu => "木",
                    ScheduleDay::Fri => "金",
                    ScheduleDay::Sat => "土",
                    ScheduleDay::Sun => "日",
                })
                .collect();
            format!("毎週 {} {time}", days.join("・"))
        }
        ScheduleTrigger::Monthly { day, time } => format!("毎月 {day} 日 {time}"),
        ScheduleTrigger::PrOpened => "PR が開いたとき".into(),
        ScheduleTrigger::BranchRed { branch, .. } => format!("{branch} の CI が赤くなったとき"),
    }
}

/// Track のスレッドの最初の投稿。
fn first_post(entry: &Entry, output: Option<&str>) -> String {
    let mut parts = vec![format!(
        "予定「{}」（{}）の回です。",
        entry.name,
        when(&entry.trigger)
    )];
    let timed = entry
        .current
        .as_ref()
        .filter(|current| current.slot.is_some());
    let merged = timed.map_or(1, |current| current.merged);
    if merged > 1 {
        parts.push(format!(
            "動けなかった間の {merged} 回を、1回にまとめています。"
        ));
    }
    parts.extend(happened(entry));
    if !entry.body.is_empty() {
        parts.push(entry.body.clone());
    }
    if let Some(output) = output {
        let data = data_block(&[("output", output)]);
        parts.push(format!(
            "確かめのコマンドが、次の内容を出しました。\n{data}"
        ));
    }
    parts.join("\n\n")
}

/// 出来事で動いた回なら、何が起きたか。
fn happened(entry: &Entry) -> Option<String> {
    let current = entry.current.as_ref()?;
    events::text(&current.events, entry.repo.as_ref())
}

/// bot への1通の頭。Track の題は利用者が決めた予定の題と日付なので、データとして囲まない。
fn wake_head(current: &Current) -> String {
    let track = current.track.as_ref().map_or("", |track| track.0.as_str());
    let why = match current.slot {
        Some(_) => "利用者の決めた予定の時刻が来た",
        None => "利用者が予定に決めた出来事が起きた",
    };
    format!(
        "{why}ので、Deck が Idea に Track「{}」（ID {track}）を作りました。",
        quoted(&current.title)
    )
}

/// bot への1通の、[`wake_head`] の続き。
fn wake_text(entry: &Entry, output: Option<&str>) -> String {
    let mut parts = vec![format!(
        "予定「{}」（{}）の頼みです。この Track の下調べをしてください。",
        quoted(&entry.name),
        when(&entry.trigger)
    )];
    if !entry.body.is_empty() {
        parts.push(format!("<request>\n{}\n</request>", entry.body));
    }
    parts.extend(happened(entry));
    if let Some(output) = output {
        let data = data_block(&[("output", output)]);
        parts.push(format!("確かめのコマンドの出力です。\n{data}"));
    }
    parts.push(
        "してよいのは、読んで調べることと、要ると分かれば create_issue に track を渡して Issue を作ること、\
         review_idea で精査を書くこと、結果をこの会話に書くことです。利用者はまだ採用していないので、作業を\
         始めたり、列を動かしたりはしないでください。出力にあるフォルダの道のりや PC の名前は、Issue に\
         写さないでください。"
            .to_owned(),
    );
    parts.join("\n\n")
}

fn failed_ask(entry: &Entry, project: &str) -> String {
    let last = entry.runs.last().and_then(|run| run.note.as_deref());
    // コマンドの出力で囲みが終わらないようにする。
    let why = last.unwrap_or("理由の記録がない").replace("~~~", "～～～");
    format!(
        "{project} の予定「{}」（{}）が、{} 回続けて失敗しました。\n\n~~~~text\n{why}\n~~~~\n\n\
         次の回も動かします。直すか止めるなら、企画の設定の「予定」で変えてください。",
        entry.name,
        when(&entry.trigger),
        entry.failures,
    )
}

/// 知らせるだけの判断待ち。期限なしで待ち、直れば Deck が失効させる。
fn notice(id: &AttentionId, ask: String, now: Timestamp) -> AttentionItem {
    AttentionItem {
        id: id.clone(),
        kind: AttentionKind::Blocked,
        status: AttentionStatus::Open,
        ask,
        options: Vec::new(),
        multi_select: false,
        recommended: None,
        work: None,
        session: None,
        permission: None,
        answer: None,
        created_at: now,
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
    }
}

#[cfg(test)]
mod tests;
