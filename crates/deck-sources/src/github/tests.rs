use super::*;
use crate::CommandOutput;
use crate::testing::FakeRunner;

/// `owner/name` の一覧の、初めのページの問い合わせ。
fn issues_of(owner: &str, name: &str) -> String {
    format!("gh api graphql -f {ISSUES_QUERY} -f owner={owner} -f name={name} -F first=100")
}

fn prs_of(owner: &str, name: &str) -> String {
    format!("gh api graphql -f {PRS_QUERY} -f owner={owner} -f name={name} -F first=100")
}

fn issues_line() -> String {
    issues_of("o", "r")
}

fn prs_line() -> String {
    prs_of("o", "r")
}

const CHECKS: &str =
    "gh pr list --repo o/r --state open --limit 1000 --json number,statusCheckRollup";

fn board_line() -> String {
    format!("gh api graphql -f {BOARD_QUERY} -f owner=o -F number=7")
}

fn rate_line() -> String {
    format!("gh api graphql -f {RATE_QUERY}")
}

fn rate(remaining: u32) -> String {
    serde_json::json!({"data": {"rateLimit": {"remaining": remaining, "resetAt": "2026-12-01T10:00:00Z"}}})
        .to_string()
}

/// 利用枠が残っている状態の偽の `gh`。
fn runner() -> FakeRunner {
    FakeRunner::default().ok(&rate_line(), &rate(5000))
}

fn repo() -> RepoRef {
    RepoRef {
        owner: "o".into(),
        name: "r".into(),
    }
}

fn config() -> ProjectConfig {
    ProjectConfig {
        id: ProjectId("deck".into()),
        name: "Deck".into(),
        column: Column::InProgress,
        priority: Some(Priority::P1),
        tags: vec![Tag("rebuild".into())],
        repos: vec![repo()],
        board: Some(GitHubBoard {
            owner: "o".into(),
            number: 7,
        }),
    }
}

fn issue(number: u32, state: &str, labels: &[&str]) -> serde_json::Value {
    serde_json::json!({
        "number": number, "title": format!("t{number}"), "body": "本文", "state": state,
        "labels": labels.iter().map(|name| serde_json::json!({"name": name})).collect::<Vec<_>>(),
        "updatedAt": "2026-12-01T09:00:00Z",
    })
}

fn pr(number: u32, state: &str, draft: bool, body: &str, closes: &[u32]) -> serde_json::Value {
    serde_json::json!({
        "number": number, "url": format!("https://github.com/o/r/pull/{number}"),
        "state": state, "isDraft": draft, "headRefOid": "abc", "body": body,
        "closingIssuesReferences": closes.iter().map(|n| serde_json::json!(
            {"number": n, "repository": {"name": "R", "owner": {"login": "O"}}}
        )).collect::<Vec<_>>(),
        "author": {"login": "sorairodesk", "is_bot": false},
        "headRefName": format!("feature/pr-{number}"), "isCrossRepository": false,
        "headRepositoryOwner": {"login": "O"},
    })
}

/// fork から出した PR（[`pr`] と同じ形で、head のリポジトリが外にある）。
fn fork_pr(number: u32, state: &str, draft: bool, body: &str, closes: &[u32]) -> serde_json::Value {
    let mut value = pr(number, state, draft, body, closes);
    value["author"] = serde_json::json!({"login": "someone", "is_bot": false});
    value["headRefName"] = serde_json::json!("main");
    value["isCrossRepository"] = serde_json::json!(true);
    value["headRepositoryOwner"] = serde_json::json!({"login": "someone"});
    value
}

fn board(items: &[(u32, Option<&str>)]) -> String {
    let nodes: Vec<_> = items
        .iter()
        .map(|(number, status)| {
            serde_json::json!({
                "content": {"url": format!("https://github.com/O/R/issues/{number}")},
                "fieldValueByName": status.map(|name| serde_json::json!({"name": name})),
            })
        })
        // 下書きの項目（URL なし）が混ざっていても読み飛ばす。
        .chain([serde_json::json!({"content": {}, "fieldValueByName": {"name": "Todo"}})])
        .collect();
    serde_json::json!({"data": {"repositoryOwner": {"projectV2": {"items": {"nodes": nodes,
        "pageInfo": {"hasNextPage": false, "endCursor": null}}}}}})
    .to_string()
}

fn json(values: Vec<serde_json::Value>) -> String {
    serde_json::Value::Array(values).to_string()
}

/// `gh` の形の Issue か PR を、GraphQL の一覧の形にする。書いた人を決めていなければ Deck の名義にする。
fn node(mut value: serde_json::Value) -> serde_json::Value {
    for key in ["labels", "closingIssuesReferences"] {
        if let Some(items) = value.get(key).cloned() {
            value[key] = serde_json::json!({ "nodes": items });
        }
    }
    if value.get("author").is_none() {
        value["author"] = serde_json::json!({"login": "deck"});
    }
    if value["author"].is_object() {
        value["author"]["__typename"] = serde_json::json!("User");
    }
    if value.get("updatedAt").is_none() {
        value["updatedAt"] = serde_json::json!("2026-12-01T09:00:00Z");
    }
    value
}

/// 一覧の1ページ。続きがあれば `next` に位置を入れる。
fn page(values: Vec<serde_json::Value>, next: Option<&str>) -> String {
    let nodes: Vec<_> = values.into_iter().map(node).collect();
    serde_json::json!({"data": {"repository": {"list": {"nodes": nodes,
        "pageInfo": {"hasNextPage": next.is_some(), "endCursor": next}}}}})
    .to_string()
}

/// 一覧で読んだ形の PR。
fn listed(repo: &RepoRef, prs: Vec<serde_json::Value>) -> Vec<ListedPr> {
    prs.into_iter()
        .map(|pr| ListedPr::read(repo, serde_json::from_value(node(pr)).unwrap()).unwrap())
        .collect()
}

/// 1ページに収まる一覧。
fn list(values: Vec<serde_json::Value>) -> String {
    page(values, None)
}

fn source(runner: FakeRunner) -> GitHubSource<FakeRunner> {
    GitHubSource::with_runner(vec![config()], runner)
}

fn ok_output(stdout: &str) -> CommandOutput {
    CommandOutput {
        code: Some(0),
        stdout: stdout.into(),
        stderr: String::new(),
    }
}

fn failing(code: i32, stderr: &str) -> Result<CommandOutput, SourceError> {
    Ok(CommandOutput {
        code: Some(code),
        stdout: String::new(),
        stderr: stderr.into(),
    })
}

/// `IN_PROGRESS` は実行中の check run、ほかは終わった check run の結果。
fn checks(number: u32, results: &[&str]) -> serde_json::Value {
    let rollup: Vec<_> = results
        .iter()
        .map(|result| match *result {
            "IN_PROGRESS" => serde_json::json!(
                {"__typename": "CheckRun", "status": "IN_PROGRESS", "conclusion": ""}),
            result => serde_json::json!(
                {"__typename": "CheckRun", "status": "COMPLETED", "conclusion": result}),
        })
        .collect();
    serde_json::json!({"number": number, "statusCheckRollup": rollup})
}

#[test]
fn ci_is_failed_over_pending_over_passed() {
    let parse = |value: serde_json::Value| -> Option<CiState> {
        let pr: PrChecks = serde_json::from_value(value).unwrap();
        ci_state(&pr.status_check_rollup)
    };
    assert_eq!(parse(checks(1, &[])), None);
    assert_eq!(
        parse(checks(1, &["SUCCESS", "SKIPPED"])),
        Some(CiState::Passed)
    );
    assert_eq!(
        parse(checks(1, &["IN_PROGRESS", "FAILURE", "SUCCESS"])),
        Some(CiState::Failed)
    );
    let status = |state: &str| {
        parse(serde_json::json!({"number": 1,
            "statusCheckRollup": [{"__typename": "StatusContext", "state": state}]}))
    };
    assert_eq!(status("PENDING"), Some(CiState::Pending));
    assert_eq!(status("ERROR"), Some(CiState::Failed));
}

#[test]
fn timed_out_checks_are_noted_apart_from_other_failures() {
    let note = |results: &[(&str, &str)]| {
        let rollup: Vec<_> = results
            .iter()
            .map(|(name, result)| {
                serde_json::json!({"__typename": "CheckRun", "name": name,
                    "status": "COMPLETED", "conclusion": result})
            })
            .collect();
        let pr: PrChecks =
            serde_json::from_value(serde_json::json!({"number": 1, "statusCheckRollup": rollup}))
                .unwrap();
        timed_out_note(&pr.status_check_rollup).map(|note| note.reason.unwrap())
    };
    assert_eq!(note(&[("lint", "CANCELLED"), ("test", "FAILURE")]), None);
    assert_eq!(
        note(&[("test", "TIMED_OUT"), ("lint", "SUCCESS")]),
        Some("test".to_owned())
    );
    assert_eq!(
        note(&[("test", "TIMED_OUT"), ("lint", "CANCELLED")]),
        Some("test。ほかに失敗もある".to_owned())
    );
    assert_eq!(
        note(&[("", "TIMED_OUT")]),
        Some("どの検査かは分からない".to_owned())
    );
    let many = ["a", "b", "c", "d"].map(|name| (name, "TIMED_OUT"));
    assert_eq!(note(&many), Some("a、b、c ほか1件".to_owned()));
}

#[test]
fn projects_come_from_config_without_calling_gh() {
    let source = source(FakeRunner::default());
    let projects = source.fetch_projects().unwrap().items;
    assert_eq!(projects.len(), 1);
    assert_eq!(projects[0].name, "Deck");
    assert_eq!(projects[0].repos, [repo()]);
    assert!(source.runner.calls.lock().unwrap().is_empty());
}

#[test]
fn works_get_column_priority_tags_and_pr() {
    let runner = runner()
        .ok(
            &board_line(),
            // 閉じた #3 は Project で In Progress のままでも Done になる。開いた #5 は Project で
            // Done でも Done にしない（#299）。
            &board(&[
                (1, Some("In Progress")),
                (2, Some("Preview")),
                (3, Some("In Progress")),
                (4, None),
                (5, Some("Done")),
            ]),
        )
        .ok(
            &issues_line(),
            &list(vec![
                issue(1, "OPEN", &["priority:3", "priority:2", "feature"]),
                issue(2, "OPEN", &["priority:9"]),
                issue(3, "CLOSED", &[]),
                issue(4, "OPEN", &[]),
                issue(5, "OPEN", &[]),
            ]),
        )
        .ok(
            &prs_line(),
            &list(vec![pr(10, "OPEN", true, "Refs #1\nRefs #2", &[])]),
        )
        .ok(CHECKS, &json(vec![checks(10, &["SUCCESS", "IN_PROGRESS"])]));
    let mut works = source(runner).fetch_works().unwrap().items;
    works.reverse(); // 番号の新しい順で来る。
    let columns: Vec<_> = works.iter().map(|w| w.column).collect();
    assert_eq!(
        columns,
        [
            Column::InProgress,
            Column::Preview,
            Column::Done,
            Column::Idea,
            Column::Preview
        ]
    );
    assert_eq!(works[0].priority, Some(Priority::P2));
    assert_eq!(works[0].tags, [Tag("feature".into())]);
    assert_eq!(works[1].priority, None);
    assert_eq!(works[1].tags, [Tag("priority:9".into())]);
    assert_eq!(works[0].pr.as_ref().unwrap().state, PrState::Draft);
    assert_eq!(works[0].pr.as_ref().unwrap().ci, Some(CiState::Pending));
    // 2つ目の Refs（親の Issue）には PR を付けない。
    assert_eq!(works[1].pr, None);
    assert_eq!(works[0].work.project, ProjectId("deck".into()));
}

#[test]
fn priority_labels_cover_0_to_4_highest_wins_and_out_of_range_stays_a_tag() {
    let labels = |names: &[&str]| {
        names
            .iter()
            .map(|name| Label {
                name: (*name).to_string(),
            })
            .collect::<Vec<_>>()
    };
    // 0 と 4 は、前の版が読めない値なので、この版では優先度にせずタグのまま残す。
    for name in ["priority:0", "priority:4"] {
        let (priority, tags) = priority_and_tags(&labels(&[name]));
        assert_eq!(priority, None, "{name}");
        assert_eq!(tags, [Tag(name.into())]);
    }
    // 複数あれば高いほう（小さい値）を採る。
    assert_eq!(
        priority_and_tags(&labels(&["priority:4", "priority:1"])).0,
        Some(Priority::P1)
    );
    assert_eq!(
        priority_and_tags(&labels(&["priority:3", "priority:0"])).0,
        Some(Priority::P3)
    );
    // 旧3段階の意味は変わらない。
    assert_eq!(
        priority_and_tags(&labels(&["priority:1", "priority:2"])).0,
        Some(Priority::P1)
    );
    // 範囲外は優先度にせずタグのまま残す。
    let (priority, tags) = priority_and_tags(&labels(&["priority:5", "feature"]));
    assert_eq!(priority, None);
    assert_eq!(tags, [Tag("priority:5".into()), Tag("feature".into())]);
    // 優先度ラベルはタグに出さない。
    let (priority, tags) = priority_and_tags(&labels(&["priority:2", "feature"]));
    assert_eq!(priority, Some(Priority::P2));
    assert_eq!(tags, [Tag("feature".into())]);
}

#[test]
fn pr_choice_prefers_closing_then_open_then_newest() {
    let prs = listed(
        &repo(),
        vec![
            pr(10, "MERGED", false, "", &[1]),
            pr(11, "OPEN", false, "refs #1", &[]),
            pr(12, "CLOSED", false, "Refs #2", &[]),
            pr(13, "MERGED", false, "Refs #2", &[]),
            pr(14, "OPEN", false, "Refs #2", &[]),
            pr(15, "OPEN", false, "Refs #2", &[]),
        ],
    );
    let linked = link_prs(prs.iter());
    assert_eq!(linked[&1].number, 10);
    assert_eq!(linked[&2].number, 15);
}

/// develop 向けの PR は GitHub の「閉じる Issue」に入らないので、本文の `Closes` からもつなぐ（#1485）。
#[test]
fn a_pr_that_only_says_closes_in_its_body_is_linked() {
    let prs = listed(
        &repo(),
        vec![
            pr(10, "OPEN", true, "直した。\n\nCloses #1\nFixes #2", &[]),
            pr(11, "MERGED", false, "Closes #3", &[]),
            // 続きの段の PR が開いていれば、`Closes` を書いて merge した PR より先に選ぶ。
            pr(13, "OPEN", true, "Refs #3", &[]),
            // GitHub が読んだ対応は、今までどおり本文より強い。
            pr(14, "MERGED", false, "", &[4]),
            pr(15, "OPEN", false, "Closes #4", &[]),
            fork_pr(16, "OPEN", false, "Closes #5", &[]),
            // 別の Issue の `Refs` も書いた PR は、今までどおり `Refs` の作業にだけ付ける。
            pr(17, "MERGED", false, "Refs #7", &[]),
            pr(18, "OPEN", false, "Closes #8\n\nRefs #7", &[]),
        ],
    );
    let linked = link_prs(prs.iter());
    let mut numbers: Vec<(u32, u32)> = linked.iter().map(|(i, pr)| (*i, pr.number)).collect();
    numbers.sort_unstable();
    assert_eq!(numbers, [(1, 10), (3, 13), (4, 14), (7, 18)]);
}

#[test]
fn closing_words_are_read_as_github_reads_them() {
    let read = |body: &str| closing::first_closing(&repo(), body);
    for word in [
        "close", "closes", "closed", "fix", "fixes", "fixed", "resolve", "resolves", "resolved",
        "CLOSES", "Fixes",
    ] {
        assert_eq!(read(&format!("{word} #1")), Some(1), "{word}");
        assert_eq!(read(&format!("（{word}: #1）")), Some(1), "{word}:");
    }
    assert_eq!(
        read("- fixes O/r#2。\n- Closes #1"),
        Some(2),
        "先に書いた方"
    );
    assert_eq!(read("closes other/r#1, closes #3"), Some(3));
    assert_eq!(read("closes https://github.com/o/r/issues/7"), Some(7));
    for body in [
        "",
        "Closes",
        "Closes #",
        "Closes#1",
        "Closes #x",
        "Closes #1a",
        "Closes #99999999999",
        "fixes the bug of #1",
        "discloses #1",
        "auto-close #1",
        "closes other/r#1",
        "closes o/r2#1",
        "closes https://github.com/o/other/issues/7",
        "Refs #1",
    ] {
        assert_eq!(read(body), None, "{body}");
    }
}

/// 例や引用に書いた `Closes` で、受け持っていない Issue につながない。
#[test]
fn closing_words_in_examples_and_quotes_are_not_read() {
    let read = |body: &str| closing::first_closing(&repo(), body);
    for body in [
        "本文に `Closes #1` を書く",
        "``a ` closes #1`` を書く",
        "Closes `#1`",
        "closes `x` #1",
        "```\nCloses #1\n```",
        "~~~md\n```\nCloses #1\n~~~",
        "````\n```\nCloses #1\n````",
        "```\nCloses #1",
        "```\n``` まだ中\nCloses #1\n```",
        "- ```\n  Closes #1\n  ```",
        "```\n- ```\nCloses #1\n```",
        "1. ~~~\n   Closes #1\n   ~~~",
        "> Closes #1",
        "<!-- 閉じる Issue は Closes #1 -->",
        "<!--\nCloses #1\n-->",
        "<details>\n<blockquote>\n<li>fixes #1</li>\n</blockquote>\n</details>",
    ] {
        assert_eq!(read(body), None, "{body}");
    }
    for body in [
        "```\nx\n```\nCloses #1",
        "`x` を直す。closes #1",
        "閉じていない ` のあと closes #1",
        "```x``` closes #1",
        "<!-- 説明 -->\nCloses #1",
        "> 引用\n\nCloses #1",
        "- ```\n  x\n  ```\n- Closes #1",
        "<!--\n```\n-->\nCloses #1",
        "`<!--` を書く\nCloses #1",
    ] {
        assert_eq!(read(body), Some(1), "{body}");
    }
}

/// fork から `Closes #N` の Ready の PR を出しても、作業セッションの Draft の PR に代わってつながらない
/// （#319）。fork の PR しかない Issue には PR を付けない。
#[test]
fn a_pr_from_a_fork_is_never_linked() {
    let prs = listed(
        &repo(),
        vec![
            pr(10, "OPEN", true, "Refs #1", &[]),
            fork_pr(11, "OPEN", false, "", &[1]),
            fork_pr(12, "OPEN", false, "Refs #2", &[2]),
        ],
    );
    let linked = link_prs(prs.iter());
    assert_eq!(linked.len(), 1);
    assert_eq!(linked[&1].number, 10);
    assert_eq!(
        linked[&1].origin,
        Some(PrOrigin {
            author: "sorairodesk".into(),
            head_branch: "feature/pr-10".into(),
            cross_repository: false,
        })
    );
}

/// fork が消えて head のリポジトリの持ち主が読めない PR も、外から来たものとみなす。作者が消えた
/// PR は作者を空にする。
#[test]
fn a_pr_whose_head_repository_is_gone_counts_as_a_fork() {
    let mut gone = pr(10, "MERGED", false, "", &[1]);
    gone["headRepositoryOwner"] = serde_json::Value::Null;
    gone["author"] = serde_json::Value::Null;
    let prs = listed(&repo(), vec![gone.clone()]);
    assert!(link_prs(prs.iter()).is_empty());
    let origin = prs[0].pr.origin.clone().unwrap();
    assert!(origin.cross_repository);
    assert_eq!(origin.author, "");
}

#[test]
fn closing_reference_of_another_repo_is_ignored() {
    let other = RepoRef {
        owner: "o".into(),
        name: "other".into(),
    };
    let prs = listed(&other, vec![pr(10, "OPEN", false, "", &[1])]);
    assert!(link_prs(prs.iter()).is_empty());
}

#[test]
fn first_refs_boundaries() {
    assert_eq!(first_refs("Refs #12。"), Some(12));
    assert_eq!(first_refs("関連: refs #3, #4"), Some(3));
    assert_eq!(first_refs("Refs #abc\nRefs #5"), Some(5));
    assert_eq!(first_refs("Refs 5"), None);
    assert_eq!(first_refs("Refs #"), None);
    assert_eq!(first_refs("Refs #99999999999"), None);
    assert_eq!(first_refs(""), None);
}

#[test]
fn unknown_status_fails() {
    let runner = runner()
        .ok(&board_line(), &board(&[(1, Some("Blocked"))]))
        .ok(&issues_line(), &list(vec![issue(1, "OPEN", &[])]))
        .ok(&prs_line(), &list(vec![]));
    assert!(matches!(
        source(runner).fetch_works(),
        Err(SourceError::Failed(message)) if message.contains("Blocked")
    ));
}

#[test]
fn auth_errors_are_unauthorized() {
    for (code, stderr, unauthorized) in [
        (4, "To get started with GitHub CLI", true),
        (1, "HTTP 401: Bad credentials", true),
        (1, "please run: gh auth login", true),
        (
            1,
            "error: your authentication token is missing required scopes [read:project]",
            true,
        ),
        (1, "HTTP 502", false),
    ] {
        let runner = runner().respond(&board_line(), failing(code, stderr));
        let error = source(runner).fetch_works().unwrap_err();
        assert_eq!(
            matches!(error, SourceError::Unauthorized(_)),
            unauthorized,
            "{stderr}"
        );
    }
}

#[test]
fn runner_errors_are_passed_through() {
    let timeout = SourceError::Failed("時間切れ".into());
    let runner = runner().respond(&board_line(), Err(timeout));
    // 種類はそのままで、どの企画の GitHub Projects かを文に足す。
    assert!(matches!(
        source(runner).fetch_works(),
        Err(SourceError::Failed(message)) if message == "企画「Deck」: 時間切れ"
    ));
}

#[test]
fn work_detail_includes_pr_body_and_files_from_all_pages() {
    let runner = runner()
        .ok(
            "gh issue view 1 --repo o/r --json number,title,body,labels,state,updatedAt,author",
            &issue(1, "OPEN", &[]).to_string(),
        )
        .ok(&board_line(), &board(&[(1, Some("Todo"))]))
        .ok(
            &prs_line(),
            &list(vec![pr(10, "OPEN", false, "Refs #1", &[])]),
        )
        .ok(
            "gh pr view 10 --repo o/r --json title,body,statusCheckRollup",
            r#"{"title":"PR","body":"Refs #1"}"#,
        )
        .ok(
            "gh api --paginate --slurp repos/o/r/pulls/10/files?per_page=100",
            r#"[[{"filename":"a","additions":1,"deletions":0,"patch":"@@"}],
                [{"filename":"b.png","additions":0,"deletions":0}]]"#,
        );
    let work = WorkRef {
        project: ProjectId("deck".into()),
        repo: repo(),
        issue: IssueNumber(1),
    };
    let detail = source(runner).fetch_work_detail(&work).unwrap();
    assert_eq!(detail.body_markdown, "本文");
    assert_eq!(detail.summary.column, Column::Todo);
    let pr = detail.pr.unwrap();
    assert_eq!(pr.title, "PR");
    let files: Vec<_> = pr
        .files
        .iter()
        .map(|f| (f.path.as_str(), f.patch.is_some()))
        .collect();
    assert_eq!(files, [("a", true), ("b.png", false)]);
}

/// 1回の実行に時間をかけ、同時に動いた数の最大を数える偽の `gh`。
struct SlowRunner {
    inner: FakeRunner,
    running: std::sync::atomic::AtomicUsize,
    peak: std::sync::atomic::AtomicUsize,
}

impl CommandRunner for SlowRunner {
    fn run(&self, program: &str, args: &[&str]) -> Result<CommandOutput, SourceError> {
        use std::sync::atomic::Ordering::SeqCst;
        let now = self.running.fetch_add(1, SeqCst) + 1;
        self.peak.fetch_max(now, SeqCst);
        std::thread::sleep(std::time::Duration::from_millis(100));
        let result = self.inner.run(program, args);
        self.running.fetch_sub(1, SeqCst);
        result
    }
}

fn detail_runner(pr_for_issue: bool) -> FakeRunner {
    let body = if pr_for_issue { "Refs #1" } else { "Refs #2" };
    runner()
        .ok(
            "gh issue view 1 --repo o/r --json number,title,body,labels,state,updatedAt,author",
            &issue(1, "OPEN", &[]).to_string(),
        )
        .ok(&board_line(), &board(&[(1, Some("Todo"))]))
        .ok(&prs_line(), &list(vec![pr(10, "OPEN", false, body, &[])]))
        .ok(
            "gh pr view 10 --repo o/r --json title,body,statusCheckRollup",
            r#"{"title":"PR","body":"Refs #1"}"#,
        )
        .ok(
            "gh api --paginate --slurp repos/o/r/pulls/10/files?per_page=100",
            r#"[[{"filename":"a","additions":1,"deletions":0,"patch":"@@"}]]"#,
        )
}

fn work_1() -> WorkRef {
    WorkRef {
        project: ProjectId("deck".into()),
        repo: repo(),
        issue: IssueNumber(1),
    }
}

#[test]
fn work_detail_runs_gh_in_parallel_with_at_most_four_at_once() {
    use std::sync::atomic::{AtomicUsize, Ordering::SeqCst};
    let runner = SlowRunner {
        inner: detail_runner(true),
        running: AtomicUsize::new(0),
        peak: AtomicUsize::new(0),
    };
    let source = GitHubSource::with_runner(vec![config()], runner);
    let started = std::time::Instant::now();
    assert!(source.fetch_work_detail(&work_1()).unwrap().pr.is_some());
    // 順に呼ぶと 5 回 × 100ms かかる。並べると、PR の一覧のあとに PR の本文と差分を並べた 2 段になる。
    assert!(started.elapsed() < std::time::Duration::from_millis(400));
    let peak = source.runner.peak.load(SeqCst);
    assert!((2..=4).contains(&peak), "同時に動いた数: {peak}");
}

#[test]
fn work_detail_without_linked_pr_skips_pr_calls() {
    let source = source(detail_runner(false));
    let detail = source.fetch_work_detail(&work_1()).unwrap();
    assert!(detail.pr.is_none() && detail.summary.pr.is_none());
    let calls = source.runner.calls.lock().unwrap();
    assert_eq!(calls.len(), 3, "{calls:?}");
}

#[test]
fn work_detail_failure_of_any_call_fails_the_whole_detail() {
    let runner = detail_runner(true).respond(
        "gh pr view 10 --repo o/r --json title,body,statusCheckRollup",
        Err(SourceError::Failed("時間切れ".into())),
    );
    assert_eq!(
        source(runner).fetch_work_detail(&work_1()),
        Err(SourceError::Failed("時間切れ".into()))
    );
}

#[test]
fn work_detail_shares_the_board_fetch_and_works_refresh_it() {
    let source = source(detail_runner(true));
    let board_calls = |source: &GitHubSource<FakeRunner>| {
        source
            .runner
            .calls
            .lock()
            .unwrap()
            .iter()
            .filter(|line| **line == board_line())
            .count()
    };
    source.fetch_work_detail(&work_1()).unwrap();
    source.fetch_work_detail(&work_1()).unwrap();
    assert_eq!(
        board_calls(&source),
        1,
        "30秒以内の2回目は board を取り直さない"
    );
    // 一覧の取得は必ず取り直し、その結果を詳細が使う。
    let runner = detail_runner(true)
        .ok(&issues_line(), &list(vec![issue(1, "OPEN", &[])]))
        .ok(CHECKS, "[]");
    let source = self::source(runner);
    source.fetch_works().unwrap();
    source.fetch_work_detail(&work_1()).unwrap();
    assert_eq!(board_calls(&source), 1);
}

#[test]
fn failed_board_fetch_is_not_kept() {
    let failed = detail_runner(true).respond(&board_line(), Err(SourceError::Failed("x".into())));
    let source = source(failed);
    assert!(source.fetch_work_detail(&work_1()).is_err());
    assert!(source.fetch_work_detail(&work_1()).is_err());
    let calls = source.runner.calls.lock().unwrap();
    assert_eq!(calls.iter().filter(|l| **l == board_line()).count(), 2);
}

#[test]
fn work_detail_outside_config_does_not_call_gh() {
    let source = source(FakeRunner::default());
    let work = WorkRef {
        project: ProjectId("other".into()),
        repo: repo(),
        issue: IssueNumber(1),
    };
    assert!(source.fetch_work_detail(&work).is_err());
    assert!(source.runner.calls.lock().unwrap().is_empty());
}

/// 本物の `gh` でこのリポジトリ（sorairodesk/projectdeck）を読む。
/// 手で `cargo test -p deck-sources -- --ignored` を流して確かめる。
#[test]
#[ignore = "本物の gh を呼ぶ"]
fn real_gh_reads_project_deck() {
    let repo = RepoRef {
        owner: "sorairodesk".into(),
        name: "projectdeck".into(),
    };
    let project = ProjectConfig {
        id: ProjectId("project-deck".into()),
        name: "Project Deck".into(),
        column: Column::InProgress,
        priority: None,
        tags: vec![],
        repos: vec![repo],
        board: None,
    };
    let source = GitHubSource::new(vec![project]);
    let fetched = source.fetch_works().unwrap();
    assert_eq!(fetched.problem, None);
    let works = fetched.items;
    assert!(!works.is_empty());
    // 2回目は、変わった分だけを読む。
    let again = source.fetch_works().unwrap();
    assert_eq!(again.problem, None);
    assert!(again.items.len() >= works.len());
    let with_pr = works.iter().find(|work| work.pr.is_some()).unwrap();
    let detail = source.fetch_work_detail(&with_pr.work).unwrap();
    assert!(!detail.pr.unwrap().files.is_empty());
}

#[test]
fn low_rate_limit_defers_without_listing() {
    let runner = FakeRunner::default().ok(&rate_line(), &rate(MIN_REMAINING - 1));
    let source = source(runner);
    assert!(matches!(
        source.fetch_works(),
        Err(SourceError::Failed(message))
            if message.contains("延期") && message.contains("2026-12-01T10:00:00Z")
    ));
    assert_eq!(*source.runner.calls.lock().unwrap(), [rate_line()]);
}

#[test]
fn missing_board_fails() {
    let runner = runner().ok(&board_line(), r#"{"data":{"repositoryOwner":null}}"#);
    assert!(matches!(
        source(runner).fetch_works(),
        Err(SourceError::Failed(message)) if message.contains("7 番")
    ));
}

/// `o` だけにアカウントを決め、設定にない owner `x` の企画も並べる。
fn accounts_source(runner: FakeRunner) -> GitHubSource<FakeRunner> {
    let other = ProjectConfig {
        id: ProjectId("side".into()),
        name: "Side".into(),
        repos: vec![RepoRef {
            owner: "x".into(),
            name: "y".into(),
        }],
        board: None,
        ..config()
    };
    let accounts = GhAccounts::new([("O".to_string(), std::path::PathBuf::from("/o-gh"))]);
    GitHubSource::with_runner(vec![config(), other], runner).with_accounts(accounts)
}

#[test]
fn works_use_the_account_of_each_owner() {
    let side_issues = issues_of("x", "y");
    let side_prs = prs_of("x", "y");
    let runner = runner()
        .ok(&board_line(), &board(&[(1, Some("Todo"))]))
        .ok(&issues_line(), &list(vec![issue(1, "OPEN", &[])]))
        .ok(&prs_line(), &list(vec![]))
        .ok(&side_issues, &list(vec![issue(2, "OPEN", &[])]))
        .ok(&side_prs, &list(vec![]));
    let source = accounts_source(runner);
    assert_eq!(source.fetch_works().unwrap().items.len(), 2);
    let calls = source.runner.calls.lock().unwrap().clone();
    let dirs = source.runner.dirs.lock().unwrap().clone();
    let got: Vec<_> = calls.into_iter().zip(dirs).collect();
    let o = Some("/o-gh".to_string());
    assert_eq!(
        got,
        [
            // 利用枠は使うアカウントごと（サービスの環境の gh と /o-gh）に調べる。
            (rate_line(), None),
            (rate_line(), o.clone()),
            (board_line(), o.clone()),
            (issues_line(), o.clone()),
            (prs_line(), o),
            (side_issues, None),
            (side_prs, None),
        ]
    );
}

#[test]
fn work_detail_uses_the_account_of_the_repo_owner() {
    let source = accounts_source(detail_runner(true));
    assert!(source.fetch_work_detail(&work_1()).unwrap().pr.is_some());
    let dirs = source.runner.dirs.lock().unwrap().clone();
    // Issue、board、PR の一覧、PR の本文、差分。並べて取るので順は決まらない。
    assert_eq!(dirs.len(), 5, "{dirs:?}");
    assert!(
        dirs.iter().all(|dir| dir.as_deref() == Some("/o-gh")),
        "{dirs:?}"
    );
}

#[test]
fn low_rate_limit_names_the_account() {
    let runner = FakeRunner::default().ok(&rate_line(), &rate(MIN_REMAINING - 1));
    let source = accounts_source(runner);
    // 最初に調べるのはサービスの環境の gh（owner x）。どのアカウントの枠かを文に入れる。
    assert!(matches!(
        source.fetch_works(),
        Err(SourceError::Failed(message))
            if message.contains("延期") && message.contains("x のアカウント（サービスの環境の gh）")
    ));
    // アカウントの owner なら、owner とフォルダを入れる。
    let error = check_rate_limits(
        &FakeRunner::default().ok(&rate_line(), &rate(MIN_REMAINING - 1)),
        &GhAccounts::new([("O".to_string(), std::path::PathBuf::from("/o-gh"))]),
        &[config()],
    )
    .unwrap_err();
    assert!(
        matches!(&error, SourceError::Failed(message) if message.contains("o のアカウント（/o-gh）")),
        "{error}"
    );
    // 企画がなければ owner もないので、アカウントの前置きを付けない。
    let error = check_rate_limits(
        &FakeRunner::default().ok(&rate_line(), &rate(MIN_REMAINING - 1)),
        &GhAccounts::new([("O".to_string(), std::path::PathBuf::from("/o-gh"))]),
        &[],
    )
    .unwrap_err();
    assert!(
        matches!(&error, SourceError::Failed(message)
            if message.contains("延期") && !message.contains("のアカウント")),
        "{error}"
    );
}

#[test]
fn japanese_statuses_are_read() {
    for (status, column) in [
        ("候補", Column::Idea),
        ("採用・未着手", Column::Todo),
        ("未着手", Column::Todo),
        ("作業中", Column::InProgress),
        ("レビュー待ち", Column::Preview),
        ("完了", Column::Done),
        // Deck に「見送り」の列はないので、未決の候補と同じ列にする。
        ("見送り", Column::Idea),
        (" 作業中 ", Column::InProgress),
        ("Todo", Column::Todo),
    ] {
        assert_eq!(column_from_status(status), Ok(column), "{status}");
    }
    assert!(column_from_status("保留").is_err());
}

#[test]
fn an_unknown_status_drops_only_that_issue() {
    let runner = runner()
        .ok(
            &board_line(),
            &board(&[(1, Some("採用・未着手")), (2, Some("Blocked"))]),
        )
        .ok(
            &issues_line(),
            &list(vec![issue(1, "OPEN", &[]), issue(2, "OPEN", &[])]),
        )
        .ok(&prs_line(), &list(vec![]));
    let fetched = source(runner).fetch_works().unwrap();
    let numbers: Vec<_> = fetched.items.iter().map(|w| w.work.issue.0).collect();
    assert_eq!(numbers, [1]);
    assert_eq!(fetched.items[0].column, Column::Todo);
    assert!(matches!(
        fetched.problem,
        Some(SourceError::Failed(message)) if message.contains("o/r#2") && message.contains("Blocked")
    ));
}

/// 別の owner `x` の企画（GitHub Projects なし、リポジトリ `x/y`）を並べる。
fn two_projects(runner: FakeRunner) -> GitHubSource<FakeRunner> {
    let other = ProjectConfig {
        id: ProjectId("side".into()),
        name: "Side".into(),
        repos: vec![RepoRef {
            owner: "x".into(),
            name: "y".into(),
        }],
        board: None,
        ..config()
    };
    GitHubSource::with_runner(vec![config(), other], runner)
}

#[test]
fn a_failing_board_does_not_stop_other_projects() {
    let runner = runner()
        .respond(&board_line(), failing(1, "HTTP 502"))
        .ok(&issues_of("x", "y"), &list(vec![issue(5, "OPEN", &[])]))
        .ok(&prs_of("x", "y"), &list(vec![]));
    let source = two_projects(runner);
    let fetched = source.fetch_works().unwrap();
    let works: Vec<_> = fetched
        .items
        .iter()
        .map(|w| (w.work.project.0.as_str(), w.work.issue.0))
        .collect();
    assert_eq!(works, [("side", 5)]);
    assert!(matches!(
        fetched.problem,
        Some(SourceError::Failed(message)) if message.contains("企画「Deck」") && message.contains("HTTP 502")
    ));
    // 読めない企画のリポジトリは取らない（列が決まらないため）。
    assert!(!source.runner.calls.lock().unwrap().contains(&issues_line()));
}

#[test]
fn a_failing_repo_does_not_stop_other_repos() {
    let runner = runner()
        .ok(&board_line(), &board(&[(1, Some("作業中"))]))
        .respond(&issues_line(), failing(1, "HTTP 502"))
        // 応答が大きすぎたのかもしれないので、小さいページで1度だけ読み直す。
        .respond(
            &issues_line().replace("first=100", "first=20"),
            failing(1, "HTTP 404"),
        )
        .ok(&issues_of("x", "y"), &list(vec![issue(5, "OPEN", &[])]))
        .ok(&prs_of("x", "y"), &list(vec![]));
    let fetched = two_projects(runner).fetch_works().unwrap();
    assert_eq!(fetched.items.len(), 1);
    assert!(matches!(
        fetched.problem,
        Some(SourceError::Failed(message)) if message.starts_with("o/r: ") && message.contains("HTTP 404")
    ));
}

#[test]
fn every_failure_fails_the_whole_fetch() {
    let runner = runner()
        .respond(&board_line(), failing(1, "HTTP 502"))
        .respond(&issues_of("x", "y"), failing(4, "gh auth login"));
    let error = two_projects(runner).fetch_works().unwrap_err();
    // 認証切れがあれば種類は認証切れにする。文には両方を並べる。
    assert!(
        matches!(&error, SourceError::Unauthorized(message)
            if message.contains("HTTP 502") && message.contains("x/y: ") && message.contains(" ／ ")),
        "{error}"
    );
}

#[test]
fn low_rate_limit_of_one_account_does_not_stop_the_other() {
    let o = std::path::PathBuf::from("/o-gh");
    let runner = FakeRunner::default()
        .respond_in(&rate_line(), None, Ok(ok_output(&rate(5000))))
        .respond_in(
            &rate_line(),
            Some("/o-gh"),
            Ok(ok_output(&rate(MIN_REMAINING - 1))),
        )
        .ok(&issues_of("x", "y"), &list(vec![issue(5, "OPEN", &[])]))
        .ok(&prs_of("x", "y"), &list(vec![]));
    let accounts = GhAccounts::new([("O".to_string(), o)]);
    let source = two_projects(runner).with_accounts(accounts);
    let fetched = source.fetch_works().unwrap();
    assert_eq!(fetched.items.len(), 1);
    assert!(matches!(
        fetched.problem,
        Some(SourceError::Failed(message)) if message.contains("o のアカウント（/o-gh）") && message.contains("延期")
    ));
    // 枠の足りないアカウントの企画は、GitHub Projects も読まない。
    assert!(!source.runner.calls.lock().unwrap().contains(&board_line()));
}

#[test]
fn a_project_is_skipped_when_the_account_of_its_board_is_low() {
    // リポジトリは x（サービスの環境の gh）、看板は o（/o-gh）の企画。
    let project = ProjectConfig {
        repos: vec![RepoRef {
            owner: "x".into(),
            name: "y".into(),
        }],
        ..config()
    };
    let runner = FakeRunner::default()
        .respond_in(&rate_line(), None, Ok(ok_output(&rate(5000))))
        .respond_in(
            &rate_line(),
            Some("/o-gh"),
            Ok(ok_output(&rate(MIN_REMAINING - 1))),
        );
    let accounts = GhAccounts::new([("O".to_string(), std::path::PathBuf::from("/o-gh"))]);
    let source = GitHubSource::with_runner(vec![project], runner).with_accounts(accounts);
    assert!(matches!(
        source.fetch_works(),
        Err(SourceError::Failed(message)) if message.contains("o のアカウント（/o-gh）")
    ));
    assert_eq!(source.runner.calls.lock().unwrap().len(), 2);
}

const PR_VIEW: &str = "gh pr view 9 --repo o/r --json number,url,state,isDraft,headRefOid,\
statusCheckRollup,author,headRefName,isCrossRepository,headRepositoryOwner";

fn pr_view(state: &str, draft: bool, checks: Vec<serde_json::Value>) -> String {
    serde_json::json!({
        "number": 9, "url": "https://github.com/o/r/pull/9", "state": state, "isDraft": draft,
        "headRefOid": "def", "statusCheckRollup": checks, "author": {"login": "sorairodesk"},
        "headRefName": "deck/9", "isCrossRepository": false, "headRepositoryOwner": {"login": "o"},
    })
    .to_string()
}

/// 作業セッションの PR は、`gh pr view` を1回だけ呼んで読む。repo の owner のアカウントを使う。
#[test]
fn one_pr_is_read_with_a_single_view_in_the_account_of_its_owner() {
    let failed = vec![
        serde_json::json!({"__typename": "CheckRun", "status": "COMPLETED", "conclusion": "SUCCESS"}),
        serde_json::json!({"__typename": "CheckRun", "status": "COMPLETED", "conclusion": "FAILURE"}),
    ];
    let source = accounts_source(FakeRunner::default().ok(PR_VIEW, &pr_view("OPEN", true, failed)));
    let pr = source.fetch_pr(&repo(), 9).unwrap();
    assert_eq!(
        pr,
        PrRef {
            number: 9,
            url: "https://github.com/o/r/pull/9".into(),
            state: PrState::Draft,
            head_sha: Some("def".into()),
            ci: Some(CiState::Failed),
            ci_note: None,
            origin: Some(PrOrigin {
                author: "sorairodesk".into(),
                head_branch: "deck/9".into(),
                cross_repository: false,
            }),
        }
    );
    // 利用枠も一覧も読まない。
    assert_eq!(*source.runner.calls.lock().unwrap(), [PR_VIEW]);
    assert_eq!(
        *source.runner.dirs.lock().unwrap(),
        [Some("/o-gh".to_string())]
    );
}

/// 1つ読んだ PR も、fork から出たものや head のリポジトリが分からないもの（消えた fork）は外から
/// 出たものとして返す（#319。bot が Track に付ける PR の確かめに使う）。
#[test]
fn a_pr_read_alone_tells_a_fork_and_a_vanished_head() {
    let read = |cross: bool, owner: serde_json::Value| {
        let view = serde_json::json!({
            "number": 9, "url": "https://github.com/o/r/pull/9", "state": "OPEN",
            "isDraft": false, "headRefOid": "def", "statusCheckRollup": [],
            "author": {"login": "someone"}, "headRefName": "main",
            "isCrossRepository": cross, "headRepositoryOwner": owner,
        })
        .to_string();
        let source =
            GitHubSource::with_runner(vec![config()], FakeRunner::default().ok(PR_VIEW, &view));
        source.fetch_pr(&repo(), 9).unwrap().origin.unwrap()
    };
    let fork = read(true, serde_json::json!({"login": "someone"}));
    assert_eq!(fork.author, "someone");
    assert!(fork.cross_repository);
    assert!(read(false, serde_json::Value::Null).cross_repository);
    assert!(read(false, serde_json::json!({"login": "other"})).cross_repository);
    assert!(!read(false, serde_json::json!({"login": "O"})).cross_repository);
}

#[test]
fn a_pr_read_alone_has_no_ci_once_merged_or_without_checks() {
    let passed = vec![serde_json::json!({"__typename": "StatusContext", "state": "SUCCESS"})];
    let merged = GitHubSource::with_runner(
        vec![config()],
        FakeRunner::default().ok(PR_VIEW, &pr_view("MERGED", false, passed)),
    );
    let pr = merged.fetch_pr(&repo(), 9).unwrap();
    assert_eq!((pr.state, pr.ci), (PrState::Merged, None));
    let quiet = GitHubSource::with_runner(
        vec![config()],
        FakeRunner::default().ok(PR_VIEW, &pr_view("OPEN", false, vec![])),
    );
    let pr = quiet.fetch_pr(&repo(), 9).unwrap();
    assert_eq!((pr.state, pr.ci), (PrState::Open, None));
}

#[test]
fn a_pr_read_alone_reports_gh_failures() {
    let source = GitHubSource::with_runner(
        vec![config()],
        FakeRunner::default().respond(
            PR_VIEW,
            Ok(CommandOutput {
                code: Some(4),
                stdout: String::new(),
                stderr: "gh auth login".into(),
            }),
        ),
    );
    assert!(matches!(
        source.fetch_pr(&repo(), 9),
        Err(SourceError::Unauthorized(_))
    ));
}

/// 開いた PR の StatusContext は、`EXPECTED` を検査の途中、`ERROR` を失敗として読む。
#[test]
fn a_pr_read_alone_reads_status_contexts_of_an_open_pr() {
    let read = |states: &[&str]| {
        let checks = states
            .iter()
            .map(|state| serde_json::json!({"__typename": "StatusContext", "state": state}))
            .collect();
        let source = GitHubSource::with_runner(
            vec![config()],
            FakeRunner::default().ok(PR_VIEW, &pr_view("OPEN", false, checks)),
        );
        source.fetch_pr(&repo(), 9).unwrap().ci
    };
    assert_eq!(read(&["SUCCESS", "EXPECTED"]), Some(CiState::Pending));
    assert_eq!(read(&["SUCCESS", "ERROR"]), Some(CiState::Failed));
    assert_eq!(read(&["EXPECTED", "ERROR"]), Some(CiState::Failed));
}

/// 書いた人を付けた Issue。
fn issue_by(number: u32, author: Option<&str>) -> serde_json::Value {
    let mut value = issue(number, "OPEN", &[]);
    value["author"] = match author {
        Some(login) => serde_json::json!({"login": login, "is_bot": false}),
        None => serde_json::Value::Null,
    };
    value
}

#[test]
fn issues_by_someone_other_than_the_deck_account_carry_their_author() {
    let issues = || {
        list(vec![
            issue_by(1, Some("Deck-Owner")),
            issue_by(2, Some("someone")),
            // 消えたアカウントは、Deck の名義ではないので外の人として扱う。
            issue_by(3, None),
            issue_by(4, Some("deck-owner")),
        ])
    };
    let fetch = |rate: serde_json::Value| {
        let runner = FakeRunner::default()
            .ok(&rate_line(), &rate.to_string())
            .ok(&board_line(), &board(&[]))
            .ok(&issues_line(), &issues())
            .ok(&prs_line(), &list(vec![]))
            .ok(&triage_line(&[4, 1]), &no_comments());
        let works = source(runner).fetch_works().unwrap().items;
        works
            .into_iter()
            .map(|work| (work.work.issue.0, work.outside_author))
            .collect::<Vec<_>>()
    };
    let limit = serde_json::json!({"remaining": 5000, "resetAt": "2026-12-01T10:00:00Z"});
    assert_eq!(
        fetch(serde_json::json!({"data": {"viewer": {"login": "deck-owner"}, "rateLimit": limit}})),
        [
            (4, None),
            (3, Some("ghost".to_string())),
            (2, Some("someone".to_string())),
            (1, None),
        ],
        "名義は大文字と小文字を区別せずに比べる"
    );
    // 名義が読めなければ見分けない。
    assert!(
        fetch(serde_json::json!({"data": {"rateLimit": limit}}))
            .iter()
            .all(|(_, author)| author.is_none())
    );
}

/// Idea の Issue のコメントを読む問い合わせ（#163）。
fn triage_line(numbers: &[u32]) -> String {
    format!(
        "gh api graphql -f {} -f owner=o -f name=r",
        triage::query(numbers)
    )
}

fn no_comments() -> String {
    serde_json::json!({"data": {"repository": {}}}).to_string()
}

fn viewer_rate() -> String {
    serde_json::json!({"data": {"viewer": {"login": "deck"},
        "rateLimit": {"remaining": 5000, "resetAt": "2026-12-01T10:00:00Z"}}})
    .to_string()
}

#[test]
fn idea_issues_carry_the_review_and_hold_read_from_deck_comments() {
    let comments = serde_json::json!({"data": {"repository": {
        "i1": {"comments": {"nodes": [
            {"author": {"login": "deck"}, "createdAt": "2026-12-02T00:00:00Z", "url": "u1",
             "body": "<!-- deck-idea-review: adopt by=muse -->\n良い点：速い。"},
            {"author": {"login": "deck"}, "createdAt": "2026-12-03T00:00:00Z", "url": "u2",
             "body": "<!-- deck-idea-hold: until=2027-01-15T00:00:00Z -->\n同期のあとで"},
            {"author": {"login": "someone"}, "createdAt": "2026-12-04T00:00:00Z", "url": "u3",
             "body": "まだ？"},
        ]}},
        "i2": {"comments": {"nodes": []}},
    }}})
    .to_string();
    let runner = FakeRunner::default()
        .ok(&rate_line(), &viewer_rate())
        // 3 は Todo なので読まない。4 は閉じているので Done。
        .ok(&board_line(), &board(&[(3, Some("Todo"))]))
        .ok(
            &issues_line(),
            &list(vec![
                issue(1, "OPEN", &[]),
                issue(2, "OPEN", &[]),
                issue(3, "OPEN", &[]),
                issue(4, "CLOSED", &[]),
            ]),
        )
        .ok(&prs_line(), &list(vec![]))
        .ok(&triage_line(&[2, 1]), &comments);
    let source = source(runner);
    let works = source.fetch_works().unwrap();
    assert_eq!(works.problem, None);
    let triage = |number: u32| {
        works
            .items
            .iter()
            .find(|work| work.work.issue.0 == number)
            .unwrap()
            .triage
            .clone()
    };
    let first = triage(1).unwrap();
    assert_eq!(first.review.unwrap().text_markdown, "良い点：速い。");
    assert_eq!(first.hold.unwrap().reason.as_deref(), Some("同期のあとで"));
    assert_eq!(triage(2), None);
    assert_eq!(triage(3), None);
    assert_eq!(triage(4), None);

    // Issue の更新時刻が変わらなければ、コメントを読み直さない。
    source.fetch_works().unwrap();
    let calls = source.runner.calls.lock().unwrap();
    let reads = calls
        .iter()
        .filter(|line| line.contains("comments(last"))
        .count();
    assert_eq!(reads, 1);
}

#[test]
fn a_failed_comment_read_is_a_problem_but_the_works_still_come() {
    let runner = FakeRunner::default()
        .ok(&rate_line(), &viewer_rate())
        .ok(&board_line(), &board(&[]))
        .ok(&issues_line(), &list(vec![issue(1, "OPEN", &[])]))
        .ok(&prs_line(), &list(vec![]))
        .respond(
            &triage_line(&[1]),
            Ok(CommandOutput {
                code: Some(1),
                stdout: String::new(),
                stderr: "HTTP 502".into(),
            }),
        );
    let works = source(runner).fetch_works().unwrap();
    assert_eq!(works.items.len(), 1);
    assert_eq!(works.items[0].triage, None);
    assert!(
        works
            .problem
            .unwrap()
            .to_string()
            .contains("Idea のコメントを読めない")
    );
}

#[test]
fn a_partly_failed_comment_read_keeps_what_came_and_asks_again_for_the_rest() {
    // GraphQL は一部の要素だけ失敗すると、data に読めた分を入れて失敗で終わる。
    let partial = serde_json::json!({
        "data": {"repository": {
            "i1": {"comments": {"nodes": [
                {"author": {"login": "deck"}, "createdAt": "2026-12-02T00:00:00Z", "url": "u1",
                 "body": "<!-- deck-idea-review: adopt -->\nよい"},
            ]}},
            "i2": null,
        }},
        "errors": [{"message": "Could not resolve to an Issue with the number of 2."}],
    })
    .to_string();
    let runner = FakeRunner::default()
        .ok(&rate_line(), &viewer_rate())
        .ok(&board_line(), &board(&[]))
        .ok(
            &issues_line(),
            &list(vec![issue(1, "OPEN", &[]), issue(2, "OPEN", &[])]),
        )
        .ok(&prs_line(), &list(vec![]))
        .respond(
            &triage_line(&[2, 1]),
            Ok(CommandOutput {
                code: Some(1),
                stdout: partial,
                stderr: "GraphQL: Could not resolve".into(),
            }),
        )
        .ok(&triage_line(&[2]), &no_comments());
    let source = source(runner);
    let works = source.fetch_works().unwrap();
    assert_eq!(works.problem, None);
    let first = works.items.iter().find(|w| w.work.issue.0 == 1).unwrap();
    assert!(first.triage.is_some());
    // 読めなかった 2 は覚えず、次の取得で読み直す。読めた 1 は読み直さない。
    source.fetch_works().unwrap();
    let calls = source.runner.calls.lock().unwrap();
    assert!(calls.contains(&triage_line(&[2])));
    assert_eq!(
        calls
            .iter()
            .filter(|line| line.contains("i1: issue"))
            .count(),
        1
    );
}

#[test]
fn the_work_detail_carries_the_triage_read_by_the_list() {
    let comments = serde_json::json!({"data": {"repository": {
        "i1": {"comments": {"nodes": [
            {"author": {"login": "deck"}, "createdAt": "2026-12-02T00:00:00Z", "url": "u1",
             "body": "<!-- deck-idea-review: decline by=dot -->\n重い"},
        ]}},
    }}})
    .to_string();
    let runner = FakeRunner::default()
        .ok(&rate_line(), &viewer_rate())
        .ok(&board_line(), &board(&[]))
        .ok(&issues_line(), &list(vec![issue(1, "OPEN", &[])]))
        .ok(&prs_line(), &list(vec![]))
        .ok(&triage_line(&[1]), &comments);
    let source = source(runner);
    source.fetch_works().unwrap();
    let work = WorkRef {
        project: ProjectId("deck".into()),
        repo: repo(),
        issue: IssueNumber(1),
    };
    assert_eq!(
        source
            .known_triage(&work)
            .unwrap()
            .review
            .unwrap()
            .by
            .as_deref(),
        Some("dot")
    );
}

/// 決めた行が呼ばれたとき、企画の一覧を入れ替える偽の `gh`。
struct Swapping {
    inner: FakeRunner,
    on: String,
    catalog: ProjectCatalog,
    next: Vec<ProjectConfig>,
}

impl CommandRunner for Swapping {
    fn run(&self, program: &str, args: &[&str]) -> Result<CommandOutput, SourceError> {
        if format!("{program} {}", args.join(" ")) == self.on {
            self.catalog
                .replace(crate::CatalogSnapshot::new(self.next.clone()));
        }
        self.inner.run(program, args)
    }
}

#[test]
fn a_catalog_replaced_during_a_fetch_takes_effect_from_the_next_one() {
    let plain = |id: &str, name: &str| ProjectConfig {
        id: ProjectId(id.into()),
        repos: vec![RepoRef {
            owner: "o".into(),
            name: name.into(),
        }],
        board: None,
        ..config()
    };
    let one = list(vec![issue(1, "OPEN", &[])]);
    // 最初の企画（o/r）の取得の、始め（利用枠の確かめ）と途中で、それを外して別の企画（o/s）を足す。
    for on in [rate_line(), issues_line()] {
        let inner = runner()
            .ok(&issues_line(), &one)
            .ok(&prs_line(), &list(vec![]))
            .ok(&issues_of("o", "s"), &one)
            .ok(&prs_of("o", "s"), &list(vec![]));
        let catalog = ProjectCatalog::from(vec![plain("deck", "r")]);
        let swapping = Swapping {
            inner,
            on,
            catalog: catalog.clone(),
            next: vec![plain("later", "s")],
        };
        let source = GitHubSource::with_runner(catalog, swapping);
        let fetched = || -> Vec<String> {
            let works = source.fetch_works().unwrap();
            assert_eq!(works.problem, None);
            let ids = works.items.into_iter().map(|work| work.work.project.0);
            ids.collect()
        };
        assert_eq!(fetched(), ["deck"]);
        assert_eq!(
            *source.runner.inner.calls.lock().unwrap(),
            [rate_line(), issues_line(), prs_line()]
        );
        assert_eq!(fetched(), ["later"]);
        assert_eq!(source.fetch_projects().unwrap().items[0].id.0, "later");
    }
}

mod large;
