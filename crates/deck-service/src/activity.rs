//! 企画ごとの「動き」の木の組み方と、dot の報告欄の中身の選び方。
//!
//! どれも保存から読んだ値だけで決まる。保存を読むのと、出さないセッションを除くのは
//! `service/activity.rs` が行う。

use deck_api::*;
use deck_store::StoredState;

const PROJECT_BRANCH: &str = "企画に直接";
const UNTRACKED_BRANCH: &str = "Track なし";

/// 紐づけの先がその企画か（企画そのもの、その企画の作業、その企画の Track）。
pub(crate) fn binds_to_project(
    binding: &WorkBinding,
    tracks: &[Track],
    project: &ProjectId,
) -> bool {
    match &binding.target {
        BindingTarget::Project(id) => id == project,
        BindingTarget::Work(work) => &work.project == project,
        BindingTarget::Track(id) => tracks
            .iter()
            .any(|track| &track.id == id && &track.project == project),
    }
}

/// 判断待ちがその企画のものか。作業がその企画のものか、セッションがその企画に紐づいている。
pub(crate) fn attention_of_project(
    item: &AttentionItem,
    bindings: &[WorkBinding],
    tracks: &[Track],
    project: &ProjectId,
) -> bool {
    item.work.as_ref().is_some_and(|w| &w.project == project)
        || bindings.iter().any(|binding| {
            Some(&binding.session) == item.session.as_ref()
                && binds_to_project(binding, tracks, project)
        })
}

/// その企画に紐づいているセッション。`state` は出さないセッションを除いたもの。
pub(crate) fn project_sessions(state: &StoredState, project: &ProjectId) -> Vec<SessionId> {
    let mut sessions: Vec<SessionId> = state
        .bindings
        .iter()
        .filter(|binding| binds_to_project(binding, &state.tracks, project))
        .map(|binding| binding.session.clone())
        .collect();
    sessions.sort();
    sessions.dedup();
    sessions
}

#[derive(PartialEq)]
enum ItemKey {
    Issue(WorkRef),
    Pr(WorkRef),
    Session(SessionId),
}

#[derive(PartialEq)]
enum BranchKey {
    Track(TrackId),
    Project,
    Untracked,
}

/// 出来事を入れる項目。PR の出来事は PR、セッションの開始と終了はセッション、列の移動は Issue に入れる。
/// 判断待ちは、出したセッションがあればセッション、なければ Issue に入れる。作業もセッションも
/// 持たない出来事は、企画で絞った時点で残らない。
fn item_key(entry: &TimelineEntry) -> Option<ItemKey> {
    let work = || entry.work.clone();
    let session = || entry.session.clone().map(ItemKey::Session);
    match entry.kind {
        TimelineKind::PrOpened | TimelineKind::PrMerged => work().map(ItemKey::Pr).or_else(session),
        TimelineKind::ColumnChanged => work().map(ItemKey::Issue).or_else(session),
        TimelineKind::SessionStarted
        | TimelineKind::SessionEnded
        | TimelineKind::AttentionOpened
        | TimelineKind::AttentionAnswered
        | TimelineKind::MessageSummary => session().or_else(|| work().map(ItemKey::Issue)),
    }
}

struct Tree<'a> {
    state: &'a StoredState,
    project: &'a ProjectId,
    /// 企画が2つ以上のリポジトリを持つときは、番号の前にリポジトリの名前を付ける。
    name_repo: bool,
}

impl Tree<'_> {
    fn work(&self, work: &WorkRef) -> Option<&WorkSummary> {
        self.state.works.iter().find(|w| &w.work == work)
    }

    /// 作業の Issue（`with_pr` なら、その PR も）をつないでいる Track。
    fn track_of(&self, work: &WorkRef, with_pr: bool) -> BranchKey {
        let issue = GitHubItem::new(work.repo.clone(), work.issue);
        let pr = self
            .work(work)
            .and_then(|w| w.pr.as_ref())
            .filter(|_| with_pr)
            .map(|pr| GitHubItem::new(work.repo.clone(), IssueNumber(pr.number)));
        self.state
            .tracks
            .iter()
            .filter(|track| &track.project == self.project)
            .find(|track| {
                track.links.iter().any(|link| match &link.item {
                    TrackItem::Issue(item) => item == &issue,
                    TrackItem::Pr(item) => Some(item) == pr.as_ref(),
                    TrackItem::Doc(_) => false,
                })
            })
            .map_or(BranchKey::Untracked, |track| {
                BranchKey::Track(track.id.clone())
            })
    }

    /// セッションの枝。紐づけを Track、作業、企画の順に見る。この企画への紐づけがなければ、
    /// 出来事の作業から決める。
    fn session_branch(&self, session: &SessionId, entry: &TimelineEntry) -> BranchKey {
        let bound: Vec<&BindingTarget> = self
            .state
            .bindings
            .iter()
            .filter(|binding| {
                &binding.session == session
                    && binds_to_project(binding, &self.state.tracks, self.project)
            })
            .map(|binding| &binding.target)
            .collect();
        let track = bound.iter().find_map(|target| match target {
            BindingTarget::Track(id) => Some(BranchKey::Track(id.clone())),
            _ => None,
        });
        let work = || {
            bound.iter().find_map(|target| match target {
                BindingTarget::Work(work) => Some(self.track_of(work, false)),
                _ => None,
            })
        };
        let from_entry = || {
            entry
                .work
                .as_ref()
                .filter(|_| bound.is_empty())
                .map(|work| self.track_of(work, false))
        };
        track
            .or_else(work)
            .or_else(from_entry)
            .unwrap_or(BranchKey::Project)
    }

    fn issue_label(&self, work: &WorkRef) -> String {
        if self.name_repo {
            format!("{}#{}", work.repo.name, work.issue.0)
        } else {
            format!("#{}", work.issue.0)
        }
    }

    fn item(&self, key: &ItemKey) -> ActivityItem {
        let (kind, label, work, session) = match key {
            ItemKey::Issue(work) => {
                let issue = self.issue_label(work);
                let label = match self.work(work) {
                    Some(found) => format!("{issue} {}", found.title),
                    None => issue,
                };
                (ActivityItemKind::Issue, label, Some(work.clone()), None)
            }
            ItemKey::Pr(work) => {
                let issue = self.issue_label(work);
                let label = match self.work(work).and_then(|w| w.pr.as_ref()) {
                    Some(pr) => format!("PR #{}（{issue}）", pr.number),
                    None => format!("PR（{issue}）"),
                };
                (ActivityItemKind::Pr, label, Some(work.clone()), None)
            }
            ItemKey::Session(id) => {
                let label = self
                    .state
                    .sessions
                    .iter()
                    .find(|s| &s.id == id)
                    .and_then(|s| s.name.clone())
                    .unwrap_or_else(|| id.0.clone());
                (ActivityItemKind::Session, label, None, Some(id.clone()))
            }
        };
        ActivityItem {
            kind,
            label,
            work,
            session,
            entries: Vec::new(),
        }
    }

    fn branch(&self, key: &BranchKey) -> ActivityBranch {
        let (kind, label, track) = match key {
            BranchKey::Track(id) => {
                let title = self
                    .state
                    .tracks
                    .iter()
                    .find(|track| &track.id == id)
                    .map(|track| track.title.clone())
                    .unwrap_or_default();
                (ActivityBranchKind::Track, title, Some(id.clone()))
            }
            BranchKey::Project => (ActivityBranchKind::Project, PROJECT_BRANCH.into(), None),
            BranchKey::Untracked => (ActivityBranchKind::Untracked, UNTRACKED_BRANCH.into(), None),
        };
        ActivityBranch {
            kind,
            label,
            track,
            items: Vec::new(),
        }
    }
}

/// 出来事を、枝 → 項目 → 出来事の木に組む。`entries` は `rev` の降順、`state` は出さないセッションを
/// 除いたもの。
///
/// 項目の枝は、その項目のいちばん新しい出来事で決める。`entries` が新しい順なので、枝も項目も、
/// 初めて出てきた順に並べれば新しい順になる。
pub(crate) fn tree(
    state: &StoredState,
    project: &ProjectSummary,
    entries: Vec<TimelineEntry>,
) -> Vec<ActivityBranch> {
    let tree = Tree {
        state,
        project: &project.id,
        name_repo: project.repos.len() > 1,
    };
    // 項目のキーと、その項目を入れた場所（枝の番号、枝の中の番号）。
    let mut placed: Vec<(ItemKey, usize, usize)> = Vec::new();
    let mut branch_keys: Vec<BranchKey> = Vec::new();
    let mut branches: Vec<ActivityBranch> = Vec::new();
    for entry in entries {
        let Some(key) = item_key(&entry) else {
            continue;
        };
        let (branch, item) = match placed.iter().find(|(placed, _, _)| placed == &key) {
            Some((_, branch, item)) => (*branch, *item),
            None => {
                let branch_key = match &key {
                    ItemKey::Issue(work) => tree.track_of(work, false),
                    ItemKey::Pr(work) => tree.track_of(work, true),
                    ItemKey::Session(session) => tree.session_branch(session, &entry),
                };
                let branch = match branch_keys.iter().position(|k| k == &branch_key) {
                    Some(branch) => branch,
                    None => {
                        branches.push(tree.branch(&branch_key));
                        branch_keys.push(branch_key);
                        branches.len() - 1
                    }
                };
                branches[branch].items.push(tree.item(&key));
                let item = branches[branch].items.len() - 1;
                placed.push((key, branch, item));
                (branch, item)
            }
        };
        branches[branch].items[item].entries.push(entry);
    }
    branches
}

/// 引き継ぎから、報告欄に出す進捗の行を選ぶ。「終わったこと」「残りの作業」のどちらも空なら `None`。
pub(crate) fn dot_progress(handoff: Handoff) -> Option<DotProgress> {
    let lines: Vec<DotProgressLine> = [
        (DotProgressKind::Done, handoff.done),
        (DotProgressKind::Open, handoff.open),
    ]
    .into_iter()
    .flat_map(|(kind, texts)| {
        texts
            .into_iter()
            .map(move |text| DotProgressLine { kind, text })
    })
    .filter(|line| !line.text.trim().is_empty())
    .take(DOT_REPORT_LINES as usize)
    .collect();
    (!lines.is_empty()).then_some(DotProgress {
        at: handoff.at,
        lines,
    })
}

/// 企画の開いている判断待ちを新しい順に並べ、報告欄に出す分と、絞る前の件数を返す。
/// `state` は出さないセッションを除いたもの。
pub(crate) fn dot_attention(state: StoredState, project: &ProjectId) -> (Vec<AttentionItem>, u32) {
    let mut items: Vec<AttentionItem> = state
        .open_attention
        .into_iter()
        .filter(|item| attention_of_project(item, &state.bindings, &state.tracks, project))
        .collect();
    let total = items.len() as u32;
    items.sort_by_key(|item| std::cmp::Reverse(item.created_at));
    items.truncate(DOT_REPORT_ATTENTION as usize);
    (items, total)
}
