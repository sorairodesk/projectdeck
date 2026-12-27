//! 自動の流れ（独立レビュー・`auto_enqueue`・承認なしの dot の `enqueue_pr`）に入れてよい PR かの判定
//! （#319）。判定はここ1か所にし、ほかの場所はこれを呼ぶ。
//!
//! 公開のリポジトリでは誰でも fork から PR を出せる。自動の流れに入れるのは、Deck が始めた作業
//! セッションのブランチから出た PR だけにする：
//!
//! - head が同じリポジトリにある（fork でない）。
//! - PR がつながる Track を、利用者が Deck で採用している（列が Todo・作業中・Preview）。Idea・Done の
//!   Track、Track のない PR は通さない（しまった Track は数えない）。つながる Track が複数なら全部を見る。Idea から上げられるのは利用者だけ（画面・HTTP の
//!   Track の更新）で、bot は Idea から上げることも Idea 以外に作ることもできず（`dot_writes.rs`）、
//!   GitHub の Status も Track の列を動かさない（`board_sync.rs`）。なので列が、利用者が採用した印になる。
//!   Deck の外で作られた Track（GitHub から取り込んだもの）も、利用者が採用した時点で通る（#319 の
//!   決定）。
//! - PR の作業（Issue）か Track に、Deck が持つ作業セッションがつながっている（終わったものも含む）。
//! - head のブランチが、そのセッションの作業フォルダに Deck が記録した push してよいブランチ
//!   （[`crate::workspace::push_branch_of`]）と同じ。
//!
//! 当たらない PR（外の人の PR、手で出した PR、別の端末の作業フォルダで記録が読めない PR）は「外部 PR」
//! として、レビュー担当に読ませず、自動ではキューに入れない。利用者がカードからキューに入れるのは
//! 今までどおりで、それが取り込む承認になる。
//!
//! #319 の条件1（Track を作ったのが利用者か MCP トークン）は、採用が利用者だけの操作なので、条件2
//! （採用済み）に含まれる。Track の作った人の記録は、見せるための記録で、この判定には使わない。

use std::path::Path;
use std::sync::Arc;

use deck_api::{AgentSession, BindingTarget, Column, GitHubItem, IssueNumber, Ownership, RepoRef};
use deck_api::{SessionRole, WorkRef};
use deck_api::{Track, TrackItem};
use deck_sources::QueuePr;
use deck_store::StoredState;

use super::notices::works_of_pr;
use crate::service::dot_writes::same_repo;
use crate::service::quoted::quoted;

/// 自動の流れに入れてよい PR かを決める。だめなら理由を返す。本物は [`deck_pr`] を
/// [`session_branch`] で呼ぶ（[`default_gate`]）。テストは差し替える。
pub(crate) type PrGate =
    Arc<dyn Fn(&StoredState, &RepoRef, &QueuePr) -> Result<(), String> + Send + Sync>;

pub(crate) fn default_gate() -> PrGate {
    Arc::new(|state, repo, pr| deck_pr(state, repo, pr, &session_branch))
}

/// セッションの作業フォルダに Deck が記録した push してよいブランチ。このサービスの PC で読めない
/// 作業フォルダ（SSH の端末）や、記録のないフォルダでは `None`。
pub(crate) fn session_branch(session: &AgentSession) -> Option<String> {
    let cwd = session.cwd.as_deref()?;
    crate::workspace::push_branch_of(Path::new(cwd))
}

/// `pr` が、Deck が始めた作業セッションのブランチから出た PR か。`branch_of` はセッションの push して
/// よいブランチ。
pub(crate) fn deck_pr(
    state: &StoredState,
    repo: &RepoRef,
    pr: &QueuePr,
    branch_of: &dyn Fn(&AgentSession) -> Option<String>,
) -> Result<(), String> {
    if pr.from_fork {
        return Err("fork から出た PR".into());
    }
    let item = GitHubItem::new(repo.clone(), IssueNumber(pr.number));
    let works: Vec<&WorkRef> = works_of_pr(state, &item).collect();
    let tracks = tracks_of_pr(state, &item, &works);
    if tracks.is_empty() {
        return Err("Track につながっていない PR".into());
    }
    // PR を手でつないだ Track と、作業の Issue の Track が別のときは、どれも採用済みのときだけ通す。
    if let Some(t) = tracks.iter().find(|t| !adopted(t.column)) {
        return Err(format!(
            "Track「{}」が採用の列（Todo・作業中・Preview）にない PR",
            quoted(&t.title)
        ));
    }
    let bound: Vec<&AgentSession> = state
        .bindings
        .iter()
        .filter(|b| match &b.target {
            BindingTarget::Work(work) => works.contains(&work),
            BindingTarget::Track(id) => tracks.iter().any(|t| &t.id == id),
            BindingTarget::Project(_) => false,
        })
        .filter_map(|b| state.sessions.iter().find(|s| s.id == b.session))
        .filter(|s| matches!(s.ownership, Ownership::Owned(_)))
        .filter(|s| s.role == Some(SessionRole::Work))
        .collect();
    if bound.is_empty() {
        return Err("Deck の作業セッションがつながっていない PR".into());
    }
    if bound
        .iter()
        .any(|s| branch_of(s).as_deref() == Some(pr.head_branch.as_str()))
    {
        return Ok(());
    }
    Err(format!(
        "head のブランチ {} が、つながっている Deck の作業セッションのブランチではない PR",
        pr.head_branch
    ))
}

/// PR がつながる Track（PR をつないだもの、PR の作業の Issue をつないだもの）。しまった Track は
/// 保存の状態に入らないので数えない。リポジトリの名前は大文字小文字を区別しない。
pub(super) fn tracks_of_pr<'a>(
    state: &'a StoredState,
    pr: &GitHubItem,
    works: &[&WorkRef],
) -> Vec<&'a Track> {
    let linked =
        |item: &GitHubItem| same_repo(item.repo(), pr.repo()) && item.number() == pr.number();
    let of_work = |item: &GitHubItem| {
        works
            .iter()
            .any(|w| same_repo(item.repo(), &w.repo) && item.number() == w.issue)
    };
    state
        .tracks
        .iter()
        .filter(|t| t.archived_at.is_none())
        .filter(|t| {
            t.links.iter().any(|link| match &link.item {
                TrackItem::Pr(item) => linked(item),
                TrackItem::Issue(item) => of_work(item),
                TrackItem::Doc(_) => false,
            })
        })
        .collect()
}

/// 利用者が Deck で採用した Track の列。Done は終わった Track で、自動の流れには入れない。
pub(crate) fn adopted(column: Column) -> bool {
    matches!(column, Column::Todo | Column::InProgress | Column::Preview)
}

#[cfg(test)]
mod tests;
