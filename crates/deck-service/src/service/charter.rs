//! bot の書き込みを、どこまで聞かずに任せてよいかの事実（#236）。書き込み1つについて、どこへ届くか・戻せるか・
//! 採用になるか・まとめての許しでは越えない線に当たるかを、ここ1か所で答える。
//!
//! 使う側は、ここの答えを受けて「行う・聞く」を選ぶだけにする。
//!
//! - bot が頼んだとき（`dot_writes.rs` の `dot_write`）：[`judge`]。利用者が企画と種類を選んだ設定か、
//!   「使っていいよ」で通るものだけを、聞かずに行う。通した決まりは、記録（`delegated_acts.rs`）に残す。
//! - おやすみモードの夜の答えと、窓口（Duet・Muse）からの答え（`cloud/answer_line.rs`）：[`limit_of`]。線に
//!   当たるものは、利用者が Deck の画面で答えるまで待つ。
//!
//! 新しい書き込みを足したら、下の `match` が全部埋まるまでビルドが通らない。中身を読めないものと知らない種類は、
//! 聞く側にする。

use deck_api::*;
use deck_store::{CoordinatorRecord, StoredState};

use super::dot_writes::{DotWrite, Gate, adopted_work, same_repo};
use super::{ideas, merge_queue};

pub(super) fn op(write: &DotWrite) -> BotOp {
    match write {
        DotWrite::CreateTrack { .. } => BotOp::CreateTrack,
        DotWrite::MoveTrack { .. } => BotOp::MoveTrack,
        DotWrite::StartSession { .. } => BotOp::StartSession,
        DotWrite::SendMessage { .. } => BotOp::SendMessage,
        DotWrite::CreateIssue { .. } => BotOp::CreateIssue,
        DotWrite::ReviewIdea { .. } => BotOp::ReviewIdea,
        DotWrite::ReportDeckIssue { .. } => BotOp::ReportDeckIssue,
        DotWrite::EnqueuePr { .. } => BotOp::EnqueuePr,
    }
}

/// 書き込みが届く先。作業の枝と PR、Issue、Deck 自身のリポジトリは公開で、Issue は立てた人や watch している人に
/// 通知が届く。Deck 自身のリポジトリには、ほかの企画の中身が混じりうる。
pub(super) fn reach(op: BotOp) -> BotReach {
    match op {
        BotOp::CreateTrack | BotOp::MoveTrack => BotReach::Deck,
        BotOp::StartSession | BotOp::SendMessage => BotReach::Work,
        BotOp::CreateIssue | BotOp::ReviewIdea => BotReach::Issues,
        BotOp::ReportDeckIssue => BotReach::DeckRepo,
        BotOp::EnqueuePr => BotReach::MergeTarget,
    }
}

/// 判断待ちに添えるリスクの段階。「外へ出るが戻せる」を言い表す値はないので、Deck の外へ届くものはどれも
/// 「元に戻せない」とする（企画の設定で見せる [`DotWriteKind::risk`] と同じ）。段階は添えるだけで、dot の
/// 書き込みは `risk_policy` にかかわらず、企画の承認の設定と利用者の答えで決める。
pub(super) fn risk(write: &DotWrite) -> RiskTier {
    match reach(op(write)) {
        BotReach::Deck => RiskTier::ReversibleWrite,
        BotReach::Work | BotReach::Issues | BotReach::DeckRepo | BotReach::MergeTarget => {
            RiskTier::Irreversible
        }
    }
}

/// 行ったあとに戻せるか。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Undo {
    /// すぐ戻せる（元の列に戻す、セッションを止めて PR を閉じる、Issue を閉じる、コメントを消す）。届いた通知は
    /// 戻らない。
    Now,
    Never,
    Unknown,
}

fn undo(write: &DotWrite) -> Undo {
    match write {
        // Done に動かすと、定期の整理が作業のセッションを終わりにし（`settle.rs`）、列を戻しても戻らない。
        DotWrite::MoveTrack {
            to: Column::Done, ..
        } => Undo::Never,
        DotWrite::CreateTrack { .. }
        | DotWrite::MoveTrack { .. }
        | DotWrite::StartSession { .. }
        | DotWrite::SendMessage { .. }
        | DotWrite::CreateIssue { .. }
        | DotWrite::ReviewIdea { .. } => Undo::Now,
        // ほかの企画の中身を公開すると、消しても取り消せない（#796）。
        DotWrite::ReportDeckIssue { .. } => Undo::Never,
        // merge 先を本番が追うかが、Deck から見えない。
        DotWrite::EnqueuePr { .. } => Undo::Unknown,
    }
}

/// Track を `from` から `to` に動かすのが採用（Idea・Done から、Todo・作業中・Preview へ）か。採用は利用者だけが
/// 決める。マージキューの判定（#319）は、この列を利用者が採用した印として見る。
pub(super) fn move_adopts(from: Column, to: Column) -> bool {
    !merge_queue::adopted_column(from) && merge_queue::adopted_column(to)
}

/// 行うと、利用者がまだ採用していない仕事を採用したことになるか。
///
/// [`limit`] との食い違いで、気をつけるものが2つある。
///
/// - 作業のセッションに送るのは、採用を取り消した作業へでも、ここでは採用と数えない。止めるのは、夜と窓口では
///   [`limit`]、bot が頼んだときは [`judge`]（#1636）。
/// - Done から採用の列へ動かすのは採用だが、[`limit`] には当たらない。bot からは頼む所と行う所の両方で断るので
///   （[`move_adopts`]）、承認待ちにならない。[`limit`] だけを見て任せるときは、ここも見る。
pub(super) fn adopts(write: &DotWrite, state: &StoredState) -> bool {
    match write {
        DotWrite::CreateTrack { column, .. } => merge_queue::adopted_column(*column),
        DotWrite::MoveTrack { from, to, .. } => move_adopts(*from, *to),
        // 公開のリポジトリでだれでも立てられる Issue を、bot が承認なしに始めない（#299）。
        DotWrite::StartSession { work, .. } => !adopted_work(state, work),
        // 採用した Track に足した Issue は、bot が承認なしに始められるようになる。
        DotWrite::CreateIssue { track, .. } => track
            .as_ref()
            .and_then(|id| find_track(state, id))
            .is_some_and(|track| merge_queue::adopted_column(track.column)),
        DotWrite::SendMessage { .. }
        | DotWrite::ReportDeckIssue { .. }
        | DotWrite::ReviewIdea { .. }
        | DotWrite::EnqueuePr { .. } => false,
    }
}

/// まとめての許し（おやすみモード）と、代わりに運ぶ答え（窓口）では越えない線。当たったものは利用者を待つ。
/// 利用者が企画と種類を1つずつ選んだ設定（[`judge`]）は、この線では狭めない。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Limit {
    /// 中身を読めない。知らない種類も。
    Unreadable,
    /// Track を Done に動かす。
    ToDone,
    /// ほかの、戻せないか、戻せるか分からないもの。
    CannotUndo,
    /// Track を Idea の外に作るか、Idea から出す。
    PastIdea,
    /// 頼んだあとで Track が動いたか、なくなった。
    TrackChanged,
    /// 採用していない仕事を始めるか、採用した Track に Issue を足す。
    Adopts,
    /// 送り先が、自分の企画の、今も採用している作業のセッションでない。
    NotOwnWork,
    /// 外の人の Issue か、Deck が知らない Issue に書く。
    OthersIssue,
}

/// `write` が当たる線。なければ `None`。`project` は頼んだ bot の企画（全体の bot か、分からなければ `None`）。
fn limit(write: &DotWrite, project: Option<&ProjectId>, state: &StoredState) -> Option<Limit> {
    if undo(write) != Undo::Now {
        return Some(match write {
            DotWrite::MoveTrack { .. } => Limit::ToDone,
            _ => Limit::CannotUndo,
        });
    }
    match write {
        // 採用（Idea から先の列）は利用者だけが決める。Idea の列に作るものだけ。
        DotWrite::CreateTrack { column, .. } => {
            (*column != Column::Idea).then_some(Limit::PastIdea)
        }
        // Idea から出すのは採用。Idea に戻すのは、採用をやめる側なので当たらない。
        DotWrite::MoveTrack { track, from, .. } => {
            if *from == Column::Idea {
                return Some(Limit::PastIdea);
            }
            let there = find_track(state, track).is_some_and(|t| t.column == *from);
            (!there).then_some(Limit::TrackChanged)
        }
        DotWrite::StartSession { .. } => adopts(write, state).then_some(Limit::Adopts),
        DotWrite::SendMessage { session, .. } => {
            (!sends_to_own_work(session, project, state)).then_some(Limit::NotOwnWork)
        }
        DotWrite::CreateIssue { track, .. } => match track {
            Some(id) if find_track(state, id).is_none() => Some(Limit::TrackChanged),
            _ => adopts(write, state).then_some(Limit::Adopts),
        },
        // 外の人が立てた Issue に夜中に勧めを書かない。
        DotWrite::ReviewIdea { issues, .. } => {
            let own = !issues.is_empty()
                && issues
                    .iter()
                    .all(|issue| issue_of_deck(issue, project, state));
            (!own).then_some(Limit::OthersIssue)
        }
        // 戻せないか、戻せるか分からないので、上で返している。
        DotWrite::ReportDeckIssue { .. } | DotWrite::EnqueuePr { .. } => Some(Limit::CannotUndo),
    }
}

/// dot の書き込みの承認待ち `item` が当たる線。なければ `None`。
pub(super) fn limit_of(
    item: &AttentionItem,
    state: &StoredState,
    dots: &[CoordinatorRecord],
) -> Option<Limit> {
    let write = item
        .permission
        .as_ref()
        .and_then(|p| serde_json::from_str::<DotWrite>(&p.input_preview).ok());
    match write {
        Some(write) => limit(&write, dot_project(item, dots).as_ref(), state),
        None => Some(Limit::Unreadable),
    }
}

/// bot が頼んだ書き込みを、どうするか。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Verdict {
    /// この決まりで、聞かずに行う。
    Pass(ActBasis),
    /// 利用者の承認を待つ。
    Ask,
    /// 採用していない仕事を始めるので、設定にかかわらず承認を待つ。
    AskToAdopt,
    /// 採用を取り消したか終えた作業に続きを頼むので、設定にかかわらず承認を待つ。
    AskToGoOn,
}

/// bot が頼んだ `write` を、聞かずに行ってよいか。`gate` は見る承認の設定、`projects` はその設定を見る企画
/// （分からなければ `None`）、`go_ahead` は「使っていいよ」が ON か、`withdrawn` は送り先の作業の採用が、始めたあとで
/// 外れたか（`withdrawn.rs`）。
pub(super) fn judge(
    write: &DotWrite,
    gate: Gate,
    projects: Option<&[ProjectId]>,
    state: &StoredState,
    go_ahead: impl FnOnce() -> bool,
    withdrawn: impl FnOnce(&SessionId) -> bool,
) -> Verdict {
    // bot が自分で拾ってよいのは、利用者が Deck で採用した Track につないだ Issue だけ（#299）。
    if matches!(write, DotWrite::StartSession { .. }) && adopts(write, state) {
        return Verdict::AskToAdopt;
    }
    match unasked(gate, projects, state, go_ahead) {
        None => Verdict::Ask,
        // 始めたときは採用していても、利用者がやめた作業は、「自動」でも聞かずに続けない（#1636）。
        Some(_) if matches!(write, DotWrite::SendMessage { session, .. } if withdrawn(session)) => {
            Verdict::AskToGoOn
        }
        Some(basis) => Verdict::Pass(basis),
    }
}

/// `gate` の書き込みを、聞かずに行ってよいとする決まり。なければ `None`（聞く）。採用（[`adopts`]）は見ない。
pub(super) fn unasked(
    gate: Gate,
    projects: Option<&[ProjectId]>,
    state: &StoredState,
    go_ahead: impl FnOnce() -> bool,
) -> Option<ActBasis> {
    if !needs_approval(state, gate, projects) {
        return Some(match gate {
            Gate::Enqueue { .. } => ActBasis::DotEnqueue,
            Gate::Kind(_) | Gate::IdeaIssue | Gate::Always => ActBasis::ProjectSetting,
        });
    }
    // 「使っていいよ」（携帯の印）の間は、作業を始めるのに承認を待たない。どの企画の作業か分からないものは、
    // いつもどおり承認を挟む。
    let starts = matches!(gate, Gate::Kind(DotWriteKind::StartSession)) && projects.is_some();
    (starts && go_ahead()).then_some(ActBasis::GoAhead)
}

/// 承認の設定を見る企画の中に、`gate` が「手動」のものがあるか。
pub(super) fn needs_approval(
    state: &StoredState,
    gate: Gate,
    projects: Option<&[ProjectId]>,
) -> bool {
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

fn find_track<'a>(state: &'a StoredState, id: &TrackId) -> Option<&'a Track> {
    state.tracks.iter().find(|t| &t.id == id)
}

/// `issue` が、頼んだ bot の企画の、Deck の Issue か。`outside_author` が `None` なのは、Deck の名義が書いたか、
/// 名義か書いた人が読めないとき。Idea の精査（`deck-sources` の github.rs）と同じく、Deck の Issue として扱う。
/// 企画の分からない bot なら、どの企画の Issue でもよい。
fn issue_of_deck(issue: &GitHubItem, project: Option<&ProjectId>, state: &StoredState) -> bool {
    state.works.iter().any(|w| {
        same_repo(&w.work.repo, issue.repo())
            && w.work.issue == issue.number()
            && w.outside_author.is_none()
            && project.is_none_or(|p| &w.work.project == p)
    })
}

/// 送り先が、頼んだ dot の企画の作業（Work）のセッションで、その作業を利用者が今も採用しているか（#852）。
///
/// 始めたときに採用していても、あとで Track を Idea に戻したりしまったりしたら送らない。企画の合う結びつきが
/// いくつもあれば、全部が採用のときだけ許す。
fn sends_to_own_work(
    session: &SessionId,
    project: Option<&ProjectId>,
    state: &StoredState,
) -> bool {
    let Some(project) = project else {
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
                (&work.project == project).then(|| adopted_work(state, work))
            }
            // どの作業か分からないので、利用者を待つ。
            BindingTarget::Project(p) => (p == project).then_some(false),
            BindingTarget::Track(id) => match find_track(state, id) {
                Some(track) => (&track.project == project).then(|| {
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

#[cfg(test)]
mod tests;
