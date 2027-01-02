use super::*;

/// 台帳の1行。`extra` で欄を上書きする。
fn run(project: &str, track: &str, session: &str, cost: i64, extra: &[(&str, i64)]) -> String {
    let mut line = serde_json::json!({
        "type": "run", "v": 1, "at": "2027-01-01T00:00:00Z", "project": project, "track": track,
        "session": session, "kind": "implement", "outcome": "adopted", "track_outcome": "adopted",
        "tracks_bound": 1, "executor": "claude_code", "cost_micro_usd": cost, "turns": 2,
        "active_ms": 600_000,
    });
    for (key, value) in extra {
        line[*key] = (*value).into();
    }
    line.to_string()
}

fn done(id: &str, lanes: &[&str]) -> Track {
    Track {
        id: TrackId(id.into()),
        project: ProjectId("p".into()),
        title: id.into(),
        column: Column::Done,
        priority: None,
        tags: Vec::new(),
        links: Vec::new(),
        created_at: Timestamp::from_unix_secs(0).unwrap(),
        updated_at: Timestamp::from_unix_secs(0).unwrap(),
        archived_at: None,
        after: Vec::new(),
        auto_start: None,
        lanes: lanes.iter().map(|lane| (*lane).into()).collect(),
        model: None,
    }
}

fn estimate(tracks: &[Track], lines: &[String]) -> String {
    let history = parse_history(&lines.join("\n"), &ProjectId("p".into()));
    let lanes = BTreeSet::from(["api".to_owned()]);
    line(&lanes, &tracks.iter().collect::<Vec<_>>(), &history)
}

#[test]
fn fewer_than_three_records_give_no_number() {
    let tracks = [done("a", &["api"]), done("b", &["api"])];
    assert_eq!(
        estimate(&tracks, &[]),
        "  - Deck の推定：費用（API換算） 分からない（実績 0 件） ／ 時間 分からない（実績 0 件）"
    );
    let lines = [
        run("p", "a", "s1", 1_000_000, &[]),
        run("p", "b", "s2", 2_000_000, &[]),
    ];
    assert_eq!(
        estimate(&tracks, &lines),
        "  - Deck の推定：費用（API換算） 分からない（実績 2 件） ／ 時間 分からない（実績 2 件）"
    );
}

#[test]
fn three_records_give_the_median_the_range_and_the_count() {
    let tracks = [
        done("a", &["api"]),
        done("b", &["api", "web"]),
        done("c", &["api"]),
    ];
    let lines = [
        run("p", "a", "s1", 1_000_000, &[]),
        // 同じセッションの後の行が代わる。
        run("p", "b", "s2", 99_000_000, &[]),
        run("p", "b", "s2", 2_500_000, &[("active_ms", 7_500_000)]),
        // Track の値はセッションの合計。
        run("p", "c", "s3", 3_000_000, &[]),
        run("p", "c", "s4", 1_000_000, &[]),
        "読めない行".into(),
    ];
    assert_eq!(
        estimate(&tracks, &lines),
        "  - Deck の推定：費用（API換算） 中央値 $2.50（$1.00〜$4.00、実績 3 件） ／ 時間 中央値 20分（10分〜2時間5分、実績 3 件）"
    );
}

#[test]
fn missing_costs_are_marked_and_unmeasured_tracks_are_left_out() {
    let tracks: Vec<Track> = ["a", "b", "c", "d", "e"]
        .iter()
        .map(|id| done(id, &["api"]))
        .collect();
    let codex = |track: &str, session: &str| {
        let mut line: serde_json::Value =
            serde_json::from_str(&run("p", track, session, 0, &[])).unwrap();
        line["executor"] = UNMEASURED_EXECUTOR.into();
        line.to_string()
    };
    let lines = [
        run("p", "a", "s1", 1_000_000, &[]),
        codex("a", "s2"),
        run("p", "b", "s3", 2_000_000, &[]),
        // 費用だけ取れないセッション（時間は取れる）。
        run("p", "b", "s4", 0, &[]),
        run("p", "c", "s5", 3_000_000, &[]),
        // 全部が取れない Track と、ほかの Track と共有したセッションのある Track は比べない。
        codex("d", "s6"),
        run("p", "e", "s7", 9_000_000, &[("tracks_bound", 2)]),
    ];
    assert_eq!(
        estimate(&tracks, &lines),
        "  - Deck の推定：費用（API換算） 中央値 $2.00（$1.00〜$3.00、実績 3 件、うち 2 件は一部が取れず実際はそれ以上） ／ 時間 中央値 10分（10分〜20分、実績 3 件、うち 1 件は一部が取れず実際はそれ以上）"
    );
}

#[test]
fn other_projects_other_lanes_and_unfinished_tracks_are_not_mixed_in() {
    let mut open = done("open", &["api"]);
    open.column = Column::InProgress;
    let tracks = [
        done("a", &["api"]),
        done("web", &["web"]),
        open,
        done("q", &["api"]),
    ];
    let lines = [
        run("p", "a", "s1", 1_000_000, &[]),
        run("p", "web", "s2", 1_000_000, &[]),
        run("p", "open", "s3", 1_000_000, &[]),
        // 台帳の企画が違う行。
        run("other", "q", "s4", 1_000_000, &[]),
    ];
    assert!(
        estimate(&tracks, &lines).contains("費用（API換算） 分からない（実績 1 件）"),
        "{}",
        estimate(&tracks, &lines)
    );
}

#[test]
fn a_missing_file_is_zero_records_and_an_unreadable_one_is_unknown() {
    let dir = tempfile::tempdir().unwrap();
    let project = ProjectId("p".into());
    let missing = read_history(&dir.path().join("none.jsonl"), &project);
    assert!(missing.is_some_and(|history| history.is_empty()));
    // フォルダは本文として読めない。
    assert!(read_history(dir.path(), &project).is_none());
}
