//! 自動の流れ（独立レビュー・`auto_enqueue`・承認なしの dot の `enqueue_pr`）に入れてよい PR かの判定
//! （#319）。判定はここ1か所にし、ほかの場所はこれを呼ぶ。
//!
//! 公開のリポジトリでは誰でも fork から PR を出せる。自動の流れに入れるのは、Deck が始めた作業
//! セッションのブランチから出た PR だけにする：
//!
//! - head が同じリポジトリにある（fork でない）。
//! - PR の作業（Issue）か Track に、Deck が持つ作業セッションがつながっている（終わったものも含む）。
//! - head のブランチが、そのセッションの作業フォルダに Deck が記録した push してよいブランチ
//!   （[`crate::workspace::push_branch_of`]）と同じ。
//!
//! 当たらない PR（外の人の PR、手で出した PR、別の端末の作業フォルダで記録が読めない PR）は「外部 PR」
//! として、レビュー担当に読ませず、自動ではキューに入れない。利用者がカードからキューに入れるのは
//! 今までどおりで、それが取り込む承認になる。
//!
//! Track を作った人と Deck の承認での採用（#319 の条件1・2）は、Track にその記録ができたらここに足す。

use std::path::Path;
use std::sync::Arc;

use deck_api::{AgentSession, BindingTarget, GitHubItem, IssueNumber, Ownership, RepoRef};
use deck_api::{SessionRole, WorkRef};
use deck_sources::QueuePr;
use deck_store::StoredState;

use super::notices::{track_of, works_of_pr};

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
    let track = track_of(state, &item).map(|t| &t.id);
    let bound: Vec<&AgentSession> = state
        .bindings
        .iter()
        .filter(|b| match &b.target {
            BindingTarget::Work(work) => works.contains(&work),
            BindingTarget::Track(id) => Some(id) == track,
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

#[cfg(test)]
mod tests;
