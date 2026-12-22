//! もう答えの要らない判断待ちを閉じる（#798）。
//!
//! 判断待ちの多くは期限で閉じない（`hold`）。聞いた相手の作業が別の道で終わっても、だれも閉じなければ、
//! 看板の「判断待ち」の印と件数にずっと残る。ここでは定期整理のたびに今の状態だけを見て、**答えても
//! もう何も起きない**と言い切れる判断待ちを閉じる。覚えは持たないので、この版より前から残っているものも、
//! 入れ替えたあとの最初の回で片付く。
//!
//! # 閉じるもの
//!
//! 「作業が終わった」は、紐づく Track がすべて、判断待ちを開いたあとに Done になった・しまわれた・企画から
//! 外したリポジトリだけをつないでいる（これから先、状態が新しくならない）、のどれかであること（[`Over`]）。
//! セッションに返す答えと CI の直しでは、Done でも開いた PR が残っていれば、終わったことにしない。
//!
//! | 判断待ち | 閉じるとき |
//! |---|---|
//! | 再起動のあとの「作業を再開するか」（`restart_permission.rs`） | セッションがないか終わった。作業が終わった。同じ作業を、あとから始めた別のセッションが続けている。作業中の Track がないまま [`RESTART_ASK_KEEP_SECS`]（7日）答えがない |
//! | worktree のフックの承認（`worktree_hooks.rs`） | セッションがないか終わった。作業が終わった |
//! | CI の直しを止めた知らせ（`fix_loop.rs`） | 作業が終わった（CI が通った、PR が閉じたときは `fix_loop.rs` が閉じる） |
//! | クラウドのエージェントの質問 | Track が Done かしまわれた（エージェントはもう答えを読めない） |
//! | bot の書き込みの承認（`dot_writes.rs`） | 始める Track の作業が終わった。動かす・送る・キューに入れる先が変わっていて、許可しても断られる（[`write_reason`]） |
//! | 前の版の「main へ進めるか」 | いつでも（Deck はもう main を進めない） |
//!
//! 再開の確認の7日は、答えの代わりに何かを決めるのではない。閉じてもセッションはそのままで、送れば同じ
//! 会話を再開できる。作業中の Track の分は、7日たっても閉じない。閉じると取り残しの見張り（`stall_watch.rs`）が
//! 動き出し、利用者が決めていない再開を bot に勧めてしまうため。作業中でない Track（Todo・Preview など）と、
//! Track のない作業では、閉じたあとを引き継いで知らせるものはない。
//!
//! worktree のフックの承認は、セッションが終わったあとに答えても、同じ clone の次の作業から効く。それでも
//! 閉じるのは、次の作業が同じフックに当たればまた聞くため（承認しない側に倒れる）。
//!
//! # 閉じないもの
//!
//! - bot の質問（`ask_user`）と「使っていいよ」の頼み：bot の会話は引き継がれ、質問は Track に結びつか
//!   ないので、もう要らないかを Deck は言い切れない。要らなくなった質問は、bot が `supersede_asks` で
//!   失効させる。
//! - PR が merge・close されただけの作業の再開の確認：Refs の PR のあとに続きがあることも、close した PR を
//!   作り直すこともある。Issue も閉じれば Track が Done になり（`tracks/done.rs`）、そこで閉じる。
//! - 足りないテストの案（`merge_queue/test_ideas.rs`）：PR が merge されたあとでも、案を Track にするかを選べる。
//! - 予算の知らせ（`budget_policy.rs`）：次の期間のものを出すときに差し替えるだけで、この整理では見ていない。
//! - 止まりとぶつかりの知らせ、CLI の権限の確認、ハーネス・アカウントなどの確認：それぞれの見張りが
//!   自分で閉じる。
//!
//! # 閉じ方
//!
//! `dismissed` と `resolution: superseded`（失効）にし、理由を取り下げの理由（`DismissAnswer::reason`）に
//! 残す。どれも前からある値なので、前の版でも読める。閉じた一覧には「失効（理由）」と出る。利用者の答えとは
//! `runtime` のロックで順に処理し、先に閉じたほうが勝つ。承認待ちを閉じたことは、頼んだ bot に知らせる。

use deck_agent::AgentRuntime;
use deck_api::*;
use deck_store::StoredState;

use super::dot_writes::{DotWrite, dot_requester, same_repo};
use super::stall_watch::track_prs;
use super::{Inner, Service, is_dot_write, is_ended, lock, merge_queue, tracks};
use super::{restart_permission, worktree_hooks};

/// 再起動のあとの「作業を再開するか」に答えがないまま、開いておく長さ（7日）。
pub(super) const RESTART_ASK_KEEP_SECS: i64 = 7 * 24 * 60 * 60;

/// CI の直しを止めた判断待ちの ID の頭（`fix_loop.rs` の `fix_stop_id`）。
const FIX_STOP_PREFIX: &str = "fix-loop:";

/// もう要らなくなった判断待ちを、理由を残して失効させる出来事。
pub(super) fn unneeded(id: &AttentionId, reason: &str, now: Timestamp) -> DeckEvent {
    DeckEvent::AttentionResolved(AttentionResolved {
        id: id.clone(),
        status: AttentionStatus::Dismissed,
        answer: Some(AttentionAnswer::Dismiss(DismissAnswer {
            reason: Some(reason.to_owned()),
        })),
        resolved_at: now,
        resolution: Some(AttentionResolution::Superseded),
    })
}

/// 判断待ちを閉じてよいかを決めるときに見るもの。
struct Look<'a> {
    state: &'a StoredState,
    /// Track が、その時刻かあとに Done でない列にいたことがあるか（列の移り変わりの記録から読む）。
    was_open: &'a dyn Fn(&TrackId, Timestamp) -> bool,
}

impl std::ops::Deref for Look<'_> {
    type Target = StoredState;
    fn deref(&self) -> &StoredState {
        self.state
    }
}

/// リポジトリが企画から外れているか。外れたリポジトリの Issue と PR はもう取得しないので、保存に残る状態は
/// 古いまま変わらない。別の企画へ移したリポジトリは、そちらの取得で新しくなるので外れたことにしない。企画か
/// リポジトリの一覧が分からなければ `false`。
pub(super) fn repo_left(state: &StoredState, project: &ProjectId, repo: &RepoRef) -> bool {
    state
        .projects
        .iter()
        .find(|p| &p.id == project)
        .is_some_and(|p| !p.repos.is_empty())
        && !state
            .projects
            .iter()
            .flat_map(|p| &p.repos)
            .any(|own| same_repo(own, repo))
}

/// Track の作業が終わっている理由。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Over {
    Done,
    Archived,
    /// つないだ Issue と PR が、どれも企画から外したリポジトリのもの。
    RepoLeft,
}

impl Over {
    fn reason(self) -> &'static str {
        match self {
            Over::Done => "Track が Done になった",
            Over::Archived => "Track がしまわれた",
            Over::RepoLeft => "企画から外したリポジトリの作業",
        }
    }
}

/// Track の作業が、`since`（判断待ちを開いた時刻）のあとに終わったか。聞いたときにもう Done だった Track は、
/// 開け直す作業のことがあるので、終わったと見なさない。更新の時刻は題やタグを変えても進むので、列の記録で
/// 確かめる（更新が前なら、列も変わっていないので読まない）。
fn track_over(state: &Look<'_>, track: &Track, since: Timestamp) -> Option<Over> {
    if track.archived_at.is_some() {
        return Some(Over::Archived);
    }
    if track.column == Column::Done {
        return (track.updated_at >= since && (state.was_open)(&track.id, since))
            .then_some(Over::Done);
    }
    let mut items = track
        .links
        .iter()
        .filter_map(|link| link.item.github())
        .peekable();
    (items.peek().is_some() && items.all(|item| repo_left(state, &track.project, item.repo())))
        .then_some(Over::RepoLeft)
}

/// ID の Track の作業が終わっているか。保存の一覧はしまった Track を含まないので、ないものはしまわれている。
fn track_id_over(state: &Look<'_>, id: &TrackId, since: Timestamp) -> Option<Over> {
    match state.tracks.iter().find(|t| &t.id == id) {
        Some(track) => track_over(state, track, since),
        None => Some(Over::Archived),
    }
}

/// Track に開いた PR（Draft を含む）があるか。企画から外したリポジトリの PR は、保存の状態が開いたまま
/// 変わらないので数えない。
fn has_open_pr(state: &StoredState, track: &Track) -> bool {
    let prs = track_prs(track, state);
    state.works.iter().any(|w| {
        w.work.project == track.project
            && w.pr.as_ref().is_some_and(|pr| {
                matches!(pr.state, PrState::Open | PrState::Draft)
                    && prs.iter().any(|item| {
                        item.number().0 == pr.number && same_repo(item.repo(), &w.work.repo)
                    })
            })
            && !repo_left(state, &track.project, &w.work.repo)
    })
}

/// 続きのある作業を途中で閉じないための [`track_over`]。Done でも、開いた PR が残っていれば終わっていない
/// （止まったセッションを片付ける `settle.rs` と同じ見方）。
fn settled_over(state: &Look<'_>, track: &Track, since: Timestamp) -> Option<Over> {
    track_over(state, track, since).filter(|over| *over != Over::Done || !has_open_pr(state, track))
}

/// セッションに紐づく Track の作業が、すべて終わっているか。Track に紐づかなければ `None`。
fn session_work_over(state: &Look<'_>, session: &SessionId, since: Timestamp) -> Option<Over> {
    let mut over = None;
    for track in &state.tracks {
        if tracks::track_session_ids(track, &state.bindings).contains(session) {
            over = Some(settled_over(state, track, since)?);
        }
    }
    let archived = state.bindings.iter().any(|b| {
        &b.session == session
            && matches!(&b.target, BindingTarget::Track(id)
                if !state.tracks.iter().any(|t| &t.id == id))
    });
    over.or(archived.then_some(Over::Archived))
}

/// 作業（Issue）をつないだ Track が、すべて終わっているか。
fn work_over(state: &Look<'_>, work: &WorkRef, since: Timestamp) -> Option<Over> {
    if repo_left(state, &work.project, &work.repo) {
        return Some(Over::RepoLeft);
    }
    let mut over = None;
    for track in state.tracks.iter().filter(|t| t.project == work.project) {
        let linked = track.links.iter().any(|link| {
            matches!(&link.item, TrackItem::Issue(item)
                if item.number() == work.issue && same_repo(item.repo(), &work.repo))
        });
        if linked {
            over = Some(settled_over(state, track, since)?);
        }
    }
    over
}

/// セッションの作業を、`since` のあとに始めた別の作業セッションが続けているか。同じ Issue の作業どうし、
/// Issue に紐づかなければ同じ Track の作業どうしを見る（1つの Track で Issue ごとに分けて進めている作業を
/// 取り違えない）。失敗で終わったものは、続けたことにしない。
fn taken_over(state: &StoredState, session: &SessionId, since: Timestamp) -> bool {
    let targets = |id: &SessionId, works: bool| -> Vec<&BindingTarget> {
        state
            .bindings
            .iter()
            .filter(|b| &b.session == id)
            .map(|b| &b.target)
            .filter(|target| match target {
                BindingTarget::Work(_) => works,
                BindingTarget::Track(_) => !works,
                BindingTarget::Project(_) => false,
            })
            .collect()
    };
    let by_work = !targets(session, true).is_empty();
    let mine = targets(session, by_work);
    state.sessions.iter().any(|other| {
        &other.id != session
            && other.role == Some(SessionRole::Work)
            && other.state != SessionState::Failed
            && other.started_at.is_some_and(|at| at > since)
            && targets(&other.id, by_work)
                .iter()
                .any(|target| mine.contains(target))
    })
}

/// セッションに紐づく Track に、作業中の列のものがあるか。
fn in_progress(state: &StoredState, session: &SessionId) -> bool {
    state.tracks.iter().any(|track| {
        track.column == Column::InProgress
            && tracks::track_session_ids(track, &state.bindings).contains(session)
    })
}

/// セッションに答えを返す判断待ちで、返す先がもうないか、作業が終わっている理由。
fn session_reason(state: &Look<'_>, item: &AttentionItem) -> Option<&'static str> {
    let id = item.session.as_ref()?;
    match state.sessions.iter().find(|s| &s.id == id) {
        None => Some("作業のセッションがもうない"),
        Some(session) if is_ended(session.state) => Some("作業のセッションが終わった"),
        Some(_) => session_work_over(state, id, item.created_at).map(Over::reason),
    }
}

/// bot の書き込みの承認で、許可する意味がもうない理由。始める Track の作業が終わったか、`dot_writes.rs` が
/// 行うときに確かめることに当たって、許可しても断られるとき。読めない内容は `None`（閉じない）。
fn write_reason(state: &Look<'_>, item: &AttentionItem) -> Option<&'static str> {
    let preview = &item.permission.as_ref()?.input_preview;
    let write: DotWrite = serde_json::from_str(preview).ok()?;
    let column = |id: &TrackId| state.tracks.iter().find(|t| &t.id == id).map(|t| t.column);
    match &write {
        DotWrite::StartSession { track, .. } => {
            track_id_over(state, track, item.created_at).map(Over::reason)
        }
        DotWrite::MoveTrack { track, from, .. } => match column(track) {
            None => Some(Over::Archived.reason()),
            Some(now) if now != *from => Some("頼んだあとで Track の列が変わった"),
            Some(_) => None,
        },
        DotWrite::ReviewIdea { track, .. } => match column(track) {
            None => Some(Over::Archived.reason()),
            Some(Column::Idea) => None,
            Some(_) => Some("Track がもう Idea の列にない"),
        },
        DotWrite::SendMessage { session, .. } => {
            match state.sessions.iter().find(|s| &s.id == session) {
                None => Some("送る先のセッションがもうない"),
                Some(target) if is_ended(target.state) => Some("送る先のセッションが終わった"),
                Some(_) => None,
            }
        }
        DotWrite::EnqueuePr { project, pr, .. } => {
            let found = state.works.iter().find_map(|w| {
                w.pr.as_ref().filter(|p| {
                    p.number == pr.number().0
                        && &w.work.project == project
                        && same_repo(&w.work.repo, pr.repo())
                })
            })?;
            match found.state {
                PrState::Merged => Some("PR が merge された"),
                PrState::Closed => Some("PR が閉じた"),
                PrState::Open | PrState::Draft => None,
            }
        }
        DotWrite::CreateTrack { .. }
        | DotWrite::CreateIssue { .. }
        | DotWrite::ReportDeckIssue { .. } => None,
    }
}

/// クラウドのエージェントの質問の ID（`cloud-ask:<Track>:<時刻>`）から、聞いた Track。
fn cloud_asker(id: &AttentionId) -> Option<TrackId> {
    let (_, rest) = id.0.split_once(':')?;
    let (track, _) = rest.rsplit_once(':')?;
    Some(TrackId(track.to_owned()))
}

/// もう答えの要らない判断待ちなら、その理由（利用者に見せる）。まだ要るもの、分からないものは `None`。
fn stale_reason(state: &Look<'_>, item: &AttentionItem, now: Timestamp) -> Option<String> {
    let id = &item.id;
    if item.status != AttentionStatus::Open {
        return None;
    }
    let reason = if merge_queue::is_promote(id) {
        Some("Deck は main を進めなくなった")
    } else if is_dot_write(id) {
        write_reason(state, item)
    } else if super::is_cloud_ask(id) {
        // 企画から外したリポジトリでも、クラウドの作業は続けられるので、Done とおしまいだけを見る。
        cloud_asker(id)
            .and_then(|track| track_id_over(state, &track, item.created_at))
            .filter(|over| *over != Over::RepoLeft)
            .map(Over::reason)
    } else if worktree_hooks::is_hook_ask(id) {
        session_reason(state, item)
    } else if id.0.starts_with(FIX_STOP_PREFIX) {
        item.work
            .as_ref()
            .and_then(|work| work_over(state, work, item.created_at))
            .map(Over::reason)
    } else if restart_permission::is_restart_ask(id) {
        let session = item.session.as_ref()?;
        session_reason(state, item).or_else(|| {
            if taken_over(state, session, item.created_at) {
                Some("同じ作業を別のセッションが続けている")
            } else if item.created_at.secs_until(now) >= RESTART_ASK_KEEP_SECS
                && !in_progress(state, session)
            {
                Some("7日答えがなく、作業中でもない。セッションに送れば、いつでも再開できる")
            } else {
                None
            }
        })
    } else {
        None
    };
    reason.map(str::to_owned)
}

/// 承認待ちを閉じたことを、頼んだ bot に知らせる文。
fn closed_write_text(item: &AttentionItem, reason: &str) -> String {
    format!(
        "［Deck からの自動の知らせ］承認を頼んだ操作は、もう行えなくなったので、利用者が答える前に Deck が\
         承認待ちを閉じました。何も行っていません。\n頼んだこと: {}\n理由: {reason}\n\
         まだ要るなら、今の状態を確かめてから頼み直してください。",
        item.ask
    )
}

impl Service {
    /// もう答えの要らない判断待ちを、理由を残して閉じる。定期整理から、`runtime` のロックを持ったまま、
    /// 終わった作業のセッションを片付けた（`settle_stale_sessions`）あとに呼ぶ。
    pub(crate) fn close_stale_attention(&self, runtime: &mut dyn AgentRuntime) {
        let now = self.clock.now();
        let mut told: Vec<(CoordinatorId, String)> = Vec::new();
        {
            let mut inner = lock(&self.inner);
            for (item, reason) in find_stale(&inner, now) {
                if let Err(error) = self.record(&mut inner, now, unneeded(&item.id, &reason, now)) {
                    eprintln!(
                        "deck-service: もう要らない判断待ち {} を閉じられない: {error}",
                        item.id
                    );
                    continue;
                }
                eprintln!(
                    "deck-service: もう要らない判断待ち {} を閉じた: {reason}",
                    item.id
                );
                if is_dot_write(&item.id)
                    && let Ok(Some(coordinator)) = dot_requester(&mut inner, &item)
                {
                    told.push((coordinator, closed_write_text(&item, &reason)));
                }
            }
        }
        for (coordinator, text) in told {
            self.queue_dot_result(runtime, &coordinator, text);
        }
    }
}

/// 今閉じてよい判断待ちと、その理由。もう行ったのに閉じる記録だけができていない承認待ちは、「行っていない」と
/// 言えないので残す（利用者がもう一度許可すると、行わずに閉じる）。
fn find_stale(inner: &Inner, now: Timestamp) -> Vec<(AttentionItem, String)> {
    let state = match inner.store.state() {
        Ok(state) => state,
        Err(error) => {
            eprintln!("deck-service: 判断待ちを読めない: {error}");
            return Vec::new();
        }
    };
    let was_open = |track: &TrackId, since: Timestamp| {
        let Some(until) = Timestamp::from_unix_secs(now.unix_secs() + 1) else {
            return false;
        };
        match inner.store.track_columns(since, until) {
            Ok(rows) => rows
                .iter()
                .any(|row| &row.track == track && row.column != Column::Done),
            Err(error) => {
                eprintln!("deck-service: Track の列の記録を読めない: {error}");
                false
            }
        }
    };
    let look = Look {
        state: &state,
        was_open: &was_open,
    };
    state
        .open_attention
        .iter()
        .filter(|item| !inner.performed_dot_writes.contains(&item.id))
        .filter_map(|item| Some((item.clone(), stale_reason(&look, item, now)?)))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    const T: i64 = 1_796_117_400;
    const DAY: i64 = 24 * 60 * 60;

    fn at(offset: i64) -> Timestamp {
        Timestamp::from_unix_secs(T + offset).unwrap()
    }

    fn repo(name: &str) -> RepoRef {
        RepoRef {
            owner: "o".into(),
            name: name.into(),
        }
    }

    fn issue(repo_name: &str, number: u32) -> TrackLink {
        TrackLink {
            item: TrackItem::Issue(GitHubItem::new(repo(repo_name), IssueNumber(number))),
            origin: LinkOrigin::Auto,
        }
    }

    fn track(id: &str, column: Column, links: Vec<TrackLink>) -> Track {
        Track {
            id: TrackId(id.into()),
            project: ProjectId("p".into()),
            title: id.into(),
            column,
            priority: None,
            tags: vec![],
            links,
            created_at: at(-DAY),
            updated_at: at(60),
            archived_at: None,
            after: vec![],
            auto_start: None,
            lanes: vec![],
            model: None,
        }
    }

    fn session(id: &str, state: SessionState, started: i64) -> AgentSession {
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
            name: None,
            model: None,
            effort: None,
            permission_mode: None,
            cli_version: None,
            parent: None,
            usage: None,
            context_tokens: None,
            last_message_preview: None,
            started_at: Some(at(started)),
            restart_handling: None,
        }
    }

    fn on_track(session: &str, track: &str) -> WorkBinding {
        WorkBinding {
            session: SessionId(session.into()),
            target: BindingTarget::Track(TrackId(track.into())),
        }
    }

    fn work_ref(number: u32) -> WorkRef {
        WorkRef {
            project: ProjectId("p".into()),
            repo: repo("r"),
            issue: IssueNumber(number),
        }
    }

    fn on_work(session: &str, number: u32) -> WorkBinding {
        WorkBinding {
            session: SessionId(session.into()),
            target: BindingTarget::Work(work_ref(number)),
        }
    }

    fn project(repos: &[&str]) -> ProjectSummary {
        ProjectSummary {
            id: ProjectId("p".into()),
            name: "P".into(),
            column: Column::Todo,
            active: true,
            icon_version: None,
            priority: None,
            tags: vec![],
            kinds: vec![],
            tone: None,
            hue: None,
            repos: repos.iter().map(|name| repo(name)).collect(),
            updated_at: None,
        }
    }

    /// `at(0)` に開いた判断待ち。
    fn ask(id: &str, session: Option<&str>) -> AttentionItem {
        AttentionItem {
            id: AttentionId(id.into()),
            kind: AttentionKind::Decision,
            status: AttentionStatus::Open,
            ask: "どうする".into(),
            options: vec!["A".into(), "B".into()],
            multi_select: false,
            recommended: None,
            work: None,
            session: session.map(|id| SessionId(id.into())),
            permission: None,
            answer: None,
            created_at: at(0),
            resolved_at: None,
            deadline: None,
            on_timeout: TimeoutDefault::Hold,
            premise: None,
            replaces: None,
            resolution: None,
            risk: None,
            by_policy: None,
            reversal: None,
            display: None,
        }
    }

    fn write_ask(write: &DotWrite) -> AttentionItem {
        let mut item = ask("dot-write:1-2", Some("dot"));
        item.kind = AttentionKind::Permission;
        item.permission = Some(PermissionRequest {
            request_id: "project-p".into(),
            tool_name: "t".into(),
            tool_use_id: None,
            block_id: None,
            input_preview: serde_json::to_string(write).unwrap(),
            truncation: None,
            blocked_path: None,
        });
        item
    }

    /// 作業中の Track `a`（#1）と、前の実行で止まった作業セッション `s`。
    fn stopped() -> StoredState {
        StoredState {
            projects: vec![project(&["r"])],
            tracks: vec![track("a", Column::InProgress, vec![issue("r", 1)])],
            sessions: vec![session("s", SessionState::Unknown, -60)],
            bindings: vec![on_track("s", "a")],
            ..StoredState::default()
        }
    }

    const RESTART: &str = "restart-perm:permission:s:1";

    fn reason(state: &StoredState, item: &AttentionItem) -> Option<String> {
        reason_at(state, item, at(120))
    }

    /// 列の記録は、どの Track も判断待ちを開いたときは Done でなかったものとする。
    fn reason_at(state: &StoredState, item: &AttentionItem, now: Timestamp) -> Option<String> {
        let look = Look {
            state,
            was_open: &|_, _| true,
        };
        stale_reason(&look, item, now)
    }

    fn work(number: u32, pr: u32, pr_state: PrState) -> WorkSummary {
        WorkSummary {
            outside_author: None,
            triage: None,
            work: work_ref(number),
            title: "W".into(),
            column: Column::InProgress,
            priority: None,
            tags: vec![],
            pr: Some(PrRef {
                number: pr,
                url: String::new(),
                state: pr_state,
                head_sha: None,
                ci: None,
                origin: None,
            }),
            updated_at: None,
        }
    }

    #[test]
    fn a_resume_ask_stays_while_its_stopped_work_can_still_go_on() {
        let mut state = stopped();
        let item = ask(RESTART, Some("s"));
        assert_eq!(reason(&state, &item), None);
        // Refs の PR が merge されただけでは、続きがあるかもしれないので残す。
        state.works.push(work(1, 10, PrState::Merged));
        assert_eq!(reason(&state, &item), None);
        // Todo に戻した作業も、まだ続けられる。
        state.tracks[0].column = Column::Todo;
        assert_eq!(reason(&state, &item), None);
    }

    #[test]
    fn a_resume_ask_closes_when_its_session_or_track_is_over() {
        let item = ask(RESTART, Some("s"));
        for ended in [SessionState::Done, SessionState::Failed] {
            let mut state = stopped();
            state.sessions[0].state = ended;
            assert!(
                reason(&state, &item)
                    .unwrap()
                    .contains("セッションが終わった")
            );
        }
        let mut state = stopped();
        state.sessions.clear();
        assert!(reason(&state, &item).unwrap().contains("もうない"));

        let mut state = stopped();
        state.tracks[0].column = Column::Done;
        assert!(reason(&state, &item).unwrap().contains("Done"));
        // 聞いたときにもう Done だった Track（開け直す作業）は、終わったことにしない。
        state.tracks[0].updated_at = at(-1);
        assert_eq!(reason(&state, &item), None);

        // 更新は聞いたあとでも、列の記録で聞く前から Done なら（題やタグを変えただけなら）残す。
        state.tracks[0].updated_at = at(60);
        let look = Look {
            state: &state,
            was_open: &|_, _| false,
        };
        assert_eq!(stale_reason(&look, &item, at(120)), None);
        // Done でも、開いた PR が残っていれば続きがある。
        state.works = vec![work(1, 10, PrState::Draft)];
        assert_eq!(reason(&state, &item), None);
        state.works = vec![work(1, 10, PrState::Merged)];
        assert!(reason(&state, &item).is_some());
        // 外したリポジトリの PR は、開いたまま変わらないので数えない。
        state.works = vec![work(1, 10, PrState::Open)];
        state.projects = vec![project(&["new"])];
        assert!(reason(&state, &item).is_some());

        // しまった Track は、保存の一覧に出ない。
        let mut state = stopped();
        state.tracks.clear();
        assert!(reason(&state, &item).unwrap().contains("しまわれた"));
    }

    #[test]
    fn a_session_on_two_tracks_waits_until_both_are_over() {
        let mut state = stopped();
        state.tracks[0].column = Column::Done;
        state
            .tracks
            .push(track("b", Column::InProgress, vec![issue("r", 2)]));
        state.bindings.push(on_track("s", "b"));
        let item = ask(RESTART, Some("s"));
        assert_eq!(reason(&state, &item), None);
        // 片方がしまわれていても、もう片方が作業中なら残す。
        state.tracks.remove(0);
        assert_eq!(reason(&state, &item), None);
        state.tracks[0].column = Column::Done;
        assert!(reason(&state, &item).is_some());
    }

    #[test]
    fn a_track_that_only_links_repositories_the_project_dropped_is_over() {
        let item = ask(RESTART, Some("s"));
        let mut state = stopped();
        state.projects = vec![project(&["new"])];
        assert!(reason(&state, &item).unwrap().contains("外したリポジトリ"));
        // 別の企画へ移しただけのリポジトリは、そちらの取得で新しくなり続ける。
        let mut other = project(&["R"]);
        other.id = ProjectId("q".into());
        state.projects.push(other);
        assert_eq!(reason(&state, &item), None);
        state.projects.pop();
        // 今のリポジトリの Issue も1つつないでいれば、終わったことにしない。
        state.tracks[0].links.push(issue("NEW", 5));
        assert_eq!(reason(&state, &item), None);
        // リポジトリの一覧が分からない企画では決めない。
        state.tracks[0].links.pop();
        state.projects = vec![project(&[])];
        assert_eq!(reason(&state, &item), None);
        state.projects.clear();
        assert_eq!(reason(&state, &item), None);
    }

    #[test]
    fn a_resume_ask_closes_when_a_later_session_took_the_same_work_over() {
        let item = ask(RESTART, Some("s"));
        let mut state = stopped();
        state
            .sessions
            .push(session("next", SessionState::Working, 30));
        state.bindings.push(on_track("next", "a"));
        assert!(reason(&state, &item).unwrap().contains("別のセッション"));
        // 失敗で終わったものは、続けたことにしない。聞く前から動いていたものも違う。
        state.sessions[1].state = SessionState::Failed;
        assert_eq!(reason(&state, &item), None);
        state.sessions[1] = session("next", SessionState::Working, -30);
        assert_eq!(reason(&state, &item), None);

        // 1つの Track で Issue ごとに分けた作業は、同じ Issue のものだけを見る。
        state.sessions[1] = session("next", SessionState::Working, 30);
        state.bindings.push(on_work("s", 1));
        state.bindings.push(on_work("next", 2));
        assert_eq!(reason(&state, &item), None);
        state.bindings.push(on_work("next", 1));
        assert!(reason(&state, &item).is_some());
    }

    #[test]
    fn a_resume_ask_nobody_answers_closes_after_a_week() {
        let mut state = stopped();
        let item = ask(RESTART, Some("s"));
        let after = |state: &StoredState, secs| reason_at(state, &item, at(secs));
        // 作業中の Track の分は、答えるまで残す（閉じると、利用者が決めていない再開を bot に勧めてしまう）。
        assert_eq!(after(&state, RESTART_ASK_KEEP_SECS * 9), None);
        for column in [Column::Todo, Column::Preview] {
            state.tracks[0].column = column;
            assert_eq!(after(&state, RESTART_ASK_KEEP_SECS - 1), None);
            let closed = after(&state, RESTART_ASK_KEEP_SECS).unwrap();
            assert!(closed.contains("再開できる"), "{column:?}");
        }
        // フックの承認は、作業が続いていれば何日でも待つ。
        let hook = ask("worktree-hook:s:abc", Some("s"));
        assert!(worktree_hooks::is_hook_ask(&hook.id));
        assert_eq!(
            reason_at(&state, &hook, at(RESTART_ASK_KEEP_SECS * 9)),
            None
        );
    }

    #[test]
    fn asks_the_deck_cannot_judge_stay_open() {
        let mut state = stopped();
        state.tracks[0].column = Column::Done;
        state.sessions[0].state = SessionState::Done;
        let late = at(DAY * 365);
        for id in [
            "dot-ask:project-p:1-2",
            "dot-go:project-p:1",
            "permission:s:1",
            "stall:left:p:1",
            "overlap-pair:1",
            "unknown:1",
        ] {
            assert_eq!(reason_at(&state, &ask(id, Some("s")), late), None, "{id}");
        }
        // もう閉じたものには触らない。
        let mut closed = ask(RESTART, Some("s"));
        closed.status = AttentionStatus::Answered;
        assert_eq!(reason_at(&state, &closed, late), None);
    }

    #[test]
    fn a_cloud_ask_closes_with_its_track() {
        let mut state = stopped();
        let item = ask("cloud-ask:a:1-2", None);
        assert_eq!(reason(&state, &item), None);
        state.projects = vec![project(&["new"])];
        assert_eq!(reason(&state, &item), None);
        state.tracks[0].column = Column::Done;
        assert!(reason(&state, &item).unwrap().contains("Done"));
        state.tracks.clear();
        assert!(reason(&state, &item).unwrap().contains("しまわれた"));
    }

    #[test]
    fn a_stopped_fix_loop_closes_when_its_work_is_over() {
        let pr = GitHubItem::new(repo("r"), IssueNumber(7));
        let id = super::super::fix_loop::fix_stop_id(&pr, "abc");
        let mut item = ask(&id.0, None);
        assert!(item.id.0.starts_with(FIX_STOP_PREFIX));
        item.work = Some(work_ref(1));
        let mut state = stopped();
        assert_eq!(reason(&state, &item), None);
        state.tracks[0].column = Column::Done;
        assert!(reason(&state, &item).is_some());
        state.works = vec![work(1, 7, PrState::Open)];
        assert_eq!(reason(&state, &item), None, "PR が開いていれば続きを選べる");
        state.works.clear();
        // Track のない作業は決めない。企画から外したリポジトリの作業は閉じる。
        state.tracks.clear();
        assert_eq!(reason(&state, &item), None);
        state.projects = vec![project(&["new"])];
        assert!(reason(&state, &item).unwrap().contains("外したリポジトリ"));
    }

    #[test]
    fn the_old_question_about_main_always_closes() {
        let item = ask("merge-queue-promote:o/r:abc", None);
        assert!(merge_queue::is_promote(&item.id));
        assert!(reason(&StoredState::default(), &item).is_some());
    }

    #[test]
    fn a_write_waiting_for_approval_closes_once_it_can_no_longer_be_done() {
        let start = write_ask(&DotWrite::StartSession {
            track: TrackId("a".into()),
            work: work_ref(1),
            prompt: "x".into(),
            model: None,
            effort: None,
            lanes: None,
            host: None,
        });
        let mut state = stopped();
        assert_eq!(reason(&state, &start), None);
        state.tracks[0].column = Column::Done;
        assert!(reason(&state, &start).is_some());
        state.tracks[0].updated_at = at(-1);
        assert_eq!(reason(&state, &start), None, "開け直す頼みは残す");

        let moved = write_ask(&DotWrite::MoveTrack {
            project: ProjectId("p".into()),
            track: TrackId("a".into()),
            title: "a".into(),
            from: Column::InProgress,
            to: Column::Done,
            reason: None,
        });
        let mut state = stopped();
        assert_eq!(reason(&state, &moved), None);
        state.tracks[0].column = Column::Preview;
        assert!(reason(&state, &moved).unwrap().contains("列が変わった"));

        let send = write_ask(&DotWrite::SendMessage {
            session: SessionId("s".into()),
            text: "続けて".into(),
        });
        let mut state = stopped();
        assert_eq!(
            reason(&state, &send),
            None,
            "止まったものは起こし直して送れる"
        );
        state.sessions[0].state = SessionState::Done;
        assert!(reason(&state, &send).is_some());

        // 内容を読めない承認待ちは閉じない。
        let mut broken = write_ask(&DotWrite::SendMessage {
            session: SessionId("s".into()),
            text: "続けて".into(),
        });
        broken.permission.as_mut().unwrap().input_preview = "{}".into();
        assert_eq!(reason(&state, &broken), None);
    }

    #[test]
    fn queueing_a_pr_closes_once_the_pr_is_merged_or_closed() {
        let item = write_ask(&DotWrite::EnqueuePr {
            project: ProjectId("p".into()),
            pr: GitHubItem::new(repo("R"), IssueNumber(10)),
            requested_by: CoordinatorId("project-p".into()),
        });
        let mut state = stopped();
        assert_eq!(reason(&state, &item), None, "知らない PR では決めない");
        for (pr_state, closes) in [
            (PrState::Open, false),
            (PrState::Draft, false),
            (PrState::Merged, true),
            (PrState::Closed, true),
        ] {
            state.works = vec![work(1, 10, pr_state)];
            assert_eq!(reason(&state, &item).is_some(), closes, "{pr_state:?}");
        }
    }
}
