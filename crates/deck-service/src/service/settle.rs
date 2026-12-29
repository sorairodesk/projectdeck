//! 前の実行のもの（`Unknown`）のまま残った作業セッションのうち、もう終わった作業のものを終わった
//! （`Done`）扱いにする（#378）。
//!
//! サービスを再起動すると、Deck が持っていたセッションは `Unknown` になる
//! （`Service::forget_owned_processes`、`Service::save_resumable`）。送れば `--resume` で同じ会話を
//! 起こし直せる（`revive.rs`）ので、続きのある作業はそのまま `Unknown` に残す。`Unknown` は
//! 「前の実行で止まり、送れば再開する」の意味でコード全体に使われている（`resumable`、送り先の
//! 起こし直し、順番待ちの発言）。`Interrupted` は「プロセスが生きていてターンを止めた」の意味で
//! 数えられている（ホストごとの作業の数、worktree を戻せるか）ので、プロセスのないセッションには使わない。
//!
//! 前は、作業が終わったあとも `Unknown` が「その他」に溜まり続け（本番で23件）、どれが続きのある作業か
//! 分からなかった。ここでは、作業が終わったと確かに言えるセッションだけを `Done` にする。`Done` は
//! 戻せない（再開できず、PR の知らせも届かず、worktree も片付けの対象になる）ので、迷うものは残す。
//!
//! - 終わった：開いた PR がなく、紐づいた Track がすべて Done の列にあるかしまわれている。Track に
//!   紐づかず作業（Issue）にだけ紐づくものは、その PR がすべて merge 済み。
//! - 企画から外したリポジトリの PR の写しは古いまま残るので、同じ PR の写しを、そのリポジトリを今持つ別の
//!   企画も持っていれば、そちらの状態で見る（[`latest_pr`]）。
//! - close された PR は、作り直しのことがあるので終わりと見なさない。
//! - ランタイムが持つもの、前の実行のプロセスがまだ残るもの、順番待ちの発言があるもの、止まったことを
//!   dot にまだ知らせていないもの（`report_interrupted_workers` が続きを頼むか知らせる）は触らない。
//!
//! 閉じるよう頼まれたセッションは、作業が終わったと言えなくても、もう続けないものとして `Done` にする（#1202）。
//! 今は閉じられないものは、わけを返して断る（[`Service::may_close_left`]）。

use std::borrow::Cow;

use deck_agent::AgentRuntime;
use deck_api::*;
use deck_store::{QueueTarget, StoreError, StoredState};

use super::attention_stale::latest_pr;
use super::revive::previous_process_running;
use super::{Inner, Service, conflict, lock};

/// 前の実行のもののまま残った作業セッションのうち、終わった作業のもの。`skip` が true のものは除く。
pub(super) fn settle(state: &StoredState, skip: &dyn Fn(&AgentSession) -> bool) -> Vec<SessionId> {
    let state = &*with_latest_prs(state);
    state
        .sessions
        .iter()
        .filter(|session| {
            session.state == SessionState::Unknown
                && session.role == Some(SessionRole::Work)
                && matches!(session.ownership, Ownership::Owned(_))
        })
        .filter(|session| !skip(session) && finished(state, &session.id))
        .map(|session| session.id.clone())
        .collect()
}

/// セッションの作業が終わっているか。止まった作業を dot に知らせるかの判断にも使う（`dot_workers.rs`）。
pub(super) fn work_finished(state: &StoredState, session: &SessionId) -> bool {
    finished(&with_latest_prs(state), session)
}

/// 紐づいた Track が全部 Done かしまわれていて、開いた PR もないか。Track のない作業は、前の段の PR が merge 済みで
/// 次の PR がまだないだけかもしれないので、終わったと見なさない（`update_pause.rs`）。
pub(super) fn tracks_finished(state: &StoredState, session: &SessionId) -> bool {
    state
        .tracks
        .iter()
        .any(|track| super::tracks::track_session_ids(track, &state.bindings).contains(session))
        && work_finished(state, session)
}

/// 作業の PR の状態を、いちばん新しい写しのものに替えた状態。替えるものがなければ、そのまま借りる。
fn with_latest_prs(state: &StoredState) -> Cow<'_, StoredState> {
    // 作り直した PR は番号が違うことがある。Track が番号でつないでいるので、番号は元のまま、状態だけを替える。
    let newer: Vec<(usize, PrState)> = state
        .works
        .iter()
        .enumerate()
        .filter_map(|(at, work)| {
            let latest = latest_pr(state, work)?.state;
            (work.pr.as_ref()?.state != latest).then_some((at, latest))
        })
        .collect();
    if newer.is_empty() {
        return Cow::Borrowed(state);
    }
    let mut state = state.clone();
    for (at, latest) in newer {
        if let Some(pr) = &mut state.works[at].pr {
            pr.state = latest;
        }
    }
    Cow::Owned(state)
}

/// [`work_finished`]。`state` は [`with_latest_prs`] を通したもの。
fn finished(state: &StoredState, session: &SessionId) -> bool {
    if super::dot_workers::has_open_pr(state, session) {
        return false;
    }
    let tracks: Vec<&Track> = state
        .tracks
        .iter()
        .filter(|track| super::tracks::track_session_ids(track, &state.bindings).contains(session))
        .collect();
    if !tracks.is_empty() {
        return tracks
            .iter()
            .all(|track| track.column == Column::Done || track.archived_at.is_some());
    }
    let prs: Vec<&PrRef> = state
        .bindings
        .iter()
        .filter(|b| &b.session == session)
        .filter_map(|b| match &b.target {
            BindingTarget::Work(work) => Some(work),
            BindingTarget::Track(_) | BindingTarget::Project(_) => None,
        })
        .filter_map(|work| state.works.iter().find(|w| &w.work == work))
        .filter_map(|w| w.pr.as_ref())
        .collect();
    !prs.is_empty() && prs.iter().all(|pr| pr.state == PrState::Merged)
}

impl Service {
    /// 前の実行のもののまま残った、終わった作業のセッションを終わった扱いにする。定期整理から、
    /// `runtime` のロックを持ったまま、`report_interrupted_workers` のあとに呼ぶ。
    pub(crate) fn settle_stale_sessions(&self, runtime: &mut dyn AgentRuntime) {
        let held: Vec<SessionId> = runtime
            .live_sessions()
            .into_iter()
            .chain(runtime.parked_sessions())
            .collect();
        let now = self.clock.now();
        let mut inner = lock(&self.inner);
        let Ok(state) = inner.store.state() else {
            return;
        };
        let pending = |id: &SessionId| lock(&self.dot_workers).is_recorded(id);
        let queued = |id: &SessionId| {
            // 読めなければ、残っているものとして終わらせない。
            super::send_queue::queued_in(inner.store.as_ref(), &QueueTarget::Session(id.clone()))
                .unwrap_or(true)
        };
        let done = settle(&state, &|session| {
            held.contains(&session.id)
                || pending(&session.id)
                || queued(&session.id)
                || previous_process_running(session)
                || self.guards_session(&session.id)
        });
        for id in done {
            let Some(session) = state.sessions.iter().find(|s| s.id == id).cloned() else {
                continue;
            };
            if let Err(error) = self.end_left(&mut inner, now, session) {
                eprintln!(
                    "deck-service: 終わった作業のセッション {id} を終わった扱いにできない: {error}"
                );
            }
            // 再起動で出し直した、再開の判断待ちはもう要らない。
            if let Err(error) = self.close_restart_asks_locked(&mut inner, now, &id) {
                eprintln!("deck-service: {id} の再開の判断待ちを閉じられない: {error}");
            }
        }
    }

    /// 前の実行のもののまま残ったセッションを、終わった扱いにする。
    fn end_left(
        &self,
        inner: &mut Inner,
        now: Timestamp,
        mut session: AgentSession,
    ) -> Result<(), StoreError> {
        session.state = SessionState::Done;
        session.observed = None;
        self.record(inner, now, DeckEvent::SessionUpdated(session))
    }

    /// 閉じるよう頼まれた `session` が、前の実行のもののまま残っていて、終わった扱いにしてよいか。残ったものでなければ
    /// `false`。`Done` にすると作業フォルダも片付くので、まだ使われているかもしれないものは、わけを返して断る。利用者の
    /// 発言が渡らずに残るものと、サービスが再開する統括 bot の今の会話も断る（引き継ぎのあとに残った古い会話は閉じられる）。
    pub(super) fn may_close_left(
        &self,
        runtime: &dyn AgentRuntime,
        session: &AgentSession,
    ) -> Result<bool, ApiError> {
        let id = &session.id;
        if session.state != SessionState::Unknown
            || runtime.live_sessions().contains(id)
            || runtime.parked_sessions().contains(id)
        {
            return Ok(false);
        }
        let current = |entry: &crate::coordinator::DotEntry| entry.session().as_ref() == Some(id);
        if lock(&self.dots).values().any(current) {
            return Err(conflict(
                "統括 bot の会話は、Deck が再開するので、閉じられない",
            ));
        }
        if previous_process_running(session) {
            return Err(conflict(
                "前の実行のプロセスがまだ動いているので、閉じられない。少し待ってからもう一度閉じる",
            )
            .with_hint(ApiErrorHint::RetryLater));
        }
        if self.guards_session(id) {
            return Err(conflict(
                "この会話の Codex が、まだ終わったと確かめられないので、閉じられない。確かめられたら、Deck が終わりにする（PC を再起動すると確かめられる）",
            )
            .with_hint(ApiErrorHint::RetryLater));
        }
        // 守りがなくても、残っていないとは言えない（`executor_guard.rs` の `left_codex`）。
        if session.provider == Provider::Codex {
            return Err(conflict(
                "この会話の Codex が残っているか分からず、待っても確かめられないので、閉じられない",
            ));
        }
        // bot の発言は、終わったあとに片付ける（`drop_bot_messages_to_ended`）。
        let target = QueueTarget::Session(id.clone());
        if !lock(&self.inner).store.queued_messages(&target)?.is_empty() {
            return Err(conflict(
                "まだ渡していない発言が順番待ちに残っているので、閉じられない。発言を取り消してから、もう一度閉じる",
            ));
        }
        Ok(true)
    }

    /// [`Self::may_close_left`] で確かめたセッションを、まだ残っていれば、終わった扱いにする。
    pub(super) fn close_left(&self, id: &SessionId) -> Result<(), ApiError> {
        let now = self.clock.now();
        let mut inner = lock(&self.inner);
        let session = self.find_session(&inner, id)?;
        if session.state == SessionState::Unknown {
            self.end_left(&mut inner, now, session)?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(secs: i64) -> Timestamp {
        Timestamp::from_unix_secs(1_796_117_400 + secs).unwrap()
    }

    fn repo() -> RepoRef {
        RepoRef {
            owner: "o".into(),
            name: "r".into(),
        }
    }

    fn track(id: &str, issue: u32, column: Column) -> Track {
        Track {
            id: TrackId(id.into()),
            project: ProjectId("p".into()),
            title: "T".into(),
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

    fn work(issue: u32, pr: Option<PrState>) -> WorkSummary {
        WorkSummary {
            outside_author: None,
            triage: None,
            work: WorkRef {
                project: ProjectId("p".into()),
                repo: repo(),
                issue: IssueNumber(issue),
            },
            title: "W".into(),
            column: Column::InProgress,
            priority: None,
            tags: vec![],
            pr: pr.map(|state| PrRef {
                number: issue * 10,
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

    fn session(id: &str, state: SessionState, role: SessionRole) -> AgentSession {
        AgentSession {
            id: SessionId(id.into()),
            provider: Provider::ClaudeCode,
            role: Some(role),
            ownership: Ownership::Owned(OwnedProcess { pid: 0 }),
            state,
            observed: None,
            freshness: Freshness::Stale,
            host: HostId("h".into()),
            cwd: Some("/tmp".into()),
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

    fn to_track(track: &str, session: &str) -> WorkBinding {
        WorkBinding {
            target: BindingTarget::Track(TrackId(track.into())),
            session: SessionId(session.into()),
        }
    }

    fn to_work(issue: u32, session: &str) -> WorkBinding {
        WorkBinding {
            target: BindingTarget::Work(work(issue, None).work),
            session: SessionId(session.into()),
        }
    }

    fn ids(names: &[&str]) -> Vec<SessionId> {
        names.iter().map(|n| SessionId((*n).into())).collect()
    }

    fn none(_: &AgentSession) -> bool {
        false
    }

    fn unknown(id: &str) -> AgentSession {
        session(id, SessionState::Unknown, SessionRole::Work)
    }

    #[test]
    fn only_work_on_done_or_archived_tracks_without_an_open_pr_is_ended() {
        let mut archived = track("archived", 4, Column::InProgress);
        archived.archived_at = Some(at(1));
        let state = StoredState {
            tracks: vec![
                track("done", 1, Column::Done),
                // PR が merge されても、Track が Done でなければ続きがあるかもしれない（Issue が複数など）。
                track("merged", 2, Column::InProgress),
                // Done に動かしたが PR がまだ開いている。PR の知らせを受けるので残す。
                track("done-open", 3, Column::Done),
                archived,
                track("going", 5, Column::InProgress),
            ],
            works: vec![
                work(1, Some(PrState::Merged)),
                work(2, Some(PrState::Merged)),
                work(3, Some(PrState::Open)),
                work(4, None),
                work(5, None),
                work(6, Some(PrState::Merged)),
                // close された PR は作り直すことがあるので、終わりと見なさない。
                work(7, Some(PrState::Closed)),
            ],
            sessions: [
                "s-done",
                "s-merged",
                "s-done-open",
                "s-archived",
                "s-going",
                "s-work-merged",
                "s-work-closed",
                "s-unbound",
            ]
            .iter()
            .map(|id| unknown(id))
            .collect(),
            bindings: vec![
                to_track("done", "s-done"),
                to_track("merged", "s-merged"),
                to_track("done-open", "s-done-open"),
                to_track("archived", "s-archived"),
                to_track("going", "s-going"),
                to_work(6, "s-work-merged"),
                to_work(7, "s-work-closed"),
            ],
            ..StoredState::default()
        };
        assert_eq!(
            settle(&state, &none),
            ids(&["s-done", "s-archived", "s-work-merged"])
        );
    }

    /// 企画 `p` から外したリポジトリの PR は、保存では開いたまま。同じ PR を、そのリポジトリを今持つ企画 `q`
    /// も持っていれば、そちらの状態で決める（#894）。
    #[test]
    fn a_pr_copy_from_the_project_that_holds_the_repository_wins() {
        let project = |id: &str, repos: Vec<RepoRef>| ProjectSummary {
            id: ProjectId(id.into()),
            name: id.into(),
            column: Column::Todo,
            active: true,
            icon_version: None,
            priority: None,
            tags: vec![],
            kinds: vec![],
            tone: None,
            hue: None,
            repos,
            updated_at: None,
        };
        let mut other = repo();
        other.name = "other".into();
        let copies = |old: PrState, fresh: PrState| {
            let mut held = work(1, Some(fresh));
            held.work.project = ProjectId("q".into());
            vec![work(1, Some(old)), held]
        };
        let mut state = StoredState {
            projects: vec![project("p", vec![other]), project("q", vec![repo()])],
            tracks: vec![track("done", 1, Column::Done)],
            works: copies(PrState::Open, PrState::Merged),
            sessions: vec![unknown("on-track"), unknown("on-work")],
            bindings: vec![to_track("done", "on-track"), to_work(1, "on-work")],
            ..StoredState::default()
        };
        assert_eq!(settle(&state, &none), ids(&["on-track", "on-work"]));
        // 止まった作業を bot に知らせるかの判断も同じ。
        for id in ["on-track", "on-work"] {
            assert!(work_finished(&state, &SessionId(id.into())), "{id}");
        }
        // 同じ Issue の PR が作り直されて開いていれば、番号が違っても続きがある。PR だけをつないだ Track でも同じ。
        let mut remade = state.clone();
        remade.works = copies(PrState::Merged, PrState::Open);
        remade.works[1].pr.as_mut().unwrap().number = 12;
        assert!(settle(&remade, &none).is_empty());
        remade.works[0].pr.as_mut().unwrap().state = PrState::Open;
        remade.tracks[0].links = vec![TrackLink {
            item: TrackItem::Pr(GitHubItem::new(repo(), IssueNumber(10))),
            origin: LinkOrigin::Manual,
        }];
        assert!(settle(&remade, &none).is_empty());
        // Track のない作業だけのセッションも同じ。
        state.tracks.clear();
        state.bindings.remove(0);
        assert_eq!(settle(&state, &none), ids(&["on-work"]));
        // 今持つ企画の写しで開いていれば残す。今持つ企画がなければ、保存の状態のまま決める。
        state.works = copies(PrState::Merged, PrState::Open);
        assert!(settle(&state, &none).is_empty());
        state.works = copies(PrState::Open, PrState::Merged);
        state.projects.pop();
        assert!(settle(&state, &none).is_empty());
    }

    #[test]
    fn a_session_reached_through_a_tracks_issue_follows_that_track() {
        let state = StoredState {
            tracks: vec![
                track("done", 1, Column::Done),
                track("going", 2, Column::InProgress),
            ],
            works: vec![work(1, None), work(2, Some(PrState::Merged))],
            sessions: vec![unknown("a"), unknown("b")],
            bindings: vec![to_work(1, "a"), to_work(2, "b")],
            ..StoredState::default()
        };
        assert_eq!(settle(&state, &none), ids(&["a"]));
    }

    #[test]
    fn only_owned_unknown_work_sessions_not_skipped_are_ended() {
        let mut external = unknown("external");
        external.ownership = Ownership::External(ExternalSession {
            source: ExternalSource::AgentsCli,
        });
        let sessions = vec![
            session("working", SessionState::Working, SessionRole::Work),
            session("interrupted", SessionState::Interrupted, SessionRole::Work),
            session("chat", SessionState::Unknown, SessionRole::Chat),
            unknown("skipped"),
            external,
            unknown("ended"),
        ];
        let bindings = sessions.iter().map(|s| to_track("done", &s.id.0)).collect();
        let state = StoredState {
            tracks: vec![track("done", 1, Column::Done)],
            works: vec![work(1, None)],
            sessions,
            bindings,
            ..StoredState::default()
        };
        let skip = |s: &AgentSession| s.id.0 == "skipped";
        assert_eq!(settle(&state, &skip), ids(&["ended"]));
    }

    #[test]
    fn a_session_on_two_tracks_is_ended_only_when_both_are_done() {
        let state = StoredState {
            tracks: vec![
                track("a", 1, Column::Done),
                track("b", 2, Column::InProgress),
            ],
            works: vec![work(1, None), work(2, None)],
            sessions: vec![unknown("s")],
            bindings: vec![to_track("a", "s"), to_track("b", "s")],
            ..StoredState::default()
        };
        assert!(settle(&state, &none).is_empty());
    }
}
