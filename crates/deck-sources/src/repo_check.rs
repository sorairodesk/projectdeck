//! 企画に足す前に、リポジトリを1回だけ問い合わせて確かめる（#419）。読むだけで、何も書かない。
//!
//! 名義・権限・リポジトリの様子を1つの GraphQL で読む。同じ1回の答えなので、「だれとして読んだか」と
//! 「何ができるか」が食い違わない。足してよいかの判断は deck-service が行う。

use deck_api::RepoRef;
use serde::Deserialize;

use crate::github::{self, GraphQl, gh_output_json};
use crate::{CommandRunner, GhAccounts, SourceError};

/// 足したあと、Todo にすると自動で始まる Issue（`refactor` のラベル）を読む数。多ければ、残りは見ない。
const REFACTOR_ISSUES: usize = 100;

/// `with_base` なら、起点の枝（`$base`）があるかも聞く。
fn query(with_base: bool) -> String {
    let (variable, field) = match with_base {
        true => (
            ", $base: String!",
            "base: ref(qualifiedName: $base) { name } ",
        ),
        false => ("", ""),
    };
    format!(
        "query=query($owner: String!, $name: String!{variable}) {{ viewer {{ login }} \
repository(owner: $owner, name: $name) {{ {field}name owner {{ login }} \
isPrivate isArchived isEmpty hasIssuesEnabled viewerPermission diskUsage \
defaultBranchRef {{ name }} issues {{ totalCount }} pullRequests {{ totalCount }} \
refactors: issues(first: {REFACTOR_ISSUES}, states: OPEN, labels: [\"refactor\"]) {{ \
nodes {{ number labels(first: 100) {{ nodes {{ name }} }} }} }} }} }}"
    )
}

#[derive(Debug, Deserialize)]
struct Data {
    viewer: Login,
    repository: Option<Repository>,
}

#[derive(Debug, Deserialize)]
struct Login {
    login: String,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Repository {
    name: String,
    owner: Login,
    is_private: bool,
    is_archived: bool,
    is_empty: bool,
    has_issues_enabled: bool,
    /// 読めるだけの相手には、ないことがある。
    viewer_permission: Option<String>,
    /// KiB。まだ数えていなければ `null`。
    disk_usage: Option<u64>,
    /// 空のリポジトリでは `null`。
    default_branch_ref: Option<Name>,
    /// 聞いた起点の枝。なければ `null`、聞いていなければ欄がない。
    #[serde(default)]
    base: Option<Name>,
    issues: Count,
    pull_requests: Count,
    refactors: Nodes<Refactor>,
}

#[derive(Debug, Deserialize)]
struct Name {
    name: String,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Count {
    total_count: usize,
}

#[derive(Debug, Deserialize)]
struct Nodes<T> {
    /// 読めない要素は `null` で来る。
    nodes: Vec<Option<T>>,
}

#[derive(Debug, Deserialize)]
struct Refactor {
    number: u32,
    labels: Nodes<Name>,
}

/// 失敗の種類だけを読む。
#[derive(Debug, Deserialize)]
struct Errors {
    data: Data,
    errors: Vec<ErrorKind>,
}

#[derive(Debug, Deserialize)]
struct ErrorKind {
    #[serde(default, rename = "type")]
    kind: String,
}

/// 確かめて分かったこと。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RepoFacts {
    /// 読んだ `gh` の名義。
    pub login: String,
    /// GitHub が返した今の名前。大文字と小文字も GitHub のとおりで、名前が変わっていれば新しい名前。
    pub repo: RepoRef,
    pub private: bool,
    pub archived: bool,
    pub empty: bool,
    pub issues_enabled: bool,
    pub can_push: bool,
    pub size_kib: Option<u64>,
    pub default_branch: Option<String>,
    /// 聞いた起点の枝があるか。聞いていなければ `false`。
    pub has_base: bool,
    /// 閉じたものも含めた Issue の数（PR は含まない）。
    pub issues: usize,
    /// 閉じたものも含めた PR の数。
    pub pull_requests: usize,
    /// `refactor` と `lane:` のラベルが両方付いた、開いた Issue。取り込んだあと、Todo にすると自動で始まる。
    pub starts_by_itself: Vec<u32>,
}

impl RepoFacts {
    /// 作業の取得が読める Issue・PR の数の上限。届くと取得が必ず失敗する。
    pub const LIST_LIMIT: usize = github::LIST_LIMIT;
}

/// 問い合わせの答え。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RepoLookup {
    Found(Box<RepoFacts>),
    /// `login` の名義では見つからない（ないか、読む権限がない。GitHub は2つを区別しない）。
    Missing {
        login: String,
    },
}

/// `repo` を、その owner を読む `gh` のアカウントで確かめる。`base` は、あるかを一緒に聞く枝。
///
/// 移っていて、新しい owner を読むアカウントが違うときは、そのアカウントで1回だけ読み直す。足したあとに
/// 使う名義と権限を返すため。
pub fn look_up_repo(
    runner: &(impl CommandRunner + ?Sized),
    accounts: &GhAccounts,
    repo: &RepoRef,
    base: Option<&str>,
) -> Result<RepoLookup, SourceError> {
    let found = read(runner, accounts, repo, base)?;
    match &found {
        RepoLookup::Found(facts)
            if accounts.config_dir(&facts.repo.owner) != accounts.config_dir(&repo.owner) =>
        {
            read(runner, accounts, &facts.repo, base)
        }
        _ => Ok(found),
    }
}

fn read(
    runner: &(impl CommandRunner + ?Sized),
    accounts: &GhAccounts,
    repo: &RepoRef,
    base: Option<&str>,
) -> Result<RepoLookup, SourceError> {
    let query = query(base.is_some());
    let owner = format!("owner={}", repo.owner);
    let name = format!("name={}", repo.name);
    let base = base.map(|base| format!("base=refs/heads/{base}"));
    let mut args = vec!["api", "graphql", "-f", &query, "-f", &owner, "-f", &name];
    if let Some(base) = &base {
        args.extend(["-f", base]);
    }
    let output = accounts.runner(runner, &repo.owner).run("gh", &args)?;
    // 見つからないとき、`gh` は応答を出したうえで失敗の終了コードで終わる。
    if output.code != Some(0)
        && let Ok(answer) = serde_json::from_str::<Errors>(&output.stdout)
        && answer.data.repository.is_none()
        && answer.errors.iter().all(|error| error.kind == "NOT_FOUND")
    {
        return Ok(RepoLookup::Missing {
            login: answer.data.viewer.login,
        });
    }
    let answer: GraphQl<Data> = gh_output_json(output, &args)?;
    let login = answer.data.viewer.login;
    Ok(match answer.data.repository {
        Some(found) => RepoLookup::Found(Box::new(facts(login, found))),
        None => RepoLookup::Missing { login },
    })
}

fn facts(login: String, found: Repository) -> RepoFacts {
    RepoFacts {
        login,
        repo: RepoRef {
            owner: found.owner.login,
            name: found.name,
        },
        private: found.is_private,
        archived: found.is_archived,
        empty: found.is_empty,
        issues_enabled: found.has_issues_enabled,
        can_push: matches!(
            found.viewer_permission.as_deref(),
            Some("ADMIN" | "MAINTAIN" | "WRITE")
        ),
        size_kib: found.disk_usage,
        default_branch: found.default_branch_ref.map(|branch| branch.name),
        has_base: found.base.is_some(),
        issues: found.issues.total_count,
        pull_requests: found.pull_requests.total_count,
        starts_by_itself: found
            .refactors
            .nodes
            .into_iter()
            .flatten()
            .filter(|issue| {
                let labels = || issue.labels.nodes.iter().flatten().map(|l| l.name.as_str());
                // 取り込みと同じく、大文字と小文字も同じラベルだけを数える（絞り込みに任せない）。
                labels().any(|name| name == "refactor")
                    && labels().any(|name| name.starts_with("lane:"))
            })
            .map(|issue| issue.number)
            .collect(),
    }
}

#[cfg(test)]
mod tests {
    use serde_json::{Value, json};

    use super::*;
    use crate::CommandOutput;
    use crate::testing::FakeRunner;

    fn repo(owner: &str, name: &str) -> RepoRef {
        RepoRef {
            owner: owner.into(),
            name: name.into(),
        }
    }

    fn line(owner: &str, name: &str) -> String {
        format!(
            "gh api graphql -f {} -f owner={owner} -f name={name}",
            query(false)
        )
    }

    fn answer(login: &str, owner: &str, change: impl FnOnce(&mut Value)) -> String {
        let mut repository = json!({
            "name": "App", "owner": {"login": owner},
            "isPrivate": true, "isArchived": false, "isEmpty": false, "hasIssuesEnabled": true,
            "viewerPermission": "WRITE", "diskUsage": 2048,
            "defaultBranchRef": {"name": "main"},
            "issues": {"totalCount": 12}, "pullRequests": {"totalCount": 3},
            "refactors": {"nodes": [
                {"number": 4, "labels": {"nodes": [{"name": "refactor"}, {"name": "lane:web"}]}},
                {"number": 5, "labels": {"nodes": [{"name": "refactor"}, null]}},
                {"number": 6, "labels": {"nodes": [{"name": "Refactor"}, {"name": "lane:web"}]}},
                null,
            ]},
        });
        change(&mut repository);
        json!({"data": {"viewer": {"login": login}, "repository": repository}}).to_string()
    }

    fn found(lookup: Result<RepoLookup, SourceError>) -> RepoFacts {
        match lookup {
            Ok(RepoLookup::Found(facts)) => *facts,
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn one_call_reads_the_login_and_the_repository() {
        let runner = FakeRunner::default().ok(&line("me", "app"), &answer("deck", "Me", |_| ()));
        let facts = found(look_up_repo(
            &runner,
            &GhAccounts::default(),
            &repo("me", "app"),
            None,
        ));
        assert_eq!(
            facts,
            RepoFacts {
                login: "deck".into(),
                // 書き方は GitHub のとおり。
                repo: repo("Me", "App"),
                private: true,
                archived: false,
                empty: false,
                issues_enabled: true,
                can_push: true,
                size_kib: Some(2048),
                default_branch: Some("main".into()),
                has_base: false,
                issues: 12,
                pull_requests: 3,
                starts_by_itself: vec![4],
            }
        );
        assert_eq!(runner.calls.lock().unwrap().len(), 1);
    }

    #[test]
    fn the_same_call_tells_whether_a_branch_is_there() {
        let line = format!(
            "gh api graphql -f {} -f owner=me -f name=app -f base=refs/heads/release/1",
            query(true)
        );
        for (branch, there) in [(json!({"name": "release/1"}), true), (Value::Null, false)] {
            let text = answer("deck", "me", |repository| repository["base"] = branch);
            let runner = FakeRunner::default().ok(&line, &text);
            let accounts = GhAccounts::default();
            let lookup = look_up_repo(&runner, &accounts, &repo("me", "app"), Some("release/1"));
            assert_eq!(found(lookup).has_base, there);
        }
    }

    #[test]
    fn an_empty_repository_without_write_access_is_still_readable() {
        for permission in [json!("READ"), json!("TRIAGE"), Value::Null] {
            let text = answer("deck", "me", |repository| {
                repository["viewerPermission"] = permission;
                repository["isEmpty"] = json!(true);
                repository["defaultBranchRef"] = Value::Null;
                repository["diskUsage"] = Value::Null;
            });
            let runner = FakeRunner::default().ok(&line("me", "app"), &text);
            let accounts = GhAccounts::default();
            let facts = found(look_up_repo(&runner, &accounts, &repo("me", "app"), None));
            assert!(facts.empty && !facts.can_push);
            assert_eq!((facts.default_branch, facts.size_kib), (None, None));
        }
    }

    #[test]
    fn every_permission_that_can_push_counts() {
        for permission in ["ADMIN", "MAINTAIN", "WRITE"] {
            let text = answer("deck", "me", |r| r["viewerPermission"] = json!(permission));
            let runner = FakeRunner::default().ok(&line("me", "app"), &text);
            let accounts = GhAccounts::default();
            assert!(found(look_up_repo(&runner, &accounts, &repo("me", "app"), None)).can_push);
        }
    }

    #[test]
    fn a_missing_repository_is_told_apart_from_a_failure() {
        let look = |kinds: &[&str], stderr: &str| {
            let errors: Vec<_> = kinds.iter().map(|kind| json!({"type": kind})).collect();
            let body = json!({
                "data": {"viewer": {"login": "deck"}, "repository": null}, "errors": errors,
            });
            let output = CommandOutput {
                code: Some(1),
                stdout: body.to_string(),
                stderr: stderr.into(),
            };
            let runner = FakeRunner::default().respond(&line("me", "app"), Ok(output));
            look_up_repo(&runner, &GhAccounts::default(), &repo("me", "app"), None)
        };
        assert_eq!(
            look(&["NOT_FOUND"], "gh: Could not resolve to a Repository"),
            Ok(RepoLookup::Missing {
                login: "deck".into()
            })
        );
        // 組織の決まりなどで断られたときは、ないことにせず、`gh` の文を出す。
        assert_eq!(
            look(&["FORBIDDEN"], "gh: Resource protected by SAML"),
            Err(SourceError::Failed(
                "gh api graphql: gh: Resource protected by SAML".into()
            ))
        );
        let logged_out = CommandOutput {
            code: Some(4),
            stdout: String::new(),
            stderr: "To get started, run: gh auth login".into(),
        };
        let runner = FakeRunner::default().respond(&line("me", "app"), Ok(logged_out));
        let lookup = look_up_repo(&runner, &GhAccounts::default(), &repo("me", "app"), None);
        assert!(matches!(lookup, Err(SourceError::Unauthorized(_))));
    }

    #[test]
    fn a_moved_repository_is_read_again_with_the_account_of_its_new_owner() {
        let accounts = GhAccounts::new([("new".to_string(), "/new-gh".into())]);
        let runner = FakeRunner::default()
            .ok(&line("old", "app"), &answer("deck", "New", |_| ()))
            .respond_in(
                &line("New", "App"),
                Some("/new-gh"),
                Ok(CommandOutput {
                    code: Some(0),
                    stdout: answer("new-deck", "New", |_| ()),
                    stderr: String::new(),
                }),
            );
        let facts = found(look_up_repo(&runner, &accounts, &repo("old", "app"), None));
        assert_eq!(facts.login, "new-deck");
        assert_eq!(facts.repo, repo("New", "App"));
        assert_eq!(
            *runner.dirs.lock().unwrap(),
            [None, Some("/new-gh".to_string())]
        );
    }
}
