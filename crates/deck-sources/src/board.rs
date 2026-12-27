//! GitHub Projects との同期（`gh`）。列の書き込み（[`BoardWriter`]）と、変化の読み取り
//! （[`BoardReader`]）。
//!
//! `gh project` の操作は欄をすべて読み、1回で約100点を使うので、GraphQL を直接呼ぶ。Issue・PR・CI の
//! 変化は REST の条件付きリクエスト（ETag）で調べる。304 は利用枠を使わない。

use std::collections::HashMap;
use std::sync::Mutex;

use deck_api::{Column, GitHubItem, IssueNumber, RepoRef, Timestamp};
use serde::Deserialize;

use crate::command::{SystemRunner, stderr_excerpt};
use crate::github::{
    GraphQl, PageInfo, check_rate_limits, column_from_status, gh_json, gh_write_json, read_page,
};
use crate::{
    BoardReader, BoardWriter, CommandRunner, GhAccounts, GitHubBoard, ProjectCatalog, ProjectItem,
    SourceError,
};

const ITEMS_QUERY: &str = "query=query($owner: String!, $number: Int!, $endCursor: String) { \
repositoryOwner(login: $owner) { ... on ProjectV2Owner { projectV2(number: $number) { \
items(first: 100, after: $endCursor) { \
nodes { id updatedAt fieldValueByName(name: \"Status\") { \
... on ProjectV2ItemFieldSingleSelectValue { name updatedAt } } \
content { ... on Issue { url } ... on PullRequest { url } } } \
pageInfo { hasNextPage endCursor } } } } } }";

/// 書き込みに要る ID（Project、Status の欄と選択肢、Issue・PR）をまとめて引く。
pub(crate) const LOOKUP_QUERY: &str = "query=query($owner: String!, $number: Int!, $repoOwner: String!, \
$repo: String!, $item: Int!) { \
repositoryOwner(login: $owner) { ... on ProjectV2Owner { projectV2(number: $number) { id \
field(name: \"Status\") { ... on ProjectV2SingleSelectField { id options { id name } } } } } } \
repository(owner: $repoOwner, name: $repo) { issueOrPullRequest(number: $item) { \
... on Issue { id } ... on PullRequest { id } } } }";

/// もう入っている項目を足すと、今ある項目が返る。
pub(crate) const ADD_QUERY: &str = "query=mutation($project: ID!, $content: ID!) { \
addProjectV2ItemById(input: {projectId: $project, contentId: $content}) { item { id } } }";

pub(crate) const SET_QUERY: &str = "query=mutation($project: ID!, $item: ID!, $field: ID!, $option: String!) { \
updateProjectV2ItemFieldValue(input: {projectId: $project, itemId: $item, fieldId: $field, \
value: {singleSelectOptionId: $option}}) { projectV2Item { updatedAt \
fieldValueByName(name: \"Status\") { ... on ProjectV2ItemFieldSingleSelectValue { name updatedAt } } \
} } }";

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct ItemsData {
    repository_owner: Option<ItemsOwner>,
}

#[derive(Debug, Deserialize)]
struct ItemsOwner {
    #[serde(rename = "projectV2")]
    project_v2: Option<ItemsProject>,
}

#[derive(Debug, Deserialize)]
struct ItemsProject {
    items: Items,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Items {
    nodes: Vec<Node>,
    page_info: PageInfo,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Node {
    id: String,
    updated_at: String,
    field_value_by_name: Option<StatusValue>,
    content: Option<Content>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct StatusValue {
    name: Option<String>,
    updated_at: Option<String>,
}

#[derive(Debug, Deserialize)]
struct Content {
    /// 下書きの項目には URL がない。
    url: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct LookupData {
    repository_owner: Option<LookupOwner>,
    repository: Option<LookupRepository>,
}

#[derive(Debug, Deserialize)]
struct LookupOwner {
    #[serde(rename = "projectV2")]
    project_v2: Option<LookupProject>,
}

#[derive(Debug, Deserialize)]
struct LookupProject {
    id: String,
    field: Option<StatusField>,
}

#[derive(Debug, Deserialize)]
struct StatusField {
    id: Option<String>,
    #[serde(default)]
    options: Vec<StatusOption>,
}

#[derive(Debug, Deserialize)]
struct StatusOption {
    id: String,
    name: String,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct LookupRepository {
    issue_or_pull_request: Option<NodeId>,
}

#[derive(Debug, Deserialize)]
struct NodeId {
    id: String,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct AddData {
    #[serde(rename = "addProjectV2ItemById")]
    added: Added,
}

#[derive(Debug, Deserialize)]
struct Added {
    item: NodeId,
}

#[derive(Debug, Deserialize)]
struct SetData {
    #[serde(rename = "updateProjectV2ItemFieldValue")]
    set: SetPayload,
}

#[derive(Debug, Deserialize)]
struct SetPayload {
    #[serde(rename = "projectV2Item")]
    item: SetItem,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct SetItem {
    updated_at: String,
    field_value_by_name: Option<StatusValue>,
}

/// `https://github.com/{owner}/{repo}/issues|pull/{番号}`。
fn item_from_url(url: &str) -> Option<GitHubItem> {
    let mut parts = url.strip_prefix("https://github.com/")?.split('/');
    let (owner, name, kind, number) = (parts.next()?, parts.next()?, parts.next()?, parts.next()?);
    if !matches!(kind, "issues" | "pull") || parts.next().is_some() {
        return None;
    }
    let repo = RepoRef {
        owner: owner.into(),
        name: name.into(),
    };
    Some(GitHubItem::new(repo, IssueNumber(number.parse().ok()?)))
}

fn time(text: &str) -> Result<Timestamp, SourceError> {
    Timestamp::parse_rfc3339(text)
        .map_err(|error| SourceError::Failed(format!("GitHub Projects の時刻を読めない: {error}")))
}

/// 列に当たる選択肢。Deck の表示と同じ名前を優先し、なければ同じ列に読める最初の選択肢にする
/// （企画によっては Project が In progress の代わりに WIP と Review を持つ）。
fn option_for(options: &[StatusOption], column: Column) -> Option<&StatusOption> {
    let canonical = match column {
        Column::Idea => "idea",
        Column::Todo => "todo",
        Column::InProgress => "in progress",
        Column::Preview => "preview",
        Column::Done => "done",
    };
    options
        .iter()
        .find(|option| option.name.eq_ignore_ascii_case(canonical))
        .or_else(|| {
            options
                .iter()
                .find(|option| column_from_status(&option.name).is_ok_and(|c| c == column))
        })
}

/// `gh` を使う [`BoardWriter`] と [`BoardReader`]。
pub struct GitHubBoards<R = SystemRunner> {
    catalog: ProjectCatalog,
    runner: R,
    /// owner ごとの `gh` のアカウント。
    accounts: GhAccounts,
    /// REST の URL ごとの、最後に見た ETag。起動のたびに取り直す。
    etags: Mutex<HashMap<String, String>>,
}

impl GitHubBoards {
    pub fn new(catalog: impl Into<ProjectCatalog>) -> Self {
        Self::with_runner(catalog, SystemRunner::default())
    }
}

impl<R: CommandRunner> GitHubBoards<R> {
    pub fn with_runner(catalog: impl Into<ProjectCatalog>, runner: R) -> Self {
        Self {
            catalog: catalog.into(),
            runner,
            accounts: GhAccounts::default(),
            etags: Mutex::default(),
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
        gh_json(&self.accounts.runner(&self.runner, owner), args)
    }

    /// `path` の内容が、前に見た ETag から変わったか。`initial` は最初の回で、比べる相手がない。
    /// `owner` は `path` のリポジトリの持ち主で、そのアカウントで読む。
    fn changed(
        &self,
        etags: &mut HashMap<String, String>,
        owner: &str,
        path: &str,
        initial: bool,
    ) -> Result<bool, SourceError> {
        let header;
        let mut args = vec!["api", "-i"];
        if let Some(etag) = etags.get(path) {
            header = format!("If-None-Match: {etag}");
            args.extend(["-H", &header]);
        }
        args.push(path);
        let output = self.accounts.runner(&self.runner, owner).run("gh", &args)?;
        // `gh` は 304 を失敗の終了コードで返すので、状態の行を先に見る。
        let mut lines = output.stdout.lines();
        let status = lines.next().and_then(|line| line.split_whitespace().nth(1));
        if status == Some("304") {
            return Ok(false);
        }
        if output.code != Some(0) {
            return Err(SourceError::Failed(format!(
                "gh api {path}: {}",
                stderr_excerpt(&output)
            )));
        }
        let etag = lines
            .take_while(|line| !line.trim().is_empty())
            .find_map(|line| {
                let (name, value) = line.split_once(':')?;
                name.eq_ignore_ascii_case("etag")
                    .then(|| value.trim().to_owned())
            })
            .ok_or_else(|| SourceError::Failed(format!("gh api {path}: ETag がない")))?;
        Ok(match etags.insert(path.to_owned(), etag.clone()) {
            Some(before) => before != etag,
            // あとから加わった URL（新しい head の CI）は、前の取得より後に変わったかもしれない。
            None => !initial,
        })
    }
}

/// Issue のラベルだけを読む（`GET repos/{owner}/{repo}/issues/{number}`）。
#[derive(Debug, Deserialize)]
struct LabeledIssue {
    labels: Vec<IssueLabel>,
    /// PR も Issue の URL で読める。PR なら値がある。
    pull_request: Option<serde::de::IgnoredAny>,
}

#[derive(Debug, Deserialize)]
struct IssueLabel {
    name: String,
}

/// URL の道の1区切りに入れる値を、英数字と `-._~` 以外を `%XX` にして渡す（「採用」などのラベル名）。
fn path_segment(value: &str) -> String {
    let mut out = String::with_capacity(value.len());
    for byte in value.bytes() {
        if byte.is_ascii_alphanumeric() || b"-._~".contains(&byte) {
            out.push(char::from(byte));
        } else {
            out.push_str(&format!("%{byte:02X}"));
        }
    }
    out
}

/// `item` を `board` に加えて `column` の列にする。`runner` は、Project の持ち主のアカウントの `gh`（Project の ID で
/// 書く変更の権限も、そこにある）。送る前の読み取りの失敗と、反映されないと分かる失敗は、[`SourceError::Failed`]
/// 以外で返す。
pub(crate) fn put_in_column(
    runner: &impl CommandRunner,
    board: &GitHubBoard,
    item: &GitHubItem,
    column: Column,
) -> Result<ProjectItem, SourceError> {
    let before_sending = |error| match error {
        SourceError::Failed(why) => {
            SourceError::Refused(format!("送る前にボードを読めない: {why}"))
        }
        error => error,
    };
    let missing = |what: &str| {
        SourceError::Refused(format!(
            "GitHub Projects {} の {} 番へ {item} を書けない: {what}",
            board.owner, board.number
        ))
    };
    let owner = format!("owner={}", board.owner);
    let number = format!("number={}", board.number);
    let repo_owner = format!("repoOwner={}", item.repo().owner);
    let repo = format!("repo={}", item.repo().name);
    let issue = format!("item={}", item.number().0);
    // Project の ID で書く変更も、Project の持ち主のアカウントで行う（読み書きの権限はそこにある）。
    let found: GraphQl<LookupData> = gh_json(
        runner,
        &[
            "api",
            "graphql",
            "-f",
            LOOKUP_QUERY,
            "-f",
            &owner,
            "-F",
            &number,
            "-f",
            &repo_owner,
            "-f",
            &repo,
            "-F",
            &issue,
        ],
    )
    .map_err(before_sending)?;
    let project = found
        .data
        .repository_owner
        .and_then(|owner| owner.project_v2)
        .ok_or_else(|| missing("Project が読めない"))?;
    let content = found
        .data
        .repository
        .and_then(|repository| repository.issue_or_pull_request)
        .ok_or_else(|| missing("Issue か PR が読めない"))?;
    let field = project.field.ok_or_else(|| missing("Status の欄がない"))?;
    let field_id = field.id.ok_or_else(|| missing("Status が選択式でない"))?;
    let option = option_for(&field.options, column)
        .ok_or_else(|| missing(&format!("Status に {column:?} に当たる選択肢がない")))?;

    let project_id = format!("project={}", project.id);
    let content_id = format!("content={}", content.id);
    let added: GraphQl<AddData> = gh_write_json(
        runner,
        &[
            "api",
            "graphql",
            "-f",
            ADD_QUERY,
            "-f",
            &project_id,
            "-f",
            &content_id,
        ],
    )?;
    let item_id = added.data.added.item.id;
    let item_arg = format!("item={item_id}");
    let field_arg = format!("field={field_id}");
    let option_arg = format!("option={}", option.id);
    let written: GraphQl<SetData> = gh_write_json(
        runner,
        &[
            "api",
            "graphql",
            "-f",
            SET_QUERY,
            "-f",
            &project_id,
            "-f",
            &item_arg,
            "-f",
            &field_arg,
            "-f",
            &option_arg,
        ],
    )?;
    let written = written.data.set.item;
    let updated = written
        .field_value_by_name
        .and_then(|value| value.updated_at)
        .unwrap_or(written.updated_at);
    Ok(ProjectItem {
        item: item.clone(),
        project_item_id: item_id,
        status: Some(column),
        updated_at: time(&updated)?,
    })
}

impl<R: CommandRunner> BoardWriter for GitHubBoards<R> {
    fn set_column(
        &self,
        board: &GitHubBoard,
        item: &GitHubItem,
        column: Column,
    ) -> Result<ProjectItem, SourceError> {
        let runner = self.accounts.runner(&self.runner, &board.owner);
        put_in_column(&runner, board, item, column)
    }

    fn set_label(&self, item: &GitHubItem, label: &str, present: bool) -> Result<(), SourceError> {
        let repo = item.repo();
        let path = format!(
            "repos/{}/{}/issues/{}",
            repo.owner,
            repo.name,
            item.number().0
        );
        let issue: LabeledIssue = self.gh(&repo.owner, &["api", &path])?;
        // 採用のラベルは Issue にだけ付ける。PR は Track につないでいても触らない。
        if issue.pull_request.is_some() {
            return Ok(());
        }
        if issue.labels.iter().any(|l| l.name == label) == present {
            return Ok(());
        }
        let _: serde_json::Value = if present {
            let labels = format!("{path}/labels");
            let value = format!("labels[]={label}");
            self.gh(&repo.owner, &["api", "-X", "POST", &labels, "-f", &value])?
        } else {
            let one = format!("{path}/labels/{}", path_segment(label));
            self.gh(&repo.owner, &["api", "-X", "DELETE", &one])?
        };
        Ok(())
    }
}

impl<R: CommandRunner> BoardReader for GitHubBoards<R> {
    fn check_quota(&self) -> Result<(), SourceError> {
        check_rate_limits(
            &self.runner,
            &self.accounts,
            self.catalog.snapshot().projects(),
        )
    }

    fn fetch_items(&self, board: &GitHubBoard) -> Result<Vec<ProjectItem>, SourceError> {
        let owner = format!("owner={}", board.owner);
        let number = format!("number={}", board.number);
        let args = ["-f", ITEMS_QUERY, "-f", &owner, "-F", &number];
        let runner = self.accounts.runner(&self.runner, &board.owner);
        let mut items = Vec::new();
        let mut after = None;
        loop {
            let data: ItemsData = read_page(&runner, &args, after.as_deref())?;
            let project = data
                .repository_owner
                .and_then(|owner| owner.project_v2)
                .ok_or_else(|| {
                    SourceError::Failed(format!(
                        "GitHub Projects {} の {} 番が読めない",
                        board.owner, board.number
                    ))
                })?;
            for node in project.items.nodes {
                let Some(item) = node
                    .content
                    .and_then(|content| content.url)
                    .and_then(|url| item_from_url(&url))
                else {
                    continue;
                };
                let (status, status_at) = match node.field_value_by_name {
                    Some(value) => (value.name, value.updated_at),
                    None => (None, None),
                };
                items.push(ProjectItem {
                    item,
                    project_item_id: node.id,
                    // 知らない名前は列を決めない。
                    status: status.and_then(|name| column_from_status(&name).ok()),
                    updated_at: time(status_at.as_deref().unwrap_or(&node.updated_at))?,
                });
            }
            after = project.items.page_info.next(after.as_deref())?;
            if after.is_none() {
                return Ok(items);
            }
        }
    }

    fn poll_changes(&self, heads: &[(RepoRef, String)]) -> Result<bool, SourceError> {
        let mut etags = self.etags.lock().unwrap_or_else(|e| e.into_inner());
        let initial = etags.is_empty();
        let catalog = self.catalog.snapshot();
        let repos = catalog.projects().iter().flat_map(|project| &project.repos);
        // いちばん新しく更新された1件が変われば、ETag が変わる。PR も Issue の一覧に出る。
        // 読むアカウントを選べるよう、URL とリポジトリの持ち主を組にする。
        let mut paths: Vec<(String, &str)> = repos
            .map(|repo| {
                let path = format!(
                    "repos/{}/{}/issues?state=all&sort=updated&direction=desc&per_page=1",
                    repo.owner, repo.name
                );
                (path, repo.owner.as_str())
            })
            .collect();
        paths.extend(heads.iter().map(|(repo, sha)| {
            let path = format!(
                "repos/{}/{}/commits/{sha}/check-runs",
                repo.owner, repo.name
            );
            (path, repo.owner.as_str())
        }));
        paths.sort();
        paths.dedup_by(|a, b| a.0 == b.0);
        // 閉じた PR の head は、もう調べない。
        etags.retain(|path, _| paths.iter().any(|(p, _)| p == path));
        // 1つの URL の失敗で止めない（前の URL が覚えた新しい ETag の変化を失わず、ずっと失敗する URL の
        // 後ろの URL も調べるため）。失敗した URL は ETag を変えない（`changed` は失敗では書かない）ので、
        // 次の回に調べ直す。
        let mut changed = false;
        let mut errors = Vec::new();
        for (path, owner) in &paths {
            match self.changed(&mut etags, owner, path, initial) {
                Ok(this) => changed |= this,
                Err(error) => errors.push(error),
            }
        }
        let mut errors = errors.into_iter();
        // 変化が見つかれば取り直すので、失敗はログに残すだけにする。何も変わらず失敗があれば、
        // 最初の失敗を返す。
        let first = if changed { None } else { errors.next() };
        for error in errors {
            eprintln!("deck-sources: GitHub の変化を調べられない URL がある: {error}");
        }
        match first {
            Some(error) => Err(error),
            None => Ok(changed),
        }
    }
}

#[cfg(test)]
mod tests;
