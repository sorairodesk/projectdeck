use deck_api::*;

use super::*;

fn at() -> Timestamp {
    Timestamp::from_unix_secs(1_796_117_400).unwrap()
}

fn repo() -> RepoRef {
    RepoRef {
        owner: "o".into(),
        name: "r".into(),
    }
}

/// Issue `issue` をつないだ、列 `column`、確定の区画 `lanes` の Track。
fn track(id: &str, issue: u32, column: Column, lanes: &[&str]) -> Track {
    Track {
        id: TrackId(id.into()),
        project: ProjectId("p".into()),
        title: format!("Track {id}"),
        column,
        priority: None,
        tags: vec![],
        links: vec![TrackLink {
            item: TrackItem::Issue(GitHubItem::new(repo(), IssueNumber(issue))),
            origin: LinkOrigin::Auto,
        }],
        created_at: at(),
        updated_at: at(),
        archived_at: None,
        after: vec![],
        auto_start: None,
        lanes: lanes.iter().map(|l| (*l).to_string()).collect(),
        model: None,
    }
}

/// ラベル `labels` の Issue `issue` の作業。
fn work(issue: u32, labels: &[&str]) -> WorkSummary {
    WorkSummary {
        outside_author: None,
        triage: None,
        work: WorkRef {
            project: ProjectId("p".into()),
            repo: repo(),
            issue: IssueNumber(issue),
        },
        title: "W".into(),
        column: Column::Idea,
        priority: None,
        tags: labels.iter().map(|l| Tag((*l).into())).collect(),
        pr: None,
        updated_at: None,
    }
}

fn cards(state: &StoredState) -> Vec<TrackCard> {
    let mut cards: Vec<TrackCard> = state
        .tracks
        .iter()
        .cloned()
        .map(TrackCard::unobserved)
        .collect();
    fill_cards(state, &mut cards);
    cards
}

fn overlaps(card: &TrackCard) -> Vec<(&str, Vec<&str>)> {
    card.display
        .lane_overlaps
        .iter()
        .map(|o| {
            (
                o.track.0.as_str(),
                o.lanes.iter().map(String::as_str).collect(),
            )
        })
        .collect()
}

/// 見込みは `area:` ラベルから読み、形の合わない名前と、ほかのラベルは読まない。
#[test]
fn planned_lanes_come_from_area_labels() {
    let state = StoredState {
        tracks: vec![track("idea", 1, Column::Idea, &[])],
        works: vec![work(
            1,
            &[
                "area:tracks",
                "bug",
                "area:API",
                "area:tracks",
                "area:日本語",
                "区画:推定",
            ],
        )],
        ..StoredState::default()
    };
    assert_eq!(cards(&state)[0].display.planned_lanes, ["tracks", "api"]);
}

/// Idea の Track に、区画が重なる採用済みの Track を出す。採用済みの Track は確定の区画があれば
/// それを、なければ見込みを比べる。Idea・Done・しまった Track、ほかの企画の Track とは比べない。
#[test]
fn overlaps_are_with_adopted_tracks_only() {
    let mut other_project = track("other", 6, Column::InProgress, &["tracks"]);
    other_project.project = ProjectId("q".into());
    let mut archived = track("archived", 7, Column::InProgress, &["tracks"]);
    archived.archived_at = Some(at());
    let state = StoredState {
        tracks: vec![
            track("idea", 1, Column::Idea, &[]),
            track("fixed", 2, Column::InProgress, &["tracks", "store"]),
            track("guessed", 3, Column::Todo, &[]),
            track("idea2", 4, Column::Idea, &["tracks"]),
            track("done", 5, Column::Done, &["tracks"]),
            other_project,
            archived,
        ],
        works: vec![
            work(1, &["area:tracks", "area:api"]),
            work(2, &["area:web"]),
            work(3, &["area:api"]),
        ],
        ..StoredState::default()
    };
    let cards = cards(&state);
    assert_eq!(
        overlaps(&cards[0]),
        [("fixed", vec!["tracks"]), ("guessed", vec!["api"])]
    );
    // 確定の区画がある Track は、見込みのラベルではなく確定の区画で比べる。
    assert_eq!(cards[1].display.planned_lanes, ["web"]);
    assert!(overlaps(&cards[1]).is_empty());
    // 確定の区画だけの Idea の Track も比べる。
    assert_eq!(overlaps(&cards[3]), [("fixed", vec!["tracks"])]);
    // Done の Track には出さない。
    assert!(overlaps(&cards[4]).is_empty());
}

/// 区画が確定も見込みもない Track は、何とも重ならない（並列に走れるかは分からない）。
#[test]
fn a_track_without_lanes_has_no_overlaps() {
    let state = StoredState {
        tracks: vec![
            track("idea", 1, Column::Idea, &[]),
            track("fixed", 2, Column::InProgress, &["tracks"]),
        ],
        works: vec![work(1, &["bug"])],
        ..StoredState::default()
    };
    let cards = cards(&state);
    assert!(cards[0].display.planned_lanes.is_empty());
    assert!(overlaps(&cards[0]).is_empty());
}

/// 採用済みの Track どうしの重なりも出す（Preview も採用済み）。Issue を2つつないだ Track は、両方の
/// ラベルを重ねずに読む。見込みは区画の数の上限で切る。
#[test]
fn adopted_tracks_overlap_each_other_and_labels_of_two_issues_merge() {
    let mut two = track("two", 1, Column::Preview, &[]);
    two.links.push(TrackLink {
        item: TrackItem::Issue(GitHubItem::new(repo(), IssueNumber(2))),
        origin: LinkOrigin::Manual,
    });
    let many: Vec<String> = (0..12).map(|i| format!("area:l{i}")).collect();
    let many: Vec<&str> = many.iter().map(String::as_str).collect();
    let state = StoredState {
        tracks: vec![
            two,
            track("todo", 3, Column::Todo, &["web"]),
            track("many", 4, Column::Idea, &[]),
        ],
        works: vec![
            work(1, &["area:tracks", "area:web"]),
            work(2, &["area:web", "area:api"]),
            work(4, &many),
        ],
        ..StoredState::default()
    };
    let cards = cards(&state);
    assert_eq!(cards[0].display.planned_lanes, ["tracks", "web", "api"]);
    assert_eq!(overlaps(&cards[0]), [("todo", vec!["web"])]);
    assert_eq!(overlaps(&cards[1]), [("two", vec!["web"])]);
    assert_eq!(cards[2].display.planned_lanes.len(), super::MAX_LANES);
}
