//! 件数の多いリポジトリの取得。一覧をページごとに返す偽の GitHub で確かめる。

use std::collections::BTreeMap;

use deck_api::CiNoteKind;

use super::*;

/// 偽の GitHub。`gh` の引数を読んで、更新の新しい順に、頼まれた件数ずつ返す。続きの位置は、返した最後の件の更新時刻と番号。
#[derive(Default)]
struct GitHub {
    issues: Mutex<BTreeMap<u32, serde_json::Value>>,
    prs: Mutex<BTreeMap<u32, serde_json::Value>>,
    /// board の項目の数（番号 1 から、Status は Todo）。
    board: u32,
    /// Deck の名義を返すか。返せば、Idea の Issue のコメントも読む。どの Issue にも保留のコメントがある。
    viewer: bool,
    /// 呼ばれた操作（`issues`・`prs`・`board`・`ci`・`rate`）と、続きのページか。
    calls: Mutex<Vec<(&'static str, bool)>>,
    /// 失敗にする操作と、その前に成功させる回数。
    fail: Mutex<Option<(&'static str, usize)>>,
}

/// 2026-12-01 の `minute` 分後。
fn time(minute: u32) -> String {
    Timestamp::from_unix_secs(1_796_083_200 + i64::from(minute) * 60)
        .unwrap()
        .to_string()
}

fn at(mut value: serde_json::Value, minute: u32) -> serde_json::Value {
    value["updatedAt"] = serde_json::json!(time(minute));
    value
}

impl GitHub {
    /// 番号が大きいほど新しく更新された、`count` 件ずつの Issue と PR。Issue は 100 件に1つだけ開いていて、PR #n は
    /// Issue #n を閉じる。
    fn with(count: u32) -> Self {
        let state = |n: u32| {
            if n.is_multiple_of(100) {
                "OPEN"
            } else {
                "CLOSED"
            }
        };
        Self {
            issues: Mutex::new(
                (1..=count)
                    .map(|n| (n, at(issue(n, state(n), &[]), n)))
                    .collect(),
            ),
            prs: Mutex::new(
                (1..=count)
                    .map(|n| (n, at(pr(n, "MERGED", false, "", &[n]), n)))
                    .collect(),
            ),
            board: count,
            ..Self::default()
        }
    }

    fn put_issue(&self, number: u32, state: &str, minute: u32) {
        let value = at(issue(number, state, &[]), minute);
        self.issues.lock().unwrap().insert(number, value);
    }

    /// 前に呼んだあとの、操作ごとの回数。
    fn counts(&self) -> BTreeMap<&'static str, usize> {
        let mut counts = BTreeMap::new();
        for (kind, _) in std::mem::take(&mut *self.calls.lock().unwrap()) {
            *counts.entry(kind).or_default() += 1;
        }
        counts
    }

    fn page_of(
        items: &BTreeMap<u32, serde_json::Value>,
        after: Option<&str>,
        first: usize,
    ) -> String {
        let key = |value: &serde_json::Value| {
            let number = value["number"].as_u64().unwrap();
            format!("{}|{number:08}", value["updatedAt"].as_str().unwrap())
        };
        let mut rest: Vec<_> = items
            .values()
            .filter(|value| after.is_none_or(|after| key(value).as_str() < after))
            .collect();
        rest.sort_by_key(|value| std::cmp::Reverse(key(value)));
        let more = rest.len() > first;
        rest.truncate(first);
        let next = rest.last().filter(|_| more).map(|value| key(value));
        page(rest.into_iter().cloned().collect(), next.as_deref())
    }

    fn board_page(&self, after: Option<&str>) -> String {
        let start: u32 = after.map_or(0, |after| after.parse().unwrap());
        let end = (start + 100).min(self.board);
        let nodes: Vec<_> = (start + 1..=end)
            .map(|n| {
                serde_json::json!({
                    "content": {"url": format!("https://github.com/o/r/issues/{n}")},
                    "fieldValueByName": {"name": "Todo"},
                })
            })
            .collect();
        serde_json::json!({"data": {"repositoryOwner": {"projectV2": {"items": {"nodes": nodes,
            "pageInfo": {"hasNextPage": end < self.board, "endCursor": end.to_string()}}}}}})
        .to_string()
    }
}

impl CommandRunner for GitHub {
    fn run(&self, _: &str, args: &[&str]) -> Result<CommandOutput, SourceError> {
        let after = args.iter().find_map(|arg| arg.strip_prefix("endCursor="));
        let first = args.iter().find_map(|arg| arg.strip_prefix("first="));
        let first = first.map_or(100, |first| first.parse().unwrap());
        let kind = match args {
            args if args.contains(&ISSUES_QUERY) => "issues",
            args if args.contains(&PRS_QUERY) => "prs",
            args if args.contains(&BOARD_QUERY) => "board",
            args if args.contains(&RATE_QUERY) => "rate",
            ["pr", "list", ..] => "ci",
            args if args.iter().any(|arg| arg.contains("comments(last")) => "comments",
            other => panic!("{other:?}"),
        };
        self.calls.lock().unwrap().push((kind, after.is_some()));
        if let Some((failing, left)) = &mut *self.fail.lock().unwrap()
            && *failing == kind
        {
            if *left == 0 {
                return failing_with("HTTP 502");
            }
            *left -= 1;
        }
        Ok(ok_output(&match kind {
            "issues" => Self::page_of(&self.issues.lock().unwrap(), after, first),
            "prs" => Self::page_of(&self.prs.lock().unwrap(), after, first),
            "board" => self.board_page(after),
            "rate" if self.viewer => viewer_rate(),
            "rate" => rate(5000),
            "comments" => holds(args),
            _ => {
                let prs = self.prs.lock().unwrap();
                let open = prs.values().filter(|pr| pr["state"] == "OPEN");
                let number = |pr: &serde_json::Value| pr["number"].as_u64().unwrap() as u32;
                json(
                    open.take(CI_LIMIT)
                        .map(|pr| checks(number(pr), &["SUCCESS"]))
                        .collect(),
                )
            }
        }))
    }
}

/// 聞かれたどの Issue にも、保留のコメントが1つある応答。
fn holds(args: &[&str]) -> String {
    let query = args.iter().find(|arg| arg.contains("comments(last"));
    let numbers = query.unwrap().split("issue(number: ").skip(1);
    let issues: serde_json::Map<_, _> = numbers
        .map(|rest| {
            let number = rest.split(')').next().unwrap();
            let hold = serde_json::json!({"comments": {"nodes": [{
                "author": {"login": "deck"}, "createdAt": "2026-12-03T00:00:00Z", "url": "u",
                "body": "<!-- deck-idea-hold: until=2027-01-15T00:00:00Z -->\n同期のあとで"}]}});
            (format!("i{number}"), hold)
        })
        .collect();
    serde_json::json!({"data": {"repository": issues}}).to_string()
}

fn failing_with(stderr: &str) -> Result<CommandOutput, SourceError> {
    failing(1, stderr)
}

fn source_of(github: GitHub) -> GitHubSource<GitHub> {
    GitHubSource::with_runner(vec![config()], github)
}

fn find(fetched: &Fetched<WorkSummary>, number: u32) -> &WorkSummary {
    let mut works = fetched.items.iter();
    works.find(|work| work.work.issue.0 == number).unwrap()
}

/// 1000 件を超えても全部を読み、次からは変わった分だけを読む。
#[test]
fn a_repo_of_any_size_is_read_in_full_and_then_only_its_changes() {
    for count in [1500, 10_000] {
        let source = source_of(GitHub::with(count));
        let github = &source.runner;
        let pages = count as usize / 100;
        let first = source.fetch_works().unwrap();
        assert_eq!((first.items.len(), &first.problem), (count as usize, &None));
        assert_eq!(find(&first, 1).column, Column::Done);
        assert_eq!(find(&first, 1).pr.as_ref().unwrap().number, 1);
        assert_eq!(find(&first, 100).column, Column::Todo);
        assert_eq!(
            github.counts(),
            BTreeMap::from([
                ("board", pages),
                ("issues", pages),
                ("prs", pages),
                ("rate", 1)
            ])
        );

        // いちばん古い開いた Issue が閉じ、新しい Issue と、その PR が開いた。
        github.put_issue(100, "CLOSED", count + 60);
        github.put_issue(count + 1, "OPEN", count + 61);
        let opened = at(
            pr(count + 2, "OPEN", false, "Refs #1", &[count + 1]),
            count + 62,
        );
        github.prs.lock().unwrap().insert(count + 2, opened);
        let second = source.fetch_works().unwrap();
        assert_eq!(
            (second.items.len(), &second.problem),
            (count as usize + 1, &None)
        );
        assert_eq!(find(&second, 100).column, Column::Done);
        let new = find(&second, count + 1).pr.as_ref().unwrap();
        assert_eq!((new.number, new.ci), (count + 2, Some(CiState::Passed)));
        // 大きい board は、1回ごとには読み直さない。
        assert_eq!(
            github.counts(),
            BTreeMap::from([("ci", 1), ("issues", 1), ("prs", 1), ("rate", 1)])
        );
    }
}

/// 初めての取得が途中で失敗しても、読めた Issue は返し、次は続きから読む。
#[test]
fn a_first_read_that_stops_halfway_returns_what_it_has_and_goes_on_from_there() {
    let source = source_of(GitHub::with(1500));
    let github = &source.runner;
    *github.fail.lock().unwrap() = Some(("issues", 5));
    let first = source.fetch_works().unwrap();
    assert_eq!(first.items.len(), 500);
    let problem = first.problem.unwrap().message().to_owned();
    assert!(
        problem.contains("o/r: Issue を一部しか読めていない"),
        "{problem}"
    );
    assert!(problem.contains("HTTP 502"), "{problem}");
    github.counts();

    *github.fail.lock().unwrap() = None;
    github.put_issue(1200, "OPEN", 1600);
    let second = source.fetch_works().unwrap();
    assert_eq!((second.items.len(), &second.problem), (1500, &None));
    // 先に読んだ分の変化も入る。読むのは、新しい順の1ページと、残りの10ページ。
    assert_eq!(find(&second, 1200).column, Column::Todo);
    assert_eq!(github.counts()["issues"], 11);
}

/// PR を最後まで読めるまでは、どの Issue の PR かが決まらないので、作業を返さない（前回の値が残る）。
#[test]
fn works_wait_until_every_pr_was_read_once() {
    let source = source_of(GitHub::with(1500));
    let github = &source.runner;
    *github.fail.lock().unwrap() = Some(("prs", 3));
    let error = source.fetch_works().unwrap_err();
    assert!(
        error.message().contains("o/r: PR を一部しか読めていない"),
        "{error}"
    );
    github.counts();
    *github.fail.lock().unwrap() = None;
    let fetched = source.fetch_works().unwrap();
    assert_eq!((fetched.items.len(), fetched.problem), (1500, None));
    assert_eq!(github.counts()["prs"], 13);
}

/// 1度読めたあとは、PR・CI・board のどれか1つが読めなくても、残りの変化を伝える。
#[test]
fn one_failing_list_does_not_hold_back_the_others() {
    for kind in ["prs", "ci", "board"] {
        let source = source_of(GitHub::with(300));
        let github = &source.runner;
        let opened = at(pr(301, "OPEN", false, "", &[200]), 301);
        github.prs.lock().unwrap().insert(301, opened);
        source.fetch_works().unwrap();
        github.put_issue(100, "CLOSED", 400);
        *github.fail.lock().unwrap() = Some((kind, 0));
        let fetched = source.fetch_works().unwrap();
        let problem = fetched.problem.as_ref().unwrap().message();
        assert!(problem.contains("HTTP 502"), "{problem}");
        assert_eq!(find(&fetched, 100).column, Column::Done, "{kind}");
        assert_eq!(find(&fetched, 300).column, Column::Todo, "{kind}");
        // 開いている PR の今の head を読めない作業（#200）は返さないので、前回の値が残る。
        let returned = fetched.items.iter().find(|work| work.work.issue.0 == 200);
        assert_eq!(returned.is_some(), kind != "prs", "{kind}");
        // CI だけ読めなければ、前の結果を残さず、読めなかったとわけを付けて返す。
        if kind == "ci" {
            let pr = returned.unwrap().pr.as_ref().unwrap();
            let note = pr.ci_note.as_ref().unwrap();
            assert_eq!((pr.ci, note.kind), (None, CiNoteKind::Unreadable));
            assert!(note.reason.as_ref().unwrap().contains("HTTP 502"));
        }
    }
}

/// 変化を読めなかった回は、覚えている古い Issue を返さない。受け取る側が、見送りのラベルや保留を先に書いて
/// いることがあり、古い値で戻してしまうため。
#[test]
fn issues_known_from_before_are_not_returned_when_their_changes_cannot_be_read() {
    let source = source_of(GitHub::with(300));
    let github = &source.runner;
    source.fetch_works().unwrap();
    *github.fail.lock().unwrap() = Some(("issues", 0));
    let error = source.fetch_works().unwrap_err();
    assert!(error.message().contains("HTTP 502"), "{error}");
    // 途中まで読めたら、読めた分だけを返す。
    for number in 1..=250 {
        github.put_issue(number, "OPEN", 400 + number);
    }
    *github.fail.lock().unwrap() = Some(("issues", 1));
    let fetched = source.fetch_works().unwrap();
    let mut numbers: Vec<_> = fetched.items.iter().map(|w| w.work.issue.0).collect();
    numbers.sort_unstable();
    assert_eq!(numbers, (151..=250).collect::<Vec<_>>());
    assert!(fetched.problem.is_some());
}

/// 一部しか読めなかった回に返さなかった Idea の保留も、覚えておく。
#[test]
fn a_hold_is_kept_through_a_round_that_did_not_return_its_issue() {
    let github = GitHub {
        board: 0,
        viewer: true,
        ..GitHub::with(300)
    };
    let source = source_of(github);
    let github = &source.runner;
    let first = source.fetch_works().unwrap();
    let hold = find(&first, 300).triage.clone();
    assert!(hold.is_some());
    for number in 1..=150 {
        github.put_issue(number, "CLOSED", 400 + number);
    }
    *github.fail.lock().unwrap() = Some(("issues", 1));
    let partial = source.fetch_works().unwrap();
    assert!(partial.items.iter().all(|work| work.work.issue.0 <= 150));
    *github.fail.lock().unwrap() = Some(("comments", 0));
    assert_eq!(find(&source.fetch_works().unwrap(), 300).triage, hold);
}

/// 開いている PR が、CI を1回で読む上限に届いても、読めた分は返す。
#[test]
fn open_prs_beyond_the_ci_limit_only_leave_out_their_own_works() {
    let github = GitHub::with(1100);
    for (number, pr) in github.prs.lock().unwrap().iter_mut() {
        *pr = at(self::pr(*number, "OPEN", false, "", &[*number]), *number);
    }
    let fetched = source_of(github).fetch_works().unwrap();
    assert_eq!(fetched.items.len(), 1100);
    let passed = |w: &&WorkSummary| w.pr.as_ref().unwrap().ci == Some(CiState::Passed);
    assert_eq!(fetched.items.iter().filter(passed).count(), 1000);
    // 上限で切れた PR は、緑にせず、読めなかったと出す。
    assert!(fetched.items.iter().filter(|w| !passed(w)).all(|w| {
        let pr = w.pr.as_ref().unwrap();
        pr.ci.is_none() && pr.ci_note.as_ref().map(|n| n.kind) == Some(CiNoteKind::Unreadable)
    }));
    assert!(
        fetched
            .problem
            .unwrap()
            .message()
            .contains("上限の 1000 件")
    );
}
