//! Deck と bot が作業を始めてよいかを決めるための部品（#484）：断りの文から待つわけへの対応、企画ごとの上限の設定、
//! 動いている数、始める順。
//!
//! - 上限は `<data_dir>/start-policy.json` に書く。使うたびに読むので、書き換えは次に見るときから効く。ファイルが
//!   なければ上限なし。おかしい所はその所だけを使わず、わけを全部返す（`GET /v2/start-stats` で読める）。JSON として
//!   読めなければ、ファイルがないのと同じにする。
//! - 上限で待たせるのは、Deck と bot が始める新しい作業だけ。利用者が始めたものも数に入れるが、止めない。
//! - 待つわけの一覧と見る順は [`StartWait`]。
//!
//! 今は集計（`GET /v2/start-stats`）だけが使う。始める処理（`track_order.rs`・`start_queue.rs`）は、まだここを見ない。

use std::collections::{BTreeMap, HashSet};
use std::fs;
use std::io;
use std::path::Path;

use deck_api::{ProjectId, SessionId, StartWait, Timestamp, Track, is_plain_id};
use deck_store::StoredState;
use serde_json::{Map, Value};

use super::bot_control::{held, is_pause_refusal};
use super::claude_account::{is_account_refusal, limit_refusal_until};
use super::drain::is_drain_refusal;
use super::sessions::DEVICE_FOLDER;
use super::{budget_policy, devices, is_ended, project_of, work_slots};

/// 上限の設定のファイル（`<data_dir>` の下）。
pub(crate) const START_POLICY_FILE: &str = "start-policy.json";

/// 企画の上限に書ける、いちばん大きい数。いちばん小さいのは 0（自動では始めない）。
const MAX_CAP: u64 = 100;

/// 会話を作業に紐づけてから、状態が届いていなくても動いているものと数える秒数。
const STARTING_SECS: i64 = 60;

/// 作業を始めようとして返った断り（`start_new_on`）が、待てば始められるものなら、そのわけ。待っても始められない
/// 断りは `None`。
///
/// 始めようとする前に見て止めるものは、ここを通さない。失敗が続いて止めた Track（[`StartWait::Failures`]）と、
/// 止まった会話に頼んだ続きを待つもの（[`StartWait::SessionBusy`]）がそう。
#[cfg_attr(not(test), expect(dead_code, reason = "始める処理につなぐのは次の PR"))]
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
        (devices::is_busy_refusal(message), StartWait::Host),
        (
            devices::is_unreachable_refusal(message),
            StartWait::Unreachable,
        ),
        (message.starts_with(DEVICE_FOLDER), StartWait::Folder),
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
    /// 使わなかった所と、そのわけ。
    pub(super) problems: Vec<String>,
}

impl StartPolicy {
    /// `file` を読む。なければ上限なし。
    pub(super) fn read(file: &Path) -> Self {
        match fs::read_to_string(file) {
            Ok(text) => Self::parse(&text),
            Err(error) if error.kind() == io::ErrorKind::NotFound => Self::default(),
            Err(error) => Self::unusable(format!("読めないので、上限なしにする: {error}")),
        }
    }

    fn unusable(problem: String) -> Self {
        Self {
            problems: vec![problem],
            ..Self::default()
        }
    }

    fn parse(text: &str) -> Self {
        let root = match serde_json::from_str(text) {
            Ok(Value::Object(root)) => root,
            Ok(_) => {
                return Self::unusable("全体が { } の形でないので、上限なしにする".to_owned());
            }
            Err(error) => {
                return Self::unusable(format!("JSON として読めないので、上限なしにする: {error}"));
            }
        };
        let mut policy = Self::default();
        policy.note_unknown("", &root, &["default_max_running", "projects"]);
        if let Some(value) = root.get("default_max_running") {
            policy.default_max = policy.cap_of("default_max_running", value);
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

/// 企画ごとの、動いている作業の会話の数。だれが始めたかは問わない。
///
/// 数えるのは、枠を使っているもの（[`work_slots::takes_slot`]）、紐づけてから [`STARTING_SECS`] 秒の間で
/// 終わっていないもの（状態がまだ届いていないことがある）、版の切り替えで止まって、すぐ続きを頼むもの（`to_continue`）。
pub(super) fn running_by_project(
    state: &StoredState,
    background: &HashSet<SessionId>,
    to_continue: &HashSet<SessionId>,
    now: Timestamp,
) -> BTreeMap<ProjectId, u32> {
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
    let mut running = BTreeMap::new();
    for session in &state.sessions {
        let id = &session.id;
        let work = session.role == Some(deck_api::SessionRole::Work) && !is_ended(session.state);
        let counted = work_slots::takes_slot(session, background)
            || (work && (starting.contains(id) || to_continue.contains(id)));
        if !counted {
            continue;
        }
        // Issue と Track の両方に紐づいていても1件。
        for project in projects.get(id).into_iter().flatten() {
            *running.entry((*project).clone()).or_insert(0) += 1;
        }
    }
    running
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

#[cfg(test)]
mod tests {
    use deck_api::{
        AgentSession, BindingTarget, Column, Freshness, HostId, IssueNumber, OwnedProcess,
        Ownership, Priority, Provider, RepoRef, SessionRole, SessionState, TrackId, WorkBinding,
        WorkRef,
    };

    use super::super::bot_control::fenced;
    use super::super::drain::DRAINING;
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
        assert_eq!(wait_of_refusal(DRAINING), Some(StartWait::Update));
        for (message, wait) in [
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

        let policy = StartPolicy::parse(r#"{"default_max_running": -1, "projects": {}}"#);
        assert_eq!(policy.cap(&project("p")), None);
        assert_eq!(policy.problems.len(), 2);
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
        let running = running_by_project(&state, &background, &HashSet::new(), at(1_000));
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
            let running = running_by_project(&state, &none, to_continue, at(secs));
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
