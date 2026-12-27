use deck_api::ProjectId;
use serde_json::json;

use super::*;
use crate::testing::FakeRunner;
use crate::{CommandOutput, ProjectConfig};

fn board() -> GitHubBoard {
    GitHubBoard {
        owner: "me".into(),
        number: 3,
    }
}

fn repo() -> RepoRef {
    RepoRef {
        owner: "me".into(),
        name: "app".into(),
    }
}

fn item(number: u32) -> GitHubItem {
    GitHubItem::new(repo(), IssueNumber(number))
}

fn at(text: &str) -> Timestamp {
    Timestamp::parse_rfc3339(text).unwrap()
}

fn boards(runner: FakeRunner) -> GitHubBoards<FakeRunner> {
    let projects = vec![ProjectConfig {
        id: ProjectId("p".into()),
        name: "p".into(),
        column: Column::InProgress,
        priority: None,
        tags: vec![],
        repos: vec![repo()],
        board: Some(board()),
    }];
    GitHubBoards::with_runner(projects, runner)
}

#[test]
fn items_carry_status_and_its_time() {
    let line = format!("gh api graphql -f {ITEMS_QUERY} -f owner=me -F number=3");
    let page = |nodes: serde_json::Value, next: Option<&str>| {
        json!({"data": {"repositoryOwner": {"projectV2": {"items": {"nodes": nodes,
            "pageInfo": {"hasNextPage": next.is_some(), "endCursor": next}}}}}})
        .to_string()
    };
    let status = |name: &str| json!({"name": name, "updatedAt": "2026-12-02T00:00:00Z"});
    let node = |id: &str, field: serde_json::Value, content: serde_json::Value| {
        json!({"id": id, "updatedAt": "2026-12-01T00:00:00Z",
               "fieldValueByName": field, "content": content})
    };
    let issue = |n: u32| json!({"url": format!("https://github.com/Me/App/issues/{n}")});
    let first = page(
        json!([
            node("a", status("In progress"), issue(1)),
            node("draft", status("Todo"), json!({})),
        ]),
        Some("c1"),
    );
    let second = page(
        json!([
            node("b", status("Backlog"), issue(2)),
            node(
                "c",
                json!(null),
                json!({"url": "https://github.com/me/app/pull/3"})
            ),
        ]),
        None,
    );
    let runner = FakeRunner::default()
        .ok(&line, &first)
        .ok(&format!("{line} -f endCursor=c1"), &second);
    let items = boards(runner).fetch_items(&board()).unwrap();
    let got: Vec<_> = items
        .iter()
        .map(|i| (i.item.clone(), i.status, i.updated_at))
        .collect();
    assert_eq!(
        got,
        [
            (
                item(1),
                Some(Column::InProgress),
                at("2026-12-02T00:00:00Z")
            ),
            (item(2), None, at("2026-12-02T00:00:00Z")),
            (item(3), None, at("2026-12-01T00:00:00Z")),
        ]
    );
}

fn lookup_line(number: u32) -> String {
    format!(
        "gh api graphql -f {LOOKUP_QUERY} -f owner=me -F number=3 -f repoOwner=me -f repo=app \
         -F item={number}"
    )
}

fn lookup(options: &[&str]) -> String {
    let options: Vec<_> = options
        .iter()
        .map(|name| json!({"id": format!("o-{name}"), "name": name}))
        .collect();
    json!({"data": {
        "repositoryOwner": {"projectV2": {"id": "P", "field": {"id": "F", "options": options}}},
        "repository": {"issueOrPullRequest": {"id": "C"}},
    }})
    .to_string()
}

#[test]
fn writes_the_option_that_reads_as_the_column() {
    let add = format!("gh api graphql -f {ADD_QUERY} -f project=P -f content=C");
    let set =
        format!("gh api graphql -f {SET_QUERY} -f project=P -f item=I -f field=F -f option=o-WIP");
    let runner = FakeRunner::default()
        // 企画によっては Project に In progress がなく、WIP と Review を持つ。
        .ok(&lookup_line(1), &lookup(&["Todo", "WIP", "Review", "Done"]))
        .ok(
            &add,
            r#"{"data": {"addProjectV2ItemById": {"item": {"id": "I"}}}}"#,
        )
        .ok(
            &set,
            r#"{"data": {"updateProjectV2ItemFieldValue": {"projectV2Item": {
                "updatedAt": "2026-12-01T00:00:00Z",
                "fieldValueByName": {"name": "WIP", "updatedAt": "2026-12-02T00:00:00Z"}}}}}"#,
        );
    let boards = boards(runner);
    let written = boards
        .set_column(&board(), &item(1), Column::InProgress)
        .unwrap();
    assert_eq!(
        written,
        ProjectItem {
            item: item(1),
            project_item_id: "I".into(),
            status: Some(Column::InProgress),
            updated_at: at("2026-12-02T00:00:00Z"),
        }
    );
    assert_eq!(boards.runner.calls.lock().unwrap().len(), 3);
}

#[test]
fn missing_option_writes_nothing() {
    let boards = boards(FakeRunner::default().ok(&lookup_line(1), &lookup(&["Todo", "Done"])));
    let error = boards
        .set_column(&board(), &item(1), Column::Preview)
        .unwrap_err();
    assert!(error.to_string().contains("Preview"), "{error}");
    assert_eq!(boards.runner.calls.lock().unwrap().len(), 1);
}

#[test]
fn polls_with_etags() {
    let issues = "repos/me/app/issues?state=all&sort=updated&direction=desc&per_page=1";
    let checks = "repos/me/app/commits/abc/check-runs";
    let fresh = |etag: &str| {
        format!("HTTP/2.0 200 OK\nContent-Type: application/json\nEtag: W/\"{etag}\"\n\n[]")
    };
    let same = Ok(CommandOutput {
        code: Some(1),
        stdout: "HTTP/2.0 304 Not Modified\nEtag: W/\"x\"\n\n".into(),
        stderr: "gh: HTTP 304".into(),
    });
    let with = |etag: &str, path: &str| format!("gh api -i -H If-None-Match: W/\"{etag}\" {path}");
    let runner = FakeRunner::default()
        .ok(&format!("gh api -i {issues}"), &fresh("1"))
        .respond(&with("1", issues), same.clone())
        .ok(&format!("gh api -i {checks}"), &fresh("c1"))
        .ok(&with("c1", checks), &fresh("c2"))
        .respond(&with("c2", checks), same);
    let boards = boards(runner);
    let heads = [(repo(), "abc".to_owned())];

    // 最初は比べる相手がない。
    assert!(!boards.poll_changes(&[]).unwrap());
    // Issue は 304。あとから加わった head は、変わったかもしれないとみなす。
    assert!(boards.poll_changes(&heads).unwrap());
    // CI の ETag が変わった。
    assert!(boards.poll_changes(&heads).unwrap());
    assert!(!boards.poll_changes(&heads).unwrap());
}

#[test]
fn poll_failure_is_reported() {
    let line = "gh api -i repos/me/app/issues?state=all&sort=updated&direction=desc&per_page=1";
    let runner = FakeRunner::default().respond(
        line,
        Ok(CommandOutput {
            code: Some(1),
            stdout: "HTTP/2.0 502 Bad Gateway\n\n".into(),
            stderr: "gh: HTTP 502".into(),
        }),
    );
    assert!(boards(runner).poll_changes(&[]).is_err());
}

/// 1つの URL を調べられなくても、ほかの URL の変化は見つける。失敗した URL は ETag を変えず、
/// 次の回に調べ直す。
#[test]
fn a_failing_url_does_not_hide_the_changes_of_the_others() {
    let issues = "repos/me/app/issues?state=all&sort=updated&direction=desc&per_page=1";
    // 並べ替えると、check-runs が issues より前になる。
    let checks = "repos/me/app/commits/abc/check-runs";
    let fresh = |etag: &str| {
        format!("HTTP/2.0 200 OK\nContent-Type: application/json\nEtag: W/\"{etag}\"\n\n[]")
    };
    let broken = Ok(CommandOutput {
        code: Some(1),
        stdout: "HTTP/2.0 502 Bad Gateway\n\n".into(),
        stderr: "gh: HTTP 502".into(),
    });
    let same = Ok(CommandOutput {
        code: Some(1),
        stdout: "HTTP/2.0 304 Not Modified\nEtag: W/\"x\"\n\n".into(),
        stderr: "gh: HTTP 304".into(),
    });
    let with = |etag: &str, path: &str| format!("gh api -i -H If-None-Match: W/\"{etag}\" {path}");
    let runner = FakeRunner::default()
        .ok(&format!("gh api -i {issues}"), &fresh("1"))
        .ok(&format!("gh api -i {checks}"), &fresh("c1"))
        .ok(&with("1", issues), &fresh("2"))
        .respond(&with("2", issues), same.clone())
        .respond(&with("c1", checks), broken.clone());
    let boards = boards(runner);
    let heads = [(repo(), "abc".to_owned())];
    assert!(!boards.poll_changes(&heads).unwrap());

    // 前の URL（check-runs）が失敗しても、後ろの URL（Issue）の変化を見つける。
    assert!(boards.poll_changes(&heads).unwrap());
    // 失敗した URL は前の ETag のまま調べ直す。変化がなく失敗だけなら失敗を返す。
    assert!(boards.poll_changes(&heads).is_err());
    let calls = boards.runner.calls.lock().unwrap().clone();
    assert_eq!(
        calls.iter().filter(|c| **c == with("c1", checks)).count(),
        2,
        "{calls:?}"
    );
}

/// 変化を見つけたあとの URL が失敗しても、見つけた変化は失わない（覚えた新しい ETag の変化が、
/// 次の全件の取得まで埋もれないため）。
#[test]
fn a_change_found_before_a_later_failure_is_not_lost() {
    let issues = "repos/me/app/issues?state=all&sort=updated&direction=desc&per_page=1";
    // 並べ替えると、`zz` の check-runs が issues より後になる。
    let checks = "repos/me/zz/commits/abc/check-runs";
    let fresh = |etag: &str| {
        format!("HTTP/2.0 200 OK\nContent-Type: application/json\nEtag: W/\"{etag}\"\n\n[]")
    };
    let broken = Ok(CommandOutput {
        code: Some(1),
        stdout: "HTTP/2.0 502 Bad Gateway\n\n".into(),
        stderr: "gh: HTTP 502".into(),
    });
    let with = |etag: &str, path: &str| format!("gh api -i -H If-None-Match: W/\"{etag}\" {path}");
    let runner = FakeRunner::default()
        .ok(&format!("gh api -i {issues}"), &fresh("1"))
        .ok(&format!("gh api -i {checks}"), &fresh("c1"))
        .ok(&with("1", issues), &fresh("2"))
        .respond(&with("c1", checks), broken);
    let boards = boards(runner);
    let zz = RepoRef {
        owner: "me".into(),
        name: "zz".into(),
    };
    let heads = [(zz, "abc".to_owned())];
    assert!(!boards.poll_changes(&heads).unwrap());
    assert!(boards.poll_changes(&heads).unwrap());
    let calls = boards.runner.calls.lock().unwrap().clone();
    assert_eq!(
        calls[2..],
        [with("1", issues), with("c1", checks)],
        "Issue を先に調べ、そのあと check-runs が失敗した"
    );
}

/// `deck` の Project と repo は `Example-Org` の持ち物で、`side` の repo は設定にない owner のもの。
fn accounts_boards(runner: FakeRunner) -> GitHubBoards<FakeRunner> {
    let deck_repo = RepoRef {
        owner: "Example-Org".into(),
        name: "deck".into(),
    };
    let side_repo = RepoRef {
        owner: "example-user".into(),
        name: "side".into(),
    };
    let project = |id: &str, repo: RepoRef, board: Option<GitHubBoard>| ProjectConfig {
        id: ProjectId(id.into()),
        name: id.into(),
        column: Column::InProgress,
        priority: None,
        tags: vec![],
        repos: vec![repo],
        board,
    };
    let deck_board = GitHubBoard {
        owner: "example-org".into(),
        number: 2,
    };
    let accounts = GhAccounts::new([("EXAMPLE-ORG".into(), "/deck-gh".into())]);
    GitHubBoards::with_runner(
        vec![
            project("deck", deck_repo, Some(deck_board)),
            project("side", side_repo, None),
        ],
        runner,
    )
    .with_accounts(accounts)
}

#[test]
fn every_call_uses_the_account_of_the_owner() {
    let deck_board = GitHubBoard {
        owner: "example-org".into(),
        number: 2,
    };
    // Project は example-org、Issue は example-user の repo。Project の読み書きは Project の持ち主で行う。
    let side_item = GitHubItem::new(
        RepoRef {
            owner: "example-user".into(),
            name: "side".into(),
        },
        IssueNumber(5),
    );
    let lookup_line = format!(
        "gh api graphql -f {LOOKUP_QUERY} -f owner=example-org -F number=2 \
         -f repoOwner=example-user -f repo=side -F item=5"
    );
    let add = format!("gh api graphql -f {ADD_QUERY} -f project=P -f content=C");
    let set =
        format!("gh api graphql -f {SET_QUERY} -f project=P -f item=I -f field=F -f option=o-Todo");
    let items = format!("gh api graphql -f {ITEMS_QUERY} -f owner=example-org -F number=2");
    let empty_items = json!({"data": {"repositoryOwner": {"projectV2": {"items": {"nodes": [],
            "pageInfo": {"hasNextPage": false, "endCursor": null}}}}}});
    let rate = format!("gh api graphql -f {}", crate::github::RATE_QUERY);
    let issues = |owner: &str, name: &str| {
        format!(
            "gh api -i repos/{owner}/{name}/issues?state=all&sort=updated&direction=desc&per_page=1"
        )
    };
    let fresh = "HTTP/2.0 200 OK\nEtag: W/\"1\"\n\n[]";
    let runner = FakeRunner::default()
        .ok(
            &rate,
            r#"{"data": {"rateLimit": {"remaining": 5000, "resetAt": "2026-12-01T10:00:00Z"}}}"#,
        )
        .ok(&lookup_line, &lookup(&["Todo"]))
        .ok(
            &add,
            r#"{"data": {"addProjectV2ItemById": {"item": {"id": "I"}}}}"#,
        )
        .ok(
            &set,
            r#"{"data": {"updateProjectV2ItemFieldValue": {"projectV2Item": {
                "updatedAt": "2026-12-01T00:00:00Z", "fieldValueByName": null}}}}"#,
        )
        .ok(&items, &empty_items.to_string())
        .ok(&issues("Example-Org", "deck"), fresh)
        .ok(&issues("example-user", "side"), fresh);
    let boards = accounts_boards(runner);
    boards.check_quota().unwrap();
    boards
        .set_column(&deck_board, &side_item, Column::Todo)
        .unwrap();
    boards.fetch_items(&deck_board).unwrap();
    boards.poll_changes(&[]).unwrap();

    let calls = boards.runner.calls.lock().unwrap().clone();
    let dirs = boards.runner.dirs.lock().unwrap().clone();
    let deck = Some("/deck-gh".to_string());
    let got: Vec<_> = calls.into_iter().zip(dirs).collect();
    assert_eq!(
        got,
        [
            // 利用枠は、企画が使うアカウントごとに1回ずつ調べる。
            (rate.clone(), None),
            (rate, deck.clone()),
            (lookup_line, deck.clone()),
            (add, deck.clone()),
            (set, deck.clone()),
            (items, deck.clone()),
            (issues("Example-Org", "deck"), deck),
            (issues("example-user", "side"), None),
        ]
    );
}

#[test]
fn without_accounts_the_quota_is_checked_once_with_the_default() {
    let rate = format!("gh api graphql -f {}", crate::github::RATE_QUERY);
    let boards = boards(FakeRunner::default().ok(
        &rate,
        r#"{"data": {"rateLimit": {"remaining": 5000, "resetAt": "2026-12-01T10:00:00Z"}}}"#,
    ));
    boards.check_quota().unwrap();
    assert_eq!(*boards.runner.calls.lock().unwrap(), [rate]);
    assert_eq!(*boards.runner.dirs.lock().unwrap(), [None]);
}

#[test]
fn japanese_board_options_are_written_for_each_column() {
    // sorairodesk の看板の選択肢の並び。
    let options: Vec<StatusOption> = [
        "候補",
        "採用・未着手",
        "作業中",
        "レビュー待ち",
        "完了",
        "見送り",
    ]
    .iter()
    .map(|name| StatusOption {
        id: format!("o-{name}"),
        name: (*name).into(),
    })
    .collect();
    let written = |column| option_for(&options, column).map(|option| option.name.as_str());
    // Idea には先に並ぶ「候補」を書き、「見送り」は書かない。
    assert_eq!(written(Column::Idea), Some("候補"));
    assert_eq!(written(Column::Todo), Some("採用・未着手"));
    assert_eq!(written(Column::InProgress), Some("作業中"));
    assert_eq!(written(Column::Preview), Some("レビュー待ち"));
    assert_eq!(written(Column::Done), Some("完了"));
}

#[test]
fn a_label_is_written_only_when_it_differs() {
    let read = "gh api repos/me/app/issues/1";
    let has = |names: &[&str]| {
        let labels: Vec<_> = names.iter().map(|n| json!({"name": n})).collect();
        json!({"labels": labels}).to_string()
    };
    // 付いていなければ付ける。
    let add = "gh api -X POST repos/me/app/issues/1/labels -f labels[]=採用";
    let runner = FakeRunner::default().ok(read, &has(&["bug"])).ok(add, "[]");
    let writer = boards(runner);
    writer.set_label(&item(1), "採用", true).unwrap();
    assert_eq!(writer.runner.calls.lock().unwrap().len(), 2);

    // 付いていれば何も書かない。
    let plain = boards(FakeRunner::default().ok(read, &has(&["採用"])));
    plain.set_label(&item(1), "採用", true).unwrap();
    assert_eq!(plain.runner.calls.lock().unwrap().len(), 1);

    // 外すときは、ラベル名を URL の形にして消す。
    let delete = "gh api -X DELETE repos/me/app/issues/1/labels/%E6%8E%A1%E7%94%A8";
    let runner = FakeRunner::default()
        .ok(read, &has(&["採用", "bug"]))
        .ok(delete, "[]");
    let writer = boards(runner);
    writer.set_label(&item(1), "採用", false).unwrap();
    assert_eq!(writer.runner.calls.lock().unwrap().len(), 2);

    // 付いていなければ消さない。
    let writer = boards(FakeRunner::default().ok(read, &has(&[])));
    writer.set_label(&item(1), "採用", false).unwrap();
    assert_eq!(writer.runner.calls.lock().unwrap().len(), 1);

    // PR には付けない。
    let pr = json!({"labels": [], "pull_request": {"url": "x"}}).to_string();
    let writer = boards(FakeRunner::default().ok(read, &pr));
    writer.set_label(&item(1), "採用", true).unwrap();
    assert_eq!(writer.runner.calls.lock().unwrap().len(), 1);
}
