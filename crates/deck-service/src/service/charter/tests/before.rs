//! 事実を `charter.rs` に寄せる前の判定（develop `2b275cd4` の写し）。動きが変わっていないことを比べるためだけに
//! 残す。根拠を残す段（#236 の段2）で消す。直さない。

use super::*;

/// `dot_writes.rs` の `DotWrite::risk`。
pub(super) fn risk(write: &DotWrite) -> RiskTier {
    match write {
        DotWrite::CreateTrack { .. } => DotWriteKind::CreateTrack.risk(),
        DotWrite::MoveTrack { .. } => DotWriteKind::MoveTrack.risk(),
        DotWrite::StartSession { .. } => DotWriteKind::StartSession.risk(),
        DotWrite::SendMessage { .. } => DotWriteKind::SendMessage.risk(),
        DotWrite::EnqueuePr { .. }
        | DotWrite::CreateIssue { .. }
        | DotWrite::ReportDeckIssue { .. }
        | DotWrite::ReviewIdea { .. } => RiskTier::Irreversible,
    }
}

/// `dot_writes.rs` の `dot_write` の、承認を挟むかを決める所。
pub(super) fn judge(
    write: &DotWrite,
    gate: Gate,
    projects: Option<&[ProjectId]>,
    state: &StoredState,
    device: bool,
) -> Verdict {
    let go_ahead =
        matches!(gate, Gate::Kind(DotWriteKind::StartSession)) && projects.is_some() && device;
    if let DotWrite::StartSession { work: started, .. } = write
        && !adopted_work(state, started)
    {
        return Verdict::AskToAdopt;
    }
    if !go_ahead && needs_approval(state, gate, projects) {
        return Verdict::Ask;
    }
    Verdict::Pass
}

/// `cloud/answer_line.rs` の `refusal` の、dot の書き込みの所。
pub(super) fn refusal(
    item: &AttentionItem,
    state: &StoredState,
    dots: &[CoordinatorRecord],
    by: By,
) -> Option<&'static str> {
    if moves_to_done(item) {
        return Some(
            "Track を Done に動かすと作業のセッションが終わり、戻せないので、Deck の画面で答える",
        );
    }
    if by == By::Gateway && !matches!(item.risk, Some(RiskTier::Read | RiskTier::ReversibleWrite)) {
        return Some(
            "公開の GitHub に書く・作業を始める・作業に送るなど、元に戻せない bot の書き込みなので、Deck の画面で答える",
        );
    }
    match undoable_dot_write(item, state, dots) {
        true => None,
        false => {
            Some("採用の範囲が広がるなど、戻しにくい bot の書き込みなので、Deck の画面で答える")
        }
    }
}

fn moves_to_done(item: &AttentionItem) -> bool {
    item.permission.as_ref().is_some_and(|permission| {
        matches!(
            serde_json::from_str(&permission.input_preview),
            Ok(DotWrite::MoveTrack {
                to: Column::Done,
                ..
            })
        )
    })
}

/// 承認の設定を見る企画の中に、`gate` が「手動」のものがあるか。
fn needs_approval(state: &StoredState, gate: Gate, projects: Option<&[ProjectId]>) -> bool {
    match gate {
        Gate::Enqueue { auto } => return !auto,
        Gate::Always => return true,
        Gate::Kind(_) | Gate::IdeaIssue => {}
    }
    let Some(projects) = projects else {
        return true;
    };
    projects.iter().any(|project| match gate {
        Gate::Kind(kind) => state
            .dot_approvals
            .iter()
            .any(|a| &a.project == project && a.mode(kind) == ApprovalMode::Manual),
        Gate::IdeaIssue => {
            ideas::mode_of(&state.idea_issue_settings, project) == ApprovalMode::Manual
        }
        Gate::Enqueue { auto } => !auto,
        Gate::Always => true,
    })
}

/// dot の書き込みの承認待ちが、許可してもやり直せるもの（表で「決める」もの）か。夜と窓口の両方の線
/// （`cloud/answer_line.rs`）が使う。
fn undoable_dot_write(
    item: &AttentionItem,
    state: &StoredState,
    dots: &[CoordinatorRecord],
) -> bool {
    let write = item
        .permission
        .as_ref()
        .and_then(|p| serde_json::from_str::<DotWrite>(&p.input_preview).ok());
    write.is_some_and(|write| dot_write_allowed(&write, item, state, dots))
}

/// dot の書き込みのうち、夜に許可するものか。
fn dot_write_allowed(
    write: &DotWrite,
    item: &AttentionItem,
    state: &StoredState,
    dots: &[CoordinatorRecord],
) -> bool {
    let track = |id: &TrackId| state.tracks.iter().find(|t| &t.id == id);
    match write {
        // 採用（Idea から先の列）は利用者だけが決める。Idea の列に作るものだけ。
        DotWrite::CreateTrack { column, .. } => *column == Column::Idea,
        // Idea から出すのは採用なので許可しない。Idea に戻すのは許可する（採用をやめる側）。
        DotWrite::MoveTrack {
            track: id, from, ..
        } => *from != Column::Idea && track(id).is_some_and(|t| t.column == *from),
        DotWrite::StartSession { work, .. } => adopted_work(state, work),
        DotWrite::SendMessage { session, .. } => sends_to_own_work(item, session, state, dots),
        // Deck の不具合の報告は、ほかの企画から公開の場所に出るので、利用者が全文を見て決める（#796）。
        DotWrite::ReportDeckIssue { .. } => false,
        // 採用した Track に足す Issue は採用でもあるので、利用者が決める。
        DotWrite::CreateIssue {
            track: Some(id), ..
        } => track(id).is_some_and(|t| !merge_queue::adopted_column(t.column)),
        DotWrite::CreateIssue { track: None, .. } => true,
        // 外の人が立てた Issue に夜中に勧めを書かない。Deck が知っていて、外の人の Issue でないものだけ。
        // `outside_author` が None なのは、Deck の名義が書いたか、名義か書いた人が読めないとき。Idea の
        // 精査（`deck-sources` の github.rs）と同じく、Deck の Issue として扱う。
        DotWrite::ReviewIdea { issues, .. } => {
            let project = dot_project(item, dots);
            !issues.is_empty()
                && issues.iter().all(|issue| {
                    state.works.iter().any(|w| {
                        same_repo(&w.work.repo, issue.repo())
                            && w.work.issue == issue.number()
                            && w.outside_author.is_none()
                            && project.as_ref().is_none_or(|p| &w.work.project == p)
                    })
                })
        }
        // マージキューは本番が追うブランチが見えないので、朝まで待たせる。
        DotWrite::EnqueuePr { .. } => false,
    }
}

/// 送り先が、頼んだ dot の企画の作業（Work）のセッションで、その作業を利用者が今も採用しているか（#852）。
///
/// 始めたときに採用していても、あとで Track を Idea に戻したりしまったりしたら送らない。企画の合う結びつきが
/// いくつもあれば、全部が採用のときだけ許す。
fn sends_to_own_work(
    item: &AttentionItem,
    session: &SessionId,
    state: &StoredState,
    dots: &[CoordinatorRecord],
) -> bool {
    let Some(project) = dot_project(item, dots) else {
        return false;
    };
    let is_work = state
        .sessions
        .iter()
        .any(|s| &s.id == session && s.role == Some(SessionRole::Work));
    let mut adopted = state
        .bindings
        .iter()
        .filter(|b| &b.session == session)
        .filter_map(|b| match &b.target {
            BindingTarget::Work(work) => {
                (work.project == project).then(|| adopted_work(state, work))
            }
            // どの作業か分からないので、利用者を待つ。
            BindingTarget::Project(p) => (*p == project).then_some(false),
            BindingTarget::Track(id) => match state.tracks.iter().find(|t| &t.id == id) {
                Some(track) => (track.project == project).then(|| {
                    track.archived_at.is_none() && merge_queue::adopted_column(track.column)
                }),
                // しまった Track は一覧にない。どの企画のものかも分からないので、採用していないと見る。
                None => Some(false),
            },
        })
        .peekable();
    is_work && adopted.peek().is_some() && adopted.all(|adopted| adopted)
}

/// 書き込みを頼んだ dot の企画（`dot_writes.rs` の `dot_requester` と同じ見つけ方）。企画を持たない
/// dot なら `None`。
fn dot_project(item: &AttentionItem, dots: &[CoordinatorRecord]) -> Option<ProjectId> {
    let by_request = item
        .permission
        .as_ref()
        .and_then(|p| dots.iter().find(|r| r.id.0 == p.request_id));
    let by_session = || {
        dots.iter()
            .find(|r| item.session.is_some() && r.session == item.session)
    };
    by_request.or_else(by_session)?.project.clone()
}
