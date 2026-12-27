//! マージキューが GitHub に対して行う読み書き（`gh api`）。呼んでよいのは deck-service のマージキュー
//! だけで、キューに入れる PR（`auto_enqueue` では、入れる前に bot が読んで通した PR を含む）にだけ使う。
//! merge は GitHub Actions のキューが行うので、ここにあるのはラベルの付け外しと読み取りと、自動マージを
//! 待つ PR を merge 先に追いつかせる（GitHub の「Update branch」）ことだけ。
//!
//! 値は引数として渡し、シェルを通さない。本文の値は `-f`（そのままの文字列）で渡す。

use deck_api::{PrState, RepoRef, Timestamp};
use serde::Deserialize;
use serde::de::DeserializeOwned;

use crate::command::{SystemRunner, graphql_refused, http_status, stderr_excerpt, write_failure};
use crate::squash_body::{Commit, squash_body};
use crate::{CommandRunner, GhAccounts, SourceError};

/// キューが見る PR の今の状態。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct QueuePr {
    pub number: u32,
    pub title: String,
    pub url: String,
    pub state: PrState,
    /// merge する先のブランチ。
    pub base: String,
    pub head_sha: String,
    /// 付いているラベルの名前。
    pub labels: Vec<String>,
    /// merge されていれば、merge でできたコミット。
    pub merge_sha: Option<String>,
    /// PR の本文（なければ空）。開いている PR の一覧に入っているので、読み直さずに使える。
    pub body: String,
    /// head のブランチがこのリポジトリの外（fork、または消えた fork）にある。公開のリポジトリでは誰でも
    /// fork から PR を出せるので、自動のレビューとキューには入れない。
    pub from_fork: bool,
    /// head のブランチの名前。
    pub head_branch: String,
    /// PR を出した GitHub のアカウント（login）。
    pub author: String,
    /// GitHub の自動マージ（auto-merge）が有効か。
    pub auto_merge: bool,
}

/// PR のブランチの、merge 先に対する様子（GitHub の `mergeable_state`）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BranchState {
    /// merge 先より古い（`behind`）。追いつかせれば merge できる見込み。
    Behind,
    /// 今 merge できる（`clean`・`unstable`・`has_hooks`）。自動マージならすぐ merge される。
    Mergeable,
    /// 必須のチェックやレビューを待っている（`blocked`）。チェックが走っているか落ちたかは分からない。
    Blocked,
    /// 衝突している（`dirty`）。人が直すまで追いつかせられない。
    Conflicted,
    /// GitHub がまだ計算していないか、ほかの値（`unknown`・`draft` など）。
    Unknown,
}

impl BranchState {
    fn parse(mergeable_state: Option<&str>) -> Self {
        match mergeable_state {
            Some("behind") => Self::Behind,
            Some("clean" | "unstable" | "has_hooks") => Self::Mergeable,
            Some("blocked") => Self::Blocked,
            Some("dirty") => Self::Conflicted,
            _ => Self::Unknown,
        }
    }
}

/// PR 1つのブランチの様子。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PrBranch {
    pub state: BranchState,
    pub head_sha: String,
}

/// コミット1つのチェック（GitHub Actions などの check run）の様子。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ChecksSummary {
    /// まだ終わっていないチェックがある。
    pub running: bool,
    /// 失敗したチェック（失敗・時間切れ・取り消し・起動の失敗・対応待ち）がある。
    pub failed: bool,
}

/// bot が PR をレビューするときに読むもの。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReviewMaterial {
    /// PR の本文。
    pub body: String,
    /// merge 先との unified diff。GitHub が大きすぎて出さないときは `None`。
    pub diff: Option<String>,
    /// head のブランチがこのリポジトリの外にある（[`QueuePr::from_fork`] と同じ）。
    pub from_fork: bool,
}

/// [`MergeQueueGitHub::all_open_prs`] が返す上限（GitHub の1ページ）。この数だけ返ったら、ほかにもあるかも
/// しれない。
pub const OPEN_PRS_MAX: usize = 100;

/// GitHub の自動マージの切り替え。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AutoMerge<'a> {
    /// 有効にする（squash）。head が `expected_head` から動いていたら GitHub が断る。
    On {
        expected_head: &'a str,
    },
    Off,
}

/// GitHub が作ったコミット（「Update branch」など）のコミッターのアカウント。
pub const WEB_FLOW: &str = "web-flow";

/// PR のコミット1つ。追いつかせの結果のコミットを見分けるのに使う。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PrCommit {
    pub sha: String,
    /// 親のコミット。1つ目が、取り込む前の head。
    pub parents: Vec<String>,
    /// 著者とコミッターの GitHub のアカウント（login）。結び付いていなければ `None`。GitHub 自身
    /// （[`WEB_FLOW`]）は、署名を GitHub が確かめたときだけ入れる（メールアドレスをまねれば、だれでもこの
    /// 名前になるため）。
    pub author: Option<String>,
    pub committer: Option<String>,
    pub committed_at: Timestamp,
}

/// マージキューの GitHub の操作。書き込みの失敗のうち、[`SourceError::Failed`] だけが「結果が分からない」で、
/// ほかは反映されないと分かっている。
///
/// 本物は [`GitHubMergeQueue`]、テストは
/// [`crate::fake::FakeMergeQueueGitHub`]。
pub trait MergeQueueGitHub: Send + Sync {
    fn pr(&self, repo: &RepoRef, number: u32) -> Result<QueuePr, SourceError>;
    /// merge 先が `base` の開いている PR（Draft も含む）。fork からの PR は入れない。定期の処理で
    /// 1回に1度だけ読み、待っている件を合わせるのと、自動でキューに入れる（`auto_enqueue`）のに使う。
    fn open_prs(&self, repo: &RepoRef, base: &str) -> Result<Vec<QueuePr>, SourceError>;
    /// 開いている PR の新しい方から [`OPEN_PRS_MAX`] 件まで。merge 先を問わず、Draft と **fork からの PR も
    /// 入れる**。外部 PR を利用者に見せる（#319）ときだけ使う。自動の流れ（レビュー・キュー）には渡さない。
    fn all_open_prs(&self, repo: &RepoRef) -> Result<Vec<QueuePr>, SourceError>;
    /// bot がレビューで読む本文と差分。`auto_enqueue` で bot がレビューするときだけ使う。
    fn review_material(
        &self,
        repo: &RepoRef,
        number: u32,
        head_sha: &str,
    ) -> Result<ReviewMaterial, SourceError>;
    /// Draft の PR を Ready にする。bot がレビューで通した Draft の PR をキューに入れる前だけ使う。
    fn mark_ready(&self, repo: &RepoRef, number: u32) -> Result<(), SourceError>;
    /// `descendant` が `ancestor` と同じか、その先にあるか（`ancestor` を含むか）。短い sha でもよい。
    fn contains(
        &self,
        repo: &RepoRef,
        ancestor: &str,
        descendant: &str,
    ) -> Result<bool, SourceError>;
    /// PR にラベルを付ける。GitHub Actions のキューに渡すときだけ使う。
    fn add_label(&self, repo: &RepoRef, number: u32, label: &str) -> Result<(), SourceError>;
    /// PR のラベルを外す。付いていなければ何もしない。GitHub Actions のキューから外すときだけ使う。
    fn remove_label(&self, repo: &RepoRef, number: u32, label: &str) -> Result<(), SourceError>;
    /// PR にこのラベルを付けたことが一度でもあるか（今は外れていても）。前の版の件を引き継ぐときだけ使う。
    fn ever_labeled(&self, repo: &RepoRef, number: u32, label: &str) -> Result<bool, SourceError>;
    /// PR のブランチの、merge 先に対する様子。自動マージを待つ PR を追いつかせるときだけ使う。
    fn branch(&self, repo: &RepoRef, number: u32) -> Result<PrBranch, SourceError>;
    /// コミットのチェックの様子。自動マージを待つ PR を追いつかせるときだけ使う。
    fn checks(&self, repo: &RepoRef, sha: &str) -> Result<ChecksSummary, SourceError>;
    /// PR のブランチに merge 先を取り込む（GitHub の「Update branch」）。head が `expected_head_sha` から
    /// 動いていたら GitHub が断る。自動マージを待つ PR を追いつかせるときだけ使う。
    fn update_branch(
        &self,
        repo: &RepoRef,
        number: u32,
        expected_head_sha: &str,
    ) -> Result<(), SourceError>;
    /// GitHub の自動マージを付ける（squash。`.github/workflows/auto-merge.yml` と同じ）か外す。衝突した
    /// PR を止めて、直ったら戻すときだけ使う。
    fn set_auto_merge(
        &self,
        repo: &RepoRef,
        number: u32,
        to: AutoMerge<'_>,
    ) -> Result<(), SourceError>;
    /// PR のコミット（古い順）。追いつかせが終わったかの照合だけに使う。
    fn pr_commits(&self, repo: &RepoRef, number: u32) -> Result<Vec<PrCommit>, SourceError>;
    /// `repo` に使うトークンの持ち主（login）。同じ照合だけに使う。
    fn viewer(&self, repo: &RepoRef) -> Result<String, SourceError>;
    /// Issue の本文（なければ空）。PR の作業の Issue に書いた完了の条件を読むときだけ使う。
    fn issue_body(&self, repo: &RepoRef, number: u32) -> Result<String, SourceError>;
    /// コミットのファイルの道のり（ファイルだけ、フォルダは含めない）。GitHub が大きすぎて途中で切った
    /// ときは、読めた分。変えたファイルとテストの対応を作るときだけ使う。
    fn file_paths(&self, repo: &RepoRef, sha: &str) -> Result<Vec<String>, SourceError>;
    /// コミットのファイルの中身。ないファイルは `None`。変えたファイルとテストの対応を作るときだけ使う。
    fn file_text(
        &self,
        repo: &RepoRef,
        path: &str,
        sha: &str,
    ) -> Result<Option<String>, SourceError>;
}

#[derive(Deserialize)]
struct ApiCommitMessage {
    commit: ApiCommitText,
    #[serde(default)]
    parents: Vec<serde_json::Value>,
}

#[derive(Deserialize)]
struct ApiCommitText {
    message: String,
}

#[derive(Deserialize)]
struct ApiTree {
    #[serde(default)]
    tree: Vec<ApiTreeEntry>,
}

#[derive(Deserialize)]
struct ApiTreeEntry {
    path: String,
    #[serde(rename = "type")]
    kind: String,
}

/// URL の道のりに入れる形（`/` と英数字・`-._~` 以外を `%XX` にする）。
fn encode_path(path: &str) -> String {
    let mut out = String::new();
    for byte in path.bytes() {
        match byte {
            b'a'..=b'z' | b'A'..=b'Z' | b'0'..=b'9' | b'-' | b'.' | b'_' | b'~' | b'/' => {
                out.push(byte as char)
            }
            _ => out.push_str(&format!("%{byte:02X}")),
        }
    }
    out
}

#[derive(Deserialize)]
struct ApiIssueBody {
    #[serde(default)]
    body: Option<String>,
}

#[derive(Deserialize)]
struct ApiPr {
    number: u32,
    /// GraphQL で使う ID（Ready にするとき）。
    #[serde(default)]
    node_id: String,
    #[serde(default)]
    body: Option<String>,
    title: String,
    html_url: String,
    state: String,
    #[serde(default)]
    draft: bool,
    #[serde(default)]
    merged: bool,
    #[serde(default)]
    merge_commit_sha: Option<String>,
    #[serde(default)]
    labels: Vec<ApiLabel>,
    base: ApiRef,
    head: ApiHead,
    /// 消えたアカウントでは `null`。
    #[serde(default)]
    user: Option<ApiUser>,
    /// 自動マージが有効なら中身がある。無効なら `null`。
    #[serde(default)]
    auto_merge: Option<serde_json::Value>,
    /// PR を1つ読んだときだけ入る。
    #[serde(default)]
    mergeable_state: Option<String>,
}

#[derive(Deserialize)]
struct ApiCheckRuns {
    #[serde(default)]
    check_runs: Vec<ApiCheckRun>,
}

#[derive(Deserialize)]
struct ApiCheckRun {
    status: String,
    #[serde(default)]
    conclusion: Option<String>,
}

#[derive(Deserialize)]
struct ApiUser {
    login: String,
}

#[derive(Deserialize)]
struct ApiLabel {
    name: String,
}

#[derive(Deserialize)]
struct ApiRef {
    #[serde(rename = "ref")]
    name: String,
}

#[derive(Deserialize)]
struct ApiHead {
    sha: String,
    #[serde(rename = "ref", default)]
    name: String,
    /// head のブランチがあるリポジトリ。fork が消えていると `null`。
    #[serde(default)]
    repo: Option<ApiRepo>,
}

#[derive(Deserialize)]
struct ApiRepo {
    full_name: String,
}

#[derive(Deserialize)]
struct ApiCompare {
    #[serde(default)]
    status: String,
}

#[derive(Deserialize)]
struct ApiCommit {
    sha: String,
    #[serde(default)]
    parents: Vec<ApiSha>,
    #[serde(default)]
    author: Option<ApiUser>,
    #[serde(default)]
    committer: Option<ApiUser>,
    commit: ApiCommitBody,
}

#[derive(Deserialize)]
struct ApiSha {
    sha: String,
}

#[derive(Deserialize)]
struct ApiCommitBody {
    committer: ApiCommitDate,
    #[serde(default)]
    verification: ApiVerification,
}

#[derive(Deserialize, Default)]
struct ApiVerification {
    #[serde(default)]
    verified: bool,
}

#[derive(Deserialize)]
struct ApiCommitDate {
    date: String,
}

#[derive(Deserialize)]
struct ApiEvent {
    event: String,
    #[serde(default)]
    label: Option<ApiLabel>,
}

/// `gh api` の失敗。GitHub の HTTP の番号が分かれば持つ。
struct ApiFailure {
    status: Option<u16>,
    message: String,
    /// 書き込みだったときの失敗の分け方（[`write_failure`]）。
    write: SourceError,
}

/// `gh api` を使う [`MergeQueueGitHub`]。
pub struct GitHubMergeQueue {
    runner: Box<dyn CommandRunner>,
    /// owner ごとの `gh` のアカウント。
    accounts: GhAccounts,
}

impl Default for GitHubMergeQueue {
    fn default() -> Self {
        Self::with_runner(Box::new(SystemRunner::default()))
    }
}

impl GitHubMergeQueue {
    pub fn with_runner(runner: Box<dyn CommandRunner>) -> Self {
        Self {
            runner,
            accounts: GhAccounts::default(),
        }
    }

    /// `gh` を GitHub の owner ごとのアカウントで動かす。省くと、すべてサービスの環境の `gh`。
    pub fn with_accounts(mut self, accounts: GhAccounts) -> Self {
        self.accounts = accounts;
        self
    }

    /// `repo` の持ち主のアカウントで `gh` を実行する。
    fn run(&self, repo: &RepoRef, args: &[&str]) -> Result<crate::CommandOutput, SourceError> {
        self.accounts
            .runner(&*self.runner, &repo.owner)
            .run("gh", args)
    }

    /// `repo` の `gh api` を呼ぶ。HTTP の失敗は [`ApiFailure`] で返し、起動できないなどは [`SourceError`]。
    fn call<T: DeserializeOwned>(
        &self,
        repo: &RepoRef,
        args: &[&str],
    ) -> Result<Result<T, ApiFailure>, SourceError> {
        let mut full = vec!["api"];
        full.extend_from_slice(args);
        let output = self.run(repo, &full)?;
        let operation = args
            .iter()
            .find(|a| a.starts_with("repos/"))
            .copied()
            .unwrap_or("");
        if output.code != Some(0) {
            let excerpt = stderr_excerpt(&output);
            if output.stderr.contains("HTTP 401") || output.stderr.contains("gh auth login") {
                return Err(SourceError::Unauthorized(format!(
                    "gh api {operation}: {excerpt}"
                )));
            }
            return Ok(Err(ApiFailure {
                status: http_status(&output.stderr),
                message: excerpt,
                write: write_failure(&output, &format!("gh api {operation}")),
            }));
        }
        serde_json::from_str(&output.stdout)
            .map(Ok)
            .map_err(|error| {
                SourceError::Failed(format!(
                    "gh api {operation} の応答の形が想定と違う: {error}"
                ))
            })
    }

    /// PR のコミット（古い順）。GitHub が返すのは 250 個まで。
    fn commits(&self, repo: &RepoRef, number: u32) -> Result<Vec<Commit>, SourceError> {
        let mut found = Vec::new();
        for page in 1..=3 {
            let path = format!(
                "{}/pulls/{number}/commits?per_page=100&page={page}",
                repo_path(repo)
            );
            let batch: Vec<ApiCommitMessage> = self.read(repo, &path)?;
            let last = batch.len() < 100;
            found.extend(batch.into_iter().map(|c| Commit {
                message: c.commit.message,
                parents: c.parents.len(),
            }));
            if last {
                break;
            }
        }
        Ok(found)
    }

    /// HTTP の失敗も [`SourceError`] にする読み取り。
    fn read<T: DeserializeOwned>(&self, repo: &RepoRef, path: &str) -> Result<T, SourceError> {
        self.call(repo, &[path])?
            .map_err(|failure| SourceError::Failed(format!("gh api {path}: {}", failure.message)))
    }

    /// 書き込みの前に読む、PR の GraphQL の ID。読めなければ、書き込みは送っていない。
    fn node_id(&self, repo: &RepoRef, number: u32) -> Result<String, SourceError> {
        let path = format!("{}/pulls/{number}", repo_path(repo));
        let pr: ApiPr = self.read(repo, &path).map_err(not_sent)?;
        if pr.node_id.is_empty() {
            return Err(SourceError::Refused(format!(
                "gh api {path}: node_id がない"
            )));
        }
        Ok(pr.node_id)
    }
}

/// 書き込みの前の読み取りの失敗。書き込みは送っていない。
fn not_sent(error: SourceError) -> SourceError {
    match error {
        SourceError::Failed(message) => {
            SourceError::Refused(format!("送る前に PR を読めない: {message}"))
        }
        other => other,
    }
}

/// 終わりのコードは成功なのに望んだ結果のない GraphQL の応答の失敗。
fn graphql_failure(reply: &serde_json::Value, what: &str) -> SourceError {
    let message = format!("{what}: {}", reply["errors"]);
    if graphql_refused(&reply.to_string()) {
        SourceError::Refused(message)
    } else {
        SourceError::Failed(message)
    }
}

fn pr_state(pr: &ApiPr) -> PrState {
    match (pr.state.as_str(), pr.merged, pr.draft) {
        (_, true, _) => PrState::Merged,
        ("open", _, true) => PrState::Draft,
        ("open", _, false) => PrState::Open,
        _ => PrState::Closed,
    }
}

fn repo_path(repo: &RepoRef) -> String {
    format!("repos/{}/{}", repo.owner, repo.name)
}

/// head のブランチが `repo` の外にあるか。fork が消えて head のリポジトリが読めないときも外とみなす。
fn from_fork(pr: &ApiPr, repo: &RepoRef) -> bool {
    let name = format!("{}/{}", repo.owner, repo.name);
    !pr.head
        .repo
        .as_ref()
        .is_some_and(|r| r.full_name.eq_ignore_ascii_case(&name))
}

fn queue_pr(pr: ApiPr, repo: &RepoRef) -> QueuePr {
    let state = pr_state(&pr);
    let from_fork = from_fork(&pr, repo);
    QueuePr {
        from_fork,
        number: pr.number,
        state,
        title: pr.title,
        url: pr.html_url,
        base: pr.base.name,
        head_sha: pr.head.sha,
        head_branch: pr.head.name,
        author: pr.user.map(|u| u.login).unwrap_or_default(),
        auto_merge: pr.auto_merge.is_some_and(|v| !v.is_null()),
        labels: pr.labels.into_iter().map(|l| l.name).collect(),
        merge_sha: pr.merge_commit_sha.filter(|_| state == PrState::Merged),
        body: pr.body.unwrap_or_default(),
    }
}

impl MergeQueueGitHub for GitHubMergeQueue {
    fn file_paths(&self, repo: &RepoRef, sha: &str) -> Result<Vec<String>, SourceError> {
        let tree: ApiTree = self.read(
            repo,
            &format!("{}/git/trees/{sha}?recursive=1", repo_path(repo)),
        )?;
        Ok(tree
            .tree
            .into_iter()
            .filter(|entry| entry.kind == "blob")
            .map(|entry| entry.path)
            .collect())
    }

    fn file_text(
        &self,
        repo: &RepoRef,
        path: &str,
        sha: &str,
    ) -> Result<Option<String>, SourceError> {
        let api = format!(
            "{}/contents/{}?ref={sha}",
            repo_path(repo),
            encode_path(path)
        );
        let output = self.run(
            repo,
            &["api", &api, "-H", "Accept: application/vnd.github.raw"],
        )?;
        if output.code == Some(0) {
            return Ok(Some(output.stdout));
        }
        if http_status(&output.stderr) == Some(404) {
            return Ok(None);
        }
        if output.stderr.contains("HTTP 401") || output.stderr.contains("gh auth login") {
            return Err(SourceError::Unauthorized(format!(
                "gh api {api}: {}",
                stderr_excerpt(&output)
            )));
        }
        Err(SourceError::Failed(format!(
            "gh api {api}: {}",
            stderr_excerpt(&output)
        )))
    }

    fn issue_body(&self, repo: &RepoRef, number: u32) -> Result<String, SourceError> {
        let issue: ApiIssueBody =
            self.read(repo, &format!("{}/issues/{number}", repo_path(repo)))?;
        Ok(issue.body.unwrap_or_default())
    }

    fn pr(&self, repo: &RepoRef, number: u32) -> Result<QueuePr, SourceError> {
        let pr: ApiPr = self.read(repo, &format!("{}/pulls/{number}", repo_path(repo)))?;
        Ok(queue_pr(pr, repo))
    }

    fn open_prs(&self, repo: &RepoRef, base: &str) -> Result<Vec<QueuePr>, SourceError> {
        let prs: Vec<ApiPr> = self.read(
            repo,
            &format!(
                "{}/pulls?state=open&base={base}&per_page=100",
                repo_path(repo)
            ),
        )?;
        Ok(prs
            .into_iter()
            .filter(|pr| !from_fork(pr, repo))
            .map(|pr| queue_pr(pr, repo))
            .collect())
    }

    fn all_open_prs(&self, repo: &RepoRef) -> Result<Vec<QueuePr>, SourceError> {
        let path = format!(
            "{}/pulls?state=open&per_page={OPEN_PRS_MAX}",
            repo_path(repo)
        );
        let prs: Vec<ApiPr> = self.read(repo, &path)?;
        Ok(prs.into_iter().map(|pr| queue_pr(pr, repo)).collect())
    }

    fn review_material(
        &self,
        repo: &RepoRef,
        number: u32,
        head_sha: &str,
    ) -> Result<ReviewMaterial, SourceError> {
        let path = format!("{}/pulls/{number}", repo_path(repo));
        let pr: ApiPr = self.read(repo, &path)?;
        // PR の差分（`pulls/{number}`）は、push のすぐあとに前の head のものが返りうる。head を名指しした
        // 比較（中身は PR の差分と同じ）を読む。
        let path = format!("{}/compare/{}...{head_sha}", repo_path(repo), pr.base.name);
        let output = self.run(
            repo,
            &["api", &path, "-H", "Accept: application/vnd.github.diff"],
        )?;
        let diff = if output.code == Some(0) {
            Some(output.stdout)
        } else if output.stderr.contains("HTTP 401") || output.stderr.contains("gh auth login") {
            return Err(SourceError::Unauthorized(format!(
                "gh api {path}: {}",
                stderr_excerpt(&output)
            )));
        } else if matches!(http_status(&output.stderr), Some(406 | 422)) {
            // 差分が GitHub の出せる大きさを超えている。
            None
        } else {
            return Err(SourceError::Failed(format!(
                "gh api {path}（差分）: {}",
                stderr_excerpt(&output)
            )));
        };
        Ok(ReviewMaterial {
            from_fork: from_fork(&pr, repo),
            body: pr.body.unwrap_or_default(),
            diff,
        })
    }

    fn mark_ready(&self, repo: &RepoRef, number: u32) -> Result<(), SourceError> {
        let node_id = self.node_id(repo, number)?;
        let query = "query=mutation($id: ID!) { markPullRequestReadyForReview(input: {pullRequestId: $id}) { pullRequest { isDraft } } }";
        let id = format!("id={node_id}");
        let what = format!("#{number} を Ready にできない");
        let reply: serde_json::Value = self
            .call(repo, &["graphql", "-f", query, "-f", &id])?
            .map_err(|failure| failure.write.map_message(|m| format!("{what}: {m}")))?;
        if reply["data"]["markPullRequestReadyForReview"]["pullRequest"]["isDraft"] == false {
            Ok(())
        } else {
            Err(graphql_failure(&reply, &what))
        }
    }

    fn contains(
        &self,
        repo: &RepoRef,
        ancestor: &str,
        descendant: &str,
    ) -> Result<bool, SourceError> {
        let compare: ApiCompare = self.read(
            repo,
            &format!("{}/compare/{ancestor}...{descendant}", repo_path(repo)),
        )?;
        Ok(matches!(compare.status.as_str(), "identical" | "ahead"))
    }

    fn add_label(&self, repo: &RepoRef, number: u32, label: &str) -> Result<(), SourceError> {
        let path = format!("{}/issues/{number}/labels", repo_path(repo));
        let value = format!("labels[]={label}");
        self.call::<serde_json::Value>(repo, &["-X", "POST", &path, "-f", &value])?
            .map(|_| ())
            .map_err(|failure| failure.write)
    }

    fn remove_label(&self, repo: &RepoRef, number: u32, label: &str) -> Result<(), SourceError> {
        let path = format!("{}/issues/{number}/labels/{label}", repo_path(repo));
        match self.call::<serde_json::Value>(repo, &["-X", "DELETE", &path])? {
            Ok(_) => Ok(()),
            Err(failure) if failure.status == Some(404) => Ok(()),
            Err(failure) => Err(failure.write),
        }
    }

    fn ever_labeled(&self, repo: &RepoRef, number: u32, label: &str) -> Result<bool, SourceError> {
        // 出来事は古い順に並ぶ。100件を超える PR はまれなので、1ページ目だけを見る。
        let events: Vec<ApiEvent> = self.read(
            repo,
            &format!("{}/issues/{number}/events?per_page=100", repo_path(repo)),
        )?;
        Ok(events
            .iter()
            .any(|e| e.event == "labeled" && e.label.as_ref().is_some_and(|l| l.name == label)))
    }

    fn branch(&self, repo: &RepoRef, number: u32) -> Result<PrBranch, SourceError> {
        let pr: ApiPr = self.read(repo, &format!("{}/pulls/{number}", repo_path(repo)))?;
        Ok(PrBranch {
            state: BranchState::parse(pr.mergeable_state.as_deref()),
            head_sha: pr.head.sha,
        })
    }

    fn checks(&self, repo: &RepoRef, sha: &str) -> Result<ChecksSummary, SourceError> {
        // 100件を超えるチェックはまれなので、1ページ目だけを見る。
        let runs: ApiCheckRuns = self.read(
            repo,
            &format!("{}/commits/{sha}/check-runs?per_page=100", repo_path(repo)),
        )?;
        Ok(runs
            .check_runs
            .iter()
            .fold(ChecksSummary::default(), |summary, run| ChecksSummary {
                running: summary.running || run.status != "completed",
                failed: summary.failed
                    || matches!(
                        run.conclusion.as_deref(),
                        Some(
                            "failure"
                                | "timed_out"
                                | "cancelled"
                                | "startup_failure"
                                | "action_required"
                        )
                    ),
            }))
    }

    fn update_branch(
        &self,
        repo: &RepoRef,
        number: u32,
        expected_head_sha: &str,
    ) -> Result<(), SourceError> {
        let path = format!("{}/pulls/{number}/update-branch", repo_path(repo));
        let expected = format!("expected_head_sha={expected_head_sha}");
        self.call::<serde_json::Value>(repo, &["-X", "PUT", &path, "-f", &expected])?
            .map(|_| ())
            .map_err(|failure| failure.write)
    }

    fn set_auto_merge(
        &self,
        repo: &RepoRef,
        number: u32,
        to: AutoMerge<'_>,
    ) -> Result<(), SourceError> {
        let id = format!("id={}", self.node_id(repo, number)?);
        let mut args = vec!["graphql", "-f"];
        let (head, body);
        let (mutation, what) = match to {
            AutoMerge::On { expected_head } => {
                args.push(
                    "query=mutation($id: ID!, $head: GitObjectID!, $body: String!) { enablePullRequestAutoMerge(input: {pullRequestId: $id, mergeMethod: SQUASH, expectedHeadOid: $head, commitBody: $body}) { pullRequest { number } } }",
                );
                head = format!("head={expected_head}");
                // 本文を渡さないと、エージェントの署名の行が merge 先に残る（[`squash_body`]）。読めなければ、
                // 書き込みは送っていない。
                let commits = self.commits(repo, number).map_err(not_sent)?;
                body = format!("body={}", squash_body(&commits, number));
                args.extend(["-f", head.as_str(), "-f", body.as_str()]);
                ("enablePullRequestAutoMerge", "付けられない")
            }
            AutoMerge::Off => {
                args.push(
                    "query=mutation($id: ID!) { disablePullRequestAutoMerge(input: {pullRequestId: $id}) { pullRequest { number } } }",
                );
                ("disablePullRequestAutoMerge", "外せない")
            }
        };
        args.extend(["-f", id.as_str()]);
        let what = format!("#{number} の自動マージを{what}");
        let reply: serde_json::Value = self
            .call(repo, &args)?
            .map_err(|failure| failure.write.map_message(|m| format!("{what}: {m}")))?;
        if reply["data"][mutation]["pullRequest"]["number"] == number {
            Ok(())
        } else {
            Err(graphql_failure(&reply, &what))
        }
    }

    fn pr_commits(&self, repo: &RepoRef, number: u32) -> Result<Vec<PrCommit>, SourceError> {
        let path = format!("{}/pulls/{number}/commits?per_page=100", repo_path(repo));
        let pages: Vec<Vec<ApiCommit>> = self
            .call(repo, &[&path, "--paginate", "--slurp"])?
            .map_err(|failure| {
                SourceError::Failed(format!("gh api {path}: {}", failure.message))
            })?;
        pages
            .into_iter()
            .flatten()
            .map(|commit| {
                let committed_at = Timestamp::parse_rfc3339(&commit.commit.committer.date)
                    .map_err(|error| {
                        SourceError::Failed(format!("コミットの時刻を読めない: {error}"))
                    })?;
                let verified = commit.commit.verification.verified;
                Ok(PrCommit {
                    sha: commit.sha,
                    parents: commit.parents.into_iter().map(|p| p.sha).collect(),
                    author: commit.author.map(|u| u.login),
                    committer: commit
                        .committer
                        .map(|u| u.login)
                        .filter(|login| login != WEB_FLOW || verified),
                    committed_at,
                })
            })
            .collect()
    }

    fn viewer(&self, repo: &RepoRef) -> Result<String, SourceError> {
        let user: ApiUser = self.read(repo, "user")?;
        Ok(user.login)
    }
}

#[cfg(test)]
mod tests {
    use std::sync::{Arc, Mutex};

    use super::*;
    use crate::CommandOutput;

    /// 決めた応答を順に返し、呼ばれた引数を覚える。
    #[derive(Clone, Default)]
    struct Script {
        replies: Arc<Mutex<Vec<CommandOutput>>>,
        calls: Arc<Mutex<Vec<Vec<String>>>>,
    }

    impl CommandRunner for Script {
        fn run(&self, program: &str, args: &[&str]) -> Result<CommandOutput, SourceError> {
            assert_eq!(program, "gh");
            self.calls
                .lock()
                .unwrap()
                .push(args.iter().map(|a| a.to_string()).collect());
            Ok(self.replies.lock().unwrap().remove(0))
        }
    }

    fn ok(stdout: &str) -> CommandOutput {
        CommandOutput {
            code: Some(0),
            stdout: stdout.into(),
            stderr: String::new(),
        }
    }

    fn fail(stderr: &str) -> CommandOutput {
        CommandOutput {
            code: Some(1),
            stdout: String::new(),
            stderr: stderr.into(),
        }
    }

    fn queue(replies: Vec<CommandOutput>) -> (GitHubMergeQueue, Script) {
        let script = Script::default();
        *script.replies.lock().unwrap() = replies;
        (
            GitHubMergeQueue::with_runner(Box::new(script.clone())),
            script,
        )
    }

    fn repo() -> RepoRef {
        RepoRef {
            owner: "example".into(),
            name: "project-deck".into(),
        }
    }

    #[test]
    fn reads_a_draft_pr() {
        let (github, script) = queue(vec![ok(
            r#"{"number":7,"title":"t","html_url":"u","state":"open","draft":true,"merged":false,
                "base":{"ref":"develop"},"head":{"sha":"abc","ref":"feature/x"},
                "user":{"login":"sorairodesk"}}"#,
        )]);
        let pr = github.pr(&repo(), 7).unwrap();
        assert_eq!(pr.state, PrState::Draft);
        assert_eq!(pr.base, "develop");
        assert_eq!(pr.head_sha, "abc");
        assert_eq!(pr.head_branch, "feature/x");
        assert_eq!(pr.author, "sorairodesk");
        assert_eq!(
            script.calls.lock().unwrap()[0],
            ["api", "repos/example/project-deck/pulls/7"]
        );
    }

    #[test]
    fn lists_open_prs_from_the_same_repo_only() {
        let (github, script) = queue(vec![ok(r#"[
            {"number":1,"title":"a","html_url":"u1","state":"open","draft":false,
             "base":{"ref":"develop"},"head":{"sha":"h1","repo":{"full_name":"Example/project-deck"}}},
            {"number":2,"title":"fork","html_url":"u2","state":"open","draft":false,
             "base":{"ref":"develop"},"head":{"sha":"h2","repo":{"full_name":"someone/project-deck"}}},
            {"number":3,"title":"gone","html_url":"u3","state":"open","draft":false,
             "base":{"ref":"develop"},"head":{"sha":"h3","repo":null}},
            {"number":4,"title":"draft","html_url":"u4","state":"open","draft":true,
             "base":{"ref":"develop"},"head":{"sha":"h4","repo":{"full_name":"example/project-deck"}}}
        ]"#)]);
        let prs = github.open_prs(&repo(), "develop").unwrap();
        let numbers: Vec<_> = prs.iter().map(|p| (p.number, p.state)).collect();
        assert_eq!(numbers, [(1, PrState::Open), (4, PrState::Draft)]);
        assert_eq!(
            script.calls.lock().unwrap()[0],
            [
                "api",
                "repos/example/project-deck/pulls?state=open&base=develop&per_page=100"
            ]
        );
    }

    /// 外部 PR を見せるための一覧は、merge 先を絞らず、fork と消えた fork の PR も返す（#319）。
    #[test]
    fn lists_every_open_pr_with_forks_for_the_user_to_see() {
        let (github, script) = queue(vec![ok(r#"[
            {"number":1,"title":"a","html_url":"u1","state":"open","draft":false,"user":{"login":"me"},
             "base":{"ref":"develop"},"head":{"ref":"x","sha":"h1","repo":{"full_name":"Example/project-deck"}}},
            {"number":2,"title":"fork","html_url":"u2","state":"open","draft":true,"user":{"login":"someone"},
             "base":{"ref":"main"},"head":{"ref":"y","sha":"h2","repo":{"full_name":"someone/project-deck"}}},
            {"number":3,"title":"gone","html_url":"u3","state":"open","draft":false,"user":null,
             "base":{"ref":"main"},"head":{"ref":"z","sha":"h3","repo":null}}
        ]"#)]);
        let prs = github.all_open_prs(&repo()).unwrap();
        let seen: Vec<_> = prs
            .iter()
            .map(|p| (p.number, p.from_fork, p.base.as_str(), p.author.as_str()))
            .collect();
        assert_eq!(
            seen,
            [
                (1, false, "develop", "me"),
                (2, true, "main", "someone"),
                (3, true, "main", ""),
            ]
        );
        assert_eq!(
            script.calls.lock().unwrap()[0],
            [
                "api",
                "repos/example/project-deck/pulls?state=open&per_page=100"
            ]
        );
    }

    #[test]
    fn reads_auto_merge_the_branch_state_and_checks_and_updates_a_branch() {
        let (github, script) = queue(vec![
            ok(r#"[
                {"number":1,"title":"a","html_url":"u1","state":"open","draft":false,
                 "base":{"ref":"develop"},"head":{"sha":"h1","repo":{"full_name":"example/project-deck"}},
                 "auto_merge":{"merge_method":"squash"}},
                {"number":2,"title":"b","html_url":"u2","state":"open","draft":false,
                 "base":{"ref":"develop"},"head":{"sha":"h2","repo":{"full_name":"example/project-deck"}},
                 "auto_merge":null}
            ]"#),
            ok(
                r#"{"number":1,"title":"a","html_url":"u1","state":"open","draft":false,
                "base":{"ref":"develop"},"head":{"sha":"h1"},"mergeable_state":"behind"}"#,
            ),
            ok(r#"{"check_runs":[
                {"status":"completed","conclusion":"success"},
                {"status":"in_progress","conclusion":null},
                {"status":"completed","conclusion":"timed_out"}
            ]}"#),
            ok(r#"{"message":"Updating pull request branch.","url":"u"}"#),
            fail("gh: expected head sha didn't match current head ref. (HTTP 422)"),
        ]);
        let prs = github.open_prs(&repo(), "develop").unwrap();
        let auto: Vec<_> = prs.iter().map(|p| (p.number, p.auto_merge)).collect();
        assert_eq!(auto, [(1, true), (2, false)]);
        assert_eq!(
            github.branch(&repo(), 1).unwrap(),
            PrBranch {
                state: BranchState::Behind,
                head_sha: "h1".into()
            }
        );
        assert_eq!(
            github.checks(&repo(), "h1").unwrap(),
            ChecksSummary {
                running: true,
                failed: true
            }
        );
        github.update_branch(&repo(), 1, "h1").unwrap();
        assert!(github.update_branch(&repo(), 1, "h0").is_err());
        let calls = script.calls.lock().unwrap();
        assert_eq!(calls[1], ["api", "repos/example/project-deck/pulls/1"]);
        assert_eq!(
            calls[2],
            [
                "api",
                "repos/example/project-deck/commits/h1/check-runs?per_page=100"
            ]
        );
        assert_eq!(
            calls[3],
            [
                "api",
                "-X",
                "PUT",
                "repos/example/project-deck/pulls/1/update-branch",
                "-f",
                "expected_head_sha=h1"
            ]
        );
    }

    #[test]
    fn maps_the_mergeable_states() {
        for (state, expected) in [
            (Some("behind"), BranchState::Behind),
            (Some("clean"), BranchState::Mergeable),
            (Some("unstable"), BranchState::Mergeable),
            (Some("has_hooks"), BranchState::Mergeable),
            (Some("blocked"), BranchState::Blocked),
            (Some("dirty"), BranchState::Conflicted),
            (Some("unknown"), BranchState::Unknown),
            (Some("draft"), BranchState::Unknown),
            (None, BranchState::Unknown),
        ] {
            assert_eq!(BranchState::parse(state), expected, "{state:?}");
        }
    }

    #[test]
    fn tells_a_pr_from_a_fork_when_read_one_by_one() {
        let pr = |head: &str| {
            format!(
                r#"{{"number":7,"title":"t","html_url":"u","state":"open","draft":false,
                    "base":{{"ref":"develop"}},"head":{{"sha":"abc"{head}}}}}"#
            )
        };
        let cases = [
            (r#","repo":{"full_name":"Example/Project-Deck"}"#, false),
            (r#","repo":{"full_name":"someone/project-deck"}"#, true),
            (r#","repo":null"#, true),
            ("", true),
        ];
        for (head, fork) in cases {
            let (github, _) = queue(vec![ok(&pr(head)), ok(&pr(head)), ok("+x\n")]);
            assert_eq!(github.pr(&repo(), 7).unwrap().from_fork, fork, "{head}");
            let material = github.review_material(&repo(), 7, "abc").unwrap();
            assert_eq!(material.from_fork, fork, "{head}");
        }
    }

    #[test]
    fn reads_the_body_and_diff_and_tells_a_too_large_diff() {
        let pr = r#"{"number":7,"node_id":"PR_x","title":"t","html_url":"u","state":"open","draft":true,
            "body":"本文","base":{"ref":"develop"},"head":{"sha":"abc"}}"#;
        let (github, script) = queue(vec![
            ok(pr),
            ok("diff --git a/x b/x\n+1\n"),
            ok(pr),
            fail("gh: Sorry, the diff exceeded the maximum number of lines (HTTP 406)"),
        ]);
        let material = github.review_material(&repo(), 7, "abc").unwrap();
        assert_eq!(material.body, "本文");
        assert_eq!(material.diff.as_deref(), Some("diff --git a/x b/x\n+1\n"));
        assert_eq!(
            script.calls.lock().unwrap()[1],
            [
                "api",
                "repos/example/project-deck/compare/develop...abc",
                "-H",
                "Accept: application/vnd.github.diff"
            ]
        );
        assert_eq!(
            github.review_material(&repo(), 7, "abc").unwrap().diff,
            None
        );
    }

    #[test]
    fn marks_a_draft_ready_with_graphql() {
        let pr = r#"{"number":7,"node_id":"PR_x","title":"t","html_url":"u","state":"open","draft":true,
            "base":{"ref":"develop"},"head":{"sha":"abc"}}"#;
        let (github, script) = queue(vec![
            ok(pr),
            ok(r#"{"data":{"markPullRequestReadyForReview":{"pullRequest":{"isDraft":false}}}}"#),
            ok(pr),
            ok(r#"{"data":null,"errors":[{"message":"no"}]}"#),
        ]);
        github.mark_ready(&repo(), 7).unwrap();
        let calls = script.calls.lock().unwrap().clone();
        assert_eq!(calls[1][1], "graphql");
        assert!(calls[1].contains(&"id=PR_x".to_string()));
        assert!(github.mark_ready(&repo(), 7).is_err());
    }

    #[test]
    fn turns_auto_merge_on_and_off_with_graphql() {
        let pr = r#"{"number":7,"node_id":"PR_x","title":"t","html_url":"u","state":"open","draft":false,
            "base":{"ref":"develop"},"head":{"sha":"abc"}}"#;
        let commits = r#"[{"commit":{"message":"題\n\n説明\n\nCo-Authored-By: Claude <noreply@anthropic.com>"},
            "parents":[{"sha":"p"}]}]"#;
        let (github, script) = queue(vec![
            ok(pr),
            ok(r#"{"data":{"disablePullRequestAutoMerge":{"pullRequest":{"number":7}}}}"#),
            ok(pr),
            ok(commits),
            ok(r#"{"data":{"enablePullRequestAutoMerge":{"pullRequest":{"number":7}}}}"#),
            ok(pr),
            ok(commits),
            ok(r#"{"data":null,"errors":[{"message":"no"}]}"#),
        ]);
        github.set_auto_merge(&repo(), 7, AutoMerge::Off).unwrap();
        let on = AutoMerge::On {
            expected_head: "abc",
        };
        github.set_auto_merge(&repo(), 7, on).unwrap();
        let calls = script.calls.lock().unwrap().clone();
        assert!(calls[1].join(" ").contains("disablePullRequestAutoMerge"));
        assert_eq!(
            calls[3].last().unwrap(),
            "repos/example/project-deck/pulls/7/commits?per_page=100&page=1"
        );
        assert!(calls[4].join(" ").contains("mergeMethod: SQUASH"));
        // 有効化は、見ていた head のときだけ受け付けてもらう（#773）。
        assert!(calls[4].join(" ").contains("expectedHeadOid: $head"));
        assert!(calls[4].contains(&"head=abc".to_string()), "{:?}", calls[4]);
        // エージェントの署名の行を残さない。
        assert!(
            calls[4].contains(&"body=説明".to_string()),
            "{:?}",
            calls[4]
        );
        assert!(!calls[1].join(" ").contains("expectedHeadOid"));
        assert!(github.set_auto_merge(&repo(), 7, on).is_err());
    }

    /// 書き込みの失敗を、反映されないと分かるものと、結果の分からないものに分ける（#773）。
    #[test]
    fn write_failures_tell_refused_from_unknown() {
        let unknown = |e: &SourceError| matches!(e, SourceError::Failed(_));
        for (stderr, refused) in [
            ("gh: Validation Failed (HTTP 422)", true),
            ("gh: Not Found (HTTP 404)", true),
            ("gh: Forbidden (HTTP 403)", true),
            ("gh: Bad credentials (HTTP 401)", true),
            ("error connecting to api.github.com", true),
            (
                "Put \"https://api.github.com/x\": dial tcp 192.0.2.1:443: connect: connection refused",
                true,
            ),
            ("gh: Request Timeout (HTTP 408)", false),
            ("gh: Bad Gateway (HTTP 502)", false),
            ("Put \"https://api.github.com/x\": EOF", false),
            ("read: connection reset by peer", false),
        ] {
            let (github, _) = queue(vec![fail(stderr), fail(stderr)]);
            let label = github.add_label(&repo(), 7, "queue").unwrap_err();
            assert_eq!(!unknown(&label), refused, "{stderr}: {label:?}");
            let update = github.update_branch(&repo(), 7, "h").unwrap_err();
            assert_eq!(!unknown(&update), refused, "{stderr}: {update:?}");
        }
        // 応答を読めないときは、結果が分からない。
        let (github, _) = queue(vec![ok("<html>")]);
        assert!(unknown(&github.add_label(&repo(), 7, "queue").unwrap_err()));
    }

    /// `gh` は番号を文の終わりに書く。本物の利用制限の文は長いので、切っても番号と理由が残ること。
    #[test]
    fn a_long_rate_limit_message_keeps_its_status() {
        let long = "gh: API rate limit exceeded for user ID 1234567. If you reach out to GitHub Support for \
                    help, please include the request ID AAAA:BBBBBB:CCCCCCC:DDDDDDD:EEEEEEEE and timestamp \
                    2026-12-24 08:00:00 UTC. For more on scraping GitHub and how it may affect your rights, \
                    please review our Terms of Service (https://docs.github.com/en/site-policy/github-terms/github-terms-of-service) (HTTP 403)";
        assert!(long.chars().count() > 300);
        let (github, _) = queue(vec![fail(long)]);
        let error = github.update_branch(&repo(), 7, "h").unwrap_err();
        assert!(matches!(error, SourceError::Refused(_)), "{error:?}");
        let text = error.to_string();
        assert!(
            text.contains("HTTP 403") && text.contains("rate limit"),
            "{text}"
        );
        assert_eq!(text.matches("HTTP 403").count(), 1, "{text}");
    }

    #[test]
    fn graphql_errors_are_refused_only_for_known_types() {
        let pr = r#"{"number":7,"node_id":"PR_x","title":"t","html_url":"u","state":"open","draft":false,
            "base":{"ref":"develop"},"head":{"sha":"abc"}}"#;
        for (errors, refused) in [
            (r#"[{"type":"UNPROCESSABLE","message":"m"}]"#, true),
            (r#"[{"type":"FORBIDDEN","message":"m"}]"#, true),
            (r#"[{"type":"NOT_FOUND","message":"m"}]"#, true),
            (r#"[{"type":"RATE_LIMITED","message":"m"}]"#, true),
            (
                r#"[{"message":"API rate limit exceeded for user ID 1."}]"#,
                true,
            ),
            (r#"[{"message":"Something went wrong"}]"#, false),
            (
                r#"[{"type":"RESOURCE_LIMITS_EXCEEDED","message":"m"}]"#,
                false,
            ),
            (r#"[{"type":"FORBIDDEN"},{"type":"INTERNAL"}]"#, false),
            (r#"[{"type":"RATE_LIMITED"},{"type":"INTERNAL"}]"#, false),
        ] {
            let body = format!(r#"{{"data":null,"errors":{errors}}}"#);
            // `gh` は、GraphQL のエラーでは応答を標準出力に出して失敗で終わる。
            let exit = CommandOutput {
                code: Some(1),
                stdout: body.clone(),
                stderr: "gh: m".into(),
            };
            let (github, _) = queue(vec![ok(pr), exit, ok(pr), ok(&body)]);
            for _ in 0..2 {
                let error = github
                    .set_auto_merge(&repo(), 7, AutoMerge::Off)
                    .unwrap_err();
                assert_eq!(
                    matches!(error, SourceError::Refused(_)),
                    refused,
                    "{errors}: {error:?}"
                );
            }
        }
        // 送る前の読み取りに失敗したら、書き込みは送っていない。
        let (github, script) = queue(vec![fail("gh: Bad Gateway (HTTP 502)")]);
        let error = github
            .set_auto_merge(&repo(), 7, AutoMerge::Off)
            .unwrap_err();
        assert!(matches!(error, SourceError::Refused(_)), "{error:?}");
        assert_eq!(script.calls.lock().unwrap().len(), 1);
    }

    /// GraphQL の利用制限は、HTTP の番号のない文で来る。GitHub は受け付ける前に断るので、反映されない（#2208）。
    #[test]
    fn a_graphql_rate_limit_without_a_status_is_refused() {
        let pr = r#"{"number":7,"node_id":"PR_x","title":"t","html_url":"u","state":"open","draft":false,
            "base":{"ref":"develop"},"head":{"sha":"abc"}}"#;
        let body = r#"{"errors":[{"type":"RATE_LIMITED","message":"API rate limit already exceeded for user ID 1."}]}"#;
        let mixed = r#"{"data":null,"errors":[{"type":"RATE_LIMITED"},{"message":"timeout"}]}"#;
        let limited = "gh: API rate limit already exceeded for user ID 1.";
        for (stderr, stdout, refused) in [
            (limited, body, true),
            (limited, "", true),
            ("GraphQL: API rate limit exceeded", "", true),
            (
                "gh: You have exceeded a secondary rate limit. Please wait a few minutes (HTTP 200)",
                "",
                true,
            ),
            // ほかの失敗も混ざるか、利用制限と言い切っていなければ、結果は分からない。
            (limited, mixed, false),
            ("gh: API rate limit exceeded (HTTP 502)", "", false),
            ("gh: Something went wrong (HTTP 200)", "", false),
            ("gh: could not check the rate limit: EOF", "", false),
            (
                "gh: Something went wrong while executing your query",
                "",
                false,
            ),
        ] {
            let exit = || CommandOutput {
                code: Some(1),
                stdout: stdout.into(),
                stderr: stderr.into(),
            };
            let on = AutoMerge::On {
                expected_head: "abc",
            };
            let (github, _) = queue(vec![
                ok(pr),
                exit(),
                ok(pr),
                ok("[]"),
                exit(),
                ok(pr),
                exit(),
            ]);
            for result in [
                github.set_auto_merge(&repo(), 7, AutoMerge::Off),
                github.set_auto_merge(&repo(), 7, on),
                github.mark_ready(&repo(), 7),
            ] {
                let error = result.unwrap_err();
                assert_eq!(
                    matches!(error, SourceError::Refused(_)),
                    refused,
                    "{stderr} {stdout}: {error:?}"
                );
            }
        }
    }

    #[test]
    fn reads_the_commits_of_a_pr_and_the_token_owner() {
        let (github, script) = queue(vec![
            ok(r#"[[
                {"sha":"c1","parents":[{"sha":"p"}],"author":null,"committer":{"login":"someone"},
                 "commit":{"committer":{"date":"2026-12-22T00:00:00Z"}}}],
                [{"sha":"c2","parents":[{"sha":"c1"},{"sha":"m"}],"author":{"login":"bot"},
                 "committer":{"login":"web-flow"},
                 "commit":{"committer":{"date":"2026-12-22T00:01:00Z"},
                           "verification":{"verified":true,"reason":"valid"}}},
                 {"sha":"c3","parents":[{"sha":"c2"},{"sha":"m"}],"author":{"login":"bot"},
                 "committer":{"login":"web-flow"},
                 "commit":{"committer":{"date":"2026-12-22T00:02:00Z"},
                           "verification":{"verified":false,"reason":"unsigned"}}}
            ]]"#),
            ok(r#"{"login":"bot"}"#),
        ]);
        let commits = github.pr_commits(&repo(), 7).unwrap();
        assert_eq!(commits.len(), 3);
        assert_eq!(commits[0].author, None);
        assert_eq!(commits[1].parents, ["c1", "m"]);
        assert_eq!(commits[1].committer.as_deref(), Some("web-flow"));
        assert_eq!(commits[2].committer, None, "署名のない web-flow は信じない");
        assert_eq!(github.viewer(&repo()).unwrap(), "bot");
        let calls = script.calls.lock().unwrap();
        assert_eq!(
            calls[0],
            [
                "api",
                "repos/example/project-deck/pulls/7/commits?per_page=100",
                "--paginate",
                "--slurp"
            ]
        );
        assert_eq!(calls[1], ["api", "user"]);
    }

    #[test]
    fn lists_the_files_of_a_commit_and_reads_one() {
        let tree = r#"{"tree":[{"path":"crates","type":"tree"},
            {"path":"crates/a/src/lib.rs","type":"blob"}],"truncated":false}"#;
        let (github, script) = queue(vec![
            ok(tree),
            ok("fn a() {}\n"),
            fail("gh: Not Found (HTTP 404)"),
        ]);
        assert_eq!(
            github.file_paths(&repo(), "abc").unwrap(),
            vec!["crates/a/src/lib.rs".to_string()]
        );
        assert_eq!(
            github
                .file_text(&repo(), "crates/a/src/lib.rs", "abc")
                .unwrap()
                .as_deref(),
            Some("fn a() {}\n")
        );
        assert_eq!(
            github.file_text(&repo(), "docs/日本.md", "abc").unwrap(),
            None
        );
        let calls = script.calls.lock().unwrap().clone();
        assert!(calls[0].join(" ").contains("git/trees/abc?recursive=1"));
        assert!(
            calls[1]
                .join(" ")
                .contains("contents/crates/a/src/lib.rs?ref=abc")
        );
        assert!(
            calls[2]
                .join(" ")
                .contains("contents/docs/%E6%97%A5%E6%9C%AC.md?ref=abc")
        );
    }

    #[test]
    fn tells_whether_a_commit_contains_another() {
        for (status, expected) in [
            ("identical", true),
            ("ahead", true),
            ("behind", false),
            ("diverged", false),
        ] {
            let (github, script) = queue(vec![ok(&format!(r#"{{"status":"{status}"}}"#))]);
            assert_eq!(github.contains(&repo(), "m1", "m2").unwrap(), expected);
            let call = script.calls.lock().unwrap()[0].join(" ");
            assert!(call.contains("compare/m1...m2"), "{call}");
        }
    }

    #[test]
    fn tells_whether_the_label_was_ever_put_on() {
        let events = r#"[{"event":"labeled","label":{"name":"queue"}},
            {"event":"unlabeled","label":{"name":"queue"}},{"event":"closed"}]"#;
        let (github, script) = queue(vec![ok(events), ok(events)]);
        assert!(github.ever_labeled(&repo(), 7, "queue").unwrap());
        assert!(!github.ever_labeled(&repo(), 7, "ship-it").unwrap());
        assert_eq!(
            script.calls.lock().unwrap()[0],
            [
                "api",
                "repos/example/project-deck/issues/7/events?per_page=100"
            ]
        );
    }

    #[test]
    fn uses_the_account_of_the_repo_owner() {
        let pr = r#"{"number":7,"node_id":"PR_x","title":"t","html_url":"u","state":"open","draft":true,
            "base":{"ref":"develop"},"head":{"sha":"abc"}}"#;
        let deck = RepoRef {
            owner: "Example-Org".into(),
            name: "deck".into(),
        };
        let other = RepoRef {
            owner: "example-user".into(),
            name: "other".into(),
        };
        let fake = Arc::new(
            crate::testing::FakeRunner::default()
                .ok("gh api repos/Example-Org/deck/pulls/7", pr)
                .ok("gh api repos/example-user/other/pulls/7", pr)
                .ok(
                    "gh api repos/Example-Org/deck/compare/develop...abc -H Accept: application/vnd.github.diff",
                    "+x\n",
                )
                .ok(
                    "gh api -X POST repos/example-user/other/issues/7/labels -f labels[]=queue",
                    "[]",
                ),
        );
        let accounts = GhAccounts::new([("example-org".to_string(), "/deck-gh".into())]);
        let github = GitHubMergeQueue::with_runner(Box::new(fake.clone())).with_accounts(accounts);
        github.pr(&deck, 7).unwrap();
        github.pr(&other, 7).unwrap();
        github.review_material(&deck, 7, "abc").unwrap();
        github.add_label(&other, 7, "queue").unwrap();
        let deck_dir = Some("/deck-gh".to_string());
        assert_eq!(
            *fake.dirs.lock().unwrap(),
            [deck_dir.clone(), None, deck_dir.clone(), deck_dir, None]
        );
    }

    #[test]
    fn reads_the_http_status() {
        assert_eq!(http_status("gh: Not Found (HTTP 404)"), Some(404));
        assert_eq!(http_status("network down"), None);
    }
}
