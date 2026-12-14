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
    fill_cards(state, &mut cards, &HashMap::new());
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

/// 本文から見込みを出す試験に使う、小さい区画の表。
fn table() -> LaneTable {
    LaneTable::parse(
        "\
| 区画 | 中身 | 範囲（`crates/deck-service/` から） |
| --- | --- | --- |
| `tracks` | Track | `src/service/tracks.rs`、`src/service/lane_plan.rs` |
| `api` | 型 | `crates/deck-api/**` |
",
    )
}

/// `area:` ラベルのある Issue は、本文にパスがあってもラベルだけを使う。
#[test]
fn labels_win_over_paths_in_the_body() {
    let state = StoredState {
        tracks: vec![track("idea", 1, Column::Idea, &[])],
        works: vec![work(1, &["area:store"])],
        ..StoredState::default()
    };
    let item = GitHubItem::new(repo(), IssueNumber(1));
    let from_body = HashMap::from([(
        item,
        lanes_from_body(&table(), "`crates/deck-api/src/track.rs` を直す"),
    )]);
    let mut cards: Vec<TrackCard> = state
        .tracks
        .iter()
        .cloned()
        .map(TrackCard::unobserved)
        .collect();
    fill_cards(&state, &mut cards, &from_body);
    assert_eq!(cards[0].display.planned_lanes, ["store"]);
}

/// ラベルのない Issue は、本文に出てくるファイルの道のりを表で区画に直して見込みにする。出てきた順に、
/// 重ねずに並べる。表で既定の区画に入るもの（deck-service の表にないファイルは `core`）も数える。
#[test]
fn paths_in_the_body_become_planned_lanes() {
    let body = "## やること\n\n- `crates/deck-service/src/service/lane_plan.rs` に足す（./crates/deck-api/src/track.rs の型は変えない）。\n\
                - crates/deck-service/src/service/tracks.rs と crates/deck-service/src/service/other.rs も読む。\n\
                - 型は crates/deck-api/src/deck.rs.";
    assert_eq!(lanes_from_body(&table(), body), ["tracks", "api", "core"]);

    let state = StoredState {
        tracks: vec![
            track("idea", 1, Column::Idea, &[]),
            track("fixed", 2, Column::InProgress, &["api"]),
        ],
        works: vec![work(1, &["bug"]), work(2, &[])],
        ..StoredState::default()
    };
    let from_body = HashMap::from([(
        GitHubItem::new(repo(), IssueNumber(1)),
        lanes_from_body(&table(), body),
    )]);
    let mut cards: Vec<TrackCard> = state
        .tracks
        .iter()
        .cloned()
        .map(TrackCard::unobserved)
        .collect();
    fill_cards(&state, &mut cards, &from_body);
    assert_eq!(cards[0].display.planned_lanes, ["tracks", "api", "core"]);
    assert_eq!(overlaps(&cards[0]), [("fixed", vec!["api"])]);
}

/// ラベルも本文のパスもなければ、見込みはない（重なりも出さない）。フォルダ・URL・道のりの形でない
/// ものはパスとして数えない。
#[test]
fn no_labels_and_no_paths_mean_no_plan() {
    let body = "画面を速くする。`crates/deck-web/` のどこか。https://example.com/a/b.html と /etc/x.conf、../up/x.rs、src は見ない";
    assert!(lanes_from_body(&table(), body).is_empty());
    let state = StoredState {
        tracks: vec![
            track("idea", 1, Column::Idea, &[]),
            track("fixed", 2, Column::InProgress, &["tracks"]),
        ],
        works: vec![work(1, &[]), work(2, &[])],
        ..StoredState::default()
    };
    let from_body = HashMap::from([(
        GitHubItem::new(repo(), IssueNumber(1)),
        lanes_from_body(&table(), body),
    )]);
    let mut cards: Vec<TrackCard> = state
        .tracks
        .iter()
        .cloned()
        .map(TrackCard::unobserved)
        .collect();
    fill_cards(&state, &mut cards, &from_body);
    assert!(cards[0].display.planned_lanes.is_empty());
    assert!(cards[0].display.lane_overlaps.is_empty());
}

/// 表に載っていない道のりと、区画を持たなくてよいファイル（宣言のファイルと表そのもの）は数えない。
/// 区画は `MAX_LANES` 個まで。
#[test]
fn unlisted_paths_are_skipped_and_lanes_are_capped() {
    assert!(
        lanes_from_body(
            &table(),
            "scripts/tool.py と apps/apple/Deck/View.swift、docs/lanes.md、crates/deck-api/src/lib.rs"
        )
        .is_empty()
    );
    let many: String = (0..MAX_LANES + 3)
        .map(|i| format!("`crates/x{i}/src/a.rs` "))
        .collect();
    let mut wide =
        String::from("| 区画 | 中身 | 範囲（リポジトリの直下の） |\n| --- | --- | --- |\n");
    for i in 0..MAX_LANES + 3 {
        wide.push_str(&format!("| `l{i}` | x | `crates/x{i}/**` |\n"));
    }
    let lanes = lanes_from_body(&LaneTable::parse(&wide), &many);
    assert_eq!(lanes.len(), MAX_LANES);
    assert_eq!(lanes[0], "l0");
}

/// 本文を読むのは、ラベルのない・確定の区画のない・Done でない Track の Issue だけ。前に読んだあと
/// 更新されていなければ読み直さない。見なくなった Issue は忘れ、表のないリポジトリの見込みは出さない。
#[test]
fn bodies_are_read_again_only_after_an_update() {
    let later = Timestamp::from_unix_secs(1_796_117_500).unwrap();
    let mut updated = work(1, &["bug"]);
    updated.updated_at = Some(at());
    let state = StoredState {
        tracks: vec![
            track("idea", 1, Column::Idea, &[]),
            track("labeled", 2, Column::Idea, &[]),
            track("fixed", 3, Column::InProgress, &["tracks"]),
            track("done", 4, Column::Done, &[]),
        ],
        works: vec![updated, work(2, &["area:api"]), work(3, &[]), work(4, &[])],
        ..StoredState::default()
    };
    let wanted = wanted(&state);
    let issues: Vec<u32> = wanted.iter().map(|(w, _)| w.issue.0).collect();
    assert_eq!(issues, [1]);

    let mut plans = BodyPlans::default();
    assert_eq!(plans.to_read(&wanted).len(), 1);
    let item = GitHubItem::new(repo(), IssueNumber(1));
    let key = "o/r".to_string();
    plans.apply(
        HashMap::from([(key.clone(), Some(table()))]),
        &wanted,
        vec![(
            item.clone(),
            Some(at()),
            Some(body_paths("crates/deck-api/src/track.rs を見る")),
        )],
    );
    assert_eq!(plans.lanes.get(&item).unwrap(), &["api"]);
    // 更新がなければ読まない。更新があれば読む。
    assert!(plans.to_read(&wanted).is_empty());
    let mut newer = wanted.clone();
    newer[0].1 = Some(later);
    assert_eq!(plans.to_read(&newer).len(), 1);
    // 読めなかった表は前のまま。表がなくなれば見込みを出さない。
    plans.apply(HashMap::from([(key.clone(), None)]), &wanted, vec![]);
    assert_eq!(plans.lanes.len(), 1);
    plans.apply(
        HashMap::from([(key, Some(LaneTable::default()))]),
        &wanted,
        vec![],
    );
    assert!(plans.lanes.is_empty());
    // 見なくなった Issue は忘れる。
    plans.apply(HashMap::new(), &[], vec![]);
    assert_eq!(plans.to_read(&wanted).len(), 1);
}

/// 本文の道のりの取り方：かぎかっこや `:12` の行番号は外して道のりだけを取り、GitHub のファイルへの
/// リンクは道のりの部分を取る。ほかの URL と、`/` のない直下のファイルは取らない。同じ道のりは1回だけ。
#[test]
fn body_paths_take_only_file_paths() {
    let body = "「crates/deck-api/src/track.rs」と crates/deck-api/src/track.rs:12、\
                https://github.com/o/r/blob/develop/docs/lanes.md と \
                https://github.com/o/r/tree/main/crates/deck-web/src/app.rs、\
                https://example.com/x/y.html、Cargo.toml、README.md";
    assert_eq!(
        body_paths(body),
        [
            "crates/deck-api/src/track.rs",
            "docs/lanes.md",
            "crates/deck-web/src/app.rs"
        ]
    );
    let many: String = (0..MAX_PATHS + 5).map(|i| format!("a/f{i}.rs ")).collect();
    assert_eq!(body_paths(&many).len(), MAX_PATHS);
}

/// 1回に読む本文は `MAX_READS` 件まで。読めなかった Issue は次の回で後ろに回り、まだ読んでいない
/// Issue が先に読まれる。読めたら外れる。
#[test]
fn failed_reads_go_last_and_reads_are_capped() {
    let issues = 1..=(MAX_READS as u32 + 2);
    let state = StoredState {
        tracks: issues
            .clone()
            .map(|i| track(&format!("t{i}"), i, Column::Idea, &[]))
            .collect(),
        works: issues.clone().map(|i| work(i, &[])).collect(),
        ..StoredState::default()
    };
    let wanted = wanted(&state);
    assert_eq!(wanted.len(), MAX_READS + 2);
    let mut plans = BodyPlans::default();
    let first: Vec<u32> = plans
        .to_read(&wanted)
        .iter()
        .map(|(w, _)| w.issue.0)
        .collect();
    assert_eq!(first, (1..=MAX_READS as u32).collect::<Vec<_>>());
    // 1番は読めず、ほかは読めた。
    let item = |i: u32| GitHubItem::new(repo(), IssueNumber(i));
    let read: Vec<Read> = first
        .iter()
        .map(|&i| (item(i), None, (i != 1).then(Vec::new)))
        .collect();
    plans.apply(HashMap::new(), &wanted, read);
    let next: Vec<u32> = plans
        .to_read(&wanted)
        .iter()
        .map(|(w, _)| w.issue.0)
        .collect();
    assert_eq!(next, [MAX_READS as u32 + 1, MAX_READS as u32 + 2, 1]);
    plans.apply(HashMap::new(), &wanted, vec![(item(1), None, Some(vec![]))]);
    assert!(plans.failed.is_empty());
}
