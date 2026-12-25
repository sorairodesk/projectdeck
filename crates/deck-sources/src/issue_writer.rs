//! Idea から Issue を作る書き込みと、Idea の保留・見送りのコメントとラベルの書き込み（`gh`）。呼んで
//! よいのは deck-service だけで、利用者がボタンを押したときだけ呼ぶ。書き込む先は、設定の企画の
//! リポジトリと GitHub Projects に限る。
//!
//! 値は引数として渡し、シェルを通さない。利用者の本文は `-f`（そのままの文字列）で渡す。`-F` は
//! `@` で始まる値をファイル名として読むので使わない。

use deck_api::{
    Column, GitHubItem, IdeaIssue, IdeaTarget, IssueNumber, ProjectId, RepoRef, Timestamp,
};
use serde::Deserialize;

use crate::board::put_in_column;
use crate::command::SystemRunner;
use crate::github::{gh_json, gh_write_json};
use crate::{CommandRunner, GhAccounts, GitHubBoard, ProjectCatalog, SourceError};

#[derive(Debug, Deserialize)]
struct ApiIssue {
    number: u32,
    html_url: String,
    /// 本文がなければ `null`。
    body: Option<String>,
    /// PR も Issue の一覧に出る。
    pull_request: Option<serde::de::IgnoredAny>,
}

#[derive(Debug, Deserialize)]
struct ApiComment {
    html_url: String,
    created_at: String,
    /// 書いた応答では使わない。
    #[serde(default)]
    body: Option<String>,
}

#[derive(Debug, Deserialize)]
struct ApiLabel {
    name: String,
}

impl ApiComment {
    fn posted(self) -> Result<PostedComment, SourceError> {
        let at = Timestamp::parse_rfc3339(&self.created_at)
            .map_err(|error| SourceError::Failed(format!("コメントの時刻を読めない: {error}")))?;
        Ok(PostedComment {
            url: self.html_url,
            at,
        })
    }
}

/// bot の書き込み1つだけの目印（コメントの最後の行）の始まり。結果が分からないときに、届いたかを探すのに使う。
const WRITE_MARK_OPEN: &str = "<!-- deck-write:";

/// bot の書き込み1つだけの目印。`id` は英数字とハイフン。
pub fn write_mark(id: &str) -> String {
    format!("{WRITE_MARK_OPEN}{id} -->")
}

/// コメントの文から、最後の行の [`write_mark`] を除く。
pub(crate) fn without_write_mark(text: &str) -> &str {
    let text = text.trim_end();
    let last = text.rfind('\n').map_or(0, |at| at + 1);
    match text[last..].starts_with(WRITE_MARK_OPEN) && text.ends_with("-->") {
        true => text[..last].trim_end(),
        false => text,
    }
}

/// 書いたコメント。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PostedComment {
    pub url: String,
    pub at: Timestamp,
}

pub struct GitHubIssueWriter {
    catalog: ProjectCatalog,
    runner: Box<dyn CommandRunner>,
    /// owner ごとの `gh` のアカウント。
    accounts: GhAccounts,
}

impl GitHubIssueWriter {
    pub fn new(catalog: impl Into<ProjectCatalog>) -> Self {
        Self::with_runner(catalog, Box::new(SystemRunner::default()))
    }

    pub fn with_runner(catalog: impl Into<ProjectCatalog>, runner: Box<dyn CommandRunner>) -> Self {
        Self {
            catalog: catalog.into(),
            runner,
            accounts: GhAccounts::default(),
        }
    }

    /// `gh` を GitHub の owner ごとのアカウントで動かす。省くと、すべてサービスの環境の `gh`。
    pub fn with_accounts(mut self, accounts: GhAccounts) -> Self {
        self.accounts = accounts;
        self
    }

    /// `owner` のアカウントで `gh` を実行して、応答の JSON を読む。
    fn gh<T: serde::de::DeserializeOwned>(
        &self,
        owner: &str,
        args: &[&str],
    ) -> Result<T, SourceError> {
        gh_json(&self.accounts.runner(&*self.runner, owner), args)
    }

    /// `owner` のアカウントで `gh` を使って書く。断られて反映されないと分かる失敗は [`SourceError::Failed`]
    /// 以外で返す。
    fn gh_write<T: serde::de::DeserializeOwned>(
        &self,
        owner: &str,
        args: &[&str],
    ) -> Result<T, SourceError> {
        gh_write_json(&self.accounts.runner(&*self.runner, owner), args)
    }

    /// Issue を作る先を、設定の企画とリポジトリから決める。設定にないものは理由を返して断る。
    pub fn target(
        &self,
        project: &ProjectId,
        repo: Option<&RepoRef>,
    ) -> Result<IdeaTarget, String> {
        let catalog = self.catalog.snapshot();
        let config = catalog
            .projects()
            .iter()
            .find(|config| &config.id == project)
            .ok_or_else(|| format!("企画 {project} は設定にない"))?;
        let repo = match (repo, config.repos.as_slice()) {
            (Some(wanted), repos) => repos
                .iter()
                .find(|repo| {
                    repo.owner.eq_ignore_ascii_case(&wanted.owner)
                        && repo.name.eq_ignore_ascii_case(&wanted.name)
                })
                .ok_or_else(|| {
                    format!(
                        "{}/{} は企画 {project} のリポジトリではない",
                        wanted.owner, wanted.name
                    )
                })?,
            (None, [only]) => only,
            (None, []) => return Err(format!("企画 {project} にはリポジトリがない")),
            (None, _) => {
                return Err(format!(
                    "企画 {project} はリポジトリが複数あるので、repo を指定する"
                ));
            }
        };
        Ok(IdeaTarget {
            project: project.clone(),
            repo: repo.clone(),
        })
    }

    /// `since` 以降に更新された Issue から、本文に `marker` を持つものを探す。検索の索引は遅れる
    /// ので、一覧を読む。
    pub fn find_issue(
        &self,
        repo: &RepoRef,
        marker: &str,
        since: Timestamp,
    ) -> Result<Option<IdeaIssue>, SourceError> {
        let path = format!(
            "repos/{}/{}/issues?state=all&per_page=100&since={since}",
            repo.owner, repo.name
        );
        let pages: Vec<Vec<ApiIssue>> =
            self.gh(&repo.owner, &["api", &path, "--paginate", "--slurp"])?;
        Ok(pages
            .into_iter()
            .flatten()
            .filter(|issue| issue.pull_request.is_none())
            .find(|issue| issue.body.as_deref().is_some_and(|b| b.contains(marker)))
            .map(|issue| IdeaIssue {
                number: IssueNumber(issue.number),
                url: issue.html_url,
            }))
    }

    /// Issue を作る。断られて作られないと分かる失敗は [`SourceError::Failed`] 以外で返す。
    pub fn create_issue(
        &self,
        repo: &RepoRef,
        title: &str,
        body: &str,
    ) -> Result<IdeaIssue, SourceError> {
        let path = format!("repos/{}/{}/issues", repo.owner, repo.name);
        let title = format!("title={title}");
        let body = format!("body={body}");
        let issue: ApiIssue =
            self.gh_write(&repo.owner, &["api", &path, "-f", &title, "-f", &body])?;
        Ok(IdeaIssue {
            number: IssueNumber(issue.number),
            url: issue.html_url,
        })
    }

    /// 設定の企画のリポジトリか。ほかのリポジトリは読み書きしない。
    fn check_repo(&self, repo: &RepoRef) -> Result<(), SourceError> {
        let catalog = self.catalog.snapshot();
        let mut repos = catalog.projects().iter().flat_map(|p| &p.repos);
        let configured = repos.any(|known| {
            known.owner.eq_ignore_ascii_case(&repo.owner)
                && known.name.eq_ignore_ascii_case(&repo.name)
        });
        if configured {
            Ok(())
        } else {
            Err(SourceError::Refused(format!(
                "{}/{} は設定の企画のリポジトリではないので、読み書きしない",
                repo.owner, repo.name
            )))
        }
    }

    /// Issue にコメントを書く（#163 の保留・見送り）。
    pub fn comment(
        &self,
        repo: &RepoRef,
        number: IssueNumber,
        body: &str,
    ) -> Result<PostedComment, SourceError> {
        self.check_repo(repo)?;
        let path = format!(
            "repos/{}/{}/issues/{}/comments",
            repo.owner, repo.name, number.0
        );
        let body = format!("body={body}");
        self.gh_write::<ApiComment>(&repo.owner, &["api", &path, "-f", &body])?
            .posted()
    }

    /// `since` 以降に更新された Issue のコメントから、本文に `marker` を持つものを探す。
    pub fn find_comment(
        &self,
        repo: &RepoRef,
        number: IssueNumber,
        marker: &str,
        since: Timestamp,
    ) -> Result<Option<PostedComment>, SourceError> {
        self.check_repo(repo)?;
        let path = format!(
            "repos/{}/{}/issues/{}/comments?per_page=100&since={since}",
            repo.owner, repo.name, number.0
        );
        let pages: Vec<Vec<ApiComment>> =
            self.gh(&repo.owner, &["api", &path, "--paginate", "--slurp"])?;
        pages
            .into_iter()
            .flatten()
            .find(|comment| comment.body.as_deref().is_some_and(|b| b.contains(marker)))
            .map(ApiComment::posted)
            .transpose()
    }

    /// Issue にラベルを足す。付いていても失敗しない。ラベルがリポジトリになければ GitHub が作る。
    pub fn add_label(
        &self,
        repo: &RepoRef,
        number: IssueNumber,
        label: &str,
    ) -> Result<(), SourceError> {
        self.check_repo(repo)?;
        let path = format!(
            "repos/{}/{}/issues/{}/labels",
            repo.owner, repo.name, number.0
        );
        let label = format!("labels[]={label}");
        let _: serde::de::IgnoredAny = self.gh_write(&repo.owner, &["api", &path, "-f", &label])?;
        Ok(())
    }

    /// Issue に付いているラベルの名前。
    pub fn labels(&self, repo: &RepoRef, number: IssueNumber) -> Result<Vec<String>, SourceError> {
        self.check_repo(repo)?;
        // 1つの Issue に付けられるラベルは100まで。
        let path = format!(
            "repos/{}/{}/issues/{}/labels?per_page=100",
            repo.owner, repo.name, number.0
        );
        let labels: Vec<ApiLabel> = self.gh(&repo.owner, &["api", &path])?;
        Ok(labels.into_iter().map(|label| label.name).collect())
    }

    /// 企画にボードの設定があるか。
    pub fn has_board(&self, project: &ProjectId) -> bool {
        let catalog = self.catalog.snapshot();
        let mut projects = catalog.projects().iter();
        let config = projects.find(|config| &config.id == project);
        config.is_none_or(|config| config.board.is_some())
    }

    /// `repo` を持つ企画のボード（重なりは除く）。
    pub fn boards_of(&self, repo: &RepoRef) -> Vec<GitHubBoard> {
        let same = |known: &RepoRef| {
            known.owner.eq_ignore_ascii_case(&repo.owner)
                && known.name.eq_ignore_ascii_case(&repo.name)
        };
        let mut boards: Vec<GitHubBoard> = Vec::new();
        let catalog = self.catalog.snapshot();
        let projects = catalog.projects().iter();
        for project in projects.filter(|p| p.repos.iter().any(same)) {
            if let Some(board) = project.board.as_ref().filter(|b| !boards.contains(b)) {
                boards.push(board.clone());
            }
        }
        boards
    }

    /// 企画のボードがあれば、Issue を加えて Idea の列にする。何度呼んでも項目は増えない。
    pub fn put_in_idea_column(
        &self,
        project: &ProjectId,
        issue: &GitHubItem,
    ) -> Result<(), SourceError> {
        let catalog = self.catalog.snapshot();
        let board = catalog
            .projects()
            .iter()
            .find(|config| &config.id == project)
            .ok_or_else(|| SourceError::Refused(format!("企画 {project} は設定にない")))?
            .board
            .as_ref();
        let Some(board) = board else {
            return Ok(());
        };
        let runner = self.accounts.runner(&*self.runner, &board.owner);
        put_in_column(&runner, board, issue, Column::Idea)?;
        Ok(())
    }
}

#[cfg(test)]
mod comment_tests {
    use super::*;
    use crate::testing::FakeRunner;
    use crate::{CommandOutput, ProjectConfig};

    fn writer(runner: FakeRunner) -> GitHubIssueWriter {
        let config = ProjectConfig {
            id: ProjectId("p".into()),
            name: "P".into(),
            column: Column::Todo,
            priority: None,
            tags: vec![],
            repos: vec![RepoRef {
                owner: "o".into(),
                name: "r".into(),
            }],
            board: None,
        };
        GitHubIssueWriter::with_runner(vec![config], Box::new(runner))
    }

    fn repo(name: &str) -> RepoRef {
        RepoRef {
            owner: "O".into(),
            name: name.into(),
        }
    }

    /// 反映されないと分かる失敗と、結果の分からない失敗を分ける。
    #[test]
    fn a_failed_write_tells_whether_it_may_still_arrive() {
        let label = "gh api repos/O/r/issues/3/labels -f labels[]=x";
        let result = |stderr: &str| {
            let failed = CommandOutput {
                code: Some(1),
                stdout: String::new(),
                stderr: stderr.into(),
            };
            let runner = FakeRunner::default().respond(label, Ok(failed));
            writer(runner).add_label(&repo("r"), IssueNumber(3), "x")
        };
        for refused in ["gh: no (HTTP 422)", "GraphQL: API rate limit exceeded"] {
            assert!(matches!(result(refused), Err(SourceError::Refused(_))));
        }
        for login in ["gh: Bad credentials (HTTP 401)", "missing required scopes"] {
            assert!(matches!(result(login), Err(SourceError::Unauthorized(_))));
        }
        for unknown in ["gh: bad gateway (HTTP 502)", "timeout"] {
            assert!(matches!(result(unknown), Err(SourceError::Failed(_))));
        }
    }

    #[test]
    fn a_comment_is_found_by_the_mark_of_its_own_write() {
        let mark = write_mark("a1");
        let list = "gh api repos/O/r/issues/3/comments?per_page=100&since=1970-01-01T00:00:00Z \
                    --paginate --slurp";
        let page = serde_json::json!([[
            {"html_url": "u1", "created_at": "2026-12-13T05:00:00Z", "body": "精査"},
            {"html_url": "u2", "created_at": "2026-12-13T05:00:00Z", "body": format!("精査\n\n{mark}")},
        ]]);
        let writer = writer(FakeRunner::default().ok(list, &page.to_string()));
        let since = Timestamp::from_unix_secs(0).unwrap();
        let find = |mark: &str| {
            writer
                .find_comment(&repo("r"), IssueNumber(3), mark, since)
                .unwrap()
        };
        assert_eq!(find(&mark).unwrap().url, "u2");
        assert_eq!(find(&write_mark("b")), None);
        assert_eq!(without_write_mark(&format!("精査\n\n{mark}\n")), "精査");
        assert_eq!(without_write_mark("精査\n<!-- x -->"), "精査\n<!-- x -->");
    }

    #[test]
    fn comments_and_labels_go_only_to_configured_repositories() {
        let runner = FakeRunner::default()
            .ok(
                "gh api repos/O/r/issues/3/comments -f body=<!-- deck-idea-decline -->\n@x 理由",
                r#"{"html_url": "https://github.com/o/r/issues/3#issuecomment-1", "created_at": "2026-12-13T05:00:00Z"}"#,
            )
            .ok("gh api repos/O/r/issues/3/labels -f labels[]=見送り", "[]");
        let writer = writer(runner);
        let posted = writer
            .comment(
                &repo("r"),
                IssueNumber(3),
                "<!-- deck-idea-decline -->\n@x 理由",
            )
            .unwrap();
        assert_eq!(posted.url, "https://github.com/o/r/issues/3#issuecomment-1");
        assert_eq!(
            posted.at,
            Timestamp::parse_rfc3339("2026-12-13T05:00:00Z").unwrap()
        );
        writer
            .add_label(&repo("r"), IssueNumber(3), "見送り")
            .unwrap();
        // 設定にないリポジトリには `gh` を呼ばずに断る（偽の `gh` は知らない行で止まる）。
        assert!(writer.comment(&repo("other"), IssueNumber(3), "x").is_err());
        assert!(
            writer
                .add_label(&repo("other"), IssueNumber(3), "x")
                .is_err()
        );
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use super::*;
    use crate::testing::FakeRunner;
    use crate::{CommandOutput, GitHubBoard, ProjectConfig};

    struct Shared(Arc<FakeRunner>);

    impl CommandRunner for Shared {
        fn run(&self, program: &str, args: &[&str]) -> Result<CommandOutput, SourceError> {
            self.0.run(program, args)
        }
    }

    fn repo(name: &str) -> RepoRef {
        RepoRef {
            owner: "Owner".into(),
            name: name.into(),
        }
    }

    fn config(id: &str, repos: &[&str], board: bool) -> ProjectConfig {
        ProjectConfig {
            id: ProjectId(id.into()),
            name: id.into(),
            column: Column::InProgress,
            priority: None,
            tags: vec![],
            repos: repos.iter().map(|name| repo(name)).collect(),
            board: board.then(|| GitHubBoard {
                owner: "Owner".into(),
                number: 3,
            }),
        }
    }

    fn writer(runner: FakeRunner) -> (GitHubIssueWriter, Arc<FakeRunner>) {
        let runner = Arc::new(runner);
        let projects = vec![
            config("one", &["a"], true),
            config("two", &["a", "b"], false),
        ];
        let writer = GitHubIssueWriter::with_runner(projects, Box::new(Shared(runner.clone())));
        (writer, runner)
    }

    fn issue() -> GitHubItem {
        GitHubItem::new(repo("a"), IssueNumber(9))
    }

    /// Issue を Idea の列に入れる3回の `gh`：ID を引く読み取り、足す変更、欄を書く変更。
    fn column_lines() -> [String; 3] {
        use crate::board::{ADD_QUERY, LOOKUP_QUERY, SET_QUERY};
        [
            format!(
                "gh api graphql -f {LOOKUP_QUERY} -f owner=Owner -F number=3 -f repoOwner=owner \
                 -f repo=a -F item=9"
            ),
            format!("gh api graphql -f {ADD_QUERY} -f project=P -f content=C"),
            format!("gh api graphql -f {SET_QUERY} -f project=P -f item=I -f field=F -f option=O"),
        ]
    }

    fn column_replies(runner: FakeRunner) -> FakeRunner {
        let [lookup, add, set] = column_lines();
        runner
            .ok(
                &lookup,
                r#"{"data": {"repositoryOwner": {"projectV2": {"id": "P", "field":
                    {"id": "F", "options": [{"id": "O", "name": "Idea"}]}}},
                    "repository": {"issueOrPullRequest": {"id": "C"}}}}"#,
            )
            .ok(
                &add,
                r#"{"data": {"addProjectV2ItemById": {"item": {"id": "I"}}}}"#,
            )
            .ok(
                &set,
                r#"{"data": {"updateProjectV2ItemFieldValue": {"projectV2Item":
                    {"updatedAt": "2026-12-01T00:00:00Z"}}}}"#,
            )
    }

    /// 送る前の読み取りの失敗は、何も届いていない。変更の失敗は、GitHub が断ったと分かるものだけを分ける。
    #[test]
    fn a_failed_column_tells_whether_it_may_still_arrive() {
        let result = |line: &str, stdout: &str, stderr: &str| {
            let failed = CommandOutput {
                code: Some(1),
                stdout: stdout.into(),
                stderr: stderr.into(),
            };
            let runner = column_replies(FakeRunner::default()).respond(line, Ok(failed));
            writer(runner)
                .0
                .put_in_idea_column(&id("one"), &issue())
                .unwrap_err()
        };
        let refused = |error: SourceError| matches!(error, SourceError::Refused(_));
        let [lookup, add, set] = column_lines();
        assert!(refused(result(&lookup, "", "timeout")));
        // 権限の不足は、断られたのではなく、アカウントの問題として出す。
        let scopes = r#"{"errors": [{"type": "INSUFFICIENT_SCOPES", "message": "x"}]}"#;
        let stderr = "gh: Your token has not been granted the required scopes";
        for line in [&add, &set] {
            let error = result(line, scopes, stderr);
            assert!(matches!(error, SourceError::Unauthorized(_)), "{error:?}");
        }
        let missing = r#"{"errors": [{"type": "NOT_FOUND", "message": "x"}]}"#;
        for line in [&add, &set] {
            assert!(refused(result(line, missing, "gh: x")));
            assert!(refused(result(
                line,
                "",
                "gh: API rate limit already exceeded"
            )));
            for unknown in ["timeout", "gh: rate limit (HTTP 502)"] {
                let error = result(line, "", unknown);
                assert!(matches!(error, SourceError::Failed(_)), "{error:?}");
            }
        }
    }

    fn id(text: &str) -> ProjectId {
        ProjectId(text.into())
    }

    #[test]
    fn only_configured_repositories_are_targets() {
        let (writer, _) = writer(FakeRunner::default());
        assert_eq!(writer.target(&id("one"), None).unwrap().repo, repo("a"));
        let wanted = RepoRef {
            owner: "owner".into(),
            name: "B".into(),
        };
        // 大文字小文字は区別せず、設定の書き方を返す。
        assert_eq!(
            writer.target(&id("two"), Some(&wanted)).unwrap().repo,
            repo("b")
        );
        assert!(writer.target(&id("two"), None).is_err());
        assert!(writer.target(&id("one"), Some(&wanted)).is_err());
        assert!(writer.target(&id("other"), None).is_err());
    }

    #[test]
    fn creates_with_raw_fields_and_finds_by_marker() {
        let list = "gh api repos/Owner/a/issues?state=all&per_page=100&since=1970-01-01T00:00:00Z \
                    --paginate --slurp";
        let pages = serde_json::json!([[
            {"number": 1, "html_url": "u1", "body": null},
            {"number": 2, "html_url": "u2", "body": "x <!-- m -->", "pull_request": {}},
        ], [
            {"number": 3, "html_url": "u3", "body": "x <!-- m -->"},
        ]]);
        let (writer, runner) = writer(FakeRunner::default().ok(list, &pages.to_string()).ok(
            "gh api repos/Owner/a/issues -f title=@t -f body=@/etc/passwd",
            r#"{"number": 9, "html_url": "u9", "body": "b"}"#,
        ));
        let since = Timestamp::from_unix_secs(0).unwrap();
        let found = writer.find_issue(&repo("a"), "<!-- m -->", since).unwrap();
        assert_eq!(found.unwrap().number, IssueNumber(3));
        assert_eq!(
            writer
                .find_issue(&repo("a"), "<!-- none -->", since)
                .unwrap(),
            None
        );
        let created = writer
            .create_issue(&repo("a"), "@t", "@/etc/passwd")
            .unwrap();
        assert_eq!(created.number, IssueNumber(9));
        assert_eq!(runner.calls.lock().unwrap().len(), 3);
    }

    #[test]
    fn writes_with_the_account_of_the_owner() {
        let create = "gh api repos/Owner/a/issues -f title=t -f body=b";
        let runner = Arc::new(column_replies(
            FakeRunner::default().ok(create, r#"{"number": 9, "html_url": "u9", "body": "b"}"#),
        ));
        let projects = vec![config("one", &["a"], true)];
        let accounts = GhAccounts::new([("owner".to_string(), "/owner-gh".into())]);
        let writer = GitHubIssueWriter::with_runner(projects.clone(), Box::new(runner.clone()))
            .with_accounts(accounts);
        writer.create_issue(&repo("a"), "t", "b").unwrap();
        writer.put_in_idea_column(&id("one"), &issue()).unwrap();
        let dir = Some("/owner-gh".to_string());
        assert_eq!(*runner.dirs.lock().unwrap(), [(); 4].map(|()| dir.clone()));

        // 設定にない owner は、サービスの環境の gh のまま。
        let runner =
            Arc::new(FakeRunner::default().ok(create, r#"{"number": 9, "html_url": "u9"}"#));
        let writer = GitHubIssueWriter::with_runner(projects, Box::new(runner.clone()))
            .with_accounts(GhAccounts::new([("someone".to_string(), "/x".into())]));
        writer.create_issue(&repo("a"), "t", "b").unwrap();
        assert_eq!(*runner.dirs.lock().unwrap(), [None]);
    }

    #[test]
    fn idea_column_is_set_only_with_a_board() {
        let (writer, runner) = writer(column_replies(FakeRunner::default()));
        writer.put_in_idea_column(&id("two"), &issue()).unwrap();
        assert!(runner.calls.lock().unwrap().is_empty());
        writer.put_in_idea_column(&id("one"), &issue()).unwrap();
        assert_eq!(*runner.calls.lock().unwrap(), column_lines());
    }

    #[test]
    fn a_replaced_catalog_changes_what_may_be_written() {
        let catalog = ProjectCatalog::from(vec![config("one", &["a"], true)]);
        let writer = GitHubIssueWriter::with_runner(
            catalog.clone(),
            Box::new(Shared(Arc::new(FakeRunner::default()))),
        );
        assert!(writer.target(&id("two"), None).is_err());
        assert!(writer.check_repo(&repo("b")).is_err());
        catalog.replace(crate::CatalogSnapshot::new(vec![config(
            "two",
            &["b"],
            false,
        )]));
        assert_eq!(writer.target(&id("two"), None).unwrap().repo, repo("b"));
        assert!(writer.check_repo(&repo("b")).is_ok());
        assert!(!writer.has_board(&id("two")));
        assert!(writer.target(&id("one"), None).is_err());
        assert!(writer.check_repo(&repo("a")).is_err());
        assert!(writer.boards_of(&repo("a")).is_empty());
    }
}
