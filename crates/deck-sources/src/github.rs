//! GitHub の企画と作業の取得（`gh`）。呼ばれたときだけ取得し、保存はしない。
//!
//! - 企画は設定（[`ProjectConfig`]）から作る。GitHub には企画にあたるものがないため。
//! - 作業は企画の repo の Issue。列は GitHub Projects の Status、優先度は `priority:0/1/2/3/4` のラベル。
//! - PR との対応は、PR の「閉じる Issue」と、本文の最初の `Refs #番号`（このプロジェクトの書き方）。`Refs` が
//!   なければ、本文の最初の `Closes #番号`（`github/closing.rs`）。

use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::Instant;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use deck_api::{
    CiNote, CiNoteKind, CiState, Column, IdeaTriage, IssueNumber, PrDetail, PrFile, PrOrigin,
    PrRef, PrState, Priority, ProjectId, ProjectSummary, RepoRef, Tag, Timestamp, WorkDetail,
    WorkRef, WorkSummary,
};
use serde::Deserialize;
use serde::de::DeserializeOwned;

use self::listing::{Listed, Listing, Page, Read};
pub(crate) use self::listing::{PageInfo, read_page};
use crate::command::{SystemRunner, stderr_excerpt, write_failure};
use crate::{
    AccountRunner, CommandRunner, Fetched, GhAccounts, ProjectCatalog, SourceError, WorkSource,
};

/// 開いている PR の CI を1回で読む件数の上限。届いたら、読めなかった PR の作業は前回の値を残す。
const CI_LIMIT: usize = 1000;

/// `gh` が認証を求めるときの終了コード。
const GH_EXIT_AUTH: i32 = 4;

const ISSUE_FIELDS: &str = "number,title,body,labels,state,updatedAt,author";
/// Issue の一覧を、更新の新しい順に1ページ（100件で約1点）読む。本文は作業の詳細だけが使うので読まない。
const ISSUES_QUERY: &str = "query=query($owner: String!, $name: String!, $first: Int!, $endCursor: String) { \
repository(owner: $owner, name: $name) { list: issues(first: $first, after: $endCursor, \
orderBy: {field: UPDATED_AT, direction: DESC}) { \
nodes { number title state updatedAt author { __typename login } \
labels(first: 100) { nodes { name } } } \
pageInfo { hasNextPage endCursor } } } }";
/// PR の一覧を、更新の新しい順に1ページ（100件で約1点）読む。
const PRS_QUERY: &str = "query=query($owner: String!, $name: String!, $first: Int!, $endCursor: String) { \
repository(owner: $owner, name: $name) { list: pullRequests(first: $first, after: $endCursor, \
orderBy: {field: UPDATED_AT, direction: DESC}) { \
nodes { number url state isDraft updatedAt headRefOid body author { __typename login } \
headRefName isCrossRepository headRepositoryOwner { login } \
closingIssuesReferences(first: 100) { nodes { number repository { name owner { login } } } } } \
pageInfo { hasNextPage endCursor } } } }";
/// CI は重いので（全部の PR に付けると約3倍の点数と6倍の時間）、開いている PR の分だけ別に取る。
const CI_FIELDS: &str = "number,statusCheckRollup";
/// 作業セッションの PR や bot が Track に付ける PR を1つずつ読むときの欄（[`WorkSource::fetch_pr`]）。
/// 出どころ（fork か）も読む。
const PR_VIEW_FIELDS: &str = "number,url,state,isDraft,headRefOid,statusCheckRollup,author,\
headRefName,isCrossRepository,headRepositoryOwner";

/// GraphQL の利用枠（1時間に5000点。同じアカウントの `gh` と共有する）の残りがこれより少なければ、
/// 作業の取得を延期する。
const MIN_REMAINING: u32 = 500;

/// 作業の詳細が、直前に取った board の Status をそのまま使う長さ。続けて別のカードを開いたときに
/// board（一番時間がかかる取得）を取り直さないためで、一覧の取得（`fetch_works`）は必ず取り直す。
const BOARD_SHARE: Duration = Duration::from_secs(30);
/// board がこのページ数より多ければ、1ページにつき [`BOARD_REST`] の間は、前に読んだ Status を一覧の取得でも
/// 使う。board は変わった分だけを読めないので、読む回数を減らして、使う点数を1時間に600点までにする。Track の
/// 列は board の Status で動かないので、少し古くてもよい。
const BOARD_SMALL_PAGES: u32 = 10;
const BOARD_REST: Duration = Duration::from_secs(6);

/// board の、取得した時刻と、読んだページ数と、Status。
#[derive(Debug, Clone)]
struct SharedBoard {
    at: Instant,
    pages: u32,
    statuses: HashMap<String, String>,
}

impl SharedBoard {
    /// 一覧の取得で、取り直さずに使えるか。
    fn is_resting(&self) -> bool {
        self.pages > BOARD_SMALL_PAGES && self.at.elapsed() < BOARD_REST * self.pages
    }
}

type SharedBoards = Arc<Mutex<HashMap<(String, u32), SharedBoard>>>;
/// リポジトリごとの、覚えている Issue と PR の一覧。鍵は `owner/name`（小文字）。
type SharedLists = Arc<Mutex<HashMap<String, Arc<RepoLists>>>>;

#[derive(Debug, Default)]
struct RepoLists {
    issues: Mutex<Listing<Issue>>,
    prs: Mutex<Listing<ListedPr>>,
}
/// Idea の Issue ごとの、読んだときの更新時刻と、コメントから読んだ精査と保留（#163）。鍵は
/// `owner/name`（小文字）と Issue の番号。
type SharedTriage = Arc<Mutex<HashMap<(String, u32), (String, Option<IdeaTriage>)>>>;
/// 利用枠と一緒に、そのアカウントの名義（login）を読む。外の人が書いた Issue を見分けるため（#319）。
pub(crate) const RATE_QUERY: &str = "query={viewer{login} rateLimit{remaining resetAt}}";

/// Issue の URL と Status だけを読む。`gh project item-list` はすべての欄を読み、100件で約101点を
/// 使うが、この問い合わせは100件で1点で済む。
const BOARD_QUERY: &str = "query=query($owner: String!, $number: Int!, $endCursor: String) { \
repositoryOwner(login: $owner) { ... on ProjectV2Owner { projectV2(number: $number) { \
items(first: 100, after: $endCursor) { \
nodes { fieldValueByName(name: \"Status\") { ... on ProjectV2ItemFieldSingleSelectValue { name } } \
content { ... on Issue { url } } } \
pageInfo { hasNextPage endCursor } } } } } }";

/// 企画の列と優先度を読む GitHub Projects。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GitHubBoard {
    pub owner: String,
    pub number: u32,
}

/// 企画1つ分の設定。どこに保存するかは呼ぶ側が決める。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProjectConfig {
    pub id: ProjectId,
    pub name: String,
    /// 企画のカードの列。
    pub column: Column,
    pub priority: Option<Priority>,
    pub tags: Vec<Tag>,
    pub repos: Vec<RepoRef>,
    /// 開いた Issue の列は Project の Status、なければ `Idea` にする。閉じた Issue はいつも `Done`。
    pub board: Option<GitHubBoard>,
}

#[derive(Debug, Deserialize)]
struct Label {
    name: String,
}

/// GraphQL の一覧。読めない要素は `null` で来る。
#[derive(Debug, Deserialize)]
struct Nodes<T> {
    nodes: Vec<Option<T>>,
}

#[derive(Debug, Deserialize)]
struct ListData<T> {
    repository: Option<ListRepository<T>>,
}

#[derive(Debug, Deserialize)]
struct ListRepository<T> {
    list: ListPage<T>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct ListPage<T> {
    nodes: Vec<Option<T>>,
    page_info: PageInfo,
}

/// 一覧の Issue と PR を書いたアカウント。
#[derive(Debug, Deserialize)]
struct Author {
    #[serde(rename = "__typename")]
    kind: String,
    login: String,
}

impl From<Author> for Login {
    /// `gh` と同じ書き方の名前（bot は頭に `app/`）。
    fn from(author: Author) -> Self {
        let login = match author.kind.as_str() {
            "Bot" => format!("app/{}", author.login),
            _ => author.login,
        };
        Login { login }
    }
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct IssueNode {
    number: u32,
    title: String,
    state: String,
    updated_at: String,
    author: Option<Author>,
    labels: Nodes<Label>,
}

impl From<IssueNode> for Issue {
    fn from(node: IssueNode) -> Self {
        Issue {
            number: node.number,
            title: node.title,
            body: String::new(),
            labels: node.labels.nodes.into_iter().flatten().collect(),
            state: node.state,
            updated_at: node.updated_at,
            // 消えたアカウントは、GitHub の画面と同じ名前にする（Deck の名義ではないので、外の人として扱う）。
            author: Some(node.author.map_or_else(
                || Login {
                    login: "ghost".into(),
                },
                Login::from,
            )),
        }
    }
}

impl Listed for Issue {
    const CAN_VANISH: bool = true;

    fn number(&self) -> u32 {
        self.number
    }

    fn updated_at(&self) -> &str {
        &self.updated_at
    }
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Issue {
    number: u32,
    title: String,
    #[serde(default)]
    body: String,
    #[serde(default)]
    labels: Vec<Label>,
    /// `OPEN` か `CLOSED`。
    state: String,
    updated_at: String,
    /// 書いたアカウント。消えたアカウントや、欄を返さない古い応答では `None`。
    #[serde(default)]
    author: Option<Login>,
}

#[derive(Debug, Deserialize)]
struct Owner {
    login: String,
}

#[derive(Debug, Deserialize)]
struct Repository {
    name: String,
    owner: Owner,
}

#[derive(Debug, Deserialize)]
struct ClosingReference {
    number: u32,
    repository: Repository,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct PrChecks {
    number: u32,
    status_check_rollup: Vec<Check>,
}

#[derive(Debug, Deserialize)]
#[serde(tag = "__typename")]
enum Check {
    CheckRun {
        #[serde(default)]
        name: Option<String>,
        status: String,
        conclusion: Option<String>,
    },
    StatusContext {
        state: String,
    },
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Pr {
    number: u32,
    url: String,
    /// `OPEN`、`CLOSED`、`MERGED`。
    state: String,
    is_draft: bool,
    updated_at: String,
    head_ref_oid: Option<String>,
    body: String,
    closing_issues_references: Nodes<ClosingReference>,
    author: Option<Author>,
    head_ref_name: String,
    is_cross_repository: bool,
    head_repository_owner: Option<Login>,
}

/// 覚えておく PR。本文は、受け持つ Issue を読んだら捨てる。
#[derive(Debug)]
struct ListedPr {
    updated_at: String,
    /// CI のない PR。
    pr: PrRef,
    /// GitHub が読んだ、このリポジトリの「閉じる Issue」。
    closing: Vec<u32>,
    /// 本文に書いた Issue（[`written_issue`]）。
    written: Option<u32>,
}

impl ListedPr {
    fn read(repo: &RepoRef, pr: Pr) -> Result<Self, SourceError> {
        let head = PrHead {
            author: pr.author.map(Login::from),
            head_ref_name: pr.head_ref_name,
            is_cross_repository: pr.is_cross_repository,
            head_repository_owner: pr.head_repository_owner,
        };
        let here = |reference: &ClosingReference| {
            let Repository { name, owner } = &reference.repository;
            owner.login.eq_ignore_ascii_case(&repo.owner) && name.eq_ignore_ascii_case(&repo.name)
        };
        let closing = pr.closing_issues_references.nodes.into_iter().flatten();
        Ok(Self {
            updated_at: pr.updated_at,
            closing: closing.filter(here).map(|issue| issue.number).collect(),
            written: written_issue(repo, &pr.body),
            pr: PrRef {
                number: pr.number,
                url: pr.url,
                state: state_of(pr.number, &pr.state, pr.is_draft)?,
                head_sha: pr.head_ref_oid,
                ci: None,
                ci_note: None,
                origin: Some(pr_origin(repo, &head)),
            },
        })
    }
}

impl Listed for ListedPr {
    const CAN_VANISH: bool = false;

    fn number(&self) -> u32 {
        self.pr.number
    }

    fn updated_at(&self) -> &str {
        &self.updated_at
    }
}

/// PR を誰が、どのリポジトリのどのブランチから出したか。1つ読み（[`PrView`]）では、この形で読む。
#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
struct PrHead {
    /// 消えたアカウントでは `null`。
    #[serde(default)]
    author: Option<Login>,
    #[serde(default)]
    head_ref_name: String,
    #[serde(default)]
    is_cross_repository: bool,
    /// head のリポジトリの持ち主。fork が消えていれば `null`。
    #[serde(default)]
    head_repository_owner: Option<Login>,
}

#[derive(Debug, Deserialize)]
struct Login {
    login: String,
}

/// `gh pr view` で読む PR 1つの状態・head・CI と、出どころ。
#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct PrView {
    number: u32,
    url: String,
    /// `OPEN`、`CLOSED`、`MERGED`。
    state: String,
    is_draft: bool,
    head_ref_oid: Option<String>,
    #[serde(default)]
    status_check_rollup: Vec<Check>,
    #[serde(flatten)]
    head: PrHead,
}

#[derive(Debug, Deserialize)]
struct PrText {
    title: String,
    #[serde(default)]
    body: String,
    #[serde(default, rename = "statusCheckRollup")]
    status_check_rollup: Vec<Check>,
}

#[derive(Debug, Deserialize)]
struct ApiFile {
    filename: String,
    additions: u32,
    deletions: u32,
    /// バイナリや大きすぎるファイルでは、GitHub が差分を返さない。
    patch: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct GraphQl<T> {
    pub(crate) data: T,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct BoardData {
    repository_owner: Option<BoardOwner>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct BoardOwner {
    #[serde(rename = "projectV2")]
    project_v2: Option<BoardProject>,
}

#[derive(Debug, Deserialize)]
struct BoardProject {
    items: BoardItems,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct BoardItems {
    nodes: Vec<BoardItem>,
    page_info: PageInfo,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct BoardItem {
    content: Option<BoardContent>,
    field_value_by_name: Option<BoardStatus>,
}

#[derive(Debug, Deserialize)]
struct BoardStatus {
    name: Option<String>,
}

#[derive(Debug, Deserialize)]
struct BoardContent {
    /// Issue でない項目（下書き、PR）には URL を問い合わせていない。
    url: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct RateData {
    rate_limit: RateLimit,
    /// 古い応答や偽の `gh` では無い。
    #[serde(default)]
    viewer: Option<Login>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct RateLimit {
    remaining: u32,
    reset_at: String,
}

fn issue_url(repo: &RepoRef, number: u32) -> String {
    format!(
        "https://github.com/{}/{}/issues/{number}",
        repo.owner, repo.name
    )
    .to_lowercase()
}

/// Status の名前を列にする。知らない名前は、勝手に列を決めずに失敗にする。
///
/// 英語の名前（Idea、Todo など）と、sorairodesk の看板の日本語の名前（候補、採用・未着手、作業中、
/// レビュー待ち、完了、見送り）を読む。Deck には「見送り」の列がないので、未決の候補と同じ Idea に
/// する（Deck が Idea に動かすときは、先に並ぶ「候補」を書くので、「見送り」を書き換えない）。
pub(crate) fn column_from_status(status: &str) -> Result<Column, SourceError> {
    match status.trim().to_lowercase().as_str() {
        "idea" | "候補" | "見送り" => Ok(Column::Idea),
        "todo" | "採用・未着手" | "未着手" => Ok(Column::Todo),
        "in progress" | "wip" | "review" | "作業中" => Ok(Column::InProgress),
        "preview" | "レビュー待ち" => Ok(Column::Preview),
        "done" | "完了" => Ok(Column::Done),
        _ => Err(SourceError::Failed(format!(
            "GitHub Projects の Status「{status}」に対応する列がない"
        ))),
    }
}

/// `priority:0/1/2/3/4` を優先度にし、残りのラベルをタグにする。複数あれば高いほうを採る。
/// 範囲外（`priority:5` など）と、この版ではまだ付けない値（[`Priority::WRITABLE`] にない
/// `priority:0`・`priority:4`）は、優先度にせずタグのまま残す。
fn priority_and_tags(labels: &[Label]) -> (Option<Priority>, Vec<Tag>) {
    let mut priority: Option<Priority> = None;
    let mut tags = Vec::new();
    for label in labels {
        let Some(found) = Priority::from_github_label(&label.name).filter(|p| p.is_writable())
        else {
            tags.push(Tag(label.name.clone()));
            continue;
        };
        priority = Some(priority.map_or(found, |current| current.min(found)));
    }
    (priority, tags)
}

/// 本文の最初の `Refs #番号`。2つ目以降は親の Issue などを指すので使わない。
fn first_refs(body: &str) -> Option<u32> {
    let lower = body.to_ascii_lowercase();
    lower.match_indices("refs #").find_map(|(start, found)| {
        let rest = &lower[start + found.len()..];
        let end = rest
            .find(|c: char| !c.is_ascii_digit())
            .unwrap_or(rest.len());
        rest[..end].parse().ok()
    })
}

/// 本文に書いた、PR の受け持つ Issue。最初の `Refs`、なければ最初の `Closes`（develop 向けの PR の `Closes` は
/// GitHub が読まない。#1485）。両方を別の Issue に書いた PR は、どちらの Track が受け持つか決められないので、
/// 今までどおり `Refs` を使う。`Closes` を `Refs` より強くもしない：`Closes` を書いた PR を merge したあと、続きの
/// PR を `Refs` で開いても merge 済みの方が選ばれ、Track が終わったことになるため。
fn written_issue(repo: &RepoRef, body: &str) -> Option<u32> {
    first_refs(body).or_else(|| closing::first_closing(repo, body))
}

fn state_of(number: u32, state: &str, is_draft: bool) -> Result<PrState, SourceError> {
    match state {
        "OPEN" if is_draft => Ok(PrState::Draft),
        "OPEN" => Ok(PrState::Open),
        "MERGED" => Ok(PrState::Merged),
        "CLOSED" => Ok(PrState::Closed),
        other => Err(SourceError::Failed(format!(
            "PR #{number} の状態「{other}」を読めない"
        ))),
    }
}

/// PR の出どころ。head のリポジトリが `repo` と違うか、消えた fork（持ち主が読めない）なら外とみなす。
fn pr_origin(repo: &RepoRef, pr: &PrHead) -> PrOrigin {
    let same_owner = pr
        .head_repository_owner
        .as_ref()
        .is_some_and(|owner| owner.login.eq_ignore_ascii_case(&repo.owner));
    PrOrigin {
        author: pr
            .author
            .as_ref()
            .map(|author| author.login.clone())
            .unwrap_or_default(),
        head_branch: pr.head_ref_name.clone(),
        cross_repository: pr.is_cross_repository || !same_owner,
    }
}

/// Issue 番号ごとに、カードに出す PR を1つ選ぶ。
///
/// GitHub が読んだ「閉じる Issue」の対応を、本文に書いた対応（[`written_issue`]）より優先し、次に Open、Draft、
/// Merged、Closed の順、最後に番号の新しいもの。
///
/// fork から出た PR は選ばない。公開のリポジトリでは誰でも fork から `Closes #N` の PR を出せるので、
/// 選ぶと作業セッションの PR に代わって Track につながり、列も動いてしまう（#319）。Deck の作業
/// セッションはこのリポジトリのブランチにしか push しないので、作業の PR が fork にあることはない。
fn link_prs<'a>(prs: impl Iterator<Item = &'a ListedPr>) -> HashMap<u32, PrRef> {
    let mut best: HashMap<u32, ((bool, u8, u32), &PrRef)> = HashMap::new();
    for listed in prs {
        let pr = &listed.pr;
        if pr.origin.as_ref().is_some_and(|from| from.cross_repository) {
            continue;
        }
        let state_rank = match pr.state {
            PrState::Open => 3,
            PrState::Draft => 2,
            PrState::Merged => 1,
            PrState::Closed => 0,
        };
        let closing = listed.closing.iter().map(|number| (*number, true));
        let written = listed.written.map(|number| (number, false));
        for (issue, is_closing) in closing.chain(written) {
            let key = (is_closing, state_rank, pr.number);
            if best.get(&issue).is_none_or(|(current, _)| key > *current) {
                best.insert(issue, (key, pr));
            }
        }
    }
    best.into_iter()
        .map(|(issue, (_, pr))| (issue, pr.clone()))
        .collect()
}

fn is_open(pr: &PrRef) -> bool {
    matches!(pr.state, PrState::Open | PrState::Draft)
}

/// 検査1つの結果。check run（Actions など）と commit status の2つの形がある。
fn check_state(check: &Check) -> CiState {
    match check {
        Check::CheckRun {
            status, conclusion, ..
        } => {
            if status != "COMPLETED" {
                CiState::Pending
            } else if matches!(
                conclusion.as_deref(),
                Some("SUCCESS" | "NEUTRAL" | "SKIPPED")
            ) {
                CiState::Passed
            } else {
                CiState::Failed
            }
        }
        Check::StatusContext { state } => match state.as_str() {
            "SUCCESS" => CiState::Passed,
            "PENDING" | "EXPECTED" => CiState::Pending,
            _ => CiState::Failed,
        },
    }
}

fn ci_state(checks: &[Check]) -> Option<CiState> {
    let states: Vec<CiState> = checks.iter().map(check_state).collect();
    [CiState::Failed, CiState::Pending, CiState::Passed]
        .into_iter()
        .find(|state| states.contains(state))
}

/// 時間切れの検査の名前を、理由に並べる数。
const TIMED_OUT_NAMES: usize = 3;

/// 時間切れになった検査があれば、その注記。ほかの失敗もあれば理由に書き足す。
fn timed_out_note(checks: &[Check]) -> Option<CiNote> {
    let timed_out = |check: &Check| matches!(check, Check::CheckRun { conclusion, .. } if conclusion.as_deref() == Some("TIMED_OUT"));
    let count = checks.iter().filter(|check| timed_out(check)).count();
    if count == 0 {
        return None;
    }
    let names: Vec<&str> = checks
        .iter()
        .filter(|check| timed_out(check))
        .filter_map(|check| match check {
            Check::CheckRun { name, .. } => name.as_deref().filter(|name| !name.is_empty()),
            Check::StatusContext { .. } => None,
        })
        .take(TIMED_OUT_NAMES)
        .collect();
    let mut reason = match names.as_slice() {
        [] => "どの検査かは分からない".to_owned(),
        names => names.join("、"),
    };
    if !names.is_empty() && count > names.len() {
        reason.push_str(&format!(" ほか{}件", count - names.len()));
    }
    if checks
        .iter()
        .any(|check| !timed_out(check) && check_state(check) == CiState::Failed)
    {
        reason.push_str("。ほかに失敗もある");
    }
    Some(CiNote {
        kind: CiNoteKind::TimedOut,
        reason: Some(reason),
    })
}

/// 開いている PR に、検査の結果を付ける。
fn set_ci(pr: &mut PrRef, checks: &[Check]) {
    pr.ci = ci_state(checks);
    pr.ci_note = timed_out_note(checks);
}

/// 読めなかった理由に残す、`gh` のエラーの最初の行の長さ。
const REASON_CHARS: usize = 80;

/// CI を読めなかった PR にする。前に読んだ結果は残さない（緑に見せないため）。
fn set_ci_unreadable(pr: &mut PrRef, why: &str) {
    let line = why.lines().map(str::trim).find(|line| !line.is_empty());
    pr.ci = None;
    pr.ci_note = Some(CiNote {
        kind: CiNoteKind::Unreadable,
        reason: line.map(|line| line.chars().take(REASON_CHARS).collect()),
    });
}

/// Issue を書いたのが `viewer`（その owner を読む Deck の名義）でなければ、書いたアカウント。
/// どちらかが読めなければ `None`（見分けられないので、今までどおり Deck の Issue として扱う）。
fn outside_author(issue: &Issue, viewer: Option<&str>) -> Option<String> {
    let author = issue.author.as_ref()?;
    let viewer = viewer?;
    (!author.login.eq_ignore_ascii_case(viewer)).then(|| author.login.clone())
}

fn summary(
    project: &ProjectConfig,
    repo: &RepoRef,
    issue: &Issue,
    statuses: &HashMap<String, String>,
    prs: &HashMap<u32, PrRef>,
    viewer: Option<&str>,
) -> Result<WorkSummary, SourceError> {
    // 閉じた Issue は、Project の Status によらず Done にする。Deck はこの変化で Track を Done に
    // 移す。開いた Issue は、Status が Done でも Done にしない。Done は close の事実からだけ来るように
    // し、Status だけで後ろに並んだ Track が始まらないようにするため（#299）。閉じる前の待ちとして
    // Preview にする。
    let column = match statuses.get(&issue_url(repo, issue.number)) {
        _ if issue.state == "CLOSED" => Column::Done,
        Some(status) => match column_from_status(status)? {
            Column::Done => Column::Preview,
            column => column,
        },
        None => Column::Idea,
    };
    let (priority, tags) = priority_and_tags(&issue.labels);
    let updated_at = Timestamp::parse_rfc3339(&issue.updated_at).map_err(|error| {
        SourceError::Failed(format!(
            "Issue #{} の更新時刻を読めない: {error}",
            issue.number
        ))
    })?;
    Ok(WorkSummary {
        outside_author: outside_author(issue, viewer),
        // 精査と保留は、Idea の Issue だけ一覧の取得のあとにコメントから読む（`fill_triage`）。
        triage: None,
        work: WorkRef {
            project: project.id.clone(),
            repo: repo.clone(),
            issue: IssueNumber(issue.number),
        },
        title: issue.title.clone(),
        column,
        priority,
        tags,
        pr: prs.get(&issue.number).cloned(),
        updated_at: Some(updated_at),
    })
}

/// 利用枠の残りが少なければ失敗にして、あとに回す。
/// 残りが足りれば、そのアカウントの名義（読めなければ `None`）を返す。
pub(crate) fn check_rate_limit(
    runner: &(impl CommandRunner + ?Sized),
) -> Result<Option<String>, SourceError> {
    let rate: GraphQl<RateData> = gh_json(runner, &["api", "graphql", "-f", RATE_QUERY])?;
    let viewer = rate.data.viewer.map(|viewer| viewer.login);
    let limit = rate.data.rate_limit;
    // 残りの点数は毎回変わるので文に入れない（同じ状態で出来事を繰り返さないため）。
    if limit.remaining < MIN_REMAINING {
        return Err(SourceError::Failed(format!(
            "GitHub の利用枠の残りが少ないので、取得を延期した（{} に戻る）",
            limit.reset_at
        )));
    }
    Ok(viewer)
}

/// 企画の読み書きに使う GitHub の owner（リポジトリと GitHub Projects の持ち主）。
pub(crate) fn project_owners(projects: &[ProjectConfig]) -> impl Iterator<Item = &str> {
    projects.iter().flat_map(|project| {
        let repos = project.repos.iter().map(|repo| repo.owner.as_str());
        repos.chain(project.board.iter().map(|board| board.owner.as_str()))
    })
}

/// 企画が使うアカウントごとに利用枠を調べる。利用枠はアカウントごとにあるため。設定の企画が
/// どれも使わないアカウントは調べない。アカウントを設定していれば、失敗の文にどのアカウント
/// （owner とフォルダ）かを入れる。最初の失敗を返す。
pub(crate) fn check_rate_limits(
    runner: &(impl CommandRunner + ?Sized),
    accounts: &GhAccounts,
    projects: &[ProjectConfig],
) -> Result<(), SourceError> {
    match rate_limit_failures(runner, accounts, projects, true)
        .failures
        .pop()
    {
        Some((_, error)) => Err(error),
        None => Ok(()),
    }
}

/// アカウントごとに利用枠を調べた結果。
#[derive(Debug, Default)]
struct RateChecks {
    /// 利用枠を調べられなかったか残りの少ないアカウントごとに、それを使う owner（小文字）と失敗。
    failures: Vec<(Vec<String>, SourceError)>,
    /// 調べられたアカウントの owner（小文字）ごとの、そのアカウントの名義。
    viewers: HashMap<String, String>,
}

/// `first_only` でなければすべてのアカウントを調べる（1つのアカウントの失敗で、ほかのアカウントの
/// 取得を止めないため）。
fn rate_limit_failures(
    runner: &(impl CommandRunner + ?Sized),
    accounts: &GhAccounts,
    projects: &[ProjectConfig],
    first_only: bool,
) -> RateChecks {
    let mut checks = RateChecks::default();
    for (dir, owners) in accounts.used(project_owners(projects)) {
        let error = match check_rate_limit(&AccountRunner::new(runner, dir.clone())) {
            Ok(Some(viewer)) => {
                for owner in &owners {
                    checks.viewers.insert(owner.clone(), viewer.clone());
                }
                continue;
            }
            Ok(None) => continue,
            Err(error) => error,
        };
        // owner がなければ（企画がない）、どのアカウントかを言う意味がない。
        let error = if accounts.is_empty() || owners.is_empty() {
            error
        } else {
            let account = match &dir {
                Some(dir) => format!("{} のアカウント（{}）", owners.join(", "), dir.display()),
                None => format!("{} のアカウント（サービスの環境の gh）", owners.join(", ")),
            };
            error.map_message(|message| format!("{account}: {message}"))
        };
        checks.failures.push((owners, error));
        if first_only {
            break;
        }
    }
    checks
}

/// 一部の取得の失敗を集める。1つの企画やリポジトリの失敗で、ほかの取得を止めないため。
#[derive(Debug, Default)]
struct Problems(Vec<SourceError>);

/// 失敗の文に並べる数。残りは件数だけにする。
const PROBLEMS_SHOWN: usize = 3;

impl Problems {
    fn push(&mut self, error: SourceError) {
        if !self.0.contains(&error) {
            self.0.push(error);
        }
    }

    /// 1つにまとめる。認証切れがあれば種類を認証切れにし（ログインし直せば直ると伝えるため）、
    /// なければ最初の失敗の種類にする。1つだけならそのまま返す。
    fn combined(mut self) -> Option<SourceError> {
        if self.0.len() <= 1 {
            return self.0.pop();
        }
        let mut messages: Vec<String> = self
            .0
            .iter()
            .take(PROBLEMS_SHOWN)
            .map(|error| error.message().to_string())
            .collect();
        let rest = self.0.len().saturating_sub(PROBLEMS_SHOWN);
        if rest > 0 {
            messages.push(format!("ほか {rest} 件"));
        }
        let kind = self
            .0
            .iter()
            .position(|error| matches!(error, SourceError::Unauthorized(_)))
            .unwrap_or(0);
        let kind = self.0.swap_remove(kind);
        Some(kind.map_message(|_| messages.join(" ／ ")))
    }
}

fn now() -> Timestamp {
    let secs = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .expect("現在の時刻は UNIX 時刻の起点より後")
        .as_secs();
    i64::try_from(secs)
        .ok()
        .and_then(Timestamp::from_unix_secs)
        .expect("現在の時刻は RFC 3339 の範囲内")
}

/// `gh` を実行して、応答の JSON を読む。書き込み（`issue_writer`）と共有する。
pub(crate) fn gh_json<T: DeserializeOwned>(
    runner: &(impl CommandRunner + ?Sized),
    args: &[&str],
) -> Result<T, SourceError> {
    let output = runner.run("gh", args)?;
    gh_output_json(output, args)
}

/// `gh` を使って書き、応答の JSON を読む。断られて反映されないと分かる失敗は [`SourceError::Failed`] 以外で返す。
pub(crate) fn gh_write_json<T: DeserializeOwned>(
    runner: &(impl CommandRunner + ?Sized),
    args: &[&str],
) -> Result<T, SourceError> {
    let output = runner.run("gh", args)?;
    if output.code == Some(0) {
        return gh_output_json(output, args);
    }
    // 権限の不足は GraphQL の応答の本文にも入るので、断られたかより先に見る。
    if gh_unauthorized(&output) {
        return gh_output_json(output, args);
    }
    let operation = args.iter().take(2).copied().collect::<Vec<_>>().join(" ");
    Err(write_failure(&output, &format!("gh {operation}")))
}

/// `gh` の失敗が、アカウントの問題か（認証切れ、権限の不足）。
pub(crate) fn gh_unauthorized(output: &crate::CommandOutput) -> bool {
    output.code == Some(GH_EXIT_AUTH)
        || output.stderr.contains("HTTP 401")
        || output.stderr.contains("gh auth login")
        // GitHub Projects を読むには `read:project` の権限が要る。
        || output.stderr.contains("required scopes")
}

/// `gh` の応答を読む。終わりのコードが失敗なら、アカウントの問題かどうかを見分けて失敗にする。
pub(crate) fn gh_output_json<T: DeserializeOwned>(
    output: crate::CommandOutput,
    args: &[&str],
) -> Result<T, SourceError> {
    // エラーの文には、どの操作かが分かる先頭の2語だけを入れる。
    let operation = args.iter().take(2).copied().collect::<Vec<_>>().join(" ");
    if output.code != Some(0) {
        let message = format!("gh {operation}: {}", stderr_excerpt(&output));
        return Err(if gh_unauthorized(&output) {
            SourceError::Unauthorized(message)
        } else {
            SourceError::Failed(message)
        });
    }
    serde_json::from_str(&output.stdout).map_err(|error| {
        SourceError::Failed(format!("gh {operation} の応答の形が想定と違う: {error}"))
    })
}

/// `gh` を使う [`WorkSource`]。
#[derive(Debug, Clone)]
pub struct GitHubSource<R = SystemRunner> {
    catalog: ProjectCatalog,
    runner: R,
    /// owner ごとの `gh` のアカウント。
    accounts: GhAccounts,
    boards: SharedBoards,
    /// owner（小文字）ごとの、そのアカウントの名義。一覧の取得で覚え、作業の詳細で使う。
    viewers: Arc<Mutex<HashMap<String, String>>>,
    triage: SharedTriage,
    lists: SharedLists,
}

impl GitHubSource {
    pub fn new(catalog: impl Into<ProjectCatalog>) -> Self {
        Self::with_runner(catalog, SystemRunner::reads())
    }
}

impl<R: CommandRunner> GitHubSource<R> {
    pub fn with_runner(catalog: impl Into<ProjectCatalog>, runner: R) -> Self {
        Self {
            catalog: catalog.into(),
            runner,
            accounts: GhAccounts::default(),
            boards: SharedBoards::default(),
            viewers: Arc::default(),
            triage: SharedTriage::default(),
            lists: SharedLists::default(),
        }
    }

    /// `gh` を GitHub の owner ごとのアカウントで動かす。省くと、すべてサービスの環境の `gh`。
    pub fn with_accounts(mut self, accounts: GhAccounts) -> Self {
        self.accounts = accounts;
        self
    }

    /// `owner` のアカウントで `gh` を実行する。
    fn gh<T: DeserializeOwned>(&self, owner: &str, args: &[&str]) -> Result<T, SourceError> {
        gh_json(&self.accounts.runner(&self.runner, owner), args)
    }

    /// リポジトリの一覧の1ページを、`convert` で覚える形にして返す。
    fn list_page<N: DeserializeOwned, T>(
        &self,
        repo: &RepoRef,
        query: &str,
        (after, first): (Option<&str>, u32),
        convert: impl Fn(N) -> Result<T, SourceError>,
    ) -> Result<Page<T>, SourceError> {
        let owner = format!("owner={}", repo.owner);
        let name = format!("name={}", repo.name);
        let first = format!("first={first}");
        let args = ["-f", query, "-f", &owner, "-f", &name, "-F", &first];
        let runner = self.accounts.runner(&self.runner, &repo.owner);
        let data: ListData<N> = read_page(&runner, &args, after)?;
        let list = data
            .repository
            .ok_or_else(|| SourceError::Failed("リポジトリが読めない".into()))?
            .list;
        Ok(Page {
            next: list.page_info.next(after)?,
            items: list
                .nodes
                .into_iter()
                .flatten()
                .map(convert)
                .collect::<Result<_, _>>()?,
        })
    }

    fn read_issues(&self, repo: &RepoRef) -> impl Read<Issue> {
        move |after: Option<&str>, first: u32| {
            let convert = |node: IssueNode| Ok(node.into());
            self.list_page(repo, ISSUES_QUERY, (after, first), convert)
        }
    }

    fn read_prs(&self, repo: &RepoRef) -> impl Read<ListedPr> {
        move |after: Option<&str>, first: u32| {
            let convert = |pr| ListedPr::read(repo, pr);
            self.list_page(repo, PRS_QUERY, (after, first), convert)
        }
    }

    /// `repo` の、覚えている一覧。
    fn lists(&self, repo: &RepoRef) -> Arc<RepoLists> {
        let key = format!("{}/{}", repo.owner, repo.name).to_ascii_lowercase();
        let mut lists = self.lists.lock().unwrap_or_else(|e| e.into_inner());
        lists.entry(key).or_default().clone()
    }

    /// 作業の詳細に使う Status。直前（[`BOARD_SHARE`] 以内）に取った分があればそれを返す。
    /// 取っている最中は待つので、同時に開いても取得は1回になる。取得に失敗した分は持たない。
    fn shared_board_statuses(
        &self,
        board: Option<&GitHubBoard>,
    ) -> Result<HashMap<String, String>, SourceError> {
        let Some(board) = board else {
            return Ok(HashMap::new());
        };
        let key = (board.owner.clone(), board.number);
        let mut boards = self.boards.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(shared) = boards.get(&key)
            && (shared.at.elapsed() < BOARD_SHARE || shared.is_resting())
        {
            return Ok(shared.statuses.clone());
        }
        let read = self.read_board(board)?;
        let statuses = read.statuses.clone();
        boards.insert(key, read);
        Ok(statuses)
    }

    /// 一覧の取得に使う、Issue の URL（小文字）ごとの Status。大きい board（[`SharedBoard::is_resting`]）の
    /// ほかは取り直し、作業の詳細も使えるように持つ。
    fn board_statuses(
        &self,
        board: Option<&GitHubBoard>,
    ) -> Result<HashMap<String, String>, SourceError> {
        let Some(board) = board else {
            return Ok(HashMap::new());
        };
        let key = (board.owner.clone(), board.number);
        let boards = || self.boards.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(shared) = boards().get(&key).filter(|shared| shared.is_resting()) {
            return Ok(shared.statuses.clone());
        }
        let read = self.read_board(board)?;
        let statuses = read.statuses.clone();
        boards().insert(key, read);
        Ok(statuses)
    }

    /// 前に読めた Status。読めなくなった間も、Issue が閉じたことや新しい Issue を伝えられるようにする。
    fn known_board(&self, board: Option<&GitHubBoard>) -> Option<HashMap<String, String>> {
        let board = board?;
        let boards = self.boards.lock().unwrap_or_else(|e| e.into_inner());
        let known = boards.get(&(board.owner.clone(), board.number))?;
        Some(known.statuses.clone())
    }

    fn read_board(&self, board: &GitHubBoard) -> Result<SharedBoard, SourceError> {
        let owner = format!("owner={}", board.owner);
        let number = format!("number={}", board.number);
        let args = ["-f", BOARD_QUERY, "-f", &owner, "-F", &number];
        let runner = self.accounts.runner(&self.runner, &board.owner);
        let mut statuses = HashMap::new();
        let (mut pages, mut after) = (0, None);
        loop {
            let data: BoardData = read_page(&runner, &args, after.as_deref())?;
            let project = data
                .repository_owner
                .and_then(|owner| owner.project_v2)
                .ok_or_else(|| {
                    SourceError::Failed(format!(
                        "GitHub Projects {} の {} 番が読めない",
                        board.owner, board.number
                    ))
                })?;
            pages += 1;
            statuses.extend(project.items.nodes.into_iter().filter_map(|item| {
                let url = item.content?.url?.to_lowercase();
                Some((url, item.field_value_by_name?.name?))
            }));
            after = project.items.page_info.next(after.as_deref())?;
            if after.is_none() {
                break;
            }
        }
        Ok(SharedBoard {
            at: Instant::now(),
            pages,
            statuses,
        })
    }

    /// リポジトリ1つの作業。前に取ったあとの変化だけを読み、覚えている一覧から作る（`github/listing.rs`）。
    ///
    /// 一部だけ読めなければ、読めた分から作業を作り、失敗を `problems` に入れる。次のものは返さないので、
    /// 受け取る側は前回の値を残す：この回に今の値を読めなかった Issue、列などが読めない Issue、開いている PR か
    /// その CI の今の値を読めなかった作業。PR の一覧を1度も最後まで読めていなければ、どの Issue の PR かが
    /// 決まらないので、全部を失敗にする。
    fn repo_works(
        &self,
        project: &ProjectConfig,
        repo: &RepoRef,
        statuses: &HashMap<String, String>,
        viewer: Option<&str>,
        problems: &mut Problems,
    ) -> Result<Vec<WorkSummary>, SourceError> {
        let name = format!("{}/{}", repo.owner, repo.name);
        let partly = |what: &str, error: SourceError| {
            error.map_message(|message| format!("{name}: {what}: {message}"))
        };
        let lists = self.lists(repo);
        let mut issues = lists.issues.lock().unwrap_or_else(|e| e.into_inner());
        let read = self.read_issues(repo);
        if let Err(error) = issues.catch_up(&read) {
            if issues.current().next().is_none() {
                return Err(error);
            }
            problems.push(partly(
                "Issue を一部しか読めていない（続きは次の回に読む）",
                error,
            ));
        } else if let Err(error) = issues.reread(&read) {
            problems.push(partly("Issue の全件の読み直しが止まった", error));
        }
        // `unread` は、開いているが、今の値（下では CI も）を読めなかった PR。
        let (mut prs, unread) = {
            let mut prs = lists.prs.lock().unwrap_or_else(|e| e.into_inner());
            let read = self.read_prs(repo);
            if let Err(error) = prs.catch_up(&read) {
                if !prs.is_complete() {
                    return Err(error.map_message(|message| {
                        format!("PR を一部しか読めていない（続きは次の回に読む）: {message}")
                    }));
                }
                problems.push(partly("PR の新しい変化を読めない", error));
            } else if let Err(error) = prs.reread(&read) {
                problems.push(partly("PR の全件の読み直しが止まった", error));
            }
            let linked = link_prs(prs.items());
            let unread: HashSet<u32> = linked
                .values()
                .filter(|pr| is_open(pr) && !prs.is_current(pr.number))
                .map(|pr| pr.number)
                .collect();
            (linked, unread)
        };
        if let Err(error) = self.add_ci(repo, &mut prs, &unread) {
            problems.push(partly("CI を読めない PR がある", error));
        }
        let mut works = Vec::new();
        for issue in issues.current() {
            if prs
                .get(&issue.number)
                .is_some_and(|pr| unread.contains(&pr.number))
            {
                continue;
            }
            match summary(project, repo, issue, statuses, &prs, viewer) {
                Ok(work) => works.push(work),
                Err(error) => problems.push(
                    error.map_message(|message| format!("{name}#{}: {message}", issue.number)),
                ),
            }
        }
        if let Some(viewer) = viewer {
            self.fill_triage(repo, &issues, &mut works, viewer, problems);
        }
        Ok(works)
    }

    /// 開いた Idea の作業に、Issue のコメントから読んだ精査と保留を入れる（#163）。
    ///
    /// - Issue の更新時刻が前に読んだときと同じなら、覚えておいた結果を使う。
    /// - 外の人が書いた Issue は Track にならないので読まない。
    /// - 応答になかった Issue と、読めなかった Issue は覚えず、前の結果を使う。読めなかったときは
    ///   失敗を `problems` に入れる。
    /// - 覚えておくのは、このリポジトリの今の Idea の Issue と、この回に返さない Issue だけ。
    fn fill_triage(
        &self,
        repo: &RepoRef,
        issues: &Listing<Issue>,
        works: &mut [WorkSummary],
        viewer: &str,
        problems: &mut Problems,
    ) {
        let name = format!("{}/{}", repo.owner, repo.name);
        let key = name.to_ascii_lowercase();
        let updated: HashMap<u32, &str> = issues
            .items()
            .map(|issue| (issue.number, issue.updated_at.as_str()))
            .collect();
        let ideas: Vec<u32> = works
            .iter()
            .filter(|work| work.column == Column::Idea && work.outside_author.is_none())
            .map(|work| work.work.issue.0)
            .collect();
        // このリポジトリの分だけ取り出し、問い合わせの間はロックを持たない。
        let mut known: HashMap<u32, (String, Option<IdeaTriage>)> = {
            let shared = self.triage.lock().unwrap_or_else(|e| e.into_inner());
            ideas
                .iter()
                .filter_map(|number| {
                    shared
                        .get(&(key.clone(), *number))
                        .map(|entry| (*number, entry.clone()))
                })
                .collect()
        };
        let stale: Vec<u32> = ideas
            .iter()
            .copied()
            .filter(|number| {
                known.get(number).map(|(at, _)| at.as_str()) != updated.get(number).copied()
            })
            .collect();
        let owner = format!("owner={}", repo.owner);
        let repo_name = format!("name={}", repo.name);
        for batch in stale.chunks(triage::BATCH) {
            let query = triage::query(batch);
            let args = [
                "api", "graphql", "-f", &query, "-f", &owner, "-f", &repo_name,
            ];
            let mut comments = match self.graphql_partial::<triage::Data>(&repo.owner, &args) {
                Ok(response) => triage::comments(response),
                Err(error) => {
                    problems.push(error.map_message(|message| {
                        format!("{name}: Idea のコメントを読めない: {message}")
                    }));
                    continue;
                }
            };
            for number in batch {
                let Some(comments) = comments.remove(number) else {
                    continue;
                };
                let previous = known.get(number).and_then(|(_, triage)| triage.clone());
                let read = triage::read(&comments, viewer, previous);
                let at = updated.get(number).copied().unwrap_or_default().to_string();
                known.insert(*number, (at, read));
            }
        }
        for work in works.iter_mut().filter(|work| work.column == Column::Idea) {
            work.triage = known
                .get(&work.work.issue.0)
                .and_then(|(_, triage)| triage.clone());
        }
        let mut shared = self.triage.lock().unwrap_or_else(|e| e.into_inner());
        // この回に返さない Issue の分は、次の回のために残す。
        let returned: HashSet<u32> = works.iter().map(|work| work.work.issue.0).collect();
        shared.retain(|(repo, number), _| repo != &key || !returned.contains(number));
        shared.extend(
            known
                .into_iter()
                .map(|(number, entry)| ((key.clone(), number), entry)),
        );
    }

    /// GraphQL を問い合わせる。一部の要素だけが失敗して `gh` が失敗で終わっても、読めた `data` を返す。
    fn graphql_partial<T: DeserializeOwned>(
        &self,
        owner: &str,
        args: &[&str],
    ) -> Result<GraphQl<T>, SourceError> {
        let output = self.accounts.runner(&self.runner, owner).run("gh", args)?;
        if output.code != Some(0)
            && let Ok(partial) = serde_json::from_str::<GraphQl<T>>(&output.stdout)
        {
            return Ok(partial);
        }
        gh_output_json(output, args)
    }

    /// 一覧の取得で読んでおいた、作業1つの精査と保留。
    fn known_triage(&self, work: &WorkRef) -> Option<IdeaTriage> {
        let key = format!("{}/{}", work.repo.owner, work.repo.name).to_ascii_lowercase();
        self.triage
            .lock()
            .ok()?
            .get(&(key, work.issue.0))
            .and_then(|(_, triage)| triage.clone())
    }

    /// 今の PR の対応。前に取ったあとの変化だけを読む。
    fn linked_prs(&self, repo: &RepoRef) -> Result<HashMap<u32, PrRef>, SourceError> {
        let lists = self.lists(repo);
        let mut prs = lists.prs.lock().unwrap_or_else(|e| e.into_inner());
        prs.catch_up(&self.read_prs(repo))?;
        Ok(link_prs(prs.items()))
    }

    /// 開いている PR に CI の結果を付ける。開いている PR がなければ呼ばない。CI を読めなかった PR は、
    /// 読めなかった注記（[`CiNoteKind::Unreadable`]）を付けて返す。`unread` の PR には触らない。
    fn add_ci(
        &self,
        repo: &RepoRef,
        prs: &mut HashMap<u32, PrRef>,
        unread: &HashSet<u32>,
    ) -> Result<(), SourceError> {
        let open: HashSet<u32> = prs
            .values()
            .filter(|pr| is_open(pr) && !unread.contains(&pr.number))
            .map(|pr| pr.number)
            .collect();
        if open.is_empty() {
            return Ok(());
        }
        let name = format!("{}/{}", repo.owner, repo.name);
        let limit = CI_LIMIT.to_string();
        let read: Result<Vec<PrChecks>, _> = self.gh(
            &repo.owner,
            &[
                "pr", "list", "--repo", &name, "--state", "open", "--limit", &limit, "--json",
                CI_FIELDS,
            ],
        );
        let checks = match read {
            Ok(checks) => checks,
            Err(error) => {
                let why = error.to_string();
                for pr in prs.values_mut().filter(|pr| open.contains(&pr.number)) {
                    set_ci_unreadable(pr, &why);
                }
                return Err(error);
            }
        };
        let full = checks.len() >= CI_LIMIT;
        let rollups: HashMap<u32, Vec<Check>> = checks
            .into_iter()
            .map(|pr| (pr.number, pr.status_check_rollup))
            .collect();
        let too_many = format!("開いている PR が、1回で読む上限の {CI_LIMIT} 件に届いた");
        for pr in prs.values_mut().filter(|pr| open.contains(&pr.number)) {
            match rollups.get(&pr.number) {
                Some(checks) => set_ci(pr, checks),
                // 一覧にないのは、上限で切れたか、読む間に閉じたか。
                None if full => set_ci_unreadable(pr, &too_many),
                None => pr.ci = None,
            }
        }
        if !full {
            return Ok(());
        }
        Err(SourceError::Failed(too_many))
    }

    /// PR の本文と差分。`gh` を2つ並べて呼ぶ。`repo` は `owner/name`。
    fn pr_detail(&self, owner: &str, repo: &str, pr: &PrRef) -> Result<PrDetail, SourceError> {
        let number = pr.number.to_string();
        let path = format!("repos/{repo}/pulls/{number}/files?per_page=100");
        let (text, pages) = thread::scope(|scope| {
            let text = scope.spawn(|| {
                self.gh::<PrText>(
                    owner,
                    &[
                        "pr",
                        "view",
                        &number,
                        "--repo",
                        repo,
                        "--json",
                        "title,body,statusCheckRollup",
                    ],
                )
            });
            // --slurp でページごとの配列を1つの配列にまとめる。
            let pages =
                self.gh::<Vec<Vec<ApiFile>>>(owner, &["api", "--paginate", "--slurp", &path]);
            (join(text), pages)
        });
        let (text, pages) = (text?, pages?);
        let mut pr = pr.clone();
        if is_open(&pr) {
            set_ci(&mut pr, &text.status_check_rollup);
        }
        Ok(PrDetail {
            pr,
            title: text.title,
            body_markdown: text.body,
            files: pages
                .into_iter()
                .flatten()
                .map(|file| PrFile {
                    path: file.filename,
                    additions: file.additions,
                    deletions: file.deletions,
                    patch: file.patch,
                    truncation: None,
                })
                .collect(),
        })
    }
}

/// スレッドの結果を取り出す。`gh` の呼び出しは panic しない前提なので、panic はそのまま伝える。
fn join<T>(handle: thread::ScopedJoinHandle<'_, T>) -> T {
    handle
        .join()
        .unwrap_or_else(|panic| std::panic::resume_unwind(panic))
}

impl<R: CommandRunner> WorkSource for GitHubSource<R> {
    fn fetch_projects(&self) -> Result<Fetched<ProjectSummary>, SourceError> {
        let catalog = self.catalog.snapshot();
        let items = catalog
            .projects()
            .iter()
            .map(|project| ProjectSummary {
                id: project.id.clone(),
                name: project.name.clone(),
                column: project.column,
                // Active とアイコンは利用者が決める値で、deck-service が保存の値を引き継ぐ。
                active: true,
                icon_version: None,
                priority: project.priority,
                tags: project.tags.clone(),
                kinds: vec![],
                tone: None,
                hue: None,
                repos: project.repos.clone(),
                updated_at: None,
            })
            .collect();
        Ok(Fetched {
            at: now(),
            items,
            problem: None,
        })
    }

    /// 企画ごと、リポジトリごとに取る。1つの取得の失敗はほかを止めず、取れた分を返して、失敗を
    /// [`Fetched::problem`] に入れる。失敗した企画やリポジトリの作業は返さないので、受け取る側は
    /// 前回の値を残す（一部だけの一覧で前回の値を置き換えないため）。何も取れずに失敗したときは、
    /// 失敗を返す。
    ///
    /// - 利用枠が足りないアカウントの owner を使う企画は、取らない。
    /// - GitHub Projects を1度も読めていない企画は、列が決まらないので取らない。
    /// - 一覧が一部しか読めないリポジトリは、読めた分だけを返す（[`GitHubSource::repo_works`]）。
    /// - 列などが読めない Issue は、その Issue だけを除く。
    fn fetch_works(&self) -> Result<Fetched<WorkSummary>, SourceError> {
        let catalog = self.catalog.snapshot();
        let projects = catalog.projects();
        let checks = rate_limit_failures(&self.runner, &self.accounts, projects, false);
        let limited = checks.failures;
        let viewers = checks.viewers;
        if let Ok(mut known) = self.viewers.lock() {
            known.extend(viewers.iter().map(|(o, v)| (o.clone(), v.clone())));
        }
        let mut problems = Problems::default();
        for (_, error) in &limited {
            problems.push(error.clone());
        }
        let mut items = Vec::new();
        for project in projects {
            let skipped = project_owners(std::slice::from_ref(project)).any(|owner| {
                limited
                    .iter()
                    .any(|(owners, _)| owners.iter().any(|o| o.eq_ignore_ascii_case(owner)))
            });
            if skipped {
                continue;
            }
            let statuses = match self.board_statuses(project.board.as_ref()) {
                Ok(statuses) => statuses,
                Err(error) => {
                    problems.push(
                        error.map_message(|message| format!("企画「{}」: {message}", project.name)),
                    );
                    match self.known_board(project.board.as_ref()) {
                        Some(statuses) => statuses,
                        None => continue,
                    }
                }
            };
            for repo in &project.repos {
                let viewer = viewers
                    .get(&repo.owner.to_ascii_lowercase())
                    .map(String::as_str);
                match self.repo_works(project, repo, &statuses, viewer, &mut problems) {
                    Ok(works) => items.extend(works),
                    Err(error) => {
                        problems.push(error.map_message(|message| {
                            format!("{}/{}: {message}", repo.owner, repo.name)
                        }))
                    }
                }
            }
        }
        let problem = problems.combined();
        if items.is_empty()
            && let Some(problem) = problem
        {
            return Err(problem);
        }
        Ok(Fetched {
            at: now(),
            items,
            problem,
        })
    }

    /// Issue の本文と、対応する PR の本文と差分。
    ///
    /// 差分は GitHub が返す全文を入れる。`detail=summary` で落とすのは呼ぶ側。
    fn fetch_work_detail(&self, work: &WorkRef) -> Result<WorkDetail, SourceError> {
        let catalog = self.catalog.snapshot();
        let project = catalog
            .projects()
            .iter()
            .find(|project| project.id == work.project && project.repos.contains(&work.repo))
            .ok_or_else(|| {
                SourceError::Failed(format!(
                    "{}/{} はこの企画で読む repo に入っていない。企画の設定で repo を足すと読める",
                    work.repo.owner, work.repo.name
                ))
            })?;
        let name = format!("{}/{}", work.repo.owner, work.repo.name);
        let number = work.issue.0.to_string();
        // Issue、board、PR の一覧は互いに待たないので並べて取る。PR の本文と差分は、一覧から
        // 対応する PR が分かった時点で取り始める（`gh` の同時の呼び出しは多くて4つ）。
        let (issue, statuses, linked) = thread::scope(|scope| {
            let issue = scope.spawn(|| {
                self.gh::<Issue>(
                    &work.repo.owner,
                    &[
                        "issue",
                        "view",
                        &number,
                        "--repo",
                        &name,
                        "--json",
                        ISSUE_FIELDS,
                    ],
                )
            });
            let statuses = scope.spawn(|| self.shared_board_statuses(project.board.as_ref()));
            let linked = self.linked_prs(&work.repo).and_then(|prs| {
                let pr = prs.get(&work.issue.0).cloned();
                let detail = pr
                    .as_ref()
                    .map(|pr| self.pr_detail(&work.repo.owner, &name, pr))
                    .transpose()?;
                Ok((prs, detail))
            });
            (join(issue), join(statuses), linked)
        });
        // 失敗が複数あるときは、取り始めの順（Issue、board、PR）で最初のものを返す。
        let (issue, statuses, (prs, pr)) = (issue?, statuses?, linked?);
        let viewer = self
            .viewers
            .lock()
            .ok()
            .and_then(|known| known.get(&work.repo.owner.to_ascii_lowercase()).cloned());
        let mut summary = summary(
            project,
            &work.repo,
            &issue,
            &statuses,
            &prs,
            viewer.as_deref(),
        )?;
        if summary.column == Column::Idea {
            summary.triage = self.known_triage(work);
        }
        // CI は PR の詳細の取得で分かる。
        if let Some(detail) = &pr {
            summary.pr = Some(detail.pr.clone());
        }
        Ok(WorkDetail {
            summary,
            body_markdown: issue.body,
            pr,
            fetched_at: now(),
        })
    }

    /// `gh pr view` を1回だけ呼ぶ（GraphQL で約1点）。repo の owner のアカウントで読む。
    fn fetch_pr(&self, repo: &RepoRef, number: u32) -> Result<PrRef, SourceError> {
        let name = format!("{}/{}", repo.owner, repo.name);
        let shown = number.to_string();
        let view: PrView = self.gh(
            &repo.owner,
            &[
                "pr",
                "view",
                &shown,
                "--repo",
                &name,
                "--json",
                PR_VIEW_FIELDS,
            ],
        )?;
        if view.number != number {
            return Err(SourceError::Failed(format!(
                "{name}#{number} を読んだのに #{} が返った",
                view.number
            )));
        }
        let mut pr = PrRef {
            number,
            url: view.url,
            state: state_of(number, &view.state, view.is_draft)?,
            head_sha: view.head_ref_oid,
            ci: None,
            ci_note: None,
            origin: Some(pr_origin(repo, &view.head)),
        };
        if is_open(&pr) {
            set_ci(&mut pr, &view.status_check_rollup);
        }
        Ok(pr)
    }
}

mod closing;
mod idea_materials;
mod listing;
mod triage;

#[cfg(test)]
mod tests;
