//! 看板の振り分け（[`plan`]）の試験。

use std::collections::{HashMap, HashSet};

use deck_api::*;
use deck_store::{BoardMove, BoardRef, StoredState};

use super::{ADOPTED_LABEL, DECLINED_LABEL, plan};

fn project() -> ProjectId {
    ProjectId("deck".into())
}

fn board() -> BoardRef {
    BoardRef::new("o", 1)
}

fn repo() -> RepoRef {
    RepoRef {
        owner: "o".into(),
        name: "r".into(),
    }
}

fn item(number: u32) -> GitHubItem {
    GitHubItem::new(repo(), IssueNumber(number))
}

fn at() -> Timestamp {
    Timestamp::from_unix_secs(1_796_117_400).unwrap()
}

fn work(number: u32, column: Column, labels: &[&str]) -> WorkSummary {
    WorkSummary {
        work: WorkRef {
            project: project(),
            repo: repo(),
            issue: IssueNumber(number),
        },
        title: format!("Issue {number}"),
        column,
        priority: None,
        tags: labels.iter().map(|l| Tag((*l).into())).collect(),
        pr: None,
        updated_at: None,
    }
}

fn track(id: &str, column: Column, items: &[u32]) -> Track {
    Track {
        id: TrackId(id.into()),
        project: project(),
        title: format!("Track {id}"),
        column,
        priority: None,
        tags: Vec::new(),
        links: items
            .iter()
            .map(|&n| TrackLink {
                item: TrackItem::Issue(item(n)),
                origin: LinkOrigin::Manual,
            })
            .collect(),
        created_at: at(),
        updated_at: at(),
        archived_at: None,
        after: Vec::new(),
        auto_start: None,
        lanes: Vec::new(),
    }
}

fn mv(number: u32, column: Column) -> BoardMove {
    BoardMove {
        board: board(),
        item: item(number),
        column,
    }
}

struct Case {
    state: StoredState,
    on_board: HashMap<(BoardRef, GitHubItem), Option<Column>>,
    pending: HashSet<(BoardRef, GitHubItem)>,
}

impl Case {
    fn new(works: Vec<WorkSummary>, tracks: Vec<Track>) -> Self {
        Self {
            state: StoredState {
                works,
                tracks,
                ..Default::default()
            },
            on_board: HashMap::new(),
            pending: HashSet::new(),
        }
    }

    fn on_board(mut self, number: u32, status: Option<Column>) -> Self {
        self.on_board.insert((board(), item(number)), status);
        self
    }

    fn pending(mut self, number: u32) -> Self {
        self.pending.insert((board(), item(number)));
        self
    }

    fn plan(&self) -> super::Plan {
        let boards = [(project(), board())].into();
        plan(&self.state, &boards, &self.on_board, &self.pending)
    }
}

#[test]
fn adopted_candidate_goes_to_todo() {
    let case = Case::new(vec![work(1, Column::Idea, &[ADOPTED_LABEL])], vec![])
        .on_board(1, Some(Column::Idea));
    let plan = case.plan();
    assert_eq!(plan.moves, vec![mv(1, Column::Todo)]);
    assert!(plan.tracks.is_empty());
}

#[test]
fn undecided_and_further_items_stay() {
    let case = Case::new(
        vec![
            work(1, Column::Idea, &["候補"]),
            work(2, Column::InProgress, &[ADOPTED_LABEL]),
            work(3, Column::Idea, &[ADOPTED_LABEL, DECLINED_LABEL]),
            // Status が空か読めない名前（Blocked など）は触らない。
            work(4, Column::Idea, &[ADOPTED_LABEL]),
            // 閉じた Issue は見ない。
            work(5, Column::Done, &[ADOPTED_LABEL]),
        ],
        vec![],
    )
    .on_board(1, Some(Column::Idea))
    .on_board(2, Some(Column::InProgress))
    .on_board(3, Some(Column::Idea))
    .on_board(4, None);
    assert_eq!(case.plan(), super::Plan::default());
}

#[test]
fn issues_off_the_board_are_added() {
    let case = Case::new(
        vec![
            work(1, Column::Idea, &[]),
            work(2, Column::Idea, &[ADOPTED_LABEL]),
            work(3, Column::Idea, &[DECLINED_LABEL]),
            // 書く待ちが残っている項目は、待ちに任せる。
            work(4, Column::Idea, &[]),
        ],
        vec![],
    )
    .pending(4);
    assert_eq!(
        case.plan().moves,
        vec![mv(1, Column::Idea), mv(2, Column::Todo)]
    );
}

#[test]
fn adopted_issue_moves_its_track_with_a_reason() {
    let case = Case::new(
        vec![
            work(1, Column::Idea, &[ADOPTED_LABEL]),
            work(2, Column::Idea, &[]),
        ],
        vec![track("t1", Column::Idea, &[1, 2])],
    )
    .on_board(1, Some(Column::Idea));
    let plan = case.plan();
    assert_eq!(plan.tracks.len(), 1);
    let (moved, reason) = &plan.tracks[0];
    assert_eq!(moved.column, Column::Todo);
    assert!(reason.contains("#1"), "{reason}");
    assert!(reason.contains("ラベルを外して"), "{reason}");
    // 看板にない #2 も、Track の新しい列で足す。
    assert_eq!(plan.moves, vec![mv(1, Column::Todo), mv(2, Column::Todo)]);
}

#[test]
fn tracked_issue_off_the_board_takes_the_track_column() {
    let case = Case::new(
        vec![work(1, Column::Idea, &[])],
        vec![track("t1", Column::InProgress, &[1])],
    );
    let plan = case.plan();
    assert!(plan.tracks.is_empty());
    assert_eq!(plan.moves, vec![mv(1, Column::InProgress)]);
}

#[test]
fn track_past_idea_is_not_moved_again() {
    let case = Case::new(
        vec![work(1, Column::Todo, &[ADOPTED_LABEL])],
        vec![track("t1", Column::Todo, &[1])],
    )
    .on_board(1, Some(Column::Todo));
    assert_eq!(case.plan(), super::Plan::default());
}

#[test]
fn other_projects_are_left_alone() {
    let mut other = work(1, Column::Idea, &[ADOPTED_LABEL]);
    other.work.project = ProjectId("other".into());
    let case = Case::new(vec![other], vec![]);
    assert_eq!(case.plan(), super::Plan::default());
}
