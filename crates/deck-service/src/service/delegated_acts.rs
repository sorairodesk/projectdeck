//! 利用者に聞かずに行った、bot の書き込みの記録（`<data_dir>/delegated-acts.jsonl`、#236）。
//!
//! - 1件1行。いつ・どの企画で・何を・どの決まりで行ったかと、戻し方。利用者が許可したものと、断ったものは書かない。
//! - 作業を始める頼みが待ちに入ったら `waiting` を1行、始まったら同じ ID で `started`（動いている会話に頼んだが、届いたか
//!   分からなければ `unconfirmed`）を1行足す。待っている間の ID
//!   は、順番待ちの頼み（`start_queue.rs`）か、自動の開始の控え（`start_waits.rs`）に付けて置く。
//! - 前の版に戻していた間にその版が始めた分は、始まった行がない。`dropped` と読む前に、待ちのあとで始まった同じ
//!   Track と Issue の作業の会話を探し、あれば `started` と読む（[`Begun`]。ファイルには書き足さない）。
//! - 書けなくても、書き込みは止めない。題と戻し方は、秘密を伏せてから書く。指示の本文は書かない。
//! - [`MAX_BYTES`] を超えたら、新しいほうの半分を残す。読めない行は飛ばす。
//!
//! 見る口は `delegation.rs`。

use std::collections::{BTreeMap, HashMap, HashSet};
use std::fs;
use std::hash::{BuildHasher, RandomState};
use std::io;

use deck_api::*;
use deck_store::StoredState;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use super::dot_writes::DotWrite;
use super::overnight_decide::{undo_start, undo_write};
use super::start_round::waits_auto;
use super::start_waits::Unasked;
use super::{Service, charter, internal, lock, start_log};
use crate::redact::{Found, redact_in_place};

/// 記録のファイル（`<data_dir>` の下）。
pub(crate) const DELEGATED_ACTS_FILE: &str = "delegated-acts.jsonl";

/// ファイルの大きさの上限（バイト）。
const MAX_BYTES: u64 = 4 << 20;

/// 行の形の版。
const VERSION: u32 = 1;

/// 記録の1行。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct Line {
    v: u32,
    /// 待ちの行と、始めた行を結ぶ。
    id: String,
    at: Timestamp,
    projects: Vec<ProjectId>,
    op: BotOp,
    basis: ActBasis,
    state: ActState,
    #[serde(default)]
    target: ActTarget,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    undo: Option<String>,
}

/// 書き込みの答え（[`Service::run_dot_write`] など）から、結果を読む。何も行っていなければ `None`。
fn state_of(value: &Value) -> Option<ActState> {
    match value["status"].as_str()? {
        "done" => Some(ActState::Done),
        "waiting" => Some(ActState::Waiting),
        super::dot_writes::UNCONFIRMED => Some(ActState::Unconfirmed),
        "partial" => Some(ActState::Partial),
        _ => None,
    }
}

/// 書き込みの企画（紐づけから決まらないもの）。
fn own_project(write: &DotWrite) -> Option<&ProjectId> {
    match write {
        DotWrite::CreateTrack { project, .. }
        | DotWrite::MoveTrack { project, .. }
        | DotWrite::CreateIssue { project, .. }
        | DotWrite::ReportDeckIssue { project, .. }
        | DotWrite::ReviewIdea { project, .. }
        | DotWrite::EnqueuePr { project, .. } => Some(project),
        DotWrite::StartSession { work, .. } => Some(&work.project),
        DotWrite::SendMessage { .. } => None,
    }
}

fn issue_of(work: &WorkRef) -> String {
    GitHubItem::new(work.repo.clone(), work.issue).to_string()
}

/// `write` の対象。行って分かったもの（作った Track と Issue、始めたセッション）は `value` から読む。
fn target_of(write: &DotWrite, value: &Value, state: &StoredState) -> ActTarget {
    let title_of = |id: &TrackId| {
        let mut tracks = state.tracks.iter();
        tracks.find(|t| &t.id == id).map(|t| t.title.clone())
    };
    let text = |value: &Value| value.as_str().map(str::to_owned);
    match write {
        DotWrite::CreateTrack { title, .. } => ActTarget {
            track: text(&value["track"]["id"]).map(TrackId),
            title: Some(title.clone()),
            ..ActTarget::default()
        },
        DotWrite::MoveTrack { track, title, .. } => ActTarget {
            track: Some(track.clone()),
            title: Some(title.clone()),
            ..ActTarget::default()
        },
        DotWrite::StartSession { track, work, .. } => ActTarget {
            track: Some(track.clone()),
            title: title_of(track),
            issues: vec![issue_of(work)],
            session: text(&value["session"]).map(SessionId),
            ..ActTarget::default()
        },
        DotWrite::SendMessage { session, .. } => ActTarget {
            session: Some(session.clone()),
            ..ActTarget::default()
        },
        DotWrite::CreateIssue { track, title, .. } => {
            let number = value["issue"]["number"].as_u64();
            let made = value["repo"].as_str().zip(number);
            ActTarget {
                track: text(&value["track"]).map(TrackId).or(track.clone()),
                title: Some(title.clone()),
                issues: made
                    .map(|(repo, number)| format!("{repo}#{number}"))
                    .into_iter()
                    .collect(),
                ..ActTarget::default()
            }
        }
        DotWrite::ReportDeckIssue { title, .. } => ActTarget {
            title: Some(title.clone()),
            ..ActTarget::default()
        },
        DotWrite::ReviewIdea { track, issues, .. } => ActTarget {
            track: Some(track.clone()),
            title: title_of(track),
            issues: issues.iter().map(ToString::to_string).collect(),
            ..ActTarget::default()
        },
        DotWrite::EnqueuePr { pr, .. } => ActTarget {
            pr: Some(pr.to_string()),
            ..ActTarget::default()
        },
    }
}

/// この版が始めた記録のない、作業の会話。前の版が待ちの頼みを始めたものかもしれない。
#[derive(Debug, Clone)]
struct Begun {
    session: SessionId,
    track: TrackId,
    issue: String,
    at: Timestamp,
}

/// 作業の Issue と Track の両方につながる会話のうち、`logged`（この版が始めたもの）にないもの。ほかの会話から
/// 分けたものや引き継いだもの（`parent` がある）は、前からの会話の続きなので除く。
fn begun_in(state: &StoredState, logged: &HashSet<SessionId>) -> Vec<Begun> {
    let mut found = Vec::new();
    for session in &state.sessions {
        let Some(at) = session.started_at else {
            continue;
        };
        if session.role != Some(SessionRole::Work)
            || session.parent.is_some()
            || logged.contains(&session.id)
        {
            continue;
        }
        let own = || state.bindings.iter().filter(|b| b.session == session.id);
        for binding in own() {
            let BindingTarget::Work(work) = &binding.target else {
                continue;
            };
            for other in own() {
                if let BindingTarget::Track(track) = &other.target {
                    found.push(Begun {
                        session: session.id.clone(),
                        track: track.clone(),
                        issue: issue_of(work),
                        at,
                    });
                }
            }
        }
    }
    found
}

/// 待ちの行 `line` の頼みで始まった会話。待ちより後で、同じ Track と Issue の次の頼み（`until`）より前に始まり、
/// ほかの行が持っていないもののうち、最初のもの。
fn begun_for<'a>(
    begun: &'a [Begun],
    line: &Line,
    until: Option<Timestamp>,
    claimed: &HashSet<SessionId>,
) -> Option<&'a Begun> {
    let track = line.target.track.as_ref()?;
    let issue = line.target.issues.first()?;
    begun
        .iter()
        .filter(|b| &b.track == track && b.issue.eq_ignore_ascii_case(issue))
        .filter(|b| b.at > line.at && until.is_none_or(|until| b.at < until))
        .filter(|b| !claimed.contains(&b.session))
        .min_by_key(|b| b.at)
}

/// 新しい順に、`project` のもの（省けば全部）を `shown` 件まで。待ちの行と始めた行は1件にまとめる。`waiting` に
/// ない待ちは、`begun` に始まった会話があれば始まったもの、なければ始めずにやめたもの。
fn latest(
    text: &str,
    project: Option<&ProjectId>,
    waiting: &HashSet<String>,
    begun: &[Begun],
    shown: usize,
) -> Vec<DelegatedAct> {
    let mut started: BTreeMap<String, Line> = BTreeMap::new();
    let mut acts = Vec::new();
    let lines: Vec<Line> = text
        .lines()
        .filter_map(|line| serde_json::from_str(line).ok())
        .collect();
    let mut claimed: HashSet<SessionId> = lines
        .iter()
        .filter_map(|line| line.target.session.clone())
        .collect();
    // Track と Issue ごとの、今見ている行より新しい頼みの時刻。
    let mut newer: HashMap<(TrackId, String), Timestamp> = HashMap::new();
    for mut line in lines.into_iter().rev() {
        if acts.len() >= shown {
            break;
        }
        if project.is_some_and(|project| !line.projects.contains(project)) {
            continue;
        }
        let mut started_at = None;
        let request = line.op == BotOp::StartSession
            && matches!(
                line.state,
                ActState::Waiting | ActState::Done | ActState::Partial
            );
        let key = line.target.track.clone().zip(line.target.issues.first());
        let until = key
            .filter(|_| request)
            .and_then(|(track, issue)| newer.insert((track, issue.to_ascii_lowercase()), line.at));
        match line.state {
            // 待ちの行とまとめる。待ちの行が古くて消えていれば、終わりに拾う。
            ActState::Started => {
                started.insert(line.id.clone(), line);
                continue;
            }
            // 頼んだその場で始める作業は、届いたか分からないことがない。
            ActState::Unconfirmed if line.op == BotOp::StartSession => {
                started.insert(line.id.clone(), line);
                continue;
            }
            ActState::Waiting => match started.remove(&line.id) {
                Some(after) => {
                    started_at = Some(after.at);
                    line = Line {
                        at: line.at,
                        ..after
                    };
                }
                None if !waiting.contains(&line.id) => {
                    match begun_for(begun, &line, until, &claimed) {
                        Some(found) => {
                            claimed.insert(found.session.clone());
                            line.state = ActState::Started;
                            line.undo = line.target.title.as_deref().map(undo_start);
                            line.target.session = Some(found.session.clone());
                            started_at = Some(found.at);
                        }
                        None => line.state = ActState::Dropped,
                    }
                }
                None => {}
            },
            _ => {}
        }
        acts.push(shown_act(line, started_at));
    }
    if acts.len() < shown {
        let alone = started.into_values().map(|line| {
            let at = line.at;
            shown_act(line, Some(at))
        });
        acts.extend(alone);
        acts.sort_by_key(|act| std::cmp::Reverse(act.at));
        acts.truncate(shown);
    }
    acts
}

fn shown_act(line: Line, started_at: Option<Timestamp>) -> DelegatedAct {
    DelegatedAct {
        at: line.at,
        projects: line.projects,
        op: line.op,
        basis: line.basis,
        state: line.state,
        target: line.target,
        started_at,
        undo: line.undo,
    }
}

impl Service {
    fn log_act(&self, mut line: Line) {
        let mut found = Found::default();
        for text in line.target.title.iter_mut().chain(&mut line.undo) {
            redact_in_place(text, &mut found);
        }
        if let Err(error) = start_log::append(&self.delegated_acts_file, &line, MAX_BYTES) {
            eprintln!("deck-service: 聞かずに行った書き込みの記録を書けない: {error}");
        }
    }

    /// 利用者に聞かずに行った `write` を、`basis` で行ったものとして残す。`value` は行った答え。切り詰めと追記が
    /// 重ならないよう、`runtime` を持って呼ぶ（`inner` は持たない）。
    pub(super) fn record_unasked(
        &self,
        write: &DotWrite,
        basis: ActBasis,
        mut projects: Vec<ProjectId>,
        state: &StoredState,
        value: &Value,
    ) {
        let Some(done) = state_of(value) else {
            return;
        };
        if projects.is_empty() {
            projects.extend(own_project(write).cloned());
        }
        // 作業のセッションは、Issue と Track の両方につながっている。
        projects.sort();
        projects.dedup();
        let at = self.clock.now();
        let random = RandomState::new().hash_one(at.unix_secs());
        let id = format!("{:x}-{random:016x}", at.unix_secs());
        let waits = done == ActState::Waiting;
        if let DotWrite::StartSession { track, .. } = write
            && waits
        {
            let unasked = Unasked {
                act: id.clone(),
                basis,
            };
            // 区画の待ち（ふさいでいる Track が付く）なら自動の開始に、ほかは順番待ちに入っている。
            if value["holders"].is_array() {
                self.set_unasked_auto(track, unasked);
            } else {
                lock(&self.start_queue).set_unasked(track, Some(unasked));
            }
        }
        self.log_act(Line {
            v: VERSION,
            id,
            at,
            projects,
            op: charter::op(write),
            basis,
            state: done,
            target: target_of(write, value, state),
            undo: undo_write(write, state).filter(|_| !waits),
        });
    }

    fn set_unasked_auto(&self, track: &TrackId, unasked: Unasked) {
        let state = match lock(&self.inner).store.state() {
            Ok(state) => state,
            Err(error) => {
                eprintln!("deck-service: 聞かずに受けた {track} の待ちを残せない: {error}");
                return;
            }
        };
        if let Some(track) = state.tracks.iter().find(|t| &t.id == track) {
            lock(&self.start_waits).set_unasked(track, unasked);
        }
    }

    /// 作業を始める頼み `write` を `run` で行う。同じ Track の順番待ちにあった頼みはこれに代わり、始まらなかったことに
    /// なるので、聞かずに受けた印を外す。断られて前の頼みがまだ待っていれば戻す。`runtime` を持って呼ぶ。
    pub(super) fn replacing_unasked<T>(
        &self,
        write: &DotWrite,
        run: impl FnOnce() -> Result<T, ApiError>,
    ) -> Result<T, ApiError> {
        let DotWrite::StartSession { track, work, .. } = write else {
            return run();
        };
        let before = {
            let mut queue = lock(&self.start_queue);
            // 同じ Track の別の Issue の作業の待ちは、これが始まっても代わらない（#1719・#1848）。これが順番待ちに入って
            // 替わるときは、印も一緒に消える（`StartQueue::push`）。
            let beside = queue.waits_other(track, work);
            (!beside).then(|| queue.set_unasked(track, None)).flatten()
        };
        let result = run();
        if result.is_err() && before.is_some() {
            lock(&self.start_queue).set_unasked(track, before);
        }
        result
    }

    /// `track`（始める前のもの）の自動の開始が始まったか、届いたか分からない。聞かずに受けた頼みなら残す。
    pub(super) fn note_unasked_auto(&self, track: &Track, session: &SessionId, state: ActState) {
        let unasked = {
            let mut waits = lock(&self.start_waits);
            let unasked = waits.unasked(track).cloned();
            waits.drop_asked(&track.id);
            unasked
        };
        if let Some(unasked) = unasked {
            self.note_unasked_started(track, unasked, session, state);
        }
    }

    /// 聞かずに受けて待っていた `track` の頼みが始まった。`inner` を持たずに呼ぶ。
    pub(super) fn note_unasked_started(
        &self,
        track: &Track,
        unasked: Unasked,
        session: &SessionId,
        state: ActState,
    ) {
        // 自動の開始は Issue を選び直すことがあるので、頼みでなく、始まった会話から読む。
        let bindings = lock(&self.inner).store.state().map(|state| state.bindings);
        let own = bindings.unwrap_or_default().into_iter();
        let issues = own
            .filter(|b| &b.session == session)
            .filter_map(|b| match &b.target {
                BindingTarget::Work(work) => Some(issue_of(work)),
                BindingTarget::Project(_) | BindingTarget::Track(_) => None,
            })
            .collect();
        self.log_act(Line {
            v: VERSION,
            id: unasked.act,
            at: self.clock.now(),
            projects: vec![track.project.clone()],
            op: BotOp::StartSession,
            basis: unasked.basis,
            state,
            target: ActTarget {
                track: Some(track.id.clone()),
                title: Some(track.title.clone()),
                issues,
                session: Some(session.clone()),
                ..ActTarget::default()
            },
            undo: (state == ActState::Started).then(|| undo_start(&track.title)),
        });
    }

    /// 聞かずに受けて、まだ待っている頼みの ID。
    fn unasked_waits(&self, state: &StoredState) -> HashSet<String> {
        let mut found: HashSet<String> = lock(&self.start_queue)
            .unasked()
            .map(|unasked| unasked.act.clone())
            .collect();
        let waits = lock(&self.start_waits);
        let autos = state.tracks.iter().filter(|track| waits_auto(track));
        found.extend(autos.filter_map(|track| Some(waits.unasked(track)?.act.clone())));
        found
    }

    /// 聞かずに行った書き込みの、新しいもの。
    pub(super) fn delegated_acts(
        &self,
        state: &StoredState,
        project: Option<&ProjectId>,
    ) -> Result<Vec<DelegatedAct>, ApiError> {
        let text = match fs::read(&self.delegated_acts_file) {
            Ok(bytes) => String::from_utf8_lossy(&bytes).into_owned(),
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
            Err(error) => {
                return Err(internal(format!(
                    "聞かずに行った書き込みの記録を読めなかった: {error}"
                )));
            }
        };
        let waiting = self.unasked_waits(state);
        // この版の記録を読めなければ、どの会話を前の版が始めたのか分からないので、探さない。
        let begun = self.logged_starts();
        let begun = begun.map(|logged| begun_in(state, &logged));
        Ok(latest(
            &text,
            project,
            &waiting,
            &begun.unwrap_or_default(),
            DELEGATED_ACTS_SHOWN,
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(secs: i64) -> Timestamp {
        Timestamp::from_unix_secs(1_796_117_400 + secs).unwrap()
    }

    fn line(secs: i64, id: &str, project: &str, state: ActState) -> String {
        let line = Line {
            v: VERSION,
            id: id.into(),
            at: at(secs),
            projects: vec![ProjectId(project.into())],
            op: BotOp::StartSession,
            basis: ActBasis::GoAhead,
            state,
            target: ActTarget::default(),
            undo: (state != ActState::Waiting).then(|| "戻し方".into()),
        };
        serde_json::to_string(&line).unwrap()
    }

    #[test]
    fn a_queued_pr_is_named_with_its_repository() {
        let repo = RepoRef {
            owner: "o".into(),
            name: "r".into(),
        };
        let write = DotWrite::EnqueuePr {
            project: ProjectId("p".into()),
            pr: GitHubItem::new(repo, IssueNumber(7)),
            requested_by: CoordinatorId("dot".into()),
        };
        let state = StoredState::default();
        let target = target_of(&write, &Value::Null, &state);
        assert_eq!(target.pr.as_deref(), Some("o/r#7"));
        assert_eq!(own_project(&write), Some(&ProjectId("p".into())));
        // merge 先を本番が追うかが分からないので、戻し方は書かない。
        assert_eq!(undo_write(&write, &state), None);
    }

    #[test]
    fn a_wait_and_its_start_read_as_one() {
        let text = [
            line(-9, "z", "q", ActState::Started),
            line(0, "a", "p", ActState::Waiting),
            line(1, "b", "p", ActState::Waiting),
            line(2, "c", "p", ActState::Waiting),
            line(3, "d", "q", ActState::Done),
            line(9, "a", "p", ActState::Started),
            "読めない行".into(),
            r#"{"v":9,"id":"x","at":"2026-12-24T00:00:00Z","projects":[],"op":"まだ知らない種類"}"#
                .into(),
        ]
        .join("\n");
        let waiting = HashSet::from(["b".to_owned()]);
        let states = |project: Option<&str>, shown| {
            let project = project.map(|p| ProjectId(p.into()));
            latest(&text, project.as_ref(), &waiting, &[], shown)
                .into_iter()
                .map(|act| (act.at, act.state, act.started_at, act.undo.is_some()))
                .collect::<Vec<_>>()
        };
        let all = [
            (at(3), ActState::Done, None, true),
            (at(2), ActState::Dropped, None, false),
            (at(1), ActState::Waiting, None, false),
            (at(0), ActState::Started, Some(at(9)), true),
            // 待ちの行は、切り詰めで消えた。
            (at(-9), ActState::Started, Some(at(-9)), true),
        ];
        assert_eq!(states(None, 50), all);
        assert_eq!(states(None, 2), all[..2]);
        assert_eq!(states(Some("p"), 50), all[1..4]);
        assert!(states(Some("r"), 50).is_empty());
    }

    /// 頼み直しで代わった待ちがあるとき、後から始まった1つの会話は新しい頼みのもの。頼み直しより前に始まった会話は
    /// 古い頼みのもの。
    #[test]
    fn a_conversation_goes_to_the_request_it_followed() {
        let wait = |secs, id: &str| {
            let mut wait: Line =
                serde_json::from_str(&line(secs, id, "p", ActState::Waiting)).unwrap();
            wait.target.track = Some(TrackId("t".into()));
            wait.target.issues = vec!["O/r#1".into()];
            serde_json::to_string(&wait).unwrap()
        };
        let text = [wait(0, "a"), wait(10, "b")].join("\n");
        let states = |secs| {
            let begun = [Begun {
                session: SessionId("s".into()),
                track: TrackId("t".into()),
                issue: "o/r#1".into(),
                at: at(secs),
            }];
            latest(&text, None, &HashSet::new(), &begun, 50)
                .into_iter()
                .map(|act| act.state)
                .collect::<Vec<_>>()
        };
        assert_eq!(states(20), [ActState::Started, ActState::Dropped]);
        assert_eq!(states(5), [ActState::Dropped, ActState::Started]);
        assert_eq!(states(0), [ActState::Dropped, ActState::Dropped]);
    }
}
