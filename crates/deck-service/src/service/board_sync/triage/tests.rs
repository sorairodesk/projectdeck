//! 看板の整理（[`plan`]）の試験。

use std::collections::{HashMap, HashSet};

use deck_api::*;
use deck_store::{BoardMove, BoardRef, StoredState};

use super::{DECLINED_LABEL, plan};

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
        outside_author: None,
        triage: None,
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
        model: None,
    }
}

fn mv(number: u32, column: Column) -> BoardMove {
    BoardMove {
        board: board(),
        item: item(number),
        column,
        label: None,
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

    fn plan(&self) -> Vec<BoardMove> {
        let boards = [(project(), board())].into();
        plan(&self.state, &boards, &self.on_board, &self.pending)
    }
}

#[test]
fn items_on_the_board_keep_their_column() {
    // 「採用」ラベルがあっても、候補から採用・未着手へは上げない（利用者が決める）。
    let case = Case::new(
        vec![
            work(1, Column::Idea, &["採用"]),
            work(2, Column::InProgress, &[]),
            // Status が空か読めない名前（Blocked など）も触らない。
            work(3, Column::Idea, &[]),
        ],
        vec![],
    )
    .on_board(1, Some(Column::Idea))
    .on_board(2, Some(Column::InProgress))
    .on_board(3, None);
    assert!(case.plan().is_empty());
}

#[test]
fn issues_off_the_board_are_added_as_candidates() {
    let case = Case::new(
        vec![
            work(1, Column::Idea, &[]),
            // 「採用」ラベルがあっても候補に足す。
            work(2, Column::Idea, &["採用"]),
            work(3, Column::Idea, &[DECLINED_LABEL]),
            // 書く待ちが残っている項目は、待ちに任せる。
            work(4, Column::Idea, &[]),
            // 閉じた Issue は見ない。
            work(5, Column::Done, &[]),
        ],
        vec![],
    )
    .pending(4);
    assert_eq!(case.plan(), vec![mv(1, Column::Idea), mv(2, Column::Idea)]);
}

#[test]
fn tracked_issue_off_the_board_takes_the_track_column() {
    let case = Case::new(
        vec![
            work(1, Column::Idea, &[]),
            work(2, Column::Idea, &[DECLINED_LABEL]),
        ],
        vec![track("t1", Column::InProgress, &[1, 2])],
    );
    assert_eq!(case.plan(), vec![mv(1, Column::InProgress)]);
}

#[test]
fn other_projects_are_left_alone() {
    let mut other = work(1, Column::Idea, &[]);
    other.work.project = ProjectId("other".into());
    let case = Case::new(vec![other], vec![]);
    assert!(case.plan().is_empty());
}

#[test]
fn issues_by_someone_outside_wait_off_the_board_until_taken_in() {
    let outside = |number: u32| WorkSummary {
        outside_author: Some("someone".into()),
        triage: None,
        ..work(number, Column::Idea, &[])
    };
    // 取り込んだ（Track に入った）あとは、Track の列で載せる。
    let case = Case::new(
        vec![outside(1), outside(2)],
        vec![track("t", Column::Idea, &[2])],
    );
    assert_eq!(case.plan(), vec![mv(2, Column::Idea)]);
}
