//! Deck と bot が作業を始めてよいかを決めるための部品（#484）：断りの文から待つわけへの対応、企画ごとの上限の設定、
//! 動いている数、始める順。
//!
//! - 上限は `<data_dir>/start-policy.json` に書く。使うたびに読むので、書き換えは次に見るときから効く。ファイルが
//!   なければ上限なし。おかしい所はその所だけを使わず、わけを全部返す（`GET /v2/start-stats` で読める）。JSON として
//!   読めなければ、最後に読めた設定を使い続ける（起動してから一度も読めていなければ、上限なし）。
//! - 上限で待たせるのは、Deck と bot が始める新しい作業だけ。利用者が始めたものも数に入れるが、止めない。
//! - 待つわけの一覧と見る順は [`StartWait`]。
//!
//! 上限は、作業を始める所（`sessions.rs` の `start_new_on`）で見て断る。断りの文は [`wait_of_refusal`] が見分ける。

use std::collections::{BTreeMap, HashSet};
use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use deck_api::{
    AgentSession, ApiError, ApiErrorHint, BindingTarget, ProjectId, SessionId, StartWait,
    Timestamp, Track, is_plain_id,
};
use deck_store::StoredState;
use serde_json::{Map, Value};

use super::bot_control::{held, is_pause_refusal};
use super::claude_account::{is_account_refusal, limit_refusal_until};
use super::codex_wait::CODEX_IMPORT_WAIT;
use super::drain::is_drain_refusal;
use super::executor_guard::is_guard_refusal;
use super::project_clones::is_preparing_refusal;
use super::project_registry::is_unknown_refusal;
use super::sessions::DEVICE_FOLDER;
use super::{Service, budget_policy, conflict, devices, is_ended, lock, project_of, work_slots};

/// 上限の設定のファイル（`<data_dir>` の下）。
pub(crate) const START_POLICY_FILE: &str = "start-policy.json";

/// 企画の上限に書ける、いちばん大きい数。いちばん小さいのは 0（自動では始めない）。
const MAX_CAP: u64 = 100;

/// 会話を作業に紐づけてから、状態が届いていなくても動いているものと数える秒数。
const STARTING_SECS: i64 = 60;

/// 企画の上限で断るときの、文の頭。
const CAPPED: &str =
    "この企画で同時に動かす作業の上限に届いているので、新しい作業はまだ始められない";

/// 企画の上限で断られただけか。
pub(super) fn is_cap_refusal(message: &str) -> bool {
    message.starts_with(CAPPED)
}

/// 作業フォルダを使えないわけが、待てば自然になくなるものか（clone を用意している、前の Codex が残っているかを
/// 確かめている、`projects.json` を読めない）。何回断られても、待つのをやめない。
pub(super) fn is_passing_folder_refusal(message: &str) -> bool {
    is_preparing_refusal(message) || is_guard_refusal(message) || is_unknown_refusal(message)
}

/// 作業を始めようとして返った断り（`start_new_on`）が、待てば始められるものなら、そのわけ。待っても始められない
/// 断りは `None`。
///
/// 始めようとする前に見て止めるものは、ここを通さない。失敗が続いて止めた Track（[`StartWait::Failures`]）と、
/// 止まった会話に頼んだ続きを待つもの（[`StartWait::SessionBusy`]）がそう。
pub(super) fn wait_of_refusal(message: &str) -> Option<StartWait> {
    if is_pause_refusal(message) {
        return Some(match message.starts_with(&held().message) {
            true => StartWait::Protected,
            false => StartWait::Paused,
        });
    }
    // 枠切れの断りは、アカウントを使えない断りの1つなので先に見る。
    let known = [
        (is_drain_refusal(message), StartWait::Update),
        (is_cap_refusal(message), StartWait::ProjectCap),
        (message == CODEX_IMPORT_WAIT, StartWait::SessionBusy),
        (devices::is_busy_refusal(message), StartWait::Host),
        (
            devices::is_unreachable_refusal(message),
            StartWait::Unreachable,
        ),
        (
            message.starts_with(DEVICE_FOLDER) || is_passing_folder_refusal(message),
            StartWait::Folder,
        ),
        (limit_refusal_until(message).is_some(), StartWait::Usage),
        (is_account_refusal(message), StartWait::Account),
        (budget_policy::is_budget_refusal(message), StartWait::Budget),
    ];
    known
        .into_iter()
        .find_map(|(hit, wait)| hit.then_some(wait))
}

/// 企画ごとの、同時に動かす作業の上限。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(super) struct StartPolicy {
    /// 書いていない企画の上限。
    default_max: Option<u32>,
    projects: BTreeMap<ProjectId, u32>,
    /// 利用枠が切れていても、新しい作業を始める（`"usage_hold": false`）。
    pub(super) start_on_limit: bool,
    /// 使わなかった所と、そのわけ。
    pub(super) problems: Vec<String>,
    /// 全体が読めなかった。
    unusable: bool,
}

/// 上限の設定のファイルと、その覚え。
#[derive(Debug, Default)]
pub(crate) struct PolicyFile {
    path: PathBuf,
    /// 最後に読めた設定。
    last: StartPolicy,
    /// journal に出したわけ。同じものは繰り返さない。
    told: Vec<String>,
}

impl PolicyFile {
    pub(crate) fn new(path: PathBuf) -> Self {
        Self {
            path,
            ..Self::default()
        }
    }

    /// 今の設定。全体が読めなければ、最後に読めた設定に、読めないわけを付けて返す。`known` は登録されている企画か。
    pub(super) fn read(&mut self, known: impl Fn(&ProjectId) -> bool) -> StartPolicy {
        let mut now = StartPolicy::read(&self.path);
        if now.unusable {
            now = StartPolicy {
                problems: now.problems,
                ..self.last.clone()
            };
        } else {
            self.last = StartPolicy {
                problems: Vec::new(),
                ..now.clone()
            };
        }
        now.note_unregistered(known);
        if now.problems != self.told {
            for problem in &now.problems {
                eprintln!("deck-service: {START_POLICY_FILE}: {problem}");
            }
            self.told.clone_from(&now.problems);
        }
        now
    }
}

impl StartPolicy {
    /// `file` を読む。なければ上限なし。
    pub(super) fn read(file: &Path) -> Self {
        match fs::read_to_string(file) {
            Ok(text) => Self::parse(&text),
            Err(error) if error.kind() == io::ErrorKind::NotFound => Self::default(),
            Err(error) => Self::unusable(format!("読めない: {error}")),
        }
    }

    fn unusable(problem: String) -> Self {
        Self {
            problems: vec![format!(
                "{problem}（直るまでは、最後に読めた設定で動く。起動してから一度も読めていなければ、上限なし）"
            )],
            unusable: true,
            ..Self::default()
        }
    }

    fn parse(text: &str) -> Self {
        let root = match serde_json::from_str(text) {
            Ok(Value::Object(root)) => root,
            Ok(_) => {
                return Self::unusable("全体が { } の形でない".to_owned());
            }
            Err(error) => {
                return Self::unusable(format!("JSON として読めない: {error}"));
            }
        };
        let mut policy = Self::default();
        policy.note_unknown(
            "",
            &root,
            &["default_max_running", "usage_hold", "projects"],
        );
        if let Some(value) = root.get("default_max_running") {
            policy.default_max = policy.cap_of("default_max_running", value);
        }
        match root.get("usage_hold") {
            None => {}
            Some(Value::Bool(hold)) => policy.start_on_limit = !hold,
            Some(_) => policy
                .problems
                .push("usage_hold が true か false でないので使わない".to_owned()),
        }
        match root.get("projects") {
            None => {}
            Some(Value::Array(rows)) => {
                for (index, row) in rows.iter().enumerate() {
                    policy.add_project(index + 1, row);
                }
            }
            Some(_) => policy
                .problems
                .push("projects が [ ] の形でないので使わない".to_owned()),
        }
        policy
    }

    fn add_project(&mut self, number: usize, row: &Value) {
        let place = format!("projects の {number} 番目");
        let Some(row) = row.as_object() else {
            self.problems
                .push(format!("{place}が {{ }} の形でないので使わない"));
            return;
        };
        let project = row.get("project").and_then(Value::as_str);
        let Some(project) = project.filter(|project| is_plain_id(project)) else {
            self.problems
                .push(format!("{place}に、企画の ID（project）がないので使わない"));
            return;
        };
        self.note_unknown(&format!("{place}の"), row, &["project", "max_running"]);
        let Some(value) = row.get("max_running") else {
            self.problems.push(format!(
                "{place}（{project}）に max_running がないので使わない"
            ));
            return;
        };
        let Some(cap) = self.cap_of(&format!("{place}（{project}）の max_running"), value)
        else {
            return;
        };
        let project = ProjectId(project.to_owned());
        if self.projects.contains_key(&project) {
            self.problems.push(format!(
                "{place}の企画 {} は前にも書いてあるので、前のほうを使う",
                project.0
            ));
            return;
        }
        self.projects.insert(project, cap);
    }

    fn cap_of(&mut self, name: &str, value: &Value) -> Option<u32> {
        let cap = value.as_u64().filter(|n| *n <= MAX_CAP);
        if cap.is_none() {
            self.problems
                .push(format!("{name} が 0〜{MAX_CAP} の整数でないので使わない"));
        }
        cap.and_then(|n| u32::try_from(n).ok())
    }

    /// 知らない欄は使わないが、書き間違いに気づけるように知らせる。
    fn note_unknown(&mut self, place: &str, object: &Map<String, Value>, known: &[&str]) {
        for name in object.keys().filter(|name| !known.contains(&name.as_str())) {
            let name: String = name.chars().take(40).collect();
            self.problems
                .push(format!("{place}欄「{name}」は知らないので使わない"));
        }
    }

    /// `project` の上限。なければ `None`。
    pub(super) fn cap(&self, project: &ProjectId) -> Option<u32> {
        self.projects.get(project).copied().or(self.default_max)
    }

    /// `known` にない企画の上限を、使わなかった所に足す（ID の書き間違いに気づけるように）。
    pub(super) fn note_unregistered(&mut self, known: impl Fn(&ProjectId) -> bool) {
        for project in self.projects.keys().filter(|project| !known(project)) {
            self.problems.push(format!(
                "企画 {} は登録されていないので、この上限はどこにも効かない",
                project.0
            ));
        }
    }

    /// 上限を書いてある企画。
    pub(super) fn named(&self) -> impl Iterator<Item = &ProjectId> {
        self.projects.keys()
    }
}

/// 企画ごとの、動いている作業の会話の数。だれが始めたかは問わない。Issue と Track の両方に紐づいていても1件。
pub(super) fn count_by_project(
    running: &[(&AgentSession, HashSet<&ProjectId>)],
) -> BTreeMap<ProjectId, u32> {
    let mut counts = BTreeMap::new();
    for project in running.iter().flat_map(|(_, projects)| projects) {
        *counts.entry((*project).clone()).or_insert(0) += 1;
    }
    counts
}

/// 動いている作業の会話と、その企画。
///
/// 数えるのは、枠を使っているもの（[`work_slots::takes_slot`]）、紐づけてから [`STARTING_SECS`] 秒の間で
/// 終わっていないもの（状態がまだ届いていないことがある）、版の切り替えで止まって、すぐ続きを頼むもの（`to_continue`）。
pub(super) fn running<'a>(
    state: &'a StoredState,
    background: &HashSet<SessionId>,
    to_continue: &HashSet<SessionId>,
    now: Timestamp,
) -> Vec<(&'a AgentSession, HashSet<&'a ProjectId>)> {
    let mut starting = HashSet::new();
    let mut projects: BTreeMap<&SessionId, HashSet<&ProjectId>> = BTreeMap::new();
    for binding in &state.bindings {
        let at = state.bound_at.get(binding);
        if at.is_some_and(|at| at.secs_until(now) < STARTING_SECS) {
            starting.insert(&binding.session);
        }
        if let Some(project) = project_of(&binding.target, &state.tracks) {
            projects
                .entry(&binding.session)
                .or_default()
                .insert(project);
        }
    }
    let counted = |session: &&AgentSession| {
        let id = &session.id;
        let work = session.role == Some(deck_api::SessionRole::Work) && !is_ended(session.state);
        work_slots::takes_slot(session, background)
            || (work && (starting.contains(id) || to_continue.contains(id)))
    };
    let running = state.sessions.iter().filter(counted);
    running
        .map(|session| (session, projects.remove(&session.id).unwrap_or_default()))
        .collect()
}

/// 始める順に並べる値。優先度（ないものは後ろ）、作った時刻、ID。保存してある値だけで決まるので、再起動しても
/// 変わらない。Todo の知らせ（`todo_notice.rs`）と同じ。
pub(super) fn start_order(track: &Track) -> impl Ord + use<> {
    (
        track.priority.is_none(),
        track.priority,
        track.created_at,
        track.id.clone(),
    )
}

impl Service {
    /// 今の上限の設定。
    pub(super) fn start_policy(&self, state: &StoredState) -> StartPolicy {
        let known = |id: &ProjectId| state.projects.iter().any(|project| &project.id == id);
        lock(&self.start_policy).read(known)
    }

    /// Deck と bot が `targets` の新しい作業を始めると、企画の上限を超えるなら断る。枠切れで止まった会話の代わりに
    /// 始めるもの（`limit_move.rs`）は、始めてある作業の続きなので止めない。
    pub(super) fn check_project_cap(&self, targets: &[BindingTarget]) -> Result<(), ApiError> {
        let state = lock(&self.inner).store.state()?;
        let project = targets
            .iter()
            .find_map(|target| project_of(target, &state.tracks));
        let Some(project) = project else {
            return Ok(());
        };
        // 同じ Track の別の Issue の作業は、止まった会話の代わりではない（#1719）。
        let work = targets.iter().find_map(|target| match target {
            BindingTarget::Work(work) => Some(work),
            BindingTarget::Track(_) | BindingTarget::Project(_) => None,
        });
        let moves = {
            let queue = lock(&self.start_queue);
            targets.iter().any(|target| {
                matches!(target, BindingTarget::Track(id) if queue.moves_track(id)
                    && !work.is_some_and(|work| queue.moves_other(id, work)))
            })
        };
        if moves {
            return Ok(());
        }
        let Some((running, cap)) = self.cap_reached(&state, project) else {
            return Ok(());
        };
        let refused = conflict(format!(
            "{CAPPED}（動いている {running} 件、上限 {cap} 件）"
        ));
        Err(refused.with_hint(ApiErrorHint::RetryLater))
    }

    /// `project` が上限に届いていれば、動いている数と上限。
    fn cap_reached(&self, state: &StoredState, project: &ProjectId) -> Option<(u32, u32)> {
        let cap = self.start_policy(state).cap(project)?;
        let running = self.running_works(state).get(project).copied();
        let running = running.unwrap_or(0);
        (running >= cap).then_some((running, cap))
    }

    /// 待っている `track` を新しい会話で始めると、[`Service::check_project_cap`] に断られるか。見回りで、時間のかかる
    /// 確かめの前に見る。
    pub(super) fn over_cap(&self, state: &StoredState, track: &Track) -> bool {
        !lock(&self.start_queue).moves_track(&track.id)
            && self.cap_reached(state, &track.project).is_some()
    }
}

#[cfg(test)]
mod tests {
    use deck_api::{
        BindingTarget, Column, Freshness, HostId, IssueNumber, OwnedProcess, Ownership, Priority,
        Provider, RepoRef, SessionRole, SessionState, TrackId, WorkBinding, WorkRef,
    };

    use super::super::bot_control::fenced;
    use super::super::drain::DRAINING;
    use super::super::executor_guard::{GUARDED, refuse_guarded};
    use super::*;

    fn at(secs: i64) -> Timestamp {
        Timestamp::from_unix_secs(1_796_117_400 + secs).unwrap()
    }

    fn project(id: &str) -> ProjectId {
        ProjectId(id.into())
    }

    #[test]
    fn refusals_that_pass_are_told_apart() {
        assert_eq!(wait_of_refusal(&fenced().message), Some(StartWait::Paused));
        assert_eq!(wait_of_refusal(&held().message), Some(StartWait::Protected));
        let folder = format!("{DEVICE_FOLDER}（ノート）: つながらない");
        assert_eq!(wait_of_refusal(&folder), Some(StartWait::Folder));
        assert_eq!(wait_of_refusal("作業フォルダを用意できない: だめ"), None);
        // 前の Codex が残っているかもしれないフォルダは、確かめられるまで待つ。
        let guards = [crate::GuardedDirs {
            dirs: vec!["/w".into()],
            refusal: GUARDED.into(),
        }];
        let guarded = refuse_guarded(&guards, Path::new("/w")).unwrap_err();
        assert_eq!(wait_of_refusal(&guarded), Some(StartWait::Folder));
        assert!(is_passing_folder_refusal(&guarded));
        assert!(!is_passing_folder_refusal(
            "作業フォルダを用意できない: だめ"
        ));
        assert_eq!(wait_of_refusal(DRAINING), Some(StartWait::Update));
        for (message, wait) in [
            (
                "この企画で同時に動かす作業の上限に届いているので、新しい作業はまだ始められない（動いている 1 件、上限 1 件）",
                StartWait::ProjectCap,
            ),
            (
                "ホストが混んでいるので、新しい作業はまだ始められない（空き 0）",
                StartWait::Host,
            ),
            (
                "端末につながらないので、新しい作業を始められない（ノート）",
                StartWait::Unreachable,
            ),
            (
                "企画の Claude アカウントを使えないので、作業セッションを始めない：未ログイン",
                StartWait::Account,
            ),
            (
                "Claude の利用枠が戻るまで、作業セッションを始めない（戻るのは 2026-12-24T12:00:00Z）",
                StartWait::Usage,
            ),
            (
                "予算の決まりに届いたので、新しい作業セッションを始めない：今月",
                StartWait::Budget,
            ),
        ] {
            assert_eq!(wait_of_refusal(message), Some(wait), "{message}");
        }
    }

    #[test]
    fn without_a_file_nothing_is_capped() {
        let dir = tempfile::tempdir().unwrap();
        let policy = StartPolicy::read(&dir.path().join(START_POLICY_FILE));
        assert_eq!(policy, StartPolicy::default());
        assert_eq!(policy.cap(&project("p")), None);
    }

    #[test]
    fn a_project_without_its_own_cap_uses_the_default() {
        let policy = StartPolicy::parse(
            r#"{"default_max_running": 4, "projects": [{"project": "deck", "max_running": 1}, {"project": "big", "max_running": 100}, {"project": "hand", "max_running": 0}]}"#,
        );
        assert_eq!(policy.problems, [""; 0]);
        assert_eq!(policy.cap(&project("deck")), Some(1));
        assert_eq!(policy.cap(&project("big")), Some(100));
        assert_eq!(policy.cap(&project("hand")), Some(0), "自動では始めない");
        assert_eq!(policy.cap(&project("p")), Some(4));
        let only = r#"{"projects": [{"project": "deck", "max_running": 2}]}"#;
        assert_eq!(StartPolicy::parse(only).cap(&project("p")), None);
        assert_eq!(StartPolicy::parse("{}"), StartPolicy::default());
    }

    #[test]
    fn a_broken_file_caps_nothing_and_says_why() {
        for text in ["", "{こわれた", "[]", "3"] {
            let policy = StartPolicy::parse(text);
            assert_eq!(policy.cap(&project("p")), None, "{text}");
            assert_eq!(policy.problems.len(), 1, "{text}");
        }
        // 読めない所（フォルダが置いてあるなど）でも同じ。
        let dir = tempfile::tempdir().unwrap();
        let policy = StartPolicy::read(dir.path());
        assert_eq!(policy.cap(&project("p")), None);
        assert_eq!(policy.problems.len(), 1);
    }

    /// 書き換えの途中や書き間違いで読めない間は、最後に読めた設定で動く。
    #[test]
    fn an_unreadable_file_keeps_the_last_caps() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(START_POLICY_FILE);
        let mut file = PolicyFile::new(path.clone());
        let mut read = || {
            let policy = file.read(|id| id == &project("p"));
            (policy.cap(&project("p")), policy.problems.len())
        };
        fs::write(&path, "{").unwrap();
        assert_eq!(read(), (None, 1));
        let text = r#"{"projects": [{"project": "p", "max_running": 2}, {"project": "x", "max_running": 1}]}"#;
        fs::write(&path, text).unwrap();
        assert_eq!(read(), (Some(2), 1));
        fs::write(&path, "").unwrap();
        assert_eq!(read(), (Some(2), 2));
        fs::remove_file(&path).unwrap();
        assert_eq!(read(), (None, 0), "消せば上限なし");
    }

    /// おかしい所だけを使わず、ほかは効く。わけは全部並べる。
    #[test]
    fn only_the_wrong_parts_are_left_out() {
        let policy = StartPolicy::parse(
            r#"{
                "default_max_running": 3,
                "defalt_max_running": 2,
                "projects": [
                    {"project": "minus", "max_running": -1},
                    {"project": "many", "max_running": 101},
                    {"project": "half", "max_running": 1.5},
                    {"project": "text", "max_running": "2"},
                    {"project": "typo", "max_runing": 2},
                    {"project": "../x", "max_running": 2},
                    {"max_running": 2},
                    7,
                    {"project": "ok", "max_running": 2, "note": "メモ"},
                    {"project": "ok", "max_running": 9}
                ]
            }"#,
        );
        assert_eq!(policy.cap(&project("ok")), Some(2), "先に書いたほう");
        for id in ["minus", "many", "half", "text", "typo"] {
            assert_eq!(policy.cap(&project(id)), Some(3), "{id} は既定になる");
        }
        assert_eq!(policy.named().count(), 1);
        let has = |text: &str| policy.problems.iter().any(|p| p.contains(text));
        for text in [
            "defalt_max_running",
            "1 番目（minus）",
            "2 番目（many）",
            "3 番目（half）",
            "4 番目（text）",
            "5 番目（typo）に max_running がない",
            "max_runing",
            "6 番目に、企画の ID",
            "7 番目に、企画の ID",
            "8 番目が { } の形でない",
            "note",
            "10 番目の企画 ok は前にも",
        ] {
            assert!(has(text), "{text}: {:?}", policy.problems);
        }

        let policy = StartPolicy::parse(
            r#"{"default_max_running": -1, "usage_hold": "no", "projects": {}}"#,
        );
        assert_eq!(policy.cap(&project("p")), None);
        assert!(!policy.start_on_limit, "書いていないのと同じ");
        assert_eq!(policy.problems.len(), 3);
    }

    fn session(id: &str, state: SessionState) -> AgentSession {
        AgentSession {
            id: SessionId(id.into()),
            provider: Provider::ClaudeCode,
            role: Some(SessionRole::Work),
            ownership: Ownership::Owned(OwnedProcess { pid: 1 }),
            state,
            observed: None,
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
        }
    }

    fn track(id: &str, of: &str) -> Track {
        serde_json::from_value(serde_json::json!({
            "id": id, "project": of, "title": id, "column": Column::Todo, "tags": [],
            "links": [], "created_at": at(0), "updated_at": at(0),
        }))
        .unwrap()
    }

    /// `(会話, 紐づけ先, 紐づけた時刻)` を足した状態。
    fn state(sessions: Vec<AgentSession>, bound: Vec<(&str, BindingTarget, i64)>) -> StoredState {
        let mut state = StoredState {
            sessions,
            tracks: vec![track("t", "p"), track("u", "q")],
            ..StoredState::default()
        };
        for (session, target, secs) in bound {
            let binding = WorkBinding {
                target,
                session: SessionId(session.into()),
            };
            state.bound_at.insert(binding.clone(), at(secs));
            state.bindings.push(binding);
        }
        state
    }

    fn on(id: &str) -> BindingTarget {
        BindingTarget::Track(TrackId(id.into()))
    }

    fn issue(of: &str) -> BindingTarget {
        BindingTarget::Work(WorkRef {
            project: project(of),
            repo: RepoRef {
                owner: "o".into(),
                name: "r".into(),
            },
            issue: IssueNumber(1),
        })
    }

    #[test]
    fn running_works_are_counted_once_per_project() {
        let mut chat = session("chat", SessionState::Working);
        chat.role = Some(SessionRole::Chat);
        let state = state(
            vec![
                // Issue と Track の両方に紐づく。
                session("both", SessionState::Working),
                session("asks", SessionState::WaitingPermission),
                session("other", SessionState::Working),
                session("idle", SessionState::Idle),
                session("dev-server", SessionState::Idle),
                session("done", SessionState::Done),
                session("loose", SessionState::Working),
                chat,
            ],
            vec![
                ("both", issue("p"), 0),
                ("both", on("t"), 0),
                ("asks", on("t"), 0),
                ("other", on("u"), 0),
                ("idle", on("t"), 0),
                ("dev-server", on("t"), 0),
                ("done", on("t"), 0),
                ("chat", on("t"), 0),
            ],
        );
        let background = HashSet::from([SessionId("dev-server".into())]);
        let running = count_by_project(&running(&state, &background, &HashSet::new(), at(1_000)));
        assert_eq!(
            running,
            BTreeMap::from([(project("p"), 3), (project("q"), 1)])
        );
    }

    /// 始めた直後と、版の切り替えで続きを待つものは、状態が届いていなくても数える。
    #[test]
    fn works_whose_state_has_not_arrived_are_counted() {
        let state = state(
            vec![
                session("new", SessionState::Idle),
                session("cut", SessionState::Unknown),
                session("failed", SessionState::Failed),
                session("old", SessionState::Idle),
            ],
            vec![
                ("new", on("t"), 100),
                ("cut", on("t"), 0),
                ("failed", on("t"), 100),
                ("old", on("t"), 0),
            ],
        );
        let none = HashSet::new();
        let count = |to_continue: &HashSet<SessionId>, secs| {
            let running = count_by_project(&running(&state, &none, to_continue, at(secs)));
            running.get(&project("p")).copied().unwrap_or(0)
        };
        assert_eq!(count(&none, 100 + STARTING_SECS - 1), 1);
        assert_eq!(count(&none, 100 + STARTING_SECS), 0);
        let cut = HashSet::from([SessionId("cut".into())]);
        assert_eq!(count(&cut, 1_000), 1);
    }

    #[test]
    fn works_start_by_priority_then_age() {
        let make = |id: &str, priority, created| Track {
            priority,
            created_at: at(created),
            ..track(id, "p")
        };
        let mut tracks = [
            make("none-old", None, 0),
            make("p2", Some(Priority::P2), 1),
            make("p1-new", Some(Priority::P1), 9),
            make("p1-b", Some(Priority::P1), 5),
            make("p1-a", Some(Priority::P1), 5),
        ];
        tracks.sort_by_key(start_order);
        let order: Vec<&str> = tracks.iter().map(|t| t.id.0.as_str()).collect();
        assert_eq!(order, ["p1-a", "p1-b", "p1-new", "p2", "none-old"]);
    }
}
